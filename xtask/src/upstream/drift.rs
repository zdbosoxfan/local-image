//! `cargo xtask upstream-drift`: how our copy of each mapped directory differs from the upstream's.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use anyhow::{Context, Result, bail};

use super::git::{cat_blobs, resolve_commit, tree_blobs};
use super::markers::review_markers;
use super::pathmap::{PathMap, load_path_maps};
use super::{UPSTREAMS, Upstream, by_key};

/// Upstream crate paths and the paths we say instead, per upstream.
const IDENTS: &str = "docs/upstream-idents.toml";

/// What `upstream-drift` prints.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DriftListing {
    /// Per mapped directory: identical, changed and one-sided files, and line drift.
    Summary,
    /// Per changed file: the lines only we have, most first.
    ByFile,
    /// Changed files that differ from the shimmed upstream only in whitespace, `use` order or
    /// comment lines.
    Cosmetic,
    /// Per mapped directory: identical files and shared lines, without and with the ident shim.
    Shim,
    /// Upstream files under mapped directories that we do not have.
    UpstreamOnly,
}

const LISTING_FLAGS: [(&str, DriftListing); 4] = [
    ("--by-file", DriftListing::ByFile),
    ("--cosmetic", DriftListing::Cosmetic),
    ("--shim", DriftListing::Shim),
    ("--list-upstream-only", DriftListing::UpstreamOnly),
];

impl DriftListing {
    /// The listing named by at most one of `--by-file`, `--cosmetic`, `--shim` and
    /// `--list-upstream-only` among `args`; none is the summary.
    pub fn from_args(args: &[String]) -> Result<Self> {
        let named: Vec<DriftListing> = LISTING_FLAGS.iter().filter(|(f, _)| args.iter().any(|a| a == f)).map(|(_, l)| *l).collect();
        match named[..] {
            [] => Ok(DriftListing::Summary),
            [one] => Ok(one),
            _ => bail!("--by-file, --cosmetic, --shim and --list-upstream-only exclude each other"),
        }
    }

    fn header(self) -> &'static str {
        match self {
            DriftListing::Summary => {
                "| Upstream | Upstream dir | Ours | Identical | Changed | Ours only | Upstream only | Lines +ours/-upstream |\n|---|---|---|---|---|---|---|---|\n"
            }
            DriftListing::ByFile => "| Upstream | Our file | Lines only ours | Lines only upstream |\n|---|---|---|---|\n",
            DriftListing::Cosmetic => "| Upstream | Our file | Upstream file |\n|---|---|---|\n",
            DriftListing::Shim => {
                "| Upstream | Upstream dir | Ours | In both | Identical | Identical with shim | Shared lines | Shared lines with shim |\n|---|---|---|---|---|---|---|---|\n"
            }
            DriftListing::UpstreamOnly => "| Upstream | Upstream file |\n|---|---|\n",
        }
    }
}

/// One `map` entry: upstream path → blob at the upstream rev, and ours at `HEAD`, both keyed by
/// the path under the entry.
struct Mapped<'a> {
    dir: &'a str,
    ours: &'a str,
    theirs: BTreeMap<String, String>,
    mine: BTreeMap<String, String>,
}

impl Mapped<'_> {
    /// (path under the entry, our blob, their blob) for each file both sides have.
    fn both(&self) -> impl Iterator<Item = (&str, &str, &str)> {
        self.theirs.iter().filter_map(|(p, t)| self.mine.get(p).map(|o| (p.as_str(), o.as_str(), t.as_str())))
    }
}

