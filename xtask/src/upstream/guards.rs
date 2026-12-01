//! `cargo xtask upstream-guards`: every customization of upstream code listed in
//! docs/upstream/local-changes.toml names files that exist and tests its package has. It reads
//! git's file list and the sources as text and builds nothing.

use std::collections::hash_map::Entry;
use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use super::git::git_out;
use super::is_test;

const REGISTER: &str = "docs/upstream/local-changes.toml";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Register {
    change: Vec<Change>,
}

/// A deliberate difference from upstream code, the files of ours that hold it and the tests
/// (`<package>::<test fn>`) that fail if a port drops it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    id: String,
    files: Vec<String>,
    tests: Vec<String>,
    why: String,
}

pub fn run(root: &Path, args: &[String]) -> Result<()> {
    if let Some(arg) = args.first() {
        bail!("`cargo xtask upstream-guards` takes no arguments, got `{arg}`");
    }
    let text = std::fs::read_to_string(root.join(REGISTER)).context(REGISTER)?;
    let (changes, problems) = audit(root, &text)?;
    if problems.is_empty() {
        println!("{REGISTER}: {changes} customizations, every file and guard test found");
        return Ok(());
    }
    for p in &problems {
        println!("! {p}");
    }
    bail!("{REGISTER}: {} problem(s)", problems.len())
}

/// What a port that changes our `files` must answer for.
pub(super) struct Touched {
    /// The packages that hold the files, and those of the guard tests of every customization in
    /// them.
    pub(super) packages: BTreeSet<String>,
    /// Registered files among them that hold only tests, which a port must not change.
    pub(super) guard_tests: Vec<String>,
}

/// `failed`, `<package>::<test>`, is the test an earlier port of the same commit failed; its
/// package, when it is one of ours, is tested again even if the files are elsewhere.
pub(super) fn touched(root: &Path, files: &[&str], failed: Option<&str>) -> Result<Touched> {
    let register: Register = toml::from_str(&std::fs::read_to_string(root.join(REGISTER)).context(REGISTER)?).context(REGISTER)?;
    let tree = Tree::read(root)?;
    let mut packages: BTreeSet<String> = files.iter().filter_map(|f| tree.package_of(f)).collect();
    packages.extend(failed.and_then(|t| t.split_once("::")).map(|(package, _)| package).filter(|p| tree.packages.contains_key(*p)).map(str::to_string));
    let mut guard_tests = Vec::new();
    for c in register.change.iter().filter(|c| c.files.iter().any(|f| files.contains(&f.as_str()))) {
        packages.extend(c.tests.iter().filter_map(|t| t.split_once("::")).map(|(package, _)| package.to_string()));
        guard_tests.extend(c.files.iter().filter(|f| files.contains(&f.as_str()) && is_test(f)).cloned());
    }
    guard_tests.sort_unstable();
    guard_tests.dedup();
    Ok(Touched { packages, guard_tests })
}

/// The number of registered changes and one line per missing file, missing test or malformed
/// entry.
fn audit(root: &Path, text: &str) -> Result<(usize, Vec<String>)> {
    let register: Register = toml::from_str(text).context(REGISTER)?;
    let tree = Tree::read(root)?;
    let mut tests_of: HashMap<&str, BTreeSet<String>> = HashMap::new();
    let mut ids = BTreeSet::new();
    let mut out = Vec::new();
    for c in &register.change {
        let id = &c.id;
        if id.is_empty() || !ids.insert(id.as_str()) {
            out.push(format!("`{id}`: ids must be unique and not empty"));
        }
        if c.why.trim().is_empty() {
            out.push(format!("{id}: `why` is empty"));
        }
        if c.files.is_empty() || c.tests.is_empty() {
            out.push(format!("{id}: needs at least one file and one test"));
        }
        for f in c.files.iter().filter(|f| !tree.files.contains(f.as_str())) {
            out.push(format!("{id}: {f} is not a tracked file"));
        }
        for t in &c.tests {
            let Some((package, name)) = t.split_once("::").filter(|(p, n)| !p.is_empty() && is_ident(n)) else {
                out.push(format!("{id}: `{t}` is not <package>::<test fn>"));
                continue;
            };
            let Some(dir) = tree.packages.get(package) else {
                out.push(format!("{id}: no package `{package}`"));
                continue;
            };
            let names = match tests_of.entry(package) {
                Entry::Occupied(e) => e.into_mut(),
                Entry::Vacant(e) => e.insert(tree.test_fns(root, dir)?),
            };
            if !names.contains(name) {
                out.push(format!("{id}: {package} ({dir}) has no #[test] fn {name}"));
            }
        }
    }
    Ok((register.change.len(), out))
}

