//! `cargo xtask auto-port`: ports each upstream commit past the review cutoff that places without
//! doubt, merges cleanly and passes the tests of the packages it touches, one commit per port on
//! the local branch `auto-port/<repo>`, with no LLM, and records every other commit in the ledger.
//! It reads the clones as they are and never fetches or pushes.
//!
//! Kept ports are tested in batches, on the packages they touch. A failing batch is bisected over
//! its ports, which are linear on the branch, and the walk resumes after the port that broke it.
//! When the last tested commit fails the batch's packages too but the branch start passes them, an
//! earlier port broke packages it was not tested on: the bisection covers every port since the
//! start, and one that an earlier run made is dropped with all after it and the walk starts over,
//! leaving its commit failed-tests rather than porting it again.
//! Packages that fail at the branch start are left alone. The last commit whose tests passed is
//! kept in `refs/auto-port/<repo>`: a run that dies leaves untested ports after it, and the next
//! run drops them and walks their commits again.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use super::cargo_gate::ROOT_MANIFEST;
use super::git::{git_out, is_ancestor, raw_changes};
use super::guards::{self, Touched};
use super::ledger::{Ledger, Ported, Row, State};
use super::pathmap::{Auto, PATH_MAP, PathMap, Route, Screened, load_path_maps};
use super::port::{Outcome, Placed, PortMode, PortOptions, Verdict, port};
use super::{UPSTREAMS, Upstream, by_key, review_markers, upstream_reviewed};

mod preview;

/// The branch every `auto-port/<repo>` is cut from.
const BASE: &str = "origin/main";
/// Kept ports tested together.
const BATCH: usize = 8;
/// Packages whose tests need a GPU; elsewhere they would pass without running.
const GPU_PACKAGES: [&str; 3] = ["photocraft-gpu", "lightcraft-gpu", "li-gpu"];
const LOCK: &str = "target/upstream/auto-port.lock";
/// Gives Rust files git's Rust hunk headers, which name the `fn` around a change even inside an
/// `impl` or `mod` block; the clones set no diff driver, and git's default names the block.
const RUST_DIFF: &str = "target/upstream/auto-port.gitattributes";
const USAGE: &str = "usage: cargo xtask auto-port [--repo R] [--limit N] [--retry-needs-help] [--upstream-dir DIR] [--report DIR]
       cargo xtask auto-port --preview [--json] [--repo R] [--limit N] [--upstream-dir DIR]";

/// Returns the exit status: 0 when every commit walked was ported or skipped, 4 when some need
/// help. Without `--repo` it takes every upstream with a review cutoff and an `[<repo>.auto]` table.
/// `--preview` only says what a run would do (see `preview`).
pub fn run(root: &Path, args: &[String]) -> Result<i32> {
    if args.iter().any(|a| a == "--preview") {
        return preview::run(root, args).map(|()| 0);
    }
    let options = Options::parse(root, args)?;
    let upstreams: Vec<&'static Upstream> = match &options.repo {
        Some(key) => vec![by_key(key).with_context(|| format!("unknown upstream `{key}`"))?],
        None => {
            let maps = load_path_maps(root)?;
            let cutoffs = review_markers(&std::fs::read_to_string(root.join("docs/PORTS.md")).context("docs/PORTS.md")?)?;
            UPSTREAMS.iter().filter(|u| cutoffs.contains_key(u.key) && maps.get(u.key).is_some_and(|m| m.auto.is_some())).collect()
        }
    };
    let _lock = lock(root)?;
    if let Some(dir) = &options.report {
        std::fs::create_dir_all(dir).with_context(|| dir.display().to_string())?;
    }
    let mut code = 0;
    for upstream in upstreams {
        let (text, needs_help) = auto_port(root, upstream, &options, &mut Cargo)?;
        print!("{text}");
        if let Some(dir) = &options.report {
            let path = dir.join(format!("{}.txt", upstream.key));
            std::fs::write(&path, &text).with_context(|| path.display().to_string())?;
        }
        if needs_help {
            code = 4;
        }
    }
    Ok(code)
}

struct Options {
    repo: Option<String>,
    limit: usize,
    retry_needs_help: bool,
    upstream_dir: PathBuf,
    /// The folder each upstream's report is written to, as `<repo>.txt` and `<repo>.json`.
    report: Option<PathBuf>,
    /// The runner has a GPU (`LOCAL_IMAGE_REQUIRE_GPU=1`), so the GPU packages' tests run.
    gpu: bool,
}

impl Options {
    fn parse(root: &Path, args: &[String]) -> Result<Options> {
        let mut options =
            Options { repo: None, limit: usize::MAX, retry_needs_help: false, upstream_dir: root.join("target/upstream"), report: None, gpu: gpu_runner() };
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            let mut value = || args.next().filter(|v| !v.starts_with('-')).with_context(|| format!("{arg} needs a value\n{USAGE}"));
            match arg.as_str() {
                "--repo" => options.repo = Some(value()?.clone()),
                "--limit" => options.limit = value()?.parse().with_context(|| format!("--limit needs a number\n{USAGE}"))?,
                "--retry-needs-help" => options.retry_needs_help = true,
                "--upstream-dir" => options.upstream_dir = value()?.into(),
                "--report" => options.report = Some(value()?.into()),
                other => bail!("unknown argument `{other}`\n{USAGE}"),
            }
        }
        Ok(options)
    }
}

