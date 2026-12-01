//! Locating metadata blocks inside image containers.
//!
//! - Photoshop PSD/PSB: Exif (1058) and XMP (1060) image resources.
//!
//! - JPEG (ITU-T T.81 marker structure): APP1 `Exif\0\0`, APP1 `http://ns.adobe.com/xap/1.0/\0` (XMP),
//!   APP1 `http://ns.adobe.com/xmp/extension/\0` (extended XMP, the one GUID the XMP links, reassembled),
//!   APP2 `ICC_PROFILE\0` (multi-chunk, reassembled in sequence order), APP13 `Photoshop 3.0\0` 8BIM resource
//!   0x0404 (IPTC-IIM).
//! - PNG (PNG spec 3rd ed.): `eXIf`, `iTXt` with keyword `XML:com.adobe.xmp` (uncompressed).
//! - WebP (RIFF container spec): `EXIF`, `XMP `, `ICCP` chunks.
//! - TIFF-based files (TIFF, DNG and most raws): the whole file is the Exif block; XMP (700), ICC (34675) and
//!   IPTC (33723) from IFD0.
//! - Canon CR3 (ISO base media file, see [`crate::cr3`]): `CMT1`/`CMT2`/`CMT4` merged into one Exif block; the
//!   XMP `uuid` box.
//! - HEIF/HEIC/AVIF (ISO base media file, see [`crate::heif`]): the `Exif` item's TIFF stream and the XMP
//!   `mime` item, best-effort.

use lightcraft_tiff::{Tiff, tags};
use std::borrow::Cow;

/// Metadata blocks found in a file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Embedded {
    /// TIFF-structured Exif block (without the `Exif\0\0` prefix).
    pub exif: Option<Vec<u8>>,
    /// XMP packet (the main one; extended XMP is appended by [`Embedded::xmp_extended`]).
    pub xmp: Option<String>,
    /// Extended XMP (JPEG only), reassembled.
    pub xmp_extended: Option<String>,
    pub icc: Option<Vec<u8>>,
    /// IPTC-IIM stream.
    pub iptc: Option<Vec<u8>>,
    /// The first metadata block the walk met and could not read, named for an error message. Reads
    /// stay best-effort about it, but nothing can be promised about what the block holds.
    pub unread: Option<&'static str>,
}

/// Sniff the container and collect its metadata blocks. Unknown containers yield an empty result.
pub fn embedded(bytes: &[u8]) -> Embedded {
    let (mut e, tiff) = blocks(bytes);
    if tiff.is_some() {
        e.exif = Some(bytes.to_vec());
    }
    e
}

/// [`embedded`] without copying a TIFF-based file into [`Embedded::exif`]: there the whole file is
/// the Exif block, so `exif` stays `None` and the file's parse is returned instead.
pub(crate) fn blocks(bytes: &[u8]) -> (Embedded, Option<Tiff>) {
    read_blocks(bytes).unwrap_or_else(|| (crate::heif::metadata(bytes), None))
}

/// Whether the file is in a container this module has a reader for. Anything else yields no blocks
/// whatever it holds, so "no metadata found" says nothing about it. This is only the first step of
/// a promise about what a file does not contain: a format is refused until `read_blocks` reads it,
/// and [`crate::try_extract`] states how far the promise goes within a format. HEIF is refused:
/// its items are read best-effort, outside `read_blocks`.
pub fn reads_container(bytes: &[u8]) -> bool {
    read_blocks(bytes).is_some()
}

