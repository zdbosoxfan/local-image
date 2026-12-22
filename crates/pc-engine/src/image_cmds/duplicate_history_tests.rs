//! Image › Duplicate: the copy starts with its own history baseline and counts as unsaved.

use serde_json::{Value, json};
use std::sync::Arc;

use crate::Session;

fn layered_source(depth: u32) -> Session {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 8, "height": 8, "name": "oracle", "depth": depth})).unwrap();
    s.execute("layer.new.layer", json!({"name": "Paint"})).unwrap();
    s
}

fn history(s: &Session) -> Value {
    crate::inspect::document(s.active().unwrap())["history"].clone()
}

#[test]
fn layered_and_merged_copies_start_unsaved_with_one_duplicate_state() {
    for depth in [8, 16, 32] {
        for merged in [false, true] {
            let mut s = layered_source(depth);
            s.execute("image.duplicate", json!({"mergedOnly": merged})).unwrap();
            assert_eq!(history(&s), json!(["Duplicate Image"]), "depth={depth}, merged={merged}");
            let copy = s.active().unwrap();
            assert!(!copy.history.can_undo() && !copy.history.can_redo());
            assert_eq!(copy.doc.layers.len(), if merged { 1 } else { 2 });
            assert!(copy.is_dirty(), "depth={depth}, merged={merged}");
            assert!(copy.path.is_none());
            assert_eq!(crate::inspect::session(&s)["documents"][1]["dirty"], true);
        }
    }
}

#[test]
fn duplicating_leaves_clean_and_dirty_sources_and_their_history_unchanged() {
    for dirty in [false, true] {
        for merged in [false, true] {
            let mut s = Session::new();
            s.execute("file.new", json!({"width": 8, "height": 8})).unwrap();
            if dirty {
                s.execute("layer.new.layer", json!({})).unwrap();
            }
            let source = s.active().unwrap();
            assert_eq!(source.is_dirty(), dirty);
            let before = crate::inspect::document(source);
            let doc = source.doc.clone();
            let revisions = (source.revision, source.saved_revision);
            s.execute("image.duplicate", json!({"mergedOnly": merged})).unwrap();
            let source = &s.documents()[0];
            assert_eq!(crate::inspect::document(source), before);
            assert!(Arc::ptr_eq(&source.doc, &doc));
            assert_eq!((source.revision, source.saved_revision), revisions);
            assert_eq!(source.is_dirty(), dirty);
        }
    }
}

#[test]
fn editing_undoing_and_redoing_a_copy_keeps_its_unsaved_duplicate_baseline() {
    for merged in [false, true] {
        let mut s = layered_source(8);
        s.execute("image.duplicate", json!({"mergedOnly": merged})).unwrap();
        s.execute("layer.new.layer", json!({})).unwrap();
        assert_eq!(history(&s), json!(["Duplicate Image", "New Layer"]));
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(history(&s), json!(["Duplicate Image"]));
        assert!(s.active().unwrap().is_dirty());
        s.execute("edit.redo", json!({})).unwrap();
        assert_eq!(history(&s), json!(["Duplicate Image", "New Layer"]));
        assert!(s.active().unwrap().is_dirty());
    }
}
