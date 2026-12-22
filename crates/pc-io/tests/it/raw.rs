//! Camera raw import: synthetic DNG / CR2 develop into a 16-bit ProPhoto
//! document; unsupported raw variants fall back to the embedded preview.

use lightcraft_raw::testgen::{Cr2Spec, DngSpec, TiffBuilder, Val, mosaic, scene};
use photocraft_codecs::{ChannelLayout, EncodeOptions, Format, Image};
use photocraft_color::{ColorMode, SampleType};
use photocraft_io::{IoError, import};

#[test]
fn dng_opens_as_16_bit_prophoto() {
    let (w, h) = (40, 24);
    let mut spec = DngSpec::cfa(w, h, mosaic(&scene(w, h), w, [0, 1, 1, 2], 0, 65535));
    spec.as_shot_neutral = Some([0.6, 1.0, 0.8]);
    let r = import("shot.dng", &spec.build()).unwrap();
    let d = &r.document;
    assert_eq!((d.size.width, d.size.height), (40, 24));
    assert_eq!(d.mode, ColorMode::Rgb);
    assert_eq!(d.depth, SampleType::U16);
    assert_eq!(d.layers.len(), 1);
    let icc = d.icc_profile.as_ref().expect("profile");
    // local-image: developed by LightCraft's pipeline, tagged with its ProPhoto profile.
    assert_eq!(icc.as_slice(), &lightcraft_codecs::icc::write_named(lightcraft_codecs::NamedSpace::ProPhoto)[..]);
    assert!(r.warnings.iter().any(|w| w.contains("DNG") && w.contains("ProPhoto")), "{:?}", r.warnings);
}

#[test]
fn cr2_opens() {
    let (w, h) = (48, 16);
    let data = mosaic(&scene(w, h), w, [0, 1, 1, 2], 256, 12000);
    let spec =
        Cr2Spec { width: w, height: h, data, precision: 14, components: 2, slices: vec![24, 24], borders: None, wb_rggb: None, orientation: 6, model_id: None };
    let r = import("IMG_0001.CR2", &spec.build()).unwrap();
    // Orientation 6 rotates the 48×16 sensor image to 16×48.
    assert_eq!((r.document.size.width, r.document.size.height), (16, 48));
    assert_eq!(r.document.depth, SampleType::U16);
}

/// A NEF-like file with Nikon's (undocumented) compression and a full-size
/// baseline JPEG preview in IFD0.
fn nef_with_preview() -> Vec<u8> {
    nef_with_preview_of(&[180, 180, 180], false)
}

/// The same with a preview of one `colour`; `adobe_rgb`: the EXIF says the camera was set to
/// Adobe RGB (ColorSpace Uncalibrated, InteropIndex "R03"), as on a Sony body, and the JPEG
/// carries no profile or EXIF of its own.
fn nef_with_preview_of(colour: &[u8; 3], adobe_rgb: bool) -> Vec<u8> {
    let img = Image::from_u8(32, 20, ChannelLayout::Rgb, colour.repeat(32 * 20)).unwrap();
    let jpeg = photocraft_codecs::encode(&img, Format::Jpeg, &EncodeOptions::default()).unwrap();
    let mut t = TiffBuilder::default();
    let strip = t.blob(vec![0; 64]);
    let preview = t.blob(jpeg.clone());
    let raw = t.ifd(vec![
        (256, Val::Long(vec![8])),
        (257, Val::Long(vec![8])),
        (258, Val::Short(vec![12])),
        (259, Val::Short(vec![34713])),
        (262, Val::Short(vec![32803])),
        (273, Val::Blobs(vec![strip])),
        (279, Val::Long(vec![64])),
        (33421, Val::Short(vec![2, 2])),
        (33422, Val::Byte(vec![0, 1, 1, 2])),
    ]);
    let mut tags = vec![
        (271, Val::Ascii("NIKON CORPORATION".into())),
        (272, Val::Ascii("UNSUPPORTED SYNTHETIC NEF".into())),
        (330, Val::Ifds(vec![raw])),
        (513, Val::Blobs(vec![preview])),
        (514, Val::Long(vec![jpeg.len() as u32])),
    ];
    if adobe_rgb {
        let interop = t.ifd(vec![(0x0001, Val::Ascii("R03".into()))]);
        let exif = t.ifd(vec![(0xA001, Val::Short(vec![0xFFFF])), (0xA005, Val::Ifds(vec![interop]))]);
        tags.push((34665, Val::Ifds(vec![exif])));
    }
    let ifd0 = t.ifd(tags);
    t.chain = vec![ifd0];
    t.build()
}

