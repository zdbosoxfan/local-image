//! # photocraft-io
//!
//! Import and export between [`photocraft_doc::Document`] and files:
//!
//! * PSD / PSB (detected by the `8BPS` signature) via `photocraft-psd`, with
//!   fidelity levels 1–3 (raster layers, masks, blend/opacity/fill,
//!   visibility, names, groups, clipping, adjustment and fill layers).
//!   Every layer keeps its unmodelled tagged blocks in `Layer::psd_blocks`
//!   (vector masks, blending options, original adjustment/fill blocks, text
//!   and smart-object data) and re-export writes them back; text, shape and
//!   smart-object layers also keep their pixels as the cached raster, and fill
//!   layers keep Photoshop's rendering in `Layer::fill_cache`.
//! * Camera raws (DNG, CR2, uncompressed / lossless TIFF-EP raws) via
//!   the shared Library/Develop raw pipeline, developed into a 16-bit ProPhoto RGB "Background"
//!   layer; unsupported raw variants fall back to the embedded JPEG preview.
//! * Layered TIFFs (Photoshop layer data in tags 37724 and 34377) open with their
//!   layers through the PSD path and are written back the same way; see `tiff_layers`.
//! * Every other format goes through `photocraft-codecs` as a single
//!   "Background" layer (depth and Gray/RGB/CMYK model preserved).
//!
//! Exports to PSD render the merged composite with
//! `photocraft_compose::flatten`; flat exports report what is lost.
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]
#![expect(clippy::let_underscore_must_use, clippy::map_err_ignore, reason = "baseline 2026-10-25: unreviewed")]
#![cfg_attr(test, expect(clippy::allow_attributes_without_reason, reason = "baseline 2026-10-25: unreviewed"))]

pub mod abr_map;
mod adjust_map;
pub mod annotations_map;
pub mod blocks;
mod channel_map;
pub mod comps_map;
pub mod develop_filter;
pub mod doc_path;
pub mod effects_map;
mod flat;
mod gradient_bake;
pub mod linked;
mod multichannel_map;
mod overwrite;
pub mod pattern_map;
mod pixels;
mod psd_editable;
mod psd_export;
mod psd_generation;
mod psd_import;
mod psd_limits;
pub mod raw;
pub mod slices_map;
pub mod smart_map;
pub mod text_styles_map;
pub mod tiff_layers;
pub mod vector_map;

use photocraft_codecs::{CodecError, EncodeOptions};
use photocraft_doc::Document;
use photocraft_psd::{PsdError, PsdFile};

pub use adjust_map::ADJUSTMENT_KEYS;
pub use flat::{document_to_image, import_tiff_page};
pub use overwrite::export_over_original;
pub use psd_export::{PsdExportOptions, document_to_psd, document_to_psd_with};
pub use psd_import::{psd_to_document, psd_to_document_with};

