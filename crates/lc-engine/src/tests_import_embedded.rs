//! Import: ratings, flags, labels and develop settings embedded in the file, how a sidecar overrides them, and how
//! Read Metadata from File reads them again.

use serde_json::json;

use crate::Session;
use crate::tests_import::{ids, temp_dir};

#[test]
fn import_preserves_embedded_xmp_rating_and_label() {
    use lightcraft_codecs::{ChromaSubsampling, EncodeImage, EncodeMeta, Samples, encode_jpeg};
    let src = temp_dir("embedded-xmp-rating-test");
    let px = [128u8; 40 * 30 * 3];
    let xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="5" xmp:Label="Blue"/></rdf:RDF></x:xmpmeta>"#;
    let meta = EncodeMeta { xmp: Some(xmp), ..Default::default() };
    let bytes = encode_jpeg(&EncodeImage::new(40, 30, 3, Samples::U8(&px)), 90, ChromaSubsampling::S444, &meta).unwrap();
    std::fs::write(src.join("photo.jpg"), &bytes).unwrap();

    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [src.join("photo.jpg").to_string_lossy()]})).unwrap();
    assert_eq!(ids(&r, "imported"), 1);
    let p = s.catalog.photos().next().unwrap();
    assert_eq!(p.rating, 5);
    assert_eq!(p.flag, lightcraft_catalog::Flag::None);
    assert_eq!(p.label, Some(lightcraft_catalog::ColorLabel::Blue));

    let _ = std::fs::remove_dir_all(&src);
}

#[test]
fn import_preserves_embedded_exif_rating() {
    use lightcraft_codecs::{ChromaSubsampling, EncodeImage, EncodeMeta, Samples, encode_jpeg};
    let src = temp_dir("embedded-exif-rating-test");
    let px = [128u8; 40 * 30 * 3];
    let exif = lightcraft_meta::write_exif(&lightcraft_meta::Metadata { rating: Some(3), ..Default::default() });
    let meta = EncodeMeta { exif: Some(&exif), ..Default::default() };
    let bytes = encode_jpeg(&EncodeImage::new(40, 30, 3, Samples::U8(&px)), 90, ChromaSubsampling::S444, &meta).unwrap();
    std::fs::write(src.join("exif_rating.jpg"), &bytes).unwrap();

    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [src.join("exif_rating.jpg").to_string_lossy()]})).unwrap();
    assert_eq!(ids(&r, "imported"), 1);
    let p = s.catalog.photos().next().unwrap();
    assert_eq!(p.rating, 3);
    assert_eq!(p.flag, lightcraft_catalog::Flag::None);

    let _ = std::fs::remove_dir_all(&src);
}

/// The checker HEIC fixture with `exif` as an `Exif` item: an `infe` and an `iloc` entry for it, and its bytes in an
/// `mdat` at the end of the file.
fn heic_with_exif(exif: &[u8]) -> Vec<u8> {
    const HEIC: &[u8] = include_bytes!("../../lc-codecs/tests/fixtures/shared-decode-heic/checker-64.heic");
    let be32 = |v: usize| u32::try_from(v).unwrap().to_be_bytes();
    let size_at = |at: usize| u32::from_be_bytes(HEIC[at..at + 4].try_into().unwrap()) as usize;
    let find = |kind: &[u8; 4]| HEIC.windows(4).position(|w| w == kind).unwrap() - 4;
    let (meta, iinf, iloc) = (find(b"meta"), find(b"iinf"), find(b"iloc"));
    let infe = [&be32(21)[..], b"infe\x02\0\0\0\0\x02\0\0Exif\0"].concat();
    // item 2, in this file, one extent: a four-byte offset to the TIFF header, then the Exif
    let extent = |at: usize| [&[0u8, 2, 0, 0, 0, 1][..], &be32(at), &be32(exif.len() + 4)].concat();
    let grown = infe.len() + extent(0).len();
    let entry = extent(HEIC.len() + grown + 8);

    let mut out = HEIC.to_vec();
    // the boxes' sizes, and where the picture's own bytes start (item 1's extent)
    for (at, by) in [(meta, grown), (iinf, infe.len()), (iloc, entry.len()), (iloc + 22, grown)] {
        out[at..at + 4].copy_from_slice(&be32(size_at(at) + by));
    }
    // the item counts (16-bit)
    out[iinf + 13] = 2;
    out[iloc + 15] = 2;
    // the later box first, so the earlier one's end stays put
    for (end, bytes) in [(iloc + size_at(iloc), entry), (iinf + size_at(iinf), infe)] {
        out.splice(end..end, bytes);
    }
    [&out[..], &be32(exif.len() + 12), b"mdat\0\0\0\0", exif].concat()
}

