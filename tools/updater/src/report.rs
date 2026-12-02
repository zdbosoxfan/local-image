//! The JSON that `cargo xtask auto-port --preview --json` prints and the `<repo>.json` run reports
//! it writes (contract: one shape shared with xtask), and the grouping the window shows.
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::Path;

/// Where every storytold upstream lives on GitHub (`UPSTREAMS` in xtask/src/upstream/mod.rs).
pub const UPSTREAM_GITHUB: &str = "https://github.com/storytold";

pub fn commit_url(repo: &str, sha: &str) -> String {
    format!("{UPSTREAM_GITHUB}/{repo}/commit/{sha}")
}

/// What a change does to our tree, in the order the window lists them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Category {
    Update,
    Patch,
    Review,
    Skip,
    Blocked,
}

impl Category {
    pub const ALL: [Category; 5] = [Category::Update, Category::Patch, Category::Review, Category::Skip, Category::Blocked];

    /// The label the window shows, worded as in contract.md; previews and runs share it.
    pub fn label(self) -> &'static str {
        match self {
            Category::Update => "Updates cleanly",
            Category::Patch => "Patched with our add-ons",
            Category::Review => "Needs manual review",
            Category::Skip => "Not relevant",
            Category::Blocked => "Waiting on another change",
        }
    }
}

/// One count per [`Category`], indexed by `category as usize`.
pub type Counts = [usize; 5];

