//! The selection follows photos removed from the album on screen: culling goes on from the next
//! photo, and undo and redo take the selection along.

use lightcraft_catalog::PhotoId;
use serde_json::json;

use crate::tests_import::{temp_dir, write_png};
use crate::{Selection, Session};

/// A folder of three files imported into a new album "Trip": (session, folder, album id, photos).
fn imported(tag: &str) -> (Session, std::path::PathBuf, u64, Vec<PhotoId>) {
    let folder = temp_dir(&format!("album-remove-{tag}"));
    for (i, n) in ["a.png", "b.png", "c.png"].iter().enumerate() {
        write_png(&folder.join(n), i as u8 * 40);
    }
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [folder.to_string_lossy()], "mode": "add", "albumName": "Trip"})).unwrap();
    let album = r["album"].as_u64().expect("the import made the album");
    let mut ids: Vec<PhotoId> = r["imported"].as_array().unwrap().iter().filter_map(|v| v.as_u64()).map(PhotoId).collect();
    ids.sort();
    assert_eq!(ids.len(), 3);
    (s, folder, album, ids)
}

#[test]
fn album_removal_continues_in_visible_order() {
    let mut s = Session::with_demo();
    s.execute("library.selectAll", &json!({})).unwrap();
    let album = s.execute("album.create", &json!({"name": "Cull", "addSelected": true})).unwrap()["id"].as_u64().unwrap();
    s.execute("library.source", &json!({"kind": "album", "id": album})).unwrap();
    s.execute("library.sort", &json!({"key": "fileName", "ascending": false})).unwrap();
    s.execute("library.filter", &json!({"rating": 2})).unwrap();
    let shown = s.visible_cloned();
    assert!(shown.len() > 6);
    s.execute("library.select", &json!({"ids": [shown[2]]})).unwrap();
    s.active_mask = Some(1);
    s.active_spot = Some(0);
    s.execute("album.removePhotos", &json!({"id": album})).unwrap();
    assert_eq!(s.selection, Selection::single(shown[3]));
    assert_eq!((s.active_mask, s.active_spot), (None, None));
    s.execute("library.next", &json!({})).unwrap();
    assert_eq!(s.selection, Selection::single(shown[4]));
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.visible_cloned(), shown);

    let end = shown.len();
    s.execute("library.select", &json!({"ids": &shown[end - 2..], "active": shown[end - 2]})).unwrap();
    s.execute("album.removePhotos", &json!({"id": album})).unwrap();
    assert_eq!(s.selection, Selection::single(shown[end - 3]));
    s.execute("library.selectAll", &json!({})).unwrap();
    s.execute("album.removePhotos", &json!({"id": album})).unwrap();
    assert!(s.visible_cloned().is_empty());
    assert_eq!(s.selection, Selection::default());
}

#[test]
fn album_removal_preserves_selected_survivors_and_other_views() {
    let (mut s, folder, album, ids) = imported("selection");
    s.execute("library.source", &json!({"kind": "all"})).unwrap();
    s.execute("library.select", &json!({"ids": ids, "active": ids[0]})).unwrap();
    let before = s.selection.clone();
    s.execute("album.removePhotos", &json!({"id": album, "ids": [ids[0]]})).unwrap();
    assert_eq!(s.selection, before);
    s.execute("library.source", &json!({"kind": "album", "id": album})).unwrap();
    s.execute("library.select", &json!({"ids": &ids[1..], "active": ids[1]})).unwrap();
    s.execute("album.removePhotos", &json!({"id": album, "ids": [ids[1]]})).unwrap();
    assert_eq!(s.selection, Selection::single(ids[2]));
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn undo_and_redo_restore_selection_even_when_the_album_was_emptied() {
    let (mut s, folder, album, _) = imported("history");
    s.execute("library.source", &json!({"kind": "album", "id": album})).unwrap();
    s.execute("library.sort", &json!({"key": "fileName", "ascending": true})).unwrap();
    let shown = s.visible_cloned();
    s.execute("library.select", &json!({"ids": [shown[0], shown[1]], "active": shown[1]})).unwrap();
    let selected = s.selection.clone();
    s.execute("album.removePhotos", &json!({"id": album, "ids": [shown[1]]})).unwrap();
    assert_eq!(s.selection, Selection::single(shown[0]));
    s.active_mask = Some(1);
    s.active_spot = Some(0);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.selection, selected);
    assert_eq!((s.active_mask, s.active_spot), (None, None));
    s.execute("edit.redo", &json!({})).unwrap();
    assert_eq!(s.selection, Selection::single(shown[0]));
    s.execute("edit.undo", &json!({})).unwrap();
    s.execute("album.removePhotos", &json!({"id": album})).unwrap();
    s.execute("library.selectAll", &json!({})).unwrap();
    s.execute("album.removePhotos", &json!({"id": album})).unwrap();
    assert_eq!(s.selection, Selection::default());
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.selection, Selection::single(shown[2]));
    s.execute("edit.redo", &json!({})).unwrap();
    assert_eq!(s.selection, Selection::default());
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn redoing_removal_cannot_leave_a_reselected_photo_active() {
    let (mut s, folder, album, _) = imported("reselect");
    s.execute("library.source", &json!({"kind": "album", "id": album})).unwrap();
    s.execute("library.sort", &json!({"key": "fileName", "ascending": true})).unwrap();
    let shown = s.visible_cloned();
    s.selection = Selection::single(shown[1]);
    s.execute("album.removePhotos", &json!({"id": album})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    s.execute("library.sort", &json!({"key": "fileName", "ascending": false})).unwrap();
    s.selection = Selection::single(shown[1]);
    s.execute("edit.redo", &json!({})).unwrap();
    assert_eq!(s.selection, Selection::single(shown[0]));
    s.execute("library.source", &json!({"kind": "all"})).unwrap();
    s.selection = Selection::single(shown[2]);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.selection, Selection::single(shown[2]));
    s.execute("edit.redo", &json!({})).unwrap();
    assert_eq!(s.selection, Selection::single(shown[2]));
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn removal_finishes_a_drag_before_the_first_photo_changes() {
    let mut s = Session::with_demo();
    s.execute("library.selectAll", &json!({})).unwrap();
    let album = s.execute("album.create", &json!({"name": "Cull", "addSelected": true})).unwrap()["id"].as_u64().unwrap();
    s.execute("library.source", &json!({"kind": "album", "id": album})).unwrap();
    s.execute("library.sort", &json!({"key": "random", "seed": 37})).unwrap();
    let shown = s.visible_cloned();
    s.selection = Selection::single(shown[0]);
    let original = s.develop_of(shown[0]).unwrap().light.exposure;
    let depth = s.undo.len();
    s.execute("develop.beginInteraction", &json!({"label": "Exposure"})).unwrap();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": original + 0.5})).unwrap();
    s.execute("album.removePhotos", &json!({"id": album})).unwrap();
    assert_eq!(s.selection, Selection::single(shown[1]));
    assert_eq!(s.undo.len(), depth + 2);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.selection, Selection::single(shown[0]));
    assert_eq!(s.develop_of(shown[0]).unwrap().light.exposure, original + 0.5);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.develop_of(shown[0]).unwrap().light.exposure, original);
}

