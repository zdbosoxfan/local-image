//! `cargo xtask slop-check <base> [head]`: the de-slop ratchet over what a branch adds between the
//! merge base of `base` and `head`, and `head`. It reads git objects only: no build, no network,
//! no writes, so a reviewer may run it too. Blocking hits fail it (exit 1); report-only hits are
//! leads for the de-slop review, which this check does not replace.
//!
//! Each rule names the policy it enforces: a No-Slop policy note (title and line as of 2026-11-30),
//! this repository's AGENTS.md, or `li-slop-ratchet`, the development queue's shell ratchet these
//! rules were ported from. Line rules read Rust only, and only lines the branch adds: a line
//! identical to one the branch deletes elsewhere counts as moved, not new.

mod rust;
#[cfg(test)]
mod tests;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt;
use std::path::Path;

use anyhow::{Result, bail};

use crate::upstream_report::git_text;
use rust::{Line, is_ident, top_level};

struct Rule {
    id: &'static str,
    blocking: bool,
    what: &'static str,
    source: &'static str,
}

const fn rule(id: &'static str, blocking: bool, what: &'static str, source: &'static str) -> Rule {
    Rule { id, blocking, what, source }
}

static LITTER: Rule =
    rule("agent-litter", true, "agent plans, reports, logs or scratch committed", "No-Slop - Writing Rules:121; AGENTS.md:21; li-slop-ratchet:45");
static TEST_BINARY: Rule =
    rule("new-test-binary", true, "new top-level test binary; add a module to an existing one", "No-Slop for Rust:155; li-slop-ratchet:38");
static BIG_FILE: Rule =
    rule("big-file-grew", true, "a Rust file over 1,500 lines grew by more than 20", "No-Slop - Writing Rules:47; AGENTS.md:168; li-slop-ratchet:40");
static NO_REASON: Rule = rule(
    "lint-escape-without-reason",
    true,
    "#[allow]/#[expect] without `reason = \"...\"`",
    "No-Slop - Writing Rules:77; No-Slop for Rust:61; li-slop-ratchet:34",
);
static DEBUG_MACRO: Rule = rule("dbg-macro", true, "dbg! outside test code", "No-Slop for Rust:61; li-slop-ratchet:34");
static PLACEHOLDER_MACRO: Rule = rule("placeholder-macro", true, "todo! or unimplemented!", "No-Slop for Rust:59; li-slop-ratchet:34");
static TEST_BRANCH: Rule = rule("test-mode-branch", true, "cfg!(test) in production code", "No-Slop - Testing and Verification:54; li-slop-ratchet:34");
static IGNORE: Rule = rule(
    "new-ignore",
    true,
    "#[ignore] not listed in docs/GPU-VALIDATION.md",
    "No-Slop for Rust:191; No-Slop - Testing and Verification:53; li-slop-ratchet:36",
);
static UNWRAP: Rule = rule("unwrap", true, ".unwrap() in production code", "No-Slop for Rust:59");
static LIBRARY_PRINT: Rule = rule("print-in-library", true, "print!/println!/eprintln! in library code; use log", "AGENTS.md:134; No-Slop for Rust:61");
static DEFERRED: Rule =
    rule("todo-comment", true, "TODO/FIXME/XXX without an issue number", "No-Slop - Writing Rules:64; No-Slop - Job Card:32; li-slop-ratchet:50");
static NARRATION: Rule =
    rule("process-narration", true, "comment narrates the work instead of the code", "AGENTS.md:153; No-Slop - Writing Rules:85; li-slop-ratchet:60");
