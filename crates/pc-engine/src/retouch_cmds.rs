//! Retouching tools as commands: Clone Stamp, Healing Brush, Spot Healing Brush, Patch,
//! Content-Aware Move, Dodge, Burn, Sponge, Blur, Sharpen, Smudge and History Brush.
//!
//! Every command takes a Photoshop-style brush (`points`, `size`, `hardness`, `opacity`, `flow`,
//! `spacing`, `layer`), respects the active selection as a mask and the layer's transparency lock, and
//! works at any depth (8/16/32f) and colour model. Like the Brush, each paints the targeted surface:
//! the layer's pixels, its mask (`"target":"mask"`), an alpha channel or the Quick Mask (`"target"`,
//! filled in from the Channels panel when absent). The pixel algorithms live in `photocraft-algo`
//! (`poisson`, `inpaint`, `retouch`) and the dab machinery in `photocraft-paint::retouch`; this module
//! only parses parameters and wires them together.

use photocraft_algo::inpaint::{self, CompleteParams};
use photocraft_algo::poisson;
use photocraft_algo::retouch::{PROTECT_DETAIL_SIGMA, ToneRange, dodge_burn, local_blur, local_sharpen, luma, sponge, sponge_rgb, tone_curve};
use photocraft_color::{BlendMode, ColorMode, PixelFormat, SampleType};
use photocraft_doc::{Document, LayerContent, LayerId};
use photocraft_geom::Rect;
use photocraft_paint::retouch::{Footprint, Region, Smudge, alpha_index, apply_coverage, apply_dab_stroke, mix_premultiplied, restore_coverage};
use photocraft_paint::{BrushSettings, Stroke, StrokePoint};
use photocraft_raster::{Surface, from_rgba_into, to_rgba};
use serde_json::{Value, json};

use crate::color_cmds::document_profile;
use crate::commands::{CommandSpec, blend_from_str};
use crate::display_color::is_linear_rgb;
use crate::{EngineError, Result, Session};

mod clone_sampling;
mod content_aware_move;
mod patch;
pub use patch::preview as patch_preview;
mod clone;
mod dab;
mod heal;
mod sampling;
#[cfg(test)]
use clone::clone_sample;
use clone::{clamp_samples, clone_stamp};
use dab::{color_dab, per_dab, tone_range, tone_stroke};
use heal::{heal_region, healing_brush, history_brush, spot_healing};
use sampling::{AllLayers, sample, sample_all_layers, sample_layers};
pub(crate) use sampling::{SampleLayers, composite_region};

fn bad(cmd: &str, msg: impl Into<String>) -> EngineError {
    EngineError::BadParams { cmd: cmd.into(), msg: msg.into() }
}

/// A pixel layer, a layer with a mask, or a targeted alpha channel / Quick Mask (as the Brush).
fn has_pixel_layer(s: &Session) -> std::result::Result<(), String> {
    if crate::channel_cmds::edits_channel(s) {
        return Ok(());
    }
    let d = s.active().ok_or("no document open")?;
    let l = d.active_layer.and_then(|id| d.doc.layer(id)).ok_or("no active layer")?;
    if matches!(l.content, LayerContent::Raster(_)) || l.mask.is_some() {
        Ok(())
    } else {
        Err(format!("active layer is a {} layer, not a pixel layer", l.content.kind_name()))
    }
}

/// The stroke paints layer pixels (not a mask or channel), so other layers can be sampled.
fn targets_pixels(p: &Value) -> bool {
    crate::channel_cmds::target_of(p) == crate::channel_cmds::Target::Pixels
}

fn num(p: &Value, k: &str, d: f32) -> f32 {
    p.get(k).and_then(Value::as_f64).map_or(d, |v| v as f32)
}
fn flag(p: &Value, k: &str, d: bool) -> bool {
    p.get(k).and_then(Value::as_bool).unwrap_or(d)
}
fn string<'a>(p: &'a Value, k: &str, d: &'a str) -> &'a str {
    p.get(k).and_then(Value::as_str).unwrap_or(d)
}
fn point(p: &Value, k: &str) -> Option<(f64, f64)> {
    let a = p.get(k)?.as_array()?;
    Some((a.first()?.as_f64()?, a.get(1)?.as_f64()?))
}

