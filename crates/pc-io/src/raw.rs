//! Camera raw import through the shared Library/Develop pipeline.
use crate::flat::image_to_document;
use crate::{ImportResult, IoError};
use photocraft_codecs::{ChannelLayout, Image};
use std::sync::Arc;

/// Recognise the same raw containers as Library, independently of the file extension.
pub fn is_raw(bytes: &[u8]) -> bool {
    lightcraft_raw::probe(bytes).is_some()
}

/// Develop with Library's camera defaults; unsupported variants use its upright preview.
pub fn import_raw(name: &str, bytes: &[u8]) -> Result<ImportResult, IoError> {
    let format = format!("{:?}", lightcraft_raw::probe(bytes).ok_or(lightcraft_raw::RawError::NotRaw)?).to_uppercase();
    // Decoded as the camera defaults ask (their highlight mode is applied at decode, for the
    // as-shot white they keep), before those defaults are read from the decoded facts.
    let opts = lightcraft_engine::files::RawOptions::of(&lightcraft_develop::DevelopSettings::for_raw(0.0, 0.0));
    let (src, info) = match decoded_source(bytes, &opts) {
        Ok(decoded) => decoded,
        Err(e) => return undecodable(name, bytes, &format, e),
    };
    if !info.raw {
        let reason = lightcraft_raw::decode(bytes).err().map(|e| e.to_string()).unwrap_or_else(|| "unsupported raw variant".into());
        return open_preview(name, bytes, &format!("{format}: {reason}"))
            .unwrap_or_else(|| Err(IoError::Raw(lightcraft_raw::RawError::Unsupported(format!("{format}: no embedded preview")))));
    }
    let settings = camera_defaults(&info);
    let mut result = render_source(name, bytes, &src, &info, &settings)?;
    result.warnings.push(format!("{format} developed by LightCraft's pipeline (camera defaults, as-shot white balance) into 16-bit ProPhoto RGB"));
    Ok(result)
}

/// A raw whose decode for the editor failed with `e`, reported by the raw decoder's own error.
fn undecodable(name: &str, bytes: &[u8], format: &str, e: IoError) -> Result<ImportResult, IoError> {
    use lightcraft_raw::RawError;
    match lightcraft_raw::decode(bytes).err() {
        Some(RawError::Unsupported(reason)) => Err(IoError::Raw(RawError::Unsupported(format!("{format}: {reason}")))),
        // Damaged sensor data: the camera's JPEG is often still intact, so the photo opens.
        Some(RawError::Corrupt(reason)) => {
            open_preview(name, bytes, &format!("{format}: the raw sensor data is damaged ({reason})")).unwrap_or(Err(IoError::Raw(RawError::Corrupt(reason))))
        }
        Some(other) => Err(IoError::Raw(other)),
        // The raw itself is sound; the editor's load failed for another reason.
        None => Err(IoError::Raw(RawError::Corrupt(e.to_string()))),
    }
}

/// The camera's embedded JPEG opened in place of sensor data that can't be developed, `why` first
/// among the warnings; `None` without a usable preview.
fn open_preview(name: &str, bytes: &[u8], why: &str) -> Option<Result<ImportResult, IoError>> {
    let preview = lightcraft_engine::files::embedded_preview_srgb(bytes, usize::MAX)?;
    let open = || {
        let img = Image::from_u8(preview.width as u32, preview.height as u32, ChannelLayout::Rgba, preview.data.iter().flatten().copied().collect())?;
        let mut result = image_to_document(name, &img)?;
        keep_packets(&mut result.document, lightcraft_meta::embedded(bytes));
        result.warnings.insert(
            0,
            format!("{why}; opened the camera's embedded {}x{} JPEG preview instead (8-bit, not the raw sensor data)", preview.width, preview.height),
        );
        Ok(result)
    };
    Some(open())
}

/// Keep the raw's descriptive packets: its XMP, and its IPTC-IIM stream as the PSD resource that holds one.
fn keep_packets(doc: &mut photocraft_doc::Document, meta: lightcraft_meta::Embedded) {
    const PSD_IPTC_RESOURCE: u16 = 1028;
    doc.metadata.xmp = meta.xmp;
    if let Some(iptc) = meta.iptc.filter(|iptc| !iptc.is_empty()) {
        doc.metadata.psd_resources.push((PSD_IPTC_RESOURCE, String::new(), Arc::new(iptc)));
    }
}

