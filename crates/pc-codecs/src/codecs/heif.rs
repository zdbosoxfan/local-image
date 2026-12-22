//! HEIF / HEIC (the iPhone and Mac photo format), read-only: see [`crate::ASYMMETRIC_EXCEPTIONS`].
//!
//! Decoding lives in the optional `craft-heif` crate from craft-libs (heic-rs, a pure-Rust HEVC
//! still-picture decoder, with libheif's colour conversion), enabled by this crate's `heif`
//! feature and imported as `photocraft_heif`. Without it, HEIF files are
//! still detected and opening one is an [`CodecError::Unsupported`] error, never a panic.
//!
//! HEIF records orientation in the container (`irot`/`imir`, plus a `clap` crop), not in EXIF,
//! so those are applied by the decoder and the EXIF Orientation is rewritten to 1. Its EXIF tag
//! only mirrors what the container already says, and applying it as well would turn the photo
//! twice.

use crate::Format;
use crate::error::CodecError;
use crate::image::Image;
use crate::options::Limits;

const F: Format = Format::Heif;

/// The reason given when this build has no HEIF decoder.
#[cfg(not(feature = "heif"))]
pub(crate) const NOT_IN_BUILD: &str = "HEIC/HEIF support isn't included in this build of Local Image";

#[cfg(not(feature = "heif"))]
pub(crate) fn decode(_bytes: &[u8], _limits: &Limits, _keep_orientation: bool) -> Result<Image, CodecError> {
    Err(CodecError::unsupported(F, NOT_IN_BUILD))
}

/// The most samples one decode may write, even when a caller raises `max_pixels`.
#[cfg(feature = "heif")]
const MAX_OUTPUT_SAMPLES: u64 = 1 << 30;

#[cfg(feature = "heif")]
fn err(e: photocraft_heif::Error) -> CodecError {
    match e {
        photocraft_heif::Error::Unsupported(what) => CodecError::unsupported(F, what),
        photocraft_heif::Error::Limit(what) => CodecError::LimitExceeded(what),
        photocraft_heif::Error::Malformed(what) => CodecError::malformed(F, what),
    }
}

