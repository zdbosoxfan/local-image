//! Import: files browsed in Local (their records, replaced files and twins already in the library).

use std::path::Path;

use serde_json::{Value, json};

use crate::Session;
use crate::tests_import::{ids, temp_dir, write_png, write_png_sized};

/// A file that was only browsed (Local) is not "already in the library": the scan offers it, and
/// importing it brings the browsed record (with its edits) into the library.
#[test]
fn a_browsed_photos_own_file_is_offered_and_joins_the_library_when_imported() {
    let src = temp_dir("browsed-own");
    let f = src.join("a.png");
    write_png(&f, 75);
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [f], "local": true})).unwrap();
    let id = r["imported"][0].as_u64().unwrap();
    s.execute("photo.rate", &json!({"ids": [id], "rating": 3})).unwrap();
    let scan = s.execute("library.importPreview", &json!({"paths": [f]})).unwrap();
    assert_eq!(scan["duplicates"], 0, "{scan}");
    assert_eq!(scan["candidates"][0]["duplicate"], Value::Null, "{scan}");
    assert_eq!(scan["candidates"][0]["existing"], id, "the candidate still names the browsed record: {scan}");
    assert_eq!(scan["candidates"][0]["local"], true, "and says it was only browsed: {scan}");
    let r = s.execute("library.import", &json!({"paths": [f]})).unwrap();
    assert_eq!(r["imported"], json!([id]), "{r}");
    let p = s.catalog.photo(lightcraft_catalog::PhotoId(id)).unwrap();
    assert!(!p.local && p.rating == 3, "the same record, now in the library, edits kept");
    let scan = s.execute("library.importPreview", &json!({"paths": [f]})).unwrap();
    assert_eq!(scan["duplicates"], 1, "now it is in the library: {scan}");
    let _ = std::fs::remove_dir_all(src);
}

/// A browse record in Recently Deleted still counts as the path's: the scan lists the file as it did,
/// not as a new browsed file.
#[test]
fn a_deleted_browse_record_still_counts_as_the_files_own() {
    let src = temp_dir("browsed-deleted");
    let f = src.join("a.png");
    write_png(&f, 76);
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [f], "local": true})).unwrap();
    let id = r["imported"][0].as_u64().unwrap();
    s.execute("photo.delete", &json!({"ids": [id]})).unwrap();
    let scan = s.execute("library.importPreview", &json!({"paths": [f]})).unwrap();
    assert_eq!(scan["candidates"][0]["duplicate"], "path", "{scan}");
    assert_eq!(scan["candidates"][0].get("local"), None, "{scan}");
    let _ = std::fs::remove_dir_all(src);
}

/// Importing the file of a browse record in Recently Deleted brings the record back, into the library and with its
/// edits; an import that leaves deleted photos alone leaves it there.
#[test]
fn importing_the_file_of_a_deleted_browse_record_restores_it_into_the_library() {
    let src = temp_dir("browsed-deleted-import");
    let f = src.join("a.png");
    write_png(&f, 77);
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [f], "local": true})).unwrap();
    let id = r["imported"][0].as_u64().unwrap();
    s.execute("photo.rate", &json!({"ids": [id], "rating": 3})).unwrap();
    s.execute("photo.delete", &json!({"ids": [id]})).unwrap();
    let r = s.execute("library.import", &json!({"paths": [f], "onDeleted": "skip"})).unwrap();
    assert_eq!(ids(&r, "imported"), 0, "{r}");
    assert_eq!(r["duplicates"][0]["existingDeleted"], true, "{r}");
    assert!(s.catalog.photo(lightcraft_catalog::PhotoId(id)).unwrap().deleted, "skip leaves it in Recently Deleted");
    let r = s.execute("library.import", &json!({"paths": [f]})).unwrap();
    assert_eq!(r["restored"], json!([id]), "{r}");
    assert_eq!(ids(&r, "imported"), 0, "{r}");
    let p = s.catalog.photo(lightcraft_catalog::PhotoId(id)).unwrap();
    assert!(p.in_library() && p.rating == 3, "in the library, edits kept");
    let _ = std::fs::remove_dir_all(src);
}

/// Restoring a trashed library photo by the content of a browsed file doesn't relink it onto the
/// path the browse record holds: that would leave two records on one file.
#[test]
fn restoring_by_a_browsed_twin_does_not_relink_onto_its_path() {
    let src = temp_dir("browsed-restore");
    let original = src.join("original.png");
    let renamed = src.join("renamed.png");
    write_png(&original, 78);
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [original]})).unwrap();
    let old = r["imported"][0].as_u64().unwrap();
    std::fs::rename(&original, &renamed).unwrap();
    s.execute("photo.delete", &json!({"ids": [old]})).unwrap();
    let r = s.execute("library.import", &json!({"paths": [renamed], "local": true})).unwrap();
    let local = r["imported"][0].as_u64().unwrap();
    let r = s.execute("library.import", &json!({"paths": [renamed]})).unwrap();
    assert_eq!(r["restored"], json!([old]), "{r}");
    let on_path = s.catalog.photos().filter(|p| matches!(&p.source, lightcraft_catalog::Source::File { path } if Path::new(path) == renamed)).count();
    assert_eq!(on_path, 1, "one record holds the renamed file");
    assert!(s.catalog.photo(lightcraft_catalog::PhotoId(local)).is_some_and(|p| p.local), "the browse record is left alone");
    let _ = std::fs::remove_dir_all(src);
}

