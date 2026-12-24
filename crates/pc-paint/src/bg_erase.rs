//! Background Eraser: along a stroke, sample the colour under the brush hotspot and erase pixels
//! of similar colour inside the brush to transparency.
//!
//! Colours are compared in the surface's own colour channels (RGB, CMYK, Gray, Lab… at any depth),
//! so nothing is converted through RGB; only alpha changes.

use std::collections::BinaryHeap;

use photocraft_color::{SampleType, read_sample, write_sample};
use photocraft_geom::Rect;
use photocraft_raster::{Surface, from_rgba};
use serde::{Deserialize, Serialize};

use crate::Stroke;
use crate::replace::{Compare, Limits, Sampling};
use crate::retouch::{Region, StrokeTooLarge, alpha_index, apply_dab_stroke};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct BgEraseSettings {
    pub sampling: Sampling,
    /// Which matching pixels are erased. [`Limits::FindEdges`] grades the erase over the Tolerance
    /// like [`Limits::Contiguous`] in this tool (#11904), unlike Color Replacement, where it turns
    /// the soft falloff off.
    pub limits: Limits,
    /// 0..1: how far from the sampled colour a colour is still partly erased. The distance is the
    /// largest increase plus the largest decrease over the colour channels (`dist`); an exact
    /// match is erased fully, then less the further a colour is, and colours at or beyond the
    /// Tolerance are kept (`graded_weight`). Protect Foreground Color still compares the
    /// foreground by the largest per-channel difference (`max_channel_dist`).
    pub tolerance: f32,
    /// Keep pixels that match the foreground colour.
    pub protect_foreground: bool,
    /// Straight RGBA foreground colour (for Protect Foreground Color).
    pub foreground: [f32; 4],
    /// Straight RGBA background swatch (for [`Sampling::BackgroundSwatch`]).
    pub background: [f32; 4],
}

impl Default for BgEraseSettings {
    fn default() -> Self {
        Self {
            sampling: Sampling::Continuous,
            limits: Limits::Contiguous,
            tolerance: 0.5,
            protect_foreground: false,
            foreground: [0.0, 0.0, 0.0, 1.0],
            background: [1.0; 4],
        }
    }
}

/// Colour distance of `a` from `b` over the colour channels: the largest increase plus the largest
/// decrease (#11901). Changes in the same direction count like the largest of them; changes in
/// opposite directions add up (a red-to-green edge is about twice as far as one channel alone).
/// One channel (Gray) gives the absolute difference.
fn dist(a: &[f32], b: &[f32]) -> f32 {
    let (up, down) = a.iter().zip(b).fold((0.0f32, 0.0f32), |(up, down), (x, y)| {
        let diff = x - y;
        (up.max(diff), down.max(-diff))
    });
    up + down
}

/// Distance of a pixel (colour `c`, alpha `alpha`) from the sample (colour `s`, alpha `s_alpha`):
/// the colour distance, or how far the pixel is more than twice as opaque as the sample if that is
/// larger. An opaque sample gives the colour distance alone.
fn match_dist(c: &[f32], alpha: f32, s: &[f32], s_alpha: f32) -> f32 {
    dist(c, s).max(alpha - 2.0 * s_alpha)
}

/// The largest per-channel difference of `a` from `b`: the distance Protect Foreground Color keeps
/// using (#11901 measured only the sample match; #11903 keeps the earlier measure for the
/// foreground).
fn max_channel_dist(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).fold(0.0f32, |m, (x, y)| m.max((x - y).abs()))
}

/// The match weight of one dab for a colour `d` away from the sampled colour (#11901): an exact
/// match is erased fully, then the weight falls off linearly over the whole Tolerance `tol` after
/// a short plateau `d0 = min(tol / 20, 8 levels)`, and colours at or beyond the Tolerance are kept.
/// Measured in the reference application with single clicks at Tolerance 10 to 100.
fn graded_weight(d: f32, tol: f32) -> f32 {
    if !d.is_finite() || d >= tol {
        return if d <= 0.0 { 1.0 } else { 0.0 };
    }
    let d0 = (tol / 20.0).min(8.0 / 255.0);
    if d <= d0 {
        return 1.0;
    }
    (1.0 - (d - d0) / (tol - d0)).clamp(0.0, 1.0)
}

