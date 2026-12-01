use std::path::PathBuf;
use std::process::Command;

use super::super::test_support::{git, temp_dir};
use super::super::{UPSTREAMS, upstream_drift};
use super::*;

/// An upstream clone (`upstream/photocraft`: a base commit, then `moved`, the commit that moved
/// crates/cms away) and our repository (`ours`) holding the base's blur.rs at its mapped path.
struct PortFixture {
    dir: PathBuf,
    clone: PathBuf,
    ours: PathBuf,
    moved: String,
}

const PORTS_INTRO: &str = "# Ports\n\nIntro.\n";

fn blur(changes: &[(usize, &str)]) -> String {
    (1..=20).map(|i| changes.iter().find(|(n, _)| *n == i).map_or(format!("line {i}\n"), |(_, l)| format!("{l}\n"))).collect()
}

impl PortFixture {
    fn new(name: &str) -> Self {
        let dir = temp_dir(name);
        let (clone, ours) = (dir.join("upstream/photocraft"), dir.join("ours"));
        let mut fixture = PortFixture { dir, clone, ours, moved: String::new() };
        for repo in [&fixture.clone, &fixture.ours] {
            std::fs::create_dir_all(repo).unwrap();
            git(repo, &["init", "--quiet"]);
        }
        git(&fixture.clone, &["symbolic-ref", "refs/remotes/origin/HEAD", "refs/heads/main"]);
        fixture.write(&fixture.clone, "crates/algo/src/blur.rs", &blur(&[]));
        fixture.write(&fixture.clone, "crates/cms/src/lib.rs", "cms\n");
        fixture.write(&fixture.clone, "crates/raw/src/lib.rs", "raw\n");
        fixture.write(&fixture.clone, "docs/notes.md", "notes\n");
        fixture.commit_upstream("base");
        fixture.write(&fixture.clone, "crates/cms/src/lib.rs", "moved\n");
        fixture.moved = fixture.commit_upstream("Use craft-cms from craft-libs");
        fixture.write(&fixture.ours, "crates/pc-algo/src/blur.rs", &blur(&[]));
        fixture.write(&fixture.ours, "docs/PORTS.md", PORTS_INTRO);
        let map = format!(
            "[photocraft]\nskip = [\"docs/\"]\n[photocraft.map]\n\"crates/algo/\" = \"crates/pc-algo/\"\n\
             [photocraft.moved]\n\"crates/cms/\" = {{ ours = \"crates/pc-cms/\", to = \"craft-libs craft-cms\", at = \"{}\" }}\n\
             [photocraft.unmapped]\n\"crates/raw/\" = \"reads RAW elsewhere\"\n",
            fixture.moved
        );
        fixture.write(&fixture.ours, "docs/upstream-paths.toml", &map);
        fixture.commit_ours("base");
        fixture
    }

