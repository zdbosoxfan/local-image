//! Allocation/work guard before hayro's unbounded decoders run. PDF 1.7 §§3.2–3.5.
//! This is a restrictive admission check, not a replacement PDF interpreter. In particular
//! indirect filters, unsupported encryption handlers and JPX/JBIG2 are refused. Inline images use
//! exact codec boundaries and marker-safe canonical content normalization. Every
//! accepted stream is measured with bounded decoding; object-stream dictionaries and the
//! reference graph are checked before Pdf::new can traverse/decompress them.
use super::{ImportError, Result, cancelled};
use photocraft_doc::vector_design::exchange::ImportOptions;
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Read,
    sync::atomic::AtomicBool,
};

mod ccitt;
mod ccitt_admission;
mod decryption;
mod filters;
pub(super) mod groups;
mod inline;
mod lengths;
mod lzw;
mod predictors;
mod roles;

#[derive(Clone, Debug, PartialEq)]
enum Value {
    Number(f64),
    Bool(bool),
    Name(Vec<u8>),
    Array(Vec<Value>),
    Dict(BTreeMap<Vec<u8>, Value>),
    Ref(u32, u16),
    Null,
    Other,
}
impl Value {
    fn get(&self, key: &[u8]) -> Option<&Self> {
        if let Self::Dict(d) = self { d.get(key) } else { None }
    }
    fn number(&self) -> Option<u64> {
        if let Self::Number(n) = self
            && *n >= 0.0
            && n.fract() == 0.0
            && *n < u64::MAX as f64
        {
            Some(*n as u64)
        } else {
            None
        }
    }
    fn name(&self) -> Option<&[u8]> {
        if let Self::Name(n) = self { Some(n) } else { None }
    }
    fn refs(&self, out: &mut Vec<(u32, u16)>) {
        match self {
            Self::Ref(a, b) => out.push((*a, *b)),
            Self::Array(a) => {
                for v in a {
                    v.refs(out);
                }
            }
            Self::Dict(d) => {
                for (k, v) in d {
                    if !matches!(k.as_slice(), b"Parent" | b"P" | b"Prev" | b"XObject") {
                        v.refs(out);
                    }
                }
            }
            _ => {}
        }
    }
}
#[derive(Clone, Debug)]
enum Token {
    Word(Vec<u8>),
    Name(Vec<u8>),
    OpenDict,
    CloseDict,
    OpenArray,
    CloseArray,
    String,
}
struct Lexer<'a> {
    data: &'a [u8],
    at: usize,
    start: usize,
    tokens: usize,
    options: &'a ImportOptions,
    cancel: &'a AtomicBool,
    allocation: Option<&'a std::cell::Cell<u64>>,
}
fn white(b: u8) -> bool {
    matches!(b, 0 | 9 | 10 | 12 | 13 | 32)
}
fn delim(b: u8) -> bool {
    white(b) || b"()<>[]{}/%".contains(&b)
}
fn invalid(s: &str) -> ImportError {
    ImportError::Invalid(s.into())
}
/// Step budget shared by the bounded preflight passes.
fn work_limit(options: &ImportOptions) -> usize {
    options.limits.segments.saturating_mul(16).min(16_000_000)
}
/// Nesting budget shared by the preflight parsers.
fn depth_limit(options: &ImportOptions) -> usize {
    options.limits.depth.min(64)
}
fn hex_byte(b: u8) -> [u8; 2] {
    const DIGITS: &[u8; 16] = b"0123456789ABCDEF";
    [DIGITS[usize::from(b >> 4)], DIGITS[usize::from(b & 15)]]
}
/// Uppercase hex of `src` in blocks of at most 8192 digits, so callers can charge each block.
fn hex_blocks(src: &[u8], mut emit: impl FnMut(&[u8]) -> Result<()>) -> Result<()> {
    for chunk in src.chunks(4096) {
        let mut block = [0u8; 8192];
        for (pair, &b) in block.as_chunks_mut::<2>().0.iter_mut().zip(chunk) {
            *pair = hex_byte(b);
        }
        emit(&block[..chunk.len() * 2])?;
    }
    Ok(())
}
impl<'a> Lexer<'a> {
    fn new(data: &'a [u8], options: &'a ImportOptions, cancel: &'a AtomicBool) -> Self {
        Self { data, at: 0, start: 0, tokens: 0, options, cancel, allocation: None }
    }
    fn metered(data: &'a [u8], options: &'a ImportOptions, cancel: &'a AtomicBool, allocation: &'a std::cell::Cell<u64>) -> Self {
        Self { allocation: Some(allocation), ..Self::new(data, options, cancel) }
    }
    fn allocate(&self, bytes: usize) -> Result<()> {
        if let Some(total) = self.allocation {
            let next = total.get().saturating_add(bytes as u64);
            if next > self.options.limits.decompressed_bytes {
                return Err(ImportError::Limit("decryption syntax allocation"));
            }
            total.set(next);
        }
        Ok(())
    }
    fn next(&mut self) -> Result<Option<Token>> {
        cancelled(self.cancel)?;
        while let Some(&b) = self.data.get(self.at) {
            if white(b) {
                self.at += 1;
            } else if b == b'%' {
                while self.data.get(self.at).is_some_and(|b| !matches!(b, 10 | 13)) {
                    self.at += 1;
                }
            } else {
                break;
            }
        }
        let Some(&b) = self.data.get(self.at) else { return Ok(None) };
        self.tokens = self.tokens.saturating_add(1);
        if self.tokens > work_limit(self.options) {
            return Err(ImportError::Limit("syntax token"));
        }
        self.start = self.at;
        self.at += 1;
        Ok(Some(match b {
            b'<' if self.data.get(self.at) == Some(&b'<') => {
                self.at += 1;
                Token::OpenDict
            }
            b'>' if self.data.get(self.at) == Some(&b'>') => {
                self.at += 1;
                Token::CloseDict
            }
            b'[' => Token::OpenArray,
            b']' => Token::CloseArray,
            b'(' => {
                let mut depth = 1usize;
                while depth > 0 {
                    let c = *self.data.get(self.at).ok_or_else(|| invalid("unterminated string"))?;
                    self.at += 1;
                    match c {
                        b'\\' => {
                            if self.at < self.data.len() {
                                self.at += 1;
                            }
                        }
                        b'(' => depth += 1,
                        b')' => depth -= 1,
                        _ => {}
                    };
                    if depth > depth_limit(self.options) {
                        return Err(ImportError::Limit("string depth"));
                    }
                }
                Token::String
            }
            b'<' => {
                while self.data.get(self.at).is_some_and(|b| *b != b'>') {
                    self.at += 1;
                }
                if self.at == self.data.len() {
                    return Err(invalid("unterminated hex string"));
                }
                self.at += 1;
                Token::String
            }
            b'/' => {
                let start = self.at;
                while self.data.get(self.at).is_some_and(|b| !delim(*b)) {
                    self.at += 1;
                }
                let raw = &self.data[start..self.at];
                self.allocate(raw.len().saturating_mul(2).saturating_add(24))?;
                let mut n = Vec::new();
                let mut i = 0;
                while i < raw.len() {
                    if raw[i] == b'#' {
                        let digits = raw.get(i + 1..i + 3).ok_or_else(|| invalid("name escape"))?;
                        let s = std::str::from_utf8(digits).map_err(|_| invalid("name escape"))?;
                        n.push(u8::from_str_radix(s, 16).map_err(|_| invalid("name escape"))?);
                        i += 3;
                    } else {
                        n.push(raw[i]);
                        i += 1;
                    }
                }
                Token::Name(n)
            }
            b')' | b'>' | b'{' | b'}' => return Err(invalid("unexpected delimiter")),
            _ => {
                let start = self.at - 1;
                while self.data.get(self.at).is_some_and(|b| !delim(*b)) {
                    self.at += 1;
                }
                self.allocate((self.at - start).saturating_mul(2).saturating_add(24))?;
                Token::Word(self.data[start..self.at].to_vec())
            }
        }))
    }
    // Structural lookahead without allocating a retained Value tree. Used only
    // to decide whether a trailer needs the bounded decryption path.
    fn skip_value(&mut self, first: Token, depth: usize) -> Result<()> {
        if depth > depth_limit(self.options) {
            return Err(ImportError::Limit("dictionary depth"));
        }
        match first {
            Token::OpenDict => loop {
                match self.next()?.ok_or_else(|| invalid("unterminated dictionary"))? {
                    Token::CloseDict => break,
                    Token::Name(_) => {
                        let first = self.next()?.ok_or_else(|| invalid("dictionary value"))?;
                        self.skip_value(first, depth + 1)?;
                    }
                    _ => return Err(invalid("dictionary key")),
                }
            },
            Token::OpenArray => loop {
                let first = self.next()?.ok_or_else(|| invalid("unterminated array"))?;
                if matches!(first, Token::CloseArray) {
                    break;
                }
                self.skip_value(first, depth + 1)?;
            },
            Token::Word(w) => {
                if std::str::from_utf8(&w).ok().and_then(|s| s.parse::<f64>().ok()).is_some() {
                    let old = (self.at, self.tokens, self.start);
                    let second = self.next()?;
                    let third = if matches!(second, Some(Token::Word(_))) { self.next()? } else { None };
                    if !matches!(third,Some(Token::Word(r)) if r==b"R") {
                        (self.at, self.tokens, self.start) = old;
                    }
                }
            }
            Token::Name(_) | Token::String => {}
            _ => return Err(invalid("unexpected container end")),
        }
        Ok(())
    }
    fn value(&mut self, first: Token, depth: usize) -> Result<Value> {
        // Optional shared crypto-bootstrap accounting, before container growth.
        self.allocate(128)?;
        if depth > depth_limit(self.options) {
            return Err(ImportError::Limit("dictionary depth"));
        }
        Ok(match first {
            Token::Name(n) => Value::Name(n),
            Token::OpenDict => {
                let mut d = BTreeMap::new();
                loop {
                    match self.next()?.ok_or_else(|| invalid("unterminated dictionary"))? {
                        Token::CloseDict => break,
                        Token::Name(k) => {
                            let t = self.next()?.ok_or_else(|| invalid("missing dictionary value"))?;
                            let v = self.value(t, depth + 1)?;
                            if d.insert(k, v).is_some() {
                                return Err(invalid("duplicate dictionary key"));
                            }
                        }
                        _ => return Err(invalid("dictionary key")),
                    }
                }
                Value::Dict(d)
            }
            Token::OpenArray => {
                let mut a = Vec::new();
                loop {
                    let t = self.next()?.ok_or_else(|| invalid("unterminated array"))?;
                    if matches!(t, Token::CloseArray) {
                        break;
                    }
                    a.push(self.value(t, depth + 1)?);
                }
                Value::Array(a)
            }
            Token::Word(w) if w == b"null" => Value::Null,
            Token::Word(w) if w == b"true" || w == b"false" => Value::Bool(w == b"true"),
            Token::Word(w) => {
                if let Ok(s) = std::str::from_utf8(&w)
                    && let Ok(n) = s.parse::<f64>()
                {
                    if !n.is_finite() {
                        return Err(invalid("nonfinite number"));
                    }
                    let old = (self.at, self.tokens, self.start);
                    let second = self.next()?;
                    let third = if matches!(second, Some(Token::Word(_))) { self.next()? } else { None };
                    if let (Some(Token::Word(g)), Some(Token::Word(r))) = (second, third)
                        && r == b"R"
                    {
                        let a = s.parse::<u32>().map_err(|_| invalid("object reference"))?;
                        let b = std::str::from_utf8(&g).ok().and_then(|s| s.parse::<u16>().ok()).ok_or_else(|| invalid("object generation"))?;
                        Value::Ref(a, b)
                    } else {
                        (self.at, self.tokens, self.start) = old;
                        Value::Number(n)
                    }
                } else {
                    Value::Other
                }
            }
            Token::String => Value::Other,
            _ => return Err(invalid("unexpected container end")),
        })
    }
}
struct Record {
    value: Value,
    work: usize,
    calls: Vec<Vec<u8>>,
}
struct Guard<'a> {
    options: &'a ImportOptions,
    cancel: &'a AtomicBool,
    objects: BTreeMap<(u32, u16), Record>,
    bytes: u64,
    streams: Vec<((u32, u16), Vec<u8>)>,
    binary: BTreeSet<(u32, u16)>,
    inline_images: usize,
}
impl Guard<'_> {
    fn charge(&mut self, n: u64) -> Result<()> {
        self.bytes = self.bytes.saturating_add(n);
        if self.bytes > self.options.limits.decompressed_bytes {
            return Err(ImportError::Limit("decompressed byte"));
        }
        cancelled(self.cancel)
    }
    fn record(&mut self, id: (u32, u16), value: Value, work: usize, calls: Vec<Vec<u8>>) -> Result<()> {
        if u64::from(id.0) > self.options.limits.objects as u64 {
            return Err(ImportError::Limit("object number"));
        }
        self.inspect(&value)?;
        if self.objects.insert(id, Record { value, work, calls }).is_some() {
            return Err(invalid("ambiguous duplicate PDF object"));
        }
        if self.objects.len() > self.options.limits.objects {
            return Err(ImportError::Limit("object"));
        }
        Ok(())
    }
    fn inspect(&self, v: &Value) -> Result<()> {
        match v {
            Value::Dict(d) => {
                if d.get(b"S".as_slice()).and_then(Value::name) == Some(b"Transparency") && matches!(d.get(b"K".as_slice()), Some(Value::Bool(true))) {
                    return Err(ImportError::Unsupported("knockout transparency groups"));
                }
                if d.get(b"Predictor".as_slice()).and_then(Value::number).is_some_and(|n| n > 1) {
                    let columns = d.get(b"Columns".as_slice()).map_or(Some(1), Value::number).ok_or_else(|| invalid("predictor columns"))?;
                    let colors = d.get(b"Colors".as_slice()).map_or(Some(1), Value::number).ok_or_else(|| invalid("predictor colours"))?;
                    let bits = d.get(b"BitsPerComponent".as_slice()).map_or(Some(8), Value::number).ok_or_else(|| invalid("predictor bits"))?;
                    let row = columns.saturating_mul(colors).saturating_mul(bits).div_ceil(8);
                    if row > self.options.limits.decompressed_bytes {
                        return Err(ImportError::Limit("predictor row"));
                    }
                }
                for (k, v) in d {
                    if matches!(
                        k.as_slice(),
                        b"FunctionType"
                            | b"ShadingType"
                            | b"BitsPerSample"
                            | b"BitsPerComponent"
                            | b"BitsPerCoordinate"
                            | b"BitsPerFlag"
                            | b"Columns"
                            | b"Colors"
                            | b"Predictor"
                    ) && matches!(v, Value::Ref(_, _))
                    {
                        return Err(ImportError::Unsupported("indirect decoder declarations"));
                    }
                    if matches!(k.as_slice(), b"Range" | b"Decode" | b"Domain")
                        && let Value::Array(a) = v
                        && a.len() > 128
                    {
                        return Err(ImportError::Limit("function/colour components"));
                    }
                    if k == b"ColorSpace"
                        && let Value::Array(a) = v
                        && a.first().and_then(Value::name) == Some(b"DeviceN")
                        && let Some(Value::Array(names)) = a.get(1)
                        && names.len() > 32
                    {
                        return Err(ImportError::Limit("colour components"));
                    }
                    if k == b"Encrypt" {
                        return Err(ImportError::Encrypted);
                    }
                    if matches!(k.as_slice(), b"BitsPerCoordinate" | b"BitsPerComponent" | b"BitsPerFlag" | b"BitsPerSample")
                        && v.number().is_some_and(|n| n == 0 || n > 32)
                    {
                        return Err(ImportError::Invalid("invalid sample bit width".into()));
                    }
                    if k == b"VerticesPerRow" && v.number().is_some_and(|n| n < 2 || n > self.options.limits.objects as u64) {
                        return Err(ImportError::Limit("mesh row"));
                    }
                    if d.get(b"Type".as_slice()).and_then(Value::name) == Some(b"XRef")
                        && k == b"W"
                        && let Value::Array(a) = v
                        && (a.len() != 3 || a.iter().any(|v| v.number().is_none_or(|n| n > 8)))
                    {
                        return Err(ImportError::Invalid("xref field widths".into()));
                    }
                    if d.get(b"Type".as_slice()).and_then(Value::name) == Some(b"XRef")
                        && k == b"Index"
                        && let Value::Array(a) = v
                        && a.iter().any(|v| v.number().is_none_or(|n| n > self.options.limits.objects as u64))
                    {
                        return Err(ImportError::Limit("xref index"));
                    }
                    if k == b"Size"
                        && let Value::Array(a) = v
                    {
                        let size = a.iter().try_fold(1_u64, |n, v| {
                            let d = v.number().filter(|&v| v > 0).ok_or_else(|| invalid("sampled function dimension"))?;
                            n.checked_mul(d).ok_or(ImportError::Limit("sampled function size"))
                        })?;
                        if size > self.options.limits.pixels {
                            return Err(ImportError::Limit("sampled function size"));
                        }
                    }
                    if k == b"W"
                        && matches!(d.get(b"Subtype".as_slice()).and_then(Value::name), Some(b"CIDFontType0" | b"CIDFontType2"))
                        && let Value::Array(a) = v
                    {
                        let mut at = 0;
                        while at < a.len() {
                            let first = a[at].number().filter(|&n| n <= 65535).ok_or(ImportError::Limit("CID width range"))?;
                            match a.get(at + 1) {
                                Some(Value::Array(widths)) => {
                                    if first + widths.len() as u64 > 65536 {
                                        return Err(ImportError::Limit("CID width range"));
                                    }
                                    at += 2;
                                }
                                Some(last) => {
                                    let last = last.number().filter(|&n| n >= first && n <= 65535).ok_or(ImportError::Limit("CID width range"))?;
                                    let _ = last;
                                    if !matches!(a.get(at + 2), Some(Value::Number(_))) {
                                        return Err(invalid("CID width value"));
                                    }
                                    at += 3;
                                }
                                None => return Err(invalid("CID width value")),
                            }
                        }
                    }
                    if matches!(k.as_slice(), b"Size" | b"Count" | b"N") && v.number().is_some_and(|n| n > self.options.limits.objects as u64) {
                        return Err(ImportError::Limit("declared object"));
                    }
                    if matches!(k.as_slice(), b"Columns" | b"Colors" | b"BitsPerComponent")
                        && v.number().is_some_and(|n| n > self.options.limits.pixels.min(1_000_000))
                    {
                        return Err(ImportError::Limit("predictor dimension"));
                    }
                    // PostScript calculator functions can run unbounded loops in upstream eval.
                    if k == b"FunctionType" && v.number() == Some(4) {
                        return Err(ImportError::Unsupported("PostScript calculator functions"));
                    }
                    self.inspect(v)?;
                }
            }
            Value::Array(a) => {
                for v in a {
                    self.inspect(v)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
    fn stream(&mut self, value: &Value, raw: &[u8]) -> Result<Vec<u8>> {
        if value.get(b"F").is_some() {
            return Err(ImportError::Unsupported("external file streams"));
        }
        let filters = match value.get(b"Filter") {
            None => vec![],
            Some(Value::Name(n)) => vec![n.as_slice()],
            Some(Value::Array(a)) => a.iter().map(|v| v.name().ok_or(ImportError::Unsupported("indirect filters"))).collect::<Result<Vec<_>>>()?,
            _ => return Err(ImportError::Unsupported("indirect filters")),
        };
        if filters.len() > depth_limit(self.options) {
            return Err(ImportError::Limit("filter chain"));
        }
        let params = predictors::parameters(value, matches!(value.get(b"Filter"), Some(Value::Array(_))), filters.len())?;
        let image = value.get(b"Subtype").and_then(Value::name) == Some(b"Image");
        if let Some(i) = filters.iter().position(|f| matches!(*f, b"CCITTFaxDecode" | b"CCF"))
            && (i + 1 != filters.len() || filters[..i].iter().any(|f| matches!(*f, b"DCTDecode" | b"DCT")))
        {
            return Err(ImportError::Unsupported("CCITT must be the terminal image decoder"));
        }
        let dct = filters.iter().any(|f| matches!(*f, b"DCTDecode" | b"DCT"));
        let mut declared_pixels = 0;
        if image {
            let w = value.get(b"Width").and_then(Value::number).ok_or_else(|| invalid("image width"))?;
            let h = value.get(b"Height").and_then(Value::number).ok_or_else(|| invalid("image height"))?;
            let pixels = w.saturating_mul(h);
            if w == 0 || h == 0 || w > 1_000_000 || h > 1_000_000 || pixels > self.options.limits.pixels {
                return Err(ImportError::Limit("image pixel"));
            }
            declared_pixels = pixels;
            if !dct {
                self.charge(pixels.saturating_mul(16))?;
            }
        }
        let mut data = raw.to_vec();
        let mut decoded_charged = false;
        let filter_count = filters.len();
        for (index, (f, params)) in filters.into_iter().zip(params).enumerate() {
            data = match f {
                b"ASCIIHexDecode" | b"AHx" | b"ASCII85Decode" | b"A85" | b"RunLengthDecode" | b"RL" => {
                    // The pinned ASCII decoders reserve from encoded length even
                    // when most input is whitespace. Admit that allocation too.
                    let reserve = match f {
                        b"ASCIIHexDecode" | b"AHx" => (data.len() as u64).div_ceil(2),
                        b"ASCII85Decode" | b"A85" => (data.len() as u64).saturating_mul(4) / 5,
                        _ => 0,
                    };
                    let room = self.options.limits.decompressed_bytes.saturating_sub(self.bytes);
                    if reserve > room {
                        return Err(ImportError::Limit("decompressed byte"));
                    }
                    let decoded = filters::decode(f, &data, room, self.cancel)?;
                    self.charge((decoded.len() as u64).max(reserve))?;
                    decoded_charged = true;
                    decoded
                }
                b"LZWDecode" | b"LZW" => {
                    let early = predictors::parameter(params, b"EarlyChange", 1)?;
                    if early > 1 {
                        return Err(invalid("LZW EarlyChange must be 0 or 1"));
                    }
                    let room = self.options.limits.decompressed_bytes.saturating_sub(self.bytes);
                    let (decoded, cost) = lzw::decode(&data, early == 1, room, work_limit(self.options), self.cancel)?;
                    self.charge(cost)?;
                    decoded_charged = true;
                    decoded
                }
                b"FlateDecode" | b"Fl" => {
                    let room = self.options.limits.decompressed_bytes.saturating_sub(self.bytes);
                    let mut decoded = Vec::new();
                    flate2::read::ZlibDecoder::new(data.as_slice())
                        .take(room.saturating_add(1))
                        .read_to_end(&mut decoded)
                        .map_err(|_| invalid("deflate stream"))?;
                    self.charge(decoded.len() as u64)?;
                    decoded_charged = true;
                    decoded
                }
                b"CCITTFaxDecode" | b"CCF" if image => {
                    if index + 1 != filter_count {
                        return Err(ImportError::Unsupported("filters after CCITT image decode"));
                    }
                    let cost = ccitt_admission::check(
                        value,
                        params,
                        &data,
                        self.options,
                        self.options.limits.decompressed_bytes.saturating_sub(self.bytes),
                        self.cancel,
                    )?;
                    self.charge(cost)?;
                    return Ok(vec![]);
                }
                b"DCTDecode" | b"DCT" if image => {
                    let reader = image::ImageReader::new(std::io::Cursor::new(&data)).with_guessed_format().map_err(|_| invalid("image header"))?;
                    let (w, h) = reader.into_dimensions().map_err(|_| invalid("JPEG header"))?;
                    if u64::from(w) * u64::from(h) > self.options.limits.pixels {
                        return Err(ImportError::Limit("JPEG pixel"));
                    }
                    self.charge(declared_pixels.max(u64::from(w) * u64::from(h)).saturating_mul(16))?;
                    return Ok(vec![]);
                }
                b"JPXDecode" if image => return Err(ImportError::Unsupported("JPEG 2000 image decoder")),
                b"JBIG2Decode" if image => return Err(ImportError::Unsupported("JBIG2 image decoder")),
                _ => return Err(ImportError::Unsupported("stream codec has no bounded decoder")),
            };
            if matches!(f, b"LZWDecode" | b"LZW" | b"FlateDecode" | b"Fl") {
                let (predicted, cost) = predictors::apply(data, params, self.options.limits.decompressed_bytes.saturating_sub(self.bytes), self.cancel)?;
                self.charge(cost)?;
                data = predicted;
            }
        }
        if !decoded_charged {
            self.charge(data.len() as u64)?;
        }
        if value.get(b"FunctionType").and_then(Value::number) == Some(0) {
            let bits = value.get(b"BitsPerSample").and_then(Value::number).filter(|&n| (1..=32).contains(&n)).ok_or_else(|| invalid("sample bit width"))?;
            let Some(Value::Array(size)) = value.get(b"Size") else {
                return Err(ImportError::Unsupported("indirect sampled function dimensions"));
            };
            if size.is_empty() || size.len() > 4 {
                return Err(ImportError::Limit("sampled function dimensions"));
            }
            self.charge((data.len() as u64 * 8).div_ceil(bits).saturating_mul(1024))?;
        }
        if value.get(b"ShadingType").and_then(Value::number).is_some_and(|n| (4..=7).contains(&n)) {
            let coord = value.get(b"BitsPerCoordinate").and_then(Value::number).ok_or(ImportError::Unsupported("indirect mesh declarations"))?;
            let component = value.get(b"BitsPerComponent").and_then(Value::number).ok_or(ImportError::Unsupported("indirect mesh declarations"))?;
            let flag =
                if value.get(b"ShadingType").and_then(Value::number) == Some(5) { 0 } else { value.get(b"BitsPerFlag").and_then(Value::number).unwrap_or(1) };
            // At least two coordinates and one component are consumed per vertex.
            // Patches consume more; this deliberately overestimates their allocation.
            let bits = coord.saturating_mul(2).saturating_add(component).saturating_add(flag).max(1);
            let vertices = (data.len() as u64 * 8).div_ceil(bits);
            if vertices > self.options.limits.segments as u64 / 3 {
                return Err(ImportError::Limit("mesh vertex expansion"));
            }
            self.charge(vertices.saturating_mul(4096))?;
        }
        Ok(data)
    }
    fn graph(&self) -> Result<()> {
        // Forms may inherit their caller's Resources. Conservatively resolve Do names against
        // every declared XObject dictionary too; this catches cycles lacking local Resources.
        fn xobjects(v: &Value, objects: &BTreeMap<(u32, u16), Record>, out: &mut BTreeMap<Vec<u8>, Vec<(u32, u16)>>) {
            match v {
                Value::Dict(d) => {
                    for (k, v) in d {
                        if k == b"XObject" {
                            let v = if let Value::Ref(a, b) = v { objects.get(&(*a, *b)).map(|r| &r.value).unwrap_or(v) } else { v };
                            if let Value::Dict(xs) = v {
                                for (name, value) in xs {
                                    if let Value::Ref(a, b) = value {
                                        out.entry(name.clone()).or_default().push((*a, *b));
                                    }
                                }
                            }
                        }
                        xobjects(v, objects, out);
                    }
                }
                Value::Array(a) => {
                    for v in a {
                        xobjects(v, objects, out);
                    }
                }
                _ => {}
            }
        }
        let mut named = BTreeMap::new();
        for r in self.objects.values() {
            xobjects(&r.value, &self.objects, &mut named);
        }

        fn visit(
            id: (u32, u16),
            g: &Guard<'_>,
            active: &mut BTreeSet<(u32, u16)>,
            done: &mut BTreeMap<(u32, u16), (usize, usize)>,
            named: &BTreeMap<Vec<u8>, Vec<(u32, u16)>>,
            depth: usize,
        ) -> Result<(usize, usize)> {
            if depth > depth_limit(g.options) {
                return Err(ImportError::Limit("reference depth"));
            }
            if active.contains(&id) {
                return Err(ImportError::Invalid("recursive PDF resource graph".into()));
            }
            if let Some(&w) = done.get(&id) {
                return Ok(w);
            }
            let r = g.objects.get(&id).ok_or_else(|| invalid("unresolved PDF resource reference"))?;
            active.insert(id);
            let mut refs = vec![];
            r.value.refs(&mut refs);
            for call in &r.calls {
                if let Some(ids) = named.get(call) {
                    refs.extend(ids.iter().copied());
                }
            }
            let mut work = r.work.max(1);
            let mut nodes = 1usize;
            for child in refs {
                let (w, n) = visit(child, g, active, done, named, depth + 1)?;
                nodes = nodes.saturating_add(n);
                if nodes > g.options.limits.objects {
                    return Err(ImportError::Limit("expanded resource object"));
                }
                work = work.saturating_add(w.saturating_mul(r.work.max(1)));
                if work > g.options.limits.segments.saturating_mul(16) {
                    return Err(ImportError::Limit("expanded interpreter work"));
                }
            }
            active.remove(&id);
            done.insert(id, (work, nodes));
            Ok((work, nodes))
        }
        let mut done = BTreeMap::new();
        for &id in self.objects.keys() {
            cancelled(self.cancel)?;
            visit(id, self, &mut BTreeSet::new(), &mut done, &named, 0)?;
        }
        Ok(())
    }
}
pub(super) struct Admitted {
    pub pdf: hayro_syntax::Pdf,
    pub groups: std::rc::Rc<groups::Table>,
    pub unverified_group_space: bool,
}
impl std::ops::Deref for Admitted {
    type Target = hayro_syntax::Pdf;
    fn deref(&self) -> &Self::Target {
        &self.pdf
    }
}
pub(super) fn check(bytes: &[u8], options: &ImportOptions, cancel: &AtomicBool) -> Result<Admitted> {
    if let Some(plain) = decryption::normalize(bytes, options, cancel)? {
        return check_plain(&plain, options, cancel);
    }
    check_plain(bytes, options, cancel)
}
/// The canonical layout handed to hayro: header, bodies in id order, one xref
/// section and a trailer of `/Size` plus `trailer`. `next_object` runs before
/// each body and `append` writes every piece, so each caller keeps its own
/// cancel and charge rules.
fn canonical_pdf(
    objects: &BTreeMap<(u32, u16), Vec<u8>>,
    trailer: &[u8],
    mut next_object: impl FnMut() -> Result<()>,
    mut append: impl FnMut(&mut Vec<u8>, &[u8]) -> Result<()>,
) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    append(&mut out, b"%PDF-1.7\n")?;
    let mut offsets = BTreeMap::new();
    for (id, body) in objects {
        next_object()?;
        offsets.insert(*id, out.len());
        append(&mut out, format!("{} {} obj\n", id.0, id.1).as_bytes())?;
        append(&mut out, body)?;
        append(&mut out, b"\nendobj\n")?;
    }
    let xref = out.len();
    append(&mut out, b"xref\n0 1\n0000000000 65535 f \n")?;
    for (id, offset) in offsets {
        append(&mut out, format!("{} 1\n{offset:010} {:05} n \n", id.0, id.1).as_bytes())?;
    }
    let size = objects.keys().map(|id| id.0).max().unwrap_or(0).saturating_add(1);
    append(&mut out, format!("trailer\n<< /Size {size} ").as_bytes())?;
    append(&mut out, trailer)?;
    append(&mut out, format!(" >>\nstartxref\n{xref}\n%%EOF\n").as_bytes())?;
    Ok(out)
}
fn check_plain(bytes: &[u8], options: &ImportOptions, cancel: &AtomicBool) -> Result<Admitted> {
    cancelled(cancel)?;
    if bytes.len() > options.limits.bytes {
        return Err(ImportError::Limit("input byte"));
    }
    let header = super::header_offset(bytes).ok_or_else(|| {
        if bytes[..bytes.len().min(1029)].windows(5).any(|s| s == b"%PDF-") {
            invalid("invalid PDF header version")
        } else {
            invalid("missing PDF header within 1024 bytes")
        }
    })?;
    if !options.dpi.is_finite() || !(1.0..=2400.0).contains(&options.dpi) {
        return Err(invalid("DPI must be finite and between 1 and 2400"));
    }
    let mut g = Guard { options, cancel, objects: BTreeMap::new(), bytes: 0, streams: vec![], binary: BTreeSet::new(), inline_images: 0 };
    let mut l = Lexer::new(bytes, options, cancel);
    l.at = header;
    let mut words: Vec<(Vec<u8>, usize)> = Vec::new();
    let mut object_starts = BTreeMap::new();
    let mut xref_starts = BTreeSet::new();
    let mut length_index: Option<lengths::Index> = None;
    let mut bodies = BTreeMap::new();
    let mut stream_ids = BTreeSet::new();
    let mut root = None;
    fn set_root(root: &mut Option<(u32, u16)>, value: &Value) -> Result<()> {
        if let Some(Value::Ref(a, b)) = value.get(b"Root") {
            if root.is_some_and(|old| old != (*a, *b)) {
                return Err(invalid("ambiguous PDF root"));
            }
            *root = Some((*a, *b));
        }
        Ok(())
    }
    while let Some(t) = l.next()? {
        let token_start = l.start;
        match t {
            Token::Word(w) if w == b"obj" => {
                let id = words
                    .last()
                    .and_then(|(s, _)| std::str::from_utf8(s).ok())
                    .and_then(|s| s.parse::<u16>().ok())
                    .zip(words.iter().rev().nth(1).and_then(|(s, _)| std::str::from_utf8(s).ok()).and_then(|s| s.parse::<u32>().ok()))
                    .map(|(b, a)| (a, b))
                    .ok_or_else(|| invalid("indirect object header"))?;
                let object_start = words.iter().rev().nth(1).map(|(_, start)| *start).ok_or_else(|| invalid("object header start"))?;
                object_starts.insert(id, object_start);
                let body_start = l.at;
                let t = l.next()?.ok_or_else(|| invalid("object value"))?;
                let value = l.value(t, 0)?;
                g.inspect(&value)?;
                if value.get(b"Type").and_then(Value::name) == Some(b"XRef") {
                    set_root(&mut root, &value)?;
                }
                let value_end = l.at;
                let next = l.next()?;
                let work = 0;
                let calls = vec![];
                if matches!(&next,Some(Token::Word(w)) if w==b"stream") {
                    stream_ids.insert(id);
                    if l.data.get(l.at) == Some(&b'\r') {
                        l.at += 1;
                    }
                    if l.data.get(l.at) == Some(&b'\n') {
                        l.at += 1;
                    } else if l.data.get(l.at.wrapping_sub(1)) != Some(&b'\r') {
                        return Err(invalid("stream newline"));
                    }
                    let n = match value.get(b"Length") {
                        Some(Value::Ref(a, b)) => {
                            let id = (*a, *b);
                            if let Some(record) = g.objects.get(&id) {
                                record.value.number().ok_or_else(|| invalid("stream length must be an integer object"))?
                            } else {
                                if length_index.is_none() {
                                    length_index = Some(lengths::Index::read(bytes, header, options, cancel)?);
                                }
                                length_index.as_mut().ok_or_else(|| invalid("missing length index"))?.resolve(id, bytes, options, cancel)?
                            }
                        }
                        Some(v) => v.number().ok_or_else(|| invalid("stream length must be a nonnegative integer"))?,
                        None => return Err(invalid("missing stream length")),
                    };
                    let end =
                        l.at.checked_add(usize::try_from(n).map_err(|_| ImportError::Limit("stream length"))?)
                            .filter(|&n| n <= bytes.len())
                            .ok_or_else(|| invalid("stream length"))?;
                    let data = g.stream(&value, &bytes[l.at..end])?;
                    l.at = end;
                    if !matches!(l.next()?,Some(Token::Word(w)) if w==b"endstream") {
                        return Err(invalid("stream length mismatch"));
                    }
                    if value.get(b"Type").and_then(Value::name) == Some(b"ObjStm") {
                        // Transport bytes are not drawing instructions. Expanded
                        // members remain independently admitted ordinary objects.
                        g.binary.insert(id);
                        let n = value.get(b"N").and_then(Value::number).ok_or_else(|| invalid("object stream count"))? as usize;
                        let first = value.get(b"First").and_then(Value::number).ok_or_else(|| invalid("object stream offset"))? as usize;
                        let header = data.get(..first).ok_or_else(|| invalid("object stream offset"))?;
                        let mut h = Lexer::new(header, options, cancel);
                        let mut ids = Vec::new();
                        for _ in 0..n {
                            let Some(Token::Word(a)) = h.next()? else { return Err(invalid("object stream header")) };
                            let Some(Token::Word(b)) = h.next()? else { return Err(invalid("object stream offset")) };
                            let parse =
                                |s: &[u8]| std::str::from_utf8(s).ok().and_then(|s| s.parse::<usize>().ok()).ok_or_else(|| invalid("object stream number"));
                            ids.push((parse(&a)?, parse(&b)?));
                        }
                        for (id, offset) in ids {
                            let at = first.checked_add(offset).filter(|&a| a < data.len()).ok_or_else(|| invalid("object stream member offset"))?;
                            let mut v = Lexer::new(&data[at..], options, cancel);
                            let t = v.next()?.ok_or_else(|| invalid("object stream member"))?;
                            let value = v.value(t, 0)?;
                            bodies.insert((u32::try_from(id).map_err(|_| ImportError::Limit("object number"))?, 0), data[at..at + v.at].to_vec());
                            g.record((u32::try_from(id).map_err(|_| ImportError::Limit("object number"))?, 0), value, 0, vec![])?;
                        }
                    } else if value.get(b"Subtype").and_then(Value::name) == Some(b"Form")
                        || (value.get(b"Subtype").and_then(Value::name) != Some(b"Image")
                            && value.get(b"Type").and_then(Value::name) != Some(b"XRef")
                            && value.get(b"Length1").is_none()
                            && !matches!(value.get(b"Subtype").and_then(Value::name), Some(b"OpenType" | b"Type1C" | b"CIDFontType0C"))
                            && value.get(b"ShadingType").is_none()
                            && value.get(b"FunctionType").is_none()
                            && value.get(b"N").is_none())
                    {
                        g.streams.push((id, data));
                    } else {
                        g.binary.insert(id);
                    }
                    let body_end = l.at;
                    bodies.insert(id, bytes[body_start..body_end].to_vec());
                    if !matches!(l.next()?,Some(Token::Word(w)) if w==b"endobj") {
                        return Err(invalid("object terminator"));
                    }
                } else if !matches!(next,Some(Token::Word(w)) if w==b"endobj") {
                    return Err(invalid("object terminator"));
                }
                bodies.entry(id).or_insert_with(|| bytes[body_start..value_end].to_vec());
                g.record(id, value, work, calls)?;
                words.clear();
            }
            Token::Word(w) => {
                if w == b"xref" {
                    xref_starts.insert(token_start);
                }
                words.push((w, token_start));
                if words.len() > 2 {
                    words.remove(0);
                }
            }
            Token::OpenDict => {
                let v = l.value(Token::OpenDict, 0)?;
                g.inspect(&v)?;
                set_root(&mut root, &v)?;
                words.clear();
            }
            _ => words.clear(),
        }
    }
    if let Some(index) = length_index {
        index.verify(&g.objects, &object_starts, &xref_starts)?;
    }
    let roles::Roles { content: mut content_ids, opaque: opaque_ids, fonts } = roles::classify(&mut g, &stream_ids)?;
    content_ids.extend(stream_ids.iter().filter(|id| g.objects.get(*id).is_some_and(|record| record.value.get(b"Group").is_some())).copied());
    if content_ids.iter().any(|id| fonts.contains(id) || g.binary.contains(id) || opaque_ids.contains(id)) {
        return Err(ImportError::Unsupported("binary resource reused as page content"));
    }
    let (groups, unverified_group_space) = groups::collect(&mut g, &stream_ids, &content_ids)?;
    let mut normalized = Vec::new();
    let mut has_inline = false;
    for (id, data) in std::mem::take(&mut g.streams) {
        if !fonts.contains(&id) {
            if opaque_ids.contains(&id) {
                // XML/CMap syntax is not PDF drawing syntax. Retain its bytes,
                // decoded-byte charge and conservative byte-based work charge.
                if data.len() > work_limit(g.options) {
                    return Err(ImportError::Limit("opaque resource work"));
                }
                if let Some(r) = g.objects.get_mut(&id) {
                    r.work = data.len().max(1);
                }
                continue;
            }
            let content = inline::analyze(&mut g, &data, groups.contains_key(groups::tag(id).as_bytes()))?;
            if content.has_inline && !content_ids.contains(&id) {
                return Err(ImportError::Unsupported("inline image in unclassified stream"));
            }
            has_inline |= content.has_inline;
            if let Some(r) = g.objects.get_mut(&id) {
                r.work = content.work;
                r.calls = content.calls;
            }
            if content_ids.contains(&id) {
                normalized.push((id, data, content.edits));
            }
        }
    }
    // hayro concatenates page content arrays. Escape marker-looking literals,
    // names and comments in every relevant member, not only the one with BI.
    for (id, data, edits) in normalized {
        let tag = groups::tag(id);
        let group = groups.contains_key(tag.as_bytes());
        if !group && (!has_inline || edits.is_empty()) {
            continue;
        }
        let mut data = if has_inline { inline::materialize(&mut g, &data, &edits)? } else { data };
        if group {
            let prefix = format!("/{tag} BMC\nq\n");
            g.charge((prefix.len() + data.len() + 7) as u64)?;
            data = [prefix.as_bytes(), data.as_slice(), b"\nQ\nEMC\n"].concat();
        }
        let mut record = g.objects.remove(&id).ok_or_else(|| invalid("content record missing"))?;
        if group {
            record.work = record.work.saturating_add(5);
        }
        let body = bodies.get(&id).ok_or_else(|| invalid("content body missing"))?;
        let rewritten = inline::rewrite(&mut g, body, &data, &mut record.value)?;
        bodies.insert(id, rewritten);
        g.objects.insert(id, record);
    }
    g.graph()?;
    // hayro builds its page tree during Pdf::new, before we can inspect its xref.
    // Supply a canonical table pointing only at the exact bodies admitted above.
    // This also removes repair-parser discrepancies and hidden-object offsets.
    let root = root.filter(|id| g.objects.contains_key(id)).ok_or_else(|| invalid("PDF root was not admitted by preflight"))?;
    let trailer = format!("/Root {} {} R", root.0, root.1);
    let admitted = canonical_pdf(
        &bodies,
        trailer.as_bytes(),
        || cancelled(cancel),
        |out, bytes| {
            out.extend_from_slice(bytes);
            Ok(())
        },
    )?;
    let pdf = hayro_syntax::Pdf::new(admitted).map_err(|e| invalid(&format!("{e:?}")))?;
    if pdf.len() > options.limits.objects {
        return Err(ImportError::Limit("xref object"));
    }
    let root = pdf.xref().root_id();
    if !g.objects.contains_key(&(root.obj_number as u32, root.gen_number as u16)) {
        return Err(invalid("xref root was not admitted by preflight"));
    }
    for object in pdf.objects() {
        cancelled(cancel)?;
        let dict = match object {
            hayro_syntax::object::Object::Dict(d) => Some(d),
            hayro_syntax::object::Object::Stream(s) => Some(s.dict().clone()),
            _ => None,
        };
        if let Some(dict) = dict {
            let mut lexer = Lexer::new(dict.data(), options, cancel);
            let token = lexer.next()?.ok_or_else(|| invalid("empty xref dictionary"))?;
            let value = lexer.value(token, 0)?;
            g.inspect(&value)?;
            let id = dict.obj_id().ok_or_else(|| invalid("xref dictionary without identity"))?;
            let record = g.objects.get(&(id.obj_number as u32, id.gen_number as u16)).ok_or_else(|| invalid("xref object was not admitted by preflight"))?;
            if value != record.value {
                return Err(invalid("xref/preflight object mismatch"));
            }
        }
    }
    Ok(Admitted { pdf, groups: std::rc::Rc::new(groups), unverified_group_space })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod dsfix_tests {
    use super::*;
    fn guard<'a>(options: &'a ImportOptions, cancel: &'a AtomicBool) -> Guard<'a> {
        Guard { options, cancel, objects: BTreeMap::new(), bytes: 0, streams: vec![], binary: BTreeSet::new(), inline_images: 0 }
    }
    #[test]
    fn dsfix_flate_decoded_bytes_are_charged_once_and_bombs_stay_bounded() {
        use std::io::Write;
        let mut options = ImportOptions::default();
        options.limits.decompressed_bytes = 32;
        let cancel = AtomicBool::new(false);
        let dict = Value::Dict(BTreeMap::from([(b"Filter".to_vec(), Value::Name(b"FlateDecode".to_vec()))]));
        let compressed = |n| {
            let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
            encoder.write_all(&vec![42; n]).unwrap();
            encoder.finish().unwrap()
        };
        let mut g = guard(&options, &cancel);
        assert_eq!(g.stream(&dict, &compressed(32)).unwrap().len(), 32);
        assert_eq!(g.bytes, 32);
        assert!(guard(&options, &cancel).stream(&dict, &compressed(33)).is_err());
    }
    #[test]
    fn dsfix_jpeg_pixel_allocation_charged_once_with_header_validation() {
        let mut bytes = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut bytes).encode(&[0; 12], 2, 2, image::ExtendedColorType::Rgb8).unwrap();
        let dict = |w| {
            Value::Dict(BTreeMap::from([
                (b"Filter".to_vec(), Value::Name(b"DCTDecode".to_vec())),
                (b"Subtype".to_vec(), Value::Name(b"Image".to_vec())),
                (b"Width".to_vec(), Value::Number(w)),
                (b"Height".to_vec(), Value::Number(2.)),
            ]))
        };
        let mut options = ImportOptions::default();
        options.limits.decompressed_bytes = 64;
        let cancel = AtomicBool::new(false);
        let mut g = guard(&options, &cancel);
        assert!(g.stream(&dict(2.), &bytes).unwrap().is_empty());
        assert_eq!(g.bytes, 64);
        assert!(guard(&options, &cancel).stream(&dict(3.), &bytes).is_err());
    }
}
