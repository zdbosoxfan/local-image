use super::*;

fn layered_document() -> Document {
    let mut doc = Document::new("budget fixture", Size::new(2, 2), ColorMode::Rgb, SampleType::U8);
    for (name, color) in [("bottom", [0.2, 0.4, 0.6, 1.0]), ("top", [0.8, 0.6, 0.4, 1.0])] {
        let mut surface = Surface::new(doc.pixel_format());
        surface.write_region(doc.bounds(), &color.repeat(4));
        doc.layers.push(Layer::new(name, LayerContent::Raster(surface)));
    }
    let mut mask = LayerMask::reveal_all();
    mask.surface.write_region(doc.bounds(), &[0.2, 0.4, 0.6, 0.8]);
    doc.layers[0].mask = Some(mask);
    doc
}

fn parsed_file(doc: &Document, force_psb: bool) -> PsdFile {
    let (file, _) = crate::document_to_psd_with(doc, &crate::PsdExportOptions { force_psb, ..Default::default() });
    PsdFile::from_bytes(&file.to_bytes().unwrap()).unwrap()
}

#[test]
fn psd_psb_multilayer_and_mask_budget_failure_never_returns_partial_document() {
    let original = layered_document();
    // Two 2x2 RGBA layers and one grayscale mask, with the conversion's padding
    // and temporary-buffer allowance; well below one MiB for both file versions.
    let exact_budget = 130 * 130 * (4 + 4 + 1) * 3;
    for force_psb in [false, true] {
        let file = parsed_file(&original, force_psb);
        for budget in [exact_budget - 1, 130 * 130 * 4 * 3] {
            let error = psd_to_document_with_budget(&file, &lightcraft_sysmem::jobs::Interrupt::NONE, budget).unwrap_err();
            assert!(error.to_string().contains("no document was opened"), "{error}");
            assert!(error.to_string().contains("memory limit"), "{error}");
        }
        let (complete, _) = psd_to_document_with_budget(&file, &lightcraft_sysmem::jobs::Interrupt::NONE, exact_budget).unwrap();
        assert_eq!(complete.layers.len(), 2);
        for layer in &original.layers {
            let loaded = complete.layers.iter().find(|candidate| candidate.name == layer.name).unwrap();
            assert_eq!(loaded.surface().unwrap().to_interleaved(original.bounds()), layer.surface().unwrap().to_interleaved(original.bounds()));
            assert_eq!(
                loaded.mask.as_ref().map(|mask| mask.surface.to_interleaved(original.bounds())),
                layer.mask.as_ref().map(|mask| mask.surface.to_interleaved(original.bounds()))
            );
        }
        assert_eq!(crate::import("complete.psd", &file.to_bytes().unwrap()).unwrap().document.layers.len(), 2);
    }
}

/// One pixel in two opposite corners makes a layer's bounds span the canvas while it keeps
/// two tiles: the budget has to fit every kept tile and one layer's scratch, not all scratch.
#[test]
fn sparse_canvas_sized_layers_are_charged_the_tiles_they_keep() {
    let mut doc = Document::new("sparse", Size::new(512, 512), ColorMode::Rgb, SampleType::U8);
    for name in ["bottom", "middle", "top"] {
        let mut surface = Surface::new(doc.pixel_format());
        let mut mask = LayerMask::reveal_all();
        for corner in [0, 511] {
            surface.write_pixel(corner, corner, &[1.0, 0.0, 0.0, 1.0]);
            mask.surface.write_pixel(corner, corner, &[0.0]);
        }
        let mut layer = Layer::new(name, LayerContent::Raster(surface));
        layer.mask = Some(mask);
        doc.layers.push(layer);
    }
    let file = parsed_file(&doc, false);
    let layer_scratch = (512 + 128) * (512 + 128) * 4 * 3;
    let kept_tiles = 3 * 2 * 256 * 256 * (4 + 1);
    let (opened, _) = psd_to_document_with_budget(&file, &lightcraft_sysmem::jobs::Interrupt::NONE, layer_scratch + kept_tiles).unwrap();
    assert_eq!(opened.layers.len(), 3);
    for (loaded, layer) in opened.layers.iter().zip(&doc.layers) {
        assert_eq!(loaded.surface().unwrap().to_interleaved(doc.bounds()), layer.surface().unwrap().to_interleaved(doc.bounds()));
        let pixels = |l: &Layer| l.mask.as_ref().unwrap().surface.to_interleaved(doc.bounds());
        assert_eq!(pixels(loaded), pixels(layer));
    }
}

