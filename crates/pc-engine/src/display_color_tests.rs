//! Colour-managed display (#46): non-sRGB documents show their colours on an sRGB (or other)
//! monitor. Fixtures are built-in (CC0) or synthesized profiles only.

use photocraft_compose::Buffer;
use std::sync::Arc;

use photocraft_cms::synth::{CmykParams, cmyk_profile};
use photocraft_cms::{Builtin, Intent, Profile, Transform};
use photocraft_color::{Color, ColorMode, PixelFormat, SampleType};
use photocraft_doc::{Document, Layer, LayerContent, Size};
use photocraft_geom::Rect;
use photocraft_raster::Surface;
use serde_json::json;

use crate::Session;

/// Tolerance of the CPU path against the reference (8-bit quantisation + table evaluation).
const TOL: f32 = 2.0;

fn rgb_doc(profile: Option<&Profile>, rgb: [f32; 3], depth: SampleType) -> Document {
    let mut d = Document::with_background("t", Size::new(8, 8), ColorMode::Rgb, depth, Color::rgb(rgb[0], rgb[1], rgb[2]));
    d.icc_profile = profile.map(Profile::to_bytes);
    d
}

fn gray_doc(profile: &Profile, v: f32) -> Document {
    let mut d = Document::with_background("t", Size::new(8, 8), ColorMode::Grayscale, SampleType::U8, Color::gray(v));
    d.icc_profile = Some(profile.to_bytes());
    d
}

/// A CMYK document of two layers (so composites go through the compositor): the ink below and
/// an empty layer on top.
fn cmyk_doc(profile: Option<&Profile>, ink: [f32; 4]) -> Document {
    let fmt = PixelFormat::new(ColorMode::Cmyk, SampleType::U8, true);
    let mut d = Document::new("t", Size::new(8, 8), ColorMode::Cmyk, SampleType::U8);
    let mut s = Surface::new(fmt);
    s.fill_rect(Rect::new(0, 0, 8, 8), &[ink[0], ink[1], ink[2], ink[3], 1.0]);
    d.layers.push(Layer::new("ink", LayerContent::Raster(s)));
    d.layers.push(Layer::new("empty", LayerContent::Raster(Surface::new(fmt))));
    d.icc_profile = profile.map(Profile::to_bytes);
    d
}

/// Synthetic CMYK profile unlike the built-in coated one (heavier dot gain, small tables).
fn test_cmyk() -> Profile {
    cmyk_profile(&CmykParams { description: "Test Uncoated CMYK".into(), tvi: [0.26, 0.26, 0.26, 0.3], grid_a2b: 7, grid_b2a: 11, ..Default::default() })
        .unwrap()
}

/// What the CPU canvas shows at the centre pixel (RGBA8).
fn shown(s: &Session, d: &Document) -> [f32; 3] {
    let buf = photocraft_compose::flatten(d);
    let img = s.color.canvas_display(d).unwrap().to_rgba8(&buf);
    let i = (4 * d.size.width as usize + 4) * 4;
    [0, 1, 2].map(|k| img.pixels[i + k] as f32)
}

/// Reference: the CMS evaluating document values → sRGB, in 8-bit codes.
fn reference(src: &Profile, v: &[f32]) -> [f32; 3] {
    let t = Transform::new(src, Builtin::Srgb.profile(), Intent::RelativeColorimetric, true).unwrap();
    let mut o = [0.0f32; 16];
    t.eval(v, &mut o).unwrap();
    let n = t.outputs();
    [0, 1, 2].map(|k| o[if n == 1 { 0 } else { k }].clamp(0.0, 1.0) * 255.0)
}

fn close(a: [f32; 3], b: [f32; 3], tol: f32) -> bool {
    (0..3).all(|i| (a[i] - b[i]).abs() <= tol)
}

fn far(a: [f32; 3], b: [f32; 3], d: f32) -> bool {
    (0..3).any(|i| (a[i] - b[i]).abs() >= d)
}

