//! Scene-linear Clone spots and the source-based renderer for Heal / Remove spots.
//!
//! New automatic heals are background jobs stored as patches. Source-based Heal / Remove spots
//! (with a source position, e.g. imported Camera Raw `crs:RetouchAreas` and Camera Raw Filter
//! spots) use the same patch/Poisson backend through a bounded region adapter.
//! Clone keeps its original feathered copy renderer and automatic-source APIs.

use li_raster::{RgbFrame, par_rows};
use lightcraft_develop::{Spot, SpotMode};
use lightcraft_geom::Point;

use crate::geometry::Frame;

#[inline]
fn smooth(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Most a spot's size counts for, in long edges: a size read from a sidecar isn't held to the
/// slider's range, and one far past the picture (or infinite) made the radius, the blur it heals
/// with and the patch it reads from unbounded. Two long edges cover the whole frame from anywhere
/// in it.
const MAX_SPOT_SIZE: f64 = 2.0;

/// A spot's radius in output pixels, `ppl` output pixels to the long edge: at least a pixel (a
/// size that is not a number too), at most [`MAX_SPOT_SIZE`] long edges.
fn radius_px(size: f64, ppl: f64) -> f64 {
    let size = if size.is_nan() { 0.0 } else { size.min(MAX_SPOT_SIZE) };
    (size * ppl).max(1.0)
}

/// A spot's feather as 0..1: a hard edge for one that is not a number.
fn feather_unit(feather: f64) -> f32 {
    if feather.is_nan() { 0.0 } else { (feather / 100.0).clamp(0.0, 1.0) as f32 }
}

/// Samples of `img` on an annulus (24 angles x inner/mid/outer radius); `None` for one that falls outside the image.
fn ring_samples(img: &RgbFrame, c: (f32, f32), r0: f32, r1: f32) -> impl Iterator<Item = Option<[f32; 3]>> {
    (0..24).flat_map(move |i| {
        let a = i as f32 / 24.0 * std::f32::consts::TAU;
        [r0, (r0 + r1) / 2.0, r1].map(|rr| {
            let (x, y) = (c.0 + a.cos() * rr, c.1 + a.sin() * rr);
            let outside = x < 0.0 || y < 0.0 || x >= img.width as f32 || y >= img.height as f32;
            (!outside).then(|| img.sample_bilinear(x, y))
        })
    })
}

/// [`ring_samples`], `None` when any falls outside the image.
fn ring_stats(img: &RgbFrame, c: (f32, f32), r0: f32, r1: f32) -> Option<Vec<[f32; 3]>> {
    ring_samples(img, c, r0, r1).collect()
}

/// Mismatch of the source's surroundings against the target's ring samples `a`.
fn score(img: &RgbFrame, a: &[[f32; 3]], source: (f32, f32), r: f32) -> f32 {
    let Some(b) = ring_stats(img, source, r * 1.05, r * 1.6) else { return f32::MAX };
    // also compare the inside of the source against the target's surroundings (texture continuity)
    let inside = ring_stats(img, source, r * 0.2, r * 0.9);
    let mut s = 0.0;
    for (p, q) in a.iter().zip(&b) {
        for c in 0..3 {
            let (u, v) = (p[c].max(0.0).sqrt(), q[c].max(0.0).sqrt());
            s += (u - v) * (u - v);
        }
    }
    if let Some(ins) = inside {
        let mean_a: f32 = a.iter().map(|p| p[1].max(0.0).sqrt()).sum::<f32>() / a.len() as f32;
        let var: f32 = ins.iter().map(|p| (p[1].max(0.0).sqrt() - mean_a).powi(2)).sum::<f32>() / ins.len() as f32;
        s += var * a.len() as f32 * 0.5;
    }
    s
}

/// [`score`] over the samples that lie inside the image for both target and source, as a mean so that fewer samples
/// don't score better; `f32::MAX` when they share none. For spots whose own surroundings the photo's edge cuts off.
fn score_partial(img: &RgbFrame, target: (f32, f32), source: (f32, f32), r: f32) -> f32 {
    let (mut sum, mut mean_a, mut n) = (0.0f32, 0.0f32, 0usize);
    for (p, q) in ring_samples(img, target, r * 1.05, r * 1.6).zip(ring_samples(img, source, r * 1.05, r * 1.6)) {
        let (Some(p), Some(q)) = (p, q) else { continue };
        for c in 0..3 {
            let (u, v) = (p[c].max(0.0).sqrt(), q[c].max(0.0).sqrt());
            sum += (u - v) * (u - v);
        }
        mean_a += p[1].max(0.0).sqrt();
        n += 1;
    }
    if n == 0 {
        return f32::MAX;
    }
    mean_a /= n as f32;
    let mut s = sum / n as f32;
    let inside: Vec<f32> = ring_samples(img, source, r * 0.2, r * 0.9).flatten().map(|p| p[1].max(0.0).sqrt()).collect();
    if !inside.is_empty() {
        s += inside.iter().map(|g| (g - mean_a).powi(2)).sum::<f32>() / inside.len() as f32 * 0.5;
    }
    s
}

/// The source offsets (output pixels) tried for a spot of radius `r`: 16 directions on each of three rings.
fn candidates(r: f32) -> impl Iterator<Item = (f32, f32)> {
    [2.4f32, 3.2, 4.2].into_iter().flat_map(move |ring| {
        (0..16).map(move |i| {
            let ang = i as f32 / 16.0 * std::f32::consts::TAU;
            (ang.cos() * r * ring, ang.sin() * r * ring)
        })
    })
}

/// The most dabs of a stroke a source is scored on.
const SCORED_DABS: usize = 16;
/// The most points a stroke's path is sampled at to find where a source overlaps it.
const PATH_SAMPLES: usize = 256;

fn distance(a: (f32, f32), b: (f32, f32)) -> f32 {
    ((a.0 - b.0).powi(2) + (a.1 - b.1).powi(2)).sqrt()
}

/// The path through `dabs` as points at most half a radius apart along it (fewer, further apart, for a path longer
/// than [`PATH_SAMPLES`] half radii), so its cost stays bounded however many dabs it has.
fn path_samples(dabs: &[(f32, f32)], r: f32) -> Vec<(f32, f32)> {
    let len: f32 = dabs.windows(2).map(|w| distance(w[0], w[1])).sum();
    let n = ((len / (r * 0.5)).ceil() as usize).clamp(1, PATH_SAMPLES - 1);
    let step = len / n as f32;
    let mut out: Vec<(f32, f32)> = dabs.first().copied().into_iter().collect();
    let (mut walked, mut next) = (0.0f32, step);
    for w in dabs.windows(2) {
        let seg = distance(w[0], w[1]);
        while out.len() <= n && next <= walked + seg && seg > 0.0 {
            let f = (next - walked) / seg;
            out.push((w[0].0 + (w[1].0 - w[0].0) * f, w[0].1 + (w[1].1 - w[0].1) * f));
            next += step;
        }
        walked += seg;
    }
    // rounding can leave the end short of the last step
    if out.len() <= n {
        out.extend(dabs.last());
    }
    out
}

/// Whether `path` shifted by `d` comes within two radii of `path` (its segments, so a path sampled sparsely still
/// counts as the line it is).
fn overlaps_itself(path: &[(f32, f32)], d: (f32, f32), r: f32) -> bool {
    let to_segment = |p: (f32, f32), a: (f32, f32), b: (f32, f32)| {
        let (vx, vy) = (b.0 - a.0, b.1 - a.1);
        let len2 = vx * vx + vy * vy;
        let t = if len2 > 0.0 { (((p.0 - a.0) * vx + (p.1 - a.1) * vy) / len2).clamp(0.0, 1.0) } else { 0.0 };
        distance(p, (a.0 + vx * t, a.1 + vy * t))
    };
    path.iter().any(|q| path.windows(2).any(|w| to_segment((q.0 + d.0, q.1 + d.1), w[0], w[1]) < 2.0 * r))
}

/// The source offsets tried for a stroke too long for the rings around its first point to clear it: 16 directions at
/// its extent (the furthest `path` gets from its first point) plus 2.4 and plus 4.2 radii.
fn far_candidates(r: f32, path: &[(f32, f32)]) -> impl Iterator<Item = (f32, f32)> {
    let first = path.first().copied().unwrap_or_default();
    let extent = path.iter().map(|p| distance(*p, first)).fold(0.0f32, f32::max);
    [2.4f32, 4.2].into_iter().flat_map(move |ring| {
        (0..16).map(move |i| {
            let ang = i as f32 / 16.0 * std::f32::consts::TAU;
            (ang.cos() * (extent + r * ring), ang.sin() * (extent + r * ring))
        })
    })
}

/// The one of `offsets` that keeps the stroke two radii off itself (`path`: [`path_samples`] of its `dabs`) and
/// matches best, on average over up to [`SCORED_DABS`] dabs spread along it (the first and the last among them).
fn best_along_stroke(
    img: &RgbFrame,
    r: f32,
    dabs: &[(f32, f32)],
    path: &[(f32, f32)],
    offsets: impl Iterator<Item = (f32, f32)>,
) -> Option<(f32, f32)> {
    let m = dabs.len().min(SCORED_DABS);
    let scored: Vec<(f32, f32)> = (0..m).map(|k| dabs[k * (dabs.len() - 1) / (m - 1).max(1)]).collect();
    offsets
        .filter(|d| !overlaps_itself(path, *d, r))
        .filter_map(|d| {
            let scores: Vec<f32> = scored.iter().map(|p| score_partial(img, *p, (p.0 + d.0, p.1 + d.1), r)).filter(|s| *s < f32::MAX).collect();
            (!scores.is_empty()).then(|| (scores.iter().sum::<f32>() / scores.len() as f32, d))
        })
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, d)| d)
}

