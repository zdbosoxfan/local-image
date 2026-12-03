//! The chosen mask's card (name, overlay, invert, Refine Edges, opacity) and its chosen
//! component's settings.

use egui::{Rect, Sense, Stroke, pos2, vec2};
use lightcraft_develop::{ControlSpec, Mask, MaskShape, Section, Track};
use serde_json::json;

use crate::LightcraftApp;
use crate::mask_ui::{self, Tool};
use crate::panels::edit::apply_slider_out;
use crate::theme::Tokens;
use crate::widgets::{register, text_button};

/// The MASK card: the name (edited in place; New Mask and a double-click on the list focus it),
/// Show Overlay, Invert, Refine Edges and the mask's opacity.
pub(super) fn show(app: &mut LightcraftApp, ui: &mut egui::Ui, m: &Mask) {
    let t = Tokens::get(ui.ctx());
    let open = !app.ui.section_open("mask-card-collapsed");
    let (resp, _) = crate::widgets::section_header(ui, "maskCard", "Mask", open, None);
    // the mask's name after the title, as the user wrote it (never translated)
    let size = li_ui_kit::widget_style::HEADER_FONT;
    let title = ui.painter().layout_no_wrap(li_i18n::library::t("Mask").to_string(), t.semibold(size), t.text).size().x;
    let at = pos2(resp.rect.left() + li_ui_kit::widget_style::HEADER_TEXT_INSET + title + 8.0, resp.rect.center().y);
    let mut job = egui::text::LayoutJob::simple_singleline(m.name.clone(), t.font(13.0), t.text_label);
    job.wrap = egui::text::TextWrapping::truncate_at_width((resp.rect.right() - 8.0 - at.x).max(0.0));
    let name = ui.painter().layout_job(job);
    ui.painter().galley(at - vec2(0.0, name.size().y / 2.0), name, t.text_label);
    if resp.clicked() {
        app.ui.toggle_section("mask-card-collapsed");
    }
    if !open {
        return;
    }
    egui::Frame::NONE.inner_margin(egui::Margin { left: 24, right: 22, top: 0, bottom: 6 }).show(ui, |ui| {
        egui::Frame::NONE.fill(t.inset).corner_radius(4).inner_margin(egui::Margin { left: 10, right: 10, top: 8, bottom: 4 }).show(ui, |ui| {
            name_field(app, ui, m);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 16.0;
                let mut overlay = app.ui.mask_overlay;
                if crate::widgets::checkbox(ui, "maskShowOverlay", &mut overlay, "Show Overlay").changed() {
                    app.ui.mask_overlay = overlay;
                }
                let mut invert = m.invert;
                if crate::widgets::checkbox(ui, "maskInverted", &mut invert, "Invert").changed() {
                    let _ = app.run("mask.invert", json!({"id": m.id}));
                }
            });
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
            let owner = crate::widgets::numeric_owner(app, ("mask-tools", m.id));
            let out = crate::widgets::numeric_slider(ui, &refine, m.refine, true, None, owner);
            apply_slider_out(app, &refine, out, |app, v| app.run("mask.refine", json!({"id": m.id, "value": v})));
            let opacity = crate::panels::layer_bar::OPACITY;
            let out =
                crate::widgets::numeric_slider(ui, &opacity, m.opacity, true, None, crate::widgets::numeric_owner(app, ("layer-opacity", m.id)));
            if out.value.is_some() {
                mask_ui::overlay_off_for_look(app);
            }
            apply_slider_out(app, &opacity, out, |app, v| app.run("mask.setOpacity", json!({"id": m.id, "value": v})));
        });
    });
}

/// The mask's name: the field edits `UiState::renaming_mask` and renames on Enter or when it
/// loses focus; Escape keeps the old name.
fn name_field(app: &mut LightcraftApp, ui: &mut egui::Ui, m: &Mask) {
    let t = Tokens::get(ui.ctx());
    let editing = app.ui.renaming_mask.as_ref().filter(|(id, _)| *id == m.id).map(|(_, name)| name.clone());
    let mut name = editing.clone().unwrap_or_else(|| m.name.clone());
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(li_i18n::library::t("Name")).color(t.text_dim));
        let r = crate::widgets::text_field(ui, "maskName", &mut name, "Name");
        if editing.is_none() {
            if r.has_focus() {
                app.ui.renaming_mask = Some((m.id, name));
            }
            return;
        }
        if !app.host_modal && !r.has_focus() && !r.lost_focus() {
            r.request_focus();
        }
        if !app.host_modal && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            app.ui.renaming_mask = None;
        } else if !app.host_modal && r.lost_focus() {
            app.ui.renaming_mask = None;
            let name = name.trim();
            if !name.is_empty() && name != m.name {
                let _ = app.run("mask.rename", json!({"id": m.id, "name": name}));
            }
        } else {
            app.ui.renaming_mask = Some((m.id, name));
        }
    });
}