/// Parse the shared brush params into a stroke on a layer (`None` when an alpha channel or the
/// Quick Mask is targeted).
/// A single stroke's accumulated coverage must stay at or under this many pixels (8192², so a
/// stroke corner to corner across a 24–36 MP canvas fits). Larger footprints return an error
/// instead of allocating.
const MAX_STROKE_PIXELS: u64 = 67_108_864;

/// Refuse a stroke whose footprint would not fit the coverage budget, from the points and brush
/// settings, before anything is allocated for it. The clone, healing, spot healing and history
/// brushes render a dense coverage (and read a source region) over the stroke's whole box, so a
/// thin stroke across a huge canvas would still ask for all of it.
fn reject_huge_stroke(cmd: &str, stroke: &Stroke) -> Result<()> {
    // Scattering places dabs beyond the input points: the renderer moves a centre by up to its
    // amount (at most 10) times the tip's radius, so the pad adds that reach and no more, and a
    // stroke that renders within the allowance is not refused here. Dual Brush dabs only mask
    // the main tip, so they add nothing. This is only the cheap early-out; the rendered extent
    // is admitted for real in `coverage` below.
    let b = &stroke.brush;
    let size = f64::from(b.size.max(1.0));
    let scatter = if b.scattering.enabled { size * 0.5 * f64::from(b.scattering.scatter.jitter.clamp(0.0, 10.0)) } else { 0.0 };
    let pad = size.mul_add(0.5, 4.0) + scatter;
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
    for q in &stroke.points {
        min_x = min_x.min(q.x);
        min_y = min_y.min(q.y);
        max_x = max_x.max(q.x);
        max_y = max_y.max(q.y);
    }
    if !min_x.is_finite() || !min_y.is_finite() || !max_x.is_finite() || !max_y.is_finite() {
        return Err(bad(cmd, "point coordinates must be finite"));
    }
    let w = (max_x - min_x + pad * 2.0).ceil().max(1.0);
    let h = (max_y - min_y + pad * 2.0).ceil().max(1.0);
    if !w.is_finite() || !h.is_finite() || w > 1.0e9 || h > 1.0e9 {
        return Err(bad(cmd, format!("stroke too large (at most {MAX_STROKE_PIXELS} px)")));
    }
    let area = (w as u64).saturating_mul(h as u64);
    if area > MAX_STROKE_PIXELS {
        return Err(bad(cmd, format!("stroke too large ({w:.0}×{h:.0} px, at most {MAX_STROKE_PIXELS})")));
    }
    Ok(())
}

/// The stroke's coverage, with the **rendered** extent admitted before the dense buffer exists.
///
/// `reject_huge_stroke` estimates from the input points; this is the real bound. Rendering is
/// tiled, so it holds only the tiles the dabs touch; the extent is read from those tiles once
/// every dab is placed (tips, dynamics and scattering included) and checked against `max`, and
/// only a stroke that fits is made dense. `max` is a parameter so tests can inject a small budget.
fn coverage_within(cmd: &str, stroke: &Stroke, max: u64) -> Result<(Rect, Vec<f32>)> {
    photocraft_paint::retouch::stroke_coverage_within(stroke, max).ok_or_else(|| bad(cmd, format!("stroke too large (at most {max} px)")))
}

/// [`coverage_within`] at the shared allowance.
fn coverage(cmd: &str, stroke: &Stroke) -> Result<(Rect, Vec<f32>)> {
    coverage_within(cmd, stroke, MAX_STROKE_PIXELS)
}

