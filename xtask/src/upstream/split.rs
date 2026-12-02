//! Split following: places a change to a file the upstream split out of one we still hold whole.
//! The file's history is followed back through exact renames to the commit that created it. The
//! one file that commit took most of its lines from is the donor, and each hunk of the change
//! goes into our copy of the donor where its context occurs exactly once. Any doubt is a refusal.

use std::collections::HashSet;
use std::path::Path;

use anyhow::{Context, Result, bail};

use super::adopt::without_visibility;
use super::follow::follow_log;
use super::git::{cat_blobs, git, git_out, output_with_stdin, prefetch, raw_changes};
use super::pathmap::{PATH_MAP, PathMap, Route};
use super::port::{Change, Local, Split, local_state_at};
use super::shim::our_file;

/// The share of a split file's distinct non-blank lines its donor must have lost in the split.
const DONOR_SHARE: usize = 90;
/// The context lines a pure addition needs on the one side that places it.
const ANCHOR_LINES: usize = 3;

/// One hunk of a unified diff: the text after its second `@@` and its lines, each with its
/// prefix (`' '`, `'-'`, `'+'` or `'\\'`) and its content up to and including the newline.
#[derive(Clone, Debug)]
struct Hunk {
    label: String,
    lines: Vec<(u8, Vec<u8>)>,
}

impl Hunk {
    /// The lines the hunk expects before it applies: context and removed lines.
    fn preimage(&self) -> Vec<&[u8]> {
        self.lines.iter().filter(|(p, _)| *p != b'+').map(|(_, l)| l.as_slice()).collect()
    }

    fn postimage_len(&self) -> usize {
        self.lines.iter().filter(|(p, _)| *p != b'-').count()
    }

    /// The content of the lines with `prefix`, joined.
    fn lines_with(&self, prefix: u8) -> Vec<u8> {
        self.lines.iter().filter(|(p, _)| *p == prefix).flat_map(|(_, l)| l.iter().copied()).collect()
    }
}

/// A hunk placed in our file: it applies at the 0-based line `at`.
#[derive(Debug)]
struct Landed {
    at: usize,
    hunk: Hunk,
}

/// The modified files of the commit whose mapped path we lack in `at`, a commit or tree of ours,
/// and that `follow_renames` did not refuse (`gave_up` holds those it did), by index.
fn unplaced(root: &Path, at: &str, gave_up: &[usize], changes: &[Change]) -> Result<Vec<usize>> {
    let mut wanted = Vec::new();
    for (i, c) in changes.iter().enumerate() {
        if c.status == 'M' && !gave_up.contains(&i) && local_state_at(root, at, &c.ours, "")? == Local::Missing {
            wanted.push(i);
        }
    }
    Ok(wanted)
}

/// To record a port made by hand: each file `unplaced` names that the upstream split out of a file
/// we have takes our copy's path. Any other is left as it is.
pub(super) fn record_splits(
    root: &Path,
    at: &str,
    clone: &Path,
    sha: &str,
    map: &PathMap,
    moved_since: &dyn Fn(&str) -> Result<bool>,
    gave_up: &[usize],
    changes: &mut [Change],
) -> Result<()> {
    for i in unplaced(root, at, gave_up, changes)? {
        if let Ok(ours) = our_copy(root, at, clone, sha, map, moved_since, &changes[i].from)? {
            changes[i].ours = ours;
        }
    }
    Ok(())
}

