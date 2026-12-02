//! `cargo xtask craft-libs-sync`: rebases our craft-libs fork's patches onto upstream craft-libs
//! and, when the fork's tests and ours pass, moves every craft-libs pin in the root Cargo.toml to
//! the rebased tip, as one commit on the local branch `auto-port/craft-libs-pins`. It is not
//! `auto-port/craft-libs`: `auto-port` owns that branch for the ports into pc-codecs and
//! pc-affinity, which are not in the fork.
//!
//! The fork clone (`--fork-dir`) has the fork as `origin` and storytold/craft-libs as `upstream`,
//! both fetched beforehand: like the other upstream tools this one never fetches. It never pushes
//! either. The rebased patches stay on the fork's local branch `local-image-next`, the old pin on
//! the local tag `li-pin/<short>`, and the report says what to push.
//!
//! Exit status: 0 when the pins were bumped or are up to date, 4 when it needs help, 1 on error.

use std::collections::BTreeSet;
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use toml::{Table, Value};

use super::git::{git, git_out, is_ancestor, resolve_commit};
use super::is_full_sha;

const FORK_URL: &str = "https://github.com/zdbosoxfan/craft-libs";
/// The fork's patch stack, and the upstream branch it is rebased onto.
const PATCHES: &str = "origin/local-image";
const UPSTREAM_MAIN: &str = "upstream/main";
/// The fork branch that receives the rebased patches.
const NEXT: &str = "local-image-next";
/// Our branch that receives the pin bump, and the commit it starts from.
const BRANCH: &str = "auto-port/craft-libs-pins";
const BASE: &str = "origin/main";
const DEPENDENCY_TABLES: [&str; 3] = ["dependencies", "dev-dependencies", "build-dependencies"];
/// Members tested with the fork's users although they reach the fork only through another member:
/// lightcraft-codecs decodes TIFF and HEIF through lightcraft-tiff and photocraft-codecs.
const ALSO_TESTED: [&str; 1] = ["lightcraft-codecs"];

/// A dependency of the root manifest taken from the fork: its key there and its package name.
#[derive(Debug, PartialEq)]
struct Pin {
    key: String,
    package: String,
}

/// A pin bump: the fork's patches rebased onto upstream commit `onto` give `next`, which replaces
/// the pin `old`; the fork's tag `tag` keeps `old` reachable.
#[derive(Debug, PartialEq)]
struct Bump {
    onto: String,
    old: String,
    next: String,
    tag: String,
}

/// How a sync ended.
#[derive(Debug, PartialEq)]
enum Synced {
    /// The pinned rev already contains upstream's main branch.
    UpToDate {
        pin: String,
    },
    Bumped(Bump),
    NeedsHelp(String),
}

impl fmt::Display for Synced {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Synced::UpToDate { pin } => write!(f, "craft-libs fork    up to date: pin {} contains {UPSTREAM_MAIN}", &pin[..12]),
            Synced::Bumped(Bump { onto, old, next, tag }) => write!(
                f,
                "craft-libs fork    rebased onto {}: clean, tests passed, pin bumped\n  \
                 {BRANCH}: craft-libs pins {} -> {}\n  \
                 nothing was pushed: push tag {tag} and {NEXT} (as local-image) to the fork, then {BRANCH}",
                &onto[..12],
                &old[..12],
                &next[..12],
            ),
            Synced::NeedsHelp(why) => write!(f, "craft-libs fork    needs help: {why}"),
        }
    }
}

/// How a cargo command ended. Its stdout carries the test results.
struct Ran {
    ok: bool,
    stdout: String,
}

/// Runs cargo in a directory with the given arguments; tests pass a stand-in.
type Cargo<'a> = dyn FnMut(&Path, &[String]) -> Result<Ran> + 'a;