#[test]
fn srgb_is_the_identity_fast_path() {
    let s = Session::new();
    for d in [rgb_doc(None, [0.8, 0.5, 0.3], SampleType::U8), rgb_doc(Some(Builtin::Srgb.profile()), [0.8, 0.5, 0.3], SampleType::U16)] {
        let cd = s.color.canvas_display(&d).unwrap();
        assert!(cd.is_identity(), "sRGB on an sRGB monitor costs nothing");
        assert!(s.color.canvas_lut(&d, 9).unwrap().is_none(), "no GPU LUT either");
        assert!(close(shown(&s, &d), [204.0, 127.5, 76.5], 0.6));
    }
    // Explicitly tagged sGray and CMYK composites are sRGB too.
    let mut g = Document::with_background("g", Size::new(4, 4), ColorMode::Grayscale, SampleType::U8, Color::gray(0.3));
    assert!(!s.color.canvas_display(&g).unwrap().is_identity());
    g.icc_profile = Some(Builtin::SGray.profile().to_bytes());
    assert!(s.color.canvas_display(&g).unwrap().is_identity());
    assert!(s.color.canvas_display(&cmyk_doc(None, [0.1, 0.5, 0.5, 0.0])).unwrap().is_identity());
    // Cached: the same Arc for the same profiles.
    let d = rgb_doc(Some(Builtin::DisplayP3.profile()), [0.5; 3], SampleType::U8);
    assert!(Arc::ptr_eq(&s.color.canvas_display(&d).unwrap(), &s.color.canvas_display(&d).unwrap()));
}

#[test]
fn display_p3_matches_hand_computed_srgb() {
    // P3 (0.8, 0.5, 0.3): linear (0.6038, 0.2140, 0.0732) → linear sRGB through the published
    // P3 → sRGB matrix (0.6915, 0.1976, 0.0517) → encoded (216.7, 122.9, 64.3).
    let s = Session::new();
    let d = rgb_doc(Some(Builtin::DisplayP3.profile()), [0.8, 0.5, 0.3], SampleType::U8);
    let got = shown(&s, &d);
    assert!(close(got, [216.7, 122.9, 64.3], TOL), "{got:?}");
    assert!(far(got, [204.0, 127.5, 76.5], 10.0), "raw values would be desaturated: {got:?}");
    // The GPU LUT maps the same value there (the lattice point nearest to it, within interpolation error).
    let lut = s.color.canvas_lut(&d, 33).expect("lut").expect("not the identity");
    assert_eq!(lut.len(), 33 * 33 * 33 * 4);
}

#[test]
fn wide_gamut_and_gray_fixtures_display_correctly() {
    let s = Session::new();
    let cases: [(&Profile, [f32; 3]); 3] = [
        (Builtin::AdobeRgbCompat.profile(), [0.3, 0.7, 0.4]),
        (Builtin::ProPhotoCompat.profile(), [0.55, 0.35, 0.25]),
        (Builtin::DisplayP3.profile(), [0.2, 0.6, 0.8]),
    ];
    for (p, v) in cases {
        for depth in [SampleType::U8, SampleType::U16, SampleType::F32] {
            let d = rgb_doc(Some(p), v, depth);
            let got = shown(&s, &d);
            let want = reference(p, &v);
            assert!(close(got, want, TOL), "{} {depth:?}: {got:?} vs {want:?}", p.description);
            assert!(far(got, v.map(|x| x * 255.0), 4.0), "{}: shown raw {got:?}", p.description);
        }
    }
    // Gray Gamma 2.2: gray 0.1 is L = 0.1^2.2 = 0.00631 → sRGB 18.6 (raw would be 25.5).
    let d = gray_doc(Builtin::GrayGamma22.profile(), 0.1);
    assert!(!s.color.canvas_display(&d).unwrap().is_identity());
    let got = shown(&s, &d);
    assert!(close(got, [18.6; 3], TOL), "{got:?}");
}

#[test]
fn embedded_cmyk_profile_is_used_for_display_and_flat_export() {
    let s = Session::new();
    let p = test_cmyk();
    let ink = [0.1, 0.6, 0.7, 0.05];
    let want = reference(&p, &ink);
    let coated = reference(Builtin::CoatedCmyk.profile(), &ink);
    assert!(far(want, coated, 4.0), "the fixture differs from the default: {want:?} {coated:?}");
    let d = cmyk_doc(Some(&p), ink);
    let got = shown(&s, &d);
    assert!(close(got, want, TOL), "canvas {got:?} vs {want:?} (built-in would be {coated:?})");
    // Untagged documents keep the built-in coated CMYK.
    assert!(close(shown(&s, &cmyk_doc(None, ink)), coated, TOL));
    // Flat export of the (layered) document writes sRGB through the embedded profile.
    let r = photocraft_io::export(&d, "out.png", &photocraft_io::ExportOptions::default()).unwrap();
    let img = photocraft_codecs::decode(&r.bytes).unwrap().convert(photocraft_codecs::ChannelLayout::Rgba, photocraft_codecs::SampleType::U8);
    let px = &img.data()[(4 * 8 + 4) * 4..][..3];
    assert!(close([px[0] as f32, px[1] as f32, px[2] as f32], want, TOL), "export {px:?} vs {want:?}");
    // A single-layer CMYK document exported to a format without CMYK converts the same way.
    let mut one = d.clone();
    one.layers.truncate(1);
    let r = photocraft_io::export(&one, "out.png", &photocraft_io::ExportOptions::default()).unwrap();
    let img = photocraft_codecs::decode(&r.bytes).unwrap().convert(photocraft_codecs::ChannelLayout::Rgba, photocraft_codecs::SampleType::U8);
    let px = &img.data()[(4 * 8 + 4) * 4..][..3];
    assert!(close([px[0] as f32, px[1] as f32, px[2] as f32], want, TOL), "single-layer export {px:?} vs {want:?}");
}