/// `v` as the document stores it: rounded to the 8- or 16-bit levels, unchanged in 32-bit float.
/// The sampled colour is read from stored pixels, so the foreground is compared at the same
/// precision; otherwise a foreground between two levels misses its own stored colour.
fn at_sample_precision(sample: SampleType, v: f32) -> f32 {
    let mut bytes = [0u8; 4];
    write_sample(&mut bytes, sample, 0, v);
    read_sample(&bytes, sample, 0)
}

/// Erase along `stroke`. The brush opacity is ignored (Photoshop's Background Eraser has none);
/// the selection limits the effect. Returns the damaged rectangle; empty when the surface has no
/// alpha channel.
pub fn apply_background_eraser(target: &mut Surface, stroke: &Stroke, bs: &BgEraseSettings, selection: Option<&Surface>) -> Result<Rect, StrokeTooLarge> {
    apply_background_eraser_by(target, stroke, bs, None, selection)
}

/// [`apply_background_eraser`] with the colours, those of the settings included, compared through
/// `compare`.
pub fn apply_background_eraser_by(
    target: &mut Surface,
    stroke: &Stroke,
    bs: &BgEraseSettings,
    compare: Compare,
    selection: Option<&Surface>,
) -> Result<Rect, StrokeTooLarge> {
    let fmt = target.format();
    let Some(a) = alpha_index(&fmt) else { return Ok(Rect::EMPTY) };
    let nc = a;
    let tol = if bs.tolerance.is_finite() { bs.tolerance.clamp(0.0, 1.0) } else { 0.0 };
    let native = |c: [f32; 4]| -> Vec<f32> { from_rgba(&fmt, [c[0], c[1], c[2], 1.0])[..nc].to_vec() };
    let swatch = native(bs.background);
    let mut fg: Vec<f32> = native(bs.foreground).into_iter().map(|v| at_sample_precision(fmt.sample, v)).collect();
    // Turns the samples of one colour into the values to compare.
    let read = |c: &mut [f32]| {
        if let Some(f) = compare {
            c.iter_mut().enumerate().for_each(|(channel, v)| *v = f(channel, *v));
        }
    };
    read(&mut fg);
    let float = fmt.sample == SampleType::F32;
    let mut once: Option<Option<(Vec<f32>, f32)>> = None;
    let match_w = |d: f32| -> f32 { graded_weight(d, tol) };
    let mut stroke = stroke.clone();
    stroke.brush.opacity = 1.0;
    stroke.brush.erase = false;
    let mut orig: Option<Region> = None;
    apply_dab_stroke(target, &stroke, selection, false, 0, |work: &mut Region, fp| {
        let r = fp.rect.intersect(&work.rect);
        if r.is_empty() {
            return;
        }
        let orig = &*orig.get_or_insert_with(|| work.clone());
        let (cx, cy) = (fp.dab.center.x.floor() as i32, fp.dab.center.y.floor() as i32);
        // Sampling and matching use the pixels before any dab erased them. The sample is the
        // hotspot's colour and alpha.
        let hotspot = || -> Option<(Vec<f32>, f32)> {
            if !orig.rect.contains(cx, cy) {
                return None;
            }
            let p = orig.px(cx, cy);
            (p[a] > 0.0).then(|| (p[..nc].to_vec(), p[a]))
        };
        let sampled = match bs.sampling {
            Sampling::Continuous => hotspot(),
            Sampling::Once => once.get_or_insert_with(hotspot).clone(),
            Sampling::BackgroundSwatch => Some((swatch.clone(), 1.0)),
        };
        let Some((sampled, sampled_alpha)) = sampled else { return };
        let mut wanted = sampled.clone();
        read(&mut wanted);
        // The alpha comparison was measured in 8 and 16 bit without Protect Foreground Color only;
        // elsewhere the sample counts as opaque, which leaves the colour distance alone.
        let sampled_alpha = if bs.protect_foreground || float { 1.0 } else { sampled_alpha };
        let (w, h) = (r.width() as usize, r.height() as usize);
        // Which pixels the contiguous fill may pass, from the pre-stroke colours: it passes
        // through pixels this stroke already erased.
        let mut reach = vec![0.0f32; w * h];
        // Per-pixel match weight from the working copy: a pixel an earlier dab erased partly is
        // matched by its current, decontaminated colour, which is pushed away from the sampled
        // colour, so later dabs erase it again only while it is still within the Tolerance.
        let mut weight = vec![0.0f32; w * h];
        let protected = |c: &[f32]| bs.protect_foreground && max_channel_dist(c, &fg) <= tol;
        let (mut before, mut now) = (vec![0.0f32; nc], vec![0.0f32; nc]);
        for y in r.y0..r.y1 {
            for x in r.x0..r.x1 {
                if fp.at(x, y) <= 0.0 {
                    continue;
                }
                let o = orig.px(x, y);
                if o[a] <= 0.0 {
                    continue;
                }
                let i = (y - r.y0) as usize * w + (x - r.x0) as usize;
                before.copy_from_slice(&o[..nc]);
                read(&mut before);
                if !protected(&before) {
                    reach[i] = match_w(match_dist(&before, o[a], &wanted, sampled_alpha));
                }
                let c = work.px(x, y);
                now.copy_from_slice(&c[..nc]);
                read(&mut now);
                if c[a] > 0.0 && !protected(&now) {
                    weight[i] = match_w(match_dist(&now, c[a], &wanted, sampled_alpha));
                }
            }
        }
        if bs.limits != Limits::Discontiguous {
            let (sx, sy) = ((cx.clamp(r.x0, r.x1 - 1) - r.x0) as usize, (cy.clamp(r.y0, r.y1 - 1) - r.y0) as usize);
            // Contiguous erases what lies behind a partly matching pixel only as strongly as the
            // weakest pixel on the way from the tip centre. Find Edges keeps the plain connected /
            // not connected rule.
            let barrier = bs.limits == Limits::Contiguous;
            if barrier {
                strongest_paths(&mut reach, w, h, sx, sy);
            } else {
                keep_connected(&mut reach, w, h, sx, sy);
            }
            for (i, wv) in weight.iter_mut().enumerate() {
                if reach[i] <= 0.0 {
                    *wv = 0.0;
                } else if barrier && i != sy * w + sx {
                    *wv = wv.min(path_strength(&reach, w, h, i));
                }
            }
        }
        for y in r.y0..r.y1 {
            for x in r.x0..r.x1 {
                let k = fp.at(x, y) * weight[(y - r.y0) as usize * w + (x - r.x0) as usize];
                if k <= 0.0 {
                    continue;
                }
                let keep = 1.0 - k.min(1.0);
                let p = work.px_mut(x, y);
                p[a] *= keep;
                if p[a] <= 0.0 || keep <= 0.0 {
                    p.fill(0.0);
                    continue;
                }
                decontaminate(&mut p[..nc], &sampled, keep, float);
            }
        }
    })
}