/// Candidate source offsets (output pixels) for a spot of radius `r` at `target`, best first
/// (candidates reaching outside the image are left out).
pub fn ranked_sources(img: &RgbFrame, target: (f32, f32), r: f32) -> Vec<(f32, f32)> {
    // the target's ring is the same for every candidate: sample it once
    let Some(a) = ring_stats(img, target, r * 1.05, r * 1.6) else { return Vec::new() };
    // (48 candidates x ~150 samples: too little work to be worth the thread hand-off)
    let mut cand: Vec<(f32, (f32, f32))> =
        candidates(r).map(|d| (score(img, &a, (target.0 + d.0, target.1 + d.1), r), d)).filter(|c| c.0 < f32::MAX).collect();
    cand.sort_by(|a, b| a.0.total_cmp(&b.0));
    cand.into_iter().map(|(_, d)| d).collect()
}

/// Pick a source offset (in output pixels) for a remove/heal spot.
pub fn auto_source(img: &RgbFrame, target: (f32, f32), r: f32) -> (f32, f32) {
    ranked_sources(img, target, r).first().copied().unwrap_or((r * 2.5, 0.0))
}

/// A source offset (normalized, as [`Spot::source_offset`]) for `spot` on `src` developed with
/// `s`: the best match, or with `avoid` (the current offset) the best one at least a spot radius
/// away from it ("refresh source"). Unlike [`auto_source`], which a saved Clone spot without a source renders with, this
/// takes the whole stroke into account: the source stays inside the photo where it can, keeps off the stroke's own
/// path, and is matched along the stroke, not only at its start. `None` when no candidate has even its centre inside
/// the photo.
///
/// The candidates are scored on the photo with `s`'s AI removals and heals composited
/// ([`crate::patches::apply_spots`]), so a source is never taken from what one of them removed.
/// (This only picks the offset a new spot stores; renders are unaffected.)
pub fn pick_source(
    src: &RgbFrame,
    info: &crate::SourceInfo,
    s: &lightcraft_develop::DevelopSettings,
    spot: &Spot,
    avoid: Option<Point>,
) -> Option<Point> {
    let frame = crate::frame_for(src, info, s, true);
    let (w, h) = frame.fit(512, 512);
    if w == 0 || h == 0 {
        return None;
    }
    let mut img = frame.sample(src, w, h);
    crate::patches::apply_spots(&mut img, &s.spots, &frame);
    let (to_out, to_norm) = (frame.norm_to_out(w, h), frame.out_to_norm(w, h));
    let pts: Vec<Point> = spot.points.iter().map(|p| to_out.apply(*p)).collect();
    let first = *pts.first()?;
    if !pts.iter().all(|p| p.x.is_finite() && p.y.is_finite()) {
        return None;
    }
    let r = radius_px(spot.size, frame.px_per_long(w)) as f32;
    let avoid = avoid.map(|o| {
        let (a, b) = (to_out.apply(Point::new(0.0, 0.0)), to_out.apply(o));
        ((b.x - a.x) as f32, (b.y - a.y) as f32)
    });
    let far = |d: &(f32, f32)| avoid.is_none_or(|a| ((d.0 - a.0).powi(2) + (d.1 - a.1).powi(2)).sqrt() > r);
    let offset = |d: (f32, f32)| {
        let (n0, n1) = (to_norm.apply(first), to_norm.apply(Point::new(first.x + d.0 as f64, first.y + d.1 as f64)));
        Point::new(n1.x - n0.x, n1.y - n0.y)
    };
    // the box the stroke writes, clipped to the photo
    let (pw, ph, pr) = (w as f64, h as f64, r as f64);
    let (mut x0, mut y0, mut x1, mut y1) = (pw, ph, 0.0f64, 0.0f64);
    for p in &pts {
        (x0, y0, x1, y1) = (x0.min(p.x - pr), y0.min(p.y - pr), x1.max(p.x + pr), y1.max(p.y + pr));
    }
    let (x0, y0, x1, y1) = (x0.max(0.0), y0.max(0.0), x1.min(pw), y1.min(ph));
    if x0 >= x1 || y0 >= y1 {
        return None;
    }
    // how far that box moved by `d` passes a side of the photo (moved along a side, `d`'s rounding doesn't count)
    let overrun = |d: &(f32, f32)| {
        let (dx, dy) = (d.0 as f64, d.1 as f64);
        let over = (-(x0 + dx)).max(-(y0 + dy)).max(x1 + dx - pw).max(y1 + dy - ph);
        if over < 1e-3 { 0.0 } else { over }
    };
    let fits = |d: &(f32, f32)| far(d) && overrun(d) == 0.0;
    if pts.len() > 1 {
        let dabs: Vec<(f32, f32)> = pts.iter().map(|p| (p.x as f32, p.y as f32)).collect();
        let path = path_samples(&dabs, r);
        let along = best_along_stroke(&img, r, &dabs, &path, candidates(r).filter(fits))
            .or_else(|| best_along_stroke(&img, r, &dabs, &path, far_candidates(r, &path).filter(fits)));
        if let Some(d) = along {
            return Some(offset(d));
        }
    }
    if let Some(d) = ranked_sources(&img, (first.x as f32, first.y as f32), r).into_iter().find(fits) {
        return Some(offset(d));
    }
    // Near an edge: the candidate that passes the photo least, then matches best on what both it and the target have
    // inside.
    let in_photo = |x: f64, y: f64| x >= 0.0 && y >= 0.0 && x < pw && y < ph;
    let at = pts.iter().find(|p| in_photo(p.x, p.y)).unwrap_or(&first);
    let target = (at.x as f32, at.y as f32);
    candidates(r)
        .filter(|d| far(d) && in_photo(at.x + d.0 as f64, at.y + d.1 as f64))
        .map(|d| (overrun(&d), score_partial(&img, target, (target.0 + d.0, target.1 + d.1), r), d))
        .min_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)))
        .map(|(_, _, d)| offset(d))
}

