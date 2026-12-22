//! Generic dab-driven stroke machinery for the retouching tools (Clone Stamp, Healing Brush, Spot
//! Healing, Dodge/Burn/Sponge, Blur/Sharpen, Smudge, History Brush).
//!
//! Two stroke shapes cover every retouching tool:
//!
//! * **Accumulate, then composite** ([`stroke_coverage`] + [`apply_coverage`]): the stroke's dabs build
//!   up one coverage map (flow builds up, capped at 1), and a *paint image* computed once from the
//!   pre-stroke state (a cloned source, a healed patch, an earlier history state…) is composited
//!   through it at the stroke's opacity. Pixels painted earlier in the same stroke are never re-sampled.
//! * **Sequential dabs** ([`apply_dab_stroke`]): each dab edits a working copy in place (so dab *n*
//!   sees the result of dab *n − 1*, as Dodge, Blur or Smudge need), and the finished working copy is
//!   mixed back at the stroke's opacity.
//!
//! All pixel data here is the surface's *native* channels as normalised `f32` (any depth, any colour
//! model); colour-space-specific work happens in the callbacks.

use photocraft_color::{BlendMode, PixelFormat};
use photocraft_geom::{Rect, TILE_SIZE};
use photocraft_raster::{Surface, from_rgba_into, to_rgba};

use crate::{Dab, Stroke, dabs};

/// A rectangle of native-channel pixels (`rect.width() × rect.height() × ch` floats, row-major).
#[derive(Clone, Debug, PartialEq)]
pub struct Region {
    pub rect: Rect,
    pub ch: usize,
    pub data: Vec<f32>,
}

impl Region {
    /// A zeroed region.
    pub fn new(rect: Rect, ch: usize) -> Self {
        Self { rect, ch, data: vec![0.0; rect.width() as usize * rect.height() as usize * ch] }
    }
    /// Read `rect` from a surface.
    pub fn read(s: &Surface, rect: Rect) -> Self {
        Self { rect, ch: s.channels(), data: s.read_region(rect) }
    }
    pub fn width(&self) -> usize {
        self.rect.width() as usize
    }
    pub fn height(&self) -> usize {
        self.rect.height() as usize
    }
    /// Pixel index of document coordinate `(x, y)` (must lie inside `rect`).
    #[inline]
    pub fn index(&self, x: i32, y: i32) -> usize {
        (y - self.rect.y0) as usize * self.width() + (x - self.rect.x0) as usize
    }
    #[inline]
    pub fn px(&self, x: i32, y: i32) -> &[f32] {
        let i = self.index(x, y) * self.ch;
        &self.data[i..i + self.ch]
    }
    #[inline]
    pub fn px_mut(&mut self, x: i32, y: i32) -> &mut [f32] {
        let i = self.index(x, y) * self.ch;
        let n = self.ch;
        &mut self.data[i..i + n]
    }
    /// Copy of the sub-rectangle `r` (clipped to this region).
    pub fn crop(&self, r: Rect) -> Region {
        let r = r.intersect(&self.rect);
        let mut out = Region::new(r, self.ch);
        let (w, n) = (r.width() as usize, self.ch);
        for y in r.y0..r.y1 {
            let s = self.index(r.x0, y) * n;
            let d = (y - r.y0) as usize * w * n;
            out.data[d..d + w * n].copy_from_slice(&self.data[s..s + w * n]);
        }
        out
    }
    /// Write this region into a surface.
    pub fn write(&self, s: &mut Surface) {
        s.write_region(self.rect, &self.data);
    }
}

/// One dab's footprint: coverage (hardness falloff × dab alpha) over its bounding rectangle.
#[derive(Clone, Debug, PartialEq)]
pub struct Footprint {
    pub dab: Dab,
    /// Position of the dab in the stroke (0 = first).
    pub index: usize,
    pub rect: Rect,
    /// `rect.width() × rect.height()` coverage values in 0..1 (already multiplied by flow/pressure).
    pub cov: Vec<f32>,
}

impl Footprint {
    #[inline]
    pub fn at(&self, x: i32, y: i32) -> f32 {
        self.cov[(y - self.rect.y0) as usize * self.rect.width() as usize + (x - self.rect.x0) as usize]
    }
}

/// Bounding rectangle of a dab (1 px of anti-aliasing slack included).
pub fn dab_rect(d: &Dab) -> Rect {
    crate::render::rect_around(d, d.radius)
}

/// Accumulated coverage of a whole stroke: dabs build up (`c ← c + d·(ceil − c)`, "flow"), capped at
/// each dab's opacity ceiling; stroke-level masks (dual brush, texture) applied. Returns the stroke
/// bounds and `width × height` coverage values. Uses the full brush engine (tips and dynamics).
pub fn stroke_coverage(stroke: &Stroke) -> (Rect, Vec<f32>) {
    let mut r = crate::StrokeRenderer::new(&stroke.brush, None, 1.0);
    r.push(&stroke.points);
    r.finish();
    r.dense_coverage()
}