/// `cargo xtask upstream-drift`: `listing` of how our committed copy of each mapped directory
/// differs from the upstream at `rev` (default: its review cutoff), as a markdown table. Writes
/// nothing.
pub fn upstream_drift(root: &Path, upstream_dir: &Path, repo: Option<&str>, rev: Option<&str>, listing: DriftListing) -> Result<String> {
    if rev.is_some() && repo.is_none() {
        bail!("--rev needs --repo");
    }
    let maps = load_path_maps(root)?;
    let markers = review_markers(&std::fs::read_to_string(root.join("docs/PORTS.md")).context("docs/PORTS.md")?)?;
    let idents = if matches!(listing, DriftListing::Cosmetic | DriftListing::Shim) { load_idents(root)? } else { BTreeMap::new() };
    let mut upstreams: Vec<&Upstream> = match repo {
        Some(key) => vec![by_key(key).with_context(|| format!("unknown upstream `{key}`"))?],
        None => UPSTREAMS.iter().collect(),
    };
    upstreams.sort_by_key(|u| u.name);
    let mut out = String::from(listing.header());
    for upstream in upstreams {
        let Some(map) = maps.get(upstream.key).filter(|m| !m.map.is_empty() || !m.moved.is_empty()) else { continue };
        let clone = upstream_dir.join(upstream.key);
        let rev = match rev {
            Some(rev) => rev,
            None => markers.get(upstream.key).with_context(|| format!("docs/PORTS.md has no review cutoff for {}", upstream.name))?,
        };
        let rev = resolve_commit(&clone, rev)?;
        let mut dirs = Vec::new();
        for (dir, ours) in &map.map {
            dirs.push(Mapped { dir, ours, theirs: tree_blobs(&clone, &rev, dir)?, mine: tree_blobs(root, "HEAD", ours)? });
        }
        let shim_idents = idents.get(upstream.key).map_or(&[][..], Vec::as_slice);
        let sides = Sides { root, clone: &clone, name: upstream.name };
        let rows = match listing {
            DriftListing::Summary => sides.summary(map, &dirs)?,
            DriftListing::ByFile => sides.by_file(&dirs)?,
            DriftListing::Cosmetic => sides.cosmetic(&dirs, shim_idents)?,
            DriftListing::Shim => sides.shim(&dirs, shim_idents)?,
            DriftListing::UpstreamOnly => upstream_only(upstream.name, &dirs),
        };
        for row in rows {
            out.push_str(&row);
            out.push('\n');
        }
    }
    if listing == DriftListing::Summary {
        out.push_str("\nLines +ours/-upstream counts the lines each side has that the other lacks (not a diff).\n");
    }
    Ok(out)
}

/// Our repository and one upstream's clone, and that upstream's display name for the rows.
struct Sides<'a> {
    root: &'a Path,
    clone: &'a Path,
    name: &'a str,
}

