//! Flat raster formats via `photocraft-codecs`.

use std::convert::Infallible;
use std::sync::Arc;

use photocraft_codecs::{self as codecs, ChannelLayout, CodecError, Format, Image, SampleType as CSample};
use photocraft_color::{BlendMode, ColorMode, PixelFormat, SampleType};
use photocraft_compose::RenderBandsError;
use photocraft_doc::{Document, Layer, LayerContent};
use photocraft_geom::{Rect, Size, TILE_SIZE};
use photocraft_raster::{AllocationError, Surface};

use crate::{ExportOptions, ExportResult, ImportResult, IoError, XmpEmbed};

/// Bytes per band when converting or exporting a band of rows at a time.
const BAND_BYTES: usize = 32 << 20;

/// Decoded size from which a PNG is read straight into the tiles: below it the whole-image path
/// is faster, and the memory the stream saves is small.
const STREAM_MIN_BYTES: u64 = 32 << 20;

/// Decodes a flat image into a single-layer document; a TIFF with Photoshop layer data opens
/// layered (see [`crate::tiff_layers`]).
pub fn import_flat(name: &str, bytes: &[u8]) -> Result<ImportResult, IoError> {
    if codecs::detect(bytes) == Some(Format::Tiff) {
        return import_tiff_page(name, bytes, None);
    }
    if codecs::detect(bytes) == Some(Format::Png)
        && let Some(r) = import_png_streamed(name, bytes, STREAM_MIN_BYTES)?
    {
        return Ok(r);
    }
    let img = codecs::decode_with(bytes, &codecs::DecodeOptions { limits: codecs::Limits::desktop_photo(), ..Default::default() })?;
    let mut r = image_to_document(name, &img)?;
    // OpenEXR and Radiance HDR hold linear, scene-referred values (Rec. 709 primaries unless
    // stated otherwise): tag them linear sRGB so they display and convert correctly.
    let d = &mut r.document;
    if d.icc_profile.is_none() && d.mode == ColorMode::Rgb && matches!(codecs::detect(bytes), Some(Format::OpenExr | Format::Hdr)) {
        d.icc_profile = Some(photocraft_cms::Builtin::LinearSrgb.profile().to_bytes());
    }
    Ok(r)
}

/// Opens one page of a TIFF or BigTIFF file: `None` is the page Photoshop opens (the first
/// full-resolution one), `Some(i)` an index into [`codecs::tiff_info`]'s pages (every IFD and
/// SubIFD). A page with Photoshop layer data opens layered. Any other page is decoded a group of
/// rows at a time straight into the layer's tiles, so it opens up to Photoshop's 300,000 px a
/// side without a second full-size copy.
pub fn import_tiff_page(name: &str, bytes: &[u8], page: Option<usize>) -> Result<ImportResult, IoError> {
    let bands = codecs::TiffBands::open(bytes, page, &codecs::Limits::banded())?;
    if bands.meta.photoshop_layers.as_deref().is_some_and(|l| !l.is_empty()) {
        return import_layered_tiff(name, bytes, page);
    }
    tiff_to_document(name, bands.upright())
}

/// A layered TIFF, decoded whole: its layers are built from the composite. It opens up to the same
/// sides as a flat one while the decoded image fits `Limits::max_alloc`.
fn import_layered_tiff(name: &str, bytes: &[u8], page: Option<usize>) -> Result<ImportResult, IoError> {
    // The orientation is ignored: rotating the composite but not the layers would misalign
    // them, so a layered TIFF keeps its stored orientation.
    let keep = codecs::DecodeOptions { keep_orientation: true, limits: codecs::Limits::banded() };
    let (img, orientation) = match page {
        None => (codecs::decode_with(bytes, &keep)?, codecs::tiff_orientation(bytes)),
        Some(p) => (codecs::decode_tiff_page(bytes, p, &keep)?, codecs::tiff_page_orientation(bytes, p)),
    };
    let mut r = crate::tiff_layers::import_layered(name, &img, img.meta.photoshop_layers.as_deref().unwrap_or_default())?;
    if orientation != 1 {
        r.warnings.push("the TIFF's orientation tag was ignored so the layers stay aligned with the image".to_string());
    }
    // Saved selections are extra samples of the composite, which the layer data doesn't repeat.
    let extra = img.warnings.iter().find(|w| matches!(w, codecs::DecodeWarning::ExtraChannels { .. })).map(ToString::to_string);
    if let Some(w) = extra
        && !r.warnings.contains(&w)
    {
        r.warnings.push(w);
    }
    Ok(r)
}

/// A flat TIFF page as a single-layer document, decoded a group of rows at a time into the
/// layer's tiles: only one group exists beside the document.
fn tiff_to_document(name: &str, mut bands: codecs::TiffBands<'_>) -> Result<ImportResult, IoError> {
    let f = document_format(bands.layout(), bands.sample_type());
    let mut s = Surface::new(PixelFormat::new(f.mode, f.depth, true));
    bands.decode(|x, y, group| write_converted(&mut s, (x, y), group.data(), group.dimensions(), (group.layout(), group.sample_type()), &f))?;
    s.prune();
    let mut warnings: Vec<String> = bands.warnings.iter().map(ToString::to_string).collect();
    warnings.extend(f.warning.clone());
    let profile = bands.icc.take().map(Arc::new);
    Ok(single_layer_document(name, bands.dimensions(), &f, s, profile, &bands.meta, warnings))
}

/// How a decoded image's pixels are kept in a document.
struct DocumentFormat {
    mode: ColorMode,
    depth: SampleType,
    /// The layer's layout (always with alpha) and sample type, as the codec names them.
    layout: ChannelLayout,
    sample: CSample,
    /// The decoded image has alpha.
    alpha: bool,
    /// What the conversion loses.
    warning: Option<String>,
}

