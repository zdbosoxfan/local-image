//! The ledger of upstream commits the updater saw and did not port, and `cargo xtask
//! upstream-status [--json] [--upstream-dir DIR]`: each upstream's review cutoff, how many commits
//! its main branch has past it, and the ledger's open items.
//!
//! docs/PORTS.md stays the only record of cutoffs and ported commits. The ledger,
//! docs/upstream/ledger/<repo>.tsv, holds the rest; its README gives the format. A ledger only
//! grows, and a commit's newest row counts.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Serialize, Serializer};

use super::git::{git_out, has_path};
use super::{UPSTREAMS, Upstream, is_full_sha, review_markers};
use crate::attributions;

const HEADER: &str = "sha\tstate\treason-code\tdetail\tdate";

/// What became of an upstream commit that was not ported.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum State {
    Skipped,
    NeedsHelp,
    FailedTests,
    Blocked,
}

impl State {
    const ALL: [State; 4] = [State::Skipped, State::NeedsHelp, State::FailedTests, State::Blocked];

    fn as_str(self) -> &'static str {
        match self {
            State::Skipped => "skipped",
            State::NeedsHelp => "needs-help",
            State::FailedTests => "failed-tests",
            State::Blocked => "blocked",
        }
    }
}

impl Serialize for State {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

/// One ledger row; `reason` is the stable reason code.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub(super) struct Row {
    pub(super) sha: String,
    pub(super) state: State,
    pub(super) reason: String,
    pub(super) detail: String,
    pub(super) date: String,
}

/// An upstream's ledger as read from docs/upstream/ledger/<repo>.tsv; a missing file is empty.
pub(super) struct Ledger {
    path: PathBuf,
    rows: Vec<Row>,
}

impl Ledger {
    pub(super) fn load(root: &Path, upstream: &Upstream) -> Result<Ledger> {
        let path = root.join("docs/upstream/ledger").join(format!("{}.tsv", upstream.key));
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(e).with_context(|| path.display().to_string()),
        };
        let rows = parse(&text).with_context(|| path.display().to_string())?;
        Ok(Ledger { path, rows })
    }

    /// The ledger as committed in `at`.
    pub(super) fn load_at(root: &Path, upstream: &Upstream, at: &str) -> Result<Ledger> {
        let rel = format!("docs/upstream/ledger/{}.tsv", upstream.key);
        let text = if has_path(root, at, &rel)? { git_out(root, &["show", &format!("{at}:{rel}")])? } else { String::new() };
        let rows = parse(&text).with_context(|| format!("{at}:{rel}"))?;
        Ok(Ledger { path: root.join(rel), rows })
    }

    /// Commit → index of its newest row: the latest date, and on the same date the later line.
    fn newest(&self) -> BTreeMap<&str, usize> {
        let mut newest: BTreeMap<&str, usize> = BTreeMap::new();
        for (i, row) in self.rows.iter().enumerate() {
            if newest.get(row.sha.as_str()).is_none_or(|&j| self.rows[j].date <= row.date) {
                newest.insert(&row.sha, i);
            }
        }
        newest
    }

    /// Each commit's newest row, by commit.
    pub(super) fn latest(&self) -> impl Iterator<Item = &Row> {
        self.newest().into_values().map(|i| &self.rows[i])
    }

    /// The commits of `commits` a walk still has to classify: not ported, and with no row or a
    /// newest row that is not final. `skipped` is final, and so is `needs-help` unless
    /// `retry_needs_help`.
    pub(super) fn to_walk<'c>(&self, ported: &Ported, commits: &'c [String], retry_needs_help: bool) -> Vec<&'c str> {
        let newest = self.newest();
        let walk = |sha: &&str| {
            !ported.contains(sha)
                && match newest.get(sha).map(|&i| self.rows[i].state) {
                    Some(State::Skipped) => false,
                    Some(State::NeedsHelp) => retry_needs_help,
                    Some(State::FailedTests | State::Blocked) | None => true,
                }
        };
        commits.iter().map(String::as_str).filter(walk).collect()
    }

    /// Appends each row that changes what the ledger says of its commit (state, reason or detail)
    /// and returns how many it wrote; a rerun that finds the same writes nothing. Tabs and line
    /// breaks in a detail become spaces. Nothing is written if any row is invalid or dated before
    /// its commit's newest row.
    pub(super) fn record(&mut self, rows: impl IntoIterator<Item = Row>) -> Result<usize> {
        let mut newest: BTreeMap<String, Row> = self.newest().into_iter().map(|(sha, i)| (sha.to_string(), self.rows[i].clone())).collect();
        let mut added = Vec::new();
        for mut row in rows {
            row.detail = row.detail.replace(['\t', '\r', '\n'], " ");
            check(&row).with_context(|| format!("{}: cannot record {row:?}", self.path.display()))?;
            if let Some(now) = newest.get(&row.sha) {
                if (now.state, &now.reason, &now.detail) == (row.state, &row.reason, &row.detail) {
                    continue;
                }
                if row.date < now.date {
                    bail!("{}: a row for {} dated {} is older than its newest row ({})", self.path.display(), row.sha, row.date, now.date);
                }
            }
            newest.insert(row.sha.clone(), row.clone());
            added.push(row);
        }
        if !added.is_empty() {
            self.append(&added)?;
        }
        let written = added.len();
        self.rows.extend(added);
        Ok(written)
    }

    /// Adds `rows` to the end of the file as it is on disk, creating it with its header.
    fn append(&self, rows: &[Row]) -> Result<()> {
        let mut text = match std::fs::read_to_string(&self.path) {
            Ok(text) if !text.is_empty() => text,
            Ok(_) => format!("{HEADER}\n"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => format!("{HEADER}\n"),
            Err(e) => return Err(e).with_context(|| self.path.display().to_string()),
        };
        if !text.ends_with('\n') {
            text.push('\n');
        }
        for r in rows {
            writeln!(text, "{}\t{}\t{}\t{}\t{}", r.sha, r.state.as_str(), r.reason, r.detail, r.date)?;
        }
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&self.path, text).with_context(|| self.path.display().to_string())
    }
}