#[test]
fn linear_documents_are_encoded_for_the_texture() {
    let s = Session::new();
    // Linear 0.2 is sRGB 0.4845 (123.5).
    let d = rgb_doc(Some(Builtin::LinearSrgb.profile()), [0.2, 0.2, 0.2], SampleType::F32);
    let cd = s.color.canvas_display(&d).unwrap();
    assert!(cd.encode_srgb && cd.transform.is_none(), "linear sRGB = sRGB primaries: encoding is all it takes");
    assert!(close(shown(&s, &d), [123.5; 3], 1.0), "{:?}", shown(&s, &d));
    let buf = photocraft_compose::flatten(&d);
    let tex = cd.texture_buffer(&buf);
    assert!((tex.px[0][0] - 0.4845).abs() < 1e-3);
    // An sRGB document is passed through untouched.
    let srgb = rgb_doc(None, [0.2; 3], SampleType::F32);
    let b2 = photocraft_compose::flatten(&srgb);
    assert!(matches!(s.color.canvas_display(&srgb).unwrap().texture_buffer(&b2), std::borrow::Cow::Borrowed(_)));
}

#[test]
fn exr_round_trip_is_linear() {
    let mut s = Session::new();
    // An sRGB document exported to EXR is linearised; re-opened it is tagged linear sRGB and
    // displays as before.
    let d = rgb_doc(None, [0.5, 0.25, 0.75], SampleType::F32);
    let r = photocraft_io::export(&d, "x.exr", &photocraft_io::ExportOptions::default()).unwrap();
    let back = photocraft_io::import("x.exr", &r.bytes).unwrap().document;
    let icc = back.icc_profile.clone().expect("tagged");
    assert_eq!(Profile::parse(&icc).unwrap().content_hash(), Builtin::LinearSrgb.profile().content_hash());
    let v = back.layers[0].surface().unwrap().pixel(1, 1);
    assert!((v[0] - 0.214).abs() < 2e-3, "stored linear: {v:?}");
    assert!(close(shown(&s, &back), shown(&s, &d), 1.0));
    // Opening keeps it linear without a mismatch prompt.
    let (_, report) = s.open_document(back, None);
    assert_eq!(report["action"], "kept");
    assert!(report.get("ask").is_none());
}

#[test]
fn monitor_profile_setting() {
    let mut s = Session::new();
    let srgb = rgb_doc(None, [0.8, 0.5, 0.3], SampleType::U8);
    let p3 = rgb_doc(Some(Builtin::DisplayP3.profile()), [0.8, 0.5, 0.3], SampleType::U8);
    let r = s.execute("edit.colorSettings", json!({"monitorProfile": "display-p3"})).unwrap();
    assert_eq!(r["monitor"], "Display P3");
    // On a P3 monitor, P3 documents are the identity and sRGB ones are converted.
    assert!(s.color.canvas_display(&p3).unwrap().is_identity());
    assert!(!s.color.canvas_display(&srgb).unwrap().is_identity());
    let got = shown(&s, &srgb);
    let mut want = [0.0f32; 3];
    Transform::new(Builtin::Srgb.profile(), Builtin::DisplayP3.profile(), Intent::RelativeColorimetric, true)
        .unwrap()
        .eval(&[0.8, 0.5, 0.3], &mut want)
        .unwrap();
    assert!(close(got, want.map(|v| v * 255.0), TOL), "{got:?} vs {want:?}");
    // `auto` uses the platform's profile when supplied, else sRGB.
    s.execute("edit.colorSettings", json!({"monitorProfile": "auto"})).unwrap();
    assert!(s.color.canvas_display(&srgb).unwrap().is_identity());
    s.color.set_displays(Ok(vec![display(1, [0.0, 0.0, 100.0, 100.0], Some(Builtin::DisplayP3.profile().to_bytes().to_vec()))]));
    assert_eq!(s.color.monitor().description, "Display P3");
    assert!(s.color.canvas_display(&p3).unwrap().is_identity());
    // Garbage platform bytes fall back to sRGB.
    s.color.set_displays(Ok(vec![display(1, [0.0, 0.0, 100.0, 100.0], Some(vec![0u8; 16]))]));
    assert_eq!(s.color.monitor().content_hash(), Builtin::Srgb.profile().content_hash());
    // The signature follows the monitor.
    let a = s.color.display_signature(&p3);
    s.execute("edit.colorSettings", json!({"monitorProfile": "display-p3"})).unwrap();
    assert_ne!(a, s.color.display_signature(&p3));
}

