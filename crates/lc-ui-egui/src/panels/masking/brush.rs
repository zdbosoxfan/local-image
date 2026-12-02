//! The brush settings, while the brush is in hand.

use lightcraft_develop::{ControlSpec, Section, Track};

use crate::LightcraftApp;
use crate::theme::Tokens;
use crate::widgets::text_button;

pub(crate) fn brush_settings(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    egui::Frame::NONE.inner_margin(egui::Margin { left: 24, right: 22, top: 6, bottom: 0 }).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(li_i18n::library::t("Brush")).font(t.semibold(13.0)));
            if text_button(ui, "brushAdd", li_i18n::library::t("Add"), app.ui.mask.brush_mode != crate::mask_ui::BrushMode::Erase).clicked() {
                app.ui.mask.brush_mode = crate::mask_ui::BrushMode::Add;
            }
            if text_button(ui, "brushErase", li_i18n::library::t("Erase"), app.ui.mask.brush_mode == crate::mask_ui::BrushMode::Erase).clicked() {
                app.ui.mask.brush_mode = crate::mask_ui::BrushMode::Erase;
            }
        });
        let mut auto = app.ui.brush_auto_mask;
        if ui
            .checkbox(&mut auto, li_i18n::library::t("Auto Mask"))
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