/// [`stroke_coverage`] that admits the **rendered** extent before it is made dense: `None` when the
/// stroke covers more than `max_pixels`.
///
/// Two gates, because the precise one cannot come first. The stroke's points are checked against
/// the budget before anything is drawn: their box is a lower bound on where the dabs land, so a
/// stroke already too wide there cannot fit however it renders. Only then is it rendered, and the
/// bounds read from the tiles, after tips, dynamics and scattering have placed every dab, so the
/// decision is made on the stroke's real extent rather than on an estimate. Only then is the
/// `width × height` buffer allocated.
///
/// Rendering is tiled and holds only the tiles the dabs touch, but that is not the same as cheap:
/// a two-point stroke spanning the accepted coordinate range fills 93,754 of them, 1.5 GB, which
/// is why the cheap gate exists at all.
pub fn stroke_coverage_within(stroke: &Stroke, max_pixels: u64) -> Option<(Rect, Vec<f32>)> {
    // Rendering is what the budget is for, so it cannot be the first thing that happens: the
    // tiles are built by `push` and held until the dense buffer is made, and a two-point stroke
    // spanning the accepted coordinate range fills 93,754 of them (1.5 GB) before the check
    // below ever runs. The points' own box is a lower bound on where the dabs land, so a stroke
    // already too wide at its points cannot fit however it renders, and can be refused without
    // rendering at all. Loose on purpose: it only has to catch the absurd ones.
    if points_extent(stroke) > max_pixels {
        return None;
    }
    let mut r = crate::StrokeRenderer::new(&stroke.brush, None, 1.0);
    r.push(&stroke.points);
    r.finish();
    let b = r.bounds();
    if u64::from(b.width()).saturating_mul(u64::from(b.height())) > max_pixels {
        return None;
    }
    Some(r.dense_coverage())
}

/// Pixels the stroke's own points span, as a lower bound on the extent its dabs will cover.
///
/// A dab is centred on the path through the points, and scattering and a dual brush only move
/// dabs further out, so the rendered extent contains this box whenever anything is drawn at all.
/// An empty stroke spans nothing. Saturating throughout: the points are input-derived and may be
/// far apart, and this must answer rather than overflow.
fn points_extent(stroke: &Stroke) -> u64 {
    let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
    for p in &stroke.points {
        if !p.x.is_finite() || !p.y.is_finite() {
            continue;
        }
        (x0, y0) = (x0.min(p.x), y0.min(p.y));
        (x1, y1) = (x1.max(p.x), y1.max(p.y));
    }
    if x1 < x0 || y1 < y0 {
        return 0;
    }
    // `as` on an out-of-range or non-finite f64 saturates, which is the answer wanted here.
    let side = |lo: f64, hi: f64| (hi - lo).max(0.0).ceil().min(u64::MAX as f64) as u64;
    side(x0, x1).saturating_mul(side(y0, y1))
}

/// Index of the alpha channel, if the format has one.
#[inline]
pub fn alpha_index(fmt: &PixelFormat) -> Option<usize> {
    fmt.alpha.then(|| fmt.mode.color_channels())
}

/// Normal-mode "source over destination" at coverage `k`, in native channels (colour channels are
/// channel-agnostic, so this works for RGB, Gray, CMYK, Lab… at any depth).
#[inline]
pub fn over_native(fmt: &PixelFormat, dst: &mut [f32], src: &[f32], k: f32, lock_transparency: bool) {
    match alpha_index(fmt) {
        Some(a) => {
            let (da, sa) = (dst[a], src[a] * k);
            let oa = sa + da * (1.0 - sa);
            if oa > 0.0 {
                for c in 0..a {
                    dst[c] = (src[c] * sa + dst[c] * da * (1.0 - sa)) / oa;
                }
            }
            if !lock_transparency {
                dst[a] = oa;
            }
        }
        None => {
            for c in 0..dst.len() {
                dst[c] += (src[c] - dst[c]) * k;
            }
        }
    }
}

/// Composite a paint image through a coverage map onto `target`.
///
/// `paint` must cover `rect`; `cov` has one value per pixel of `rect`. The per-pixel weight is
/// `cov × opacity × selection`. Non-normal blend modes composite in straight RGBA (W3C formula).
#[allow(clippy::too_many_arguments)]
pub fn apply_coverage(
    target: &mut Surface,
    rect: Rect,
    cov: &[f32],
    opacity: f32,
    selection: Option<&Surface>,
    lock_transparency: bool,
    paint: &Region,
    blend: BlendMode,
) -> Rect {
    composite_coverage(target, rect, cov, opacity, selection, lock_transparency, paint, blend, false)
}

/// [`apply_coverage`] for the History Brush (#14701): in Normal mode the paint image *replaces*
/// the pixels at the per-pixel weight (a premultiplied mix, alpha included), so a transparent
/// source pixel clears what is there instead of leaving it under the restored pixels. Other
/// modes, locked transparency and targets without alpha composite as [`apply_coverage`] does.
#[allow(clippy::too_many_arguments, reason = "the arguments of apply_coverage, which it stands in for")]
pub fn restore_coverage(
    target: &mut Surface,
    rect: Rect,
    cov: &[f32],
    opacity: f32,
    selection: Option<&Surface>,
    lock_transparency: bool,
    paint: &Region,
    blend: BlendMode,
) -> Rect {
    composite_coverage(target, rect, cov, opacity, selection, lock_transparency, paint, blend, true)
}

