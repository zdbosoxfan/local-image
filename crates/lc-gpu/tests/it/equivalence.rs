//! CPU ↔ GPU equivalence: the same settings rendered by the CPU pipeline (the reference) and by
//! `lightcraft_gpu::render`, compared in 8-bit sRGB.
//!
//! Bounds: mean |Δ| < 0.5 LSB and max |Δ| ≤ 3 LSB per
//! channel for every case. Fails when no GPU adapter exists.

use std::sync::Arc;

use li_raster::{RgbFrame, Rgba8};
use lightcraft_develop::{BrushStroke, DevelopSettings, Mask, MaskComponent, MaskOp, MaskShape, Spot, Treatment, VignetteStyle, WbMode, Wheel};
use lightcraft_geom::{Orientation, Point, Rect};
use lightcraft_pipeline::{Quality, RenderRequest, SourceInfo, StageCache, render};

use crate::parity::{require_gpu, scene};

const MEAN_LSB: f64 = 0.5;
const MAX_LSB: u8 = 3;

#[test]
fn camera_tone_and_relative_wb() {
    let _gpu = crate::support::lock();
    require_gpu();
    let src = scene(2, 320, 240);
    let curve = lightcraft_pipeline::tone::CameraTone::new(std::array::from_fn(|i| {
        let x = 0.004 * 1.18f32.powi(i as i32);
        [x, 1.0 - (-2.0 * x).exp()]
    }))
    .unwrap();
    let info = SourceInfo { raw: true, relative_wb: true, camera_tone: Some(curve), ..Default::default() };
    let mut s = DevelopSettings { look: lightcraft_develop::Look::Camera, ..Default::default() };
    check("camera tone neutral", &src, &info, &s, &RenderRequest::fit(320, 240));
    s.light.exposure = 1.0;
    s.light.contrast = 40.0;
    s.wb.mode = WbMode::Custom;
    s.wb.temp = 8000.0;
    check("camera tone edited", &src, &info, &s, &RenderRequest::fit(320, 240));
    // a camera chroma curve: richer shadows, highlights bleached toward white
    let curve = curve.with_chroma([1.4, 1.3, 1.1, 1.0, 0.7, 0.4, 0.25, 0.2]).unwrap();
    let info = SourceInfo { camera_tone: Some(curve), ..info };
    check(
        "camera chroma curve",
        &src,
        &info,
        &DevelopSettings { look: lightcraft_develop::Look::Camera, ..Default::default() },
        &RenderRequest::fit(320, 240),
    );
    check("camera chroma curve edited", &src, &info, &s, &RenderRequest::fit(320, 240));
    // a scale that drops steeply and recovers, held back along saturated ramps
    let curve = curve.with_chroma([1.1, 1.0, 0.8, 1.2, 0.9, 0.3, 0.7, 1.0]).unwrap();
    let info = SourceInfo { camera_tone: Some(curve), ..info };
    let ramp = Arc::new(RgbFrame::from_fn(512, 32, |x, y| {
        let colour = if y < 16 { [1.0, 1.0, 0.1] } else { [1.0, 0.6, 0.2] };
        colour.map(|v| v * x as f32 / 96.0)
    }));
    for hue in [75.0, 100.0] {
        let mut s = DevelopSettings { look: lightcraft_develop::Look::Camera, ..Default::default() };
        s.look_options.hue_preservation = hue;
        check(&format!("camera chroma rebound, hue {hue}"), &ramp, &info, &s, &RenderRequest::fit(512, 32));
    }
}

/// (mean |Δ|, max |Δ|, share of channels with |Δ| > 1).
fn diff(a: &Rgba8, b: &Rgba8) -> (f64, u8, f64) {
    assert_eq!((a.width, a.height), (b.width, b.height));
    let (mut sum, mut max, mut over) = (0u64, 0u8, 0u64);
    for (p, q) in a.data.iter().zip(&b.data) {
        for c in 0..3 {
            let d = p[c].abs_diff(q[c]);
            sum += d as u64;
            max = max.max(d);
            over += (d > 1) as u64;
        }
    }
    let n = (a.data.len() * 3) as f64;
    (sum as f64 / n, max, over as f64 / n)
}

fn check(name: &str, src: &Arc<RgbFrame>, info: &SourceInfo, s: &DevelopSettings, req: &RenderRequest) -> (f64, u8) {
    let cpu = render(src, info, s, req).image;
    let gpu = lightcraft_gpu::render(src, info, s, req, None).expect("gpu render");
    let (mean, max, over) = diff(&cpu, &gpu.image);
    eprintln!("{name:<28} {}x{}  mean {mean:.4}  max {max}  >1: {:.4}%", cpu.width, cpu.height, over * 100.0);
    assert!(mean < MEAN_LSB && max <= MAX_LSB, "{name}: mean {mean:.4} LSB, max {max} LSB");
    (mean, max)
}

type Edit = fn(&mut DevelopSettings);

fn typical(s: &mut DevelopSettings) {
    s.light.exposure = 0.3;
    s.light.highlights = -40.0;
    s.light.shadows = 30.0;
    s.effects.clarity = 15.0;
    s.effects.texture = 10.0;
    s.effects.dehaze = 10.0;
    s.detail.nr_luminance = 30.0;
    s.detail.nr_color = 25.0;
    s.detail.sharpen_amount = 40.0;
}

/// A render big enough for the per-pixel stage to run in several bands of rows (and the render
/// in many submissions), with grain (position-dependent) and masks.
#[test]
fn banded_full_size_render_matches() {
    let _gpu = crate::support::lock();
    require_gpu();
    let (w, h) = (3000, 2000);
    let src = scene(3, w, h);
    let mut s = DevelopSettings::default();
    typical(&mut s);
    s.grain.amount = 30.0;
    s.vignette.amount = -30.0;
    s.masks = vec![Mask {
        components: vec![MaskComponent {
            enabled: true,
            name: None,
            op: MaskOp::Add,
            invert: false,
            shape: MaskShape::Linear { start: Point::new(0.5, 0.0), end: Point::new(0.5, 0.9) },
        }],
        adjust: lightcraft_develop::LocalAdjustments { exposure: -0.6, ..Default::default() },
        ..Default::default()
    }];
    check("banded 3000×2000", &src, &SourceInfo { raw: true, ..Default::default() }, &s, &RenderRequest::fit(w, h));
}

