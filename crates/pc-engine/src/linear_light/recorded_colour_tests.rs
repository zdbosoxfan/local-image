//! Colours that adjustments and filters keep as parameters show as picked in linear light.
use super::painting_tests::{BYTES, PICKED, assert_shows, session};
use super::parameters::filter_colors;
use super::*;
use photocraft_doc::Adjustment;

fn gradient_map() -> Value {
    json!({"stops": [[0, PICKED], [1, PICKED]]})
}

fn active_layer(s: &Session) -> &Layer {
    let state = s.active().unwrap();
    state.doc.layer(state.active_layer.unwrap()).unwrap()
}

#[test]
fn a_gradient_map_shows_the_picked_stops() {
    let mut s = session("rgb", "#808080");
    s.execute("image.adjustments.gradientMap", gradient_map()).unwrap();
    assert_shows(&s, 8, 8, BYTES, "on the pixels");

    let mut s = session("rgb", "#808080");
    s.execute("layer.newAdjustmentLayer.gradientMap", gradient_map()).unwrap();
    assert_shows(&s, 8, 8, BYTES, "as a layer");

    let mut s = session("rgb", "#808080");
    s.execute("layer.newAdjustmentLayer.gradientMap", json!({})).unwrap();
    s.execute("layer.setAdjustment", gradient_map()).unwrap();
    assert_shows(&s, 8, 8, BYTES, "edited");
    s.execute("layer.setAdjustment", json!({"dither": false})).unwrap();
    assert_shows(&s, 8, 8, BYTES, "edited without the stops");
}

#[test]
fn a_gradient_map_keeps_its_look_through_the_depths_and_profiles() {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 32, "height": 32, "background": "#808080"})).unwrap();
    s.execute("layer.newAdjustmentLayer.gradientMap", gradient_map()).unwrap();
    for (cmd, params) in [
        ("image.mode.bits32", json!({})),
        ("edit.convertToProfile", json!({"profile": "srgb"})),
        ("edit.convertToProfile", json!({"profile": "linear-srgb"})),
        ("image.mode.bits8", json!({})),
    ] {
        s.execute(cmd, params).unwrap();
        assert_shows(&s, 8, 8, BYTES, cmd);
    }
}

#[test]
fn a_gradient_map_copied_to_another_document_keeps_its_look() {
    for from in [8, 32] {
        let mut s = Session::new();
        for depth in [from, 40 - from] {
            s.execute("file.new", json!({"width": 32, "height": 32, "background": "#808080"})).unwrap();
            if depth == 32 {
                s.execute("image.mode.bits32", json!({})).unwrap();
            }
        }
        s.execute("document.activate", json!({"document": 0})).unwrap();
        s.execute("layer.newAdjustmentLayer.gradientMap", gradient_map()).unwrap();
        s.execute("layer.copyToDocument", json!({"document": 1})).unwrap();
        assert_shows(&s, 8, 8, BYTES, &format!("from {from} bits"));
    }
}

#[test]
fn a_black_and_white_tint_is_stored_as_the_document_stores_colours() {
    let tint = |s: &Session| match &active_layer(s).content {
        LayerContent::Adjustment(Adjustment::BlackWhite { tint, .. }) => tint.unwrap(),
        _ => panic!("no Black & White layer"),
    };
    let mut s = session("rgb", "#808080");
    s.execute("layer.newAdjustmentLayer.blackWhite", json!({"tint": true, "tintColor": PICKED})).unwrap();
    let [r, g, b, _] = stored_color(&s.active().unwrap().doc, [133.0 / 255.0, 200.0 / 255.0, 40.0 / 255.0, 1.0]);
    let near = |got: [f32; 3], want: [f32; 3]| got.iter().zip(want).all(|(g, w)| (g - w).abs() < 2e-3);
    assert!(near(tint(&s), [r, g, b]), "{:?}", tint(&s));
    s.execute("image.mode.bits8", json!({})).unwrap();
    assert!(near(tint(&s), [133.0 / 255.0, 200.0 / 255.0, 40.0 / 255.0]), "{:?}", tint(&s));
}