#[allow(clippy::too_many_arguments, reason = "apply_coverage's arguments and the replace switch")]
fn composite_coverage(
    target: &mut Surface,
    rect: Rect,
    cov: &[f32],
    opacity: f32,
    selection: Option<&Surface>,
    lock_transparency: bool,
    paint: &Region,
    blend: BlendMode,
    replace: bool,
) -> Rect {
    if rect.is_empty() {
        return Rect::EMPTY;
    }
    let fmt = target.format();
    let n = fmt.channels();
    let mut region = target.read_region(rect);
    let w = rect.width() as usize;
    let a = alpha_index(&fmt);
    for (i, c) in cov.iter().enumerate() {
        let x = rect.x0 + (i % w) as i32;
        let y = rect.y0 + (i / w) as i32;
        let sel = selection.map_or(1.0, |s| s.sample_channel(x, y, 0));
        let k = (c * opacity * sel).min(1.0);
        if k <= 0.0 {
            continue;
        }
        let px = &mut region[i * n..(i + 1) * n];
        if lock_transparency && a.is_some_and(|a| px[a] <= 0.0) {
            continue;
        }
        let src = paint.px(x, y);
        if blend == BlendMode::Normal {
            match a {
                Some(a) if replace && !lock_transparency => mix_premultiplied(px, src, a, k),
                _ => over_native(&fmt, px, src, k, lock_transparency),
            }
        } else {
            let d = to_rgba(&fmt, px);
            let s = to_rgba(&fmt, src);
            let mut o = photocraft_color::blend::composite(blend, d, s, k);
            if lock_transparency {
                o[3] = d[3];
            }
            let mut enc = [0.0f32; 8];
            from_rgba_into(&fmt, o, &mut enc);
            px.copy_from_slice(&enc[..n]);
        }
    }
    target.write_region(rect, &region);
    rect
}

/// Run a sequential-dab stroke: `effect(work, footprint)` edits the working copy for each dab in
/// order; the result is mixed back at `stroke.brush.opacity × selection`.
///
/// The working copy covers the stroke bounds grown by `halo` pixels so neighbourhood effects (blur,
/// sharpen) can read around each dab; only the stroke bounds are written back. With
/// `lock_transparency`, alpha is preserved. Returns the damaged rectangle, or [`StrokeTooLarge`]
/// when the working copy would not fit the budget (nothing is painted).
pub fn apply_dab_stroke(
    target: &mut Surface,
    stroke: &Stroke,
    selection: Option<&Surface>,
    lock_transparency: bool,
    halo: i32,
    mut effect: impl FnMut(&mut Region, &Footprint),
) -> Result<Rect, StrokeTooLarge> {
    let ds = dabs(stroke);
    if ds.is_empty() {
        return Ok(Rect::EMPTY);
    }
    let ctx = crate::BrushContext::new(&stroke.brush);
    let bounds = ds.iter().fold(Rect::EMPTY, |r, d| r.union(&ctx.dab_rect(d, false)));
    let outer = Rect::new(bounds.x0.saturating_sub(halo), bounds.y0.saturating_sub(halo), bounds.x1.saturating_add(halo), bounds.y1.saturating_add(halo));
    // The working copy is dense over the whole stroke rectangle, so two distant dabs ask for the
    // area between them. Refuse before reading it.
    if !fits_dab_stroke_budget(outer, target.channels()) {
        return Err(StrokeTooLarge);
    }
    let mut work = Region::read(target, outer);
    for (i, d) in ds.iter().enumerate() {
        effect(&mut work, &ctx.footprint(d, i));
    }
    mix_back(target, &work, bounds, stroke.brush.opacity.clamp(0.0, 1.0), selection, lock_transparency);
    Ok(bounds)
}

/// Mix `work` into `target` over `rect` at `opacity × selection`. `target` still holds the
/// pre-stroke pixels, so they are read back one tile row at a time instead of being kept in a
/// second dense copy, and every tile is read and written once.
fn mix_back(target: &mut Surface, work: &Region, rect: Rect, opacity: f32, selection: Option<&Surface>, lock_transparency: bool) {
    let a = alpha_index(&target.format());
    let n = target.channels();
    let w = rect.width() as usize;
    let mut band = Vec::new();
    let mut sel = vec![1.0f32; w];
    let mut y0 = rect.y0;
    while y0 < rect.y1 {
        let y1 = (y0.div_euclid(TILE_SIZE) + 1).saturating_mul(TILE_SIZE).min(rect.y1);
        let rows = Rect::new(rect.x0, y0, rect.x1, y1);
        target.read_region_into(rows, &mut band);
        for y in y0..y1 {
            if let Some(s) = selection {
                s.sample_row_strided(y, rect.x0, 1, 0, &mut sel);
            }
            let start = (y - y0) as usize * w * n;
            let row = &mut band[start..start + w * n];
            for ((x, o), s) in (rect.x0..rect.x1).zip(row.chunks_exact_mut(n)).zip(&sel) {
                let k = opacity * s;
                if k <= 0.0 {
                    continue;
                }
                let wv = work.px(x, y);
                match a {
                    // Alpha changes: mix premultiplied, so colour under transparent pixels doesn't bleed in.
                    Some(a) if !lock_transparency => mix_premultiplied(o, wv, a, k),
                    _ => {
                        for c in 0..n {
                            if lock_transparency && Some(c) == a {
                                continue;
                            }
                            o[c] += (wv[c] - o[c]) * k;
                        }
                    }
                }
            }
        }
        target.write_region(rows, &band);
        y0 = y1;
    }
}

/// A sequential-dab stroke whose dense working copy would exceed the memory budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StrokeTooLarge;

impl std::fmt::Display for StrokeTooLarge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("stroke too large")
    }
}

impl std::error::Error for StrokeTooLarge {}

/// Size limit of a sequential-dab stroke, in bytes of three dense `f32` planes over the grown stroke
/// rectangle. The stroke holds one such plane, so its real use stays well below this.
const MAX_DAB_STROKE_BYTES: u64 = if cfg!(target_pointer_width = "64") { 4 << 30 } else { 1 << 30 };

