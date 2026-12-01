//! Import: recursive folders, duplicate detection by content, add vs copy into the library.

use std::path::Path;

use serde_json::{Value, json};

use crate::Session;

pub(crate) fn temp_dir(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("lc-import-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A small procedural PNG (distinct per seed).
fn write_png(path: &Path, seed: u8) {
    write_png_sized(path, seed, 48, 32);
}

/// [`write_png`] of another size: a replaced file is noticed by its size, as probes kept from a scan are.
fn write_png_sized(path: &Path, seed: u8, w: usize, h: usize) {
    let data: Vec<[u8; 4]> = (0..w * h).map(|i| [(i % w * 5) as u8, (i / w * 7) as u8, seed, 255]).collect();
    let img = li_raster::Rgba8 { width: w, height: h, data };
    let bytes = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

fn ids(v: &Value, key: &str) -> usize {
    v[key].as_array().map(Vec::len).unwrap_or(0)
}

#[test]
fn bugfix_save_o021_import_into_album_preserves_selection_and_interaction() {
    let src = temp_dir("bugfix-album-selection");
    write_png(&src.join("new.png"), 51);
    let mut s = Session::with_demo().with_fs();
    let selected = s.selection.clone();
    let a = s.execute("album.create", &json!({"name": "Import"})).unwrap()["id"].as_u64().unwrap();
    s.begin_interaction("Exposure").unwrap();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 1.0})).unwrap();
    let mut job = crate::import::ImportJob::new(&mut s, Default::default()).unwrap();
    let prepared = job.prepare_files(vec![src.join("new.png").to_string_lossy().into_owned()], &std::sync::atomic::AtomicBool::new(false));
    let r = s
        .execute_fn("library.import", |s| {
            let report = crate::import::commit_prepared(s, &job.opts, job.now(), prepared)?;
            crate::cmd::library::import_batch_done(s, report, Some(a), None)
        })
        .unwrap();
    assert_eq!(s.selection, selected);
    assert_eq!(s.interaction.as_ref().unwrap().photo, selected.active.unwrap());
    assert_eq!(s.catalog.album(lightcraft_catalog::AlbumId(a)).unwrap().photos.len(), 1);
    assert_eq!(r["imported"].as_array().unwrap().len(), 1);
    s.end_interaction().unwrap();
    std::fs::remove_dir_all(src).unwrap();
}

#[test]
fn recursive_import_with_duplicates() {
    let src = temp_dir("src");
    write_png(&src.join("a.png"), 1);
    write_png(&src.join("trip/b.png"), 2);
    write_png(&src.join("trip/day2/c.PNG"), 3);
    std::fs::copy(src.join("a.png"), src.join("trip/a-copy.png")).unwrap(); // same bytes
    write_png(&src.join(".hidden/x.png"), 9);
    std::fs::write(src.join("notes.txt"), "not a photo").unwrap();
    std::fs::write(src.join("trip/broken.jpg"), "garbage").unwrap();

    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    assert_eq!(r["scanned"], 5, "{r}"); // a, b, c, a-copy, broken (hidden + txt skipped)
    assert_eq!(ids(&r, "imported"), 3, "{r}");
    assert_eq!(ids(&r, "duplicates"), 1, "{r}");
    assert_eq!(r["duplicates"][0]["reason"], "content");
    assert_eq!(ids(&r, "failed"), 1, "{r}");
    assert_eq!(s.catalog.len(), 3);
    assert!(s.catalog.photos().all(|p| p.content_hash.as_ref().is_some_and(|h| h.len() == 64) && p.width == 48));

    // importing again: everything is a duplicate (by path), one undo step for the first import
    let r2 = s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    assert_eq!(ids(&r2, "imported"), 0);
    assert_eq!(r2["duplicates"].as_array().unwrap().iter().filter(|d| d["reason"] == "path").count(), 3);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.catalog.len(), 0);
    let _ = std::fs::remove_dir_all(&src);
}

#[test]
fn copy_into_library_and_persist() {
    let src = temp_dir("copysrc");
    let lib = temp_dir("copylib");
    write_png(&src.join("one.png"), 4);
    write_png(&src.join("sub/one.png"), 5); // same name, different content
    let mut s = Session::new().with_fs();
    assert!(s.execute("library.import", &json!({"paths": [src.to_string_lossy()], "mode": "copy"})).is_err(), "copy needs a library");
    s.open_library(&lib, false).unwrap();
    let r = s.execute("library.import", &json!({"paths": [src.to_string_lossy()], "mode": "copy"})).unwrap();
    assert_eq!(ids(&r, "imported"), 2, "{r}");
    let paths: Vec<String> = s
        .catalog
        .photos()
        .map(|p| match &p.source {
            lightcraft_catalog::Source::File { path } => path.clone(),
            _ => panic!(),
        })
        .collect();
    for p in &paths {
        assert!(Path::new(p).starts_with(lib.join("Originals")), "{p}");
        assert!(Path::new(p).exists());
    }
    assert_ne!(paths[0], paths[1], "unique names");
    // originals deleted from the source: the library copies remain usable after a restart
    std::fs::remove_dir_all(&src).unwrap();
    drop(s);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    assert_eq!(s.catalog.len(), 2);
    let id = s.catalog.photos().next().unwrap().id;
    assert!(s.render_now(id, 32, 32).is_ok());
    // the library folder itself is never re-imported
    let r = s.execute("library.import", &json!({"paths": [lib.to_string_lossy()]})).unwrap();
    assert_eq!(r["scanned"], 0, "{r}");
    let _ = std::fs::remove_dir_all(&lib);
}

#[test]
fn civil_dates() {
    assert_eq!(crate::import::civil(0), "1970-01-01T00:00:00");
    assert_eq!(crate::import::civil(951_782_400), "2000-02-29T00:00:00");
    assert_eq!(crate::import::civil(1_790_000_000), "2026-09-21T14:13:20");
}

#[test]
fn browsing_a_folder_lists_its_photos_without_adding_them() {
    use crate::LibrarySource;
    let dir = std::env::temp_dir().join(format!("lc-browse-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    let png = |p: &std::path::Path, seed: u8| {
        let img = li_raster::Rgba8::from_fn(16, 12, |x, y| [(x * 9) as u8, (y * 11) as u8, seed, 255]);
        let b = crate::export::encode_image(&img, &crate::export::ExportOptions { format: crate::export::ExportFormat::Png, ..Default::default() })
            .unwrap();
        std::fs::write(p, b).unwrap();
    };
    png(&dir.join("a.png"), 1);
    png(&dir.join("b.png"), 2);
    png(&dir.join("sub/c.png"), 3);
    std::fs::write(dir.join("notes.txt"), "x").unwrap();
    let mut s = Session::new().with_fs();
    let r = s.execute("library.browse", &serde_json::json!({"path": dir.to_string_lossy()})).unwrap();
    assert_eq!(r["photos"], 2, "{r}");
    assert_eq!(s.source, LibrarySource::Folder);
    assert_eq!(s.visible_cloned().len(), 2);
    // not in the library
    s.execute("library.source", &serde_json::json!({"kind": "all"})).unwrap();
    assert!(s.visible_cloned().is_empty(), "browsed photos stay out of All Photos");
    assert_eq!(s.execute("catalog.stats", &serde_json::json!({})).unwrap()["photos"], 0, "nor in the counts");
    assert!(s.catalog.date_groups().is_empty());
    // subfolders; browsing again reuses the photos
    let r = s.execute("library.browse", &serde_json::json!({"path": dir.to_string_lossy(), "subfolders": true})).unwrap();
    assert_eq!((r["photos"].as_u64(), r["new"].as_u64()), (Some(3), Some(1)));
    // add one to the library
    let first = s.visible_cloned()[0];
    s.execute("photo.addToLibrary", &serde_json::json!({"ids": [first.0]})).unwrap();
    // importing the folder for real brings in the rest (no duplicates of the browsed ones)
    let r = s.execute("library.import", &serde_json::json!({"paths": [dir.to_string_lossy()]})).unwrap();
    assert_eq!(r["imported"].as_array().map(Vec::len), Some(2), "{r}");
    s.execute("library.source", &serde_json::json!({"kind": "all"})).unwrap();
    assert_eq!(s.visible_cloned().len(), 3);
    assert_eq!(s.catalog.photos().count(), 3);
    assert!(s.execute("library.browse", &serde_json::json!({"path": dir.join("a.png").to_string_lossy()})).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

/// Photos a.png, b.png, c.png imported from `old`, then: a renamed into `moved`; b renamed, with
/// an impostor (same name and size, other bytes) under its old name; c gone, with two impostors.
fn renamed_and_ambiguous_scene(tag: &str) -> (std::path::PathBuf, Session) {
    let dir = temp_dir(tag);
    std::fs::create_dir_all(dir.join("old")).unwrap();
    std::fs::create_dir_all(dir.join("moved/real")).unwrap();
    for (n, seed) in [("a.png", 1), ("b.png", 2), ("c.png", 3)] {
        write_png(&dir.join("old").join(n), seed);
    }
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [dir.join("old").to_string_lossy()]})).unwrap();
    let impostor = |src: &Path, dst: &Path| {
        let mut b = std::fs::read(src).unwrap();
        let k = b.len() - 20;
        b[k] ^= 0xff;
        std::fs::write(dst, b).unwrap();
    };
    std::fs::rename(dir.join("old/a.png"), dir.join("moved/Trip-001.png")).unwrap();
    impostor(&dir.join("old/b.png"), &dir.join("moved/b.png"));
    std::fs::rename(dir.join("old/b.png"), dir.join("moved/real/Trip-002.png")).unwrap();
    impostor(&dir.join("old/c.png"), &dir.join("moved/c.png"));
    impostor(&dir.join("old/c.png"), &dir.join("moved/real/c.png"));
    std::fs::remove_file(dir.join("old/c.png")).unwrap();
    (dir, s)
}

