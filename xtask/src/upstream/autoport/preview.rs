//! `cargo xtask auto-port --preview [--json] [--repo R] [--limit N] [--upstream-dir DIR]`: what the
//! next run would leave of each upstream commit past the review cutoff, without making the run. It
//! walks the commits as a run does and judges them by the same rules, but places each with a dry
//! run of `port` against the tree its earlier predicted ports would leave, and builds nothing: a
//! commit a run would test is predicted updated or patched.
//!
//! When `auto-port/<repo>` descends from origin/main, a run continues it after the ports on it, so
//! the preview judges from the commit the run would continue from (its PORTS.md, ledger and tree)
//! rather than from HEAD. It holds the run lock shared, so no run moves HEAD under it.
//!
//! It writes nothing to the working tree, the index, refs, the ledger or docs/PORTS.md. The dry
//! runs add unreachable blobs and trees to our object store, a blob-less clone may download blobs,
//! and the judgements are cached in `target/upstream/preview/<repo>.json`: a commit is judged
//! again when a file of ours it read has changed, or the path map, ident shim, guard register or a
//! Cargo.toml; one that followed upstream renames or was refused before placement, whenever the
//! tree it was judged against has changed.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use super::super::git::{RAW, diff_tree_stdin, git, git_out, output_with_stdin, prefetch, raw_by_commit, tree_blobs};
use super::super::ledger::{Ledger, Ported, State};
use super::super::pathmap::{PathMap, load_path_maps};
use super::super::port::{Outcome, Placed, dry_run_at};
use super::super::shim::Merge;
use super::super::{UPSTREAMS, Upstream, by_key, review_markers};
use super::{BASE, Fate, Touches, USAGE, conflicted, gpu_runner, held, lands, lock_shared, needs_unported, resume_point, rust_diff, screened, unplaced};

const DIR: &str = "target/upstream/preview";
/// Changes when what the cache holds changes meaning.
const CACHE_FORMAT: &str = "preview-cache 2";
/// Dry runs between saves of the cache, so that a long first preview that is stopped keeps
/// most of its work; and commits between progress lines on stderr, printed only while dry runs
/// are being made.
const SAVE_EVERY: usize = 25;
const PROGRESS_EVERY: usize = 100;
/// What the judgements rest on besides the commit and the files of ours it reads.
const INPUTS: [&str; 3] = ["docs/upstream-paths.toml", "docs/upstream-idents.toml", "docs/upstream/local-changes.toml"];

/// The categories the updater window shows; see docs/DEVELOPMENT.md.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Expect {
    Update,
    Patch,
    Review,
    Skip,
    Blocked,
}

/// What the next run would leave of a commit, and where it lands in our tree (nothing for skip).
#[derive(Clone, Debug, Deserialize, Serialize)]
struct Judged {
    expect: Expect,
    reason: String,
    detail: String,
    ours: Vec<String>,
    packages: Vec<String>,
}

#[derive(Serialize)]
struct Commit {
    sha: String,
    subject: String,
    date: String,
    #[serde(flatten)]
    judged: Judged,
}

#[derive(Default, Serialize)]
struct Counts {
    update: usize,
    patch: usize,
    review: usize,
    skip: usize,
    blocked: usize,
}

#[derive(Serialize)]
pub(super) struct UpstreamPreview {
    repo: &'static str,
    name: &'static str,
    /// Has an `[<repo>.auto]` table; without one the commits are left to a person and not listed.
    auto: bool,
    cutoff: Option<String>,
    cutoff_date: Option<String>,
    head: Option<String>,
    /// Commits a run would list past the cutoff (merges left out) that docs/PORTS.md does not
    /// record as ported.
    behind: Option<usize>,
    /// How many of them are listed; fewer than `behind` when `--limit` cut the walk.
    walked: usize,
    error: Option<String>,
    counts: Counts,
    commits: Vec<Commit>,
}

#[derive(Serialize)]
struct Preview {
    kind: &'static str,
    generated: String,
    our_head: String,
    upstreams: Vec<UpstreamPreview>,
}

pub(super) struct Args {
    pub(super) json: bool,
    pub(super) repo: Option<String>,
    pub(super) limit: usize,
    pub(super) upstream_dir: PathBuf,
}