static COMMENTED_CODE: Rule = rule("commented-out-code", true, "commented-out code; delete it, git keeps it", "No-Slop - Writing Rules:63; AGENTS.md:160");
static DIVIDER: Rule = rule("divider-comment", true, "decorative divider comment", "AGENTS.md:156; No-Slop - Writing Rules:84");
static EMPTY_TEST: Rule = rule(
    "empty-test",
    true,
    "test with an empty body or a tautological assertion",
    "AGENTS.md:173; No-Slop - Testing and Verification:57; De-Slop - Smell Catalog:84",
);
static EXPECT: Rule = rule("expect", false, ".expect() in production code: must name an invariant", "No-Slop for Rust:59; li-slop-ratchet:48");
static SWALLOW: Rule = rule(
    "swallowed-error",
    false,
    "let _ =, .ok();, map_err(|_|, unwrap_or_default() or sleep in production code",
    "No-Slop - Writing Rules:73; li-slop-ratchet:48",
);
static WORDING: Rule = rule("placeholder-wording", false, "placeholder, deferral or narration wording", "De-Slop - Smell Catalog:56,58; li-slop-ratchet:50,60");
static RESTATING: Rule = rule("restating-comment", false, "comment that may restate the code (Note:, This function, Step N)", "No-Slop - Writing Rules:84");
static CHECK_EDIT: Rule =
    rule("check-edit", false, "tolerance, equality or exit-path edit: is a check being weakened?", "No-Slop - Testing and Verification:53; li-slop-ratchet:55");
static TESTS_REMOVED: Rule =
    rule("tests-removed", false, "more #[test] functions removed than added", "No-Slop - Testing and Verification:57; li-slop-ratchet:52");
static BINARY: Rule = rule("binary-added", false, "image or PDF added outside assets and fixtures", "No-Slop - Writing Rules:121; li-slop-ratchet:58");

static RULES: [&Rule; 22] = [
    &LITTER,
    &TEST_BINARY,
    &BIG_FILE,
    &NO_REASON,
    &DEBUG_MACRO,
    &PLACEHOLDER_MACRO,
    &TEST_BRANCH,
    &IGNORE,
    &UNWRAP,
    &LIBRARY_PRINT,
    &DEFERRED,
    &NARRATION,
    &COMMENTED_CODE,
    &DIVIDER,
    &EMPTY_TEST,
    &EXPECT,
    &SWALLOW,
    &WORDING,
    &RESTATING,
    &CHECK_EDIT,
    &TESTS_REMOVED,
    &BINARY,
];

struct Hit {
    rule: &'static Rule,
    path: String,
    /// Line in `head`; 0 for a hit on the whole file.
    line: usize,
    text: String,
}

struct Report {
    range: String,
    hits: Vec<Hit>,
}

pub fn run(root: &Path, args: &[String]) -> Result<()> {
    let (base, head) = match args {
        [base] => (base.as_str(), "HEAD"),
        [base, head] => (base.as_str(), head.as_str()),
        _ => bail!("usage: cargo xtask slop-check <base> [head]"),
    };
    let report = check(root, base, head)?;
    print!("{report}");
    if report.hits.iter().any(|h| h.rule.blocking) {
        std::process::exit(1);
    }
    Ok(())
}

/// One changed path between the merge base and head.
struct Change {
    old: Option<String>,
    new: Option<String>,
    /// Git's status letter: A, C, D, M, R or T.
    status: char,
}

