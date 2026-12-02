//! `cargo xtask upstream-drift`: how our copy of each mapped directory differs from the upstream's.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use anyhow::{Context, Result, bail};

use super::git::{cat_blobs, resolve_commit, tree_blobs};
use super::markers::review_markers;
use super::pathmap::{PathMap, load_path_maps};
use super::shim::{Shim, load_shim};
use super::{UPSTREAMS, Upstream, by_key};

/// What `upstream-drift` prints.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DriftListing {
    /// Per mapped directory: identical, changed and one-sided files, and line drift.
    Summary,
    /// Per changed file: the lines only we have, most first.
    ByFile,
    /// Changed Rust files that differ from the shimmed upstream only in whitespace outside
    /// literals, trailing commas, top-level `use` order or comments.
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
    let mut upstreams: Vec<&Upstream> = match repo {
        Some(key) => vec![by_key(key).with_context(|| format!("unknown upstream `{key}`"))?],
        None => UPSTREAMS.iter().collect(),
    };
    upstreams.sort_by_key(|u| u.name);
    let mut out = String::from(listing.header());
    let mut unhelpful = Vec::new();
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
        let shim = if matches!(listing, DriftListing::Cosmetic | DriftListing::Shim) { load_shim(root, upstream.key)? } else { Shim::default() };
        let sides = Sides { root, clone: &clone, name: upstream.name };
        let rows = match listing {
            DriftListing::Summary => sides.summary(map, &dirs)?,
            DriftListing::ByFile => sides.by_file(&dirs)?,
            DriftListing::Cosmetic => sides.cosmetic(&dirs, &shim)?,
            DriftListing::Shim => {
                let (rows, keys) = sides.shim(&dirs, &shim)?;
                unhelpful.extend(keys.into_iter().map(|key| format!("- [{}] `{key}`\n", upstream.key)));
                rows
            }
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
    if !unhelpful.is_empty() {
        out.push_str("\nEntries of docs/upstream-idents.toml that bring no more files closer to ours than they move away; remove them:\n");
        out.extend(unhelpful);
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

    /// Changed Rust files that are not the shimmed upstream text but have its cosmetic key, by our
    /// path.
    fn cosmetic(&self, dirs: &[Mapped], shim: &Shim) -> Result<Vec<String>> {
        let changed: Vec<(&Mapped, &str, &str, &str)> =
            dirs.iter().flat_map(|d| d.both().filter(|(p, o, t)| o != t && p.ends_with(".rs")).map(move |(p, o, t)| (d, p, o, t))).collect();
        let (ours, theirs) = self.texts(changed.iter().map(|&(_, _, o, t)| (o, t)))?;
        let mut rows = Vec::new();
        for (d, p, o, t) in changed {
            let upstream = shim.apply(&theirs[t]);
            if ours[o] != upstream && cosmetic_key(&ours[o]) == cosmetic_key(&upstream) {
                rows.push(format!("| {} | {}{p} | {}{p} |", self.name, d.ours, d.dir));
            }
        }
        rows.sort();
        Ok(rows)
    }

    /// Per mapped directory, over the files both sides have: how many are identical and how many
    /// lines they share, against the upstream text as it is and after the ident shim. Also gives
    /// the shim's keys that do not help over all those files (`Shim::unhelpful`).
    fn shim(&self, dirs: &[Mapped], shim: &Shim) -> Result<(Vec<String>, Vec<String>)> {
        let (ours, theirs) = self.texts(dirs.iter().flat_map(|d| d.both().map(|(_, o, t)| (o, t))))?;
        let pairs: Vec<(&[u8], &[u8])> = dirs.iter().flat_map(|d| d.both().map(|(_, o, t)| (ours[o].as_slice(), theirs[t].as_slice()))).collect();
        let unhelpful = shim.unhelpful(&pairs).into_iter().map(str::to_string).collect();
        let rows = dirs
            .iter()
            .map(|d| {
                let (mut identical, mut identical_shim, mut shared, mut shared_shim) = (0, 0, 0, 0);
                for (_, o, t) in d.both() {
                    let (ours, upstream) = (&ours[o], &theirs[t]);
                    let shimmed = shim.apply(upstream);
                    identical += usize::from(ours == upstream);
                    identical_shim += usize::from(*ours == shimmed);
                    shared += shared_lines(ours, upstream);
                    shared_shim += shared_lines(ours, &shimmed);
                }
                let counts = format!("{} | {identical} | {identical_shim} | {shared} | {shared_shim}", d.both().count());
                format!("| {} | {} | {} | {counts} |", self.name, d.dir, d.ours)
            })
            .collect();
        Ok((rows, unhelpful))
    }
}

/// One row per upstream file under a mapped directory that we lack, by upstream path.
fn upstream_only(name: &str, dirs: &[Mapped]) -> Vec<String> {
    let mut rows: Vec<String> =
        dirs.iter().flat_map(|d| d.theirs.keys().filter(|p| !d.mine.contains_key(*p)).map(move |p| format!("| {name} | {}{p} |", d.dir))).collect();
    rows.sort();
    rows
}

/// What is left of a Rust file once whitespace outside literals, comments, trailing commas and the
/// order of top-level `use` items are ignored: the sorted top-level `use` items, each with the
/// outer attributes above it, and the rest. Two files with equal keys differ only in those.
fn cosmetic_key(text: &[u8]) -> (Vec<Vec<u8>>, Vec<u8>) {
    let (mut uses, mut rest, mut attributes) = (Vec::new(), Vec::new(), Vec::new());
    let mut open_use: Option<Vec<u8>> = None;
    for (start, code) in code_lines(text) {
        let ends = code.ends_with(b";");
        match (open_use.as_mut(), start) {
            (Some(item), _) => item.extend(code),
            (None, Start::Use) => open_use = Some([std::mem::take(&mut attributes), code].concat()),
            (None, Start::Attribute) => {
                attributes.extend(code);
                continue;
            }
            (None, Start::Other) => {
                rest.append(&mut attributes);
                rest.extend(code);
                continue;
            }
        }
        if ends {
            uses.extend(open_use.take());
        }
    }
    uses.extend(open_use);
    rest.extend(attributes);
    uses.sort();
    (uses, rest)
}

/// How a line of code outside any brackets starts.
#[derive(Clone, Copy)]
enum Start {
    Use,
    /// An outer attribute (`#[`).
    Attribute,
    Other,
}

/// The code of each line of `text` that has any, with how it starts: comments, whitespace outside
/// literals and trailing commas are dropped, and string and char literals are kept whole. A line
/// break inside parentheses, brackets, a string or a comment joins the lines. A comma before `)`
/// is trailing only after another comma in the same parentheses, so `(x,)` stays a tuple.
fn code_lines(text: &[u8]) -> Vec<(Start, Vec<u8>)> {
    let (mut lines, mut line, mut start) = (Vec::new(), Vec::new(), Start::Other);
    // Each open bracket, with whether a comma has followed it.
    let mut open: Vec<(u8, bool)> = Vec::new();
    let mut i = 0;
    while let Some(&byte) = text.get(i) {
        let rest = &text[i..];
        if byte == b'\n' && !matches!(open.last(), Some((b'(' | b'[', _))) {
            if !line.is_empty() {
                lines.push((start, std::mem::take(&mut line)));
            }
            i += 1;
            continue;
        }
        let skip = trivia_len(rest);
        if skip > 0 {
            i += skip;
            continue;
        }
        let len = literal_len(rest).unwrap_or(1);
        if line.is_empty() {
            start = if !open.is_empty() {
                Start::Other
            } else if is_use(rest) {
                Start::Use
            } else if rest.starts_with(b"#[") {
                Start::Attribute
            } else {
                Start::Other
            };
        }
        match byte {
            b'(' | b'[' | b'{' => open.push((byte, false)),
            b')' | b']' | b'}' => {
                open.pop();
            }
            b',' => {
                let earlier = open.last_mut().is_some_and(|(_, comma)| std::mem::replace(comma, true));
                let trailing = match text.get(next_code(text, i + 1)) {
                    Some(b']' | b'}') => true,
                    Some(b')') => earlier,
                    _ => false,
                };
                if trailing {
                    i += 1;
                    continue;
                }
            }
            _ => {}
        }
        line.extend_from_slice(&rest[..len]);
        i += len;
    }
    if !line.is_empty() {
        lines.push((start, line));
    }
    lines
}

/// The index of the first byte at or after `i` that is neither whitespace nor in a comment.
fn next_code(text: &[u8], mut i: usize) -> usize {
    while let Some(skip) = text.get(i..).map(trivia_len).filter(|&n| n > 0) {
        i += skip;
    }
    i
}

/// The length of the whitespace byte or comment that `code` starts with (a line comment without
/// its newline), or 0.
fn trivia_len(code: &[u8]) -> usize {
    if code.starts_with(b"//") {
        return code.iter().position(|&b| b == b'\n').unwrap_or(code.len());
    }
    if !code.starts_with(b"/*") {
        return usize::from(code.first().is_some_and(u8::is_ascii_whitespace));
    }
    let (mut depth, mut i) = (0, 0);
    while i < code.len() {
        if code[i..].starts_with(b"/*") {
            depth += 1;
            i += 2;
        } else if code[i..].starts_with(b"*/") {
            depth -= 1;
            i += 2;
            if depth == 0 {
                return i;
            }
        } else {
            i += 1;
        }
    }
    code.len()
}

/// The length of the string, raw string or char literal (`b` or `c` prefix included) that `code`
/// starts with, if any. A lifetime is not a literal.
fn literal_len(code: &[u8]) -> Option<usize> {
    let prefix = usize::from(matches!(code.first(), Some(b'b' | b'c')));
    let rest = &code[prefix..];
    let len = match rest.first()? {
        b'"' => {
            let mut i = 1;
            while let Some(&b) = rest.get(i) {
                i += if b == b'\\' { 2 } else { 1 };
                if b == b'"' {
                    break;
                }
            }
            i.min(rest.len())
        }
        b'r' => {
            let hashes = rest[1..].iter().take_while(|&&b| b == b'#').count();
            let body = rest.get(hashes + 2..).filter(|_| rest.get(hashes + 1) == Some(&b'"'))?;
            let close: Vec<u8> = std::iter::once(b'"').chain(std::iter::repeat_n(b'#', hashes)).collect();
            hashes + 2 + body.windows(close.len()).position(|w| w == close).map_or(body.len(), |end| end + close.len())
        }
        b'\'' if rest.get(1) == Some(&b'\\') => rest.get(3..)?.iter().position(|&b| b == b'\'')? + 4,
        b'\'' => {
            let n = match *rest.get(1)? {
                0xF0.. => 4,
                0xE0.. => 3,
                0xC0.. => 2,
                _ => 1,
            };
            (rest.get(n + 1) == Some(&b'\'')).then_some(n + 2)?
        }
        _ => return None,
    };
    Some(prefix + len)
}

/// Whether `code` starts a `use` item (`use`, `pub use`, `pub(crate) use`, ...).
fn is_use(code: &[u8]) -> bool {
    let code = match code.strip_prefix(b"pub") {
        Some(rest) if rest.starts_with(b"(") => rest.iter().position(|&b| b == b')').map_or(rest, |end| &rest[end + 1..]),
        Some(rest) => rest,
        None => code,
    };
    code.trim_ascii_start().starts_with(b"use ")
}

/// How many lines `ours` and `theirs` have in common, each side counted as a multiset of lines
/// (against an empty text, every line of `ours` is missing).
fn shared_lines(ours: &[u8], theirs: &[u8]) -> usize {
    line_drift(ours, b"").0 - line_drift(ours, theirs).0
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

#[cfg(test)]
mod tests;
