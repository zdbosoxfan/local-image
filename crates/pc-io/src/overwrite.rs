//! Overwriting the original file with an edited document, in its own format, profile, model
//! and sample depth, keeping the original's metadata.

use photocraft_codecs::{self as codecs, ChannelLayout, Format, Image};
use photocraft_color::ColorMode;
use photocraft_doc::Document;

use crate::flat::{csample, document_to_image, image_to_document, layout_for, map_bands, matte_over_white};
use crate::{ExportOptions, ExportResult, IoError};

/// Flatten for replacement in the source format, profile, model and sample depth.
/// The source metadata belongs to the photo, rather than the temporary Develop document.
/// Camera raws and formats without a read/write pair are deliberately rejected.
pub fn export_over_original(doc: &Document, original: &[u8], jpeg_quality: u8) -> Result<ExportResult, IoError> {
    use photocraft_cms::{ColorSpace, Intent, Profile, Transform};
    if crate::raw::is_raw(original) {
        return Err(IoError::Unsupported("Raw files can't be overwritten; save a copy instead".into()));
    }
    let original_psd = if crate::is_psd(original) {
        let result = crate::import("original", original)?;
        if !result.warnings.is_empty() {
            return Err(IoError::Unsupported("Animated, multi-page or damaged originals can't be overwritten; save a copy instead".into()));
        }
        Some(result.document)
    } else {
        None
    };
    let format = if original_psd.is_some() { Format::Tiff } else { codecs::detect(original).ok_or_else(|| IoError::UnknownFormat("original".into()))? };
    if !matches!(format, Format::Jpeg | Format::Png | Format::Tiff | Format::WebP) || !format.caps().read || !format.caps().write {
        return Err(IoError::Unsupported("This format can't be overwritten; save a copy instead".into()));
    }
    let source = if let Some(old) = &original_psd {
        if !matches!(old.mode, ColorMode::Rgb | ColorMode::Grayscale | ColorMode::Cmyk) {
            return Err(IoError::Unsupported("This PSD colour mode can't be overwritten; save a copy instead".into()));
        }
        let has_alpha = photocraft_psd::PsdFile::from_bytes(original)?.merged_has_alpha();
        Image::new(1, 1, layout_for(old.mode, has_alpha), csample(old.depth))?.with_icc(old.icc_profile.as_ref().map(|p| p.to_vec())).with_meta(
            codecs::Metadata {
                exif: old.metadata.exif.as_ref().map(|p| p.to_vec()),
                xmp: old.metadata.xmp.clone(),
                dpi: Some((old.resolution_dpi, old.resolution_dpi)),
                ..Default::default()
            },
        )
    } else {
        codecs::decode(original)?
    };
    if !source.warnings.is_empty() {
        return Err(IoError::Unsupported("Animated, multi-page or damaged originals can't be overwritten; save a copy instead".into()));
    }
    // The replacement is converted through ICC profiles, which have no Lab model here.
    if source.layout().is_lab() {
        return Err(IoError::Unsupported("Lab originals can't be overwritten; save a copy instead".into()));
    }
    let mut warnings = Vec::new();
    let mut img = document_to_image(doc, &mut warnings)?;
    if img.layout().has_alpha() && !source.layout().has_alpha() {
        img = matte_over_white(&img)?;
    }
    let space = |l: ChannelLayout| {
        if l.is_gray() {
            ColorSpace::Gray
        } else if l.is_cmyk() {
            ColorSpace::Cmyk
        } else {
            ColorSpace::Rgb
        }
    };
    let profile = |icc: &Option<Vec<u8>>, layout: ChannelLayout| -> Result<Profile, IoError> {
        let cs = space(layout);
        match icc {
            Some(bytes) => {
                let p = Profile::parse(bytes).map_err(|e| IoError::Unsupported(e.to_string()))?;
                if p.color_space != cs {
                    return Err(IoError::Unsupported("profile does not match the photo's colour model".into()));
                }
                Ok(p)
            }
            None => photocraft_cms::builtin::default_for(cs).cloned().ok_or_else(|| IoError::Unsupported("unknown colour space".into())),
        }
    };
    let src = profile(&img.icc, img.layout())?;
    let dst = profile(&source.icc, source.layout())?;
    let layout = source.layout();
    let sample = source.sample_type();
    if !src.same_colors(&dst) || !img.layout().same_model(layout) {
        let t = Transform::new(&src, &dst, Intent::RelativeColorimetric, true).map_err(|e| IoError::Unsupported(e.to_string()))?;
        let ss = img.layout().channels();
        let ds = layout.channels();
        img = map_bands(&img, layout, sample, |vals| {
            let mut out = vec![1.0; vals.len() / ss * ds];
            t.convert_f32(&vals, ss, &mut out, ds, true).map_err(|e| IoError::Unsupported(e.to_string()))?;
            Ok(out)
        })?;
    } else {
        img = img.convert(layout, sample);
    }
    img.icc = source.icc;
    img.meta = source.meta;
    if let Some(exif) = &mut img.meta.exif {
        drop_exif_thumbnail(exif);
    }
    // The replacement is flattened: stale private layer data must not override the new pixels.
    img.meta.photoshop_layers = None;
    if let Some(old) = original_psd {
        let mut flat = image_to_document(&doc.name, &img)?.document;
        flat.metadata.psd_resources = old.metadata.psd_resources.into_iter().filter(|(id, _, _)| !matches!(id, 1033 | 1036)).collect();
        let name = if original.get(4..6) == Some(&[0, 2]) { "psb" } else { "psd" };
        let mut out = crate::export(&flat, name, &ExportOptions::default())?;
        out.warnings.extend(warnings);
        admit_overwrite_size(out.bytes.len() as u64)?;
        return Ok(out);
    }
    let opts = codecs::EncodeOptions {
        tiff_bigtiff: original.starts_with(b"II+\0") || original.starts_with(b"MM\0+"),
        jpeg_quality: jpeg_quality.clamp(1, 100),
        embed_icc: true,
        embed_metadata: true,
        ..Default::default()
    };
    let bytes = codecs::encode(&img, format, &opts)?;
    let bytes = if format == Format::Tiff {
        lightcraft_meta::preserve_tiff_metadata(original, &bytes).map_err(|e| IoError::Unsupported(e.to_string()))?
    } else if format == Format::Jpeg {
        preserve_jpeg_metadata(original, &bytes, img.dimensions())?
    } else {
        bytes
    };
    admit_overwrite_size(bytes.len() as u64)?;
    Ok(ExportResult { bytes, warnings })
}