#[test]
fn unsupported_raw_falls_back_to_the_embedded_preview() {
    let r = import("DSC_0001.NEF", &nef_with_preview()).unwrap();
    assert_eq!((r.document.size.width, r.document.size.height), (32, 20));
    assert!(r.warnings.first().is_some_and(|w| w.contains("NEF") && w.contains("embedded")), "{:?}", r.warnings);
}

/// A DNG whose lossless-JPEG sensor data is zeros (no SOI: damaged) beside an intact camera
/// JPEG: the JPEG opens instead, saying why. Without the JPEG it stays an error.
#[test]
fn damaged_raw_opens_its_camera_jpeg_with_a_warning() {
    let dng = |with_preview: bool| {
        let img = Image::from_u8(32, 20, ChannelLayout::Rgb, vec![180; 32 * 20 * 3]).unwrap();
        let jpeg = photocraft_codecs::encode(&img, Format::Jpeg, &EncodeOptions::default()).unwrap();
        let mut t = TiffBuilder::default();
        let strip = t.blob(vec![0; 64]);
        let mut tags = vec![
            (254, Val::Long(vec![0])),
            (256, Val::Long(vec![8])),
            (257, Val::Long(vec![8])),
            (258, Val::Short(vec![16])),
            (259, Val::Short(vec![7])),
            (262, Val::Short(vec![32803])),
            (271, Val::Ascii("Synthetic".into())),
            (273, Val::Blobs(vec![strip])),
            (277, Val::Short(vec![1])),
            (279, Val::Long(vec![64])),
            (33421, Val::Short(vec![2, 2])),
            (33422, Val::Byte(vec![0, 1, 1, 2])),
            (50706, Val::Byte(vec![1, 4, 0, 0])),
        ];
        if with_preview {
            let preview = t.blob(jpeg.clone());
            tags.extend([(513, Val::Blobs(vec![preview])), (514, Val::Long(vec![jpeg.len() as u32]))]);
        }
        t.chain = vec![t.ifd(tags)];
        t.build()
    };
    let r = import("shot.dng", &dng(true)).unwrap();
    assert_eq!((r.document.size.width, r.document.size.height, r.document.depth), (32, 20, SampleType::U8));
    assert!(r.warnings[0].contains("damaged") && r.warnings[0].contains("8-bit, not the raw sensor data"), "{:?}", r.warnings);
    assert!(matches!(import("shot.dng", &dng(false)), Err(IoError::Raw(_))));
}

/// A preview opened in place of the raw is read in the colour space the raw's EXIF states: an
/// Adobe RGB green is more saturated in sRGB than its stored values. Unstated, it stays sRGB.
#[test]
fn a_preview_fallback_keeps_the_colour_space_the_raw_states() {
    let green = [60, 180, 60];
    let red_of = |adobe_rgb: bool| {
        let r = import("DSC_0001.NEF", &nef_with_preview_of(&green, adobe_rgb)).unwrap();
        (r.document.layers[0].surface().unwrap().pixel(16, 10)[0] * 255.0).round() as i32
    };
    assert!((red_of(false) - 60).abs() <= 3, "{}", red_of(false));
    assert!(red_of(true) < 40, "{}", red_of(true));
}

#[test]
fn unsupported_raw_without_preview_is_a_clear_error() {
    let mut cr3 = vec![0, 0, 0, 24];
    cr3.extend_from_slice(b"ftypcrx ");
    cr3.extend_from_slice(&[0; 12]);
    match import("IMG_0001.CR3", &cr3) {
        Err(e @ IoError::Raw(_)) => assert!(e.to_string().contains("CR3"), "{e}"),
        Err(e) => panic!("expected a raw error, got {e}"),
        Ok(_) => panic!("CR3 must not decode yet"),
    }
}

#[test]
fn truncated_raws_do_not_panic() {
    let b = nef_with_preview();
    for n in (0..b.len()).step_by(7) {
        let _ = import("x.nef", &b[..n]);
    }
}

