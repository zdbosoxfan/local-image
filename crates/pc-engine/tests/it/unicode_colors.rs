//! Colour strings supplied through the same commands used by CLI/MCP clients.
use photocraft_engine::{EngineError, Session, command_specs};
use serde_json::{Value, json};

/// Runs `id` directly, without the last-resort shell guard, and expects it to refuse `params`.
fn refuse(id: &str, params: Value) {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 8, "height": 8})).unwrap();
    let spec = command_specs().iter().find(|c| c.id == id).unwrap();
    let r = (spec.run)(&mut s, &params);
    assert!(matches!(r, Err(EngineError::BadParams { .. })), "{id} {params}: {r:?}");
}

#[test]
fn unicode_pixelate_colour_is_refused() {
    refuse("filter.pixelate.pointillize", json!({"background": "#€€"}));
}

#[test]
fn unicode_gallery_colour_is_refused() {
    refuse("filter.gallery.photocopy", json!({"foreground": "#€€"}));
}

#[test]
fn unicode_render_colour_is_refused() {
    refuse("filter.render.tree", json!({"leavesColor": "#€€"}));
}

#[test]
fn unicode_preference_colour_is_invalid() {
    assert_eq!(photocraft_engine::prefs::parse_hex("#€€"), None);
    assert_eq!(photocraft_engine::prefs::parse_hex(""), None);
    assert_eq!(photocraft_engine::prefs::parse_hex("#12aBcD"), Some([0x12, 0xab, 0xcd]));
}

#[test]
fn malformed_effect_and_paint_colours_are_refused() {
    for colour in [json!("#zz0000"), json!("#+f0000"), json!(["red", 0, 0])] {
        let effect = photocraft_engine::layer_style::effect_from_params("colorOverlay", &json!({ "color": colour }));
        assert!(effect.is_none(), "effect colour {colour}");
    }

    for colour in [json!(["red", 0, 0]), json!([0, 1e39, 0]), json!("#zz0000"), json!("#+f0000")] {
        let mut s = Session::new();
        s.execute("file.new", json!({"width": 4, "height": 4})).unwrap();
        s.execute("tools.setColors", json!({"foreground": "#336699"})).unwrap();
        let before = s.active().unwrap().doc.clone();
        let r = s.execute("paint.bucket", json!({"x": 1, "y": 1, "color": colour, "antiAlias": false}));
        assert!(matches!(r, Err(EngineError::BadParams { .. })), "bucket colour {colour}: {r:?}");
        assert_eq!(s.active().unwrap().doc, before, "bucket colour {colour}");
    }
}

fn malformed_colours() -> [Value; 7] {
    [json!(["red", 0, 0]), json!([0.5, null, 0.5]), json!("#+f+f+f"), json!("#-10000"), json!("#zz0000"), json!("#ff00"), json!([0, 1e39, 0])]
}

#[test]
fn every_colour_parameter_refuses_the_same_malformed_colours() {
    let commands = [
        ("tools.setColors", "foreground", json!({})),
        ("layer.newFillLayer.solidColor", "color", json!({})),
        ("paint.bucket", "color", json!({"x": 1, "y": 1})),
        ("paint.gradient", "colors", json!({"from": [0, 0], "to": [4, 0]})),
        ("select.colorRange", "color", json!({})),
        ("layer.layerStyle.colorOverlay", "color", json!({})),
        ("shape.create", "fill", json!({"kind": "rect", "rect": [0, 0, 2, 2]})),
        ("gradient.fill.create", "stops", json!({"from": [0, 0], "to": [4, 0]})),
        ("type.create", "color", json!({"x": 1, "y": 3, "text": "a"})),
        ("filter.pixelate.pointillize", "background", json!({})),
        ("filter.gallery.neonGlow", "glowColor", json!({})),
        ("filter.filterGallery", "effects", json!({})),
        ("filter.render.tree", "leavesColor", json!({})),
        ("image.canvasSize", "extensionColor", json!({"width": 6, "height": 6})),
        ("image.adjustments.photoFilter", "color", json!({})),
        ("slice.new", "background", json!({"rect": [0, 0, 2, 2]})),
        ("path.fill", "color", json!({})),
        ("path.stroke", "color", json!({})),
    ];
    for colour in &malformed_colours() {
        for (id, key, base) in &commands {
            let value = match *key {
                "colors" => json!([colour, "#ffffff"]),
                "stops" => json!([[0, colour], [1, "#ffffff"]]),
                "effects" => json!([{"filter": "neonGlow", "params": {"glowColor": colour}}]),
                _ => colour.clone(),
            };
            let mut p = base.clone();
            p[*key] = value;
            let mut s = Session::new();
            s.execute("file.new", json!({"width": 4, "height": 4})).unwrap();
            if id.starts_with("path.") {
                s.execute("path.set", json!({"path": {"subpaths": [{"knots": [[0, 1], [3, 1]]}]}})).unwrap();
            }
            let (doc, tools) = (s.active().unwrap().doc.clone(), (s.tools.foreground, s.tools.background));
            let r = s.execute(id, p.clone());
            assert!(matches!(r, Err(EngineError::BadParams { .. })), "{id} {p}: {r:?}");
            assert_eq!(s.active().unwrap().doc, doc, "{id} {p} changed the document");
            assert_eq!((s.tools.foreground, s.tools.background), tools, "{id} {p} changed the tool colours");
        }
        let matte = photocraft_engine::web_cmds::WebSettings::from_params(&json!({ "matte": colour }), "file.export.saveForWebLegacy");
        assert!(matches!(matte, Err(EngineError::BadParams { .. })), "matte {colour}");
    }
}

#[test]
fn style_attributes_refuse_a_malformed_colour() {
    for colour in &malformed_colours() {
        let mut s = Session::new();
        s.execute("file.new", json!({"width": 4, "height": 4})).unwrap();
        let before = s.active().unwrap().doc.clone();
        let r = s.execute("type.characterStyle.new", json!({"name": "Bad", "attrs": {"size": 36, "color": colour}}));
        assert!(matches!(r, Err(EngineError::BadParams { .. })), "{colour}: {r:?}");
        assert_eq!(s.active().unwrap().doc, before, "{colour} changed the document");
    }
}
