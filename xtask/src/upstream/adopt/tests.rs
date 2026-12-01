use super::super::port::tests::{PORTS_INTRO, PortFixture};
use super::super::test_support::git;
use super::*;

/// Writes each (path under `src/`, text) to the upstream's crates/algo and our crates/pc-algo, and
/// commits both.
fn both(f: &PortFixture, files: &[(&str, &str)]) {
    for (path, text) in files {
        f.write(&f.clone, &format!("crates/algo/src/{path}"), text);
        f.write(&f.ours, &format!("crates/pc-algo/src/{path}"), text);
    }
    f.commit_upstream("base files");
    f.commit_ours("base files");
}

fn upstream(f: &PortFixture, path: &str, text: &str) {
    f.write(&f.clone, &format!("crates/algo/src/{path}"), text);
}

fn move_upstream(f: &PortFixture, from: &str, to: &str) {
    f.rename_upstream(&format!("crates/algo/src/{from}"), &format!("crates/algo/src/{to}"));
}

fn moved(f: &PortFixture, sha: &str) -> Result<Moved> {
    adopt_move(&f.ours, "photocraft", sha, &f.dir.join("upstream"))
}

/// The refusal `result` ends in, after checking that it left our tree as it was.
fn refusal<T: std::fmt::Debug>(f: &PortFixture, result: Result<T>) -> String {
    let why = format!("{:#}", result.unwrap_err());
    assert_eq!(git(&f.ours, &["status", "--porcelain", "--untracked-files=all"]), "", "{why}");
    why
}

const LIB: &str = "pub mod cmd;\npub mod sharpen;\n\npub fn version() -> u32 {\n    1\n}\n";

#[test]
fn move_replays_unchanged_moves_with_git_mv() {
    let f = PortFixture::new("adopt-move");
    both(
        &f,
        &[
            ("lib.rs", LIB),
            ("cmd.rs", "pub mod undo;\n"),
            ("cmd/undo.rs", "pub fn undo() {}\n"),
            ("sharpen.rs", "pub fn sharpen(x: u32) -> u32 {\n    x + 1\n}\n"),
        ],
    );
    f.write(&f.ours, "crates/pc-algo/src/sharpen.rs", "pub fn sharpen(x: u32) -> u32 {\n    x + 2\n}\n");
    f.write(&f.ours, "crates/pc-algo/src/lib.rs", &format!("{LIB}\npub fn local() {{}}\n"));
    f.commit_ours("our changes");
    move_upstream(&f, "sharpen.rs", "cmd/sharpen.rs");
    upstream(&f, "lib.rs", &LIB.replace("pub mod sharpen;", "pub use cmd::sharpen;"));
    upstream(&f, "cmd.rs", "pub mod sharpen;\npub mod undo;\n");
    f.write(&f.clone, "docs/notes.md", "moved notes\n");
    let sha = f.commit_upstream("refactor: move sharpen under cmd");

    let moved = moved(&f, &sha).unwrap();
    assert_eq!(
        moved.lines,
        [
            "R crates/pc-algo/src/sharpen.rs -> crates/pc-algo/src/cmd/sharpen.rs",
            "M crates/algo/src/cmd.rs -> crates/pc-algo/src/cmd.rs",
            "M crates/algo/src/lib.rs -> crates/pc-algo/src/lib.rs",
        ]
    );
    assert_eq!(moved.unmerged, "");
    let staged = git(&f.ours, &["diff", "--cached", "-M", "--name-status"]);
    assert!(staged.contains("R100\tcrates/pc-algo/src/sharpen.rs\tcrates/pc-algo/src/cmd/sharpen.rs"), "{staged}");
    assert_eq!(f.read("crates/pc-algo/src/cmd/sharpen.rs"), "pub fn sharpen(x: u32) -> u32 {\n    x + 2\n}\n");
    assert_eq!(f.read("crates/pc-algo/src/cmd.rs"), "pub mod sharpen;\npub mod undo;\n");
    assert_eq!(f.read("crates/pc-algo/src/lib.rs"), "pub mod cmd;\npub use cmd::sharpen;\n\npub fn version() -> u32 {\n    1\n}\n\npub fn local() {}\n");
    let files = "`crates/pc-algo/src/cmd/sharpen.rs`<br>`crates/pc-algo/src/cmd.rs`<br>`crates/pc-algo/src/lib.rs`";
    assert!(f.read("docs/PORTS.md").ends_with(&format!("| refactor: move sharpen under cmd | {files} | MIT OR Apache-2.0 |\n")));
}

#[test]
fn move_refuses_changed_moves_taken_paths_and_code_edits() {
    let f = PortFixture::new("adopt-move-refused");
    both(&f, &[("lib.rs", LIB), ("cmd.rs", "pub mod undo;\n"), ("sharpen.rs", "pub fn sharpen() {}\n"), ("fill.rs", "pub fn fill() {}\n")]);

    move_upstream(&f, "sharpen.rs", "cmd/sharpen.rs");
    upstream(&f, "cmd/sharpen.rs", "pub fn sharpen() -> u32 {\n    1\n}\n");
    let sha = f.commit_upstream("move sharpen with an edit");
    let why = refusal(&f, moved(&f, &sha));
    assert!(why.contains("crates/algo/src/sharpen.rs: deleted, or moved with changes"), "{why}");
    assert!(why.contains("crates/algo/src/cmd/sharpen.rs: new, or moved with changes"), "{why}");

    f.write(&f.ours, "crates/pc-algo/src/cmd/blur.rs", "ours\n");
    f.commit_ours("a file of ours where blur.rs moves");
    move_upstream(&f, "blur.rs", "cmd/blur.rs");
    let sha = f.commit_upstream("move blur");
    assert!(refusal(&f, moved(&f, &sha)).contains("crates/algo/src/cmd/blur.rs: we already have crates/pc-algo/src/cmd/blur.rs"));

    move_upstream(&f, "fill.rs", "cmd/fill.rs");
    upstream(&f, "cmd.rs", "pub mod fill;\npub fn extra() {}\npub mod undo;\n");
    let sha = f.commit_upstream("move fill and add code");
    assert!(refusal(&f, moved(&f, &sha)).contains("crates/pc-algo/src/cmd.rs: changes `pub fn extra() {}`, not only module declarations"));
    assert_eq!(f.read("docs/PORTS.md"), PORTS_INTRO);
}
