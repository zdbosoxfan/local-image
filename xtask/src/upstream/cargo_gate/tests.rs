use std::path::PathBuf;

use super::super::port::{Outcome, PortMode, PortOptions, PortStatus, Verdict, port};
use super::super::test_support::{blob_less_clone, commit_all, git, temp_dir, write_file};
use super::*;

const OURS: &str = "[workspace]\nmembers = [\"crates/*\"]\n\n[workspace.package]\nversion = \"0.8.0-alpha\"\n\n\
                    [workspace.dependencies]\nimage = { version = \"0.25.0\", default-features = false }\n";
const OUR_LOCK: &str = "# ours\nversion = 4\n";

fn upstream(package: &str, deps: &str) -> String {
    format!("[workspace]\nmembers = [\"crates/*\"]\n\n[workspace.package]\n{package}\n\n[workspace.dependencies]\n{deps}\n")
}

fn help(before: &str, after: &str, ours: &str) -> Vec<String> {
    let sorted = classify(before, after, ours).unwrap();
    assert!(sorted.added.is_empty(), "{sorted:?}");
    sorted.help
}

#[test]
fn classify_drops_the_version_members_comments_and_removed_dependencies() {
    let before = upstream("version = \"1.0.0\"", "image = \"0.25\"\nold = \"1\"");
    let after = upstream("version = \"1.1.0\"  # release", "# images\nimage = \"0.25\"").replace("[\"crates/*\"]", "[\"crates/*\", \"apps/*\"]");
    assert!(help(&before, &after, OURS).is_empty());
}

#[test]
fn classify_names_a_dependency_ours_lacks_as_added() {
    let before = upstream("version = \"1.0.0\"", "image = \"0.25\"");
    let after = upstream("version = \"1.0.0\"", "image = \"0.25\"\njiff = { version = \"0.2\", default-features = false }");
    let sorted = classify(&before, &after, OURS).unwrap();
    assert_eq!((sorted.help, sorted.added), (Vec::new(), vec!["jiff".to_string()]));
}

#[test]
fn classify_names_a_bump_and_drops_what_ours_already_meets() {
    let before = upstream("version = \"1.0.0\"", "image = \"0.24\"");
    let met = upstream("version = \"1.0.0\"", "image = { version = \"^0.25\", default-features = false }");
    assert!(help(&before, &met, OURS).is_empty());
    let bump = upstream("version = \"1.0.0\"", "image = \"0.26\"");
    assert_eq!(help(&before, &bump, OURS), ["dependency bump image 0.24 -> 0.26 (ours: 0.25.0)"]);

    let png = upstream("version = \"1.0.0\"", "image = { version = \"0.24\", features = [\"png\"] }");
    assert_eq!(help(&before, &png, OURS), ["dependency image: upstream sets features = [\"png\"], ours unset"]);
    let ours_png_jpeg = OURS.replace("default-features = false", "default-features = false, features = [\"jpeg\", \"png\"]");
    assert!(help(&before, &png, &ours_png_jpeg).is_empty());
}

#[test]
fn classify_names_every_change_outside_its_rules() {
    let before = upstream("version = \"1.0.0\"\nrust-version = \"1.90\"", "image = \"0.25\"");
    let after = format!("{}\n[profile.release]\nlto = true\n", upstream("version = \"1.0.0\"\nrust-version = \"1.95\"", "image = \"0.25\""));
    assert_eq!(
        help(&before, &after, OURS),
        ["changes profile, which the manifest gate does not sort", "changes workspace.package.rust-version, which the manifest gate does not sort"]
    );
    let broken = help(&before, "[workspace", OURS);
    assert!(broken.len() == 1 && broken[0].starts_with("the upstream manifest does not parse"), "{broken:?}");
}

#[test]
fn caret_requirements_compare_by_the_versions_they_accept() {
    assert_eq!(caret_range("0.0.3"), Some(([0, 0, 3], [0, 0, 4])));
    assert_eq!(caret_range("0.0"), Some(([0, 0, 0], [0, 1, 0])));
    assert_eq!(caret_range("0.25"), Some(([0, 25, 0], [0, 26, 0])));
    assert_eq!(caret_range("^2"), Some(([2, 0, 0], [3, 0, 0])));
    for other in ["=0.13.1", "~1.2", ">=1, <2", "*", "1.x", "1.2.3.4", "1.", "+1", "", "0.8.0-alpha"] {
        assert_eq!(caret_range(other), None, "{other}");
    }
    for (ours, upstream, meets) in
        [("1", "1.0", true), ("0.25.4", "0.25.3", true), ("0.25.1", "0.25.3", false), ("0.26", "0.25", false), ("0.0", "0.0.9", false)]
    {
        assert_eq!(within(ours, upstream), meets, "{ours} within {upstream}");
    }
    assert!(within("=0.13.1", " =0.13.1"));
    assert!(!within("=0.13.1", "0.13.1"));
}