impl Args {
    fn parse(root: &Path, args: &[String]) -> Result<Args> {
        let mut parsed = Args { json: false, repo: None, limit: usize::MAX, upstream_dir: root.join("target/upstream") };
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            let mut value = || args.next().filter(|v| !v.starts_with('-')).with_context(|| format!("{arg} needs a value\n{USAGE}"));
            match arg.as_str() {
                "--preview" => {}
                "--json" => parsed.json = true,
                "--repo" => parsed.repo = Some(value()?.clone()),
                "--limit" => parsed.limit = value()?.parse().with_context(|| format!("--limit needs a number\n{USAGE}"))?,
                "--upstream-dir" => parsed.upstream_dir = value()?.into(),
                other => bail!("unknown argument `{other}` with --preview\n{USAGE}"),
            }
        }
        Ok(parsed)
    }
}

/// Prints the preview of every upstream, or of `--repo`, as JSON or as a short table. An
/// upstream that cannot be walked carries its `error`; the others are still listed.
pub(super) fn run(root: &Path, args: &[String]) -> Result<()> {
    let args = Args::parse(root, args)?;
    let upstreams: Vec<&'static Upstream> = match &args.repo {
        Some(key) => vec![by_key(key).with_context(|| format!("unknown upstream `{key}`"))?],
        None => UPSTREAMS.iter().collect(),
    };
    let _lock = lock_shared(root)?;
    // Every dry run would refuse on a dirty tree.
    if !git_out(root, &["status", "--porcelain", "--untracked-files=normal"])?.is_empty() {
        bail!("the working tree has changes; every dry run would refuse them, so commit or stash them first");
    }
    let preview = Preview {
        kind: "preview",
        generated: crate::date::utc_timestamp(),
        our_head: git_out(root, &["rev-parse", "HEAD"])?,
        upstreams: upstreams.into_iter().map(|u| preview_upstream(root, u, &args)).collect::<Result<_>>()?,
    };
    if args.json {
        println!("{}", serde_json::to_string_pretty(&preview)?);
    } else {
        print!("{}", table(&preview.upstreams)?);
    }
    Ok(())
}

pub(super) fn preview_upstream(root: &Path, upstream: &'static Upstream, args: &Args) -> Result<UpstreamPreview> {
    let resumed = match git_out(root, &["rev-parse", "--verify", "--quiet", &format!("{BASE}^{{commit}}")]) {
        Ok(base) => resume_point(root, upstream.key, &base)?,
        Err(_) => None,
    };
    let at = resumed.unwrap_or_else(|| "HEAD".to_string());
    let md = git_out(root, &["show", &format!("{at}:docs/PORTS.md")]).context("docs/PORTS.md")?;
    let cutoff = review_markers(&md)?.remove(upstream.key);
    let map = load_path_maps(root)?.remove(upstream.key);
    let mut preview = UpstreamPreview {
        repo: upstream.key,
        name: upstream.name,
        auto: map.as_ref().is_some_and(|m| m.auto.is_some()),
        cutoff: cutoff.clone(),
        cutoff_date: None,
        head: None,
        behind: None,
        walked: 0,
        error: None,
        counts: Counts::default(),
        commits: Vec::new(),
    };
    let (Some(cutoff), Some(map)) = (cutoff, map) else { return Ok(preview) };
    let clone = args.upstream_dir.join(upstream.key);
    let walked = (|| -> Result<()> {
        preview.head = Some(git_out(&clone, &["rev-parse", "origin/HEAD"])?);
        preview.cutoff_date = Some(git_out(&clone, &["show", "-s", "--no-show-signature", "--format=%cs", &cutoff])?);
        let log = git_out(
            &clone,
            &["log", "--reverse", "--topo-order", "--no-merges", "--no-show-signature", "--format=%H %cs %s", &format!("{cutoff}..origin/HEAD")],
        )?;
        let range: Vec<(String, String, String)> = log
            .lines()
            .map(|line| {
                let mut parts = line.splitn(3, ' ');
                let mut next = || parts.next().unwrap_or_default().to_string();
                (next(), next(), next())
            })
            .collect();
        let ported = Ported::read(&md, upstream)?;
        preview.behind = Some(range.iter().filter(|(sha, ..)| !ported.contains(sha)).count());
        if preview.auto {
            let mut walk = Predict::new(root, &at, upstream, map, clone.clone(), &args.upstream_dir)?;
            let result = walk.walk(&range, &ported, args.limit, &mut preview.commits);
            walk.finish()?;
            result?;
        }
        Ok(())
    })();
    if let Err(e) = walked {
        preview.error = Some(format!("{e:#}"));
    }
    preview.walked = preview.commits.len();
    for c in &preview.commits {
        let count = match c.judged.expect {
            Expect::Update => &mut preview.counts.update,
            Expect::Patch => &mut preview.counts.patch,
            Expect::Review => &mut preview.counts.review,
            Expect::Skip => &mut preview.counts.skip,
            Expect::Blocked => &mut preview.counts.blocked,
        };
        *count += 1;
    }
    Ok(preview)
}

