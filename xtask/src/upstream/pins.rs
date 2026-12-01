//! `cargo xtask pins-check [--offline]`: the sources pinned in docs/upstream-pins.toml (neither
//! storytold code upstreams nor PORTS.md rows) still have their pinned bytes, and which upstreams
//! have a newer file, release, crate version, icon or licence text. Report only: nothing is written.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};

use super::git::{git_cached, git_out, is_ancestor, ls_remote, prefetch, resolve_commit, tree_blobs};
use crate::{Fetcher, sha256_hex};

/// Fetches the body at a URL; tests pass their own.
type Get<'a> = &'a dyn Fn(&str) -> Result<Vec<u8>>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PinsFile {
    pin: Vec<Pin>,
}

/// A pinned source. Its files must keep their pinned bytes; upstream rows and `watch` follow its
/// upstream. A pin with neither is not watched, and `note` says why.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Pin {
    name: String,
    #[serde(default)]
    note: String,
    /// Files with no upstream file to compare with: path from the repository root = sha256.
    #[serde(default)]
    files: BTreeMap<String, String>,
    /// A JSON list of `UpstreamFile`s whose `file` is beside the list.
    manifest: Option<String>,
    /// `UpstreamFile`s whose `file` is from the repository root.
    #[serde(default)]
    upstream: Vec<UpstreamFile>,
    watch: Option<Watch>,
}

/// How an upstream is followed. `pinned_in` is the file of ours that records the pin and must
/// mention it.
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
enum Watch {
    /// A release `tag` of GitHub `repository`; newer release tags are reported.
    Tag { repository: String, tag: String, pinned_in: String },
    /// Commit `revision` of GitHub `repository`; a move of `branch` is reported.
    Branch { repository: String, revision: String, branch: String, pinned_in: String },
    /// A crates.io crate vendored at `version` with our `patch`; a newer release is reported with
    /// whether the patch applies to it.
    Crate {
        #[serde(rename = "crate")]
        name: String,
        version: String,
        pinned_in: String,
        patch: String,
    },
    /// The upstream icons of an icon source manifest, set by set against the newest release.
    Icons { list: String },
    /// The licence texts in a JSON list of `Licence`s; any change needs a person.
    Licences { list: String },
}

/// Our `file` is `path` in GitHub `repository` at `revision`.
#[derive(Deserialize)]
struct UpstreamFile {
    file: String,
    repository: String,
    revision: String,
    path: String,
    sha256: String,
}

/// A licence text: `url` is the file behind `source`, the licence page crates/li-ai shows.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Licence {
    source: String,
    url: String,
    sha256: String,
}

/// The parts of assets/icons/source-manifest.json that name upstream icons.
#[derive(Deserialize)]
struct IconSources {
    sets: BTreeMap<String, IconSet>,
    tools: Vec<IconTool>,
}

#[derive(Deserialize)]
struct IconSet {
    name: String,
    version: Option<String>,
    commit: Option<String>,
    /// `https://github.com/<repository>/blob/<revision>/<path>`, with `{commit}`, `{version}` and
    /// `{source}` placeholders; absent for our own icons.
    url: Option<String>,
}

#[derive(Deserialize)]
struct IconTool {
    set: String,
    source: String,
}

/// How a result is marked, as `upstream-check` marks them.
#[derive(Clone, Copy)]
enum Mark {
    /// `✓`: matches its pin, and the upstream has nothing newer.
    Checked,
    /// `•`: matches its pin; the upstream has a newer version.
    Newer,
    /// `?`: the upstream changed in a way a person must look at.
    NeedsHelp,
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
    needs_help: usize,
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
            Mark::NeedsHelp => {
                self.needs_help += 1;
                '?'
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
        let total = self.checked + self.needs_help + self.unchecked + self.changed;
        format!(
            "{total} pin result(s): {} checked, {} unchecked, {} not matching their pin, {} needing help, {} with a newer upstream version.",
            self.checked, self.unchecked, self.changed, self.needs_help, self.newer
        )
    }

    fn failed(&self) -> bool {
        self.needs_help + self.unchecked + self.changed != 0
    }
}

pub fn run(root: &Path, args: &[String]) -> Result<()> {
    let offline = match args {
        [] => false,
        [flag] if flag == "--offline" => true,
        _ => bail!("usage: cargo xtask pins-check [--offline]"),
    };
    let report = check(root, &root.join("target").join("upstream"), offline, &download)?;
    for line in &report.lines {
        println!("{line}");
    }
    let summary = report.summary();
    println!("{summary}");
    if report.failed() {
        bail!("Incomplete pins check: {summary}");
    }
    Ok(())
}

