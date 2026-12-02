//! `cargo xtask port`: one upstream commit placed at our paths, merged three-way and recorded in
//! docs/PORTS.md.

use std::fmt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use super::cargo_gate::{self, ROOT_MANIFEST};
use super::follow::{Followed, follow_renames};
use super::git::{cat_blobs, git, git_out, is_ancestor, is_null_oid, off_main, output_with_stdin, prefetch, resolve_commit, write_blob};
use super::pathmap::{PATH_MAP, PathMap, Route, load_path_maps};
use super::shim::{self, Merge, load_shim};
use super::split::{follow_splits, record_splits};
use super::{Upstream, by_key};
use crate::attributions;

/// What `cargo xtask port` does with the commit.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PortMode {
    Apply,
    /// Print the mapping, the PORTS.md row and whether each file merges cleanly; write nothing
    /// but the blobs the merges need.
    DryRun,
    /// Only append the PORTS.md row, for a port finished by hand.
    Record,
}

/// How a port ended (`Verdict::status`); `code` is the process exit status (an error exits 1).
#[derive(Debug, PartialEq)]
pub enum PortStatus {
    Applied,
    /// Nothing was written; the reason why.
    Refused(String),
    Conflicts,
    /// Nothing was written, and nothing is left to do.
    NotTaken,
}

impl PortStatus {
    pub fn code(&self) -> i32 {
        match self {
            PortStatus::Applied | PortStatus::NotTaken => 0,
            PortStatus::Refused(_) => 2,
            PortStatus::Conflicts => 3,
        }
    }
}

/// What `port` did with the commit, or would do in a dry run. It prints nothing: the caller
/// prints `found`, then the outcome. When `port` fails instead, the error carries what it had
/// found by then.
#[derive(Debug)]
pub struct Verdict {
    /// The files placed by following an upstream rename, in the order found, even when the
    /// commit is then refused. Such a placement rests on the most judgement, so an automatic
    /// port should leave a commit with any to a person.
    pub followed: Vec<Followed>,
    /// Set once every path of the commit is placed or dropped.
    pub plan: Option<Plan>,
    pub outcome: Outcome,
}

/// Where the commit's paths go.
#[derive(Debug)]
pub struct Plan {
    /// Upstream paths the map skips.
    pub dropped: Vec<String>,
    /// Upstream tests of a feature we never took, left out of the port.
    pub untested: Vec<String>,
    /// The files placed at ours; none for a hand port recorded with `--files`.
    pub changes: Vec<Placed>,
    /// Following upstream renames looked at more of our tree than the files placed.
    pub traced: bool,
}

/// A file of the commit at a path of ours, with what `port` found there (`None` when recording).
#[derive(Debug)]
pub struct Placed {
    pub status: char,
    pub from: String,
    pub ours: String,
    pub note: Option<&'static str>,
    /// How the change was merged into a text file of ours that it modifies, once merged; in a
    /// dry run, how any file would merge.
    pub merge: Option<Merge>,
    /// How our file compared with the upstream's before the commit, once looked at.
    pub(super) local: Option<Local>,
    /// `DryRun`: the blob our file would hold after the port; None when deleted or conflicted.
    pub(super) after: Option<String>,
}

impl Placed {
    /// Whether our file differed from the upstream's before the commit, so that the port carries
    /// changes of ours along (patched rather than updated). A merge through the ident shim says
    /// so after the shim's rewrites; a file the patch carries, by its blob.
    pub fn keeps_ours(&self) -> bool {
        match self.merge {
            Some(merge) => merge != Merge::Pristine,
            None => self.local == Some(Local::Changed),
        }
    }
}

/// How `port` ended; `row` is the commit's PORTS.md row.
#[derive(Debug)]
pub enum Outcome {
    /// Nothing was written; the reason why.
    Refused(String),
    /// Nothing was written: the commit only touches features we never took and skipped paths.
    /// Each of the former with why.
    NotTaken(Vec<String>),
    /// `Record`: the row is appended to PORTS.md.
    Recorded { row: String },
    /// `DryRun`: the files a real port would leave with conflicts, each with why, if any.
    Checked { row: String, failed: Option<String> },
    /// `Apply`: the change is staged and the row written; what git said of files it merged.
    Applied { row: String, said: String },
    /// `Apply`: the files left with conflicts and what git said; nothing is recorded.
    Conflicts { sha: String, said: String, unmerged: String },
}

