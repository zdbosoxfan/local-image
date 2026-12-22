//! TIFF and BigTIFF: 1/2/4/8/16/32/64-bit integer and 16/32/64-bit float samples, gray / RGB /
//! CMYK / palette with optional alpha (unassociated, or associated and un-premultiplied) and
//! extra samples, WhiteIsZero, strips or tiles, planar configuration 1 or 2, ICC (34675), XMP
//! (700), DPI and a few ASCII text tags.
//!
//! **Structure.** [`super::tiff_ifd`] walks the directories with bounds checks (classic and
//! BigTIFF, either byte order, the whole IFD chain and its SubIFDs, cycles and hostile counts
//! defeated) and lists them as pages. Decoding opens the first full-resolution page, like
//! Photoshop (reduced-resolution copies and masks are skipped); further pages are reported as a
//! [`DecodeWarning::MorePages`], and [`decode_page`] opens any directory.
//!
//! **Pixels.** The `tiff` crate decompresses one strip or tile at a time (none, LZW, Deflate,
//! PackBits, with the horizontal and floating-point predictors). The decoder sees the chosen
//! directory through a byte view whose header points at it ([`Patched`]), so SubIFDs decode
//! like IFD0. Decoding is banded: the output image is allocated once, at its final size, and
//! each band of rows (one strip, or one row of tiles, across every plane) is decoded and
//! converted straight into it, in parallel on native targets. A strip that already has the
//! output's layout is decoded in place; anything else goes through one strip- or tile-sized
//! scratch buffer per worker, so no second full-size buffer exists. Image data cut off by the
//! end of the file leaves the missing chunks empty and adds a [`DecodeWarning::Truncated`].
//!
//! Photoshop's private tags are carried as opaque bytes in [`Metadata`]: 34377 (image
//! resources) and 37724 (`ImageSourceData`, the layers of a layered TIFF). They are read with
//! a bounds-checked walk of the first directory ([`photoshop_tags`]) rather than through the
//! decoder, which would materialize a multi-megabyte layer block as one `Value` per byte, and
//! written back as BYTE / UNDEFINED tags. The encoder writes files in the native byte order
//! (see [`writes_little_endian`]), which the layer data must match.

use std::borrow::Cow;
use std::io::{self, Cursor, Read, Seek, SeekFrom};

use half::f16;
use tiff::decoder::{ChunkType, Decoder};
use tiff::encoder::colortype::{self, ColorType as TiffColorType};
use tiff::encoder::{Rational, TiffEncoder, TiffKind, TiffKindBig, TiffKindStandard, TiffValue};
use tiff::tags::{PhotometricInterpretation, ResolutionUnit, SampleFormat, Tag, Type};

use super::tiff_ifd::{self as ifd, File, Ifd};
use super::{tiff_exif, tiff_ycbcr};
use crate::Format;
use crate::error::CodecError;
use crate::fidelity::Plan;
use crate::image::{ChannelLayout, DecodeWarning, Image, Metadata, SampleType};
use crate::options::{EncodeOptions, Limits, TiffCompression};

const F: Format = Format::Tiff;
const TAG_XMP: u16 = 700;
/// Photoshop image resources (`8BIM` blocks).
const TAG_PHOTOSHOP: u16 = 34377;
/// Photoshop `ImageSourceData`: the layers of a layered TIFF.
const TAG_IMAGE_SOURCE_DATA: u16 = 37724;
const TAG_PREDICTOR: u16 = 317;

/// `true` when [`encode`] writes little-endian (`II`) files: the `tiff` encoder writes the
/// running target's byte order, and every target Local Image builds for is little-endian.
/// Byte-order-sensitive payloads (Photoshop layer data) must be produced to match.
pub fn writes_little_endian() -> bool {
    cfg!(target_endian = "little")
}

/// `(34377 image resources, 37724 image source data)` payloads, each absent when the tag is.
pub type PhotoshopTags<'a> = (Option<&'a [u8]>, Option<&'a [u8]>);

/// The raw payloads of the Photoshop private tags in the first directory: `(34377 image
/// resources, 37724 image source data)`. Classic and BigTIFF, either byte order; only
/// header bytes and the two payloads are touched, and nothing is allocated. Anything malformed
/// reads as "absent".
pub fn photoshop_tags(b: &[u8]) -> PhotoshopTags<'_> {
    let Some(file) = File::parse(b) else { return (None, None) };
    let Some(entries) = file.entries_at(file.first_ifd) else { return (None, None) };
    let mut resources = None;
    let mut layers = None;
    // At most 4096 entries; a repeated tag keeps its last value. Payloads are borrowed, not copied.
    for entry in entries.take(4096) {
        if !matches!(entry.tag, TAG_PHOTOSHOP | TAG_IMAGE_SOURCE_DATA) || !matches!(entry.ty, 1 | 2 | 6 | 7) {
            continue;
        }
        let Some(data) = file.data(&entry) else { return (None, None) };
        if entry.tag == TAG_PHOTOSHOP {
            resources = Some(data);
        } else {
            layers = Some(data);
        }
    }
    (resources, layers)
}

/// ASCII tags mapped to `Metadata::text` keys.
const TEXT_TAGS: &[(Tag, &str)] = &[
    (Tag::ImageDescription, "Description"),
    (Tag::Make, "Make"),
    (Tag::Model, "Model"),
    (Tag::Software, "Software"),
    (Tag::DateTime, "DateTime"),
    (Tag::Artist, "Artist"),
    (Tag::Copyright, "Copyright"),
];

fn err(e: impl std::fmt::Display) -> CodecError {
    CodecError::malformed(F, e)
}

fn map_err(e: tiff::TiffError) -> CodecError {
    match e {
        tiff::TiffError::LimitsExceeded => CodecError::LimitExceeded("TIFF decoder limit".into()),
        tiff::TiffError::UnsupportedError(u) => CodecError::unsupported(F, u.to_string()),
        e => err(e),
    }
}

/// TIFF-structured camera raw identification shares the bounded TIFF directory reader.
fn camera_raw(bytes: &[u8]) -> bool {
    File::parse(bytes).is_some_and(|file| file.is_camera_raw())
}

/// Decodes the page Photoshop would open: the first full-resolution directory.
pub(crate) fn decode(bytes: &[u8], limits: &Limits) -> Result<Image, CodecError> {
    decode_page(bytes, None, limits)
}

/// Decodes page `page` of [`ifd::tiff_info`]'s list (`None`: the default page). The image
/// carries the page's metadata, a [`DecodeWarning::MorePages`] when the file holds more
/// full-resolution pages, a [`DecodeWarning::ExtraChannels`] when it has samples the image
/// leaves out, and a [`DecodeWarning::Truncated`] when image data is cut off.
pub(crate) fn decode_page(bytes: &[u8], page: Option<usize>, limits: &Limits) -> Result<Image, CodecError> {
    decode_page_with(bytes, page, limits, false)
}

/// Device samples retained for the Library colour layer, which unassociates without integer
/// quantization and linearizes float samples in the established order.
pub(crate) fn decode_for_color(bytes: &[u8], limits: &Limits) -> Result<Image, CodecError> {
    decode_page_with(bytes, None, limits, true)
}

fn decode_page_with(bytes: &[u8], page: Option<usize>, limits: &Limits, keep_associated: bool) -> Result<Image, CodecError> {
    let (file, dir, more) = open_page(bytes, page)?;
    let mut img = decode_ifd(&file, &dir, limits, keep_associated)?;
    img.meta = metadata(&file, &dir, &mut img.icc);
    img.orientation = ifd::orientation_of(&file, &dir);
    img.warnings.extend(more);
    Ok(img)
}

/// The file, page `page`'s directory (`None`: the default page) and the
/// [`DecodeWarning::MorePages`] the page opens with when the file holds more.
fn open_page(bytes: &[u8], page: Option<usize>) -> Result<(File<'_>, Ifd, Option<DecodeWarning>), CodecError> {
    if camera_raw(bytes) {
        return Err(CodecError::unsupported(
            F,
            "camera raw files (such as CR2, NEF, ARW or DNG) are not flat images; decode them with the shared Library/Develop raw pipeline",
        ));
    }
    let file = File::parse(bytes).ok_or_else(|| err("not a TIFF or BigTIFF header"))?;
    let info = ifd::info_of(&file)?;
    let index = match page {
        Some(i) => i,
        None => info.default_page().ok_or_else(|| err("no image directory"))?,
    };
    let p = info
        .pages
        .get(index)
        .ok_or_else(|| CodecError::InvalidImage(format!("TIFF page {index} does not exist (the file has {} directories)", info.pages.len())))?;
    let dir = file.ifd(p.ifd_offset).ok_or_else(|| err("image directory cut off"))?;
    let pages = info.page_count();
    let more = (pages > 1).then(|| DecodeWarning::MorePages { total: info.complete.then_some(u32::try_from(pages).unwrap_or(u32::MAX)) });
    Ok((file, dir, more))
}

/// Output bytes [`TiffBands::decode`] aims to decode at once (at least one band per worker).
const GROUP_BYTES: usize = 64 << 20;

/// A TIFF page opened for decoding a group of bands at a time, for images too large to hold
/// twice: [`TiffBands::decode`] hands each group to its caller, who writes it into the document,
/// so only one group exists beside it. The pixels, layout and metadata are those [`decode_page`]
/// returns; [`TiffBands::upright`] applies the orientation as [`Image::oriented`] does.
pub struct TiffBands<'a> {
    b: &'a [u8],
    p: Prepared,
    /// The page's Orientation tag (1-8).
    stored: u16,
    /// The orientation the bands are turned by (1: as stored).
    turn: u16,
    /// `Limits::max_alloc`: the most one group of bands may take.
    cap: u64,
    pub icc: Option<Vec<u8>>,
    pub meta: Metadata,
    /// What the decoder noticed: more pages, channels left out, and after
    /// [`TiffBands::decode`] data cut off.
    pub warnings: Vec<DecodeWarning>,
}

impl<'a> TiffBands<'a> {
    /// Opens page `page` (`None`: the page [`decode_page`] opens by default) and checks it
    /// against `limits`. On 64-bit targets `max_alloc` bounds each group of bands, not the whole
    /// image; 32-bit targets keep the whole-image check, since the document shares their small
    /// address space.
    pub fn open(bytes: &'a [u8], page: Option<usize>, limits: &Limits) -> Result<Self, CodecError> {
        guarded(|| {
            let (file, dir, more) = open_page(bytes, page)?;
            let p = prepare(&file, &dir, limits, false, cfg!(target_pointer_width = "32"))?;
            let band = p.band_bytes()?;
            if band as u64 > limits.max_alloc {
                return Err(CodecError::LimitExceeded(format!(
                    "one strip or row of tiles of this {}x{} image decodes to {band} bytes, over the {} byte limit",
                    p.w, p.h, limits.max_alloc
                )));
            }
            let mut icc = None;
            let meta = metadata(&file, &dir, &mut icc);
            let stored = ifd::orientation_of(&file, &dir);
            let warnings = p.extra_channels.into_iter().chain(more).collect();
            Ok(TiffBands { b: bytes, p, stored, turn: 1, cap: limits.max_alloc, icc, meta, warnings })
        })
    }

