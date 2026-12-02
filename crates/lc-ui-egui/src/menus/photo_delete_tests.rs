use super::*;
use lightcraft_catalog::{Op, Photo, PhotoId, Source};
use std::sync::{Arc, Mutex};

#[test]
fn delete_always_prompts_captures_targets_and_has_three_choices() {
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Default::default());
    app.ui.settings.confirm_delete = false;
    let id = app.session.active().unwrap();
    assert!(confirm_delete(&mut app));
    assert_eq!(app.session.catalog.len(), 24);
    let ctx = egui::Context::default();
    crate::theme::install_fonts(&ctx);
    crate::theme::apply(&ctx);
    for _ in 0..2 {
        let mut output = ctx.run_ui(Default::default(), |ui| crate::panels::dialogs::show(&mut app, ui.ctx()));
        output.textures_delta.clear();
    }
    let widgets = crate::widgets::take_registry(&ctx);
    for id in ["button:dialogCancel", "button:dialogOk", "button:deleteFromDisk"] {
        assert!(widgets.iter().any(|(key, _)| key == id), "missing deletion choice {id}");
    }
    let dialog = app.ui.dialog.clone().unwrap();
    app.run("library.next", json!({})).unwrap();
    crate::panels::dialogs::confirm_dialog(&mut app, &dialog).unwrap();
    assert!(app.session.catalog.photo(id).is_none(), "Remove uses the captured target");
    assert_eq!(app.session.catalog.len(), 23);
}

#[test]
fn delete_disk_failure_keeps_record_and_success_removes_it() {
    let calls: Arc<Mutex<Vec<String>>> = Arc::default();
    let sink = calls.clone();
    let mut app = LightcraftApp::new(
        lightcraft_engine::Session::new(),
        crate::Services {
            trash_file: Some(Box::new(move |path| {
                sink.lock().unwrap().push(path.into());
                if path.ends_with("fail.png") { Err("Trash unavailable".into()) } else { Ok(()) }
            })),
            ..Default::default()
        },
    );
    for (id, name) in [(1, "ok.png"), (2, "fail.png")] {
        app.session
            .catalog
            .apply(Op::AddPhoto {
                photo: Box::new(Photo::new(PhotoId(id), Source::File { path: format!("/fixture/{name}") }, name, "PNG", 8, 6, "")),
            })
            .unwrap();
    }
    app.run("library.select", json!({"ids": [1, 2]})).unwrap();
    assert!(confirm_delete(&mut app));
    assert!(can_delete_from_disk(&app, &[1, 2]));
    assert!(remove_photos(&mut app, &[1, 2], true).is_err());
    assert!(app.session.catalog.photo(PhotoId(1)).is_none());
    assert!(app.session.catalog.photo(PhotoId(2)).is_some());
    assert_eq!(*calls.lock().unwrap(), ["/fixture/ok.png", "/fixture/fail.png"]);
    remove_photos(&mut app, &[2], false).unwrap();
    assert_eq!(app.session.catalog.len(), 0);
    assert_eq!(calls.lock().unwrap().len(), 2, "Remove never calls Trash");
}

#[test]
fn multiple_removals_keep_album_membership_consistent_and_shared_files_safe() {
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Default::default());
    let ids: Vec<_> = app.session.catalog.photos().take(2).map(|p| p.id.0).collect();
    app.run("library.select", json!({"ids": ids})).unwrap();
    let album = app.run("album.create", json!({"name": "Both", "addSelected": true})).unwrap()["id"].as_u64().unwrap();
    let steps = app.session.undo.len();
    remove_photos(&mut app, &ids, false).unwrap();
    assert!(app.session.catalog.album(lightcraft_catalog::AlbumId(album)).unwrap().photos.is_empty());
    assert_eq!(app.session.undo.len(), steps + 1);
    app.session.undo_step().unwrap();
    assert_eq!(app.session.catalog.album(lightcraft_catalog::AlbumId(album)).unwrap().photos.len(), 2);

    app.services.trash_file = Some(Box::new(|_| Ok(())));
    for id in [100, 101] {
        app.session
            .catalog
            .apply(Op::AddPhoto {
                photo: Box::new(Photo::new(PhotoId(id), Source::File { path: "/fixture/shared.png".into() }, "shared.png", "PNG", 8, 6, "")),
            })
            .unwrap();
    }
    assert!(!can_delete_from_disk(&app, &[100]));
    assert!(!can_delete_from_disk(&app, &[100, 101]));
    assert!(remove_photos(&mut app, &[100], true).is_err());
    assert!(app.session.catalog.photo(PhotoId(100)).is_some());
}

/// Help ▸ What's New describes Local Image: no environment variable or command-line tool
/// that only another app has.
#[test]
fn whats_new_names_only_local_image_variables_and_tools() {
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Default::default());
    let r = run_ui_command(&mut app, "app.whatsNew", &json!({})).unwrap().unwrap();
    let text = r["text"].as_str().unwrap();
    assert!(text.starts_with("# What's new in Local Image"));
    for foreign in ["LIGHTCRAFT_", "lightcraft-cli"] {
        assert!(!text.contains(foreign), "What's New names {foreign}");
    }
}
