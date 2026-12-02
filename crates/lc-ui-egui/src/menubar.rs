//! The menu bar model: File, Edit, View, Photo, Window, Help, generated from the command registry
//! (engine commands with menu paths + [`crate::menus::ui_commands`]) with live labels, shortcuts,
//! enabled and checked state.
//!
//! One model drives every menu surface: the native macOS menu bar (built by the desktop host), the
//! in-window menu bar (web, Windows, Linux — [`show_in_window`]) and the control channel
//! (`ui.menu.tree`). Items are a command id plus parameters, run through [`run_item`] so they
//! behave exactly like their keyboard shortcuts.

use serde_json::{Value, json};

use crate::LightcraftApp;
use crate::menus::MenuEntry;
use crate::state::{RightPanel, ViewMode};

use li_commands::menu::CommandMenuNode;

/// User-defined names in parameterized menus are data, not message keys.
pub fn display_item_label<'a>(id: &str, params: &Value, label: &'a str) -> &'a str {
    if matches!(id, "metadata.applyPreset" | "album.addPhotos" | "label.applySet") || (id == "app.export" && params.get("preset").is_some()) {
        label
    } else {
        li_i18n::library::t(label)
    }
}

/// Top-level menus in order (the macOS app menu is added by the host).
pub const MENUS: &[&str] = &["File", "Edit", "View", "Photo", "Window", "Help"];

/// Order and grouping per menu: command ids, `---` separators and `@Submenu` placeholders.
/// Entries with a menu path that aren't listed are appended at the end of their menu, before any
/// [`LAST`] item.
const LAYOUT: &[(&str, &[&str])] = &[
    (
        "File",
        &[
            "file.addPhotos",
            "file.addFolder",
            "@Import from Device",
            "---",
            "app.openLibrary",
            "file.backupLibrary",
            "file.restoreLibrary",
            "---",
            "dialog.newAlbum",
            "dialog.newFolder",
            "dialog.smartAlbum",
            "dialog.newSmartAlbum",
            "---",
            "file.importPresets",
            "file.exportPresets",
            "---",
            "dialog.export",
            "dialog.smartSort",
            "app.exportPrevious",
            "@Export with Preset",
            "dialog.saveOverOriginal",
            "---",
            "file.findMissing",
            "library.compact",
            "library.verifyOptimize",
            "library.backupNow",
            "library.toggleAutoWriteXmp",
            "@Previews",
            "---",
            "app.quit",
        ],
    ),
    (
        "Edit",
        &[
            "edit.undo",
            "edit.redo",
            "---",
            "develop.copy",
            "dialog.copySettings",
            "develop.paste",
            "dialog.pasteSettings",
            "dialog.syncSettings",
            "develop.autoSync",
            "---",
            "library.selectAll",
            "library.selectNone",
            "@Select by",
            "---",
            "view.focusSearch",
            "---",
            "app.settings",
        ],
    ),
    (
        "View",
        &[
            "view.photoGrid",
            "view.squareGrid",
            "@Grid Info",
            "view.detail",
            "view.develop",
            "view.lightsOut",
            "view.compare",
            "view.survey",
            "view.people",
            "---",
            "view.leftPanel",
            "view.photoCounts",
            "view.faceBoxes",
            "view.filmstrip",
            "view.histogram",
            "view.vectorscope",
            "view.navigator",
            "view.infoOverlay",
            "---",
            "view.fullScreenPreview",
            "view.enterFullScreen",
            "---",
            "view.showOriginal",
            "view.beforeAfter",
            "view.beforeAfterSplit",
            "@Before/After Settings",
            "---",
            "view.zoomIn",
            "view.zoomOut",
            "view.zoomToggle",
            "view.zoomFit",
            "view.zoom100",
            "---",
            "view.clipping",
            "view.softProof",
            "view.maskOverlay",
            "view.maskOverlayMode",
            "view.maskOverlayColor",
            "view.maskPins",
            "view.cropOverlay",
            "---",
            "@Sort",
            "@Stacks",
            "view.filterBar",
            "library.toggleFilters",
            "library.clearFilter",
            "---",
            "compare.swap",
            "compare.makeSelect",
        ],
    ),
    (
        "Photo",
        &[
            "@Add to Collection",
            "photo.addToLibrary",
            "library.findSimilar",
            "dialog.cull",
            "---",
            "@Set Rating",
            "@Set Flag",
            "@Set Color Label",
            "@Metadata Preset",
            "view.autoAdvance",
            "---",
            "photo.rotateLeft",
            "photo.rotateRight",
            "photo.flipHorizontal",
            "photo.flipVertical",
            "---",
            "version.create",
            "photo.virtualCopy",
            "photo.duplicate",
            "@Stack",
            "@Photo Merge",
            "---",
            "dialog.syncSettings",
            "develop.auto",
            "develop.matchExposure",
            "develop.treatment",
            "develop.reset",
            "dialog.createPreset",
            "photo.convertToDng",
            "---",
            "dialog.allMetadata",
            "photo.copyMetadata",
            "photo.pasteMetadata",
            "photo.saveMetadataToFile",
            "photo.readMetadataFromFile",
            "photo.reload",
            "app.showInFinder",
            "dialog.rename",
            "dialog.captureTime",
            "photo.tagFromTracklog",
            "---",
            "photo.delete",
            "photo.restore",
            "photo.deletePermanently",
        ],
    ),
    (
        "Window",
        &[
            "panel.edit",
            "panel.crop",
            "panel.remove",
            "panel.masking",
            "panel.redeye",
            "---",
            "panel.presets",
            "panel.versions",
            "panel.activity",
            "panel.info",
            "panel.keywords",
            "---",
            "@Edit Sections",
            "@Tools",
        ],
    ),
    (
        "Help",
        &[
            "app.feedback",
            "---",
            "app.github",
            "app.artcraft",
            "---",
            "app.checkUpdates",
            "app.whatsNew",
            "app.shortcuts",
            "app.systemInfo",
            "---",
            "app.about",
        ],
    ),
];

/// Items that always end their menu in their own separator group, after the entries appended
/// because the layout doesn't list them (Quit is the last item of the in-window File menu).
const LAST: &[&str] = &["app.quit", "photo.delete", "photo.restore", "photo.deletePermanently"];

/// Registry entries that are reached another way (parameterized commands are expanded into
/// submenus below; others duplicate a dialog command).
const HIDDEN: &[&str] = &[
    "photo.rate",
    "photo.flag",
    "photo.pick",
    "photo.reject",
    "photo.unflag",
    "photo.label",
    "library.sort",
    "library.shuffle",
    "album.addPhotos",
    "album.create",
    "library.import",
    "preset.create",
];

/// The selection includes a photo in Recently Deleted.
pub(crate) fn selection_deleted(app: &LightcraftApp) -> bool {
    let s = &app.session;
    s.selection.ids.iter().copied().chain(s.selection.active).any(|id| s.catalog.photo(id).is_some_and(|p| p.deleted))
}

/// Items only some hosts have are left out of the others' menus (the web build's library backup);
/// Restore and Delete Permanently replace Delete for photos in Recently Deleted.
fn host_supports(app: &LightcraftApp, id: &str) -> bool {
    match id {
        "file.backupLibrary" => app.services.backup_library.is_some(),
        "file.restoreLibrary" => app.services.restore_library.is_some(),
        "photo.restore" | "photo.deletePermanently" => selection_deleted(app),
        "photo.delete" => !selection_deleted(app),
        _ => true,
    }
}

fn item(id: &str, params: Value, label: impl Into<String>, shortcut: Option<&str>, enabled: bool, checked: Option<bool>) -> CommandMenuNode {
    CommandMenuNode::Item { id: id.into(), params, label: label.into(), shortcut: shortcut.map(str::to_string), enabled, checked }
}