fn check(repo: &Path, base: &str, head: &str) -> Result<Report> {
    let head = git_text(repo, &["rev-parse", "--verify", &format!("{head}^{{commit}}")])?;
    let base = git_text(repo, &["rev-parse", "--verify", &format!("{base}^{{commit}}")])?;
    let merge_base = git_text(repo, &["merge-base", &base, &head])?;
    let changes = changes(repo, &merge_base, &head)?;
    let mut tree = Tree::new(repo, &head)?;
    let gpu_doc = if tree.paths.contains("docs/GPU-VALIDATION.md") { git_text_raw(repo, &format!("{head}:docs/GPU-VALIDATION.md"))? } else { String::new() };
    let mut hits = Vec::new();
    let mut diffs = Vec::new();
    let mut moved: HashMap<String, usize> = HashMap::new();
    for c in &changes {
        if let Some(new) = &c.new
            && matches!(c.status, 'A' | 'C' | 'R')
        {
            path_rules(new, &mut hits);
        }
        let is_rust = |p: &Option<String>| p.as_deref().is_some_and(|p| p.ends_with(".rs") && !excluded(p));
        if is_rust(&c.old) || is_rust(&c.new) {
            let diff = file_diff(repo, &merge_base, &head, c)?;
            for removed in &diff.removed {
                *moved.entry(removed.trim().to_string()).or_default() += 1;
            }
            diffs.push((c, diff));
        }
    }
    let (mut tests_added, mut tests_removed) = (0, 0);
    for (c, diff) in &diffs {
        tests_removed += diff.removed.iter().filter(|l| is_test_attr_line(l)).count();
        let Some(path) = c.new.as_deref().filter(|p| p.ends_with(".rs") && !excluded(p)) else { continue };
        let src = git_text_raw(repo, &format!("{head}:{path}"))?;
        let raw: Vec<&str> = src.split('\n').collect();
        tests_added += diff.added.iter().filter(|&&n| raw.get(n - 1).is_some_and(|l| is_test_attr_line(l))).count();
        let new_len = src.lines().count();
        let old_len = match &c.old {
            Some(old) if new_len > 1500 => git_text_raw(repo, &format!("{merge_base}:{old}"))?.lines().count(),
            _ => 0,
        };
        if new_len > 1500 && new_len > old_len + 20 {
            hits.push(Hit { rule: &BIG_FILE, path: path.to_string(), line: 0, text: format!("{old_len} -> {new_len} lines") });
        }
        let fresh: BTreeSet<usize> = diff
            .added
            .iter()
            .copied()
            .filter(|&n| {
                let Some(count) = raw.get(n - 1).and_then(|l| moved.get_mut(l.trim())).filter(|c| **c > 0) else { return true };
                *count -= 1;
                false
            })
            .collect();
        let test_file = tree.is_test_file(path, 0)?;
        line_rules(path, &src, &raw, &fresh, test_file, &gpu_doc, &mut hits);
    }
    if tests_removed > tests_added {
        hits.push(Hit { rule: &TESTS_REMOVED, path: String::new(), line: 0, text: format!("{tests_removed} removed, {tests_added} added") });
    }
    hits.sort_by_key(|h| (RULES.iter().position(|r| r.id == h.rule.id), h.path.clone(), h.line));
    Ok(Report { range: format!("{}..{}", &merge_base[..12], &head[..12]), hits })
}

/// Vendored upstream sources and fuzz targets are not held to these rules.
fn excluded(path: &str) -> bool {
    path.starts_with("vendor/") || path.contains("/fuzz/")
}

fn is_test_attr_line(line: &str) -> bool {
    let t = line.trim_start();
    t.starts_with("#[test]") || t.starts_with("#[tokio::test")
}

/// `git show` output untrimmed, so line numbers stay exact.
fn git_text_raw(repo: &Path, object: &str) -> Result<String> {
    Ok(String::from_utf8_lossy(&crate::upstream_report::git(repo, &["show", object])?).into_owned())
}

fn changes(repo: &Path, from: &str, to: &str) -> Result<Vec<Change>> {
    let out = crate::upstream_report::git(repo, &["diff", "--no-ext-diff", "-z", "--name-status", "-M", from, to])?;
    let mut fields = out.split(|&b| b == 0).map(|f| String::from_utf8_lossy(f).into_owned());
    let mut changes = Vec::new();
    while let Some(status) = fields.next().filter(|s| !s.is_empty()) {
        let letter = status.chars().next().unwrap_or('M');
        let first = fields.next();
        let change = match letter {
            'R' | 'C' => Change { old: first, new: fields.next(), status: letter },
            'D' => Change { old: first, new: None, status: letter },
            'A' => Change { old: None, new: first, status: letter },
            _ => Change { old: first.clone(), new: first, status: letter },
        };
        changes.push(change);
    }
    Ok(changes)
}

struct FileDiff {
    /// Head line numbers (1-based) of the added lines.
    added: Vec<usize>,
    removed: Vec<String>,
}

fn file_diff(repo: &Path, from: &str, to: &str, c: &Change) -> Result<FileDiff> {
    let mut args = vec!["diff", "--no-ext-diff", "--no-textconv", "--no-color", "--unified=0", "-M", from, to, "--"];
    args.extend(c.old.iter().chain(c.new.iter().filter(|n| c.old.as_ref() != Some(*n))).map(String::as_str));
    let out = crate::upstream_report::git(repo, &args)?;
    let mut diff = FileDiff { added: Vec::new(), removed: Vec::new() };
    let mut in_hunk = false;
    for line in String::from_utf8_lossy(&out).lines() {
        if let Some(header) = line.strip_prefix("@@ ") {
            in_hunk = true;
            // `-old[,count] +new[,count] @@`: an omitted count is 1.
            let new = header.split(' ').nth(1).and_then(|n| n.strip_prefix('+')).unwrap_or("0");
            let (start, count) = new.split_once(',').unwrap_or((new, "1"));
            let (start, count): (usize, usize) = (start.parse()?, count.parse()?);
            diff.added.extend(start..start + count);
        } else if line.starts_with("diff --git") {
            in_hunk = false;
        } else if in_hunk && let Some(removed) = line.strip_prefix('-') {
            diff.removed.push(removed.to_string());
        }
    }
    Ok(diff)
}

