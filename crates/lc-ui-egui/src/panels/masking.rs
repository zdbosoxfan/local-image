//! The Masking panel: create masks, list them, edit components and local adjustments.

use egui::{Align2, Rect, Sense, Stroke, pos2, vec2};
use lightcraft_catalog::PhotoId;
use lightcraft_develop::{ControlSpec, LocalAdjustments, MaskShape, Section, Track};
use serde_json::json;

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
        if let Some(dir) = &app.session.quick_seg_dir
            && let Some(model) = li_seg::Group::Subject.in_use(dir)
        {
            crate::widgets::cpu_estimate(ui, model.cpu_estimate());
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
            for (i, (kind, label, icon)) in tiles.iter().filter(|(kind, ..)| offered(kind)).enumerate() {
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
                let estimate = group.and_then(|g| app.session.quick_seg_dir.as_ref().and_then(|dir| g.in_use(dir))).map(|m| m.cpu_estimate());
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
        let seg = &app.session.segmenter;
        let status = if seg.analyzing() {
            Some("Analyzing the photo for AI masks…")
        } else if seg.busy() {
            Some("Selecting…")
        } else if seg.detail_busy() || app.ui.detail_due.is_some() {
            Some("Refining the mask's detail…")
        } else {
            None
        };
        if let Some(status) = status {
            ui.add_space(4.0);
            ui.label(egui::RichText::new(li_i18n::library::t(status)).color(t.text_dim));
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(250));
        }
        // the model download, while its dialog is closed
        let download = seg.download_status();
        if download.running && app.ui.dialog.is_none() {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let pct = if download.total > 0 { download.done as f64 / download.total as f64 } else { 0.0 };
                let r = ui.add(
                    egui::ProgressBar::new(pct as f32).desired_width(ui.available_width() - 70.0).text(format!("SAM 3: {} %", (pct * 100.0).floor())),
                );
                register(ui.ctx(), "maskSamProgress", r.rect);
                if text_button(ui, "maskSamDetails", li_i18n::library::t("Details"), false).clicked() {
                    app.offer_sam_download(None);
                }
            });
        }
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

