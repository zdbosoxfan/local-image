use super::*;
use photocraft_cms::{Builtin, Transform};
use photocraft_color::ColorMode;

const DEPTHS: [u64; 3] = [8, 16, 32];

fn session(w: u32, h: u32, depth: u64, mode: &str) -> Session {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": w, "height": h, "depth": depth, "mode": mode})).unwrap();
    s
}

#[test]
fn a_hugely_scaled_clone_source_is_refused_before_the_dense_read() {
    use crate::presets::clone_source::Mapping;
    let s = session(32, 24, 8, "rgb");
    let d = s.active().unwrap();
    let id = d.active_layer.unwrap();
    let surf = d.doc.layer(id).unwrap().surface().unwrap();
    let which = sample_layers(&json!({"sampleLayer": "current"}), "paint.cloneStamp").unwrap();
    // 1000x: a 100 x 100 destination asks for a 100000 x 100000 source window.
    let map = Mapping { source: (0.0, 0.0), anchor: (0.0, 0.0), m: [1000.0, 0.0, 0.0, 1000.0] };
    assert!(clone_sample(&d.doc, Some(id), surf, which, &clone_sampling::CloneFrom::default(), Rect::new(0, 0, 100, 100), &map, "paint.cloneStamp").is_err());
}

/// Straight RGBA of the active layer at a pixel.
fn rgba(s: &Session, x: i32, y: i32) -> [f32; 4] {
    let d = s.active().unwrap();
    d.doc.layer(d.active_layer.unwrap()).unwrap().surface().unwrap().rgba(x, y)
}

fn paint_layer(s: &mut Session, f: impl Fn(i32, i32) -> [f32; 4]) {
    s.edit("setup", |doc, active| {
        let b = doc.bounds();
        let surf = doc.layer_mut(active.unwrap()).unwrap().surface_mut().unwrap();
        let fmt = surf.format();
        let mut data = Vec::new();
        for y in b.y0..b.y1 {
            for x in b.x0..b.x1 {
                data.extend(photocraft_raster::from_rgba(&fmt, f(x, y)));
            }
        }
        surf.write_region(b, &data);
        Ok(())
    })
    .unwrap();
}

fn tol(depth: u64) -> f32 {
    if depth == 8 { 1.0 / 255.0 + 1e-4 } else { 1e-3 }
}

/// A smooth colour gradient plus deterministic fine noise.
fn texture(x: i32, y: i32) -> [f32; 4] {
    let n = ((x.wrapping_mul(73_856_093) ^ y.wrapping_mul(19_349_663)) as u32 % 1000) as f32 / 1000.0 * 0.06 - 0.03;
    [0.3 + 0.004 * x as f32 + n, 0.5 + 0.003 * y as f32 + n, 0.45 + n, 1.0]
}

#[test]
fn clone_stamp_copies_exactly_at_all_depths() {
    for depth in DEPTHS {
        let mut s = session(96, 64, depth, "rgb");
        paint_layer(&mut s, |x, y| [x as f32 / 96.0, y as f32 / 64.0, ((x * 7 + y * 3) % 11) as f32 / 11.0, 1.0]);
        let r = s.execute("paint.cloneStamp", json!({"points": [[60, 30], [80, 30]], "source": [20, 20], "size": 10, "hardness": 100})).unwrap();
        assert_eq!(r["offset"], json!([-40, -10]));
        assert!(r["nextSource"].is_null(), "aligned keeps the offset");
        for x in [60, 70, 80] {
            let (got, want) = (rgba(&s, x, 30), rgba(&s, x - 40, 20));
            for c in 0..4 {
                assert!((got[c] - want[c]).abs() <= tol(depth), "depth {depth} x {x}: {got:?} vs {want:?}");
            }
        }
        // Outside the brush untouched.
        let far = rgba(&s, 70, 50);
        assert!((far[0] - 70.0 / 96.0).abs() <= tol(depth) && (far[1] - 50.0 / 64.0).abs() <= tol(depth));
        // One undo step.
        assert!(s.undo());
        assert!((rgba(&s, 70, 30)[1] - 30.0 / 64.0).abs() <= tol(depth));
    }
}

#[test]
fn retouch_rejects_brushes_larger_than_the_raster_budget() {
    let mut s = session(32, 32, 8, "rgb");
    let result = s.execute("paint.dodge", json!({"points": [[10, 10]], "size": 1e30}));
    assert!(result.is_err(), "retouch must reject an oversized brush before footprint allocation");
}

#[test]
fn clone_stamp_samples_pre_stroke_state_and_non_aligned_returns_source() {
    let mut s = session(80, 20, 16, "rgb");
    paint_layer(&mut s, |x, _| [x as f32 / 80.0, 0.0, 0.0, 1.0]);
    // Source 4 px to the right of the stroke start, stroke runs right: without pre-stroke sampling the
    // stroke would re-clone its own output and smear.
    let r = s.execute("paint.cloneStamp", json!({"points": [[10, 10], [50, 10]], "source": [14, 10], "size": 6, "hardness": 100, "aligned": false})).unwrap();
    assert_eq!(r["nextSource"], json!([14.0, 10.0]));
    for x in [20, 30, 45] {
        assert!((rgba(&s, x, 10)[0] - (x + 4) as f32 / 80.0).abs() < 1e-3, "x {x}");
    }
    assert!(s.execute("paint.cloneStamp", json!({"points": [[1, 1]]})).is_err(), "source is required");
    // An explicit offset works too.
    s.execute("paint.cloneStamp", json!({"points": [[70, 10]], "offset": [-60, 0], "size": 4, "hardness": 100})).unwrap();
    assert!((rgba(&s, 70, 10)[0] - 14.0 / 80.0).abs() < 1e-3, "samples the current state (x=10 was cloned from x=14)");
}

#[test]
fn clone_stamp_sample_all_layers_onto_empty_layer_and_opacity() {
    let mut s = session(64, 32, 8, "rgb");
    paint_layer(&mut s, |x, _| if x < 32 { [1.0, 0.0, 0.0, 1.0] } else { [1.0, 1.0, 1.0, 1.0] });
    s.execute("layer.new.layer", json!({})).unwrap();
    // Current layer is empty: sampling "current" clones transparency (a no-op) …
    s.execute("paint.cloneStamp", json!({"points": [[48, 16]], "source": [16, 16], "size": 8, "hardness": 100})).unwrap();
    assert_eq!(rgba(&s, 48, 16)[3], 0.0);
    // … sampling all layers clones the visible red.
    s.execute("paint.cloneStamp", json!({"points": [[48, 16]], "source": [16, 16], "size": 8, "hardness": 100, "sampleLayer": "all"})).unwrap();
    let p = rgba(&s, 48, 16);
    assert!(p[0] > 0.99 && p[1] < 0.01 && p[3] > 0.99, "{p:?}");
    // currentAndBelow on the bottom layer ignores layers above.
    s.execute("paint.cloneStamp", json!({"points": [[40, 5]], "source": [8, 5], "size": 4, "hardness": 100, "opacity": 50, "sampleLayer": "currentAndBelow"}))
        .unwrap();
    let p = rgba(&s, 40, 5);
    assert!((p[3] - 0.5).abs() < 0.02, "opacity 50 → half alpha {p:?}");
    assert!(s.execute("paint.cloneStamp", json!({"points": [[1, 1]], "source": [0, 0], "sampleLayer": "nope"})).is_err());
}

#[test]
fn clone_stamp_respects_selection_and_cmyk() {
    let mut s = session(64, 32, 8, "cmyk");
    paint_layer(&mut s, |x, _| if x < 32 { [0.0, 0.0, 1.0, 1.0] } else { [1.0, 1.0, 0.0, 1.0] });
    s.execute("select.rect", json!({"x": 40, "y": 0, "width": 8, "height": 32})).unwrap();
    s.execute("paint.cloneStamp", json!({"points": [[36, 16], [56, 16]], "offset": [-30, 0], "size": 8, "hardness": 100})).unwrap();
    // CMYK pixels display through the CMYK profile, so sRGB blue/yellow come back as their
    // (less saturated) in-gamut CMYK equivalents.
    let (inside, outside) = (rgba(&s, 44, 16), rgba(&s, 52, 16));
    assert!(inside[2] > inside[0] + 0.2, "inside the selection: cloned blue {inside:?}");
    assert!(outside[2] < 0.3 && outside[0] > 0.8, "outside the selection: untouched yellow {outside:?}");
}

#[test]
fn healing_brush_takes_destination_colour_and_source_texture() {
    for depth in [8u64, 32] {
        let mut s = session(128, 64, depth, "rgb");
        // Left: dark blue with strong vertical stripes (the texture); right: flat light orange.
        paint_layer(&mut s, |x, _| {
            if x < 64 {
                let t = if (x / 3) % 2 == 0 { 0.08 } else { -0.08 };
                [0.1 + t + 0.1, 0.15 + t + 0.1, 0.5 + t, 1.0]
            } else {
                [0.9, 0.6, 0.3, 1.0]
            }
        });
        s.execute("paint.healingBrush", json!({"points": [[96, 32]], "source": [32, 32], "size": 30, "hardness": 100})).unwrap();
        // Inside the healed disc: mean ≈ destination colour, variance ≈ source texture.
        let pts: Vec<(i32, i32)> = (-8..=8).flat_map(|dy| (-8..=8).map(move |dx| (96 + dx, 32 + dy))).collect();
        let vals: Vec<[f32; 4]> = pts.iter().map(|&(x, y)| rgba(&s, x, y)).collect();
        let mean: Vec<f32> = (0..3).map(|c| vals.iter().map(|v| v[c]).sum::<f32>() / vals.len() as f32).collect();
        for (c, want) in [0.9f32, 0.6, 0.3].iter().enumerate() {
            assert!((mean[c] - want).abs() < 0.06, "depth {depth} channel {c}: mean {} want {want}", mean[c]);
        }
        let var = vals.iter().map(|v| (v[1] - mean[1]).powi(2)).sum::<f32>() / vals.len() as f32;
        assert!(var > 0.003, "texture carried: variance {var}");
        // Horizontal gradient pattern matches the source stripes (period 6).
        let (a, b) = (rgba(&s, 96, 32)[1] - rgba(&s, 95, 32)[1], rgba(&s, 32, 32)[1] - rgba(&s, 31, 32)[1]);
        assert!((a - b).abs() < 0.03, "gradient {a} vs source {b}");
        // Far away untouched.
        assert!((rgba(&s, 125, 3)[0] - 0.9).abs() <= tol(depth));
    }
}