fn cases() -> Vec<(&'static str, Edit)> {
    vec![
        ("default", |_| {}),
        ("typical", typical),
        ("exposure/contrast/whites", |s| {
            s.light.exposure = -0.7;
            s.light.contrast = 45.0;
            s.light.whites = 30.0;
            s.light.blacks = -25.0;
        }),
        ("whites/blacks with highlights/shadows", |s| {
            s.light.highlights = -50.0;
            s.light.shadows = 40.0;
            s.light.whites = 60.0;
            s.light.blacks = -45.0;
        }),
        ("vibrance/saturation", |s| {
            s.color.vibrance = 40.0;
            s.color.saturation = -20.0;
        }),
        ("colour mixer", |s| {
            s.mixer.blue.sat = -60.0;
            s.mixer.orange.hue = 30.0;
            s.mixer.green.lum = 40.0;
        }),
        ("colour mixer luminance extremes", |s| {
            s.mixer.blue.lum = -100.0;
            s.mixer.aqua.lum = 70.0;
            s.mixer.orange.lum = -100.0;
            s.mixer.red.sat = 100.0;
        }),
        ("point color", |s| {
            use lightcraft_develop::PointColor;
            s.point_colors = vec![
                PointColor {
                    lum: 0.62,
                    chroma: 0.09,
                    hue: 60.0,
                    hue_shift: 40.0,
                    sat_shift: -30.0,
                    lum_shift: 20.0,
                    range: 80.0,
                    ..Default::default()
                },
                PointColor { lum: 0.5, chroma: 0.12, hue: 270.0, variance: -60.0, sat_shift: 40.0, hue_range: 80.0, ..Default::default() },
                PointColor { lum: 0.4, chroma: 0.01, hue: 0.0, lum_shift: -30.0, ..Default::default() },
            ];
        }),
        ("b&w mix", |s| {
            s.treatment = Treatment::Bw;
            s.bw_mix.blue = 60.0;
            s.bw_mix.red = -30.0;
        }),
        ("colour grading", |s| {
            s.grading.shadows = Wheel { hue: 220.0, sat: 40.0, lum: -10.0 };
            s.grading.highlights = Wheel { hue: 40.0, sat: 30.0, lum: 10.0 };
            s.grading.global = Wheel { hue: 300.0, sat: 10.0, lum: 0.0 };
            s.grading.blending = 70.0;
            s.grading.balance = 20.0;
        }),
        ("tone curves", |s| {
            s.curve.highlights = -30.0;
            s.curve.shadows = 25.0;
            s.curve.master = vec![Point::new(0.0, 0.05), Point::new(0.5, 0.55), Point::new(1.0, 0.95)];
            s.curve.blue = vec![Point::new(0.0, 0.0), Point::new(0.5, 0.45), Point::new(1.0, 1.0)];
        }),
        ("tone curves + refine saturation", |s| {
            s.curve.master = vec![Point::new(0.0, 0.0), Point::new(0.25, 0.15), Point::new(0.75, 0.88), Point::new(1.0, 1.0)];
            s.curve.lights = 30.0;
            s.curve.refine_saturation = 20.0;
        }),
        ("vignette (highlight)", |s| {
            s.vignette.amount = -60.0;
            s.vignette.highlights = 50.0;
            s.vignette.roundness = -40.0;
        }),
        ("vignette (paint, +)", |s| {
            s.vignette.amount = 40.0;
            s.vignette.style = VignetteStyle::PaintOverlay;
        }),
        ("vignette (paint, -)", |s| {
            s.vignette.amount = -40.0;
            s.vignette.style = VignetteStyle::PaintOverlay;
        }),
        ("grain", |s| {
            s.grain.amount = 50.0;
            s.grain.size = 40.0;
            s.grain.roughness = 60.0;
        }),
        ("dehaze -", |s| s.effects.dehaze = -50.0),
        ("dehaze +", |s| s.effects.dehaze = 60.0),
        ("clarity/texture -", |s| {
            s.effects.clarity = -60.0;
            s.effects.texture = -40.0;
        }),
        ("sharpen masking", |s| {
            s.detail.sharpen_amount = 90.0;
            s.detail.sharpen_masking = 60.0;
        }),
        ("white balance", |s| {
            s.wb.mode = WbMode::Custom;
            s.wb.temp = 8200.0;
            s.wb.tint = 15.0;
        }),
        ("noise reduction", |s| {
            s.detail.nr_luminance = 70.0;
            s.detail.nr_detail = 30.0;
            s.detail.nr_color = 60.0;
            s.detail.nr_color_smoothness = 50.0;
        }),
        ("crop + straighten + flip", |s| {
            s.crop.geometry.rect = Rect::new(0.1, 0.05, 0.85, 0.9);
            s.crop.geometry.angle = 7.5;
            s.crop.flip_h = true;
        }),
        ("orientation", |s| s.orientation = Orientation::Rotate90),
        ("lens + perspective", |s| {
            s.optics.distortion = 30.0;
            s.optics.vignetting = 40.0;
            s.optics.ca_red = 50.0;
            s.optics.ca_blue = -40.0;
            s.geometry.vertical = 20.0;
        }),
        ("masks (gradients)", |s| {
            s.masks = vec![
                Mask {
                    components: vec![MaskComponent {
                        enabled: true,
                        name: None,
                        op: MaskOp::Add,
                        invert: false,
                        shape: MaskShape::Linear { start: Point::new(0.5, 0.0), end: Point::new(0.5, 0.6) },
                    }],
                    adjust: lightcraft_develop::LocalAdjustments { exposure: -0.8, temp: -30.0, saturation: 20.0, ..Default::default() },
                    ..Default::default()
                },
                Mask {
                    components: vec![
                        MaskComponent {
                            enabled: true,
                            name: None,
                            op: MaskOp::Add,
                            invert: false,
                            shape: MaskShape::Radial { center: Point::new(0.4, 0.6), rx: 0.25, ry: 0.15, angle: 20.0, feather: 60.0, invert: false },
                        },
                        MaskComponent {
                            enabled: true,
                            name: None,
                            op: MaskOp::Intersect,
                            invert: true,
                            shape: MaskShape::Linear { start: Point::new(0.0, 0.0), end: Point::new(1.0, 1.0) },
                        },
                    ],
                    adjust: lightcraft_develop::LocalAdjustments {
                        shadows: 40.0,
                        clarity: 30.0,
                        contrast: 20.0,
                        color_hue: 30.0,
                        color_sat: 50.0,
                        hue: 10.0,
                        ..Default::default()
                    },
                    ..Default::default()
                },
            ];
        }),
        ("masks (brush + ranges)", |s| {
            let stroke = BrushStroke {
                points: vec![Point::new(0.1, 0.3), Point::new(0.5, 0.4), Point::new(0.8, 0.35)],
                size: 0.04,
                flow: 60.0,
                ..Default::default()
            };
            let erase = BrushStroke { points: vec![Point::new(0.5, 0.4)], size: 0.03, erase: true, ..Default::default() };
            s.masks = vec![
                Mask {
                    components: vec![MaskComponent {
                        enabled: true,
                        name: None,
                        op: MaskOp::Add,
                        invert: false,
                        shape: MaskShape::Brush { strokes: vec![stroke, erase] },
                    }],
                    adjust: lightcraft_develop::LocalAdjustments { exposure: 0.7, whites: 20.0, blacks: -20.0, dehaze: 30.0, ..Default::default() },
                    ..Default::default()
                },
                Mask {
                    components: vec![MaskComponent {
                        enabled: true,
                        name: None,
                        op: MaskOp::Add,
                        invert: false,
                        shape: MaskShape::LuminanceRange { lo: 0.5, hi: 0.8, lo_feather: 0.1, hi_feather: 0.1 },
                    }],
                    adjust: lightcraft_develop::LocalAdjustments { highlights: -50.0, texture: 30.0, sharpness: 40.0, ..Default::default() },
                    ..Default::default()
                },
                Mask {
                    components: vec![MaskComponent {
                        enabled: true,
                        name: None,
                        op: MaskOp::Add,
                        invert: false,
                        shape: MaskShape::ColorRange { samples: vec![[0.6, -0.05, -0.08]], refine: 50.0 },
                    }],
                    adjust: lightcraft_develop::LocalAdjustments { saturation: 40.0, tint: 20.0, ..Default::default() },
                    invert: true,
                    ..Default::default()
                },
            ];
        }),
        ("range masks after primary tools", |s| {
            s.light.shadows = 60.0;
            s.color.saturation = 30.0;
            s.treatment = Treatment::Bw;
            let range = |shape, adjust| Mask {
                components: vec![MaskComponent { enabled: true, name: None, op: MaskOp::Add, invert: false, shape }],
                adjust,
                ..Default::default()
            };
            s.masks = vec![
                range(
                    MaskShape::LuminanceRange { lo: 0.2, hi: 0.5, lo_feather: 0.1, hi_feather: 0.1 },
                    lightcraft_develop::LocalAdjustments { exposure: 0.5, shadows: 30.0, ..Default::default() },
                ),
                range(
                    MaskShape::ColorRange { samples: vec![[0.6, -0.05, -0.08]], refine: 60.0 },
                    lightcraft_develop::LocalAdjustments { exposure: -0.5, dehaze: 20.0, ..Default::default() },
                ),
            ];
        }),
        ("masks (cpu shapes, ops, amount)", |s| {
            s.masks = vec![
                Mask {
                    components: vec![
                        MaskComponent {
                            enabled: true,
                            name: None,
                            op: MaskOp::Add,
                            invert: false,
                            shape: MaskShape::Sky { seg: None, hint: vec![], exclude: vec![] },
                        },
                        MaskComponent {
                            enabled: true,
                            name: None,
                            op: MaskOp::Subtract,
                            invert: false,
                            shape: MaskShape::Radial { center: Point::new(0.7, 0.2), rx: 0.1, ry: 0.1, angle: 0.0, feather: 30.0, invert: false },
                        },
                    ],
                    adjust: lightcraft_develop::LocalAdjustments { exposure: -0.5, dehaze: 40.0, amount: 70.0, ..Default::default() },
                    ..Default::default()
                },
                Mask {
                    components: vec![MaskComponent {
                        enabled: true,
                        name: None,
                        op: MaskOp::Intersect,
                        invert: false,
                        shape: MaskShape::Subject { seg: None },
                    }],
                    adjust: lightcraft_develop::LocalAdjustments { exposure: 0.5, ..Default::default() },
                    ..Default::default()
                },
                Mask {
                    components: vec![MaskComponent {
                        enabled: true,
                        name: None,
                        op: MaskOp::Add,
                        invert: true,
                        shape: MaskShape::Background { seg: None },
                    }],
                    adjust: lightcraft_develop::LocalAdjustments { saturation: -60.0, ..Default::default() },
                    invert: true,
                    ..Default::default()
                },
            ];
        }),
        ("masks (local noise, moiré, defringe)", |s| {
            let radial = MaskShape::Radial { center: Point::new(0.4, 0.6), rx: 0.3, ry: 0.25, angle: 0.0, feather: 50.0, invert: false };
            let linear = MaskShape::Linear { start: Point::new(0.5, 0.0), end: Point::new(0.5, 0.7) };
            let m = |shape, adjust| Mask {
                components: vec![MaskComponent { enabled: true, name: None, op: MaskOp::Add, invert: false, shape }],
                adjust,
                ..Default::default()
            };
            use lightcraft_develop::LocalAdjustments as L;
            s.masks = vec![
                m(radial, L { noise: 80.0, moire: 60.0, defringe: 100.0, ..Default::default() }),
                m(linear, L { noise: -60.0, moire: -40.0, ..Default::default() }),
            ];
        }),
        ("masks (auto mask brush)", |s| {
            let st = |pts: &[(f64, f64)], auto_mask, erase| BrushStroke {
                points: pts.iter().map(|p| Point::new(p.0, p.1)).collect(),
                size: 0.06,
                feather: 40.0,
                flow: 80.0,
                auto_mask,
                erase,
                ..Default::default()
            };
            let strokes = vec![
                st(&[(0.2, 0.55), (0.5, 0.6), (0.8, 0.5)], true, false),
                st(&[(0.3, 0.2), (0.6, 0.25)], false, false),
                st(&[(0.5, 0.58)], true, true),
            ];
            s.masks = vec![Mask {
                components: vec![MaskComponent { enabled: true, name: None, op: MaskOp::Add, invert: false, shape: MaskShape::Brush { strokes } }],
                adjust: lightcraft_develop::LocalAdjustments { exposure: 1.0, saturation: -50.0, ..Default::default() },
                ..Default::default()
            }];
        }),
        ("masks (brush: strokes painted by stroke beside stored ones)", |s| {
            let st = |y: f64, flow, feather, by_stroke, erase| BrushStroke {
                points: [(0.1, y), (0.5, y + 0.1), (0.55, y + 0.1), (0.8, y + 0.05)].map(|p| Point::new(p.0, p.1)).to_vec(),
                size: 0.06,
                feather,
                flow,
                by_stroke,
                erase,
                ..Default::default()
            };
            let click = BrushStroke { points: vec![Point::new(0.9, 0.8)], flow: 50.0, ..st(0.0, 0.0, 100.0, true, false) };
            let strokes = vec![
                st(0.1, 100.0, 100.0, true, false),
                st(0.3, 25.0, 100.0, true, false),
                BrushStroke { density: 60.0, ..st(0.45, 60.0, 50.0, true, false) },
                st(0.65, 25.0, 100.0, false, false),
                st(0.2, 50.0, 80.0, true, true),
                click,
            ];
            s.masks = vec![Mask {
                components: vec![MaskComponent { enabled: true, name: None, op: MaskOp::Add, invert: false, shape: MaskShape::Brush { strokes } }],
                adjust: lightcraft_develop::LocalAdjustments { exposure: -1.0, ..Default::default() },
                ..Default::default()
            }];
        }),
        ("masks (auto mask brush painted by stroke)", |s| {
            let stroke = BrushStroke {
                points: vec![Point::new(0.1, 0.3), Point::new(0.5, 0.45), Point::new(0.85, 0.4)],
                size: 0.06,
                feather: 100.0,
                flow: 40.0,
                auto_mask: true,
                by_stroke: true,
                ..Default::default()
            };
            let soft = BrushStroke { points: vec![Point::new(0.2, 0.8), Point::new(0.7, 0.75)], auto_mask: false, ..stroke.clone() };
            s.masks = vec![Mask {
                components: vec![MaskComponent {
                    enabled: true,
                    name: None,
                    op: MaskOp::Add,
                    invert: false,
                    shape: MaskShape::Brush { strokes: vec![stroke, soft] },
                }],
                adjust: lightcraft_develop::LocalAdjustments { exposure: -1.0, ..Default::default() },
                ..Default::default()
            }];
        }),
        ("masks (layer opacity)", |s| {
            // an opacity on a mask with only the quick local sliders stays on the GPU
            s.masks = vec![Mask {
                components: vec![MaskComponent {
                    enabled: true,
                    name: None,
                    op: MaskOp::Add,
                    invert: false,
                    shape: MaskShape::Radial { center: Point::new(0.45, 0.5), rx: 0.3, ry: 0.25, angle: 0.0, feather: 50.0, invert: false },
                }],
                adjust: lightcraft_develop::LocalAdjustments {
                    exposure: 1.0,
                    contrast: 30.0,
                    saturation: -50.0,
                    amount: 120.0,
                    ..Default::default()
                },
                opacity: 45.0,
                ..Default::default()
            }];
        }),
        ("calibration", |s| {
            s.calibration.shadows_tint = 40.0;
            s.calibration.red_hue = 50.0;
            s.calibration.red_sat = -30.0;
            s.calibration.green_hue = -40.0;
            s.calibration.blue_sat = 60.0;
            s.calibration.blue_hue = 25.0;
        }),
        ("calibration + HSL + b&w", |s| {
            s.calibration.shadows_tint = -50.0;
            s.calibration.blue_sat = 60.0;
            s.calibration.red_hue = -30.0;
            s.mixer.blue.sat = -60.0;
            s.treatment = Treatment::Bw;
        }),
        ("spots + defringe (cpu stage)", |s| {
            s.spots = vec![Spot { points: vec![Point::new(0.3, 0.3)], size: 0.03, source_offset: Some(Point::new(0.1, 0.0)), ..Default::default() }];
            s.optics.defringe_purple_amount = 5.0;
        }),
    ]
}