fn parse_brush(s: &Session, p: &Value, cmd: &str) -> Result<(Stroke, Option<LayerId>)> {
    let pts: Vec<StrokePoint> = p
        .get("points")
        .and_then(Value::as_array)
        .ok_or_else(|| bad(cmd, "missing `points`"))?
        .iter()
        .filter_map(|v| {
            let a = v.as_array()?;
            Some(StrokePoint::new(a.first()?.as_f64()?, a.get(1)?.as_f64()?, a.get(2).and_then(Value::as_f64).unwrap_or(1.0) as f32))
        })
        .collect();
    if pts.is_empty() {
        return Err(bad(cmd, "`points` is empty"));
    }
    let mut base = s.tools.brush.clone();
    let pct = |k: &str, d: f32, lo: f32, hi: f32| num(p, k, d).clamp(lo, hi) / 100.0;
    // The options bar's Smoothing; the UI sends 0 for a ⇧-click line, which isn't smoothed.
    if p.get("smoothing").is_some() {
        base.smoothing.amount = pct("smoothing", 0.0, 0.0, 100.0);
    }
    let brush = BrushSettings {
        size: num(p, "size", base.size).max(1.0),
        hardness: pct("hardness", base.hardness * 100.0, 0.0, 100.0),
        opacity: pct("opacity", 100.0, 1.0, 100.0),
        flow: pct("flow", 100.0, 1.0, 100.0),
        spacing: pct("spacing", 25.0, 1.0, 1000.0),
        erase: false,
        ..base
    };
    crate::brush_cmds::validate_brush(&brush, cmd)?;
    if crate::channel_cmds::is_channel_target(p) {
        return Ok((Stroke { brush, points: pts }, None));
    }
    let id = match p.get("layer").and_then(Value::as_u64) {
        Some(id) => LayerId(id),
        None => s.active().and_then(|d| d.active_layer).ok_or(EngineError::Other("no active layer".into()))?,
    };
    Ok((Stroke { brush, points: pts }, Some(id)))
}

/// Run `f` on the targeted surface (layer pixels, layer mask, alpha channel or Quick Mask: the
/// Brush's paint target) inside one undoable step. `f` gets the pre-stroke document (a cheap
/// copy-on-write snapshot), the surface, the selection and the transparency lock.
fn run_stroke(
    s: &mut Session,
    label: &str,
    id: Option<LayerId>,
    p: &Value,
    f: impl FnOnce(&Document, &mut Surface, Option<&Surface>, bool) -> Result<Rect>,
) -> Result<Rect> {
    let dmg = s.edit(label, |doc, _| {
        let pre = doc.clone();
        let (surf, lock) = crate::channel_cmds::target_surface(doc, id, p)?;
        // No prune: retouching only rewrites pixels inside the stroke, and scanning every tile of a
        // large layer would dominate the cost of a dab.
        f(&pre, surf, pre.selection.as_ref(), lock)
    })?;
    if let Some(st) = s.active_mut() {
        st.last_damage = Some(dmg);
    }
    Ok(dmg)
}

fn damage_json(r: Rect) -> Value {
    json!([r.x0, r.y0, r.width(), r.height()])
}

/// local-image: what shows under layer `id` at `rect`, in `fmt` (native channels): the layers
/// below it composited, without it and anything above it.
pub(crate) fn composite_under(pre: &Document, id: LayerId, rect: Rect, fmt: PixelFormat) -> Region {
    let mut doc = pre.clone();
    if let Some(l) = doc.layer_mut(id) {
        l.visible = false;
    }
    composite_region(&doc, Some(id), SampleLayers::CurrentAndBelow, rect, fmt)
}

/// Most source pixels one clone sample may read (an 8192 x 8192 window); real strokes stay far below.
const MAX_CLONE_SOURCE_PIXELS: u64 = 1 << 26;

/// local-image: [`heal_region`] with mean value coordinates (Farbman et al. 2009, see
/// `photocraft_algo::seamless`): `src` plus the interpolated border mismatch, over the mask. The
/// alpha channel (and anything after it) stays `src`'s.
pub(crate) fn mvc_region(fmt: &PixelFormat, src: &Region, dst: &Region, mask: &[bool]) -> Region {
    let w = dst.width();
    let bbox = mask.iter().enumerate().filter(|(_, m)| **m).fold(Rect::EMPTY, |r, (i, _)| {
        let (x, y) = (dst.rect.x0 + (i % w) as i32, dst.rect.y0 + (i / w) as i32);
        r.union(&Rect::new(x, y, x + 1, y + 1))
    });
    let mut out = src.clone();
    if bbox.is_empty() {
        return out;
    }
    let r = bbox.inflate(1).intersect(&dst.rect);
    let (sr, dr) = (src.crop(r), dst.crop(r));
    let m: Vec<bool> = (r.y0..r.y1).flat_map(|y| (r.x0..r.x1).map(move |x| (x, y))).map(|(x, y)| mask[dst.index(x, y)]).collect();
    let n = dst.ch;
    let colour = alpha_index(fmt).unwrap_or(n);
    let (rw, rh) = (r.width() as usize, r.height() as usize);
    let mut data = photocraft_algo::seamless::seamless_blend(rw, rh, n, colour, &sr.data, &dr.data, &m);
    clamp_samples(fmt, &mut data);
    for y in r.y0..r.y1 {
        let o = out.index(r.x0, y) * n;
        let i = (y - r.y0) as usize * rw * n;
        out.data[o..o + rw * n].copy_from_slice(&data[i..i + rw * n]);
    }
    out
}

