//! Find Missing Photos: a plan made on a worker, relinked after the library changed.

use lightcraft_catalog::{Op, Photo, Source};
use serde_json::json;

use crate::Session;
use crate::cmd::missing::{FindPlan, checked_path, find_candidates, plan_find_missing};
use crate::tests_import::{renamed_and_ambiguous_scene, temp_dir};

/// A second copy of A has the name B is missing. While A is located elsewhere the search can only
/// offer that copy to B; an Undo makes A a contender for it again.
#[test]
fn undo_restores_a_content_claim_before_a_name_only_relink() {
    let dir = temp_dir("missing-undo-content");
    let folder = dir.join("found");
    std::fs::create_dir_all(&folder).unwrap();
    let bytes = b"original A";
    let present = dir.join("located.png");
    std::fs::write(&present, bytes).unwrap();
    std::fs::copy(&present, folder.join("b.png")).unwrap();
    let mut s = Session::new();
    let mut add = |name: &str, hash| {
        let id = s.catalog.alloc_photo_id();
        let source = Source::File { path: dir.join(name).to_string_lossy().into_owned() };
        let mut p = Photo::new(id, source, name, "PNG", 48, 32, "2026-01-01T10:00:00");
        p.content_hash = hash;
        p.file_size = bytes.len() as u64;
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        id
    };
    let a = add("a.png", Some(lightcraft_preview::ContentId::of(bytes).to_string()));
    let b = add("b.png", None);
    s.execute("photo.relink", &json!({"id": a.0, "path": present})).unwrap();
    let search = |s: &Session| plan_find_missing(&find_candidates(&s.catalog), &folder.to_string_lossy()).unwrap();
    let plan = search(&s);
    assert_eq!(plan.found.len(), 1);
    assert_eq!(plan.found[0].id, b);
    assert_eq!(plan.found[0].verified_hash, None);
    s.execute("edit.undo", &json!({})).unwrap();
    let revision = s.catalog.revision;
    let result = s.execute("library.findMissing", &plan.to_json()).unwrap();
    assert_eq!(result["found"], json!([]), "the stale name match took A's file: {result}");
    assert_eq!(result["missing"], 1);
    assert_eq!(s.catalog.revision, revision, "a skipped plan does not create an undo step");
    let retry = search(&s);
    assert_eq!(retry.found.len(), 1);
    assert_eq!(retry.found[0].id, a);
    assert!(retry.found[0].verified_hash.is_some());
    assert_eq!(retry.missing, 1);
    // skipping an unsafe plan leaves Redo available
    s.execute("edit.redo", &json!({})).unwrap();
    assert_eq!(checked_path(s.catalog.photo(a).unwrap()), present.to_str());
    assert_eq!(s.execute("library.findMissing", &retry.to_json()).unwrap()["found"], json!([]));
    // a Redo that brings a photo back into the library revives its content claim too
    s.execute("edit.undo", &json!({})).unwrap();
    s.commit("Delete", Op::SetDeleted { id: a, deleted: true, deleted_at: None }).unwrap();
    s.commit("Restore", Op::SetDeleted { id: a, deleted: false, deleted_at: None }).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    let pending = search(&s);
    assert_eq!(pending.found[0].id, b);
    s.execute("edit.redo", &json!({})).unwrap();
    let result = s.execute("library.findMissing", &pending.to_json()).unwrap();
    assert_eq!(result["found"], json!([]));
    let _ = std::fs::remove_dir_all(dir);
}