    /// The bands turned upright for the page's Orientation tag, as [`Image::oriented`] turns a
    /// whole image: the size and resolution swap for 5-8, and the EXIF and XMP orientation are
    /// rewritten to 1.
    pub fn upright(mut self) -> Self {
        let o = self.stored;
        if !(2..=8).contains(&o) || self.turn == o {
            return self;
        }
        self.turn = o;
        if let Some(e) = &mut self.meta.exif
            && let Cow::Owned(fixed) = lightcraft_tiff::exif::upright(e)
        {
            *e = fixed;
        }
        if let Some(x) = &mut self.meta.xmp
            && let Cow::Owned(fixed) = lightcraft_meta::upright_xmp(x)
        {
            *x = fixed;
        }
        if o >= 5 {
            self.meta.dpi = self.meta.dpi.map(|(x, y)| (y, x));
        }
        self
    }

    /// The size of the image the bands make up (upright when [`TiffBands::upright`] was applied).
    pub fn dimensions(&self) -> (u32, u32) {
        if self.turn >= 5 { (self.p.h, self.p.w) } else { (self.p.w, self.p.h) }
    }

    pub fn layout(&self) -> ChannelLayout {
        self.p.lay.out_layout
    }

    pub fn sample_type(&self) -> SampleType {
        self.p.lay.out
    }

    /// Decodes the image a group of bands at a time, in order, handing each group to `sink`
    /// with the position of its top-left pixel in the image [`TiffBands::dimensions`] gives. A
    /// group is about 64 MiB (at least one strip or row of tiles per worker, at most
    /// `max_alloc`). Data cut off by the end of the file adds a [`DecodeWarning::Truncated`].
    pub fn decode<E: From<CodecError>>(&mut self, mut sink: impl FnMut(u32, u32, &Image) -> Result<(), E>) -> Result<(), E> {
        let (p, b, turn, cap) = (&self.p, self.b, self.turn, self.cap);
        let missing = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| decode_groups(p, b, turn, cap, &mut sink)))
            .unwrap_or_else(|_| Err(CodecError::InvalidImage("Image decoder rejected malformed data".into()).into()))?;
        if missing {
            // First, as `decode_page` orders them.
            self.warnings.insert(0, DecodeWarning::Truncated { format: F });
        }
        Ok(())
    }
}

/// `f`, with a panic in the `tiff` crate turned into an error as [`crate::decode_as_with`] does.
fn guarded<T>(f: impl FnOnce() -> Result<T, CodecError>) -> Result<T, CodecError> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or_else(|_| Err(CodecError::InvalidImage("Image decoder rejected malformed data".into())))
}

/// The loop of [`TiffBands::decode`]; `true` when some chunks were cut off.
fn decode_groups<E: From<CodecError>>(
    p: &Prepared,
    b: &[u8],
    turn: u16,
    cap: u64,
    sink: &mut impl FnMut(u32, u32, &Image) -> Result<(), E>,
) -> Result<bool, E> {
    let band = p.band_bytes()?.max(1);
    let threads = worker_threads();
    // Room for the group beside at least one band worker.
    let room = usize::try_from(cap.saturating_sub(p.per_worker)).unwrap_or(usize::MAX);
    let per_group = (GROUP_BYTES / band).max(threads).min(room / band).max(1);
    let bands = (p.h as usize).div_ceil(p.band_rows.max(1));
    let mut buf: Vec<u8> = Vec::new();
    let mut tally = Tally::default();
    let mut first = 0;
    while first < bands {
        let n = per_group.min(bands - first);
        let y0 = first * p.band_rows;
        let rows = (n * p.band_rows).min(p.h as usize - y0);
        let len = p.lay.out_row().checked_mul(rows).ok_or_else(|| CodecError::LimitExceeded("band size".into()))?;
        let workers = budget_workers(len as u64, p.per_worker, cap, threads)?;
        // Missing chunks leave their rows as they are: they must start empty in every group.
        buf = refill_zeroed(buf, len)?;
        tally = tally + decode_bands(p, b, &mut buf, band, first, workers)?;
        if let Some(c) = p.ycbcr {
            c.convert(&mut buf, p.lay.out_channels(), p.lay.out);
        }
        if let Some(signed) = p.lab {
            convert_ab(&mut buf, p.lay.out_channels(), p.lay.out, signed, false);
        }
        let rows = u32::try_from(rows).map_err(|_| err("band too tall"))?;
        let y0 = u32::try_from(y0).map_err(|_| err("band out of range"))?;
        let group = Image::from_raw(p.w, rows, p.lay.out_layout, p.lay.out, std::mem::take(&mut buf))?;
        let (x, y) = match turn {
            3 | 4 => (0, p.h.saturating_sub(y0 + rows)),
            5 | 8 => (y0, 0),
            6 | 7 => (p.h.saturating_sub(y0 + rows), 0),
            _ => (0, y0),
        };
        let group = group.oriented(turn)?;
        sink(x, y, &group)?;
        buf = group.into_data();
        first += n;
    }
    if tally.decoded == 0 && tally.missing > 0 {
        return Err(err("the image data is missing (cut off or past the end of the file)").into());
    }
    Ok(tally.missing > 0)
}

/// The Orientation (1–8) of page `page` (`None`: the default page); 1 when absent, malformed
/// or out of range. Classic TIFF and BigTIFF.
pub(crate) fn orientation(bytes: &[u8], page: Option<usize>) -> u16 {
    let Some(file) = File::parse(bytes) else { return 1 };
    let Ok(info) = ifd::info_of(&file) else { return 1 };
    page.or_else(|| info.default_page()).and_then(|i| info.pages.get(i)).and_then(|p| file.ifd(p.ifd_offset)).map_or(1, |d| ifd::orientation_of(&file, &d))
}

/// The page's metadata; the ICC profile goes to `icc`.
fn metadata(f: &File<'_>, dir: &Ifd, icc: &mut Option<Vec<u8>>) -> Metadata {
    *icc = f.tag_bytes(dir, Tag::IccProfile.to_u16()).filter(|b| !b.is_empty()).map(<[u8]>::to_vec);
    let text = |tag: u16| {
        let b = f.tag_bytes(dir, tag)?;
        let s = std::str::from_utf8(b).ok()?.trim_end_matches('\0');
        (!s.is_empty()).then(|| s.to_owned())
    };
    let mut meta = Metadata { xmp: text(TAG_XMP), ..Default::default() };
    let unit = f.tag_uint(dir, Tag::ResolutionUnit.to_u16()).unwrap_or(2);
    if let (Some(x), Some(y)) = (f.tag_f64(dir, Tag::XResolution.to_u16()), f.tag_f64(dir, Tag::YResolution.to_u16()))
        && x > 0.0
        && y > 0.0
        && x.is_finite()
        && y.is_finite()
    {
        meta.dpi = match unit {
            2 => Some((x as f32, y as f32)),
            3 => Some(((x * 2.54) as f32, (y * 2.54) as f32)),
            _ => None,
        };
    }
    for (tag, key) in TEXT_TAGS {
        if let Some(s) = text(tag.to_u16()) {
            meta.text.push(((*key).to_owned(), s));
        }
    }
    // Photoshop keeps a layered TIFF's layers and resources in IFD0, where `photoshop_tags`
    // reads them; any other page reads its own directory's copies.
    let (resources, layers) =
        if dir.at == f.first_ifd { photoshop_tags(f.b) } else { (f.tag_bytes(dir, TAG_PHOTOSHOP), f.tag_bytes(dir, TAG_IMAGE_SOURCE_DATA)) };
    meta.photoshop_resources = resources.map(<[u8]>::to_vec);
    meta.photoshop_layers = layers.map(<[u8]>::to_vec);
    if dir.at == f.first_ifd {
        meta.exif = tiff_exif::read(f.b).and_then(|dirs| tiff_exif::block(&dirs));
    }
    meta
}

// Banded pixel decoding

/// The file seen with a few byte ranges replaced: the header's first-IFD offset (so the `tiff`
/// decoder opens the chosen directory as its IFD0) and, for WhiteIsZero and palette images,
/// the PhotometricInterpretation value (so the decoder hands over the stored samples and this
/// module applies the interpretation itself). Reads past the end return no bytes.
#[derive(Clone, Copy)]
struct Patched<'a> {
    b: &'a [u8],
    patches: &'a [(u64, Vec<u8>)],
    pos: u64,
}

impl Read for Patched<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let Some(src) = usize::try_from(self.pos).ok().and_then(|p| self.b.get(p..)) else { return Ok(0) };
        let n = out.len().min(src.len());
        let (Some(o), Some(s)) = (out.get_mut(..n), src.get(..n)) else { return Ok(0) };
        o.copy_from_slice(s);
        let end = self.pos.saturating_add(n as u64);
        for (at, bytes) in self.patches {
            let lo = (*at).max(self.pos);
            let hi = at.saturating_add(bytes.len() as u64).min(end);
            for i in lo..hi {
                let (Ok(oi), Ok(pi)) = (usize::try_from(i - self.pos), usize::try_from(i - at)) else { continue };
                if let (Some(d), Some(&v)) = (o.get_mut(oi), bytes.get(pi)) {
                    *d = v;
                }
            }
        }
        self.pos = end;
        Ok(n)
    }
}

impl Seek for Patched<'_> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let new = match to {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::End(d) => (self.b.len() as u64).checked_add_signed(d),
            SeekFrom::Current(d) => self.pos.checked_add_signed(d),
        };
        let new = new.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "seek out of range"))?;
        self.pos = new;
        Ok(new)
    }
}

/// How a stored sample is laid out in the `tiff` crate's chunk buffer (native endian).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Src {
    /// 1, 2 or 4-bit unsigned, packed MSB first, rows padded to a byte.
    Bits(u8),
    U8,
    U16,
    U32,
    U64,
    F16,
    F32,
    F64,
}

impl Src {
    fn bytes(self) -> usize {
        match self {
            Src::Bits(_) | Src::U8 => 1,
            Src::U16 | Src::F16 => 2,
            Src::U32 | Src::F32 => 4,
            Src::U64 | Src::F64 => 8,
        }
    }

    /// The output sample type: integers above 16 bits keep their top 16, doubles become f32.
    fn out(self) -> SampleType {
        match self {
            Src::Bits(_) | Src::U8 => SampleType::U8,
            Src::U16 | Src::U32 | Src::U64 => SampleType::U16,
            Src::F16 => SampleType::F16,
            Src::F32 | Src::F64 => SampleType::F32,
        }
    }

    /// Stored bytes and output bytes are the same: a plain copy.
    fn is_identity(self) -> bool {
        matches!(self, Src::U8 | Src::U16 | Src::F16 | Src::F32)
    }
}

/// Everything needed to decode and place the chunks of one directory.
struct Layout {
    w: usize,
    src: Src,
    out: SampleType,
    out_layout: ChannelLayout,
    /// Samples per pixel in a decoded chunk (1 for planar data).
    chunk_spp: usize,
    planar: bool,
    /// Planes decoded for planar data: one per output channel (extra planes are skipped).
    planes: usize,
    /// Tile width (a strip is `w` wide).
    cw: usize,
    across: usize,
    chunks_per_plane: usize,
    /// WhiteIsZero: invert the gray channel.
    invert: bool,
    /// Associated (premultiplied) alpha to turn straight.
    premultiplied: bool,
    /// The sample the alpha is read from, when it is not the one after the colour samples.
    alpha_sample: Option<usize>,
    /// Palette images: the colour map (16-bit RGB per index).
    palette: Option<Vec<[u16; 3]>>,
    /// Upper bound for one chunk's scratch buffer.
    scratch_cap: usize,
}