#[test]
fn psd_psb_flattened_budget_failure_is_an_error_and_exact_budget_keeps_pixels() {
    let original = layered_document();
    let exact_budget = 130 * 130 * 8 * 3;
    for force_psb in [false, true] {
        let mut file = parsed_file(&original, force_psb);
        file.layer_info = None;
        let file = PsdFile::from_bytes(&file.to_bytes().unwrap()).unwrap();
        assert!(file.layers().is_empty());
        let error = psd_to_document_with_budget(&file, &lightcraft_sysmem::jobs::Interrupt::NONE, exact_budget - 1).unwrap_err();
        assert!(error.to_string().contains("merged image could not be decoded"), "{error}");
        assert!(error.to_string().contains("no document was opened"), "{error}");
        let (complete, _) = psd_to_document_with_budget(&file, &lightcraft_sysmem::jobs::Interrupt::NONE, exact_budget).unwrap();
        assert_eq!(complete.layers.len(), 1);
        assert_eq!(
            complete.layers[0].surface().unwrap().to_interleaved(original.bounds()),
            original.layers[1].surface().unwrap().to_interleaved(original.bounds())
        );
        let mut corrupt = file;
        corrupt.image_data.data.clear();
        assert!(psd_to_document(&corrupt).is_err());
        assert!(crate::import("broken.psd", &corrupt.to_bytes().unwrap()).is_err());
    }
}

#[test]
fn psd_psb_required_layer_and_mask_decode_failures_are_errors() {
    let original = layered_document();
    for force_psb in [false, true] {
        for channel_id in [0, CHANNEL_USER_MASK] {
            let mut file = parsed_file(&original, force_psb);
            let channel = file.layers_mut().iter_mut().flat_map(|layer| &mut layer.channels).find(|channel| channel.id == channel_id).unwrap();
            channel.compression = Some(photocraft_psd::Compression::Raw);
            channel.data.clear();
            let error = psd_to_document(&file).unwrap_err();
            assert!(error.to_string().contains(&format!("channel {channel_id} could not be decoded")), "{error}");
            assert!(error.to_string().contains("no document was opened"), "{error}");
            assert!(crate::import("broken.psd", &file.to_bytes().unwrap()).is_err());
        }
    }
}

#[test]
fn smart_filter_mask_is_visible_immediately_after_open() {
    let (file, base) = smart_file_with_unfiltered(Rect::new(0, 0, 2, 2));
    let (doc, _) = psd_to_document(&file).unwrap();
    let LayerContent::Smart(smart) = &doc.layers[0].content else { panic!("expected a smart object") };
    assert_eq!(smart.cache.as_ref().unwrap().pixel(0, 0), base.pixel(0, 0));
}

/// `smart_mask_file` with an `FEid` item holding unfiltered pixels over `rect` and a black
/// filter mask there (the unfiltered pixels show through it once mixed in).
fn smart_file_with_unfiltered(rect: Rect) -> (PsdFile, Surface) {
    with_unfiltered(smart_mask_file(false), rect)
}

fn with_unfiltered(mut file: PsdFile, rect: Rect) -> (PsdFile, Surface) {
    use photocraft_psd::filter_effects::FilterEffects;
    let mut base = Surface::new(PixelFormat::RGBA8);
    base.fill_rect(rect, &[0.1, 0.2, 0.3, 1.]);
    let mask = LayerMask { surface: Surface::with_default(PixelFormat::GRAY8, &[0.]), ..LayerMask::reveal_all() };
    let item = crate::smart_map::feid_item("synthetic-placement", &base, Some(&mask), rect, PixelFormat::RGBA8).unwrap();
    file.global_blocks.iter_mut().find(|b| &b.key == b"FEid").unwrap().data = FilterEffects { version: 3, items: vec![item] }.to_bytes();
    (file, base)
}