/// An upstream clone (`upstream/photocraft`) whose root manifest names `image`, with a crate we
/// have (`crates/algo`) and one we skip (`crates/raw`), and our repository holding algo's manifest.
/// Both hold a Cargo.lock, which the map skips.
struct Fixture {
    dir: PathBuf,
    clone: PathBuf,
    ours: PathBuf,
}

impl Fixture {
    fn new(name: &str) -> Self {
        let dir = temp_dir(name);
        let f = Fixture { clone: dir.join("upstream/photocraft"), ours: dir.join("ours"), dir };
        for repo in [&f.clone, &f.ours] {
            std::fs::create_dir_all(repo).unwrap();
            git(repo, &["init", "--quiet"]);
        }
        git(&f.clone, &["symbolic-ref", "refs/remotes/origin/HEAD", "refs/heads/main"]);
        write_file(&f.clone, "Cargo.toml", &upstream("version = \"1.0.0\"", "image = \"0.25\""));
        write_file(&f.clone, "Cargo.lock", "# upstream\nversion = 4\n");
        write_file(&f.clone, "crates/algo/Cargo.toml", "[package]\nname = \"photocraft-algo\"\n\n[dependencies]\nimage.workspace = true\n");
        write_file(&f.clone, "crates/raw/Cargo.toml", "[package]\nname = \"photocraft-raw\"\n");
        commit_all(&f.clone, "base");
        write_file(&f.ours, "Cargo.toml", OURS);
        write_file(&f.ours, "Cargo.lock", OUR_LOCK);
        write_file(&f.ours, "crates/pc-algo/Cargo.toml", "[package]\nname = \"photocraft-algo\"\n");
        write_file(&f.ours, "docs/PORTS.md", "# Ports\n");
        let map = "[photocraft]\nskip = [\"crates/raw/\", \"Cargo.lock\"]\n[photocraft.map]\n\"crates/algo/\" = \"crates/pc-algo/\"\n";
        write_file(&f.ours, "docs/upstream-paths.toml", map);
        write_file(&f.ours, "docs/upstream-idents.toml", "");
        commit_all(&f.ours, "base");
        f
    }

    /// Commits the upstream root manifest with `package` and `deps`, and with it a new file
    /// `crates/algo/src/<file>.rs` that ports cleanly.
    fn commit_manifest(&self, package: &str, deps: &str, file: &str) -> String {
        write_file(&self.clone, "Cargo.toml", &upstream(package, deps));
        write_file(&self.clone, &format!("crates/algo/src/{file}.rs"), &format!("fn {file}() {{}}\n"));
        commit_all(&self.clone, file)
    }

    fn verdict(&self, sha: &str, mode: PortMode) -> Verdict {
        port(&self.ours, "photocraft", sha, &self.dir.join("upstream"), mode, &PortOptions::default()).unwrap()
    }