/// Checked state of toggles and radio items.
pub fn checked(app: &LightcraftApp, id: &str) -> Option<bool> {
    let u = &app.ui;
    let panel = |p: RightPanel| Some(u.right == p);
    match id {
        // Every language's command is checked when it is the active one.
        _ if crate::menus::language_from_command(id).is_some() => Some(crate::menus::language_from_command(id) == Some(u.language)),
        "develop.autoSync" => Some(app.session.auto_sync),
        "view.photoCounts" => Some(u.show_counts),
        "view.secondWindow" => Some(u.second_window),
        "view.photoGrid" => Some(u.view == ViewMode::PhotoGrid),
        "view.squareGrid" => Some(u.view == ViewMode::SquareGrid),
        "view.detail" => Some(u.view == ViewMode::Detail),
        "view.compare" => Some(u.view == ViewMode::Compare),
        "view.survey" => Some(u.view == ViewMode::Survey),
        "view.people" => Some(u.view == ViewMode::People),
        "view.reference" => Some(u.view == ViewMode::Reference),
        "view.leftPanel" => Some(u.left_panel),
        "view.faceBoxes" => Some(u.face_boxes),
        "view.filmstrip" => Some(u.filmstrip),
        "view.histogram" => Some(u.histogram),
        "view.vectorscope" => Some(u.vectorscope),
        "view.clipping" => Some(u.show_clipping),
        "view.softProof" => Some(u.soft_proof),
        "view.maskOverlay" => Some(u.mask_overlay),
        "view.maskPins" => Some(u.mask_pins),
        "view.showOriginal" => Some(u.before_after == crate::state::BeforeAfter::Original),
        "view.beforeAfter" => Some(u.before_after == crate::state::BeforeAfter::SideBySide),
        "view.beforeAfterSplit" => Some(u.before_after == crate::state::BeforeAfter::Split),
        "view.autoAdvance" => Some(u.auto_advance),
        "view.filterBar" => Some(u.filter_bar),
        "library.toggleFilters" => Some(!app.session.filters_off()),
        "view.navigator" => Some(u.navigator),
        "view.fullScreenPreview" => Some(u.fullscreen),
        "view.enterFullScreen" => Some(app.window_is_fullscreen),
        "panel.edit" => panel(RightPanel::Edit),
        "panel.profiles" => panel(RightPanel::Profiles),
        "panel.crop" => panel(RightPanel::Crop),
        "panel.remove" => panel(RightPanel::Remove),
        "panel.masking" => panel(RightPanel::Masking),
        "panel.redeye" => panel(RightPanel::RedEye),
        "panel.versions" => panel(RightPanel::Versions),
        "panel.activity" => panel(RightPanel::Activity),
        "panel.info" => panel(RightPanel::Info),
        "panel.keywords" => panel(RightPanel::Keywords),
        "panel.presets" => Some(u.presets),
        "library.toggleAutoWriteXmp" => Some(app.session.xmp.auto_write),
        _ => None,
    }
}

/// Labels that follow the state ("Undo Exposure", "Delete 3 Photos").
fn live_label(app: &LightcraftApp, id: &str, label: &str) -> String {
    let n = app.session.selection.ids.len();
    match id {
        "edit.undo" => app
            .session
            .undo_entry()
            .map(|e| li_i18n::tr_format!("Undo {}", li_i18n::library::t(&crate::menus::action_label(&e.label))))
            .unwrap_or_else(|| "Undo".into()),
        "edit.redo" => app
            .session
            .redo_entry()
            .map(|e| li_i18n::tr_format!("Redo {}", li_i18n::library::t(&crate::menus::action_label(&e.label))))
            .unwrap_or_else(|| "Redo".into()),
        "photo.delete" if n > 1 => li_i18n::tr_format!("Delete {n} Photos", n = n),
        "photo.virtualCopy" if n > 1 => li_i18n::tr_format!("Create {n} Virtual Copies", n = n),
        "dialog.rename" if n > 1 => li_i18n::tr_format!("Rename {n} Photos…", n = n),
        // a raw (or DNG) is never replaced: a JPEG is written beside it
        "dialog.saveOverOriginal" if crate::menus::active_is_raw(app) => li_i18n::library::t("Save JPEG Beside Original…").to_string(),
        _ => label.to_string(),
    }
}