/// Our tracked files and where each package lives.
struct Tree {
    files: BTreeSet<String>,
    /// Package name -> its directory ("" for the root manifest).
    packages: HashMap<String, String>,
}

impl Tree {
    fn read(root: &Path) -> Result<Tree> {
        let listed = git_out(root, &["ls-files", "-z"])?;
        let files: BTreeSet<String> = listed.split('\0').filter(|f| !f.is_empty()).map(str::to_string).collect();
        let mut packages = HashMap::new();
        for manifest in files.iter().filter(|f| *f == "Cargo.toml" || f.ends_with("/Cargo.toml")) {
            let text = std::fs::read_to_string(root.join(manifest)).with_context(|| manifest.clone())?;
            let table: toml::Table = toml::from_str(&text).with_context(|| manifest.clone())?;
            if let Some(name) = table.get("package").and_then(|p| p.get("name")).and_then(toml::Value::as_str) {
                let dir = manifest.strip_suffix("Cargo.toml").unwrap_or_default().trim_end_matches('/');
                packages.insert(name.to_string(), dir.to_string());
            }
        }
        Ok(Tree { files, packages })
    }

    /// The package whose directory holds `path` most closely.
    fn package_of(&self, path: &str) -> Option<String> {
        let holds = |dir: &str| dir.is_empty() || path.strip_prefix(dir).is_some_and(|rest| rest.starts_with('/'));
        self.packages.iter().filter(|(_, dir)| holds(dir)).max_by_key(|(_, dir)| dir.len()).map(|(name, _)| name.clone())
    }

    /// The `#[test]` fns in the Rust files of the package at `dir`, leaving out packages nested
    /// below it (fuzz targets).
    fn test_fns(&self, root: &Path, dir: &str) -> Result<BTreeSet<String>> {
        let under = |d: &str| if d.is_empty() { String::new() } else { format!("{d}/") };
        let prefix = under(dir);
        let nested: Vec<String> = self.packages.values().filter(|d| d.len() > dir.len()).map(|d| under(d)).filter(|d| d.starts_with(&prefix)).collect();
        let mut names = BTreeSet::new();
        for f in self.files.iter().filter(|f| f.ends_with(".rs") && f.starts_with(&prefix) && !nested.iter().any(|n| f.starts_with(n))) {
            let text = std::fs::read_to_string(root.join(f)).with_context(|| f.clone())?;
            names.extend(test_fns(&text));
        }
        Ok(names)
    }
}

/// Names of the fns marked `#[test]` (or `#[<runtime>::test]`), allowing other attributes and
/// comments between the mark and the fn.
fn test_fns(text: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut marked = false;
    for line in text.lines().map(str::trim) {
        if let Some(attr) = line.strip_prefix("#[") {
            let path = attr.split(['(', ']']).next().unwrap_or_default();
            marked |= path == "test" || path.ends_with("::test");
        } else if marked && !line.is_empty() && !line.starts_with("//") {
            if let Some((_, rest)) = line.split_once("fn ") {
                names.push(rest.split(|c: char| !(c.is_alphanumeric() || c == '_')).next().unwrap_or_default().to_string());
            }
            marked = false;
        }
    }
    names
}

