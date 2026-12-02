//! The chosen component's settings in the Masking panel.

use egui::{Rect, Sense, Stroke, pos2, vec2};
use lightcraft_develop::{ControlSpec, MaskShape, Section, Track};
use serde_json::json;

use crate::LightcraftApp;
use crate::panels::edit::apply_slider_out;
use crate::theme::Tokens;
use crate::widgets::{register, text_button};

/// Controls for a range component: the selected range (two handles over a dark → light bar),
/// Smoothness, and Show Luminance Map; colour ranges get Refine.
pub(super) fn range_controls(app: &mut LightcraftApp, ui: &mut egui::Ui, comp: usize, shape: &MaskShape) {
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
                crate::panels::tool_tips::attach(app.ui.settings.tool_tips, ui, &resp, crate::panels::tool_tips::StripTool::MaskColor);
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
