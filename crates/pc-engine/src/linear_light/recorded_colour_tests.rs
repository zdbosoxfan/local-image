//! Colours that adjustments keep as parameters show as picked in linear light.
use super::painting_tests::{BYTES, PICKED, assert_shows, session};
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

#[test]
fn inspecting_a_document_shows_the_picked_colours() {
    let mut s = session("rgb", "#808080");
    s.execute("layer.newAdjustmentLayer.gradientMap", gradient_map()).unwrap();
    let layers = crate::inspect::document(s.active().unwrap())["layers"].clone();
    let red = layers[0]["adjustment"].to_string();
    assert!(red.contains("0.5215") || red.contains("0.5216"), "{red}");
}