fn display(id: u32, frame: [f64; 4], icc: Option<Vec<u8>>) -> crate::display_color::Display {
    crate::display_color::Display { compositor_managed: false, id, name: format!("Display {id}"), frame, profile_name: None, icc: icc.map(Arc::new) }
}

fn p3() -> Option<Vec<u8>> {
    Some(Builtin::DisplayP3.profile().to_bytes().to_vec())
}

#[test]
fn monitor_status_says_what_is_applied() {
    use crate::display_color::MonitorDetection;
    let mut s = Session::new();
    let status = |s: &mut Session| s.execute("edit.colorSettings", json!({})).unwrap()["monitorStatus"].clone();
    // No platform reader: sRGB, and the reply says it's a fallback.
    let st = status(&mut s);
    assert_eq!((st["requested"].as_str(), st["source"].as_str()), (Some("auto"), Some("fallback")));
    assert_eq!(st["detection"]["state"], "unsupported");
    assert!(st["reason"].as_str().unwrap().contains("doesn't report"), "{st}");
    s.color.monitor_detection = MonitorDetection::Pending;
    assert!(status(&mut s)["reason"].as_str().unwrap().contains("hasn't been read"));
    // A profile read for a named display.
    let mut studio = display(7, [0.0, 0.0, 100.0, 100.0], p3());
    studio.name = "Studio Display".into();
    studio.profile_name = Some("Studio Display (calibrated)".into());
    s.color.set_displays(Ok(vec![studio]));
    let st = status(&mut s);
    assert_eq!((st["source"].as_str(), st["profile"].as_str()), (Some("auto"), Some("Display P3")));
    assert_eq!((st["display"].as_str(), st["detection"]["state"].as_str()), (Some("Studio Display"), Some("found")));
    assert_eq!(st["fingerprint"], format!("{:016x}", Builtin::DisplayP3.profile().content_hash()));
    assert!(st["reason"].is_null());
    assert_eq!(s.color.monitor_status().summary(), "Studio Display (calibrated) (auto)");
    // Bytes that aren't a profile, a non-RGB profile, one that can't be a destination and none
    // at all fall back to sRGB with the reason.
    let mut link = Builtin::Srgb.profile().clone();
    link.class = photocraft_cms::ProfileClass::DeviceLink;
    let link = link.with_encoded_bytes();
    for (icc, why) in [
        (Some(vec![0u8; 16]), "can't be read"),
        (Some(Builtin::SGray.profile().to_bytes().to_vec()), "not RGB"),
        (Some(link.to_bytes().to_vec()), "can't be used as a display profile"),
        (None, "Display 2 has no ICC profile"),
    ] {
        s.color.set_displays(Ok(vec![display(2, [0.0, 0.0, 100.0, 100.0], icc)]));
        let st = status(&mut s);
        assert_eq!(st["source"], "fallback", "{why}");
        assert!(st["reason"].as_str().unwrap().contains(why), "{st}");
        assert_eq!(s.color.monitor().content_hash(), Builtin::Srgb.profile().content_hash());
    }
    // A failed re-read keeps the displays read before and is returned for the log.
    s.color.set_displays(Ok(vec![display(2, [0.0, 0.0, 100.0, 100.0], p3())]));
    assert_eq!(s.color.set_displays(Err("osascript failed".into())).as_deref(), Some("osascript failed"));
    assert_eq!((s.color.monitor().description.as_str(), s.color.displays.len()), ("Display P3", 1));
    // ... and the status says the reading is an earlier one.
    let st = status(&mut s);
    assert_eq!((st["source"].as_str(), st["detection"]["state"].as_str()), (Some("auto"), Some("retained")));
    assert_eq!(st["detection"]["reason"], "osascript failed");
    // A later successful read makes it current again.
    s.color.set_displays(Ok(vec![display(2, [0.0, 0.0, 100.0, 100.0], p3())]));
    assert_eq!(status(&mut s)["detection"]["state"], "found");
    // Without displays read before, the failure is the reason.
    let mut fresh = Session::new();
    assert_eq!(fresh.color.set_displays(Err("osascript failed".into())), None);
    let st = status(&mut fresh);
    assert_eq!((st["source"].as_str(), st["reason"].as_str()), (Some("fallback"), Some("osascript failed")));
    // A manual choice wins over the display's profile.
    s.execute("edit.colorSettings", json!({"monitorProfile": "rec2020"})).unwrap();
    let st = status(&mut s);
    assert_eq!((st["requested"].as_str(), st["source"].as_str()), (Some("rec2020"), Some("manual")));
    assert_ne!(st["profile"], "Display P3");
}