/// A rating set on the camera comes through a HEIF's import as a JPEG's does; this one carries it as Exif `Rating`.
#[test]
fn import_preserves_a_heifs_embedded_rating() {
    let exif = lightcraft_meta::write_exif(&lightcraft_meta::Metadata { rating: Some(4), ..Default::default() });
    let bytes = heic_with_exif(&exif);
    assert_eq!(lightcraft_meta::extract(&bytes).rating, Some(4), "the reader finds it");
    let src = temp_dir("heic-embedded-rating");
    std::fs::write(src.join("photo.heic"), &bytes).unwrap();

    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    assert_eq!(ids(&r, "imported"), 1, "{r}");
    assert_eq!(s.catalog.photos().next().unwrap().rating, 4);

    let _ = std::fs::remove_dir_all(&src);
}

#[test]
fn import_preserves_embedded_rejected_rating() {
    use lightcraft_codecs::{ChromaSubsampling, EncodeImage, EncodeMeta, Samples, encode_jpeg};
    let src = temp_dir("embedded-rejected-rating-test");
    let px = [128u8; 40 * 30 * 3];

    // Case 1: EXIF rating -1
    let exif = lightcraft_meta::write_exif(&lightcraft_meta::Metadata { rating: Some(-1), ..Default::default() });
    let meta = EncodeMeta { exif: Some(&exif), ..Default::default() };
    let bytes = encode_jpeg(&EncodeImage::new(40, 30, 3, Samples::U8(&px)), 90, ChromaSubsampling::S444, &meta).unwrap();
    std::fs::write(src.join("exif_rejected.jpg"), &bytes).unwrap();

    // Case 2: XMP rating -1
    let xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="-1"/></rdf:RDF></x:xmpmeta>"#;
    let meta = EncodeMeta { xmp: Some(xmp), ..Default::default() };
    let bytes = encode_jpeg(&EncodeImage::new(40, 30, 3, Samples::U8(&px)), 90, ChromaSubsampling::S444, &meta).unwrap();
    std::fs::write(src.join("xmp_rejected.jpg"), &bytes).unwrap();

    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    assert_eq!(ids(&r, "imported"), 2);
    let exif_p = s.catalog.photos().find(|p| p.file_name == "exif_rejected.jpg").unwrap();
    assert_eq!(exif_p.rating, 0);
    assert_eq!(exif_p.flag, lightcraft_catalog::Flag::Reject);

    let xmp_p = s.catalog.photos().find(|p| p.file_name == "xmp_rejected.jpg").unwrap();
    assert_eq!(xmp_p.rating, 0);
    assert_eq!(xmp_p.flag, lightcraft_catalog::Flag::Reject);

    let _ = std::fs::remove_dir_all(&src);
}

