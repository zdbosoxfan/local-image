//! Effect maps on the GPU (`photocraft_compose::effects::build_maps_prepared`).
//!
//! Every enabled effect of a layer becomes a small *map program*: a chain of single-channel
//! fragment passes over the layer's effect region (shift, dilate, separable Gaussian blur, glow
//! ramp, bevel height and shading, contour, stroke band), each mirroring one step of the CPU
//! builders. Programs are pure functions of the effect settings and the global light.
//!
//! Inputs come from the CPU, computed by compose itself so they match it bit for bit: the
//! layer's **shape** (`compose::layer_shape`) and the **distance fields** of it that the effects
//! use (`compose::effects::distance_field`, an inherently sequential transform). Both are
//! computed per layer state and uploaded once, and only where the layer changed:
//!
//! - damage is the union of the layer's tiles whose copy-on-write `Arc` changed, so a brush dab
//!   recomputes one 256² tile of shape; the steps below then take as damage only the part of it
//!   where the shape's values changed (none for paint on already opaque pixels);
//! - a distance field is exact up to the distance its effects can use (beyond it every consumer
//!   saturates), so it is recomputed over the damage grown by that reach, from a window grown by
//!   the reach again; large windows split into bands computed in parallel;
//! - each program re-runs only over the damage grown by its own reach, and only for effects
//!   whose settings changed; an unrelated edit (another layer, an adjustment, the effect's colour
//!   or opacity) reuses everything.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use photocraft_compose::effects::BevelPaint;
use photocraft_compose::effects::FieldKind;
use photocraft_doc::{BevelTechnique, Contour, Effect, GlobalLight, GlowSource, GlowTechnique, Layer, LayerContent, Pattern};
use photocraft_geom::{Rect, TileCoord};
use photocraft_raster::{Surface, Tile};

use crate::plan::{Kernel, stroke_widths};

/// Input of a map stage.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum In {
    /// The layer's alpha over the region.
    Shape,
    /// A distance field of the shape.
    Field(FieldKind),
    /// Output of stage `n`.
    Val(usize),
}

#[derive(Clone, Debug)]
pub(crate) struct Stage {
    pub kernel: Kernel,
    pub a: Option<In>,
    pub b: Option<In>,
    /// Bound as `layer_tex` (the shape for `× shape` steps).
    pub s: Option<In>,
    /// LUT row 0 (blur weights, contour, sine profile).
    pub lut: Option<Arc<Vec<f32>>>,
    pub p0: [f32; 4],
    pub p1: [f32; 4],
    /// Pattern placement (`p3`: origin, rotation) and `p4` (inverse scale, tile size) for stages
    /// that sample `pattern` (bevel texture).
    pub p3: [f32; 4],
    pub p4: [f32; 4],
    pub pattern: Option<Pattern>,
    /// How far (px) the stage reads from its inputs around the output pixel.
    pub radius: i32,
    /// Final map index this stage writes (else a temporary).
    pub out: Option<usize>,
}

/// The passes building one effect's maps.
#[derive(Clone, Debug)]
pub(crate) struct MapProgram {
    /// Identity of the program (settings that change the maps; not colours or opacities).
    pub key: u64,
    pub maps: usize,
    pub stages: Vec<Stage>,
    /// Distance fields read, with the distance up to which each must be exact.
    pub fields: Vec<(FieldKind, i32)>,
}

/// How far a field value depends on the shape, for a field exact up to `reach`.
pub(crate) fn field_radius(_kind: FieldKind, reach: i32) -> i32 {
    // The nearest seed lies within the reach (seeds may start up to 1 px in, at their sub-pixel
    // edge); stroke fields classify seeds by their 3×3 local coverage, one more pixel.
    reach.saturating_add(3)
}

/// Noise is anchored to document coordinates, so moving a layer must regenerate its maps.
pub(crate) fn has_noise(layer: &Layer) -> bool {
    layer.effects.items.iter().filter(|e| e.enabled()).any(|e| {
        let amount = match e {
            Effect::DropShadow(s) | Effect::InnerShadow(s) => s.noise,
            Effect::OuterGlow(g) | Effect::InnerGlow(g) => g.noise,
            _ => 0.0,
        };
        amount.is_finite() && amount > 0.0
    })
}

impl MapProgram {
    fn empty() -> Self {
        MapProgram { key: 0, maps: 0, stages: Vec::new(), fields: Vec::new() }
    }

    /// Per-stage output window for a shape damage rect `d` (all inside `region`): what each stage
    /// must recompute so every final map is exact over `d` grown by its reach. `field_reach`:
    /// the reach each field was computed with.
    pub fn windows(&self, d: Rect, region: Rect, field_reach: &dyn Fn(FieldKind) -> i32) -> Vec<Rect> {
        let n = self.stages.len();
        let reach = self.stage_reach(field_reach);
        let mut need = vec![Rect::EMPTY; n];
        for (i, s) in self.stages.iter().enumerate() {
            if s.out.is_some() {
                need[i] = d.inflate(reach[i]).intersect(&region);
            }
        }
        for i in (0..n).rev() {
            let w = need[i];
            if w.is_empty() {
                continue;
            }
            let s = &self.stages[i];
            for inp in [s.a, s.b, s.s].into_iter().flatten() {
                if let In::Val(k) = inp {
                    let grown = w.inflate(s.radius).intersect(&region);
                    need[k] = if need[k].is_empty() { grown } else { need[k].union(&grown) };
                }
            }
        }
        need
    }

    /// Per stage, how far (px) its output depends on the shape.
    fn stage_reach(&self, field_reach: &dyn Fn(FieldKind) -> i32) -> Vec<i32> {
        let mut reach: Vec<i32> = Vec::with_capacity(self.stages.len());
        for s in &self.stages {
            let of = |i: Option<In>| match i {
                Some(In::Val(k)) => reach.get(k).copied().unwrap_or(0),
                Some(In::Field(f)) => field_radius(f, field_reach(f)),
                _ => 0,
            };
            let r = of(s.a).max(of(s.b)).max(of(s.s)).saturating_add(s.radius);
            reach.push(r);
        }
        reach
    }

    /// How far (px) any final map depends on the shape: maps computed over a window are exact
    /// at least this far inside it.
    pub fn reach(&self, field_reach: &dyn Fn(FieldKind) -> i32) -> i32 {
        self.stage_reach(field_reach).into_iter().zip(&self.stages).filter(|(_, s)| s.out.is_some()).map(|(r, _)| r).max().unwrap_or(0)
    }