fn document_format(layout: ChannelLayout, sample: CSample) -> DocumentFormat {
    let alpha = layout.has_alpha();
    let (mode, layout) = match layout {
        ChannelLayout::Gray | ChannelLayout::GrayA => (ColorMode::Grayscale, ChannelLayout::GrayA),
        ChannelLayout::Rgb | ChannelLayout::Rgba => (ColorMode::Rgb, ChannelLayout::Rgba),
        ChannelLayout::Cmyk | ChannelLayout::CmykA => (ColorMode::Cmyk, ChannelLayout::CmykA),
        ChannelLayout::Lab | ChannelLayout::LabA => (ColorMode::Lab, ChannelLayout::LabA),
    };
    let (depth, sample, warning) = match sample {
        CSample::U8 => (SampleType::U8, CSample::U8, None),
        CSample::U16 => (SampleType::U16, CSample::U16, None),
        CSample::F16 => (SampleType::F32, CSample::F32, Some("16-bit float samples are stored as 32-bit float".to_string())),
        CSample::F32 => (SampleType::F32, CSample::F32, None),
    };
    DocumentFormat { mode, depth, layout, sample, alpha, warning }
}

/// Writes decoded pixels (`data`, `w` x `h` of `from`) into `s` with their top-left pixel at
/// `(x, y)`, in the document's layout and sample type. A conversion goes straight from the
/// decoded rows into each tile, the tiles on all cores: no converted copy of the image or of a
/// band of it is made.
fn write_converted(
    s: &mut Surface,
    (x, y): (u32, u32),
    data: &[u8],
    (w, h): (u32, u32),
    from: (ChannelLayout, CSample),
    f: &DocumentFormat,
) -> Result<(), IoError> {
    let (x, y) = (x as i32, y as i32);
    let r = Rect::new(x, y, x + w as i32, y + h as i32);
    let out_of_memory = |e: AllocationError| IoError::Unsupported(format!("not enough memory to open this image: {e}"));
    let to = (f.layout, f.sample);
    if from == to {
        return s.try_write_interleaved(r, data).map_err(out_of_memory);
    }
    let (src_px, dst_px) = (from.0.channels() * from.1.bytes(), s.format().bytes_per_pixel());
    let mut tiles = s.try_take_tiles(r).map_err(out_of_memory)?;
    let written = {
        use rayon::prelude::*;
        tiles.par_iter_mut().try_for_each(|(tc, tile)| -> Result<(), IoError> {
            if Arc::get_mut(tile).is_none() {
                *tile = Arc::new(tile.try_clone().map_err(out_of_memory)?);
            }
            let t = Arc::get_mut(tile).ok_or_else(|| out_of_memory(AllocationError::SizeOverflow))?;
            let tr = tc.rect().intersect(&r);
            let n = tr.width() as usize;
            for row_y in tr.y0..tr.y1 {
                let at = ((row_y - r.y0) as usize * w as usize + (tr.x0 - r.x0) as usize) * src_px;
                let px = codecs::convert_samples(data.get(at..at + n * src_px).unwrap_or_default(), n as u32, 1, from, to)?;
                let to_at = ((row_y - tc.ty * TILE_SIZE) as usize * TILE_SIZE as usize + (tr.x0 - tc.tx * TILE_SIZE) as usize) * dst_px;
                let dst =
                    t.bytes_mut().get_mut(to_at..to_at + px.len()).ok_or_else(|| CodecError::InvalidImage("converted row does not fit its tile".into()))?;
                dst.copy_from_slice(&px);
            }
            Ok(())
        })
    };
    s.put_tiles(tiles);
    written
}

/// A decoded flat image as a single-layer document.
pub(crate) fn image_to_document(name: &str, img: &Image) -> Result<ImportResult, IoError> {
    // What the decoder noticed (frames or pages left out, data ending early) comes first.
    let mut warnings: Vec<String> = img.warnings.iter().map(ToString::to_string).collect();
    let f = document_format(img.layout(), img.sample_type());
    warnings.extend(f.warning.clone());
    let mut s = Surface::new(PixelFormat::new(f.mode, f.depth, true));
    write_converted(&mut s, (0, 0), img.data(), img.dimensions(), (img.layout(), img.sample_type()), &f)?;
    s.prune();
    Ok(single_layer_document(name, img.dimensions(), &f, s, decoded_profile(img), &img.meta, warnings))
}

/// A PNG opened straight into the tiles of its layer, a group of tile rows at a time, so the
/// whole decoded image never exists beside them. `None` when it can't be or isn't worth it:
/// under `min_bytes` decoded, interlaced, animated or turned by its EXIF orientation; the caller
/// then decodes the whole image. Errors, limits and metadata are the whole-image decoder's.
fn import_png_streamed(name: &str, bytes: &[u8], min_bytes: u64) -> Result<Option<ImportResult>, IoError> {
    let header = std::cell::Cell::new(None::<codecs::PngHeader>);
    let mut stream: Option<(Surface, DocumentFormat)> = None;
    let extras = {
        let mut begin = |h: &codecs::PngHeader| -> Result<bool, IoError> {
            let decoded = u64::from(h.width).saturating_mul(u64::from(h.height)).saturating_mul((h.layout.channels() * h.sample.bytes()) as u64);
            header.set(Some(*h));
            Ok(decoded >= min_bytes)
        };
        let mut rows = |y0: u32, data: &[u8]| -> Result<(), IoError> {
            let h = header.get().ok_or_else(|| IoError::Unsupported("PNG rows came before their header".into()))?;
            let (s, f) = stream.get_or_insert_with(|| {
                let f = document_format(h.layout, h.sample);
                (Surface::new(PixelFormat::new(f.mode, f.depth, true)), f)
            });
            let row = (h.width as usize).saturating_mul(h.layout.channels() * h.sample.bytes()).max(1);
            write_converted(s, (0, y0), data, (h.width, (data.len() / row) as u32), (h.layout, h.sample), f)
        };
        let opts = codecs::DecodeOptions { limits: codecs::Limits::desktop_photo(), ..Default::default() };
        codecs::decode_png_rows::<IoError>(bytes, &opts, TILE_SIZE as u32, &mut begin, &mut rows)?
    };
    // An orientation in an `eXIf` after the image data: the whole-image path turns it upright.
    let (Some(x), Some(h), Some((mut s, f))) = (extras.filter(|x| x.orientation == 1), header.get(), stream) else { return Ok(None) };
    s.prune();
    let mut warnings: Vec<String> = x.warnings.iter().map(ToString::to_string).collect();
    warnings.extend(f.warning.clone());
    let profile = container_profile(x.icc.as_deref(), x.color_hint.as_ref(), h.layout.is_gray());
    Ok(Some(single_layer_document(name, (h.width, h.height), &f, s, profile, &x.meta, warnings)))
}

