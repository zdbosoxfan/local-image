//! Export: encode a rendered image to JPEG / PNG / TIFF / WebP / AVIF (or copy the original / write a
//! DNG, each with the edits in XMP) in sRGB, Display P3, Adobe RGB
//! (1998) compatible, ProPhoto RGB or Rec. 2020 with an embedded ICC profile we generate from the
//! published primaries and curves, optional output sharpening and a JPEG file-size limit. Pure (bytes in, bytes out) so the desktop
//! app, CLI, MCP and the web build share it; writing the file is the caller's job.

use li_raster::Rgba8;
use li_raster::resample::ResampleChoice;
pub use lightcraft_codecs::TiffCompression;
use lightcraft_codecs::{ChromaSubsampling, EncodeImage, EncodeMeta, NamedSpace, Samples, encode, icc};
use lightcraft_meta::{DateTime, Gps, Metadata};
pub use lightcraft_pipeline::{DeepImage, DeepSamples, OutputDepth, OutputSpace};
use serde::{Deserialize, Serialize};

#[cfg(test)]
mod lanczos_tests;
mod options;
mod prepared;
#[cfg(test)]
mod tests;
mod watermark;

pub use options::*;
pub use prepared::*;
pub use watermark::*;

/// Unsharp mask on an 8-bit image encoded in `space` (separable box-blur approximation of a small
/// Gaussian). Only luma is sharpened, as Lightroom and Capture One do: sharpening each channel
/// pushes the channels of a coloured edge apart and leaves coloured fringes on neutral surfaces.
pub fn output_sharpen(img: &mut Rgba8, space: OutputSpace, target: SharpenFor, amount: SharpenAmount) {
    if !sharpens(img.width, img.height, target) {
        return;
    }
    let src: Vec<[f32; 3]> = img.data.iter().map(|p| [p[0], p[1], p[2]].map(f32::from)).collect();
    if let Some(dy) = unsharp_luma(img.width, img.height, &src, space.luma(), target, amount) {
        for ((p, s), d) in img.data.iter_mut().zip(&src).zip(dy) {
            let d = shift_within(*s, d, 255.0);
            for c in 0..3 {
                p[c] = (s[c] + d).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
}

/// [`output_sharpen`] on a high-bit-depth image. Float images are linear: their luminance is
/// sharpened by scaling each pixel, which keeps its chromaticity exactly.
pub fn output_sharpen_deep(img: &mut DeepImage, target: SharpenFor, amount: SharpenAmount) {
    let (w, h, luma) = (img.width, img.height, img.space.luma());
    if !sharpens(w, h, target) {
        return;
    }
    match &mut img.samples {
        DeepSamples::U16(v) => {
            let src: Vec<[f32; 3]> = v.as_chunks::<3>().0.iter().map(|c| c.map(f32::from)).collect();
            if let Some(dy) = unsharp_luma(w, h, &src, luma, target, amount) {
                for ((p, s), d) in v.as_chunks_mut::<3>().0.iter_mut().zip(&src).zip(dy) {
                    let d = shift_within(*s, d, 65535.0);
                    *p = std::array::from_fn(|c| (s[c] + d).round().clamp(0.0, 65535.0) as u16);
                }
            }
        }
        DeepSamples::F32(v) => {
            let src: Vec<[f32; 3]> = v.as_chunks::<3>().0.to_vec();
            if let Some(dy) = unsharp_luma(w, h, &src, luma, target, amount) {
                for ((p, s), d) in v.as_chunks_mut::<3>().0.iter_mut().zip(&src).zip(dy) {
                    let y = dot(luma, *s);
                    let gain = (y + d).max(0.0) / y.max(1e-6);
                    *p = s.map(|c| (c * gain).max(0.0));
                }
            }
        }
    }
}

/// Whether output sharpening for `target` changes a `w × h` image.
fn sharpens(w: usize, h: usize, target: SharpenFor) -> bool {
    target != SharpenFor::None && w >= 3 && h >= 3
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// `delta` limited so that adding it to every channel of `rgb` keeps them within `0..=max`: the
/// channels move together, so hue and the differences between them survive the clamp.
fn shift_within(rgb: [f32; 3], delta: f32, max: f32) -> f32 {
    let (lo, hi) = (rgb[0].min(rgb[1]).min(rgb[2]), rgb[0].max(rgb[1]).max(rgb[2]));
    delta.min(max - hi).max(-lo)
}

/// The unsharp mask's change to the luma (weights `luma`) of each pixel of `src` (`w × h`), or
/// `None` without a target.
fn unsharp_luma(w: usize, h: usize, src: &[[f32; 3]], luma: [f32; 3], target: SharpenFor, amount: SharpenAmount) -> Option<Vec<f32>> {
    let (radius, base) = match target {
        SharpenFor::None => return None,
        SharpenFor::Screen => (1usize, 0.35f32),
        SharpenFor::Matte => (2, 0.6),
        SharpenFor::Glossy => (1, 0.5),
    };
    let k = base
        * match amount {
            SharpenAmount::Low => 0.6,
            SharpenAmount::Standard => 1.0,
            SharpenAmount::High => 1.5,
        };
    let r = radius as isize;
    let box_pass = |inp: &[f32], horizontal: bool| -> Vec<f32> {
        let mut out = vec![0.0; inp.len()];
        // each output pixel is computed on its own, so the bits don't depend on how rows are split
        li_raster::par_rows(&mut out, w, |y, row| {
            for (x, o) in row.iter_mut().enumerate() {
                let mut acc = 0.0f32;
                for d in -r..=r {
                    let (sx, sy) = if horizontal {
                        ((x as isize + d).clamp(0, w as isize - 1) as usize, y)
                    } else {
                        (x, (y as isize + d).clamp(0, h as isize - 1) as usize)
                    };
                    acc += inp[sy * w + sx];
                }
                *o = acc / (2 * r + 1) as f32;
            }
        });
        out
    };
    let y: Vec<f32> = src.iter().map(|p| dot(luma, *p)).collect();
    let blur = box_pass(&box_pass(&y, true), false);
    Some(y.iter().zip(&blur).map(|(y, b)| (y - b) * k).collect())
}

/// Encode a rendered display-referred image according to `o` (its pixels must already be in
/// `o.effective_space()`). Resizing to `long_edge` is the
/// caller's job (render at that size); sharpening is applied here.
pub fn encode_image(img: &Rgba8, o: &ExportOptions) -> Result<Vec<u8>, String> {
    encode_with_metadata(img, o, None)
}

/// Like [`encode_image`], embedding `meta` (already filtered by the policy) as EXIF + XMP.
pub fn encode_with_metadata(img: &Rgba8, o: &ExportOptions, meta: Option<&Metadata>) -> Result<Vec<u8>, String> {
    let mut img = img.clone();
    let space = o.effective_space();
    output_sharpen(&mut img, space, o.sharpen, o.sharpen_amount);
    if let Some(wm) = &o.watermark {
        let wm = Watermark { color: srgb8_in(space, wm.color), target: Some(space), ..wm.clone() };
        draw_watermark(&mut img, &wm);
    }
    let profile = icc::write_named(named_space(space));
    let exif = meta.map(lightcraft_meta::write_exif);
    let xmp = meta.map(|m| lightcraft_meta::write_xmp(m, None));
    let meta = EncodeMeta { icc: Some(&profile), exif: exif.as_deref(), xmp: xmp.as_deref(), ppi: Some(o.ppi) };
    let (width, height) = (img.width as u32, img.height as u32);
    let (channels, samples) = packed_samples(img);
    let e = EncodeImage::new(width, height, channels, Samples::U8(&samples));
    let r = match o.format {
        ExportFormat::Jpeg => {
            // 4:4:4 normally; 4:2:0 when targeting a file size (much smaller at equal visual quality).
            let sub = if o.limit_kb.is_some() { ChromaSubsampling::S420 } else { o.jpeg_chroma.unwrap_or(ChromaSubsampling::S444) };
            let jpeg = |q: u8| encode::encode_jpeg(&e, q, sub, &meta);
            match o.limit_kb {
                Some(kb) => {
                    let limit = kb as usize * 1024;
                    // Binary search for the highest quality that fits.
                    let (mut lo, mut hi) = (1u8, o.quality);
                    let mut best = None;
                    while lo <= hi {
                        let mid = lo + (hi - lo) / 2;
                        let b = jpeg(mid).map_err(|e| e.to_string())?;
                        if b.len() <= limit {
                            best = Some(b);
                            lo = mid + 1;
                        } else if mid == 1 {
                            break;
                        } else {
                            hi = mid - 1;
                        }
                    }
                    return best.ok_or_else(|| format!("cannot fit within {kb} KB"));
                }
                None => jpeg(o.quality),
            }
        }
        ExportFormat::Png => encode::encode_png(&e, &meta),
        ExportFormat::Tiff => encode::encode_tiff(&e, o.tiff_compression, &meta),
        ExportFormat::Webp => encode::encode_webp_lossless(&e, &meta),
        ExportFormat::Avif => encode::encode_avif(&e, o.quality, 8, &meta),
        f @ (ExportFormat::Original | ExportFormat::Dng) => return Err(format!("{f:?} export does not encode pixels")),
    };
    r.map_err(|e| e.to_string())
}

/// `img`'s samples for the encoder: RGB when every pixel is opaque (as every render is), so 8-bit
/// TIFF, PNG and WebP files carry no alpha channel that print labs and preflight checks flag;
/// RGBA otherwise. Packed in place, without a second copy of the image.
fn packed_samples(img: Rgba8) -> (u8, Vec<u8>) {
    let opaque = img.data.iter().all(|p| p[3] == 255);
    let mut bytes = img.data.into_flattened();
    if !opaque {
        return (4, bytes);
    }
    let n = bytes.len() / 4;
    for i in 0..n {
        bytes.copy_within(4 * i..4 * i + 3, 3 * i);
    }
    bytes.truncate(3 * n);
    (3, bytes)
}

/// The codecs' name of an output space (for its ICC profile).
pub fn named_space(s: OutputSpace) -> NamedSpace {
    match s {
        OutputSpace::Srgb => NamedSpace::Srgb,
        OutputSpace::DisplayP3 => NamedSpace::DisplayP3,
        OutputSpace::AdobeRgb => NamedSpace::AdobeRgb,
        OutputSpace::ProPhoto => NamedSpace::ProPhoto,
        OutputSpace::Rec2020 => NamedSpace::Rec2020,
    }
}

/// An 8-bit sRGB colour expressed in `space` (encoded with its curve).
pub fn srgb8_in(space: OutputSpace, c: [u8; 3]) -> [u8; 3] {
    if space == OutputSpace::Srgb {
        return c;
    }
    let lin = c.map(li_color::transfer::decode_srgb8);
    let m = li_color::SRGB.to_space(&space.rgb_space()).to_f32();
    let t = space.trc();
    std::array::from_fn(|i| {
        let v = m[i][0] * lin[0] + m[i][1] * lin[1] + m[i][2] * lin[2];
        (t.encode(v) * 255.0 + 0.5) as u8
    })
}

/// Encode a render according to `o`: its high-bit-depth samples when it has them (16-bit PNG/TIFF,
/// 10-bit AVIF, 32-bit float linear TIFF), else its 8-bit image.
pub fn encode_rendered(r: &lightcraft_pipeline::Rendered, o: &ExportOptions, meta: Option<&Metadata>) -> Result<Vec<u8>, String> {
    if let Some(source) = &o.source_encoding {
        return encode_in_source_space(r, o, source, meta);
    }
    match &r.deep {
        Some(d) if o.effective_depth() != OutputDepth::U8 => encode_deep(d, o, meta),
        _ => encode_with_metadata(&r.image, o, meta),
    }
}

/// The render still uses the export pipeline, delivered as linear Rec.2020 floats to avoid
/// an 8-bit/sRGB intermediate. Convert those pixels back to the original profile's primaries
/// and per-channel curves before encoding, including nonstandard RGB matrix/TRC profiles.
fn encode_in_source_space(
    r: &lightcraft_pipeline::Rendered,
    o: &ExportOptions,
    source: &SourceEncoding,
    meta: Option<&Metadata>,
) -> Result<Vec<u8>, String> {
    let deep = r.deep.as_ref().ok_or("source-profile export needs a float render")?;
    let DeepSamples::F32(samples) = &deep.samples else { return Err("source-profile export needs linear floats".into()) };
    let matrix = source.space.to_working().inverse().ok_or("the original's colour matrix is singular")?;
    let curves = source.space.trc.as_ref().ok_or("the original's encoding curves are unknown")?;
    let mut converted = Vec::with_capacity(samples.len());
    let depth = o.effective_depth();
    let float = depth == OutputDepth::F32Linear;
    for pixel in samples.as_chunks::<3>().0 {
        let linear = matrix.apply([pixel[0] as f64, pixel[1] as f64, pixel[2] as f64]);
        for (i, value) in linear.into_iter().enumerate() {
            let encoded = curves[i].from_linear(value as f32);
            converted.push(if float { encoded } else { encoded.clamp(0.0, 1.0) });
        }
    }
    let exif = meta.map(lightcraft_meta::write_exif);
    let xmp = meta.map(|m| lightcraft_meta::write_xmp(m, None));
    let meta = EncodeMeta { icc: Some(&source.profile), exif: exif.as_deref(), xmp: xmp.as_deref(), ppi: Some(o.ppi) };
    let u16s;
    let u8s;
    let samples = if float {
        Samples::F32(&converted)
    } else if depth == OutputDepth::U16 {
        u16s = converted.iter().map(|v| (v * 65535.0 + 0.5) as u16).collect::<Vec<_>>();
        Samples::U16(&u16s)
    } else {
        u8s = converted.iter().map(|v| (v * 255.0 + 0.5) as u8).collect::<Vec<_>>();
        Samples::U8(&u8s)
    };
    let image = EncodeImage::new(deep.width as u32, deep.height as u32, 3, samples);
    match o.format {
        ExportFormat::Jpeg => encode::encode_jpeg(&image, o.quality, o.jpeg_chroma.unwrap_or(ChromaSubsampling::S444), &meta),
        ExportFormat::Png => encode::encode_png(&image, &meta),
        ExportFormat::Tiff => encode::encode_tiff(&image, o.tiff_compression, &meta),
        ExportFormat::Webp => encode::encode_webp_lossless(&image, &meta),
        _ => return Err("this format cannot preserve the original colour profile".into()),
    }
    .map_err(|e| e.to_string())
}

/// Encode a high-bit-depth image (see [`encode_rendered`]).
pub fn encode_deep(img: &DeepImage, o: &ExportOptions, meta: Option<&Metadata>) -> Result<Vec<u8>, String> {
    let mut img = std::borrow::Cow::Borrowed(img);
    if sharpens(img.width, img.height, o.sharpen) {
        output_sharpen_deep(img.to_mut(), o.sharpen, o.sharpen_amount);
    }
    if let Some(wm) = &o.watermark {
        let wm = Watermark { color: srgb8_in(img.space, wm.color), target: Some(img.space), ..wm.clone() };
        draw_watermark_deep(img.to_mut(), &wm);
    }
    let profile = match img.samples {
        DeepSamples::F32(_) => icc::write_matrix_trc(&img.space.rgb_space(), &lightcraft_codecs::Trc::Linear),
        DeepSamples::U16(_) => icc::write_named(named_space(img.space)),
    };
    let exif = meta.map(lightcraft_meta::write_exif);
    let xmp = meta.map(|m| lightcraft_meta::write_xmp(m, None));
    let meta = EncodeMeta { icc: Some(&profile), exif: exif.as_deref(), xmp: xmp.as_deref(), ppi: Some(o.ppi) };
    let (w, h) = (img.width as u32, img.height as u32);
    let e = match &img.samples {
        DeepSamples::U16(v) => EncodeImage::new(w, h, 3, Samples::U16(v)),
        DeepSamples::F32(v) => EncodeImage::new(w, h, 3, Samples::F32(v)),
    };
    let r = match o.format {
        ExportFormat::Png => encode::encode_png(&e, &meta),
        ExportFormat::Tiff => encode::encode_tiff(&e, o.tiff_compression, &meta),
        ExportFormat::Avif => encode::encode_avif(&e, o.quality, 8, &meta),
        f => return Err(format!("{f:?} export is 8-bit only")),
    };
    r.map_err(|e| e.to_string())
}

/// Parse a shutter speed such as `1/250`, `0.5` or `2"` into seconds.
fn parse_shutter(s: &str) -> Option<f64> {
    let s = s.trim().trim_end_matches(['s', '"']).trim();
    match s.split_once('/') {
        Some((n, d)) => Some(n.trim().parse::<f64>().ok()? / d.trim().parse::<f64>().ok()?),
        None => s.parse().ok(),
    }
    .filter(|v: &f64| v.is_finite() && *v > 0.0)
}

/// The metadata to embed for `photo` under `o.metadata` / `o.remove_location`. `None` = embed nothing.
pub fn export_metadata(photo: &lightcraft_catalog::Photo, o: &ExportOptions) -> Option<Metadata> {
    let m = &photo.meta;
    let text = |s: &str| (!s.trim().is_empty()).then(|| s.to_string());
    // copyright info (also under "copyright only"): notice, creator, status, usage terms, info URL
    let mut out = Metadata {
        copyright: text(&m.copyright),
        copyright_marked: m.copyright_status.marked(),
        usage_terms: text(&m.usage_terms),
        copyright_url: text(&m.copyright_url),
        artist: text(&m.creator),
        creators: m.creators.clone(),
        software: Some("Local Image".into()),
        ..Default::default()
    };
    match o.metadata {
        MetadataPolicy::None => return None,
        MetadataPolicy::Copyright => return Some(out),
        MetadataPolicy::All | MetadataPolicy::AllExceptCamera => {}
    }
    out.title = text(&m.title);
    out.caption = text(&m.caption);
    out.alt_text = text(&m.alt_text);
    out.extended_description = text(&m.extended_description);
    if !o.remove_location {
        out.sublocation = text(&m.location);
        out.city = text(&m.city);
        out.state = text(&m.state);
        out.country = text(&m.country);
    }
    out.keywords = m.keywords.clone();
    if o.include_people_names {
        add_people_keywords(&mut out.keywords, &m.regions);
    }
    out.capture_time = photo.captured.as_deref().and_then(DateTime::parse_iso);
    out.rating = (photo.rating > 0).then_some(photo.rating as i8);
    // Pixels are exported upright: orientation is baked in.
    out.orientation = Some(lightcraft_meta::Orientation::Normal);
    if !o.remove_location {
        out.gps = m.gps.map(|(latitude, longitude)| Gps { latitude, longitude, altitude: None });
    }
    if o.metadata == MetadataPolicy::All {
        out.serial_number = m.serial_number.clone();
        out.sony = m.sony.clone();
        // All DJI telemetry may reveal location, including retained RTK/custom properties.
        // The existing Remove Location control must also suppress that namespace.
        if !o.remove_location {
            out.dji = m.dji.clone();
        }
        // `camera` is maker and model together: Exif keeps them apart, and a photo from before
        // the maker was read keeps the whole string as its Model
        out.make = text(&m.make);
        out.model = text(m.camera.strip_prefix(m.make.as_str()).and_then(|rest| rest.strip_prefix(' ')).unwrap_or(&m.camera));
        out.lens_make = text(&m.lens_make);
        out.lens_model = text(&m.lens);
        out.focal_length = m.focal_mm.map(f64::from);
        out.f_number = m.aperture.map(f64::from);
        out.exposure_time = parse_shutter(&m.shutter);
        out.iso = m.iso;
    }
    Some(out)
}

/// Names leave the face store only as explicit export metadata; never include IDs or vectors.
fn add_people_keywords(keywords: &mut Vec<String>, regions: &[lightcraft_meta::Region]) {
    for name in regions
        .iter()
        .filter(|r| r.kind == lightcraft_meta::RegionKind::Face)
        .filter_map(|r| r.name.as_deref())
        .map(str::trim)
        .filter(|n| !n.is_empty())
    {
        let keyword = format!("People|{name}");
        if !keywords.iter().any(|k| k.eq_ignore_ascii_case(&keyword)) {
            keywords.push(keyword);
        }
    }
}

/// One exported file.
pub struct Exported {
    pub file_name: String,
    pub bytes: Vec<u8>,
    pub width: usize,
    pub height: usize,
    /// Files written next to it, named like it with another extension: `(extension, bytes)` (the
    /// XMP sidecar of an `Original` export).
    pub sidecars: Vec<(&'static str, Vec<u8>)>,
}

/// Output size of photo `p` under `o` (its cropped full size when `o.resize` is `None`).
pub fn output_size(p: &lightcraft_catalog::Photo, o: &ExportOptions) -> (usize, usize) {
    let (w, h) = lightcraft_pipeline::native_output_size(p.width.max(1) as usize, p.height.max(1) as usize, &p.develop);
    match &o.resize {
        Some(r) => r.apply(w, h),
        None => ((w.round() as usize).max(1), (h.round() as usize).max(1)),
    }
}

/// Render photo `id` at the requested size and encode it (or copy / convert its original for
/// [`ExportFormat::Original`] / [`ExportFormat::Dng`]).
pub fn export_photo(session: &mut crate::Session, id: lightcraft_catalog::PhotoId, o: &ExportOptions, seq: usize) -> Result<Exported, String> {
    prepare_export(session, id, o, seq)?.run()
}

/// How an exported DNG stores its raw data.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DngCompression {
    /// Lossless JPEG (the usual DNG compression).
    #[default]
    Lossless,
    /// Deflate (zip) tiles with prediction.
    Deflate,
    Uncompressed,
}

/// The destination of a batch: a folder (with `ExportOptions::subfolder` and the conflict policy
/// applied to each file together with its sidecars), or one exact file path (single photo; an
/// ordinary file already there is replaced). Either way a catalogued original (or its sidecar)
/// is never written over: see [`crate::originals`].
#[derive(Clone, Debug, Default)]
pub struct Destination {
    pub dir: String,
    pub exact: Option<String>,
}

/// A subfolder that stays inside the destination folder: `\`, `:` and NUL become `_` (no drive,
/// root or Windows separator) and empty, `.` and `..` parts are dropped; `a/b` still nests. Applied
/// where the folder is used, so presets and the Export dialog's field are covered too.
pub(crate) fn clean_subfolder(s: &str) -> String {
    let s = s.trim().replace(['\\', ':', '\0'], "_");
    s.split('/').map(str::trim).filter(|p| !p.is_empty() && *p != "." && *p != "..").collect::<Vec<_>>().join("/")
}

/// Where each of `ids` would be exported to under `o` and `to`, before any conflict policy:
/// the folder ([`ExportOptions::same_folder`]: the photo's own; plus the subfolder) and the file
/// name ([`ExportOptions::file_name_for`]). `None` for a photo with no folder of its own. Used to
/// preview names and to ask about existing files before an export starts.
pub fn planned_paths(
    catalog: &lightcraft_catalog::Catalog,
    ids: &[lightcraft_catalog::PhotoId],
    o: &ExportOptions,
    to: &Destination,
) -> Vec<Option<String>> {
    let join = |a: &str, b: &str| if a.is_empty() { b.to_string() } else { format!("{}/{b}", a.trim_end_matches('/')) };
    let sub = clean_subfolder(&o.subfolder);
    let in_sub = |d: &str| if sub.is_empty() { d.to_string() } else { join(d, &sub) };
    ids.iter()
        .enumerate()
        .map(|(i, id)| {
            let p = catalog.photo(*id)?;
            if let Some(exact) = to.exact.as_deref().filter(|_| ids.len() == 1) {
                return Some(exact.to_string());
            }
            let dir = match (&p.source, o.same_folder) {
                (_, false) => in_sub(&to.dir),
                (lightcraft_catalog::Source::File { path }, true) => in_sub(&std::path::Path::new(path).parent()?.to_string_lossy()),
                (lightcraft_catalog::Source::Demo { .. }, true) => return None,
            };
            Some(join(&dir, &o.file_name_for(p, i + 1)))
        })
        .collect()
}

/// Whether the export folder `dir` is gone (renamed, or on a drive that isn't connected). An error
/// when it can't be checked or is no folder. A stalled network share keeps the caller waiting.
pub fn folder_is_missing(dir: &str) -> Result<bool, String> {
    use std::io::ErrorKind;
    match std::fs::metadata(dir) {
        Ok(m) if m.is_dir() => Ok(false),
        Ok(_) => Err(format!("{dir}: {}", std::io::Error::from(ErrorKind::NotADirectory))),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(true),
        Err(e) => Err(format!("{dir}: {e}")),
    }
}

/// Export `ids` in order ([`prepare_batch`] + [`run_batch`]), stopping at the first error.
pub fn export_batch(
    session: &mut crate::Session,
    ids: &[lightcraft_catalog::PhotoId],
    o: &ExportOptions,
    to: &Destination,
    write: &mut dyn FnMut(&str, &[u8]) -> Result<(), String>,
    exists: &dyn Fn(&str) -> bool,
) -> Result<Vec<serde_json::Value>, String> {
    let items = prepare_batch(session, ids, o)?;
    run_batch(items, o, to, write, exists, true, &mut |_, _| true)
}

/// Write an exported or rendered file on disk: its folder is created if needed, and the file is
/// replaced atomically ([`li_fs::write_atomic_nosync`]: a temp file
/// renamed into place), so a failure part-way leaves any previous file intact and no truncated
/// one. Not synced to disk (issue #134): an export can always be made again from the original.
/// The native writer behind exports, renders and screenshots (app, CLI, MCP).
pub fn write_file(path: &str, bytes: &[u8]) -> Result<(), String> {
    write_with(path, bytes, false)
}

/// [`write_file`], synced to disk: for a written file that becomes a library photo (Edit a Copy)
/// and so can't simply be exported again once the catalog points at it.
pub fn write_file_durable(path: &str, bytes: &[u8]) -> Result<(), String> {
    write_with(path, bytes, true)
}

fn write_with(path: &str, bytes: &[u8], durable: bool) -> Result<(), String> {
    use li_fs::{write_atomic, write_atomic_nosync};
    let p = std::path::Path::new(path);
    if let Some(dir) = p.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    if durable { write_atomic(p, bytes) } else { write_atomic_nosync(p, bytes) }.map_err(|e| format!("{path}: {e}"))
}

/// Resize a full-size export render to `size` with `kernel` — the editor's Image Size engine
/// (`li-raster` f64 taps, edges repeated; Preserve Details' enlargement sharpening from
/// `photocraft-algo`). Enlargements resize the render's own encoding (display-encoded for
/// 8/16-bit, linear for 32-bit float), as the editor resizes a document of that depth. Reductions
/// average in linear light, as the renderer's own scaling does ([`reduce_linear`]; 32-bit float
/// is linear already), with each sample held to its footprint ([`hold_to_footprint`]) so 16-bit
/// and 32-bit exports agree beside bright windows. 8-bit results are dithered like the Develop
/// renderer's own 8-bit output; `deep` is kept only when the export wants it.
pub(crate) fn resample_rendered(r: &mut lightcraft_pipeline::Rendered, kernel: ResampleChoice, size: (usize, usize), keep_deep: bool) {
    let (w, h) = (size.0.max(1), size.1.max(1));
    let (sw, sh) = r.deep.as_ref().map_or((r.image.width, r.image.height), |d| (d.width, d.height));
    if (sw, sh) == (w, h) || sw == 0 || sh == 0 {
        return;
    }
    let enlarging = w * h > sw * sh;
    let filter = kernel.resolve(enlarging);
    let space = r.deep.as_ref().map(|d| d.space);
    let linear = matches!(r.deep.as_ref().map(|d| &d.samples), Some(DeepSamples::F32(_)));
    let out = match r.deep.as_mut().map(|d| (&mut d.samples, d.space)) {
        Some((DeepSamples::U16(v), space)) if !enlarging => reduce_linear(std::mem::take(v), (sw, sh), (w, h), filter, space),
        Some((DeepSamples::U16(v), _)) => enlarge(v, (sw, sh), (w, h), filter),
        Some((DeepSamples::F32(v), _)) if !enlarging => {
            let mut out = li_raster::resample::resize_interleaved(v, sw, sh, 3, false, w, h, filter);
            hold_to_footprint(&mut out, |i| v[i], (sw, sh), (w, h));
            out
        }
        Some((DeepSamples::F32(v), _)) => enlarge(v, (sw, sh), (w, h), filter),
        None => {
            let rgb: Vec<u8> = r.image.data.iter().flat_map(|p| [p[0], p[1], p[2]]).collect();
            if enlarging {
                enlarge(&rgb, (sw, sh), (w, h), filter)
            } else {
                li_raster::resample::resize_interleaved(&rgb, sw, sh, 3, false, w, h, filter)
            }
        }
    };
    let deep = space.map(|space| DeepImage {
        width: w,
        height: h,
        space,
        samples: if linear {
            DeepSamples::F32(out.clone())
        } else {
            DeepSamples::U16(out.iter().map(|v| (v.clamp(0.0, 1.0) * 65535.0).round() as u16).collect())
        },
    });
    r.image = match (&deep, linear) {
        (Some(d), true) => d.to_rgba8(),
        _ => {
            let mut img = Rgba8::new(w, h);
            for (i, (p, c)) in img.data.iter_mut().zip(out.as_chunks::<3>().0).enumerate() {
                let (x, y) = (i % w, i / w);
                *p = [
                    lightcraft_pipeline::finish::dither8(c[0], x, y, 0),
                    lightcraft_pipeline::finish::dither8(c[1], x, y, 1),
                    lightcraft_pipeline::finish::dither8(c[2], x, y, 2),
                    255,
                ];
            }
            img
        }
    };
    r.deep = deep.filter(|_| keep_deep);
}

/// A reduction of RGB samples `v` (`from`, display-encoded with `space`'s curve) to `to` in linear
/// light, returned display-encoded: averaging encoded values would darken fine bright detail such
/// as lit window grids at dusk. Each output sample is held within the range of the source pixels
/// its output pixel covers, which keeps the mean of fine detail but stops the kernel's ringing
/// from digging dark halos beside bright windows (unclamped, it does in linear light).
fn reduce_linear(v: Vec<u16>, from: (usize, usize), to: (usize, usize), filter: li_raster::resample::Resample, space: OutputSpace) -> Vec<f32> {
    fn run<const S: usize>(v: Vec<u16>, from: (usize, usize), to: (usize, usize), filter: li_raster::resample::Resample) -> Vec<f32> {
        use li_raster::resample::Sample;
        let src: Vec<Linear16<S>> = v.into_iter().map(Linear16).collect();
        let mut out = li_raster::resample::resize_interleaved(&src, from.0, from.1, 3, false, to.0, to.1, filter);
        hold_to_footprint(&mut out, |i| src[i].to_f32(), from, to);
        out
    }
    let mut out = match OutputSpace::ALL.iter().position(|s| *s == space) {
        Some(0) => run::<0>(v, from, to, filter),
        Some(1) => run::<1>(v, from, to, filter),
        Some(2) => run::<2>(v, from, to, filter),
        Some(3) => run::<3>(v, from, to, filter),
        _ => run::<4>(v, from, to, filter),
    };
    let trc = space.trc();
    for o in &mut out {
        *o = trc.encode(*o);
    }
    out
}

/// A 16-bit sample display-encoded with the curve of `OutputSpace::ALL[S]`, read in linear light.
#[derive(Clone, Copy)]
struct Linear16<const S: usize>(u16);

impl<const S: usize> li_raster::resample::Sample for Linear16<S> {
    #[inline]
    fn to_f32(self) -> f32 {
        static LINEAR: [std::sync::OnceLock<Vec<f32>>; 5] = [const { std::sync::OnceLock::new() }; 5];
        let lut = LINEAR[S].get_or_init(|| {
            let trc = OutputSpace::ALL[S].trc();
            (0..=u16::MAX).map(|v| trc.decode(f32::from(v) / 65535.0)).collect()
        });
        lut[usize::from(self.0)]
    }
}

/// Hold each sample of `out` (`to`, RGB) within the range of the samples of `src` (`from`, RGB,
/// read through `at`) of the source pixels its output pixel covers.
fn hold_to_footprint(out: &mut [f32], at: impl Fn(usize) -> f32 + Sync, from: (usize, usize), to: (usize, usize)) {
    use rayon::prelude::*;
    let span = |o: usize, n_out: usize, n_in: usize| {
        let lo = o * n_in / n_out;
        lo..((o + 1) * n_in).div_ceil(n_out).clamp(lo + 1, n_in)
    };
    let cols: Vec<_> = (0..to.0).map(|x| span(x, to.0, from.0)).collect();
    out.par_chunks_mut(to.0 * 3).enumerate().for_each(|(oy, row)| {
        let mut range = vec![[(f32::INFINITY, f32::NEG_INFINITY); 3]; to.0];
        for sy in span(oy, to.1, from.1) {
            for (r, xs) in range.iter_mut().zip(&cols) {
                for sx in xs.clone() {
                    let i = (sy * from.0 + sx) * 3;
                    for (c, r) in r.iter_mut().enumerate() {
                        let v = at(i + c);
                        *r = (r.0.min(v), r.1.max(v));
                    }
                }
            }
        }
        for (px, r) in row.as_chunks_mut::<3>().0.iter_mut().zip(&range) {
            for (v, (lo, hi)) in px.iter_mut().zip(r) {
                *v = v.max(*lo).min(*hi);
            }
        }
    });
}

/// An enlargement of RGB samples `v` (`from`) to `to`, with Preserve Details' sharpening when that
/// is the `filter` (`photocraft-algo`, as Image Size does).
fn enlarge<S: li_raster::resample::Sample>(v: &[S], from: (usize, usize), to: (usize, usize), filter: li_raster::resample::Resample) -> Vec<f32> {
    use photocraft_doc::{ColorMode, PixelFormat, SampleType, Surface};
    let rgb = li_raster::resample::resize_interleaved(v, from.0, from.1, 3, false, to.0, to.1, filter);
    if filter != li_raster::resample::Resample::PreserveDetails {
        return rgb;
    }
    let rect = |size: (usize, usize)| photocraft_geom::Rect::new(0, 0, size.0 as i32, size.1 as i32);
    let surface = |r: photocraft_geom::Rect, rgb: Vec<f32>| {
        let mut s = Surface::new(PixelFormat::new(ColorMode::Rgb, SampleType::F32, false));
        s.write_region(r, &rgb);
        s
    };
    let (src_rect, dst) = (rect(from), rect(to));
    let src = surface(src_rect, v.iter().map(|v| v.to_f32()).collect());
    let (sx, sy) = (to.0 as f64 / from.0 as f64, to.1 as f64 / from.1 as f64);
    photocraft_algo::resample::preserve_details_sharpen(surface(dst, rgb), &src, sx, sy, Some(src_rect), dst).read_region(dst)
}

/// The model's sRGB8 output in the export's primaries, curve and container depth (restoration has
/// 8-bit source precision even in 16/32-bit exports). 8-bit results in another space are dithered
/// like the renderer's own 8-bit output, as a second rounding through another curve would merge
/// and skip levels; sRGB 8-bit stays exactly what the model returned.
fn enhanced_samples(image: &mut Rgba8, opts: &ExportOptions) -> Option<DeepImage> {
    let (space, depth) = if opts.source_encoding.is_some() {
        (OutputSpace::Rec2020, OutputDepth::F32Linear)
    } else {
        (opts.effective_space(), opts.effective_depth())
    };
    let matrix = li_color::SRGB.to_space(&space.rgb_space());
    let trc = space.trc();
    let mut values = Vec::with_capacity(image.data.len() * 3);
    let linear = depth == OutputDepth::F32Linear;
    let width = image.width.max(1);
    for (i, pixel) in image.data.iter_mut().enumerate() {
        let rgb = matrix.apply([pixel[0], pixel[1], pixel[2]].map(|v| li_color::transfer::decode_srgb8(v) as f64));
        for c in 0..3 {
            let encoded = trc.encode(rgb[c] as f32).clamp(0.0, 1.0);
            values.push(if linear { rgb[c] as f32 } else { encoded });
            if space != OutputSpace::Srgb {
                pixel[c] = lightcraft_pipeline::finish::dither8(encoded, i % width, i / width, c);
            }
        }
    }
    let samples = match depth {
        OutputDepth::U8 => return None,
        OutputDepth::U16 => DeepSamples::U16(values.into_iter().map(|v| (v * 65535.0).round() as u16).collect()),
        OutputDepth::F32Linear => DeepSamples::F32(values),
    };
    Some(DeepImage { width: image.width, height: image.height, space, samples })
}

/// The path of the sidecar with extension `ext` of the exported file `main`.
fn sidecar_path(main: &str, ext: &str) -> String {
    std::path::Path::new(main).with_extension(ext).to_string_lossy().to_string()
}

/// `path` in one case and one Unicode form, so names that differ only in letter case (`Sunset.jpg`,
/// `sunset.jpg`) or in how an accent is encoded (a composed `é`, or `e` and a combining accent) share
/// it. Upper case: lower case tells the Greek final sigma apart (`Φως`, `ΦΩΣ` → `φως`, `φωσ`). Lower
/// case first: some letters are upper case already and still fold to another one, as a disk folds
/// them (`ϴ` and `θ`, `ẞ` and `ß`). Decomposed before the case change, so canonically equivalent
/// names give one key. Wider than a disk's own folding, which only costs a same-file question.
pub(crate) fn fold_key(path: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    path.nfd().collect::<String>().to_lowercase().to_uppercase().nfd().collect()
}

/// Run prepared exports in order: pick each one's path, and hand the bytes (and sidecars) to
/// `write`. `exists` tells whether a path is taken. The conflict policy applies to a file and its
/// sidecars as one: with Unique both get the same free name, with Skip the photo is skipped when
/// either is taken. Two files of the batch with the same name both get written, the later one
/// numbered, whatever the policy: Overwrite and Skip are for files that were already there. The
/// same goes for two names that differ only in letter case or Unicode form where the disk says they
/// are one file (`Sunset.jpg` and `sunset.jpg` on a disk that doesn't tell case apart, a composed
/// and a decomposed `Café.jpg` on APFS). A path that is a catalogued original (or its sidecar) is
/// refused whatever the policy.
/// `progress(done, next file)` is called before each file; returning false cancels the rest. A
/// photo Smart Sort puts in several folders is rendered once and written to all of them together,
/// so a cancelled sort leaves each folder partly filled rather than the first ones complete.
/// Returns one JSON object per file, in the order of `items`: `{path, photo, width, height, bytes,
/// sidecars, warnings?}` (warnings: [`PreparedExport::warnings`]),
/// `{skipped: path}` or (unless `stop_on_error`) `{photo, file, error}`.
pub fn run_batch(
    items: Vec<PreparedExport>,
    o: &ExportOptions,
    to: &Destination,
    write: &mut dyn FnMut(&str, &[u8]) -> Result<(), String>,
    exists: &dyn Fn(&str) -> bool,
    stop_on_error: bool,
    progress: &mut dyn FnMut(usize, &str) -> bool,
) -> Result<Vec<serde_json::Value>, String> {
    run_batch_with_ctl(items, o, to, write, exists, stop_on_error, progress, &lightcraft_sysmem::JobCtl::new())
}

/// The background export uses this control for cancellation within a restoration tile/job.
///
/// The batch runs as an ordered pipeline: a feeder admits photos in
/// order, each with a heavy-job permit sized from its pixels ([`lightcraft_sysmem::heavy_jobs`]),
/// render threads develop them (the GPU one at a time), encode threads encode them, and this
/// thread names, checks and writes them strictly in that order (`progress`, conflict handling,
/// the originals guard and `write` stay here). Stage threads are plain OS threads in the Utility
/// class joined by bounded channels; rayon is only used inside a stage. How many photos are in
/// flight comes from the compute profile and the free memory, never a constant.
pub fn run_batch_with_ctl(
    items: Vec<PreparedExport>,
    o: &ExportOptions,
    to: &Destination,
    write: &mut dyn FnMut(&str, &[u8]) -> Result<(), String>,
    exists: &dyn Fn(&str) -> bool,
    stop_on_error: bool,
    progress: &mut dyn FnMut(usize, &str) -> bool,
    ctl: &lightcraft_sysmem::JobCtl,
) -> Result<Vec<serde_json::Value>, String> {
    let permits = lightcraft_sysmem::heavy_jobs();
    let shape = pipeline::Shape::auto(items.len(), permits.max_jobs(), lightcraft_sysmem::profile().threads);
    run_batch_shaped(items, o, to, write, exists, stop_on_error, progress, ctl, permits, shape)
}

/// What the write stage does at one position of a batch.
enum Slot {
    /// Rendered by the pipeline, written into `dir`.
    Run { dir: String, has_subfolder: bool },
    /// Reported as this photo's error (or ends the batch with `stop_on_error`).
    Fail(String),
    /// Ends the batch with this error when reached.
    Abort(String),
}

/// [`run_batch_with_ctl`] with explicit permits and pipeline shape (tests compare shapes).
pub(crate) fn run_batch_shaped(
    items: Vec<PreparedExport>,
    o: &ExportOptions,
    to: &Destination,
    write: &mut dyn FnMut(&str, &[u8]) -> Result<(), String>,
    exists: &dyn Fn(&str) -> bool,
    stop_on_error: bool,
    progress: &mut dyn FnMut(usize, &str) -> bool,
    ctl: &lightcraft_sysmem::JobCtl,
    permits: &lightcraft_sysmem::HeavyJobs,
    shape: pipeline::Shape,
) -> Result<Vec<serde_json::Value>, String> {
    use std::sync::atomic::{AtomicBool, Ordering};
    let join = |a: &str, b: &str| if a.is_empty() { b.to_string() } else { format!("{}/{b}", a.trim_end_matches('/')) };
    let sub = clean_subfolder(&o.subfolder);
    let in_sub = |d: &str| if sub.is_empty() { d.to_string() } else { join(d, &sub) };
    let batch_dir = in_sub(&to.dir);
    let single = items.len() == 1;

    // Each photo's folder first (pure, in order). A folder error is reported only when the write
    // stage reaches that photo, and nothing after a batch-ending error is rendered.
    let mut slots = Vec::with_capacity(items.len());
    let mut heads = Vec::with_capacity(items.len());
    let mut prepared = std::collections::HashMap::new();
    for (i, item) in items.into_iter().enumerate() {
        let name = item.file_name.clone();
        let has_subfolder = item.subfolder.is_some();
        let dir = match (o.same_folder && !has_subfolder, &item.source_dir) {
            (false, _) => Ok(batch_dir.clone()),
            (true, Some(d)) => Ok(in_sub(d)),
            (true, None) => Err(format!("{name}: a generated demo photo has no folder of its own; choose a specific folder")),
        };
        let slot = match (dir, &item.subfolder) {
            (Err(e), _) => Slot::Fail(e),
            (Ok(dir), None) => Slot::Run { dir, has_subfolder },
            (Ok(dir), Some(sub)) => match crate::smart_sort::plan::sanitize(sub) {
                Ok(sub) => Slot::Run { dir: join(&dir, &sub), has_subfolder },
                Err(e) => Slot::Abort(e),
            },
        };
        heads.push((item.photo, name, item.guard.clone(), item.warnings.clone()));
        let abort = matches!(slot, Slot::Abort(_));
        if matches!(slot, Slot::Run { .. }) {
            prepared.insert(i, item);
        }
        slots.push(slot);
        if abort {
            break; // the batch ends here: later photos are never rendered
        }
    }

    let renders = shared_renders(&slots, &heads);
    let work: Vec<_> = renders.iter().enumerate().filter_map(move |(r, files)| Some((r, prepared.remove(files.first()?)?))).collect();
    let same_file = |a: &str, b: &str| li_fs::same_file(std::path::Path::new(a), std::path::Path::new(b));
    let flow = pipeline::Flow::default();
    if cfg!(target_arch = "wasm32") {
        // no threads in the browser: each photo is rendered and encoded when the writer reaches it
        let mut work: std::collections::HashMap<usize, PreparedExport> = work.into_iter().collect();
        let mut next = |i: usize| work.remove(&i).map(|item| item.run_with_ctl(ctl));
        return write_stage(
            &mut next,
            &renders,
            &slots,
            &heads,
            o,
            to,
            single,
            write,
            exists,
            &same_file,
            stop_on_error,
            progress,
            ctl,
            &flow,
            &join,
        );
    }
    let stop = AtomicBool::new(false);
    let stopped = || stop.load(Ordering::Relaxed) || ctl.is_cancelled();
    // whatever ends the batch (done, cancelled, an error, a panic in `progress`): the other
    // stages stop when this drops, before the scope joins them
    struct StopOnDrop<'a>(&'a AtomicBool, &'a pipeline::Flow);
    impl Drop for StopOnDrop<'_> {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Relaxed);
            self.1.wake();
        }
    }
    std::thread::scope(|sc| {
        let outputs = pipeline::spawn(sc, work, shape, permits, &flow, &stopped, ctl);
        let _stop = StopOnDrop(&stop, &flow);
        {
            // this photo's result, keeping those that finish before it (with their permits) until
            // their turn; `None` once the pipeline ended without it
            let mut early = std::collections::BTreeMap::new();
            let mut next = move |i: usize| loop {
                if let Some((r, _permit)) = early.remove(&i) {
                    return Some(r);
                }
                match outputs.recv() {
                    Ok((seq, r, permit)) => {
                        early.insert(seq, (r, permit));
                    }
                    Err(_) if stopped() => return None,
                    Err(_) => return Some(Err("the export stopped unexpectedly: its worker threads could not run".to_string())),
                }
            };
            write_stage(&mut next, &renders, &slots, &heads, o, to, single, write, exists, &same_file, stop_on_error, progress, ctl, &flow, &join)
            // `next` goes here with the receiver and the results held back: an encoder waiting
            // to hand over a photo sees the channel closed
        }
    })
}

/// A photo of a batch: its id, its file name, the originals guard and its export's warnings.
type Head = (lightcraft_catalog::PhotoId, String, std::sync::Arc<crate::originals::OriginalGuard>, Vec<String>);

/// What a batch renders, in order: for each render, the positions of the files written from it.
///
/// Smart Sort exports a photo into every folder it matches, all with the batch's one set of
/// options, so those files hold the same bytes and share a render. Photos are taken in an order
/// that agrees with every folder's own, because a folder gives a contested file name to the first
/// photo that asks for it. Without such an order, or without folders, each file has its own render.
fn shared_renders(slots: &[Slot], heads: &[Head]) -> Vec<Vec<usize>> {
    use std::collections::{HashMap, VecDeque};
    let one_each = || (0..slots.len()).map(|i| vec![i]).collect::<Vec<_>>();
    let mut index = HashMap::new();
    let mut folders: Vec<VecDeque<usize>> = Vec::new();
    let mut folder_of = Vec::with_capacity(slots.len());
    // per photo: its files, and in how many of their folders another photo still comes first
    let mut photos: HashMap<_, (usize, Vec<usize>)> = HashMap::new();
    for (i, (slot, head)) in slots.iter().zip(heads).enumerate() {
        let Slot::Run { dir, has_subfolder: true } = slot else { return one_each() };
        let folder = *index.entry(dir).or_insert(folders.len());
        if folder == folders.len() {
            folders.push(VecDeque::new());
        }
        folders[folder].push_back(i);
        folder_of.push(folder);
        let (waiting, files) = photos.entry(head.0).or_default();
        *waiting += 1;
        files.push(i);
    }
    let mut renders = Vec::with_capacity(photos.len());
    let mut placed = 0;
    // folders whose first photo changed, the earliest on top
    let mut changed: Vec<usize> = (0..folders.len()).rev().collect();
    while let Some(folder) = changed.pop() {
        let Some(&first) = folders[folder].front() else { continue };
        let Some((waiting, files)) = photos.get_mut(&heads[first].0) else { continue };
        *waiting -= 1;
        if *waiting > 0 {
            continue;
        }
        let files = std::mem::take(files);
        for i in files.iter().rev() {
            folders[folder_of[*i]].pop_front();
            changed.push(folder_of[*i]);
        }
        placed += files.len();
        renders.push(files);
    }
    if placed == slots.len() { renders } else { one_each() }
}

/// The write stage of [`run_batch_shaped`], on the caller's thread: takes the results of
/// `renders` in order (`next(render)`) and names, checks and writes the files of each.
/// `same_file` tells whether two existing paths are one file.
fn write_stage(
    next: &mut dyn FnMut(usize) -> Option<Result<Exported, String>>,
    renders: &[Vec<usize>],
    slots: &[Slot],
    heads: &[Head],
    o: &ExportOptions,
    to: &Destination,
    single: bool,
    write: &mut dyn FnMut(&str, &[u8]) -> Result<(), String>,
    exists: &dyn Fn(&str) -> bool,
    same_file: &dyn Fn(&str, &str) -> bool,
    stop_on_error: bool,
    progress: &mut dyn FnMut(usize, &str) -> bool,
    ctl: &lightcraft_sysmem::JobCtl,
    flow: &pipeline::Flow,
    join: &dyn Fn(&str, &str) -> String,
) -> Result<Vec<serde_json::Value>, String> {
    use serde_json::json;
    // the files this batch wrote, by `fold_key`: those a name in another case or Unicode form may be
    let mut taken: std::collections::HashMap<String, Vec<String>> = std::collections::HashMap::new();
    let mut out: Vec<Option<serde_json::Value>> = vec![None; slots.len()];
    // the render being written, held until its last file is
    let mut rendered: Option<(usize, Result<Exported, String>)> = None;
    let files = renders.iter().enumerate().flat_map(|(r, files)| files.iter().map(move |i| (r, *i)));
    for (started, (r, i)) in files.enumerate() {
        rendered = rendered.filter(|(of, _)| *of == r);
        flow.written(r);
        let (slot, (photo, name, guard, warnings)) = (&slots[i], &heads[i]);
        if ctl.is_cancelled() || !progress(started, name) {
            break;
        }
        let photo = *photo;
        let (dir, has_subfolder) = match slot {
            Slot::Run { dir, has_subfolder } => (dir, *has_subfolder),
            Slot::Fail(err) => {
                if stop_on_error {
                    return Err(err.clone());
                }
                out[i] = Some(json!({"photo": photo.0, "file": name, "error": err}));
                continue;
            }
            Slot::Abort(err) => return Err(err.clone()),
        };
        if rendered.is_none() {
            rendered = next(r).map(|result| (r, result));
        }
        // the pipeline ended without it: cancelled
        let Some((_, result)) = &rendered else { break };
        let e = match result {
            Ok(e) => e,
            Err(err) if stop_on_error => return Err(err.clone()),
            Err(err) => {
                out[i] = Some(json!({"photo": photo.0, "file": name, "error": err}));
                continue;
            }
        };
        // the exported file and its sidecars
        let group = |main: &str| std::iter::once(main.to_string()).chain(e.sidecars.iter().map(|(x, _)| sidecar_path(main, x))).collect::<Vec<_>>();
        let path = match to.exact.as_deref().filter(|_| single && !has_subfolder) {
            Some(p) => Ok(p.to_string()),
            None => {
                let path = join(dir, name);
                // a name in another case or Unicode form is the batch's own file where the disk says
                // it is that file (a disk that doesn't tell them apart); elsewhere it is another file
                let in_batch = |main: &str| {
                    group(main).iter().any(|p| taken.get(&fold_key(p)).is_some_and(|ours| ours.contains(p) || ours.iter().any(|f| same_file(f, p))))
                };
                let on_disk = |main: &str| group(main).iter().any(|p| exists(p));
                // a name an earlier photo of this batch took gets a number whatever the policy
                // (a raw and the JPEG beside it, both named `{name}`): Overwrite and Skip are
                // about files that were on disk before, never about the batch's own files
                let clash = |main: &str| in_batch(main) || (o.conflict == Conflict::Unique && on_disk(main));
                let free = if clash(&path) {
                    let (stem, ext) = name.rsplit_once('.').map_or((name.as_str(), None), |(a, b)| (a, Some(b)));
                    let name = |n: usize| join(dir, &ext.map_or(format!("{stem}-{n}"), |x| format!("{stem}-{n}.{x}")));
                    (2..1_000_000).map(name).find(|p| !clash(p)).ok_or_else(|| format!("{path}: no free file name"))
                } else {
                    Ok(path)
                };
                if let Ok(p) = &free
                    && o.conflict == Conflict::Skip
                    && on_disk(p)
                {
                    out[i] = Some(json!({"skipped": p}));
                    continue;
                }
                free
            }
        };
        if ctl.is_cancelled() {
            break;
        }
        let file = path.clone().unwrap_or_else(|_| name.clone());
        let written = path.and_then(|path| {
            let files = group(&path);
            // never over an original, whatever the conflict policy or the exact path said
            for f in &files {
                guard.check(std::path::Path::new(f))?;
            }
            write(&path, &e.bytes)?;
            let mut sidecars = Vec::new();
            for ((_, bytes), sc) in e.sidecars.iter().zip(files.iter().skip(1)) {
                write(sc, bytes)?;
                sidecars.push(sc.clone());
            }
            Ok((path, files, sidecars))
        });
        match written {
            Ok((path, files, sidecars)) => {
                for f in files {
                    taken.entry(fold_key(&f)).or_default().push(f);
                }
                let mut done =
                    json!({"path": path, "photo": photo.0, "width": e.width, "height": e.height, "bytes": e.bytes.len(), "sidecars": sidecars});
                if !warnings.is_empty() {
                    done["warnings"] = json!(warnings);
                }
                out[i] = Some(done);
            }
            Err(err) if stop_on_error => return Err(err),
            Err(err) => out[i] = Some(json!({"photo": photo.0, "file": file, "error": err})),
        }
    }
    Ok(out.into_iter().flatten().collect())
}

/// The bounded, ordered batch pipeline behind exports (and the GPU gate Build Previews shares).
pub mod pipeline;

/// The photo whose sidecar packet an Original/DNG export writes: with people names as keywords when
/// asked, and without any location (GPS, sublocation, city, state, country) under "Remove location
/// info" (upstream LightCraft db7e378). Borrowed when nothing changes.
fn photo_for_sidecar(
    photo: &lightcraft_catalog::Photo,
    include_people_names: bool,
    remove_location: bool,
) -> std::borrow::Cow<'_, lightcraft_catalog::Photo> {
    let mut photo = std::borrow::Cow::Borrowed(photo);
    if include_people_names {
        let copy = photo.to_mut();
        add_people_keywords(&mut copy.meta.keywords, &copy.meta.regions);
    }
    let m = &photo.meta;
    if remove_location && (m.dji.is_some() || m.gps.is_some() || [&m.location, &m.city, &m.state, &m.country].iter().any(|s| !s.trim().is_empty())) {
        let m = &mut photo.to_mut().meta;
        m.gps = None;
        m.dji = None;
        m.location.clear();
        m.city.clear();
        m.state.clear();
        m.country.clear();
    }
    photo
}
/// Original files cannot be scrubbed while preserving their bytes. Include textual XMP/IPTC places.
fn original_embeds_location(bytes: &[u8]) -> Result<bool, String> {
    let m = lightcraft_meta::try_extract(bytes).map_err(|e| e.to_string())?;
    Ok(m.dji.is_some()
        || m.gps.is_some()
        || m.other_location
        || [&m.sublocation, &m.city, &m.state, &m.country].into_iter().any(|s| s.as_deref().is_some_and(|s| !s.trim().is_empty())))
}

/// Why an original the location check has no reader for can't be copied. The format comes from the
/// bytes, or from the extension where they don't name one (non-TIFF raws, unknown files).
fn unreadable_original(bytes: &[u8], file_name: &str) -> String {
    let format = match lightcraft_codecs::sniff(bytes).and_then(lightcraft_codecs::Format::raster) {
        Some(format) => format.name().to_owned(),
        None => match crate::files::ext_upper(file_name) {
            extension if extension.is_empty() => "unrecognized".to_owned(),
            extension => extension,
        },
    };
    let formats = location_free_formats(bytes);
    format!(
        "{file_name}: can't check this {format} file for location metadata, so the original can't be exported with Remove Location Info; export as {formats} instead"
    )
}

/// What a refused original can be exported as. DNG export needs a raw photo.
fn location_free_formats(bytes: &[u8]) -> &'static str {
    if lightcraft_raw::probe(bytes).is_some() { "JPEG, TIFF or DNG" } else { "JPEG or TIFF" }
}
