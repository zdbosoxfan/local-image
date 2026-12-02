//! Following upstream renames: placing a change to a file the upstream renamed, or added to a
//! directory it moved, after we took it, at our file under the earlier name. Every doubt about
//! which file an earlier name held is a refusal.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::Path;

use anyhow::{Context, Result, bail};

use super::git::{
    RAW, diff_line, diff_tree_stdin, files_under, git, git_out, has_path, in_a_parent, is_ancestor, output_with_stdin, paired, prefetch, raw_by_commit,
    raw_changes,
};
use super::pathmap::{PATH_MAP, PathMap, Route};
use super::port::{Change, Local, local_state_at};

/// A file of the commit placed by following an upstream rename: `from`, its path in the commit,
/// had the earlier name `before`; for a new file, `before` is the directory the upstream moved to
/// `now`.
#[derive(Debug)]
pub struct Followed {
    pub from: String,
    pub before: String,
    pub now: Option<String>,
}

impl fmt::Display for Followed {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match &self.now {
            None => write!(f, "followed upstream rename {} -> {}", self.before, self.from),
            Some(now) => write!(f, "followed upstream rename {} -> {now} for {}", self.before, self.from),
        }
    }
}

/// The directory of `path`, with its trailing slash; `""` at the root.
fn parent(path: &str) -> &str {
    path.rfind('/').map_or("", |i| &path[..=i])
}

/// Places the files upstream moved after we took them. A modified or deleted file whose mapped path
/// we lack goes to our file under one of its earlier upstream names. A new file in a directory a
/// traced file moved into is placed by the map when we have that directory and the upstream had
/// it before the move. Otherwise the file follows the move only if the upstream moved the whole
/// directory in one step and we have no file at the followed path; else it is refused. Two
/// candidates are refused, naming both, and so are two changes that land on one file of ours.
/// A modified or deleted lineage file is always traced, and refused when no earlier name leads to
/// a file of ours; a new one that follows no move needs the directory its mapped path is in, and
/// no file of ours at that path.
/// Our files are read from `our_tree`, a commit or tree of ours. Adds each file it places to `followed`
/// as it finds it. Returns the indices of the modified or deleted files it refused for their
/// earlier names, and whether it looked at more of our tree than the mapped paths of the changes:
/// earlier names or directories.
pub(super) fn follow_renames(
    root: &Path,
    our_tree: &str,
    clone: &Path,
    sha: &str,
    map: &PathMap,
    moved_since: &dyn Fn(&str) -> Result<bool>,
    changes: &mut [Change],
    refused: &mut Vec<String>,
    followed: &mut Vec<Followed>,
) -> Result<(Vec<usize>, bool)> {
    let missing = |ours: &str| -> Result<bool> { Ok(local_state_at(root, our_tree, ours, "")? == Local::Missing) };
    let (mut moves, mut gave_up, mut traced): (Vec<DirMove>, Vec<usize>, bool) = (Vec::new(), Vec::new(), false);
    for (i, c) in changes.iter_mut().enumerate().filter(|(_, c)| c.status != 'A') {
        // A lineage file's mapped path may hold another file of the same name: only its renames
        // say which file of ours it is.
        if !c.lineage && !missing(&c.ours)? {
            continue;
        }
        traced = true;
        let names = match earlier_names(root, our_tree, clone, sha, map, moved_since, &c.from)? {
            Ok(names) => names,
            Err(why) => {
                refused.push(format!("{}: {why}", c.from));
                gave_up.push(i);
                continue;
            }
        };
        match names.as_slice() {
            [] if c.lineage => {
                refused.push(format!("{}: {PATH_MAP} places it only by its upstream renames, and none leads to a file of ours", c.from));
                gave_up.push(i);
            }
            [] => {}
            [Earlier { name: before, ours, moved_in }] => {
                followed.push(Followed { from: c.from.clone(), before: before.clone(), now: None });
                if let Some((at, from)) = moved_in {
                    let (now, before) = (parent(&c.from).to_string(), parent(before).to_string());
                    moves.push(DirMove { now, before, at: at.clone(), from: from.clone() });
                }
                c.ours = ours.clone();
            }
            many => {
                let names: Vec<String> = many.iter().map(|e| format!("{} (our {})", e.name, e.ours)).collect();
                refused.push(format!("{}: earlier upstream names match more than one file of ours: {}", c.from, names.join(", ")));
                gave_up.push(i);
            }
        }
    }
    for c in changes.iter_mut().filter(|c| c.status == 'A') {
        let Some(now) = moves.iter().map(|m| &m.now).filter(|now| c.from.starts_with(now.as_str())).max_by_key(|now| now.len()) else {
            if c.lineage {
                traced = true;
                if !has_path(root, our_tree, parent(&c.ours))? {
                    refused.push(format!("{}: a new file we would place in {}, which we do not have", c.from, parent(&c.ours)));
                } else if !missing(&c.ours)? {
                    refused.push(format!("{}: a new file, and our {} is another file: {PATH_MAP} places it only by its upstream renames", c.from, c.ours));
                }
            }
            continue;
        };
        let into_now: Vec<&DirMove> = moves.iter().filter(|m| m.now == *now).collect();
        let mut befores: Vec<&str> = into_now.iter().map(|m| m.before.as_str()).collect();
        befores.sort_unstable();
        befores.dedup();
        let [before] = befores.as_slice() else {
            refused.push(format!("{}: upstream renamed {now} from more than one directory: {}", c.from, befores.join(", ")));
            continue;
        };
        let rest = &c.from[now.len()..];
        // The map places the file under our copy of `now`. That is right when we have that
        // directory and the upstream had it before each move into it; otherwise ours may be a
        // directory of our own, or a stale copy of one the upstream dropped, and not `now`.
        let Some(ours_now) = c.ours.strip_suffix(rest) else { continue };
        if has_path(root, our_tree, ours_now)? && had_before_moves(clone, &into_now, now)? {
            continue;
        }
        if let Some(why) = partial_dir_move(clone, sha, &into_now, before, now)? {
            refused.push(format!("{}: {why}; place it by hand", c.from));
            continue;
        }
        let renamed = format!("{before}{rest}");
        match map.route(&renamed, moved_since)? {
            Route::To(ours) if !missing(&ours)? => {
                refused.push(format!("{}: following upstream rename {before} -> {now} lands on our {ours}, which we already have", c.from));
            }
            Route::To(ours) => {
                followed.push(Followed { from: c.from.clone(), before: before.to_string(), now: Some(now.clone()) });
                c.ours = ours;
            }
            _ => refused.push(format!("{}: upstream renamed {before} to {now}, and {PATH_MAP} cannot place {renamed}", c.from)),
        }
    }
    // The map gives each file of ours one upstream source; a followed name could give it two.
    for (i, c) in changes.iter().enumerate() {
        if let Some(other) = changes[..i].iter().find(|o| o.ours == c.ours) {
            refused.push(format!("{} and {} both land on our {}", other.from, c.from, c.ours));
        }
    }
    Ok((gave_up, traced))
}

