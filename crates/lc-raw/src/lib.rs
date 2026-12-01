//! RAW decoding for LightCraft.
//!
//! - [`probe`] recognises raw containers; [`decode`] turns a file into a [`RawImage`] (sensor data + everything
//!   needed to render it: CFA, black/white levels, active area, default crop, orientation, DNG colour tags,
//!   opcode lists, [`Metadata`]); [`embedded_preview`] returns the largest embedded JPEG.
//! - [`RawImage::normalized`] subtracts black, scales white to 1.0 and crops to the active area (applying DNG
//!   `OpcodeList1`/`OpcodeList2`); [`demosaic`] turns CFA data into camera-RGB [`RgbFrame`];
//!   [`RawImage::develop`] does all of it plus `OpcodeList3` and the default crop; [`RawImage::develop_binned`]
//!   produces the same at 1/k of the size straight from the mosaic (previews, thumbnails).
//! - [`color`] implements the DNG colour model (dual-illuminant interpolation, forward matrices, white balance)
//!   and produces camera → linear Rec.2020 D65 matrices; [`profile`] reads and applies a DNG's own profile
//!   look tables and tone curve.
//! - [`highlight`] rebuilds clipped channels (our own fill, or darktable's "inpaint opposed" or
//!   segmentation);
//!   [`capture`] estimates the capture-sharpening radius from the mosaic.
//!
//! Formats: DNG (uncompressed, lossless JPEG, lossy JPEG (Smart Previews), Deflate incl. floating point, tiled/stripped, CFA and LinearRaw),
//! Canon CR2, Nikon NEF/NRW (uncompressed, Huffman lossless / lossy compressed), Sony ARW (uncompressed, ARW2, lossless), Fujifilm RAF (uncompressed Bayer
//! and X-Trans, plus compressed Bayer/X-Trans through rawler), Panasonic RW2 / Leica RWL / Panasonic RAW (every raw format: compressed 4 and 6, the prefix-coded strips of 8,
//! packed 2/5/7, the 16-bit words of the oldest bodies), Pentax PEF (uncompressed, Huffman), Olympus ORF (compressed through rawler; uncompressed: 16-bit words, 12-bit XZ-2 words, 12-bit 16-byte blocks of the E-300/E-330/E-500).
//! Canon CR3 (RAW/C-RAW, including dual-pixel files) and any variant our native decoders report as
//! unsupported are attempted by the unmodified pure-Rust rawler engine. See `docs/RAW-DECODERS.md`
//! for its update contract and limits. Camera calibration prefers the bundled matrix table and then
//! rawler's runtime camera data. [`embedded_preview`] covers the recognized containers. Malformed
//! inputs return errors; the adapter bounds container allocations before entering the codec engine.
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]
#![expect(clippy::allow_attributes_without_reason, clippy::map_err_ignore, reason = "baseline 2026-10-25: unreviewed")]
#![cfg_attr(test, expect(clippy::let_underscore_must_use, reason = "baseline 2026-10-25: unreviewed"))]

mod binned;
pub mod camera_data;
pub mod capture;
pub mod color;
pub mod demosaic;
mod dng;
pub mod dngwrite;
pub mod embedded_lens;
pub mod highlight;
mod hotpixels;
pub mod ljpeg;
mod numerics;
pub mod opcodes;
mod preview;
pub mod profile;
#[cfg(test)]
#[path = "../examples/quality_support/mod.rs"]
mod quality_support;
mod rawler_adapter;
mod saturation;

#[cfg(test)]
mod test_vectors;
/// Synthetic camera files for regression tests; never a second decoder/developer.
#[cfg(feature = "testgen")]
pub mod testgen;
mod tiffraw;
mod unpack;
mod vendor;

pub use demosaic::{DemosaicOptions, Method, demosaic, demosaic_balanced, demosaic_with};
pub use dngwrite::{DngCompression, DngWriteOptions, write_dng};
pub use embedded_lens::VendorLens;
pub use li_color::Mat3;
pub use li_raster::RgbFrame;
pub use lightcraft_geom::Orientation;
pub use lightcraft_meta::Metadata;
pub use opcodes::{Opcode, OpcodeLists};
pub use preview::embedded_preview;

use li_color::Xy;
use lightcraft_tiff::{Tiff, TiffError};
use serde::{Deserialize, Serialize};

/// Upper bound on decoded samples (guards allocations driven by header values).
pub const MAX_SAMPLES: usize = 1 << 30;

/// Errors from raw decoding.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RawError {
    #[error("not a recognised raw file")]
    NotRaw,
    #[error("unsupported raw variant: {0}")]
    Unsupported(String),
    #[error("corrupt raw data: {0}")]
    Corrupt(String),
    #[error("limit exceeded: {0}")]
    Limit(&'static str),
    #[error(transparent)]
    Tiff(#[from] TiffError),
}

pub type Result<T> = std::result::Result<T, RawError>;

/// Raw container formats recognised by [`probe`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RawFormat {
    Dng,
    Cr2,
    Cr3,
    Nef,
    Nrw,
    Arw,
    Raf,
    Orf,
    Rw2,
    Pef,
    Srw,
    /// Another TIFF-based raw (3FR, IIQ, ERF, KDC, DCR, MOS, …).
    OtherTiff,
}

