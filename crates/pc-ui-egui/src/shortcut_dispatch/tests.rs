//! #127: every shortcut the UI displays (menu items, shell commands, tool tooltips) dispatches its
//! command, or the item is visibly disabled with a reason — through the whole app, with a
//! realistic layered document, from the places focus usually is.

use egui::accesskit::Role;
use egui::{Key, Modifiers, PointerButton, Pos2, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use photocraft_doc::LayerContent;
use serde_json::json;

use super::{Focus, Outcome, bindings, set_dry_run, take_log};
use crate::PhotocraftApp;
use crate::state::Tool;
use li_keys::input::parse;

/// Background, a filled pixel layer "paint" (active, with a selection), a type layer and a group
/// holding a layer: what a real layout PSD looks like.
fn realistic() -> photocraft_engine::Session {
    let mut s = photocraft_engine::Session::new();
    s.execute("file.new", json!({"width": 240, "height": 160})).unwrap();
    s.execute("layer.new.layer", json!({"name": "in-group"})).unwrap();
    s.execute("layer.groupLayers", json!({"name": "group"})).unwrap();
    s.execute("type.create", json!({"x": 20, "y": 60, "text": "Hello"})).unwrap();
    let paint = s.execute("layer.new.layer", json!({"name": "paint"})).unwrap()["layer"].as_u64().unwrap();
    s.execute("select.rect", json!({"x": 20, "y": 20, "width": 80, "height": 60})).unwrap();
    s.execute("edit.fill", json!({"color": "#3070c0"})).unwrap();
    s.execute("layer.select", json!({"layer": paint})).unwrap();
    s
}

fn services() -> crate::Services {
    // Saving is available in the app (an exporter is installed); nothing is written here.
    crate::Services { export: Some(std::sync::Arc::new(|_, _, _| Err("tests don't write files".into()))), ..Default::default() }
}

fn harness() -> Harness<'static, PhotocraftApp> {
    harness_with(realistic())
}

fn harness_with(session: photocraft_engine::Session) -> Harness<'static, PhotocraftApp> {
    let mut h = Harness::builder().with_size(vec2(1440.0, 900.0)).with_max_steps(64).build_eframe(move |cc| {
        PhotocraftApp::setup_context(&cc.egui_ctx, Default::default());
        PhotocraftApp::new(session, services())
    });
    h.run_steps(8);
    h
}

/// The platform's modifiers for a shortcut's: `Cmd` is ⌘ on the Mac and Ctrl elsewhere, as
/// egui-winit reports them (`command` plus the physical key).
fn platform(m: Modifiers) -> Modifiers {
    let mut out = Modifiers { alt: m.alt, shift: m.shift, ctrl: m.ctrl, ..Default::default() };
    if m.command {
        out.command = true;
        if cfg!(target_os = "macos") {
            out.mac_cmd = true;
        } else {
            out.ctrl = true;
        }
    }
    out
}

fn press(h: &mut Harness<'_, PhotocraftApp>, sc: &str) {
    let sc = parse(sc).unwrap_or_else(|| panic!("unparsable shortcut {sc}"));
    let m = platform(sc.modifiers);
    h.event(egui::Event::ModifiersChanged(m));
    h.event(egui::Event::Key { key: sc.logical_key, physical_key: None, pressed: true, repeat: false, modifiers: m });
    h.event(egui::Event::Key { key: sc.logical_key, physical_key: None, pressed: false, repeat: false, modifiers: m });
    h.event(egui::Event::ModifiersChanged(Modifiers::NONE));
    h.run_steps(2);
}

fn click(h: &mut Harness<'_, PhotocraftApp>, at: Pos2) {
    h.hover_at(at);
    h.run_steps(1);
    h.event(egui::Event::PointerButton { pos: at, button: PointerButton::Primary, pressed: true, modifiers: Modifiers::NONE });
    h.run_steps(1);
    h.event(egui::Event::PointerButton { pos: at, button: PointerButton::Primary, pressed: false, modifiers: Modifiers::NONE });
    h.run_steps(3);
}

