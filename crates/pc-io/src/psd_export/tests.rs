use super::*;

fn document(width: u32, height: u32) -> Document {
    Document::new("size estimate", photocraft_geom::Size::new(width, height), ColorMode::Rgb, SampleType::U8)
}

fn color_overlay_document() -> Document {
    let mut doc = document(8, 8);
    let mut layer = Layer::raster("Paint", doc.pixel_format());
    layer.surface_mut().unwrap().fill_rect(photocraft_geom::Rect::new(1, 1, 5, 5), &[0.0, 0.0, 0.0, 1.0]);
    layer.effects.enabled = true;
    layer.effects.items.push(photocraft_doc::Effect::ColorOverlay {
        common: photocraft_doc::FxCommon::new(photocraft_color::BlendMode::Normal, 1.0),
        color: photocraft_color::Color::rgb(1.0, 0.0, 0.0),
    });
    doc.layers.push(layer);
    doc
}

fn written_psd(doc: &Document) -> PsdFile {
    let out = crate::export(doc, "effects.psd", &crate::ExportOptions::default()).unwrap();
    PsdFile::from_bytes(&out.bytes).unwrap()
}

#[test]
fn effects_export_aligns_layer_blocks() {
    let mut doc = color_overlay_document();
    let format = doc.pixel_format();
    doc.layers.push(Layer::group("Group", vec![Layer::raster("Child", format)]));
    let file = written_psd(&doc);
    assert!(file.layers().iter().any(|layer| layer.block(b"lfx2").is_some()));
    for layer in file.layers() {
        for block in &layer.blocks {
            assert!(block.data.len().is_multiple_of(4), "{}: {:?} has {} bytes", layer.name(), block.key, block.data.len());
            assert!(block.padding.is_none());
        }
    }
}

#[test]
fn effects_export_flags_layers_and_groups_with_disabled_styles() {
    let mut doc = color_overlay_document();
    let mut group = Layer::group("Group", vec![Layer::raster("Child", doc.pixel_format())]);
    group.effects = doc.layers[0].effects.clone();
    group.effects.enabled = false;
    doc.layers.push(group);
    let file = written_psd(&doc);
    let layers = file.layers();
    assert!(layers.iter().any(|layer| layer.block(b"lfxs").is_some()));
    for layer in layers {
        assert_eq!(layer.flags.0 & 0x20 != 0, layer.block(b"lfx2").is_some() || layer.block(b"lfxs").is_some(), "{}", layer.name());
    }
}

#[test]
fn effects_export_drops_a_legacy_block_when_writing_modern_effects() {
    let mut doc = color_overlay_document();
    let mut group = Layer::group("Group", vec![Layer::raster("Child", doc.pixel_format())]);
    group.effects = doc.layers[0].effects.clone();
    doc.layers.push(group);
    let mut file = written_psd(&doc);
    let legacy = vec![0; 4];
    for layer in &mut file.layer_info.as_mut().unwrap().layers {
        if layer.block(b"lfx2").is_some() || layer.block(b"lfxs").is_some() {
            layer.blocks.push(TaggedBlock::new(*b"lrFX", legacy.clone()));
        }
    }
    let mut opened = crate::import("effects.psd", &file.to_bytes().unwrap()).unwrap().document;
    // A native document can carry both blocks.
    for layer in &mut doc.layers {
        layer.psd_blocks.push((*b"lrFX", std::sync::Arc::new(legacy.clone())));
    }
    let file = written_psd(&doc);
    for name in ["Paint", "Group"] {
        let layer = file.layers().iter().find(|l| l.name() == name).unwrap();
        assert!(layer.block(b"lfx2").is_some() || layer.block(b"lfxs").is_some());
        assert!(layer.block(b"lrFX").is_none(), "{name}");
    }
    for layer in &mut opened.layers {
        layer.effects = Default::default();
    }
    assert!(written_psd(&opened).layers().iter().all(|l| l.block(b"lrFX").is_none()));
}

fn legacy_bevel_and_shadow() -> Vec<u8> {
    // Version 0, two records: a bevel the importer skips, then a drop shadow.
    let mut legacy = vec![0, 0, 0, 2];
    legacy.extend_from_slice(b"8BIMbevl");
    legacy.extend_from_slice(&6u32.to_be_bytes());
    legacy.extend_from_slice(&[1, 2, 3, 4, 5, 6]);
    legacy.extend_from_slice(b"8BIMdsdw");
    let mut rec = Vec::new();
    rec.extend_from_slice(&2u32.to_be_bytes());
    rec.extend_from_slice(&(7u32 << 16).to_be_bytes());
    rec.extend_from_slice(&0u32.to_be_bytes());
    rec.extend_from_slice(&(90u32 << 16).to_be_bytes());
    rec.extend_from_slice(&(4u32 << 16).to_be_bytes());
    rec.extend_from_slice(&[0, 0, 0xff, 0xff, 0, 0, 0, 0, 0, 0]);
    rec.extend_from_slice(b"8BIMmul ");
    rec.extend_from_slice(&[1, 1, 128]);
    rec.extend_from_slice(&[0; 10]);
    legacy.extend_from_slice(&(rec.len() as u32).to_be_bytes());
    legacy.extend(rec);
    legacy
}

#[test]
fn effects_export_writes_a_copied_shadow_even_if_the_group_has_the_same_legacy_block() {
    let mut doc = document(8, 8);
    let legacy = legacy_bevel_and_shadow();
    let mut group = Layer::group("Group", vec![Layer::raster("Child", doc.pixel_format())]);
    group.psd_blocks.push((*b"lrFX", std::sync::Arc::new(legacy.clone())));
    let (enabled, items) = crate::effects_map::parse_lrfx(&legacy).unwrap();
    // Copying the style copies the parsed effects and leaves the group's own blocks.
    group.effects.enabled = enabled;
    group.effects.items = items;
    doc.layers.push(group);
    let file = written_psd(&doc);
    let reopened = crate::import("effects.psd", &file.to_bytes().unwrap()).unwrap().document;
    let group = reopened.layers.iter().find(|layer| layer.is_group()).unwrap();
    assert_eq!(group.effects.items.len(), 1, "group styles must survive reopening");
    assert!(file.layers().iter().any(|layer| layer.block(b"lfxs").is_some()));
    assert!(file.layers().iter().all(|layer| layer.block(b"lrFX").is_none()));
}