/// The runner has a GPU (`LOCAL_IMAGE_REQUIRE_GPU=1`), so the GPU packages' tests run.
fn gpu_runner() -> bool {
    std::env::var("LOCAL_IMAGE_REQUIRE_GPU").is_ok_and(|v| v == "1")
}

/// Writes the git attributes file `RUST_DIFF` and returns its path.
fn rust_diff(root: &Path) -> Result<PathBuf> {
    let path = root.join(RUST_DIFF);
    std::fs::create_dir_all(path.parent().context(RUST_DIFF)?)?;
    std::fs::write(&path, "*.rs diff=rust\n").context(RUST_DIFF)?;
    Ok(path)
}

/// Holds the run lock until dropped; the OS releases it when a run dies.
fn lock(root: &Path) -> Result<File> {
    hold_lock(root, File::try_lock)
}

/// Holds the run lock shared, as a preview does: previews run together, runs wait for none.
fn lock_shared(root: &Path) -> Result<File> {
    hold_lock(root, File::try_lock_shared)
}

fn hold_lock(root: &Path, take: fn(&File) -> std::result::Result<(), TryLockError>) -> Result<File> {
    let path = root.join(LOCK);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let file = File::options().create(true).truncate(false).write(true).open(&path).with_context(|| path.display().to_string())?;
    match take(&file) {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => bail!("another auto-port run holds {}", path.display()),
        Err(TryLockError::Error(e)) => Err(e).with_context(|| path.display().to_string()),
    }
}

/// The commands that judge a port beyond git. Unit tests replace them so that nothing is built.
trait Checks {
    /// The first failing test of `packages`, or why they do not build; `None` when they pass.
    fn test(&mut self, root: &Path, packages: &BTreeSet<String>) -> Result<Option<String>>;
    /// Why the Rust `files` are not formatted, if they are not.
    fn fmt(&mut self, root: &Path, files: &[&str]) -> Result<Option<String>>;
    /// Regenerates the files derived from docs/PORTS.md.
    fn attributions(&mut self, root: &Path) -> Result<()>;
}

/// `cargo test`, `rustfmt --check` and `cargo xtask attributions`.
struct Cargo;

impl Checks for Cargo {
    fn test(&mut self, root: &Path, packages: &BTreeSet<String>) -> Result<Option<String>> {
        let mut cmd = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()));
        cmd.current_dir(root).args(["test", "--offline", "--locked", "--tests"]);
        for package in packages {
            cmd.args(["-p", package]);
        }
        let out = cmd.output().context("could not run cargo test")?;
        Ok((!out.status.success()).then(|| first_failure(&String::from_utf8_lossy(&out.stdout), &String::from_utf8_lossy(&out.stderr))))
    }

    fn fmt(&mut self, root: &Path, files: &[&str]) -> Result<Option<String>> {
        if files.is_empty() {
            return Ok(None);
        }
        let out = Command::new("rustfmt").current_dir(root).args(["--check", "--edition", "2024"]).args(files).output().context("could not run rustfmt")?;
        Ok((!out.status.success()).then(|| format!("rustfmt --check fails on {}", files.join(", "))))
    }

    fn attributions(&mut self, root: &Path) -> Result<()> {
        crate::attributions::run(root, false)
    }
}

/// `<package>::<test>` of the first test cargo reports failed, else `<package>::<first error line>`
/// of the package that did not build, else cargo's first error line.
fn first_failure(stdout: &str, stderr: &str) -> String {
    let test = stdout.lines().find_map(|l| l.strip_prefix("test ")?.strip_suffix(" ... FAILED"));
    // cargo names the failing target's package in its hint "to rerun pass `-p <package> --lib`",
    // and a package that does not build in "could not compile `<package>` (lib test)".
    let package = stderr.lines().find_map(|l| l.split_once("to rerun pass `-p ")).and_then(|(_, rest)| rest.split([' ', '`']).next());
    let unbuilt = stderr.lines().find_map(|l| l.split_once("could not compile `")).and_then(|(_, rest)| rest.split('`').next());
    let error = || stderr.lines().find(|l| l.starts_with("error")).unwrap_or("cargo test failed");
    match (package, test, unbuilt) {
        (Some(package), Some(test), _) => format!("{package}::{test}"),
        (None, Some(test), _) => test.to_string(),
        (_, None, Some(package)) => format!("{package}::{}", error()),
        (_, None, None) => error().to_string(),
    }
}

fn tested_ref(key: &str) -> String {
    format!("refs/auto-port/{key}")
}

fn record_subject(upstream: &Upstream) -> String {
    format!("Record {} commits auto-port did not port", upstream.name)
}

/// One upstream: walks its commits on `auto-port/<repo>`, then returns to the branch it started
/// on. Returns the report and whether any commit needs help.
fn auto_port(root: &Path, upstream: &'static Upstream, options: &Options, checks: &mut dyn Checks) -> Result<(String, bool)> {
    if !git_out(root, &["status", "--porcelain", "--untracked-files=normal"])?.is_empty() {
        bail!("the working tree has changes; commit or stash them first");
    }
    let back = git_out(root, &["symbolic-ref", "--quiet", "--short", "HEAD"]).or_else(|_| git_out(root, &["rev-parse", "HEAD"]))?;
    let result = enter_branch(root, upstream).and_then(|(start, tested)| {
        let mut walk = Walk { root, upstream, options, checks, start, tested, red: BTreeSet::new(), failed: BTreeMap::new(), retried: BTreeMap::new() };
        let result = walk.run();
        // A tool error drops the ports not yet tested; the next run walks their commits again.
        if let Err(e) = &result {
            reset_hard(root, &walk.tested).with_context(|| format!("after: {e:#}"))?;
        }
        result
    });
    let restored = git_out(root, &["checkout", "--quiet", &back]);
    let summary = result?;
    restored?;
    Ok(summary)
}

