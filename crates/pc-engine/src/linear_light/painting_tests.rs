//! A picked colour shows as picked in a document of linear light, whichever command stores it.
use crate::Session;
use serde_json::{Value, json};

pub(super) const PICKED: &str = "#85c828";
pub(super) const BYTES: [u8; 3] = [133, 200, 40];

pub(super) fn session(mode: &str, background: &str) -> Session {
    let mut s = Session::new();
    new_document(&mut s, mode, background);
    s
}

/// Adds a document converted to 32 bits.
pub(super) fn new_document(s: &mut Session, mode: &str, background: &str) {
    s.execute("file.new", json!({"width": 32, "height": 32, "mode": mode, "background": background})).unwrap();
    s.execute("image.mode.bits32", json!({})).unwrap();
}

/// The canvas colour at (x, y), as monitor bytes.
pub(super) fn shown(s: &Session, x: usize, y: usize) -> [u8; 3] {
    let doc = &s.active().unwrap().doc;
    let image = s.color.canvas_display(doc).unwrap().to_rgba8(&photocraft_compose::flatten(doc));
    let i = (y * image.width as usize + x) * 4;
    [image.pixels[i], image.pixels[i + 1], image.pixels[i + 2]]
}

pub(super) fn assert_shows(s: &Session, x: usize, y: usize, want: [u8; 3], what: &str) {
    let got = shown(s, x, y);
    assert!(got.iter().zip(want).all(|(g, w)| g.abs_diff(w) <= 1), "{what}: the canvas shows {got:?}, not {want:?}");
}

#[test]
fn painting_and_filling_with_a_picked_colour_shows_that_colour() {
    let cases: [(&str, Value); 14] = [
        ("edit.fill", json!({"contents": "foreground"})),
        ("edit.fill", json!({"color": PICKED})),
        ("edit.fillForeground", json!({})),
        ("paint.bucket", json!({"x": 16, "y": 16})),
        ("paint.stroke", json!({"points": [[0, 16], [32, 16]], "size": 20, "hardness": 1})),
        ("paint.pencil", json!({"points": [[0, 16], [32, 16]], "size": 20})),
        ("paint.gradient", json!({"from": [0, 0], "to": [32, 0], "colors": [PICKED, PICKED]})),
        ("layer.newFillLayer.solidColor", json!({"color": PICKED})),
        ("layer.newFillLayer.gradient", json!({"from": PICKED, "to": PICKED})),
        ("gradient.fill.create", json!({"from": [0, 0], "to": [32, 0], "stops": [[0, PICKED], [1, PICKED]]})),
        ("shape.create", json!({"kind": "rect", "rect": [0, 0, 32, 32]})),
        ("type.create", json!({"x": 2, "y": 32, "text": "\u{2588}", "size": 60})),
        ("layer.layerStyle.colorOverlay", json!({"color": PICKED})),
        ("edit.stroke", json!({"width": 32, "location": "inside", "color": PICKED})),
    ];
    for (cmd, params) in cases {
        let mut s = session("rgb", "white");
        s.execute("layer.new.layer", json!({})).unwrap();
        if matches!(cmd, "layer.layerStyle.colorOverlay" | "edit.stroke") {
            s.execute("edit.fill", json!({"contents": "white"})).unwrap();
        }
        if cmd == "edit.stroke" {
            s.execute("select.rect", json!({"x": 4, "y": 4, "width": 24, "height": 24})).unwrap();
        }
        s.execute("tools.setColors", json!({"foreground": PICKED})).unwrap();
        s.execute(cmd, params).unwrap_or_else(|e| panic!("{cmd}: {e}"));
        assert_shows(&s, 16, 16, BYTES, cmd);
    }
}