impl Verdict {
    /// The followed renames, the dropped paths, then each placed file, one line each.
    pub fn found(&self) -> Vec<String> {
        found_lines(&self.followed, self.plan.as_ref())
    }

    pub fn status(&self) -> PortStatus {
        match &self.outcome {
            Outcome::Refused(why) => PortStatus::Refused(why.clone()),
            Outcome::NotTaken(_) => PortStatus::NotTaken,
            Outcome::Conflicts { .. } => PortStatus::Conflicts,
            Outcome::Recorded { .. } | Outcome::Checked { .. } | Outcome::Applied { .. } => PortStatus::Applied,
        }
    }
}

fn found_lines(followed: &[Followed], plan: Option<&Plan>) -> Vec<String> {
    let mut lines: Vec<String> = followed.iter().map(ToString::to_string).collect();
    if let Some(plan) = plan {
        lines.extend(plan.dropped.iter().map(|path| format!("dropped: {path}")));
        lines.extend(plan.untested.iter().map(|path| format!("ported without upstream test {path}")));
        lines.extend(plan.changes.iter().map(ToString::to_string));
    }
    lines
}

impl fmt::Display for Placed {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{} {} -> {}", self.status, self.from, self.ours)?;
        match self.note {
            Some(note) => write!(f, " ({note})"),
            None => Ok(()),
        }
    }
}

/// Switches of `cargo xtask port`.
#[derive(Debug, Default, PartialEq)]
pub struct PortOptions {
    /// Let the commit delete files of ours that are still the upstream's files.
    pub allow_delete: bool,
    /// With `Record`: our files a hand port changed, when the map cannot place the commit's paths.
    pub files: Vec<String>,
}

/// The arguments of `cargo xtask port` after the task name; `--upstream-dir` is only checked
/// here, since every upstream task shares it.
pub struct PortArgs {
    pub repo: String,
    pub sha: String,
    pub mode: PortMode,
    pub options: PortOptions,
}

impl PortArgs {
    /// Anything unknown is an error: a misspelt `--dry-run` must not turn into a real port.
    pub fn parse(args: &[String]) -> Result<Self> {
        let [repo, sha, flags @ ..] = args else { bail!("port needs <repo> <sha>") };
        if repo.starts_with('-') || sha.starts_with('-') {
            bail!("port needs <repo> <sha> before its flags");
        }
        let (mut dry_run, mut record, mut options) = (false, false, PortOptions::default());
        let mut flags = flags.iter();
        while let Some(flag) = flags.next() {
            let mut value = || flags.next().filter(|v| !v.starts_with('-')).with_context(|| format!("{flag} needs a value"));
            match flag.as_str() {
                "--dry-run" => dry_run = true,
                "--record" => record = true,
                "--allow-delete" => options.allow_delete = true,
                "--files" => options.files = value()?.split(',').map(str::to_string).collect(),
                "--upstream-dir" => drop(value()?),
                other => bail!("port does not know `{other}`"),
            }
        }
        let mode = match (dry_run, record) {
            (true, true) => bail!("--dry-run and --record exclude each other"),
            (true, false) => PortMode::DryRun,
            (false, true) => PortMode::Record,
            (false, false) => PortMode::Apply,
        };
        if !options.files.is_empty() && mode != PortMode::Record {
            bail!("--files goes with --record");
        }
        Ok(PortArgs { repo: repo.clone(), sha: sha.clone(), mode, options })
    }
}

/// One file of the upstream commit that maps to a path of ours.
pub(super) struct Change {
    /// git's status letter: A added, M modified, D deleted, T type changed.
    pub(super) status: char,
    pub(super) from: String,
    pub(super) ours: String,
    /// The upstream's blobs before and after the commit; all zeros on a side without the file.
    pub(super) pre: String,
    pub(super) post: String,
    /// The upstream changed the contents of a regular file and kept its mode.
    pub(super) contents_only: bool,
    /// Placed only by following the file's upstream renames (`Route::Lineage`); until then
    /// `ours` is where a new file would go.
    pub(super) lineage: bool,
    /// For a file the upstream split out of one of ours: where its hunks go in our file.
    pub(super) split: Option<Split>,
}

