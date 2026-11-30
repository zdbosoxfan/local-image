//! Creative 3D LUT files for Image › Adjustments › Color Lookup: `.cube` (Adobe/Resolve), `.3dl`
//! (Autodesk Lustre / Flame) and `.look` (SpeedGrade XML), plus a few generated (CC0) looks.
//!
//! Every table is normalised to [`LutFile`]: `size`³ RGB triplets in 0..=1, **red varying
//! fastest** (`((b·size + g)·size + r)·3`). Formats follow their public descriptions: the Adobe
//! "Cube LUT Specification 1.0", the Lustre 3DL layout as documented by OpenColorIO, and the
//! SpeedGrade `.look` XML (hex-encoded little-endian float32 RGB triplets).

/// A parsed 3D LUT.
#[derive(Clone, Debug, PartialEq)]
pub struct LutFile {
    pub title: String,
    pub size: usize,
    /// `size`³ × 3 values, red fastest.
    pub data: Vec<f32>,
}

/// Largest edge length accepted (64³ is Photoshop's practical maximum; 129 leaves headroom while
/// keeping the GPU table within texture limits).
pub const MAX_SIZE: usize = 129;
/// Develop historically accepts up to 256³, retained by the richer domain-aware parser.
pub const DEVELOP_MAX_SIZE: usize = 256;

/// Parsed input domain, retained separately to keep the legacy `LutFile` struct API.
#[derive(Clone, Debug, PartialEq)]
pub struct ParsedLut {
    pub lut: LutFile,
    pub domain_min: [f32; 3],
    pub domain_max: [f32; 3],
    pub title: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LutError(pub String);

impl std::fmt::Display for LutError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for LutError {}

fn err<T>(msg: impl Into<String>) -> Result<T, LutError> {
    Err(LutError(msg.into()))
}

fn checked_data_len(size: usize) -> Result<(usize, usize), LutError> {
    if !(2..=DEVELOP_MAX_SIZE).contains(&size) {
        return err(format!("unsupported LUT size {size}"));
    }
    let entries = size.checked_pow(3).ok_or_else(|| LutError(format!("unsupported LUT size {size}")))?;
    let data_len = entries.checked_mul(3).ok_or_else(|| LutError(format!("unsupported LUT size {size}")))?;
    Ok((entries, data_len))
}

impl LutFile {
    /// The identity table of edge `size`.
    pub fn identity(size: usize) -> Self {
        Self::from_fn("Identity", size, |c| c)
    }

    /// Samples `f` on an `size`³ grid.
    pub fn from_fn(title: &str, size: usize, f: impl Fn([f32; 3]) -> [f32; 3]) -> Self {
        let m = (size.max(2) - 1) as f32;
        let mut data = Vec::with_capacity(size * size * size * 3);
        for b in 0..size {
            for g in 0..size {
                for r in 0..size {
                    let o = f([r as f32 / m, g as f32 / m, b as f32 / m]);
                    data.extend(o.map(|v| v.clamp(0.0, 1.0)));
                }
            }
        }
        LutFile { title: title.to_string(), size, data }
    }

    fn check(self) -> Result<Self, LutError> {
        let (entries, data_len) = checked_data_len(self.size)?;
        if self.data.len() != data_len {
            return err(format!("expected {entries} entries, found {}", self.data.len() / 3));
        }
        if self.data.iter().any(|v| !v.is_finite()) {
            return err("non-finite LUT value");
        }
        Ok(self)
    }
}

/// Parses a LUT, picking the format from `file_name`'s extension (falls back to sniffing).
pub fn parse(file_name: &str, bytes: &[u8]) -> Result<LutFile, LutError> {
    let lower = file_name.to_ascii_lowercase();
    let text = decode_text(bytes);
    if lower.ends_with(".3dl") {
        parse_3dl(&text)
    } else if lower.ends_with(".look") || text.trim_start().starts_with('<') {
        parse_look(&text)
    } else {
        parse_cube(&text)
    }
}

/// Parse any supported format while preserving Cube input-domain metadata.
pub fn parse_with_domain(file_name: &str, bytes: &[u8]) -> Result<ParsedLut, LutError> {
    let lower = file_name.to_ascii_lowercase();
    let text = decode_text(bytes);
    let lut = if lower.ends_with(".3dl") {
        parse_3dl_inner(&text)?
    } else if lower.ends_with(".look") || text.trim_start().starts_with('<') {
        parse_look_inner(&text)?
    } else {
        return parse_cube_with_domain(&text);
    };
    Ok(ParsedLut { title: (!lut.title.is_empty()).then(|| lut.title.clone()), lut, domain_min: [0.0; 3], domain_max: [1.0; 3] })
}

/// A LUT file's text, without a UTF-8 byte-order mark (it would stay on the first keyword).
fn decode_text(bytes: &[u8]) -> std::borrow::Cow<'_, str> {
    String::from_utf8_lossy(bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes))
}

