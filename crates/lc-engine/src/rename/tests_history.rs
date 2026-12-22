//! Renames, undo and redo whose catalog part fails part-way after their files moved.

use lightcraft_catalog::{CatalogError, MemStore, Op, Photo, PhotoId, Source, Stack};
use serde_json::json;

use super::tests::FakeFs;
use super::{MoveFs, RenamePlan};
use crate::library::LibraryStores;
use crate::{EngineError, Session, UndoEntry};

fn memory_library(store: &MemStore) -> Session {
    let mut s = Session::new();
    let stores = LibraryStores { dir: "rename-history".into(), catalog: Box::new(store.clone()), files: Box::new(MemStore::new()), on_disk: false };
    s.open_library_in(stores, false).unwrap();
    s
}

/// The model volume spells paths with `/`; the code under test joins them with the host's separator.
fn host(path: &str) -> String {
    path.replace('/', std::path::MAIN_SEPARATOR_STR)
}

fn add_photo(id: u64, path: &str, name: &str) -> Op {
    Op::AddPhoto { photo: Box::new(Photo::new(PhotoId(id), Source::File { path: host(path) }, name, "JPEG", 16, 16, "")) }
}

fn set_file(id: u64, path: &str) -> Op {
    let file_name = path.rsplit('/').next().unwrap_or(path).to_string();
    Op::SetFile { id: PhotoId(id), file_name, source: Source::File { path: host(path) } }
}

fn plan(id: u64, from: &str, to: &str, from_path: &str, to_path: &str) -> RenamePlan {
    RenamePlan { id, from: from.into(), to: to.into(), from_path: Some(host(from_path)), to_path: Some(host(to_path)) }
}

/// Make `ops` followed by one that fails the next step to undo (or `redo`).
fn push_failing_step(s: &mut Session, redo: bool, mut ops: Vec<Op>) {
    ops.push(Op::SetRating { id: PhotoId(9_999), rating: 1 });
    let step = UndoEntry {
        group: None,
        label: "Broken".into(),
        op: Op::Batch { ops },
        folder: None,
        people: None,
        stem_shares: Default::default(),
        album_selection: None,
    };
    let steps = if redo { &mut s.redo } else { &mut s.undo };
    steps.push(step);
}

fn history_step(s: &mut Session, fs: &dyn MoveFs, redo: bool) -> crate::Result<serde_json::Value> {
    s.execute_fn(if redo { "edit.redo" } else { "edit.undo" }, |s| {
        let label = if redo { s.redo_step_with(fs)? } else { s.undo_step_with(fs)? };
        Ok(json!({"label": label}))
    })
}

fn file_source(s: &Session, id: u64) -> String {
    let Source::File { path } = &s.catalog.photo(PhotoId(id)).unwrap().source else { panic!("not a file") };
    path.replace('\\', "/")
}

/// A photo whose old file name is empty cannot be put back by `SetFile` (it refuses an empty name), so a step that renames
/// it and then fails leaves that inverse in what is left of the rollback. The file is back where it was by then, so the
/// step that finishes the rollback points the photo at it and moves nothing.
#[test]
fn what_is_left_of_a_rollback_moves_no_file_that_is_already_back() {
    for redo in [false, true] {
        let fs = FakeFs::new(false, &[("/p/a.jpg", "A")]);
        let before = fs.listing();
        let mut s = Session::new();
        s.catalog.apply(add_photo(1, "/p/a.jpg", "")).unwrap();
        push_failing_step(&mut s, redo, vec![set_file(1, "/p/b.jpg")]);
        let error = history_step(&mut s, &fs, redo).unwrap_err();
        assert!(matches!(&error, EngineError::Catalog(CatalogError::PartlyApplied { .. })), "{error:?}");
        assert_eq!(fs.listing(), before, "the file went and came back");
        // finishing the rollback, the other way, must not look for the file at the new path
        history_step(&mut s, &fs, !redo).unwrap();
        assert_eq!(fs.listing(), before);
        assert_eq!(file_source(&s, 1), "/p/a.jpg");
    }
}

/// The same for a rename whose catalog part fails after the files went.
#[test]
fn what_is_left_of_a_failed_rename_moves_no_file_that_is_already_back() {
    let fs = FakeFs::new(false, &[("/p/a.jpg", "A"), ("/p/c.jpg", "C")]);
    let before = fs.listing();
    let mut s = Session::new();
    s.catalog.apply(Op::Batch { ops: vec![add_photo(1, "/p/a.jpg", ""), add_photo(2, "/p/c.jpg", "c.jpg")] }).unwrap();
    // the second photo's new name is empty, which the catalog refuses
    let plans = [plan(1, "", "b.jpg", "/p/a.jpg", "/p/b.jpg"), plan(2, "c.jpg", "", "/p/c.jpg", "/p/d.jpg")];
    let error = s.apply_rename_with(&fs, &plans).unwrap_err();
    assert!(matches!(&error, EngineError::Catalog(CatalogError::PartlyApplied { .. })), "{error:?}");
    assert_eq!(fs.listing(), before, "the files are back");
    history_step(&mut s, &fs, false).unwrap();
    assert_eq!(fs.listing(), before);
    assert_eq!(file_source(&s, 1), "/p/a.jpg");
}

