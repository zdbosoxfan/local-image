//! The Cargo manifest gate: sorts an upstream change to the root Cargo.toml into dropped (it
//! concerns no crate or dependency of ours) or needs help, with one reason per change. It only
//! reads manifests: Cargo.toml and Cargo.lock change by hand, never through a port.

use std::collections::BTreeSet;
use std::path::Path;

use anyhow::{Context, Result};
use toml::{Table, Value};

use super::git::{cat_blobs, is_null_oid, prefetch, tree_blobs};
use super::pathmap::{PathMap, Route};

/// The workspace manifest. Member manifests are mapped and merge like any other file.
pub(crate) const ROOT_MANIFEST: &str = "Cargo.toml";

/// Why the root manifest change of `sha` (blob `pre` to blob `post` in `clone`) needs a person;
/// empty when the file can be dropped and the rest of the commit ported.
pub(super) fn needs_help(
    root: &Path,
    clone: &Path,
    sha: &str,
    (pre, post): (&str, &str),
    map: &PathMap,
    moved_since: &dyn Fn(&str) -> Result<bool>,
) -> Result<Vec<String>> {
    let blobs = [pre, post].into_iter().filter(|id| !is_null_oid(id));
    prefetch(clone, blobs.clone())?;
    let texts = cat_blobs(clone, blobs)?;
    let text = |id: &str| texts.get(id).map(|t| String::from_utf8_lossy(t).into_owned()).unwrap_or_default();
    let ours = std::fs::read_to_string(root.join(ROOT_MANIFEST)).context(ROOT_MANIFEST)?;
    let Sorted { mut help, added } = classify(&text(pre), &text(post), &ours)?;
    if !added.is_empty() {
        let used = dependencies_of_ours(clone, sha, map, moved_since, &mut help)?;
        let new = added.iter().filter(|name| used.contains(*name));
        help.extend(new.map(|name| format!("new dependency {name} (never added automatically: add it by hand, then run cargo deny check)")));
    }
    Ok(help)
}

/// A root manifest change, sorted.
#[derive(Debug, Default)]
struct Sorted {
    /// Why it needs a person, one line per change.
    help: Vec<String>,
    /// Workspace dependencies upstream adds that ours lacks; they need a person only when a crate
    /// of ours uses them.
    added: Vec<String>,
}

/// Compares the upstream manifest before and after the commit, and with ours. The workspace
/// version and member list are upstream's own; a dependency change is kept from a person only
/// when ours already does what upstream now asks.
fn classify(before: &str, after: &str, ours: &str) -> Result<Sorted> {
    let mut sorted = Sorted::default();
    let (before, after) = match (before.parse::<Table>(), after.parse::<Table>()) {
        (Ok(before), Ok(after)) => (before, after),
        (Err(e), _) | (_, Err(e)) => {
            sorted.help.push(format!("the upstream manifest does not parse: {}", e.message()));
            return Ok(sorted);
        }
    };
    let ours: Table = ours.parse().context("our Cargo.toml")?;
    for key in changed(Some(&before), Some(&after)).into_iter().filter(|&k| k != "workspace") {
        sorted.help.push(unsorted(key));
    }
    let (before, after, ours) = (sub(Some(&before), "workspace"), sub(Some(&after), "workspace"), sub(Some(&ours), "workspace"));
    for key in changed(before, after) {
        match key {
            "members" | "default-members" | "exclude" => {}
            "package" => {
                let package = changed(sub(before, key), sub(after, key));
                sorted.help.extend(package.into_iter().filter(|&k| k != "version").map(|k| unsorted(&format!("workspace.package.{k}"))));
            }
            "dependencies" => dependencies(sub(before, key), sub(after, key), sub(ours, key), &mut sorted),
            other => sorted.help.push(unsorted(&format!("workspace.{other}"))),
        }
    }
    Ok(sorted)
}

fn unsorted(key: &str) -> String {
    format!("changes {key}, which the manifest gate does not sort")
}

fn sub<'a>(table: Option<&'a Table>, key: &str) -> Option<&'a Table> {
    table?.get(key)?.as_table()
}

/// The keys whose values differ between `before` and `after`, a missing table counting as empty.
fn changed<'a>(before: Option<&'a Table>, after: Option<&'a Table>) -> BTreeSet<&'a str> {
    let value = |table: Option<&'a Table>, key: &str| table.and_then(|t| t.get(key));
    let keys = before.into_iter().chain(after).flat_map(|t| t.keys().map(String::as_str));
    keys.filter(|&k| value(before, k) != value(after, k)).collect()
}

