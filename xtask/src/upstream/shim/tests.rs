use std::path::PathBuf;

use super::super::port::{Outcome, PortMode, PortOptions, Verdict, port};
use super::super::test_support::{git, temp_dir};
use super::*;

const WB: &str = "crates/develop/src/wb.rs";
const OUR_WB: &str = "crates/lc-develop/src/wb.rs";

/// LightCraft's white balance file with line `n` (1-5) replaced where given; it names a crate we
/// merged into li-color.
fn wb(changes: &[(usize, &str)]) -> String {
    (1..=5)
        .map(|i| changes.iter().find(|(n, _)| *n == i).map_or_else(|| format!("let t{i} = lightcraft_color::cct({i});\n"), |(_, l)| format!("{l}\n")))
        .collect()
}

fn li(text: &str) -> String {
    text.replace("lightcraft_color::", "li_color::")
}

/// A LightCraft clone with `wb` committed and our repository holding it with the crate path
/// rewritten, the path map and the ident table.
struct ShimFixture {
    dir: PathBuf,
    clone: PathBuf,
    ours: PathBuf,
}

impl ShimFixture {
    fn new(name: &str) -> Self {
        let dir = temp_dir(name);
        let f = ShimFixture { clone: dir.join("upstream/lightcraft"), ours: dir.join("ours"), dir };
        for repo in [&f.clone, &f.ours] {
            std::fs::create_dir_all(repo).unwrap();
            git(repo, &["init", "--quiet"]);
        }
        git(&f.clone, &["symbolic-ref", "refs/remotes/origin/HEAD", "refs/heads/main"]);
        f.commit(&f.clone, WB, &wb(&[]));
        f.write(&f.ours, "docs/PORTS.md", "# Ports\n");
        f.write(&f.ours, "docs/upstream-paths.toml", "[lightcraft.map]\n\"crates/develop/\" = \"crates/lc-develop/\"\n");
        f.write(&f.ours, IDENTS, "[lightcraft]\n\"lightcraft_color::\" = \"li_color::\"\n");
        f.commit(&f.ours, OUR_WB, &li(&wb(&[])));
        f
    }

    fn write(&self, repo: &Path, path: &str, text: &str) {
        let path = repo.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn commit(&self, repo: &Path, path: &str, text: &str) -> String {
        self.write(repo, path, text);
        git(repo, &["add", "-A"]);
        git(repo, &["commit", "--quiet", "-m", "change"]);
        git(repo, &["rev-parse", "HEAD"])
    }

    fn port(&self, sha: &str, mode: PortMode) -> Verdict {
        port(&self.ours, "lightcraft", sha, &self.dir.join("upstream"), mode, &PortOptions::default()).unwrap()
    }

    fn ports(&self) -> String {
        std::fs::read_to_string(self.ours.join("docs/PORTS.md")).unwrap()
    }

    fn merge(verdict: &Verdict) -> Option<Merge> {
        verdict.plan.as_ref().unwrap().changes[0].merge
    }
}

impl Drop for ShimFixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn a_file_that_differs_only_in_crate_paths_takes_the_upstream_change_with_them_rewritten() {
    let f = ShimFixture::new("shim-pristine");
    let sha = f.commit(&f.clone, WB, &wb(&[(3, "let t3 = lightcraft_color::cct(3) * 2;")]));

    let checked = f.port(&sha, PortMode::DryRun);
    assert!(matches!(&checked.outcome, Outcome::Checked { failed: None, .. }), "{checked:?}");
    assert_eq!(git(&f.ours, &["status", "--porcelain", "--untracked-files=all"]), "");