/// A step that renames a file and then fails part-way in the catalog, with the file then refusing to go back, still hands
/// what is left of its rollback to the other stack, and the journal says what the catalog now holds. (Where the file
/// stayed is not followed, as for a step that fails whole.)
#[test]
fn a_partly_applied_step_whose_files_cannot_be_moved_back_keeps_what_is_left_of_it() {
    for redo in [false, true] {
        let store = MemStore::new();
        let mut s = memory_library(&store);
        let fs = FakeFs::new(false, &[("/p/a.jpg", "A"), ("/p/b.jpg", "B")]);
        s.commit("Photos", Op::Batch { ops: vec![add_photo(1, "/p/a.jpg", "a.jpg"), add_photo(2, "/p/b.jpg", "b.jpg")] }).unwrap();
        let stack = s.catalog.alloc_stack_id();
        s.commit("Stack", Op::AddStack { stack: Stack { id: stack, photos: vec![PhotoId(1), PhotoId(2)], collapsed: false } }).unwrap();
        s.persist().unwrap();
        s.undo.clear();
        // the file is renamed, the photo and its stack go, and an op fails: the stack cannot be put back before its photo
        push_failing_step(&mut s, redo, vec![set_file(1, "/p/renamed.jpg"), Op::RemovePhoto { id: PhotoId(2) }, Op::RemoveStack { id: stack }]);
        // the file goes forward and then refuses to come back
        *fs.fail.borrow_mut() = vec!["renamed.jpg".into()];
        let error = history_step(&mut s, &fs, redo).unwrap_err();
        assert!(matches!(&error, EngineError::Catalog(CatalogError::PartlyApplied { .. })), "{error:?}");
        assert!(error.to_string().contains("could not all be moved back"), "{error}");
        let (this, other) = if redo { (&s.redo, &s.undo) } else { (&s.undo, &s.redo) };
        assert_eq!((this.len(), other.len()), (0, 1), "what is left of the step goes to the other stack");
        assert_eq!(memory_library(&store).catalog.to_snapshot(), s.catalog.to_snapshot(), "the journal and the memory agree");
    }
}

/// How [`what_is_left_of_a_rollback_follows_each_file_as_far_as_it_went_back`] makes the change that fails.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Through {
    Undo,
    Redo,
    Rename,
}

/// The files go, the catalog fails on a later op and cannot put three photos back (each has an empty old file name, which
/// `SetFile` refuses), then the files are moved back and one of the moves fails while undoing the move before it fails
/// too: one file stays back, the others stay where they went. What is left of the rollback must follow each file.
#[test]
fn what_is_left_of_a_rollback_follows_each_file_as_far_as_it_went_back() {
    for through in [Through::Undo, Through::Redo, Through::Rename] {
        let fs = FakeFs::new(false, &[("/p/a.jpg", "A"), ("/p/c.jpg", "C"), ("/p/e.jpg", "E")]);
        let mut s = Session::new();
        let ops = vec![add_photo(1, "/p/a.jpg", ""), add_photo(2, "/p/c.jpg", ""), add_photo(3, "/p/e.jpg", ""), add_photo(4, "/p/g.jpg", "g.jpg")];
        s.catalog.apply(Op::Batch { ops }).unwrap();
        // renames 0 to 2 move the files; then the first move back works, the second fails and undoing the first fails too
        *fs.fail_renames.borrow_mut() = vec![4, 5];
        let error = if through == Through::Rename {
            // the fourth photo's new name is empty, which the catalog refuses
            let plans = [
                plan(1, "", "b.jpg", "/p/a.jpg", "/p/b.jpg"),
                plan(2, "", "d.jpg", "/p/c.jpg", "/p/d.jpg"),
                plan(3, "", "f.jpg", "/p/e.jpg", "/p/f.jpg"),
                plan(4, "g.jpg", "", "/p/g.jpg", "/p/g.jpg"),
            ];
            s.apply_rename_with(&fs, &plans).unwrap_err()
        } else {
            let redo = through == Through::Redo;
            push_failing_step(&mut s, redo, vec![set_file(1, "/p/b.jpg"), set_file(2, "/p/d.jpg"), set_file(3, "/p/f.jpg")]);
            history_step(&mut s, &fs, redo).unwrap_err()
        };
        let files: Vec<String> = fs.listing().into_iter().map(|(path, _)| path).collect();
        assert_eq!(files, ["/p/b.jpg", "/p/d.jpg", "/p/e.jpg"], "{through:?}: two files stayed where they went, one is back: {error}");
        assert!(error.to_string().contains("could not all be moved back"), "{through:?}: {error}");
        // the photo whose file went back is pointed at it, the others still move
        let step = if through == Through::Undo { s.redo.last() } else { s.undo.last() };
        let Some(Op::Batch { ops }) = step.map(|e| &e.op) else { panic!("{through:?}: what is left is a batch") };
        let kinds: Vec<(&str, u64)> = ops
            .iter()
            .map(|op| match op {
                Op::Relink { id, .. } => ("relink", id.0),
                Op::SetFile { id, .. } => ("move", id.0),
                other => panic!("{through:?}: unexpected {other:?}"),
            })
            .collect();
        assert_eq!(kinds, [("relink", 3), ("move", 2), ("move", 1)], "{through:?}: {ops:?}");
    }
}
