//! UI-level commands (views, panels, zoom, tools, dialogs) and the menu model shared by the native
//! menu bar, the shortcut handler and the control channel.

mod reference;

use serde::Serialize;
use serde_json::{Value, json};

use crate::state::{BeforeAfter, Dialog, RightPanel, SpotOverlay, ViewMode, Zoom};
use crate::{FileDialogRequest, LightcraftApp};

use li_commands::UiCommand;

/// The "Edit → Language" entries, one per language in [`li_i18n::Lang::ALL`], so a language
/// added to the table shows up in the menu (and in the control channel's command list) by itself.
pub const LANGUAGE_COMMANDS: &[UiCommand] = &[
    ("app.language.english", li_i18n::Lang::En.name(), None, "Edit>Language"),
    ("app.language.simplifiedChinese", li_i18n::Lang::ZhHans.name(), None, "Edit>Language"),
    ("app.language.traditionalChinese", li_i18n::Lang::ZhHant.name(), None, "Edit>Language"),
    ("app.language.japanese", li_i18n::Lang::Ja.name(), None, "Edit>Language"),
    ("app.language.portuguese", li_i18n::Lang::PtBr.name(), None, "Edit>Language"),
    ("app.language.korean", li_i18n::Lang::Ko.name(), None, "Edit>Language"),
    ("app.language.german", li_i18n::Lang::De.name(), None, "Edit>Language"),
    ("app.language.french", li_i18n::Lang::Fr.name(), None, "Edit>Language"),
    ("app.language.spanish", li_i18n::Lang::Es.name(), None, "Edit>Language"),
    ("app.language.italian", li_i18n::Lang::It.name(), None, "Edit>Language"),
    ("app.language.russian", li_i18n::Lang::Ru.name(), None, "Edit>Language"),
    ("app.language.czech", li_i18n::Lang::Cs.name(), None, "Edit>Language"),
    ("app.language.indonesian", li_i18n::Lang::Id.name(), None, "Edit>Language"),
];

/// Every UI command: the languages, then everything else. `xtask parity` reads both tables from
/// this file, so an id is checked wherever it is declared.
pub fn ui_commands() -> impl Iterator<Item = &'static UiCommand> {
    LANGUAGE_COMMANDS.iter().chain(UI_COMMANDS)
}

/// The language a Language-menu command selects, if the id is one. The engine and the UI both go
/// through here, so the menu, the settings row and the control channel agree on the mapping.
pub fn language_from_command(id: &str) -> Option<li_i18n::Lang> {
    match id {
        "app.language.english" => Some(li_i18n::Lang::En),
        "app.language.simplifiedChinese" => Some(li_i18n::Lang::ZhHans),
        "app.language.traditionalChinese" => Some(li_i18n::Lang::ZhHant),
        "app.language.japanese" => Some(li_i18n::Lang::Ja),
        "app.language.portuguese" => Some(li_i18n::Lang::PtBr),
        "app.language.korean" => Some(li_i18n::Lang::Ko),
        "app.language.german" => Some(li_i18n::Lang::De),
        "app.language.french" => Some(li_i18n::Lang::Fr),
        "app.language.spanish" => Some(li_i18n::Lang::Es),
        "app.language.italian" => Some(li_i18n::Lang::It),
        "app.language.russian" => Some(li_i18n::Lang::Ru),
        "app.language.czech" => Some(li_i18n::Lang::Cs),
        "app.language.indonesian" => Some(li_i18n::Lang::Id),
        _ => None,
    }
}

/// Platform wording only; the longstanding command ID stays compatible.
pub const REVEAL_LABEL: &str = if cfg!(target_os = "macos") {
    "Show in Finder"
} else if cfg!(target_os = "windows") {
    "Show in File Explorer"
} else {
    "Show in File Manager"
};

/// Human-facing shortcut table: mirror dispatch precedence by parsed chord.
pub(crate) fn shortcut_rows(mac: bool) -> Vec<(String, String)> {
    let mut rows = Vec::new();
    let mut ui_keys = Vec::new();
    for (_, label, sc, _) in ui_commands() {
        if let Some(sc) = sc {
            rows.push(((*label).to_owned(), crate::menubar::shortcut_text(sc, mac)));
            if let Some(key) = crate::shortcuts::parse(sc) {
                ui_keys.push(key);
            }
        }
    }
    for command in lightcraft_engine::command_specs() {
        if let Some(sc) = command.shortcut
            && crate::shortcuts::parse(sc).is_some_and(|key| !ui_keys.contains(&key))
        {
            rows.push((command.label.to_owned(), crate::menubar::shortcut_text(sc, mac)));
        }
    }
    for (sc, id, _) in crate::shortcuts::ALIASES {
        if let Some(label) = ui_commands().find(|c| c.0 == *id).map(|c| c.1).or_else(|| lightcraft_engine::find_command(id).map(|c| c.label)) {
            rows.push((label.to_owned(), crate::menubar::shortcut_text(sc, mac)));
        }
    }
    rows.sort();
    rows.dedup();
    rows
}

pub(crate) fn can_go_back(app: &LightcraftApp) -> bool {
    app.ui.dialog.is_some()
        || app.ui.keyword_painter.is_some()
        || app.ui.fullscreen
        || !app.ui.tool.is_empty()
        || matches!(app.ui.view, ViewMode::Detail | ViewMode::Compare | ViewMode::Survey | ViewMode::Reference)
}