/// Errors from import/export.
#[derive(Debug, thiserror::Error)]
pub enum IoError {
    /// PSD parse/write failure.
    #[error("PSD: {0}")]
    Psd(#[from] PsdError),
    /// Codec failure.
    #[error("codec: {0}")]
    Codec(#[from] CodecError),
    /// The file type could not be determined.
    #[error("unknown file format: {0}")]
    UnknownFormat(String),
    /// The requested conversion is not possible.
    #[error("unsupported: {0}")]
    Unsupported(String),
    /// Native `.pcraft` bundle failure.
    #[error("pcraft: {0}")]
    Pcraft(#[from] photocraft_format::FormatError),
    /// Camera raw decode failure.
    #[error("{0}")]
    Raw(#[from] lightcraft_raw::RawError),
    /// A background import was cancelled ([`import_with`]).
    #[error("cancelled")]
    Cancelled,
}

/// Result of [`import`].
#[derive(Debug, Clone)]
pub struct ImportResult {
    /// The imported document.
    pub document: Document,
    /// Human-readable notes about anything approximated or dropped.
    pub warnings: Vec<String>,
}

/// Result of [`export`].
#[derive(Debug, Clone)]
pub struct ExportResult {
    /// Encoded file.
    pub bytes: Vec<u8>,
    /// Human-readable notes about anything approximated or dropped.
    pub warnings: Vec<String>,
}

/// Which part of the document's XMP packet a flat export embeds. Layered saves (PSD, PSB,
/// `.pcraft`) always keep everything. Save As and conversions keep the whole packet, as
/// Photoshop's Save As does; Export As starts at `None`, because the packet lists the text of
/// every type layer and one id per placed document (#647).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum XmpEmbed {
    /// Embed the document's whole XMP packet.
    #[default]
    All,
    /// Embed no XMP.
    None,
}

/// Export options.
#[derive(Debug, Clone)]
pub struct ExportOptions {
    /// Codec options for flat formats.
    pub encode: EncodeOptions,
    /// Write PSB even for `.psd` names when the document is small.
    pub force_psb: bool,
    /// TIFF: keep the layers (Photoshop layer data in tag 37724). Off by default, so scripted
    /// and agent saves (CLI, batch, MCP) write a flat TIFF unless they ask for layers; the app's
    /// Save As sets it from its Layers option, which keeps them as Photoshop does. `false` is
    /// Photoshop's "Discard Layers and Save a Copy".
    pub tiff_layers: bool,
    /// TIFF: Photoshop's "Save Transparency" for the composite (the merged image other readers
    /// see; each layer of a layered TIFF keeps its own transparency either way). `Some(false)`
    /// composites the image over white and stores no transparency. `Some(true)` and `None`, the
    /// default, keep it: our TIFF writes no alpha or spot channels for it to make way for.
    pub tiff_transparency: Option<bool>,
    /// Which part of the document's XMP packet a flat export embeds (PSD/PSB/`.pcraft`
    /// always keep everything). Everything by default, as Save As does; Export As offers None.
    pub xmp: XmpEmbed,
    /// PSD/PSB and layered TIFF: read and embed the files linked smart objects name (see
    /// [`PsdExportOptions::read_linked_files`]). On by default; automation turns it off.
    pub read_linked_files: bool,
}

impl Default for ExportOptions {
    fn default() -> Self {
        ExportOptions {
            encode: EncodeOptions::default(),
            force_psb: false,
            tiff_layers: false,
            tiff_transparency: None,
            xmp: XmpEmbed::All,
            read_linked_files: true,
        }
    }
}

/// `true` if `bytes` start with the PSD/PSB signature.
pub fn is_psd(bytes: &[u8]) -> bool {
    bytes.starts_with(b"8BPS")
}

/// Imports a file. PSD/PSB and camera raws are detected by magic; everything
/// else is decoded with `photocraft-codecs`.
pub fn import(name: &str, bytes: &[u8]) -> Result<ImportResult, IoError> {
    import_with(name, bytes, &lightcraft_sysmem::jobs::Interrupt::NONE)
}

/// [`import`] for a background open: checks `ctl` between stages (and per layer for PSD/PSB) and
/// reports progress. A cancelled import fails with [`IoError::Cancelled`].
pub fn import_with(name: &str, bytes: &[u8], ctl: &lightcraft_sysmem::jobs::Interrupt) -> Result<ImportResult, IoError> {
    ctl.check().map_err(|_| IoError::Cancelled)?;
    if bytes.len() > photocraft_format::read::MAX_FILE_BYTES as usize {
        return Err(IoError::Unsupported("Input exceeds the file memory limit".into()));
    }
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| import_stages(name, bytes, ctl)))
        .map_err(|_| IoError::Unsupported("The image decoder rejected malformed data".into()))??;
    ctl.check().map_err(|_| IoError::Cancelled)?;
    ctl.progress(1.0);
    Ok(r)
}

fn import_stages(name: &str, bytes: &[u8], ctl: &lightcraft_sysmem::jobs::Interrupt) -> Result<ImportResult, IoError> {
    // A declared native extension must reach its loader so malformed bundles retain format errors.
    if has_extension(name, photocraft_format::EXTENSION) || photocraft_format::is_pcraft(bytes) {
        return Ok(ImportResult { document: photocraft_format::load_from_bytes(bytes)?, warnings: Vec::new() });
    }
    if is_psd(bytes) {
        let (file, merged) = PsdFile::from_bytes_and_merged_recovering(bytes, |_| false, psd_import::can_recover_layers)?;
        let merged_error = merged.and_then(Result::err);
        // Nesting past the document model's cap could never be saved (.pcraft refuses it) and
        // would overflow the importer's recursion; reject the file with the actionable limit.
        psd_import::check_group_depth(&file)?;
        ctl.check().map_err(|_| IoError::Cancelled)?;
        ctl.progress(0.05);
        let (mut document, mut warnings) = psd_import::psd_to_document_with(&file, ctl)?;
        // A merged image the import needed (extra channels) has already reported its damage.
        if let Some(error) = merged_error
            && !warnings.iter().any(|w| w.starts_with("merged image could not be decoded"))
        {
            warnings.push(format!("merged image could not be decoded; opened the available layers instead: {error}"));
        }
        document.name = name.to_string();
        return Ok(ImportResult { document, warnings });
    }
    if raw::is_raw(bytes) {
        return raw::import_raw(name, bytes);
    }
    flat::import_flat(name, bytes)
}

fn extension(name_or_ext: &str) -> String {
    name_or_ext.rsplit(['.', '/', '\\']).next().unwrap_or(name_or_ext).to_ascii_lowercase()
}

fn has_extension(name: &str, expected: &str) -> bool {
    name.rsplit(['/', '\\']).next().and_then(|name| name.rsplit_once('.')).is_some_and(|(base, ext)| !base.is_empty() && ext.eq_ignore_ascii_case(expected))
}

/// Exports `doc` to the format named by `name_or_ext` (a file name, path or
/// bare extension).
pub fn export(doc: &Document, name_or_ext: &str, opts: &ExportOptions) -> Result<ExportResult, IoError> {
    export_with_projection(doc, name_or_ext, opts, None)
}

/// Layered saves can use the application's common display projection for live/crop fallback.
pub fn export_with_projection(
    doc: &Document,
    name_or_ext: &str,
    opts: &ExportOptions,
    projection: Option<&dyn vector_map::fallback::Projection>,
) -> Result<ExportResult, IoError> {
    let result = export_with_projection_inner(doc, name_or_ext, opts, projection)?;
    photocraft_format::read::admit_output_size(result.bytes.len() as u64).map_err(|e| IoError::Unsupported(e.to_string()))?;
    Ok(result)
}

/// [`photocraft_compose::thumbnail`] for a viewer that knows no profile: linear light is encoded.
pub fn preview(doc: &Document, max_side: u32) -> photocraft_raster::Rgba8Image {
    let mut buffer = photocraft_compose::thumbnail_buffer(doc, max_side);
    if let Some(linear) = flat::linear_profile(doc.icc_profile.as_ref().map(|i| i.as_slice())) {
        photocraft_cms::linear::encode_samples(&linear, buffer.px.as_flattened_mut(), 4);
    }
    buffer.to_rgba8()
}

fn export_with_projection_inner(
    doc: &Document,
    name_or_ext: &str,
    opts: &ExportOptions,
    projection: Option<&dyn vector_map::fallback::Projection>,
) -> Result<ExportResult, IoError> {
    let ext = extension(name_or_ext);
    if ext == photocraft_format::EXTENSION {
        let previews = photocraft_format::SaveOptions { thumbnail: Some(preview(doc, 256)), composite: Some(preview(doc, 1024)) };
        return Ok(ExportResult { bytes: photocraft_format::save_to_bytes(doc, &previews)?, warnings: Vec::new() });
    }
    if ext == "psd" || ext == "psb" {
        psd_generation::admit(doc)?;
        let o = PsdExportOptions { force_psb: opts.force_psb || ext == "psb", read_linked_files: opts.read_linked_files, ..Default::default() };
        let prepared = vector_map::fallback::prepare(doc, projection)?;
        psd_generation::admit(&prepared)?;
        let (file, mut warnings) = document_to_psd_with(&prepared, &o);
        // Collect before projection clears native metadata, and present each loss once.
        let prepared_notice = vector_map::fallback::LossCollector::document(&prepared).notice();
        warnings.retain(|warning| Some(warning) != prepared_notice.as_ref());
        if let Some(notice) = vector_map::fallback::LossCollector::document(doc).notice() {
            warnings.push(notice);
        }
        // Never write a header the reader would refuse (e.g. a zero-sized canvas).
        file.header.validate()?;
        let bytes = file.to_bytes()?;
        return Ok(ExportResult { bytes, warnings });
    }
    let format = photocraft_codecs::from_extension(&ext).ok_or_else(|| IoError::UnknownFormat(name_or_ext.to_string()))?;
    if format == photocraft_codecs::Format::Tiff && opts.tiff_layers && tiff_layers::would_write_layers(doc) {
        return tiff_layers::export_layered(doc, opts, projection);
    }
    flat::export_flat(doc, format, opts)
}

/// The PSD's merged composite as straight RGBA floats (row-major), converted
/// with the document pixel model and un-matted from white (Photoshop mattes
/// the merged image of transparent documents). Used as the compositing oracle.
pub fn merged_composite(file: &PsdFile) -> Result<Vec<[f32; 4]>, IoError> {
    let h = &file.header;
    // The preview loses signed/HDR precision; float references use the full-depth model path.
    // Missing integer previews also fall through to that decoder.
    let img = if h.depth == 32 { None } else { psd_limits::composite_rgba8(file).ok() };
    // CMYK goes through the colour-managed model conversion (the PSD crate's RGBA preview is a
    // naive, profile-free conversion).
    if let (Some(img), false) = (img, matches!(h.color_mode, photocraft_psd::ColorMode::Lab | photocraft_psd::ColorMode::Cmyk)) {
        // craft-psd already removes the matte from RGB composites.
        let unmatte = file.merged_has_alpha() && h.color_mode != photocraft_psd::ColorMode::Rgb;
        return Ok(img
            .data
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| {
                let mut v: [f32; 4] = std::array::from_fn(|i| f32::from(p[i]) / 255.0);
                if unmatte {
                    for c in 0..3 {
                        v[c] = pixels::unmatte(v[c], v[3], 1.0).clamp(0.0, 1.0);
                    }
                }
                v
            })
            .collect());
    }
    // Generic path (Lab, CMYK and others) via the raster model conversion.
    // Preserve the merged-alpha decision so an opaque spot channel stays separate.
    let layer_info = Some(photocraft_psd::LayerInfo { merged_alpha: file.merged_has_alpha(), layers: Vec::new(), padding: None });
    let (doc, _) = psd_to_document(&PsdFile { layer_info, ..file.clone() })?;
    // Multichannel documents keep their channels apart (no layer): composite them.
    if doc.layers.is_empty() && doc.mode == photocraft_color::ColorMode::Multichannel {
        return Ok(photocraft_compose::flatten(&doc).px);
    }
    let l = doc.layers.first().ok_or_else(|| IoError::Unsupported("no merged image".into()))?;
    let s = l.surface().ok_or_else(|| IoError::Unsupported("no merged image".into()))?;
    let space = photocraft_compose::cmyk_space(&doc);
    Ok(photocraft_color::convert::with_cmyk_space(space.as_ref(), || photocraft_compose::surface_to_buffer(s, doc.bounds()).px))
}

pub mod brush_import;
mod brush_import_gimp;
mod brush_import_krita;
mod brush_import_mypaint;
mod brush_import_plist;
mod brush_import_procreate;
mod brush_import_xml;

#[cfg(test)]
mod tests_cr_gpu;
