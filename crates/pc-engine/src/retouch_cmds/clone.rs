use super::heal::pad_coverage;
use super::sampling::{SampleLayers, sample_layers};
use super::*;

/// Where a clone stroke samples: `offset` / `source` params, else the active Clone Source slot,
/// with the slot's (or the call's) scale, rotation and flips (see `presets::clone_source`).
pub(super) fn clone_mapping(s: &Session, p: &Value, stroke: &Stroke, cmd: &str) -> Result<crate::presets::clone_source::Mapping> {
    let f = stroke.points[0];
    crate::presets::clone_source::resolve(s, p, (f.x, f.y), cmd)
}

/// Source pixels for destination `rect`: a translated read, or a bilinear resample when the
/// clone source is scaled, rotated or flipped.
pub(super) fn clone_sample(
    pre: &Document,
    id: Option<LayerId>,
    surf: &Surface,
    which: SampleLayers,
    source: &clone_sampling::CloneFrom,
    rect: Rect,
    map: &crate::presets::clone_source::Mapping,
    cmd: &str,
) -> Result<Region> {
    if map.is_translation() {
        let off = map.offset();
        let src = rect.translate(off.0, off.1);
        // Upstream af3c99d8 (#1111): `translate` saturates at the i32 edges, so a far source yields
        // a window smaller than `rect`; relabelling that as `rect` would index past the sampled pixels.
        if src.width() != rect.width() || src.height() != rect.height() {
            return Err(bad(cmd, format!("source offset [{}, {}] is too far: the sample window leaves the coordinate range", off.0, off.1)));
        }
        let mut r = source.sample(pre, id, surf, which, src, cmd)?;
        r.rect = rect;
        return Ok(r);
    }
    // A small W/H scale makes the source window enormous for a bounded destination: refuse it
    // before the dense read allocates it.
    let sr = map.source_rect(rect);
    if u64::from(sr.width()) * u64::from(sr.height()) > MAX_CLONE_SOURCE_PIXELS {
        return Err(bad(cmd, "the scaled clone source covers too large an area; raise the clone source's W/H or use a smaller brush"));
    }
    let src = source.sample(pre, id, surf, which, sr, cmd)?;
    Ok(crate::presets::clone_source::resample(&src, rect, map, alpha_index(&source.sample_format(surf))))
}

/// Result JSON shared by Clone Stamp and Healing Brush: the offset used and where the next stroke
/// should sample from if the UI keeps Photoshop's "Aligned" semantics.
pub(super) fn clone_result(dmg: Rect, off: (i32, i32), aligned: bool, p: &Value, stroke: &Stroke) -> Value {
    let f = stroke.points[0];
    let source = point(p, "source").unwrap_or((f.x + off.0 as f64, f.y + off.1 as f64));
    // Aligned: the offset persists (next stroke samples at its own first point + offset).
    // Non-aligned: every stroke restarts at the original source point.
    json!({ "damage": damage_json(dmg), "offset": [off.0, off.1], "aligned": aligned, "nextSource": if aligned { Value::Null } else { json!([source.0, source.1]) } })
}

pub(super) fn blend_param(p: &Value, cmd: &str) -> Result<BlendMode> {
    match p.get("mode").and_then(Value::as_str) {
        None => Ok(BlendMode::Normal),
        Some(m) => blend_from_str(m).ok_or_else(|| bad(cmd, format!("unknown blend mode `{m}`"))),
    }
}

/// Clamp results into the storable range: integer depths to 0..1, float depths only below at 0;
/// alpha always 0..1.
pub(super) fn clamp_samples(fmt: &PixelFormat, data: &mut [f32]) {
    let n = fmt.channels();
    let a = alpha_index(fmt);
    let float = fmt.sample == SampleType::F32;
    for px in data.chunks_exact_mut(n) {
        for (c, v) in px.iter_mut().enumerate() {
            *v = if Some(c) == a || !float { v.clamp(0.0, 1.0) } else { v.max(0.0) };
        }
    }
}

// Clone Stamp / Healing Brush / History Brush

pub(super) fn clone_stamp(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "paint.cloneStamp";
    let (stroke, id) = parse_brush(s, p, CMD)?;
    reject_huge_stroke(CMD, &stroke)?;
    let which = sample_layers(p, CMD)?;
    let mode = blend_param(p, CMD)?;
    let aligned = flag(p, "aligned", true);
    let seamless = flag(p, "seamless", false);
    let source = clone_sampling::resolve(s, p, CMD)?;
    let map = clone_mapping(s, p, &stroke, CMD)?;
    let off = map.offset();
    let dmg = run_stroke(s, "Clone Stamp", id, p, |pre, surf, sel, lock| {
        let (bounds, cov) = coverage(CMD, &stroke)?;
        if seamless {
            // local-image: Seamless: the cloned pixels take the colour around the stroke (mean
            // value coordinates), as GIMP's seamless clone.
            let (g, cov) = pad_coverage(bounds, &cov, 2);
            let (fmt, native) = (source.sample_format(surf), surf.format());
            let src = clone_sample(pre, id, surf, which, &source, g, &map, CMD)?;
            let dst = if which == SampleLayers::Current { Region::read(surf, g) } else { composite_region(pre, id, which, g, native) };
            let dst = if fmt.alpha && !native.alpha { clone_sampling::opaque_alpha(dst, native) } else { dst };
            let mask: Vec<bool> = cov.iter().map(|c| *c > 0.0).collect();
            let paint = mvc_region(&fmt, &src, &dst, &mask);
            return Ok(clone_sampling::apply_clone_coverage(surf, g, &cov, stroke.brush.opacity, sel, lock, &paint, mode));
        }
        // Samples come from the pre-stroke state, so pixels painted earlier in the stroke are never re-cloned.
        let paint = clone_sample(pre, id, surf, which, &source, bounds, &map, CMD)?;
        Ok(clone_sampling::apply_clone_coverage(surf, bounds, &cov, stroke.brush.opacity, sel, lock, &paint, mode))
    })?;
    crate::presets::clone_source::remember_mapping(s, p, &map);
    Ok(clone_result(dmg, off, aligned, p, &stroke))
}