pub fn run(root: &Path, args: &[String]) -> Result<()> {
    const USAGE: &str = "usage: cargo xtask craft-libs-sync [--fork-dir DIR]\nexit status: 0 bumped or up to date, 4 needs help, 1 error";
    let mut fork = root.join("target/upstream/craft-libs-fork");
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--fork-dir" => fork = args.next().context(USAGE)?.into(),
            other => bail!("unknown argument `{other}`\n{USAGE}"),
        }
    }
    let fork = std::path::absolute(&fork)?;
    let synced = sync(root, &fork, &mut real_cargo(fork.clone()))?;
    println!("{synced}");
    if matches!(synced, Synced::NeedsHelp(_)) {
        std::process::exit(4);
    }
    Ok(())
}

/// cargo with every fetch of the fork's URL served by the local fork clone, so the rebased rev
/// resolves before anything is pushed. Cargo.lock still records the fork's URL.
fn real_cargo(fork: PathBuf) -> impl FnMut(&Path, &[String]) -> Result<Ran> {
    move |dir, args| {
        let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
        let out = Command::new(cargo)
            .current_dir(dir)
            .args(args)
            .env("CARGO_NET_GIT_FETCH_WITH_CLI", "true")
            .env("GIT_CONFIG_COUNT", "1")
            .env("GIT_CONFIG_KEY_0", format!("url.{}.insteadOf", fork.display()))
            .env("GIT_CONFIG_VALUE_0", FORK_URL)
            .stderr(Stdio::inherit())
            .output()
            .context("could not run cargo")?;
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        print!("{stdout}");
        Ok(Ran { ok: out.status.success(), stdout })
    }
}

fn sync(root: &Path, fork: &Path, cargo: &mut Cargo) -> Result<Synced> {
    ensure_clean(root)?;
    let base = local_ref(root, BASE)?;
    let (pins, old) = read_pins(&toml::from_str(&git_out(root, &["show", &format!("{base}:Cargo.toml")])?)?)?;
    let onto = local_ref(fork, UPSTREAM_MAIN)?;
    let patches = local_ref(fork, PATCHES)?;
    let old = resolve_commit(fork, &old)?;
    if !is_ancestor(fork, &old, &patches)? {
        bail!("the pin {old} is not on {PATCHES} in {}", fork.display());
    }
    if is_ancestor(fork, &onto, &old)? {
        return Ok(Synced::UpToDate { pin: old });
    }
    let next = match rebase_fork(root, fork, &patches, &onto, &pins, cargo)? {
        Ok(next) => next,
        Err(why) => return Ok(Synced::NeedsHelp(why)),
    };
    let tag = format!("li-pin/{}", &old[..12]);
    match resolve_commit(fork, &tag) {
        Ok(at) if at == old => {}
        Ok(at) => bail!("tag {tag} in {} points at {at}, not the pin {old}", fork.display()),
        Err(_) => {
            git_out(fork, &["tag", &tag, &old])?;
        }
    }
    git_out(fork, &["branch", "--force", NEXT, &next])?;
    let bump = Bump { onto, old, next, tag };
    Ok(match on_base(root, &base, |root| bump_ours(root, &pins, &bump, cargo))? {
        Some(why) => Synced::NeedsHelp(why),
        None => Synced::Bumped(bump),
    })
}

fn ensure_clean(root: &Path) -> Result<()> {
    let status = git_out(root, &["status", "--porcelain", "--untracked-files=normal"])?;
    if !status.is_empty() {
        bail!("the working tree has changes; commit or stash them first:\n{status}");
    }
    Ok(())
}

/// The commit `name` names in `repo`, without fetching.
fn local_ref(repo: &Path, name: &str) -> Result<String> {
    resolve_commit(repo, name).with_context(|| {
        format!("{} has no {name}; craft-libs-sync needs the fork as `origin` and storytold/craft-libs as `upstream`, both fetched", repo.display())
    })
}

