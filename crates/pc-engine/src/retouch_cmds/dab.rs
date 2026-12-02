use super::*;

// Toning (Dodge / Burn / Sponge) and focus (Blur / Sharpen), Smudge

/// Per-dab strength such that one pass over a point totals roughly `e`, whatever the spacing
/// (about `1/spacing` dabs overlap each point on the stroke's centre line).
#[inline]
pub(super) fn per_dab(e: f32, spacing: f32) -> f32 {
    1.0 - (1.0 - e.clamp(0.0, 1.0)).powf(spacing.clamp(0.01, 1.0))
}

/// Apply an RGB colour transform `f(rgb, strength)` to each covered pixel of a dab (through straight
/// RGBA, so it works for Gray/CMYK/Lab too; untouched pixels are never round-tripped).
pub(super) fn color_dab(fmt: &PixelFormat, work: &mut Region, fp: &Footprint, strength: f32, spacing: f32, f: impl Fn([f32; 3], f32) -> [f32; 3]) {
    let r = fp.rect.intersect(&work.rect);
    let n = fmt.channels();
    let mut enc = [0.0f32; 8];
    for y in r.y0..r.y1 {
        for x in r.x0..r.x1 {
            let k = per_dab(fp.at(x, y) * strength, spacing);
            if k <= 0.0 {
                continue;
            }
            let px = work.px_mut(x, y);
            let rgba = to_rgba(fmt, px);
            let o = f([rgba[0], rgba[1], rgba[2]], k);
            from_rgba_into(fmt, [o[0], o[1], o[2], rgba[3]], &mut enc);
            let a = alpha_index(fmt);
            for c in 0..n {
                if Some(c) != a {
                    px[c] = enc[c];
                }
            }
        }
    }
}

/// Dodge and Burn: a stroke tones each pixel once, from its original colour, mixed in by the
/// stroke's coverage there (`toned` is the full-exposure colour). Dabs build up coverage as in a
/// brush stroke, capped at full coverage, so Exposure caps a stroke the way Opacity caps a paint
/// stroke: overlapping dabs and passes within one stroke don't compound the tone curve, and a
/// new stroke builds on the last.
pub(super) fn tone_stroke(fmt: PixelFormat, toned: impl Fn([f32; 3]) -> [f32; 3]) -> impl FnMut(&mut Region, &Footprint) {
    /// Side of the cells that remember, per touched pixel, the coverage applied so far and the
    /// original pixel (copied from the working pixels the first time a dab reaches it). Dense
    /// cells rather than a map per pixel: a map lookup per covered pixel made long strokes with
    /// large brushes over ten times slower.
    const CELL: i32 = 64;
    struct Cell {
        cov: Vec<f32>,
        orig: Vec<f32>,
    }
    let mut cells: std::collections::HashMap<(i32, i32), Cell> = std::collections::HashMap::new();
    let a = alpha_index(&fmt);
    let n = fmt.channels();
    move |work: &mut Region, fp: &Footprint| {
        let r = fp.rect.intersect(&work.rect);
        if r.is_empty() {
            return;
        }
        let mut enc = [0.0f32; 8];
        for cy in r.y0.div_euclid(CELL)..=(r.y1 - 1).div_euclid(CELL) {
            for cx in r.x0.div_euclid(CELL)..=(r.x1 - 1).div_euclid(CELL) {
                let cr = Rect::new(cx * CELL, cy * CELL, cx * CELL + CELL, cy * CELL + CELL);
                let part = r.intersect(&cr);
                if part.is_empty() {
                    continue;
                }
                let len = (CELL * CELL) as usize;
                // Coverage -1: not touched yet, so `orig` isn't filled in for that pixel.
                let cell = cells.entry((cx, cy)).or_insert_with(|| Cell { cov: vec![-1.0; len], orig: vec![0.0; len * n] });
                for y in part.y0..part.y1 {
                    for x in part.x0..part.x1 {
                        let k = fp.at(x, y).clamp(0.0, 1.0);
                        if k <= 0.0 {
                            continue;
                        }
                        let i = ((y - cr.y0) * CELL + (x - cr.x0)) as usize;
                        let (Some(prev), Some(src)) = (cell.cov.get_mut(i), cell.orig.get_mut(i * n..i * n + n)) else { continue };
                        if *prev < 0.0 {
                            // First touch: the working pixel is still the original.
                            src.copy_from_slice(work.px(x, y));
                            *prev = 0.0;
                        }
                        // Dabs build up the stroke's coverage as a brush stroke's do (flow), up
                        // to full coverage; the tone is applied once, from the original.
                        let k = *prev + k * (1.0 - *prev);
                        if k <= *prev {
                            continue;
                        }
                        *prev = k;
                        let o = to_rgba(&fmt, src);
                        let t = toned([o[0], o[1], o[2]]);
                        let m = [o[0] + (t[0] - o[0]) * k, o[1] + (t[1] - o[1]) * k, o[2] + (t[2] - o[2]) * k];
                        from_rgba_into(&fmt, [m[0], m[1], m[2], o[3]], &mut enc);
                        let px = work.px_mut(x, y);
                        for c in 0..n {
                            if Some(c) != a {
                                px[c] = enc[c];
                            }
                        }
                    }
                }
            }
        }
    }
}

pub(super) fn tone_range(p: &Value, cmd: &str) -> Result<ToneRange> {
    match string(p, "range", "midtones") {
        "shadows" => Ok(ToneRange::Shadows),
        "midtones" => Ok(ToneRange::Midtones),
        "highlights" => Ok(ToneRange::Highlights),
        o => Err(bad(cmd, format!("unknown range `{o}` (shadows|midtones|highlights)"))),
    }
}