/// Places each file `unplaced` names, reading our files from `at`. When the upstream split it out
/// of a file we have, its hunks go into our copy, and `split` holds the patch block `mapped_patch`
/// uses in place of the upstream's: the first change on a file of ours carries the block for all
/// of them, the others an empty one. Anything else is refused, naming the file and why. Returns
/// whether there was any such file.
pub(super) fn follow_splits(
    root: &Path,
    at: &str,
    clone: &Path,
    sha: &str,
    map: &PathMap,
    moved_since: &dyn Fn(&str) -> Result<bool>,
    gave_up: &[usize],
    changes: &mut [Change],
    refused: &mut Vec<String>,
) -> Result<bool> {
    let wanted = unplaced(root, at, gave_up, changes)?;
    if wanted.is_empty() {
        return Ok(false);
    }
    let blobs = raw_changes(clone, sha, None)?;
    prefetch(
        clone,
        blobs.iter().filter(|(_, path, ..)| wanted.iter().any(|&i| changes[i].from == *path)).flat_map(|(_, _, pre, post)| [pre.as_str(), post.as_str()]),
    )?;
    // (our file, the changes placed there, all their hunks)
    let mut placed: Vec<(String, Vec<usize>, Vec<Landed>)> = Vec::new();
    for i in wanted {
        let c = &changes[i];
        match place(root, at, clone, sha, map, moved_since, &c.from)? {
            Ok((ours, landed)) => match placed.iter_mut().find(|(o, ..)| *o == ours) {
                Some((_, those, all)) => {
                    those.push(i);
                    all.extend(landed);
                }
                None => placed.push((ours, vec![i], landed)),
            },
            Err(why) => refused.push(format!("{}: we have no {}; {why}", c.from, c.ours)),
        }
    }
    for (ours, those, mut landed) in placed {
        let first = &changes[those[0]].from;
        if let Some(other) = changes.iter().enumerate().find(|(j, o)| !those.contains(j) && o.ours == ours) {
            refused.push(format!("{} and {first} both land on our {ours}", other.1.from));
            continue;
        }
        landed.sort_by_key(|l| l.at);
        if let Some(w) = landed.windows(2).find(|w| w[0].at + w[0].hunk.preimage().len() > w[1].at) {
            refused.push(format!("{first}: split: two hunks overlap at line {} of our {ours}", w[1].at + 1));
            continue;
        }
        let block = patch_block(&ours, &landed);
        let after = match applied(root, at, &ours, &block)? {
            Ok(after) => after,
            Err(why) => {
                refused.push(format!("{first}: split: the hunks placed in our {ours} do not apply: {why}"));
                continue;
            }
        };
        for (n, &i) in those.iter().enumerate() {
            changes[i].ours = ours.clone();
            changes[i].split = Some(Split { block: if n == 0 { block.clone() } else { Vec::new() }, after: after.clone() });
        }
    }
    Ok(true)
}

/// The blob our `ours` in `at` holds once `block` is applied, or what git said when it does not
/// apply. The block goes into an index of its own read from `at`, so our index and working tree
/// are left alone.
fn applied(root: &Path, at: &str, ours: &str, block: &[u8]) -> Result<Result<String, String>> {
    let index = root.join(git_out(root, &["rev-parse", "--git-path", &format!("split-{}.index", std::process::id())])?);
    let result = applied_in(root, &index, at, ours, block);
    let _ = std::fs::remove_file(&index);
    result
}

fn applied_in(root: &Path, index: &Path, at: &str, ours: &str, block: &[u8]) -> Result<Result<String, String>> {
    let run = |args: &[&str], input: Option<&[u8]>| {
        let mut cmd = git(root);
        cmd.env("GIT_INDEX_FILE", index).args(args);
        match input {
            Some(input) => output_with_stdin(&mut cmd, input.to_vec()),
            None => cmd.output().context("could not run git"),
        }
    };
    let said = |out: &std::process::Output| String::from_utf8_lossy(&out.stderr).trim().to_string();
    let read = run(&["read-tree", at], None)?;
    if !read.status.success() {
        bail!("git read-tree {at}: {}", said(&read));
    }
    let apply = run(&["apply", "--cached", "--whitespace=nowarn"], Some(block))?;
    if !apply.status.success() {
        return Ok(Err(said(&apply)));
    }
    let blob = run(&["rev-parse", &format!(":{ours}")], None)?;
    if !blob.status.success() {
        bail!("git rev-parse :{ours} after applying the split block: {}", said(&blob));
    }
    Ok(Ok(String::from_utf8_lossy(&blob.stdout).trim().to_string()))
}