    /// Physical temporary index per stage (None for final maps), reusing temporaries after
    /// their last read; returns (assignment, temporaries needed).
    pub fn temps(&self) -> (Vec<Option<usize>>, usize) {
        let n = self.stages.len();
        let mut last_use = vec![0usize; n];
        for (i, s) in self.stages.iter().enumerate() {
            for inp in [s.a, s.b, s.s].into_iter().flatten() {
                if let In::Val(k) = inp {
                    last_use[k] = last_use[k].max(i);
                }
            }
        }
        let mut free: Vec<usize> = Vec::new();
        let mut count = 0;
        let mut out = vec![None; n];
        let mut held: Vec<(usize, usize)> = Vec::new();
        for (i, (stage, slot)) in self.stages.iter().zip(out.iter_mut()).enumerate() {
            // Release temporaries whose last reader was before this stage.
            held.retain(|&(st, t)| {
                if last_use[st] < i {
                    free.push(t);
                    false
                } else {
                    true
                }
            });
            if stage.out.is_some() {
                continue;
            }
            let t = free.pop().unwrap_or_else(|| {
                count += 1;
                count - 1
            });
            *slot = Some(t);
            held.push((i, t));
        }
        (out, count)
    }
}

struct B {
    stages: Vec<Stage>,
    fields: Vec<(FieldKind, i32)>,
}

fn stage(kernel: Kernel, a: Option<In>, b: Option<In>, p0: [f32; 4], radius: i32) -> Stage {
    Stage { kernel, a, b, s: None, lut: None, p0, p1: [0.0; 4], p3: [0.0; 4], p4: [0.0; 4], pattern: None, radius, out: None }
}

impl B {
    /// Noise belongs to the final contour stage, before its optional inner shape gate.
    fn noise(&mut self, amount: f32) {
        if amount.is_finite()
            && amount > 0.0
            && let Some(s) = self.stages.last_mut()
        {
            s.p1[0] = amount;
        }
    }
    fn push(&mut self, s: Stage) -> In {
        self.stages.push(s);
        In::Val(self.stages.len() - 1)
    }
    fn field(&mut self, kind: FieldKind, width: f32) -> In {
        self.fields.push((kind, reach_for(width)));
        In::Field(kind)
    }
    /// `Map::shifted` (`invert`: of `1 - a`); identity shifts of the plain map are skipped. A
    /// sub-pixel shift also reads the next pixel out, so the radius rounds up.
    fn shift(&mut self, src: In, dx: f32, dy: f32, outside: f32, invert: bool) -> In {
        if dx == 0.0 && dy == 0.0 && !invert {
            return src;
        }
        let r = dx.abs().max(dy.abs()).ceil() as i32;
        self.push(stage(Kernel::MShift, Some(src), None, [dx, dy, outside, f32::from(u8::from(invert))], r))
    }
    /// `dilate(src, r)` given `dist_outside(src)`.
    fn dilate(&mut self, src: In, dist: In, r: f32) -> In {
        self.push(stage(Kernel::MDilate, Some(src), Some(dist), [r, 0.0, 0.0, 0.0], 0))
    }
    fn blur(&mut self, src: In, size: f32) -> In {
        let Some(k) = blur_kernel(size) else { return src };
        self.conv(src, k)
    }
    /// Separable convolution with a symmetric kernel `(radius, weights)` (two `MBlur` passes).
    fn conv(&mut self, src: In, (r, w): (i32, Vec<f32>)) -> In {
        if r <= 0 {
            return src;
        }
        let w = Arc::new(w);
        let mut h = stage(Kernel::MBlur, Some(src), None, [0.0, r as f32, 0.0, 0.0], r);
        h.lut = Some(w.clone());
        let h = self.push(h);
        let mut v = stage(Kernel::MBlur, Some(h), None, [1.0, r as f32, 0.0, 0.0], r);
        v.lut = Some(w);
        self.push(v)
    }
    /// `invert` flips the coverage after the contour, as `satin_map` does (upstream #14981).
    fn finish(&mut self, a: In, b: Option<In>, invert: bool, contour: &Contour, times_shape: bool, out: usize) {
        let invert = if invert { Invert::AfterLut } else { Invert::No };
        self.finish_lut(a, b, invert, contour_lut(contour), times_shape, out);
    }
    fn finish_lut(&mut self, a: In, b: Option<In>, invert: Invert, lut: Option<Vec<f32>>, times_shape: bool, out: usize) {
        let flag = |v: bool| f32::from(u8::from(v));
        let mut s = stage(Kernel::MFinish, Some(a), b, [flag(b.is_some()), invert as u8 as f32, flag(lut.is_some()), flag(times_shape)], 0);
        s.lut = lut.map(Arc::new);
        if times_shape {
            s.s = Some(In::Shape);
        }
        s.out = Some(out);
        self.stages.push(s);
    }
}

/// Where `fs_mfinish` flips the coverage (its p0.y): glows invert before their LUT, Satin after.
#[derive(Clone, Copy)]
enum Invert {
    No = 0,
    BeforeLut = 1,
    AfterLut = 2,
}

/// Distance up to which a field must be exact for a band / dilation of width `w`
/// (`clamp(w + 0.5 - d)`, with `d` up to 1.5 px beyond the pixel distance).
fn reach_for(w: f32) -> i32 {
    // MAX_REACH bounds the reference map's exterior apron, not distances inside a large
    // layer/region. Wide glow/spread consumers still need exact fields up to their own width.
    (w.max(0.0).ceil() as i32).saturating_add(2)
}

/// Width of the effect-map LUT texture: every map LUT (blur kernel or contour) fits one row.
pub(crate) const FX_LUT_ROW: usize = 4096;

/// `compose::effects::blur`'s kernel (a tent of the effect size): (radius, normalised weights),
/// or None when it is the identity.
pub(crate) fn blur_kernel(size: f32) -> Option<(i32, Vec<f32>)> {
    if !size.is_finite() {
        return None;
    }
    let k = photocraft_compose::effects::tent_kernel(size);
    (k.0 > 0).then_some(k)
}

fn contour_lut(c: &Contour) -> Option<Vec<f32>> {
    match c {
        Contour::Linear => None,
        Contour::Custom { points, .. } => Some(photocraft_compose::adjust::curve_lut(points)),
    }
}

/// `compose::effects::offset`: shadow offset away from the light, whole pixels. Limited like
/// `Map::shifted`: a non-finite offset, which would make `fs_mshift`'s weights NaN, is no shift.
fn offset(angle: f32, distance: f32) -> (f32, f32) {
    let a = angle.to_radians();
    let reach = |d: f32| if d.is_finite() { d.clamp(-1.0e9, 1.0e9) } else { 0.0 };
    (reach((-a.cos() * distance).round()), reach((a.sin() * distance).round()))
}