/// Apply all spots to `img` (output resolution). `ppl` = output pixels per long-edge unit.
pub fn apply(img: &mut RgbFrame, spots: &[Spot], frame: &Frame, ppl: f64) {
    // (AI removals are composited from their stored patches: `crate::patches`)
    let mut active = spots.iter().filter(|s| !s.is_ai() && s.opacity > 0.0).peekable();
    if active.peek().is_none() {
        return;
    }
    let (w, h) = (img.width, img.height);
    let to_out = frame.norm_to_out(w, h);
    // Every spot reads its source and the tones it heals into from the image as it was before any spot, so none
    // copies what another one wrote. It is blended onto the current image, so overlapping spots keep the earlier
    // corrections.
    let original = img.clone();
    for spot in active {
        let r = radius_px(spot.size, ppl) as f32;
        let pts: Vec<(f32, f32)> = spot
            .points
            .iter()
            .map(|p| {
                let q = to_out.apply(*p);
                (q.x as f32, q.y as f32)
            })
            .collect();
        let Some(&first) = pts.first() else { continue };
        if spot.mode != SpotMode::Clone {
            apply_source_heal(img, &original, spot, &pts, r, to_out);
            continue;
        }
        let offset = match spot.source_offset {
            Some(o) => {
                let a = to_out.apply(Point::new(0.0, 0.0));
                let b = to_out.apply(o);
                ((b.x - a.x) as f32, (b.y - a.y) as f32)
            }
            None => auto_source(&original, first, r),
        };
        // Bounding box of the stroke.
        let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for p in &pts {
            x0 = x0.min(p.0 - r);
            y0 = y0.min(p.1 - r);
            x1 = x1.max(p.0 + r);
            y1 = y1.max(p.1 + r);
        }
        let pad = r;
        let (bx0, by0) = (((x0 - pad).floor().max(0.0)) as usize, ((y0 - pad).floor().max(0.0)) as usize);
        let (bx1, by1) = (((x1 + pad).ceil() as usize).min(w), ((y1 + pad).ceil() as usize).min(h));
        if bx1 <= bx0 || by1 <= by0 {
            continue;
        }
        let (bw, bh) = (bx1 - bx0, by1 - by0);
        let feather = feather_unit(spot.feather);
        let opacity = (spot.opacity / 100.0).clamp(0.0, 1.0) as f32;
        // per pixel of the box: [stroke alpha, source r, g, b]
        let mut asrc = vec![[0.0f32; 4]; bw * bh];
        par_rows(&mut asrc, bw, |y, row| {
            let py = (by0 + y) as f32 + 0.5;
            for (x, px4) in row.iter_mut().enumerate() {
                let px = (bx0 + x) as f32 + 0.5;
                let d = pts.iter().map(|p| ((px - p.0).powi(2) + (py - p.1).powi(2)).sqrt()).fold(f32::MAX, f32::min);
                let inner = r * (1.0 - feather * 0.8);
                let s = original.sample_bilinear(px + offset.0, py + offset.1);
                *px4 = [(1.0 - smooth(inner, r, d)) * opacity, s[0], s[1], s[2]];
            }
        });
        par_rows(&mut img.data[by0 * w..by1 * w], w, |y, row| {
            for x in 0..bw {
                let i = y * bw + x;
                let a = asrc[i][0];
                if a <= 0.0 {
                    continue;
                }
                let v = [asrc[i][1], asrc[i][2], asrc[i][3]];
                let t = row[bx0 + x];
                row[bx0 + x] = [t[0] + (v[0] - t[0]) * a, t[1] + (v[1] - t[1]) * a, t[2] + (v[2] - t[2]) * a].map(|c| c.max(0.0));
            }
        });
    }
}

/// An inclusive-exclusive pixel box.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PxBox {
    pub x0: usize,
    pub y0: usize,
    pub x1: usize,
    pub y1: usize,
}

impl PxBox {
    pub fn width(&self) -> usize {
        self.x1 - self.x0
    }
    pub fn height(&self) -> usize {
        self.y1 - self.y0
    }
}