#[derive(Clone, Debug, Deserialize)]
pub struct Preview {
    pub generated: String,
    pub upstreams: Vec<Upstream>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Upstream {
    pub repo: String,
    pub name: String,
    pub auto: bool,
    pub cutoff_date: Option<String>,
    /// None when the upstream could not be walked (see `error`) or has no cutoff.
    pub behind: Option<usize>,
    pub walked: usize,
    pub error: Option<String>,
    pub counts: PreviewCounts,
    pub commits: Vec<PreviewCommit>,
}

#[derive(Clone, Copy, Debug, Deserialize)]
pub struct PreviewCounts {
    pub update: usize,
    pub patch: usize,
    pub review: usize,
    pub skip: usize,
    pub blocked: usize,
}

/// What a preview and a run both say about an upstream commit.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Commit {
    pub sha: String,
    pub subject: String,
    pub date: String,
    /// A stable reason code, as in the ledger (empty for update and patch).
    pub reason: String,
    pub detail: String,
    /// Our files it lands on, and their packages.
    pub ours: Vec<String>,
    pub packages: Vec<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct PreviewCommit {
    #[serde(flatten)]
    pub commit: Commit,
    pub expect: Category,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Run {
    pub repo: String,
    pub name: String,
    pub branch: String,
    pub counts: RunCounts,
    pub commits: Vec<RunCommit>,
    /// The draft pull request, from `<repo>.pr` beside the report.
    #[serde(skip)]
    pub pr: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize)]
pub struct RunCounts {
    pub updated: usize,
    pub patched: usize,
    pub review: usize,
    #[serde(rename = "failed-tests")]
    pub failed_tests: usize,
    pub skipped: usize,
    pub blocked: usize,
}

impl RunCounts {
    pub fn by_category(&self) -> Counts {
        [self.updated, self.patched, self.review + self.failed_tests, self.skipped, self.blocked]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Outcome {
    Updated,
    Patched,
    Review,
    FailedTests,
    Skipped,
    Blocked,
}

impl Outcome {
    fn category(self) -> Category {
        match self {
            Outcome::Updated => Category::Update,
            Outcome::Patched => Category::Patch,
            Outcome::Review | Outcome::FailedTests => Category::Review,
            Outcome::Skipped => Category::Skip,
            Outcome::Blocked => Category::Blocked,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct RunCommit {
    #[serde(flatten)]
    pub commit: Commit,
    pub result: Outcome,
}

/// One upstream commit as the table shows it, from a preview or a run.
#[derive(Clone, Debug, PartialEq)]
pub struct Change {
    pub repo: String,
    pub commit: Commit,
    pub category: Category,
    /// Where it lands: its packages, or the first two parts of each of our paths.
    pub parts: Vec<String>,
}

impl Change {
    fn new(repo: &str, commit: &Commit, category: Category) -> Self {
        let mut parts: Vec<String> = if commit.packages.is_empty() {
            commit.ours.iter().map(|path| path.split('/').take(2).collect::<Vec<_>>().join("/")).collect()
        } else {
            commit.packages.clone()
        };
        parts.sort();
        parts.dedup();
        Self { repo: repo.to_owned(), commit: commit.clone(), category, parts }
    }
}

/// A part of our code and how many changes of each category land on it.
#[derive(Clone, Debug, PartialEq)]
pub struct Part {
    pub name: String,
    pub counts: Counts,
}

/// Everything one view lists: its changes, the totals per category and the parts they touch.
#[derive(Clone, Debug, Default)]
pub struct Listing {
    pub changes: Vec<Change>,
    pub counts: Counts,
    pub parts: Vec<Part>,
}

impl Listing {
    pub fn from_preview(preview: &Preview) -> Self {
        let mut counts = Counts::default();
        let mut changes = Vec::new();
        for upstream in &preview.upstreams {
            let c = upstream.counts;
            for (total, n) in counts.iter_mut().zip([c.update, c.patch, c.review, c.skip, c.blocked]) {
                *total += n;
            }
            changes.extend(upstream.commits.iter().map(|c| Change::new(&upstream.repo, &c.commit, c.expect)));
        }
        Self::new(changes, counts)
    }

    pub fn from_runs(runs: &[Run]) -> Self {
        let mut counts = Counts::default();
        let mut changes = Vec::new();
        for run in runs {
            for (total, n) in counts.iter_mut().zip(run.counts.by_category()) {
                *total += n;
            }
            changes.extend(run.commits.iter().map(|c| Change::new(&run.repo, &c.commit, c.result.category())));
        }
        Self::new(changes, counts)
    }

    fn new(changes: Vec<Change>, counts: Counts) -> Self {
        let parts = parts(&changes);
        Self { changes, counts, parts }
    }
}

/// Parts with per-category counts, the most-changed first.
fn parts(changes: &[Change]) -> Vec<Part> {
    let mut by_name: BTreeMap<&str, Counts> = BTreeMap::new();
    for change in changes {
        for part in &change.parts {
            by_name.entry(part).or_default()[change.category as usize] += 1;
        }
    }
    let mut parts: Vec<Part> = by_name.into_iter().map(|(name, counts)| Part { name: name.to_owned(), counts }).collect();
    parts.sort_by_key(|part| std::cmp::Reverse(part.counts.iter().sum::<usize>()));
    parts
}

/// What the commit table shows: everything, one part, one category, or both.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Filter {
    pub part: Option<String>,
    pub category: Option<Category>,
}

impl Filter {
    pub fn matches(&self, change: &Change) -> bool {
        self.part.as_ref().is_none_or(|part| change.parts.contains(part)) && self.category.is_none_or(|category| change.category == category)
    }
}

pub fn parse_preview(json: &str) -> Result<Preview, String> {
    serde_json::from_str(json).map_err(|e| format!("the preview JSON does not parse: {e}"))
}

/// The run reports in `dir` (`<repo>.json` plus the `<repo>.pr` link), by repository name. A
/// missing directory is no run yet.
pub fn load_runs(dir: &Path) -> Result<Vec<Run>, String> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("{}: {e}", dir.display())),
    };
    let mut runs = Vec::new();
    for entry in entries {
        let path = entry.map_err(|e| format!("{}: {e}", dir.display()))?.path();
        if path.extension().is_none_or(|ext| ext != "json") {
            continue;
        }
        let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let mut run: Run = serde_json::from_str(&text).map_err(|e| format!("{} does not parse: {e}", path.display()))?;
        run.pr = std::fs::read_to_string(path.with_extension("pr")).ok().map(|url| url.trim().to_owned()).filter(|url| !url.is_empty());
        runs.push(run);
    }
    runs.sort_by(|a, b| a.repo.cmp(&b.repo));
    Ok(runs)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn preview() -> Preview {
        parse_preview(include_str!("../tests/fixtures/preview.json")).unwrap()
    }

    fn reports() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/reports")
    }

    #[test]
    fn preview_fixture_parses_with_categories_and_manual_upstreams() {
        let preview = preview();
        assert_eq!(preview.generated, "2026-12-02T07:00:00Z");
        let [first, manual] = preview.upstreams.as_slice() else { panic!("two upstreams") };
        assert_eq!((first.repo.as_str(), first.behind, first.walked), ("photocraft", Some(12), 6));
        assert_eq!(
            first.commits.iter().map(|c| c.expect).collect::<Vec<_>>(),
            [Category::Update, Category::Patch, Category::Review, Category::Skip, Category::Blocked, Category::Patch]
        );
        assert!(!manual.auto && manual.commits.is_empty() && manual.cutoff_date.is_none());
    }