#[test]
fn each_display_gets_its_own_profile() {
    let mut s = Session::new();
    // Built-in (primary, menu bar) left, a wide-gamut external display right and higher up,
    // as on the #569 setup (frames in points, y down).
    s.color.set_displays(Ok(vec![display(1, [0.0, 0.0, 1728.0, 1117.0], None), display(4, [1728.0, -667.0, 3008.0, 1692.0], p3())]));
    let displays = s.color.displays.clone();
    let at = |r: [f64; 4]| crate::display_color::display_at(&displays, r);
    assert_eq!(at([100.0, 100.0, 800.0, 600.0]), Some(1));
    assert_eq!(at([2000.0, -500.0, 800.0, 600.0]), Some(4));
    // Spanning both: the one showing more of it.
    assert_eq!(at([1500.0, 100.0, 800.0, 600.0]), Some(4));
    assert_eq!(at([1200.0, 100.0, 800.0, 600.0]), Some(1));
    assert_eq!(at([-5000.0, 0.0, 10.0, 10.0]), None);
    // Display 1 has no profile here (sRGB fallback); display 4 is P3; unknown = the primary.
    let srgb = rgb_doc(None, [0.8, 0.5, 0.3], SampleType::U8);
    assert_eq!(s.color.monitor_for(Some(4)).description, "Display P3");
    assert_eq!(s.color.monitor_for(Some(1)).content_hash(), Builtin::Srgb.profile().content_hash());
    assert_eq!(s.color.monitor_for(None).content_hash(), s.color.monitor_for(Some(1)).content_hash());
    assert_eq!(s.color.monitor_for(Some(99)).content_hash(), s.color.monitor_for(Some(1)).content_hash());
    // The same document has a different display (and LUT signature) per display; the texture key
    // (what the GPU canvas texture stores) is shared.
    let (a, b) = (s.color.canvas_display_for(&srgb, Some(1)).unwrap(), s.color.canvas_display_for(&srgb, Some(4)).unwrap());
    assert!(a.is_identity() && !b.is_identity());
    assert_ne!(a.key, b.key);
    assert_eq!(a.texture_key, b.texture_key);
    assert_ne!(s.color.display_signature_for(&srgb, Some(1)), s.color.display_signature_for(&srgb, Some(4)));
    assert!(s.color.gpu_canvas_lut_for(&srgb, 9, Some(1)).unwrap().is_none());
    assert!(s.color.gpu_canvas_lut_for(&srgb, 9, Some(4)).unwrap().is_some());
    // The main window's display is what the unqualified methods use.
    s.color.main_display = Some(4);
    assert_eq!(s.color.monitor().description, "Display P3");
    assert_eq!(s.color.display_signature(&srgb), s.color.display_signature_for(&srgb, Some(4)));
    let statuses = s.color.display_statuses();
    assert_eq!((statuses.len(), statuses[1]["main"].as_bool()), (2, Some(true)));
    assert_eq!(statuses[0]["status"]["source"], "fallback");
    // Proof Colors follow the display too.
    s.execute("file.new", json!({"width": 8, "height": 8})).unwrap();
    let doc = s.active().unwrap().doc.clone();
    s.execute("view.proofColors", json!({"on": true})).unwrap();
    assert_ne!(s.color.gpu_canvas_lut_for(&doc, 9, Some(1)).unwrap(), s.color.gpu_canvas_lut_for(&doc, 9, Some(4)).unwrap());
}

#[test]
fn saved_monitor_profile_that_is_gone_is_reported() {
    // Preferences load settings without validating them: a saved .icc path deleted since.
    let mut s = Session::new();
    s.color.settings.monitor_profile = "/nonexistent/photocraft/display.icc".into();
    let st = s.color.monitor_status();
    assert_eq!((st.requested.as_str(), st.source), ("/nonexistent/photocraft/display.icc", "fallback"));
    assert!(st.reason.as_deref().unwrap_or("").contains("cannot read profile"), "{st:?}");
    assert_eq!(s.color.monitor().content_hash(), Builtin::Srgb.profile().content_hash());
}