/// The fork's crates in the root manifest and the one rev they are all pinned to.
fn read_pins(manifest: &Table) -> Result<(Vec<Pin>, String)> {
    let deps = manifest.get("workspace").and_then(|w| w.get("dependencies")).and_then(Value::as_table).context("Cargo.toml has no [workspace.dependencies]")?;
    let mut pins = Vec::new();
    let mut revs = BTreeSet::new();
    for (key, dep) in deps.iter().filter(|(_, dep)| dep.get("git").and_then(Value::as_str) == Some(FORK_URL)) {
        let rev = dep.get("rev").and_then(Value::as_str).filter(|rev| is_full_sha(rev));
        revs.insert(rev.with_context(|| format!("Cargo.toml takes {key} from the craft-libs fork without a full `rev`"))?);
        let package = dep.get("package").and_then(Value::as_str).unwrap_or(key);
        pins.push(Pin { key: key.clone(), package: package.to_string() });
    }
    let revs: Vec<&str> = revs.into_iter().collect();
    match revs.as_slice() {
        [rev] => Ok((pins, rev.to_string())),
        [] => bail!("Cargo.toml takes nothing from {FORK_URL}"),
        _ => bail!("the craft-libs pins disagree ({}); move them to one rev first", revs.join(", ")),
    }
}

/// `manifest` with the rev of every fork pin moved from `old` to `new`; no other line changes.
fn moved_pins(manifest: &str, old: &str, new: &str) -> String {
    let fork = format!("git = \"{FORK_URL}\"");
    let (from, to) = (format!("rev = \"{old}\""), format!("rev = \"{new}\""));
    manifest.split_inclusive('\n').map(|line| if line.contains(&fork) { line.replace(&from, &to) } else { line.to_string() }).collect()
}

/// Rebases the fork's patches onto `onto` in a throwaway worktree and runs the fork crates' tests
/// there. Gives the rebased tip, or why it needs help; the fork's refs are not touched.
fn rebase_fork(root: &Path, fork: &Path, patches: &str, onto: &str, pins: &[Pin], cargo: &mut Cargo) -> Result<Result<String, String>> {
    let scratch = root.join("target/craft-libs-sync");
    if scratch.exists() {
        bail!(
            "{} exists: another craft-libs-sync is running, or one was killed (then run `git -C {} worktree remove --force {}` and delete the folder)",
            scratch.display(),
            fork.display(),
            scratch.join("fork").display()
        );
    }
    let tree = scratch.join("fork");
    git_out(fork, &["worktree", "add", "--quiet", "--detach", &tree.display().to_string(), patches])?;
    let rebased = rebase_and_test(&tree, onto, pins, cargo);
    let removed = git_out(fork, &["worktree", "remove", "--force", &tree.display().to_string()])
        .and_then(|_| std::fs::remove_dir_all(&scratch).with_context(|| scratch.display().to_string()));
    let rebased = rebased?;
    removed?;
    Ok(rebased)
}

fn rebase_and_test(tree: &Path, onto: &str, pins: &[Pin], cargo: &mut Cargo) -> Result<Result<String, String>> {
    let rebase = git(tree).args(["rebase", "--quiet", onto]).output().context("could not run git")?;
    if !rebase.status.success() {
        let unmerged = git_out(tree, &["diff", "--name-only", "--diff-filter=U"])?;
        let subject = git_out(tree, &["log", "-1", "--format=%s", "REBASE_HEAD"]);
        git_out(tree, &["rebase", "--abort"])?;
        if unmerged.is_empty() {
            bail!("git rebase {onto} of the fork's patches: {}", String::from_utf8_lossy(&rebase.stderr).trim());
        }
        return Ok(Err(format!("fork patch \"{}\" conflicts in {}", subject?, unmerged.lines().collect::<Vec<_>>().join(", "))));
    }
    let tested = cargo(tree, &test_args(pins.iter().map(|p| p.package.as_str())))?;
    if !tested.ok {
        return Ok(Err(format!("the fork's tests fail after the rebase: {}", first_failure(&tested.stdout))));
    }
    Ok(Ok(git_out(tree, &["rev-parse", "HEAD"])?))
}