fn read_blocks(bytes: &[u8]) -> Option<(Embedded, Option<Tiff>)> {
    if bytes.starts_with(b"8BPS") {
        return Some((crate::psd::embedded(bytes), None));
    }
    if bytes.starts_with(b"FUJIFILMCCD-RAW") {
        // Fujifilm RAF: metadata lives in the embedded JPEG whose (offset, length) are big-endian u32s at byte 84
        let be = |i: usize| bytes.get(i..i + 4).map(|s| u32::from_be_bytes([s[0], s[1], s[2], s[3]]) as usize);
        let jpeg = match (be(84), be(88)) {
            (Some(o), Some(l)) if o > 0 => bytes.get(o..o.saturating_add(l).min(bytes.len())),
            _ => None,
        };
        return jpeg.filter(|j| j.starts_with(&[0xff, 0xd8])).map(|j| (jpeg_segments(j), None));
    }
    if let Some(c) = crate::cr3::parse_cr3(bytes) {
        let mut e = Embedded { exif: crate::cr3::merged_exif(&c), ..Default::default() };
        e.xmp = c.xmp.map(|b| xmp_text(b, &mut e.unread));
        return Some((e, None));
    }
    if bytes.starts_with(&[0xff, 0xd8]) {
        Some((jpeg_segments(bytes), None))
    } else if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some((png_chunks(bytes), None))
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some((webp_chunks(bytes), None))
    } else if let Ok(t) = Tiff::parse(bytes) {
        let ifd0 = &t.ifds[0];
        let mut e = Embedded {
            icc: ifd0.bytes(tags::ICC_PROFILE).map(|b| b.to_vec()),
            iptc: ifd0.value(tags::IPTC_NAA).map(|v| match v {
                lightcraft_tiff::Value::Byte(b) | lightcraft_tiff::Value::Undefined(b) => b.clone(),
                other => lightcraft_tiff::writer::encode(t.order, other),
            }),
            ..Default::default()
        };
        e.xmp = ifd0.bytes(tags::XMP).map(|b| xmp_text(b, &mut e.unread));
        Some((e, Some(t)))
    } else {
        None
    }
}

/// An XMP packet as text. Replacing bytes that aren't UTF-8 can hide a value, so the packet counts as unread.
fn xmp_text(packet: &[u8], unread: &mut Option<&'static str>) -> String {
    let text = String::from_utf8_lossy(packet);
    if matches!(text, Cow::Owned(_)) {
        unread.get_or_insert("XMP that isn't UTF-8");
    }
    text.into_owned()
}

const SECOND_EXIF: &str = "a second Exif block";
const SECOND_XMP: &str = "a second XMP packet";
const CUT_OFF: &str = "a cut-off metadata block";
const UNLINKED_EXTENSION: &str = "Extended XMP the main packet does not link";
const BROKEN_EXTENSION: &str = "an incomplete Extended XMP packet";

const XMP_SIG: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";
const XMP_EXT_SIG: &[u8] = b"http://ns.adobe.com/xmp/extension/\0";

