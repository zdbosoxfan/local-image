//! Dodge in a 32-bit document tones the linear values it holds with the reference's curve at the
//! measured setting and keeps light above white (#12687); 8- and 16-bit documents keep their
//! results.

use super::dodge_burn_float;
use crate::Session;
use li_color::transfer::{linear_to_srgb, srgb_to_linear};
use photocraft_algo::retouch::{ToneRange, dodge_burn};
use photocraft_cms::Builtin;
use serde_json::{Value, json};

/// The reference's test colours (8-bit RGB): grey 32, 128 and 224, red, skin and pastel.
const PATCHES: [[u8; 3]; 6] = [[32, 32, 32], [128, 128, 128], [224, 224, 224], [200, 40, 40], [220, 170, 140], [180, 200, 230]];
const SIDE: i32 = 60;

/// An RGB document of `PATCHES` side by side at `depth` bits; a 32-bit one holds their linear
/// values in a Linear sRGB document, as the reference's does.
fn patches(depth: u32) -> Session {
    patches_in(depth, (depth == 32).then_some(Builtin::LinearSrgb))
}

/// An RGB document of `PATCHES` side by side at `depth` bits, tagged with `profile`; Linear sRGB
/// holds their linear values, any other profile and an untagged document the encoded ones.
fn patches_in(depth: u32, profile: Option<Builtin>) -> Session {
    let linear = profile == Some(Builtin::LinearSrgb);
    let mut s = Session::new();
    s.execute("file.new", json!({"width": SIDE * PATCHES.len() as i32, "height": SIDE, "depth": depth, "mode": "rgb"})).unwrap();
    s.edit("patches", |doc, active| {
        if let Some(profile) = profile {
            doc.icc_profile = Some(profile.profile().to_bytes());
        }
        let b = doc.bounds();
        let surf = doc.layer_mut(active.unwrap()).unwrap().surface_mut().unwrap();
        let fmt = surf.format();
        let mut data = Vec::new();
        for _ in b.y0..b.y1 {
            for x in b.x0..b.x1 {
                let c = PATCHES[(x / SIDE) as usize].map(|v| f32::from(v) / 255.0).map(|v| if linear { srgb_to_linear(v) } else { v });
                data.extend(photocraft_raster::from_rgba(&fmt, [c[0], c[1], c[2], 1.0]));
            }
        }
        surf.write_region(b, &data);
        Ok(())
    })
    .unwrap();
    s
}

fn rgb(s: &Session, x: i32, y: i32) -> [f32; 3] {
    let d = s.active().unwrap();
    let p = d.doc.layer(d.active_layer.unwrap()).unwrap().surface().unwrap().rgba(x, y);
    [p[0], p[1], p[2]]
}

/// One Dodge click (default Midtones, Protect Tones, 50 %, plus `extra`) with a hard 40 px tip on
/// each patch's centre; the stored values there.
fn dodge_each(s: &mut Session, extra: Value) -> Vec<[f32; 3]> {
    (0..PATCHES.len() as i32)
        .map(|i| {
            let (x, y) = (i * SIDE + SIDE / 2, SIDE / 2);
            let mut p = json!({"points": [[x, y]], "size": 40, "hardness": 100});
            if let (Some(p), Some(e)) = (p.as_object_mut(), extra.as_object()) {
                p.extend(e.clone());
            }
            s.execute("paint.dodge", p).unwrap();
            rgb(s, x, y)
        })
        .collect()
}

/// Fill the first patch with the linear colour `c`.
fn fill_first(s: &mut Session, c: [f32; 3]) {
    s.edit("bright", |doc, active| {
        let surf = doc.layer_mut(active.unwrap()).unwrap().surface_mut().unwrap();
        let r = photocraft_geom::Rect::new(0, 0, SIDE, SIDE);
        let px = photocraft_raster::from_rgba(&surf.format(), [c[0], c[1], c[2], 1.0]);
        surf.write_region(r, &px.repeat((SIDE * SIDE) as usize));
        Ok(())
    })
    .unwrap();
}

/// A 32-bit document's linear values as 8-bit RGB, as the reference reads them.
fn as_8bit(c: [f32; 3]) -> [i32; 3] {
    c.map(|v| (linear_to_srgb(v).clamp(0.0, 1.0) * 255.0).round() as i32)
}

#[test]
fn dodge_tones_linear_values_in_32_bit() {
    // Measured in the reference: one default click in a 32-bit RGB document, read as 8-bit.
    let expected = [[32, 32, 32], [134, 134, 134], [230, 230, 230], [210, 40, 40], [227, 177, 147], [191, 209, 235]];
    let mut s = patches(32);
    let got: Vec<_> = dodge_each(&mut s, json!({})).into_iter().map(as_8bit).collect();
    for ((g, e), p) in got.iter().zip(expected).zip(PATCHES) {
        assert!(g.iter().zip(e).all(|(g, e)| (g - e).abs() <= 2), "32-bit Dodge of {p:?}: got {g:?}, expected {e:?} (+-2); all: {got:?}");
    }
}