fn parse(text: &str) -> Result<Vec<Row>> {
    let mut lines = text.lines().enumerate();
    match lines.next() {
        None => return Ok(Vec::new()),
        Some((_, HEADER)) => {}
        Some((_, line)) => bail!("line 1: expected the header `{}`, found `{line}`", HEADER.replace('\t', "<TAB>")),
    }
    lines.filter(|(_, line)| !line.is_empty()).map(|(i, line)| parse_row(line).with_context(|| format!("line {}: {line}", i + 1))).collect()
}

fn parse_row(line: &str) -> Result<Row> {
    let [sha, state, reason, detail, date] = line.split('\t').collect::<Vec<_>>()[..] else { bail!("expected 5 tab-separated columns") };
    let state = State::ALL.into_iter().find(|s| s.as_str() == state).with_context(|| format!("unknown state `{state}`"))?;
    let row = Row { sha: sha.into(), state, reason: reason.into(), detail: detail.into(), date: date.into() };
    check(&row)?;
    Ok(row)
}

fn check(row: &Row) -> Result<()> {
    if !is_full_sha(&row.sha) {
        bail!("`{}` is not a full commit hash", row.sha);
    }
    let code = &row.reason;
    if !code.starts_with(|c: char| c.is_ascii_lowercase()) || !code.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') {
        bail!("reason code `{code}` is not lower-case words joined by hyphens");
    }
    let date = row.date.as_bytes();
    if date.len() != 10 || !date.iter().enumerate().all(|(i, b)| if i == 4 || i == 7 { *b == b'-' } else { b.is_ascii_digit() }) {
        bail!("date `{}` is not YYYY-MM-DD", row.date);
    }
    Ok(())
}