#[test]
fn effects_export_keeps_an_unedited_legacy_block_with_unreadable_effects() {
    let legacy = legacy_bevel_and_shadow();
    let (enabled, items) = crate::effects_map::parse_lrfx(&legacy).unwrap();
    assert_eq!(items.len(), 1);

    let mut doc = document(8, 8);
    let mut layer = Layer::raster("Paint", doc.pixel_format());
    layer.effects.enabled = enabled;
    layer.effects.items = items;
    layer.psd_blocks.push((*b"lrFX", std::sync::Arc::new(legacy.clone())));
    doc.layers.push(layer);
    let file = written_psd(&doc);
    let paint = file.layers().iter().find(|l| l.name() == "Paint").unwrap();
    let kept = paint.block(b"lrFX").expect("legacy block kept");
    assert_eq!(&kept.data[..legacy.len()], legacy.as_slice());

    // Reopening an unchanged file must not lose the unsupported bevel to a generated modern style.
    let mut reopened = crate::import("effects.psd", &file.to_bytes().unwrap()).unwrap().document;
    let again = written_psd(&reopened);
    let paint = again.layers().iter().find(|l| l.name() == "Paint").unwrap();
    assert_eq!(&paint.block(b"lrFX").unwrap().data[..legacy.len()], legacy.as_slice());

    // Clearing a legacy-only style must not bring back its shadow on the next import.
    doc.layers[0].effects = Default::default();
    let cleared = written_psd(&doc);
    assert!(cleared.layers().iter().all(|l| l.block(b"lrFX").is_none()));
    let cleared = crate::import("effects.psd", &cleared.to_bytes().unwrap()).unwrap().document;
    assert!(cleared.layers[0].effects.items.is_empty());

    // Editing the style replaces the legacy block.
    reopened.layers[0].effects.items.clear();
    reopened.layers[0].effects.items.push(photocraft_doc::Effect::ColorOverlay {
        common: photocraft_doc::FxCommon::new(photocraft_color::BlendMode::Normal, 1.0),
        color: photocraft_color::Color::rgb(1.0, 0.0, 0.0),
    });
    let file = written_psd(&reopened);
    let paint = file.layers().iter().find(|l| l.name() == "Paint").unwrap();
    assert!(paint.block(b"lrFX").is_none());
    assert!(paint.block(b"lfx2").is_some());
}

#[test]
fn effects_export_drops_a_stale_legacy_block_after_clearing_a_modern_style() {
    let mut doc = color_overlay_document();
    let raw = crate::effects_map::write_lfx2(true, &doc.layers[0].effects.items);
    let layer = &mut doc.layers[0];
    layer.effects.psd_raw = Some(std::sync::Arc::new(raw));
    layer.psd_blocks.push((*b"lrFX", std::sync::Arc::new(vec![0; 4])));
    layer.effects.items.clear();
    let file = written_psd(&doc);
    let paint = file.layers().iter().find(|l| l.name() == "Paint").unwrap();
    assert!(paint.block(b"lrFX").is_none());
    assert!(paint.block(b"lfx2").is_none());
}

#[test]
fn layer_flags_mark_adjustment_pixels_irrelevant() {
    let mut doc = document(2, 2);
    doc.layers.push(Layer::raster("pixels", doc.pixel_format()));
    doc.layers.push(Layer::new("invert", LayerContent::Adjustment(photocraft_doc::Adjustment::Invert)));
    let file = document_to_psd(&doc);
    let records = file.layers();
    assert_eq!(records[0].flags.0, LayerFlags::BIT4_USEFUL);
    assert_eq!(records[1].flags.0, LayerFlags::BIT4_USEFUL | LayerFlags::PIXEL_DATA_IRRELEVANT);
}

#[test]
fn photo_filter_psd_is_four_byte_aligned_and_round_trips() {
    let color = [60000u16, 30000, 0].map(|x| x as f32 / 65535.0);
    let adjustment = photocraft_doc::Adjustment::PhotoFilter { color, density: 0.14, preserve_luminosity: true };
    let mut doc =
        Document::with_background("Photo Filter PSD", photocraft_geom::Size::new(32, 24), ColorMode::Rgb, SampleType::U8, photocraft_doc::Color::WHITE);
    doc.layers.push(Layer::new("Warming Filter", LayerContent::Adjustment(adjustment.clone())));

    let assert_phfl = |file: &PsdFile| {
        let records = &file.layer_info.as_ref().unwrap().layers;
        let data = records.iter().flat_map(|r| r.blocks.iter()).find(|b| b.key == *b"phfl").map(|b| b.data.as_slice()).expect("Photo Filter adjustment data");
        assert_eq!(data.len(), 20, "PSD layer block length includes four-byte padding");
        assert_eq!(&data[0..2], &[0, 2], "version 2 RGB Photo Filter");
        assert_eq!(&data[17..], &[0, 0, 0], "three padding bytes after the 17-byte payload");
    };

    let exported = document_to_psd(&doc);
    assert_phfl(&exported);
    let encoded = exported.to_bytes().unwrap();
    let parsed = PsdFile::from_bytes(&encoded).unwrap();
    assert_phfl(&parsed);
    let (restored, _) = crate::psd_import::psd_to_document(&parsed).unwrap();
    assert!(restored.layers.iter().any(|l| l.content == LayerContent::Adjustment(adjustment.clone())));
}

