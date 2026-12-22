//! The vertical tool strip at the far right (Presets, Edit, Crop, Remove, Masking, Red Eye …).

use egui::vec2;
use serde_json::json;

use crate::LightcraftApp;
use crate::panels::tool_tips::{StripTool as T, attach};
use crate::state::RightPanel;
use crate::theme::Tokens;
use crate::widgets::tool_button;

const BUTTON_H: f32 = 40.0;
const SEPARATOR_H: f32 = 1.0;
const GAP: f32 = 6.0;
/// Keywords and Info, with the space under them.
const BOTTOM_H: f32 = 96.0;

/// The tools between Presets and Versions, with the panel each one opens.
const TOOLS: [(T, RightPanel); 5] = [
    (T::Edit, RightPanel::Edit),
    (T::Crop, RightPanel::Crop),
    (T::Remove, RightPanel::Remove),
    (T::Masking, RightPanel::Masking),
    (T::RedEye, RightPanel::RedEye),
];

/// A filter edits one temporary photo. Copy/Paste act on that working copy;
/// Library settings (which can switch libraries), sync and export stay outside.
fn more_action_allowed(app: &LightcraftApp, id: &str) -> bool {
    app.host_session.is_none() || matches!(id, "develop.copy" | "develop.paste" | "dialog.copySettings" | "app.shortcuts")
}

pub fn show(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    egui::Panel::right("tool_strip")
        .exact_size(t.strip_w)
        .resizable(false)
        .frame(
            egui::Frame::NONE
                .fill(t.chrome)
                .inner_margin(egui::Margin { left: 0, right: 0, top: 8, bottom: 8 })
                .stroke(egui::Stroke::new(1.0, t.divider)),
        )
        .show(ui, |ui| {
            let has_photo = app.session.active().is_some();
            // The framed panel's stroke consumes part of its nominal width.
            // Size hit rectangles to that inner allocation, not the outer token.
            let inner = ui.max_rect();
            let sz = vec2(inner.width().min(t.strip_w).max(0.0), BUTTON_H);
            crate::widgets::register(ui.ctx(), "panel:toolStripInner", inner);
            if top_height(app) + GAP + BOTTOM_H <= inner.height() {
                top_group(app, ui, &t, sz, has_photo);
                let mut child = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(egui::Rect::from_min_max(egui::pos2(inner.left(), inner.bottom() - BOTTOM_H), inner.right_bottom())),
                );
                bottom_group(app, &mut child, sz, has_photo);
            } else {
                // Too short for both groups (a small window, a large interface zoom): Keywords and Info
                // follow More and the strip scrolls. A scroll bar would cover the buttons' right edge.
                egui::ScrollArea::vertical()
                    .id_salt("tool-strip")
                    .auto_shrink([false, false])
                    .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = GAP;
                        top_group(app, ui, &t, sz, has_photo);
                        bottom_group(app, ui, sz, has_photo);
                    });
            }
        });
}

/// The height of [`top_group`], which a host session makes shorter by hiding tools.
fn top_height(app: &LightcraftApp) -> f32 {
    let tools = TOOLS.iter().filter(|(tool, _)| !crate::panels::host_session::hides(app, tool.id())).count() as f32;
    // with Presets, Versions, Activity, More and the two separators
    (tools + 4.0) * BUTTON_H + 2.0 * SEPARATOR_H + (tools + 5.0) * GAP
}

/// One button of the strip, scrolled into view when the keyboard focus moves to it.
fn strip_button(app: &LightcraftApp, ui: &mut egui::Ui, tool: T, sz: egui::Vec2, on: bool, enabled: bool) -> egui::Response {
    let r = tool_button(ui, tool.id(), tool.icon(), sz, on, enabled, "");
    attach(app.ui.settings.tool_tips, ui, &r, tool);
    // (`Response::gained_focus` misses a focus moved by an arrow key)
    let focused = ui.memory(|m| m.has_focus(r.id));
    let had_focus = ui.data_mut(|d| std::mem::replace(d.get_temp_mut_or_default(r.id.with("had-focus")), focused));
    if focused && !had_focus {
        r.scroll_to_me(None);
    }
    r
}