/// Checks out `auto-port/<repo>` and returns the branch start (the `BASE` commit) and its last
/// tested commit. The branch is cut from `BASE` unless it already descends from it: one that
/// `BASE` has merged moves up to it, and one that has diverged from it is cut again, its ports and
/// ledger rows walked again from the ledger on `BASE`. Ports after the last tested commit are
/// dropped; without a tested commit between `BASE` and the tip, every port is.
fn enter_branch(root: &Path, upstream: &Upstream) -> Result<(String, String)> {
    let key = upstream.key;
    let branch = format!("auto-port/{key}");
    let base = git_out(root, &["rev-parse", "--verify", &format!("{BASE}^{{commit}}")])?;
    let tested = match resume_point(root, key, &base)? {
        Some(tested) => {
            git_out(root, &["checkout", "--quiet", &branch])?;
            let made = git_out(root, &["log", "--format=%s", &format!("{tested}..HEAD")])?;
            let ours = |subject: &str| subject.starts_with(&format!("Port {key} ")) || subject == record_subject(upstream);
            if let Some(other) = made.lines().find(|s| !ours(s)) {
                bail!("{branch} has a commit auto-port did not make after its last tested commit {tested}: {other}");
            }
            reset_hard(root, &tested)?;
            tested
        }
        None => {
            git_out(root, &["checkout", "--quiet", "-B", &branch, &base])?;
            base.clone()
        }
    };
    git_out(root, &["update-ref", &tested_ref(key), &tested])?;
    Ok((base, tested))
}