impl RawFormat {
    /// Whether [`decode`] supports this container (possibly not every compression inside it).
    pub fn is_supported(self) -> bool {
        // Every recognized container is attempted by the native decoder or rawler. Unknown bodies
        // and codec variants still return Unsupported from decode/probe_info.
        true
    }
}

/// Recognise a raw file from its first bytes / TIFF structure.
pub fn probe(bytes: &[u8]) -> Option<RawFormat> {
    if bytes.len() >= 12 && &bytes[4..12] == b"ftypcrx " {
        return Some(RawFormat::Cr3);
    }
    if bytes.starts_with(b"FUJIFILMCCD-RAW") {
        return Some(RawFormat::Raf);
    }
    if bytes.starts_with(b"IIRO") || bytes.starts_with(b"IIRS") || bytes.starts_with(b"MMOR") {
        return Some(RawFormat::Orf);
    }
    if bytes.starts_with(b"IIU\0") {
        return Some(RawFormat::Rw2);
    }
    if bytes.len() >= 10 && bytes.starts_with(b"II*\0") && &bytes[8..10] == b"CR" {
        return Some(RawFormat::Cr2);
    }
    let (_, _) = Tiff::sniff(bytes)?;
    let opts = lightcraft_tiff::ParseOptions { max_ifds: 256, ..Default::default() };
    let t = Tiff::parse_with(bytes, &opts).ok()?;
    let ifd0 = t.ifds.first()?;
    if ifd0.contains(lightcraft_tiff::tags::DNG_VERSION) {
        return Some(RawFormat::Dng);
    }
    let make_tag = t.find(lightcraft_tiff::tags::MAKE).and_then(|e| e.value.as_str()).unwrap_or_default();
    let make = make_tag.to_ascii_uppercase();
    let has_cfa = t.all_ifds().iter().any(|i| {
        i.u16(lightcraft_tiff::tags::PHOTOMETRIC) == Some(lightcraft_tiff::tags::photometric::CFA)
            || i.u16(lightcraft_tiff::tags::COMPRESSION).is_some_and(|c| c == 34713 || c == 32767 || c == 32769 || c == 32770)
    });
    if make.starts_with("CANON") && t.ifds.len() >= 4 && t.ifds[3].u16(lightcraft_tiff::tags::COMPRESSION) == Some(6) {
        return Some(RawFormat::Cr2);
    }
    if make.starts_with("NIKON") {
        // rawler's container dispatch identifies NRW by the exact "NIKON" maker string.
        // Keep the same container distinction; no camera-model list is involved.
        return Some(if make_tag.trim_end() == "NIKON" || !(has_cfa || t.all_ifds().len() > 1) { RawFormat::Nrw } else { RawFormat::Nef });
    }
    if make.starts_with("SONY") {
        return Some(RawFormat::Arw);
    }
    if make.starts_with("PENTAX") || make.starts_with("RICOH") {
        return Some(RawFormat::Pef);
    }
    if make.starts_with("SAMSUNG") {
        return Some(RawFormat::Srw);
    }
    if has_cfa {
        return Some(RawFormat::OtherTiff);
    }
    None
}

/// Decode a raw file.
pub fn decode(bytes: &[u8]) -> Result<RawImage> {
    decode_with(bytes, Mode::Full)
}

/// Decode with the caller's current memory allowance for TIFF pixel buffers.
/// The app passes its shared hardware/user budget; standalone [`decode`] keeps
/// the defensive 1 GiB default. The allowance is scoped to this calling thread,
/// restored on errors and unwinding, and never changes process-global settings.
/// Format/container safety bounds still apply independently.
pub fn decode_with_memory_budget(bytes: &[u8], max_bytes: usize) -> Result<RawImage> {
    tiffraw::with_memory_budget(max_bytes, || decode(bytes))
}

/// Sony Pixel Shift needs the original measured CFA observations, before
/// frame-specific PDAF interpolation or saturation estimation. Apply the same
/// static camera calibration as ordinary development, preserving those samples
/// for fusion. Only the merge path should use this entry point.
pub fn decode_for_pixel_shift(bytes: &[u8], max_bytes: usize) -> Result<RawImage> {
    tiffraw::with_memory_budget(max_bytes, || {
        let mut raw = decode_impl(bytes, Mode::Full, false)?;
        camera_data::apply(&mut raw, Mode::Header);
        Ok(raw)
    })
}

/// Everything [`decode`] learns about a raw file except its samples: geometry, orientation, CFA,
/// colour data, as-shot white balance, opcode lists (embedded lens corrections), metadata — read
/// from the headers without decompressing the pixel data, for imports. Equal to
/// [`RawImage::info`] of the decoded image. Black and white levels are not included (some formats
/// measure them from the samples).
///
/// A few uncompressed vendor formats derive part of this from the samples themselves (Nikon
/// NEF: optically masked trailing columns; Olympus ORF: the bit depth of 16-bit files, and the CFA
/// phase of files without an Exif `CFAPattern`; Pentax PEF without crop tags: dark borders); for
/// those the samples are read (unpacked, nothing to decompress) and dropped.
pub fn probe_info(bytes: &[u8]) -> Result<RawInfo> {
    decode_with(bytes, Mode::Header).map(RawImage::into_info)
}