/// Presets to More.
fn top_group(app: &mut LightcraftApp, ui: &mut egui::Ui, t: &Tokens, sz: egui::Vec2, has_photo: bool) {
    ui.vertical_centered(|ui| {
        ui.spacing_mut().item_spacing.y = GAP;
        if strip_button(app, ui, T::Presets, sz, app.ui.presets, has_photo).clicked() {
            let _ = app.run("panel.presets", json!({}));
        }
        for (tool, panel) in TOOLS {
            let id = tool.id();
            // local-image: a Camera Raw Filter session has no Crop
            if crate::panels::host_session::hides(app, id) {
                continue;
            }
            let on = app.ui.right == panel || (panel == RightPanel::Edit && app.ui.right == RightPanel::Profiles);
            if strip_button(app, ui, tool, sz, on, has_photo).clicked() {
                let _ = app.run(&format!("panel.{id}"), json!({}));
            }
            if id == "edit" {
                separator(ui, t);
            }
        }
        separator(ui, t);
        if strip_button(app, ui, T::Versions, sz, app.ui.right == RightPanel::Versions, has_photo).clicked() {
            let _ = app.run("panel.versions", json!({}));
        }
        if strip_button(app, ui, T::Activity, sz, app.ui.right == RightPanel::Activity, has_photo).clicked() {
            let _ = app.run("panel.activity", json!({}));
        }
        let r = strip_button(app, ui, T::More, sz, false, true);
        egui::Popup::menu(&r).show(|ui| {
            for (id, label) in [
                ("develop.copy", "Copy Edit Settings"),
                ("develop.paste", "Paste Edit Settings"),
                ("dialog.copySettings", "Choose Edit Settings to Copy…"),
                ("dialog.syncSettings", "Sync Settings…"),
                ("dialog.export", "Export…"),
                ("app.shortcuts", "Keyboard Shortcuts"),
                ("app.settings", "Preferences…"),
            ] {
                if !more_action_allowed(app, id) {
                    continue;
                }
                let enabled = if id == "develop.copy" {
                    has_photo
                } else if id == "develop.paste" {
                    has_photo && app.session.clipboard.is_some()
                } else {
                    crate::menus::ui_enabled(app, id)
                };
                let mut button = egui::Button::new(li_i18n::library::t(label));
                if let Some(shortcut) = crate::shortcuts::label_in(ui.ctx(), id) {
                    button = button.shortcut_text(shortcut);
                }
                let response = ui.add_enabled(enabled, button);
                crate::widgets::register(ui.ctx(), format!("menu:more:{id}"), response.rect);
                if response.clicked() {
                    if let Err(error) = app.run(id, json!({})) {
                        app.toast_error(ui.ctx(), error);
                    }
                    ui.close();
                }
            }
        });
    });
}

/// Keywords and Info.
fn bottom_group(app: &mut LightcraftApp, ui: &mut egui::Ui, sz: egui::Vec2, has_photo: bool) {
    ui.vertical_centered(|ui| {
        if strip_button(app, ui, T::Keywords, sz, app.ui.right == RightPanel::Keywords, has_photo).clicked() {
            let _ = app.run("panel.keywords", json!({}));
        }
        if strip_button(app, ui, T::Info, sz, app.ui.right == RightPanel::Info, has_photo).clicked() {
            let _ = app.run("panel.info", json!({}));
        }
    });
}

