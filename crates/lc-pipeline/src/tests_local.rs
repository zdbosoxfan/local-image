//! Pixel tests of the local (mask) Noise, Moiré and Defringe sliders.

use li_raster::{RgbFrame, Rgba8};
use lightcraft_develop::{DevelopSettings, LocalAdjustments, Mask, MaskComponent, MaskOp, MaskShape};
use lightcraft_geom::Point;

use crate::{RenderRequest, SourceInfo, render};

const W: usize = 240;
const H: usize = 120;

/// A deterministic hash in −1..1.
fn noise(x: usize, y: usize, k: u32) -> f32 {
    let mut v = (x as u32).wrapping_mul(0x8da6_b343) ^ (y as u32).wrapping_mul(0xd816_3841) ^ k.wrapping_mul(0xcb1a_b31f);
    v ^= v >> 13;
    v = v.wrapping_mul(0x5bd1_e995);
    v ^= v >> 15;
    (v & 0xffff) as f32 / 32768.0 - 1.0
}

/// Settings with one mask covering the left half (x < 0.45), with `adjust`.
fn left_mask(adjust: LocalAdjustments) -> DevelopSettings {
    let shape = MaskShape::Linear { start: Point::new(0.45, 0.5), end: Point::new(0.46, 0.5) };
    let mut s = DevelopSettings::default();
    s.masks.push(Mask {
        id: 1,
        components: vec![MaskComponent { enabled: true, name: None, op: MaskOp::Add, invert: false, shape }],
        adjust,
        ..Default::default()
    });
    s
}

fn shot(src: &RgbFrame, s: &DevelopSettings) -> Rgba8 {
    render(src, &SourceInfo::default(), s, &RenderRequest::fit(W, H)).image
}

/// Standard deviation of `f(pixel)` over columns `x0..x1` (rows 4..H-4).
fn spread(img: &Rgba8, x0: usize, x1: usize, f: impl Fn([u8; 4]) -> f32) -> f32 {
    let v: Vec<f32> = (4..H - 4).flat_map(|y| (x0..x1).map(move |x| (x, y))).map(|(x, y)| f(img.data[y * W + x])).collect();
    let m = v.iter().sum::<f32>() / v.len() as f32;
    (v.iter().map(|a| (a - m).powi(2)).sum::<f32>() / v.len() as f32).sqrt()
}

fn luma(p: [u8; 4]) -> f32 {
    0.2126 * p[0] as f32 + 0.7152 * p[1] as f32 + 0.0722 * p[2] as f32
}

fn chroma(p: [u8; 4]) -> f32 {
    p[0] as f32 - p[2] as f32
}

#[test]
fn local_noise_smooths_luminance_noise_inside_the_mask() {
    let src = RgbFrame::from_fn(W, H, |x, y| [0.18 * (1.0 + 0.12 * noise(x, y, 1)); 3]);
    let plain = shot(&src, &DevelopSettings::default());
    let base = spread(&plain, 10, 90, luma);
    let on = shot(&src, &left_mask(LocalAdjustments { noise: 100.0, ..Default::default() }));
    let off = shot(&src, &left_mask(LocalAdjustments { noise: -100.0, ..Default::default() }));
    let (smoothed, boosted) = (spread(&on, 10, 90, luma), spread(&off, 10, 90, luma));
    assert!(smoothed < 0.6 * base, "noise +100: {smoothed} vs {base}");
    assert!(boosted > 1.2 * base, "noise −100: {boosted} vs {base}");
    // outside the mask nothing changes
    assert_eq!(spread(&on, 150, 230, luma), spread(&plain, 150, 230, luma));
    // the mean brightness is kept
    let mean = |img: &Rgba8| (4..H - 4).flat_map(|y| (10..90).map(move |x| luma(img.data[y * W + x]))).sum::<f32>() / (80 * (H - 8)) as f32;
    assert!((mean(&on) - mean(&plain)).abs() < 2.0);
}

#[test]
fn local_moire_removes_colour_speckle_inside_the_mask() {
    let src = RgbFrame::from_fn(W, H, |x, y| {
        let n = 0.25 * noise(x, y, 2);
        [0.18 * (1.0 + n), 0.18, 0.18 * (1.0 - n)]
    });
    let plain = shot(&src, &DevelopSettings::default());
    let base = spread(&plain, 10, 90, chroma);
    let on = shot(&src, &left_mask(LocalAdjustments { moire: 100.0, ..Default::default() }));
    let reduced = spread(&on, 10, 90, chroma);
    assert!(reduced < 0.4 * base, "moiré +100: {reduced} vs {base}");
    assert_eq!(spread(&on, 150, 230, chroma), spread(&plain, 150, 230, chroma));
    // luminance is kept
    assert!((spread(&on, 10, 90, luma) - spread(&plain, 10, 90, luma)).abs() < 1.0);
    // positive Noise also calms colour noise (less than Moiré)
    let n = spread(&shot(&src, &left_mask(LocalAdjustments { noise: 100.0, ..Default::default() })), 10, 90, chroma);
    assert!(n < 0.8 * base && n > reduced, "{n}");
}