fn is_ident(s: &str) -> bool {
    s.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

#[cfg(test)]
mod tests {
    use super::super::test_support::{git, temp_dir};
    use super::*;

    fn write(root: &Path, path: &str, text: &str) {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn entry(id: &str, files: &str, tests: &str) -> String {
        format!("[[change]]\nid = \"{id}\"\nfiles = [{files}]\ntests = [{tests}]\nwhy = \"kept on purpose\"\n")
    }

    #[test]
    fn a_register_entry_naming_a_missing_test_or_file_fails() -> Result<()> {
        let dir = temp_dir("upstream-guards");
        write(&dir, "Cargo.toml", "[workspace]\nmembers = [\"crates/demo\"]\n");
        write(&dir, "crates/demo/Cargo.toml", "[package]\nname = \"demo\"\n");
        write(
            &dir,
            "crates/demo/src/lib.rs",
            "pub fn helper() {}\n\n#[cfg(test)]\nmod tests {\n    /// Keeps it.\n    #[test]\n    #[ignore = \"slow\"]\n    fn kept() {}\n\n    #[tokio::test(flavor = \"multi_thread\")]\n    async fn kept_async() {}\n}\n",
        );
        write(&dir, "crates/demo/fuzz/Cargo.toml", "[package]\nname = \"demo-fuzz\"\n");
        write(&dir, "crates/demo/fuzz/src/lib.rs", "#[test]\nfn fuzzed() {}\n");
        write(&dir, "crates/demo/src/untracked.rs", "#[test]\nfn untracked() {}\n");
        git(&dir, &["init", "--quiet"]);
        git(&dir, &["add", "Cargo.toml", "crates/demo/Cargo.toml", "crates/demo/src/lib.rs", "crates/demo/fuzz"]);

        let good = entry("kept", "\"crates/demo/src/lib.rs\"", "\"demo::kept\", \"demo::kept_async\", \"demo-fuzz::fuzzed\"");
        write(&dir, REGISTER, &good);
        let passes = run(&dir, &[]);
        let bad = [
            good.clone(),
            entry("missing-file", "\"crates/demo/src/gone.rs\", \"crates/demo/src/untracked.rs\"", "\"demo::kept\""),
            entry("missing-test", "\"crates/demo/src/lib.rs\"", "\"demo::gone\", \"demo::helper\", \"demo::fuzzed\", \"demo::untracked\""),
            entry("malformed", "", "\"kept\", \"other::kept\""),
            entry("kept", "\"crates/demo/src/lib.rs\"", "\"demo::kept\""),
        ]
        .concat();
        write(&dir, REGISTER, &bad);
        let fails = run(&dir, &[]);
        let found = audit(&dir, &bad);
        std::fs::remove_dir_all(&dir)?;

        passes?;
        assert!(format!("{:#}", fails.expect_err("a broken register fails")).contains("10 problem(s)"));
        let (changes, found) = found?;
        assert_eq!(changes, 5);
        assert_eq!(
            found,
            [
                "missing-file: crates/demo/src/gone.rs is not a tracked file",
                "missing-file: crates/demo/src/untracked.rs is not a tracked file",
                "missing-test: demo (crates/demo) has no #[test] fn gone",
                "missing-test: demo (crates/demo) has no #[test] fn helper",
                "missing-test: demo (crates/demo) has no #[test] fn fuzzed",
                "missing-test: demo (crates/demo) has no #[test] fn untracked",
                "malformed: needs at least one file and one test",
                "malformed: `kept` is not <package>::<test fn>",
                "malformed: no package `other`",
                "`kept`: ids must be unique and not empty",
            ]
        );
        Ok(())
    }

    #[test]
    fn committed_register_names_existing_files_and_tests() -> Result<()> {
        let root = crate::root();
        let (changes, found) = audit(&root, &std::fs::read_to_string(root.join(REGISTER))?)?;
        assert!(changes > 0);
        assert_eq!(found, Vec::<String>::new());
        Ok(())
    }
}
