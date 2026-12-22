//! Bounded folder walks, ported from upstream LightCraft 790a341 (issue #374; MIT OR Apache-2.0).
//! Import and preset folder expansion ([`crate::import::expand`],
//! [`crate::presets::expand_preset_paths`]) go through [`files_in`], which stops at a depth and a number of directory entries instead of walking a
//! whole drive, follows a symbolic link or junction to a folder at most once (no loops), and
//! decides what is a folder from the directory listing itself (no extra open per entry, which
//! is what makes a large walk slow on Windows).
//!
//! It never chooses where to walk: callers pass a folder the user named. Nothing in the app walks
//! at startup or on the UI thread.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// How far a walk may go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Folder levels below the starting folder that are listed (its own entries are level 1).
    pub max_depth: usize,
    /// Directory entries looked at in all (files and folders, hidden ones included).
    pub max_entries: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits { max_depth: MAX_DEPTH, max_entries: MAX_ENTRIES }
    }
}

/// Folder levels a walk descends at most; photo trees are a handful of levels deep.
pub const MAX_DEPTH: usize = 32;
/// Directory entries a walk looks at at most: far more than any photo folder holds, far fewer
/// than a whole system drive.
pub const MAX_ENTRIES: usize = 1_000_000;

/// What a walk found.
#[derive(Debug, Default, PartialEq)]
pub struct Walked {
    /// The files `keep` accepted, in path order, folder by folder (depth first).
    pub files: Vec<PathBuf>,
    /// The walk stopped at a [`Limits`] bound: there may be more files.
    pub truncated: bool,
    /// Directory entries looked at.
    pub entries: usize,
}

fn hidden(p: &Path) -> bool {
    p.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.'))
}

/// The open library's folder, as named and as resolved on disk.
struct LibraryFolder<'a> {
    named: &'a Path,
    resolved: Option<PathBuf>,
    /// The walk starts at the library's folder or in it.
    from_inside: bool,
}

impl<'a> LibraryFolder<'a> {
    fn new(named: &'a Path, root: &Path) -> Self {
        LibraryFolder { named, resolved: std::fs::canonicalize(named).ok(), from_inside: root.starts_with(named) }
    }

    /// Whether the walk stays out of `folder`, by its name or through a link: out of the library's
    /// data folders when it starts inside the library, else out of the whole library.
    fn keeps_out(&self, folder: &Path) -> bool {
        let out = |rest: &Path| {
            !self.from_inside || rest.components().next().is_some_and(|c| crate::library::DATA_FOLDERS.iter().any(|d| c.as_os_str() == *d))
        };
        if folder.strip_prefix(self.named).is_ok_and(out) {
            return true;
        }
        let Some(library) = &self.resolved else { return false };
        std::fs::canonicalize(folder).is_ok_and(|f| f.strip_prefix(library).is_ok_and(out))
    }
}