#[test]
fn gpu_matches_cpu() {
    let _gpu = crate::support::lock();
    require_gpu();
    let src = scene(0, 960, 640);
    let raw = SourceInfo { raw: true, ..Default::default() };
    let req = RenderRequest::fit(720, 720);
    let mut worst = (0.0f64, 0u8);
    for (name, edit) in cases() {
        let mut s = DevelopSettings::default();
        edit(&mut s);
        let (m, x) = check(name, &src, &raw, &s, &req);
        worst = (worst.0.max(m), worst.1.max(x));
    }
    eprintln!("worst: mean {:.4} LSB, max {} LSB", worst.0, worst.1);
}

/// Components that are off are left out on the GPU as on the CPU: a subtraction after a
/// switched-off first shape cuts nothing, a later live shape still adds, and a mask whose
/// components are all off has no effect even inverted.
#[test]
fn switched_off_mask_components_match() {
    let _gpu = crate::support::lock();
    require_gpu();
    let src = scene(0, 960, 640);
    let raw = SourceInfo { raw: true, ..Default::default() };
    let req = RenderRequest::fit(720, 720);
    let radial = |x| MaskShape::Radial { center: Point::new(x, 0.5), rx: 0.2, ry: 0.2, angle: 0.0, feather: 40.0, invert: false };
    let component = |op, enabled, shape| MaskComponent { enabled, name: None, op, invert: false, shape };
    let adjust = lightcraft_develop::LocalAdjustments { exposure: -1.0, ..Default::default() };
    let s = DevelopSettings {
        masks: vec![
            Mask {
                components: vec![component(MaskOp::Add, false, MaskShape::Full), component(MaskOp::Subtract, true, radial(0.3))],
                adjust,
                ..Default::default()
            },
            Mask {
                components: vec![
                    component(MaskOp::Add, false, MaskShape::Linear { start: Point::new(0.5, 0.0), end: Point::new(0.5, 0.9) }),
                    component(MaskOp::Subtract, true, radial(0.5)),
                    component(MaskOp::Add, true, radial(0.7)),
                ],
                adjust,
                ..Default::default()
            },
            Mask { components: vec![component(MaskOp::Add, false, MaskShape::Full)], adjust, invert: true, ..Default::default() },
        ],
        ..Default::default()
    };
    check("switched-off components", &src, &raw, &s, &req);
}

