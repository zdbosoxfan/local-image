//! `cargo xtask pins-check [--offline]`: the sources pinned in docs/upstream-pins.toml (neither
//! storytold upstreams nor PORTS.md rows) still match their recorded hashes, and which have newer
//! upstream files or release tags. Report only: nothing is written.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use super::git::{git, git_out, prefetch};
use crate::{Fetcher, sha256_hex};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PinsFile {
    pin: Vec<Pin>,
}

#[derive(Deserialize)]
struct Pin {
    name: String,
    #[serde(default)]
    note: String,
    #[serde(flatten)]
    kind: Kind,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
enum Kind {
    /// Whole upstream files, listed in a JSON manifest of `UpstreamFile`s.
    FileHash { manifest: String },
    /// A release tag of a GitHub repository; `pinned_in` is the file of ours that records it.
    Tag { repository: String, tag: String, pinned_in: String },
    /// Not watched upstream: the files (a manifest's `file` and `sha256`, or `files` as path =
    /// sha256 from the repository root) must still match.
    Static {
        manifest: Option<String>,
        #[serde(default)]
        files: BTreeMap<String, String>,
    },
}

/// A manifest row: our `file` (beside the manifest) is `path` in GitHub `repository` at `revision`.
#[derive(Deserialize)]
struct UpstreamFile {
    file: String,
    repository: String,
    revision: String,
    path: String,
    sha256: String,
}

#[derive(Deserialize)]
struct Hashed {
    file: String,
    sha256: String,
}

/// How a result is marked, as `upstream-check` marks them.
#[derive(Clone, Copy)]
enum Mark {
    /// `✓`: matches its pin, and the upstream has nothing newer.
    Checked,
    /// `•`: matches its pin; the upstream has a newer version.
    Newer,
    /// `!`: could not be compared with its upstream.
    Unchecked,
    /// `!`: does not match its pin.
    Changed,
}

#[derive(Default)]
struct Report {
    lines: Vec<String>,
    checked: usize,
    newer: usize,
    unchecked: usize,
    changed: usize,
}

impl Report {
    fn add(&mut self, (mark, line): (Mark, String)) {
        let sign = match mark {
            Mark::Checked => {
                self.checked += 1;
                '✓'
            }
            Mark::Newer => {
                self.checked += 1;
                self.newer += 1;
                '•'
            }
            Mark::Unchecked => {
                self.unchecked += 1;
                '!'
            }
            Mark::Changed => {
                self.changed += 1;
                '!'
            }
        };
        self.lines.push(format!("{sign} {line}"));
    }