fn admit_overwrite_size(size: u64) -> Result<(), IoError> {
    if size > photocraft_format::read::MAX_FILE_BYTES {
        return Err(IoError::Unsupported(
            "The edited file exceeds the app's reopen limit. The original was not changed; reduce its size or export a smaller copy.".into(),
        ));
    }
    Ok(())
}

/// IFD1 describes the old thumbnail. Leave camera/EXIF/GPS entries and their original offsets
/// intact, but unlink that directory so fast thumbnail loaders decode the replacement pixels.
fn drop_exif_thumbnail(exif: &mut [u8]) {
    lightcraft_tiff::exif::drop_thumbnail(exif);
}

/// Patch dimensions in the original Exif allocation. Rebuilding its TIFF tree would
/// relocate opaque MakerNotes (including their vendor-relative/absolute pointers).
/// Only dimension entries change; old out-of-line payloads and all offsets remain.
fn update_exif_dimensions(exif: &mut [u8], width: u32, height: u32) -> Result<(), IoError> {
    lightcraft_tiff::exif::update_dimensions(exif, width, height)
        .map_err(|_| IoError::Unsupported("invalid JPEG Exif directory; cannot update dimensions safely".into()))
}

const JPEG_XMP: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";
const JPEG_EXTENDED_XMP: &[u8] = b"http://ns.adobe.com/xmp/extension/\0";
const MAX_EXTENDED_XMP: usize = 16 * 1024 * 1024;

