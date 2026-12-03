//! The Masking panel's mask list, pinned above the panel's scrolling part: Background, one row
//! per mask (its on/off dot, its name, a bin on the chosen row) and New Mask. The MASKS title
//! folds the list to the chosen row; the eye beside it shows the overlay, the arrow its options.

use egui::{Align2, Sense, vec2};
use lightcraft_catalog::PhotoId;
use lightcraft_develop::Mask;
use serde_json::json;

use super::menus::{mask_menu, overlay_options};
use super::tool_down_if_held;
use crate::LightcraftApp;
use crate::icons::Icon;
use crate::panels::layer_bar::select_background;
use crate::panels::right::header;
use crate::theme::Tokens;
use crate::widgets::{disclosure, dot_toggle, dropdown, icon_button, register, text_button};

const ROW_H: f32 = 26.0;
/// The most rows the list shows before it scrolls.
const MAX_ROWS: f32 = 6.0;
/// Height kept for the chosen mask's sections under the list (Greycard's, mask.slint:55-79).
const KEEP_FOR_SECTIONS: f32 = 214.0;

pub fn show(app: &mut LightcraftApp, ui: &mut egui::Ui, id: PhotoId) {
    let t = Tokens::get(ui.ctx());
    let d = app.session.develop_of(id).unwrap_or_default();
    header(ui, "Mask");
    egui::Frame::NONE.inner_margin(egui::Margin { left: 16, right: 16, top: 0, bottom: 8 }).show(ui, |ui| {
        ui.horizontal(|ui| {
            let folded = app.ui.mask.list_folded;
            let title = disclosure(ui, "maskListFold", li_i18n::library::t("Masks"), !folded, ui.available_width() - 56.0, false);
            if title.on_hover_text(li_i18n::library::t(if folded { "Show every mask" } else { "Show only the chosen mask" })).clicked() {
                app.ui.mask.list_folded = !folded;
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let options =
                    dropdown(ui, "maskOverlayOptions", "", t.font(12.0), t.text_label).on_hover_text(li_i18n::library::t("Overlay options"));
                egui::Popup::menu(&options).show(|ui| overlay_options(app, ui));
                let on = app.ui.mask_overlay;
                if icon_button(ui, "maskOverlay", Icon::Eye, vec2(24.0, 24.0), on, true, "Show Overlay (O)").clicked() {
                    app.ui.mask_overlay = !on;
                }
            });
        });
        let chosen = app.session.active_mask.filter(|mid| d.masks.iter().any(|m| m.id == *mid));
        if app.ui.mask.list_folded {
            match d.masks.iter().position(|m| Some(m.id) == chosen) {
                Some(i) => mask_row(app, ui, &d.masks[i], i, d.masks.len(), true),
                None => background_row(app, ui, true),
            }
        } else {
            let room = ui.ctx().content_rect().height() - ui.min_rect().bottom() - KEEP_FOR_SECTIONS;
            let height = ((d.masks.len() + 1) as f32 * ROW_H).min(room.clamp(ROW_H, MAX_ROWS * ROW_H));
            egui::ScrollArea::vertical().id_salt("maskList").max_height(height).auto_shrink([false, true]).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                background_row(app, ui, chosen.is_none());
                for (i, m) in d.masks.iter().enumerate() {
                    mask_row(app, ui, m, i, d.masks.len(), Some(m.id) == chosen);
                }
            });
        }
        ui.add_space(6.0);
        if text_button(ui, "maskNew:empty", "New Mask", false).clicked() {
            new_mask(app, ui.ctx());
        }
    });
}

/// New Mask: an empty mask, chosen, with its name field focused.
fn new_mask(app: &mut LightcraftApp, ctx: &egui::Context) {
    let Some(mid) = empty_mask(app, ctx) else { return };
    let name =
        app.session.active().and_then(|id| app.session.develop_of(id)).and_then(|d| d.masks.iter().find(|m| m.id == mid).map(|m| m.name.clone()));
    app.ui.renaming_mask = name.map(|n| (mid, n));
}