/// The chosen component's own settings (only kinds that have some): a range's draggable bar and
/// its softness, Radial's Feather, Color Range's Pick and Refine, Object's Edge, Landscape's Class,
/// People's Part and Person.
pub(super) fn shape_settings(app: &mut LightcraftApp, ui: &mut egui::Ui, mask: u32, comp: usize, shape: &MaskShape) {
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
                p.circle_filled(pos2(x(v), rect.center().y), 5.0, t.overlay_fg);
                p.circle_stroke(pos2(x(v), rect.center().y), 5.0, Stroke::new(1.0, t.overlay_bg));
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
            let r = crate::widgets::checkbox(ui, &format!("lumMap{comp}"), &mut map, "Show Luminance Map");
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
                        "No depth map: download the Depth model (Preferences › AI › On-device Tools) and add the mask again.",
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
                // near light, far dark, as a depth map reads
                p.rect_filled(r, 0.0, t.overlay_fg.lerp_to_gamma(t.overlay_bg, a));
            }
            let x = |v: f64| rect.left() + v.clamp(0.0, 1.0) as f32 * w;
            p.rect_stroke(
                Rect::from_min_max(pos2(x(lo), rect.top() + 2.0), pos2(x(hi), rect.bottom() - 2.0)),
                2.0,
                Stroke::new(1.5, t.accent),
                egui::StrokeKind::Middle,
            );
            for v in [lo, hi] {
                p.circle_filled(pos2(x(v), rect.center().y), 5.0, t.overlay_fg);
                p.circle_stroke(pos2(x(v), rect.center().y), 5.0, Stroke::new(1.0, t.overlay_bg));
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
                id: "depthFeather",
                label: "Feather",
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
                let picking = app.ui.tool == Tool::ColorPick.as_str();
                let resp = text_button(ui, &format!("colorPick{comp}"), li_i18n::library::t("Pick"), picking);
                crate::panels::tool_tips::attach(app.ui.settings.tool_tips, ui, &resp, crate::panels::tool_tips::StripTool::MaskColor);
                if resp.clicked() {
                    if picking {
                        mask_ui::put_down(app);
                    } else {
                        super::hold(app, Tool::ColorPick, mask, comp);
                    }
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
        MaskShape::Radial { feather, .. } => {
            let spec = ControlSpec {
                id: "radialFeather",
                label: "Feather",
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
                *feather,
                true,
                None,
                crate::widgets::numeric_owner(app, ("mask-component", comp, app.session.catalog.revision)),
            );
            let base = shape.clone();
            apply_slider_out(app, &spec, out, |app, v| {
                let mut s = base.clone();
                if let MaskShape::Radial { feather, .. } = &mut s {
                    *feather = v;
                }
                app.run("mask.update", json!({"component": comp, "shape": s}))
            });
        }
        MaskShape::Landscape { class, .. } => {
            let mut key = class.as_str();
            let options: Vec<(&str, &str)> = li_seg::landscape::Part::ALL.iter().map(|p| (p.key(), p.label())).collect();
            let changed = ui
                .horizontal(|ui| {
                    ui.label(egui::RichText::new(li_i18n::library::t("Class")).color(t.text_dim));
                    crate::widgets::choice(ui, "maskLandscapeClass", &mut key, &options)
                })
                .inner;
            if changed && let Err(e) = app.run("mask.update", json!({"id": mask, "component": comp, "class": key})) {
                app.toast_error(ui.ctx(), e);
            }
        }
        MaskShape::People { parts, pick, .. } => {
            let mut phrase = parts.first().and_then(|p| li_seg::sam3::phrase_of(p)).unwrap_or_default();
            let options: Vec<(&str, &str)> = li_seg::sam3::PARTS.iter().map(|(label, phrase)| (*phrase, *label)).collect();
            let changed = ui
                .horizontal(|ui| {
                    ui.label(egui::RichText::new(li_i18n::library::t("Part")).color(t.text_dim));
                    crate::widgets::choice(ui, "maskPeoplePart", &mut phrase, &options)
                })
                .inner;
            if changed && let Err(e) = app.run("mask.people.set", json!({"id": mask, "component": comp, "phrase": phrase})) {
                app.toast_error(ui.ctx(), e);
            }
            let asks = app.session.active().map(|id| app.session.people_asks(id)).unwrap_or_default();
            let who = match (asks.iter().find(|(m, k, _)| (*m, *k) == (mask, comp)), pick) {
                (Some((_, _, ask)), _) if ask.someone_else => "Made for someone else",
                (Some(_), _) => "Which person?",
                (None, Some(_)) => "One person",
                (None, None) => "All people",
            };
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new(li_i18n::library::t("Person")).color(t.text_dim));
                ui.label(li_i18n::library::t(who));
                if text_button(ui, "maskPersonChange", "Change…", false).clicked() {
                    super::people::change(app, ui.ctx(), mask, comp);
                }
            });
        }
        _ => {}
    }
}
