use super::*;
use lightcraft_catalog::Meta;

fn photo() -> Photo {
    let mut p = Photo::new(PhotoId(7), Source::File { path: "/x/IMG_1.jpg".into() }, "IMG_1.jpg", "JPEG", 40, 30, "2026-01-01T00:00:00");
    p.rating = 4;
    p.flag = Flag::Pick;
    p.label = Some(ColorLabel::Purple);
    p.captured = Some("2025-06-07T08:09:10".into());
    p.meta = Meta {
        title: "Dune & sky".into(),
        caption: "Line <one>\nline two".into(),
        copyright: "© 2026 Me".into(),
        creator: "Ann Lee".into(),
        location: "Namib".into(),
        keywords: vec!["desert".into(), "red".into()],
        gps: Some((-24.75, 15.3)),
        ..Default::default()
    };
    let mut d = DevelopSettings::default();
    d.light.exposure = 0.75;
    d.effects.clarity = 22.0;
    d.crop.geometry.angle = 2.5;
    d.masks.push(lightcraft_develop::Mask { id: 1, ..Default::default() });
    p.develop = Arc::new(d);
    p
}

#[test]
fn naming() {
    assert_eq!(sidecar_path("/a/b/IMG_1.CR3", SidecarNaming::Stem), PathBuf::from("/a/b/IMG_1.xmp"));
    assert_eq!(sidecar_path("/a/b/IMG_1.CR3", SidecarNaming::Full), PathBuf::from("/a/b/IMG_1.CR3.xmp"));
}

#[test]
fn packet_roundtrip_restores_everything() {
    let p = photo();
    let x = sidecar_packet(&p, &lightcraft_catalog::Catalog::new());
    let sc = parse_sidecar(&x, false).unwrap();
    assert_eq!(sc.rating, Some(4));
    assert_eq!(sc.flag, Some(Flag::Pick));
    assert_eq!(sc.label, Some(Some(ColorLabel::Purple)));
    let mut q = Photo::new(PhotoId(7), p.source.clone(), "IMG_1.jpg", "JPEG", 40, 30, "2026-01-01T00:00:00");
    q.captured = p.captured.clone();
    q.meta.gps = p.meta.gps;
    assert!(merge_into(&mut q, &sc, "now"));
    assert_eq!(q.develop, p.develop);
    assert_eq!(q.meta, p.meta);
    assert_eq!((q.rating, q.flag, q.label), (p.rating, p.flag, p.label));
    assert_eq!(q.edited.as_deref(), Some("now"));
}

/// Another app rejects a photo in a sidecar LightCraft wrote (Bridge writes `xmp:Rating="-1"` and keeps the
/// `lc:` properties it doesn't know): the reject is read, not undone by the `lc:flag` LightCraft wrote before.
#[test]
fn a_reject_another_app_wrote_wins_over_an_older_lc_flag() {
    let cat = lightcraft_catalog::Catalog::new();
    for flag in [Flag::None, Flag::Pick] {
        let mut p = photo();
        p.flag = flag;
        let ours = sidecar_packet(&p, &cat);
        let rating = "<xmp:Rating>4</xmp:Rating>";
        assert!(ours.contains(rating), "{ours}");
        let theirs = ours.replace(rating, "<xmp:Rating>-1</xmp:Rating>");
        let sc = parse_sidecar(&theirs, true).unwrap();
        assert_eq!((sc.rating, sc.flag), (Some(0), Some(Flag::Reject)), "lc:flag {flag:?}");
    }
}

#[test]
fn deferred_crs_sidecar_keeps_existing_adjustments() {
    let x = r#"<rdf:Description xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"
        xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/"
        crs:Exposure2012="-999999" crs:IncrementalTemperature="-999999" crs:PerspectiveUpright="-999999" crs:Blacks2012="-22"/>"#;
    let sc = parse_sidecar(x, false).unwrap();
    let mut p = photo();
    let develop = Arc::make_mut(&mut p.develop);
    develop.light.exposure = 1.25;
    develop.wb.temp = 7000.0;
    develop.geometry.upright = lightcraft_develop::Upright::Level;
    assert!(merge_into(&mut p, &sc, "t"));
    assert_eq!(p.develop.light.exposure, 1.25);
    assert_eq!(p.develop.wb.temp, 7000.0);
    assert_eq!(p.develop.geometry.upright, lightcraft_develop::Upright::Level);
    assert_eq!(p.develop.light.blacks, -22.0);
}

