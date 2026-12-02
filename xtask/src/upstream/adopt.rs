//! `cargo xtask adopt-move` and `adopt-split`: take an upstream commit that only moved files, or
//! one that split files into submodules, as a change of layout in our tree, so that later upstream
//! fixes find their files where they name them. Both refuse in doubt, and then write nothing.

mod items;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};

use self::items::{Item, Layout, carry_vis, layout, shape};
use super::git::{cat_blobs, git_out, is_ancestor, prefetch, raw_changes};
use super::pathmap::{PathMap, Route};
use super::port::{Change, Commit, Local, apply_three_way, checked_commit, commit_row, local_state, mapped_patch, with_commit_row};

/// `task` is `adopt-move` or `adopt-split`; `args` follow the task name.
pub fn run(task: &str, root: &Path, upstream_dir: &Path, args: &[String]) -> Result<()> {
    let usage = || anyhow!("usage: cargo xtask {task} <repo> <sha> [--upstream-dir DIR]");
    let [repo, sha, flags @ ..] = args else { return Err(usage()) };
    match flags {
        [] => {}
        [flag, _] if flag == "--upstream-dir" => {}
        _ => return Err(usage()),
    }
    if repo.starts_with('-') || sha.starts_with('-') {
        return Err(usage());
    }
    if task == "adopt-move" {
        let moved = adopt_move(root, repo, sha, upstream_dir)?;
        for line in &moved.lines {
            println!("{line}");
        }
        if !moved.said.is_empty() {
            eprintln!("{}", moved.said);
        }
        if !moved.unmerged.is_empty() {
            bail!("conflicts left in the tree:\n{}\nresolve them, commit, then run `cargo xtask port {repo} {sha} --record`", moved.unmerged);
        }
        println!("{}\nthe moves are staged and the docs/PORTS.md row is not", moved.row);
    } else {
        let (lines, row) = adopt_split(root, repo, sha, upstream_dir)?;
        for line in lines {
            println!("{line}");
        }
        println!("{row}\nthe split is staged and the docs/PORTS.md row is not; build and test the crates before committing");
    }
    Ok(())
}

/// What `adopt-move` did.
#[derive(Debug)]
struct Moved {
    /// `R <our old> -> <our new>` per move, then `M <upstream> -> <ours>` per declaration edit.
    lines: Vec<String>,
    /// The commit's PORTS.md row, written unless the edits left conflicts.
    row: String,
    /// What `git apply --3way` said, and the files it left with conflicts.
    said: String,
    unmerged: String,
}