/// The parameterized submenus.
fn expanded(app: &LightcraftApp, name: &str) -> Option<Vec<CommandMenuNode>> {
    let active = app.session.active().and_then(|id| app.session.catalog.photo(id).cloned());
    let has = active.is_some();
    Some(match name {
        "Previews" => {
            let running = app.session.preview_build.as_ref().is_some_and(|b| !b.finished.load(std::sync::atomic::Ordering::Relaxed));
            let scope = if app.session.selection.ids.len() > 1 { "Selected" } else { "Visible" };
            vec![
                item(
                    "library.buildPreviews",
                    json!({"size": "standard", "edge": app.ui.settings.preview_edge}),
                    format!("Build Standard-Sized Previews ({scope})"),
                    None,
                    !running,
                    None,
                ),
                item("library.buildPreviews", json!({"size": "full"}), format!("Build 1:1 Previews ({scope})"), None, !running, None),
                item("library.cancelPreviews", Value::Null, "Stop Building Previews", None, running, None),
                CommandMenuNode::Separator,
                // (read and written on a worker thread: the originals may be on a slow drive)
                item(
                    "library.smartPreviews",
                    json!({"background": true}),
                    format!("Build Smart Previews ({scope})"),
                    None,
                    app.session.media.smart_dir.is_some() && !running,
                    None,
                ),
                item(
                    "library.smartPreviews",
                    json!({"discard": true, "background": true}),
                    format!("Discard Smart Previews ({scope})"),
                    None,
                    app.session.media.smart_dir.is_some() && !running,
                    None,
                ),
                CommandMenuNode::Separator,
                item("library.clearPreviews", Value::Null, "Discard Preview Cache", None, true, None),
            ]
        }
        "Set Rating" => (0..=5u8)
            .map(|r| {
                let label = if r == 0 { "None".to_string() } else { "★".repeat(r as usize) };
                let sc = ["0", "1", "2", "3", "4", "5"][r as usize];
                item("photo.rate", json!({"rating": r}), label, Some(sc), has, Some(active.as_ref().is_some_and(|p| p.rating == r)))
            })
            .collect(),
        "Set Flag" => [
            ("pick", "Pick", "P", lightcraft_catalog::Flag::Pick),
            ("reject", "Reject", "X", lightcraft_catalog::Flag::Reject),
            ("none", "Unflagged", "U", lightcraft_catalog::Flag::None),
        ]
        .into_iter()
        .map(|(f, label, sc, flag)| {
            item("photo.flag", json!({"flag": f}), label, Some(sc), has, Some(active.as_ref().is_some_and(|p| p.flag == flag)))
        })
        .collect(),
        "Set Color Label" => {
            let mut v: Vec<CommandMenuNode> = lightcraft_catalog::ColorLabel::ALL
                .iter()
                .zip([Some("6"), Some("7"), Some("8"), Some("9"), None])
                .map(|(l, sc)| {
                    let name = format!("{l:?}");
                    let label = match app.session.catalog.custom_label_name(*l) {
                        Some(custom) => format!("{custom} ({name})"),
                        None => name.clone(),
                    };
                    item(
                        "photo.label",
                        json!({"label": name.to_lowercase()}),
                        label,
                        sc,
                        has,
                        Some(active.as_ref().is_some_and(|p| p.label == Some(*l))),
                    )
                })
                .collect();
            v.push(CommandMenuNode::Separator);
            v.push(item("photo.label", json!({"label": "none"}), "None", None, has, Some(active.as_ref().is_some_and(|p| p.label.is_none()))));
            v.push(CommandMenuNode::Separator);
            // label sets: each a checkable item; Edit… names them
            let sets = lightcraft_engine::cmd::manage::label_sets_json(&app.session);
            let current = sets["current"].as_str().map(str::to_string);
            for set in sets["sets"].as_array().into_iter().flatten() {
                let name = set["name"].as_str().unwrap_or_default();
                v.push(item(
                    "label.applySet",
                    json!({"name": name}),
                    format!("Label Set: {name}"),
                    None,
                    true,
                    Some(current.as_deref() == Some(name)),
                ));
            }
            v.push(item("dialog.labelNames", Value::Null, "Edit Label Names…", None, true, None));
            v
        }
        "Grid Info" => ["filename", "exposure", "date"]
            .into_iter()
            .zip(["File Name", "Exposure (shutter · aperture · ISO)", "Capture Date"])
            .map(|(k, label)| item("view.gridInfo", json!({"info": k}), label, None, true, Some(app.ui.grid_info == k)))
            .collect(),
        "Sort" => {
            use lightcraft_catalog::SortKey::*;
            let cur = app.session.sort;
            let mut v: Vec<CommandMenuNode> = [
                ("Capture Date", CaptureDate, "captureDate"),
                ("Import Date", ImportDate, "importDate"),
                ("Modified Date", EditDate, "editDate"),
                ("File Name", FileName, "fileName"),
                ("Rating", Rating, "rating"),
                ("File Size", FileSize, "fileSize"),
                ("Random", Random, "random"),
            ]
            .into_iter()
            .map(|(label, key, k)| item("library.sort", json!({"key": k}), label, None, true, Some(cur.key == key)))
            .collect();
            v.push(item("library.shuffle", json!({}), "Reshuffle", None, cur.key == Random, None));
            v.push(CommandMenuNode::Separator);
            // a shuffle has no direction worth choosing
            v.push(item(
                "library.sort",
                json!({"ascending": true}),
                "Ascending",
                None,
                cur.key != Random,
                (cur.key != Random).then_some(cur.ascending),
            ));
            v.push(item(
                "library.sort",
                json!({"ascending": false}),
                "Descending",
                None,
                cur.key != Random,
                (cur.key != Random).then_some(!cur.ascending),
            ));
            v.push(CommandMenuNode::Separator);
            use lightcraft_catalog::GroupBy;
            let groups = [
                ("Group by Date: Automatic", GroupBy::Auto, "auto"),
                ("Group by Day", GroupBy::Day, "day"),
                ("Group by Month", GroupBy::Month, "month"),
                ("Group by Year", GroupBy::Year, "year"),
                ("No Date Groups", GroupBy::None, "none"),
            ];
            v.extend(groups.into_iter().map(|(label, g, k)| item("library.sort", json!({"group": k}), label, None, true, Some(cur.group == g))));
            v
        }
        "Import from Device" => {
            let devices = lightcraft_engine::devices::devices();
            if devices.is_empty() {
                vec![item("file.addFromDevice", Value::Null, "No Camera or Card Found", None, false, None)]
            } else {
                devices.into_iter().map(|d| item("file.addFromDevice", json!({"path": d.path}), format!("{}…", d.name), None, true, None)).collect()
            }
        }
        "Metadata Preset" => {
            let sel = !app.session.selection.ids.is_empty() || has;
            let mut v: Vec<CommandMenuNode> = app
                .session
                .metadata_presets
                .iter()
                .map(|m| item("metadata.applyPreset", json!({"name": m.name}), m.name.clone(), None, sel, None))
                .collect();
            if !v.is_empty() {
                v.push(CommandMenuNode::Separator);
            }
            v.push(item("dialog.saveMetadataPreset", Value::Null, "Save Metadata Preset…", None, has, None));
            v
        }
        "Select by" => {
            let mut v: Vec<CommandMenuNode> = [("pick", "Picks"), ("reject", "Rejects"), ("none", "Unflagged")]
                .into_iter()
                .map(|(f, label)| item("library.selectBy", json!({"flag": f}), label, None, true, None))
                .collect();
            v.push(CommandMenuNode::Separator);
            v.extend((1..=5u8).map(|r| {
                item("library.selectBy", json!({"rating": r}), li_i18n::tr_format!("{} and higher", "★".repeat(r as usize)), None, true, None)
            }));
            v.push(item("library.selectBy", json!({"rating": 0, "ratingOp": "eq"}), "Unrated", None, true, None));
            v.push(CommandMenuNode::Separator);
            v.extend(lightcraft_catalog::ColorLabel::ALL.iter().map(|l| {
                let name = format!("{l:?}");
                item("library.selectBy", json!({"label": name.to_lowercase()}), li_i18n::tr_format!("{name} Label", name = name), None, true, None)
            }));
            v
        }
        "Export with Preset" => {
            let sel = !app.session.selection.ids.is_empty() || has;
            let mut v: Vec<CommandMenuNode> = Vec::new();
            let mut builtin = true;
            for (p, b) in app.session.all_export_presets() {
                if builtin && !b {
                    v.push(CommandMenuNode::Separator);
                }
                builtin = b;
                v.push(item("app.export", json!({"preset": p.name, "background": true}), p.name, None, sel, None));
            }
            v.push(CommandMenuNode::Separator);
            v.push(item("dialog.export", Value::Null, "Custom…", None, sel, None));
            v
        }
        "Add to Collection" => {
            let sel = !app.session.selection.ids.is_empty() || has;
            let mut albums: Vec<_> = app.session.catalog.albums().filter(|a| !a.folder && !a.is_smart()).map(|a| (a.name.clone(), a.id.0)).collect();
            albums.sort_by_key(|(n, _)| n.to_lowercase());
            let mut v: Vec<CommandMenuNode> =
                albums.into_iter().map(|(name, id)| item("album.addPhotos", json!({"id": id}), name, None, sel, None)).collect();
            if !v.is_empty() {
                v.push(CommandMenuNode::Separator);
            }
            v.push(item("dialog.newAlbum", Value::Null, "New Collection…", None, true, None));
            v
        }
        _ => return None,
    })
}

fn node(app: &LightcraftApp, e: &MenuEntry) -> CommandMenuNode {
    item(&e.id, Value::Null, live_label(app, &e.id, &e.label), e.shortcut.as_deref(), e.enabled, checked(app, &e.id))
}

/// Drop leading, trailing and doubled separators (also inside submenus) and empty submenus.
fn tidy(v: Vec<CommandMenuNode>) -> Vec<CommandMenuNode> {
    let mut out: Vec<CommandMenuNode> = Vec::with_capacity(v.len());
    for n in v {
        let n = match n {
            CommandMenuNode::Submenu { label, children } => {
                let children = tidy(children);
                if children.is_empty() {
                    continue;
                }
                CommandMenuNode::Submenu { label, children }
            }
            n => n,
        };
        if n == CommandMenuNode::Separator && out.last().is_none_or(|l| *l == CommandMenuNode::Separator) {
            continue;
        }
        out.push(n);
    }
    while out.last() == Some(&CommandMenuNode::Separator) {
        out.pop();
    }
    out
}

/// The whole menu bar: (title, items) per menu in [`MENUS`] order.
pub fn menu_bar(app: &LightcraftApp) -> Vec<(String, Vec<CommandMenuNode>)> {
    li_i18n::set_current(app.ui.language);
    menu_bar_with_bindings(app, &crate::shortcuts::catalog::effective(app))
}