const DNG_KEYWORD_XMP: &str = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:subject><rdf:Bag><rdf:li>citrus blossom</rdf:li></rdf:Bag></dc:subject></rdf:Description></rdf:RDF></x:xmpmeta>"#;
const DNG_KEYWORD_IIM: &[u8; 12] = b"\x1c\x02\x19\x00\x07orchard";

fn save_dng_with_keywords(big_endian: bool, tuned: bool, tag: u16, value: Val) -> photocraft_doc::Metadata {
    let (w, h) = (40, 24);
    let mut spec = DngSpec::cfa(w, h, mosaic(&scene(w, h), w, [0, 1, 1, 2], 0, 65535));
    spec.big_endian = big_endian;
    spec.ifd0_extra.push((tag, value));
    use lightcraft_tiff::tags;
    let input = spec.build_with_gps_ifd(vec![
        (tags::GPS_VERSION_ID, Val::Byte(vec![2, 3, 0, 0])),
        (tags::GPS_LATITUDE_REF, Val::Ascii("N".into())),
        (tags::GPS_LATITUDE, Val::Rational(vec![(12, 1), (30, 1), (0, 1)])),
        (tags::GPS_LONGITUDE_REF, Val::Ascii("W".into())),
        (tags::GPS_LONGITUDE, Val::Rational(vec![(34, 1), (15, 1), (0, 1)])),
    ]);
    let raw = if tuned {
        photocraft_io::raw::develop_with_settings("keywords.dng", &input, &serde_json::json!({ "light": { "exposure": 1.0 } })).unwrap()
    } else {
        import("keywords.dng", &input).unwrap()
    };
    let encoded = photocraft_io::export(&raw.document, "keywords.psd", &Default::default()).unwrap();
    let saved = import("keywords.psd", &encoded.bytes).unwrap().document.metadata;
    let exif = saved.exif.as_deref().expect("EXIF remains in the PSD");
    assert_eq!(photocraft_algo::exif::read(exif).make.as_deref(), Some("Photocraft"));
    let tiff = lightcraft_tiff::Tiff::parse(exif).unwrap();
    let gps = tiff.ifds[0].gps.as_ref().expect("the GPS directory survives the PSD save");
    assert_eq!(gps.string(tags::GPS_LATITUDE_REF).as_deref(), Some("N"));
    assert_eq!(gps.f64s(tags::GPS_LATITUDE), Some(vec![12.0, 30.0, 0.0]));
    assert_eq!(gps.string(tags::GPS_LONGITUDE_REF).as_deref(), Some("W"));
    assert_eq!(gps.f64s(tags::GPS_LONGITUDE), Some(vec![34.0, 15.0, 0.0]));
    saved
}

#[test]
fn dng_xmp_keywords_survive_develop_and_psd_save() {
    for (big_endian, tuned) in [(false, false), (true, false), (false, true)] {
        let saved = save_dng_with_keywords(big_endian, tuned, lightcraft_tiff::tags::XMP, Val::Byte(DNG_KEYWORD_XMP.as_bytes().to_vec()));
        assert!(saved.xmp.as_deref().is_some_and(|packet| packet.contains("<rdf:li>citrus blossom</rdf:li>")), "{:?}", saved.xmp);
    }
}

#[test]
fn dng_iptc_keywords_survive_develop_and_psd_save() {
    let words = DNG_KEYWORD_IIM.as_chunks::<4>().0;
    let little = words.iter().copied().map(u32::from_le_bytes).collect();
    let big = words.iter().copied().map(u32::from_be_bytes).collect();
    for (big_endian, field) in [(false, Val::Undefined(DNG_KEYWORD_IIM.to_vec())), (false, Val::Long(little)), (true, Val::Long(big))] {
        let saved = save_dng_with_keywords(big_endian, true, lightcraft_tiff::tags::IPTC_NAA, field);
        let iim = saved.psd_resources.iter().find(|(id, _, _)| *id == 1028).map(|(_, _, bytes)| bytes.as_slice());
        assert_eq!(iim, Some(DNG_KEYWORD_IIM.as_slice()), "IPTC resource in the reopened PSD");
    }
}
