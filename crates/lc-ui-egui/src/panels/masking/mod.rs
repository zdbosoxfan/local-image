//! The Masking panel, in Greycard's layout: the mask list pinned at the top ([`list`]), then the
//! chosen mask's card ([`card`]), its components ([`components`]), the brush while it is in hand
//! ([`brush`]), Add to Mask ([`add`]) and the mask's own develop sections; [`people`] picks the
//! person a People part is of.

use lightcraft_catalog::PhotoId;
use lightcraft_develop::{ControlSpec, LocalAdjustments, Section, Track};
use serde_json::json;

pub(crate) mod add;
mod brush;
mod card;
mod components;
pub(crate) mod list;
mod menus;
pub(crate) mod people;

pub(crate) use brush::brush_settings;
pub(crate) use menus::overlay_options;

use super::edit::apply_slider_out;
use crate::LightcraftApp;
use crate::mask_ui::{self, Tool};
use crate::theme::Tokens;
use crate::widgets::divider;
use egui::pos2;

const fn spec(id: &'static str, label: &'static str, min: f64, max: f64, step: f64, decimals: u8, track: Track) -> ControlSpec {
    ControlSpec { id, label, section: Section::Light, min, max, default: 0.0, step, decimals, track }
}

/// Local adjustment sliders (key = `LocalAdjustments` field name).
pub const LOCAL: &[ControlSpec] = &[
    spec("temp", "Temp", -100.0, 100.0, 1.0, 0, Track::Temp),
    spec("tint", "Tint", -100.0, 100.0, 1.0, 0, Track::Tint),
    spec("exposure", "Exposure", -4.0, 4.0, 0.01, 2, Track::Centered),
    spec("contrast", "Contrast", -100.0, 100.0, 1.0, 0, Track::Centered),
    spec("highlights", "Highlights", -100.0, 100.0, 1.0, 0, Track::Centered),
    spec("shadows", "Shadows", -100.0, 100.0, 1.0, 0, Track::Centered),
    spec("whites", "Whites", -100.0, 100.0, 1.0, 0, Track::Centered),
    spec("blacks", "Blacks", -100.0, 100.0, 1.0, 0, Track::Centered),
    spec("texture", "Texture", -100.0, 100.0, 1.0, 0, Track::Centered),
    spec("clarity", "Clarity", -100.0, 100.0, 1.0, 0, Track::Centered),
    spec("dehaze", "Dehaze", -100.0, 100.0, 1.0, 0, Track::Centered),
    spec("hue", "Hue", -100.0, 100.0, 1.0, 0, Track::Rainbow),
    spec("saturation", "Saturation", -100.0, 100.0, 1.0, 0, Track::Gradient { from: "#7a7a7a", to: "#e04a3a" }),
    spec("sharpness", "Sharpness", -100.0, 100.0, 1.0, 0, Track::Centered),
    spec("noise", "Noise", -100.0, 100.0, 1.0, 0, Track::Centered),
    spec("moire", "Moiré", -100.0, 100.0, 1.0, 0, Track::Centered),
    spec("defringe", "Defringe", -100.0, 100.0, 1.0, 0, Track::Centered),
];

pub fn local_get(a: &LocalAdjustments, key: &str) -> f64 {
    serde_json::to_value(a).ok().and_then(|v| v.get(key).and_then(|x| x.as_f64())).unwrap_or(0.0)
}

/// Everything under the pinned list ([`list::show`]): with a mask chosen, its card, components,
/// brush settings, Add to Mask, the AI status and the mask's own sections.
pub fn show(app: &mut LightcraftApp, ui: &mut egui::Ui, id: PhotoId) {
    let d = app.session.develop_of(id).unwrap_or_default();
    let Some(m) = app.session.active_mask.and_then(|mid| d.masks.iter().find(|m| m.id == mid)) else {
        let t = Tokens::get(ui.ctx());
        let hint = if d.masks.is_empty() { "No masks yet. New Mask starts one." } else { "Choose a mask, or New Mask to start one." };
        egui::Frame::NONE.inner_margin(egui::Margin { left: 24, right: 22, top: 10, bottom: 14 }).show(ui, |ui| {
            ui.label(egui::RichText::new(li_i18n::library::t(hint)).color(t.text_dim));
        });
        return;
    };
    // the chosen component belongs to the mask it was chosen in
    let owner = egui::Id::new("maskChosenFor");
    if ui.data(|data| data.get_temp::<u32>(owner)) != Some(m.id) {
        app.ui.mask.chosen_component = None;
        ui.data_mut(|data| data.insert_temp(owner, m.id));
    }
    // the last shape added is chosen until another is
    if app.ui.mask.chosen_component.is_none_or(|k| k >= m.components.len()) {
        app.ui.mask.chosen_component = m.components.len().checked_sub(1);
    }
    card::show(app, ui, m);
    egui::Frame::NONE.inner_margin(egui::Margin { left: 24, right: 22, top: 4, bottom: 10 }).show(ui, |ui| {
        components::show(app, ui, id, m);
        if let Some(k) = app.ui.mask.chosen_component {
            ui.push_id(("mask-component", m.id, k), |ui| card::shape_settings(app, ui, m.id, k, &m.components[k].shape));
        }
    });
    if app.ui.tool == Tool::Brush.as_str() {
        brush::brush_settings(app, ui);
    }
    egui::Frame::NONE.inner_margin(egui::Margin { left: 24, right: 22, top: 6, bottom: 10 }).show(ui, |ui| {
        add::block(app, ui, m);
        super::ai_status::show(app, ui);
    });
    divider(ui);
    // a look slider moving hides the overlay, so the look shows
    let look = (m.tools.clone(), m.adjust);
    super::edit::layer_sections(app, ui, id, m);
    let moved = app.session.develop_of(id).and_then(|d| d.masks.iter().find(|n| n.id == m.id).map(|n| (n.tools.clone(), n.adjust)));
    if moved.is_some_and(|now| now != look) {
        mask_ui::overlay_off_for_look(app);
    }
    ui.add_space(20.0);
}

