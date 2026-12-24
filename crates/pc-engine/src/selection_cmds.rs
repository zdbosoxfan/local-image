//! Select menu and selection tools: Magic Wand, Color Range, Modify
//! (expand/contract/border/smooth/feather), Grow, Similar, Lasso.
//! Selections are grayscale coverage surfaces clipped to the canvas; an unfeathered lasso also keeps
//! the part of its polygon past the canvas edge.

use photocraft_algo::selection::{self as sel, SelectionMode};
use photocraft_doc::Document;
use photocraft_geom::Rect;
use serde_json::{Value, json};

use crate::commands::CommandSpec;
use crate::linear_light::paint_color;
use crate::{EngineError, Result, Session};

fn has_doc(s: &Session) -> std::result::Result<(), String> {
    s.active().map(|_| ()).ok_or_else(|| "no document open".into())
}
fn has_selection(s: &Session) -> std::result::Result<(), String> {
    s.active().filter(|d| d.doc.selection.is_some()).map(|_| ()).ok_or_else(|| "no selection".into())
}

fn f(p: &Value, k: &str, d: f32) -> f32 {
    p.get(k).and_then(Value::as_f64).map_or(d, |v| v as f32)
}
fn b(p: &Value, k: &str, d: bool) -> bool {
    p.get(k).and_then(Value::as_bool).unwrap_or(d)
}
fn mode(p: &Value) -> SelectionMode {
    SelectionMode::parse(p.get("mode").and_then(Value::as_str).unwrap_or("replace"))
}

/// RGBA pixels the tools sample: the composite, or the active layer.
fn sample_pixels(s: &Session, all_layers: bool) -> Result<(Rect, Vec<[f32; 4]>)> {
    let d = s.active().ok_or(EngineError::NoDocument)?;
    let area = d.doc.bounds();
    // Match the decoders' raster budget before either the layer or composite path allocates.
    let len = area.size().area();
    let max_bytes: u64 = if cfg!(target_pointer_width = "64") { 8 << 30 } else { 2 << 30 };
    if len > max_bytes / std::mem::size_of::<[f32; 4]>() as u64 {
        return Err(EngineError::Other("the canvas is too large to sample for a selection".into()));
    }
    let layer = d.active_layer.and_then(|id| d.doc.layer(id)).and_then(|l| l.surface());
    match (all_layers, layer) {
        (false, Some(surf)) => {
            let len = usize::try_from(len).map_err(|_| EngineError::Other("the canvas is too large to sample for a selection".into()))?;
            let mut px = crate::allocation::filled(len, [0.0f32; 4], "sampling pixels for a selection")?;
            surf.read_rgba_into(area, &mut px);
            Ok((area, px))
        }
        _ => Ok((area, photocraft_compose::render(&d.doc, area).px)),
    }
}

fn set_selection(s: &mut Session, label: &str, area: Rect, mask: Vec<f32>, m: SelectionMode) -> Result<Value> {
    let selected = s.edit(label, |doc, _| {
        doc.selection = sel::combine(doc.selection.as_ref(), &mask, area, m);
        Ok(doc.selection.is_some())
    })?;
    Ok(json!({ "selected": selected }))
}

fn current_mask(doc: &Document) -> (Rect, Vec<f32>) {
    let area = doc.bounds();
    (area, sel::mask_from_surface(doc.selection.as_ref(), area))
}

/// 8-bit RGBA of the active layer (or the composite with `all_layers`) over the canvas.
pub(crate) fn sample_rgba8(s: &Session, all_layers: bool) -> Result<(Rect, Vec<[u8; 4]>)> {
    let d = s.active().ok_or(EngineError::NoDocument)?;
    let area = d.doc.bounds();
    let layer = d.active_layer.and_then(|id| d.doc.layer(id)).and_then(|l| l.surface());
    match (all_layers, layer) {
        (false, Some(surf)) => Ok((area, sel::rgba8_image(surf, area))),
        _ => {
            let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            Ok((area, photocraft_compose::render(&d.doc, area).px.iter().map(|p| p.map(q)).collect()))
        }
    }
}

fn magic_wand(s: &mut Session, p: &Value) -> Result<Value> {
    let (x, y) = (f(p, "x", 0.0).floor() as i32, f(p, "y", 0.0).floor() as i32);
    let (area, img) = sample_rgba8(s, b(p, "sampleAllLayers", false))?;
    // local-image: Sample Size (1 = point, 3, 5, 11, 31, 51, 101).
    let sample = f(p, "sampleSize", 1.0).clamp(1.0, 101.0) as u32;
    let m = mode(p);
    // Subtract and Intersect grow the region from the seed through the selection only.
    let within = matches!(m, SelectionMode::Subtract | SelectionMode::Intersect)
        .then(|| s.active().and_then(|st| st.doc.selection.as_ref()).map(|cur| sel::mask_from_surface(Some(cur), area)))
        .flatten();
    let region = sel::wand_region_within(
        &img,
        area,
        (x, y),
        sample,
        f(p, "tolerance", 32.0),
        b(p, "contiguous", true),
        b(p, "antiAlias", true),
        within.as_deref(),
        sel::ColorDistance::LargestChannel,
    );
    drop(img);
    let selected = s.edit("Magic Wand", |doc, _| {
        doc.selection = sel::combine_region(doc.selection.as_ref(), region.as_ref(), m);
        Ok(doc.selection.is_some())
    })?;
    Ok(json!({ "selected": selected }))
}

/// A Color Range sample colour (see [`crate::commands::parse_color`]) as the document stores it;
/// its alpha is not used.
fn sample_color(s: &Session, c: &Value) -> Option<[f32; 3]> {
    crate::commands::parse_color(c).map(|c| paint_color(s, &Value::Null, c)).map(|[r, g, b, _]| [r, g, b])
}

/// Eyedropper samples from `key` (`[[x, y], …]` in document pixels): the colour under each point
/// and where it was picked (area-local, for Localized Color Clusters).
fn eyedropper_samples(p: &Value, key: &str, area: Rect, px: &[[f32; 4]], bad: &impl Fn(String) -> EngineError) -> Result<Vec<sel::RangeSample>> {
    let Some(pts) = p.get(key) else { return Ok(Vec::new()) };
    let pts = pts.as_array().ok_or_else(|| bad(format!("`{key}` must be [[x, y], …]")))?;
    let w = area.width() as usize;
    let mut out = Vec::with_capacity(pts.len().min(4096));
    for pt in pts {
        let xy = pt.as_array().and_then(|a| match a.as_slice() {
            [x, y] => Some((x.as_f64()?, y.as_f64()?)),
            _ => None,
        });
        let Some((x, y)) = xy.filter(|(x, y)| x.is_finite() && y.is_finite()) else {
            return Err(bad(format!("bad point {pt} in `{key}` (want [x, y])")));
        };
        let (xi, yi) = (x.floor() as i32, y.floor() as i32);
        let q = if area.contains(xi, yi) { px.get((yi - area.y0) as usize * w + (xi - area.x0) as usize) } else { None };
        let Some(&[r, g, b, _]) = q else {
            return Err(bad(format!("point [{x}, {y}] in `{key}` is outside the canvas")));
        };
        out.push(sel::RangeSample { color: [r, g, b], at: Some(((xi - area.x0) as f32, (yi - area.y0) as f32)) });
    }
    Ok(out)
}