#[test]
fn target_toggle_and_clear_follow_the_same_album_order() {
    let mut s = Session::with_demo();
    s.execute("library.selectAll", &json!({})).unwrap();
    let id = s.execute("album.toggleTarget", &json!({})).unwrap()["album"].as_u64().unwrap();
    s.execute("library.source", &json!({"kind": "album", "id": id})).unwrap();
    let shown = s.visible_cloned();
    s.selection = Selection::single(shown[1]);
    s.execute("album.toggleTarget", &json!({})).unwrap();
    assert_eq!(s.selection, Selection::single(shown[2]));
    s.execute("album.clearQuick", &json!({})).unwrap();
    assert_eq!(s.selection, Selection::default());
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.selection, Selection::single(shown[2]));
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.selection, Selection::single(shown[1]));
}

#[test]
fn undo_does_not_select_a_photo_hidden_by_a_new_filter() {
    let mut s = Session::with_demo();
    s.execute("library.selectAll", &json!({})).unwrap();
    let id = s.execute("album.create", &json!({"name": "Filter", "addSelected": true})).unwrap()["id"].as_u64().unwrap();
    s.execute("library.source", &json!({"kind": "album", "id": id})).unwrap();
    let shown = s.visible_cloned();
    s.execute("photo.rate", &json!({"ids": [shown[0]], "rating": 1})).unwrap();
    s.execute("photo.rate", &json!({"ids": [shown[1]], "rating": 5})).unwrap();
    s.selection = Selection::single(shown[0]);
    s.execute("album.removePhotos", &json!({"id": id})).unwrap();
    s.execute("library.filter", &json!({"rating": 5})).unwrap();
    s.selection = Selection::single(shown[1]);
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(!s.visible().contains(&shown[0]));
    assert_eq!(s.selection, Selection::single(shown[1]));
}

#[test]
fn removing_the_only_visible_stack_top_selects_the_revealed_member() {
    let (mut s, folder, album, ids) = imported("stack-survivor");
    s.execute("library.source", &json!({"kind": "album", "id": album})).unwrap();
    let (a, b) = (ids[0], ids[1]);
    s.execute("album.removePhotos", &json!({"id": album, "ids": [ids[2]]})).unwrap();
    s.execute("stack.group", &json!({"ids": [a, b], "top": a})).unwrap();
    s.selection = Selection::single(a);
    assert_eq!(s.visible_cloned(), vec![a]);
    s.execute("album.removePhotos", &json!({"id": album})).unwrap();
    assert_eq!(s.visible_cloned(), vec![b]);
    assert_eq!(s.selection, Selection::single(b));
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.selection, Selection::single(a));
    s.execute("edit.redo", &json!({})).unwrap();
    assert_eq!(s.selection, Selection::single(b));
    let _ = std::fs::remove_dir_all(folder);
}
