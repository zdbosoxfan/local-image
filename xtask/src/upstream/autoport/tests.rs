use std::panic::{AssertUnwindSafe, catch_unwind};

use super::super::test_support::{commit_all, git, temp_dir, write_file};
use super::*;

/// Stands in for cargo: photocraft-algo's tests fail while our sharpen.rs holds `BREAK`.
#[derive(Default)]
struct FakeChecks {
    /// The package sets tested, in order.
    runs: Vec<BTreeSet<String>>,
    /// Dies at the first test run, as a killed process would.
    die: bool,
}

impl Checks for FakeChecks {
    fn test(&mut self, root: &Path, packages: &BTreeSet<String>) -> Result<Option<String>> {
        if self.die {
            panic!("killed during the batch test");
        }
        self.runs.push(packages.clone());
        let sharpen = std::fs::read_to_string(root.join("crates/pc-algo/src/sharpen.rs"))?;
        Ok((packages.contains("photocraft-algo") && sharpen.contains("BREAK")).then(|| "photocraft-algo::sharpen_keeps_edges".to_string()))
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
const BRANCH: &str = "auto-port/photocraft";

/// Upstream PhotoCraft (`upstream/photocraft`) with blur.rs and sharpen.rs, and our repository
/// (`ours`) holding both at their mapped paths, our blur.rs with a local change on line 10,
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
        let base = commit_all(&f.clone, "base");
        write_file(&f.ours, ".gitignore", "target/\n");
        write_file(&f.ours, "assets/attributions.txt", "");
        write_file(&f.ours, "crates/pc-algo/Cargo.toml", "[package]\nname = \"photocraft-algo\"\n");
        write_file(&f.ours, "crates/pc-algo/src/blur.rs", &lines("line", &[(10, "line 10 ours")]));
        write_file(&f.ours, "crates/pc-algo/src/sharpen.rs", &lines("s", &[]));
        let map = "[photocraft]\nskip = [\"docs/\"]\n[photocraft.map]\n\"crates/algo/\" = \"crates/pc-algo/\"\n\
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
        let options = Options { repo: None, limit: usize::MAX, retry_needs_help: false, upstream_dir: self.dir.join("upstream"), report: None, gpu: false };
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
    assert_eq!(checks.runs, [both.clone(), both.clone(), both.clone(), both.clone()], "the batch, the branch start, then two bisect steps");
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
fn a_second_run_is_refused_while_the_first_holds_the_lock() -> Result<()> {
    let dir = temp_dir("auto-port-lock");
    let first = lock(&dir)?;
    let second = lock(&dir);
    drop(first);
    std::fs::remove_dir_all(&dir)?;

    assert!(format!("{:#}", second.expect_err("the lock is held")).contains("another auto-port run holds"));
    Ok(())
}
