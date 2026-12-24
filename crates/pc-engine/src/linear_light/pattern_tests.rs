//! Patterns keep their look on the way into the library, out of it and between documents.
use super::painting_tests::{BYTES, PICKED, assert_shows, session};
use super::*;

/// Defines the whole canvas of the active document as a library pattern and returns its id.
fn define(s: &mut Session) -> Value {
    s.execute("edit.definePattern", json!({"name": "Defined"})).unwrap()["pattern"].clone()
}

/// The first pixel of a library pattern as encoded bytes.
fn first_pixel(pattern: &Pattern) -> [u8; 3] {
    let [r, g, b, _] = pattern.surface.rgba(0, 0);
    [r, g, b].map(|v| (v * 255.0).round() as u8)
}

#[test]
fn a_pattern_defined_from_linear_light_shows_its_colour_in_every_document() {
    let mut s = session("rgb", PICKED);
    let id = define(&mut s);
    assert_eq!(first_pixel(&s.patterns.items.last().unwrap().clone()), BYTES);
    s.execute("layer.new.layer", json!({})).unwrap();
    s.execute("edit.fill", json!({"contents": "pattern", "pattern": id})).unwrap();
    assert_shows(&s, 8, 8, BYTES, "the document it was defined in");
    s.execute("file.new", json!({"width": 32, "height": 32, "background": "white"})).unwrap();
    s.execute("edit.fill", json!({"contents": "pattern", "pattern": id})).unwrap();
    assert_shows(&s, 8, 8, BYTES, "an 8-bit document");
}

#[test]
fn a_pattern_exported_by_name_from_a_document_of_linear_light_is_encoded() {
    let path = std::env::temp_dir().join(format!("li-linear-pattern-{}.pat", std::process::id()));
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 32, "height": 32, "background": PICKED})).unwrap();
    let id = define(&mut s);
    super::painting_tests::new_document(&mut s, "rgb", "white");
    let export = |s: &mut Session, what: &str| {
        s.execute("pattern.export", json!({"path": path, "patterns": [id]})).unwrap();
        let saved = photocraft_io::pattern_map::read_pat(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(first_pixel(&saved[0]), BYTES, "{what}");
    };
    export(&mut s, "from the library");
    s.execute("layer.newFillLayer.pattern", json!({"pattern": id})).unwrap();
    export(&mut s, "from the document");
}

#[test]
fn a_brush_texture_is_as_dark_as_the_pattern_looks() {
    let texture = |linear: bool| {
        let mut s = if linear { session("rgb", "white") } else { Session::new() };
        s.execute("brush.texturePattern", json!({"pattern": "Bricks"})).unwrap();
        serde_json::to_value(&s.tools.brush.texture).unwrap()
    };
    assert_eq!(texture(true), texture(false));
}

#[test]
fn a_style_thumbnail_shows_its_pattern_alike_whatever_document_is_open() {
    let thumbnail = |linear: bool| {
        let mut s = Session::new();
        if linear {
            super::painting_tests::new_document(&mut s, "rgb", "white");
        }
        let effects = vec![crate::layer_style::effect_from_params("patternOverlay", &json!({"pattern": "Bricks"})).unwrap()];
        let style = crate::presets::styles::StylePreset { name: "Bricks".into(), effects, blend: None, fill_opacity: None };
        crate::presets::styles::thumbnail(&s, &style, 32)
    };
    assert_eq!(thumbnail(true), thumbnail(false));
}

/// A document whose layer shows a Pattern Overlay of a pattern of [`PICKED`].
pub(super) fn with_overlay(depth: u32) -> Session {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 32, "height": 32, "background": PICKED})).unwrap();
    let id = define(&mut s);
    s.execute("edit.fill", json!({"contents": "white"})).unwrap();
    if depth == 32 {
        s.execute("image.mode.bits32", json!({})).unwrap();
    }
    s.execute("layer.new.layer", json!({})).unwrap();
    s.execute("edit.fill", json!({"contents": "white"})).unwrap();
    s.execute("layer.layerStyle.patternOverlay", json!({"pattern": id})).unwrap();
    // The document has to bring its own copy.
    s.patterns.items.clear();
    s
}

fn add_target(s: &mut Session, depth: u32) {
    s.execute("file.new", json!({"width": 32, "height": 32, "background": "white"})).unwrap();
    if depth == 32 {
        s.execute("image.mode.bits32", json!({})).unwrap();
    }
}

#[test]
fn a_pasted_layer_style_keeps_the_look_of_its_pattern() {
    for (from, to) in [(8, 32), (32, 8), (32, 32), (8, 8)] {
        let mut s = with_overlay(from);
        assert_shows(&s, 8, 8, BYTES, "the source");
        s.execute("layer.layerStyle.copyLayerStyle", json!({})).unwrap();
        add_target(&mut s, to);
        s.execute("layer.new.layer", json!({})).unwrap();
        s.execute("edit.fill", json!({"contents": "white"})).unwrap();
        s.execute("layer.layerStyle.pasteLayerStyle", json!({})).unwrap();
        assert_shows(&s, 8, 8, BYTES, &format!("pasted from {from} into {to} bits"));
    }
}

#[test]
fn a_layer_copied_to_another_document_keeps_the_look_of_its_pattern() {
    for (from, to) in [(8, 32), (32, 8), (32, 32), (8, 8)] {
        let mut s = with_overlay(from);
        add_target(&mut s, to);
        s.execute("document.activate", json!({"document": 0})).unwrap();
        s.execute("layer.copyToDocument", json!({"document": 1})).unwrap();
        assert_eq!(s.active_index(), Some(1));
        assert_shows(&s, 8, 8, BYTES, &format!("copied from {from} into {to} bits"));
    }
}

#[test]
fn converting_between_a_linear_and_an_encoded_profile_keeps_the_look_of_patterns() {
    let mut s = with_overlay(32);
    s.execute("edit.convertToProfile", json!({"profile": "srgb"})).unwrap();
    assert!(!holds_linear_light(&s.active().unwrap().doc));
    assert_shows(&s, 8, 8, BYTES, "to sRGB");
    s.execute("edit.convertToProfile", json!({"profile": "linear-srgb"})).unwrap();
    assert!(holds_linear_light(&s.active().unwrap().doc));
    assert_shows(&s, 8, 8, BYTES, "back to linear sRGB");
}