fn path_rules(path: &str, hits: &mut Vec<Hit>) {
    let mut hit = |rule: &'static Rule| hits.push(Hit { rule, path: path.to_string(), line: 0, text: String::new() });
    let (dirs, name) = path.rsplit_once('/').unwrap_or(("", path));
    let dirs: Vec<&str> = dirs.split('/').collect();
    let (stem, ext) = name.rsplit_once('.').unwrap_or((name, ""));
    let agent_doc = matches!(ext, "md" | "txt") && stem.split(['-', '_']).any(|w| matches!(w, "REPORT" | "PLAN" | "HANDOFF" | "CHECKPOINT" | "BRIEF"));
    let scratch_dir = dirs.iter().any(|d| matches!(*d, "wip" | "scratch" | ".codex" | "target"));
    if excluded(path) {
        return;
    }
    if scratch_dir || agent_doc || (ext == "log" && !dirs.contains(&"fixtures")) {
        hit(&LITTER);
    }
    let in_tests = matches!(dirs.as_slice(), ["crates" | "apps", _, "tests"]);
    let test_dir_main = matches!(dirs.as_slice(), ["crates" | "apps", _, "tests", _]) && name == "main.rs";
    if (in_tests && ext == "rs") || test_dir_main {
        hit(&TEST_BINARY);
    }
    if matches!(ext, "png" | "jpg" | "jpeg" | "pdf") && !dirs.iter().any(|d| matches!(*d, "assets" | "fixtures")) {
        hit(&BINARY);
    }
}

/// Library sources: `crates/*/src`, minus binary roots and build scripts.
fn is_library(path: &str) -> bool {
    path.starts_with("crates/") && path.contains("/src/") && !path.ends_with("/src/main.rs") && !path.contains("/src/bin/")
}

/// Examples, benchmarks and build scripts are not shipped code.
fn is_production_path(path: &str) -> bool {
    !path.contains("/examples/") && !path.contains("/benches/") && !path.ends_with("build.rs") && !path.starts_with("xtask/")
}

fn line_rules(path: &str, src: &str, raw: &[&str], fresh: &BTreeSet<usize>, test_file: bool, gpu_doc: &str, hits: &mut Vec<Hit>) {
    let lines = rust::lex(src);
    let regions = rust::regions(&lines);
    let production = |i: usize| !test_file && !regions.test[i] && is_production_path(path);
    let mut hit =
        |rule: &'static Rule, n: usize| hits.push(Hit { rule, path: path.to_string(), line: n, text: raw.get(n - 1).map_or("", |l| l.trim()).to_string() });
    let mut code_run = 0;
    for n in 1..=lines.len() {
        let (i, line) = (n - 1, &lines[n - 1]);
        if !fresh.contains(&n) {
            code_run = 0;
            continue;
        }
        let code: String = line.code.chars().filter(|c| !c.is_whitespace()).collect();
        if let Some(rule) = code_rule(&code, line, &lines[n..], production(i), is_library(path)) {
            hit(rule, n);
        }
        if code.contains("#[ignore") && !raw[i].contains("GPU-VALIDATION.md") && !listed_gpu_test(&lines[n..], gpu_doc) {
            hit(&IGNORE, n);
        }
        for rule in [comment_rule(line), restating(line), check_edit(&code)].into_iter().flatten() {
            hit(rule, n);
        }
        code_run = if !line.doc && looks_like_code(&line.comment) && line.code.trim().is_empty() { code_run + 1 } else { 0 };
        if code_run == 2 {
            hit(&COMMENTED_CODE, n - 1);
        }
    }
    for t in &regions.test_fns {
        if (t.first + 1..=t.last + 1).any(|n| fresh.contains(&n)) && is_empty_test(&t.body) {
            hit(&EMPTY_TEST, t.fn_line + 1);
        }
    }
}

