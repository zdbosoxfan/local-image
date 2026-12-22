#[test]
fn psd_probe_reads_embedded_capture_time_gps_and_title() {
    let metadata = lightcraft_meta::Metadata {
        capture_time: lightcraft_meta::DateTime::parse_iso("2023-05-14T14:40:39"),
        gps: Some(lightcraft_meta::Gps { latitude: 45.0, longitude: 7.0, altitude: None }),
        title: Some("PSD metadata".into()),
        ..Default::default()
    };
    let bytes = crate::tests_export::synthetic_psd_with_metadata(1, &metadata);
    let probe = probe_bytes("metadata.psd", &bytes).unwrap();
    assert_eq!(probe.captured.as_deref(), Some("2023-05-14T14:40:39"));
    assert_eq!(probe.meta.gps, Some((45.0, 7.0)));
    assert_eq!(probe.meta.title, "PSD metadata");
}

use super::*;
use lightcraft_codecs::{ChromaSubsampling, EncodeImage, EncodeMeta, Samples, encode_jpeg};

#[test]
fn raw_section_off_keeps_the_highlight_mode() {
    use lightcraft_develop::{Demosaic, HighlightMode};
    let mut s = lightcraft_develop::DevelopSettings::default();
    s.raw.demosaic = Demosaic::Rcd;
    s.raw.highlights = HighlightMode::Clip;
    s.set_section_enabled("raw", false);
    let o = RawOptions::of(&s);
    assert_eq!((o.demosaic, o.highlights), (Demosaic::Auto, HighlightMode::Clip));
}

/// A rendered photo loaded reduced (a preview source): the linear-light reduction left a dark
/// outline (below zero) beside every bright edge.
#[test]
fn reduced_still_images_keep_the_dark_side_of_bright_edges() {
    let (w, h) = (900u32, 60u32);
    let samples: Vec<u8> = (0..w * h).flat_map(|i| if i % w < 451 { [6u8; 3] } else { [255u8; 3] }).collect();
    let png = lightcraft_codecs::encode_png(&EncodeImage::new(w, h, 3, Samples::U8(&samples)), &EncodeMeta::default()).unwrap();
    let (full, _) = load_bytes(&png, usize::MAX).unwrap();
    let dark = full.get(10, 10);
    let (img, _) = load_bytes(&png, 300).unwrap();
    assert_eq!(img.width, 300);
    for p in &img.data {
        for c in 0..3 {
            assert!(p[c] >= dark[c] * 0.999, "{p:?} below the dark side {dark:?}");
        }
    }
}

#[test]
fn high_resolution_jpeg_import_and_scaled_reference_loading() {
    // A real ~95 MP finished-export size, above the generic 32 MP codec limit.
    let jpeg = li_testkit::constant_gray_jpeg(11_928, 7_952);
    assert!(matches!(lightcraft_codecs::decode(&jpeg, lightcraft_codecs::DecodeOptions::fit(64, 64)), Err(lightcraft_codecs::Error::TooLarge(_, _))));
    let probe = probe_bytes("high-resolution-final.jpg", &jpeg).unwrap();
    assert_eq!((probe.width, probe.height, probe.kind), (11_928, 7_952, MediaKind::Image));
    let (image, source) = load_vec(jpeg, 512).unwrap();
    assert_eq!((image.width, image.height), (512, 341));
    assert!(!source.raw);
    assert!(image.data.iter().flatten().all(|&v| v.is_finite() && (v - 0.21586).abs() < 0.002));
}

#[test]
fn still_image_import_keeps_a_source_pixel_ceiling() {
    let jpeg = li_testkit::constant_gray_jpeg(16_384, 8_193); // just beyond the explicit still-image budget
    const { assert!((16_384u64 * 8_193) > MAX_STILL_IMAGE_PIXELS) };
    assert!(probe_bytes("over-budget.jpg", &jpeg).unwrap_err().contains("image too large"));
    assert!(load_vec(jpeg, 64).unwrap_err().contains("image too large"));
}

