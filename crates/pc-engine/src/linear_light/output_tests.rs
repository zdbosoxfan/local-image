//! Files, previews and placed images of a document converted to 32 bits look as they did at 8 bits.
use super::*;
use crate::Session;
use photocraft_geom::Rect;
use serde_json::json;

const HEX: &str = "#85c828";
const BYTES: [u8; 3] = [133, 200, 40];

fn session(depth: u32, background: &str) -> Session {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 16, "height": 16, "background": background})).unwrap();
    if depth == 32 {
        s.execute("image.mode.bits32", json!({})).unwrap();
    }
    s
}

fn temp(name: &str) -> String {
    let dir = std::env::temp_dir().join(format!("li-linear-output-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name).to_str().unwrap().to_owned()
}

fn assert_near(got: [u8; 3], want: [u8; 3], what: &str) {
    assert!(got.iter().zip(want).all(|(g, w)| g.abs_diff(w) <= 2), "{what}: got {got:?}, want {want:?}");
}

/// The first pixel and the profile of `s` exported as `ext`.
fn exported(s: &Session, ext: &str) -> (Vec<f32>, Option<Profile>) {
    let name = format!("copy.{ext}");
    let file = photocraft_io::export(&s.active().unwrap().doc, &name, &photocraft_io::ExportOptions::default()).unwrap();
    let opened = photocraft_io::import(&name, &file.bytes).unwrap().document;
    (opened.layers[0].surface().unwrap().pixel(0, 0), opened.icc_profile.map(|icc| Profile::parse(&icc).unwrap()))
}

/// 133, 200, 40 in linear light is 0.23455, 0.57758, 0.02122 (IEC 61966-2-1).
#[test]
fn exr_and_png_hold_linear_light_once_and_8_bit_formats_hold_encoded_values() {
    let s = session(32, HEX);
    let linear = [0.234_55, 0.577_58, 0.021_22];
    let encoded = BYTES.map(|v| f32::from(v) / 255.0);
    for (ext, want, tolerance, profile) in [
        ("exr", linear, 1e-3, Some(Builtin::LinearSrgb)),
        ("png", linear, 1e-3, Some(Builtin::LinearSrgb)),
        ("jpg", encoded, 2.5 / 255.0, Some(Builtin::Srgb)),
        ("webp", encoded, 2.5 / 255.0, Some(Builtin::Srgb)),
        ("bmp", encoded, 1.5 / 255.0, None),
    ] {
        let (pixel, icc) = exported(&s, ext);
        assert!(pixel.iter().zip(want).all(|(g, w)| (g - w).abs() < tolerance), "{ext}: {pixel:?}");
        let same = match (&icc, profile) {
            (Some(icc), Some(profile)) => icc.same_colors(profile.profile()),
            (icc, None) => icc.is_none(),
            (None, Some(_)) => false,
        };
        assert!(same, "{ext} is tagged {:?}", icc.map(|p| p.description));
    }
}

#[test]
fn a_gray_exr_is_not_decoded_twice() {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 2, "height": 2, "mode": "grayscale", "background": "#808080"})).unwrap();
    s.execute("edit.assignProfile", json!({"profile": "sgray"})).unwrap();
    s.execute("image.mode.bits32", json!({})).unwrap();
    let (pixel, _) = exported(&s, "exr");
    assert!((pixel[0] - 0.215_86).abs() < 2e-3, "{pixel:?}");
}

#[test]
fn a_float_tiff_keeps_linear_light_and_opens_unchanged() {
    let path = temp("float.tif");
    let mut s = session(32, HEX);
    s.execute("file.saveACopy", json!({"path": path})).unwrap();
    let stored = photocraft_compose::flatten(&s.active().unwrap().doc).px;
    crate::file_cmds::open_bytes_as(&mut s, "float.tif", &std::fs::read(&path).unwrap(), None, None).unwrap();
    let opened = &s.active().unwrap().doc;
    assert!(holds_linear_light(opened));
    assert_eq!(photocraft_compose::flatten(opened).px, stored);
}