/// RFC 1321 MD5, solely for Adobe's Extended XMP content GUID. This is a file-format
/// checksum, never an authentication or security primitive. No new dependency is needed.
fn extended_xmp_guid(bytes: &[u8]) -> String {
    const SHIFT: [u32; 16] = [7, 12, 17, 22, 5, 9, 14, 20, 4, 11, 16, 23, 6, 10, 15, 21];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be,
        0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d, 0x02441453, 0xd8a1e681, 0xe7d3fbc8,
        0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed, 0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c,
        0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665,
        0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1, 0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1,
        0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
    ];
    let mut state = [0x67452301u32, 0xefcdab89, 0x98badcfe, 0x10325476];
    let mut compress = |block: &[u8]| {
        let mut words = [0u32; 16];
        for (word, chunk) in words.iter_mut().zip(block.as_chunks::<4>().0) {
            *word = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        }
        let [mut a, mut b, mut c, mut d] = state;
        for i in 0..64 {
            let (f, g) = match i / 16 {
                0 => ((b & c) | (!b & d), i),
                1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                2 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let next = b.wrapping_add(a.wrapping_add(f).wrapping_add(K[i]).wrapping_add(words[g]).rotate_left(SHIFT[(i / 16) * 4 + i % 4]));
            (a, b, c, d) = (d, next, b, c);
        }
        for (total, value) in state.iter_mut().zip([a, b, c, d]) {
            *total = total.wrapping_add(value);
        }
    };
    let (chunks, rest) = bytes.as_chunks::<64>();
    for chunk in chunks {
        compress(chunk);
    }
    let mut tail = [0u8; 128];
    tail[..rest.len()].copy_from_slice(rest);
    tail[rest.len()] = 0x80;
    let size = if rest.len() < 56 { 64 } else { 128 };
    tail[size - 8..size].copy_from_slice(&(bytes.len() as u64).wrapping_mul(8).to_le_bytes());
    for block in tail[..size].as_chunks::<64>().0 {
        compress(block);
    }
    state.into_iter().flat_map(u32::to_le_bytes).map(|byte| format!("{byte:02X}")).collect()
}

struct ExtendedXmp {
    old_guid: String,
    new_guid: String,
    segments: Vec<Vec<u8>>,
}

