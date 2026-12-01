use std::path::{Path, PathBuf};
use std::process::Command;

use super::super::port::{Outcome, PortMode, PortOptions, port};
use super::super::test_support::{git, temp_dir};
use super::*;

/// An upstream clone whose `a.rs` holds `alpha`, `beta`, `gamma` and `epsilon`, and our
/// repository holding our own version of `a.rs` at its mapped path.
struct SplitFixture {
    dir: PathBuf,
    clone: PathBuf,
    ours: PathBuf,
}

const PORTS_INTRO: &str = "# Ports\n\nIntro.\n";
const A: &str = "crates/algo/src/a.rs";
const X: &str = "crates/algo/src/a/x.rs";
const OURS: &str = "crates/pc-algo/src/a.rs";

/// A function of eight distinct lets that returns their sum.
fn function(name: &str) -> String {
    let lets: String = (1..=8).map(|i| format!("    let {name}{i} = {i};\n")).collect();
    let sum: Vec<String> = (1..=8).map(|i| format!("{name}{i}")).collect();
    format!("fn {name}() -> u32 {{\n{lets}    {}\n}}\n", sum.join(" + "))
}

fn functions(names: &[&str]) -> String {
    names.iter().map(|n| function(n)).collect::<Vec<_>>().join("\n")
}

/// The upstream's `a.rs` before the split.
fn upstream_a() -> String {
    functions(&["alpha", "beta", "gamma", "epsilon"])
}

/// Our `a.rs`: functions of our own around the upstream's, and no `epsilon`.
fn ours_a() -> String {
    functions(&["ours_only", "alpha", "beta", "gamma", "ours_tail"])
}

impl SplitFixture {
    fn new(name: &str, ours_a: &str) -> Self {
        let dir = temp_dir(name);
        let (clone, ours) = (dir.join("upstream/photocraft"), dir.join("ours"));
        let f = SplitFixture { dir, clone, ours };
        for repo in [&f.clone, &f.ours] {
            std::fs::create_dir_all(repo).unwrap();
            git(repo, &["init", "--quiet"]);
        }
        git(&f.clone, &["symbolic-ref", "refs/remotes/origin/HEAD", "refs/heads/main"]);
        f.write(&f.clone, A, &upstream_a());
        f.commit_upstream("base");
        f.write(&f.ours, OURS, ours_a);
        f.write(&f.ours, "docs/PORTS.md", PORTS_INTRO);
        f.write(&f.ours, "docs/upstream-paths.toml", "[photocraft.map]\n\"crates/algo/\" = \"crates/pc-algo/\"\n");
        git(&f.ours, &["add", "-A"]);
        git(&f.ours, &["commit", "--quiet", "-m", "base"]);
        f
    }

    /// Splits `beta`, `gamma` and `epsilon` out of `a.rs` into `a/x.rs`.
    fn split(&self) {
        self.write(&self.clone, A, &format!("mod x;\n\n{}", function("alpha")));
        self.write(&self.clone, X, &format!("use super::*;\n\n{}", functions(&["beta", "gamma", "epsilon"])));
        self.commit_upstream("refactor: split a.rs");
    }

    /// Splits `beta` into `a/x.rs` and `gamma` and `epsilon` into `a/y.rs`, then edits one line
    /// in each; returns the edit's commit.
    fn edit_two_split_files(&self) -> String {
        let y = "crates/algo/src/a/y.rs";
        self.write(&self.clone, A, &format!("mod x;\nmod y;\n\n{}", function("alpha")));
        self.write(&self.clone, X, &format!("use super::*;\n\n{}", function("beta")));
        self.write(&self.clone, y, &format!("use super::*;\n\n{}", functions(&["gamma", "epsilon"])));
        self.commit_upstream("refactor: split a.rs in two");
        self.write(&self.clone, X, &self.upstream(X).replace("let beta2 = 2;", "let beta2 = 20;"));
        self.write(&self.clone, y, &self.upstream(y).replace("let gamma7 = 7;", "let gamma7 = 70;"));
        self.commit_upstream("fix: beta2 and gamma7")
    }