/// The map program of one enabled effect (`build_maps_prepared`), without pattern sources.
#[cfg(test)]
pub(crate) fn program(e: &Effect, light: &GlobalLight, vector_shape: bool) -> MapProgram {
    program_with(e, light, vector_shape, &[], (0.0, 0.0))
}

/// The map program of one enabled effect (`build_maps_prepared`); bevel textures tile `patterns` from
/// `anchor` (`effects::TextureCtx`).
pub(crate) fn program_with(e: &Effect, light: &GlobalLight, vector_shape: bool, patterns: &[Pattern], anchor: (f64, f64)) -> MapProgram {
    let mut b = B { stages: Vec::new(), fields: Vec::new() };
    let maps = match e {
        Effect::DropShadow(s) | Effect::InnerShadow(s) => {
            // shadow_map
            let inner = matches!(e, Effect::InnerShadow(_));
            let angle = if s.use_global_light { light.angle } else { s.angle };
            let (dx, dy) = offset(angle, s.distance);
            let src = b.shift(In::Shape, dx, dy, if inner { 1.0 } else { 0.0 }, inner);
            let (r, bw) = photocraft_compose::effects::spread_split(s.size, s.spread);
            let mut m = src;
            if r > 0.0 {
                // dist_outside of the shifted map is the shifted field (integer offsets; shifted-in
                // pixels are far away for a drop shadow, inside for an inner shadow).
                let f = b.field(if inner { FieldKind::ChokeInside } else { FieldKind::StrokeOutside }, r);
                let d = if dx == 0.0 && dy == 0.0 {
                    f
                } else {
                    b.push(stage(Kernel::MShift, Some(f), None, [dx, dy, if inner { -0.5 } else { 1e10 }, 0.0], dx.abs().max(dy.abs()) as i32))
                };
                m = b.dilate(src, d, r);
            }
            // Upstream #14933: a Size 1 inner shadow with Choke 0 takes the CPU's ¼ ½ ¼ taps, as
            // `shadow_map` does; the identity width-1 blur would let the shape gate remove it.
            let m = if inner && s.size == 1.0 && s.spread == 0.0 { b.conv(m, photocraft_compose::effects::size_one_kernel()) } else { b.blur(m, bw) };
            b.finish(m, None, false, &s.contour, inner, 0);
            b.noise(s.noise);
            1
        }
        Effect::OuterGlow(g) | Effect::InnerGlow(g) => {
            // glow_map
            let inner = matches!(e, Effect::InnerGlow(_));
            let edge = inner && g.source == GlowSource::Edge;
            let center = inner && g.source == GlowSource::Center;
            match g.technique {
                GlowTechnique::Precise => {
                    let d = b.field(if edge { FieldKind::Inside } else { FieldKind::Outside }, g.size);
                    let (solid, soft) = photocraft_compose::effects::precise_ramp(g.size, g.spread);
                    let m = b.push(stage(Kernel::MGlow, Some(d), None, [solid, soft, f32::from(u8::from(center)), 0.0], 0));
                    b.finish_lut(m, None, Invert::No, photocraft_compose::effects::glow_paint_lut(g, inner), inner, 0);
                }
                GlowTechnique::Softer => {
                    let aa = photocraft_compose::effects::aa_shift(!inner && g.anti_alias, &g.contour, g.size, g.spread);
                    // Inner glows (edge, and centre as 1 - the edge result) spread 1 - alpha.
                    let src = b.shift(In::Shape, aa, aa, 0.0, inner);
                    let (r, bw) = photocraft_compose::effects::spread_split(g.size, g.spread);
                    let mut m = src;
                    if r > 0.0 {
                        let d = b.field(if inner { FieldKind::ChokeInside } else { FieldKind::StrokeOutside }, r);
                        m = b.dilate(src, d, r);
                    }
                    // Upstream #14924: the CPU's Size 1 taps for a Softer edge Inner Glow (`glow_map`).
                    let m = if edge && g.size == 1.0 && g.spread == 0.0 { b.conv(m, photocraft_compose::effects::size_one_kernel()) } else { b.blur(m, bw) };
                    let invert = if center { Invert::BeforeLut } else { Invert::No };
                    b.finish_lut(m, None, invert, photocraft_compose::effects::glow_paint_lut(g, inner), inner, 0);
                }
            }
            b.noise(g.noise);
            1
        }
        Effect::Satin(s) => {
            // satin_map
            let (dx, dy) = offset(s.angle, s.distance);
            let a = b.shift(In::Shape, dx, dy, 0.0, false);
            let a = b.conv(a, photocraft_compose::effects::tent_kernel(s.size));
            let c = b.shift(In::Shape, -dx, -dy, 0.0, false);
            let c = b.conv(c, photocraft_compose::effects::tent_kernel(s.size));
            b.finish(a, Some(c), s.invert, &s.contour, true, 0);
            1
        }
        Effect::BevelEmboss(bv) => {
            // bevel_maps: height map (tent blur of the shape, or chiselled distance ramps), then
            // highlight / shadow shading inside and / or outside the shape.
            let g = photocraft_compose::effects::bevel_geom(bv);
            let size = bv.size.max(1.0);
            let paint = |p: BevelPaint| match p {
                BevelPaint::Outer => 0.0,
                BevelPaint::Both => 1.0,
                BevelPaint::Inner => 2.0,
            };
            let mut h = if bv.technique == BevelTechnique::Smooth {
                b.conv(In::Shape, photocraft_compose::effects::tent_kernel(g.width))
            } else {
                let din = b.field(FieldKind::Inside, size);
                let dout = b.field(FieldKind::Outside, size);
                let h = b.push(stage(Kernel::MBevelH, Some(din), Some(dout), [paint(g.paint), size, 0.0, 0.0], 0));
                if g.chisel_soft > 0.0 { b.conv(h, photocraft_compose::effects::tent_kernel(g.chisel_soft)) } else { h }
            };
            if let Some(c) = &bv.contour {
                // Contour element: the height through the contour over its range.
                let lut = photocraft_compose::effects::ranged_lut(&c.contour, c.range).unwrap_or_else(|| (0..4096).map(|k| k as f32 / 4095.0).collect());
                let mut st = stage(Kernel::MFinish, Some(h), None, [0.0, 0.0, 1.0, 0.0], 0);
                st.lut = Some(Arc::new(lut));
                h = b.push(st);
            }
            if let Some(t) = &bv.texture
                && let Some(pat) = photocraft_doc::pattern::find(patterns, &t.id, &t.name).filter(|p| p.is_paintable())
            {
                // Texture element (`effects::bevel_height`): luminance × depth / unit added.
                let unit = if bv.depth.abs() > 1e-6 { (g.depth / bv.depth).abs().max(1e-3) } else { g.width.max(1.0) };
                let pl = photocraft_compose::pattern::Placement::anchored(anchor, t.link, t.phase, t.scale, 0.0);
                let (origin, cs, inv) = pl.parts();
                let mut st = stage(Kernel::MBevelTex, Some(h), None, [t.depth / unit, f32::from(u8::from(t.invert)), 0.0, 0.0], 0);
                st.p3 = [origin.0 as f32, origin.1 as f32, cs.0 as f32, cs.1 as f32];
                st.p4 = [inv as f32, pat.width as f32, pat.height as f32, 0.0];
                st.pattern = Some(pat.clone());
                h = b.push(st);
            }
            if bv.soften >= 1.0 {
                h = b.conv(h, photocraft_compose::effects::tent_kernel(bv.soften));
            }
            let (angle, altitude) = if bv.use_global_light { (light.angle, light.altitude) } else { (bv.angle, bv.altitude) };
            let (sa, ca) = angle.to_radians().sin_cos();
            let (se, ce) = altitude.to_radians().sin_cos();
            let lut = contour_lut(&bv.gloss_contour).map(Arc::new);
            // Region (`fs_mbevelshade`): 0 inside, 1 under the edge and outside, 2 / 3 emboss /
            // pillow emboss (both halves in one map).
            let passes: Vec<(f32, f32)> = match g.paint {
                BevelPaint::Inner => vec![(g.depth, 0.0)],
                BevelPaint::Outer => vec![(g.depth, 1.0)],
                BevelPaint::Both => vec![(g.depth, if g.pillow { 3.0 } else { 2.0 })],
            };
            let mut out = 0;
            for (depth, region) in &passes {
                for which in [0.0, 1.0] {
                    let mut s = stage(Kernel::MBevelShade, Some(h), None, [ca * ce, -sa * ce, se, se], 1);
                    s.p1 = [*depth, *region, which, f32::from(u8::from(lut.is_some()))];
                    s.lut = lut.clone();
                    s.s = Some(In::Shape);
                    s.out = Some(out);
                    out += 1;
                    b.stages.push(s);
                }
            }
            out
        }
        Effect::Stroke(st) => {
            // composite_with_effects_prepared' stroke bands (maps 0 outside, 1 inside)
            let (in_w, out_w) = stroke_widths(st);
            if out_w > 0.0 {
                // Narrow strokes keep the fitted chamfer, wide ones the exact transform; the CPU
                // picks the same field by the same width (`stroke_outside_exact`).
                let kind = match (vector_shape, photocraft_compose::effects::stroke_outside_exact(out_w)) {
                    (true, true) => FieldKind::StrokeOutsideVector,
                    (true, false) => FieldKind::StrokeOutsideVectorChamfer,
                    (false, true) => FieldKind::StrokeOutsideExact,
                    (false, false) => FieldKind::StrokeOutside,
                };
                let d = b.field(kind, out_w);
                let mut s = stage(Kernel::MStroke, Some(d), None, [out_w, 0.0, 0.0, 0.0], 0);
                s.out = Some(0);
                b.stages.push(s);
            }
            if in_w > 0.0 {
                let d = b.field(FieldKind::StrokeInside, in_w);
                let mut s = stage(Kernel::MStroke, Some(d), None, [in_w, 0.0, 0.0, 0.0], 0);
                s.out = Some(1);
                b.stages.push(s);
            }
            2
        }
        Effect::ColorOverlay { .. } | Effect::GradientOverlay { .. } | Effect::PatternOverlay { .. } => return MapProgram::empty(),
    };
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for s in &b.stages {
        (format!("{:?}", s.kernel), s.a, s.b, s.s, s.radius, s.out).hash(&mut h);
        for v in s.p0.iter().chain(&s.p1).chain(&s.p3).chain(&s.p4) {
            v.to_bits().hash(&mut h);
        }
        if let Some(p) = &s.pattern {
            (&p.id, &p.name, p.width, p.height, p.surface.revision()).hash(&mut h);
            if p.surface.format().mode == photocraft_color::ColorMode::Cmyk {
                photocraft_color::convert::active_cmyk_space().as_ref().map_or(0, |space| space.id).hash(&mut h);
            }
        }
        if let Some(l) = &s.lut {
            for v in l.iter() {
                v.to_bits().hash(&mut h);
            }
        }
    }
    (maps, &b.fields).hash(&mut h);
    MapProgram { key: h.finish() | 1, maps, stages: b.stages, fields: b.fields }
}