#[test]
fn spot_healing_removes_blemish_all_types() {
    for (depth, kind) in [(8u64, "contentAware"), (16, "contentAware"), (32, "contentAware"), (8, "proximityMatch"), (16, "createTexture")] {
        let mut s = session(160, 120, depth, "rgb");
        paint_layer(&mut s, |x, y| {
            let d = ((x - 80) as f32).hypot((y - 60) as f32);
            if d < 6.0 { [0.05, 0.03, 0.02, 1.0] } else { texture(x, y) }
        });
        let err = |s: &Session| {
            let mut e = 0.0f32;
            let mut n = 0;
            for y in 52..=68 {
                for x in 72..=88 {
                    let (p, t) = (rgba(s, x, y), texture(x, y));
                    e += (0..3).map(|c| (p[c] - t[c]).powi(2)).sum::<f32>();
                    n += 3;
                }
            }
            (e / n as f32).sqrt()
        };
        let before = err(&s);
        s.execute("paint.spotHealing", json!({"points": [[80, 60]], "size": 20, "hardness": 100, "type": kind})).unwrap();
        let after = err(&s);
        assert!(after < 0.05 && after < before * 0.2, "{kind} depth {depth}: rmse {before} → {after}");
        // Far away untouched.
        let (p, t) = (rgba(&s, 10, 10), texture(10, 10));
        assert!((p[0] - t[0]).abs() <= tol(depth) + 1e-3);
    }
}

#[test]
fn dodge_brightens_midtones_more_than_shadows_and_burn_darkens() {
    for depth in DEPTHS {
        let mut s = session(80, 20, depth, "rgb");
        paint_layer(&mut s, |x, _| if x < 40 { [0.5, 0.5, 0.5, 1.0] } else { [0.08, 0.08, 0.08, 1.0] });
        s.execute("paint.dodge", json!({"points": [[5, 10], [75, 10]], "size": 10, "hardness": 100})).unwrap();
        let (mid, shadow) = (rgba(&s, 20, 10)[0] - 0.5, rgba(&s, 60, 10)[0] - 0.08);
        assert!(mid > 0.05, "depth {depth}: midtone +{mid}");
        assert!(mid > 2.0 * shadow.max(0.0), "depth {depth}: midtone +{mid} shadow +{shadow}");
        s.execute("paint.burn", json!({"points": [[5, 15], [35, 15]], "size": 6, "hardness": 100, "exposure": 80})).unwrap();
        assert!(rgba(&s, 20, 15)[0] < 0.45);
        // Shadows range dodges the dark side more than the grey.
        s.execute("paint.dodge", json!({"points": [[5, 3], [75, 3]], "size": 4, "hardness": 100, "range": "shadows"})).unwrap();
        assert!(rgba(&s, 60, 3)[0] - 0.08 > rgba(&s, 20, 3)[0] - 0.5);
    }
    // Grayscale document too.
    let mut s = session(20, 20, 8, "gray");
    s.execute("paint.burn", json!({"points": [[10, 10]], "size": 6, "hardness": 100, "range": "highlights"})).unwrap();
    assert!(rgba(&s, 10, 10)[0] < 0.9);
    assert_eq!(s.active().unwrap().doc.mode, ColorMode::Grayscale);
}

#[test]
fn dodge_does_not_compound_within_a_stroke() {
    // Going back over the same spot in one stroke tones it no further; a second stroke does.
    let once = |pts: Value| {
        let mut s = session(80, 20, 8, "rgb");
        paint_layer(&mut s, |_, _| [0.5, 0.5, 0.5, 1.0]);
        s.execute("paint.dodge", json!({"points": pts, "size": 10, "hardness": 100})).unwrap();
        (rgba(&s, 40, 10)[0], s)
    };
    let (single, mut s) = once(json!([[5, 10], [75, 10]]));
    let (scrubbed, _) = once(json!([[5, 10], [75, 10], [5, 10], [75, 10]]));
    assert!(single > 0.55 && (single - scrubbed).abs() < 1.0 / 255.0, "{single} {scrubbed}");
    s.execute("paint.dodge", json!({"points": [[5, 10], [75, 10]], "size": 10, "hardness": 100})).unwrap();
    assert!(rgba(&s, 40, 10)[0] > single + 0.02);
}

#[test]
fn sponge_reduces_and_increases_saturation() {
    for depth in DEPTHS {
        let mut s = session(40, 20, depth, "rgb");
        paint_layer(&mut s, |_, _| [0.8, 0.4, 0.3, 1.0]);
        let sat = |p: [f32; 4]| photocraft_algo::retouch::saturation([p[0], p[1], p[2]]);
        let s0 = sat(rgba(&s, 10, 10));
        s.execute("paint.sponge", json!({"points": [[2, 10], [38, 10]], "size": 8, "hardness": 100})).unwrap();
        let s1 = sat(rgba(&s, 10, 10));
        assert!(s1 < s0 * 0.8, "depth {depth}: {s0} → {s1}");
        s.execute("paint.sponge", json!({"points": [[2, 3], [38, 3]], "size": 4, "hardness": 100, "mode": "saturate", "vibrance": false})).unwrap();
        assert!(sat(rgba(&s, 10, 3)) > s0);
    }
}

#[test]
fn sponge_rgb_single_dab_matches_reference_at_integer_depths() {
    for depth in [8, 16] {
        for (mode, flow, vibrance, input, expected) in [
            ("desaturate", 50, true, [220, 170, 140], [213, 170, 144]),
            ("desaturate", 100, false, [200, 40, 40], [178, 49, 49]),
            ("saturate", 50, false, [230, 200, 40], [238, 202, 11]),
            ("saturate", 100, true, [40, 160, 60], [39, 184, 64]),
        ] {
            let [r, g, b] = input.map(|v| v as f32 / 255.0);
            let mut s = session(64, 64, depth, "rgb");
            paint_layer(&mut s, |_, _| [r, g, b, 1.0]);
            let before = rgba(&s, 32, 32);
            s.execute(
                "paint.sponge",
                json!({"points": [[32, 32]], "size": 40, "hardness": 100, "spacing": 25, "flow": flow, "mode": mode, "vibrance": vibrance}),
            )
            .unwrap();
            let [r, g, b, a] = rgba(&s, 32, 32);
            let actual = [r, g, b].map(|v| (v * 255.0).round() as i32);
            assert!(actual.into_iter().zip(expected).all(|(a, b)| a.abs_diff(b) <= 2), "{depth}-bit {mode}, Flow {flow}, Vibrance {vibrance}: {actual:?}");
            assert_eq!(a, before[3]);
            assert_eq!(rgba(&s, 0, 0), before);
            assert_eq!(s.active().unwrap().history.undo_label(), Some("Sponge Tool"));
            assert!(s.undo());
            assert_eq!(rgba(&s, 32, 32), before);
        }
    }
}

#[test]
fn sponge_float_rgb_and_lab_keep_the_existing_transfer() {
    for (depth, mode) in [(32, "rgb"), (8, "lab")] {
        let mut s = session(64, 64, depth, mode);
        paint_layer(&mut s, |_, _| [200.0 / 255.0, 40.0 / 255.0, 40.0 / 255.0, 1.0]);
        let [r, g, b, a] = rgba(&s, 32, 32);
        let [r, g, b] = sponge([r, g, b], 1.0 - 0.75f32.powf(0.25), false, true);
        let doc = &s.active().unwrap().doc;
        let fmt = doc.layer(s.active().unwrap().active_layer.unwrap()).unwrap().surface().unwrap().format();
        let mut expected = Surface::new(fmt);
        expected.write_region(Rect::new(0, 0, 1, 1), &photocraft_raster::from_rgba(&fmt, [r, g, b, a]));
        s.execute("paint.sponge", json!({"points": [[32, 32]], "size": 40, "hardness": 100, "spacing": 25, "flow": 50})).unwrap();
        for (actual, expected) in rgba(&s, 32, 32).into_iter().zip(expected.rgba(0, 0)) {
            assert!((actual - expected).abs() <= 1e-6, "{mode} {depth}-bit: {actual} vs {expected}");
        }
    }
}

#[test]
fn blur_reduces_local_variance_and_sharpen_increases_it() {
    for depth in [8u64, 16] {
        let mut s = session(60, 30, depth, "rgb");
        paint_layer(&mut s, |x, y| if (x + y) % 2 == 0 { [0.3, 0.3, 0.3, 1.0] } else { [0.7, 0.7, 0.7, 1.0] });
        let var = |s: &Session, x0: i32| {
            let v: Vec<f32> = (10..20).flat_map(|y| (x0..x0 + 10).map(move |x| (x, y))).map(|(x, y)| rgba(s, x, y)[0]).collect();
            let m = v.iter().sum::<f32>() / v.len() as f32;
            v.iter().map(|a| (a - m).powi(2)).sum::<f32>() / v.len() as f32
        };
        let v0 = var(&s, 10);
        s.execute("paint.blur", json!({"points": [[5, 15], [25, 15]], "size": 20, "hardness": 100, "strength": 100})).unwrap();
        assert!(var(&s, 10) < v0 * 0.5, "depth {depth}: {v0} → {}", var(&s, 10));
        assert!((var(&s, 45) - v0).abs() < 1e-3, "outside untouched");
        // Sharpen a low-contrast checkerboard: contrast grows; Protect Detail caps it at the local range.
        let mut s = session(60, 30, depth, "rgb");
        paint_layer(&mut s, |x, y| if (x + y) % 2 == 0 { [0.45, 0.45, 0.45, 1.0] } else { [0.55, 0.55, 0.55, 1.0] });
        let v0 = var(&s, 10);
        s.execute("paint.sharpen", json!({"points": [[5, 15], [25, 15]], "size": 20, "hardness": 100, "strength": 100, "protectDetail": false})).unwrap();
        assert!(var(&s, 10) > v0 * 1.5, "depth {depth}: {v0} → {}", var(&s, 10));
        s.execute("paint.sharpen", json!({"points": [[35, 15], [55, 15]], "size": 20, "hardness": 100, "strength": 100})).unwrap();
        let hi = (10..20).flat_map(|y| (40..50).map(move |x| (x, y))).map(|(x, y)| rgba(&s, x, y)[0]).fold(0.0, f32::max);
        assert!(hi > 0.55 + tol(depth) && hi <= 0.55 + 4.0 * 6.0 / 255.0 + tol(depth), "protect detail: {hi}");
    }
}

/// One dab on a black-to-white step at x = 60: a size-20 brush leaves x = 45 and x = 75 alone,
/// and a size-60 brush carries the other side's tone that far.
#[test]
fn blur_spreads_farther_with_a_larger_brush() {
    for depth in [8u64, 16] {
        let run = |size: u32| {
            let mut s = session(120, 40, depth, "rgb");
            paint_layer(&mut s, |x, _| if x < 60 { [0.0, 0.0, 0.0, 1.0] } else { [1.0, 1.0, 1.0, 1.0] });
            s.execute("paint.blur", json!({"points": [[60, 20]], "size": size, "hardness": 100, "strength": 100})).unwrap();
            (0..120).map(|x| rgba(&s, x, 20)[0]).collect::<Vec<_>>()
        };
        let (p20, p60) = (run(20), run(60));
        assert_eq!((p20[45], p20[75]), (0.0, 1.0), "depth {depth}: outside the size-20 dab");
        assert!(p60[45] > 0.0 && p60[75] < 1.0, "depth {depth}: size 60 reaches x = 45 and x = 75: {} {}", p60[45], p60[75]);
        assert!(p60[55] > p20[55], "depth {depth}: size 60 blurs more near the step: {} vs {}", p60[55], p20[55]);
    }
}