/// The first code rule an added line breaks; `rest` is the lines after it, for attributes that
/// span several lines.
fn code_rule(code: &str, line: &Line, rest: &[Line], production: bool, library: bool) -> Option<&'static Rule> {
    let attr_starts = ["#[allow(", "#![allow(", "#[expect(", "#![expect("];
    if attr_starts.iter().any(|a| code.contains(a)) {
        let attr: String = std::iter::once(line).chain(rest.iter().take(12)).flat_map(|l| l.code.chars()).filter(|c| !c.is_whitespace()).collect();
        let start = attr_starts.iter().filter_map(|a| attr.find(a)).min().unwrap_or(0);
        let end = attr[start..].find(")]").map_or(attr.len(), |e| start + e);
        if !attr[start..end].contains("reason=") {
            return Some(&NO_REASON);
        }
    }
    if has_macro(&line.code, "todo") || has_macro(&line.code, "unimplemented") {
        return Some(&PLACEHOLDER_MACRO);
    }
    if !production {
        return None;
    }
    let swallow = ["let_=", ".ok();", "map_err(|_|", "unwrap_or_default()", "sleep("];
    [
        (has_macro(&line.code, "dbg"), &DEBUG_MACRO),
        (code.contains("cfg!(test)"), &TEST_BRANCH),
        (code.contains(".unwrap()"), &UNWRAP),
        (library && ["print", "println", "eprint", "eprintln"].iter().any(|m| has_macro(&line.code, m)), &LIBRARY_PRINT),
        (code.contains(".expect("), &EXPECT),
        (swallow.iter().any(|s| code.contains(s)), &SWALLOW),
    ]
    .into_iter()
    .find_map(|(hit, rule)| hit.then_some(rule))
}

/// Whether the test function after an `#[ignore]` is a physical GPU gate that
/// docs/GPU-VALIDATION.md runs by name.
fn listed_gpu_test(rest: &[Line], gpu_doc: &str) -> bool {
    let name = rest.iter().take(8).find_map(|l| l.code.split_once("fn ").map(|(_, r)| r.split(|c: char| !is_ident(c)).next().unwrap_or("")));
    name.is_some_and(|n| !n.is_empty() && has_word(gpu_doc, n))
}

/// `name!` as a macro call, not the tail of a longer identifier.
fn has_macro(code: &str, name: &str) -> bool {
    code.match_indices(&format!("{name}!")).any(|(at, _)| !code[..at].ends_with(is_ident))
}

/// `needle` in `hay` with no identifier character joined to either end.
fn has_word(hay: &str, needle: &str) -> bool {
    hay.match_indices(needle).any(|(at, _)| {
        let before = !needle.starts_with(is_ident) || !hay[..at].ends_with(is_ident);
        let after = !needle.ends_with(is_ident) || !hay[at + needle.len()..].starts_with(is_ident);
        before && after
    })
}

/// `word` followed by a space and a number.
fn word_number(hay: &str, word: &str) -> bool {
    hay.match_indices(&format!("{word} ")).any(|(at, w)| !hay[..at].ends_with(is_ident) && hay[at + w.len()..].starts_with(|c: char| c.is_ascii_digit()))
}

fn comment_rule(line: &Line) -> Option<&'static Rule> {
    let text = line.comment.as_str();
    let lower = text.to_lowercase();
    let issue = text.contains("/issues/") || text.match_indices('#').any(|(at, _)| text[at + 1..].starts_with(|c: char| c.is_ascii_digit()));
    if ["TODO", "FIXME", "XXX"].iter().any(|w| has_word(text, w)) && !issue {
        return Some(&DEFERRED);
    }
    let job_id = text.match_indices('J').any(|(at, _)| {
        let digits = text[at + 1..].chars().take_while(char::is_ascii_digit).count();
        !text[..at].ends_with(is_ident) && digits == 2 && !text[at + 3..].starts_with(is_ident)
    });
    let narration = ["as requested", "owner-approved", "in a real implementation", "now we", "test-changed"].iter().any(|p| has_word(&lower, p))
        || ["finding", "package"].iter().any(|w| word_number(&lower, w))
        || ["NEW:", "Fixed:"].iter().any(|w| has_word(text, w))
        || job_id;
    if narration {
        return Some(&NARRATION);
    }
    if is_divider(text) && !line.doc {
        return Some(&DIVIDER);
    }
    let wording = ["placeholder", "for now", "stub", "hack", "special case", "simplified", "previously", "the owner's"];
    wording.iter().any(|w| has_word(&lower, w)).then_some(&WORDING)
}