/// Colour decontamination of a partly erased pixel: of the colour `c`, the share `1 - keep` the
/// dab removed was the sampled colour, so what stays is pushed away from it until compositing it
/// at `keep` over the sampled colour gives back `c`: `(c - sampled × (1 - keep)) / keep` per
/// channel, in the document's own channels. Clipped to the channel range (0..1; 32-bit float keeps
/// values above 1 it already had).
fn decontaminate(c: &mut [f32], sampled: &[f32], keep: f32, float: bool) {
    for (v, s) in c.iter_mut().zip(sampled) {
        let hi = if float { v.max(1.0) } else { 1.0 };
        let d = (*v - s * (1.0 - keep)) / keep;
        *v = if d.is_finite() { d.clamp(0.0, hi) } else { v.clamp(0.0, hi) };
    }
}

/// The 4-neighbours of pixel `i` in a `w` × `h` grid.
fn neighbours(i: usize, w: usize, h: usize) -> impl Iterator<Item = usize> {
    let (x, y) = (i % w, i / w);
    [(x > 0).then(|| i - 1), (x + 1 < w).then(|| i + 1), (y > 0).then(|| i - w), (y + 1 < h).then(|| i + w)].into_iter().flatten()
}

/// Zeroes the weights not 4-connected to `(sx, sy)` through non-zero weights.
fn keep_connected(weight: &mut [f32], w: usize, h: usize, sx: usize, sy: usize) {
    let mut keep = vec![false; w * h];
    let si = sy * w + sx;
    if weight.get(si).is_some_and(|v| *v > 0.0) {
        let mut stack = vec![si];
        keep[si] = true;
        while let Some(i) = stack.pop() {
            for j in neighbours(i, w, h) {
                if !keep[j] && weight[j] > 0.0 {
                    keep[j] = true;
                    stack.push(j);
                }
            }
        }
    }
    for (wv, k) in weight.iter_mut().zip(&keep) {
        if !k {
            *wv = 0.0;
        }
    }
}