/// Dodge or Burn of a 32-bit colour with the curve the other bit depths use, except that light above
/// white isn't clipped: Protect Tones scales such a colour to its new luma without gamut
/// compression, which would pull it back to 1.0 (#12687, #12674). Such a colour whose luma isn't
/// positive (a negative channel outweighs it) can't be scaled by luma, so it takes the per-channel
/// curve, as with Protect Tones off, which keeps light above white too. Other colours get today's
/// result.
#[inline]
fn dodge_burn_float(c: [f32; 3], e: f32, range: ToneRange, burn: bool, protect: bool) -> [f32; 3] {
    if protect && c.iter().any(|&v| v > 1.0) {
        let l = luma(c);
        if l > 1e-6 {
            let nl = tone_curve(l, e, range, burn);
            return c.map(|v| v * nl / l);
        }
        return dodge_burn(c, e, range, burn, false);
    }
    dodge_burn(c, e, range, burn, protect)
}

/// Strength of [`linear_midtones`] per unit of Exposure.
const LINEAR_MIDTONES_STRENGTH: f32 = 1.34;

/// The Midtones Dodge (`burn = false`) or Burn curve for one linear value of a linear 32-bit document at
/// exposure `e` (0..1): `v ± 1.34·e·v²·(1 − v)^1.5`, each channel on its own. It is fitted to the
/// reference's 32-bit results (#12687, #12674), which tone the stored linear values: much gentler
/// on the mid tones than the 8-bit curve on gamma-encoded values, and the shadows are left alone.
/// Black and white stay put, values outside 0..1 (light above white) are kept as they are, and
/// tones stay in order at every exposure.
#[inline]
fn linear_midtones(v: f32, e: f32, burn: bool) -> f32 {
    if !(v > 0.0 && v < 1.0) {
        return v;
    }
    let d = LINEAR_MIDTONES_STRENGTH * e.clamp(0.0, 1.0) * v * v * (1.0 - v).powf(1.5);
    if burn { v - d } else { v + d }
}

/// The 32-bit reference was measured at Exposure 50 % only (#12687, #12674); other exposures keep
/// the gamma curve.
const MEASURED_LINEAR_EXPOSURE: f32 = 0.5;

fn dodge_burn_cmd(s: &mut Session, p: &Value, burn: bool) -> Result<Value> {
    let cmd = if burn { "paint.burn" } else { "paint.dodge" };
    let (stroke, id) = parse_brush(s, p, cmd)?;
    let range = tone_range(p, cmd)?;
    let exposure = num(p, "exposure", 50.0).clamp(1.0, 100.0) / 100.0;
    let protect = flag(p, "protectTones", true);
    let label = if burn { "Burn Tool" } else { "Dodge Tool" };
    let dmg = run_stroke(s, label, id, p, |doc, surf, sel, lock| {
        let fmt = surf.format();
        let float = fmt.sample == SampleType::F32;
        // A 32-bit RGB document holds linear values only when its profile has linear curves:
        // `image.mode.bits32` keeps the stored values and the profile, and a new 32-bit document
        // takes the sRGB working profile, so those hold sRGB-encoded values. The reference's
        // default Dodge and Burn tone linear values with their own curve. Encoded values,
        // Grayscale, the other ranges, Protect Tones off and the other exposures weren't measured
        // there and keep the gamma curve, without clipping light above white.
        let linear = float
            && fmt.mode == ColorMode::Rgb
            && range == ToneRange::Midtones
            && protect
            && (exposure - MEASURED_LINEAR_EXPOSURE).abs() < 1e-4
            && is_linear_rgb(&document_profile(doc));
        let toned = move |c: [f32; 3]| {
            if linear {
                c.map(|v| linear_midtones(v, exposure, burn))
            } else if float {
                dodge_burn_float(c, exposure, range, burn, protect)
            } else {
                dodge_burn(c, exposure, range, burn, protect)
            }
        };
        apply_dab_stroke(surf, &stroke, sel, lock, 0, tone_stroke(fmt, toned)).map_err(|e| bad(cmd, e.to_string()))
    })?;
    Ok(json!({ "damage": damage_json(dmg) }))
}

