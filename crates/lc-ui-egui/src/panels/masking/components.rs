//! The chosen mask's components: one row each with its on/off dot, its sign (+ − ∩) and kind,
//! a retry triangle when its model run failed for good, a face to pick its person by when a
//! People part asks which person it is of, invert and delete. Clicking a row chooses it (its
//! settings show under the list); a double-click renames it. Under them, the offer to use a person
//! just picked on the other photos the shape went to.

use egui::{Sense, vec2};
use lightcraft_catalog::PhotoId;
use lightcraft_develop::{Mask, MaskComponent, MaskOp, MaskShape};
use serde_json::json;

use super::menus::component_row_menu;
use crate::LightcraftApp;
use crate::icons::{Icon, paint};
use crate::theme::Tokens;
use crate::widgets::{dot_toggle, icon_button, register};

pub(super) fn show(app: &mut LightcraftApp, ui: &mut egui::Ui, photo: PhotoId, m: &Mask) {
    let t = Tokens::get(ui.ctx());
    if m.components.is_empty() {
        return;
    }
    ui.label(egui::RichText::new(li_i18n::library::t("Components")).color(t.text_dim));
    for (k, c) in m.components.iter().enumerate() {
        ui.push_id(("maskShape", m.id, k), |ui| row(app, ui, photo, m, k, c));
    }
    super::people::use_on_all_row(app, ui, photo, m.id);
    ui.add_space(6.0);
}

/// A component's name: its own, else its kind's ("People · Face", a Describe's “text”).
pub(super) fn label(c: &MaskComponent) -> String {
    if let Some(name) = &c.name {
        return name.clone();
    }
    let kind = li_i18n::library::t(lightcraft_develop::kind_of(&c.shape).label);
    match &c.shape {
        MaskShape::People { parts, .. } => {
            let part = parts.first().and_then(|p| li_seg::sam3::label_of(p)).unwrap_or_default();
            format!("{kind} · {}", li_i18n::library::t(part))
        }
        MaskShape::Landscape { class, .. } => format!("{kind} · {}", li_i18n::library::t(li_seg::landscape::label_of(class).unwrap_or(class))),
        MaskShape::Prompt { text, .. } => format!("“{text}”"),
        _ => kind.to_string(),
    }
}

fn sign(op: MaskOp) -> &'static str {
    match op {
        MaskOp::Add => "+",
        MaskOp::Subtract => "−",
        MaskOp::Intersect => "∩",
    }
}

