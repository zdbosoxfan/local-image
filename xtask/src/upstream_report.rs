//! `cargo xtask upstream-report [--upstream-dir DIR] [--rows N]`: for each storytold upstream, the
//! commits of `origin/HEAD` past its review cutoff in docs/PORTS.md, sorted by what `cargo xtask
//! port` would do with them, as markdown; `--rows` lists only the oldest N to port or hand-port.
//! The weekly workflow (.github/workflows/upstream-check.yml) posts it to the "Upstream check"
//! issue. Reads the clones like the other upstream tasks; never fetches.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::{attributions, upstream};

/// The parts of a docs/upstream-paths.toml table that decide whether `port` can place a path.
/// Mirrors `PathMap::route` in upstream.rs, which is private to the port tool: keep them in step.
#[derive(Default, Deserialize)]
struct Routes {
    #[serde(default)]
    map: BTreeMap<String, String>,
    #[serde(default)]
    moved: BTreeMap<String, Moved>,
    #[serde(default)]
    unmapped: BTreeMap<String, String>,
    #[serde(default)]
    skip: Vec<String>,
}

#[derive(Deserialize)]
struct Moved {
    to: String,
    at: String,
}

/// What `port` does with one upstream path.
#[derive(Debug, PartialEq)]
enum Fate {
    Mapped,
    Skipped,
    Unmapped(String),
}