/// Red at full alpha for x < 30, transparent (stored green) from x 30: the colour stays red on
/// both sides, also for a partial step, while alpha spreads.
#[test]
fn blur_next_to_transparent_pixels_never_shows_their_stored_colour() {
    for (strength, size, hardness) in [(100, 40, 100), (50, 40, 100), (50, 13, 0)] {
        let mut s = session(60, 40, 8, "rgb");
        s.execute("layer.new.layer", json!({})).unwrap();
        paint_layer(&mut s, |x, _| if x < 30 { [1.0, 0.0, 0.0, 1.0] } else { [0.0, 1.0, 0.0, 0.0] });
        s.execute("paint.blur", json!({"points": [[30, 20]], "size": size, "hardness": hardness, "strength": strength})).unwrap();
        let at = format!("{strength} %, {size} px, hardness {hardness}");
        let [a, b] = [29, 30].map(|x| rgba(&s, x, 20).map(|v| (v * 255.0).round() as i32));
        assert_eq!([a[0], a[1], a[2]], [255, 0, 0], "{at}: {a:?}");
        assert_eq!([b[0], b[1], b[2]], [255, 0, 0], "{at}: {b:?}");
        assert!(a[3] < 255 && b[3] > 0, "{at}: alpha {} / {}", a[3], b[3]);
    }
}

#[test]
fn smudge_moves_colour_along_the_stroke() {
    for depth in DEPTHS {
        let mut s = session(100, 30, depth, "rgb");
        paint_layer(&mut s, |x, _| if x < 30 { [1.0, 0.0, 0.0, 1.0] } else { [1.0, 1.0, 1.0, 1.0] });
        s.execute("paint.smudge", json!({"points": [[20, 15], [70, 15]], "size": 12, "hardness": 100, "strength": 80})).unwrap();
        let g = |x| rgba(&s, x, 15)[1];
        assert!(g(36) < 0.6, "depth {depth}: red dragged right ({})", g(36));
        assert!(g(36) < g(65));
        assert!(rgba(&s, 36, 2)[1] > 0.99, "off-stroke untouched");
        s.execute("tools.setColors", json!({"foreground": "#0000ff"})).unwrap();
        s.execute("paint.smudge", json!({"points": [[80, 25], [95, 25]], "size": 6, "hardness": 100, "fingerPainting": true})).unwrap();
        assert!(rgba(&s, 81, 25)[0] < 0.7, "finger painting lays down the foreground colour");
    }
}

/// Smudge dabs in fine steps (about 1 px apart), so the colour it picks up and lays down blends
/// into one smooth smear instead of ribs across the stroke at every dab, and it smears as far.
#[test]
fn smudge_smears_smoothly_without_ribs() {
    let mut s = session(200, 60, 32, "rgb");
    paint_layer(&mut s, |x, _| if x < 40 { [1.0, 0.0, 0.0, 1.0] } else { [1.0, 1.0, 1.0, 1.0] });
    s.execute("paint.smudge", json!({"points": [[20, 30], [180, 30]], "size": 40, "hardness": 100, "strength": 80})).unwrap();
    let g: Vec<f32> = (0..200).map(|x| rgba(&s, x, 30)[1]).collect();
    let rib = (45..120).map(|x| (g[x - 1] - 2.0 * g[x] + g[x + 1]).abs()).fold(0.0f32, f32::max);
    assert!(rib < 0.01, "ribs along the smear: {rib}; {:?}", &g[40..120]);
    assert!(g[60] < 0.5 && g[60] < g[110], "red smeared past the edge, fading: {} {}", g[60], g[110]);
}

#[test]
fn history_brush_restores_earlier_pixels() {
    for depth in [8u64, 32] {
        let mut s = session(40, 20, depth, "rgb");
        s.execute("paint.stroke", json!({"points": [[0, 10], [40, 10]], "size": 12, "hardness": 1.0, "color": "#ff0000"})).unwrap();
        s.execute("paint.stroke", json!({"points": [[0, 10], [40, 10]], "size": 12, "hardness": 1.0, "color": "#00ff00"})).unwrap();
        assert!(rgba(&s, 20, 10)[1] > 0.99);
        // State 1 = after the red stroke.
        s.execute("paint.historyBrush", json!({"points": [[5, 10], [15, 10]], "size": 6, "hardness": 100, "state": 1})).unwrap();
        let p = rgba(&s, 10, 10);
        assert!(p[0] > 0.99 && p[1] < 0.01, "depth {depth}: {p:?}");
        // Default = the Open snapshot: white.
        s.execute("paint.historyBrush", json!({"points": [[25, 10], [35, 10]], "size": 6, "hardness": 100})).unwrap();
        assert!(rgba(&s, 30, 10).iter().all(|v| *v > 0.99));
        assert!(rgba(&s, 20, 10)[1] > 0.99, "between the dabs still green");
        assert!(s.execute("paint.historyBrush", json!({"points": [[5, 10]], "state": 99})).is_err());
    }
}

#[test]
fn a_default_history_brush_stroke_paints_the_opened_image_after_the_history_fills_up() {
    let mut s = session(40, 20, 8, "rgb");
    s.active_mut().unwrap().history.max_states = 2;
    for color in ["#ff0000", "#00ff00", "#0000ff", "#ff00ff"] {
        s.execute("paint.stroke", json!({"points": [[0, 10], [40, 10]], "size": 12, "hardness": 1.0, "color": color})).unwrap();
    }
    assert_eq!(s.active().unwrap().history.past_len(), 2, "the opening state fell off");
    s.execute("paint.historyBrush", json!({"points": [[0, 10], [40, 10]], "size": 6, "hardness": 100})).unwrap();
    assert!(rgba(&s, 20, 10).iter().all(|v| *v > 0.99), "white, as opened: {:?}", rgba(&s, 20, 10));
}

/// Edit › Purge › Histories clears the states but keeps the document as opened, which the brush
/// and Fill › History still restore.
#[test]
fn purging_histories_keeps_the_default_history_source() {
    let mut s = session(40, 20, 8, "rgb");
    s.execute("edit.fill", json!({"color": "#ff0000"})).unwrap();
    s.execute("edit.purge.histories", json!({})).unwrap();
    s.execute("paint.historyBrush", json!({"points": [[0, 10], [40, 10]], "size": 6, "hardness": 100})).unwrap();
    assert!(rgba(&s, 20, 10).iter().all(|v| *v > 0.99), "{:?}", rgba(&s, 20, 10));
    assert!(rgba(&s, 20, 2)[1] < 0.01, "outside the brush still red");
    s.execute("edit.fill", json!({"contents": "history"})).unwrap();
    assert!(rgba(&s, 20, 2).iter().all(|v| *v > 0.99), "{:?}", rgba(&s, 20, 2));
}

/// The History Brush's coverage and its source region are both dense over the stroke's
/// bounds, so a stroke whose box dwarfs the canvas is refused from the points and brush size
/// alone, before the source surface is cloned or any coverage is rendered. The document is left
/// as it was, and ordinary strokes still paint at every depth.
#[test]
fn history_brush_refuses_a_stroke_too_large_to_render() {
    for depth in DEPTHS {
        let mut s = session(40, 20, depth, "rgb");
        s.execute("paint.stroke", json!({"points": [[0, 10], [40, 10]], "size": 12, "hardness": 1.0, "color": "#ff0000"})).unwrap();
        let before = rgba(&s, 20, 10);

        let err = s.execute("paint.historyBrush", json!({"points": [[0, 0], [60000, 60000]], "size": 6, "hardness": 100})).unwrap_err();
        assert!(err.to_string().contains("stroke too large"), "depth {depth}: {err}");
        assert_eq!(rgba(&s, 20, 10), before, "depth {depth}: a refused stroke leaves the pixels alone");

        // The guard is sized for real work: a stroke corner to corner across the canvas still runs.
        s.execute("paint.historyBrush", json!({"points": [[0, 0], [40, 20]], "size": 6, "hardness": 100})).unwrap();
        assert!(rgba(&s, 20, 10).iter().all(|v| *v > 0.99), "depth {depth}: the Open snapshot is white");
    }
}

/// #6110 review: the estimate from the input points is not the bound. Brush dynamics place dabs
/// beyond those points, so the budget is applied to the extent the renderer actually produced,
/// before the dense buffer is allocated. An injected budget makes that observable without asking
/// for a stroke big enough to exhaust anything.
#[test]
fn the_budget_is_applied_to_the_rendered_extent_not_the_input_points() {
    let mut brush = BrushSettings { size: 24.0, hardness: 1.0, ..Default::default() };
    brush.scattering.enabled = true;
    brush.scattering.scatter.jitter = 6.0;
    let stroke = Stroke { brush, points: vec![StrokePoint::new(10.0, 10.0, 1.0), StrokePoint::new(40.0, 10.0, 1.0)] };

    // What the renderer really covered, once scattering has placed every dab.
    let (bounds, cov) = super::coverage_within("t", &stroke, u64::MAX).unwrap();
    let rendered = u64::from(bounds.width()) * u64::from(bounds.height());
    assert_eq!(cov.len() as u64, rendered, "the dense buffer is exactly the rendered extent");

    // Scattering reaches past the points plus half the tip, which is what the estimate alone sees.
    let points_only = (40.0 - 10.0 + 24.0 + 8.0) * (24.0 + 8.0);
    assert!(rendered as f64 > points_only, "scattering expanded the stroke: {rendered} vs {points_only}");

    // A budget one pixel under what it rendered refuses it; exactly the rendered extent fits.
    let err = super::coverage_within("t", &stroke, rendered - 1).unwrap_err().to_string();
    assert!(err.contains("stroke too large"), "{err}");
    assert!(super::coverage_within("t", &stroke, rendered).is_ok(), "the rendered extent itself fits");
}