/// A 1024² RGB document with one full-canvas layer: flat colour (packs to a few KB) or noise
/// (RLE can't pack it). Its raw planes (layer RGBA + merged RGB) are 7 MiB either way.
fn sized_document(noise: bool, depth: SampleType) -> Document {
    const SIDE: u32 = 1024;
    let mut doc = Document::new("size limit", photocraft_geom::Size::new(SIDE, SIDE), ColorMode::Rgb, depth);
    let mut layer = Layer::raster("Layer 1", doc.pixel_format());
    let rect = photocraft_geom::Rect::new(0, 0, SIDE as i32, SIDE as i32);
    let surface = layer.surface_mut().unwrap();
    if noise {
        let mut state = 0x2545_f491_u32;
        let data: Vec<f32> = (0..SIDE * SIDE * 4)
            .map(|i| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                if i % 4 == 3 { 1.0 } else { (state >> 24) as f32 / 255.0 }
            })
            .collect();
        surface.write_region(rect, &data);
    } else {
        surface.fill_rect(rect, &[0.2, 0.4, 0.6, 1.0]);
    }
    doc.layers.push(layer);
    doc
}

const SIZED_RAW_BYTES: u64 = 1024 * 1024 * (4 + 3);
/// Under the raw size, so only the encoded size can keep a document PSD.
const SIZED_LIMIT: u64 = 4 * 1024 * 1024;
const _: () = assert!(SIZED_RAW_BYTES > SIZED_LIMIT);

fn export_sized(doc: &Document, limit: u64) -> (PsdFile, Vec<String>) {
    document_to_psd_sized(doc, &PsdExportOptions::default(), 0, lightcraft_sysmem::profile().memory_budget(), limit)
}

/// A document whose raw pixels are over the PSD limit but whose encoded file fits is saved as PSD
/// (the raw-size estimate used to make it a PSB).
#[test]
fn a_file_that_fits_after_compression_stays_psd() {
    let doc = sized_document(false, SampleType::U8);
    let (file, warnings) = export_sized(&doc, SIZED_LIMIT);
    assert_eq!(file.written_version(), Version::Psd);
    assert!(warnings.iter().all(|w| !w.contains("PSB")), "{warnings:?}");
    let bytes = file.to_bytes().unwrap();
    assert!(bytes.len() as u64 + PSD_SAVE_HEADROOM <= SIZED_LIMIT, "{} bytes", bytes.len());
    let (back, _) = crate::psd_to_document(&PsdFile::from_bytes(&bytes).unwrap()).unwrap();
    assert_eq!(back.layers[0].surface().unwrap().pixel(700, 300), doc.layers[0].surface().unwrap().pixel(700, 300));
}

/// A document whose encoded file is over the limit becomes a PSB, byte for byte the one a forced
/// PSB save writes, and reads back. 8 bits keep the layers in the layer section, 16 bits in a
/// global `Lr16` block.
#[test]
fn a_file_over_the_limit_after_compression_is_psb() {
    for depth in [SampleType::U8, SampleType::U16] {
        let doc = sized_document(true, depth);
        let (file, warnings) = export_sized(&doc, SIZED_LIMIT);
        assert_eq!(file.written_version(), Version::Psb, "{depth:?}");
        assert!(warnings.iter().any(|w| w == "encoded size exceeds 2 GB; written as PSB"), "{warnings:?}");
        let bytes = file.to_bytes().unwrap();
        assert!(bytes.len() as u64 > SIZED_LIMIT);
        let forced = document_to_psd_with(&doc, &PsdExportOptions { force_psb: true, ..Default::default() }).0;
        assert!(bytes == forced.to_bytes().unwrap(), "{depth:?}: the promoted PSB differs from a PSB written directly");
        let (back, _) = crate::psd_to_document(&PsdFile::from_bytes(&bytes).unwrap()).unwrap();
        for (x, y) in [(0, 0), (1023, 0), (511, 777), (1023, 1023)] {
            assert_eq!(back.layers[0].surface().unwrap().pixel(x, y), doc.layers[0].surface().unwrap().pixel(x, y), "{depth:?} ({x}, {y})");
        }
    }
}

/// Promotion widens the RLE row-count tables of a native shape's record after its private `liED`
/// record was bound to them; the shape still reopens editable.
#[test]
fn a_promoted_psb_keeps_native_shapes_editable() {
    let mut doc = sized_document(true, SampleType::U8);
    let mut shape = photocraft_doc::ShapeLayer {
        path: photocraft_vector::shapes::rect(0., 0., 16., 16.),
        fill: Some(photocraft_doc::Fill::Solid(photocraft_doc::Color::BLACK)),
        ..Default::default()
    };
    shape.cache = Some(photocraft_vector::render_shape(&shape, doc.pixel_format(), doc.bounds()));
    let mut layer = Layer::new("shape", LayerContent::Shape(shape));
    layer.vector_mask = Some(photocraft_doc::VectorMask::new(photocraft_vector::shapes::rect(0., 0., 12., 12.)));
    doc.layers.push(layer);
    let (file, _) = export_sized(&doc, SIZED_LIMIT);
    assert_eq!(file.written_version(), Version::Psb);
    let back = crate::import("big.psd", &file.to_bytes().unwrap()).unwrap();
    assert!(back.warnings.iter().all(|w| !w.contains("stale native editable")), "{:?}", back.warnings);
    assert!(matches!(back.document.layers[1].content, LayerContent::Shape(_)), "editable shape lost");
}

/// The limit is the exact written length plus the save's headroom: one byte less is a PSB.
#[test]
fn the_size_limit_is_the_exact_encoded_length() {
    let doc = sized_document(false, SampleType::U8);
    let len = export_sized(&doc, u64::MAX).0.to_bytes().unwrap().len() as u64;
    assert_eq!(export_sized(&doc, len + PSD_SAVE_HEADROOM).0.written_version(), Version::Psd);
    assert_eq!(export_sized(&doc, len + PSD_SAVE_HEADROOM - 1).0.written_version(), Version::Psb);
    // The real limit: a small document stays PSD, a forced one is PSB.
    let small = document(1, 1);
    assert_eq!(document_to_psd(&small).written_version(), Version::Psd);
    assert_eq!(document_to_psd_with(&small, &PsdExportOptions { force_psb: true, ..Default::default() }).0.written_version(), Version::Psb);
    assert_eq!(psd_version(&document(30_001, 1), false), Version::Psb);
}

