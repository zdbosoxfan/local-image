use super::*;
use crate::menus::{invoke as menu, is_live, menu_items};

fn app_with(n: usize) -> (PhotocraftApp, egui::Context) {
    let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
    for i in 0..n {
        app.run("file.new", json!({"width": 100 + i as u32 * 10, "height": 80})).unwrap();
    }
    app.sync_views();
    (app, egui::Context::default())
}

fn checked(app: &PhotocraftApp, id: &str) -> Option<bool> {
    menu_items(app).into_iter().find(|i| i.id == id).and_then(|i| i.checked)
}

#[test]
fn show_snap_extras_and_screen_modes_are_state() {
    let (mut app, ctx) = app_with(1);
    for id in [
        "view.show.layerEdges",
        "view.show.pixelGrid",
        "view.snapTo.layers",
        "view.extras",
        "view.screenMode.fullScreen",
        "view.flipHorizontal",
        "window.arrange.fourUp",
        "type.fontPreviewSize.huge",
        "type.languageOptions.eastAsianFeatures",
    ] {
        assert!(is_live(id), "{id}");
    }
    assert_eq!(checked(&app, "view.show.layerEdges"), Some(false));
    menu(&mut app, &ctx, "view.show.layerEdges", json!({})).unwrap();
    assert!(app.ui.view.show.layer_edges);
    assert_eq!(checked(&app, "view.show.layerEdges"), Some(true));
    menu(&mut app, &ctx, "view.extras", json!({})).unwrap();
    assert!(!app.ui.view.extras && !app.ui.view.shows(app.ui.view.show.layer_edges));
    // Showing any item turns Extras back on.
    menu(&mut app, &ctx, "view.show.mesh", json!({})).unwrap();
    assert!(app.ui.view.extras);
    menu(&mut app, &ctx, "view.snapTo.none", json!({})).unwrap();
    assert!(!app.ui.view.snap_to.guides && !app.ui.view.snap_to.document_bounds);
    menu(&mut app, &ctx, "view.snapTo.grid", json!({})).unwrap();
    assert_eq!(checked(&app, "view.snapTo.grid"), Some(true));
    // F cycles the screen modes.
    for want in ["fullScreenWithMenuBar", "fullScreen", "standard"] {
        menu(&mut app, &ctx, "view.screenMode.cycle", json!({})).unwrap();
        assert_eq!(app.ui.view.screen_mode, want);
    }
    menu(&mut app, &ctx, "view.screenMode.fullScreen", json!({})).unwrap();
    assert!(app.ui.view.hides_chrome() && app.ui.view.hides_tabs());
    assert_eq!(checked(&app, "view.screenMode.fullScreen"), Some(true));
    menu(&mut app, &ctx, "view.pixelAspectRatio.anamorphic2To1", json!({})).unwrap();
    assert_eq!(pixel_aspect_ratio(&app.ui.view.pixel_aspect), 2.0);
    // State serializes with the rest of the UI (control channel).
    let v = serde_json::to_value(&app.ui).unwrap();
    assert_eq!(v["view"]["screen_mode"], "fullScreen");
    assert_eq!(v["view"]["show"]["layer_edges"], true);
}

#[test]
fn zoom_presets_and_fit_layers() {
    let (mut app, ctx) = app_with(1);
    menu(&mut app, &ctx, "view.twoHundredPercent", json!({})).unwrap();
    assert_eq!(app.ui.views[0].zoom, 2.0);
    app.run("image.imageSize", json!({"resolution": 144, "resample": "none"})).unwrap();
    menu(&mut app, &ctx, "view.printSize", json!({})).unwrap();
    assert_eq!(app.ui.views[0].zoom, 0.5);
    app.run("layer.new.layer", json!({})).unwrap();
    app.run("select.rect", json!({"x": 10, "y": 20, "width": 10, "height": 10})).unwrap();
    app.run("edit.fill", json!({"color": "#ff0000"})).unwrap();
    menu(&mut app, &ctx, "view.fitLayersOnScreen", json!({})).unwrap();
    assert_eq!(app.ui.views[0].center, [15.0, 25.0]);
    assert!(app.ui.views[0].zoom > 10.0);
}

