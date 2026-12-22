use li_raster::RgbFrame;
use lightcraft_develop::{DevelopSettings, controls};

use crate::{RenderRequest, SourceInfo, render};

fn mean_luma(img: &li_raster::Rgba8) -> f32 {
    img.data.iter().map(|p| 0.2126 * p[0] as f32 + 0.7152 * p[1] as f32 + 0.0722 * p[2] as f32).sum::<f32>() / img.len() as f32
}

fn scene() -> RgbFrame {
    lightcraft_scenes::demo_library()[0].render(240, 160)
}

#[test]
fn default_render_is_sane() {
    let r = render(&scene(), &SourceInfo::default(), &DevelopSettings::default(), &RenderRequest::fit(240, 240));
    assert_eq!((r.image.width, r.image.height), (240, 160));
    let m = mean_luma(&r.image);
    assert!((40.0..220.0).contains(&m), "{m}");
    assert!(r.histogram.total > 0);
}

#[test]
fn grey_ramp_stays_neutral() {
    let src = RgbFrame::from_fn(64, 8, |x, _| [0.002 * 1.12f32.powi(x as i32); 3]);
    let r = render(&src, &SourceInfo::default(), &DevelopSettings::default(), &RenderRequest::fit(64, 8));
    for p in &r.image.data {
        assert!((p[0] as i32 - p[1] as i32).abs() <= 1 && (p[1] as i32 - p[2] as i32).abs() <= 1, "{p:?}");
    }
}

#[test]
fn every_slider_at_its_limits_renders() {
    let src = scene();
    let base = render(&src, &SourceInfo::default(), &DevelopSettings::default(), &RenderRequest::fit(96, 96)).image;
    // The 240 × 160 scene fitted to a 96 px box.
    assert_eq!((base.width, base.height), (96, 64));
    for c in controls::CONTROLS {
        for v in [c.min, c.max] {
            let mut s = DevelopSettings::default();
            controls::set(&mut s, c.id, v);
            let img = render(&src, &SourceInfo::default(), &s, &RenderRequest::fit(96, 96)).image;
            assert_eq!(img.data.len(), img.width * img.height, "{} = {v}", c.id);
            // Geometry and lens corrections may move the crop, which changes the aspect, but the
            // long edge still fills the square box; no other control changes the frame.
            if matches!(c.section, controls::Section::Geometry | controls::Section::Optics | controls::Section::LensDb) {
                assert_eq!(img.width.max(img.height), 96, "{} = {v}", c.id);
            } else {
                assert_eq!((img.width, img.height), (base.width, base.height), "{} = {v}", c.id);
            }
        }
    }
}

#[test]
fn exposure_is_monotone() {
    let src = scene();
    let mut prev = -1.0;
    for ev in [-3.0, -1.5, 0.0, 1.0, 2.5] {
        let mut s = DevelopSettings::default();
        s.light.exposure = ev;
        let m = mean_luma(&render(&src, &SourceInfo::default(), &s, &RenderRequest::fit(96, 96)).image);
        assert!(m > prev, "{ev}: {m} <= {prev}");
        prev = m;
    }
}

#[test]
fn directional_sliders() {
    let src = scene();
    let at = |id: &str, v: f64| {
        let mut s = DevelopSettings::default();
        controls::set(&mut s, id, v);
        mean_luma(&render(&src, &SourceInfo::default(), &s, &RenderRequest::fit(96, 96)).image)
    };
    let base = at("light.exposure", 0.0);
    assert!(at("light.shadows", 100.0) > base);
    assert!(at("light.highlights", -100.0) < base);
    assert!(at("light.whites", 100.0) > base);
    assert!(at("light.blacks", -100.0) < base);
    assert!(at("vignette.amount", -100.0) < base);
    assert!(at("vignette.amount", 100.0) > base);
    assert!(at("effects.dehaze", -100.0) != base);
}