/// The cache of one upstream's judgements.
#[derive(Default, Deserialize, Serialize)]
struct Cache {
    /// The inputs every judgement rests on (`INPUTS`, the Cargo.toml files, the GPU switch); the
    /// judgements are dropped when it changes.
    key: String,
    /// Each upstream commit's changes, which depend on nothing of ours.
    touches: HashMap<String, Touches>,
    /// What the rules before placement leave of a commit (screen, only skipped paths), if anything.
    early: HashMap<String, Option<Judged>>,
    /// Where the map places a commit's files, and their packages.
    lands: HashMap<String, (Vec<String>, Vec<String>)>,
    dry_runs: HashMap<String, DryRun>,
}

/// A commit's dry run, judged, and what it rested on.
#[derive(Clone, Deserialize, Serialize)]
struct DryRun {
    /// The test an earlier port of the commit failed (the ledger's failed-tests detail).
    retried: Option<String>,
    /// Each file of ours the port placed, with its blob in the base then (none: missing).
    read: Vec<(String, Option<String>)>,
    /// The base tree, when the judgement read more of it than `read`: it followed upstream
    /// renames, or was refused before placing anything.
    tree: Option<String>,
    judged: Judged,
    /// When predicted ported: each file of ours with the blob it would hold (none: deleted).
    after: Vec<(String, Option<String>)>,
}

/// A predicted walk of one upstream.
struct Predict<'a> {
    root: &'a Path,
    /// The commit the run would continue from, and its tree.
    at: &'a str,
    at_tree: String,
    upstream: &'static Upstream,
    map: PathMap,
    clone: PathBuf,
    upstream_dir: &'a Path,
    rust_diff: PathBuf,
    gpu: bool,
    cache: Cache,
    cache_path: PathBuf,
    /// Our files at `at`.
    head: BTreeMap<String, String>,
    /// Our files the predicted ports so far change, with their blob (none: deleted).
    overlay: BTreeMap<String, Option<String>>,
    /// Overlay entries not yet in `tree`.
    pending: Vec<(String, Option<String>)>,
    /// The private index the base tree is built in, and the tree once built.
    index: PathBuf,
    tree: Option<String>,
    /// Dry runs made by this preview rather than read from the cache.
    fresh: usize,
}