/// The early estimate pads only as far as the renderer reaches: Scattering moves a dab centre by
/// at most its amount times the tip's radius, and Dual Brush dabs only mask the main tip. A
/// one-click stroke that renders well inside the allowance is not refused by the estimate.
#[test]
fn the_early_estimate_admits_what_renders_within_the_allowance() {
    let click = |brush: BrushSettings| Stroke { brush, points: vec![StrokePoint::new(0.0, 0.0, 1.0)] };
    // Scattering 100 %: the dabs reach at most size (6008 px square, about 36 M px).
    let mut scattered = BrushSettings { size: 3000.0, ..Default::default() };
    scattered.scattering.enabled = true;
    scattered.scattering.scatter.jitter = 1.0;
    super::reject_huge_stroke("t", &click(scattered)).unwrap();
    // A 5000 px Dual Brush under a 4000 px tip covers no more than the tip (about 16 M px).
    let mut dual = BrushSettings { size: 4000.0, ..Default::default() };
    dual.dual_brush.enabled = true;
    dual.dual_brush.size = 5000.0;
    super::reject_huge_stroke("t", &click(dual)).unwrap();
}

#[test]
fn history_brush_errors_when_layer_is_new() {
    let mut s = session(20, 20, 8, "rgb");
    s.execute("layer.new.layer", json!({})).unwrap();
    assert!(s.execute("paint.historyBrush", json!({"points": [[5, 5]], "state": 0})).is_err());
}

#[test]
fn retouch_commands_are_registered_and_need_a_pixel_layer() {
    let ids = [
        "paint.cloneStamp",
        "paint.healingBrush",
        "paint.spotHealing",
        "paint.dodge",
        "paint.burn",
        "paint.sponge",
        "paint.blur",
        "paint.sharpen",
        "paint.smudge",
        "paint.historyBrush",
    ];
    for id in ids {
        let spec = crate::commands::find(id).unwrap_or_else(|| panic!("{id} missing"));
        assert!(spec.params.contains("\"points\"") && spec.params.contains("spacing"), "{id}");
        assert!(!Session::new().is_enabled(id));
    }
    let mut s = session(10, 10, 8, "rgb");
    assert!(s.execute("paint.dodge", json!({"points": []})).is_err());
    assert!(s.execute("paint.dodge", json!({"points": [[1, 1]], "range": "bogus"})).is_err());
    assert!(s.execute("paint.spotHealing", json!({"points": [[1, 1]], "type": "bogus"})).is_err());
}

// Paint target (#207): mask, alpha channel, Quick Mask

const RETOUCH_IDS: [&str; 10] = [
    "paint.cloneStamp",
    "paint.healingBrush",
    "paint.spotHealing",
    "paint.dodge",
    "paint.burn",
    "paint.sponge",
    "paint.blur",
    "paint.sharpen",
    "paint.smudge",
    "paint.historyBrush",
];

/// Grey noise in 0.3..0.7 (no period along the clone offset used below).
fn gray_noise(x: i32, y: i32) -> f32 {
    0.3 + ((x * 7 + y * 13).rem_euclid(10)) as f32 * 0.04
}

fn texture_surface(surf: &mut Surface, b: Rect) {
    let mut data = Vec::new();
    for y in b.y0..b.y1 {
        for x in b.x0..b.x1 {
            data.push(gray_noise(x, y));
        }
    }
    surf.write_region(b, &data);
}

fn active_layer(s: &Session) -> &photocraft_doc::Layer {
    let d = s.active().unwrap();
    d.doc.layer(d.active_layer.unwrap()).unwrap()
}

fn read_all(surf: &Surface, b: Rect) -> Vec<f32> {
    surf.read_region(b)
}

/// A textured pixel layer with a textured mask and a textured alpha channel. Returns the history
/// index of the state before the mask and channel were textured (for the History Brush).
fn targeted_session() -> (Session, usize) {
    let mut s = session(60, 40, 8, "rgb");
    s.execute("layer.new.layer", json!({})).unwrap();
    paint_layer(&mut s, texture);
    s.execute("layer.layerMask.revealAll", json!({})).unwrap();
    s.execute("channel.new", json!({"fill": "white"})).unwrap();
    let before = s.active().unwrap().history.past_len();
    s.edit("texture", |doc, active| {
        let b = doc.bounds();
        texture_surface(&mut doc.layer_mut(active.unwrap()).unwrap().mask.as_mut().unwrap().surface, b);
        texture_surface(&mut doc.channels[0].surface, b);
        Ok(())
    })
    .unwrap();
    (s, before)
}

fn retouch_params(id: &str, history_state: usize, target: Value) -> Value {
    let mut p = json!({"points": [[20, 20], [40, 20]], "size": 12, "hardness": 100, "strength": 100, "exposure": 100, "target": target});
    match id {
        "paint.cloneStamp" | "paint.healingBrush" => p["offset"] = json!([-13, 3]),
        "paint.historyBrush" => p["state"] = json!(history_state),
        "paint.sponge" => p["mode"] = json!("saturate"),
        _ => {}
    }
    p
}

/// Tools whose stroke must visibly change grey noise (Sponge has no colour to change on grey, and
/// healing a noise texture with itself may land on the same values).
fn changes_gray(id: &str) -> bool {
    !matches!(id, "paint.sponge" | "paint.healingBrush" | "paint.spotHealing")
}

#[test]
fn retouch_tools_paint_only_the_targeted_mask() {
    for id in RETOUCH_IDS {
        let (mut s, state) = targeted_session();
        let b = s.active().unwrap().doc.bounds();
        let px0 = read_all(active_layer(&s).surface().unwrap(), b);
        let mask0 = read_all(&active_layer(&s).mask.as_ref().unwrap().surface, b);
        let ch0 = read_all(&s.active().unwrap().doc.channels[0].surface, b);
        s.execute(id, retouch_params(id, state, json!("mask"))).unwrap_or_else(|e| panic!("{id}: {e}"));
        assert_eq!(read_all(active_layer(&s).surface().unwrap(), b), px0, "{id}: layer pixels untouched");
        assert_eq!(read_all(&s.active().unwrap().doc.channels[0].surface, b), ch0, "{id}: channel untouched");
        if changes_gray(id) {
            assert_ne!(read_all(&active_layer(&s).mask.as_ref().unwrap().surface, b), mask0, "{id}: the mask changed");
        }
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(read_all(&active_layer(&s).mask.as_ref().unwrap().surface, b), mask0, "{id}: one undo step");
    }
}

#[test]
fn retouch_tools_paint_only_the_targeted_alpha_channel() {
    for id in RETOUCH_IDS {
        let (mut s, state) = targeted_session();
        let b = s.active().unwrap().doc.bounds();
        let px0 = read_all(active_layer(&s).surface().unwrap(), b);
        let mask0 = read_all(&active_layer(&s).mask.as_ref().unwrap().surface, b);
        let ch0 = read_all(&s.active().unwrap().doc.channels[0].surface, b);
        s.execute(id, retouch_params(id, state, json!({"channel": 0}))).unwrap_or_else(|e| panic!("{id}: {e}"));
        assert_eq!(read_all(active_layer(&s).surface().unwrap(), b), px0, "{id}: layer pixels untouched");
        assert_eq!(read_all(&active_layer(&s).mask.as_ref().unwrap().surface, b), mask0, "{id}: mask untouched");
        if changes_gray(id) {
            assert_ne!(read_all(&s.active().unwrap().doc.channels[0].surface, b), ch0, "{id}: the channel changed");
        }
    }
}

#[test]
fn retouch_tools_follow_the_channels_panel_target() {
    // No "target" param: the targeted alpha channel (Channels panel) is painted, like the Brush.
    for id in RETOUCH_IDS.into_iter().filter(|id| changes_gray(id)) {
        let (mut s, state) = targeted_session();
        let b = s.active().unwrap().doc.bounds();
        let px0 = read_all(active_layer(&s).surface().unwrap(), b);
        let ch0 = read_all(&s.active().unwrap().doc.channels[0].surface, b);
        s.active_mut().unwrap().channel_view.target = crate::channel_cmds::ChannelTarget::Alpha(0);
        let mut p = retouch_params(id, state, Value::Null);
        p.as_object_mut().unwrap().remove("target");
        assert!(s.is_enabled(id), "{id}");
        s.execute(id, p).unwrap_or_else(|e| panic!("{id}: {e}"));
        assert_eq!(read_all(active_layer(&s).surface().unwrap(), b), px0, "{id}: layer pixels untouched");
        assert_ne!(read_all(&s.active().unwrap().doc.channels[0].surface, b), ch0, "{id}: the channel changed");
    }
}

#[test]
fn retouch_tools_paint_the_quick_mask() {
    let (mut s, _) = targeted_session();
    s.execute("select.rect", json!({"x": 0, "y": 0, "width": 30, "height": 40})).unwrap();
    s.execute("select.editInQuickMaskMode", json!({"on": true})).unwrap();
    let b = s.active().unwrap().doc.bounds();
    let px0 = read_all(active_layer(&s).surface().unwrap(), b);
    let q0 = read_all(&s.active().unwrap().doc.quick_mask.as_ref().unwrap().surface, b);
    s.execute("paint.smudge", json!({"points": [[20, 20], [45, 20]], "size": 12, "hardness": 100, "strength": 90})).unwrap();
    assert_eq!(read_all(active_layer(&s).surface().unwrap(), b), px0, "layer pixels untouched");
    assert_ne!(read_all(&s.active().unwrap().doc.quick_mask.as_ref().unwrap().surface, b), q0, "the Quick Mask changed");
}

#[test]
fn retouch_targets_fail_gracefully() {
    let mut s = session(30, 30, 8, "rgb");
    for id in RETOUCH_IDS {
        let p = |t: Value| json!({"points": [[5, 5], [10, 5]], "size": 6, "state": 0, "offset": [1, 1], "target": t});
        assert!(s.execute(id, p(json!("mask"))).is_err(), "{id}: no mask");
        assert!(s.execute(id, p(json!({"channel": 7}))).is_err(), "{id}: no channel 7");
        assert!(s.execute(id, p(json!("quickMask"))).is_err(), "{id}: not in Quick Mask mode");
        let _ = s.execute(id, p(json!(42)));
        let _ = s.execute(id, p(json!({"channel": "x"})));
        let _ = s.execute(id, json!({"points": [[5, 5]], "sampleAllLayers": "yes"}));
    }
}

// Sample All Layers (#207)

/// A Background with `bottom` and an empty layer above it (active).
fn two_layers(bottom: impl Fn(i32, i32) -> [f32; 4]) -> Session {
    let mut s = session(100, 30, 8, "rgb");
    paint_layer(&mut s, bottom);
    s.execute("layer.new.layer", json!({})).unwrap();
    s
}