fn menu_bar_with_bindings(app: &LightcraftApp, bindings: &[(crate::shortcuts::catalog::Binding, String)]) -> Vec<(String, Vec<CommandMenuNode>)> {
    let entries: Vec<MenuEntry> = crate::menus::menu_entries_with_bindings(app, bindings)
        .into_iter()
        .filter(|e| !HIDDEN.contains(&e.id.as_str()) && host_supports(app, &e.id))
        .collect();
    let mut used = vec![false; entries.len()];
    let mut bar = Vec::new();
    for title in MENUS {
        let layout = LAYOUT.iter().find(|(t, _)| t == title).map(|(_, l)| *l).unwrap_or(&[]);
        let mut items = Vec::new();
        let mut last = Vec::new();
        let sub = |name: &str, used: &mut [bool]| -> Vec<CommandMenuNode> {
            let mut children = expanded(app, name).unwrap_or_default();
            let mut dialogs = Vec::new();
            for (i, e) in entries.iter().enumerate() {
                if !used[i] && e.menu.len() == 2 && e.menu[0] == *title && e.menu[1] == name {
                    used[i] = true;
                    // commands that open a dialog go last, after a separator
                    if e.label.ends_with('…') { dialogs.push(node(app, e)) } else { children.push(node(app, e)) }
                }
            }
            if !dialogs.is_empty() {
                children.push(CommandMenuNode::Separator);
                children.extend(dialogs);
            }
            children
        };
        for slot in layout {
            if *slot == "---" {
                items.push(CommandMenuNode::Separator);
            } else if let Some(name) = slot.strip_prefix('@') {
                let children = sub(name, &mut used);
                items.push(CommandMenuNode::Submenu { label: name.to_string(), children });
            } else if let Some(i) = entries.iter().position(|e| e.id == *slot && e.menu.first().map(String::as_str) == Some(title)) {
                used[i] = true;
                if LAST.contains(slot) { last.push(node(app, &entries[i])) } else { items.push(node(app, &entries[i])) }
            }
        }
        // everything else that names this menu
        items.push(CommandMenuNode::Separator);
        let mut extra_subs: Vec<String> = Vec::new();
        for (i, e) in entries.iter().enumerate() {
            if used[i] || e.menu.first().map(String::as_str) != Some(title) {
                continue;
            }
            if e.menu.len() == 1 {
                used[i] = true;
                items.push(node(app, e));
            } else if !extra_subs.contains(&e.menu[1]) {
                extra_subs.push(e.menu[1].clone());
            }
        }
        for name in extra_subs {
            let children = sub(&name, &mut used);
            items.push(CommandMenuNode::Submenu { label: name, children });
        }
        if !last.is_empty() {
            items.push(CommandMenuNode::Separator);
            items.extend(last);
        }
        bar.push((title.to_string(), tidy(items)));
    }
    // Expanded rows use exactly the same effective bindings as keyboard dispatch. This also
    // respects explicit unbinding and parent profiles for rating/flag/label pseudo commands.
    fn shortcuts(nodes: &mut [CommandMenuNode], bindings: &[(crate::shortcuts::catalog::Binding, String)]) {
        for node in nodes {
            match node {
                CommandMenuNode::Submenu { children, .. } => shortcuts(children, bindings),
                CommandMenuNode::Item { id, params, shortcut, .. } => {
                    let command = match id.as_str() {
                        "photo.rate" => params["rating"].as_u64().map(|r| format!("rate:{r}:0")),
                        "photo.label" => params["label"].as_str().map(|label| format!("label:{label}")),
                        "photo.flag" => params["flag"].as_str().and_then(|flag| match flag {
                            "pick" => Some("photo.pick".into()),
                            "reject" => Some("photo.reject".into()),
                            "none" => Some("photo.unflag".into()),
                            _ => None,
                        }),
                        _ => None,
                    };
                    if let Some(command) = command {
                        *shortcut = bindings.iter().find(|(b, _)| b.command == command && b.params.is_none()).map(|(_, key)| key.clone());
                    } else if let Some((_, key)) = bindings.iter().find(|(b, _)| b.command == *id && b.params.as_ref() == Some(params)) {
                        *shortcut = Some(key.clone());
                    }
                }
                CommandMenuNode::Separator => {}
            }
        }
    }
    for (_, nodes) in &mut bar {
        shortcuts(nodes, bindings);
    }
    bar
}

/// The active Library/Develop menu tree, laid out for the native macOS bar.
/// Parameterized rows retain their stable command-and-parameters identity.
pub fn native_menu_bar(app: &LightcraftApp) -> li_commands::menu::MenuBar {
    li_i18n::set_current(app.ui.language);
    use li_commands::menu::{Item, ItemRole, Menu, MenuBar, MenuRole, Node};
    fn convert(nodes: Vec<CommandMenuNode>) -> Vec<Node> {
        nodes
            .into_iter()
            .map(|node| match node {
                CommandMenuNode::Separator => Node::Separator,
                CommandMenuNode::Submenu { label, children } => Node::Submenu { label, children: convert(children), role: None },
                CommandMenuNode::Item { id, params, label, shortcut, enabled, checked } => Node::Item(Item {
                    id: CommandMenuNode::key(&id, &params),
                    label: display_item_label(&id, &params, &label).to_owned(),
                    shortcut,
                    enabled,
                    checked,
                    role: None,
                }),
            })
            .collect()
    }
    let bindings = crate::shortcuts::catalog::effective(app);
    let mut bar = MenuBar {
        menus: menu_bar_with_bindings(app, &bindings)
            .into_iter()
            .map(|(title, nodes)| Menu { title, role: MenuRole::Normal, children: convert(nodes) })
            .collect(),
    };
    bar.tag_item("app.about", ItemRole::About);
    bar.tag_item("app.quit", ItemRole::Quit);
    bar.tag_item("app.settings", ItemRole::Settings);
    bar.tag_submenu("Edit", "Language", ItemRole::Language);
    bar.tag_menu("Window", MenuRole::Window);
    bar.tag_menu("Help", MenuRole::Help);
    let mut bar = li_commands::menu::mac_layout_with_bindings(
        &bar,
        |s| li_i18n::library::t(s).to_owned(),
        bindings.into_iter().map(|(binding, shortcut)| (binding.command, shortcut)),
    )
    .bar;
    fn translate(nodes: &mut [Node]) {
        for node in nodes {
            if let Node::Submenu { label, children, .. } = node {
                *label = li_i18n::library::t(label).to_owned();
                translate(children);
            }
        }
    }
    for menu in &mut bar.menus {
        if menu.role != MenuRole::App {
            menu.title = li_i18n::library::t(&menu.title).to_owned();
        }
        translate(&mut menu.children);
    }
    bar
}

/// Resolve a native identity against the live tree before invoking it. Removed presets and
/// newly disabled actions cannot execute from an old native menu snapshot.
pub fn run_native_item(app: &mut LightcraftApp, key: &str) -> Result<Value, String> {
    fn resolve(nodes: &[CommandMenuNode], key: &str) -> Option<(String, Value, bool)> {
        nodes.iter().find_map(|node| match node {
            CommandMenuNode::Item { id, params, enabled, .. } if CommandMenuNode::key(id, params) == key => {
                Some((id.clone(), params.clone(), *enabled))
            }
            CommandMenuNode::Submenu { children, .. } => resolve(children, key),
            _ => None,
        })
    }
    let item = menu_bar(app).iter().find_map(|(_, nodes)| resolve(nodes, key));
    match item {
        Some((id, params, true)) => run_item(app, &id, params),
        Some(_) => Err("menu command is unavailable".into()),
        None => Err("menu item is no longer available".into()),
    }
}