fn separator(ui: &mut egui::Ui, t: &Tokens) {
    let (r, _) = ui.allocate_exact_size(vec2(t.strip_w - 16.0, SEPARATOR_H), egui::Sense::hover());
    ui.painter().rect_filled(r, 0.0, t.button_border.gamma_multiply(0.7));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Services, headless::Headless};
    use std::time::Duration;

    const BUTTONS: [&str; 11] = [
        "icon:presets",
        "icon:edit",
        "icon:crop",
        "icon:remove",
        "icon:masking",
        "icon:redeye",
        "icon:versions",
        "icon:activity",
        "icon:more",
        "icon:keywords",
        "icon:info",
    ];

    fn headless(session: lightcraft_engine::Session, size: [f32; 2]) -> Headless {
        let mut app = LightcraftApp::new(session, Services::default());
        app.ui.settings.gpu = false;
        let mut h = Headless::new(app, size, 1.0);
        for _ in 0..4 {
            h.step();
        }
        h
    }

    fn rect(h: &Headless, id: &str) -> egui::Rect {
        h.app.widgets.iter().find(|(key, _)| key == id).map(|(_, rect)| *rect).unwrap_or_else(|| panic!("{id} not registered"))
    }

    /// Each strip button's rect and whether all of it shows in the strip.
    fn buttons(h: &Headless) -> Vec<(&'static str, egui::Rect, bool)> {
        let strip = rect(h, "panel:toolStripInner").expand(0.5);
        BUTTONS
            .iter()
            .map(|id| {
                let rect = rect(h, id);
                (*id, rect, strip.contains_rect(rect))
            })
            .collect()
    }

    /// Turns the wheel over the strip, down for a negative `dy`, until it stops scrolling.
    fn wheel(h: &mut Headless, dy: f32) {
        let over = rect(h, "panel:toolStripInner").center();
        h.app.synthetic.push(egui::Event::PointerMoved(over));
        h.app.synthetic.push(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: vec2(0.0, dy),
            phase: egui::TouchPhase::Move,
            modifiers: egui::Modifiers::NONE,
        });
        for _ in 0..60 {
            h.step();
        }
    }

    /// Presses `key`. Returns the strip button the keyboard focus is then on, and whether all of it shows.
    fn press(h: &mut Headless, key: serde_json::Value) -> Option<(&'static str, bool)> {
        h.request("ui.key", key, Duration::from_secs(10));
        // (the scroll is animated)
        for _ in 0..30 {
            h.step();
        }
        let ctx = &h.view.ctx;
        let focused = ctx.memory(|m| m.focused()).and_then(|id| ctx.read_response(id))?;
        buttons(h).into_iter().find(|(_, rect, _)| *rect == focused.rect).map(|(id, _, shown)| (id, shown))
    }

    /// In a window too short for both groups (a small one, or a large interface zoom) no button covers
    /// another, and each one shows, at the top or once the strip is scrolled down.
    #[test]
    fn in_a_short_strip_no_button_covers_another_and_each_can_be_reached() {
        // the second and third are 1280 x 800 at zoom 1.5 and 1600 x 1000 at zoom 2
        for size in [[900.0, 560.0], [853.0, 533.0], [800.0, 500.0], [1600.0, 1000.0]] {
            let case = format!("{}x{}", size[0], size[1]);
            let mut h = headless(lightcraft_engine::Session::new(), size);
            let before = buttons(&h);
            for pair in before.windows(2) {
                let ((a, ra, _), (b, rb, _)) = (pair[0], pair[1]);
                assert!(rb.top() >= ra.bottom(), "{case}: {b} {rb:?} overlaps {a} {ra:?}");
            }
            assert!(before[0].2, "{case}: Presets shows");
            wheel(&mut h, -2000.0);
            let after = buttons(&h);
            for ((id, _, shown_before), (_, _, shown_after)) in before.iter().zip(&after) {
                assert!(*shown_before || *shown_after, "{case}: {id} never shows");
            }
            if size == [1600.0, 1000.0] {
                // with room for both groups nothing scrolls and Keywords stays at the bottom
                assert!(before.iter().all(|b| b.2), "{case}: every button shows");
                assert_eq!(before.iter().map(|b| b.1).collect::<Vec<_>>(), after.iter().map(|b| b.1).collect::<Vec<_>>(), "{case}: nothing scrolls");
                let gap = before[9].1.top() - before[8].1.bottom();
                assert!(gap > 100.0, "{case}: Keywords stays at the bottom, {gap} below More");
            }
        }
    }

    /// In a strip too short for both groups, the button the keyboard focus moves to is scrolled into view: by
    /// Tab down the strip, by Shift+Tab from after it and by an arrow key.
    #[test]
    fn in_a_short_strip_the_focused_button_is_brought_into_view() {
        // with a photo open, so every button takes the focus
        let mut h = headless(lightcraft_engine::Session::with_demo(), [900.0, 560.0]);
        assert!(h.app.session.active().is_some(), "the demo opens a photo");
        assert!(!buttons(&h)[10].2, "Info starts out of view");
        let tab = json!({"key": "Tab"});
        let mut reached = Vec::new();
        for _ in 0..100 {
            let Some((id, shown)) = press(&mut h, tab.clone()) else { continue };
            assert!(shown, "{id} has the keyboard focus but is out of view");
            reached.push(id);
            if id == "icon:info" {
                break;
            }
        }
        assert!(reached.contains(&"icon:keywords") && reached.contains(&"icon:info"), "Tab reaches Keywords and Info: {reached:?}");

        assert!((0..100).any(|_| press(&mut h, tab.clone()).is_none()), "Tab leaves the strip");
        wheel(&mut h, 2000.0);
        assert!(!buttons(&h)[10].2, "scrolled up, Info is out of view");
        let shift_tab = json!({"key": "Tab", "shift": true});
        assert_eq!((0..100).find_map(|_| press(&mut h, shift_tab.clone())), Some(("icon:info", true)), "Shift+Tab from after the strip");

        assert!((0..100).any(|_| press(&mut h, shift_tab.clone()) == Some(("icon:keywords", true))), "Shift+Tab reaches Keywords");
        wheel(&mut h, 2000.0);
        assert!(!buttons(&h)[10].2, "scrolled up, Info is out of view");
        assert_eq!(press(&mut h, json!({"key": "down"})), Some(("icon:info", true)), "Down from Keywords");
    }

    /// In a strip that scrolls, a click near a button's right edge goes to the button, not to a scroll bar.
    #[test]
    fn in_a_short_strip_the_right_edge_of_a_button_takes_its_click() {
        let mut h = headless(lightcraft_engine::Session::with_demo(), [900.0, 560.0]);
        let crop = rect(&h, "icon:crop");
        h.request("ui.click", json!({"x": crop.right() - 4.0, "y": crop.center().y}), Duration::from_secs(10));
        assert_eq!(h.app.ui.right, RightPanel::Crop);
    }
}