/// `cargo xtask adopt-move <repo> <sha>`: replays a commit that only moved files unchanged, plus
/// the module declarations that go with the moves. Each of our files is moved with `git mv`,
/// keeping our changes; the declaration edits merge three-way as in `port`; the row is written to
/// docs/PORTS.md as in `port`. Refuses the whole commit if a file changed as it moved, if a moved
/// file of the upstream's is not ours or its new path is taken in our tree, or if the commit
/// changes anything else.
fn adopt_move(root: &Path, key: &str, rev: &str, upstream_dir: &Path) -> Result<Moved> {
    let commit = checked(root, key, rev, upstream_dir)?;
    let Commit { clone, sha, map, .. } = &commit;
    let moved_since = |at: &str| is_ancestor(clone, at, sha);
    let changes = raw_changes(clone, sha, None)?;
    let mut problems = Vec::new();
    // A file moved unchanged is a deletion and an addition of the same blob.
    let (mut deleted, mut added): (BTreeMap<&str, Vec<&str>>, BTreeMap<&str, Vec<&str>>) = Default::default();
    let mut edits = Vec::new();
    for (status, path, pre, post) in &changes {
        match status.as_str() {
            "D" => deleted.entry(pre.as_str()).or_default().push(path.as_str()),
            "A" => added.entry(post.as_str()).or_default().push(path.as_str()),
            "M" => edits.push((path, pre, post)),
            _ => problems.push(format!("{path}: status {status} is not a move")),
        }
    }
    let mut pairs = Vec::new();
    for (blob, olds) in &deleted {
        match (olds.as_slice(), added.get(blob).map(Vec::as_slice)) {
            ([old], Some([new])) => pairs.push((*old, *new)),
            (_, None) => problems.extend(olds.iter().map(|old| format!("{old}: deleted, or moved with changes"))),
            (_, Some(news)) => problems.push(format!("{}: the same content, so which moved where is not certain", [olds.as_slice(), news].concat().join(", "))),
        }
    }
    problems.extend(
        added.iter().filter(|(blob, _)| !deleted.contains_key(*blob)).flat_map(|(_, news)| news.iter().map(|new| format!("{new}: new, or moved with changes"))),
    );

    let mut moves = Vec::new();
    for (old, new) in pairs {
        match (definite(map, old, &moved_since)?, definite(map, new, &moved_since)?) {
            (Ok(None), Ok(None)) => {}
            (Ok(Some(from)), Ok(Some(to))) => {
                if local_state(root, &from, "")? == Local::Missing {
                    problems.push(format!("{old}: we have no {from}"));
                } else if root.join(&to).exists() {
                    problems.push(format!("{new}: we already have {to}"));
                } else {
                    moves.push((from, to));
                }
            }
            (Err(why), _) => problems.push(format!("{old}: {why}")),
            (_, Err(why)) => problems.push(format!("{new}: {why}")),
            _ => problems.push(format!("{old} -> {new}: the map skips one of the two paths")),
        }
    }
    let mut placed = Vec::new();
    for (path, pre, post) in edits {
        match definite(map, path, &moved_since)? {
            Ok(None) => {}
            Err(why) => problems.push(format!("{path}: {why}")),
            Ok(Some(ours)) if !path.ends_with(".rs") => {
                problems.push(format!("{path}: changed, but only Rust module declarations may change with a move ({ours})"))
            }
            Ok(Some(ours)) => {
                if local_state(root, &ours, "")? == Local::Missing {
                    problems.push(format!("{path}: we have no {ours}"));
                } else {
                    // Declaration edits go through the patch, not the ident shim.
                    let (pre, post) = (pre.clone(), post.clone());
                    placed.push(Change { status: 'M', from: path.clone(), ours, pre, post, contents_only: false, lineage: false, split: None });
                }
            }
        }
    }
    if problems.is_empty() && moves.is_empty() {
        problems.push("it moves no file of ours".to_string());
    }
    refuse(sha, &problems)?;

    let placed_refs: Vec<&Change> = placed.iter().collect();
    let patch = mapped_patch(clone, sha, &placed_refs)?;
    refuse(sha, &not_declarations(&String::from_utf8_lossy(&patch)))?;
    let ours: Vec<&str> = moves.iter().map(|(_, to)| to.as_str()).chain(placed.iter().map(|c| c.ours.as_str())).collect();
    let (row, recorded) = row(&commit, &ours)?;

    // The edits go first: a failed apply leaves nothing behind, and they touch none of the moved files.
    let said = if placed.is_empty() { String::new() } else { apply_three_way(root, clone, &placed_refs, patch)? };
    let unmerged = git_out(root, &["diff", "--name-only", "--diff-filter=U"])?;
    for (from, to) in &moves {
        if let Some(dir) = Path::new(to).parent() {
            std::fs::create_dir_all(root.join(dir)).with_context(|| format!("creating {}", dir.display()))?;
        }
        git_out(root, &["mv", from, to])?;
    }
    if unmerged.is_empty() {
        std::fs::write(root.join("docs/PORTS.md"), recorded).context("docs/PORTS.md")?;
    }
    let mut lines: Vec<String> = moves.iter().map(|(from, to)| format!("R {from} -> {to}")).collect();
    lines.extend(placed.iter().map(|c| format!("M {} -> {}", c.from, c.ours)));
    Ok(Moved { lines, row, said, unmerged })
}