/// A Multichannel document follows the same rule.
#[test]
fn a_multichannel_file_over_the_limit_is_psb() {
    let mut doc = document(64, 64);
    doc.mode = ColorMode::Multichannel;
    doc.channels.push(photocraft_doc::AlphaChannel::new("Cyan", Surface::new(PixelFormat::GRAY8)));
    let (file, _) = export_sized(&doc, u64::MAX);
    assert_eq!(file.written_version(), Version::Psd);
    let len = file.to_bytes().unwrap().len() as u64;
    let (file, warnings) = export_sized(&doc, len + PSD_SAVE_HEADROOM - 1);
    assert_eq!(file.written_version(), Version::Psb);
    assert!(warnings.iter().any(|w| w.contains("written as PSB")), "{warnings:?}");
    let back = PsdFile::from_bytes(&file.to_bytes().unwrap()).unwrap();
    assert_eq!(back.header.version, Version::Psb);
    assert_eq!(back.decode_merged().unwrap(), PsdFile::from_bytes(&export_sized(&doc, u64::MAX).0.to_bytes().unwrap()).unwrap().decode_merged().unwrap());
}

#[test]
fn kept_psb_blocks_are_written_as_8bim_in_a_psd() {
    // Photoshop 27.11 refuses a PSD holding `8B64` blocks ("not compatible with this
    // version"); they came from re-saving a PSB as PSD with its global FMsk and cinf kept.
    let mut doc = document(4, 4);
    doc.metadata.psd_global_blocks =
        vec![(*b"8B64", *b"FMsk", std::sync::Arc::new(vec![0xff, 0xff, 0, 0, 0, 0, 0, 0, 0, 0, 0, 50])), (*b"8BIM", *b"Patt", std::sync::Arc::new(Vec::new()))];
    let signatures = |force_psb| {
        let opts = PsdExportOptions { force_psb, ..PsdExportOptions::default() };
        let bytes = document_to_psd_with(&doc, &opts).0.to_bytes().unwrap();
        let file = PsdFile::from_bytes(&bytes).unwrap();
        file.global_blocks.iter().map(|b| (b.signature, b.key)).collect::<Vec<_>>()
    };
    assert_eq!(signatures(false), vec![(*b"8BIM", *b"FMsk"), (*b"8BIM", *b"Patt")]);
    assert_eq!(signatures(true), vec![(*b"8B64", *b"FMsk"), (*b"8BIM", *b"Patt")], "a PSB keeps 8B64");
}

/// Photoshop opens a PSD's bottom layer as its Background only when that layer has no
/// transparency channel; with the channel written, re-exported files reopened with the
/// Background as an ordinary layer.
#[test]
fn a_background_is_written_without_a_transparency_channel() {
    use photocraft_doc::Color;
    let size = photocraft_geom::Size::new(8, 6);
    let mut doc = Document::with_background("bg", size, ColorMode::Rgb, SampleType::U8, Color::rgb(0.2, 0.4, 0.6));
    doc.layers.push(Layer::raster("Layer 1", doc.pixel_format()));
    let file = document_to_psd(&doc);
    let layers = &file.layer_info.as_ref().unwrap().layers;
    let ids = |i: usize| layers[i].channels.iter().map(|c| c.id).collect::<Vec<_>>();
    assert_eq!(ids(0), vec![0, 1, 2], "the Background has no -1 channel");
    assert!(layers[0].flags.transparency_protected());
    assert!(ids(1).contains(&-1), "other layers keep their transparency");
    // It comes back as the same locked, opaque Background.
    let back = crate::import("bg.psd", &file.to_bytes().unwrap()).unwrap().document;
    let bg = &back.layers[0];
    assert!(bg.locks.transparency && bg.locks.position, "{:?}", bg.locks);
    assert_eq!(bg.surface().unwrap().read_region(back.bounds()), doc.layers[0].surface().unwrap().read_region(doc.bounds()));
    // A bottom layer with transparency (or unlocked) is not a Background.
    let mut holey = doc.clone();
    holey.layers[0].surface_mut().unwrap().write_pixel(2, 2, &[0.0, 0.0, 0.0, 0.0]);
    assert!(document_to_psd(&holey).layer_info.unwrap().layers[0].channels.iter().any(|c| c.id == -1));
    let mut unlocked = doc.clone();
    unlocked.layers[0].locks.position = false;
    assert!(document_to_psd(&unlocked).layer_info.unwrap().layers[0].channels.iter().any(|c| c.id == -1));
}

/// A flat 1-bit Bitmap file (no layers) opens as its locked Background, as in Photoshop, and
/// is written back as one (no transparency channel).
#[test]
fn a_flat_bitmap_file_opens_and_saves_as_a_background() {
    let file = photocraft_psd::testgen::merged_only(Version::Psd, PsdMode::Bitmap, 1, photocraft_psd::Compression::Raw, 8, 4);
    let doc = crate::import("flat.psd", &file.to_bytes().unwrap()).unwrap().document;
    let bg = &doc.layers[0];
    assert!(bg.name == "Background" && bg.locks.transparency && bg.locks.position, "{:?}", bg.locks);
    let out = document_to_psd(&doc);
    assert!(out.layer_info.unwrap().layers[0].channels.iter().all(|c| c.id >= 0));
}

#[test]
fn group_divider_id_wraps_without_colliding_with_imported_layer_ids() {
    let mut doc = document(8, 8);
    let mut group = Layer::group("Imported group", vec![Layer::raster("Child", doc.pixel_format())]);
    group.psd_id = Some(u32::MAX);
    doc.layers.push(group);

    let file = document_to_psd(&doc);
    let ids: Vec<u32> = file.layers().iter().filter_map(|layer| layer.layer_id()).collect();
    let unique: std::collections::HashSet<u32> = ids.iter().copied().collect();
    assert_eq!(ids.len(), 3, "group, child and closing divider");
    assert_eq!(unique.len(), ids.len(), "no generated ID may collide");
    assert!(unique.contains(&u32::MAX), "preserve the imported group ID");
    assert!(unique.contains(&1), "reuse the first unused positive ID on wrap");

    let parsed = PsdFile::from_bytes(&file.to_bytes().unwrap()).unwrap();
    let reloaded_ids: std::collections::HashSet<u32> = parsed.layers().iter().filter_map(|layer| layer.layer_id()).collect();
    assert_eq!(unique, reloaded_ids);
}

