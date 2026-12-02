use std::path::{Path, PathBuf};

use super::super::test_support::{git, temp_dir};
use super::*;

/// An upstream clone (`upstream/photocraft`) and our repository (`ours`), with `crates/algo/`
/// and `crates/io/` mapped to `crates/pc-algo/` and `crates/pc-io/`, the clone's only commit as
/// the review cutoff and `photocraft_color::` shimmed to `li_color::`.
struct Fixture {
    dir: PathBuf,
    clone: PathBuf,
    ours: PathBuf,
}

const TIDY_UPSTREAM: &str = "use b::B;\nuse a::{x, y};\nuse photocraft_color::Rgb;\n\nfn f() -> u8 {\n    1\n}\n";
const TIDY_OURS: &str = "// Local Image\nuse a::{\n    x,\n    y,\n};\nuse b::B;\nuse li_color::Rgb;\n/* block\n   comment */\nfn f() -> u8 { 1 }\n";

impl Fixture {
    fn new(name: &str) -> Self {
        let dir = temp_dir(name);
        let (clone, ours) = (dir.join("upstream/photocraft"), dir.join("ours"));
        for repo in [&clone, &ours] {
            std::fs::create_dir_all(repo).unwrap();
            git(repo, &["init", "--quiet"]);
        }
        let upstream = [
            ("crates/algo/src/same.rs", "same\n"),
            ("crates/algo/src/changed.rs", "a\nb\nc\n"),
            ("crates/algo/src/small.rs", "x\ny\n"),
            ("crates/algo/src/ident.rs", "use photocraft_color::Rgb;\nfn f() {}\n"),
            ("crates/algo/src/tidy.rs", TIDY_UPSTREAM),
            ("crates/algo/src/real.rs", "fn f() -> u8 {\n    1\n}\n"),
            ("crates/algo/src/upstream_only.rs", "u\n"),
            ("crates/algo/tools/gen.py", "if x:\n    y()\nz()\n"),
            ("crates/io/src/only.rs", "o\n"),
        ];
        let rev = commit(&clone, &upstream);
        let paths = "[photocraft]\n[photocraft.map]\n\"crates/algo/\" = \"crates/pc-algo/\"\n\"crates/io/\" = \"crates/pc-io/\"\n";
        let ports = format!("| Upstream | Reviewed up to |\n|---|---|\n| PhotoCraft | `{rev}` |\n");
        let mine = [
            ("crates/pc-algo/src/same.rs", "same\n"),
            ("crates/pc-algo/src/changed.rs", "a\nB\nc\nd\n"),
            ("crates/pc-algo/src/small.rs", "x\nz\n"),
            ("crates/pc-algo/src/ident.rs", "use li_color::Rgb;\nfn f() {}\n"),
            ("crates/pc-algo/src/tidy.rs", TIDY_OURS),
            ("crates/pc-algo/src/real.rs", "fn f() -> u8 {\n    2\n}\n"),
            ("crates/pc-algo/src/ours_only.rs", "mine\n"),
            ("crates/pc-algo/tools/gen.py", "if x:\n    y()\n    z()\n"),
            ("docs/upstream-paths.toml", paths),
            ("docs/upstream-idents.toml", "[photocraft]\n\"photocraft_color::\" = \"li_color::\"\n"),
            ("docs/PORTS.md", &ports),
        ];
        commit(&ours, &mine);
        Fixture { dir, clone, ours }
    }

    fn list(&self, listing: DriftListing) -> String {
        upstream_drift(&self.ours, &self.dir.join("upstream"), Some("photocraft"), None, listing).unwrap()
    }
}

fn commit(repo: &Path, files: &[(&str, &str)]) -> String {
    for (path, text) in files {
        let path = repo.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "--quiet", "-m", "files"]);
    git(repo, &["rev-parse", "HEAD"])
}