#[test]
fn unfiltered_smart_copy_is_charged_the_whole_tiles_it_keeps() {
    // A 2x2 copy on the corner of four tiles keeps all four, mixed over the stored layer's
    // 2x2 at the origin. The layer and the filter mask cost 130 * 130 * (4 + 1) * 3.
    let (file, base) = smart_file_with_unfiltered(Rect::new(255, 255, 257, 257));
    let layer_and_mask = 130 * 130 * (4 + 1) * 3;
    let mix_scratch = (257 + 128) * (257 + 128) * 16 * 3;
    let tiles = 4 * 256 * 256 * 4;
    let exact_budget = layer_and_mask + mix_scratch + tiles;
    let cache = |budget| {
        let (doc, _) = psd_to_document_with_budget(&file, &lightcraft_sysmem::jobs::Interrupt::NONE, budget).unwrap();
        let LayerContent::Smart(smart) = &doc.layers[0].content else { panic!("expected a smart object") };
        smart.cache.clone().unwrap()
    };
    assert_eq!(cache(exact_budget).pixel(256, 256), base.pixel(256, 256));
    assert_eq!(cache(exact_budget - 1).pixel(256, 256), [0.0; 4]);
}

#[test]
fn unfiltered_smart_copy_gives_its_tiles_back_to_later_layers() {
    // The smart layer is read first; the raster layer above it needs 130 * 130 * 4 * 3,
    // less than the four tiles the dropped copy held.
    let (file, base) = with_unfiltered(smart_mask_file_of(layered_document(), false), Rect::new(255, 255, 257, 257));
    let layer_and_mask = 130 * 130 * (4 + 1) * 3;
    let mix_scratch = (257 + 128) * (257 + 128) * 16 * 3;
    let tiles = 4 * 256 * 256 * 4;
    let (doc, _) = psd_to_document_with_budget(&file, &lightcraft_sysmem::jobs::Interrupt::NONE, layer_and_mask + mix_scratch + tiles).unwrap();
    assert_eq!(doc.layers.len(), 2);
    let LayerContent::Smart(smart) = &doc.layers[0].content else { panic!("expected a smart object") };
    assert_eq!(smart.cache.as_ref().unwrap().pixel(256, 256), base.pixel(256, 256));
}

#[test]
fn unfiltered_smart_copy_over_the_budget_keeps_the_stored_pixels() {
    let (file, base) = smart_file_with_unfiltered(Rect::new(0, 0, 2, 2));
    // Enough for the layer and its filter mask, not for the unfiltered copy.
    let (doc, _) = psd_to_document_with_budget(&file, &lightcraft_sysmem::jobs::Interrupt::NONE, 130 * 130 * (4 + 1) * 3).unwrap();
    let LayerContent::Smart(smart) = &doc.layers[0].content else { panic!("expected a smart object") };
    let stored = layered_document().layers[0].surface().unwrap().pixel(0, 0);
    assert_eq!(smart.cache.as_ref().unwrap().pixel(0, 0), stored);
    assert_ne!(stored, base.pixel(0, 0));
}