/// Whether a stroke over `outer` with `channels` channels is within [`MAX_DAB_STROKE_BYTES`].
fn fits_dab_stroke_budget(outer: Rect, channels: usize) -> bool {
    u64::from(outer.width())
        .checked_mul(u64::from(outer.height()))
        .and_then(|px| px.checked_mul(channels as u64)?.checked_mul(3 * size_of::<f32>() as u64))
        .is_some_and(|b| b <= MAX_DAB_STROKE_BYTES)
}

/// `dst ← lerp(dst, src, k)` in premultiplied space (straight in, straight out; `a` = alpha index).
/// Where the result is fully transparent the colour is mixed straight, so it stays defined.
#[inline]
pub fn mix_premultiplied(dst: &mut [f32], src: &[f32], a: usize, k: f32) {
    let (Some(&da), Some(&sa)) = (dst.get(a), src.get(a)) else { return };
    // Weighted, not `d + (s - d) * k`: at k = 1 the destination drops out exactly, even for
    // large 32-bit values (or a tiny alpha next to 1) where the difference would round away the source.
    let oa = da * (1.0 - k) + sa * k;
    for (c, (d, s)) in dst.iter_mut().zip(src).enumerate() {
        if c == a {
            continue;
        }
        *d = if oa > 0.0 { (*d * da * (1.0 - k) + *s * sa * k) / oa } else { *d * (1.0 - k) + *s * k };
    }
    if let Some(d) = dst.get_mut(a) {
        *d = oa;
    }
}

/// Smudge state: a colour buffer carried from dab to dab (centred on the dab), which is laid down at
/// `strength` and then re-picks-up the pixels under the dab. Use with [`apply_dab_stroke`].
#[derive(Clone, Debug)]
pub struct Smudge {
    /// 0..1: how much carried colour each dab lays down (and keeps).
    pub strength: f32,
    /// Finger painting: start the stroke with this native-channel colour instead of the pixels under
    /// the first dab.
    pub finger: Option<Vec<f32>>,
    /// 0..1: how much of the carried colour each dab lays down (`strength` unless stepped finely).
    deposit: f32,
    radius: i32,
    /// Alpha channel index: when set, the carried colour is premultiplied, so smudging into or out
    /// of transparency never drags in the (meaningless) colour of transparent pixels.
    alpha: Option<usize>,
    /// Carried colour (premultiplied when `alpha` is set).
    carry: Option<Vec<f32>>,
}

impl Smudge {
    pub fn new(strength: f32, finger: Option<Vec<f32>>, max_brush_size: f32) -> Self {
        let strength = strength.clamp(0.0, 1.0);
        Self { strength, deposit: strength, finger, radius: (max_brush_size / 2.0).ceil() as i32 + 2, alpha: None, carry: None }
    }

    /// local-image: dabs `f` times as dense as the spacing the strength was set for (smudging in
    /// fine steps, as Compositor does, so pick-ups don't show as ribs). The carried colour then
    /// decays per *distance* as before (`keep = strengthᶠ`) and each dab lays down less, so the
    /// ~1/f times as many overlapping dabs add up to the same (`1 − (1 − strength)ᶠ`).
    pub fn fine_steps(mut self, f: f32) -> Self {
        let f = f.clamp(1e-3, 1.0);
        self.deposit = 1.0 - (1.0 - self.strength).powf(f);
        self.strength = self.strength.powf(f);
        self
    }

    /// Mix in premultiplied space using alpha channel `a` (the format's [`alpha_index`]).
    pub fn with_alpha(mut self, a: Option<usize>) -> Self {
        self.alpha = a;
        self
    }

    /// Apply one dab to the working copy.
    pub fn dab(&mut self, work: &mut Region, fp: &Footprint) {
        let (r, n) = (self.radius, work.ch);
        if n == 0 {
            return;
        }
        let side = (2 * r + 1) as usize;
        let (cx, cy) = (fp.dab.center.x.floor() as i32, fp.dab.center.y.floor() as i32);
        // Document position of pick-up square index `q` about `c`, saturating at the i32 range.
        let at = |c: i32, q: usize| c.saturating_add(q as i32 - r);
        let wr = work.rect;
        let alpha = self.alpha.filter(|a| *a < n);
        let clamp_px = |work: &Region, x: i32, y: i32| -> Vec<f32> {
            let mut v = work.px(x.clamp(wr.x0, wr.x1 - 1), y.clamp(wr.y0, wr.y1 - 1)).to_vec();
            premultiply(&mut v, alpha);
            v
        };
        let carry = self.carry.get_or_insert_with(|| {
            let mut c = vec![0.0f32; side * side * n];
            for qy in 0..side {
                for qx in 0..side {
                    let v = match &self.finger {
                        Some(f) => {
                            let mut f = f.clone();
                            f.resize(n, 1.0);
                            premultiply(&mut f, alpha);
                            f
                        }
                        None => clamp_px(work, at(cx, qx), at(cy, qy)),
                    };
                    c[(qy * side + qx) * n..(qy * side + qx + 1) * n].copy_from_slice(&v[..n]);
                }
            }
            c
        });
        // Lay down the carried colour.
        for y in fp.rect.y0.max(wr.y0)..fp.rect.y1.min(wr.y1) {
            for x in fp.rect.x0.max(wr.x0)..fp.rect.x1.min(wr.x1) {
                let k = fp.at(x, y) * self.deposit;
                let (qx, qy) = (i64::from(x) - i64::from(cx) + i64::from(r), i64::from(y) - i64::from(cy) + i64::from(r));
                if k <= 0.0 || qx < 0 || qy < 0 || qx >= side as i64 || qy >= side as i64 {
                    continue;
                }
                let q = (qy as usize * side + qx as usize) * n;
                let px = work.px_mut(x, y);
                match alpha {
                    Some(a) => {
                        // Back to straight for the mix (premultiplied lerp towards the carried colour).
                        let ca = carry[q + a];
                        let mut buf = [0.0f32; 16];
                        let m = n.min(buf.len());
                        buf[..m].copy_from_slice(&carry[q..q + m]);
                        let src = &mut buf[..m];
                        if ca > 1e-6 {
                            for (c, v) in src.iter_mut().enumerate() {
                                if c != a {
                                    *v /= ca;
                                }
                            }
                        }
                        mix_premultiplied(px, src, a, k);
                    }
                    None => {
                        for c in 0..n {
                            px[c] += (carry[q + c] - px[c]) * k;
                        }
                    }
                }
            }
        }
        // Pick up: the carried colour keeps `strength` of itself.
        let keep = self.strength;
        for qy in 0..side {
            for qx in 0..side {
                let (x, y) = (at(cx, qx), at(cy, qy));
                if !wr.contains(x, y) {
                    continue;
                }
                let q = (qy * side + qx) * n;
                let px = work.px(x, y);
                let pa = alpha.map_or(1.0, |a| px[a]);
                for c in 0..n {
                    let v = if alpha.is_some_and(|a| a != c) { px[c] * pa } else { px[c] };
                    carry[q + c] = carry[q + c] * keep + v * (1.0 - keep);
                }
            }
        }
    }
}