impl Layout {
    fn out_channels(&self) -> usize {
        self.out_layout.channels()
    }
    /// The sample in the file that output channel `k` is read from.
    fn sample_of(&self, k: usize) -> usize {
        match self.alpha_sample {
            Some(at) if k + 1 == self.out_channels() => at,
            _ => k,
        }
    }
    fn out_row(&self) -> usize {
        self.w * self.out_channels() * self.out.bytes()
    }
    /// A chunky strip already in the output's layout: decoded in place.
    fn direct(&self) -> bool {
        self.copyable() && self.across == 1
    }
    /// Chunk rows are output rows: copied without conversion.
    fn copyable(&self) -> bool {
        self.alpha_sample.is_none() && !self.planar && self.palette.is_none() && self.src.is_identity() && self.chunk_spp == self.out_channels()
    }
}

/// A chunk read that hit the end of the file (the data is missing, not malformed).
fn is_eof(e: &tiff::TiffError) -> bool {
    matches!(e, tiff::TiffError::IoError(io) if io.kind() == io::ErrorKind::UnexpectedEof)
}

/// Steps [`jpeg_dimensions`] may take per strip or tile beyond the file's length: room to read
/// again the few header segments of chunks that share one stream.
const JPEG_HEADER_STEPS_PER_CHUNK: u64 = 64;

/// Read SOF (width, height, components) without allocating, including abbreviated JPEG with
/// external tables. Each fill byte
/// and marker takes one of `steps` (a segment's body is jumped over), so the walks of chunks that
/// do not overlap fit in the file's length; running out refuses the image.
fn jpeg_dimensions(data: &[u8], steps: &mut u64) -> Result<(u16, u16, u8), CodecError> {
    if !data.starts_with(&[0xff, 0xd8]) {
        return Err(err("JPEG chunk header"));
    }
    let mut step = || -> Result<(), CodecError> {
        *steps = steps.checked_sub(1).ok_or_else(|| err("the JPEG headers of the strips or tiles are longer than the file (they overlap)"))?;
        Ok(())
    };
    let mut at = 2usize;
    while at < data.len() {
        if data.get(at) != Some(&0xff) {
            return Err(err("JPEG chunk marker"));
        }
        while data.get(at) == Some(&0xff) {
            step()?;
            at += 1;
        }
        let marker = *data.get(at).ok_or_else(|| err("JPEG chunk header"))?;
        step()?;
        at += 1;
        if matches!(marker, 0xd9 | 0xda) {
            break;
        }
        if matches!(marker, 0x01 | 0xd0..=0xd8) {
            continue;
        }
        let length = data.get(at..at + 2).ok_or_else(|| err("JPEG chunk header"))?;
        let length = usize::from(u16::from_be_bytes([length[0], length[1]]));
        let end = at.checked_add(length).filter(|&end| length >= 2 && end <= data.len()).ok_or_else(|| err("JPEG chunk header"))?;
        if matches!(marker, 0xc0..=0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf) {
            let sof = data.get(at + 2..end).filter(|s| s.len() >= 6).ok_or_else(|| err("JPEG chunk SOF"))?;
            let (h, w) = (u16::from_be_bytes([sof[1], sof[2]]), u16::from_be_bytes([sof[3], sof[4]]));
            if w == 0 || h == 0 {
                return Err(err("JPEG chunk dimensions"));
            }
            return Ok((w, h, sof[5]));
        }
        at = end;
    }
    Err(err("JPEG chunk without SOF"))
}

/// A directory checked and laid out for decoding, before any pixel is read.
struct Prepared {
    w: u32,
    h: u32,
    lay: Layout,
    /// Rows per band: one strip, or one row of tiles.
    band_rows: usize,
    patches: Vec<(u64, Vec<u8>)>,
    tl: tiff::decoder::Limits,
    /// Bytes each band worker holds while it decodes: its decoder's chunk tables and scratch.
    per_worker: u64,
    /// YCbCr samples: their conversion to RGB.
    ycbcr: Option<tiff_ycbcr::YCbCr>,
    /// Lab samples: `Some(true)` for CIELab (a* and b* stored signed), `Some(false)` for ICCLab.
    lab: Option<bool>,
    bits: u64,
    float: bool,
    associated: bool,
    /// The [`DecodeWarning::ExtraChannels`] for the samples the output leaves out.
    extra_channels: Option<DecodeWarning>,
}

impl Prepared {
    /// A decoder over `b` (the file the directory was read from) that opens the directory.
    fn open<'a>(&'a self, b: &'a [u8]) -> Result<Decoder<Patched<'a>>, CodecError> {
        Decoder::new(Patched { b, patches: &self.patches, pos: 0 }).map(|d| d.with_limits(self.tl.clone())).map_err(map_err)
    }

    /// Output bytes of one full band.
    fn band_bytes(&self) -> Result<usize, CodecError> {
        self.lay.out_row().checked_mul(self.band_rows).ok_or_else(|| CodecError::LimitExceeded("band size".into()))
    }
}

/// Decodes the pixels of one directory.
fn decode_ifd(f: &File<'_>, dir: &Ifd, limits: &Limits, keep_associated: bool) -> Result<Image, CodecError> {
    let p = prepare(f, dir, limits, keep_associated, true)?;
    let len = p.lay.out_row().checked_mul(p.h as usize).ok_or_else(|| CodecError::LimitExceeded("image size".into()))?;
    let workers = budget_workers(len as u64, p.per_worker, limits.max_alloc, worker_threads())?;
    // The output, allocated once and fallibly.
    let mut data = zeroed(len)?;
    let tally = decode_bands(&p, f.b, &mut data, p.band_bytes()?, 0, workers)?;
    if tally.decoded == 0 && tally.missing > 0 {
        return Err(err("the image data is missing (cut off or past the end of the file)"));
    }
    if let Some(c) = p.ycbcr {
        c.convert(&mut data, p.lay.out_channels(), p.lay.out);
    }
    if let Some(signed) = p.lab {
        convert_ab(&mut data, p.lay.out_channels(), p.lay.out, signed, false);
    }
    let mut img = Image::from_raw(p.w, p.h, p.lay.out_layout, p.lay.out, data)?;
    img.source_bit_depth = Some(p.bits as u8);
    img.source_float = Some(p.float);
    img.associated_alpha = p.associated;
    if tally.missing > 0 {
        img.warnings.push(DecodeWarning::Truncated { format: F });
    }
    img.warnings.extend(p.extra_channels);
    Ok(img)
}

