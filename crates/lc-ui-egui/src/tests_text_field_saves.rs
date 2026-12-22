//! Every way of leaving a text field that saves on blur saves its edit once, including the field
//! no longer being drawn: another tab or dialog, a hidden panel, the window closing, a library
//! switch. Esc gives the edit up.

use std::time::Duration;

use serde_json::{Value, json};

use crate::headless::Headless;
use crate::state::{Dialog, RightPanel};
use crate::{LightcraftApp, Services};

const T: Duration = Duration::from_secs(20);

fn headless(session: lightcraft_engine::Session) -> Headless {
    let mut h = Headless::new(LightcraftApp::new(session, Services::default()), [1200.0, 900.0], 1.0);
    h.settle(T);
    h
}

fn steps(h: &mut Headless) {
    for _ in 0..4 {
        h.step();
    }
}

fn command(h: &mut Headless, id: &str, params: Value) {
    let r = h.request("engine.execute", json!({"command": id, "params": params}), T);
    assert_eq!(r["ok"], true, "{id}: {r}");
    h.settle(T);
}

fn type_into(h: &mut Headless, id: &str, text: &str) {
    assert_eq!(h.request("ui.clickWidget", json!({"id": id}), T)["ok"], true, "{id}");
    steps(h);
    assert_eq!(h.request("ui.text", json!({"text": text}), T)["ok"], true, "{id}");
    steps(h);
}

fn push_key(h: &mut Headless, key: egui::Key) {
    for pressed in [true, false] {
        h.events.push(egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: egui::Modifiers::NONE });
    }
}

fn rect(h: &Headless, id: &str) -> egui::Rect {
    h.app.widgets.iter().rev().find(|(w, _)| w == id).unwrap().1
}

fn has(h: &Headless, id: &str) -> bool {
    h.app.widgets.iter().any(|(w, _)| w == id)
}

/// A mouse's click: its press and release reach the app in separate frames (`ui.click` sends
/// both in one).
fn press_and_release(h: &mut Headless, at: egui::Pos2) {
    let button = |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
    h.events.extend([egui::Event::PointerMoved(at), button(true)]);
    h.step();
    h.events.push(button(false));
    steps(h);
}

fn settings_open(h: &Headless, on: &str) -> bool {
    matches!(&h.app.ui.dialog, Some(Dialog::Settings { tab }) if tab == on)
}

fn copyright(h: &Headless) -> &str {
    &h.app.session.import_defaults.copyright
}

/// Preferences open on Import with `Example Name` typed into Copyright.
fn typing_in_copyright() -> Headless {
    let mut h = headless(lightcraft_engine::Session::with_demo());
    command(&mut h, "app.settings", json!({"tab": "import"}));
    type_into(&mut h, "field:settings.copyright", "Example Name");
    assert_eq!(copyright(&h), "", "nothing is saved while the edit is under way");
    h
}

#[test]
fn a_click_on_another_settings_tab_saves_the_typed_text() {
    let mut h = typing_in_copyright();
    let tab = rect(&h, "button:settingsTab-general");
    press_and_release(&mut h, tab.center());
    assert!(settings_open(&h, "general"));
    assert!(!has(&h, "field:settings.copyright"));
    assert_eq!(copyright(&h), "Example Name");
}

/// A command is applied before the frame is laid out: the field is not drawn again.
#[test]
fn a_command_that_opens_another_settings_tab_saves_the_typed_text() {
    let mut h = typing_in_copyright();
    command(&mut h, "app.settings", json!({"tab": "general"}));
    assert!(settings_open(&h, "general"));
    assert_eq!(copyright(&h), "Example Name");

    command(&mut h, "app.settings", json!({"tab": "import"}));
    type_into(&mut h, "field:settings.creator", "Example Creator");
    command(&mut h, "app.settings", json!({"tab": "performance"}));
    assert_eq!(h.app.session.import_defaults.creator, "Example Creator");
}

#[test]
fn a_command_for_the_tab_already_open_ends_no_edit() {
    let mut h = typing_in_copyright();
    command(&mut h, "app.settings", json!({"tab": "import"}));
    assert_eq!(copyright(&h), "");
    push_key(&mut h, egui::Key::Enter);
    steps(&mut h);
    assert_eq!(copyright(&h), "Example Name", "the typing was still in the field");
}

#[test]
fn a_command_that_replaces_the_dialog_saves_the_typed_text() {
    let mut h = typing_in_copyright();
    command(&mut h, "dialog.newAlbum", json!({}));
    assert!(matches!(h.app.ui.dialog, Some(Dialog::NewAlbum { .. })));
    assert_eq!(copyright(&h), "Example Name");
}

#[test]
fn closing_the_window_saves_the_text_typed_in_settings() {
    let mut h = typing_in_copyright();
    h.request_close();
    h.step();
    assert_eq!(copyright(&h), "Example Name");
}

fn title(h: &Headless, photo: u64) -> &str {
    &h.app.session.catalog.photo(lightcraft_catalog::PhotoId(photo)).unwrap().meta.title
}

/// The Info panel of the first photo with `Rome` typed into its empty Title.
fn typing_in_title(session: lightcraft_engine::Session) -> (Headless, u64) {
    let mut h = headless(session);
    let photo = h.app.session.visible_cloned()[0].0;
    command(&mut h, "library.select", json!({"ids": [photo]}));
    command(&mut h, "photo.setMeta", json!({"ids": [photo], "title": ""}));
    h.app.ui.right = RightPanel::Info;
    steps(&mut h);
    type_into(&mut h, "field:title", "Rome");
    assert_eq!(title(&h, photo), "", "nothing is saved while the edit is under way");
    (h, photo)
}

