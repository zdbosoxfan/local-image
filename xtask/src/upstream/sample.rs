//! `cargo xtask port-sample`: a real `port` of each commit of a sample list, each on a fresh
//! throwaway worktree of HEAD, tabulated by how it ended. It measures how far `port` gets on a fixed
//! sample and is rerun after each change to it; docs/upstream/sample-unported.txt is both the list
//! and the last table. docs/upstream/sample-69.txt is historical: every commit in it is ported.
//!
//! Our branch and the upstream clones stay as they were. The ports run in `target/port-sample/tree`
//! against stand-ins for the clones that borrow their objects through git alternates and have no
//! remote, so nothing is fetched and the trees `port` writes while following renames stay there.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::Path;

use anyhow::{Context, Result, bail};

use super::git::{git, git_out, output_with_stdin};
use super::port::{Outcome, PortMode, PortOptions, port};
use super::shim::Merge;
use super::{by_key, is_full_sha};

/// The sample measured after each change to `port`.
pub const SAMPLE: &str = "docs/upstream/sample-unported.txt";

/// How one commit of the sample ended.
struct Row {
    key: String,
    sha: String,
    outcome: Ending,
    /// Files placed by following an upstream rename.
    followed: usize,
    detail: String,
}

/// How the port of a commit ended.
#[derive(Clone, Copy, PartialEq)]
enum Ending {
    /// The patch applies as it is, and the shim merged no file around our local changes.
    Clean,
    /// The patch applies only three-way, or the shim merged a file around our local changes.
    Merged,
    Conflict,
    Refused,
    /// Nothing to do: the commit only touches features we never took and skipped paths.
    NotTaken,
    Error,
}

impl Ending {
    const ALL: [Ending; 6] = [Ending::Clean, Ending::Merged, Ending::Conflict, Ending::Refused, Ending::NotTaken, Ending::Error];

    fn name(self) -> &'static str {
        match self {
            Ending::Clean => "clean",
            Ending::Merged => "merged",
            Ending::Conflict => "conflict",
            Ending::Refused => "refused",
            Ending::NotTaken => "not-taken",
            Ending::Error => "error",
        }
    }
}

/// `cargo xtask port-sample`: ports each commit of `list` with the clones in `upstream_dir` and
/// returns the table. The worktree and stand-ins are removed whether or not the run succeeds.
pub fn port_sample(root: &Path, upstream_dir: &Path, list: &Path) -> Result<String> {
    let sample = read_sample(&std::fs::read_to_string(list).with_context(|| list.display().to_string())?)?;
    let scratch = root.join("target/port-sample");
    if scratch.exists() {
        bail!(
            "{} exists: another port-sample is running, or one was killed (then run `git worktree remove --force {}` and delete the folder)",
            scratch.display(),
            scratch.join("tree").display()
        );
    }
    let rows = measure(root, upstream_dir, &scratch, &sample);
    let removed = remove_scratch(root, &scratch);
    let rows = rows?;
    removed?;
    table(&git_out(root, &["rev-parse", "--short=8", "HEAD"])?, &rows)
}

/// The commits of a sample list as (upstream key, commit). Blank lines and `#` comments are
/// skipped and fields after the second are ignored, so a printed table reads back as its list.
fn read_sample(text: &str) -> Result<Vec<(String, String)>> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| {
            let mut fields = line.split_whitespace();
            match (fields.next(), fields.next()) {
                (Some(key), Some(sha)) if by_key(key).is_some() => Ok((key.to_string(), sha.to_string())),
                _ => bail!("sample line `{line}` is not `<upstream> <commit>`"),
            }
        })
        .collect()
}

fn measure(root: &Path, upstream_dir: &Path, scratch: &Path, sample: &[(String, String)]) -> Result<Vec<Row>> {
    let clones = scratch.join("upstream");
    std::fs::create_dir_all(&clones).with_context(|| clones.display().to_string())?;
    for key in sample.iter().map(|(key, _)| key.as_str()).collect::<BTreeSet<_>>() {
        stand_in(&upstream_dir.join(key), &clones, key)?;
    }
    let tree = scratch.join("tree");
    git_out(root, &["worktree", "add", "--quiet", "--detach", &tree.display().to_string(), "HEAD"])?;
    sample
        .iter()
        .map(|(key, sha)| {
            let row = port_one(&tree, &clones, key, sha);
            reset(&tree)?;
            row
        })
        .collect()
}