/// The commits of one upstream that docs/PORTS.md records as taken: its commit tables' commits and
/// its file tables' full-hash pins. An abbreviated pin is left out, so it never hides a commit.
pub(super) struct Ported(BTreeSet<String>);

impl Ported {
    pub(super) fn read(md: &str, upstream: &Upstream) -> Result<Ported> {
        let commits = attributions::parse_commit_ports(md)?.into_iter().filter(|c| c.upstream == upstream).map(|c| c.commit);
        let pins =
            attributions::parse_ports(md).into_iter().filter(|p| p.project_url.as_deref() == Some(upstream.url) && is_full_sha(&p.commit)).map(|p| p.commit);
        Ok(Ported(commits.chain(pins).collect()))
    }

    pub(super) fn contains(&self, sha: &str) -> bool {
        self.0.contains(sha)
    }
}

/// One upstream in `upstream-status`.
#[derive(Debug, Serialize)]
struct Status {
    repo: &'static str,
    name: &'static str,
    /// The review cutoff from docs/PORTS.md.
    cutoff: Option<String>,
    /// Commits of the clone's `origin/HEAD` past the cutoff.
    behind: Option<u64>,
    /// Why `behind` could not be counted, when there is a cutoff.
    #[serde(skip_serializing_if = "Option::is_none")]
    behind_error: Option<String>,
    /// Commits per state of their newest row, ported ones left out.
    ledger: BTreeMap<&'static str, usize>,
    /// The newest rows that are not `skipped` and not ported since, oldest first.
    open: Vec<Row>,
}

fn status(root: &Path, upstream_dir: &Path) -> Result<Vec<Status>> {
    let md = std::fs::read_to_string(root.join("docs/PORTS.md")).context("docs/PORTS.md")?;
    let cutoffs = review_markers(&md)?;
    UPSTREAMS
        .iter()
        .map(|upstream| {
            let ported = Ported::read(&md, upstream)?;
            let ledger = Ledger::load(root, upstream)?;
            let latest: Vec<&Row> = ledger.latest().filter(|r| !ported.contains(&r.sha)).collect();
            let cutoff = cutoffs.get(upstream.key).cloned();
            let (behind, behind_error) = match &cutoff {
                None => (None, None),
                Some(sha) => match git_out(&upstream_dir.join(upstream.key), &["rev-list", "--count", &format!("{sha}..origin/HEAD")]) {
                    Ok(n) => (Some(n.parse().with_context(|| format!("git rev-list --count printed `{n}`"))?), None),
                    Err(e) => (None, Some(format!("{e:#}"))),
                },
            };
            let mut open: Vec<Row> = latest.iter().filter(|r| r.state != State::Skipped).map(|r| (*r).clone()).collect();
            open.sort_by(|a, b| (&a.date, &a.sha).cmp(&(&b.date, &b.sha)));
            Ok(Status {
                repo: upstream.key,
                name: upstream.name,
                cutoff,
                behind,
                behind_error,
                ledger: State::ALL.into_iter().map(|s| (s.as_str(), latest.iter().filter(|r| r.state == s).count())).collect(),
                open,
            })
        })
        .collect()
}

fn report(statuses: &[Status]) -> Result<String> {
    let mut out = String::new();
    for s in statuses {
        let head = match (&s.cutoff, s.behind) {
            (None, _) => "no review cutoff in docs/PORTS.md".to_string(),
            (Some(cutoff), Some(n)) => format!("reviewed up to {}, {n} commit(s) behind", &cutoff[..12]),
            (Some(cutoff), None) => format!("reviewed up to {}, commits behind unknown: {}", &cutoff[..12], s.behind_error.as_deref().unwrap_or_default()),
        };
        let counts: Vec<String> = State::ALL.iter().map(|st| format!("{} {}", s.ledger[st.as_str()], st.as_str())).collect();
        writeln!(out, "{}: {head}; ledger: {}", s.name, counts.join(", "))?;
        for r in &s.open {
            writeln!(out, "  {} {} {}: {} ({})", r.state.as_str(), &r.sha[..12], r.reason, r.detail, r.date)?;
        }
    }
    Ok(out)
}