#[test]
fn resolution_independence_of_local_contrast() {
    // Clarity at two preview sizes should give similar results after downscaling.
    let src = lightcraft_scenes::demo_library()[3].render(480, 320);
    let mut s = DevelopSettings::default();
    s.effects.clarity = 80.0;
    s.light.shadows = 60.0;
    let small = render(&src, &SourceInfo::default(), &s, &RenderRequest::fit(120, 120)).image;
    let big = render(&src, &SourceInfo::default(), &s, &RenderRequest::fit(480, 480)).image;
    let bl = big.to_linear();
    let down = bl.resize(small.width, small.height, li_raster::resample::Filter::Box).to_srgb8();
    let err: f32 = small.data.iter().zip(&down.data).map(|(a, b)| (a[1] as f32 - b[1] as f32).abs()).sum::<f32>() / small.len() as f32;
    assert!(err < 9.0, "mean abs error {err}");
}

#[test]
fn crop_and_straighten_output_size() {
    let mut s = DevelopSettings::default();
    s.crop.geometry = lightcraft_geom::crop_fit_angle(240.0, 160.0, 8.0, Some(1.0));
    let r = render(&scene(), &SourceInfo::default(), &s, &RenderRequest::fit(200, 200));
    assert_eq!((r.image.width, r.image.height), (200, 200));
}

#[test]
fn mask_brightens_only_inside() {
    use lightcraft_develop::{Mask, MaskComponent, MaskOp, MaskShape};
    use lightcraft_geom::Point;
    let src = RgbFrame::filled(100, 100, [0.1, 0.1, 0.1]);
    let mut s = DevelopSettings::default();
    s.masks.push(Mask {
        components: vec![MaskComponent {
            enabled: true,
            name: None,
            op: MaskOp::Add,
            invert: false,
            shape: MaskShape::Radial { center: Point::new(0.5, 0.5), rx: 0.2, ry: 0.2, angle: 0.0, feather: 10.0, invert: false },
        }],
        adjust: lightcraft_develop::LocalAdjustments { exposure: 2.0, ..Default::default() },
        ..Default::default()
    });
    let r = render(&src, &SourceInfo::default(), &s, &RenderRequest::fit(100, 100)).image;
    assert!(r.get(50, 50)[0] > r.get(5, 5)[0] + 40);
}

#[test]
fn unedited_rendered_source_is_passthrough() {
    // An sRGB ramp decoded to linear Rec.2020 must render back to (almost) the same 8-bit values.
    let src8 = li_raster::Rgba8::from_fn(256, 4, |x, y| [x as u8, (x as u8).wrapping_add(y as u8 * 40), 255 - x as u8, 255]);
    let m = li_color::SRGB.to_space(&li_color::REC2020);
    let src = src8.to_linear().map(|c| m.apply_f32(c));
    let r = render(&src, &SourceInfo::default(), &DevelopSettings::default(), &RenderRequest::fit(256, 4)).image;
    let mut worst = 0i32;
    for (a, b) in src8.data.iter().zip(&r.data) {
        for c in 0..3 {
            worst = worst.max((a[c] as i32 - b[c] as i32).abs());
        }
    }
    assert!(worst <= 3, "max error {worst}");
}

fn typical_edits() -> DevelopSettings {
    let mut s = DevelopSettings::default();
    s.light.exposure = 0.4;
    s.light.highlights = -40.0;
    s.light.shadows = 30.0;
    s.effects.clarity = 15.0;
    s.effects.texture = 10.0;
    s.effects.dehaze = 12.0;
    s.detail.nr_luminance = 30.0;
    s.detail.nr_color = 25.0;
    s.detail.sharpen_amount = 40.0;
    s
}

fn max_diff(a: &li_raster::Rgba8, b: &li_raster::Rgba8) -> i32 {
    assert_eq!((a.width, a.height), (b.width, b.height));
    a.data.iter().zip(&b.data).map(|(p, q)| (0..3).map(|c| (p[c] as i32 - q[c] as i32).abs()).max().unwrap_or(0)).max().unwrap_or(0)
}