impl Routes {
    /// The longest matching prefix decides; `moved_since(at)` says whether the commit is `at` or
    /// a descendant of it.
    fn fate(&self, path: &str, moved_since: &dyn Fn(&str) -> Result<bool>) -> Result<Fate> {
        enum Rule<'a> {
            Map,
            Moved(&'a Moved),
            Unmapped(&'a str),
            Skip,
        }
        let rules = self.map.keys().map(|p| (p, Rule::Map));
        let rules = rules.chain(self.moved.iter().map(|(p, m)| (p, Rule::Moved(m))));
        let rules = rules.chain(self.unmapped.iter().map(|(p, why)| (p, Rule::Unmapped(why))));
        let rules = rules.chain(self.skip.iter().map(|p| (p, Rule::Skip)));
        let matches = |prefix: &str| path == prefix || (prefix.ends_with('/') && path.starts_with(prefix));
        Ok(match rules.filter(|(p, _)| matches(p)).max_by_key(|(p, _)| p.len()) {
            None => Fate::Unmapped(format!("not in {}", upstream::PATH_MAP)),
            Some((_, Rule::Map)) => Fate::Mapped,
            Some((_, Rule::Moved(m))) if moved_since(&m.at)? => Fate::Unmapped(format!("moved to {}", m.to)),
            Some((_, Rule::Moved(_))) => Fate::Mapped,
            Some((_, Rule::Unmapped(why))) => Fate::Unmapped(why.to_owned()),
            Some((_, Rule::Skip)) => Fate::Skipped,
        })
    }
}

/// One upstream commit past the cutoff.
enum Class {
    /// Recorded in the commit table of docs/PORTS.md.
    Ported,
    /// `port` can apply it.
    Mapped,
    /// A hand port: the first refused path, why, and how many paths were refused.
    Unmapped(String, String, usize),
    /// Only skipped paths (docs, CI, lock file).
    Skipped,
}

pub(crate) fn git(dir: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let out = Command::new("git").arg("-C").arg(dir).args(args).output().context("could not run git")?;
    if !out.status.success() {
        bail!("git -C {} {}: {}", dir.display(), args.join(" "), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(out.stdout)
}

pub(crate) fn git_text(dir: &Path, args: &[&str]) -> Result<String> {
    Ok(String::from_utf8_lossy(&git(dir, args)?).trim().to_owned())
}

fn classify(clone: &Path, routes: &Routes, sha: &str, ported: &[String]) -> Result<Class> {
    if ported.iter().any(|c| sha.starts_with(c.as_str())) {
        return Ok(Class::Ported);
    }
    let paths = git(clone, &["diff-tree", "-r", "--root", "--no-commit-id", "--name-only", "--no-renames", "-z", sha])?;
    let moved_since = |at: &str| -> Result<bool> {
        let status = Command::new("git").arg("-C").arg(clone).args(["merge-base", "--is-ancestor", at, sha]).status()?;
        match status.code() {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => bail!("git merge-base --is-ancestor {at} {sha} failed in {}", clone.display()),
        }
    };
    let (mut mapped, mut refused) = (false, Vec::new());
    for raw in paths.split(|&b| b == 0).filter(|p| !p.is_empty()) {
        let path = String::from_utf8_lossy(raw);
        // `port` refuses paths its patch headers would have to quote.
        if raw.iter().any(|&b| !(0x21..0x7f).contains(&b) || b == b'"' || b == b'\\') {
            refused.push((path.into_owned(), "a path the patch headers cannot carry".to_owned()));
            continue;
        }
        match routes.fate(&path, &moved_since)? {
            Fate::Mapped => mapped = true,
            Fate::Skipped => {}
            Fate::Unmapped(why) => refused.push((path.into_owned(), why)),
        }
    }
    let n = refused.len();
    Ok(match refused.into_iter().next() {
        Some((path, why)) => Class::Unmapped(path, why, n),
        None if mapped => Class::Mapped,
        None => Class::Skipped,
    })
}

/// `s` as a markdown code span: its fence is one backtick longer than the longest run inside it,
/// padded with spaces when `s` starts or ends with a backtick.
fn code_span(s: &str) -> String {
    let longest = s.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest + 1);
    let pad = if s.starts_with('`') || s.ends_with('`') { " " } else { "" };
    format!("{fence}{pad}{s}{pad}{fence}")
}

/// One upstream's section of the report.
fn section(out: &mut String, up: &upstream::Upstream, cutoff: &str, clone: &Path, routes: &Routes, ported: &[String], max_rows: usize) -> Result<()> {
    let range = format!("{cutoff}..origin/HEAD");
    let head = git_text(clone, &["rev-parse", "origin/HEAD"])?;
    let merges = git_text(clone, &["rev-list", "--count", "--merges", &range])?;
    let log = git_text(clone, &["log", "--reverse", "--no-merges", "--format=%H%x09%ad%x09%s", "--date=short", &range])?;
    let link = |sha: &str| format!("[`{}`]({}/commit/{sha})", &sha[..12], up.url);
    let mut rows = String::new();
    let (mut mapped, mut unmapped, mut skipped, mut done) = (0, 0, 0, 0);
    for line in log.lines() {
        let mut fields = line.splitn(3, '\t');
        let (Some(sha), Some(date), Some(subject)) = (fields.next(), fields.next(), fields.next()) else { bail!("unexpected git log line {line}") };
        // Code spans keep upstream `#123` and `@name` from linking or notifying in our issue.
        let cell = |s: &str| s.replace('`', "'").replace('|', "\\|");
        let port = match classify(clone, routes, sha, ported)? {
            Class::Ported => {
                done += 1;
                continue;
            }
            Class::Skipped => {
                skipped += 1;
                continue;
            }
            Class::Mapped => {
                mapped += 1;
                "mapped".to_owned()
            }
            Class::Unmapped(path, why, n) => {
                unmapped += 1;
                let more = if n == 1 { String::new() } else { format!(" (+{} more)", n - 1) };
                format!("unmapped: {}: {}{more}", code_span(&path).replace('|', "\\|"), cell(&why))
            }
        };
        if mapped + unmapped <= max_rows {
            writeln!(rows, "| {} | {date} | `{}` | {port} |", link(sha), cell(subject))?;
        }
    }
    let total = log.lines().count();
    writeln!(out, "### {}\n", up.name)?;
    write!(out, "{total} commit(s) since reviewed-up-to {}, `origin/HEAD` {}: ", link(cutoff), link(&head))?;
    write!(out, "**{mapped} mapped** (`cargo xtask port` can apply), **{unmapped} unmapped** (port by hand), ")?;
    writeln!(out, "{skipped} touching only skipped paths, {done} already ported; {merges} merge commit(s) not counted.\n")?;
    if !rows.is_empty() {
        writeln!(out, "| Commit | Date | Subject | Port |\n|---|---|---|---|\n{rows}")?;
    }
    if let Some(more) = (mapped + unmapped).checked_sub(max_rows).filter(|&n| n > 0) {
        writeln!(out, "{more} more commit(s) to port are left out of this list.\n")?;
    }
    Ok(())
}

/// The report; a failure for one upstream becomes a `!` line in its place.
fn report(root: &Path, upstream_dir: &Path, max_rows: usize) -> Result<String> {
    let md = std::fs::read_to_string(root.join("docs/PORTS.md")).context("docs/PORTS.md")?;
    let ported: Vec<String> = attributions::parse_commit_ports(&md)?.into_iter().map(|c| c.commit).collect();
    let maps: BTreeMap<String, Routes> =
        toml::from_str(&std::fs::read_to_string(root.join(upstream::PATH_MAP)).context(upstream::PATH_MAP)?).context(upstream::PATH_MAP)?;
    let (mut out, no_table) = (String::new(), Routes::default());
    for (key, cutoff) in upstream::review_markers(&md)? {
        let up = upstream::by_key(key).context("review cutoffs name known upstreams")?;
        // Without a table every path is refused, as `port` refuses the upstream.
        let routes = maps.get(key).unwrap_or(&no_table);
        if let Err(e) = section(&mut out, up, &cutoff, &upstream_dir.join(key), routes, &ported, max_rows) {
            writeln!(out, "### {}\n\n! {e:#}\n", up.name)?;
        }
    }
    Ok(out)
}

pub fn run(root: &Path, upstream_dir: &Path, rows: Option<&str>) -> Result<()> {
    let max_rows = rows.map_or(Ok(usize::MAX), str::parse).context("--rows takes a number")?;
    print!("{}", report(root, upstream_dir, max_rows)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fate_follows_the_longest_prefix_like_port() -> Result<()> {
        let routes: Routes = toml::from_str(
            r#"
            skip = ["docs/", "Cargo.lock"]
            [map]
            "crates/algo/" = "crates/pc-algo/"
            [moved]
            "crates/cms/" = { ours = "crates/pc-cms/", to = "craft-libs craft-cms", at = "abc" }
            [unmapped]
            "crates/raw/" = "read by lc-raw"
            "crates/algo/old/" = "dropped"
            "#,
        )?;
        let before = |_: &str| Ok(false);
        let after = |_: &str| Ok(true);
        assert_eq!(routes.fate("crates/algo/src/blur.rs", &before)?, Fate::Mapped);
        assert_eq!(routes.fate("crates/algo/old/x.rs", &before)?, Fate::Unmapped("dropped".into()));
        assert_eq!(routes.fate("crates/raw/src/lib.rs", &before)?, Fate::Unmapped("read by lc-raw".into()));
        assert_eq!(routes.fate("docs/a.md", &before)?, Fate::Skipped);
        assert_eq!(routes.fate("Cargo.lock", &before)?, Fate::Skipped);
        assert_eq!(routes.fate("Cargo.lock.bak", &before)?, Fate::Unmapped(format!("not in {}", upstream::PATH_MAP)));
        assert_eq!(routes.fate("crates/cms/src/lib.rs", &before)?, Fate::Mapped);
        assert_eq!(routes.fate("crates/cms/src/lib.rs", &after)?, Fate::Unmapped("moved to craft-libs craft-cms".into()));
        Ok(())
    }

    #[test]
    fn code_span_fences_past_inner_backticks() {
        assert_eq!(code_span("src/@name#1.rs"), "`src/@name#1.rs`");
        assert_eq!(code_span("a`b``c"), "```a`b``c```");
        assert_eq!(code_span("`x"), "`` `x ``");
    }
}
