//! The view never points at an album or photo that is gone: `Session::reconcile_view` checks the
//! source and the filter's album, the target album and the selection are looked up where they are
//! used, and opening another library starts without what the last one's ids named.

use lightcraft_catalog::{AlbumId, Filter, Op, Photo, PhotoId, Source};
use serde_json::{Value, json};

use crate::{LibrarySource, Selection, Session};

fn add_photo(s: &mut Session) -> PhotoId {
    let id = s.catalog.alloc_photo_id();
    let p = Photo::new(id, Source::Demo { scene: 1 }, &format!("p{}.jpg", id.0), "JPEG", 60, 40, "2026-02-01T10:00:00");
    s.commit("Add Photo", Op::AddPhoto { photo: Box::new(p) }).unwrap();
    id
}

/// A session with photos 1 to `n`.
fn session(n: u64) -> Session {
    let mut s = Session::new();
    for _ in 0..n {
        add_photo(&mut s);
    }
    s
}

fn run(s: &mut Session, cmd: &str, params: Value) -> Value {
    s.execute(cmd, &params).unwrap()
}

fn album(s: &mut Session, name: &str) -> AlbumId {
    AlbumId(run(s, "album.create", json!({"name": name}))["id"].as_u64().unwrap())
}

fn show(s: &mut Session, id: AlbumId) {
    run(s, "library.source", json!({"kind": "album", "id": id.0}));
    assert_eq!(s.source, LibrarySource::Album(id));
}

fn shows_all(s: &mut Session, why: &str) {
    assert_eq!(s.source, LibrarySource::All, "{why}");
    assert_eq!(s.source.label(&s.catalog), "All Photos", "{why}");
    assert_eq!(s.visible_cloned().len(), 3, "{why}");
}

/// A library folder, gone with the test however it ends.
struct Scratch(std::path::PathBuf);