/// One problem per file of the mapped `patch` whose changed lines are not all module declarations.
fn not_declarations(patch: &str) -> Vec<String> {
    let (mut file, mut in_hunk, mut found) = ("", false, BTreeMap::new());
    for line in patch.lines() {
        if line.starts_with("diff --git ") {
            in_hunk = false;
        } else if line.starts_with("@@") {
            in_hunk = true;
        } else if !in_hunk && let Some(ours) = line.strip_prefix("+++ b/") {
            file = ours;
        } else if in_hunk
            && let Some(changed) = line.strip_prefix(['+', '-'])
            && !declares(changed)
        {
            found.entry(file).or_insert_with(|| format!("{file}: changes `{}`, not only module declarations", changed.trim()));
        }
    }
    found.into_values().collect()
}

/// `item` without a leading `pub` or `pub(...)`; None when its `pub(` is not closed.
pub(super) fn without_visibility(item: &str) -> Option<&str> {
    match item.strip_prefix("pub(") {
        Some(rest) => rest.split_once(')').map(|(_, rest)| rest.trim_start()),
        None => Some(item.strip_prefix("pub ").map_or(item, str::trim_start)),
    }
}

/// Whether `line` only declares or imports a module, or is blank, an attribute or a comment.
fn declares(line: &str) -> bool {
    let Some(line) = without_visibility(line.trim()) else { return false };
    line.is_empty() || line.starts_with("#[") || line.starts_with("//") || ((line.starts_with("mod ") || line.starts_with("use ")) && line.ends_with(';'))
}

/// A Rust file and its top-level items.
struct Source {
    path: String,
    text: String,
    layout: Layout,
}

impl Source {
    fn new(path: &str, text: String) -> Result<Self> {
        let layout = layout(&text).map_err(|why| anyhow!("{path}: {why}"))?;
        Ok(Source { path: path.to_string(), text, layout })
    }

    /// The keys of its items, declarations (`use`, `mod x;`) aside.
    fn keys(&self) -> BTreeSet<&str> {
        self.layout.items.iter().filter(|i| !i.decl).map(|i| i.key.as_str()).collect()
    }

    fn decls(&self) -> impl Iterator<Item = &Item> {
        self.layout.items.iter().filter(|i| i.decl)
    }

    /// The texts of its items named `key`.
    fn texts(&self, key: &str) -> Vec<&str> {
        self.layout.items.iter().filter(|i| i.key == key).map(|i| &self.text[i.start..i.end]).collect()
    }
}

