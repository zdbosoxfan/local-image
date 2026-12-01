//! The storytold upstreams (PhotoCraft, LightCraft, VectorCraft, craft-libs) and the tools that bring their
//! commits into Local Image.
//!
//! The commands read the clones under `--upstream-dir` (default `target/upstream/<key>`) and, but
//! for `upstream-fetch`, never clone or fetch a branch; in a blob-less clone git downloads the file
//! contents it needs on demand, and `port` downloads the ones it is about to compare in one batch.

pub mod adopt;
pub mod autoport;
mod cargo_gate;
pub mod craftlibs;
mod drift;
mod follow;
mod git;
pub mod guards;
pub mod ledger;
mod markers;
mod pathmap;
pub mod pins;
mod port;
mod sample;
mod shim;
mod split;

use std::path::Path;

use anyhow::{Result, bail};

pub(crate) use cargo_gate::ROOT_MANIFEST;
pub use drift::{DriftListing, upstream_drift};
pub use markers::{commits_since_markers, review_markers, upstream_reviewed};
pub(crate) use pathmap::{PathMap, Route, load_path_maps};
pub(crate) use port::is_test;
pub use port::{Outcome, PortArgs, Verdict, port};
pub use sample::{SAMPLE, port_sample};

/// A storytold upstream: `key` is its repository name and the folder of its clone.
#[derive(Debug, PartialEq)]
pub struct Upstream {
    pub key: &'static str,
    pub name: &'static str,
    pub url: &'static str,
    pub licence: &'static str,
}

pub const UPSTREAMS: [Upstream; 4] = [
    Upstream { key: "photocraft", name: "PhotoCraft", url: "https://github.com/storytold/photocraft", licence: "MIT OR Apache-2.0" },
    Upstream { key: "lightcraft", name: "LightCraft", url: "https://github.com/storytold/lightcraft", licence: "MIT OR Apache-2.0" },
    Upstream { key: "vectorcraft", name: "VectorCraft", url: "https://github.com/storytold/vectorcraft", licence: "MIT OR Apache-2.0" },
    Upstream { key: "craft-libs", name: "craft-libs", url: "https://github.com/storytold/craft-libs", licence: "MIT OR Apache-2.0" },
];

pub fn by_key(key: &str) -> Option<&'static Upstream> {
    UPSTREAMS.iter().find(|u| u.key == key)
}

/// `cargo xtask upstream-fetch`: clones each upstream blob-less into `<upstream_dir>/<key>`, or
/// fetches the clone already there.
pub fn upstream_fetch(upstream_dir: &Path) -> Result<()> {
    fetch_clones(&UPSTREAMS, upstream_dir)
}

fn fetch_clones(upstreams: &[Upstream], upstream_dir: &Path) -> Result<()> {
    let mut fetcher = crate::Fetcher::new(false);
    let mut failed = Vec::new();
    for upstream in upstreams {
        if !fetcher.fetch(upstream.url, &upstream_dir.join(upstream.key))? {
            failed.push(upstream.name);
        }
    }
    if !failed.is_empty() {
        bail!("could not clone or fetch {}", failed.join(", "));
    }
    Ok(())
}

pub fn is_full_sha(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::path::{Path, PathBuf};
    use std::process::Command;

    /// A fresh directory under the system temp dir.
    pub fn temp_dir(name: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("li-{name}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Runs git in `dir` as a fixed fixture identity and returns its trimmed stdout.
    pub fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid", "-c", "commit.gpgsign=false", "-c", "init.defaultBranch=main"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    /// Writes `text` to `path` in `repo`, creating its directories.
    pub fn write_file(repo: &Path, path: &str, text: &str) {
        let path = repo.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    /// Commits all of `repo`'s tree and returns the new commit.
    pub fn commit_all(repo: &Path, message: &str) -> String {
        git(repo, &["add", "-A"]);
        git(repo, &["commit", "--quiet", "-m", message]);
        git(repo, &["rev-parse", "HEAD"])
    }

    /// Replaces the repository `clone` with a blob-less clone of it, as `li-upstream` holds. The
    /// original moves to `<dir>/full` and is the new clone's remote.
    pub fn blob_less_clone(dir: &Path, clone: &Path) {
        let full = dir.join("full");
        std::fs::rename(clone, &full).unwrap();
        git(&full, &["config", "uploadpack.allowFilter", "true"]);
        let url = format!("file://{}", full.display());
        git(dir, &["clone", "--quiet", "--no-checkout", "--filter=blob:none", &url, &clone.display().to_string()]);
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::{commit_all, git, temp_dir, write_file};
    use super::*;

    #[test]
    fn fetch_clones_clones_then_fetches_and_names_a_failure() -> Result<()> {
        let dir = temp_dir("upstream-fetch");
        let remote = dir.join("photocraft-origin");
        git(&dir, &["init", "--quiet", &remote.display().to_string()]);
        git(&remote, &["config", "uploadpack.allowFilter", "true"]);
        write_file(&remote, "a.rs", "fn a() {}\n");
        let first = commit_all(&remote, "First");
        let url: &'static str = format!("file://{}", remote.display()).leak();
        let upstream = Upstream { key: "photocraft", name: "PhotoCraft", url, licence: "MIT" };
        let clones = dir.join("clones");

        fetch_clones(std::slice::from_ref(&upstream), &clones)?;
        assert_eq!(git(&clones.join("photocraft"), &["rev-parse", "origin/HEAD"]), first);
        write_file(&remote, "a.rs", "fn a() { b() }\n");
        let second = commit_all(&remote, "Second");
        fetch_clones(std::slice::from_ref(&upstream), &clones)?;
        assert_eq!(git(&clones.join("photocraft"), &["rev-parse", "origin/HEAD"]), second);

        let missing = Upstream { key: "lightcraft", name: "LightCraft", url: "file:///nonexistent/lightcraft", licence: "MIT" };
        let err = fetch_clones(&[upstream, missing], &clones).unwrap_err();
        assert_eq!(err.to_string(), "could not clone or fetch LightCraft");
        std::fs::remove_dir_all(&dir)?;
        Ok(())
    }
}