#[test]
fn saving_a_masked_smart_object_does_not_apply_its_mask_twice() {
    use photocraft_psd::filter_effects::FilterEffects;
    let mut file = smart_mask_file(false);
    let source = photocraft_codecs::Image::from_u8(2, 2, photocraft_codecs::ChannelLayout::Rgba, [26, 51, 77, 255].repeat(4)).unwrap();
    let bytes = photocraft_codecs::encode(&source, photocraft_codecs::Format::Png, &Default::default()).unwrap();
    let linked = crate::linked::LinkedFile { uuid: "synthetic-source".into(), file_name: "source.png".into(), bytes };
    file.global_blocks.push(TaggedBlock::new(*b"lnk2", crate::linked::encode_linked_file(&linked)));
    let mut base = Surface::new(PixelFormat::RGBA8);
    base.fill_rect(Rect::new(0, 0, 2, 2), &[0.1, 0.2, 0.3, 1.]);
    let mask = LayerMask { surface: Surface::with_default(PixelFormat::GRAY8, &[0.5]), ..LayerMask::reveal_all() };
    let item = crate::smart_map::feid_item("synthetic-placement", &base, Some(&mask), Rect::new(0, 0, 2, 2), PixelFormat::RGBA8).unwrap();
    file.global_blocks.iter_mut().find(|b| &b.key == b"FEid").unwrap().data = FilterEffects { version: 3, items: vec![item] }.to_bytes();
    let (doc, _) = psd_to_document(&file).unwrap();
    let expected = doc.layers[0].surface().unwrap().read_region(doc.bounds());
    let saved = crate::export(&doc, "psd", &Default::default()).unwrap();
    let reopened = crate::import("mask.psd", &saved.bytes).unwrap().document;
    assert!(matches!(reopened.layers[0].content, LayerContent::Smart(_)));
    for (a, b) in reopened.layers[0].surface().unwrap().read_region(doc.bounds()).iter().zip(expected) {
        assert!((a - b).abs() <= 1. / 255.);
    }
}

fn smart_mask_file(force_psb: bool) -> PsdFile {
    let mut doc = layered_document();
    doc.layers.truncate(1);
    smart_mask_file_of(doc, force_psb)
}

/// `doc` with its bottom layer made a smart object carrying a blur filter and a filter mask.
fn smart_mask_file_of(mut doc: Document, force_psb: bool) -> PsdFile {
    use photocraft_psd::filter_effects::{EffectsPlane, FilterEffects, FilterEffectsItem};
    doc.layers[0].mask = None;
    let mut file = parsed_file(&doc, force_psb);
    let stack = crate::smart_map::FilterStack {
        filters: vec![photocraft_doc::SmartFilter {
            command: "filter.blur.gaussianBlur".into(),
            params: serde_json::json!({"radius": 1.0}),
            blend: BlendMode::Normal,
            opacity: 1.0,
            visible: true,
        }],
        ..Default::default()
    };
    let mut warnings = Vec::new();
    let spec = crate::smart_map::PlacedSpec {
        idnt: "synthetic-source",
        placed: "synthetic-placement",
        transform: photocraft_geom::Affine::IDENTITY,
        perspective: None,
        size: (2.0, 2.0),
        dpi: 72.0,
        warp: None,
        filter_fx: Some(crate::smart_map::filter_fx(&stack, "smart", &mut warnings)),
    };
    file.layers_mut()[0].blocks.push(TaggedBlock::new(*b"SoLd", crate::smart_map::sold_bytes(None, &spec, &mut warnings)));
    let rect = photocraft_psd::Rect { top: 0, left: 0, bottom: 2, right: 2 };
    let item = FilterEffectsItem {
        id: spec.placed.into(),
        version: 1,
        rect,
        depth: 8,
        max_channels: 0,
        slots: vec![None, None],
        mask: Some((rect, EffectsPlane::encode(photocraft_psd::Compression::Raw, &[51, 102, 153, 204], 2, 2, 8).unwrap())),
    };
    file.global_blocks.push(TaggedBlock::new(*b"FEid", FilterEffects { version: 3, items: vec![item] }.to_bytes()));
    PsdFile::from_bytes(&file.to_bytes().unwrap()).unwrap()
}