/// A change to a file the upstream split out of one of ours, placed in our file.
pub(super) struct Split {
    /// The patch block that puts the change's hunks in our file, used in place of the upstream's
    /// and of a shim merge; empty when another change's block carries them.
    pub(super) block: Vec<u8>,
    /// The blob our file holds once the block is applied.
    pub(super) after: String,
}

/// How our committed file compares with the upstream's before the commit.
#[derive(Debug, PartialEq)]
pub(super) enum Local {
    Missing,
    Pristine,
    Changed,
}

pub(super) fn local_state(root: &Path, ours: &str, pre: &str) -> Result<Local> {
    local_state_at(root, "HEAD", ours, pre)
}

/// [`local_state`] in the commit or tree `at`.
pub(super) fn local_state_at(root: &Path, at: &str, ours: &str, pre: &str) -> Result<Local> {
    let out = git(root).args(["rev-parse", "--verify", "--quiet", &format!("{at}:{ours}")]).output().context("could not run git")?;
    Ok(if !out.status.success() {
        Local::Missing
    } else if String::from_utf8_lossy(&out.stdout).trim() == pre {
        Local::Pristine
    } else {
        Local::Changed
    })
}

const COMMIT_SECTION: &str = "## Upstream commit ports";

/// An upstream commit that passed the checks every tool writing one into our tree makes first.
pub(super) struct Commit {
    pub(super) upstream: &'static Upstream,
    pub(super) clone: PathBuf,
    pub(super) sha: String,
    /// docs/PORTS.md as it is now.
    pub(super) ports: String,
    pub(super) map: PathMap,
}

/// Finds `rev` in the clone of `key` and checks that it may be written into our tree: the tree is
/// clean, and the commit is on the upstream's main branch, is not a merge and is not yet recorded
/// in docs/PORTS.md. The inner `Err` is why the commit is refused.
pub(super) fn checked_commit(root: &Path, key: &str, rev: &str, upstream_dir: &Path) -> Result<Result<Commit, String>> {
    let upstream = by_key(key).with_context(|| format!("unknown upstream `{key}`"))?;
    let clone = upstream_dir.join(key);
    git_out(&clone, &["rev-parse", "--git-dir"]).with_context(|| format!("no clone of {} in {}", upstream.name, clone.display()))?;
    let status = git_out(root, &["status", "--porcelain", "--untracked-files=normal"])?;
    if !status.is_empty() {
        return Ok(Err(format!("the working tree has changes; commit or stash them first:\n{status}")));
    }
    let sha = match resolve_commit(&clone, rev) {
        Ok(sha) => sha,
        Err(e) => return Ok(Err(e.to_string())),
    };
    if let Some(why) = off_main(&clone, upstream, &sha)? {
        return Ok(Err(why));
    }
    if git_out(&clone, &["rev-list", "--parents", "-n1", &sha])?.split_whitespace().count() > 2 {
        return Ok(Err(format!("{sha} is a merge commit; port its parents' commits instead")));
    }
    let md = std::fs::read_to_string(root.join("docs/PORTS.md")).context("docs/PORTS.md")?;
    let in_files = attributions::parse_ports(&md).into_iter().map(|r| (r.commit, "a file table"));
    let in_commits = attributions::parse_commit_ports(&md)?.into_iter().map(|c| (c.commit, "the commit table"));
    if let Some((c, table)) = in_files.chain(in_commits).find(|(c, _)| sha.starts_with(c.as_str())) {
        return Ok(Err(format!("{sha} is already recorded in {table} of docs/PORTS.md (as {c})")));
    }
    let map = load_path_maps(root)?.remove(key).with_context(|| format!("{PATH_MAP} has no [{key}] table"))?;
    Ok(Ok(Commit { upstream, clone, sha, ports: md, map }))
}

/// `cargo xtask port <repo> <sha>`: applies one upstream commit at our paths with a three-way
/// merge, staged but not committed, and records it in PORTS.md. A modified text file is merged
/// with `git merge-file` after the ident shim (docs/upstream-idents.toml) has rewritten the
/// upstream's crate paths to ours; other files go through `git apply --3way`. Says for each file
/// whether ours has local changes. Refuses, writing nothing to the tree or index, on a dirty tree,
/// an unknown, merge or unmerged commit, a commit already recorded, any path the map cannot place,
/// and a deletion of a file of ours that has local changes or that `--allow-delete` did not permit.
/// The root Cargo.toml is not routed by the map: the manifest gate drops it or refuses it.
/// The upstream blobs a merge needs, shimmed or not, are copied into our object store (unreachable
/// until used), in a dry run too.
pub fn port(root: &Path, key: &str, rev: &str, upstream_dir: &Path, mode: PortMode, options: &PortOptions) -> Result<Verdict> {
    verdict(root, key, rev, upstream_dir, mode, options, "HEAD")
}

