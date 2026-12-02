//! The Masking panel: create masks, list them, edit components and local adjustments.

use egui::{Align2, Rect, Sense, pos2, vec2};
use lightcraft_catalog::PhotoId;
use lightcraft_develop::{ControlSpec, LocalAdjustments, MaskShape, Section, Track};
use serde_json::json;

mod brush;
mod card;
mod menus;

pub(crate) use brush::brush_settings;
use card::range_controls;
pub(crate) use menus::overlay_options;
use menus::{component_row_menu, mask_menu};

use super::edit::apply_slider_out;
use super::right::header;
use crate::LightcraftApp;
use crate::icons::{Icon, paint};
use crate::theme::Tokens;
use crate::widgets::{divider, icon_button, register, text_button};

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

fn kind_label(s: &MaskShape) -> (&'static str, Icon) {
    match s {
        MaskShape::Full => ("Filled Layer", Icon::Mask),
        MaskShape::Brush { .. } => ("Brush", Icon::Brush),
        MaskShape::Linear { .. } => ("Linear Gradient", Icon::Linear),
        MaskShape::Radial { .. } => ("Radial Gradient", Icon::Radial),
        MaskShape::ColorRange { .. } => ("Color Range", Icon::Picker),
        MaskShape::LuminanceRange { .. } => ("Luminance Range", Icon::Sliders),
        MaskShape::DepthRange { .. } => ("Depth Range", Icon::Sliders),
        MaskShape::Subject { .. } => ("Subject", Icon::Subject),
        MaskShape::Sky { .. } => ("Sky", Icon::Sky),
        MaskShape::Background { .. } => ("Background", Icon::Subject),
        MaskShape::Object { .. } => ("Object", Icon::Subject),
        MaskShape::Prompt { .. } => ("Describe", Icon::Subject),
        MaskShape::People { .. } => ("People", Icon::Subject),
        MaskShape::Landscape { .. } => ("Landscape", Icon::Sky),
    }
}

const TILE: f32 = 52.0;
const TILE_GAP: f32 = 6.0;

/// Columns and tile width of the Create New Mask grid in `width`: four tiles of up to 52 pt (at
/// least 48, so the labels fit), else three (narrowed if even those don't fit).
fn tile_layout(width: f32) -> (usize, f32) {
    let tile = |n: f32| ((width - (n - 1.0) * TILE_GAP) / n).floor().min(TILE);
    if tile(4.0) >= 48.0 { (4, tile(4.0)) } else { (3, tile(3.0).max(24.0)) }
}

