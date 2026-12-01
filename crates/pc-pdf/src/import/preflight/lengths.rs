//! A classic xref is a tentative locator, never proof that bytes are objects.
//! Every forward lookup is verified against the independent sequential admission
//! pass before constructing a PDF. Fake headers inside streams cannot qualify.
use super::{ImportError, ImportOptions, Lexer, Result, Token, Value, cancelled, invalid, white};
use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
    sync::atomic::AtomicBool,
};
type Id = (u32, u16);
pub(super) struct Index {
    offsets: BTreeMap<Id, usize>,
    used: BTreeMap<Id, (usize, u64)>,
    xref: usize,
    trailer: Value,
    trailer_span: std::ops::Range<usize>,
}
fn word(l: &mut Lexer<'_>) -> Result<Vec<u8>> {
    match l.next()? {
        Some(Token::Word(w)) => Ok(w),
        _ => Err(invalid("classic xref token")),
    }
}
fn uint(w: &[u8]) -> Result<u64> {
    if w.is_empty() || !w.iter().all(u8::is_ascii_digit) {
        return Err(invalid("xref integer"));
    }
    std::str::from_utf8(w).ok().and_then(|s| s.parse().ok()).ok_or_else(|| invalid("xref integer"))
}
/// Builds the xref lexers, metered when the caller tracks decryption allocation.
fn lexer<'a>(bytes: &'a [u8], options: &'a ImportOptions, cancel: &'a AtomicBool, allocation: Option<&'a Cell<u64>>) -> Lexer<'a> {
    match allocation {
        Some(a) => Lexer::metered(bytes, options, cancel, a),
        None => Lexer::new(bytes, options, cancel),
    }
}
/// Finds the classic xref named by the terminal startxref. Returns its offset,
/// the origin its entries are relative to and a lexer just past `xref`.
fn locate<'a>(
    data: &'a [u8],
    header: usize,
    options: &'a ImportOptions,
    cancel: &'a AtomicBool,
    allocation: Option<&'a Cell<u64>>,
) -> Result<(usize, usize, Lexer<'a>)> {
    cancelled(cancel)?;
    // Only the terminal startxref declaration is examined, never arbitrary
    // object-like bytes or endstream delimiters inside binary payloads.
    let tail = data.get(data.len().saturating_sub(1024)..).unwrap_or(data);
    let end = tail.iter().rposition(|b| !white(*b)).map(|n| n + 1).ok_or_else(|| invalid("PDF trailer"))?;
    let tail = tail[..end].strip_suffix(b"%%EOF").ok_or_else(|| invalid("PDF EOF for indirect length"))?;
    let at = tail.windows(9).rposition(|w| w == b"startxref").ok_or(ImportError::Unsupported("forward stream length requires classic xref"))?;
    let mut pointer = lexer(&tail[at + 9..], options, cancel, allocation);
    let raw = usize::try_from(uint(&word(&mut pointer)?)?).map_err(|_| ImportError::Limit("xref offset"))?;
    if pointer.next()?.is_some() {
        return Err(invalid("terminal startxref"));
    }
    let mut origin = 0;
    let xref = if data.get(raw..).is_some_and(|s| s.starts_with(b"xref")) {
        raw
    } else {
        origin = header;
        raw.checked_add(header)
            .filter(|&at| data.get(at..).is_some_and(|s| s.starts_with(b"xref")))
            .ok_or(ImportError::Unsupported("forward stream length requires classic xref"))?
    };
    let mut l = lexer(&data[xref..], options, cancel, allocation);
    if word(&mut l)? != b"xref" {
        return Err(invalid("classic xref"));
    }
    Ok((xref, origin, l))
}
/// Walks the xref subsections up to `trailer`, passing each in-use entry's
/// object number, generation and checked absolute offset to `entry`.
fn walk(
    l: &mut Lexer<'_>,
    data: &[u8],
    origin: usize,
    options: &ImportOptions,
    mut entry: impl FnMut(&Lexer<'_>, u64, u16, usize) -> Result<()>,
) -> Result<()> {
    let mut rows = 0u64;
    loop {
        let first = word(l)?;
        if first == b"trailer" {
            return Ok(());
        }
        let first = uint(&first)?;
        let count = uint(&word(l)?)?;
        rows = rows.checked_add(count).ok_or(ImportError::Limit("xref object"))?;
        if rows > (options.limits.objects as u64).saturating_add(1)
            || first.checked_add(count).is_none_or(|n| n > (options.limits.objects as u64).saturating_add(1))
        {
            return Err(ImportError::Limit("xref object"));
        }
        for id in first..first + count {
            let offset = uint(&word(l)?)?;
            let generation = u16::try_from(uint(&word(l)?)?).map_err(|_| invalid("xref generation"))?;
            let kind = word(l)?;
            if kind == b"n" {
                let offset = usize::try_from(offset)
                    .ok()
                    .and_then(|n| n.checked_add(origin))
                    .filter(|&n| n < data.len())
                    .ok_or_else(|| invalid("xref object offset"))?;
                entry(l, id, generation, offset)?;
            } else if kind != b"f" {
                return Err(invalid("xref entry type"));
            }
        }
    }
}
impl Index {
    pub(super) fn read(data: &[u8], header: usize, options: &ImportOptions, cancel: &AtomicBool) -> Result<Self> {
        Self::read_with(data, header, options, cancel, None)
    }
    pub(super) fn read_metered(data: &[u8], header: usize, options: &ImportOptions, cancel: &AtomicBool, allocation: &Cell<u64>) -> Result<Self> {
        Self::read_with(data, header, options, cancel, Some(allocation))
    }
    fn read_with(data: &[u8], header: usize, options: &ImportOptions, cancel: &AtomicBool, allocation: Option<&Cell<u64>>) -> Result<Self> {
        let (xref, origin, mut l) = locate(data, header, options, cancel, allocation)?;
        let mut offsets = BTreeMap::new();
        walk(&mut l, data, origin, options, |l, id, generation, offset| {
            l.allocate(64)?;
            if offsets.insert((u32::try_from(id).map_err(|_| ImportError::Limit("object number"))?, generation), offset).is_some() {
                return Err(invalid("duplicate xref identity"));
            }
            Ok(())
        })?;
        let token = l.next()?.ok_or_else(|| invalid("xref trailer dictionary"))?;
        let trailer_start = xref + l.start;
        let trailer = l.value(token, 0)?;
        let trailer_span = trailer_start..xref + l.at;
        if !matches!(trailer, Value::Dict(_)) {
            return Err(invalid("xref trailer dictionary"));
        }
        if trailer.get(b"Prev").is_some() || trailer.get(b"XRefStm").is_some() {
            return Err(ImportError::Unsupported("forward lengths in incremental or hybrid xref"));
        }
        Ok(Self { offsets, used: BTreeMap::new(), xref, trailer, trailer_span })
    }
    /// Cheap unmetered probe: walks the xref without storing offsets and scans
    /// the trailer keys only until `/Encrypt`.
    pub(super) fn has_encryption(data: &[u8], header: usize, options: &ImportOptions, cancel: &AtomicBool) -> Result<bool> {
        let (_, origin, mut l) = locate(data, header, options, cancel, None)?;
        walk(&mut l, data, origin, options, |_, _, _, _| Ok(()))?;
        if !matches!(l.next()?.ok_or_else(|| invalid("xref trailer dictionary"))?, Token::OpenDict) {
            return Err(invalid("xref trailer dictionary"));
        }
        loop {
            match l.next()?.ok_or_else(|| invalid("xref trailer dictionary end"))? {
                Token::CloseDict => return Ok(false),
                Token::Name(key) if key == b"Encrypt" => return Ok(true),
                Token::Name(_) => {
                    let first = l.next()?.ok_or_else(|| invalid("trailer value"))?;
                    l.skip_value(first, 0)?;
                }
                _ => return Err(invalid("xref trailer key")),
            }
        }
    }
    pub(super) fn trailer(&self) -> &Value {
        &self.trailer
    }
    pub(super) fn trailer_bytes<'a>(&self, data: &'a [u8]) -> &'a [u8] {
        &data[self.trailer_span.clone()]
    }
    pub(super) fn offsets(&self) -> &BTreeMap<Id, usize> {
        &self.offsets
    }
    pub(super) fn xref_offset(&self) -> usize {
        self.xref
    }
    pub(super) fn resolve(&mut self, id: Id, data: &[u8], options: &ImportOptions, cancel: &AtomicBool) -> Result<u64> {
        if let Some((_, n)) = self.used.get(&id) {
            return Ok(*n);
        }
        let offset = *self.offsets.get(&id).ok_or_else(|| invalid("stream length object missing from xref"))?;
        let mut l = Lexer::new(&data[offset..], options, cancel);
        if uint(&word(&mut l)?)? != u64::from(id.0) || uint(&word(&mut l)?)? != u64::from(id.1) || word(&mut l)? != b"obj" {
            return Err(invalid("stream length xref identity mismatch"));
        }
        let n = uint(&word(&mut l)?)?;
        if word(&mut l)? != b"endobj" {
            return Err(invalid("stream length must be an integer object"));
        }
        self.used.insert(id, (offset, n));
        Ok(n)
    }
    pub(super) fn verify(&self, objects: &BTreeMap<Id, super::Record>, starts: &BTreeMap<Id, usize>, xrefs: &BTreeSet<usize>) -> Result<()> {
        if !xrefs.contains(&self.xref) {
            return Err(invalid("xref locator was inside a stream or object"));
        }
        for (id, (offset, n)) in &self.used {
            if starts.get(id) != Some(offset) || objects.get(id).and_then(|r| r.value.number()) != Some(*n) {
                return Err(invalid("stream length locator was not an admitted object"));
            }
        }
        Ok(())
    }
}