/// A dry run of [`port`] against `base`, a commit or tree of ours, instead of HEAD: a preview
/// passes the tree its earlier predicted ports would leave.
pub(super) fn dry_run_at(root: &Path, key: &str, rev: &str, upstream_dir: &Path, base: &str) -> Result<Verdict> {
    verdict(root, key, rev, upstream_dir, PortMode::DryRun, &PortOptions::default(), base)
}

fn verdict(root: &Path, key: &str, rev: &str, upstream_dir: &Path, mode: PortMode, options: &PortOptions, at: &str) -> Result<Verdict> {
    let (mut followed, mut plan) = (Vec::new(), None);
    match port_into(root, key, rev, upstream_dir, mode, options, at, &mut followed, &mut plan) {
        Ok(outcome) => Ok(Verdict { followed, plan, outcome }),
        Err(e) => {
            let found = found_lines(&followed, plan.as_ref());
            Err(if found.is_empty() { e } else { e.context(format!("{}\nport failed", found.join("\n"))) })
        }
    }
}

/// [`port`] reading our files from `at`, filling `followed` and then `plan` as it goes so that a
/// failure can still say what it had placed.
fn port_into(
    root: &Path,
    key: &str,
    rev: &str,
    upstream_dir: &Path,
    mode: PortMode,
    options: &PortOptions,
    at: &str,
    followed: &mut Vec<Followed>,
    plan: &mut Option<Plan>,
) -> Result<Outcome> {
    let refuse = |why: String| Ok(Outcome::Refused(why));
    let Commit { upstream, clone, sha, ports: md, map } = match checked_commit(root, key, rev, upstream_dir)? {
        Ok(commit) => commit,
        Err(why) => return refuse(why),
    };
    let ports_path = root.join("docs/PORTS.md");
    let shim = load_shim(root, key)?;
    let touched = git(&clone).args(["diff-tree", "-r", "--root", "--no-commit-id", "--raw", "--no-abbrev", "--no-renames", "-z", &sha]).output()?;
    if !touched.status.success() {
        bail!("git diff-tree {sha}: {}", String::from_utf8_lossy(&touched.stderr).trim());
    }
    let moved_since = |at: &str| is_ancestor(&clone, at, &sha);
    // A hand port of paths the map cannot place is recorded with the files the caller names.
    let named = mode == PortMode::Record && !options.files.is_empty();
    let (mut changes, mut dropped, mut refused, mut not_taken) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    // Each entry is `:<old mode> <new mode> <blob before> <blob after> <status>`, then the path.
    let mut fields = touched.stdout.split(|&b| b == 0).filter(|p| !p.is_empty());
    while let Some(meta) = fields.next() {
        let meta = String::from_utf8_lossy(meta);
        let (Some(raw), [old_mode, new_mode, pre, post, status]) = (fields.next(), &meta.split(' ').collect::<Vec<_>>()[..]) else {
            bail!("unexpected git diff-tree entry {meta}")
        };
        let status = status.chars().next().unwrap_or('?');
        let contents_only = status == 'M' && old_mode.trim_start_matches(':') == *new_mode && shim::is_regular(new_mode);
        let path = String::from_utf8_lossy(raw).into_owned();
        // Patch headers quote such paths, or end them with a tab when they hold a space, and the
        // header rewrite matches them literally.
        if raw.iter().any(|&b| !(0x21..0x7f).contains(&b) || b == b'"' || b == b'\\') {
            refused.push(format!("{path}: a path the patch headers cannot carry as it is; port by hand"));
            continue;
        }
        // A port recorded by hand names its own files, so it needs no verdict on the manifest.
        if path == ROOT_MANIFEST && named {
            continue;
        }
        if path == ROOT_MANIFEST {
            let help = cargo_gate::needs_help(root, &clone, &sha, (pre, post), &map, &moved_since)?;
            if help.is_empty() {
                dropped.push(path);
            } else {
                refused.extend(help.iter().map(|why| format!("{path}: {why}")));
            }
            continue;
        }
        // A submodule entry names a commit, not file content we could carry.
        if *old_mode == ":160000" || *new_mode == "160000" {
            dropped.push(path);
            continue;
        }
        match map.route(&path, &moved_since)? {
            Route::To(ours) => {
                changes.push(Change { status, from: path, ours, pre: pre.to_string(), post: post.to_string(), contents_only, lineage: false, split: None })
            }
            Route::Lineage(ours) => {
                changes.push(Change { status, from: path, ours, pre: pre.to_string(), post: post.to_string(), contents_only, lineage: true, split: None })
            }
            Route::Skip => dropped.push(path),
            Route::NotTaken(why) => not_taken.push((path, why)),
            Route::Refuse(why) => refused.push(format!("{path}: {why}")),
        }
    }
    if changes.is_empty() && refused.is_empty() && !not_taken.is_empty() && !named {
        return Ok(Outcome::NotTaken(not_taken.into_iter().map(|(path, why)| format!("{path}: {why}")).collect()));
    }
    // Beside files we have, the upstream's tests of a feature we never took are left out; its
    // production code is not, since porting the rest without it would be a guess.
    let mut untested = Vec::new();
    for (path, why) in not_taken {
        if is_test(&path) {
            untested.push(path);
        } else {
            refused.push(format!("{path}: partly in a feature we never took ({why})"));
        }
    }
    let mut traced = false;
    if !named {
        let gave_up;
        (gave_up, traced) = follow_renames(root, at, &clone, &sha, &map, &moved_since, &mut changes, &mut refused, followed)?;
        if mode == PortMode::Record {
            record_splits(root, at, &clone, &sha, &map, &moved_since, &gave_up, &mut changes)?;
        } else {
            // A split file is placed in the file of ours it came from, not at its mapped path.
            traced |= follow_splits(root, at, &clone, &sha, &map, &moved_since, &gave_up, &mut changes, &mut refused)?;
        }
    }
    if !refused.is_empty() && !named {
        let hint = if mode == PortMode::Record { "\nto record a port finished by hand, name our files: --record --files <a,b>" } else { "" };
        return refuse(format!("{sha} touches paths that cannot be ported automatically:\n  {}{hint}", refused.join("\n  ")));
    }
    if changes.is_empty() && !named {
        return refuse(format!("{sha} only touches skipped paths"));
    }
    for file in options.files.iter().filter(|_| named) {
        if local_state(root, file, "")? == Local::Missing {
            return refuse(format!("--files: {file} is not a committed file of ours"));
        }
    }
    let plan = plan.insert(Plan { dropped, untested, changes: Vec::new(), traced });
    let subject = git_out(&clone, &["show", "-s", "--no-show-signature", "--format=%s", &sha])?;
    let ours: Vec<&str> = if named {
        options.files.iter().map(String::as_str).collect()
    } else {
        // Several split files can land on one file of ours, which the row names once.
        let mut ours = Vec::new();
        for c in &changes {
            if !ours.contains(&c.ours.as_str()) {
                ours.push(c.ours.as_str());
            }
        }
        ours
    };
    let row = commit_row(upstream, &sha, &subject, &ours);
    let recorded = with_commit_row(&md, &row, &sha)?;

    let placed = |c: &Change, note| Placed { status: c.status, from: c.from.clone(), ours: c.ours.clone(), note, merge: None, local: None, after: None };
    if mode == PortMode::Record {
        plan.changes.extend(changes.iter().filter(|_| !named).map(|c| placed(c, None)));
        std::fs::write(&ports_path, recorded).context("docs/PORTS.md")?;
        return Ok(Outcome::Recorded { row });
    }
    let (mut by_hand, mut deletes) = (Vec::new(), Vec::new());
    for c in &changes {
        let local = local_state_at(root, at, &c.ours, &c.pre)?;
        let note = match (c.status, &local) {
            _ if c.split.is_some() => "split upstream: each hunk placed where its context occurs once in ours",
            ('A', Local::Missing) => "new file",
            ('A', _) => "we already have a file here: expect a conflict",
            ('D', Local::Pristine) => {
                deletes.push(c.ours.as_str());
                "deletes our file, which is still the upstream's"
            }
            ('D', Local::Changed) => {
                by_hand.push(format!("{}: deleted upstream, but our {} has local changes", c.from, c.ours));
                "deleted upstream; ours has local changes"
            }
            (_, Local::Missing) => {
                by_hand.push(format!("{}: we have no {}", c.from, c.ours));
                "we have no such file"
            }
            (_, Local::Pristine) => "ours is still the upstream's file",
            (_, Local::Changed) => "ours has local changes: three-way merge, review the result",
        };
        plan.changes.push(Placed { local: Some(local), ..placed(c, Some(note)) });
    }
    if !by_hand.is_empty() {
        return refuse(format!("{sha} cannot be applied without losing or guessing at our side; port by hand:\n  {}", by_hand.join("\n  ")));
    }
    if !deletes.is_empty() && !options.allow_delete {
        let why = format!(
            "{sha} deletes files of ours (an upstream rename is a deletion and an addition):\n  {}\ncheck that nothing of ours still needs them, then rerun with --allow-delete",
            deletes.join("\n  ")
        );
        return refuse(why);
    }
    // Changed contents of regular text files are merged one by one through the ident shim; the
    // patch carries the rest, mode changes, links, submodules and split files among them.
    let by_shim = |c: &Change| c.contents_only && c.split.is_none();
    prefetch(&clone, changes.iter().filter(|c| c.split.is_none()).flat_map(|c| [c.pre.as_str(), c.post.as_str()]))?;
    let modified = changes.iter().filter(|c| by_shim(c)).flat_map(|c| [c.pre.as_str(), c.post.as_str()]);
    let blobs = cat_blobs(&clone, modified)?;
    let mut merges = Vec::new();
    for (i, c) in changes.iter().enumerate().filter(|(_, c)| by_shim(c)) {
        let (Some(pre), Some(post)) = (blobs.get(&c.pre), blobs.get(&c.post)) else { bail!("git cat-file did not return the blobs of {}", c.from) };
        if shim::is_binary(pre) || shim::is_binary(post) {
            continue;
        }
        let Some(ours) = shim::our_file(root, at, &c.ours)? else { continue };
        let labels = [c.ours.as_str(), &format!("{key} {}^", &sha[..12]), &format!("{key} {}", &sha[..12])];
        let merged = shim::merge(root, &shim, &ours, pre, post, labels)?;
        plan.changes[i].merge = Some(merged.merge);
        if mode == PortMode::DryRun && merged.merge != Merge::Conflict {
            plan.changes[i].after = Some(write_blob(root, merged.text.clone())?);
        }
        merges.push((c, ours, merged));
    }
    // How each file merged through the shim went; a dry run names only the conflicts.
    let merge_lines = |plan: &Plan, conflicts_only: bool| -> Vec<String> {
        let merged = plan.changes.iter().filter_map(|p| Some((p, p.merge?)));
        merged.filter(|&(_, m)| !conflicts_only || m == Merge::Conflict).map(|(p, m)| format!("{}: {m}", p.ours)).collect()
    };
    // The patch carries only the files the shim did not merge; dropped and untested paths are not
    // among the changes.
    let carried = |c: &&Change| !merges.iter().any(|(m, ..)| m.from == c.from);
    if mode == PortMode::DryRun {
        // How `git apply --3way` would leave each file the patch carries, worked out on blobs
        // so that a base other than the tree can be judged.
        for (i, c) in changes.iter().enumerate().filter(|(_, c)| carried(c)) {
            let (merge, after) = match &c.split {
                Some(split) => (Merge::Merged, Some(split.after.clone())),
                None => predict(root, at, &clone, c, plan.changes[i].local.as_ref().context("a placed file was looked at")?)?,
            };
            (plan.changes[i].merge, plan.changes[i].after) = (Some(merge), after);
        }
        let failed = merge_lines(plan, true);
        return Ok(Outcome::Checked { row, failed: (!failed.is_empty()).then(|| failed.join("\n")) });
    }
    let patched: Vec<&Change> = changes.iter().filter(carried).collect();
    let patch = if patched.is_empty() { None } else { Some(mapped_patch(&clone, &sha, &patched)?) };
    let mut said = Vec::new();
    if let Some(patch) = patch {
        let stderr = apply_three_way(root, &clone, &patched, patch)?;
        said.extend((!stderr.is_empty()).then_some(stderr));
    }
    for (c, ours, merged) in &merges {
        shim::write(root, &c.ours, ours, merged)?;
    }
    said.extend(merge_lines(plan, false));
    let said = said.join("\n");
    let unmerged = git_out(root, &["diff", "--name-only", "--diff-filter=U"])?;
    if !unmerged.is_empty() {
        return Ok(Outcome::Conflicts { sha, said, unmerged });
    }
    std::fs::write(&ports_path, recorded).context("docs/PORTS.md")?;
    // `said` holds what git said of files it merged three-way, then the shim's merges.
    Ok(Outcome::Applied { row, said })
}