pub fn show(app: &mut LightcraftApp, ui: &mut egui::Ui, id: PhotoId) {
    let t = Tokens::get(ui.ctx());
    let d = app.session.develop_of(id).unwrap_or_default();
    header(ui, "Mask");
    egui::Frame::NONE.inner_margin(egui::Margin { left: 24, right: 22, top: 0, bottom: 10 }).show(ui, |ui| {
        ui.label(egui::RichText::new(li_i18n::library::t("Create New Mask")).color(t.text_dim));
        if let Some(estimate) = app.session.cpu_estimate(li_seg::Group::Subject) {
            crate::widgets::cpu_estimate(ui, estimate);
        }
        ui.add_space(6.0);
        for (kind, label) in [("full", "New Filled Layer"), ("empty", "New Empty Layer")] {
            if text_button(ui, &format!("maskNew:{kind}"), label, false).clicked() {
                let _ = app.run("mask.add", json!({"kind":kind}));
            }
        }
        let tiles: [(&str, &str, Icon); 15] = [
            ("object", "Object", Icon::Subject),
            ("prompt", "Describe", Icon::Subject),
            ("subject", "Subject", Icon::Subject),
            ("sky", "Sky", Icon::Sky),
            ("background", "Background", Icon::Subject),
            ("depth", "Depth", Icon::Sliders),
            ("brush", "Brush", Icon::Brush),
            ("linear", "Linear", Icon::Linear),
            ("radial", "Radial", Icon::Radial),
            ("luminanceRange", "Luminance", Icon::Sliders),
            ("colorRange", "Color", Icon::Picker),
            ("water", "Water", Icon::Sky),
            ("foliage", "Foliage", Icon::Sky),
            ("mountain", "Mountain", Icon::Sky),
            ("building", "Building", Icon::Sky),
        ];
        // four 52 pt tiles a row when they fit, else as many as fit (at least three, shrunk)
        let (cols, tile) = tile_layout(ui.available_width());
        egui::Grid::new("mask-tiles").spacing(vec2(TILE_GAP, TILE_GAP)).show(ui, |ui| {
            for (i, (kind, label, icon)) in tiles.iter().enumerate() {
                let (r, resp) = ui.allocate_exact_size(vec2(tile, 52.0), Sense::click());
                register(ui.ctx(), format!("maskNew:{kind}"), r);
                if let Some(tool) = super::tool_tips::StripTool::mask_kind(kind) {
                    super::tool_tips::attach(app.ui.settings.tool_tips, ui, &resp, tool);
                }
                ui.painter().rect_filled(r, 4.0, if resp.hovered() { t.hover } else { t.inset });
                crate::icons::paint_tool(
                    ui,
                    Rect::from_center_size(r.center() - vec2(0.0, 7.0), vec2(20.0, 20.0)),
                    crate::icons::tool_name(kind).unwrap_or("mask"),
                    *icon,
                    t.text_label,
                    true,
                );
                ui.painter().text(pos2(r.center().x, r.bottom() - 9.0), Align2::CENTER_CENTER, *label, t.font(10.5), t.text_dim);
                let group = match *kind {
                    "subject" | "background" => Some(li_seg::Group::Subject),
                    "sky" | "water" | "foliage" | "mountain" | "building" => Some(li_seg::Group::Sky),
                    "depth" => Some(li_seg::Group::Depth),
                    _ => None,
                };
                let estimate = group.and_then(|g| app.session.cpu_estimate(g));
                let allowed = estimate.is_none_or(|e| e.allowed());
                let resp = match (estimate, group) {
                    (Some(e), _) => resp.on_hover_text(e.label()),
                    // no model installed: the mask falls back to the rough classical estimate
                    (None, Some(_)) => resp.on_hover_text(li_i18n::library::t("Better with the on-device model: Preferences › AI › On-device Tools")),
                    (None, None) => resp,
                };
                if resp.clicked() && allowed {
                    match *kind {
                        "colorRange" => {
                            // an empty colour range; clicking the photo samples it
                            let _ = app.run("mask.add", json!({"kind": "colorRange"}));
                            app.ui.tool = "colorRange".into();
                            app.toast(ui.ctx(), li_i18n::library::t("Click the photo to pick a colour · ⇧-click adds more"));
                        }
                        "object" => start_object(app, ui.ctx(), "new"),
                        "prompt" => start_describe(app, "new"),
                        "brush" | "linear" | "radial" => {
                            app.ui.tool = kind.to_string();
                            if *kind != "brush" {
                                let _ = app.run("mask.add", json!({"kind": kind}));
                            }
                        }
                        k => {
                            let _ = app.run("mask.add", json!({"kind": k}));
                        }
                    }
                }
                if i % cols == cols - 1 {
                    ui.end_row();
                }
            }
        });
        describe_field(app, ui, true);
        super::ai_status::show(app, ui);
    });
    divider(ui);
    // mask list
    egui::Frame::NONE.inner_margin(egui::Margin { left: 16, right: 16, top: 8, bottom: 8 }).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(li_i18n::library::t("Masks")).font(t.semibold(13.0)).color(t.text_label));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let on = app.ui.mask_overlay;
                if icon_button(ui, "maskOverlay", Icon::Eye, vec2(24.0, 24.0), on, true, "Show overlay (O)").clicked() {
                    app.ui.mask_overlay = !on;
                }
            });
        });
        if d.masks.is_empty() {
            ui.label(egui::RichText::new(li_i18n::library::t("No masks yet. Choose a mask type above.")).color(t.text_dim));
        }
        let count = d.masks.len();
        for (index, m) in d.masks.iter().enumerate() {
            let sel = app.session.active_mask == Some(m.id);
            if let Some((rid, name)) = app.ui.renaming_mask.as_mut().filter(|(rid, _)| *rid == m.id) {
                // inline rename: Enter (or leaving the field) commits, Escape cancels
                let rid = *rid;
                let r = ui.add(egui::TextEdit::singleline(name).desired_width(ui.available_width()).id_salt(("maskRename", rid)));
                register(ui.ctx(), format!("maskRename:{rid}"), r.rect);
                if !app.host_modal && !r.has_focus() && !r.lost_focus() {
                    r.request_focus();
                }
                if !app.host_modal && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    app.ui.renaming_mask = None;
                } else if !app.host_modal && r.lost_focus() {
                    let name = name.trim().to_string();
                    app.ui.renaming_mask = None;
                    if !name.is_empty() && name != m.name {
                        let _ = app.run("mask.rename", json!({"id": rid, "name": name}));
                    }
                }
                continue;
            }
            let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::click());
            register(ui.ctx(), format!("mask:{}", m.id), r);
            ui.painter().rect_filled(
                r,
                4.0,
                if sel {
                    t.tool_active
                } else if resp.hovered() {
                    t.hover.gamma_multiply(0.7)
                } else {
                    t.chrome
                },
            );
            let icon = m.components.first().map(|c| kind_label(&c.shape).1).unwrap_or(Icon::Mask);
            let name = m.components.first().map(|c| crate::icons::mask_name(&c.shape)).unwrap_or("mask");
            crate::icons::paint_tool(ui, Rect::from_min_size(r.min + vec2(6.0, 5.0), vec2(20.0, 20.0)), name, icon, t.text_label, m.visible);
            ui.painter().text(
                pos2(r.left() + 32.0, r.center().y),
                Align2::LEFT_CENTER,
                &m.name,
                t.font(13.0),
                if m.visible { t.text } else { t.text_disabled },
            );
            // show / hide on hover (and always while hidden)
            // (the pointer test, not `hovered`: over the eye, the row itself no longer counts as hovered)
            if ui.rect_contains_pointer(r) || !m.visible {
                let er = Rect::from_center_size(pos2(r.right() - 16.0, r.center().y), vec2(22.0, 22.0));
                register(ui.ctx(), format!("maskVisible:{}", m.id), er);
                let eye = ui.interact(er, egui::Id::new(("maskVisible", m.id)), Sense::click());
                paint(
                    ui.painter(),
                    er.shrink(3.0),
                    if m.visible { Icon::Eye } else { Icon::EyeOff },
                    if eye.hovered() { t.text } else { t.text_dim },
                );
                if eye.clicked() {
                    let _ = app.run("mask.visible", json!({"id": m.id}));
                }
            }
            if resp.clicked() {
                let _ = app.run("mask.select", json!({"id": m.id}));
            }
            if resp.double_clicked() {
                app.ui.renaming_mask = Some((m.id, m.name.clone()));
            }
            resp.context_menu(|ui| mask_menu(app, ui, m.id, &m.name, m.visible, index, count));
            if sel {
                // right under the selected mask: ＋ adds to it, − takes away from it (any mask
                // type; Describe… opens its field here)
                ui.horizontal(|ui| {
                    ui.add_space(30.0);
                    let plus = text_button(ui, &format!("maskPlus:{}", m.id), "+", false).on_hover_text(li_i18n::library::t("Add to this mask"));
                    egui::Popup::menu(&plus).show(|ui| component_menu(app, ui, "add"));
                    let minus =
                        text_button(ui, &format!("maskMinus:{}", m.id), "−", false).on_hover_text(li_i18n::library::t("Subtract from this mask"));
                    egui::Popup::menu(&minus).show(|ui| component_menu(app, ui, "subtract"));
                });
                describe_field(app, ui, false);
            }
        }
        if !d.masks.is_empty() {
            ui.add_space(6.0);
            overlay_options(app, ui);
        }
    });
    let Some(mid) = app.session.active_mask else { return };
    let Some(m) = d.masks.iter().find(|m| m.id == mid).cloned() else { return };
    divider(ui);
    egui::Frame::NONE.inner_margin(egui::Margin { left: 24, right: 22, top: 8, bottom: 8 }).show(ui, |ui| {
        for (i, c) in m.components.iter().enumerate() {
            let (kind, icon) = kind_label(&c.shape);
            let label = c.name.clone().unwrap_or_else(|| match &c.shape {
                MaskShape::Prompt { text, .. } => format!("“{text}”"),
                _ => kind.to_string(),
            });
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(20.0, 20.0), Sense::hover());
                crate::icons::paint_tool(ui, r, crate::icons::mask_name(&c.shape), icon, t.text_label, true);
                let op = match c.op {
                    lightcraft_develop::MaskOp::Add => "",
                    lightcraft_develop::MaskOp::Subtract => "− ",
                    lightcraft_develop::MaskOp::Intersect => "∩ ",
                };
                if let Some((_, _, name)) = app.ui.renaming_component.as_mut().filter(|(mid, k, _)| *mid == m.id && *k == i) {
                    // inline rename: Enter (or leaving the field) commits, Escape cancels
                    let r = ui.add(egui::TextEdit::singleline(name).desired_width(ui.available_width() - 30.0).id_salt(("compRename", m.id, i)));
                    register(ui.ctx(), format!("componentRename:{i}"), r.rect);
                    if !app.host_modal && !r.has_focus() && !r.lost_focus() {
                        r.request_focus();
                    }
                    if !app.host_modal && ui.input(|inp| inp.key_pressed(egui::Key::Escape)) {
                        app.ui.renaming_component = None;
                    } else if !app.host_modal && r.lost_focus() {
                        let name = name.trim().to_string();
                        app.ui.renaming_component = None;
                        if Some(&name) != c.name.as_ref() {
                            let _ = app.run("mask.component", json!({"id": m.id, "component": i, "action": "rename", "name": name}));
                        }
                    }
                    return;
                }
                // a long name is cut short (with …) before the options button, not past the panel
                let text = if c.invert { li_i18n::tr_format!("{op}{label} (inverted)", op = op, label = label) } else { format!("{op}{label}") };
                let room = (ui.available_width() - 30.0).max(0.0);
                let resp = ui.scope(|ui| {
                    ui.set_max_width(room);
                    ui.add(egui::Label::new(text).truncate().sense(Sense::click()))
                });
                let resp = resp.inner;
                register(ui.ctx(), format!("component:{i}"), resp.rect);
                if resp.double_clicked() {
                    app.ui.renaming_component = Some((m.id, i, label.clone()));
                }
                resp.context_menu(|ui| component_row_menu(app, ui, m.id, i, &label, m.components.len()));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let more = ui.small_button("…").on_hover_text(li_i18n::library::t("Component options"));
                    register(ui.ctx(), format!("button:componentMenu{i}"), more.rect);
                    egui::Popup::menu(&more).show(|ui| component_row_menu(app, ui, m.id, i, &label, m.components.len()));
                });
            });
            ui.push_id(("mask-component", m.id, i), |ui| range_controls(app, ui, i, &c.shape));
        }
        ui.add_space(6.0);
        // wraps: the five actions are wider than a narrow panel
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.y = 6.0;
            let add = text_button(ui, "maskAddComp", li_i18n::library::t("Add"), false);
            egui::Popup::menu(&add).show(|ui| component_menu(app, ui, "add"));
            let sub = text_button(ui, "maskSubComp", li_i18n::library::t("Subtract"), false);
            egui::Popup::menu(&sub).show(|ui| component_menu(app, ui, "subtract"));
            let int = text_button(ui, "maskIntComp", li_i18n::library::t("Intersect"), false);
            egui::Popup::menu(&int).show(|ui| component_menu(app, ui, "intersect"));
            if text_button(ui, "maskInvert", li_i18n::library::t("Invert"), m.invert).clicked() {
                let _ = app.run("mask.invert", json!({}));
            }
            if icon_button(ui, "maskDelete", Icon::Trash, vec2(26.0, 24.0), false, true, "Delete mask").clicked() {
                let _ = app.run("mask.delete", json!({}));
            }
        });
    });
    if app.ui.tool == "brush" {
        divider(ui);
        brush_settings(app, ui);
    }
    divider(ui);
    let refine = ControlSpec {
        id: "refine",
        label: "Refine Edges",
        section: Section::Light,
        min: 0.0,
        max: 100.0,
        default: 0.0,
        step: 1.0,
        decimals: 0,
        track: Track::Plain,
    };
    let out = crate::widgets::numeric_slider(
        ui,
        &refine,
        m.refine,
        true,
        None,
        crate::widgets::numeric_owner(app, ("mask-tools", app.session.active_mask)),
    );
    apply_slider_out(app, &refine, out, |app, v| app.run("mask.refine", json!({"value": v})));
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