/// Issue #105: Find Missing finds renamed files by content, prefers the content match over a
/// same-name same-size impostor, and skips (reports) photos it can't tell apart.
#[test]
fn find_missing_matches_renamed_files_by_content() {
    let (dir, mut s) = renamed_and_ambiguous_scene("missing-content");
    let r = s.execute("library.findMissing", &json!({"folder": dir.join("moved").to_string_lossy()})).unwrap();
    let found = r["found"].as_array().unwrap();
    assert_eq!(found.len(), 2, "{r}");
    let to = |name: &str| {
        found.iter().find(|f| f["from"].as_str().unwrap().ends_with(name)).map(|f| (f["to"].as_str().unwrap().to_string(), f["by"].clone()))
    };
    assert_eq!(to("a.png"), Some((dir.join("moved").join("Trip-001.png").to_string_lossy().to_string(), json!("content"))));
    assert_eq!(
        to("b.png"),
        Some((dir.join("moved").join("real").join("Trip-002.png").to_string_lossy().to_string(), json!("content"))),
        "not the impostor"
    );
    assert_eq!(r["missing"], 1);
    assert_eq!(r["ambiguous"][0]["candidates"].as_array().map(Vec::len), Some(2), "{r}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A renamed file whose size is unknown (0, as libraries from another system can have) but whose
/// content hash is known is still found by content: the hash alone confirms it is the same photo.
#[test]
fn find_missing_matches_renamed_file_by_content_without_size() {
    use lightcraft_catalog::{Op, Photo, Source};
    let dir = temp_dir("missing-no-size");
    std::fs::create_dir_all(dir.join("found")).unwrap();
    let content = b"same pixels as the original";
    let renamed = dir.join("found").join("Trip-001.png");
    std::fs::write(&renamed, content).unwrap();
    let mut s = Session::new();
    let id = s.catalog.alloc_photo_id();
    let gone = dir.join("gone").join("orig.png").to_string_lossy().into_owned();
    let mut p = Photo::new(id, Source::File { path: gone }, "orig.png", "PNG", 48, 32, "2026-01-01T10:00:00");
    p.file_size = 0;
    p.content_hash = Some(lightcraft_preview::ContentId::of(content).to_string());
    s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let r = s.execute("library.findMissing", &json!({"folder": dir.join("found").to_string_lossy()})).unwrap();
    assert_eq!(r["found"].as_array().map(Vec::len), Some(1), "{r}");
    assert_eq!(r["found"][0]["to"], json!(renamed.to_string_lossy().to_string()), "{r}");
    assert_eq!(r["found"][0]["by"], json!("content"), "{r}");
    assert_eq!(r["missing"], 0, "{r}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Issue #104: the app plans Find Missing on a worker thread (no session) and relinks the plan
/// afterwards; that gives exactly what the synchronous command gives — renamed files by content,
/// impostors and look-alikes skipped (`ambiguous`).
#[test]
fn find_missing_planned_on_a_worker_matches_the_command() {
    use crate::cmd::missing::{find_candidates, plan_find_missing};
    let (dir, mut s) = renamed_and_ambiguous_scene("missing-worker");
    let folder = dir.join("moved").to_string_lossy().to_string();
    let candidates = find_candidates(&s.catalog);
    let f = folder.clone();
    let plan = std::thread::spawn(move || plan_find_missing(&candidates, &f)).join().unwrap().unwrap();
    assert_eq!((plan.found.len(), plan.missing, plan.ambiguous.len()), (2, 1, 1), "{plan:?}");
    let applied = s.execute("library.findMissing", &plan.to_json()).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.execute("library.missing", &json!({})).unwrap().as_array().map(Vec::len), Some(3), "undo restores all three");
    let direct = s.execute("library.findMissing", &json!({"folder": folder})).unwrap();
    assert_eq!(applied, direct);
    assert_eq!(direct["found"].as_array().map(Vec::len), Some(2), "{direct}");
    assert_eq!(direct["ambiguous"].as_array().map(Vec::len), Some(1), "{direct}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Issue #104: a plan made on a worker is re-checked when it is applied: a photo relinked
/// meanwhile is left alone, and a file that is now another photo's original isn't used.
#[test]
fn find_missing_plan_is_rechecked_when_applied() {
    use crate::cmd::missing::{find_candidates, plan_find_missing};
    let (dir, mut s) = renamed_and_ambiguous_scene("missing-recheck");
    let plan = plan_find_missing(&find_candidates(&s.catalog), &dir.join("moved").to_string_lossy()).unwrap();
    let to = |name: &str| plan.found.iter().find(|f| f.from.ends_with(name)).unwrap().clone();
    let (a, b) = (to("a.png"), to("b.png"));
    // meanwhile: a is relinked by hand (elsewhere), and the ambiguous c is pointed at b's file
    std::fs::copy(&a.to, dir.join("a-elsewhere.png")).unwrap();
    s.execute("photo.relink", &json!({"id": a.id.0, "path": dir.join("a-elsewhere.png").to_string_lossy()})).unwrap();
    let c = plan.ambiguous[0].id;
    s.execute("photo.relink", &json!({"id": c.0, "path": b.to})).unwrap();
    let r = s.execute("library.findMissing", &plan.to_json()).unwrap();
    assert_eq!(r["found"].as_array().map(Vec::len), Some(0), "{r}");
    assert_eq!(r["ambiguous"].as_array().map(Vec::len), Some(0), "c isn't missing any more: {r}");
    assert_eq!(r["missing"], 1, "b stays missing: its file is c's now: {r}");
    let path_of = |id: lightcraft_catalog::PhotoId| match &s.catalog.photo(id).unwrap().source {
        lightcraft_catalog::Source::File { path } => path.clone(),
        _ => String::new(),
    };
    assert_eq!(path_of(a.id), dir.join("a-elsewhere.png").to_string_lossy());
    assert_eq!(path_of(b.id), b.from);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn missing_files_are_found_and_relinked() {
    let dir = std::env::temp_dir().join(format!("lc-missing-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("old")).unwrap();
    std::fs::create_dir_all(dir.join("moved/deeper")).unwrap();
    let png = |p: &std::path::Path, seed: u8| {
        let img = li_raster::Rgba8::from_fn(16, 12, |x, y| [(x * 9) as u8, (y * 11) as u8, seed, 255]);
        let b = crate::export::encode_image(&img, &crate::export::ExportOptions { format: crate::export::ExportFormat::Png, ..Default::default() })
            .unwrap();
        std::fs::write(p, b).unwrap();
    };
    png(&dir.join("old/a.png"), 1);
    png(&dir.join("old/b.png"), 2);
    let mut s = Session::new().with_fs();
    s.execute("library.import", &serde_json::json!({"paths": [dir.join("old").to_string_lossy()]})).unwrap();
    assert_eq!(s.execute("library.missing", &serde_json::json!({})).unwrap().as_array().map(Vec::len), Some(0));
    // the files move away
    std::fs::rename(dir.join("old/a.png"), dir.join("moved/a.png")).unwrap();
    std::fs::rename(dir.join("old/b.png"), dir.join("moved/deeper/b.png")).unwrap();
    let m = s.execute("library.missing", &serde_json::json!({})).unwrap();
    assert_eq!(m.as_array().map(Vec::len), Some(2));
    s.execute("library.source", &serde_json::json!({"kind": "missing"})).unwrap();
    assert_eq!(s.visible_cloned().len(), 2, "the Missing Photos source lists them");
    s.execute("library.source", &serde_json::json!({"kind": "all"})).unwrap();
    // one by hand
    let id = m[0]["id"].as_u64().unwrap();
    let name = std::path::Path::new(m[0]["path"].as_str().unwrap()).file_name().unwrap().to_string_lossy().to_string();
    let new = if name == "a.png" { dir.join("moved/a.png") } else { dir.join("moved/deeper/b.png") };
    s.execute("photo.relink", &serde_json::json!({"id": id, "path": new.to_string_lossy()})).unwrap();
    assert_eq!(s.execute("library.missing", &serde_json::json!({})).unwrap().as_array().map(Vec::len), Some(1));
    assert!(s.execute("photo.relink", &serde_json::json!({"id": id, "path": dir.join("nope.png").to_string_lossy()})).is_err());
    // the rest by searching a folder
    let r = s.execute("library.findMissing", &serde_json::json!({"folder": dir.join("moved").to_string_lossy()})).unwrap();
    assert_eq!((r["found"].as_array().map(Vec::len), r["missing"].as_u64()), (Some(1), Some(0)), "{r}");
    // undo points the photo back at the old path but doesn't move any file
    s.execute("edit.undo", &serde_json::json!({})).unwrap();
    assert_eq!(s.execute("library.missing", &serde_json::json!({})).unwrap().as_array().map(Vec::len), Some(1));
    assert!(dir.join("moved/a.png").exists() && dir.join("moved/deeper/b.png").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn recently_added_covers_recent_imports_newest_first() {
    let dir = std::env::temp_dir().join(format!("lc-recent-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let png = |name: &str, seed: u8| {
        let img = li_raster::Rgba8::from_fn(16, 12, |x, y| [(x * 9) as u8, (y * 11) as u8, seed, 255]);
        let b = crate::export::encode_image(&img, &crate::export::ExportOptions { format: crate::export::ExportFormat::Png, ..Default::default() })
            .unwrap();
        std::fs::write(dir.join(name), b).unwrap();
        dir.join(name).to_string_lossy().to_string()
    };
    let mut s = Session::new().with_fs();
    // three imports: 60 days ago, 10 days ago, today
    for (when, name, seed) in [("2026-08-01T09:00:00", "old.png", 1), ("2026-09-20T09:00:00", "mid.png", 2), ("2026-09-30T09:00:00", "new.png", 3)] {
        let path = png(name, seed);
        let w = when.to_string();
        s.clock = Box::new(move || w.clone());
        s.execute("library.import", &serde_json::json!({"paths": [path]})).unwrap();
    }
    s.execute("library.source", &serde_json::json!({"kind": "recentlyAdded"})).unwrap();
    let names: Vec<String> = s.visible_cloned().iter().map(|id| s.catalog.photo(*id).unwrap().file_name.clone()).collect();
    assert_eq!(names, ["new.png", "mid.png"], "the last 30 days, newest import first");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Copy imports: a destination folder, flat / by-month folders, renamed copies (numbered in
/// import order), and a metadata preset on every photo.
#[test]
fn copy_with_destination_organize_rename_and_metadata_preset() {
    let src = temp_dir("orgsrc");
    let dest = temp_dir("orgdest");
    write_png(&src.join("a.png"), 1);
    write_png(&src.join("b.png"), 2);
    let mut s = Session::new().with_fs();
    s.execute("metadata.savePreset", &json!({"name": "Studio", "fields": {"copyright": "© Studio", "creator": "Sam"}})).unwrap();
    assert!(s.execute("library.import", &json!({"paths": [src.to_string_lossy()], "metadataPreset": "Nope"})).is_err());
    assert!(s.execute("library.import", &json!({"paths": [src.to_string_lossy()], "mode": "copy", "organize": "weekly"})).is_err());
    let r = s
        .execute(
            "library.import",
            &json!({"paths": [src.to_string_lossy()], "mode": "copy", "destination": dest.to_string_lossy(), "organize": "flat",
                    "rename": "Shoot-{seq:3}", "renameStart": 7, "metadataPreset": "Studio"}),
        )
        .unwrap();
    assert_eq!(ids(&r, "imported"), 2, "{r}");
    let mut names: Vec<String> = s.catalog.photos().map(|p| p.file_name.clone()).collect();
    names.sort();
    assert_eq!(names, ["Shoot-007.png", "Shoot-008.png"], "catalogued under the new names");
    assert!(dest.join("Shoot-007.png").exists() && dest.join("Shoot-008.png").exists(), "flat: straight into the destination");
    assert!(s.catalog.photos().all(|p| p.meta.copyright == "© Studio" && p.meta.creator == "Sam"));
    // by month, no library needed when a destination is given
    let dest2 = temp_dir("orgdest2");
    write_png(&src.join("c.png"), 3);
    let r = s
        .execute(
            "library.import",
            &json!({"paths": [src.join("c.png").to_string_lossy()], "mode": "copy", "destination": dest2.to_string_lossy(), "organize": "month"}),
        )
        .unwrap();
    assert_eq!(ids(&r, "imported"), 1, "{r}");
    let p = s.catalog.photos().find(|p| p.file_name == "c.png").unwrap();
    let lightcraft_catalog::Source::File { path } = &p.source else { panic!() };
    let rel = Path::new(path).strip_prefix(&dest2).unwrap();
    assert_eq!(rel.components().count(), 3, "YYYY/YYYY-MM/c.png: {rel:?}");
    assert_eq!(rel.parent().unwrap().file_name().unwrap().len(), 7);
    for d in [&src, &dest, &dest2] {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// Copy with a custom folder template: `{date:%Y}/{date:%Y%m%d}` files a photo under
/// `2026/20260114/` (an undated file by the import time); templates that would leave the
/// destination are refused.
#[test]
fn copy_with_a_folder_template() {
    let src = temp_dir("tplsrc");
    let dest = temp_dir("tpldest");
    write_png(&src.join("a.png"), 1);
    let mut s = Session::new().with_fs();
    s.clock = Box::new(|| "2026-01-14T05:58:48".to_string());
    for bad in ["../{date}", "/tmp/{date}", "{date:%Y}/../x", "C:/x"] {
        let r = s.execute(
            "library.import",
            &json!({"paths": [src.to_string_lossy()], "mode": "copy", "destination": dest.to_string_lossy(), "organize": bad}),
        );
        assert!(r.is_err(), "{bad} should be refused");
    }
    assert_eq!(s.catalog.len(), 0);
    let r = s
        .execute(
            "library.import",
            &json!({"paths": [src.to_string_lossy()], "mode": "copy", "destination": dest.to_string_lossy(), "organize": "{date:%Y}/{date:%Y%m%d}"}),
        )
        .unwrap();
    assert_eq!(ids(&r, "imported"), 1, "{r}");
    assert!(dest.join("2026").join("20260114").join("a.png").is_file());
    for d in [&src, &dest] {
        let _ = std::fs::remove_dir_all(d);
    }
}

/// Auto import: files in the watched folder are added once their size held between two scans,
/// into the named album; non-photos are tried once; the selection stays put.
#[test]
fn auto_import_watched_folder() {
    let dir = temp_dir("watch");
    let mut s = Session::new().with_fs();
    assert!(s.execute("library.autoImport", &json!({"folder": dir.join("nope").to_string_lossy()})).is_err());
    s.execute("library.autoImport", &json!({"folder": dir.to_string_lossy(), "album": "Tethered"})).unwrap();
    assert_eq!(s.execute("library.autoImportScan", &json!({})).unwrap()["imported"], json!([]));
    write_png(&dir.join("one.png"), 1);
    std::fs::write(dir.join("notes.txt"), "not a photo").unwrap();
    // first sight: wait (it may still be copying)
    assert_eq!(s.execute("library.autoImportScan", &json!({})).unwrap()["imported"], json!([]));
    let r = s.execute("library.autoImportScan", &json!({})).unwrap();
    assert_eq!(r["imported"].as_array().unwrap().len(), 1, "{r}");
    let album = s.catalog.albums().find(|a| a.name == "Tethered").expect("album").id;
    assert_eq!(s.catalog.album_count(album), 1);
    assert!(s.selection.ids.is_empty(), "arrivals don't take the selection");
    // nothing new: nothing happens, and the text file isn't retried
    for _ in 0..2 {
        assert_eq!(s.execute("library.autoImportScan", &json!({})).unwrap()["imported"], json!([]));
    }
    write_png(&dir.join("two.png"), 2);
    s.execute("library.autoImportScan", &json!({})).unwrap();
    s.execute("library.autoImportScan", &json!({})).unwrap();
    assert_eq!(s.catalog.album_count(album), 2);
    s.execute("library.autoImport", &json!({"folder": null})).unwrap();
    assert_eq!(s.execute("library.autoImportScan", &json!({})).unwrap()["folder"], json!(null));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Smart previews: with the original offline the photo still renders (and edits apply) from
/// its proxy; without the proxy it can't be opened.
#[test]
fn smart_previews_stand_in_for_offline_originals() {
    let src = temp_dir("smartsrc");
    let lib = temp_dir("smartlib");
    write_png(&src.join("a.png"), 7);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    s.execute("library.import", &json!({"paths": [src.join("a.png").to_string_lossy()]})).unwrap();
    let id = s.active().unwrap();
    let r = s.execute("library.smartPreviews", &json!({})).unwrap();
    assert_eq!(r["built"], 1, "{r}");
    assert_eq!(s.execute("photo.smartPreview", &json!({})).unwrap(), json!({"smartPreview": true, "originalOnline": true}));
    let online = s.render_now(id, 48, 32).unwrap().image;
    // the drive goes away
    std::fs::rename(&src, src.with_extension("offline")).unwrap();
    s.media.forget(id);
    assert_eq!(s.execute("photo.smartPreview", &json!({})).unwrap()["originalOnline"], false);
    let offline = s.render_now(id, 48, 32).expect("renders from the smart preview").image;
    let diff: f64 = online.data.iter().zip(&offline.data).map(|(a, b)| (a[0] as f64 - b[0] as f64).abs()).sum::<f64>() / online.data.len() as f64;
    assert!(diff < 6.0, "the proxy looks like the original: {diff}");
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 1.0})).unwrap();
    s.media.forget(id);
    assert_ne!(s.render_now(id, 48, 32).unwrap().image.data, offline.data, "edits apply offline");
    // without the proxy it can't be opened
    s.execute("library.smartPreviews", &json!({"discard": true})).unwrap();
    s.media.forget(id);
    assert!(s.render_now(id, 48, 32).is_err());
    let _ = std::fs::remove_dir_all(src.with_extension("offline"));
    let _ = std::fs::remove_dir_all(&lib);
}

/// Issue #106: a smart preview cut short (crash, full drive) counted as built forever and failed
/// exactly when the original went offline. Writes are atomic now, and a damaged proxy is not
/// reported as present and is rebuilt.
#[test]
fn damaged_smart_previews_are_rebuilt_and_failed_writes_leave_none() {
    let src = temp_dir("smartdmg-src");
    let lib = temp_dir("smartdmg-lib");
    write_png(&src.join("a.png"), 5);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    s.execute("library.import", &json!({"paths": [src.join("a.png").to_string_lossy()]})).unwrap();
    let id = s.active().unwrap();
    let dir = s.media.smart_dir.clone().unwrap();
    let file = dir.join(crate::smart::file_name(s.catalog.photo(id).unwrap()));
    {
        let _fault = li_fs::fail_writes_after(64);
        let r = s.execute("library.smartPreviews", &json!({})).unwrap();
        assert_eq!((r["built"].as_u64(), r["failed"].as_array().map(Vec::len)), (Some(0), Some(1)), "{r}");
    }
    assert!(!file.exists(), "no partial proxy");
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0, "no temp file left");
    assert_eq!(s.execute("photo.smartPreview", &json!({})).unwrap()["smartPreview"], false);

    let r = s.execute("library.smartPreviews", &json!({})).unwrap();
    assert_eq!((r["built"].as_u64(), r["repaired"].as_u64()), (Some(1), Some(0)), "{r}");
    assert!(crate::smart::is_valid(&file));
    // cut short, as by a crash before the fix
    let full = std::fs::read(&file).unwrap();
    std::fs::write(&file, &full[..full.len() / 2]).unwrap();
    assert!(!crate::smart::is_valid(&file));
    assert_eq!(s.execute("photo.smartPreview", &json!({})).unwrap()["smartPreview"], false, "not counted as there");
    let r = s.execute("library.smartPreviews", &json!({})).unwrap();
    assert_eq!((r["built"].as_u64(), r["repaired"].as_u64()), (Some(1), Some(1)), "{r}");
    assert_eq!(std::fs::read(&file).unwrap(), full, "rebuilt whole");
    // the app's background build (issue #104) checks and repairs the same way, on a worker thread
    std::fs::write(&file, &full[..full.len() / 2]).unwrap();
    let r = s.execute("library.smartPreviews", &json!({"background": true})).unwrap();
    assert_eq!(r["what"], "smart previews", "{r}");
    let t0 = std::time::Instant::now();
    let r = loop {
        let r = s.execute("library.previewProgress", &json!({})).unwrap();
        if r["running"] == false || t0.elapsed() > std::time::Duration::from_secs(60) {
            break r;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    };
    assert_eq!((r["done"].as_u64(), r["failed"].as_u64(), r["repaired"].as_u64()), (Some(1), Some(0), Some(1)), "{r}");
    assert_eq!(std::fs::read(&file).unwrap(), full, "rebuilt whole in the background");
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// Folder rename / move on disk: files and sidecars go along, the photos are relinked and
/// still render; clashes and moving into itself are refused.
#[test]
fn folders_rename_and_move_with_their_photos() {
    let root = temp_dir("folders");
    let a = root.join("Trip");
    write_png(&a.join("one.png"), 3);
    std::fs::write(a.join("one.xmp"), "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"/>").unwrap();
    std::fs::create_dir_all(root.join("Taken")).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [a.to_string_lossy()]})).unwrap();
    let id = s.active().unwrap();
    assert!(s.execute("folder.rename", &json!({"path": a.to_string_lossy(), "name": "Taken"})).is_err(), "name taken");
    assert!(s.execute("folder.rename", &json!({"path": a.to_string_lossy(), "name": "a/b"})).is_err());
    // named through '..', the folder would be renamed on disk with no photo relinked
    let alias = root.join("Trip").join("..").join("Trip").to_string_lossy().to_string();
    assert!(s.execute("folder.rename", &json!({"path": alias, "name": "Alias"})).is_err(), "even named through '..'");
    assert!(s.execute("folder.move", &json!({"path": alias, "into": root.join("Archive").to_string_lossy()})).is_err());
    assert!(a.join("one.png").exists() && !root.join("Alias").exists() && !root.join("Archive").exists());
    let r = s.execute("folder.rename", &json!({"path": a.to_string_lossy(), "name": "Italy 2026"})).unwrap();
    assert_eq!(r["relinked"], 1);
    let b = root.join("Italy 2026");
    assert!(b.join("one.png").exists() && b.join("one.xmp").exists() && !a.exists());
    let path = |s: &Session| match &s.catalog.photo(id).unwrap().source {
        lightcraft_catalog::Source::File { path } => path.clone(),
        _ => panic!(),
    };
    assert_eq!(path(&s), b.join("one.png").to_string_lossy());
    s.media.forget(id);
    assert!(s.render_now(id, 16, 16).is_ok());
    assert!(s.execute("folder.move", &json!({"path": b.to_string_lossy(), "into": b.join("deeper").to_string_lossy()})).is_err(), "not into itself");
    let r = s.execute("folder.move", &json!({"path": b.to_string_lossy(), "into": root.join("Archive").to_string_lossy()})).unwrap();
    assert_eq!(r["relinked"], 1);
    assert_eq!(path(&s), root.join("Archive").join("Italy 2026").join("one.png").to_string_lossy());
    let _ = std::fs::remove_dir_all(&root);
}

/// Rename / Move Folder are undo steps (issue #97): undo renames the folder back on disk (files and
/// sidecars along) and restores the photos' paths, redo repeats it; a destination taken in the
/// meantime is never overwritten — the step is refused, reported and stays on the stack.
#[test]
fn folder_rename_and_move_undo_and_redo_on_disk() {
    let root = temp_dir("folders-undo");
    let a = root.join("Trip");
    write_png(&a.join("one.png"), 3);
    std::fs::write(a.join("one.xmp"), "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"/>").unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [a.to_string_lossy()]})).unwrap();
    let id = s.active().unwrap();
    let path = |s: &Session| match &s.catalog.photo(id).unwrap().source {
        lightcraft_catalog::Source::File { path } => path.clone(),
        _ => panic!(),
    };
    let undo0 = s.undo.len();
    let b = root.join("Italy");
    s.execute("folder.rename", &json!({"path": a.to_string_lossy(), "name": "Italy"})).unwrap();
    assert_eq!(s.undo.len(), undo0 + 1, "one undo step");
    assert!(s.undo.last().unwrap().label.contains("Rename Folder"));
    assert!(b.join("one.png").exists() && !a.exists());

    s.execute("edit.undo", &json!({})).unwrap();
    assert!(a.join("one.png").exists() && a.join("one.xmp").exists() && !b.exists(), "renamed back on disk");
    assert_eq!(path(&s), a.join("one.png").to_string_lossy());
    s.media.forget(id);
    assert!(s.render_now(id, 16, 16).is_ok());

    s.execute("edit.redo", &json!({})).unwrap();
    assert!(b.join("one.png").exists() && b.join("one.xmp").exists() && !a.exists());
    assert_eq!(path(&s), b.join("one.png").to_string_lossy());

    // the old name is taken now: undo is refused, nothing is overwritten, the step stays
    std::fs::create_dir_all(&a).unwrap();
    std::fs::write(a.join("keep.txt"), "mine").unwrap();
    let undo_n = s.undo.len();
    let e = s.execute("edit.undo", &json!({})).unwrap_err().to_string();
    assert!(e.contains("already exists"), "{e}");
    assert_eq!(s.undo.len(), undo_n, "the step stays on the stack");
    assert_eq!(std::fs::read_to_string(a.join("keep.txt")).unwrap(), "mine");
    assert!(b.join("one.png").exists());
    assert_eq!(path(&s), b.join("one.png").to_string_lossy());
    std::fs::remove_dir_all(&a).unwrap();

    // move into another folder, undo, redo
    let into = root.join("Archive");
    s.execute("folder.move", &json!({"path": b.to_string_lossy(), "into": into.to_string_lossy()})).unwrap();
    let moved = into.join("Italy");
    assert_eq!(path(&s), moved.join("one.png").to_string_lossy());
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(b.join("one.png").exists() && !moved.exists());
    assert_eq!(path(&s), b.join("one.png").to_string_lossy());
    // the redo target is taken (even by an empty folder): refused, nothing replaced
    std::fs::create_dir_all(&moved).unwrap();
    assert!(s.execute("edit.redo", &json!({})).is_err());
    assert!(b.join("one.png").exists());
    std::fs::remove_dir(&moved).unwrap();
    s.execute("edit.redo", &json!({})).unwrap();
    assert!(moved.join("one.png").exists() && moved.join("one.xmp").exists() && !b.exists());
    assert_eq!(path(&s), moved.join("one.png").to_string_lossy());
    let _ = std::fs::remove_dir_all(&root);
}

/// Assisted culling: a burst (same scene, seconds apart) of a sharp and two soft shots, plus an
/// unrelated photo: the burst is grouped, the sharp one is its best, blurry shots can be rejected.
#[test]
fn assisted_culling_groups_bursts_and_scores_focus() {
    let dir = temp_dir("cull");
    let scene = lightcraft_scenes::demo_library()[0].render(480, 320);
    let soften = |img: &li_raster::RgbFrame, r: usize| {
        let (w, h) = (img.width, img.height);
        let mut out = img.clone();
        for y in 0..h {
            for x in 0..w {
                let (mut acc, mut n) = ([0f32; 3], 0.0);
                for yy in y.saturating_sub(r)..(y + r + 1).min(h) {
                    for xx in x.saturating_sub(r)..(x + r + 1).min(w) {
                        let c = img.data[yy * w + xx];
                        acc = [acc[0] + c[0], acc[1] + c[1], acc[2] + c[2]];
                        n += 1.0;
                    }
                }
                out.data[y * w + x] = acc.map(|v| v / n);
            }
        }
        out
    };
    let save = |img: &li_raster::RgbFrame, name: &str| {
        let data: Vec<[u8; 4]> = img
            .data
            .iter()
            .map(|c| {
                let e = |v: f32| (li_color::transfer::linear_to_srgb(v.clamp(0.0, 1.0)) * 255.0).round() as u8;
                [e(c[0]), e(c[1]), e(c[2]), 255]
            })
            .collect();
        let png = lightcraft_codecs::encode_png(
            &lightcraft_codecs::EncodeImage::rgba8(&li_raster::Rgba8 { width: img.width, height: img.height, data }),
            &Default::default(),
        )
        .unwrap();
        std::fs::write(dir.join(name), png).unwrap();
    };
    save(&soften(&scene, 3), "a_soft.png");
    save(&scene, "b_sharp.png");
    save(&soften(&scene, 6), "c_softer.png");
    save(&lightcraft_scenes::demo_library()[7].render(480, 320), "d_other.png");
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [dir.to_string_lossy()]})).unwrap();
    let ids: Vec<u64> = r["imported"].as_array().unwrap().iter().filter_map(Value::as_u64).collect();
    let by_name = |s: &Session, n: &str| s.catalog.photos().find(|p| p.file_name == n).unwrap().id;
    for (i, n) in ["a_soft.png", "b_sharp.png", "c_softer.png"].iter().enumerate() {
        let id = by_name(&s, n);
        s.commit("t", lightcraft_catalog::Op::SetCaptured { id, captured: Some(format!("2026-05-01T10:00:0{i}")) }).unwrap();
    }
    let other = by_name(&s, "d_other.png");
    s.commit("t", lightcraft_catalog::Op::SetCaptured { id: other, captured: Some("2026-05-01T10:00:04".into()) }).unwrap();
    let r = s.execute("photo.analyze", &json!({"ids": ids, "rejectBelow": 0.0, "pickBest": true})).unwrap();
    assert_eq!(r["groups"], 1, "{r}");
    let a = |s: &Session, n: &str| s.catalog.photo(by_name(s, n)).unwrap().analysis.unwrap();
    let (soft, sharp, softer, odd) = (a(&s, "a_soft.png"), a(&s, "b_sharp.png"), a(&s, "c_softer.png"), a(&s, "d_other.png"));
    eprintln!("sharpness: sharp {} soft {} softer {} other {}", sharp.sharpness, soft.sharpness, softer.sharpness, odd.sharpness);
    assert!(sharp.sharpness > soft.sharpness && soft.sharpness > softer.sharpness);
    assert!(sharp.best && !soft.best && sharp.group.is_some() && sharp.group == softer.group);
    assert!(odd.group.is_none(), "an unrelated photo isn't in the burst");
    assert_eq!(s.catalog.photo(by_name(&s, "b_sharp.png")).unwrap().flag, lightcraft_catalog::Flag::Pick);
    // reject the blurry ones (by score), as a rule too
    let cut = (soft.sharpness + sharp.sharpness) / 2.0;
    s.execute("photo.analyze", &json!({"ids": ids, "rejectBelow": cut})).unwrap();
    assert_eq!(s.catalog.photo(by_name(&s, "c_softer.png")).unwrap().flag, lightcraft_catalog::Flag::Reject);
    s.execute("library.filter", &json!({"ruleSet": {"rules": [{"field": "bestOfGroup", "op": "is", "value": true}]}})).unwrap();
    let vis = s.visible_cloned();
    assert!(vis.contains(&by_name(&s, "b_sharp.png")) && !vis.contains(&by_name(&s, "a_soft.png")) && vis.contains(&other));
    let _ = std::fs::remove_dir_all(&dir);
}

/// Assisted culling: two look-alike shots one second apart across midnight form a burst at the end of
/// every month, including those with fewer than 31 days.
#[test]
fn assisted_culling_groups_bursts_across_month_end() {
    let dir = temp_dir("cull-month-end");
    for (name, (w, h)) in [("a.png", (480, 320)), ("b.png", (482, 321))] {
        let img = lightcraft_scenes::demo_library()[0].render(w, h);
        let data: Vec<[u8; 4]> = img
            .data
            .iter()
            .map(|c| {
                let e = |v: f32| (li_color::transfer::linear_to_srgb(v.clamp(0.0, 1.0)) * 255.0).round() as u8;
                [e(c[0]), e(c[1]), e(c[2]), 255]
            })
            .collect();
        let png = lightcraft_codecs::encode_png(
            &lightcraft_codecs::EncodeImage::rgba8(&li_raster::Rgba8 { width: img.width, height: img.height, data }),
            &Default::default(),
        )
        .unwrap();
        std::fs::write(dir.join(name), png).unwrap();
    }
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [dir.to_string_lossy()]})).unwrap();
    let ids: Vec<u64> = r["imported"].as_array().unwrap().iter().filter_map(Value::as_u64).collect();
    let by_name = |s: &Session, n: &str| s.catalog.photos().find(|p| p.file_name == n).unwrap().id;
    let (a, b) = (by_name(&s, "a.png"), by_name(&s, "b.png"));
    for (before, after) in [
        ("2026-01-31T23:59:59", "2026-02-01T00:00:00"),
        ("2026-02-28T23:59:59", "2026-03-01T00:00:00"),
        ("2026-04-30T23:59:59", "2026-05-01T00:00:00"),
        ("2026-06-30T23:59:59", "2026-07-01T00:00:00"),
        ("2026-09-30T23:59:59", "2026-10-01T00:00:00"),
        ("2026-11-30T23:59:59", "2026-12-01T00:00:00"),
        ("2026-12-31T23:59:59", "2027-01-01T00:00:00"),
    ] {
        s.commit("t", lightcraft_catalog::Op::SetCaptured { id: a, captured: Some(before.into()) }).unwrap();
        s.commit("t", lightcraft_catalog::Op::SetCaptured { id: b, captured: Some(after.into()) }).unwrap();
        let r = s.execute("photo.analyze", &json!({"ids": ids})).unwrap();
        assert_eq!(r["groups"], 1, "shots 1 s apart ({before} / {after}) must form a burst: {r}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Find Dust Spots: soft dark spots on a smooth sky are found and healed (one undo step).
#[test]
fn dust_spots_are_found_and_healed() {
    let dir = temp_dir("dust");
    let (w, h) = (900usize, 600usize);
    let spots = [(180.0f32, 140.0f32), (600.0, 300.0)];
    let data: Vec<[u8; 4]> = (0..w * h)
        .map(|i| {
            let (x, y) = ((i % w) as f32, (i / w) as f32);
            let mut v = 0.5 + 0.3 * (y / h as f32);
            for (cx, cy) in spots {
                v -= 0.07 * (-((x - cx).powi(2) + (y - cy).powi(2)) / (2.0 * 25.0)).exp();
            }
            let b = (v * 255.0) as u8;
            [b, b, (b as f32 * 1.15).min(255.0) as u8, 255]
        })
        .collect();
    let png =
        lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&li_raster::Rgba8 { width: w, height: h, data }), &Default::default())
            .unwrap();
    std::fs::write(dir.join("sky.png"), png).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [dir.join("sky.png").to_string_lossy()]})).unwrap();
    let id = s.active().unwrap();
    let before = s.render_now(id, 900, 600).unwrap().image;
    let r = s.execute("spot.findDust", &json!({})).unwrap();
    assert_eq!(r["added"], 2, "{r}");
    let after = s.render_now(id, 900, 600).unwrap().image;
    let at = |img: &li_raster::Rgba8, x: usize, y: usize| img.data[y * 900 + x][0] as i32;
    for (cx, cy) in spots {
        assert!(at(&after, cx as usize, cy as usize) > at(&before, cx as usize, cy as usize) + 6, "the spot at {cx},{cy} is lifted");
    }
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(s.develop_of(id).unwrap().spots.is_empty(), "one undo step");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Smart previews can live outside the library: the folder is saved per library, used for
/// building, status and offline rendering, changing it needs an explicit choice for the
/// previews already built, and an unavailable folder is an error (never a silent fallback).
#[test]
fn smart_previews_folder_is_chosen_per_library() {
    let src = temp_dir("smartloc-src");
    let lib = temp_dir("smartloc-lib");
    let away = temp_dir("smartloc-away");
    write_png(&src.join("a.png"), 7);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    s.execute("library.import", &json!({"paths": [src.join("a.png").to_string_lossy()]})).unwrap();
    let id = s.active().unwrap();
    let loc = s.execute("library.smartPreviewsLocation", &json!({})).unwrap();
    assert_eq!(loc["custom"], false);
    assert_eq!(loc["path"], lib.join("Smart Previews").to_string_lossy().as_ref());
    s.execute("library.smartPreviews", &json!({})).unwrap();
    assert_eq!(crate::smart::stats(&lib.join("Smart Previews")).0, 1);

    // relative paths and missing drives are refused, and nothing is created on this drive
    assert!(s.execute("library.smartPreviewsLocation", &json!({"path": "rel/dir"})).is_err());
    let gone = away.join("unplugged/previews");
    let err = s.execute("library.smartPreviewsLocation", &json!({"path": gone.to_string_lossy()})).unwrap_err().to_string();
    assert!(err.contains("not available"), "{err}");
    assert!(!away.join("unplugged").exists());
    // the previews already built need an explicit choice
    let to = away.join("proxies");
    let err = s.execute("library.smartPreviewsLocation", &json!({"path": to.to_string_lossy()})).unwrap_err().to_string();
    assert!(err.contains("existing"), "{err}");
    assert_eq!(s.execute("library.smartPreviewsLocation", &json!({})).unwrap()["custom"], false);

    let r = s.execute("library.smartPreviewsLocation", &json!({"path": to.to_string_lossy(), "existing": "move"})).unwrap();
    assert_eq!((r["custom"].clone(), r["handled"].clone(), r["count"].clone()), (json!(true), json!(1), json!(1)), "{r}");
    assert_eq!(crate::smart::stats(&lib.join("Smart Previews")).0, 0);
    assert_eq!(s.execute("photo.smartPreview", &json!({})).unwrap()["smartPreview"], true);

    // the setting is saved with the library
    drop(s); // one session per library (issue #99)
    let mut again = Session::new().with_fs();
    again.open_library(&lib, false).unwrap();
    assert_eq!(again.execute("library.smartPreviewsLocation", &json!({})).unwrap()["path"], to.to_string_lossy().as_ref());

    // offline original: the render comes from the proxy in the chosen folder
    std::fs::rename(&src, src.with_extension("offline")).unwrap();
    again.media.forget(id);
    again.render_now(id, 48, 32).expect("renders from the smart preview in the chosen folder");

    // the chosen drive goes away: building says so and creates nothing on this drive
    let drive = away.join("drive");
    std::fs::create_dir_all(&drive).unwrap();
    let on_drive = drive.join("proxies");
    again.execute("library.smartPreviewsLocation", &json!({"path": on_drive.to_string_lossy(), "existing": "leave"})).unwrap();
    std::fs::remove_dir_all(&drive).unwrap();
    let loc = again.execute("library.smartPreviewsLocation", &json!({})).unwrap();
    assert_eq!(loc["available"], false, "{loc}");
    let err = again.execute("library.smartPreviews", &json!({"ids": [id.0]})).unwrap_err().to_string();
    assert!(err.contains("not available"), "{err}");
    assert!(!drive.exists());

    // back to the library's own folder, discarding the proxies left in the first chosen folder
    let r = again.execute("library.smartPreviewsLocation", &json!({"reset": true})).unwrap();
    assert_eq!(r["custom"], false, "{r}");
    assert_eq!(r["path"], lib.join("Smart Previews").to_string_lossy().as_ref());
}

/// Missing Photos covers library photos only: a small library next to many Local browse
/// records (and a deleted photo) checks — and lists, and counts — the library files alone.
#[test]
fn missing_photos_skip_local_browse_records() {
    use lightcraft_catalog::{Op, Photo, PhotoId, Source};
    let gone = std::env::temp_dir().join(format!("lc-missing-scope-{}", std::process::id()));
    let mut s = Session::new();
    let mut ops = Vec::new();
    for i in 0..205u64 {
        let path = gone.join(format!("IMG_{i:04}.jpg")).to_string_lossy().to_string();
        let mut p = Photo::new(PhotoId(i + 1), Source::File { path }, &format!("IMG_{i:04}.jpg"), "JPEG", 60, 40, "2026-01-01T00:00:00");
        p.local = i >= 5; // 5 library photos, 200 seen while browsing
        p.deleted = i == 4;
        ops.push(Op::AddPhoto { photo: Box::new(p) });
    }
    s.commit("Add", Op::Batch { ops }).unwrap();
    let mut checked = 0;
    let lost = crate::cmd::missing::missing_with(&s.catalog, |_| {
        checked += 1;
        false
    });
    assert_eq!((checked, lost.len()), (4, 4), "only the non-deleted library files are checked");
    assert_eq!(crate::cmd::missing::candidates(&s.catalog).len(), 4, "the sidebar count checks the same files");
    assert_eq!(s.execute("library.missing", &json!({})).unwrap().as_array().map(Vec::len), Some(4));
    s.execute("library.source", &json!({"kind": "missing"})).unwrap();
    assert_eq!(s.visible_cloned().len(), 4, "the view lists what the count counts");
}

#[test]
fn bugfix_develop_relink_moves_virtual_copies_together() {
    let mut s = Session::new();
    let dir = temp_dir("relink-copies");
    let path = dir.join("found.jpg");
    std::fs::write(&path, b"fixture").unwrap();
    let id = lightcraft_catalog::PhotoId(1);
    let photo = lightcraft_catalog::Photo::new(
        id,
        lightcraft_catalog::Source::File { path: dir.join("missing.jpg").to_string_lossy().into() },
        "missing.jpg",
        "JPEG",
        60,
        40,
        "2026-01-01",
    );
    s.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    s.execute("library.select", &json!({"ids":[1]})).unwrap();
    let r = s.execute("photo.virtualCopy", &json!({})).unwrap();
    let copy = lightcraft_catalog::PhotoId(r["ids"][0].as_u64().unwrap());
    s.execute("photo.relink", &json!({"id":1,"path":path.to_string_lossy()})).unwrap();
    assert_eq!(s.catalog.photo(copy).unwrap().source, s.catalog.photo(id).unwrap().source);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.catalog.photo(copy).unwrap().source, s.catalog.photo(id).unwrap().source);
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn bugfix_develop_smart_preview_alias_keeps_proxy() {
    let dir = temp_dir("smart-alias");
    let lib = dir.join("Library");
    let mut s = Session::with_demo();
    s.open_library(&lib, true).unwrap();
    // A no-op move must preserve even a damaged cache file so it can be rebuilt later.
    let current = lib.join("Smart Previews");
    std::fs::create_dir_all(&current).unwrap();
    std::fs::write(current.join("one.lcsp"), b"existing cache").unwrap();
    let alias = dir.join("alias");
    std::os::unix::fs::symlink(&current, &alias).unwrap();
    s.execute("library.smartPreviewsLocation", &json!({"path":alias.to_string_lossy(),"existing":"discard"})).unwrap();
    assert!(current.join("one.lcsp").exists());
    drop(s);
    let _ = std::fs::remove_dir_all(dir);
}

/// Upstream LightCraft 790a341 (issue #374): a folder import is bounded — a tree deeper or larger
/// than the limits is not walked to the end (it stops and says so), and what it found is still returned.
#[test]
fn expand_stops_at_the_walk_limits() {
    let d = temp_dir("bounded");
    let mut deep = d.clone();
    for i in 0..8 {
        deep = deep.join(format!("d{i}"));
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join(format!("p{i}.jpg")), b"x").unwrap();
    }
    let top = [d.to_string_lossy().to_string()];
    let (all, cut) = crate::import::expand_within(&top, None, crate::walk::Limits::default());
    assert_eq!((all.len(), cut), (8, false));
    let (some, cut) = crate::import::expand_within(&top, None, crate::walk::Limits { max_depth: 3, max_entries: 1000 });
    assert_eq!((some.len(), cut), (2, true), "{some:?}");
    let (few, cut) = crate::import::expand_within(&top, None, crate::walk::Limits { max_depth: 32, max_entries: 5 });
    assert!(cut && few.len() < 8, "{few:?}");
    let _ = std::fs::remove_dir_all(&d);
}

/// Two links back up the tree used to multiply paths (2^depth before ELOOP) and hang the import;
/// each linked folder is now entered once, and the photo is found.
#[cfg(unix)]
#[test]
fn expand_ends_on_symlink_loops() {
    let d = temp_dir("link-loop");
    std::fs::create_dir_all(d.join("a/b")).unwrap();
    std::fs::write(d.join("a/b/p.jpg"), b"x").unwrap();
    std::os::unix::fs::symlink(&d, d.join("a/b/up1")).unwrap();
    std::os::unix::fs::symlink(&d, d.join("a/b/up2")).unwrap();
    let top = [d.to_string_lossy().to_string()];
    let (files, cut) = crate::import::expand_within(&top, None, crate::walk::Limits::default());
    assert!(!cut, "{files:?}");
    assert_eq!(files, vec![d.join("a/b/p.jpg").to_string_lossy().to_string()]);
    let _ = std::fs::remove_dir_all(&d);
}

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

/// Upstream LightCraft 5a21fc9: the import reused the review's probe for a file deleted since the
/// review and added a photo of a file that isn't there. A gone (or resized) file is probed again.
#[test]
fn a_file_gone_since_the_import_review_is_not_imported() {
    let src = temp_dir("gone-since-review");
    write_png(&src.join("a.png"), 1);
    write_png(&src.join("b.png"), 2);
    let mut s = Session::new().with_fs();
    s.execute("library.importPreview", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    std::fs::remove_file(src.join("b.png")).unwrap();
    let r = s.execute("library.import", &json!({"paths": [src.join("a.png").to_string_lossy(), src.join("b.png").to_string_lossy()]})).unwrap();
    assert_eq!((ids(&r, "imported"), ids(&r, "failed")), (1, 1), "{r}");
    assert_eq!(s.catalog.len(), 1, "no photo for a file that isn't there");
    let _ = std::fs::remove_dir_all(&src);
}

/// One copy import of the parallel-copy fixture with `workers` copies at once; returns the report
/// and the catalog with the library and source folders replaced by placeholders.
fn copy_import_with_workers(workers: usize, cancel_after: Option<usize>) -> (Value, Vec<Value>) {
    let src = temp_dir(&format!("par-src-{workers}-{}", cancel_after.is_some()));
    let lib = temp_dir(&format!("par-lib-{workers}-{}", cancel_after.is_some()));
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    // a photo already in Recently Deleted: the same bytes in the batch restore it
    write_png(&src.join("trash/gone.png"), 90);
    let r = s.execute("library.import", &json!({"paths": [src.join("trash/gone.png").to_string_lossy()], "mode": "copy"})).unwrap();
    let gone = r["imported"][0].as_u64().unwrap();
    s.execute("photo.delete", &json!({"ids": [gone]})).unwrap();
    // names that collide once copied into one dated folder, duplicates within the batch (by
    // content, the second after the first's copy) and a dozen ordinary files
    write_png(&src.join("a/IMG.png"), 1);
    write_png(&src.join("b/IMG.png"), 2);
    write_png(&src.join("c/img-1.png"), 3);
    write_png(&src.join("d/IMG.png"), 1); // same bytes as a/IMG.png
    write_png(&src.join("e/again.png"), 90); // same bytes as the deleted photo
    write_png(&src.join("f/IMG-1.PNG"), 4);
    for i in 0..12u8 {
        write_png(&src.join(format!("g/p{i:02}.png")), 10 + i);
    }
    let opts = crate::import::ImportOptions { mode: crate::import::ImportMode::Copy, ..Default::default() };
    let mut job = crate::import::ImportJob::new(&mut s, opts).unwrap();
    job.copy_workers = Some(workers);
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let files = job.expand(&[src.to_string_lossy().to_string()]);
    let prepared = match cancel_after {
        // cancel once that many files are handled, while later copies are queued or running
        Some(n) => {
            let done = job.done.clone();
            std::thread::scope(|sc| {
                sc.spawn(|| {
                    while done.load(std::sync::atomic::Ordering::SeqCst) < n {
                        std::thread::yield_now();
                    }
                    cancel.store(true, std::sync::atomic::Ordering::SeqCst);
                });
                job.prepare_files(files, &cancel)
            })
        }
        None => job.prepare_files(files, &cancel),
    };
    let report = crate::import::commit_prepared(&mut s, &job.opts, job.now(), prepared).unwrap();
    let clean = |v: Value| -> Value {
        let text = v.to_string().replace(&*lib.to_string_lossy(), "<lib>").replace(&*src.to_string_lossy(), "<src>");
        serde_json::from_str(&text).unwrap()
    };
    let report = clean(serde_json::to_value(&report).unwrap());
    let photos = s
        .catalog
        .photos()
        .map(|p| clean(json!({"id": p.id.0, "name": p.file_name, "source": p.source, "hash": p.content_hash, "deleted": p.deleted})))
        .collect();
    // every catalogued copy is there and whole; nothing else was left in the library's originals
    let mut on_disk = Vec::new();
    for e in walk(&lib.join("Originals")) {
        on_disk.push(e.to_string_lossy().to_string());
    }
    let catalogued: std::collections::HashSet<String> = s
        .catalog
        .photos()
        .filter_map(|p| match &p.source {
            lightcraft_catalog::Source::File { path } => Some(path.clone()),
            _ => None,
        })
        .collect();
    for f in &on_disk {
        assert!(catalogued.contains(f), "{f} copied but not in the catalog");
    }
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
    (report, photos)
}

fn walk(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() { out.extend(walk(&p)) } else { out.push(p) }
    }
    out
}

/// An import copying several files at once catalogues exactly what the
/// one-at-a-time import did — same names for colliding files, same duplicates (within the batch
/// and with Recently Deleted, which is restored), same order.
#[test]
fn parallel_import_copies_give_the_same_catalog_as_one_at_a_time() {
    let (report1, photos1) = copy_import_with_workers(1, None);
    let (report4, photos4) = copy_import_with_workers(4, None);
    assert_eq!(report1, report4);
    assert_eq!(photos1, photos4);
    assert_eq!(report1["restored"].as_array().map(Vec::len), Some(1), "{report1}");
    assert_eq!(ids(&report1, "imported"), 16, "{report1}");
    assert_eq!(ids(&report1, "duplicates"), 1, "{report1}");
    let names: Vec<&str> = photos1.iter().filter_map(|p| p["source"]["path"].as_str()).filter(|p| p.contains("IMG") || p.contains("img")).collect();
    assert_eq!(names.len(), 4, "{names:?}");
    let unique: std::collections::HashSet<_> = names.iter().collect();
    assert_eq!(unique.len(), 4, "colliding names made unique: {names:?}");
    assert!(names[1].ends_with("IMG-1.png"), "the second IMG.png in file order gets -1: {names:?}");
}

/// Cancelling a parallel import keeps the files before the stop point catalogued, leaves no
/// uncatalogued copies, and reports nothing after it.
#[test]
fn cancelling_a_parallel_import_keeps_only_what_was_finished() {
    let (report, photos) = copy_import_with_workers(3, Some(6));
    let imported = ids(&report, "imported");
    assert!((1..19).contains(&imported), "{report}");
    assert!(photos.iter().filter(|p| p["deleted"] == false).count() >= imported);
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

#[test]
fn dsfix_cached_scan_reprobes_same_size_file_after_edit() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let src = temp_dir("dsfix-same-size");
    let file = src.join("a.png");
    std::fs::write(&file, b"old").unwrap();
    let count = Arc::new(AtomicUsize::new(0));
    let calls = count.clone();
    let mut s = Session::new();
    s.media.file_probe = Some(Arc::new(move |path| {
        calls.fetch_add(1, Ordering::Relaxed);
        let data = std::fs::read(path).unwrap();
        Ok(crate::media::ProbeInfo {
            width: 1,
            height: 1,
            format: "PNG".into(),
            file_size: data.len() as u64,
            content_hash: Some(lightcraft_preview::hash_bytes(&data).to_string()),
            ..Default::default()
        })
    }));
    let paths = vec![file.to_string_lossy().into_owned()];
    let info = crate::import::probe_paths(&s, &paths).pop().unwrap().unwrap();
    let original_hash = info.content_hash.clone();
    assert!(info.modified.is_some());
    s.import_probes.insert(paths[0].clone(), info);
    std::fs::write(&file, b"new").unwrap();
    let metadata = std::fs::metadata(&file).unwrap();
    // Deterministic even on filesystems whose clock granularity exceeds the test duration.
    let new_time = metadata.modified().unwrap() + std::time::Duration::from_secs(2);
    std::fs::File::options().write(true).open(&file).unwrap().set_times(std::fs::FileTimes::new().set_modified(new_time)).unwrap();
    let r = s.execute("library.import", &json!({"paths":paths})).unwrap();
    assert_eq!(ids(&r, "imported"), 1);
    assert_eq!(count.load(Ordering::Relaxed), 2);
    assert_ne!(s.catalog.photos().next().unwrap().content_hash, original_hash);
    std::fs::remove_dir_all(src).unwrap();
}

#[test]
fn safety_second_copy_move_add_collision_and_failure_keep_source() {
    let root = temp_dir("safety-second-copy");
    let second = root.join("second");
    std::fs::create_dir(&second).unwrap();
    let primary = root.join("primary");
    for mode in ["add", "copy", "move"] {
        let source = root.join(format!("{mode}.png"));
        write_png(
            &source,
            if mode == "add" {
                41
            } else if mode == "copy" {
                42
            } else {
                43
            },
        );
        let original = std::fs::read(&source).unwrap();
        std::fs::write(source.with_extension("xmp"), b"sidecar test bytes").unwrap();
        let mut s = Session::new().with_fs();
        let result = s.execute("library.import", &json!({"paths":[source],"mode":mode,"destination":primary,"secondCopy":second})).unwrap();
        assert_eq!(ids(&result, "imported"), 1, "{result}");
        let backup = second.join(format!("{mode}.png"));
        assert_eq!(std::fs::read(&backup).unwrap(), original);
        if source.exists() {
            assert!(!li_fs::same_file(&source, &backup), "backup must be an independent copy");
        }
        assert_eq!(std::fs::read(backup.with_extension("xmp")).unwrap(), b"sidecar test bytes");
        assert_eq!(source.exists(), mode != "move");
        if mode == "add" {
            let mut other = Session::new().with_fs();
            other.execute("library.import", &json!({"paths":[source],"secondCopy":second})).unwrap();
            assert_eq!(std::fs::read(second.join("add-1.png")).unwrap(), original);
        }
    }
    for mode in ["add", "copy", "move"] {
        let source = root.join(format!("fail-{mode}.png"));
        write_png(&source, 99);
        let mut s = Session::new().with_fs();
        let fault = li_fs::fail_writes_after(5);
        let result = s.execute("library.import", &json!({"paths":[source],"mode":mode,"destination":primary,"secondCopy":second})).unwrap();
        drop(fault);
        assert_eq!(ids(&result, "failed"), 1, "{result}");
        assert!(source.is_file());
        assert_eq!(s.catalog.len(), 0);
        assert!(!second.join(format!("fail-{mode}.png")).exists());
    }
    let local = root.join("local.png");
    write_png(&local, 77);
    let mut session = Session::new().with_fs();
    session.execute("library.import", &json!({"paths":[local],"local":true})).unwrap();
    assert!(session.catalog.photos().next().unwrap().local);
    let fault = li_fs::fail_writes_after(5);
    let failed = session.execute("library.import", &json!({"paths":[local],"secondCopy":second})).unwrap();
    drop(fault);
    assert_eq!(ids(&failed, "failed"), 1);
    assert!(session.catalog.photos().next().unwrap().local);
    let promoted = session.execute("library.import", &json!({"paths":[local],"secondCopy":second})).unwrap();
    assert_eq!(ids(&promoted, "imported"), 1);
    assert!(!session.catalog.photos().next().unwrap().local);
    assert_eq!(std::fs::read(second.join("local.png")).unwrap(), std::fs::read(local).unwrap());
    std::fs::remove_dir_all(root).unwrap();
}

/// The library's own folder can't be moved, also when it is named through a link.
#[cfg(unix)]
#[test]
fn the_library_folder_is_protected_from_folder_move_however_its_path_is_spelled() {
    let root = temp_dir("library-link");
    let lib = root.join("library");
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    std::os::unix::fs::symlink(&lib, root.join("alias")).unwrap();
    std::fs::create_dir_all(root.join("elsewhere")).unwrap();
    let params = json!({"path": root.join("alias").to_string_lossy(), "into": root.join("elsewhere").to_string_lossy()});
    let err = s.execute("folder.move", &params).unwrap_err().to_string();
    assert!(err.contains("library's own folders"), "{err}");
    assert!(lib.is_dir() && !root.join("elsewhere/alias").exists());
    let dotted = json!({"path": lib.join("..").join("library").to_string_lossy(), "into": root.join("elsewhere").to_string_lossy()});
    assert!(s.execute("folder.move", &dotted).is_err(), "even named through '..'");
    assert!(lib.is_dir());
    drop(s);
    let _ = std::fs::remove_dir_all(&root);
}

/// The import side of a stem sidecar's ownership: `IMG_1.xmp` belongs to the raw first, so a file
/// arriving beside a raw of the same name reads its own `IMG_1.png.xmp`, never the raw's packet,
/// whether the raw arrives with it or is catalogued already. Before, the arriving file took the
/// raw's rating, label, metadata and develop settings (upstream LightCraft 5bf0d45ba8).
#[test]
fn a_file_arriving_beside_its_raws_stem_reads_its_own_sidecar() {
    use lightcraft_catalog::{MediaKind, Op, Photo, Source};
    let sidecar = |rating: u8| {
        format!(
            r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="{rating}"/></rdf:RDF></x:xmpmeta>"#
        )
    };
    let raw = || crate::tests_xmp::synthetic_dng_with(None, Default::default());
    let read = |s: &Session, name: &str| -> u8 { s.catalog.photos().find(|p| p.file_name == name).map(|p| p.rating).unwrap_or_default() };

    // the raw and an edited copy of it with the same stem, in one import
    let src = temp_dir("stem-pair");
    std::fs::write(src.join("IMG_1.dng"), raw()).unwrap();
    write_png(&src.join("IMG_1.png"), 7);
    std::fs::write(src.join("IMG_1.xmp"), sidecar(5)).unwrap();
    std::fs::write(src.join("IMG_1.png.xmp"), sidecar(2)).unwrap();
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    assert_eq!((ids(&r, "imported"), ids(&r, "failed")), (2, 0), "{r}");
    assert_eq!(r["sidecars"], 2, "{r}");
    assert_eq!(read(&s, "IMG_1.dng"), 5, "the raw reads the stem sidecar, which is its own");
    assert_eq!(read(&s, "IMG_1.png"), 2, "the PNG reads its own sidecar, never the raw's");
    let _ = std::fs::remove_dir_all(&src);

    // the PNG with no sidecar of its own: nothing of the raw's packet comes across
    let src = temp_dir("stem-none");
    std::fs::write(src.join("IMG_2.dng"), raw()).unwrap();
    write_png(&src.join("IMG_2.png"), 8);
    std::fs::write(src.join("IMG_2.xmp"), sidecar(4)).unwrap();
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    assert_eq!((ids(&r, "imported"), ids(&r, "failed")), (2, 0), "{r}");
    assert_eq!(r["sidecars"], 1, "{r}");
    assert_eq!(read(&s, "IMG_2.dng"), 4);
    assert_eq!(read(&s, "IMG_2.png"), 0, "the raw's packet is not the PNG's");
    let _ = std::fs::remove_dir_all(&src);

    // the raw already in the library, the PNG arriving later
    let src = temp_dir("stem-after");
    write_png(&src.join("IMG_3.png"), 9);
    std::fs::write(src.join("IMG_3.xmp"), sidecar(3)).unwrap();
    let mut s = Session::new().with_fs();
    let id = s.catalog.alloc_photo_id();
    let path = src.join("IMG_3.dng").to_string_lossy().into_owned();
    let mut p = Photo::new(id, Source::File { path }, "IMG_3.dng", "DNG", 32, 24, "2026-01-14T05:58:48");
    p.kind = MediaKind::Raw;
    s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let r = s.execute("library.import", &json!({"paths": [src.join("IMG_3.png").to_string_lossy()]})).unwrap();
    assert_eq!((ids(&r, "imported"), ids(&r, "failed")), (1, 0), "{r}");
    assert_eq!(r["sidecars"], 0, "{r}");
    assert_eq!(read(&s, "IMG_3.png"), 0, "the catalogued raw owns IMG_3.xmp");
    let _ = std::fs::remove_dir_all(&src);
}

/// The app prepares an import a few files at a time: a file in a later batch than its raw is
/// ranked against the raw too, so it never reads the raw's stem sidecar.
#[test]
fn a_file_in_a_later_batch_than_its_raw_reads_no_stem_sidecar() {
    let src = temp_dir("stem-batches");
    std::fs::write(src.join("IMG_1.dng"), crate::tests_xmp::synthetic_dng_with(None, Default::default())).unwrap();
    write_png(&src.join("IMG_1.png"), 7);
    let packet = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="5"/></rdf:RDF></x:xmpmeta>"#;
    std::fs::write(src.join("IMG_1.xmp"), packet).unwrap();
    let mut s = Session::new().with_fs();
    let mut job = crate::import::ImportJob::new(&mut s, Default::default()).unwrap();
    let cancel = std::sync::atomic::AtomicBool::new(false);
    for (name, sidecars) in [("IMG_1.dng", 1), ("IMG_1.png", 0)] {
        let prepared = job.prepare_files(vec![src.join(name).to_string_lossy().into_owned()], &cancel);
        let report = crate::import::commit_prepared(&mut s, &job.opts, job.now(), prepared).unwrap();
        assert_eq!((report.imported.len(), report.sidecars), (1, sidecars), "{name}");
    }
    let rating = |name: &str| s.catalog.photos().find(|p| p.file_name == name).map(|p| p.rating);
    assert_eq!((rating("IMG_1.dng"), rating("IMG_1.png")), (Some(5), Some(0)), "the raw's packet is not the PNG's");
    let _ = std::fs::remove_dir_all(&src);
}

/// A build whose worker thread can't start fails, and leaves no build "running" that would refuse
/// every later one (Build Previews and Build Smart Previews in the background).
#[test]
fn a_build_whose_worker_cannot_start_does_not_hold_later_builds_back() {
    let src = temp_dir("nothreadsrc");
    let lib = temp_dir("nothreadlib");
    write_png(&src.join("a.png"), 7);
    let mut s = Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    s.execute("library.import", &json!({"paths": [src.join("a.png").to_string_lossy()]})).unwrap();
    for (cmd, p) in [("library.buildPreviews", json!({"edge": 512})), ("library.smartPreviews", json!({"background": true}))] {
        let before = s.preview_build.clone();
        crate::cmd::previews::test_gate::fail_next_spawn();
        assert!(s.execute(cmd, &p).is_err(), "{cmd}: the worker didn't start");
        let kept = match (&before, &s.preview_build) {
            (None, None) => true,
            (Some(a), Some(b)) => std::sync::Arc::ptr_eq(a, b),
            _ => false,
        };
        assert!(kept, "{cmd}: the build that never started does not replace the one before");
        s.execute("library.buildPreviews", &json!({"edge": 512, "wait": true})).expect("a later build starts");
    }
    let _ = std::fs::remove_dir_all(&src);
    let _ = std::fs::remove_dir_all(&lib);
}

/// Import reads a sidecar under the same size cap as every other sidecar read: a packet padded
/// past it (a sparse file here) is not read into memory, so it states nothing.
#[test]
fn an_oversized_sidecar_is_not_read_at_import() {
    let src = temp_dir("oversized-sidecar");
    write_png(&src.join("IMG_1.png"), 3);
    let packet = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="5"/></rdf:RDF></x:xmpmeta>"#;
    let sidecar = std::fs::File::create(src.join("IMG_1.xmp")).unwrap();
    std::io::Write::write_all(&mut &sidecar, packet.as_bytes()).unwrap();
    sidecar.set_len(crate::sidecar::SIDECAR_READ_MAX + 1).unwrap();
    drop(sidecar);
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    assert_eq!((ids(&r, "imported"), ids(&r, "failed")), (1, 0), "{r}");
    assert_eq!(r["sidecars"], 0, "{r}");
    assert_eq!(s.catalog.photos().find(|p| p.file_name == "IMG_1.png").map(|p| p.rating), Some(0));
    let _ = std::fs::remove_dir_all(&src);
}

#[test]
fn import_preserves_embedded_xmp_rating_and_label() {
    use lightcraft_codecs::{ChromaSubsampling, EncodeImage, EncodeMeta, Samples, encode_jpeg};
    let src = temp_dir("embedded-xmp-rating-test");
    let px = [128u8; 40 * 30 * 3];
    let xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="5" xmp:Label="Blue"/></rdf:RDF></x:xmpmeta>"#;
    let meta = EncodeMeta { xmp: Some(xmp), ..Default::default() };
    let bytes = encode_jpeg(&EncodeImage::new(40, 30, 3, Samples::U8(&px)), 90, ChromaSubsampling::S444, &meta).unwrap();
    std::fs::write(src.join("photo.jpg"), &bytes).unwrap();

    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [src.join("photo.jpg").to_string_lossy()]})).unwrap();
    assert_eq!(ids(&r, "imported"), 1);
    let p = s.catalog.photos().next().unwrap();
    assert_eq!(p.rating, 5);
    assert_eq!(p.flag, lightcraft_catalog::Flag::None);
    assert_eq!(p.label, Some(lightcraft_catalog::ColorLabel::Blue));

    let _ = std::fs::remove_dir_all(&src);
}

#[test]
fn import_preserves_embedded_exif_rating() {
    use lightcraft_codecs::{ChromaSubsampling, EncodeImage, EncodeMeta, Samples, encode_jpeg};
    let src = temp_dir("embedded-exif-rating-test");
    let px = [128u8; 40 * 30 * 3];
    let exif = lightcraft_meta::write_exif(&lightcraft_meta::Metadata { rating: Some(3), ..Default::default() });
    let meta = EncodeMeta { exif: Some(&exif), ..Default::default() };
    let bytes = encode_jpeg(&EncodeImage::new(40, 30, 3, Samples::U8(&px)), 90, ChromaSubsampling::S444, &meta).unwrap();
    std::fs::write(src.join("exif_rating.jpg"), &bytes).unwrap();

    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [src.join("exif_rating.jpg").to_string_lossy()]})).unwrap();
    assert_eq!(ids(&r, "imported"), 1);
    let p = s.catalog.photos().next().unwrap();
    assert_eq!(p.rating, 3);
    assert_eq!(p.flag, lightcraft_catalog::Flag::None);

    let _ = std::fs::remove_dir_all(&src);
}