#[test]
fn sample_all_layers_blur_and_sharpen_work_on_an_empty_layer() {
    let checker = |x: i32, y: i32| if (x + y) % 2 == 0 { [0.4, 0.4, 0.4, 1.0] } else { [0.6, 0.6, 0.6, 1.0] };
    for (id, extra) in [("paint.blur", json!({})), ("paint.sharpen", json!({"protectDetail": false}))] {
        let stroke = |all: bool| {
            let mut p = json!({"points": [[10, 15], [40, 15]], "size": 16, "hardness": 100, "strength": 100, "sampleAllLayers": all});
            p.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            p
        };
        // Off: the empty layer has nothing to blur.
        let mut s = two_layers(checker);
        s.execute(id, stroke(false)).unwrap();
        assert_eq!(rgba(&s, 25, 15)[3], 0.0, "{id}: without Sample All Layers the layer stays empty");
        // On: the layer picks up the blurred / sharpened picture.
        let mut s = two_layers(checker);
        s.execute(id, stroke(true)).unwrap();
        let (a, b) = (rgba(&s, 25, 15), rgba(&s, 26, 15));
        assert!(a[3] > 0.99, "{id}: {a:?}");
        let contrast = (a[0] - b[0]).abs();
        if id == "paint.blur" {
            assert!(contrast < 0.1, "{id}: blurred ({contrast})");
        } else {
            assert!(contrast > 0.25, "{id}: sharpened ({contrast})");
        }
        assert_eq!(rgba(&s, 80, 15)[3], 0.0, "{id}: outside the stroke untouched");
    }
}

#[test]
fn sample_all_layers_smudge_drags_colour_from_below() {
    let edge = |x: i32, _: i32| if x < 30 { [1.0, 0.0, 0.0, 1.0] } else { [1.0, 1.0, 1.0, 1.0] };
    let stroke = |all: bool| json!({"points": [[20, 15], [70, 15]], "size": 12, "hardness": 100, "strength": 80, "sampleAllLayers": all});
    let mut s = two_layers(edge);
    s.execute("paint.smudge", stroke(false)).unwrap();
    assert_eq!(rgba(&s, 40, 15)[3], 0.0, "without Sample All Layers the layer stays empty");
    let mut s = two_layers(edge);
    s.execute("paint.smudge", stroke(true)).unwrap();
    let p = rgba(&s, 36, 15);
    assert!(p[3] > 0.99 && p[1] < 0.6, "red dragged onto the empty layer: {p:?}");
    // A mask target ignores Sample All Layers (nothing to sample from other layers).
    s.execute("layer.layerMask.revealAll", json!({})).unwrap();
    s.execute("paint.smudge", json!({"points": [[20, 25], [70, 25]], "size": 6, "sampleAllLayers": true, "target": "mask"})).unwrap();
}

#[test]
fn sample_all_layers_spot_healing_heals_onto_an_empty_layer() {
    // #731: the blemish below is healed onto the empty layer.
    for depth in DEPTHS {
        let heal = |all: bool| {
            let mut s = session(100, 30, depth, "rgb");
            paint_layer(&mut s, blemished(46));
            s.execute("layer.new.layer", json!({})).unwrap();
            s.execute("paint.spotHealing", json!({"points": [[50, 24]], "size": 12, "hardness": 100, "sampleAllLayers": all})).unwrap();
            s
        };
        assert_eq!(rgba(&heal(false), 50, 24)[3], 0.0, "depth {depth}: without Sample All Layers the layer stays empty");
        let s = heal(true);
        let (p, t) = (rgba(&s, 50, 24), texture(50, 24));
        assert!(p[3] > 0.99 && (p[0] - t[0]).abs() < 0.1 && (p[1] - t[1]).abs() < 0.1, "depth {depth}: healed, not red: {p:?} want {t:?}");
        assert_eq!(rgba(&s, 80, 15)[3], 0.0, "depth {depth}: outside the stroke untouched");
    }
}

#[test]
fn smudge_across_a_transparent_edge_has_no_dark_fringe() {
    for depth in DEPTHS {
        let mut s = session(100, 30, depth, "rgb");
        s.execute("layer.new.layer", json!({})).unwrap();
        paint_layer(&mut s, |x, _| if x < 30 { [1.0, 0.8, 0.0, 1.0] } else { [0.0, 0.0, 0.0, 0.0] });
        s.execute("paint.smudge", json!({"points": [[20, 15], [70, 15]], "size": 12, "hardness": 50, "strength": 80})).unwrap();
        let mut n = 0;
        for x in 30..80 {
            let p = rgba(&s, x, 15);
            if p[3] > 0.02 {
                n += 1;
                assert!(p[0] > 0.97 && (p[1] - 0.8).abs() < 0.03, "depth {depth} x {x}: {p:?}");
            }
        }
        assert!(n > 5, "depth {depth}: colour dragged into the transparent area");
    }
}

/// `texture` with a solid red blemish over `x0..x0+8`, `y 20..28`.
fn blemished(x0: i32) -> impl Fn(i32, i32) -> [f32; 4] {
    move |x, y| if (x0..x0 + 8).contains(&x) && (20..28).contains(&y) { [1.0, 0.0, 0.0, 1.0] } else { texture(x, y) }
}

/// Every pixel of `rect` (x0, y0, x1, y1) is within `t` of the clean texture.
fn assert_repaired(s: &Session, rect: (i32, i32, i32, i32), t: f32, what: &str) {
    for y in rect.1..rect.3 {
        for x in rect.0..rect.2 {
            let (got, want) = (rgba(s, x, y), texture(x, y));
            for c in 0..4 {
                assert!((got[c] - want[c]).abs() < t, "{what} at {x},{y} channel {c}: {got:?} want {want:?}");
            }
        }
    }
}

#[test]
fn patch_source_repairs_the_selection_with_texture_from_the_drag_target() {
    for depth in DEPTHS {
        let mut s = session(96, 48, depth, "rgb");
        paint_layer(&mut s, blemished(40));
        s.execute("select.rect", json!({"x": 36, "y": 16, "width": 16, "height": 16})).unwrap();
        let r = s.execute("paint.patch", json!({"offset": [-30, 2]})).unwrap();
        assert_eq!(r["offset"], json!([-30, 2]));
        // Gradient plus noise: the membrane fits the source's colour to the surroundings, the noise
        // comes from the source, so the repair is close to (not exactly) the clean texture.
        assert_repaired(&s, (36, 16, 52, 32), 0.07, &format!("depth {depth}"));
        // Outside the selection nothing changed, including the sampled area.
        for (x, y) in [(35, 20), (52, 25), (10, 20), (44, 40)] {
            let (got, want) = (rgba(&s, x, y), texture(x, y));
            assert!((got[0] - want[0]).abs() <= tol(depth), "depth {depth} untouched {x},{y}: {got:?}");
        }
        // One undo step restores the blemish.
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(rgba(&s, 44, 24)[1], 0.0, "depth {depth}: undo brings the blemish back");
    }
}

#[test]
fn patch_destination_repairs_the_drag_target_from_the_selection() {
    let mut s = session(96, 48, 16, "rgb");
    paint_layer(&mut s, blemished(40));
    // Select clean texture and drag it onto the blemish.
    s.execute("select.rect", json!({"x": 6, "y": 16, "width": 16, "height": 16})).unwrap();
    s.execute("paint.patch", json!({"offset": [30, 0], "mode": "destination"})).unwrap();
    assert_repaired(&s, (36, 16, 52, 32), 0.07, "destination");
    // The selected (source) pixels stay as they were.
    let (got, want) = (rgba(&s, 10, 20), texture(10, 20));
    assert!((got[1] - want[1]).abs() < 1e-3, "source untouched: {got:?}");
}

#[test]
fn patch_at_the_canvas_edge_stays_opaque_and_matches() {
    // The blemish touches the left edge; the solve must not pull in the empty pixels beyond it.
    let mut s = session(64, 48, 8, "rgb");
    paint_layer(&mut s, blemished(0));
    s.execute("select.rect", json!({"x": 0, "y": 16, "width": 12, "height": 16})).unwrap();
    s.execute("paint.patch", json!({"offset": [30, 0]})).unwrap();
    assert_repaired(&s, (0, 16, 12, 32), 0.07, "edge");
}

#[test]
fn patch_follows_a_feathered_selection_and_a_mask_target() {
    let mut s = session(96, 48, 8, "rgb");
    paint_layer(&mut s, blemished(40));
    s.execute("select.rect", json!({"x": 36, "y": 16, "width": 16, "height": 16, "ellipse": true, "feather": 2})).unwrap();
    s.execute("paint.patch", json!({"offset": [-30, 0]})).unwrap();
    // The blemish (well inside the ellipse) is gone, a corner outside the ellipse is untouched.
    assert_repaired(&s, (42, 22, 46, 26), 0.07, "feathered");
    let (got, want) = (rgba(&s, 36, 16), texture(36, 16));
    assert!((got[0] - want[0]).abs() <= tol(8), "corner outside the ellipse: {got:?}");
    // Patching the layer mask works like any retouch target.
    s.execute("layer.layerMask.revealAll", json!({})).unwrap();
    s.execute("paint.patch", json!({"offset": [-30, 0], "target": "mask"})).unwrap();
}

#[test]
fn patch_fails_gracefully() {
    let mut s = session(64, 48, 8, "rgb");
    assert!(s.execute("paint.patch", json!({"offset": [10, 0]})).is_err(), "no selection");
    s.execute("select.rect", json!({"x": 10, "y": 10, "width": 10, "height": 10})).unwrap();
    for p in [
        json!({}),
        json!({"offset": [10]}),
        json!({"offset": "far"}),
        json!({"offset": [1e300, 0]}),
        json!({"offset": [0, 0]}),
        json!({"offset": [10, 0], "mode": "bogus"}),
        json!({"offset": [60, 0]}),
        json!({"offset": [0, -30]}),
        json!({"offset": [10, 0], "target": "mask"}),
        json!({"offset": [10, 0], "target": {"channel": 7}}),
        json!({"offset": [10, 0], "layer": 999}),
    ] {
        assert!(s.execute("paint.patch", p.clone()).is_err(), "{p}");
    }
    assert!(s.execute("paint.patch", json!({"offset": [10, 0]})).is_ok());
}

/// A textured layer (its id is returned) below an empty layer, which is active, and a selection.
fn refusal_session() -> (Session, u64) {
    let mut s = session(128, 64, 8, "rgb");
    let paint = s.execute("layer.new.layer", json!({"name": "Paint"})).unwrap()["layer"].as_u64().unwrap();
    paint_layer(&mut s, texture);
    s.execute("layer.new.layer", json!({"name": "Empty"})).unwrap();
    s.execute("select.rect", json!({"x": 16, "y": 22, "width": 20, "height": 20})).unwrap();
    (s, paint)
}

fn assert_refused(s: &mut Session, cmd: &str, text: &str) {
    let (doc, steps) = s.active().map(|d| (d.doc.clone(), d.history.past_len())).unwrap();
    assert_eq!(s.execute(cmd, json!({"offset": [50, 0]})).unwrap_err().to_string(), text);
    let after = s.active().unwrap();
    assert!(std::sync::Arc::ptr_eq(&doc, &after.doc), "{text} Nothing changed.");
    assert_eq!(after.history.past_len(), steps, "{text} No History state.");
}