#[test]
fn stage_cache_matches_uncached_render_through_a_slider_session() {
    use crate::{Quality, StageCache, render_cached};
    use std::sync::Arc;
    let src = Arc::new(scene());
    let info = SourceInfo { raw: true, ..Default::default() };
    let cache = StageCache::default();
    let full = RenderRequest::fit(200, 200);
    let draft = RenderRequest { quality: Quality::Draft, ..RenderRequest::fit(120, 120) };
    let mut s = typical_edits();
    // every kind of edit: tone, exposure, spatial amounts, NR, WB, crop, colour — at two sizes
    let steps: Vec<Box<dyn Fn(&mut DevelopSettings)>> = vec![
        Box::new(|s| s.light.contrast = 20.0),
        Box::new(|s| s.light.exposure = -0.7),
        Box::new(|s| s.light.highlights = -80.0),
        Box::new(|s| s.effects.clarity = -30.0),
        Box::new(|s| s.effects.dehaze = 0.0),
        Box::new(|s| s.effects.dehaze = 25.0),
        Box::new(|s| s.detail.nr_luminance = 60.0),
        Box::new(|s| {
            s.wb.mode = lightcraft_develop::WbMode::Custom;
            s.wb.temp = 4000.0;
        }),
        Box::new(|s| s.crop.geometry.rect = lightcraft_geom::Rect::new(0.1, 0.1, 0.9, 0.8)),
        Box::new(|s| s.color.saturation = 30.0),
        // optics and geometry (merged after the stage cache): defringe lives in the cached linear stage
        Box::new(|s| s.optics.defringe_purple_amount = 10.0),
        Box::new(|s| s.optics.distortion = 30.0),
        Box::new(|s| s.optics.remove_ca = true),
        Box::new(|s| s.geometry.vertical = 20.0),
    ];
    for (i, step) in steps.iter().enumerate() {
        step(&mut s);
        for req in [&full, &draft] {
            let a = render_cached(&src, &info, &s, req, &cache).image;
            let b = render(&src, &info, &s, req).image;
            assert_eq!(a, b, "step {i} {:?}", req.quality);
        }
    }
    assert_eq!(cache.len(), 2);
    // both sizes' sampled + linear images at least (12 bytes per pixel each), nothing after clear()
    let b = cache.bytes();
    assert!(b >= 2 * 12 * (200 * 133 + 120 * 80), "{b}");
    cache.clear();
    assert_eq!(cache.bytes(), 0);
    // a different source buffer never hits another source's entries
    let other = Arc::new(RgbFrame::filled(src.width, src.height, [0.3, 0.3, 0.3]));
    assert_eq!(render_cached(&other, &info, &s, &full, &cache).image, render(&other, &info, &s, &full).image);
}

#[test]
fn switching_optics_off_brings_a_defringed_edge_back_in_a_cached_render() {
    use crate::{StageCache, render_cached};
    use std::sync::Arc;
    // a purple fringe between a bright and a dark side
    let src = Arc::new(RgbFrame::from_fn(40, 20, |x, _| match x {
        0..20 => [0.9; 3],
        20 => [0.25, 0.05, 0.45],
        _ => [0.02; 3],
    }));
    let (info, req, cache) = (SourceInfo::default(), RenderRequest::fit(40, 20), StageCache::default());
    let mut s = DevelopSettings::default();
    s.optics.defringe_purple_amount = 10.0;
    let on = render_cached(&src, &info, &s, &req, &cache).image;
    s.set_section_enabled("optics", false);
    let off = render_cached(&src, &info, &s, &req, &cache).image;
    assert_ne!(on, off);
    assert_eq!(off, render(&src, &info, &s, &req).image);
}