impl Scratch {
    fn new(tag: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("lc-view-reconcile-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        Scratch(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn a_shown_album_that_goes_away_gives_way_to_all_photos() {
    for (kind, create, params) in
        [("album", "album.create", json!({"name": "Shown"})), ("smart album", "album.createSmart", json!({"name": "Shown", "rules": {"rating": 3}}))]
    {
        let shown = || {
            let mut s = session(3);
            let id = AlbumId(run(&mut s, create, params.clone())["id"].as_u64().unwrap());
            show(&mut s, id);
            (s, id)
        };
        let (mut s, id) = shown();
        run(&mut s, "album.delete", json!({"id": id.0}));
        shows_all(&mut s, &format!("{kind} deleted"));
        // back by undo: not shown again by itself, and its deletion redone while shown
        run(&mut s, "edit.undo", json!({}));
        shows_all(&mut s, &format!("{kind} back by undo"));
        show(&mut s, id);
        run(&mut s, "edit.redo", json!({}));
        shows_all(&mut s, &format!("{kind}'s deletion redone"));

        let (mut s, id) = shown();
        run(&mut s, "edit.undo", json!({}));
        assert!(s.catalog.album(id).is_none());
        shows_all(&mut s, &format!("{kind}'s creation undone"));

        // removed by an edit that is no command: seen by the next look
        let (mut s, id) = shown();
        s.commit("Remove", Op::RemoveAlbum { id }).unwrap();
        assert_eq!(s.visible_cloned().len(), 3, "{kind} removed outside a command");
        shows_all(&mut s, &format!("{kind} removed outside a command"));
    }
}

#[test]
fn an_album_that_comes_back_is_not_shown_again_by_itself() {
    let mut s = session(3);
    let id = album(&mut s, "First");
    show(&mut s, id);
    run(&mut s, "library.filter", json!({"album": id.0}));
    // the filter is no undo step: this undoes the album
    run(&mut s, "edit.undo", json!({}));
    assert!(s.catalog.album(id).is_none(), "the album's creation was undone");
    assert_eq!((s.source, s.filter.album), (LibrarySource::All, None));
    run(&mut s, "edit.redo", json!({}));
    assert!(s.catalog.album(id).is_some(), "and redone");
    shows_all(&mut s, "the album came back");
    assert_eq!(s.filter.album, None);
    // nor does the next album made take its place
    run(&mut s, "edit.undo", json!({}));
    assert_ne!(album(&mut s, "Second"), id, "ids are not handed out again");
    shows_all(&mut s, "another album was made");
}

/// The target album is looked up where it is used: gone, photos go to the Quick Collection; back
/// by undo, it is the target again.
#[test]
fn the_target_album_follows_the_album() {
    let mut s = session(3);
    let id = album(&mut s, "Target");
    run(&mut s, "album.setTarget", json!({"id": id.0}));
    run(&mut s, "album.delete", json!({"id": id.0}));
    s.selection = Selection::single(PhotoId(1));
    let r = run(&mut s, "album.toggleTarget", json!({}));
    assert_ne!(r["album"].as_u64(), Some(id.0));
    assert_eq!(s.catalog.quick_collection().map(|a| a.0), r["album"].as_u64(), "the Quick Collection took it");
    // undone as far as the deletion: the album is back, and is the target again
    for _ in 0..5 {
        if s.catalog.album(id).is_none() {
            run(&mut s, "edit.undo", json!({}));
        }
    }
    assert!(s.catalog.album(id).is_some());
    s.selection = Selection::single(PhotoId(2));
    assert_eq!(run(&mut s, "album.toggleTarget", json!({}))["album"].as_u64(), Some(id.0));
}

#[test]
fn a_filter_lets_go_of_an_album_that_went_away() {
    let mut s = session(3);
    let id = album(&mut s, "Named");
    let other = album(&mut s, "Other");
    run(&mut s, "library.filter", json!({"album": id.0}));
    assert_eq!(s.filter.album, Some(id));
    // another album going away changes nothing
    run(&mut s, "album.delete", json!({"id": other.0}));
    assert_eq!(s.filter.album, Some(id));
    run(&mut s, "album.delete", json!({"id": id.0}));
    assert_eq!(s.filter.album, None);
    assert_eq!(s.visible_cloned().len(), 3, "the filter hides nothing behind an album that is gone");
    // the step functions themselves check, not only the commands round them
    s.undo_step().unwrap();
    run(&mut s, "library.filter", json!({"album": id.0}));
    s.redo_step().unwrap();
    assert_eq!(s.filter.album, None);
}

/// The view can come to name a missing album with the library unchanged: a saved filter applied
/// after its album was deleted. And a filter is not set to an album that isn't there.
#[test]
fn a_filter_naming_a_missing_album_is_not_taken_up() {
    let mut s = session(3);
    let id = album(&mut s, "Named");
    s.filter_presets.push(crate::cmd::filters::FilterPreset { name: "In Named".into(), filter: Filter { album: Some(id), ..Default::default() } });
    run(&mut s, "album.delete", json!({"id": id.0}));
    // nothing changes in the library from here on
    let r = run(&mut s, "filter.applyPreset", json!({"name": "In Named"}));
    assert_eq!((s.filter.album, r["photos"].as_u64()), (None, Some(3)), "applied without the album that is gone");
    let e = s.execute("library.filter", &json!({"album": 77, "rating": 4})).unwrap_err().to_string();
    assert!(e.contains("no such album"), "{e}");
    assert_eq!((s.filter.album, s.filter.rating), (None, 0), "nothing of the call was taken up");
    assert_eq!(s.source_total(), Some(3));
    // an album that is there can be named, and cleared
    let kept = album(&mut s, "Kept");
    run(&mut s, "library.filter", json!({"album": kept.0}));
    assert_eq!(s.filter.album, Some(kept));
    run(&mut s, "library.filter", json!({"album": null}));
    assert_eq!(s.filter.album, None);
}

/// The counted total is a look at the grid too.
#[test]
fn the_total_is_of_what_is_there() {
    let mut s = session(3);
    let id = album(&mut s, "Shown");
    show(&mut s, id);
    assert_eq!(s.source_total(), Some(0));
    s.commit("Remove", Op::RemoveAlbum { id }).unwrap();
    assert_eq!(s.source_total(), Some(3));
    assert_eq!(s.source, LibrarySource::All);
}

/// Undo takes a selected photo away: commands on the selection act on the photos that are left,
/// and the one that is gone is written nowhere.
#[test]
fn a_selected_photo_that_is_gone_is_acted_on_nowhere() {
    let mut s = session(2);
    let kept = album(&mut s, "Kept");
    let late = add_photo(&mut s);
    s.selection = Selection { ids: vec![PhotoId(1), late], active: Some(late) };
    run(&mut s, "edit.undo", json!({}));
    assert!(s.catalog.photo(late).is_none());
    assert_eq!(s.active(), None, "no photo to act on alone");
    assert_eq!(s.targets(&json!({})).unwrap(), [PhotoId(1)], "the selection, as far as it is there");
    assert_eq!(run(&mut s, "album.addPhotos", json!({"id": kept.0}))["added"], 1);
    assert_eq!(s.catalog.album(kept).unwrap().photos, [PhotoId(1)]);
    run(&mut s, "photo.rate", json!({"rating": 3}));
    assert_eq!(s.catalog.photo(PhotoId(1)).unwrap().rating, 3, "the photo that is left is rated");
}

/// Redo brings a selected photo back selected and active as before.
#[test]
fn photos_that_go_and_come_back_are_selected_as_before() {
    let mut s = session(3);
    s.selection = Selection { ids: vec![PhotoId(1), PhotoId(3)], active: Some(PhotoId(3)) };
    run(&mut s, "edit.undo", json!({}));
    assert!(s.catalog.photo(PhotoId(3)).is_none());
    run(&mut s, "edit.redo", json!({}));
    assert_eq!((s.selection.ids.clone(), s.active()), (vec![PhotoId(1), PhotoId(3)], Some(PhotoId(3))));
}

/// Two libraries number their albums, photos and presets alike: what named one here names nothing
/// there, and each library keeps its own presets.
#[test]
fn another_library_starts_without_this_ones_target_before_and_presets() {
    // three photos, an album and a preset "Look" of photo 1 at `exposure`
    let fill = |dir: &Scratch, exposure: f64| {
        let mut s = Session::new();
        s.open_library(&dir.0, false).unwrap();
        for _ in 0..3 {
            add_photo(&mut s);
        }
        s.selection = Selection::single(PhotoId(1));
        run(&mut s, "develop.set", json!({"control": "light.exposure", "value": exposure}));
        run(&mut s, "preset.create", json!({"name": "Look", "groups": ["light"]}));
        let id = album(&mut s, "Album");
        (s, id)
    };
    let looks = |s: &Session| -> Vec<(String, Option<f64>)> {
        s.presets.iter().filter(|p| !p.builtin).map(|p| (p.name.clone(), p.settings["light"]["exposure"].as_f64())).collect()
    };
    let (a, b) = (Scratch::new("switch-a"), Scratch::new("switch-b"));
    let (s, theirs) = fill(&b, 2.0);
    drop(s);
    let (mut s, ours) = fill(&a, 1.0);
    assert_eq!(ours, theirs, "the same number in both libraries");
    run(&mut s, "preset.create", json!({"name": "Only here", "groups": ["light"]}));
    run(&mut s, "album.setTarget", json!({"id": ours.0}));
    run(&mut s, "beforeAfter.setBefore", json!({"source": "current"}));
    s.previous_active = Some(PhotoId(3));
    s.active_mask = Some(1);
    assert!(!s.before.is_empty());

    s.open_library(&b.0, false).unwrap();
    assert_eq!(looks(&s), [("Look".to_string(), Some(2.0))], "its own preset, and none of the other library's");
    assert_eq!(s.target_album, None);
    assert!(s.before.is_empty());
    assert_eq!((s.previous_active, s.active_mask), (None, None));
    assert_eq!(s.visible_cloned().len(), 3);
}

/// A smart album saved from the view of an album is limited to that album. Replacing its rules (the
/// rules dialog, which has no field for it) and updating them from the view keep the limit while the
/// album exists and let go of it once it is gone.
#[test]
fn a_smart_album_lets_go_of_a_missing_album_when_its_rules_are_saved() {
    let saved_view = |s: &mut Session| -> (AlbumId, AlbumId) {
        let rome = album(s, "Rome");
        show(s, rome);
        (rome, AlbumId(run(s, "album.createSmart", json!({"name": "Rome view"}))["id"].as_u64().unwrap()))
    };
    let limit = |s: &Session, a: AlbumId| s.catalog.album(a).unwrap().smart.as_ref().unwrap().album;
    let dialog_ok = |id: AlbumId| json!({"id": id.0, "replace": true, "rules": {"ruleSet": {"match": "all", "rules": []}}});

    // the dialog's OK
    let mut s = session(3);
    let (rome, saved) = saved_view(&mut s);
    run(&mut s, "album.setRules", dialog_ok(saved));
    assert_eq!(limit(&s, saved), Some(rome), "an album that is there is kept");
    run(&mut s, "album.delete", json!({"id": rome.0}));
    // a patch that sets something else leaves the rest
    run(&mut s, "album.setRules", json!({"id": saved.0, "rules": {"rating": 0}}));
    assert_eq!(limit(&s, saved), Some(rome));
    let r = run(&mut s, "album.setRules", dialog_ok(saved));
    assert_eq!(limit(&s, saved), None);
    assert_eq!(r["count"], 3, "what the dialog showed would match: its rules, without the album that is gone");

    // Update Rules from Current Filter and a new smart album, while it is shown
    let mut s = session(3);
    let (rome, saved) = saved_view(&mut s);
    run(&mut s, "album.delete", json!({"id": rome.0}));
    show(&mut s, saved);
    let again = AlbumId(run(&mut s, "album.createSmart", json!({"name": "Again"}))["id"].as_u64().unwrap());
    assert_eq!(limit(&s, again), None);
    run(&mut s, "album.setRules", json!({"id": saved.0, "fromView": true}));
    assert_eq!(limit(&s, saved), None);
}

/// Undo took away the only selected photo: nothing on the selection is available, so nothing is
/// recorded and redo still brings the photo back.
#[test]
fn a_selection_of_photos_that_are_gone_is_no_selection() {
    let mut s = session(2);
    let kept = album(&mut s, "Kept");
    let late = add_photo(&mut s);
    s.selection = Selection::single(late);
    run(&mut s, "edit.undo", json!({}));
    let (steps, redo) = (s.undo.len(), s.redo.len());
    assert_eq!(redo, 1);
    for (cmd, params) in [
        ("album.addPhotos", json!({"id": kept.0})),
        ("album.removePhotos", json!({"id": kept.0})),
        ("album.toggleTarget", json!({})),
        ("photo.rotateRight", json!({})),
        ("photo.flipHorizontal", json!({})),
        ("photo.deletePermanently", json!({})),
        ("photo.setMeta", json!({"title": "x"})),
        ("photo.rate", json!({"rating": 3})),
    ] {
        let e = s.execute(cmd, &params).map(|v| v.to_string()).unwrap_or_else(|e| e.to_string());
        assert_eq!((s.undo.len(), s.redo.len()), (steps, redo), "{cmd} recorded something: {e}");
    }
    assert!(s.catalog.quick_collection().is_none(), "no Quick Collection was made for nothing");
    run(&mut s, "edit.redo", json!({}));
    assert!(s.catalog.photo(late).is_some());
    assert_eq!(s.active(), Some(late));
    // photos named outright (a drag of the selection onto an album) that aren't there are left out
    run(&mut s, "edit.undo", json!({}));
    s.selection.ids = vec![PhotoId(1), late];
    let r = run(&mut s, "album.addPhotos", json!({"id": kept.0, "ids": [1, late.0]}));
    assert_eq!(r["added"], 1);
    assert_eq!(s.catalog.album(kept).unwrap().photos, [PhotoId(1)]);
}

#[test]
fn a_shown_album_that_only_changes_stays_shown() {
    let mut s = session(3);
    let folder = run(&mut s, "album.create", json!({"name": "Trips", "folder": true}))["id"].as_u64().unwrap();
    let id = album(&mut s, "Rome");
    show(&mut s, id);
    s.selection = Selection::single(PhotoId(1));
    run(&mut s, "album.addPhotos", json!({"id": id.0, "ids": [1]}));
    run(&mut s, "album.rename", json!({"id": id.0, "name": "Roma"}));
    run(&mut s, "album.move", json!({"id": id.0, "parent": folder}));
    run(&mut s, "album.removePhotos", json!({"id": id.0, "ids": [1]}));
    run(&mut s, "edit.undo", json!({}));
    assert_eq!(s.source, LibrarySource::Album(id));
    assert_eq!(s.source.label(&s.catalog), "Roma");
    assert_eq!(s.selection.ids, [PhotoId(1)]);
}

#[test]
fn a_library_opens_on_all_photos_when_its_last_album_is_gone() {
    let scratch = Scratch::new("reopen");
    let mut s = Session::new();
    s.open_library(&scratch.0, false).unwrap();
    for _ in 0..3 {
        add_photo(&mut s);
    }
    let id = album(&mut s, "Shown");
    show(&mut s, id);
    s.save_view();
    // the view file still names the album; the library no longer has it
    s.source = LibrarySource::All;
    run(&mut s, "album.delete", json!({"id": id.0}));
    let saved = std::fs::read_to_string(scratch.0.join("view.json")).unwrap();
    assert!(saved.contains("album"), "{saved}");
    drop(s);
    let mut back = Session::new();
    back.open_library(&scratch.0, false).unwrap();
    assert!(back.catalog.album(id).is_none());
    shows_all(&mut back, "opened with a view of an album that is gone");
}