/// Whether a same-name hit was confirmed by its content survives the plan's JSON; a rating or a
/// browsed folder changes no photo's file, so name-only matches stand.
#[test]
fn only_unverified_matches_are_dropped_after_file_changes() {
    let (dir, mut s) = renamed_and_ambiguous_scene("missing-revision");
    let moved = dir.join("moved");
    std::fs::rename(moved.join("Trip-001.png"), moved.join("a.png")).unwrap();
    std::fs::remove_file(moved.join("real/c.png")).unwrap();
    let search = |s: &Session| plan_find_missing(&find_candidates(&s.catalog), &moved.to_string_lossy()).unwrap();
    let plan = search(&s);
    let a = plan.found.iter().find(|f| f.from.ends_with("a.png")).unwrap();
    let b = plan.found.iter().find(|f| f.from.ends_with("b.png")).unwrap();
    let c = plan.found.iter().find(|f| f.from.ends_with("c.png")).unwrap();
    assert!(a.verified_hash.is_some() && c.verified_hash.is_none());
    s.commit("Rating", Op::SetRating { id: c.id, rating: 3 }).unwrap();
    s.catalog.apply(Op::SetBrowsed { folder: "elsewhere".into(), at: Some("2026-01-01T10:00:00".into()) }).unwrap();
    let r = s.execute("library.findMissing", &plan.to_json()).unwrap();
    assert_eq!(r["found"].as_array().unwrap().len(), 3, "{r}");
    s.execute("edit.undo", &json!({})).unwrap();

    let plan = search(&s);
    s.execute("photo.relink", &json!({"id": b.id.0, "path": b.to})).unwrap();
    let r = s.execute("library.findMissing", &plan.to_json()).unwrap();
    assert_eq!(r["found"].as_array().unwrap().len(), 1, "{r}");
    assert_eq!(r["found"][0]["id"], a.id.0, "{r}");
    assert_eq!(r["missing"], 1, "{r}");
    assert_eq!(checked_path(s.catalog.photo(c.id).unwrap()), Some(c.from.as_str()));
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(checked_path(s.catalog.photo(a.id).unwrap()), Some(a.from.as_str()));
    assert_eq!(checked_path(s.catalog.photo(b.id).unwrap()), Some(b.to.as_str()));
    let _ = std::fs::remove_dir_all(dir);
}

/// The search checked the content recorded then; a Reload or Undo during it can record other
/// content at the same path.
#[test]
fn a_verified_hit_must_still_match_the_recorded_content() {
    let (dir, mut s) = renamed_and_ambiguous_scene("missing-reload");
    let plan = plan_find_missing(&find_candidates(&s.catalog), &dir.join("moved").to_string_lossy()).unwrap();
    let a = plan.found.iter().find(|f| f.from.ends_with("a.png")).unwrap();
    assert!(a.verified_hash.is_some());
    let photo = s.catalog.photo(a.id).unwrap();
    let op = Op::SetContent {
        id: a.id,
        width: photo.width,
        height: photo.height,
        file_size: photo.file_size,
        content_hash: Some(lightcraft_preview::ContentId::of(b"different file").to_string()),
        preview_only: None,
    };
    s.commit("Reload", op).unwrap();
    let result = s.execute("library.findMissing", &plan.to_json()).unwrap();
    assert_eq!(result["found"].as_array().unwrap().len(), 1, "{result}");
    assert_eq!(result["missing"], 2);
    assert_eq!(checked_path(s.catalog.photo(a.id).unwrap()), Some(a.from.as_str()));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn explicit_lists_still_relink_and_a_damaged_snapshot_is_refused() {
    let (dir, mut s) = renamed_and_ambiguous_scene("missing-json");
    let plan = plan_find_missing(&find_candidates(&s.catalog), &dir.join("moved").to_string_lossy()).unwrap();
    let mut pending = plan.to_json();
    assert_eq!(FindPlan::from_json(&pending), plan);
    pending["snapshot"] = json!("invalid");
    assert!(s.execute("library.findMissing", &pending).is_err());

    let hit = &plan.found[0];
    let explicit = json!({"found": [{"id": hit.id.0, "from": hit.from, "to": hit.to, "by": "name"}]});
    let result = s.execute("library.findMissing", &explicit).unwrap();
    assert_eq!(result, json!({"found": [{"id": hit.id.0, "from": hit.from, "to": hit.to, "by": "name"}], "missing": 0, "ambiguous": []}));
    let _ = std::fs::remove_dir_all(dir);
}
