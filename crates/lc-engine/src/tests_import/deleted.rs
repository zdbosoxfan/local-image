//! Importing a photo that is in Recently Deleted.

use super::*;

/// A photo imported, rated, then moved to Recently Deleted.
fn trashed_photo(tag: &str) -> (Session, std::path::PathBuf, u64) {
    let src = temp_dir(tag);
    write_png(&src.join("a.png"), 1);
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let id = r["imported"][0].as_u64().unwrap();
    s.execute("photo.rate", &json!({"ids": [id], "rating": 4})).unwrap();
    s.execute("photo.delete", &json!({"ids": [id]})).unwrap();
    (s, src, id)
}

/// Upstream LightCraft 3285e02 (issue #706): import a photo, delete it, import the same file again.
/// Before, the import skipped it as "already in the library" (a duplicate by path) while the grid
/// showed it deleted, and the user was stuck. Now the photo is restored, with its edits and into the
/// album the import names; one undo puts it back in Recently Deleted.
#[test]
fn importing_a_deleted_photo_again_brings_it_back() {
    let (mut s, src, id) = trashed_photo("trash-reimport");
    assert_eq!(s.visible_cloned().len(), 0, "deleted: not in All Photos");
    let r = s.execute("library.import", &json!({"paths": [src.join("a.png").to_string_lossy()], "albumName": "Back"})).unwrap();
    assert_eq!(r["restored"], json!([id]), "{r}");
    assert_eq!(ids(&r, "duplicates"), 0, "not reported as a duplicate: {r}");
    let p = s.catalog.photo(lightcraft_catalog::PhotoId(id)).unwrap();
    assert!(!p.deleted && p.rating == 4, "back with its edits");
    assert_eq!(s.catalog.len(), 1, "no second record");
    assert_eq!(s.visible_cloned(), vec![lightcraft_catalog::PhotoId(id)], "shown again in All Photos");
    assert_eq!(s.selection.active, Some(lightcraft_catalog::PhotoId(id)), "the restored photo is selected");
    let album = r["album"].as_u64().expect("album created for the restored photo");
    assert_eq!(s.catalog.album(lightcraft_catalog::AlbumId(album)).unwrap().photos, vec![lightcraft_catalog::PhotoId(id)]);
    assert_eq!(s.undo.last().unwrap().label, "Restore 1 Photo");
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(s.catalog.photo(lightcraft_catalog::PhotoId(id)).unwrap().deleted, "one undo step");
    let _ = std::fs::remove_dir_all(&src);
}

/// A deleted photo whose file was moved meanwhile: importing the file from its new place restores
/// the photo and points it at the file (matched by content).
#[test]
fn importing_a_deleted_photo_from_its_new_place_restores_and_relinks_it() {
    let (mut s, src, id) = trashed_photo("trash-reimport-moved");
    std::fs::create_dir_all(src.join("moved")).unwrap();
    std::fs::rename(src.join("a.png"), src.join("moved/b.png")).unwrap();
    let r = s.execute("library.import", &json!({"paths": [src.join("moved/b.png").to_string_lossy()]})).unwrap();
    assert_eq!(r["restored"], json!([id]), "{r}");
    let p = s.catalog.photo(lightcraft_catalog::PhotoId(id)).unwrap();
    assert!(!p.deleted && p.rating == 4);
    assert_eq!(p.source, lightcraft_catalog::Source::File { path: src.join("moved/b.png").to_string_lossy().to_string() });
    assert_eq!(p.file_name, "b.png");
    assert_eq!(s.catalog.len(), 1);
    let _ = std::fs::remove_dir_all(&src);
}

