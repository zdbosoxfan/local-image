use super::*;

// Param helpers

pub(super) fn bad(cmd: &str, msg: impl Into<String>) -> EngineError {
    EngineError::BadParams { cmd: cmd.into(), msg: msg.into() }
}

/// Integer parameter that also accepts JSON floats (UIs send `12.0`); rounds.
pub(crate) fn int(p: &Value, key: &str) -> Option<i64> {
    p.get(key).and_then(|v| v.as_i64().or_else(|| v.as_f64().filter(|f| f.is_finite()).map(|f| f.round() as i64)))
}

/// [`int`] narrowed to `i32` for geometry: `None` when absent, and a bad-params error when the
/// value would wrap through `as i32` — out-of-range integers truncate by multiples of 2^32,
/// which silently relocates geometry (`dx = 2^32 + 50` moves 50 px, `3e9` goes negative)
/// instead of erroring.
pub(crate) fn int_i32(cmd: &str, p: &Value, key: &str) -> Result<Option<i32>> {
    match int(p, key) {
        None => Ok(None),
        Some(v) => i32::try_from(v).map(Some).map_err(|_| bad(cmd, format!("`{key}` = {v} is outside the 32-bit coordinate range"))),
    }
}

/// An id (layer comp, slice, style…) from a JSON value: a bad-params error unless it is a whole
/// number in `u32` range. `as u32` would wrap `2^32 + 1` to `1` and target a real item.
pub(crate) fn u32_id(cmd: &str, key: &str, v: &Value) -> Result<u32> {
    v.as_u64().and_then(|n| u32::try_from(n).ok()).ok_or_else(|| bad(cmd, format!("`{key}` = {v} is not a valid id (0..={})", u32::MAX)))
}

/// [`u32_id`] of `p[key]`: `None` when absent.
pub(crate) fn u32_id_param(cmd: &str, p: &Value, key: &str) -> Result<Option<u32>> {
    p.get(key).map(|v| u32_id(cmd, key, v)).transpose()
}

/// JSON numbers may be finite f64 values but overflow when stored in a document's f32 field.
pub(crate) fn finite_f32(cmd: &str, key: &str, value: f64) -> Result<f32> {
    let narrowed = value as f32;
    if narrowed.is_finite() { Ok(narrowed) } else { Err(bad(cmd, format!("`{key}` must fit a finite 32-bit number"))) }
}

/// Effect and type parameters hold nested colour arrays and snapshots as well as scalars:
/// validate every number before parsing or editing, so none is stored as infinity (which no
/// save could write back).
pub(crate) fn check_f32_values(cmd: &str, value: &Value) -> Result<()> {
    // Bound the call stack without allocating a work list proportional to an input array.
    fn check(cmd: &str, value: &Value, depth: usize) -> Result<()> {
        if depth > 64 {
            return Err(bad(cmd, "parameters nested deeper than 64 levels"));
        }
        match value {
            Value::Number(n) => {
                finite_f32(cmd, "number", n.as_f64().ok_or_else(|| bad(cmd, "invalid number"))?)?;
            }
            Value::Array(a) => {
                for v in a {
                    check(cmd, v, depth + 1)?;
                }
            }
            Value::Object(o) => {
                for v in o.values() {
                    check(cmd, v, depth + 1)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
    check(cmd, value, 0)
}

/// The colour parameter `key`, or `default` when it is absent or null. A malformed colour is
/// refused (see [`parse_color`]), never read as black or as the default.
pub(crate) fn color_param(cmd: &str, p: &Value, key: &str, default: [f32; 4]) -> Result<[f32; 4]> {
    Ok(optional_color_param(cmd, p, key)?.unwrap_or(default))
}

pub(crate) fn parse_hex(s: &str) -> Option<[f32; 4]> {
    let h = s.strip_prefix('#').unwrap_or(s);
    let alpha = match h.len() {
        6 => 255,
        8 => h.get(6..).filter(|a| a.bytes().all(|b| b.is_ascii_hexdigit())).and_then(|a| u8::from_str_radix(a, 16).ok())?,
        _ => return None,
    };
    let li_color::Rgb8(r, g, b) = li_color::Rgb8::from_hex(h.get(..6)?)?;
    Some([r, g, b, alpha].map(|v| f32::from(v) / 255.0))
}
