//! The ident shim and the per-file merge: an upstream change to a text file of ours is merged with
//! `git merge-file` after docs/upstream-idents.toml has rewritten the upstream's crate paths to ours
//! on both sides of the change, so a renamed crate path is no difference.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;

use anyhow::{Context, Result, bail};

use super::by_key;
use super::drift::line_drift;
use super::git::{cat_blobs, git, git_out, output_with_stdin};

const IDENTS: &str = "docs/upstream-idents.toml";

/// One upstream's table of docs/upstream-idents.toml, longest key first.
#[derive(Debug, Default)]
pub(super) struct Shim {
    renames: Vec<(String, String)>,
}

impl Shim {
    fn new(table: BTreeMap<String, String>) -> Result<Self> {
        if table.contains_key("") {
            bail!("an empty key renames nothing");
        }
        let mut renames: Vec<(String, String)> = table.into_iter().collect();
        renames.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.0.cmp(&b.0)));
        Ok(Shim { renames })
    }

    /// `text` with each key replaced by its value, in one pass from the start that tries the
    /// longest key first, so replaced text is never matched again.
    pub(super) fn apply(&self, text: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(text.len());
        let mut rest = text;
        while let Some(&first) = rest.first() {
            match self.renames.iter().find(|(from, _)| rest.starts_with(from.as_bytes())) {
                Some((from, to)) => {
                    out.extend_from_slice(to.as_bytes());
                    rest = &rest[from.len()..];
                }
                None => {
                    out.push(first);
                    rest = &rest[1..];
                }
            }
        }
        out
    }

    /// The keys that, each applied alone to the upstream's side of `pairs` (our text, the
    /// upstream's), bring no more files closer to ours than they move away, distance counted as
    /// `upstream-drift` counts lines.
    #[cfg_attr(not(test), expect(dead_code, reason = "upstream-drift --shim checks the committed table with it"))]
    pub(super) fn unhelpful(&self, pairs: &[(Vec<u8>, Vec<u8>)]) -> Vec<&str> {
        let distance = |ours: &[u8], theirs: &[u8]| {
            let (plus, minus) = line_drift(ours, theirs);
            plus + minus
        };
        let helps = |rename: &(String, String)| {
            let alone = Shim { renames: vec![rename.clone()] };
            let (mut closer, mut farther) = (0, 0);
            for (ours, theirs) in pairs {
                match distance(ours, &alone.apply(theirs)).cmp(&distance(ours, theirs)) {
                    Ordering::Less => closer += 1,
                    Ordering::Greater => farther += 1,
                    Ordering::Equal => {}
                }
            }
            closer > farther
        };
        self.renames.iter().filter(|rename| !helps(rename)).map(|(from, _)| from.as_str()).collect()
    }
}

/// The shim for upstream `key`. An upstream without a table, or a tree without the file, renames
/// nothing; every table must name a known upstream.
pub(super) fn load_shim(root: &Path, key: &str) -> Result<Shim> {
    let path = root.join(IDENTS);
    if !path.exists() {
        return Ok(Shim::default());
    }
    let mut shims = parse(&std::fs::read_to_string(path).context(IDENTS)?).context(IDENTS)?;
    Ok(shims.remove(key).unwrap_or_default())
}

fn parse(text: &str) -> Result<BTreeMap<String, Shim>> {
    let tables: BTreeMap<String, BTreeMap<String, String>> = toml::from_str(text)?;
    tables
        .into_iter()
        .map(|(key, table)| {
            if by_key(&key).is_none() {
                bail!("unknown upstream `{key}`");
            }
            let shim = Shim::new(table).with_context(|| format!("[{key}]"))?;
            Ok((key, shim))
        })
        .collect()
}

/// How an upstream change to a text file of ours was merged.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Merge {
    /// Ours equalled the upstream's file before the change, once shimmed: ours becomes the
    /// shimmed file after it.
    Pristine,
    /// `git merge-file` merged the change around our local changes.
    Merged,
    /// `git merge-file` left conflict markers.
    Conflict,
}