#[test]
fn import_preserves_embedded_xmp_png_and_webp() {
    use lightcraft_catalog::ColorLabel;
    use lightcraft_codecs::{EncodeImage, EncodeMeta, Samples, encode_png, encode_webp_lossless};
    let src = temp_dir("embedded-xmp-png-webp-test");
    let px = [128u8; 40 * 30 * 3];

    // PNG with embedded XMP rating and label
    let png_xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="4" xmp:Label="Red"/></rdf:RDF></x:xmpmeta>"#;
    let png_meta = EncodeMeta { xmp: Some(png_xmp), ..Default::default() };
    let png_bytes = encode_png(&EncodeImage::new(40, 30, 3, Samples::U8(&px)), &png_meta).unwrap();
    std::fs::write(src.join("embedded.png"), &png_bytes).unwrap();

    // WebP with embedded XMP rating and label
    let webp_xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="2" xmp:Label="Blue"/></rdf:RDF></x:xmpmeta>"#;
    let webp_meta = EncodeMeta { xmp: Some(webp_xmp), ..Default::default() };
    let webp_bytes = encode_webp_lossless(&EncodeImage::new(40, 30, 3, Samples::U8(&px)), &webp_meta).unwrap();
    std::fs::write(src.join("embedded.webp"), &webp_bytes).unwrap();

    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    assert_eq!(ids(&r, "imported"), 2);

    let png_photo = s.catalog.photos().find(|p| p.file_name == "embedded.png").unwrap();
    assert_eq!(png_photo.rating, 4);
    assert_eq!(png_photo.label, Some(ColorLabel::Red));

    let webp_photo = s.catalog.photos().find(|p| p.file_name == "embedded.webp").unwrap();
    assert_eq!(webp_photo.rating, 2);
    assert_eq!(webp_photo.label, Some(ColorLabel::Blue));

    let _ = std::fs::remove_dir_all(&src);
}

#[test]
fn import_preserves_exif_rating_when_xmp_has_unrelated_rating_text() {
    use lightcraft_codecs::{ChromaSubsampling, EncodeImage, EncodeMeta, Samples, encode_jpeg};
    let src = temp_dir("exif-rating-unrelated-xmp-test");
    let px = [128u8; 40 * 30 * 3];

    let exif = lightcraft_meta::write_exif(&lightcraft_meta::Metadata { rating: Some(5), ..Default::default() });
    let xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:exif="http://ns.adobe.com/exif/1.0/" xmlns:dc="http://purl.org/dc/elements/1.1/"><exif:ISOSpeedRatings><rdf:Seq><rdf:li>100</rdf:li></rdf:Seq></exif:ISOSpeedRatings><dc:description><rdf:Alt><rdf:li xml:lang="x-default">Rating guide mentioning xmp:Rating</rdf:li></rdf:Alt></dc:description></rdf:Description></rdf:RDF></x:xmpmeta>"#;
    let meta = EncodeMeta { exif: Some(&exif), xmp: Some(xmp), ..Default::default() };
    let bytes = encode_jpeg(&EncodeImage::new(40, 30, 3, Samples::U8(&px)), 90, ChromaSubsampling::S444, &meta).unwrap();
    std::fs::write(src.join("iso_and_desc_rating.jpg"), &bytes).unwrap();

    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [src.join("iso_and_desc_rating.jpg").to_string_lossy()]})).unwrap();
    assert_eq!(ids(&r, "imported"), 1);
    let p = s.catalog.photos().next().unwrap();
    assert_eq!(p.rating, 5);

    let _ = std::fs::remove_dir_all(&src);
}

#[test]
fn import_rendered_file_ignores_embedded_develop_settings() {
    use lightcraft_codecs::{ChromaSubsampling, EncodeImage, EncodeMeta, Samples, encode_jpeg};
    let src = temp_dir("embedded-rendered-develop-test");
    let px = [128u8; 40 * 30 * 3];

    // A JPEG with embedded XMP containing rating and crs:Exposure2012="+1.00"
    let xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" xmp:Rating="3" crs:Exposure2012="+1.00"/></rdf:RDF></x:xmpmeta>"#;
    let meta = EncodeMeta { xmp: Some(xmp), ..Default::default() };
    let bytes = encode_jpeg(&EncodeImage::new(40, 30, 3, Samples::U8(&px)), 90, ChromaSubsampling::S444, &meta).unwrap();
    std::fs::write(src.join("rendered_with_crs.jpg"), &bytes).unwrap();

    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [src.join("rendered_with_crs.jpg").to_string_lossy()]})).unwrap();
    assert_eq!(ids(&r, "imported"), 1);
    let p = s.catalog.photos().next().unwrap();
    // Rating is imported from embedded XMP
    assert_eq!(p.rating, 3);
    // Develop settings from embedded XMP are ignored for rendered files (already baked into pixels)
    assert_eq!(p.develop.light.exposure, 0.0);
    assert_eq!(p.develop, std::sync::Arc::new(p.camera_defaults()));

    let _ = std::fs::remove_dir_all(&src);
}