/// Adobe / Resolve `.cube`. 1D LUTs (`LUT_1D_SIZE`) are expanded to a 33³ table.
pub fn parse_cube(text: &str) -> Result<LutFile, LutError> {
    let parsed = parse_cube_with_domain(text)?;
    if parsed.lut.size > MAX_SIZE {
        return err(format!("unsupported LUT size {}", parsed.lut.size));
    }
    Ok(parsed.lut)
}

pub fn parse_cube_with_domain(text: &str) -> Result<ParsedLut, LutError> {
    let mut title = String::new();
    let mut has_title = false;
    let (mut size3, mut size1) = (0usize, 0usize);
    let (mut dmin, mut dmax) = ([0.0f32; 3], [1.0f32; 3]);
    let mut rows: Vec<f32> = Vec::new();
    for line in text.lines() {
        // Only a quote that opens a TITLE value protects '#'; an unquoted title ends at '#'.
        if let Some(quoted) = line
            .trim_start()
            .strip_prefix("TITLE")
            .filter(|rest| rest.starts_with(char::is_whitespace))
            .and_then(|rest| rest.trim_start().strip_prefix('"'))
        {
            let Some((value, _)) = quoted.split_once('"') else { return err("unterminated quoted TITLE") };
            has_title = true;
            title = value.to_string();
            continue;
        }
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let mut it = line.split_whitespace();
        let key = it.next().unwrap_or("");
        let nums = |it: std::str::SplitWhitespace<'_>| -> Result<[f32; 3], LutError> {
            let v: Vec<f32> = it.map(|s| s.parse().ok()).collect::<Option<_>>().ok_or_else(|| LutError(format!("bad line `{line}`")))?;
            if v.len() == 3 { Ok([v[0], v[1], v[2]]) } else { err(format!("bad line `{line}`")) }
        };
        match key {
            "TITLE" => {
                has_title = true;
                title = line[5..].trim().trim_matches('"').to_string();
            }
            "LUT_3D_SIZE" => {
                size3 = it.next().and_then(|s| s.parse().ok()).ok_or_else(|| LutError("bad LUT_3D_SIZE".into()))?;
                checked_data_len(size3)?;
            }
            "LUT_1D_SIZE" => size1 = it.next().and_then(|s| s.parse().ok()).ok_or_else(|| LutError("bad LUT_1D_SIZE".into()))?,
            "DOMAIN_MIN" => dmin = nums(it)?,
            "DOMAIN_MAX" => dmax = nums(it)?,
            "LUT_3D_INPUT_RANGE" | "LUT_1D_INPUT_RANGE" => {
                let v: Vec<f32> = it.filter_map(|s| s.parse().ok()).collect();
                if v.len() == 2 {
                    dmin = [v[0]; 3];
                    dmax = [v[1]; 3];
                }
            }
            k if k.starts_with(|c: char| c.is_ascii_digit() || c == '-' || c == '+' || c == '.') => {
                let mut v = vec![k.parse::<f32>().map_err(|_| LutError(format!("bad number in `{line}`")))?];
                for value in it {
                    v.push(value.parse::<f32>().map_err(|_| LutError(format!("bad number in `{line}`")))?);
                }
                if v.len() != 3 {
                    return err(format!("bad data line `{line}`"));
                }
                rows.extend(v);
            }
            // Unknown keywords (e.g. Resolve's LUT_IN_VIDEO_RANGE) are ignored, as the spec allows.
            _ => {}
        }
    }
    if dmin.iter().zip(dmax).any(|(&lo, hi)| !lo.is_finite() || !hi.is_finite() || !(hi - lo).is_finite() || hi <= lo) {
        return err("invalid LUT input domain");
    }
    if size3 > 0 {
        let parsed_title = has_title.then(|| title.clone());
        return Ok(ParsedLut { lut: LutFile { title, size: size3, data: rows }.check()?, domain_min: dmin, domain_max: dmax, title: parsed_title });
    }
    if size1 >= 2 {
        let expected_rows = size1.checked_mul(3).ok_or_else(|| LutError(format!("unsupported 1D LUT size {size1}")))?;
        if rows.len() != expected_rows {
            return err("no LUT_3D_SIZE in .cube file");
        }
        let curve = |ch: usize, v: f32| {
            let x = v.clamp(0.0, 1.0) * (size1 - 1) as f32;
            let i = (x.floor() as usize).min(size1 - 2);
            let f = x - i as f32;
            rows[i * 3 + ch] * (1.0 - f) + rows[(i + 1) * 3 + ch] * f
        };
        let mut l = LutFile::from_fn(&title, 33, |c| [curve(0, c[0]), curve(1, c[1]), curve(2, c[2])]);
        l.title = title;
        return Ok(ParsedLut { title: has_title.then(|| l.title.clone()), lut: l.check()?, domain_min: dmin, domain_max: dmax });
    }
    err("no LUT_3D_SIZE in .cube file")
}