/// A layered document with transparency in the merged image and an alpha channel: the name
/// and DisplayInfo resources hold one entry per extra channel, the merged transparency first
/// (one short, Photoshop 27.11 refused the file with "unexpected end-of-file"). The alpha
/// channel keeps its own name and options on the way back.
#[test]
fn alpha_names_count_the_merged_transparency() {
    let mut doc = document(8, 6);
    let mut layer = Layer::raster("Layer 1", doc.pixel_format());
    layer.surface_mut().unwrap().write_pixel(1, 1, &[1.0, 0.0, 0.0, 1.0]);
    doc.layers.push(layer);
    let mut a = photocraft_doc::AlphaChannel::new("Alpha 1", Surface::new(PixelFormat::GRAY8));
    a.opacity = 0.5;
    doc.channels.push(a);
    let file = document_to_psd(&doc);
    let header_extra = usize::from(file.header.channels) - 3;
    let resource = |id| file.resources.iter().find(|r| r.id == id).map(|r| r.data.clone()).unwrap();
    let pascal = resource(1006);
    let (mut count, mut i) = (0, 0);
    while i < pascal.len() {
        count += 1;
        i += 1 + usize::from(pascal[i]);
    }
    assert_eq!((header_extra, count), (2, 2), "transparency + Alpha 1");
    assert_eq!(resource(crate::channel_map::DISPLAY_INFO).len(), 4 + 2 * 13);
    let back = crate::import("a.psd", &file.to_bytes().unwrap()).unwrap().document;
    assert_eq!(back.channels.len(), 1);
    assert_eq!(back.channels[0].name, "Alpha 1");
    assert!((back.channels[0].opacity - 0.5).abs() < 1e-6);
}

/// A 16-bit file whose Lr16 block claims five layers but holds none opens flattened with a
/// warning, and a save with layers writes one layer block, not the kept bad one beside it.
#[test]
fn unreadable_lr16_warns_on_import_and_is_not_saved_twice() {
    let mut doc = Document::new("t", photocraft_geom::Size::new(4, 4), ColorMode::Rgb, SampleType::U16);
    doc.layers.push(Layer::raster("Layer 1", doc.pixel_format()));
    let mut file = document_to_psd(&doc);
    file.layer_info = None;
    file.layer_info_placement = LayerInfoPlacement::Section;
    file.global_blocks.insert(0, TaggedBlock::new(*b"Lr16", vec![0, 5, 0, 0]));
    let opened = crate::import("bad.psd", &file.to_bytes().unwrap()).unwrap();
    assert!(opened.warnings.iter().any(|w| w.contains("Lr16 block")), "{:?}", opened.warnings);
    let mut back = opened.document;
    back.layers.push(Layer::raster("Added", back.pixel_format()));
    let saved = PsdFile::from_bytes(&document_to_psd(&back).to_bytes().unwrap()).unwrap();
    assert!(matches!(saved.layer_info_placement, LayerInfoPlacement::GlobalBlock { key: k, .. } if k == *b"Lr16"));
    assert!(saved.global_block(b"Lr16").is_none(), "the bad block is not kept beside the new one");
}

/// Photoshop won't open a file whose `Lr32` comes before the `Mt32` marker it keeps for a
/// 32-bit document's merged transparency. The layer block follows a kept marker.
#[test]
fn layer_block_follows_a_kept_merged_transparency_marker() {
    for (depth, key, marker) in [(SampleType::F32, *b"Lr32", *b"Mt32"), (SampleType::U16, *b"Lr16", *b"Mt16"), (SampleType::F32, *b"Lr32", *b"Mtrn")] {
        let mut doc = Document::new("t", photocraft_geom::Size::new(8, 6), ColorMode::Rgb, depth);
        let mut s = Surface::new(doc.pixel_format());
        s.fill_rect(photocraft_geom::Rect::new(1, 1, 5, 4), &[0.5, 0.2, 0.9, 1.0]);
        doc.layers.push(Layer::new("Layer 1", LayerContent::Raster(s)));
        doc.metadata.psd_global_blocks = vec![(*b"8BIM", *b"Patt", std::sync::Arc::new(Vec::new())), (*b"8BIM", marker, std::sync::Arc::new(Vec::new()))];
        let saved = PsdFile::from_bytes(&document_to_psd(&doc).to_bytes().unwrap()).unwrap();
        let LayerInfoPlacement::GlobalBlock { index, key: written, .. } = saved.layer_info_placement else { panic!("{depth:?}: a global layer block") };
        assert_eq!(written, key);
        let at = saved.global_blocks.iter().position(|b| b.key == marker).expect("the marker is kept");
        assert!(at < index, "{depth:?}: {marker:?} at {at}, the layer block at {index}");
    }
    // Without a marker the layer block stays first.
    let mut doc = Document::new("t", photocraft_geom::Size::new(8, 6), ColorMode::Rgb, SampleType::F32);
    doc.layers.push(Layer::new("Layer 1", LayerContent::Raster(Surface::new(doc.pixel_format()))));
    doc.metadata.psd_global_blocks = vec![(*b"8BIM", *b"Patt", std::sync::Arc::new(Vec::new()))];
    let saved = PsdFile::from_bytes(&document_to_psd(&doc).to_bytes().unwrap()).unwrap();
    assert!(matches!(saved.layer_info_placement, LayerInfoPlacement::GlobalBlock { index: 0, .. }));
}

