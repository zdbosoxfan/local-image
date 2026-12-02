//! Explicit portable smoke lane. Full tests remain a separate, unfiltered gate.
use std::process::Command;

use anyhow::Result;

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

pub fn fast() -> Result<()> {
    let start = std::time::Instant::now();
    let mut core = command();
    for package in CORE {
        core.args(["-p", package]);
    }
    crate::run("fast: portable core suites", &mut core)?;
    let mut ui = command();
    ui.args([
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
    crate::run("fast: release service and UI interactions", &mut ui)?;
    // The develop render goldens assert only on x86_64 Linux, so this lane is where they run.
    let mut goldens = command();
    goldens.args(["--lib", "-p", "lightcraft-pipeline", "--", "--exact", "tests_toolset::old_settings_load_and_match_detail_goldens"]);
    crate::run("fast: develop render goldens", &mut goldens)?;
    println!("fast lane passed in {:.1}s (including incremental compilation)", start.elapsed().as_secs_f64());
    Ok(())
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