/// How much of a file a decoder reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    /// Headers and samples.
    Full,
    /// Headers only: the returned image has no samples, and black/white levels measured from
    /// the samples are placeholders. Only [`RawImage::into_info`] may look at it.
    Header,
}

/// Decoder-only baseline for reproducible camera-data quality audits. Never used by the app.
#[cfg(feature = "testgen")]
pub fn decode_without_camera_data(bytes: &[u8]) -> Result<RawImage> {
    decode_impl(bytes, Mode::Full, false)
}
/// Decoder-only headers for the pinned rawler boundary contract.
#[cfg(feature = "testgen")]
pub fn probe_info_without_camera_data(bytes: &[u8]) -> Result<RawInfo> {
    decode_impl(bytes, Mode::Header, false).map(RawImage::into_info)
}

fn decode_with(bytes: &[u8], mode: Mode) -> Result<RawImage> {
    decode_impl(bytes, mode, true)
}
fn decode_impl(bytes: &[u8], mode: Mode, calibrate: bool) -> Result<RawImage> {
    let format = probe(bytes).ok_or(RawError::NotRaw)?;
    let result = if !rawler_adapter::native_first_for(bytes, format) {
        match rawler_adapter::decode(bytes, format, mode) {
            Ok(raw) => Ok(raw),
            Err(limit @ RawError::Limit(_)) => Err(limit),
            Err(error) => decode_native(bytes, format, mode).or(Err(error)),
        }
    } else {
        match decode_native(bytes, format, mode) {
            Err(RawError::Unsupported(_)) => rawler_adapter::decode(bytes, format, mode),
            result => result,
        }
    };
    // Per-camera calibration (camera_data) applies after whichever decoder produced the image.
    result.map(|mut image| {
        if calibrate {
            camera_data::apply(&mut image, mode);
        }
        image.vendor_lens = embedded_lens::extract(bytes, format, &image.metadata);
        image
    })
}

/// Native-only path: comparison and fallback must never measure the same decoder twice.
pub(crate) fn decode_native(bytes: &[u8], format: RawFormat, mode: Mode) -> Result<RawImage> {
    let native = match format {
        RawFormat::Dng => dng::decode(bytes, mode).map(lift_clipped),
        RawFormat::Cr2 => vendor::cr2::decode(bytes, mode),
        RawFormat::Nef | RawFormat::Nrw => vendor::nef::decode(bytes),
        RawFormat::Arw => vendor::arw::decode(bytes, mode),
        RawFormat::Raf => vendor::raf::decode(bytes, mode),
        RawFormat::Rw2 => vendor::rw2::decode(bytes, mode),
        RawFormat::Pef => vendor::pef::decode(bytes, mode),
        RawFormat::Orf => vendor::orf::decode(bytes, mode),
        other => Err(RawError::Unsupported(format!("{other:?} files are not decoded yet"))),
    };
    native.map(|mut image| {
        rawler_adapter::fill_color(
            &mut image.color,
            image.metadata.make.as_deref().unwrap_or_default(),
            image.metadata.model.as_deref().unwrap_or_default(),
        );
        image
    })
}

/// DNG writers state a white level the sensor may never reach; samples stuck at the real saturation point are
/// raised to the white level so they count as clipped (see [`RawImage::lift_clipped_samples`]).
fn lift_clipped(mut r: RawImage) -> RawImage {
    r.lift_clipped_samples();
    r
}

/// A raw file's description without its samples (see [`probe_info`]).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RawInfo {
    pub format: RawFormat,
    /// Full sensor data dimensions (including masked borders).
    pub width: usize,
    pub height: usize,
    pub cpp: usize,
    pub cfa: Option<Cfa>,
    pub bits: u32,
    pub active_area: Rect,
    /// Default crop relative to the active area.
    pub crop: Rect,
    pub orientation: Orientation,
    pub color: ColorData,
    pub wb_multipliers: Option<[f32; 3]>,
    pub opcodes: OpcodeLists,
    /// Camera-embedded correction data, available with either pixel decoder.
    #[serde(default)]
    pub vendor_lens: Option<VendorLens>,
    pub metadata: Metadata,
}

impl RawInfo {
    /// Size of the developed image before orientation: the default crop, else the active area.
    pub fn developed_size(&self) -> (usize, usize) {
        let c = self.crop.clipped(self.active_area.width, self.active_area.height);
        if c.width > 1 && c.height > 1 { (c.width, c.height) } else { (self.active_area.width, self.active_area.height) }
    }
}

/// Sensor samples.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum RawData {
    U16(Vec<u16>),
    /// Floating-point DNGs (already linear, typically white = 1.0).
    F32(Vec<f32>),
}

impl RawData {
    pub fn len(&self) -> usize {
        match self {
            RawData::U16(v) => v.len(),
            RawData::F32(v) => v.len(),
        }
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    #[inline]
    pub fn get(&self, i: usize) -> f32 {
        match self {
            RawData::U16(v) => v[i] as f32,
            RawData::F32(v) => v[i],
        }
    }
}

/// Colour filter array pattern. Colour indices: 0 = red, 1 = green, 2 = blue.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Cfa {
    pub width: usize,
    pub height: usize,
    /// `width × height` colour indices, row-major, anchored at image pixel (0, 0).
    pub pattern: Vec<u8>,
}