#[test]
fn local_twin_does_not_block_reimport_after_permanent_delete_and_restart() {
    use lightcraft_catalog::PhotoId;
    for mode in ["add", "copy"] {
        let src = temp_dir(&format!("local-twin-src-{mode}"));
        let lib = temp_dir(&format!("local-twin-lib-{mode}"));
        let original = src.join("original.png");
        let twin = src.join("browsed.png");
        write_png(&original, 71);
        std::fs::copy(&original, &twin).unwrap();
        let bytes = std::fs::read(&original).unwrap();
        let mut s = Session::new().with_fs();
        s.open_library(&lib, false).unwrap();
        let r = s.execute("library.import", &json!({"paths": [original], "mode": mode})).unwrap();
        let old = r["imported"][0].as_u64().unwrap();
        let r = s.execute("library.import", &json!({"paths": [twin], "local": true})).unwrap();
        let local = PhotoId(r["imported"][0].as_u64().unwrap());
        let before = s.catalog.photo(local).unwrap().clone();
        s.execute("photo.delete", &json!({"ids": [old]})).unwrap();
        s.execute("library.source", &json!({"kind": "recentlyDeleted"})).unwrap();
        s.execute("library.select", &json!({"ids": [old]})).unwrap();
        s.execute("photo.deletePermanently", &json!({"ids": [old]})).unwrap();
        s.close_library().unwrap();
        s.open_library(&lib, false).unwrap();
        let scan = s.execute("library.importPreview", &json!({"paths": [original]})).unwrap();
        assert_eq!(scan["duplicates"], 0, "a browsed copy is not a library duplicate: {scan}");
        let r = s.execute("library.import", &json!({"paths": [original], "mode": mode})).unwrap();
        assert_eq!(ids(&r, "imported"), 1, "{r}");
        assert_eq!(ids(&r, "restored"), 0);
        assert_eq!(ids(&r, "duplicates"), 0);
        assert_ne!(r["imported"][0], old);
        assert_eq!(s.catalog.photo(local).unwrap(), &before, "leave the other path's browse record alone");
        assert_eq!(s.catalog.photos().filter(|p| p.in_library()).count(), 1);
        let scan = s.execute("library.importPreview", &json!({"paths": [original]})).unwrap();
        assert_eq!(scan["duplicates"], 1, "the actual library photo still counts");
        assert_eq!(std::fs::read(&original).unwrap(), bytes);
        assert_eq!(std::fs::read(&twin).unwrap(), bytes);
        s.close_library().unwrap();
        let _ = std::fs::remove_dir_all(src);
        let _ = std::fs::remove_dir_all(lib);
    }
}

#[test]
fn local_twin_import_matches_the_library_photo_before_promoting() {
    use lightcraft_catalog::PhotoId;
    let src = temp_dir("local-twin-priority");
    let original = src.join("original.png");
    let twin = src.join("browsed.png");
    write_png(&original, 72);
    std::fs::copy(&original, &twin).unwrap();
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [original]})).unwrap();
    let id = r["imported"][0].as_u64().unwrap();
    s.execute("photo.rate", &json!({"ids": [id], "rating": 5})).unwrap();
    let r = s.execute("library.import", &json!({"paths": [twin], "local": true})).unwrap();
    let local = PhotoId(r["imported"][0].as_u64().unwrap());
    let scan = s.execute("library.importPreview", &json!({"paths": [twin]})).unwrap();
    assert_eq!(scan["duplicates"], 1, "{scan}");
    assert_eq!(scan["candidates"][0]["existing"], id);
    let r = s.execute("library.import", &json!({"paths": [twin]})).unwrap();
    assert_eq!(ids(&r, "imported"), 0);
    assert_eq!(r["duplicates"][0]["existing"], id);
    s.execute("photo.delete", &json!({"ids": [id]})).unwrap();
    let r = s.execute("library.import", &json!({"paths": [twin], "onDeleted": "skip"})).unwrap();
    assert_eq!(ids(&r, "imported"), 0, "skip must not promote the local twin: {r}");
    assert_eq!(r["duplicates"][0]["existingDeleted"], true);
    let r = s.execute("library.import", &json!({"paths": [twin]})).unwrap();
    assert_eq!(r["restored"], json!([id]));
    assert!(s.catalog.photo(local).unwrap().local);
    assert_eq!(s.catalog.photo(PhotoId(id)).unwrap().rating, 5);
    let _ = std::fs::remove_dir_all(src);
}