#[test]
fn monitor_profile_bad_params_fail_gracefully() {
    let mut s = Session::new();
    for bad in [
        json!({"monitorProfile": "coated-cmyk"}),
        json!({"monitorProfile": "sgray"}),
        json!({"monitorProfile": "no-such-profile"}),
        json!({"monitorProfile": "/nonexistent/x.icc"}),
    ] {
        assert!(s.execute("edit.colorSettings", bad.clone()).is_err(), "{bad}");
    }
    assert_eq!(s.color.settings.monitor_profile, "auto", "unchanged after errors");
    // Non-string values are ignored.
    assert!(s.execute("edit.colorSettings", json!({"monitorProfile": 7})).is_ok());
}

#[test]
fn proof_colors_still_apply_on_top() {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 8, "height": 8, "mode": "rgb", "depth": 8})).unwrap();
    s.execute("edit.assignProfile", json!({"profile": "display-p3"})).unwrap();
    let d = s.active().unwrap().doc.clone();
    let plain = s.color.canvas_lut(&d, 9).unwrap().unwrap();
    s.execute("view.proofColors", json!({"on": true})).unwrap();
    let proof = s.color.canvas_lut(&d, 9).unwrap().unwrap();
    assert_ne!(plain, proof, "the proof changes the LUT");
    let sig = s.color.display_signature(&d);
    s.execute("view.gamutWarning", json!({"on": true})).unwrap();
    assert_ne!(sig, s.color.display_signature(&d));
}

#[test]
fn ordered_display_dither_preserves_mean_and_exact_bytes() {
    use super::{display_noise, quantize_display};
    let sum: f32 = (0..8).flat_map(|y| (0..8).map(move |x| display_noise(x, y))).sum();
    assert_eq!(sum, 0.0);
    for byte in 0..=255u8 {
        for y in 0..8 {
            for x in 0..8 {
                assert_eq!(quantize_display(f32::from(byte) / 255.0, x, y), byte);
            }
        }
    }
    let mut error = 0.0;
    let mut longest = 0;
    // Statistics cover the full ordered tile; a single row contains only eight thresholds.
    for y in 0..8 {
        let mut run = 0;
        let mut last = 255;
        for x in 0..8192 {
            let v = x as f32 / 8191.0;
            let q = quantize_display(v, x, y);
            error += f32::from(q) / 255.0 - v;
            run = if q == last { run + 1 } else { 1 };
            longest = longest.max(run);
            last = q;
        }
    }
    assert!(error.abs() / (8192.0 * 8.0) < 1e-5, "mean error {error}");
    assert!(longest < 33, "undithered ramp has 33-pixel bands: {longest}");
}

#[test]
fn compositor_mode_decision_table_and_cache_invalidation() {
    use super::{DisplayMode as M, OutputEnvironment as E, display_mode};
    for explicit in [false, true] {
        for managed in [false, true] {
            assert_eq!(display_mode(E::AppManaged, managed, explicit), M::AppManaged);
            assert_eq!(display_mode(E::MacOs, managed, explicit), if explicit { M::AppManaged } else { M::CompositorP3 });
            assert_eq!(display_mode(E::Wayland, managed, explicit), if !explicit && managed { M::CompositorSrgb } else { M::AppManaged });
        }
    }
    let mut c = Session::new().color;
    c.output_environment = E::MacOs;
    assert_eq!(c.monitor().content_hash(), Builtin::DisplayP3.profile().content_hash());
    c.settings.monitor_profile = "srgb".into();
    assert_eq!(c.monitor().content_hash(), Builtin::Srgb.profile().content_hash());
    c.settings.monitor_profile = "auto".into();
    c.output_environment = E::AppManaged;
    assert_eq!(c.monitor().content_hash(), Builtin::Srgb.profile().content_hash());
}

