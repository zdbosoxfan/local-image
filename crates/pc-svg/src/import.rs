//! Bounded, offline SVG import into ordinary editable Local Image layers.
//! Mapping and XML text placeholders adapted from VectorCraft crates/svg/src/import.rs
//! and import/text.rs at d522c1d7be4035bd4f4a84cd6ebfca44f5155092.
//! Copyright (c) 2026 ArtCraft Team and the VectorCraft contributors.
//! Licensed under MIT OR Apache-2.0; see licenses/vectorcraft-*.

use photocraft_doc::vector_design::exchange::{ImportOptions, ImportedScene, VectorWarning};
use std::sync::atomic::{AtomicBool, Ordering};

mod css;
mod geometry;
mod paint;
mod preflight;
mod text;
mod tree;

#[derive(Debug, thiserror::Error)]
pub enum ImportError {
    #[error("invalid SVG: {0}")]
    Invalid(String),
    #[error("SVG exceeds the {0} limit")]
    Limit(&'static str),
    #[error("SVG import cancelled")]
    Cancelled,
}
pub type Result<T> = std::result::Result<T, ImportError>;

const SVG_NS: &str = "http://www.w3.org/2000/svg";
const XLINK_NS: &str = "http://www.w3.org/1999/xlink";
const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";

/// Open, Place and Paste all consume this same detached exchange scene. Only bundled
/// fonts are used by default. Neither this function nor usvg may read linked files.
pub fn import(bytes: &[u8], options: &ImportOptions) -> Result<ImportedScene> {
    import_with(bytes, options, None, &AtomicBool::new(false))
}

/// A caller may explicitly supply its already populated pc-text engine. No font scanning
/// or resource fetching is initiated here. Cancellation never publishes partial layers.
pub fn import_with(bytes: &[u8], options: &ImportOptions, mut fonts: Option<&mut photocraft_text::TextEngine>, cancel: &AtomicBool) -> Result<ImportedScene> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        cancelled(cancel)?;
        let source = preflight::source(bytes, options)?;
        let xml = preflight::xml(&source, options, cancel)?;
        let mut warnings = Vec::new();
        preflight::warnings(&xml, &mut warnings);
        let (prepared, slots) = text::prepare(&source, &xml, options, fonts.as_deref_mut(), &mut warnings, cancel)?;
        cancelled(cancel)?;
        let limit = options.limits.decompressed_bytes;
        let max_pixels = options.limits.pixels;
        let allowance = std::sync::atomic::AtomicU64::new(limit);
        let opt = usvg::Options {
            dpi: options.dpi,
            // usvg's default string resolver opens files, even with resources_dir=None.
            image_href_resolver: usvg::ImageHrefResolver {
                resolve_string: Box::new(|_, _| None),
                resolve_data: Box::new(move |mime, data, _| {
                    if data.len() as u64 > limit {
                        return None;
                    }
                    // Nested SVG/SVGZ images have their own expansion graph. They are deliberately
                    // excluded rather than calling usvg's unbounded recursive default resolver.
                    if !matches!(mime, "image/png" | "image/jpeg" | "image/jpg" | "image/webp") {
                        return None;
                    }
                    if cancel.load(Ordering::Relaxed) {
                        return None;
                    }
                    if let Some(png) = upright_png(&data, max_pixels, &allowance) {
                        return Some(usvg::ImageKind::PNG(std::sync::Arc::new(png)));
                    }
                    match mime {
                        "image/png" => Some(usvg::ImageKind::PNG(data)),
                        "image/webp" => Some(usvg::ImageKind::WEBP(data)),
                        _ => Some(usvg::ImageKind::JPEG(data)),
                    }
                }),
            },
            ..Default::default()
        };
        let normalized = usvg::Tree::from_str(&prepared, &opt).map_err(|e| ImportError::Invalid(e.to_string()))?;
        cancelled(cancel)?;
        tree::convert(&normalized, &xml, slots, options, fonts, cancel, warnings)
    }))
    .map_err(|_| ImportError::Invalid("SVG decoder rejected malformed data".into()))?
}

