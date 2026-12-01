//! The git plumbing the upstream tools share: commands in a clone or our repository, commit and
//! path queries, raw diffs, blob reads and the batch download of blobs a blob-less clone lacks.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use anyhow::{Context, Result, bail};

use super::Upstream;

/// Whether `id` is git's all-zero object id, which stands for no blob (an added or deleted side).
pub(super) fn is_null_oid(id: &str) -> bool {
    id.bytes().all(|b| b == b'0')
}

pub(super) fn git(dir: &Path) -> Command {
    let mut c = Command::new("git");
    c.arg("-C").arg(dir);
    c
}

/// Runs `cmd`, git in `dir`, with `args` and returns its stdout; failure is an error carrying
/// git's message.
fn stdout(mut cmd: Command, dir: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let out = cmd.args(args).output().context("could not run git")?;
    if !out.status.success() {
        bail!("git -C {} {}: {}", dir.display(), args.join(" "), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(out.stdout)
}

/// Runs git in `dir` and returns its trimmed stdout; failure is an error carrying git's message.
pub(super) fn git_out(dir: &Path, args: &[&str]) -> Result<String> {
    Ok(String::from_utf8_lossy(&stdout(git(dir), dir, args)?).trim().to_string())
}

/// Runs git in the clone `dir` without downloading an object the blob-less clone lacks (see
/// `resolve_commit`): a missing object is an error, and offline runs stay offline.
pub(super) fn git_cached(dir: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let mut cmd = git(dir);
    cmd.env("GIT_NO_LAZY_FETCH", "1");
    stdout(cmd, dir, args)
}

/// `git ls-remote <args>` that fails instead of asking for credentials when a repository is
/// private, renamed or gone.
pub(super) fn ls_remote(dir: &Path, args: &[&str]) -> Result<String> {
    let mut cmd = git(dir);
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    Ok(String::from_utf8_lossy(&stdout(cmd, dir, &[&["ls-remote"], args].concat())?).into_owned())
}

/// Runs `cmd` with `input` on its stdin and collects its output.
pub(super) fn output_with_stdin(cmd: &mut Command, input: Vec<u8>) -> Result<Output> {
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
pub(super) fn resolve_commit(dir: &Path, rev: &str) -> Result<String> {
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
pub(super) fn is_ancestor(dir: &Path, ancestor: &str, commit: &str) -> Result<bool> {
    let out = git(dir).args(["merge-base", "--is-ancestor", ancestor, commit]).output().context("could not run git")?;
    match out.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => bail!("git merge-base {ancestor} {commit} in {}: {}", dir.display(), String::from_utf8_lossy(&out.stderr).trim()),
    }
}

/// Why `sha` cannot be taken from the clone: its main branch does not contain it. The head of an
/// unmerged or rejected pull request is such a commit, and nobody upstream accepted it.
pub(super) fn off_main(clone: &Path, upstream: &Upstream, sha: &str) -> Result<Option<String>> {
    Ok((!is_ancestor(clone, sha, "origin/HEAD")?).then(|| format!("{sha} is not on {}'s main branch (origin/HEAD of {})", upstream.name, clone.display())))
}

/// Whether `rev` of `repo` has a file or directory at `path` (`""` is the root). It reads trees
/// only: `cat-file -e` would download a file's blob in a blob-less clone.
pub(super) fn has_path(repo: &Path, rev: &str, path: &str) -> Result<bool> {
    let mut ls = vec!["ls-tree", "-z", rev];
    let path = path.trim_end_matches('/');
    if !path.is_empty() {
        ls.extend(["--", path]);
    }
    let out = git(repo).args(&ls).stderr(Stdio::null()).output().context("could not run git")?;
    Ok(out.status.success() && !out.stdout.is_empty())
}

/// Whether any parent of `commit` holds `path`.
pub(super) fn in_a_parent(repo: &Path, commit: &str, path: &str) -> Result<bool> {
    for parent in git_out(repo, &["rev-parse", &format!("{commit}^@")])?.lines() {
        if has_path(repo, parent, path)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// `git diff-tree --stdin -r -z` with `args`, given one line per diff: `<commit>` (against its
/// parent), `<commit> <parent>` or `<tree> <tree>`.
pub(super) fn diff_tree_stdin(clone: &Path, args: &[&str], pairs: String) -> Result<String> {
    let out = output_with_stdin(git(clone).args(["diff-tree", "--stdin", "-r", "-z"]).args(args), pairs.into_bytes())?;
    if !out.status.success() {
        bail!("git diff-tree --stdin: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The renames (`R`) and copies (`C`) git finds in `commit` with `find` (`-M` or `-C`), as
/// (status, old path, new path).
pub(super) fn paired(clone: &Path, commit: &str, find: &str) -> Result<Vec<(char, String, String)>> {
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
pub(super) fn raw_changes(clone: &Path, commit: &str, parent: Option<&str>) -> Result<Vec<(String, String, String, String)>> {
    let raw = diff_tree_stdin(clone, &RAW, diff_line(commit, parent))?;
    let changes = raw_by_commit(&raw)?.into_iter().flat_map(|(_, changes)| changes);
    Ok(changes.map(|(status, name, pre, post)| (status.to_string(), name.to_string(), pre.to_string(), post.to_string())).collect())
}

/// `diff-tree` switches for file changes without rename pairing, with whole blob ids.
pub(super) const RAW: [&str; 3] = ["--no-renames", "--raw", "--no-abbrev"];

/// One file a commit changed: (status, path, blob before, blob after).
pub(super) type RawChange<'a> = (&'a str, &'a str, &'a str, &'a str);

/// Each commit in the output of `diff_tree_stdin` with `RAW`, with the files it changed.
/// Submodule entries name commits, not file content, and are left out.
pub(super) fn raw_by_commit(raw: &str) -> Result<Vec<(&str, Vec<RawChange<'_>>)>> {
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
pub(super) fn prefetch<'a>(clone: &Path, ids: impl IntoIterator<Item = &'a str>) -> Result<()> {
    let promisors = git(clone).args(["config", "--get-regexp", r"^remote\..*\.promisor$"]).output().context("could not run git")?;
    let promisors = String::from_utf8_lossy(&promisors.stdout);
    let Some(remote) = promisors.lines().find_map(|line| line.strip_prefix("remote.")?.strip_suffix(".promisor true")) else { return Ok(()) };
    let ids: BTreeSet<&str> = ids.into_iter().filter(|id| !is_null_oid(id)).collect();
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
pub(super) fn diff_line(commit: &str, parent: Option<&str>) -> String {
    parent.map_or_else(|| format!("{commit}\n"), |parent| format!("{commit} {parent}\n"))
}

/// The files under `dir` (`""` is the root) at `rev`.
pub(super) fn files_under(repo: &Path, rev: &str, dir: &str) -> Result<Vec<String>> {
    let mut ls = vec!["ls-tree", "-r", "-z", "--name-only", rev];
    if !dir.is_empty() {
        ls.extend(["--", dir]);
    }
    Ok(git_out(repo, &ls)?.split('\0').filter(|p| !p.is_empty()).map(str::to_string).collect())
}

/// Path under `prefix` (`""` is the root) → blob id, for the committed tree `rev` of `repo`.
pub(super) fn tree_blobs(repo: &Path, rev: &str, prefix: &str) -> Result<BTreeMap<String, String>> {
    let mut ls = vec!["ls-tree", "-r", "-z", rev];
    if !prefix.is_empty() {
        ls.extend(["--", prefix]);
    }
    let out = git(repo).args(&ls).output()?;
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

/// Writes `contents` into `repo`'s object store as a blob, unreachable until used, and returns its id.
pub(super) fn write_blob(repo: &Path, contents: Vec<u8>) -> Result<String> {
    let out = output_with_stdin(git(repo).args(["hash-object", "-w", "--stdin"]), contents)?;
    if !out.status.success() {
        bail!("git hash-object in {}: {}", repo.display(), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// The contents of blobs `ids` of `repo`, read through one `git cat-file --batch`.
pub(super) fn cat_blobs<'a>(repo: &Path, ids: impl Iterator<Item = &'a str>) -> Result<HashMap<String, Vec<u8>>> {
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