#[test]
fn dodge_in_a_32_bit_srgb_document_does_not_take_the_linear_curve() {
    // A 32-bit document made as one holds encoded values in its sRGB profile (only
    // image.mode.bits32 decodes them), so the linear Midtones curve must not run on them.
    let mut s8 = patches(8);
    let want: Vec<_> = dodge_each(&mut s8, json!({})).into_iter().map(|c| c.map(|v| (v * 255.0).round() as i32)).collect();
    let mut s = patches_in(32, Some(Builtin::Srgb));
    let got: Vec<_> = dodge_each(&mut s, json!({})).into_iter().map(|c| c.map(|v| (v * 255.0).round() as i32)).collect();
    // Before the gate fix: grey 128 -> 143 (linear curve on gamma values); 8-bit gives 161.
    for (g, w) in got.iter().zip(&want) {
        assert!(g.iter().zip(w).all(|(g, w)| (g - w).abs() <= 1), "32-bit sRGB Dodge got {got:?}, the sRGB document's curve gives {want:?}");
    }
}

#[test]
fn dodge_in_a_document_converted_to_32_bits_takes_the_linear_curve() {
    // The conversion stores linear light, so the values measured in the reference apply.
    let expected = [[32, 32, 32], [134, 134, 134], [230, 230, 230], [210, 40, 40], [227, 177, 147], [191, 209, 235]];
    let mut s = patches(8);
    s.execute("image.mode.bits32", json!({})).unwrap();
    let got: Vec<_> = dodge_each(&mut s, json!({})).into_iter().map(as_8bit).collect();
    for (g, e) in got.iter().zip(expected) {
        assert!(g.iter().zip(e).all(|(g, e)| (g - e).abs() <= 2), "converted Dodge: got {got:?}, expected {expected:?} (+-2)");
    }
}

#[test]
fn dodge_keeps_8_and_16_bit_results() {
    // One click tones each pixel once, to the full Exposure under a hard tip (upstream pins the same).
    let mut s = patches(8);
    let got: Vec<_> = dodge_each(&mut s, json!({})).into_iter().map(|c| c.map(|v| (v * 255.0).round() as u16)).collect();
    assert_eq!(got, [[46, 46, 46], [161, 161, 161], [228, 228, 228], [255, 65, 65], [242, 187, 154], [191, 212, 244]]);
    let mut s = patches(16);
    let got: Vec<_> = dodge_each(&mut s, json!({})).into_iter().map(|c| c.map(|v| (v * 65535.0).round() as u16)).collect();
    assert_eq!(got, [[11825, 11825, 11825], [41392, 41392, 41392], [58654, 58654, 58654], [65535, 16658, 16658], [62104, 47989, 39521], [49139, 54599, 62789]]);
}

#[test]
fn dodge_keeps_todays_curve_for_colours_in_range_in_32_bit() {
    // Only light above white leaves the gamma curve; every other colour gets today's result.
    let colours = [[0.0, 0.0, 0.0], [0.05, 0.4, 0.9], [0.5, 0.5, 0.5], [1.0, 1.0, 1.0], [0.8, 0.16, 0.16], [1.0, 0.0, 0.3]];
    for c in colours {
        for range in [ToneRange::Shadows, ToneRange::Midtones, ToneRange::Highlights] {
            for (e, burn, protect) in [(0.25, false, true), (0.5, true, true), (1.0, false, false), (0.8, true, false)] {
                assert_eq!(
                    dodge_burn_float(c, e, range, burn, protect),
                    dodge_burn(c, e, range, burn, protect),
                    "{c:?} {range:?} {e} burn {burn} protect {protect}"
                );
            }
        }
    }
}

#[test]
fn dodge_keeps_todays_curve_at_unmeasured_exposures_in_32_bit() {
    // Only 50 % was measured in 32-bit; other exposures keep the gamma curve with Protect Tones'
    // luma scaling, run on the stored values.
    for exposure in [25, 100] {
        let mut s = patches(32);
        let before: Vec<_> = (0..PATCHES.len() as i32).map(|i| rgb(&s, i * SIDE + SIDE / 2, SIDE / 2)).collect();
        let got = dodge_each(&mut s, json!({"exposure": exposure}));
        for (g, o) in got.iter().zip(before) {
            let e = dodge_burn(o, exposure as f32 / 100.0, ToneRange::Midtones, false, true);
            assert!(g.iter().zip(e).all(|(g, e)| (g - e).abs() < 1e-5), "{exposure} % Dodge of {o:?}: got {g:?}, today's curve gives {e:?}");
        }
    }
}