#[test]
fn foreign_sidecar_rating_reject_label_and_crs() {
    let x = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
      <rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/"
        xmp:Rating="-1" xmp:Label="Green" crs:Exposure2012="-0.40" crs:Vibrance="+12"/></rdf:RDF></x:xmpmeta>"#;
    let sc = parse_sidecar(x, true).unwrap();
    assert_eq!((sc.rating, sc.flag, sc.label), (Some(0), Some(Flag::Reject), Some(Some(ColorLabel::Green))));
    let mut p = photo();
    let before = p.develop.clone();
    assert!(merge_into(&mut p, &sc, "t"));
    assert_eq!(p.develop.light.exposure, -0.4);
    assert_eq!(p.develop.color.vibrance, 12.0);
    assert_eq!(p.develop.effects.clarity, before.effects.clarity, "crs partial keeps unrelated settings");
    assert_eq!(p.meta.title, "Dune & sky", "fields the sidecar doesn't state are kept");
}

/// A sidecar written by Lightroom Classic (names flat, paths in `lr:hierarchicalSubject`)
/// gives the photo its keywords as paths; one without paths, the names as they are.
#[test]
fn sidecar_keywords_keep_their_hierarchy() {
    let m = lightcraft_meta::Metadata {
        keywords: vec!["Lisbon".into(), "PLACES".into(), "beach".into()],
        hierarchical_keywords: vec!["Places|Lisbon".into()],
        ..Default::default()
    };
    let sc = parse_sidecar(&lightcraft_meta::write_xmp(&m, None), false).unwrap();
    assert_eq!(sc.keywords, Some(vec!["Places|Lisbon".to_string(), "beach".to_string()]));
    let flat = lightcraft_meta::Metadata { keywords: vec!["a|b".into(), " sea ".into()], ..Default::default() };
    let sc = parse_sidecar(&lightcraft_meta::write_xmp(&flat, None), false).unwrap();
    assert_eq!(sc.keywords, Some(vec!["a|b".to_string(), "sea".to_string()]));
}

/// Saving a sidecar keeps keywords where other applications look for them: names in
/// `dc:subject`, never paths, and the paths in `lr:hierarchicalSubject`. Read back, the same
/// keywords; and the hierarchical list is ours, so clearing the keywords clears it in a sidecar
/// that had it.
#[test]
fn sidecar_writes_keyword_names_flat_and_paths_hierarchical() {
    let cat = lightcraft_catalog::Catalog::new();
    let mut p = photo();
    p.meta.keywords = vec!["Places|Italy|Rome".into(), "sunset".into()];
    let written = sidecar_packet(&p, &cat);
    let lists = lightcraft_meta::parse_xmp(&written).unwrap().metadata;
    assert_eq!(lists.keywords, ["Places", "Italy", "Rome", "sunset"], "names, not paths, in dc:subject:\n{written}");
    assert_eq!(lists.hierarchical_keywords, ["Places|Italy|Rome", "sunset"], "{written}");
    assert_eq!(parse_sidecar(&written, false).unwrap().keywords, Some(p.meta.keywords.clone()), "read back as written");

    p.meta.keywords.clear();
    let rules = lightcraft_meta::MergeRules { owned: OWNED, owned_if_present: OWNED_IF_STATED };
    let cleared = lightcraft_meta::merge_xmp(&written, &sidecar_packet(&p, &cat), rules).unwrap();
    assert!(!cleared.contains("<dc:subject>") && !cleared.contains("<lr:hierarchicalSubject>"), "{cleared}");
}