impl<'a> Predict<'a> {
    fn new(root: &'a Path, at: &'a str, upstream: &'static Upstream, map: PathMap, clone: PathBuf, upstream_dir: &'a Path) -> Result<Predict<'a>> {
        let dir = root.join(DIR);
        std::fs::create_dir_all(&dir).with_context(|| dir.display().to_string())?;
        let head = tree_blobs(root, at, "")?;
        let gpu = gpu_runner();
        let key = cache_key(root, &head, gpu)?;
        let cache_path = dir.join(format!("{}.json", upstream.key));
        let mut cache: Cache = std::fs::read(&cache_path).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default();
        if cache.key != key {
            cache = Cache { key, touches: std::mem::take(&mut cache.touches), ..Cache::default() };
        }
        Ok(Predict {
            root,
            at,
            at_tree: git_out(root, &["rev-parse", &format!("{at}^{{tree}}")])?,
            upstream,
            map,
            clone,
            upstream_dir,
            rust_diff: rust_diff(root)?,
            gpu,
            cache,
            cache_path,
            head,
            overlay: BTreeMap::new(),
            pending: Vec::new(),
            index: dir.join(format!("{}.index", upstream.key)),
            tree: None,
            fresh: 0,
        })
    }

    /// Saves the cache and removes the private index.
    fn finish(self) -> Result<()> {
        let _ = std::fs::remove_file(&self.index);
        self.save()
    }

    fn save(&self) -> Result<()> {
        std::fs::write(&self.cache_path, serde_json::to_vec(&self.cache)?).with_context(|| self.cache_path.display().to_string())
    }

    /// Judges the commits of `range` (sha, date, subject) a run with `limit` would walk, in its
    /// order, and every commit before the last of them that the ledger already holds as final.
    fn walk(&mut self, range: &[(String, String, String)], ported: &Ported, limit: usize, out: &mut Vec<Commit>) -> Result<()> {
        let ledger = Ledger::load_at(self.root, self.upstream, self.at)?;
        let shas: Vec<String> = range.iter().map(|(sha, ..)| sha.clone()).collect();
        let all = ledger.to_walk(ported, &shas, false);
        let to_walk: BTreeSet<&str> = all.iter().copied().take(limit).collect();
        let end = if to_walk.len() == all.len() { range.len() } else { shas.iter().rposition(|sha| to_walk.contains(sha.as_str())).map_or(0, |i| i + 1) };
        let latest: HashMap<&str, _> = ledger.latest().map(|row| (row.sha.as_str(), row)).collect();
        let retried: HashMap<&str, &str> = latest.values().filter(|r| r.state == State::FailedTests).map(|r| (r.sha.as_str(), r.detail.as_str())).collect();
        self.read_touches(range[..end].iter().map(|(sha, ..)| sha.as_str()).filter(|sha| !ported.contains(sha)))?;

        let mut open: Vec<(usize, Touches)> = Vec::new();
        let mut reported = 0;
        for (i, (sha, date, subject)) in range[..end].iter().enumerate() {
            if i.is_multiple_of(PROGRESS_EVERY) && self.fresh > reported {
                eprintln!("{}: judged {i} of {end} commit(s), {} dry run(s) made", self.upstream.name, self.fresh);
                reported = self.fresh;
            }
            if ported.contains(sha) {
                continue;
            }
            let touches = self.cache.touches.get(sha).context("read above")?.clone();
            let judged = match latest.get(sha.as_str()).filter(|_| !to_walk.contains(sha.as_str())) {
                // Final in the ledger: the run leaves it as it is.
                Some(row) => self.left(sha, &touches, row.state, row.reason.clone(), row.detail.clone())?,
                None => self.judge(sha, subject, &touches, &open, retried.get(sha.as_str()).copied())?,
            };
            if matches!(judged.expect, Expect::Review | Expect::Blocked) {
                open.push((i, touches));
            }
            out.push(Commit { sha: sha.clone(), subject: subject.clone(), date: date.clone(), judged });
        }
        Ok(())
    }

    /// Reads the changes of the commits the cache lacks, after downloading the blobs they need
    /// in one batch: one at a time, a blob-less clone would fetch them one by one.
    fn read_touches<'s>(&mut self, shas: impl Iterator<Item = &'s str>) -> Result<()> {
        let missing: Vec<&str> = shas.filter(|sha| !self.cache.touches.contains_key(*sha)).collect();
        if missing.is_empty() {
            return Ok(());
        }
        let raw = diff_tree_stdin(&self.clone, &RAW, missing.iter().map(|sha| format!("{sha}\n")).collect())?;
        let blobs: Vec<&str> = raw_by_commit(&raw)?.into_iter().flat_map(|(_, changes)| changes).flat_map(|(_, _, pre, post)| [pre, post]).collect();
        prefetch(&self.clone, blobs)?;
        for sha in missing {
            self.cache.touches.insert(sha.to_string(), Touches::read(&self.clone, sha, &self.rust_diff)?);
        }
        Ok(())
    }

    /// The run's rules in its order: the screen and only skipped paths, an unported earlier
    /// commit in `open` it needs, then the placement and the rules that need no build.
    fn judge(&mut self, sha: &str, subject: &str, touches: &Touches, open: &[(usize, Touches)], retried: Option<&str>) -> Result<Judged> {
        let early = match self.cache.early.get(sha) {
            Some(early) => early.clone(),
            None => {
                let early = match screened(sha, subject, &self.map, self.map.auto.as_ref().context("an auto table")?, &self.clone, touches)? {
                    Some(fate) => Some(self.left_by(sha, touches, fate)?),
                    None => None,
                };
                self.cache.early.insert(sha.to_string(), early.clone());
                early
            }
        };
        if let Some(judged) = early {
            return Ok(judged);
        }
        if let Some(fate) = needs_unported(touches, open) {
            return self.left_by(sha, touches, fate);
        }
        let tree = if self.cache.dry_runs.get(sha).is_some_and(|d| d.tree.is_some()) { Some(self.base()?) } else { None };
        let cached = self
            .cache
            .dry_runs
            .get(sha)
            .filter(|d| d.retried.as_deref() == retried && d.tree == tree && d.read.iter().all(|(path, blob)| self.current(path) == *blob));
        let dry = match cached {
            Some(dry) => dry.clone(),
            None => {
                let dry = self.dry_run(sha, touches, retried)?;
                self.cache.dry_runs.insert(sha.to_string(), dry.clone());
                self.fresh += 1;
                if self.fresh.is_multiple_of(SAVE_EVERY) {
                    self.save()?;
                }
                dry
            }
        };
        if matches!(dry.judged.expect, Expect::Update | Expect::Patch) {
            for (path, blob) in dry.after {
                self.overlay.insert(path.clone(), blob.clone());
                self.pending.push((path, blob));
            }
        }
        Ok(dry.judged)
    }

    fn dry_run(&mut self, sha: &str, touches: &Touches, retried: Option<&str>) -> Result<DryRun> {
        let base = self.base()?;
        let verdict = dry_run_at(self.root, self.upstream.key, sha, self.upstream_dir, &base)?;
        let placed: &[Placed] = verdict.plan.as_ref().map_or(&[], |plan| &plan.changes);
        let read = placed.iter().map(|c| (c.ours.clone(), self.current(&c.ours))).collect();
        let tree = verdict.plan.as_ref().is_none_or(|plan| plan.traced).then(|| base.clone());
        let mut after = Vec::new();
        let judged = match &verdict.outcome {
            Outcome::Checked { .. } => {
                let conflicts: Vec<&str> = placed.iter().filter(|c| c.merge == Some(Merge::Conflict)).map(|c| c.ours.as_str()).collect();
                if !conflicts.is_empty() {
                    self.left_by(sha, touches, conflicted(&conflicts))?
                } else {
                    match held(self.root, &verdict, retried, self.gpu)? {
                        Err((reason, detail)) => self.left(sha, touches, State::NeedsHelp, reason.to_string(), detail)?,
                        Ok(touched) => {
                            after = placed.iter().map(|c| (c.ours.clone(), c.after.clone())).collect();
                            Judged {
                                expect: if placed.iter().any(Placed::keeps_ours) { Expect::Patch } else { Expect::Update },
                                reason: String::new(),
                                detail: String::new(),
                                ours: placed.iter().map(|c| c.ours.clone()).collect(),
                                packages: touched.packages.into_iter().collect(),
                            }
                        }
                    }
                }
            }
            outcome => match unplaced(sha, outcome) {
                Some(fate) => self.left_by(sha, touches, fate)?,
                None => bail!("a dry run of {sha} ended {outcome:?}"),
            },
        };
        Ok(DryRun { retried: retried.map(str::to_string), read, tree, judged, after })
    }

    fn left_by(&mut self, sha: &str, touches: &Touches, fate: Fate) -> Result<Judged> {
        match fate {
            Fate::Left(state, reason, detail) => self.left(sha, touches, state, reason.to_string(), detail),
            Fate::Kept { .. } => bail!("{sha} is not ported in a preview"),
        }
    }

    /// A commit left in `state`, with where the map places it unless it is skipped.
    fn left(&mut self, sha: &str, touches: &Touches, state: State, reason: String, detail: String) -> Result<Judged> {
        let expect = match state {
            State::Skipped => Expect::Skip,
            State::NeedsHelp | State::FailedTests => Expect::Review,
            State::Blocked => Expect::Blocked,
        };
        let (ours, packages) = match (expect, self.cache.lands.get(sha)) {
            (Expect::Skip, _) => (Vec::new(), Vec::new()),
            (_, Some(lands)) => lands.clone(),
            (_, None) => {
                let lands = lands(self.root, &self.map, &self.clone, sha, &touches.files)?;
                self.cache.lands.insert(sha.to_string(), lands.clone());
                lands
            }
        };
        Ok(Judged { expect, reason, detail, ours, packages })
    }

    /// Our file at `path` after the predicted ports so far: its blob, none when missing.
    fn current(&self, path: &str) -> Option<String> {
        self.overlay.get(path).cloned().unwrap_or_else(|| self.head.get(path).cloned())
    }

    /// The tree the predicted ports so far leave: `at`'s, with the overlay written over it in the
    /// private index. The tree only feeds later dry runs, which read contents: the files the
    /// overlay writes get mode 100644.
    fn base(&mut self) -> Result<String> {
        if self.overlay.is_empty() {
            return Ok(self.at_tree.clone());
        }
        if let (Some(tree), true) = (&self.tree, self.pending.is_empty()) {
            return Ok(tree.clone());
        }
        let index = |args: &[&str], input: Option<String>| -> Result<String> {
            let mut cmd = git(self.root);
            cmd.env("GIT_INDEX_FILE", &self.index).args(args);
            let out = output_with_stdin(&mut cmd, input.unwrap_or_default().into_bytes())?;
            if !out.status.success() {
                bail!("git {} in the preview index: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim());
            }
            Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
        };
        if self.tree.is_none() {
            index(&["read-tree", &self.at_tree], None)?;
        }
        let mut entries = String::new();
        for (path, blob) in self.pending.drain(..) {
            match blob {
                Some(blob) => writeln!(entries, "100644 {blob}\t{path}")?,
                // Mode 0 removes the entry.
                None => writeln!(entries, "0 {}\t{path}", "0".repeat(40))?,
            }
        }
        index(&["update-index", "--index-info"], Some(entries))?;
        let tree = index(&["write-tree"], None)?;
        self.tree = Some(tree.clone());
        Ok(tree)
    }
}