fn sponge_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "paint.sponge";
    let (stroke, id) = parse_brush(s, p, CMD)?;
    let saturate = match string(p, "mode", "desaturate") {
        "desaturate" => false,
        "saturate" => true,
        o => return Err(bad(CMD, format!("unknown mode `{o}` (desaturate|saturate)"))),
    };
    let vibrance = flag(p, "vibrance", true);
    let dmg = run_stroke(s, "Sponge Tool", id, p, |_, surf, sel, lock| {
        let fmt = surf.format();
        let sp = stroke.brush.spacing;
        // Flow is already in each dab's coverage. The measured RGB response applies to integer
        // RGB surfaces, 16-bit included; float RGB and the other models keep the older curve.
        let measured = fmt.mode == ColorMode::Rgb && fmt.sample != SampleType::F32;
        let tone = |c: [f32; 3], k: f32| if measured { sponge_rgb(c, k, saturate, vibrance) } else { sponge(c, k, saturate, vibrance) };
        apply_dab_stroke(surf, &stroke, sel, lock, 0, |work, fp| color_dab(&fmt, work, fp, 0.5, sp, tone)).map_err(|e| bad(CMD, e.to_string()))
    })?;
    Ok(json!({ "damage": damage_json(dmg) }))
}

/// Blur (`sharpen = false`) or Sharpen each dab's footprint in the working copy.
fn focus_cmd(s: &mut Session, p: &Value, sharpen: bool) -> Result<Value> {
    let cmd = if sharpen { "paint.sharpen" } else { "paint.blur" };
    let (stroke, id) = parse_brush(s, p, cmd)?;
    let strength = num(p, "strength", 50.0).clamp(1.0, 100.0) / 100.0;
    let protect = flag(p, "protectDetail", true);
    // Blur spreads with the brush, so a large brush blurs visibly; Sharpen keeps its fine radius.
    let sigma = if sharpen { (stroke.brush.size * 0.03).clamp(1.0, 4.0) } else { (stroke.brush.size * 0.15).clamp(1.0, 64.0) };
    // Protect Detail sharpens against its own, wider Gaussian.
    let gentle = sharpen && protect;
    let reach = if gentle { PROTECT_DETAIL_SIGMA } else { sigma };
    let halo = (reach * 3.0).ceil() as i32 + 1;
    let label = if sharpen { "Sharpen Tool" } else { "Blur Tool" };
    let all = sample_all_layers(p);
    let dmg = run_stroke(s, label, id, p, |pre, surf, sel, lock| {
        let fmt = surf.format();
        let a = alpha_index(&fmt);
        let sp = stroke.brush.spacing;
        let mut sampler = all.then(|| AllLayers::new(pre, fmt));
        let focus = |work: &mut Region, fp: &Footprint| {
            let r = fp.rect.intersect(&work.rect);
            if r.is_empty() {
                return;
            }
            let (w, h, n) = (work.width(), work.height(), work.ch);
            let win = ((r.x0 - work.rect.x0) as usize, (r.y0 - work.rect.y0) as usize, (r.x1 - work.rect.x0) as usize, (r.y1 - work.rect.y0) as usize);
            let out = if sharpen { local_sharpen(&work.data, w, h, n, a, win, 1.0, protect) } else { local_blur(&work.data, w, h, n, a, win, sigma) };
            let rw = r.width() as usize;
            for y in r.y0..r.y1 {
                for x in r.x0..r.x1 {
                    // Protect Detail applies Strength once per dab, so a click at 50 % does half
                    // of what 100 % does.
                    let k = if gentle { fp.at(x, y) * strength } else { per_dab(fp.at(x, y) * strength, sp) };
                    if k <= 0.0 {
                        continue;
                    }
                    let o = ((y - r.y0) as usize * rw + (x - r.x0) as usize) * n;
                    let px = work.px_mut(x, y);
                    match a {
                        // Mixed premultiplied, so a partial Blur next to transparency doesn't show
                        // the colour stored under transparent pixels.
                        Some(a) if !sharpen => mix_premultiplied(px, &out[o..o + n], a, k),
                        _ => {
                            for c in 0..n {
                                px[c] += (out[o + c] - px[c]) * k;
                            }
                        }
                    }
                }
            }
        };
        apply_dab_stroke(surf, &stroke, sel, lock, halo, |work, fp| match &mut sampler {
            Some(all) => all.dab(work, fp, focus),
            None => focus(work, fp),
        })
        .map_err(|e| bad(cmd, e.to_string()))
    })?;
    Ok(json!({ "damage": damage_json(dmg) }))
}

