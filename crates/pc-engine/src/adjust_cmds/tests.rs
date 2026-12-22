use super::*;

const DEPTHS: [u64; 3] = [8, 16, 32];
const MODES: [&str; 4] = ["rgb", "gray", "cmyk", "lab"];

/// A LUT path that names a device is refused instead of read without end.
#[cfg(unix)]
#[test]
fn lut_file_reads_refuse_devices() {
    assert!(read_file("/dev/zero").is_none());
}

fn session(depth: u64, mode: &str) -> Session {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 48, "height": 32, "depth": depth, "mode": mode})).unwrap();
    paint(&mut s, |x, y| [0.1 + x as f32 / 60.0, 0.2 + y as f32 / 50.0, 0.6 - x as f32 / 120.0, 1.0]);
    s
}

fn paint(s: &mut Session, f: impl Fn(i32, i32) -> [f32; 4]) {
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

fn rgba(s: &Session, x: i32, y: i32) -> [f32; 4] {
    let d = s.active().unwrap();
    d.doc.layer(d.active_layer.unwrap()).unwrap().surface().unwrap().rgba(x, y)
}

fn changed(a: [f32; 4], b: [f32; 4]) -> f32 {
    (0..3).map(|c| (a[c] - b[c]).abs()).fold(0.0, f32::max)
}

fn doc(s: &Session) -> &Document {
    &s.active().unwrap().doc
}

#[test]
fn destructive_adjustments_all_depths_and_modes_one_undo_step() {
    let cases: [(&str, Value); 4] = [
        ("image.adjustments.shadowsHighlights", json!({"shadowAmount": 80, "blackClip": 0, "whiteClip": 0})),
        ("image.adjustments.replaceColor", json!({"color": "#4d66cc", "fuzziness": 200, "hue": 90, "saturation": 30})),
        ("image.adjustments.matchColor", json!({"neutralize": true, "intensity": 50})),
        ("image.adjustments.hdrToning", json!({"strength": 2, "exposure": 0.5})),
    ];
    for (id, params) in &cases {
        for depth in DEPTHS {
            for mode in MODES {
                let mut s = session(depth, mode);
                let before = rgba(&s, 3, 3);
                let steps = s.active().unwrap().history.past_len();
                s.execute(id, params.clone()).unwrap_or_else(|e| panic!("{id} {depth} {mode}: {e}"));
                let after = rgba(&s, 3, 3);
                // Gray documents can't show hue changes from Replace Color at a gray pixel.
                if !(mode == "gray" && (id.ends_with("replaceColor") || id.ends_with("matchColor"))) {
                    assert!(changed(before, after) > 1e-3, "{id} {depth} {mode}: {before:?} → {after:?}");
                }
                assert_eq!(s.active().unwrap().history.past_len(), steps + 1, "{id}: one history step");
                s.execute("edit.undo", json!({})).unwrap();
                assert!(changed(before, rgba(&s, 3, 3)) < 1e-6, "{id} undo");
            }
        }
    }
}

#[test]
fn destructive_adjustments_respect_selection() {
    let mut s = session(8, "rgb");
    s.execute("select.all", json!({})).ok();
    s.edit("sel", |doc, _| {
        let mut sel = Surface::new(photocraft_color::PixelFormat::GRAY8);
        sel.write_region(Rect::new(0, 0, 10, 32), &vec![1.0; 320]);
        doc.selection = Some(sel);
        Ok(())
    })
    .unwrap();
    let outside = rgba(&s, 30, 5);
    let inside = rgba(&s, 5, 5);
    s.execute("image.adjustments.shadowsHighlights", json!({"shadowAmount": 100, "blackClip": 0, "whiteClip": 0})).unwrap();
    assert!(changed(inside, rgba(&s, 5, 5)) > 1e-3);
    assert_eq!(outside, rgba(&s, 30, 5));
}

#[test]
fn match_color_from_another_document() {
    let mut s = session(8, "rgb");
    s.execute("file.new", json!({"width": 16, "height": 16, "background": "#e05010"})).unwrap();
    // The target is document 0.
    s.execute("document.activate", json!({"document": 0})).unwrap();
    let before = rgba(&s, 10, 10);
    s.execute("image.adjustments.matchColor", json!({"source": 1})).unwrap();
    let after = rgba(&s, 10, 10);
    assert!(after[0] > before[0] && after[2] < before[2], "{before:?} → {after:?}");
    // Fade 100 is a no-op; a bad source index is an error.
    s.execute("edit.undo", json!({})).unwrap();
    s.execute("image.adjustments.matchColor", json!({"source": 1, "fade": 100})).unwrap();
    assert!(changed(before, rgba(&s, 10, 10)) < 2.0 / 255.0);
    assert!(s.execute("image.adjustments.matchColor", json!({"source": 7})).is_err());
    // Source "None" with default options is a no-op.
    let now = rgba(&s, 10, 10);
    s.execute("image.adjustments.matchColor", json!({})).unwrap();
    assert!(changed(now, rgba(&s, 10, 10)) < 2.0 / 255.0);
}

#[test]
fn hdr_toning_flattens() {
    let mut s = session(16, "rgb");
    s.execute("layer.new.layer", json!({})).unwrap();
    assert_eq!(doc(&s).layers.len(), 2);
    s.execute("image.adjustments.hdrToning", json!({})).unwrap();
    assert_eq!(doc(&s).layers.len(), 1);
    assert_eq!(doc(&s).layers[0].name, "Background");
}

#[test]
fn disabled_without_pixels() {
    let mut s = session(8, "rgb");
    s.execute("layer.newAdjustmentLayer.invert", json!({})).unwrap();
    for id in ["image.adjustments.shadowsHighlights", "image.adjustments.replaceColor", "image.adjustments.matchColor"] {
        assert!(!s.is_enabled(id), "{id}");
    }
    assert!(s.is_enabled("image.adjustments.hdrToning"));
    assert!(!Session::new().is_enabled("image.adjustments.hdrToning"));
}

#[test]
fn selective_color_layer_and_destructive() {
    for depth in DEPTHS {
        for mode in ["rgb", "cmyk", "lab"] {
            let mut s = session(depth, mode);
            paint(&mut s, |_, _| [0.9, 0.1, 0.1, 1.0]);
            let before = rgba(&s, 1, 1);
            // Reds: −100 % cyan (absolute) makes red redder; +100 % black darkens.
            s.execute("image.adjustments.selectiveColor", json!({"method": "absolute", "reds": [0, 0, 0, 60]})).unwrap();
            let after = rgba(&s, 1, 1);
            assert!(after[0] < before[0] - 0.05, "{depth} {mode}: {before:?} → {after:?}");
        }
    }
    let mut s = session(8, "rgb");
    let r = s.execute("layer.newAdjustmentLayer.selectiveColor", json!({"colors": "blues", "yellow": 40})).unwrap();
    let id = photocraft_doc::LayerId(r["layer"].as_u64().unwrap());
    let get = |s: &Session| match &doc(s).layer(id).unwrap().content {
        LayerContent::Adjustment(Adjustment::SelectiveColor { relative, adjustments }) => (*relative, *adjustments),
        other => panic!("{other:?}"),
    };
    assert_eq!(get(&s).1[4], [0.0, 0.0, 40.0, 0.0]);
    // Properties edits merge one range at a time.
    s.execute("layer.setAdjustment", json!({"layer": id.0, "colors": "neutrals", "black": -20, "method": "absolute"})).unwrap();
    let (rel, a) = get(&s);
    assert!(!rel);
    assert_eq!(a[4][2], 40.0);
    assert_eq!(a[7][3], -20.0);
    // No parameters: reset.
    s.execute("layer.setAdjustment", json!({"layer": id.0})).unwrap();
    assert_eq!(get(&s), (true, [[0.0; 4]; 9]));
}

#[test]
fn color_lookup_builtin_data_and_errors() {
    let mut s = session(8, "rgb");
    let r = s.execute("layer.newAdjustmentLayer.colorLookup", json!({"lut": "dayForNight"})).unwrap();
    let id = photocraft_doc::LayerId(r["layer"].as_u64().unwrap());
    let px = photocraft_compose::render(doc(&s), Rect::from_xywh(40, 30, 1, 1)).px[0];
    assert!(px[2] > px[0], "night is blue: {px:?}");
    // Switching interpolation keeps the table.
    s.execute("layer.setAdjustment", json!({"layer": id.0, "interpolation": "tetrahedral", "dither": true})).unwrap();
    match &doc(&s).layer(id).unwrap().content {
        LayerContent::Adjustment(Adjustment::ColorLookup { lut: Some(_), size: 33, tetrahedral: true, dither: true, name, .. }) => {
            assert_eq!(name, "Day for Night")
        }
        other => panic!("{other:?}"),
    }
    // Embedded .cube text (an inverting LUT) applied destructively, at every depth.
    let mut cube = String::from("LUT_3D_SIZE 2\n");
    for b in 0..2 {
        for g in 0..2 {
            for r in 0..2 {
                cube.push_str(&format!("{} {} {}\n", 1 - r, 1 - g, 1 - b));
            }
        }
    }
    for depth in DEPTHS {
        let mut s = session(depth, "rgb");
        let before = rgba(&s, 5, 5);
        s.execute("image.adjustments.colorLookup", json!({"data": cube, "fileName": "invert.cube"})).unwrap();
        let after = rgba(&s, 5, 5);
        for c in 0..3 {
            assert!((after[c] - (1.0 - before[c])).abs() < 2.0 / 255.0, "{depth}: {before:?} {after:?}");
        }
    }
    assert!(s.execute("image.adjustments.colorLookup", json!({"lut": "nope"})).is_err());
    assert!(s.execute("image.adjustments.colorLookup", json!({"data": "LUT_3D_SIZE 3\n0 0 0\n"})).is_err());
    assert!(s.execute("layer.newAdjustmentLayer.colorLookup", json!({"file": "/nonexistent/x.cube"})).is_err());
    let looks = s.execute("image.adjustments.colorLookup.list", json!({})).unwrap();
    assert_eq!(looks.as_array().unwrap().len(), li_color::lutfile::BUILTIN.len());
}

#[test]
fn new_kinds_round_trip_through_psd_and_pcraft() {
    let mut s = session(8, "rgb");
    s.execute("layer.newAdjustmentLayer.selectiveColor", json!({"reds": [10, -20, 30, -40], "method": "absolute"})).unwrap();
    s.execute("layer.newAdjustmentLayer.colorLookup", json!({"lut": "warm", "dither": true})).unwrap();
    let d = doc(&s).clone();
    let bytes = photocraft_io::export(&d, "x.psd", &Default::default()).unwrap().bytes;
    let back = photocraft_io::import("x.psd", &bytes).unwrap().document;
    let kinds: Vec<&str> = back
        .layers
        .iter()
        .filter_map(|l| match &l.content {
            LayerContent::Adjustment(a) => Some(crate::commands::adjustment_kind(a)),
            _ => None,
        })
        .collect();
    assert_eq!(kinds, ["selectiveColor", "colorLookup"]);
    let pc = photocraft_format::save_to_bytes(&d, &Default::default()).unwrap();
    let again = photocraft_format::load_from_bytes(&pc).unwrap();
    for (a, b) in d.layers.iter().zip(&again.layers) {
        assert_eq!(a.content, b.content);
    }
}

fn mask_at(s: &Session, x: i32, y: i32) -> f32 {
    let d = s.active().unwrap();
    d.doc.layer(d.active_layer.unwrap()).unwrap().mask.as_ref().unwrap().surface.sample_channel(x, y, 0)
}

/// #780: with the layer mask targeted, Invert (⌘I) inverts the mask, past the canvas too, and
/// leaves the layer's pixels alone; one history step.
#[test]
fn invert_with_the_mask_targeted_inverts_the_mask() {
    for depth in DEPTHS {
        let mut s = session(depth, "rgb");
        s.execute("select.rect", json!({"x": 24, "y": 0, "width": 24, "height": 32})).unwrap();
        s.execute("layer.layerMask.revealSelection", json!({})).unwrap();
        s.execute("select.deselect", json!({})).unwrap();
        let (pixels, off_canvas) = (rgba(&s, 3, 3), mask_at(&s, -500, 3));
        let steps = s.active().unwrap().history.past_len();
        s.execute("image.adjustments.invert", json!({"target": "mask"})).unwrap();
        assert_eq!((mask_at(&s, 3, 3), mask_at(&s, 30, 3)), (1.0, 0.0), "depth {depth}");
        assert_eq!(mask_at(&s, -500, 3), 1.0 - off_canvas, "the mask's untouched area inverts too");
        assert_eq!(rgba(&s, 3, 3), pixels, "the layer is untouched");
        assert_eq!(s.active().unwrap().history.past_len(), steps + 1);
        // Through a selection, only the selected part.
        s.execute("select.rect", json!({"x": 0, "y": 0, "width": 10, "height": 32})).unwrap();
        s.execute("image.adjustments.invert", json!({"target": "mask"})).unwrap();
        assert_eq!((mask_at(&s, 3, 3), mask_at(&s, 12, 3), mask_at(&s, 30, 3)), (0.0, 1.0, 0.0));
        for _ in 0..3 {
            s.undo(); // invert, select, invert
        }
        assert_eq!((mask_at(&s, 3, 3), mask_at(&s, 30, 3), mask_at(&s, -500, 3)), (0.0, 1.0, off_canvas));
    }
}

/// #780: a targeted mask enables Invert (and filters) on layers without pixels, such as an
/// adjustment layer; viewing the mask (⌥-click) targets it too.
#[test]
fn a_targeted_mask_enables_editing_it_on_any_layer() {
    let mut s = session(8, "rgb");
    s.execute("layer.newAdjustmentLayer.levels", json!({})).unwrap();
    s.execute("layer.layerMask.revealAll", json!({})).unwrap();
    let mask = json!({"target": "mask"});
    assert!(!s.is_enabled("image.adjustments.invert"), "no pixels to invert");
    assert!(s.is_enabled_with("image.adjustments.invert", &mask));
    assert!(s.is_enabled_with("filter.blur.gaussianBlur", &mask));
    assert!(!s.is_enabled_with("image.adjustments.desaturate", &mask), "only what edits the mask");
    s.execute("image.adjustments.invert", mask.clone()).unwrap();
    assert_eq!((mask_at(&s, 3, 3), mask_at(&s, -500, -500)), (0.0, 0.0), "reveal all → hide all");
    s.execute("view.layerMask", json!({"mode": "gray"})).unwrap();
    assert!(s.is_enabled("image.adjustments.invert"), "the mask view targets the mask");
    s.execute("image.adjustments.invert", json!({})).unwrap();
    assert_eq!(mask_at(&s, 3, 3), 1.0);
    // A filter on a pixel layer's targeted mask leaves the pixels alone.
    s.execute("layer.delete", json!({})).unwrap();
    s.execute("select.rect", json!({"x": 24, "y": 0, "width": 24, "height": 32})).unwrap();
    s.execute("layer.layerMask.revealSelection", json!({})).unwrap();
    s.execute("select.deselect", json!({})).unwrap();
    let pixels = rgba(&s, 23, 3);
    s.execute("filter.blur.gaussianBlur", json!({"radius": 3, "target": "mask"})).unwrap();
    assert!(mask_at(&s, 23, 3) > 0.0 && mask_at(&s, 23, 3) < 1.0, "the mask's edge is blurred");
    assert_eq!(rgba(&s, 23, 3), pixels);
    // No mask: an error, not the layer's pixels.
    s.execute("layer.layerMask.delete", json!({})).unwrap();
    assert!(!s.is_enabled_with("image.adjustments.invert", &mask));
    assert!(s.execute("image.adjustments.invert", mask).is_err());
    assert_eq!(rgba(&s, 23, 3), pixels);
}

#[test]
fn lookup_nondefault_domain_matches_develop_and_survives_parameter_updates() {
    let cube = "TITLE \"Domain fixture\"\nLUT_3D_SIZE 2\nDOMAIN_MIN -1 0 0.25\nDOMAIN_MAX 1 2 0.75\n0 0 0\n1 0 0\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n";
    let adjustment = lookup_from_params(&json!({"data": cube, "fileName": "domain.cube"}), None).unwrap();
    let domain = photocraft_doc::LutDomain { min: [-1.0, 0.0, 0.25], max: [1.0, 2.0, 0.75] };
    assert!(matches!(&adjustment, Adjustment::ColorLookup { domain: Some(d), tetrahedral: true, .. } if *d == domain));
    let develop = lightcraft_pipeline::lut::Lut3d::parse_cube(cube).unwrap();
    for input in [[0.0, 0.5, 0.5], [1.0, 1.0, 0.75], [-2.0, 3.0, 0.0]] {
        let mut buffer = photocraft_compose::Buffer::filled(Rect::new(0, 0, 1, 1), [input[0], input[1], input[2], 1.0]);
        photocraft_compose::adjust::apply(&adjustment, &mut buffer);
        let expected = develop.apply(input);
        for c in 0..3 {
            assert!((buffer.px[0][c] - expected[c]).abs() < 1e-6);
        }
        assert_eq!(buffer.px[0][3], 1.0);
    }
    let updated = lookup_from_params(&json!({"dither": true, "tetrahedral": false}), Some(&adjustment)).unwrap();
    assert!(matches!(updated, Adjustment::ColorLookup { domain: Some(d), dither: true, tetrahedral: false, .. } if d == domain));
    let replaced = lookup_from_params(&json!({"lut": LOOKS[0].0}), Some(&adjustment)).unwrap();
    assert!(matches!(replaced, Adjustment::ColorLookup { domain: None, .. }));
    let cleared = lookup_from_params(&json!({"lut": "none"}), Some(&adjustment)).unwrap();
    assert!(matches!(cleared, Adjustment::ColorLookup { domain: None, lut: None, .. }));
}

/// Black & White's Auto spreads an image's greys wider than the default mix, leaves the weights of
/// colours the image lacks at their defaults, and changes nothing in the document.
#[test]
fn black_white_auto_spreads_the_greys() {
    use crate::adjust_params::{BW_DEFAULTS, HUE_RANGES};
    // A red and a blue the default mix turns into the same grey (0.43).
    let (red, blue) = ([0.776, 0.2, 0.2], [0.29, 0.29, 1.0]);
    let gray = |c: [f32; 3], w: &[f32; 6]| photocraft_compose::adjust::black_white_gray(c, w);
    let w = auto_black_white(&[red, blue]);
    let gap = |w: &[f32; 6]| (gray(red, w) - gray(blue, w)).abs();
    assert!(gap(&BW_DEFAULTS) < 0.01);
    assert!(gap(&w) > 1.0 / 32.0, "{w:?}: {}", gap(&w));
    assert!(w.iter().all(|v| (0.0..=150.0).contains(v)), "{w:?}");
    // Yellows, greens, cyans and magentas aren't in the image: they keep their defaults.
    for k in [1, 2, 3, 5] {
        assert_eq!(w[k], BW_DEFAULTS[k], "{}", HUE_RANGES[k]);
    }
    // A grey image (and no pixels at all) keeps the default mix.
    assert_eq!(auto_black_white(&[[0.2; 3], [0.7; 3]]), BW_DEFAULTS);
    assert_eq!(auto_black_white(&[]), BW_DEFAULTS);

    // The command: an adjustment layer reads the image under it; the document is unchanged.
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 20, "height": 10})).unwrap();
    paint(&mut s, |x, _| if x < 10 { [0.776, 0.2, 0.2, 1.0] } else { [0.29, 0.29, 1.0, 1.0] });
    let id = s.execute("layer.newAdjustmentLayer.blackWhite", json!({})).unwrap()["layer"].as_u64().unwrap();
    let rev = s.active().unwrap().revision;
    let r = s.execute("image.adjustments.blackWhite.auto", json!({"layer": id})).unwrap();
    let got: Vec<f32> = HUE_RANGES.iter().map(|k| r[*k].as_f64().unwrap() as f32).collect();
    assert_eq!(got, w.to_vec());
    assert_eq!(s.active().unwrap().revision, rev, "nothing changes");
    assert!(s.execute("image.adjustments.blackWhite.auto", json!({"layer": 999})).is_err());
    assert!(s.execute("image.adjustments.blackWhite.auto", json!({"layer": "x"})).is_err());

    // A layer above the adjustment isn't part of what it adjusts.
    s.execute("layer.new.layer", json!({})).unwrap();
    paint(&mut s, |_, _| [0.5, 0.5, 0.5, 1.0]);
    assert_eq!(s.execute("image.adjustments.blackWhite.auto", json!({"layer": id})).unwrap(), r);

    // Sampling a big canvas still finds a thin painted stripe.
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 512, "height": 512, "background": "transparent"})).unwrap();
    paint(&mut s, |x, y| match (x, y < 256) {
        (1, true) => [0.776, 0.2, 0.2, 1.0],
        (1, false) => [0.29, 0.29, 1.0, 1.0],
        _ => [0.0; 4],
    });
    let r = s.execute("image.adjustments.blackWhite.auto", json!({})).unwrap();
    let got: Vec<f32> = HUE_RANGES.iter().map(|k| r[*k].as_f64().unwrap() as f32).collect();
    assert_eq!(got, w.to_vec());
}