impl Sides<'_> {
    /// The texts of each (our blob, their blob) pair: ours from our repository, theirs from the
    /// clone, each read in one batch.
    fn texts<'b>(&self, pairs: impl IntoIterator<Item = (&'b str, &'b str)>) -> Result<(HashMap<String, Vec<u8>>, HashMap<String, Vec<u8>>)> {
        let pairs: Vec<(&str, &str)> = pairs.into_iter().collect();
        Ok((cat_blobs(self.root, pairs.iter().map(|(o, _)| *o))?, cat_blobs(self.clone, pairs.iter().map(|(_, t)| *t))?))
    }

    fn summary(&self, map: &PathMap, dirs: &[Mapped]) -> Result<Vec<String>> {
        let changed: Vec<(&str, &str, &str)> = dirs.iter().flat_map(|d| d.both().filter(|(_, o, t)| o != t).map(|(_, o, t)| (d.dir, o, t))).collect();
        let (ours, theirs) = self.texts(changed.iter().map(|&(_, o, t)| (o, t)))?;
        let mut lines: BTreeMap<&str, (usize, usize)> = BTreeMap::new();
        for (dir, o, t) in &changed {
            let (plus, minus) = line_drift(&ours[*o], &theirs[*t]);
            let sum = lines.entry(dir).or_default();
            *sum = (sum.0 + plus, sum.1 + minus);
        }
        let mut rows: Vec<(&str, String)> = dirs
            .iter()
            .map(|d| {
                let both = d.both().count();
                let identical = d.both().filter(|(_, o, t)| o == t).count();
                let (plus, minus) = lines.get(d.dir).copied().unwrap_or_default();
                let counts = format!("{identical} | {} | {} | {}", both - identical, d.mine.len() - both, d.theirs.len() - both);
                (d.dir, format!("| {} | {} | {} | {counts} | +{plus}/-{minus} |", self.name, d.dir, d.ours))
            })
            .collect();
        for (dir, m) in &map.moved {
            rows.push((dir, format!("| {} | {dir} | {} | moved to {} at {} | | | | |", self.name, m.ours, m.to, m.at)));
        }
        rows.sort();
        Ok(rows.into_iter().map(|(_, row)| row).collect())
    }

    /// One row per changed file, the most lines only we have first, then by path.
    fn by_file(&self, dirs: &[Mapped]) -> Result<Vec<String>> {
        let changed: Vec<(String, &str, &str)> =
            dirs.iter().flat_map(|d| d.both().filter(|(_, o, t)| o != t).map(|(p, o, t)| (format!("{}{p}", d.ours), o, t))).collect();
        let (ours, theirs) = self.texts(changed.iter().map(|&(_, o, t)| (o, t)))?;
        let mut rows: Vec<(usize, usize, &str)> = changed
            .iter()
            .map(|(path, o, t)| {
                let (plus, minus) = line_drift(&ours[*o], &theirs[*t]);
                (plus, minus, path.as_str())
            })
            .collect();
        rows.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.2.cmp(b.2)));
        Ok(rows.into_iter().map(|(plus, minus, path)| format!("| {} | {path} | {plus} | {minus} |", self.name)).collect())
    }

    /// Changed files that are not the shimmed upstream text but have its cosmetic key, by our
    /// path.
    fn cosmetic(&self, dirs: &[Mapped], idents: &[(String, String)]) -> Result<Vec<String>> {
        let changed: Vec<(&Mapped, &str, &str, &str)> =
            dirs.iter().flat_map(|d| d.both().filter(|(_, o, t)| o != t).map(move |(p, o, t)| (d, p, o, t))).collect();
        let (ours, theirs) = self.texts(changed.iter().map(|&(_, _, o, t)| (o, t)))?;
        let mut rows = Vec::new();
        for (d, p, o, t) in changed {
            let upstream = shim(&theirs[t], idents);
            if ours[o] != upstream && cosmetic_key(&ours[o]) == cosmetic_key(&upstream) {
                rows.push(format!("| {} | {}{p} | {}{p} |", self.name, d.ours, d.dir));
            }
        }
        rows.sort();
        Ok(rows)
    }

    /// Per mapped directory, over the files both sides have: how many are identical and how many
    /// lines they share, against the upstream text as it is and after the ident shim.
    fn shim(&self, dirs: &[Mapped], idents: &[(String, String)]) -> Result<Vec<String>> {
        let (ours, theirs) = self.texts(dirs.iter().flat_map(|d| d.both().map(|(_, o, t)| (o, t))))?;
        Ok(dirs
            .iter()
            .map(|d| {
                let (mut identical, mut identical_shim, mut shared, mut shared_shim) = (0, 0, 0, 0);
                for (_, o, t) in d.both() {
                    let (ours, upstream) = (&ours[o], &theirs[t]);
                    let shimmed = shim(upstream, idents);
                    identical += usize::from(ours == upstream);
                    identical_shim += usize::from(*ours == shimmed);
                    shared += shared_lines(ours, upstream);
                    shared_shim += shared_lines(ours, &shimmed);
                }
                let counts = format!("{} | {identical} | {identical_shim} | {shared} | {shared_shim}", d.both().count());
                format!("| {} | {} | {} | {counts} |", self.name, d.dir, d.ours)
            })
            .collect())
    }
}

/// One row per upstream file under a mapped directory that we lack, by upstream path.
fn upstream_only(name: &str, dirs: &[Mapped]) -> Vec<String> {
    let mut rows: Vec<String> =
        dirs.iter().flat_map(|d| d.theirs.keys().filter(|p| !d.mine.contains_key(*p)).map(move |p| format!("| {name} | {}{p} |", d.dir))).collect();
    rows.sort();
    rows
}

/// Upstream key → (upstream ident, ours) pairs from docs/upstream-idents.toml, longest upstream
/// ident first. No file means no idents.
fn load_idents(root: &Path) -> Result<BTreeMap<String, Vec<(String, String)>>> {
    let text = match std::fs::read_to_string(root.join(IDENTS)) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(e) => return Err(e).context(IDENTS),
    };
    let tables: BTreeMap<String, BTreeMap<String, String>> = toml::from_str(&text).context(IDENTS)?;
    tables
        .into_iter()
        .map(|(key, idents)| {
            if by_key(&key).is_none() {
                bail!("{IDENTS}: unknown upstream `{key}`");
            }
            if idents.contains_key("") {
                bail!("{IDENTS}: [{key}] has an empty ident");
            }
            let mut pairs: Vec<(String, String)> = idents.into_iter().collect();
            pairs.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.0.cmp(&b.0)));
            Ok((key, pairs))
        })
        .collect()
}

