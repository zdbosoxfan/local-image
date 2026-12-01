//! `cargo xtask upstream-drift`: how our copy of each mapped directory differs from the upstream's.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use anyhow::{Context, Result, bail};

use super::git::{cat_blobs, resolve_commit, tree_blobs};
use super::markers::review_markers;
use super::pathmap::load_path_maps;
use super::{UPSTREAMS, Upstream, by_key};

/// `cargo xtask upstream-drift`: for each mapped directory, how our committed copy differs from
/// the upstream at `rev` (default: its review cutoff), as a markdown table. Writes nothing.
pub fn upstream_drift(root: &Path, upstream_dir: &Path, repo: Option<&str>, rev: Option<&str>) -> Result<String> {
    if rev.is_some() && repo.is_none() {
        bail!("--rev needs --repo");
    }
    let maps = load_path_maps(root)?;
    let markers = review_markers(&std::fs::read_to_string(root.join("docs/PORTS.md")).context("docs/PORTS.md")?)?;
    let mut upstreams: Vec<&Upstream> = match repo {
        Some(key) => vec![by_key(key).with_context(|| format!("unknown upstream `{key}`"))?],
        None => UPSTREAMS.iter().collect(),
    };
    upstreams.sort_by_key(|u| u.name);
    let mut out = String::from(
        "| Upstream | Upstream dir | Ours | Identical | Changed | Ours only | Upstream only | Lines +ours/-upstream |\n|---|---|---|---|---|---|---|---|\n",
    );
    for upstream in upstreams {
        let Some(map) = maps.get(upstream.key).filter(|m| !m.map.is_empty() || !m.moved.is_empty()) else { continue };
        let clone = upstream_dir.join(upstream.key);
        let rev = match rev {
            Some(rev) => rev,
            None => markers.get(upstream.key).with_context(|| format!("docs/PORTS.md has no review cutoff for {}", upstream.name))?,
        };
        let rev = resolve_commit(&clone, rev)?;
        let mut rows: Vec<(&str, String)> = Vec::new();
        let mut changed: Vec<(&str, String, String)> = Vec::new();
        for (dir, ours) in &map.map {
            let theirs = tree_blobs(&clone, &rev, dir)?;
            let mine = tree_blobs(root, "HEAD", ours)?;
            let identical = theirs.iter().filter(|(p, id)| mine.get(*p) == Some(id)).count();
            let both = theirs.keys().filter(|p| mine.contains_key(*p)).count();
            for (p, id) in &theirs {
                if let Some(our_id) = mine.get(p).filter(|o| *o != id) {
                    changed.push((dir, our_id.clone(), id.clone()));
                }
            }
            let counts = format!("{identical} | {} | {} | {}", both - identical, mine.len() - both, theirs.len() - both);
            rows.push((dir, format!("| {} | {dir} | {ours} | {counts} |", upstream.name)));
        }
        let our_text = cat_blobs(root, changed.iter().map(|(_, o, _)| o.as_str()))?;
        let their_text = cat_blobs(&clone, changed.iter().map(|(_, _, t)| t.as_str()))?;
        let mut lines: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
        for (dir, o, t) in &changed {
            let (plus, minus) = line_drift(&our_text[o], &their_text[t]);
            let sum = lines.entry(dir).or_default();
            *sum = (sum.0 + plus, sum.1 + minus);
        }
        for (dir, row) in &mut rows {
            let (plus, minus) = lines.get(dir).copied().unwrap_or_default();
            row.push_str(&format!(" +{plus}/-{minus} |"));
        }
        for (dir, m) in &map.moved {
            rows.push((dir, format!("| {} | {dir} | {} | moved to {} at {} | | | | |", upstream.name, m.ours, m.to, m.at)));
        }
        rows.sort();
        for (_, row) in rows {
            out.push_str(&row);
            out.push('\n');
        }
    }
    out.push_str("\nLines +ours/-upstream counts the lines each side has that the other lacks (not a diff).\n");
    Ok(out)
}

/// (lines of `ours` missing from `theirs`, lines of `theirs` missing from `ours`), each side
/// counted as a multiset of lines.
pub(super) fn line_drift(ours: &[u8], theirs: &[u8]) -> (usize, usize) {
    let lines = |b: &[u8]| -> Vec<Vec<u8>> {
        let b = b.strip_suffix(b"\n").unwrap_or(b);
        if b.is_empty() { Vec::new() } else { b.split(|&c| c == b'\n').map(<[u8]>::to_vec).collect() }
    };
    let mut counts: HashMap<Vec<u8>, isize> = HashMap::new();
    for l in lines(ours) {
        *counts.entry(l).or_default() += 1;
    }
    for l in lines(theirs) {
        *counts.entry(l).or_default() -= 1;
    }
    let plus = counts.values().filter(|&&c| c > 0).sum::<isize>().unsigned_abs();
    let minus = counts.values().filter(|&&c| c < 0).sum::<isize>().unsigned_abs();
    (plus, minus)
}