/// Run a menu item. Rating, flag and label items behave like their keys (the active photo only in
/// Compare/Survey; Auto Advance moves on).
pub fn run_item(app: &mut LightcraftApp, id: &str, params: Value) -> Result<Value, String> {
    let mut params = if params.is_null() { json!({}) } else { params };
    let culling_cmd = matches!(id, "photo.rate" | "photo.flag" | "photo.label" | "photo.pick" | "photo.reject" | "photo.unflag");
    if culling_cmd {
        crate::panels::compare::target_active(app, &mut params);
    }
    if matches!(id, "photo.delete" | "photo.deletePermanently") && crate::menus::confirm_delete(app) {
        return Ok(Value::Null);
    }
    let r = app.run(id, params);
    if culling_cmd && r.is_ok() && app.ui.auto_advance {
        crate::panels::compare::advance(app);
    }
    r
}

/// Human-readable shortcut text for menus: `Cmd+Shift+Z` → `⌘⇧Z` on macOS, `Ctrl+Shift+Z` elsewhere.
pub fn shortcut_text(sc: &str, mac: bool) -> String {
    if mac {
        let mut mods = String::new();
        let mut key = "";
        for part in sc.split('+') {
            match part {
                "Ctrl" => mods.push('⌃'),
                "Alt" => mods.push('⌥'),
                "Shift" => mods.push('⇧'),
                "Cmd" => mods.push('⌘'),
                k => key = k,
            }
        }
        let key = match key {
            "Delete" => "⌫",
            "Escape" => "⎋",
            "Left" => "←",
            "Right" => "→",
            k => k,
        };
        format!("{mods}{key}")
    } else {
        sc.replace("Cmd", "Ctrl")
    }
}

/// Horizontal gap between in-window menu titles. The buttons are frameless, and egui gives
/// frameless buttons no padding, so the gap has to come from the layout's item spacing.
const TITLE_GAP: f32 = 24.0;

/// Width of the in-window menu bar's titles.
pub fn bar_width(ui: &egui::Ui) -> f32 {
    let t = crate::theme::Tokens::get(ui.ctx());
    MENUS.iter().map(|m| ui.painter().layout_no_wrap(li_i18n::library::t(m).to_string(), t.font(13.0), t.text).size().x + TITLE_GAP).sum::<f32>()
}

/// The in-window menu bar (hosts without a native one): one dropdown per menu, or a single
/// "Menu" button when the space is too narrow. Returns the width used.
pub fn show_in_window(app: &mut LightcraftApp, ui: &mut egui::Ui, max_width: f32) -> f32 {
    let t = crate::theme::Tokens::get(ui.ctx());
    let bar = menu_bar(app);
    let font = t.font(13.0);
    let widths: Vec<f32> = bar
        .iter()
        .map(|(title, _)| ui.painter().layout_no_wrap(li_i18n::library::t(title).to_string(), font.clone(), t.text).size().x + TITLE_GAP)
        .collect();
    let total: f32 = widths.iter().sum();
    let mut clicked: Option<(String, Value)> = None;
    let start = ui.cursor().left();
    let mac = ui.ctx().os() == egui::os::OperatingSystem::Mac;
    if total <= max_width {
        let saved = ui.spacing().item_spacing.x;
        ui.spacing_mut().item_spacing.x = TITLE_GAP;
        for (title, items) in &bar {
            let r = ui.add(egui::Button::new(egui::RichText::new(li_i18n::library::t(title)).font(font.clone()).color(t.text_label)).frame(false));
            crate::widgets::register(ui.ctx(), format!("menu:{title}"), r.rect);
            egui::Popup::menu(&r).show(|ui| nodes_ui(ui, items, mac, &mut clicked));
        }
        ui.spacing_mut().item_spacing.x = saved;
    } else {
        let r = ui.add(egui::Button::new(egui::RichText::new(li_i18n::library::t("Menu")).font(font.clone()).color(t.text_label)).frame(false));
        crate::widgets::register(ui.ctx(), "menu:all", r.rect);
        egui::Popup::menu(&r).show(|ui| {
            for (title, items) in &bar {
                ui.menu_button(li_i18n::library::t(title), |ui| nodes_ui(ui, items, mac, &mut clicked));
            }
        });
    }
    if let Some((id, params)) = clicked {
        let r = run_item(app, &id, params);
        // an export that can't start (e.g. no folder) says why instead of doing nothing
        if let Err(e) = r {
            app.toast_error(ui.ctx(), e);
        }
    }
    ui.cursor().left() - start
}