/// The quick local sliders (Lightroom's mask sliders: added up across masks, with local-only
/// tools such as Hue, Sharpness, Noise, Moiré, Defringe), collapsible; a dot when any is set.
pub(crate) fn local_section(app: &mut LightcraftApp, ui: &mut egui::Ui, m: &lightcraft_develop::Mask) {
    if (LocalAdjustments { amount: m.adjust.amount, ..Default::default() }) == m.adjust {
        return;
    }
    // Legacy imports retain their original local sliders.
    let open = !app.ui.section_open("layer-local-collapsed");
    let (resp, _) = crate::widgets::section_header(ui, "layer-local", "Lightroom local adjustments", open, None);
    let set = LocalAdjustments { amount: m.adjust.amount, ..Default::default() } != m.adjust;
    if set {
        let t = Tokens::get(ui.ctx());
        let w = ui.painter().layout_no_wrap(li_i18n::library::t("Lightroom local adjustments").to_string(), t.semibold(14.0), t.text).size().x;
        ui.painter().circle_filled(pos2(resp.rect.left() + 52.0 + w, resp.rect.center().y), 3.5, t.accent);
    }
    if resp.clicked() {
        app.ui.toggle_section("layer-local-collapsed");
    }
    if open {
        for s in LOCAL {
            let v = local_get(&m.adjust, s.id);
            let out =
                crate::widgets::numeric_slider(ui, s, v, true, None, crate::widgets::numeric_owner(app, ("mask-tools", app.session.active_mask)));
            apply_slider_out(app, s, out, |app, v| app.run("mask.adjust", json!({"values": {s.id: v}})));
        }
        ui.add_space(6.0);
    }
    divider(ui);
}

/// Overlay colours offered as swatches (the colour of the selected one is used for the tint).
pub const OVERLAY_COLORS: [[u8; 3]; 5] = [[230, 30, 40], [40, 200, 70], [40, 110, 240], [250, 210, 30], [255, 255, 255]];

/// The active mask and the index of its last component: where a shape just added went.
pub(crate) fn last_component(app: &LightcraftApp) -> Option<(u32, usize)> {
    let mid = app.session.active_mask?;
    let d = app.session.develop_of(app.session.active()?)?;
    let n = d.masks.iter().find(|m| m.id == mid)?.components.len();
    Some((mid, n.checked_sub(1)?))
}

/// Leaving the mask or component in hand for another, or deleting it, puts the tool down as Esc
/// does: a gradient never drawn and a mask New Mask made for it are taken back.
fn put_down(app: &mut LightcraftApp, ctx: &egui::Context) {
    if mask_ui::held(app) {
        super::detail::mask_tools::tool_down(app, ctx);
    }
}

/// Put `tool` in hand on component `k` of mask `mask`, which becomes the chosen component.
pub(crate) fn hold(app: &mut LightcraftApp, tool: Tool, mask: u32, k: usize) {
    app.ui.mask.chosen_component = Some(k);
    mask_ui::take_tool(app, tool, mask, Some(k));
}

/// Whether SAM 2.1 for Object cannot run (no model folder, or not installed in it): then the
/// download is offered (to start the Object selection combined by `op` afterwards) instead.
fn needs_model(app: &mut LightcraftApp, op: &str) -> bool {
    let missing = app.session.object_ready().is_err();
    if missing {
        app.offer_model_download(li_seg::Group::Objects.official().id, Some(("object", op)));
    }
    missing
}

/// Start an Object selection (SAM 2.1 clicks and boxes): a new mask (`op` "new"), or a component
/// of the chosen one combined by `op`; the photo is analyzed meanwhile (in the background).
pub(crate) fn start_object(app: &mut LightcraftApp, ctx: &egui::Context, op: &str) {
    if needs_model(app, op) {
        return;
    }
    match begin_object(app, op) {
        Ok(_) => app.toast(ctx, li_i18n::library::t("Click the object to select it · ⌥-click leaves a part out")),
        Err(e) => app.ai_error(ctx, e, Some(("object", op))),
    }
}

/// Start an Object selection combined by `op` (new|add|subtract|intersect), after the model was
/// installed.
pub(crate) fn begin_object(app: &mut LightcraftApp, op: &str) -> Result<serde_json::Value, String> {
    let r =
        if op == "new" { app.run("mask.add", json!({"kind": "object"})) } else { app.run("mask.addComponent", json!({"op": op, "kind": "object"})) }?;
    if let Some((mask, k)) = last_component(app) {
        hold(app, Tool::Object, mask, k);
    }
    Ok(r)
}