// CPU inputs: shape and distance fields

/// Row-major crop of the region-sized `shape` to `r` (inside `region`).
pub(crate) fn crop(shape: &[f32], region: Rect, r: Rect) -> Vec<f32> {
    let sw = region.width() as usize;
    let mut out = Vec::with_capacity(r.width() as usize * r.height() as usize);
    for y in r.y0..r.y1 {
        let o = (y - region.y0) as usize * sw + (r.x0 - region.x0) as usize;
        out.extend_from_slice(&shape[o..o + r.width() as usize]);
    }
    out
}

/// Rows `[y0, y1)` of `r` split into bands of about `rows`.
fn bands(r: Rect, rows: i32) -> Vec<Rect> {
    let mut out = Vec::new();
    let mut y = r.y0;
    while y < r.y1 {
        let end = y.saturating_add(rows.max(1)).min(r.y1);
        out.push(Rect::new(r.x0, y, r.x1, end));
        y = end;
    }
    out
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn par_map<T: Send, R: Send>(items: Vec<T>, f: impl Fn(T) -> R + Sync + Send) -> Vec<R> {
    use rayon::prelude::*;
    items.into_par_iter().map(f).collect()
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn par_map<T, R>(items: Vec<T>, f: impl Fn(T) -> R) -> Vec<R> {
    items.into_iter().map(f).collect()
}

/// Band height for parallel field / shape computation.
const BAND: i32 = 128;

/// Field `kind` (exact up to `reach`) over `out` (inside `region`), computed from the
/// region-sized `shape`. Values within the reach depend only on the shape within
/// [`field_radius`], so each band is computed from a window grown by it.
pub(crate) fn field(kind: FieldKind, reach: i32, shape: &[f32], region: Rect, out: Rect) -> Vec<f32> {
    let halo = field_radius(kind, reach).saturating_add(1);
    let parts = par_map(bands(out, BAND.max(halo)), |band| {
        let win = band.inflate(halo).intersect(&region);
        let f = photocraft_compose::effects::distance_field(kind, crop(shape, region, win), win.width() as usize, win.height() as usize);
        crop(&f, win, band)
    });
    parts.concat()
}

/// The layer's shape (`compose::layer_shape`) over `r`, in parallel bands.
pub(crate) fn shape(doc: &photocraft_doc::Document, layer: &Layer, r: Rect) -> Vec<f32> {
    if r.is_empty() {
        return Vec::new();
    }
    let space = photocraft_compose::cmyk_space(doc);
    par_map(bands(r, BAND), |band| {
        // Rayon workers retain thread-local color state. Group Blend If can depend on colors
        // produced by child blends/native adjustments, so enter this document on each worker.
        photocraft_color::convert::with_cmyk_space(space.as_ref(), || {
            photocraft_compose::psblend::LAB_MIX.with(|mix| {
                struct Restore<'a>(&'a std::cell::Cell<bool>, bool);
                impl Drop for Restore<'_> {
                    fn drop(&mut self) {
                        self.0.set(self.1);
                    }
                }
                let _restore = Restore(mix, mix.replace(doc.mode == photocraft_color::ColorMode::Lab));
                photocraft_compose::layer_shape(doc, layer, band)
            })
        })
    })
    .concat()
}

