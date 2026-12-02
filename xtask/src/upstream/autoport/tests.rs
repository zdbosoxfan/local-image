use std::panic::{AssertUnwindSafe, catch_unwind};

use super::super::test_support::{commit_all, git, temp_dir, write_file};
use super::*;

/// The package whose tests fail while our file holds `BREAK`, and the test that fails.
/// photocraft-color also reads blur.rs.
const BREAKS: [(&str, &str, &str); 3] = [
    ("photocraft-algo", "crates/pc-algo/src/sharpen.rs", "sharpen_keeps_edges"),
    ("photocraft-color", "crates/pc-color/src/curve.rs", "curve_rises"),
    ("photocraft-color", "crates/pc-algo/src/blur.rs", "blur_feeds_curve"),
];

/// Stands in for cargo, failing as `BREAKS` says, with the output cargo would print.
#[derive(Default)]
struct FakeChecks {
    /// The package sets tested, in order.
    runs: Vec<BTreeSet<String>>,
    /// Dies at the first test run, as a killed process would.
    die: bool,
    /// A broken package fails to build rather than failing its test.
    build_error: bool,
}

impl Checks for FakeChecks {
    fn test(&mut self, root: &Path, packages: &BTreeSet<String>) -> Result<Option<String>> {
        if self.die {
            panic!("killed during the batch test");
        }
        self.runs.push(packages.clone());
        for (package, file, test) in BREAKS {
            if packages.contains(package) && std::fs::read_to_string(root.join(file))?.contains("BREAK") {
                let (stdout, stderr) = if self.build_error {
                    (String::new(), format!("error[E0425]: cannot find value `x`\nerror: could not compile `{package}` (lib test) due to 1 previous error\n"))
                } else {
                    (format!("test {test} ... FAILED\n"), format!("error: test failed, to rerun pass `-p {package} --lib`\n"))
                };
                return Ok(Some(first_failure(&stdout, &stderr)));
            }
        }
        Ok(None)
    }

    fn fmt(&mut self, _: &Path, _: &[&str]) -> Result<Option<String>> {
        Ok(None)
    }

    /// Writes PORTS.md's line count, so a test can see the derived file went into the port.
    fn attributions(&mut self, root: &Path) -> Result<()> {
        let rows = std::fs::read_to_string(root.join("docs/PORTS.md"))?.lines().count();
        std::fs::write(root.join("assets/attributions.txt"), format!("{rows}\n"))?;
        Ok(())
    }
}

/// 20 lines `<prefix> <n>`, with `changes` replacing some.
fn lines(prefix: &str, changes: &[(usize, &str)]) -> String {
    (1..=20).map(|i| changes.iter().find(|(n, _)| *n == i).map_or(format!("{prefix} {i}\n"), |(_, l)| format!("{l}\n"))).collect()
}

const TONE: &str = "fn lift() {\n    a1\n    a2\n    a3\n    a4\n    a5\n    a6\n    a7\n    a8\n    a9\n    a10\n}\n";
/// Two methods of one `impl` block.
const METHODS: &str =
    "impl Tone {\n    fn a() {\n        a1\n        a2\n        a3\n    }\n\n    fn b() {\n        b1\n        b2\n        b3\n        b4\n    }\n}\n";
const BRANCH: &str = "auto-port/photocraft";

/// Upstream PhotoCraft (`upstream/photocraft`) with blur.rs, sharpen.rs and curve.rs, and our
/// repository (`ours`) holding them at their mapped paths, our blur.rs with a local change on line 10,
/// reviewed up to the upstream's first commit, with `origin/main` at our head.
struct Fixture {
    dir: PathBuf,
    clone: PathBuf,
    ours: PathBuf,
}