/// The panel's button is laid out before the panel, so the click hides the field in one frame.
#[test]
fn a_click_that_hides_the_info_panel_saves_the_typed_text() {
    let (mut h, photo) = typing_in_title(lightcraft_engine::Session::with_demo());
    let button = rect(&h, "icon:info");
    press_and_release(&mut h, button.center());
    assert_eq!(h.app.ui.right, RightPanel::None);
    assert!(!has(&h, "field:title"));
    assert_eq!(title(&h, photo), "Rome");
}

#[test]
fn a_command_that_hides_the_info_panel_saves_the_typed_text() {
    let (mut h, photo) = typing_in_title(lightcraft_engine::Session::with_demo());
    command(&mut h, "panel.info", json!({}));
    assert!(!has(&h, "field:title"));
    assert_eq!(title(&h, photo), "Rome");
}

#[test]
fn closing_the_window_saves_the_text_typed_in_the_info_panel() {
    let (mut h, photo) = typing_in_title(lightcraft_engine::Session::with_demo());
    h.request_close();
    h.step();
    assert_eq!(title(&h, photo), "Rome");
}

#[test]
fn esc_discards_the_edit() {
    let mut h = typing_in_copyright();
    push_key(&mut h, egui::Key::Escape);
    steps(&mut h);
    assert_eq!(copyright(&h), "");
    command(&mut h, "app.settings", json!({"tab": "general"}));
    assert_eq!(copyright(&h), "", "nothing is left to save");

    let (mut h, photo) = typing_in_title(lightcraft_engine::Session::with_demo());
    push_key(&mut h, egui::Key::Escape);
    steps(&mut h);
    assert_eq!(title(&h, photo), "");
}

/// A screenshot draws a frame of its own between the window's focus being dropped and its keys being
/// read: the window still knows the Esc was typed in a field.
#[test]
fn a_screenshot_frame_does_not_change_whose_esc_it_is() {
    let (mut h, _) = typing_in_title(lightcraft_engine::Session::with_demo());
    assert!(h.app.text_focus);
    let window = egui::Context::default();
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1200.0, 800.0));
    let mut out = window.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |_| {});
    out.textures_delta.clear();
    h.app.headless_screenshot(&window, false);
    assert!(h.app.text_focus);
}

#[test]
fn esc_in_the_frame_that_hides_the_field_still_discards_the_edit() {
    let (mut h, photo) = typing_in_title(lightcraft_engine::Session::with_demo());
    push_key(&mut h, egui::Key::Escape);
    command(&mut h, "panel.info", json!({}));
    assert!(!has(&h, "field:title"));
    assert_eq!(title(&h, photo), "");
}

#[test]
fn a_field_that_stays_drawn_saves_exactly_once() {
    for by_return in [true, false] {
        let (mut h, photo) = typing_in_title(lightcraft_engine::Session::with_demo());
        let undo = h.app.session.undo.len();
        if by_return {
            push_key(&mut h, egui::Key::Enter);
        } else {
            // the field's label, which has no action
            let label = rect(&h, "field:title").left_top() + egui::vec2(4.0, -6.0);
            press_and_release(&mut h, label);
        }
        steps(&mut h);
        assert_eq!(title(&h, photo), "Rome");
        h.request_close();
        h.step();
        assert_eq!(h.app.session.undo.len(), undo + 1, "by_return: {by_return}");
    }
}

/// In a dialog whose OK applies its fields, Cancel must leave nothing to save.
#[test]
fn cancel_does_not_save_the_text_typed_in_a_dialog() {
    let mut h = headless(lightcraft_engine::Session::with_demo());
    let albums = h.app.session.catalog.albums().count();
    command(&mut h, "dialog.newAlbum", json!({}));
    assert_eq!(h.request("ui.text", json!({"text": "Never Made"}), T)["ok"], true);
    steps(&mut h);
    assert!(matches!(&h.app.ui.dialog, Some(Dialog::NewAlbum { name, .. }) if name == "Never Made"));
    assert_eq!(h.request("ui.clickWidget", json!({"id": "button:dialogCancel"}), T)["ok"], true);
    steps(&mut h);
    assert!(h.app.ui.dialog.is_none());
    h.request_close();
    h.step();
    assert_eq!(h.app.session.catalog.albums().count(), albums);
}

/// Photo ids are local to a library, so the text must not reach the photo with the same id in the
/// library that opens.
#[test]
fn a_library_switch_saves_the_typed_text_to_the_old_library_only() {
    let root = std::env::temp_dir().join(format!("lc-text-field-switch-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (a, b) = (root.join("a"), root.join("b"));
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    let mut other = lightcraft_engine::Session::new().with_fs();
    other.open_library(&b, true).unwrap();
    other.close_library().unwrap();
    drop(other);
    let mut session = lightcraft_engine::Session::new().with_fs();
    session.open_library(&a, true).unwrap();

    let (mut h, photo) = typing_in_title(session);
    command(&mut h, "app.openLibrary", json!({"path": b.to_string_lossy()}));
    let titles: Vec<&str> = h.app.session.catalog.photos().map(|p| p.meta.title.as_str()).collect();
    assert!(!titles.is_empty() && !titles.contains(&"Rome"), "{titles:?}");
    command(&mut h, "app.openLibrary", json!({"path": a.to_string_lossy()}));
    assert_eq!(title(&h, photo), "Rome");

    h.app.session.close_library().unwrap();
    let _ = std::fs::remove_dir_all(&root);
}