fn smudge_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const CMD: &str = "paint.smudge";
    let (mut stroke, id) = parse_brush(s, p, CMD)?;
    let strength = num(p, "strength", 50.0).clamp(1.0, 100.0) / 100.0;
    // local-image: smudge in fine steps (at most 1 px, or 1% of the diameter on big brushes), as
    // Compositor does. At the shared 25% spacing every pick-up shows as a rib across the stroke.
    // `Smudge::fine_steps` rescales pick-up and deposit so a stroke smears just as far.
    let size = stroke.brush.size.max(1.0);
    let fine = (1.0f32.max(size * 0.01) / size).min(stroke.brush.spacing);
    let step = fine / stroke.brush.spacing.max(1e-3);
    stroke.brush.spacing = fine;
    stroke.brush.spacing_enabled = true;
    let finger = flag(p, "fingerPainting", false);
    let fg = s.tools.foreground;
    let all = sample_all_layers(p);
    let dmg = run_stroke(s, "Smudge Tool", id, p, |pre, surf, sel, lock| {
        let fmt = surf.format();
        let finger_px = finger.then(|| photocraft_raster::from_rgba(&fmt, fg));
        let max_size = stroke.brush.size;
        // Premultiplied mixing: transparent pixels carry no colour, so no dark fringes.
        let mut sm = Smudge::new(strength, finger_px, max_size).with_alpha(alpha_index(&fmt)).fine_steps(step);
        let mut sampler = all.then(|| AllLayers::new(pre, fmt));
        apply_dab_stroke(surf, &stroke, sel, lock, 0, |work, fp| match &mut sampler {
            Some(all) => all.dab(work, fp, |w, f| sm.dab(w, f)),
            None => sm.dab(work, fp),
        })
        .map_err(|e| bad(CMD, e.to_string()))
    })?;
    Ok(json!({ "damage": damage_json(dmg) }))
}

// Registry