    #[test]
    fn an_upstream_that_could_not_be_walked_leaves_the_others_listed() {
        let json = r#"{"kind": "preview", "generated": "2026-12-02T07:00:00Z", "upstreams": [
            {"repo": "photocraft", "name": "PhotoCraft", "auto": true, "cutoff_date": "2026-11-20", "behind": 1, "walked": 1, "error": null,
             "counts": {"update": 1, "patch": 0, "review": 0, "skip": 0, "blocked": 0},
             "commits": [{"sha": "a1", "subject": "Fix", "date": "2026-11-21", "expect": "update", "reason": "", "detail": "", "ours": [], "packages": ["photocraft-engine"]}]},
            {"repo": "lightcraft", "name": "LightCraft", "auto": true, "cutoff_date": null, "behind": null, "walked": 0, "error": "bad object 0000",
             "counts": {"update": 0, "patch": 0, "review": 0, "skip": 0, "blocked": 0}, "commits": []}]}"#;
        let preview = parse_preview(json).unwrap();
        assert_eq!((preview.upstreams[1].behind, preview.upstreams[1].error.as_deref()), (None, Some("bad object 0000")));
        assert_eq!(Listing::from_preview(&preview).counts, [1, 0, 0, 0, 0]);
    }

    /// A trimmed copy of a real `auto-port --preview --json --limit 40` run (subjects and shas
    /// replaced), so the window and xtask cannot drift apart on field names.
    #[test]
    fn xtask_preview_output_parses() {
        let preview = parse_preview(include_str!("../tests/fixtures/preview-xtask.json")).unwrap();
        let repos: Vec<(&str, bool, usize)> = preview.upstreams.iter().map(|u| (u.repo.as_str(), u.auto, u.commits.len())).collect();
        assert_eq!(repos, [("photocraft", true, 6), ("lightcraft", true, 4), ("vectorcraft", false, 0), ("craft-libs", true, 5)]);
        let listing = Listing::from_preview(&preview);
        assert_eq!(listing.counts, [0, 0, 10, 4, 1]);
        assert!(listing.changes.iter().filter(|c| c.category == Category::Skip).all(|c| c.parts.is_empty()));
        assert_eq!(listing.parts.first().map(|p| p.name.as_str()), Some("photocraft-ui-egui"));
    }

    #[test]
    fn listing_totals_and_groups_by_package_then_path() {
        let listing = Listing::from_preview(&preview());
        assert_eq!(listing.counts, [1, 2, 1, 1, 1]);
        let parts: Vec<(&str, Counts)> = listing.parts.iter().map(|p| (p.name.as_str(), p.counts)).collect();
        // The patch with no packages falls back to the first two parts of its path.
        assert_eq!(parts, [("photocraft-engine", [1, 1, 0, 0, 1]), ("crates/pc-ui-egui", [0, 1, 0, 0, 0]), ("photocraft-compose", [0, 0, 1, 0, 0])]);
    }

    #[test]
    fn filter_by_part_and_category() {
        let listing = Listing::from_preview(&preview());
        let shown = |filter: &Filter| listing.changes.iter().filter(|c| filter.matches(c)).map(|c| c.commit.sha.as_str()).collect::<Vec<_>>();
        assert_eq!(shown(&Filter::default()).len(), 6);
        let engine = Filter { part: Some("photocraft-engine".into()), category: None };
        assert_eq!(
            shown(&engine),
            ["a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1", "b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2", "e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5"]
        );
        let blocked = Filter { part: Some("photocraft-engine".into()), category: Some(Category::Blocked) };
        assert_eq!(shown(&blocked), ["e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5"]);
    }

    #[test]
    fn run_reports_load_with_their_pull_request_and_failed_tests_under_review() {
        let runs = load_runs(&reports()).unwrap();
        let [run] = runs.as_slice() else { panic!("one report") };
        assert_eq!((run.branch.as_str(), run.pr.as_deref()), ("auto-port/photocraft", Some("https://github.com/example/local-image/pull/1")));
        let listing = Listing::from_runs(&runs);
        assert_eq!(listing.counts, [1, 1, 2, 1, 1]);
        let failed = listing.changes.iter().find(|c| c.commit.sha.starts_with("c3")).unwrap();
        assert_eq!((failed.category, failed.commit.reason.as_str()), (Category::Review, "failed-tests"));
        assert!(load_runs(&reports().join("missing")).unwrap().is_empty());
    }

    #[test]
    fn commit_links_use_the_upstream_urls_xtask_clones() {
        let xtask = include_str!("../../../xtask/src/upstream/mod.rs");
        let mut seen = 0;
        for line in xtask.lines().filter(|l| l.trim_start().starts_with("Upstream { key: ")) {
            let field = |name: &str| line.split(&format!("{name}: \"")).nth(1).and_then(|rest| rest.split('"').next()).unwrap();
            assert_eq!(field("url"), format!("{UPSTREAM_GITHUB}/{}", field("key")));
            seen += 1;
        }
        assert!(seen >= 3, "found {seen} upstreams in xtask");
        assert_eq!(commit_url("photocraft", "abc"), "https://github.com/storytold/photocraft/commit/abc");
    }
}