/// Default development shared with Library's raw open route.
fn camera_defaults(info: &lightcraft_pipeline::SourceInfo) -> lightcraft_develop::DevelopSettings {
    let (temp, tint) = if info.relative_wb { (6500.0, 0.0) } else { (info.as_shot_temp, info.as_shot_tint) };
    let mut settings = lightcraft_develop::DevelopSettings::for_raw(temp, tint);
    settings.optics.lens_profile = info.lens.is_some();
    settings
}

/// The last full-size decode [`develop_with_settings`] made, by content hash. Coming back from
/// Develop with new settings re-develops a Develop layer from the same file: decoding a raw
/// (demosaic, profiles) was over half of that wait (1.3 s of 2.7 s for a 21 MP ARW on a Ryzen
/// 9800X3D, measured with `bench_develop_open`). One entry, and only up to
/// [`DECODE_CACHE_MAX_BYTES`], so it can't hold much memory.
static LAST_DECODE: std::sync::Mutex<Option<(([u8; 32], u64), Arc<li_raster::RgbFrame>, lightcraft_pipeline::SourceInfo)>> = std::sync::Mutex::new(None);

/// The largest decoded source (linear float RGB) [`LAST_DECODE`] keeps: about 64 MP.
const DECODE_CACHE_MAX_BYTES: usize = 768 << 20;