#[test]
fn stage_cache_does_not_keep_its_source_alive() {
    use crate::{StageCache, render_cached};
    use std::sync::Arc;
    let src = Arc::new(scene());
    let info = SourceInfo { raw: true, ..Default::default() };
    let cache = StageCache::default();
    let req = RenderRequest::fit(200, 200);
    render_cached(&src, &info, &typical_edits(), &req, &cache);
    assert_eq!(cache.len(), 1);
    let weak = Arc::downgrade(&src);
    drop(src);
    assert!(weak.upgrade().is_none(), "the stage cache kept an evicted source alive");
    // the dead source's entry goes when the next photo is cached
    let other = Arc::new(RgbFrame::filled(64, 48, [0.3, 0.3, 0.3]));
    render_cached(&other, &info, &typical_edits(), &req, &cache);
    assert_eq!(cache.len(), 1);
}

#[test]
fn exposure_after_spatial_filters_equals_exposing_the_source() {
    // The pipeline filters the image before exposure and applies exposure per pixel; filters on
    // log luminance are shift-equivariant, so this must equal scaling the source.
    // Image-profiled NR and scene-linear dark-channel dehaze depend on input amplitudes.
    let src = scene();
    let info = SourceInfo { raw: true, ..Default::default() };
    let mut s = typical_edits();
    s.effects.dehaze = 0.0;
    s.detail.nr_luminance = 0.0;
    s.detail.nr_color = 0.0;
    s.light.exposure = 1.3;
    let a = render(&src, &info, &s, &RenderRequest::fit(200, 200)).image;
    let g = 2f32.powf(1.3);
    let scaled = src.map(|c| c.map(|v| v * g));
    s.light.exposure = 0.0;
    let b = render(&scaled, &info, &s, &RenderRequest::fit(200, 200)).image;
    let d = max_diff(&a, &b);
    assert!(d <= 2, "max difference {d}");
}

#[test]
fn basic_and_color_switched_off_render_as_defaults() {
    let src = RgbFrame::from_fn(32, 24, |x, y| [0.05 + x as f32 / 40.0, 0.1 + y as f32 / 30.0, 0.3]);
    let image = |s: &DevelopSettings| render(&src, &SourceInfo::default(), s, &RenderRequest::fit(32, 24)).image;
    let wb = lightcraft_develop::WhiteBalance { mode: lightcraft_develop::WbMode::Custom, temp: 4500.0, tint: 10.0 };
    let mut basic = DevelopSettings { wb, ..DevelopSettings::default() };
    basic.light.exposure = 1.5;
    basic.light.contrast = 40.0;
    basic.curve.shadows = 30.0;
    let mut s = basic.clone();
    s.color.saturation = -60.0;
    s.mixer.blue.lum = 50.0;
    s.grading.shadows.sat = 40.0;
    assert_ne!(image(&s), image(&basic));
    s.set_section_enabled("light", false);
    s.set_section_enabled("color", false);
    assert_eq!(image(&s), image(&DevelopSettings::default()), "both off = the unedited photo");
    s.set_section_enabled("light", true);
    assert_eq!(image(&s), image(&basic), "Basic on again brings back only its own adjustments");
}

#[test]
fn calibration_shifts_colours_but_keeps_greys() {
    let info = SourceInfo { raw: true, ..Default::default() };
    let req = RenderRequest::fit(64, 8);
    // a grey ramp is untouched by the primaries
    let grey = RgbFrame::from_fn(64, 8, |x, _| [0.002 * 1.12f32.powi(x as i32); 3]);
    let mut s = DevelopSettings::default();
    s.calibration.red_hue = 80.0;
    s.calibration.green_sat = -60.0;
    let a = render(&grey, &info, &DevelopSettings::default(), &req).image;
    let b = render(&grey, &info, &s, &req).image;
    assert!(max_diff(&a, &b) <= 1);
    // a red patch rotates towards yellow (green rises relative to blue)
    let red = RgbFrame::filled(16, 16, [0.3, 0.04, 0.03]);
    let r0 = render(&red, &info, &DevelopSettings::default(), &RenderRequest::fit(16, 16)).image.data[0];
    let r1 = render(&red, &info, &s, &RenderRequest::fit(16, 16)).image.data[0];
    assert!(r1[1] as i32 - r1[2] as i32 > r0[1] as i32 - r0[2] as i32 + 5, "{r0:?} -> {r1:?}");
    // shadows tint: magenta (+) lowers green in a dark grey
    let dark = RgbFrame::filled(16, 16, [0.01, 0.01, 0.01]);
    s = DevelopSettings::default();
    s.calibration.shadows_tint = 100.0;
    let d = render(&dark, &info, &s, &RenderRequest::fit(16, 16)).image.data[0];
    assert!(d[1] + 3 < d[0], "{d:?}");
    // the section toggle disables it
    s.set_section_enabled("calibration", false);
    let off = render(&dark, &info, &s, &RenderRequest::fit(16, 16)).image.data[0];
    assert!(off[1].abs_diff(off[0]) <= 1, "{off:?}");
}