#[test]
fn import_embedded_metadata_and_field_specific_sidecar_precedence() {
    use lightcraft_catalog::ColorLabel;
    use lightcraft_codecs::{ChromaSubsampling, EncodeImage, EncodeMeta, Samples, encode_jpeg};
    let src = temp_dir("embedded-sidecar-precedence-test");
    let px = [128u8; 40 * 30 * 3];

    // Case 1: JPEG with embedded Rating 4 and Label Blue, external sidecar with only Label Red
    let xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="4" xmp:Label="Blue"/></rdf:RDF></x:xmpmeta>"#;
    let meta = EncodeMeta { xmp: Some(xmp), ..Default::default() };
    let bytes1 = encode_jpeg(&EncodeImage::new(40, 30, 3, Samples::U8(&px)), 90, ChromaSubsampling::S444, &meta).unwrap();
    std::fs::write(src.join("partial.jpg"), &bytes1).unwrap();
    let partial_sidecar = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Label="Red"/></rdf:RDF></x:xmpmeta>"#;
    std::fs::write(src.join("partial.xmp"), partial_sidecar).unwrap();

    // Case 2: JPEG with embedded Rating 4 and Label Blue, without sidecar
    let px2 = [129u8; 40 * 30 * 3];
    let bytes2 = encode_jpeg(&EncodeImage::new(40, 30, 3, Samples::U8(&px2)), 90, ChromaSubsampling::S444, &meta).unwrap();
    std::fs::write(src.join("no_sidecar.jpg"), &bytes2).unwrap();

    // Case 3: JPEG with embedded Rating 4 and Label Blue, complete sidecar override with Rating 1 and Label Red
    let px3 = [130u8; 40 * 30 * 3];
    let bytes3 = encode_jpeg(&EncodeImage::new(40, 30, 3, Samples::U8(&px3)), 90, ChromaSubsampling::S444, &meta).unwrap();
    std::fs::write(src.join("complete.jpg"), &bytes3).unwrap();
    let complete_sidecar = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:Rating="1" xmp:Label="Red"/></rdf:RDF></x:xmpmeta>"#;
    std::fs::write(src.join("complete.xmp"), complete_sidecar).unwrap();

    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    assert_eq!(ids(&r, "imported"), 3);

    let partial_p = s.catalog.photos().find(|p| p.file_name == "partial.jpg").unwrap();
    assert_eq!(partial_p.rating, 4);
    assert_eq!(partial_p.label, Some(ColorLabel::Red));

    let no_sidecar_p = s.catalog.photos().find(|p| p.file_name == "no_sidecar.jpg").unwrap();
    assert_eq!(no_sidecar_p.rating, 4);
    assert_eq!(no_sidecar_p.label, Some(ColorLabel::Blue));

    let complete_p = s.catalog.photos().find(|p| p.file_name == "complete.jpg").unwrap();
    assert_eq!(complete_p.rating, 1);
    assert_eq!(complete_p.label, Some(ColorLabel::Red));

    let _ = std::fs::remove_dir_all(&src);
}