    fn write(&self, repo: &Path, path: &str, text: &str) {
        let path = repo.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn rename_upstream(&self, from: &str, to: &str) {
        let to = self.clone.join(to);
        std::fs::create_dir_all(to.parent().unwrap()).unwrap();
        std::fs::rename(self.clone.join(from), to).unwrap();
    }

    fn commit_upstream(&self, message: &str) -> String {
        git(&self.clone, &["add", "-A"]);
        git(&self.clone, &["commit", "--quiet", "-m", message]);
        git(&self.clone, &["rev-parse", "HEAD"])
    }

    fn commit_ours(&self, message: &str) {
        git(&self.ours, &["add", "-A"]);
        git(&self.ours, &["commit", "--quiet", "-m", message]);
    }

    fn port(&self, sha: &str, mode: PortMode) -> PortStatus {
        self.port_with(sha, mode, &PortOptions::default())
    }

    fn port_with(&self, sha: &str, mode: PortMode, options: &PortOptions) -> PortStatus {
        self.verdict(sha, mode, options).unwrap().status()
    }

    fn verdict(&self, sha: &str, mode: PortMode, options: &PortOptions) -> Result<Verdict> {
        port(&self.ours, "photocraft", sha, &self.dir.join("upstream"), mode, options)
    }

    fn refused(&self, sha: &str, mode: PortMode) -> String {
        match self.port(sha, mode) {
            PortStatus::Refused(why) => why,
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    fn read(&self, path: &str) -> String {
        std::fs::read_to_string(self.ours.join(path)).unwrap()
    }

    /// Replaces the upstream clone with a blob-less clone of it, as `li-upstream` holds.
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

    /// Commits all of the upstream's tree with author and committer date `ts` (unix seconds),
    /// which sets the order `git log` walks commits on different lines.
    fn commit_upstream_at(&self, message: &str, ts: u64) -> String {
        git(&self.clone, &["add", "-A"]);
        let date = format!("@{ts} +0000");
        let out = Command::new("git")
            .arg("-C")
            .arg(&self.clone)
            .env("GIT_AUTHOR_DATE", &date)
            .env("GIT_COMMITTER_DATE", &date)
            .args(["-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "-c", "commit.gpgsign=false"])
            .args(["commit", "--quiet", "-m", message])
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        git(&self.clone, &["rev-parse", "HEAD"])
    }

    /// Merges `branch` into the upstream's main branch, main being the merge's first parent.
    fn merge_upstream(&self, branch: &str) {
        git(&self.clone, &["checkout", "--quiet", "main"]);
        git(&self.clone, &["merge", "--quiet", "--no-ff", "-m", &format!("Merge {branch}"), branch]);
    }

    fn row(sha: &str, subject: &str) -> String {
        format!("| [`{}`](https://github.com/storytold/photocraft/commit/{sha}) | {subject} | `crates/pc-algo/src/blur.rs` | MIT OR Apache-2.0 |\n", &sha[..12])
    }
}

impl Drop for PortFixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn port_applies_and_records_a_clean_commit() {
    let f = PortFixture::new("port-clean");
    f.write(&f.clone, "crates/algo/src/blur.rs", &blur(&[(2, "upstream 2")]));
    f.write(&f.clone, "docs/notes.md", "more notes\n");
    let sha = f.commit_upstream("fix(blur): exact | variance");

    assert_eq!(f.port(&sha[..9], PortMode::DryRun), PortStatus::Applied);
    assert_eq!(git(&f.ours, &["status", "--porcelain", "--untracked-files=all"]), "");
    assert_eq!(f.read("docs/PORTS.md"), PORTS_INTRO);

    assert_eq!(f.port(&sha[..9], PortMode::Apply), PortStatus::Applied);
    assert_eq!(git(&f.ours, &["diff", "--cached", "--name-only"]), "crates/pc-algo/src/blur.rs");
    assert_eq!(git(&f.ours, &["show", ":crates/pc-algo/src/blur.rs"]), blur(&[(2, "upstream 2")]).trim_end());
    assert!(!f.ours.join("docs/notes.md").exists());
    assert_eq!(
        f.read("docs/PORTS.md"),
        format!(
            "{PORTS_INTRO}\n## Upstream commit ports\n\n| Upstream commit | Subject | Our files | Licence |\n|---|---|---|---|\n{}",
            PortFixture::row(&sha, "fix(blur): exact \\| variance")
        )
    );
}

#[test]
fn port_ignores_diffs_quoted_in_the_commit_message() {
    let f = PortFixture::new("port-message-diff");
    f.write(&f.clone, "crates/algo/src/blur.rs", &blur(&[(2, "upstream 2")]));
    let quoted = "diff --git a/crates/algo/src/blur.rs b/crates/algo/src/blur.rs\n--- a/crates/algo/src/blur.rs\n\
                  +++ b/crates/algo/src/blur.rs\n@@ -10 +10 @@\n-line 10\n+not in the diff\n";
    let sha = f.commit_upstream(&format!("fix(blur): quote a diff\n\n{quoted}"));

    assert_eq!(f.port(&sha, PortMode::Apply), PortStatus::Applied);
    assert_eq!(git(&f.ours, &["show", ":crates/pc-algo/src/blur.rs"]), blur(&[(2, "upstream 2")]).trim_end());
}

#[test]
fn port_drops_a_submodule_under_a_mapped_directory() {
    let f = PortFixture::new("port-submodule");
    f.write(&f.clone, "crates/algo/src/blur.rs", &blur(&[(2, "upstream 2")]));
    git(&f.clone, &["add", "-A"]);
    git(&f.clone, &["update-index", "--add", "--cacheinfo", &format!("160000,{},crates/algo/vendor", f.moved)]);
    git(&f.clone, &["commit", "--quiet", "-m", "fix(blur): line 2, add vendor"]);
    let sha = git(&f.clone, &["rev-parse", "HEAD"]);

    assert_eq!(f.port(&sha, PortMode::Apply), PortStatus::Applied);
    assert_eq!(git(&f.ours, &["diff", "--cached", "--name-only"]), "crates/pc-algo/src/blur.rs");
    assert_eq!(git(&f.ours, &["show", ":crates/pc-algo/src/blur.rs"]), blur(&[(2, "upstream 2")]).trim_end());
    assert!(f.read("docs/PORTS.md").ends_with(&PortFixture::row(&sha, "fix(blur): line 2, add vendor")));
}

#[test]
fn port_leaves_three_way_conflicts_unrecorded() {
    let f = PortFixture::new("port-conflict");
    let existing = format!(
        "{PORTS_INTRO}\n## Upstream commit ports\n\n| Upstream commit | Subject | Our files | Licence |\n|---|---|---|---|\n{}",
        PortFixture::row(&f.moved, "earlier")
    );
    f.write(&f.ours, "docs/PORTS.md", &existing);
    f.write(&f.ours, "crates/pc-algo/src/blur.rs", &blur(&[(15, "ours 15")]));
    f.commit_ours("diverge");
    f.write(&f.clone, "crates/algo/src/blur.rs", &blur(&[(2, "upstream 2"), (15, "upstream 15")]));
    let sha = f.commit_upstream("fix(blur): two hunks");

    assert_eq!(f.port(&sha, PortMode::Apply), PortStatus::Conflicts);
    let merged = f.read("crates/pc-algo/src/blur.rs");
    assert!(merged.starts_with("line 1\nupstream 2\nline 3\n"), "{merged}");
    assert_eq!(merged.matches("<<<<<<< ").count(), 1, "{merged}");
    let conflict = &merged[merged.find("<<<<<<< ").unwrap()..merged.find(">>>>>>> ").unwrap()];
    assert!(conflict.contains("ours 15") && conflict.contains("upstream 15") && !conflict.contains("line 14"), "{merged}");
    assert_eq!(f.read("docs/PORTS.md"), existing);

    f.write(&f.ours, "crates/pc-algo/src/blur.rs", &blur(&[(2, "upstream 2"), (15, "upstream 15")]));
    f.commit_ours("port by hand");
    assert_eq!(f.port(&sha, PortMode::Record), PortStatus::Applied);
    assert_eq!(f.read("docs/PORTS.md"), format!("{existing}{}", PortFixture::row(&sha, "fix(blur): two hunks")));
}

#[test]
fn port_merges_around_a_local_change_when_only_the_upstream_has_the_preimage() {
    let f = PortFixture::new("port-three-way");
    f.write(&f.ours, "crates/pc-algo/src/blur.rs", &blur(&[(5, "ours 5")]));
    f.commit_ours("local change");
    f.write(&f.clone, "crates/algo/src/blur.rs", &blur(&[(18, "upstream 18")]));
    f.commit_upstream("not ported");
    f.write(&f.clone, "crates/algo/src/blur.rs", &blur(&[(2, "upstream 2"), (18, "upstream 18")]));
    let sha = f.commit_upstream("fix(blur): line 2");

    assert_eq!(f.port(&sha, PortMode::Apply), PortStatus::Applied);
    assert_eq!(git(&f.ours, &["show", ":crates/pc-algo/src/blur.rs"]), blur(&[(2, "upstream 2"), (5, "ours 5")]).trim_end());
}

#[test]
fn port_keeps_our_file_when_the_upstream_adds_one_at_its_path() {
    let f = PortFixture::new("port-add-add");
    f.write(&f.ours, "crates/pc-algo/src/new.rs", "ours\n");
    f.commit_ours("our own file");
    f.write(&f.clone, "crates/algo/src/new.rs", "upstream\n");
    let sha = f.commit_upstream("feat: new file");

    assert_eq!(f.port(&sha, PortMode::Apply), PortStatus::Conflicts);
    let merged = f.read("crates/pc-algo/src/new.rs");
    assert!(merged.contains("<<<<<<< ") && merged.contains("ours\n") && merged.contains("upstream\n"), "{merged}");
    assert_eq!(f.read("docs/PORTS.md"), PORTS_INTRO);
}

#[test]
fn port_deletes_our_file_only_when_allowed_and_unchanged() {
    let f = PortFixture::new("port-delete");
    let ours = "crates/pc-algo/src/old.rs";
    f.write(&f.clone, "crates/algo/src/old.rs", "old\n");
    f.commit_upstream("add old");
    f.write(&f.ours, ours, "old\n");
    f.commit_ours("take old");
    let pre = git(&f.ours, &["rev-parse", &format!("HEAD:{ours}")]);
    std::fs::remove_file(f.clone.join("crates/algo/src/old.rs")).unwrap();
    f.write(&f.clone, "crates/algo/src/blur.rs", &blur(&[(2, "upstream 2")]));
    let sha = f.commit_upstream("refactor: drop old");
    let allow = PortOptions { allow_delete: true, ..Default::default() };
    let untouched = |f: &PortFixture| {
        assert_eq!(git(&f.ours, &["status", "--porcelain", "--untracked-files=all"]), "");
        assert_eq!(f.read("docs/PORTS.md"), PORTS_INTRO);
    };

    assert_eq!(local_state(&f.ours, ours, &pre).unwrap(), Local::Pristine);
    assert_eq!(local_state(&f.ours, "crates/pc-algo/src/none.rs", &pre).unwrap(), Local::Missing);
    for mode in [PortMode::DryRun, PortMode::Apply] {
        let why = f.refused(&sha, mode);
        assert!(why.contains(ours) && why.contains("--allow-delete"), "{why}");
        untouched(&f);
    }

    f.write(&f.ours, ours, "old\nours\n");
    f.commit_ours("adapt old");
    assert_eq!(local_state(&f.ours, ours, &pre).unwrap(), Local::Changed);
    match f.port_with(&sha, PortMode::Apply, &allow) {
        PortStatus::Refused(why) => assert!(why.contains("our crates/pc-algo/src/old.rs has local changes"), "{why}"),
        other => panic!("expected a refusal, got {other:?}"),
    }
    untouched(&f);
    assert_eq!(f.read(ours), "old\nours\n");

    f.write(&f.ours, ours, "old\n");
    f.commit_ours("back to the upstream's old");
    assert_eq!(f.port_with(&sha, PortMode::Apply, &allow), PortStatus::Applied);
    assert_eq!(git(&f.ours, &["diff", "--cached", "--name-status"]), format!("M\tcrates/pc-algo/src/blur.rs\nD\t{ours}"));
}

#[test]
fn port_follows_an_upstream_rename_to_our_file() {
    let f = PortFixture::new("port-rename");
    f.write(&f.ours, "crates/pc-algo/src/blur.rs", &blur(&[(15, "ours 15")]));
    f.commit_ours("local change");
    f.rename_upstream("crates/algo/src/blur.rs", "crates/algo/src/filters/blur.rs");
    f.commit_upstream("refactor: move blur under filters");
    f.write(&f.clone, "crates/algo/src/filters/blur.rs", &blur(&[(2, "upstream 2")]));
    // Deleting another file in the same commit is no overwrite.
    std::fs::remove_file(f.clone.join("docs/notes.md")).unwrap();
    let sha = f.commit_upstream("fix(blur): line 2");

    assert_eq!(f.port(&sha, PortMode::Apply), PortStatus::Applied);
    assert_eq!(git(&f.ours, &["diff", "--cached", "--name-only"]), "crates/pc-algo/src/blur.rs");
    assert_eq!(git(&f.ours, &["show", ":crates/pc-algo/src/blur.rs"]), blur(&[(2, "upstream 2"), (15, "ours 15")]).trim_end());
    assert!(f.read("docs/PORTS.md").ends_with(&PortFixture::row(&sha, "fix(blur): line 2")));
}

#[test]
fn port_follows_a_rename_in_a_blob_less_clone_reading_only_the_blobs_it_needs() {
    let f = PortFixture::new("port-rename-blob-less");
    f.write(&f.clone, "crates/algo/src/blur.rs", &blur(&[(18, "old 18")]));
    f.commit_upstream("blur: a change undone later");
    let old = git(&f.clone, &["rev-parse", "HEAD:crates/algo/src/blur.rs"]);
    f.write(&f.clone, "crates/algo/src/blur.rs", &blur(&[]));
    f.commit_upstream("blur: undo it");
    f.rename_upstream("crates/algo/src/blur.rs", "crates/algo/src/filters/blur.rs");
    f.commit_upstream("refactor: move blur under filters");
    f.write(&f.clone, "crates/algo/src/filters/blur.rs", &blur(&[(2, "upstream 2")]));
    let sha = f.commit_upstream("fix(blur): line 2");
    f.blob_less();

    assert_eq!(f.port(&sha, PortMode::Apply), PortStatus::Applied);
    assert_eq!(git(&f.ours, &["show", ":crates/pc-algo/src/blur.rs"]), blur(&[(2, "upstream 2")]).trim_end());
    // The history before the rename says nothing about it, so its blobs stay on the remote.
    assert!(!f.has_blob(&old));
}

#[test]
fn port_places_a_new_file_in_a_renamed_directory_beside_ours() {
    let f = PortFixture::new("port-rename-dir");
    f.rename_upstream("crates/algo/src/blur.rs", "crates/algo/src/filters/blur.rs");
    f.commit_upstream("refactor: move blur under filters");
    f.write(&f.clone, "crates/algo/src/filters/blur.rs", &blur(&[(2, "upstream 2")]));
    f.write(&f.clone, "crates/algo/src/filters/blur/edge_tests.rs", "edges\n");
    let sha = f.commit_upstream("fix(blur): edges");

    assert_eq!(f.port(&sha, PortMode::Apply), PortStatus::Applied);
    assert_eq!(git(&f.ours, &["diff", "--cached", "--name-only"]), "crates/pc-algo/src/blur.rs\ncrates/pc-algo/src/blur/edge_tests.rs");
    assert_eq!(f.read("crates/pc-algo/src/blur/edge_tests.rs"), "edges\n");
}

#[test]
fn has_path_fails_on_a_revision_git_cannot_read() {
    use super::super::git::has_path;
    let f = PortFixture::new("has-path-bad-rev");
    assert!(has_path(&f.clone, "HEAD", "crates/algo/").unwrap());
    assert!(!has_path(&f.clone, "HEAD", "crates/gone").unwrap());
    // A rename check that cannot read the tree must not answer "absent" and skip its refusal.
    let root = git(&f.clone, &["rev-list", "--max-parents=0", "HEAD"]);
    let err = has_path(&f.clone, &format!("{root}^"), "crates/algo").unwrap_err();
    assert!(format!("{err:#}").contains("ls-tree"), "{err:#}");
}

#[test]
fn port_refuses_a_rename_history_that_matches_two_files_of_ours() {
    let f = PortFixture::new("port-rename-ambiguous");
    f.write(&f.ours, "crates/pc-algo/src/smooth.rs", &blur(&[]));
    f.commit_ours("a second copy");
    f.rename_upstream("crates/algo/src/blur.rs", "crates/algo/src/smooth.rs");
    f.commit_upstream("rename blur to smooth");
    f.rename_upstream("crates/algo/src/smooth.rs", "crates/algo/src/filters/smooth.rs");
    f.commit_upstream("move smooth under filters");
    f.write(&f.clone, "crates/algo/src/filters/smooth.rs", &blur(&[(2, "upstream 2")]));
    let sha = f.commit_upstream("fix(smooth): line 2");

    let why = f.refused(&sha, PortMode::Apply);
    assert!(why.contains("crates/algo/src/smooth.rs (our crates/pc-algo/src/smooth.rs)"), "{why}");
    assert!(why.contains("crates/algo/src/blur.rs (our crates/pc-algo/src/blur.rs)"), "{why}");
    assert_eq!(git(&f.ours, &["status", "--porcelain", "--untracked-files=all"]), "");
    assert_eq!(f.read("docs/PORTS.md"), PORTS_INTRO);
}

/// Refuses `sha` with a reason holding `want`, writing nothing.
fn assert_refused_clean(f: &PortFixture, sha: &str, want: &str) {
    let why = f.refused(sha, PortMode::Apply);
    assert!(why.contains(want), "{why}");
    assert_eq!(git(&f.ours, &["status", "--porcelain", "--untracked-files=all"]), "");
    assert_eq!(f.read("docs/PORTS.md"), PORTS_INTRO);
}

#[test]
fn port_does_not_follow_an_upstream_copy_to_its_source() {
    let f = PortFixture::new("port-copy");
    f.write(&f.clone, "crates/algo/src/sharpen.rs", &blur(&[]));
    f.commit_upstream("sharpen starts as a copy of blur");
    f.write(&f.clone, "crates/algo/src/sharpen.rs", &blur(&[(2, "sharpen 2")]));
    let sha = f.commit_upstream("fix(sharpen): line 2");
    assert_refused_clean(&f, &sha, "we have no crates/pc-algo/src/sharpen.rs");

    // Still a copy, not a rename, once its source is gone.
    std::fs::remove_file(f.clone.join("crates/algo/src/blur.rs")).unwrap();
    f.commit_upstream("drop blur");
    f.write(&f.clone, "crates/algo/src/sharpen.rs", &blur(&[(2, "sharpen 2"), (3, "sharpen 3")]));
    let sha = f.commit_upstream("fix(sharpen): line 3");
    assert_refused_clean(&f, &sha, "we have no crates/pc-algo/src/sharpen.rs");
}

#[test]
fn port_does_not_follow_to_a_name_the_upstream_still_uses() {
    let f = PortFixture::new("port-rename-reused");
    f.rename_upstream("crates/algo/src/blur.rs", "crates/algo/src/filters/blur.rs");
    f.write(&f.clone, "crates/algo/src/blur.rs", "pub use crate::filters::blur::*;\n");
    f.commit_upstream("refactor: move blur under filters, keep a shim");
    f.write(&f.clone, "crates/algo/src/blur.rs", "pub use crate::filters::blur::blur;\n");
    f.write(&f.clone, "crates/algo/src/filters/blur.rs", &blur(&[(2, "upstream 2")]));
    let sha = f.commit_upstream("fix(blur): line 2");

    assert_refused_clean(&f, &sha, "we have no crates/pc-algo/src/filters/blur.rs");
}

#[test]
fn port_refuses_two_changes_that_land_on_one_file_of_ours() {
    let f = PortFixture::new("port-rename-collide");
    f.rename_upstream("crates/algo/src/blur.rs", "crates/algo/src/filters/blur.rs");
    f.commit_upstream("refactor: move blur under filters");
    f.write(&f.clone, "crates/algo/src/blur.rs", "pub use crate::filters::blur::*;\n");
    f.write(&f.clone, "crates/algo/src/filters/blur.rs", &blur(&[(2, "upstream 2")]));
    let sha = f.commit_upstream("fix(blur): line 2, add a shim");

    assert_refused_clean(&f, &sha, "crates/algo/src/blur.rs and crates/algo/src/filters/blur.rs both land on our crates/pc-algo/src/blur.rs");
}

const FOLLOWED_BLUR: &str = "followed upstream rename crates/algo/src/blur.rs -> crates/algo/src/filters/blur.rs";

#[test]
fn port_keeps_the_renames_it_followed_when_it_refuses() {
    let f = PortFixture::new("port-verdict-followed");
    f.rename_upstream("crates/algo/src/blur.rs", "crates/algo/src/filters/blur.rs");
    f.commit_upstream("refactor: move blur under filters");
    f.write(&f.clone, "crates/algo/src/blur.rs", "pub use crate::filters::blur::*;\n");
    f.write(&f.clone, "crates/algo/src/filters/blur.rs", &blur(&[(2, "upstream 2")]));
    let sha = f.commit_upstream("fix(blur): line 2, add a shim");

    let verdict = f.verdict(&sha, PortMode::Apply, &PortOptions::default()).unwrap();
    assert!(matches!(&verdict.outcome, Outcome::Refused(why) if why.contains("both land on our crates/pc-algo/src/blur.rs")), "{verdict:?}");
    assert!(verdict.plan.is_none(), "{verdict:?}");
    assert_eq!(verdict.found(), [FOLLOWED_BLUR]);
}

/// A fixture whose last upstream commit fixes the moved blur.rs, deletes old.rs (still the
/// upstream's file in ours) and changes the skipped docs/notes.md.
fn fixture_with_followed_fix_and_delete(name: &str) -> (PortFixture, String) {
    let f = PortFixture::new(name);
    f.write(&f.clone, "crates/algo/src/old.rs", "old\n");
    f.commit_upstream("add old");
    f.write(&f.ours, "crates/pc-algo/src/old.rs", "old\n");
    f.commit_ours("take old");
    f.rename_upstream("crates/algo/src/blur.rs", "crates/algo/src/filters/blur.rs");
    f.commit_upstream("refactor: move blur under filters");
    f.write(&f.clone, "crates/algo/src/filters/blur.rs", &blur(&[(2, "upstream 2")]));
    std::fs::remove_file(f.clone.join("crates/algo/src/old.rs")).unwrap();
    f.write(&f.clone, "docs/notes.md", "more notes\n");
    let sha = f.commit_upstream("fix(blur): line 2, drop old");
    (f, sha)
}

#[test]
fn port_sets_the_plan_only_once_every_path_is_placed() {
    let (f, sha) = fixture_with_followed_fix_and_delete("port-verdict-plan");
    f.write(&f.ours, "scratch.txt", "untracked");
    let dirty = f.verdict(&sha, PortMode::Apply, &PortOptions::default()).unwrap();
    assert!(matches!(&dirty.outcome, Outcome::Refused(why) if why.contains("the working tree has changes")), "{dirty:?}");
    assert!(dirty.plan.is_none() && dirty.followed.is_empty(), "{dirty:?}");
    std::fs::remove_file(f.ours.join("scratch.txt")).unwrap();

    let found = [
        FOLLOWED_BLUR,
        "dropped: docs/notes.md",
        "M crates/algo/src/filters/blur.rs -> crates/pc-algo/src/blur.rs (ours is still the upstream's file)",
        "D crates/algo/src/old.rs -> crates/pc-algo/src/old.rs (deletes our file, which is still the upstream's)",
    ];
    let refused = f.verdict(&sha, PortMode::Apply, &PortOptions::default()).unwrap();
    assert!(matches!(&refused.outcome, Outcome::Refused(why) if why.contains("--allow-delete")), "{refused:?}");
    assert!(refused.plan.is_some(), "{refused:?}");
    assert_eq!(refused.found(), found);
    assert_eq!(git(&f.ours, &["status", "--porcelain", "--untracked-files=all"]), "");

    let applied = f.verdict(&sha, PortMode::Apply, &PortOptions { allow_delete: true, ..Default::default() }).unwrap();
    assert!(matches!(&applied.outcome, Outcome::Applied { .. }), "{applied:?}");
    assert_eq!(applied.found(), found);
}

#[test]
fn port_errors_say_what_it_had_found() {
    let (f, sha) = fixture_with_followed_fix_and_delete("port-verdict-error");
    f.write(&f.ours, "docs/PORTS.md", &format!("{PORTS_INTRO}\n{COMMIT_SECTION}\n\nNo table.\n"));
    f.commit_ours("a commit section without its table");

    let err = f.verdict(&sha, PortMode::Apply, &PortOptions::default()).unwrap_err();
    assert_eq!(format!("{err:#}"), format!("{FOLLOWED_BLUR}\ndropped: docs/notes.md\nport failed: docs/PORTS.md has no table under {COMMIT_SECTION}"));
}

/// `blur` with lines 7 and on replaced by `word`: a different file that starts the same way.
fn lookalike(word: &str) -> String {
    (1..=20).map(|i| if i <= 6 { format!("line {i}\n") } else { format!("{word} {i}\n") }).collect()
}

#[test]
fn port_stops_following_at_the_creation_of_the_file() {
    let f = PortFixture::new("port-rename-recreated");
    f.rename_upstream("crates/algo/src/blur.rs", "crates/algo/src/filters/blur.rs");
    f.commit_upstream("refactor: move blur under filters");
    std::fs::remove_file(f.clone.join("crates/algo/src/filters/blur.rs")).unwrap();
    f.commit_upstream("drop blur");
    f.write(&f.clone, "crates/algo/src/filters/blur.rs", &lookalike("unrelated"));
    f.commit_upstream("a new, unrelated filters/blur.rs");
    f.write(&f.clone, "crates/algo/src/filters/blur.rs", &lookalike("unrelated").replace("line 2\n", "upstream 2\n"));
    let sha = f.commit_upstream("fix(filters/blur): line 2");

    assert_refused_clean(&f, &sha, "we have no crates/pc-algo/src/filters/blur.rs");
}

#[test]
fn port_refuses_a_name_the_upstream_used_again_after_renaming_it_away() {
    let f = PortFixture::new("port-rename-reused-gone");
    f.rename_upstream("crates/algo/src/blur.rs", "crates/algo/src/filters/blur.rs");
    f.commit_upstream("refactor: move blur under filters");
    f.write(&f.clone, "crates/algo/src/blur.rs", &lookalike("shim"));
    f.commit_upstream("a new, different blur.rs");
    f.write(&f.ours, "crates/pc-algo/src/blur.rs", &lookalike("shim"));
    f.commit_ours("take the new blur.rs");
    std::fs::remove_file(f.clone.join("crates/algo/src/blur.rs")).unwrap();
    f.commit_upstream("drop the new blur.rs");
    f.write(&f.clone, "crates/algo/src/filters/blur.rs", &blur(&[(2, "upstream 2")]));
    let sha = f.commit_upstream("fix(filters/blur): line 2");

    assert_refused_clean(&f, &sha, "then used that name again");
    assert_eq!(f.read("crates/pc-algo/src/blur.rs"), lookalike("shim"));
}

/// Upstream changes blur on a branch cut before it moves blur under filters, then merges it.
fn fixture_with_branch_merged_past_a_rename(name: &str) -> PortFixture {
    let f = PortFixture::new(name);
    git(&f.clone, &["checkout", "--quiet", "-b", "side"]);
    f.write(&f.clone, "crates/algo/src/blur.rs", &blur(&[(18, "side 18")]));
    f.commit_upstream("blur: line 18, on a branch");
    git(&f.clone, &["checkout", "--quiet", "main"]);
    f.rename_upstream("crates/algo/src/blur.rs", "crates/algo/src/filters/blur.rs");
    f.commit_upstream("refactor: move blur under filters");
    f.merge_upstream("side");
    f
}

#[test]
fn port_follows_a_rename_past_a_merge_of_a_branch_cut_before_it() {
    let f = fixture_with_branch_merged_past_a_rename("port-rename-merged-branch");
    f.write(&f.clone, "crates/algo/src/filters/blur.rs", &blur(&[(2, "upstream 2"), (18, "side 18")]));
    let sha = f.commit_upstream("fix(blur): line 2");

    assert_eq!(f.port(&sha, PortMode::Apply), PortStatus::Applied);
    assert_eq!(git(&f.ours, &["show", ":crates/pc-algo/src/blur.rs"]), blur(&[(2, "upstream 2")]).trim_end());
}

#[test]
fn port_refuses_a_name_used_again_on_the_main_line_after_a_merge_of_a_branch_cut_before_the_rename() {
    let f = fixture_with_branch_merged_past_a_rename("port-rename-merged-then-reused");
    f.write(&f.clone, "crates/algo/src/blur.rs", &lookalike("shim"));
    let reuse = f.commit_upstream("a new, different blur.rs");
    f.write(&f.ours, "crates/pc-algo/src/blur.rs", &lookalike("shim"));
    f.commit_ours("take the new blur.rs");
    std::fs::remove_file(f.clone.join("crates/algo/src/blur.rs")).unwrap();
    f.commit_upstream("drop the new blur.rs");
    f.write(&f.clone, "crates/algo/src/filters/blur.rs", &blur(&[(2, "upstream 2"), (18, "side 18")]));
    let sha = f.commit_upstream("fix(blur): line 2");

    assert_refused_clean(&f, &sha, &format!("then used that name again ({})", &reuse[..7]));
}

/// A branch renames blur.rs under filters/ at `rename_ts`, while main, from `main_ts`, drops
/// blur.rs, adds a different file under that name (which we take) and drops it again; after
/// the merge, a fix to filters/blur.rs. Returns the fix and the commit that reused the name.
fn fixture_with_name_reused_on_main_beside_a_branch_rename(name: &str, rename_ts: u64, main_ts: u64) -> (PortFixture, String, String) {
    let f = PortFixture::new(name);
    git(&f.clone, &["checkout", "--quiet", "-b", "side"]);
    f.rename_upstream("crates/algo/src/blur.rs", "crates/algo/src/filters/blur.rs");
    f.commit_upstream_at("refactor: move blur under filters, on a branch", rename_ts);
    git(&f.clone, &["checkout", "--quiet", "main"]);
    std::fs::remove_file(f.clone.join("crates/algo/src/blur.rs")).unwrap();
    f.commit_upstream_at("drop blur", main_ts);
    f.write(&f.clone, "crates/algo/src/blur.rs", &lookalike("shim"));
    let reuse = f.commit_upstream_at("a new, different blur.rs", main_ts + 10);
    f.write(&f.ours, "crates/pc-algo/src/blur.rs", &lookalike("shim"));
    f.commit_ours("take the new blur.rs");
    std::fs::remove_file(f.clone.join("crates/algo/src/blur.rs")).unwrap();
    f.commit_upstream_at("drop the new blur.rs", main_ts + 20);
    // A hand resolution keeping the branch's tree.
    let tree = git(&f.clone, &["rev-parse", "side^{tree}"]);
    let merge = git(&f.clone, &["commit-tree", &tree, "-p", "main", "-p", "side", "-m", "Merge side"]);
    git(&f.clone, &["reset", "--quiet", "--hard", &merge]);
    f.write(&f.clone, "crates/algo/src/filters/blur.rs", &blur(&[(2, "upstream 2")]));
    let sha = f.commit_upstream_at("fix(filters/blur): line 2", main_ts.max(rename_ts) + 100);
    (f, sha, reuse)
}

#[test]
fn port_refuses_a_name_reused_on_main_after_a_rename_on_a_branch() {
    let (f, sha, reuse) = fixture_with_name_reused_on_main_beside_a_branch_rename("port-reused-after-branch-rename", 1_800_000_000, 1_900_000_000);
    assert_refused_clean(&f, &sha, &format!("then used that name again ({})", &reuse[..7]));
}

#[test]
fn port_refuses_a_name_reused_on_main_before_a_rename_on_a_branch() {
    // `git log --follow` meets the main line's blur.rs first here, so either check may catch it.
    let (f, sha, _) = fixture_with_name_reused_on_main_beside_a_branch_rename("port-reused-before-branch-rename", 1_950_000_000, 1_900_000_000);
    assert_refused_clean(&f, &sha, "our crates/pc-algo/src/blur.rs may be");
}

#[test]
fn port_refuses_a_name_that_held_another_file_before_the_renamed_one() {
    let f = PortFixture::new("port-rename-reused-before");
    std::fs::remove_file(f.clone.join("crates/algo/src/blur.rs")).unwrap();
    f.commit_upstream("drop blur");
    f.write(&f.clone, "crates/algo/src/blur.rs", &lookalike("other"));
    f.commit_upstream("a new, different blur.rs");
    f.rename_upstream("crates/algo/src/blur.rs", "crates/algo/src/filters/blur.rs");
    f.commit_upstream("refactor: move the new blur under filters");
    f.write(&f.clone, "crates/algo/src/filters/blur.rs", &lookalike("other").replace("line 2\n", "upstream 2\n"));
    let sha = f.commit_upstream("fix(filters/blur): line 2");

    assert_refused_clean(&f, &sha, "crates/algo/src/blur.rs held another file before");
    assert!(f.refused(&sha, PortMode::Record).contains("held another file before"));
    assert_eq!(f.read("docs/PORTS.md"), PORTS_INTRO);
}

#[test]
fn port_refuses_a_new_file_when_the_upstream_moved_one_into_a_directory_it_had() {
    let f = PortFixture::new("port-rename-into-sibling");
    f.write(&f.clone, "crates/algo/src/ops/gauss.rs", &lookalike("gauss"));
    f.write(&f.clone, "crates/algo/src/filters/sharpen.rs", "sharpen\n");
    f.commit_upstream("add gauss and sharpen");
    f.write(&f.ours, "crates/pc-algo/src/ops/gauss.rs", &lookalike("gauss"));
    f.commit_ours("take gauss only");
    f.rename_upstream("crates/algo/src/ops/gauss.rs", "crates/algo/src/filters/gauss.rs");
    f.commit_upstream("refactor: move gauss next to sharpen");
    f.write(&f.clone, "crates/algo/src/filters/gauss.rs", &lookalike("gauss").replace("line 2\n", "upstream 2\n"));
    f.write(&f.clone, "crates/algo/src/filters/common.rs", "common\n");
    let sha = f.commit_upstream("fix(filters): shared helper");

    assert_refused_clean(
        &f,
        &sha,
        "crates/algo/src/filters/common.rs: upstream moved files from crates/algo/src/ops/ into crates/algo/src/filters/, which it already had",
    );
}

#[test]
fn port_refuses_a_new_file_when_the_upstream_moved_one_into_a_subdirectory_it_had() {
    let f = PortFixture::new("port-rename-into-nested");
    f.write(&f.clone, "crates/algo/src/filters/sharpen.rs", "sharpen\n");
    f.commit_upstream("add sharpen");
    f.rename_upstream("crates/algo/src/blur.rs", "crates/algo/src/filters/blur.rs");
    f.commit_upstream("refactor: move blur next to sharpen");
    f.write(&f.clone, "crates/algo/src/filters/blur.rs", &blur(&[(2, "upstream 2")]));
    f.write(&f.clone, "crates/algo/src/filters/common.rs", "common\n");
    let sha = f.commit_upstream("fix(filters): shared helper");

    assert_refused_clean(&f, &sha, "into crates/algo/src/filters/, which it already had");
}

#[test]
fn port_places_a_new_file_by_the_map_in_a_directory_we_share() {
    let f = PortFixture::new("port-rename-shared-dir");
    f.write(&f.clone, "crates/algo/src/filters/sharpen.rs", "sharpen\n");
    f.commit_upstream("add sharpen");
    f.write(&f.ours, "crates/pc-algo/src/filters/sharpen.rs", "sharpen\n");
    f.commit_ours("take sharpen");
    f.rename_upstream("crates/algo/src/blur.rs", "crates/algo/src/filters/blur.rs");
    f.commit_upstream("refactor: move blur next to sharpen");
    f.write(&f.clone, "crates/algo/src/filters/blur.rs", &blur(&[(2, "upstream 2")]));
    f.write(&f.clone, "crates/algo/src/filters/common.rs", "common\n");
    let sha = f.commit_upstream("fix(filters): shared helper");

    assert_eq!(f.port(&sha, PortMode::Apply), PortStatus::Applied);
    assert_eq!(git(&f.ours, &["diff", "--cached", "--name-only"]), "crates/pc-algo/src/blur.rs\ncrates/pc-algo/src/filters/common.rs");
}

#[test]
fn port_refuses_a_new_file_when_the_upstream_moved_only_part_of_a_directory() {
    let f = PortFixture::new("port-rename-part-dir");
    f.write(&f.clone, "crates/algo/src/common.rs", "src common\n");
    f.commit_upstream("add src/common");
    f.write(&f.ours, "crates/pc-algo/src/common.rs", "src common\n");
    f.commit_ours("take common");
    f.rename_upstream("crates/algo/src/blur.rs", "crates/algo/src/filters/blur.rs");
    f.commit_upstream("refactor: move blur under filters");
    f.write(&f.clone, "crates/algo/src/filters/blur.rs", &blur(&[(2, "upstream 2")]));
    f.write(&f.clone, "crates/algo/src/filters/common.rs", "filters common\n");
    let sha = f.commit_upstream("fix(filters): helper");

    assert_refused_clean(&f, &sha, "crates/algo/src/filters/common.rs: upstream moved files from crates/algo/src/ into crates/algo/src/filters/");
}

#[test]
fn port_refuses_a_followed_new_file_that_lands_on_a_file_of_ours() {
    let f = PortFixture::new("port-rename-dir-collide");
    f.write(&f.ours, "crates/pc-algo/src/common.rs", "our own common\n");
    f.commit_ours("our own file");
    f.rename_upstream("crates/algo/src/blur.rs", "crates/algo/src/filters/blur.rs");
    f.commit_upstream("refactor: move blur under filters");
    f.write(&f.clone, "crates/algo/src/filters/blur.rs", &blur(&[(2, "upstream 2")]));
    f.write(&f.clone, "crates/algo/src/filters/common.rs", "filters common\n");
    let sha = f.commit_upstream("fix(filters): helper");

    assert_refused_clean(&f, &sha, "lands on our crates/pc-algo/src/common.rs, which we already have");
}

/// `blur` with lines 11 and on replaced by `word`: half of it shared with `blur`.
fn half(word: &str) -> String {
    (1..=20).map(|i| if i <= 10 { format!("line {i}\n") } else { format!("{word} {i}\n") }).collect()
}

/// Upstream adds `s.rs` and `q.rs`, we take both, and upstream renames `s.rs` to `p.rs`.
fn fixture_with_s_renamed_to_p(name: &str) -> PortFixture {
    let f = PortFixture::new(name);
    f.write(&f.clone, "crates/algo/src/s.rs", &half("s"));
    f.write(&f.clone, "crates/algo/src/q.rs", &half("q"));
    f.commit_upstream("add s and q");
    f.write(&f.ours, "crates/pc-algo/src/s.rs", &half("s"));
    f.write(&f.ours, "crates/pc-algo/src/q.rs", &half("q"));
    f.commit_ours("take s and q");
    f.rename_upstream("crates/algo/src/s.rs", "crates/algo/src/p.rs");
    f.commit_upstream("rename s to p");
    f
}

#[test]
fn port_refuses_to_follow_past_a_file_moved_over_the_name() {
    let f = fixture_with_s_renamed_to_p("port-rename-overwritten");
    f.rename_upstream("crates/algo/src/q.rs", "crates/algo/src/p.rs");
    let over = f.commit_upstream("git mv -f q p: p is now q");
    f.write(&f.clone, "crates/algo/src/p.rs", &half("q").replace("line 2\n", "upstream 2\n"));
    let sha = f.commit_upstream("fix(p): line 2");

    assert_refused_clean(&f, &sha, &format!("upstream overwrote crates/algo/src/p.rs with crates/algo/src/q.rs in {over}"));
}

#[test]
fn port_refuses_to_follow_a_file_the_commit_moves_over_the_name() {
    let f = fixture_with_s_renamed_to_p("port-rename-overwrites");
    f.rename_upstream("crates/algo/src/q.rs", "crates/algo/src/p.rs");
    f.write(&f.clone, "crates/algo/src/p.rs", &half("q").replace("line 2\n", "upstream 2\n"));
    let sha = f.commit_upstream("git mv -f q p, and fix line 2");

    match f.port_with(&sha, PortMode::Apply, &PortOptions { allow_delete: true, ..Default::default() }) {
        PortStatus::Refused(why) => assert!(why.contains(&format!("upstream overwrote crates/algo/src/p.rs with crates/algo/src/q.rs in {sha}")), "{why}"),
        other => panic!("expected a refusal, got {other:?}"),
    }
    assert_eq!(git(&f.ours, &["status", "--porcelain", "--untracked-files=all"]), "");
}

#[test]
fn port_refuses_to_follow_past_a_swap_of_two_files() {
    let f = PortFixture::new("port-rename-swapped");
    let (z, a) = (blur(&[(20, "zee 20")]), blur(&[(19, "ay 19")]));
    f.write(&f.clone, "crates/algo/src/z.rs", &z);
    f.write(&f.clone, "crates/algo/src/a.rs", &a);
    f.commit_upstream("add z and a");
    f.write(&f.ours, "crates/pc-algo/src/z.rs", &z);
    f.write(&f.ours, "crates/pc-algo/src/a.rs", &a);
    f.commit_ours("take z and a");
    f.rename_upstream("crates/algo/src/z.rs", "crates/algo/src/b.rs");
    f.commit_upstream("rename z to b");
    f.write(&f.clone, "crates/algo/src/a.rs", &z);
    f.write(&f.clone, "crates/algo/src/b.rs", &a);
    let swap = f.commit_upstream("swap a and b");
    f.write(&f.clone, "crates/algo/src/b.rs", &a.replace("line 2\n", "fix 2\n"));
    let sha = f.commit_upstream("fix(b): line 2");

    assert_refused_clean(&f, &sha, &format!("upstream overwrote crates/algo/src/b.rs with crates/algo/src/a.rs in {swap}"));
}

#[test]
fn port_refuses_to_follow_past_a_rewrite_in_place() {
    let f = PortFixture::new("port-rename-rewritten");
    f.rename_upstream("crates/algo/src/blur.rs", "crates/algo/src/b.rs");
    f.commit_upstream("rename blur to b");
    f.write(&f.clone, "crates/algo/src/b.rs", &lookalike("new"));
    let rewrite = f.commit_upstream("b is now another file");
    assert_refused_clean(&f, &rewrite, &format!("upstream rewrote crates/algo/src/b.rs in {rewrite}"));

    f.write(&f.clone, "crates/algo/src/b.rs", &lookalike("new").replace("line 2\n", "fix 2\n"));
    let sha = f.commit_upstream("fix(b): line 2");
    assert_refused_clean(&f, &sha, &format!("upstream rewrote crates/algo/src/b.rs in {rewrite}"));
}

#[test]
fn port_refuses_to_follow_a_copy_made_while_its_source_was_renamed() {
    let f = PortFixture::new("port-rename-and-copy");
    f.rename_upstream("crates/algo/src/blur.rs", "crates/algo/src/a2.rs");
    f.write(&f.clone, "crates/algo/src/b.rs", &blur(&[]));
    let split = f.commit_upstream("rename blur to a2, copy it to b");
    f.write(&f.clone, "crates/algo/src/b.rs", &blur(&[(2, "fix 2")]));
    let sha = f.commit_upstream("fix(b): line 2");
    assert_refused_clean(&f, &sha, &format!("in {split} upstream's crates/algo/src/blur.rs became"));

    // Which of the two continues blur.rs is a guess, so a fix to a2.rs is refused too.
    git(&f.clone, &["reset", "--quiet", "--hard", &split]);
    f.write(&f.clone, "crates/algo/src/a2.rs", &blur(&[(2, "fix 2")]));
    let sha = f.commit_upstream("fix(a2): line 2");
    assert_refused_clean(&f, &sha, &format!("in {split} upstream's crates/algo/src/blur.rs became"));
}

/// Upstream adds `a/x.rs` (a copy of blur) and `a/y.rs`, and we take both.
fn fixture_with_dir_a(name: &str) -> PortFixture {
    let f = PortFixture::new(name);
    f.write(&f.clone, "crates/algo/src/a/x.rs", &blur(&[]));
    f.write(&f.clone, "crates/algo/src/a/y.rs", "y\n");
    f.commit_upstream("add a/");
    f.write(&f.ours, "crates/pc-algo/src/a/x.rs", &blur(&[]));
    f.write(&f.ours, "crates/pc-algo/src/a/y.rs", "y\n");
    f.commit_ours("take a/");
    f
}

/// Upstream fixes `c/x.rs` and adds `c/mod.rs` beside it.
fn commit_fix_in_c(f: &PortFixture) -> String {
    f.write(&f.clone, "crates/algo/src/c/x.rs", &blur(&[(2, "upstream 2")]));
    f.write(&f.clone, "crates/algo/src/c/mod.rs", "pub mod x;\n");
    f.commit_upstream("fix(c): x, and a mod.rs")
}

#[test]
fn port_refuses_a_new_file_when_the_upstream_moved_the_directory_in_two_steps_and_part_of_it_in_the_second() {
    let f = fixture_with_dir_a("port-rename-two-hops");
    f.rename_upstream("crates/algo/src/a", "crates/algo/src/b");
    f.commit_upstream("move a/ to b/");
    f.rename_upstream("crates/algo/src/b/x.rs", "crates/algo/src/c/x.rs");
    f.commit_upstream("move only x into a new c/");
    let sha = commit_fix_in_c(&f);

    assert_refused_clean(
        &f,
        &sha,
        "crates/algo/src/c/mod.rs: upstream moved files from crates/algo/src/a/ into crates/algo/src/c/ by way of crates/algo/src/b/",
    );
}

#[test]
fn port_refuses_a_new_file_when_the_upstream_split_a_directory() {
    let f = fixture_with_dir_a("port-rename-split");
    f.rename_upstream("crates/algo/src/a/x.rs", "crates/algo/src/c/x.rs");
    f.rename_upstream("crates/algo/src/a/y.rs", "crates/algo/src/d/y.rs");
    let split = f.commit_upstream("split a/ into c/ and d/");
    let sha = commit_fix_in_c(&f);

    assert_refused_clean(
        &f,
        &sha,
        &format!("crates/algo/src/c/mod.rs: upstream moved files from crates/algo/src/a/ into crates/algo/src/c/ in {split}, but not all of"),
    );

    // The same directory moved whole is followed.
    let f = fixture_with_dir_a("port-rename-whole");
    f.rename_upstream("crates/algo/src/a", "crates/algo/src/c");
    f.commit_upstream("move a/ to c/");
    let sha = commit_fix_in_c(&f);
    assert_eq!(f.port(&sha, PortMode::Apply), PortStatus::Applied);
    assert_eq!(git(&f.ours, &["diff", "--cached", "--name-status"]), "A\tcrates/pc-algo/src/a/mod.rs\nM\tcrates/pc-algo/src/a/x.rs");
}

#[test]
fn port_places_a_new_file_in_a_directory_moved_whole_on_a_branch_merged_later() {
    let f = fixture_with_dir_a("port-rename-dir-merged");
    git(&f.clone, &["checkout", "--quiet", "-b", "move"]);
    f.rename_upstream("crates/algo/src/a", "crates/algo/src/c");
    f.commit_upstream("move a/ to c/");
    git(&f.clone, &["checkout", "--quiet", "main"]);
    f.write(&f.clone, "docs/notes.md", "notes, meanwhile\n");
    f.commit_upstream("docs: meanwhile on main");
    // The merge's first parent predates the move, so against it the merge moves a/ again.
    f.merge_upstream("move");
    let sha = commit_fix_in_c(&f);

    assert_eq!(f.port(&sha, PortMode::Apply), PortStatus::Applied);
    assert_eq!(git(&f.ours, &["diff", "--cached", "--name-status"]), "A\tcrates/pc-algo/src/a/mod.rs\nM\tcrates/pc-algo/src/a/x.rs");
}

#[test]
fn port_refuses_a_new_file_in_a_subdirectory_moved_into_the_renamed_directory_later() {
    // Moved as it is, and moved with an edit, which only git's pairing by content finds; that
    // pairing reads blobs, so it runs in a blob-less clone.
    for edit in [None, Some("edited 2")] {
        let f = fixture_with_dir_a("port-rename-dir-then-subdir");
        f.write(&f.clone, "crates/algo/src/e/z.rs", &lookalike("z"));
        f.commit_upstream("add e/");
        f.write(&f.ours, "crates/pc-algo/src/e/z.rs", &lookalike("z"));
        f.commit_ours("take e/");
        f.rename_upstream("crates/algo/src/a", "crates/algo/src/c");
        f.commit_upstream("move a/ to c/");
        f.rename_upstream("crates/algo/src/e", "crates/algo/src/c/e");
        if let Some(line) = edit {
            f.write(&f.clone, "crates/algo/src/c/e/z.rs", &lookalike("z").replace("line 2", line));
        }
        let nested = f.commit_upstream("move e/ into c/e/");
        // c/e/new.rs sits beside our e/z.rs, not in our a/.
        f.write(&f.clone, "crates/algo/src/c/x.rs", &blur(&[(2, "upstream 2")]));
        f.write(&f.clone, "crates/algo/src/c/e/new.rs", "new beside z\n");
        let sha = f.commit_upstream("fix(c): x, and add e/new.rs");
        if edit.is_some() {
            f.blob_less();
        }

        assert_refused_clean(&f, &sha, &format!("crates/algo/src/c/e/new.rs: upstream moved crates/algo/src/e/z.rs into crates/algo/src/c/ in {nested}"));
    }
}

#[test]
fn port_refuses_to_follow_past_a_copy_of_an_untouched_file_over_the_name() {
    // s and q share 14 of 20 lines, so q's content still pairs with s's.
    let shared = |w: &str| -> String { (1..=20).map(|i| if i <= 14 { format!("line {i}\n") } else { format!("{w} {i}\n") }).collect() };
    let f = PortFixture::new("port-rename-copied-over");
    f.write(&f.clone, "crates/algo/src/s.rs", &shared("s"));
    f.write(&f.clone, "crates/algo/src/q.rs", &shared("q"));
    f.commit_upstream("add s and q");
    f.write(&f.ours, "crates/pc-algo/src/s.rs", &shared("s"));
    f.write(&f.ours, "crates/pc-algo/src/q.rs", &shared("q"));
    f.commit_ours("take s and q");
    f.rename_upstream("crates/algo/src/s.rs", "crates/algo/src/p.rs");
    f.commit_upstream("rename s to p");
    f.write(&f.clone, "crates/algo/src/p.rs", &shared("q"));
    let over = f.commit_upstream("cp q.rs p.rs: p is now a copy of q");
    f.write(&f.clone, "crates/algo/src/p.rs", &shared("q").replace("line 2\n", "upstream 2\n"));
    let sha = f.commit_upstream("fix(p): line 2");

    assert_refused_clean(&f, &sha, &format!("upstream overwrote crates/algo/src/p.rs with crates/algo/src/q.rs in {over}"));
}

#[test]
fn port_refuses_to_follow_one_of_two_identical_files_moved_in_one_commit() {
    let f = PortFixture::new("port-rename-identical");
    let module = "pub mod other;\npub use other::*;\n// shared header\n";
    let other = |w: &str| -> String { (1..=20).map(|i| format!("{w} line {i}\n")).collect() };
    for d in ["a", "b"] {
        f.write(&f.clone, &format!("crates/algo/src/{d}/mod.rs"), module);
        f.write(&f.clone, &format!("crates/algo/src/{d}/other.rs"), &other(d));
        f.write(&f.ours, &format!("crates/pc-algo/src/{d}/mod.rs"), module);
        f.write(&f.ours, &format!("crates/pc-algo/src/{d}/other.rs"), &other(d));
    }
    f.commit_upstream("add a/ and b/");
    f.commit_ours("take a/ and b/");
    f.rename_upstream("crates/algo/src/a", "crates/algo/src/z");
    f.rename_upstream("crates/algo/src/b", "crates/algo/src/y");
    let moved = f.commit_upstream("move a/ to z/ and b/ to y/");
    // git pairs the two mod.rs files by name order, not by directory: y/mod.rs comes from a/.
    f.write(&f.clone, "crates/algo/src/y/mod.rs", &module.replace("// shared header", "// y fix"));
    let sha = f.commit_upstream("fix(y): mod.rs");

    assert_refused_clean(&f, &sha, &format!("in {moved} upstream moved or deleted both crates/algo/src/a/mod.rs and crates/algo/src/b/mod.rs"));
}

#[cfg(unix)]
#[test]
fn port_refuses_to_follow_past_a_type_change() {
    let f = fixture_with_s_renamed_to_p("port-rename-type-change");
    let p = f.clone.join("crates/algo/src/p.rs");
    std::fs::remove_file(&p).unwrap();
    std::os::unix::fs::symlink("q.rs", &p).unwrap();
    f.commit_upstream("p.rs becomes a symlink to q.rs");
    std::fs::remove_file(&p).unwrap();
    f.write(&f.clone, "crates/algo/src/p.rs", &half("q"));
    let back = f.commit_upstream("p.rs is a file again, holding q's content");
    f.write(&f.clone, "crates/algo/src/p.rs", &half("q").replace("line 2\n", "upstream 2\n"));
    let sha = f.commit_upstream("fix(p): line 2");

    assert_refused_clean(&f, &sha, &format!("upstream changed the type of crates/algo/src/p.rs in {back}"));
}

/// Starts a merge of `branches` into the upstream's main branch and leaves it for the test to
/// resolve, conflicts and all.
fn start_merge(f: &PortFixture, branches: &[&str]) {
    git(&f.clone, &["checkout", "--quiet", "main"]);
    // A conflicted merge fails; the test writes the resolution.
    let _ = Command::new("git")
        .arg("-C")
        .arg(&f.clone)
        .args(["-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "merge", "--quiet", "--no-ff", "--no-commit"])
        .args(branches)
        .output()
        .unwrap();
}

#[test]
fn port_refuses_to_follow_past_a_merge_that_overwrites_the_name() {
    let f = fixture_with_s_renamed_to_p("port-rename-evil-merge");
    git(&f.clone, &["checkout", "--quiet", "-b", "side"]);
    f.write(&f.clone, "crates/algo/src/side.rs", "side\n");
    f.commit_upstream("side work");
    git(&f.clone, &["checkout", "--quiet", "main"]);
    f.write(&f.clone, "docs/notes.md", "main work\n");
    f.commit_upstream("main work");
    start_merge(&f, &["side"]);
    f.write(&f.clone, "crates/algo/src/p.rs", &half("q"));
    let merge = f.commit_upstream("Merge side, and p is now q");
    f.write(&f.clone, "crates/algo/src/p.rs", &half("q").replace("line 2\n", "upstream 2\n"));
    let sha = f.commit_upstream("fix(p): line 2");

    assert_refused_clean(&f, &sha, &format!("upstream overwrote crates/algo/src/p.rs with crates/algo/src/q.rs in merge {merge}"));
}

#[test]
fn port_refuses_to_follow_past_a_merge_that_moves_another_file_over_the_renamed_one() {
    let f = PortFixture::new("port-rename-evil-merge-move");
    f.write(&f.clone, "crates/algo/src/sharpen.rs", &half("sharpen"));
    f.commit_upstream_at("add sharpen", 1_900_000_000);
    f.write(&f.ours, "crates/pc-algo/src/sharpen.rs", &half("sharpen"));
    f.commit_ours("take sharpen");
    git(&f.clone, &["checkout", "--quiet", "-b", "side"]);
    f.rename_upstream("crates/algo/src/blur.rs", "crates/algo/src/filters/blur.rs");
    f.commit_upstream_at("move blur under filters", 1_900_000_100);
    git(&f.clone, &["checkout", "--quiet", "main"]);
    f.write(&f.clone, "docs/notes.md", "main work\n");
    f.commit_upstream_at("main work", 1_900_000_200);
    start_merge(&f, &["side"]);
    f.rename_upstream("crates/algo/src/sharpen.rs", "crates/algo/src/filters/blur.rs");
    let merge = f.commit_upstream_at("Merge side, and move sharpen over filters/blur.rs", 1_900_000_300);
    f.write(&f.clone, "crates/algo/src/filters/blur.rs", &half("sharpen").replace("line 2\n", "upstream 2\n"));
    let sha = f.commit_upstream_at("fix(filters/blur): line 2", 1_900_000_400);

    assert_refused_clean(&f, &sha, &format!("with crates/algo/src/sharpen.rs in merge {merge}"));
}

/// Commits all of the upstream's tree as a merge of `parents`, main being the first, and moves
/// main there. A test resolves the merge by hand: git leaves an octopus merge with conflicts
/// unrecorded.
fn commit_merge(f: &PortFixture, parents: &[&str], message: &str) -> String {
    git(&f.clone, &["add", "-A"]);
    let tree = git(&f.clone, &["write-tree"]);
    let mut args = vec!["commit-tree", tree.as_str(), "-m", message];
    for parent in parents {
        args.extend(["-p", parent]);
    }
    let merge = git(&f.clone, &args);
    git(&f.clone, &["reset", "--quiet", "--hard", &merge]);
    merge
}

/// Branch x renames blur.rs to f.rs at `blur_ts`, branch y renames sharpen.rs (which we have)
/// to f.rs at `sharpen_ts`, and the merge keeps sharpen's file with an edit: in one octopus
/// merge, or merging x and then y. Then a fix to f.rs. Returns the fix.
fn fixture_with_two_files_renamed_to_one_name(name: &str, blur_ts: u64, sharpen_ts: u64, octopus: bool) -> (PortFixture, String) {
    let f = PortFixture::new(name);
    f.write(&f.clone, "crates/algo/src/sharpen.rs", &half("sharpen"));
    f.commit_upstream_at("add sharpen", 1_900_000_000);
    f.write(&f.ours, "crates/pc-algo/src/sharpen.rs", &half("sharpen"));
    f.commit_ours("take sharpen");
    for (branch, from, ts) in [("x", "blur", blur_ts), ("y", "sharpen", sharpen_ts)] {
        git(&f.clone, &["checkout", "--quiet", "-b", branch, "main"]);
        f.rename_upstream(&format!("crates/algo/src/{from}.rs"), "crates/algo/src/f.rs");
        f.commit_upstream_at(&format!("{from} -> f"), ts);
    }
    let resolved = half("sharpen").replace("line 9\n", "merged 9\n");
    if octopus {
        start_merge(&f, &["x", "y"]);
    } else {
        git(&f.clone, &["checkout", "--quiet", "main"]);
        git(&f.clone, &["merge", "--quiet", "--no-ff", "-m", "Merge x", "x"]);
        start_merge(&f, &["y"]);
    }
    for leftover in ["blur.rs", "sharpen.rs", "f.rs~HEAD", "f.rs~x", "f.rs~y"] {
        let _ = std::fs::remove_file(f.clone.join("crates/algo/src").join(leftover));
    }
    f.write(&f.clone, "crates/algo/src/f.rs", &resolved);
    commit_merge(&f, if octopus { &["main", "x", "y"] } else { &["main", "y"] }, "Merge");
    f.write(&f.clone, "crates/algo/src/f.rs", &resolved.replace("line 2\n", "upstream 2\n"));
    let sha = f.commit_upstream_at("fix(f): line 2", 1_900_010_000);
    (f, sha)
}

#[test]
fn port_refuses_a_name_two_branches_renamed_two_files_to() {
    for (blur_ts, sharpen_ts) in [(1_900_000_200, 1_900_000_100), (1_900_000_100, 1_900_000_200)] {
        for octopus in [true, false] {
            let (f, sha) = fixture_with_two_files_renamed_to_one_name("port-rename-two-to-one", blur_ts, sharpen_ts, octopus);
            assert_refused_clean(&f, &sha, "which does not descend from");
        }
    }
}

#[test]
fn port_refuses_a_name_a_merged_branch_added_a_file_of_its_own_at() {
    // `git log --follow` meets the rename first when it is newer, the branch's p.rs otherwise.
    for (rename_ts, side_ts, want) in
        [(1_700_000_200, 1_700_000_100, "which does not descend from"), (1_700_000_100, 1_700_000_200, "we have no crates/pc-algo/src/p.rs")]
    {
        let f = PortFixture::new("port-rename-add-add");
        f.write(&f.clone, "crates/algo/src/s.rs", &half("s"));
        f.commit_upstream_at("add s", 1_700_000_000);
        f.write(&f.ours, "crates/pc-algo/src/s.rs", &half("s"));
        f.commit_ours("take s");
        git(&f.clone, &["branch", "side"]);
        f.rename_upstream("crates/algo/src/s.rs", "crates/algo/src/p.rs");
        f.commit_upstream_at("rename s to p", rename_ts);
        git(&f.clone, &["checkout", "--quiet", "side"]);
        f.write(&f.clone, "crates/algo/src/p.rs", &lookalike("side"));
        f.commit_upstream_at("side: a p.rs of its own", side_ts);
        start_merge(&f, &["side"]);
        // The merge keeps the branch's p.rs.
        f.write(&f.clone, "crates/algo/src/p.rs", &lookalike("side"));
        f.commit_upstream_at("Merge side", 1_700_000_500);
        f.write(&f.clone, "crates/algo/src/p.rs", &lookalike("side").replace("line 2\n", "upstream 2\n"));
        let sha = f.commit_upstream_at("fix(p): line 2", 1_700_000_600);

        assert_refused_clean(&f, &sha, want);
    }
}

/// Branches x and y rename blur.rs to a.rs and to b.rs, x at `x_ts` and y at `y_ts`, and the
/// merge keeps both: one octopus merge, or merging x and then y. Returns the merge.
fn fixture_with_blur_split_by_a_merge(name: &str, x_ts: u64, y_ts: u64, octopus: bool) -> (PortFixture, String) {
    let f = PortFixture::new(name);
    for (branch, to, ts) in [("x", "a", x_ts), ("y", "b", y_ts)] {
        git(&f.clone, &["checkout", "--quiet", "-b", branch, "main"]);
        f.rename_upstream("crates/algo/src/blur.rs", &format!("crates/algo/src/{to}.rs"));
        f.commit_upstream_at(&format!("blur -> {to}"), ts);
    }
    if octopus {
        start_merge(&f, &["x", "y"]);
    } else {
        f.merge_upstream("x");
        start_merge(&f, &["y"]);
    }
    let _ = std::fs::remove_dir_all(f.clone.join("crates/algo/src"));
    for half in ["a", "b"] {
        f.write(&f.clone, &format!("crates/algo/src/{half}.rs"), &blur(&[]));
    }
    let merge = commit_merge(&f, if octopus { &["main", "x", "y"] } else { &["main", "y"] }, "Merge: keep both a.rs and b.rs");
    (f, merge)
}

#[test]
fn port_refuses_to_follow_a_file_a_merge_split_in_two() {
    // The linear twin is port_refuses_to_follow_a_copy_made_while_its_source_was_renamed.
    for (x_ts, y_ts) in [(1_900_000_100, 1_900_000_200), (1_900_000_200, 1_900_000_100)] {
        for octopus in [false, true] {
            let (f, merge) = fixture_with_blur_split_by_a_merge("port-rename-split-by-merge", x_ts, y_ts, octopus);
            for half in ["b", "a"] {
                git(&f.clone, &["reset", "--quiet", "--hard", &merge]);
                f.write(&f.clone, &format!("crates/algo/src/{half}.rs"), &blur(&[(2, "fix 2")]));
                let sha = f.commit_upstream_at(&format!("fix({half}): line 2"), 1_900_010_000);
                assert_refused_clean(&f, &sha, "upstream also renamed or deleted crates/algo/src/blur.rs in");
            }
        }
    }
}

#[test]
fn port_refuses_a_new_file_in_a_directory_another_line_had_before_the_merge() {
    // The linear twin is port_refuses_a_new_file_when_the_upstream_moved_one_into_a_directory_it_had.
    for move_on_main in [false, true] {
        let f = fixture_with_dir_a("port-rename-dir-other-line");
        git(&f.clone, &["branch", "side"]);
        let (mover, adder) = if move_on_main { ("main", "side") } else { ("side", "main") };
        git(&f.clone, &["checkout", "--quiet", mover]);
        f.rename_upstream("crates/algo/src/a", "crates/algo/src/c");
        f.commit_upstream_at("move a/ to c/", 1_900_000_100);
        git(&f.clone, &["checkout", "--quiet", adder]);
        f.write(&f.clone, "crates/algo/src/c/w.rs", &lookalike("w"));
        let other = f.commit_upstream_at("a c/ of its own, which we never took", 1_900_000_200);
        f.merge_upstream("side");
        let sha = commit_fix_in_c(&f);

        assert_refused_clean(&f, &sha, &format!("crates/algo/src/c/mod.rs: upstream also had crates/algo/src/c/ in {}", &other[..12]));
    }
}

#[test]
fn port_refuses_a_new_file_in_a_directory_a_merge_split_in_two() {
    // Branch y moves all of a/ to d/; branch x moves it to c/, or only a/y.rs. The octopus
    // merge keeps both. Our a/ is as much upstream's c/ as its d/. Dates set the order `git
    // log --follow` walks the branches in; in one second it may meet a/'s creation first.
    for x_moves_whole in [true, false] {
        let f = fixture_with_dir_a("port-rename-dir-split-by-merge");
        git(&f.clone, &["checkout", "--quiet", "-b", "x", "main"]);
        if x_moves_whole {
            f.rename_upstream("crates/algo/src/a", "crates/algo/src/c");
        } else {
            f.rename_upstream("crates/algo/src/a/y.rs", "crates/algo/src/c/y.rs");
        }
        let x = f.commit_upstream_at("x: move a/ to c/", 1_900_000_100);
        git(&f.clone, &["checkout", "--quiet", "-b", "y", "main"]);
        f.rename_upstream("crates/algo/src/a", "crates/algo/src/d");
        f.commit_upstream_at("y: move a/ to d/", 1_900_000_200);
        start_merge(&f, &["x", "y"]);
        for dir in ["a", "c", "d"] {
            let _ = std::fs::remove_dir_all(f.clone.join("crates/algo/src").join(dir));
        }
        for file in ["d/x.rs", "d/y.rs", "c/y.rs"].into_iter().chain(x_moves_whole.then_some("c/x.rs")) {
            f.write(&f.clone, &format!("crates/algo/src/{file}"), &if file.ends_with("x.rs") { blur(&[]) } else { "y\n".to_string() });
        }
        commit_merge(&f, &["main", "x", "y"], "Merge x and y: keep c/ and d/");
        f.write(&f.clone, "crates/algo/src/d/x.rs", &blur(&[(2, "upstream 2")]));
        f.write(&f.clone, "crates/algo/src/d/mod.rs", "pub mod x;\n");
        let sha = f.commit_upstream_at("fix(d): x, and a mod.rs", 1_900_010_000);

        let want = if x_moves_whole {
            format!("crates/algo/src/d/x.rs: upstream also renamed or deleted crates/algo/src/a/x.rs in {}", &x[..12])
        } else {
            format!("crates/algo/src/d/mod.rs: upstream also moved or deleted files of crates/algo/src/a/ in {}", &x[..12])
        };
        assert_refused_clean(&f, &sha, &want);
    }
}

#[test]
fn port_refuses_a_name_a_merge_kept_after_the_rename() {
    // A branch cut before the rename makes blur.rs another file; the merge keeps both, and we
    // take the branch's blur.rs. Its line 2 matches the renamed file's, so the fix would apply.
    let f = PortFixture::new("port-rename-kept-by-merge");
    git(&f.clone, &["checkout", "--quiet", "-b", "side"]);
    f.write(&f.clone, "crates/algo/src/blur.rs", &lookalike("other"));
    f.commit_upstream("side: blur.rs is now another file");
    git(&f.clone, &["checkout", "--quiet", "main"]);
    f.rename_upstream("crates/algo/src/blur.rs", "crates/algo/src/filters/blur.rs");
    f.commit_upstream("move blur under filters");
    start_merge(&f, &["side"]);
    f.write(&f.clone, "crates/algo/src/filters/blur.rs", &blur(&[]));
    f.write(&f.clone, "crates/algo/src/blur.rs", &lookalike("other"));
    let merge = f.commit_upstream("Merge side, keeping both files");
    f.write(&f.ours, "crates/pc-algo/src/blur.rs", &lookalike("other"));
    f.commit_ours("take the new blur.rs");
    std::fs::remove_file(f.clone.join("crates/algo/src/blur.rs")).unwrap();
    f.commit_upstream("drop blur.rs");
    f.write(&f.clone, "crates/algo/src/filters/blur.rs", &blur(&[(2, "upstream 2")]));
    let sha = f.commit_upstream("fix(filters/blur): line 2");

    assert_refused_clean(&f, &sha, &format!("then used that name again ({})", &merge[..7]));
    assert_eq!(f.read("crates/pc-algo/src/blur.rs"), lookalike("other"));
}

/// Main renames blur.rs to b.rs at `rename_ts`. Branch y, cut before, deletes blur.rs at
/// `drop_ts` and renames sharpen.rs (which we have, and not blur.rs) to blur.rs at `take_ts`.
/// The merge resolves b.rs from blur's content, or keeps y's blur.rs beside it. Then a fix to
/// b.rs. Returns the fix.
fn fixture_with_a_name_taken_on_a_branch_cut_before_its_rename(
    name: &str,
    (rename_ts, drop_ts, take_ts): (u64, u64, u64),
    keep_both: bool,
) -> (PortFixture, String) {
    let f = PortFixture::new(name);
    f.write(&f.clone, "crates/algo/src/sharpen.rs", &half("sharpen"));
    f.commit_upstream_at("add sharpen", 1_900_000_000);
    f.write(&f.ours, "crates/pc-algo/src/sharpen.rs", &half("sharpen"));
    std::fs::remove_file(f.ours.join("crates/pc-algo/src/blur.rs")).unwrap();
    f.commit_ours("take sharpen, not blur");
    git(&f.clone, &["checkout", "--quiet", "-b", "y", "main"]);
    std::fs::remove_file(f.clone.join("crates/algo/src/blur.rs")).unwrap();
    f.commit_upstream_at("y: drop blur", drop_ts);
    f.rename_upstream("crates/algo/src/sharpen.rs", "crates/algo/src/blur.rs");
    f.commit_upstream_at("y: sharpen -> blur", take_ts);
    git(&f.clone, &["checkout", "--quiet", "main"]);
    f.rename_upstream("crates/algo/src/blur.rs", "crates/algo/src/b.rs");
    f.commit_upstream_at("blur -> b", rename_ts);
    start_merge(&f, &["y"]);
    let _ = std::fs::remove_dir_all(f.clone.join("crates/algo/src"));
    if keep_both {
        f.write(&f.clone, "crates/algo/src/b.rs", &blur(&[]));
        f.write(&f.clone, "crates/algo/src/blur.rs", &half("sharpen"));
    } else {
        f.write(&f.clone, "crates/algo/src/b.rs", &blur(&[(10, "merged 10")]));
    }
    f.commit_upstream_at("Merge y", 1_900_000_400);
    let b = std::fs::read_to_string(f.clone.join("crates/algo/src/b.rs")).unwrap();
    f.write(&f.clone, "crates/algo/src/b.rs", &b.replace("line 2\n", "upstream 2\n"));
    let sha = f.commit_upstream_at("fix(b): line 2", 1_900_010_000);
    (f, sha)
}

#[test]
fn port_does_not_follow_a_name_into_a_branch_that_took_it_beside_the_rename() {
    // `git log --follow` keeps one name for the whole walk: past main's rename of blur.rs it
    // meets y's rename of sharpen.rs to blur.rs, which is no part of b.rs's history.
    for dates in [(1_900_000_300, 1_900_000_250, 1_900_000_260), (1_900_000_300, 1_900_000_100, 1_900_000_200)] {
        for keep_both in [false, true] {
            let (f, sha) = fixture_with_a_name_taken_on_a_branch_cut_before_its_rename("port-rename-other-line", dates, keep_both);
            assert_refused_clean(&f, &sha, "crates/algo/src/b.rs: we have no crates/pc-algo/src/b.rs");
        }
    }
}

/// `mod.rs` of `dir`: `other.rs`'s module, its last line naming the directory.
fn module_named(dir: &str) -> String {
    let shared: String = (3..=10).map(|i| format!("// shared line {i}\n")).collect();
    format!("pub mod other;\npub use other::*;\n{shared}const DIR: &str = \"{dir}\";\n")
}

#[test]
fn port_refuses_to_follow_one_of_two_near_identical_files_moved_in_one_commit() {
    // a/mod.rs and b/mod.rs differ in one line, which the move sets to the new directory's
    // name: each new mod.rs is as like one old one as the other, and git pairs them by order:
    // a/mod.rs with y/mod.rs, and with c/mod.rs, the whole commit's pairing agreeing.
    let other = |w: &str| -> String { (1..=20).map(|i| format!("{w} other line {i}\n")).collect() };
    for (a_to, b_to) in [("z", "y"), ("d", "c")] {
        for fixed in [a_to, b_to] {
            let f = PortFixture::new("port-rename-near-twins");
            for d in ["a", "b"] {
                f.write(&f.clone, &format!("crates/algo/src/{d}/mod.rs"), &module_named(d));
                f.write(&f.clone, &format!("crates/algo/src/{d}/other.rs"), &other(d));
                f.write(&f.ours, &format!("crates/pc-algo/src/{d}/mod.rs"), &module_named(d));
                f.write(&f.ours, &format!("crates/pc-algo/src/{d}/other.rs"), &other(d));
            }
            f.commit_upstream("add a/ and b/");
            f.commit_ours("take a/ and b/");
            for (from, to) in [("a", a_to), ("b", b_to)] {
                f.rename_upstream(&format!("crates/algo/src/{from}"), &format!("crates/algo/src/{to}"));
                f.write(&f.clone, &format!("crates/algo/src/{to}/mod.rs"), &module_named(to));
            }
            let moved = f.commit_upstream("move a/ and b/, naming each mod.rs after its directory");
            f.write(&f.clone, &format!("crates/algo/src/{fixed}/mod.rs"), &module_named(fixed).replace("shared line 5", "fixed line 5"));
            let sha = f.commit_upstream("fix: line 5");

            assert_refused_clean(
                &f,
                &sha,
                &format!("in {moved} upstream moved or deleted both crates/algo/src/a/mod.rs and crates/algo/src/b/mod.rs, which are as like"),
            );
        }
    }
}

#[test]
fn port_follows_a_new_file_past_a_directory_of_ours_the_upstream_lacked_when_it_moved_there() {
    // We have a c/ of our own, or a stale copy of one the upstream deleted before it moved a/
    // to a new c/: our c/ is not the upstream's c/, so the new file goes beside a/x.rs.
    for stale in [false, true] {
        let f = fixture_with_dir_a("port-rename-dir-ours-not-theirs");
        if stale {
            f.write(&f.clone, "crates/algo/src/c/k.rs", "old c k\n");
            f.commit_upstream("add c/");
            f.write(&f.ours, "crates/pc-algo/src/c/k.rs", "old c k\n");
            f.commit_ours("take c/");
            std::fs::remove_dir_all(f.clone.join("crates/algo/src/c")).unwrap();
            f.commit_upstream("drop c/");
        } else {
            f.write(&f.ours, "crates/pc-algo/src/c/ours.rs", "ours only\n");
            f.commit_ours("a c/ of our own");
        }
        f.rename_upstream("crates/algo/src/a", "crates/algo/src/c");
        f.commit_upstream("move a/ to c/");
        let sha = commit_fix_in_c(&f);

        assert_eq!(f.port(&sha, PortMode::Apply), PortStatus::Applied);
        assert_eq!(git(&f.ours, &["diff", "--cached", "--name-status"]), "A\tcrates/pc-algo/src/a/mod.rs\nM\tcrates/pc-algo/src/a/x.rs");
    }
}

#[test]
fn port_records_a_hand_port_of_paths_it_cannot_place() {
    let f = PortFixture::new("port-record-files");
    f.write(&f.clone, "crates/raw/src/lib.rs", "raw 2\n");
    let sha = f.commit_upstream("fix(raw): by hand");
    let files = |list: &[&str]| PortOptions { files: list.iter().map(|p| p.to_string()).collect(), ..Default::default() };

    assert!(f.refused(&sha, PortMode::Record).contains("--record --files"));
    match f.port_with(&sha, PortMode::Record, &files(&["crates/pc-algo/src/nope.rs"])) {
        PortStatus::Refused(why) => assert!(why.contains("crates/pc-algo/src/nope.rs is not a committed file of ours"), "{why}"),
        other => panic!("expected a refusal, got {other:?}"),
    }
    assert_eq!(f.read("docs/PORTS.md"), PORTS_INTRO);
    assert_eq!(f.port_with(&sha, PortMode::Record, &files(&["crates/pc-algo/src/blur.rs"])), PortStatus::Applied);
    assert!(f.read("docs/PORTS.md").ends_with(&PortFixture::row(&sha, "fix(raw): by hand")));
}

#[test]
fn port_arguments_reject_what_they_do_not_know() {
    let parse = |line: &str| PortArgs::parse(&line.split(' ').map(str::to_string).collect::<Vec<_>>());
    let ok = parse("photocraft abc1234 --upstream-dir /clones --record --files a.rs,b.rs").unwrap();
    assert_eq!((ok.repo.as_str(), ok.sha.as_str(), ok.mode), ("photocraft", "abc1234", PortMode::Record));
    assert_eq!(ok.options, PortOptions { allow_delete: false, files: vec!["a.rs".into(), "b.rs".into()] });
    assert_eq!(parse("photocraft abc1234").unwrap().mode, PortMode::Apply);
    assert_eq!(parse("photocraft abc1234 --dry-run").unwrap().mode, PortMode::DryRun);
    assert!(parse("photocraft abc1234 --allow-delete").unwrap().options.allow_delete);
    for bad in [
        "photocraft abc1234 --dryrun",
        "photocraft abc1234 -n",
        "photocraft abc1234 extra",
        "photocraft abc1234 --upstream-dir",
        "photocraft abc1234 --upstream-dir --dry-run",
        "photocraft abc1234 --dry-run --record",
        "photocraft abc1234 --files a.rs",
        "--dry-run photocraft abc1234",
        "photocraft",
    ] {
        assert!(parse(bad).is_err(), "{bad}");
    }
}

#[test]
fn commit_rows_land_only_in_a_commit_table() {
    let sha = "0123456789abcdef0123456789abcdef01234567";
    let row = commit_row(&UPSTREAMS[0], sha, "subject", &["crates/pc-algo/src/blur.rs"]);
    let other_table = format!("{COMMIT_SECTION}\n\n| Commit | Why |\n|---|---|\n| a | b |\n");
    assert!(format!("{:#}", with_commit_row(&other_table, &row, sha).unwrap_err()).contains("is not a commit table"));
    assert!(format!("{:#}", with_commit_row(&format!("{COMMIT_SECTION}\n\nNo table.\n"), &row, sha).unwrap_err()).contains("has no table"));
}

#[test]
fn port_refuses_dirty_trees_unmapped_and_moved_paths() {
    let f = PortFixture::new("port-refuse");
    let unchanged = |f: &PortFixture| {
        assert_eq!(git(&f.ours, &["status", "--porcelain", "--untracked-files=all"]), "");
        assert_eq!(f.read("docs/PORTS.md"), PORTS_INTRO);
    };
    f.write(&f.clone, "crates/algo/src/blur.rs", &blur(&[(2, "upstream 2")]));
    let clean = f.commit_upstream("clean");

    git(&f.ours, &["config", "status.showUntrackedFiles", "no"]);
    f.write(&f.ours, "scratch.txt", "untracked");
    assert!(f.refused(&clean, PortMode::Apply).contains("the working tree has changes"));
    assert!(f.refused(&clean, PortMode::Record).contains("the working tree has changes"));
    std::fs::remove_file(f.ours.join("scratch.txt")).unwrap();
    unchanged(&f);
    f.write(&f.ours, "crates/pc-algo/src/blur.rs", &blur(&[(9, "ours 9")]));
    assert!(f.refused(&clean, PortMode::Apply).contains("the working tree has changes"));
    git(&f.ours, &["add", "-A"]);
    assert!(f.refused(&clean, PortMode::Apply).contains("the working tree has changes"));
    assert_eq!(f.read("crates/pc-algo/src/blur.rs"), blur(&[(9, "ours 9")]));
    git(&f.ours, &["reset", "--quiet", "--hard"]);
    unchanged(&f);

    f.write(&f.clone, "crates/algo/src/blur.rs", &blur(&[(3, "upstream 3")]));
    f.write(&f.clone, "crates/raw/src/lib.rs", "raw 2\n");
    let unmapped = f.commit_upstream("touches raw");
    assert!(f.refused(&unmapped, PortMode::Apply).contains("crates/raw/src/lib.rs: reads RAW elsewhere"));
    unchanged(&f);

    f.write(&f.clone, "crates/cms/src/lib.rs", "after the move\n");
    let after_move = f.commit_upstream("cms after the move");
    assert!(f.refused(&after_move, PortMode::Apply).contains("crates/cms/src/lib.rs: moved to craft-libs craft-cms"));
    unchanged(&f);

    f.write(&f.clone, "crates/algo/src/theirs.rs", "one\n");
    f.commit_upstream("a file we never took");
    f.write(&f.clone, "crates/algo/src/theirs.rs", "two\n");
    let no_file = f.commit_upstream("change it");
    assert!(f.refused(&no_file, PortMode::Apply).contains("crates/algo/src/theirs.rs: we have no crates/pc-algo/src/theirs.rs"));
    unchanged(&f);

    f.write(&f.clone, "crates/algo/src/two words.rs", "spaced\n");
    let spaced = f.commit_upstream("a path with a space");
    assert!(f.refused(&spaced, PortMode::Apply).contains("crates/algo/src/two words.rs: a path the patch headers cannot carry"));
    unchanged(&f);

    git(&f.clone, &["checkout", "--quiet", "-b", "side", &clean]);
    f.write(&f.clone, "crates/algo/src/other.rs", "side\n");
    f.commit_upstream("side");
    git(&f.clone, &["checkout", "--quiet", "-"]);
    git(&f.clone, &["merge", "--quiet", "--no-ff", "-m", "merge side", "side"]);
    let merge = git(&f.clone, &["rev-parse", "HEAD"]);
    assert!(f.refused(&merge, PortMode::Apply).contains("is a merge commit"));
    unchanged(&f);

    git(&f.clone, &["checkout", "--quiet", "-b", "pull-request"]);
    f.write(&f.clone, "crates/algo/src/blur.rs", &blur(&[(7, "unmerged 7")]));
    let unmerged = f.commit_upstream("not merged upstream");
    git(&f.clone, &["checkout", "--quiet", "-"]);
    assert!(f.refused(&unmerged, PortMode::Apply).contains("is not on PhotoCraft's main branch"));
    unchanged(&f);

    assert_eq!(f.port(&clean, PortMode::Apply), PortStatus::Applied);
    f.commit_ours("port");
    let recorded = f.read("docs/PORTS.md");
    assert!(f.refused(&clean, PortMode::Apply).contains("already recorded in the commit table"));
    assert!(f.refused(&clean, PortMode::Record).contains("already recorded in the commit table"));
    assert_eq!(f.read("docs/PORTS.md"), recorded);
}

#[test]
fn upstream_drift_counts_files_and_lines() -> Result<()> {
    let f = PortFixture::new("drift");
    f.write(&f.clone, "crates/algo/src/changed.rs", "a\nb\nc\n");
    f.write(&f.clone, "crates/algo/src/upstream_only.rs", "u\n");
    let rev = f.commit_upstream("upstream side");
    f.write(&f.ours, "crates/pc-algo/src/changed.rs", "a\nB\nc\nd\n");
    f.write(&f.ours, "crates/pc-algo/src/ours_only.rs", "o\n");
    f.write(&f.ours, "docs/PORTS.md", &format!("| Upstream | Reviewed up to |\n|---|---|\n| PhotoCraft | `{rev}` |\n"));
    f.commit_ours("our side");

    let table = upstream_drift(&f.ours, &f.dir.join("upstream"), Some("photocraft"), None)?;
    assert_eq!(
        table,
        format!(
            "| Upstream | Upstream dir | Ours | Identical | Changed | Ours only | Upstream only | Lines +ours/-upstream |\n|---|---|---|---|---|---|---|---|\n\
             | PhotoCraft | crates/algo/ | crates/pc-algo/ | 1 | 1 | 1 | 1 | +2/-1 |\n\
             | PhotoCraft | crates/cms/ | crates/pc-cms/ | moved to craft-libs craft-cms at {} | | | | |\n\
             \nLines +ours/-upstream counts the lines each side has that the other lacks (not a diff).\n",
            f.moved
        )
    );
    assert_eq!(git(&f.ours, &["status", "--porcelain"]), "");
    assert!(format!("{:#}", upstream_drift(&f.ours, &f.dir.join("upstream"), Some("photocraft"), Some("0000000")).unwrap_err()).contains("fetch origin"));
    Ok(())
}