pub const UI_COMMANDS: &[UiCommand] = &[
    ("view.photoGrid", "Photo Grid", None, "View"),
    ("view.squareGrid", "Square Grid", None, "View"),
    // G: Photo Grid ↔ Square Grid (from other views: the photo grid)
    ("view.gridToggle", "Grid", Some("G"), ""),
    ("tool.guidedUpright", "Guided Upright", Some("Shift+G"), "Window>Tools"),
    ("view.detail", "Loupe", Some("E"), "View"),
    ("view.develop", "Develop", Some("D"), "View"),
    ("view.lightsOut", "Lights Out", Some("L"), "View"),
    ("view.compare", "Compare", Some("C"), "View"),
    ("view.survey", "Survey", Some("N"), "View"),
    ("view.people", "People", None, "View"),
    ("view.faceBoxes", "Face Boxes", None, "View"),
    ("view.reference", "Reference View", Some("Shift+R"), "View"),
    ("photo.setReference", "Set as Reference Photo", None, ""),
    ("compare.swap", "Swap Compare Photos", None, "View"),
    ("compare.makeSelect", "Make Candidate the Select", None, "View"),
    ("view.autoAdvance", "Auto Advance", None, "Photo"),
    ("view.filmstrip", "Filmstrip", Some("/"), "View"),
    ("view.leftPanel", "Catalog Panel", Some("Cmd+Shift+L"), "View"),
    ("view.beforeAfter", "Compare Before and After", Some("Y"), "View"),
    ("view.beforeAfterSplit", "Before/After Split", Some("Shift+Y"), "View"),
    ("view.beforeAfterTopBottom", "Before/After Top/Bottom", Some("Alt+Y"), "View"),
    ("view.beforeAfterSplitTopBottom", "Before/After Split Top/Bottom", Some("Alt+Shift+Y"), "View"),
    ("view.showOriginal", "Show Original", Some("\\"), "View"),
    ("view.zoomFit", "Zoom to Fit", Some("Cmd+0"), "View"),
    ("view.zoom100", "Zoom 100%", Some("Cmd+Alt+0"), "View"),
    ("view.zoomToggle", "Toggle Zoom", Some("Z"), "View"),
    // the ratio a click (and Z / Space) zooms to
    ("view.clickZoom", "Click Zoom Ratio", None, ""),
    ("view.zoomIn", "Zoom In", Some("Cmd+="), "View"),
    ("view.zoomOut", "Zoom Out", Some("Cmd+-"), "View"),
    ("view.clipping", "Show Clipping", Some("J"), "View"),
    // in grids S expands/collapses stacks (the engine command it shadows)
    ("view.softProof", "Soft Proofing", Some("S"), "View"),
    ("view.histogram", "Histogram", None, "View"),
    ("view.maskOverlay", "Show Mask Overlay", Some("O"), "View"),
    // Shift+O in the Masking panel (elsewhere it cycles the crop overlay)
    ("view.maskOverlayMode", "Cycle Mask Overlay Mode", None, "View"),
    ("view.maskOverlayColor", "Cycle Mask Overlay Color", None, "View"),
    ("view.maskPins", "Show Mask Pins", None, "View"),
    ("view.visualizeSpots", "Visualize Spots", Some("A"), "View"),
    ("view.cropOverlay", "Cycle Crop Overlay", Some("Shift+O"), "View"),
    ("view.cropOverlayOrientation", "Cycle Crop Overlay Orientation", None, "View"),
    ("view.back", "Back to Grid", Some("Escape"), ""),
    ("tool.done", "Done", Some("Enter"), ""),
    ("view.filterBar", "Filter Bar", Some("Shift+F"), "View"),
    ("local.addRoot", "Add Folder to Local", None, ""),
    ("local.hide", "Remove from Local", None, ""),
    ("local.restoreHidden", "Show Hidden Local Locations", None, ""),
    ("view.fullScreenPreview", "Full Screen Preview", Some("F"), "View"),
    ("view.enterFullScreen", "Enter Full Screen", Some("Cmd+Shift+F"), "View"),
    ("view.infoOverlay", "Cycle Info Overlay", Some("Cmd+I"), "View"),
    ("view.navigator", "Navigator", None, "View"),
    ("panel.edit", "Edit", None, "Window"),
    ("panel.profiles", "Profile Browser", None, "Window"),
    ("panel.crop", "Crop & Rotate", Some("R"), "Window"),
    ("panel.remove", "Remove", Some("Q"), "Window"),
    ("panel.masking", "Mask", Some("Shift+W"), "Window"),
    ("panel.redeye", "Red Eye", None, "Window"),
    ("panel.presets", "Presets", None, "Window"),
    ("panel.info", "Info", Some("I"), "Window"),
    ("panel.keywords", "Keywords", None, "Window"),
    ("panel.versions", "Versions", Some("Shift+V"), "Window"),
    ("panel.activity", "History", None, "Window"),
    ("panel.close", "Close Panel", None, ""),
    ("section.light", "Light", Some("Cmd+1"), "Window>Edit Sections"),
    ("section.color", "Color", Some("Cmd+2"), "Window>Edit Sections"),
    ("section.effects", "Effects", Some("Cmd+3"), "Window>Edit Sections"),
    ("section.detail", "Detail", Some("Cmd+4"), "Window>Edit Sections"),
    ("section.optics", "Optics", Some("Cmd+5"), "Window>Edit Sections"),
    ("tool.brush", "Brush", Some("K"), "Window>Tools"),
    ("tool.linear", "Linear Gradient", Some("M"), "Window>Tools"),
    ("tool.radial", "Radial Gradient", Some("Shift+M"), "Window>Tools"),
    ("tool.wbPicker", "White Balance Selector", Some("W"), "Window>Tools"),
    ("tool.none", "No Tool", None, ""),
    // brush size / feather of the active brush (Masking brush, Remove tool and its selected spot)
    ("brush.smaller", "Decrease Brush Size", Some("["), "Window>Tools"),
    ("brush.larger", "Increase Brush Size", Some("]"), "Window>Tools"),
    ("brush.featherLess", "Decrease Brush Feather", Some("Shift+["), "Window>Tools"),
    ("brush.featherMore", "Increase Brush Feather", Some("Shift+]"), "Window>Tools"),
    ("dialog.newAlbum", "New Collection…", None, "File"),
    ("dialog.newFolder", "New Folder…", Some("Cmd+Shift+N"), "File"),
    ("dialog.smartAlbum", "New Smart Collection…", None, "File"),
    ("view.photoCounts", "Show Photo Counts", None, "View"),
    ("view.slideshow", "Slideshow", Some("Cmd+Alt+Enter"), "View"),
    ("view.secondWindow", "Second Window", Some("Cmd+F11"), "Window"),
    ("tool.keywordPainter", "Keyword Painter", None, ""),
    ("view.gridInfo", "Grid Info", None, ""),
    ("dialog.allMetadata", "All Metadata…", None, "Photo"),
    ("dialog.newSmartAlbum", "New Smart Collection from Filter…", Some("Cmd+Alt+N"), "File"),
    ("dialog.createPreset", "Create Preset…", Some("Cmd+Shift+P"), "Photo"),
    ("dialog.autoStack", "Auto-Stack by Capture Time…", None, "Photo>Stack"),
    ("dialog.copySettings", "Choose Edit Settings to Copy…", Some("Cmd+Shift+C"), "Edit"),
    ("dialog.pasteSettings", "Paste Selected Settings…", Some("Cmd+Shift+V"), "Edit"),
    ("dialog.syncSettings", "Sync Settings…", Some("Cmd+Shift+S"), "Photo"),
    ("view.focusSearch", "Find…", Some("Cmd+F"), "Edit"),
    ("dialog.proofSheet", "Export Proof Sheet…", None, "File"),
    ("dialog.export", "Export…", Some("Cmd+Shift+E"), "File"),
    ("dialog.smartSort", "Smart Sort & Export…", None, "File"),
    // replace the original with the edited render (asks first; raws get a JPEG beside them)
    ("dialog.saveOverOriginal", "Save Over Original…", Some("Cmd+Alt+S"), "File"),
    ("photo.editInExternal", "Edit In…", Some("Cmd+E"), "Photo"),
    ("dialog.mergePixelShift", "Sony Pixel Shift…", None, "Photo>Photo Merge"),
    ("dialog.mergeHdr", "HDR…", Some("Ctrl+H"), "Photo>Photo Merge"),
    ("dialog.mergePanorama", "Panorama…", Some("Ctrl+M"), "Photo>Photo Merge"),
    ("dialog.mergeHdrPanorama", "HDR Panorama…", None, "Photo>Photo Merge"),
    ("merge.hdrLast", "HDR with Last Settings", Some("Ctrl+Shift+H"), "Photo>Photo Merge"),
    ("merge.panoramaLast", "Panorama with Last Settings", Some("Ctrl+Shift+M"), "Photo>Photo Merge"),
    ("merge.hdrPanoramaLast", "HDR Panorama with Last Settings", None, "Photo>Photo Merge"),
    ("file.addPhotos", "Import Photos…", None, "File"),
    ("file.addFolder", "Import from Folder…", Some("Cmd+Shift+I"), "File"),
    ("file.addFromDevice", "Import from Device", None, ""),
    ("file.findMissing", "Find Missing Photos…", None, "File"),
    ("file.backupLibrary", "Back Up Library…", None, "File"),
    ("file.restoreLibrary", "Restore Library from Backup…", None, "File"),
    ("photo.locate", "Locate Missing File…", None, ""),
    ("dialog.saveMetadataPreset", "Save Metadata Preset…", None, ""),
    ("app.quit", "Quit Local Image", Some("Cmd+Q"), "File"),
    ("file.importPresets", "Import Profiles & Presets…", None, "File"),
    ("file.exportPresets", "Export Presets…", None, "File"),
    // Edit panel ▸ Curve ▸ Point Curve dropdown
    ("file.importCurvePresets", "Import Point Curve Presets…", None, ""),
    ("file.exportCurvePresets", "Export Point Curve Presets…", None, ""),
    ("app.settings", "Preferences…", Some("Cmd+,"), "Edit"),
    ("app.openLibrary", "Open Library…", None, "File"),
    ("app.about", "About Local Image", None, "Help"),
    ("app.checkUpdates", "Check for Updates…", None, "Help"),
    ("app.systemInfo", "System Info…", None, "Help"),
    ("app.whatsNew", "What's New", None, "Help"),
    ("dialog.cull", "Assisted Culling…", None, "Photo"),
    ("app.help", "Local Image Help", Some("F1"), "Help"),
    ("app.feedback", "Send Feedback…", None, "Help"),
    ("app.website", "Local Image Website", None, "Help"),
    ("app.github", "Local Image on GitHub", None, "Help"),
    ("app.artcraft", "ArtCraft Website", None, "Help"),
    ("app.shortcuts", "Keyboard Shortcuts", Some("Cmd+/"), "Help"),
    ("app.export", "Export Now", None, ""),
    ("app.showInFinder", REVEAL_LABEL, Some("Cmd+R"), "Photo"),
    ("dialog.rename", "Rename Photos…", Some("F2"), "Photo"),
    ("dialog.labelNames", "Edit Color Label Names…", None, ""),
    ("dialog.captureTime", "Edit Capture Time…", None, "Photo"),
    ("photo.tagFromTracklog", "Auto-Tag from Tracklog…", None, "Photo"),
    ("app.exportPrevious", "Export with Previous", Some("Cmd+Alt+Shift+E"), "File"),
];

fn panel(app: &mut LightcraftApp, ctx: &egui::Context, p: RightPanel, name: &str) {
    let auxiliary = matches!(p, RightPanel::Versions | RightPanel::Activity);
    if app.ui.right == p {
        app.ui.right = if auxiliary {
            app.ui.auxiliary_return.take().filter(|(view, _)| *view == app.ui.view).map(|(_, panel)| panel).unwrap_or(RightPanel::None)
        } else {
            RightPanel::None
        };
        app.toast(ctx, li_i18n::tr_format!("{name} Off", name = name));
    } else {
        if auxiliary && !matches!(app.ui.right, RightPanel::Versions | RightPanel::Activity) {
            app.ui.auxiliary_return = Some((app.ui.view, app.ui.right));
        }
        app.ui.right = p;
        app.toast(ctx, li_i18n::tr_format!("{name} On", name = name));
        if p.is_edit_tool() && !matches!(app.ui.view, ViewMode::Detail) {
            app.ui.view = ViewMode::Detail;
        }
    }
    let edit_tool =
        matches!(app.ui.tool.as_str(), "brush" | "linear" | "radial" | "object" | "wbPicker" | "pointColor" | "skinTone" | "colorRange" | "negDmin")
            || app.ui.tool.starts_with("tat:");
    if (p == RightPanel::Edit && !edit_tool) || (!matches!(p, RightPanel::Masking | RightPanel::Edit) && app.ui.tool != "wbPicker") {
        app.ui.tool.clear();
    }
    app.ui.pending_mask_shape = None;
    app.ui.pending_mask_origin = None;
    let _ = app.session.end_interaction();
}

/// `[` / `]` (size ×`k`) and ⇧`[` / ⇧`]` (feather +`df`) for the brush in use: the Remove tool's
/// (and its selected spot's) or the Masking brush's.
fn adjust_brush(app: &mut LightcraftApp, k: f32, df: f32) -> Value {
    if app.ui.right == RightPanel::Remove {
        app.ui.remove_size = (app.ui.remove_size * k).clamp(0.001, 0.25);
        app.ui.remove_feather = (app.ui.remove_feather + df).clamp(0.0, 100.0);
        if app.session.active_spot.is_some() {
            let mut p = json!({});
            if k != 1.0 {
                p["size"] = json!(app.ui.remove_size);
            }
            if df != 0.0 {
                p["feather"] = json!(app.ui.remove_feather);
            }
            let _ = app.run("spot.update", p);
        }
        json!({"size": app.ui.remove_size, "feather": app.ui.remove_feather})
    } else {
        app.ui.brush_size = (app.ui.brush_size * k).clamp(0.002, 0.5);
        app.ui.brush_feather = (app.ui.brush_feather + df).clamp(0.0, 100.0);
        json!({"size": app.ui.brush_size, "feather": app.ui.brush_feather})
    }
}

/// An sRGB colour from `"#rrggbb"` or `[r, g, b]` (0..255).
pub fn parse_rgb(v: &Value) -> Option<[u8; 3]> {
    if let Some(s) = v.as_str() {
        let h = s.strip_prefix('#').unwrap_or(s);
        if h.len() != 6 {
            return None;
        }
        let c = |i: usize| u8::from_str_radix(h.get(i..i + 2)?, 16).ok();
        return Some([c(0)?, c(2)?, c(4)?]);
    }
    let a = v.as_array()?;
    let c = |i: usize| a.get(i)?.as_f64().map(|x| x.clamp(0.0, 255.0).round() as u8);
    Some([c(0)?, c(1)?, c(2)?])
}

