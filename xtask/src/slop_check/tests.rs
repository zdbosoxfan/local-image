use std::sync::atomic::{AtomicUsize, Ordering};

use super::rust::{lex, regions};
use super::{RULES, check};
use crate::upstream::test_support::{git, temp_dir};

/// Commits `base` then `head` (each a list of path and contents) in a fresh repository and returns
/// the `path:line` of each hit of `rule` between them.
fn hits(rule: &str, base: &[(&str, &str)], head: &[(&str, &str)]) -> Vec<String> {
    assert!(RULES.iter().any(|r| r.id == rule), "unknown rule {rule}");
    all_hits(base, head).into_iter().filter_map(|(id, at)| (id == rule).then_some(at)).collect()
}

/// Every hit between `base` and `head`, as (rule id, `path:line`).
fn all_hits(base: &[(&str, &str)], head: &[(&str, &str)]) -> Vec<(&'static str, String)> {
    // Parallel tests can read the same clock value, so each repository also takes a number.
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = temp_dir(&format!("slop-check-{}", NEXT.fetch_add(1, Ordering::Relaxed)));
    git(&dir, &["init", "-q"]);
    for (n, files) in [base, head].into_iter().enumerate() {
        std::fs::write(dir.join("README.md"), format!("commit {n}\n")).unwrap();
        for (path, text) in files {
            let path = dir.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-q", "--no-verify", "-m", "c"]);
    }
    let report = check(&dir, "HEAD~1", "HEAD").unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    report.hits.iter().map(|h| (h.rule.id, format!("{}:{}", h.path, h.line))).collect()
}

const LIB: &str = "crates/a/src/lib.rs";

fn at(line: usize) -> String {
    format!("{LIB}:{line}")
}

#[test]
fn agent_litter_is_scratch_folders_reports_and_logs_but_not_fixtures_or_docs() {
    let head = [
        ("docs/wip/notes.md", ""),
        ("CLAUDE-REPORT-j1.md", ""),
        ("crates/a/tests/fixtures/journal.log", ""),
        ("docs/adr/0002-catalog.md", ""),
        ("docs/BACKLOG.md", ""),
    ];
    assert_eq!(hits("agent-litter", &[], &head), ["CLAUDE-REPORT-j1.md:0", "docs/wip/notes.md:0"]);
}

#[test]
fn a_new_test_binary_is_refused_but_a_module_of_an_existing_one_is_not() {
    let head = [("crates/a/tests/suite.rs", "#[test]\nfn t() { assert!(f()); }\n"), ("crates/a/tests/it/case.rs", "#[test]\nfn t() { assert!(f()); }\n")];
    assert_eq!(hits("new-test-binary", &[], &head), ["crates/a/tests/suite.rs:0"]);
}

#[test]
fn a_file_over_1500_lines_may_grow_by_20() {
    let lines = |n: usize| "const X: u8 = 0;\n".repeat(n);
    let (big, bigger, huge, huger) = (lines(1490), lines(1520), lines(1600), lines(1620));
    let base = [("crates/a/src/big.rs", big.as_str()), ("crates/a/src/huge.rs", huge.as_str())];
    let head = [("crates/a/src/big.rs", bigger.as_str()), ("crates/a/src/huge.rs", huger.as_str())];
    assert_eq!(hits("big-file-grew", &base, &head), ["crates/a/src/big.rs:0"]);
}

#[test]
fn a_lint_escape_needs_a_reason_even_across_lines() {
    let text = "#[allow(dead_code)]\nfn a() {}\n#[expect(\n    clippy::cast_possible_truncation,\n    reason = \"the value is a percentage\"\n)]\nfn b() {}\n";
    assert_eq!(hits("lint-escape-without-reason", &[], &[(LIB, text)]), [at(1)]);
}

#[test]
fn dbg_counts_in_production_code_not_in_tests_strings_or_comments() {
    let text = "pub fn f() -> u8 { dbg!(1) }\npub fn g() -> &'static str { \"dbg!(1)\" } // dbg!(2)\n#[cfg(test)]\nmod tests {\n    fn h() { dbg!(2); }\n}\n";
    assert_eq!(hits("dbg-macro", &[], &[(LIB, text)]), [at(1)]);
}

#[test]
fn placeholder_macros_count_but_not_as_part_of_a_longer_name() {
    let text = "pub fn f() -> u8 { todo!() }\npub fn g() -> u8 { not_todo!() }\n";
    assert_eq!(hits("placeholder-macro", &[], &[(LIB, text)]), [at(1)]);
}

#[test]
fn cfg_test_branches_count_in_production_code_only() {
    let text = "pub fn f() -> bool { cfg!(test) }\n#[cfg(all(test, unix))]\nmod tests {\n    fn g() -> bool { cfg!(test) }\n}\n";
    assert_eq!(hits("test-mode-branch", &[], &[(LIB, text)]), [at(1)]);
}

#[test]
fn an_ignored_test_must_be_a_gpu_gate_named_in_gpu_validation() {
    let tests = "#[test]\n#[ignore = \"slow\"]\nfn slow_case() {}\n#[test]\n#[ignore = \"needs an RTX 5090\"]\nfn rtx_gate() { assert!(run()); }\n";
    let head = [("docs/GPU-VALIDATION.md", "cargo test -p a -- rtx_gate --ignored\n"), ("crates/a/src/tests.rs", tests)];
    assert_eq!(hits("new-ignore", &[], &head), ["crates/a/src/tests.rs:2"]);
}

#[test]
fn unwrap_counts_in_production_code_not_in_a_file_only_tests_declare() {
    let lib = "#[cfg(test)]\n#[path = \"probe.rs\"]\nmod probe;\npub fn f(x: Option<u8>) -> u8 { x.unwrap() }\n";
    let head = [(LIB, lib), ("crates/a/src/probe.rs", "pub fn g(x: Option<u8>) -> u8 { x.unwrap() }\n")];
    assert_eq!(hits("unwrap", &[], &head), [at(4)]);
}

#[test]
fn printing_counts_in_library_code_not_in_a_binary() {
    let head = [(LIB, "pub fn f() { println!(\"x\"); }\n"), ("crates/a/src/main.rs", "fn main() { println!(\"x\"); }\n")];
    assert_eq!(hits("print-in-library", &[], &head), [at(1)]);
}

#[test]
fn a_todo_needs_an_issue_number() {
    let text = "// TODO: handle CMYK\nfn a() {}\n// TODO(#12): handle Lab\nfn b() {}\n";
    assert_eq!(hits("todo-comment", &[], &[(LIB, text)]), [at(1)]);
}

#[test]
fn process_narration_is_refused_but_ordinary_words_are_not() {
    let text = "// Package 12 hook for the trace dialog.\nfn a() {}\n// Packages are sorted by name.\nfn b() {}\n";
    assert_eq!(hits("process-narration", &[], &[(LIB, text)]), [at(1)]);
}

#[test]
fn two_commented_out_statements_are_refused_but_one_prose_line_is_not() {
    let text = "fn a() {\n    // let x = load();\n    // x.apply();\n}\n// Callers hold the lock; this does not;\nfn b() {}\n";
    assert_eq!(hits("commented-out-code", &[], &[(LIB, text)]), [at(2)]);
}

#[test]
fn a_divider_is_refused_but_stars_inside_a_sentence_are_not() {
    let text = "// ---------- Export ----------\nfn a() {}\n// A gated read masks the hashes (\"****\") so the plan explains it.\nfn b() {}\n";
    assert_eq!(hits("divider-comment", &[], &[(LIB, text)]), [at(1)]);
}

#[test]
fn empty_and_tautological_tests_are_refused_but_a_determinism_check_is_not() {
    let text = "#[test]\nfn nothing() {}\n#[test]\nfn same() {\n    assert_eq!(Model::A, Model::A);\n}\n#[test]\nfn deterministic() {\n    assert_eq!(hash(\"a\"), hash(\"a\"));\n}\n";
    assert_eq!(hits("empty-test", &[], &[("crates/a/src/tests.rs", text)]), ["crates/a/src/tests.rs:2", "crates/a/src/tests.rs:4"]);
}

#[test]
fn report_only_rules_find_leads_in_production_code_only() {
    let text = "pub fn f(x: Option<u8>) -> u8 { x.expect(\"set by new()\") }\npub fn g() { let _ = h(); }\n// placeholder until the codec lands\nfn h() {}\n// Note: the cache is per thread.\nfn i() {}\nconst TOLERANCE: f32 = 1e-3;\n#[cfg(test)]\nmod tests {\n    fn t(x: Option<u8>) { let _ = x.expect(\"x\"); }\n    // the placeholders close\n}\n";
    let leads: Vec<(&str, String)> =
        all_hits(&[], &[(LIB, text)]).into_iter().filter(|(id, _)| !super::RULES.iter().any(|r| r.id == *id && r.blocking)).collect();
    let expected = [("expect", 1), ("swallowed-error", 2), ("placeholder-wording", 3), ("restating-comment", 5), ("check-edit", 7)];
    assert_eq!(leads, expected.map(|(id, line)| (id, at(line))));
}

#[test]
fn fewer_tests_than_before_is_reported() {
    let two = "#[test]\nfn a() { assert!(f()); }\n#[test]\nfn b() { assert!(g()); }\n";
    let one = "#[test]\nfn a() { assert!(f()); }\n";
    let file = "crates/a/src/tests.rs";
    assert_eq!(hits("tests-removed", &[(file, two)], &[(file, one)]), [":0"]);
    assert!(hits("tests-removed", &[(file, one)], &[(file, two)]).is_empty());
}

#[test]
fn images_count_outside_assets_and_fixtures() {
    let head = [("docs/screenshot.png", "png"), ("assets/icons/tool.png", "png")];
    assert_eq!(hits("binary-added", &[], &head), ["docs/screenshot.png:0"]);
}

#[test]
fn a_line_moved_from_another_file_is_not_new() {
    let base = [(LIB, "pub fn f(x: Option<u8>) -> u8 {\n    x.unwrap()\n}\n")];
    let head = [(LIB, "mod moved;\n"), ("crates/a/src/moved.rs", "pub fn f(x: Option<u8>) -> u8 {\n    x.unwrap()\n}\n")];
    assert!(hits("unwrap", &base, &head).is_empty());
}

#[test]
fn a_clean_file_has_no_hits() {
    assert!(all_hits(&[], &[(LIB, "/// Adds one, saturating at the top.\npub fn inc(x: u8) -> u8 {\n    x.saturating_add(1)\n}\n")]).is_empty());
}

#[test]
fn the_lexer_separates_code_strings_chars_and_comments() {
    let src = "let s = r#\"a \"// b\"#; // c\nlet c = '\"'; let l: &'a str = \"x\\\"y\"; /* d /* e */ f */ g\n/// doc\n";
    let lines = lex(src);
    assert_eq!(lines[0].code.trim(), "let s = \"\";");
    assert_eq!(lines[0].strings, ["a \"// b"]);
    assert_eq!(lines[0].comment, " c");
    assert_eq!(lines[1].code.split_whitespace().collect::<String>(), "letc='';letl:&'astr=\"\";g");
    assert_eq!(lines[1].comment, " d  e  f ");
    assert!(lines[2].doc && !lines[1].doc);
}

#[test]
fn test_regions_cover_cfg_test_items_and_test_functions_only() {
    let src = "fn prod() {}\n#[cfg(not(test))]\nfn also_prod() {}\n#[cfg(test)]\nmod tests {\n    fn helper() {}\n}\nstruct S {\n    #[cfg(test)]\n    probe: u8,\n    real: u8,\n}\n#[test]\nfn t() {}\n";
    let test = regions(&lex(src)).test;
    let test_lines: Vec<usize> = test.iter().enumerate().filter(|(_, t)| **t).map(|(i, _)| i + 1).collect();
    assert_eq!(test_lines, [4, 5, 6, 7, 9, 10, 13, 14]);
}