fn active_name(h: &Harness<'_, PhotocraftApp>) -> String {
    let st = h.state().session.active().unwrap();
    st.active_layer.and_then(|id| st.doc.layer(id)).map(|l| l.name.clone()).unwrap_or_default()
}

/// Where focus is when the shortcut is pressed.
#[derive(Clone, Copy, Debug)]
enum Place {
    /// The pointer over the canvas, nothing focused.
    Canvas,
    /// Just after clicking the "paint" row in the Layers panel.
    LayersRow,
    /// Just after clicking into the Layers panel's Opacity field (a text field now).
    OpacityField,
    /// A non-text widget focused (Shift+Tab retains egui's reverse traversal).
    FocusedWidget,
}

fn put_focus(h: &mut Harness<'_, PhotocraftApp>, place: Place) {
    match place {
        Place::Canvas => {
            let c = h.state().last_canvas_rect.center();
            h.hover_at(c);
            h.run_steps(2);
        }
        Place::LayersRow => {
            h.get_by_role_and_label(Role::Button, "paint").scroll_to_me();
            h.run_steps(4);
            let row = h.get_by_role_and_label(Role::Button, "paint").rect();
            click(h, row.center() + vec2(row.width() / 4.0, 0.0));
            assert_eq!(active_name(h), "paint");
        }
        Place::OpacityField => {
            // The Layers panel's Opacity field: the DragValue in the right dock reading 100.
            let layers = crate::dock::last_rects(&h.ctx).into_iter().find(|(g, _)| *g == crate::dock::Group::Layers).expect("Layers drawn").1;
            let at = h
                .query_all_by_role(Role::SpinButton)
                .map(|n| n.rect())
                .filter(|r| layers.contains(r.center()))
                .min_by(|a, b| a.center().y.total_cmp(&b.center().y))
                .expect("Layers opacity field")
                .center();
            click(h, at);
            assert_eq!(Focus::of(&h.ctx), Focus::Text, "clicking a value field edits it");
        }
        Place::FocusedWidget => {
            h.event(egui::Event::Key { key: Key::Tab, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::SHIFT });
            h.run_steps(2);
            assert_eq!(Focus::of(&h.ctx), Focus::Widget, "Shift+Tab focused a widget");
        }
    }
    take_log(&h.ctx);
}

/// Is `bound` the same action as the menu item `shown`? (Window › Layers is `window.panel.layers`
/// in the catalogue and `window.toggle.layers` in the shell.)
fn same(shown: &str, bound: &str) -> bool {
    shown == bound || crate::menus::panel_alias(shown) == Some(bound) || crate::menus::panel_alias(bound) == Some(shown)
}

/// Every shortcut shown in the menus (and the shell's unlisted ones), with whether it is live.
fn displayed(app: &PhotocraftApp) -> Vec<(String, String, bool)> {
    let mut v: Vec<(String, String, bool)> = crate::menus::menu_items(app)
        .into_iter()
        .filter(|i| i.id != "---")
        .filter_map(|i| Some((i.id.clone(), i.shortcut?, crate::menus::is_live(&i.id))))
        .collect();
    for (id, _, menu, sc) in crate::menus::UI_COMMANDS {
        if let Some(sc) = sc
            && menu.is_empty()
        {
            v.push((id.to_string(), sc.to_string(), true));
        }
    }
    v
}

#[test]
fn every_displayed_shortcut_is_bound_to_its_item() {
    let h = harness();
    let app = h.state();
    let table = bindings(app);
    let mut broken = Vec::new();
    for (id, sc, live) in displayed(app) {
        let parsed = parse(&sc).unwrap_or_else(|| panic!("{id}: unparsable {sc}"));
        let owner = table.iter().find(|(_, b)| *b == parsed).map(|(o, _)| o.clone());
        match owner {
            Some(o) if same(&id, &o) => {}
            _ if !live => {
                // Not implemented yet: shown greyed (the parity report tracks these).
                let item = crate::menus::menu_items(app).into_iter().find(|i| i.id == id);
                assert!(item.is_none_or(|i| !i.enabled), "{id} isn't live but shows enabled");
            }
            o => broken.push(format!("{id} shows {sc} but it is bound to {o:?}")),
        }
    }
    assert!(broken.is_empty(), "{} displayed shortcuts don't reach their item:\n{}", broken.len(), broken.join("\n"));
}