#[test]
fn psd_psb_smart_filter_mask_is_budgeted_and_required_decode_errors_are_fatal() {
    use photocraft_psd::filter_effects::FilterEffects;
    let exact_budget = 130 * 130 * (4 + 1) * 3;
    for force_psb in [false, true] {
        let file = smart_mask_file(force_psb);
        assert!(psd_to_document_with_budget(&file, &lightcraft_sysmem::jobs::Interrupt::NONE, exact_budget - 1).is_err());
        let (complete, _) = psd_to_document_with_budget(&file, &lightcraft_sysmem::jobs::Interrupt::NONE, exact_budget).unwrap();
        let LayerContent::Smart(smart) = &complete.layers[0].content else { panic!("expected a smart object") };
        assert_eq!(smart.filter_mask.as_ref().unwrap().surface.to_interleaved(complete.bounds()), [51, 102, 153, 204]);
        for malformed_block in [false, true] {
            let mut broken = file.clone();
            let block = broken.global_blocks.iter_mut().find(|block| &block.key == b"FEid").unwrap();
            if malformed_block {
                block.data.clear();
            } else {
                let mut effects = FilterEffects::parse(&block.data).unwrap();
                effects.items[0].mask.as_mut().unwrap().1.data.clear();
                block.data = effects.to_bytes();
            }
            let error = psd_to_document(&broken).unwrap_err();
            assert!(error.to_string().contains("smart filter mask"), "{error}");
            assert!(error.to_string().contains("no document was opened"), "{error}");
            assert!(crate::import("broken-smart.psd", &broken.to_bytes().unwrap()).is_err());
        }
    }
}

fn file() -> PsdFile {
    let doc = Document::new("test", Size::new(1, 1), ColorMode::Rgb, SampleType::U8);
    crate::document_to_psd(&doc)
}
#[test]
fn channel_free_huge_layer_is_empty() {
    let mut file = file();
    file.layer_info = Some(photocraft_psd::LayerInfo {
        merged_alpha: false,
        layers: vec![LayerRecord { rect: photocraft_psd::Rect { top: 0, left: 0, bottom: 300_000, right: 300_000 }, ..Default::default() }],
        padding: None,
    });
    let (doc, _) = psd_to_document(&file).unwrap();
    assert!(doc.layers[0].surface().unwrap().tiles().next().is_none());
}
#[test]
fn oversized_flattened_psd_is_refused_before_decode() {
    let mut file = file();
    file.header.width = 300_000;
    file.header.height = 300_000;
    let error = psd_to_document(&file).unwrap_err();
    assert!(error.to_string().contains("memory budget"));
}
#[test]
fn layers_share_one_conversion_budget() {
    let file = file();
    let fmt = PixelFormat::RGBA8;
    let mut ctx = Ctx {
        file: &file,
        fmt,
        mask_fmt: fmt,
        cc: 3,
        cmyk: false,
        warnings: vec![],
        dpi: 72.0,
        txt2: None,
        filter_effects: vec![],
        filter_effects_error: None,
        ctl: lightcraft_sysmem::jobs::Interrupt::NONE,
        done: 0,
        total: 0,
        remaining: 400_000,
        fatal: None,
        generation_remaining: crate::psd_generation::DOCUMENT_BYTES,
    };
    assert!(ctx.charge(1, 1, 4));
    assert!(ctx.charge(1, 1, 4));
    assert!(!ctx.charge(1, 1, 4));
}

/// The Multichannel fallback checks its RGBA output against the budget before allocating it
/// (here a 2x2 image, 16 bytes, against caps of 15 and 16 bytes).
#[test]
fn flat_fallback_refuses_an_output_over_the_cap() {
    use photocraft_psd::{Compression, PsdError, Version, testgen};
    let file = testgen::merged_only(Version::Psd, PsdMode::Multichannel, 8, Compression::Raw, 2, 2);
    assert!(file.composite_rgba8().is_err(), "Multichannel goes through the fallback");
    let merged = file.decode_merged().unwrap();
    assert!(matches!(flat_composite(&file, Some(&merged), 15), Err(PsdError::LimitExceeded(_))));
    let img = flat_composite(&file, Some(&merged), 16).unwrap();
    assert_eq!(img.data.len(), 16);
}

/// A composite over the budget is not retried by the fallback, which would allocate the
/// refused buffer (14.4 GB for this 60000x60000 Bitmap header).
#[test]
fn flat_fallback_does_not_retry_an_over_budget_composite() {
    use photocraft_psd::{Compression, PsdError, Version, testgen};
    let mut file = testgen::small(Version::Psb, Compression::Raw);
    file.header.color_mode = PsdMode::Bitmap;
    file.header.depth = 1;
    file.header.channels = 1;
    file.header.width = 60_000;
    file.header.height = 60_000;
    let merged = vec![0u8; 16];
    let cap = photocraft_psd::compression::MAX_DECODED_BYTES;
    assert!(matches!(flat_composite(&file, Some(&merged), cap), Err(PsdError::LimitExceeded(_))));
}

