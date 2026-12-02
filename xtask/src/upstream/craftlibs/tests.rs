use std::path::{Path, PathBuf};

use super::super::test_support::{commit_all, git, temp_dir, write_file};
use super::*;

const PSD: &str = "crates/psd/src/lib.rs";
const PATCH: &str = "Keep liGM layers in layered TIFF";
const FAILURE: &str = "running 2 tests\ntest psd::keeps_ligm ... FAILED\ntest psd::reads ... ok\n";

/// craft-psd's source with the bodies of `a` and `b`; they are far enough apart to merge.
fn psd(a: &str, b: &str) -> String {
    format!("fn a() {{{a}}}\n\n\n\n\nfn b() {{{b}}}\n")
}

fn fork_dep(key: &str, package: Option<&str>, rev: &str) -> String {
    let package = package.map(|p| format!("package = \"{p}\", ")).unwrap_or_default();
    format!("{key} = {{ {package}git = \"{FORK_URL}\", rev = \"{rev}\" }}\n")
}

fn manifest(rev: &str) -> String {
    format!(
        "[workspace]\nmembers = [\"crates/*\"]\n\n[workspace.dependencies]\n{}{}{}{}serde = \"1\"\n",
        fork_dep("craft-cms", None, rev),
        fork_dep("craft-tiff", None, rev),
        fork_dep("photocraft-heif", Some("craft-heif"), rev),
        fork_dep("photocraft-psd", Some("craft-psd"), rev),
    )
}

fn lock(rev: &str) -> String {
    let fork = ["craft-cms", "craft-heif", "craft-psd", "craft-tiff"]
        .map(|name| format!("[[package]]\nname = \"{name}\"\nversion = \"0.1.0\"\nsource = \"git+{FORK_URL}?rev={rev}#{rev}\"\n\n"));
    format!(
        "version = 4\n\n{}[[package]]\nname = \"photocraft-io\"\nversion = \"0.1.0\"\n\n\
         [[package]]\nname = \"serde\"\nversion = \"1.0.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n",
        fork.concat()
    )
}

/// Upstream craft-libs, our fork of it with one patch, the fork's clone and our repository pinned
/// to the patch.
struct Fixture {
    dir: PathBuf,
    upstream: PathBuf,
    origin: PathBuf,
    fork: PathBuf,
    ours: PathBuf,
    pin: String,
}

impl Fixture {
    fn new(name: &str) -> Fixture {
        let dir = temp_dir(name);
        let [upstream, origin, fork, ours] = ["upstream", "origin.git", "fork", "ours"].map(|d| dir.join(d));
        std::fs::create_dir_all(&upstream).unwrap();
        git(&upstream, &["init", "--quiet"]);
        write_file(&upstream, PSD, &psd("", ""));
        commit_all(&upstream, "Add craft-psd");

        git(&dir, &["clone", "--quiet", &upstream.display().to_string(), "fork"]);
        for (key, value) in [("user.name", "Fixture"), ("user.email", "fixture@example.invalid"), ("commit.gpgsign", "false")] {
            git(&fork, &["config", key, value]);
        }
        git(&fork, &["remote", "rename", "origin", "upstream"]);
        git(&fork, &["switch", "--quiet", "-c", "local-image"]);
        write_file(&fork, PSD, &psd("", "keep_ligm()"));
        let pin = commit_all(&fork, PATCH);
        git(&dir, &["init", "--quiet", "--bare", "origin.git"]);
        git(&fork, &["remote", "add", "origin", &origin.display().to_string()]);
        git(&fork, &["push", "--quiet", "origin", "local-image"]);
        git(&fork, &["fetch", "--quiet", "origin"]);

        std::fs::create_dir_all(&ours).unwrap();
        git(&ours, &["init", "--quiet"]);
        for (key, value) in [("user.name", "Fixture"), ("user.email", "fixture@example.invalid"), ("commit.gpgsign", "false")] {
            git(&ours, &["config", key, value]);
        }
        write_file(&ours, ".gitignore", "target/\n");
        write_file(&ours, "Cargo.toml", &manifest(&pin));
        write_file(&ours, "Cargo.lock", &lock(&pin));
        write_file(&ours, "crates/pc-io/Cargo.toml", "[package]\nname = \"photocraft-io\"\n\n[dependencies]\nphotocraft-psd = { workspace = true }\n");
        write_file(
            &ours,
            "crates/lc-tiff/Cargo.toml",
            "[package]\nname = \"lightcraft-tiff\"\n\n[target.'cfg(unix)'.dependencies]\ncraft-tiff.workspace = true\n",
        );
        write_file(&ours, "crates/lc-codecs/Cargo.toml", "[package]\nname = \"lightcraft-codecs\"\n\n[dependencies]\nlightcraft-tiff.workspace = true\n");
        write_file(&ours, "crates/pc-algo/Cargo.toml", "[package]\nname = \"photocraft-algo\"\n\n[dependencies]\nserde.workspace = true\n");
        let base = commit_all(&ours, "base");
        git(&ours, &["update-ref", "refs/remotes/origin/main", &base]);
        Fixture { dir, upstream, origin, fork, ours, pin }
    }