/// Checks one directory and lays it out for decoding. `whole`: the image is decoded into one
/// buffer, which `limits.max_alloc` bounds; otherwise only its size is checked here.
fn prepare(f: &File<'_>, dir: &Ifd, limits: &Limits, keep_associated: bool, whole: bool) -> Result<Prepared, CodecError> {
    // The values the `tiff` crate reads must exist: a count past the end of the file is
    // neither allocated nor read.
    if let Some(e) = dir.entries.iter().find(|e| ifd::STRUCTURAL_TAGS.contains(&e.tag) && f.data(e).is_none()) {
        return Err(err(format!("tag {} points past the end of the file", e.tag)));
    }
    // This parser reads the first entry of a tag and the `tiff` crate the last, so a repeated
    // structural tag (a small SamplesPerPixel first, a large one last) would be checked here with
    // one value and sized by the crate with another.
    let mut structural: Vec<u16> = dir.entries.iter().map(|e| e.tag).filter(|t| ifd::STRUCTURAL_TAGS.contains(t)).collect();
    structural.sort_unstable();
    if let Some(w) = structural.windows(2).find(|w| w[0] == w[1]) {
        return Err(err(format!("tag {} appears more than once", w[0])));
    }
    let need = |tag: u16, name: &str| f.tag_uint(dir, tag).ok_or_else(|| err(format!("missing or unreadable {name}")));
    let w = u32::try_from(need(ifd::TAG_WIDTH, "ImageWidth")?).map_err(|_| err("ImageWidth out of range"))?;
    let h = u32::try_from(need(ifd::TAG_HEIGHT, "ImageLength")?).map_err(|_| err("ImageLength out of range"))?;
    if w == 0 || h == 0 {
        return Err(CodecError::InvalidImage(format!("zero-sized image {w}x{h}")));
    }
    let spp = f.tag_uint(dir, ifd::TAG_SAMPLES).unwrap_or(1);
    if spp == 0 || spp > 64 {
        return Err(CodecError::unsupported(F, format!("{spp} samples per pixel")));
    }
    let bits_all = f.tag_uints(dir, ifd::TAG_BITS, spp).unwrap_or_else(|| vec![1]);
    let bits = bits_all.first().copied().unwrap_or(1);
    if bits_all.iter().any(|&b| b != bits) {
        return Err(CodecError::unsupported(F, format!("mixed bits per sample {bits_all:?}")));
    }
    let format = f.tag_uint(dir, ifd::TAG_SAMPLE_FORMAT).unwrap_or(1);
    let photometric_entry = dir.get(ifd::TAG_PHOTOMETRIC).copied();
    let photometric = f.tag_uint(dir, ifd::TAG_PHOTOMETRIC).ok_or_else(|| CodecError::unsupported(F, "missing PhotometricInterpretation"))?;
    let planar = f.tag_uint(dir, ifd::TAG_PLANAR) == Some(2);
    let extra = f.tag_uints(dir, ifd::TAG_EXTRA_SAMPLES, 64).unwrap_or_default();
    let tiled = dir.get(ifd::TAG_TILE_OFFSETS).is_some();
    let (cw, ch) = if tiled {
        let tw = need(ifd::TAG_TILE_WIDTH, "TileWidth")?;
        let tl = need(ifd::TAG_TILE_LENGTH, "TileLength")?;
        (tw, tl)
    } else {
        (u64::from(w), f.tag_uint(dir, ifd::TAG_ROWS_PER_STRIP).unwrap_or(u64::from(h)).min(u64::from(h)))
    };
    if cw == 0 || ch == 0 {
        return Err(err("zero tile or strip size"));
    }
    // The chunk tables must match the geometry. Checked here, in 64 bits, before the `tiff`
    // crate does the same arithmetic in narrower types.
    let planes_in_file = if planar { spp } else { 1 };
    let expected = u64::from(w)
        .div_ceil(cw)
        .checked_mul(u64::from(h).div_ceil(ch))
        .and_then(|n| n.checked_mul(planes_in_file))
        .filter(|&n| n <= u64::from(u32::MAX))
        .ok_or_else(|| err("too many strips or tiles"))?;
    let (offsets_tag, counts_tag) = if tiled { (324, 325) } else { (273, 279) };
    let counts = (dir.get(offsets_tag).map(|e| e.count), dir.get(counts_tag).map(|e| e.count));
    if counts != (Some(expected), Some(expected)) {
        return Err(err(format!("{expected} strips or tiles expected, the tables list {counts:?}")));
    }
    // The largest frame a JPEG chunk declares, in decoded bytes: the `tiff` crate decodes each
    // chunk into a whole JPEG image of that size, with no limits, before taking its bytes.
    let mut jpeg_frame_bytes = 0u64;
    if f.tag_uint(dir, ifd::TAG_COMPRESSION) == Some(7) {
        let mut steps = (f.b.len() as u64).saturating_add(expected.saturating_mul(JPEG_HEADER_STEPS_PER_CHUNK));
        for i in 0..expected {
            let offset = dir.get(offsets_tag).and_then(|e| f.uint(e, i)).ok_or_else(|| err("JPEG chunk offset"))?;
            let count = dir.get(counts_tag).and_then(|e| f.uint(e, i)).ok_or_else(|| err("JPEG chunk length"))?;
            let data =
                offset.checked_add(count).and_then(|end| f.b.get(offset as usize..usize::try_from(end).ok()?)).ok_or_else(|| err("JPEG chunk outside file"))?;
            let (jw, jh, components) = jpeg_dimensions(data, &mut steps)?;
            if u64::from(jw) > cw || u64::from(jh) > ch {
                return Err(err("JPEG dimensions exceed TIFF chunk"));
            }
            jpeg_frame_bytes = jpeg_frame_bytes.max(u64::from(jw) * u64::from(jh) * u64::from(components.max(1)));
        }
    }
    let src = match (format, bits) {
        (1, 1 | 2 | 4) => Src::Bits(bits as u8),
        (1, 8) => Src::U8,
        (1, 16) => Src::U16,
        (1, 32) => Src::U32,
        (1, 64) => Src::U64,
        (3, 16) => Src::F16,
        (3, 32) => Src::F32,
        (3, 64) => Src::F64,
        (2, _) => return Err(CodecError::unsupported(F, "signed integer samples")),
        _ => return Err(CodecError::unsupported(F, format!("{bits}-bit samples (sample format {format})"))),
    };

    // WhiteIsZero and palette images are handed to the `tiff` crate as BlackIsZero: it then
    // returns the stored samples, and the interpretation is applied here (for every depth and
    // with alpha, which the crate's own inversion does not cover).
    let invert = photometric == 0;
    let palette = if photometric == 3 {
        if spp != 1 || !matches!(src, Src::Bits(_) | Src::U8 | Src::U16) {
            return Err(CodecError::unsupported(F, format!("palette image with {spp} samples of {bits} bits")));
        }
        let n = 1u64 << bits;
        let map = dir.get(ifd::TAG_COLOR_MAP).filter(|e| e.ty == 3 && e.count == 3 * n).ok_or_else(|| err("palette image without a valid ColorMap"))?;
        let at = |i: u64| f.uint(map, i).and_then(|v| u16::try_from(v).ok());
        let table: Option<Vec<[u16; 3]>> = (0..n).map(|i| Some([at(i)?, at(n + i)?, at(2 * n + i)?])).collect();
        Some(table.ok_or_else(|| err("palette ColorMap cut off"))?)
    } else {
        None
    };
    let lab = matches!(photometric, 8 | 9);
    if lab && (spp < 3 || !matches!(src, Src::U8 | Src::U16)) {
        return Err(CodecError::unsupported(F, format!("Lab image with {spp} samples of {bits} bits")));
    }
    // YCbCr, as scanners and cameras write it (usually JPEG-compressed with subsampled chroma):
    // the `tiff` crate decodes and upsamples the samples, and they are turned into RGB after
    // decoding.
    let ycbcr = photometric == 6;
    if ycbcr && (spp != 3 || !matches!(src, Src::U8 | Src::U16)) {
        return Err(CodecError::unsupported(F, format!("YCbCr image with {spp} samples of {bits} bits")));
    }
    // TIFF 6.0 gives each extra sample its own ExtraSamples value, so the alpha may follow an
    // unspecified extra sample. The `tiff` crate only returns an alpha that comes first: for a
    // later one it is asked for every sample (as multiband gray) and the alpha is picked here.
    let color: u64 = match photometric {
        2 | 8 | 9 => 3,
        5 => 4,
        _ => 1,
    };
    let alpha_at = extra.iter().position(|&e| matches!(e, 1 | 2));
    let later_alpha = alpha_at.filter(|&a| a > 0 && palette.is_none() && color + (a as u64) < spp).map(|a| color as usize + a);
    let alpha_kind = alpha_at.and_then(|a| extra.get(a)).copied();
    let mut patches: Vec<(u64, Vec<u8>)> = Vec::new();
    let encode_u = |v: u64, len: usize| -> Vec<u8> {
        let b = if f.le { v.to_le_bytes() } else { v.to_be_bytes() };
        if f.le { b.get(..len).map(<[u8]>::to_vec).unwrap_or_default() } else { b.get(8 - len..).map(<[u8]>::to_vec).unwrap_or_default() }
    };
    if f.big {
        patches.push((8, encode_u(dir.at, 8)));
    } else {
        let at = u32::try_from(dir.at).map_err(|_| err("directory offset out of range"))?;
        patches.push((4, encode_u(u64::from(at), 4)));
    }
    // The directory is seen as the last of its chain: the chain was walked already, and a
    // cycle through it must not fail this page.
    patches.push((dir.next_at, vec![0; if f.big { 8 } else { 4 }]));
    if invert || palette.is_some() || lab || later_alpha.is_some() {
        let e = photometric_entry.ok_or_else(|| err("missing PhotometricInterpretation"))?;
        let len = match e.ty {
            3 if e.count == 1 => 2,
            4 if e.count == 1 => 4,
            _ => return Err(err("malformed PhotometricInterpretation")),
        };
        patches.push((e.value_at, encode_u(if lab && later_alpha.is_none() { 2 } else { 1 }, len)));
    }

    // Opening the directory reads both chunk tables with the `tiff` crate's default limits
    // (`with_limits` applies only once it is open): tables that alone are over `max_alloc` (as
    // every band worker holds them) are refused before they are read.
    let table_bytes = expected.saturating_mul(DECODER_BYTES_PER_CHUNK);
    if table_bytes > limits.max_alloc {
        return Err(CodecError::LimitExceeded(format!(
            "the strip or tile tables of a {w}x{h} image ({expected} chunks) need {table_bytes} bytes, exceeding max_alloc {}",
            limits.max_alloc
        )));
    }
    let tl = {
        let mut l = tiff::decoder::Limits::default();
        l.decoding_buffer_size = limits.alloc_usize();
        // No compressed chunk can be larger than the file.
        l.intermediate_buffer_size = f.b.len().max(1);
        l
    };
    let mut dec = Decoder::new(Patched { b: f.b, patches: &patches, pos: 0 }).map(|d| d.with_limits(tl.clone())).map_err(map_err)?;
    if dec.dimensions().map_err(map_err)? != (w, h) || (dec.get_chunk_type() == ChunkType::Tile) != tiled {
        return Err(err("inconsistent image directory"));
    }
    let ct = dec.colortype().map_err(map_err)?;
    let alpha_first = matches!(extra.first(), Some(1 | 2));
    let gray_alpha = alpha_first || (extra.is_empty() && spp == 2);
    let (out_layout, chunk_spp) = match ct {
        _ if palette.is_some() => (ChannelLayout::Rgb, 1),
        tiff::ColorType::Multiband { num_samples, .. } if later_alpha.is_some() => (
            if color == 1 {
                ChannelLayout::GrayA
            } else if color == 4 {
                ChannelLayout::CmykA
            } else {
                ChannelLayout::Rgba
            },
            usize::from(num_samples),
        ),
        tiff::ColorType::Gray(_) => (ChannelLayout::Gray, 1),
        tiff::ColorType::Multiband { num_samples, .. } if photometric <= 1 => {
            (if gray_alpha { ChannelLayout::GrayA } else { ChannelLayout::Gray }, usize::from(num_samples))
        }
        tiff::ColorType::RGB(_) => (ChannelLayout::Rgb, 3),
        tiff::ColorType::YCbCr(_) if ycbcr => (ChannelLayout::Rgb, 3),
        tiff::ColorType::RGBA(_) => (ChannelLayout::Rgba, 4),
        tiff::ColorType::CMYK(_) => (ChannelLayout::Cmyk, 4),
        tiff::ColorType::CMYKA(_) => (ChannelLayout::CmykA, 5),
        other => return Err(CodecError::unsupported(F, format!("colour type {other:?}"))),
    };
    let out_layout = match out_layout {
        ChannelLayout::Rgb if lab => ChannelLayout::Lab,
        ChannelLayout::Rgba if lab => ChannelLayout::LabA,
        _ if lab => return Err(err("Lab requires three colour samples")),
        layout => layout,
    };
    let chunk_spp = if planar { 1 } else { chunk_spp };
    if matches!(src, Src::Bits(_)) && (out_layout.channels() > 1 || spp != 1) && palette.is_none() {
        return Err(CodecError::unsupported(F, format!("{bits}-bit samples with {spp} samples per pixel")));
    }
    if (!planar && palette.is_none() && chunk_spp < out_layout.channels()) || (planar && out_layout.channels() as u64 > spp) {
        return Err(err("fewer samples than the colour type needs"));
    }
    let out = match (&palette, src) {
        (Some(_), Src::U16) => SampleType::U16,
        (Some(_), _) => SampleType::U8,
        _ => src.out(),
    };
    if whole {
        limits.check(w, h, out_layout, out)?;
    } else {
        limits.check_size(w, h)?;
    }
    // Decompression-bomb guard: no compression method expands data by more than a few thousand
    // times (Deflate at most ~1032:1, LZW ~2730:1, PackBits 128:1), so a file far too small for
    // its declared size is refused before the image is allocated. CCITT Group 4 codes a blank row
    // of a strip or tile in one bit (a V0 code), so its bound is the chunk width (the decoder
    // reads at most 65535): a blank landscape A4 page at 600 dpi, 7016 px wide, compresses past
    // 4096:1 (Groups 3 and 2 are not decoded). Uncompressed data may be up to three quarters
    // missing (that decodes with a `Truncated` warning).
    let stored = u64::from(w).saturating_mul(u64::from(h)).saturating_mul(spp).saturating_mul(bits).div_ceil(8);
    let compression = f.tag_uint(dir, ifd::TAG_COMPRESSION).unwrap_or(1);
    let ratio: u64 = match compression {
        1 => 4,
        32773 => 130,
        4 => cw.clamp(4096, 65_535),
        _ => 4096,
    };
    if stored > (f.b.len() as u64).saturating_mul(ratio).saturating_add(1 << 20) {
        return Err(err(format!("a {} byte file cannot hold a {w}x{h} image", f.b.len())));
    }

    let (wu, hu) = (w as usize, h as usize);
    let (cw, ch) = (usize::try_from(cw).map_err(|_| err("tile too wide"))?, usize::try_from(ch).map_err(|_| err("tile too tall"))?);
    let across = wu.div_ceil(cw);
    let down = hu.div_ceil(ch);
    let chunks_per_plane = across.checked_mul(down).ok_or_else(|| err("too many tiles"))?;
    let planes_in_file = if planar { spp as usize } else { 1 };
    let total = if tiled { dec.tile_count() } else { dec.strip_count() }.map_err(map_err)?;
    if Some(total as usize) != chunks_per_plane.checked_mul(planes_in_file) {
        return Err(err("strip or tile count does not match the image size"));
    }
    // One chunk's decoded bytes, clipped to the image: the scratch buffer may hold a little
    // more (the `tiff` crate reads whole tiles in some planar cases) but never an amount that
    // only a hostile tile size could ask for.
    let chunk_bytes = cw
        .min(wu)
        .checked_mul(ch.min(hu))
        .and_then(|px| px.checked_mul(chunk_spp))
        .and_then(|s| s.checked_mul(src.bytes()))
        .ok_or_else(|| CodecError::LimitExceeded("tile size".into()))?;
    let scratch_cap = chunk_bytes.saturating_mul(2).max(64 << 20).min(limits.alloc_usize());
    // The floating-point predictor makes the `tiff` crate read each row of a tile at its full
    // stored width (TileWidth, not clipped to the image) into a buffer of its own, outside the
    // scratch buffer: that row must fit the same cap.
    if f.tag_uint(dir, TAG_PREDICTOR) == Some(3) {
        let stored_row = cw.checked_mul(chunk_spp).and_then(|n| n.checked_mul(src.bytes()));
        if stored_row.is_none_or(|n| n > scratch_cap) {
            return Err(CodecError::LimitExceeded(format!("a {cw} sample wide predicted tile row")));
        }
    }
    if jpeg_frame_bytes > scratch_cap as u64 {
        return Err(CodecError::LimitExceeded(format!("a {jpeg_frame_bytes} byte JPEG strip or tile")));
    }
    let mut lay = Layout {
        w: wu,
        src,
        out,
        out_layout,
        chunk_spp,
        planar,
        planes: if planar { out_layout.channels() } else { 1 },
        cw,
        across,
        chunks_per_plane,
        invert: invert && palette.is_none(),
        premultiplied: !keep_associated && out_layout.has_alpha() && alpha_kind == Some(1),
        alpha_sample: later_alpha,
        palette,
        scratch_cap,
    };
    // The decode's working memory shares `max_alloc` with the output: each band worker holds an
    // open decoder (its chunk tables) and, unless strips decode in place, one chunk's scratch
    // buffer (for JPEG the `tiff` crate also holds a decoded copy of the chunk). The first chunk
    // of a plane is the largest in it (the others are the same size or clipped at the image's
    // edge), and no chunk may ask for more than that. As many workers run at once as fit beside
    // the output; when not even one does, the image is refused before anything is allocated.
    let out_row = lay.out_row();
    let band_bytes = out_row.checked_mul(ch.min(hu)).ok_or_else(|| CodecError::LimitExceeded("band size".into()))?;
    let first = dec.image_chunk_buffer_layout(0).map_err(map_err)?;
    let mut largest = first.len;
    if planes_in_file > 1 {
        let plane1 = u32::try_from(chunks_per_plane).map_err(|_| err("too many tiles"))?;
        largest = largest.max(dec.image_chunk_buffer_layout(plane1).map_err(map_err)?.len);
    }
    drop(dec);
    let in_place = lay.direct() && first.len == band_bytes && first.row_stride.map(|s| s.get()) == Some(out_row);
    let scratch = if in_place { 0 } else { largest };
    if scratch > lay.scratch_cap {
        return Err(CodecError::LimitExceeded(format!("a {scratch} byte strip or tile")));
    }
    lay.scratch_cap = scratch;
    let tables = u64::from(total).saturating_mul(DECODER_BYTES_PER_CHUNK);
    let jpeg_copy = if matches!(compression, 6 | 7) { largest as u64 } else { 0 };
    let per_worker = (scratch as u64).saturating_add(jpeg_copy).saturating_add(tables);
    let ycbcr = ycbcr.then(|| tiff_ycbcr::YCbCr::of(f, dir, compression, if out == SampleType::U16 { 65535.0 } else { 255.0 }));
    let associated = keep_associated && out_layout.has_alpha() && alpha_kind == Some(1);
    // A palette image has fewer samples than output channels and leaves nothing out.
    let left_out = (spp as usize).saturating_sub(out_layout.channels());
    Ok(Prepared {
        w,
        h,
        lay,
        band_rows: ch.min(hu),
        patches,
        tl,
        per_worker,
        ycbcr,
        lab: lab.then_some(photometric == 8),
        bits,
        float: format == 3,
        associated,
        extra_channels: (left_out > 0).then_some(DecodeWarning::ExtraChannels { count: left_out }),
    })
}