#[test]
fn import_preserves_embedded_rejected_rating() {
    use lightcraft_codecs::{ChromaSubsampling, EncodeImage, EncodeMeta, Samples, encode_jpeg};
    let src = temp_dir("embedded-rejected-rating-test");
    let px = [128u8; 40 * 30 * 3];

    // Case 1: EXIF rating -1
    let exif = lightcraft_meta::write_exif(&lightcraft_meta::Metadata { rating: Some(-1), ..Default::default() });
    let meta = EncodeMeta { exif: Some(&exif), ..Default::default() };
    let bytes = encode_jpeg(&EncodeImage::new(40, 30, 3, Samples::U8(&px)), 90, ChromaSubsampling::S444, &meta).unwrap();
    std::fs::write(src.join("exif_rejected.jpg"), &bytes).unwrap();

    // Case 2: XMP rating -1
    let xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="-1"/></rdf:RDF></x:xmpmeta>"#;
    let meta = EncodeMeta { xmp: Some(xmp), ..Default::default() };
    let bytes = encode_jpeg(&EncodeImage::new(40, 30, 3, Samples::U8(&px)), 90, ChromaSubsampling::S444, &meta).unwrap();
    std::fs::write(src.join("xmp_rejected.jpg"), &bytes).unwrap();

    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    assert_eq!(ids(&r, "imported"), 2);
    let exif_p = s.catalog.photos().find(|p| p.file_name == "exif_rejected.jpg").unwrap();
    assert_eq!(exif_p.rating, 0);
    assert_eq!(exif_p.flag, lightcraft_catalog::Flag::Reject);

    let xmp_p = s.catalog.photos().find(|p| p.file_name == "xmp_rejected.jpg").unwrap();
    assert_eq!(xmp_p.rating, 0);
    assert_eq!(xmp_p.flag, lightcraft_catalog::Flag::Reject);

    let _ = std::fs::remove_dir_all(&src);
}