#[test]
fn local_twins_are_deduplicated_when_promoted_in_one_import() {
    let src = temp_dir("local-twin-batch");
    let a = src.join("a.png");
    let b = src.join("b.png");
    let c = src.join("c.png");
    write_png(&a, 73);
    std::fs::copy(&a, &b).unwrap();
    std::fs::copy(&a, &c).unwrap();
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [a, b], "local": true})).unwrap();
    assert_eq!(ids(&r, "imported"), 2, "browsing shows both paths: {r}");
    let scan = s.execute("library.importPreview", &json!({"paths": [a, b, c]})).unwrap();
    assert_eq!(scan["duplicates"], 2, "only one candidate per content: {scan}");
    let r = s.execute("library.import", &json!({"paths": [a, b, c]})).unwrap();
    assert_eq!(ids(&r, "imported"), 1, "{r}");
    assert_eq!(ids(&r, "duplicates"), 2);
    assert_eq!(s.catalog.photos().filter(|p| p.in_library()).count(), 1);
    assert_eq!(s.catalog.photos().filter(|p| p.local).count(), 1);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.catalog.photos().filter(|p| p.in_library()).count(), 0);
    assert_eq!(s.catalog.photos().filter(|p| p.local).count(), 2);
    let _ = std::fs::remove_dir_all(src);
}

#[test]
fn local_twin_promotion_counts_across_background_import_batches() {
    use crate::import::{ImportJob, ImportOptions, commit_prepared};
    let src = temp_dir("local-twin-worker");
    let a = src.join("a.png");
    let b = src.join("b.png");
    let c = src.join("c.png");
    write_png(&a, 74);
    std::fs::copy(&a, &b).unwrap();
    std::fs::copy(&a, &c).unwrap();
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [a, b], "local": true})).unwrap();
    let id = r["imported"][0].as_u64().unwrap();
    s.execute("photo.rate", &json!({"ids": [id], "rating": 4})).unwrap();
    let mut job = ImportJob::new(&mut s, ImportOptions::default()).unwrap();
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let first = job.prepare(&[a.to_string_lossy().to_string()], &cancel);
    let report = commit_prepared(&mut s, &job.opts, job.now(), first).unwrap();
    assert_eq!(report.imported, [id], "promote the existing record with its edits");
    assert_eq!(s.catalog.photo(lightcraft_catalog::PhotoId(id)).unwrap().rating, 4);
    let next = job.prepare(&[b.to_string_lossy().to_string(), c.to_string_lossy().to_string()], &cancel);
    let report = commit_prepared(&mut s, &job.opts, job.now(), next).unwrap();
    assert!(report.imported.is_empty());
    assert_eq!(report.duplicates.len(), 2);
    assert!(report.duplicates.iter().all(|d| d.existing == Some(id)));
    assert_eq!(s.catalog.photos().filter(|p| p.in_library()).count(), 1);
    let _ = std::fs::remove_dir_all(src);
}

/// A browsed file whose second copy fails stays browsed, so its content does not make a twin a duplicate.
#[test]
fn a_browsed_file_that_fails_its_second_copy_does_not_block_its_twin() {
    let root = temp_dir("local-twin-second-copy");
    let second = root.join("second");
    std::fs::create_dir(&second).unwrap();
    // a sits inside the second-copy folder, so its second copy is refused
    let (a, b) = (second.join("a.png"), root.join("b.png"));
    write_png(&a, 76);
    std::fs::copy(&a, &b).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [a], "local": true})).unwrap();
    let r = s.execute("library.import", &json!({"paths": [a, b], "secondCopy": second})).unwrap();
    assert_eq!(ids(&r, "failed"), 1, "{r}");
    assert_eq!(ids(&r, "imported"), 1, "{r}");
    assert_eq!(ids(&r, "duplicates"), 0, "{r}");
    assert_eq!(s.catalog.photos().filter(|p| p.local).count(), 1);
    assert_eq!(s.catalog.photos().filter(|p| p.in_library()).count(), 1);
    let _ = std::fs::remove_dir_all(root);
}