    fn refused(&self, sha: &str) -> String {
        match self.verdict(sha, PortMode::DryRun).status() {
            PortStatus::Refused(why) => why,
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    /// Our root manifest and lock file are as committed: the port wrote neither.
    fn assert_manifests_untouched(&self) {
        for (path, text) in [("Cargo.toml", OURS), ("Cargo.lock", OUR_LOCK)] {
            assert_eq!(std::fs::read_to_string(self.ours.join(path)).unwrap(), text, "{path}");
        }
        assert_eq!(git(&self.ours, &["status", "--porcelain", "--", "Cargo.toml", "Cargo.lock"]), "");
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn port_drops_a_root_manifest_change_that_concerns_no_crate_of_ours_and_never_writes_it() {
    let f = Fixture::new("cargo-gate-drop");
    let release = f.commit_manifest("version = \"1.1.0\"", "image = \"0.25\"", "release");
    write_file(&f.clone, "crates/raw/Cargo.toml", "[package]\nname = \"photocraft-raw\"\n\n[dependencies]\nzune.workspace = true\n");
    write_file(&f.clone, "Cargo.lock", "# upstream\nversion = 4\n\n[[package]]\nname = \"zune\"\n");
    let unknown = f.commit_manifest("version = \"1.1.0\"", "image = \"^0.25.0\"\nzune = \"0.5\"", "zune");
    write_file(&f.clone, "Cargo.toml", &upstream("version = \"1.2.0\"", "image = \"^0.25.0\"\nzune = \"0.5\""));
    let only = commit_all(&f.clone, "Release 1.2.0");

    for (sha, dropped) in [(&release, &["Cargo.toml"][..]), (&unknown, &["Cargo.lock", "Cargo.toml", "crates/raw/Cargo.toml"])] {
        let verdict = f.verdict(sha, PortMode::DryRun);
        assert_eq!(verdict.status(), PortStatus::Applied, "{:?}", verdict.outcome);
        assert_eq!(verdict.plan.unwrap().dropped, dropped);
    }
    assert!(f.refused(&only).ends_with("only touches skipped paths"), "{}", f.refused(&only));
    assert_eq!(f.verdict(&unknown, PortMode::Apply).status(), PortStatus::Applied);
    assert_eq!(git(&f.ours, &["diff", "--cached", "--name-only"]), "crates/pc-algo/src/zune.rs");
    f.assert_manifests_untouched();
}

#[test]
fn port_names_a_new_dependency_of_a_crate_we_have_and_a_bump_of_one_we_have() {
    let f = Fixture::new("cargo-gate-help");
    let bump = f.commit_manifest("version = \"1.0.0\"", "image = \"0.26\"", "bump");
    let target = "[package]\nname = \"photocraft-algo\"\n\n[target.'cfg(unix)'.dependencies]\njiff.workspace = true\n";
    write_file(&f.clone, "crates/algo/Cargo.toml", target);
    let new = f.commit_manifest("version = \"1.0.0\"", "image = \"0.26\"\njiff = \"0.2\"", "dates");
    write_file(&f.clone, "crates/algo/Cargo.toml", "[package");
    let broken = f.commit_manifest("version = \"1.0.0\"", "image = \"0.26\"\njiff = \"0.2\"\nserde = \"1\"", "serde");
    blob_less_clone(&f.dir, &f.clone);

    assert!(f.refused(&bump).ends_with("\n  Cargo.toml: dependency bump image 0.25 -> 0.26 (ours: 0.25.0)"), "{}", f.refused(&bump));
    let why = f.refused(&new);
    assert!(why.contains("\n  Cargo.toml: new dependency jiff (never added automatically: add it by hand, then run cargo deny check)"), "{why}");
    assert!(!why.contains("bump"), "the bump is the earlier commit's: {why}");
    let why = f.refused(&broken);
    assert!(why.contains("\n  Cargo.toml: the member manifest crates/algo/Cargo.toml does not parse: "), "{why}");
    for sha in [&bump, &new] {
        assert!(matches!(f.verdict(sha, PortMode::Apply).status(), PortStatus::Refused(_)));
    }
    assert_eq!(git(&f.ours, &["status", "--porcelain", "--untracked-files=all"]), "");
    f.assert_manifests_untouched();
}

#[test]
fn a_port_recorded_by_hand_reads_no_manifest() {
    let f = Fixture::new("cargo-gate-record");
    write_file(&f.clone, "crates/algo/Cargo.toml", "[package]\nname = \"photocraft-algo\"\n\n[dependencies]\njiff.workspace = true\n");
    let new = f.commit_manifest("version = \"1.0.0\"", "image = \"0.25\"\njiff = \"0.2\"", "dates");
    // A blob-less clone whose remote is gone cannot read the manifest blobs.
    blob_less_clone(&f.dir, &f.clone);
    std::fs::remove_dir_all(f.dir.join("full")).unwrap();
    write_file(&f.ours, "crates/pc-algo/src/dates.rs", "fn dates() {}\n");
    commit_all(&f.ours, "dates by hand");

    let options = PortOptions { files: vec!["crates/pc-algo/src/dates.rs".into()], ..PortOptions::default() };
    let verdict = port(&f.ours, "photocraft", &new, &f.dir.join("upstream"), PortMode::Record, &options).unwrap();
    assert!(matches!(verdict.outcome, Outcome::Recorded { .. }), "{:?}", verdict.outcome);
}