#[test]
fn masked_dehaze_unit_transmission_is_identity() {
    let _gpu = crate::support::lock();
    use lightcraft_develop::{LocalAdjustments, Look};
    // Negative channels from Mitchell resampling in the original 720x480 mask
    // case, plus ordinary scene colours. Small positive alpha must behave like
    // zero alpha when transmission and exposure gain both round to 1.
    let colours = [
        [-0.004_114_710_3, 0.001_321_920_3, 0.004_300_609_7],
        [-0.003_025_98, 0.002_429_790_8, 0.005_604_162],
        [-0.1, 0.2, 0.3],
        [0.3, 0.2, 0.1],
        [1.2, 0.9, 0.7],
    ];
    let src = Arc::new(RgbFrame::from_fn(80, 48, |x, y| colours[(x + y) % colours.len()]));
    let info = SourceInfo { raw: true, ..Default::default() };
    let req = RenderRequest::fit(80, 48);
    require_gpu();
    for look in Look::ALL {
        let mut s = DevelopSettings { look, ..Default::default() };
        s.masks = vec![
            Mask {
                components: vec![MaskComponent {
                    enabled: true,
                    name: None,
                    op: MaskOp::Add,
                    invert: false,
                    shape: MaskShape::Linear { start: Point::new(0.5, 1.0), end: Point::new(0.5, 2.0) },
                }],
                adjust: LocalAdjustments { exposure: -0.5, dehaze: 40.0, amount: 70.0, ..Default::default() },
                opacity: 0.0,
                ..Default::default()
            },
            Mask {
                components: vec![MaskComponent {
                    enabled: true,
                    name: None,
                    op: MaskOp::Add,
                    invert: true,
                    shape: MaskShape::Background { seg: None },
                }],
                adjust: LocalAdjustments { saturation: -60.0, ..Default::default() },
                invert: true,
                ..Default::default()
            },
        ];
        let zero = render(&src, &info, &s, &req).image;
        for opacity in [0.0, 1e-12, 1e-8, 1e-6, 100.0] {
            s.masks[0].opacity = opacity;
            let cpu = render(&src, &info, &s, &req).image;
            if opacity < 100.0 {
                // An arbitrarily small positive alpha must not clip discontinuously.
                assert_eq!(cpu, zero, "{look:?}, opacity {opacity}");
            } else {
                assert_ne!(cpu, zero, "actual masked dehaze must still apply");
            }
            check(&format!("tiny masked dehaze {look:?} {opacity}"), &src, &info, &s, &req);
        }
    }
}

#[test]
fn rendered_sources_and_other_scenes() {
    let _gpu = crate::support::lock();
    require_gpu();
    // A display-referred source (JPEG-like: display tone map) and other scenes / sizes / draft.
    let jpeg = SourceInfo::default();
    for (i, (w, h)) in [(3usize, (800usize, 533usize)), (5, (640, 960)), (7, (1200, 800))] {
        let src = scene(i, w, h);
        let mut s = DevelopSettings::default();
        typical(&mut s);
        s.color.vibrance = 25.0;
        check(&format!("scene {i} display-referred"), &src, &jpeg, &s, &RenderRequest::fit(700, 700));
        let draft = RenderRequest { quality: Quality::Draft, ..RenderRequest::fit(500, 500) };
        check(&format!("scene {i} draft"), &src, &SourceInfo { raw: true, ..Default::default() }, &s, &draft);
        check(&format!("scene {i} full size"), &src, &SourceInfo { raw: true, ..Default::default() }, &s, &RenderRequest::fit(w, h));
    }
}

#[test]
fn geometry_variants() {
    let _gpu = crate::support::lock();
    require_gpu();
    let src = scene(2, 900, 600);
    let raw = SourceInfo { raw: true, ..Default::default() };
    use Orientation::*;
    for o in [Normal, Rotate90, Rotate180, Rotate270, FlipH, Transverse, FlipV, Transpose] {
        for (crop, req) in [(false, RenderRequest::fit(900, 900)), (true, RenderRequest::fit(500, 500))] {
            let mut s = DevelopSettings { orientation: o, ..Default::default() };
            if crop {
                s.crop.geometry.rect = Rect::new(0.2, 0.1, 0.9, 0.8);
                s.crop.geometry.angle = -4.0;
                s.crop.flip_v = true;
            }
            check(&format!("{o:?} crop={crop}"), &src, &raw, &s, &req);
        }
    }
}

#[test]
fn embedded_lens_perspective_edges_match() {
    let _gpu = crate::support::lock();
    require_gpu();
    use lightcraft_develop::{EmbeddedLens, EmbeddedVignette, EmbeddedWarp};
    let src = scene(2, 900, 600);
    let raw = SourceInfo { raw: true, ..Default::default() };
    // The unrotated case includes a position only 0.000035 px outside the edge.
    // f32 classification must sample blank canvas, not the photo.
    // Embedded DNG lens corrections (per-plane warp + vignette) with manual CA.
    let lens = EmbeddedLens {
        warp: Some(EmbeddedWarp {
            fisheye: false,
            planes: [[1.0, -0.03, 0.01, 0.0, 0.001, -0.002], [1.0, -0.028, 0.01, 0.0, 0.001, -0.002], [1.0, -0.026, 0.01, 0.0, 0.001, -0.002]],
            center: Point::new(0.52, 0.48),
            radius: 0.6,
        }),
        vignette: Some(EmbeddedVignette { k: [0.4, -0.1, 0.02, 0.0, 0.0], center: Point::new(0.5, 0.5), radius: 0.6 }),
        radial: None,
    };
    let info = SourceInfo { lens: Some(lens), ..raw };
    let mut s = DevelopSettings::default();
    s.optics.lens_profile = true;
    s.optics.ca_red = 30.0;
    s.geometry.horizontal = -15.0;
    check("embedded lens + perspective", &src, &info, &s, &RenderRequest::fit(700, 700));
    s.orientation = Orientation::Rotate270;
    check("embedded lens rotated", &src, &info, &s, &RenderRequest::fit(700, 700));
}