/// A comment that opens or closes with a rule of four or more `=`, `-`, `*`, `#`, `~` or `/`.
fn is_divider(text: &str) -> bool {
    let t = text.trim();
    let rule = |edge: Option<char>, run: usize| edge.is_some_and(|c| "=-*#~/".contains(c)) && run >= 4;
    let (first, last) = (t.chars().next(), t.chars().next_back());
    rule(first, t.chars().take_while(|&c| Some(c) == first).count()) || rule(last, t.chars().rev().take_while(|&c| Some(c) == last).count())
}

fn restating(line: &Line) -> Option<&'static Rule> {
    let t = line.comment.trim();
    let step = t.strip_prefix("Step ").is_some_and(|r| r.starts_with(|c: char| c.is_ascii_digit()));
    (t.starts_with("Note:") || t.starts_with("NOTE:") || t.starts_with("This function") || step).then_some(&RESTATING)
}

fn check_edit(code: &str) -> Option<&'static Rule> {
    let lower = code.to_lowercase();
    ["epsilon", "tolerance", "max_ulps", "max_relative", "process::exit", "implpartialeq"].iter().any(|w| lower.contains(w)).then_some(&CHECK_EDIT)
}

/// A plain comment whose text reads as a Rust statement or block edge.
fn looks_like_code(comment: &str) -> bool {
    let t = comment.trim();
    let starts = ["let ", "fn ", "use ", "if ", "for ", "while ", "match ", "return ", "pub ", "impl ", "struct ", "enum ", "mod "];
    !t.is_empty()
        && (t.ends_with(';')
            || t == "}"
            || t == "{"
            || t.ends_with(") {")
            || t.ends_with("});")
            || (starts.iter().any(|s| t.starts_with(s)) && t.ends_with('{')))
}

/// An empty body, `assert!(true)`, or `assert_eq!` of one variable or literal with itself. Equal
/// calls are not tautological: they check determinism. Emptied string and char literals could
/// hide a difference, so arguments containing them never count.
fn is_empty_test(body: &str) -> bool {
    let code: String = body.chars().filter(|c| !c.is_whitespace()).collect();
    let same_args = code.match_indices("assert_eq!(").any(|(at, m)| {
        let args = &code[at + m.len()..];
        let mut parts = top_level(args.split_once(");").map_or(args, |(a, _)| a));
        matches!((parts.next(), parts.next()), (Some(a), Some(b)) if !a.is_empty() && a == b && !a.contains(['"', '\'', '(']))
    });
    code.is_empty() || code.contains("assert!(true)") || code.contains("assert!(true,") || same_args
}

/// Which files only test builds compile: the names the de-slop skill lists (`tests/`, `tests.rs`,
/// `*_tests.rs`, plus `tests_*.rs` from li-slop-ratchet) and files a test-only `mod` declares.
struct Tree<'a> {
    repo: &'a Path,
    head: &'a str,
    paths: HashSet<String>,
    /// `#[path = ...]` lines at head: (file, line text).
    path_attrs: Vec<(String, String)>,
    /// Per declaring file: each declared module's possible files and whether it is test-only.
    decls: HashMap<String, Vec<(Vec<String>, bool)>>,
    test_files: HashMap<String, bool>,
}

impl<'a> Tree<'a> {
    fn new(repo: &'a Path, head: &'a str) -> Result<Self> {
        let paths = git_text(repo, &["ls-tree", "-r", "--name-only", head])?.lines().map(str::to_string).collect();
        // git grep exits 1 when nothing matches.
        let grep = std::process::Command::new("git").arg("-C").arg(repo).args(["grep", "-n", "-F", "#[path", head, "--", "*.rs"]).output()?;
        if !matches!(grep.status.code(), Some(0 | 1)) {
            bail!("git grep #[path at {head}: {}", String::from_utf8_lossy(&grep.stderr).trim());
        }
        let path_attrs = String::from_utf8_lossy(&grep.stdout)
            .lines()
            .filter_map(|l| {
                let (file, rest) = l.strip_prefix(head)?.strip_prefix(':')?.split_once(':')?;
                Some((file.to_string(), rest.to_string()))
            })
            .collect();
        Ok(Tree { repo, head, paths, path_attrs, decls: HashMap::new(), test_files: HashMap::new() })
    }

