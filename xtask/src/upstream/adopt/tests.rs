use super::super::port::tests::{PORTS_INTRO, PortFixture};
use super::super::port::{Outcome, PortMode, PortOptions, port};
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

fn split(f: &PortFixture, sha: &str) -> Result<(Vec<String>, String)> {
    adopt_split(&f.ours, "photocraft", sha, &f.dir.join("upstream"))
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
    let sharpen = git(&f.clone, &["rev-parse", "HEAD:crates/algo/src/cmd/sharpen.rs"]);
    f.blob_less();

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
    // Our copy moves; the upstream's content of a moved file is never needed.
    assert!(!f.has_blob(&sharpen));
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

#[test]
fn move_conflicts_are_recorded_by_port_once_resolved_and_committed() {
    let f = PortFixture::new("adopt-move-conflict");
    both(&f, &[("cmd.rs", "pub mod undo;\n"), ("sharpen.rs", "pub fn sharpen() {}\n")]);
    f.write(&f.ours, "crates/pc-algo/src/cmd.rs", "pub mod redo;\n");
    f.commit_ours("our cmd");
    move_upstream(&f, "sharpen.rs", "cmd/sharpen.rs");
    upstream(&f, "cmd.rs", "pub mod sharpen;\npub mod undo;\n");
    let sha = f.commit_upstream("move sharpen under cmd");

    assert_eq!(moved(&f, &sha).unwrap().unmerged, "crates/pc-algo/src/cmd.rs");
    assert_eq!(f.read("docs/PORTS.md"), PORTS_INTRO);
    f.write(&f.ours, "crates/pc-algo/src/cmd.rs", "pub mod redo;\npub mod sharpen;\n");
    f.commit_ours("resolve");
    let recorded = port(&f.ours, "photocraft", &sha, &f.dir.join("upstream"), PortMode::Record, &PortOptions::default()).unwrap();
    assert!(matches!(recorded.outcome, Outcome::Recorded { .. }), "{:?}", recorded.outcome);
}

/// Each top-level item's key in our file `path`, declarations aside, sorted.
fn item_keys(f: &PortFixture, path: &str) -> Vec<String> {
    let mut keys: Vec<String> = layout(&f.read(path)).unwrap().items.into_iter().filter(|i| !i.decl).map(|i| i.key).collect();
    keys.sort();
    keys
}

const FX: &str = "//! Effects.

use std::fmt::Debug;

/// Blurs by one.
fn blur(x: u32) -> u32 {
    x + 1
}

pub struct Glow;

impl Glow {
    fn run(&self) -> u32 {
        blur(1)
    }
}

fn sharpen() {}
";

#[test]
fn split_puts_each_item_in_exactly_one_file() {
    let f = PortFixture::new("adopt-split");
    both(&f, &[("fx.rs", FX)]);
    let ours = format!("{}\n/// Ours only.\nfn local_only() -> u32 {{\n    blur(3)\n}}\n", FX.replace("x + 1", "x + 2"));
    f.write(&f.ours, "crates/pc-algo/src/fx.rs", &ours);
    f.commit_ours("our changes");
    let before = item_keys(&f, "crates/pc-algo/src/fx.rs");
    upstream(&f, "fx.rs", "//! Effects.\n\nmod blur;\nmod glow;\n\nuse std::fmt::{Debug, Display};\nuse blur::blur;\npub use glow::Glow;\n\nfn sharpen() {}\n");
    upstream(&f, "fx/blur.rs", "/// Blurs by one.\npub(super) fn blur(x: u32) -> u32 {\n    x + 1\n}\n");
    upstream(&f, "fx/glow.rs", "use super::blur;\n\npub struct Glow;\n\nimpl Glow {\n    pub(super) fn run(&self) -> u32 {\n        blur(1)\n    }\n}\n");
    let sha = f.commit_upstream("split fx.rs");

    let (lines, row) = split(&f, &sha).unwrap();
    assert_eq!(
        lines,
        [
            "A crates/pc-algo/src/fx/blur.rs: 1 item(s) from crates/pc-algo/src/fx.rs",
            "A crates/pc-algo/src/fx/glow.rs: 2 item(s) from crates/pc-algo/src/fx.rs",
            "M crates/pc-algo/src/fx.rs",
        ]
    );
    assert_eq!(f.read("crates/pc-algo/src/fx/blur.rs"), "/// Blurs by one.\npub(super) fn blur(x: u32) -> u32 {\n    x + 2\n}\n");
    assert_eq!(
        f.read("crates/pc-algo/src/fx/glow.rs"),
        "use super::blur;\n\npub struct Glow;\n\nimpl Glow {\n    pub(super) fn run(&self) -> u32 {\n        blur(1)\n    }\n}\n"
    );
    assert_eq!(
        f.read("crates/pc-algo/src/fx.rs"),
        "//! Effects.\n\nmod blur;\nmod glow;\nuse std::fmt::{Debug, Display};\nuse blur::blur;\npub use glow::Glow;\n\nfn sharpen() {}\n\n/// Ours only.\nfn local_only() -> u32 {\n    blur(3)\n}\n"
    );
    let mut after: Vec<String> = ["fx.rs", "fx/blur.rs", "fx/glow.rs"].iter().flat_map(|p| item_keys(&f, &format!("crates/pc-algo/src/{p}"))).collect();
    after.sort();
    assert_eq!(after, before);
    let staged = git(&f.ours, &["diff", "--cached", "--name-status"]);
    assert_eq!(staged, "M\tcrates/pc-algo/src/fx.rs\nA\tcrates/pc-algo/src/fx/blur.rs\nA\tcrates/pc-algo/src/fx/glow.rs");
    let files = "`crates/pc-algo/src/fx/blur.rs`<br>`crates/pc-algo/src/fx/glow.rs`<br>`crates/pc-algo/src/fx.rs`";
    assert!(row.contains(&format!("| split fx.rs | {files} |")), "{row}");
    assert!(f.read("docs/PORTS.md").ends_with(&format!("{row}\n")));
}

#[test]
fn split_carries_visibility_changes_to_moved_and_kept_items() {
    let f = PortFixture::new("adopt-split-visibility");
    let x = "pub struct S {\n    n: u32,\n}\n\nfn helper() -> u32 {\n    1\n}\n\nfn read(s: &S) -> u32 {\n    s.n + helper()\n}\n\nfn other() {}\n";
    both(&f, &[("x.rs", x)]);
    f.write(&f.ours, "crates/pc-algo/src/x.rs", &x.replace("n: u32,\n", "n: u32,\n    m: u8,\n"));
    f.commit_ours("our field");
    upstream(&f, "x.rs", "mod a;\n\nuse a::{S, helper};\n\nfn read(s: &S) -> u32 {\n    s.n + helper()\n}\n\npub(crate) fn other() {}\n");
    upstream(&f, "x/a.rs", "pub struct S {\n    pub(super) n: u32,\n}\n\npub(super) fn helper() -> u32 {\n    1\n}\n");
    let sha = f.commit_upstream("split x.rs");

    split(&f, &sha).unwrap();
    assert_eq!(f.read("crates/pc-algo/src/x/a.rs"), "pub struct S {\n    pub(super) n: u32,\n    m: u8,\n}\n\npub(super) fn helper() -> u32 {\n    1\n}\n");
    assert_eq!(
        f.read("crates/pc-algo/src/x.rs"),
        "mod a;\nuse a::{S, helper};\n\nfn read(s: &S) -> u32 {\n    s.n + helper()\n}\n\npub(crate) fn other() {}\n"
    );
}

#[test]
fn split_takes_visibility_changes_outside_the_cut() {
    let f = PortFixture::new("adopt-split-outside");
    both(&f, &[("x.rs", "mod q;\n\nfn a() {}\n\nfn b() {}\n"), ("q.rs", "\n"), ("o.rs", "fn o() {}\n"), ("gone.rs", "fn g() {}\n")]);
    git(&f.ours, &["rm", "-q", "crates/pc-algo/src/gone.rs"]);
    f.commit_ours("drop gone.rs");
    upstream(&f, "x.rs", "pub(crate) mod q;\nmod p;\n\nfn b() {}\n");
    upstream(&f, "x/p.rs", "fn a() {}\n");
    upstream(&f, "o.rs", "pub(crate) fn o() {}\n");
    upstream(&f, "gone.rs", "fn g() {}\n\n\n");
    let sha = f.commit_upstream("split x.rs, open o and q");

    let (lines, _) = split(&f, &sha).unwrap();
    assert_eq!(lines, ["M crates/pc-algo/src/o.rs", "A crates/pc-algo/src/x/p.rs: 1 item(s) from crates/pc-algo/src/x.rs", "M crates/pc-algo/src/x.rs"]);
    assert_eq!(f.read("crates/pc-algo/src/o.rs"), "pub(crate) fn o() {}\n");
    assert_eq!(f.read("crates/pc-algo/src/x.rs"), "pub(crate) mod q;\nmod p;\n\nfn b() {}\n");
    f.commit_ours("adopt the split");

    upstream(&f, "gone.rs", "pub fn g() {}\n");
    upstream(&f, "x/p.rs", "mod deeper;\n");
    upstream(&f, "x/p/deeper.rs", "fn a() {}\n");
    let sha = f.commit_upstream("split x/p.rs, open g");
    let why = refusal(&f, split(&f, &sha));
    assert!(why.contains("crates/algo/src/gone.rs: we have no crates/pc-algo/src/gone.rs"), "{why}");
}

#[test]
fn split_refuses_an_item_in_two_files_or_in_none_and_any_edit() {
    let f = PortFixture::new("adopt-split-refused");
    let y = "pub struct A;\n\nimpl A {\n    fn f() {}\n    fn g() {}\n}\n\nfn h() {}\n";
    let t = "fn f() {}\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn t() {}\n}\n";
    both(
        &f,
        &[
            ("y.rs", y),
            ("z.rs", "fn old_name() {}\n\nfn keep() {}\n\nfn other() {}\n"),
            ("w.rs", "fn a() {}\n\nfn b() {}\n"),
            ("o.rs", "fn o() {}\n"),
            ("t.rs", t),
            ("v.rs", "struct V {\n    n: u32,\n}\n\nfn k() {}\n"),
        ],
    );
    f.write(&f.ours, "crates/pc-algo/src/v.rs", "struct V {\n    pub n: u32,\n}\n\nfn k() {}\n");
    f.commit_ours("our visibility");

    upstream(&f, "y.rs", "mod more;\n\npub struct A;\n\nimpl A {\n    fn f() {}\n}\n");
    upstream(&f, "y/more.rs", "use super::A;\n\nimpl A {\n    fn g() {}\n}\n\nfn h() {}\n");
    let sha = f.commit_upstream("split y.rs");
    let why = refusal(&f, split(&f, &sha));
    assert!(why.contains("crates/pc-algo/src/y.rs: `impl A` is in crates/algo/src/y.rs and crates/algo/src/y/more.rs"), "{why}");

    upstream(&f, "z.rs", "mod part;\n\nfn keep() {}\n");
    upstream(&f, "z/part.rs", "fn new_name() {}\n\nfn other() {}\n");
    let sha = f.commit_upstream("split z.rs, renaming old_name");
    let why = refusal(&f, split(&f, &sha));
    assert!(why.contains("crates/pc-algo/src/z.rs: `fn old_name` is in none of the files after the split"), "{why}");

    upstream(&f, "w.rs", "mod part;\n\nfn b() {\n    1;\n}\n");
    upstream(&f, "w/part.rs", "fn a() {}\n");
    upstream(&f, "o.rs", "fn o() {\n    2;\n}\n");
    let sha = f.commit_upstream("split w.rs, with fixes");
    let why = refusal(&f, split(&f, &sha));
    assert!(why.contains("crates/algo/src/w.rs: changes `fn b` beyond its visibility"), "{why}");
    assert!(why.contains("crates/algo/src/o.rs: changes `fn o` beyond its visibility"), "{why}");

    upstream(&f, "t.rs", "fn f() {}\n\n#[cfg(test)]\nmod tests;\n");
    upstream(&f, "t/tests.rs", "#[test]\nfn t() {}\n");
    let sha = f.commit_upstream("move t.rs tests to t/tests.rs");
    let why = refusal(&f, split(&f, &sha));
    assert!(why.contains("crates/algo/src/t/tests.rs: holds the body of an inline `mod tests` moved to its own file"), "{why}");

    upstream(&f, "v.rs", "mod p;\n\nfn k() {}\n");
    upstream(&f, "v/p.rs", "struct V {\n    pub(super) n: u32,\n}\n");
    let sha = f.commit_upstream("split v.rs");
    let why = refusal(&f, split(&f, &sha));
    assert!(why.contains("crates/pc-algo/src/v.rs: `struct V`: our `n:` has a visibility of its own"), "{why}");
    assert_eq!(f.read("docs/PORTS.md"), PORTS_INTRO);
}