    /// Commits `text` as upstream's craft-psd and fetches it into the fork's clone.
    fn upstream_commits(&self, text: &str) -> String {
        write_file(&self.upstream, PSD, text);
        let sha = commit_all(&self.upstream, "Upstream change");
        git(&self.fork, &["fetch", "--quiet", "upstream"]);
        sha
    }

    fn sync(&self, failing: Option<&Path>) -> (Result<Synced>, Vec<String>) {
        self.sync_with(failing, |_| {})
    }

    /// Runs the sync with a stand-in cargo; `failing` names the directory whose tests fail, and
    /// `during_tests` runs inside each test call with its directory. Gives the result and each
    /// cargo call as `<dir> <args>`, `<dir>` being `fork` or `ours`.
    fn sync_with(&self, failing: Option<&Path>, mut during_tests: impl FnMut(&Path)) -> (Result<Synced>, Vec<String>) {
        let mut calls = Vec::new();
        let fork_tree = self.ours.join("target/craft-libs-sync/fork");
        let mut cargo = |dir: &Path, args: &[String]| -> Result<Ran> {
            let at = if dir == fork_tree {
                "fork"
            } else if dir == self.ours {
                "ours"
            } else {
                panic!("cargo ran in {}", dir.display())
            };
            calls.push(format!("{at} {}", args.join(" ")));
            if args[0] == "update" {
                let (_, rev) = read_pins(&toml::from_str(&std::fs::read_to_string(dir.join("Cargo.toml"))?)?)?;
                write_file(dir, "Cargo.lock", &lock(&rev));
            }
            if args[0] == "test" {
                during_tests(dir);
            }
            let fails = args[0] == "test" && failing.is_some_and(|f| f == dir);
            Ok(Ran { ok: !fails, stdout: if fails { FAILURE.into() } else { String::new() } })
        };
        let result = sync(&self.ours, &self.fork, &mut cargo);
        (result, calls)
    }

    /// The fork's refs, worktrees and status.
    fn fork_state(&self) -> [String; 4] {
        [
            git(&self.fork, &["show-ref"]),
            git(&self.fork, &["worktree", "list", "--porcelain"]),
            git(&self.fork, &["status", "--porcelain", "--ignored"]),
            git(&self.origin, &["show-ref"]),
        ]
    }