fn history_steps(s: &Session) -> usize {
    s.active().unwrap().history.past_len()
}

/// Hue/Saturation is greyed, and refused with the alert and no history step.
fn assert_hue_saturation_refused(s: &mut Session, case: &str) {
    assert!(!s.is_enabled(HUE_SATURATION_ID), "{case}: greyed");
    let before = history_steps(s);
    let err = s.execute(HUE_SATURATION_ID, json!({"saturation": -50})).unwrap_err().to_string();
    assert!(err.contains(HUE_SATURATION_UNAVAILABLE), "{case}: {err}");
    assert_eq!(history_steps(s), before, "{case}: no history step");
}

#[test]
fn a_hidden_pixel_layer_refuses_hue_saturation() {
    let mut s = session(8, "rgb");
    s.execute("layer.setProps", json!({"visible": false})).unwrap();
    assert_hue_saturation_refused(&mut s, "hidden pixel layer");
    assert!(s.is_enabled("image.adjustments.brightnessContrast"), "the other adjustments still run on it");
}

#[test]
fn a_targeted_layer_mask_refuses_hue_saturation() {
    let mut s = session(8, "rgb");
    s.execute("layer.layerMask.revealAll", json!({})).unwrap();
    assert!(s.is_enabled(HUE_SATURATION_ID), "the layer's pixels are targeted");
    assert!(!s.is_enabled_with(HUE_SATURATION_ID, &json!({"target": "mask"})), "an explicit mask target");
    s.execute("view.layerMask", json!({"mode": "gray"})).unwrap();
    assert_hue_saturation_refused(&mut s, "viewed layer mask");
}

