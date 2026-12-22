//! Edit in External Editor: the copy, its stack, and editing again.

use super::*;

/// Edit in External Editor (engine half): a 16-bit TIFF `-Edit` copy with the edits, next to
/// the original, added and stacked on top of it; a second one doesn't overwrite the first.
#[test]
fn external_edit_copy_is_stacked() {
    let dir = temp_dir("extedit");
    let src = dir.join("beach.png");
    write_png(&src, 9);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let orig = s.active().unwrap();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 1.0})).unwrap();
    let r = s.execute("photo.editExternal", &json!({})).unwrap();
    let path = r["path"].as_str().unwrap().to_string();
    assert!(path.ends_with("beach-Edit.tif"), "{path}");
    let bytes = std::fs::read(&path).unwrap();
    let d = lightcraft_codecs::decode(&bytes, Default::default()).unwrap();
    assert_eq!(d.bit_depth, 16);
    let new = lightcraft_catalog::PhotoId(r["id"].as_u64().unwrap());
    assert_eq!(s.active(), Some(new));
    let st = s.catalog.stack_of(new).expect("stacked");
    assert_eq!((st.top(), st.photos.contains(&orig)), (new, true));
    let r2 = s.execute("photo.editExternal", &json!({"colorSpace": "proPhoto"})).unwrap();
    assert!(r2["path"].as_str().unwrap().ends_with("beach-Edit-Edit.tif") || r2["path"].as_str().unwrap().contains("-2"), "{r2}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A copy that can't be stacked is an error that names it; the copy stays on disk and in the library.
#[test]
fn external_edit_reports_a_failed_stack() {
    let dir = temp_dir("extedit-stack");
    let src = dir.join("beach.png");
    write_png(&src, 9);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let mut catalog = serde_json::to_value(&s.catalog).unwrap();
    catalog["next_stack"] = json!(u64::MAX);
    s.catalog = serde_json::from_value(catalog).unwrap();
    let err = s.execute("photo.editExternal", &json!({})).unwrap_err().to_string();
    assert!(err.contains("stack.group") && err.contains("beach-Edit.tif"), "{err}");
    assert!(dir.join("beach-Edit.tif").exists(), "the copy is kept");
    assert_eq!(s.catalog.photos().count(), 2, "and stays in the library");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A second Edit in External Editor on a photo whose first copy is unchanged renders the same bytes, which import skips
/// as a duplicate: the first copy is opened again and no new file is left behind.
#[test]
fn external_edit_again_on_an_unchanged_copy_still_works() {
    let dir = temp_dir("extedit-again");
    let src = dir.join("beach.png");
    write_png(&src, 9);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let orig = s.active().unwrap();
    let first = s.execute("photo.editExternal", &json!({})).unwrap();
    let first_path = first["path"].as_str().unwrap().to_string();
    // the editor was closed without saving: same photo, same settings
    s.execute("library.select", &json!({"ids": [orig.0]})).unwrap();
    let files = || std::fs::read_dir(&dir).unwrap().count();
    let before = files();
    let again = s.execute("photo.editExternal", &json!({})).expect("a second edit works");
    let again_path = again["path"].as_str().unwrap();
    assert!(std::path::Path::new(again_path).exists(), "{again}");
    assert_eq!(std::fs::read(again_path).unwrap(), std::fs::read(&first_path).unwrap(), "the same render");
    let id = lightcraft_catalog::PhotoId(again["id"].as_u64().unwrap());
    assert!(s.catalog.photo(id).is_some(), "the copy it hands to the editor is in the library: {again}");
    assert_eq!(s.active(), Some(id), "and selected, as a new copy is");
    assert!(files() <= before, "no orphan copy is left on disk ({} files before, {} after)", before, files());
    let _ = std::fs::remove_dir_all(&dir);
}

/// The unchanged copy was moved to Recently Deleted and its file is gone. Import then restores that photo with the file
/// just rendered, so that file must be kept.
#[test]
fn external_edit_again_after_the_copy_was_trashed_keeps_the_file_the_restored_copy_uses() {
    let dir = temp_dir("extedit-trashed");
    let src = dir.join("beach.png");
    write_png(&src, 9);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let orig = s.active().unwrap();
    let first = s.execute("photo.editExternal", &json!({})).unwrap();
    let copy = first["id"].as_u64().unwrap();
    // taken out of the original's stack, then deleted
    s.execute("stack.remove", &json!({"ids": [copy]})).unwrap();
    s.execute("photo.delete", &json!({"ids": [copy]})).unwrap();
    std::fs::remove_file(first["path"].as_str().unwrap()).unwrap();
    s.execute("library.select", &json!({"ids": [orig.0]})).unwrap();
    let again = s.execute("photo.editExternal", &json!({})).expect("editing works after the copy was trashed");
    let path = again["path"].as_str().unwrap();
    assert!(std::path::Path::new(path).exists(), "the copy handed to the editor has its file: {again}");
    let id = lightcraft_catalog::PhotoId(again["id"].as_u64().unwrap());
    let photo = s.catalog.photo(id).expect("in the library");
    assert!(!photo.deleted, "restored from Recently Deleted");
    assert_eq!(photo.source, lightcraft_catalog::Source::File { path: path.to_string() }, "and its file is there");
    let st = s.catalog.stack_of(id).expect("stacked on the original again");
    assert_eq!((st.top(), st.photos.contains(&orig)), (id, true));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The unchanged copy is still in the original's stack, but under it and collapsed. Like a new copy, it is put on top
/// and the stack opened, so the editor's file shows in the grid.
#[test]
fn external_edit_again_puts_a_hidden_copy_back_on_top_of_its_stack() {
    let dir = temp_dir("extedit-hidden");
    let src = dir.join("beach.png");
    write_png(&src, 9);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let orig = s.active().unwrap();
    let first = s.execute("photo.editExternal", &json!({})).unwrap();
    let copy = lightcraft_catalog::PhotoId(first["id"].as_u64().unwrap());
    // the original on top, the stack collapsed: the copy is hidden under it
    s.execute("stack.group", &json!({"ids": [orig.0, copy.0], "top": orig.0, "collapsed": true})).unwrap();
    let hidden = s.catalog.stack_of(copy).expect("stacked");
    assert_eq!((hidden.top(), hidden.collapsed), (orig, true));
    s.execute("library.select", &json!({"ids": [orig.0]})).unwrap();
    let again = s.execute("photo.editExternal", &json!({})).unwrap();
    assert_eq!(again["id"].as_u64(), Some(copy.0), "the same copy");
    let st = s.catalog.stack_of(copy).expect("still stacked");
    assert_eq!((st.top(), st.collapsed, st.photos.contains(&orig)), (copy, false, true));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The same bytes alone don't make another photo this photo's edit copy: an unrelated photo that holds the render is
/// not handed to the editor or stacked; the command fails and leaves no stray file.
#[test]
fn external_edit_again_does_not_reuse_an_unrelated_photo_with_the_same_bytes() {
    let dir = temp_dir("extedit-unrelated");
    let src = dir.join("beach.png");
    write_png(&src, 9);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let orig = s.active().unwrap();
    let first = s.execute("photo.editExternal", &json!({})).unwrap();
    let first_path = first["path"].as_str().unwrap().to_string();
    // the render's bytes now belong to a photo that is not the original's copy
    let unrelated = dir.join("holiday.tif");
    std::fs::copy(&first_path, &unrelated).unwrap();
    s.execute("photo.deletePermanently", &json!({"ids": [first["id"].as_u64().unwrap()]})).unwrap();
    std::fs::remove_file(&first_path).unwrap();
    let imported = s.execute("library.import", &json!({"paths": [unrelated.to_string_lossy()]})).unwrap();
    let other = lightcraft_catalog::PhotoId(imported["imported"][0].as_u64().expect("the unrelated photo is imported"));
    s.execute("library.select", &json!({"ids": [orig.0]})).unwrap();
    let files = || std::fs::read_dir(&dir).unwrap().count();
    let before = files();
    assert!(s.execute("photo.editExternal", &json!({})).is_err(), "not reused");
    assert!(s.catalog.stack_of(other).is_none(), "the unrelated photo is not stacked on the original");
    assert!(files() <= before, "no stray file left");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The library still has the copy but its file was removed outside the app: the editor is handed a file that exists,
/// never a path to the missing one, and nothing is orphaned.
#[test]
fn external_edit_again_hands_over_a_file_that_exists_when_the_copys_file_is_gone() {
    let dir = temp_dir("extedit-gone");
    let src = dir.join("beach.png");
    write_png(&src, 9);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let orig = s.active().unwrap();
    let first = s.execute("photo.editExternal", &json!({})).unwrap();
    std::fs::remove_file(first["path"].as_str().unwrap()).unwrap();
    s.execute("library.select", &json!({"ids": [orig.0]})).unwrap();
    let files = || std::fs::read_dir(&dir).unwrap().count();
    let before = files();
    let again = s.execute("photo.editExternal", &json!({})).expect("editing works when the copy's file is gone");
    let path = again["path"].as_str().unwrap();
    assert!(std::path::Path::new(path).is_file(), "the editor gets a file that exists: {again}");
    assert_eq!(files(), before + 1, "one new copy, nothing orphaned");
    let _ = std::fs::remove_dir_all(&dir);
}