#[test]
fn patch_refuses_an_empty_area() {
    let (mut s, _) = refusal_session();
    assert_refused(&mut s, "paint.patch", "Could not use the patch tool because the selected area is empty.");
}

#[test]
fn patch_refuses_a_locked_layer() {
    let (mut s, paint) = refusal_session();
    s.execute("layer.select", json!({"layer": paint})).unwrap();
    s.execute("layer.setProps", json!({"layer": paint, "locks": {"pixels": true}})).unwrap();
    assert_refused(&mut s, "paint.patch", "Could not complete your request because the layer \"Paint\" is locked");
}

#[test]
fn patch_refuses_a_hidden_layer() {
    let (mut s, paint) = refusal_session();
    s.execute("layer.select", json!({"layer": paint})).unwrap();
    s.execute("layer.setProps", json!({"layer": paint, "visible": false})).unwrap();
    assert_refused(&mut s, "paint.patch", "Could not use the patch tool because the target layer is hidden.");
}

#[test]
fn patch_refuses_an_indexed_color_image() {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 128, "height": 64, "background": "#808080"})).unwrap();
    s.execute("image.mode.indexedColor", json!({"palette": "exact", "forced": "none", "dither": "none"})).unwrap();
    s.execute("select.rect", json!({"x": 16, "y": 22, "width": 20, "height": 20})).unwrap();
    assert_refused(
        &mut s,
        "paint.patch",
        "Could not use the patch tool because it does not work with Indexed Color images (convert image to RGB Color mode to edit).",
    );
}

#[test]
fn patch_runs_on_a_layer_with_pixels() {
    let (mut s, paint) = refusal_session();
    s.execute("layer.select", json!({"layer": paint})).unwrap();
    let steps = s.active().unwrap().history.past_len();
    s.execute("paint.patch", json!({"offset": [50, 0]})).unwrap();
    assert_eq!(s.active().unwrap().history.past_len(), steps + 1);
}

#[test]
fn patch_preview_matches_the_command_and_its_coarse_solve_is_close() {
    let mut s = session(160, 96, 16, "rgb");
    paint_layer(&mut s, blemished(100));
    s.execute("select.rect", json!({"x": 80, "y": 4, "width": 60, "height": 60, "ellipse": true, "feather": 3})).unwrap();
    let p = json!({"offset": [-70, 20]});
    let rev = s.active().unwrap().revision;
    let id = s.active().unwrap().active_layer.unwrap();
    let layer = |d: &Document, x, y| d.layer(id).unwrap().surface().unwrap().rgba(x, y);
    let (exact, dmg) = patch_preview(&s, &p, u64::MAX, 1).unwrap();
    let (coarse, _) = patch_preview(&s, &p, 64, 1).unwrap();
    assert!(dmg.contains(104, 24) && !dmg.contains(20, 24), "{dmg:?}");
    assert_eq!(s.active().unwrap().revision, rev, "the preview records nothing");
    s.execute("paint.patch", p).unwrap();
    let committed = s.active().unwrap().doc.clone();
    let mut worst = 0.0f32;
    for y in 0..96 {
        for x in 0..160 {
            let (e, c, d) = (layer(&exact, x, y), layer(&coarse, x, y), layer(&committed, x, y));
            for k in 0..4 {
                assert!((e[k] - d[k]).abs() < 1e-6, "step 1 is the command at {x},{y}");
                worst = worst.max((c[k] - d[k]).abs());
            }
        }
    }
    // 64 cells over a ~64² patch: an 8× coarser membrane. Measured worst pixel 0.022 (under six
    // 8-bit steps), all in the colour fit: the texture is exact.
    assert!(worst < 0.03, "coarse preview off by {worst}");
    assert!(patch_preview(&s, &json!({"offset": [500, 0]}), 64, 1).is_err());
}

// Content-Aware Move

/// `texture` with a solid blue object over `x0..x0+12`, `y0..y0+12`.
fn with_object(x0: i32, y0: i32) -> impl Fn(i32, i32) -> [f32; 4] {
    move |x, y| if (x0..x0 + 12).contains(&x) && (y0..y0 + 12).contains(&y) { [0.05, 0.1, 0.9, 1.0] } else { texture(x, y) }
}

fn is_object(px: [f32; 4]) -> bool {
    px[2] > 0.8 && px[0] < 0.2
}

fn selected(s: &Session, x: i32, y: i32) -> bool {
    s.active().unwrap().doc.selection.as_ref().is_some_and(|sel| sel.sample_channel(x, y, 0) > 0.0)
}

#[test]
fn content_aware_move_moves_the_object_and_fills_its_place_at_all_depths() {
    for depth in DEPTHS {
        let mut s = session(128, 64, depth, "rgb");
        paint_layer(&mut s, with_object(20, 26));
        s.execute("select.rect", json!({"x": 16, "y": 22, "width": 20, "height": 20})).unwrap();
        let r = s.execute("paint.contentAwareMove", json!({"offset": [70, 0]})).unwrap();
        assert_eq!(r["offset"], json!([70, 0]));
        assert_eq!(r["mode"], "move");
        // The object's core is at the new place; its old place holds texture again.
        for (x, y) in [(93, 32), (95, 30), (98, 35)] {
            assert!(is_object(rgba(&s, x, y)), "depth {depth}: object at {x},{y}: {:?}", rgba(&s, x, y));
        }
        for y in 26..38 {
            for x in 20..32 {
                assert!(!is_object(rgba(&s, x, y)), "depth {depth}: old place {x},{y} still shows the object");
            }
        }
        // Far away nothing changed.
        for (x, y) in [(2, 2), (60, 60), (125, 5)] {
            let (got, want) = (rgba(&s, x, y), texture(x, y));
            assert!((got[0] - want[0]).abs() <= tol(depth), "depth {depth}: {x},{y} changed: {got:?}");
        }
        // The selection followed the content.
        assert!(selected(&s, 96, 32) && !selected(&s, 26, 32), "depth {depth}: selection moved");
        // One step: undo restores pixels and selection, redo brings the move back.
        s.execute("edit.undo", json!({})).unwrap();
        assert!(is_object(rgba(&s, 25, 31)) && !is_object(rgba(&s, 95, 31)), "depth {depth}: undo restores the object");
        assert!(selected(&s, 26, 32) && !selected(&s, 96, 32), "depth {depth}: undo restores the selection");
        s.execute("edit.redo", json!({})).unwrap();
        assert!(is_object(rgba(&s, 95, 31)) && !is_object(rgba(&s, 25, 31)), "depth {depth}: redo");
    }
}

#[test]
fn content_aware_extend_keeps_the_original() {
    let mut s = session(128, 64, 8, "rgb");
    paint_layer(&mut s, with_object(20, 26));
    s.execute("select.rect", json!({"x": 16, "y": 22, "width": 20, "height": 20})).unwrap();
    let r = s.execute("paint.contentAwareMove", json!({"offset": [60, -10], "mode": "extend"})).unwrap();
    assert_eq!(r["mode"], "extend");
    assert!(is_object(rgba(&s, 25, 31)), "the original stays");
    assert!(is_object(rgba(&s, 85, 21)), "the copy lands");
    assert_eq!(s.active().unwrap().history.undo_label(), Some("Content-Aware Extend"));
}

#[test]
fn content_aware_move_structure_and_color_shape_the_result() {
    // Structure 7, Color 0: the content is copied exactly, edge to edge.
    let mut s = session(128, 64, 16, "rgb");
    paint_layer(&mut s, texture);
    s.execute("select.rect", json!({"x": 10, "y": 10, "width": 24, "height": 24})).unwrap();
    s.execute("paint.contentAwareMove", json!({"offset": [70, 20], "structure": 7, "mode": "extend"})).unwrap();
    for (x, y) in [(10, 10), (22, 22), (33, 33)] {
        let (got, want) = (rgba(&s, x + 70, y + 20), texture(x, y));
        for c in 0..4 {
            assert!((got[c] - want[c]).abs() <= tol(16), "strict copy at {x},{y}: {got:?} vs {want:?}");
        }
    }
    // A lower Structure re-synthesises an edge band: the edge differs from a plain copy, the
    // centre doesn't.
    let mut s = session(128, 64, 16, "rgb");
    paint_layer(&mut s, texture);
    let copy = |s: &Session, x: i32, y: i32| (rgba(s, x + 70, y + 20), rgba(s, x, y));
    s.execute("select.rect", json!({"x": 10, "y": 10, "width": 24, "height": 24})).unwrap();
    s.execute("paint.contentAwareMove", json!({"offset": [70, 20], "structure": 1, "mode": "extend"})).unwrap();
    let (centre, orig) = copy(&s, 22, 22);
    assert_eq!(centre, orig, "the centre is kept");
    let edge = (0..24).filter(|i| copy(&s, 10 + i, 10).0 != copy(&s, 10 + i, 10).1).count();
    assert!(edge > 12, "the top edge row is blended in ({edge} of 24 pixels differ)");

    // Color 10 fits a bright patch to a dark place; Color 0 keeps it bright.
    let mean = |color: u64| {
        let mut s = session(128, 64, 32, "rgb");
        paint_layer(&mut s, |x, _| if x < 64 { [0.8, 0.8, 0.8, 1.0] } else { [0.2, 0.2, 0.2, 1.0] });
        s.execute("select.rect", json!({"x": 20, "y": 20, "width": 16, "height": 16})).unwrap();
        s.execute("paint.contentAwareMove", json!({"offset": [70, 0], "structure": 7, "color": color, "mode": "extend"})).unwrap();
        (94..102).map(|x| rgba(&s, x, 28)[0]).sum::<f32>() / 8.0
    };
    let (kept, fitted) = (mean(0), mean(10));
    assert!((kept - 0.8).abs() < 1e-3, "color 0 keeps the colour: {kept}");
    assert!(fitted < 0.3, "color 10 adapts to the dark surroundings: {fitted}");
}