impl Fixture {
    fn new(name: &str) -> Fixture {
        let dir = temp_dir(name);
        let f = Fixture { clone: dir.join("upstream/photocraft"), ours: dir.join("ours"), dir };
        for repo in [&f.clone, &f.ours] {
            std::fs::create_dir_all(repo).unwrap();
            git(repo, &["init", "--quiet"]);
        }
        git(&f.clone, &["symbolic-ref", "refs/remotes/origin/HEAD", "refs/heads/main"]);
        for (key, value) in [("user.name", "Fixture"), ("user.email", "fixture@example.invalid"), ("commit.gpgsign", "false")] {
            git(&f.ours, &["config", key, value]);
        }
        write_file(&f.clone, "crates/algo/src/blur.rs", &lines("line", &[]));
        write_file(&f.clone, "crates/algo/src/sharpen.rs", &lines("s", &[]));
        write_file(&f.clone, "crates/color/src/curve.rs", &lines("c", &[]));
        let base = commit_all(&f.clone, "base");
        write_file(&f.ours, ".gitignore", "target/\n");
        write_file(&f.ours, "assets/attributions.txt", "");
        write_file(&f.ours, "crates/pc-algo/Cargo.toml", "[package]\nname = \"photocraft-algo\"\n");
        write_file(&f.ours, "crates/pc-algo/src/blur.rs", &lines("line", &[(10, "line 10 ours")]));
        write_file(&f.ours, "crates/pc-algo/src/sharpen.rs", &lines("s", &[]));
        write_file(&f.ours, "crates/pc-color/Cargo.toml", "[package]\nname = \"photocraft-color\"\n");
        write_file(&f.ours, "crates/pc-color/src/curve.rs", &lines("c", &[]));
        let map = "[photocraft]\nskip = [\"docs/\"]\n[photocraft.map]\n\"crates/algo/\" = \"crates/pc-algo/\"\n\"crates/color/\" = \"crates/pc-color/\"\n\
                   [photocraft.auto]\nskip_subjects = [\"Release: \"]\nmax_files = 12\nmax_lines = 600\n";
        write_file(&f.ours, "docs/upstream-paths.toml", map);
        write_file(&f.ours, "docs/upstream-idents.toml", "");
        let register = "[[change]]\nid = \"sharp-edges\"\nfiles = [\"crates/pc-algo/src/sharpen.rs\"]\n\
                        tests = [\"photocraft-guard::edges_stay_sharp\"]\nwhy = \"kept on purpose\"\n";
        write_file(&f.ours, "docs/upstream/local-changes.toml", register);
        f.set_cutoff(&base);
        f
    }