/// Walk JPEG markers up to SOS and collect APP1 Exif / XMP, APP2 ICC and APP13 IPTC.
pub fn jpeg_segments(b: &[u8]) -> Embedded {
    let mut out = Embedded::default();
    if !b.starts_with(&[0xff, 0xd8]) {
        return out;
    }
    // ICC chunks by sequence number, their stated count, and whether the sequence is broken
    let mut icc_parts: [Option<&[u8]>; 255] = [None; 255];
    let mut icc_total = None;
    let mut icc_invalid = false;
    let mut ext: Vec<ExtChunk> = Vec::new();
    let mut i = 2usize;
    while i + 4 <= b.len() {
        if b[i] != 0xff {
            break;
        }
        let marker = b[i + 1];
        if marker == 0xff {
            i += 1; // fill byte
            continue;
        }
        if marker == 0xd8 || (0xd0..=0xd7).contains(&marker) || marker == 0x01 {
            i += 2;
            continue;
        }
        if marker == 0xd9 || marker == 0xda {
            break;
        }
        let len = u16::from_be_bytes([b[i + 2], b[i + 3]]) as usize;
        if len < 2 {
            break;
        }
        let complete = i + 2 + len <= b.len();
        let end = (i + 2 + len).min(b.len());
        let payload = &b[i + 4..end];
        match marker {
            0xe1 if payload.starts_with(b"Exif\0") => {
                if out.exif.is_some() {
                    out.unread.get_or_insert(SECOND_EXIF);
                } else {
                    out.exif = Some(payload.get(6..).unwrap_or(&[]).to_vec());
                }
            }
            0xe1 if payload.starts_with(XMP_SIG) => {
                if out.xmp.is_some() {
                    out.unread.get_or_insert(SECOND_XMP);
                } else {
                    out.xmp = Some(xmp_text(&payload[XMP_SIG.len()..], &mut out.unread));
                }
            }
            0xe1 if payload.starts_with(XMP_EXT_SIG) => {
                // GUID (32) + full length (4) + offset (4) + data
                let p = &payload[XMP_EXT_SIG.len()..];
                if p.len() >= 40 {
                    let be = |at: usize| u32::from_be_bytes([p[at], p[at + 1], p[at + 2], p[at + 3]]);
                    ext.push(ExtChunk { guid: &p[..32], full: be(32), offset: be(36), data: &p[40..] });
                } else {
                    out.unread.get_or_insert(CUT_OFF);
                }
            }
            0xe2 if payload.starts_with(b"ICC_PROFILE\0") => match (payload.get(12), payload.get(13)) {
                (Some(&sequence), Some(&total))
                    if complete
                        && (1..=total).contains(&sequence)
                        && icc_total.is_none_or(|t| t == total)
                        && icc_parts[usize::from(sequence - 1)].is_none() =>
                {
                    icc_total = Some(total);
                    icc_parts[usize::from(sequence - 1)] = Some(&payload[14..]);
                }
                _ => icc_invalid = true,
            },
            0xed if payload.starts_with(b"Photoshop 3.0\0") && out.iptc.is_none() => out.iptc = photoshop_iptc(&payload[14..]),
            _ => {}
        }
        i = end;
    }
    if let Some(total) = icc_total
        && !icc_invalid
    {
        let parts = &icc_parts[..usize::from(total)];
        if parts.iter().all(Option::is_some) {
            out.icc = Some(parts.iter().flatten().flat_map(|p| p.iter().copied()).collect());
        }
    }
    attach_extension(&mut out, ext);
    out
}

/// One Extended XMP APP1 chunk: its GUID, the full length it declares, its offset and its bytes.
struct ExtChunk<'a> {
    guid: &'a [u8],
    full: u32,
    offset: u32,
    data: &'a [u8],
}

/// Put a JPEG's Extended XMP into `out`. Only the GUID the main packet links (`xmpNote:HasExtendedXMP`, Adobe XMP
/// Specification Part 3, 1.1.3.1) counts, or without a link the GUID of the first chunk; its chunks must cover
/// their full length exactly once. A malformed link, or chunks of any other GUID, are left unread.
fn attach_extension(out: &mut Embedded, mut ext: Vec<ExtChunk>) {
    let Some(first) = ext.first() else { return };
    let main = out.xmp.as_deref().and_then(|x| crate::parse_whole_xmp(x).ok());
    let guid = match main.as_ref().map(crate::xmp::extended_xmp_reference) {
        Some(Err(reason)) => {
            out.unread.get_or_insert(reason);
            return;
        }
        Some(Ok(Some(guid))) => guid.into_bytes(),
        _ => first.guid.to_vec(),
    };
    ext.sort_by_key(|c| c.offset);
    let (linked, other): (Vec<_>, Vec<_>) = ext.into_iter().partition(|c| c.guid.eq_ignore_ascii_case(&guid));
    if !other.is_empty() {
        out.unread.get_or_insert(UNLINKED_EXTENSION);
    }
    match linked_packet(&linked) {
        Some(packet) => out.xmp_extended = Some(xmp_text(&packet, &mut out.unread)),
        None => _ = out.unread.get_or_insert(BROKEN_EXTENSION),
    }
}