/// The smallest piece of a buffer one worker zeroes. Without a floor, rayon splits a byte
/// iterator down to single bytes when workers steal from each other, and on a pool with a hundred
/// or more workers the nested splits overflow a worker's 2 MiB stack.
#[cfg(not(target_arch = "wasm32"))]
const ZERO_PIECE: usize = 1 << 20;

/// Appends `len` zero bytes to `v` on all cores, in pieces of at least [`ZERO_PIECE`] bytes.
#[cfg(not(target_arch = "wasm32"))]
fn extend_zeros(v: &mut Vec<u8>, len: usize) {
    use rayon::prelude::*;
    v.par_extend(rayon::iter::repeat_n(0u8, len).with_min_len(ZERO_PIECE));
}

/// `v` refilled with `len` zero bytes, reusing its allocation when it is large enough.
fn refill_zeroed(mut v: Vec<u8>, len: usize) -> Result<Vec<u8>, CodecError> {
    if v.capacity() < len {
        drop(v);
        return zeroed(len);
    }
    v.clear();
    #[cfg(not(target_arch = "wasm32"))]
    extend_zeros(&mut v, len);
    #[cfg(target_arch = "wasm32")]
    v.resize(len, 0);
    Ok(v)
}

/// A zero-filled buffer, allocated fallibly. On native targets the zeroing (and the first
/// touch of every page, which dominates on a fresh multi-hundred-megabyte buffer) is spread over
/// all cores.
fn zeroed(len: usize) -> Result<Vec<u8>, CodecError> {
    let mut v = Vec::new();
    v.try_reserve_exact(len).map_err(|_| CodecError::LimitExceeded(format!("cannot allocate {len} bytes for the image")))?;
    // The capacity is already there: this only writes the zeros.
    #[cfg(not(target_arch = "wasm32"))]
    extend_zeros(&mut v, len);
    #[cfg(target_arch = "wasm32")]
    v.resize(len, 0);
    Ok(v)
}

/// Chunks decoded and chunks whose data ended early.
#[derive(Default, Clone, Copy)]
struct Tally {
    decoded: usize,
    missing: usize,
}

impl std::ops::Add for Tally {
    type Output = Tally;
    fn add(self, o: Tally) -> Tally {
        Tally { decoded: self.decoded + o.decoded, missing: self.missing + o.missing }
    }
}

/// Bytes an open `tiff` decoder keeps per chunk: its offset and its byte count, as `u64`s.
const DECODER_BYTES_PER_CHUNK: u64 = 16;

/// Threads the band decode may run on.
fn worker_threads() -> usize {
    #[cfg(not(target_arch = "wasm32"))]
    return rayon::current_num_threads().max(1);
    #[cfg(target_arch = "wasm32")]
    return 1;
}

/// How many band workers, each holding `per_worker` bytes, fit in `max_alloc` beside the `held`
/// bytes already allocated (at most `threads`, at least one), or a limit error when none does.
fn budget_workers(held: u64, per_worker: u64, max_alloc: u64, threads: usize) -> Result<usize, CodecError> {
    let threads = threads.max(1);
    let room = max_alloc.saturating_sub(held);
    let fit = room.checked_div(per_worker).map_or(threads, |n| usize::try_from(n).unwrap_or(usize::MAX));
    if fit == 0 {
        return Err(CodecError::LimitExceeded(format!(
            "decoding needs {per_worker} bytes of strip or tile scratch beside {held} bytes of image, exceeding max_alloc {max_alloc}"
        )));
    }
    Ok(fit.min(threads))
}

/// Bands each parallel task decodes, one after the other: one band per task when every thread
/// may hold a worker, else the bands split into `workers` runs so that no more than `workers`
/// decoders and scratch buffers are ever alive at once.
fn bands_per_task(bands: usize, workers: usize, threads: usize) -> usize {
    if workers >= threads { 1 } else { bands.div_ceil(workers.max(1)).max(1) }
}

/// Decodes the bands from `first` on into `data` (`band_bytes` each), in parallel on native
/// targets (one decoder and scratch buffer per worker, at most `workers` of them at once).
#[cfg(not(target_arch = "wasm32"))]
fn decode_bands(p: &Prepared, b: &[u8], data: &mut [u8], band_bytes: usize, first: usize, workers: usize) -> Result<Tally, CodecError> {
    use rayon::prelude::*;
    let band_bytes = band_bytes.max(1);
    let per_task = bands_per_task(data.len().div_ceil(band_bytes), workers, worker_threads());
    data.par_chunks_mut(band_bytes.saturating_mul(per_task))
        .enumerate()
        .map_init(
            || p.open(b).map(|d| (d, Vec::new())).map_err(|e| e.to_string()),
            |worker, (t, task)| {
                let (dec, scratch) = worker.as_mut().map_err(|e| err(e.clone()))?;
                decode_task(&p.lay, dec, scratch, first.saturating_add(t.saturating_mul(per_task)), task, band_bytes)
            },
        )
        .try_reduce(Tally::default, |a, b| Ok(a + b))
}

/// Decodes the bands from `first` on into `data` (`band_bytes` each), one after the other.
#[cfg(target_arch = "wasm32")]
fn decode_bands(p: &Prepared, b: &[u8], data: &mut [u8], band_bytes: usize, first: usize, _workers: usize) -> Result<Tally, CodecError> {
    decode_task(&p.lay, &mut p.open(b)?, &mut Vec::new(), first, data, band_bytes.max(1))
}

/// Decodes the consecutive bands in `task` (the first is band `b0`), one after the other.
fn decode_task(
    lay: &Layout,
    dec: &mut Decoder<Patched<'_>>,
    scratch: &mut Vec<u8>,
    b0: usize,
    task: &mut [u8],
    band_bytes: usize,
) -> Result<Tally, CodecError> {
    let mut tally = Tally::default();
    for (i, band) in task.chunks_mut(band_bytes).enumerate() {
        tally = tally + decode_band(lay, dec, scratch, b0.saturating_add(i), band)?;
    }
    Ok(tally)
}

/// Decodes band `b` (one strip, or one row of tiles, in every plane) into its output rows.
fn decode_band(lay: &Layout, dec: &mut Decoder<Patched<'_>>, scratch: &mut Vec<u8>, b: usize, band: &mut [u8]) -> Result<Tally, CodecError> {
    let out_row = lay.out_row();
    let rows = band.len() / out_row.max(1);
    let px = lay.out_channels() * lay.out.bytes();
    let mut tally = Tally::default();
    for plane in 0..lay.planes {
        for col in 0..lay.across {
            let chunk = lay
                .sample_of(plane)
                .checked_mul(lay.chunks_per_plane)
                .and_then(|c| c.checked_add(b.checked_mul(lay.across)?))
                .and_then(|c| c.checked_add(col))
                .and_then(|c| u32::try_from(c).ok())
                .ok_or_else(|| err("chunk index out of range"))?;
            let pref = dec.image_chunk_buffer_layout(chunk).map_err(map_err)?;
            let stride = pref.row_stride.map(|s| s.get()).ok_or_else(|| err("empty chunk row"))?;
            // In place: the strip's decoded bytes are exactly its output rows.
            if lay.direct() && pref.len == band.len() && stride == out_row {
                match dec.read_chunk_bytes(chunk, band) {
                    Ok(()) => tally.decoded += 1,
                    Err(e) if is_eof(&e) => tally.missing += 1,
                    Err(e) => return Err(map_err(e)),
                }
                continue;
            }
            if pref.len > lay.scratch_cap {
                return Err(CodecError::LimitExceeded(format!("a {} byte strip or tile", pref.len)));
            }
            if scratch.len() < pref.len {
                scratch
                    .try_reserve_exact(pref.len - scratch.len())
                    .map_err(|_| CodecError::LimitExceeded(format!("cannot allocate {} bytes for a strip or tile", pref.len)))?;
                scratch.resize(pref.len, 0);
            }
            let buf = scratch.get_mut(..pref.len).ok_or_else(|| err("scratch buffer"))?;
            match dec.read_chunk_bytes(chunk, buf) {
                Ok(()) => tally.decoded += 1,
                Err(e) if is_eof(&e) => {
                    tally.missing += 1;
                    continue;
                }
                Err(e) => return Err(map_err(e)),
            }
            let x0 = col * lay.cw;
            let n = lay.cw.min(lay.w.saturating_sub(x0));
            for (src_row, dst_row) in buf.chunks_exact(stride).zip(band.chunks_exact_mut(out_row)).take(rows) {
                let Some(dst) = dst_row.get_mut(x0 * px..(x0 + n) * px) else { continue };
                convert_row(lay, src_row, dst, n, plane);
            }
        }
    }
    finish_band(lay, band);
    Ok(tally)
}