/// A WebP keeps its EXIF and XMP chunks after the image data, a TIFF's first IFD can follow its strips and a
/// JPEG's Exif other long segments, so the orientation can be past the first [`ORIENTATION_SPAN`] of the file.
/// Every file gives what the import gives reading it whole: Exif over XMP wherever each is, a WebP's last EXIF
/// chunk and a JPEG's first Exif segment; a TIFF orientation is exactly one SHORT, and a file that states none has
/// none.
#[test]
fn the_file_orientation_is_found_after_the_image_data() {
    use lightcraft_meta::Orientation;
    let dir = std::env::temp_dir().join(format!("lc-file-orientation-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let exif = lightcraft_meta::write_exif(&lightcraft_meta::Metadata { orientation: Some(Orientation::Rotate90), ..Default::default() });
    let span = ORIENTATION_SPAN as usize;
    let (o6, o8) = (Some(Orientation::Rotate90), Some(Orientation::Rotate270));
    // a WebP: VP8X, then `chunks`
    let webp = |chunks: &[(&[u8], Vec<u8>)]| {
        let mut w = b"RIFF\0\0\0\0WEBP".to_vec();
        for (id, data) in [(&b"VP8X"[..], vec![0; 10])].iter().chain(chunks) {
            w.extend_from_slice(id);
            w.extend_from_slice(&(data.len() as u32).to_le_bytes());
            w.extend_from_slice(data);
            if data.len() % 2 == 1 {
                w.push(0);
            }
        }
        w
    };
    let image = |len: usize| (&b"VP8L"[..], vec![0; len]);
    let exif_chunk = (&b"EXIF"[..], [&b"Exif\0\0"[..], &exif].concat());
    // an EXIF chunk over the span (orientation 6 too), one stating no orientation, and an XMP packet stating 8
    let huge_exif = (&b"EXIF"[..], [&b"Exif\0\0"[..], &exif, &vec![0; span]].concat());
    let plain = lightcraft_meta::write_exif(&lightcraft_meta::Metadata::default());
    let plain_chunk = (&b"EXIF"[..], [&b"Exif\0\0"[..], &plain].concat());
    let packet = lightcraft_meta::write_xmp(&lightcraft_meta::Metadata { orientation: o8, ..Default::default() }, None);
    let xmp_chunk = (&b"XMP "[..], packet.clone().into_bytes());
    // the XMP packet padded with whitespace to `len` bytes
    let padded_xmp = |len: usize| {
        let mut p = packet.clone().into_bytes();
        p.resize(len, b' ');
        (&b"XMP "[..], p)
    };
    // an EXIF chunk holding only a TIFF header, whose IFD offset (16) points past the chunk's end into the next
    // chunk's data, where an IFD stating orientation 6 sits
    let stray_exif = (&b"EXIF"[..], b"II*\0\x10\0\0\0".to_vec());
    let stray_ifd = (&b"JUNK"[..], vec![1, 0, 0x12, 1, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0, 0, 0, 0, 0]);
    // a TIFF whose first IFD follows more than the first MiB of image data: an orientation tag of `values` values
    // whose field starts with `value` (with more than two, it is an offset), a tag pointing elsewhere, and an XMP
    // packet (tag 700) stored after the IFD
    let tiff = |le: bool, orientation: Option<(u32, u16)>, xmp: Option<&str>| {
        let (u16_of, u32_of): (fn(u16) -> [u8; 2], fn(u32) -> [u8; 4]) =
            if le { (u16::to_le_bytes, u32::to_le_bytes) } else { (u16::to_be_bytes, u32::to_be_bytes) };
        let strips = span + 64;
        let mut entries = Vec::new();
        if let Some((values, value)) = orientation {
            entries.push((274u16, 3u16, values, [u16_of(value), [0, 0]].concat()));
        }
        entries.push((305, 2, 64, u32_of(4).to_vec()));
        let packet_at = 8 + strips + 2 + 12 * (entries.len() + usize::from(xmp.is_some())) + 4;
        if let Some(x) = xmp {
            entries.push((700, 7, x.len() as u32, u32_of(packet_at as u32).to_vec()));
        }
        let mut t = if le { b"II*\0".to_vec() } else { b"MM\0*".to_vec() };
        t.extend_from_slice(&u32_of(8 + strips as u32));
        t.resize(8 + strips, 0);
        t.extend_from_slice(&u16_of(entries.len() as u16));
        for (tag, kind, count, value) in entries {
            t.extend_from_slice(&u16_of(tag));
            t.extend_from_slice(&u16_of(kind));
            t.extend_from_slice(&u32_of(count));
            t.extend_from_slice(&value);
        }
        t.extend_from_slice(&[0; 4]);
        t.extend_from_slice(xmp.unwrap_or_default().as_bytes());
        t
    };
    // a JPEG: the APP1 payloads `early`, more than the first MiB of other segments, `late`, the image data
    let jpeg = |early: &[Vec<u8>], late: &[Vec<u8>]| {
        let app1 = |j: &mut Vec<u8>, payload: &Vec<u8>| {
            j.extend_from_slice(&[0xff, 0xe1]);
            j.extend_from_slice(&(payload.len() as u16 + 2).to_be_bytes());
            j.extend_from_slice(payload);
        };
        let mut j = vec![0xff, 0xd8];
        early.iter().for_each(|p| app1(&mut j, p));
        for _ in 0..17 {
            j.extend_from_slice(&[0xff, 0xef, 0xff, 0xff]);
            j.resize(j.len() + 0xfffd, 0);
        }
        late.iter().for_each(|p| app1(&mut j, p));
        j.extend_from_slice(&[0xff, 0xda, 0, 2, 0xff, 0xd9]);
        j
    };
    let exif_app1 = [&b"Exif\0\0"[..], &exif].concat();
    let plain_app1 = [&b"Exif\0\0"[..], &plain].concat();
    let xmp_app1 = [&b"http://ns.adobe.com/xap/1.0/\0"[..], packet.as_bytes()].concat();
    for (name, bytes, want) in [
        ("small.webp", webp(&[image(64), exif_chunk.clone()]), o6),
        ("large.webp", webp(&[image(span + 64), exif_chunk.clone(), xmp_chunk.clone()]), o6),
        // EXIF wins in whichever order the chunks come, and an XMP in the first MiB doesn't stop the search
        ("reversed.webp", webp(&[image(span + 64), xmp_chunk.clone(), exif_chunk.clone()]), o6),
        ("xmp-first.webp", webp(&[xmp_chunk.clone(), image(span + 64), exif_chunk.clone()]), o6),
        ("none.webp", webp(&[image(span + 64), exif_chunk.clone()])[..span + 100].to_vec(), None),
        ("xmp.webp", webp(&[image(span + 64), xmp_chunk.clone()]), o8),
        // an EXIF chunk of any size is read by its IFD: one over the span, one (without `Exif\0\0`, big-endian)
        // whose IFD is more than the span into it
        ("huge.webp", webp(&[image(span + 64), huge_exif, xmp_chunk.clone()]), o6),
        ("late-ifd.webp", webp(&[image(span + 64), (&b"EXIF"[..], tiff(false, Some((1, 6)), None)), xmp_chunk.clone()]), o6),
        // nothing outside the EXIF chunk is read for its IFD
        ("outside.webp", webp(&[image(span + 64), stray_exif, stray_ifd, xmp_chunk.clone()]), o8),
        // the last EXIF chunk counts, here a late one stating no orientation after one in the first MiB
        ("last-exif.webp", webp(&[exif_chunk, image(span + 64), plain_chunk, xmp_chunk]), o8),
        // an XMP chunk of the span is read
        ("span-xmp.webp", webp(&[image(64), padded_xmp(span)]), o8),
        ("le.tif", tiff(true, Some((1, 8)), None), o8),
        ("be.tif", tiff(false, Some((1, 8)), None), o8),
        ("offset.tif", tiff(true, Some((3, 8)), None), None),
        // the tag wins over the IFD's XMP; XMP fills in for no tag or an invalid one
        ("both.tif", tiff(true, Some((1, 6)), Some(&packet)), o6),
        ("xmp.tif", tiff(false, None, Some(&packet)), o8),
        ("invalid.tif", tiff(true, Some((1, 0)), Some(&packet)), o8),
        ("none.jpg", jpeg(&[], &[]), None),
        ("xmp-first.jpg", jpeg(std::slice::from_ref(&xmp_app1), std::slice::from_ref(&exif_app1)), o6),
        ("xmp-only.jpg", jpeg(&[], std::slice::from_ref(&xmp_app1)), o8),
        // the first Exif segment counts, though it states no orientation
        ("two-exif.jpg", jpeg(&[plain_app1], &[exif_app1, xmp_app1]), o8),
    ] {
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        assert_eq!(file_orientation(&path.to_string_lossy()), want, "{name}");
    }
    // a larger XMP chunk isn't read, where the import (reading the whole file) takes its orientation
    let over = webp(&[image(64), padded_xmp(span + 1)]);
    assert_eq!(lightcraft_meta::extract(&over).orientation, o8);
    std::fs::write(dir.join("over-xmp.webp"), over).unwrap();
    assert_eq!(file_orientation(&dir.join("over-xmp.webp").to_string_lossy()), None);
    assert_eq!(file_orientation(&dir.join("missing.webp").to_string_lossy()), None);
    std::fs::remove_dir_all(dir).unwrap();
}

/// The same for a PNG, whose `eXIf` and XMP `iTXt` chunks can follow the image data, and a PSD, whose
/// image resources can outgrow the first [`ORIENTATION_SPAN`].
#[test]
fn a_png_or_psd_gives_the_orientation_the_import_gives() {
    let dir = std::env::temp_dir().join(format!("lc-png-psd-orientation-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let span = ORIENTATION_SPAN as usize;
    let (o6, o8) = (Some(lightcraft_meta::Orientation::Rotate90), Some(lightcraft_meta::Orientation::Rotate270));
    let exif = lightcraft_meta::write_exif(&lightcraft_meta::Metadata { orientation: o6, ..Default::default() });
    let plain = lightcraft_meta::write_exif(&lightcraft_meta::Metadata::default());
    let packet = lightcraft_meta::write_xmp(&lightcraft_meta::Metadata { orientation: o8, ..Default::default() }, None);
    // a PNG: its IHDR, then `chunks`, each with a CRC (nothing checks it)
    let png = |chunks: &[(&[u8], Vec<u8>)]| {
        let mut p = b"\x89PNG\r\n\x1a\n".to_vec();
        for (id, data) in [(&b"IHDR"[..], vec![0; 13])].iter().chain(chunks) {
            p.extend_from_slice(&(data.len() as u32).to_be_bytes());
            p.extend_from_slice(id);
            p.extend_from_slice(data);
            p.extend_from_slice(&[0; 4]);
        }
        p
    };
    let idat = |len: usize| (&b"IDAT"[..], vec![0; len]);
    let iend = (&b"IEND"[..], Vec::new());
    let exif_chunk = (&b"eXIf"[..], exif.clone());
    let plain_chunk = (&b"eXIf"[..], plain.clone());
    // an `iTXt` chunk: the keyword, compression flag `flag`, method, no language, no translated keyword, the text
    let itxt = |keyword: &[u8], flag: u8, text: &[u8]| (&b"iTXt"[..], [keyword, &[0, flag, 0, 0, 0], text].concat());
    let xmp_key = &b"XML:com.adobe.xmp"[..];
    let xmp_chunk = itxt(xmp_key, 0, packet.as_bytes());
    // the XMP packet padded with whitespace, in a chunk of `len` bytes
    let padded_xmp = |len: usize| {
        let mut p = packet.clone().into_bytes();
        p.resize(len - 22, b' ');
        itxt(xmp_key, 0, &p)
    };
    // a big-endian TIFF stream whose IFD, stating orientation 6, is more than the span into it
    let ifd = [0u8, 1, 1, 0x12, 0, 3, 0, 0, 0, 1, 0, 6, 0, 0, 0, 0, 0, 0];
    let late_ifd = [&b"MM\0*"[..], &(8 + span as u32).to_be_bytes(), &vec![0; span], &ifd].concat();
    // an `eXIf` holding only a TIFF header, whose IFD offset (20) points past the chunk's end into the next chunk's
    // data, where an IFD stating orientation 6 sits
    let stray_exif = (&b"eXIf"[..], b"II*\0\x14\0\0\0".to_vec());
    let stray_ifd = (&b"juNK"[..], vec![1, 0, 0x12, 1, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0, 0, 0, 0, 0]);
    // a PSD: its header, `colour` bytes of colour-mode data, the image resources (id, data), `pixels` other bytes
    let psd = |colour: usize, resources: &[(u16, &[u8])], pixels: usize| {
        let mut section = Vec::new();
        for (id, data) in resources {
            section.extend_from_slice(b"8BIM");
            section.extend_from_slice(&id.to_be_bytes());
            section.extend_from_slice(&[0, 0]);
            section.extend_from_slice(&(data.len() as u32).to_be_bytes());
            section.extend_from_slice(data);
            if data.len() % 2 == 1 {
                section.push(0);
            }
        }
        let mut p = b"8BPS\0\x01".to_vec();
        p.resize(26, 0);
        p.extend_from_slice(&(colour as u32).to_be_bytes());
        p.resize(p.len() + colour, 0);
        p.extend_from_slice(&(section.len() as u32).to_be_bytes());
        p.extend_from_slice(&section);
        p.resize(p.len() + pixels, 0);
        p
    };
    let long = vec![0; span + 64];
    let (exif_res, plain_res, xmp_res, long_res) = ((1058, &exif[..]), (1058, &plain[..]), (1060, packet.as_bytes()), (1039, &long[..]));
    let late_png = png(&[idat(span + 64), exif_chunk.clone()]);
    let late_psd = psd(0, &[long_res, exif_res], 0);
    for (name, bytes, want) in [
        ("early.png", png(&[exif_chunk.clone(), idat(span + 64), iend.clone()]), o6),
        ("late.png", png(&[idat(span + 64), exif_chunk.clone(), xmp_chunk.clone(), iend.clone()]), o6),
        // the `eXIf` wins in whichever order the chunks come, and an XMP in the first MiB doesn't stop the search
        ("reversed.png", png(&[idat(span + 64), xmp_chunk.clone(), exif_chunk.clone(), iend.clone()]), o6),
        ("xmp-first.png", png(&[xmp_chunk.clone(), idat(span + 64), exif_chunk.clone(), iend.clone()]), o6),
        ("xmp.png", png(&[idat(span + 64), xmp_chunk.clone(), iend.clone()]), o8),
        ("none.png", png(&[idat(span + 64), iend.clone()]), None),
        // the `eXIf` is cut short, or comes after the end of the image
        ("cut.png", late_png[..late_png.len() - 6].to_vec(), None),
        ("after-iend.png", png(&[idat(span + 64), iend.clone(), exif_chunk.clone()]), None),
        // an `eXIf` of any size is read by its IFD: with `Exif\0\0`, over the span, and with its IFD past the span
        ("prefixed.png", png(&[idat(span + 64), (&b"eXIf"[..], [&b"Exif\0\0"[..], &exif].concat())]), o6),
        ("huge.png", png(&[idat(64), (&b"eXIf"[..], [&exif[..], &vec![0; span]].concat()), xmp_chunk.clone()]), o6),
        ("late-ifd.png", png(&[idat(span + 64), (&b"eXIf"[..], late_ifd), xmp_chunk.clone()]), o6),
        // nothing outside the `eXIf` is read for its IFD
        ("outside.png", png(&[idat(span + 64), stray_exif, stray_ifd, xmp_chunk.clone()]), o8),
        // the last `eXIf` counts, here a late one stating no orientation after one in the first MiB
        ("last-exif.png", png(&[exif_chunk.clone(), idat(span + 64), plain_chunk, xmp_chunk.clone()]), o8),
        // a compressed packet or another keyword isn't the XMP; a chunk of the span is read
        ("compressed.png", png(&[idat(span + 64), xmp_chunk.clone(), itxt(xmp_key, 1, packet.as_bytes())]), o8),
        ("only-compressed.png", png(&[idat(span + 64), itxt(xmp_key, 1, packet.as_bytes())]), None),
        ("other-text.png", png(&[idat(span + 64), itxt(b"Comment", 0, packet.as_bytes())]), None),
        ("short-text.png", png(&[idat(span + 64), xmp_chunk.clone(), (&b"iTXt"[..], b"XML:com.adobe.xmp\0\0".to_vec())]), o8),
        ("span-xmp.png", png(&[idat(64), padded_xmp(span)]), o8),
        ("late.psd", late_psd.clone(), o6),
        ("early.psd", psd(0, &[exif_res], span + 64), o6),
        // Exif wins in whichever order the resources come; XMP fills in for none, or none stating an orientation
        ("both.psd", psd(0, &[xmp_res, long_res, exif_res], 0), o6),
        ("xmp.psd", psd(768, &[long_res, xmp_res], 0), o8),
        ("plain.psd", psd(0, &[long_res, plain_res, xmp_res], 0), o8),
        ("none.psd", psd(0, &[long_res], span), None),
        // as at import, nothing is taken from resources that are cut short or state their Exif twice
        ("cut.psd", late_psd[..late_psd.len() - 1].to_vec(), None),
        ("two-exif.psd", psd(0, &[long_res, exif_res, exif_res], 0), None),
    ] {
        assert_eq!(lightcraft_meta::extract(&bytes).orientation, want, "import: {name}");
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        assert_eq!(file_orientation(&path.to_string_lossy()), want, "{name}");
    }
    // a larger XMP chunk isn't read, where the import (reading the whole file) takes its orientation
    let over = png(&[idat(64), padded_xmp(span + 1)]);
    assert_eq!(lightcraft_meta::extract(&over).orientation, o8);
    std::fs::write(dir.join("over-xmp.png"), over).unwrap();
    assert_eq!(file_orientation(&dir.join("over-xmp.png").to_string_lossy()), None);
    std::fs::remove_dir_all(dir).unwrap();

    // the `eXIf` as the last chunk walked, and as the first one not: IHDR, `chunks` of empty `IDAT`, the `eXIf`
    let steps = png_chunk_steps;
    let split = |chunks: usize| png(&[vec![idat(0); chunks], vec![exif_chunk.clone()]].concat());
    let len = |chunks: usize| (8 + 25 + 12 * chunks + 12 + exif.len()) as u64;
    let walked = (0..).find(|&n| n as u64 + 2 == steps(len(n)) && n as u64 + 3 > steps(len(n + 1))).unwrap();
    let (last, past) = (split(walked), split(walked + 1));
    assert_eq!(last.len() as u64, len(walked));
    assert_eq!(png_orientation(&mut std::io::Cursor::new(&last)), o6);
    assert_eq!(lightcraft_meta::extract(&past).orientation, o6);
    assert_eq!(png_orientation(&mut std::io::Cursor::new(&past)), None);
    // image data split into chunks of a KiB is walked whatever its length, up to the limit
    let kib_chunks = png(&[vec![idat(1012); 6000], vec![exif_chunk.clone()]].concat());
    assert_eq!(png_orientation(&mut std::io::Cursor::new(&kib_chunks)), o6);
    assert_eq!(steps(u64::MAX), 1 << 20);

    // image resources that end exactly at the limit, and a byte past it
    let limit = PSD_RESOURCES_SPAN as usize;
    let padding = vec![0; limit - 58 - exif.len().next_multiple_of(2)];
    let within = psd(0, &[(1039, &padding[..]), exif_res], 0);
    assert_eq!(within.len(), limit);
    assert_eq!(psd_orientation(&mut std::io::Cursor::new(&within)), o6);
    let past = psd(1, &[(1039, &padding[..]), exif_res], 0);
    assert_eq!(lightcraft_meta::extract(&past).orientation, o6);
    assert_eq!(psd_orientation(&mut std::io::Cursor::new(&past)), None);
}

/// A JPEG's packet is read without its image data and is the one the import takes from the whole file: here written from
/// the rating in its Exif and the title in its IPTC, each after a longer segment of another kind.
#[test]
fn a_jpegs_metadata_segments_give_the_packet_the_import_takes() {
    let dir = std::env::temp_dir().join(format!("lc-jpeg-packet-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let segment = |marker: u8, payload: &[u8]| [&[0xff, marker][..], &(payload.len() as u16 + 2).to_be_bytes(), payload].concat();
    let exif = lightcraft_meta::write_exif(&lightcraft_meta::Metadata { rating: Some(3), ..Default::default() });
    let exif = segment(0xe1, &[&b"Exif\0\0"[..], &exif].concat());
    // the image resource 0x0404 (no name, 10 bytes), holding the IPTC dataset 2:05
    let iptc = segment(0xed, &[&b"Photoshop 3.0\0"[..], b"8BIM\x04\x04\0\0\0\0\0\x0a", b"\x1c\x02\x05\0\x05Title"].concat());
    let other = segment(0xef, &[0; 0xfffd]);
    let bytes = [&[0xffu8, 0xd8][..], &other, &exif, &other, &iptc, &segment(0xda, &[]), &[0u8; 4096], &[0xffu8, 0xd9]].concat();
    let path = dir.join("photo.jpg");
    std::fs::write(&path, &bytes).unwrap();

    let (packet, from) = read_packet(&path.to_string_lossy(), MediaKind::Image, SidecarNaming::Stem).unwrap();
    assert_eq!(from, path);
    assert_eq!(Some(&packet), crate::files::embedded_packet(&bytes).as_ref());
    let sc = parse_sidecar(&packet, false).unwrap();
    assert_eq!((sc.rating, sc.title.as_deref()), (Some(3), Some("Title")));
    assert_eq!(packet_bytes(&path).unwrap().len(), 2 + exif.len() + iptc.len(), "nothing else is taken from the file");
    std::fs::remove_dir_all(dir).unwrap();
}

/// Replacing the regions replaces what describes them too: a packet with no size or orientation of its own
/// (`mwg-rs:Rotation`, or no `AppliedToDimensions`) is not turned by the packet it replaces.
#[test]
fn replacing_regions_drops_the_earlier_packets_size_and_orientation() {
    let mut base = SidecarData {
        regions: Some(Vec::new()),
        regions_drawn_on: Some((32.0, 24.0)),
        orientation: Some(lightcraft_meta::Orientation::Rotate90),
        ..Default::default()
    };
    base.override_with(SidecarData { regions: Some(Vec::new()), ..Default::default() });
    assert!(base.regions_drawn_on.is_none());
    assert!(base.orientation.is_none());
}

#[test]
fn op_photo_collection() {
    let mut v = Vec::new();
    op_photos(
        &Op::Batch {
            ops: vec![
                Op::SetRating { id: PhotoId(1), rating: 2 },
                Op::SetFlag { id: PhotoId(1), flag: Flag::Pick },
                Op::SetLabel { id: PhotoId(3), label: None },
            ],
        },
        &mut v,
    );
    assert_eq!(v, vec![PhotoId(1), PhotoId(3)]);
    // Edit Capture Time (and its undo), alone and in a batch
    let mut v = Vec::new();
    op_photos(&Op::SetCaptured { id: PhotoId(4), captured: None }, &mut v);
    op_photos(
        &Op::Batch {
            ops: vec![
                Op::SetCaptured { id: PhotoId(5), captured: Some("1987-06-05T04:03:02".into()) },
                Op::SetCaptured { id: PhotoId(4), captured: Some("1987-06-05T04:03:02".into()) },
            ],
        },
        &mut v,
    );
    assert_eq!(v, vec![PhotoId(4), PhotoId(5)]);
}

/// A sidecar over the parser's namespace-declaration limit cannot be read or merged: the
/// save fails and the file stays, with no backup made.
#[test]
fn a_sidecar_over_the_complexity_limit_is_kept() {
    let dir = std::env::temp_dir().join(format!("lc-sidecar-complex-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let decls: String = (0..600).map(|i| format!(" xmlns:n{i}=\"urn:n:{i}\"")).collect();
    let old = format!(
        "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\"{decls}><rdf:Description rdf:about=\"\"/></rdf:RDF></x:xmpmeta>"
    );
    assert_eq!(lightcraft_meta::parse_xmp(&old).unwrap_err(), lightcraft_meta::XmpError::TooComplex);
    let path = dir.join("a.xmp");
    std::fs::write(&path, &old).unwrap();
    let fresh = lightcraft_meta::write_xmp_lc(&lightcraft_meta::Metadata { rating: Some(3), ..Default::default() }, &[("settings", "{}")]);
    assert!(sidecar_contents(&path, fresh, "t", false, false).is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), old);
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "no backup was made");
    std::fs::remove_dir_all(dir).unwrap();
}

/// Given a library where files share stems in several ways, when files arrive in an import,
/// then each of them may read the shared stem sidecar exactly when it would own it once it is
/// catalogued: the arriving files are ranked against the library's files and against each
/// other, as the write rule ranks them (upstream LightCraft 5bf0d45ba8).
#[test]
fn an_arriving_file_owns_the_stem_sidecar_exactly_when_it_would_once_catalogued() {
    use lightcraft_catalog::Catalog;
    const PATHS: [&str; 13] = [
        "/pics/trip/IMG_1.CR3",
        "/pics/trip/IMG_1.JPG",
        "/pics/trip/img_1.jpeg",
        "/Pics/Trip/IMG_1.tif",
        "/pics/trip/IMG_2.JPG",
        "/pics/trip/IMG_3.CR3",
        "/pics/trip/IMG_3.cr3.JPG",
        "/pics/trip/IMG_3.cr3",
        "/pics/other/IMG_1.JPG",
        "/pics/other/IMG_1",
        "/pics/v1.2/a.b.JPG",
        "/pics/v1.2/a.b.cr3",
        "/pics/v1.2/a",
    ];
    // the `.cr3` files are raws
    fn kind_of(path: &str) -> MediaKind {
        if path.to_lowercase().ends_with("cr3") { MediaKind::Raw } else { MediaKind::Image }
    }
    fn add(cat: &mut Catalog, path: &str, kind: MediaKind, copy_of: Option<PhotoId>) -> PhotoId {
        let id = cat.alloc_photo_id();
        let name = path.rsplit('/').next().unwrap_or(path);
        let mut p = Photo::new(id, Source::File { path: path.to_string() }, name, "X", 6, 4, "2026-01-01");
        p.kind = kind;
        p.copy_of = copy_of;
        cat.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        id
    }
    let mut c = Catalog::new();
    let ids: Vec<PhotoId> = PATHS.iter().map(|path| add(&mut c, path, kind_of(path), None)).collect();
    // a virtual copy of the first owns nothing
    add(&mut c, PATHS[0], MediaKind::Raw, Some(ids[0]));
    // the arrivals: the same names under an upper-case folder, so each shares its stem with the
    // library's files (the key lower-cases the path) without being one of them
    let incoming: Vec<(String, MediaKind)> = PATHS
        .iter()
        .map(|p| {
            let (dir, name) = p.rsplit_once('/').unwrap_or(("", p));
            (format!("{}/{name}", dir.to_uppercase()), kind_of(p))
        })
        .collect();
    // the library with these arrivals in it, the ids drawn in the order they arrive
    let arriving_in = |base: &Catalog, ks: &[usize]| -> Catalog {
        let mut cat = base.clone();
        for &k in ks {
            add(&mut cat, &incoming[k].0, incoming[k].1, None);
        }
        cat
    };
    let owns_once_catalogued = |cat: &Catalog, k: usize| -> bool {
        let path = &incoming[k].0;
        let p = cat.photos().find(|p| matches!(&p.source, Source::File { path: x } if x == path)).unwrap();
        StemOwners::of(cat).naming(p, SidecarNaming::Stem) == SidecarNaming::Stem
    };
    let as_arriving = |ks: &[usize]| -> Vec<(&str, MediaKind)> { ks.iter().map(|k| (incoming[*k].0.as_str(), incoming[*k].1)).collect() };
    let library = ImportStems::library_files(&c);
    assert_eq!(library.len(), PATHS.len(), "the virtual copy is not ranked");
    for i in 0..incoming.len() {
        let alone = ImportStems::for_import(&library, as_arriving(&[i]).into_iter());
        assert_eq!(alone.owns(&incoming[i].0), owns_once_catalogued(&arriving_in(&c, &[i]), i), "{} alone", incoming[i].0);
        for j in (0..incoming.len()).filter(|j| *j != i) {
            // every pair arriving together
            let pair = ImportStems::for_import(&library, as_arriving(&[i, j]).into_iter());
            let cat = arriving_in(&c, &[i, j]);
            for (k, other) in [(i, j), (j, i)] {
                assert_eq!(pair.owns(&incoming[k].0), owns_once_catalogued(&cat, k), "{} with {}", incoming[k].0, incoming[other].0);
            }
        }
    }
    // with an empty library the arrivals are ranked among themselves, as they would be in a
    // library of just them
    let all: Vec<usize> = (0..incoming.len()).collect();
    let alone = ImportStems::for_import(&[], as_arriving(&all).into_iter());
    let only_arrivals = arriving_in(&Catalog::new(), &all);
    for k in all {
        assert_eq!(alone.owns(&incoming[k].0), owns_once_catalogued(&only_arrivals, k), "{} without a library", incoming[k].0);
    }
}

/// A file that does not own its stem sidecar reads only its own `<file>.xmp`, and a file with
/// no ending, whose own name is the shared one, reads none.
#[test]
fn a_file_that_does_not_own_the_stem_reads_only_its_own_sidecar() {
    let dir = std::env::temp_dir().join(format!("lc-sidecar-import-stems-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let at = |name: &str| dir.join(name).to_string_lossy().into_owned();
    for name in ["IMG_1.xmp", "IMG_1.jpg.xmp"] {
        std::fs::write(dir.join(name), "<x/>").unwrap();
    }
    let (raw, jpg, bare) = (at("IMG_1.cr3"), at("IMG_1.jpg"), at("IMG_1"));
    let stems = ImportStems::for_import(
        &[],
        [(raw.as_str(), MediaKind::Raw), (jpg.as_str(), MediaKind::Image), (bare.as_str(), MediaKind::Image)].into_iter(),
    );
    assert_eq!(find_sidecar_for_import(&stems, SidecarNaming::Stem, &raw), Some(dir.join("IMG_1.xmp")));
    assert_eq!(find_sidecar_for_import(&stems, SidecarNaming::Stem, &jpg), Some(dir.join("IMG_1.jpg.xmp")));
    assert_eq!(find_sidecar_for_import(&stems, SidecarNaming::Stem, &bare), None);
    std::fs::remove_dir_all(dir).unwrap();
}