/// Whether SAM 2.1 for Object cannot run (no model folder, or not installed in it): then the
/// download is offered (to start the Object selection combined by `op` afterwards) instead.
fn needs_model(app: &mut LightcraftApp, op: &str) -> bool {
    let missing = app.session.object_ready().is_err();
    if missing {
        app.offer_model_download(li_seg::Group::Objects.official().id, Some(("object", op)));
    }
    missing
}

/// Start an Object selection (SAM 2.1 clicks and boxes): a new mask, or a component of the selected one
/// combined by `op`; the photo is analyzed meanwhile (in the background).
pub(crate) fn start_object(app: &mut LightcraftApp, ctx: &egui::Context, op: &str) {
    if needs_model(app, op) {
        return;
    }
    let r =
        if op == "new" { app.run("mask.add", json!({"kind": "object"})) } else { app.run("mask.addComponent", json!({"op": op, "kind": "object"})) };
    match r {
        Ok(_) => {
            app.ui.tool = "object".into();
            app.toast(ctx, li_i18n::library::t("Click the object to select it · ⌥-click leaves a part out"));
        }
        Err(e) => app.ai_error(ctx, e, Some(("object", op))),
    }
}

/// Start an Object selection combined by `op` (new|add|subtract|intersect), after the model was
/// installed.
pub(crate) fn begin_object(app: &mut LightcraftApp, op: &str) -> Result<serde_json::Value, String> {
    let r =
        if op == "new" { app.run("mask.add", json!({"kind": "object"})) } else { app.run("mask.addComponent", json!({"op": op, "kind": "object"})) }?;
    app.ui.tool = "object".into();
    Ok(r)
}