    fn write(&self, repo: &Path, path: &str, text: &str) {
        let path = repo.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    /// Replaces the upstream clone with a blob-less clone of it.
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

    fn upstream(&self, path: &str) -> String {
        std::fs::read_to_string(self.clone.join(path)).unwrap()
    }

    fn commit_upstream(&self, message: &str) -> String {
        git(&self.clone, &["add", "-A"]);
        git(&self.clone, &["commit", "--quiet", "-m", message]);
        git(&self.clone, &["rev-parse", "HEAD"])
    }

    fn port(&self, sha: &str, mode: PortMode) -> Outcome {
        port(&self.ours, "photocraft", sha, &self.dir.join("upstream"), mode, &PortOptions::default()).unwrap().outcome
    }

    fn staged(&self, path: &str) -> String {
        git(&self.ours, &["show", &format!(":{path}")])
    }

    /// The refusal `port` gives `sha`, after checking it wrote nothing.
    fn refused(&self, sha: &str) -> String {
        let Outcome::Refused(why) = self.port(sha, PortMode::Apply) else { panic!("expected a refusal") };
        assert_eq!(git(&self.ours, &["status", "--porcelain", "--untracked-files=all"]), "");
        why
    }
}

impl Drop for SplitFixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn port_places_an_edit_to_a_split_file_in_the_function_of_our_whole_file() {
    let f = SplitFixture::new("split-edit", &ours_a());
    f.split();
    f.write(&f.clone, X, &f.upstream(X).replace("let beta4 = 4;", "let beta4 = 40;"));
    let sha = f.commit_upstream("fix(beta): beta4");