/// Handle UI commands; `None` means "not a UI command — send it to the engine".
pub fn run_ui_command(app: &mut LightcraftApp, id: &str, p: &Value) -> Option<Result<Value, String>> {
    if let Some(result) = crate::panels::smart_sort::review_history_command(app, id) {
        return Some(result);
    }
    if let Some(language) = language_from_command(id) {
        app.ui.language = language;
        if app.hosted_menus {
            app.open_shared_language = Some(language);
        }
        // Immediately, not on the next frame: the reply and anything else run this frame
        // (menus rebuilt from it, toasts) are already in the new language.
        li_i18n::set_current(app.ui.language);
        return Some(Ok(json!(app.ui.language)));
    }
    // The app's own context: a toast ends by its clock, and a fresh context's clock starts at 0.
    let ctx = app.tasks.repaint.clone().unwrap_or_default();
    if let Some(result) = reference::run(app, id, p) {
        return Some(result);
    }
    let r: Result<Value, String> = match id {
        "view.photoGrid" => {
            app.ui.view = ViewMode::PhotoGrid;
            Ok(Value::Null)
        }
        "view.squareGrid" => {
            app.ui.view = ViewMode::SquareGrid;
            Ok(Value::Null)
        }
        "view.gridInfo" => {
            // {info?: filename | exposure | date} (cycles when omitted)
            let next = match p.get("info").and_then(Value::as_str) {
                Some(i @ ("filename" | "exposure" | "date")) => i.to_string(),
                Some(other) => return Some(Err(format!("view.gridInfo: unknown `{other}` (filename|exposure|date)"))),
                None => match app.ui.grid_info.as_str() {
                    "filename" => "exposure".into(),
                    "exposure" => "date".into(),
                    _ => "filename".into(),
                },
            };
            app.ui.grid_info = next;
            app.ui.show_filenames = true;
            Ok(json!({"info": app.ui.grid_info}))
        }
        "tool.keywordPainter" => {
            // {keyword?}: paint that keyword onto photos in the grid by clicking them; no keyword stops
            app.ui.keyword_painter = p.get("keyword").and_then(Value::as_str).map(str::trim).filter(|k| !k.is_empty()).map(str::to_string);
            if app.ui.keyword_painter.is_some() && !matches!(app.ui.view, ViewMode::PhotoGrid | ViewMode::SquareGrid) {
                app.ui.view = ViewMode::PhotoGrid;
            }
            if let Some(k) = app.ui.keyword_painter.clone() {
                app.toast(&ctx, li_i18n::tr_format!("Painting “{k}”: click photos to add or remove it · Esc stops", k = k));
            }
            Ok(json!({"keyword": app.ui.keyword_painter}))
        }
        "view.secondWindow" => {
            app.ui.second_window = p.get("show").and_then(Value::as_bool).unwrap_or(!app.ui.second_window);
            Ok(json!({"show": app.ui.second_window}))
        }
        "view.photoCounts" => {
            app.ui.show_counts = p.get("show").and_then(Value::as_bool).unwrap_or(!app.ui.show_counts);
            Ok(json!({"show": app.ui.show_counts}))
        }
        "view.gridToggle" => {
            app.ui.view = if app.ui.view == ViewMode::PhotoGrid { ViewMode::SquareGrid } else { ViewMode::PhotoGrid };
            Ok(Value::Null)
        }
        "view.detail" => {
            let _ = app.session.end_interaction();
            app.ui.right = RightPanel::None;
            app.ui.tool.clear();
            app.ui.view = ViewMode::Detail;
            Ok(Value::Null)
        }
        "view.develop" => {
            if let Err(e) = app.session.end_interaction() {
                return Some(Err(e.to_string()));
            }
            app.ui.view = ViewMode::Detail;
            app.ui.right = RightPanel::Edit;
            app.ui.tool.clear();
            Ok(Value::Null)
        }
        "view.lightsOut" => {
            app.ui.lights_out = (app.ui.lights_out + 1) % 3;
            Ok(json!({"mode":app.ui.lights_out}))
        }
        "view.compare" => crate::panels::compare::enter_compare(app),
        "view.faceBoxes" => {
            app.ui.face_boxes = p.get("show").and_then(Value::as_bool).unwrap_or(!app.ui.face_boxes);
            Ok(json!({"show": app.ui.face_boxes}))
        }
        "view.people" => {
            app.ui.view = ViewMode::People;
            Ok(json!({"people": app.session.catalog.people().len()}))
        }
        "view.survey" => {
            app.ui.view = ViewMode::Survey;
            Ok(json!({"photos": crate::panels::compare::survey_photos(app).len()}))
        }
        "compare.swap" => crate::panels::compare::swap(app),
        "compare.makeSelect" => crate::panels::compare::make_select(app),
        "view.autoAdvance" => {
            app.ui.auto_advance = !app.ui.auto_advance;
            app.toast(&ctx, li_i18n::library::t(if app.ui.auto_advance { "Auto Advance On" } else { "Auto Advance Off" }));
            Ok(json!({"autoAdvance": app.ui.auto_advance}))
        }
        "view.back" => {
            if app.ui.dialog.is_some() {
                app.ui.dialog = None;
            } else if app.ui.keyword_painter.is_some() {
                app.ui.keyword_painter = None;
            } else if app.ui.fullscreen {
                app.ui.fullscreen = false;
                app.ui.slideshow = None;
            } else if !app.ui.tool.is_empty() {
                app.ui.pending_mask_shape = None;
                app.ui.pending_mask_origin = None;
                let _ = app.session.end_interaction();
                app.ui.tool.clear();
            } else if matches!(app.ui.view, ViewMode::Compare | ViewMode::Survey | ViewMode::Reference) {
                app.ui.view = ViewMode::Detail;
            } else if app.ui.view == ViewMode::Detail {
                app.ui.view = ViewMode::PhotoGrid;
            }
            Ok(Value::Null)
        }
        "view.slideshow" => {
            // {interval?: seconds (4)}: the photos in view, full screen, one after another
            let interval = p.get("interval").and_then(Value::as_f64).unwrap_or(4.0).clamp(0.5, 120.0);
            if app.session.active().is_none() {
                let first = app.session.visible_cloned().first().copied();
                match first {
                    Some(f) => {
                        let _ = app.run("library.select", json!({"ids": [f.0]}));
                    }
                    None => return Some(Err("no photos to show".into())),
                }
            }
            let now = ctx.input(|i| i.time);
            app.ui.slideshow = Some((interval, now + interval, false));
            app.ui.fullscreen = true;
            app.ui.zoom = Zoom::Fit;
            app.ui.tool.clear();
            let _ = app.session.end_interaction();
            app.toast(&ctx, li_i18n::library::t("Slideshow · Space pauses · Esc ends"));
            Ok(json!({"interval": interval}))
        }
        "view.fullScreenPreview" => {
            app.ui.fullscreen = !app.ui.fullscreen;
            if !app.ui.fullscreen {
                app.ui.slideshow = None;
            }
            if app.ui.fullscreen {
                app.ui.zoom = Zoom::Fit;
                app.ui.tool.clear();
                let _ = app.session.end_interaction();
            }
            Ok(json!({"fullscreen": app.ui.fullscreen}))
        }
        "view.enterFullScreen" => {
            // applied by the host's frame logic (it knows the window's current state)
            let on = p.get("on").and_then(Value::as_bool);
            app.ui.window_fullscreen = Some(on.unwrap_or(!app.window_is_fullscreen));
            Ok(json!({"windowFullscreen": app.ui.window_fullscreen}))
        }
        "view.infoOverlay" => {
            app.ui.info_overlay = match p.get("mode").and_then(Value::as_str) {
                Some(m) => match serde_json::from_value(json!(m)) {
                    Ok(v) => v,
                    Err(_) => return Some(Err(format!("unknown info overlay `{m}` (off|basic|exposure)"))),
                },
                None => app.ui.info_overlay.next(),
            };
            let label = match app.ui.info_overlay {
                crate::state::InfoOverlay::Off => "Info Overlay Off",
                crate::state::InfoOverlay::Basic => "Info Overlay: File",
                crate::state::InfoOverlay::Exposure => "Info Overlay: Exposure",
            };
            app.toast(&ctx, li_i18n::library::t(label));
            Ok(json!({"infoOverlay": app.ui.info_overlay}))
        }
        "view.navigator" => {
            app.ui.navigator = !app.ui.navigator;
            Ok(json!({"navigator": app.ui.navigator}))
        }
        "app.settings" => {
            let tab = p.get("tab").and_then(Value::as_str).unwrap_or("general");
            if !crate::panels::settings::TABS.iter().any(|(id, _)| *id == tab) {
                let tabs: Vec<&str> = crate::panels::settings::TABS.iter().map(|(id, _)| *id).collect();
                return Some(Err(format!("unknown settings tab `{tab}` ({})", tabs.join("|"))));
            }
            if app.hosted_menus {
                app.open_shared_preferences = Some(tab.into());
            } else {
                app.ui.dialog = Some(Dialog::Settings { tab: tab.into() });
            }
            Ok(Value::Null)
        }
        "app.openLibrary" => {
            let result = crate::panels::settings::open_library(app, p);
            if result.as_ref().is_ok_and(|v| v.get("path").is_some()) && app.host_session.is_none() {
                app.ui.empty_library_startup(app.session.catalog.is_empty());
            }
            result
        }
        "file.backupLibrary" | "file.restoreLibrary" => {
            let action = if id == "file.backupLibrary" { app.services.backup_library.as_mut() } else { app.services.restore_library.as_mut() };
            match action {
                Some(f) => f(&mut app.session),
                None => Err("not available here: on the desktop the library is a folder; back it up with your other files".into()),
            }
        }
        "view.filmstrip" => {
            app.ui.filmstrip = !app.ui.filmstrip;
            Ok(Value::Null)
        }
        "view.leftPanel" => {
            app.ui.left_panel = !app.ui.left_panel;
            Ok(Value::Null)
        }
        "view.beforeAfter" => {
            app.ui.before_after = if app.ui.before_after == BeforeAfter::SideBySide { BeforeAfter::Off } else { BeforeAfter::SideBySide };
            Ok(Value::Null)
        }
        "view.beforeAfterSplit" => {
            app.ui.before_after = if app.ui.before_after == BeforeAfter::Split { BeforeAfter::Off } else { BeforeAfter::Split };
            Ok(Value::Null)
        }
        "view.beforeAfterTopBottom" => {
            app.ui.before_after = if app.ui.before_after == BeforeAfter::TopBottom { BeforeAfter::Off } else { BeforeAfter::TopBottom };
            Ok(Value::Null)
        }
        "view.beforeAfterSplitTopBottom" => {
            app.ui.before_after = if app.ui.before_after == BeforeAfter::SplitTopBottom { BeforeAfter::Off } else { BeforeAfter::SplitTopBottom };
            Ok(Value::Null)
        }
        "view.showOriginal" => {
            if app.ui.view != ViewMode::Detail {
                app.ui.before_after = BeforeAfter::Off;
                return Some(Ok(Value::Null));
            }
            app.ui.before_after = if app.ui.before_after == BeforeAfter::Original { BeforeAfter::Off } else { BeforeAfter::Original };
            Ok(Value::Null)
        }
        "view.zoomFit" => {
            app.ui.zoom = Zoom::Fit;
            Ok(Value::Null)
        }
        "view.zoom100" => {
            app.ui.zoom = Zoom::Percent(100);
            Ok(Value::Null)
        }
        "view.zoomToggle" => {
            // the same ratio a click on the photo zooms to
            app.ui.zoom = if app.ui.zoom == Zoom::Fit { Zoom::Percent(app.ui.click_zoom) } else { Zoom::Fit };
            app.ui.zoom_anim = true;
            Ok(Value::Null)
        }
        "view.clickZoom" => {
            // {ratio?: 1|2|3|4|8} → {ratio}
            if let Some(r) = p.get("ratio").and_then(Value::as_f64) {
                let pct = (r * 100.0).round() as u32;
                if !crate::state::CLICK_ZOOMS.contains(&pct) {
                    return Some(Err(format!("view.clickZoom: ratio {r} (1, 2, 3, 4 or 8)")));
                }
                app.ui.click_zoom = pct;
            }
            Ok(json!({"ratio": app.ui.click_zoom / 100}))
        }
        "view.zoomIn" | "view.zoomOut" => {
            let steps = [25u32, 50, 100, 200, 400, 800];
            let cur = match app.ui.zoom {
                Zoom::Percent(p) => p,
                _ => 25,
            };
            let next = if id == "view.zoomIn" {
                steps.iter().find(|s| **s > cur).copied().unwrap_or(800)
            } else {
                steps.iter().rev().find(|s| **s < cur).copied().unwrap_or(0)
            };
            app.ui.zoom = if next == 0 { Zoom::Fit } else { Zoom::Percent(next) };
            Ok(Value::Null)
        }
        "view.clipping" => {
            app.ui.show_clipping = !app.ui.show_clipping;
            Ok(Value::Null)
        }
        "view.softProof" => {
            let proof = match lightcraft_engine::update_soft_proof(&app.ui.proof, p) {
                Ok(proof) => proof,
                Err(e) => return Some(Err(e)),
            };
            let on = match p.get("on") {
                Some(value) => match value.as_bool() {
                    Some(on) => on,
                    None => return Some(Err("view.softProof: on must be a boolean".into())),
                },
                None if p.as_object().is_some_and(|p| !p.is_empty()) => app.ui.soft_proof,
                None => !app.ui.soft_proof,
            };
            app.ui.proof = proof;
            app.ui.soft_proof = on;
            if app.ui.soft_proof && !matches!(app.ui.view, ViewMode::Detail | ViewMode::Reference) {
                app.ui.view = ViewMode::Detail;
            }
            let pr = &app.ui.proof;
            Ok(
                json!({"on": app.ui.soft_proof, "space": pr.space, "destWarning": pr.dest_warning, "displayWarning": pr.display_warning, "profile": pr.label(), "intent": pr.intent, "bpc": pr.bpc, "simulatePaper": pr.simulate_paper}),
            )
        }
        "view.histogram" => {
            app.ui.histogram = !app.ui.histogram;
            Ok(Value::Null)
        }
        "view.maskOverlay" => {
            app.ui.mask_overlay = p.get("show").and_then(Value::as_bool).unwrap_or(!app.ui.mask_overlay);
            Ok(json!({"maskOverlay": app.ui.mask_overlay}))
        }
        "view.maskOverlayMode" => {
            use lightcraft_engine::pipeline::MaskView;
            let cur = MaskView::parse(&app.ui.mask_overlay_mode).unwrap_or_default();
            let next = match p.get("mode").and_then(Value::as_str) {
                Some(m) => match MaskView::parse(m) {
                    Some(v) => v,
                    None => {
                        let names: Vec<&str> = MaskView::ALL.iter().map(|v| v.name()).collect();
                        return Some(Err(format!("view.maskOverlayMode: unknown mode `{m}` ({})", names.join("|"))));
                    }
                },
                None => cur.next(),
            };
            app.ui.mask_overlay_mode = next.name().into();
            app.ui.mask_overlay = true;
            app.toast(&ctx, next.label());
            Ok(json!({"mode": next.name()}))
        }
        "view.maskOverlayColor" => {
            // no params: the next of the panel's swatch colours
            if p.get("color").is_none() && p.get("opacity").is_none() {
                let all = crate::panels::masking::OVERLAY_COLORS;
                let i = all.iter().position(|c| *c == app.ui.mask_overlay_color).map_or(0, |i| (i + 1) % all.len());
                app.ui.mask_overlay_color = all[i];
            }
            if let Some(c) = p.get("color") {
                match parse_rgb(c) {
                    Some(rgb) => app.ui.mask_overlay_color = rgb,
                    None => return Some(Err("view.maskOverlayColor: `color` is \"#rrggbb\" or [r, g, b]".into())),
                }
            }
            if let Some(o) = p.get("opacity").and_then(Value::as_f64) {
                app.ui.mask_overlay_opacity = o.clamp(0.0, 100.0) as f32;
            }
            let [r, g, b] = app.ui.mask_overlay_color;
            Ok(json!({"color": format!("#{r:02x}{g:02x}{b:02x}"), "opacity": app.ui.mask_overlay_opacity}))
        }
        "brush.smaller" | "brush.larger" | "brush.featherLess" | "brush.featherMore" => {
            let (k, df) = match id {
                "brush.smaller" => (1.0 / 1.2, 0.0),
                "brush.larger" => (1.2, 0.0),
                "brush.featherLess" => (1.0, -10.0),
                _ => (1.0, 10.0),
            };
            Ok(adjust_brush(app, k, df))
        }
        "view.maskPins" => {
            app.ui.mask_pins = p.get("show").and_then(Value::as_bool).unwrap_or(!app.ui.mask_pins);
            Ok(json!({"maskPins": app.ui.mask_pins}))
        }
        "view.visualizeSpots" => {
            // like Lightroom's A: opens the Remove tool with the view on, or toggles it there
            if app.ui.right == RightPanel::Remove {
                app.ui.visualize_spots = !app.ui.visualize_spots;
            } else {
                app.ui.right = RightPanel::Remove;
                app.ui.visualize_spots = true;
            }
            Ok(Value::Null)
        }
        "view.cropOverlay" => {
            use crate::state::CropOverlay::*;
            app.ui.crop_overlay = match app.ui.crop_overlay {
                Thirds => Grid,
                Grid => Golden,
                Golden => Diagonal,
                Diagonal => Triangle,
                Triangle => Spiral,
                Spiral => None,
                None => Thirds,
            };
            Ok(json!({"overlay": app.ui.crop_overlay}))
        }
        "view.cropOverlayOrientation" => {
            app.ui.crop_overlay_orient = (app.ui.crop_overlay_orient + 1) % 4;
            Ok(json!({"orientation": app.ui.crop_overlay_orient}))
        }
        "local.addRoot" => {
            // a folder kept in Local's sidebar (saved with the UI state); nothing on disk changes
            let Some(path) = p.get("path").and_then(Value::as_str) else { return Some(Err("local.addRoot needs a path".into())) };
            let abs = std::path::absolute(path).map(|a| a.to_string_lossy().trim_end_matches(['/', '\\']).to_string()).unwrap_or(path.into());
            let abs = if abs.is_empty() { path.to_string() } else { abs };
            if !std::path::Path::new(&abs).is_dir() {
                return Some(Err(format!("{path}: not a folder")));
            }
            use crate::panels::left::same_folder;
            if !app.ui.local_roots.iter().any(|r| same_folder(r, &abs)) {
                app.ui.local_roots.push(abs.clone());
            }
            app.ui.hidden_locations.retain(|h| !same_folder(h, &abs));
            Ok(json!({"roots": app.ui.local_roots}))
        }
        "local.hide" => match p.get("path").and_then(Value::as_str) {
            Some(path) => {
                if !app.ui.hidden_locations.iter().any(|h| crate::panels::left::same_folder(h, path)) {
                    app.ui.hidden_locations.push(path.to_string());
                }
                Ok(json!({"hidden": app.ui.hidden_locations}))
            }
            None => Err("local.hide needs a path".into()),
        },
        "local.restoreHidden" => {
            // one path, or (no path) every hidden location
            match p.get("path").and_then(Value::as_str) {
                Some(path) => app.ui.hidden_locations.retain(|h| !crate::panels::left::same_folder(h, path)),
                None => app.ui.hidden_locations.clear(),
            }
            Ok(json!({"hidden": app.ui.hidden_locations}))
        }
        "view.filterBar" => {
            app.ui.filter_bar = !app.ui.filter_bar;
            if app.ui.filter_bar && !matches!(app.ui.view, ViewMode::PhotoGrid | ViewMode::SquareGrid) {
                app.ui.view = ViewMode::PhotoGrid;
            }
            Ok(json!({"filterBar": app.ui.filter_bar}))
        }
        "panel.edit" => {
            panel(app, &ctx, RightPanel::Edit, "Edit");
            Ok(Value::Null)
        }
        "panel.profiles" => {
            // toggles between the profile browser and the Edit panel it belongs to
            app.ui.right = if app.ui.right == RightPanel::Profiles { RightPanel::Edit } else { RightPanel::Profiles };
            if !matches!(app.ui.view, ViewMode::Detail) {
                app.ui.view = ViewMode::Detail;
            }
            Ok(json!({"open": app.ui.right == RightPanel::Profiles}))
        }
        "panel.crop" => {
            panel(app, &ctx, RightPanel::Crop, "Crop, Rotate, Geometry");
            Ok(Value::Null)
        }
        "panel.remove" => {
            if app.ui.right == RightPanel::Remove {
                // H while the Remove tool is active: toggle the spot overlay (Lightroom behaviour)
                match app.ui.remove_overlay {
                    SpotOverlay::Never => {
                        app.ui.remove_overlay = app.ui.remove_overlay_remembered.unwrap_or(SpotOverlay::Auto);
                        app.ui.remove_overlay_remembered = None;
                    }
                    overlay => {
                        app.ui.remove_overlay_remembered = Some(overlay);
                        app.ui.remove_overlay = SpotOverlay::Never;
                    }
                }
            } else {
                panel(app, &ctx, RightPanel::Remove, "Remove");
                if app.ui.right == RightPanel::Remove && app.ui.tool.is_empty() {
                    app.ui.tool = "remove".into();
                }
            }
            Ok(Value::Null)
        }
        "panel.masking" => {
            panel(app, &ctx, RightPanel::Masking, "Mask");
            Ok(Value::Null)
        }
        "panel.redeye" => {
            panel(app, &ctx, RightPanel::RedEye, "Red Eye");
            Ok(Value::Null)
        }
        "panel.info" => {
            panel(app, &ctx, RightPanel::Info, "Info");
            Ok(Value::Null)
        }
        "panel.keywords" => {
            panel(app, &ctx, RightPanel::Keywords, "Keywords");
            Ok(Value::Null)
        }
        "panel.versions" => {
            panel(app, &ctx, RightPanel::Versions, "Versions");
            Ok(Value::Null)
        }
        "panel.activity" => {
            panel(app, &ctx, RightPanel::Activity, "History");
            Ok(Value::Null)
        }
        "panel.presets" => {
            app.ui.presets = !app.ui.presets;
            if app.ui.presets && app.ui.view != ViewMode::Detail {
                app.ui.view = ViewMode::Detail;
            }
            Ok(Value::Null)
        }
        "tool.done" => {
            // Return finishes both tool panels and the mask tools hosted in Edit.
            use RightPanel::*;
            if app.ui.dialog.is_none()
                && (matches!(app.ui.right, Crop | Remove | RedEye | Masking)
                    || (app.ui.right == Edit && matches!(app.ui.tool.as_str(), "brush" | "linear" | "radial")))
            {
                let _ = app.session.end_interaction();
                app.ui.tool.clear();
                app.ui.right = Edit;
                app.ui.pending_mask_shape = std::option::Option::None;
                app.ui.pending_mask_origin = std::option::Option::None;
            }
            Ok(Value::Null)
        }
        "panel.close" => {
            app.ui.right = RightPanel::None;
            app.ui.presets = false;
            Ok(Value::Null)
        }
        s if s.starts_with("section.") => {
            let sec = &s["section.".len()..];
            if app.ui.right != RightPanel::Edit {
                app.ui.right = RightPanel::Edit;
            }
            app.ui.toggle_section(sec);
            Ok(Value::Null)
        }
        s if s.starts_with("tool.") => {
            let tool = &s["tool.".len()..];
            app.ui.pending_mask_shape = None;
            app.ui.pending_mask_origin = None;
            let _ = app.session.end_interaction();
            match tool {
                "none" => app.ui.tool.clear(),
                "guidedUpright" => {
                    // Crop & Geometry with Guided Upright on, ready to draw guides
                    app.ui.right = RightPanel::Crop;
                    app.ui.view = ViewMode::Detail;
                    let guided = app
                        .session
                        .active()
                        .and_then(|id| app.session.develop_of(id))
                        .is_some_and(|d| d.geometry.upright == lightcraft_develop::Upright::Guided);
                    if !guided && let Err(e) = app.run("geometry.upright", json!({"mode": "guided"})) {
                        return Some(Err(e));
                    }
                    app.ui.tool = "guidedUpright".into();
                }
                "brush" => {
                    app.ui.right = RightPanel::Edit;
                    app.ui.view = ViewMode::Detail;
                    app.ui.tool = "brush".into();
                }
                "linear" | "radial" => {
                    app.ui.right = RightPanel::Edit;
                    app.ui.view = ViewMode::Detail;
                    app.ui.tool = tool.into();
                    let label = app.session.layer_label("Draw Mask", app.session.active_mask);
                    let _ = app.session.begin_interaction(&label);
                    let command = if app.session.active_mask.is_some() { "mask.addComponent" } else { "mask.add" };
                    let result = app.session.execute(command, &json!({"kind":tool})).map_err(|e| e.to_string());
                    app.ui.pending_mask_shape = app
                        .session
                        .active()
                        .and_then(|id| app.session.develop_of(id))
                        .and_then(|d| d.masks.iter().find(|m| Some(m.id) == app.session.active_mask).map(|m| (m.id, m.components.len() - 1)));
                    return Some(result);
                }
                "wbPicker" => {
                    app.ui.right = RightPanel::Edit;
                    app.ui.view = ViewMode::Detail;
                    app.ui.tool = "wbPicker".into();
                }
                other => return Some(Err(format!("unknown tool `{other}`"))),
            }
            Ok(Value::Null)
        }
        "dialog.newFolder" => {
            app.ui.dialog = Some(Dialog::NewAlbum { name: p.get("name").and_then(Value::as_str).unwrap_or("").into(), folder: true });
            Ok(Value::Null)
        }
        "dialog.newAlbum" => {
            app.ui.dialog = Some(Dialog::NewAlbum { name: p.get("name").and_then(Value::as_str).unwrap_or("").into(), folder: false });
            Ok(Value::Null)
        }
        "dialog.autoStack" => {
            app.ui.dialog = Some(Dialog::AutoStack { gap: p.get("gap").and_then(Value::as_f64).unwrap_or(60.0) as f32 });
            Ok(Value::Null)
        }
        "dialog.allMetadata" => {
            let r = match app.session.execute("photo.allMetadata", p) {
                Ok(r) => r,
                Err(e) => return Some(Err(e.to_string())),
            };
            let title = app.session.active().and_then(|id| app.session.catalog.photo(id)).map(|p| p.file_name.clone()).unwrap_or_default();
            app.ui.dialog = Some(Dialog::AllMetadata { title, rows: r, search: String::new() });
            Ok(Value::Null)
        }
        "dialog.smartAlbum" => {
            // {id?}: edit that smart album's rules; without: a new one starting at Rating ≥ 3
            let album = p
                .get("id")
                .and_then(Value::as_u64)
                .and_then(|id| app.session.catalog.album(lightcraft_catalog::AlbumId(id)).filter(|a| a.is_smart()).cloned());
            app.ui.dialog = Some(match album {
                Some(a) => Dialog::SmartRules {
                    id: Some(a.id.0),
                    name: a.name.clone(),
                    rules: a.smart.as_ref().and_then(|f| f.rule_set.clone()).unwrap_or_default(),
                },
                None => Dialog::SmartRules {
                    id: None,
                    name: p.get("name").and_then(Value::as_str).unwrap_or("").into(),
                    rules: lightcraft_catalog::RuleSet { rules: vec![crate::panels::rules_editor::new_rule()], ..Default::default() },
                },
            });
            Ok(Value::Null)
        }
        "dialog.newSmartAlbum" => {
            app.ui.dialog = Some(Dialog::NewSmartAlbum { name: p.get("name").and_then(Value::as_str).unwrap_or("").into() });
            Ok(Value::Null)
        }
        "dialog.captureTime" => {
            let time = app.session.active().and_then(|id| app.session.catalog.photo(id)).map(|p| p.date().replace('T', " ")).unwrap_or_default();
            let mode = p.get("mode").and_then(Value::as_str).unwrap_or("set").to_string();
            app.ui.dialog =
                Some(Dialog::CaptureTime { mode, time: time.get(..19).unwrap_or(&time).to_string(), days: 0, hours: 0, minutes: 0, zone: 0.0 });
            Ok(Value::Null)
        }
        "dialog.labelNames" => {
            let names =
                lightcraft_catalog::ColorLabel::ALL.iter().map(|l| app.session.catalog.custom_label_name(*l).unwrap_or("").to_string()).collect();
            app.ui.dialog = Some(Dialog::LabelNames { names, save_as: String::new() });
            Ok(Value::Null)
        }
        "dialog.rename" => {
            let template = p.get("template").and_then(Value::as_str).unwrap_or("{name}").to_string();
            app.ui.dialog = Some(Dialog::Rename { template, start: p.get("start").and_then(Value::as_u64).unwrap_or(1) as u32 });
            Ok(Value::Null)
        }
        "dialog.createPreset" => {
            app.ui.dialog = Some(Dialog::create_preset());
            Ok(Value::Null)
        }
        "dialog.syncSettings" => {
            let groups =
                app.session.copy_groups.iter().filter_map(|g| serde_json::to_value(g).ok().and_then(|v| v.as_str().map(str::to_string))).collect();
            app.ui.dialog = Some(Dialog::SyncSettings { groups });
            Ok(Value::Null)
        }
        "dialog.pasteSettings" => {
            let groups =
                app.session.copy_groups.iter().filter_map(|g| serde_json::to_value(g).ok().and_then(|v| v.as_str().map(str::to_string))).collect();
            app.ui.dialog = Some(Dialog::PasteSettings { groups });
            Ok(Value::Null)
        }
        "view.focusSearch" => {
            // the search field lives in the top bar of the library and detail views alike
            app.ui.focus_search = true;
            Ok(Value::Null)
        }
        "dialog.copySettings" => {
            let groups =
                app.session.copy_groups.iter().filter_map(|g| serde_json::to_value(g).ok().and_then(|v| v.as_str().map(str::to_string))).collect();
            app.ui.dialog = Some(Dialog::CopySettings { groups });
            Ok(Value::Null)
        }
        "dialog.smartSort" => {
            crate::panels::smart_sort::open(app, p["selectedOnly"] == true);
            Ok(Value::Null)
        }
        "dialog.proofSheet" => {
            app.ui.dialog =
                Some(Dialog::ProofSheet { opts: Default::default(), folder: crate::control::default_export_dir(), name: "Proof Sheet.pdf".into() });
            Ok(Value::Null)
        }
        "dialog.export" => {
            let prev = app.session.last_export.clone().unwrap_or_default();
            let dir = prev.get("dir").and_then(Value::as_str).map(str::to_string).unwrap_or_else(crate::control::default_export_dir);
            let mut dlg = crate::panels::export_dialog::new_dialog(dir);
            crate::panels::export_dialog::apply_export_params(&mut dlg, &prev, false);
            app.ui.dialog = Some(dlg);
            Ok(Value::Null)
        }
        "dialog.saveOverOriginal" => open_save_over(app, &ctx),
        "merge.hdrLast" => crate::merge::start_last(app, "merge.hdr"),
        "merge.panoramaLast" => crate::merge::start_last(app, "merge.panorama"),
        "merge.hdrPanoramaLast" => crate::merge::start_last(app, "merge.hdrPanorama"),
        "dialog.mergePixelShift" => crate::merge::open(app, "merge.pixelShift"),
        "dialog.mergeHdr" => crate::merge::open(app, "merge.hdr"),
        "dialog.mergePanorama" => crate::merge::open(app, "merge.panorama"),
        "dialog.mergeHdrPanorama" => crate::merge::open(app, "merge.hdrPanorama"),
        "app.about" => {
            app.ui.dialog = Some(Dialog::About);
            Ok(Value::Null)
        }
        "photo.editInExternal" => {
            let editor = p.get("app").and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| app.ui.settings.external_editor.clone());
            // Hosted with no other editor named: the host's own editor opens the photo itself,
            // linked to Develop, instead of a baked TIFF copy.
            let own_editor = editor.trim().is_empty() || editor.trim().eq_ignore_ascii_case("local image");
            if let Some(id) = app.session.active().filter(|_| app.hosted_menus && own_editor) {
                app.host_composite_open = Some(id);
                return Some(Ok(Value::Null));
            }
            // The copy is rendered from the photo, not from what the Library shows of Compositing.
            let unsaved = app.session.active().is_some_and(|id| app.host_composites.contains_key(&id));
            // render an edit copy (stacked on the original), then open it in the editor
            let mut params = p.clone();
            if !params.is_object() {
                params = json!({});
            }
            let r = match app.session.execute("photo.editExternal", &params) {
                Ok(r) => r,
                Err(e) => return Some(Err(e.to_string())),
            };
            let path = r["path"].as_str().unwrap_or_default().to_string();
            if let Some(id) = r["id"].as_u64() {
                app.ui.external_edits.push(id);
            }
            if let Some(f) = app.services.open_with.as_mut()
                && let Err(e) = f(&path, &editor)
            {
                app.toast(&ctx, li_i18n::tr_format!("Couldn't open the editor: {e}", e = e));
            }
            let name = std::path::Path::new(&path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            if unsaved {
                app.toast(
                    &ctx,
                    li_i18n::tr_format!(
                        "{name} opened for editing without the photo's unsaved Compositing work; it is stacked with the original",
                        name = name
                    ),
                );
            } else {
                app.toast(&ctx, li_i18n::tr_format!("{name} opened for editing; it is stacked with the original", name = name));
            }
            Ok(r)
        }
        "dialog.cull" => {
            app.ui.dialog = Some(Dialog::Cull { reject_below: 0.0, pick_best: true });
            Ok(Value::Null)
        }
        "app.checkUpdates" => {
            app.open_shared_updates = true;
            Ok(Value::Null)
        }
        "app.whatsNew" => {
            app.ui.dialog = Some(Dialog::WhatsNew);
            Ok(json!({"text": crate::panels::dialogs::WHATS_NEW}))
        }
        "app.systemInfo" => {
            let info = app.session.execute("library.info", &json!({})).unwrap_or_default();
            let gpu = (lightcraft_engine::gpu::ready() && lightcraft_engine::gpu::available()).then(lightcraft_engine::gpu::adapter_name).flatten();
            let mb = |b: u64| format!("{:.0} MB", b as f64 / (1u64 << 20) as f64);
            let mut rows = vec![
                ("Version".to_string(), env!("CARGO_PKG_VERSION").to_string()),
                ("System".to_string(), format!("{} ({})", std::env::consts::OS, std::env::consts::ARCH)),
                ("CPU threads".to_string(), std::thread::available_parallelism().map(|n| n.get().to_string()).unwrap_or_else(|_| "?".into())),
                (
                    "GPU".to_string(),
                    gpu.unwrap_or_else(|| match lightcraft_engine::gpu::unavailable_reason() {
                        Some(why) => li_i18n::tr_format!("none (CPU rendering): {why}", why = why),
                        None => "none (CPU rendering)".into(),
                    }),
                ),
                ("GPU rendering".to_string(), if app.ui.settings.gpu { "on".into() } else { "off".into() }),
                ("Memory budget".to_string(), mb(lightcraft_engine::memory::default_budget() as u64)),
                ("Preview size".to_string(), format!("{} px", app.ui.settings.preview_edge)),
                ("Photos".to_string(), info["photos"].to_string()),
                ("Collections".to_string(), info["albums"].to_string()),
            ];
            if let Some(dir) = info["dir"].as_str().or(info["path"].as_str()) {
                rows.push(("Library".into(), dir.to_string()));
            }
            rows.push(("Frame time".into(), format!("{:.1} ms ({:.0} fps)", app.perf.frame_ms, app.perf.fps)));
            rows.push((
                "Frame update".into(),
                format!("{:.1} ms (logic {:.1} ms; slowest {:.0} ms)", app.perf.update_ms, app.perf.logic_ms, app.perf.max_update_ms),
            ));
            rows.push(("Last loupe render".into(), format!("{:.0} ms", app.renderer.last_main_ms)));
            if let Some(f) = lightcraft_engine::gpu::last_fallback() {
                rows.push(("Last GPU fallback".into(), f));
            }
            let r = json!(rows.iter().map(|(k, v)| json!({"label": k, "value": v})).collect::<Vec<_>>());
            if p.get("open").and_then(Value::as_bool).unwrap_or(true) {
                app.ui.dialog = Some(Dialog::SystemInfo { rows });
            }
            Ok(r)
        }
        "app.shortcuts" => {
            if app.shared_shortcuts {
                app.open_shared_shortcuts = true;
                // Ownership starts with the request, even when raised mid-paint by More.
                app.host_modal = true;
            } else {
                app.ui.dialog = Some(Dialog::Shortcuts);
            }
            Ok(Value::Null)
        }
        "library.browse" if !cfg!(target_arch = "wasm32") => {
            // listed and read in the background (see `import::browse`)
            let path = p.get("path").and_then(Value::as_str)?;
            crate::import::browse(app, path, p.get("subfolders").and_then(Value::as_bool))
        }
        "file.addPhotos" => {
            let paths: Vec<String> = match p.get("paths").and_then(Value::as_array) {
                Some(a) => a.iter().filter_map(Value::as_str).map(str::to_string).collect(),
                None => return Some(ask_paths(app, FileDialogRequest::Photos, id, p, "paths")),
            };
            if paths.is_empty() {
                return Some(Ok(Value::Null));
            }
            // review first: the import dialog lists what was found
            crate::import::open(app, paths)
        }
        "app.quit" => {
            app.ui.quit = true;
            Ok(Value::Null)
        }
        "dialog.saveMetadataPreset" => {
            // from the active photo's copyright, creator and place
            crate::panels::dialogs::prompt(app, "Save Metadata Preset", "Preset name", "", "metadata.savePreset", json!({}), "name");
            Ok(Value::Null)
        }
        // the selection is decoded by a background task, then committed as one step
        "develop.auto" => crate::auto_settings::command(app, p),
        "file.findMissing" => {
            let Some(folder) = p.get("folder").and_then(Value::as_str).map(str::to_string) else {
                return Some(ask_paths(app, FileDialogRequest::folder("Choose Search Folder"), id, p, "folder"));
            };
            // the search (checking every photo's file, walking the folder) runs on a worker thread;
            // the relinking happens back here, as one undo step
            const LABEL: &str = "Find Missing Photos";
            if app.tasks.is_running(LABEL) {
                return Some(Err("Find Missing Photos is already searching".into()));
            }
            let candidates = lightcraft_engine::cmd::missing::find_candidates(&app.session.catalog);
            let work = move || lightcraft_engine::cmd::missing::plan_find_missing(&candidates, &folder);
            let done = |app: &mut LightcraftApp, ctx: &egui::Context, plan: Result<lightcraft_engine::cmd::missing::FindPlan, String>| {
                // relinked under the session as it is now: photos relinked meanwhile and files
                // now in use are skipped
                let r = plan.and_then(|plan| app.run("library.findMissing", plan.to_json()));
                match r {
                    Ok(v) => {
                        let n = v["found"].as_array().map_or(0, Vec::len);
                        let left = v["missing"].as_u64().unwrap_or(0);
                        let unsure = v["ambiguous"].as_array().map_or(0, Vec::len);
                        let unsure = if unsure > 0 {
                            li_i18n::tr_format!(" ({unsure} with several look-alike files: use Locate)", unsure = unsure)
                        } else {
                            String::new()
                        };
                        app.toast(
                            ctx,
                            li_i18n::tr_format!(
                                "Found {n} missing photo{}; {left} still missing{unsure}",
                                if n == 1 { "" } else { "s" },
                                n = n,
                                left = left,
                                unsure = unsure
                            ),
                        );
                        app.ui.last_find_missing = Some(v);
                    }
                    Err(e) => app.toast(ctx, e),
                }
            };
            app.ui.last_find_missing = None;
            if let Err(e) = crate::tasks::spawn(app, LABEL, work, done) {
                return Some(Err(e));
            }
            if p.get("wait").and_then(Value::as_bool).unwrap_or(false) {
                let ctx = app.tasks.repaint.clone().unwrap_or_default();
                crate::tasks::wait(app, &ctx, std::time::Duration::from_secs(600));
                return Some(Ok(app.ui.last_find_missing.clone().unwrap_or(Value::Null)));
            }
            Ok(json!({"background": true}))
        }
        "photo.tagFromTracklog" => {
            // a GPX file → GPS for the selected photos by capture time (one undo step)
            let Some(path) = p.get("path").and_then(Value::as_str).map(str::to_string) else {
                return Some(ask_paths(app, FileDialogRequest::Tracklog, id, p, "path"));
            };
            let mut params = p.as_object().cloned().unwrap_or_default();
            params.insert("path".into(), json!(path));
            let ask_zone = !params.contains_key("offset");
            let params = Value::Object(params);
            if ask_zone {
                // GPX times are UTC, camera clocks are local: ask for the camera's zone, then come back here
                crate::panels::dialogs::prompt(
                    app,
                    "Auto-Tag from Tracklog",
                    "Camera time zone, e.g. -07:00 (empty: UTC)",
                    "",
                    "photo.tagFromTracklog",
                    params,
                    "offset",
                );
                return Some(Ok(Value::Null));
            }
            let r = app.run("photo.autoTagTracklog", params);
            if let Ok(v) = &r {
                let n = v["tagged"].as_u64().unwrap_or(0);
                let sk = &v["skipped"];
                let mut msg = li_i18n::tr_format!("Tagged {n} photo{} from the tracklog", if n == 1 { "" } else { "s" }, n = n);
                let outside = sk["outside"].as_u64().unwrap_or(0);
                if outside > 0 {
                    msg += &li_i18n::tr_format!("; {outside} outside its time range", outside = outside);
                }
                let kept = sk["hasGps"].as_u64().unwrap_or(0);
                if kept > 0 {
                    msg += &li_i18n::tr_format!("; {kept} already had a location", kept = kept);
                }
                app.toast(&ctx, msg);
            }
            r
        }
        "photo.locate" => {
            let Some(id) = app.session.active() else { return Some(Err("no photo selected".into())) };
            match p.get("path").and_then(Value::as_str) {
                Some(path) => app.run("photo.relink", json!({"id": id.0, "path": path})),
                // relinks the photo it was asked for, whichever is active once the user has chosen
                None => app.ask_file(FileDialogRequest::Photos, move |app, answer| match answer.into_path() {
                    Some(path) => app.run("photo.relink", json!({"id": id.0, "path": path})),
                    None => Ok(Value::Null),
                }),
            }
        }
        "file.addFromDevice" => {
            // a camera / card: review its DCIM folder, copying into the library by default
            let path = match p.get("path").and_then(Value::as_str) {
                Some(x) => x.to_string(),
                None => match lightcraft_engine::devices::devices_now().into_iter().next() {
                    Some(d) => d.path,
                    None => return Some(Err("no camera or memory card found".into())),
                },
            };
            let r = crate::import::open(app, vec![path]);
            // only the scan just started (an error means another scan is running)
            if r.is_ok()
                && let Some(t) = &mut app.scan
            {
                t.copy = true;
            }
            r
        }
        "file.addFolder" => {
            // a folder (searched recursively) into the import review
            match p.get("path").and_then(Value::as_str) {
                Some(path) => crate::import::open(app, vec![path.to_string()]),
                None => ask_paths(app, FileDialogRequest::folder("Choose Import Source"), id, p, "path"),
            }
        }
        "file.importPresets" => {
            let paths: Vec<String> = match p.get("paths").and_then(Value::as_array) {
                Some(a) => a.iter().filter_map(Value::as_str).map(str::to_string).collect(),
                None if app.services.file_dialog.is_none() => return Some(Err(NO_FILE_DIALOG.into())),
                None => return Some(ask_paths(app, FileDialogRequest::Presets, id, p, "paths")),
            };
            if paths.is_empty() {
                return Some(Ok(Value::Null));
            }
            // LUTs (and those inside zips / folders) become profiles
            let lut_paths: Vec<&String> = paths
                .iter()
                .filter(|p| {
                    let l = p.to_ascii_lowercase();
                    crate::is_lut_file(p) || l.ends_with(".zip") || std::path::Path::new(p.as_str()).is_dir()
                })
                .collect();
            let profiles = if lut_paths.is_empty() {
                0
            } else {
                app.session
                    .execute("profile.import", &json!({"paths": lut_paths}))
                    .ok()
                    .and_then(|v| v["imported"].as_array().map(Vec::len))
                    .unwrap_or(0)
            };
            let preset_paths: Vec<&String> = paths.iter().filter(|p| !crate::is_lut_file(p)).collect();
            let r = if preset_paths.is_empty() {
                Ok(json!({"imported": [], "failed": [], "skipped": 0}))
            } else {
                app.session.execute("preset.import", &json!({"paths": preset_paths})).map_err(|e| e.to_string())
            };
            if profiles > 0 {
                app.toast(
                    &ctx,
                    li_i18n::tr_format!(
                        "Imported {profiles} profile{} (Profile browser ▸ their groups)",
                        if profiles == 1 { "" } else { "s" },
                        profiles = profiles
                    ),
                );
            }
            if let Ok(v) = &r {
                let n = v["imported"].as_array().map_or(0, Vec::len);
                let failed = v["failed"].as_array().map_or(0, Vec::len);
                let mut msg = match (n, failed) {
                    (0, 0) => "No new presets".to_string(),
                    (n, 0) => li_i18n::tr_format!("Imported {n} preset{}", if n == 1 { "" } else { "s" }, n = n),
                    (n, f) => li_i18n::tr_format!(
                        "Imported {n} preset{}, {f} file{} not readable",
                        if n == 1 { "" } else { "s" },
                        if f == 1 { "" } else { "s" },
                        f = f,
                        n = n
                    ),
                };
                // settings with no counterpart here (the other editor's profiles, masks…)
                let mut skipped: Vec<&str> = v["imported"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .flat_map(|i| i["unmapped"].as_array().into_iter().flatten())
                    .filter_map(Value::as_str)
                    .collect();
                skipped.sort_unstable();
                skipped.dedup();
                if !skipped.is_empty() {
                    let names: Vec<&str> = skipped.iter().take(3).copied().collect();
                    msg += &format!(" — not carried over: {}{}", names.join(", "), if skipped.len() > 3 { "…" } else { "" });
                }
                app.toast(&ctx, msg);
                if n > 0 {
                    app.ui.presets = true;
                }
            }
            return Some(r);
        }
        "file.exportPresets" => {
            let group = p.get("group").and_then(Value::as_str).map(str::to_string);
            let Some(path) = p.get("path").and_then(Value::as_str) else {
                if app.services.file_dialog.is_none() {
                    return Some(Err(NO_FILE_DIALOG.into()));
                }
                let name = format!("{}.lcpreset", group.as_deref().unwrap_or("Local Image Presets"));
                return Some(ask_paths(app, FileDialogRequest::SavePreset { name }, id, p, "path"));
            };
            let mut params = json!({"path": path});
            if let Some(g) = group {
                params["group"] = json!(g);
            }
            if let Some(ids) = p.get("ids") {
                params["ids"] = ids.clone();
            }
            let r = app.session.execute("preset.export", &params).map_err(|e| e.to_string());
            if let Ok(v) = &r {
                app.toast(&ctx, li_i18n::tr_format!("Exported {} preset{}", v["count"], if v["count"] == 1 { "" } else { "s" }));
            }
            return Some(r);
        }
        "file.importCurvePresets" => {
            let paths: Vec<String> = match p.get("paths").and_then(Value::as_array) {
                Some(a) => a.iter().filter_map(Value::as_str).map(str::to_string).collect(),
                None if app.services.file_dialog.is_none() => return Some(Err(NO_FILE_DIALOG.into())),
                None => return Some(ask_paths(app, FileDialogRequest::CurvePresets, id, p, "paths")),
            };
            if paths.is_empty() {
                return Some(Ok(Value::Null));
            }
            let r = app.session.execute("curve.importPresets", &json!({"paths": paths})).map_err(|e| e.to_string());
            if let Ok(v) = &r {
                let n = v["imported"].as_array().map_or(0, Vec::len);
                let failed = v["failed"].as_array().map_or(0, Vec::len);
                let mut msg = li_i18n::tr_format!("Imported {n} point curve preset{}", if n == 1 { "" } else { "s" }, n = n);
                if failed > 0 {
                    msg += &li_i18n::tr_format!(", {failed} file{} not readable", if failed == 1 { "" } else { "s" }, failed = failed);
                }
                app.toast(&ctx, msg);
            }
            return Some(r);
        }
        "file.exportCurvePresets" => {
            let Some(path) = p.get("path").and_then(Value::as_str) else {
                if app.services.file_dialog.is_none() {
                    return Some(Err(NO_FILE_DIALOG.into()));
                }
                let request = FileDialogRequest::SaveCurvePresets { name: "Point Curves.lccurve".into() };
                return Some(ask_paths(app, request, id, p, "path"));
            };
            let mut params = json!({"path": path});
            if let Some(n) = p.get("names") {
                params["names"] = n.clone();
            }
            let r = app.session.execute("curve.exportPresets", &params).map_err(|e| e.to_string());
            if let Ok(v) = &r {
                app.toast(&ctx, li_i18n::tr_format!("Exported {} point curve preset{}", v["count"], if v["count"] == 1 { "" } else { "s" }));
            }
            return Some(r);
        }
        "app.export" => {
            // File → Export with Preset uses the same Ask choice as the dialog. Explicit
            // control-channel destinations/selections are handled directly by export_active.
            if p.get("preset").is_some() && p.get("ids").is_none() && p.get("path").is_none() && p.get("dir").is_none() {
                let params = match app.session.export_params(p) {
                    Ok(params) => params,
                    Err(e) => return Some(Err(e)),
                };
                let dir = params
                    .get("dir")
                    .and_then(Value::as_str)
                    .or_else(|| app.session.last_export.as_ref().and_then(|p| p.get("dir")).and_then(Value::as_str))
                    .map(str::to_string)
                    .unwrap_or_else(crate::control::default_export_dir);
                let mut dlg = crate::panels::export_dialog::new_dialog(dir);
                crate::panels::export_dialog::apply_export_params(&mut dlg, &params, true);
                if !crate::panels::export_dialog::ready_to_export(app, &mut dlg) {
                    app.ui.dialog = Some(dlg);
                    return Some(Ok(json!({"needsConflictChoice": true})));
                }
            }
            crate::control::export_active(app, p)
        }
        "app.showInFinder" => show_in_finder(app),
        "app.website" | "app.github" | "app.artcraft" | "app.help" | "app.feedback" => {
            let url = crate::links::url_of(id).unwrap_or(crate::links::WEBSITE);
            crate::links::open(app, url)
        }
        "app.exportPrevious" => match app.session.last_export.clone() {
            Some(prev) => {
                let dir = prev.get("dir").and_then(Value::as_str).map(str::to_string).unwrap_or_else(crate::control::default_export_dir);
                let mut dlg = crate::panels::export_dialog::new_dialog(dir);
                crate::panels::export_dialog::apply_export_params(&mut dlg, &prev, true);
                if !crate::panels::export_dialog::ready_to_export(app, &mut dlg) {
                    app.ui.dialog = Some(dlg);
                    Ok(json!({"needsConflictChoice": true}))
                } else {
                    crate::control::export_active(app, &prev)
                }
            }
            None => Err("nothing exported yet — use Export…".into()),
        },
        _ => return None,
    };
    Some(r)
}

const NO_FILE_DIALOG: &str = "no file dialog on this platform";

/// Asks with `request` and, once the user has chosen, runs the command `id` again with `p` and
/// the choice as `key`: every chosen path for "paths", the first one otherwise.
fn ask_paths(app: &mut LightcraftApp, request: FileDialogRequest, id: &str, p: &Value, key: &'static str) -> Result<Value, String> {
    let id = id.to_owned();
    let mut params = p.as_object().cloned().unwrap_or_default();
    app.ask_file(request, move |app, answer| {
        let chosen = match key {
            "paths" => json!(answer.into_paths()),
            _ => match answer.into_path() {
                Some(path) => json!(path),
                None => return Ok(Value::Null),
            },
        };
        params.insert(key.into(), chosen);
        app.run(&id, Value::Object(params))
    })
}

pub fn ui_enabled(app: &LightcraftApp, id: &str) -> bool {
    match id {
        "view.back" => can_go_back(app),
        "file.addPhotos" => app.services.file_dialog.is_some(),
        s if s.starts_with("panel.") || s.starts_with("tool.") || s.starts_with("section.") => app.session.active().is_some() || s == "panel.close",
        "dialog.proofSheet"
        | "app.export"
        | "dialog.export"
        | "dialog.createPreset"
        | "dialog.rename"
        | "dialog.captureTime"
        | "dialog.copySettings" => app.session.active().is_some(),
        "dialog.saveOverOriginal" => app.session.active().and_then(|id| app.session.catalog.photo(id)).is_some_and(|p| {
            matches!(p.source, lightcraft_engine::catalog::Source::File { .. })
                && p.copy_of.is_none()
                && p.kind != lightcraft_engine::catalog::MediaKind::Video
        }),
        "photo.tagFromTracklog" => app.session.active().is_some() && app.services.file_dialog.is_some(),
        "app.exportPrevious" => app.session.active().is_some() && app.session.last_export.is_some(),
        "dialog.syncSettings" => app.session.active().is_some() && app.session.selection.ids.len() > 1,
        "dialog.pasteSettings" => app.session.active().is_some() && app.session.clipboard.is_some(),
        "app.showInFinder" => {
            app.services.reveal.is_some()
                && app
                    .session
                    .active()
                    .and_then(|id| app.session.catalog.photo(id))
                    .is_some_and(|p| matches!(p.source, lightcraft_engine::catalog::Source::File { .. }))
        }
        "file.exportPresets" => app.session.presets.iter().any(|p| !p.builtin),
        "file.exportCurvePresets" => !app.session.curve_presets.is_empty(),
        "view.compare" => app.session.catalog.len() > 1,
        "view.fullScreenPreview" | "view.infoOverlay" | "view.navigator" => app.session.active().is_some() || app.ui.fullscreen,
        "app.openLibrary" | "file.addFolder" => app.services.has_folder_picker(),
        "file.backupLibrary" => app.services.backup_library.is_some(),
        "file.restoreLibrary" => app.services.restore_library.is_some(),
        "compare.swap" | "compare.makeSelect" => app.ui.view == ViewMode::Compare,
        "dialog.mergePixelShift" => matches!(app.session.selected().len(), 1 | 4 | 16) && app.merge.final_task.is_none(),
        s if s.starts_with("dialog.merge") || (s.starts_with("merge.") && s.ends_with("Last")) => {
            app.session.selected().len() >= 2 && app.merge.final_task.is_none()
        }
        _ => true,
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct MenuEntry {
    pub id: String,
    pub label: String,
    pub menu: Vec<String>,
    pub shortcut: Option<String>,
    pub enabled: bool,
}

/// Lightroom Classic names for legacy engine action labels (never catalog names or IDs).
pub fn action_label(label: &str) -> String {
    label.replace("Albums", "Collections").replace("Album", "Collection").replace("albums", "collections").replace("album", "collection")
}

/// The flattened menu model (UI commands + engine commands with menu paths).
pub fn menu_entries(app: &LightcraftApp) -> Vec<MenuEntry> {
    menu_entries_with_bindings(app, &crate::shortcuts::catalog::effective(app))
}

pub(crate) fn menu_entries_with_bindings(app: &LightcraftApp, bindings: &[(crate::shortcuts::catalog::Binding, String)]) -> Vec<MenuEntry> {
    let effective: std::collections::BTreeMap<_, _> =
        bindings.iter().filter(|(b, _)| b.params.is_none()).map(|(b, key)| (b.command.as_str(), key.clone())).collect();
    let mut v: Vec<MenuEntry> = ui_commands()
        .filter(|c| !c.3.is_empty())
        .map(|(id, label, _sc, m)| MenuEntry {
            id: id.to_string(),
            label: label.to_string(),
            menu: m.split('>').map(str::to_string).collect(),
            shortcut: effective.get(*id).cloned(),
            enabled: ui_enabled(app, id),
        })
        .collect();
    for c in app.session.commands() {
        if !c.menu.is_empty() {
            v.push(MenuEntry {
                id: c.id.into(),
                label: action_label(c.label),
                menu: c.menu.iter().map(|s| s.to_string()).collect(),
                shortcut: effective.get(c.id).cloned(),
                enabled: crate::panels::smart_sort::review_history_enabled(app, c.id).unwrap_or(c.enabled),
            });
        }
    }
    v
}

/// Ask for every UI deletion, capturing targets so a later selection cannot retarget it.
pub fn confirm_delete(app: &mut LightcraftApp) -> bool {
    let ids: Vec<_> = app.session.selected().into_iter().map(|id| id.0).collect();
    if ids.is_empty() {
        return false;
    }
    app.ui.dialog = Some(Dialog::ConfirmDelete { count: ids.len(), ids, disk: false });
    true
}

pub fn can_delete_from_disk(app: &LightcraftApp, ids: &[u64]) -> bool {
    app.services.trash_file.is_some()
        && !ids.is_empty()
        && ids.iter().all(|id| {
            app.session.catalog.photo(lightcraft_catalog::PhotoId(*id)).is_some_and(|p| {
                p.copy_of.is_none()
                    && matches!(p.source, lightcraft_catalog::Source::File { .. })
                    && !app
                        .session
                        .catalog
                        .photos()
                        .any(|copy| copy.id != p.id && (copy.source == p.source || (copy.copy_of == Some(p.id) && !ids.contains(&copy.id.0))))
            })
        })
}

/// Remove catalogue records only after the file was successfully moved to Trash. Failed files
/// stay in the catalogue; virtual copies and files shared with unselected copies are protected.
pub fn remove_photos(app: &mut LightcraftApp, ids: &[u64], disk: bool) -> Result<Value, String> {
    if disk && !can_delete_from_disk(app, ids) {
        return Err(li_i18n::library::t("Delete from Disk is unavailable for these photos.").into());
    }
    app.session.end_interaction().map_err(|e| e.to_string())?;
    let mut removed = Vec::new();
    let mut failure = None;
    for id in ids {
        let id = lightcraft_catalog::PhotoId(*id);
        let Some(photo) = app.session.catalog.photo(id) else { continue };
        if disk
            && let lightcraft_catalog::Source::File { path } = &photo.source
            && let Err(e) = app.services.trash_file.as_mut().ok_or("no Trash service")?(path)
        {
            failure = Some(e);
            break;
        }
        removed.push(id);
    }
    if !removed.is_empty() {
        app.session
            .execute_fn("photo.deletePermanently", |s| {
                // one op list for all of them: shared albums and stacks are updated once
                let op = s.catalog.delete_photos_permanently_ops(&removed);
                s.commit("Remove from Library", op)?;
                s.selection.ids.retain(|id| !removed.contains(id));
                if s.selection.active.is_some_and(|id| removed.contains(&id)) {
                    s.selection.active = s.selection.ids.first().copied();
                }
                Ok(json!({}))
            })
            .map_err(|e| e.to_string())?;
    }
    if let Some(e) = failure {
        return Err(e);
    }
    Ok(json!({"removed": removed.len()}))
}

/// The active photo is a raw or DNG (Save Over Original writes a JPEG beside it instead).
pub fn active_is_raw(app: &LightcraftApp) -> bool {
    app.session
        .active()
        .and_then(|id| app.session.catalog.photo(id))
        .is_some_and(|p| p.kind == lightcraft_engine::catalog::MediaKind::Raw || p.format.eq_ignore_ascii_case("DNG"))
}

/// File ▸ Save Over Original…: show what will happen and ask (Cancel / Save Copy Beside /
/// Overwrite), unless "Don't ask again" was chosen before.
fn open_save_over(app: &mut LightcraftApp, ctx: &egui::Context) -> Result<Value, String> {
    let plan = app.session.execute("photo.saveOverOriginalPlan", &json!({})).map_err(|e| e.to_string())?;
    if app.ui.settings.confirm_save_over {
        app.ui.dialog = Some(Dialog::SaveOverOriginal { plan, dont_ask: false, beside: false });
        return Ok(Value::Null);
    }
    run_save_over(app, ctx, &plan, false)
}

/// Run Save Over Original for the photo of `plan` (`beside`: Save Copy Beside), with a toast.
pub fn run_save_over(app: &mut LightcraftApp, ctx: &egui::Context, plan: &Value, beside: bool) -> Result<Value, String> {
    let r = app.run("photo.saveOverOriginal", json!({"id": plan["id"], "confirm": true, "beside": beside}))?;
    let name =
        |p: &Value| std::path::Path::new(p.as_str().unwrap_or_default()).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let msg = if r["mode"] == "overwrite" {
        format!(
            "{} {} · {} {}",
            li_i18n::library::t("Saved over"),
            name(&r["path"]),
            li_i18n::library::t("original backed up to"),
            r["backup"].as_str().unwrap_or_default()
        )
    } else {
        format!("{} {}", li_i18n::library::t("Saved"), name(&r["path"]))
    };
    app.ui.toast = Some((msg, ctx.input(|i| i.time).max(app.last_time) + 6.0));
    ctx.request_repaint();
    Ok(r)
}

/// Reveal the active photo's original in the system file manager.
fn show_in_finder(app: &mut LightcraftApp) -> Result<Value, String> {
    let id = app.session.active().ok_or("no photo selected")?;
    let path = match app.session.catalog.photo(id).map(|p| p.source.clone()) {
        Some(lightcraft_engine::catalog::Source::File { path }) => path,
        _ => return Err("this photo has no file (demo scene)".into()),
    };
    let reveal = app.services.reveal.as_mut().ok_or("not available here")?;
    reveal(&path)?;
    Ok(json!({"path": path}))
}

#[cfg(test)]
mod bugfix_save_tests {
    use super::*;
    use lightcraft_catalog::{Op, Photo, PhotoId, Source};
    use std::sync::{Arc, Mutex};

    #[test]
    fn bugfix_save_u006_delete_always_prompts_captures_targets_and_has_three_choices() {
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
    fn bugfix_save_u006_disk_failure_keeps_record_and_success_removes_it() {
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
    fn bugfix_save_u006_multiple_removals_keep_album_membership_consistent_and_shared_files_safe() {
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

    /// A menu command's toast is timed by the app's clock, so it still shows after the app has
    /// run for longer than the toast lasts.
    #[test]
    fn menu_command_toasts_show_after_a_while() {
        let dir = std::env::temp_dir().join(format!("lc-menu-toast-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let gpx = dir.join("walk.gpx");
        std::fs::write(
            &gpx,
            r#"<?xml version="1.0"?><gpx version="1.1" creator="test" xmlns="http://www.topografix.com/GPX/1/1"><trk><trkseg><trkpt lat="46.0" lon="7.0"><time>2026-05-01T10:00:00Z</time></trkpt></trkseg></trk></gpx>"#,
        )
        .unwrap();
        let services = crate::Services { png: None, ..Default::default() };
        let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), services);
        let mut h = crate::headless::Headless::new(app, [1000.0, 700.0], 1.0);
        for _ in 0..600 {
            h.step();
        }
        let timeout = std::time::Duration::from_secs(10);
        let tracklog = json!({"path": gpx.to_string_lossy(), "offset": 0});
        for (command, params, prefix) in [("view.autoAdvance", json!({}), "Auto Advance"), ("photo.tagFromTracklog", tracklog, "Tagged")] {
            let r = h.request("engine.execute", json!({"command": command, "params": params}), timeout);
            assert_eq!(r["ok"], true, "{command}: {r}");
            h.step();
            h.step();
            assert!(h.app.ui.toast.as_ref().is_some_and(|t| t.0.starts_with(prefix)), "{command}: {:?}", h.app.ui.toast);
        }
        let _ = std::fs::remove_dir_all(&dir);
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
}

#[cfg(test)]
#[path = "library_ux_tests.rs"]
mod library_ux_tests;