fn color_range(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "select.colorRange";
    let bad = |msg: String| EngineError::BadParams { cmd: CMD.into(), msg };
    let preset = p.get("select").map_or(Some("sampledColors"), Value::as_str).ok_or_else(|| bad("`select` must be a string".into()))?;
    let invert = b(p, "invert", false);
    let fuzz = |d: f32| f(p, "fuzziness", d).max(0.0);
    let (area, mut mask) = match preset {
        "sampledColors" => {
            let (area, px) = sample_pixels(s, b(p, "sampleAllLayers", true))?;
            let w = area.width() as usize;
            // The dialog's eyedroppers: colours picked on the image, at their positions.
            let mut samples = eyedropper_samples(p, "points", area, &px, &bad)?;
            let minus = eyedropper_samples(p, "subtractPoints", area, &px, &bad)?;
            if let Some(cs) = p.get("colors") {
                let cs = cs.as_array().ok_or_else(|| bad("`colors` must be a list of colours".into()))?;
                for c in cs {
                    let color = sample_color(s, c).ok_or_else(|| bad(format!("bad colour in `colors`: {c}")))?;
                    samples.push(sel::RangeSample { color, at: None });
                }
            }
            if let Some(c) = p.get("color") {
                let color = sample_color(s, c).ok_or_else(|| bad(format!("bad `color`: {c}")))?;
                samples.push(sel::RangeSample { color, at: None });
            } else if samples.is_empty() {
                let [r, g, b, _] = paint_color(s, &Value::Null, s.tools.foreground);
                samples.push(sel::RangeSample { color: [r, g, b], at: None });
            }
            // Localized Color Clusters: Range is a percentage of the canvas's longer side.
            let localized = if b(p, "localized", false) {
                if !samples.iter().chain(&minus).any(|x| x.at.is_some()) {
                    return Err(bad("localized clusters need eyedropper `points`".into()));
                }
                Some(f(p, "range", 100.0).clamp(0.0, 100.0) / 100.0 * area.width().max(area.height()) as f32)
            } else {
                None
            };
            let mut mask = sel::color_range_samples(&px, w, &samples, fuzz(40.0), localized);
            // The minus eyedropper: colours matching a subtracted sample (same Fuzziness) drop out.
            if !minus.is_empty() {
                let cut = sel::color_range_samples(&px, w, &minus, fuzz(40.0), localized);
                for (m, c) in mask.iter_mut().zip(&cut) {
                    *m *= 1.0 - c;
                }
            }
            (area, mask)
        }
        "reds" | "yellows" | "greens" | "cyans" | "blues" | "magentas" => {
            let center = match preset {
                "reds" => 0.0,
                "yellows" => 60.0,
                "greens" => 120.0,
                "cyans" => 180.0,
                "blues" => 240.0,
                _ => 300.0,
            };
            let (area, px) = sample_pixels(s, b(p, "sampleAllLayers", true))?;
            (area, sel::hue_range(&px, center))
        }
        "highlights" | "midtones" | "shadows" => {
            // Range in levels (Highlights / Shadows: one value, Midtones: [low, high]); Fuzziness
            // is a percentage of the tonal scale.
            let level = |v: &Value| v.as_f64().filter(|x| (0.0..=255.0).contains(x)).map(|x| x as f32);
            let r = p.get("tonalRange");
            let (lo, hi) = match (preset, r) {
                ("shadows", None) => (0.0, 65.0),
                ("highlights", None) => (190.0, 255.0),
                (_, None) => (105.0, 150.0),
                ("shadows", Some(v)) => (0.0, level(v).ok_or_else(|| bad(format!("tonalRange: want a level 0..255 (got {v})")))?),
                ("highlights", Some(v)) => (level(v).ok_or_else(|| bad(format!("tonalRange: want a level 0..255 (got {v})")))?, 255.0),
                (_, Some(v)) => v
                    .as_array()
                    .and_then(|a| match a.as_slice() {
                        [l, h] => Some((level(l)?, level(h)?)),
                        _ => None,
                    })
                    .filter(|(l, h)| l <= h)
                    .ok_or_else(|| bad(format!("tonalRange: want [low, high] levels 0..255 (got {v})")))?,
            };
            let (area, px) = sample_pixels(s, b(p, "sampleAllLayers", true))?;
            (area, sel::tone_range(&px, lo, hi, fuzz(20.0).min(100.0) / 100.0 * 255.0))
        }
        "outOfGamut" => {
            // Pixels the current proof setup (View › Proof Setup) can't reproduce, as the gamut
            // warning shows them: judged on the composite, in the space the canvas shows it in.
            let d = s.active().ok_or(EngineError::NoDocument)?;
            let pv = s.color.proof(d.doc.id);
            let (m, _) = s.color.gamut_mask(&d.doc, &pv.setup, pv.gamut_threshold)?;
            (d.doc.bounds(), m.iter().map(|v| f32::from(*v) / 255.0).collect())
        }
        other => {
            return Err(bad(format!(
                "unknown select `{other}` (sampledColors, reds, yellows, greens, cyans, blues, magentas, highlights, midtones, shadows, outOfGamut)"
            )));
        }
    };
    if invert {
        for v in &mut mask {
            *v = 1.0 - *v;
        }
    }
    set_selection(s, "Color Range", area, mask, mode(p))
}

/// Largest canvas Modify works on: it holds the whole canvas as f32 masks, several at once.
const MAX_MODIFY_PIXELS: u64 = 1 << 30;