/// The id of what every judgement rests on besides its commit and the files it reads.
fn cache_key(root: &Path, head: &BTreeMap<String, String>, gpu: bool) -> Result<String> {
    let mut key = format!("{CACHE_FORMAT}\ngpu {gpu}\n");
    for (path, blob) in head.iter().filter(|(path, _)| INPUTS.contains(&path.as_str()) || *path == "Cargo.toml" || path.ends_with("/Cargo.toml")) {
        writeln!(key, "{blob} {path}")?;
    }
    let out = output_with_stdin(git(root).args(["hash-object", "--stdin"]), key.into_bytes())?;
    if !out.status.success() {
        bail!("git hash-object: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Per upstream a line of counts, then how many commits of each category land in each package
/// (or, outside every package, in the first two parts of the path).
fn table(upstreams: &[UpstreamPreview]) -> Result<String> {
    let mut out = String::new();
    for u in upstreams {
        let behind = u.behind.map_or("?".to_string(), |n| n.to_string());
        match (&u.error, u.auto, &u.cutoff) {
            (Some(error), ..) => writeln!(out, "{}: {behind} commit(s) past the cutoff; error: {error}", u.name)?,
            (None, _, None) => writeln!(out, "{}: no review cutoff in docs/PORTS.md", u.name)?,
            (None, false, _) => writeln!(out, "{}: {behind} commit(s) past the cutoff; manual only (no [{}.auto] table)", u.name, u.repo)?,
            (None, true, _) => {
                let c = &u.counts;
                writeln!(
                    out,
                    "{}: {behind} commit(s) past the cutoff, {} walked: {} updates cleanly, {} patched with our add-ons, {} need manual review, {} not relevant, {} waiting on another change",
                    u.name, u.walked, c.update, c.patch, c.review, c.skip, c.blocked
                )?;
            }
        }
        let mut parts: BTreeMap<String, [usize; 4]> = BTreeMap::new();
        for c in &u.commits {
            let column = match c.judged.expect {
                Expect::Update => 0,
                Expect::Patch => 1,
                Expect::Review => 2,
                Expect::Blocked => 3,
                Expect::Skip => continue,
            };
            let mut names: BTreeSet<String> = c.judged.packages.iter().cloned().collect();
            if names.is_empty() {
                names.extend(c.judged.ours.iter().map(|p| p.split('/').take(2).collect::<Vec<_>>().join("/")));
            }
            for name in names {
                parts.entry(name).or_default()[column] += 1;
            }
        }
        if !parts.is_empty() {
            writeln!(out, "  {:<32} {:>7} {:>7} {:>7} {:>7}", "part of the code", "update", "patch", "review", "blocked")?;
            for (name, [update, patch, review, blocked]) in parts {
                writeln!(out, "  {name:<32} {update:>7} {patch:>7} {review:>7} {blocked:>7}")?;
            }
        }
    }
    Ok(out)
}