    fn summary(&self) -> String {
        let total = self.checked + self.unchecked + self.changed;
        format!(
            "{total} pin result(s): {} checked, {} unchecked, {} not matching their pin, {} with a newer upstream version.",
            self.checked, self.unchecked, self.changed, self.newer
        )
    }
}

pub fn run(root: &Path, args: &[String]) -> Result<()> {
    let offline = match args {
        [] => false,
        [flag] if flag == "--offline" => true,
        _ => bail!("usage: cargo xtask pins-check [--offline]"),
    };
    let report = check(root, &root.join("target").join("upstream"), offline)?;
    for line in &report.lines {
        println!("{line}");
    }
    let summary = report.summary();
    println!("{summary}");
    if report.unchecked + report.changed != 0 {
        bail!("Incomplete pins check: {summary}");
    }
    Ok(())
}

/// Checks the pins of `root`, with upstream clones cached under `cache`.
fn check(root: &Path, cache: &Path, offline: bool) -> Result<Report> {
    let path = root.join("docs").join("upstream-pins.toml");
    let pins: PinsFile =
        toml::from_str(&std::fs::read_to_string(&path).with_context(|| path.display().to_string())?).with_context(|| format!("parse {}", path.display()))?;
    let mut fetcher = Fetcher::new(offline);
    let mut report = Report::default();
    for pin in &pins.pin {
        match &pin.kind {
            Kind::FileHash { manifest } => {
                for row in read_manifest::<UpstreamFile>(root, manifest)? {
                    report.add(check_file(root, manifest, &row, cache, &mut fetcher, offline)?);
                }
            }
            Kind::Tag { repository, tag, pinned_in } => report.add(check_tag(root, &pin.name, repository, tag, pinned_in, offline)?),
            Kind::Static { manifest, files } => {
                let mut all = files.clone();
                if let Some(manifest) = manifest {
                    for row in read_manifest::<Hashed>(root, manifest)? {
                        all.insert(beside(manifest, &row.file), row.sha256);
                    }
                }
                check_static(root, pin, &all, &mut report);
            }
        }
    }
    Ok(report)
}

fn read_manifest<T: serde::de::DeserializeOwned>(root: &Path, manifest: &str) -> Result<Vec<T>> {
    let text = std::fs::read_to_string(root.join(manifest)).with_context(|| manifest.to_string())?;
    serde_json::from_str(&text).with_context(|| format!("parse {manifest}"))
}

/// A manifest's `file`, from the repository root.
fn beside(manifest: &str, file: &str) -> String {
    Path::new(manifest).with_file_name(file).to_string_lossy().into_owned()
}

/// Our bytes must match the manifest's hash and the upstream file at its revision; a different
/// file at the upstream tip is reported with its hash. Offline, only what the clone holds is read.
fn check_file(root: &Path, manifest: &str, row: &UpstreamFile, cache: &Path, fetcher: &mut Fetcher, offline: bool) -> Result<(Mark, String)> {
    let ours = beside(manifest, &row.file);
    let upstream = format!("{}:{}", row.repository, row.path);
    let short = &row.revision[..7.min(row.revision.len())];
    match sha256_hex(&root.join(&ours)) {
        Ok(sha) if sha == row.sha256 => {}
        Ok(sha) => return Ok((Mark::Changed, format!("{ours} — sha256 {sha} is not the pinned {}", row.sha256))),
        Err(e) => return Ok((Mark::Changed, format!("{ours} — {e:#}"))),
    }
    let name = row.repository.rsplit('/').next().unwrap_or(&row.repository);
    let clone = cache.join(name.to_ascii_lowercase());
    let url = format!("https://github.com/{}", row.repository);
    if !fetcher.fetch(&url, &clone)? {
        return Ok((Mark::Unchecked, format!("{ours}: could not fetch {url}")));
    }
    let blob = |rev: &str| cached(&clone, &["rev-parse", "--verify", &format!("{rev}:{}", row.path)]).map(|id| String::from_utf8_lossy(&id).trim().to_string());
    let (pinned, tip) = match (blob(&row.revision), blob("origin/HEAD")) {
        (Ok(pinned), Ok(tip)) => (pinned, tip),
        (Err(e), _) | (_, Err(e)) => return Ok((Mark::Unchecked, format!("{ours} — cannot inspect {upstream}: {e:#}"))),
    };
    // Hashed in the clone so the id uses the clone's object format.
    if git_out(&clone, &["hash-object", "--no-filters", "--", &root.join(&ours).to_string_lossy()])? != pinned {
        return Ok((Mark::Changed, format!("{ours} — not the bytes of {upstream} at {short}")));
    }
    if tip == pinned {
        return Ok((Mark::Checked, format!("{ours} — {upstream} unchanged since {short}")));
    }
    if !offline && let Err(e) = prefetch(&clone, [tip.as_str()]) {
        return Ok((Mark::Unchecked, format!("{ours} — cannot download {upstream} at origin/HEAD: {e:#}")));
    }
    let bytes = match cached(&clone, &["cat-file", "blob", &tip]) {
        Ok(bytes) => bytes,
        Err(e) => return Ok((Mark::Unchecked, format!("{ours} — cannot read {upstream} at origin/HEAD: {e:#}"))),
    };
    let sha = hex::encode(Sha256::digest(&bytes));
    Ok((Mark::Newer, format!("{ours} — {upstream} changed since {short}: sha256 {sha} at origin/HEAD")))
}

/// Runs git in `clone` without downloading an object the blob-less clone lacks (see
/// `resolve_commit`); a missing object is an error.
fn cached(clone: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let out = git(clone).env("GIT_NO_LAZY_FETCH", "1").args(args).output().context("could not run git")?;
    if !out.status.success() {
        bail!("git -C {} {}: {}", clone.display(), args.join(" "), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(out.stdout)
}

/// One line per file that does not match, or one for the pin when all do.
fn check_static(root: &Path, pin: &Pin, files: &BTreeMap<String, String>, report: &mut Report) {
    let mut matched = 0;
    for (file, pinned) in files {
        match sha256_hex(&root.join(file)) {
            Ok(sha) if &sha == pinned => matched += 1,
            Ok(sha) => report.add((Mark::Changed, format!("{file} — sha256 {sha} is not the pinned {pinned}"))),
            Err(e) => report.add((Mark::Changed, format!("{file} — {e:#}"))),
        }
    }
    if matched == files.len() {
        let what = if files.is_empty() { String::new() } else { format!("{matched} file(s) match; ") };
        report.add((Mark::Checked, format!("{} — {what}not watched upstream: {}", pin.name, pin.note)));
    }
}

fn check_tag(root: &Path, name: &str, repository: &str, tag: &str, pinned_in: &str, offline: bool) -> Result<(Mark, String)> {
    let recorded = std::fs::read_to_string(root.join(pinned_in)).with_context(|| pinned_in.to_string())?;
    if !mentions(&recorded, tag.trim_start_matches('v')) {
        return Ok((Mark::Changed, format!("{name} — {pinned_in} does not mention {tag}")));
    }
    if offline {
        return Ok((Mark::Unchecked, format!("{name} — {repository} tags not checked offline")));
    }
    let listing = match git_out(root, &["ls-remote", "--tags", "--refs", &format!("https://github.com/{repository}")]) {
        Ok(listing) => listing,
        Err(e) => return Ok((Mark::Unchecked, format!("{name} — {e:#}"))),
    };
    Ok(match newer_tags(&listing, tag) {
        None => (Mark::Unchecked, format!("{name} — {repository} has no tag {tag}")),
        Some(newer) => match newer.last() {
            None => (Mark::Checked, format!("{name} — {repository} {tag} is the newest release")),
            Some(newest) => {
                (Mark::Newer, format!("{name} — {repository} has {} release(s) after {tag}, newest {newest}; the pin is in {pinned_in}", newer.len()))
            }
        },
    })
}

/// Whether `text` names `version` whole: "0.36.2" is not in "0.36.21", "10.36.2" or "0.36.2.1".
fn mentions(text: &str, version: &str) -> bool {
    let digit = |c: Option<char>| c.is_some_and(|c| c.is_ascii_digit());
    text.match_indices(version).any(|(at, _)| {
        let before = text[..at].chars().next_back();
        let mut after = text[at + version.len()..].chars();
        let next = after.next();
        !digit(before) && before != Some('.') && !digit(next) && !(next == Some('.') && digit(after.next()))
    })
}

/// The release tags in an `ls-remote` listing that are newer than `pinned`, oldest first; `None`
/// when `pinned` is not among them. Release tags are dotted numbers with an optional `v`.
fn newer_tags(listing: &str, pinned: &str) -> Option<Vec<String>> {
    let version = |tag: &str| -> Option<Vec<u64>> { tag.strip_prefix('v').unwrap_or(tag).split('.').map(|n| n.parse().ok()).collect() };
    let mut tags: Vec<(Vec<u64>, &str)> =
        listing.lines().filter_map(|line| line.split_once("\trefs/tags/")).filter_map(|(_, tag)| Some((version(tag)?, tag))).collect();
    let pinned = tags.iter().find(|(_, tag)| *tag == pinned)?.0.clone();
    tags.retain(|(v, _)| *v > pinned);
    tags.sort();
    Some(tags.into_iter().map(|(_, tag)| tag.to_string()).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::upstream::test_support::{git, temp_dir};

    const DATA: &str = "data/cameras.xml";

    fn offline(root: &Path) -> Result<Report> {
        check(root, &root.join("target/upstream"), true)
    }

    /// A repository with a pinned file copied from a cached upstream clone at its first commit,
    /// and a second upstream commit that changes the file.
    fn fixture(name: &str) -> (std::path::PathBuf, std::path::PathBuf, String) {
        let root = temp_dir(name);
        let clone = root.join("target/upstream/rawspeed");
        std::fs::create_dir_all(clone.join("data")).unwrap();
        git(&clone, &["init", "--quiet"]);
        std::fs::write(clone.join(DATA), "<Cameras/>\n").unwrap();
        git(&clone, &["add", "."]);
        git(&clone, &["commit", "--quiet", "-m", "Cameras"]);
        let pinned = git(&clone, &["rev-parse", "HEAD"]);
        git(&clone, &["update-ref", "refs/remotes/origin/HEAD", "HEAD"]);
        std::fs::create_dir_all(root.join("data/cameras")).unwrap();
        std::fs::create_dir_all(root.join("docs")).unwrap();
        std::fs::write(root.join("data/cameras/cameras.xml"), "<Cameras/>\n").unwrap();
        let sha = hex::encode(Sha256::digest(b"<Cameras/>\n"));
        std::fs::write(
            root.join("data/cameras/manifest.json"),
            format!(r#"[{{"file": "cameras.xml", "repository": "darktable-org/rawspeed", "revision": "{pinned}", "path": "{DATA}", "sha256": "{sha}"}}]"#),
        )
        .unwrap();
        std::fs::write(
            root.join("docs/upstream-pins.toml"),
            "[[pin]]\nname = \"Camera data\"\nkind = \"file-hash\"\nmanifest = \"data/cameras/manifest.json\"\n",
        )
        .unwrap();
        (root, clone, pinned)
    }

    #[test]
    fn a_matching_file_is_checked_and_a_changed_byte_fails() -> Result<()> {
        let (root, _, _) = fixture("pins-changed");
        let matching = offline(&root)?;
        std::fs::write(root.join("data/cameras/cameras.xml"), "<Cameras/>\r\n")?;
        let changed = offline(&root)?;
        let result = run(&root, &["--offline".into()]);
        std::fs::remove_dir_all(&root)?;
        assert_eq!((matching.checked, matching.unchecked, matching.changed), (1, 0, 0), "{:?}", matching.lines);
        assert!(matching.lines[0].starts_with("✓ data/cameras/cameras.xml — darktable-org/rawspeed:data/cameras.xml unchanged"), "{:?}", matching.lines);
        assert_eq!(changed.changed, 1, "{:?}", changed.lines);
        assert!(result.expect_err("a changed byte must fail").to_string().contains("1 not matching their pin"));
        Ok(())
    }

    #[test]
    fn a_manifest_that_is_not_the_upstream_file_fails() -> Result<()> {
        let (root, _, _) = fixture("pins-not-upstream");
        let edited = "<Cameras edited=\"1\"/>\n";
        std::fs::write(root.join("data/cameras/cameras.xml"), edited)?;
        let manifest = std::fs::read_to_string(root.join("data/cameras/manifest.json"))?;
        let rehashed = manifest.replace(&hex::encode(Sha256::digest(b"<Cameras/>\n")), &hex::encode(Sha256::digest(edited)));
        std::fs::write(root.join("data/cameras/manifest.json"), rehashed)?;
        let report = offline(&root)?;
        std::fs::remove_dir_all(&root)?;
        assert_eq!(report.changed, 1, "{:?}", report.lines);
        assert!(report.lines[0].contains("not the bytes of darktable-org/rawspeed:data/cameras.xml"), "{:?}", report.lines);
        Ok(())
    }

    #[test]
    fn a_newer_upstream_file_is_reported_with_its_hash() -> Result<()> {
        let (root, clone, pinned) = fixture("pins-newer");
        std::fs::write(clone.join(DATA), "<Cameras><Camera/></Cameras>\n")?;
        git(&clone, &["commit", "--quiet", "-am", "Add a camera"]);
        git(&clone, &["update-ref", "refs/remotes/origin/HEAD", "HEAD"]);
        let report = offline(&root)?;
        std::fs::remove_dir_all(&root)?;
        let sha = hex::encode(Sha256::digest(b"<Cameras><Camera/></Cameras>\n"));
        assert_eq!((report.checked, report.newer, report.unchecked, report.changed), (1, 1, 0, 0), "{:?}", report.lines);
        assert_eq!(
            report.lines,
            [format!("• data/cameras/cameras.xml — darktable-org/rawspeed:data/cameras.xml changed since {}: sha256 {sha} at origin/HEAD", &pinned[..7])]
        );
        Ok(())
    }

    #[test]
    fn offline_without_a_clone_reports_unchecked_rows_and_fails() -> Result<()> {
        let (root, clone, _) = fixture("pins-offline");
        std::fs::remove_dir_all(&clone)?;
        let report = offline(&root)?;
        let result = run(&root, &["--offline".into()]);
        std::fs::remove_dir_all(&root)?;
        assert_eq!((report.checked, report.unchecked), (0, 1), "{:?}", report.lines);
        assert!(report.lines[0].starts_with("! data/cameras/cameras.xml — cannot inspect darktable-org/rawspeed:data/cameras.xml"), "{:?}", report.lines);
        assert!(result.expect_err("an unchecked row must fail").to_string().contains("0 checked, 1 unchecked"));
        Ok(())
    }

    #[test]
    fn offline_reads_only_what_a_blobless_clone_holds() -> Result<()> {
        let (root, full, _) = fixture("pins-blobless");
        std::fs::write(full.join(DATA), "<Cameras><Camera/></Cameras>\n")?;
        git(&full, &["commit", "--quiet", "-am", "Add a camera"]);
        git(&full, &["config", "uploadpack.allowFilter", "true"]);
        let remote = root.join("remote");
        std::fs::rename(&full, &remote)?;
        git(&root, &["clone", "--quiet", "--filter=blob:none", "--no-checkout", &format!("file://{}", remote.display()), "target/upstream/rawspeed"]);
        let promisor = git(&root.join("target/upstream/rawspeed"), &["config", "remote.origin.promisor"]);
        let report = offline(&root)?;
        std::fs::remove_dir_all(&root)?;
        assert_eq!(promisor, "true", "the clone must be blob-less");
        assert_eq!((report.checked, report.unchecked), (0, 1), "{:?}", report.lines);
        assert!(
            report.lines[0].starts_with("! data/cameras/cameras.xml — cannot read darktable-org/rawspeed:data/cameras.xml at origin/HEAD"),
            "{:?}",
            report.lines
        );
        Ok(())
    }

    #[test]
    fn static_pins_check_their_files_and_tags_are_unchecked_offline() -> Result<()> {
        let root = temp_dir("pins-static");
        std::fs::create_dir_all(root.join("docs"))?;
        std::fs::write(root.join("dict.gz"), "words")?;
        std::fs::write(root.join("LOCAL.md"), "egui-wgpu 0.36.2\n")?;
        let sha = hex::encode(Sha256::digest(b"words"));
        std::fs::write(
            root.join("docs/upstream-pins.toml"),
            format!(
                "[[pin]]\nname = \"Dictionary\"\nkind = \"static\"\nnote = \"SCOWL\"\nfiles = {{ \"dict.gz\" = \"{sha}\" }}\n\n\
                 [[pin]]\nname = \"potrace\"\nkind = \"static\"\nnote = \"tarball\"\n\n\
                 [[pin]]\nname = \"egui\"\nkind = \"tag\"\nrepository = \"emilk/egui\"\ntag = \"0.36.2\"\npinned_in = \"LOCAL.md\"\n\n\
                 [[pin]]\nname = \"stale\"\nkind = \"tag\"\nrepository = \"emilk/egui\"\ntag = \"0.37.0\"\npinned_in = \"LOCAL.md\"\n"
            ),
        )?;
        let report = offline(&root)?;
        std::fs::write(root.join("dict.gz"), "word")?;
        let changed = offline(&root)?;
        std::fs::remove_dir_all(&root)?;
        assert_eq!(
            report.lines,
            [
                "✓ Dictionary — 1 file(s) match; not watched upstream: SCOWL",
                "✓ potrace — not watched upstream: tarball",
                "! egui — emilk/egui tags not checked offline",
                "! stale — LOCAL.md does not mention 0.37.0",
            ]
        );
        assert_eq!((report.checked, report.unchecked, report.changed), (2, 1, 1));
        assert_eq!(changed.changed, 2, "{:?}", changed.lines);
        assert!(!changed.lines.iter().any(|line| line.starts_with("✓ Dictionary")), "{:?}", changed.lines);
        Ok(())
    }

    #[test]
    fn a_tag_is_mentioned_only_as_a_whole_version() {
        assert!(mentions("egui-wgpu 0.36.2.\n", "0.36.2"));
        assert!(mentions("`2200871d` (13.59 snapshot)", "13.59"));
        assert!(mentions("\"version\": \"3.44.0\"", "3.44.0"));
        for text in ["0.36.21", "10.36.2", "0.36.2.1"] {
            assert!(!mentions(text, "0.36.2"), "{text}");
        }
    }

    #[test]
    fn newer_tags_are_release_tags_after_the_pin() {
        let listing = "a\trefs/tags/0.36.2\nb\trefs/tags/0.37.0-beta\nc\trefs/tags/0.37.0\nd\trefs/tags/0.36.10\ne\trefs/tags/0.4.0\nf\trefs/heads/main\n";
        assert_eq!(newer_tags(listing, "0.36.2"), Some(vec!["0.36.10".to_string(), "0.37.0".to_string()]));
        assert_eq!(newer_tags(listing, "0.37.0"), Some(vec![]));
        assert_eq!(newer_tags("a\trefs/tags/v3.44.0\nb\trefs/tags/v3.45.0\n", "v3.44.0"), Some(vec!["v3.45.0".to_string()]));
        assert_eq!(newer_tags(listing, "0.36.1"), None);
    }

    /// Every pinned file in the repository still has the bytes its pin records. An empty cache
    /// keeps the result independent of the clones under target/upstream.
    #[test]
    fn the_repository_pins_match_their_files() -> Result<()> {
        let cache = temp_dir("pins-repository");
        let report = check(&crate::root(), &cache, true);
        std::fs::remove_dir_all(&cache)?;
        let report = report?;
        assert_eq!(report.changed, 0, "{:#?}", report.lines);
        assert!(report.checked > 0, "{:#?}", report.lines);
        Ok(())
    }
}