#[test]
fn import_preserves_embedded_xmp_png_and_webp() {
    use lightcraft_catalog::ColorLabel;
    use lightcraft_codecs::{EncodeImage, EncodeMeta, Samples, encode_png, encode_webp_lossless};
    let src = temp_dir("embedded-xmp-png-webp-test");
    let px = [128u8; 40 * 30 * 3];

    // PNG with embedded XMP rating and label
    let png_xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="4" xmp:Label="Red"/></rdf:RDF></x:xmpmeta>"#;
    let png_meta = EncodeMeta { xmp: Some(png_xmp), ..Default::default() };
    let png_bytes = encode_png(&EncodeImage::new(40, 30, 3, Samples::U8(&px)), &png_meta).unwrap();
    std::fs::write(src.join("embedded.png"), &png_bytes).unwrap();

    // WebP with embedded XMP rating and label
    let webp_xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="2" xmp:Label="Blue"/></rdf:RDF></x:xmpmeta>"#;
    let webp_meta = EncodeMeta { xmp: Some(webp_xmp), ..Default::default() };
    let webp_bytes = encode_webp_lossless(&EncodeImage::new(40, 30, 3, Samples::U8(&px)), &webp_meta).unwrap();
    std::fs::write(src.join("embedded.webp"), &webp_bytes).unwrap();

    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    assert_eq!(ids(&r, "imported"), 2);

    let png_photo = s.catalog.photos().find(|p| p.file_name == "embedded.png").unwrap();
    assert_eq!(png_photo.rating, 4);
    assert_eq!(png_photo.label, Some(ColorLabel::Red));

    let webp_photo = s.catalog.photos().find(|p| p.file_name == "embedded.webp").unwrap();
    assert_eq!(webp_photo.rating, 2);
    assert_eq!(webp_photo.label, Some(ColorLabel::Blue));

    let _ = std::fs::remove_dir_all(&src);
}