#[test]
fn by_file_lists_the_lines_only_we_have_most_first() {
    assert_eq!(
        Fixture::new("drift-by-file").list(DriftListing::ByFile),
        "| Upstream | Our file | Lines only ours | Lines only upstream |\n|---|---|---|---|\n\
         | PhotoCraft | crates/pc-algo/src/tidy.rs | 9 | 6 |\n\
         | PhotoCraft | crates/pc-algo/src/changed.rs | 2 | 1 |\n\
         | PhotoCraft | crates/pc-algo/src/ident.rs | 1 | 1 |\n\
         | PhotoCraft | crates/pc-algo/src/real.rs | 1 | 1 |\n\
         | PhotoCraft | crates/pc-algo/src/small.rs | 1 | 1 |\n\
         | PhotoCraft | crates/pc-algo/tools/gen.py | 1 | 1 |\n"
    );
}

/// tidy.rs differs from the shimmed upstream in comments, whitespace, a trailing comma and `use`
/// order only; ident.rs equals it after the shim (nothing to restore); real.rs changes a value;
/// gen.py changes only indentation, which is not cosmetic in Python.
#[test]
fn cosmetic_lists_files_that_differ_only_in_layout() {
    assert_eq!(
        Fixture::new("drift-cosmetic").list(DriftListing::Cosmetic),
        "| Upstream | Our file | Upstream file |\n|---|---|---|\n| PhotoCraft | crates/pc-algo/src/tidy.rs | crates/algo/src/tidy.rs |\n"
    );
}

#[test]
fn shim_reports_identical_files_and_shared_lines_with_and_without_idents() {
    assert_eq!(
        Fixture::new("drift-shim").list(DriftListing::Shim),
        "| Upstream | Upstream dir | Ours | In both | Identical | Identical with shim | Shared lines | Shared lines with shim |\n\
         |---|---|---|---|---|---|---|---|\n\
         | PhotoCraft | crates/algo/ | crates/pc-algo/ | 7 | 1 | 2 | 10 | 12 |\n\
         | PhotoCraft | crates/io/ | crates/pc-io/ | 0 | 0 | 0 | 0 | 0 |\n"
    );
}

/// `same` only moves same.rs away from ours; `photocraft_color::` brings ident.rs closer.
#[test]
fn shim_names_the_ident_entries_that_bring_no_file_closer() {
    let f = Fixture::new("drift-shim-unhelpful");
    commit(&f.ours, &[("docs/upstream-idents.toml", "[photocraft]\n\"photocraft_color::\" = \"li_color::\"\n\"same\" = \"other\"\n")]);
    let listing = f.list(DriftListing::Shim);
    assert!(listing.ends_with("closer to ours than they move away; remove them:\n- [photocraft] `same`\n"), "{listing}");
}

#[test]
fn list_upstream_only_names_the_upstream_files_we_lack() {
    assert_eq!(
        Fixture::new("drift-upstream-only").list(DriftListing::UpstreamOnly),
        "| Upstream | Upstream file |\n|---|---|\n| PhotoCraft | crates/algo/src/upstream_only.rs |\n| PhotoCraft | crates/io/src/only.rs |\n"
    );
}

#[test]
fn listings_are_stable_and_write_nothing() {
    let f = Fixture::new("drift-stable");
    let heads = [git(&f.ours, &["rev-parse", "HEAD"]), git(&f.clone, &["rev-parse", "HEAD"])];
    for listing in [DriftListing::Summary, DriftListing::ByFile, DriftListing::Cosmetic, DriftListing::Shim, DriftListing::UpstreamOnly] {
        assert_eq!(f.list(listing), f.list(listing), "{listing:?}");
    }
    for (repo, head) in [&f.ours, &f.clone].into_iter().zip(heads) {
        assert_eq!(git(repo, &["status", "--porcelain", "--ignored"]), "");
        assert_eq!(git(repo, &["rev-parse", "HEAD"]), head);
    }
}