/// Our copy in `at` of the file the upstream split `from` out of, as of `sha`, or why not.
fn our_copy(
    root: &Path,
    at: &str,
    clone: &Path,
    sha: &str,
    map: &PathMap,
    moved_since: &dyn Fn(&str) -> Result<bool>,
    from: &str,
) -> Result<Result<String, String>> {
    let (split, name) = match origin(clone, sha, from)? {
        Ok(origin) => origin,
        Err(why) => return Ok(Err(why)),
    };
    let donor = match donor(clone, &split, &name)? {
        Ok(donor) => donor,
        Err(why) => return Ok(Err(why)),
    };
    let from = format!("upstream split it from {donor} in {split}");
    Ok(match map.route(&donor, moved_since)? {
        Route::To(ours) if local_state_at(root, at, &ours, "")? != Local::Missing => Ok(ours),
        Route::To(ours) => Err(format!("{from}, and we have no {ours} either")),
        Route::Lineage(_) => Err(format!("{from}, which {PATH_MAP} places only by following upstream renames, and a split donor is not followed")),
        Route::NotTaken(why) => Err(format!("{from}, part of a feature we never took: {why}")),
        Route::Refuse(why) => Err(format!("{from}: {why}")),
        Route::Skip => Err(format!("{from}, which {PATH_MAP} skips")),
    })
}

/// Our file that `from`'s change goes into and the change's hunks placed there, or why not.
fn place(
    root: &Path,
    at: &str,
    clone: &Path,
    sha: &str,
    map: &PathMap,
    moved_since: &dyn Fn(&str) -> Result<bool>,
    from: &str,
) -> Result<Result<(String, Vec<Landed>), String>> {
    let ours = match our_copy(root, at, clone, sha, map, moved_since, from)? {
        Ok(ours) => ours,
        Err(why) => return Ok(Err(why)),
    };
    let Some(file) = our_file(root, at, &ours)? else { return Ok(Err(format!("split: our {ours} is not a regular file"))) };
    let lines: Vec<&[u8]> = file.text.split_inclusive(|&b| b == b'\n').collect();
    let diff = git(clone).args(["diff-tree", "-p", "--no-renames", "--no-commit-id", "--no-color", sha, "--", from]).output()?;
    if !diff.status.success() {
        bail!("git diff-tree {sha} -- {from}: {}", String::from_utf8_lossy(&diff.stderr).trim());
    }
    let hunks = hunks(&diff.stdout)?;
    if hunks.is_empty() {
        return Ok(Err(format!("split: {from} has no text hunks to place")));
    }
    let mut landed = Vec::new();
    for (n, hunk) in hunks.into_iter().enumerate() {
        match land(&lines, hunk) {
            Ok(l) => landed.push(l),
            Err(why) => return Ok(Err(format!("split: {from} hunk {} not placed in our {ours}: {why}", n + 1))),
        }
    }
    Ok(Ok((ours, landed)))
}

/// The commit where the history of `path` before `sha` began, following exact renames, and the
/// name the file had there, or why not. A copy is refused: the history before it is that of the
/// file copied, not this one's.
fn origin(clone: &Path, sha: &str, path: &str) -> Result<Result<(String, String), String>> {
    let log = follow_log(clone, "-M100%", &format!("{sha}^"), path)?;
    // A commit id on its own line, then `<status>\t<path>` lines; `R|C<score>\t<old>\t<new>` at a rename or copy.
    let mut commit = "";
    for line in log.lines().filter(|l| !l.is_empty()) {
        match line.split('\t').collect::<Vec<_>>()[..] {
            [id] => commit = id,
            ["A", name] => return Ok(Ok((commit.to_string(), name.to_string()))),
            [status, old, _] if status.starts_with('C') => return Ok(Err(format!("upstream copied it from {old} in {commit}"))),
            _ => {}
        }
    }
    Ok(Err(format!("could not find where upstream's {path} began")))
}