#[test]
fn import_preserves_exif_rating_when_xmp_has_unrelated_rating_text() {
    use lightcraft_codecs::{ChromaSubsampling, EncodeImage, EncodeMeta, Samples, encode_jpeg};
    let src = temp_dir("exif-rating-unrelated-xmp-test");
    let px = [128u8; 40 * 30 * 3];

    let exif = lightcraft_meta::write_exif(&lightcraft_meta::Metadata { rating: Some(5), ..Default::default() });
    let xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:exif="http://ns.adobe.com/exif/1.0/" xmlns:dc="http://purl.org/dc/elements/1.1/"><exif:ISOSpeedRatings><rdf:Seq><rdf:li>100</rdf:li></rdf:Seq></exif:ISOSpeedRatings><dc:description><rdf:Alt><rdf:li xml:lang="x-default">Rating guide mentioning xmp:Rating</rdf:li></rdf:Alt></dc:description></rdf:Description></rdf:RDF></x:xmpmeta>"#;
    let meta = EncodeMeta { exif: Some(&exif), xmp: Some(xmp), ..Default::default() };
    let bytes = encode_jpeg(&EncodeImage::new(40, 30, 3, Samples::U8(&px)), 90, ChromaSubsampling::S444, &meta).unwrap();
    std::fs::write(src.join("iso_and_desc_rating.jpg"), &bytes).unwrap();

    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [src.join("iso_and_desc_rating.jpg").to_string_lossy()]})).unwrap();
    assert_eq!(ids(&r, "imported"), 1);
    let p = s.catalog.photos().next().unwrap();
    assert_eq!(p.rating, 5);

    let _ = std::fs::remove_dir_all(&src);
}