#[test]
fn local_defringe_desaturates_purple_edges_only() {
    // dark | bright edge at x = 40 (inside the mask) and x = 200 (outside), each with a purple
    // fringe column; a flat purple patch (no edge) at x 60..80
    let src = RgbFrame::from_fn(W, H, |x, _| {
        let fringe = x == 39 || x == 40 || x == 199 || x == 200;
        if fringe {
            [0.25, 0.04, 0.3]
        } else if (60..80).contains(&x) {
            [0.2, 0.08, 0.22]
        } else if (40..120).contains(&x) || x >= 200 {
            [0.7; 3]
        } else {
            [0.02; 3]
        }
    });
    let s = left_mask(LocalAdjustments { defringe: 100.0, ..Default::default() });
    let (plain, on) = (shot(&src, &DevelopSettings::default()), shot(&src, &s));
    let sat = |p: [u8; 4]| p[0].max(p[2]) as f32 - p[1] as f32;
    let at = |img: &Rgba8, x: usize| img.data[60 * W + x];
    assert!(sat(at(&plain, 40)) > 40.0, "a purple fringe to start with: {:?}", at(&plain, 40));
    assert!(sat(at(&on, 40)) < 0.5 * sat(at(&plain, 40)), "fringe in the mask: {:?} vs {:?}", at(&on, 40), at(&plain, 40));
    assert_eq!(at(&on, 200), at(&plain, 200), "outside the mask");
    let flat = |img: &Rgba8| sat(at(img, 70));
    assert!((flat(&on) - flat(&plain)).abs() <= 2.0, "flat purple kept: {} vs {}", flat(&on), flat(&plain));
}

/// The source stage's order: AI patches, then NR through the camera's noise model, then the
/// camera's look. A render matches one of a source put through those steps by hand.
#[test]
fn ai_patches_then_camera_nr_then_the_camera_look() {
    use lightcraft_develop::{AiPatch, Spot, SpotMode};
    use std::sync::Arc;
    let tinted = |x: usize, y: usize, k: u32| {
        let n = [0, 1, 2].map(|c| 0.02 * noise(x, y, k + c));
        [0.08 + n[0], 0.16 + n[1], 0.24 + n[2]]
    };
    let src = RgbFrame::from_fn(W, H, |x, y| tinted(x, y, 0));
    // a noisy 60 px square at x 60..120, y 30..90
    let key = "tests-local-source-stage";
    let data = (0..60 * 60).map(|i| tinted(i % 60, i / 60, 3)).map(|[r, g, b]| [r, g, b, 1.0]).collect();
    crate::patches::insert(key, Arc::new(crate::patches::PatchPixels { width: 60, height: 60, data }));
    let patch = AiPatch {
        orientation: Default::default(),
        key: key.into(),
        source: String::new(),
        rect: [0.25, 0.25, 0.5, 0.75],
        engine: "test".into(),
        seed: 1,
        geometry: String::new(),
    };
    let mut s = DevelopSettings {
        spots: vec![Spot { mode: SpotMode::Ai, points: vec![Point::new(0.375, 0.5)], patch: Some(patch), ..Default::default() }],
        ..Default::default()
    };
    s.detail.nr_luminance = 60.0;
    s.detail.nr_color = 60.0;
    let look = li_color::profile::HsvTable {
        hue_divisions: 1,
        sat_divisions: 2,
        val_divisions: 1,
        data: vec![[0.0, 1.0, 1.0], [20.0, 1.5, 1.0]],
        srgb_value: false,
    };
    let info = SourceInfo {
        camera_noise: Some(crate::detail::nr::NoiseCalibration {
            a: [2e-3; 3],
            b: [1e-5; 3],
            camera_to_working: [[1.5, 0.1, -0.2], [-0.1, 0.9, 0.2], [0.0, -0.2, 1.3]],
        }),
        source_hue_sat: Some(Arc::new(look)),
        ..SourceInfo::default()
    };
    let req = RenderRequest::fit(W, H);
    let got = render(&src, &info, &s, &req).image;
    let plan = crate::plan(&src, &info, &s, &req);
    let mut by_hand = src.clone();
    crate::patches::apply_spots(&mut by_hand, &s.spots, &plan.frame);
    crate::denoise_sampled(&mut by_hand, &plan.frame, &s, plan.src_long, plan.px_per_long, &info);
    crate::local::source_look(&mut by_hand, &info);
    let want = render(&by_hand, &SourceInfo::default(), &DevelopSettings::default(), &req).image;
    crate::patches::forget(key);
    let in_patch = |i: usize| (60..120).contains(&(i % W)) && (30..90).contains(&(i / W));
    let worst = |inside: bool| {
        let pairs = got.data.iter().zip(&want.data).enumerate().filter(|(i, _)| in_patch(*i) == inside);
        pairs.flat_map(|(_, (p, q))| (0..3).map(move |c| p[c].abs_diff(q[c]))).max().unwrap()
    };
    assert!(worst(true) <= 1, "the AI patch is denoised and given the look like the rest: off by {}", worst(true));
    assert!(worst(false) <= 1, "NR runs before the camera look: off by {}", worst(false));
}