/// Reassemble only a complete, coherent Extended XMP stream. The size budget is
/// checked before allocation, and gaps/overlaps/GUID mismatches never yield output.
fn normalize_extended_xmp(segments: &[&[u8]], width: u32, height: u32) -> Result<Option<ExtendedXmp>, IoError> {
    let invalid = || IoError::Unsupported("invalid or oversized JPEG Extended XMP stream".into());
    let mut chunks = Vec::new();
    let mut identity: Option<(&[u8], usize)> = None;
    for segment in segments {
        if segment[1] != 0xe1 {
            continue;
        }
        let Some(payload) = segment[4..].strip_prefix(JPEG_EXTENDED_XMP) else { continue };
        let header = payload.get(..40).ok_or_else(invalid)?;
        let guid = &header[..32];
        let len = u32::from_be_bytes(header[32..36].try_into().map_err(|_| invalid())?) as usize;
        let offset = u32::from_be_bytes(header[36..40].try_into().map_err(|_| invalid())?) as usize;
        let data = &payload[40..];
        if !guid.iter().all(u8::is_ascii_hexdigit) || len == 0 || len > MAX_EXTENDED_XMP || data.is_empty() || chunks.len() >= 4096 {
            return Err(invalid());
        }
        if offset.checked_add(data.len()).is_none_or(|end| end > len) {
            return Err(invalid());
        }
        match identity {
            Some((previous, size)) if !previous.eq_ignore_ascii_case(guid) || size != len => return Err(invalid()),
            None => identity = Some((guid, len)),
            _ => {}
        }
        chunks.push((offset, data));
    }
    let Some((guid, len)) = identity else { return Ok(None) };
    chunks.sort_by_key(|(offset, _)| *offset);
    let mut end = 0;
    for (offset, data) in &chunks {
        if *offset != end {
            return Err(invalid());
        }
        end += data.len();
    }
    if end != len {
        return Err(invalid());
    }
    let packet: Vec<u8> = chunks.into_iter().flat_map(|(_, data)| data.iter().copied()).collect();
    let old_guid = std::str::from_utf8(guid).map_err(|_| invalid())?.to_owned();
    if !extended_xmp_guid(&packet).eq_ignore_ascii_case(&old_guid) {
        return Err(invalid());
    }
    let packet = std::str::from_utf8(&packet).map_err(|_| invalid())?;
    let packet = lightcraft_meta::normalize_xmp_geometry(packet, width, height).map_err(|e| IoError::Unsupported(e.to_string()))?;
    if packet.len() > MAX_EXTENDED_XMP {
        return Err(invalid());
    }
    let new_guid = extended_xmp_guid(packet.as_bytes());
    let chunk_size = u16::MAX as usize - 2 - JPEG_EXTENDED_XMP.len() - 40;
    let mut segments = Vec::new();
    for (index, chunk) in packet.as_bytes().chunks(chunk_size).enumerate() {
        let len = 2 + JPEG_EXTENDED_XMP.len() + 40 + chunk.len();
        let mut segment = vec![0xff, 0xe1];
        segment.extend_from_slice(&(len as u16).to_be_bytes());
        segment.extend_from_slice(JPEG_EXTENDED_XMP);
        segment.extend_from_slice(new_guid.as_bytes());
        segment.extend_from_slice(&(packet.len() as u32).to_be_bytes());
        segment.extend_from_slice(&((index * chunk_size) as u32).to_be_bytes());
        segment.extend_from_slice(chunk);
        segments.push(segment);
    }
    Ok(Some(ExtendedXmp { old_guid, new_guid, segments }))
}

/// Keep opaque APP metadata (including IPTC, extended XMP and private camera blocks) that
/// the raster codec doesn't model. Use the new encoder's JFIF/Adobe and pixel segments.
fn preserve_jpeg_metadata(original: &[u8], encoded: &[u8], (width, height): (u32, u32)) -> Result<Vec<u8>, IoError> {
    fn segments(bytes: &[u8]) -> Result<(Vec<&[u8]>, &[u8]), IoError> {
        let mut at = 2;
        let mut entries = Vec::new();
        while let Some(header) = bytes.get(at..at + 4) {
            if header[0] != 0xff {
                break;
            }
            if header[1] == 0xda {
                return Ok((entries, &bytes[at..]));
            }
            let len = usize::from(u16::from_be_bytes([header[2], header[3]]));
            if len < 2 {
                break;
            }
            let end = at.checked_add(2 + len).ok_or_else(|| IoError::Unsupported("JPEG segment overflow".into()))?;
            let entry = bytes.get(at..end).ok_or_else(|| IoError::Unsupported("truncated JPEG metadata".into()))?;
            entries.push(entry);
            at = end;
        }
        Err(IoError::Unsupported("invalid JPEG metadata stream".into()))
    }
    let is_metadata = |s: &[u8]| matches!(s[1], 0xe1..=0xed | 0xef | 0xfe);
    let (old, _) = segments(original)?;
    let (new, pixels) = segments(encoded)?;
    let extended = normalize_extended_xmp(&old, width, height)?;
    let main_count = old.iter().filter(|segment| segment[1] == 0xe1 && segment[4..].starts_with(JPEG_XMP)).count();
    if extended.is_some() && main_count != 1 {
        return Err(IoError::Unsupported("Extended XMP requires one linked main XMP packet".into()));
    }
    let mut wrote_extended = false;
    let mut out = vec![0xff, 0xd8];
    for segment in new.into_iter().filter(|s| !is_metadata(s)) {
        out.extend_from_slice(segment);
    }
    for segment in old.into_iter().filter(|s| is_metadata(s) && !(s[1] == 0xe2 && s[4..].starts_with(b"MPF\0"))) {
        if segment[1] == 0xe1 && segment[4..].starts_with(JPEG_EXTENDED_XMP) {
            if !wrote_extended {
                if let Some(extended) = &extended {
                    for segment in &extended.segments {
                        out.extend_from_slice(segment);
                    }
                }
                wrote_extended = true;
            }
            continue;
        }
        let mut segment = segment.to_vec();
        if segment[1] == 0xe1 && segment[4..].starts_with(b"Exif\0\0") {
            let upright = lightcraft_tiff::exif::upright(&segment[10..]);
            let mut payload = upright.into_owned();
            update_exif_dimensions(&mut payload, width, height)?;
            drop_exif_thumbnail(&mut payload);
            segment[10..].copy_from_slice(&payload);
        } else if segment[1] == 0xe1 && segment[4..].starts_with(JPEG_XMP) {
            let begin = 4 + JPEG_XMP.len();
            let packet = std::str::from_utf8(&segment[begin..]).map_err(|_| IoError::Unsupported("non-UTF-8 JPEG XMP".into()))?;
            let packet = match &extended {
                Some(extended) => lightcraft_meta::normalize_xmp_geometry_with_extended_guid(packet, width, height, &extended.old_guid, &extended.new_guid),
                None => {
                    if lightcraft_meta::xmp_has_extended_guid(packet).map_err(|e| IoError::Unsupported(e.to_string()))? {
                        return Err(IoError::Unsupported("JPEG XMP references missing Extended XMP chunks".into()));
                    }
                    lightcraft_meta::normalize_xmp_geometry(packet, width, height)
                }
            }
            .map_err(|e| IoError::Unsupported(e.to_string()))?;
            segment.truncate(begin);
            segment.extend_from_slice(packet.as_bytes());
            let len = u16::try_from(segment.len() - 2).map_err(|_| IoError::Unsupported("JPEG XMP too large".into()))?;
            segment[2..4].copy_from_slice(&len.to_be_bytes());
        }
        out.extend_from_slice(&segment);
    }
    out.extend_from_slice(pixels);
    Ok(out)
}

