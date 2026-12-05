//! Magic-number detection, extensions, and the capability table
//! (including the symmetric read/write guarantee).

use crate::common;
use common::*;
use photocraft_codecs::*;

// Symmetric guarantee

#[test]
fn every_enabled_format_is_symmetric_or_whitelisted() {
    for f in Format::ALL {
        let c = caps(f);
        if !(c.read || c.write) {
            continue;
        }
        if c.read && c.write {
            continue;
        }
        let exc = ASYMMETRIC_EXCEPTIONS.iter().find(|(g, _)| *g == f);
        let (_, reason) = exc.unwrap_or_else(|| panic!("{f:?} is enabled but not symmetric (read={}, write={})", c.read, c.write));
        assert!(reason.len() > 20, "{f:?} exception needs a real reason");
    }
}

#[test]
fn exceptions_are_documented_and_unique() {
    for (i, (f, reason)) in ASYMMETRIC_EXCEPTIONS.iter().enumerate() {
        assert!(!reason.is_empty());
        assert!(ASYMMETRIC_EXCEPTIONS[i + 1..].iter().all(|(g, _)| g != f));
    }
}

#[test]
fn default_build_formats_all_symmetric() {
    let expected = [
        Format::Png,
        Format::Jpeg,
        Format::Tiff,
        Format::WebP,
        Format::Gif,
        Format::Bmp,
        Format::Tga,
        Format::Ico,
        Format::Pnm,
        Format::Qoi,
        Format::OpenExr,
        Format::Hdr,
    ];
    for f in expected {
        assert!(caps(f).read && caps(f).write, "{f:?}");
    }
}

#[test]
fn avif_never_readable() {
    assert!(!caps(Format::Avif).read);
    assert_eq!(caps(Format::Avif).write, cfg!(feature = "avif"));
    assert!(matches!(decode_as(Format::Avif, b"\0\0\0\x1cftypavif"), Err(CodecError::Unsupported { .. })));
}

#[test]
fn heif_is_detected_always_and_readable_only_with_the_feature() {
    let header = b"\0\0\0\x18ftypheic\0\0\0\0mif1heic";
    assert_eq!(detect(header), Some(Format::Heif));
    assert_eq!(from_extension("IMG_0001.HEIC"), Some(Format::Heif));
    assert_eq!(caps(Format::Heif).read, cfg!(feature = "heif"));
    assert!(!caps(Format::Heif).write);
    assert!(ASYMMETRIC_EXCEPTIONS.iter().any(|(f, _)| *f == Format::Heif));
    // Either way a bare header is an error, never a panic.
    assert!(decode_as(Format::Heif, header).is_err());
}

#[test]
fn detect_heif_brands() {
    assert_eq!(detect(b"\0\0\0\x18ftypheic\0\0\0\0mif1heic"), Some(Format::Heif));
    assert_eq!(detect(b"\0\0\0\x18ftypmif1\0\0\0\0mif1heic"), Some(Format::Heif), "generic major brand");
    assert_eq!(detect(b"\0\0\0\x18ftypheix\0\0\0\0mif1heix"), Some(Format::Heif), "10-bit");
    assert_eq!(detect(b"\0\0\0\x18ftypmsf1\0\0\0\0msf1hevc"), Some(Format::Heif), "image sequence");
    assert_eq!(detect(b"\0\0\0\x18ftypmif1\0\0\0\0mif1avif"), Some(Format::Avif), "AVIF wins over the generic brand");
    assert_eq!(detect(b"\0\0\0\x18ftypisom\0\0\0\0isommp41"), None, "mp4 is not HEIF");
    assert_eq!(detect(b"\0\0\0\x14ftypqt  \0\0\0\0qt  "), None, "QuickTime is not HEIF");
}

#[test]
fn caps_are_internally_consistent() {
    for f in Format::ALL {
        let c = caps(f);
        assert!(!c.depths.is_empty() && !c.layouts.is_empty(), "{f:?}");
        assert_eq!(c.alpha, c.layouts.iter().any(|l| l.has_alpha()), "{f:?} alpha flag vs layouts");
        assert!(!f.extensions().is_empty() && !f.name().is_empty() && f.mime_type().starts_with("image/"));
    }
}

// Detection

#[test]
fn detect_encoded_output_of_every_format() {
    for f in writable_formats() {
        let img = test_image(ChannelLayout::Rgba, SampleType::U8);
        let bytes = encode(&img, f, &EncodeOptions::default()).unwrap();
        assert_eq!(detect(&bytes), Some(f));
    }
}