#[test]
fn import_rendered_file_ignores_embedded_develop_settings() {
    use lightcraft_codecs::{ChromaSubsampling, EncodeImage, EncodeMeta, Samples, encode_jpeg};
    let src = temp_dir("embedded-rendered-develop-test");
    let px = [128u8; 40 * 30 * 3];

    // A JPEG with embedded XMP containing rating and crs:Exposure2012="+1.00"
    let xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" xmp:Rating="3" crs:Exposure2012="+1.00"/></rdf:RDF></x:xmpmeta>"#;
    let meta = EncodeMeta { xmp: Some(xmp), ..Default::default() };
    let bytes = encode_jpeg(&EncodeImage::new(40, 30, 3, Samples::U8(&px)), 90, ChromaSubsampling::S444, &meta).unwrap();
    std::fs::write(src.join("rendered_with_crs.jpg"), &bytes).unwrap();

    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [src.join("rendered_with_crs.jpg").to_string_lossy()]})).unwrap();
    assert_eq!(ids(&r, "imported"), 1);
    let p = s.catalog.photos().next().unwrap();
    // Rating is imported from embedded XMP
    assert_eq!(p.rating, 3);
    // Develop settings from embedded XMP are ignored for rendered files (already baked into pixels)
    assert_eq!(p.develop.light.exposure, 0.0);
    assert_eq!(p.develop, std::sync::Arc::new(p.camera_defaults()));

    let _ = std::fs::remove_dir_all(&src);
}