/// The right-click menu of a mask in the Masks list.
fn mask_menu(app: &mut LightcraftApp, ui: &mut egui::Ui, id: u32, name: &str, visible: bool, index: usize, count: usize) {
    let mut run = |ui: &mut egui::Ui, label: &str, enabled: bool, cmd: &str, p: serde_json::Value| {
        if ui.add_enabled(enabled, egui::Button::new(li_i18n::library::t(label))).clicked() {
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
    if ui.button(li_i18n::library::t("Rename…")).clicked() {
        app.ui.renaming_mask = Some((id, name.to_string()));
        ui.close();
    }
    if ui.button(li_i18n::library::t("Delete Mask")).clicked() {
        let _ = app.run("mask.delete", json!({"id": id}));
        ui.close();
    }
}

/// Overlay colours offered as swatches (the colour of the selected one is used for the tint).
pub const OVERLAY_COLORS: [[u8; 3]; 5] = [[230, 30, 40], [40, 200, 70], [40, 110, 240], [250, 210, 30], [255, 255, 255]];

/// How the selected mask is shown: overlay mode, colour, opacity, pins.
pub(crate) fn overlay_options(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    use lightcraft_pipeline::MaskView;
    let t = Tokens::get(ui.ctx());
    let r = ui.checkbox(&mut app.ui.mask_overlay_drawing_only, li_i18n::library::t("Only while drawing"));
    register(ui.ctx(), "maskOverlayDrawingOnly", r.rect);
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
                let (r, resp) = ui.allocate_exact_size(vec2(18.0, 18.0), Sense::click());
                register(ui.ctx(), format!("maskOverlayColor:{:02x}{:02x}{:02x}", c[0], c[1], c[2]), r);
                ui.painter().rect_filled(r.shrink(2.0), 3.0, egui::Color32::from_rgb(c[0], c[1], c[2]));
                if app.ui.mask_overlay_color == c {
                    ui.painter().rect_stroke(r, 3.0, Stroke::new(1.5, t.text), egui::StrokeKind::Inside);
                }
                if resp.clicked() {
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
    if ui.checkbox(&mut pins, li_i18n::library::t("Show Pins")).changed() {
        let _ = app.run("view.maskPins", json!({"show": pins}));
    }
}

/// Controls for a range component: the selected range (two handles over a dark → light bar),
/// Smoothness, and Show Luminance Map; colour ranges get Refine.
fn range_controls(app: &mut LightcraftApp, ui: &mut egui::Ui, comp: usize, shape: &MaskShape) {
    let t = Tokens::get(ui.ctx());
    let update = |app: &mut LightcraftApp, shape: MaskShape| {
        let _ = app.run("mask.update", json!({"component": comp, "shape": shape}));
    };
    match shape {
        MaskShape::LuminanceRange { lo, hi, lo_feather, hi_feather } => {
            ui.label(egui::RichText::new(li_i18n::library::t("Select Luminance Range")).color(t.text_dim).size(11.5));
            let (lo, hi) = (*lo, *hi);
            let w = ui.available_width().min(240.0);
            let (rect, resp) = ui.allocate_exact_size(vec2(w, 18.0), Sense::click_and_drag());
            register(ui.ctx(), format!("lumRange:{comp}"), rect);
            let p = ui.painter();
            // dark → light ramp, the selected span outlined
            let n = 24;
            for k in 0..n {
                let a = k as f32 / n as f32;
                let r = Rect::from_min_max(
                    pos2(rect.left() + a * w, rect.top() + 4.0),
                    pos2(rect.left() + (a + 1.0 / n as f32) * w + 0.5, rect.bottom() - 4.0),
                );
                let g = (a * 255.0) as u8;
                p.rect_filled(r, 0.0, egui::Color32::from_gray(g));
            }
            let x = |v: f64| rect.left() + v.clamp(0.0, 1.0) as f32 * w;
            p.rect_stroke(
                Rect::from_min_max(pos2(x(lo), rect.top() + 2.0), pos2(x(hi), rect.bottom() - 2.0)),
                2.0,
                Stroke::new(1.5, t.accent),
                egui::StrokeKind::Middle,
            );
            for v in [lo, hi] {
                p.circle_filled(pos2(x(v), rect.center().y), 5.0, egui::Color32::WHITE);
                p.circle_stroke(pos2(x(v), rect.center().y), 5.0, Stroke::new(1.0, egui::Color32::from_gray(40)));
            }
            // drag the nearer handle; one undo step per drag
            if resp.drag_started() {
                let _ = app.run("develop.beginInteraction", json!({"label": "Luminance Range"}));
            }
            if (resp.dragged() || resp.clicked())
                && let Some(pos) = resp.interact_pointer_pos()
            {
                let v = (((pos.x - rect.left()) / w) as f64).clamp(0.0, 1.0);
                let (nlo, nhi) = if (v - lo).abs() <= (v - hi).abs() { (v.min(hi - 0.01), hi) } else { (lo, v.max(lo + 0.01)) };
                update(app, MaskShape::LuminanceRange { lo: nlo, hi: nhi, lo_feather: *lo_feather, hi_feather: *hi_feather });
            }
            if resp.drag_stopped() {
                let _ = app.run("develop.endInteraction", json!({}));
            }
            // Smoothness: both falloffs at once
            let smooth = ControlSpec {
                id: "smoothness",
                label: "Smoothness",
                section: Section::Light,
                min: 0.0,
                max: 100.0,
                default: 20.0,
                step: 1.0,
                decimals: 0,
                track: Track::Plain,
            };
            let cur = ((lo_feather + hi_feather) / 2.0 / 0.5 * 100.0).clamp(0.0, 100.0);
            let out = crate::widgets::numeric_slider(
                ui,
                &smooth,
                cur,
                true,
                None,
                crate::widgets::numeric_owner(app, ("mask-component", comp, app.session.catalog.revision)),
            );
            apply_slider_out(app, &smooth, out, |app, v| {
                let f = v / 100.0 * 0.5;
                app.run("mask.update", json!({"component": comp, "shape": MaskShape::LuminanceRange { lo, hi, lo_feather: f, hi_feather: f }}))
            });
            let mut map = app.ui.mask_overlay && app.ui.mask_overlay_mode == "colorOnBw";
            let r = ui.checkbox(&mut map, li_i18n::library::t("Show Luminance Map"));
            register(ui.ctx(), format!("check:lumMap{comp}"), r.rect);
            if r.changed() {
                // the luminance map: the photo in black & white with the selected range tinted
                if map {
                    app.ui.luminance_map_restore = Some((app.ui.mask_overlay, app.ui.mask_overlay_mode.clone()));
                    app.ui.mask_overlay = true;
                    app.ui.mask_overlay_mode = "colorOnBw".into();
                } else {
                    let (on, mode) = app.ui.luminance_map_restore.take().unwrap_or((false, "color".into()));
                    app.ui.mask_overlay = on;
                    app.ui.mask_overlay_mode = if mode == "colorOnBw" { "color".into() } else { mode };
                }
            }
        }
        MaskShape::DepthRange { lo, hi, feather, seg } => {
            if seg.is_none() {
                ui.label(
                    egui::RichText::new(li_i18n::library::t(
                        "No depth map: install a depth model (Settings › Selection models) and add the mask again.",
                    ))
                    .color(t.text_dim)
                    .size(11.0),
                );
                return;
            }
            ui.label(egui::RichText::new(li_i18n::library::t("Select Depth Range (near → far)")).color(t.text_dim).size(11.5));
            let (lo, hi, feather) = (*lo, *hi, *feather);
            let w = ui.available_width().min(240.0);
            let (rect, resp) = ui.allocate_exact_size(vec2(w, 18.0), Sense::click_and_drag());
            register(ui.ctx(), format!("depthRange:{comp}"), rect);
            let p = ui.painter();
            let n = 24;
            for k in 0..n {
                let a = k as f32 / n as f32;
                let r = Rect::from_min_max(
                    pos2(rect.left() + a * w, rect.top() + 4.0),
                    pos2(rect.left() + (a + 1.0 / n as f32) * w + 0.5, rect.bottom() - 4.0),
                );
                // near warm, far cool
                p.rect_filled(r, 0.0, egui::Color32::from_rgb((220.0 - a * 160.0) as u8, 120, (60.0 + a * 170.0) as u8));
            }
            let x = |v: f64| rect.left() + v.clamp(0.0, 1.0) as f32 * w;
            p.rect_stroke(
                Rect::from_min_max(pos2(x(lo), rect.top() + 2.0), pos2(x(hi), rect.bottom() - 2.0)),
                2.0,
                Stroke::new(1.5, t.accent),
                egui::StrokeKind::Middle,
            );
            for v in [lo, hi] {
                p.circle_filled(pos2(x(v), rect.center().y), 5.0, egui::Color32::WHITE);
                p.circle_stroke(pos2(x(v), rect.center().y), 5.0, Stroke::new(1.0, egui::Color32::from_gray(40)));
            }
            let with = |lo: f64, hi: f64, feather: f64| MaskShape::DepthRange { lo, hi, feather, seg: seg.clone() };
            if resp.drag_started() {
                let _ = app.run("develop.beginInteraction", json!({"label": "Depth Range"}));
            }
            if (resp.dragged() || resp.clicked())
                && let Some(pos) = resp.interact_pointer_pos()
            {
                let v = (((pos.x - rect.left()) / w) as f64).clamp(0.0, 1.0);
                let (nlo, nhi) = if (v - lo).abs() <= (v - hi).abs() { (v.min(hi - 0.01), hi) } else { (lo, v.max(lo + 0.01)) };
                update(app, with(nlo, nhi, feather));
            }
            if resp.drag_stopped() {
                let _ = app.run("develop.endInteraction", json!({}));
            }
            let smooth = ControlSpec {
                id: "depthSmoothness",
                label: "Smoothness",
                section: Section::Light,
                min: 0.0,
                max: 100.0,
                default: 30.0,
                step: 1.0,
                decimals: 0,
                track: Track::Plain,
            };
            let out = crate::widgets::numeric_slider(
                ui,
                &smooth,
                (feather / 0.5 * 100.0).clamp(0.0, 100.0),
                true,
                None,
                crate::widgets::numeric_owner(app, ("mask-component", comp, app.session.catalog.revision)),
            );
            apply_slider_out(app, &smooth, out, |app, v| app.run("mask.update", json!({"component": comp, "shape": with(lo, hi, v / 100.0 * 0.5)})));
        }
        MaskShape::Object { edge, .. } | MaskShape::Prompt { edge, .. } => {
            // Edge: how crisp the selection's border is (−100 hard … 0 as computed … 100 soft)
            let spec = ControlSpec {
                id: "edge",
                label: "Edge",
                section: Section::Light,
                min: -100.0,
                max: 100.0,
                default: 0.0,
                step: 1.0,
                decimals: 0,
                track: Track::Centered,
            };
            let out = crate::widgets::numeric_slider(
                ui,
                &spec,
                *edge,
                true,
                None,
                crate::widgets::numeric_owner(app, ("mask-component", comp, app.session.catalog.revision)),
            );
            let base = shape.clone();
            apply_slider_out(app, &spec, out, |app, v| {
                let mut s = base.clone();
                if let MaskShape::Object { edge, .. } | MaskShape::Prompt { edge, .. } = &mut s {
                    *edge = v.clamp(-100.0, 100.0);
                }
                app.run("mask.update", json!({"component": comp, "shape": s}))
            });
            ui.label(egui::RichText::new(li_i18n::library::t("− harder border · + softer border")).color(t.text_dim).size(11.0));
        }
        MaskShape::ColorRange { samples, refine } => {
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(if samples.len() == 1 {
                        li_i18n::library::t("1 sample").to_string()
                    } else {
                        li_i18n::tr_format!("{n} samples", n = samples.len())
                    })
                    .color(t.text_dim)
                    .size(11.5),
                );
                let picking = app.ui.tool == "colorRange";
                let resp = text_button(ui, &format!("colorPick{comp}"), li_i18n::library::t("Pick"), picking);
                super::tool_tips::attach(app.ui.settings.tool_tips, ui, &resp, super::tool_tips::StripTool::MaskColor);
                if resp.clicked() {
                    app.ui.tool = if picking { String::new() } else { "colorRange".into() };
                }
            });
            let spec = ControlSpec {
                id: "refine",
                label: "Refine",
                section: Section::Color,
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
                *refine,
                true,
                None,
                crate::widgets::numeric_owner(app, ("mask-component", comp, app.session.catalog.revision)),
            );
            let samples = samples.clone();
            apply_slider_out(app, &spec, out, |app, v| {
                app.run("mask.update", json!({"component": comp, "shape": MaskShape::ColorRange { samples: samples.clone(), refine: v }}))
            });
        }
        _ => {}
    }
}