fn test_args<'a>(packages: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut args = vec!["test".to_string(), "--locked".to_string()];
    for p in packages {
        args.extend(["-p".to_string(), p.to_string()]);
    }
    args.push("--tests".to_string());
    args
}

fn first_failure(stdout: &str) -> String {
    let failed = stdout.lines().find_map(|l| l.strip_prefix("test ")?.strip_suffix(" ... FAILED"));
    failed.map_or_else(|| "see the cargo output above".to_string(), |test| format!("{test} failed"))
}

/// Runs `f` on our clean tree checked out at `base` (detached), then puts back the branch or
/// commit that was checked out. `f` commits what it keeps; what it leaves uncommitted in
/// Cargo.toml and Cargo.lock is discarded. Other edits made meanwhile are carried back by
/// `git switch`, or make it refuse and stay on `base` with the edits in place.
fn on_base<T>(root: &Path, base: &str, f: impl FnOnce(&Path) -> Result<T>) -> Result<T> {
    ensure_clean(root)?;
    let branch = git_out(root, &["symbolic-ref", "--quiet", "--short", "HEAD"]).ok();
    let head = git_out(root, &["rev-parse", "HEAD"])?;
    git_out(root, &["switch", "--quiet", "--detach", base])?;
    let done = f(root);
    let back = git_out(root, &["restore", "--source=HEAD", "--staged", "--worktree", "--", "Cargo.toml", "Cargo.lock"]).and_then(|_| match &branch {
        Some(branch) => git_out(root, &["switch", "--quiet", branch]),
        None => git_out(root, &["switch", "--quiet", "--detach", &head]),
    });
    let done = done?;
    back?;
    Ok(done)
}

/// Moves the pins to `bump.next`, updates only the fork's packages in Cargo.lock and tests the
/// workspace members that use them. Commits on `BRANCH` and gives `None`, or gives why it needs
/// help.
fn bump_ours(root: &Path, pins: &[Pin], bump: &Bump, cargo: &mut Cargo) -> Result<Option<String>> {
    let Bump { onto, old, next, tag } = bump;
    let manifest_path = root.join("Cargo.toml");
    let manifest = std::fs::read_to_string(&manifest_path).context("reading Cargo.toml")?;
    let bumped = moved_pins(&manifest, old, next);
    let (moved, rev) = read_pins(&toml::from_str(&bumped)?)?;
    if moved != pins || &rev != next {
        bail!("could not move every craft-libs pin in Cargo.toml to {next}; is one split over several lines?");
    }
    std::fs::write(&manifest_path, &bumped).context("writing Cargo.toml")?;
    let lock_path = root.join("Cargo.lock");
    let lock = std::fs::read_to_string(&lock_path).context("reading Cargo.lock")?;
    let mut update = vec!["update".to_string()];
    for pin in pins {
        update.extend(["-p".to_string(), pin.package.clone()]);
    }
    if !cargo(root, &update)?.ok {
        return Ok(Some(format!("`cargo {}` failed", update.join(" "))));
    }
    if let Some(why) = lock_change(&lock, &std::fs::read_to_string(&lock_path).context("reading Cargo.lock")?, next)? {
        return Ok(Some(why));
    }
    let users = dependants(root, &toml::from_str(&bumped)?, pins)?;
    let tested = cargo(root, &test_args(users.iter().map(String::as_str)))?;
    if !tested.ok {
        return Ok(Some(format!(
            "our tests fail with the pins at {}: {} (the fork's {NEXT} and tag {tag} are set; a rerun reuses them)",
            &next[..12],
            first_failure(&tested.stdout)
        )));
    }
    git_out(root, &["add", "Cargo.toml", "Cargo.lock"])?;
    let message = format!(
        "Move the craft-libs pins to {}\n\nThe fork's Local Image patches rebased onto storytold/craft-libs {onto}.\n\
         The previous pin {old} is tagged {tag} in the fork.",
        &next[..12]
    );
    git_out(root, &["commit", "--quiet", "-m", &message])?;
    git_out(root, &["branch", "--force", BRANCH, "HEAD"])?;
    Ok(None)
}