/// Converts `n` pixels of one decoded chunk row into output pixels (`plane` for planar data).
fn convert_row(lay: &Layout, src: &[u8], dst: &mut [u8], n: usize, plane: usize) {
    let och = lay.out_channels();
    if let Some(map) = &lay.palette {
        let ob = lay.out.bytes();
        for (i, d) in dst.chunks_exact_mut(och * ob).take(n).enumerate() {
            let index = sample_index(lay.src, src, i);
            let Some(rgb) = map.get(index) else { continue };
            for (c, v) in d.chunks_exact_mut(ob).zip(rgb) {
                if ob == 1 {
                    c.copy_from_slice(&[(v >> 8) as u8]);
                } else {
                    c.copy_from_slice(&v.to_ne_bytes());
                }
            }
        }
        return;
    }
    if lay.copyable() {
        if let Some(s) = src.get(..dst.len()) {
            dst.copy_from_slice(s);
        }
        return;
    }
    if lay.planar {
        transfer(lay.src, src, 1, 0, dst, lay.out, och, plane, n);
    } else {
        for k in 0..och {
            transfer(lay.src, src, lay.chunk_spp, lay.sample_of(k), dst, lay.out, och, k, n);
        }
    }
}

/// The value of pixel `i` in a row of one-sample indices (palette and sub-byte gray).
fn sample_index(src: Src, row: &[u8], i: usize) -> usize {
    match src {
        Src::Bits(bits) => {
            let bits = usize::from(bits);
            let bit = i * bits;
            let byte = row.get(bit / 8).copied().unwrap_or(0);
            usize::from((byte >> (8 - bits - bit % 8)) & ((1u8 << bits) - 1))
        }
        Src::U8 => row.get(i).copied().map_or(0, usize::from),
        Src::U16 => row.get(i * 2..i * 2 + 2).and_then(|s| s.try_into().ok()).map_or(0, |s| usize::from(u16::from_ne_bytes(s))),
        _ => 0,
    }
}

/// Copies sample `si` of each of `n` decoded pixels (`sspp` samples each) to output channel
/// `di` (`dch` channels), converting the sample type.
#[allow(clippy::too_many_arguments)]
fn transfer(src: Src, row: &[u8], sspp: usize, si: usize, dst: &mut [u8], out: SampleType, dch: usize, di: usize, n: usize) {
    let ob = out.bytes();
    if let Src::Bits(bits) = src {
        let max = (1u32 << bits) - 1;
        for (i, d) in dst.chunks_exact_mut(dch * ob).take(n).enumerate() {
            if let Some(d) = d.get_mut(di) {
                *d = (sample_index(src, row, i) as u32 * 255 / max) as u8;
            }
        }
        return;
    }
    let sb = src.bytes();
    if src.is_identity() {
        // Same sample type: a strided copy.
        if sb == 1 {
            for (d, s) in dst.iter_mut().skip(di).step_by(dch).zip(row.iter().skip(si).step_by(sspp)).take(n) {
                *d = *s;
            }
        } else {
            for (d, s) in dst.chunks_exact_mut(ob).skip(di).step_by(dch).zip(row.chunks_exact(sb).skip(si).step_by(sspp)).take(n) {
                d.copy_from_slice(s);
            }
        }
        return;
    }
    for (s, d) in row.chunks_exact(sspp * sb).zip(dst.chunks_exact_mut(dch * ob)).take(n) {
        let (Some(s), Some(d)) = (s.get(si * sb..(si + 1) * sb), d.get_mut(di * ob..(di + 1) * ob)) else { continue };
        match src {
            Src::U32 => {
                let v = s.try_into().map_or(0, u32::from_ne_bytes);
                d.copy_from_slice(&((v >> 16) as u16).to_ne_bytes());
            }
            Src::U64 => {
                let v = s.try_into().map_or(0, u64::from_ne_bytes);
                d.copy_from_slice(&((v >> 48) as u16).to_ne_bytes());
            }
            Src::F64 => {
                let v = s.try_into().map_or(0.0, f64::from_ne_bytes);
                d.copy_from_slice(&(v as f32).to_ne_bytes());
            }
            _ => d.copy_from_slice(s),
        }
    }
}

/// Applies what the stored samples leave to the reader: WhiteIsZero inversion of the gray
/// channel, and turning associated (premultiplied) alpha into straight alpha.
fn finish_band(lay: &Layout, band: &mut [u8]) {
    if !lay.invert && !lay.premultiplied {
        return;
    }
    let ch = lay.out_channels();
    let ob = lay.out.bytes();
    let color = lay.out_layout.color_channels();
    for p in band.chunks_exact_mut(ch * ob) {
        match lay.out {
            SampleType::U8 => {
                if lay.invert
                    && let Some(g) = p.first_mut()
                {
                    *g = 255 - *g;
                }
                if lay.premultiplied {
                    let a = u32::from(p.get(ch - 1).copied().unwrap_or(255));
                    for c in p.iter_mut().take(color) {
                        *c = (u32::from(*c) * 255 + a / 2).checked_div(a).unwrap_or(0).min(255) as u8;
                    }
                }
            }
            SampleType::U16 => {
                let get = |p: &[u8], i: usize| p.get(i * 2..i * 2 + 2).and_then(|s| s.try_into().ok()).map_or(0, u16::from_ne_bytes);
                let a = u32::from(get(p, ch - 1));
                for i in 0..color {
                    let mut v = u32::from(get(p, i));
                    if lay.invert && i == 0 {
                        v = 65535 - v;
                    }
                    if lay.premultiplied {
                        v = (v * 65535 + a / 2).checked_div(a).unwrap_or(0).min(65535);
                    }
                    if let Some(s) = p.get_mut(i * 2..i * 2 + 2) {
                        s.copy_from_slice(&(v as u16).to_ne_bytes());
                    }
                }
            }
            SampleType::F16 | SampleType::F32 => {
                let get = |p: &[u8], i: usize| -> f32 {
                    if ob == 2 {
                        p.get(i * 2..i * 2 + 2).and_then(|s| s.try_into().ok()).map_or(0.0, |s| f16::from_bits(u16::from_ne_bytes(s)).to_f32())
                    } else {
                        p.get(i * 4..i * 4 + 4).and_then(|s| s.try_into().ok()).map_or(0.0, f32::from_ne_bytes)
                    }
                };
                let a = get(p, ch - 1);
                for i in 0..color {
                    let mut v = get(p, i);
                    if lay.invert && i == 0 {
                        v = 1.0 - v;
                    }
                    if lay.premultiplied && a > 0.0 {
                        v /= a;
                    }
                    if ob == 2 {
                        if let Some(s) = p.get_mut(i * 2..i * 2 + 2) {
                            s.copy_from_slice(&f16::from_f32(v).to_bits().to_ne_bytes());
                        }
                    } else if let Some(s) = p.get_mut(i * 4..i * 4 + 4) {
                        s.copy_from_slice(&v.to_ne_bytes());
                    }
                }
            }
        }
    }
}

// Encoding

/// Bytes written with TIFF type UNDEFINED (7), as required for ICC.
struct Undefined<'a>(&'a [u8]);

impl TiffValue for Undefined<'_> {
    const BYTE_LEN: u8 = 1;
    const FIELD_TYPE: Type = Type::UNDEFINED;
    fn count(&self) -> usize {
        self.0.len()
    }
    fn data(&self) -> Cow<'_, [u8]> {
        Cow::Borrowed(self.0)
    }
}

macro_rules! custom_colortype {
    ($name:ident, $inner:ty, $photo:expr, $bits:expr, $fmt:expr, int) => {
        struct $name;
        impl TiffColorType for $name {
            type Inner = $inner;
            const TIFF_VALUE: PhotometricInterpretation = $photo;
            const BITS_PER_SAMPLE: &'static [u16] = $bits;
            const SAMPLE_FORMAT: &'static [SampleFormat] = $fmt;
            fn horizontal_predict(row: &[Self::Inner], result: &mut Vec<Self::Inner>) {
                let n = Self::SAMPLE_FORMAT.len();
                let n = n.min(row.len());
                result.extend_from_slice(&row[..n]);
                result.extend(row.iter().zip(&row[n..]).map(|(p, c)| c.wrapping_sub(*p)));
            }
        }
    };
    ($name:ident, $inner:ty, $photo:expr, $bits:expr, $fmt:expr, float) => {
        struct $name;
        impl TiffColorType for $name {
            type Inner = $inner;
            const TIFF_VALUE: PhotometricInterpretation = $photo;
            const BITS_PER_SAMPLE: &'static [u16] = $bits;
            const SAMPLE_FORMAT: &'static [SampleFormat] = $fmt;
            fn horizontal_predict(row: &[Self::Inner], result: &mut Vec<Self::Inner>) {
                result.extend_from_slice(row);
            }
        }
    };
}

use PhotometricInterpretation as PI;
custom_colortype!(GrayA8, u8, PI::BlackIsZero, &[8, 8], &[SampleFormat::Uint; 2], int);
custom_colortype!(GrayA16, u16, PI::BlackIsZero, &[16, 16], &[SampleFormat::Uint; 2], int);
custom_colortype!(GrayA32F, f32, PI::BlackIsZero, &[32, 32], &[SampleFormat::IEEEFP; 2], float);
custom_colortype!(CmykA16, u16, PI::CMYK, &[16; 5], &[SampleFormat::Uint; 5], int);
custom_colortype!(CmykA32F, f32, PI::CMYK, &[32; 5], &[SampleFormat::IEEEFP; 5], float);

custom_colortype!(Lab8, u8, PI::CIELab, &[8; 3], &[SampleFormat::Uint; 3], int);
custom_colortype!(Lab16, u16, PI::CIELab, &[16; 3], &[SampleFormat::Uint; 3], int);
custom_colortype!(LabA8, u8, PI::CIELab, &[8; 4], &[SampleFormat::Uint; 4], int);
custom_colortype!(LabA16, u16, PI::CIELab, &[16; 4], &[SampleFormat::Uint; 4], int);

// TIFF chroma uses signed a*256 (CIELab) or offset a*256 (ICCLab); our U16 uses (a+128)*257.
fn convert_ab(data: &mut [u8], channels: usize, sample: SampleType, signed: bool, to_file: bool) {
    match sample {
        SampleType::U8 if signed => {
            for pixel in data.chunks_exact_mut(channels) {
                pixel[1] ^= 128;
                pixel[2] ^= 128;
            }
        }
        SampleType::U16 => {
            for pixel in data.chunks_exact_mut(channels * 2) {
                for c in [1, 2] {
                    let v = u16::from_ne_bytes([pixel[c * 2], pixel[c * 2 + 1]]);
                    let value = if to_file {
                        let a = ((f64::from(v) - 32896.) * 256. / 257.).round().clamp(-32768., 32767.);
                        if signed { (a as i16) as u16 } else { (a + 32768.) as u16 }
                    } else {
                        let a = if signed { f64::from(v as i16) } else { f64::from(v) - 32768. };
                        (a * 257. / 256. + 32896.).round().clamp(0., 65535.) as u16
                    };
                    pixel[c * 2..c * 2 + 2].copy_from_slice(&value.to_ne_bytes());
                }
            }
        }
        _ => {}
    }
}