/// Press every displayed shortcut from each place focus usually is: each dispatches its command,
/// or the menu shows it disabled and the press reports why. (Dry run: File › Exit, Open, Help
/// links… resolve and check enablement without running.)
#[test]
fn every_displayed_shortcut_dispatches_from_where_focus_usually_is() {
    let mut failures = Vec::new();
    for place in [Place::Canvas, Place::LayersRow, Place::FocusedWidget, Place::OpacityField] {
        let mut h = harness();
        set_dry_run(&h.ctx, true);
        put_focus(&mut h, place);
        let focus = Focus::of(&h.ctx);
        let items = crate::menus::menu_items(h.state());
        for (id, sc, live) in displayed(h.state()) {
            if !live {
                continue;
            }
            // Dry-run prevents commands, but native keys such as Tab still move field focus.
            // Every chord must start at the real place this case claims to exercise.
            if Focus::of(&h.ctx) != focus {
                put_focus(&mut h, place);
            }
            assert_eq!(Focus::of(&h.ctx), focus, "{place:?}: restore intended focus before {sc} ({id})");
            let parsed = parse(&sc).unwrap();
            press(&mut h, &sc);
            let log = take_log(&h.ctx);
            if !focus.allows(&parsed) {
                // A focused text field keeps typing / editing keys: nothing may fire.
                if !log.is_empty() {
                    failures.push(format!("{place:?}: {sc} ({id}) fired {log:?} into a focused field"));
                }
                continue;
            }
            let enabled = items.iter().find(|i| i.id == id).map_or_else(|| crate::menus::is_enabled(h.state(), &id), |i| i.enabled);
            match log.as_slice() {
                [(bound, Outcome::Ran)] if same(&id, bound) && enabled => {}
                [(bound, Outcome::Disabled(why))] if same(&id, bound) && !enabled && !why.is_empty() => {}
                other => failures.push(format!("{place:?}: {sc} ({id}, menu enabled: {enabled}) -> {other:?}")),
            }
        }
        // Tool letters from the tools panel tooltips ("Brush Tool  (B)").
        if !matches!(focus, Focus::Text) {
            for t in Tool::ALL.into_iter().filter(|t| t.key() != '\0') {
                h.state_mut().ui.tool = if t.key() == 'H' { Tool::Move } else { Tool::Hand };
                press(&mut h, &t.key().to_string());
                if h.state().ui.tool.key() != t.key() {
                    failures.push(format!("{place:?}: tool key {} left {:?}", t.key(), h.state().ui.tool));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{} shortcut failures:\n{}", failures.len(), failures.join("\n"));
}

/// The common shortcuts really run (not a dry run) in the layered document after clicking around
/// the panels: the user report was "shortcut keys don't do anything".
#[test]
fn common_shortcuts_work_after_clicking_panels() {
    for place in [Place::Canvas, Place::LayersRow, Place::FocusedWidget, Place::OpacityField] {
        let mut h = harness();
        put_focus(&mut h, place);
        let count = |h: &Harness<'_, PhotocraftApp>| h.state().session.active().unwrap().doc.walk().len();
        let n = count(&h);
        press(&mut h, "Cmd+J");
        assert_eq!(count(&h), n + 1, "{place:?}: ⌘J duplicates the layer");
        // In a focused text field ⌘Z / ⇧⌘Z undo the typing, as in Photoshop.
        let text = matches!(place, Place::OpacityField);
        if !text {
            press(&mut h, "Cmd+Z");
            assert_eq!(count(&h), n, "{place:?}: ⌘Z undoes");
            press(&mut h, "Cmd+Shift+Z");
            assert_eq!(count(&h), n + 1, "{place:?}: ⇧⌘Z redoes");
            press(&mut h, "Cmd+Z");
        }
        press(&mut h, "Cmd+D");
        assert!(h.state().session.active().unwrap().doc.selection.is_none(), "{place:?}: ⌘D deselects");
        press(&mut h, "Cmd+Shift+D");
        assert!(h.state().session.active().unwrap().doc.selection.is_some(), "{place:?}: ⇧⌘D reselects");
        let z = h.state().current_zoom();
        press(&mut h, "Cmd+=");
        assert!(h.state().current_zoom() > z, "{place:?}: ⌘+ zooms in");
        let rulers = h.state().ui.extras.rulers;
        press(&mut h, "Cmd+R");
        assert_ne!(h.state().ui.extras.rulers, rulers, "{place:?}: ⌘R toggles rulers");
        let layers = h.state().ui.panels.layers;
        press(&mut h, "F7");
        assert_ne!(h.state().ui.panels.layers, layers, "{place:?}: F7 toggles Layers");
        press(&mut h, "F7");
        // Dialogs: Image Size (⌥⌘I, shown in the menu but unbound before #127) and Levels (⌘L).
        for (sc, what) in [("Cmd+Alt+I", "Image Size"), ("Cmd+Alt+C", "Canvas Size"), ("Cmd+L", "Levels"), ("Cmd+M", "Curves")] {
            press(&mut h, sc);
            assert_eq!(h.state().ui.dialogs.len(), 1, "{place:?}: {sc} opens {what}");
            h.state_mut().ui.dialogs.clear();
            h.run_steps(2);
        }
        if !text {
            // From another group (B again would cycle to the Pencil).
            h.state_mut().ui.tool = Tool::Move;
            press(&mut h, "B");
            assert_eq!(h.state().ui.tool, Tool::Brush, "{place:?}: B picks the Brush");
            press(&mut h, "V");
            assert_eq!(h.state().ui.tool, Tool::Move, "{place:?}: V picks Move");
            // The colour keys from the tools panel tooltips: X swaps, D resets.
            let fg = h.state().session.tools.foreground;
            press(&mut h, "X");
            assert_eq!(h.state().session.tools.background, fg, "{place:?}: X swaps colours");
            press(&mut h, "D");
            assert_eq!(h.state().session.tools.foreground, [0.0, 0.0, 0.0, 1.0], "{place:?}: D resets colours");
        }
        press(&mut h, "Cmd+G");
        let group = h.state().session.active().unwrap().active_layer.and_then(|id| h.state().session.active().unwrap().doc.layer(id).cloned());
        assert!(group.is_some_and(|l| matches!(l.content, LayerContent::Group(_))), "{place:?}: ⌘G groups");
    }
}

#[test]
fn a_disabled_shortcut_says_why() {
    let mut h = harness();
    put_focus(&mut h, Place::Canvas);
    // Merge Down on the bottom layer: Photoshop greys it; the key press reports the reason.
    let bg = h.state().session.active().unwrap().doc.layers[0].id;
    h.state_mut().session.select_layer(bg).unwrap();
    h.run_steps(2);
    press(&mut h, "Cmd+E");
    let log = take_log(&h.ctx);
    assert!(matches!(log.as_slice(), [(id, Outcome::Disabled(_) | Outcome::Failed(_))] if id == "layer.mergeLayers"), "{log:?}");
    assert!(!h.state().ui.status.is_empty() && h.state().ui.status_error, "the status bar says why");
}

/// #352: ⌥[ ⌥] ⌥, ⌥. and ⇧⌥[ walk the Layers panel's rows from the keyboard.
#[test]
fn alt_brackets_walk_the_layers_panel() {
    let mut h = harness();
    // Rows, top to bottom: paint, Hello (type), group, in-group, Background.
    assert_eq!(active_name(&h), "paint");
    for (key, want) in [("Alt+[", "Hello"), ("Alt+[", "group"), ("Alt+[", "in-group"), ("Alt+]", "group"), ("Alt+,", "Background"), ("Alt+.", "paint")] {
        press(&mut h, key);
        assert_eq!(active_name(&h), want, "after {key}");
    }
    press(&mut h, "Alt+Shift+[");
    assert_eq!(active_name(&h), "Hello");
    assert_eq!(h.state().session.active().unwrap().selected_layers().len(), 2, "⇧⌥[ adds to the selection");
}

/// #626: [ ] ⇧[ ⇧] are commands listed under Tools in Edit › Keyboard Shortcuts, so they rebind.
#[test]
fn brush_keys_can_be_rebound() {
    let mut h = harness();
    put_focus(&mut h, Place::Canvas);
    let items = crate::prefs_ui::shortcut_items(h.state());
    let listed = |id: &str| items.iter().find(|i| i.0 == id).map(|i| (i.1.clone(), i.2.clone(), i.3.clone()));
    assert_eq!(listed("tools.decreaseBrushSize"), Some(("Decrease Brush Size".into(), vec!["Tools".into()], Some("[".into()))));
    assert_eq!(listed("tools.increaseBrushHardness").and_then(|i| i.2), Some("Shift+]".into()));
    let app = h.state_mut();
    app.ui.tool = Tool::Brush;
    app.run("tools.setBrush", json!({"brush": {"size": 40, "hardness": 0.5}})).unwrap();
    app.run("edit.keyboardShortcuts", json!({"set": {"tools.increaseBrushSize": "Alt+W", "tools.increaseBrushHardness": "Alt+Shift+W"}})).unwrap();
    let brush = |h: &Harness<'_, PhotocraftApp>| (h.state().session.tools.brush.size, h.state().session.tools.brush.hardness);
    press(&mut h, "]");
    press(&mut h, "Shift+]");
    assert_eq!(brush(&h), (40.0, 0.5), "the old keys are free");
    press(&mut h, "Alt+W");
    press(&mut h, "Alt+Shift+W");
    assert_eq!(brush(&h), (50.0, 0.75), "the new keys step size and hardness");
    press(&mut h, "[");
    press(&mut h, "Shift+[");
    assert_eq!(brush(&h), (40.0, 0.5), "the others keep their defaults");
    // Hardness only steps for a tool with a brush tip; the press says why it did nothing.
    h.state_mut().ui.tool = Tool::Move;
    take_log(&h.ctx);
    press(&mut h, "Alt+Shift+W");
    assert_eq!(brush(&h), (40.0, 0.5));
    assert!(matches!(take_log(&h.ctx).as_slice(), [(id, Outcome::Disabled(_))] if id == "tools.increaseBrushHardness"));
}

/// A greyed shortcut explains itself with the reason its menu item's tooltip shows.
#[test]
fn a_disabled_shortcut_gives_the_menu_reason() {
    let mut h = harness();
    put_focus(&mut h, Place::Canvas);
    h.state_mut().ui.tool = Tool::Move;
    take_log(&h.ctx);
    press(&mut h, "Shift+]");
    let menu = crate::command_feedback::disabled_reason(h.state(), "tools.increaseBrushHardness");
    assert!(matches!(take_log(&h.ctx).as_slice(), [(id, Outcome::Disabled(why))] if id == "tools.increaseBrushHardness" && *why == menu), "{menu:?}");
    assert!(h.state().ui.status.ends_with(&menu) && h.state().ui.status_error, "{:?}", h.state().ui.status);
}

/// Bytes the app saved, newest last.
type Saved = std::rc::Rc<std::cell::RefCell<Vec<Vec<u8>>>>;

/// [`harness`] with a document that saves in place, an exporter writing its top-level layer count
/// and a writer recording it; then one new layer on top (history to undo).
fn saving_harness() -> (Harness<'static, PhotocraftApp>, Saved) {
    let saved = Saved::default();
    let out = saved.clone();
    let mut h = Harness::builder().with_size(vec2(1440.0, 900.0)).with_max_steps(64).build_eframe(move |cc| {
        PhotocraftApp::setup_context(&cc.egui_ctx, Default::default());
        let services = crate::Services {
            export: Some(std::sync::Arc::new(|doc, _, _| Ok((doc.layers.len().to_string().into_bytes(), Vec::new())))),
            write: Some(Box::new(move |_, bytes| {
                out.borrow_mut().push(bytes.to_vec());
                Ok(())
            })),
            ..Default::default()
        };
        let mut session = realistic();
        session.active_mut().unwrap().path = Some("/tmp/layout.psd".into());
        session.execute("layer.new.layer", json!({"name": "added"})).unwrap();
        PhotocraftApp::new(session, services)
    });
    h.run_steps(8);
    put_focus(&mut h, Place::Canvas);
    (h, saved)
}

fn layer_count(h: &Harness<'_, PhotocraftApp>) -> usize {
    h.state().session.active().unwrap().doc.layers.len()
}

/// Press `shortcuts` one after another within a single frame (`Harness::event` runs a frame per
/// event).
fn press_in_one_frame(h: &mut Harness<'_, PhotocraftApp>, shortcuts: &[&str]) {
    let events = &mut h.input_mut().events;
    for sc in shortcuts {
        let sc = parse(sc).unwrap();
        let m = platform(sc.modifiers);
        events.push(egui::Event::ModifiersChanged(m));
        events.push(egui::Event::Key { key: sc.logical_key, physical_key: None, pressed: true, repeat: false, modifiers: m });
        events.push(egui::Event::Key { key: sc.logical_key, physical_key: None, pressed: false, repeat: false, modifiers: m });
    }
    events.push(egui::Event::ModifiersChanged(Modifiers::NONE));
    h.run_steps(2);
}

fn logged(h: &Harness<'_, PhotocraftApp>) -> Vec<String> {
    take_log(&h.ctx).into_iter().map(|(id, _)| id).collect()
}

/// #440: shortcuts arriving in one frame run in the order they were pressed.
#[test]
fn shortcuts_in_one_frame_run_in_order() {
    let (mut h, saved) = saving_harness();
    assert_eq!(layer_count(&h), 5);
    // ⌘Z then ⌘S: the undone document is saved.
    press_in_one_frame(&mut h, &["Cmd+Z", "Cmd+S"]);
    assert_eq!(layer_count(&h), 4, "⌘Z undid the new layer");
    assert_eq!(saved.borrow().as_slice(), [b"4".to_vec()], "⌘S saved after the undo");
    assert_eq!(logged(&h), ["edit.undo", "file.save"]);
    // ⇧⌘Z redoes; then ⌘S before ⌘Z saves first and undoes after.
    press_in_one_frame(&mut h, &["Cmd+Shift+Z"]);
    assert_eq!(layer_count(&h), 5);
    logged(&h);
    saved.borrow_mut().clear();
    press_in_one_frame(&mut h, &["Cmd+S", "Cmd+Z"]);
    assert_eq!(saved.borrow().as_slice(), [b"5".to_vec()], "saved before the undo");
    assert_eq!(layer_count(&h), 4, "then undone");
    assert_eq!(logged(&h), ["file.save", "edit.undo"]);
}

/// A shortcut that opens a dialog leaves the frame's later keys to it: ⌘L then ⌘Z doesn't undo
/// behind the Levels dialog.
#[test]
fn a_shortcut_opening_a_dialog_takes_the_frames_later_keys() {
    let (mut h, _) = saving_harness();
    press_in_one_frame(&mut h, &["Cmd+L", "Cmd+Z"]);
    assert_eq!(h.state().ui.dialogs.len(), 1, "⌘L opened Levels");
    assert_eq!(layer_count(&h), 5, "⌘Z didn't undo behind the dialog");
    assert_eq!(logged(&h), ["image.adjustments.levels"]);
}

#[test]
fn ds_finding_tool_without_default_accepts_assigned_shortcut() {
    let mut h = harness();
    let id = photocraft_engine::prefs::TOOL_SHORTCUTS
        .iter()
        .find(|(id, _, sc)| sc.is_none() && id.starts_with("tools.select."))
        .expect("a tool without a default")
        .0;
    let expected = Tool::from_name(id.strip_prefix("tools.select.").unwrap()).unwrap();
    h.state_mut().session.prefs.edit(|p| {
        p.set_shortcut(id, Some("Alt+F13"));
    });
    h.state_mut().ui.tool = Tool::Move;
    h.hover_at(h.state().last_canvas_rect.center());
    h.run_steps(2);
    press(&mut h, "Alt+F13");
    assert_eq!(h.state().ui.tool, expected);
}

#[test]
fn conventions_preferences_chord_reserves_global_and_retains_saved_overrides() {
    let mut h = harness();
    press(&mut h, "Cmd+K");
    assert!(h.state().ui.dialogs.iter().any(|d| crate::prefs_ui::is_preferences(&d.fields)));
    assert!(!h.state().ui.palette_open);
    press(&mut h, "Escape");
    h.state_mut().session.edit_prefs(|p| {
        p.set_shortcut("edit.search", Some("Cmd+K"));
    });
    press(&mut h, "Cmd+K");
    assert_eq!(h.state().session.prefs().shortcut_overrides(false)["edit.search"], "Cmd+K", "the saved binding stays readable");
    assert!(!h.state().ui.palette_open, "a workspace binding cannot steal Global Preferences");
    assert!(h.state().ui.dialogs.iter().any(|d| crate::prefs_ui::is_preferences(&d.fields)));
}

#[test]
fn conventions_plain_letter_selects_shift_cycles_and_saved_legacy_behavior_survives() {
    let mut h = harness();
    press(&mut h, "B");
    assert_eq!(h.state().ui.tool, Tool::Brush);
    press(&mut h, "B");
    assert_eq!(h.state().ui.tool, Tool::Brush);
    press(&mut h, "Shift+B");
    assert_eq!(h.state().ui.tool, Tool::Pencil);
    press(&mut h, "B");
    assert_eq!(h.state().ui.tool, Tool::Pencil, "plain group key keeps current tool");
    h.state_mut().session.edit_prefs(|p| p.tools.use_shift_key_for_tool_switch = false);
    press(&mut h, "B");
    assert_eq!(h.state().ui.tool, Tool::MixerBrush, "explicit legacy cycling preference still applies");
}

#[test]
fn vector_command_default_ignores_a_pixel_only_tool_override_collision() {
    use photocraft_engine::vector_toolbar_layout::Preset;
    for preset in [Preset::Illustrator, Preset::Affinity] {
        let mut h = harness();
        h.state_mut().session.edit_prefs(|p| {
            p.toolbar.vector_keyboard.preset = preset;
            p.set_shortcut("tools.select.SpotHealing", Some("Cmd+K"));
        });
        h.get_by_label("Vector persona").click();
        h.run_steps(3);
        press(&mut h, "Cmd+K");
        assert!(h.state().ui.dialogs.iter().any(|d| crate::prefs_ui::is_preferences(&d.fields)));
        assert_eq!(h.state().session.prefs().toolbar.persona, photocraft_engine::toolsets::Persona::Vector);
    }
}

#[test]
fn tab_keeps_widget_text_menu_and_dialog_keyboard_ownership() {
    for place in [Place::FocusedWidget, Place::OpacityField] {
        let mut h = harness();
        put_focus(&mut h, place);
        press(&mut h, "Tab");
        assert!(!h.state().ui.view.panels_hidden, "{place:?} owns Tab");
    }
    let mut h = harness();
    h.state_mut().run("type.create", json!({"text":"Tab remains text input","x":20,"y":60})).unwrap();
    crate::type_tool::edit_active(h.state_mut()).unwrap();
    h.run_steps(3);
    press(&mut h, "Tab");
    assert!(!h.state().ui.view.panels_hidden);
    assert!(h.state().ui.text_edit.is_some());
    crate::type_tool::commit(h.state_mut());
    crate::prefs_ui::open_preferences(h.state_mut(), "interface");
    h.run_steps(3);
    press(&mut h, "Tab");
    assert!(!h.state().ui.view.panels_hidden);
    assert!(!h.state().ui.dialogs.is_empty());
    press(&mut h, "Escape");
    h.get_by_label("View").click();
    h.run_steps(3);
    press(&mut h, "Tab");
    assert!(!h.state().ui.view.panels_hidden, "menu owns Tab");
}

#[test]
fn vector_brush_escape_respects_prepass_text_focus_then_cancels_on_canvas() {
    let mut h = harness();
    h.get_by_label("Vector persona").click();
    h.run_steps(3);
    h.get_by_label("Vector Brush Tool").scroll_to_me();
    h.run_steps(2);
    h.get_by_label("Vector Brush Tool").click();
    h.run_steps(3);
    // Focus first: a real pointer release would finish an already captured brush draft.
    put_focus(&mut h, Place::OpacityField);
    {
        let app = h.state_mut();
        app.vector_brush.pointer(&mut app.session, crate::canvas::ToolEvent::Down { x: 20., y: 20., pressure: 1. }).unwrap();
        app.vector_brush.pointer(&mut app.session, crate::canvas::ToolEvent::Move { x: 70., y: 35., pressure: 1. }).unwrap();
    }
    let preview = h.state().vector_brush.preview().unwrap().document.clone();
    assert!(h.state().vector_brush.active());
    press(&mut h, "Escape");
    assert!(h.state().vector_brush.active(), "field Escape must not cancel the underlying draft");
    assert!(std::sync::Arc::ptr_eq(&h.state().vector_brush.preview().unwrap().document, &preview));
    press(&mut h, "Escape");
    assert!(!h.state().vector_brush.active(), "the next canvas-owned Escape cancels the draft");
}

#[test]
fn illustrator_cmd_alt_x_makes_live_paint_from_the_selected_paths() {
    use photocraft_doc::vector_design::live::LiveGroup;
    use photocraft_doc::{Color, ColorMode, Document, Fill, Layer, SampleType, ShapeLayer, Size};
    let mut doc = Document::new("Live Paint", Size::new(160, 128), ColorMode::Rgb, SampleType::F32);
    let mut ids = Vec::new();
    for x in [16., 56.] {
        let mut shape = ShapeLayer { path: photocraft_vector::shapes::ellipse(x, 24., 80., 80.), fill: Some(Fill::Solid(Color::BLACK)), ..Default::default() };
        photocraft_engine::vector_cmds::refresh_shape(&doc, &mut shape);
        let layer = Layer::new("Source", LayerContent::Shape(shape));
        ids.push(layer.id);
        doc.layers.push(layer);
    }
    let mut s = photocraft_engine::Session::new();
    s.add_document(doc, None);
    s.select_layer(ids[0]).unwrap();
    s.active_mut().unwrap().selected_layers = ids;
    s.edit_prefs(|p| p.toolbar.persona = photocraft_engine::toolsets::Persona::Vector);
    let mut h = harness_with(s);
    put_focus(&mut h, Place::Canvas);
    press(&mut h, "Cmd+Alt+X");
    let live_paint = |h: &Harness<'_, PhotocraftApp>| {
        h.state().session.active().unwrap().doc.walk().into_iter().any(|(_, _, l)| matches!(l.vector.live, Some(LiveGroup::LivePaint(_))))
    };
    assert!(live_paint(&h), "status: {}", h.state().ui.status);
    assert!(h.state_mut().session.undo());
    assert!(!live_paint(&h));
}