/// Photo Filter decodes its colour itself, so it stays as picked at every depth.
#[test]
fn a_photo_filter_colour_stays_as_picked() {
    let mut s = session("rgb", "#808080");
    s.execute("layer.newAdjustmentLayer.photoFilter", json!({"color": PICKED})).unwrap();
    let LayerContent::Adjustment(Adjustment::PhotoFilter { color, .. }) = &active_layer(&s).content else { panic!("no Photo Filter layer") };
    assert!((color[0] - 133.0 / 255.0).abs() < 1e-3, "{color:?}");
}

/// Runs a filter whose colour covers (1, 1), given in its params or as the tool colour.
fn filtered(s: &mut Session, explicit: bool) {
    let mut params = json!({"scale": 50, "edge": "color"});
    params["edgeColor"] = json!(PICKED);
    if explicit {
        s.execute("filter.lensCorrection", params).unwrap();
    } else {
        s.execute("tools.setColors", json!({"foreground": PICKED, "background": PICKED})).unwrap();
        s.execute("filter.gallery.stainedGlass", json!({"cellSize": 2, "borderThickness": 20, "lightIntensity": 0})).unwrap();
    }
}

#[test]
fn a_colour_given_to_a_filter_shows_as_picked() {
    let mut s = session("rgb", "#808080");
    filtered(&mut s, true);
    assert_shows(&s, 1, 1, BYTES, "Lens Correction");

    let mut s = session("rgb", "#808080");
    s.execute("filter.stylize.tiles", json!({"count": 2, "maxOffset": 90, "fill": "foreground", "seed": 3, "foreground": PICKED})).unwrap();
    let doc = &s.active().unwrap().doc;
    let near = |p: &[u8; 4]| p.iter().zip(BYTES).all(|(p, b)| p.abs_diff(b) <= 1);
    assert!(picked_rgba8(doc, None, doc.bounds()).iter().any(near), "no gap between the tiles has the picked colour");
}

#[test]
fn a_smart_filter_keeps_its_colour_through_editing_and_the_depths() {
    let mut s = session("rgb", "#808080");
    s.execute("layer.smartObjects.convertToSmartObject", json!({})).unwrap();
    filtered(&mut s, true);
    assert_shows(&s, 1, 1, BYTES, "recorded");
    for (cmd, params) in [
        ("image.mode.bits8", json!({})),
        ("layer.smartFilter.setParams", json!({"index": 0, "params": {"scale": 60}})),
        ("image.mode.bits32", json!({})),
        ("layer.smartFilter.setParams", json!({"index": 0, "params": {"scale": 50}})),
    ] {
        s.execute(cmd, params).unwrap();
        assert_shows(&s, 1, 1, BYTES, cmd);
    }
    s.execute("layer.smartFilter.setParams", json!({"index": 0, "params": {"edgeColor": "#204080"}})).unwrap();
    assert_shows(&s, 1, 1, [0x20, 0x40, 0x80], "edited");
}

#[test]
fn every_colour_a_filter_records_is_converted() {
    let doc = session("rgb", "white").active().unwrap().doc.clone();
    let stored = stored_color(&doc, [133.0 / 255.0, 200.0 / 255.0, 40.0 / 255.0, 1.0]);
    let is_stored = |v: &Value| crate::commands::parse_color(v).unwrap().iter().zip(stored).all(|(g, w)| (g - w).abs() < 2e-3);
    let cases = [
        ("filter.stylize.tiles", json!({"foreground": PICKED, "background": PICKED}), vec!["/foreground", "/background"]),
        ("filter.render.lightingEffects", json!({"color": PICKED}), vec!["/color"]),
        ("filter.lensCorrection", json!({"edgeColor": PICKED}), vec!["/edgeColor"]),
        ("image.adjustments.gradientMap", json!({"stops": [[0, PICKED], [1, PICKED]]}), vec!["/stops/0/1", "/stops/1/1"]),
        ("image.adjustments.blackWhite", json!({"tintColor": PICKED}), vec!["/tintColor"]),
        (
            "filter.filterGallery",
            json!({"foreground": PICKED, "effects": [{"filter": "neonGlow", "params": {"glowColor": PICKED}}, {"filter": "neonGlow", "glowColor": PICKED}]}),
            vec!["/foreground", "/effects/0/params/glowColor", "/effects/1/glowColor"],
        ),
    ];
    for (command, params, colours) in cases {
        let mut params = params;
        filter_colors(command, &mut params, &mut storing(&doc));
        for at in colours {
            assert!(is_stored(params.pointer(at).unwrap()), "{command} {at}: {params}");
        }
    }
    let mut photo_filter = json!({"color": PICKED});
    filter_colors("image.adjustments.photoFilter", &mut photo_filter, &mut storing(&doc));
    assert_eq!(photo_filter, json!({"color": PICKED}));
}