#[test]
fn import_embedded_metadata_and_field_specific_sidecar_precedence() {
    use lightcraft_catalog::ColorLabel;
    use lightcraft_codecs::{ChromaSubsampling, EncodeImage, EncodeMeta, Samples, encode_jpeg};
    let src = temp_dir("embedded-sidecar-precedence-test");
    let px = [128u8; 40 * 30 * 3];

    // Case 1: JPEG with embedded Rating 4 and Label Blue, external sidecar with only Label Red
    let xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="4" xmp:Label="Blue"/></rdf:RDF></x:xmpmeta>"#;
    let meta = EncodeMeta { xmp: Some(xmp), ..Default::default() };
    let bytes1 = encode_jpeg(&EncodeImage::new(40, 30, 3, Samples::U8(&px)), 90, ChromaSubsampling::S444, &meta).unwrap();
    std::fs::write(src.join("partial.jpg"), &bytes1).unwrap();
    let partial_sidecar = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Label="Red"/></rdf:RDF></x:xmpmeta>"#;
    std::fs::write(src.join("partial.xmp"), partial_sidecar).unwrap();

    // Case 2: JPEG with embedded Rating 4 and Label Blue, without sidecar
    let px2 = [129u8; 40 * 30 * 3];
    let bytes2 = encode_jpeg(&EncodeImage::new(40, 30, 3, Samples::U8(&px2)), 90, ChromaSubsampling::S444, &meta).unwrap();
    std::fs::write(src.join("no_sidecar.jpg"), &bytes2).unwrap();

    // Case 3: JPEG with embedded Rating 4 and Label Blue, complete sidecar override with Rating 1 and Label Red
    let px3 = [130u8; 40 * 30 * 3];
    let bytes3 = encode_jpeg(&EncodeImage::new(40, 30, 3, Samples::U8(&px3)), 90, ChromaSubsampling::S444, &meta).unwrap();
    std::fs::write(src.join("complete.jpg"), &bytes3).unwrap();
    let complete_sidecar = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="1" xmp:Label="Red"/></rdf:RDF></x:xmpmeta>"#;
    std::fs::write(src.join("complete.xmp"), complete_sidecar).unwrap();

    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    assert_eq!(ids(&r, "imported"), 3);

    let partial_p = s.catalog.photos().find(|p| p.file_name == "partial.jpg").unwrap();
    assert_eq!(partial_p.rating, 4);
    assert_eq!(partial_p.label, Some(ColorLabel::Red));

    let no_sidecar_p = s.catalog.photos().find(|p| p.file_name == "no_sidecar.jpg").unwrap();
    assert_eq!(no_sidecar_p.rating, 4);
    assert_eq!(no_sidecar_p.label, Some(ColorLabel::Blue));

    let complete_p = s.catalog.photos().find(|p| p.file_name == "complete.jpg").unwrap();
    assert_eq!(complete_p.rating, 1);
    assert_eq!(complete_p.label, Some(ColorLabel::Red));

    let _ = std::fs::remove_dir_all(&src);
}