/// `cargo xtask adopt-split <repo> <sha>`: takes the commit's split of files into new files on our
/// copies, and returns what it did and the commit's PORTS.md row, which it writes. Each new file's
/// donor is the one changed file the commit took any of its items from. From our copy of a donor,
/// every top-level item the upstream had in it before the commit goes where the commit put it: to
/// a new file, in the upstream's order and under the new file's own header lines; or it stays.
/// Each takes the visibility changes the commit made to it and inside it. Items the upstream never
/// had stay. The module declarations the commit added to or removed from the files it changed are
/// added to or removed from ours. The visibility changes it made to declarations, and in changed
/// files that it does not cut, are taken too. Refuses the whole commit if it changes anything else
/// (a file that is not Rust, a file's header lines, or an item it adds, drops or edits beyond its
/// visibility), if a new file has no donor or two, if an item of ours would land in two files or
/// in none, if a visibility change has no single place in ours, if we have none of a new file's
/// items, if a new file's path is taken in our tree, or if we lack a file it cuts or changes a
/// visibility in.
fn adopt_split(root: &Path, key: &str, rev: &str, upstream_dir: &Path) -> Result<(Vec<String>, String)> {
    let commit = checked(root, key, rev, upstream_dir)?;
    let Commit { clone, sha, map, .. } = &commit;
    let moved_since = |at: &str| is_ancestor(clone, at, sha);
    let zero = |id: &str| id.bytes().all(|b| b == b'0');
    let changes = raw_changes(clone, sha, None)?;
    let ids: Vec<&str> = changes.iter().filter(|c| c.1.ends_with(".rs")).flat_map(|c| [c.2.as_str(), c.3.as_str()]).filter(|id| !zero(id)).collect();
    prefetch(clone, ids.iter().copied())?;
    let blobs = cat_blobs(clone, ids.into_iter())?;
    let source = |path: &str, id: &str| -> Result<Source> {
        let text = String::from_utf8(blobs.get(id).with_context(|| format!("no blob {id} for {path}"))?.clone())
            .with_context(|| format!("{path} at {id} is not UTF-8"))?;
        Source::new(path, text)
    };

    let (mut lines, mut problems, mut new_files, mut changed) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for (status, path, pre, post) in &changes {
        let ours = match definite(map, path, &moved_since)? {
            Ok(Some(ours)) => ours,
            Ok(None) => continue,
            Err(why) => {
                problems.push(format!("{path}: {why}"));
                continue;
            }
        };
        match status.as_str() {
            _ if !path.ends_with(".rs") => problems.push(format!("{path}: not a Rust file; adopt-split takes only splits of Rust files")),
            "A" if root.join(&ours).exists() => problems.push(format!("{path}: we already have {ours}")),
            "A" => new_files.push((ours, source(path, post)?)),
            "M" => changed.push((ours, source(path, pre)?, source(path, post)?)),
            _ => problems.push(format!("{path}: status {status}; adopt-split takes commits that only add and change Rust files")),
        }
    }
    if new_files.is_empty() {
        problems.push("it adds no Rust file".to_string());
    }

    // Each new file goes to the one changed file that lost an item the new file holds.
    let mut groups: Vec<Vec<(String, Source)>> = changed.iter().map(|_| Vec::new()).collect();
    for (ours, new) in new_files {
        let keys = new.keys();
        let donors: Vec<usize> = (0..changed.len())
            .filter(|&d| {
                let (_, before, after) = &changed[d];
                before.keys().difference(&after.keys()).any(|k| keys.contains(k))
            })
            .collect();
        match donors.as_slice() {
            [d] => groups[*d].push((ours, new)),
            [] => problems.push(no_donor(&new, &changed)),
            _ => problems.push(format!(
                "{}: its items come from {}",
                new.path,
                donors.iter().map(|&d| changed[d].1.path.as_str()).collect::<Vec<_>>().join(" and ")
            )),
        }
    }

    // Our files and their new text: each new file, then the file it was cut from.
    let mut writes = Vec::new();
    for ((ours, before, after), group) in changed.iter().zip(groups) {
        problems.extend(edits(before, after, &group)?);
        let (before_decls, after_decls): (BTreeSet<&str>, BTreeSet<&str>) =
            (before.decls().map(|i| i.key.as_str()).collect(), after.decls().map(|i| i.key.as_str()).collect());
        let added: Vec<&Item> = after.decls().filter(|i| !before_decls.contains(i.key.as_str())).collect();
        let removed: BTreeSet<&str> = before_decls.difference(&after_decls).copied().collect();
        // Whether the commit cuts this file or changes its module declarations.
        let reshaped = !(added.is_empty() && removed.is_empty() && group.is_empty());
        if local_state(root, ours, "")? == Local::Missing {
            // A file we lack can stay lacking only if the commit changes no visibility in it.
            let upstream = place_items(before, before, after, &group).and_then(|homes| carried(before, before, after, &group, &homes));
            if reshaped || upstream.map_or(true, |texts| touched(before, &texts)) {
                problems.push(format!("{}: we have no {ours}", after.path));
            }
            continue;
        }
        let text = std::fs::read_to_string(root.join(ours)).with_context(|| ours.clone())?;
        let mine = Source::new(ours, text)?;
        let my_keys: BTreeSet<&str> = mine.layout.items.iter().map(|i| i.key.as_str()).collect();
        let decls: Vec<&str> = added.iter().filter(|i| !my_keys.contains(i.key.as_str())).map(|i| &after.text[i.start..i.end]).collect();
        let placed = place_items(&mine, before, after, &group).and_then(|homes| Ok((carried(&mine, before, after, &group, &homes)?, homes)));
        match placed {
            Ok((texts, _)) if !reshaped && !touched(&mine, &texts) => {}
            Ok((texts, homes)) => {
                for (n, (path, new)) in group.iter().enumerate() {
                    writes.push((path.clone(), new_file(&mine, &texts, new, &homes, n + 1)));
                    lines.push(format!("A {path}: {} item(s) from {ours}", homes.iter().filter(|&&h| h == n + 1).count()));
                }
                let stay = mine.layout.items.iter().zip(&homes).zip(texts);
                let kept = stay.map(|((i, &h), text)| (h == 0 && !(i.decl && removed.contains(i.key.as_str()))).then_some(text)).collect::<Vec<_>>();
                writes.push((ours.clone(), rewrite(&mine, &kept, &decls)));
                lines.push(format!("M {ours}"));
            }
            Err(why) => problems.extend(why),
        }
    }
    refuse(sha, &problems)?;
    let (row, recorded) = row(&commit, &writes.iter().map(|(path, _)| path.as_str()).collect::<Vec<_>>())?;

    for (path, text) in &writes {
        if let Some(dir) = Path::new(path).parent() {
            std::fs::create_dir_all(root.join(dir)).with_context(|| format!("creating {}", dir.display()))?;
        }
        std::fs::write(root.join(path), text).with_context(|| path.clone())?;
    }
    let mut add = vec!["add", "--"];
    add.extend(writes.iter().map(|(path, _)| path.as_str()));
    git_out(root, &add)?;
    std::fs::write(root.join("docs/PORTS.md"), recorded).context("docs/PORTS.md")?;
    Ok((lines, row))
}