/// Like [`keep_connected`], but each kept weight becomes the strength of the strongest path to it:
/// the largest, over all such paths, of the smallest weight on the path, its own included. The
/// start pixel itself is not a barrier: it becomes infinite, so it caps nothing.
fn strongest_paths(weight: &mut [f32], w: usize, h: usize, sx: usize, sy: usize) {
    let mut best = vec![0.0f32; w * h];
    let si = sy * w + sx;
    if weight.get(si).is_some_and(|v| *v > 0.0) {
        // Widest-path search, strongest first. Weights are non-negative, whose bit patterns sort
        // like their values (infinity too). Pixels as strong as the one being visited go on a plain
        // stack: in a large uniform area that is almost every pixel, so the heap stays small.
        let mut done = vec![false; w * h];
        let mut heap = BinaryHeap::new();
        best[si] = f32::INFINITY;
        heap.push((best[si].to_bits(), si));
        let mut stack = Vec::new();
        while let Some((bits, i)) = heap.pop() {
            if done[i] || f32::from_bits(bits) < best[i] {
                continue;
            }
            stack.push(i);
            while let Some(c) = stack.pop() {
                if done[c] {
                    continue;
                }
                done[c] = true;
                let level = best[c];
                for j in neighbours(c, w, h) {
                    let v = level.min(weight[j]);
                    if done[j] || v <= best[j] {
                        continue;
                    }
                    best[j] = v;
                    if v >= level {
                        stack.push(j);
                    } else {
                        heap.push((v.to_bits(), j));
                    }
                }
            }
        }
    }
    weight.copy_from_slice(&best);
}

/// How strongly the strongest path from the tip centre reaches pixel `i` before it: the largest
/// [`strongest_paths`] strength among its 4-neighbours (infinite for the start pixel's neighbours).
fn path_strength(strength: &[f32], w: usize, h: usize, i: usize) -> f32 {
    neighbours(i, w, h).map(|j| strength[j]).fold(0.0, f32::max)
}

#[cfg(test)]
mod graded_alpha_tests;

#[cfg(test)]
mod find_edges_tests;

#[cfg(test)]
mod decontamination_tests;

#[cfg(test)]
mod contiguous_barrier_tests;