/// Copy and Move bring a deleted photo back on the file they put in the library, not on the card it came from: when
/// the card has the photo's own file, and when that file is gone and the card has its content. Another photo that
/// took the deleted one's file name is imported as new.
#[test]
fn copying_or_moving_a_deleted_photo_restores_it_on_the_library_copy() {
    use lightcraft_catalog::{PhotoId, Source};
    for mode in ["copy", "move"] {
        let card = temp_dir(&format!("trash-{mode}-card"));
        let lib = temp_dir(&format!("trash-{mode}-lib"));
        let mut s = Session::new().with_fs();
        s.open_library(&lib, false).unwrap();
        let add = |s: &mut Session, name: &str, seed: u8| {
            write_png(&card.join(name), seed);
            let r = s.execute("library.import", &json!({"paths": [card.join(name)]})).unwrap();
            let id = r["imported"][0].as_u64().unwrap();
            s.execute("photo.rate", &json!({"ids": [id], "rating": 4})).unwrap();
            id
        };
        let (own, gone, reused) = (add(&mut s, "own.png", 1), add(&mut s, "gone.png", 2), add(&mut s, "reused.png", 3));
        let mut virtual_copy = |id: u64| s.execute("photo.virtualCopy", &json!({"ids": [id]})).unwrap()["ids"][0].as_u64().unwrap();
        let (own_copy, gone_copy) = (virtual_copy(own), virtual_copy(gone));
        s.execute("photo.delete", &json!({"ids": [own, gone, reused]})).unwrap();
        std::fs::rename(card.join("gone.png"), card.join("again.png")).unwrap();
        write_png(&card.join("reused.png"), 4);
        let scan = s.execute("library.importPreview", &json!({"paths": [card.join("again.png")]})).unwrap();
        assert_eq!(scan["candidates"][0]["existing"], gone, "{mode}: the review names the deleted photo, not its virtual copy: {scan}");

        let r = s.execute("library.import", &json!({"paths": [card], "mode": mode})).unwrap();
        assert_eq!(r["restored"], json!([gone, own]), "{mode}: {r}");
        assert_eq!((ids(&r, "imported"), ids(&r, "duplicates"), ids(&r, "failed")), (1, 0, 0), "{mode}: {r}");
        assert!(s.catalog.photo(PhotoId(reused)).unwrap().deleted, "{mode}: another photo has its file name");
        assert!([own, gone].iter().all(|id| s.catalog.photo(PhotoId(*id)).unwrap().rating == 4), "{mode}: back with their edits");
        // the card is formatted: every photo has its own content in the library
        std::fs::remove_dir_all(&card).unwrap();
        for id in [own, own_copy, gone, gone_copy, r["imported"][0].as_u64().unwrap()] {
            let p = s.catalog.photo(PhotoId(id)).unwrap();
            let Source::File { path } = &p.source else { panic!("{:?}", p.source) };
            assert!(!p.deleted && Path::new(path).starts_with(lib.join("Originals")), "{mode}: {path}");
            assert_eq!(p.content_hash, Some(lightcraft_preview::ContentId::of(&std::fs::read(path).unwrap()).to_string()), "{mode}: {path}");
        }
        s.close_library().unwrap();
        let _ = std::fs::remove_dir_all(&lib);
    }
}

/// Only an import the user asked for brings a deleted photo back: browsing its folder leaves it in
/// Recently Deleted, and `onDeleted: skip` (Auto Import) reports the duplicate with `existingDeleted`.
#[test]
fn browsing_and_skip_never_restore_a_deleted_photo() {
    let (mut s, src, id) = trashed_photo("trash-no-silent-restore");
    let r = s.execute("library.browse", &json!({"path": src.to_string_lossy()})).unwrap();
    assert_eq!(r["new"], 0, "{r}");
    assert!(s.catalog.photo(lightcraft_catalog::PhotoId(id)).unwrap().deleted, "browsing only looks");
    assert_eq!(s.catalog.len(), 1);
    let r = s.execute("library.import", &json!({"paths": [src.join("a.png").to_string_lossy()], "onDeleted": "skip"})).unwrap();
    assert_eq!(ids(&r, "imported"), 0, "{r}");
    assert_eq!(r["duplicates"][0]["existing"], id, "{r}");
    assert_eq!(r["duplicates"][0]["existingDeleted"], true, "{r}");
    assert!(s.catalog.photo(lightcraft_catalog::PhotoId(id)).unwrap().deleted, "skip: left in the trash");
    assert!(s.execute("library.import", &json!({"paths": [src.to_string_lossy()], "onDeleted": "fresh"})).is_err(), "unknown mode");
    let _ = std::fs::remove_dir_all(&src);
}

#[test]
fn dsfix_mixed_import_restore_undo_counts_all_photos() {
    let (mut s, src, id) = trashed_photo("dsfix-mixed");
    write_png(&src.join("new.png"), 2);
    let r = s.execute("library.import", &json!({"paths":[src.to_string_lossy()]})).unwrap();
    assert_eq!(ids(&r, "imported"), 1);
    assert_eq!(r["restored"], json!([id]));
    assert_eq!(s.undo.last().unwrap().label, "Add 2 Photos");
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.catalog.len(), 1);
    assert!(s.catalog.photo(lightcraft_catalog::PhotoId(id)).unwrap().deleted);
    std::fs::remove_dir_all(src).unwrap();
}