#[test]
fn refine_saturation_tames_a_contrast_curve() {
    let info = SourceInfo { raw: true, ..Default::default() };
    let src = RgbFrame::filled(16, 16, [0.12, 0.05, 0.03]);
    let req = RenderRequest::fit(16, 16);
    let sat = |p: [u8; 4]| p[0] as i32 - p[2] as i32;
    let mut s = DevelopSettings::default();
    let flat = render(&src, &info, &s, &req).image.data[0];
    s.curve.mode = lightcraft_develop::CurveMode::Rgb;
    s.curve.master = vec![
        lightcraft_geom::Point::new(0.0, 0.0),
        lightcraft_geom::Point::new(0.3, 0.15),
        lightcraft_geom::Point::new(0.7, 0.85),
        lightcraft_geom::Point::new(1.0, 1.0),
    ];
    let full = render(&src, &info, &s, &req).image.data[0];
    s.curve.refine_saturation = 0.0;
    let refined = render(&src, &info, &s, &req).image.data[0];
    assert!(sat(full) > sat(refined), "{flat:?} {full:?} {refined:?}");
    // the curve's tone change stays
    let y = |p: [u8; 4]| 0.2126 * p[0] as f32 + 0.7152 * p[1] as f32 + 0.0722 * p[2] as f32;
    // Both settings retain the curve's darkening; output RGB conversion and gamut
    // containment do not preserve an encoded-output luma equality.
    assert!(y(full) < y(flat) && y(refined) < y(flat), "{flat:?} {full:?} {refined:?}");
}

#[test]
fn soft_proof_maps_into_the_proof_gamut_and_flags_what_does_not_fit() {
    use crate::{OutputSpace, Proof};
    let src = scene();
    let mut s = DevelopSettings::default();
    s.color.saturation = 100.0;
    s.color.vibrance = 100.0;
    let info = SourceInfo { raw: true, ..Default::default() };
    let req = |space, proof| RenderRequest { space, proof, ..RenderRequest::fit(120, 120) };
    let red = |img: &li_raster::Rgba8| img.data.iter().filter(|p| p[..3] == [255, 0, 0]).count();
    let blue = |img: &li_raster::Rgba8| img.data.iter().filter(|p| p[2] == 255 && p[0] == 0 && p[1] < 80).count();

    // Soft proofing clips to the proof device through the CMS, so even an sRGB proof differs from the plain render.
    let plain = render(&src, &info, &s, &req(OutputSpace::Srgb, None)).image;
    let same = render(&src, &info, &s, &req(OutputSpace::Srgb, Some(Proof { space: OutputSpace::Srgb, ..Default::default() }))).image;
    assert_ne!(plain, same);
    let warned = render(
        &src,
        &info,
        &s,
        &req(OutputSpace::Srgb, Some(Proof { space: OutputSpace::Srgb, dest_warning: true, display_warning: false, ..Default::default() })),
    )
    .image;
    let n = red(&warned);
    assert!(n > 0 && n < warned.len(), "{n}");
    // …and nothing is flagged on an unsaturated edit of a neutral ramp
    let grey = RgbFrame::from_fn(64, 8, |x, _| [0.002 * 1.12f32.powi(x as i32); 3]);
    let g = render(
        &grey,
        &info,
        &DevelopSettings::default(),
        &RenderRequest {
            proof: Some(Proof { space: OutputSpace::Srgb, dest_warning: true, display_warning: true, ..Default::default() }),
            ..RenderRequest::fit(64, 8)
        },
    );
    assert_eq!(red(&g.image) + blue(&g.image), 0);

    // a wide-gamut render proofed for sRGB loses the colours sRGB can't hold
    let wide = render(&src, &info, &s, &req(OutputSpace::DisplayP3, None)).image;
    let proofed = render(&src, &info, &s, &req(OutputSpace::DisplayP3, Some(Proof { space: OutputSpace::Srgb, ..Default::default() }))).image;
    assert_ne!(wide, proofed);
    // proofing a wider space than the display: what the display can't show is flagged blue
    let pro = render(
        &src,
        &info,
        &s,
        &req(OutputSpace::Srgb, Some(Proof { space: OutputSpace::ProPhoto, dest_warning: true, display_warning: true, ..Default::default() })),
    )
    .image;
    assert!(blue(&pro) > 0);
    assert!(red(&pro) < n, "ProPhoto holds more than sRGB");
}