/// The commit a run continues `auto-port/<key>` from: the branch's last tested commit when the
/// branch descends from `base` (`base` itself when it has none), or None when the run cuts the
/// branch again from `base`.
fn resume_point(root: &Path, key: &str, base: &str) -> Result<Option<String>> {
    let Ok(tip) = git_out(root, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/auto-port/{key}")]) else { return Ok(None) };
    if !is_ancestor(root, base, &tip)? {
        return Ok(None);
    }
    Ok(Some(match git_out(root, &["rev-parse", "--verify", "--quiet", &tested_ref(key)]) {
        Ok(tested) if is_ancestor(root, base, &tested)? && is_ancestor(root, &tested, &tip)? => tested,
        _ => base.to_string(),
    }))
}

/// Moves the branch and the tree to `commit`; anything left over is an error.
fn reset_hard(root: &Path, commit: &str) -> Result<()> {
    git_out(root, &["reset", "--quiet", "--hard", commit])?;
    let left = git_out(root, &["status", "--porcelain", "--untracked-files=normal"])?;
    if !left.is_empty() {
        bail!("git reset --hard {commit} left files behind:\n{left}");
    }
    Ok(())
}

/// What an upstream commit changed, as the screen and the dependency rules read it.
#[derive(Clone, Deserialize, Serialize)]
struct Touches {
    sha: String,
    /// Each file's status letter and path.
    files: Vec<(char, String)>,
    /// Lines added and removed.
    lines: usize,
    /// (path, function) of each hunk whose header names a function.
    functions: BTreeSet<(String, String)>,
}

impl Touches {
    /// Reads `sha` with the hunk headers that the git attributes file `rust_diff` gives.
    fn read(clone: &Path, sha: &str, rust_diff: &Path) -> Result<Touches> {
        let files = raw_changes(clone, sha, None)?.into_iter().map(|(status, path, ..)| (status.chars().next().unwrap_or('?'), path)).collect();
        let attributes = format!("core.attributesFile={}", rust_diff.display());
        let patch = git_out(clone, &["-c", &attributes, "diff-tree", "-p", "-U0", "--no-renames", "--no-commit-id", "--no-color", "--no-ext-diff", sha])?;
        let (mut lines, mut functions, mut path, mut in_hunk) = (0, BTreeSet::new(), None::<&str>, false);
        for line in patch.lines() {
            if line.starts_with("diff --git ") {
                (path, in_hunk) = (None, false);
            } else if let Some(rest) = line.strip_prefix("@@ ") {
                in_hunk = true;
                let function = rest.split_once(" @@").map_or("", |(_, f)| f.trim());
                if let Some(path) = path.filter(|_| !function.is_empty()) {
                    functions.insert((path.to_string(), function.to_string()));
                }
            } else if in_hunk {
                lines += usize::from(line.starts_with(['+', '-']));
            } else if let Some(p) = line.strip_prefix("+++ b/") {
                path = Some(p);
            }
        }
        Ok(Touches { sha: sha.to_string(), files, lines, functions })
    }

    /// Whether this commit changes a file the unported `earlier` added.
    fn needs_file_of(&self, earlier: &Touches) -> bool {
        self.files.iter().any(|(status, path)| *status != 'A' && earlier.files.iter().any(|(s, p)| *s == 'A' && p == path))
    }

    /// A function this commit and the unported `earlier` both change, with its file.
    fn shared_function<'a>(&'a self, earlier: &'a Touches) -> Option<&'a (String, String)> {
        self.functions.intersection(&earlier.functions).next()
    }
}

/// What became of a walked commit.
enum Fate {
    /// Ported and committed as `commit`; `patched` when it carries changes of ours along
    /// (`Placed::keeps_ours`).
    Kept { commit: String, ours: Vec<String>, packages: BTreeSet<String>, patched: bool, untested: Vec<String> },
    /// Not ported: the ledger row's state, reason code and detail.
    Left(State, &'static str, String),
}

struct Walked {
    /// Position in the range past the cutoff.
    index: usize,
    sha: String,
    subject: String,
    /// The commit date, YYYY-MM-DD.
    date: String,
    fate: Fate,
}

/// Why a commit is left before it is placed, by the rules that read only the commit and the map:
/// the screen of `[<repo>.auto]`, then only skipped paths.
fn screened(sha: &str, subject: &str, map: &PathMap, auto: &Auto, clone: &Path, touches: &Touches) -> Result<Option<Fate>> {
    let left = |state, reason, detail: String| Ok(Some(Fate::Left(state, reason, detail)));
    let paths: Vec<&str> = touches.files.iter().map(|(_, path)| path.as_str()).collect();
    match auto.screen(subject, &paths, touches.lines) {
        Some(Screened::Subject(pattern)) => return left(State::Skipped, "subject", pattern),
        Some(Screened::Held(path)) => return left(State::NeedsHelp, "held", path),
        Some(Screened::TooLarge { files, lines }) => return left(State::NeedsHelp, "size", format!("{files} file(s), {lines} changed line(s)")),
        None => {}
    }
    let moved_since = |at: &str| is_ancestor(clone, at, sha);
    if only_skipped(map, &paths, &moved_since)? {
        return left(State::Skipped, "only-skipped-paths", String::new());
    }
    Ok(None)
}

/// Why a commit waits on an earlier one in `open` that is not ported: it changes a file that one
/// added (blocked), or a function that one changed too (a gap).
fn needs_unported(touches: &Touches, open: &[(usize, Touches)]) -> Option<Fate> {
    if let Some((_, earlier)) = open.iter().find(|(_, earlier)| touches.needs_file_of(earlier)) {
        return Some(Fate::Left(State::Blocked, "blocked-by", earlier.sha[..12].to_string()));
    }
    let ((path, function), earlier) = open.iter().find_map(|(_, earlier)| Some((touches.shared_function(earlier)?, earlier)))?;
    Some(Fate::Left(State::NeedsHelp, "gap", format!("{path} `{function}` also changed by unported {}", &earlier.sha[..12])))
}

/// The fate of a commit `port` placed nothing of: refused, or only features we never took.
fn unplaced(sha: &str, outcome: &Outcome) -> Option<Fate> {
    match outcome {
        Outcome::Refused(why) => Some(Fate::Left(State::NeedsHelp, "refused", why.strip_prefix(sha).unwrap_or(why.as_str()).trim().to_string())),
        Outcome::NotTaken(paths) => Some(Fate::Left(State::Skipped, "feature-not-taken", paths.join("; "))),
        _ => None,
    }
}

fn conflicted(files: &[&str]) -> Fate {
    Fate::Left(State::NeedsHelp, "conflict", files.join(", "))
}

/// The rules for a port that placed and merged cleanly that need no build: a placement that
/// followed upstream renames, a registered guard test it changes, a GPU package without a GPU.
/// `retried` is the test an earlier port of the commit failed. The reason code and detail of the
/// first that holds it, else what the port touches.
fn held(root: &Path, verdict: &Verdict, retried: Option<&str>, gpu: bool) -> Result<Result<Touched, (&'static str, String)>> {
    // A placement that rests on following renames is the most judgement a port makes.
    if !verdict.followed.is_empty() {
        return Ok(Err(("followed", verdict.followed.iter().map(ToString::to_string).collect::<Vec<_>>().join("; "))));
    }
    let plan = verdict.plan.as_ref().context("a placed port has a plan")?;
    let ours: Vec<&str> = plan.changes.iter().map(|c| c.ours.as_str()).collect();
    let touched = guards::touched(root, &ours, retried)?;
    if !touched.guard_tests.is_empty() {
        return Ok(Err(("guarded-test", touched.guard_tests.join(", "))));
    }
    if let Some(gpu_package) = touched.packages.iter().find(|p| GPU_PACKAGES.contains(&p.as_str())).filter(|_| !gpu) {
        return Ok(Err(("needs-gpu", gpu_package.clone())));
    }
    Ok(Ok(touched))
}

/// Where commit `sha` that changed `files` lands in our tree by the map alone: the paths of ours
/// they route to, and the packages those are in.
fn lands(root: &Path, map: &PathMap, clone: &Path, sha: &str, files: &[(char, String)]) -> Result<(Vec<String>, Vec<String>)> {
    let moved_since = |at: &str| is_ancestor(clone, at, sha);
    let mut ours = BTreeSet::new();
    for (_, path) in files {
        if let Route::To(to) | Route::Lineage(to) = map.route(path, &moved_since)? {
            ours.insert(to);
        }
    }
    let ours: Vec<String> = ours.into_iter().collect();
    let packages = guards::touched(root, &ours.iter().map(String::as_str).collect::<Vec<_>>(), None)?.packages.into_iter().collect();
    Ok((ours, packages))
}

/// How a batch of kept ports fared.
enum Tested {
    Passed,
    /// The branch start already fails some of the batch's packages: walk the batch again.
    BaselineRed,
    /// The run's kept port at this position broke the tests, saying this; the branch is just
    /// before it.
    Broke(usize, String),
    /// A port an earlier run made broke the tests; the branch is just before it, and its upstream
    /// commit is in `Walk::failed`.
    Restart,
}

struct Walk<'a> {
    root: &'a Path,
    upstream: &'static Upstream,
    options: &'a Options,
    checks: &'a mut dyn Checks,
    /// The branch start: every commit after it is a port or a ledger record.
    start: String,
    /// The last commit of the branch whose tests passed.
    tested: String,
    /// Packages whose tests fail at the branch start, before any port.
    red: BTreeSet<String>,
    /// Upstream commits whose ports by an earlier run broke the tests and were dropped, with what
    /// failed.
    failed: BTreeMap<String, String>,
    /// Upstream commits whose newest ledger row is failed-tests, with the test that failed: a port
    /// that retries one is tested on that test's package too.
    retried: BTreeMap<String, String>,
}

impl Walk<'_> {
    fn run(&mut self) -> Result<(String, bool)> {
        loop {
            if let Some(done) = self.walk()? {
                return Ok(done);
            }
        }
    }

    /// One walk of the range past the cutoff; `None` when a test failure dropped a port an
    /// earlier run made, so the walk starts over from the branch as it now is.
    fn walk(&mut self) -> Result<Option<(String, bool)>> {
        let (root, key) = (self.root, self.upstream.key);
        let clone = self.options.upstream_dir.join(key);
        let mut maps = load_path_maps(root)?;
        let map = maps.remove(key).with_context(|| format!("{PATH_MAP} has no [{key}] table"))?;
        let auto = map.auto.as_ref().with_context(|| format!("{PATH_MAP} has no [{key}.auto] table"))?;
        let md = std::fs::read_to_string(root.join("docs/PORTS.md")).context("docs/PORTS.md")?;
        let cutoff = review_markers(&md)?.remove(key).with_context(|| format!("docs/PORTS.md has no review cutoff for {}", self.upstream.name))?;
        let listed = git_out(&clone, &["rev-list", "--reverse", "--topo-order", "--no-merges", &format!("{cutoff}..origin/HEAD")])?;
        let range: Vec<String> = listed.lines().map(str::to_string).collect();
        let ported = Ported::read(&md, self.upstream)?;
        let rust_diff = rust_diff(root)?;
        let mut ledger = Ledger::load(root, self.upstream)?;
        let skipped: BTreeSet<String> = ledger.latest().filter(|r| r.state == State::Skipped).map(|r| r.sha.clone()).collect();
        self.retried = ledger.latest().filter(|r| r.state == State::FailedTests).map(|r| (r.sha.clone(), r.detail.clone())).collect();
        let to_walk: BTreeSet<&str> = ledger.to_walk(&ported, &range, self.options.retry_needs_help).into_iter().take(self.options.limit).collect();
        let end = range.iter().rposition(|sha| to_walk.contains(sha.as_str())).map_or(0, |i| i + 1);

        let mut walked: Vec<Walked> = Vec::new();
        // Earlier commits of the range that are neither ported nor skipped, by position.
        let mut open: Vec<(usize, Touches)> = Vec::new();
        // Every kept port before this position has passed its tests.
        let (mut tested_at, mut i) = (0, 0);
        loop {
            let kept: Vec<&Walked> = walked.iter().filter(|w| matches!(w.fate, Fate::Kept { .. })).collect();
            let from = kept.iter().position(|w| w.index >= tested_at).unwrap_or(kept.len());
            if from < kept.len() && (kept.len() - from == BATCH || i == end) {
                match self.test_batch(&kept, from)? {
                    Tested::Passed => tested_at = i,
                    Tested::BaselineRed => {
                        (i, tested_at) = (tested_at, tested_at);
                        walked.retain(|w| w.index < i);
                        open.retain(|(j, _)| *j < i);
                    }
                    Tested::Broke(n, why) => {
                        let (index, sha, subject, date) = (kept[n].index, kept[n].sha.clone(), kept[n].subject.clone(), kept[n].date.clone());
                        walked.retain(|w| w.index < index);
                        open.retain(|(j, _)| *j < index);
                        open.push((index, Touches::read(&clone, &sha, &rust_diff)?));
                        walked.push(Walked { index, sha, subject, date, fate: Fate::Left(State::FailedTests, "failed-tests", why) });
                        (i, tested_at) = (index + 1, index + 1);
                    }
                    Tested::Restart => return Ok(None),
                }
                continue;
            }
            if i == end {
                break;
            }
            let sha = &range[i];
            if to_walk.contains(sha.as_str()) {
                let shown = git_out(&clone, &["show", "-s", "--no-show-signature", "--format=%cs %s", sha])?;
                let (date, subject) = shown.split_once(' ').unwrap_or((shown.as_str(), ""));
                let (date, subject) = (date.to_string(), subject.to_string());
                let touches = Touches::read(&clone, sha, &rust_diff)?;
                let fate = match self.failed.get(sha) {
                    Some(why) => Fate::Left(State::FailedTests, "failed-tests", why.clone()),
                    None => self.fate(sha, &subject, &map, auto, &clone, &touches, &open)?,
                };
                if matches!(fate, Fate::Left(state, ..) if state != State::Skipped) {
                    open.push((i, touches));
                }
                walked.push(Walked { index: i, sha: sha.clone(), subject, date, fate });
            } else if !ported.contains(sha) && !skipped.contains(sha) {
                open.push((i, Touches::read(&clone, sha, &rust_diff)?));
            }
            i += 1;
        }

        let date = crate::date::utc_date();
        let rows = walked.iter().filter_map(|w| match &w.fate {
            Fate::Left(state, reason, detail) => {
                Some(Row { sha: w.sha.clone(), state: *state, reason: reason.to_string(), detail: detail.clone(), date: date.clone() })
            }
            Fate::Kept { .. } => None,
        });
        // After the cutoff move, which can fail, so that a first run's new ledger file is not left
        // behind untracked.
        let new_cutoff = self.move_cutoff(&clone, &cutoff, &range, &ported, &skipped, &walked)?;
        ledger.record(rows)?;
        let ledger_file = format!("docs/upstream/ledger/{key}.tsv");
        let mut add = vec!["add", "--", "docs/PORTS.md"];
        add.extend(Some(ledger_file.as_str()).filter(|f| root.join(f).exists()));
        git_out(root, &add)?;
        if !git_out(root, &["diff", "--cached", "--name-only"])?.is_empty() {
            git_out(root, &["commit", "--quiet", "-m", &record_subject(self.upstream)])?;
        }
        self.set_tested()?;
        let needs_help = walked.iter().any(|w| matches!(w.fate, Fate::Left(state, ..) if state != State::Skipped));
        if let Some(dir) = &self.options.report {
            let json = run_json(root, self.upstream, &map, &clone, [&cutoff, &new_cutoff], &walked)?;
            let path = dir.join(format!("{key}.json"));
            std::fs::create_dir_all(dir).with_context(|| dir.display().to_string())?;
            std::fs::write(&path, serde_json::to_string_pretty(&json)?).with_context(|| path.display().to_string())?;
        }
        Ok(Some((report(self.upstream, &cutoff, &new_cutoff, &walked)?, needs_help)))
    }

    /// Why `sha` is not ported, or its port, committed.
    fn fate(&mut self, sha: &str, subject: &str, map: &PathMap, auto: &Auto, clone: &Path, touches: &Touches, open: &[(usize, Touches)]) -> Result<Fate> {
        if let Some(fate) = screened(sha, subject, map, auto, clone, touches)?.or_else(|| needs_unported(touches, open)) {
            return Ok(fate);
        }
        let verdict = port(self.root, self.upstream.key, sha, &self.options.upstream_dir, PortMode::Apply, &PortOptions::default())?;
        match &verdict.outcome {
            Outcome::Conflicts { unmerged, .. } => {
                reset_hard(self.root, "HEAD")?;
                Ok(conflicted(&unmerged.lines().collect::<Vec<_>>()))
            }
            Outcome::Applied { .. } => self.keep(sha, subject, &verdict),
            outcome => unplaced(sha, outcome).with_context(|| format!("port {sha} did not apply: {outcome:?}")),
        }
    }

    /// Commits an applied port, or undoes it when a rule leaves it to a person.
    fn keep(&mut self, sha: &str, subject: &str, verdict: &Verdict) -> Result<Fate> {
        let root = self.root;
        let undo = |reason: &'static str, detail: String| -> Result<Fate> {
            reset_hard(root, "HEAD")?;
            Ok(Fate::Left(State::NeedsHelp, reason, detail))
        };
        let touched = match held(root, verdict, self.retried.get(sha).map(String::as_str), self.options.gpu)? {
            Ok(touched) => touched,
            Err((reason, detail)) => return undo(reason, detail),
        };
        let plan = verdict.plan.as_ref().context("an applied port has a plan")?;
        let ours: Vec<&str> = plan.changes.iter().map(|c| c.ours.as_str()).collect();
        if let Some(red) = touched.packages.intersection(&self.red).next() {
            return undo("baseline-red", red.clone());
        }
        let rust: Vec<&str> = ours.iter().copied().filter(|p| p.ends_with(".rs") && root.join(p).exists()).collect();
        if let Some(why) = self.checks.fmt(root, &rust)? {
            return undo("fmt", why);
        }
        self.checks.attributions(root)?;
        // The tree was clean before the port, so every change in it is the port's.
        git_out(root, &["add", "-A"])?;
        git_out(root, &["commit", "--quiet", "-m", &format!("Port {} {}: {subject}\n\nUpstream commit {sha}", self.upstream.key, &sha[..12])])?;
        Ok(Fate::Kept {
            commit: git_out(root, &["rev-parse", "HEAD"])?,
            ours: ours.iter().map(ToString::to_string).collect(),
            packages: touched.packages,
            patched: plan.changes.iter().any(Placed::keeps_ours),
            untested: plan.untested.clone(),
        })
    }

    /// Tests together the run's kept ports from position `from` of `kept`, which are those after
    /// the last tested commit. On a failure it finds the first port since the branch start that
    /// breaks them and leaves the branch just before it.
    fn test_batch(&mut self, kept: &[&Walked], from: usize) -> Result<Tested> {
        let root = self.root;
        let commits: Vec<String> = kept.iter().filter_map(|w| if let Fate::Kept { commit, .. } = &w.fate { Some(commit.clone()) } else { None }).collect();
        let packages: BTreeSet<String> =
            kept[from..].iter().filter_map(|w| if let Fate::Kept { packages, .. } = &w.fate { Some(packages) } else { None }).flatten().cloned().collect();
        // Without a package there is nothing to test, and `cargo test` would take the workspace.
        let failed = if packages.is_empty() { None } else { self.checks.test(root, &packages)? };
        let Some(why) = failed else {
            self.set_tested()?;
            return Ok(Tested::Passed);
        };
        reset_hard(root, &self.tested)?;
        let Some(why_tested) = self.checks.test(root, &packages)? else {
            let (n, why) = self.bisect(&commits[from..], &packages, why)?;
            return Ok(Tested::Broke(from + n, why));
        };
        if self.tested != self.start {
            reset_hard(root, &self.start)?;
            if self.checks.test(root, &packages)?.is_none() {
                // A port before the batch broke packages it was not tested on.
                let since = git_out(root, &["rev-list", "--reverse", "--first-parent", &format!("{}..{}", self.start, self.tested)])?;
                let since: Vec<String> = since.lines().map(str::to_string).collect();
                let (n, why) = self.bisect(&since, &packages, why_tested)?;
                if let Some(k) = commits.iter().position(|c| *c == since[n]) {
                    return Ok(Tested::Broke(k, why));
                }
                let message = git_out(root, &["log", "-1", "--format=%B", &since[n]])?;
                let sha = message
                    .lines()
                    .find_map(|l| l.strip_prefix("Upstream commit "))
                    .with_context(|| format!("{} is not a port but broke the tests: {why}", since[n]))?;
                self.failed.insert(sha.to_string(), why);
                return Ok(Tested::Restart);
            }
        }
        let mut red = BTreeSet::new();
        for package in &packages {
            if self.checks.test(root, &BTreeSet::from([package.clone()]))?.is_some() {
                red.insert(package.clone());
            }
        }
        // Packages that fail only together are all held.
        self.red.extend(if red.is_empty() { packages } else { red });
        reset_hard(root, &self.tested)?;
        Ok(Tested::BaselineRed)
    }

    /// The position in `commits`, a run of the branch whose parent passes the tests of `packages`
    /// and whose last commit fails them saying `why`, of the first commit that fails them, and
    /// what it says. Leaves the branch just before it, as the last tested commit.
    fn bisect(&mut self, commits: &[String], packages: &BTreeSet<String>, mut why: String) -> Result<(usize, String)> {
        // The first `good` commits pass and the first `bad` fail.
        let (mut good, mut bad) = (0, commits.len());
        while bad - good > 1 {
            let mid = (good + bad) / 2;
            reset_hard(self.root, &commits[mid - 1])?;
            match self.checks.test(self.root, packages)? {
                None => good = mid,
                Some(said) => (bad, why) = (mid, said),
            }
        }
        reset_hard(self.root, &format!("{}^", commits[bad - 1]))?;
        self.set_tested()?;
        Ok((bad - 1, why))
    }

    fn set_tested(&mut self) -> Result<()> {
        self.tested = git_out(self.root, &["rev-parse", "HEAD"])?;
        git_out(self.root, &["update-ref", &tested_ref(self.upstream.key), &self.tested]).map(drop)
    }

    /// Moves the review cutoff in docs/PORTS.md to the last commit of the range up to which every
    /// commit is ported or skipped, so that open commits stay in the range and are walked again.
    /// Returns the cutoff after the move.
    fn move_cutoff(&self, clone: &Path, cutoff: &str, range: &[String], ported: &Ported, skipped: &BTreeSet<String>, walked: &[Walked]) -> Result<String> {
        let fates: BTreeMap<&str, &Fate> = walked.iter().map(|w| (w.sha.as_str(), &w.fate)).collect();
        let closed = |sha: &String| match fates.get(sha.as_str()) {
            Some(fate) => matches!(fate, Fate::Kept { .. } | Fate::Left(State::Skipped, ..)),
            None => ported.contains(sha) || skipped.contains(sha),
        };
        let closed_up_to = range.iter().take_while(|sha| closed(sha)).count();
        // A commit past the cutoff need not descend from it; the cutoff only moves forward.
        for sha in range[..closed_up_to].iter().rev() {
            if is_ancestor(clone, cutoff, sha)? {
                upstream_reviewed(self.root, self.upstream.key, sha, &self.options.upstream_dir)?;
                return Ok(sha.clone());
            }
        }
        Ok(cutoff.to_string())
    }
}