#[test]
fn content_aware_move_overlapping_at_the_edge_and_on_other_targets() {
    // A short drag (the content overlaps its old place) from the canvas edge.
    let mut s = session(96, 48, 8, "rgb");
    paint_layer(&mut s, with_object(0, 18));
    s.execute("select.rect", json!({"x": 0, "y": 14, "width": 16, "height": 20})).unwrap();
    s.execute("paint.contentAwareMove", json!({"offset": [8, 0]})).unwrap();
    assert!(is_object(rgba(&s, 14, 24)), "object moved right");
    assert!(!is_object(rgba(&s, 2, 24)), "its old left part is filled: {:?}", rgba(&s, 2, 24));
    assert!(rgba(&s, 0, 24)[3] > 0.99, "the edge stays opaque");

    // On a transparent layer the old place becomes transparent like its surroundings.
    let mut s = session(96, 48, 8, "rgb");
    s.execute("layer.new.layer", json!({})).unwrap();
    s.execute("paint.pencil", json!({"points": [[30, 24]], "size": 10, "color": "#1020e0"})).unwrap();
    s.execute("select.rect", json!({"x": 20, "y": 14, "width": 20, "height": 20})).unwrap();
    s.execute("paint.contentAwareMove", json!({"offset": [40, 0]})).unwrap();
    assert!(rgba(&s, 30, 24)[3] < 0.05, "old place cleared: {:?}", rgba(&s, 30, 24));
    assert!(rgba(&s, 70, 24)[3] > 0.95, "object moved: {:?}", rgba(&s, 70, 24));

    // A layer mask and a grayscale document work like any retouch target.
    s.execute("layer.layerMask.revealAll", json!({})).unwrap();
    s.execute("paint.contentAwareMove", json!({"offset": [-20, 0], "target": "mask"})).unwrap();
    let mut g = session(64, 48, 16, "gray");
    g.execute("select.rect", json!({"x": 4, "y": 4, "width": 10, "height": 10})).unwrap();
    g.execute("paint.contentAwareMove", json!({"offset": [30, 20], "structure": 2, "color": 5})).unwrap();
}

#[test]
fn content_aware_move_samples_all_layers_onto_an_empty_layer() {
    let mut s = session(128, 64, 8, "rgb");
    paint_layer(&mut s, with_object(20, 26));
    s.execute("layer.new.layer", json!({})).unwrap();
    s.execute("select.rect", json!({"x": 16, "y": 22, "width": 20, "height": 20})).unwrap();
    // Without Sample All Layers the empty layer is refused: nothing is written and no History step.
    let steps = s.active().unwrap().history.past_len();
    let err = s.execute("paint.contentAwareMove", json!({"offset": [70, 0]})).unwrap_err().to_string();
    assert_eq!(err, "Could not use the Content-Aware Move tool because the selected area is empty.");
    assert_eq!(s.active().unwrap().history.past_len(), steps);
    assert!(rgba(&s, 95, 31)[3] < 0.01);
    s.execute("paint.contentAwareMove", json!({"offset": [70, 0], "sampleAllLayers": true})).unwrap();
    assert!(is_object(rgba(&s, 95, 31)), "the object is painted onto the empty layer: {:?}", rgba(&s, 95, 31));
    let fill = rgba(&s, 25, 31);
    assert!(fill[3] > 0.99 && !is_object(fill), "its old place is covered with fill: {fill:?}");
    assert!(rgba(&s, 2, 2)[3] < 0.01, "elsewhere the layer stays empty");
}

#[test]
fn content_aware_move_refuses_a_locked_layer() {
    let (mut s, paint) = refusal_session();
    s.execute("layer.select", json!({"layer": paint})).unwrap();
    s.execute("layer.setProps", json!({"layer": paint, "locks": {"pixels": true}})).unwrap();
    assert_refused(&mut s, "paint.contentAwareMove", "Could not complete your request because the layer \"Paint\" is locked");
}

#[test]
fn content_aware_move_refuses_a_hidden_layer_or_background() {
    let (mut s, paint) = refusal_session();
    let background = s.active().unwrap().doc.layers[0].id.0;
    for layer in [paint, background] {
        s.execute("layer.select", json!({"layer": layer})).unwrap();
        s.execute("layer.setProps", json!({"layer": layer, "visible": false})).unwrap();
        assert_refused(&mut s, "paint.contentAwareMove", "Could not use the Content-Aware Move tool because the target layer is hidden.");
    }
}

#[test]
fn content_aware_move_refuses_an_indexed_color_image() {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 128, "height": 64, "background": "#808080"})).unwrap();
    s.execute("image.mode.indexedColor", json!({"palette": "exact", "forced": "none", "dither": "none"})).unwrap();
    s.execute("select.rect", json!({"x": 16, "y": 22, "width": 20, "height": 20})).unwrap();
    assert_refused(
        &mut s,
        "paint.contentAwareMove",
        "Could not use the Content-Aware Move tool because it does not work with Indexed Color images (convert image to RGB Color mode to edit).",
    );
}

#[test]
fn content_aware_move_errors_about_the_drag_keep_their_text() {
    let mut s = session(80, 48, 8, "rgb");
    s.execute("select.rect", json!({"x": 8, "y": 8, "width": 16, "height": 16})).unwrap();
    for (p, text) in [(json!({"offset": [0, 0]}), "drag the selection"), (json!({"offset": [400, 0]}), "inside the canvas"), (json!({}), "missing `offset`")] {
        let err = s.execute("paint.contentAwareMove", p).unwrap_err().to_string();
        assert!(err.contains(text), "{err}");
    }
}

#[test]
fn content_aware_move_fails_gracefully() {
    let mut s = session(64, 48, 8, "rgb");
    assert!(!s.is_enabled("paint.contentAwareMove"), "no selection");
    assert!(s.execute("paint.contentAwareMove", json!({"offset": [10, 0]})).is_err());
    s.execute("select.rect", json!({"x": 10, "y": 10, "width": 10, "height": 10})).unwrap();
    assert!(s.is_enabled("paint.contentAwareMove"));
    for p in [
        json!({}),
        json!({"offset": [10]}),
        json!({"offset": "far"}),
        json!({"offset": [1e300, 0]}),
        json!({"offset": [-1e300, 1e300]}),
        json!({"offset": [0, 0]}),
        json!({"offset": [0.4, -0.4]}),
        json!({"offset": [10, 0], "mode": "bogus"}),
        json!({"offset": [10, 0], "structure": 0}),
        json!({"offset": [10, 0], "structure": 8}),
        json!({"offset": [10, 0], "structure": "high"}),
        json!({"offset": [10, 0], "color": -1}),
        json!({"offset": [10, 0], "color": 11}),
        json!({"offset": [10, 0], "color": [1]}),
        json!({"offset": [50, 0]}),
        json!({"offset": [0, -30]}),
        json!({"offset": [10, 0], "target": "mask"}),
        json!({"offset": [10, 0], "target": {"channel": 7}}),
        json!({"offset": [10, 0], "layer": 999}),
    ] {
        assert!(s.execute("paint.contentAwareMove", p.clone()).is_err(), "{p}");
    }
    assert!(s.execute("paint.contentAwareMove", json!({"offset": [10, 0], "structure": 7.0, "color": null})).is_ok());
}

/// local-image: the audit saw a grey halo around moved content. A blue disc on a warm gradient,
/// lassoed loosely with a feathered ellipse as people do: around the moved disc and in its old
/// place, everything that isn't the disc must look like the background (no grey or dark fringe).
#[test]
fn content_aware_move_leaves_no_halo() {
    let bg = |x: i32, y: i32| [0.85 - 0.001 * x as f32, 0.45 + 0.002 * y as f32, 0.1, 1.0];
    let disc = |cx: i32, cy: i32, x: i32, y: i32| ((x - cx).pow(2) + (y - cy).pow(2)) as f32 <= 100.0;
    for (depth, feather) in [(8, 0), (8, 3), (16, 3)] {
        let mut s = session(176, 96, depth, "rgb");
        paint_layer(&mut s, move |x, y| if disc(40, 48, x, y) { [0.1, 0.2, 0.9, 1.0] } else { bg(x, y) });
        s.execute("select.rect", json!({"x": 22, "y": 30, "width": 36, "height": 36, "ellipse": true, "feather": feather})).unwrap();
        s.execute("paint.contentAwareMove", json!({"offset": [96, 0]})).unwrap();
        let mut worst = (0.0f32, (0, 0), [0.0; 4]);
        for y in 26..70i32 {
            for x in 18..62i32 {
                for (cx, here) in [(40i32, x), (136, x + 96)] {
                    // Skip the moved disc itself and its anti-aliased rim.
                    if cx == 136 && ((here - 136).pow(2) + (y - 48).pow(2)) as f32 <= 13.0f32.powi(2) {
                        continue;
                    }
                    // The moved selection brings some of its old background along (as in
                    // Photoshop): either background is fine there.
                    let got = rgba(&s, here, y);
                    let off = |want: [f32; 4]| (0..3).map(|c| (got[c] - want[c]).abs()).fold(0.0, f32::max);
                    let d = if cx == 136 { off(bg(here, y)).min(off(bg(x, y))) } else { off(bg(here, y)) };
                    if d > worst.0 {
                        worst = (d, (here, y), got);
                    }
                }
            }
        }
        eprintln!("depth {depth} feather {feather}: worst {:?}", worst);
        assert!(worst.0 < 0.06, "depth {depth}, feather {feather}: halo at {:?}: {:?} (off by {})", worst.1, worst.2, worst.0);
        assert!(is_object(rgba(&s, 136, 48)), "the disc moved");
    }
}

/// local-image: on a transparent layer the moved object keeps a clean edge: what's around it stays
/// transparent rather than turning into a dark, semi-opaque fringe.
#[test]
fn content_aware_move_on_a_transparent_layer_leaves_no_fringe() {
    let mut s = session(176, 96, 8, "rgb");
    s.execute("layer.new.layer", json!({})).unwrap();
    let disc = |cx: i32, cy: i32, x: i32, y: i32| ((x - cx).pow(2) + (y - cy).pow(2)) <= 100;
    paint_layer(&mut s, move |x, y| if disc(40, 48, x, y) { [0.1, 0.2, 0.9, 1.0] } else { [0.0, 0.0, 0.0, 0.0] });
    s.execute("select.rect", json!({"x": 22, "y": 30, "width": 36, "height": 36, "ellipse": true})).unwrap();
    s.execute("paint.contentAwareMove", json!({"offset": [96, 0]})).unwrap();
    let mut worst = (0.0f32, (0, 0), [0.0; 4]);
    for y in 26..70i32 {
        for x in 18..62i32 {
            for here in [x, x + 96] {
                if here > 100 && ((here - 136).pow(2) + (y - 48).pow(2)) <= 12 * 12 {
                    continue;
                }
                let px = rgba(&s, here, y);
                if px[3] > worst.0 {
                    worst = (px[3], (here, y), px);
                }
            }
        }
    }
    eprintln!("transparent: worst {worst:?}");
    assert!(worst.0 < 0.05, "fringe at {:?}: {:?}", worst.1, worst.2);
    assert!(is_object(rgba(&s, 136, 48)), "the disc moved");
}