#[test]
fn an_opaque_save_drops_a_kept_merged_transparency_marker() {
    for (depth, marker) in [(SampleType::U8, *b"MTrn"), (SampleType::U8, *b"Mtrn"), (SampleType::U16, *b"Mt16"), (SampleType::F32, *b"Mt32")] {
        let case = format!("{depth:?} {}", String::from_utf8_lossy(&marker));
        let mut doc = Document::new("t", photocraft_geom::Size::new(8, 6), ColorMode::Rgb, depth);
        let mut surface = Surface::new(doc.pixel_format());
        surface.fill_rect(photocraft_geom::Rect::new(0, 0, 8, 6), &[0.5, 0.2, 0.9, 1.0]);
        doc.layers.push(Layer::new("Layer 1", LayerContent::Raster(surface)));
        doc.channels.push(photocraft_doc::AlphaChannel::new("Alpha 1", Surface::new(PixelFormat::GRAY8)));
        doc.metadata.psd_global_blocks = vec![(*b"8BIM", marker, std::sync::Arc::new(Vec::new()))];

        let file = document_to_psd(&doc);
        assert!(!file.global_blocks.iter().any(|block| matches!(&block.key, b"MTrn" | b"Mtrn" | b"Mt16" | b"Mt32")), "{case}");
        assert!(!file.merged_has_alpha(), "{case}");
        let back = crate::import("a.psd", &file.to_bytes().unwrap()).unwrap().document;
        let names: Vec<&str> = back.channels.iter().map(|channel| channel.name.as_str()).collect();
        assert_eq!(names, ["Alpha 1"], "{case}");
    }
}

/// A temporary file holding `bytes`.
fn temp_file(name: &str, bytes: &[u8]) -> String {
    let path = std::env::temp_dir().join(format!("pc-io-linked-{}-{name}", std::process::id()));
    std::fs::write(&path, bytes).unwrap();
    path.to_string_lossy().into_owned()
}

/// An image Local Image can open: a file that embeds it carries these exact bytes, while pixels
/// written for a layer don't.
fn png() -> Vec<u8> {
    let image = photocraft_codecs::Image::from_u8(8, 8, photocraft_codecs::ChannelLayout::Rgb, (0..192u8).collect()).unwrap();
    photocraft_codecs::encode(&image, photocraft_codecs::Format::Png, &Default::default()).unwrap()
}