/// A bare repository `clones/<key>` that reads `clone`'s objects and holds its refs, with no remote.
fn stand_in(clone: &Path, clones: &Path, key: &str) -> Result<()> {
    let objects = git_out(clone, &["rev-parse", "--path-format=absolute", "--git-path", "objects"]).with_context(|| format!("no clone of {key}"))?;
    git_out(clones, &["init", "--quiet", "--bare", key])?;
    let at = clones.join(key);
    std::fs::write(at.join("objects/info/alternates"), format!("{objects}\n")).with_context(|| at.display().to_string())?;
    let refs = git_out(clone, &["for-each-ref", "--format=create %(refname) %(objectname)"])?;
    let made = output_with_stdin(git(&at).args(["update-ref", "--stdin"]), format!("{refs}\n").into_bytes())?;
    if !made.status.success() {
        bail!("copying the refs of {key}: {}", String::from_utf8_lossy(&made.stderr).trim());
    }
    Ok(())
}

/// Ports `sha` for real; when that applies, the shim's merges and a dry run on the reset tree tell
/// whether the change applied as it is or needed a three-way merge.
fn port_one(tree: &Path, clones: &Path, key: &str, sha: &str) -> Result<Row> {
    let row = |outcome, followed, detail| Row { key: key.to_string(), sha: sha.to_string(), outcome, followed, detail };
    let error = |e: anyhow::Error| row(Ending::Error, 0, format!("{e:#}").lines().last().unwrap_or_default().to_string());
    let options = PortOptions::default();
    let verdict = match port(tree, key, sha, clones, PortMode::Apply, &options) {
        Ok(verdict) => verdict,
        Err(e) => return Ok(error(e)),
    };
    let followed = verdict.followed.len();
    Ok(match verdict.outcome {
        Outcome::Refused(why) => row(Ending::Refused, followed, refusal(&why)),
        Outcome::NotTaken(paths) => row(Ending::NotTaken, followed, refusal(&format!("only features we never took:\n  {}", paths.join("\n  ")))),
        Outcome::Conflicts { unmerged, .. } => row(Ending::Conflict, followed, unmerged.lines().collect::<Vec<_>>().join(" ")),
        Outcome::Applied { .. } => {
            let changes = verdict.plan.map(|plan| plan.changes).unwrap_or_default();
            let files = format!("{} files", changes.len());
            let shim_merged = changes.iter().any(|c| c.merge == Some(Merge::Merged));
            reset(tree)?;
            match port(tree, key, sha, clones, PortMode::DryRun, &options).map(|dry| dry.outcome) {
                Ok(Outcome::Checked { failed: None, .. }) if !shim_merged => row(Ending::Clean, followed, files),
                Ok(Outcome::Checked { .. }) => row(Ending::Merged, followed, files),
                Ok(other) => row(Ending::Error, followed, format!("the dry run after the port ended {other:?}")),
                Err(e) => error(e),
            }
        }
        other => bail!("a real port of {sha} ended {other:?}"),
    })
}

/// Puts the worktree back to HEAD: `port` stages its change and leaves new files and conflicts.
fn reset(tree: &Path) -> Result<()> {
    git_out(tree, &["reset", "--quiet", "--hard"])?;
    git_out(tree, &["clean", "--quiet", "-fd"])?;
    Ok(())
}

fn remove_scratch(root: &Path, scratch: &Path) -> Result<()> {
    let tree = scratch.join("tree");
    if tree.exists() {
        git_out(root, &["worktree", "remove", "--force", &tree.display().to_string()])?;
    }
    std::fs::remove_dir_all(scratch).with_context(|| scratch.display().to_string())
}

/// A refusal on one line: its first line without the leading commit hash, then at most three of
/// the indented lines that name a path and why.
fn refusal(why: &str) -> String {
    let mut lines = why.lines();
    let head = lines.next().unwrap_or_default();
    let head = head.split_once(' ').filter(|(first, _)| is_full_sha(first)).map_or(head, |(_, rest)| rest);
    let listed: Vec<&str> = lines.filter_map(|line| line.strip_prefix("  ")).collect();
    let mut out = head.trim_end_matches(':').to_string();
    for item in listed.iter().take(3) {
        out.push_str("; ");
        out.push_str(item);
    }
    if listed.len() > 3 {
        out.push_str(&format!("; {} more", listed.len() - 3));
    }
    out
}