/// Open the Describe field (a new mask, or a component combined by `op`).
pub(crate) fn start_describe(app: &mut LightcraftApp, op: &str) {
    app.ui.describe = Some((op.to_string(), String::new()));
}

/// The Describe field: type the parts of people to select ("hair", "top, skin") and press Return,
/// or pick one from Parts.
pub(crate) fn describe_field(app: &mut LightcraftApp, ui: &mut egui::Ui, new_mask: bool) {
    let Some((op, mut text)) = app.ui.describe.clone() else { return };
    // a new mask's field sits under the tiles; one that combines, under the selected mask
    if (op == "new") != new_mask {
        return;
    }
    ui.add_space(8.0);
    let prompt = match op.as_str() {
        "subtract" => "Describe what to leave out",
        "intersect" => "Describe what to keep",
        _ => "Describe what to select",
    };
    ui.label(li_i18n::library::t(prompt));
    let mut submit = false;
    ui.horizontal(|ui| {
        let r = ui
            .add(egui::TextEdit::singleline(&mut text).hint_text("e.g. hair · skin · top, all clothing").desired_width(ui.available_width() - 120.0));
        register(ui.ctx(), "maskDescribe", r.rect);
        if !app.host_modal && !r.has_focus() && !r.lost_focus() && text.is_empty() {
            r.request_focus();
        }
        if !app.host_modal && r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
            submit = true;
        }
        let parts = ui.menu_button(li_i18n::library::t("Parts"), |ui| {
            for (label, phrase) in li_seg::sam3::PARTS {
                let b = ui.button(li_i18n::library::t(label));
                register(ui.ctx(), format!("maskPart:{phrase}"), b.rect);
                if b.clicked() {
                    text = phrase.to_string();
                    submit = true;
                    ui.close();
                }
            }
        });
        register(ui.ctx(), "maskDescribeParts", parts.response.rect);
        if text_button(ui, "maskDescribeGo", li_i18n::library::t("Select"), false).clicked() {
            submit = true;
        }
    });
    if !app.host_modal && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
        app.ui.describe = None;
        return;
    }
    app.ui.describe = Some((op.clone(), text.clone()));
    if submit && !text.trim().is_empty() {
        let r = if op == "new" {
            app.run("mask.add", json!({"kind": "prompt", "text": text}))
        } else {
            app.run("mask.addComponent", json!({"op": op, "kind": "prompt", "text": text}))
        };
        match r {
            // the mask appears when the model has found it (a detail pass follows)
            Ok(_) => app.ui.describe = None,
            Err(e) => app.toast_error(ui.ctx(), e),
        }
    }
}