#[cfg(test)]
mod semi_transparent_hotspot_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BrushSettings, StrokePoint};
    use photocraft_color::{ColorMode, PixelFormat, SampleType};

    #[test]
    fn one_pass_clears_the_whole_stroke_when_dabs_overlap_erased_pixels() {
        // Later dabs land their hotspot on pixels earlier dabs already erased.
        let fmt = PixelFormat::RGBA8;
        let mut s = Surface::new(fmt);
        s.fill_rect(Rect::new(0, 0, 60, 30), &from_rgba(&fmt, GREEN));
        let mut st = stroke(&[(10.0, 15.0), (50.0, 15.0)]);
        st.brush.size = 20.0;
        for sampling in [Sampling::Continuous, Sampling::Once] {
            let mut t = s.clone();
            let bs = BgEraseSettings { sampling, limits: Limits::Contiguous, ..Default::default() };
            apply_background_eraser(&mut t, &st, &bs, None).unwrap();
            // Everything within radius − 1 of the line.
            for y in 6..24 {
                for x in 10..51 {
                    assert_eq!(alpha(&t, x, y), 0.0, "{sampling:?} ({x}, {y}) left behind");
                }
            }
        }
    }

    const GREEN: [f32; 4] = [0.2, 0.6, 0.2, 1.0];
    const BLUE: [f32; 4] = [0.1, 0.1, 0.5, 1.0];

    fn setup(fmt: PixelFormat) -> Surface {
        let mut s = Surface::new(fmt);
        s.fill_rect(Rect::new(0, 0, 40, 40), &from_rgba(&fmt, GREEN));
        s.fill_rect(Rect::new(40, 0, 80, 40), &from_rgba(&fmt, BLUE));
        s
    }

    fn stroke(points: &[(f64, f64)]) -> Stroke {
        Stroke {
            brush: BrushSettings { size: 30.0, hardness: 1.0, spacing: 0.25, pressure_size: false, ..Default::default() },
            points: points.iter().map(|&(x, y)| StrokePoint::new(x, y, 1.0)).collect(),
        }
    }

    fn alpha(s: &Surface, x: i32, y: i32) -> f32 {
        s.rgba(x, y)[3]
    }

    #[test]
    fn once_erases_only_the_sampled_colour_in_every_format() {
        for mode in [ColorMode::Rgb, ColorMode::Cmyk, ColorMode::Grayscale] {
            for sample in [SampleType::U8, SampleType::U16, SampleType::F32] {
                let fmt = PixelFormat::new(mode, sample, true);
                let mut s = setup(fmt);
                let bs = BgEraseSettings { sampling: Sampling::Once, limits: Limits::Discontiguous, tolerance: 0.05, ..Default::default() };
                let d = apply_background_eraser(&mut s, &stroke(&[(20.0, 20.0), (60.0, 20.0)]), &bs, None).unwrap();
                assert!(!d.is_empty());
                assert_eq!(alpha(&s, 20, 20), 0.0, "{fmt:?} green under the hotspot erased");
                assert_eq!(alpha(&s, 45, 20), 1.0, "{fmt:?} blue kept");
                assert_eq!(alpha(&s, 20, 39), 1.0, "{fmt:?} outside the brush kept");
            }
        }
    }

    #[test]
    fn continuous_follows_the_hotspot_and_swatch_matches_background() {
        let fmt = PixelFormat::RGBA8;
        let mut s = setup(fmt);
        let bs = BgEraseSettings { sampling: Sampling::Continuous, limits: Limits::Discontiguous, tolerance: 0.05, ..Default::default() };
        apply_background_eraser(&mut s, &stroke(&[(20.0, 20.0), (60.0, 20.0)]), &bs, None).unwrap();
        assert_eq!(alpha(&s, 20, 20), 0.0);
        assert_eq!(alpha(&s, 60, 20), 0.0, "blue erased once the hotspot reached it");
        // Background swatch = blue: only blue goes, wherever the hotspot is.
        let mut t = setup(fmt);
        let bs = BgEraseSettings { sampling: Sampling::BackgroundSwatch, background: BLUE, ..bs };
        apply_background_eraser(&mut t, &stroke(&[(30.0, 20.0), (50.0, 20.0)]), &bs, None).unwrap();
        assert_eq!(alpha(&t, 30, 20), 1.0);
        assert_eq!(alpha(&t, 50, 20), 0.0);
    }

    #[test]
    fn contiguous_and_protect_foreground() {
        let fmt = PixelFormat::RGBA32F;
        let mut s = Surface::new(fmt);
        s.fill_rect(Rect::new(0, 0, 60, 40), &GREEN);
        // A blue wall separates a green island at x 30..40.
        s.fill_rect(Rect::new(26, 0, 30, 40), &BLUE);
        for (limits, island_erased) in [(Limits::Contiguous, false), (Limits::FindEdges, false), (Limits::Discontiguous, true)] {
            let mut t = s.clone();
            let bs = BgEraseSettings { sampling: Sampling::Once, limits, tolerance: 0.05, ..Default::default() };
            apply_background_eraser(&mut t, &stroke(&[(20.0, 20.0)]), &bs, None).unwrap();
            assert_eq!(alpha(&t, 31, 20) == 0.0, island_erased, "{limits:?}");
            assert_eq!(alpha(&t, 20, 20), 0.0);
        }
        // Protecting a foreground equal to the sampled colour erases nothing.
        let mut t = s.clone();
        let bs = BgEraseSettings { sampling: Sampling::Once, tolerance: 0.05, protect_foreground: true, foreground: GREEN, ..Default::default() };
        apply_background_eraser(&mut t, &stroke(&[(20.0, 20.0)]), &bs, None).unwrap();
        assert_eq!(t, s);
    }

    #[test]
    fn selection_limits_and_degenerate_inputs() {
        let fmt = PixelFormat::RGBA8;
        let mut s = setup(fmt);
        let mut sel = Surface::new(PixelFormat::GRAY8);
        sel.fill_rect(Rect::new(0, 0, 20, 40), &[1.0]);
        let bs = BgEraseSettings { sampling: Sampling::Once, limits: Limits::Discontiguous, tolerance: 0.05, ..Default::default() };
        apply_background_eraser(&mut s, &stroke(&[(20.0, 20.0)]), &bs, Some(&sel)).unwrap();
        assert_eq!(alpha(&s, 15, 20), 0.0);
        assert_eq!(alpha(&s, 25, 20), 1.0, "outside the selection kept");
        // Sampling a transparent hotspot erases nothing; NaN tolerance acts as 0; no alpha → no-op.
        let mut t = Surface::new(fmt);
        assert!(apply_background_eraser(&mut t, &stroke(&[(5.0, 5.0)]), &bs, None).unwrap().width() > 0);
        assert_eq!(t.content_bounds(), Rect::EMPTY);
        let mut u = setup(fmt);
        let nan = BgEraseSettings { tolerance: f32::NAN, ..bs.clone() };
        apply_background_eraser(&mut u, &stroke(&[(20.0, 20.0)]), &nan, None).unwrap();
        assert_eq!(alpha(&u, 20, 20), 0.0, "exact match still erased at tolerance 0");
        let mut g = Surface::new(PixelFormat::GRAY8);
        assert!(apply_background_eraser(&mut g, &stroke(&[(5.0, 5.0)]), &bs, None).unwrap().is_empty());
    }

    /// Mid grey 0.5 lies between two 8-bit (and 16-bit) levels and is stored one level up. A
    /// foreground set to it must still protect its own stored colour, even at Tolerance 0.
    #[test]
    fn the_foreground_is_matched_at_the_documents_precision() {
        let grey = [0.5, 0.5, 0.5, 1.0];
        for mode in [ColorMode::Rgb, ColorMode::Grayscale] {
            for sample in [SampleType::U8, SampleType::U16, SampleType::F32] {
                let fmt = PixelFormat::new(mode, sample, true);
                let bs = BgEraseSettings { sampling: Sampling::Once, tolerance: 0.0, protect_foreground: true, foreground: grey, ..Default::default() };
                let mut s = Surface::new(fmt);
                s.fill_rect(Rect::new(0, 0, 200, 100), &from_rgba(&fmt, grey));
                let t = s.clone();
                apply_background_eraser(&mut s, &stroke(&[(50.0, 50.0), (150.0, 50.0)]), &bs, None).unwrap();
                assert_eq!(s, t, "{fmt:?}: a foreground stored as the sample erases nothing");
            }
        }
    }
}