/// Premultiply a straight pixel in place (no-op without alpha).
fn premultiply(px: &mut [f32], alpha: Option<usize>) {
    let Some(pa) = alpha.and_then(|a| px.get(a).copied()) else { return };
    for (c, v) in px.iter_mut().enumerate() {
        if Some(c) != alpha {
            *v *= pa;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BrushSettings, StrokePoint};

    fn stroke(points: &[(f64, f64)], size: f32, hardness: f32) -> Stroke {
        Stroke {
            brush: BrushSettings { size, hardness, spacing: 0.25, pressure_size: false, ..Default::default() },
            points: points.iter().map(|&(x, y)| StrokePoint::new(x, y, 1.0)).collect(),
        }
    }

    #[test]
    fn coverage_matches_apply_stroke_bounds() {
        let st = stroke(&[(10.0, 10.0), (40.0, 12.0)], 8.0, 1.0);
        let (r, cov) = stroke_coverage(&st);
        assert!(r.contains(10, 10) && r.contains(40, 12));
        let w = r.width() as usize;
        assert!((cov[(10 - r.y0) as usize * w + (25 - r.x0) as usize] - 1.0).abs() < 1e-6);
        assert!(cov.iter().all(|c| (0.0..=1.0).contains(c)));
    }

    #[test]
    fn coverage_composite_copies_exactly_at_full_hardness() {
        for fmt in [PixelFormat::RGBA8, PixelFormat::RGBA16, PixelFormat::RGBA32F, PixelFormat::CMYKA8, PixelFormat::GRAYA8] {
            let mut s = Surface::new(fmt);
            s.fill_rect(
                Rect::new(0, 0, 64, 64),
                &vec![0.2; fmt.channels()].iter().enumerate().map(|(i, v)| if i + 1 == fmt.channels() { 1.0 } else { *v }).collect::<Vec<_>>(),
            );
            let st = stroke(&[(20.0, 20.0)], 10.0, 1.0);
            let (r, cov) = stroke_coverage(&st);
            let mut paint = Region::new(r, fmt.channels());
            let n = fmt.channels();
            paint.data.iter_mut().enumerate().for_each(|(i, v)| *v = if fmt.alpha && i % n == n - 1 { 1.0 } else { 0.8 });
            apply_coverage(&mut s, r, &cov, 1.0, None, false, &paint, BlendMode::Normal);
            let p = s.pixel(20, 20);
            assert!(p[..n - 1].iter().all(|v| (v - 0.8).abs() < 1e-2) && p[n - 1] == 1.0, "{fmt:?} {p:?}");
            assert!((s.pixel(40, 40)[0] - 0.2).abs() < 1e-2);
        }
    }

    /// A region without channels is left alone: no carry is built for it.
    #[test]
    fn smudge_leaves_a_zero_channel_region_alone() {
        let mut s = Surface::new(PixelFormat::RGBA8);
        s.fill_rect(Rect::new(0, 0, 60, 40), &[1.0, 1.0, 1.0, 1.0]);
        let st = stroke(&[(20.0, 20.0), (40.0, 20.0)], 12.0, 1.0);
        let mut sm = Smudge::new(0.8, None, 12.0);
        let mut calls = 0;
        apply_dab_stroke(&mut s, &st, None, false, 0, |w, fp| {
            let mut empty = Region::new(w.rect, 0);
            sm.dab(&mut empty, fp);
            assert!(empty.data.is_empty() && sm.carry.is_none(), "no carry is built for zero channels");
            calls += 1;
        })
        .unwrap();
        assert!(calls > 0);
    }

    /// A dab at the edge of the coordinate range smudges without overflowing its pick-up square.
    #[test]
    fn smudge_at_an_extreme_coordinate_does_not_overflow() {
        let mut s = Surface::new(PixelFormat::RGBA8);
        let x = f64::from(i32::MAX) - 2.0;
        s.fill_rect(Rect::new(i32::MAX - 40, 0, i32::MAX, 40), &[1.0, 0.0, 0.0, 1.0]);
        let st = stroke(&[(x, 20.0)], 12.0, 1.0);
        let mut sm = Smudge::new(0.8, None, 12.0);
        apply_dab_stroke(&mut s, &st, None, false, 0, |w, fp| sm.dab(w, fp)).unwrap();
        assert!(sm.carry.is_some());
    }

    #[test]
    fn a_dab_stroke_between_distant_points_is_refused_before_reading() {
        assert!(fits_dab_stroke_budget(Rect::new(0, 0, 4096, 4096), 4));
        assert!(!fits_dab_stroke_budget(Rect::new(0, 0, 300_000, 300_000), 1));
        assert!(!fits_dab_stroke_budget(Rect::new(i32::MIN, i32::MIN, i32::MAX, i32::MAX), usize::MAX));
        // Two small dabs 40000 px apart on both axes: a 1.6 Gpx working rectangle.
        let mut s = Surface::new(PixelFormat::GRAY8);
        let st = stroke(&[(0.0, 0.0), (40_000.0, 40_000.0)], 6.0, 1.0);
        let mut called = false;
        assert_eq!(apply_dab_stroke(&mut s, &st, None, false, 2, |_, _| called = true), Err(StrokeTooLarge));
        assert!(!called);
    }

    #[test]
    fn dab_stroke_runs_sequentially_and_respects_selection() {
        let mut s = Surface::new(PixelFormat::GRAY8);
        let mut sel = Surface::new(PixelFormat::GRAY8);
        sel.fill_rect(Rect::new(0, 0, 30, 100), &[1.0]);
        let st = stroke(&[(10.0, 10.0), (50.0, 10.0)], 6.0, 1.0);
        let mut seen = Vec::new();
        apply_dab_stroke(&mut s, &st, Some(&sel), false, 2, |work, fp| {
            seen.push(fp.index);
            for y in fp.rect.y0..fp.rect.y1 {
                for x in fp.rect.x0..fp.rect.x1 {
                    if fp.at(x, y) > 0.5 {
                        work.px_mut(x, y)[0] += 0.1;
                    }
                }
            }
        })
        .unwrap();
        assert!(seen.windows(2).all(|w| w[1] == w[0] + 1));
        assert!(s.pixel(20, 10)[0] > 0.1, "dabs accumulate");
        assert_eq!(s.pixel(40, 10)[0], 0.0, "outside the selection untouched");
    }

    /// [`apply_dab_stroke`] with the original, working and mixed pixels each in a dense plane.
    fn three_plane_dab_stroke(
        target: &mut Surface,
        stroke: &Stroke,
        selection: Option<&Surface>,
        lock: bool,
        halo: i32,
        mut effect: impl FnMut(&mut Region, &Footprint),
    ) -> Rect {
        let ctx = crate::BrushContext::new(&stroke.brush);
        let ds = dabs(stroke);
        let bounds = ds.iter().fold(Rect::EMPTY, |r, d| r.union(&ctx.dab_rect(d, false)));
        let orig = Region::read(target, bounds.inflate(halo));
        let mut work = orig.clone();
        for (i, d) in ds.iter().enumerate() {
            effect(&mut work, &ctx.footprint(d, i));
        }
        let a = alpha_index(&target.format());
        let mut out = orig.crop(bounds);
        for y in bounds.y0..bounds.y1 {
            for x in bounds.x0..bounds.x1 {
                let k = stroke.brush.opacity * selection.map_or(1.0, |s| s.sample_channel(x, y, 0));
                if k <= 0.0 {
                    continue;
                }
                let (wv, o) = (work.px(x, y), out.px_mut(x, y));
                match a {
                    Some(a) if !lock => mix_premultiplied(o, wv, a, k),
                    _ => {
                        for c in (0..o.len()).filter(|c| !(lock && Some(*c) == a)) {
                            o[c] += (wv[c] - o[c]) * k;
                        }
                    }
                }
            }
        }
        out.write(target);
        bounds
    }

    /// The stroke crosses tile rows and columns at negative coordinates, over painted and missing
    /// tiles (whose default pixel is not zero), under a graded selection with missing tiles.
    #[test]
    fn dab_stroke_mixes_back_the_same_bits_as_dense_planes() {
        let mut st = stroke(&[(-20.0, -20.0), (30.0, 270.0)], 12.0, 0.5);
        let mut sel = Surface::new(PixelFormat::GRAY8);
        let sel_rect = Rect::new(-40, -40, 60, 200);
        let grades: Vec<f32> =
            (sel_rect.y0..sel_rect.y1).flat_map(|y| (sel_rect.x0..sel_rect.x1).map(move |x| (x * 3 + y * 5).rem_euclid(17) as f32 / 16.0)).collect();
        sel.write_region(sel_rect, &grades);
        let invert = |work: &mut Region, fp: &Footprint| {
            for y in fp.rect.y0..fp.rect.y1 {
                for x in fp.rect.x0..fp.rect.x1 {
                    let k = fp.at(x, y);
                    work.px_mut(x, y).iter_mut().for_each(|v| *v += (1.0 - 2.0 * *v) * k);
                }
            }
        };
        for fmt in [PixelFormat::RGBA8, PixelFormat::RGBA16, PixelFormat::RGBA32F, PixelFormat::CMYKA8, PixelFormat::GRAY8] {
            let n = fmt.channels() as i32;
            let mut base = Surface::with_default(fmt, &vec![0.25; fmt.channels()]);
            let painted = Rect::new(-40, -40, 60, 250);
            let px: Vec<f32> = (painted.y0..painted.y1)
                .flat_map(|y| (painted.x0..painted.x1).flat_map(move |x| (0..n).map(move |c| (x * 7 + y * 13 + c * 31).rem_euclid(101) as f32 / 100.0)))
                .collect();
            base.write_region(painted, &px);
            for (opacity, selection, lock) in [(1.0, None, false), (0.6, None, true), (0.6, Some(&sel), false), (0.6, Some(&sel), true)] {
                st.brush.opacity = opacity;
                let (mut want, mut got) = (base.clone(), base.clone());
                let bounds = three_plane_dab_stroke(&mut want, &st, selection, lock, 3, invert);
                assert!(bounds.x0 < 0 && bounds.x1 > 0 && bounds.y0 < 0 && bounds.y1 > 256, "{bounds:?} crosses tiles");
                assert_eq!(apply_dab_stroke(&mut got, &st, selection, lock, 3, invert), Ok(bounds));
                assert_ne!(got, base, "the stroke painted");
                let bits = |s: &Surface| s.read_region(bounds.inflate(2)).iter().map(|v| v.to_bits()).collect::<Vec<_>>();
                assert_eq!(bits(&got), bits(&want), "{fmt:?} opacity {opacity} selection {} lock {lock}", selection.is_some());
            }
        }
    }

    #[test]
    fn smudge_drags_colour_along_the_stroke() {
        for fmt in [PixelFormat::RGBA8, PixelFormat::RGBA16, PixelFormat::RGBA32F] {
            let mut s = Surface::new(fmt);
            s.fill_rect(Rect::new(0, 0, 100, 40), &[1.0, 1.0, 1.0, 1.0]);
            s.fill_rect(Rect::new(0, 0, 30, 40), &[1.0, 0.0, 0.0, 1.0]);
            let st = stroke(&[(20.0, 20.0), (70.0, 20.0)], 12.0, 1.0);
            let mut sm = Smudge::new(0.8, None, 12.0);
            apply_dab_stroke(&mut s, &st, None, false, 0, |w, fp| sm.dab(w, fp)).unwrap();
            // Red dragged to the right of the edge, fading with distance.
            let g = |x| s.pixel(x, 20)[1];
            assert!(g(35) < 0.5, "{fmt:?} {}", g(35));
            assert!(g(35) < g(60), "{fmt:?}");
            assert_eq!(s.pixel(35, 35)[1], 1.0, "off-stroke untouched");
            // Finger painting starts with the given colour.
            let mut s2 = Surface::new(fmt);
            s2.fill_rect(Rect::new(0, 0, 100, 40), &[1.0, 1.0, 1.0, 1.0]);
            let mut fg = Smudge::new(0.8, Some(vec![0.0, 0.0, 1.0, 1.0]), 12.0);
            apply_dab_stroke(&mut s2, &st, None, false, 0, |w, fp| fg.dab(w, fp)).unwrap();
            assert!(s2.pixel(22, 20)[0] < 0.5);
        }
    }

    #[test]
    fn smudge_into_transparency_leaves_no_dark_fringe() {
        // #207: straight mixing dragged the black of transparent pixels into the colour.
        for fmt in [PixelFormat::RGBA8, PixelFormat::RGBA16, PixelFormat::RGBA32F] {
            let mut s = Surface::new(fmt);
            s.fill_rect(Rect::new(0, 0, 30, 40), &[1.0, 0.8, 0.0, 1.0]);
            let st = stroke(&[(20.0, 20.0), (70.0, 20.0)], 12.0, 0.5);
            let mut sm = Smudge::new(0.8, None, 12.0).with_alpha(Some(3));
            apply_dab_stroke(&mut s, &st, None, false, 0, |w, fp| sm.dab(w, fp)).unwrap();
            let mut smudged = 0;
            for x in 30..80 {
                for y in 14..27 {
                    let p = s.rgba(x, y);
                    if p[3] > 0.02 {
                        smudged += 1;
                        assert!(p[0] > 0.97 && (p[1] - 0.8).abs() < 0.03, "{fmt:?} ({x},{y}): {p:?} darkened");
                    }
                }
            }
            assert!(smudged > 50, "{fmt:?}: colour was dragged into the transparent area");
            // And at partial opacity the mix back is premultiplied too.
            let mut s = Surface::new(fmt);
            s.fill_rect(Rect::new(0, 0, 30, 40), &[1.0, 0.8, 0.0, 1.0]);
            let mut st = st.clone();
            st.brush.opacity = 0.5;
            let mut sm = Smudge::new(0.8, None, 12.0).with_alpha(Some(3));
            apply_dab_stroke(&mut s, &st, None, false, 0, |w, fp| sm.dab(w, fp)).unwrap();
            let p = s.rgba(34, 20);
            assert!(p[3] > 0.02 && p[0] > 0.97, "{fmt:?}: {p:?}");
        }
    }

    #[test]
    fn premultiplied_mix_ignores_colour_of_transparent_pixels() {
        let mut d = [0.0, 0.0, 0.0, 0.0];
        mix_premultiplied(&mut d, &[1.0, 0.5, 0.0, 1.0], 3, 0.25);
        assert_eq!(d, [1.0, 0.5, 0.0, 0.25]);
        let mut d = [0.2, 0.2, 0.2, 1.0];
        mix_premultiplied(&mut d, &[0.0, 0.0, 0.0, 0.0], 3, 1.0);
        assert_eq!(d[3], 0.0);
        // Out-of-range alpha index: untouched, no panic.
        let mut d = [0.5, 0.5];
        mix_premultiplied(&mut d, &[1.0, 1.0], 7, 0.5);
        assert_eq!(d, [0.5, 0.5]);
    }

    #[test]
    fn premultiplied_mix_at_full_weight_keeps_the_source_exactly() {
        let mut d = [67_108_864.0, 0.0, 0.0, 1.0];
        mix_premultiplied(&mut d, &[1.0, 0.0, 0.0, 1.0], 3, 1.0);
        assert_eq!(d, [1.0, 0.0, 0.0, 1.0]);
    }

    #[test]
    fn premultiplied_mix_keeps_colour_at_tiny_alpha() {
        // Half of a barely-there 32-bit red over transparent black is still that red, not half of it.
        let mut d = [0.0, 0.0, 0.0, 0.0];
        mix_premultiplied(&mut d, &[1.0e6, 0.0, 0.0, 5.0e-7], 3, 0.5);
        assert_eq!(d, [1.0e6, 0.0, 0.0, 2.5e-7]);
    }

    #[test]
    fn premultiplied_mix_at_full_weight_keeps_a_tiny_source_alpha() {
        let mut d = [0.0, 0.0, 0.0, 1.0];
        mix_premultiplied(&mut d, &[1.0, 0.0, 0.0, 1.0e-8], 3, 1.0);
        assert_eq!(d, [1.0, 0.0, 0.0, 1.0e-8]);
    }
}

#[cfg(test)]
mod extent_tests {
    use super::*;
    use crate::{BrushSettings, StrokePoint};

    fn stroke(points: &[(f64, f64)]) -> Stroke {
        Stroke {
            brush: BrushSettings { pressure_size: false, spacing: 0.25, ..Default::default() },
            points: points.iter().map(|&(x, y)| StrokePoint::new(x, y, 1.0)).collect(),
        }
    }

    #[test]
    fn the_points_span_is_measured_without_overflowing() {
        assert_eq!(points_extent(&stroke(&[])), 0, "nothing spans nothing");
        assert_eq!(points_extent(&stroke(&[(5.0, 5.0)])), 0, "one point has no area");
        assert_eq!(points_extent(&stroke(&[(0.0, 0.0), (10.0, 4.0)])), 40);
        assert_eq!(points_extent(&stroke(&[(10.0, 4.0), (0.0, 0.0)])), 40, "order does not matter");
        // A fractional span is rounded up, so the bound never reads smaller than the pixels.
        assert_eq!(points_extent(&stroke(&[(0.0, 0.0), (10.5, 4.5)])), 55);
        // Input-derived and hostile: the far corners of the accepted range, and non-finite
        // values, answer instead of overflowing or panicking.
        assert_eq!(points_extent(&stroke(&[(-1e6, -1e6), (1e6, 1e6)])), 4_000_000_000_000);
        assert_eq!(points_extent(&stroke(&[(f64::MIN, f64::MIN), (f64::MAX, f64::MAX)])), u64::MAX);
        assert_eq!(points_extent(&stroke(&[(f64::NAN, 0.0), (f64::INFINITY, 1.0), (0.0, 0.0), (3.0, 2.0)])), 6);
        assert_eq!(points_extent(&stroke(&[(f64::NAN, f64::NAN)])), 0, "no finite point is no span");
    }

    /// #4961 follow-up: a stroke whose points already span more than the budget is refused
    /// before anything is rendered. Rendering it first builds the tiles the budget exists to
    /// prevent: measured at 93,754 tiles holding 1.5 GB for this very stroke.
    #[test]
    fn a_stroke_wider_than_the_budget_is_refused_without_rendering() {
        let huge = stroke(&[(-1e6, -1e6), (1e6, 1e6)]);
        assert!(points_extent(&huge) > 4_000_000_000);
        let started = std::time::Instant::now();
        assert!(stroke_coverage_within(&huge, 67_108_864).is_none());
        // Rendering this stroke takes seconds and gigabytes; refusing it takes neither. The
        // bound is loose (whole seconds) so a slow machine cannot make this flaky.
        assert!(started.elapsed() < std::time::Duration::from_secs(2), "it was rendered after all: {:?}", started.elapsed());
    }

    #[test]
    fn a_stroke_inside_the_budget_still_renders_its_real_extent() {
        let s = stroke(&[(0.0, 0.0), (40.0, 0.0)]);
        let (bounds, cov) = stroke_coverage_within(&s, 67_108_864).expect("a small stroke fits");
        assert!(bounds.width() > 40 && bounds.height() > 0, "the dabs reach past the points: {bounds:?}");
        assert_eq!(cov.len(), bounds.width() as usize * bounds.height() as usize);
        assert!(cov.iter().any(|&c| c > 0.0), "something was drawn");
        // The precise check still has the last word: the rendered extent is wider than the
        // points, so a budget between the two refuses even though the points would pass.
        let points_only = points_extent(&s);
        let rendered = u64::from(bounds.width()) * u64::from(bounds.height());
        assert!(rendered > points_only, "the rendered box is the larger one: {rendered} vs {points_only}");
        assert!(stroke_coverage_within(&s, rendered - 1).is_none(), "the post-render check still decides");
        assert!(stroke_coverage_within(&s, rendered).is_some(), "and admits the exact extent");
    }
}