/// Write `v` (row-major over `r`) into the region-sized `shape`.
pub(crate) fn paste(shape: &mut [f32], region: Rect, r: Rect, v: &[f32]) {
    let sw = region.width() as usize;
    let w = r.width() as usize;
    for (row, src) in v.chunks_exact(w).enumerate() {
        let o = (r.y0 - region.y0) as usize * sw + row * sw + (r.x0 - region.x0) as usize;
        shape[o..o + w].copy_from_slice(src);
    }
}

/// The smallest rectangle inside the non-empty `r` holding every pixel where `v` (row-major over
/// `r`) differs from the region-sized `shape`. Bits are compared, so a NaN never passes for
/// unchanged.
pub(crate) fn changed(shape: &[f32], region: Rect, r: Rect, v: &[f32]) -> Rect {
    let sw = region.width() as usize;
    let w = r.width() as usize;
    let differs = |(new, old): (&f32, &f32)| new.to_bits() != old.to_bits();
    let mut d = Rect::EMPTY;
    for (row, new) in v.chunks_exact(w).enumerate() {
        let o = (r.y0 - region.y0) as usize * sw + row * sw + (r.x0 - region.x0) as usize;
        let old = &shape[o..o + w];
        let Some(first) = new.iter().zip(old).position(differs) else { continue };
        let last = new.iter().zip(old).rposition(differs).unwrap_or(first);
        let y = r.y0 + row as i32;
        d = d.union(&Rect::new(r.x0 + first as i32, y, r.x0 + last as i32 + 1, y + 1));
    }
    d
}

// Shape identity and damage

/// A shape source's tiles by address: a [`std::sync::Weak`] reserves the address (so a new tile
/// can't reuse it and pass for unchanged) without keeping the pixels alive.
pub(crate) type Tiles = HashMap<TileCoord, std::sync::Weak<Tile>>;

pub(crate) fn snapshot(s: &Surface) -> Tiles {
    s.tiles().map(|(c, t)| (*c, Arc::downgrade(t))).collect()
}

/// Union of the tiles that differ between `old` and `s`.
pub(crate) fn damage(old: &Tiles, s: &Surface) -> Rect {
    let mut d = Rect::EMPTY;
    let mut add = |r: Rect| d = if d.is_empty() { r } else { d.union(&r) };
    for (c, t) in s.tiles() {
        if old.get(c).is_none_or(|o| !std::ptr::eq(o.as_ptr(), Arc::as_ptr(t))) {
            add(c.rect());
        }
    }
    for c in old.keys() {
        if s.tile(*c).is_none() {
            add(c.rect());
        }
    }
    d
}

/// The surfaces a non-group layer's shape is read from: (content, mask).
pub(crate) fn shape_sources(layer: &Layer) -> (Option<&Surface>, Option<&Surface>) {
    let content = match &layer.content {
        LayerContent::Fill(f) => layer.fill_cache.as_ref().filter(|c| c.fill == *f).map(|c| &c.surface),
        _ => layer.surface(),
    };
    let mask = layer.mask.as_ref().filter(|m| m.enabled).map(|m| &m.surface);
    (content, mask)
}

/// Where a layer's shape sources (content, mask) were moved from:
/// [`Surface::translation_identity`] of each.
pub(crate) type Lineage = [Option<(u64, i64, i64)>; 2];

/// The [`Lineage`] of `layer`, when its shape is read from those surfaces alone wherever the layer
/// sits: not for a fill layer (its shape ends at the canvas), a shape layer (its outline), a
/// group, or a layer with a vector or feathered mask (read from the canvas-wide combined mask).
pub(crate) fn lineage(layer: &Layer) -> Option<Lineage> {
    let plain = matches!(layer.content, LayerContent::Raster(_) | LayerContent::Smart(_) | LayerContent::Text(_))
        && layer.vector_mask.is_none()
        && !photocraft_compose::masks::has_feather(layer);
    let (content, mask) = shape_sources(layer);
    plain.then(|| [content, mask].map(|s| s.map(Surface::translation_identity)))
}

/// Whether the sources `new` hold the pixels of `old` moved by (`dx`, `dy`): the shape then moved
/// unchanged with them.
pub(crate) fn moved_by(old: Lineage, new: Lineage, dx: i64, dy: i64) -> bool {
    new == old.map(|s| s.map(|(source, x, y)| (source, x + dx, y + dy)))
}

/// Everything a non-group layer's shape depends on except tile contents and position.
pub(crate) fn shape_key(layer: &Layer, canvas: Rect) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    layer.id.0.hash(&mut h);
    let (content, mask) = shape_sources(layer);
    match &layer.content {
        LayerContent::Fill(f) => {
            format!("{f:?}").hash(&mut h);
            let fr = photocraft_compose::fill_frame(layer, canvas);
            (fr.x0, fr.y0, fr.x1, fr.y1, content.is_some()).hash(&mut h);
        }
        // A filled shape's effect shape follows its outline too.
        LayerContent::Shape(sh) => {
            std::mem::discriminant(&layer.content).hash(&mut h);
            if photocraft_compose::effect_outline(layer).is_some() {
                format!("{:?}", sh.path).hash(&mut h);
            }
        }
        other => std::mem::discriminant(other).hash(&mut h),
    }
    for s in [content, mask].into_iter().flatten() {
        format!("{:?}{:?}", s.format(), s.default_pixel()).hash(&mut h);
    }
    if let Some(m) = &layer.mask {
        (m.enabled, m.density.to_bits(), m.feather.to_bits()).hash(&mut h);
    }
    format!("{:?}", layer.vector_mask).hash(&mut h);
    h.finish()
}

