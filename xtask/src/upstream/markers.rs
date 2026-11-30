//! The review cutoffs in docs/PORTS.md: how far each upstream's commits have been triaged.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result, bail};

use super::git::{git_out, is_ancestor, off_main, resolve_commit};
use super::{UPSTREAMS, Upstream, by_key, is_full_sha};
use crate::attributions::{plain, table_rows};

const MARKER_TABLE: [&str; 2] = ["upstream", "reviewed up to"];

/// A row of PORTS.md's review cutoffs: every commit of `upstream` up to and including `sha` has
/// been triaged.
struct Marker {
    upstream: &'static Upstream,
    sha: String,
    line: usize,
}

fn marker_rows(md: &str) -> Result<Vec<Marker>> {
    let mut out: Vec<Marker> = Vec::new();
    for (i, line, cells) in table_rows(md, &MARKER_TABLE) {
        let at = || format!("docs/PORTS.md line {}: {line}", i + 1);
        let [name, sha] = cells.as_slice() else { bail!("{}: expected 2 cells", at()) };
        let name = plain(name);
        let upstream = UPSTREAMS.iter().find(|u| u.name.eq_ignore_ascii_case(&name)).with_context(|| format!("{}: unknown upstream `{name}`", at()))?;
        let sha = plain(sha);
        if !is_full_sha(&sha) {
            bail!("{}: `{sha}` is not a full commit hash", at());
        }
        if out.iter().any(|m| m.upstream == upstream) {
            bail!("{}: a second cutoff for {}", at(), upstream.name);
        }
        out.push(Marker { upstream, sha, line: i });
    }
    Ok(out)
}

/// Upstream key → the commit it has been reviewed up to, from PORTS.md.
pub fn review_markers(md: &str) -> Result<BTreeMap<&'static str, String>> {
    Ok(marker_rows(md)?.into_iter().map(|m| (m.upstream.key, m.sha)).collect())
}

/// `cargo xtask upstream-reviewed <repo> <sha>`: moves the repo's cutoff forward to `rev`.
pub fn upstream_reviewed(root: &Path, key: &str, rev: &str, upstream_dir: &Path) -> Result<()> {
    let upstream = by_key(key).with_context(|| format!("unknown upstream `{key}`"))?;
    let clone = upstream_dir.join(key);
    let new = resolve_commit(&clone, rev)?;
    let path = root.join("docs/PORTS.md");
    let md = std::fs::read_to_string(&path).context("docs/PORTS.md")?;
    let markers = marker_rows(&md)?;
    let marker = markers.iter().find(|m| m.upstream == upstream).with_context(|| format!("docs/PORTS.md has no review cutoff for {}", upstream.name))?;
    if marker.sha == new {
        println!("{} is already reviewed up to {new}", upstream.name);
        return Ok(());
    }
    if !is_ancestor(&clone, &marker.sha, &new)? {
        bail!("{new} does not descend from the current cutoff {}: a cutoff only moves forward", marker.sha);
    }
    if let Some(why) = off_main(&clone, upstream, &new)? {
        bail!("{why}");
    }
    std::fs::write(&path, replace_line(&md, marker.line, &format!("| {} | `{new}` |", upstream.name)))?;
    let passed = git_out(&clone, &["rev-list", "--count", &format!("{}..{new}", marker.sha)])?;
    println!("{} reviewed up to {new} (was {}): {passed} commit(s) now count as triaged", upstream.name, marker.sha);
    Ok(())
}

/// One line per review cutoff: how many commits `origin/HEAD` of the cached clone has past it.
pub fn commits_since_markers(md: &str, cache: &Path) -> Result<Vec<String>> {
    Ok(review_markers(md)?
        .into_iter()
        .map(|(key, sha)| {
            let name = by_key(key).map_or(key, |u| u.name);
            let short = &sha[..12];
            match git_out(&cache.join(key), &["rev-list", "--count", &format!("{sha}..origin/HEAD")]) {
                Ok(n) => format!("{name}: {n} commit(s) since reviewed-up-to {short}"),
                Err(e) => format!("! {name}: cannot count commits since reviewed-up-to {short}: {e}"),
            }
        })
        .collect())
}