/// Lustre `.3dl`: an optional `3DMESH` magic and `Mesh <inBits> <outBits>` line, an optional
/// shaper line of input values, then integer RGB rows with **blue** varying fastest. The `Mesh`
/// line declares the cube edge (2^inBits + 1) and the output code range (up to 2^outBits - 1),
/// as Photoshop honours; without it the edge is the cube root of the row count and the output
/// bit depth is inferred from the largest value. A shaper that isn't the even ramp is applied
/// before the table, as Photoshop does: see [`apply_shaper`].
pub fn parse_3dl(text: &str) -> Result<LutFile, LutError> {
    editor_limit(parse_3dl_inner(text)?)
}

fn editor_limit(lut: LutFile) -> Result<LutFile, LutError> {
    if lut.size > MAX_SIZE {
        return err(format!("unsupported LUT size {}", lut.size));
    }
    Ok(lut)
}

fn parse_3dl_inner(text: &str) -> Result<LutFile, LutError> {
    let mut rows: Vec<[f64; 3]> = Vec::new();
    let mut shaper = None;
    let mut mesh: Option<(u32, u32)> = None;
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with(|c: char| c.is_ascii_alphabetic()) {
            // `Mesh` is the only header keyword with data, and only as exactly two integers;
            // any other form is ignored like every other text line.
            let mut it = line.split_whitespace();
            if it.next().is_some_and(|k| k.eq_ignore_ascii_case("Mesh")) {
                let fields: Vec<&str> = it.collect();
                if let [a, b] = fields.as_slice()
                    && let (Ok(in_bits), Ok(out_bits)) = (a.parse::<u32>(), b.parse::<u32>())
                    && (1..=7).contains(&in_bits)
                    && (1..=16).contains(&out_bits)
                {
                    mesh = Some((in_bits, out_bits));
                }
            }
            continue;
        }
        let v: Vec<f64> = line.split_whitespace().filter_map(|s| s.parse().ok()).collect();
        if v.len() == 3 {
            rows.push([v[0], v[1], v[2]]);
        }
        if v.len() >= 2 && v.len() != 3 && shaper.replace(v).is_some() {
            return err("multiple .3dl shapers are not supported");
        }
    }
    let cube_edge = |count: usize| {
        let n = (count as f64).cbrt().round() as usize;
        (n >= 2 && n.checked_pow(3) == Some(count)).then_some(n)
    };
    // A three-knot header looks like an RGB row. Only treat it as a header when
    // all rows are not a cube and the remaining rows are; ordinary RGB cubes stay intact.
    if shaper.is_none() && cube_edge(rows.len()).is_none() && rows.len() > 1 && cube_edge(rows.len() - 1).is_some() {
        shaper = Some(rows.remove(0).to_vec());
    }
    let n = match mesh {
        Some((in_bits, _)) => {
            let n = (1usize << in_bits) + 1;
            if rows.len() != n * n * n {
                return err(format!("expected {} rows for the declared {n}³ cube, found {}", n * n * n, rows.len()));
            }
            n
        }
        None => cube_edge(rows.len()).ok_or_else(|| LutError(format!("{} rows is not a cube", rows.len())))?,
    };
    checked_data_len(n)?;
    let max = rows.iter().flatten().fold(0.0f64, |a, &b| a.max(b));
    // A declared range covers every in-range code, so code 1 under 12 bits is 1/4095; a node
    // beyond it means a wrong declaration, and the inference keeps such a file loading.
    let scale = match mesh.map(|(_, out_bits)| f64::from((1u32 << out_bits) - 1)) {
        Some(declared) if max <= declared => declared,
        _ if max <= 1.0 => 1.0,
        _ => [255.0, 1023.0, 4095.0, 16383.0, 65535.0].into_iter().find(|&s| max <= s).unwrap_or(max),
    };
    let mut data = vec![0.0f32; n * n * n * 3];
    for (i, row) in rows.iter().enumerate() {
        let (r, g, b) = (i / (n * n), (i / n) % n, i % n);
        let at = ((b * n + g) * n + r) * 3;
        for k in 0..3 {
            data[at + k] = (row[k] / scale) as f32;
        }
    }
    let lut = LutFile { title: String::new(), size: n, data }.check()?;
    Ok(match shaper {
        Some(shaper) => apply_shaper(lut, &shaper),
        None => lut,
    })
}