fn modify(s: &mut Session, p: &Value, op: &str) -> Result<Value> {
    // The dialogs' ranges (Photoshop's limits); anything else is refused, never clamped silently.
    let (min, max): (f32, f32) = match op {
        "border" => (1.0, 200.0),
        "feather" => (0.1, 1000.0),
        _ => (1.0, 500.0),
    };
    let r = f(p, "radius", 1.0);
    // Below the dialog's minimum (a negative or zero radius) or above its maximum is refused: a
    // clamp to 0 left the selection alone (Expand, Contract) or cleared it (Border) while
    // reporting success.
    if !(min..=max).contains(&r) {
        return Err(EngineError::BadParams { cmd: format!("select.modify.{op}"), msg: format!("radius must be a number in {min}..{max}") });
    }
    let doc = &s.active().ok_or(EngineError::NoDocument)?.doc;
    let area = doc.bounds();
    if area.size().area() > MAX_MODIFY_PIXELS {
        return Err(EngineError::BadParams { cmd: format!("select.modify.{op}"), msg: "the selection is too large to modify".into() });
    }
    let (_, m) = current_mask(doc);
    let (w, h) = (area.width() as usize, area.height() as usize);
    let out = match op {
        "expand" => sel::expand(&m, w, h, r),
        "contract" => sel::contract(&m, w, h, r),
        "border" => sel::border(&m, w, h, r),
        "smooth" => sel::smooth(&m, w, h, r),
        _ => sel::feather(&m, w, h, r),
    };
    let label = match op {
        "expand" => "Expand Selection",
        "contract" => "Contract Selection",
        "border" => "Border Selection",
        "smooth" => "Smooth Selection",
        _ => "Feather Selection",
    };
    set_selection(s, label, area, out, SelectionMode::Replace)
}

/// Grow (contiguous) / Similar (anywhere): pixels whose colour lies within the tolerance of a
/// selected pixel's colour.
fn grow_similar(s: &mut Session, p: &Value, contiguous: bool) -> Result<Value> {
    let tol = f(p, "tolerance", 32.0) / 255.0;
    let (area, px) = sample_pixels(s, b(p, "sampleAllLayers", false))?;
    let (_, m) = current_mask(&s.active().ok_or(EngineError::NoDocument)?.doc);
    let matcher = sel::ColorMatcher::new(px.iter().zip(&m).filter(|(_, v)| **v >= 0.5).map(|(q, _)| *q), tol);
    if matcher.is_empty() {
        return Err(EngineError::Other("selection is empty".into()));
    }
    let (w, h) = (area.width() as usize, area.height() as usize);
    let mut out: Vec<f32> = m.iter().map(|v| if *v >= 0.5 { 1.0 } else { 0.0 }).collect();
    if contiguous {
        // Start from the selection's edge: a selected pixel surrounded by selected pixels has
        // nothing to grow into.
        let mut stack: Vec<usize> = (0..out.len())
            .filter(|&i| {
                let (x, y) = (i % w, i / w);
                out[i] > 0.0
                    && ((x > 0 && out[i - 1] == 0.0) || (x + 1 < w && out[i + 1] == 0.0) || (y > 0 && out[i - w] == 0.0) || (y + 1 < h && out[i + w] == 0.0))
            })
            .collect();
        while let Some(i) = stack.pop() {
            let (x, y) = (i % w, i / w);
            let n = [(x > 0).then(|| i - 1), (x + 1 < w).then(|| i + 1), (y > 0).then(|| i - w), (y + 1 < h).then(|| i + w)];
            for j in n.into_iter().flatten() {
                if out[j] == 0.0 && matcher.matches(px[j]) {
                    out[j] = 1.0;
                    stack.push(j);
                }
            }
        }
    } else {
        use rayon::prelude::*;
        out.par_iter_mut().zip(px.par_iter()).for_each(|(o, q)| {
            if *o == 0.0 && matcher.matches(*q) {
                *o = 1.0;
            }
        });
    }
    set_selection(s, if contiguous { "Grow" } else { "Similar" }, area, out, SelectionMode::Replace)
}

fn lasso(s: &mut Session, p: &Value) -> Result<Value> {
    let pts: Vec<(f32, f32)> = p
        .get("points")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|q| Some((q.get(0)?.as_f64()? as f32, q.get(1)?.as_f64()? as f32))).collect())
        .unwrap_or_default();
    if pts.len() < 3 {
        return Err(EngineError::BadParams { cmd: "select.lasso".into(), msg: "needs at least 3 points".into() });
    }
    polygon_selection(s, "select.lasso", "Lasso", &pts, p)
}

/// Selects the polygon `pts` with the lasso tools' `mode`, `antiAlias` and `feather` params, as
/// one history step called `label`.
pub(crate) fn polygon_selection(s: &mut Session, cmd: &str, label: &str, pts: &[(f32, f32)], p: &Value) -> Result<Value> {
    let feather = f(p, "feather", 0.0);
    // Select › Modify › Feather's range.
    if !(0.0..=1000.0).contains(&feather) {
        return Err(EngineError::BadParams { cmd: cmd.into(), msg: "feather must be a number in 0..1000".into() });
    }
    let canvas = s.active().ok_or(EngineError::NoDocument)?.doc.bounds();
    let anti_alias = b(p, "antiAlias", true);
    if feather > 0.0 {
        check_edge_samples(cmd, pts, canvas, anti_alias)?;
        let mask = sel::feather(&sel::polygon(pts, canvas, anti_alias), canvas.width() as usize, canvas.height() as usize, feather);
        return set_selection(s, label, canvas, mask, mode(p));
    }
    check_edge_samples(cmd, pts, lasso_area(pts, canvas), anti_alias)?;
    let (band, mask) = lasso_mask(pts, canvas, anti_alias);
    let m = mode(p);
    let selected = s.edit(label, |doc, _| {
        doc.selection = sel::combine_band(doc.selection.as_ref(), &mask, band, m);
        Ok(doc.selection.is_some())
    })?;
    Ok(json!({ "selected": selected }))
}

/// Refuses a polygon whose rasterization over `area` would visit more than
/// [`sel::MAX_EDGE_SAMPLES`] edge samples.
fn check_edge_samples(cmd: &str, pts: &[(f32, f32)], area: Rect, anti_alias: bool) -> Result<()> {
    if sel::polygon_edge_samples(pts, area, anti_alias) > sel::MAX_EDGE_SAMPLES {
        let msg = "the outline has too many edges over too many rows to rasterize; simplify it".into();
        return Err(EngineError::BadParams { cmd: cmd.into(), msg });
    }
    Ok(())
}