/// The document of one layer holding `s`, with the image's profile and metadata.
fn single_layer_document(
    name: &str,
    (w, h): (u32, u32),
    f: &DocumentFormat,
    s: Surface,
    profile: Option<Arc<Vec<u8>>>,
    meta: &codecs::Metadata,
    mut warnings: Vec<String>,
) -> ImportResult {
    let mut doc = Document::new(name, Size::new(w, h), f.mode, f.depth);
    let mut bg = Layer::new("Background", LayerContent::Raster(s));
    if !f.alpha {
        bg.locks.transparency = true;
        bg.locks.position = true;
    }
    doc.layers.push(bg);
    doc.icc_profile = profile;
    doc.metadata.exif = meta.exif.clone().map(Arc::new);
    doc.metadata.xmp = meta.xmp.clone();
    if let Some((x, _)) = meta.dpi {
        doc.resolution_dpi = x;
    }
    if !meta.text.is_empty() {
        warnings.push(format!("{} text metadata entries are not kept in the document", meta.text.len()));
    }
    ImportResult { document: doc, warnings }
}

/// Container colour hints must accompany their device samples into a document too.
/// Keep the embedded profile verbatim; only synthesize one when the container has no ICC.
fn decoded_profile(img: &Image) -> Option<Arc<Vec<u8>>> {
    container_profile(img.icc.as_deref(), img.color_hint.as_ref(), img.layout().is_gray())
}

/// [`decoded_profile`] of a gray (`gray`) or colour image's profile and colour hint.
fn container_profile(icc: Option<&[u8]>, hint: Option<&codecs::ColorHint>, gray: bool) -> Option<Arc<Vec<u8>>> {
    if let Some(icc) = icc {
        return Some(Arc::new(icc.to_vec()));
    }
    let hint = hint?;
    let mut profile = if gray { photocraft_cms::Builtin::SGray.profile().clone() } else { photocraft_cms::Builtin::Srgb.profile().clone() };
    if gray {
        profile.gray_trc = Some(photocraft_cms::from_li_curve(&hint.trc[1].to_curve()));
    } else {
        profile.matrix = Some(hint.to_xyz_d50.0);
        profile.trc = Some(hint.trc.each_ref().map(|t| photocraft_cms::from_li_curve(&t.to_curve())));
    }
    profile.chad = None;
    profile.description = "Image container colour encoding".into();
    Some(profile.with_encoded_bytes().to_bytes())
}