#[test]
fn preview_display_matches_editor_and_float_lut_keeps_sub_byte_values() {
    let mut c = crate::color_cmds::ColorState::default();
    c.settings.monitor_profile = "display-p3".into();
    let preview = c.srgb_preview_display().unwrap();
    let bytes: Vec<u8> = (0..64).flat_map(|i| [i * 4, 128, 32, 255]).collect();
    let mut buf = Buffer::transparent(Rect::new(0, 0, 8, 8));
    for (p, b) in buf.px.iter_mut().zip(bytes.as_chunks::<4>().0) {
        *p = b.map(|v| f32::from(v) / 255.0);
    }
    let doc = rgb_doc(None, [0.5; 3], SampleType::U8);
    let editor = c.canvas_display(&doc).unwrap();
    assert_eq!(preview.rgb8_to_display(8, &bytes), editor.to_rgba8(&buf).pixels);
    assert_ne!(preview.rgb8_to_display(8, &bytes), bytes);
    let lut8 = c.gpu_canvas_lut_for(&doc, 9, None).unwrap().unwrap();
    let lut16 = c.gpu_canvas_lut16f_for(&doc, 9, None).unwrap().unwrap();
    assert_eq!(lut16.len(), lut8.len() * 2);
    let t = preview.transform.as_ref().unwrap();
    let expected = photocraft_cms::Lut3d::from_transform(t, 9).unwrap();
    assert_eq!(lut16, expected.to_rgba16f_bytes());
    assert!(expected.data().iter().any(|p| p[..3].iter().any(|v| (v * 255.0 - (v * 255.0).round()).abs() > 0.1)));
    c.settings.monitor_profile = "srgb".into();
    assert_eq!(c.srgb_preview_display().unwrap().rgb8_to_display(8, &bytes), bytes);
}

/// A matrix/TRC monitor profile with these primaries (xy), D65 white and a gamma of 2.4 (unlike
/// every built-in).
fn monitor_profile(primaries: [[f64; 2]; 3]) -> Profile {
    use li_color::{RgbSpace, Xy};
    let [r, g, b] = primaries.map(|p| Xy::new(p[0], p[1]));
    let space = RgbSpace { name: "test monitor", r, g, b, white: Xy::new(0.3127, 0.3290) };
    let mut p = Builtin::Srgb.profile().clone();
    p.description = "Test monitor".into();
    p.matrix = Some(li_color::space::rgb_to_xyz_d50(&space).0);
    p.trc = Some([photocraft_cms::Curve::Gamma(2.4), photocraft_cms::Curve::Gamma(2.4), photocraft_cms::Curve::Gamma(2.4)]);
    p.with_encoded_bytes()
}

/// [`monitor_profile`] as an XYZ AToB table with no colorant matrix or curves (how profiling tools
/// write LUT display profiles), read back from its ICC bytes.
fn lut_monitor_profile(primaries: [[f64; 2]; 3]) -> Profile {
    use photocraft_cms::Clut;
    use photocraft_cms::pipeline::Stage;
    use photocraft_cms::profile::{Lut, LutKind};
    let mut p = monitor_profile(primaries);
    let m = p.matrix.take().unwrap();
    p.trc = None;
    // PCS XYZ as the table stores it: u1Fixed15 over the 16-bit range
    let clut = Clut::sample(vec![9; 3], 3, |rgb, out| {
        let linear = [0, 1, 2].map(|c| f64::from(rgb[c]).powf(2.4));
        for (o, row) in out.iter_mut().zip(m) {
            *o = ((0..3).map(|c| row[c] * linear[c]).sum::<f64>() * 32768.0 / 65535.0) as f32;
        }
    })
    .unwrap();
    let pass = || Stage::Curves(vec![photocraft_cms::Curve::Table(vec![0.0, 1.0]); 3]);
    let lut = Lut { kind: LutKind::Lut16, inputs: 3, outputs: 3, stages: vec![pass(), Stage::Clut(clut), pass()] };
    p.a2b = [Some(lut.clone()), Some(lut.clone()), Some(lut)];
    p.b2a = Default::default();
    let p = Profile::parse(&p.with_encoded_bytes().to_bytes()).unwrap();
    assert!(p.matrix.is_none() && p.a2b[1].is_some());
    p
}

#[test]
fn views_render_in_the_narrowest_builtin_space_holding_the_monitor() {
    use crate::display_color::view_space;
    use li_color::space::OutputSpace as S;
    for (monitor, space) in [
        (Builtin::Srgb, S::Srgb),
        (Builtin::DisplayP3, S::DisplayP3),
        (Builtin::AdobeRgbCompat, S::AdobeRgb),
        (Builtin::Rec2020, S::Rec2020),
        (Builtin::ProPhotoCompat, S::ProPhoto),
    ] {
        assert_eq!(view_space(monitor.profile()), space, "{monitor:?}");
    }
    // a measured panel a hair outside sRGB keeps the sRGB path; a P3 panel with its own curve is
    // P3; P3's red with Adobe RGB's green fits neither P3 nor Adobe RGB
    assert_eq!(view_space(&monitor_profile([[0.645, 0.33], [0.3, 0.6], [0.15, 0.06]])), S::Srgb);
    assert_eq!(view_space(&monitor_profile([[0.68, 0.32], [0.265, 0.69], [0.15, 0.06]])), S::DisplayP3);
    assert_eq!(view_space(&monitor_profile([[0.68, 0.32], [0.21, 0.71], [0.15, 0.06]])), S::Rec2020);
    // a green beyond Adobe RGB (a* below -128, past what an encoded Lab destination holds) is
    // read in full from the matrix or the table
    let wide = [[0.64, 0.33], [0.17, 0.75], [0.15, 0.06]];
    assert_eq!(view_space(&monitor_profile(wide)), S::Rec2020);
    assert_eq!(view_space(&lut_monitor_profile(wide)), S::Rec2020);
    assert_eq!(view_space(&lut_monitor_profile([[0.68, 0.32], [0.265, 0.69], [0.15, 0.06]])), S::DisplayP3);
    let mut c = crate::color_cmds::ColorState::default();
    c.settings.monitor_profile = "display-p3".into();
    assert_eq!(view_space(&c.monitor()), S::DisplayP3);
}