#[cfg(feature = "heif")]
pub(crate) fn decode(bytes: &[u8], limits: &Limits, keep_orientation: bool) -> Result<Image, CodecError> {
    use crate::cicp::Cicp;
    use crate::image::{ChannelLayout, Metadata, SampleType};

    // The container alone: the declared size is checked before any pixel is decoded.
    let info = photocraft_heif::probe(bytes).map_err(err)?;
    let layout = if info.has_alpha { ChannelLayout::Rgba } else { ChannelLayout::Rgb };
    let sample = if info.bit_depth > 8 { SampleType::U16 } else { SampleType::U8 };
    let (w, h) = if keep_orientation { (info.coded_width, info.coded_height) } else { (info.width, info.height) };
    // craft-heif writes 16-bit RGB(A) whatever the coded depth, next to the 16-bit coded planes
    // (4:2:0 is three bytes a declared pixel, an alpha plane two more), and this adapter holds it
    // next to the output image. The planes stay alive until craft-heif returns, so a transform
    // (rotation, mirror, crop) copies the 16-bit image beside both: a rotated 8-bit RGB image
    // peaks near 3 + 6 + 6 = 15 bytes a pixel inside the decoder. This check charges the 16-bit
    // image plus the larger of the planes and the output (nine bytes a pixel for 8-bit RGB); the
    // transform's copy is not charged.
    let channels = layout.channels() as u64;
    let planes = if info.has_alpha { 5 } else { 3 };
    let peak = 2 * channels + (channels * sample.bytes() as u64).max(planes);
    limits.check_bytes(w, h, peak)?;
    // The coded image is decoded in full before any clean-aperture crop or rotation, so a small
    // visible image must not hide a large coded allocation.
    if !keep_orientation && (info.coded_width, info.coded_height) != (w, h) {
        limits.check_bytes(info.coded_width, info.coded_height, peak)?;
    }
    // The coded pictures can be larger than the declared size: each is held at its SPS's
    // uncropped size, and a grid's tiles may cover up to twice its canvas. craft-heif checks
    // those against `max_pixels` before decoding, so it gets the pixel limit as craft's own
    // adapter passes it; `max_alloc` as pixels would refuse files whose coded size is padded
    // past what they declare. The output-sample cap holds even when a caller raises the limits.
    let max_pixels = limits.max_pixels.min(MAX_OUTPUT_SAMPLES / channels);
    // The corpus references are Apple's decodes, so match Apple's chroma upsampling.
    let options = photocraft_heif::Options { max_pixels, apply_transforms: !keep_orientation, chroma: photocraft_heif::Chroma::Apple };
    let decoded = photocraft_heif::decode(bytes, &options).map_err(err)?;
    // The decoder re-reads the container; trust its output's shape, not the probe's.
    let layout = if decoded.has_alpha { ChannelLayout::Rgba } else { ChannelLayout::Rgb };
    let sample = if decoded.bit_depth > 8 { SampleType::U16 } else { SampleType::U8 };
    // A grid's payload can declare a larger canvas than the `ispe` checked above: hold the
    // 16-bit image and the output copy of the real one to `max_alloc` before making the copy.
    let channels = layout.channels() as u64;
    limits.check_bytes(decoded.width, decoded.height, 2 * channels + channels * sample.bytes() as u64)?;
    // Written straight from the 16-bit samples, rounded to the nearest code as `Image::convert`
    // does, so no second 16-bit copy adds to the peak.
    let data = match sample {
        SampleType::U8 => decoded.data.iter().map(|&v| ((u32::from(v) + 128) / 257) as u8).collect(),
        _ => decoded.data.iter().flat_map(|v| v.to_ne_bytes()).collect(),
    };
    let mut img = Image::from_raw(decoded.width, decoded.height, layout, sample, data)?;
    img.icc = decoded.icc;
    img.cicp = Some(Cicp { primaries: decoded.colour.primaries, transfer: decoded.colour.transfer });
    img.source_bit_depth = Some(decoded.bit_depth);
    img.source_float = Some(false);
    img.meta = Metadata {
        exif: decoded.exif.map(|e| if keep_orientation { e } else { lightcraft_tiff::exif::upright(&e).into_owned() }),
        xmp: decoded.xmp.map(|x| if keep_orientation { x } else { lightcraft_meta::upright_xmp(&x).into_owned() }),
        ..Default::default()
    };
    Ok(img)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(not(feature = "heif"))]
    #[test]
    fn without_the_feature_heif_is_a_clear_unsupported_error() {
        let header = b"\0\0\0\x18ftypheic\0\0\0\0mif1heic";
        assert_eq!(crate::detect(header), Some(F), "still recognised");
        let r = crate::decode(header);
        assert!(
            matches!(&r, Err(CodecError::Unsupported { format: Format::Heif, reason }) if reason.contains("isn't included in this build of Local Image")),
            "{r:?}"
        );
        assert!(!crate::caps(F).read);
    }

    #[cfg(feature = "heif")]
    #[test]
    fn with_the_feature_heif_is_readable_and_errors_map() {
        assert!(crate::caps(F).read);
        let r = crate::decode(b"\0\0\0\x18ftypmsf1\0\0\0\0msf1hevc");
        assert!(matches!(&r, Err(CodecError::Unsupported { format: Format::Heif, reason }) if reason.contains("sequence")), "{r:?}");
        assert!(matches!(crate::decode_as(F, b""), Err(CodecError::Malformed { .. } | CodecError::Unsupported { .. })));
    }

    /// Found by the `decode_heif` fuzz target: a malformed box makes heic-rs 0.1.1 slice out of range
    /// (`boxes.rs:130`, "slice index starts at 24 but ends at 16"). It must be an error, not a crash.
    #[cfg(feature = "heif")]
    const HEIC_RS_BOX_PANIC: [u8; 72] = [
        0x00, 0x00, 0x00, 0x24, 0x66, 0x74, 0x79, 0x70, 0x68, 0x65, 0x69, 0x63, 0x00, 0x00, 0x00, 0x00, 0x6d, 0x69, 0x66, 0x31, 0x4d, 0x69, 0x50, 0x72, 0x6d,
        0x69, 0x61, 0x66, 0x4d, 0x69, 0x48, 0x42, 0x72, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x6d, 0x65, 0x74, 0x61, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x10, 0x75, 0x75, 0x69, 0x64, 0x00, 0x00, 0x00, 0x00, 0x03, 0x08, 0x08, 0x08, 0x00, 0x03, 0x01, 0x03, 0x70, 0x00, 0xa8, 0x00,
    ];

    /// The decoder's 16-bit RGB is held next to the coded planes, then next to the output image,
    /// so an 8-bit RGB HEIC is budgeted at nine bytes a declared pixel, not the output's three.
    /// This fixture's SPS codes more pixels than its `ispe` declares; that padding must not
    /// count against `max_alloc`.
    #[cfg(feature = "heif")]
    #[test]
    fn a_heic_is_checked_against_its_decode_peak() {
        let bytes = include_bytes!("../../../lc-codecs/tests/fixtures/shared-decode-heic/checker-64.heic");
        let peak = 64 * 64 * 3 * 3;
        let with = |max_alloc| crate::decode_with(bytes, &crate::DecodeOptions { limits: Limits { max_alloc, ..Default::default() }, ..Default::default() });
        assert!(matches!(with(peak - 1), Err(CodecError::LimitExceeded(_))));
        assert_eq!(with(peak).unwrap().dimensions(), (64, 64));
    }

    /// A 10-bit HLG HEIF (a camera's "HDR HEIF") is linear Rec. 2020 light for the Library: BT.2408's
    /// 75 % reference white is 1.0 and the signal above it stays above 1.0. An SDR profile beside
    /// the `nclx` describes the encoded samples, so it is not kept.
    #[cfg(feature = "heif")]
    #[test]
    fn an_hlg_heif_is_linear_rec2020_for_the_library() {
        use photocraft_heif::testdata::{Prop, Spec, build};
        // BT.2020 primaries, HLG transfer, BT.2020 matrix, full range; a neutral ramp
        for props in [vec![Prop::Nclx(9, 18, 9, true)], vec![Prop::Icc(b"SDR profile".to_vec()), Prop::Nclx(9, 18, 9, true)]] {
            let bytes = build(&Spec { bit_depth: 10, props, ..Spec::new(64, 8, &|x, _| [(x * 16) as u16, 512, 512]) });
            let img = crate::decode_as_for_color(F, &bytes, &Limits::default()).unwrap();
            assert_eq!(img.color_hint, Some(crate::ColorHint::linear_rec2020()));
            assert_eq!(img.icc, None);
            assert_eq!((img.source_bit_depth, img.source_float), (Some(10), Some(false)), "the file's sample format");
            // 768 / 1023 is HLG's reference white
            assert!((img.get(48, 0, 1) - 1.0).abs() < 0.05, "{}", img.get(48, 0, 1));
            assert!(img.get(63, 0, 1) > 1.5, "highlights are kept: {}", img.get(63, 0, 1));
        }
    }

    #[cfg(feature = "heif")]
    #[test]
    fn a_heic_rs_panic_is_a_malformed_file_error() {
        assert_eq!(crate::detect(&HEIC_RS_BOX_PANIC), Some(Format::Heif));
        for opts in [crate::DecodeOptions::default(), crate::DecodeOptions { keep_orientation: true, ..Default::default() }] {
            let r = crate::decode_with(&HEIC_RS_BOX_PANIC, &opts);
            assert!(matches!(r, Err(CodecError::Malformed { format: Format::Heif, .. })), "{r:?}");
        }
    }
}