#[cfg(test)]
thread_local! {
    static DECODES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn decoded_source(bytes: &[u8], opts: &lightcraft_engine::files::RawOptions) -> Result<(Arc<li_raster::RgbFrame>, lightcraft_pipeline::SourceInfo), IoError> {
    let key = (*blake3::hash(bytes).as_bytes(), opts.key());
    if let Ok(mut last) = LAST_DECODE.lock() {
        if let Some((k, src, info)) = last.as_ref()
            && *k == key
        {
            return Ok((src.clone(), info.clone()));
        }
        // another photo: free its decode before this one is made (never two held at once)
        *last = None;
    }
    #[cfg(test)]
    DECODES.with(|d| d.set(d.get() + 1));
    let (src, info) = lightcraft_engine::files::load_bytes_with(bytes, usize::MAX, opts).map_err(IoError::Unsupported)?;
    let src = Arc::new(src);
    if let Ok(mut last) = LAST_DECODE.lock() {
        *last = (src.width * src.height * 12 <= DECODE_CACHE_MAX_BYTES).then(|| (key, src.clone(), info.clone()));
    }
    Ok((src, info))
}

/// local-image: a Develop layer's source: `bytes` (a camera raw or any photo LightCraft decodes)
/// developed with `settings` (LightCraft `DevelopSettings` as JSON; missing fields take their
/// defaults) into 16-bit ProPhoto RGB, keeping the file's EXIF, XMP and IPTC. Raw files stay raw: white
/// balance, highlight recovery and lens corrections work from the sensor data.
pub fn develop_with_settings(name: &str, bytes: &[u8], settings: &serde_json::Value) -> Result<ImportResult, IoError> {
    let settings: lightcraft_develop::DevelopSettings =
        serde_json::from_value(settings.clone()).map_err(|e| IoError::Unsupported(format!("develop settings: {e}")))?;
    let (src, info) = decoded_source(bytes, &lightcraft_engine::files::RawOptions::of(&settings))?;
    render_source(name, bytes, &src, &info, &settings)
}

fn render_source(
    name: &str,
    bytes: &[u8],
    src: &Arc<li_raster::RgbFrame>,
    info: &lightcraft_pipeline::SourceInfo,
    settings: &lightcraft_develop::DevelopSettings,
) -> Result<ImportResult, IoError> {
    use lightcraft_pipeline::{OutputDepth, OutputSpace, RenderRequest};
    // The developed geometry's full size (orientation and crop applied), asked for as the
    // Library's full-size export asks: the source's own box would shrink a photo turned 90 degrees.
    let (w, h) = lightcraft_pipeline::native_output_size(src.width, src.height, settings);
    let req = RenderRequest {
        space: OutputSpace::ProPhoto,
        depth: OutputDepth::U16,
        exact_size: true,
        ..RenderRequest::fit(w.round().max(1.0) as usize, h.round().max(1.0) as usize)
    };
    lightcraft_pipeline::check_mask_budget(src, info, settings, &req).map_err(IoError::Unsupported)?;
    // The Library's content key of an imported file is its BLAKE3 identity; a Duplicate's own
    // `:dupN` key is not known from the bytes, so its own AI results are left out here.
    let content_key = blake3::hash(bytes).to_hex();
    let rendered = lightcraft_engine::media::develop_original(src, info, settings, content_key.as_str(), &req);
    let Some((width, height, lightcraft_pipeline::DeepSamples::U16(samples))) = rendered.deep.as_ref().map(|d| (d.width, d.height, &d.samples)) else {
        return Err(IoError::Unsupported(format!("{name}: the develop pipeline produced no 16-bit output")));
    };
    let img = Image::from_u16(width as u32, height as u32, ChannelLayout::Rgb, samples)?;
    let mut r = image_to_document(name, &img)?;
    r.document.icc_profile = Some(Arc::new(lightcraft_codecs::icc::write_named(lightcraft_codecs::NamedSpace::ProPhoto)));
    let mut meta = lightcraft_meta::embedded(bytes);
    r.document.metadata.exif = meta.exif.take().map(Arc::new);
    keep_packets(&mut r.document, meta);
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightcraft_raw::testgen::{DngSpec, mosaic, scene};

    static CACHE_TEST: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn dng(w: usize, h: usize, neutral: [f64; 3]) -> Vec<u8> {
        let mut spec = DngSpec::cfa(w, h, mosaic(&scene(w, h), w, [0, 1, 1, 2], 0, 65535));
        spec.as_shot_neutral = Some(neutral);
        spec.build()
    }

    fn pixels(r: &ImportResult) -> Vec<f32> {
        let l = &r.document.layers[0];
        let s = l.surface().expect("pixels");
        s.read_region(r.document.bounds())
    }

    /// Re-developing the same file with new settings reuses its decode, and gives exactly what a
    /// fresh decode gives; another file replaces it.
    #[test]
    fn redevelop_reuses_the_decode_and_matches_a_fresh_one() {
        let _test = CACHE_TEST.lock().unwrap();
        let a = dng(40, 24, [0.6, 1.0, 0.8]);
        let b = dng(40, 24, [0.7, 1.0, 0.5]);
        let plain = serde_json::json!({});
        let brighter = serde_json::json!({ "light": { "exposure": 1.0 } });
        let decodes = || DECODES.with(std::cell::Cell::get);
        let n0 = decodes();
        let first = develop_with_settings("a.dng", &a, &plain).unwrap();
        let bright = develop_with_settings("a.dng", &a, &brighter).unwrap();
        let again = develop_with_settings("a.dng", &a, &plain).unwrap();
        assert_eq!(decodes() - n0, 1, "one decode for three develops of the same file");
        assert_eq!(pixels(&first), pixels(&again));
        assert_ne!(pixels(&first), pixels(&bright));
        let other = develop_with_settings("b.dng", &b, &plain).unwrap();
        assert_eq!(decodes() - n0, 2, "another file decodes");
        assert_ne!(pixels(&first), pixels(&other));
        // and the first one again: decoded afresh (one entry), same result
        let back = develop_with_settings("a.dng", &a, &plain).unwrap();
        assert_eq!(decodes() - n0, 3);
        assert_eq!(pixels(&first), pixels(&back));
    }

    /// A Develop layer renders as the Library does: an AI patch made from another photo (settings
    /// synced from another frame) is left out.
    #[test]
    fn develop_leaves_out_ai_patches_of_other_photos() {
        let _test = CACHE_TEST.lock().unwrap();
        let bytes = dng(40, 24, [0.6, 1.0, 0.8]);
        let key = "pc-io-raw-foreign-patch";
        let red = lightcraft_pipeline::patches::PatchPixels { width: 8, height: 8, data: vec![[1.0, 0.0, 0.0, 1.0]; 64] };
        lightcraft_pipeline::patches::insert(key, Arc::new(red));
        let mut settings = lightcraft_develop::DevelopSettings::default();
        let plain = develop_with_settings("a.dng", &bytes, &settings.to_json()).unwrap();
        settings.spots.push(lightcraft_develop::Spot {
            mode: lightcraft_develop::SpotMode::Ai,
            patch: Some(lightcraft_develop::AiPatch {
                orientation: lightcraft_geom::Orientation::Normal,
                key: key.into(),
                source: "another photo".into(),
                rect: [0.0, 0.0, 1.0, 1.0],
                engine: "test".into(),
                seed: 0,
                geometry: String::new(),
            }),
            ..Default::default()
        });
        let foreign = develop_with_settings("a.dng", &bytes, &settings.to_json()).unwrap();
        assert_eq!(pixels(&foreign), pixels(&plain));
    }

    /// Brush strokes past a mask's dab budget fail a Develop layer and the Camera Raw Filter, as
    /// they fail a Library render, rather than leaving the later strokes out.
    #[test]
    fn an_over_budget_brush_mask_fails_the_develop() {
        use lightcraft_develop::{BrushStroke, DevelopSettings, Mask, MaskComponent, MaskOp, MaskShape};
        use lightcraft_geom::Point;
        let _test = CACHE_TEST.lock().unwrap();
        let (w, h) = (64, 40);
        let far = BrushStroke { points: vec![Point::new(-4000.0, 0.5), Point::new(4000.0, 0.5)], size: 0.05, ..Default::default() };
        let shape = MaskShape::Brush { strokes: vec![far; 10] };
        let component = MaskComponent { enabled: true, name: None, op: MaskOp::Add, invert: false, shape };
        let settings = DevelopSettings { masks: vec![Mask { components: vec![component], ..Default::default() }], ..Default::default() };
        let e = develop_with_settings("a.dng", &dng(w, h, [0.6, 1.0, 0.8]), &settings.to_json()).unwrap_err().to_string();
        assert!(e.contains("dabs"), "{e}");
        let e = crate::develop_filter::render_working(vec![[0.2; 3]; w * h], w, h, &settings).unwrap_err();
        assert!(e.contains("dabs"), "{e}");
    }

    /// A photo turned 90 degrees in Develop arrives at its full size, upright: not fitted into the
    /// unturned box.
    #[test]
    fn develop_turned_a_quarter_keeps_the_full_size() {
        let _test = CACHE_TEST.lock().unwrap();
        let bytes = dng(64, 40, [0.6, 1.0, 0.8]);
        let turned = develop_with_settings("a.dng", &bytes, &serde_json::json!({ "orientation": "Rotate90" })).unwrap();
        assert_eq!(turned.document.size, photocraft_geom::Size::new(40, 64));
    }

    #[test]
    fn develop_raw_options_are_used_and_part_of_the_decode_cache_key() {
        let _test = CACHE_TEST.lock().unwrap();
        let bytes = dng(52, 36, [0.6, 1.0, 0.8]);
        let a: lightcraft_develop::DevelopSettings = serde_json::from_value(serde_json::json!({})).unwrap();
        let b: lightcraft_develop::DevelopSettings = serde_json::from_value(serde_json::json!({"raw": {"demosaic": "rcd", "highlights": "clip"}})).unwrap();
        let oa = lightcraft_engine::files::RawOptions::of(&a);
        let ob = lightcraft_engine::files::RawOptions::of(&b);
        assert_ne!(oa.key(), ob.key());
        let (src_a, _) = decoded_source(&bytes, &oa).unwrap();
        let (src_b, info_b) = decoded_source(&bytes, &ob).unwrap();
        assert!(!Arc::ptr_eq(&src_a, &src_b), "different raw options decode again");
        let (expected, _) = lightcraft_engine::files::load_bytes_with(&bytes, usize::MAX, &ob).unwrap();
        assert_eq!(src_b.data, expected.data);
        let req = lightcraft_pipeline::RenderRequest {
            space: lightcraft_pipeline::OutputSpace::ProPhoto,
            depth: lightcraft_pipeline::OutputDepth::U16,
            ..lightcraft_pipeline::RenderRequest::fit(src_b.width, src_b.height)
        };
        let expected = lightcraft_engine::media::develop(&src_b, &info_b, &b, &req, None, true).deep.unwrap();
        let lightcraft_pipeline::DeepSamples::U16(samples) = expected.samples else { panic!("U16") };
        let img = Image::from_u16(expected.width as u32, expected.height as u32, ChannelLayout::Rgb, &samples).unwrap();
        let expected = image_to_document("options.dng", &img).unwrap();
        let actual = develop_with_settings("options.dng", &bytes, &serde_json::to_value(&b).unwrap()).unwrap();
        assert_eq!(pixels(&actual), pixels(&expected));
        let (back, _) = decoded_source(&bytes, &oa).unwrap();
        assert_eq!(back.data, src_a.data);
    }
    #[test]
    fn raw_import_matches_library_defaults_and_explicit_develop() {
        let _test = CACHE_TEST.lock().unwrap();
        // A Nikon TIFF/EP raw, not a DNG-only route.
        let (w, h) = (64, 40);
        let bytes = lightcraft_raw::testgen::tiff_ep("NIKON CORPORATION", w, h, &mosaic(&scene(w, h), w, [0, 1, 1, 2], 0, 65535), [0, 1, 1, 2], 16, vec![]);
        assert_eq!(lightcraft_raw::probe(&bytes), Some(lightcraft_raw::RawFormat::Nef));
        let (_, info) = lightcraft_engine::files::load_bytes(&bytes, usize::MAX).unwrap();
        assert!(info.raw);
        let settings = camera_defaults(&info);
        let actual = import_raw("camera.nef", &bytes).unwrap();
        let explicit = develop_with_settings("camera.nef", &bytes, &settings.to_json()).unwrap();
        assert_eq!(pixels(&actual), pixels(&explicit));
        // decoded as Library decodes a photo: with the options its settings ask for
        let opts = lightcraft_engine::files::RawOptions::of(&settings);
        let (src, info) = lightcraft_engine::files::load_bytes_with(&bytes, usize::MAX, &opts).unwrap();
        let expected = render_source("camera.nef", &bytes, &Arc::new(src), &info, &settings).unwrap();
        assert_eq!(pixels(&actual), pixels(&expected));
        assert_eq!(actual.document.icc_profile, explicit.document.icc_profile);
    }

    #[test]
    fn raw_import_decodes_clipped_highlights_with_the_camera_defaults_mode() {
        let _test = CACHE_TEST.lock().unwrap();
        let (w, h) = (64, 40);
        // brighter than white, so channels clip and the highlight modes differ
        let bright: Vec<[f32; 3]> = scene(w, h).iter().map(|p| p.map(|c| c * 1.8)).collect();
        let mut spec = DngSpec::cfa(w, h, mosaic(&bright, w, [0, 1, 1, 2], 0, 65535));
        spec.as_shot_neutral = Some([0.6, 1.0, 0.8]);
        let bytes = spec.build();
        let (_, info) = lightcraft_engine::files::load_bytes(&bytes, usize::MAX).unwrap();
        let settings = camera_defaults(&info);
        assert_eq!(settings.raw.highlights, lightcraft_develop::HighlightMode::Opposed);
        let mut base = settings.clone();
        base.raw.highlights = lightcraft_develop::HighlightMode::Reconstruct;
        let explicit = develop_with_settings("bright.dng", &bytes, &settings.to_json()).unwrap();
        let reconstruct = develop_with_settings("bright.dng", &bytes, &base.to_json()).unwrap();
        assert_ne!(pixels(&explicit), pixels(&reconstruct), "the input exercises the highlight mode");
        let actual = import_raw("bright.dng", &bytes).unwrap();
        assert_eq!(pixels(&actual), pixels(&explicit), "opening a raw renders the camera defaults it reports");
    }

    /// A healthy raw whose editor decode failed for another reason (low memory headroom, say)
    /// stays an error: its intact camera JPEG is not opened as if the sensor data were damaged.
    #[test]
    fn a_healthy_raw_that_fails_to_load_is_not_opened_as_damaged() {
        use lightcraft_raw::testgen::{TiffBuilder, Val};
        let (w, h) = (16, 16);
        let data = mosaic(&scene(w, h), w, [0, 1, 1, 2], 0, 65535);
        let img = Image::from_u8(32, 20, ChannelLayout::Rgb, vec![180; 32 * 20 * 3]).unwrap();
        let jpeg = photocraft_codecs::encode(&img, photocraft_codecs::Format::Jpeg, &Default::default()).unwrap();
        let mut t = TiffBuilder::default();
        let strip = t.blob(data.iter().flat_map(|v| v.to_le_bytes()).collect());
        let preview = t.blob(jpeg.clone());
        let raw = t.ifd(vec![
            (254, Val::Long(vec![0])),
            (256, Val::Long(vec![w as u32])),
            (257, Val::Long(vec![h as u32])),
            (258, Val::Short(vec![16])),
            (259, Val::Short(vec![1])),
            (262, Val::Short(vec![32803])),
            (273, Val::Blobs(vec![strip])),
            (277, Val::Short(vec![1])),
            (278, Val::Long(vec![h as u32])),
            (279, Val::Long(vec![(data.len() * 2) as u32])),
            (33421, Val::Short(vec![2, 2])),
            (33422, Val::Byte(vec![0, 1, 1, 2])),
        ]);
        t.chain = vec![t.ifd(vec![
            (271, Val::Ascii("NIKON CORPORATION".into())),
            (330, Val::Ifds(vec![raw])),
            (513, Val::Blobs(vec![preview])),
            (514, Val::Long(vec![jpeg.len() as u32])),
        ])];
        let bytes = t.build();
        assert!(lightcraft_raw::decode(&bytes).is_ok(), "the raw decoder itself reads it");
        assert!(lightcraft_engine::files::embedded_preview_srgb(&bytes, usize::MAX).is_some(), "it has a camera JPEG");
        let r = undecodable("camera.nef", &bytes, "NEF", IoError::Unsupported("memory headroom".into()));
        assert!(matches!(r, Err(IoError::Raw(lightcraft_raw::RawError::Corrupt(_)))), "{:?}", r.map(|r| r.warnings));
    }

    #[test]
    #[ignore = "requires a hardware GPU; run explicitly with --ignored --nocapture"]
    fn raw_shared_real_gpu_parity() {
        let _test = CACHE_TEST.lock().unwrap();
        assert!(lightcraft_gpu::available(), "hardware GPU is required");
        let adapter = lightcraft_gpu::adapter_name().unwrap();
        assert!(!adapter.to_lowercase().contains("llvmpipe"), "software adapter is not a GPU validation");
        eprintln!("shared raw GPU parity: {adapter}");
        let bytes = dng(96, 64, [0.6, 1.0, 0.8]);
        let (_, info) = lightcraft_engine::files::load_bytes(&bytes, usize::MAX).unwrap();
        let settings = camera_defaults(&info);
        let opts = lightcraft_engine::files::RawOptions::of(&settings);
        let (src, info) = lightcraft_engine::files::load_bytes_with(&bytes, usize::MAX, &opts).unwrap();
        let req = lightcraft_pipeline::RenderRequest {
            space: lightcraft_pipeline::OutputSpace::ProPhoto,
            depth: lightcraft_pipeline::OutputDepth::U16,
            ..lightcraft_pipeline::RenderRequest::fit(src.width, src.height)
        };
        let rendered = lightcraft_gpu::render(&Arc::new(src), &info, &settings, &req, None).expect("must actually render on the GPU");
        let deep = rendered.deep.unwrap();
        let lightcraft_pipeline::DeepSamples::U16(samples) = deep.samples else { panic!("16-bit output") };
        let img = Image::from_u16(deep.width as u32, deep.height as u32, ChannelLayout::Rgb, &samples).unwrap();
        let expected = image_to_document("gpu.dng", &img).unwrap();
        let t = std::time::Instant::now();
        let actual = import_raw("gpu.dng", &bytes).unwrap();
        eprintln!("shared import path {}x{}: {:.2} ms", deep.width, deep.height, t.elapsed().as_secs_f64() * 1000.0);
        assert_eq!(pixels(&actual), pixels(&expected));
    }
}