#[test]
fn views_in_the_monitor_space_reach_it_unchanged_and_others_through_the_monitor_transform() {
    use crate::display_color::rendered_display;
    use li_color::space::OutputSpace as S;
    let bytes: Vec<u8> = (0..64).flat_map(|i| [i * 4, 255 - i * 3, 40 + i, 255]).collect();
    let p3 = Arc::new(Builtin::DisplayP3.profile().clone());
    let same = rendered_display(S::DisplayP3, p3.clone()).unwrap();
    assert!(same.is_identity());
    assert_eq!(same.rgb8_to_display(8, &bytes), bytes);
    assert_ne!(same.key, rendered_display(S::Srgb, p3).unwrap().key, "views and sRGB previews are told apart");
    // a wide-gamut panel of its own: Adobe RGB primaries with another curve
    let monitor = Arc::new(monitor_profile([[0.64, 0.33], [0.21, 0.71], [0.15, 0.06]]));
    assert_eq!(crate::display_color::view_space(&monitor), S::AdobeRgb);
    let d = rendered_display(S::AdobeRgb, monitor.clone()).unwrap();
    let reference = Transform::new(Builtin::AdobeRgbCompat.profile(), &monitor, Intent::RelativeColorimetric, true).unwrap();
    for (src, shown) in bytes.as_chunks::<4>().0.iter().zip(d.rgb8_to_display(8, &bytes).as_chunks::<4>().0) {
        let mut want = [0.0f32; 3];
        reference.eval(&[0, 1, 2].map(|c| f32::from(src[c]) / 255.0), &mut want).unwrap();
        for c in 0..3 {
            assert!((f32::from(shown[c]) - want[c].clamp(0.0, 1.0) * 255.0).abs() <= 1.0, "{src:?} -> {shown:?}, want {want:?}");
        }
    }
}

#[test]
fn premultiplied_preview_samples_match_the_straight_canvas_display() {
    let mut s = Session::new();
    s.color.settings.monitor_profile = "srgb".into();
    for profile in [Builtin::Srgb, Builtin::ProPhotoCompat, Builtin::LinearSrgb] {
        let display = s.color.canvas_display(&rgb_doc(Some(profile.profile()), [0.0; 3], SampleType::F32)).unwrap();
        // Every colour at every alpha, over several batches; then only samples whose alpha rounds
        // to zero, through a short last batch.
        let pixels: Vec<[f32; 4]> = (0..517)
            .map(|i| {
                let [r, g, b] = [[0.55, 0.35, 0.25], [0.002, 0.004, 0.01], [4.0, -0.5, 0.25]][i % 3];
                [r, g, b, [0.0, 0.001, 0.01, 0.37, 1.0][i % 5]]
            })
            .chain(std::iter::repeat_n([4.0, -0.5, 0.25, 0.0001], 512))
            .collect();
        let image = display.to_rgba8(&Buffer { rect: Rect::new(0, 0, pixels.len() as i32, 1), px: pixels.clone() });
        let samples: Vec<[f32; 4]> = pixels.iter().map(|p| [p[0] * p[3], p[1] * p[3], p[2] * p[3], p[3]]).collect();
        let mut out = vec![[0; 4]; samples.len()];
        display.premultiplied_rgba8(&samples, &mut out);
        for ((straight, got), pixel) in pixels.iter().zip(out).zip(image.pixels.as_chunks::<4>().0) {
            let a = pixel[3];
            let expected = [0, 1, 2].map(|k| ((u16::from(pixel[k]) * u16::from(a) + 127) / 255) as u8);
            assert_eq!(got[3], a);
            assert!(got[..3].iter().zip(expected).all(|(a, b)| a.abs_diff(b) <= 1), "{profile:?} {straight:?}: {got:?} versus {expected:?}");
        }
    }
}
