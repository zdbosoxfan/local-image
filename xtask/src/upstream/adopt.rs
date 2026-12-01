//! `cargo xtask adopt-move` (and `adopt-split`, not implemented yet): take an upstream commit that
//! only moved files as a change of layout in our tree, so that later upstream fixes find their
//! files where they name them. It refuses in doubt, and then writes nothing.

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};

use super::git::{git_out, is_ancestor, raw_changes};
use super::pathmap::Route;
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
            bail!("conflicts left in the tree:\n{}\nresolve them, then run `cargo xtask port {repo} {sha} --record`", moved.unmerged);
        }
        println!("{}\nthe moves are staged and the docs/PORTS.md row is not", moved.row);
    } else {
        bail!("`cargo xtask {task}` is not implemented yet");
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
    let Commit { upstream, clone, sha, ports, map } = checked(root, key, rev, upstream_dir)?;
    let moved_since = |at: &str| is_ancestor(&clone, at, &sha);
    let changes = raw_changes(&clone, &sha, None)?;
    let mut problems = Vec::new();
    // A file moved unchanged is a deletion and an addition of the same blob.
    let (mut deleted, mut added): (BTreeMap<&str, Vec<&str>>, BTreeMap<&str, Vec<&str>>) = Default::default();
    let mut edits = Vec::new();
    for (status, path, pre, post) in &changes {
        match status.as_str() {
            "D" => deleted.entry(pre.as_str()).or_default().push(path.as_str()),
            "A" => added.entry(post.as_str()).or_default().push(path.as_str()),
            "M" => edits.push((path, pre)),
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

    let (mut moves, mut dropped) = (Vec::new(), Vec::new());
    for (old, new) in pairs {
        dropped.extend([old.to_string(), new.to_string()]);
        match (map.route(old, &moved_since)?, map.route(new, &moved_since)?) {
            (Route::Skip, Route::Skip) => {}
            (Route::To(from), Route::To(to)) => {
                if local_state(root, &from, "")? == Local::Missing {
                    problems.push(format!("{old}: we have no {from}"));
                } else if root.join(&to).exists() {
                    problems.push(format!("{new}: we already have {to}"));
                } else {
                    moves.push((from, to));
                }
            }
            (Route::Refuse(why), _) => problems.push(format!("{old}: {why}")),
            (_, Route::Refuse(why)) => problems.push(format!("{new}: {why}")),
            _ => problems.push(format!("{old} -> {new}: the map skips one of the two paths")),
        }
    }
    let mut placed = Vec::new();
    for (path, pre) in edits {
        match map.route(path, &moved_since)? {
            Route::Skip => dropped.push(path.clone()),
            Route::Refuse(why) => problems.push(format!("{path}: {why}")),
            Route::To(ours) if !path.ends_with(".rs") => {
                problems.push(format!("{path}: changed, but only Rust module declarations may change with a move ({ours})"))
            }
            Route::To(ours) => {
                if local_state(root, &ours, "")? == Local::Missing {
                    problems.push(format!("{path}: we have no {ours}"));
                } else {
                    placed.push(Change { status: 'M', from: path.clone(), ours, pre: pre.clone() });
                }
            }
        }
    }
    if problems.is_empty() && moves.is_empty() {
        problems.push("it moves no file of ours".to_string());
    }
    refuse(&sha, &problems)?;

    let patch = mapped_patch(&clone, &sha, &placed, &dropped)?;
    refuse(&sha, &not_declarations(&String::from_utf8_lossy(&patch)))?;
    let subject = git_out(&clone, &["show", "-s", "--no-show-signature", "--format=%s", &sha])?;
    let ours: Vec<&str> = moves.iter().map(|(_, to)| to.as_str()).chain(placed.iter().map(|c| c.ours.as_str())).collect();
    let row = commit_row(upstream, &sha, &subject, &ours);
    let recorded = with_commit_row(&ports, &row, &sha)?;

    // The edits go first: a failed apply leaves nothing behind, and they touch none of the moved files.
    let (said, unmerged) = if placed.is_empty() { Default::default() } else { apply_three_way(root, &clone, &placed, patch)? };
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

/// Whether `line` only declares or imports a module, or is blank, an attribute or a comment.
fn declares(line: &str) -> bool {
    let line = line.trim();
    let line = match line.strip_prefix("pub(") {
        Some(rest) => match rest.split_once(')') {
            Some((_, rest)) => rest.trim_start(),
            None => return false,
        },
        None => line.strip_prefix("pub ").unwrap_or(line),
    };
    line.is_empty() || line.starts_with("#[") || line.starts_with("//") || ((line.starts_with("mod ") || line.starts_with("use ")) && line.ends_with(';'))
}

/// [`checked_commit`], with a refusal as an error.
fn checked(root: &Path, key: &str, rev: &str, upstream_dir: &Path) -> Result<Commit> {
    checked_commit(root, key, rev, upstream_dir)?.map_err(|why| anyhow!("refused: {why}"))
}

/// An error listing `problems`, if there are any.
fn refuse(sha: &str, problems: &[String]) -> Result<()> {
    if problems.is_empty() { Ok(()) } else { bail!("refused: {sha} cannot be adopted:\n  {}", problems.join("\n  ")) }
}