/// Offset-sorted chunks of one Extended XMP joined, when they declare one full length and cover it exactly once.
fn linked_packet(chunks: &[ExtChunk]) -> Option<Vec<u8>> {
    let full = chunks.first()?.full;
    let mut packet = Vec::new();
    for c in chunks {
        if c.full != full || usize::try_from(c.offset).ok() != Some(packet.len()) {
            return None;
        }
        packet.extend_from_slice(c.data);
    }
    (full > 0 && u32::try_from(packet.len()).ok() == Some(full)).then_some(packet)
}

/// IPTC-IIM block (resource 0x0404) from a Photoshop image-resource stream (`8BIM` records).
fn photoshop_iptc(mut b: &[u8]) -> Option<Vec<u8>> {
    while b.len() >= 12 && &b[..4] == b"8BIM" {
        let id = u16::from_be_bytes([b[4], b[5]]);
        let name_len = b[6] as usize;
        let name_total = (1 + name_len).next_multiple_of(2);
        let size_at = 6 + name_total;
        let size = u32::from_be_bytes(b.get(size_at..size_at + 4)?.try_into().ok()?) as usize;
        let data_at = size_at + 4;
        let data = b.get(data_at..data_at.checked_add(size)?)?;
        if id == 0x0404 {
            return Some(data.to_vec());
        }
        b = b.get(data_at + size.next_multiple_of(2)..)?;
    }
    None
}

const PNG_XMP_KEYWORD: &[u8] = b"XML:com.adobe.xmp\0";
const PNG_RAW_PROFILE: &[u8] = b"Raw profile type ";

/// PNG chunks: `eXIf`, uncompressed `iTXt` XMP. XMP in any other chunk and raw metadata profiles
/// (hex-encoded `Raw profile type ...` text chunks) count as unread.
pub fn png_chunks(b: &[u8]) -> Embedded {
    let mut out = Embedded::default();
    let mut i = 8usize;
    while i + 12 <= b.len() {
        let len = u32::from_be_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]) as usize;
        let typ = &b[i + 4..i + 8];
        let Some(data) = b.get(i + 8..(i + 8).saturating_add(len)) else {
            let rest = &b[i + 8..];
            if matches!(typ, b"iTXt" | b"zTXt" | b"tEXt") && (rest.starts_with(PNG_XMP_KEYWORD) || rest.starts_with(PNG_RAW_PROFILE)) {
                out.unread.get_or_insert(CUT_OFF);
            }
            break;
        };
        match typ {
            b"eXIf" => {
                if out.exif.is_some() {
                    out.unread.get_or_insert(SECOND_EXIF);
                }
                out.exif = Some(crate::strip_exif_header(data).to_vec());
            }
            b"iTXt" if data.starts_with(PNG_XMP_KEYWORD) => {
                // keyword\0 compression-flag compression-method language\0 translated\0 text
                let rest = &data[PNG_XMP_KEYWORD.len()..];
                if rest.len() >= 2 && rest[0] == 0 {
                    let rest = &rest[2..];
                    let mut parts = rest.splitn(3, |&c| c == 0);
                    let (_, _, text) = (parts.next(), parts.next(), parts.next());
                    if let Some(t) = text {
                        if out.xmp.is_some() {
                            out.unread.get_or_insert(SECOND_XMP);
                        }
                        out.xmp = Some(xmp_text(t, &mut out.unread));
                    } else {
                        out.unread.get_or_insert(CUT_OFF);
                    }
                } else {
                    out.unread.get_or_insert("compressed XMP");
                }
            }
            b"zTXt" | b"tEXt" if data.starts_with(PNG_XMP_KEYWORD) => {
                out.unread.get_or_insert("XMP in a text chunk");
            }
            b"iTXt" | b"zTXt" | b"tEXt" if data.starts_with(PNG_RAW_PROFILE) => {
                out.unread.get_or_insert("a raw metadata profile");
            }
            b"IEND" => break,
            _ => {}
        }
        i += 12 + len;
    }
    out
}