#[test]
fn the_preview_stored_in_a_native_file_is_encoded() {
    let preview = photocraft_io::preview(&session(32, HEX).active().unwrap().doc, 8);
    assert_near([preview.pixels[0], preview.pixels[1], preview.pixels[2]], BYTES, "preview");
}

#[test]
fn an_output_of_plain_numbers_gets_encoded_values_in_the_encoded_profile() {
    let flat = encoded_for_output((*session(32, HEX).active().unwrap().doc).clone()).unwrap();
    let [r, g, b, _] = photocraft_compose::flatten(&flat).px[0];
    assert_near([r, g, b].map(|v| (v * 255.0).round() as u8), BYTES, "flattened");
    assert!(document_profile(&flat).same_colors(Builtin::Srgb.profile()));
}

#[test]
fn an_svg_holds_the_colours_of_the_shape_as_picked() {
    let mut s = session(32, "white");
    s.execute("shape.create", json!({"kind": "rect", "rect": [2, 2, 8, 8], "fill": HEX})).unwrap();
    let state = s.active().unwrap();
    let request = crate::vector_packages::svg_export::Request {
        document: state.doc.id.0,
        revision: state.revision,
        scope: crate::vector_packages::svg_export::Scope::Document,
        options: Default::default(),
    };
    let svg = crate::vector_packages::svg_export::export(&s, &request, &|| false).unwrap();
    assert!(String::from_utf8(svg.bytes).unwrap().to_lowercase().contains(HEX));
}

#[test]
fn a_placed_file_shows_its_own_colour_at_either_depth() {
    let encoded = temp("encoded.png");
    let linear = temp("linear.exr");
    session(8, HEX).execute("file.saveACopy", json!({"path": encoded})).unwrap();
    session(32, HEX).execute("file.saveACopy", json!({"path": linear})).unwrap();
    for depth in [8, 32] {
        for path in [&encoded, &linear] {
            let mut s = session(depth, "white");
            s.execute("file.placeEmbedded", json!({"path": path})).unwrap();
            let doc = &s.active().unwrap().doc;
            let buffer = photocraft_compose::render(doc, Rect::new(8, 8, 9, 9));
            let shown = s.color.canvas_display(doc).unwrap().to_rgba8(&buffer).pixels;
            assert_near([shown[0], shown[1], shown[2]], BYTES, &format!("{path} at {depth} bits"));
        }
    }
}

#[test]
fn an_hdr_merge_reads_linear_exposures_as_encoded_ones() {
    let merge = |depth: u32| {
        let mut s = session(depth, "#606060");
        s.execute("file.new", json!({"width": 16, "height": 16, "background": "#a0a0a0"})).unwrap();
        if depth == 32 {
            s.execute("image.mode.bits32", json!({})).unwrap();
        }
        let params = json!({"useOpenDocuments": true, "exposures": [0, 2], "align": false, "mode": "8", "method": "exposureGamma"});
        s.execute("file.automate.mergeToHdrPro", params).unwrap();
        let doc = &s.active().unwrap().doc;
        assert!(!holds_linear_light(doc));
        photocraft_compose::flatten(doc).px[0]
    };
    let (from8, from32) = (merge(8), merge(32));
    assert!(from8.iter().zip(from32).all(|(a, b)| (a - b).abs() < 0.01), "{from8:?} {from32:?}");
}

#[test]
fn a_smart_object_rendered_again_after_the_conversion_keeps_its_colour() {
    let path = temp("contents.png");
    session(8, HEX).execute("file.saveACopy", json!({"path": path})).unwrap();
    let mut s = session(8, "white");
    s.execute("file.placeEmbedded", json!({"path": path})).unwrap();
    s.execute("image.mode.bits32", json!({})).unwrap();
    s.execute("layer.smartObjects.replaceContents", json!({"path": path})).unwrap();
    s.execute("layer.smartObjects.resetTransform", json!({})).unwrap();
    let doc = &s.active().unwrap().doc;
    let shown = s.color.canvas_display(doc).unwrap().to_rgba8(&photocraft_compose::render(doc, Rect::new(8, 8, 9, 9))).pixels;
    assert_near([shown[0], shown[1], shown[2]], BYTES, "smart object");
}