#[test]
fn seamless_clone_stamp_takes_the_colour_around_the_stroke() {
    // Left half dark, right half bright, both with the same fine texture: cloning dark onto bright
    // copies the texture; Seamless matches it to the bright surroundings.
    let tex = |x: i32, y: i32| ((x * 7 + y * 13) % 5) as f32 * 0.02;
    let mut s = session(120, 60, 16, "rgb");
    paint_layer(&mut s, |x, y| {
        let base = if x < 60 { 0.2 } else { 0.7 };
        [base + tex(x, y), base + tex(x, y), base + tex(x, y), 1.0]
    });
    let p = json!({"points": [[85, 30], [95, 30]], "source": [25, 30], "size": 12, "hardness": 100});
    s.execute("paint.cloneStamp", p.clone()).unwrap();
    assert!(rgba(&s, 90, 30)[0] < 0.4, "plain clone copies the dark colour");
    assert!(s.undo());
    let mut q = p;
    q["seamless"] = json!(true);
    s.execute("paint.cloneStamp", q).unwrap();
    for (x, y) in [(90, 30), (88, 28), (93, 32)] {
        let got = rgba(&s, x, y)[0];
        let want = 0.7 + tex(x - 60, y);
        assert!((got - want).abs() < 0.04, "({x},{y}) {got} vs {want}");
    }
}

#[test]
fn clone_and_heal_with_a_far_source_are_plain_errors() {
    // Upstream af3c99d8 (issue #1111): a translation whose offset saturates `Rect::translate` used
    // to sample a narrower window, relabel it full-size and index past the buffer. It is a
    // bad-params error, and the layer is untouched.
    for cmd in ["paint.cloneStamp", "paint.healingBrush"] {
        let mut s = session(40, 30, 8, "rgb");
        paint_layer(&mut s, texture);
        let before = rgba(&s, 10, 10);
        let steps = s.active().unwrap().history.past_len();
        for p in [
            json!({"points": [[10, 10]], "source": [3e9, 0]}),
            json!({"points": [[10, 10]], "source": [0, -3e9]}),
            json!({"points": [[10, 10]], "offset": [2147483647, 0]}),
            json!({"points": [[10, 10], [30, 10]], "source": [2147483640, 0]}),
        ] {
            let err = s.execute(cmd, p.clone()).expect_err(&format!("{cmd} {p}"));
            assert!(matches!(err, EngineError::BadParams { .. }), "{cmd} {p}: {err:?}");
        }
        assert_eq!(rgba(&s, 10, 10), before, "{cmd}: a refused stroke changed the layer");
        assert_eq!(s.active().unwrap().history.past_len(), steps, "{cmd}: a refused stroke recorded a history step");
        // A source far outside the canvas but inside the coordinate range still clones transparency.
        s.execute(cmd, json!({"points": [[10, 10]], "source": [1e6, 1e6]})).unwrap();
        s.execute(cmd, json!({"points": [[10, 10], [30, 10]], "source": [2147483000, 0]})).unwrap();
    }
}

/// `smoothing` (the options bar's %) overrides the session brush's amount and keeps its other
/// options; without it the stroke takes the session brush's. The UI sends 0 for a ⇧-click line.
#[test]
fn retouch_brush_takes_the_smoothing_param() {
    let mut s = session(20, 20, 8, "rgb");
    s.tools.brush.smoothing.amount = 0.6;
    s.tools.brush.smoothing.pulled_string = true;
    let brush = |p: Value| parse_brush(&s, &p, "paint.burn").unwrap().0.brush.smoothing;
    assert_eq!(brush(json!({"points": [[5, 5]]})), s.tools.brush.smoothing);
    let line = brush(json!({"points": [[5, 5]], "smoothing": 0}));
    assert_eq!(line.amount, 0.0);
    assert!(line.pulled_string);
    assert_eq!(brush(json!({"points": [[5, 5]], "smoothing": 25})).amount, 0.25);
    assert_eq!(brush(json!({"points": [[5, 5]], "smoothing": 1e9})).amount, 1.0);
    assert_eq!(brush(json!({"points": [[5, 5]], "smoothing": -5})).amount, 0.0);
}

#[test]
fn clone_stamp_samples_the_layer_and_document_its_source_was_picked_on() {
    // Upstream 9b8536f5: after the source was picked, a stroke sampled whatever layer and
    // document it painted on.
    let mut s = session(64, 64, 8, "rgb");
    paint_layer(&mut s, |x, y| [x as f32 / 64.0, y as f32 / 64.0, 0.25, 1.0]);
    let want = rgba(&s, 16, 16);
    s.execute("cloneSource.set", json!({"source": [16, 16]})).unwrap();
    let stamp = json!({"points": [[48, 48]], "size": 8, "hardness": 100});
    let cloned = |s: &Session, onto: &str| {
        let got = rgba(s, 48, 48);
        for c in 0..4 {
            assert!((got[c] - want[c]).abs() <= tol(8), "{onto}: {got:?} vs {want:?}");
        }
    };
    s.execute("layer.new.layer", json!({})).unwrap();
    s.execute("paint.cloneStamp", stamp.clone()).unwrap();
    cloned(&s, "an empty layer above the source");
    s.execute("file.new", json!({"width": 64, "height": 64, "depth": 8, "mode": "rgb"})).unwrap();
    s.execute("paint.cloneStamp", stamp.clone()).unwrap();
    cloned(&s, "another document");
    // Closing the source's document leaves nothing to sample.
    assert!(s.close(0).unwrap().is_some());
    let err = s.execute("paint.cloneStamp", stamp).unwrap_err();
    assert!(matches!(err, EngineError::BadParams { .. }), "{err:?}");
}

#[test]
fn a_cloned_block_lands_in_the_working_space_of_the_untagged_destination() {
    let mut s = session(64, 64, 8, "rgb");
    s.execute("edit.assignProfile", json!({"profile": "srgb"})).unwrap();
    let v = [0.9, 0.2, 0.2];
    paint_layer(&mut s, |_, _| [v[0], v[1], v[2], 1.0]);
    s.execute("cloneSource.set", json!({"source": [16, 16]})).unwrap();
    // Made under the default settings, so the document stays untagged.
    s.execute("file.new", json!({"width": 64, "height": 64, "depth": 8, "mode": "rgb"})).unwrap();
    s.execute("layer.new.layer", json!({})).unwrap();
    s.execute("edit.colorSettings", json!({"workingRgb": "prophoto-compat"})).unwrap();
    assert!(s.active().unwrap().doc.icc_profile.is_none(), "the destination document is untagged");
    s.execute("paint.cloneStamp", json!({"points": [[48, 48]], "size": 8, "hardness": 100})).unwrap();
    let got = rgba(&s, 48, 48);
    // The stamp keeps its look, so it is re-encoded into the space the destination is shown in.
    let mut want = [0.0f32; 3];
    let (working, settings) = (s.color.working(ColorMode::Rgb), &s.color.settings);
    Transform::new(Builtin::Srgb.profile(), &working, settings.intent(), settings.bpc).unwrap().eval(&v, &mut want).unwrap();
    assert!((0..3).any(|c| (got[c] - v[c]).abs() > 8.0 / 255.0), "the stamp kept the source samples: {got:?}");
    assert!((0..3).all(|c| (got[c] - want[c]).abs() < 0.01), "the stamp landed at {got:?}, not in the destination's space {want:?}");
}

#[test]
fn unaligned_clone_strokes_report_their_offset_without_becoming_the_aligned_pairing() {
    // Upstream b7143324: the slot's offset stayed empty after an unaligned stroke.
    let mut s = session(64, 64, 8, "rgb");
    paint_layer(&mut s, |x, y| [x as f32 / 64.0, y as f32 / 64.0, 0.25, 1.0]);
    s.execute("cloneSource.set", json!({"source": [16, 16]})).unwrap();
    for (x, y) in [(40, 30), (50, 40)] {
        s.execute("paint.cloneStamp", json!({"points": [[x, y]], "size": 8, "hardness": 100, "aligned": false})).unwrap();
        let listed = s.execute("cloneSource.list", json!({})).unwrap();
        assert_eq!(listed["sources"][0]["offset"], json!([16.0 - f64::from(x), 16.0 - f64::from(y)]), "stroke at {x},{y}");
        assert!(s.presets.clone.active().anchor.is_none(), "reporting an offset must not start aligned sampling");
    }
}

#[test]
fn clone_onto_a_layer_without_alpha_leaves_pixels_whose_source_is_off_the_canvas() {
    // Upstream 967e987e: a surface without alpha reads as its default colour outside the canvas,
    // and that colour was cloned as if it were a sample.
    let mut s = session(64, 64, 8, "rgb");
    s.edit("no alpha", |doc, active| {
        let surf = doc.layer_mut(active.unwrap()).unwrap().surface_mut().unwrap();
        let fmt = PixelFormat::new(surf.format().mode, surf.format().sample, false);
        let mut opaque = Surface::with_default(fmt, &[0.0, 0.0, 1.0]);
        opaque.fill_rect(Rect::new(0, 0, 8, 8), &[1.0, 0.0, 0.0]);
        opaque.fill_rect(Rect::new(24, 24, 40, 40), &[0.0, 1.0, 0.0]);
        *surf = opaque;
        Ok(())
    })
    .unwrap();
    s.execute("paint.cloneStamp", json!({"points": [[32, 32]], "source": [0, 0], "size": 12, "hardness": 100})).unwrap();
    assert_eq!(rgba(&s, 34, 34), [1.0, 0.0, 0.0, 1.0], "a source inside the canvas is cloned");
    assert_eq!(rgba(&s, 29, 29), [0.0, 1.0, 0.0, 1.0], "a source off the canvas clones nothing");
    let d = s.active().unwrap();
    assert!(!d.doc.layer(d.active_layer.unwrap()).unwrap().surface().unwrap().format().alpha, "the layer keeps its format");
}

#[test]
fn sharpen_with_protect_detail_gives_a_step_a_low_halo_that_follows_strength() {
    // Upstream 0f205f03 (#12938): Protect Detail clamped each pixel to its 3×3 range, which always
    // holds the pixel itself, so a step did not change. One hard 40 px click on a grey 96 | 160
    // step; the reference application gives 90 | 164 at the edge at 100 % and 93 | 162 at 50 %.
    let level = |s: &Session, x: i32| (rgba(s, x, 20)[0] * 255.0).round() as i32;
    for (strength, dark, light, within) in [(100, 90, 164, 3), (50, 93, 162, 2), (1, 96, 160, 0)] {
        let mut s = session(80, 40, 8, "rgb");
        paint_layer(&mut s, |x, _| {
            let g = if x < 40 { 96.0 / 255.0 } else { 160.0 / 255.0 };
            [g, g, g, 1.0]
        });
        s.execute("paint.sharpen", json!({"points": [[40, 20]], "size": 40, "hardness": 100, "strength": strength})).unwrap();
        let (d, l) = (level(&s, 39), level(&s, 40));
        assert!((d - dark).abs() <= within && (l - light).abs() <= within, "{strength} %: {d} | {l}, want {dark} | {light} ± {within}");
    }
}