/// The one file `split` modified or deleted that lost at least `DONOR_SHARE` percent of the
/// distinct non-blank lines (whitespace trimmed) `name` had when `split` created it, or why there
/// is not exactly one.
fn donor(clone: &Path, split: &str, name: &str) -> Result<Result<String, String>> {
    let changed = raw_changes(clone, split, None)?;
    let Some((.., blob)) = changed.iter().find(|(status, path, ..)| status == "A" && path == name) else {
        return Ok(Err(format!("upstream's {name} is not added in {split} against its first parent")));
    };
    let sources: Vec<&(String, String, String, String)> = changed.iter().filter(|(status, ..)| status == "M" || status == "D").collect();
    prefetch(clone, sources.iter().flat_map(|(_, _, pre, post)| [pre.as_str(), post.as_str()]).chain([blob.as_str()]))?;
    let is_source = |path: &[u8]| sources.iter().any(|(_, source, ..)| source.as_bytes() == path);
    let created = cat_blobs(clone, [blob.as_str()].into_iter())?.remove(blob).with_context(|| format!("git cat-file: no blob {blob} for {split}:{name}"))?;
    let wanted = trimmed_lines(&created);
    if wanted.is_empty() {
        return Ok(Err(format!("upstream created {name} empty in {split}")));
    }
    let diff = git(clone).args(["diff-tree", "-p", "-U0", "--no-renames", "--no-commit-id", "--no-color", &format!("{split}^"), split]).output()?;
    if !diff.status.success() {
        bail!("git diff-tree -p {split}^ {split}: {}", String::from_utf8_lossy(&diff.stderr).trim());
    }
    let mut donors = Vec::new();
    for (path, patch) in file_patches(&diff.stdout).into_iter().filter(|(path, _)| is_source(path)) {
        let removed: HashSet<Vec<u8>> = hunks(patch)?.iter().flat_map(|h| trimmed_lines(&h.lines_with(b'-'))).collect();
        if wanted.iter().filter(|l| removed.contains(*l)).count() * 100 >= wanted.len() * DONOR_SHARE {
            donors.push(String::from_utf8_lossy(path).into_owned());
        }
    }
    Ok(match donors.as_slice() {
        [donor] => Ok(donor.clone()),
        [] => Err(format!("upstream created {name} in {split}, not by splitting another file")),
        many => Err(format!("upstream split {name} from more than one file in {split}: {}", many.join(", "))),
    })
}

/// The distinct non-blank lines of `text` with surrounding whitespace removed.
fn trimmed_lines(text: &[u8]) -> HashSet<Vec<u8>> {
    text.split(|&b| b == b'\n').map(<[u8]>::trim_ascii).filter(|l| !l.is_empty()).map(<[u8]>::to_vec).collect()
}

/// Each file's part of a `git diff-tree -p` output, by the path it had before (from its
/// `--- a/<path>` line). An added file has no such line and is left out.
fn file_patches(diff: &[u8]) -> Vec<(&[u8], &[u8])> {
    let mut starts: Vec<usize> = Vec::new();
    let mut at = 0;
    for line in diff.split_inclusive(|&b| b == b'\n') {
        if line.starts_with(b"diff --git ") {
            starts.push(at);
        }
        at += line.len();
    }
    starts.push(diff.len());
    starts
        .windows(2)
        .map(|w| &diff[w[0]..w[1]])
        .filter_map(|part| Some((part.split(|&b| b == b'\n').find_map(|line| line.strip_prefix(b"--- a/"))?, part)))
        .collect()
}

/// The hunks of a one-file unified diff, in order.
fn hunks(diff: &[u8]) -> Result<Vec<Hunk>> {
    let mut hunks: Vec<Hunk> = Vec::new();
    for line in diff.split_inclusive(|&b| b == b'\n') {
        if line.starts_with(b"@@ ") {
            let text = String::from_utf8_lossy(line);
            let Some((_, label)) = text[3..].split_once(" @@") else { bail!("unexpected hunk header {}", text.trim_end()) };
            hunks.push(Hunk { label: label.trim_end_matches('\n').to_string(), lines: Vec::new() });
        } else if let (Some(hunk), Some(&prefix)) = (hunks.last_mut(), line.first())
            && matches!(prefix, b' ' | b'-' | b'+' | b'\\')
        {
            hunk.lines.push((prefix, line[1..].to_vec()));
        }
    }
    Ok(hunks)
}