/// The right-click / "…" menu of one component of the selected mask.
fn component_row_menu(app: &mut LightcraftApp, ui: &mut egui::Ui, mask: u32, k: usize, label: &str, count: usize) {
    let mut run = |ui: &mut egui::Ui, text: &str, p: serde_json::Value| {
        if ui.button(text).clicked() {
            let mut p = p;
            p["id"] = json!(mask);
            p["component"] = json!(k);
            let _ = app.run("mask.component", p);
            ui.close();
        }
    };
    run(ui, "Invert", json!({"action": "invert"}));
    run(ui, &li_i18n::tr_format!("Duplicate \"{label}\"", label = label), json!({"action": "duplicate"}));
    if k > 0 {
        ui.menu_button(li_i18n::library::t("Mode"), |ui| {
            for (op, text) in [("add", "Add"), ("subtract", "Subtract"), ("intersect", "Intersect")] {
                run(ui, text, json!({"action": "op", "op": op}));
            }
        });
    }
    ui.menu_button(li_i18n::library::t("Intersect with"), |ui| component_menu(app, ui, "intersect"));
    ui.menu_button(li_i18n::library::t("Subtract"), |ui| component_menu(app, ui, "subtract"));
    ui.separator();
    if ui.button(li_i18n::library::t("Rename…")).clicked() {
        app.ui.renaming_component = Some((mask, k, label.to_string()));
        ui.close();
    }
    let del = if count == 1 {
        li_i18n::tr_format!("Delete \"{label}\" (and the mask)", label = label)
    } else {
        li_i18n::tr_format!("Delete \"{label}\"", label = label)
    };
    if ui.button(del).clicked() {
        let _ = app.run("mask.component", json!({"id": mask, "component": k, "action": "delete"}));
        ui.close();
    }
}