/// Why the lock file change after `cargo update` is not only the fork's packages moving to `rev`.
fn lock_change(before: &str, after: &str, rev: &str) -> Result<Option<String>> {
    let fork_source = format!("git+{FORK_URL}?");
    let packages = |lock: &str| -> Result<Vec<(String, String)>> {
        let lock: Table = toml::from_str(lock).context("reading Cargo.lock")?;
        let packages = lock.get("package").and_then(Value::as_array).context("Cargo.lock lists no packages")?;
        Ok(packages
            .iter()
            .map(|p| {
                let field = |k| p.get(k).and_then(Value::as_str).unwrap_or_default();
                (format!("{} {}", field("name"), field("version")), field("source").to_string())
            })
            .collect())
    };
    let (before, after) = (packages(before)?, packages(after)?);
    let outside = |list: &[(String, String)]| -> BTreeSet<String> {
        list.iter().filter(|(_, source)| !source.starts_with(&fork_source)).map(|(id, source)| format!("{id} {source}").trim_end().to_string()).collect()
    };
    let changed: Vec<String> = outside(&before).symmetric_difference(&outside(&after)).cloned().collect();
    if !changed.is_empty() {
        return Ok(Some(format!("the pin bump changes Cargo.lock outside the fork's crates: {}", changed.join("; "))));
    }
    let stale: Vec<&str> =
        after.iter().filter(|(_, source)| source.starts_with(&fork_source) && !source.ends_with(&format!("#{rev}"))).map(|(id, _)| id.as_str()).collect();
    Ok((!stale.is_empty()).then(|| format!("cargo update left {} off {}", stale.join(", "), &rev[..12])))
}

/// The package names of the workspace members that depend on a fork pin, and of the members in
/// `ALSO_TESTED`.
fn dependants(root: &Path, manifest: &Table, pins: &[Pin]) -> Result<BTreeSet<String>> {
    let members = manifest.get("workspace").and_then(|w| w.get("members")).and_then(Value::as_array).context("Cargo.toml has no workspace members")?;
    let mut dirs = Vec::new();
    for member in members.iter().filter_map(Value::as_str) {
        match member.strip_suffix("/*") {
            Some(parent) => {
                for entry in std::fs::read_dir(root.join(parent)).with_context(|| parent.to_string())? {
                    dirs.push(entry?.path());
                }
            }
            None => dirs.push(root.join(member)),
        }
    }
    let keys: BTreeSet<&str> = pins.iter().map(|p| p.key.as_str()).collect();
    let mut users = BTreeSet::new();
    for path in dirs.iter().map(|d| d.join("Cargo.toml")).filter(|m| m.is_file()) {
        let text = std::fs::read_to_string(&path).with_context(|| path.display().to_string())?;
        let member: Table = toml::from_str(&text).with_context(|| path.display().to_string())?;
        let targets = member.get("target").and_then(Value::as_table).into_iter().flat_map(|t| t.values().filter_map(Value::as_table));
        let uses = std::iter::once(&member)
            .chain(targets)
            .flat_map(|t| DEPENDENCY_TABLES.iter().filter_map(|k| t.get(*k)?.as_table()))
            .any(|deps| deps.keys().any(|k| keys.contains(k.as_str())));
        let name = member.get("package").and_then(|p| p.get("name")).and_then(Value::as_str);
        if uses || name.is_some_and(|name| ALSO_TESTED.contains(&name)) {
            users.insert(name.with_context(|| format!("{} has no package name", path.display()))?.to_string());
        }
    }
    Ok(users)
}

#[cfg(test)]
mod tests;
