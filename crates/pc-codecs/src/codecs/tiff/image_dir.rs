//! Writes one image directory: its tags, its strips and their tables.

use std::borrow::Cow;
use std::io::{self, Cursor};

use tiff::encoder::colortype::ColorType;
use tiff::encoder::compression::{CompressionAlgorithm, Deflate, DeflateLevel};
use tiff::encoder::{Compression, DirectoryEncoder, Predictor, Rational, TiffEncoder, TiffKind, TiffValue};
use tiff::tags::{CompressionMethod, ResolutionUnit, Tag, Type};

use super::{TAG_IMAGE_SOURCE_DATA, TAG_PHOTOSHOP, TAG_XMP, TagSet, ifd, tiff_exif};

/// Deflate strips compressed before they are written out: bounds what is held beside the file to
/// about 64 MB.
const BATCH: usize = 64;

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

/// Canonical DPI fraction: integer resolutions use n/1; fractional values retain 0.001 dpi.
fn dpi_rational(dpi: f32) -> Rational {
    let n = (dpi * 1000.0).round() as u32;
    let (mut a, mut b) = (n, 1000);
    while b != 0 {
        (a, b) = (b, a % b);
    }
    Rational { n: n / a, d: 1000 / a }
}

/// Writes one image directory. The `tiff` encoder only compresses through `write_data`, which
/// takes every sample at once and works through the strips on one core, so a Deflate image of
/// several strips goes through [`write_deflate_strips`].
pub(super) fn write_one<C, K>(enc: &mut TiffEncoder<&mut Cursor<Vec<u8>>, K>, w: u32, h: u32, data: &[C::Inner], tags: &TagSet<'_>) -> tiff::TiffResult<()>
where
    C: ColorType,
    C::Inner: Sync,
    [C::Inner]: TiffValue,
    K: TiffKind,
{
    let mut pointers = Vec::new();
    if let Some(exif) = &tags.exif {
        for (&tag, fields) in &exif.children {
            pointers.push((tag, tiff_exif::write_directory(enc, fields)?));
        }
    }
    if let Compression::Deflate(level) = tags.compression
        && let Some(rows) = rows_per_strip::<C>(w, h)
    {
        return write_deflate_strips::<C, K>(enc, (w, h), rows, data, tags, pointers, level);
    }
    let mut im = enc.new_image::<C>(w, h)?;
    write_tags(im.encoder(), tags, pointers)?;
    im.write_data(data)
}

/// Writes `tags` into an image directory that already has the tags every image gets. `pointers`
/// are the offsets of the EXIF directories, by tag.
fn write_tags<K: TiffKind>(
    d: &mut DirectoryEncoder<'_, &mut Cursor<Vec<u8>>, K>,
    tags: &TagSet<'_>,
    pointers: Vec<(u16, K::OffsetType)>,
) -> tiff::TiffResult<()> {
    if let Some((x, y)) = tags.dpi {
        d.write_tag(Tag::ResolutionUnit, ResolutionUnit::Inch)?;
        d.write_tag(Tag::XResolution, dpi_rational(x))?;
        d.write_tag(Tag::YResolution, dpi_rational(y))?;
    }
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
    Ok(())
}

/// Rows per strip as the `tiff` encoder chooses them (about 1 MB of samples), or `None` when one
/// strip holds the whole image.
fn rows_per_strip<C: ColorType>(w: u32, h: u32) -> Option<u32> {
    let row_bytes = u64::from(w) * C::BITS_PER_SAMPLE.len() as u64 * u64::from(<C::Inner as TiffValue>::BYTE_LEN);
    let rows = 1_000_000u64.div_ceil(row_bytes.max(1)) as u32;
    (w > 0 && h > rows).then_some(rows)
}

/// Writes one image directory in Deflate strips of `rows` rows (from [`rows_per_strip`]),
/// compressed in parallel: each is a zlib stream of its own. Every tag and strip goes where the
/// `tiff` encoder's `write_data` puts it, so the file is the same byte for byte.
fn write_deflate_strips<C, K>(
    enc: &mut TiffEncoder<&mut Cursor<Vec<u8>>, K>,
    (w, h): (u32, u32),
    rows: u32,
    data: &[C::Inner],
    tags: &TagSet<'_>,
    pointers: Vec<(u16, K::OffsetType)>,
    level: DeflateLevel,
) -> tiff::TiffResult<()>
where
    C: ColorType,
    C::Inner: Sync,
    [C::Inner]: TiffValue,
    K: TiffKind,
{
    #[cfg(not(target_arch = "wasm32"))]
    use rayon::prelude::*;

    let channels = C::BITS_PER_SAMPLE.len();
    let row_samples = w as usize * channels;
    let data = row_samples
        .checked_mul(h as usize)
        .and_then(|samples| data.get(..samples))
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Input data slice is undersized for provided dimensions"))?;

    let mut d = enc.image_directory()?;
    d.write_tag(Tag::ImageWidth, w)?;
    d.write_tag(Tag::ImageLength, h)?;
    d.write_tag(Tag::Compression, CompressionMethod::Deflate)?;
    d.write_tag(Tag::Predictor, tags.predictor)?;
    d.write_tag(Tag::PhotometricInterpretation, C::TIFF_VALUE)?;
    d.write_tag(Tag::RowsPerStrip, rows)?;
    d.write_tag(Tag::SamplesPerPixel, u16::try_from(channels)?)?;
    d.write_tag(Tag::XResolution, Rational { n: 1, d: 1 })?;
    d.write_tag(Tag::YResolution, Rational { n: 1, d: 1 })?;
    d.write_tag(Tag::ResolutionUnit, ResolutionUnit::None)?;
    write_tags(&mut d, tags, pointers)?;

    let predictor = tags.predictor;
    let compress = |strip: &[C::Inner]| compress_strip::<C>(strip, row_samples, predictor, level);
    let strip_samples = row_samples * rows as usize;
    let mut offsets: Vec<K::OffsetType> = Vec::new();
    let mut byte_counts: Vec<K::OffsetType> = Vec::new();
    for batch in data.chunks(strip_samples * BATCH) {
        #[cfg(not(target_arch = "wasm32"))]
        let strips: io::Result<Vec<Vec<u8>>> = batch.par_chunks(strip_samples).map(compress).collect();
        #[cfg(target_arch = "wasm32")]
        let strips: io::Result<Vec<Vec<u8>>> = batch.chunks(strip_samples).map(compress).collect();
        for strip in strips? {
            offsets.push(K::convert_offset(d.write_data(strip.as_slice())?)?);
            byte_counts.push(strip.len().try_into()?);
        }
    }

    d.write_tag(Tag::BitsPerSample, C::BITS_PER_SAMPLE)?;
    d.write_tag(Tag::SampleFormat, C::SAMPLE_FORMAT)?;
    d.write_tag(Tag::StripOffsets, K::convert_slice(&offsets))?;
    d.write_tag(Tag::StripByteCounts, K::convert_slice(&byte_counts))?;
    d.finish()
}

/// The zlib stream of one strip, its rows differenced first when `predictor` asks for it.
fn compress_strip<C>(strip: &[C::Inner], row_samples: usize, predictor: Predictor, level: DeflateLevel) -> io::Result<Vec<u8>>
where
    C: ColorType,
    [C::Inner]: TiffValue,
{
    let mut out = Vec::new();
    let mut deflate = Deflate::with_level(level);
    if predictor == Predictor::Horizontal {
        let mut differences = Vec::with_capacity(strip.len());
        for row in strip.chunks_exact(row_samples) {
            C::horizontal_predict(row, &mut differences);
        }
        deflate.write_to(&mut out, &differences.as_slice().data())?;
    } else {
        deflate.write_to(&mut out, &strip.data())?;
    }
    Ok(out)
}