/// Deep identity of a group (children, their pixels by tile pointer, settings). `pin` sees every
/// tile hashed, so a cache entry can reserve their addresses (see [`Tiles`]).
pub(crate) fn group_key(layer: &Layer, light: &GlobalLight, pin: &mut dyn FnMut(&Arc<Tile>)) -> u64 {
    type Pin<'a> = &'a mut dyn FnMut(&Arc<Tile>);
    fn surface_fp(s: &Surface, h: &mut std::collections::hash_map::DefaultHasher, pin: Pin) {
        format!("{:?}{:?}", s.format(), s.default_pixel()).hash(h);
        for (c, t) in s.tiles() {
            pin(t);
            (c.tx, c.ty, Arc::as_ptr(t) as usize).hash(h);
        }
    }
    fn walk(l: &Layer, h: &mut std::collections::hash_map::DefaultHasher, pin: Pin) {
        l.id.0.hash(h);
        std::mem::discriminant(&l.content).hash(h);
        (l.visible, l.clipped, l.opacity.to_bits(), l.fill_opacity.to_bits(), format!("{:?}", l.blend)).hash(h);
        match &l.content {
            LayerContent::Group(g) => {
                for c in &g.children {
                    walk(c, h, pin);
                }
            }
            LayerContent::Fill(f) => {
                format!("{f:?}").hash(h);
                if let Some(c) = &l.fill_cache {
                    surface_fp(&c.surface, h, pin);
                }
            }
            LayerContent::Adjustment(a) => format!("{a:?}").hash(h),
            _ => {
                if let Some(s) = l.surface() {
                    surface_fp(s, h, pin);
                }
            }
        }
        if let Some(m) = &l.mask {
            (m.enabled, m.density.to_bits(), m.feather.to_bits()).hash(h);
            surface_fp(&m.surface, h, pin);
        }
        format!("{:?}{:?}{:?}{:?}", l.vector_mask, l.effects, l.blend_if, l.excluded_channels).hash(h);
        h.write_u8(0xfe);
    }
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (light.angle.to_bits(), light.altitude.to_bits()).hash(&mut h);
    match &layer.content {
        LayerContent::Group(g) => {
            for c in &g.children {
                walk(c, &mut h, pin);
            }
            if let Some(m) = &layer.mask {
                (m.enabled, m.density.to_bits(), m.feather.to_bits()).hash(&mut h);
                surface_fp(&m.surface, &mut h, pin);
            }
        }
        _ => walk(layer, &mut h, pin),
    }
    h.finish()
}

/// The tiles [`group_key`] hashes, for a cache entry to reserve their addresses.
pub(crate) fn group_pins(layer: &Layer, light: &GlobalLight) -> Vec<std::sync::Weak<Tile>> {
    let mut pin = Vec::new();
    group_key(layer, light, &mut |t| pin.push(Arc::downgrade(t)));
    pin
}

#[cfg(test)]
#[allow(clippy::unreachable)] // clippy.toml exempts unwrap/expect/panic in tests, not unreachable!
mod tests {
    use super::*;
    use photocraft_color::BlendMode;
    use photocraft_doc::{FxCommon, Glow};

    /// The effect-map LUT upload is a single row: no blur kernel or contour can outgrow it, at
    /// any size (box widths are clamped to MAX_REACH since PhotoCraft f82a55f0).
    #[test]
    fn every_effect_map_lut_fits_one_row() {
        use photocraft_compose::effects::{MAX_REACH, ranged_lut, tent_kernel};
        let widest = tent_kernel(MAX_REACH).1.len();
        assert!(widest <= FX_LUT_ROW, "{widest} taps");
        for size in [2051.0, 1e9, f32::MAX, f32::INFINITY, f32::NAN] {
            assert!(tent_kernel(size).1.len() <= widest, "size {size}");
        }
        let points = vec![photocraft_doc::adjust::CurvePoint { input: 0.0, output: 0.2 }, photocraft_doc::adjust::CurvePoint { input: 1.0, output: 0.9 }];
        let contour = photocraft_doc::Contour::Custom { name: "c".into(), points: points.clone() };
        assert_eq!(contour_lut(&contour).unwrap().len(), FX_LUT_ROW);
        assert_eq!(ranged_lut(&contour, 0.4).unwrap().len(), FX_LUT_ROW);
        let light = GlobalLight::default();
        for size in [2051.0, 1e9, f32::INFINITY] {
            let Effect::DropShadow(mut s) = Effect::default_drop_shadow() else { unreachable!() };
            s.size = size;
            s.contour = contour.clone();
            for e in [Effect::DropShadow(s.clone()), Effect::InnerShadow(s)] {
                for st in program(&e, &light, false).stages {
                    assert!(st.lut.is_none_or(|l| l.len() <= FX_LUT_ROW), "size {size}");
                }
            }
        }
    }

    #[test]
    fn extreme_field_reach_matches_whole_region() {
        let region = Rect::new(-4, -3, 12, 9);
        let shape: Vec<_> = (0..192).map(|i| if i % 16 > 5 { 1.0 } else { 0.0 }).collect();
        let kind = FieldKind::Outside;
        let whole = photocraft_compose::effects::distance_field(kind, shape.clone(), 16, 12);
        assert_eq!(field(kind, i32::MAX, &shape, region, region), whole);
        assert_eq!(bands(region, i32::MAX), vec![region]);
        let positive = Rect::new(5, 5, 20, 20);
        assert_eq!(bands(positive, i32::MAX), vec![positive]);
    }

    #[test]
    fn programs_key_on_geometry_not_colour() {
        let light = GlobalLight::default();
        let Effect::DropShadow(mut s) = Effect::default_drop_shadow() else { unreachable!() };
        let a = program(&Effect::DropShadow(s.clone()), &light, false);
        s.color = photocraft_color::Color::rgb(1.0, 0.0, 0.0);
        s.common = FxCommon::new(BlendMode::Screen, 0.3);
        let b = program(&Effect::DropShadow(s.clone()), &light, false);
        assert_eq!(a.key, b.key);
        s.size += 1.0;
        assert_ne!(a.key, program(&Effect::DropShadow(s), &light, false).key);
    }

