//! The Masking panel's menus: a mask row's, a component row's and the overlay options.

use egui::vec2;
use lightcraft_develop::{ControlSpec, MaskOp, Section, Track};
use serde_json::json;

use super::OVERLAY_COLORS;
use super::add::{AddTo, menu};
use crate::LightcraftApp;
use crate::theme::Tokens;
use crate::widgets::{checkbox, color_swatch, register};

/// One row of a menu, in the app's menu style.
fn item(ui: &mut egui::Ui, label: &str, enabled: bool) -> egui::Response {
    li_commands::widgets::command_menu_item(ui, li_commands::widgets::menu_row_button(ui, label), label, enabled, None, |_, _, _, _| {})
}

/// The right-click menu of a mask in the Masks list.
pub(super) fn mask_menu(app: &mut LightcraftApp, ui: &mut egui::Ui, id: u32, name: &str, visible: bool, index: usize, count: usize) {
    let mut run = |ui: &mut egui::Ui, label: &str, enabled: bool, cmd: &str, p: serde_json::Value| {
        if item(ui, li_i18n::library::t(label), enabled).clicked() {
            let _ = app.run(cmd, p);
            ui.close();
        }
    };
    run(ui, "Duplicate Mask", true, "mask.duplicate", json!({"id": id}));
    run(ui, "Duplicate and Invert Mask", true, "mask.duplicate", json!({"id": id, "invert": true}));
    run(ui, "Invert Mask", true, "mask.invert", json!({"id": id}));
    run(ui, if visible { "Hide Mask" } else { "Show Mask" }, true, "mask.visible", json!({"id": id}));
    ui.separator();
    run(ui, "Move Up", index > 0, "mask.move", json!({"id": id, "delta": -1}));
    run(ui, "Move Down", index + 1 < count, "mask.move", json!({"id": id, "delta": 1}));
    ui.separator();
    if item(ui, li_i18n::library::t("Rename…"), true).clicked() {
        app.ui.renaming_mask = Some((id, name.to_string()));
        ui.close();
    }
    if item(ui, li_i18n::library::t("Delete Mask"), true).clicked() {
        super::tool_down_if_held(app, ui.ctx());
        let _ = app.run("mask.delete", json!({"id": id}));
        ui.close();
    }
}

/// How the selected mask is shown: overlay mode, colour, opacity, pins.
pub(crate) fn overlay_options(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    use lightcraft_pipeline::MaskView;
    let t = Tokens::get(ui.ctx());
    checkbox(ui, "maskOverlayDrawingOnly", &mut app.ui.mask_overlay_drawing_only, "Only while drawing");
    let view = MaskView::parse(&app.ui.mask_overlay_mode).unwrap_or_default();
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(li_i18n::library::t("Overlay")).color(t.text_dim));
        let r = crate::widgets::dropdown(ui, "maskOverlayMode", view.label(), t.font(12.5), t.text_label);
        egui::Popup::menu(&r).show(|ui| {
            for v in MaskView::ALL {
                if ui.selectable_label(v == view, v.label()).clicked() {
                    let _ = app.run("view.maskOverlayMode", json!({"mode": v.name()}));
                }
            }
        });
    });
    let colored = matches!(view, MaskView::Color | MaskView::ColorOnBw);
    if colored {
        ui.horizontal(|ui| {
            for c in OVERLAY_COLORS {
                let id = format!("maskOverlayColor:{:02x}{:02x}{:02x}", c[0], c[1], c[2]);
                let color = egui::Color32::from_rgb(c[0], c[1], c[2]);
                let label = li_i18n::library::t("Overlay colour");
                if color_swatch(ui, &id, color, vec2(18.0, 18.0), Some(app.ui.mask_overlay_color == c), label).clicked() {
                    let _ = app.run("view.maskOverlayColor", json!({"color": c}));
                }
            }
        });
    }
    let spec = ControlSpec {
        id: "ui.maskOverlayOpacity",
        label: "Opacity",
        section: Section::Light,
        min: 0.0,
        max: 100.0,
        default: 50.0,
        step: 1.0,
        decimals: 0,
        track: Track::Plain,
    };
    let out = crate::widgets::numeric_slider(
        ui,
        &spec,
        app.ui.mask_overlay_opacity as f64,
        colored && app.ui.mask_overlay,
        None,
        crate::widgets::numeric_owner(app, ("mask-tools", app.session.active_mask)),
    );
    if let Some(v) = out.value {
        app.ui.mask_overlay_opacity = v as f32;
    }
    let mut pins = app.ui.mask_pins;
    if checkbox(ui, "maskPins", &mut pins, "Show Pins").changed() {
        let _ = app.run("view.maskPins", json!({"show": pins}));
    }
}

/// The right-click / "…" menu of one component of the selected mask.
pub(super) fn component_row_menu(app: &mut LightcraftApp, ui: &mut egui::Ui, mask: u32, k: usize, label: &str, count: usize) {
    let mut run = |ui: &mut egui::Ui, text: &str, p: serde_json::Value| {
        if item(ui, text, true).clicked() {
            let mut p = p;
            p["id"] = json!(mask);
            p["component"] = json!(k);
            let _ = app.run("mask.component", p);
            ui.close();
        }
    };
    run(ui, li_i18n::library::t("Invert"), json!({"action": "invert"}));
    run(ui, &li_i18n::tr_format!("Duplicate \"{label}\"", label = label), json!({"action": "duplicate"}));
    if k > 0 {
        ui.menu_button(li_i18n::library::t("Mode"), |ui| {
            for (op, text) in [("add", "Add"), ("subtract", "Subtract"), ("intersect", "Intersect")] {
                run(ui, li_i18n::library::t(text), json!({"action": "op", "op": op}));
            }
        });
    }
    ui.menu_button(li_i18n::library::t("Intersect with"), |ui| menu(app, ui, AddTo::Mask(MaskOp::Intersect), "maskComp:intersect:"));
    ui.menu_button(li_i18n::library::t("Subtract"), |ui| menu(app, ui, AddTo::Mask(MaskOp::Subtract), "maskComp:subtract:"));
    ui.separator();
    if item(ui, li_i18n::library::t("Rename…"), true).clicked() {
        app.ui.renaming_component = Some((mask, k, label.to_string()));
        ui.close();
    }
    let del = if count == 1 {
        li_i18n::tr_format!("Delete \"{label}\" (and the mask)", label = label)
    } else {
        li_i18n::tr_format!("Delete \"{label}\"", label = label)
    };
    let r = item(ui, &del, true);
    register(ui.ctx(), "maskComp:delete", r.rect);
    if r.clicked() {
        super::components::delete(app, ui.ctx(), mask, k);
        ui.close();
    }
}