/// Applies `patch`, made from `changes`, to our tree and index with a three-way merge, and returns
/// what git said. A failure that leaves no file with conflicts is an error.
pub(super) fn apply_three_way(root: &Path, clone: &Path, changes: &[&Change], patch: Vec<u8>) -> Result<String> {
    // Without the upstream preimage blobs, `apply --3way` cannot merge and rejects whole files. A
    // split file's block names no blobs.
    import_blobs(root, clone, changes.iter().filter(|c| c.split.is_none()).map(|c| c.pre.as_str()))?;
    let applied = output_with_stdin(git(root).args(["apply", "--3way", "--whitespace=nowarn"]), patch)?;
    let said = String::from_utf8_lossy(&applied.stderr).trim().to_string();
    if !applied.status.success() && git_out(root, &["diff", "--name-only", "--diff-filter=U"])?.is_empty() {
        bail!("git apply --3way: {said}");
    }
    Ok(said)
}

/// Copies the upstream blobs `ids` (all-zero ids are skipped) from the clone into our object
/// store, unreachable until used.
fn import_blobs<'a>(root: &Path, clone: &Path, ids: impl IntoIterator<Item = &'a str>) -> Result<()> {
    for id in ids.into_iter().filter(|id| !is_null_oid(id)) {
        let blob = git(clone).args(["cat-file", "blob", id]).output()?;
        if !blob.status.success() {
            bail!("git cat-file blob {id}: {}", String::from_utf8_lossy(&blob.stderr).trim());
        }
        let stored = write_blob(root, blob.stdout)?;
        if stored != id {
            bail!("could not import upstream blob {id}: stored as {stored}");
        }
    }
    Ok(())
}