#[test]
fn arrange_layouts_floating_windows_and_matching() {
    let (mut app, ctx) = app_with(3);
    assert!(cells("tabs", egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900.0, 600.0)), 3).is_none());
    menu(&mut app, &ctx, "window.arrange.threeUpStacked", json!({})).unwrap();
    assert_eq!(checked(&app, "window.arrange.threeUpStacked"), Some(true));
    let c = cells(&app.ui.view.arrange, egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900.0, 600.0)), 3).unwrap();
    assert_eq!(c.len(), 3);
    assert_eq!(c[0].height(), 600.0);
    assert_eq!(c[1].height(), 300.0);
    let six = cells("sixUp", egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900.0, 600.0)), 3).unwrap();
    assert_eq!((six.len(), six[1].min.x), (6, 300.0));
    menu(&mut app, &ctx, "window.arrange.floatAllInWindows", json!({})).unwrap();
    assert_eq!(app.ui.windows.len(), 3);
    app.ui.views[2].zoom = 3.0;
    app.ui.views[2].center = [1.0, 2.0];
    menu(&mut app, &ctx, "window.arrange.matchAll", json!({})).unwrap();
    assert!(app.ui.views.iter().all(|v| v.zoom == 3.0 && v.center == [1.0, 2.0]));
    assert!(app.ui.windows.iter().all(|w| w.view.zoom == 3.0));
    menu(&mut app, &ctx, "window.arrange.consolidateAllToTabs", json!({})).unwrap();
    assert!(app.ui.windows.is_empty());
    assert_eq!(app.ui.view.arrange, "tabs");
    menu(&mut app, &ctx, "window.arrange.newWindowForDocument", json!({})).unwrap();
    assert_eq!(app.ui.windows.len(), 1);
}

#[test]
fn window_panels_select_dock_tabs() {
    let (mut app, ctx) = app_with(1);
    menu(&mut app, &ctx, "window.panel.info", json!({})).unwrap();
    assert!(app.ui.panels.navigator && app.ui.dock_tabs.navigator == 2);
    assert_eq!(checked(&app, "window.panel.info"), Some(true));
    assert_eq!(checked(&app, "window.panel.histogram"), Some(false));
    menu(&mut app, &ctx, "window.panel.histogram", json!({})).unwrap();
    assert_eq!(app.ui.dock_tabs.navigator, 1);
    menu(&mut app, &ctx, "window.panel.actions", json!({})).unwrap();
    assert!(app.ui.panels.history && app.ui.dock_tabs.history == 1);
    menu(&mut app, &ctx, "window.panel.paths", json!({})).unwrap();
    assert_eq!(app.ui.dock_tabs.layers, 2);
    // Again on the visible tab hides the panel.
    menu(&mut app, &ctx, "window.panel.paths", json!({})).unwrap();
    assert!(!app.ui.panels.layers);
    menu(&mut app, &ctx, "window.panel.character", json!({})).unwrap();
    assert!(app.ui.panels.properties && app.ui.dock_tabs.properties == 0);
    for id in ["window.panel.channels", "window.panel.swatches", "window.panel.adjustments", "window.panel.paragraph"] {
        assert!(is_live(id), "{id}");
    }
}

#[test]
fn type_menu_checkmarks_follow_the_layer() {
    let (mut app, ctx) = app_with(1);
    assert!(!crate::menus::is_enabled(&app, "type.antiAlias.crisp"));
    app.run("type.create", json!({"x": 10, "y": 50, "text": "Type", "size": 24})).unwrap();
    menu(&mut app, &ctx, "type.antiAlias.crisp", json!({})).unwrap();
    assert_eq!(checked(&app, "type.antiAlias.crisp"), Some(true));
    assert_eq!(checked(&app, "type.antiAlias.smooth"), Some(false));
    menu(&mut app, &ctx, "type.openType.fractions", json!({})).unwrap();
    assert_eq!(checked(&app, "type.openType.fractions"), Some(true));
    assert_eq!(checked(&app, "type.openType.standardLigatures"), Some(true));
    assert_eq!(checked(&app, "type.orientation.horizontal"), Some(true));
}