/// `md` with its 0-based line `index` replaced by `line`, keeping the line ending.
fn replace_line(md: &str, index: usize, line: &str) -> String {
    md.split_inclusive('\n')
        .enumerate()
        .map(|(i, l)| if i == index { format!("{line}{}", &l[l.trim_end_matches(['\r', '\n']).len()..]) } else { l.to_string() })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::super::test_support::{git, temp_dir};
    use super::*;

    #[test]
    fn review_markers_read_and_advance() -> Result<()> {
        let dir = temp_dir("review-markers");
        let clone = dir.join("upstream/photocraft");
        std::fs::create_dir_all(&clone)?;
        std::fs::create_dir_all(dir.join("ours/docs"))?;
        let commit = |message: &str| {
            std::fs::write(clone.join("a.rs"), message).unwrap();
            git(&clone, &["add", "."]);
            git(&clone, &["commit", "--quiet", "-m", message]);
            git(&clone, &["rev-parse", "HEAD"])
        };
        git(&clone, &["init", "--quiet"]);
        let first = commit("first");
        let second = commit("second");
        git(&clone, &["checkout", "--quiet", "-b", "side", &first]);
        let side = commit("side");
        git(&clone, &["checkout", "--quiet", "-b", "pull-request", &second]);
        let unmerged = commit("unmerged");
        git(&clone, &["symbolic-ref", "refs/remotes/origin/HEAD", "refs/heads/main"]);
        let lc = "6b2b7e6d1117e683a1701568e56f979d061e4699";
        let md = format!("# Ports\n\n| Upstream | Reviewed up to |\n|---|---|\n| PhotoCraft | `{first}` |\n| LightCraft | `{lc}` |\n\nText.\n");
        let ports = dir.join("ours/docs/PORTS.md");
        std::fs::write(&ports, &md)?;
        let markers = review_markers(&md)?;
        let upstream_dir = dir.join("upstream");
        let forward = upstream_reviewed(&dir.join("ours"), "photocraft", &second[..10], &upstream_dir);
        let advanced = std::fs::read_to_string(&ports)?;
        let backward = upstream_reviewed(&dir.join("ours"), "photocraft", &side, &upstream_dir);
        let unknown = upstream_reviewed(&dir.join("ours"), "photocraft", "0123456789abcdef0123456789abcdef01234567", &upstream_dir);
        let off_main = upstream_reviewed(&dir.join("ours"), "photocraft", &unmerged, &upstream_dir);
        let after_refusals = std::fs::read_to_string(&ports)?;
        std::fs::remove_dir_all(&dir)?;

        assert_eq!(markers, BTreeMap::from([("photocraft", first.clone()), ("lightcraft", lc.to_string())]));
        forward?;
        assert_eq!(advanced, md.replace(&format!("| PhotoCraft | `{first}` |"), &format!("| PhotoCraft | `{second}` |")));
        assert!(format!("{:#}", backward.expect_err("a side branch is not a descendant")).contains("only moves forward"));
        assert!(format!("{:#}", unknown.expect_err("an unknown commit")).contains("fetch origin"));
        assert!(format!("{:#}", off_main.expect_err("a commit no main branch has")).contains("is not on PhotoCraft's main branch"));
        assert_eq!(after_refusals, advanced);
        let duplicate = format!("| Upstream | Reviewed up to |\n|---|---|\n| PhotoCraft | `{first}` |\n| photocraft | `{second}` |\n");
        assert!(format!("{:#}", review_markers(&duplicate).expect_err("two cutoffs for one upstream")).contains("line 4"));
        Ok(())
    }
}