/// How the patch would leave our file at `at` for the change `c`, and the blob it would then
/// hold: the upstream's file after the change when ours is its file before it or missing (a new
/// file); a three-way `git merge-file` of the blobs otherwise, where anything git cannot merge
/// (a file both sides added, a binary file) is a conflict. Writes blobs only.
fn predict(root: &Path, at: &str, clone: &Path, c: &Change, local: &Local) -> Result<(Merge, Option<String>)> {
    if c.status == 'D' {
        return Ok((Merge::Pristine, None));
    }
    if c.status == 'A' && *local != Local::Missing {
        return Ok((Merge::Conflict, None));
    }
    if *local != Local::Changed {
        import_blobs(root, clone, [c.post.as_str()])?;
        return Ok((Merge::Pristine, Some(c.post.clone())));
    }
    import_blobs(root, clone, [c.pre.as_str(), c.post.as_str()])?;
    let ours = git_out(root, &["rev-parse", &format!("{at}:{}", c.ours)])?;
    if cat_blobs(root, [ours.as_str(), &c.pre, &c.post].into_iter())?.values().any(|text| shim::is_binary(text)) {
        return Ok((Merge::Conflict, None));
    }
    let out = git(root).args(["merge-file", "--object-id", "-p", &ours, &c.pre, &c.post]).output().context("could not run git")?;
    // As in `shim::merge`: the exit status is the number of conflicts, at most 127.
    match out.status.code() {
        Some(0) => Ok((Merge::Merged, Some(write_blob(root, out.stdout)?))),
        Some(1..=127) => Ok((Merge::Conflict, None)),
        _ => bail!("git merge-file {}: {}", c.ours, String::from_utf8_lossy(&out.stderr).trim()),
    }
}