#[test]
fn ds_finding_sensor_confidence_matches_normalized_active_samples() {
    let bytes = crate::tests_xmp::synthetic_dng_with(None, Default::default());
    let mut raw = lightcraft_raw::decode(&bytes).unwrap();
    raw.black.delta_h = vec![1.0; raw.active_area.width];
    let n = raw.normalized().unwrap();
    let samples = raw.normalized_samples().unwrap();
    for y in 0..n.height {
        for x in 0..n.width {
            assert_eq!(samples.get(x, y, 0), n.data[y * n.width + x]);
        }
    }
    let confidence = sensor_clip_confidence(&raw).unwrap();
    assert!(confidence.data.iter().all(|v| (0.0..=1.0).contains(v)));
    // Exercise the real decode path used by render workers, including clipping metadata.
    let (_, info) = load_bytes(&bytes, 16).unwrap();
    assert!(info.clip_confidence.is_some());
}

/// Each tile's confidence is the mean over channels of its clipped-sample fraction: per CFA
/// colour for a mosaic, per channel for linear RGB, and all-or-nothing for monochrome.
#[test]
fn sensor_confidence_is_the_mean_clipped_fraction_per_channel() {
    let mut raw = lightcraft_raw::decode(&crate::tests_xmp::synthetic_dng_with(None, Default::default())).unwrap();
    raw.width = 4;
    raw.height = 4;
    raw.active_area = lightcraft_raw::Rect::new(0, 0, 4, 4);
    raw.crop = raw.active_area;
    raw.black = lightcraft_raw::BlackLevel::uniform(0.0);
    raw.white = vec![1000.0];
    raw.cfa = Some(lightcraft_raw::Cfa::bayer("RGGB").unwrap());
    let mut data = vec![200; 16];
    // the first 2×2 tile: red, one of its two greens and blue clipped
    data[0] = 1000;
    data[1] = 1000;
    data[5] = 1000;
    raw.data = lightcraft_raw::RawData::U16(data);
    let p = sensor_clip_confidence(&raw).unwrap();
    assert_eq!((p.width, p.height), (2, 2));
    assert_eq!(p.data, vec![5.0 / 6.0, 0.0, 0.0, 0.0]);
    raw.cfa = None;
    let p = sensor_clip_confidence(&raw).unwrap();
    assert_eq!((p.width, p.height), (4, 4));
    assert_eq!(p.data.iter().filter(|&&v| v == 1.0).count(), 3);
    assert!(p.data.iter().all(|&v| v == 0.0 || v == 1.0));
    raw.width = 2;
    raw.height = 1;
    raw.cpp = 3;
    raw.active_area = lightcraft_raw::Rect::new(0, 0, 2, 1);
    raw.crop = raw.active_area;
    raw.data = lightcraft_raw::RawData::U16(vec![1000, 200, 1000, 200, 200, 200]);
    assert_eq!(sensor_clip_confidence(&raw).unwrap().data, vec![2.0 / 3.0, 0.0]);
}

/// A CR3-shaped file (not decodable yet) whose only content is a `PRVW` preview box.
fn cr3_with_preview(w: u32, h: u32) -> Vec<u8> {
    let px: Vec<u8> = (0..w * h).flat_map(|i| [(i % 251) as u8, 128, 200]).collect();
    let jpeg = encode_jpeg(&EncodeImage::new(w, h, 3, Samples::U8(&px)), 90, ChromaSubsampling::S444, &EncodeMeta::default()).unwrap();
    let mut b = b"\0\0\0\x18ftypcrx \0\0\0\x01crx isom".to_vec();
    b.extend_from_slice(&((24 + jpeg.len()) as u32).to_be_bytes());
    b.extend_from_slice(b"PRVW\0\0\0\0\0\x01");
    b.extend_from_slice(&(w as u16).to_be_bytes());
    b.extend_from_slice(&(h as u16).to_be_bytes());
    b.extend_from_slice(b"\0\x01");
    b.extend_from_slice(&(jpeg.len() as u32).to_be_bytes());
    b.extend_from_slice(&jpeg);
    b
}