/// Whether every path of a commit is one the map skips.
fn only_skipped(map: &PathMap, paths: &[&str], moved_since: &dyn Fn(&str) -> Result<bool>) -> Result<bool> {
    for path in paths {
        if *path == ROOT_MANIFEST || map.route(path, moved_since)? != Route::Skip {
            return Ok(false);
        }
    }
    Ok(true)
}

fn report(upstream: &Upstream, cutoff: &str, new_cutoff: &str, walked: &[Walked]) -> Result<String> {
    let mut out = String::new();
    let name = upstream.name;
    writeln!(
        out,
        "Upstream auto-port {}  {name} cutoff {} -> {}, {} commit(s) walked",
        crate::date::utc_date(),
        &cutoff[..12],
        &new_cutoff[..12],
        walked.len()
    )?;
    let kept: Vec<&Walked> = walked.iter().filter(|w| matches!(w.fate, Fate::Kept { .. })).collect();
    writeln!(out, "Updated ({})", kept.len())?;
    for w in kept {
        let Fate::Kept { ours, packages, patched, untested, .. } = &w.fate else { continue };
        let tests: Vec<String> = packages.iter().map(|p| format!("-p {p}")).collect();
        let tests = if tests.is_empty() { "none".to_string() } else { format!("{} passed", tests.join(" ")) };
        let how = if *patched { "merged" } else { "clean" };
        writeln!(out, "  {} {}  {}  {how}  tests: {tests}", &w.sha[..12], w.subject, ours.join(", "))?;
        for path in untested {
            writeln!(out, "    ported without upstream test {path}")?;
        }
    }
    let help = left(walked, &[State::NeedsHelp, State::FailedTests]);
    writeln!(out, "Needs help ({})", help.len())?;
    for (w, reason, detail) in help {
        writeln!(out, "  {} {}  {reason}: {detail}", &w.sha[..12], w.subject)?;
    }
    let mut skipped: BTreeMap<&str, usize> = BTreeMap::new();
    for (_, reason, _) in left(walked, &[State::Skipped]) {
        *skipped.entry(reason).or_default() += 1;
    }
    writeln!(out, "Skipped ({})", skipped.values().sum::<usize>())?;
    for (reason, n) in skipped {
        writeln!(out, "  {reason}: {n}")?;
    }
    let blocked = left(walked, &[State::Blocked]);
    writeln!(out, "Blocked ({})", blocked.len())?;
    for (w, _, by) in blocked {
        writeln!(out, "  {} {}  blocked by {by}", &w.sha[..12], w.subject)?;
    }
    Ok(out)
}