/// Where `hunk` goes in `ours`: where its preimage occurs exactly once. A hunk that only adds one
/// block of lines may instead rest on the context of one side, at least `ANCHOR_LINES` long, when
/// that side alone occurs exactly once; the hunk then keeps that side and takes the lines of ours
/// on the other as context. On failure, why not.
fn land(ours: &[&[u8]], hunk: Hunk) -> Result<Landed, String> {
    if hunk.lines.iter().any(|(p, _)| *p == b'\\') {
        return Err("it touches the end of the upstream file".to_string());
    }
    if hunk.lines.iter().filter(|(p, _)| *p != b' ').all(|(_, l)| header_line(l)) {
        return Err("it changes only the split file's own `use` and `mod` lines".to_string());
    }
    let found = occurrences(ours, &hunk.preimage());
    if let [at] = found[..] {
        return Ok(Landed { at, hunk });
    }
    let first = hunk.lines.iter().position(|(p, _)| *p == b'+');
    let last = hunk.lines.iter().rposition(|(p, _)| *p == b'+');
    let (Some(first), Some(last)) = (first, last) else { return Err(format!("its context occurs {} times", found.len())) };
    let one_addition = hunk.lines.iter().enumerate().all(|(i, (p, _))| *p == if (first..=last).contains(&i) { b'+' } else { b' ' });
    if !found.is_empty() || !one_addition {
        return Err(format!("its context occurs {} times", found.len()));
    }
    let side = |lines: &[(u8, Vec<u8>)]| {
        let context: Vec<&[u8]> = lines.iter().map(|(_, l)| l.as_slice()).collect();
        match occurrences(ours, &context)[..] {
            [at] if context.len() >= ANCHOR_LINES => Some(at),
            _ => None,
        }
    };
    // git apply pins a hunk without context on one side to that end of the file, so our own
    // lines become the context of the side the upstream's does not match.
    let context = |lines: &[&[u8]]| lines.iter().map(|l| (b' ', l.to_vec())).collect::<Vec<_>>();
    let label = hunk.label.clone();
    match (side(&hunk.lines[..first]), side(&hunk.lines[last + 1..])) {
        (Some(at), None) => {
            let end = at + first;
            let mut lines = hunk.lines[..=last].to_vec();
            lines.extend(context(&ours[end..ours.len().min(end + ANCHOR_LINES)]));
            Ok(Landed { at, hunk: Hunk { label, lines } })
        }
        (None, Some(at)) => {
            let start = at.saturating_sub(ANCHOR_LINES);
            let mut lines = context(&ours[start..at]);
            lines.extend_from_slice(&hunk.lines[first..]);
            Ok(Landed { at: start, hunk: Hunk { label, lines } })
        }
        (Some(_), Some(_)) => Err("its context before and after the addition sit apart".to_string()),
        (None, None) => Err(format!("its context occurs 0 times, and neither side of the addition ({ANCHOR_LINES} lines or more) occurs exactly once")),
    }
}

/// Whether a changed line belongs to a file's header: blank, or a `use` or `mod` item.
fn header_line(line: &[u8]) -> bool {
    without_visibility(String::from_utf8_lossy(line).trim()).is_some_and(|item| item.is_empty() || item.starts_with("use ") || item.starts_with("mod "))
}

/// The 0-based lines of `text` where `block` starts; none for an empty block.
fn occurrences(text: &[&[u8]], block: &[&[u8]]) -> Vec<usize> {
    if block.is_empty() {
        return Vec::new();
    }
    text.windows(block.len()).enumerate().filter(|(_, w)| w == &block).map(|(i, _)| i).collect()
}

/// A patch of `ours` holding `landed` (sorted, not overlapping) at their lines. It names no
/// blobs, so `git apply --3way` applies it as it is or not at all.
fn patch_block(ours: &str, landed: &[Landed]) -> Vec<u8> {
    let mut block = format!("diff --git a/{ours} b/{ours}\n--- a/{ours}\n+++ b/{ours}\n").into_bytes();
    let mut shift = 0isize;
    for Landed { at, hunk } in landed {
        let (old, new) = (hunk.preimage().len(), hunk.postimage_len());
        let start = *at as isize + 1;
        block.extend_from_slice(format!("@@ -{start},{old} +{},{new} @@{}\n", start + shift, hunk.label).as_bytes());
        for (prefix, line) in &hunk.lines {
            block.push(*prefix);
            block.extend_from_slice(line);
        }
        shift += new as isize - old as isize;
    }
    block
}

#[cfg(test)]
mod tests;