#[cfg(test)]
mod container_profile_tests {
    use super::*;
    #[test]
    fn decoded_documents_keep_the_container_encoding_and_an_embedded_icc() {
        let mut img = Image::from_f32(1, 1, ChannelLayout::Rgb, &[0.18, 0.4, 1.2]).unwrap();
        img.color_hint = Some(codecs::ColorHint::linear_rec2020());
        let result = image_to_document("JXL", &img).unwrap();
        let bytes = result.document.icc_profile.as_ref().unwrap();
        let profile = photocraft_cms::Profile::parse(bytes).unwrap();
        assert!(profile.trc.as_ref().unwrap().iter().all(|t| matches!(t, photocraft_cms::Curve::Identity)));
        assert!(profile.matrix.unwrap()[0][0] > 0.6, "Rec.2020, not sRGB primaries");
        img.icc = Some(vec![1, 2, 3]);
        assert_eq!(decoded_profile(&img).unwrap().as_slice(), &[1, 2, 3]);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod desktop_photo_tests {
    use super::*;

    #[test]
    fn desktop_photo_import_preserves_full_resolution_above_generic_limit() {
        let bytes = li_testkit::constant_gray_jpeg(8_000, 6_000);
        assert!(bytes.len() < 200_000);
        assert!(matches!(codecs::decode(&bytes), Err(codecs::CodecError::LimitExceeded(_))));
        let imported = crate::import("synthetic-48mp.jpg", &bytes).unwrap();
        assert_eq!(imported.document.size, Size::new(8_000, 6_000));
        assert_eq!(imported.document.mode, ColorMode::Grayscale);
        assert_eq!(imported.document.depth, SampleType::U8);
        assert_eq!(imported.document.layers.len(), 1);
        let surface = imported.document.layers[0].surface().unwrap();
        for (x, y) in [(0, 0), (4_000, 3_000), (7_999, 5_999)] {
            assert_eq!(surface.pixel(x, y), [128.0 / 255.0, 1.0]);
        }
    }

    #[test]
    fn desktop_photo_import_rejects_over_budget_header_before_pixels() {
        let mut bytes = li_testkit::constant_gray_jpeg(16_384, 8_193);
        let scan = bytes.windows(2).position(|pair| pair == [0xff, 0xda]).unwrap();
        bytes.truncate(scan + 11); // SOS header plus one byte: far too little image data.
        bytes.extend([0xff, 0xd9]);
        let error = crate::import("over-budget.jpg", &bytes).unwrap_err();
        assert!(matches!(error, IoError::Codec(codecs::CodecError::LimitExceeded(_))), "{error}");
        assert!(error.to_string().contains("pixels exceed max"), "the declared pixel ceiling must fire before decoding: {error}");
    }

    /// Large prints with layers are bounded by the decoded bytes, not by the desktop pixel ceiling.
    #[cfg(target_pointer_width = "64")]
    #[test]
    fn layered_tiff_is_bounded_by_bytes_not_by_the_desktop_pixel_ceiling() {
        // The directory of a 60,000 x 40,000 8-bit gray TIFF in two LZW strips, with layer data.
        // Every value fits its entry: (tag, type, count, value).
        let entries: [(u16, u16, u32, [u16; 2]); 10] = [
            (256, 3, 1, [60_000, 0]),
            (257, 3, 1, [40_000, 0]),
            (258, 3, 1, [8, 0]),
            (259, 3, 1, [5, 0]),
            (262, 3, 1, [1, 0]),
            (273, 3, 2, [8, 8]),
            (277, 3, 1, [1, 0]),
            (278, 3, 1, [20_000, 0]),
            (279, 3, 2, [1, 1]),
            (37724, 7, 4, [1, 1]),
        ];
        let mut bytes = b"II*\0\x08\0\0\0".to_vec();
        bytes.extend((entries.len() as u16).to_le_bytes());
        for (tag, ty, count, value) in entries {
            bytes.extend([tag, ty].iter().flat_map(|v| v.to_le_bytes()));
            bytes.extend(count.to_le_bytes());
            bytes.extend(value.iter().flat_map(|v| v.to_le_bytes()));
        }
        // Large enough for LZW to hold the declared pixels, so only the limits can refuse it.
        bytes.resize(600_000, 0);
        let error = crate::import("large-print.tif", &bytes).unwrap_err();
        assert!(matches!(error, IoError::Codec(codecs::CodecError::LimitExceeded(_))), "{error}");
        assert!(error.to_string().contains("2400000000 bytes exceed max_alloc"), "{error}");
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tile_write_tests {
    use super::*;

    fn image(w: u32, h: u32, layout: ChannelLayout, sample: CSample) -> Image {
        let len = (w * h) as usize * layout.channels() * sample.bytes();
        Image::from_raw(w, h, layout, sample, (0..len).map(|i| (i * 31 + i / 7) as u8).collect()).unwrap()
    }

    #[test]
    fn converted_writes_land_where_the_whole_image_conversion_puts_them() {
        // Not a multiple of the tile size, placed off the tile grid: rows and tiles split unevenly.
        let (x, y, w, h) = (37u32, 300u32, 300u32, 270u32);
        for (layout, sample) in [(ChannelLayout::Rgb, CSample::U8), (ChannelLayout::Gray, CSample::U16)] {
            let img = image(w, h, layout, sample);
            let f = document_format(layout, sample);
            let mut got = Surface::new(PixelFormat::new(f.mode, f.depth, true));
            write_converted(&mut got, (x, y), img.data(), (w, h), (layout, sample), &f).unwrap();
            let mut want = Surface::new(PixelFormat::new(f.mode, f.depth, true));
            let r = Rect::new(x as i32, y as i32, (x + w) as i32, (y + h) as i32);
            want.write_interleaved(r, img.convert(f.layout, f.sample).data());
            let around = Rect::new(0, 0, r.x1 + 5, r.y1 + 5);
            assert!(got.to_interleaved(around) == want.to_interleaved(around), "{layout:?} {sample:?}");
        }
    }

    #[test]
    fn a_streamed_png_opens_as_the_whole_image_path_opens_it() {
        let mut img = image(300, 530, ChannelLayout::Rgb, CSample::U8);
        img.icc = Some(photocraft_cms::Builtin::Srgb.profile().to_bytes().to_vec());
        img.meta.dpi = Some((300.0, 300.0));
        let bytes = codecs::encode(&img, Format::Png, &codecs::EncodeOptions::default()).unwrap();
        let got = import_png_streamed("big.png", &bytes, 0).unwrap().expect("streamed");
        let want = image_to_document("big.png", &codecs::decode(&bytes).unwrap()).unwrap();
        let (g, w) = (&got.document, &want.document);
        assert_eq!((g.size, g.mode, g.depth, g.resolution_dpi), (w.size, w.mode, w.depth, w.resolution_dpi));
        assert_eq!(g.icc_profile, w.icc_profile);
        assert!(g.icc_profile.is_some());
        assert_eq!(got.warnings, want.warnings);
        let (gs, ws) = (g.layers[0].surface().unwrap(), w.layers[0].surface().unwrap());
        assert!(gs.to_interleaved(g.bounds()) == ws.to_interleaved(w.bounds()));
        assert_eq!(g.layers[0].locks.transparency, w.layers[0].locks.transparency);

        let interlaced = codecs::encode(&img, Format::Png, &codecs::EncodeOptions { png_interlaced: true, ..Default::default() }).unwrap();
        assert!(import_png_streamed("big.png", &interlaced, 0).unwrap().is_none());
    }
}

/// `Some(surface)` when the document is exactly one visible, unmasked,
/// normal, fully opaque raster layer: its pixels can be written natively
/// (keeping CMYK / depth exactly) instead of going through the compositor.
pub(crate) fn single_layer(doc: &Document) -> Option<&Surface> {
    let [l] = &doc.layers[..] else { return None };
    let ok = l.visible
        && l.opacity >= 1.0
        && l.fill_opacity >= 1.0
        && l.mask.is_none()
        && l.vector_mask.as_ref().is_none_or(|mask| !mask.enabled)
        && l.effects.items.is_empty()
        && l.effects.psd_raw.is_none()
        && matches!(l.blend, BlendMode::Normal | BlendMode::PassThrough)
        && photocraft_compose::channel_weights(l, doc.mode).is_none()
        && !photocraft_compose::blend_if_active(l, doc.mode);
    match (&l.content, ok) {
        (LayerContent::Raster(s), true) if s.format() == doc.pixel_format() => Some(s),
        _ => None,
    }
}

pub(crate) fn layout_for(mode: ColorMode, alpha: bool) -> ChannelLayout {
    match (mode, alpha) {
        (ColorMode::Grayscale, false) => ChannelLayout::Gray,
        (ColorMode::Grayscale, true) => ChannelLayout::GrayA,
        (ColorMode::Cmyk, false) => ChannelLayout::Cmyk,
        (ColorMode::Cmyk, true) => ChannelLayout::CmykA,
        (ColorMode::Lab, false) => ChannelLayout::Lab,
        (ColorMode::Lab, true) => ChannelLayout::LabA,
        (_, false) => ChannelLayout::Rgb,
        (_, true) => ChannelLayout::Rgba,
    }
}

pub(crate) fn csample(s: SampleType) -> CSample {
    match s {
        SampleType::U8 => CSample::U8,
        SampleType::U16 => CSample::U16,
        SampleType::F32 => CSample::F32,
    }
}

/// Renders the document to a flat codec image (native pixels when possible).
pub fn document_to_image(doc: &Document, warnings: &mut Vec<String>) -> Result<Image, IoError> {
    document_to_image_for(doc, warnings, true, false)
}

/// [`document_to_image`] for a format that does (`true`) or doesn't store CMYK and Lab pixels.
fn document_to_image_for(doc: &Document, warnings: &mut Vec<String>, cmyk_target: bool, lab_target: bool) -> Result<Image, IoError> {
    let (w, h) = (doc.size.width, doc.size.height);
    let canvas = doc.bounds();
    let fmt = doc.pixel_format();
    let n = (w as usize).checked_mul(h as usize).ok_or_else(|| IoError::Unsupported("image size overflow".into()))?;
    // Lab samples stay native only when the target supports Lab.
    let native = single_layer(doc).filter(|_| fmt.mode != ColorMode::Lab || lab_target);
    let mut icc = doc.icc_profile.as_ref().map(|i| i.to_vec());
    let img = if let Some(s) = native {
        // Native path: keep model and depth. The surface's encoded samples are the codec's raw
        // native-endian samples, copied a band of rows at a time (alpha dropped when opaque).
        let ch = fmt.channels();
        let opaque = opaque_surface(s, canvas);
        let layout = layout_for(fmt.mode, !opaque);
        let bps = fmt.sample.bytes();
        let keep = if opaque { (ch - 1) * bps } else { ch * bps };
        let mut data = try_buffer(n, keep)?;
        let rows = (BAND_BYTES / (w as usize * ch * bps).max(1)).max(1) as i32;
        let mut y = 0;
        while y < h as i32 {
            let y1 = y.saturating_add(rows).min(h as i32);
            let band = s.to_interleaved(Rect::new(0, y, w as i32, y1));
            if opaque {
                for px in band.chunks_exact(ch * bps) {
                    data.extend_from_slice(&px[..keep]);
                }
            } else {
                data.extend_from_slice(&band);
            }
            y = y1;
        }
        Image::from_raw(w, h, layout, csample(fmt.sample), data)?
    } else {
        let count = doc.layer_count();
        warnings.push(format!("{count} layer(s) flattened; layers, masks and blend modes are not kept"));
        let cmyk = fmt.mode == ColorMode::Cmyk && cmyk_target;
        let space = if cmyk {
            use photocraft_cms::{Builtin, ColorSpace, Intent, Profile, Transform};
            let profile = match &doc.icc_profile {
                Some(bytes) => Profile::parse(bytes).map_err(|e| IoError::Unsupported(format!("invalid CMYK composite profile: {e}")))?,
                None => Builtin::CoatedCmyk.profile().clone(),
            };
            if profile.color_space != ColorSpace::Cmyk {
                return Err(IoError::Unsupported("CMYK composite requires a CMYK ICC profile".into()));
            }
            Transform::new(&profile, Builtin::Srgb.profile(), Intent::RelativeColorimetric, true).map_err(|e| IoError::Unsupported(e.to_string()))?;
            Transform::new(Builtin::Srgb.profile(), &profile, Intent::RelativeColorimetric, true).map_err(|e| IoError::Unsupported(e.to_string()))?;
            if icc.is_none() {
                icc = Some(profile.to_bytes().to_vec());
            }
            photocraft_compose::cmyk_space(doc)
        } else {
            None
        };
        let gray = fmt.mode == ColorMode::Grayscale;
        if (fmt.mode == ColorMode::Cmyk && !cmyk) || fmt.mode == ColorMode::Lab {
            // The compositor renders CMYK/Lab documents in sRGB (CMYK through the built-in
            // profile), so the file is tagged sRGB.
            warnings.push(format!("{:?} composite written as sRGB RGB (colour-managed conversion)", fmt.mode));
            icc = Some(photocraft_cms::Builtin::Srgb.profile().to_bytes().to_vec());
        }
        let cs = csample(fmt.sample);
        let colors = if cmyk {
            4
        } else if gray {
            1
        } else {
            3
        };
        // Rendered and quantised in bands (no full-size float composite), with alpha; the alpha
        // is dropped afterwards, in place, when every pixel turned out opaque.
        let mut data = try_buffer(n, (colors + 1) * cs.bytes())?;
        let mut opaque = true;
        photocraft_compose::try_render_bands(doc, canvas, 0, |band| -> Result<(), Infallible> {
            opaque &= band.px.iter().all(|p| p[3] >= 1.0);
            let parts = crate::pixels::par_map(crate::pixels::bands(band.px.len()), |range| {
                photocraft_color::convert::with_cmyk_space(space.as_ref(), || {
                    let mut out = Vec::with_capacity(range.len().saturating_mul(colors + 1).saturating_mul(cs.bytes()));
                    let mut put = |v: f32| {
                        let v = if v.is_nan() { 0.0 } else { v };
                        match cs {
                            CSample::U8 => out.push((v.clamp(0.0, 1.0) * 255.0).round() as u8),
                            CSample::U16 => out.extend_from_slice(&((v.clamp(0.0, 1.0) * 65535.0).round() as u16).to_ne_bytes()),
                            CSample::F16 | CSample::F32 => out.extend_from_slice(&v.to_ne_bytes()),
                        }
                    };
                    for p in &band.px[range] {
                        if cmyk {
                            let mut converted = [0.; 5];
                            let channels = photocraft_raster::from_rgba_into(&fmt, *p, &mut converted);
                            for &value in &converted[..channels] {
                                put(value);
                            }
                            continue;
                        } else if gray {
                            put(li_color::convert::rgb_to_gray([p[0], p[1], p[2]]));
                        } else {
                            put(p[0]);
                            put(p[1]);
                            put(p[2]);
                        }
                        put(p[3]);
                    }
                    out
                })
            });
            for part in parts {
                data.extend_from_slice(&part);
            }
            Ok(())
        })
        .map_err(composite_error)?;
        if opaque {
            drop_alpha(&mut data, colors * cs.bytes(), cs.bytes());
        }
        let layout = layout_for(
            if cmyk {
                ColorMode::Cmyk
            } else if gray {
                ColorMode::Grayscale
            } else {
                ColorMode::Rgb
            },
            !opaque,
        );
        Image::from_raw(w, h, layout, cs, data)?
    };
    let meta = codecs::Metadata {
        exif: doc.metadata.exif.as_ref().map(|e| e.to_vec()),
        xmp: doc.metadata.xmp.clone(),
        dpi: Some((doc.resolution_dpi, doc.resolution_dpi)),
        ..Default::default()
    };
    Ok(img.with_icc(icc).with_meta(meta))
}

/// An empty buffer with room for `pixels × bytes_per_pixel` bytes, or an error (not an abort)
/// when that much memory can't be had.
pub(crate) fn try_buffer(pixels: usize, bytes_per_pixel: usize) -> Result<Vec<u8>, IoError> {
    let len = pixels.checked_mul(bytes_per_pixel).ok_or_else(|| IoError::Unsupported("image too large".into()))?;
    let mut v = Vec::new();
    v.try_reserve_exact(len).map_err(|_| IoError::Unsupported(format!("not enough memory for a {} MB image", len >> 20)))?;
    Ok(v)
}

/// Remove the trailing `alpha` bytes of every `color + alpha`-byte pixel, in place.
fn drop_alpha(data: &mut Vec<u8>, color: usize, alpha: usize) {
    let stride = color + alpha;
    let n = data.len() / stride;
    for i in 0..n {
        data.copy_within(i * stride..i * stride + color, i * color);
    }
    data.truncate(n * color);
    data.shrink_to_fit();
}

/// Whether every pixel of `s` over `r` is fully opaque (read from the tiles, no copy).
fn opaque_surface(s: &Surface, r: Rect) -> bool {
    let fmt = s.format();
    let (ch, bps) = (fmt.channels(), fmt.sample.bytes());
    let a = ch - 1;
    let alpha_ok = |px: &[u8]| photocraft_color::read_sample(px, fmt.sample, a) >= 1.0;
    let mut default = vec![0u8; ch * bps];
    photocraft_raster::encode_pixel(&fmt, &s.default_pixel(), &mut default);
    r.tiles().all(|tc| {
        let tr = tc.rect().intersect(&r);
        match s.tile(tc) {
            None => alpha_ok(&default),
            Some(t) => (tr.y0..tr.y1).all(|y| {
                let row = ((y - tc.rect().y0) as usize * TILE_SIZE as usize + (tr.x0 - tc.rect().x0) as usize) * ch * bps;
                t.bytes()[row..row + tr.width() as usize * ch * bps].chunks_exact(ch * bps).all(alpha_ok)
            }),
        }
    })
}

/// Flattens and encodes as `format`.
pub fn export_flat(doc: &Document, format: Format, opts: &ExportOptions) -> Result<ExportResult, IoError> {
    use photocraft_cms::{Builtin, Intent};
    if let Some(r) = export_mode_specific(doc, format, opts)? {
        return Ok(r);
    }
    let mut warnings = Vec::new();
    let cmyk_target = format.caps().layouts.iter().any(|layout| layout.is_cmyk());
    let mut img = document_to_image_for(doc, &mut warnings, cmyk_target, format.caps().layouts.iter().any(|l| l.is_lab()))?;
    if format == Format::Tiff && doc.mode != ColorMode::Multichannel {
        // A Multichannel document's channels are the image itself.
        warnings.extend(crate::tiff_layers::channels_left_out(doc.channels.len() + usize::from(doc.quick_mask.is_some())));
    }
    if format == Format::Tiff && crate::tiff_layers::has_paths(doc) {
        warnings.push("the document's paths are not written to a flat TIFF".into());
    }
    if opts.xmp == XmpEmbed::None {
        // Export As's Metadata: None: the packet lists the text of every type layer and one id
        // per placed document (#647).
        img.meta.xmp = None;
    }
    if format == Format::Tiff && opts.tiff_transparency == Some(false) && img.layout().has_alpha() {
        // Save Transparency off: the user chose the matted image, so it needs no warning.
        img = matte_over_white(&img)?;
    }
    if img.layout().has_alpha() && !format.caps().alpha {
        // Flattened over white, as saving a transparent document without transparency does.
        img = matte_over_white(&img)?;
        warnings.push(format!("transparency composited over white for {format:?}"));
    }
    if format.caps().icc && format.caps().depths.iter().all(|d| *d == CSample::U8) {
        img = encode_linear(img)?;
    }
    if img.layout().is_cmyk() && !format.caps().layouts.iter().any(|l| l.is_cmyk()) {
        img = cmyk_image_to_srgb(&img)?;
        warnings.push(format!("CMYK converted to sRGB for {format:?} through the document's colour profile"));
    }
    if matches!(format, Format::OpenExr | Format::Hdr) {
        // OpenEXR and Radiance HDR store linear light (read back as linear sRGB, see [`import_flat`]).
        if let Some(linear) = convert_rgb(&img, Builtin::LinearSrgb.profile(), Intent::RelativeColorimetric, false, CSample::F32)? {
            img = linear;
        }
    } else if !format.caps().icc || (img.layout().is_gray() && !format.caps().layouts.iter().any(|l| l.is_gray())) {
        // Untagged files read back as sRGB/sGray. Even an ICC-capable format like WebP loses a
        // gray profile when the codec expands gray to RGB. Convert first (as Quick Export does)
        // rather than write values that only mean something under the dropped profile.
        if let Some(srgb) = convert_rgb(&img, Builtin::Srgb.profile(), Intent::Perceptual, true, img.sample_type())? {
            img = srgb;
            warnings.push(format!("colours converted to sRGB; {format:?} can't embed the document's colour profile"));
        } else if let Some(gray) = convert_gray(&img, Builtin::SGray.profile(), img.sample_type())? {
            img = gray;
            warnings.push(format!("colours converted to sGray; {format:?} can't embed the document's colour profile"));
        }
    } else if img.icc.is_none() {
        // An untagged document is in the default working space for its mode, which is how the
        // canvas shows it and what Photoshop embeds for it: sRGB, and for gray the Dot Gain
        // 20%-compatible working gray (not sGray, which would show the same samples darker). A
        // JPEG or PNG with Embed Color Profile then says so instead of leaving viewers to guess.
        // The codec still leaves it out when embedding is off.
        if img.layout().is_rgb() {
            img.icc = Some(Builtin::Srgb.profile().to_bytes().to_vec());
        } else if img.layout().is_gray() {
            img.icc = Some(Builtin::DotGain20Compat.profile().to_bytes().to_vec());
        }
    }
    for w in codecs::fidelity_warnings_with(&img, format, &opts.encode) {
        if w.is_fatal() {
            return Err(IoError::Unsupported(w.to_string()));
        }
        warnings.push(w.to_string());
    }
    let bytes = codecs::encode(&img, format, &opts.encode)?;
    Ok(ExportResult { bytes, warnings })
}

/// The profile `icc` when it is one of linear light.
pub(crate) fn linear_profile(icc: Option<&[u8]>) -> Option<photocraft_cms::Profile> {
    icc.and_then(|bytes| photocraft_cms::Profile::parse(bytes).ok()).filter(photocraft_cms::linear::is_linear)
}

/// Float linear light encoded for a format of 8-bit samples, where linear shadows would band, and
/// tagged with the encoded profile.
fn encode_linear(img: Image) -> Result<Image, IoError> {
    let Some(linear) = linear_profile(img.icc.as_deref()).filter(|_| matches!(img.sample_type(), CSample::F16 | CSample::F32)) else {
        return Ok(img);
    };
    let layout = img.layout();
    let encoded = map_bands(&img, layout, CSample::F32, |mut vals| {
        photocraft_cms::linear::encode_samples(&linear, &mut vals, layout.channels());
        Ok(vals)
    })?;
    Ok(encoded.with_icc(Some(photocraft_cms::linear::encoded_profile(&linear).to_bytes().to_vec())))
}

/// `img` with every band of rows mapped by `f` (normalized samples in, normalized `layout`
/// samples out) and stored as `sample`, so no full-size float copy is made. Profile and metadata
/// are kept. The first band `f` refuses ends the mapping with its error.
pub(crate) fn map_bands(img: &Image, layout: ChannelLayout, sample: CSample, f: impl Fn(Vec<f32>) -> Result<Vec<f32>, IoError>) -> Result<Image, IoError> {
    let (w, h) = img.dimensions();
    let row = img.data().len() / (h.max(1) as usize);
    let band = row.max(1) * (BAND_BYTES / row.max(1)).max(1);
    let mut data = try_buffer(img.pixel_count(), layout.channels() * sample.bytes())?;
    for rows in img.data().chunks(band) {
        let n = (rows.len() / row.max(1)) as u32;
        let vals = f(Image::from_raw(w, n, img.layout(), img.sample_type(), rows.to_vec())?.to_normalized())?;
        data.extend_from_slice(Image::from_normalized(w, n, layout, sample, &vals)?.data());
    }
    Ok(Image::from_raw(w, h, layout, sample, data)?.with_icc(img.icc.clone()).with_meta(img.meta.clone()))
}

/// Straight-alpha pixels composited over white (no ink for CMYK; L* 100 with a* and b* 0, held
/// mid-range, for Lab), without the alpha channel.
pub(crate) fn matte_over_white(img: &Image) -> Result<Image, IoError> {
    let layout = img.layout();
    let white = |c: usize| {
        if layout.is_cmyk() {
            0.0
        } else if layout.is_lab() && c > 0 {
            128.0 / 255.0
        } else {
            1.0
        }
    };
    map_bands(img, layout.without_alpha(), img.sample_type(), |vals| {
        let mut out = Vec::with_capacity(vals.len() / layout.channels() * layout.color_channels());
        for px in vals.chunks_exact(layout.channels()) {
            if let Some((&a, color)) = px.split_last() {
                let a = a.clamp(0.0, 1.0);
                out.extend(color.iter().enumerate().map(|(i, &c)| c * a + white(i) * (1.0 - a)));
            }
        }
        Ok(out)
    })
}

/// RGB pixels converted from their profile (sRGB when untagged) to `dst`, unclamped, untagged and
/// stored as `sample`. `None` when the image isn't RGB or already holds `dst`'s colours.
fn convert_rgb(img: &Image, dst: &photocraft_cms::Profile, intent: photocraft_cms::Intent, bpc: bool, sample: CSample) -> Result<Option<Image>, IoError> {
    use photocraft_cms::{Builtin, ColorSpace, Profile};
    if !img.layout().is_rgb() {
        return Ok(None);
    }
    let src =
        img.icc.as_ref().and_then(|b| Profile::parse(b).ok()).filter(|p| p.color_space == ColorSpace::Rgb).unwrap_or_else(|| Builtin::Srgb.profile().clone());
    convert_from(img, &src, dst, intent, bpc, sample)
}

/// Gray pixels converted from their profile (sGray when untagged) to `dst`, unclamped, untagged
/// and stored as `sample`. `None` when the image isn't gray or already holds `dst`'s colours.
fn convert_gray(img: &Image, dst: &photocraft_cms::Profile, sample: CSample) -> Result<Option<Image>, IoError> {
    use photocraft_cms::{Builtin, ColorSpace, Intent, Profile};
    if !img.layout().is_gray() {
        return Ok(None);
    }
    let src =
        img.icc.as_ref().and_then(|b| Profile::parse(b).ok()).filter(|p| p.color_space == ColorSpace::Gray).unwrap_or_else(|| Builtin::SGray.profile().clone());
    convert_from(img, &src, dst, Intent::RelativeColorimetric, false, sample)
}

/// `img`'s pixels converted from `src` to `dst` (see [`convert_rgb`]).
fn convert_from(
    img: &Image,
    src: &photocraft_cms::Profile,
    dst: &photocraft_cms::Profile,
    intent: photocraft_cms::Intent,
    bpc: bool,
    sample: CSample,
) -> Result<Option<Image>, IoError> {
    if src.same_colors(dst) {
        return Ok(None);
    }
    let t = photocraft_cms::Transform::new(src, dst, intent, bpc).map_err(|e| IoError::Unsupported(e.to_string()))?;
    let stride = img.layout().channels();
    let out = map_bands(img, img.layout(), sample, |mut vals| {
        t.apply(&mut vals, stride).map_err(|e| IoError::Unsupported(e.to_string()))?;
        Ok(vals)
    })?;
    Ok(Some(out.with_icc(None)))
}

/// Colour-managed CMYK → sRGB for formats that cannot store CMYK (the document's embedded
/// CMYK profile when it parses, else the built-in coated CMYK; relative colorimetric + BPC).
fn cmyk_image_to_srgb(img: &Image) -> Result<Image, IoError> {
    use photocraft_cms::{Builtin, ColorSpace, Intent, Profile, Transform};
    let src = img
        .icc
        .as_ref()
        .and_then(|b| Profile::parse(b).ok())
        .filter(|p| p.color_space == ColorSpace::Cmyk)
        .unwrap_or_else(|| Builtin::CoatedCmyk.profile().clone());
    let dst = Builtin::Srgb.profile();
    let t = Transform::new(&src, dst, Intent::RelativeColorimetric, true).map_err(|e| IoError::Unsupported(e.to_string()))?;
    let alpha = img.layout().has_alpha();
    let (ss, ds) = (if alpha { 5 } else { 4 }, if alpha { 4 } else { 3 });
    let vals = img.to_normalized();
    let mut out = vec![0.0f32; img.pixel_count() * ds];
    t.convert_f32(&vals, ss, &mut out, ds, true).map_err(|e| IoError::Unsupported(e.to_string()))?;
    let (w, h) = img.dimensions();
    let layout = if alpha { ChannelLayout::Rgba } else { ChannelLayout::Rgb };
    let sample = match img.sample_type() {
        CSample::F16 => CSample::F32,
        s => s,
    };
    Ok(Image::from_normalized(w, h, layout, sample, &out)?.with_icc(Some(dst.to_bytes().to_vec())).with_meta(img.meta.clone()))
}

/// The error for a document whose composite does not fit in memory.
fn composite_error(error: RenderBandsError<Infallible>) -> IoError {
    let RenderBandsError::Allocation(error) = error;
    IoError::Unsupported(format!("not enough memory to export this image: {error}"))
}

/// Indexed Color → PNG-8 with its colour table; Duotone → the inks rendered as RGB.
fn export_mode_specific(doc: &Document, format: Format, opts: &ExportOptions) -> Result<Option<ExportResult>, IoError> {
    match doc.mode {
        ColorMode::Indexed if format == Format::Png => {
            let Some(table) = doc.color_table.as_ref().filter(|t| !t.colors.is_empty() && t.colors.len() <= 256) else { return Ok(None) };
            let mut idx = try_buffer(doc.size.area() as usize, 1)?;
            photocraft_compose::try_render_bands(doc, doc.bounds(), 0, |band| -> Result<(), Infallible> {
                idx.extend(band.px.iter().map(|p| match table.transparent {
                    Some(t) if p[3] < 0.5 => t,
                    _ => table.nearest([p[0], p[1], p[2]]) as u8,
                }));
                Ok(())
            })
            .map_err(composite_error)?;
            let bytes = codecs::encode_png_indexed(doc.size.width, doc.size.height, &idx, &table.colors, table.transparent)?;
            Ok(Some(ExportResult { bytes, warnings: vec![format!("written as an 8-bit palette PNG ({} colours)", table.colors.len())] }))
        }
        ColorMode::Duotone => {
            let Some(d) = doc.duotone.as_ref() else { return Ok(None) };
            let mut shown = doc.clone();
            shown.layers.push(photocraft_doc::Layer::new("Duotone", photocraft_doc::LayerContent::Adjustment(d.display_adjustment())));
            shown.mode = ColorMode::Rgb;
            shown.icc_profile = None;
            shown.duotone = None;
            let mut r = export_flat(&shown, format, opts)?;
            r.warnings.retain(|w| !w.contains("flattened"));
            r.warnings.push(format!("Duotone ({} inks) written as RGB", d.inks.len()));
            Ok(Some(r))
        }
        _ => Ok(None),
    }
}

#[cfg(test)]
mod parity_tests {
    use super::*;

    #[test]
    fn psd_tiff_export_byte_goldens() {
        let mut doc = Document::new("Metadata parity", Size::new(3, 2), ColorMode::Rgb, SampleType::U8);
        let mut surface = Surface::new(doc.pixel_format());
        surface.write_region(
            doc.bounds(),
            &[1.0, 0.0, 0.0, 1.0, 0.0, 1.0, 0.0, 0.5, 0.0, 0.0, 1.0, 1.0, 0.2, 0.3, 0.4, 1.0, 0.5, 0.6, 0.7, 1.0, 0.8, 0.9, 1.0, 0.0],
        );
        doc.layers.push(Layer::new("Pixels", LayerContent::Raster(surface)));
        doc.metadata.exif = Some(Arc::new(lightcraft_tiff::exif::minimal_exif(6)));
        doc.metadata.xmp = Some(r#"<rdf:Description tiff:Orientation="6"/>"#.into());
        for (ext, size, expected) in [("psd", 570, 0xb48c029c61d4be65u64), ("tiff", 989, 0x62306fb339b4ad75)] {
            let bytes = crate::export(&doc, ext, &ExportOptions::default()).unwrap().bytes;
            let hash = bytes.iter().fold(0xcbf29ce484222325u64, |hash, byte| (hash ^ u64::from(*byte)).wrapping_mul(0x100000001b3));
            assert_eq!(bytes.len(), size, "{ext} length changed");
            assert_eq!(hash, expected, "{ext} byte golden changed");
        }
    }
}

#[cfg(test)]
mod assumed_profile_tests {
    use super::*;
    use photocraft_cms::{Builtin, Profile};
    use photocraft_color::Color;

    fn doc(mode: ColorMode) -> Document {
        Document::with_background("t", Size::new(16, 12), mode, SampleType::U8, Color::rgba(0.78, 0.39, 0.2, 1.0))
    }

    fn embedded(r: &ExportResult) -> Option<String> {
        codecs::decode(&r.bytes).unwrap().icc.map(|b| Profile::parse(&b).unwrap().description)
    }

    /// An untagged document is in the default working space for its mode, and Photoshop embeds
    /// that (sRGB IEC61966-2.1 for a new or untagged RGB document) when the profile is embedded.
    #[test]
    fn untagged_documents_embed_the_profile_they_are_assumed_to_be_in() {
        let opts = ExportOptions::default();
        assert!(opts.encode.embed_icc);
        for ext in ["jpg", "png", "tif", "webp"] {
            let r = crate::export(&doc(ColorMode::Rgb), ext, &opts).unwrap();
            assert_eq!(embedded(&r).as_deref(), Some(Builtin::Srgb.description()), "{ext}");
        }
        // An untagged gray document shows through the default working gray (Dot Gain 20%
        // compatible), so that is the profile its samples are tagged with, not sGray (which would
        // show them darker than the canvas).
        let r = crate::export(&doc(ColorMode::Grayscale), "png", &opts).unwrap();
        assert_eq!(embedded(&r).as_deref(), Some(Builtin::DotGain20Compat.description()));
        // Embed Color Profile off: still none.
        let mut off = ExportOptions::default();
        off.encode.embed_icc = false;
        assert_eq!(embedded(&crate::export(&doc(ColorMode::Rgb), "jpg", &off).unwrap()), None);
        // A format without profiles gets no warning about one.
        let r = crate::export(&doc(ColorMode::Rgb), "bmp", &opts).unwrap();
        assert!(!r.warnings.iter().any(|w| w.contains("profile")), "{:?}", r.warnings);
        // A tagged document keeps its own profile.
        let mut p3 = doc(ColorMode::Rgb);
        p3.icc_profile = Some(Arc::new(Builtin::DisplayP3.profile().to_bytes().to_vec()));
        assert_eq!(embedded(&crate::export(&p3, "jpg", &opts).unwrap()).as_deref(), Some(Builtin::DisplayP3.description()));
    }
}