#[test]
fn clearing_the_background_and_growing_the_canvas_show_the_background_colour() {
    for (cmd, params, x) in [
        ("edit.clear", json!({}), 4),
        ("edit.cut", json!({}), 4),
        ("image.canvasSize", json!({"width": 64, "height": 32, "anchor": "w"}), 60),
        ("paint.stroke", json!({"points": [[0, 4], [32, 4]], "size": 20, "hardness": 1, "erase": true}), 4),
    ] {
        let mut s = session("rgb", "white");
        s.execute("tools.setColors", json!({"background": PICKED})).unwrap();
        s.execute("select.rect", json!({"x": 0, "y": 0, "width": 8, "height": 8})).unwrap();
        s.execute(cmd, params).unwrap_or_else(|e| panic!("{cmd}: {e}"));
        assert_shows(&s, x, 4, BYTES, cmd);
    }
}

#[test]
fn masks_take_the_picked_grey_as_coverage() {
    let mut s = session("rgb", "white");
    s.execute("layer.new.layer", json!({})).unwrap();
    s.execute("layer.layerMask.revealAll", json!({})).unwrap();
    s.execute("edit.fill", json!({"color": "#808080", "target": "mask"})).unwrap();
    let doc = &s.active().unwrap().doc;
    let mask = doc.layers.last().unwrap().mask.as_ref().unwrap().surface.pixel(4, 4)[0];
    assert!((mask - 128.0 / 255.0).abs() < 1e-3, "{mask}");
}

/// `document.pixel` is what the Eyedropper reads.
#[test]
fn the_eyedropper_reads_the_colour_that_was_painted() {
    for mode in ["rgb", "gray"] {
        let mut s = session(mode, "#808080");
        let read: Vec<f32> = serde_json::from_value(s.execute("document.pixel", json!({"x": 1, "y": 1})).unwrap()).unwrap();
        assert!(read[..3].iter().all(|v| (v - 128.0 / 255.0).abs() < 1e-3), "{mode}: {read:?}");
    }
}

/// What a panel reads back is what it wrote, so an edit of one property never shifts a colour.
#[test]
fn shapes_type_and_gradients_report_the_picked_colour() {
    let mut s = session("rgb", "white");
    let shape = s.execute("shape.create", json!({"kind": "rect", "rect": [0, 0, 32, 32], "fill": PICKED, "stroke": {"color": PICKED, "width": 2}})).unwrap();
    assert_eq!((&shape["fill"], &shape["stroke"]["fill"]), (&json!(PICKED), &json!(PICKED)));
    let shape = s.execute("shape.edit", json!({"stroke": {"width": 4}})).unwrap();
    assert_eq!(shape["stroke"]["fill"], json!(PICKED));
    let gradient = s.execute("gradient.fill.create", json!({"from": [0, 0], "to": [32, 0], "stops": [[0, PICKED], [1, "#000000"]]})).unwrap();
    let read = s.execute("gradient.fill.set", json!({"layer": gradient["layer"], "scale": 50})).unwrap();
    assert_eq!(read["stops"], json!([[0.0, PICKED], [1.0, "#000000"]]));
    let id = s.execute("type.create", json!({"x": 2, "y": 30, "text": "A", "color": "#000000"})).unwrap()["layer"].clone();
    let read = s.execute("type.setStyle", json!({"layer": id, "color": PICKED})).unwrap();
    let color: photocraft_color::Color = serde_json::from_value(read["runs"][0]["style"]["color"].clone()).unwrap();
    assert_eq!(color.to_rgba8(), [133, 200, 40, 255]);
}

#[test]
fn a_copied_layer_style_looks_the_same_in_a_document_of_another_depth() {
    let mut s = session("rgb", "white");
    s.execute("layer.new.layer", json!({})).unwrap();
    s.execute("edit.fill", json!({"contents": "white"})).unwrap();
    s.execute("layer.layerStyle.colorOverlay", json!({"color": PICKED})).unwrap();
    s.execute("layer.layerStyle.copyLayerStyle", json!({})).unwrap();
    s.execute("file.new", json!({"width": 32, "height": 32, "background": "white"})).unwrap();
    s.execute("layer.new.layer", json!({})).unwrap();
    s.execute("edit.fill", json!({"contents": "white"})).unwrap();
    s.execute("layer.layerStyle.pasteLayerStyle", json!({})).unwrap();
    assert_shows(&s, 16, 16, BYTES, "pasted at 8 bits");
}