    let verdict = port(&f.ours, "photocraft", &sha, &f.dir.join("upstream"), PortMode::Apply, &PortOptions::default()).unwrap();
    assert!(matches!(verdict.outcome, Outcome::Applied { .. }), "{:?}", verdict.outcome);
    assert_eq!(verdict.found(), [format!("M {X} -> {OURS} (split upstream: each hunk placed where its context occurs once in ours)")]);
    assert_eq!(f.staged(OURS), ours_a().replace("let beta4 = 4;", "let beta4 = 40;").trim_end());
    assert!(std::fs::read_to_string(f.ours.join("docs/PORTS.md")).unwrap().contains(&format!("| `{OURS}` |")));
}

#[test]
fn port_places_two_split_files_of_one_commit_in_one_file_of_ours() {
    let f = SplitFixture::new("split-two-files", &ours_a());
    let sha = f.edit_two_split_files();

    assert!(matches!(f.port(&sha, PortMode::DryRun), Outcome::Checked { failed: None, .. }));
    let Outcome::Applied { row, .. } = f.port(&sha, PortMode::Apply) else { panic!("expected the port to apply") };
    assert_eq!(row.matches(OURS).count(), 1, "{row}");
    assert_eq!(f.staged(OURS), ours_a().replace("let beta2 = 2;", "let beta2 = 20;").replace("let gamma7 = 7;", "let gamma7 = 70;").trim_end());
}

#[test]
fn port_places_an_edit_to_a_split_file_in_a_blob_less_clone_leaving_older_blobs_on_the_remote() {
    let f = SplitFixture::new("split-blob-less", &ours_a());
    f.write(&f.clone, A, &upstream_a().replace("let alpha1 = 1;", "let alpha1 = 10;"));
    f.commit_upstream("alpha: a change undone later");
    let old = git(&f.clone, &["rev-parse", &format!("HEAD:{A}")]);
    f.write(&f.clone, A, &upstream_a());
    f.commit_upstream("alpha: undo it");
    f.split();
    f.write(&f.clone, X, &f.upstream(X).replace("let beta4 = 4;", "let beta4 = 40;"));
    let sha = f.commit_upstream("fix(beta): beta4");
    f.blob_less();

    let outcome = f.port(&sha, PortMode::Apply);
    assert!(matches!(outcome, Outcome::Applied { .. }), "{outcome:?}");
    assert_eq!(f.staged(OURS), ours_a().replace("let beta4 = 4;", "let beta4 = 40;").trim_end());
    // The history before the split says nothing about the change, so its blobs stay on the remote.
    assert!(!f.has_blob(&old));
}

#[test]
fn port_record_names_our_file_for_a_split_file_ported_by_hand() {
    let f = SplitFixture::new("split-record-by-hand", &ours_a());
    f.split();
    f.write(&f.clone, X, &f.upstream(X).replace("let beta4 = 4;", "let beta4 = 40;"));
    let sha = f.commit_upstream("fix(beta): beta4");
    f.write(&f.ours, OURS, &ours_a().replace("let beta4 = 4;", "let beta4 = 40;"));
    git(&f.ours, &["commit", "--quiet", "-am", "port by hand"]);

    let Outcome::Recorded { row } = f.port(&sha, PortMode::Record) else { panic!("expected a record") };
    assert!(row.contains(&format!("| `{OURS}` |")), "{row}");
}

#[test]
fn port_record_names_our_file_once_for_two_split_files_ported_by_hand() {
    let f = SplitFixture::new("split-record-two", &ours_a());
    let sha = f.edit_two_split_files();
    f.write(&f.ours, OURS, &ours_a().replace("let beta2 = 2;", "let beta2 = 20;").replace("let gamma7 = 7;", "let gamma7 = 70;"));
    git(&f.ours, &["commit", "--quiet", "-am", "port by hand"]);

    let Outcome::Recorded { row } = f.port(&sha, PortMode::Record) else { panic!("expected a record") };
    assert!(row.contains(&format!("| `{OURS}` |")), "{row}");
    assert!(std::fs::read_to_string(f.ours.join("docs/PORTS.md")).unwrap().contains(&row));
    assert_eq!(git(&f.ours, &["diff", "--name-only", "HEAD"]), "docs/PORTS.md");
}

#[test]
fn port_record_names_the_mapped_path_of_a_file_the_upstream_did_not_split() {
    let f = SplitFixture::new("split-record-not-split", &ours_a());
    let n = "crates/algo/src/n.rs";
    f.write(&f.clone, n, &function("eta"));
    f.commit_upstream("feat: eta");
    f.write(&f.clone, n, &function("eta").replace("let eta4 = 4;", "let eta4 = 40;"));
    let sha = f.commit_upstream("fix(eta): eta4");

    let Outcome::Recorded { row } = f.port(&sha, PortMode::Record) else { panic!("expected a record") };
    assert!(row.contains("| `crates/pc-algo/src/n.rs` |"), "{row}");
}

#[test]
fn port_places_an_addition_by_the_one_side_of_its_context_we_have() {
    let f = SplitFixture::new("split-addition", &ours_a());
    f.split();
    let gamma = function("gamma");
    f.write(&f.clone, X, &f.upstream(X).replace(&gamma, &format!("{gamma}\n{}", function("delta"))));
    let sha = f.commit_upstream("feat: delta");

    let outcome = f.port(&sha, PortMode::Apply);
    assert!(matches!(outcome, Outcome::Applied { .. }), "{outcome:?}");
    assert_eq!(f.staged(OURS), ours_a().replace(&gamma, &format!("{gamma}\n{}", function("delta"))).trim_end());
}

#[test]
fn port_refuses_a_split_hunk_whose_context_occurs_twice_in_ours() {
    let beta = function("beta");
    let twice = ours_a().replace(&beta, &format!("#[cfg(feature = \"fast\")]\n{beta}\n#[cfg(not(feature = \"fast\"))]\n{beta}"));
    let f = SplitFixture::new("split-twice", &twice);
    f.split();
    f.write(&f.clone, X, &f.upstream(X).replace("let beta4 = 4;", "let beta4 = 40;"));
    let sha = f.commit_upstream("fix(beta): beta4");

    let why = f.refused(&sha);
    assert!(
        why.contains(&format!("{X}: we have no crates/pc-algo/src/a/x.rs; split: {X} hunk 1 not placed in our {OURS}: its context occurs 2 times")),
        "{why}"
    );
}

#[test]
fn port_refuses_a_split_hunk_on_the_split_files_use_lines() {
    let f = SplitFixture::new("split-header", &ours_a());
    f.split();
    f.write(&f.clone, X, &f.upstream(X).replace("use super::*;\n", "use super::*;\nuse std::fmt;\n"));
    let sha = f.commit_upstream("chore: import fmt");

    let why = f.refused(&sha);
    assert!(why.contains(&format!("split: {X} hunk 1 not placed in our {OURS}: it changes only the split file's own `use` and `mod` lines")), "{why}");
}

#[test]
fn port_refuses_a_split_file_and_its_donor_changed_in_one_commit() {
    let f = SplitFixture::new("split-and-donor", &ours_a());
    f.split();
    f.write(&f.clone, A, &f.upstream(A).replace("let alpha4 = 4;", "let alpha4 = 40;"));
    f.write(&f.clone, X, &f.upstream(X).replace("let beta4 = 4;", "let beta4 = 40;"));
    let sha = f.commit_upstream("fix: alpha4 and beta4");

    let why = f.refused(&sha);
    assert!(why.contains(&format!("{A} and {X} both land on our {OURS}")), "{why}");
}

#[test]
fn port_refuses_split_hunks_that_overlap_in_ours() {
    let f = SplitFixture::new("split-overlap", &ours_a());
    // Upstream, `epsilon` sits between `beta` and `gamma`, which are neighbours in ours.
    f.write(&f.clone, A, &format!("mod x;\n\n{}", function("alpha")));
    f.write(&f.clone, X, &format!("use super::*;\n\n{}", functions(&["beta", "epsilon", "gamma"])));
    f.commit_upstream("refactor: split a.rs");
    f.write(&f.clone, X, &f.upstream(X).replace("let beta8 = 8;", "let beta8 = 80;").replace("let gamma1 = 1;", "let gamma1 = 10;"));
    let sha = f.commit_upstream("fix: beta8 and gamma1");

    let why = f.refused(&sha);
    assert!(why.contains(&format!("{X}: split: two hunks overlap at line")), "{why}");
}

#[test]
fn port_refuses_a_split_file_with_two_donors() {
    let f = SplitFixture::new("split-two-donors", &ours_a());
    f.write(&f.clone, "crates/algo/src/b.rs", &function("beta"));
    f.commit_upstream("b.rs repeats beta");
    f.write(&f.clone, A, &format!("mod x;\n\n{}", functions(&["alpha", "gamma", "epsilon"])));
    f.write(&f.clone, "crates/algo/src/b.rs", "pub use crate::a::x::beta;\n");
    f.write(&f.clone, X, &format!("use super::*;\n\n{}", function("beta")));
    f.commit_upstream("refactor: one beta");
    f.write(&f.clone, X, &f.upstream(X).replace("let beta4 = 4;", "let beta4 = 40;"));
    let sha = f.commit_upstream("fix(beta): beta4");

    let why = f.refused(&sha);
    assert!(why.contains(&format!("upstream split {X} from more than one file in")), "{why}");
    assert!(why.contains(&format!("{A}, crates/algo/src/b.rs")), "{why}");
}

#[test]
fn port_refuses_an_edit_to_a_copy_of_a_split_file() {
    let f = SplitFixture::new("split-copy", &ours_a());
    f.split();
    let z = "crates/algo/src/a/z.rs";
    f.write(&f.clone, z, &f.upstream(X));
    f.commit_upstream("z.rs starts as a copy of x.rs");
    f.write(&f.clone, z, &f.upstream(X).replace("let beta4 = 4;", "let beta4 = 40;"));
    let sha = f.commit_upstream("fix(z): beta4");

    let why = f.refused(&sha);
    assert!(why.contains(&format!("{z}: we have no crates/pc-algo/src/a/z.rs; upstream copied it from {X} in")), "{why}");
}

#[test]
fn land_rests_a_pure_addition_on_one_unique_side_only() {
    let hunk = |lines: &[(u8, &str)]| Hunk { label: String::new(), lines: lines.iter().map(|(p, l)| (*p, format!("{l}\n").into_bytes())).collect() };
    let addition = hunk(&[(b' ', "a"), (b' ', "b"), (b' ', "c"), (b'+', "new"), (b' ', "x"), (b' ', "y"), (b' ', "z")]);
    let land_in = |ours: &[&str], hunk: Hunk| {
        let ours: Vec<String> = ours.iter().map(|l| format!("{l}\n")).collect();
        land(&ours.iter().map(|l| l.as_bytes()).collect::<Vec<_>>(), hunk)
    };

    let lines = |landed: Landed| -> (usize, Vec<String>) {
        (landed.at, landed.hunk.lines.iter().map(|(p, l)| format!("{}{}", *p as char, String::from_utf8_lossy(l).trim_end())).collect())
    };
    let before = land_in(&["q", "a", "b", "c", "mine", "z"], addition.clone()).unwrap();
    assert_eq!(lines(before), (1, vec![" a".into(), " b".into(), " c".into(), "+new".into(), " mine".into(), " z".into()]));
    let after = land_in(&["p", "q", "r", "mine", "x", "y", "z"], addition.clone()).unwrap();
    assert_eq!(lines(after), (1, vec![" q".into(), " r".into(), " mine".into(), "+new".into(), " x".into(), " y".into(), " z".into()]));
    assert!(land_in(&["a", "b", "c", "mine", "x", "y", "z"], addition.clone()).unwrap_err().contains("sit apart"));
    let short = hunk(&[(b' ', "b"), (b' ', "c"), (b'+', "new"), (b' ', "x")]);
    assert!(land_in(&["a", "b", "c", "mine"], short).unwrap_err().contains("neither side"));
    let replace = hunk(&[(b' ', "a"), (b' ', "b"), (b'-', "c"), (b'+', "new"), (b' ', "x")]);
    assert_eq!(land_in(&["a", "b", "c", "mine", "x"], replace).unwrap_err(), "its context occurs 0 times");
}
