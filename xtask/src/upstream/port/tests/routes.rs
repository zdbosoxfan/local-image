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

/// Upstream moves blur.rs from crates/algo/ to crates/algo-core/ and copies lib.rs there, as
/// PhotoCraft split its engine; our map follows crates/algo-core/ by lineage.
fn split_fixture(name: &str) -> PortFixture {
    let f = PortFixture::new(name);
    f.write(&f.clone, "crates/algo/src/lib.rs", "pub mod blur;\n");
    f.commit_upstream("Add lib.rs");
    f.write(&f.ours, "crates/pc-algo/src/lib.rs", "pub mod blur;\n");
    f.rename_upstream("crates/algo/src/blur.rs", "crates/algo-core/src/blur.rs");
    f.write(&f.clone, "crates/algo-core/src/lib.rs", "pub mod blur;\n");
    let split = f.commit_upstream("Split algo-core out of algo");
    add_tables(&f, &format!("[photocraft.lineage]\n\"crates/algo-core/\" = {{ from = \"crates/algo/\", since = \"{split}\" }}\n"));
    f
}

#[test]
fn lineage_paths_land_only_where_their_renames_lead() {
    let f = split_fixture("port-lineage");
    f.write(&f.clone, "crates/algo-core/src/blur.rs", &blur(&[(3, "fixed")]));
    let fix = f.commit_upstream("Fix blur in algo-core");
    let ported = verdict(&f, &fix, PortMode::Apply);
    assert!(matches!(ported.outcome, Outcome::Applied { .. }), "{ported:?}");
    assert_eq!(ported.found()[0], "followed upstream rename crates/algo/src/blur.rs -> crates/algo-core/src/blur.rs");
    assert_eq!(f.read("crates/pc-algo/src/blur.rs"), blur(&[(3, "fixed")]));
    f.commit_ours("port");

    // Our lib.rs is the one upstream kept in crates/algo/, not the copy in crates/algo-core/.
    f.write(&f.clone, "crates/algo-core/src/lib.rs", "pub mod blur;\npub mod sharpen;\n");
    let copy = f.commit_upstream("Add sharpen to algo-core");
    let why = f.refused(&copy, PortMode::DryRun);
    assert!(why.contains("crates/algo-core/src/lib.rs: docs/upstream-paths.toml places it only by its upstream renames"), "{why}");
}

#[test]
fn new_lineage_files_need_our_directory() {
    let f = split_fixture("port-lineage-new");
    f.write(&f.clone, "crates/algo-core/src/sharpen.rs", "sharpen\n");
    let beside = f.commit_upstream("Add sharpen");
    let checked = verdict(&f, &beside, PortMode::DryRun);
    assert!(matches!(checked.outcome, Outcome::Checked { failed: None, .. }), "{checked:?}");
    assert_eq!(checked.found(), ["A crates/algo-core/src/sharpen.rs -> crates/pc-algo/src/sharpen.rs (new file)"]);

    f.write(&f.clone, "crates/algo-core/src/fx/glow.rs", "glow\n");
    let elsewhere = f.commit_upstream("Add glow");
    let why = f.refused(&elsewhere, PortMode::DryRun);
    assert!(why.contains("crates/algo-core/src/fx/glow.rs: a new file we would place in crates/pc-algo/src/fx/, which we do not have"), "{why}");

    // Our extra.rs is our own file, not one the upstream renamed into crates/algo-core/.
    f.write(&f.ours, "crates/pc-algo/src/extra.rs", "ours\n");
    f.commit_ours("Add extra.rs");
    f.write(&f.clone, "crates/algo-core/src/extra.rs", "extra\n");
    let same_name = f.commit_upstream("Add extra");
    let why = f.refused(&same_name, PortMode::DryRun);
    assert!(why.contains("crates/algo-core/src/extra.rs: a new file, and our crates/pc-algo/src/extra.rs is another file"), "{why}");
}