#[test]
fn import_partial_sidecar_override_with_rendered_develop() {
    use lightcraft_catalog::ColorLabel;
    use lightcraft_codecs::{ChromaSubsampling, EncodeImage, EncodeMeta, Samples, encode_jpeg};
    let src = temp_dir("embedded-sidecar-rendered-develop-test");
    let px = [128u8; 40 * 30 * 3];

    // JPEG with embedded Rating 4, Label Blue, and crs:Exposure2012="+2.00"
    let xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" xmp:Rating="4" xmp:Label="Blue" crs:Exposure2012="+2.00"/></rdf:RDF></x:xmpmeta>"#;
    let meta = EncodeMeta { xmp: Some(xmp), ..Default::default() };
    let bytes = encode_jpeg(&EncodeImage::new(40, 30, 3, Samples::U8(&px)), 90, ChromaSubsampling::S444, &meta).unwrap();
    std::fs::write(src.join("photo.jpg"), &bytes).unwrap();

    // Sidecar overriding Label to Red and explicitly setting Exposure to +1.00 (no rating tag)
    let sidecar_xmp = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" xmp:Label="Red" crs:Exposure2012="+1.00"/></rdf:RDF></x:xmpmeta>"#;
    std::fs::write(src.join("photo.xmp"), sidecar_xmp).unwrap();

    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [src.join("photo.jpg").to_string_lossy()]})).unwrap();
    assert_eq!(ids(&r, "imported"), 1);
    let p = s.catalog.photos().next().unwrap();
    // Rating 4 from embedded is kept
    assert_eq!(p.rating, 4);
    // Label Red from sidecar overrides Blue
    assert_eq!(p.label, Some(ColorLabel::Red));
    // External sidecar's develop settings apply; embedded exposure +2 stays suppressed
    assert_eq!(p.develop.light.exposure, 1.0);

    let _ = std::fs::remove_dir_all(&src);
}

/// A picture encoded as the format `name`'s extension names, carrying `meta`.
fn encode_as(name: &str, meta: &lightcraft_codecs::EncodeMeta) -> Vec<u8> {
    use lightcraft_codecs::{EncodeImage, Samples, TiffCompression, encode_jpeg, encode_png, encode_tiff, encode_webp_lossless};
    let px = [128u8; 40 * 30 * 3];
    let image = EncodeImage::new(40, 30, 3, Samples::U8(&px));
    match name.rsplit('.').next().unwrap_or_default() {
        "jpg" => encode_jpeg(&image, 90, Default::default(), meta),
        "png" => encode_png(&image, meta),
        "tif" => encode_tiff(&image, TiffCompression::None, meta),
        "webp" => encode_webp_lossless(&image, meta),
        other => panic!("no encoder for {other}"),
    }
    .unwrap()
}

/// With no sidecar, Read Metadata from File takes the XMP embedded in a rendered file as the import does: without the
/// develop settings, which are already in the pixels.
#[test]
fn embedded_xmp_of_rendered_files_is_reread() {
    let src = temp_dir("embedded-xmp-reread");
    let mut baked = lightcraft_develop::DevelopSettings::default();
    baked.light.exposure = 1.0;
    let baked = baked.to_json().to_string();
    for name in ["photo.jpg", "photo.png", "photo.tif", "photo.webp"] {
        let file = src.join(name);
        let write = |rating: i8, title: &str| {
            let metadata = lightcraft_meta::Metadata { rating: Some(rating), title: Some(title.into()), ..Default::default() };
            let packet = lightcraft_meta::write_xmp(&metadata, Some(&baked));
            std::fs::write(&file, encode_as(name, &lightcraft_codecs::EncodeMeta { xmp: Some(&packet), ..Default::default() })).unwrap();
        };
        write(1, "Imported title");
        let mut s = Session::new().with_fs();
        s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
        let id = s.catalog.photos().next().unwrap().id;
        assert_eq!(s.catalog.photo(id).unwrap().kind, lightcraft_catalog::MediaKind::Image, "{name}");
        assert_eq!(s.catalog.photo(id).unwrap().rating, 1, "{name}: the import reads the embedded packet");

        write(4, "Changed title");
        let read = s.execute("photo.readMetadataFromFile", &json!({"ids": [id.0]})).unwrap();
        assert_eq!(read["failed"], json!([]), "{name}: {read}");
        assert_eq!(read["read"], json!([{"id": id.0, "from": file.to_string_lossy()}]), "{name}: {read}");
        let photo = s.catalog.photo(id).unwrap();
        assert_eq!((photo.rating, photo.meta.title.as_str()), (4, "Changed title"), "{name}");
        assert_eq!(photo.develop.light.exposure, 0.0, "{name}");
    }
    let _ = std::fs::remove_dir_all(&src);
}