pub fn run(root: &Path, args: &[String]) -> Result<()> {
    const USAGE: &str = "usage: cargo xtask upstream-status [--json] [--upstream-dir DIR]";
    let mut json = false;
    let mut upstream_dir = root.join("target").join("upstream");
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--json" => json = true,
            "--upstream-dir" => upstream_dir = args.next().context(USAGE)?.into(),
            other => bail!("unknown argument `{other}`\n{USAGE}"),
        }
    }
    let statuses = status(root, &upstream_dir)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&statuses)?);
    } else {
        print!("{}", report(&statuses)?);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::by_key;
    use super::super::test_support::{git, temp_dir};
    use super::*;

    const GITATTRIBUTES: &str = include_str!("../../../.gitattributes");

    fn sha(n: u32) -> String {
        format!("{n:040x}")
    }

    fn row(sha: &str, state: State, reason: &str, detail: &str, date: &str) -> Row {
        Row { sha: sha.into(), state, reason: reason.into(), detail: detail.into(), date: date.into() }
    }

    fn photocraft() -> &'static Upstream {
        by_key("photocraft").unwrap()
    }

    /// PORTS.md with PhotoCraft's cutoff, a commit-table row and a file-table pin.
    fn ports_md(cutoff: &str, commit_row: &str, pin: &str) -> String {
        format!(
            "| Upstream | Reviewed up to |\n|---|---|\n| PhotoCraft | `{cutoff}` |\n| LightCraft | `{lc}` |\n\n\
             | Our file | Upstream project | Upstream path | Upstream commit | Licence | Date |\n|---|---|---|---|---|---|\n\
             | `crates/pc-engine/src/a.rs` | [PhotoCraft](https://github.com/storytold/photocraft) | `crates/engine/src/a.rs` | `{pin}` | MIT OR Apache-2.0 | 2026-11-01 |\n\n\
             ## Upstream commit ports\n\n| Upstream commit | Subject | Our files | Licence |\n|---|---|---|---|\n\
             | [`{short}`](https://github.com/storytold/photocraft/commit/{commit_row}) | Fix | `crates/pc-engine/src/b.rs` | MIT OR Apache-2.0 |\n",
            lc = sha(0xabc),
            short = &commit_row[..12],
        )
    }

    #[test]
    fn a_rerun_over_the_same_range_writes_nothing() -> Result<()> {
        let root = temp_dir("ledger-rerun");
        let range: Vec<String> = (1..=6).map(sha).collect();
        let md = ports_md(&sha(0xc0), &range[0], &range[1]);
        let ported = Ported::read(&md, photocraft())?;
        let classify = |sha: &str| match &sha[39..] {
            "3" => row(sha, State::Skipped, "feature-not-taken", "crates/vector/src/feather.rs", "2026-11-30"),
            "4" => row(sha, State::NeedsHelp, "conflict", "crates/pc-engine/src/c.rs", "2026-11-30"),
            "5" => row(sha, State::Blocked, "blocked-by", &sha[..12], "2026-11-30"),
            _ => row(sha, State::FailedTests, "failed-tests", "photocraft-engine::c_rounds\tdown", "2026-11-30"),
        };
        let run = |retry: bool| -> Result<(Vec<String>, usize)> {
            let mut ledger = Ledger::load(&root, photocraft())?;
            let walked: Vec<String> = ledger.to_walk(&ported, &range, retry).into_iter().map(str::to_string).collect();
            let written = ledger.record(walked.iter().map(|s| classify(s)))?;
            Ok((walked, written))
        };
        let first = run(false)?;
        let file = root.join("docs/upstream/ledger/photocraft.tsv");
        let after_first = std::fs::read_to_string(&file)?;
        let second = run(false)?;
        let retried = run(true)?;
        let after_reruns = std::fs::read_to_string(&file)?;
        let mut ledger = Ledger::load(&root, photocraft())?;
        let changed = ledger.record([row(&range[3], State::Skipped, "only-skipped-paths", "", "2026-12-01")])?;
        let stale = ledger.record([row(&range[4], State::NeedsHelp, "conflict", "", "2026-11-29")]);
        let walked_after_change = ledger.to_walk(&ported, &range, true);
        std::fs::remove_dir_all(&root)?;

        assert_eq!(first, (range[2..].to_vec(), 4), "the commit table's commit and the pinned commit are ported");
        assert_eq!(second, (vec![range[4].clone(), range[5].clone()], 0), "blocked and failed-tests are retried; nothing changed, nothing written");
        assert_eq!(retried, (range[3..].to_vec(), 0));
        assert_eq!(after_reruns, after_first);
        assert!(after_first.starts_with(&format!("{HEADER}\n")));
        assert!(after_first.contains("photocraft-engine::c_rounds down\t2026-11-30\n"), "a tab in a detail becomes a space:\n{after_first}");
        assert_eq!(changed, 1);
        assert!(format!("{:#}", stale.expect_err("a row older than the newest")).contains("older than its newest row"));
        assert_eq!(walked_after_change, [range[4].as_str(), range[5].as_str()], "the newest row counts: commit 4 is now skipped");
        Ok(())
    }

    #[test]
    fn status_lists_open_rows_and_counts_behind() -> Result<()> {
        let dir = temp_dir("ledger-status");
        let clone = dir.join("upstream/photocraft");
        std::fs::create_dir_all(&clone)?;
        git(&clone, &["init", "--quiet"]);
        let commit = |message: &str| {
            std::fs::write(clone.join("a.rs"), message).unwrap();
            git(&clone, &["add", "."]);
            git(&clone, &["commit", "--quiet", "-m", message]);
            git(&clone, &["rev-parse", "HEAD"])
        };
        let cutoff = commit("cutoff");
        let conflicted = commit("conflicted");
        let skipped = commit("skipped");
        let ported_later = commit("ported later");
        git(&clone, &["symbolic-ref", "refs/remotes/origin/HEAD", "refs/heads/main"]);
        let root = dir.join("ours");
        std::fs::create_dir_all(root.join("docs"))?;
        std::fs::write(root.join("docs/PORTS.md"), ports_md(&cutoff, &ported_later, &sha(0xdead)))?;
        // The first run's rows.
        Ledger::load(&root, photocraft())?.record([
            row(&conflicted, State::NeedsHelp, "conflict", "crates/pc-engine/src/a.rs", "2026-11-30"),
            row(&skipped, State::Skipped, "only-skipped-paths", "", "2026-11-30"),
            row(&ported_later, State::NeedsHelp, "split", "crates/engine/src/a/x.rs", "2026-11-30"),
        ])?;
        let statuses = status(&root, &dir.join("upstream"))?;
        let json = serde_json::to_value(&statuses)?;
        let text = report(&statuses)?;
        std::fs::remove_dir_all(&dir)?;

        let pc = &json[0];
        assert_eq!(pc["repo"], "photocraft");
        assert_eq!(pc["cutoff"], cutoff);
        assert_eq!(pc["behind"], 3);
        assert_eq!(pc["ledger"], serde_json::json!({"skipped": 1, "needs-help": 1, "failed-tests": 0, "blocked": 0}));
        assert_eq!(
            pc["open"],
            serde_json::json!([{"sha": conflicted, "state": "needs-help", "reason": "conflict", "detail": "crates/pc-engine/src/a.rs", "date": "2026-11-30"}]),
            "a commit ported since its needs-help row is no longer open"
        );
        let lc = &json[1];
        assert!(lc["behind"].is_null() && lc["behind_error"].as_str().is_some_and(|e| e.contains("lightcraft")), "{lc}");
        assert_eq!(json[3]["repo"], "craft-libs");
        assert!(json[3]["cutoff"].is_null() && json[3].get("behind_error").is_none(), "{}", json[3]);
        assert!(text.starts_with(&format!("PhotoCraft: reviewed up to {}, 3 commit(s) behind; ledger: 1 skipped, 1 needs-help, 0 failed-tests, 0 blocked\n  needs-help {} conflict: crates/pc-engine/src/a.rs (2026-11-30)\n", &cutoff[..12], &conflicted[..12])), "{text}");
        assert!(text.contains("craft-libs: no review cutoff in docs/PORTS.md; ledger: 0 skipped"), "{text}");
        Ok(())
    }

    #[test]
    fn branches_appending_different_rows_merge_without_conflict() -> Result<()> {
        let root = temp_dir("ledger-union");
        git(&root, &["init", "--quiet"]);
        std::fs::write(root.join(".gitattributes"), GITATTRIBUTES)?;
        let append = |r: Row| -> Result<()> {
            Ledger::load(&root, photocraft())?.record([r])?;
            git(&root, &["add", "."]);
            git(&root, &["commit", "--quiet", "-m", "ledger"]);
            Ok(())
        };
        append(row(&sha(1), State::Skipped, "only-skipped-paths", "", "2026-11-29"))?;
        git(&root, &["checkout", "--quiet", "-b", "one"]);
        append(row(&sha(2), State::NeedsHelp, "conflict", "crates/a.rs", "2026-11-30"))?;
        git(&root, &["checkout", "--quiet", "main"]);
        append(row(&sha(3), State::Blocked, "blocked-by", "000000000002", "2026-11-30"))?;
        // `git` fails the test if the merge stops with a conflict.
        git(&root, &["merge", "--quiet", "--no-edit", "one"]);
        let merged = Ledger::load(&root, photocraft())?;
        let status = git(&root, &["status", "--porcelain"]);
        std::fs::remove_dir_all(&root)?;

        assert_eq!(merged.latest().map(|r| r.sha.clone()).collect::<Vec<_>>(), [sha(1), sha(2), sha(3)]);
        assert_eq!(status, "");
        Ok(())
    }

    #[test]
    fn rows_are_checked_on_read_and_write() -> Result<()> {
        let at = |text: &str| format!("{:#}", parse(&format!("{HEADER}\n{text}\n")).expect_err(text));
        assert!(at(&format!("{}\tneeds-help\tconflict\t\t2026-11-30", &sha(1)[..12])).contains("not a full commit hash"));
        assert!(at(&format!("{}\tparked\tconflict\t\t2026-11-30", sha(1))).contains("unknown state `parked`"));
        assert!(at(&format!("{}\tskipped\tNot Taken\t\t2026-11-30", sha(1))).contains("reason code"));
        assert!(at(&format!("{}\tskipped\tnot-taken\t\t30/11/2026", sha(1))).contains("YYYY-MM-DD"));
        assert!(at(&format!("{}\tskipped\tnot-taken\t2026-11-30", sha(1))).contains("line 2"));
        assert!(format!("{:#}", parse("sha,state\n").expect_err("a header")).contains("expected the header"));
        assert_eq!(parse("")?, []);

        let root = temp_dir("ledger-check");
        let invalid = Ledger::load(&root, photocraft())?
            .record([row(&sha(1), State::Skipped, "ok", "", "2026-11-30"), row("abc", State::Skipped, "ok", "", "2026-11-30")]);
        let written = root.join("docs/upstream/ledger/photocraft.tsv").exists();
        std::fs::remove_dir_all(&root)?;
        assert!(format!("{:#}", invalid.expect_err("a short hash")).contains("not a full commit hash"));
        assert!(!written, "an invalid row writes nothing, not even the valid rows before it");
        Ok(())
    }

    #[test]
    fn the_committed_ledgers_parse() -> Result<()> {
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).parent().context("xtask has a parent")?;
        for upstream in &UPSTREAMS {
            Ledger::load(repo, upstream)?;
            assert!(repo.join(format!("docs/upstream/ledger/{}.tsv", upstream.key)).exists(), "{}", upstream.key);
        }
        Ok(())
    }
}