#[test]
fn import_partial_sidecar_override_with_rendered_develop() {
    use lightcraft_catalog::ColorLabel;
    use lightcraft_codecs::{ChromaSubsampling, EncodeImage, EncodeMeta, Samples, encode_jpeg};
    let src = temp_dir("embedded-sidecar-rendered-develop-test");
    let px = [128u8; 40 * 30 * 3];

    // JPEG with embedded Rating 4, Label Blue, and crs:Exposure2012="+2.00"
    let xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" xmp:Rating="4" xmp:Label="Blue" crs:Exposure2012="+2.00"/></rdf:RDF></x:xmpmeta>"#;
    let meta = EncodeMeta { xmp: Some(xmp), ..Default::default() };
    let bytes = encode_jpeg(&EncodeImage::new(40, 30, 3, Samples::U8(&px)), 90, ChromaSubsampling::S444, &meta).unwrap();
    std::fs::write(src.join("photo.jpg"), &bytes).unwrap();

    // Sidecar overriding Label to Red and explicitly setting Exposure to +1.00 (no rating tag)
    let sidecar_xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" xmp:Label="Red" crs:Exposure2012="+1.00"/></rdf:RDF></x:xmpmeta>"#;
    std::fs::write(src.join("photo.xmp"), sidecar_xmp).unwrap();

    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [src.join("photo.jpg").to_string_lossy()]})).unwrap();
    assert_eq!(ids(&r, "imported"), 1);
    let p = s.catalog.photos().next().unwrap();
    // Rating 4 from embedded is kept
    assert_eq!(p.rating, 4);
    // Label Red from sidecar overrides Blue
    assert_eq!(p.label, Some(ColorLabel::Red));
    // External sidecar's develop settings apply; embedded exposure +2 stays suppressed
    assert_eq!(p.develop.light.exposure, 1.0);

    let _ = std::fs::remove_dir_all(&src);
}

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