#[test]
fn cached_renders_match_uncached() {
    let _gpu = crate::support::lock();
    require_gpu();
    // Slider drags reuse device-resident stages: the result must equal a fresh render.
    let src = scene(1, 900, 600);
    let info = SourceInfo { raw: true, ..Default::default() };
    let cache = StageCache::default();
    let req = RenderRequest::fit(640, 640);
    let mut s = DevelopSettings::default();
    typical(&mut s);
    for k in 0..4 {
        s.light.exposure = 0.1 * k as f64;
        s.effects.clarity = 10.0 + 5.0 * (k / 2) as f64;
        s.detail.nr_luminance = 20.0 + 10.0 * (k % 2) as f64;
        let warm = lightcraft_gpu::render(&src, &info, &s, &req, Some(&cache)).expect("gpu");
        let fresh = lightcraft_gpu::render(&src, &info, &s, &req, None).expect("gpu");
        assert_eq!(warm.image, fresh.image, "step {k}");
    }
}

#[test]
fn overlays_match() {
    let _gpu = crate::support::lock();
    require_gpu();
    // Diagnostic overlays run on the finished 8-bit image, after either renderer.
    let src = scene(0, 900, 600);
    let raw = SourceInfo { raw: true, ..Default::default() };
    let s = DevelopSettings {
        point_colors: vec![lightcraft_develop::PointColor { lum: 0.6, chroma: 0.05, hue: 300.0, hue_shift: 50.0, range: 90.0, ..Default::default() }],
        ..Default::default()
    };
    let req = RenderRequest { overlay: lightcraft_pipeline::Overlay::PointColorRange(0), ..RenderRequest::fit(640, 640) };
    check("point color range overlay", &src, &raw, &s, &req);
    // Visualize Spots is a binary threshold of a high-pass: a 1-LSB difference near the threshold
    // flips a pixel, so compare the share of differing pixels instead of LSBs.
    let s = DevelopSettings::default();
    for t in [20u8, 50, 90] {
        let req = RenderRequest { overlay: lightcraft_pipeline::Overlay::Spots(t), ..RenderRequest::fit(640, 640) };
        let cpu = render(&src, &raw, &s, &req).image;
        let gpu = lightcraft_gpu::render(&src, &raw, &s, &req, None).expect("gpu").image;
        let differ = cpu.data.iter().zip(&gpu.data).filter(|(a, b)| a != b).count() as f64 / cpu.data.len() as f64;
        let white = cpu.data.iter().filter(|p| p[0] == 255).count() as f64 / cpu.data.len() as f64;
        eprintln!("visualize spots t={t:<3}          white {:.3}%  differing {:.4}%", white * 100.0, differ * 100.0);
        assert!(differ < 0.002, "spots t={t}: {differ}");
    }
    // Mask overlays: the alpha the GPU evaluated (or, for a hidden mask, the CPU's) drawn the same way.
    let mut s = DevelopSettings::default();
    let stroke = BrushStroke { points: vec![Point::new(0.2, 0.3), Point::new(0.6, 0.5)], size: 0.05, ..Default::default() };
    s.masks = vec![
        Mask {
            id: 1,
            components: vec![MaskComponent {
                enabled: true,
                name: None,
                op: MaskOp::Add,
                invert: false,
                shape: MaskShape::Radial { center: Point::new(0.4, 0.6), rx: 0.25, ry: 0.15, angle: 20.0, feather: 60.0, invert: false },
            }],
            ..Default::default()
        },
        Mask {
            id: 2,
            components: vec![MaskComponent {
                enabled: true,
                name: None,
                op: MaskOp::Add,
                invert: false,
                shape: MaskShape::Brush { strokes: vec![stroke] },
            }],
            ..Default::default()
        },
        Mask {
            id: 3,
            visible: false,
            components: vec![MaskComponent {
                enabled: true,
                name: None,
                op: MaskOp::Add,
                invert: false,
                shape: MaskShape::Linear { start: Point::new(0.5, 0.0), end: Point::new(0.5, 0.6) },
            }],
            ..Default::default()
        },
    ];
    s.masks[0].adjust.exposure = 0.5;
    use lightcraft_pipeline::{MaskView, Overlay};
    for (id, view) in
        [(1, MaskView::Color), (2, MaskView::ColorOnBw), (2, MaskView::WhiteOnBlack), (3, MaskView::ImageOnWhite), (1, MaskView::ImageOnBlack)]
    {
        let req = RenderRequest { overlay: Overlay::Mask { id, view, color: [230, 30, 40], opacity: 50 }, ..RenderRequest::fit(640, 640) };
        check(&format!("mask {id} overlay {}", view.name()), &src, &raw, &s, &req);
    }
}

#[test]
fn alt_previews_match() {
    let _gpu = crate::support::lock();
    require_gpu();
    use lightcraft_pipeline::Overlay;
    // Alt-drag previews: clipping and greyscale on the finished image; the sharpening views from
    // each renderer's own sharpening planes (with sharpening on, and off: the preview turns them on).
    let src = scene(0, 900, 600);
    let raw = SourceInfo { raw: true, ..Default::default() };
    let mut s = DevelopSettings::default();
    (s.light.whites, s.light.blacks, s.detail.sharpen_masking) = (80.0, -80.0, 40.0);
    for amount in [50.0, 0.0] {
        s.detail.sharpen_amount = amount;
        for o in [Overlay::ClipHighlights, Overlay::ClipShadows, Overlay::Grayscale, Overlay::SharpenDetail, Overlay::SharpenMask] {
            let req = RenderRequest { overlay: o, ..RenderRequest::fit(640, 640) };
            if matches!(o, Overlay::ClipHighlights | Overlay::ClipShadows) {
                // a binary view: a 1-LSB difference at 0 / 255 flips a channel, so compare shares
                let cpu = render(&src, &raw, &s, &req).image;
                let gpu = lightcraft_gpu::render(&src, &raw, &s, &req, None).expect("gpu").image;
                let differ = cpu.data.iter().zip(&gpu.data).filter(|(a, b)| a != b).count() as f64 / cpu.data.len() as f64;
                assert!(differ < 0.002, "{o:?} sharpen {amount}: {differ}");
            } else if o == Overlay::Grayscale {
                check(&format!("{o:?} preview"), &src, &raw, &s, &req);
            } else {
                // the sharpening views amplify the planes (the mask through a steep smoothstep):
                // allow a few larger differences where the planes differ slightly
                let cpu = render(&src, &raw, &s, &req).image;
                let gpu = lightcraft_gpu::render(&src, &raw, &s, &req, None).expect("gpu").image;
                let (mean, max, _) = diff(&cpu, &gpu);
                let far = cpu.data.iter().zip(&gpu.data).filter(|(a, b)| a[0].abs_diff(b[0]) > 8).count() as f64 / cpu.data.len() as f64;
                eprintln!("{o:?} sharpen {amount:<4}  mean {mean:.4}  max {max}  >8: {:.4}%", far * 100.0);
                assert!(mean < 1.0 && far < 0.005, "{o:?} sharpen {amount}: mean {mean:.4}, >8 LSB {far}");
            }
        }
    }
}