/// Issue #138: a DNG's own profile look (hue/saturation map, look table, tone curve) is
/// applied when it's developed — Lightroom-converted DNGs rendered flat and muted without it.
#[test]
fn dng_profile_look_is_applied() {
    use lightcraft_raw::profile::{HsvTable, ProfileLook, ToneCurve};
    let plain = crate::tests_xmp::synthetic_dng_with(None, Default::default());
    let mut raw = lightcraft_raw::decode(&plain).unwrap();
    let sat = |img: &RgbFrame| {
        img.data.iter().map(|p| (p[0].max(p[1]).max(p[2]) - p[0].min(p[1]).min(p[2])) / p[0].max(p[1]).max(p[2]).max(1e-6)).sum::<f32>()
            / img.data.len() as f32
    };
    let (before, info) = load_bytes(&plain, 64).unwrap();
    assert!(sat(&before) > 0.05, "the synthetic scene is coloured");
    assert!(info.camera_tone.is_none());
    // a map that removes all saturation, and a tone curve
    let grey = HsvTable { hue_divisions: 4, sat_divisions: 2, val_divisions: 1, data: vec![[0.0, 0.0, 1.0]; 8], srgb_value: false };
    raw.color.profile = ProfileLook {
        hue_sat_map: [Some(grey), None],
        look_table: None,
        tone_curve: ToneCurve::from_tag(&[0.0, 0.0, 0.18, 0.3, 1.0, 1.0]),
        ..Default::default()
    };
    let with = lightcraft_raw::write_dng(&raw, &Default::default()).unwrap();
    let (mut after, info) = load_bytes(&with, 64).unwrap();
    lightcraft_pipeline::local::white_balance(&mut after, &info, &Default::default());
    assert!(sat(&after) < 1e-3, "saturation {} → {}", sat(&before), sat(&after));
    // a saturation-only map keeps brightness roughly (HSV value is kept in ProPhoto RGB)
    let mean = |img: &RgbFrame| img.data.iter().map(|p| p[0].max(p[1]).max(p[2])).sum::<f32>() / img.data.len() as f32;
    assert!((0.8..1.1).contains(&(mean(&after) / mean(&before))), "{} vs {}", mean(&after), mean(&before));
    let tone = info.camera_tone.expect("the DNG tone curve becomes the camera tone");
    assert!((tone.apply(0.18) - 0.3).abs() < 0.01, "{}", tone.apply(0.18));
    // the Camera look under Automatic follows it, not the maker's curve
    let camera = lightcraft_develop::DevelopSettings { look: lightcraft_develop::Look::Camera, ..Default::default() };
    let grey = lightcraft_pipeline::tone2::tone_map(&camera, &info, 0.0, 0.0, 0.0).apply(0.18);
    assert!((grey - 0.3).abs() < 0.01, "{grey}");
    // a look table alone changes the render too (applied after exposure)
    raw.color.profile = ProfileLook {
        look_table: Some(HsvTable { hue_divisions: 1, sat_divisions: 2, val_divisions: 1, data: vec![[0.0, 1.0, 0.5]; 2], srgb_value: false }),
        ..Default::default()
    };
    let (mut dim, info) = load_bytes(&lightcraft_raw::write_dng(&raw, &Default::default()).unwrap(), 64).unwrap();
    lightcraft_pipeline::local::white_balance(&mut dim, &info, &Default::default());
    assert!((mean(&dim) / mean(&before) - 0.5).abs() < 0.02, "{} vs {}", mean(&dim), mean(&before));
}