/// Whether `path` holds only tests: a `tests/` directory, `*_tests.rs`, or LightCraft's `tests.rs` and
/// `tests_*.rs`.
pub(crate) fn is_test(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    path.split('/').rev().skip(1).any(|dir| dir == "tests") || name.ends_with("_tests.rs") || name == "tests.rs" || name.starts_with("tests_")
}

/// The commit's diff of the files in `changes`, with their headers rewritten to our paths. Only
/// those files are diffed, so a blob-less clone downloads no other file's content. The commit
/// message is left out: an unindented diff in it would otherwise be applied as part of the patch.
pub(super) fn mapped_patch(clone: &Path, sha: &str, changes: &[&Change]) -> Result<Vec<u8>> {
    if changes.is_empty() {
        return Ok(Vec::new());
    }
    let out = git(clone)
        .arg("--literal-pathspecs")
        .args(["diff-tree", "-p", "--root", "--no-commit-id", "--full-index", "--binary", "--no-renames", "--src-prefix=a/", "--dst-prefix=b/", sha, "--"])
        .args(changes.iter().map(|c| &c.from))
        .output()?;
    if !out.status.success() {
        bail!("git diff-tree {sha}: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    let mut patch = Vec::new();
    // (upstream path, our path) of the current file block.
    let mut block: Option<(&str, &str)> = None;
    let mut in_header = false;
    for line in out.stdout.split_inclusive(|&b| b == b'\n') {
        if line.starts_with(b"diff --git ") {
            let is = |p: &str| line == format!("diff --git a/{p} b/{p}\n").as_bytes();
            in_header = true;
            let change = changes.iter().find(|c| is(&c.from)).with_context(|| format!("unexpected patch header {}", String::from_utf8_lossy(line).trim()))?;
            let to = &change.ours;
            if let Some(split) = &change.split {
                patch.extend_from_slice(&split.block);
                block = None;
                continue;
            }
            block = Some((&change.from, to));
            patch.extend_from_slice(format!("diff --git a/{to} b/{to}\n").as_bytes());
            continue;
        }
        let Some((from, to)) = block else { continue };
        if in_header && (line.starts_with(b"@@") || line == b"GIT binary patch\n") {
            in_header = false;
        }
        if !in_header {
            patch.extend_from_slice(line);
        } else if line == format!("--- a/{from}\n").as_bytes() {
            patch.extend_from_slice(format!("--- a/{to}\n").as_bytes());
        } else if line == format!("+++ b/{from}\n").as_bytes() {
            patch.extend_from_slice(format!("+++ b/{to}\n").as_bytes());
        } else {
            patch.extend_from_slice(line);
        }
    }
    Ok(patch)
}

/// A row of the commit table, in the form most existing rows use.
pub(super) fn commit_row(upstream: &Upstream, sha: &str, subject: &str, ours: &[&str]) -> String {
    let files: Vec<String> = ours.iter().map(|p| format!("`{p}`")).collect();
    format!("| [`{}`]({}/commit/{sha}) | {} | {} | {} |", &sha[..12], upstream.url, subject.replace('|', "\\|"), files.join("<br>"), upstream.licence)
}

/// `md` with `row` (the port of `sha`) appended to the table under PORTS.md's first
/// `## Upstream commit ports` heading; the section is created at the end if it is missing.
pub(super) fn with_commit_row(md: &str, row: &str, sha: &str) -> Result<String> {
    let parts: Vec<&str> = md.split_inclusive('\n').collect();
    let mut out = String::new();
    match parts.iter().position(|l| l.trim() == COMMIT_SECTION) {
        None => {
            out.push_str(md);
            if !md.is_empty() && !md.ends_with('\n') {
                out.push('\n');
            }
            out.push_str(&format!("\n{COMMIT_SECTION}\n\n| Upstream commit | Subject | Our files | Licence |\n|---|---|---|---|\n{row}\n"));
        }
        Some(heading) => {
            let is_row = |l: &&str| l.trim_start().starts_with('|');
            let start =
                parts[heading..].iter().position(is_row).map(|i| heading + i).with_context(|| format!("docs/PORTS.md has no table under {COMMIT_SECTION}"))?;
            let end = parts[start..].iter().position(|l| !is_row(l)).map_or(parts.len(), |i| start + i);
            out.push_str(&parts[..end].concat());
            if !out.ends_with('\n') {
                out.push('\n');
            }
            out.push_str(row);
            out.push('\n');
            out.push_str(&parts[end..].concat());
        }
    }
    let rows = attributions::parse_commit_ports(&out).context("the new docs/PORTS.md row does not parse")?;
    if !rows.iter().any(|c| c.commit == sha) {
        bail!("the table under {COMMIT_SECTION} in docs/PORTS.md is not a commit table; the row would not be read back");
    }
    Ok(out)
}

#[cfg(test)]
pub(super) mod tests;