#[test]
fn dodge_leaves_light_above_white_as_it_was_at_the_measured_setting_in_32_bit() {
    let mut s = patches(32);
    fill_first(&mut s, [4.0, 1.5, 0.2]);
    let c = dodge_each(&mut s, json!({}))[0];
    assert_eq!([c[0], c[1]], [4.0, 1.5], "light above white must stay as it was: {c:?}");
    assert!(c[2] > 0.2, "the in-range channel is still dodged: {c:?}");
}

#[test]
fn dodge_keeps_light_above_white_in_32_bit() {
    // Gamut compression pulled every channel of (4.0, 1.5, 0.2) to 1.0.
    for extra in [json!({}), json!({"exposure": 100}), json!({"range": "shadows"}), json!({"range": "highlights"}), json!({"protectTones": false})] {
        let mut s = patches(32);
        fill_first(&mut s, [4.0, 1.5, 0.2]);
        let c = dodge_each(&mut s, extra.clone())[0];
        assert!(c[0] >= 4.0 && c[1] >= 1.5, "Dodge with {extra} clipped light above white: {c:?}");
    }
    let mut s = Session::new();
    s.execute("file.new", json!({"width": SIDE, "height": SIDE, "depth": 32, "mode": "gray"})).unwrap();
    s.edit("bright", |doc, active| {
        let surf = doc.layer_mut(active.unwrap()).unwrap().surface_mut().unwrap();
        let px = photocraft_raster::from_rgba(&surf.format(), [2.0, 2.0, 2.0, 1.0]);
        surf.write_region(photocraft_geom::Rect::new(0, 0, SIDE, SIDE), &px.repeat((SIDE * SIDE) as usize));
        Ok(())
    })
    .unwrap();
    let before = rgb(&s, SIDE / 2, SIDE / 2)[0];
    assert!(before > 1.0, "{before}");
    s.execute("paint.dodge", json!({"points": [[SIDE / 2, SIDE / 2]], "size": 40, "hardness": 100})).unwrap();
    let after = rgb(&s, SIDE / 2, SIDE / 2)[0];
    assert!(after >= before, "32-bit Grayscale Dodge clipped {before} to {after}");
}

#[test]
fn dodge_keeps_light_above_white_when_luma_is_not_positive_in_32_bit() {
    // A channel above white next to a negative one: luma <= 0, so Protect Tones can't scale the
    // colour by luma. It takes the per-channel curve instead and keeps the light above white.
    // 50 % takes the linear Midtones curve, which leaves light above white untouched.
    for exposure in [25, 100] {
        for o in [[1.2f32, -0.7, 0.2], [1.01, -0.52, 0.02]] {
            let click = |protect: bool| {
                let mut s = patches(32);
                fill_first(&mut s, o);
                assert_eq!(rgb(&s, SIDE / 2, SIDE / 2), o);
                dodge_each(&mut s, json!({"exposure": exposure, "protectTones": protect}))[0]
            };
            let c = click(true);
            assert!(c[0] >= o[0], "{exposure} % Dodge of {o:?} clipped light above white: {c:?}");
            let e = click(false);
            assert!(c.iter().zip(e).all(|(c, e)| (c - e).abs() < 1e-5), "{exposure} % Dodge of {o:?}: got {c:?}, the per-channel curve gives {e:?}");
            for range in [ToneRange::Shadows, ToneRange::Midtones, ToneRange::Highlights] {
                let k = exposure as f32 / 100.0;
                assert_eq!(dodge_burn_float(o, k, range, false, true), dodge_burn(o, k, range, false, false));
            }
        }
    }
}

#[test]
fn dodge_keeps_tones_in_order_in_32_bit() {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 256, "height": 8, "depth": 32, "mode": "rgb"})).unwrap();
    s.edit("ramp", |doc, active| {
        doc.icc_profile = Some(Builtin::LinearSrgb.profile().to_bytes());
        let surf = doc.layer_mut(active.unwrap()).unwrap().surface_mut().unwrap();
        let fmt = surf.format();
        let data: Vec<f32> = (0..8).flat_map(|_| (0..256).flat_map(|x| photocraft_raster::from_rgba(&fmt, [x as f32 / 255.0; 4]))).collect();
        surf.write_region(photocraft_geom::Rect::new(0, 0, 256, 8), &data);
        Ok(())
    })
    .unwrap();
    s.execute("paint.dodge", json!({"points": [[-20, 4], [276, 4]], "size": 40, "hardness": 100})).unwrap();
    let row: Vec<f32> = (0..256).map(|x| rgb(&s, x, 4)[0]).collect();
    assert!(row.windows(2).all(|w| w[1] >= w[0]), "{row:?}");
    assert!(row.iter().all(|v| (0.0..=1.0).contains(v)) && row[0] == 0.0 && row[255] == 1.0, "{row:?}");
}