#[test]
fn a_displacement_map_of_linear_light_moves_pixels_as_the_encoded_one() {
    let displaced = |linear: bool| {
        let mut s = Session::new();
        s.execute("file.new", json!({"width": 32, "height": 32, "background": "#c04080"})).unwrap();
        if linear {
            s.execute("image.mode.bits32", json!({})).unwrap();
        }
        s.execute("file.new", json!({"width": 32, "height": 32, "background": "white"})).unwrap();
        s.execute("paint.gradient", json!({"from": [0, 0], "to": [32, 0], "colors": ["#000000", "#ffffff"], "dither": false})).unwrap();
        s.execute("filter.distort.displace", json!({"mapDocument": 0, "horizontal": 20, "vertical": 0})).unwrap();
        photocraft_compose::flatten(&s.active().unwrap().doc).px
    };
    let (want, got) = (displaced(false), displaced(true));
    let off = want.iter().zip(&got).map(|(w, g)| (w[0] - g[0]).abs()).fold(0.0, f32::max);
    assert!(off < 0.02, "off by {off}");
}

#[test]
fn an_image_trace_gives_the_colours_on_the_canvas() {
    let mut s = session("rgb", PICKED);
    s.execute("layer.vectorize", json!({"params": {"preset": "logo"}})).unwrap();
    // Only the traced shapes.
    let bottom = s.active().unwrap().doc.layers[0].id.0;
    s.execute("layer.setProps", json!({"layer": bottom, "visible": false})).unwrap();
    assert_shows(&s, 16, 16, BYTES, "traced");
}

#[test]
fn the_default_colour_of_a_filter_looks_as_at_8_bits() {
    let glow = |depth: &str, smart: bool| {
        let mut s = session("rgb", "#808080");
        s.execute(depth, json!({})).unwrap();
        s.execute("select.rect", json!({"x": 8, "y": 8, "width": 16, "height": 16})).unwrap();
        s.execute("edit.fill", json!({"color": "#e0e0e0"})).unwrap();
        s.execute("select.deselect", json!({})).unwrap();
        if smart {
            s.execute("layer.smartObjects.convertToSmartObject", json!({})).unwrap();
        }
        s.execute("filter.gallery.neonGlow", json!({})).unwrap();
        let LayerContent::Smart(smart) = &active_layer(&s).content else { return None };
        Some(picked_filter(&s.active().unwrap().doc, "filter.gallery.neonGlow", smart.smart_filters[0].params.clone())["glowColor"].clone())
    };
    let picked = glow("image.mode.bits32", true).unwrap();
    let picked = crate::commands::parse_color(&picked).unwrap();
    assert!(picked.iter().zip(photocraft_algo::NEON_DEFAULT).all(|(p, d)| (p - d).abs() < 2e-3), "{picked:?}");
    assert_eq!(glow("image.mode.bits8", true), Some(Value::Null), "an 8-bit document records only what was given");
}

#[test]
fn inspecting_a_document_shows_the_picked_colours() {
    let mut s = session("rgb", "#808080");
    s.execute("layer.newAdjustmentLayer.gradientMap", gradient_map()).unwrap();
    let layers = crate::inspect::document(s.active().unwrap())["layers"].clone();
    let red = layers[0]["adjustment"].to_string();
    assert!(red.contains("0.5215") || red.contains("0.5216"), "{red}");
}
