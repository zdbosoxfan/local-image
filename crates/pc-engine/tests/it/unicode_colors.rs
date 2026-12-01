//! Colour strings supplied through the same commands used by CLI/MCP clients.
use photocraft_engine::{Session, command_specs};
use serde_json::{Value, json};

fn run(id: &str, params: Value) {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 8, "height": 8})).unwrap();
    let spec = command_specs().iter().find(|c| c.id == id).unwrap();
    // Exercise the command directly, without the last-resort shell guard.
    (spec.run)(&mut s, &params).unwrap();
}

#[test]
fn unicode_pixelate_colour_uses_the_existing_fallback() {
    run("filter.pixelate.pointillize", json!({"background": "#€€"}));
}

#[test]
fn unicode_gallery_colour_uses_the_existing_fallback() {
    run("filter.gallery.photocopy", json!({"foreground": "#€€"}));
}

#[test]
fn unicode_render_colour_uses_the_existing_fallback() {
    run("filter.render.tree", json!({"leavesColor": "#€€"}));
}

#[test]
fn unicode_preference_colour_is_invalid() {
    assert_eq!(photocraft_engine::prefs::parse_hex("#€€"), None);
    assert_eq!(photocraft_engine::prefs::parse_hex(""), None);
    assert_eq!(photocraft_engine::prefs::parse_hex("#12aBcD"), Some([0x12, 0xab, 0xcd]));
}

#[test]
fn malformed_effect_and_paint_colours_use_the_fallback() {
    let style = |p: Value| photocraft_engine::layer_style::effect_from_params("colorOverlay", &p).unwrap();
    let factory = style(json!({}));
    for colour in [json!("#zz0000"), json!("#+f0000"), json!(["red", 0, 0])] {
        assert_eq!(style(json!({ "color": colour })), factory, "effect colour {colour}");
    }

    for colour in [json!(["red", 0, 0]), json!([0, 1e39, 0]), json!("#zz0000"), json!("#+f0000")] {
        let mut s = Session::new();
        s.execute("file.new", json!({"width": 4, "height": 4})).unwrap();
        s.execute("tools.setColors", json!({"foreground": "#336699"})).unwrap();
        s.execute("paint.bucket", json!({"x": 1, "y": 1, "color": colour, "antiAlias": false})).unwrap();
        let d = s.active().unwrap();
        let px = d.doc.layer(d.active_layer.unwrap()).unwrap().surface().unwrap().pixel(1, 1);
        assert_eq!(px, s.tools.foreground.to_vec(), "bucket colour {colour}");
    }
}