/// The coverage of the polygon `pts` over the rows it spans, within [`lasso_area`].
fn lasso_mask(pts: &[(f32, f32)], canvas: Rect, anti_alias: bool) -> (Rect, Vec<f32>) {
    let band = polygon_rows(pts, lasso_area(pts, canvas));
    let mut mask = sel::polygon(pts, band, anti_alias);
    // The rasteriser works relative to its area's left and top edges, so over an area starting
    // past the canvas an anti-aliased edge pixel can land one level off. The canvas part keeps
    // the coverage it has over the canvas alone.
    if band.x0 < canvas.x0 || band.y0 < canvas.y0 {
        let inner = polygon_rows(pts, canvas);
        if !inner.is_empty() {
            let (w, iw) = (band.width() as usize, inner.width() as usize);
            let (dx, dy) = ((inner.x0 - band.x0) as usize, (inner.y0 - band.y0) as usize);
            for (r, row) in sel::polygon(pts, inner, anti_alias).chunks_exact(iw).enumerate() {
                let at = (dy + r) * w + dx;
                mask[at..at + iw].copy_from_slice(row);
            }
        }
    }
    (band, mask)
}

/// How far past each canvas edge a lasso selection reaches, at least: the pasteboard around a small
/// canvas at 100 % zoom.
const LASSO_REACH_MIN: i32 = 1024;
/// How far past each canvas edge a lasso selection reaches, at most, so a polygon far off the
/// canvas keeps its mask bounded.
const LASSO_REACH_MAX: i32 = 8192;

/// The area a lasso polygon `pts` is rasterised over: `canvas` widened to the polygon's points, up
/// to the canvas's own width and height past each edge (within
/// [`LASSO_REACH_MIN`]..=[`LASSO_REACH_MAX`]). A polygon inside the canvas gets the canvas itself.
fn lasso_area(pts: &[(f32, f32)], canvas: Rect) -> Rect {
    let reach = |side: u32| i32::try_from(side).unwrap_or(i32::MAX).clamp(LASSO_REACH_MIN, LASSO_REACH_MAX);
    let (rx, ry) = (reach(canvas.width()), reach(canvas.height()));
    let limit = Rect::new(canvas.x0.saturating_sub(rx), canvas.y0.saturating_sub(ry), canvas.x1.saturating_add(rx), canvas.y1.saturating_add(ry));
    let finite = pts.iter().filter(|q| q.0.is_finite() && q.1.is_finite());
    let (lo, hi) = finite.fold(((f32::INFINITY, f32::INFINITY), (f32::NEG_INFINITY, f32::NEG_INFINITY)), |(lo, hi), &(x, y)| {
        ((lo.0.min(x), lo.1.min(y)), (hi.0.max(x), hi.1.max(y)))
    });
    if lo.0 > hi.0 {
        return canvas;
    }
    // Clamped before the cast, so a point far past the limit can't wrap.
    let clamp = |v: f32, a: i32, b: i32| v.clamp(a as f32, b as f32) as i32;
    let x = |v: f32| clamp(v, limit.x0, limit.x1);
    let y = |v: f32| clamp(v, limit.y0, limit.y1);
    canvas.union(&Rect::new(x(lo.0.floor()), y(lo.1.floor()), x(hi.0.ceil()), y(hi.1.ceil())))
}

/// The full-width rows of `area` that the points `pts` span (empty when none are finite). Whole
/// rows keep the coverage [`sel::polygon`] gives over all of `area`.
fn polygon_rows(pts: &[(f32, f32)], area: Rect) -> Rect {
    let ys = pts.iter().map(|p| p.1).filter(|y| y.is_finite());
    let (lo, hi) = ys.fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), y| (lo.min(y), hi.max(y)));
    if lo > hi {
        return Rect::EMPTY;
    }
    let clamp = |v: f32| v.clamp(area.y0 as f32, area.y1 as f32) as i32;
    let (y0, y1) = (clamp(lo.floor()), clamp(hi.ceil() + 1.0));
    if y0 >= y1 { Rect::EMPTY } else { Rect::new(area.x0, y0, area.x1, y1) }
}

macro_rules! spec {
    ($id:literal, $label:literal, [$($m:literal),*], $params:literal, $en:expr, $run:expr) => {
        CommandSpec { id: $id, label: $label, menu: &[$($m),*], shortcut: None, params: $params, enabled: $en, run: $run, journal: true }
    };
}