    let applied = f.port(&sha, PortMode::Apply);
    assert!(matches!(&applied.outcome, Outcome::Applied { .. }), "{applied:?}");
    assert_eq!(ShimFixture::merge(&applied), Some(Merge::Pristine));
    assert_eq!(git(&f.ours, &["show", &format!(":{OUR_WB}")]), li(&wb(&[(3, "let t3 = lightcraft_color::cct(3) * 2;")])).trim_end());
}

#[test]
fn a_conflict_is_what_git_merge_file_leaves_and_stays_unmerged() {
    let f = ShimFixture::new("shim-conflict");
    f.commit(&f.ours, OUR_WB, &li(&wb(&[(2, "let t2 = 0.0;"), (4, "let t4 = 4.0;")])));
    let sha = f.commit(&f.clone, WB, &wb(&[(2, "let t2 = lightcraft_color::cct(20);"), (5, "let t5 = lightcraft_color::cct(50);")]));

    let verdict = f.port(&sha, PortMode::Apply);
    assert!(matches!(&verdict.outcome, Outcome::Conflicts { unmerged, .. } if unmerged == OUR_WB), "{verdict:?}");
    assert_eq!(ShimFixture::merge(&verdict), Some(Merge::Conflict));
    assert_eq!(f.ports(), "# Ports\n");

    let sides = f.dir.join("sides");
    for (name, text) in [
        ("ours", li(&wb(&[(2, "let t2 = 0.0;"), (4, "let t4 = 4.0;")]))),
        ("pre", li(&wb(&[]))),
        ("post", li(&wb(&[(2, "let t2 = lightcraft_color::cct(20);"), (5, "let t5 = lightcraft_color::cct(50);")]))),
    ] {
        f.write(&sides, name, &text);
    }
    let labels = [OUR_WB.to_string(), format!("lightcraft {}^", &sha[..12]), format!("lightcraft {}", &sha[..12])];
    let expected = std::process::Command::new("git")
        .current_dir(&sides)
        .args(["merge-file", "-p", "-L", &labels[0], "-L", &labels[1], "-L", &labels[2], "ours", "pre", "post"])
        .output()
        .unwrap();
    assert_eq!(expected.status.code(), Some(1));
    assert_eq!(std::fs::read(f.ours.join(OUR_WB)).unwrap(), expected.stdout);
}

#[test]
fn a_mode_change_upstream_reaches_our_file() {
    let f = ShimFixture::new("shim-mode");
    git(&f.clone, &["update-index", "--chmod=+x", WB]);
    git(&f.clone, &["commit", "--quiet", "-m", "chmod"]);
    let sha = git(&f.clone, &["rev-parse", "HEAD"]);

    let applied = f.port(&sha, PortMode::Apply);
    assert!(matches!(&applied.outcome, Outcome::Applied { .. }), "{applied:?}");
    assert!(git(&f.ours, &["ls-files", "-s", OUR_WB]).starts_with("100755 "));
}

#[test]
fn an_ident_that_brings_no_file_closer_fails_the_table_check() {
    let shim =
        parse("[lightcraft]\n\"lightcraft_color::\" = \"li_color::\"\n\"lightcraft_testkit::\" = \"li_testkit::\"\n").unwrap().remove("lightcraft").unwrap();
    let pairs = [(li(&wb(&[])), wb(&[])), (li(&wb(&[(1, "fn skip() {}")])), wb(&[(1, "use lightcraft_testkit::skip;")]))]
        .map(|(ours, theirs)| (ours.into_bytes(), theirs.into_bytes()));
    let pairs: Vec<(&[u8], &[u8])> = pairs.iter().map(|(ours, theirs)| (ours.as_slice(), theirs.as_slice())).collect();
    assert_eq!(shim.unhelpful(&pairs), ["lightcraft_testkit::"]);
}

#[test]
fn the_shim_tries_the_longest_key_first_and_never_rewrites_its_own_output() {
    let shim = parse("[lightcraft]\n\"a::\" = \"b::\"\n\"a::x::\" = \"a::\"\n").unwrap().remove("lightcraft").unwrap();
    assert_eq!(shim.apply(b"a::x::y a::z"), b"a::y b::z");
}

#[test]
fn the_committed_ident_table_loads() {
    assert!(!load_shim(&crate::root(), "lightcraft").unwrap().renames.is_empty());
    assert!(format!("{:#}", load_shim(&crate::root().join("no-such-tree"), "lightcraft").unwrap_err()).contains(IDENTS));
    assert!(format!("{:#}", parse("[lightroom]\n\"a\" = \"b\"\n").unwrap_err()).contains("unknown upstream `lightroom`"));
    assert!(format!("{:#}", parse("[lightcraft]\n\"\" = \"b\"\n").unwrap_err()).contains("an empty key renames nothing"));
}