/// Sorts the `[workspace.dependencies]` entries the commit changes. One upstream removes needs
/// nothing of ours.
fn dependencies(before: Option<&Table>, after: Option<&Table>, ours: Option<&Table>, sorted: &mut Sorted) {
    let entry = |table: Option<&Table>, name: &str| table.and_then(|t| t.get(name)).map(fields);
    for name in changed(before, after) {
        let Some(asked) = entry(after, name) else { continue };
        let Some(have) = entry(ours, name) else {
            sorted.added.push(name.to_string());
            continue;
        };
        let was = entry(before, name).unwrap_or_default();
        for field in changed(Some(&was), Some(&asked)) {
            let (asked, have) = (asked.get(field), have.get(field));
            if meets(field, asked, have) {
                continue;
            }
            sorted.help.push(match (field, was.get(field)) {
                ("version", Some(was)) => format!("dependency bump {name} {} -> {} (ours: {})", shown(Some(was)), shown(asked), shown(have)),
                _ => format!("dependency {name}: upstream sets {field} = {}, ours {}", shown(asked), shown(have)),
            });
        }
    }
}

/// A dependency entry as a table: `name = "1"` is `name = { version = "1" }`.
fn fields(entry: &Value) -> Table {
    match entry {
        Value::Table(table) => table.clone(),
        other => Table::from_iter([("version".to_string(), other.clone())]),
    }
}

/// Whether our value of a dependency's `field` already does what upstream's now asks: a version
/// requirement that accepts no version upstream's refuses, every feature upstream turns on, or
/// otherwise the same value.
fn meets(field: &str, asked: Option<&Value>, have: Option<&Value>) -> bool {
    match (field, asked, have) {
        ("version", Some(Value::String(asked)), Some(Value::String(have))) => within(have, asked),
        ("features", _, _) => {
            let list = |v: Option<&Value>| v.and_then(Value::as_array).cloned().unwrap_or_default();
            let have = list(have);
            list(asked).iter().all(|f| have.contains(f))
        }
        _ => asked == have,
    }
}

fn shown(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
        None => "unset".to_string(),
    }
}

/// Whether every version `ours` accepts, `upstream` accepts too. Caret requirements (`1.2`,
/// `^0.3.1`) are compared by range; any other pair must be spelt alike.
fn within(ours: &str, upstream: &str) -> bool {
    match (caret_range(ours), caret_range(upstream)) {
        (Some((low, high)), Some((up_low, up_high))) => low >= up_low && high <= up_high,
        _ => ours.trim() == upstream.trim(),
    }
}

/// The versions a caret requirement of one to three numbers accepts, as [lowest, first refused).
fn caret_range(req: &str) -> Option<([u64; 3], [u64; 3])> {
    let req = req.trim();
    let req = req.strip_prefix('^').unwrap_or(req);
    let parts: Vec<u64> = req.split('.').map(|p| p.parse().ok().filter(|_| p.bytes().all(|b| b.is_ascii_digit()))).collect::<Option<_>>()?;
    if parts.len() > 3 {
        return None;
    }
    let mut low = [0; 3];
    low[..parts.len()].copy_from_slice(&parts);
    // Cargo's caret: the first non-zero number given may not change; all zeros pin the last one.
    let fixed = parts.iter().position(|&p| p != 0).unwrap_or(parts.len() - 1);
    let mut high = [0; 3];
    high[..fixed].copy_from_slice(&low[..fixed]);
    high[fixed] = low[fixed].checked_add(1)?;
    Some((low, high))
}

/// Every dependency name used by an upstream member manifest at `sha` that the map places in our
/// tree, in any dependency table. A member manifest that does not parse is a reason in `help`.
fn dependencies_of_ours(
    clone: &Path,
    sha: &str,
    map: &PathMap,
    moved_since: &dyn Fn(&str) -> Result<bool>,
    help: &mut Vec<String>,
) -> Result<BTreeSet<String>> {
    let mut members = Vec::new();
    for (path, id) in tree_blobs(clone, sha, "")? {
        if path.ends_with("/Cargo.toml") && matches!(map.route(&path, moved_since)?, Route::To(_) | Route::Lineage(_)) {
            members.push((path, id));
        }
    }
    let ids = || members.iter().map(|(_, id)| id.as_str());
    prefetch(clone, ids())?;
    let texts = cat_blobs(clone, ids())?;
    let mut names = BTreeSet::new();
    for (path, id) in &members {
        let text = texts.get(id).map(|t| String::from_utf8_lossy(t)).unwrap_or_default();
        let manifest: Table = match text.parse() {
            Ok(manifest) => manifest,
            Err(e) => {
                help.push(format!("the member manifest {path} does not parse: {}", e.message()));
                continue;
            }
        };
        let targets = manifest.get("target").and_then(Value::as_table).into_iter().flat_map(|t| t.values().filter_map(Value::as_table));
        for table in std::iter::once(&manifest).chain(targets) {
            for kind in ["dependencies", "dev-dependencies", "build-dependencies"] {
                names.extend(table.get(kind).and_then(Value::as_table).into_iter().flat_map(|deps| deps.keys().cloned()));
            }
        }
    }
    Ok(names)
}

#[cfg(test)]
mod tests;