/// The files below folder `root` that `keep` accepts. Hidden entries (names starting with `.`)
/// are left out, and the walk stops at `limits` (see [`Walked::truncated`]). The open `library` is
/// never entered from outside; a walk that starts at its folder or in it goes through the photo
/// folders there and stays out of the [`crate::library::DATA_FOLDERS`]. Unreadable folders are
/// skipped.
pub fn files_in(root: &Path, library: Option<&Path>, limits: Limits, mut keep: impl FnMut(&Path) -> bool) -> Walked {
    let mut out = Walked::default();
    // canonical folders reached through a link, so a link loop is walked at most once
    let mut linked: HashSet<PathBuf> = HashSet::new();
    if let Ok(c) = std::fs::canonicalize(root) {
        linked.insert(c);
    }
    let library = library.map(|l| LibraryFolder::new(l, root));
    // (path, depth of the folder it is in, is a folder); popped in path order
    let mut stack: Vec<(PathBuf, usize, bool)> = vec![(root.to_path_buf(), 0, true)];
    while let Some((path, depth, is_dir)) = stack.pop() {
        if path.components().any(|part| part.as_os_str().to_string_lossy().starts_with("Local Image Move Recovery - ")) {
            continue;
        }
        if !is_dir {
            if keep(&path) {
                out.files.push(path);
            }
            continue;
        }
        if library.as_ref().is_some_and(|l| l.keeps_out(&path)) {
            continue;
        }
        if depth >= limits.max_depth {
            out.truncated = true;
            continue;
        }
        let Ok(rd) = std::fs::read_dir(&path) else { continue };
        let mut children: Vec<(PathBuf, bool)> = Vec::new();
        for e in rd.flatten() {
            if out.entries >= limits.max_entries {
                out.truncated = true;
                break;
            }
            out.entries = out.entries.saturating_add(1);
            let p = e.path();
            if hidden(&p) {
                continue;
            }
            let Ok(ft) = e.file_type() else { continue };
            let dir = if ft.is_symlink() {
                // a link (or a Windows junction): a folder is entered once, a file is a file
                match std::fs::metadata(&p) {
                    Ok(m) if m.is_dir() => {
                        let Ok(c) = std::fs::canonicalize(&p) else { continue };
                        if !linked.insert(c) {
                            continue;
                        }
                        true
                    }
                    _ => false,
                }
            } else {
                ft.is_dir()
            };
            children.push((p, dir));
        }
        children.sort();
        let below = depth.saturating_add(1);
        stack.extend(children.into_iter().rev().map(|(p, d)| (p, below, d)));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovery_folders_are_not_traversed_or_mutated_by_an_ordinary_scan() {
        let dir = tmp("move-recovery");
        let recovery = dir.join("Local Image Move Recovery - interrupted");
        std::fs::create_dir_all(&recovery).unwrap();
        let captured = recovery.join("original.jpg");
        std::fs::write(&captured, b"captured source").unwrap();
        std::fs::write(dir.join("visible.jpg"), b"visible").unwrap();
        let walked = files_in(&dir, None, Limits::default(), |_| true);
        assert_eq!(walked.files, vec![dir.join("visible.jpg")]);
        assert!(files_in(&recovery, None, Limits::default(), |_| true).files.is_empty());
        assert_eq!(std::fs::read(&captured).unwrap(), b"captured source");
        assert!(!dir.join("original.jpg").exists(), "a read-only walk must not restore a capture");
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lc-walk-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn files_come_in_path_order_without_hidden_ones_or_the_skipped_folder() {
        let d = tmp("order");
        for f in ["b/2.jpg", "a/1.jpg", "a/x/0.jpg", "c.jpg", ".hidden/h.jpg", "a/.h.jpg", "lib/l.jpg", "a/n.txt"] {
            let p = d.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, b"x").unwrap();
        }
        let lib = d.join("lib");
        let w = files_in(&d, Some(&lib), Limits::default(), |p| p.extension().is_some_and(|e| e == "jpg"));
        let rel: Vec<String> = w.files.iter().map(|p| p.strip_prefix(&d).unwrap().to_string_lossy().replace('\\', "/")).collect();
        assert_eq!(rel, ["a/1.jpg", "a/x/0.jpg", "b/2.jpg", "c.jpg"]);
        assert!(!w.truncated);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Issue #374: a walk never runs on without end — a tree deeper than the limit, or with more
    /// entries than the limit, stops and says so.
    #[test]
    fn deep_and_wide_trees_stop_at_the_limits() {
        let d = tmp("bounds");
        let mut deep = d.join("deep");
        for i in 0..12 {
            deep = deep.join(format!("l{i}"));
        }
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join("bottom.jpg"), b"x").unwrap();
        let wide = d.join("wide");
        std::fs::create_dir_all(&wide).unwrap();
        for i in 0..50 {
            std::fs::write(wide.join(format!("{i:02}.jpg")), b"x").unwrap();
        }
        let all = |_: &Path| true;
        let w = files_in(&d.join("deep"), None, Limits { max_depth: 5, max_entries: 1000 }, all);
        assert!(w.files.is_empty() && w.truncated, "{w:?}");
        let w = files_in(&d.join("deep"), None, Limits { max_depth: 13, max_entries: 1000 }, all);
        assert_eq!((w.files.len(), w.truncated), (1, false), "{w:?}");
        let w = files_in(&wide, None, Limits { max_depth: 5, max_entries: 20 }, all);
        assert_eq!((w.files.len(), w.entries, w.truncated), (20, 20, true));
        let w = files_in(&wide, None, Limits::default(), all);
        assert_eq!((w.files.len(), w.truncated), (50, false));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Folder imports must not revisit the user's own library through symlinks
    /// or through an alias to the library's parent.
    #[cfg(unix)]
    #[test]
    fn skipped_library_stays_skipped_through_symlinks_and_ancestors() {
        let d = tmp("skip-alias");
        let root = d.join("incoming");
        let library = d.join("library");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(library.join("Originals")).unwrap();
        std::fs::write(root.join("ordinary.jpg"), b"photo").unwrap();
        std::fs::write(library.join("Originals").join("library-only.jpg"), b"original").unwrap();
        std::os::unix::fs::symlink(&library, root.join("library-link")).unwrap();
        std::os::unix::fs::symlink(&d, root.join("parent-link")).unwrap();

        let photos = files_in(&root, Some(&library), Limits::default(), |p| p.extension().is_some_and(|e| e == "jpg"));
        assert!(photos.files.contains(&root.join("ordinary.jpg")));
        assert!(!photos.files.iter().any(|p| p.ends_with("library-only.jpg")), "{photos:?}");

        // Scanning a subfolder already inside the excluded library is also forbidden.
        let inside = files_in(&library.join("Originals"), Some(&library), Limits::default(), |_| true);
        assert!(inside.files.is_empty(), "{inside:?}");
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A library made in a folder of photos: the photo folders beside its catalog are walked, from
    /// the library's folder or from one of them; its data folders never are, by name or through a
    /// link. A folder elsewhere that is merely named like one is a photo folder.
    #[test]
    fn photo_folders_inside_the_library_are_walked_but_not_its_data_folders() {
        let d = tmp("in-library");
        let library = d.join("TAKEN");
        let misc = library.join("misc");
        for folder in crate::library::DATA_FOLDERS {
            std::fs::create_dir_all(library.join(folder)).unwrap();
            std::fs::write(library.join(folder).join("data.jpg"), b"cache").unwrap();
        }
        let photos = [misc.join("a.jpg"), misc.join("day1").join("b.jpg"), misc.join("thumbs").join("c.jpg")];
        for photo in &photos {
            std::fs::create_dir_all(photo.parent().unwrap()).unwrap();
            std::fs::write(photo, b"photo").unwrap();
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(library.join("thumbs"), misc.join("cache-link")).unwrap();
        for root in [&misc, &library] {
            let walked = files_in(root, Some(&library), Limits::default(), |_| true);
            assert_eq!(walked.files, photos, "{walked:?}");
        }
        for folder in crate::library::DATA_FOLDERS {
            let walked = files_in(&library.join(folder), Some(&library), Limits::default(), |_| true);
            assert!(walked.files.is_empty(), "{walked:?}");
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A link back up the tree (a loop) is followed at most once: the walk ends.
    #[cfg(unix)]
    #[test]
    fn link_loops_end() {
        let d = tmp("loop");
        std::fs::create_dir_all(d.join("a/b")).unwrap();
        std::fs::write(d.join("a/b/p.jpg"), b"x").unwrap();
        std::os::unix::fs::symlink(&d, d.join("a/b/up")).unwrap();
        std::os::unix::fs::symlink(d.join("a"), d.join("alias")).unwrap();
        let w = files_in(&d, None, Limits::default(), |_| true);
        assert!(!w.truncated, "{w:?}");
        assert!(w.files.len() <= 2, "{w:?}");
        assert!(w.files.iter().any(|p| p.ends_with("a/b/p.jpg")), "{w:?}");
        let _ = std::fs::remove_dir_all(&d);
    }
}
