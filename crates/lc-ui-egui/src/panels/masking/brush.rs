//! The brush settings, while the brush is in hand.

use lightcraft_develop::{ControlSpec, MaskShape, Section, Track};

use crate::LightcraftApp;
use crate::mask_ui::BrushMode;
use crate::theme::Tokens;
use crate::widgets::{checkbox, segmented};

/// The brush's mode (Add, Subtract, Erase), Auto Mask, then Size, Feather and Flow. Erase with no
/// brush component chosen has nothing to erase from, and says so.
pub(crate) fn brush_settings(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    egui::Frame::NONE.inner_margin(egui::Margin { left: 24, right: 22, top: 6, bottom: 0 }).show(ui, |ui| {
        ui.label(egui::RichText::new(li_i18n::library::t("Brush")).font(t.semibold(13.0)));
        let modes = [BrushMode::Add, BrushMode::Subtract, BrushMode::Erase];
        let at = modes.iter().position(|m| *m == app.ui.mask.brush_mode);
        if let Some(i) = segmented(ui, "brushMode", &[("Add", "add"), ("Subtract", "subtract"), ("Erase", "erase")], at, 3) {
            app.ui.mask.brush_mode = modes[i];
        }
        if app.ui.mask.brush_mode == BrushMode::Erase && !brush_chosen(app) {
            ui.label(egui::RichText::new(li_i18n::library::t("Choose a brush component to erase from")).color(t.text_dim));
        }
        let mut auto = app.ui.brush_auto_mask;
        if checkbox(ui, "brushAutoMask", &mut auto, "Auto Mask")
            .on_hover_text(li_i18n::library::t("Paint only areas like the one under the brush"))
            .changed()
        {
            app.ui.brush_auto_mask = auto;
        }
    });
    for (id, label, min, max, get) in [
        ("ui.brushSize", "Size", 1.0, 100.0, (app.ui.brush_size * 400.0) as f64),
        ("ui.brushFeather", "Feather", 0.0, 100.0, app.ui.brush_feather as f64),
        ("ui.brushFlow", "Flow", 1.0, 100.0, app.ui.brush_flow as f64),
    ] {
        let s = ControlSpec { id, label, section: Section::Light, min, max, default: min, step: 1.0, decimals: 0, track: Track::Plain };
        let out =
            crate::widgets::numeric_slider(ui, &s, get, true, None, crate::widgets::numeric_owner(app, ("mask-tools", app.session.active_mask)));
        if let Some(v) = out.value {
            match id {
                "ui.brushSize" => app.ui.brush_size = (v / 400.0) as f32,
                "ui.brushFeather" => app.ui.brush_feather = v as f32,
                _ => app.ui.brush_flow = v as f32,
            }
        }
    }
}

/// Whether the chosen component of the active mask is a brush.
fn brush_chosen(app: &LightcraftApp) -> bool {
    let Some(k) = app.ui.mask.chosen_component else { return false };
    let mask = app.session.active().and_then(|id| app.session.develop_of(id)).zip(app.session.active_mask);
    mask.and_then(|(d, mid)| {
        d.masks.iter().find(|m| m.id == mid).and_then(|m| m.components.get(k)).map(|c| matches!(c.shape, MaskShape::Brush { .. }))
    })
    .unwrap_or(false)
}