#[test]
fn detect_identifies_magic_numbers_and_rejects_near_misses() {
    let mut bmp = b"BM".to_vec();
    bmp.resize(54, 0);
    let cases: &[(&str, &[u8], Option<Format>)] = &[
        ("png", b"\x89PNG\r\n\x1a\n\0\0", Some(Format::Png)),
        ("jpeg", &[0xFF, 0xD8, 0xFF, 0xE0], Some(Format::Jpeg)),
        ("truncated jpeg", &[0xFF, 0xD8], None),
        ("little-endian tiff", b"II*\0\x08\0\0\0", Some(Format::Tiff)),
        ("big-endian tiff", b"MM\0*\0\0\0\x08", Some(Format::Tiff)),
        ("little-endian bigtiff", b"II+\0\x08\0\0\0", Some(Format::Tiff)),
        ("big-endian bigtiff", b"MM\0+\0\x08\0\0", Some(Format::Tiff)),
        ("webp", b"RIFF\x10\0\0\0WEBPVP8L", Some(Format::WebP)),
        ("riff wave", b"RIFF\x10\0\0\0WAVEfmt ", None),
        ("gif87a", b"GIF87a\x01\0", Some(Format::Gif)),
        ("gif89a", b"GIF89a\x01\0", Some(Format::Gif)),
        ("gif90a", b"GIF90a\x01\0", None),
        ("bmp", bmp.as_slice(), Some(Format::Bmp)),
        ("bare BM", b"BM", None),
        ("ico", &[0, 0, 1, 0, 1, 0, 16, 16], Some(Format::Ico)),
        ("ico with zero images", &[0, 0, 1, 0, 0, 0], None),
        ("pnm P1", b"P1\n", Some(Format::Pnm)),
        ("pnm P2", b"P2 ", Some(Format::Pnm)),
        ("pnm P3", b"P3\t", Some(Format::Pnm)),
        ("pnm P4", b"P4\n", Some(Format::Pnm)),
        ("pnm P5", b"P5\r", Some(Format::Pnm)),
        ("pnm P6", b"P6\n", Some(Format::Pnm)),
        ("pnm P7", b"P7\n", Some(Format::Pnm)),
        ("pnm PF", b"PF\n", Some(Format::Pnm)),
        ("pnm Pf", b"Pf\n", Some(Format::Pnm)),
        ("pnm P8", b"P8\n", None),
        ("pnm without separator", b"P6x", None),
        ("qoi", b"qoif\0\0\0\x01\0\0\0\x01\x03\0", Some(Format::Qoi)),
        ("exr", &[0x76, 0x2F, 0x31, 0x01, 2, 0, 0, 0], Some(Format::OpenExr)),
        ("radiance hdr", b"#?RADIANCE\n", Some(Format::Hdr)),
        ("rgbe hdr", b"#?RGBE\n", Some(Format::Hdr)),
        ("avif", b"\0\0\0\x1cftypavif\0\0\0\0avifmif1miaf", Some(Format::Avif)),
        ("avif sequence", b"\0\0\0\x1cftypavis\0\0\0\0avismsf1miaf", Some(Format::Avif)),
        ("avif compatible brand", b"\0\0\0\x18ftypmif1\0\0\0\0mif1avif", Some(Format::Avif)),
        ("mp4 is not avif", b"\0\0\0\x18ftypisom\0\0\0\0isommp41", None),
    ];
    for (case, bytes, expected) in cases {
        assert_eq!(detect(bytes), *expected, "{case}");
    }
}
#[test]
fn detect_tga_heuristic() {
    // Uncompressed true-colour 2x2, 24 bpp.
    let mut b = vec![0u8, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 0, 2, 0, 24, 0];
    b.extend_from_slice(&[0; 12]);
    assert_eq!(detect(&b), Some(Format::Tga));
    let mut bad = b.clone();
    bad[2] = 7; // invalid image type
    assert_eq!(detect(&bad), None);
    let mut bad = b.clone();
    bad[16] = 13; // invalid depth
    assert_eq!(detect(&bad), None);
}
#[test]
fn detect_negatives() {
    assert_eq!(detect(b""), None);
    assert_eq!(detect(b"x"), None);
    assert_eq!(detect(b"hello world, this is not an image"), None);
    assert_eq!(detect(b"%PDF-1.7\n"), None);
    assert_eq!(detect(b"PK\x03\x04"), None);
    assert_eq!(detect(&[0u8; 64]), None);
}
#[test]
fn detect_random_bytes_rarely_matches_tga() {
    let mut rng = Rng::new(5);
    let hits = (0..2000).filter(|_| detect(&rng.bytes(64)) == Some(Format::Tga)).count();
    assert!(hits < 10, "{hits} false TGA positives");
}
#[test]
fn decode_unknown_is_error() {
    assert!(matches!(decode(b"garbage garbage"), Err(CodecError::UnknownFormat)));
}

// Extensions

#[test]
fn extensions_map_back() {
    for f in Format::ALL {
        for e in f.extensions() {
            assert_eq!(from_extension(e), Some(f), "{e}");
            assert_eq!(from_extension(&e.to_uppercase()), Some(f));
            assert_eq!(from_extension(&format!(".{e}")), Some(f));
            assert_eq!(from_extension(&format!("dir/file.name.{e}")), Some(f));
        }
    }
}
#[test]
fn extension_specific_cases() {
    assert_eq!(from_extension("JPG"), Some(Format::Jpeg));
    assert_eq!(from_extension("tif"), Some(Format::Tiff));
    assert_eq!(from_extension("pfm"), Some(Format::Pnm));
    assert_eq!(from_extension("pam"), Some(Format::Pnm));
    assert_eq!(from_extension("exr"), Some(Format::OpenExr));
    assert_eq!(from_extension("psd"), Some(Format::Psd));
    assert_eq!(from_extension(""), None);
    assert_eq!(from_extension("png.bak"), None);
}
#[test]
fn extensions_unique_across_formats() {
    let mut all: Vec<&str> = Format::ALL.iter().flat_map(|f| f.extensions().iter().copied()).collect();
    let n = all.len();
    all.sort();
    all.dedup();
    assert_eq!(all.len(), n);
}