    #[test]
    fn windows_grow_by_reach_and_temps_are_reused() {
        let light = GlobalLight::default();
        let Effect::DropShadow(mut s) = Effect::default_drop_shadow() else { unreachable!() };
        s.spread = 0.5;
        let p = program(&Effect::DropShadow(s), &light, false);
        let region = Rect::new(-100, -100, 1000, 1000);
        let d = Rect::new(0, 0, 10, 10);
        let fr = |_| 5;
        let w = p.windows(d, region, &fr);
        let last = *w.last().unwrap();
        assert!(last.contains_rect(&d.inflate(7)), "{last:?}");
        // Earlier stages need at least as much as later ones read.
        assert!(w[0].width() >= last.width());
        let (t, n) = p.temps();
        assert!(n <= 3, "{n} temporaries for {} stages", p.stages.len());
        assert!(t.last().unwrap().is_none());
    }

    /// A distance field computed in bands from grown windows equals the whole-region field
    /// wherever it is within its reach (the property incremental updates rely on).
    #[test]
    fn banded_fields_match_whole_region_within_reach() {
        let region = Rect::new(-20, -10, 300, 290);
        let (w, h) = (region.width() as usize, region.height() as usize);
        let mut shape = vec![0.0f32; w * h];
        for y in 0..h {
            for x in 0..w {
                let (fx, fy) = (x as f32 - 150.0, y as f32 - 140.0);
                let r = (fx * fx + fy * fy).sqrt() + 8.0 * (fy * 0.07).sin() * (fx * 0.05).cos();
                shape[y * w + x] = (90.0 - r).clamp(0.0, 1.0) * if (x / 13 + y / 17) % 5 == 0 { 0.6 } else { 1.0 };
            }
        }
        for kind in [
            FieldKind::Outside,
            FieldKind::Inside,
            FieldKind::ChokeInside,
            FieldKind::StrokeOutside,
            FieldKind::StrokeInside,
            FieldKind::StrokeOutsideVector,
            FieldKind::StrokeOutsideExact,
            FieldKind::StrokeOutsideVectorChamfer,
        ] {
            let reach = 9;
            let whole = photocraft_compose::effects::distance_field(kind, shape.clone(), w, h);
            let banded = field(kind, reach, &shape, region, region);
            let part = Rect::new(40, 30, 170, 120);
            let partial = field(kind, reach, &shape, region, part);
            for (i, (a, b)) in whole.iter().zip(&banded).enumerate() {
                if a.min(*b) < reach as f32 {
                    assert!((a - b).abs() < 1e-5, "{kind:?} at {i}: {a} vs {b}");
                }
            }
            for (i, b) in partial.iter().enumerate() {
                let (x, y) = (part.x0 + (i % part.width() as usize) as i32, part.y0 + (i / part.width() as usize) as i32);
                let a = whole[(y - region.y0) as usize * w + (x - region.x0) as usize];
                if a.min(*b) < reach as f32 {
                    assert!((a - b).abs() < 1e-5, "{kind:?} at ({x},{y}): {a} vs {b}");
                }
            }
        }
    }

    /// Cached shapes and group keys reserve tile addresses without keeping pixels: damage still
    /// tells a replaced tile from an unchanged one, and a dropped tile's pixels are freed although
    /// the entry remembers it.
    #[test]
    fn shape_tiles_and_group_pins_hold_addresses_not_pixels() {
        use photocraft_color::{ColorMode, PixelFormat, SampleType};
        let fmt = PixelFormat::new(ColorMode::Rgb, SampleType::U8, true);
        let mut s = Surface::new(fmt);
        // A ramp, so no two tiles share their pixels.
        for x in 0..600 {
            let v = x as f32 / 600.0;
            s.fill_rect(Rect::new(x, 0, x + 1, 300), &[v, 0.2, 0.9, 1.0]);
        }
        let first = s.tiles().find(|(c, _)| c.tx == 0 && c.ty == 0).map(|(_, t)| t.clone()).unwrap();
        assert_eq!(Arc::strong_count(&first), 2);
        let old = snapshot(&s);
        assert_eq!(Arc::strong_count(&first), 2, "the snapshot adds no strong reference");
        assert!(damage(&old, &s).is_empty());
        s.fill_rect(Rect::new(0, 0, 4, 4), &[0.0, 0.0, 0.0, 1.0]);
        let origin = s.tiles().map(|(c, _)| *c).find(|c| c.tx == 0 && c.ty == 0).unwrap();
        assert_eq!(damage(&old, &s), origin.rect(), "only the edited tile");
        drop(first);
        assert!(old.values().any(|w| w.strong_count() == 0), "the replaced tile's pixels are freed");

        let child = Layer::new("c", LayerContent::Raster(s));
        let n = child.surface().map_or(0, |s| s.tile_count());
        let group = Layer::group("g", vec![child]);
        let mut pins = Vec::new();
        let key = group_key(&group, &GlobalLight::default(), &mut |t| pins.push(Arc::downgrade(t)));
        assert_eq!(key, group_key(&group, &GlobalLight::default(), &mut |_| {}), "pinning doesn't change the key");
        assert_eq!(pins.len(), n);
        drop(group);
        assert!(pins.iter().all(|w| w.strong_count() == 0), "a group's pins keep none of its pixels");
    }