#[test]
fn red_eye_matches() {
    let _gpu = crate::support::lock();
    require_gpu();
    // A face-like patch with a red pupil (left) and a glowing pet pupil (right).
    let src = Arc::new(RgbFrame::from_fn(800, 400, |x, y| {
        let d = |cx: f32, cy: f32| ((x as f32 + 0.5 - cx).powi(2) + (y as f32 + 0.5 - cy).powi(2)).sqrt();
        if d(250.0, 200.0) < 20.0 {
            [0.55, 0.05, 0.04]
        } else if d(560.0, 190.0) < 24.0 {
            [0.5, 0.7, 0.3]
        } else if d(250.0, 200.0) < 40.0 || d(560.0, 190.0) < 45.0 {
            [0.12, 0.1, 0.08]
        } else {
            [0.45, 0.3, 0.22]
        }
    }));
    let info = SourceInfo::default();
    let eyes = vec![
        lightcraft_develop::RedEye { center: Point::new(0.31, 0.5), rx: 0.06, ry: 0.05, darken: 70.0, ..Default::default() },
        lightcraft_develop::RedEye {
            center: Point::new(0.7, 0.48),
            rx: 0.06,
            ry: 0.06,
            pupil_size: 60.0,
            pet: true,
            catchlight: Some(Point::new(-0.35, -0.35)),
            ..Default::default()
        },
    ];
    let s = DevelopSettings { red_eye: eyes.clone(), ..Default::default() };
    check("red + pet eye", &src, &info, &s, &RenderRequest::fit(800, 800));
    let g = lightcraft_gpu::render(&src, &info, &s, &RenderRequest::fit(800, 800), None).expect("gpu").image;
    let (red, pet) = (g.data[200 * 800 + 250], g.data[190 * 800 + 560]);
    assert!(red[0] < 80 && red[0].abs_diff(red[1]) < 10, "red pupil fixed on the GPU: {red:?}");
    assert!(pet[1] < 80 && pet[0].abs_diff(pet[1]) < 5, "pet pupil darkened on the GPU: {pet:?}");
    check("red + pet eye (small)", &src, &info, &s, &RenderRequest::fit(300, 300));
    // with a spot the scene-linear stage runs on the CPU (eyes included)
    let s = DevelopSettings {
        red_eye: eyes,
        spots: vec![Spot { points: vec![Point::new(0.1, 0.2)], size: 0.02, source_offset: Some(Point::new(0.05, 0.0)), ..Default::default() }],
        ..Default::default()
    };
    check("red eye + spot (cpu stage)", &src, &info, &s, &RenderRequest::fit(600, 600));
}

fn saturated(s: &mut DevelopSettings) {
    typical(s);
    s.color.saturation = 70.0;
    s.color.vibrance = 40.0;
    s.curve.highlights = 30.0;
    s.curve.shadows = -20.0;
    s.grain.amount = 30.0;
}

#[test]
fn output_spaces_match() {
    let _gpu = crate::support::lock();
    require_gpu();
    // Export colour spaces: matrix to the target primaries, gamut mapping into the target gamut and
    // its encoding curve, on both renderers. Saturated edits push colours to the gamut edges.
    use lightcraft_pipeline::OutputSpace;
    let src = scene(0, 900, 600);
    let raw = SourceInfo { raw: true, ..Default::default() };
    for space in OutputSpace::ALL {
        for (name, edit) in [("typical", typical as Edit), ("saturated + curves + grain", saturated as Edit)] {
            let mut s = DevelopSettings::default();
            edit(&mut s);
            let req = RenderRequest { space, ..RenderRequest::fit(640, 640) };
            check(&format!("{space:?} {name}"), &src, &raw, &s, &req);
        }
    }
}

/// The scene knee past the Rec. 2020 edge and each output space's knee, on colours from inside the
/// output gamut out to well past the working gamut.
#[test]
fn gamut_knees_match_in_every_output_space() {
    let _gpu = crate::support::lock();
    require_gpu();
    use lightcraft_pipeline::OutputSpace;
    let src = Arc::new(RgbFrame::from_fn(256, 96, |x, y| {
        let k = x as f32 / 255.0 * 0.7;
        let c = match y / 16 {
            0 => [0.3 + k, 0.3, 0.3 - k],
            1 => [0.3 - k, 0.3 + k, 0.3],
            2 => [0.3, 0.3 - k, 0.3 + k],
            3 => [0.63, 0.07, 0.02 - 0.05 * k],
            4 => [0.04, 0.01 - 0.05 * k, 0.9],
            _ => [0.05 - 0.1 * k, 0.6, 0.12],
        };
        c.map(|v| v * 0.8)
    }));
    let raw = SourceInfo { raw: true, ..Default::default() };
    for space in OutputSpace::ALL {
        let req = RenderRequest { space, ..RenderRequest::fit(256, 96) };
        check(&format!("gamut knees {space:?}"), &src, &raw, &DevelopSettings::default(), &req);
        let mut s = DevelopSettings::default();
        saturated(&mut s);
        check(&format!("gamut knees saturated {space:?}"), &src, &raw, &s, &req);
    }
}

/// The hue-preserving knees (`lightcraft_pipeline::gamut`, `gamut_*` in WGSL) and the colour
/// mixer's hue hold, on constant OkLab hue and lightness sweeps from neutral to far past Rec. 2020.
#[test]
fn hue_preserving_knees_and_mixer_hue_hold_match() {
    let _gpu = crate::support::lock();
    require_gpu();
    use lightcraft_pipeline::OutputSpace;
    let (w, h) = (240, 144);
    let src = Arc::new(RgbFrame::from_fn(w, h, |x, y| {
        let hue = (y / 4) as f32 * std::f32::consts::TAU / 36.0;
        let l = [0.35, 0.55, 0.7, 0.85][y % 4];
        let c = x as f32 / (w - 1) as f32 * 0.45;
        li_color::perceptual::oklab_to_2020([l, c * hue.cos(), c * hue.sin()])
    }));
    let mut mixer = DevelopSettings::default();
    for band in [&mut mixer.mixer.red, &mut mixer.mixer.yellow, &mut mixer.mixer.aqua, &mut mixer.mixer.blue, &mut mixer.mixer.magenta] {
        band.sat = 80.0;
        band.lum = -60.0;
    }
    mixer.mixer.orange.hue = 40.0;
    for (kind, info) in [("raw", SourceInfo { raw: true, ..Default::default() }), ("rendered", SourceInfo::default())] {
        for space in OutputSpace::ALL {
            let req = RenderRequest { space, ..RenderRequest::fit(w, h) };
            check(&format!("hue knees {kind} {space:?}"), &src, &info, &DevelopSettings::default(), &req);
            check(&format!("hue knees mixer {kind} {space:?}"), &src, &info, &mixer, &req);
        }
    }
}

/// All combinations use the common uploaded tone tables and the per-channel hue kernel.
#[test]
fn colour_tone_looks_bases_hue_and_rolloff() {
    let _gpu = crate::support::lock();
    require_gpu();
    use lightcraft_develop::{Look, ToneBase};
    let src = Arc::new(RgbFrame::from_fn(192, 96, |x, y| {
        let gain = 2f32.powf(-10.0 + 16.0 * x as f32 / 191.0);
        let c = match y / 16 {
            0 => [1.0, 1.0, 1.0],
            1 => [1.0, 0.35, 0.08],
            2 => [0.12, 0.9, 0.2],
            3 => [0.1, 0.15, 1.0],
            4 => [-0.1, 0.4, 0.8],
            _ => [0.95, 0.2, 0.7],
        };
        c.map(|v| v * gain)
    }));
    let camera = lightcraft_pipeline::basecurves::camera("NIKON CORPORATION", "NIKON D750").unwrap();
    let info = SourceInfo { raw: true, look_curve: Some(camera), ..Default::default() };
    for look in Look::ALL {
        for base in ToneBase::ALL {
            for hue in [0.0, 75.0, 100.0] {
                let mut s = DevelopSettings { look, ..Default::default() };
                s.look_options.base = base;
                s.look_options.hue_preservation = hue;
                check(&format!("{look:?}/{base:?}/hue {hue}"), &src, &info, &s, &RenderRequest::fit(192, 96));
                s.light.whites = 100.0;
                s.light.blacks = -100.0;
                s.light.contrast = 70.0;
                check(&format!("{look:?}/{base:?}/extremes {hue}"), &src, &info, &s, &RenderRequest::fit(192, 96));
            }
        }
    }
    let chroma = camera.with_chroma([1.4, 1.3, 1.1, 1.0, 0.7, 0.4, 0.25, 0.2]).unwrap();
    check(
        "camera fitted chroma",
        &src,
        &SourceInfo { look_curve: Some(chroma), ..info },
        &DevelopSettings { look: Look::Camera, ..Default::default() },
        &RenderRequest::fit(192, 96),
    );
}

