//! The window's three long jobs, each a list of commands run in order on a background thread.
use crate::report::{self, Preview, Run};
use crate::system::{Cmd, System};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

/// What a background job reports back to the window: output lines, then how it ended.
pub enum Event {
    Line(String),
    Done(Done),
}

pub enum Done {
    Created(Result<(), String>),
    Checked(Result<Preview, String>),
    Ran(Result<Ran, String>),
}

/// A finished Auto update: the runner's exit code and the reports it left.
pub struct Ran {
    pub code: i32,
    pub runs: Vec<Run>,
}

/// Where the last preview is kept, so the window shows it again when opened.
pub fn preview_cache(checkout: &Path) -> PathBuf {
    checkout.join("target/upstream/updater-preview.json")
}

/// Where `scripts/auto-port-run.sh` writes the run reports.
pub fn reports_dir(checkout: &Path) -> PathBuf {
    checkout.join("target/upstream/auto-port-reports")
}

/// The cargo command, `LOCAL_IMAGE_CARGO` when set (`cargo run` sets `CARGO` to its own binary
/// for this window, so `CARGO` cannot name a wrapper; the runner script reads it too).
fn cargo() -> String {
    std::env::var("LOCAL_IMAGE_CARGO").unwrap_or_else(|_| "cargo".into())
}

/// Drops what a cancelled run left in the checkout, when it is detached or on an auto-port
/// branch as the updater leaves it; any other branch is left for its owner. Also in
/// scripts/auto-port-run.sh.
pub const TIDY: &str = "case $(git symbolic-ref --quiet --short HEAD) in ''|auto-port/*) git reset --quiet --hard && git clean --quiet -fd ;; esac";

pub fn create_steps(repo: &Path, checkout: &Path) -> Vec<Cmd> {
    let checkout = checkout.to_string_lossy();
    vec![Cmd::new("git", &["fetch", "origin", "main"], repo), Cmd::new("git", &["worktree", "add", "--detach", &checkout, "origin/main"], repo)]
}

pub fn check_steps(checkout: &Path) -> Vec<Cmd> {
    let cargo = cargo();
    let mut preview = Cmd::new(&cargo, &["xtask", "auto-port", "--preview", "--json"], checkout);
    preview.capture = true;
    vec![
        Cmd::new("sh", &["-c", TIDY], checkout),
        Cmd::new("git", &["fetch", "origin", "main"], checkout),
        Cmd::new("git", &["checkout", "--detach", "origin/main"], checkout),
        Cmd::new(&cargo, &["fetch", "--locked"], checkout),
        Cmd::new(&cargo, &["xtask", "upstream-fetch"], checkout),
        preview,
    ]
}

/// The runner script comes from the repository this window was built from; it moves the checkout
/// to origin/main and runs main's copy of itself with these flags.
pub fn run_step(repo: &Path, checkout: &Path, limit: u32, push: bool) -> Cmd {
    let script = repo.join("scripts/auto-port-run.sh");
    let (script, checkout, limit) = (script.to_string_lossy(), checkout.to_string_lossy(), limit.to_string());
    let mut args = vec![script.as_ref(), checkout.as_ref(), "--limit", &limit];
    if !push {
        args.push("--no-push");
    }
    Cmd::new("bash", &args, Path::new(checkout.as_ref()))
}

/// Runs `cmd`, returning its output and code; anything but exit 0 (or a code in `ok`) is an error.
fn step(system: &dyn System, cmd: &Cmd, ok: &[i32], log: &(dyn Fn(String) + Sync), cancel: &AtomicBool) -> Result<(i32, String), String> {
    log(format!("$ {cmd}"));
    let finished = system.run(cmd, log, cancel).map_err(|e| format!("{cmd}: {e}"))?;
    if finished.cancelled {
        return Err(format!("Cancelled during {cmd}"));
    }
    match finished.code {
        Some(code) if code == 0 || ok.contains(&code) => Ok((code, finished.stdout)),
        Some(code) => Err(format!("{cmd} failed with exit code {code}")),
        None => Err(format!("{cmd} was stopped by a signal")),
    }
}

pub fn create(system: &dyn System, repo: &Path, checkout: &Path, log: &(dyn Fn(String) + Sync), cancel: &AtomicBool) -> Result<(), String> {
    for cmd in create_steps(repo, checkout) {
        step(system, &cmd, &[], log, cancel)?;
    }
    Ok(())
}

/// Moves the checkout to origin/main, refreshes the upstream clones and asks auto-port what it
/// would do. The parsed preview is also written to [`preview_cache`].
pub fn check(system: &dyn System, checkout: &Path, log: &(dyn Fn(String) + Sync), cancel: &AtomicBool) -> Result<Preview, String> {
    let mut json = String::new();
    for cmd in check_steps(checkout) {
        json = step(system, &cmd, &[], log, cancel)?.1;
    }
    let preview = report::parse_preview(&json)?;
    let cache = preview_cache(checkout);
    std::fs::write(&cache, &json).map_err(|e| format!("{}: {e}", cache.display()))?;
    Ok(preview)
}

/// Runs the auto-port runner. Exit 4 (some changes need help) is a normal end.
pub fn auto_update(
    system: &dyn System,
    repo: &Path,
    checkout: &Path,
    limit: u32,
    push: bool,
    log: &(dyn Fn(String) + Sync),
    cancel: &AtomicBool,
) -> Result<Ran, String> {
    let (code, _) = step(system, &run_step(repo, checkout, limit, push), &[4], log, cancel)?;
    Ok(Ran { code, runs: report::load_runs(&reports_dir(checkout))? })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system::fake::Fake;

    #[test]
    fn check_runs_the_steps_in_order_and_caches_the_preview() {
        let checkout = std::env::temp_dir().join(format!("li-updater-check-{}", std::process::id()));
        std::fs::create_dir_all(checkout.join("target/upstream")).unwrap();
        let fake = Fake::new(include_str!("../tests/fixtures/preview.json"), None);
        let preview = check(&fake, &checkout, &|_| {}, &AtomicBool::new(false)).unwrap();
        assert_eq!(preview.upstreams.len(), 2);
        let cargo = cargo();
        assert_eq!(
            *fake.ran.lock().unwrap(),
            [
                format!("sh -c {TIDY}"),
                "git fetch origin main".into(),
                "git checkout --detach origin/main".into(),
                format!("{cargo} fetch --locked"),
                format!("{cargo} xtask upstream-fetch"),
                format!("{cargo} xtask auto-port --preview --json"),
            ]
        );
        assert_eq!(std::fs::read_to_string(preview_cache(&checkout)).unwrap(), fake.stdout);
        std::fs::remove_dir_all(&checkout).unwrap();
    }

    #[test]
    fn runner_gets_the_limit_and_push_choice() {
        let cmd = run_step(Path::new("/repo"), Path::new("/co"), 50, false);
        assert_eq!(cmd.to_string(), "bash /repo/scripts/auto-port-run.sh /co --limit 50 --no-push");
        assert_eq!(cmd.dir, Path::new("/co"));
        assert!(!run_step(Path::new("/repo"), Path::new("/co"), 7, true).args.contains(&"--no-push".to_owned()));
    }
}