struct TagSet<'a> {
    exif: Option<lightcraft_tiff::IfdBuilder>,
    icc: Option<&'a [u8]>,
    xmp: Option<&'a [u8]>,
    dpi: Option<(f32, f32)>,
    text: Vec<(Tag, &'a str)>,
    alpha: bool,
    photoshop_resources: Option<&'a [u8]>,
    photoshop_layers: Option<&'a [u8]>,
    /// An image pyramid level: written with `NewSubfileType` 1 (reduced resolution).
    reduced: bool,
}

/// Canonical DPI fraction: integer resolutions use n/1; fractional values retain 0.001 dpi.
fn dpi_rational(dpi: f32) -> Rational {
    let n = (dpi * 1000.0).round() as u32;
    let (mut a, mut b) = (n, 1000);
    while b != 0 {
        (a, b) = (b, a % b);
    }
    Rational { n: n / a, d: 1000 / a }
}

/// Writes one image directory. (The `tiff` encoder only compresses through `write_data`, which
/// takes every sample at once.)
fn write_one<C, K>(enc: &mut TiffEncoder<&mut Cursor<Vec<u8>>, K>, w: u32, h: u32, data: &[C::Inner], tags: &TagSet<'_>) -> tiff::TiffResult<()>
where
    C: TiffColorType,
    [C::Inner]: TiffValue,
    K: TiffKind,
{
    let mut pointers = Vec::new();
    if let Some(exif) = &tags.exif {
        for (&tag, fields) in &exif.children {
            pointers.push((tag, tiff_exif::write_directory(enc, fields)?));
        }
    }
    let mut im = enc.new_image::<C>(w, h)?;
    if let Some((x, y)) = tags.dpi {
        im.resolution_unit(ResolutionUnit::Inch);
        im.x_resolution(dpi_rational(x));
        im.y_resolution(dpi_rational(y));
    }
    let d = im.encoder();
    if tags.reduced {
        d.write_tag(Tag::Unknown(ifd::TAG_NEW_SUBFILE_TYPE), 1u32)?;
    }
    if tags.alpha {
        // 2 = unassociated alpha
        d.write_tag(Tag::ExtraSamples, &[2u16][..])?;
    }
    if let Some(icc) = tags.icc {
        d.write_tag(Tag::IccProfile, Undefined(icc))?;
    }
    if let Some(xmp) = tags.xmp {
        d.write_tag(Tag::Unknown(TAG_XMP), xmp)?;
    }
    for (tag, s) in &tags.text {
        d.write_tag(*tag, *s)?;
    }
    if let Some(exif) = &tags.exif {
        tiff_exif::write_fields(d, exif, |tag| !tags.text.iter().any(|(t, _)| t.to_u16() == tag))?;
    }
    for (tag, offset) in pointers {
        d.write_tag(Tag::Unknown(tag), offset)?;
    }
    if let Some(r) = tags.photoshop_resources {
        d.write_tag(Tag::Unknown(TAG_PHOTOSHOP), r)?;
    }
    if let Some(l) = tags.photoshop_layers {
        d.write_tag(Tag::Unknown(TAG_IMAGE_SOURCE_DATA), Undefined(l))?;
    }
    im.write_data(data)
}

/// Writes the image with the colour type matching its layout and sample type.
fn write_image<K: TiffKind>(enc: &mut TiffEncoder<&mut Cursor<Vec<u8>>, K>, img: &Image, tags: &TagSet<'_>) -> tiff::TiffResult<()> {
    use ChannelLayout as L;
    use SampleType as S;
    let (w, h) = img.dimensions();
    let u16s = || img.to_u16_samples().unwrap_or_default();
    let f32s = || img.to_f32_samples().unwrap_or_default();
    let d8 = img.data();
    match (img.layout(), img.sample_type()) {
        (L::Gray, S::U8) => write_one::<colortype::Gray8, K>(enc, w, h, d8, tags),
        (L::Gray, S::U16) => write_one::<colortype::Gray16, K>(enc, w, h, &u16s(), tags),
        (L::Gray, S::F32) => write_one::<colortype::Gray32Float, K>(enc, w, h, &f32s(), tags),
        (L::GrayA, S::U8) => write_one::<GrayA8, K>(enc, w, h, d8, tags),
        (L::GrayA, S::U16) => write_one::<GrayA16, K>(enc, w, h, &u16s(), tags),
        (L::GrayA, S::F32) => write_one::<GrayA32F, K>(enc, w, h, &f32s(), tags),
        (L::Rgb, S::U8) => write_one::<colortype::RGB8, K>(enc, w, h, d8, tags),
        (L::Rgb, S::U16) => write_one::<colortype::RGB16, K>(enc, w, h, &u16s(), tags),
        (L::Rgb, S::F32) => write_one::<colortype::RGB32Float, K>(enc, w, h, &f32s(), tags),
        (L::Rgba, S::U8) => write_one::<colortype::RGBA8, K>(enc, w, h, d8, tags),
        (L::Rgba, S::U16) => write_one::<colortype::RGBA16, K>(enc, w, h, &u16s(), tags),
        (L::Rgba, S::F32) => write_one::<colortype::RGBA32Float, K>(enc, w, h, &f32s(), tags),
        (L::Cmyk, S::U8) => write_one::<colortype::CMYK8, K>(enc, w, h, d8, tags),
        (L::Cmyk, S::U16) => write_one::<colortype::CMYK16, K>(enc, w, h, &u16s(), tags),
        (L::Cmyk, S::F32) => write_one::<colortype::CMYK32Float, K>(enc, w, h, &f32s(), tags),
        (L::CmykA, S::U8) => write_one::<colortype::CMYKA8, K>(enc, w, h, d8, tags),
        (L::CmykA, S::U16) => write_one::<CmykA16, K>(enc, w, h, &u16s(), tags),
        (L::CmykA, S::F32) => write_one::<CmykA32F, K>(enc, w, h, &f32s(), tags),
        (L::Lab | L::LabA, _) => {
            let sample = if img.sample_type() == S::U8 { S::U8 } else { S::U16 };
            let mut file = img.convert(img.layout(), sample);
            let channels = file.layout().channels();
            convert_ab(file.data_mut(), channels, sample, true, true);
            let u16s = || file.to_u16_samples().unwrap_or_default();
            match (file.layout(), sample) {
                (L::Lab, S::U8) => write_one::<Lab8, K>(enc, w, h, file.data(), tags),
                (L::Lab, _) => write_one::<Lab16, K>(enc, w, h, &u16s(), tags),
                (_, S::U8) => write_one::<LabA8, K>(enc, w, h, file.data(), tags),
                _ => write_one::<LabA16, K>(enc, w, h, &u16s(), tags),
            }
        }
        (l, s) => Err(io::Error::new(io::ErrorKind::InvalidInput, format!("unsupported {l:?} {s:?}")).into()),
    }
}

/// Writes the image pyramid after the full image: each level half the size of the one before
/// (rounded up), colour and alpha only, until the longer side is at most
/// [`crate::TIFF_PYRAMID_MIN`]. An image already that small gets no levels.
fn write_pyramid<K: TiffKind>(enc: &mut TiffEncoder<&mut Cursor<Vec<u8>>, K>, img: &Image, tags: &TagSet<'_>) -> tiff::TiffResult<()> {
    let mut level: Option<Image> = None;
    loop {
        let prev = level.as_ref().unwrap_or(img);
        let (w, h) = prev.dimensions();
        if w.max(h) <= crate::TIFF_PYRAMID_MIN {
            return Ok(());
        }
        let next = half_size(prev).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e.to_string()))?;
        write_image::<K>(enc, &next, tags)?;
        level = Some(next);
    }
}

/// `img` at half its size, rounded up, by averaging each 2×2 block (an odd last row or column
/// averages what it has). Colour is weighted by alpha, so transparent pixels don't darken
/// the edges of what they surround. Rows are worked in parallel on native targets.
fn half_size(img: &Image) -> Result<Image, CodecError> {
    let (w, h) = img.dimensions();
    let (nw, nh) = (w.div_ceil(2).max(1), h.div_ceil(2).max(1));
    let layout = img.layout();
    let sample = img.sample_type();
    let ch = layout.channels();
    let bps = sample.bytes();
    let src_row = (w as usize).checked_mul(ch).and_then(|n| n.checked_mul(bps)).ok_or_else(|| CodecError::encode(F, "image row size overflows"))?;
    let out_row = (nw as usize).checked_mul(ch).and_then(|n| n.checked_mul(bps)).ok_or_else(|| CodecError::encode(F, "pyramid row size overflows"))?;
    let len = out_row.checked_mul(nh as usize).ok_or_else(|| CodecError::encode(F, "pyramid level size overflows"))?;
    if img.data().len() < src_row.saturating_mul(h as usize) {
        return Err(CodecError::encode(F, "image buffer is shorter than its dimensions"));
    }
    let mut out = zeroed(len)?;
    let level = Level { data: img.data(), w: w as usize, h: h as usize, ch, sample, src_row, alpha: layout.has_alpha() };
    #[cfg(not(target_arch = "wasm32"))]
    {
        use rayon::prelude::*;
        out.par_chunks_mut(out_row.max(1)).enumerate().for_each(|(y, row)| level.row(y, row));
    }
    #[cfg(target_arch = "wasm32")]
    out.chunks_mut(out_row.max(1)).enumerate().for_each(|(y, row)| level.row(y, row));
    let mut half = Image::from_raw(nw, nh, layout, sample, out)?;
    half.icc = img.icc.clone();
    Ok(half)
}

/// The source of one [`half_size`] level.
struct Level<'a> {
    data: &'a [u8],
    w: usize,
    h: usize,
    ch: usize,
    sample: SampleType,
    src_row: usize,
    /// The last channel is alpha.
    alpha: bool,
}

