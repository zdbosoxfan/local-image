//! `cargo xtask upstream-report [--upstream-dir DIR] [--rows N]`: for each storytold upstream, the
//! commits of `origin/HEAD` past its review cutoff in docs/PORTS.md, sorted by what `cargo xtask
//! port` would do with them, as markdown; `--rows` lists only the oldest N to port or hand-port.
//! The workflow .github/workflows/upstream-check.yml, started by hand, posts it to the "Upstream check"
//! issue. Reads the clones like the other upstream tasks; never fetches.

use std::fmt::Write as _;
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail};

use crate::attributions;
use crate::upstream::{self, PathMap, Route};

/// One upstream commit past the cutoff, by the path map's routes alone: a lineage path counts as
/// mapped though following its renames can still refuse it, and the root manifest decides nothing
/// though the manifest gate can still refuse it.
#[derive(Debug, PartialEq)]
enum Class {
    /// Recorded in the commit table of docs/PORTS.md.
    Ported,
    /// `port` can apply it.
    Mapped,
    /// A hand port: the first refused path, why, and how many paths were refused.
    Unmapped(String, String, usize),
    /// Only skipped paths (docs, CI, lock file), the root manifest and features we never took.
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

fn classify(clone: &Path, map: &PathMap, sha: &str, ported: &[String]) -> Result<Class> {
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
    let (mut mapped, mut refused, mut not_taken) = (false, Vec::new(), Vec::new());
    for raw in paths.split(|&b| b == 0).filter(|p| !p.is_empty()) {
        let path = String::from_utf8_lossy(raw);
        // `port` refuses paths its patch headers would have to quote.
        if raw.iter().any(|&b| !(0x21..0x7f).contains(&b) || b == b'"' || b == b'\\') {
            refused.push((path.into_owned(), "a path the patch headers cannot carry".to_owned()));
            continue;
        }
        if path == upstream::ROOT_MANIFEST {
            continue;
        }
        match map.route(&path, &moved_since)? {
            Route::To(_) | Route::Lineage(_) => mapped = true,
            Route::Skip => {}
            Route::NotTaken(why) => not_taken.push((path.into_owned(), why)),
            Route::Refuse(why) => refused.push((path.into_owned(), why)),
        }
    }
    // As in `port`: beside anything else, a feature we never took refuses its production code.
    if mapped || !refused.is_empty() {
        let code = not_taken.into_iter().filter(|(path, _)| !upstream::is_test(path));
        refused.extend(code.map(|(path, why)| (path, format!("partly in a feature we never took ({why})"))));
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
fn section(out: &mut String, up: &upstream::Upstream, cutoff: &str, clone: &Path, map: &PathMap, ported: &[String], max_rows: usize) -> Result<()> {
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
        let port = match classify(clone, map, sha, ported)? {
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
    writeln!(
        out,
        "{skipped} touching only skipped or never-taken paths and the root manifest, {done} already ported; {merges} merge commit(s) not counted.\n"
    )?;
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
    let maps = upstream::load_path_maps(root)?;
    let (mut out, no_table) = (String::new(), PathMap::default());
    for (key, cutoff) in upstream::review_markers(&md)? {
        let up = upstream::by_key(key).context("review cutoffs name known upstreams")?;
        // Without a table every path is refused, as `port` refuses the upstream.
        let map = maps.get(key).unwrap_or(&no_table);
        if let Err(e) = section(&mut out, up, &cutoff, &upstream_dir.join(key), map, &ported, max_rows) {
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
    fn classify_follows_the_path_map_like_port() -> Result<()> {
        use upstream::test_support::{git, temp_dir};
        let clone = temp_dir("report-classify");
        git(&clone, &["init", "-q"]);
        let commit = |paths: &[&str]| {
            for path in paths {
                let file = clone.join(path);
                std::fs::create_dir_all(file.parent().unwrap()).unwrap();
                std::fs::write(&file, format!("{path} {}", paths.len())).unwrap();
            }
            git(&clone, &["add", "-A"]);
            git(&clone, &["commit", "-q", "-m", paths[0]]);
            git(&clone, &["rev-parse", "HEAD"])
        };
        let split = commit(&["crates/engine-core/src/lib.rs"]);
        let map: PathMap = toml::from_str(&format!(
            r#"
            skip = ["docs/"]
            [map]
            "crates/engine/" = "crates/pc-engine/"
            [lineage]
            "crates/engine-core/" = {{ from = "crates/engine/", since = "{split}" }}
            [shared]
            "crates/common/src/units.rs" = "crates/li-units/src/lib.rs"
            [never]
            "crates/ipp/" = "IPP not taken"
            "#
        ))?;
        let class = |sha: &str| classify(&clone, &map, sha, &[]);
        assert_eq!(class(&split)?, Class::Mapped);
        assert_eq!(class(&commit(&["crates/common/src/units.rs"]))?, Class::Mapped);
        assert_eq!(class(&commit(&["crates/ipp/src/lib.rs"]))?, Class::Skipped);
        assert_eq!(class(&commit(&["Cargo.toml", "docs/notes.md"]))?, Class::Skipped);
        assert_eq!(class(&commit(&["Cargo.toml", "crates/engine/src/a.rs"]))?, Class::Mapped);
        assert_eq!(class(&commit(&["crates/engine/src/b.rs", "crates/ipp/tests/it.rs"]))?, Class::Mapped);
        let never = "partly in a feature we never took (IPP not taken)".to_owned();
        assert_eq!(class(&commit(&["crates/engine/src/c.rs", "crates/ipp/src/lib.rs"]))?, Class::Unmapped("crates/ipp/src/lib.rs".into(), never, 1));
        let not_in_map = "not in docs/upstream-paths.toml; add it there".to_owned();
        assert_eq!(class(&commit(&["crates/raw/src/lib.rs"]))?, Class::Unmapped("crates/raw/src/lib.rs".into(), not_in_map, 1));
        Ok(())
    }

    #[test]
    fn report_refuses_a_path_map_that_port_refuses() {
        let root = upstream::test_support::temp_dir("report-path-map");
        std::fs::create_dir_all(root.join("docs")).unwrap();
        std::fs::write(root.join("docs/PORTS.md"), "").unwrap();
        let overlap = "[photocraft.map]\n\"crates/a/\" = \"crates/pc-a/\"\n[lightcraft.map]\n\"crates/b/\" = \"crates/pc-a/\"\n";
        std::fs::write(root.join("docs/upstream-paths.toml"), overlap).unwrap();
        let err = report(&root, &root, usize::MAX).map(|_| ()).unwrap_err();
        assert!(format!("{err:#}").contains("overlap"), "{err:#}");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn code_span_fences_past_inner_backticks() {
        assert_eq!(code_span("src/@name#1.rs"), "`src/@name#1.rs`");
        assert_eq!(code_span("a`b``c"), "```a`b``c```");
        assert_eq!(code_span("`x"), "`` `x ``");
    }
}