/// Bakes a `.3dl` shaper into the table. Photoshop applies the shaper row as a 1-D curve on each
/// input channel ahead of the 3-D table (input `x` reads the shaper, sampled evenly over 0..1,
/// at `x`, interpolated linearly), so each node becomes the table's own trilinear value at the
/// shaped input. The shaper runs from 0 to its last value. An even ramp (the usual shaper)
/// changes nothing and is skipped, and a shaper that isn't finite or doesn't rise to a positive
/// peak is ignored rather than trusted. With as many shaper points as table nodes, as in Lustre
/// files, the result is exact for an identity table and an approximation otherwise.
fn apply_shaper(lut: LutFile, shaper: &[f64]) -> LutFile {
    let m = shaper.len();
    let peak = shaper.last().copied().unwrap_or(0.0);
    if m < 2 || !peak.is_finite() || peak <= 0.0 || shaper.iter().any(|v| !v.is_finite()) {
        return lut;
    }
    // Quantized integer identity shapers may differ by one code (OCIO allows two).
    // The old normalized test dialect also permits a linear arbitrary integer range.
    let tolerance = if peak > 16.0 { 2.0 } else { 1e-6 };
    let step = peak / (m - 1) as f64;
    if shaper.iter().enumerate().all(|(i, &v)| (v - i as f64 * step).abs() <= tolerance) {
        return lut;
    }
    let curve = |x: f64| -> f32 {
        let p = x.clamp(0.0, 1.0) * (m - 1) as f64;
        let i = (p.floor() as usize).min(m - 2);
        let f = p - i as f64;
        let (a, b) = (shaper[i], shaper[i + 1]);
        ((a + (b - a) * f) / peak).clamp(0.0, 1.0) as f32
    };
    let n = lut.size;
    let step = (n - 1) as f64;
    let mut data = Vec::with_capacity(lut.data.len());
    for b in 0..n {
        for g in 0..n {
            for r in 0..n {
                let at = [curve(r as f64 / step), curve(g as f64 / step), curve(b as f64 / step)];
                data.extend(crate::lut::sample_rgb(&lut.data, n, at, false));
            }
        }
    }
    LutFile { data, ..lut }
}

/// SpeedGrade `.look`: `<size>` and a hex `<data>` string of little-endian float32 RGB triplets
/// (red fastest).
pub fn parse_look(text: &str) -> Result<LutFile, LutError> {
    editor_limit(parse_look_inner(text)?)
}

// A deliberately small tag reader for the supported baked-table dialect; no native XML
// dependencies. Tag boundaries prevent <LUTMetadata> from being mistaken for <LUT>.
fn xml_section<'a>(text: &'a str, name: &str) -> Result<Option<&'a str>, LutError> {
    let opening = format!("<{name}");
    let mut rest = text;
    while let Some(at) = rest.find(&opening) {
        let tail = &rest[at + opening.len()..];
        if !tail.starts_with(|c: char| c == '>' || c == '/' || c.is_ascii_whitespace()) {
            rest = tail;
            continue;
        }
        let open_end = tail.find('>').ok_or_else(|| LutError(format!("unterminated <{name}> in .look")))?;
        if tail[..open_end].trim_end().ends_with('/') {
            return Ok(Some(""));
        }
        let body = &tail[open_end + 1..];
        let close = body.find(&format!("</{name}>")).ok_or_else(|| LutError(format!("unterminated <{name}> in .look")))?;
        return Ok(Some(&body[..close]));
    }
    Ok(None)
}

fn parse_look_inner(text: &str) -> Result<LutFile, LutError> {
    // Baked table tags belong to <LUT>, not arbitrary shader metadata. Keep accepting the
    // direct <look><size>... dialect when no LUT block exists.
    let table = xml_section(text, "LUT")?.or(xml_section(text, "look")?).unwrap_or(text);
    let mut mask_rest = text;
    while let Some(at) = mask_rest.find("<mask") {
        let tail = &mask_rest[at + 5..];
        if !tail.starts_with(|c: char| c == '>' || c == '/' || c.is_ascii_whitespace()) {
            mask_rest = tail;
            continue;
        }
        let end = tail.find('>').ok_or_else(|| LutError("unterminated .look mask".into()))?;
        if !tail[..end].trim_end().ends_with('/') {
            let body = &tail[end + 1..];
            let close = body.find("</mask>").ok_or_else(|| LutError("unterminated .look mask".into()))?;
            if !body[..close].trim().is_empty() {
                return err("unsupported masked .look; only unmasked baked LUTs are supported");
            }
            mask_rest = &body[close + 7..];
        } else {
            mask_rest = &tail[end + 1..];
        }
    }
    let tag = |name: &str| -> Result<Option<String>, LutError> {
        Ok(xml_section(table, name)?.map(|s| s.trim().trim_matches(['\"', '\'']).trim().to_string()))
    };
    let size: usize = tag("size")?.and_then(|s| s.parse().ok()).ok_or_else(|| LutError("no <size> in .look".into()))?;
    let (entries, _) = checked_data_len(size)?;
    let raw = tag("data")?.ok_or_else(|| LutError("no <data> in .look".into()))?;
    let mut hex = Vec::new();
    for c in raw.bytes() {
        if c.is_ascii_hexdigit() {
            hex.push(c);
        } else if !c.is_ascii_whitespace() && c != b'"' && c != b'\'' {
            return err("non-hex character in .look data");
        }
    }
    if hex.len() % 8 != 0 {
        return err("incomplete float32 hex value in .look data");
    }
    let nib = |c: u8| (c as char).to_digit(16).unwrap_or(0) as u8;
    let bytes: Vec<u8> = hex.as_chunks::<2>().0.iter().map(|p| nib(p[0]) << 4 | nib(p[1])).collect();
    let floats: Vec<f32> = bytes.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
    let rgba_entries = entries.checked_mul(4).ok_or_else(|| LutError(format!("unsupported LUT size {size}")))?;
    let data = if floats.len() == rgba_entries { floats.as_chunks::<4>().0.iter().flat_map(|c| [c[0], c[1], c[2]]).collect() } else { floats };
    LutFile { title: xml_section(text, "title")?.map(|s| s.trim().trim_matches('"').to_string()).unwrap_or_default(), size, data }.check()
}