/// One upstream's run as the updater window reads it, written beside the report as `<repo>.json`.
#[derive(Serialize)]
struct RunJson<'a> {
    kind: &'static str,
    generated: String,
    repo: &'static str,
    name: &'static str,
    branch: String,
    cutoff: &'a str,
    new_cutoff: &'a str,
    counts: BTreeMap<&'static str, usize>,
    commits: Vec<RunCommit<'a>>,
}

#[derive(Serialize)]
struct RunCommit<'a> {
    sha: &'a str,
    subject: &'a str,
    date: &'a str,
    result: &'static str,
    reason: &'a str,
    detail: &'a str,
    /// Our files the port changed; for a commit not ported, where the map places its files.
    ours: Vec<String>,
    packages: Vec<String>,
    /// Our port commit.
    commit: Option<&'a str>,
    /// The packages whose tests passed with the port.
    tested: Vec<String>,
    untested_upstream_tests: &'a [String],
}

const RESULTS: [&str; 6] = ["updated", "patched", "review", "failed-tests", "skipped", "blocked"];

fn run_json<'a>(
    root: &Path,
    upstream: &Upstream,
    map: &PathMap,
    clone: &Path,
    [cutoff, new_cutoff]: [&'a str; 2],
    walked: &'a [Walked],
) -> Result<RunJson<'a>> {
    let mut commits = Vec::new();
    for w in walked {
        let commit = match &w.fate {
            Fate::Kept { commit, ours, packages, patched, untested } => {
                let packages: Vec<String> = packages.iter().cloned().collect();
                let result = if *patched { "patched" } else { "updated" };
                let (sha, subject, date) = (&w.sha, &w.subject, &w.date);
                RunCommit {
                    sha,
                    subject,
                    date,
                    result,
                    reason: "",
                    detail: "",
                    ours: ours.clone(),
                    packages: packages.clone(),
                    commit: Some(commit),
                    tested: packages,
                    untested_upstream_tests: untested,
                }
            }
            Fate::Left(state, reason, detail) => {
                let result = match state {
                    State::Skipped => "skipped",
                    State::NeedsHelp => "review",
                    State::FailedTests => "failed-tests",
                    State::Blocked => "blocked",
                };
                let (ours, packages) = if *state == State::Skipped {
                    (Vec::new(), Vec::new())
                } else {
                    let files: Vec<(char, String)> =
                        raw_changes(clone, &w.sha, None)?.into_iter().map(|(status, path, ..)| (status.chars().next().unwrap_or('?'), path)).collect();
                    lands(root, map, clone, &w.sha, &files)?
                };
                let (sha, subject, date) = (&w.sha, &w.subject, &w.date);
                RunCommit { sha, subject, date, result, reason, detail, ours, packages, commit: None, tested: Vec::new(), untested_upstream_tests: &[] }
            }
        };
        commits.push(commit);
    }
    let mut counts: BTreeMap<&'static str, usize> = RESULTS.iter().map(|r| (*r, 0)).collect();
    for c in &commits {
        *counts.entry(c.result).or_default() += 1;
    }
    Ok(RunJson {
        kind: "run",
        generated: crate::date::utc_timestamp(),
        repo: upstream.key,
        name: upstream.name,
        branch: format!("auto-port/{}", upstream.key),
        cutoff,
        new_cutoff,
        counts,
        commits,
    })
}

/// The walked commits left in one of `states`, with their reason and detail.
fn left<'a>(walked: &'a [Walked], states: &[State]) -> Vec<(&'a Walked, &'static str, &'a str)> {
    walked.iter().filter_map(|w| if let Fate::Left(s, r, d) = &w.fate { states.contains(s).then_some((w, *r, d.as_str())) } else { None }).collect()
}

#[cfg(test)]
mod tests;