/// The film negative conversion: off (the default) leaves every render bit-identical whatever its
/// sliders say; on, a simulated orange-masked negative of the demo scene renders close to the
/// scene's own render; the stage cache follows its settings.
#[test]
fn negative_conversion_renders() {
    use crate::{StageCache, render_cached};
    use lightcraft_develop::{FilmRgb, FilmStock, Negative};
    use std::sync::Arc;
    let info = SourceInfo::default();
    // native size: no resampling of the scan (averaging transmittances before the non-linear
    // conversion differs at edges from averaging the print, as with a real scan)
    let req = RenderRequest::fit(240, 240);
    // the positive: the demo scene as a print (display-referred, 0.01..0.7)
    let positive = scene().map(|p| p.map(|v| (v / (1.0 + v)).clamp(0.01, 0.7)));
    let base = render(&positive, &info, &DevelopSettings::default(), &req).image;
    // disabled: bit-identical, also with every negative slider moved and the section toggled
    let mut off = DevelopSettings {
        negative: Negative {
            enabled: false,
            film: FilmStock::Bw,
            d_max: 3.0,
            offset: 0.2,
            gamma: 6.0,
            dmin: FilmRgb::new(0.5, 0.5, 0.5),
            ..Negative::default()
        },
        ..DevelopSettings::default()
    };
    assert_eq!(render(&positive, &info, &off, &req).image, base);
    off.set_section_enabled("negative", false);
    assert_eq!(render(&positive, &info, &off, &req).image, base);
    // slides pass through
    let slide = DevelopSettings { negative: Negative { enabled: true, film: FilmStock::Slide, ..Negative::default() }, ..DevelopSettings::default() };
    assert_eq!(render(&positive, &info, &slide, &req).image, base);

    // the negative of the positive: the inverse of the print model with an orange base
    let n = Negative { enabled: true, dmin: FilmRgb::new(0.9, 0.42, 0.21), ..Negative::default() };
    let k = crate::negative::NegParams::new(&n).unwrap();
    let scan = positive.map(|p| {
        std::array::from_fn(|c| {
            let print_linear = p[c].powf(1.0 / k.gamma);
            let corrected = ((-print_linear - k.black) / k.exposure).log10();
            k.dmin[c] * 10f32.powf((corrected - k.offset[c]) / k.wb_high[c])
        })
    });
    let neg = render(&scan, &info, &DevelopSettings::default(), &req).image;
    let on = DevelopSettings { negative: n, ..Default::default() };
    let converted = render(&scan, &info, &on, &req).image;
    let diff = |a: &li_raster::Rgba8, b: &li_raster::Rgba8| {
        a.data.iter().zip(&b.data).map(|(p, q)| (0..3).map(|c| (p[c] as i32 - q[c] as i32).abs()).max().unwrap_or(0)).max().unwrap_or(0)
    };
    assert!(diff(&converted, &base) <= 3, "the conversion recovers the positive: {}", diff(&converted, &base));
    assert!(diff(&neg, &base) > 60, "the scan itself looks nothing like it");
    // raw scans too: the print is display-referred, so it skips the scene/camera curve
    let raw = SourceInfo { raw: true, ..SourceInfo::default() };
    assert!(diff(&render(&scan, &raw, &on, &req).image, &base) <= 3);

    // cached renders follow the conversion's settings, and slider changes while it is off are free
    let cache = StageCache::default();
    let src = Arc::new(scan);
    assert_eq!(render_cached(&src, &info, &on, &req, &cache).image, converted);
    let mut brighter = on.clone();
    brighter.negative.exposure = 1.2;
    let b = render_cached(&src, &info, &brighter, &req, &cache).image;
    assert_eq!(b, render(&src, &info, &brighter, &req).image);
    assert_ne!(b, converted);
    assert_eq!(render_cached(&src, &info, &DevelopSettings::default(), &req, &cache).image, neg);
    let p_off = crate::plan(&src, &info, &DevelopSettings::default(), &req).lin_key;
    let mut moved = DevelopSettings::default();
    moved.negative.d_max = 4.0;
    assert_eq!(crate::plan(&src, &info, &moved, &req).lin_key, p_off);
    assert_ne!(crate::plan(&src, &info, &on, &req).lin_key, p_off);
    // the GPU renderer takes the conversion from the CPU
    assert!(crate::lin_needs_cpu(&on) && !crate::lin_needs_cpu(&moved));
}