/// Dilate a `w × h` mask by `r` pixels (square structuring element, separable).
fn dilate(w: usize, h: usize, m: &[bool], r: usize) -> Vec<bool> {
    let mut tmp = vec![false; w * h];
    for y in 0..h {
        for x in (0..w).filter(|x| m[y * w + x]) {
            tmp[y * w + x.saturating_sub(r)..y * w + (x + r + 1).min(w)].fill(true);
        }
    }
    let mut out = vec![false; w * h];
    for y in 0..h {
        for x in (0..w).filter(|x| tmp[y * w + x]) {
            for yy in y.saturating_sub(r)..(y + r + 1).min(h) {
                out[yy * w + x] = true;
            }
        }
    }
    out
}

/// Content-aware healing of `cov` (the stroke's coverage) in `pixels` (`w × h`, linear, the
/// source's space), as Compositing's Spot Healing Brush does it: PatchMatch completion of the
/// stroke from the texture around it, then a Poisson seamless blend into the surroundings. Works
/// through a perceptual encoding (the area's bright end at 1, a 2.2 gamma) so the patch search
/// weighs shadows as the eye does. Returns the region healed (as it was away from the stroke).
pub fn heal_patch(
    pixels: &[[f32; 3]],
    w: usize,
    h: usize,
    cov: &[f32],
    seed: u64,
    interrupt: &lightcraft_sysmem::jobs::Interrupt<'_>,
) -> Result<(Vec<[f32; 3]>, Vec<f32>), lightcraft_sysmem::jobs::Cancelled> {
    heal_patch_from(pixels, w, h, cov, seed, None, interrupt)
}

/// As [`heal_patch`], with a user-selected source supplying the texture instead of PatchMatch.
/// Both paths use the same perceptual encoding, domain and Poisson solve.
fn heal_patch_from(
    pixels: &[[f32; 3]],
    w: usize,
    h: usize,
    cov: &[f32],
    seed: u64,
    source: Option<&[[f32; 3]]>,
    interrupt: &lightcraft_sysmem::jobs::Interrupt<'_>,
) -> Result<(Vec<[f32; 3]>, Vec<f32>), lightcraft_sysmem::jobs::Cancelled> {
    interrupt.check()?;
    use photocraft_algo::inpaint::{CompleteParams, complete_with};
    use photocraft_algo::poisson;
    const GAMMA: f32 = 2.2;
    let Some(hb) = bbox(cov, w, h) else { return Ok((pixels.to_vec(), vec![0.; pixels.len()])) };
    let hole: Vec<bool> = cov.iter().map(|c| *c > COVERAGE_THRESHOLD).collect();
    // the encoding: the area's 99th percentile at 1
    let mut peak: Vec<f32> = pixels.iter().map(|p| p[0].max(p[1]).max(p[2])).filter(|v| v.is_finite()).collect();
    let k = if peak.is_empty() {
        1.0
    } else {
        let i = ((peak.len() - 1) as f32 * 0.99) as usize;
        let (_, p99, _) = peak.select_nth_unstable_by(i, f32::total_cmp);
        1.0 / p99.max(1e-6)
    };
    let img: Vec<f32> = pixels.iter().flat_map(|p| p.map(|v| if v.is_finite() { (v.max(0.0) * k).powf(1.0 / GAMMA) } else { 0.0 })).collect();
    // fill a slightly larger domain than the blend's, so the blend's border carries filled values
    // that differ from the surroundings: that mismatch is what the membrane corrects
    let domain = dilate(w, h, &hole, 2);
    let blend = dilate(w, h, &hole, 1);
    let params = CompleteParams { seed, ..CompleteParams::default() };
    let filled = match source {
        Some(source) => source.iter().flat_map(|p| p.map(|v| if v.is_finite() { (v.max(0.0) * k).powf(1.0 / GAMMA) } else { 0.0 })).collect(),
        None => complete_with(w, h, 3, &img, &domain, &params, interrupt)?.unwrap_or_else(|| poisson::membrane_fill(w, h, 3, &img, &domain)),
    };
    interrupt.check()?;
    // the seamless clone over the stroke's box (with a border of known pixels around it)
    let r = inflate(hb, 2, w, h);
    let (cw, ch) = (r.width(), r.height());
    let crop = |src: &[f32]| -> Vec<f32> { (r.y0..r.y1).flat_map(|y| src[(y * w + r.x0) * 3..(y * w + r.x1) * 3].iter().copied()).collect() };
    let mask: Vec<bool> = (r.y0..r.y1).flat_map(|y| blend[y * w + r.x0..y * w + r.x1].iter().copied()).collect();
    let healed = poisson::seamless_clone(cw, ch, 3, &crop(&filled), &crop(&img), &mask);
    let mut out = pixels.to_vec();
    for y in 0..ch {
        for x in 0..cw {
            if mask[y * cw + x] {
                let j = (y * cw + x) * 3;
                out[(r.y0 + y) * w + r.x0 + x] = [0, 1, 2].map(|c| healed[j + c].max(0.0).powf(GAMMA) / k);
            }
        }
    }
    interrupt.check()?;
    // A hard mask blends over the dilated region the solve fills; a feathered brush blends with
    // its own coverage, so its edge stays soft.
    let alpha = if cov.iter().any(|c| *c > 0.0 && *c < 1.0) {
        cov.iter().map(|c| c.clamp(0.0, 1.0)).collect()
    } else {
        blend.into_iter().map(|covered| if covered { 1.0 } else { 0.0 }).collect()
    };
    Ok((out, alpha))
}

const COVERAGE_THRESHOLD: f32 = 0.004;

/// The box of coverage above a trace, `None` when there is none.
pub fn bbox(cov: &[f32], w: usize, h: usize) -> Option<PxBox> {
    let (mut x0, mut y0, mut x1, mut y1) = (usize::MAX, usize::MAX, 0, 0);
    for y in 0..h {
        for x in 0..w {
            if cov[y * w + x] > COVERAGE_THRESHOLD {
                (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x + 1), y1.max(y + 1));
            }
        }
    }
    (x1 > x0 && y1 > y0).then_some(PxBox { x0, y0, x1, y1 })
}

/// `b` grown by `m` on every side, within the image.
pub fn inflate(b: PxBox, m: usize, w: usize, h: usize) -> PxBox {
    PxBox { x0: b.x0.saturating_sub(m), y0: b.y0.saturating_sub(m), x1: (b.x1 + m).min(w), y1: (b.y1 + m).min(h) }
}