impl Level<'_> {
    /// Source row `y` as numbers (empty past the bottom).
    fn samples(&self, y: usize) -> Vec<f64> {
        let Some(row) = (y < self.h).then(|| self.data.get(y * self.src_row..(y + 1) * self.src_row)).flatten() else { return Vec::new() };
        match self.sample {
            SampleType::U8 => row.iter().map(|&v| f64::from(v)).collect(),
            SampleType::U16 => row.as_chunks::<2>().0.iter().map(|b| f64::from(u16::from_ne_bytes(*b))).collect(),
            SampleType::F32 => row.as_chunks::<4>().0.iter().map(|b| f64::from(f32::from_ne_bytes(*b))).collect(),
            SampleType::F16 => row.as_chunks::<2>().0.iter().map(|b| f64::from(f16::from_bits(u16::from_ne_bytes(*b)).to_f32())).collect(),
        }
    }

    /// Writes output row `y` into `out`.
    fn row(&self, y: usize, out: &mut [u8]) {
        let rows = [self.samples(y * 2), self.samples(y * 2 + 1)];
        let ch = self.ch;
        let bps = self.sample.bytes();
        let mut sums = vec![0f64; ch];
        for (x, px) in out.chunks_exact_mut(ch * bps).enumerate() {
            sums.iter_mut().for_each(|s| *s = 0.0);
            let (mut n, mut weight) = (0f64, 0f64);
            for row in rows.iter().filter(|r| !r.is_empty()) {
                for sx in [x * 2, x * 2 + 1].into_iter().filter(|&sx| sx < self.w) {
                    let Some(p) = row.get(sx * ch..(sx + 1) * ch) else { continue };
                    let a = if self.alpha { p.last().copied().unwrap_or(1.0) } else { 1.0 };
                    for (c, (sum, v)) in sums.iter_mut().zip(p).enumerate() {
                        *sum += if self.alpha && c + 1 == ch { *v } else { v * a };
                    }
                    n += 1.0;
                    weight += a;
                }
            }
            for (c, (sum, dst)) in sums.iter().zip(px.chunks_exact_mut(bps)).enumerate() {
                let v = if self.alpha && c + 1 == ch {
                    sum / n.max(1.0)
                } else if weight > 0.0 {
                    sum / weight
                } else {
                    0.0
                };
                match self.sample {
                    SampleType::U8 => dst.copy_from_slice(&[v.round().clamp(0.0, 255.0) as u8]),
                    SampleType::U16 => dst.copy_from_slice(&(v.round().clamp(0.0, 65535.0) as u16).to_ne_bytes()),
                    SampleType::F32 => dst.copy_from_slice(&(v as f32).to_ne_bytes()),
                    SampleType::F16 => dst.copy_from_slice(&f16::from_f32(v as f32).to_bits().to_ne_bytes()),
                }
            }
        }
    }
}

/// Classic TIFF offsets are 32-bit: a file that may grow past this is written as BigTIFF.
const CLASSIC_LIMIT: u64 = u32::MAX as u64;

/// An upper estimate of the file size: the uncompressed samples plus every tag payload plus
/// room for the directory and strip tables.
fn estimated_size(img: &Image, tags: &TagSet<'_>) -> u64 {
    let payloads = [tags.icc, tags.xmp, tags.photoshop_resources, tags.photoshop_layers].iter().flatten().map(|p| p.len() as u64).sum::<u64>();
    let exif_bytes = tags
        .exif
        .iter()
        .flat_map(|root| std::iter::once(root).chain(root.children.values()))
        .flat_map(|dir| dir.entries.values())
        .fold(0u64, |sum, value| sum.saturating_add((value.count() as u64).saturating_mul(value.field_type().size() as u64).saturating_add(20)));
    let text = tags.text.iter().map(|(_, s)| s.len() as u64).sum::<u64>().saturating_add(exif_bytes);
    // Strip tables: one offset and one count per strip of about 1 MB.
    let tables = (img.data().len() as u64 / (1 << 20) + 1) * 16;
    (img.data().len() as u64).saturating_add(payloads).saturating_add(text).saturating_add(tables).saturating_add(1 << 20)
}

pub(crate) fn encode(src: &Image, plan: Plan, opts: &EncodeOptions) -> Result<Vec<u8>, CodecError> {
    let img = src.converted(plan.layout, plan.sample);
    let compression = match opts.tiff_compression {
        TiffCompression::None => tiff::encoder::Compression::Uncompressed,
        TiffCompression::Lzw => tiff::encoder::Compression::Lzw,
        TiffCompression::Deflate => tiff::encoder::Compression::Deflate(tiff::encoder::DeflateLevel::Balanced),
        TiffCompression::PackBits => tiff::encoder::Compression::Packbits,
    };
    let predictor = if !img.sample_type().is_float() && matches!(opts.tiff_compression, TiffCompression::Lzw | TiffCompression::Deflate) {
        tiff::encoder::Predictor::Horizontal
    } else {
        tiff::encoder::Predictor::None
    };
    let text: Vec<(Tag, &str)> = if opts.embed_metadata {
        img.meta
            .text
            .iter()
            .filter_map(|(k, v)| TEXT_TAGS.iter().find(|(_, key)| key.eq_ignore_ascii_case(k)).map(|(t, _)| (*t, v.as_str())))
            .filter(|(_, v)| v.is_ascii() && !v.contains('\0'))
            .collect()
    } else {
        Vec::new()
    };
    // TIFF writes no Orientation tag (= 1): keep the XMP from contradicting it.
    let xmp = if opts.embed_metadata { img.meta.xmp.as_deref().map(|x| crate::orientation::encoded_xmp(x, opts.keep_orientation)) } else { None };
    let tags = TagSet {
        exif: if opts.embed_metadata { img.meta.exif.as_deref().and_then(tiff_exif::read) } else { None },
        icc: if opts.embed_icc { img.icc.as_deref() } else { None },
        xmp: xmp.as_deref().map(str::as_bytes),
        dpi: if opts.embed_metadata { img.meta.dpi.filter(|d| d.0 > 0.0 && d.1 > 0.0) } else { None },
        text,
        alpha: img.layout().has_alpha(),
        // Document content, not metadata: written whenever present.
        photoshop_resources: img.meta.photoshop_resources.as_deref().filter(|r| !r.is_empty()),
        photoshop_layers: img.meta.photoshop_layers.as_deref().filter(|l| !l.is_empty()),
        reduced: false,
    };
    // A pyramid level holds the colour and alpha only, with the profile so it shows the same.
    let level_tags = TagSet {
        exif: None,
        icc: tags.icc,
        xmp: None,
        dpi: None,
        text: Vec::new(),
        alpha: tags.alpha,
        photoshop_resources: None,
        photoshop_layers: None,
        reduced: true,
    };

    // BigTIFF when asked, or when the file could pass the 4 GiB a classic TIFF can address. A
    // classic write that still runs out of 32-bit offsets (compression grew the data) is redone
    // as BigTIFF.
    let write = |big: bool| -> tiff::TiffResult<Vec<u8>> {
        let mut cursor = Cursor::new(Vec::new());
        if big {
            let mut enc = TiffEncoder::new_big(&mut cursor)?.with_compression(compression).with_predictor(predictor);
            write_image::<TiffKindBig>(&mut enc, &img, &tags)?;
            if opts.tiff_pyramid {
                write_pyramid::<TiffKindBig>(&mut enc, &img, &level_tags)?;
            }
        } else {
            let mut enc = TiffEncoder::new(&mut cursor)?.with_compression(compression).with_predictor(predictor);
            write_image::<TiffKindStandard>(&mut enc, &img, &tags)?;
            if opts.tiff_pyramid {
                write_pyramid::<TiffKindStandard>(&mut enc, &img, &level_tags)?;
            }
        }
        Ok(cursor.into_inner())
    };
    let estimate = estimated_size(&img, &tags);
    // The pyramid adds at most a third of the image (1/4 + 1/16 + …).
    let estimate = if opts.tiff_pyramid { estimate.saturating_add(img.data().len() as u64 / 3) } else { estimate };
    let big = opts.tiff_bigtiff || estimate > CLASSIC_LIMIT;
    match write(big) {
        Ok(v) => Ok(v),
        Err(tiff::TiffError::IntSizeError) if !big => write(true).map_err(|e| CodecError::encode(F, e)),
        Err(e) => Err(CodecError::encode(F, e)),
    }
}

#[cfg(test)]
mod shared_directory_tests {
    use super::*;
    use lightcraft_tiff::{ByteOrder, IfdBuilder, ImageData, TiffWriter, Value};

    fn associated_fixture(bits: u16, format: u16, data: Vec<u8>, gray: bool) -> Vec<u8> {
        let channels = if gray { 2 } else { 4 };
        let mut ifd = IfdBuilder::new()
            .with(256, Value::Long(vec![1]))
            .with(257, Value::Long(vec![1]))
            .with(258, Value::Short(vec![bits; channels]))
            .with(259, Value::Short(vec![1]))
            .with(262, Value::Short(vec![if gray { 0 } else { 2 }]))
            .with(277, Value::Short(vec![channels as u16]))
            .with(284, Value::Short(vec![1]))
            .with(338, Value::Short(vec![1]))
            .with(339, Value::Short(vec![format; channels]));
        ifd.set_image(ImageData::Strips { rows_per_strip: 1, strips: vec![data] });
        TiffWriter::default().write(&[ifd]).expect("valid associated-alpha TIFF")
    }

    #[test]
    fn shared_directory_tiff_color_path_preserves_integer_associated_samples() {
        for bits in [8u16, 16] {
            let (stored, straight) = if bits == 8 {
                (vec![1, 2, 3, 128], vec![2, 4, 6, 128])
            } else {
                let bytes = |values: [u16; 4]| values.into_iter().flat_map(u16::to_le_bytes).collect::<Vec<_>>();
                (bytes([1, 2, 3, 32768]), bytes([2, 4, 6, 32768]))
            };
            let bytes = associated_fixture(bits, 1, stored.clone(), false);
            let device = decode_for_color(&bytes, &Limits::default()).expect("device samples");
            assert_eq!(device.data(), stored);
            assert!(device.associated_alpha);
            assert_eq!(device.source_bit_depth, Some(bits as u8));
            assert_eq!(device.source_float, Some(false));
            let normal = decode(&bytes, &Limits::default()).expect("straight samples");
            assert_eq!(normal.data(), straight);
            assert!(!normal.associated_alpha);
        }
    }

    #[test]
    fn shared_directory_tiff_color_path_preserves_float_associated_samples() {
        let bytes_of = |values: [f32; 4]| values.into_iter().flat_map(f32::to_le_bytes).collect::<Vec<_>>();
        let stored = bytes_of([0.125, 0.25, 0.375, 0.5]);
        let bytes = associated_fixture(32, 3, stored.clone(), false);
        let device = decode_for_color(&bytes, &Limits::default()).expect("float device samples");
        assert_eq!(device.data(), stored);
        assert!(device.associated_alpha);
        assert_eq!(device.source_bit_depth, Some(32));
        assert_eq!(device.source_float, Some(true));
        let normal = decode(&bytes, &Limits::default()).expect("float straight samples");
        assert_eq!(normal.data(), bytes_of([0.25, 0.5, 0.75, 0.5]));
        assert!(!normal.associated_alpha);
    }

    #[test]
    fn shared_directory_tiff_color_path_keeps_white_is_zero_inversion() {
        let bytes = associated_fixture(8, 1, vec![10, 128], true);
        let device = decode_for_color(&bytes, &Limits::default()).expect("inverted device samples");
        assert_eq!(device.data(), [245, 128]);
        assert!(device.associated_alpha);
        let normal = decode(&bytes, &Limits::default()).expect("straight gray samples");
        assert_eq!(normal.data(), [255, 128]);
    }

    #[test]
    fn shared_directory_photoshop_payloads_are_borrowed_in_all_layouts() {
        for order in [ByteOrder::Little, ByteOrder::Big] {
            for big in [false, true] {
                let resources = b"8BIM resources";
                let layers = b"Adobe Photoshop Document Data Block";
                let ifd = IfdBuilder::new().with(TAG_PHOTOSHOP, Value::Byte(resources.to_vec())).with(TAG_IMAGE_SOURCE_DATA, Value::Undefined(layers.to_vec()));
                let bytes = TiffWriter::new(order, big).write(&[ifd]).expect("valid private tags");
                let tags = photoshop_tags(&bytes);
                assert_eq!(tags, (Some(resources.as_slice()), Some(layers.as_slice())));
                let file = File::parse(&bytes).expect("header");
                let dir = file.ifd(file.first_ifd).expect("directory");
                assert_eq!(tags.0.expect("resources").as_ptr(), file.tag_bytes(&dir, TAG_PHOTOSHOP).expect("shared view").as_ptr());
            }
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod zeroing_tests;