#[test]
fn overwrite_output_must_fit_the_reopen_limit() {
    let limit = photocraft_format::read::MAX_FILE_BYTES;
    assert!(admit_overwrite_size(limit).is_ok());
    assert!(admit_overwrite_size(limit + 1).unwrap_err().to_string().contains("reopen limit"));
    assert!(admit_overwrite_size(u64::MAX).is_err());
}

#[cfg(test)]
mod overwrite_metadata_tests {
    use super::extended_xmp_guid;

    #[test]
    fn extended_xmp_guid_matches_rfc1321_and_padding_vectors() {
        // All seven RFC 1321 known-answer vectors, including multi-block input.
        for (input, expected) in [
            ("", "D41D8CD98F00B204E9800998ECF8427E"),
            ("a", "0CC175B9C0F1B6A831C399E269772661"),
            ("abc", "900150983CD24FB0D6963F7D28E17F72"),
            ("message digest", "F96B697D7CB7938D525A2F31AAF161D0"),
            ("abcdefghijklmnopqrstuvwxyz", "C3FCD3D76192E4007DFB496CCA67E13B"),
            ("ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789", "D174AB98D277D9F5A5611C2C9F419D9F"),
            ("12345678901234567890123456789012345678901234567890123456789012345678901234567890", "57EDF4A22BE3C955AC49DA2E2107B67A"),
        ] {
            assert_eq!(extended_xmp_guid(input.as_bytes()), expected);
        }
        // Independent hashlib-generated fixture answers around MD5 padding boundaries.
        for (len, expected) in [
            (55, "EF1772B6DFF9A122358552954AD0DF65"),
            (56, "3B0C8AC703F828B04C6C197006D17218"),
            (63, "B06521F39153D618550606BE297466D5"),
            (64, "014842D480B571495A4A0363793F7367"),
            (65, "C743A45E0D2E6A95CB859ADAE0248435"),
        ] {
            assert_eq!(extended_xmp_guid(&vec![b'a'; len]), expected);
        }
    }
}