/// New Mask's mask: empty, chosen and fresh (taken back if nothing changes it). Its id.
pub(crate) fn empty_mask(app: &mut LightcraftApp, ctx: &egui::Context) -> Option<u32> {
    tool_down_if_held(app, ctx);
    app.run("mask.add", json!({"kind": "empty"})).ok()?;
    let mid = app.session.active_mask?;
    app.ui.mask.fresh_mask = Some(mid);
    app.ui.mask.chosen_component = None;
    Some(mid)
}

/// A row's rect, filled as chosen or hovered.
fn row_rect(ui: &mut egui::Ui, chosen: bool) -> (egui::Rect, egui::Response) {
    let t = Tokens::get(ui.ctx());
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_H), Sense::click());
    let fill = if chosen {
        t.tool_active
    } else if resp.hovered() {
        t.hover.gamma_multiply(0.7)
    } else {
        egui::Color32::TRANSPARENT
    };
    ui.painter().rect_filled(r, 4.0, fill);
    (r, resp)
}

fn background_row(app: &mut LightcraftApp, ui: &mut egui::Ui, chosen: bool) {
    let t = Tokens::get(ui.ctx());
    let (r, resp) = row_rect(ui, chosen);
    let name = li_i18n::library::t("Background");
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, true, chosen, name));
    register(ui.ctx(), "maskBackground", r);
    ui.painter().text(r.left_center() + vec2(24.0, 0.0), Align2::LEFT_CENTER, name, t.font(13.0), if chosen { t.text } else { t.text_label });
    if resp.on_hover_text(li_i18n::library::t("The whole photo, before the masks")).clicked() {
        tool_down_if_held(app, ui.ctx());
        app.ui.mask.fresh_mask = None;
        select_background(app);
    }
}

fn mask_row(app: &mut LightcraftApp, ui: &mut egui::Ui, m: &Mask, index: usize, count: usize, chosen: bool) {
    let t = Tokens::get(ui.ctx());
    let (r, resp) = row_rect(ui, chosen);
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, true, chosen, &m.name));
    register(ui.ctx(), format!("mask:{}", m.id), r);
    let mut row = ui.new_child(egui::UiBuilder::new().max_rect(r.shrink2(vec2(4.0, 0.0))).layout(egui::Layout::left_to_right(egui::Align::Center)));
    let dot = dot_toggle(&mut row, &format!("maskVisible:{}", m.id), m.visible, "Show/hide mask");
    if dot.clicked() {
        let _ = app.run("mask.visible", json!({"id": m.id}));
    }
    let bin = chosen.then(|| {
        row.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            icon_button(ui, &format!("maskDelete:{}", m.id), Icon::Trash, vec2(22.0, 22.0), false, true, "Delete Mask")
        })
        .inner
    });
    let right = bin.as_ref().map_or(r.right() - 4.0, |b| b.rect.left() - 4.0);
    let color = if !m.visible {
        t.text_disabled
    } else if chosen {
        t.text
    } else {
        t.text_label
    };
    let mut job = egui::text::LayoutJob::simple_singleline(m.name.clone(), t.font(13.0), color);
    job.wrap = egui::text::TextWrapping::truncate_at_width((right - dot.rect.right() - 6.0).max(0.0));
    let galley = ui.painter().layout_job(job);
    ui.painter().galley(egui::pos2(dot.rect.right() + 6.0, r.center().y - galley.size().y / 2.0), galley, color);
    if ui.rect_contains_pointer(r) {
        app.ui.mask.hover_mask = Some(m.id);
        app.ui.mask.hover_dot = dot.hovered();
    }
    if bin.is_some_and(|b| b.clicked()) {
        tool_down_if_held(app, ui.ctx());
        let _ = app.run("mask.delete", json!({"id": m.id}));
        return;
    }
    if resp.clicked() && !chosen {
        tool_down_if_held(app, ui.ctx());
        app.ui.mask.fresh_mask = None;
        app.ui.mask.chosen_component = None;
        let _ = app.run("mask.select", json!({"id": m.id}));
    }
    if resp.double_clicked() {
        // the name is edited in the mask's card
        app.ui.renaming_mask = Some((m.id, m.name.clone()));
    }
    resp.context_menu(|ui| mask_menu(app, ui, m.id, &m.name, m.visible, index, count));
}