#[test]
fn a_library_pattern_fills_a_32_bit_document_as_it_fills_an_8_bit_one() {
    let mut s8 = Session::new();
    s8.execute("file.new", json!({"width": 32, "height": 32, "background": "white"})).unwrap();
    let mut s32 = session("rgb", "white");
    for s in [&mut s8, &mut s32] {
        s.execute("edit.fill", json!({"contents": "pattern", "pattern": "Bricks"})).unwrap();
    }
    assert_shows(&s32, 5, 3, shown(&s8, 5, 3), "Bricks");
}

#[test]
fn a_copied_shape_fill_keeps_its_look_in_a_document_of_another_depth() {
    let shape = json!({"kind": "rect", "rect": [0, 0, 32, 32], "fill": "#000000"});
    let mut s = session("rgb", "white");
    s.execute("shape.create", json!({"kind": "rect", "rect": [0, 0, 32, 32], "fill": PICKED})).unwrap();
    s.execute("path.style.copyFill", json!({})).unwrap();
    s.execute("file.new", json!({"width": 32, "height": 32, "background": "white"})).unwrap();
    s.execute("shape.create", shape.clone()).unwrap();
    s.execute("path.style.pasteFill", json!({})).unwrap();
    assert_shows(&s, 16, 16, BYTES, "pasted at 8 bits");
    s.execute("path.style.copyFill", json!({})).unwrap();
    new_document(&mut s, "rgb", "white");
    s.execute("shape.create", shape).unwrap();
    s.execute("path.style.pasteFill", json!({})).unwrap();
    assert_shows(&s, 16, 16, BYTES, "pasted at 32 bits");
}

/// Colour distances are judged on what the canvas shows, so a tolerance selects the same pixels.
#[test]
fn a_magic_wand_tolerance_selects_the_same_pixels_at_32_bits() {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 32, "height": 32, "background": "#101010"})).unwrap();
    s.execute("select.rect", json!({"x": 16, "y": 0, "width": 16, "height": 32})).unwrap();
    s.execute("edit.fill", json!({"contents": "color", "color": "#404040"})).unwrap();
    let mut covered = |command: &str| {
        s.execute(command, json!({})).unwrap();
        s.execute("select.magicWand", json!({"x": 2, "y": 2, "tolerance": 32})).unwrap();
        let doc = &s.active().unwrap().doc;
        doc.selection.as_ref().unwrap().sample_channel(24, 16, 0)
    };
    assert_eq!((covered("select.deselect"), covered("image.mode.bits32")), (0.0, 0.0));
}

#[test]
fn indexed_and_multichannel_read_encoded_values() {
    let mut s = session("rgb", PICKED);
    s.execute("image.mode.indexedColor", json!({"palette": "exact", "forced": "none"})).unwrap();
    assert_eq!(s.active().unwrap().doc.color_table.as_ref().unwrap().colors, [BYTES]);
    assert_shows(&s, 16, 16, BYTES, "indexed");
    let mut s = session("rgb", PICKED);
    s.execute("image.mode.multichannel", json!({})).unwrap();
    let cyan = s.active().unwrap().doc.channels[0].surface.sample_channel(16, 16, 0);
    assert!((cyan - (1.0 - 133.0 / 255.0)).abs() < 2e-3, "{cyan}");
}

#[test]
fn a_bitmap_threshold_cuts_a_32_bit_gray_where_it_cuts_an_8_bit_one() {
    // 128 to 187 are above half encoded and below it in linear light.
    let mut s = session("grayscale", "#a0a0a0");
    s.execute("image.mode.bitmap", json!({"method": "threshold"})).unwrap();
    assert_eq!(s.active().unwrap().doc.layers[0].surface().unwrap().pixel(4, 4)[0], 1.0);
}
