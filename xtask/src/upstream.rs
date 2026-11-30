//! The storytold upstreams (PhotoCraft, LightCraft, VectorCraft, craft-libs) and the tools that bring their
//! commits into Local Image.
//!
//! The commands read the clones under `--upstream-dir` (default `target/upstream/<key>`) and never
//! clone or fetch a branch; in a blob-less clone git downloads the file contents it needs on
//! demand, and `port` downloads the ones it is about to compare in one batch.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::attributions::{self, plain, table_rows};

/// A storytold upstream: `key` is its repository name and the folder of its clone.
#[derive(Debug, PartialEq)]
pub struct Upstream {
    pub key: &'static str,
    pub name: &'static str,
    pub url: &'static str,
    pub licence: &'static str,
}

pub const UPSTREAMS: [Upstream; 4] = [
    Upstream { key: "photocraft", name: "PhotoCraft", url: "https://github.com/storytold/photocraft", licence: "MIT OR Apache-2.0" },
    Upstream { key: "lightcraft", name: "LightCraft", url: "https://github.com/storytold/lightcraft", licence: "MIT OR Apache-2.0" },
    Upstream { key: "vectorcraft", name: "VectorCraft", url: "https://github.com/storytold/vectorcraft", licence: "MIT OR Apache-2.0" },
    Upstream { key: "craft-libs", name: "craft-libs", url: "https://github.com/storytold/craft-libs", licence: "MIT OR Apache-2.0" },
];

pub fn by_key(key: &str) -> Option<&'static Upstream> {
    UPSTREAMS.iter().find(|u| u.key == key)
}