/// One problem per item the commit added, dropped or edited beyond its visibility on its way from
/// the upstream's donor `before` to `after` and the new files in `group`, and one if it changed
/// the donor's header lines: edits that adopt-split does not take.
fn edits(before: &Source, after: &Source, group: &[(String, Source)]) -> Result<Vec<String>> {
    let mut problems = Vec::new();
    if before.text[..before.layout.preamble] != after.text[..after.layout.preamble] {
        problems.push(format!("{}: changes its header lines", after.path));
    }
    // Per key: the shapes of its items before, after, and the first file holding it after.
    let mut shapes: BTreeMap<&str, (Vec<String>, Vec<String>, &str)> = BTreeMap::new();
    let now = std::iter::once(after).chain(group.iter().map(|(_, new)| new));
    for (was, src) in std::iter::once((true, before)).chain(now.map(|src| (false, src))) {
        for item in src.layout.items.iter().filter(|i| !i.decl) {
            let shape = shape(&src.text[item.start..item.end]).map_err(|why| anyhow!("{}: {why}", src.path))?;
            let entry = shapes.entry(&item.key).or_default();
            if was {
                entry.0.push(shape);
            } else {
                entry.1.push(shape);
                if entry.2.is_empty() {
                    entry.2 = &src.path;
                }
            }
        }
    }
    for (key, (mut had, mut has, at)) in shapes {
        had.sort();
        has.sort();
        if had == has {
            continue;
        }
        problems.push(match (had.is_empty(), has.is_empty()) {
            (true, _) => format!("{at}: adds `{key}`, which {} did not have", before.path),
            (_, true) => format!("{}: drops `{key}`", before.path),
            _ => format!("{}: changes `{key}` beyond its visibility", before.path),
        });
    }
    Ok(problems)
}

/// Why `new` has no donor among `changed`.
fn no_donor(new: &Source, changed: &[(String, Source, Source)]) -> String {
    let stem = Path::new(&new.path).file_stem().and_then(|s| s.to_str()).unwrap_or_default();
    let module = format!("mod {stem}");
    if changed.iter().any(|(_, before, after)| before.keys().contains(module.as_str()) && after.decls().any(|i| i.key == module)) {
        format!("{}: holds the body of an inline `{module}` moved to its own file, which adopt-split does not take", new.path)
    } else {
        format!("{}: none of its items left a file this commit changed", new.path)
    }
}