#[test]
fn a_multichannel_document_refuses_hue_saturation() {
    let mut s = session(8, "rgb");
    s.execute("image.mode.multichannel", json!({})).unwrap();
    assert_hue_saturation_refused(&mut s, "Multichannel");
}

#[test]
fn hue_saturation_on_an_empty_layer_stops_with_the_empty_layer_alert() {
    let mut s = session(8, "rgb");
    s.execute("layer.new.layer", json!({})).unwrap();
    let before = history_steps(&s);
    let err = s.execute(HUE_SATURATION_ID, json!({"saturation": -50})).unwrap_err().to_string();
    assert!(err.contains(HUE_SATURATION_EMPTY), "{err}");
    assert_eq!(history_steps(&s), before, "no history step");
}

#[test]
fn hue_saturation_keeps_working_on_visible_pixels() {
    let mut transparency_locked = session(8, "rgb");
    transparency_locked.execute("layer.setProps", json!({"locks": {"transparency": true}})).unwrap();
    let mut indexed = session(8, "rgb");
    indexed.execute("image.mode.indexedColor", json!({})).unwrap();
    for (mut s, case) in [
        (session(8, "rgb"), "RGB 8 bit"),
        (session(16, "rgb"), "RGB 16 bit"),
        (session(32, "rgb"), "RGB 32 bit"),
        (session(8, "cmyk"), "CMYK"),
        (session(8, "lab"), "Lab"),
        (indexed, "Indexed Color"),
        (transparency_locked, "Lock transparent pixels"),
    ] {
        assert!(s.is_enabled(HUE_SATURATION_ID), "{case}: available");
        let before = history_steps(&s);
        s.execute(HUE_SATURATION_ID, json!({"saturation": -50})).unwrap_or_else(|e| panic!("{case}: {e}"));
        assert_eq!(history_steps(&s), before + 1, "{case}: one history step");
    }
}