/// `text` with each upstream ident replaced by ours in one pass from the left, trying the longest
/// ident first at each position, so a replacement is never rewritten again.
fn shim(text: &[u8], idents: &[(String, String)]) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    let mut rest = text;
    while let Some(&byte) = rest.first() {
        match idents.iter().find(|(from, _)| rest.starts_with(from.as_bytes())) {
            Some((from, to)) => {
                out.extend_from_slice(to.as_bytes());
                rest = &rest[from.len()..];
            }
            None => {
                out.push(byte);
                rest = &rest[1..];
            }
        }
    }
    out
}

/// What is left of a source file once whitespace, trailing commas, comment lines and `use` order
/// are ignored: the sorted `use` items and the rest, both with all whitespace removed and without
/// a comma before a closing bracket. Two files with equal keys differ only in those.
fn cosmetic_key(text: &[u8]) -> (Vec<Vec<u8>>, Vec<u8>) {
    let (mut uses, mut rest) = (Vec::new(), Vec::new());
    let mut open_use: Option<Vec<u8>> = None;
    let mut in_block_comment = false;
    for line in lines(text) {
        let line = line.trim_ascii();
        let closes_block = line.windows(2).any(|w| w == b"*/");
        if in_block_comment || line.starts_with(b"/*") {
            in_block_comment = !closes_block;
            continue;
        }
        if line.is_empty() || line.starts_with(b"//") {
            continue;
        }
        let squeezed = line.iter().copied().filter(|b| !b.is_ascii_whitespace());
        match open_use.as_mut() {
            Some(item) => item.extend(squeezed),
            None if is_use(line) => open_use = Some(squeezed.collect()),
            None => {
                rest.extend(squeezed);
                continue;
            }
        }
        if line.ends_with(b";") {
            uses.extend(open_use.take());
        }
    }
    uses.extend(open_use);
    let mut uses: Vec<Vec<u8>> = uses.into_iter().map(|u| without_trailing_commas(&u)).collect();
    uses.sort();
    (uses, without_trailing_commas(&rest))
}

/// `squeezed` (text without whitespace) without each comma that directly precedes `)`, `]` or `}`.
fn without_trailing_commas(squeezed: &[u8]) -> Vec<u8> {
    let closes = |b: Option<&u8>| matches!(b, Some(b')' | b']' | b'}'));
    squeezed.iter().enumerate().filter(|&(i, &b)| !(b == b',' && closes(squeezed.get(i + 1)))).map(|(_, &b)| b).collect()
}

/// Whether a trimmed line starts a `use` item (`use`, `pub use`, `pub(crate) use`, ...).
fn is_use(line: &[u8]) -> bool {
    let line = match line.strip_prefix(b"pub") {
        Some(rest) if rest.starts_with(b"(") => rest.iter().position(|&b| b == b')').map_or(rest, |end| &rest[end + 1..]),
        Some(rest) => rest,
        None => line,
    };
    line.trim_ascii_start().starts_with(b"use ")
}

/// The lines of `text`, without a final empty line after its last newline.
fn lines(text: &[u8]) -> impl Iterator<Item = &[u8]> {
    let text = text.strip_suffix(b"\n").unwrap_or(text);
    text.split(|&c| c == b'\n').filter(move |_| !text.is_empty())
}

/// How many lines `ours` and `theirs` have in common, each side counted as a multiset of lines.
fn shared_lines(ours: &[u8], theirs: &[u8]) -> usize {
    lines(ours).count() - line_drift(ours, theirs).0
}

/// (lines of `ours` missing from `theirs`, lines of `theirs` missing from `ours`), each side
/// counted as a multiset of lines.
fn line_drift(ours: &[u8], theirs: &[u8]) -> (usize, usize) {
    let mut counts: HashMap<&[u8], isize> = HashMap::new();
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

#[cfg(test)]
mod tests;