/// Selection command specs.
pub fn specs() -> Vec<CommandSpec> {
    vec![
        spec!(
            "select.magicWand",
            "Magic Wand",
            [],
            r##"{"x":px,"y":px,"tolerance":0..255=32,"sampleSize":1..101=1 (px square averaged for the target colour),"contiguous":bool=true,"antiAlias":bool=true,"sampleAllLayers":bool=false,"mode":"replace|add|subtract|intersect"="replace"}"##,
            has_doc,
            magic_wand
        ),
        spec!(
            "select.colorRange",
            "Color Range…",
            ["Select"],
            r##"{"select":"sampledColors|reds|yellows|greens|cyans|blues|magentas|highlights|midtones|shadows|outOfGamut"="sampledColors","color":"#rrggbb"=foreground,"colors":["#rrggbb",…]?,"points":[[x,y],…]? (eyedropper samples),"subtractPoints":[[x,y],…]? (minus eyedropper),"fuzziness":0..200=40 (tones: 0..100 %=20),"localized":bool=false,"range":0..100=100 (% of the longer side),"tonalRange":level|[lo,hi] (shadows 65, highlights 190, midtones [105,150]),"invert":bool=false,"sampleAllLayers":bool=true,"mode":"replace|add|subtract|intersect"="replace"}"##,
            has_doc,
            color_range
        ),
        spec!("select.modify.border", "Border…", ["Select", "Modify"], r##"{"radius":1..200=1}"##, has_selection, |s, p| modify(s, p, "border")),
        spec!("select.modify.smooth", "Smooth…", ["Select", "Modify"], r##"{"radius":1..500=1}"##, has_selection, |s, p| modify(s, p, "smooth")),
        spec!("select.modify.expand", "Expand…", ["Select", "Modify"], r##"{"radius":1..500=1}"##, has_selection, |s, p| modify(s, p, "expand")),
        spec!("select.modify.contract", "Contract…", ["Select", "Modify"], r##"{"radius":1..500=1}"##, has_selection, |s, p| modify(s, p, "contract")),
        spec!("select.modify.feather", "Feather…", ["Select", "Modify"], r##"{"radius":0.1..1000=1}"##, has_selection, |s, p| modify(s, p, "feather")),
        spec!("select.grow", "Grow", ["Select"], r##"{"tolerance":0..255=32,"sampleAllLayers":bool=false}"##, has_selection, |s, p| grow_similar(s, p, true)),
        spec!("select.similar", "Similar", ["Select"], r##"{"tolerance":0..255=32,"sampleAllLayers":bool=false}"##, has_selection, |s, p| grow_similar(
            s, p, false
        )),
        spec!(
            "select.lasso",
            "Lasso",
            [],
            r##"{"points":[[x,y],…],"mode":"replace|add|subtract|intersect"="replace","antiAlias":bool=true,"feather":px=0}"##,
            has_doc,
            lasso
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session() -> Session {
        let mut s = Session::new();
        s.execute("file.new", json!({"width": 40, "height": 30})).unwrap();
        s.edit("paint", |doc, _| {
            let bg = doc.layers[0].surface_mut().unwrap();
            bg.fill_rect(Rect::new(5, 5, 15, 15), &[1.0, 0.0, 0.0, 1.0]);
            bg.fill_rect(Rect::new(25, 5, 35, 15), &[1.0, 0.0, 0.0, 1.0]);
            Ok(())
        })
        .unwrap();
        s
    }

    fn coverage(s: &Session, x: i32, y: i32) -> f32 {
        s.active().unwrap().doc.selection.as_ref().map_or(0.0, |m| m.sample_channel(x, y, 0))
    }

    #[test]
    fn selection_sampling_refuses_oversized_canvases_before_reading_pixels() {
        let mut s = Session::new();
        s.add_document(
            photocraft_doc::Document::new(
                "large",
                photocraft_geom::Size::new(300_000, 300_000),
                photocraft_color::ColorMode::Rgb,
                photocraft_color::SampleType::U8,
            ),
            None,
        );
        for all_layers in [false, true] {
            assert!(sample_pixels(&s, all_layers).unwrap_err().to_string().contains("too large to sample"));
        }
        assert!(!s.active().unwrap().history.can_undo());
    }

    #[test]
    fn selection_sampling_allocation_failure_keeps_the_selection() {
        let mut s = session();
        s.execute("select.rect", json!({"x": 5, "y": 5, "width": 4, "height": 4})).unwrap();
        let before = s.active().unwrap().doc.clone();
        let entries = s.active().unwrap().history.entries();
        crate::allocation::fail_next_for_test();
        let result = s.execute("select.similar", json!({"sampleAllLayers": false}));
        let _ = crate::allocation::capacity::<u8>(0, "reset failpoint");
        assert!(result.unwrap_err().to_string().contains("not enough memory"));
        assert_eq!(*s.active().unwrap().doc, *before);
        assert_eq!(s.active().unwrap().history.entries(), entries);
    }

    #[test]
    fn modify_rejects_oversized_canvases_before_reading_the_mask() {
        let mut s = Session::new();
        let mut doc = photocraft_doc::Document::new(
            "large",
            photocraft_geom::Size::new(300_000, 300_000),
            photocraft_color::ColorMode::Rgb,
            photocraft_color::SampleType::U8,
        );
        let mut selection = photocraft_raster::Surface::new(photocraft_color::PixelFormat::GRAY8);
        selection.write_pixel(0, 0, &[1.0]);
        doc.selection = Some(selection);
        s.add_document(doc, None);
        let before = s.active().unwrap().doc.clone();
        for op in ["expand", "contract", "border", "smooth", "feather"] {
            let error = s.execute(&format!("select.modify.{op}"), json!({"radius": 1})).unwrap_err();
            assert!(error.to_string().contains("too large to modify"), "{error}");
            assert_eq!(*s.active().unwrap().doc, *before);
            assert!(!s.active().unwrap().history.can_undo());
        }
    }

    #[test]
    fn magic_wand_contiguous_and_modes() {
        let mut s = session();
        s.execute("select.magicWand", json!({"x": 7, "y": 7, "antiAlias": false})).unwrap();
        assert_eq!(coverage(&s, 10, 10), 1.0);
        assert_eq!(coverage(&s, 30, 10), 0.0);
        s.execute("select.magicWand", json!({"x": 30, "y": 7, "mode": "add", "antiAlias": false})).unwrap();
        assert_eq!(coverage(&s, 30, 10), 1.0);
        s.execute("select.magicWand", json!({"x": 7, "y": 7, "mode": "subtract", "antiAlias": false})).unwrap();
        assert_eq!(coverage(&s, 10, 10), 0.0);
        s.execute("select.magicWand", json!({"x": 7, "y": 7, "contiguous": false, "antiAlias": false})).unwrap();
        assert_eq!(coverage(&s, 30, 10), 1.0);
    }

    #[test]
    fn magic_wand_subtract_and_intersect_grow_only_through_the_selection() {
        // The background around both squares is one contiguous region that overlaps the rectangle;
        // a seed at (37, 2) lies outside it.
        let select_left = |s: &mut Session| s.execute("select.rect", json!({"x": 0, "y": 0, "width": 20, "height": 20})).unwrap();
        let mut s = session();
        select_left(&mut s);
        s.execute("select.magicWand", json!({"x": 37, "y": 2, "mode": "subtract", "antiAlias": false})).unwrap();
        assert_eq!((coverage(&s, 2, 2), coverage(&s, 10, 10)), (1.0, 1.0), "a seed outside subtracts nothing");
        let mut s = session();
        select_left(&mut s);
        s.execute("select.magicWand", json!({"x": 37, "y": 2, "mode": "intersect", "antiAlias": false})).unwrap();
        assert!(s.active().unwrap().doc.selection.is_none(), "a seed outside intersects to nothing");
        // A seed inside still subtracts its region within the selection.
        let mut s = session();
        select_left(&mut s);
        s.execute("select.magicWand", json!({"x": 2, "y": 2, "mode": "subtract", "antiAlias": false})).unwrap();
        assert_eq!((coverage(&s, 2, 2), coverage(&s, 10, 10)), (0.0, 1.0));
    }

    #[test]
    fn color_range_selects_by_colour() {
        let mut s = session();
        s.execute("select.colorRange", json!({"color": "#ff0000", "fuzziness": 10})).unwrap();
        assert_eq!(coverage(&s, 10, 10), 1.0);
        assert_eq!(coverage(&s, 20, 20), 0.0);
    }

    /// Red squares (from `session`), a blue square, a black and a mid-grey strip on white.
    fn session_colours() -> Session {
        let mut s = session();
        s.edit("paint", |doc, _| {
            let bg = doc.layers[0].surface_mut().unwrap();
            bg.fill_rect(Rect::new(5, 20, 15, 28), &[0.0, 0.0, 1.0, 1.0]);
            bg.fill_rect(Rect::new(20, 20, 25, 28), &[0.0, 0.0, 0.0, 1.0]);
            bg.fill_rect(Rect::new(30, 20, 35, 28), &[0.5, 0.5, 0.5, 1.0]);
            Ok(())
        })
        .unwrap();
        s
    }

    #[test]
    fn color_range_several_samples_points_and_invert() {
        let mut s = session_colours();
        s.execute("select.colorRange", json!({"colors": ["#ff0000", "#0000ff"], "fuzziness": 10})).unwrap();
        assert_eq!((coverage(&s, 10, 10), coverage(&s, 30, 10), coverage(&s, 10, 24)), (1.0, 1.0, 1.0));
        assert_eq!(coverage(&s, 2, 2), 0.0);
        // Eyedropper point on the blue square; `invert` flips the result.
        s.execute("select.colorRange", json!({"points": [[7, 22]], "fuzziness": 10, "invert": true})).unwrap();
        assert_eq!((coverage(&s, 10, 24), coverage(&s, 10, 10), coverage(&s, 2, 2)), (0.0, 1.0, 1.0));
        // Localized clusters: picked on the left red square, a 25% range (10 px) leaves the right one.
        s.execute("select.colorRange", json!({"points": [[10, 10]], "fuzziness": 10, "localized": true, "range": 25})).unwrap();
        assert_eq!(coverage(&s, 10, 10), 1.0);
        assert!(coverage(&s, 13, 10) > 0.5);
        assert_eq!(coverage(&s, 30, 10), 0.0);
        // One undo step per call.
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(coverage(&s, 2, 2), 1.0);
    }

    #[test]
    fn color_range_presets() {
        let mut s = session_colours();
        s.execute("select.colorRange", json!({"select": "reds"})).unwrap();
        assert_eq!((coverage(&s, 10, 10), coverage(&s, 30, 10)), (1.0, 1.0));
        assert_eq!((coverage(&s, 10, 24), coverage(&s, 2, 2), coverage(&s, 32, 24)), (0.0, 0.0, 0.0));
        s.execute("select.colorRange", json!({"select": "blues"})).unwrap();
        assert_eq!((coverage(&s, 10, 24), coverage(&s, 10, 10)), (1.0, 0.0));
        s.execute("select.colorRange", json!({"select": "greens"})).unwrap();
        assert!(s.active().unwrap().doc.selection.is_none() || coverage(&s, 10, 10) == 0.0);
        // Tones: black is a shadow, white a highlight, 50% grey (128) a midtone.
        s.execute("select.colorRange", json!({"select": "shadows"})).unwrap();
        assert_eq!((coverage(&s, 22, 24), coverage(&s, 2, 2), coverage(&s, 32, 24)), (1.0, 0.0, 0.0));
        s.execute("select.colorRange", json!({"select": "highlights"})).unwrap();
        assert_eq!((coverage(&s, 22, 24), coverage(&s, 2, 2)), (0.0, 1.0));
        s.execute("select.colorRange", json!({"select": "midtones", "fuzziness": 0})).unwrap();
        assert_eq!((coverage(&s, 32, 24), coverage(&s, 2, 2), coverage(&s, 22, 24)), (1.0, 0.0, 0.0));
        // A wider shadow range takes the grey too.
        s.execute("select.colorRange", json!({"select": "shadows", "tonalRange": 140, "fuzziness": 0})).unwrap();
        assert_eq!(coverage(&s, 32, 24), 1.0);
        // Modes combine as for the other selection commands.
        s.execute("select.colorRange", json!({"select": "reds", "mode": "add"})).unwrap();
        assert_eq!((coverage(&s, 32, 24), coverage(&s, 10, 10)), (1.0, 1.0));
    }

    #[test]
    fn color_range_out_of_gamut_matches_the_gamut_warning() {
        let mut s = session();
        s.edit("paint", |doc, _| {
            // Saturated sRGB blue is outside the default CMYK proof; mid grey is inside.
            let bg = doc.layers[0].surface_mut().unwrap();
            bg.fill_rect(Rect::new(0, 20, 20, 30), &[0.0, 0.0, 1.0, 1.0]);
            bg.fill_rect(Rect::new(20, 20, 40, 30), &[0.5, 0.5, 0.5, 1.0]);
            Ok(())
        })
        .unwrap();
        s.execute("select.colorRange", json!({"select": "outOfGamut"})).unwrap();
        assert_eq!((coverage(&s, 5, 25), coverage(&s, 30, 25)), (1.0, 0.0));
        let warn = s.execute("view.gamutWarning", json!({"on": true})).unwrap();
        let sel = s.active().unwrap().doc.selection.clone().unwrap();
        let mut n = 0;
        for y in 0..30 {
            for x in 0..40 {
                n += usize::from(sel.sample_channel(x, y, 0) > 0.5);
            }
        }
        assert_eq!(warn["outOfGamut"].as_u64(), Some(n as u64));
    }

    #[test]
    fn color_range_rejects_bad_params() {
        let mut s = session_colours();
        for p in [
            json!({"select": "skin"}),
            json!({"select": 3}),
            json!({"points": [[100, 2]]}),
            json!({"points": [[1]]}),
            json!({"points": "here"}),
            json!({"colors": "#ff0000"}),
            json!({"localized": true}),
            json!({"select": "midtones", "tonalRange": [200, 100]}),
            json!({"select": "shadows", "tonalRange": 300}),
        ] {
            assert!(s.execute("select.colorRange", p.clone()).is_err(), "{p}");
        }
        assert!(s.active().unwrap().doc.selection.is_none());
    }

    #[test]
    fn color_range_rejects_malformed_colours() {
        let mut s = session_colours();
        for c in [json!("#zzzzzz"), json!("#ff"), json!("#+f+f+f"), json!("##ff0000"), json!(["red", 0, 0]), json!([1, 0]), json!(3)] {
            for p in [json!({"color": c}), json!({"colors": [c]})] {
                assert!(s.execute("select.colorRange", p.clone()).is_err(), "{p}");
            }
        }
        assert!(s.active().unwrap().doc.selection.is_none());
        s.execute("select.colorRange", json!({"color": "0000ff", "fuzziness": 10})).unwrap();
        assert_eq!(coverage(&s, 10, 24), 1.0);
    }

    #[test]
    fn modify_commands() {
        let mut s = session();
        s.execute("select.rect", json!({"x": 10, "y": 10, "width": 10, "height": 10})).unwrap();
        s.execute("select.modify.expand", json!({"radius": 2})).unwrap();
        assert_eq!(coverage(&s, 8, 15), 1.0);
        s.execute("select.modify.contract", json!({"radius": 4})).unwrap();
        assert_eq!(coverage(&s, 11, 15), 0.0);
        assert_eq!(coverage(&s, 15, 15), 1.0);
        s.execute("select.modify.border", json!({"radius": 2})).unwrap();
        assert_eq!(coverage(&s, 15, 15), 0.0);
        s.execute("select.rect", json!({"x": 10, "y": 10, "width": 10, "height": 10})).unwrap();
        s.execute("select.modify.feather", json!({"radius": 4})).unwrap();
        let e = coverage(&s, 10, 15);
        assert!(e > 0.2 && e < 0.8, "{e}");
        s.execute("select.modify.smooth", json!({"radius": 2})).unwrap();
        assert!(s.active().unwrap().doc.selection.is_some());
        assert!(!s.is_enabled("select.nothing"));
        // Out-of-range or non-finite radii are refused and leave the selection alone.
        for op in ["feather", "smooth", "expand", "contract", "border"] {
            for r in [json!(1e300), json!(5000), json!(f64::MAX)] {
                assert!(s.execute(&format!("select.modify.{op}"), json!({"radius": r})).is_err(), "{op} {r}");
            }
        }
        assert!(s.active().unwrap().doc.selection.is_some());
    }

    #[test]
    fn modify_refuses_radii_below_the_minimum() {
        let mut s = session();
        s.execute("select.rect", json!({"x": 10, "y": 10, "width": 10, "height": 10})).unwrap();
        // Below each dialog's minimum (1 px, Feather 0.1 px) is refused, not clamped to 0: a
        // negative Border radius cleared the selection and reported success.
        let below = [
            ("border", -5.0),
            ("border", 0.5),
            ("smooth", -5.0),
            ("smooth", 0.0),
            ("expand", -5.0),
            ("expand", 0.0),
            ("contract", -5.0),
            ("contract", 0.9),
            ("feather", -5.0),
            ("feather", 0.0),
            ("feather", 0.05),
        ];
        let before = current_mask(&s.active().unwrap().doc).1;
        for (op, r) in below {
            let err = s.execute(&format!("select.modify.{op}"), json!({"radius": r})).unwrap_err();
            assert!(matches!(err, EngineError::BadParams { .. }), "{op} {r}: {err}");
            assert!(current_mask(&s.active().unwrap().doc).1 == before, "{op} {r}: the selection changed");
        }
        // The minimum itself is still accepted.
        s.execute("select.modify.feather", json!({"radius": 0.1})).unwrap();
        s.execute("select.modify.expand", json!({"radius": 1})).unwrap();
        assert_eq!(coverage(&s, 9, 15), 1.0);
    }

    #[test]
    fn geometry_params_that_would_wrap_are_rejected() {
        let mut s = session();
        // 2^32 + 50 wrapped to `x = 50` and 3e9 to a negative coordinate through `as i32`;
        // both are bad-params errors now, whatever the front door (UI, CLI, control, MCP).
        for x in [4_294_967_346_i64, 3_000_000_000_i64] {
            let err = s.execute("select.rect", json!({"x": x, "y": 0, "width": 10, "height": 10})).unwrap_err();
            assert!(err.to_string().contains("32-bit"), "{err}");
        }
        let err = s.execute("document.pixel", json!({"x": 4_294_967_346_i64, "y": 0})).unwrap_err();
        assert!(err.to_string().contains("32 bits"), "{err}");
        // In-range coordinates, including negative and past-canvas ones, are unaffected.
        s.execute("select.rect", json!({"x": -100, "y": -100, "width": 500, "height": 500})).unwrap();
        s.execute("document.pixel", json!({"x": 0, "y": 0})).unwrap();
    }

    #[test]
    fn grow_and_similar() {
        let mut s = session();
        s.execute("select.rect", json!({"x": 6, "y": 6, "width": 2, "height": 2})).unwrap();
        s.execute("select.grow", json!({"tolerance": 5})).unwrap();
        assert_eq!(coverage(&s, 14, 14), 1.0);
        assert_eq!(coverage(&s, 30, 10), 0.0);
        s.execute("select.similar", json!({"tolerance": 5})).unwrap();
        assert_eq!(coverage(&s, 30, 10), 1.0);
        assert_eq!(coverage(&s, 20, 20), 0.0);
    }

    /// With a red and a blue patch selected, Similar takes the rest of the red and the blue but
    /// not the black or purple that lie between them in colour.
    #[test]
    fn similar_leaves_out_colours_between_the_selected_ones() {
        let mut s = Session::new();
        s.execute("file.new", json!({"width": 40, "height": 30})).unwrap();
        s.edit("paint", |doc, _| {
            let bg = doc.layers[0].surface_mut().unwrap();
            bg.fill_rect(Rect::new(5, 5, 15, 15), &[1.0, 0.0, 0.0, 1.0]);
            bg.fill_rect(Rect::new(25, 5, 35, 15), &[0.0, 0.0, 1.0, 1.0]);
            bg.fill_rect(Rect::new(5, 18, 15, 28), &[0.0, 0.0, 0.0, 1.0]);
            bg.fill_rect(Rect::new(25, 18, 35, 28), &[0.5, 0.0, 0.5, 1.0]);
            Ok(())
        })
        .unwrap();
        s.execute("select.rect", json!({"x": 6, "y": 6, "width": 2, "height": 2})).unwrap();
        s.execute("select.rect", json!({"x": 26, "y": 6, "width": 2, "height": 2, "mode": "add"})).unwrap();
        s.execute("select.similar", json!({"tolerance": 5})).unwrap();
        assert_eq!((coverage(&s, 10, 10), coverage(&s, 30, 10)), (1.0, 1.0), "the red and the blue");
        assert_eq!((coverage(&s, 10, 22), coverage(&s, 30, 22)), (0.0, 0.0), "the black and the purple");
    }

    #[test]
    fn lasso_polygon() {
        let mut s = session();
        s.execute("select.lasso", json!({"points": [[0, 0], [20, 0], [0, 20]]})).unwrap();
        assert_eq!(coverage(&s, 2, 2), 1.0);
        assert_eq!(coverage(&s, 18, 18), 0.0);
        assert!(s.execute("select.lasso", json!({"points": [[0, 0], [1, 1]]})).is_err());
        s.execute("select.lasso", json!({"points": [[0, 0], [20, 0], [0, 20]], "mode": "subtract"})).unwrap();
        assert!(s.active().unwrap().doc.selection.is_none());
        s.execute("edit.undo", json!({})).unwrap();
        assert_eq!(coverage(&s, 2, 2), 1.0);
    }

    fn blank(width: u32, height: u32) -> Session {
        let mut s = Session::new();
        s.execute("file.new", json!({"width": width, "height": height})).unwrap();
        s
    }

    fn selection(s: &Session) -> photocraft_raster::Surface {
        s.active().unwrap().doc.selection.clone().expect("a selection")
    }

    #[test]
    fn a_polygon_with_points_on_the_pasteboard_keeps_its_part_outside_the_canvas() {
        let mut s = blank(400, 300);
        s.execute("select.lasso", json!({"points": [[200, 200], [-150, 200], [200, -150]]})).unwrap();
        let b = selection(&s).content_bounds();
        assert!(b.x0 <= -150 && b.y0 <= -150, "reaches left of and above the canvas: {b:?}");
        assert!(b.x1 >= 200 && b.y1 >= 200, "{b:?}");

        // The first point may be on the pasteboard too.
        let mut s = blank(400, 400);
        s.execute("select.lasso", json!({"points": [[-150, -150], [300, 100], [200, 300]]})).unwrap();
        let b = selection(&s).content_bounds();
        assert!(b.x0 <= -150 && b.y0 <= -150 && b.x1 >= 300 && b.y1 >= 300, "{b:?}");
    }

    /// Moved back over the canvas, the part that was outside comes in: the selection equals the
    /// same triangle drawn there.
    #[test]
    fn moving_the_selection_onto_the_canvas_brings_the_outside_part_in() {
        let mut s = blank(500, 450);
        s.execute("select.lasso", json!({"points": [[200, 200], [-150, 200], [200, -150]]})).unwrap();
        s.execute("select.transformSelection", json!({"dx": 200, "dy": 200})).unwrap();
        let moved = selection(&s);

        let mut s = blank(500, 450);
        s.execute("select.lasso", json!({"points": [[400, 400], [50, 400], [400, 50]]})).unwrap();
        let there = selection(&s);
        let b = there.content_bounds();
        assert!(b.x0 >= 0 && b.y0 >= 0, "the whole triangle is on the canvas: {b:?}");
        assert_eq!(moved.content_bounds(), b);
        // Up to one 8-bit level on anti-aliased edges: the two are rasterised from different
        // origins, so their float edge coverage rounds apart now and then.
        let (a, e) = (moved.read_region(b), there.read_region(b));
        let worst = a.iter().zip(&e).map(|(a, e)| (a - e).abs()).fold(0.0f32, f32::max);
        assert!(worst <= 1.0 / 255.0 + 1e-6, "worst difference {worst}");
    }

    #[test]
    fn a_polygon_inside_the_canvas_covers_what_the_rasteriser_gives_over_the_canvas() {
        let pts = [(20.25f32, 30.5f32), (350.75, 60.0), (180.5, 270.25)];
        let canvas = Rect::new(0, 0, 400, 300);
        let mut s = blank(400, 300);
        s.execute("select.lasso", json!({"points": pts.map(|(x, y)| [x, y])})).unwrap();
        let expected = sel::polygon(&pts, canvas, true);
        let got = selection(&s).read_region(canvas);
        assert_eq!(got.len(), expected.len());
        for (i, (g, e)) in got.iter().zip(&expected).enumerate() {
            assert!((g - e).abs() <= 0.5 / 255.0 + 1e-6, "pixel {i}: {g} vs {e}");
        }
    }

    /// Past the left or top edge, the part of the selection on the canvas is exactly the one a
    /// canvas-only rasterisation gives.
    #[test]
    fn past_the_left_and_top_edges_the_canvas_part_is_unchanged() {
        let canvas = Rect::new(0, 0, 400, 300);
        for pts in [
            [(250.3f32, 220.7f32), (-140.6, 180.2), (190.9, -130.4)],
            [(-60.35, 40.15), (330.65, 90.45), (120.25, 280.85)],
            [(30.45, -70.55), (370.15, 140.35), (10.75, 260.65)],
        ] {
            let mut s = blank(400, 300);
            s.execute("select.lasso", json!({"points": pts.map(|(x, y)| [x, y])})).unwrap();
            let got = selection(&s);
            assert!(!canvas.contains_rect(&got.content_bounds()), "{pts:?} reaches past the canvas");
            let alone = sel::combine(None, &sel::polygon(&pts, canvas, true), canvas, SelectionMode::Replace).expect("a selection");
            assert!(got.read_region(canvas) == alone.read_region(canvas), "{pts:?}: the canvas part changed");
        }
    }

    /// Delete paints the background colour into the same canvas pixels of the Background as with
    /// the selection cut at the canvas edge.
    #[test]
    fn delete_changes_the_canvas_as_the_clipped_selection_does() {
        let run = |clip: bool| {
            let mut s = blank(300, 200);
            s.tools.background = [0.0, 0.0, 0.0, 1.0];
            s.execute("select.lasso", json!({"points": [[150, 150], [-200, 150], [150, -200]]})).unwrap();
            if clip {
                s.execute("select.rect", json!({"x": 0, "y": 0, "width": 300, "height": 200, "mode": "intersect"})).unwrap();
                let b = selection(&s).content_bounds();
                assert!(b.x0 >= 0 && b.y0 >= 0, "the clipped selection stays on the canvas: {b:?}");
            }
            let before = photocraft_compose::flatten(&s.active().unwrap().doc).px;
            s.execute("edit.clear", json!({})).unwrap();
            let after = photocraft_compose::flatten(&s.active().unwrap().doc).px;
            assert_ne!(before, after, "Delete changed the canvas");
            after
        };
        assert_eq!(run(false), run(true));
    }

    #[test]
    fn a_huge_polygon_far_past_the_canvas_stays_bounded() {
        let mut s = blank(200, 100);
        s.execute("select.lasso", json!({"points": [[-1.0e9, -1.0e9], [1.0e9, -1.0e9], [1.0e9, 1.0e9], [-1.0e9, 1.0e9]]})).unwrap();
        let b = selection(&s).content_bounds();
        assert!(b.x0 < 0 && b.y0 < 0 && b.x1 > 200 && b.y1 > 100, "past every edge: {b:?}");
        let limit = Rect::new(0, 0, 200, 100).inflate(LASSO_REACH_MAX);
        assert!(limit.contains_rect(&b), "{b:?} inside {limit:?}");
    }

    /// An outline whose rows x edges work passes the limit is refused before anything is rasterized.
    #[test]
    fn lasso_refuses_too_many_edge_samples() {
        let mut s = blank(64, 1000);
        let zigzag: Vec<[u32; 2]> = (0..80_000).map(|i| if i % 2 == 0 { [1, 0] } else { [2, 999] }).collect();
        let e = s.execute("select.lasso", json!({"points": zigzag})).unwrap_err().to_string();
        assert!(e.contains("too many edges"), "{e}");
        assert!(s.active().unwrap().doc.selection.is_none());
        assert!(s.execute("select.lasso", json!({"points": [[0, 0], [20, 0], [0, 20]]})).is_ok());
    }
}
