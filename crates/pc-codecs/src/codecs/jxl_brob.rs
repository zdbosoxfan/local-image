//! Bounds the Brotli-compressed metadata boxes (`brob`) of a JPEG XL container.
//!
//! jxl-oxide (0.12, `src/aux_box.rs`) decompresses a `brob` box (Exif, XMP) into a buffer its
//! `AllocTracker` does not count, so a 54-byte box expands to 64 MiB and a few KB can ask for
//! gigabytes before any pixel check runs. Before the file reaches it, every `brob` box is inflated
//! here under [`BROB_CAP`] and rewritten as the plain box it wraps; a box that would pass the cap is
//! dropped (metadata is a courtesy, the pixels still decode). The cap is one budget for the whole
//! file, spent box by box. A file without a `brob` box is not copied at all.
//!
//! Ported from storytold/craft-libs f57bbca24f and 401bf426a6 (`crates/jxl/src/brob.rs`).

use std::io::Read;

/// Most bytes all the compressed metadata boxes of one file may expand to together: real Exif and
/// XMP packets are a few KB to a few hundred KB, and a file of many small boxes that each inflate
/// to just under a per-box cap would otherwise hold N times the cap.
pub(crate) const BROB_CAP: usize = 8 << 20;

const SIGNATURE: &[u8] = b"\0\0\0\x0cJXL \r\n\x87\n";
const BROB: &[u8; 4] = b"brob";

/// One ISOBMFF box located in the file.
struct BoxSpan {
    start: usize,
    header: usize,
    end: usize,
}

impl BoxSpan {
    fn kind<'a>(&self, bytes: &'a [u8]) -> &'a [u8] {
        bytes.get(self.start + 4..self.start + 8).unwrap_or(&[])
    }

    fn payload<'a>(&self, bytes: &'a [u8]) -> &'a [u8] {
        bytes.get(self.start + self.header..self.end).unwrap_or(&[])
    }
}

/// The box starting at `at`, or `None` when its header is cut off or its size is nonsense. A box
/// that runs past the end of a truncated file ends at the file's end.
fn box_at(bytes: &[u8], at: usize) -> Option<BoxSpan> {
    let head = bytes.get(at..at.checked_add(8)?)?;
    let size = u32::from_be_bytes(head.get(..4)?.try_into().ok()?) as u64;
    let (header, total) = match size {
        0 => (8, (bytes.len() - at) as u64),
        1 => (16, u64::from_be_bytes(bytes.get(at + 8..at + 16)?.try_into().ok()?)),
        n => (8, n),
    };
    let end = usize::try_from(total).ok().filter(|t| *t >= header).and_then(|t| at.checked_add(t)).unwrap_or(bytes.len());
    Some(BoxSpan { start: at, header, end: end.min(bytes.len()) })
}

/// The boxes of the container, in order, up to the first one that cannot be read. One box at a
/// time: a file of eight-byte boxes must not cost three times its size in spans.
struct Boxes<'a> {
    bytes: &'a [u8],
    at: usize,
    done: bool,
}

impl<'a> Boxes<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, at: 0, done: false }
    }

    /// Where the next box would start: the end of the last one read, or 0 before the first.
    fn end(&self) -> usize {
        self.at
    }
}

impl Iterator for Boxes<'_> {
    type Item = BoxSpan;

    fn next(&mut self) -> Option<BoxSpan> {
        if self.done {
            return None;
        }
        let Some(span) = box_at(self.bytes, self.at) else {
            self.done = true;
            return None;
        };
        self.at = span.end;
        self.done = self.at >= self.bytes.len();
        Some(span)
    }
}

/// Whether the Brotli stream header asks for a window of at most 16 MiB. The decoder reserves its
/// whole ring buffer up front, outside the output cap, and brotli-decompressor accepts the
/// large-window extension (RFC 7932 §9.1 marker), so such a header could ask for a gigabyte from a
/// few bytes.
fn window_is_small(compressed: &[u8]) -> bool {
    let Some(first) = compressed.first() else { return true };
    let wide = first & 1 == 1;
    let long_form = (first >> 1) & 7;
    let short_form = (first >> 4) & 7;
    !(wide && long_form == 0 && short_form == 1)
}

/// Inflates `compressed`. `Err` carries how many bytes were produced before it was refused
/// (broken stream, over `cap`, or a large window), so the caller can charge the work to its budget.
fn inflate_capped(compressed: &[u8], cap: usize) -> Result<Vec<u8>, usize> {
    if !window_is_small(compressed) {
        return Err(0);
    }
    let mut out = Vec::new();
    let limit = u64::try_from(cap).ok().and_then(|c| c.checked_add(1)).ok_or(0_usize)?;
    let read = brotli_decompressor::Decompressor::new(compressed, 4096).take(limit).read_to_end(&mut out);
    if read.is_err() || out.len() > cap {
        return Err(out.len());
    }
    Ok(out)
}

/// A plain box of type `kind` holding `data`.
fn plain_box(kind: &[u8], data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 16);
    match u32::try_from(data.len() + 8) {
        Ok(size) => out.extend_from_slice(&size.to_be_bytes()),
        Err(_) => out.extend_from_slice(&1u32.to_be_bytes()),
    }
    out.extend_from_slice(kind);
    if u32::try_from(data.len() + 8).is_err() {
        out.extend_from_slice(&(data.len() as u64 + 16).to_be_bytes());
    }
    out.extend_from_slice(data);
    out
}

/// The plain box a `brob` box wraps, or `None` when it must be dropped. A kept box is charged to
/// `budget`, so the boxes of one file never inflate past the cap together.
fn unwrap_brob(span: &BoxSpan, bytes: &[u8], budget: &mut usize) -> Option<Vec<u8>> {
    let payload = span.payload(bytes);
    let (inner, compressed) = (payload.get(..4)?, payload.get(4..)?);
    if inner == BROB {
        return None;
    }
    match inflate_capped(compressed, *budget) {
        Ok(inflated) => {
            *budget -= inflated.len();
            Some(plain_box(inner, &inflated))
        }
        Err(produced) => {
            // The work was done even though the box is dropped: charge it, so a file of many
            // over-cap streams cannot make the decoder inflate the whole budget once per box.
            *budget = budget.saturating_sub(produced);
            None
        }
    }
}

/// `bytes` with every `brob` box inflated, `cap` bytes in all (or removed), or `None` when the file is
/// not a container or has no `brob` box and can be used as it is.
pub(crate) fn sanitize(bytes: &[u8], cap: usize) -> Option<Vec<u8>> {
    if !bytes.starts_with(SIGNATURE) {
        return None;
    }
    if !Boxes::new(bytes).any(|s| s.kind(bytes) == BROB) {
        return None;
    }
    let mut budget = cap;
    let mut out = Vec::with_capacity(bytes.len());
    let mut walk = Boxes::new(bytes);
    for span in walk.by_ref() {
        match (span.kind(bytes) == BROB, bytes.get(span.start..span.end)) {
            (true, _) => out.extend(unwrap_brob(&span, bytes, &mut budget).unwrap_or_default()),
            (false, Some(whole)) => out.extend_from_slice(whole),
            (false, None) => {}
        }
    }
    out.extend_from_slice(bytes.get(walk.end()..).unwrap_or(&[]));
    Some(out)
}