fn row(app: &mut LightcraftApp, ui: &mut egui::Ui, photo: PhotoId, m: &Mask, k: usize, c: &MaskComponent) {
    let t = Tokens::get(ui.ctx());
    let label = label(c);
    let chosen = app.ui.mask.chosen_component == Some(k);
    let fill = if chosen { t.tool_active } else { egui::Color32::TRANSPARENT };
    egui::Frame::NONE.fill(fill).corner_radius(4).inner_margin(egui::Margin::symmetric(2, 1)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            let tip = if c.enabled { "Turn this component off" } else { "Turn this component on" };
            if dot_toggle(ui, &format!("maskShapeDot:{}:{k}", m.id), c.enabled, tip).clicked() {
                let _ = app.run("mask.component", json!({"id": m.id, "component": k, "action": "enabled", "enabled": !c.enabled}));
            }
            if let Some((_, _, name)) = app.ui.renaming_component.as_mut().filter(|(mid, i, _)| *mid == m.id && *i == k) {
                // inline rename: Enter (or leaving the field) commits, Escape cancels
                let r = ui.add(egui::TextEdit::singleline(name).desired_width(ui.available_width()).id_salt(("compRename", m.id, k)));
                register(ui.ctx(), format!("componentRename:{k}"), r.rect);
                if !app.host_modal && !r.has_focus() && !r.lost_focus() {
                    r.request_focus();
                }
                if !app.host_modal && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    app.ui.renaming_component = None;
                } else if !app.host_modal && r.lost_focus() {
                    let name = name.trim().to_string();
                    app.ui.renaming_component = None;
                    if Some(&name) != c.name.as_ref() {
                        let _ = app.run("mask.component", json!({"id": m.id, "component": k, "action": "rename", "name": name}));
                    }
                }
                return;
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let id = |what: &str| format!("{what}:{}:{k}", m.id);
                if icon_button(ui, &id("maskShapeDelete"), Icon::Close, vec2(22.0, 22.0), false, true, "Delete component").clicked() {
                    delete(app, ui.ctx(), m.id, k);
                    return;
                }
                if icon_button(ui, &id("maskShapeInvert"), Icon::Invert, vec2(22.0, 22.0), c.invert, true, "Invert component").clicked() {
                    let _ = app.run("mask.component", json!({"id": m.id, "component": k, "action": "invert"}));
                }
                let ask = app.session.people_asks(photo).into_iter().find(|(mid, i, _)| (*mid, *i) == (m.id, k)).map(|(_, _, a)| a.clone());
                if let Some(ask) = ask
                    && marker(ui, &id("maskShapeAsk"), Icon::FaceBox, t.caution, super::people::words(&ask)).clicked()
                {
                    super::people::change(app, ui.ctx(), m.id, k);
                }
                let tip = li_i18n::library::t("This mask could not be made. Click to try again.");
                if app.ui.mask.failed.contains(&(photo, m.id, k)) && marker(ui, &id("maskShapeRetry"), Icon::Warning, t.reject, tip).clicked() {
                    app.ui.mask.failed.remove(&(photo, m.id, k));
                    app.ui.mask.tries.remove(&(photo, m.id, k));
                    if let Err(e) = app.run("mask.retry", json!({"id": m.id, "component": k})) {
                        app.toast_error(ui.ctx(), e);
                    }
                }
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    let text = format!("{} {label}", sign(c.op));
                    let color = if c.enabled { t.text } else { t.text_disabled };
                    let resp = ui.add(egui::Label::new(egui::RichText::new(text).color(color)).truncate().sense(Sense::click()));
                    let resp = ui.interact(resp.rect.with_max_x(ui.max_rect().right()), resp.id.with("row"), Sense::click()).union(resp);
                    register(ui.ctx(), format!("maskShape:{}:{k}", m.id), resp.rect);
                    if resp.clicked() && !chosen {
                        if app.ui.mask.placing.as_ref().is_some_and(|p| p.component != Some(k)) {
                            super::tool_down_if_held(app, ui.ctx());
                        }
                        app.ui.mask.chosen_component = Some(k);
                    }
                    if resp.double_clicked() {
                        app.ui.renaming_component = Some((m.id, k, label.clone()));
                    }
                    resp.context_menu(|ui| component_row_menu(app, ui, m.id, k, &label, m.components.len()));
                });
            });
        });
    });
}

/// Delete component `k` of mask `mask`: the tool in hand goes down first, as Esc puts it down. A
/// gradient never drawn is taken back by that, and it is the last row: when it was row `k`, that
/// row is gone already.
pub(super) fn delete(app: &mut LightcraftApp, ctx: &egui::Context, mask: u32, k: usize) {
    super::tool_down_if_held(app, ctx);
    app.ui.mask.chosen_component = None;
    let rows = app
        .session
        .active()
        .and_then(|id| app.session.develop_of(id))
        .and_then(|d| d.masks.iter().find(|m| m.id == mask).map(|m| m.components.len()));
    if rows.is_none_or(|n| k >= n) {
        return;
    }
    if let Err(e) = app.run("mask.component", json!({"id": mask, "component": k, "action": "delete"})) {
        app.toast_error(ctx, e);
    }
}

/// A row's state that a click acts on, drawn as `icon` in `colour`: the failed-for-good triangle
/// (the model runs again) or the face of a People part asking for its person (the people show).
fn marker(ui: &mut egui::Ui, id: &str, icon: Icon, colour: egui::Color32, tip: &str) -> egui::Response {
    let t = Tokens::get(ui.ctx());
    let (r, resp) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, tip));
    register(ui.ctx(), id, r);
    paint(ui.painter(), r.shrink(4.0), icon, if resp.hovered() { t.text } else { colour });
    resp.on_hover_text(tip)
}