/// `data` re-encoded upright as PNG when its EXIF orientation turns or flips its pixels, so usvg
/// sizes and fits the image as it is shown (CSS `image-orientation: from-image`). usvg asks again
/// for every use of an image, so all turning shares one decode `allowance`. None when it needs no
/// turn or can't be turned within the limits: it is then handed on as stored, and the layer
/// conversion applies its own limits to it.
fn upright_png(data: &[u8], max_pixels: u64, allowance: &std::sync::atomic::AtomicU64) -> Option<Vec<u8>> {
    use image::ImageDecoder as _;
    let left = allowance.load(Ordering::Relaxed);
    let mut reader = image::ImageReader::new(std::io::Cursor::new(data)).with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(left);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().ok()?;
    let orientation = decoder.orientation().ok()?;
    let (w, h) = decoder.dimensions();
    let pixels = u64::from(w) * u64::from(h);
    // The decoded pixels and their turned copy.
    let bytes = pixels.saturating_mul(u64::from(decoder.color_type().bytes_per_pixel())).saturating_mul(2);
    if orientation == image::metadata::Orientation::NoTransforms || pixels > max_pixels || bytes > left {
        return None;
    }
    allowance.store(left - bytes, Ordering::Relaxed);
    let mut image = image::DynamicImage::from_decoder(decoder).ok()?;
    image.apply_orientation(orientation);
    let mut png = Vec::new();
    image.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).ok()?;
    Some(png)
}

pub(super) fn cancelled(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) { Err(ImportError::Cancelled) } else { Ok(()) }
}
pub(super) fn warn(warnings: &mut Vec<VectorWarning>, feature: &str, object: &str, message: &str) {
    // One warning per feature; preserve the first affected object's label for navigation.
    if !warnings.iter().any(|w| w.feature == feature) {
        warnings.push(VectorWarning { feature: feature.into(), object: (!object.is_empty()).then(|| object.into()), message: message.into() });
    }
}

/// Bounded SVG/SVGZ source decoding shared by Open, Place and clipboard routes.
pub fn source(bytes: &[u8], options: &ImportOptions) -> Result<String> {
    preflight::source(bytes, options)
}
/// Recognize the XML root within the bounded header; filenames do not select the decoder.
pub fn recognizes(bytes: &[u8]) -> bool {
    if bytes.starts_with(&[0x1f, 0x8b]) {
        return true;
    }
    let header = &bytes[..bytes.len().min(4096)];
    let header = match std::str::from_utf8(header) {
        Ok(header) => header,
        // The window may end inside a multi-byte character; any other invalid byte is not text.
        Err(e) if e.error_len().is_none() => std::str::from_utf8(&header[..e.valid_up_to()]).unwrap_or_default(),
        Err(_) => return false,
    };
    let header = header.trim_start_matches('\u{feff}').trim_start();
    if !header.starts_with('<') {
        return false;
    }
    let header = header.as_bytes();
    header.windows(4).any(|s| s == b"<svg")
}

#[cfg(test)]
mod sniff_regressions {
    #[test]
    fn raster_metadata_cannot_select_svg_decoder() {
        assert!(!super::recognizes(b"8BPS\0\x01metadata <svg>"));
        assert!(!super::recognizes(b"GIF89a<svg"));
        assert!(super::recognizes(b"<?xml version=\"1.0\"?><svg xmlns=\"http://www.w3.org/2000/svg\"/>"));
    }

    #[test]
    fn header_cut_inside_a_multibyte_character_still_recognizes_svg() {
        let mut svg = String::from("<svg xmlns=\"http://www.w3.org/2000/svg\"><desc>");
        svg.push_str(&"a".repeat(4095 - svg.len()));
        svg.push_str("\u{e9}</desc></svg>");
        assert!(!svg.is_char_boundary(4096));
        assert!(super::recognizes(svg.as_bytes()));
    }
}