impl fmt::Display for Merge {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(match self {
            Merge::Pristine => "ours had no local changes once crate paths were rewritten: took the upstream's file",
            Merge::Merged => "merged around our local changes",
            Merge::Conflict => "conflicts with our local changes",
        })
    }
}

/// A committed file of ours: its mode, blob and contents.
pub(super) struct OurFile {
    mode: String,
    id: String,
    text: Vec<u8>,
}

pub(super) fn our_file(root: &Path, path: &str) -> Result<OurFile> {
    let entry = git_out(root, &["ls-tree", "HEAD", "--", path])?;
    let Some((meta, _)) = entry.split_once('\t') else { bail!("{path} is not a committed file") };
    let [mode, "blob", id] = meta.split(' ').collect::<Vec<_>>()[..] else { bail!("{path} is not a committed file: {entry}") };
    let mut blobs = cat_blobs(root, [id].into_iter())?;
    let text = blobs.remove(id).with_context(|| format!("git cat-file did not return {path}"))?;
    Ok(OurFile { mode: mode.to_string(), id: id.to_string(), text })
}

/// What to write for one file; a conflict also keeps the shimmed upstream blobs before and after
/// the change for the index.
pub(super) struct Merged {
    pub(super) merge: Merge,
    text: Vec<u8>,
    conflict: Option<(String, String)>,
}

/// Merges the upstream change `pre` -> `post` into `ours` through `shim`. The shimmed upstream
/// sides go into our object store (unreachable until staged) for `git merge-file`; `labels` name
/// ours, the upstream before and the upstream after in its conflict markers.
pub(super) fn merge(root: &Path, shim: &Shim, ours: &OurFile, pre: &[u8], post: &[u8], labels: [&str; 3]) -> Result<Merged> {
    let (pre, post) = (shim.apply(pre), shim.apply(post));
    if ours.text == pre {
        return Ok(Merged { merge: Merge::Pristine, text: post, conflict: None });
    }
    let (base, theirs) = (write_blob(root, pre)?, write_blob(root, post)?);
    let [our_label, base_label, their_label] = labels;
    let out = git(root)
        .args(["merge-file", "--object-id", "-p", "-L", our_label, "-L", base_label, "-L", their_label, &ours.id, &base, &theirs])
        .output()
        .context("could not run git")?;
    // The exit status is the number of conflicts, at most 127; anything else is an error.
    match out.status.code() {
        Some(0) => Ok(Merged { merge: Merge::Merged, text: out.stdout, conflict: None }),
        Some(1..=127) => Ok(Merged { merge: Merge::Conflict, text: out.stdout, conflict: Some((base, theirs)) }),
        _ => bail!("git merge-file {}: {}", our_label, String::from_utf8_lossy(&out.stderr).trim()),
    }
}

/// Writes a merged file of ours at `path` and stages it; a conflict is staged as `git apply
/// --3way` leaves one, the shimmed upstream before as stage 1, ours as 2, the upstream after as 3.
pub(super) fn write(root: &Path, path: &str, ours: &OurFile, merged: &Merged) -> Result<()> {
    std::fs::write(root.join(path), &merged.text).with_context(|| format!("could not write {path}"))?;
    let Some((base, theirs)) = &merged.conflict else { return git_out(root, &["add", "--", path]).map(drop) };
    let (mode, id) = (&ours.mode, &ours.id);
    // A mode-0 entry removes the staged file before its three stages go in.
    let stages = format!("0 {id}\t{path}\n{mode} {base} 1\t{path}\n{mode} {id} 2\t{path}\n{mode} {theirs} 3\t{path}\n");
    let out = output_with_stdin(git(root).args(["update-index", "--index-info"]), stages.into_bytes())?;
    if !out.status.success() {
        bail!("git update-index {path}: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

fn write_blob(root: &Path, text: Vec<u8>) -> Result<String> {
    let out = output_with_stdin(git(root).args(["hash-object", "-w", "--stdin"]), text)?;
    if !out.status.success() {
        bail!("git hash-object: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Whether git takes the contents for binary: a NUL in the first 8000 bytes.
pub(super) fn is_binary(text: &[u8]) -> bool {
    text[..text.len().min(8000)].contains(&0)
}

#[cfg(test)]
mod tests;