/// Source-based spots keep their coordinates, source pin, feather and opacity. The work is
/// restricted to the stroke plus three diameters of context, just like the background worker.
/// Healed from `original` (the image before any spot) and blended onto `img`.
fn apply_source_heal(img: &mut RgbFrame, original: &RgbFrame, spot: &Spot, pts: &[(f32, f32)], r: f32, to_out: lightcraft_geom::Affine) {
    let margin = (r * 6.0).ceil().clamp(48.0, 600.0);
    let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for &(x, y) in pts {
        (x0, y0, x1, y1) = (x0.min(x - r - margin), y0.min(y - r - margin), x1.max(x + r + margin), y1.max(y + r + margin));
    }
    let (bx, by) = (x0.floor().max(0.0) as usize, y0.floor().max(0.0) as usize);
    let (ex, ey) = ((x1.ceil().max(0.0) as usize).min(img.width), (y1.ceil().max(0.0) as usize).min(img.height));
    if ex <= bx || ey <= by {
        return;
    }
    let (w, h) = (ex - bx, ey - by);
    let pixels: Vec<_> = (0..w * h).map(|i| original.get(bx + i % w, by + i / w)).collect();
    let inner = r * (1.0 - feather_unit(spot.feather) * 0.8);
    let cov: Vec<_> = (0..w * h)
        .map(|i| {
            let (x, y) = ((bx + i % w) as f32 + 0.5, (by + i / w) as f32 + 0.5);
            let d = pts.iter().map(|p| ((x - p.0).powi(2) + (y - p.1).powi(2)).sqrt()).fold(f32::MAX, f32::min);
            1.0 - smooth(inner, r, d)
        })
        .collect();
    let source = spot.source_offset.map(|offset| {
        let (a, b) = (to_out.apply(Point::new(0.0, 0.0)), to_out.apply(offset));
        (0..w * h)
            .map(|i| original.sample_bilinear((bx + i % w) as f32 + 0.5 + (b.x - a.x) as f32, (by + i / w) as f32 + 0.5 + (b.y - a.y) as f32))
            .collect::<Vec<_>>()
    });
    let Ok((out, _)) = heal_patch_from(&pixels, w, h, &cov, 1, source.as_deref(), &lightcraft_sysmem::jobs::Interrupt::NONE) else { return };
    let opacity = (spot.opacity / 100.0).clamp(0.0, 1.0) as f32;
    for (i, p) in out.iter().enumerate() {
        let a = cov[i] * opacity;
        if a > 0.0 {
            let (x, y) = (bx + i % w, by + i / w);
            let t = img.get(x, y);
            img.set(x, y, std::array::from_fn(|c| (t[c] + (p[c] - t[c]) * a).max(0.0)));
        }
    }
}

#[cfg(test)]
/// Sequential Clone renderer and source ranking: the parallel ones must match them bit for bit.
mod reference {
    use super::*;
    /// Samples of `img` on an annulus (24 angles x inner/mid/outer radius).
    fn ring_stats(img: &RgbFrame, c: (f32, f32), r0: f32, r1: f32) -> Option<Vec<[f32; 3]>> {
        let mut out = Vec::new();
        let n = 24;
        for i in 0..n {
            let a = i as f32 / n as f32 * std::f32::consts::TAU;
            for rr in [r0, (r0 + r1) / 2.0, r1] {
                let (x, y) = (c.0 + a.cos() * rr, c.1 + a.sin() * rr);
                if x < 0.0 || y < 0.0 || x >= img.width as f32 || y >= img.height as f32 {
                    return None;
                }
                out.push(img.sample_bilinear(x, y));
            }
        }
        Some(out)
    }

    fn score(img: &RgbFrame, target: (f32, f32), source: (f32, f32), r: f32) -> f32 {
        let (Some(a), Some(b)) = (ring_stats(img, target, r * 1.05, r * 1.6), ring_stats(img, source, r * 1.05, r * 1.6)) else { return f32::MAX };
        // also compare the inside of the source against the target's surroundings (texture continuity)
        let inside = ring_stats(img, source, r * 0.2, r * 0.9);
        let mut s = 0.0;
        for (p, q) in a.iter().zip(&b) {
            for c in 0..3 {
                let (u, v) = (p[c].max(0.0).sqrt(), q[c].max(0.0).sqrt());
                s += (u - v) * (u - v);
            }
        }
        if let Some(ins) = inside {
            let mean_a: f32 = a.iter().map(|p| p[1].max(0.0).sqrt()).sum::<f32>() / a.len() as f32;
            let var: f32 = ins.iter().map(|p| (p[1].max(0.0).sqrt() - mean_a).powi(2)).sum::<f32>() / ins.len() as f32;
            s += var * a.len() as f32 * 0.5;
        }
        s
    }

    /// Candidate source offsets (output pixels) for a spot of radius `r` at `target`, best first
    /// (candidates reaching outside the image are left out).
    pub(super) fn ranked_sources(img: &RgbFrame, target: (f32, f32), r: f32) -> Vec<(f32, f32)> {
        let mut c: Vec<(f32, (f32, f32))> = Vec::new();
        for ring in [2.4f32, 3.2, 4.2] {
            for i in 0..16 {
                let a = i as f32 / 16.0 * std::f32::consts::TAU;
                let d = (a.cos() * r * ring, a.sin() * r * ring);
                let s = score(img, target, (target.0 + d.0, target.1 + d.1), r);
                if s < f32::MAX {
                    c.push((s, d));
                }
            }
        }
        c.sort_by(|a, b| a.0.total_cmp(&b.0));
        c.into_iter().map(|(_, d)| d).collect()
    }

    pub(super) fn auto_source(img: &RgbFrame, target: (f32, f32), r: f32) -> (f32, f32) {
        ranked_sources(img, target, r).first().copied().unwrap_or((r * 2.5, 0.0))
    }