pub(crate) fn component_menu(app: &mut LightcraftApp, ui: &mut egui::Ui, op: &str) {
    let b = ui.button(li_i18n::library::t("Object"));
    register(ui.ctx(), format!("maskComp:{op}:object"), b.rect);
    if b.clicked() {
        start_object(app, ui.ctx(), op);
    }
    let b = ui.button(li_i18n::library::t("Describe…"));
    register(ui.ctx(), format!("maskComp:{op}:prompt"), b.rect);
    if b.clicked() {
        start_describe(app, op);
    }
    for (kind, label) in [
        ("brush", "Brush"),
        ("linear", "Linear Gradient"),
        ("radial", "Radial Gradient"),
        ("sky", "Sky"),
        ("subject", "Subject"),
        ("background", "Background"),
        ("colorRange", "Color Range"),
        ("depth", "Depth"),
        ("luminanceRange", "Luminance Range"),
    ] {
        let r = ui.button(li_i18n::library::t(label));
        register(ui.ctx(), format!("maskComp:{op}:{kind}"), r.rect);
        if r.clicked() {
            app.ui.tool.clear();
            if kind == "brush" {
                app.ui.tool = "brush".into();
                let _ = app.run("mask.addComponent", json!({"kind":"brush","op":op}));
                app.ui.mask.brush_mode = crate::mask_ui::BrushMode::Add;
            } else {
                if matches!(kind, "linear" | "radial") {
                    let _ = app.run("develop.beginInteraction", json!({"label":"Draw Mask","mask":app.session.active_mask}));
                }
                let _ = app.run("mask.addComponent", json!({"op": op, "kind": kind}));
                if kind == "colorRange" {
                    app.ui.tool = kind.into();
                }
                if matches!(kind, "linear" | "radial") {
                    app.ui.tool = kind.into();
                    app.ui.pending_mask_shape = app
                        .session
                        .active()
                        .and_then(|id| app.session.develop_of(id))
                        .and_then(|d| d.masks.iter().find(|m| Some(m.id) == app.session.active_mask).map(|m| (m.id, m.components.len() - 1)));
                }
            }
            ui.close();
        }
    }
}