/// A hostile name length ends the list instead of overflowing.
#[test]
fn unicode_names_stop_at_a_hostile_length() {
    let mut data = 1u32.to_be_bytes().to_vec();
    data.extend([0, b'A']);
    data.extend(u32::MAX.to_be_bytes());
    data.extend([0, b'B']);
    assert_eq!(unicode_names(&data), ["A"]);
}

#[test]
fn merged_plane_checks_offsets() {
    let all = [1u8, 2, 3, 4];
    assert_eq!(merged_plane(&all, 1, 2), Some(&[3u8, 4][..]));
    assert_eq!(merged_plane(&all, 2, 2), None);
    assert_eq!(merged_plane(&all, usize::MAX, 2), None);
}

#[test]
fn light_adjustment_is_kept_verbatim_and_warned() {
    // Photoshop 2026's Light layer is a `brit` block whose `CgEd` descriptor carries more
    // than Brightness/Contrast. Synthetic block: the extra key names are placeholders.
    use photocraft_psd::descriptor::{Descriptor, Value, VersionedDescriptor};
    let brit = vec![0, 0, 0xff, 0xfe, 0, 127, 0, 0];
    let d = Descriptor::new("null")
        .with("Vrsn", Value::Integer(1))
        .with("Brgh", Value::Integer(0))
        .with("Cntr", Value::Integer(-2))
        .with("Exps", Value::Double(-2.3))
        .with("Hghl", Value::Integer(-64))
        .with("useLegacy", Value::Boolean(false));
    let cged = VersionedDescriptor::new(d).to_bytes();
    let adjustment = adjust_map::parse(b"brit", &brit, Some(&cged), adjust_map::Channels::Rgb);
    assert_eq!(adjustment, photocraft_doc::Adjustment::Unsupported { psd_key: "brit".into(), raw: brit.clone() });
    let mut doc = Document::with_background("Light", Size::new(8, 8), ColorMode::Rgb, SampleType::U8, photocraft_doc::Color::WHITE);
    let mut layer = Layer::new("Light 1", LayerContent::Adjustment(adjustment));
    layer.psd_blocks = vec![(*b"brit", Arc::new(brit.clone())), (*b"CgEd", Arc::new(cged.clone()))];
    doc.layers.push(layer);
    let block = |file: &PsdFile, key: &[u8; 4]| file.layers().iter().find_map(|r| r.block(key)).map(|b| b.data.clone());
    let file = PsdFile::from_bytes(&crate::document_to_psd(&doc).to_bytes().unwrap()).unwrap();
    let (restored, warnings) = psd_to_document(&file).unwrap();
    assert!(warnings.iter().any(|w| w.contains("\"Light 1\"") && w.contains("Light settings")), "{warnings:?}");
    // Saved again unchanged, both blocks are written back byte for byte.
    let again = PsdFile::from_bytes(&crate::document_to_psd(&restored).to_bytes().unwrap()).unwrap();
    assert_eq!(block(&again, b"brit").as_deref(), Some(&brit[..]));
    assert_eq!(block(&again, b"CgEd").as_deref(), Some(&cged[..]));
    // A plain Brightness/Contrast descriptor still reads as Brightness/Contrast.
    let plain = adjust_map::write(&photocraft_doc::Adjustment::BrightnessContrast { brightness: 5.0, contrast: -2.0, legacy: false });
    assert!(!adjust_map::is_extended_brit(Some(&plain[1].1)));
    assert_eq!(
        adjust_map::parse(b"brit", &plain[0].1, Some(&plain[1].1), adjust_map::Channels::Rgb),
        photocraft_doc::Adjustment::BrightnessContrast { brightness: 5.0, contrast: -2.0, legacy: false }
    );
}