#[test]
fn engine_commands_open_their_dialogs() {
    let (mut app, ctx) = app_with(2);
    let d = menu(&mut app, &ctx, "file.automate.fitImage", json!({})).unwrap()["dialog"].as_u64().unwrap();
    let dlg = app.ui.dialog_mut(d).unwrap();
    assert_eq!(dlg.fields["width"], 110);
    dlg.fields.insert("width".into(), json!(55));
    dlg.fields.insert("height".into(), json!(1000));
    crate::dialogs::confirm(&mut app, d).unwrap();
    assert_eq!(app.session.active().unwrap().doc.size.width, 55);
    let d = menu(&mut app, &ctx, "file.fileInfo", json!({})).unwrap()["dialog"].as_u64().unwrap();
    app.ui.dialog_mut(d).unwrap().fields.insert("title".into(), json!("Wheat Field"));
    crate::dialogs::confirm(&mut app, d).unwrap();
    assert_eq!(app.run("file.fileInfo", json!({})).unwrap()["title"], "Wheat Field");
    let d = menu(&mut app, &ctx, "view.newGuideLayout", json!({})).unwrap()["dialog"].as_u64().unwrap();
    assert_eq!(app.ui.dialog_mut(d).unwrap().fields["columns"], 8);
    app.ui.dialog_mut(d).unwrap().fields.insert("columns".into(), json!(2));
    app.ui.dialog_mut(d).unwrap().fields.insert("gutter".into(), json!(10));
    crate::dialogs::confirm(&mut app, d).unwrap();
    assert_eq!(app.session.active().unwrap().doc.guides.vertical, vec![0.0, 22.5, 32.5, 55.0]);
    app.run("type.create", json!({"x": 5, "y": 40, "text": "Warp", "size": 20})).unwrap();
    let d = menu(&mut app, &ctx, "type.warpText", json!({})).unwrap()["dialog"].as_u64().unwrap();
    crate::dialogs::confirm(&mut app, d).unwrap();
    assert!(app.run("type.info", json!({})).unwrap()["warp"]["style"] == "warpArc");
    // Batch needs a recorded action.
    assert!(menu(&mut app, &ctx, "file.automate.batch", json!({})).is_err());
    // Close Others keeps the active document's view (the documents are dirty; the unsaved-changes prompt is covered in discard_ui).
    app.ui.views[1].zoom = 4.0;
    crate::menus::invoke_unguarded(&mut app, &ctx, "file.closeOthers", json!({})).unwrap();
    assert_eq!(app.ui.views.len(), 1);
    assert_eq!(app.ui.views[0].zoom, 4.0);
    crate::menus::invoke_unguarded(&mut app, &ctx, "file.closeAll", json!({})).unwrap();
    assert!(app.ui.views.is_empty() && app.session.documents().is_empty());
}

#[test]
fn layers_to_files_keeps_its_dialog_until_the_destination_exists() {
    let (mut app, ctx) = app_with(1);
    let id = menu(&mut app, &ctx, "file.export.layersToFiles", json!({})).unwrap()["dialog"].as_u64().unwrap();
    let fields = &mut app.ui.dialog_mut(id).unwrap().fields;
    assert_eq!(fields["dir"], "", "an unsaved document has no folder to suggest");
    fields.insert("prefix".into(), json!("mine"));
    let missing = std::env::temp_dir().join(format!("photocraft-l2f-dialog-{}", std::process::id())).join("nope");
    for (dir, message) in [(json!(""), "Please specify destination."), (json!(missing.to_string_lossy()), "Destination does not exist.")] {
        app.ui.dialog_mut(id).unwrap().fields.insert("dir".into(), dir.clone());
        assert!(crate::dialogs::confirm(&mut app, id).is_err(), "{dir}");
        let alert = app.ui.dialogs.pop().unwrap();
        assert_eq!((alert.kind, &alert.fields["message"]), (DialogKind::Error, &json!(message)));
        let dialog = app.ui.dialogs.last().unwrap();
        assert_eq!((dialog.id, &dialog.fields["dir"], &dialog.fields["prefix"]), (id, &dir, &json!("mine")));
        assert_eq!(app.ui.dialogs.len(), 1);
    }
}