impl Cfa {
    /// A 2×2 Bayer pattern from a string such as `"RGGB"`.
    pub fn bayer(s: &str) -> Option<Cfa> {
        let p: Vec<u8> = s
            .chars()
            .map(|c| {
                Some(match c {
                    'R' => 0,
                    'G' => 1,
                    'B' => 2,
                    _ => return None,
                })
            })
            .collect::<Option<_>>()?;
        (p.len() == 4).then_some(Cfa { width: 2, height: 2, pattern: p })
    }
    /// A 2×2 Bayer layout named in code (`"RGGB"`, `"BGGR"`, `"GRBG"`, `"GBRG"`). Only for literal
    /// names (tested below); anything else falls back to RGGB instead of failing.
    pub(crate) fn bayer_static(s: &'static str) -> Cfa {
        Cfa::bayer(s).unwrap_or(Cfa { width: 2, height: 2, pattern: vec![0, 1, 1, 2] })
    }
    /// The Fujifilm X-Trans 6×6 layout (as commonly documented), anchored at (0, 0).
    pub fn xtrans() -> Cfa {
        let rows = ["GGRGGB", "GGBGGR", "BRGRBG", "GGBGGR", "GGRGGB", "RBGBRG"];
        let pattern = rows
            .iter()
            .flat_map(|r| {
                r.chars().map(|c| match c {
                    'R' => 0,
                    'G' => 1,
                    _ => 2,
                })
            })
            .collect();
        Cfa { width: 6, height: 6, pattern }
    }
    #[inline]
    pub fn color_at(&self, x: usize, y: usize) -> u8 {
        self.pattern[(y % self.height) * self.width + (x % self.width)]
    }
    /// The same pattern anchored at `(dx, dy)` of the current anchor (e.g. after cropping to an active area).
    pub fn shifted(&self, dx: usize, dy: usize) -> Cfa {
        let pattern = (0..self.height).flat_map(|y| (0..self.width).map(move |x| (x, y))).map(|(x, y)| self.color_at(x + dx, y + dy)).collect();
        Cfa { width: self.width, height: self.height, pattern }
    }
    pub fn is_bayer(&self) -> bool {
        if self.width != 2 || self.height != 2 {
            return false;
        }
        let mut c = [0; 3];
        for &p in &self.pattern {
            if p > 2 {
                return false;
            }
            c[p as usize] += 1;
        }
        c == [1, 2, 1]
    }
    /// Index of site (`x`, `y`) into a four-entry vendor level table in R/G1/B/G2 order: Bayer greens
    /// on odd rows are G2. `y` must be a full-sensor row for that parity to hold.
    pub(crate) fn rgbg_index(&self, x: usize, y: usize) -> usize {
        let c = self.color_at(x, y) as usize;
        if c == 1 && self.is_bayer() && y % 2 == 1 { 3 } else { c.min(2) }
    }
    /// Pattern name like `"RGGB"` for 2×2 patterns.
    pub fn name(&self) -> String {
        self.pattern.iter().map(|&c| ['R', 'G', 'B', '?'][c.min(3) as usize]).collect()
    }
    fn valid(&self) -> bool {
        self.width > 0 && self.height > 0 && self.width <= 16 && self.height <= 16 && self.pattern.len() == self.width * self.height
    }
}

/// Integer rectangle (pixels).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Rect {
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
}

impl Rect {
    pub fn new(x: usize, y: usize, width: usize, height: usize) -> Rect {
        Rect { x, y, width, height }
    }
    /// Clip to a `w × h` area.
    pub fn clipped(self, w: usize, h: usize) -> Rect {
        let x = self.x.min(w);
        let y = self.y.min(h);
        Rect { x, y, width: self.width.min(w - x), height: self.height.min(h - y) }
    }
}

/// Black level model (DNG `BlackLevelRepeatDim`, `BlackLevel`, `BlackLevelDeltaH/V`). The repeat pattern and
/// the deltas are anchored at the active area's top-left corner.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BlackLevel {
    pub repeat_rows: usize,
    pub repeat_cols: usize,
    /// `repeat_rows × repeat_cols × cpp` values.
    pub values: Vec<f32>,
    /// Per active-area column.
    pub delta_h: Vec<f32>,
    /// Per active-area row.
    pub delta_v: Vec<f32>,
}

impl Default for BlackLevel {
    fn default() -> Self {
        BlackLevel { repeat_rows: 1, repeat_cols: 1, values: vec![0.0], delta_h: vec![], delta_v: vec![] }
    }
}

impl BlackLevel {
    pub fn uniform(v: f32) -> BlackLevel {
        BlackLevel { values: vec![v], ..Default::default() }
    }
    /// Black level at active-area coordinates (x, y) for sample `s` of `cpp`.
    #[inline]
    pub fn at(&self, x: usize, y: usize, s: usize, cpp: usize) -> f32 {
        let (r, c) = (self.repeat_rows.max(1), self.repeat_cols.max(1));
        let idx = ((y % r) * c + (x % c)) * cpp + s;
        let base = self.values.get(idx).or_else(|| self.values.first()).copied().unwrap_or(0.0);
        base + self.delta_h.get(x).copied().unwrap_or(0.0) + self.delta_v.get(y).copied().unwrap_or(0.0)
    }
    /// Mean of the repeat-pattern values (for display / heuristics).
    pub fn mean(&self) -> f32 {
        if self.values.is_empty() { 0.0 } else { self.values.iter().sum::<f32>() / self.values.len() as f32 }
    }
}