/// With no XMP in the file, a rating its Exif states is read again as the import reads it.
#[test]
fn an_exif_rating_is_reread_like_import_reads_it() {
    let src = temp_dir("exif-rating-reread");
    let file = src.join("photo.png");
    let exif = lightcraft_meta::write_exif(&lightcraft_meta::Metadata { rating: Some(3), ..Default::default() });
    let bytes = encode_as("photo.png", &lightcraft_codecs::EncodeMeta { exif: Some(&exif), ..Default::default() });
    assert!(lightcraft_meta::embedded(&bytes).xmp.is_none(), "the file holds Exif and no XMP");
    std::fs::write(&file, bytes).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    let id = s.catalog.photos().next().unwrap().id;
    assert_eq!(s.catalog.photo(id).unwrap().rating, 3, "the import reads the Exif rating");
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    s.execute("photo.rate", &json!({"rating": 0})).unwrap();

    let read = s.execute("photo.readMetadataFromFile", &json!({"ids": [id.0]})).unwrap();
    assert_eq!(read["failed"], json!([]), "{read}");
    assert_eq!(s.catalog.photo(id).unwrap().rating, 3, "{read}");
    let _ = std::fs::remove_dir_all(&src);
}

/// A sidecar that is there but isn't UTF-8 text is a failed read: the photo's embedded XMP doesn't stand in for it, and
/// the catalog and the undo steps stay as they were.
#[test]
fn a_non_utf8_sidecar_does_not_fall_back_to_the_embedded_xmp() {
    let src = temp_dir("non-utf8-sidecar");
    let file = src.join("photo.jpg");
    let metadata = lightcraft_meta::Metadata { rating: Some(4), title: Some("Embedded title".into()), ..Default::default() };
    let packet = lightcraft_meta::write_xmp(&metadata, None);
    let original = encode_as("photo.jpg", &lightcraft_codecs::EncodeMeta { xmp: Some(&packet), ..Default::default() });
    std::fs::write(&file, &original).unwrap();
    let mut s = Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
    let id = s.catalog.photos().next().unwrap().id;
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    s.execute("photo.rate", &json!({"rating": 2})).unwrap();
    let previous_title = s.catalog.photo(id).unwrap().meta.title.clone();
    s.execute("photo.setMeta", &json!({"title": "Catalog title"})).unwrap();
    let before = s.catalog.photo(id).unwrap().clone();
    let sidecar = src.join("photo.xmp");
    let invalid = [0xffu8, 0xfe, 0x80];
    std::fs::write(&sidecar, invalid).unwrap();

    let read = s.execute("photo.readMetadataFromFile", &json!({"ids": [id.0]})).unwrap();
    assert_eq!(read["read"], json!([]), "{read}");
    assert_eq!(read["failed"].as_array().unwrap().len(), 1, "{read}");
    assert_eq!(read["failed"][0]["id"], id.0);
    let photo = s.catalog.photo(id).unwrap();
    assert_eq!((photo.rating, &photo.meta.title), (before.rating, &before.meta.title));
    assert_eq!(photo.develop, before.develop);

    s.execute("edit.undo", &json!({})).unwrap();
    let photo = s.catalog.photo(id).unwrap();
    assert_eq!((photo.rating, &photo.meta.title), (2, &previous_title), "a failed read adds no undo step");
    assert_eq!(std::fs::read(&file).unwrap(), original);
    assert_eq!(std::fs::read(&sidecar).unwrap(), invalid);
    let _ = std::fs::remove_dir_all(&src);
}