/// A raw stored without its mosaic and already balanced (as a Sony M / S ARW is) gives the camera's white balance presets
/// the temperature and tint they have for the camera's mosaic, whose samples hold no balance.
#[test]
fn camera_presets_read_the_same_for_a_pre_balanced_raw() {
    let camera = lightcraft_meta::Metadata { make: Some("SONY".into()), model: Some("ILCE-7M4".into()), ..Default::default() };
    let mosaic = crate::tests_xmp::synthetic_dng_with(None, camera);
    let mut raw = lightcraft_raw::decode(&mosaic).unwrap();
    raw.cfa = None;
    raw.cpp = 3;
    raw.data = lightcraft_raw::RawData::U16(vec![4000; raw.width * raw.height * 3]);
    raw.color.analog_balance = Some([2.0, 1.0, 1.5]);
    raw.color.as_shot_neutral = Some([1.0; 3]);
    let balanced = lightcraft_raw::write_dng(&raw, &Default::default()).unwrap();
    let presets = |bytes: &[u8]| load_bytes(bytes, 64).unwrap().1.camera_wb_presets;
    let (mosaic, balanced) = (presets(&mosaic), presets(&balanced));
    assert!(mosaic.iter().any(|p| p.name == "Daylight"), "{mosaic:?}");
    assert_eq!(balanced.len(), mosaic.len());
    for (b, m) in balanced.iter().zip(&mosaic) {
        assert_eq!(b.name, m.name);
        assert!((b.temp - m.temp).abs() < 1.0 && (b.tint - m.tint).abs() < 0.1, "{b:?} vs {m:?}");
    }
}

#[test]
fn unsupported_raw_falls_back_to_embedded_preview() {
    let b = cr3_with_preview(48, 32);
    let p = probe_bytes("x.cr3", &b).unwrap();
    assert_eq!((p.width, p.height, p.kind, p.format.as_str()), (48, 32, MediaKind::Raw, "CR3"));
    let (img, src) = load_bytes(&b, 24).unwrap();
    assert_eq!((img.width, img.height), (24, 16));
    assert!(!src.raw);
    // no preview at all: a clear error, not a panic
    assert!(load_bytes(b"\0\0\0\x18ftypcrx \0\0\0\x01", 24).is_err());
}