    /// Commits our PhotoCraft review cutoff `sha` and moves `origin/main` to it.
    fn set_cutoff(&self, sha: &str) {
        write_file(&self.ours, "docs/PORTS.md", &format!("# Ports\n\n| Upstream | Reviewed up to |\n|---|---|\n| PhotoCraft | `{sha}` |\n"));
        commit_all(&self.ours, "cutoff");
        git(&self.ours, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
    }

    fn upstream(&self, path: &str, text: &str, subject: &str) -> String {
        write_file(&self.clone, path, text);
        commit_all(&self.clone, subject)
    }

    fn auto_port(&self, checks: &mut FakeChecks) -> Result<(String, bool)> {
        self.auto_port_limited(usize::MAX, checks)
    }

    fn auto_port_limited(&self, limit: usize, checks: &mut FakeChecks) -> Result<(String, bool)> {
        let options = Options { repo: None, limit, retry_needs_help: false, upstream_dir: self.dir.join("upstream"), report: None, gpu: false };
        auto_port(&self.ours, by_key("photocraft").unwrap(), &options, checks)
    }

    fn on_branch(&self, path: &str) -> String {
        git(&self.ours, &["show", &format!("{BRANCH}:{path}")])
    }

    /// The ledger's rows on the branch without their date.
    fn ledger(&self) -> Vec<String> {
        let text = self.on_branch("docs/upstream/ledger/photocraft.tsv");
        text.lines().skip(1).map(|row| row.rsplit_once('\t').unwrap().0.to_string()).collect()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// The upstream commits past the cutoff: a clean fix, one that merges around our change, one
/// that conflicts with it (and adds extra.rs), one that breaks the tests, and one that changes
/// extra.rs.
fn five_commits(f: &Fixture) -> [String; 5] {
    let clean = f.upstream("crates/algo/src/sharpen.rs", &lines("s", &[(2, "s 2 fixed")]), "Fix sharpen start");
    let merged = f.upstream("crates/algo/src/blur.rs", &lines("line", &[(2, "line 2 fixed")]), "Fix blur start");
    write_file(&f.clone, "crates/algo/src/extra.rs", "extra\n");
    let conflicting = f.upstream("crates/algo/src/blur.rs", &lines("line", &[(2, "line 2 fixed"), (10, "line 10 upstream")]), "Rework blur middle");
    let breaking = f.upstream("crates/algo/src/sharpen.rs", &lines("s", &[(2, "s 2 fixed"), (5, "BREAK")]), "Tune sharpen");
    let dependent = f.upstream("crates/algo/src/extra.rs", "extra fixed\n", "Fix extra");
    [clean, merged, conflicting, breaking, dependent]
}

/// Two ports kept, one conflict, one test failure reverted, one blocked, and the cutoff past the
/// two ports.
fn assert_end_state(f: &Fixture, [clean, merged, conflicting, breaking, dependent]: &[String; 5]) {
    let subjects = git(&f.ours, &["log", "--format=%s", BRANCH]);
    let expected = format!(
        "Record PhotoCraft commits auto-port did not port\nPort photocraft {}: Fix blur start\nPort photocraft {}: Fix sharpen start\ncutoff",
        &merged[..12],
        &clean[..12]
    );
    assert_eq!(subjects, expected);
    assert_eq!(
        f.ledger(),
        [
            format!("{conflicting}\tneeds-help\tconflict\tcrates/pc-algo/src/blur.rs"),
            format!("{breaking}\tfailed-tests\tfailed-tests\tphotocraft-algo::sharpen_keeps_edges"),
            format!("{dependent}\tblocked\tblocked-by\t{}", &conflicting[..12]),
        ]
    );
    assert_eq!(f.on_branch("crates/pc-algo/src/sharpen.rs"), lines("s", &[(2, "s 2 fixed")]).trim_end());
    assert_eq!(f.on_branch("crates/pc-algo/src/blur.rs"), lines("line", &[(2, "line 2 fixed"), (10, "line 10 ours")]).trim_end());
    let ports = f.on_branch("docs/PORTS.md");
    assert!(ports.contains(&format!("| PhotoCraft | `{merged}` |")), "the cutoff moves past the ports, not past the conflict:\n{ports}");
    assert!(ports.contains(&format!("/commit/{clean})")) && ports.contains(&format!("/commit/{merged})")), "{ports}");
    assert_eq!(f.on_branch("assets/attributions.txt"), (ports.lines().count()).to_string(), "the derived file is part of each port");
    assert_eq!(git(&f.ours, &["status", "--porcelain"]), "");
}

#[test]
fn five_commits_end_with_two_ports_a_conflict_a_test_failure_and_a_blocked_commit() -> Result<()> {
    let f = Fixture::new("auto-port-five");
    let commits = five_commits(&f);
    let mut checks = FakeChecks::default();
    let (report, needs_help) = f.auto_port(&mut checks)?;

    assert!(needs_help);
    assert_end_state(&f, &commits);
    assert_eq!(git(&f.ours, &["symbolic-ref", "--short", "HEAD"]), "main", "the run returns to the branch it started on");
    let both = BTreeSet::from(["photocraft-algo".to_string(), "photocraft-guard".to_string()]);
    assert_eq!(checks.runs, [both.clone(), both.clone(), both.clone(), both.clone()], "the batch, the last tested commit, then two bisect steps");
    let [clean, merged, ..] = &commits;
    assert!(
        report.contains(&format!(
            "Updated (2)\n  {} Fix sharpen start  crates/pc-algo/src/sharpen.rs  clean  tests: -p photocraft-algo -p photocraft-guard passed\n",
            &clean[..12]
        )),
        "{report}"
    );
    assert!(
        report.contains(&format!("  {} Fix blur start  crates/pc-algo/src/blur.rs  merged  tests: -p photocraft-algo passed\n", &merged[..12])),
        "{report}"
    );
    assert!(report.contains("Needs help (2)\n") && report.contains("Skipped (0)\nBlocked (1)\n"), "{report}");

    git(&f.ours, &["checkout", "--quiet", BRANCH]);
    assert_eq!(FakeChecks::default().test(&f.ours, &both)?, None, "the branch passes the tests it was given");
    git(&f.ours, &["checkout", "--quiet", "main"]);

    let head = git(&f.ours, &["rev-parse", BRANCH]);
    let (rerun, _) = f.auto_port(&mut FakeChecks::default())?;
    assert_eq!(git(&f.ours, &["rev-parse", BRANCH]), head, "a rerun commits nothing:\n{rerun}");
    assert_end_state(&f, &commits);
    Ok(())
}

#[test]
fn a_branch_main_moved_away_from_is_cut_again_from_main_with_the_same_ports() -> Result<()> {
    let f = Fixture::new("auto-port-diverged");
    let [clean, merged, ..] = five_commits(&f);
    f.auto_port(&mut FakeChecks::default())?;
    write_file(&f.ours, "notes.txt", "merged while the pull request was open\n");
    let main = commit_all(&f.ours, "Unrelated merge");
    git(&f.ours, &["update-ref", "refs/remotes/origin/main", "HEAD"]);

    let (_, needs_help) = f.auto_port(&mut FakeChecks::default())?;
    assert!(needs_help);
    assert_eq!(git(&f.ours, &["merge-base", BRANCH, "origin/main"]), main, "the branch starts at the new main");
    let ported = format!(
        "Record PhotoCraft commits auto-port did not port\nPort photocraft {}: Fix blur start\nPort photocraft {}: Fix sharpen start",
        &merged[..12],
        &clean[..12]
    );
    assert_eq!(git(&f.ours, &["log", "--format=%s", &format!("origin/main..{BRANCH}")]), ported);
    assert_eq!(f.ledger().len(), 3, "{:?}", f.ledger());
    Ok(())
}

#[test]
fn a_run_killed_during_a_batch_ends_as_an_uninterrupted_run_once_rerun() -> Result<()> {
    let f = Fixture::new("auto-port-killed");
    let commits = five_commits(&f);
    let killed = catch_unwind(AssertUnwindSafe(|| f.auto_port(&mut FakeChecks { die: true, ..FakeChecks::default() })));
    assert!(killed.is_err());
    assert_eq!(git(&f.ours, &["log", "-3", "--format=%s"]).lines().filter(|s| s.starts_with("Port photocraft ")).count(), 3, "untested ports are left");

    f.auto_port(&mut FakeChecks::default())?;
    assert_end_state(&f, &commits);
    Ok(())
}

#[test]
fn subjects_sizes_followed_renames_conflicts_and_gaps_are_not_ported() -> Result<()> {
    let f = Fixture::new("auto-port-rules");
    // Upstream moves sharpen.rs before the cutoff, so a fix to it is placed only by following
    // the rename.
    std::fs::create_dir_all(f.clone.join("crates/algo/src/filters"))?;
    std::fs::rename(f.clone.join("crates/algo/src/sharpen.rs"), f.clone.join("crates/algo/src/filters/sharpen.rs"))?;
    let moved = f.upstream("crates/algo/src/tone.rs", TONE, "Move sharpen under filters, add tone");
    write_file(&f.ours, "crates/pc-algo/src/tone.rs", &TONE.replace("a2", "a2 ours"));
    f.set_cutoff(&moved);
    let release = f.upstream("crates/algo/src/blur.rs", &lines("line", &[(1, "line 1 v2")]), "Release: 2.0");
    let followed = f.upstream("crates/algo/src/filters/sharpen.rs", &lines("s", &[(3, "s 3 fixed")]), "Fix filtered sharpen");
    let large = f.upstream("crates/algo/src/big.rs", &"big\n".repeat(601), "Add big");
    let conflict = f.upstream("crates/algo/src/tone.rs", &TONE.replace("a2", "a2 upstream"), "Rework lift start");
    let gap = f.upstream("crates/algo/src/tone.rs", &TONE.replace("a2", "a2 upstream").replace("a10", "a10 upstream"), "Fix lift end");
    let mut checks = FakeChecks::default();
    let (report, needs_help) = f.auto_port(&mut checks)?;

    assert!(needs_help, "{report}");
    assert_eq!(checks.runs, Vec::<BTreeSet<String>>::new(), "nothing kept, nothing tested");
    assert_eq!(
        f.ledger(),
        [
            format!("{release}\tskipped\tsubject\tRelease: "),
            format!("{followed}\tneeds-help\tfollowed\tfollowed upstream rename crates/algo/src/sharpen.rs -> crates/algo/src/filters/sharpen.rs"),
            format!("{large}\tneeds-help\tsize\t1 file(s), 601 changed line(s)"),
            format!("{conflict}\tneeds-help\tconflict\tcrates/pc-algo/src/tone.rs"),
            format!("{gap}\tneeds-help\tgap\tcrates/algo/src/tone.rs `fn lift() {{` also changed by unported {}", &conflict[..12]),
        ]
    );
    assert!(f.on_branch("docs/PORTS.md").contains(&format!("| PhotoCraft | `{release}` |")), "only the skipped commit is closed");
    assert_eq!(f.on_branch("crates/pc-algo/src/sharpen.rs"), lines("s", &[]).trim_end(), "the followed port is undone");
    Ok(())
}

#[test]
fn a_change_to_another_method_of_the_same_impl_block_is_not_a_gap() -> Result<()> {
    let f = Fixture::new("auto-port-methods");
    let added = f.upstream("crates/algo/src/tone.rs", METHODS, "Add tone");
    write_file(&f.ours, "crates/pc-algo/src/tone.rs", &METHODS.replace("a2", "a2 ours"));
    f.set_cutoff(&added);
    let conflict = f.upstream("crates/algo/src/tone.rs", &METHODS.replace("a2", "a2 upstream"), "Rework a");
    f.upstream("crates/algo/src/tone.rs", &METHODS.replace("a2", "a2 upstream").replace("b4", "b4 upstream"), "Fix b");
    f.auto_port(&mut FakeChecks::default())?;

    assert_eq!(f.ledger(), [format!("{conflict}\tneeds-help\tconflict\tcrates/pc-algo/src/tone.rs")]);
    assert_eq!(f.on_branch("crates/pc-algo/src/tone.rs"), METHODS.replace("a2", "a2 ours").replace("b4", "b4 upstream").trim_end());
    Ok(())
}

#[test]
fn a_second_run_is_refused_while_the_first_holds_the_lock() -> Result<()> {
    let dir = temp_dir("auto-port-lock");
    let first = lock(&dir)?;
    let second = lock(&dir);
    drop(first);
    std::fs::remove_dir_all(&dir)?;

    assert!(format!("{:#}", second.expect_err("the lock is held")).contains("another auto-port run holds"));
    Ok(())
}

fn packages(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(ToString::to_string).collect()
}

#[test]
fn ports_that_need_a_package_failing_at_the_branch_start_are_held() -> Result<()> {
    let f = Fixture::new("auto-port-red");
    write_file(&f.ours, "crates/pc-color/src/curve.rs", &lines("c", &[(10, "BREAK")]));
    commit_all(&f.ours, "Red curve");
    git(&f.ours, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
    let sharpen = f.upstream("crates/algo/src/sharpen.rs", &lines("s", &[(2, "s 2 fixed")]), "Fix sharpen start");
    let curve = f.upstream("crates/color/src/curve.rs", &lines("c", &[(2, "c 2 fixed")]), "Fix curve start");
    let mut checks = FakeChecks::default();
    let (report, _) = f.auto_port(&mut checks)?;

    assert!(report.contains("Updated (1)\n") && report.contains(&format!("{} Fix curve start  baseline-red: photocraft-color\n", &curve[..12])), "{report}");
    assert_eq!(f.ledger(), [format!("{curve}\tneeds-help\tbaseline-red\tphotocraft-color")]);
    let subjects = git(&f.ours, &["log", "--format=%s", BRANCH]);
    assert_eq!(subjects, format!("Record PhotoCraft commits auto-port did not port\nPort photocraft {}: Fix sharpen start\nRed curve\ncutoff", &sharpen[..12]));
    let all = packages(&["photocraft-algo", "photocraft-color", "photocraft-guard"]);
    assert_eq!(
        checks.runs,
        [
            all.clone(),
            all,
            packages(&["photocraft-algo"]),
            packages(&["photocraft-color"]),
            packages(&["photocraft-guard"]),
            packages(&["photocraft-algo", "photocraft-guard"]),
        ],
        "the batch, the branch start, each package alone, then the batch walked again"
    );
    Ok(())
}

#[test]
fn a_port_that_breaks_a_package_it_was_not_tested_on_is_dropped_when_a_later_run_tests_it() -> Result<()> {
    port_breaking_an_untested_package("auto-port-culprit", false, "photocraft-color::blur_feeds_curve")
}

#[test]
fn a_port_that_breaks_the_build_of_a_package_it_was_not_tested_on_is_dropped_when_a_later_run_tests_it() -> Result<()> {
    port_breaking_an_untested_package("auto-port-culprit-build", true, "photocraft-color::error[E0425]: cannot find value `x`")
}

/// `failure` is the failed-tests detail cargo's output gives when blur.rs breaks photocraft-color.
fn port_breaking_an_untested_package(name: &str, build_error: bool, failure: &str) -> Result<()> {
    let f = Fixture::new(name);
    let checks = || FakeChecks { build_error, ..FakeChecks::default() };
    // Breaks photocraft-color, which a port of blur.rs alone does not test.
    let culprit = f.upstream("crates/algo/src/blur.rs", &lines("line", &[(3, "BREAK")]), "Rework blur");
    f.auto_port_limited(1, &mut checks())?;
    assert!(f.on_branch("crates/pc-algo/src/blur.rs").contains("BREAK"), "the first run keeps it");
    // Enough sharpen fixes that the curve fix is tested in a later batch than the culprit.
    let mut fixes = Vec::new();
    for n in 1..=BATCH {
        let fixed: Vec<(usize, String)> = (1..=n).map(|k| (k, format!("s {k} fixed"))).collect();
        let fixed: Vec<(usize, &str)> = fixed.iter().map(|(k, l)| (*k, l.as_str())).collect();
        fixes.push(f.upstream("crates/algo/src/sharpen.rs", &lines("s", &fixed), &format!("Fix sharpen line {n}")));
    }
    f.upstream("crates/color/src/curve.rs", &lines("c", &[(2, "c 2 fixed")]), "Fix curve start");
    let row = format!("{culprit}\tfailed-tests\tfailed-tests\t{failure}");
    // The walk after the drop reaches the culprit and the sharpen fixes but not the curve fix.
    let limit = BATCH + 1;
    f.auto_port_limited(limit, &mut checks())?;
    assert_eq!(f.ledger(), std::slice::from_ref(&row), "the drop records the culprit");
    assert!(!f.on_branch("crates/pc-algo/src/blur.rs").contains("BREAK"));
    // A retry of the culprit alone is tested on the package it broke.
    f.auto_port_limited(1, &mut checks())?;
    assert!(!f.on_branch("crates/pc-algo/src/blur.rs").contains("BREAK"), "the retry is dropped again");
    assert_eq!(f.ledger(), std::slice::from_ref(&row));
    f.auto_port_limited(limit, &mut checks())?;

    assert_eq!(f.ledger(), [row]);
    assert!(!f.on_branch("crates/pc-algo/src/blur.rs").contains("BREAK"));
    assert_eq!(f.on_branch("crates/pc-color/src/curve.rs"), lines("c", &[(2, "c 2 fixed")]).trim_end());
    let ported = git(&f.ours, &["log", "--format=%s", BRANCH]).lines().filter(|s| s.starts_with("Port photocraft ")).count();
    assert_eq!(ported, fixes.len() + 1, "every sharpen fix and the curve fix");
    Ok(())
}

#[test]
fn a_port_outside_every_package_is_reported_untested() -> Result<()> {
    let f = Fixture::new("auto-port-no-package");
    let map = std::fs::read_to_string(f.ours.join("docs/upstream-paths.toml"))?.replace("[photocraft.map]\n", "[photocraft.map]\n\"notes/\" = \"notes/\"\n");
    write_file(&f.ours, "docs/upstream-paths.toml", &map);
    f.set_cutoff(&git(&f.clone, &["rev-parse", "HEAD"]));
    let note = f.upstream("notes/blur.txt", "blur notes\n", "Add blur notes");
    let mut checks = FakeChecks::default();
    let (report, _) = f.auto_port(&mut checks)?;

    assert!(report.contains(&format!("  {} Add blur notes  notes/blur.txt  clean  tests: none\n", &note[..12])), "{report}");
    assert_eq!(checks.runs, Vec::<BTreeSet<String>>::new());
    Ok(())
}

#[test]
fn first_failure_names_the_failing_test_with_its_package_or_the_first_error() {
    let failed = "running 2 tests\ntest sharpen::keeps_edges ... FAILED\ntest blur::ok ... ok\n";
    let hint = "error: test failed, to rerun pass `-p photocraft-algo --lib`\n";
    assert_eq!(first_failure(failed, hint), "photocraft-algo::sharpen::keeps_edges");
    assert_eq!(first_failure(failed, ""), "sharpen::keeps_edges");
    let unbuilt =
        "   Compiling photocraft-algo\nerror[E0425]: cannot find value `x`\nerror: could not compile `photocraft-algo` (lib test) due to 1 previous error\n";
    assert_eq!(first_failure("", unbuilt), "photocraft-algo::error[E0425]: cannot find value `x`");
    assert_eq!(first_failure("", "error[E0425]: cannot find value `x`\n"), "error[E0425]: cannot find value `x`");
    assert_eq!(first_failure("", ""), "cargo test failed");
}

impl Fixture {
    /// The preview of PhotoCraft as the updater window reads it.
    fn preview(&self) -> Result<serde_json::Value> {
        let args = preview::Args { json: true, repo: None, limit: usize::MAX, upstream_dir: self.dir.join("upstream") };
        Ok(serde_json::to_value(preview::preview_upstream(&self.ours, by_key("photocraft").unwrap(), &args)?)?)
    }

    /// Everything a preview must leave as it was: the tree's status, every ref, the ledger and
    /// docs/PORTS.md.
    fn untouched_state(&self) -> [String; 4] {
        let read = |path: &str| std::fs::read_to_string(self.ours.join(path)).unwrap_or_default();
        [
            git(&self.ours, &["status", "--porcelain", "--untracked-files=all"]),
            git(&self.ours, &["for-each-ref", "--format=%(refname) %(objectname) %(symref)"]) + &git(&self.ours, &["symbolic-ref", "HEAD"]),
            read("docs/upstream/ledger/photocraft.tsv"),
            read("docs/PORTS.md"),
        ]
    }
}

/// (sha, category, reason) of each listed commit of `json` (a preview's or a run's).
fn listed(json: &serde_json::Value, category: &str) -> Vec<(String, String, String)> {
    let commits = json["commits"].as_array().unwrap();
    commits.iter().map(|c| (c["sha"].as_str().unwrap().into(), c[category].as_str().unwrap().into(), c["reason"].as_str().unwrap().into())).collect()
}

#[test]
fn a_preview_predicts_what_the_run_leaves_and_writes_nothing() -> Result<()> {
    let f = Fixture::new("auto-port-preview");
    let [clean, merged, conflicting, breaking, dependent] = five_commits(&f);
    let before = f.untouched_state();
    let preview = f.preview()?;
    assert_eq!(f.untouched_state(), before, "a preview writes nothing to the tree, refs, ledger or PORTS.md");
    let expected = |c: &str, e: &str, r: &str| (c.to_string(), e.to_string(), r.to_string());
    // The test-breaking commit follows the clean fix to sharpen.rs, so it is judged against the
    // tree that fix leaves: no build runs, and it is predicted to update cleanly.
    assert_eq!(
        listed(&preview, "expect"),
        [
            expected(&clean, "update", ""),
            expected(&merged, "patch", ""),
            expected(&conflicting, "review", "conflict"),
            expected(&breaking, "update", ""),
            expected(&dependent, "blocked", "blocked-by"),
        ]
    );
    assert_eq!(preview["counts"], serde_json::json!({"update": 2, "patch": 1, "review": 1, "skip": 0, "blocked": 1}));
    assert_eq!((preview["behind"].as_u64(), preview["walked"].as_u64()), (Some(5), Some(5)));
    assert_eq!(preview["commits"][0]["ours"], serde_json::json!(["crates/pc-algo/src/sharpen.rs"]));
    assert_eq!(preview["commits"][0]["packages"], serde_json::json!(["photocraft-algo", "photocraft-guard"]), "the guard test's package too");
    assert_eq!(preview["commits"][4]["ours"], serde_json::json!(["crates/pc-algo/src/extra.rs"]), "where a blocked commit lands");
    assert_eq!(f.preview()?["commits"], preview["commits"], "the cached preview says the same");

    let report = f.dir.join("report");
    let options =
        Options { repo: None, limit: usize::MAX, retry_needs_help: false, upstream_dir: f.dir.join("upstream"), report: Some(report.clone()), gpu: false };
    auto_port(&f.ours, by_key("photocraft").unwrap(), &options, &mut FakeChecks::default())?;
    let run: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(report.join("photocraft.json"))?)?;
    for ((sha, predicted, reason), (_, result, run_reason)) in listed(&preview, "expect").into_iter().zip(listed(&run, "result")) {
        let agrees = match (result.as_str(), predicted.as_str()) {
            ("updated", "update") | ("patched", "patch") | ("failed-tests", "update" | "patch") | ("skipped", "skip") => true,
            ("review", "review") | ("blocked", "blocked") => reason == run_reason,
            _ => false,
        };
        assert!(agrees, "{sha}: predicted {predicted} {reason}, the run left {result} {run_reason}");
    }

    // A change of ours to a file a commit lands on is judged again, not read from the cache.
    // Main moves on without the run's branch, so the next run cuts it again from main.
    git(&f.ours, &["checkout", "--quiet", "main"]);
    write_file(&f.ours, "crates/pc-algo/src/sharpen.rs", &lines("s", &[(2, "s 2 ours")]));
    commit_all(&f.ours, "Our sharpen start");
    git(&f.ours, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
    let again = f.preview()?;
    assert_eq!(listed(&again, "expect")[0], expected(&clean, "review", "conflict"));
    Ok(())
}

#[test]
fn the_run_json_has_every_field_the_updater_window_reads() -> Result<()> {
    let f = Fixture::new("auto-port-run-json");
    let [clean, merged, ..] = five_commits(&f);
    let report = f.dir.join("report");
    let options =
        Options { repo: None, limit: usize::MAX, retry_needs_help: false, upstream_dir: f.dir.join("upstream"), report: Some(report.clone()), gpu: false };
    auto_port(&f.ours, by_key("photocraft").unwrap(), &options, &mut FakeChecks::default())?;
    let run: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(report.join("photocraft.json"))?)?;

    let keys = |v: &serde_json::Value| v.as_object().unwrap().keys().cloned().collect::<BTreeSet<_>>();
    let set = |names: &[&str]| names.iter().map(ToString::to_string).collect::<BTreeSet<_>>();
    assert_eq!(keys(&run), set(&["kind", "generated", "repo", "name", "branch", "cutoff", "new_cutoff", "counts", "commits"]));
    assert_eq!(keys(&run["counts"]), set(&["updated", "patched", "review", "failed-tests", "skipped", "blocked"]));
    let fields = set(&["sha", "subject", "date", "result", "reason", "detail", "ours", "packages", "commit", "tested", "untested_upstream_tests"]);
    for commit in run["commits"].as_array().unwrap() {
        assert_eq!(keys(commit), fields, "{commit}");
    }
    assert_eq!((run["kind"].as_str(), run["repo"].as_str(), run["branch"].as_str()), (Some("run"), Some("photocraft"), Some(BRANCH)));
    assert_eq!(run["new_cutoff"], merged.as_str());
    assert_eq!(run["counts"], serde_json::json!({"updated": 1, "patched": 1, "review": 1, "failed-tests": 1, "skipped": 0, "blocked": 1}));
    let first = &run["commits"][0];
    assert_eq!(
        (first["sha"].as_str(), first["subject"].as_str(), first["result"].as_str()),
        (Some(clean.as_str()), Some("Fix sharpen start"), Some("updated"))
    );
    assert_eq!(first["commit"], git(&f.ours, &["rev-parse", &format!("{BRANCH}~2")]), "the clean fix's port commit");
    assert_eq!(first["tested"], serde_json::json!(["photocraft-algo", "photocraft-guard"]));
    assert_eq!(first["date"].as_str().map(str::len), Some(10));
    assert_eq!(run["commits"][3]["detail"], "photocraft-algo::sharpen_keeps_edges");
    assert!(run["commits"][3]["commit"].is_null());
    assert!(run["generated"].as_str().is_some_and(|g| g.len() == 20 && g.ends_with('Z')), "{}", run["generated"]);
    Ok(())
}

#[test]
fn a_preview_continues_after_the_ports_waiting_on_the_auto_port_branch() -> Result<()> {
    let f = Fixture::new("auto-port-preview-pending");
    let [clean, merged, conflicting, breaking, dependent] = five_commits(&f);
    f.auto_port(&mut FakeChecks::default())?;
    let preview = f.preview()?;
    let shas: Vec<String> = listed(&preview, "expect").into_iter().map(|(sha, ..)| sha).collect();
    assert_eq!(shas, [conflicting, breaking, dependent], "the ports of {clean} and {merged} wait on the branch");
    assert_eq!(preview["behind"].as_u64(), Some(3));
    Ok(())
}

/// Upstream renamed sharpen.rs into filters/ before the cutoff, so a fix to it is placed only by
/// following that rename back to our sharpen.rs, which a run leaves for review.
fn moved_sharpen(f: &Fixture) -> String {
    std::fs::create_dir_all(f.clone.join("crates/algo/src/filters")).unwrap();
    std::fs::rename(f.clone.join("crates/algo/src/sharpen.rs"), f.clone.join("crates/algo/src/filters/sharpen.rs")).unwrap();
    let moved = commit_all(&f.clone, "Move sharpen under filters");
    f.set_cutoff(&moved);
    f.upstream("crates/algo/src/filters/sharpen.rs", &lines("s", &[(3, "s 3 fixed")]), "Fix filtered sharpen")
}

#[test]
fn a_cached_verdict_that_followed_a_rename_is_judged_again_when_our_tree_changes() -> Result<()> {
    let f = Fixture::new("auto-port-preview-traced");
    let fix = moved_sharpen(&f);
    assert_eq!(listed(&f.preview()?, "expect"), [(fix.clone(), "review".to_string(), "followed".to_string())]);

    // With our own copy at the upstream's new path, nothing is followed.
    write_file(&f.ours, "crates/pc-algo/src/filters/sharpen.rs", &lines("s", &[]));
    commit_all(&f.ours, "Take the filtered sharpen");
    assert_eq!(listed(&f.preview()?, "expect"), [(fix, "update".to_string(), String::new())]);
    Ok(())
}

#[test]
fn a_preview_places_a_new_lineage_file_in_a_directory_an_earlier_predicted_port_adds() -> Result<()> {
    let f = Fixture::new("auto-port-preview-lineage");
    let base = git(&f.clone, &["rev-parse", "HEAD"]);
    let map = std::fs::read_to_string(f.ours.join("docs/upstream-paths.toml"))?;
    let lineage = format!("[photocraft.lineage]\n\"crates/core/\" = {{ from = \"crates/algo/\", since = \"{base}\" }}\n");
    write_file(&f.ours, "docs/upstream-paths.toml", &(map + &lineage));
    f.set_cutoff(&base);
    let added = f.upstream("crates/algo/src/sub/x.rs", "x\n", "Add sub x");
    let followed = f.upstream("crates/core/src/sub/y.rs", "y\n", "Add sub y in core");

    let update = |sha: &String| (sha.clone(), "update".to_string(), String::new());
    assert_eq!(listed(&f.preview()?, "expect"), [update(&added), update(&followed)]);
    let (report, needs_help) = f.auto_port(&mut FakeChecks::default())?;
    assert!(!needs_help, "the run ports both, as predicted:\n{report}");
    Ok(())
}