/// WebP RIFF chunks `EXIF`, `XMP `, `ICCP`.
pub fn webp_chunks(b: &[u8]) -> Embedded {
    let mut out = Embedded::default();
    let mut i = 12usize;
    while i + 8 <= b.len() {
        let id = &b[i..i + 4];
        let len = u32::from_le_bytes([b[i + 4], b[i + 5], b[i + 6], b[i + 7]]) as usize;
        let Some(data) = b.get(i + 8..(i + 8).saturating_add(len)) else {
            if id == b"XMP " {
                out.unread.get_or_insert(CUT_OFF);
            }
            break;
        };
        match id {
            b"EXIF" => {
                if out.exif.is_some() {
                    out.unread.get_or_insert(SECOND_EXIF);
                }
                out.exif = Some(crate::strip_exif_header(data).to_vec());
            }
            b"XMP " => {
                if out.xmp.is_some() {
                    out.unread.get_or_insert(SECOND_XMP);
                }
                out.xmp = Some(xmp_text(data, &mut out.unread));
            }
            b"ICCP" => out.icc = Some(data.to_vec()),
            _ => {}
        }
        i += 8 + len + (len & 1);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exif::tests::sample_exif;
    use lightcraft_tiff::ByteOrder;

    fn seg(marker: u8, payload: &[u8]) -> Vec<u8> {
        let mut v = vec![0xff, marker];
        v.extend_from_slice(&((payload.len() + 2) as u16).to_be_bytes());
        v.extend_from_slice(payload);
        v
    }

    pub(crate) fn sample_jpeg() -> Vec<u8> {
        let mut j = vec![0xff, 0xd8];
        j.extend(seg(0xe0, b"JFIF\0\x01\x02\0\0\x01\0\x01\0\0"));
        let mut exif = b"Exif\0\0".to_vec();
        exif.extend(sample_exif(ByteOrder::Big));
        j.extend(seg(0xe1, &exif));
        let meta = crate::Metadata { title: Some("Sunset".into()), rating: Some(4), ..Default::default() };
        let mut xmp = XMP_SIG.to_vec();
        xmp.extend(crate::write_xmp(&meta, Some("{\"exposure\":1.5}")).into_bytes());
        j.extend(seg(0xe1, &xmp));
        // ICC in two chunks, out of order
        j.extend(seg(0xe2, b"ICC_PROFILE\0\x02\x02WORLD"));
        j.extend(seg(0xe2, b"ICC_PROFILE\0\x01\x02HELLO"));
        // IPTC
        let iim = crate::iptc::tests::sample_iim();
        let mut ps = b"Photoshop 3.0\0".to_vec();
        ps.extend_from_slice(b"8BIM\x04\x0c\0\0");
        ps.extend_from_slice(&2u32.to_be_bytes());
        ps.extend_from_slice(&[1, 2]);
        ps.extend_from_slice(b"8BIM\x04\x04\0\0");
        ps.extend_from_slice(&(iim.len() as u32).to_be_bytes());
        ps.extend_from_slice(&iim);
        j.extend(seg(0xed, &ps));
        j.extend_from_slice(&[0xff, 0xda, 0, 2, 1, 2, 3, 0xff, 0xd9]);
        j
    }

    #[test]
    fn jpeg_blocks() {
        let j = sample_jpeg();
        let e = jpeg_segments(&j);
        assert_eq!(e.icc.as_deref(), Some(&b"HELLOWORLD"[..]));
        assert!(e.xmp.as_deref().unwrap().contains("Sunset"));
        assert!(e.iptc.is_some());
        let m = crate::extract(&j);
        assert_eq!(m.iso, Some(400));
        assert_eq!(m.title.as_deref(), Some("Sunset"));
        assert_eq!(m.rating, Some(4)); // XMP overrides EXIF rating 3
        assert_eq!(m.keywords, vec!["alpha".to_string(), "beta".to_string()]); // from IPTC
        assert_eq!(m.caption.as_deref(), Some("A caption"));
    }

    /// An ICC profile split over APP2 segments is used only when its sequence is whole and coherent: a missing,
    /// repeated, out-of-range or cut-off chunk would assemble a different profile and apply wrong colours. The other
    /// metadata stays readable.
    #[test]
    fn jpeg_icc_rejects_incomplete_or_incoherent_chunks() {
        let icc = |sequence: u8, total: u8, data: &[u8]| seg(0xe2, &[&b"ICC_PROFILE\0"[..], &[sequence, total], data].concat());
        let mut truncated = icc(1, 1, b"helloworld");
        truncated[3] += 1;
        let cases = [
            ("missing", vec![icc(1, 2, b"helloworld")]),
            ("duplicate", vec![icc(1, 2, b"hello"), icc(1, 2, b"world")]),
            ("zero sequence", vec![icc(0, 1, b"helloworld")]),
            ("zero total", vec![icc(1, 0, b"helloworld")]),
            ("out of range", vec![icc(2, 1, b"helloworld")]),
            ("gap", vec![icc(1, 3, b"hello"), icc(3, 3, b"world")]),
            ("inconsistent totals", vec![icc(1, 2, b"hello"), icc(2, 3, b"world")]),
            ("short header", vec![seg(0xe2, b"ICC_PROFILE\0\x01")]),
            ("cut off by the file end", vec![truncated]),
        ];
        let mut xmp = XMP_SIG.to_vec();
        xmp.extend_from_slice(crate::write_xmp(&crate::Metadata { title: Some("kept".into()), ..Default::default() }, None).as_bytes());
        for (name, parts) in cases {
            let mut jpeg = vec![0xff, 0xd8];
            jpeg.extend(seg(0xe1, &xmp));
            jpeg.extend(parts.concat());
            let e = jpeg_segments(&jpeg);
            assert!(e.icc.is_none(), "{name}");
            assert!(e.xmp.as_deref().is_some_and(|x| x.contains("kept")), "{name}");
            assert_eq!(e.unread, None, "{name}");
        }
    }

    #[test]
    fn jpeg_extended_xmp() {
        let mut j = vec![0xff, 0xd8];
        for (off, part) in [(5u32, &b"world"[..]), (0, b"hello")] {
            let mut p = XMP_EXT_SIG.to_vec();
            p.extend_from_slice(&[b'A'; 32]);
            p.extend_from_slice(&10u32.to_be_bytes());
            p.extend_from_slice(&off.to_be_bytes());
            p.extend_from_slice(part);
            j.extend(seg(0xe1, &p));
        }
        assert_eq!(jpeg_segments(&j).xmp_extended.as_deref(), Some("helloworld"));
    }

    /// A stale Extended XMP beside the one the main packet links is not mixed into it, and a
    /// privacy check is told it was left unread.
    #[test]
    fn jpeg_extended_xmp_reads_only_the_linked_guid() {
        let (linked, stale) = ([b'A'; 32], [b'b'; 32]);
        let main = format!(
            "<x:xmpmeta xmlns:x='adobe:ns:meta/'><rdf:RDF xmlns:rdf='http://www.w3.org/1999/02/22-rdf-syntax-ns#'>\
             <rdf:Description xmlns:n='http://ns.adobe.com/xmp/note/' n:HasExtendedXMP='{}'/></rdf:RDF></x:xmpmeta>",
            "a".repeat(32)
        );
        let mut j = vec![0xff, 0xd8];
        j.extend(seg(0xe1, &[XMP_SIG, main.as_bytes()].concat()));
        for (guid, off, part) in [(&stale, 0u32, &b"stale"[..]), (&linked, 0, b"hello"), (&stale, 5, b"bytes"), (&linked, 5, b"world")] {
            j.extend(seg(0xe1, &[XMP_EXT_SIG, guid, &10u32.to_be_bytes(), &off.to_be_bytes(), part].concat()));
        }
        let e = jpeg_segments(&j);
        assert_eq!(e.xmp_extended.as_deref(), Some("helloworld"));
        assert_eq!(e.unread, Some(UNLINKED_EXTENSION));
    }

    /// Without a usable link, Extended XMP of two GUIDs is not mixed: a missing link reads the first GUID and
    /// leaves the other unread, and a malformed link leaves the whole extension unread.
    #[test]
    fn jpeg_extended_xmp_of_two_guids_without_a_usable_link_is_unread() {
        let cases = [("", UNLINKED_EXTENSION), (" n:HasExtendedXMP='abc'", "an Extended XMP link that isn't 32 hexadecimal digits")];
        for (link, reason) in cases {
            let main = format!(
                "<x:xmpmeta xmlns:x='adobe:ns:meta/'><rdf:RDF xmlns:rdf='http://www.w3.org/1999/02/22-rdf-syntax-ns#'>\
                 <rdf:Description xmlns:n='http://ns.adobe.com/xmp/note/'{link}/></rdf:RDF></x:xmpmeta>"
            );
            let mut j = vec![0xff, 0xd8];
            j.extend(seg(0xe1, &[XMP_SIG, main.as_bytes()].concat()));
            for (guid, off, part) in [(&[b'A'; 32], 0u32, &b"hello"[..]), (&[b'B'; 32], 0, b"stale"), (&[b'A'; 32], 5, b"world")] {
                j.extend(seg(0xe1, &[XMP_EXT_SIG, guid, &10u32.to_be_bytes(), &off.to_be_bytes(), part].concat()));
            }
            assert_eq!(jpeg_segments(&j).unread, Some(reason), "{link:?}");
        }
    }

    /// A linked Extended XMP whose chunks leave a gap, repeat an offset, disagree on the full length or fall short
    /// of it is not read, and a privacy check is told so.
    #[test]
    fn jpeg_extended_xmp_rejects_a_broken_linked_set() {
        let main = format!(
            "<x:xmpmeta xmlns:x='adobe:ns:meta/'><rdf:RDF xmlns:rdf='http://www.w3.org/1999/02/22-rdf-syntax-ns#'>\
             <rdf:Description xmlns:n='http://ns.adobe.com/xmp/note/' n:HasExtendedXMP='{}'/></rdf:RDF></x:xmpmeta>",
            "A".repeat(32)
        );
        let cases: [(&str, &[(u32, u32, &[u8])]); 4] = [
            ("gap", &[(10, 0, b"hello"), (10, 6, b"orld")]),
            ("repeated offset", &[(10, 0, b"hello"), (10, 0, b"hello"), (10, 5, b"world")]),
            ("differing full length", &[(10, 0, b"hello"), (11, 5, b"world")]),
            ("short total", &[(12, 0, b"hello"), (12, 5, b"world")]),
        ];
        for (name, chunks) in cases {
            let mut j = vec![0xff, 0xd8];
            j.extend(seg(0xe1, &[XMP_SIG, main.as_bytes()].concat()));
            for &(full, off, part) in chunks {
                j.extend(seg(0xe1, &[XMP_EXT_SIG, &[b'A'; 32], &full.to_be_bytes(), &off.to_be_bytes(), part].concat()));
            }
            let e = jpeg_segments(&j);
            assert_eq!(e.unread, Some(BROKEN_EXTENSION), "{name}");
            assert!(e.xmp_extended.is_none(), "{name}");
        }
    }

    #[test]
    fn png_and_webp() {
        let exif = sample_exif(ByteOrder::Little);
        let mut p = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut chunk = |typ: &[u8], data: &[u8]| {
            p.extend_from_slice(&(data.len() as u32).to_be_bytes());
            p.extend_from_slice(typ);
            p.extend_from_slice(data);
            p.extend_from_slice(&[0; 4]);
        };
        chunk(b"eXIf", &exif);
        let mut itxt = b"XML:com.adobe.xmp\0\0\0\0\0".to_vec();
        itxt.extend(crate::write_xmp(&crate::Metadata { label: Some("Red".into()), ..Default::default() }, None).into_bytes());
        chunk(b"iTXt", &itxt);
        chunk(b"IEND", &[]);
        let m = crate::extract(&p);
        assert_eq!(m.iso, Some(400));
        assert_eq!(m.label.as_deref(), Some("Red"));

        let mut w = b"RIFF\0\0\0\0WEBP".to_vec();
        let mut body = |id: &[u8], data: &[u8]| {
            w.extend_from_slice(id);
            w.extend_from_slice(&(data.len() as u32).to_le_bytes());
            w.extend_from_slice(data);
            if data.len() % 2 == 1 {
                w.push(0);
            }
        };
        body(b"VP8X", &[0; 10]);
        body(b"ICCP", b"abc");
        let mut ex = b"Exif\0\0".to_vec();
        ex.extend_from_slice(&exif);
        body(b"EXIF", &ex);
        let e = webp_chunks(&w);
        assert_eq!(e.icc.as_deref(), Some(&b"abc"[..]));
        assert_eq!(crate::extract(&w).f_number, Some(2.8));
    }

    #[test]
    fn tiff_file_is_its_own_exif() {
        let t = sample_exif(ByteOrder::Big);
        assert_eq!(crate::extract(&t).model.as_deref(), Some("Model X"));
        assert_eq!(embedded(b"not an image"), Embedded::default());
    }

    #[test]
    fn raf_reads_its_embedded_jpeg() {
        let j = sample_jpeg();
        let mut raf = b"FUJIFILMCCD-RAW 0201FF000000TEST".to_vec();
        raf.resize(120, 0);
        raf[84..88].copy_from_slice(&120u32.to_be_bytes());
        raf[88..92].copy_from_slice(&(j.len() as u32).to_be_bytes());
        raf.extend_from_slice(&j);
        assert_eq!(crate::extract(&raf).iso, Some(400));
        for n in 0..raf.len() {
            let _ = crate::extract(&raf[..n]);
        }
    }

    #[test]
    fn only_containers_with_a_reader_count_as_read() {
        let mut raf = b"FUJIFILMCCD-RAW 0201FF000000TEST".to_vec();
        raf.resize(92, 0);
        assert!(!reads_container(&raf), "RAF without its embedded JPEG");
        raf[84..88].copy_from_slice(&92u32.to_be_bytes());
        raf[88..92].copy_from_slice(&2u32.to_be_bytes());
        raf.extend_from_slice(&[0xff, 0xd8]);
        let tiff = sample_exif(ByteOrder::Little);
        let read: [&[u8]; 7] = [&sample_jpeg(), b"\x89PNG\r\n\x1a\n", b"RIFF\0\0\0\0WEBP", &tiff, &raf, b"\0\0\0\x18ftypcrx \0\0\0\0", b"8BPS\0\x01"];
        for bytes in read {
            assert!(reads_container(bytes), "{:?}", &bytes[..bytes.len().min(12)]);
        }
        let not_read: [&[u8]; 6] = [
            b"\0\0\0\x18ftypheic\0\0\0\0",
            b"\0\0\0\x0cJXL \r\n\x87\n",
            b"\xff\x0a",
            b"GIF89a",
            &tiff[..4], // TIFF magic, nothing a reader can parse
            b"not an image",
        ];
        for bytes in not_read {
            assert!(!reads_container(bytes), "{bytes:?}");
        }
    }

    #[test]
    fn truncated_containers_do_not_panic() {
        let j = sample_jpeg();
        for n in 0..j.len() {
            let _ = crate::extract(&j[..n]);
        }
    }
}