#[test]
fn working_curves_gamut_and_dither() {
    let _gpu = crate::support::lock();
    require_gpu();
    use lightcraft_develop::CurveMode;
    use lightcraft_pipeline::OutputSpace;
    let src = Arc::new(RgbFrame::from_fn(256, 64, |x, y| {
        let v = x as f32 / 255.0;
        match y / 16 {
            0 => [v; 3],
            1 => [v, 0.08 * v, 0.35 * v],
            2 => [0.05 * v, v, 0.2 * v],
            _ => [0.08 * v, 0.12 * v, v],
        }
    }));
    for raw in [false, true] {
        for mode in [CurveMode::Luminance, CurveMode::Rgb] {
            for refine in [0.0, 50.0, 100.0] {
                let mut s = DevelopSettings::default();
                s.curve.mode = mode;
                s.curve.refine_saturation = refine;
                s.curve.master = vec![Point::new(0., 0.), Point::new(0.3, 0.48), Point::new(0.75, 0.86), Point::new(1., 1.)];
                s.curve.red = vec![Point::new(0., 0.), Point::new(0.5, 0.57), Point::new(1., 1.)];
                s.curve.blue = vec![Point::new(0., 0.02), Point::new(0.5, 0.47), Point::new(1., 1.)];
                s.curve.highlights = -40.;
                s.curve.shadows = 35.;
                let info = SourceInfo { raw, ..Default::default() };
                for space in [OutputSpace::Srgb, OutputSpace::DisplayP3, OutputSpace::Rec2020] {
                    let req = RenderRequest { space, ..RenderRequest::fit(256, 64) };
                    check(&format!("curve {mode:?} refine {refine} raw {raw} {space:?}"), &src, &info, &s, &req);
                }
            }
        }
    }
    check("dither shallow ramp", &src, &SourceInfo::default(), &DevelopSettings::default(), &RenderRequest::fit(256, 64));
    let cpu = render(&src, &SourceInfo::default(), &DevelopSettings::default(), &RenderRequest::fit(256, 64)).image;
    let a = lightcraft_gpu::render(&src, &SourceInfo::default(), &DevelopSettings::default(), &RenderRequest::fit(256, 64), None).unwrap().image;
    let b = lightcraft_gpu::render(&src, &SourceInfo::default(), &DevelopSettings::default(), &RenderRequest::fit(256, 64), None).unwrap().image;
    assert_eq!(a.data, b.data, "deterministic position dither");
    assert_eq!(a.get(0, 0), cpu.get(0, 0));
}

#[test]
fn primary_scene_stages_clip_clarity_colour_skin_and_layers() {
    let _gpu = crate::support::lock();
    require_gpu();
    let src = Arc::new(RgbFrame::from_fn(193, 127, |x, y| {
        let l = if x < 90 { 0.018 } else { 3. };
        [l * (1. + 0.08 * (y as f32 * 0.13).sin()), l * 0.65, l * 0.38]
    }));
    let info = SourceInfo {
        raw: true,
        raw_clip_level: Some(0.99),
        clip_confidence: Some(Arc::new(lightcraft_pipeline::ClipConfidence {
            width: 193,
            height: 127,
            data: (0..193 * 127).map(|i| if i % 193 > 180 { 1. } else { 0. }).collect(),
        })),
        ..Default::default()
    };
    let mut s = DevelopSettings::default();
    for value in [-100., -50., 50., 100.] {
        s.light.highlights = value;
        s.light.shadows = -value;
        for edge in [193, 97] {
            check("primary tone/clipping", &src, &info, &s, &RenderRequest::fit(edge, edge));
        }
    }
    s.light = Default::default();
    s.effects.clarity = 60.;
    s.effects.texture = 80.;
    s.effects.structure = 80.;
    for mode in [lightcraft_develop::ClarityMode::Natural, lightcraft_develop::ClarityMode::Punch, lightcraft_develop::ClarityMode::Neutral] {
        s.effects.clarity_mode = mode;
        check("clarity modes/texture/structure", &src, &info, &s, &RenderRequest::fit(193, 127));
    }
    s.effects = Default::default();
    s.color.vibrance = 70.;
    s.color.saturation = 40.;
    s.mixer.orange.hue = 30.;
    s.mixer.blue.sat = -60.;
    s.grading.shadows = Wheel { hue: 210., sat: 30., lum: 15. };
    check("UCS grading/equalizer", &src, &info, &s, &RenderRequest::fit(193, 127));
    s = DevelopSettings::default();
    s.skin_tone.reference = lightcraft_pipeline::skin_reference_sample(&src, &info, &s, &RenderRequest::fit(193, 127), Point::new(0.2, 0.5));
    s.skin_tone.uniformity = 80.;
    s.skin_tone.lightness = 25.;
    check("UCS skin uniformity", &src, &info, &s, &RenderRequest::fit(193, 127));
    s.masks.push(Mask {
        components: vec![MaskComponent {
            enabled: true,
            name: None,
            op: MaskOp::Add,
            invert: false,
            shape: MaskShape::Linear { start: Point::new(0., 0.), end: Point::new(1., 0.) },
        }],
        tools: lightcraft_develop::LayerTools {
            skin_tone: Some(s.skin_tone),
            effects: Some(lightcraft_develop::Effects { clarity: 30., structure: 70., ..Default::default() }),
            ..Default::default()
        },
        ..Default::default()
    });
    check("primary layer tools", &src, &info, &s, &RenderRequest::fit(193, 127));
    let cache = StageCache::default();
    for value in [10., 70., -40., 10.] {
        s.light.highlights = value;
        let cached = lightcraft_gpu::render(&src, &info, &s, &RenderRequest::fit(193, 127), Some(&cache)).unwrap();
        let fresh = lightcraft_gpu::render(&src, &info, &s, &RenderRequest::fit(193, 127), None).unwrap();
        assert_eq!(cached.image, fresh.image);
    }
}

#[test]
fn clarity_on_textured_grey_matches_across_tones() {
    let _gpu = crate::support::lock();
    require_gpu();
    let (w, h) = (640, 360);
    let src = Arc::new(RgbFrame::from_fn(w, h, |x, y| {
        let e = -3.0 + 6.0 * y as f32 / h as f32 + 0.15 * (x as f32 / 7.0).sin() * (y as f32 / 5.0).cos();
        [0.18 * e.exp2(); 3]
    }));
    for clarity in [100.0, -60.0] {
        let mut s = DevelopSettings::default();
        s.effects.clarity = clarity;
        check(&format!("clarity {clarity} textured grey"), &src, &SourceInfo { raw: true, ..Default::default() }, &s, &RenderRequest::fit(w, h));
    }
}

#[test]
fn dehaze_beside_a_window_matches() {
    let _gpu = crate::support::lock();
    require_gpu();
    let (w, h) = (480, 160);
    let src = Arc::new(RgbFrame::from_fn(w, h, |x, y| {
        let v = if x < w / 2 { 0.015 * (1.0 + 0.2 * (y as f32 / 9.0).sin()) } else { 0.9 };
        [v, v * 0.95, v * 1.05]
    }));
    for dehaze in [25.0, 60.0, 100.0] {
        let mut s = DevelopSettings::default();
        s.effects.dehaze = dehaze;
        check(&format!("dehaze {dehaze} window edge"), &src, &SourceInfo { raw: true, ..Default::default() }, &s, &RenderRequest::fit(w, h));
    }
}