/// Writes a `.cube` file (what Photoshop embeds in a Color Lookup layer).
pub fn write_cube(l: &LutFile) -> String {
    let mut s = String::new();
    if !l.title.is_empty() {
        s.push_str(&format!("TITLE \"{}\"\n", l.title.replace('"', "'").replace(['\n', '\r'], " ")));
    }
    s.push_str(&format!("LUT_3D_SIZE {}\n", l.size));
    for c in l.data.as_chunks::<3>().0 {
        s.push_str(&format!("{:.6} {:.6} {:.6}\n", c[0], c[1], c[2]));
    }
    s
}

fn luma(c: [f32; 3]) -> f32 {
    0.299 * c[0] + 0.587 * c[1] + 0.114 * c[2]
}

fn smooth(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

/// Generated looks shipped with Photocraft (procedural, CC0): `(id, label)`.
pub const BUILTIN: [(&str, &str); 8] = [
    ("warm", "Warm Filter"),
    ("cool", "Cool Filter"),
    ("tealOrange", "Teal & Orange"),
    ("bleachBypass", "Bleach Bypass"),
    ("fadedFilm", "Faded Film"),
    ("dayForNight", "Day for Night"),
    ("monoContrast", "Mono High Contrast"),
    ("crossProcess", "Cross Process"),
];

/// A built-in look by id (33³), or None.
pub fn builtin(id: &str) -> Option<LutFile> {
    let label = BUILTIN.iter().find(|b| b.0 == id)?.1;
    let f: Box<dyn Fn([f32; 3]) -> [f32; 3]> = match id {
        "warm" => Box::new(|c: [f32; 3]| [c[0] * 0.92 + 0.08, c[1] * 0.97 + 0.02, c[2] * 0.85]),
        "cool" => Box::new(|c: [f32; 3]| [c[0] * 0.86, c[1] * 0.97 + 0.01, c[2] * 0.9 + 0.1]),
        "tealOrange" => Box::new(|c: [f32; 3]| {
            // Shadows toward teal, highlights toward orange, skin-ish midtones kept.
            let l = luma(c);
            let t = smooth(l);
            let teal = [0.0, 0.5, 0.55];
            let orange = [1.0, 0.62, 0.3];
            std::array::from_fn(|k| {
                let tint = teal[k] * (1.0 - t) + orange[k] * t;
                c[k] * 0.75 + (tint * l * 1.1).min(1.0) * 0.25 + (smooth(c[k]) - c[k]) * 0.3
            })
        }),
        "bleachBypass" => Box::new(|c: [f32; 3]| {
            let l = luma(c);
            let s = smooth(l);
            std::array::from_fn(|k| {
                let desat = c[k] * 0.45 + l * 0.55;
                desat * 0.5 + s * 0.5
            })
        }),
        "fadedFilm" => Box::new(|c: [f32; 3]| {
            let l = luma(c);
            let tint = [1.0, 0.96, 0.88];
            std::array::from_fn(|k| (0.08 + (c[k] * 0.8 + l * 0.2) * 0.84) * tint[k] + 0.02)
        }),
        "dayForNight" => Box::new(|c: [f32; 3]| {
            let l = luma(c);
            [l * 0.35, l * 0.45 + c[1] * 0.05, l * 0.65 + c[2] * 0.15]
        }),
        "monoContrast" => Box::new(|c: [f32; 3]| [smooth(smooth(luma(c))); 3]),
        _ /* crossProcess */ => Box::new(|c: [f32; 3]| [smooth(c[0]) * 1.05, c[1] * 1.1 - 0.03, c[2] * 0.7 + 0.15]),
    };
    Some(LutFile::from_fn(label, 33, f))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cube_title_hashes_and_comment_quotes_are_distinct() {
        let rows = "LUT_1D_SIZE 2\n0 0 0 # low\n1 1 1 # high\n";
        for (line, title) in [
            (r#"TITLE "Look #3" # comment "ignored""#, "Look #3"),
            (r#"TITLE Look # "draft""#, "Look"),
            ("  TITLE\t\"Été #2\"", "Été #2"),
            (r#"TITLE "" # empty"#, ""),
        ] {
            assert_eq!(parse_cube(&format!("{line}\n{rows}")).unwrap().title, title);
        }
        let lut = LutFile::from_fn("Look #3", 2, |c| c);
        assert_eq!(parse_cube(&write_cube(&lut)).unwrap().title, "Look #3");
        assert!(parse_cube(&format!("TITLE \"unterminated # title\n{rows}")).is_err());
    }

    #[test]
    fn write_cube_title_with_newline_round_trips() {
        let lut = LutFile::from_fn("Look\nTwo\r\nThree", 2, |c| c);
        let back = parse_cube(&write_cube(&lut)).expect("a written cube parses");
        assert_eq!(back.title, "Look Two  Three");
        assert_eq!(back.data, lut.data);
    }

    #[test]
    fn cube_rejects_invalid_numeric_fields() {
        let text = "LUT_3D_SIZE 2\n0.25 nope 0.5 0.75\n0 0 1\n0 1 0\n0 1 1\n1 0 0\n1 0 1\n1 1 0\n1 1 1\n";
        assert!(parse_cube(text).is_err(), "invalid numeric field must not be ignored");
    }

    #[test]
    fn cube_rejects_non_numeric_domain_tokens() {
        let rows: String = (0..8).map(|i| format!("{} {} {}\n", i & 1, (i >> 1) & 1, i >> 2)).collect();
        assert!(parse_cube_with_domain(&format!("LUT_3D_SIZE 2\nDOMAIN_MAX 1 1 1\n{rows}")).is_ok());
        for domain in ["DOMAIN_MAX 1 x 2 3", "DOMAIN_MIN 0 x 0 0"] {
            assert!(parse_cube_with_domain(&format!("LUT_3D_SIZE 2\n{domain}\n{rows}")).is_err(), "{domain}");
        }
    }

    #[test]
    fn utf8_bom_is_stripped() {
        let l = LutFile::identity(3);
        let mut bytes = vec![0xEF, 0xBB, 0xBF];
        bytes.extend_from_slice(write_cube(&l).as_bytes());
        let p = parse("a.cube", &bytes).unwrap();
        assert_eq!(p.size, l.size);
        assert_eq!(p.title, l.title);
        let titled = LutFile::from_fn("Look", 3, |c| c);
        let mut bytes = vec![0xEF, 0xBB, 0xBF];
        bytes.extend_from_slice(write_cube(&titled).as_bytes());
        assert_eq!(parse("a.cube", &bytes).unwrap().title, "Look");
        assert_eq!(parse_with_domain("a.cube", &bytes).unwrap().title.as_deref(), Some("Look"));
        let mut bytes = vec![0xEF, 0xBB, 0xBF];
        bytes.extend_from_slice(b"LUT_3D_SIZE 2\n");
        for i in 0..8 {
            bytes.extend_from_slice(format!("{} {} {}\n", i & 1, (i >> 1) & 1, i >> 2).as_bytes());
        }
        assert_eq!(parse("a.cube", &bytes).unwrap().size, 2);
    }

    #[test]
    fn look_data_is_little_endian_float32() {
        // Bytes written out by hand rather than by the encoder the parser mirrors, so a wrong byte
        // order fails: 0.25, 0.5, 1.0 (3E800000, 3F000000, 3F800000 stored low byte first), then zeros.
        let hex = format!("0000803E 0000003F 0000803F {}", "00000000 ".repeat(21));
        let xml = format!("<?xml version=\"1.0\"?><look><LUT><size>\"2\"</size><data>\"{hex}\"</data></LUT></look>");
        let data = parse("a.look", xml.as_bytes()).unwrap().data;
        assert_eq!(data[..3], [0.25, 0.5, 1.0]);
        assert!(data[3..].iter().all(|&v| v == 0.0));
    }

    #[test]
    fn cube_roundtrip_and_identity() {
        let id = LutFile::identity(5);
        let text = write_cube(&LutFile { title: "Id".into(), ..id.clone() });
        let back = parse_cube(&text).unwrap();
        assert_eq!(back.size, 5);
        assert_eq!(back.title, "Id");
        for (a, b) in back.data.iter().zip(&id.data) {
            assert!((a - b).abs() < 1e-5);
        }
        // Red varies fastest: entry 1 is (0.25, 0, 0).
        assert_eq!(&back.data[3..6], &[0.25, 0.0, 0.0]);
    }

    #[test]
    fn cube_1d_expands() {
        let text = "LUT_1D_SIZE 2\n0 0 0\n0.5 1 1\n";
        let l = parse_cube(text).unwrap();
        assert_eq!(l.size, 33);
        let last = &l.data[l.data.len() - 3..];
        assert!((last[0] - 0.5).abs() < 1e-6 && (last[1] - 1.0).abs() < 1e-6);

        let mut larger = String::from("LUT_1D_SIZE 256\n");
        for i in 0..256 {
            let value = i as f32 / 255.0;
            larger.push_str(&format!("{value} {value} {value}\n"));
        }
        assert_eq!(parse_cube(&larger).unwrap().size, 33);
    }

    #[test]
    fn cube_1d_size_multiplication_overflow_is_rejected() {
        let text = format!("LUT_1D_SIZE {}\n", usize::MAX);
        assert!(parse_cube(&text).is_err());
    }

    #[test]
    fn three_dl_blue_fastest_and_bit_depth() {
        let mut text = String::from("0 1023\n");
        for r in 0..2 {
            for g in 0..2 {
                for b in 0..2 {
                    text.push_str(&format!("{} {} {}\n", r * 4095, g * 4095, b * 4095));
                }
            }
        }
        let l = parse_3dl(&text).unwrap();
        assert_eq!(l.size, 2);
        assert_eq!(l.data, LutFile::identity(2).data);
    }

    #[test]
    fn look_hex_floats() {
        let id = LutFile::identity(2);
        let hex: String = id.data.iter().flat_map(|v| v.to_le_bytes()).map(|b| format!("{b:02X}")).collect();
        let xml = format!("<?xml version=\"1.0\"?><look><LUT><size>\"2\"</size><data>\"{hex}\"</data></LUT></look>");
        assert_eq!(parse("a.look", xml.as_bytes()).unwrap().data, id.data);
    }

    #[test]
    fn look_3d_size_exponent_overflow_is_rejected() {
        let text = format!("<look><size>{}</size><data>00</data></look>", usize::MAX);
        assert!(parse_look(&text).is_err());
    }

    #[test]
    fn malformed_rejected() {
        assert!(parse_cube("LUT_3D_SIZE 2\n0 0 0\n").is_err());
        assert!(parse_cube("garbage").is_err());
        assert!(parse_cube("LUT_3D_SIZE 99999\n").is_err());
        assert!(parse_3dl("1 2 3\n4 5 6\n").is_err());
        assert!(parse_look("<look></look>").is_err());
    }

    #[test]
    fn builtins_exist_and_are_in_range() {
        for (id, _) in BUILTIN {
            let l = builtin(id).unwrap();
            assert_eq!(l.data.len(), 33 * 33 * 33 * 3);
            assert!(l.data.iter().all(|v| (0.0..=1.0).contains(v)), "{id}");
        }
        assert!(builtin("nope").is_none());
    }
    #[test]
    fn cube_domain_is_retained_and_data_bits_are_unchanged() {
        let text = "TITLE \"Domain\"\nLUT_3D_SIZE 2\nDOMAIN_MIN -1 -2 -3\nDOMAIN_MAX 1 2 3\n0 0 0\n0.125 0.25 0.5\n0 1 0\n1 1 0\n0 0 1\n1 0 1\n0 1 1\n1 1 1\n";
        let parsed = parse_with_domain("domain.cube", text.as_bytes()).unwrap();
        assert_eq!(parsed.domain_min, [-1., -2., -3.]);
        assert_eq!(parsed.domain_max, [1., 2., 3.]);
        let expected: [f32; 24] = [0., 0., 0., 0.125, 0.25, 0.5, 0., 1., 0., 1., 1., 0., 0., 0., 1., 1., 0., 1., 0., 1., 1., 1., 1., 1.];
        assert_eq!(parsed.lut.data.iter().copied().map(f32::to_bits).collect::<Vec<_>>(), expected.map(f32::to_bits));
        assert_eq!(parse_cube(text).unwrap().data, parsed.lut.data);
        assert!(parse_cube_with_domain("LUT_3D_SIZE 2\nDOMAIN_MIN 1 0 0\nDOMAIN_MAX 0 1 1").is_err());
    }
    #[test]
    fn three_dl_8bit_and_identity_shapers_load() {
        let cube = |n: usize, scale: usize| {
            let mut s = String::new();
            for r in 0..n {
                for g in 0..n {
                    for b in 0..n {
                        s.push_str(&format!("{} {} {}\n", r * scale / (n - 1), g * scale / (n - 1), b * scale / (n - 1)));
                    }
                }
            }
            s
        };
        assert_eq!(parse_3dl(&cube(2, 255)).unwrap().data, LutFile::identity(2).data);
        let table = cube(4, 4095);
        let plain = parse_3dl(&table).unwrap();
        assert_eq!(parse_3dl(&format!("0 341 682 1023\n{table}")).unwrap().data, plain.data);
        // Shapers are independent 1D pre-LUTs, so their length need not equal cube edge.
        assert_eq!(parse_3dl(&format!("0 1 2 3\n{}", cube(2, 4095))).unwrap().data, LutFile::identity(2).data);
        for header in ["0 1023", "0 512 1023"] {
            assert_eq!(parse_3dl(&format!("{header}\n{table}")).unwrap().data, plain.data);
        }
        for header in ["200 1023", "0 64 1023"] {
            assert!(parse_3dl(&format!("{header}\n{table}")).is_ok());
        }
        // A plain3³ table has27RGB rows: its first row is never stripped as a header.
        assert_eq!(parse_3dl(&cube(3, 4094)).unwrap().data.len(), 27 * 3);
        assert!(parse_3dl(&format!("0 64 512 1023\n{table}")).is_ok());
    }

    /// An identity `.3dl` of edge `n` (12-bit nodes, blue fastest) under `shaper`.
    fn identity_3dl(shaper: &[u32], n: usize) -> String {
        let mut t = shaper.iter().map(u32::to_string).collect::<Vec<_>>().join(" ") + "\n";
        let node = |i: usize| (i * 4095 / (n - 1)).to_string();
        for r in 0..n {
            for g in 0..n {
                for b in 0..n {
                    t += &format!("{} {} {}\n", node(r), node(g), node(b));
                }
            }
        }
        t
    }

    #[test]
    fn three_dl_shaper_applies_before_the_table() {
        // Photoshop applies a .3dl's shaper row as a curve ahead of the 3-D table. On grey 128 an
        // identity table with the shaper 0 114 455 1023 gives 71 there, and a 17-point squared
        // shaper 64 (upstream's reported measurements); even ramps leave grey 128 as it is.
        let sample = |l: &LutFile, rgb: [f32; 3]| crate::lut::sample_rgb(&l.data, l.size, rgb, false);
        let grey = |l: &LutFile| (sample(l, [128.0 / 255.0; 3])[0] * 255.0).round();
        let bent = parse_3dl(&identity_3dl(&[0, 114, 455, 1023], 4)).unwrap();
        assert_eq!(grey(&bent), 71.0);
        let squared: Vec<u32> = (0..17).map(|i| (1023.0 * (i as f64 / 16.0).powi(2)).round() as u32).collect();
        assert_eq!(grey(&parse_3dl(&identity_3dl(&squared, 17)).unwrap()), 64.0);
        let even4 = parse_3dl(&identity_3dl(&[0, 341, 682, 1023], 4)).unwrap();
        assert_eq!(grey(&even4), 128.0);
        assert_eq!(even4, parse_3dl(&identity_3dl(&[0, 341, 682, 1023], 4).lines().skip(1).collect::<Vec<_>>().join("\n")).unwrap());
        let even17: Vec<u32> = (0..17).map(|i| (1023.0 * i as f64 / 16.0).round() as u32).collect();
        assert_eq!(grey(&parse_3dl(&identity_3dl(&even17, 17)).unwrap()), 128.0);
        // The ends stay put, and the shaper bends each channel on its own.
        assert_eq!(sample(&bent, [0.0, 1.0, 0.0]), [0.0, 1.0, 0.0]);
        let c = sample(&bent, [1.0 / 3.0, 0.0, 2.0 / 3.0]);
        assert!((c[0] - 114.0 / 1023.0).abs() < 1e-4 && (c[2] - 455.0 / 1023.0).abs() < 1e-4, "{c:?}");
        // A shaper that isn't finite is ignored rather than trusted.
        assert!(parse_3dl(&identity_3dl(&[0, 341, 682, 1023], 4).replacen("341", "NaN", 1)).is_ok());
    }

    #[test]
    fn three_dl_mesh_header_declares_edge_and_output_depth() {
        fn table(mesh: &str, n: usize, code: impl Fn(usize, usize, usize) -> usize) -> String {
            let mut s = format!("3DMESH\n{mesh}\n");
            for r in 0..n {
                for g in 0..n {
                    for b in 0..n {
                        let v = code(r, g, b);
                        s.push_str(&format!("{v} {v} {v}\n"));
                    }
                }
            }
            s
        }
        // 10-bit codes under a 12-bit declaration divide by 4095, not the inferred 1023.
        let l = parse_3dl(&table("Mesh 2 12", 5, |r, _, _| r * 255)).unwrap();
        assert_eq!(l.size, 5);
        assert!((l.data[l.data.len() - 3] - 1020.0 / 4095.0).abs() < 1e-6, "{:?}", &l.data[l.data.len() - 3..]);
        // A small max is still a declared code: 1 is 1/4095 of full output, not all of it.
        let l = parse_3dl(&table("Mesh 1 12", 3, |r, g, b| usize::from(r + g + b == 0))).unwrap();
        assert!((l.data[0] - 1.0 / 4095.0).abs() < 1e-6, "{:?}", &l.data[..3]);
        // A row count that disagrees with the declared edge is refused.
        assert!(parse_3dl(&table("Mesh 1 12", 2, |r, _, _| r * 1023)).is_err());
        // A node beyond the declared range keeps the old inference.
        let l = parse_3dl(&table("Mesh 1 10", 3, |r, _, _| r * 2047)).unwrap();
        assert!((l.data[l.data.len() - 3] - 4094.0 / 4095.0).abs() < 1e-6);
        // Anything but exactly two integers is no declaration: a 2³ table stays a 2³ table.
        for mesh in ["Mesh invalid 1 12", "Mesh 1 12 13", "Mesh 1 x", "Mesh 1"] {
            let l = parse_3dl(&table(mesh, 2, |r, _, _| r * 1023)).unwrap();
            assert_eq!(l.size, 2, "{mesh}");
        }
    }

    #[test]
    fn look_scopes_baked_table_and_rejects_mask_or_bad_hex() {
        let id = LutFile::identity(2);
        let hex: String = id.data.iter().flat_map(|v| v.to_le_bytes()).map(|b| format!("{b:02X}")).collect();
        let xml = |data: &str, mask: &str| {
            format!("<look><shaders><size>99</size><data>incorrect</data></shaders>{mask}<LUT><size>2</size><data>{data}</data></LUT></look>")
        };
        assert_eq!(parse_look(&xml(&hex, "<mask/>")).unwrap().data, id.data);
        assert!(parse_look(&xml(&hex, "<mask><region>1</region></mask>")).unwrap_err().0.contains("unsupported masked .look"));
        for bad in [format!("{hex}F"), format!("{hex}GG"), format!("{hex}00")] {
            assert!(parse_look(&xml(&bad, "")).is_err());
        }
    }
}