#[test]
fn apply_image_and_calculations_open_dialogs_without_editing() {
    for id in ["image.applyImage", "image.calculations"] {
        let (mut app, ctx) = app_with(1);
        let revision = app.session.active().unwrap().revision;
        let dialog = menu(&mut app, &ctx, id, json!({})).unwrap()["dialog"].as_u64().unwrap_or_else(|| panic!("{id} did not open a dialog"));
        let fields = &app.ui.dialog_mut(dialog).unwrap().fields;
        assert_eq!(fields["__command"], id, "{id} opened the wrong dialog");
        assert_eq!(app.session.active().unwrap().revision, revision, "{id} edited before confirmation");
    }
}

#[test]
fn order_hint_puts_listed_fields_first_and_the_rest_alphabetically() {
    let f = json!({"zeta": 1, "alpha": 2, "mid": 3, "__order": ["mid", "zeta"], "__form": true});
    assert_eq!(form_keys(f.as_object().unwrap()), ["mid", "zeta", "alpha"]);
    let f = json!({"b": 1, "a": 2});
    assert_eq!(form_keys(f.as_object().unwrap()), ["a", "b"], "without a hint, alphabetical as before");
}

#[test]
fn save_selection_opens_its_dialog_and_saves_on_confirm() {
    // #3713: Select › Save Selection… asks for the channel, name and operation first.
    let (mut app, ctx) = app_with(1);
    app.run("select.all", json!({})).unwrap();
    let revision = app.session.active().unwrap().revision;
    let dialog = menu(&mut app, &ctx, "select.saveSelection", json!({})).unwrap()["dialog"].as_u64().expect("Save Selection opens a dialog");
    assert_eq!(app.session.active().unwrap().revision, revision, "saved before confirmation");
    assert!(app.session.active().unwrap().doc.channels.is_empty());
    let fields = &mut app.ui.dialog_mut(dialog).unwrap().fields;
    assert_eq!(fields["__command"], "select.saveSelection");
    assert_eq!(fields["channel"], "new");
    assert_eq!(fields["__choices"]["operation"], json!(["new", "replace", "add", "subtract", "intersect"]));
    fields.insert("name".into(), json!("Keep"));
    crate::dialogs::confirm(&mut app, dialog).unwrap();
    let names: Vec<_> = app.session.active().unwrap().doc.channels.iter().map(|c| c.name.clone()).collect();
    assert_eq!(names, ["Keep"]);
    // A second save lists the new channel as a destination.
    let dialog = menu(&mut app, &ctx, "select.saveSelection", json!({})).unwrap()["dialog"].as_u64().unwrap();
    assert_eq!(app.ui.dialog_mut(dialog).unwrap().fields["__choices"]["channel"], json!(["new", "Keep"]));
}

#[test]
fn load_selection_opens_its_dialog_and_loads_on_confirm() {
    // #3713: Select › Load Selection… used to fail with "missing `channel`".
    let (mut app, ctx) = app_with(1);
    app.run("select.all", json!({})).unwrap();
    app.run("select.saveSelection", json!({"name": "Keep"})).unwrap();
    app.run("select.deselect", json!({})).unwrap();
    let dialog = menu(&mut app, &ctx, "select.loadSelection", json!({})).unwrap()["dialog"].as_u64().expect("Load Selection opens a dialog");
    assert!(app.session.active().unwrap().doc.selection.is_none(), "loaded before confirmation");
    let fields = &app.ui.dialog_mut(dialog).unwrap().fields;
    assert_eq!(fields["__command"], "select.loadSelection");
    assert_eq!(fields["channel"], "Keep");
    assert_eq!(fields["invert"], false);
    assert_eq!(fields["operation"], "new");
    let channels = fields["__choices"]["channel"].as_array().unwrap();
    assert!(channels.contains(&json!("Keep")) && channels.contains(&json!("transparency")));
    // The layer has no mask, so its mask is not offered.
    assert!(!channels.contains(&json!("mask")), "{channels:?}");
    crate::dialogs::confirm(&mut app, dialog).unwrap();
    assert!(app.session.active().unwrap().doc.selection.is_some());
}

#[test]
fn load_selection_without_alpha_channels_offers_the_composite() {
    let (mut app, ctx) = app_with(1);
    let dialog = menu(&mut app, &ctx, "select.loadSelection", json!({})).unwrap()["dialog"].as_u64().unwrap();
    assert_eq!(app.ui.dialog_mut(dialog).unwrap().fields["channel"], "RGB");
    crate::dialogs::confirm(&mut app, dialog).unwrap();
}