/// Issue #10: a raw variant we can't decode imports as "preview only" with the decoder's
/// reason, is rendered as the rendered JPEG it is (not as raw), says so to agents, survives a
/// library reopen, and Reload / Relink clear it once the file decodes (undoably).
#[test]
fn unsupported_raw_imports_as_preview_only_and_survives_reopen() {
    use serde_json::json;
    let dir = std::env::temp_dir().join(format!("lc-preview-only-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let (lib, files) = (dir.join("lib"), dir.join("files"));
    std::fs::create_dir_all(&files).unwrap();
    let path = files.join("DSC_0001.cr3");
    std::fs::write(&path, cr3_with_preview(96, 64)).unwrap();
    let mut s = crate::Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    // the import review already says so
    let scan = s.execute("library.importPreview", &json!({"paths": [path.to_string_lossy()]})).unwrap();
    assert!(scan["candidates"][0]["previewOnly"].as_str().is_some_and(|w| !w.is_empty()), "{scan}");
    let r = s.execute("library.import", &json!({"paths": [path.to_string_lossy()]})).unwrap();
    let id = lightcraft_catalog::PhotoId(r["imported"][0].as_u64().unwrap());
    let p = s.catalog.photo(id).unwrap().clone();
    let why = p.preview_only.clone().expect("marked preview only");
    assert!(why.to_uppercase().contains("CR3"), "the decoder's reason: {why}");
    assert_eq!(p.kind, MediaKind::Raw, "still a raw file (filters, Convert to DNG…)");
    assert!(!p.develops_raw());
    // rendered like the JPEG it is: relative white balance, display tone curve, no raw defaults
    assert_eq!(crate::media::source_info(&p), SourceInfo::default());
    assert_eq!(*p.develop, lightcraft_develop::DevelopSettings::default());
    assert!(s.render_job(id, 48, 48, false, true).unwrap().run().rendered.is_ok());
    // agents see it
    let q = s.execute("catalog.query", &json!({"filter": {}})).unwrap();
    assert_eq!(q["photos"][0]["previewOnly"], json!(why), "{q}");
    let i = s.execute("photo.inspect", &json!({"id": id.0})).unwrap();
    assert_eq!(i["preview_only"], json!(why), "{i}");
    // a library reopen keeps it
    s.persist().unwrap();
    drop(s);
    let mut s = crate::Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().preview_only.as_deref(), Some(why.as_str()));
    // the file decodes now (here: replaced by a DNG): Reload clears it, undo brings it back
    std::fs::write(&path, crate::tests_xmp::synthetic_dng_with(None, lightcraft_meta::Metadata::default())).unwrap();
    let r = s.execute("photo.reload", &json!({"ids": [id.0]})).unwrap();
    assert_eq!(r["reloaded"], json!([id.0]), "{r}");
    assert!(s.catalog.photo(id).unwrap().develops_raw());
    assert!(crate::media::source_info(s.catalog.photo(id).unwrap()).raw);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().preview_only.as_deref(), Some(why.as_str()));
    // relinking to a file that decodes clears it too
    let dng = files.join("DSC_0001.dng");
    std::fs::write(&dng, crate::tests_xmp::synthetic_dng_with(None, lightcraft_meta::Metadata::default())).unwrap();
    s.execute("photo.relink", &json!({"id": id.0, "path": dng.to_string_lossy()})).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().preview_only, None);
    drop(s);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn quick_jobs_show_embedded_previews_then_cached_renders() {
    use crate::media::QuickSource;
    let dir = std::env::temp_dir().join(format!("lc-quick-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("a.cr3");
    std::fs::write(&path, cr3_with_preview(96, 64)).unwrap();
    let mut s = crate::Session::new().with_fs();
    let r = s.execute("library.import", &serde_json::json!({"paths": [path.to_string_lossy()]})).unwrap();
    let id = lightcraft_catalog::PhotoId(r["imported"][0].as_u64().unwrap());
    // loupe: an unedited raw opens on its embedded preview…
    let q = s.quick_view_job(id, 1600, true).unwrap().run();
    assert_eq!(q.quick, Some(QuickSource::Embedded));
    let img = q.rendered.unwrap().image;
    assert_eq!((img.width, img.height), (96, 64));
    // …and once the loupe has rendered it, on that render (any size)
    let full = s.loupe_job(id, 48, 32, true).unwrap().run();
    assert!(full.rendered.is_ok() && full.quick.is_none());
    let q = s.quick_view_job(id, 1600, true).unwrap().run();
    assert_eq!(q.quick, Some(QuickSource::Cached));
    assert_eq!(q.rendered.unwrap().image.width, 48);
    // grid: embedded first, then the real thumbnail (final, with the thumbnail job's key)
    let job = s.thumb_job(id, 128).unwrap();
    let q = s.quick_thumb_job(&job).unwrap().run();
    assert_eq!((q.quick, q.key), (Some(QuickSource::Embedded), job.key));
    drop(job.clone().run());
    assert_eq!(s.quick_thumb_job(&job).unwrap().run().quick, Some(QuickSource::Cached));
    // an edited raw: no embedded stand-in (it wouldn't show the edit)
    s.execute("library.select", &serde_json::json!({"ids": [id.0]})).unwrap();
    s.execute("develop.set", &serde_json::json!({"control": "light.exposure", "value": 1.0})).unwrap();
    let job = s.thumb_job(id, 128).unwrap();
    assert!(s.quick_thumb_job(&job).is_none());
    assert_eq!(s.quick_view_job(id, 1600, true).unwrap().run().quick, Some(QuickSource::Small));
    let _ = std::fs::remove_dir_all(&dir);
}
