//! How `port` follows the path map's `never` and `lineage` tables.

use super::*;

/// Appends `tables` to our docs/upstream-paths.toml and commits it.
fn add_tables(f: &PortFixture, tables: &str) {
    let map = f.read("docs/upstream-paths.toml");
    f.write(&f.ours, "docs/upstream-paths.toml", &format!("{map}{tables}"));
    f.commit_ours("map");
}

fn verdict(f: &PortFixture, sha: &str, mode: PortMode) -> Verdict {
    f.verdict(sha, mode, &PortOptions::default()).unwrap()
}

#[test]
fn never_paths_skip_the_commit_drop_their_tests_and_refuse_their_code() {
    let f = PortFixture::new("port-never");
    add_tables(&f, "[photocraft.never]\n\"crates/algo/src/hdr.rs\" = \"HDR not taken\"\n\"crates/algo/tests/hdr.rs\" = \"HDR not taken\"\n");
    f.write(&f.clone, "crates/algo/src/hdr.rs", "hdr\n");
    f.write(&f.clone, "docs/notes.md", "hdr notes\n");
    let only_never = f.commit_upstream("Fix HDR");
    let skipped = verdict(&f, &only_never, PortMode::Apply);
    assert!(matches!(&skipped.outcome, Outcome::NotTaken(paths) if paths == &["crates/algo/src/hdr.rs: HDR not taken"]), "{skipped:?}");

    f.write(&f.clone, "crates/algo/tests/hdr.rs", "test\n");
    f.write(&f.clone, "crates/algo/src/blur.rs", &blur(&[(3, "fixed")]));
    let with_test = f.commit_upstream("Fix blur, with an HDR test");
    let ported = verdict(&f, &with_test, PortMode::Apply);
    assert!(matches!(ported.outcome, Outcome::Applied { .. }), "{ported:?}");
    assert!(ported.found().contains(&"ported without upstream test crates/algo/tests/hdr.rs".to_string()), "{:?}", ported.found());
    assert_eq!(f.read("crates/pc-algo/src/blur.rs"), blur(&[(3, "fixed")]));
    assert!(!f.ours.join("crates/pc-algo/tests/hdr.rs").exists());
    f.commit_ours("port");

    f.write(&f.clone, "crates/algo/src/hdr.rs", "hdr 2\n");
    f.write(&f.clone, "crates/algo/src/blur.rs", &blur(&[(3, "fixed"), (5, "again")]));
    let with_code = f.commit_upstream("Fix blur and HDR");
    let why = f.refused(&with_code, PortMode::DryRun);
    assert!(why.contains("crates/algo/src/hdr.rs: partly in a feature we never took (HDR not taken)"), "{why}");
}