    pub(super) fn apply(img: &mut RgbFrame, spots: &[Spot], frame: &Frame, ppl: f64) {
        if spots.is_empty() {
            return;
        }
        let (w, h) = (img.width, img.height);
        let to_out = frame.norm_to_out(w, h);
        // (AI removals are composited from their stored patches: `crate::patches`)
        for spot in spots.iter().filter(|s| !s.is_ai()) {
            let r = radius_px(spot.size, ppl) as f32;
            let pts: Vec<(f32, f32)> = spot
                .points
                .iter()
                .map(|p| {
                    let q = to_out.apply(*p);
                    (q.x as f32, q.y as f32)
                })
                .collect();
            let Some(&first) = pts.first() else { continue };
            let offset = match spot.source_offset {
                Some(o) => {
                    let a = to_out.apply(Point::new(0.0, 0.0));
                    let b = to_out.apply(o);
                    ((b.x - a.x) as f32, (b.y - a.y) as f32)
                }
                None => auto_source(img, first, r),
            };
            // Bounding box of the stroke.
            let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
            for p in &pts {
                x0 = x0.min(p.0 - r);
                y0 = y0.min(p.1 - r);
                x1 = x1.max(p.0 + r);
                y1 = y1.max(p.1 + r);
            }
            let pad = r;
            let (bx0, by0) = (((x0 - pad).floor().max(0.0)) as usize, ((y0 - pad).floor().max(0.0)) as usize);
            let (bx1, by1) = (((x1 + pad).ceil() as usize).min(w), ((y1 + pad).ceil() as usize).min(h));
            if bx1 <= bx0 || by1 <= by0 {
                continue;
            }
            let (bw, bh) = (bx1 - bx0, by1 - by0);
            let feather = (spot.feather / 100.0).clamp(0.0, 1.0) as f32;
            let opacity = (spot.opacity / 100.0).clamp(0.0, 1.0) as f32;
            // alpha of the stroke and source patch in the box
            let mut alpha = vec![0.0f32; bw * bh];
            let mut src = vec![[0.0f32; 3]; bw * bh];
            let mut tgt = vec![[0.0f32; 3]; bw * bh];
            for y in 0..bh {
                for x in 0..bw {
                    let (px, py) = ((bx0 + x) as f32 + 0.5, (by0 + y) as f32 + 0.5);
                    let d = pts.iter().map(|p| ((px - p.0).powi(2) + (py - p.1).powi(2)).sqrt()).fold(f32::MAX, f32::min);
                    let inner = r * (1.0 - feather * 0.8);
                    alpha[y * bw + x] = (1.0 - smooth(inner, r, d)) * opacity;
                    src[y * bw + x] = img.sample_bilinear(px + offset.0, py + offset.1);
                    tgt[y * bw + x] = img.get(bx0 + x, by0 + y);
                }
            }
            for y in 0..bh {
                for x in 0..bw {
                    let i = y * bw + x;
                    let a = alpha[i];
                    if a <= 0.0 {
                        continue;
                    }
                    let v = src[i];
                    let t = tgt[i];
                    img.set(bx0 + x, by0 + y, [t[0] + (v[0] - t[0]) * a, t[1] + (v[1] - t[1]) * a, t[2] + (v[2] - t[2]) * a].map(|c| c.max(0.0)));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightcraft_develop::DevelopSettings;

    #[test]
    fn pixel_bounds_threshold_empty_and_image_edges() {
        assert_eq!(bbox(&[], 0, 0), None);
        assert_eq!(bbox(&[0.0; 12], 4, 3), None);
        assert_eq!(bbox(&[0.003, 0.004, 0.005, 0.0], 4, 1), Some(PxBox { x0: 2, y0: 0, x1: 3, y1: 1 }));

        let mut cov = [0.0; 12];
        cov[0] = 1.0;
        assert_eq!(bbox(&cov, 4, 3), Some(PxBox { x0: 0, y0: 0, x1: 1, y1: 1 }));
        cov[0] = 0.0;
        cov[11] = 1.0;
        assert_eq!(bbox(&cov, 4, 3), Some(PxBox { x0: 3, y0: 2, x1: 4, y1: 3 }));
        cov[0] = 1.0;
        let area = bbox(&cov, 4, 3).unwrap();
        assert_eq!(area, PxBox { x0: 0, y0: 0, x1: 4, y1: 3 });
        assert_eq!((area.width(), area.height()), (4, 3));

        let inner = PxBox { x0: 2, y0: 3, x1: 5, y1: 6 };
        assert_eq!(inflate(inner, 1, 8, 10), PxBox { x0: 1, y0: 2, x1: 6, y1: 7 });
        assert_eq!(inflate(inner, 5, 8, 10), PxBox { x0: 0, y0: 0, x1: 8, y1: 10 });
        assert_eq!(inflate(area, 2, 4, 3), PxBox { x0: 0, y0: 0, x1: 4, y1: 3 });
    }

    #[test]
    fn remove_erases_a_dot() {
        // flat grey with a gentle gradient and a black dot in the middle
        let mut img = RgbFrame::from_fn(120, 80, |x, _| [0.2 + x as f32 * 0.001; 3]);
        for y in 36..44 {
            for x in 56..64 {
                img.set(x, y, [0.0; 3]);
            }
        }
        let frame = Frame::new(120, 80, &DevelopSettings::default(), true);
        let spot = Spot { points: vec![Point::new(0.5, 0.5)], size: 8.0 / 120.0, feather: 30.0, ..Default::default() };
        apply(&mut img, &[spot], &frame, frame.px_per_long(120));
        let c = img.get(60, 40);
        assert!((c[0] - 0.26).abs() < 0.03, "{c:?}");
    }

    #[test]
    fn clone_copies_source() {
        let mut img = RgbFrame::from_fn(100, 100, |x, _| if x < 50 { [0.1; 3] } else { [0.9; 3] });
        let frame = Frame::new(100, 100, &DevelopSettings::default(), true);
        let spot = Spot {
            mode: SpotMode::Clone,
            points: vec![Point::new(0.25, 0.5)],
            size: 0.05,
            feather: 0.0,
            source_offset: Some(Point::new(0.5, 0.0)),
            ..Default::default()
        };
        apply(&mut img, &[spot], &frame, frame.px_per_long(100));
        assert!(img.get(25, 50)[0] > 0.8);
        assert!(img.get(5, 50)[0] < 0.2);
    }

    #[test]
    fn spots_do_not_read_each_others_output() {
        // spot 1 copies bright columns onto the left side; spot 2's source patch
        // overlaps the pixels spot 1 wrote. Each spot must read from the original
        // image, so the result must not depend on spot order.
        let mut base = RgbFrame::from_fn(100, 100, |_, _| [0.1; 3]);
        for x in 68..72 {
            for y in 0..100 {
                base.set(x, y, [0.9; 3]);
            }
        }
        let frame = Frame::new(100, 100, &DevelopSettings::default(), true);
        let ppl = frame.px_per_long(100);
        let spot1 = Spot {
            mode: SpotMode::Clone,
            points: vec![Point::new(0.30, 0.50)],
            size: 4.0 / 100.0,
            feather: 0.0,
            opacity: 100.0,
            source_offset: Some(Point::new(0.40, 0.0)),
            ..Default::default()
        };
        let spot2 = Spot { points: vec![Point::new(0.60, 0.50)], source_offset: Some(Point::new(-0.30, 0.0)), ..spot1.clone() };
        let mut first = base.clone();
        apply(&mut first, &[spot1.clone(), spot2.clone()], &frame, ppl);
        let mut second = base.clone();
        apply(&mut second, &[spot2, spot1], &frame, ppl);
        assert!(first.get(30, 50)[0] > 0.5, "spot 1 copied the bright columns");
        assert_eq!(first.data, second.data, "spot 2 read spot 1's output when spot 1 ran first");
    }

    #[test]
    fn overlapping_spots_preserve_earlier_correction() {
        // Two overlapping clone spots at the same target: the first paints it
        // bright, the second paints it half-dark. Blending against the pre-spot
        // snapshot resets the pixel to the original (the last spot wins); blending
        // against the current output preserves the earlier correction.
        let mut img = RgbFrame::from_fn(100, 100, |_, _| [0.1; 3]);
        for y in 60..62 {
            for x in 60..62 {
                img.set(x, y, [0.9; 3]);
            }
        }
        let frame = Frame::new(100, 100, &DevelopSettings::default(), true);
        let ppl = frame.px_per_long(100);
        let spot1 = Spot {
            mode: SpotMode::Clone,
            points: vec![Point::new(0.5, 0.5)],
            size: 10.0 / 100.0,
            feather: 0.0,
            opacity: 100.0,
            source_offset: Some(Point::new(0.1, 0.1)),
            ..Default::default()
        };
        let spot2 = Spot { opacity: 50.0, source_offset: Some(Point::new(0.0, 0.0)), ..spot1.clone() };
        apply(&mut img, &[spot1, spot2], &frame, ppl);
        let c = img.get(50, 50);
        assert!(c[0] > 0.4, "second spot should blend against the current output, preserving the first correction: {c:?}");
    }

    #[test]
    fn clone_picks_its_automatic_source_from_the_original_image() {
        // Two equal bright discs on a dark ground, the right one with a black blemish. The left disc is the only clean
        // match for the blemish's surroundings, and spot 1 paints it dark.
        let (left, right) = ((43.0, 50.0), (60.0, 50.0));
        let base = RgbFrame::from_fn(100, 100, |x, y| {
            let p = (x as f32 + 0.5, y as f32 + 0.5);
            if distance(p, right) < 2.0 {
                [0.0; 3]
            } else if distance(p, left) < 8.0 || distance(p, right) < 8.0 {
                [0.6; 3]
            } else {
                [0.1; 3]
            }
        });
        let frame = Frame::new(100, 100, &DevelopSettings::default(), true);
        let ppl = frame.px_per_long(100);
        let spot1 = Spot {
            mode: SpotMode::Clone,
            points: vec![Point::new(0.43, 0.50)],
            size: 8.0 / 100.0,
            feather: 0.0,
            source_offset: Some(Point::new(-0.20, 0.0)),
            ..Default::default()
        };
        let spot2 = Spot { points: vec![Point::new(0.60, 0.50)], size: 4.0 / 100.0, source_offset: None, ..spot1.clone() };
        let mut first = base.clone();
        apply(&mut first, &[spot1.clone(), spot2.clone()], &frame, ppl);
        let mut second = base.clone();
        apply(&mut second, &[spot2, spot1], &frame, ppl);
        assert!((first.get(43, 50)[0] - 0.1).abs() < 1e-5, "spot 1 painted the left disc dark: {:?}", first.get(43, 50));
        assert!((first.get(60, 50)[0] - 0.6).abs() < 1e-5, "spot 2 covered the blemish from the left disc: {:?}", first.get(60, 50));
        assert_eq!(first.data, second.data, "spot 2 chose its source on spot 1's output when spot 1 ran first");
    }

    /// Deterministic textured test image: gradients, a hash noise grain and a few dark blemishes.
    fn synthetic(w: usize, h: usize) -> RgbFrame {
        RgbFrame::from_fn(w, h, |x, y| {
            let n = (x as u32).wrapping_mul(0x9E37_79B1) ^ (y as u32).wrapping_mul(0x85EB_CA6B);
            let n = (n ^ (n >> 15)).wrapping_mul(0x2C1B_3C6D);
            let grain = ((n >> 8) & 0xFFFF) as f32 / 65535.0 - 0.5;
            let base = 0.25 + 0.3 * (x as f32 / w as f32) + 0.15 * ((y as f32 * 0.01).sin());
            [base + grain * 0.04, base * 0.9 + grain * 0.03, base * 0.8 + grain * 0.05]
        })
    }

    fn hash(img: &RgbFrame) -> u64 {
        img.data.iter().flatten().fold(0xcbf2_9ce4_8422_2325u64, |h, v| (h ^ v.to_bits() as u64).wrapping_mul(0x100_0000_01b3))
    }

    fn spot(w: usize, cx: f64, cy: f64, r: f64, mode: SpotMode, src: Option<Point>) -> Spot {
        Spot { mode, points: vec![Point::new(cx, cy)], size: r / w as f64, feather: 40.0, source_offset: src, ..Default::default() }
    }

    /// Clone matches the sequential reference bit for bit, including automatic/manual sources,
    /// brushed strokes and image edges. Heal/Remove have the quality check below.
    #[test]
    fn clone_matches_reference_bit_exactly() {
        let (w, h) = (640usize, 420usize);
        let frame = Frame::new(w, h, &DevelopSettings::default(), true);
        let ppl = frame.px_per_long(w);
        let mut stroke = spot(w, 0.3, 0.4, 18.0, SpotMode::Clone, None);
        stroke.points.extend([Point::new(0.34, 0.42), Point::new(0.38, 0.40)]);
        let spots = vec![
            spot(w, 0.5, 0.5, 20.0, SpotMode::Clone, None),
            spot(w, 0.1, 0.1, 25.0, SpotMode::Clone, Some(Point::new(0.15, 0.1))),
            spot(w, 0.9, 0.9, 30.0, SpotMode::Clone, Some(Point::new(-0.1, -0.05))),
            stroke,
        ];
        let base = synthetic(w, h);
        let (mut a, mut b) = (base.clone(), base.clone());
        apply(&mut a, &spots, &frame, ppl);
        reference::apply(&mut b, &spots, &frame, ppl);
        assert_ne!(hash(&a), hash(&base), "spots changed nothing");
        assert_eq!(hash(&a), hash(&b));
        assert!(a.data == b.data);
        // source ranking is identical too
        let t = (320.0, 210.0);
        assert_eq!(ranked_sources(&base, t, 20.0), reference::ranked_sources(&base, t, 20.0));
    }

    /// Linear RGB RMSE over the damaged square below that the frequency-separation heal (the
    /// renderer before the Poisson one) reached, rounded down.
    const FREQUENCY_SEPARATION_RMSE: f32 = 0.002398;

    #[test]
    fn poisson_source_quality_beats_frequency_separation() {
        let (w, h) = (96, 80);
        let truth = RgbFrame::from_fn(w, h, |x, y| {
            let tone = 0.1 + 0.003 * x as f32 + 0.002 * y as f32;
            let texture = 0.015 * ((x as f32 * std::f32::consts::TAU / 16.0).sin());
            [tone + texture, tone * 0.8 + texture, tone * 0.6 + texture]
        });
        let mut damaged = truth.clone();
        for y in 32..48 {
            for x in 40..56 {
                damaged.set(x, y, [0.01; 3]);
            }
        }
        let frame = Frame::new(w, h, &DevelopSettings::default(), true);
        let sp = Spot {
            mode: SpotMode::Heal,
            points: vec![Point::new(0.5, 0.5)],
            size: 12.0 / w as f64,
            feather: 0.0,
            source_offset: Some(Point::new(32.0 / w as f64, 0.0)),
            ..Default::default()
        };
        let mut new = damaged.clone();
        apply(&mut new, std::slice::from_ref(&sp), &frame, frame.px_per_long(w));
        let rmse = |img: &RgbFrame| {
            let error: f32 = (32..48)
                .flat_map(|y| (40..56).map(move |x| (x, y)))
                .map(|(x, y)| (0..3).map(|c| (img.get(x, y)[c] - truth.get(x, y)[c]).powi(2)).sum::<f32>())
                .sum();
            (error / (16 * 16 * 3) as f32).sqrt()
        };
        let (before, after) = (FREQUENCY_SEPARATION_RMSE, rmse(&new));
        assert!(after < before, "measured quality must improve: {before} -> {after}");
        assert_eq!(new.get(2, 2), damaged.get(2, 2));
        let mut remove = sp.clone();
        remove.mode = SpotMode::Remove;
        let mut same = damaged.clone();
        apply(&mut same, &[remove], &frame, frame.px_per_long(w));
        assert_eq!(same.data, new.data, "Remove and Heal share one result");
    }

    #[test]
    fn heal_feather_and_opacity_blend_and_zero_opacity_changes_nothing() {
        let (w, h) = (48, 40);
        let base = synthetic(w, h);
        let frame = Frame::new(w, h, &DevelopSettings::default(), true);
        let sp = Spot {
            mode: SpotMode::Heal,
            points: vec![Point::new(0.5, 0.5), Point::new(0.55, 0.5)],
            size: 0.1,
            feather: 80.0,
            source_offset: Some(Point::new(-0.25, 0.0)),
            ..Default::default()
        };
        let render = |opacity| {
            let mut image = base.clone();
            let mut spot = sp.clone();
            spot.opacity = opacity;
            apply(&mut image, &[spot], &frame, frame.px_per_long(w));
            image
        };
        let full = render(100.0);
        let half = render(50.0);
        let zero = render(0.0);
        assert_eq!(zero.data, base.data);
        for i in 0..w * h {
            for c in 0..3 {
                assert!((half.data[i][c] - (base.data[i][c] + full.data[i][c]) * 0.5).abs() < 1e-6);
            }
        }
        assert_eq!(full.get(0, 0), base.get(0, 0));
        assert_ne!(full.data, base.data);
    }

    #[test]
    fn patch_backend_cancellation_empty_and_edge_masks() {
        use lightcraft_sysmem::jobs::Interrupt;
        let pixels = vec![[0.2; 3]; 24 * 24];
        let mut cov = vec![0.0; 24 * 24];
        assert_eq!(heal_patch(&pixels, 24, 24, &cov, 1, &Interrupt::NONE).unwrap(), (pixels.clone(), cov.clone()));
        cov[0] = 1.0;
        cov[1] = 0.5;
        let (out, alpha) = heal_patch(&pixels, 24, 24, &cov, 1, &Interrupt::NONE).unwrap();
        assert!(out.iter().flatten().all(|v| v.is_finite()));
        assert_eq!(out[23 * 24 + 23], pixels[23 * 24 + 23]);
        assert_eq!(alpha[23 * 24 + 23], 0.0);
        assert!(heal_patch(&pixels, 24, 24, &cov, 1, &Interrupt::cancel_only(&|| true)).is_err());
    }
    #[test]
    fn patch_feather_alpha_keeps_soft_coverage() {
        let pixels = synthetic(24, 24).data;
        let mut cov = vec![0.0; 24 * 24];
        for y in 10..14 {
            for x in 10..14 {
                cov[y * 24 + x] = 1.0;
            }
        }
        cov[10 * 24 + 9] = 0.25;
        cov[11 * 24 + 9] = 0.75;
        let (out, alpha) = heal_patch(&pixels, 24, 24, &cov, 1, &lightcraft_sysmem::jobs::Interrupt::NONE).unwrap();
        assert_eq!(alpha, cov, "feather is never promoted to a hard binary patch");
        assert_eq!(out[0], pixels[0]);
        assert!(out.iter().flatten().all(|v| v.is_finite()));
    }

    #[test]
    fn overlapping_spots_with_auto_source_are_order_independent() {
        // Spot 1 copies bright columns onto the left side. Spot 2 is a Remove spot
        // whose automatic source must be chosen from the pre-spot snapshot, so its
        // result (and the preserved earlier correction) must not depend on order.
        let mut base = RgbFrame::from_fn(100, 100, |_, _| [0.1; 3]);
        for x in 68..72 {
            for y in 0..100 {
                base.set(x, y, [0.9; 3]);
            }
        }
        let frame = Frame::new(100, 100, &DevelopSettings::default(), true);
        let ppl = frame.px_per_long(100);
        let spot1 = Spot {
            mode: SpotMode::Clone,
            points: vec![Point::new(0.30, 0.50)],
            size: 4.0 / 100.0,
            feather: 0.0,
            opacity: 100.0,
            source_offset: Some(Point::new(0.40, 0.0)),
            ..Default::default()
        };
        let spot2 = Spot {
            mode: SpotMode::Remove,
            points: vec![Point::new(0.60, 0.50)],
            size: 4.0 / 100.0,
            feather: 0.0,
            opacity: 100.0,
            source_offset: None,
            ..Default::default()
        };
        let mut first = base.clone();
        apply(&mut first, &[spot1.clone(), spot2.clone()], &frame, ppl);
        let mut second = base.clone();
        apply(&mut second, &[spot2.clone(), spot1.clone()], &frame, ppl);
        assert_eq!(first.data, second.data, "overlapping spots with auto source depended on order");
        assert!(first.get(30, 50)[0] > 0.5, "earlier clone correction was lost: {:?}", first.get(30, 50));
    }
}
