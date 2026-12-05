//! Explicit portable smoke lane. Full tests remain a separate, unfiltered gate.
//!
//! The lane has three parts so CI can run each only where it pays: `core` on every pull request,
//! `updates` (which compiles both UI crates and the AI stack) as a parallel job when those crates
//! change, and `upstream` (git-fixture tests of the updater tooling) when the tooling changes.
//! With no arguments every part runs, so a local `cargo xtask test-fast` covers the whole lane.
use std::process::Command;

use anyhow::{Result, bail};

const CORE: &[&str] = &[
    "lightcraft-geom",
    "photocraft-geom",
    "li-color",
    "photocraft-color",
    "lightcraft-meta",
    "lightcraft-catalog",
    "photocraft-doc",
    "photocraft-format",
    "xtask",
];

const PARTS: &[&str] = &["core", "updates", "upstream"];

/// The xtask test-module prefix of the upstream tooling tests that the `upstream` part owns.
const UPSTREAM_TESTS: &str = "upstream::";

pub fn fast(args: &[String]) -> Result<()> {
    let parts: Vec<&str> = if args.is_empty() { PARTS.to_vec() } else { args.iter().map(String::as_str).collect() };
    if let Some(unknown) = parts.iter().find(|part| !PARTS.contains(part)) {
        bail!("unknown test-fast part `{unknown}`: expected any of {}", PARTS.join(", "));
    }
    let start = std::time::Instant::now();
    for part in PARTS.iter().filter(|part| parts.contains(part)) {
        for (what, mut command) in commands(part) {
            crate::run(what, &mut command)?;
        }
    }
    println!("fast lane ({}) passed in {:.1}s (including incremental compilation)", parts.join(", "), start.elapsed().as_secs_f64());
    Ok(())
}

fn commands(part: &str) -> Vec<(&'static str, Command)> {
    match part {
        "core" => {
            let mut core = command();
            for package in CORE {
                core.args(["-p", package]);
            }
            core.args(["--", "--skip", UPSTREAM_TESTS]);
            // The develop render goldens assert only on x86_64 Linux, so this lane is where they run.
            let mut goldens = command();
            goldens.args(["--lib", "-p", "lightcraft-pipeline", "--", "--exact", "tests_toolset::old_settings_load_and_match_detail_goldens"]);
            vec![("fast: portable core suites", core), ("fast: develop render goldens", goldens)]
        }
        "updates" => {
            let mut updates = command();
            updates.args([
                "--lib",
                "-p",
                "photocraft-ui-egui",
                "-p",
                "lightcraft-ui-egui",
                "-p",
                "li-ai",
                "--",
                "updates_ui::tests::release_",
                "updates::tests::release_",
                "tests_updates::release_",
            ]);
            vec![("fast: release service and UI interactions", updates)]
        }
        "upstream" => {
            let mut upstream = command();
            upstream.args(["-p", "xtask", "--", UPSTREAM_TESTS]);
            vec![("fast: upstream tooling", upstream)]
        }
        _ => unreachable!("parts are validated against PARTS"),
    }
}

fn command() -> Command {
    let mut command = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()));
    command.current_dir(crate::root()).args(["test", "--offline", "--locked"]);
    command
}

#[cfg(test)]
mod tests {
    #[test]
    fn portable_core_packages_exist_in_the_workspace() {
        let packages = crate::attributions::member_manifests(&crate::root());
        for package in super::CORE {
            assert!(packages.contains_key(*package), "portable core lane refers to missing package {package}");
        }
    }

    #[test]
    fn release_fast_lane_is_offline_and_has_no_failure_allowlist() {
        let command = super::command();
        let args: Vec<_> = command.get_args().collect();
        assert_eq!(args, ["test", "--offline", "--locked"]);
        for name in super::CORE {
            assert!(!name.contains("gpu"));
        }
        assert!(command.get_envs().next().is_none(), "inherit the owner's build concurrency");
        assert!(super::fast(&["nightly".into()]).is_err(), "an unknown part must fail before any test runs");
    }

    /// The fuzz crates are standalone workspaces, so the root lockfile, `--locked` and Dependabot
    /// do not reach them: each needs its own tracked lockfile that the nightly fuzz job enforces.
    #[test]
    fn fuzz_crates_build_from_tracked_lockfiles() {
        let root = crate::root();
        let read = |path: &str| std::fs::read_to_string(root.join(path)).unwrap_or_else(|e| panic!("{path}: {e}"));
        let nightly = read(".github/workflows/nightly.yml");
        let dependabot = read(".github/dependabot.yml");
        assert!(nightly.contains("cargo +nightly fetch --locked --manifest-path fuzz/Cargo.toml"), "the nightly fuzz job must fetch with --locked");
        let mut fuzz_dirs: Vec<_> = std::fs::read_dir(root.join("crates"))
            .unwrap()
            .map(|entry| entry.unwrap().path().join("fuzz"))
            .filter(|dir| dir.join("Cargo.toml").is_file())
            .collect();
        fuzz_dirs.sort();
        assert!(!fuzz_dirs.is_empty());
        for dir in fuzz_dirs {
            let rel = dir.strip_prefix(&root).unwrap().display().to_string();
            assert!(dir.join("Cargo.lock").is_file(), "{rel}/Cargo.lock is missing");
            let ignored = std::fs::read_to_string(dir.join(".gitignore")).unwrap_or_default();
            assert!(!ignored.lines().any(|line| line.trim() == "Cargo.lock"), "{rel}/.gitignore hides its lockfile");
            assert!(dependabot.contains(&format!("- /{rel}\n")), "dependabot.yml does not watch /{rel}");
        }
    }
}
