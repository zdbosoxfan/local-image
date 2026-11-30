//! Local Image's memory caps on PSD pixel decoding, tighter than craft-psd's own: one decode of
//! layer channel or merged image data makes at most [`MAX_DECODE_BYTES`] (craft-psd allows
//! `compression::MAX_DECODED_BYTES`, 8 GiB on 64-bit), the RGBA8 composite is refused before it
//! allocates past the same budget, a document's pattern blocks share [`MAX_PATTERN_DECODE_BYTES`]
//! and a `.pat` file holds at most [`MAX_PATTERNS`]. Each check runs before the craft-psd call, so
//! a refused file allocates nothing.

use photocraft_psd::{LayerRecord, PlaneLayout, PsdError, PsdFile, Result, RgbaImage};

/// The most bytes one decode of layer channel or merged image data may produce.
pub(crate) const MAX_DECODE_BYTES: u64 = 512 << 20;
/// Decoded pattern planes allowed across every pattern block of a document.
pub(crate) const MAX_PATTERN_DECODE_BYTES: u64 = 128 << 20;
/// The most patterns read from a `.pat` file (or kept from a document's pattern blocks).
pub(crate) const MAX_PATTERNS: usize = 4096;

fn within(layout: PlaneLayout) -> Result<()> {
    if layout.total_bytes()? > MAX_DECODE_BYTES {
        return Err(PsdError::LimitExceeded("decoded channel data exceeds import memory budget"));
    }
    Ok(())
}

/// [`LayerRecord::decode_channel`] within [`MAX_DECODE_BYTES`].
pub(crate) fn decode_channel(rec: &LayerRecord, id: i16, file: &PsdFile) -> Result<Vec<u8>> {
    let (width, height) = rec.channel_rect(id).size()?;
    let h = &file.header;
    within(PlaneLayout { planes: 1, width, height, depth: h.depth, version: h.version })?;
    rec.decode_channel(id, h.depth, h.version)
}

/// [`PsdFile::decode_merged`] within [`MAX_DECODE_BYTES`].
pub(crate) fn decode_merged(file: &PsdFile) -> Result<Vec<u8>> {
    let h = &file.header;
    within(PlaneLayout { planes: usize::from(h.channels), width: h.width as usize, height: h.height as usize, depth: h.depth, version: h.version })?;
    file.decode_merged()
}

/// [`PsdFile::composite_rgba8`] when its planes and RGBA output fit [`MAX_DECODE_BYTES`].
pub(crate) fn composite_rgba8(file: &PsdFile) -> Result<RgbaImage> {
    let h = &file.header;
    let n = u64::from(h.width) * u64::from(h.height);
    let planes = n * u64::from(h.channels) * u64::from(h.depth.div_ceil(8));
    if n.saturating_mul(32).saturating_add(planes) > MAX_DECODE_BYTES {
        return Err(PsdError::LimitExceeded("composite extraction memory budget"));
    }
    file.composite_rgba8()
}

/// Refuses a `.pat` file declaring more than [`MAX_PATTERNS`] patterns before it is parsed.
pub(crate) fn check_pat_count(bytes: &[u8]) -> Result<()> {
    match bytes.get(6..10) {
        Some(n) if u32::from_be_bytes([n[0], n[1], n[2], n[3]]) as usize > MAX_PATTERNS => Err(PsdError::LimitExceeded("pattern count")),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use photocraft_psd::{Compression, Rect, Version, testgen};

    /// A file declaring more than the budget is refused by the size it declares, before craft-psd
    /// reads or allocates anything (its data here is only a few bytes).
    #[test]
    fn decodes_past_the_budget_are_refused_before_decoding() {
        let mut file = testgen::small(Version::Psd, Compression::Raw);
        assert!(decode_merged(&file).is_ok() && composite_rgba8(&file).is_ok());
        let rec = &file.layers()[0];
        assert!(decode_channel(rec, 0, &file).is_ok());
        // 16384 x 8192 x 4 channels = 512 MiB fits; one more row does not.
        (file.header.width, file.header.height) = (16384, 8193);
        let over = |e: PsdError| matches!(e, PsdError::LimitExceeded(m) if m.contains("budget"));
        assert!(over(decode_merged(&file).unwrap_err()));
        assert!(over(composite_rgba8(&file).unwrap_err()));
        let mut rec = file.layers()[0].clone();
        rec.rect = Rect::from_xywh(0, 0, 16384, 32769);
        assert!(over(decode_channel(&rec, 0, &file).unwrap_err()));
    }

    #[test]
    fn pat_files_over_the_pattern_count_are_refused() {
        let pat = |count: u32| [b"8BPT".as_slice(), &1u16.to_be_bytes(), &count.to_be_bytes()].concat();
        assert!(check_pat_count(&pat(MAX_PATTERNS as u32)).is_ok());
        assert!(matches!(check_pat_count(&pat(MAX_PATTERNS as u32 + 1)), Err(PsdError::LimitExceeded("pattern count"))));
    }
}