/// DNG colour tags (DNG 1.7 chapter 6). Matrices are 3×3 (three-colour cameras).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ColorData {
    /// `CalibrationIlluminant1/2` (Exif LightSource codes; 0 = unknown).
    pub illuminant: [u16; 2],
    /// DNG 1.6 third calibration illuminant; additive for old catalogs.
    #[serde(default)]
    pub illuminant_3: u16,
    /// Custom `IlluminantData1/2/3` whites (used only for code 255).
    #[serde(default)]
    pub illuminant_white_xy: [Option<Xy>; 3],
    #[serde(default)]
    pub color_matrix_3: Option<Mat3>,
    #[serde(default)]
    pub forward_matrix_3: Option<Mat3>,
    #[serde(default)]
    pub camera_calibration_3: Option<Mat3>,
    /// `ColorMatrix1/2`: XYZ → reference camera.
    pub color_matrix: [Option<Mat3>; 2],
    /// `ForwardMatrix1/2`: white-balanced camera → XYZ D50.
    pub forward_matrix: [Option<Mat3>; 2],
    /// `CameraCalibration1/2`.
    pub camera_calibration: [Option<Mat3>; 2],
    /// CameraCalibration matrices are applicable only when this equals the selected profile signature.
    #[serde(default)]
    pub camera_calibration_signature: String,
    /// DNG/DCP ProfileCalibrationSignature (empty is the default in older files).
    #[serde(default)]
    pub profile_calibration_signature: String,
    pub analog_balance: Option<[f64; 3]>,
    pub as_shot_neutral: Option<[f64; 3]>,
    pub as_shot_white_xy: Option<Xy>,
    /// EV to add for a "normal" rendering (`BaselineExposure` + the active profile's `BaselineExposureOffset`).
    pub baseline_exposure: f64,
    /// The active camera profile's `BaselineExposureOffset`, already included in `baseline_exposure`.
    /// Selecting another profile replaces this share of the total.
    #[serde(default)]
    pub baseline_exposure_offset: f64,
    /// The file's own camera-profile look (`ProfileHueSatMap*`, `ProfileLookTable*`,
    /// `ProfileToneCurve`), applied by [`color`]'s users at render time.
    #[serde(default)]
    pub profile: profile::ProfileLook,
}

/// A decoded raw image.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RawImage {
    pub format: RawFormat,
    /// Full sensor data dimensions (including masked borders).
    pub width: usize,
    pub height: usize,
    /// Samples per pixel: 1 = CFA or monochrome, 3 = linear RGB (LinearRaw / demosaiced DNG).
    pub cpp: usize,
    pub data: RawData,
    /// CFA pattern anchored at pixel (0, 0) of the full data; `None` for linear / monochrome data.
    pub cfa: Option<Cfa>,
    /// Significant bits of the stored samples (informational).
    pub bits: u32,
    pub black: BlackLevel,
    /// White (clip) level per sample (after linearization).
    pub white: Vec<f32>,
    /// Area of valid image data within the full data.
    pub active_area: Rect,
    /// Default crop relative to the active area.
    pub crop: Rect,
    pub orientation: Orientation,
    pub color: ColorData,
    /// As-shot white-balance multipliers from vendor maker notes (green = 1), when known (non-DNG).
    pub wb_multipliers: Option<[f32; 3]>,
    /// Whether a `LinearizationTable` was applied to `data`.
    pub linearized: bool,
    pub opcodes: OpcodeLists,
    /// Camera-embedded correction data, available with either pixel decoder.
    #[serde(default)]
    pub vendor_lens: Option<VendorLens>,
    pub metadata: Metadata,
}

/// Black-subtracted, white-normalised data covering the active area.
#[derive(Clone, Debug, PartialEq)]
pub struct Normalized {
    pub width: usize,
    pub height: usize,
    pub cpp: usize,
    /// Nominal range [0, 1] (values may exceed 1 above white or be negative from noise).
    pub data: Vec<f32>,
    /// CFA anchored at (0, 0) of this buffer.
    pub cfa: Option<Cfa>,
}

/// Normalized active-area samples without a full float copy for ordinary files. DNG
/// opcodes retain the full-buffer path because their corrections may depend on neighbours.
pub struct NormalizedSamples<'a> {
    pub width: usize,
    pub height: usize,
    pub cpp: usize,
    pub cfa: Option<Cfa>,
    raw: &'a RawImage,
    prepared: Option<Normalized>,
    scale: [f32; 4],
}
impl NormalizedSamples<'_> {
    #[inline]
    pub fn get(&self, x: usize, y: usize, sample: usize) -> f32 {
        if let Some(n) = &self.prepared {
            n.data[(y * self.width + x) * self.cpp + sample]
        } else {
            let a = self.raw.active_area;
            let i = ((a.y + y) * self.raw.width + a.x + x) * self.cpp + sample;
            let n = (self.raw.data.get(i) - self.raw.black.at(x, y, sample, self.cpp))
                * self.raw.normalization_scale(x, y, sample).unwrap_or(self.scale[sample]);
            // non-finite reads as black, as in `RawImage::normalized`
            if n.is_finite() { n } else { 0.0 }
        }
    }
}