/// Where each item of `mine` goes: 0 stays in the donor, `n` goes to `group[n - 1]`. An item the
/// upstream had in the donor `before` the commit goes where the commit put it, which must be one
/// file; any other item stays. Each new file must receive an item.
fn place_items(mine: &Source, before: &Source, after: &Source, group: &[(String, Source)]) -> Result<Vec<usize>, Vec<String>> {
    let (had, kept) = (before.keys(), after.keys());
    let group_keys: Vec<BTreeSet<&str>> = group.iter().map(|(_, new)| new.keys()).collect();
    let mut problems = Vec::new();
    let mut homes = Vec::new();
    for item in &mine.layout.items {
        let key = item.key.as_str();
        if item.decl || !had.contains(key) {
            homes.push(0);
            continue;
        }
        let mut found: Vec<(usize, &str)> =
            group_keys.iter().enumerate().filter(|(_, keys)| keys.contains(key)).map(|(n, _)| (n + 1, group[n].1.path.as_str())).collect();
        if kept.contains(key) {
            found.insert(0, (0, after.path.as_str()));
        }
        match found.as_slice() {
            [(home, _)] => homes.push(*home),
            [] => problems.push(format!("{}: `{key}` is in none of the files after the split", mine.path)),
            _ => problems.push(format!("{}: `{key}` is in {}", mine.path, found.iter().map(|(_, path)| *path).collect::<Vec<_>>().join(" and "))),
        }
    }
    if problems.is_empty() {
        let empty = group.iter().enumerate().filter(|(n, _)| !homes.contains(&(n + 1)));
        problems.extend(empty.map(|(_, (_, new))| format!("{}: we have none of its items", new.path)));
    }
    if problems.is_empty() { Ok(homes) } else { Err(problems) }
}

/// The text of each item of `mine`, declarations too, with the visibility changes the commit made
/// to it and inside it on its way from the upstream's donor `before` to its home: `after` or a
/// file of `group`.
fn carried(mine: &Source, before: &Source, after: &Source, group: &[(String, Source)], homes: &[usize]) -> Result<Vec<String>, Vec<String>> {
    let mut problems = Vec::new();
    let mut texts = Vec::new();
    for (item, &home) in mine.layout.items.iter().zip(homes) {
        let ours = &mine.text[item.start..item.end];
        let to = if home == 0 { after } else { &group[home - 1].1 };
        let (was, now) = (before.texts(&item.key), to.texts(&item.key));
        let text = match (was.as_slice(), now.as_slice()) {
            ([was], [now]) => carry_vis(was, now, ours),
            _ if item.decl || was.is_empty() => Ok(ours.to_string()),
            // Several items of one name: taken only if the commit moved them as they were.
            (was, now) => {
                let (mut was, mut now) = (was.to_vec(), now.to_vec());
                was.sort_unstable();
                now.sort_unstable();
                if was == now { Ok(ours.to_string()) } else { Err("the upstream has several items of that name and does not move them unchanged".to_string()) }
            }
        };
        match text {
            Ok(text) => texts.push(text),
            Err(why) => problems.push(format!("{}: `{}`: {why}", mine.path, item.key)),
        }
    }
    if problems.is_empty() { Ok(texts) } else { Err(problems) }
}

/// Whether any of `texts` differs from the text of its item of `mine`.
fn touched(mine: &Source, texts: &[String]) -> bool {
    mine.layout.items.iter().zip(texts).any(|(item, text)| mine.text[item.start..item.end] != *text)
}