#[test]
fn proof_render_all_depths_matches_finished_float_edit() {
    use crate::{DeepSamples, OutputDepth, OutputSpace, Proof, ProofProfile};
    let src = RgbFrame::from_fn(24, 12, |x, y| [0.05 + x as f32 * 0.01, 0.1 + y as f32 * 0.01, 0.1 + (x + y) as f32 * 0.003]);
    let info = SourceInfo::default();
    let mut settings = DevelopSettings::default();
    settings.grain.amount = 25.0;
    let baseline =
        render(&src, &info, &settings, &RenderRequest { space: OutputSpace::Rec2020, depth: OutputDepth::F32Linear, ..RenderRequest::fit(24, 12) });
    let DeepSamples::F32(base) = baseline.deep.unwrap().samples else {
        panic!("float baseline");
    };
    let proof =
        Proof { profile: Some(ProofProfile::try_from(photocraft_cms::Builtin::CoatedCmyk.profile().to_bytes()).unwrap()), ..Default::default() };
    let expected: Vec<_> =
        base.as_chunks::<3>().0.iter().flat_map(|p| proof.try_params(OutputSpace::Srgb).unwrap().apply(*p).map(|v| v.clamp(0.0, 1.0))).collect();
    let mut max_float_error = 0.0f32;
    for depth in [OutputDepth::F32Linear, OutputDepth::U16, OutputDepth::U8] {
        let actual = render(&src, &info, &settings, &RenderRequest { depth, proof: Some(proof.clone()), ..RenderRequest::fit(24, 12) });
        match actual.deep {
            Some(crate::DeepImage { samples: DeepSamples::F32(v), .. }) => {
                for (a, e) in v.iter().zip(&expected) {
                    max_float_error = max_float_error.max((a - li_color::transfer::srgb_to_linear(*e)).abs());
                }
                assert!(max_float_error < 2e-5, "finished grain is proofed: {max_float_error}");
            }
            Some(crate::DeepImage { samples: DeepSamples::U16(v), .. }) => {
                for (a, e) in v.iter().zip(&expected) {
                    assert!((*a as f32 / 65535.0 - e).abs() < 3e-5);
                }
            }
            None => {
                for (p, e) in actual.image.data.iter().zip(expected.as_chunks::<3>().0) {
                    for c in 0..3 {
                        assert!((p[c] as f32 / 255.0 - e[c]).abs() < 2.0 / 255.0, "actual {p:?} expected {e:?}");
                    }
                }
            }
        }
    }
    println!("complete float edit→CMYK proof: 288 pixels × 3 depths; max linear-float error {max_float_error}");
}