    /// A stroke's outer edge is the fitted 5 × 5 chamfer while it is narrow and the exact
    /// Euclidean transform once it is wide, while the spread of drop shadows and softer outer
    /// glows keeps the chamfer field, so routing a wide stroke through the chamfer, or a shadow
    /// through the exact field, fails here.
    #[test]
    fn a_stroke_uses_the_chamfer_narrow_and_the_exact_field_wide() {
        use photocraft_color::{BlendMode, Color};
        use photocraft_doc::{FxCommon, FxPaint, StrokeFx, StrokePosition};
        let light = GlobalLight::default();
        let stroke =
            |size, position| Effect::Stroke(StrokeFx { common: FxCommon::new(BlendMode::Normal, 1.0), size, position, paint: FxPaint::Color(Color::BLACK) });
        // Narrow strokes use the chamfer metric.
        let narrow = program(&stroke(6.0, StrokePosition::Outside), &light, false);
        assert!(narrow.fields.iter().any(|(k, _)| *k == FieldKind::StrokeOutside), "a narrow raster outside stroke keeps the chamfer: {:?}", narrow.fields);
        assert!(!narrow.fields.iter().any(|(k, _)| *k == FieldKind::StrokeOutsideExact), "…not the exact field: {:?}", narrow.fields);
        // Wide: the exact transform.
        let wide = program(&stroke(40.0, StrokePosition::Outside), &light, false);
        assert!(
            wide.fields.iter().any(|(k, _)| *k == FieldKind::StrokeOutsideExact),
            "a wide raster outside stroke needs the exact outer field: {:?}",
            wide.fields
        );
        assert!(!wide.fields.iter().any(|(k, _)| *k == FieldKind::StrokeOutside), "…not the chamfer field: {:?}", wide.fields);
        // A shape layer's outline stroke follows the same width rule; the inside edge keeps the chamfer.
        let vector_narrow = program(&stroke(6.0, StrokePosition::Outside), &light, true);
        assert!(vector_narrow.fields.iter().any(|(k, _)| *k == FieldKind::StrokeOutsideVectorChamfer), "{:?}", vector_narrow.fields);
        let vector_wide = program(&stroke(40.0, StrokePosition::Outside), &light, true);
        assert!(vector_wide.fields.iter().any(|(k, _)| *k == FieldKind::StrokeOutsideVector), "{:?}", vector_wide.fields);
        let inner = program(&stroke(40.0, StrokePosition::Inside), &light, false);
        assert!(inner.fields.iter().any(|(k, _)| *k == FieldKind::StrokeInside), "{:?}", inner.fields);
        // The shadow / softer-glow spread is unchanged: still the chamfer.
        let Effect::DropShadow(mut s) = Effect::default_drop_shadow() else { unreachable!() };
        s.spread = 0.5;
        let shadow = program(&Effect::DropShadow(s), &light, false);
        assert!(shadow.fields.iter().any(|(k, _)| *k == FieldKind::StrokeOutside), "the shadow spread keeps the chamfer: {:?}", shadow.fields);
    }

    fn gaussian_glow(anti_alias: bool) -> Glow {
        use photocraft_doc::adjust::CurvePoint;
        Glow {
            common: FxCommon::new(BlendMode::Normal, 1.0),
            paint: photocraft_doc::FxPaint::Color(photocraft_color::Color::BLACK),
            technique: GlowTechnique::Softer,
            spread: 0.0,
            size: 10.0,
            contour: Contour::Custom {
                name: "Gaussian".into(),
                points: vec![CurvePoint { input: 0.0, output: 0.0 }, CurvePoint { input: 0.4, output: 0.5 }, CurvePoint { input: 1.0, output: 1.0 }],
            },
            anti_alias,
            range: 0.5,
            jitter: 0.0,
            noise: 0.0,
            source: GlowSource::Edge,
        }
    }

    /// The parameters and radii of an effect's shift stages, and its program's key.
    fn shifts(e: &Effect) -> (Vec<([f32; 4], i32)>, u64) {
        let p = program(e, &GlobalLight::default(), false);
        (p.stages.iter().filter(|s| s.kernel == Kernel::MShift).map(|s| (s.p0, s.radius)).collect(), p.key)
    }

    /// Anti-aliased moves the shape a third of a pixel to the top-left, reading one pixel around
    /// it, only where the CPU does.
    #[test]
    fn anti_aliased_outer_glow_shifts_the_shape() {
        let (on, on_key) = shifts(&Effect::OuterGlow(gaussian_glow(true)));
        let (off, off_key) = shifts(&Effect::OuterGlow(gaussian_glow(false)));
        assert_eq!(on, [([-1.0 / 3.0, -1.0 / 3.0, 0.0, 0.0], 1)]);
        assert!(off.is_empty(), "{off:?}");
        assert_ne!(on_key, off_key, "the option rebuilds the map");
        let linear = |anti_alias| Effect::OuterGlow(Glow { contour: Contour::Linear, ..gaussian_glow(anti_alias) });
        let precise = |anti_alias| Effect::OuterGlow(Glow { technique: GlowTechnique::Precise, ..gaussian_glow(anti_alias) });
        let inner = |anti_alias| Effect::InnerGlow(gaussian_glow(anti_alias));
        let sized = |size, spread, anti_alias| Effect::OuterGlow(Glow { size, spread, ..gaussian_glow(anti_alias) });
        for (case, on, off) in [
            ("Linear contour", linear(true), linear(false)),
            ("Precise technique", precise(true), precise(false)),
            ("Inner Glow", inner(true), inner(false)),
            ("Size 1", sized(1.0, 0.0, true), sized(1.0, 0.0, false)),
            ("Spread 50 %", sized(10.0, 0.5, true), sized(10.0, 0.5, false)),
        ] {
            assert_eq!(shifts(&on), shifts(&off), "{case}");
        }
    }

    /// Upstream #14933: the Size 1 Inner Shadow program convolves the ¼ ½ ¼ taps the CPU's
    /// `shadow_map` applies, instead of dropping the identity width-1 blur, so both compositors
    /// build the same map. A Size 6 inner shadow still takes the tent of its own size.
    #[test]
    fn size_one_inner_shadow_convolves_the_cpus_kernel() {
        let light = GlobalLight::default();
        let Effect::DropShadow(mut s) = Effect::default_drop_shadow() else { unreachable!() };
        s.distance = 0.0;
        s.spread = 0.0;
        let mut blurs = |size: f32| {
            s.size = size;
            program(&Effect::InnerShadow(s.clone()), &light, false)
                .stages
                .into_iter()
                .filter(|st| st.kernel == Kernel::MBlur)
                .map(|st| (st.radius, st.lut.map(|l| (*l).clone()).unwrap_or_default()))
                .collect::<Vec<_>>()
        };
        let one = blurs(1.0);
        assert_eq!(one.len(), 2, "two separable passes over the Size 1 inner shadow map");
        let (r1, w1) = photocraft_compose::effects::size_one_kernel();
        for (radius, lut) in &one {
            assert_eq!(*radius, r1, "the Size 1 kernel radius");
            assert_eq!(lut.as_slice(), w1.as_slice(), "the taps the CPU map applies");
        }
        let (r6, w6) = photocraft_compose::effects::tent_kernel(6.0);
        let six = blurs(6.0);
        assert_eq!(six.len(), 2, "a Size 6 inner shadow still blurs twice");
        for (radius, lut) in &six {
            assert_eq!(*radius, r6);
            assert_eq!(lut.as_slice(), w6.as_slice(), "Size 6 stays on the tent");
        }
    }
}