/// Whether a mask `kind` is offered: Object needs the candle SAM 3, which only some builds can
/// run. Describe (SAM 3 on ONNX Runtime) is offered in every build and says why when it can't run.
pub(crate) fn offered(kind: &str) -> bool {
    lightcraft_engine::segment::Segmenter::AVAILABLE || kind != "object"
}

/// Whether the SAM 3 model for Object is missing in a build that could use it: then the download
/// is offered (to start the Object selection combined by `op` afterwards) instead.
fn needs_model(app: &mut LightcraftApp, op: &str) -> bool {
    let seg = &app.session.segmenter;
    let missing = lightcraft_engine::segment::Segmenter::AVAILABLE && seg.dir.is_some() && !seg.installed();
    if missing {
        app.offer_sam_download(Some(("object", op)));
    }
    missing
}

/// Start an Object selection (SAM 3 clicks): a new mask, or a component of the selected one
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
    if offered("object") {
        let b = ui.button(li_i18n::library::t("Object"));
        register(ui.ctx(), format!("maskComp:{op}:object"), b.rect);
        if b.clicked() {
            start_object(app, ui.ctx(), op);
        }
    }
    if offered("prompt") {
        let b = ui.button(li_i18n::library::t("Describe…"));
        register(ui.ctx(), format!("maskComp:{op}:prompt"), b.rect);
        if b.clicked() {
            start_describe(app, op);
        }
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
                app.ui.brush_erase = false;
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

pub(crate) fn brush_settings(app: &mut LightcraftApp, ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    egui::Frame::NONE.inner_margin(egui::Margin { left: 24, right: 22, top: 6, bottom: 0 }).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(li_i18n::library::t("Brush")).font(t.semibold(13.0)));
            if text_button(ui, "brushAdd", li_i18n::library::t("Add"), !app.ui.brush_erase).clicked() {
                app.ui.brush_erase = false;
            }
            if text_button(ui, "brushErase", li_i18n::library::t("Erase"), app.ui.brush_erase).clicked() {
                app.ui.brush_erase = true;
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