impl RawImage {
    /// The description without the samples (what [`probe_info`] returns for the same file).
    pub fn info(&self) -> RawInfo {
        RawInfo {
            format: self.format,
            width: self.width,
            height: self.height,
            cpp: self.cpp,
            cfa: self.cfa.clone(),
            bits: self.bits,
            active_area: self.active_area,
            crop: self.crop,
            orientation: self.orientation,
            color: self.color.clone(),
            wb_multipliers: self.wb_multipliers,
            opcodes: self.opcodes.clone(),
            vendor_lens: self.vendor_lens.clone(),
            metadata: self.metadata.clone(),
        }
    }

    /// [`Self::info`], dropping the samples.
    pub fn into_info(self) -> RawInfo {
        RawInfo {
            format: self.format,
            width: self.width,
            height: self.height,
            cpp: self.cpp,
            cfa: self.cfa,
            bits: self.bits,
            active_area: self.active_area,
            crop: self.crop,
            orientation: self.orientation,
            color: self.color,
            wb_multipliers: self.wb_multipliers,
            opcodes: self.opcodes,
            vendor_lens: self.vendor_lens,
            metadata: self.metadata,
        }
    }

    /// Validate what a decoder read in `mode` ([`Mode::Header`]: everything but the samples).
    pub(crate) fn validate_for(&self, mode: Mode) -> Result<()> {
        self.check(mode == Mode::Full)
    }

    /// Validate internal consistency (dimensions vs data length, CFA shape, rectangles).
    pub fn validate(&self) -> Result<()> {
        self.check(true)
    }

    fn check(&self, samples: bool) -> Result<()> {
        if self.width == 0 || self.height == 0 || !(1..=4).contains(&self.cpp) {
            return Err(RawError::Corrupt("bad dimensions".into()));
        }
        // two samples a pixel are neither one colour nor RGB: nothing downstream can develop them
        if self.cpp == 2 {
            return Err(RawError::Unsupported("2 samples per pixel".into()));
        }
        if samples && self.data.len() != self.width * self.height * self.cpp {
            return Err(RawError::Corrupt("data length mismatch".into()));
        }
        if let Some(c) = &self.cfa
            && (!c.valid() || c.pattern.iter().any(|&p| p > 2))
        {
            return Err(RawError::Unsupported(format!("CFA pattern {}", c.name())));
        }
        let a = self.active_area;
        // checked: a crop origin from a maker note can be `u64::MAX`, and `x + width` would wrap
        // back inside the image here and again in `normalized`'s index arithmetic.
        let fits = |x: usize, len: usize, limit: usize| x.checked_add(len).is_some_and(|end| end <= limit);
        if a.width == 0 || a.height == 0 || !fits(a.x, a.width, self.width) || !fits(a.y, a.height, self.height) {
            return Err(RawError::Corrupt("active area outside image".into()));
        }
        Ok(())
    }

    /// White level for sample `s`.
    pub fn white_at(&self, s: usize) -> f32 {
        self.white.get(s).or_else(|| self.white.first()).copied().unwrap_or(65535.0)
    }

    /// CFA channel white, anchored in full sensor coordinates. Four-entry vendor tables
    /// use R/G1/B/G2 order; ordinary DNG/sample whites retain their original semantics.
    pub fn sensor_white(&self, x: usize, y: usize, sample: usize) -> f32 {
        if self.format != RawFormat::Dng
            && self.cpp == 1
            && self.white.len() == 4
            && let Some(cfa) = &self.cfa
        {
            self.white_at(cfa.rgbg_index(x, y))
        } else {
            self.white_at(sample)
        }
    }
    fn normalization_scale(&self, x: usize, y: usize, sample: usize) -> Option<f32> {
        if self.format == RawFormat::Dng || self.cpp != 1 || self.white.len() != 4 || self.cfa.is_none() {
            return None;
        }
        let a = self.active_area;
        let range = self.sensor_white(a.x + x, a.y + y, sample) - self.black.at(x, y, sample, self.cpp);
        Some(if range > 0.0 { 1.0 / range } else { 1.0 })
    }