/// The brush every retouching command shares, plus the tool's own params.
macro_rules! brush_params {
    ($extra:literal) => {
        concat!("{", r#""points":[[x,y,pressure?],…],"size":1..5000 px=tool size,"hardness":0..100=tool hardness,"opacity":1..100=100,"flow":1..100=100,"spacing":1..1000 (% of size)=25,"smoothing":0..100=options bar Smoothing,"layer":id?=active,"target":"pixels"|"mask"|"quickMask"|{"channel":i}=Channels panel target"#, $extra, "}")
    };
}

/// Retouching command specs.
pub fn specs() -> Vec<CommandSpec> {
    vec![
        CommandSpec {
            id: "paint.cloneStamp",
            label: "Clone Stamp",
            menu: &[],
            shortcut: None,
            params: brush_params!(
                r#","source":[sx,sy] (sampled under the first point) | "offset":[dx,dy],"aligned":bool=true,"sampleLayer":"current|currentAndBelow|all"="current","sourceLayer":id? (Current Layer: this layer, else the picked slot's layer and document, else the painted layer; an explicit source/offset samples this document),"mode":"normal|multiply|…"="normal","seamless":bool=false (blend the clone into its surroundings, mean value coordinates) → {"damage","offset","aligned","nextSource"}"#
            ),
            enabled: has_pixel_layer,
            run: clone_stamp,
            journal: true,
        },
        CommandSpec {
            id: "paint.healingBrush",
            label: "Healing Brush",
            menu: &[],
            shortcut: None,
            params: brush_params!(
                r#","source":[sx,sy] | "offset":[dx,dy],"aligned":bool=true,"sampleLayer":"current|currentAndBelow|all"="current","mode":"normal|…"="normal" → {"damage","offset","aligned","nextSource"}"#
            ),
            enabled: has_pixel_layer,
            run: healing_brush,
            journal: true,
        },
        CommandSpec {
            id: "paint.spotHealing",
            label: "Spot Healing Brush",
            menu: &[],
            shortcut: None,
            params: brush_params!(r#","type":"contentAware|createTexture|proximityMatch"="contentAware","sampleAllLayers":bool=false"#),
            enabled: has_pixel_layer,
            run: spot_healing,
            journal: true,
        },
        CommandSpec {
            id: "paint.patch",
            label: "Patch",
            menu: &[],
            shortcut: None,
            params: r#"{"offset":[dx,dy] (how far the selection was dragged),"mode":"source|destination"="source","layer":id?=active,"target":"pixels"|"mask"|"quickMask"|{"channel":i}=Channels panel target} → {"damage","offset"}"#,
            enabled: patch::enabled,
            run: patch::patch,
            journal: true,
        },
        CommandSpec {
            id: "paint.contentAwareMove",
            label: "Content-Aware Move",
            menu: &[],
            shortcut: None,
            params: r#"{"offset":[dx,dy] (how far the selection was dragged),"mode":"move|extend"="move","structure":1..7=4 (7 keeps the content up to its edge, lower blends a wider edge band),"color":0..10=0 (how far the content's colour adapts to its new place),"sampleAllLayers":bool=false,"layer":id?=active,"target":"pixels"|"mask"|"quickMask"|{"channel":i}=Channels panel target} → {"damage","offset","mode"} (a background job; the selection moves with the content)"#,
            enabled: content_aware_move::enabled,
            run: content_aware_move::content_aware_move,
            journal: true,
        },
        CommandSpec {
            id: "paint.dodge",
            label: "Dodge",
            menu: &[],
            shortcut: None,
            params: brush_params!(r#","range":"shadows|midtones|highlights"="midtones","exposure":1..100=50,"protectTones":bool=true"#),
            enabled: has_pixel_layer,
            run: |s, p| dodge_burn_cmd(s, p, false),
            journal: true,
        },
        CommandSpec {
            id: "paint.burn",
            label: "Burn",
            menu: &[],
            shortcut: None,
            params: brush_params!(r#","range":"shadows|midtones|highlights"="midtones","exposure":1..100=50,"protectTones":bool=true"#),
            enabled: has_pixel_layer,
            run: |s, p| dodge_burn_cmd(s, p, true),
            journal: true,
        },
        CommandSpec {
            id: "paint.sponge",
            label: "Sponge",
            menu: &[],
            shortcut: None,
            params: brush_params!(r#","mode":"desaturate|saturate"="desaturate","vibrance":bool=true (flow = sponge strength)"#),
            enabled: has_pixel_layer,
            run: sponge_cmd,
            journal: true,
        },
        CommandSpec {
            id: "paint.blur",
            label: "Blur",
            menu: &[],
            shortcut: None,
            params: brush_params!(r#","strength":1..100=50,"sampleAllLayers":bool=false"#),
            enabled: has_pixel_layer,
            run: |s, p| focus_cmd(s, p, false),
            journal: true,
        },
        CommandSpec {
            id: "paint.sharpen",
            label: "Sharpen",
            menu: &[],
            shortcut: None,
            params: brush_params!(r#","strength":1..100=50,"protectDetail":bool=true,"sampleAllLayers":bool=false"#),
            enabled: has_pixel_layer,
            run: |s, p| focus_cmd(s, p, true),
            journal: true,
        },
        CommandSpec {
            id: "paint.smudge",
            label: "Smudge",
            menu: &[],
            shortcut: None,
            params: brush_params!(r#","strength":1..100=50,"fingerPainting":bool=false (starts with the foreground colour),"sampleAllLayers":bool=false"#),
            enabled: has_pixel_layer,
            run: smudge_cmd,
            journal: true,
        },
        CommandSpec {
            id: "paint.historyBrush",
            label: "History Brush",
            menu: &[],
            shortcut: None,
            params: brush_params!(r#","state":index (into history.entries; default 0 = the oldest held state, normally the Open snapshot)"#),
            enabled: has_pixel_layer,
            run: history_brush,
            journal: true,
        },
    ]
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod history_brush_transparency_tests;

#[cfg(test)]
mod dodge_32bit_linear_tests;

#[cfg(test)]
mod burn_32bit_linear_tests;