pub fn is_full_sha(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn git(dir: &Path) -> Command {
    let mut c = Command::new("git");
    c.arg("-C").arg(dir);
    c
}

/// Runs git in `dir` and returns its trimmed stdout; failure is an error carrying git's message.
fn git_out(dir: &Path, args: &[&str]) -> Result<String> {
    let out = git(dir).args(args).output().context("could not run git")?;
    if !out.status.success() {
        bail!("git -C {} {}: {}", dir.display(), args.join(" "), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Runs `cmd` with `input` on its stdin and collects its output.
fn output_with_stdin(cmd: &mut Command, input: Vec<u8>) -> Result<Output> {
    let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().context("could not run git")?;
    let mut stdin = child.stdin.take().context("no stdin pipe")?;
    // A separate writer keeps a large input from blocking while git fills its stdout.
    let writer = std::thread::spawn(move || stdin.write_all(&input));
    let out = child.wait_with_output()?;
    let written = writer.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic));
    // A command that failed may have stopped reading; its own error matters more than the pipe's.
    if out.status.success() {
        written?;
    }
    Ok(out)
}

/// The full hash of `rev` in the clone `dir`. A commit the clone lacks stays unknown: without
/// GIT_NO_LAZY_FETCH a blob-less clone would download any full hash the remote can serve.
fn resolve_commit(dir: &Path, rev: &str) -> Result<String> {
    let out = git(dir)
        .env("GIT_NO_LAZY_FETCH", "1")
        .args(["rev-parse", "--verify", "--quiet", &format!("{rev}^{{commit}}")])
        .output()
        .context("could not run git")?;
    if !out.status.success() {
        bail!("{rev} is not a commit in {}: run `git -C {} fetch origin`", dir.display(), dir.display());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Whether `ancestor` is `commit` or one of its ancestors.
fn is_ancestor(dir: &Path, ancestor: &str, commit: &str) -> Result<bool> {
    let out = git(dir).args(["merge-base", "--is-ancestor", ancestor, commit]).output().context("could not run git")?;
    match out.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => bail!("git merge-base {ancestor} {commit} in {}: {}", dir.display(), String::from_utf8_lossy(&out.stderr).trim()),
    }
}

/// Why `sha` cannot be taken from the clone: its main branch does not contain it. The head of an
/// unmerged or rejected pull request is such a commit, and nobody upstream accepted it.
fn off_main(clone: &Path, upstream: &Upstream, sha: &str) -> Result<Option<String>> {
    Ok((!is_ancestor(clone, sha, "origin/HEAD")?).then(|| format!("{sha} is not on {}'s main branch (origin/HEAD of {})", upstream.name, clone.display())))
}

/// `md` with its 0-based line `index` replaced by `line`, keeping the line ending.
fn replace_line(md: &str, index: usize, line: &str) -> String {
    md.split_inclusive('\n')
        .enumerate()
        .map(|(i, l)| if i == index { format!("{line}{}", &l[l.trim_end_matches(['\r', '\n']).len()..]) } else { l.to_string() })
        .collect()
}

// Review cutoffs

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

// Path map

pub const PATH_MAP: &str = "docs/upstream-paths.toml";

/// One upstream's table in docs/upstream-paths.toml (its header comment explains the entries).
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct PathMap {
    #[serde(default)]
    map: BTreeMap<String, String>,
    #[serde(default)]
    moved: BTreeMap<String, Moved>,
    #[serde(default)]
    unmapped: BTreeMap<String, String>,
    #[serde(default)]
    skip: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Moved {
    ours: String,
    to: String,
    at: String,
}

/// What happens to an upstream path.
#[derive(Debug, PartialEq)]
enum Route {
    To(String),
    Skip,
    Refuse(String),
}

enum Rule<'a> {
    Map(&'a str),
    Moved(&'a Moved),
    Unmapped(&'a str),
    Skip,
}

impl PathMap {
    fn rules(&self) -> impl Iterator<Item = (&str, Rule<'_>)> {
        let map = self.map.iter().map(|(p, ours)| (p.as_str(), Rule::Map(ours)));
        let moved = self.moved.iter().map(|(p, m)| (p.as_str(), Rule::Moved(m)));
        let unmapped = self.unmapped.iter().map(|(p, why)| (p.as_str(), Rule::Unmapped(why)));
        map.chain(moved).chain(unmapped).chain(self.skip.iter().map(|p| (p.as_str(), Rule::Skip)))
    }

    /// The longest prefix rule for `path`. `moved_since(at)` says whether the commit being ported
    /// is `at` or a descendant of it.
    fn route(&self, path: &str, moved_since: &dyn Fn(&str) -> Result<bool>) -> Result<Route> {
        let matches = |prefix: &str| path == prefix || (prefix.ends_with('/') && path.starts_with(prefix));
        let best = self.rules().filter(|(p, _)| matches(p)).max_by_key(|(p, _)| p.len());
        Ok(match best {
            None => Route::Refuse(format!("not in {PATH_MAP}; add it there")),
            Some((p, Rule::Map(ours))) => Route::To(format!("{ours}{}", &path[p.len()..])),
            Some((p, Rule::Moved(m))) => {
                if moved_since(&m.at)? {
                    Route::Refuse(format!("moved to {} in {}; port by hand into {}", m.to, m.at, m.ours))
                } else {
                    Route::To(format!("{}{}", m.ours, &path[p.len()..]))
                }
            }
            Some((_, Rule::Unmapped(why))) => Route::Refuse(why.to_string()),
            Some((_, Rule::Skip)) => Route::Skip,
        })
    }
}

/// Upstream key → its path map.
fn load_path_maps(root: &Path) -> Result<BTreeMap<String, PathMap>> {
    parse_path_maps(&std::fs::read_to_string(root.join(PATH_MAP)).context(PATH_MAP)?).context(PATH_MAP)
}

/// Reads the maps and refuses entries that would send two upstream directories into one of ours
/// (patches from unrelated histories would merge into the same files) or that glue a path onto a
/// target without its `/`.
fn parse_path_maps(text: &str) -> Result<BTreeMap<String, PathMap>> {
    let maps: BTreeMap<String, PathMap> = toml::from_str(text)?;
    let mut targets: Vec<&str> = Vec::new();
    for (key, map) in &maps {
        if by_key(key).is_none() {
            bail!("unknown upstream `{key}`");
        }
        let mut prefixes: Vec<&str> = map.rules().map(|(p, _)| p).collect();
        prefixes.sort_unstable();
        if let Some(w) = prefixes.windows(2).find(|w| w[0] == w[1]) {
            bail!("[{key}] lists `{}` twice", w[0]);
        }
        for (from, ours) in map.map.iter().chain(map.moved.iter().map(|(p, m)| (p, &m.ours))) {
            if from.ends_with('/') != ours.ends_with('/') {
                bail!("[{key}] `{from}` and `{ours}` must both end with `/` or neither");
            }
            targets.push(ours);
        }
    }
    targets.sort_unstable();
    if let Some(w) = targets.windows(2).find(|w| w[0] == w[1] || (w[0].ends_with('/') && w[1].starts_with(w[0]))) {
        bail!("`{}` and `{}` overlap: two upstream paths would land in the same files of ours", w[0], w[1]);
    }
    Ok(maps)
}

// port

/// What `cargo xtask port` does with the commit.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PortMode {
    Apply,
    /// Print the mapping, the PORTS.md row and whether the patch applies; write nothing.
    DryRun,
    /// Only append the PORTS.md row, for a port finished by hand.
    Record,
}

/// How `port` ended; `code` is the process exit status (an error exits 1).
#[derive(Debug, PartialEq)]
pub enum PortStatus {
    Applied,
    /// Nothing was written; the reason why.
    Refused(String),
    Conflicts,
}

impl PortStatus {
    pub fn code(&self) -> i32 {
        match self {
            PortStatus::Applied => 0,
            PortStatus::Refused(_) => 2,
            PortStatus::Conflicts => 3,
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
struct Change {
    /// git's status letter: A added, M modified, D deleted, T type changed.
    status: char,
    from: String,
    ours: String,
    /// The upstream's blob before the commit; all zeros for an added file.
    pre: String,
}

/// How our committed file compares with the upstream's before the commit.
#[derive(Debug, PartialEq)]
enum Local {
    Missing,
    Pristine,
    Changed,
}

fn local_state(root: &Path, ours: &str, pre: &str) -> Result<Local> {
    let out = git(root).args(["rev-parse", "--verify", "--quiet", &format!("HEAD:{ours}")]).output().context("could not run git")?;
    Ok(if !out.status.success() {
        Local::Missing
    } else if String::from_utf8_lossy(&out.stdout).trim() == pre {
        Local::Pristine
    } else {
        Local::Changed
    })
}

/// The directory of `path`, with its trailing slash; `""` at the root.
fn parent(path: &str) -> &str {
    path.rfind('/').map_or("", |i| &path[..=i])
}

/// Whether `rev` of `repo` has a file or directory at `path` (`""` is the root). It reads trees
/// only: `cat-file -e` would download a file's blob in a blob-less clone.
fn has_path(repo: &Path, rev: &str, path: &str) -> Result<bool> {
    let mut ls = vec!["ls-tree", "-z", rev];
    let path = path.trim_end_matches('/');
    if !path.is_empty() {
        ls.extend(["--", path]);
    }
    let out = git(repo).args(&ls).stderr(Stdio::null()).output().context("could not run git")?;
    Ok(out.status.success() && !out.stdout.is_empty())
}

/// Whether any parent of `commit` holds `path`.
fn in_a_parent(repo: &Path, commit: &str, path: &str) -> Result<bool> {
    for parent in git_out(repo, &["rev-parse", &format!("{commit}^@")])?.lines() {
        if has_path(repo, parent, path)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Places the files upstream moved after we took them. A modified or deleted file whose mapped path
/// we lack goes to our file under one of its earlier upstream names. A new file in a directory a
/// traced file moved into is placed by the map when we have that directory and the upstream had
/// it before the move. Otherwise the file follows the move only if the upstream moved the whole
/// directory in one step and we have no file at the followed path; else it is refused. Two
/// candidates are refused, naming both, and so are two changes that land on one file of ours.
fn follow_renames(
    root: &Path,
    clone: &Path,
    sha: &str,
    map: &PathMap,
    moved_since: &dyn Fn(&str) -> Result<bool>,
    changes: &mut [Change],
    refused: &mut Vec<String>,
) -> Result<()> {
    let mut moves: Vec<DirMove> = Vec::new();
    for c in changes.iter_mut().filter(|c| c.status != 'A') {
        if local_state(root, &c.ours, "")? != Local::Missing {
            continue;
        }
        let names = match earlier_names(root, clone, sha, map, moved_since, &c.from)? {
            Ok(names) => names,
            Err(why) => {
                refused.push(format!("{}: {why}", c.from));
                continue;
            }
        };
        match names.as_slice() {
            [] => {}
            [Earlier { name: before, ours, moved_in }] => {
                println!("followed upstream rename {before} -> {}", c.from);
                if let Some((at, from)) = moved_in {
                    let (now, before) = (parent(&c.from).to_string(), parent(before).to_string());
                    moves.push(DirMove { now, before, at: at.clone(), from: from.clone() });
                }
                c.ours = ours.clone();
            }
            many => {
                let names: Vec<String> = many.iter().map(|e| format!("{} (our {})", e.name, e.ours)).collect();
                refused.push(format!("{}: earlier upstream names match more than one file of ours: {}", c.from, names.join(", ")));
            }
        }
    }
    for c in changes.iter_mut().filter(|c| c.status == 'A') {
        let Some(now) = moves.iter().map(|m| &m.now).filter(|now| c.from.starts_with(now.as_str())).max_by_key(|now| now.len()) else { continue };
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
        if has_path(root, "HEAD", ours_now)? && had_before_moves(clone, &into_now, now)? {
            continue;
        }
        if let Some(why) = partial_dir_move(clone, sha, &into_now, before, now)? {
            refused.push(format!("{}: {why}; place it by hand", c.from));
            continue;
        }
        let renamed = format!("{before}{rest}");
        match map.route(&renamed, moved_since)? {
            Route::To(ours) if local_state(root, &ours, "")? != Local::Missing => {
                refused.push(format!("{}: following upstream rename {before} -> {now} lands on our {ours}, which we already have", c.from));
            }
            Route::To(ours) => {
                println!("followed upstream rename {before} -> {now} for {}", c.from);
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
    Ok(())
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
    let out = output_with_stdin(git(clone).args(["mktree", "--missing", "--batch"]), entries.into_bytes())?;
    if !out.status.success() {
        bail!("git mktree: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    let trees = String::from_utf8_lossy(&out.stdout);
    let trees: Vec<&str> = trees.lines().collect();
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

/// `git diff-tree --stdin -r -z` with `args`, given one line per diff: `<commit>` (against its
/// parent), `<commit> <parent>` or `<tree> <tree>`.
fn diff_tree_stdin(clone: &Path, args: &[&str], pairs: String) -> Result<String> {
    let out = output_with_stdin(git(clone).args(["diff-tree", "--stdin", "-r", "-z"]).args(args), pairs.into_bytes())?;
    if !out.status.success() {
        bail!("git diff-tree --stdin: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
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

/// The renames (`R`) and copies (`C`) git finds in `commit` with `find` (`-M` or `-C`), as
/// (status, old path, new path).
fn paired(clone: &Path, commit: &str, find: &str) -> Result<Vec<(char, String, String)>> {
    let diff = git_out(clone, &["diff-tree", "-r", "-z", find, "--no-commit-id", "--name-status", commit])?;
    let mut pairs = Vec::new();
    let mut fields = diff.split('\0').filter(|f| !f.is_empty());
    while let (Some(status), Some(old)) = (fields.next(), fields.next()) {
        // Renames and copies name two paths, everything else one.
        if status.starts_with(['R', 'C']) {
            let new = fields.next().unwrap_or_default();
            pairs.push((status.chars().next().unwrap_or('?'), old.to_string(), new.to_string()));
        }
    }
    Ok(pairs)
}

/// The files `commit` changed against `parent` (its first parent when `None`), without rename
/// pairing: (status, path, blob before, blob after).
fn raw_changes(clone: &Path, commit: &str, parent: Option<&str>) -> Result<Vec<(String, String, String, String)>> {
    let raw = diff_tree_stdin(clone, &RAW, diff_line(commit, parent))?;
    let changes = raw_by_commit(&raw)?.into_iter().flat_map(|(_, changes)| changes);
    Ok(changes.map(|(status, name, pre, post)| (status.to_string(), name.to_string(), pre.to_string(), post.to_string())).collect())
}

/// `diff-tree` switches for file changes without rename pairing, with whole blob ids.
const RAW: [&str; 3] = ["--no-renames", "--raw", "--no-abbrev"];

/// One file a commit changed: (status, path, blob before, blob after).
type RawChange<'a> = (&'a str, &'a str, &'a str, &'a str);

/// Each commit in the output of `diff_tree_stdin` with `RAW`, with the files it changed.
/// Submodule entries name commits, not file content, and are left out.
fn raw_by_commit(raw: &str) -> Result<Vec<(&str, Vec<RawChange<'_>>)>> {
    // `<commit>\0`, then `:<mode> <mode> <blob before> <blob after> <status>\0<path>\0` per file.
    let mut fields = raw.split('\0').filter(|f| !f.is_empty()).peekable();
    let mut commits = Vec::new();
    while let Some(commit) = fields.next() {
        let mut changes = Vec::new();
        while let Some(meta) = fields.next_if(|f| f.starts_with(':')) {
            let (Some(name), [old_mode, new_mode, pre, post, status]) = (fields.next(), &meta.split(' ').collect::<Vec<_>>()[..]) else {
                bail!("unexpected git diff-tree entry {meta}")
            };
            if *old_mode != ":160000" && *new_mode != "160000" {
                changes.push((*status, name, *pre, *post));
            }
        }
        commits.push((commit, changes));
    }
    Ok(commits)
}

/// Downloads in one batch the blobs among `ids` that a blob-less clone lacks, which git would
/// otherwise fetch one comparison at a time. It runs the fetch git runs for a missing object: it
/// names objects, not branches, so no ref moves. A clone without a promisor remote has them all.
fn prefetch<'a>(clone: &Path, ids: impl IntoIterator<Item = &'a str>) -> Result<()> {
    let promisors = git(clone).args(["config", "--get-regexp", r"^remote\..*\.promisor$"]).output().context("could not run git")?;
    let promisors = String::from_utf8_lossy(&promisors.stdout);
    let Some(remote) = promisors.lines().find_map(|line| line.strip_prefix("remote.")?.strip_suffix(".promisor true")) else { return Ok(()) };
    let ids: BTreeSet<&str> = ids.into_iter().filter(|id| !id.bytes().all(|b| b == b'0')).collect();
    let wanted: String = ids.iter().map(|id| format!("{id}\n")).collect();
    let present =
        output_with_stdin(git(clone).env("GIT_NO_LAZY_FETCH", "1").args(["cat-file", "--batch-check=%(objectname) %(objecttype)"]), wanted.into_bytes())?;
    let missing: String =
        String::from_utf8_lossy(&present.stdout).lines().filter_map(|line| line.strip_suffix(" missing")).map(|id| format!("{id}\n")).collect();
    if missing.is_empty() {
        return Ok(());
    }
    let fetch = [
        "-c",
        "fetch.negotiationAlgorithm=noop",
        "fetch",
        remote,
        "--no-tags",
        "--no-write-fetch-head",
        "--recurse-submodules=no",
        "--filter=blob:none",
        "--stdin",
    ];
    let out = output_with_stdin(git(clone).args(fetch), missing.into_bytes())?;
    if !out.status.success() {
        bail!("git fetch of missing blobs from {remote}: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

/// A line of `diff_tree_stdin` input: `commit` against `parent`, or against its first parent.
fn diff_line(commit: &str, parent: Option<&str>) -> String {
    parent.map_or_else(|| format!("{commit}\n"), |parent| format!("{commit} {parent}\n"))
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
    let out = output_with_stdin(git(clone).args(["mktree", "--missing", "--batch"]), entries.into_bytes())?;
    if !out.status.success() {
        bail!("git mktree: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    let trees = String::from_utf8_lossy(&out.stdout);
    let pairs: String = trees.lines().collect::<Vec<_>>().chunks(2).map(|pair| format!("{}\n", pair.join(" "))).collect();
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

/// The files under `dir` (`""` is the root) at `rev`.
fn files_under(repo: &Path, rev: &str, dir: &str) -> Result<Vec<String>> {
    let mut ls = vec!["ls-tree", "-r", "-z", "--name-only", rev];
    if !dir.is_empty() {
        ls.extend(["--", dir]);
    }
    Ok(git_out(repo, &ls)?.split('\0').filter(|p| !p.is_empty()).map(str::to_string).collect())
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
    let tree = |entries: String| -> Result<String> {
        let out = output_with_stdin(git(clone).args(["mktree", "--missing"]), entries.into_bytes())?;
        if !out.status.success() {
            bail!("git mktree: {}", String::from_utf8_lossy(&out.stderr).trim());
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    };
    let (old, new) = (tree(format!("100644 blob {pre}\told\n{rivals}"))?, tree(format!("100644 blob {post}\tnew\n"))?);
    let pairing = git_out(clone, &["diff-tree", "-z", "-M", "--name-status", &old, &new])?;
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

/// The earlier upstream names of `path` before `sha` whose mapped file we have, with that file, or
/// why those names cannot be trusted. Exact renames are followed first; similar ones only when
/// exact renames find nothing. `--follow` follows a name, not a file, and also reports copies: the
/// walk stops at the file's creation (`A`) and at a copy (`C`), since what precedes either is
/// another file's history. It also stops at a commit that does not come before the one that
/// renamed the current name away: `--follow` keeps one name across all lines, so there it walks
/// into another line's file of that name, and where the file took the name is unknown, which is
/// refused. A name the upstream still has at `sha^` is skipped: our file under it is that file's
/// copy. A name that held another file before this one took it, or that the
/// upstream touched again after renaming it away, is refused: our file under it may be a copy of
/// that other file, not of this one's past. So is a name another line also renamed or deleted:
/// a merge may keep two files of it. So is a name reached only past a doubtful step: the
/// upstream overwrote the file with another one, rewrote it or changed its type, in `sha` or
/// before it, or renamed it in a commit that git, pairing the whole commit, does not see as that
/// rename, or a merge put another file at one of its names (see `merge_doubt`).
fn earlier_names(
    root: &Path,
    clone: &Path,
    sha: &str,
    map: &PathMap,
    moved_since: &dyn Fn(&str) -> Result<bool>,
    path: &str,
) -> Result<Result<Vec<Earlier>, String>> {
    let pre = format!("{sha}^");
    for renames in ["-M100%", "-M"] {
        let log = git_out(clone, &["log", "--follow", renames, "--name-status", "--format=%H", &pre, "--", path])?;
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
            if local_state(root, &ours, "")? == Local::Missing || found.iter().any(|e| e.ours == ours) || has_path(clone, &pre, name)? {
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

const COMMIT_SECTION: &str = "## Upstream commit ports";

/// `cargo xtask port <repo> <sha>`: applies one upstream commit at our paths with a three-way
/// merge, staged but not committed, and records it in PORTS.md. Says for each file whether ours
/// has local changes. Refuses, writing nothing to the tree or index, on a dirty tree, an unknown,
/// merge or unmerged commit, a commit already recorded, any path the map cannot place, and a
/// deletion of a file of ours that has local changes or that `--allow-delete` did not permit.
/// The upstream blobs a merge needs are copied into our object store (unreachable until used).
pub fn port(root: &Path, key: &str, rev: &str, upstream_dir: &Path, mode: PortMode, options: &PortOptions) -> Result<PortStatus> {
    let upstream = by_key(key).with_context(|| format!("unknown upstream `{key}`"))?;
    let clone = upstream_dir.join(key);
    git_out(&clone, &["rev-parse", "--git-dir"]).with_context(|| format!("no clone of {} in {}", upstream.name, clone.display()))?;
    let refuse = |why: String| Ok(PortStatus::Refused(why));
    let status = git_out(root, &["status", "--porcelain", "--untracked-files=normal"])?;
    if !status.is_empty() {
        return refuse(format!("the working tree has changes; commit or stash them first:\n{status}"));
    }
    let sha = match resolve_commit(&clone, rev) {
        Ok(sha) => sha,
        Err(e) => return refuse(e.to_string()),
    };
    if let Some(why) = off_main(&clone, upstream, &sha)? {
        return refuse(why);
    }
    if git_out(&clone, &["rev-list", "--parents", "-n1", &sha])?.split_whitespace().count() > 2 {
        return refuse(format!("{sha} is a merge commit; port its parents' commits instead"));
    }
    let ports_path = root.join("docs/PORTS.md");
    let md = std::fs::read_to_string(&ports_path).context("docs/PORTS.md")?;
    let in_files = attributions::parse_ports(&md).into_iter().map(|r| (r.commit, "a file table"));
    let in_commits = attributions::parse_commit_ports(&md)?.into_iter().map(|c| (c.commit, "the commit table"));
    if let Some((c, table)) = in_files.chain(in_commits).find(|(c, _)| sha.starts_with(c.as_str())) {
        return refuse(format!("{sha} is already recorded in {table} of docs/PORTS.md (as {c})"));
    }

    let maps = load_path_maps(root)?;
    let map = maps.get(key).with_context(|| format!("{PATH_MAP} has no [{key}] table"))?;
    let touched = git(&clone).args(["diff-tree", "-r", "--root", "--no-commit-id", "--raw", "--no-abbrev", "--no-renames", "-z", &sha]).output()?;
    if !touched.status.success() {
        bail!("git diff-tree {sha}: {}", String::from_utf8_lossy(&touched.stderr).trim());
    }
    let moved_since = |at: &str| is_ancestor(&clone, at, &sha);
    let (mut changes, mut dropped, mut refused) = (Vec::new(), Vec::new(), Vec::new());
    // Each entry is `:<modes> <blob before> <blob after> <status>`, then the path.
    let mut fields = touched.stdout.split(|&b| b == 0).filter(|p| !p.is_empty());
    while let Some(meta) = fields.next() {
        let meta = String::from_utf8_lossy(meta);
        let (Some(raw), [_, _, pre, _, status]) = (fields.next(), &meta.split(' ').collect::<Vec<_>>()[..]) else {
            bail!("unexpected git diff-tree entry {meta}")
        };
        let status = status.chars().next().unwrap_or('?');
        let path = String::from_utf8_lossy(raw).into_owned();
        // Patch headers quote such paths, or end them with a tab when they hold a space, and the
        // header rewrite matches them literally.
        if raw.iter().any(|&b| !(0x21..0x7f).contains(&b) || b == b'"' || b == b'\\') {
            refused.push(format!("{path}: a path the patch headers cannot carry as it is; port by hand"));
            continue;
        }
        match map.route(&path, &moved_since)? {
            Route::To(ours) => changes.push(Change { status, from: path, ours, pre: pre.to_string() }),
            Route::Skip => dropped.push(path),
            Route::Refuse(why) => refused.push(format!("{path}: {why}")),
        }
    }
    // A hand port of paths the map cannot place is recorded with the files the caller names.
    let named = mode == PortMode::Record && !options.files.is_empty();
    if !named {
        follow_renames(root, &clone, &sha, map, &moved_since, &mut changes, &mut refused)?;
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
    for path in &dropped {
        println!("dropped: {path}");
    }
    let subject = git_out(&clone, &["show", "-s", "--no-show-signature", "--format=%s", &sha])?;
    let ours: Vec<&str> = if named { options.files.iter().map(String::as_str).collect() } else { changes.iter().map(|c| c.ours.as_str()).collect() };
    let row = commit_row(upstream, &sha, &subject, &ours);
    let recorded = with_commit_row(&md, &row, &sha)?;

    if mode == PortMode::Record {
        for c in changes.iter().filter(|_| !named) {
            println!("{} {} -> {}", c.status, c.from, c.ours);
        }
        std::fs::write(&ports_path, recorded).context("docs/PORTS.md")?;
        println!("recorded in docs/PORTS.md:\n{row}");
        return Ok(PortStatus::Applied);
    }
    let (mut by_hand, mut deletes) = (Vec::new(), Vec::new());
    for c in &changes {
        let note = match (c.status, local_state(root, &c.ours, &c.pre)?) {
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
        println!("{} {} -> {} ({note})", c.status, c.from, c.ours);
    }
    if !by_hand.is_empty() {
        return refuse(format!("{sha} cannot be applied without losing or guessing at our side; port by hand:\n  {}", by_hand.join("\n  ")));
    }
    if !deletes.is_empty() && !options.allow_delete {
        return refuse(format!(
            "{sha} deletes files of ours (an upstream rename is a deletion and an addition):\n  {}\ncheck that nothing of ours still needs them, then rerun with --allow-delete",
            deletes.join("\n  ")
        ));
    }
    let patch = mapped_patch(&clone, &sha, &changes, &dropped)?;
    if mode == PortMode::DryRun {
        println!("{row}");
        let check = output_with_stdin(git(root).args(["apply", "--check", "--whitespace=nowarn"]), patch)?;
        if check.status.success() {
            println!("git apply --check: applies cleanly");
        } else {
            println!("git apply --check: does not apply cleanly (a real run merges three-way):\n{}", String::from_utf8_lossy(&check.stderr).trim());
        }
        return Ok(PortStatus::Applied);
    }
    // Without the upstream preimage blobs, `apply --3way` cannot merge and rejects whole files.
    for pre in changes.iter().map(|c| &c.pre).filter(|pre| !pre.bytes().all(|b| b == b'0')) {
        let blob = git(&clone).args(["cat-file", "blob", pre]).output()?;
        if !blob.status.success() {
            bail!("git cat-file blob {pre}: {}", String::from_utf8_lossy(&blob.stderr).trim());
        }
        let id = output_with_stdin(git(root).args(["hash-object", "-w", "--stdin"]), blob.stdout)?;
        if !id.status.success() || String::from_utf8_lossy(&id.stdout).trim() != pre {
            bail!("could not import upstream blob {pre}: {}", String::from_utf8_lossy(&id.stderr).trim());
        }
    }
    let applied = output_with_stdin(git(root).args(["apply", "--3way", "--whitespace=nowarn"]), patch)?;
    let said = String::from_utf8_lossy(&applied.stderr);
    let unmerged = git_out(root, &["diff", "--name-only", "--diff-filter=U"])?;
    if !unmerged.is_empty() {
        eprintln!("{}", said.trim());
        println!("conflicts left in the tree:\n{unmerged}\nresolve them, add the regression test, commit, then run `cargo xtask port {key} {sha} --record`");
        return Ok(PortStatus::Conflicts);
    }
    if !applied.status.success() {
        bail!("git apply --3way: {}", said.trim());
    }
    // git names here the files it had to merge three-way.
    if !said.trim().is_empty() {
        eprintln!("{}", said.trim());
    }
    std::fs::write(&ports_path, recorded).context("docs/PORTS.md")?;
    println!("{row}\nthe change is staged and the docs/PORTS.md row is not; add the regression test, then `cargo xtask attributions`");
    Ok(PortStatus::Applied)
}

/// The commit's diff with `dropped` paths' file blocks removed and the headers of the others
/// rewritten to our paths. The commit message is left out: an unindented diff in it would otherwise
/// be applied as part of the patch.
fn mapped_patch(clone: &Path, sha: &str, changes: &[Change], dropped: &[String]) -> Result<Vec<u8>> {
    let out = git(clone)
        .args(["diff-tree", "-p", "--root", "--no-commit-id", "--full-index", "--binary", "--no-renames", "--src-prefix=a/", "--dst-prefix=b/", sha])
        .output()?;
    if !out.status.success() {
        bail!("git diff-tree {sha}: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    let mut patch = Vec::new();
    // (upstream path, our path) of the current file block; None while skipping a dropped one.
    let mut block: Option<(&str, &str)> = None;
    let mut in_header = false;
    for line in out.stdout.split_inclusive(|&b| b == b'\n') {
        if line.starts_with(b"diff --git ") {
            let is = |p: &str| line == format!("diff --git a/{p} b/{p}\n").as_bytes();
            in_header = true;
            if dropped.iter().any(|p| is(p)) {
                block = None;
                continue;
            }
            let change = changes.iter().find(|c| is(&c.from)).with_context(|| format!("unexpected patch header {}", String::from_utf8_lossy(line).trim()))?;
            let to = &change.ours;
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
fn commit_row(upstream: &Upstream, sha: &str, subject: &str, ours: &[&str]) -> String {
    let files: Vec<String> = ours.iter().map(|p| format!("`{p}`")).collect();
    format!("| [`{}`]({}/commit/{sha}) | {} | {} | {} |", &sha[..12], upstream.url, subject.replace('|', "\\|"), files.join("<br>"), upstream.licence)
}

/// `md` with `row` (the port of `sha`) appended to the table under PORTS.md's first
/// `## Upstream commit ports` heading; the section is created at the end if it is missing.
fn with_commit_row(md: &str, row: &str, sha: &str) -> Result<String> {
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

// upstream-drift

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

/// Path under `prefix` → blob id, for the committed tree `rev` of `repo`.
fn tree_blobs(repo: &Path, rev: &str, prefix: &str) -> Result<BTreeMap<String, String>> {
    let out = git(repo).args(["ls-tree", "-r", "-z", rev, "--", prefix]).output()?;
    if !out.status.success() {
        bail!("git ls-tree {rev} {prefix} in {}: {}", repo.display(), String::from_utf8_lossy(&out.stderr).trim());
    }
    let mut blobs = BTreeMap::new();
    for entry in out.stdout.split(|&b| b == 0).filter(|e| !e.is_empty()) {
        let entry = String::from_utf8_lossy(entry);
        let Some((meta, path)) = entry.split_once('\t') else { bail!("unexpected ls-tree entry {entry}") };
        if let [_, "blob", id] = meta.split(' ').collect::<Vec<_>>().as_slice()
            && let Some(rel) = path.strip_prefix(prefix)
        {
            blobs.insert(rel.to_string(), id.to_string());
        }
    }
    Ok(blobs)
}

/// The contents of blobs `ids` of `repo`, read through one `git cat-file --batch`.
fn cat_blobs<'a>(repo: &Path, ids: impl Iterator<Item = &'a str>) -> Result<HashMap<String, Vec<u8>>> {
    let input: String = ids.map(|id| format!("{id}\n")).collect();
    if input.is_empty() {
        return Ok(HashMap::new());
    }
    let out = output_with_stdin(git(repo).args(["cat-file", "--batch"]), input.into_bytes())?;
    if !out.status.success() {
        bail!("git cat-file --batch in {}: {}", repo.display(), String::from_utf8_lossy(&out.stderr).trim());
    }
    let mut blobs = HashMap::new();
    let mut rest = out.stdout.as_slice();
    while !rest.is_empty() {
        let end = rest.iter().position(|&b| b == b'\n').context("truncated cat-file header")?;
        let header = String::from_utf8_lossy(&rest[..end]).into_owned();
        let [id, _, size] = header.split(' ').collect::<Vec<_>>()[..] else { bail!("git cat-file in {}: {header}", repo.display()) };
        let size: usize = size.parse().with_context(|| format!("git cat-file header {header}"))?;
        let body = rest.get(end + 1..end + 1 + size).context("truncated cat-file body")?;
        blobs.insert(id.to_string(), body.to_vec());
        rest = rest.get(end + 2 + size..).unwrap_or_default();
    }
    Ok(blobs)
}

/// (lines of `ours` missing from `theirs`, lines of `theirs` missing from `ours`), each side
/// counted as a multiset of lines.
fn line_drift(ours: &[u8], theirs: &[u8]) -> (usize, usize) {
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
pub(crate) mod test_support {
    use std::path::{Path, PathBuf};
    use std::process::Command;

    /// A fresh directory under the system temp dir.
    pub fn temp_dir(name: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("li-{name}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Runs git in `dir` as a fixed fixture identity and returns its trimmed stdout.
    pub fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "-c", "commit.gpgsign=false", "-c", "init.defaultBranch=main"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::test_support::{git, temp_dir};
    use super::*;

    #[test]
    fn path_map_resolves_longest_prefix() -> Result<()> {
        let map: PathMap = toml::from_str(
            r#"
skip = ["docs/"]
[map]
"crates/" = "ours/"
"crates/algo/" = "crates/pc-algo/"
[moved]
"crates/cms/" = { ours = "crates/pc-cms/", to = "craft-libs craft-cms", at = "abc1234" }
[unmapped]
"crates/algo/vendor/" = "vendored"
"Cargo.toml" = "workspace dependencies"
"#,
        )?;
        let before = |at: &str| -> Result<bool> {
            assert_eq!(at, "abc1234");
            Ok(false)
        };
        let after = |_: &str| -> Result<bool> { Ok(true) };
        let route = |path: &str| map.route(path, &before).unwrap();
        assert_eq!(route("crates/algo/src/blur.rs"), Route::To("crates/pc-algo/src/blur.rs".into()));
        assert_eq!(route("crates/other/a.rs"), Route::To("ours/other/a.rs".into()));
        assert_eq!(route("crates/algo/vendor/x.c"), Route::Refuse("vendored".into()));
        assert_eq!(route("Cargo.toml"), Route::Refuse("workspace dependencies".into()));
        assert_eq!(route("docs/a.md"), Route::Skip);
        assert_eq!(route("Cargo.toml.orig"), Route::Refuse(format!("not in {PATH_MAP}; add it there")));
        assert_eq!(route("crates/cms/src/a.rs"), Route::To("crates/pc-cms/src/a.rs".into()));
        assert_eq!(
            map.route("crates/cms/src/a.rs", &after)?,
            Route::Refuse("moved to craft-libs craft-cms in abc1234; port by hand into crates/pc-cms/".into())
        );
        Ok(())
    }

    #[test]
    fn committed_path_map_targets_exist() -> Result<()> {
        let root = crate::root();
        let maps = load_path_maps(&root)?;
        assert_eq!(maps.keys().map(String::as_str).collect::<Vec<_>>(), ["lightcraft", "photocraft", "vectorcraft"]);
        for (key, map) in &maps {
            for ours in map.map.values().chain(map.moved.values().map(|m| &m.ours)) {
                assert!(root.join(ours).is_dir(), "{PATH_MAP} [{key}]: {ours} does not exist");
            }
        }
        Ok(())
    }

    #[test]
    fn path_maps_reject_targets_that_collide_or_drop_the_slash() {
        let err = |toml: &str| format!("{:#}", parse_path_maps(toml).unwrap_err());
        assert!(err("[photocraft.map]\n\"crates/raster/\" = \"crates/pc-raster\"\n").contains("must both end with `/` or neither"));
        let across = "[photocraft.map]\n\"crates/a/\" = \"crates/pc-a/\"\n[lightcraft.map]\n\"crates/b/\" = \"crates/pc-a/\"\n";
        assert!(err(across).contains("`crates/pc-a/` and `crates/pc-a/` overlap"));
        let nested = "[photocraft.map]\n\"crates/a/\" = \"crates/pc-a/\"\n\
                      [photocraft.moved]\n\"crates/b/\" = { ours = \"crates/pc-a/src/\", to = \"craft-libs\", at = \"abc1234\" }\n";
        assert!(err(nested).contains("`crates/pc-a/` and `crates/pc-a/src/` overlap"));
        assert!(parse_path_maps("[photocraft.map]\n\"crates/a/\" = \"crates/pc-a/\"\n\"crates/ab/\" = \"crates/pc-ab/\"\n").is_ok());
    }

    /// An upstream clone (`upstream/photocraft`: a base commit, then `moved`, the commit that moved
    /// crates/cms away) and our repository (`ours`) holding the base's blur.rs at its mapped path.
    struct PortFixture {
        dir: PathBuf,
        clone: PathBuf,
        ours: PathBuf,
        moved: String,
    }

    const PORTS_INTRO: &str = "# Ports\n\nIntro.\n";

    fn blur(changes: &[(usize, &str)]) -> String {
        (1..=20).map(|i| changes.iter().find(|(n, _)| *n == i).map_or(format!("line {i}\n"), |(_, l)| format!("{l}\n"))).collect()
    }

    impl PortFixture {
        fn new(name: &str) -> Self {
            let dir = temp_dir(name);
            let (clone, ours) = (dir.join("upstream/photocraft"), dir.join("ours"));
            let mut fixture = PortFixture { dir, clone, ours, moved: String::new() };
            for repo in [&fixture.clone, &fixture.ours] {
                std::fs::create_dir_all(repo).unwrap();
                git(repo, &["init", "--quiet"]);
            }
            git(&fixture.clone, &["symbolic-ref", "refs/remotes/origin/HEAD", "refs/heads/main"]);
            fixture.write(&fixture.clone, "crates/algo/src/blur.rs", &blur(&[]));
            fixture.write(&fixture.clone, "crates/cms/src/lib.rs", "cms\n");
            fixture.write(&fixture.clone, "crates/raw/src/lib.rs", "raw\n");
            fixture.write(&fixture.clone, "docs/notes.md", "notes\n");
            fixture.commit_upstream("base");
            fixture.write(&fixture.clone, "crates/cms/src/lib.rs", "moved\n");
            fixture.moved = fixture.commit_upstream("Use craft-cms from craft-libs");
            fixture.write(&fixture.ours, "crates/pc-algo/src/blur.rs", &blur(&[]));
            fixture.write(&fixture.ours, "docs/PORTS.md", PORTS_INTRO);
            let map = format!(
                "[photocraft]\nskip = [\"docs/\"]\n[photocraft.map]\n\"crates/algo/\" = \"crates/pc-algo/\"\n\
                 [photocraft.moved]\n\"crates/cms/\" = {{ ours = \"crates/pc-cms/\", to = \"craft-libs craft-cms\", at = \"{}\" }}\n\
                 [photocraft.unmapped]\n\"crates/raw/\" = \"reads RAW elsewhere\"\n",
                fixture.moved
            );
            fixture.write(&fixture.ours, "docs/upstream-paths.toml", &map);
            fixture.commit_ours("base");
            fixture
        }

        fn write(&self, repo: &Path, path: &str, text: &str) {
            let path = repo.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }

        fn rename_upstream(&self, from: &str, to: &str) {
            let to = self.clone.join(to);
            std::fs::create_dir_all(to.parent().unwrap()).unwrap();
            std::fs::rename(self.clone.join(from), to).unwrap();
        }

        fn commit_upstream(&self, message: &str) -> String {
            git(&self.clone, &["add", "-A"]);
            git(&self.clone, &["commit", "--quiet", "-m", message]);
            git(&self.clone, &["rev-parse", "HEAD"])
        }

        fn commit_ours(&self, message: &str) {
            git(&self.ours, &["add", "-A"]);
            git(&self.ours, &["commit", "--quiet", "-m", message]);
        }

        fn port(&self, sha: &str, mode: PortMode) -> PortStatus {
            self.port_with(sha, mode, &PortOptions::default())
        }

        fn port_with(&self, sha: &str, mode: PortMode, options: &PortOptions) -> PortStatus {
            port(&self.ours, "photocraft", sha, &self.dir.join("upstream"), mode, options).unwrap()
        }

        fn refused(&self, sha: &str, mode: PortMode) -> String {
            match self.port(sha, mode) {
                PortStatus::Refused(why) => why,
                other => panic!("expected a refusal, got {other:?}"),
            }
        }

        fn read(&self, path: &str) -> String {
            std::fs::read_to_string(self.ours.join(path)).unwrap()
        }

        /// Replaces the upstream clone with a blob-less clone of it, as `li-upstream` holds.
        fn blob_less(&self) {
            let full = self.dir.join("full");
            std::fs::rename(&self.clone, &full).unwrap();
            git(&full, &["config", "uploadpack.allowFilter", "true"]);
            let (url, clone) = (format!("file://{}", full.display()), self.clone.display().to_string());
            git(&self.dir, &["clone", "--quiet", "--no-checkout", "--filter=blob:none", &url, &clone]);
        }

        /// Whether the upstream clone holds `blob`, without fetching it.
        fn has_blob(&self, blob: &str) -> bool {
            Command::new("git").env("GIT_NO_LAZY_FETCH", "1").arg("-C").arg(&self.clone).args(["cat-file", "-e", blob]).status().unwrap().success()
        }

        /// Commits all of the upstream's tree with author and committer date `ts` (unix seconds),
        /// which sets the order `git log` walks commits on different lines.
        fn commit_upstream_at(&self, message: &str, ts: u64) -> String {
            git(&self.clone, &["add", "-A"]);
            let date = format!("@{ts} +0000");
            let out = Command::new("git")
                .arg("-C")
                .arg(&self.clone)
                .env("GIT_AUTHOR_DATE", &date)
                .env("GIT_COMMITTER_DATE", &date)
                .args(["-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "-c", "commit.gpgsign=false"])
                .args(["commit", "--quiet", "-m", message])
                .output()
                .unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            git(&self.clone, &["rev-parse", "HEAD"])
        }

        /// Merges `branch` into the upstream's main branch, main being the merge's first parent.
        fn merge_upstream(&self, branch: &str) {
            git(&self.clone, &["checkout", "--quiet", "main"]);
            git(&self.clone, &["merge", "--quiet", "--no-ff", "-m", &format!("Merge {branch}"), branch]);
        }

        fn row(sha: &str, subject: &str) -> String {
            format!(
                "| [`{}`](https://github.com/storytold/photocraft/commit/{sha}) | {subject} | `crates/pc-algo/src/blur.rs` | MIT OR Apache-2.0 |\n",
                &sha[..12]
            )
        }
    }

    impl Drop for PortFixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn port_applies_and_records_a_clean_commit() {
        let f = PortFixture::new("port-clean");
        f.write(&f.clone, "crates/algo/src/blur.rs", &blur(&[(2, "upstream 2")]));
        f.write(&f.clone, "docs/notes.md", "more notes\n");
        let sha = f.commit_upstream("fix(blur): exact | variance");

        assert_eq!(f.port(&sha[..9], PortMode::DryRun), PortStatus::Applied);
        assert_eq!(git(&f.ours, &["status", "--porcelain", "--untracked-files=all"]), "");
        assert_eq!(f.read("docs/PORTS.md"), PORTS_INTRO);

        assert_eq!(f.port(&sha[..9], PortMode::Apply), PortStatus::Applied);
        assert_eq!(git(&f.ours, &["diff", "--cached", "--name-only"]), "crates/pc-algo/src/blur.rs");
        assert_eq!(git(&f.ours, &["show", ":crates/pc-algo/src/blur.rs"]), blur(&[(2, "upstream 2")]).trim_end());
        assert!(!f.ours.join("docs/notes.md").exists());
        assert_eq!(
            f.read("docs/PORTS.md"),
            format!(
                "{PORTS_INTRO}\n## Upstream commit ports\n\n| Upstream commit | Subject | Our files | Licence |\n|---|---|---|---|\n{}",
                PortFixture::row(&sha, "fix(blur): exact \\| variance")
            )
        );
    }

    #[test]
    fn port_ignores_diffs_quoted_in_the_commit_message() {
        let f = PortFixture::new("port-message-diff");
        f.write(&f.clone, "crates/algo/src/blur.rs", &blur(&[(2, "upstream 2")]));
        let quoted = "diff --git a/crates/algo/src/blur.rs b/crates/algo/src/blur.rs\n--- a/crates/algo/src/blur.rs\n\
                      +++ b/crates/algo/src/blur.rs\n@@ -10 +10 @@\n-line 10\n+not in the diff\n";
        let sha = f.commit_upstream(&format!("fix(blur): quote a diff\n\n{quoted}"));

        assert_eq!(f.port(&sha, PortMode::Apply), PortStatus::Applied);
        assert_eq!(git(&f.ours, &["show", ":crates/pc-algo/src/blur.rs"]), blur(&[(2, "upstream 2")]).trim_end());
    }

    #[test]
    fn port_leaves_three_way_conflicts_unrecorded() {
        let f = PortFixture::new("port-conflict");
        let existing = format!(
            "{PORTS_INTRO}\n## Upstream commit ports\n\n| Upstream commit | Subject | Our files | Licence |\n|---|---|---|---|\n{}",
            PortFixture::row(&f.moved, "earlier")
        );
        f.write(&f.ours, "docs/PORTS.md", &existing);
        f.write(&f.ours, "crates/pc-algo/src/blur.rs", &blur(&[(15, "ours 15")]));
        f.commit_ours("diverge");
        f.write(&f.clone, "crates/algo/src/blur.rs", &blur(&[(2, "upstream 2"), (15, "upstream 15")]));
        let sha = f.commit_upstream("fix(blur): two hunks");

        assert_eq!(f.port(&sha, PortMode::Apply), PortStatus::Conflicts);
        let merged = f.read("crates/pc-algo/src/blur.rs");
        assert!(merged.starts_with("line 1\nupstream 2\nline 3\n"), "{merged}");
        assert_eq!(merged.matches("<<<<<<< ").count(), 1, "{merged}");
        let conflict = &merged[merged.find("<<<<<<< ").unwrap()..merged.find(">>>>>>> ").unwrap()];
        assert!(conflict.contains("ours 15") && conflict.contains("upstream 15") && !conflict.contains("line 14"), "{merged}");
        assert_eq!(f.read("docs/PORTS.md"), existing);

        f.write(&f.ours, "crates/pc-algo/src/blur.rs", &blur(&[(2, "upstream 2"), (15, "upstream 15")]));
        f.commit_ours("port by hand");
        assert_eq!(f.port(&sha, PortMode::Record), PortStatus::Applied);
        assert_eq!(f.read("docs/PORTS.md"), format!("{existing}{}", PortFixture::row(&sha, "fix(blur): two hunks")));
    }

    #[test]
    fn port_merges_around_a_local_change_when_only_the_upstream_has_the_preimage() {
        let f = PortFixture::new("port-three-way");
        f.write(&f.ours, "crates/pc-algo/src/blur.rs", &blur(&[(5, "ours 5")]));
        f.commit_ours("local change");
        f.write(&f.clone, "crates/algo/src/blur.rs", &blur(&[(18, "upstream 18")]));
        f.commit_upstream("not ported");
        f.write(&f.clone, "crates/algo/src/blur.rs", &blur(&[(2, "upstream 2"), (18, "upstream 18")]));
        let sha = f.commit_upstream("fix(blur): line 2");

        assert_eq!(f.port(&sha, PortMode::Apply), PortStatus::Applied);
        assert_eq!(git(&f.ours, &["show", ":crates/pc-algo/src/blur.rs"]), blur(&[(2, "upstream 2"), (5, "ours 5")]).trim_end());
    }

    #[test]
    fn port_keeps_our_file_when_the_upstream_adds_one_at_its_path() {
        let f = PortFixture::new("port-add-add");
        f.write(&f.ours, "crates/pc-algo/src/new.rs", "ours\n");
        f.commit_ours("our own file");
        f.write(&f.clone, "crates/algo/src/new.rs", "upstream\n");
        let sha = f.commit_upstream("feat: new file");

        assert_eq!(f.port(&sha, PortMode::Apply), PortStatus::Conflicts);
        let merged = f.read("crates/pc-algo/src/new.rs");
        assert!(merged.contains("<<<<<<< ") && merged.contains("ours\n") && merged.contains("upstream\n"), "{merged}");
        assert_eq!(f.read("docs/PORTS.md"), PORTS_INTRO);
    }

    #[test]
    fn port_deletes_our_file_only_when_allowed_and_unchanged() {
        let f = PortFixture::new("port-delete");
        let ours = "crates/pc-algo/src/old.rs";
        f.write(&f.clone, "crates/algo/src/old.rs", "old\n");
        f.commit_upstream("add old");
        f.write(&f.ours, ours, "old\n");
        f.commit_ours("take old");
        let pre = git(&f.ours, &["rev-parse", &format!("HEAD:{ours}")]);
        std::fs::remove_file(f.clone.join("crates/algo/src/old.rs")).unwrap();
        f.write(&f.clone, "crates/algo/src/blur.rs", &blur(&[(2, "upstream 2")]));
        let sha = f.commit_upstream("refactor: drop old");
        let allow = PortOptions { allow_delete: true, ..Default::default() };
        let untouched = |f: &PortFixture| {
            assert_eq!(git(&f.ours, &["status", "--porcelain", "--untracked-files=all"]), "");
            assert_eq!(f.read("docs/PORTS.md"), PORTS_INTRO);
        };

        assert_eq!(local_state(&f.ours, ours, &pre).unwrap(), Local::Pristine);
        assert_eq!(local_state(&f.ours, "crates/pc-algo/src/none.rs", &pre).unwrap(), Local::Missing);
        for mode in [PortMode::DryRun, PortMode::Apply] {
            let why = f.refused(&sha, mode);
            assert!(why.contains(ours) && why.contains("--allow-delete"), "{why}");
            untouched(&f);
        }

        f.write(&f.ours, ours, "old\nours\n");
        f.commit_ours("adapt old");
        assert_eq!(local_state(&f.ours, ours, &pre).unwrap(), Local::Changed);
        match f.port_with(&sha, PortMode::Apply, &allow) {
            PortStatus::Refused(why) => assert!(why.contains("our crates/pc-algo/src/old.rs has local changes"), "{why}"),
            other => panic!("expected a refusal, got {other:?}"),
        }
        untouched(&f);
        assert_eq!(f.read(ours), "old\nours\n");

        f.write(&f.ours, ours, "old\n");
        f.commit_ours("back to the upstream's old");
        assert_eq!(f.port_with(&sha, PortMode::Apply, &allow), PortStatus::Applied);
        assert_eq!(git(&f.ours, &["diff", "--cached", "--name-status"]), format!("M\tcrates/pc-algo/src/blur.rs\nD\t{ours}"));
    }

    #[test]
    fn port_follows_an_upstream_rename_to_our_file() {
        let f = PortFixture::new("port-rename");
        f.write(&f.ours, "crates/pc-algo/src/blur.rs", &blur(&[(15, "ours 15")]));
        f.commit_ours("local change");
        f.rename_upstream("crates/algo/src/blur.rs", "crates/algo/src/filters/blur.rs");
        f.commit_upstream("refactor: move blur under filters");
        f.write(&f.clone, "crates/algo/src/filters/blur.rs", &blur(&[(2, "upstream 2")]));
        // Deleting another file in the same commit is no overwrite.
        std::fs::remove_file(f.clone.join("docs/notes.md")).unwrap();
        let sha = f.commit_upstream("fix(blur): line 2");

        assert_eq!(f.port(&sha, PortMode::Apply), PortStatus::Applied);
        assert_eq!(git(&f.ours, &["diff", "--cached", "--name-only"]), "crates/pc-algo/src/blur.rs");
        assert_eq!(git(&f.ours, &["show", ":crates/pc-algo/src/blur.rs"]), blur(&[(2, "upstream 2"), (15, "ours 15")]).trim_end());
        assert!(f.read("docs/PORTS.md").ends_with(&PortFixture::row(&sha, "fix(blur): line 2")));
    }

    #[test]
    fn port_follows_a_rename_in_a_blob_less_clone_reading_only_the_blobs_it_needs() {
        let f = PortFixture::new("port-rename-blob-less");
        f.write(&f.clone, "crates/algo/src/blur.rs", &blur(&[(18, "old 18")]));
        f.commit_upstream("blur: a change undone later");
        let old = git(&f.clone, &["rev-parse", "HEAD:crates/algo/src/blur.rs"]);
        f.write(&f.clone, "crates/algo/src/blur.rs", &blur(&[]));
        f.commit_upstream("blur: undo it");
        f.rename_upstream("crates/algo/src/blur.rs", "crates/algo/src/filters/blur.rs");
        f.commit_upstream("refactor: move blur under filters");
        f.write(&f.clone, "crates/algo/src/filters/blur.rs", &blur(&[(2, "upstream 2")]));
        let sha = f.commit_upstream("fix(blur): line 2");
        f.blob_less();

        assert_eq!(f.port(&sha, PortMode::Apply), PortStatus::Applied);
        assert_eq!(git(&f.ours, &["show", ":crates/pc-algo/src/blur.rs"]), blur(&[(2, "upstream 2")]).trim_end());
        // The history before the rename says nothing about it, so its blobs stay on the remote.
        assert!(!f.has_blob(&old));
    }

    #[test]
    fn port_places_a_new_file_in_a_renamed_directory_beside_ours() {
        let f = PortFixture::new("port-rename-dir");
        f.rename_upstream("crates/algo/src/blur.rs", "crates/algo/src/filters/blur.rs");
        f.commit_upstream("refactor: move blur under filters");
        f.write(&f.clone, "crates/algo/src/filters/blur.rs", &blur(&[(2, "upstream 2")]));
        f.write(&f.clone, "crates/algo/src/filters/blur/edge_tests.rs", "edges\n");
        let sha = f.commit_upstream("fix(blur): edges");

        assert_eq!(f.port(&sha, PortMode::Apply), PortStatus::Applied);
        assert_eq!(git(&f.ours, &["diff", "--cached", "--name-only"]), "crates/pc-algo/src/blur.rs\ncrates/pc-algo/src/blur/edge_tests.rs");
        assert_eq!(f.read("crates/pc-algo/src/blur/edge_tests.rs"), "edges\n");
    }

    #[test]
    fn port_refuses_a_rename_history_that_matches_two_files_of_ours() {
        let f = PortFixture::new("port-rename-ambiguous");
        f.write(&f.ours, "crates/pc-algo/src/smooth.rs", &blur(&[]));
        f.commit_ours("a second copy");
        f.rename_upstream("crates/algo/src/blur.rs", "crates/algo/src/smooth.rs");
        f.commit_upstream("rename blur to smooth");
        f.rename_upstream("crates/algo/src/smooth.rs", "crates/algo/src/filters/smooth.rs");
        f.commit_upstream("move smooth under filters");
        f.write(&f.clone, "crates/algo/src/filters/smooth.rs", &blur(&[(2, "upstream 2")]));
        let sha = f.commit_upstream("fix(smooth): line 2");

        let why = f.refused(&sha, PortMode::Apply);
        assert!(why.contains("crates/algo/src/smooth.rs (our crates/pc-algo/src/smooth.rs)"), "{why}");
        assert!(why.contains("crates/algo/src/blur.rs (our crates/pc-algo/src/blur.rs)"), "{why}");
        assert_eq!(git(&f.ours, &["status", "--porcelain", "--untracked-files=all"]), "");
        assert_eq!(f.read("docs/PORTS.md"), PORTS_INTRO);
    }

    /// Refuses `sha` with a reason holding `want`, writing nothing.
    fn assert_refused_clean(f: &PortFixture, sha: &str, want: &str) {
        let why = f.refused(sha, PortMode::Apply);
        assert!(why.contains(want), "{why}");
        assert_eq!(git(&f.ours, &["status", "--porcelain", "--untracked-files=all"]), "");
        assert_eq!(f.read("docs/PORTS.md"), PORTS_INTRO);
    }

    #[test]
    fn port_does_not_follow_an_upstream_copy_to_its_source() {
        let f = PortFixture::new("port-copy");
        f.write(&f.clone, "crates/algo/src/sharpen.rs", &blur(&[]));
        f.commit_upstream("sharpen starts as a copy of blur");
        f.write(&f.clone, "crates/algo/src/sharpen.rs", &blur(&[(2, "sharpen 2")]));
        let sha = f.commit_upstream("fix(sharpen): line 2");
        assert_refused_clean(&f, &sha, "we have no crates/pc-algo/src/sharpen.rs");

        // Still a copy, not a rename, once its source is gone.
        std::fs::remove_file(f.clone.join("crates/algo/src/blur.rs")).unwrap();
        f.commit_upstream("drop blur");
        f.write(&f.clone, "crates/algo/src/sharpen.rs", &blur(&[(2, "sharpen 2"), (3, "sharpen 3")]));
        let sha = f.commit_upstream("fix(sharpen): line 3");
        assert_refused_clean(&f, &sha, "we have no crates/pc-algo/src/sharpen.rs");
    }

    #[test]
    fn port_does_not_follow_to_a_name_the_upstream_still_uses() {
        let f = PortFixture::new("port-rename-reused");
        f.rename_upstream("crates/algo/src/blur.rs", "crates/algo/src/filters/blur.rs");
        f.write(&f.clone, "crates/algo/src/blur.rs", "pub use crate::filters::blur::*;\n");
        f.commit_upstream("refactor: move blur under filters, keep a shim");
        f.write(&f.clone, "crates/algo/src/blur.rs", "pub use crate::filters::blur::blur;\n");
        f.write(&f.clone, "crates/algo/src/filters/blur.rs", &blur(&[(2, "upstream 2")]));
        let sha = f.commit_upstream("fix(blur): line 2");

        assert_refused_clean(&f, &sha, "we have no crates/pc-algo/src/filters/blur.rs");
    }

    #[test]
    fn port_refuses_two_changes_that_land_on_one_file_of_ours() {
        let f = PortFixture::new("port-rename-collide");
        f.rename_upstream("crates/algo/src/blur.rs", "crates/algo/src/filters/blur.rs");
        f.commit_upstream("refactor: move blur under filters");
        f.write(&f.clone, "crates/algo/src/blur.rs", "pub use crate::filters::blur::*;\n");
        f.write(&f.clone, "crates/algo/src/filters/blur.rs", &blur(&[(2, "upstream 2")]));
        let sha = f.commit_upstream("fix(blur): line 2, add a shim");

        assert_refused_clean(&f, &sha, "crates/algo/src/blur.rs and crates/algo/src/filters/blur.rs both land on our crates/pc-algo/src/blur.rs");
    }

    /// `blur` with lines 7 and on replaced by `word`: a different file that starts the same way.
    fn lookalike(word: &str) -> String {
        (1..=20).map(|i| if i <= 6 { format!("line {i}\n") } else { format!("{word} {i}\n") }).collect()
    }

    #[test]
    fn port_stops_following_at_the_creation_of_the_file() {
        let f = PortFixture::new("port-rename-recreated");
        f.rename_upstream("crates/algo/src/blur.rs", "crates/algo/src/filters/blur.rs");
        f.commit_upstream("refactor: move blur under filters");
        std::fs::remove_file(f.clone.join("crates/algo/src/filters/blur.rs")).unwrap();
        f.commit_upstream("drop blur");
        f.write(&f.clone, "crates/algo/src/filters/blur.rs", &lookalike("unrelated"));
        f.commit_upstream("a new, unrelated filters/blur.rs");
        f.write(&f.clone, "crates/algo/src/filters/blur.rs", &lookalike("unrelated").replace("line 2\n", "upstream 2\n"));
        let sha = f.commit_upstream("fix(filters/blur): line 2");

        assert_refused_clean(&f, &sha, "we have no crates/pc-algo/src/filters/blur.rs");
    }

    #[test]
    fn port_refuses_a_name_the_upstream_used_again_after_renaming_it_away() {
        let f = PortFixture::new("port-rename-reused-gone");
        f.rename_upstream("crates/algo/src/blur.rs", "crates/algo/src/filters/blur.rs");
        f.commit_upstream("refactor: move blur under filters");
        f.write(&f.clone, "crates/algo/src/blur.rs", &lookalike("shim"));
        f.commit_upstream("a new, different blur.rs");
        f.write(&f.ours, "crates/pc-algo/src/blur.rs", &lookalike("shim"));
        f.commit_ours("take the new blur.rs");
        std::fs::remove_file(f.clone.join("crates/algo/src/blur.rs")).unwrap();
        f.commit_upstream("drop the new blur.rs");
        f.write(&f.clone, "crates/algo/src/filters/blur.rs", &blur(&[(2, "upstream 2")]));
        let sha = f.commit_upstream("fix(filters/blur): line 2");

        assert_refused_clean(&f, &sha, "then used that name again");
        assert_eq!(f.read("crates/pc-algo/src/blur.rs"), lookalike("shim"));
    }

    /// Upstream changes blur on a branch cut before it moves blur under filters, then merges it.
    fn fixture_with_branch_merged_past_a_rename(name: &str) -> PortFixture {
        let f = PortFixture::new(name);
        git(&f.clone, &["checkout", "--quiet", "-b", "side"]);
        f.write(&f.clone, "crates/algo/src/blur.rs", &blur(&[(18, "side 18")]));
        f.commit_upstream("blur: line 18, on a branch");
        git(&f.clone, &["checkout", "--quiet", "main"]);
        f.rename_upstream("crates/algo/src/blur.rs", "crates/algo/src/filters/blur.rs");
        f.commit_upstream("refactor: move blur under filters");
        f.merge_upstream("side");
        f
    }

    #[test]
    fn port_follows_a_rename_past_a_merge_of_a_branch_cut_before_it() {
        let f = fixture_with_branch_merged_past_a_rename("port-rename-merged-branch");
        f.write(&f.clone, "crates/algo/src/filters/blur.rs", &blur(&[(2, "upstream 2"), (18, "side 18")]));
        let sha = f.commit_upstream("fix(blur): line 2");

        assert_eq!(f.port(&sha, PortMode::Apply), PortStatus::Applied);
        assert_eq!(git(&f.ours, &["show", ":crates/pc-algo/src/blur.rs"]), blur(&[(2, "upstream 2")]).trim_end());
    }

    #[test]
    fn port_refuses_a_name_used_again_on_the_main_line_after_a_merge_of_a_branch_cut_before_the_rename() {
        let f = fixture_with_branch_merged_past_a_rename("port-rename-merged-then-reused");
        f.write(&f.clone, "crates/algo/src/blur.rs", &lookalike("shim"));
        let reuse = f.commit_upstream("a new, different blur.rs");
        f.write(&f.ours, "crates/pc-algo/src/blur.rs", &lookalike("shim"));
        f.commit_ours("take the new blur.rs");
        std::fs::remove_file(f.clone.join("crates/algo/src/blur.rs")).unwrap();
        f.commit_upstream("drop the new blur.rs");
        f.write(&f.clone, "crates/algo/src/filters/blur.rs", &blur(&[(2, "upstream 2"), (18, "side 18")]));
        let sha = f.commit_upstream("fix(blur): line 2");

        assert_refused_clean(&f, &sha, &format!("then used that name again ({})", &reuse[..7]));
    }

    /// A branch renames blur.rs under filters/ at `rename_ts`, while main, from `main_ts`, drops
    /// blur.rs, adds a different file under that name (which we take) and drops it again; after
    /// the merge, a fix to filters/blur.rs. Returns the fix and the commit that reused the name.
    fn fixture_with_name_reused_on_main_beside_a_branch_rename(name: &str, rename_ts: u64, main_ts: u64) -> (PortFixture, String, String) {
        let f = PortFixture::new(name);
        git(&f.clone, &["checkout", "--quiet", "-b", "side"]);
        f.rename_upstream("crates/algo/src/blur.rs", "crates/algo/src/filters/blur.rs");
        f.commit_upstream_at("refactor: move blur under filters, on a branch", rename_ts);
        git(&f.clone, &["checkout", "--quiet", "main"]);
        std::fs::remove_file(f.clone.join("crates/algo/src/blur.rs")).unwrap();
        f.commit_upstream_at("drop blur", main_ts);
        f.write(&f.clone, "crates/algo/src/blur.rs", &lookalike("shim"));
        let reuse = f.commit_upstream_at("a new, different blur.rs", main_ts + 10);
        f.write(&f.ours, "crates/pc-algo/src/blur.rs", &lookalike("shim"));
        f.commit_ours("take the new blur.rs");
        std::fs::remove_file(f.clone.join("crates/algo/src/blur.rs")).unwrap();
        f.commit_upstream_at("drop the new blur.rs", main_ts + 20);
        // A hand resolution keeping the branch's tree.
        let tree = git(&f.clone, &["rev-parse", "side^{tree}"]);
        let merge = git(&f.clone, &["commit-tree", &tree, "-p", "main", "-p", "side", "-m", "Merge side"]);
        git(&f.clone, &["reset", "--quiet", "--hard", &merge]);
        f.write(&f.clone, "crates/algo/src/filters/blur.rs", &blur(&[(2, "upstream 2")]));
        let sha = f.commit_upstream_at("fix(filters/blur): line 2", main_ts.max(rename_ts) + 100);
        (f, sha, reuse)
    }

    #[test]
    fn port_refuses_a_name_reused_on_main_after_a_rename_on_a_branch() {
        let (f, sha, reuse) = fixture_with_name_reused_on_main_beside_a_branch_rename("port-reused-after-branch-rename", 1_800_000_000, 1_900_000_000);
        assert_refused_clean(&f, &sha, &format!("then used that name again ({})", &reuse[..7]));
    }

    #[test]
    fn port_refuses_a_name_reused_on_main_before_a_rename_on_a_branch() {
        // `git log --follow` meets the main line's blur.rs first here, so either check may catch it.
        let (f, sha, _) = fixture_with_name_reused_on_main_beside_a_branch_rename("port-reused-before-branch-rename", 1_950_000_000, 1_900_000_000);
        assert_refused_clean(&f, &sha, "our crates/pc-algo/src/blur.rs may be");
    }

    #[test]
    fn port_refuses_a_name_that_held_another_file_before_the_renamed_one() {
        let f = PortFixture::new("port-rename-reused-before");
        std::fs::remove_file(f.clone.join("crates/algo/src/blur.rs")).unwrap();
        f.commit_upstream("drop blur");
        f.write(&f.clone, "crates/algo/src/blur.rs", &lookalike("other"));
        f.commit_upstream("a new, different blur.rs");
        f.rename_upstream("crates/algo/src/blur.rs", "crates/algo/src/filters/blur.rs");
        f.commit_upstream("refactor: move the new blur under filters");
        f.write(&f.clone, "crates/algo/src/filters/blur.rs", &lookalike("other").replace("line 2\n", "upstream 2\n"));
        let sha = f.commit_upstream("fix(filters/blur): line 2");

        assert_refused_clean(&f, &sha, "crates/algo/src/blur.rs held another file before");
        assert!(f.refused(&sha, PortMode::Record).contains("held another file before"));
        assert_eq!(f.read("docs/PORTS.md"), PORTS_INTRO);
    }

    #[test]
    fn port_refuses_a_new_file_when_the_upstream_moved_one_into_a_directory_it_had() {
        let f = PortFixture::new("port-rename-into-sibling");
        f.write(&f.clone, "crates/algo/src/ops/gauss.rs", &lookalike("gauss"));
        f.write(&f.clone, "crates/algo/src/filters/sharpen.rs", "sharpen\n");
        f.commit_upstream("add gauss and sharpen");
        f.write(&f.ours, "crates/pc-algo/src/ops/gauss.rs", &lookalike("gauss"));
        f.commit_ours("take gauss only");
        f.rename_upstream("crates/algo/src/ops/gauss.rs", "crates/algo/src/filters/gauss.rs");
        f.commit_upstream("refactor: move gauss next to sharpen");
        f.write(&f.clone, "crates/algo/src/filters/gauss.rs", &lookalike("gauss").replace("line 2\n", "upstream 2\n"));
        f.write(&f.clone, "crates/algo/src/filters/common.rs", "common\n");
        let sha = f.commit_upstream("fix(filters): shared helper");

        assert_refused_clean(
            &f,
            &sha,
            "crates/algo/src/filters/common.rs: upstream moved files from crates/algo/src/ops/ into crates/algo/src/filters/, which it already had",
        );
    }

    #[test]
    fn port_refuses_a_new_file_when_the_upstream_moved_one_into_a_subdirectory_it_had() {
        let f = PortFixture::new("port-rename-into-nested");
        f.write(&f.clone, "crates/algo/src/filters/sharpen.rs", "sharpen\n");
        f.commit_upstream("add sharpen");
        f.rename_upstream("crates/algo/src/blur.rs", "crates/algo/src/filters/blur.rs");
        f.commit_upstream("refactor: move blur next to sharpen");
        f.write(&f.clone, "crates/algo/src/filters/blur.rs", &blur(&[(2, "upstream 2")]));
        f.write(&f.clone, "crates/algo/src/filters/common.rs", "common\n");
        let sha = f.commit_upstream("fix(filters): shared helper");

        assert_refused_clean(&f, &sha, "into crates/algo/src/filters/, which it already had");
    }

    #[test]
    fn port_places_a_new_file_by_the_map_in_a_directory_we_share() {
        let f = PortFixture::new("port-rename-shared-dir");
        f.write(&f.clone, "crates/algo/src/filters/sharpen.rs", "sharpen\n");
        f.commit_upstream("add sharpen");
        f.write(&f.ours, "crates/pc-algo/src/filters/sharpen.rs", "sharpen\n");
        f.commit_ours("take sharpen");
        f.rename_upstream("crates/algo/src/blur.rs", "crates/algo/src/filters/blur.rs");
        f.commit_upstream("refactor: move blur next to sharpen");
        f.write(&f.clone, "crates/algo/src/filters/blur.rs", &blur(&[(2, "upstream 2")]));
        f.write(&f.clone, "crates/algo/src/filters/common.rs", "common\n");
        let sha = f.commit_upstream("fix(filters): shared helper");

        assert_eq!(f.port(&sha, PortMode::Apply), PortStatus::Applied);
        assert_eq!(git(&f.ours, &["diff", "--cached", "--name-only"]), "crates/pc-algo/src/blur.rs\ncrates/pc-algo/src/filters/common.rs");
    }

    #[test]
    fn port_refuses_a_new_file_when_the_upstream_moved_only_part_of_a_directory() {
        let f = PortFixture::new("port-rename-part-dir");
        f.write(&f.clone, "crates/algo/src/common.rs", "src common\n");
        f.commit_upstream("add src/common");
        f.write(&f.ours, "crates/pc-algo/src/common.rs", "src common\n");
        f.commit_ours("take common");
        f.rename_upstream("crates/algo/src/blur.rs", "crates/algo/src/filters/blur.rs");
        f.commit_upstream("refactor: move blur under filters");
        f.write(&f.clone, "crates/algo/src/filters/blur.rs", &blur(&[(2, "upstream 2")]));
        f.write(&f.clone, "crates/algo/src/filters/common.rs", "filters common\n");
        let sha = f.commit_upstream("fix(filters): helper");

        assert_refused_clean(&f, &sha, "crates/algo/src/filters/common.rs: upstream moved files from crates/algo/src/ into crates/algo/src/filters/");
    }

    #[test]
    fn port_refuses_a_followed_new_file_that_lands_on_a_file_of_ours() {
        let f = PortFixture::new("port-rename-dir-collide");
        f.write(&f.ours, "crates/pc-algo/src/common.rs", "our own common\n");
        f.commit_ours("our own file");
        f.rename_upstream("crates/algo/src/blur.rs", "crates/algo/src/filters/blur.rs");
        f.commit_upstream("refactor: move blur under filters");
        f.write(&f.clone, "crates/algo/src/filters/blur.rs", &blur(&[(2, "upstream 2")]));
        f.write(&f.clone, "crates/algo/src/filters/common.rs", "filters common\n");
        let sha = f.commit_upstream("fix(filters): helper");

        assert_refused_clean(&f, &sha, "lands on our crates/pc-algo/src/common.rs, which we already have");
    }

    /// `blur` with lines 11 and on replaced by `word`: half of it shared with `blur`.
    fn half(word: &str) -> String {
        (1..=20).map(|i| if i <= 10 { format!("line {i}\n") } else { format!("{word} {i}\n") }).collect()
    }

    /// Upstream adds `s.rs` and `q.rs`, we take both, and upstream renames `s.rs` to `p.rs`.
    fn fixture_with_s_renamed_to_p(name: &str) -> PortFixture {
        let f = PortFixture::new(name);
        f.write(&f.clone, "crates/algo/src/s.rs", &half("s"));
        f.write(&f.clone, "crates/algo/src/q.rs", &half("q"));
        f.commit_upstream("add s and q");
        f.write(&f.ours, "crates/pc-algo/src/s.rs", &half("s"));
        f.write(&f.ours, "crates/pc-algo/src/q.rs", &half("q"));
        f.commit_ours("take s and q");
        f.rename_upstream("crates/algo/src/s.rs", "crates/algo/src/p.rs");
        f.commit_upstream("rename s to p");
        f
    }

    #[test]
    fn port_refuses_to_follow_past_a_file_moved_over_the_name() {
        let f = fixture_with_s_renamed_to_p("port-rename-overwritten");
        f.rename_upstream("crates/algo/src/q.rs", "crates/algo/src/p.rs");
        let over = f.commit_upstream("git mv -f q p: p is now q");
        f.write(&f.clone, "crates/algo/src/p.rs", &half("q").replace("line 2\n", "upstream 2\n"));
        let sha = f.commit_upstream("fix(p): line 2");

        assert_refused_clean(&f, &sha, &format!("upstream overwrote crates/algo/src/p.rs with crates/algo/src/q.rs in {over}"));
    }

    #[test]
    fn port_refuses_to_follow_a_file_the_commit_moves_over_the_name() {
        let f = fixture_with_s_renamed_to_p("port-rename-overwrites");
        f.rename_upstream("crates/algo/src/q.rs", "crates/algo/src/p.rs");
        f.write(&f.clone, "crates/algo/src/p.rs", &half("q").replace("line 2\n", "upstream 2\n"));
        let sha = f.commit_upstream("git mv -f q p, and fix line 2");

        match f.port_with(&sha, PortMode::Apply, &PortOptions { allow_delete: true, ..Default::default() }) {
            PortStatus::Refused(why) => assert!(why.contains(&format!("upstream overwrote crates/algo/src/p.rs with crates/algo/src/q.rs in {sha}")), "{why}"),
            other => panic!("expected a refusal, got {other:?}"),
        }
        assert_eq!(git(&f.ours, &["status", "--porcelain", "--untracked-files=all"]), "");
    }

    #[test]
    fn port_refuses_to_follow_past_a_swap_of_two_files() {
        let f = PortFixture::new("port-rename-swapped");
        let (z, a) = (blur(&[(20, "zee 20")]), blur(&[(19, "ay 19")]));
        f.write(&f.clone, "crates/algo/src/z.rs", &z);
        f.write(&f.clone, "crates/algo/src/a.rs", &a);
        f.commit_upstream("add z and a");
        f.write(&f.ours, "crates/pc-algo/src/z.rs", &z);
        f.write(&f.ours, "crates/pc-algo/src/a.rs", &a);
        f.commit_ours("take z and a");
        f.rename_upstream("crates/algo/src/z.rs", "crates/algo/src/b.rs");
        f.commit_upstream("rename z to b");
        f.write(&f.clone, "crates/algo/src/a.rs", &z);
        f.write(&f.clone, "crates/algo/src/b.rs", &a);
        let swap = f.commit_upstream("swap a and b");
        f.write(&f.clone, "crates/algo/src/b.rs", &a.replace("line 2\n", "fix 2\n"));
        let sha = f.commit_upstream("fix(b): line 2");

        assert_refused_clean(&f, &sha, &format!("upstream overwrote crates/algo/src/b.rs with crates/algo/src/a.rs in {swap}"));
    }

    #[test]
    fn port_refuses_to_follow_past_a_rewrite_in_place() {
        let f = PortFixture::new("port-rename-rewritten");
        f.rename_upstream("crates/algo/src/blur.rs", "crates/algo/src/b.rs");
        f.commit_upstream("rename blur to b");
        f.write(&f.clone, "crates/algo/src/b.rs", &lookalike("new"));
        let rewrite = f.commit_upstream("b is now another file");
        assert_refused_clean(&f, &rewrite, &format!("upstream rewrote crates/algo/src/b.rs in {rewrite}"));

        f.write(&f.clone, "crates/algo/src/b.rs", &lookalike("new").replace("line 2\n", "fix 2\n"));
        let sha = f.commit_upstream("fix(b): line 2");
        assert_refused_clean(&f, &sha, &format!("upstream rewrote crates/algo/src/b.rs in {rewrite}"));
    }

    #[test]
    fn port_refuses_to_follow_a_copy_made_while_its_source_was_renamed() {
        let f = PortFixture::new("port-rename-and-copy");
        f.rename_upstream("crates/algo/src/blur.rs", "crates/algo/src/a2.rs");
        f.write(&f.clone, "crates/algo/src/b.rs", &blur(&[]));
        let split = f.commit_upstream("rename blur to a2, copy it to b");
        f.write(&f.clone, "crates/algo/src/b.rs", &blur(&[(2, "fix 2")]));
        let sha = f.commit_upstream("fix(b): line 2");
        assert_refused_clean(&f, &sha, &format!("in {split} upstream's crates/algo/src/blur.rs became"));

        // Which of the two continues blur.rs is a guess, so a fix to a2.rs is refused too.
        git(&f.clone, &["reset", "--quiet", "--hard", &split]);
        f.write(&f.clone, "crates/algo/src/a2.rs", &blur(&[(2, "fix 2")]));
        let sha = f.commit_upstream("fix(a2): line 2");
        assert_refused_clean(&f, &sha, &format!("in {split} upstream's crates/algo/src/blur.rs became"));
    }

    /// Upstream adds `a/x.rs` (a copy of blur) and `a/y.rs`, and we take both.
    fn fixture_with_dir_a(name: &str) -> PortFixture {
        let f = PortFixture::new(name);
        f.write(&f.clone, "crates/algo/src/a/x.rs", &blur(&[]));
        f.write(&f.clone, "crates/algo/src/a/y.rs", "y\n");
        f.commit_upstream("add a/");
        f.write(&f.ours, "crates/pc-algo/src/a/x.rs", &blur(&[]));
        f.write(&f.ours, "crates/pc-algo/src/a/y.rs", "y\n");
        f.commit_ours("take a/");
        f
    }

    /// Upstream fixes `c/x.rs` and adds `c/mod.rs` beside it.
    fn commit_fix_in_c(f: &PortFixture) -> String {
        f.write(&f.clone, "crates/algo/src/c/x.rs", &blur(&[(2, "upstream 2")]));
        f.write(&f.clone, "crates/algo/src/c/mod.rs", "pub mod x;\n");
        f.commit_upstream("fix(c): x, and a mod.rs")
    }

    #[test]
    fn port_refuses_a_new_file_when_the_upstream_moved_the_directory_in_two_steps_and_part_of_it_in_the_second() {
        let f = fixture_with_dir_a("port-rename-two-hops");
        f.rename_upstream("crates/algo/src/a", "crates/algo/src/b");
        f.commit_upstream("move a/ to b/");
        f.rename_upstream("crates/algo/src/b/x.rs", "crates/algo/src/c/x.rs");
        f.commit_upstream("move only x into a new c/");
        let sha = commit_fix_in_c(&f);

        assert_refused_clean(
            &f,
            &sha,
            "crates/algo/src/c/mod.rs: upstream moved files from crates/algo/src/a/ into crates/algo/src/c/ by way of crates/algo/src/b/",
        );
    }

    #[test]
    fn port_refuses_a_new_file_when_the_upstream_split_a_directory() {
        let f = fixture_with_dir_a("port-rename-split");
        f.rename_upstream("crates/algo/src/a/x.rs", "crates/algo/src/c/x.rs");
        f.rename_upstream("crates/algo/src/a/y.rs", "crates/algo/src/d/y.rs");
        let split = f.commit_upstream("split a/ into c/ and d/");
        let sha = commit_fix_in_c(&f);

        assert_refused_clean(
            &f,
            &sha,
            &format!("crates/algo/src/c/mod.rs: upstream moved files from crates/algo/src/a/ into crates/algo/src/c/ in {split}, but not all of"),
        );

        // The same directory moved whole is followed.
        let f = fixture_with_dir_a("port-rename-whole");
        f.rename_upstream("crates/algo/src/a", "crates/algo/src/c");
        f.commit_upstream("move a/ to c/");
        let sha = commit_fix_in_c(&f);
        assert_eq!(f.port(&sha, PortMode::Apply), PortStatus::Applied);
        assert_eq!(git(&f.ours, &["diff", "--cached", "--name-status"]), "A\tcrates/pc-algo/src/a/mod.rs\nM\tcrates/pc-algo/src/a/x.rs");
    }

    #[test]
    fn port_places_a_new_file_in_a_directory_moved_whole_on_a_branch_merged_later() {
        let f = fixture_with_dir_a("port-rename-dir-merged");
        git(&f.clone, &["checkout", "--quiet", "-b", "move"]);
        f.rename_upstream("crates/algo/src/a", "crates/algo/src/c");
        f.commit_upstream("move a/ to c/");
        git(&f.clone, &["checkout", "--quiet", "main"]);
        f.write(&f.clone, "docs/notes.md", "notes, meanwhile\n");
        f.commit_upstream("docs: meanwhile on main");
        // The merge's first parent predates the move, so against it the merge moves a/ again.
        f.merge_upstream("move");
        let sha = commit_fix_in_c(&f);

        assert_eq!(f.port(&sha, PortMode::Apply), PortStatus::Applied);
        assert_eq!(git(&f.ours, &["diff", "--cached", "--name-status"]), "A\tcrates/pc-algo/src/a/mod.rs\nM\tcrates/pc-algo/src/a/x.rs");
    }

    #[test]
    fn port_refuses_a_new_file_in_a_subdirectory_moved_into_the_renamed_directory_later() {
        // Moved as it is, and moved with an edit, which only git's pairing by content finds; that
        // pairing reads blobs, so it runs in a blob-less clone.
        for edit in [None, Some("edited 2")] {
            let f = fixture_with_dir_a("port-rename-dir-then-subdir");
            f.write(&f.clone, "crates/algo/src/e/z.rs", &lookalike("z"));
            f.commit_upstream("add e/");
            f.write(&f.ours, "crates/pc-algo/src/e/z.rs", &lookalike("z"));
            f.commit_ours("take e/");
            f.rename_upstream("crates/algo/src/a", "crates/algo/src/c");
            f.commit_upstream("move a/ to c/");
            f.rename_upstream("crates/algo/src/e", "crates/algo/src/c/e");
            if let Some(line) = edit {
                f.write(&f.clone, "crates/algo/src/c/e/z.rs", &lookalike("z").replace("line 2", line));
            }
            let nested = f.commit_upstream("move e/ into c/e/");
            // c/e/new.rs sits beside our e/z.rs, not in our a/.
            f.write(&f.clone, "crates/algo/src/c/x.rs", &blur(&[(2, "upstream 2")]));
            f.write(&f.clone, "crates/algo/src/c/e/new.rs", "new beside z\n");
            let sha = f.commit_upstream("fix(c): x, and add e/new.rs");
            if edit.is_some() {
                f.blob_less();
            }

            assert_refused_clean(&f, &sha, &format!("crates/algo/src/c/e/new.rs: upstream moved crates/algo/src/e/z.rs into crates/algo/src/c/ in {nested}"));
        }
    }

    #[test]
    fn port_refuses_to_follow_past_a_copy_of_an_untouched_file_over_the_name() {
        // s and q share 14 of 20 lines, so q's content still pairs with s's.
        let shared = |w: &str| -> String { (1..=20).map(|i| if i <= 14 { format!("line {i}\n") } else { format!("{w} {i}\n") }).collect() };
        let f = PortFixture::new("port-rename-copied-over");
        f.write(&f.clone, "crates/algo/src/s.rs", &shared("s"));
        f.write(&f.clone, "crates/algo/src/q.rs", &shared("q"));
        f.commit_upstream("add s and q");
        f.write(&f.ours, "crates/pc-algo/src/s.rs", &shared("s"));
        f.write(&f.ours, "crates/pc-algo/src/q.rs", &shared("q"));
        f.commit_ours("take s and q");
        f.rename_upstream("crates/algo/src/s.rs", "crates/algo/src/p.rs");
        f.commit_upstream("rename s to p");
        f.write(&f.clone, "crates/algo/src/p.rs", &shared("q"));
        let over = f.commit_upstream("cp q.rs p.rs: p is now a copy of q");
        f.write(&f.clone, "crates/algo/src/p.rs", &shared("q").replace("line 2\n", "upstream 2\n"));
        let sha = f.commit_upstream("fix(p): line 2");

        assert_refused_clean(&f, &sha, &format!("upstream overwrote crates/algo/src/p.rs with crates/algo/src/q.rs in {over}"));
    }

    #[test]
    fn port_refuses_to_follow_one_of_two_identical_files_moved_in_one_commit() {
        let f = PortFixture::new("port-rename-identical");
        let module = "pub mod other;\npub use other::*;\n// shared header\n";
        let other = |w: &str| -> String { (1..=20).map(|i| format!("{w} line {i}\n")).collect() };
        for d in ["a", "b"] {
            f.write(&f.clone, &format!("crates/algo/src/{d}/mod.rs"), module);
            f.write(&f.clone, &format!("crates/algo/src/{d}/other.rs"), &other(d));
            f.write(&f.ours, &format!("crates/pc-algo/src/{d}/mod.rs"), module);
            f.write(&f.ours, &format!("crates/pc-algo/src/{d}/other.rs"), &other(d));
        }
        f.commit_upstream("add a/ and b/");
        f.commit_ours("take a/ and b/");
        f.rename_upstream("crates/algo/src/a", "crates/algo/src/z");
        f.rename_upstream("crates/algo/src/b", "crates/algo/src/y");
        let moved = f.commit_upstream("move a/ to z/ and b/ to y/");
        // git pairs the two mod.rs files by name order, not by directory: y/mod.rs comes from a/.
        f.write(&f.clone, "crates/algo/src/y/mod.rs", &module.replace("// shared header", "// y fix"));
        let sha = f.commit_upstream("fix(y): mod.rs");

        assert_refused_clean(&f, &sha, &format!("in {moved} upstream moved or deleted both crates/algo/src/a/mod.rs and crates/algo/src/b/mod.rs"));
    }

    #[cfg(unix)]
    #[test]
    fn port_refuses_to_follow_past_a_type_change() {
        let f = fixture_with_s_renamed_to_p("port-rename-type-change");
        let p = f.clone.join("crates/algo/src/p.rs");
        std::fs::remove_file(&p).unwrap();
        std::os::unix::fs::symlink("q.rs", &p).unwrap();
        f.commit_upstream("p.rs becomes a symlink to q.rs");
        std::fs::remove_file(&p).unwrap();
        f.write(&f.clone, "crates/algo/src/p.rs", &half("q"));
        let back = f.commit_upstream("p.rs is a file again, holding q's content");
        f.write(&f.clone, "crates/algo/src/p.rs", &half("q").replace("line 2\n", "upstream 2\n"));
        let sha = f.commit_upstream("fix(p): line 2");

        assert_refused_clean(&f, &sha, &format!("upstream changed the type of crates/algo/src/p.rs in {back}"));
    }

    /// Starts a merge of `branches` into the upstream's main branch and leaves it for the test to
    /// resolve, conflicts and all.
    fn start_merge(f: &PortFixture, branches: &[&str]) {
        git(&f.clone, &["checkout", "--quiet", "main"]);
        // A conflicted merge fails; the test writes the resolution.
        let _ = Command::new("git")
            .arg("-C")
            .arg(&f.clone)
            .args(["-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "merge", "--quiet", "--no-ff", "--no-commit"])
            .args(branches)
            .output()
            .unwrap();
    }

    #[test]
    fn port_refuses_to_follow_past_a_merge_that_overwrites_the_name() {
        let f = fixture_with_s_renamed_to_p("port-rename-evil-merge");
        git(&f.clone, &["checkout", "--quiet", "-b", "side"]);
        f.write(&f.clone, "crates/algo/src/side.rs", "side\n");
        f.commit_upstream("side work");
        git(&f.clone, &["checkout", "--quiet", "main"]);
        f.write(&f.clone, "docs/notes.md", "main work\n");
        f.commit_upstream("main work");
        start_merge(&f, &["side"]);
        f.write(&f.clone, "crates/algo/src/p.rs", &half("q"));
        let merge = f.commit_upstream("Merge side, and p is now q");
        f.write(&f.clone, "crates/algo/src/p.rs", &half("q").replace("line 2\n", "upstream 2\n"));
        let sha = f.commit_upstream("fix(p): line 2");

        assert_refused_clean(&f, &sha, &format!("upstream overwrote crates/algo/src/p.rs with crates/algo/src/q.rs in merge {merge}"));
    }

    #[test]
    fn port_refuses_to_follow_past_a_merge_that_moves_another_file_over_the_renamed_one() {
        let f = PortFixture::new("port-rename-evil-merge-move");
        f.write(&f.clone, "crates/algo/src/sharpen.rs", &half("sharpen"));
        f.commit_upstream_at("add sharpen", 1_900_000_000);
        f.write(&f.ours, "crates/pc-algo/src/sharpen.rs", &half("sharpen"));
        f.commit_ours("take sharpen");
        git(&f.clone, &["checkout", "--quiet", "-b", "side"]);
        f.rename_upstream("crates/algo/src/blur.rs", "crates/algo/src/filters/blur.rs");
        f.commit_upstream_at("move blur under filters", 1_900_000_100);
        git(&f.clone, &["checkout", "--quiet", "main"]);
        f.write(&f.clone, "docs/notes.md", "main work\n");
        f.commit_upstream_at("main work", 1_900_000_200);
        start_merge(&f, &["side"]);
        f.rename_upstream("crates/algo/src/sharpen.rs", "crates/algo/src/filters/blur.rs");
        let merge = f.commit_upstream_at("Merge side, and move sharpen over filters/blur.rs", 1_900_000_300);
        f.write(&f.clone, "crates/algo/src/filters/blur.rs", &half("sharpen").replace("line 2\n", "upstream 2\n"));
        let sha = f.commit_upstream_at("fix(filters/blur): line 2", 1_900_000_400);

        assert_refused_clean(&f, &sha, &format!("with crates/algo/src/sharpen.rs in merge {merge}"));
    }

    /// Commits all of the upstream's tree as a merge of `parents`, main being the first, and moves
    /// main there. A test resolves the merge by hand: git leaves an octopus merge with conflicts
    /// unrecorded.
    fn commit_merge(f: &PortFixture, parents: &[&str], message: &str) -> String {
        git(&f.clone, &["add", "-A"]);
        let tree = git(&f.clone, &["write-tree"]);
        let mut args = vec!["commit-tree", tree.as_str(), "-m", message];
        for parent in parents {
            args.extend(["-p", parent]);
        }
        let merge = git(&f.clone, &args);
        git(&f.clone, &["reset", "--quiet", "--hard", &merge]);
        merge
    }

    /// Branch x renames blur.rs to f.rs at `blur_ts`, branch y renames sharpen.rs (which we have)
    /// to f.rs at `sharpen_ts`, and the merge keeps sharpen's file with an edit: in one octopus
    /// merge, or merging x and then y. Then a fix to f.rs. Returns the fix.
    fn fixture_with_two_files_renamed_to_one_name(name: &str, blur_ts: u64, sharpen_ts: u64, octopus: bool) -> (PortFixture, String) {
        let f = PortFixture::new(name);
        f.write(&f.clone, "crates/algo/src/sharpen.rs", &half("sharpen"));
        f.commit_upstream_at("add sharpen", 1_900_000_000);
        f.write(&f.ours, "crates/pc-algo/src/sharpen.rs", &half("sharpen"));
        f.commit_ours("take sharpen");
        for (branch, from, ts) in [("x", "blur", blur_ts), ("y", "sharpen", sharpen_ts)] {
            git(&f.clone, &["checkout", "--quiet", "-b", branch, "main"]);
            f.rename_upstream(&format!("crates/algo/src/{from}.rs"), "crates/algo/src/f.rs");
            f.commit_upstream_at(&format!("{from} -> f"), ts);
        }
        let resolved = half("sharpen").replace("line 9\n", "merged 9\n");
        if octopus {
            start_merge(&f, &["x", "y"]);
        } else {
            git(&f.clone, &["checkout", "--quiet", "main"]);
            git(&f.clone, &["merge", "--quiet", "--no-ff", "-m", "Merge x", "x"]);
            start_merge(&f, &["y"]);
        }
        for leftover in ["blur.rs", "sharpen.rs", "f.rs~HEAD", "f.rs~x", "f.rs~y"] {
            let _ = std::fs::remove_file(f.clone.join("crates/algo/src").join(leftover));
        }
        f.write(&f.clone, "crates/algo/src/f.rs", &resolved);
        commit_merge(&f, if octopus { &["main", "x", "y"] } else { &["main", "y"] }, "Merge");
        f.write(&f.clone, "crates/algo/src/f.rs", &resolved.replace("line 2\n", "upstream 2\n"));
        let sha = f.commit_upstream_at("fix(f): line 2", 1_900_010_000);
        (f, sha)
    }

    #[test]
    fn port_refuses_a_name_two_branches_renamed_two_files_to() {
        for (blur_ts, sharpen_ts) in [(1_900_000_200, 1_900_000_100), (1_900_000_100, 1_900_000_200)] {
            for octopus in [true, false] {
                let (f, sha) = fixture_with_two_files_renamed_to_one_name("port-rename-two-to-one", blur_ts, sharpen_ts, octopus);
                assert_refused_clean(&f, &sha, "which does not descend from");
            }
        }
    }

    #[test]
    fn port_refuses_a_name_a_merged_branch_added_a_file_of_its_own_at() {
        // `git log --follow` meets the rename first when it is newer, the branch's p.rs otherwise.
        for (rename_ts, side_ts, want) in
            [(1_700_000_200, 1_700_000_100, "which does not descend from"), (1_700_000_100, 1_700_000_200, "we have no crates/pc-algo/src/p.rs")]
        {
            let f = PortFixture::new("port-rename-add-add");
            f.write(&f.clone, "crates/algo/src/s.rs", &half("s"));
            f.commit_upstream_at("add s", 1_700_000_000);
            f.write(&f.ours, "crates/pc-algo/src/s.rs", &half("s"));
            f.commit_ours("take s");
            git(&f.clone, &["branch", "side"]);
            f.rename_upstream("crates/algo/src/s.rs", "crates/algo/src/p.rs");
            f.commit_upstream_at("rename s to p", rename_ts);
            git(&f.clone, &["checkout", "--quiet", "side"]);
            f.write(&f.clone, "crates/algo/src/p.rs", &lookalike("side"));
            f.commit_upstream_at("side: a p.rs of its own", side_ts);
            start_merge(&f, &["side"]);
            // The merge keeps the branch's p.rs.
            f.write(&f.clone, "crates/algo/src/p.rs", &lookalike("side"));
            f.commit_upstream_at("Merge side", 1_700_000_500);
            f.write(&f.clone, "crates/algo/src/p.rs", &lookalike("side").replace("line 2\n", "upstream 2\n"));
            let sha = f.commit_upstream_at("fix(p): line 2", 1_700_000_600);

            assert_refused_clean(&f, &sha, want);
        }
    }

    /// Branches x and y rename blur.rs to a.rs and to b.rs, x at `x_ts` and y at `y_ts`, and the
    /// merge keeps both: one octopus merge, or merging x and then y. Returns the merge.
    fn fixture_with_blur_split_by_a_merge(name: &str, x_ts: u64, y_ts: u64, octopus: bool) -> (PortFixture, String) {
        let f = PortFixture::new(name);
        for (branch, to, ts) in [("x", "a", x_ts), ("y", "b", y_ts)] {
            git(&f.clone, &["checkout", "--quiet", "-b", branch, "main"]);
            f.rename_upstream("crates/algo/src/blur.rs", &format!("crates/algo/src/{to}.rs"));
            f.commit_upstream_at(&format!("blur -> {to}"), ts);
        }
        if octopus {
            start_merge(&f, &["x", "y"]);
        } else {
            f.merge_upstream("x");
            start_merge(&f, &["y"]);
        }
        let _ = std::fs::remove_dir_all(f.clone.join("crates/algo/src"));
        for half in ["a", "b"] {
            f.write(&f.clone, &format!("crates/algo/src/{half}.rs"), &blur(&[]));
        }
        let merge = commit_merge(&f, if octopus { &["main", "x", "y"] } else { &["main", "y"] }, "Merge: keep both a.rs and b.rs");
        (f, merge)
    }

    #[test]
    fn port_refuses_to_follow_a_file_a_merge_split_in_two() {
        // The linear twin is port_refuses_to_follow_a_copy_made_while_its_source_was_renamed.
        for (x_ts, y_ts) in [(1_900_000_100, 1_900_000_200), (1_900_000_200, 1_900_000_100)] {
            for octopus in [false, true] {
                let (f, merge) = fixture_with_blur_split_by_a_merge("port-rename-split-by-merge", x_ts, y_ts, octopus);
                for half in ["b", "a"] {
                    git(&f.clone, &["reset", "--quiet", "--hard", &merge]);
                    f.write(&f.clone, &format!("crates/algo/src/{half}.rs"), &blur(&[(2, "fix 2")]));
                    let sha = f.commit_upstream_at(&format!("fix({half}): line 2"), 1_900_010_000);
                    assert_refused_clean(&f, &sha, "upstream also renamed or deleted crates/algo/src/blur.rs in");
                }
            }
        }
    }

    #[test]
    fn port_refuses_a_new_file_in_a_directory_another_line_had_before_the_merge() {
        // The linear twin is port_refuses_a_new_file_when_the_upstream_moved_one_into_a_directory_it_had.
        for move_on_main in [false, true] {
            let f = fixture_with_dir_a("port-rename-dir-other-line");
            git(&f.clone, &["branch", "side"]);
            let (mover, adder) = if move_on_main { ("main", "side") } else { ("side", "main") };
            git(&f.clone, &["checkout", "--quiet", mover]);
            f.rename_upstream("crates/algo/src/a", "crates/algo/src/c");
            f.commit_upstream_at("move a/ to c/", 1_900_000_100);
            git(&f.clone, &["checkout", "--quiet", adder]);
            f.write(&f.clone, "crates/algo/src/c/w.rs", &lookalike("w"));
            let other = f.commit_upstream_at("a c/ of its own, which we never took", 1_900_000_200);
            f.merge_upstream("side");
            let sha = commit_fix_in_c(&f);

            assert_refused_clean(&f, &sha, &format!("crates/algo/src/c/mod.rs: upstream also had crates/algo/src/c/ in {}", &other[..12]));
        }
    }

    #[test]
    fn port_refuses_a_new_file_in_a_directory_a_merge_split_in_two() {
        // Branch y moves all of a/ to d/; branch x moves it to c/, or only a/y.rs. The octopus
        // merge keeps both. Our a/ is as much upstream's c/ as its d/. Dates set the order `git
        // log --follow` walks the branches in; in one second it may meet a/'s creation first.
        for x_moves_whole in [true, false] {
            let f = fixture_with_dir_a("port-rename-dir-split-by-merge");
            git(&f.clone, &["checkout", "--quiet", "-b", "x", "main"]);
            if x_moves_whole {
                f.rename_upstream("crates/algo/src/a", "crates/algo/src/c");
            } else {
                f.rename_upstream("crates/algo/src/a/y.rs", "crates/algo/src/c/y.rs");
            }
            let x = f.commit_upstream_at("x: move a/ to c/", 1_900_000_100);
            git(&f.clone, &["checkout", "--quiet", "-b", "y", "main"]);
            f.rename_upstream("crates/algo/src/a", "crates/algo/src/d");
            f.commit_upstream_at("y: move a/ to d/", 1_900_000_200);
            start_merge(&f, &["x", "y"]);
            for dir in ["a", "c", "d"] {
                let _ = std::fs::remove_dir_all(f.clone.join("crates/algo/src").join(dir));
            }
            for file in ["d/x.rs", "d/y.rs", "c/y.rs"].into_iter().chain(x_moves_whole.then_some("c/x.rs")) {
                f.write(&f.clone, &format!("crates/algo/src/{file}"), &if file.ends_with("x.rs") { blur(&[]) } else { "y\n".to_string() });
            }
            commit_merge(&f, &["main", "x", "y"], "Merge x and y: keep c/ and d/");
            f.write(&f.clone, "crates/algo/src/d/x.rs", &blur(&[(2, "upstream 2")]));
            f.write(&f.clone, "crates/algo/src/d/mod.rs", "pub mod x;\n");
            let sha = f.commit_upstream_at("fix(d): x, and a mod.rs", 1_900_010_000);

            let want = if x_moves_whole {
                format!("crates/algo/src/d/x.rs: upstream also renamed or deleted crates/algo/src/a/x.rs in {}", &x[..12])
            } else {
                format!("crates/algo/src/d/mod.rs: upstream also moved or deleted files of crates/algo/src/a/ in {}", &x[..12])
            };
            assert_refused_clean(&f, &sha, &want);
        }
    }

    #[test]
    fn port_refuses_a_name_a_merge_kept_after_the_rename() {
        // A branch cut before the rename makes blur.rs another file; the merge keeps both, and we
        // take the branch's blur.rs. Its line 2 matches the renamed file's, so the fix would apply.
        let f = PortFixture::new("port-rename-kept-by-merge");
        git(&f.clone, &["checkout", "--quiet", "-b", "side"]);
        f.write(&f.clone, "crates/algo/src/blur.rs", &lookalike("other"));
        f.commit_upstream("side: blur.rs is now another file");
        git(&f.clone, &["checkout", "--quiet", "main"]);
        f.rename_upstream("crates/algo/src/blur.rs", "crates/algo/src/filters/blur.rs");
        f.commit_upstream("move blur under filters");
        start_merge(&f, &["side"]);
        f.write(&f.clone, "crates/algo/src/filters/blur.rs", &blur(&[]));
        f.write(&f.clone, "crates/algo/src/blur.rs", &lookalike("other"));
        let merge = f.commit_upstream("Merge side, keeping both files");
        f.write(&f.ours, "crates/pc-algo/src/blur.rs", &lookalike("other"));
        f.commit_ours("take the new blur.rs");
        std::fs::remove_file(f.clone.join("crates/algo/src/blur.rs")).unwrap();
        f.commit_upstream("drop blur.rs");
        f.write(&f.clone, "crates/algo/src/filters/blur.rs", &blur(&[(2, "upstream 2")]));
        let sha = f.commit_upstream("fix(filters/blur): line 2");

        assert_refused_clean(&f, &sha, &format!("then used that name again ({})", &merge[..7]));
        assert_eq!(f.read("crates/pc-algo/src/blur.rs"), lookalike("other"));
    }

    /// Main renames blur.rs to b.rs at `rename_ts`. Branch y, cut before, deletes blur.rs at
    /// `drop_ts` and renames sharpen.rs (which we have, and not blur.rs) to blur.rs at `take_ts`.
    /// The merge resolves b.rs from blur's content, or keeps y's blur.rs beside it. Then a fix to
    /// b.rs. Returns the fix.
    fn fixture_with_a_name_taken_on_a_branch_cut_before_its_rename(
        name: &str,
        (rename_ts, drop_ts, take_ts): (u64, u64, u64),
        keep_both: bool,
    ) -> (PortFixture, String) {
        let f = PortFixture::new(name);
        f.write(&f.clone, "crates/algo/src/sharpen.rs", &half("sharpen"));
        f.commit_upstream_at("add sharpen", 1_900_000_000);
        f.write(&f.ours, "crates/pc-algo/src/sharpen.rs", &half("sharpen"));
        std::fs::remove_file(f.ours.join("crates/pc-algo/src/blur.rs")).unwrap();
        f.commit_ours("take sharpen, not blur");
        git(&f.clone, &["checkout", "--quiet", "-b", "y", "main"]);
        std::fs::remove_file(f.clone.join("crates/algo/src/blur.rs")).unwrap();
        f.commit_upstream_at("y: drop blur", drop_ts);
        f.rename_upstream("crates/algo/src/sharpen.rs", "crates/algo/src/blur.rs");
        f.commit_upstream_at("y: sharpen -> blur", take_ts);
        git(&f.clone, &["checkout", "--quiet", "main"]);
        f.rename_upstream("crates/algo/src/blur.rs", "crates/algo/src/b.rs");
        f.commit_upstream_at("blur -> b", rename_ts);
        start_merge(&f, &["y"]);
        let _ = std::fs::remove_dir_all(f.clone.join("crates/algo/src"));
        if keep_both {
            f.write(&f.clone, "crates/algo/src/b.rs", &blur(&[]));
            f.write(&f.clone, "crates/algo/src/blur.rs", &half("sharpen"));
        } else {
            f.write(&f.clone, "crates/algo/src/b.rs", &blur(&[(10, "merged 10")]));
        }
        f.commit_upstream_at("Merge y", 1_900_000_400);
        let b = std::fs::read_to_string(f.clone.join("crates/algo/src/b.rs")).unwrap();
        f.write(&f.clone, "crates/algo/src/b.rs", &b.replace("line 2\n", "upstream 2\n"));
        let sha = f.commit_upstream_at("fix(b): line 2", 1_900_010_000);
        (f, sha)
    }

    #[test]
    fn port_does_not_follow_a_name_into_a_branch_that_took_it_beside_the_rename() {
        // `git log --follow` keeps one name for the whole walk: past main's rename of blur.rs it
        // meets y's rename of sharpen.rs to blur.rs, which is no part of b.rs's history.
        for dates in [(1_900_000_300, 1_900_000_250, 1_900_000_260), (1_900_000_300, 1_900_000_100, 1_900_000_200)] {
            for keep_both in [false, true] {
                let (f, sha) = fixture_with_a_name_taken_on_a_branch_cut_before_its_rename("port-rename-other-line", dates, keep_both);
                assert_refused_clean(&f, &sha, "crates/algo/src/b.rs: we have no crates/pc-algo/src/b.rs");
            }
        }
    }

    /// `mod.rs` of `dir`: `other.rs`'s module, its last line naming the directory.
    fn module_named(dir: &str) -> String {
        let shared: String = (3..=10).map(|i| format!("// shared line {i}\n")).collect();
        format!("pub mod other;\npub use other::*;\n{shared}const DIR: &str = \"{dir}\";\n")
    }

    #[test]
    fn port_refuses_to_follow_one_of_two_near_identical_files_moved_in_one_commit() {
        // a/mod.rs and b/mod.rs differ in one line, which the move sets to the new directory's
        // name: each new mod.rs is as like one old one as the other, and git pairs them by order:
        // a/mod.rs with y/mod.rs, and with c/mod.rs, the whole commit's pairing agreeing.
        let other = |w: &str| -> String { (1..=20).map(|i| format!("{w} other line {i}\n")).collect() };
        for (a_to, b_to) in [("z", "y"), ("d", "c")] {
            for fixed in [a_to, b_to] {
                let f = PortFixture::new("port-rename-near-twins");
                for d in ["a", "b"] {
                    f.write(&f.clone, &format!("crates/algo/src/{d}/mod.rs"), &module_named(d));
                    f.write(&f.clone, &format!("crates/algo/src/{d}/other.rs"), &other(d));
                    f.write(&f.ours, &format!("crates/pc-algo/src/{d}/mod.rs"), &module_named(d));
                    f.write(&f.ours, &format!("crates/pc-algo/src/{d}/other.rs"), &other(d));
                }
                f.commit_upstream("add a/ and b/");
                f.commit_ours("take a/ and b/");
                for (from, to) in [("a", a_to), ("b", b_to)] {
                    f.rename_upstream(&format!("crates/algo/src/{from}"), &format!("crates/algo/src/{to}"));
                    f.write(&f.clone, &format!("crates/algo/src/{to}/mod.rs"), &module_named(to));
                }
                let moved = f.commit_upstream("move a/ and b/, naming each mod.rs after its directory");
                f.write(&f.clone, &format!("crates/algo/src/{fixed}/mod.rs"), &module_named(fixed).replace("shared line 5", "fixed line 5"));
                let sha = f.commit_upstream("fix: line 5");

                assert_refused_clean(
                    &f,
                    &sha,
                    &format!("in {moved} upstream moved or deleted both crates/algo/src/a/mod.rs and crates/algo/src/b/mod.rs, which are as like"),
                );
            }
        }
    }

    #[test]
    fn port_follows_a_new_file_past_a_directory_of_ours_the_upstream_lacked_when_it_moved_there() {
        // We have a c/ of our own, or a stale copy of one the upstream deleted before it moved a/
        // to a new c/: our c/ is not the upstream's c/, so the new file goes beside a/x.rs.
        for stale in [false, true] {
            let f = fixture_with_dir_a("port-rename-dir-ours-not-theirs");
            if stale {
                f.write(&f.clone, "crates/algo/src/c/k.rs", "old c k\n");
                f.commit_upstream("add c/");
                f.write(&f.ours, "crates/pc-algo/src/c/k.rs", "old c k\n");
                f.commit_ours("take c/");
                std::fs::remove_dir_all(f.clone.join("crates/algo/src/c")).unwrap();
                f.commit_upstream("drop c/");
            } else {
                f.write(&f.ours, "crates/pc-algo/src/c/ours.rs", "ours only\n");
                f.commit_ours("a c/ of our own");
            }
            f.rename_upstream("crates/algo/src/a", "crates/algo/src/c");
            f.commit_upstream("move a/ to c/");
            let sha = commit_fix_in_c(&f);

            assert_eq!(f.port(&sha, PortMode::Apply), PortStatus::Applied);
            assert_eq!(git(&f.ours, &["diff", "--cached", "--name-status"]), "A\tcrates/pc-algo/src/a/mod.rs\nM\tcrates/pc-algo/src/a/x.rs");
        }
    }

    #[test]
    fn port_records_a_hand_port_of_paths_it_cannot_place() {
        let f = PortFixture::new("port-record-files");
        f.write(&f.clone, "crates/raw/src/lib.rs", "raw 2\n");
        let sha = f.commit_upstream("fix(raw): by hand");
        let files = |list: &[&str]| PortOptions { files: list.iter().map(|p| p.to_string()).collect(), ..Default::default() };

        assert!(f.refused(&sha, PortMode::Record).contains("--record --files"));
        match f.port_with(&sha, PortMode::Record, &files(&["crates/pc-algo/src/nope.rs"])) {
            PortStatus::Refused(why) => assert!(why.contains("crates/pc-algo/src/nope.rs is not a committed file of ours"), "{why}"),
            other => panic!("expected a refusal, got {other:?}"),
        }
        assert_eq!(f.read("docs/PORTS.md"), PORTS_INTRO);
        assert_eq!(f.port_with(&sha, PortMode::Record, &files(&["crates/pc-algo/src/blur.rs"])), PortStatus::Applied);
        assert!(f.read("docs/PORTS.md").ends_with(&PortFixture::row(&sha, "fix(raw): by hand")));
    }

    #[test]
    fn port_arguments_reject_what_they_do_not_know() {
        let parse = |line: &str| PortArgs::parse(&line.split(' ').map(str::to_string).collect::<Vec<_>>());
        let ok = parse("photocraft abc1234 --upstream-dir /clones --record --files a.rs,b.rs").unwrap();
        assert_eq!((ok.repo.as_str(), ok.sha.as_str(), ok.mode), ("photocraft", "abc1234", PortMode::Record));
        assert_eq!(ok.options, PortOptions { allow_delete: false, files: vec!["a.rs".into(), "b.rs".into()] });
        assert_eq!(parse("photocraft abc1234").unwrap().mode, PortMode::Apply);
        assert_eq!(parse("photocraft abc1234 --dry-run").unwrap().mode, PortMode::DryRun);
        assert!(parse("photocraft abc1234 --allow-delete").unwrap().options.allow_delete);
        for bad in [
            "photocraft abc1234 --dryrun",
            "photocraft abc1234 -n",
            "photocraft abc1234 extra",
            "photocraft abc1234 --upstream-dir",
            "photocraft abc1234 --upstream-dir --dry-run",
            "photocraft abc1234 --dry-run --record",
            "photocraft abc1234 --files a.rs",
            "--dry-run photocraft abc1234",
            "photocraft",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn commit_rows_land_only_in_a_commit_table() {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let row = commit_row(&UPSTREAMS[0], sha, "subject", &["crates/pc-algo/src/blur.rs"]);
        let other_table = format!("{COMMIT_SECTION}\n\n| Commit | Why |\n|---|---|\n| a | b |\n");
        assert!(format!("{:#}", with_commit_row(&other_table, &row, sha).unwrap_err()).contains("is not a commit table"));
        assert!(format!("{:#}", with_commit_row(&format!("{COMMIT_SECTION}\n\nNo table.\n"), &row, sha).unwrap_err()).contains("has no table"));
    }

    #[test]
    fn port_refuses_dirty_trees_unmapped_and_moved_paths() {
        let f = PortFixture::new("port-refuse");
        let unchanged = |f: &PortFixture| {
            assert_eq!(git(&f.ours, &["status", "--porcelain", "--untracked-files=all"]), "");
            assert_eq!(f.read("docs/PORTS.md"), PORTS_INTRO);
        };
        f.write(&f.clone, "crates/algo/src/blur.rs", &blur(&[(2, "upstream 2")]));
        let clean = f.commit_upstream("clean");

        git(&f.ours, &["config", "status.showUntrackedFiles", "no"]);
        f.write(&f.ours, "scratch.txt", "untracked");
        assert!(f.refused(&clean, PortMode::Apply).contains("the working tree has changes"));
        assert!(f.refused(&clean, PortMode::Record).contains("the working tree has changes"));
        std::fs::remove_file(f.ours.join("scratch.txt")).unwrap();
        unchanged(&f);
        f.write(&f.ours, "crates/pc-algo/src/blur.rs", &blur(&[(9, "ours 9")]));
        assert!(f.refused(&clean, PortMode::Apply).contains("the working tree has changes"));
        git(&f.ours, &["add", "-A"]);
        assert!(f.refused(&clean, PortMode::Apply).contains("the working tree has changes"));
        assert_eq!(f.read("crates/pc-algo/src/blur.rs"), blur(&[(9, "ours 9")]));
        git(&f.ours, &["reset", "--quiet", "--hard"]);
        unchanged(&f);

        f.write(&f.clone, "crates/algo/src/blur.rs", &blur(&[(3, "upstream 3")]));
        f.write(&f.clone, "crates/raw/src/lib.rs", "raw 2\n");
        let unmapped = f.commit_upstream("touches raw");
        assert!(f.refused(&unmapped, PortMode::Apply).contains("crates/raw/src/lib.rs: reads RAW elsewhere"));
        unchanged(&f);

        f.write(&f.clone, "crates/cms/src/lib.rs", "after the move\n");
        let after_move = f.commit_upstream("cms after the move");
        assert!(f.refused(&after_move, PortMode::Apply).contains("crates/cms/src/lib.rs: moved to craft-libs craft-cms"));
        unchanged(&f);

        f.write(&f.clone, "crates/algo/src/theirs.rs", "one\n");
        f.commit_upstream("a file we never took");
        f.write(&f.clone, "crates/algo/src/theirs.rs", "two\n");
        let no_file = f.commit_upstream("change it");
        assert!(f.refused(&no_file, PortMode::Apply).contains("crates/algo/src/theirs.rs: we have no crates/pc-algo/src/theirs.rs"));
        unchanged(&f);

        f.write(&f.clone, "crates/algo/src/two words.rs", "spaced\n");
        let spaced = f.commit_upstream("a path with a space");
        assert!(f.refused(&spaced, PortMode::Apply).contains("crates/algo/src/two words.rs: a path the patch headers cannot carry"));
        unchanged(&f);

        git(&f.clone, &["checkout", "--quiet", "-b", "side", &clean]);
        f.write(&f.clone, "crates/algo/src/other.rs", "side\n");
        f.commit_upstream("side");
        git(&f.clone, &["checkout", "--quiet", "-"]);
        git(&f.clone, &["merge", "--quiet", "--no-ff", "-m", "merge side", "side"]);
        let merge = git(&f.clone, &["rev-parse", "HEAD"]);
        assert!(f.refused(&merge, PortMode::Apply).contains("is a merge commit"));
        unchanged(&f);

        git(&f.clone, &["checkout", "--quiet", "-b", "pull-request"]);
        f.write(&f.clone, "crates/algo/src/blur.rs", &blur(&[(7, "unmerged 7")]));
        let unmerged = f.commit_upstream("not merged upstream");
        git(&f.clone, &["checkout", "--quiet", "-"]);
        assert!(f.refused(&unmerged, PortMode::Apply).contains("is not on PhotoCraft's main branch"));
        unchanged(&f);

        assert_eq!(f.port(&clean, PortMode::Apply), PortStatus::Applied);
        f.commit_ours("port");
        let recorded = f.read("docs/PORTS.md");
        assert!(f.refused(&clean, PortMode::Apply).contains("already recorded in the commit table"));
        assert!(f.refused(&clean, PortMode::Record).contains("already recorded in the commit table"));
        assert_eq!(f.read("docs/PORTS.md"), recorded);
    }

    #[test]
    fn upstream_drift_counts_files_and_lines() -> Result<()> {
        let f = PortFixture::new("drift");
        f.write(&f.clone, "crates/algo/src/changed.rs", "a\nb\nc\n");
        f.write(&f.clone, "crates/algo/src/upstream_only.rs", "u\n");
        let rev = f.commit_upstream("upstream side");
        f.write(&f.ours, "crates/pc-algo/src/changed.rs", "a\nB\nc\nd\n");
        f.write(&f.ours, "crates/pc-algo/src/ours_only.rs", "o\n");
        f.write(&f.ours, "docs/PORTS.md", &format!("| Upstream | Reviewed up to |\n|---|---|\n| PhotoCraft | `{rev}` |\n"));
        f.commit_ours("our side");

        let table = upstream_drift(&f.ours, &f.dir.join("upstream"), Some("photocraft"), None)?;
        assert_eq!(
            table,
            format!(
                "| Upstream | Upstream dir | Ours | Identical | Changed | Ours only | Upstream only | Lines +ours/-upstream |\n|---|---|---|---|---|---|---|---|\n\
                 | PhotoCraft | crates/algo/ | crates/pc-algo/ | 1 | 1 | 1 | 1 | +2/-1 |\n\
                 | PhotoCraft | crates/cms/ | crates/pc-cms/ | moved to craft-libs craft-cms at {} | | | | |\n\
                 \nLines +ours/-upstream counts the lines each side has that the other lacks (not a diff).\n",
                f.moved
            )
        );
        assert_eq!(git(&f.ours, &["status", "--porcelain"]), "");
        assert!(format!("{:#}", upstream_drift(&f.ours, &f.dir.join("upstream"), Some("photocraft"), Some("0000000")).unwrap_err()).contains("fetch origin"));
        Ok(())
    }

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