    pub fn normalized_samples(&self) -> Result<NormalizedSamples<'_>> {
        self.validate()?;
        let prepared = if self.opcodes.list1.is_empty() && self.opcodes.list2.is_empty() { None } else { Some(self.normalized()?) };
        let a = self.active_area;
        let scale = std::array::from_fn(|s| {
            let range = self.white_at(s) - self.black.mean();
            if range > 0.0 { 1.0 / range } else { 1.0 }
        });
        Ok(NormalizedSamples {
            width: a.width,
            height: a.height,
            cpp: self.cpp,
            cfa: self.cfa.as_ref().map(|c| c.shifted(a.x, a.y)),
            raw: self,
            prepared,
            scale,
        })
    }

    /// Black-subtract, white-scale and crop to the active area, applying `OpcodeList1` (on raw values) first and
    /// `OpcodeList2` (on normalised values) after. 1.0 = white level.
    pub fn normalized(&self) -> Result<Normalized> {
        self.validate()?;
        let (w, cpp) = (self.width, self.cpp);
        let a = self.active_area;
        // stage 1 (full image) opcodes need a mutable float copy only when present
        let stage1: Option<Vec<f32>> = if self.opcodes.list1.is_empty() {
            None
        } else {
            let mut v: Vec<f32> = (0..self.data.len()).map(|i| self.data.get(i)).collect();
            opcodes::apply_list(&self.opcodes.list1, &mut v, self.width, self.height, cpp, self.cfa.as_ref(), 65535.0);
            Some(v)
        };
        let src = |i: usize| match &stage1 {
            Some(v) => v[i],
            None => self.data.get(i),
        };
        let scale: Vec<f32> = (0..cpp)
            .map(|s| {
                let range = self.white_at(s) - self.black.mean();
                if range > 0.0 { 1.0 / range } else { 1.0 }
            })
            .collect();
        let mut out = vec![0f32; a.width * a.height * cpp];
        let row_len = a.width * cpp;
        use rayon::prelude::*;
        out.par_chunks_mut(row_len).enumerate().for_each(|(y, row)| {
            let base = ((a.y + y) * w + a.x) * cpp;
            for x in 0..a.width {
                for s in 0..cpp {
                    let v = src(base + x * cpp + s);
                    let b = self.black.at(x, y, s, cpp);
                    // a NaN or infinite sample (a float DNG's, or a black level a file got wrong)
                    // reads as black, so the demosaic and every stage after it see numbers
                    let n = (v - b) * self.normalization_scale(x, y, s).unwrap_or(scale[s]);
                    row[x * cpp + s] = if n.is_finite() { n } else { 0.0 };
                }
            }
        });
        let cfa = self.cfa.as_ref().map(|c| c.shifted(a.x, a.y));
        opcodes::apply_list(&self.opcodes.list2, &mut out, a.width, a.height, cpp, cfa.as_ref(), 1.0);
        Ok(Normalized { width: a.width, height: a.height, cpp, data: out, cfa })
    }

    /// Full "raw → camera RGB" path: normalise, demosaic with `method` (on the mosaic balanced by
    /// [`Self::as_shot_wb`]), apply `OpcodeList3`, then the default crop. The result is camera RGB
    /// (not white balanced, sensor white = 1.0; `OpcodeList3` gains can lift values above it), not
    /// oriented.
    pub fn develop(&self, method: Method) -> Result<RgbFrame> {
        self.develop_with(method, &DemosaicOptions::default())
    }

    /// [`Self::develop`] with the demosaic methods' parameters.
    pub fn develop_with(&self, method: Method, opts: &DemosaicOptions) -> Result<RgbFrame> {
        self.develop_with_cfa(method, opts, |_| {})
    }

    /// Develop with a CFA-stage operation after normalization/opcodes 1/2 and before demosaic.
    /// The callback sees the active area; opcodes 3 and the default crop are applied afterwards.
    pub fn develop_with_cfa(&self, method: Method, opts: &DemosaicOptions, hook: impl FnOnce(&mut Normalized)) -> Result<RgbFrame> {
        self.develop_stages(method, opts, self.as_shot_wb(), hook, |_| {})
    }

    /// The development pipeline with its two sensor-domain stages: `cfa` on the normalised mosaic
    /// (active area, after opcode lists 1/2) before the demosaic, `rgb` on the demosaiced camera RGB
    /// before `OpcodeList3` (whose gains and warps would move values off the sensor's clip level).
    /// The mosaic is demosaiced balanced by `wb` ([`demosaic_balanced`]); then `OpcodeList3` and
    /// the default crop.
    pub fn develop_stages(
        &self,
        method: Method,
        opts: &DemosaicOptions,
        wb: [f32; 3],
        cfa: impl FnOnce(&mut Normalized),
        rgb: impl FnOnce(&mut RgbFrame),
    ) -> Result<RgbFrame> {
        let mut n = self.normalized()?;
        cfa(&mut n);
        let mut img = demosaic_balanced(n, method, opts, wb);
        rgb(&mut img);
        opcodes::apply_list3(&self.opcodes.list3, &mut img);
        let c = self.crop.clipped(img.width, img.height);
        if c.width == 0 || c.height == 0 || (c.x == 0 && c.y == 0 && c.width == img.width && c.height == img.height) {
            return Ok(img);
        }
        Ok(img.into_crop(c.x, c.y, c.width, c.height))
    }

    /// Full development with highlight handling `h` in the sensor domain: on the mosaic before
    /// demosaic (or, for data without one, on camera RGB right after), always before
    /// `OpcodeList3`. The mosaic is demosaiced balanced by `h.wb`.
    pub fn develop_with_highlights(&self, method: Method, opts: &DemosaicOptions, h: &highlight::Highlights) -> Result<RgbFrame> {
        let pending = std::cell::RefCell::new(highlight::Pending::Nothing);
        self.develop_stages(method, opts, h.wb, |n| *pending.borrow_mut() = h.mosaic(n, 1), |img| h.demosaiced(img, pending.take()))
    }

    /// As-shot white-balance multipliers (camera → balanced, green = 1): the balance the mosaic
    /// is demosaiced with when the caller has none of its own.
    pub fn as_shot_wb(&self) -> [f32; 3] {
        let wb = color::camera_transform(self, color::as_shot_white_xy(self)).wb;
        if wb.iter().all(|v| v.is_finite() && *v > 0.0) { wb.map(|v| v / wb[1]) } else { [1.0; 3] }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cfa_helpers() {
        let c = Cfa::bayer("RGGB").unwrap();
        assert!(c.is_bayer());
        assert_eq!(c.color_at(0, 0), 0);
        assert_eq!(c.color_at(3, 3), 2);
        assert_eq!(c.shifted(1, 0).name(), "GRBG");
        assert_eq!(c.shifted(1, 1).name(), "BGGR");
        assert!(Cfa::bayer("RGGX").is_none());
        for name in ["RGGB", "BGGR", "GRBG", "GBRG"] {
            assert_eq!(Cfa::bayer_static(name).name(), name);
        }
        let x = Cfa::xtrans();
        assert!(!x.is_bayer());
        let greens = x.pattern.iter().filter(|&&p| p == 1).count();
        assert_eq!(greens, 20);
        // every 3×3 block of the X-Trans layout has 5 greens
        for by in 0..2 {
            for bx in 0..2 {
                let g = (0..9).filter(|i| x.color_at(bx * 3 + i % 3, by * 3 + i / 3) == 1).count();
                assert_eq!(g, 5);
            }
        }
    }

    #[test]
    fn black_levels() {
        let b = BlackLevel { repeat_rows: 2, repeat_cols: 2, values: vec![1.0, 2.0, 3.0, 4.0], delta_h: vec![0.5, 0.0], delta_v: vec![0.0, 10.0] };
        assert_eq!(b.at(0, 0, 0, 1), 1.5);
        assert_eq!(b.at(1, 1, 0, 1), 14.0);
        assert_eq!(b.at(3, 2, 0, 1), 2.0);
        assert_eq!(b.mean(), 2.5);
        assert_eq!(BlackLevel::uniform(7.0).at(9, 9, 0, 3), 7.0);
    }

    #[test]
    fn probe_rejects_junk() {
        assert_eq!(probe(b""), None);
        assert_eq!(probe(b"hello world, not a raw"), None);
        assert_eq!(probe(b"\0\0\0\x18ftypcrx \0\0\0\x01"), Some(RawFormat::Cr3));
        assert_eq!(probe(b"FUJIFILMCCD-RAW 0201"), Some(RawFormat::Raf));
        assert!(decode(b"FUJIFILMCCD-RAW 0201").is_err());
        assert_eq!(decode(b"junk"), Err(RawError::NotRaw));
    }

    /// A maker-note crop (PEF AOC, ORF ImageProcessing) with an origin of `usize::MAX` used to
    /// pass the bounds check (`x + width` wraps to 0) and then index out of bounds in
    /// `normalized`. It is a `Corrupt` error at validate time instead.
    #[test]
    fn an_active_area_that_wraps_past_the_image_is_corrupt() {
        let (w, h) = (12usize, 10usize);
        let mut raw = RawImage {
            format: RawFormat::Dng,
            width: w,
            height: h,
            cpp: 1,
            data: RawData::U16(vec![100; w * h]),
            cfa: Cfa::bayer("RGGB"),
            bits: 12,
            black: BlackLevel::uniform(64.0),
            white: vec![1023.0],
            active_area: Rect::new(usize::MAX, 0, 1, 1),
            crop: Rect::default(),
            orientation: Orientation::Normal,
            color: ColorData::default(),
            wb_multipliers: None,
            linearized: false,
            opcodes: OpcodeLists::default(),
            vendor_lens: None,
            metadata: Metadata::default(),
        };
        assert!(raw.validate().is_err(), "`x + width` wrapped: the area is outside the image");
        assert!(raw.normalized().is_err());
        raw.active_area = Rect::new(0, 0, w + 1, h);
        assert!(raw.validate().is_err(), "one past the last column is outside too");
    }

    /// The per-sample reader that merges use must read a NaN or infinite sample as black, like
    /// the full-buffer `normalized` does.
    #[test]
    fn normalized_samples_read_non_finite_samples_as_black() {
        let (w, h) = (4usize, 2usize);
        let mut data = vec![600.0f32; w * h];
        data[1] = f32::NAN;
        data[2] = f32::INFINITY;
        data[5] = f32::NEG_INFINITY;
        let raw = RawImage {
            format: RawFormat::Dng,
            width: w,
            height: h,
            cpp: 1,
            data: RawData::F32(data),
            cfa: Cfa::bayer("RGGB"),
            bits: 16,
            black: BlackLevel::uniform(64.0),
            white: vec![1023.0],
            active_area: Rect::new(0, 0, w, h),
            crop: Rect::default(),
            orientation: Orientation::Normal,
            color: ColorData::default(),
            wb_multipliers: None,
            linearized: false,
            opcodes: OpcodeLists::default(),
            vendor_lens: None,
            metadata: Metadata::default(),
        };
        let full = raw.normalized().unwrap();
        let samples = raw.normalized_samples().unwrap();
        for y in 0..h {
            for x in 0..w {
                assert_eq!(samples.get(x, y, 0), full.data[y * w + x], "sample ({x}, {y})");
            }
        }
        assert_eq!(samples.get(1, 0, 0), 0.0);
    }
}

pub mod camera_matrices;
pub mod dcp;
mod dcp_bundled;
pub mod lcp;

#[cfg(test)]
mod tests_camera_matrices;

#[cfg(test)]
extern crate self as lightcraft_raw;
#[cfg(test)]
mod decoder_comparison;