fn nodes_ui(ui: &mut egui::Ui, nodes: &[CommandMenuNode], mac: bool, clicked: &mut Option<(String, Value)>) {
    ui.set_min_width(220.0);
    for n in nodes {
        match n {
            CommandMenuNode::Separator => {
                ui.separator();
            }
            CommandMenuNode::Submenu { label, children } => {
                ui.menu_button(li_commands::widgets::menu_row_label(ui, li_i18n::library::t(label)), |ui| nodes_ui(ui, children, mac, clicked));
            }
            CommandMenuNode::Item { id, params, label, shortcut, enabled, checked } => {
                let text = display_item_label(id, params, label);
                let mut button = li_commands::widgets::menu_row_button(ui, text);
                if let Some(sc) = shortcut {
                    button = button.shortcut_text(shortcut_text(sc, mac));
                }
                let r = li_commands::widgets::command_menu_item(ui, button, text, *enabled, *checked, |ui, rect, _, color| {
                    crate::icons::paint(ui.painter(), rect, crate::icons::Icon::Check, color);
                });
                crate::widgets::register(ui.ctx(), format!("menuItem:{id}"), r.rect);
                if r.clicked() {
                    *clicked = Some((id.clone(), params.clone()));
                    ui.close();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn library_native_preserves_every_live_row_and_profile_shortcut() {
        fn rows(nodes: &[CommandMenuNode], out: &mut Vec<(String, String, Option<String>, bool, Option<bool>)>) {
            for node in nodes {
                match node {
                    CommandMenuNode::Item { id, params, label, shortcut, enabled, checked } => out.push((
                        CommandMenuNode::key(id, params),
                        display_item_label(id, params, label).to_owned(),
                        shortcut.clone(),
                        *enabled,
                        *checked,
                    )),
                    CommandMenuNode::Submenu { children, .. } => rows(children, out),
                    CommandMenuNode::Separator => {}
                }
            }
        }
        let mut app = app();
        app.shortcut_overrides.insert("library::app.settings".into(), String::new());
        app.shortcut_overrides.insert("library::rate:4:0".into(), "Cmd+H".into());
        app.shortcut_overrides.insert("library::label:red".into(), "Cmd+Alt+R".into());
        app.shortcut_overrides.insert("library::photo.pick".into(), "Cmd+M".into());
        app.shortcut_overrides.insert("library::view.gridToggle".into(), "Cmd+W".into());
        let mut source = Vec::new();
        for (_, nodes) in menu_bar(&app) {
            rows(&nodes, &mut source);
        }
        let native = native_menu_bar(&app);
        for (key, label, shortcut, enabled, checked) in &source {
            let actual = native
                .items()
                .into_iter()
                .find(|item| item.id == *key && (matches!(key.as_str(), "app.about" | "app.quit" | "app.settings") || item.label == *label))
                .unwrap_or_else(|| panic!("lost {key}: {label}"));
            assert_eq!((actual.enabled, actual.checked, &actual.shortcut), (*enabled, *checked, shortcut), "{key}");
            if !matches!(key.as_str(), "app.about" | "app.quit" | "app.settings") {
                assert_eq!(&actual.label, label, "{key}");
            }
        }
        assert!(source.len() > 150, "parity covers the whole Library model: {}", source.len());
        assert_eq!(native.items().len(), source.len() + 2, "only Hide and custom Minimize are synthetic command rows");
        assert_eq!(native.find("app.settings").unwrap().shortcut, None, "explicit unbinding survives Mac layout");
        assert_eq!(native.find(&CommandMenuNode::key("photo.rate", &json!({"rating":4}))).unwrap().shortcut.as_deref(), Some("Cmd+H"));
        assert_eq!(native.find(li_commands::menu::HIDE).unwrap().shortcut.as_deref(), Some("Ctrl+Cmd+H"));
        assert_eq!(native.find(li_commands::menu::MINIMIZE).unwrap().shortcut.as_deref(), Some("Ctrl+Cmd+M"));
        app.shortcut_overrides.insert("library::app.settings".into(), "Cmd+Alt+K".into());
        assert_eq!(native_menu_bar(&app).find("app.settings").unwrap().shortcut.as_deref(), Some("Cmd+Alt+K"));
        eprintln!("Library parity: {} source rows retained", source.len());
    }

    #[test]
    fn library_native_rejects_stale_and_disabled_parameterized_rows() {
        let mut app = app();
        let key = CommandMenuNode::key("photo.rate", &json!({"rating": 4}));
        let photo = app.session.active().unwrap();
        run_native_item(&mut app, &key).unwrap();
        assert_eq!(app.session.catalog.photo(photo).unwrap().rating, 4);
        assert!(run_native_item(&mut app, "photo.rate|{\"rating\":400}").is_err());
        app.session.selection = Default::default();
        assert!(run_native_item(&mut app, &key).is_err());
        assert_eq!(app.session.catalog.photo(photo).unwrap().rating, 4);
    }

    #[test]
    fn library_shared_row_is_clicked_in_the_real_menu() {
        use std::time::{Duration, Instant};
        let mut app = app();
        app.ui.settings.gpu = false;
        let mut headless = crate::headless::Headless::new(app, [1200.0, 800.0], 1.0);
        headless.step();
        headless.step();
        let before = headless.app.ui.filmstrip;
        let start = Instant::now();
        for id in ["menu:View", "menuItem:view.filmstrip"] {
            let result = headless.request("ui.clickWidget", json!({"id": id}), Duration::from_secs(20));
            assert_eq!(result["ok"], true, "{id}: {result}");
            headless.step();
        }
        assert_eq!(headless.app.ui.filmstrip, !before);
        eprintln!("real Library menu open + click: {:?}", start.elapsed());
        let start = Instant::now();
        let bar = native_menu_bar(&headless.app);
        eprintln!("Library native model: {} items in {:?}", bar.items().len(), start.elapsed());
    }

    #[test]
    fn camera_raw_history_menu_tracks_only_filter_steps() {
        let mut app = app();
        run_item(&mut app, "photo.rate", json!({"rating": 3})).unwrap();
        let dir = std::env::temp_dir().join(format!("li-filter-menu-{}", std::process::id()));
        app.session.open_ephemeral(&dir, "Filter", 2, 2, &[[0.2, 0.3, 0.4]; 4], &json!({})).unwrap();
        let item = |app: &LightcraftApp, id: &str| {
            let all: Vec<CommandMenuNode> = menu_bar(app).into_iter().flat_map(|(_, nodes)| nodes).collect();
            match find(&all, id).unwrap() {
                CommandMenuNode::Item { label, enabled, .. } => (label.clone(), *enabled),
                _ => panic!("not an item"),
            }
        };
        assert_eq!(item(&app, "edit.undo"), ("Undo".into(), false));
        run_item(&mut app, "develop.set", json!({"control":"light.exposure","value":0.5})).unwrap();
        assert!(item(&app, "edit.undo").1);
        run_item(&mut app, "edit.undo", json!({})).unwrap();
        assert_eq!(item(&app, "edit.undo"), ("Undo".into(), false));
        assert!(item(&app, "edit.redo").1);
        app.session.close_ephemeral().unwrap();
        assert_eq!(item(&app, "edit.undo"), ("Undo Set Rating".into(), true));
        assert_eq!(item(&app, "edit.redo"), ("Redo".into(), false));
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn app() -> LightcraftApp {
        LightcraftApp::new(lightcraft_engine::Session::with_demo(), Default::default())
    }

    fn find<'a>(nodes: &'a [CommandMenuNode], id: &str) -> Option<&'a CommandMenuNode> {
        nodes.iter().find_map(|n| match n {
            CommandMenuNode::Item { id: i, .. } if i == id => Some(n),
            CommandMenuNode::Submenu { children, .. } => find(children, id),
            _ => None,
        })
    }

    /// The Sort submenu is expanded by hand: Reshuffle appears once (not again from the registry),
    /// only while sorting at random, and the direction items are off for a shuffle.
    #[test]
    fn sort_menu_lists_reshuffle_once_and_only_enables_it_for_random() {
        fn sort_children(bar: &[(String, Vec<CommandMenuNode>)]) -> Vec<CommandMenuNode> {
            let view = &bar.iter().find(|(t, _)| t == "View").expect("View menu").1;
            view.iter()
                .find_map(|n| match n {
                    CommandMenuNode::Submenu { label, children } if label == "Sort" => Some(children.clone()),
                    _ => None,
                })
                .expect("Sort submenu")
        }
        let count =
            |nodes: &[CommandMenuNode]| nodes.iter().filter(|n| matches!(n, CommandMenuNode::Item { id, .. } if id == "library.shuffle")).count();
        let mut a = app();
        let kids = sort_children(&menu_bar(&a));
        assert_eq!(count(&kids), 1);
        assert!(matches!(find(&kids, "library.shuffle"), Some(CommandMenuNode::Item { enabled: false, .. })), "off until Random is chosen");
        a.session.execute("library.sort", &json!({"key": "random"})).expect("sort at random");
        let kids = sort_children(&menu_bar(&a));
        assert_eq!(count(&kids), 1);
        assert!(matches!(find(&kids, "library.shuffle"), Some(CommandMenuNode::Item { enabled: true, .. })));
        // no direction is shown as chosen while shuffling
        let dir_checked = |kids: &[CommandMenuNode]| {
            kids.iter()
                .filter_map(|n| match n {
                    CommandMenuNode::Item { label, checked, .. } if label == "Ascending" || label == "Descending" => Some(*checked),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(dir_checked(&kids), vec![None, None]);
        a.session.execute("library.sort", &json!({"key": "fileName"})).expect("sort by name");
        assert!(dir_checked(&sort_children(&menu_bar(&a))).iter().all(Option::is_some), "checks come back for other keys");
    }

    /// File opens with the import entry points, worded as importing (not as adding a sidebar
    /// folder): Import Photos…, Import from Folder… (⇧⌘I), Import from Device ▸.
    #[test]
    fn file_menu_starts_with_the_import_entry_points() {
        let bar = menu_bar(&app());
        let file = &bar.iter().find(|(t, _)| t == "File").expect("File menu").1;
        let labels: Vec<String> = file
            .iter()
            .take(3)
            .map(|n| match n {
                CommandMenuNode::Item { label, shortcut, .. } => {
                    format!("{label}{}", shortcut.as_deref().map(|s| format!(" [{s}]")).unwrap_or_default())
                }
                CommandMenuNode::Submenu { label, .. } => format!("{label} ▸"),
                CommandMenuNode::Separator => "---".into(),
            })
            .collect();
        assert_eq!(labels[0], "Import Photos…");
        assert_eq!(labels[1..], ["Import from Folder… [Cmd+Shift+I]".to_string(), "Import from Device ▸".to_string()]);
        let all: Vec<CommandMenuNode> = bar.iter().flat_map(|(_, v)| v.clone()).collect();
        let text = serde_json::to_string(&all).unwrap();
        assert!(!text.contains("Add Folder") && !text.contains("\"Add Photos"), "no add-folder wording left in the menus");
    }

    /// Back Up / Restore Library are the browser build's (its library lives in browser storage):
    /// absent from the desktop's menus, present and wired to the host where it provides them.
    #[test]
    fn library_backup_items_follow_the_host() {
        let all = |app: &LightcraftApp| -> Vec<CommandMenuNode> { menu_bar(app).into_iter().flat_map(|(_, v)| v).collect() };
        let mut desktop = app();
        assert!(find(&all(&desktop), "file.backupLibrary").is_none() && find(&all(&desktop), "file.restoreLibrary").is_none());
        assert!(run_item(&mut desktop, "file.backupLibrary", Value::Null).is_err(), "not available without the host");
        let calls = std::rc::Rc::new(std::cell::Cell::new(0));
        let c = calls.clone();
        let services = crate::Services {
            backup_library: Some(Box::new(move |s: &mut lightcraft_engine::Session| {
                c.set(c.get() + 1);
                Ok(json!({"photos": s.catalog.len()}))
            })),
            restore_library: Some(Box::new(|_: &mut lightcraft_engine::Session| Ok(json!({"started": true})))),
            ..Default::default()
        };
        let mut web = LightcraftApp::new(lightcraft_engine::Session::with_demo(), services);
        let bar = all(&web);
        for id in ["file.backupLibrary", "file.restoreLibrary"] {
            assert!(matches!(find(&bar, id), Some(CommandMenuNode::Item { enabled: true, .. })), "{id}");
        }
        let r = run_item(&mut web, "file.backupLibrary", Value::Null).unwrap();
        assert!(r["photos"].as_u64().unwrap() > 0);
        assert_eq!(calls.get(), 1);
    }

    #[test]
    fn bar_follows_the_registry_and_state() {
        let mut app = app();
        let bar = menu_bar(&app);
        let titles: Vec<&str> = bar.iter().map(|(t, _)| t.as_str()).collect();
        assert_eq!(titles, MENUS);
        let all: Vec<CommandMenuNode> = bar.iter().flat_map(|(_, v)| v.clone()).collect();
        // every engine command with a menu path is reachable (parameterized ones via submenus; items
        // that follow the state, like Restore for deleted photos, when it applies)
        for c in lightcraft_engine::command_specs().iter().filter(|c| !c.menu.is_empty() && !HIDDEN.contains(&c.id) && host_supports(&app, c.id)) {
            assert!(find(&all, c.id).is_some(), "{} missing from the menu bar", c.id);
        }
        for id in ["photo.rate", "photo.flag", "photo.label", "library.sort", "album.addPhotos", "view.compare", "stack.group", "photo.virtualCopy"] {
            assert!(find(&all, id).is_some(), "{id}");
        }
        // no doubled or dangling separators
        fn check(v: &[CommandMenuNode]) {
            assert_ne!(v.first(), Some(&CommandMenuNode::Separator));
            assert_ne!(v.last(), Some(&CommandMenuNode::Separator));
            for w in v.windows(2) {
                assert!(!(w[0] == CommandMenuNode::Separator && w[1] == CommandMenuNode::Separator));
            }
            for n in v {
                if let CommandMenuNode::Submenu { children, .. } = n {
                    check(children);
                }
            }
        }
        bar.iter().for_each(|(_, v)| check(v));
        // live state: undo label, enabled, checked
        let Some(CommandMenuNode::Item { enabled, .. }) = find(&all, "edit.undo") else { panic!() };
        assert!(!enabled);
        run_item(&mut app, "photo.rate", json!({"rating": 3})).unwrap();
        let bar = menu_bar(&app);
        let all: Vec<CommandMenuNode> = bar.iter().flat_map(|(_, v)| v.clone()).collect();
        let Some(CommandMenuNode::Item { label, enabled, .. }) = find(&all, "edit.undo") else { panic!() };
        assert_eq!((label.as_str(), *enabled), ("Undo Set Rating", true));
        let rated: Vec<_> = all
            .iter()
            .filter_map(|n| match n {
                CommandMenuNode::Submenu { label, children } if label == "Set Rating" => Some(children.clone()),
                _ => None,
            })
            .flatten()
            .filter(|n| matches!(n, CommandMenuNode::Item { checked: Some(true), .. }))
            .collect();
        assert!(matches!(&rated[..], [CommandMenuNode::Item { params, .. }] if params["rating"] == 3));
        let Some(CommandMenuNode::Item { checked, .. }) = find(&all, "view.filmstrip") else { panic!() };
        assert_eq!(*checked, Some(app.ui.filmstrip));
    }

    #[test]
    fn quit_ends_the_file_menu_after_unlisted_entries() {
        let app = app();
        // the File menu has registry entries the layout doesn't list (appended as fallbacks)
        let listed = LAYOUT.iter().find(|(t, _)| *t == "File").unwrap().1;
        let unlisted: Vec<String> = crate::menus::menu_entries(&app)
            .into_iter()
            .filter(|e| e.menu.first().map(String::as_str) == Some("File") && !listed.contains(&e.id.as_str()) && !HIDDEN.contains(&e.id.as_str()))
            .map(|e| e.id)
            .collect();
        assert!(!unlisted.is_empty(), "no fallback File entries to order");
        let bar = menu_bar(&app);
        let file = &bar.iter().find(|(t, _)| t == "File").unwrap().1;
        // Quit is the last item, alone in its separator group
        assert!(matches!(file.last(), Some(CommandMenuNode::Item { id, .. }) if id == "app.quit"), "{file:?}");
        assert_eq!(file.get(file.len() - 2), Some(&CommandMenuNode::Separator));
        // every fallback entry is still reachable, before Quit
        for id in &unlisted {
            assert!(find(&file[..file.len() - 1], id).is_some(), "{id} missing before Quit");
        }
    }

    #[test]
    fn export_with_preset_submenu() {
        let mut app = app();
        let bar = menu_bar(&app);
        let file = &bar.iter().find(|(t, _)| t == "File").unwrap().1;
        let Some(CommandMenuNode::Submenu { children, .. }) =
            file.iter().find(|n| matches!(n, CommandMenuNode::Submenu { label, .. } if label == "Export with Preset"))
        else {
            panic!("no Export with Preset submenu")
        };
        let presets: Vec<_> = children
            .iter()
            .filter_map(|n| match n {
                CommandMenuNode::Item { id, params, .. } if id == "app.export" => params["preset"].as_str().map(str::to_string),
                _ => None,
            })
            .collect();
        assert_eq!(presets.first().map(String::as_str), Some("JPEG (Small)"));
        assert!(find(children, "dialog.export").is_some(), "Custom… opens the dialog");
        // a user preset appears after the built-ins; choosing it exports with its settings
        app.session.execute("export.savePreset", &json!({"name": "Tiny PNG", "params": {"format": "png", "width": 40}})).unwrap();
        let written = std::sync::Arc::new(std::sync::Mutex::new(Vec::<(String, Vec<u8>)>::new()));
        let w = written.clone();
        app.services.write = Some(Box::new(move |p: &str, b: &[u8]| {
            w.lock().unwrap().push((p.to_string(), b.to_vec()));
            Ok(())
        }));
        let r = run_item(&mut app, "app.export", json!({"preset": "Tiny PNG", "dir": "/nonexistent-lc-test"})).unwrap();
        assert_eq!(r["files"][0]["width"], 40, "{r}");
        let w = written.lock().unwrap();
        assert!(w[0].0.starts_with("/nonexistent-lc-test/") && w[0].0.ends_with(".png"), "{}", w[0].0);
        assert!(w[0].1.starts_with(b"\x89PNG"));
        // remembered (expanded) for Export with Previous, folder included
        let last = app.session.last_export.clone().unwrap();
        assert_eq!((last["format"].as_str(), last["width"].as_u64(), last.get("preset")), (Some("png"), Some(40), None));
        // a blank folder (the Export dialog's Folder field cleared) is refused with a clear message
        // instead of writing into the working directory
        let n = w.len();
        drop(w);
        let r = run_item(&mut app, "app.export", json!({"preset": "Tiny PNG", "dir": "  "}));
        assert_eq!(r.unwrap_err(), crate::control::NO_EXPORT_FOLDER);
        assert_eq!(written.lock().unwrap().len(), n, "nothing written without a folder");
    }

    #[test]
    fn select_by_submenu_and_text_prompt() {
        let mut app = app();
        let bar = menu_bar(&app);
        let edit = &bar.iter().find(|(t, _)| t == "Edit").unwrap().1;
        let Some(CommandMenuNode::Submenu { children, .. }) =
            edit.iter().find(|n| matches!(n, CommandMenuNode::Submenu { label, .. } if label == "Select by"))
        else {
            panic!("no Select by submenu")
        };
        let Some(CommandMenuNode::Item { id, params, .. }) = children.first() else { panic!() };
        let r = run_item(&mut app, id, params.clone()).unwrap();
        assert!(r["selected"].as_u64().is_some_and(|n| n > 0), "{r}");
        // the one-field prompt runs its command with the typed value
        app.session.execute("version.create", &json!({"name": "A"})).unwrap();
        crate::panels::dialogs::prompt(&mut app, "Rename Version", "Version name", "A", "version.rename", json!({"index": 0}), "name");
        if let Some(crate::state::Dialog::TextPrompt { value, .. }) = &mut app.ui.dialog {
            *value = "  Final  ".into();
        }
        let d = app.ui.dialog.take().unwrap();
        crate::panels::dialogs::confirm_dialog(&mut app, &d).unwrap();
        let id = app.session.active().unwrap();
        assert_eq!(app.session.catalog.photo(id).unwrap().versions[0].name, "Final");
    }

    #[test]
    fn help_opens_the_docs_and_merge_last_needs_photos() {
        let mut app = app();
        let opened = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let o = opened.clone();
        app.services.open_url = Some(Box::new(move |u: &str| {
            o.lock().unwrap().push(u.to_string());
            Ok(())
        }));
        run_item(&mut app, "app.help", Value::Null).unwrap();
        assert_eq!(opened.lock().unwrap().as_slice(), [crate::links::HELP]);
        // merging with the last settings needs a selection of two or more
        let first = app.session.visible()[0].0;
        app.session.execute("library.select", &json!({"ids": [first]})).unwrap();
        assert!(run_item(&mut app, "merge.hdrLast", Value::Null).is_err());
    }

    #[test]
    fn find_missing_and_locate() {
        let dir = std::env::temp_dir().join(format!("lc-ui-missing-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("a")).unwrap();
        std::fs::create_dir_all(dir.join("b")).unwrap();
        let img = li_raster::Rgba8::from_fn(16, 12, |x, y| [(x * 9) as u8, (y * 11) as u8, 50, 255]);
        let o = lightcraft_engine::export::ExportOptions { format: lightcraft_engine::export::ExportFormat::Png, ..Default::default() };
        std::fs::write(dir.join("a/one.png"), lightcraft_engine::export::encode_image(&img, &o).unwrap()).unwrap();
        let mut app = LightcraftApp::new(lightcraft_engine::Session::new().with_fs(), Default::default());
        app.session.execute("library.import", &json!({"paths": [dir.join("a").to_string_lossy()]})).unwrap();
        std::fs::rename(dir.join("a/one.png"), dir.join("b/one.png")).unwrap();
        let r = run_item(&mut app, "file.findMissing", json!({"folder": dir.join("b").to_string_lossy(), "wait": true})).unwrap();
        assert_eq!(r["found"].as_array().map(Vec::len), Some(1), "{r}");
        // Locate: an explicit file
        std::fs::rename(dir.join("b/one.png"), dir.join("one-renamed.png")).unwrap();
        let id = app.session.catalog.photos().next().unwrap().id;
        app.session.execute("library.select", &json!({"ids": [id.0]})).unwrap();
        run_item(&mut app, "photo.locate", json!({"path": dir.join("one-renamed.png").to_string_lossy()})).unwrap();
        let p = app.session.catalog.photo(id).unwrap();
        assert_eq!(p.file_name, "one-renamed.png");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn auto_tag_from_tracklog() {
        let dir = std::env::temp_dir().join(format!("lc-ui-tracklog-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let gpx = dir.join("walk.gpx");
        std::fs::write(
            &gpx,
            r#"<gpx version="1.1" xmlns="http://www.topografix.com/GPX/1/1"><trk><trkseg>
                <trkpt lat="46.0" lon="7.0"><time>2026-05-01T10:00:00Z</time></trkpt>
                <trkpt lat="46.002" lon="7.004"><time>2026-05-01T10:02:00Z</time></trkpt>
            </trkseg></trk></gpx>"#,
        )
        .unwrap();
        let mut app = app();
        let id = app.session.visible()[0].0;
        app.session.execute("library.select", &json!({"ids": [id]})).unwrap();
        app.session.execute("photo.setCaptureTime", &json!({"time": "2026-05-01T12:01:00", "each": true})).unwrap();
        app.session.execute("photo.setMeta", &json!({"gps": null})).unwrap();
        // in the Photo menu; without a file dialog (headless) it is disabled
        let photo_menu = menu_bar(&app).into_iter().find(|(t, _)| t == "Photo").unwrap().1;
        let Some(CommandMenuNode::Item { enabled, .. }) = find(&photo_menu, "photo.tagFromTracklog") else { panic!("not in the Photo menu") };
        assert!(!enabled);
        // a file without an offset asks for the camera's time zone; confirming runs the tagging
        run_item(&mut app, "photo.tagFromTracklog", json!({"path": gpx.to_string_lossy()})).unwrap();
        let Some(crate::state::Dialog::TextPrompt { value, .. }) = &mut app.ui.dialog else { panic!("no time-zone prompt") };
        *value = " +02:00 ".into();
        let d = app.ui.dialog.take().unwrap();
        let r = crate::panels::dialogs::confirm_dialog(&mut app, &d).unwrap();
        assert_eq!(r["tagged"], 1, "{r}");
        let p = app.session.catalog.photo(lightcraft_engine::catalog::PhotoId(id)).unwrap();
        assert_eq!(p.meta.gps, Some((46.001, 7.002)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn metadata_preset_menu() {
        let mut app = app();
        app.session.execute("photo.setMeta", &json!({"copyright": "© Me", "creator": "Me"})).unwrap();
        run_item(&mut app, "dialog.saveMetadataPreset", Value::Null).unwrap();
        if let Some(crate::state::Dialog::TextPrompt { value, .. }) = &mut app.ui.dialog {
            *value = "Mine".into();
        }
        let d = app.ui.dialog.take().unwrap();
        crate::panels::dialogs::confirm_dialog(&mut app, &d).unwrap();
        let bar = menu_bar(&app);
        let all: Vec<CommandMenuNode> = bar.iter().flat_map(|(_, v)| v.clone()).collect();
        let Some(CommandMenuNode::Item { id, params, .. }) = find(&all, "metadata.applyPreset") else { panic!("no preset item") };
        assert_eq!(params["name"], "Mine");
        let other = app.session.visible()[1];
        app.session.execute("library.select", &json!({"ids": [other.0]})).unwrap();
        run_item(&mut app, id, params.clone()).unwrap();
        assert_eq!(app.session.catalog.photo(other).unwrap().meta.copyright, "© Me");
    }

    #[test]
    fn shortcut_text_per_platform() {
        assert_eq!(shortcut_text("Cmd+Shift+Z", true), "⌘⇧Z");
        assert_eq!(shortcut_text("Cmd+Shift+Z", false), "Ctrl+Shift+Z");
        assert_eq!(shortcut_text("Delete", true), "⌫");
    }
}

#[cfg(test)]
#[path = "menubar/tests_enable_filters.rs"]
mod enable_filters_tests;