/// `mine` with each item's text from `kept`, without the items `kept` has none for, and with
/// `decls` after its last leading declaration that stays.
fn rewrite(mine: &Source, kept: &[Option<String>], decls: &[&str]) -> String {
    let (text, items) = (&mine.text, &mine.layout.items);
    let lead = items.iter().take_while(|i| i.decl).count();
    let last_decl = items[..lead].iter().zip(kept).rev().find(|(_, kept)| kept.is_some()).map(|(i, _)| i.end);
    let at = last_decl.unwrap_or(mine.layout.preamble);
    let mut edits: Vec<(usize, usize, &str)> = Vec::new();
    let insert = (!decls.is_empty()).then(|| {
        let decls = decls.join("\n");
        match (last_decl, at) {
            (Some(_), _) => format!("\n{decls}"),
            // A file of items alone, whose first item stays; a cut one leaves its gap to the next.
            (None, 0) if lead == 0 && kept.first().is_some_and(Option::is_some) => format!("{decls}\n\n"),
            (None, 0) => decls,
            (None, _) => format!("\n\n{decls}"),
        }
    });
    if let Some(insert) = &insert {
        edits.push((at, at, insert));
    }
    for (n, (item, kept)) in items.iter().zip(kept).enumerate() {
        match kept {
            // A cut item takes the gap before it, so the gap before the next item stays.
            None => edits.push((if n == 0 { mine.layout.preamble } else { items[n - 1].end }, item.end, "")),
            Some(new) => edits.push((item.start, item.end, new)),
        }
    }
    edits.sort_by_key(|&(start, end, _)| (start, end));
    let (mut out, mut pos) = (String::new(), 0);
    for (start, end, with) in edits {
        out.push_str(&text[pos..start]);
        out.push_str(with);
        pos = end;
    }
    out.push_str(&text[pos..]);
    format!("{}\n", out.trim_end())
}

/// The new file `new` on our side: its header and declarations as the upstream wrote them, and in
/// place of each of its items, the `texts` of ours that go `home`.
fn new_file(mine: &Source, texts: &[String], new: &Source, homes: &[usize], home: usize) -> String {
    let mut out = new.text[..new.layout.preamble].to_string();
    let mut last_decl = None;
    let mut taken = BTreeSet::new();
    for item in &new.layout.items {
        let pieces: Vec<String> = if item.decl {
            vec![new.text[item.start..item.end].to_string()]
        } else if taken.insert(item.key.as_str()) {
            let ours = mine.layout.items.iter().zip(homes).zip(texts);
            ours.filter(|((it, h), _)| **h == home && it.key == item.key).map(|(_, text)| text.clone()).collect()
        } else {
            Vec::new()
        };
        for piece in pieces {
            let sep = match last_decl {
                None if out.is_empty() => "",
                Some(true) if item.decl => "\n",
                _ => "\n\n",
            };
            out.push_str(sep);
            out.push_str(&piece);
            last_decl = Some(item.decl);
        }
    }
    out.push('\n');
    out
}

/// The commit's PORTS.md row naming `ours`, and docs/PORTS.md with it.
fn row(commit: &Commit, ours: &[&str]) -> Result<(String, String)> {
    let subject = git_out(&commit.clone, &["show", "-s", "--no-show-signature", "--format=%s", &commit.sha])?;
    let row = commit_row(commit.upstream, &commit.sha, &subject, ours);
    let recorded = with_commit_row(&commit.ports, &row, &commit.sha)?;
    Ok((row, recorded))
}

/// Where the map puts `path`: our path, `None` for a skipped path, or why it is refused. A place
/// found only by following renames and a feature we never took are refused: adopting either would
/// be a guess.
fn definite(map: &PathMap, path: &str, moved_since: &dyn Fn(&str) -> Result<bool>) -> Result<Result<Option<String>, String>> {
    Ok(match map.route(path, moved_since)? {
        Route::To(ours) => Ok(Some(ours)),
        Route::Skip => Ok(None),
        Route::Refuse(why) => Err(why),
        Route::Lineage(ours) => Err(format!("placed at {ours} only by following upstream renames; port it with `cargo xtask port`")),
        Route::NotTaken(why) => Err(format!("part of a feature we never took ({why})")),
    })
}

/// [`checked_commit`], with a refusal as an error.
fn checked(root: &Path, key: &str, rev: &str, upstream_dir: &Path) -> Result<Commit> {
    checked_commit(root, key, rev, upstream_dir)?.map_err(|why| anyhow!("refused: {why}"))
}

/// An error listing `problems`, if there are any.
fn refuse(sha: &str, problems: &[String]) -> Result<()> {
    if problems.is_empty() { Ok(()) } else { bail!("refused: {sha} cannot be adopted:\n  {}", problems.join("\n  ")) }
}