fn download(url: &str) -> Result<Vec<u8>> {
    let mut response = crate::xtask_agent().get(url).call().with_context(|| format!("GET {url}"))?;
    response.body_mut().read_to_vec().with_context(|| format!("GET {url}"))
}

/// Checks the pins of `root`, with upstream clones cached under `cache`.
fn check(root: &Path, cache: &Path, offline: bool, get: Get) -> Result<Report> {
    let pins: PinsFile = toml::from_str(&read(root, "docs/upstream-pins.toml")?).context("parse docs/upstream-pins.toml")?;
    let mut checker = Checker { root, cache, offline, get, fetcher: Fetcher::new(offline) };
    let mut report = Report::default();
    for pin in &pins.pin {
        if let Some(manifest) = &pin.manifest {
            for row in read_json::<Vec<UpstreamFile>>(root, manifest)? {
                report.add(checker.file(&beside(manifest, &row.file), &row)?);
            }
        }
        for row in &pin.upstream {
            report.add(checker.file(&row.file, row)?);
        }
        let matched = checker.hashes(&pin.files, &mut report);
        match &pin.watch {
            Some(watch) => {
                for line in checker.watch(&pin.name, watch)? {
                    report.add(line);
                }
            }
            None if matched && pin.manifest.is_none() && pin.upstream.is_empty() => {
                let what = if pin.files.is_empty() { String::new() } else { format!("{} file(s) match; ", pin.files.len()) };
                report.add((Mark::Checked, format!("{} — {what}not watched upstream: {}", pin.name, pin.note)));
            }
            None => {}
        }
    }
    Ok(report)
}

fn read(root: &Path, path: &str) -> Result<String> {
    std::fs::read_to_string(root.join(path)).with_context(|| path.to_string())
}

fn read_json<T: DeserializeOwned>(root: &Path, path: &str) -> Result<T> {
    serde_json::from_str(&read(root, path)?).with_context(|| format!("parse {path}"))
}

/// A manifest's `file`, from the repository root.
fn beside(manifest: &str, file: &str) -> String {
    Path::new(manifest).with_file_name(file).to_string_lossy().into_owned()
}

fn github(repository: &str) -> String {
    format!("https://github.com/{repository}")
}

fn short(revision: &str) -> &str {
    &revision[..7.min(revision.len())]
}

struct Checker<'a> {
    root: &'a Path,
    cache: &'a Path,
    offline: bool,
    get: Get<'a>,
    fetcher: Fetcher,
}