fn table(head: &str, rows: &[Row]) -> Result<String> {
    let counts: Vec<String> = Ending::ALL.iter().map(|&e| format!("{} {}", rows.iter().filter(|r| r.outcome == e).count(), e.name())).collect();
    let mut out = format!("# cargo xtask port-sample at {head}: a real `port` of each commit on a throwaway worktree.\n");
    writeln!(out, "# {} commits: {}; {} placed a file by following a rename.", rows.len(), counts.join(", "), rows.iter().filter(|r| r.followed > 0).count())?;
    writeln!(out, "# upstream  commit        outcome   renames  detail")?;
    for r in rows {
        writeln!(out, "{:<11} {:<13} {:<9} {:>7}  {}", r.key, r.sha, r.outcome.name(), r.followed, r.detail.replace('\t', " "))?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::super::test_support::{git, temp_dir};
    use super::*;

    fn write(repo: &Path, path: &str, text: &str) {
        let path = repo.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn lines(changes: &[(usize, &str)]) -> String {
        (1..=20).map(|i| changes.iter().find(|(n, _)| *n == i).map_or(format!("line {i}\n"), |(_, l)| format!("{l}\n"))).collect()
    }

    /// An upstream clone (`upstream/photocraft`) whose sampled commits after the base, in order,
    /// merge around our change, merge around it again, conflict, are refused, merge after following
    /// a rename of blur.rs to gauss.rs and add a file cleanly, on our repository (`ours`), which
    /// holds the base's blur.rs with a local change on line 15.
    struct Fixture {
        dir: PathBuf,
        ours: PathBuf,
        clone: PathBuf,
        commits: Vec<String>,
    }

    impl Fixture {
        fn new(name: &str) -> Self {
            let dir = temp_dir(name);
            let (clone, ours) = (dir.join("upstream/photocraft"), dir.join("ours"));
            for repo in [&clone, &ours] {
                std::fs::create_dir_all(repo).unwrap();
                git(repo, &["init", "--quiet"]);
            }
            git(&clone, &["symbolic-ref", "refs/remotes/origin/HEAD", "refs/heads/main"]);
            write(&clone, "crates/algo/src/blur.rs", &lines(&[]));
            write(&clone, "crates/raw/src/lib.rs", "raw\n");
            let commit = |message: &str| {
                git(&clone, &["add", "-A"]);
                git(&clone, &["commit", "--quiet", "-m", message]);
                git(&clone, &["rev-parse", "HEAD"])
            };
            commit("base");
            let mut commits = Vec::new();
            // Line 2 is far from our change, our line 15 is in line 12's patch context, and line 15
            // is the line we changed.
            let edits = [(2, "two"), (12, "twelve"), (15, "upstream fifteen")];
            for upto in 1..=edits.len() {
                write(&clone, "crates/algo/src/blur.rs", &lines(&edits[..upto]));
                commits.push(commit(edits[upto - 1].1));
            }
            write(&clone, "crates/raw/src/lib.rs", "raw fix\n");
            commits.push(commit("raw fix"));
            std::fs::rename(clone.join("crates/algo/src/blur.rs"), clone.join("crates/algo/src/gauss.rs")).unwrap();
            commit("rename blur to gauss");
            write(&clone, "crates/algo/src/gauss.rs", &lines(&[(2, "two"), (12, "twelve"), (15, "upstream fifteen"), (20, "twenty")]));
            commits.push(commit("twenty"));
            write(&clone, "crates/algo/src/sharpen.rs", "sharpen\n");
            commits.push(commit("sharpen"));

            write(&ours, ".gitignore", "target/\n");
            write(&ours, "crates/pc-algo/src/blur.rs", &lines(&[(15, "our fifteen")]));
            write(&ours, "docs/PORTS.md", "# Ports\n");
            write(&ours, "docs/upstream-idents.toml", "");
            write(
                &ours,
                "docs/upstream-paths.toml",
                "[photocraft]\n[photocraft.map]\n\"crates/algo/\" = \"crates/pc-algo/\"\n[photocraft.unmapped]\n\"crates/raw/\" = \"reads RAW elsewhere\"\n",
            );
            git(&ours, &["add", "-A"]);
            git(&ours, &["commit", "--quiet", "-m", "base"]);
            Fixture { dir, ours, clone, commits }
        }

        fn list(&self) -> PathBuf {
            let list = self.dir.join("sample.txt");
            let rows: String = self.commits.iter().map(|sha| format!("photocraft {}\n", &sha[..12])).collect();
            std::fs::write(&list, format!("# a comment\n\n{rows}")).unwrap();
            list
        }

        fn run(&self) -> Result<String> {
            port_sample(&self.ours, &self.dir.join("upstream"), &self.list())
        }

        /// Our refs, worktrees and status.
        fn ours_state(&self) -> [String; 3] {
            [git(&self.ours, &["show-ref"]), git(&self.ours, &["worktree", "list", "--porcelain"]), git(&self.ours, &["status", "--porcelain", "--ignored"])]
        }

        /// The clone's refs and its loose and packed object counts.
        fn clone_state(&self) -> [String; 2] {
            [git(&self.clone, &["show-ref"]), git(&self.clone, &["count-objects", "-v"])]
        }
    }

    #[test]
    fn a_row_per_commit_with_how_its_port_ended() {
        let f = Fixture::new("sample-outcomes");
        let table = f.run().unwrap();
        let rows: Vec<&str> = table.lines().filter(|l| !l.starts_with('#')).collect();
        assert_eq!(rows.len(), 6, "{table}");
        let column = |n| rows.iter().map(|r| r.split_whitespace().nth(n).unwrap()).collect::<Vec<_>>();
        assert_eq!(column(2), ["merged", "merged", "conflict", "refused", "merged", "clean"], "{table}");
        assert_eq!(column(3), ["0", "0", "0", "0", "1", "0"], "{table}");
        assert!(rows[2].ends_with("crates/pc-algo/src/blur.rs"), "{table}");
        assert!(rows[3].contains("crates/raw/src/lib.rs: "), "{table}");
        assert!(table.contains("# 6 commits: 1 clean, 3 merged, 1 conflict, 1 refused, 0 not-taken, 0 error; 1 placed"), "{table}");
        let listed: Vec<(String, String)> = f.commits.iter().map(|sha| ("photocraft".to_string(), sha[..12].to_string())).collect();
        assert_eq!(read_sample(&table).unwrap(), listed, "the table reads back as its list");
    }

    #[test]
    fn leaves_no_worktree_and_writes_neither_our_branch_nor_the_clone() {
        let f = Fixture::new("sample-clean-up");
        let before = (f.ours_state(), f.clone_state());
        f.run().unwrap();
        assert_eq!((f.ours_state(), f.clone_state()), before);
        assert!(!f.ours.join("target/port-sample").exists());
    }

    /// A blob-less clone, as `li-upstream` holds, lacks the blobs `port` reads; they are reported
    /// as errors, not fetched from its remote.
    #[test]
    fn never_fetches_into_a_blob_less_clone() {
        let f = Fixture::new("sample-blob-less");
        let full = f.dir.join("full");
        std::fs::rename(&f.clone, &full).unwrap();
        git(&full, &["config", "uploadpack.allowFilter", "true"]);
        let url = format!("file://{}", full.display());
        git(&f.dir, &["clone", "--quiet", "--no-checkout", "--filter=blob:none", &url, &f.clone.display().to_string()]);
        let before = f.clone_state();
        let table = f.run().unwrap();
        assert!(table.contains("1 refused, 0 not-taken, 5 error;"), "{table}");
        assert_eq!(f.clone_state(), before, "{table}");
    }

    #[test]
    fn errors_leave_no_worktree_behind() {
        let f = Fixture::new("sample-failed");
        std::fs::remove_file(f.ours.join("docs/upstream-paths.toml")).unwrap();
        git(&f.ours, &["commit", "--quiet", "-am", "no path map"]);
        let before = f.ours_state();
        let table = f.run().unwrap();
        assert!(table.contains("6 error"), "{table}");
        assert_eq!(f.ours_state(), before);

        let stale = f.ours.join("target/port-sample");
        std::fs::create_dir_all(&stale).unwrap();
        assert!(format!("{:#}", f.run().unwrap_err()).contains("another port-sample is running"));
        std::fs::remove_dir(&stale).unwrap();
        std::fs::remove_dir_all(f.dir.join("upstream")).unwrap();
        assert!(format!("{:#}", f.run().unwrap_err()).contains("no clone of photocraft"));
        assert_eq!(f.ours_state(), before);
        assert!(!stale.exists());
    }

    #[test]
    fn a_sample_line_needs_a_known_upstream_and_a_commit() {
        assert!(read_sample("photocraft\n").is_err());
        assert!(read_sample("darktable 0123456789ab\n").is_err());
        assert_eq!(read_sample("  lightcraft abc  merged 1  2 files\n").unwrap(), [("lightcraft".to_string(), "abc".to_string())]);
    }

    #[test]
    fn a_refusal_fits_one_line() {
        let sha = "a".repeat(40);
        let why = format!("{sha} touches paths that cannot be ported automatically:\n  a: x\n  b: y\n  c: z\n  d: w\n  e: v");
        assert_eq!(refusal(&why), "touches paths that cannot be ported automatically; a: x; b: y; c: z; 2 more");
        assert_eq!(refusal(&format!("{sha} only touches skipped paths")), "only touches skipped paths");
    }
}