/// A browsed file that another application replaced since (it has another size) is not what its record says: the scan
/// reads it again, so the content stored at the browse (the old file's, which the library also has) doesn't make it a
/// duplicate, and importing it brings the record up to date as it joins the library.
#[test]
fn a_browsed_file_replaced_since_is_read_again_before_it_joins_the_library() {
    let src = temp_dir("browsed-replaced");
    let (a, b) = (src.join("a.png"), src.join("b.png"));
    write_png(&a, 75);
    std::fs::copy(&a, &b).unwrap();
    let mut s = Session::new().with_fs();
    // b is in the library; a was only browsed, with the same bytes
    s.execute("library.import", &json!({"paths": [b]})).unwrap();
    let r = s.execute("library.import", &json!({"paths": [a], "local": true})).unwrap();
    let id = r["imported"][0].as_u64().unwrap();
    let old = s.catalog.photo(lightcraft_catalog::PhotoId(id)).unwrap().content_hash.clone();
    let scan = s.execute("library.importPreview", &json!({"paths": [a]})).unwrap();
    assert_eq!(scan["candidates"][0]["duplicate"], "content", "the file is what was browsed, and the library has its bytes: {scan}");
    write_png_sized(&a, 9, 64, 40);
    let scan = s.execute("library.importPreview", &json!({"paths": [a]})).unwrap();
    assert!(scan["candidates"][0]["duplicate"].is_null(), "the file that is there now is new to the library: {scan}");
    assert_eq!(scan["candidates"][0]["width"], 64, "{scan}");
    assert_eq!(scan["candidates"][0]["local"], true, "it still says it was only browsed (Copy and Move leave it out): {scan}");
    assert_eq!(scan["candidates"][0]["existing"], id, "and names the record: {scan}");
    let r = s.execute("library.import", &json!({"paths": [a]})).unwrap();
    assert_eq!(r["imported"], json!([id]), "the same record joins the library: {r}");
    let p = s.catalog.photo(lightcraft_catalog::PhotoId(id)).unwrap();
    assert!(!p.local, "it is in the library now");
    assert_eq!((p.width, p.height, p.file_size), (64, 40, std::fs::metadata(&a).unwrap().len()), "the record describes the file it has now");
    assert_ne!(p.content_hash, old, "and holds its content, not the old file's");
    let _ = std::fs::remove_dir_all(src);
}

/// A virtual copy of a browsed photo shares its file: when the replaced file joins the library, the copy's cached
/// sources go too, and it renders what the file is now.
#[test]
fn a_virtual_copy_of_a_replaced_browsed_file_renders_the_new_file() {
    let src = temp_dir("browsed-replaced-copy");
    let a = src.join("a.png");
    write_png(&a, 75);
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [a], "local": true})).unwrap();
    let id = lightcraft_catalog::PhotoId(r["imported"][0].as_u64().unwrap());
    let r = s.execute("photo.virtualCopy", &json!({"ids": [id.0]})).unwrap();
    let copy = lightcraft_catalog::PhotoId(r["ids"][0].as_u64().unwrap());
    for p in [id, copy] {
        let img = s.render_now(p, 64, 64).unwrap().image;
        assert_eq!((img.width, img.height), (64, 43), "the browsed file, 48x32");
    }
    write_png_sized(&a, 9, 64, 40);
    let r = s.execute("library.import", &json!({"paths": [a]})).unwrap();
    assert_eq!(r["imported"], json!([id.0]), "the original joins the library, not its copy: {r}");
    for p in [id, copy] {
        let img = s.render_now(p, 64, 64).unwrap().image;
        assert_eq!((img.width, img.height), (64, 40), "photo {} renders the file it has now", p.0);
    }
    let _ = std::fs::remove_dir_all(src);
}

/// A browsed file replaced by a copy of a photo the library has is a duplicate of that photo, and its record stays
/// browsed.
#[test]
fn a_browsed_file_replaced_by_a_copy_of_a_library_photo_is_a_duplicate() {
    let src = temp_dir("browsed-replaced-dup");
    let (a, c) = (src.join("a.png"), src.join("c.png"));
    write_png(&a, 75);
    write_png_sized(&c, 9, 64, 40);
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [c]})).unwrap();
    let library_id = r["imported"][0].as_u64().unwrap();
    let r = s.execute("library.import", &json!({"paths": [a], "local": true})).unwrap();
    let id = r["imported"][0].as_u64().unwrap();
    std::fs::copy(&c, &a).unwrap();
    let scan = s.execute("library.importPreview", &json!({"paths": [a]})).unwrap();
    assert_eq!(scan["candidates"][0]["duplicate"], "content", "{scan}");
    assert_eq!(scan["candidates"][0]["existing"], library_id, "of the library's photo: {scan}");
    assert_eq!(scan["candidates"][0]["local"], true, "it is still the browsed record's file (Copy and Move leave it out): {scan}");
    let r = s.execute("library.import", &json!({"paths": [a]})).unwrap();
    assert_eq!(ids(&r, "imported"), 0, "{r}");
    assert_eq!(r["duplicates"][0]["existing"], library_id, "{r}");
    assert!(s.catalog.photo(lightcraft_catalog::PhotoId(id)).unwrap().local, "the record was not brought in");
    let _ = std::fs::remove_dir_all(src);
}