/// Whether the upstream had `now` just before each of `moves` into it.
fn had_before_moves(clone: &Path, moves: &[&DirMove], now: &str) -> Result<bool> {
    for m in moves {
        if !has_path(clone, &format!("{}^", m.at), now)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// A traced file's move from the directory of its earlier name, ours, into another one.
struct DirMove {
    /// The upstream directory the file is in now, and the one its earlier name is in.
    now: String,
    before: String,
    /// The commit that moved the file into `now`, and the directory it left in that commit.
    at: String,
    from: String,
}

/// Why a new file in `now` cannot follow the traced files that moved there from `before`: the
/// upstream did not move all of `before` straight into `now`, in one commit, into a directory it
/// did not have, and add nothing to `before` since, nor move or copy anything else into `now`
/// after that commit, up to and including `sha` (a directory moved in may be one of ours). Nor
/// may a line that does not descend from that commit have had `now`, or moved or deleted any of
/// `before`: a merge may bring in its files, or keep `before`'s in two places.
fn partial_dir_move(clone: &Path, sha: &str, moves: &[&DirMove], before: &str, now: &str) -> Result<Option<String>> {
    for m in moves {
        if let Some((commit, old)) = moved_into_since(clone, &m.at, sha, now)? {
            return Ok(Some(format!("upstream moved {old} into {now} in {commit}, after it moved {before} there in {}", m.at)));
        }
        if m.from != before {
            return Ok(Some(format!("upstream moved files from {before} into {now} by way of {}", m.from)));
        }
        // A file moved into a directory the upstream already had says nothing of the rest of it.
        if has_path(clone, &format!("{}^", m.at), now)? {
            return Ok(Some(format!("upstream moved files from {before} into {now}, which it already had before {}", m.at)));
        }
        let since = format!("{}..{sha}^", m.at);
        let descendants = git_out(clone, &["rev-list", "--ancestry-path", &since])?;
        let descendants: HashSet<&str> = descendants.lines().collect();
        let touched = git_out(clone, &["rev-list", "--full-history", &since, "--", now])?;
        let beside: Vec<&str> = touched.lines().filter(|commit| !descendants.contains(commit)).collect();
        if !beside.is_empty() {
            return Ok(Some(format!(
                "upstream also had {now} in {}, on a line that does not descend from {}, where it moved {before} there",
                beside.join(", "),
                m.at
            )));
        }
        let split = removers(clone, &since, before)?;
        if !split.is_empty() {
            return Ok(Some(format!("upstream also moved or deleted files of {before} in {}, besides moving it into {now} in {}", split.join(", "), m.at)));
        }
        if !moved_whole(clone, &m.at, before, now)? {
            return Ok(Some(format!("upstream moved files from {before} into {now} in {}, but not all of {before}", m.at)));
        }
    }
    if files_under(clone, &format!("{sha}^"), before)?.iter().any(|p| !p.starts_with(now)) {
        return Ok(Some(format!("upstream moved files from {before} into {now}, which we lack, but not all of {before}")));
    }
    Ok(None)
}

/// A commit after `at`, up to `sha`, that moved or copied a file from outside `now` into it, with
/// that file's old path. Only commits that descend from `at` count, each diffed against its first
/// parent that is `at` or descends from it: a merge of a branch cut before `at` would otherwise
/// show `at`'s own moves again. Blob ids find exact moves and copies. Git pairs by content only
/// the files a commit added to `now` with those it deleted outside it, and their blobs come in one
/// batch: in a blob-less clone, pairing whole commits since `at` would download most of what they
/// changed, one commit at a time. A similar copy is not sought: it leaves its source in place, so
/// `now` holds no other directory's file.
fn moved_into_since(clone: &Path, at: &str, sha: &str, now: &str) -> Result<Option<(String, String)>> {
    let path = git_out(clone, &["rev-list", "--ancestry-path", "--parents", &format!("{at}..{sha}")])?;
    let on_path: HashSet<&str> = path.lines().filter_map(|line| line.split(' ').next()).chain([at]).collect();
    let mut pairs = String::new();
    for line in path.lines() {
        let mut ids = line.split(' ');
        let commit = ids.next().unwrap_or_default();
        let parent = ids.find(|p| on_path.contains(p)).with_context(|| format!("{commit} descends from {at} through none of its parents"))?;
        pairs.push_str(&format!("{commit} {parent}\n"));
    }
    let raw = diff_tree_stdin(clone, &RAW, pairs)?;
    // (commit, files added to `now`, files deleted outside it), each file as (path, blob).
    let mut similar = Vec::new();
    for (commit, changes) in raw_by_commit(&raw)? {
        let added: Vec<(&str, &str)> =
            changes.iter().filter(|(status, name, ..)| *status == "A" && name.starts_with(now)).map(|&(_, name, _, post)| (name, post)).collect();
        if added.is_empty() {
            continue;
        }
        let sources = changes.iter().filter(|(status, name, ..)| (*status == "D" || *status == "M") && !name.starts_with(now));
        if let Some((_, name, ..)) = sources.clone().find(|(_, _, pre, _)| added.iter().any(|(_, post)| post == pre)) {
            return Ok(Some((commit.to_string(), name.to_string())));
        }
        let deleted: Vec<(&str, &str)> = sources.filter(|(status, ..)| *status == "D").map(|&(_, name, pre, _)| (name, pre)).collect();
        if !deleted.is_empty() {
            similar.push((commit, added, deleted));
        }
    }
    if similar.is_empty() {
        return Ok(None);
    }
    prefetch(clone, similar.iter().flat_map(|(_, added, deleted)| added.iter().chain(deleted).map(|&(_, blob)| blob)))?;
    // Two flat trees per commit, the deleted files and the added ones, under names that say which
    // commit and file each is, so that git pairs by content and within one commit only.
    let mut entries = String::new();
    for (i, (_, added, deleted)) in similar.iter().enumerate() {
        for (side, files) in [("d", deleted), ("a", added)] {
            for (j, (_, blob)) in files.iter().enumerate() {
                entries.push_str(&format!("100644 blob {blob}\t{i}{side}{j}\n"));
            }
            entries.push('\n');
        }
    }
    let trees = mktrees(clone, entries)?;
    if trees.len() != 2 * similar.len() {
        bail!("git mktree made {} trees for {} pairs", trees.len(), similar.len());
    }
    let pairs: String = trees.chunks(2).map(|pair| format!("{}\n", pair.join(" "))).collect();
    let renames = diff_tree_stdin(clone, &["-M", "--diff-filter=R", "--name-status"], pairs)?;
    // `<tree> <tree>\n` before each pair's first entry, then `R<score>\0<old>\0<new>\0` per rename.
    let mut fields = renames.split('\0').filter(|f| !f.is_empty());
    while let Some(field) = fields.next() {
        if !field.rsplit('\n').next().unwrap_or_default().starts_with('R') {
            continue;
        }
        let (Some(old), Some(_)) = (fields.next(), fields.next()) else { bail!("unexpected git diff-tree entry {field}") };
        // `<commit index>d<file index>`
        let file = old.split_once('d').and_then(|(i, j)| {
            let (commit, _, deleted) = similar.get(i.parse::<usize>().ok()?)?;
            Some((commit, deleted.get(j.parse::<usize>().ok()?)?.0))
        });
        let Some((commit, name)) = file else { bail!("unexpected git pairing {old}") };
        return Ok(Some((commit.to_string(), name.to_string())));
    }
    Ok(None)
}

/// The trees `git mktree --batch` makes from `entries`, one per blank-line-separated group of
/// `<mode> <type> <object>\t<name>` lines, in order. Objects the clone lacks are allowed.
fn mktrees(clone: &Path, entries: String) -> Result<Vec<String>> {
    let out = output_with_stdin(git(clone).args(["mktree", "--missing", "--batch"]), entries.into_bytes())?;
    if !out.status.success() {
        bail!("git mktree: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).lines().map(str::to_string).collect())
}

/// Whether `at` renamed every file under `before` to the same name under `now`.
fn moved_whole(clone: &Path, at: &str, before: &str, now: &str) -> Result<bool> {
    let renames: Vec<(char, String, String)> = paired(clone, at, "-M")?.into_iter().filter(|(status, ..)| *status == 'R').collect();
    let files = files_under(clone, &format!("{at}^"), before)?;
    Ok(files.iter().all(|f| renames.iter().any(|(_, old, new)| old == f && new.strip_prefix(now) == f.strip_prefix(before))))
}

/// The commits in `range`, on every line, that removed a file at or under `path` against each of
/// their parents: deleted it or moved it away themselves. A merge that only carries a removal in
/// from one side still has the file in another parent, so it is not one.
fn removers(clone: &Path, range: &str, path: &str) -> Result<Vec<String>> {
    let log = git_out(clone, &["log", "--full-history", "--format=%H %P", range, "--", path])?;
    // A root commit has no parent to remove a file from.
    let commits: Vec<Vec<&str>> = log.lines().map(|line| line.split_whitespace().collect::<Vec<_>>()).filter(|ids| ids.len() > 1).collect();
    if commits.is_empty() {
        return Ok(Vec::new());
    }
    let lines: String = commits.iter().flat_map(|ids| ids[1..].iter().map(|parent| diff_line(ids[0], Some(parent)))).collect();
    // `--always` keeps an empty diff, so that each commit and parent has an entry.
    let mut args = vec!["--always"];
    args.extend(RAW);
    args.extend(["--", path]);
    let raw = diff_tree_stdin(clone, &args, lines)?;
    let mut diffs = raw_by_commit(&raw)?.into_iter();
    let mut found = Vec::new();
    for ids in &commits {
        // The files every parent so far had and the commit lacks.
        let mut gone: Option<HashSet<&str>> = None;
        for parent in &ids[1..] {
            let (_, changes) = diffs.next().with_context(|| format!("git diff-tree skipped {} against {parent}", ids[0]))?;
            let deleted = changes.iter().filter(|(status, ..)| *status == "D").map(|&(_, name, ..)| name);
            gone = Some(match gone {
                None => deleted.collect(),
                Some(gone) => deleted.filter(|name| gone.contains(name)).collect(),
            });
        }
        if gone.is_some_and(|gone| !gone.is_empty()) {
            found.push(ids[0].to_string());
        }
    }
    Ok(found)
}

/// Downloads in one batch the blobs `replaced` compares for each (commit, parent, path) of `steps`.
fn prefetch_replaced(clone: &Path, steps: &[(&str, Option<&str>, &str)]) -> Result<()> {
    if steps.is_empty() {
        return Ok(());
    }
    let lines: String = steps.iter().map(|&(commit, parent, _)| diff_line(commit, parent)).collect();
    let raw = diff_tree_stdin(clone, &RAW, lines)?;
    let mut ids = Vec::new();
    for (commit, changes) in raw_by_commit(&raw)? {
        let merge = steps.iter().any(|&(c, parent, _)| c == commit && parent.is_some());
        for (status, name, pre, post) in changes {
            let checked = status == "M" && steps.iter().any(|&(c, _, path)| c == commit && path == name);
            // The rivals `replaced` pairs: as there, only deleted files for a merge.
            if checked || status == "D" || (status == "M" && !merge) {
                ids.push(pre);
            }
            if checked {
                ids.push(post);
            }
        }
    }
    prefetch(clone, ids)
}

/// Why the walk's rename of `old` to `new` in `commit` cannot be trusted. `--follow` pairs each
/// name on its own, so it calls a copy a rename when the source was renamed elsewhere in the same
/// commit. The rename holds only when git, pairing the whole commit with copies found, renames
/// `old` to `new` and to nothing else, and no other file the commit moved or deleted had `old`'s
/// content: git pairs identical files by name order, so either could be `new`.
fn rename_doubt(clone: &Path, commit: &str, old: &str, new: &str) -> Result<Option<String>> {
    let changes = raw_changes(clone, commit, None)?;
    let gone = |name: &str| changes.iter().find(|(status, n, ..)| status == "D" && n == name).map(|(_, _, pre, _)| pre.as_str());
    if let Some(blob) = gone(old)
        && let Some((_, twin, ..)) = changes.iter().find(|(status, n, pre, _)| status == "D" && n != old && pre == blob)
    {
        return Ok(Some(format!("in {commit} upstream moved or deleted both {old} and {twin}, which had the same content; either may be {new}; port by hand")));
    }
    if let Some(twin) = near_twin(clone, &changes, old, new)? {
        return Ok(Some(format!(
            "in {commit} upstream moved or deleted both {old} and {twin}, which are as like {new} as each other; either may be it; port by hand"
        )));
    }
    let from_old: Vec<(char, String, String)> = paired(clone, commit, "-C")?.into_iter().filter(|(_, o, _)| o == old).collect();
    if let [(status, _, to)] = from_old.as_slice()
        && *status == 'R'
        && to == new
    {
        return Ok(None);
    }
    let to: Vec<String> = from_old.iter().map(|(status, _, to)| format!("{to} ({})", if *status == 'R' { "rename" } else { "copy" })).collect();
    let to = if to.is_empty() { "no file".to_string() } else { to.join(", ") };
    Ok(Some(format!("in {commit} upstream's {old} became {to}, not {new} alone; {new} may be a copy; port by hand")))
}

/// Another file of `changes` (one commit's, without rename pairing) that the commit deleted and
/// that git scores at least as like `new` as `old`: git breaks a tie by order, so it may pair
/// `new` with the wrong one. An exact rename has no such rival but an identical file, which the
/// caller checks. Each score comes from a pair of one-file trees, all in one batch.
fn near_twin(clone: &Path, changes: &[(String, String, String, String)], old: &str, new: &str) -> Result<Option<String>> {
    let blob = |status: &str, name: &str| changes.iter().find(|(s, n, ..)| s == status && n == name).map(|(_, _, pre, post)| (pre.as_str(), post.as_str()));
    let (Some((pre, _)), Some((_, post))) = (blob("D", old), blob("A", new)) else { return Ok(None) };
    if pre == post {
        return Ok(None);
    }
    let rivals: Vec<(&str, &str)> =
        changes.iter().filter(|(status, name, ..)| status == "D" && name != old).map(|(_, name, pre, _)| (name.as_str(), pre.as_str())).collect();
    if rivals.is_empty() {
        return Ok(None);
    }
    prefetch(clone, rivals.iter().map(|&(_, blob)| blob).chain([pre, post]))?;
    // `old` first, then each rival, each as `o` against `new` as `n`.
    let mut entries = String::new();
    for source in [pre].into_iter().chain(rivals.iter().map(|&(_, blob)| blob)) {
        entries.push_str(&format!("100644 blob {source}\to\n\n100644 blob {post}\tn\n\n"));
    }
    let pairs: String = mktrees(clone, entries)?.chunks(2).map(|pair| format!("{}\n", pair.join(" "))).collect();
    let diff = diff_tree_stdin(clone, &["-M", "--name-status"], pairs)?;
    // Per pair `<tree> <tree>\n`, then `R<score>\0o\0n\0`, or `D\0o\0A\0n\0` below 50%.
    let mut scores: Vec<u32> = Vec::new();
    let mut fields = diff.split('\0').filter(|f| !f.is_empty());
    while let Some(field) = fields.next() {
        let (header, status) = field.rsplit_once('\n').map_or((false, field), |(_, status)| (true, status));
        if header {
            scores.push(0);
        }
        // A rename names two paths, a deletion or an addition one.
        if let Some(score) = status.strip_prefix('R') {
            let last = scores.last_mut().with_context(|| format!("unexpected git diff-tree entry {field}"))?;
            *last = score.parse().with_context(|| format!("unexpected git diff-tree entry {field}"))?;
            fields.next();
        }
        fields.next();
    }
    let [score, rival_scores @ ..] = scores.as_slice() else { bail!("git diff-tree scored no pairs") };
    if rival_scores.len() != rivals.len() {
        bail!("git diff-tree scored {} pairs for {} rivals", rival_scores.len(), rivals.len());
    }
    Ok(rival_scores.iter().zip(&rivals).find(|(rival, _)| *rival >= score).map(|(_, (name, _))| name.to_string()))
}

/// How `commit` replaced the file at `path` against `parent` (its first parent when `None`), when
/// it did: `path`'s new content is exactly that of another file before the commit (`cp`, `git mv
/// -f`, or two files swapping contents), or git pairs it with another file the commit modified or
/// deleted over `path`'s own old content, or with nothing (a rewrite), or `path` changed between a
/// file and a symlink. Each shows as a modification, so `--follow` walks on into the history of a
/// file `path` no longer holds. Only exact copies are sought among the files the commit left
/// alone: in a blob-less clone, pairing by similarity would download all of them. Against a
/// parent named for a merge, only the files the merge deleted are rivals, not those it modified:
/// those hold all the work of the other side, too many blobs to download.
fn replaced(clone: &Path, commit: &str, parent: Option<&str>, path: &str) -> Result<Option<String>> {
    let changes = raw_changes(clone, commit, parent)?;
    let Some((status, _, pre, post)) = changes.iter().find(|(status, name, ..)| (status == "M" || status == "T") && name == path) else { return Ok(None) };
    // A symlink's blob is its target, so nothing ties the file on either side of the change.
    if status == "T" {
        return Ok(Some(format!("changed the type of {path}")));
    }
    if pre != post {
        let before = parent.map_or_else(|| format!("{commit}^"), str::to_string);
        let tree = git_out(clone, &["ls-tree", "-r", "-z", "--full-tree", &before])?;
        // `<mode> <type> <object>\t<path>`
        let copied = tree.split('\0').filter_map(|entry| entry.split_once('\t')).find(|(meta, name)| {
            let [_, kind, object] = meta.split(' ').collect::<Vec<_>>()[..] else { return false };
            kind == "blob" && object == post && *name != path
        });
        if let Some((_, name)) = copied {
            return Ok(Some(format!("overwrote {path} with {name}")));
        }
    }
    // A file with the same old content is no rival: nothing tells the two apart.
    let others: Vec<(&str, &str)> = changes
        .iter()
        .filter(|(status, name, blob, _)| (status == "D" || (status == "M" && parent.is_none())) && name != path && blob != pre)
        .map(|(_, name, blob, _)| (name.as_str(), blob.as_str()))
        .collect();
    // Neutral names, so that git pairs by content alone.
    let rivals: String = others.iter().enumerate().map(|(i, (_, blob))| format!("100644 blob {blob}\tother{i}\n")).collect();
    let trees = mktrees(clone, format!("100644 blob {pre}\told\n{rivals}\n100644 blob {post}\tnew\n"))?;
    let [old, new] = trees.as_slice() else { bail!("git mktree made {} trees for 2", trees.len()) };
    let pairing = git_out(clone, &["diff-tree", "-z", "-M", "--name-status", old, new])?;
    let fields: Vec<&str> = pairing.split('\0').collect();
    let source = fields.windows(3).find(|w| w[0].starts_with('R') && w[2] == "new").map(|w| w[1]);
    Ok(match source {
        Some("old") => None,
        Some(other) => {
            let index = other.strip_prefix("other").and_then(|i| i.parse::<usize>().ok());
            let name = index.and_then(|i| others.get(i)).map(|&(name, _)| name).with_context(|| format!("unexpected git pairing {other}"))?;
            Some(format!("overwrote {path} with {name}"))
        }
        None => Some(format!("rewrote {path}")),
    })
}

/// Why a merge since `took` (where the file took the name `at`, `None` when unknown), up to `pre`,
/// may have put another file at `at`. `git log --follow` shows no changes for a merge, so the
/// walk's own checks never see one. Only merges that descend from `took` and changed `at` against
/// a parent count. A parent that holds `at` but does not descend from `took` brings in a file with
/// a history of its own: a branch that added it, or renamed another file to it. A merge whose `at`
/// is that of none of its parents changed it itself, so it must pass `replaced` against one of
/// the parents that hold `at`: against a parent far behind the other, a sound merge can look like
/// a rewrite. A busy file meets hundreds of merges, so trees are read in batches and
/// blobs fetched once, and only for the merges that changed the file themselves.
fn merge_doubt(clone: &Path, pre: &str, took: Option<&str>, at: &str) -> Result<Option<String>> {
    let range = took.map_or_else(|| pre.to_string(), |took| format!("{took}..{pre}"));
    let mut log = vec!["log", "--merges", "--full-history", "--format=%H %P"];
    if took.is_some() {
        log.push("--ancestry-path");
    }
    log.extend([range.as_str(), "--", at]);
    let merges = git_out(clone, &log)?;
    let merges: Vec<Vec<&str>> = merges.lines().map(|line| line.split(' ').collect()).collect();
    if merges.is_empty() {
        return Ok(None);
    }
    let descendants = match took {
        Some(took) => git_out(clone, &["rev-list", "--ancestry-path", &range])? + "\n" + took,
        None => String::new(),
    };
    let descendants: HashSet<&str> = descendants.lines().collect();
    // Each merge against each of its parents, at `at` only; `--always` keeps an empty diff.
    let lines: String = merges.iter().flat_map(|ids| ids[1..].iter().map(|parent| diff_line(ids[0], Some(parent)))).collect();
    let mut args = vec!["--always"];
    args.extend(RAW);
    args.extend(["--", at]);
    let raw = diff_tree_stdin(clone, &args, lines)?;
    let mut diffs = raw_by_commit(&raw)?.into_iter();
    // (merge, the parents that hold `at`), for the merges that changed it themselves.
    let mut changed = Vec::new();
    for ids in &merges {
        let (merge, parents) = (ids[0], &ids[1..]);
        let mut against = Vec::new();
        for parent in parents {
            let (_, changes) = diffs.next().with_context(|| format!("git diff-tree skipped {merge} against {parent}"))?;
            // `None` when the parent has the merge's `at`, or neither has one.
            against.push((*parent, changes.first().map(|&(status, ..)| status)));
        }
        if !against.iter().any(|(_, status)| matches!(status, Some("A" | "M" | "T"))) {
            continue;
        }
        let holders: Vec<(&str, Option<&str>)> = against.into_iter().filter(|(_, status)| matches!(status, None | Some("M" | "T"))).collect();
        if let Some(took) = took
            && let Some((parent, _)) = holders.iter().find(|(parent, _)| !descendants.contains(parent))
        {
            return Ok(Some(format!(
                "upstream merge {merge} takes a {at} from {parent}, which does not descend from {took}, where the followed file took that name; port by hand"
            )));
        }
        if holders.iter().all(|(_, status)| status.is_some()) {
            changed.push((merge, holders.into_iter().map(|(parent, _)| parent).collect::<Vec<_>>()));
        }
    }
    let steps: Vec<(&str, Option<&str>, &str)> =
        changed.iter().flat_map(|(merge, holders)| holders.iter().map(move |parent| (*merge, Some(*parent), at))).collect();
    prefetch_replaced(clone, &steps)?;
    for (merge, holders) in changed {
        let mut how = None;
        for parent in holders {
            how = replaced(clone, merge, Some(parent), at)?;
            if how.is_none() {
                break;
            }
        }
        if let Some(how) = how {
            return Ok(Some(format!("upstream {how} in merge {merge}; what came before is another file's history; port by hand")));
        }
    }
    Ok(None)
}

/// An earlier upstream name of a file, with our file under it.
struct Earlier {
    name: String,
    ours: String,
    /// The commit that last moved the file into its current directory, and the directory it left
    /// there, when `name` lies in another.
    moved_in: Option<(String, String)>,
}

/// A step of the walk back through a file's names that may hide another file's history.
enum Step<'a> {
    /// `commit` changed the file at `at`, perhaps by putting another file there.
    Modified { commit: &'a str, at: &'a str },
    /// `commit` renamed `old` to `new`, as `--follow` pairs it.
    Renamed { commit: &'a str, old: &'a str, new: &'a str },
}

impl Step<'_> {
    /// Why what came before this step may be another file's history.
    fn doubt(&self, clone: &Path) -> Result<Option<String>> {
        match *self {
            Step::Modified { commit, at } => {
                Ok(replaced(clone, commit, None, at)?
                    .map(|how| format!("upstream {how} in {commit}; what came before is another file's history; port by hand")))
            }
            Step::Renamed { commit, old, new } => rename_doubt(clone, commit, old, new),
        }
    }
}

/// What `git log --follow <renames> --name-status --format=%H <pre> -- <path>` printed before git
/// 2.56. Git 2.56 follows each parent of a merge under its own name, and walks a commit two lines
/// share under the name of whichever line it reached it from last, so its walk depends on git's
/// version. This one keeps the old walk: the commits in `git rev-list` order, one name for all
/// lines, changed only where a commit adds the name as a rename or copy of another file, which
/// `git log --follow` of that one commit pairs the same in every version.
pub(super) fn follow_log(clone: &Path, renames: &str, pre: &str, path: &str) -> Result<String> {
    let walk = git_out(clone, &["rev-list", pre])?;
    let (mut name, mut from, mut out) = (path.to_string(), 0, String::new());
    'names: loop {
        let log = git_out(clone, &["log", "--no-follow", "--no-renames", "--full-history", "--no-merges", "--name-status", "--format=%H", pre, "--", &name])?;
        let mut changes: HashMap<&str, Vec<&str>> = HashMap::new();
        let mut commit = "";
        for line in log.lines().filter(|l| !l.is_empty()) {
            if line.contains('\t') {
                changes.entry(commit).or_default().push(line);
            } else {
                commit = line;
            }
        }
        for (i, commit) in walk.lines().enumerate().skip(from) {
            let Some(lines) = changes.get(commit) else { continue };
            if lines.iter().any(|l| l.starts_with('A')) {
                let pair = git_out(clone, &["log", "--follow", renames, "--name-status", "--format=", "-n1", commit, "--", &name])?;
                if let Some((pair, old)) = pair.lines().find_map(|l| match l.split('\t').collect::<Vec<_>>()[..] {
                    [status, old, _] if status.starts_with(['R', 'C']) => Some((l, old)),
                    _ => None,
                }) {
                    out.extend([commit, "\n", pair, "\n"]);
                    (name, from) = (old.to_string(), i + 1);
                    continue 'names;
                }
            }
            out.extend([commit, "\n", &lines.join("\n"), "\n"]);
        }
        return Ok(out);
    }
}

/// The earlier upstream names of `path` before `sha` whose mapped file we have, with that file, or
/// why those names cannot be trusted. Exact renames are followed first; similar ones only when
/// exact renames find nothing. The walk (`follow_log`) follows a name, not a file, and also reports
/// copies: the walk stops at the file's creation (`A`) and at a copy (`C`), since what precedes
/// either is another file's history. It also stops at a commit that does not come before the one
/// that renamed the current name away: `--follow` keeps one name across all lines, so there it
/// walks into another line's file of that name, and where the file took the name is unknown, which
/// is refused. A name the upstream still has at `sha^` is skipped: our file under it is that file's
/// copy. A name that held another file before this one took it, or that the upstream touched again
/// after renaming it away, is refused: our file under it may be a copy of that other file, not of
/// this one's past. So is a name another line also renamed or deleted: a merge may keep two files
/// of it. So is a name reached only past a doubtful step: the upstream overwrote the file with
/// another one, rewrote it or changed its type, in `sha` or before it, or renamed it in a commit
/// that git, pairing the whole commit, does not see as that rename, or a merge put another file at
/// one of its names (see `merge_doubt`).
fn earlier_names(
    root: &Path,
    our_tree: &str,
    clone: &Path,
    sha: &str,
    map: &PathMap,
    moved_since: &dyn Fn(&str) -> Result<bool>,
    path: &str,
) -> Result<Result<Vec<Earlier>, String>> {
    let pre = format!("{sha}^");
    for renames in ["-M100%", "-M"] {
        let log = follow_log(clone, renames, &pre, path)?;
        // A commit id on its own line, then `<status>\t<path>` lines; `R<score>\t<old>\t<new>` at a rename.
        // (earlier name, the commit that renamed it away, the commit where the file took it)
        let mut names: Vec<(&str, &str, Option<&str>)> = Vec::new();
        // The steps that may be doubtful, in walk order, each with the number of names found
        // before it; checked only up to the last name used, as most need blob content.
        let mut steps = vec![(0, Step::Modified { commit: sha, at: path })];
        // Each name the file had, in walk order, with the commit where it took that name and the
        // name's index in `names` (`None` for `path`); `merge_doubt` checks each one used.
        let mut lives: Vec<(&str, Option<&str>, Option<usize>)> = vec![(path, None, None)];
        let (mut commit, mut at, mut moved_in) = ("", path, None);
        // The commit that renamed `at` away (`None` for `path`), and how the walk lost the file.
        let (mut away, mut lost): (Option<&str>, Option<String>) = (None, None);
        for line in log.lines().filter(|l| !l.is_empty()) {
            let (status, old) = match line.split('\t').collect::<Vec<_>>()[..] {
                [id] => {
                    commit = id;
                    continue;
                }
                [status, _] => (status, None),
                [status, old, _] => (status, Some(old)),
                _ => continue,
            };
            // A type change (`T`) may put another file at the name, as a modification may.
            if status == "M" || status == "T" {
                steps.push((names.len(), Step::Modified { commit, at }));
                continue;
            }
            let ends = status.starts_with(['A', 'C']);
            if !ends && !status.starts_with('R') {
                continue;
            }
            // `--follow` keeps one name for all lines, so it may meet another line's file of `at`:
            // the file took `at` only in an ancestor of the commit that renamed it away.
            if let Some(away) = away
                && (commit == away || !is_ancestor(clone, commit, away)?)
            {
                lost = Some(format!(": upstream renamed {at} away in {away}, and `git log --follow` went on to {commit}, which does not come before it"));
                break;
            }
            // The file took the name `at` in this commit.
            if let Some(name) = names.iter_mut().find(|(n, _, took)| *n == at && took.is_none()) {
                name.2 = Some(commit);
            }
            if let Some(life) = lives.last_mut() {
                life.1 = Some(commit);
            }
            let Some(old) = old.filter(|_| !ends) else { break };
            steps.push((names.len(), Step::Renamed { commit, old, new: at }));
            if moved_in.is_none() && parent(old) != parent(path) {
                moved_in = Some((commit, parent(old)));
            }
            if old != path && !names.iter().any(|(n, ..)| *n == old) {
                names.push((old, commit, None));
            }
            lives.push((old, None, names.iter().position(|(n, ..)| *n == old)));
            at = old;
            away = Some(commit);
        }
        let mut found: Vec<Earlier> = Vec::new();
        // How many steps were found sound, in walk order, and which lives' merges.
        let mut checked = 0;
        let mut merges_checked = vec![false; lives.len()];
        for (i, (name, renamed_at, took)) in names.into_iter().enumerate() {
            let Route::To(ours) = map.route(name, moved_since)? else { continue };
            if local_state_at(root, our_tree, &ours, "")? == Local::Missing || found.iter().any(|e| e.ours == ours) || has_path(clone, &pre, name)? {
                continue;
            }
            // A doubtful step before the walk reached this name casts doubt on it.
            let due = steps[checked..].iter().take_while(|(before, _)| *before <= i);
            let modified: Vec<(&str, Option<&str>, &str)> =
                due.filter_map(|(_, step)| if let Step::Modified { commit, at } = *step { Some((commit, None, at)) } else { None }).collect();
            prefetch_replaced(clone, &modified)?;
            while let Some((before, step)) = steps.get(checked)
                && *before <= i
            {
                if let Some(why) = step.doubt(clone)? {
                    return Ok(Err(why));
                }
                checked += 1;
            }
            let Some(took) = took else {
                let lost = lost.unwrap_or_default();
                return Ok(Err(format!("could not find where upstream's {name} began{lost}; our {ours} may be another file; port by hand")));
            };
            let earlier = git_out(clone, &["log", "--full-history", "--format=%H", took, "--", name])?;
            let earlier: Vec<&str> = earlier.lines().filter(|c| *c != took).collect();
            if !earlier.is_empty() {
                return Ok(Err(format!(
                    "upstream's {name} held another file before {took} ({}); our {ours} may be that file; port by hand",
                    earlier.join(", ")
                )));
            }
            // Any commit since the rename that adds the name back counts, on whatever line it sits.
            // A commit that only carries the name on from a parent (an edit on a branch cut before
            // the rename) still holds the renamed file, so it does not, unless it descends from the
            // rename: the name was gone on that line, so a merge that keeps it brings in another file.
            let since = format!("{renamed_at}..{pre}");
            let touched = git_out(clone, &["log", "--full-history", "--format=%H %h", &since, "--", name])?;
            let descendants = git_out(clone, &["rev-list", "--ancestry-path", &since])?;
            let descendants: HashSet<&str> = descendants.lines().collect();
            let mut reused = Vec::new();
            for (commit, short) in touched.lines().filter_map(|line| line.split_once(' ')) {
                if has_path(clone, commit, name)? && (descendants.contains(commit) || !in_a_parent(clone, commit, name)?) {
                    reused.push(short);
                }
            }
            if !reused.is_empty() {
                let commits = reused.join(", ");
                return Ok(Err(format!(
                    "upstream renamed {name} away in {renamed_at}, then used that name again ({commits}); our {ours} may be that later file; port by hand"
                )));
            }
            // The merges while the file had this name or a later one.
            for (life, (at, took, index)) in lives.iter().enumerate() {
                if merges_checked[life] || index.is_some_and(|index| index > i) {
                    continue;
                }
                if let Some(why) = merge_doubt(clone, &pre, *took, at)? {
                    return Ok(Err(why));
                }
                merges_checked[life] = true;
            }
            // Two lines that each renamed the name away may leave two files of it, which a merge
            // can keep both of: which one continues it is a guess.
            let others: Vec<String> = removers(clone, &format!("{took}..{pre}"), name)?.into_iter().filter(|c| c != renamed_at).collect();
            if !others.is_empty() {
                return Ok(Err(format!(
                    "upstream also renamed or deleted {name} in {}, besides renaming it in {renamed_at}; which file continues it is a guess; port by hand",
                    others.join(", ")
                )));
            }
            let moved_in = moved_in.filter(|_| parent(name) != parent(path)).map(|(at, from)| (at.to_string(), from.to_string()));
            found.push(Earlier { name: name.to_string(), ours, moved_in });
        }
        if !found.is_empty() {
            return Ok(Ok(found));
        }
    }
    Ok(Ok(Vec::new()))
}
