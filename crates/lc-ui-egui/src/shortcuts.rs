//! Keyboard shortcuts: parse `Cmd+Shift+X` style strings and dispatch UI and engine commands.

use egui::{Key, Modifiers};
use serde_json::json;

use crate::LightcraftApp;
#[path = "shortcuts_catalog.rs"]
pub mod catalog;

/// Secondary key bindings for commands that already exist: `(shortcut, command id, params JSON)`.
/// They complement the primary shortcut declared on the command (Lightroom-desktop keys that our
/// primary keymap assigns elsewhere). Shown in Help → Keyboard Shortcuts.
pub const ALIASES: &[(&str, &str, &str)] = &[
    ("B", "album.toggleTarget", "{}"),
    ("Cmd+D", "library.selectNone", "{}"),
    ("Shift+E", "dialog.export", "{}"),
    ("Space", "view.zoomToggle", "{}"),
    ("Shift+X", "photo.flag", r#"{"flag": "reject", "advance": true}"#),
    ("Shift+P", "photo.flag", r#"{"flag": "pick", "advance": true}"#),
    ("Shift+U", "photo.flag", r#"{"flag": "none", "advance": true}"#),
    // Shift+[ / Shift+] arrive as { / } on most layouts
    ("Shift+{", "brush.featherLess", "{}"),
    ("Shift+}", "brush.featherMore", "{}"),
    // keyword set: ⌥1–⌥9 toggle the current set's keywords on the selection
    ("Alt+1", "keyword.toggleFromSet", r#"{"index": 1}"#),
    ("Alt+2", "keyword.toggleFromSet", r#"{"index": 2}"#),
    ("Alt+3", "keyword.toggleFromSet", r#"{"index": 3}"#),
    ("Alt+4", "keyword.toggleFromSet", r#"{"index": 4}"#),
    ("Alt+5", "keyword.toggleFromSet", r#"{"index": 5}"#),
    ("Alt+6", "keyword.toggleFromSet", r#"{"index": 6}"#),
    ("Alt+7", "keyword.toggleFromSet", r#"{"index": 7}"#),
    ("Alt+8", "keyword.toggleFromSet", r#"{"index": 8}"#),
    ("Alt+9", "keyword.toggleFromSet", r#"{"index": 9}"#),
    // Compositing's chord for the same shared dialog
    ("Cmd+Alt+Shift+K", "app.shortcuts", "{}"),
];

/// Keep the Library's public Delete→Backspace representation; matching is shared.
pub fn parse(s: &str) -> Option<(Modifiers, Key)> {
    let sc = li_keys::input::parse(s)?;
    Some((sc.modifiers, if sc.logical_key == Key::Delete { Key::Backspace } else { sc.logical_key }))
}
pub(crate) use li_keys::input::identity as chord_identity;
pub(crate) fn key_matches(pattern: Modifiers, key: Key, actual: Modifiers, actual_key: Key) -> bool {
    li_keys::input::key_matches(&egui::KeyboardShortcut::new(pattern, key), actual_key, actual)
}
#[cfg(test)]
fn matches(i: &egui::InputState, m: Modifiers, k: Key) -> bool {
    i.events.iter().any(|event| matches!(event, egui::Event::Key { key, pressed: true, modifiers, .. } if key_matches(m, k, *modifiers, *key)))
}

/// Labels use the same command lookup as dispatch, including UI wrappers of engine keys.
pub fn shortcut_label(command: &str) -> Option<String> {
    crate::menus::ui_commands()
        .find(|c| c.0 == command)
        .and_then(|c| c.2)
        .or_else(|| lightcraft_engine::command_specs().iter().find(|c| c.id == command).and_then(|c| c.shortcut))
        .map(|sc| crate::menubar::shortcut_text(sc, cfg!(target_os = "macos")))
}

/// Rendered labels and dispatch use the same effective primary bindings.
pub fn publish_labels(app: &LightcraftApp, ctx: &egui::Context) {
    let labels: std::collections::BTreeMap<_, _> =
        catalog::effective(app).into_iter().filter(|(b, _)| b.params.is_none()).map(|(b, key)| (b.command, key)).collect();
    ctx.data_mut(|d| d.insert_temp(egui::Id::new("library-effective-shortcuts"), std::sync::Arc::new(labels)));
}
pub fn label_in(ctx: &egui::Context, command: &str) -> Option<String> {
    match ctx.data(|d| d.get_temp::<std::sync::Arc<std::collections::BTreeMap<String, String>>>(egui::Id::new("library-effective-shortcuts"))) {
        Some(map) => map.get(command).map(|s| crate::menubar::shortcut_text(s, cfg!(target_os = "macos"))),
        None => shortcut_label(command),
    }
}

pub fn hint_in(ctx: &egui::Context, label: &str, command: &str) -> String {
    let label = li_i18n::library::t(label);
    label_in(ctx, command).map_or_else(|| label.to_string(), |key| format!("{label} ({key})"))
}

fn keyboard_blocked(app: &LightcraftApp, ctx: &egui::Context) -> bool {
    !ctx.input(|input| input.focused) || app.host_modal
        || egui::Popup::is_any_open(ctx)
        // application dialogs are modal: they own their keys (text editing, Esc), and photo
        // shortcuts must not act on the grid behind them (upstream LightCraft e1267a7)
        || app.ui.dialog.is_some()
        || app.ui.people.queue.is_some()
        || app.ui.people.finder.is_some()
        || app.ui.people.merge.is_some()
}

/// The pointer coming onto the photo takes the keyboard back from a panel widget (a value field
/// left open, a Tab-focused control), so shortcuts act on the photo again (Greycard note 064).
/// This runs before the panels draw, so an open value field sees the blur and commits as on a
/// click elsewhere. Only on entry: a guide focused on the photo keeps its keys.
fn take_keys_on_entry(app: &LightcraftApp, ctx: &egui::Context, blocked: bool) {
    let on_photo = (app.ui.fullscreen || matches!(app.ui.view, crate::state::ViewMode::Detail))
        && app.canvas_rect.is_some_and(|r| ctx.rect_contains_pointer(egui::LayerId::background(), r));
    let was = ctx.data_mut(|d| std::mem::replace(d.get_temp_mut_or_default::<bool>(egui::Id::new("pointerOnPhoto")), on_photo));
    if on_photo
        && !was
        && !blocked
        && !crate::panels::detail::guided::focused(app, ctx)
        && let Some(focused) = ctx.memory(|m| m.focused())
    {
        ctx.memory_mut(|m| m.surrender_focus(focused));
    }
}

/// Whether the photo is shown on its own beside the panels, where the canvas tools act.
fn in_detail(app: &LightcraftApp) -> bool {
    app.ui.view == crate::state::ViewMode::Detail && !app.ui.fullscreen
}

/// The right panel whose tool is on screen and so owns the keys it shares with the library. `ui.right` itself
/// is saved and outlives its view, so outside the single-photo view there is none; except Edit while its
/// layer list, which shows beside every view, has the focus.
fn tool_panel(app: &LightcraftApp) -> crate::state::RightPanel {
    use crate::state::RightPanel as R;
    let layer_list = app.ui.right == R::Edit && app.ui.layer_bar_focus && !app.ui.fullscreen;
    if in_detail(app) || layer_list { app.ui.right } else { R::None }
}

pub fn handle(app: &mut LightcraftApp, ctx: &egui::Context) {
    // Space held over a tool ends when the key is up, whoever has the keyboard by then
    crate::space_hand::tick(app, ctx);
    let blocked = keyboard_blocked(app, ctx);
    take_keys_on_entry(app, ctx, blocked);
    if blocked {
        return;
    }
    crate::panels::layer_bar::keyboard(app, ctx);
    // Focused guides own their activation keys; Delete still follows the command binding.
    let guide_focused = crate::panels::detail::guided::focused(app, ctx);
    if ctx.egui_wants_keyboard_input() && !guide_focused {
        return;
    }
    if !ctx.input(|i| i.events.iter().any(|event| matches!(event, egui::Event::Key { pressed: true, .. }))) {
        return;
    }
    let table: Vec<_> = catalog::effective(app)
        .into_iter()
        .filter_map(|(binding, chord)| {
            if app.native_shortcuts.contains(&chord) || app.host_session.as_ref().is_some_and(|h| !h.allows(&binding.command)) {
                return None;
            }
            let id = binding.command.as_str();
            // Held Original and row-aware grid navigation keep ownership of their events.
            if binding.params.is_none()
                && (id == "view.showOriginal"
                    || id.starts_with("grid.")
                    || (!app.ui.fullscreen
                        && matches!(app.ui.view, crate::state::ViewMode::PhotoGrid | crate::state::ViewMode::SquareGrid)
                        && matches!(id, "library.next" | "library.previous")))
            {
                return None;
            }
            let shortcut = li_keys::input::parse(&chord)?;
            if guide_focused && shortcut.modifiers == Modifiers::NONE && matches!(shortcut.logical_key, Key::Space | Key::Enter) {
                return None;
            }
            // Esc that just took a text field's focus away is the field's (it gives the edit up):
            // it runs no command, and stays in the input for the field to see
            if app.text_focus && shortcut.logical_key == Key::Escape {
                return None;
            }
            Some((binding, shortcut))
        })
        .collect();
    use crate::panels::compare;
    // rating/flag/label keys: in Compare/Survey they act on the active photo only; Shift+key or
    // Auto Advance then moves on (next candidate in Compare, next photo elsewhere)
    let cull = |app: &mut LightcraftApp, id: &str, mut params: serde_json::Value, advance: bool| {
        compare::target_active(app, &mut params);
        match app.run(id, params) {
            Ok(result) => {
                if advance || app.ui.auto_advance {
                    compare::advance(app);
                }
                result.get("changed").and_then(serde_json::Value::as_u64).unwrap_or(0) > 0
            }
            Err(e) => {
                app.toast_error(ctx, e);
                false
            }
        }
    };
    // a held Space repeats: it toggles the zoom (or takes the hand) once per press
    let mut space_fresh = ctx.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Key { key: Key::Space, pressed: true, repeat: false, .. })));
    // Shared ordered consumption; a newly opened modal owns every later event.
    while !keyboard_blocked(app, ctx) && (!ctx.egui_wants_keyboard_input() || guide_focused) {
        let Some((binding, key)) = li_keys::input::take_pressed(ctx, &table) else {
            break;
        };
        let f = binding.command;
        // Toggle Zoom on Space, as its alias or as the user's own binding: the same hand and the
        // same once-per-press
        let space_zoom = f == "view.zoomToggle" && key == Key::Space;
        if space_zoom && !std::mem::take(&mut space_fresh) {
            continue;
        }
        if let Some(params) = binding.params.or_else(|| space_zoom.then(|| json!({}))) {
            let id = f.as_str();
            // Space pauses / resumes a slideshow
            if id == "view.zoomToggle"
                && let Some((interval, _, paused)) = app.ui.slideshow
            {
                let now = ctx.input(|i| i.time);
                app.ui.slideshow = Some((interval, now + interval, !paused));
                app.toast(ctx, if paused { "Slideshow resumed" } else { "Slideshow paused" });
                continue;
            }
            // in the library grid, Space opens the active photo in Detail, as in Lightroom Classic
            // (upstream #4417); there it toggles the zoom again. Z, Toggle Zoom's own key, keeps toggling.
            if space_zoom
                && matches!(app.ui.view, crate::state::ViewMode::PhotoGrid | crate::state::ViewMode::SquareGrid)
                && !app.ui.fullscreen
                && app.session.active().is_some()
            {
                // fitted to the window, whatever the zoom was left at (it is shared with Detail)
                app.ui.zoom = crate::state::Zoom::Fit;
                let _ = app.run("view.detail", json!({}));
                continue;
            }
            // over a tool on the photo, held Space is the view's hand; a tap toggles on its release
            if space_zoom && crate::space_hand::begin(app, ctx) {
                continue;
            }
            // flag/rate aliases (Shift+X…) go through the culling path: active photo in Compare/Survey,
            // `advance` moves to the next candidate there
            if matches!(id, "photo.flag" | "photo.rate" | "photo.label") {
                let mut params = params;
                let advance = params.get("advance").and_then(serde_json::Value::as_bool).unwrap_or(false);
                if let Some(o) = params.as_object_mut() {
                    o.remove("advance");
                }
                cull(app, id, params, advance);
            } else if let Err(e) = app.run(id, params) {
                // an export that can't start (e.g. no folder) says why instead of doing nothing
                app.toast(ctx, e);
            }
            continue;
        }
        let right = tool_panel(app);
        if let Some(rest) = f.strip_prefix("rate:") {
            let (n, adv) = rest.split_once(':').unwrap_or(("0", "0"));
            let changed = cull(app, "photo.rate", json!({"rating": n.parse::<u8>().unwrap_or(0)}), adv == "1");
            let label = if n == "0" { "Rating cleared".to_string() } else { li_i18n::tr_format!("Rated {}", "★".repeat(n.parse().unwrap_or(0))) };
            if changed {
                app.toast(ctx, label);
            }
        } else if let Some(l) = f.strip_prefix("label:") {
            cull(app, "photo.label", json!({"label": l}), false);
        } else if f == "view.softProof" && matches!(app.ui.view, crate::state::ViewMode::PhotoGrid | crate::state::ViewMode::SquareGrid) {
            // S in a grid: expand / collapse the stack (Lightroom's Library binding)
            let _ = app.run("stack.toggle", json!({}));
        } else if compare::culling(app) && (f == "library.next" || f == "library.previous") {
            let d = if f == "library.next" { 1 } else { -1 };
            let _ = if app.ui.view == crate::state::ViewMode::Compare { compare::compare_step(app, d) } else { compare::survey_step(app, d) };
        } else if matches!(f.as_str(), "photo.pick" | "photo.reject" | "photo.unflag") && right != crate::state::RightPanel::Crop {
            if !cull(app, &f, json!({}), false) {
                continue;
            }
            match f.as_str() {
                "photo.pick" => app.toast(ctx, "Flagged as Pick"),
                "photo.reject" => app.toast(ctx, "Flagged as Reject"),
                _ => app.toast(ctx, "Unflagged"),
            }
        } else {
            if f == "tool.erase" {
                crate::panels::detail::mask_tools::take_eraser(app, ctx);
                continue;
            }
            if f == "tool.brush" {
                app.ui.mask.brush_mode = crate::mask_ui::BrushMode::Add;
            }
            // in the full-screen preview (no panels) I cycles the info overlay instead
            if f == "panel.info" && app.ui.fullscreen {
                let _ = app.run("view.infoOverlay", json!({}));
                continue;
            }
            // Delete acts on what's being edited: the active mask in the Masking panel; never the
            // photo while retouching (spots are removed from their own panel). Only a tool that is on
            // screen takes it: otherwise it is the photo's, in the grids and the full-screen preview too.
            if f == "photo.delete" {
                use crate::state::RightPanel as R;
                match right {
                    R::Crop if app.ui.tool == "guidedUpright" => {
                        if let Some((photo, index)) = app.ui.selected_guide.take()
                            && let Some(active) = app.session.active().filter(|id| id.0 == photo)
                            && let Some(develop) = app.session.develop_of(active)
                            && index < develop.geometry.guides.len()
                        {
                            let guides: Vec<[f64; 4]> = develop
                                .geometry
                                .guides
                                .iter()
                                .enumerate()
                                .filter(|(i, _)| *i != index)
                                .map(|(_, (a, b))| [a.x, a.y, b.x, b.y])
                                .collect();
                            if let Err(error) = app.run("geometry.guides", json!({"guides": guides})) {
                                app.toast_error(ctx, error);
                            }
                        }
                        continue;
                    }
                    R::Masking => {
                        if app.session.active_mask.is_some() {
                            let _ = app.run("mask.delete", json!({}));
                        }
                        continue;
                    }
                    R::Edit if app.session.active_mask.is_some() => {
                        app.ui.deleting_layer = app.session.active_mask;
                        continue;
                    }
                    R::Remove => {
                        if app.session.active_spot.is_some() {
                            let _ = app.run("spot.delete", json!({}));
                        }
                        continue;
                    }
                    R::RedEye => continue,
                    _ => {}
                }
                if crate::menus::confirm_delete(app) {
                    continue;
                }
            }
            // X is both reject (library) and swap crop aspect (crop tool)
            if f == "photo.reject" && right == crate::state::RightPanel::Crop {
                let _ = app.run("crop.rotateAspect", json!({}));
                continue;
            }
            if f == "crop.rotateAspect" && right != crate::state::RightPanel::Crop {
                continue;
            }
            // A is both Visualize Spots and the crop aspect lock: in the grids and the full-screen
            // preview neither tool is on screen, so neither runs
            if f == "view.visualizeSpots" && !in_detail(app) {
                continue;
            }
            // / refreshes the selected spot's source in the Remove tool (the filmstrip elsewhere)
            if f == "view.filmstrip" && right == crate::state::RightPanel::Remove && app.session.active_spot.is_some() {
                let _ = app.run("spot.refreshSource", json!({}));
                continue;
            }
            // Shift+O cycles the mask overlay colour while masking (the crop overlay elsewhere)
            if f == "view.cropOverlay" && matches!(right, crate::state::RightPanel::Masking | crate::state::RightPanel::Edit) {
                let _ = app.run("view.maskOverlayColor", json!({}));
                continue;
            }
            // while cropping: O cycles the guides, Shift+O their orientation, A locks the aspect
            if right == crate::state::RightPanel::Crop {
                let crop_key = match f.as_str() {
                    "view.maskOverlay" => Some(("view.cropOverlay", json!({}))),
                    "view.cropOverlay" => Some(("view.cropOverlayOrientation", json!({}))),
                    "view.visualizeSpots" => Some(("crop.aspect", json!({"aspect": "toggle"}))),
                    _ => None,
                };
                if let Some((cmd, p)) = crop_key {
                    let _ = app.run(cmd, p);
                    continue;
                }
            }
            let result = match app.run(&f, json!({})) {
                Ok(result) => result,
                Err(e) => {
                    app.toast_error(ctx, e);
                    continue;
                }
            };
            if matches!(f.as_str(), "photo.pick" | "photo.reject" | "photo.unflag")
                && result.get("changed").and_then(serde_json::Value::as_u64).unwrap_or(0) == 0
            {
                continue;
            }
            match f.as_str() {
                "photo.pick" => app.toast(ctx, "Flagged as Pick"),
                "photo.reject" => app.toast(ctx, "Flagged as Reject"),
                "photo.unflag" => app.toast(ctx, "Unflagged"),
                "edit.undo" => app.toast(ctx, "Undo"),
                "edit.redo" => app.toast(ctx, "Redo"),
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn bugfix_develop_failed_rating_never_shows_success() {
        let mut app = LightcraftApp::new(lightcraft_engine::Session::new(), Default::default());
        let ctx = egui::Context::default();
        let mut out = ctx.run_ui(
            egui::RawInput {
                events: vec![egui::Event::Key { key: Key::Num3, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE }],
                ..Default::default()
            },
            |ui| handle(&mut app, ui.ctx()),
        );
        out.textures_delta.clear();
        let text = &app.ui.toast.as_ref().expect("failure is explained").0;
        assert!(!text.starts_with("Rated"), "{text}");
    }

    #[test]
    fn bugfix_develop_classic_keymap() {
        for (command, chord) in [
            ("view.detail", "E"),
            ("view.develop", "D"),
            ("view.compare", "C"),
            ("panel.crop", "R"),
            ("panel.remove", "Q"),
            ("tool.brush", "K"),
            ("view.lightsOut", "L"),
            ("dialog.export", "Cmd+Shift+E"),
            ("photo.editInExternal", "Cmd+E"),
            ("dialog.syncSettings", "Cmd+Shift+S"),
        ] {
            assert_eq!(crate::menus::ui_commands().find(|c| c.0 == command).and_then(|c| c.2), Some(chord), "{command}");
        }
    }

    #[test]
    fn bugfix_develop_effective_chords_have_one_action() {
        // Windows/Linux publish Ctrl as both physical Control and logical Command.
        for modifiers in [Modifiers::CTRL | Modifiers::COMMAND, Modifiers::CTRL | Modifiers::COMMAND | Modifiers::SHIFT] {
            for key in [Key::H, Key::E, Key::S] {
                let ctx = egui::Context::default();
                let mut output = ctx.run_ui(
                    egui::RawInput {
                        events: vec![egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }],
                        ..Default::default()
                    },
                    |ui| {
                        let fired: Vec<_> = crate::menus::ui_commands()
                            .filter(|c| c.2.and_then(parse).is_some_and(|(m, k)| ui.input(|i| matches(i, m, k))))
                            .map(|c| c.0)
                            .collect();
                        assert!(fired.len() <= 1, "{modifiers:?} {key:?}: {fired:?}");
                    },
                );
                output.textures_delta.clear();
            }
        }
    }

    #[test]
    fn delete_means_the_backspace_key() {
        assert_eq!(parse("Delete"), Some((Modifiers::NONE, Key::Backspace)));
        assert_eq!(parse("Cmd+Delete"), Some((Modifiers::COMMAND, Key::Backspace)));
    }
    use super::*;

    #[test]
    fn parses_shortcuts() {
        let (m, k) = parse("Cmd+Shift+Z").unwrap();
        assert!(m.command && m.shift && !m.alt);
        assert_eq!(k, Key::Z);
        assert_eq!(parse("Right").unwrap().1, Key::ArrowRight);
        assert_eq!(parse("\\").unwrap().1, Key::Backslash);
        // every declared shortcut parses
        for (id, _, sc, _) in crate::menus::ui_commands() {
            if let Some(sc) = sc {
                assert!(parse(sc).is_some(), "{id}: {sc}");
            }
        }
        for c in lightcraft_engine::command_specs() {
            if let Some(sc) = c.shortcut {
                assert!(parse(sc).is_some(), "{}: {sc}", c.id);
            }
        }
    }

    #[test]
    fn aliases_parse_and_target_existing_commands() {
        let ui: Vec<&str> = crate::menus::ui_commands().map(|c| c.0).collect();
        for (sc, id, params) in ALIASES {
            assert!(parse(sc).is_some(), "{id}: {sc}");
            assert!(ui.contains(id) || lightcraft_engine::find_command(id).is_some(), "alias {sc} → unknown command {id}");
            assert!(serde_json::from_str::<serde_json::Value>(params).is_ok(), "alias {sc}: bad params");
        }
    }

    /// Engine commands that intentionally share a key and are disambiguated by context in [`handle`].
    const CONTEXTUAL: &[(&str, &str)] = &[("photo.reject", "crop.rotateAspect")];

    /// No key fires two different actions (a UI command may shadow the engine command it wraps).
    #[test]
    fn no_conflicting_bindings() {
        let mut ui: Vec<((Modifiers, Key), String)> = Vec::new();
        for (id, _, sc, _) in crate::menus::ui_commands() {
            if let Some(k) = sc.and_then(parse) {
                ui.push((k, id.to_string()));
            }
        }
        for (sc, id, _) in ALIASES {
            ui.push((parse(sc).unwrap(), format!("alias {id}")));
        }
        let mut engine: Vec<((Modifiers, Key), &str)> = Vec::new();
        for c in lightcraft_engine::command_specs() {
            if let Some(k) = c.shortcut.and_then(parse) {
                engine.push((k, c.id));
            }
        }
        for (sc, id, _) in ALIASES {
            let k = parse(sc).unwrap();
            assert!(!engine.iter().any(|(k2, _)| *k2 == k), "alias {sc} ({id}) shadows an engine shortcut");
        }
        for (i, (k, a)) in ui.iter().enumerate() {
            for (k2, b) in &ui[i + 1..] {
                assert!(k != k2, "{a} and {b} share a key");
            }
        }
        for (i, (k, a)) in engine.iter().enumerate() {
            for (k2, b) in &engine[i + 1..] {
                let contextual = CONTEXTUAL.iter().any(|(x, y)| (x == a && y == b) || (x == b && y == a));
                assert!(k != k2 || contextual, "{a} and {b} share a key");
            }
        }
    }
}

#[cfg(test)]
mod catalog_tests {
    use super::*;

    fn frame(app: &mut LightcraftApp, events: Vec<egui::Event>) -> egui::Context {
        let ctx = egui::Context::default();
        let mut output = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| handle(app, ui.ctx()));
        output.textures_delta.clear();
        ctx
    }
    fn press(key: Key, modifiers: Modifiers) -> egui::Event {
        egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }
    }

    /// The demo library with its first photo active, shown in `view` with `right` as the saved right panel.
    fn library_in(view: crate::state::ViewMode, right: crate::state::RightPanel) -> LightcraftApp {
        let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Default::default());
        app.ui.view = view;
        app.ui.right = right;
        app
    }

    /// With no tool on screen, Delete (and ⌫) is still the photo's: in the grids, in a comparison and in
    /// the full-screen preview.
    #[test]
    fn delete_asks_to_delete_the_photo_when_no_tool_is_on_screen() {
        use crate::state::{Dialog, RightPanel as R, ViewMode as V};
        for view in [V::PhotoGrid, V::SquareGrid, V::Compare, V::Survey] {
            for right in [R::Edit, R::Masking, R::Remove, R::RedEye, R::Crop] {
                for key in [Key::Delete, Key::Backspace] {
                    let mut app = library_in(view, right);
                    frame(&mut app, vec![press(key, Modifiers::NONE)]);
                    let ids = vec![app.session.active().unwrap().0];
                    assert_eq!(app.ui.dialog, Some(Dialog::ConfirmDelete { count: 1, ids, disk: false }), "{view:?} with {right:?}, {key:?}");
                }
            }
        }
        let mut app = library_in(V::Detail, R::Masking);
        app.ui.fullscreen = true;
        frame(&mut app, vec![press(Key::Delete, Modifiers::NONE)]);
        assert!(matches!(app.ui.dialog, Some(Dialog::ConfirmDelete { count: 1, .. })), "the full-screen preview shows no tool");
    }

    /// With the tool on screen Delete still belongs to it: no mask, spot or guide is selected, so nothing happens.
    #[test]
    fn delete_stays_with_the_tool_in_the_single_photo_view() {
        use crate::state::{RightPanel as R, ViewMode as V};
        for right in [R::Masking, R::Remove, R::RedEye] {
            let mut app = library_in(V::Detail, right);
            frame(&mut app, vec![press(Key::Delete, Modifiers::NONE)]);
            assert_eq!(app.ui.dialog, None, "{right:?}");
            assert!(!app.session.catalog.photo(app.session.active().unwrap()).unwrap().deleted, "{right:?}");
        }
    }

    /// X rejects in the grid even though the saved panel is Crop (where it swaps the crop's aspect).
    #[test]
    fn x_rejects_in_the_grid_whatever_the_saved_right_panel() {
        let mut app = library_in(crate::state::ViewMode::PhotoGrid, crate::state::RightPanel::Crop);
        app.run("photo.unflag", json!({})).unwrap();
        frame(&mut app, vec![press(Key::X, Modifiers::NONE)]);
        assert_eq!(app.session.catalog.photo(app.session.active().unwrap()).unwrap().flag, lightcraft_catalog::Flag::Reject);
    }

    /// A does not trigger Visualize Spots or the crop aspect lock in the grids or the full-screen preview:
    /// the hidden tool state is left unchanged.
    #[test]
    fn a_leaves_hidden_tool_state_unchanged_outside_single_photo_view() {
        use crate::state::{RightPanel as R, ViewMode as V};
        for view in [V::PhotoGrid, V::SquareGrid, V::Compare, V::Survey] {
            for right in [R::Crop, R::Edit, R::None, R::Masking] {
                let mut app = library_in(view, right);
                let spots_before = app.ui.visualize_spots;
                frame(&mut app, vec![press(Key::A, Modifiers::NONE)]);
                assert_eq!(app.ui.right, right, "view {view:?}, right {right:?}");
                assert_eq!(app.ui.visualize_spots, spots_before, "view {view:?}");
            }
        }
        let mut app = library_in(V::Detail, R::Crop);
        app.ui.fullscreen = true;
        let spots_before = app.ui.visualize_spots;
        frame(&mut app, vec![press(Key::A, Modifiers::NONE)]);
        assert_eq!(app.ui.right, R::Crop, "full screen preview keeps saved right");
        assert_eq!(app.ui.visualize_spots, spots_before);
    }

    #[test]
    fn library_aliases_order_conflicts_and_modal_ownership() {
        let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Default::default());
        app.ui.right = crate::state::RightPanel::Edit;
        app.ui.view = crate::state::ViewMode::Detail;
        app.shortcut_overrides.insert("library::__profile".into(), "Capture One".into());
        let ctx = frame(&mut app, vec![press(Key::E, Modifiers::NONE), press(Key::B, Modifiers::NONE)]);
        assert_eq!(app.ui.tool, "brush");
        assert_ne!(app.ui.mask.brush_mode, crate::mask_ui::BrushMode::Erase, "B must run after E in event order");
        assert!(ctx.input(|i| i.events.is_empty()));
        app.shortcut_overrides.insert("library::view.maskOverlay".into(), "control+shift+semicolon".into());
        let before = app.ui.mask_overlay;
        if cfg!(target_os = "macos") {
            frame(&mut app, vec![press(Key::Colon, Modifiers::CTRL | Modifiers::COMMAND | Modifiers::SHIFT)]);
            assert_eq!(app.ui.mask_overlay, before, "Control+Command must not match Control alone on Mac");
        }
        let control = if cfg!(target_os = "macos") { Modifiers::CTRL } else { Modifiers::CTRL | Modifiers::COMMAND };
        frame(&mut app, vec![press(Key::Colon, control | Modifiers::SHIFT)]);
        assert_ne!(app.ui.mask_overlay, before, "lowercase aliases and shifted logical punctuation must dispatch");
        app.shortcut_overrides.insert("library::tool.linear".into(), "control+z".into());
        if !cfg!(target_os = "macos") {
            assert!(!catalog::effective(&app).iter().any(|(b, _)| b.key == "library::tool.linear"));
        }
        app.shortcut_overrides.insert("library::view.maskOverlay".into(), "O".into());
        let before = app.ui.mask_overlay;
        let ctx = frame(&mut app, vec![press(Key::E, Modifiers::COMMAND | Modifiers::SHIFT), press(Key::O, Modifiers::NONE)]);
        assert!(app.ui.dialog.is_some(), "export opens a modal");
        assert_eq!(app.ui.mask_overlay, before, "the later key belongs to the modal");
        assert!(ctx.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Key { key: Key::O, pressed: true, .. }))));
    }

    #[test]
    fn library_catalog_and_adapter_parity() {
        let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Default::default());
        for parent in ["Lightroom", "Capture One"] {
            app.shortcut_overrides.insert("library::__profile".into(), parent.into());
            for (binding, chord) in catalog::effective(&app) {
                let (mods, key) = parse(&chord).unwrap();
                let shared = li_keys::input::parse(&chord).unwrap();
                assert_eq!(chord_identity(mods, key), li_keys::input::identity(shared.modifiers, shared.logical_key), "{}", binding.command);
            }
        }
        for key in Key::ALL {
            let (mods, library_key) = parse(key.name()).unwrap();
            assert_eq!(chord_identity(mods, library_key), li_keys::input::identity(Modifiers::NONE, *key));
        }
    }

    #[test]
    fn library_real_dispatch_sample() {
        let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Default::default());
        app.ui.right = crate::state::RightPanel::Edit;
        app.ui.view = crate::state::ViewMode::Detail;
        let ctx = egui::Context::default();
        let mut samples = Vec::new();
        for n in 0..25 {
            let before = app.ui.mask_overlay;
            let start = std::time::Instant::now();
            let mut output = ctx.run_ui(
                egui::RawInput {
                    events: vec![egui::Event::Key { key: Key::O, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE }],
                    ..Default::default()
                },
                |ui| handle(&mut app, ui.ctx()),
            );
            let elapsed = start.elapsed();
            output.textures_delta.clear();
            assert_ne!(app.ui.mask_overlay, before);
            if n >= 5 {
                samples.push(elapsed);
            }
        }
        samples.sort();
        eprintln!("Library CPU key-event frame: median={:?}, min={:?}, max={:?}, n={}", samples[10], samples[0], samples[19], samples.len());
    }
}