/// A red smart object over an 8x8 RGB canvas, with `source`.
fn smart_layer(source: photocraft_doc::SmartSource) -> Layer {
    let fmt = document(8, 8).pixel_format();
    let mut cache = Surface::new(fmt);
    cache.fill_rect(photocraft_geom::Rect::new(0, 0, 8, 8), &[1.0, 0.0, 0.0, 1.0]);
    Layer::new("smart", LayerContent::Smart(photocraft_doc::SmartObject::new(source, photocraft_geom::Affine::IDENTITY, Some(cache))))
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

#[test]
fn an_export_that_reads_no_linked_files_writes_linked_smart_objects_as_pixels() {
    let png = png();
    let path = temp_file("pixels.png", &png);
    let mut doc = document(8, 8);
    doc.layers.push(smart_layer(photocraft_doc::SmartSource::Linked { path: path.clone() }));
    for ext in ["psd", "psb", "tif"] {
        let trusted = crate::export(&doc, ext, &crate::ExportOptions { tiff_layers: true, ..Default::default() }).unwrap();
        assert!(contains(&trusted.bytes, &png), "{ext}: a trusted save embeds the linked file");
        let opts = crate::ExportOptions { tiff_layers: true, read_linked_files: false, ..Default::default() };
        let r = crate::export(&doc, ext, &opts).unwrap();
        assert!(!contains(&r.bytes, &png), "{ext}: the linked file is not embedded");
        assert!(r.warnings.iter().any(|w| w.contains("smart object written as pixels")), "{ext}: {:?}", r.warnings);
        let back = crate::import(&format!("back.{ext}"), &r.bytes).unwrap().document;
        let layer = back.layers.iter().find(|l| l.name == "smart").unwrap();
        assert!(matches!(layer.content, LayerContent::Raster(_)), "{ext}: the layer keeps its pixels");
        assert_eq!(layer.surface().unwrap().rgba(3, 3), [1.0, 0.0, 0.0, 1.0], "{ext}");
    }
    std::fs::remove_file(path).unwrap();
}

/// A link that names a device or kernel file is never read: PSD export reads linked files through
/// the bounded reader every open uses (a link to `/dev/zero` would otherwise read until memory
/// runs out).
#[cfg(target_os = "linux")]
#[test]
fn links_to_device_and_kernel_files_are_not_read() {
    for path in ["/proc/self/status", "/dev/null"] {
        let mut doc = document(8, 8);
        doc.layers.push(smart_layer(photocraft_doc::SmartSource::Linked { path: path.into() }));
        let (file, warnings) = document_to_psd_with(&doc, &PsdExportOptions::default());
        assert!(warnings.iter().any(|w| w.contains("smart object written as pixels") && w.contains("can't be read")), "{path}: {warnings:?}");
        assert!(!file.global_blocks.iter().any(|b| &b.key == b"lnk2"), "{path}: nothing is embedded");
    }
}

/// A link to a file Local Image can't open (a text or settings file) is never embedded: a saved
/// PSD would otherwise carry bytes no reader can show as the layer's contents. The layer is
/// written as pixels.
#[test]
fn links_to_files_that_are_not_images_are_never_embedded() {
    const TEXT: &[u8] = b"plain text, not an image\nlocal-image-text-marker\n";
    let path = temp_file("readme", TEXT);
    let mut doc = document(8, 8);
    doc.layers.push(smart_layer(photocraft_doc::SmartSource::Linked { path: path.clone() }));
    for ext in ["psd", "psb", "tif"] {
        let r = crate::export(&doc, ext, &crate::ExportOptions { tiff_layers: true, ..Default::default() }).unwrap();
        assert!(!contains(&r.bytes, TEXT), "{ext}: the text file is not embedded");
        assert!(r.warnings.iter().any(|w| w.contains("smart object written as pixels") && w.contains("not an image")), "{ext}: {:?}", r.warnings);
        assert!(!r.warnings.iter().any(|w| w.contains("was embedded")), "{ext}: {:?}", r.warnings);
    }
    std::fs::remove_file(path).unwrap();
}

/// A linked and an embedded copy of the same bytes meet in the export's conversion cache: each
/// keeps its own rule, whichever is written first.
#[test]
fn a_linked_and_an_embedded_copy_of_the_same_bytes_keep_their_own_rule() {
    const TEXT: &[u8] = b"plain text, not an image\nlocal-image-shared-marker\n";
    let path = temp_file("shared", TEXT);
    let linked = smart_layer(photocraft_doc::SmartSource::Linked { path: path.clone() });
    let embedded = smart_layer(photocraft_doc::SmartSource::Embedded { file_name: "readme".into(), bytes: std::sync::Arc::new(TEXT.to_vec()) });
    for layers in [vec![linked.clone(), embedded.clone()], vec![embedded, linked]] {
        let mut doc = document(8, 8);
        doc.layers = layers;
        for ext in ["psd", "psb", "tif"] {
            let r = crate::export(&doc, ext, &crate::ExportOptions { tiff_layers: true, ..Default::default() }).unwrap();
            let copies = r.bytes.windows(TEXT.len()).filter(|w| *w == TEXT).count();
            assert_eq!(copies, 1, "{ext}: only the embedded copy is kept: {:?}", r.warnings);
            assert!(r.warnings.iter().any(|w| w.contains("smart object written as pixels")), "{ext}: {:?}", r.warnings);
        }
    }
    std::fs::remove_file(path).unwrap();
}

#[test]
fn only_sparse_boxes_past_the_canvas_and_the_memory_budget_are_refused() {
    const GIB: u64 = 1 << 30;
    let tile = 256 * 256 * 8;
    let canvas = 8 * 8 * 8;
    assert!(gather_refused(u64::MAX, 2 * tile, 256 * GIB, canvas));
    assert!(gather_refused(400 * GIB, 2 * tile, 64 * GIB, canvas));
    let pano = 40_000u64 * 12_000 * 8;
    let pano_tiles = 40_000u64.div_ceil(256) * 12_000u64.div_ceil(256) * tile;
    assert!(!gather_refused(pano, pano_tiles, 64 * GIB, pano));
    assert!(!gather_refused(pano, pano_tiles, GIB, pano));
    assert!(!gather_refused(pano, 10 * tile, GIB, pano), "a sparse box no larger than the canvas keeps its pixels");
    assert!(!gather_refused(60_000_000 * 8, 10 * tile, 32 * GIB, canvas));
}

/// Two pixels four billion pixels apart span a box no computer can gather: that layer is
/// saved without its pixels, a mask like it is saved empty, and both say so; the rest is written.
#[test]
fn layers_and_masks_with_pixels_far_apart_are_saved_without_them() {
    let mut doc = document(8, 8);
    let fmt = doc.pixel_format();
    let far = [(-2_000_000_000, -2_000_000_000), (2_000_000_000, 2_000_000_000)];
    let mut stray = Layer::raster("stray", fmt);
    for (x, y) in far {
        stray.surface_mut().unwrap().write_region(photocraft_geom::Rect::new(x, y, x + 1, y + 1), &[1.0, 0.0, 0.0, 1.0]);
    }
    let mut masked = Layer::raster("masked", fmt);
    masked.surface_mut().unwrap().fill_rect(doc.bounds(), &[0.0, 0.0, 1.0, 1.0]);
    let mut mask = LayerMask::hide_all();
    for (x, y) in far {
        mask.surface.write_region(photocraft_geom::Rect::new(x, y, x + 1, y + 1), &[1.0]);
    }
    masked.mask = Some(mask);
    doc.layers.push(stray);
    doc.layers.push(masked);
    let (file, warnings) = document_to_psd_with(&doc, &PsdExportOptions::default());
    let records = file.layers();
    assert_eq!(records[0].rect, PsdRect::default(), "the stray layer has no pixels");
    assert!(warnings.iter().any(|w| w.starts_with("layer \"stray\": its pixels are scattered")), "{warnings:?}");
    assert_eq!((records[1].rect.right, records[1].rect.bottom), (8, 8), "the masked layer keeps its pixels");
    let MaskData::Mask(m) = &records[1].mask else { panic!("the masked layer keeps a mask") };
    assert_eq!((m.rect, m.default_color), (PsdRect::default(), 0), "an empty hide-all mask");
    assert!(warnings.iter().any(|w| w.starts_with("layer \"masked\": its mask's painted pixels are scattered")), "{warnings:?}");
}

/// Dense 16-bit pixels past the canvas are written in full.
#[test]
fn dense_16_bit_layers_are_written_past_the_canvas() {
    let mut doc = Document::new("dense", photocraft_geom::Size::new(256, 256), ColorMode::Rgb, SampleType::U16);
    let fmt = doc.pixel_format();
    let mut layer = Layer::raster("pano", fmt);
    let r = photocraft_geom::Rect::new(-300, -100, 11_700, 11_900);
    // Byte-repeated samples keep the encoded fixture small while gathering every pixel.
    layer.surface_mut().unwrap().fill_rect(r, &[64.0 / 255.0, 128.0 / 255.0, 192.0 / 255.0, 1.0]);
    doc.layers.push(layer);
    let (file, warnings) = document_to_psd_with(&doc, &PsdExportOptions::default());
    let bytes = file.to_bytes().unwrap();
    let file = PsdFile::from_bytes(&bytes).unwrap();
    let record = &file.layers()[0];
    assert_eq!(record.rect, to_psd_rect(r), "{warnings:?}");
    let red = record.channels.iter().find(|c| c.id == 0).unwrap().decode(12_000, 12_000, 16, file.header.version).unwrap();
    assert_eq!(red.len(), 12_000 * 12_000 * 2);
    assert!(red.as_chunks::<2>().0.iter().all(|v| u16::from_be_bytes(*v).abs_diff(0x4040) <= 1), "the original 16-bit red samples");
}

#[test]
fn sparse_16_bit_layer_within_canvas_keeps_pixels_past_the_memory_budget() {
    let mut doc = Document::new("sparse", photocraft_geom::Size::new(1536, 1536), ColorMode::Rgb, SampleType::U16);
    let mut layer = Layer::raster("retouch", doc.pixel_format());
    let points = [(0, 0), (1535, 1535)];
    for (x, y) in points {
        layer.surface_mut().unwrap().write_pixel(x, y, &[1.0, 0.0, 0.0, 1.0]);
    }
    doc.layers.push(layer);
    let budget = 1 << 20;
    assert!(doc.size.area() * 8 > budget / 2);
    for force_psb in [false, true] {
        let opts = PsdExportOptions { force_psb, ..Default::default() };
        let (file, warnings) = document_to_psd_nested(&doc, &opts, 0, budget);
        assert!(!warnings.iter().any(|w| w.contains("saved without its pixels")), "{warnings:?}");
        assert_eq!(file.layers()[0].rect, to_psd_rect(doc.bounds()));
        let bytes = file.to_bytes().unwrap();
        let restored = crate::import("retouch.psd", &bytes).unwrap().document;
        let surface = restored.layers[0].surface().unwrap();
        for (x, y) in points {
            assert_eq!(surface.rgba(x, y), [1.0, 0.0, 0.0, 1.0]);
        }
        assert_eq!(surface.rgba(768, 768), [0.0; 4]);
    }
}

#[test]
fn shape_cache_block_and_record_share_masked_pixels() {
    let mut doc = Document::new("cache reuse", photocraft_geom::Size::new(32, 32), ColorMode::Rgb, SampleType::U8);
    let mut shape = photocraft_doc::ShapeLayer {
        path: photocraft_vector::shapes::rect(0., 0., 16., 16.),
        fill: Some(photocraft_doc::Fill::Solid(photocraft_doc::Color::BLACK)),
        ..Default::default()
    };
    shape.cache = Some(photocraft_vector::render_shape(&shape, doc.pixel_format(), doc.bounds()));
    let mut layer = Layer::new("shape", LayerContent::Shape(shape));
    layer.vector.appearance = Some(photocraft_doc::vector_design::appearance::Appearance {
        items: vec![photocraft_doc::vector_design::appearance::AppearanceItem::Fill(photocraft_doc::vector_design::appearance::FillItem::new(
            photocraft_doc::Fill::Solid(photocraft_doc::Color::BLACK),
        ))],
    });
    layer.vector_mask = Some(photocraft_doc::VectorMask::new(photocraft_vector::shapes::rect(0., 0., 8., 16.)));
    let cache = fallback::bounded_cache(&layer, doc.bounds()).unwrap();
    let block = fallback::cache_block(&cache, fallback::CacheKind::Shape, false, photocraft_compose::paint_bounds(&layer));
    doc.layers.push(layer);
    let psd = document_to_psd(&doc);
    let record = &psd.layer_info.as_ref().unwrap().layers[0];
    assert_eq!(record.blocks.iter().find(|b| b.key == fallback::CACHE_KEY).unwrap().data, block);
    // A masked shape stays a clipped raster fallback: PSD's single
    // vector-mask slot cannot hold both geometries.
    assert!(!record.blocks.iter().any(|b| fallback::proxy_key(&b.key)), "masked shape must remain a clipped raster fallback");
    assert_eq!(record.rect.width(), 8);
    assert_eq!(record.rect.height(), 16);
    let alpha = record.channels.iter().find(|c| c.id == -1).unwrap().decode(8, 16, 8, Version::Psd).unwrap();
    assert!(alpha.iter().all(|a| *a == 255));
}

/// A writer for `doc` with nothing written yet, for testing its channel encoding on its own.
fn writer(doc: &Document) -> Ex {
    Ex {
        fmt: doc.pixel_format(),
        dpi: 72.0,
        read_linked_files: false,
        text_styles: Default::default(),
        mask_fmt: PixelFormat::GRAY8,
        cc: 3,
        cmyk: false,
        version: Version::Psd,
        next_id: 0,
        used_ids: Default::default(),
        layer_ids: Default::default(),
        canvas: doc.bounds(),
        memory_budget: u64::MAX,
        records: Vec::new(),
        warnings: Vec::new(),
        generation_remaining: 0,
        guides: Default::default(),
        comps: None,
        smart: SmartOut::new(doc, MAX_NESTING),
        patterns: Vec::new(),
        background: None,
    }
}

/// A channel that can't be encoded, even raw, is an error, not a raw plane of the wrong size
/// that the reader rejects (the layer would reopen empty without a warning). A zero-sized
/// channel and a channel of the right size still encode.
#[test]
fn a_channel_that_cannot_be_encoded_is_an_error_not_a_wrong_raw_plane() {
    let ex = writer(&document(4, 4));
    assert!(ex.encode(0, &[1, 2, 3], 10, 10).is_err(), "3 bytes are not a 10×10 plane");
    let whole = ex.encode(0, &[7; 16], 4, 4).unwrap();
    assert_eq!(whole.decode(4, 4, 8, Version::Psd).unwrap(), vec![7u8; 16]);
    assert_eq!(ex.empty_channels().len(), 4, "transparency and three colours, each empty");
}

/// A value PSD stores as a byte survives the extremes. A broken opacity counts as full, since
/// `as u8` turns NaN into 0, which would save the layer invisible.
#[test]
fn a_byte_value_holds_at_its_extremes() {
    assert_eq!((q255(0.0), q255(0.5), q255(1.0)), (0, 128, 255));
    assert_eq!(q255(f32::NAN), 255, "not a number is full, never invisible");
    assert_eq!((q255(f32::INFINITY), q255(f32::NEG_INFINITY)), (255, 0));
    assert_eq!((q255(-1.0), q255(2.0)), (0, 255), "out of range clamps");
}