    /// Our refs, what is checked out, and the status.
    fn ours_state(&self) -> [String; 3] {
        [git(&self.ours, &["show-ref"]), git(&self.ours, &["symbolic-ref", "HEAD"]), git(&self.ours, &["status", "--porcelain", "--ignored"])]
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// The `-p` packages of a recorded cargo call, sorted, after its directory and verb.
fn call(line: &str) -> (String, Vec<&str>) {
    let words: Vec<&str> = line.split_whitespace().collect();
    let mut packages: Vec<&str> = words.windows(2).filter(|w| w[0] == "-p").map(|w| w[1]).collect();
    packages.sort_unstable();
    let flags: Vec<&str> = words[1..].iter().copied().filter(|w| w.starts_with("--")).collect();
    (format!("{} {} {}", words[0], words[1], flags.join(" ")).trim_end().to_string(), packages)
}

#[test]
fn a_sync_leaves_the_auto_port_branch_of_craft_libs_alone() {
    let f = Fixture::new("craftlibs-auto-port-branch");
    let ports = "auto-port/craft-libs";
    write_file(&f.ours, "crates/pc-codecs/src/lib.rs", "ported\n");
    let port = commit_all(&f.ours, "Port craft-libs 0123456789ab: Fix codecs");
    git(&f.ours, &["branch", ports, &port]);
    git(&f.ours, &["reset", "--quiet", "--hard", "HEAD^"]);
    f.upstream_commits(&psd("fast()", ""));

    let (result, _) = f.sync(None);
    assert!(matches!(result.unwrap(), Synced::Bumped(_)));
    assert_eq!(git(&f.ours, &["rev-parse", ports]), port, "auto-port's branch keeps its port");
}

#[test]
fn a_clean_rebase_moves_every_pin_to_the_rebased_tip_on_our_branch() {
    let f = Fixture::new("craftlibs-clean");
    let onto = f.upstream_commits(&psd("fast()", ""));
    let origin = git(&f.origin, &["show-ref"]);
    let ours = f.ours_state();

    let (result, calls) = f.sync(None);
    let Synced::Bumped(bump) = result.unwrap() else { panic!("not bumped") };

    let next = git(&f.fork, &["rev-parse", NEXT]);
    assert_eq!(bump, Bump { onto: onto.clone(), old: f.pin.clone(), next: next.clone(), tag: format!("li-pin/{}", &f.pin[..12]) });
    assert_eq!(git(&f.fork, &["rev-parse", &format!("{next}^")]), onto, "the patch sits on upstream's main");
    assert_eq!(git(&f.fork, &["log", "-1", "--format=%s", &next]), PATCH);
    assert_eq!(git(&f.fork, &["rev-parse", &bump.tag]), f.pin, "the old pin is tagged");
    assert_eq!(git(&f.origin, &["show-ref"]), origin, "nothing is pushed to the fork");

    let bumped = git(&f.ours, &["show", &format!("{BRANCH}:Cargo.toml")]);
    assert_eq!(format!("{bumped}\n"), manifest(&next), "all four pins carry the rebased tip, nothing else changed");
    assert_eq!(format!("{}\n", git(&f.ours, &["show", &format!("{BRANCH}:Cargo.lock")])), lock(&next));
    assert_eq!(git(&f.ours, &["rev-parse", &format!("{BRANCH}^")]), git(&f.ours, &["rev-parse", BASE]));
    assert_eq!(f.ours_state()[1..], ours[1..], "the checkout is put back and left clean");

    let calls: Vec<_> = calls.iter().map(|c| call(c)).collect();
    let fork_crates = vec!["craft-cms", "craft-heif", "craft-psd", "craft-tiff"];
    assert_eq!(
        calls,
        [
            ("fork test --locked --tests".to_string(), fork_crates.clone()),
            ("ours update".to_string(), fork_crates),
            ("ours test --locked --tests".to_string(), vec!["lightcraft-codecs", "lightcraft-tiff", "photocraft-io"]),
        ]
    );
    assert!(!f.ours.join("target/craft-libs-sync").exists());
    assert_eq!(git(&f.fork, &["worktree", "list", "--porcelain"]).lines().filter(|l| l.starts_with("worktree ")).count(), 1);
}

#[test]
fn a_conflicting_rebase_aborts_and_leaves_fork_and_manifest_untouched() {
    let f = Fixture::new("craftlibs-conflict");
    f.upstream_commits(&psd("", "upstream()"));
    let (fork, ours) = (f.fork_state(), f.ours_state());

    let (result, calls) = f.sync(None);

    assert_eq!(result.unwrap(), Synced::NeedsHelp(format!("fork patch \"{PATCH}\" conflicts in {PSD}")));
    assert_eq!(f.fork_state(), fork, "no tag, branch or worktree is left in the fork");
    assert_eq!(f.ours_state(), ours);
    assert_eq!(git(&f.ours, &["show", "HEAD:Cargo.toml"]) + "\n", manifest(&f.pin));
    assert!(calls.is_empty(), "{calls:?}");
    assert!(!f.ours.join("target/craft-libs-sync").exists());
}

#[test]
fn failing_fork_tests_stop_before_any_ref_moves() {
    let f = Fixture::new("craftlibs-fork-tests");
    f.upstream_commits(&psd("fast()", ""));
    let (fork, ours) = (f.fork_state(), f.ours_state());

    let (result, calls) = f.sync(Some(&f.ours.join("target/craft-libs-sync/fork")));

    assert_eq!(result.unwrap(), Synced::NeedsHelp("the fork's tests fail after the rebase: psd::keeps_ligm failed".into()));
    assert_eq!((f.fork_state(), f.ours_state()), (fork, ours));
    assert_eq!(calls.len(), 1, "{calls:?}");
}

#[test]
fn failing_tests_of_ours_leave_no_branch_and_restore_the_checkout() {
    let f = Fixture::new("craftlibs-our-tests");
    f.upstream_commits(&psd("fast()", ""));
    let ours = f.ours_state();

    let (result, _) = f.sync(Some(&f.ours));

    let next = git(&f.fork, &["rev-parse", NEXT]);
    let tag = format!("li-pin/{}", &f.pin[..12]);
    assert_eq!(
        result.unwrap(),
        Synced::NeedsHelp(format!(
            "our tests fail with the pins at {}: psd::keeps_ligm failed (the fork's {NEXT} and tag {tag} are set; a rerun reuses them)",
            &next[..12]
        ))
    );
    assert_eq!(f.ours_state(), ours, "no {BRANCH}, the same checkout, a clean tree");
    assert_eq!(std::fs::read_to_string(f.ours.join("Cargo.toml")).unwrap(), manifest(&f.pin));
}

/// Adds a line to a tracked file of ours that the sync never writes.
fn edit_ours(ours: &Path) {
    let path = ours.join("crates/pc-algo/Cargo.toml");
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(path, text + "# edited\n").unwrap();
}

#[test]
fn an_edit_made_while_our_tests_run_is_kept_out_of_the_bump_and_survives() {
    let f = Fixture::new("craftlibs-edit-ours");
    f.upstream_commits(&psd("fast()", ""));
    let checked_out = git(&f.ours, &["symbolic-ref", "HEAD"]);

    let (result, _) = f.sync_with(None, |dir| {
        if dir == f.ours {
            edit_ours(&f.ours);
        }
    });

    assert!(matches!(result.unwrap(), Synced::Bumped(_)));
    assert_eq!(git(&f.ours, &["symbolic-ref", "HEAD"]), checked_out);
    assert_eq!(git(&f.ours, &["status", "--porcelain"]), "M crates/pc-algo/Cargo.toml");
    assert!(!git(&f.ours, &["show", &format!("{BRANCH}:crates/pc-algo/Cargo.toml")]).contains("# edited"));
}

#[test]
fn an_edit_made_while_the_fork_tests_run_stops_the_sync_before_our_checkout_moves() {
    let f = Fixture::new("craftlibs-edit-early");
    f.upstream_commits(&psd("fast()", ""));
    let checked_out = git(&f.ours, &["symbolic-ref", "HEAD"]);

    let (result, calls) = f.sync_with(None, |dir| {
        if dir != f.ours {
            edit_ours(&f.ours);
        }
    });

    assert!(result.unwrap_err().to_string().starts_with("the working tree has changes"));
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(git(&f.ours, &["symbolic-ref", "HEAD"]), checked_out);
    assert_eq!(git(&f.ours, &["status", "--porcelain"]), "M crates/pc-algo/Cargo.toml");
}

#[test]
fn a_pin_that_contains_upstream_main_is_up_to_date() {
    let f = Fixture::new("craftlibs-current");
    let (fork, ours) = (f.fork_state(), f.ours_state());

    let (result, calls) = f.sync(None);

    assert_eq!(result.unwrap(), Synced::UpToDate { pin: f.pin.clone() });
    assert_eq!((f.fork_state(), f.ours_state()), (fork, ours));
    assert!(calls.is_empty());
}

#[test]
fn a_pin_off_the_fork_branch_is_refused() {
    let f = Fixture::new("craftlibs-off-branch");
    f.upstream_commits(&psd("fast()", ""));
    git(&f.fork, &["update-ref", "refs/remotes/origin/local-image", &format!("{}^", f.pin)]);
    let (result, calls) = f.sync(None);
    assert_eq!(result.unwrap_err().to_string(), format!("the pin {} is not on {PATCHES} in {}", f.pin, f.fork.display()));
    assert!(calls.is_empty());
}

#[test]
fn a_dirty_tree_is_refused_before_the_fork_is_read() {
    let f = Fixture::new("craftlibs-dirty");
    write_file(&f.ours, "Cargo.toml", "edited\n");
    let (result, calls) = f.sync(None);
    assert!(result.unwrap_err().to_string().starts_with("the working tree has changes"));
    assert!(calls.is_empty());
}

#[test]
fn the_root_manifest_pins_every_craft_libs_crate_to_one_rev() {
    let (pins, rev) = read_pins(&toml::from_str(include_str!("../../../../Cargo.toml")).unwrap()).unwrap();
    assert!(is_full_sha(&rev));
    let packages: BTreeSet<&str> = pins.iter().map(|p| p.package.as_str()).collect();
    assert!(packages.is_superset(&BTreeSet::from(["craft-cms", "craft-heif", "craft-psd", "craft-tiff"])), "{packages:?}");
}

#[test]
fn our_tests_cover_the_dependants_the_design_names() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let manifest: Table = toml::from_str(include_str!("../../../../Cargo.toml")).unwrap();
    let (pins, _) = read_pins(&manifest).unwrap();
    let users = dependants(root, &manifest, &pins).unwrap();
    let named = BTreeSet::from(["photocraft-io", "lightcraft-tiff", "photocraft-cms", "lightcraft-codecs"].map(String::from));
    assert!(users.is_superset(&named), "{users:?}");
}

#[test]
fn pins_on_two_revs_or_a_branch_are_refused() {
    let (a, b) = ("a".repeat(40), "b".repeat(40));
    let two = format!("[workspace.dependencies]\n{}{}", fork_dep("craft-cms", None, &a), fork_dep("craft-tiff", None, &b));
    let err = read_pins(&toml::from_str(&two).unwrap()).unwrap_err().to_string();
    assert_eq!(err, format!("the craft-libs pins disagree ({a}, {b}); move them to one rev first"));
    let branch = format!("[workspace.dependencies]\ncraft-cms = {{ git = \"{FORK_URL}\", branch = \"local-image\" }}\n");
    assert!(read_pins(&toml::from_str(&branch).unwrap()).unwrap_err().to_string().contains("without a full `rev`"));
}

#[test]
fn only_fork_lines_move_to_the_new_rev() {
    let (old, new) = ("a".repeat(40), "b".repeat(40));
    let other = format!("other = {{ git = \"https://example.invalid/other\", rev = \"{old}\" }}\n");
    let text = format!("{}{other}", fork_dep("craft-cms", None, &old));
    assert_eq!(moved_pins(&text, &old, &new), format!("{}{other}", fork_dep("craft-cms", None, &new)));
}

#[test]
fn a_lock_change_beyond_the_fork_crates_needs_help() {
    let (old, new) = ("a".repeat(40), "b".repeat(40));
    assert_eq!(lock_change(&lock(&old), &lock(&new), &new).unwrap(), None);

    let added = lock(&new) + "\n[[package]]\nname = \"zstd\"\nversion = \"0.13.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n";
    assert_eq!(
        lock_change(&lock(&old), &added, &new).unwrap().unwrap(),
        "the pin bump changes Cargo.lock outside the fork's crates: zstd 0.13.0 registry+https://github.com/rust-lang/crates.io-index"
    );

    let one_left = lock(&new).replacen(&format!("rev={new}#{new}"), &format!("rev={old}#{old}"), 1);
    assert_eq!(lock_change(&lock(&old), &one_left, &new).unwrap().unwrap(), "cargo update left craft-cms 0.1.0 off bbbbbbbbbbbb");
}