/// Exact black has no OkLab hue: colour ops must treat it as hue 0, as the CPU does, on every
/// backend (WGSL leaves atan2(0, 0) undefined).
#[test]
fn exact_black_through_colour_ops_matches() {
    let _gpu = crate::support::lock();
    require_gpu();
    let (w, h) = (320, 200);
    let src =
        Arc::new(RgbFrame::from_fn(
            w,
            h,
            |x, y| if x < 96 { [0.0; 3] } else { [0.02 + 0.6 * x as f32 / w as f32, 0.1 + 0.2 * y as f32 / h as f32, 0.08] },
        ));
    let info = SourceInfo { raw: true, ..Default::default() };
    let lift = |s: &mut DevelopSettings| {
        s.curve.master = vec![Point::new(0.0, 0.06), Point::new(1.0, 1.0)];
        s.grain.amount = 20.0;
    };
    let mut point = DevelopSettings::default();
    lift(&mut point);
    point.point_colors = vec![lightcraft_develop::PointColor {
        lum: 0.4,
        chroma: 0.05,
        hue: 30.0,
        hue_shift: 20.0,
        sat_shift: -30.0,
        range: 100.0,
        ..Default::default()
    }];
    let mut masked = DevelopSettings::default();
    lift(&mut masked);
    masked.masks = vec![Mask {
        components: vec![MaskComponent {
            enabled: true,
            name: None,
            op: MaskOp::Add,
            invert: false,
            shape: MaskShape::Linear { start: Point::new(0.0, 0.0), end: Point::new(1.0, 0.0) },
        }],
        adjust: lightcraft_develop::LocalAdjustments { saturation: -30.0, hue: 20.0, ..Default::default() },
        ..Default::default()
    }];
    for (name, s) in [("black + point color", &point), ("black + masked hue/saturation", &masked)] {
        check(name, &src, &info, s, &RenderRequest::fit(w, h));
        let req = RenderRequest { depth: lightcraft_pipeline::OutputDepth::F32Linear, ..RenderRequest::fit(w, h) };
        let deep = lightcraft_gpu::render(&src, &info, s, &req, None).expect("float GPU render").deep.expect("float output");
        let lightcraft_pipeline::DeepSamples::F32(v) = deep.samples else { panic!("float samples") };
        assert!(v.iter().all(|v| v.is_finite()), "{name}: non-finite float output");
    }
}

#[test]
fn eigf_tone_equalizer_matches_including_mask_preview() {
    let _gpu = crate::support::lock();
    require_gpu();
    let src = Arc::new(RgbFrame::from_fn(129, 91, |x, y| {
        let v = 0.002 * 1.045f32.powi(x as i32) * (1. + 0.05 * (y as f32 * 0.4).sin());
        [v, v * 0.7, v * 0.5]
    }));
    let info = SourceInfo::default();
    let mut s = DevelopSettings::default();
    s.tone_eq.enabled = true;
    s.tone_eq.ev4 = 0.7;
    s.tone_eq.mask_contrast = 0.3;
    s.light.exposure = 0.4;
    let req = RenderRequest::fit(129, 91);
    assert!(!lightcraft_pipeline::tools_need_cpu(&s, &req));
    check("native tone equalizer", &src, &info, &s, &req);
    let mut req = RenderRequest::fit(73, 73);
    req.overlay = lightcraft_pipeline::Overlay::ToneEqMask;
    assert!(!lightcraft_pipeline::tools_need_cpu(&s, &req));
    check("native tone equalizer mask overlay", &src, &info, &s, &req);
}

#[test]
fn highlights_shadows_match_cpu_cold_and_cached() {
    let _gpu = crate::support::lock();
    require_gpu();
    let src = Arc::new(RgbFrame::from_fn(127, 93, |x, y| {
        let v = if x < 63 { 0.025 } else { 3. };
        [v * (1. + 0.03 * (y as f32).sin()), v * 0.7, v * 0.4]
    }));
    let info = SourceInfo::default();
    let mut s = DevelopSettings::default();
    s.light.highlights = -100.;
    s.light.shadows = 70.;
    let req = RenderRequest::fit(87, 87);
    let cache = StageCache::default();
    let a = lightcraft_pipeline::render(&src, &info, &s, &req).image;
    for pass in ["cold", "cached"] {
        let b = lightcraft_gpu::render(&src, &info, &s, &req, Some(&cache)).unwrap().image;
        let mut sum = 0u64;
        let mut max = 0u8;
        for (a, b) in a.data.iter().zip(&b.data) {
            for c in 0..3 {
                let d = a[c].abs_diff(b[c]);
                sum += d as u64;
                max = max.max(d);
            }
        }
        let mean = sum as f64 / (a.len() * 3) as f64;
        assert!(mean < 0.5 && max <= 3, "{pass}: mean {mean} max {max}");
    }
}

/// Deep exports use exact transfer curves and 16-bit rounding, not the 8-bit preview LUT.
#[test]
fn deep_output_matches_cpu() {
    let _gpu = crate::support::lock();
    require_gpu();
    eprintln!("adapter: {:?}", lightcraft_gpu::adapter_name());
    let src = scene(3, 320, 240);
    let info = SourceInfo { raw: true, ..Default::default() };
    for space in lightcraft_pipeline::OutputSpace::ALL {
        for edited in [false, true] {
            let mut s = DevelopSettings::default();
            if edited {
                typical(&mut s);
            }
            let req = RenderRequest { space, depth: lightcraft_pipeline::OutputDepth::U16, ..RenderRequest::fit(320, 240) };
            let cache = StageCache::default();
            let preview_req = RenderRequest { depth: lightcraft_pipeline::OutputDepth::U8, ..req.clone() };
            // A preview's native NR must not become the deep render's precise NR cache entry.
            lightcraft_gpu::render(&src, &info, &s, &preview_req, Some(&cache)).expect("cached preview");
            let cpu = render(&src, &info, &s, &req);
            let gpu = lightcraft_gpu::render(&src, &info, &s, &req, Some(&cache)).expect("16-bit GPU render");
            let cpu = cpu.deep.expect("CPU deep");
            let gpu = gpu.deep.expect("GPU deep");
            assert_eq!((gpu.width, gpu.height, gpu.space), (cpu.width, cpu.height, cpu.space));
            let (lightcraft_pipeline::DeepSamples::U16(a), lightcraft_pipeline::DeepSamples::U16(b)) = (cpu.samples, gpu.samples) else {
                panic!("16-bit samples")
            };
            assert_eq!(a.len(), b.len());
            let max = a.iter().zip(&b).map(|(p, q)| p.abs_diff(*q)).max().unwrap();
            let mean = a.iter().zip(&b).map(|(p, q)| p.abs_diff(*q) as f64).sum::<f64>() / a.len() as f64;
            eprintln!("{space:?}, edited {edited}: mean {mean:.4}, max {max} U16 LSB");
            assert!(max <= 3 && mean < 0.5, "{space:?}: mean {mean:.4}, max {max} U16 LSB");
        }
    }
}

#[test]
fn parametric_regions_and_all_curve_channels_match_cpu() {
    let _gpu = crate::support::lock();
    require_gpu();
    eprintln!("adapter: {}", lightcraft_gpu::adapter_name().expect("available GPU has an adapter name"));
    let src = scene(2, 160, 96);
    for raw in [false, true] {
        for mode in [lightcraft_develop::CurveMode::Rgb, lightcraft_develop::CurveMode::Luminance] {
            let mut settings = DevelopSettings::default();
            settings.curve.mode = mode;
            settings.curve.shadows = 25.0;
            settings.curve.darks = -30.0;
            settings.curve.lights = 40.0;
            settings.curve.highlights = -20.0;
            settings.curve.master = vec![Point::new(0.0, 0.02), Point::new(0.5, 0.6), Point::new(1.0, 0.98)];
            settings.curve.red = vec![Point::new(0.0, 0.0), Point::new(0.5, 0.55), Point::new(1.0, 1.0)];
            settings.curve.green = vec![Point::new(0.0, 0.03), Point::new(0.5, 0.47), Point::new(1.0, 1.0)];
            settings.curve.blue = vec![Point::new(0.0, 0.01), Point::new(0.5, 0.53), Point::new(1.0, 0.99)];
            check(
                &format!("all curves {mode:?} raw={raw}"),
                &src,
                &SourceInfo { raw, ..Default::default() },
                &settings,
                &RenderRequest::fit(160, 96),
            );
        }
    }
}