/// Paint covers a corner with a flat tone of its own, 8 % off black or white, where the other
/// vignette styles scale the corner's colour.
#[test]
fn a_painted_vignette_corner_settles_on_the_paint() {
    let corner = |colour: [f32; 3], amount: f64| {
        let mut s = DevelopSettings::default();
        s.vignette.amount = amount;
        s.vignette.midpoint = 0.0;
        s.vignette.style = lightcraft_develop::VignetteStyle::PaintOverlay;
        render(&RgbFrame::filled(16, 16, colour), &SourceInfo::default(), &s, &RenderRequest::fit(16, 16)).image.data[0]
    };
    // 0.08 and 0.92 sRGB-encoded
    for (amount, paint) in [(-100.0, 80u8), (100.0, 246)] {
        let got = corner([0.1, 0.02, 0.01], amount);
        assert!(got[..3].iter().all(|c| c.abs_diff(paint) <= 1), "amount {amount}: {got:?}");
    }
    assert_eq!(corner([64.0; 3], 100.0), corner([64.0; 3], 0.0), "lightening leaves a corner brighter than the paint");
}

/// A crop a hair wide (or of no size, as a command or a sidecar can set) shown to fit made the
/// tone, clarity and dehaze stages blur with sigmas of millions of pixels (infinite for no size):
/// the box width's square overflowed (a panic in debug builds, a radius of billions of pixels and
/// a hung render in release ones). The blur is held to twice the picture's size: the render is
/// quick and its pixels are numbers.
#[test]
fn sliver_crops_render_quickly_with_wide_stages_on() {
    let src = scene();
    for (rect, angle) in [([0.0, 0.0, 1e-9, 1.0], 45.0), ([0.5, 0.5, 0.5, 0.5], 0.0), ([0.0, 0.0, 1e-5, 1.0], -30.0)] {
        let mut s = DevelopSettings::default();
        s.crop.geometry.rect = lightcraft_geom::Rect::new(rect[0], rect[1], rect[2], rect[3]);
        s.crop.geometry.angle = angle;
        s.effects.clarity = 80.0;
        s.effects.dehaze = 50.0;
        s.effects.texture = 40.0;
        s.light.highlights = -60.0;
        s.light.shadows = 60.0;
        let t = std::time::Instant::now();
        let r = render(&src, &SourceInfo::default(), &s, &RenderRequest::fit(280, 180));
        assert!(t.elapsed().as_secs_f64() < 20.0, "{rect:?}: {:?}", t.elapsed());
        assert!(r.image.width >= 1 && r.image.height >= 1, "{rect:?}");
    }
}

/// A crop of no width gave grain NaN coordinates (and NaN pixels); the render stays finite.
#[test]
fn zero_width_crop_with_grain_renders_finite_pixels() {
    let mut s = DevelopSettings::default();
    s.grain.amount = 60.0;
    s.crop.geometry.rect = lightcraft_geom::Rect::new(0.5, 0.1, 0.5, 0.9);
    let mut req = RenderRequest::fit(240, 240);
    req.depth = crate::OutputDepth::F32Linear;
    let r = render(&scene(), &SourceInfo::default(), &s, &req);
    let d = r.deep.expect("a deep image");
    let crate::DeepSamples::F32(v) = d.samples else { panic!("f32 samples") };
    assert!(v.iter().all(|x| x.is_finite()), "non-finite sample in a zero-width crop with grain");
}