    fn is_test_file(&mut self, path: &str, depth: usize) -> Result<bool> {
        if let Some(&known) = self.test_files.get(path) {
            return Ok(known);
        }
        let name = path.rsplit('/').next().unwrap_or(path);
        let named = path.split('/').rev().skip(1).any(|d| d == "tests") || name.ends_with("_tests.rs") || (name.starts_with("tests") && name.ends_with(".rs"));
        let test = named || (depth < 8 && self.declared_by_test(path, depth)?);
        self.test_files.insert(path.to_string(), test);
        Ok(test)
    }

    /// Whether a `#[cfg(test)]` declaration, or any declaration in a test-only file, includes `path`.
    fn declared_by_test(&mut self, path: &str, depth: usize) -> Result<bool> {
        let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
        let module_dir = if name == "mod.rs" { dir.rsplit_once('/').map_or("", |d| d.0) } else { dir };
        let mut declarers: Vec<String> = ["mod.rs", "lib.rs", "main.rs"].iter().map(|f| join(module_dir, f)).collect();
        declarers.push(format!("{module_dir}.rs"));
        declarers.retain(|d| d != path && self.paths.contains(d));
        declarers.extend(self.path_attrs.iter().filter(|(_, line)| line.contains(name)).map(|(f, _)| f.clone()));
        for declarer in declarers {
            if !self.decls.contains_key(&declarer) {
                let src = git_text_raw(self.repo, &format!("{}:{declarer}", self.head))?;
                let decls = module_files(&declarer, &rust::regions(&rust::lex(&src)).mods);
                self.decls.insert(declarer.clone(), decls);
            }
            let found: Vec<bool> = self.decls[&declarer].iter().filter(|(files, _)| files.iter().any(|f| f == path)).map(|d| d.1).collect();
            for test in found {
                if test || self.is_test_file(&declarer, depth + 1)? {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
}

/// The files each `mod` declaration of `declarer` may load.
fn module_files(declarer: &str, mods: &[rust::ModDecl]) -> Vec<(Vec<String>, bool)> {
    let (dir, name) = declarer.rsplit_once('/').unwrap_or(("", declarer));
    let root = matches!(name, "mod.rs" | "lib.rs" | "main.rs") || dir.ends_with("/bin") || dir.ends_with("tests") || dir.ends_with("examples");
    let base = if root { dir.to_string() } else { join(dir, name.trim_end_matches(".rs")) };
    mods.iter()
        .map(|m| {
            let files = match &m.path {
                Some(p) => vec![normalize(&join(dir, p))],
                None => vec![join(&base, &format!("{}.rs", m.name)), join(&base, &format!("{}/mod.rs", m.name))],
            };
            (files, m.test)
        })
        .collect()
}

fn join(dir: &str, file: &str) -> String {
    if dir.is_empty() { file.to_string() } else { format!("{dir}/{file}") }
}

/// Resolves `.` and `..` in a repository-relative path.
fn normalize(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "." | "" => {}
            ".." => {
                parts.pop();
            }
            p => parts.push(p),
        }
    }
    parts.join("/")
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let blocking = self.hits.iter().filter(|h| h.rule.blocking).count();
        writeln!(f, "slop-check {}: {blocking} blocking, {} to review", self.range, self.hits.len() - blocking)?;
        for (title, blocking) in [("blocking (fails the check)", true), ("report only (fix, or give a reason in the review)", false)] {
            writeln!(f, "--- {title}")?;
            for rule in RULES.iter().filter(|r| r.blocking == blocking) {
                let hits: Vec<&Hit> = self.hits.iter().filter(|h| h.rule.id == rule.id).collect();
                if hits.is_empty() {
                    continue;
                }
                writeln!(f, "{}: {} [{}]", rule.id, rule.what, rule.source)?;
                for h in hits {
                    let text: String = h.text.chars().take(140).collect();
                    match h.line {
                        0 => writeln!(f, "  {} {text}", h.path)?,
                        n => writeln!(f, "  {}:{n}: {text}", h.path)?,
                    }
                }
            }
        }
        Ok(())
    }
}
