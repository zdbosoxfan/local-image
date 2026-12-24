//! Quick Export of 32-bit documents: linear light is encoded for sRGB files, after the JPEG matte.
use super::*;
use photocraft_cms::Builtin;
use photocraft_codecs::{ChannelLayout, Image, SampleType};
use photocraft_doc::Layer;

/// A document that got its `depth` from Image › Mode.
fn document(depth: u32, background: &str) -> Session {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 16, "height": 16, "depth": depth.min(16), "background": background})).unwrap();
    if depth == 32 {
        s.execute("image.mode.bits32", json!({})).unwrap();
    }
    s
}

/// Adds a layer filled with `rgba` (8-bit colour numbers, stored as they are).
fn cover(s: &mut Session, [r, g, b]: [u8; 3], alpha: f32) {
    s.edit("Cover", |doc, _| {
        let fmt = doc.pixel_format();
        let mut layer = Layer::raster("Cover", fmt);
        let [r, g, b] = [r, g, b].map(|v| f32::from(v) / 255.0);
        layer.surface_mut().unwrap().fill_rect(doc.bounds(), &photocraft_raster::from_rgba(&fmt, [r, g, b, alpha]));
        doc.insert_above(None, layer);
        Ok(())
    })
    .unwrap();
}

fn tag(s: &mut Session, profile: Option<Builtin>) {
    s.edit("Tag", |doc, _| {
        doc.icc_profile = profile.map(|p| p.profile().to_bytes());
        Ok(())
    })
    .unwrap();
}

fn export(s: &mut Session, name: &str, format: &str, convert: bool) -> Image {
    let path = format!("{}/quick.{format}", tmp(name));
    s.execute("file.export.exportPreferences", json!({"quickExportFormat": format, "jpegQuality": 100, "convertToSrgb": convert})).unwrap();
    let before = s.active().unwrap().doc.clone();
    s.execute("file.export.quickExport", json!({"path": path})).unwrap();
    assert_eq!(s.active().unwrap().doc, before, "an export leaves the document alone");
    decode(&path)
}

/// The middle pixel as RGBA.
fn middle(image: Image) -> [u8; 4] {
    let image = image.convert(ChannelLayout::Rgba, SampleType::U8);
    image.data().as_chunks::<4>().0[8 * 16 + 8]
}

fn assert_near(got: [u8; 4], want: [u8; 4], what: &str) {
    assert!(got.iter().zip(want).all(|(g, w)| g.abs_diff(w) <= 2), "{what}: got {got:?}, want {want:?}");
}

#[test]
fn png_encodes_linear_samples_only_at_32_bits() {
    for (depth, high, low) in [(8, 200, 30), (16, 200, 30), (32, 229, 96)] {
        let mut s = document(depth, "white");
        cover(&mut s, [200, 30, 0], 1.0);
        assert_eq!(middle(export(&mut s, "q32-png-encodes", "png", true)), [high, low, 0, 255], "{depth} bits");
    }
}

#[test]
fn png_keeps_alpha_and_is_encoded_whatever_the_conversion_preference() {
    let mut s = document(32, "transparent");
    cover(&mut s, [200, 30, 0], 0.5);
    assert_eq!(middle(export(&mut s, "q32-png-keeps", "png", true)), [229, 96, 0, 128]);
    assert_eq!(middle(export(&mut s, "q32-png-keeps", "png", false)), [229, 96, 0, 128]);
}

#[test]
fn jpeg_encodes_32_bit_samples_whatever_the_conversion_preference() {
    for (depth, convert, want) in [(32, true, 96), (32, false, 96), (16, true, 30), (8, true, 30)] {
        let mut s = document(depth, "white");
        cover(&mut s, [30; 3], 1.0);
        assert_near(middle(export(&mut s, "q32-jpeg-encodes", "jpg", convert)), [want, want, want, 255], &format!("{depth} bits, convert {convert}"));
    }
}

#[test]
fn jpeg_applies_the_matte_and_blends_layers_in_linear_light() {
    for (background, convert, want) in [("transparent", true, 188), ("white", true, 188), ("transparent", false, 188)] {
        let mut s = document(32, background);
        cover(&mut s, [0; 3], 0.5);
        assert_near(middle(export(&mut s, "q32-jpeg-applies", "jpg", convert)), [want, want, want, 255], &format!("{background}, convert {convert}"));
    }
}

/// Such documents show their samples as they are, and so do their exports.
#[test]
fn a_32_bit_document_of_encoded_samples_exports_what_the_canvas_shows() {
    for profile in [None, Some(Builtin::Srgb)] {
        for format in ["png", "jpg"] {
            let mut s = document(32, "white");
            tag(&mut s, profile);
            cover(&mut s, [200, 30, 30], 1.0);
            assert_near(middle(export(&mut s, "q32-a-32", format, true)), [200, 30, 30, 255], &format!("{format}, {profile:?}"));
        }
    }
}

#[test]
fn every_format_exports_a_converted_document_as_it_was_at_8_bits() {
    for format in ["png", "jpg", "gif", "webp"] {
        for (mode, convert) in [("rgb", true), ("gray", true), ("rgb", false), ("gray", false)] {
            let mut s = Session::new();
            s.execute("file.new", json!({"width": 16, "height": 16, "mode": mode, "background": "#969696"})).unwrap();
            let want = middle(export(&mut s, "q32-every-format", format, convert));
            s.execute("image.mode.bits32", json!({})).unwrap();
            assert_near(middle(export(&mut s, "q32-every-format", format, convert)), want, &format!("{format}, {mode}, convert {convert}"));
        }
    }
}

/// With Convert to sRGB off, the numbers of the document's own encoded profile.
#[test]
fn a_wide_gamut_document_keeps_its_own_numbers_with_conversion_off() {
    for format in ["png", "jpg", "webp"] {
        let mut s = Session::new();
        s.execute("file.new", json!({"width": 16, "height": 16, "background": "#c86432"})).unwrap();
        tag(&mut s, Some(Builtin::AdobeRgbCompat));
        s.execute("image.mode.bits32", json!({})).unwrap();
        assert_near(middle(export(&mut s, "q32-wide-gamut", format, false)), [200, 100, 50, 255], format);
    }
}