impl Checker<'_> {
    /// The clone of GitHub `repository` under the cache, fetched once per run; `None` when the
    /// fetch failed. Offline it is whatever the cache holds.
    fn clone_of(&mut self, repository: &str) -> Result<Option<PathBuf>> {
        let name = repository.rsplit('/').next().unwrap_or(repository);
        let clone = self.cache.join(name.to_ascii_lowercase());
        Ok(self.fetcher.fetch(&github(repository), &clone)?.then_some(clone))
    }

    /// Our bytes at `ours` must match the row's hash and the upstream file at its revision; a
    /// different or removed file at the upstream tip is reported. Offline, only what the clone
    /// holds is read.
    fn file(&mut self, ours: &str, row: &UpstreamFile) -> Result<(Mark, String)> {
        let upstream = format!("{}:{}", row.repository, row.path);
        let short = short(&row.revision);
        match sha256_hex(&self.root.join(ours)) {
            Ok(sha) if sha == row.sha256 => {}
            Ok(sha) => return Ok((Mark::Changed, format!("{ours} — sha256 {sha} is not the pinned {}", row.sha256))),
            Err(e) => return Ok((Mark::Changed, format!("{ours} — {e:#}"))),
        }
        let Some(clone) = self.clone_of(&row.repository)? else {
            return Ok((Mark::Unchecked, format!("{ours}: could not fetch {}", github(&row.repository))));
        };
        let blob = |rev: &str| {
            git_cached(&clone, &["rev-parse", "--verify", &format!("{rev}:{}", row.path)]).map(|id| String::from_utf8_lossy(&id).trim().to_string())
        };
        let pinned = match blob(&row.revision) {
            Ok(pinned) => pinned,
            Err(e) => return Ok((Mark::Unchecked, format!("{ours} — cannot inspect {upstream}: {e:#}"))),
        };
        // Hashed in the clone so the id uses the clone's object format.
        if git_out(&clone, &["hash-object", "--no-filters", "--", &self.root.join(ours).to_string_lossy()])? != pinned {
            return Ok((Mark::Changed, format!("{ours} — not the bytes of {upstream} at {short}")));
        }
        let tip = match blob("origin/HEAD") {
            Ok(tip) => tip,
            Err(_) if git_cached(&clone, &["rev-parse", "--verify", "origin/HEAD"]).is_ok() => {
                return Ok((Mark::Newer, format!("{ours} — {upstream} was removed after {short}")));
            }
            Err(e) => return Ok((Mark::Unchecked, format!("{ours} — cannot inspect {upstream} at origin/HEAD: {e:#}"))),
        };
        if tip == pinned {
            return Ok((Mark::Checked, format!("{ours} — {upstream} unchanged since {short}")));
        }
        if !self.offline
            && let Err(e) = prefetch(&clone, [tip.as_str()])
        {
            return Ok((Mark::Unchecked, format!("{ours} — cannot download {upstream} at origin/HEAD: {e:#}")));
        }
        let bytes = match git_cached(&clone, &["cat-file", "blob", &tip]) {
            Ok(bytes) => bytes,
            Err(e) => return Ok((Mark::Unchecked, format!("{ours} — cannot read {upstream} at origin/HEAD: {e:#}"))),
        };
        let sha = hex::encode(Sha256::digest(&bytes));
        Ok((Mark::Newer, format!("{ours} — {upstream} changed since {short}: sha256 {sha} at origin/HEAD")))
    }

    /// One line per file that does not match its pinned sha256; whether all match.
    fn hashes(&self, files: &BTreeMap<String, String>, report: &mut Report) -> bool {
        let mut matched = true;
        for (file, pinned) in files {
            match sha256_hex(&self.root.join(file)) {
                Ok(sha) if &sha == pinned => {}
                Ok(sha) => {
                    matched = false;
                    report.add((Mark::Changed, format!("{file} — sha256 {sha} is not the pinned {pinned}")));
                }
                Err(e) => {
                    matched = false;
                    report.add((Mark::Changed, format!("{file} — {e:#}")));
                }
            }
        }
        matched
    }

    fn watch(&mut self, name: &str, watch: &Watch) -> Result<Vec<(Mark, String)>> {
        Ok(match watch {
            Watch::Tag { repository, tag, pinned_in } => vec![self.tag(name, repository, tag, pinned_in)?],
            Watch::Branch { repository, revision, branch, pinned_in } => vec![self.branch(name, &github(repository), revision, branch, pinned_in)?],
            Watch::Crate { name: krate, version, pinned_in, patch } => vec![self.krate(name, krate, version, pinned_in, patch)?],
            Watch::Icons { list } => self.icons(list)?,
            Watch::Licences { list } => self.licences(name, list)?,
        })
    }

    /// A line when `pinned_in` does not mention `pin`: the pin and our record of it disagree.
    fn unrecorded(&self, name: &str, pinned_in: &str, pin: &str) -> Result<Option<(Mark, String)>> {
        Ok((!mentions(&read(self.root, pinned_in)?, pin)).then(|| (Mark::Changed, format!("{name} — {pinned_in} does not mention {pin}"))))
    }

    fn tag(&self, name: &str, repository: &str, tag: &str, pinned_in: &str) -> Result<(Mark, String)> {
        if let Some(line) = self.unrecorded(name, pinned_in, tag.trim_start_matches('v'))? {
            return Ok(line);
        }
        if self.offline {
            return Ok((Mark::Unchecked, format!("{name} — {repository} tags not checked offline")));
        }
        let listing = match ls_remote(self.root, &["--tags", "--refs", &github(repository)]) {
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

    fn branch(&self, name: &str, url: &str, revision: &str, branch: &str, pinned_in: &str) -> Result<(Mark, String)> {
        if let Some(line) = self.unrecorded(name, pinned_in, revision)? {
            return Ok(line);
        }
        if self.offline {
            return Ok((Mark::Unchecked, format!("{name} — {url} not checked offline")));
        }
        let head = match ls_remote(self.root, &[url, &format!("refs/heads/{branch}")]) {
            Ok(listing) => listing.split_whitespace().next().map(str::to_string),
            Err(e) => return Ok((Mark::Unchecked, format!("{name} — {e:#}"))),
        };
        Ok(match head {
            None => (Mark::Unchecked, format!("{name} — {url} has no branch {branch}")),
            Some(head) if head == revision => (Mark::Checked, format!("{name} — {url} {branch} is still at {}", short(revision))),
            Some(head) => (Mark::Newer, format!("{name} — {url} {branch} moved from {} to {}; the pin is in {pinned_in}", short(revision), short(&head))),
        })
    }

    fn krate(&self, name: &str, krate: &str, version: &str, pinned_in: &str, patch: &str) -> Result<(Mark, String)> {
        if let Some(line) = self.unrecorded(name, pinned_in, version)? {
            return Ok(line);
        }
        if self.offline {
            return Ok((Mark::Unchecked, format!("{name} — crates.io not checked offline")));
        }
        let index = match (self.get)(&format!("https://index.crates.io/{}", index_path(krate))) {
            Ok(index) => index,
            Err(e) => return Ok((Mark::Unchecked, format!("{name} — {e:#}"))),
        };
        let Some(newest) = newest_version(&index) else {
            return Ok((Mark::Unchecked, format!("{name} — crates.io lists no release of {krate}")));
        };
        if release(&newest) <= release(version) {
            return Ok((Mark::Checked, format!("{name} — {krate} {version} is the newest release on crates.io")));
        }
        let fails = (self.get)(&format!("https://static.crates.io/crates/{krate}/{krate}-{newest}.crate"))
            .and_then(|tarball| patch_fails(&tarball, &format!("{krate}-{newest}"), &self.root.join(patch)));
        Ok(match fails {
            Ok(None) => (Mark::Newer, format!("{name} — crates.io has {krate} {newest}; {patch} applies to it (the pin is in {pinned_in})")),
            Ok(Some(why)) => (Mark::NeedsHelp, format!("{name} — crates.io has {krate} {newest}; {patch} does not apply: {why}")),
            Err(e) => (Mark::Unchecked, format!("{name} — {krate} {newest}: {e:#}")),
        })
    }

    fn icons(&mut self, list: &str) -> Result<Vec<(Mark, String)>> {
        let sources: IconSources = read_json(self.root, list)?;
        let mut lines = Vec::new();
        for (key, set) in &sources.sets {
            let Some(url) = &set.url else { continue };
            let (repository, pinned, path) = icon_upstream(url, set).with_context(|| format!("{list}: set {key}"))?;
            let before = path.split("{source}").next().unwrap_or_default();
            let dir = &before[..before.rfind('/').map_or(0, |slash| slash + 1)];
            let mut paths: Vec<String> = sources.tools.iter().filter(|tool| &tool.set == key).map(|tool| path.replace("{source}", &tool.source)).collect();
            paths.sort();
            paths.dedup();
            lines.push(self.icon_set(&set.name, &repository, &pinned, dir, &paths)?);
        }
        Ok(lines)
    }

    /// Each icon at the pinned revision against the newest release that contains it, or the main
    /// branch when there is none. Changed icons are reported, never replaced. `dir` is the
    /// directory that holds every path.
    fn icon_set(&mut self, name: &str, repository: &str, pinned: &str, dir: &str, paths: &[String]) -> Result<(Mark, String)> {
        let Some(clone) = self.clone_of(repository)? else {
            return Ok((Mark::Unchecked, format!("{name} icons — could not fetch {}", github(repository))));
        };
        // A commit the clone has comes with its trees, so listing them cannot download anything.
        let blobs = |rev: &str| -> Result<BTreeMap<String, String>> {
            let blobs = tree_blobs(&clone, &resolve_commit(&clone, rev)?, dir)?;
            Ok(blobs.into_iter().map(|(path, id)| (format!("{dir}{path}"), id)).collect())
        };
        let old = match blobs(pinned) {
            Ok(old) => old,
            Err(e) => return Ok((Mark::Unchecked, format!("{name} icons — {e:#}"))),
        };
        let missing: Vec<&str> = paths.iter().filter(|path| !old.contains_key(*path)).map(String::as_str).collect();
        if !missing.is_empty() {
            return Ok((Mark::Unchecked, format!("{name} icons — not in {repository} at {}: {}", short(pinned), missing.join(", "))));
        }
        let newest = newest_release(&clone, pinned)?;
        let new = match blobs(&newest) {
            Ok(new) => new,
            Err(e) => return Ok((Mark::Unchecked, format!("{name} icons — {e:#}"))),
        };
        let changed: Vec<&str> = paths.iter().filter(|path| new.get(*path) != old.get(*path)).map(String::as_str).collect();
        Ok(if changed.is_empty() {
            (Mark::Checked, format!("{name} icons — {} icon(s) of {repository} unchanged from {} to {newest}", paths.len(), short(pinned)))
        } else {
            let count = format!("{} of {} icon(s)", changed.len(), paths.len());
            (Mark::Newer, format!("{name} icons — {count} changed or removed in {repository} from {} to {newest}: {}", short(pinned), changed.join(", ")))
        })
    }

    fn licences(&self, name: &str, list: &str) -> Result<Vec<(Mark, String)>> {
        let rows: Vec<Licence> = read_json(self.root, list)?;
        if self.offline {
            return Ok(vec![(Mark::Unchecked, format!("{name} — {} licence text(s) not fetched offline", rows.len()))]);
        }
        Ok(rows
            .iter()
            .map(|row| match (self.get)(&row.url) {
                Err(e) => (Mark::Unchecked, format!("{} — {e:#}", row.url)),
                Ok(text) => {
                    let sha = hex::encode(Sha256::digest(&text));
                    if sha == row.sha256 {
                        (Mark::Checked, format!("{} — licence text unchanged", row.url))
                    } else {
                        (Mark::NeedsHelp, format!("{} — licence text changed (sha256 {sha}, pinned {}): review it for {}", row.url, row.sha256, row.source))
                    }
                }
            })
            .collect())
    }
}

/// The GitHub repository, pinned revision and path template of an icon set's `url`.
fn icon_upstream(url: &str, set: &IconSet) -> Result<(String, String, String)> {
    let (repository, rest) = url.strip_prefix("https://github.com/").and_then(|url| url.split_once("/blob/")).context("url is not a GitHub blob URL")?;
    let (revision, path) = rest.split_once('/').context("url has no path")?;
    let revision =
        revision.replace("{commit}", set.commit.as_deref().unwrap_or("{commit}")).replace("{version}", set.version.as_deref().unwrap_or("{version}"));
    if revision.contains('{') {
        bail!("url names a revision the set does not record: {revision}");
    }
    Ok((repository.to_string(), revision, path.to_string()))
}

/// The newest release tag of `clone` that contains `pinned`, or `origin/HEAD`.
fn newest_release(clone: &Path, pinned: &str) -> Result<String> {
    let tags = String::from_utf8_lossy(&git_cached(clone, &["tag", "--list"])?).into_owned();
    Ok(match tags.lines().filter_map(|tag| Some((release(tag)?, tag))).max() {
        Some((_, tag)) if is_ancestor(clone, pinned, tag)? => tag.to_string(),
        _ => "origin/HEAD".to_string(),
    })
}

/// A release version as numbers: dotted digits with an optional `v`; pre-releases are `None`.
fn release(tag: &str) -> Option<Vec<u64>> {
    tag.strip_prefix('v').unwrap_or(tag).split('.').map(|n| n.parse().ok()).collect()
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
/// when `pinned` is not among them.
fn newer_tags(listing: &str, pinned: &str) -> Option<Vec<String>> {
    let mut tags: Vec<(Vec<u64>, &str)> =
        listing.lines().filter_map(|line| line.split_once("\trefs/tags/")).filter_map(|(_, tag)| Some((release(tag)?, tag))).collect();
    let pinned = tags.iter().find(|(_, tag)| *tag == pinned)?.0.clone();
    tags.retain(|(v, _)| *v > pinned);
    tags.sort();
    Some(tags.into_iter().map(|(_, tag)| tag.to_string()).collect())
}

/// Where crates.io's sparse index keeps a crate's versions.
fn index_path(krate: &str) -> String {
    let name = krate.to_ascii_lowercase();
    match name.len() {
        1 | 2 => format!("{}/{name}", name.len()),
        3 => format!("3/{}/{name}", &name[..1]),
        _ => format!("{}/{}/{name}", &name[..2], &name[2..4]),
    }
}

/// The newest release that is not yanked in a sparse index file.
fn newest_version(index: &[u8]) -> Option<String> {
    #[derive(Deserialize)]
    struct Version {
        vers: String,
        yanked: bool,
    }
    String::from_utf8_lossy(index)
        .lines()
        .filter_map(|line| serde_json::from_str::<Version>(line).ok())
        .filter(|v| !v.yanked)
        .filter_map(|v| Some((release(&v.vers)?, v.vers)))
        .max()
        .map(|(_, vers)| vers)
}

/// Why `patch` does not apply to the `.crate` `tarball` (files under `top/`), or `None` when it
/// applies.
fn patch_fails(tarball: &[u8], top: &str, patch: &Path) -> Result<Option<String>> {
    let dir = std::env::temp_dir().join(format!("li-pins-{top}-{}", std::process::id()));
    let fails = unpack_and_apply(tarball, &dir, top, patch);
    let removed = std::fs::remove_dir_all(&dir);
    // A failed unpack may leave nothing to remove; its own error matters more.
    let fails = fails?;
    removed.with_context(|| format!("remove {}", dir.display()))?;
    Ok(fails)
}

fn unpack_and_apply(tarball: &[u8], dir: &Path, top: &str, patch: &Path) -> Result<Option<String>> {
    tar::Archive::new(flate2::read::GzDecoder::new(tarball)).unpack(dir).context("cannot unpack the crate")?;
    // The ceiling keeps git from reading the patch against a repository around the temp dir.
    let out = Command::new("git")
        .current_dir(dir.join(top))
        .env("GIT_CEILING_DIRECTORIES", dir)
        .args(["apply", "--check"])
        .arg(patch)
        .output()
        .context("could not run git")?;
    Ok((!out.status.success()).then(|| String::from_utf8_lossy(&out.stderr).lines().next().unwrap_or("git apply failed").to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::upstream::test_support::{git, temp_dir};

    const DATA: &str = "data/cameras.xml";

    fn no_network(url: &str) -> Result<Vec<u8>> {
        bail!("no network in tests: {url}")
    }

    fn offline(root: &Path) -> Result<Report> {
        check(root, &root.join("target/upstream"), true, &no_network)
    }

    fn checker<'a>(root: &'a Path, get: Get<'a>) -> Checker<'a> {
        Checker { root, cache: root, offline: false, get, fetcher: Fetcher::new(true) }
    }

    fn sha(bytes: &[u8]) -> String {
        hex::encode(Sha256::digest(bytes))
    }

    /// A repository with a pinned file copied from a cached upstream clone at its first commit.
    fn fixture(name: &str) -> (PathBuf, PathBuf, String) {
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
        std::fs::write(
            root.join("data/cameras/manifest.json"),
            format!(
                r#"[{{"file": "cameras.xml", "repository": "darktable-org/rawspeed", "revision": "{pinned}", "path": "{DATA}", "sha256": "{}"}}]"#,
                sha(b"<Cameras/>\n")
            ),
        )
        .unwrap();
        std::fs::write(root.join("docs/upstream-pins.toml"), "[[pin]]\nname = \"Camera data\"\nmanifest = \"data/cameras/manifest.json\"\n").unwrap();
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
        std::fs::write(root.join("data/cameras/manifest.json"), manifest.replace(&sha(b"<Cameras/>\n"), &sha(edited.as_bytes())))?;
        let report = offline(&root)?;
        std::fs::remove_dir_all(&root)?;
        assert_eq!(report.changed, 1, "{:?}", report.lines);
        assert!(report.lines[0].contains("not the bytes of darktable-org/rawspeed:data/cameras.xml"), "{:?}", report.lines);
        Ok(())
    }

    #[test]
    fn a_newer_or_removed_upstream_file_is_reported() -> Result<()> {
        let (root, clone, pinned) = fixture("pins-newer");
        std::fs::write(clone.join(DATA), "<Cameras><Camera/></Cameras>\n")?;
        git(&clone, &["commit", "--quiet", "-am", "Add a camera"]);
        git(&clone, &["update-ref", "refs/remotes/origin/HEAD", "HEAD"]);
        let newer = offline(&root)?;
        git(&clone, &["rm", "--quiet", DATA]);
        git(&clone, &["commit", "--quiet", "-m", "Drop cameras"]);
        git(&clone, &["update-ref", "refs/remotes/origin/HEAD", "HEAD"]);
        let removed = offline(&root)?;
        std::fs::remove_dir_all(&root)?;
        let upstream = format!("darktable-org/rawspeed:data/cameras.xml changed since {}", &pinned[..7]);
        assert_eq!((newer.checked, newer.newer, newer.unchecked, newer.changed), (1, 1, 0, 0), "{:?}", newer.lines);
        assert_eq!(newer.lines, [format!("• data/cameras/cameras.xml — {upstream}: sha256 {} at origin/HEAD", sha(b"<Cameras><Camera/></Cameras>\n"))]);
        assert_eq!(removed.lines, [format!("• data/cameras/cameras.xml — darktable-org/rawspeed:data/cameras.xml was removed after {}", &pinned[..7])]);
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
    fn static_pins_check_their_files_and_watches_are_unchecked_offline() -> Result<()> {
        let root = temp_dir("pins-static");
        std::fs::create_dir_all(root.join("docs"))?;
        std::fs::write(root.join("dict.gz"), "words")?;
        std::fs::write(root.join("LOCAL.md"), "egui-wgpu 0.36.2\n")?;
        std::fs::write(
            root.join("docs/upstream-pins.toml"),
            format!(
                "[[pin]]\nname = \"Dictionary\"\nnote = \"SCOWL\"\nfiles = {{ \"dict.gz\" = \"{}\" }}\n\n\
                 [[pin]]\nname = \"potrace\"\nnote = \"tarball\"\n\n\
                 [[pin]]\nname = \"egui\"\nwatch = {{ kind = \"tag\", repository = \"emilk/egui\", tag = \"0.36.2\", pinned_in = \"LOCAL.md\" }}\n\n\
                 [[pin]]\nname = \"stale\"\nwatch = {{ kind = \"tag\", repository = \"emilk/egui\", tag = \"0.37.0\", pinned_in = \"LOCAL.md\" }}\n\n\
                 [[pin]]\nname = \"egui-wgpu\"\nwatch = {{ kind = \"crate\", crate = \"egui-wgpu\", version = \"0.36.2\", pinned_in = \"LOCAL.md\", patch = \"p\" }}\n",
                sha(b"words")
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
                "! egui-wgpu — crates.io not checked offline",
            ]
        );
        assert_eq!((report.checked, report.unchecked, report.changed), (2, 2, 1));
        assert_eq!(changed.changed, 2, "{:?}", changed.lines);
        assert!(!changed.lines.iter().any(|line| line.starts_with("✓ Dictionary")), "{:?}", changed.lines);
        Ok(())
    }

    #[test]
    fn a_misspelled_key_fails_to_parse() {
        for pin in ["file = { \"dict.gz\" = \"00\" }", "watch = { kind = \"tag\", repository = \"r\", tag = \"1.0\", pinned-in = \"LOCAL.md\" }"] {
            let root = temp_dir("pins-misspelled");
            std::fs::create_dir_all(root.join("docs")).unwrap();
            std::fs::write(root.join("docs/upstream-pins.toml"), format!("[[pin]]\nname = \"Dictionary\"\n{pin}\n")).unwrap();
            let report = offline(&root);
            std::fs::remove_dir_all(&root).unwrap();
            assert!(format!("{:#}", report.err().expect("a misspelled key must not parse")).contains("unknown field"), "{pin}");
        }
    }

    #[test]
    fn icons_changed_in_the_newest_release_are_reported() -> Result<()> {
        let root = temp_dir("pins-icons");
        let clone = root.join("lucide");
        std::fs::create_dir_all(clone.join("icons"))?;
        git(&clone, &["init", "--quiet"]);
        std::fs::write(clone.join("icons/a.svg"), "<svg/>")?;
        std::fs::write(clone.join("icons/b-ü.svg"), "<svg/>")?;
        git(&clone, &["add", "."]);
        git(&clone, &["commit", "--quiet", "-m", "Icons"]);
        git(&clone, &["tag", "1.0.0"]);
        let pinned = git(&clone, &["rev-parse", "HEAD"]);
        std::fs::write(clone.join("icons/b-ü.svg"), "<svg><path/></svg>")?;
        git(&clone, &["commit", "--quiet", "-am", "Redraw b"]);
        git(&clone, &["tag", "1.1.0"]);
        git(&clone, &["tag", "2.0.0-beta"]);
        git(&clone, &["update-ref", "refs/remotes/origin/HEAD", "HEAD"]);
        std::fs::write(
            root.join("icons.json"),
            format!(
                r#"{{"sets": {{"lucide": {{"name": "Lucide", "version": "1.0.0", "commit": "{pinned}", "url": "https://github.com/lucide-icons/lucide/blob/{{commit}}/icons/{{source}}.svg"}},
                   "local-image": {{"name": "Ours"}}}},
                   "tools": [{{"set": "lucide", "source": "a"}}, {{"set": "lucide", "source": "b-ü"}}, {{"set": "local-image", "source": "c"}}]}}"#
            ),
        )?;
        let lines = checker(&root, &no_network).icons("icons.json");
        std::fs::remove_dir_all(&root)?;
        let lines: Vec<String> = lines?.into_iter().map(|(_, line)| line).collect();
        assert_eq!(lines, [format!("Lucide icons — 1 of 2 icon(s) changed or removed in lucide-icons/lucide from {} to 1.1.0: icons/b-ü.svg", &pinned[..7])]);
        Ok(())
    }

    #[test]
    fn a_newer_crate_is_reported_with_whether_the_patch_applies() -> Result<()> {
        let root = temp_dir("pins-crate");
        std::fs::write(root.join("LOCAL.md"), "egui-wgpu 0.36.2\n")?;
        std::fs::write(root.join("local.patch"), "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1 +1 @@\n-upstream\n+ours\n")?;
        let index = "{\"vers\":\"0.36.2\",\"yanked\":false}\n{\"vers\":\"0.37.0\",\"yanked\":false}\n{\"vers\":\"0.38.0\",\"yanked\":true}\n{\"vers\":\"0.39.0-alpha\",\"yanked\":false}\n";
        let tarball = |lib: &str| -> Vec<u8> {
            let mut builder = tar::Builder::new(flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast()));
            let mut header = tar::Header::new_gnu();
            header.set_size(lib.len() as u64);
            header.set_mode(0o644);
            builder.append_data(&mut header, "egui-wgpu-0.37.0/src/lib.rs", lib.as_bytes()).unwrap();
            builder.into_inner().unwrap().finish().unwrap()
        };
        let report = |lib: &'static str| {
            let get = move |url: &str| -> Result<Vec<u8>> {
                match url {
                    "https://index.crates.io/eg/ui/egui-wgpu" => Ok(index.as_bytes().to_vec()),
                    "https://static.crates.io/crates/egui-wgpu/egui-wgpu-0.37.0.crate" => Ok(tarball(lib)),
                    _ => bail!("unexpected {url}"),
                }
            };
            checker(&root, &get).krate("egui-wgpu", "egui-wgpu", "0.36.2", "LOCAL.md", "local.patch")
        };
        let (applies, conflicts) = (report("upstream\n"), report("rewritten\n"));
        std::fs::remove_dir_all(&root)?;
        let (mark, line) = applies?;
        assert!(matches!(mark, Mark::Newer), "{line}");
        assert_eq!(line, "egui-wgpu — crates.io has egui-wgpu 0.37.0; local.patch applies to it (the pin is in LOCAL.md)");
        let (mark, line) = conflicts?;
        assert!(matches!(mark, Mark::NeedsHelp), "{line}");
        assert!(line.starts_with("egui-wgpu — crates.io has egui-wgpu 0.37.0; local.patch does not apply: error:"), "{line}");
        Ok(())
    }

    #[test]
    fn a_changed_licence_text_needs_help() -> Result<()> {
        let root = temp_dir("pins-licences");
        std::fs::write(
            root.join("licences.json"),
            format!(
                r#"[{{"source": "https://example.invalid/a", "url": "https://example.invalid/a/LICENSE", "sha256": "{}"}},
                    {{"source": "https://example.invalid/b", "url": "https://example.invalid/b/LICENSE", "sha256": "{}"}}]"#,
                sha(b"MIT"),
                sha(b"MIT")
            ),
        )?;
        let get = |url: &str| -> Result<Vec<u8>> { Ok(if url.contains("/a/") { b"MIT".to_vec() } else { b"Non-commercial".to_vec() }) };
        let mut report = Report::default();
        for line in checker(&root, &get).licences("Models", "licences.json")? {
            report.add(line);
        }
        std::fs::remove_dir_all(&root)?;
        assert_eq!(report.lines[0], "✓ https://example.invalid/a/LICENSE — licence text unchanged");
        assert!(
            report.lines[1].starts_with(&format!("? https://example.invalid/b/LICENSE — licence text changed (sha256 {}", sha(b"Non-commercial"))),
            "{:?}",
            report.lines
        );
        assert!(report.failed());
        Ok(())
    }

    #[test]
    fn a_moved_branch_is_reported() -> Result<()> {
        let root = temp_dir("pins-branch");
        let remote = root.join("fonts");
        std::fs::create_dir_all(&remote)?;
        git(&remote, &["init", "--quiet"]);
        git(&remote, &["commit", "--quiet", "--allow-empty", "-m", "Fonts"]);
        let pinned = git(&remote, &["rev-parse", "HEAD"]);
        std::fs::write(root.join("ci.yml"), format!("ref: {pinned}\n"))?;
        let url = format!("file://{}", remote.display());
        let checker = checker(&root, &no_network);
        let same = checker.branch("craft-fonts", &url, &pinned, "main", "ci.yml");
        git(&remote, &["commit", "--quiet", "--allow-empty", "-m", "More fonts"]);
        let moved = checker.branch("craft-fonts", &url, &pinned, "main", "ci.yml");
        let head = git(&remote, &["rev-parse", "HEAD"]);
        std::fs::remove_dir_all(&root)?;
        assert_eq!(same?.1, format!("craft-fonts — {url} main is still at {}", &pinned[..7]));
        assert_eq!(moved?.1, format!("craft-fonts — {url} main moved from {} to {}; the pin is in ci.yml", &pinned[..7], &head[..7]));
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
        let report = check(&crate::root(), &cache, true, &no_network);
        std::fs::remove_dir_all(&cache)?;
        let report = report?;
        assert_eq!(report.changed, 0, "{:#?}", report.lines);
        assert!(report.checked > 0, "{:#?}", report.lines);
        Ok(())
    }
}