#[test]
fn listing_flags_exclude_each_other() {
    let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    assert_eq!(DriftListing::from_args(&args(&["--repo", "photocraft"])).unwrap(), DriftListing::Summary);
    assert_eq!(DriftListing::from_args(&args(&["--shim"])).unwrap(), DriftListing::Shim);
    assert!(DriftListing::from_args(&args(&["--by-file", "--cosmetic"])).is_err());
}

#[test]
fn cosmetic_key_keeps_code_that_only_looks_like_a_use() {
    assert_eq!(cosmetic_key(b"pub(crate) use a::B;\nlet user = 1;\n").0, vec![b"pub(crate)usea::B;".to_vec()]);
    assert_ne!(cosmetic_key(b"let s = \"a\";\n"), cosmetic_key(b"let s = \"b\";\n"));
}

#[test]
fn cosmetic_key_keeps_code_after_a_block_comment() {
    assert_ne!(cosmetic_key(b"/* c */ let x = 1;\n"), cosmetic_key(b"/* c */ let x = 2;\n"));
    assert_ne!(cosmetic_key(b"/* a\n b */ let x = 1;\n"), cosmetic_key(b"/* a\n b */ let x = 2;\n"));
}

#[test]
fn cosmetic_key_keeps_literals_whole() {
    assert_ne!(cosmetic_key(b"let s = \"a b\";\n"), cosmetic_key(b"let s = \"ab\";\n"));
    assert_ne!(cosmetic_key(b"f(\"a,)\");\n"), cosmetic_key(b"f(\"a)\");\n"));
    assert_ne!(cosmetic_key(b"let s = r#\"a // b\"#;\n"), cosmetic_key(b"let s = r#\"a\"#;\n"));
    assert_ne!(cosmetic_key(b"let c = ' ';\n"), cosmetic_key(b"let c = '';\n"));
    assert_eq!(cosmetic_key(b"fn f<'a>(x: &'a str) {}\n"), cosmetic_key(b"fn f<'a>(x:&'a str){}\n"));
}

#[test]
fn cosmetic_key_sorts_only_top_level_use_items() {
    assert_eq!(cosmetic_key(b"use b::B;\nuse a::A;\n"), cosmetic_key(b"use a::A;\nuse b::B;\n"));
    assert_ne!(cosmetic_key(b"use a::A;\nmod t {\n    use b::B;\n}\n"), cosmetic_key(b"use b::B;\nmod t {\n    use a::A;\n}\n"));
}

#[test]
fn cosmetic_key_keeps_attributes_on_their_use_items() {
    assert_ne!(cosmetic_key(b"#[cfg(test)]\nuse a::A;\nuse b::B;\n"), cosmetic_key(b"#[cfg(test)]\nuse b::B;\nuse a::A;\n"));
    assert_ne!(cosmetic_key(b"#[cfg(x)]\nuse a::A;\nfn f() {}\n"), cosmetic_key(b"use a::A;\n#[cfg(x)]\nfn f() {}\n"));
    assert_ne!(cosmetic_key(b"#[cfg(any(\n    a,\n    b\n))]\nuse a::A;\nuse b::B;\n"), cosmetic_key(b"#[cfg(any(a, b))]\nuse b::B;\nuse a::A;\n"));
    assert_eq!(cosmetic_key(b"#[cfg(test)]\nuse a::A;\nuse b::B;\n"), cosmetic_key(b"use b::B;\n#[cfg(test)]\nuse a::A;\n"));
}

#[test]
fn cosmetic_key_drops_a_trailing_comma_only_where_it_changes_nothing() {
    assert_ne!(cosmetic_key(b"let t = (x,);\n"), cosmetic_key(b"let t = (x);\n"));
    assert_eq!(cosmetic_key(b"f(\n    a,\n    b,\n);\n"), cosmetic_key(b"f(a, b);\n"));
    assert_eq!(cosmetic_key(b"let v = [\n    x,\n];\n"), cosmetic_key(b"let v = [x];\n"));
}
