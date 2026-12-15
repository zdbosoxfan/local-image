//! A region's edge as a colour-line matte (the sky against what stands in front of it, or a
//! landscape part against the rest), from a scene labelling's prior, at the frame's own
//! resolution in linear values.
//!
//! Ported from Greycard's `crates/greycard-ai/src/matte.rs` and the morphology of its `sky.rs`
//! (GPL-3.0-or-later, Jess Olmstead; see `docs/PORTS.md`). A pixel between the sky and what is in
//! front of it is a mix of the two, so its colour lies on the line from the local not-sky colour
//! to the local sky colour, and how far along is its share of sky. The two colours are
//! normalised Gaussian blurs of the regions known to be each; nothing is solved, so the cost is
//! linear in the pixels.
//!
//! - The trimap comes from the prior: known sky is the outline shrunk by half a percent of the
//!   long side; known not-sky is everything outside the outline grown by two percent, less the
//!   prior's tree, flower and unlabelled pixels within a fifth of the long side of the known sky,
//!   which stay in question since sky shows through them. The prior's things (COCO's first 80
//!   classes), shrunk, are known not-sky, so a shirt the colour of the sky takes no alpha.
//! - The known sky grows in passes, pixels scored clearly sky joining it, so the local sky colour
//!   is sampled close to each gap in a canopy rather than from the open sky beside it.
//! - Far off the line, or far past the sky's end of it, a pixel takes no share (a leaf of another
//!   hue, a white wall, a street lamp); as bright as the sky it must be of the sky's hue too. A
//!   pixel of a class sky does not show through is held to the prior's sky probability.
//! - With [`Hold::Sure`] the labelled sky inside the outline (and its unlabelled pockets) is held
//!   up near the sky's end of the line where the prior is sure, so the frame's own noise on a
//!   flat sky does not blotch it.
//!
//! Local deviation: the linear frame is linear sRGB (Rec.709 primaries), so luminance takes
//! Rec.709's weights where Greycard's working space takes Rec.2020's.

use rayon::prelude::*;

use crate::RgbImage;
use crate::matting::{box_mean, guided_filter_gray, max_square};

/// `sky-other-merged` among EoMT's COCO panoptic classes (category 187).
pub const SKY_CLASS: u8 = 119;
/// `tree-merged` and `flower`: sky shows through them.
pub const TREE_CLASS: u8 = 116;
pub const FLOWER_CLASS: u8 = 88;
/// COCO's things (people, animals, vehicles, objects) are its first 80 classes.
pub const THINGS: u8 = 80;
/// A pixel no kept query claims.
pub const UNLABELED: u8 = 255;

/// What a scene labelling says of the sky (or of a region standing as the sky) at the preview.
#[derive(Debug, Clone, PartialEq)]
pub struct Prior {
    pub width: usize,
    pub height: usize,
    /// The soft sky map over every query, 0 to 1.
    pub sky: Vec<f32>,
    /// The soft sky map over the kept queries alone (sure sky is not diluted by the rest).
    pub sky_kept: Vec<f32>,
    /// Each pixel's class, [`UNLABELED`] where no kept query claims it.
    pub labels: Vec<u8>,
    /// How sure the model is of its sky.
    pub sure: f32,
}

impl Prior {
    pub fn is_sky(&self, i: usize) -> bool {
        self.labels[i] == SKY_CLASS
    }

    /// The share of the frame labelled sky.
    pub fn sky_area(&self) -> f32 {
        self.labels.iter().filter(|&&l| l == SKY_CLASS).count() as f32 / self.labels.len().max(1) as f32
    }

    /// The labelled sky, one or nothing.
    pub fn labeled_sky(&self) -> Vec<f32> {
        self.labels.iter().map(|&l| if l == SKY_CLASS { 1.0 } else { 0.0 }).collect()
    }
}

/// A binary erosion by a square of radius `r`, edge-clipped: the frame's edge does not eat into a
/// region.
pub fn erode(mask: &[bool], w: usize, h: usize, r: usize) -> Vec<bool> {
    morph(mask, w, h, r, false)
}

/// A binary dilation by a square of radius `r`.
pub fn dilate(mask: &[bool], w: usize, h: usize, r: usize) -> Vec<bool> {
    morph(mask, w, h, r, true)
}

fn morph(mask: &[bool], w: usize, h: usize, r: usize, grow: bool) -> Vec<bool> {
    let plane: Vec<f32> = mask.iter().map(|&v| if v { 1.0 } else { 0.0 }).collect();
    max_square(&plane, w, h, r, grow).into_iter().map(|v| v > 0.5).collect()
}

/// `src` (`sw` × `sh`) bilinearly resampled to `w` × `h`, half-pixel centres.
pub fn resampled(src: &[f32], sw: usize, sh: usize, w: usize, h: usize) -> Vec<f32> {
    let (sx, sy) = (sw as f32 / w as f32, sh as f32 / h as f32);
    let mut out = Vec::with_capacity(w * h);
    for y in 0..h {
        let fy = ((y as f32 + 0.5) * sy - 0.5).max(0.0);
        let y0 = (fy as usize).min(sh - 1);
        let (y1, ty) = ((y0 + 1).min(sh - 1), fy - y0 as f32);
        for x in 0..w {
            let fx = ((x as f32 + 0.5) * sx - 0.5).max(0.0);
            let x0 = (fx as usize).min(sw - 1);
            let (x1, tx) = ((x0 + 1).min(sw - 1), fx - x0 as f32);
            let top = src[y0 * sw + x0] + (src[y0 * sw + x1] - src[y0 * sw + x0]) * tx;
            let bottom = src[y1 * sw + x0] + (src[y1 * sw + x1] - src[y1 * sw + x0]) * tx;
            out.push(top + (bottom - top) * ty);
        }
    }
    out
}

/// The trimap's distances, as shares of the preview's long side.
const SHRINK: f32 = 0.005;
const GROW: f32 = 0.02;
const REACH: f32 = 0.20;
const THING_SHRINK: f32 = 0.005;
/// The blurs' reach, as shares of the long side: near, and far where the near one has too little
/// weight (into a canopy).
const NEAR: f32 = 0.02;
const FAR: f32 = 0.15;
/// The long side the local colours are made at.
const COLOR_SIDE: usize = 512;
/// Growth passes, and what counts as clearly sky in them.
const PASSES: usize = 3;
const CLEARLY: f32 = 0.95;
/// How far off the line a pixel may be, in the line's lengths, before its share fades, and where
/// it is gone.
const OFF_LINE: (f32, f32) = (0.25, 0.5);
/// How far past the sky's end of the line, likewise.
const BEYOND: (f32, f32) = (1.3, 1.8);
/// How far a pixel as bright as the sky may be from the sky's own hue (chromaticity distance)
/// before its share fades, and where it is gone.
const HUE: (f32, f32) = (0.04, 0.10);
/// For a pixel of a class sky does not show through: the prior's sky probability over which it
/// is held up to all sky, and under which it is held down to none outside the outline.
const FLOOR: (f32, f32) = (0.7, 0.95);
const CAP: (f32, f32) = (0.05, 0.35);
/// For a pixel of the sure sky inside the outline: how far along the line toward the sky it must
/// lie before the kept map holds it up, and where it is held up to all of it.
const LINE_FLOOR: (f32, f32) = (0.4, 0.7);
/// An unlabelled pocket of the sky keeps at least this share of the soft map around it, and
/// covers no more than this share of the frame.
const POCKET: f32 = 0.8;
const POCKET_MOST: f32 = 0.005;
/// How far a person's negative pick reaches over the region it was made on (share of the long
/// side).
const NEGATIVE_REACH: f32 = 0.2;
/// The final guided filter.
const RADIUS: usize = 8;
const EPS: f32 = 1e-4;
/// Output pixels a block, each way.
const BLOCK: usize = 128;

/// What the matte knows of a pixel before it starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Known {
    Sky,
    NotSky,
    Unknown,
}

/// Whether the matte holds the sure sky up near the sky's end of the line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hold {
    /// The Sky's rule: the labelled sky inside the outline and its pockets, where the kept map is
    /// sure.
    Sure,
    /// No such floor: the landscape's parts.
    None,
}

/// The trimap at the prior's size, from the outline (one or nothing) and the prior.
pub fn trimap(outline: &[f32], prior: &Prior) -> Vec<Known> {
    let (w, h) = (prior.width, prior.height);
    assert_eq!(outline.len(), w * h);
    let long = w.max(h) as f32;
    let px = |share: f32| ((share * long).round() as usize).max(1);
    let m: Vec<bool> = outline.iter().map(|&v| v > 0.5).collect();
    let things = erode(&prior.labels.iter().map(|&l| l < THINGS).collect::<Vec<_>>(), w, h, px(THING_SHRINK));
    let sky: Vec<bool> = erode(&m, w, h, px(SHRINK)).into_iter().zip(&things).map(|(s, t)| s && !t).collect();
    // In question near the outline, not near the prior's sky: what SAM (or a negative pick) left
    // out of the outline stays out.
    let grown = dilate(&m, w, h, px(GROW));
    let near_sky = dilate(&sky, w, h, px(REACH));
    (0..w * h)
        .map(|i| {
            if things[i] {
                Known::NotSky
            } else if sky[i] {
                Known::Sky
            } else if !grown[i] && !(treeish(prior.labels[i]) && near_sky[i]) {
                Known::NotSky
            } else {
                Known::Unknown
            }
        })
        .collect()
}

/// The unlabelled pockets of the sky at the prior's size: each four-connected region no kept
/// query claims that borders only labelled sky inside the outline (and the frame's edge), no
/// larger than [`POCKET_MOST`] of the frame, whose soft map keeps at least [`POCKET`] of its
/// border's on average. The labels leave such pockets at the logits' grid in open sky.
pub fn pockets(outline: &[f32], prior: &Prior) -> Vec<bool> {
    let mut out = vec![false; prior.width * prior.height];
    mark_pockets(outline, prior, &mut out);
    out
}

fn mark_pockets(outline: &[f32], prior: &Prior, out: &mut [bool]) {
    let (w, h) = (prior.width, prior.height);
    let unlabeled = |i: usize| prior.labels[i] == UNLABELED;
    let mut seen = vec![false; w * h];
    let (mut stack, mut region) = (Vec::new(), Vec::new());
    for start in 0..w * h {
        if !unlabeled(start) || seen[start] {
            continue;
        }
        seen[start] = true;
        stack.push(start);
        region.clear();
        let mut enclosed = true;
        let (mut border, mut n) = (0.0f64, 0usize);
        while let Some(i) = stack.pop() {
            region.push(i);
            for j in neighbours(i, w, h).into_iter().flatten() {
                if unlabeled(j) {
                    if !seen[j] {
                        seen[j] = true;
                        stack.push(j);
                    }
                } else if prior.labels[j] == SKY_CLASS && outline[j] > 0.5 {
                    border += prior.sky[j] as f64;
                    n += 1;
                } else {
                    enclosed = false;
                }
            }
        }
        if !enclosed || n == 0 || region.len() as f32 > POCKET_MOST * (w * h) as f32 {
            continue;
        }
        let inside = region.iter().map(|&i| prior.sky[i] as f64).sum::<f64>() / region.len() as f64;
        if inside >= POCKET as f64 * border / n as f64 {
            region.iter().for_each(|&i| out[i] = true);
        }
    }
}

fn neighbours(i: usize, w: usize, h: usize) -> [Option<usize>; 4] {
    let (x, y) = (i % w, i / w);
    [(x > 0).then(|| i - 1), (x + 1 < w).then(|| i + 1), (y > 0).then(|| i - w), (y + 1 < h).then(|| i + w)]
}

/// What a person's negative picks (fractions of the preview) say is not sky: from each pick, the
/// pixels outside the outline of the prior's class at the pick, connected to it, within
/// [`NEGATIVE_REACH`] of the long side.
pub fn negated(outline: &[f32], prior: &Prior, negatives: &[[f32; 2]]) -> Vec<bool> {
    let (w, h) = (prior.width, prior.height);
    let mut out = vec![false; w * h];
    let reach = (NEGATIVE_REACH * w.max(h) as f32).max(1.0);
    for n in negatives {
        let (x0, y0) = (((n[0] * w as f32) as usize).min(w - 1), ((n[1] * h as f32) as usize).min(h - 1));
        let start = y0 * w + x0;
        if outline[start] > 0.5 {
            continue;
        }
        let label = prior.labels[start];
        let mut stack = vec![start];
        out[start] = true;
        while let Some(i) = stack.pop() {
            for j in neighbours(i, w, h).into_iter().flatten() {
                let far = ((j % w) as f32 - x0 as f32).hypot((j / w) as f32 - y0 as f32) > reach;
                if !out[j] && !far && outline[j] <= 0.5 && prior.labels[j] == label {
                    out[j] = true;
                    stack.push(j);
                }
            }
        }
    }
    out
}

/// The input rows (or columns) output `o` of `n` averages over, of `size`: never empty.
fn span(o: usize, n: usize, size: usize) -> (usize, usize) {
    let a = o * size / n;
    let b = ((o + 1) * size / n).max(a + 1).min(size);
    (a.min(size - 1), b)
}

/// `src` (`sw` × `sh`) averaged down to `w` × `h` (each output pixel the mean of the input pixels
/// whose centres fall in it).
fn area_rgb(src: &[[f32; 3]], sw: usize, sh: usize, w: usize, h: usize) -> Vec<[f32; 3]> {
    let mut out = vec![[0.0f32; 3]; w * h];
    out.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        let (y0, y1) = span(y, h, sh);
        for (x, o) in row.iter_mut().enumerate() {
            let (x0, x1) = span(x, w, sw);
            let mut acc = [0.0f32; 3];
            for yy in y0..y1 {
                for p in &src[yy * sw + x0..yy * sw + x1] {
                    (0..3).for_each(|c| acc[c] += p[c]);
                }
            }
            let n = ((y1 - y0) * (x1 - x0)).max(1) as f32;
            *o = acc.map(|v| v / n);
        }
    });
    out
}

fn area_plane(src: &[f32], sw: usize, sh: usize, w: usize, h: usize) -> Vec<f32> {
    let mut out = vec![0.0f32; w * h];
    out.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        let (y0, y1) = span(y, h, sh);
        for (x, o) in row.iter_mut().enumerate() {
            let (x0, x1) = span(x, w, sw);
            let acc: f32 = (y0..y1).map(|yy| src[yy * sw + x0..yy * sw + x1].iter().sum::<f32>()).sum();
            *o = acc / ((y1 - y0) * (x1 - x0)).max(1) as f32;
        }
    });
    out
}

/// A Gaussian blur of `sigma` pixels, as three box blurs.
fn gauss(plane: &[f32], w: usize, h: usize, sigma: f32) -> Vec<f32> {
    let r = (((12.0 * sigma * sigma / 3.0 + 1.0).sqrt() - 1.0) / 2.0).round().max(1.0) as usize;
    (0..3).fold(plane.to_vec(), |p, _| box_mean(&p, w, h, r))
}

/// The local sky and not-sky colours at about [`COLOR_SIDE`], and where each is known at all.
struct Colors {
    w: usize,
    h: usize,
    sky: Vec<[f32; 3]>,
    not: Vec<[f32; 3]>,
    sky_ok: Vec<f32>,
    not_ok: Vec<f32>,
}

impl Colors {
    /// From the linear picture `lin` and the known regions (one or nothing), all `w` × `h`.
    fn of(lin: &[[f32; 3]], w: usize, h: usize, sky: &[f32], not: &[f32]) -> Self {
        let long = w.max(h) as f32;
        let side = |region: &[f32]| -> (Vec<[f32; 3]>, Vec<f32>) {
            let blurred = |sigma: f32| -> ([Vec<f32>; 3], Vec<f32>) {
                let num = std::array::from_fn(|c| gauss(&lin.iter().zip(region).map(|(p, r)| p[c] * r).collect::<Vec<_>>(), w, h, sigma));
                (num, gauss(region, w, h, sigma))
            };
            let (near, dn) = blurred(NEAR * long);
            let (far, df) = blurred(FAR * long);
            let mut color = vec![[0.0f32; 3]; w * h];
            let mut ok = vec![0.0f32; w * h];
            for i in 0..w * h {
                let (num, den) = if dn[i] > 0.05 { (&near, dn[i]) } else { (&far, df[i]) };
                if den > 1e-4 {
                    color[i] = [num[0][i] / den, num[1][i] / den, num[2][i] / den];
                    ok[i] = 1.0;
                }
            }
            (color, ok)
        };
        let (sky_c, sky_ok) = side(sky);
        let (not_c, not_ok) = side(not);
        Self { w, h, sky: sky_c, not: not_c, sky_ok, not_ok }
    }

    /// Both colours at (u, v) in fractions of the frame, bilinearly, when both are known there.
    fn at(&self, u: f32, v: f32) -> Option<([f32; 3], [f32; 3])> {
        let fx = (u * self.w as f32 - 0.5).max(0.0);
        let fy = (v * self.h as f32 - 0.5).max(0.0);
        let x0 = (fx as usize).min(self.w - 1);
        let y0 = (fy as usize).min(self.h - 1);
        let (x1, y1) = ((x0 + 1).min(self.w - 1), (y0 + 1).min(self.h - 1));
        let (tx, ty) = (fx - x0 as f32, fy - y0 as f32);
        let idx = [y0 * self.w + x0, y0 * self.w + x1, y1 * self.w + x0, y1 * self.w + x1];
        let wts = [(1.0 - tx) * (1.0 - ty), tx * (1.0 - ty), (1.0 - tx) * ty, tx * ty];
        let (mut s, mut n) = ([0.0f32; 3], [0.0f32; 3]);
        let (mut so, mut no) = (0.0f32, 0.0f32);
        for (&i, &wt) in idx.iter().zip(&wts) {
            so += self.sky_ok[i] * wt;
            no += self.not_ok[i] * wt;
            for c in 0..3 {
                s[c] += self.sky[i][c] * self.sky_ok[i] * wt;
                n[c] += self.not[i][c] * self.not_ok[i] * wt;
            }
        }
        if so < 0.5 || no < 0.5 {
            return None;
        }
        Some((s.map(|v| v / so), n.map(|v| v / no)))
    }
}

/// Whether the prior's class for a pixel is one sky shows through: tree, flower, or nothing.
fn treeish(label: u8) -> bool {
    label == TREE_CLASS || label == FLOWER_CLASS || label == UNLABELED
}

/// A pixel's share of sky from its place on the line (`a`, unclamped) and its distance off it
/// (`off`), both in the line's lengths.
fn share(a: f32, off: f32) -> f32 {
    a.clamp(0.0, 1.0) * (1.0 - ramp(off, OFF_LINE.0, OFF_LINE.1)) * (1.0 - ramp(a, BEYOND.0, BEYOND.1))
}

/// The hue gate on a share: a pixel as bright as the sky must be of the sky's hue.
fn hue(p: [f32; 3], sky: [f32; 3], a: f32) -> f32 {
    1.0 - ramp(a, 0.7, 1.0) * ramp(chroma_distance(p, sky), HUE.0, HUE.1)
}

/// The distance between two colours' chromaticities.
fn chroma_distance(p: [f32; 3], q: [f32; 3]) -> f32 {
    let sp = (p[0] + p[1] + p[2]).max(1e-6);
    let sq = (q[0] + q[1] + q[2]).max(1e-6);
    (0..3).map(|c| (p[c] / sp - q[c] / sq).abs()).sum()
}

/// A share held to what the prior says (`p`) for a pixel of a class sky does not show through:
/// capped outside the outline, floored where `floored` (darker than the local sky, no negative
/// pick near), none outside the outline near a negative pick.
fn bounded(a: f32, p: f32, inside: bool, floored: bool, negated: bool) -> f32 {
    let floor = if floored { ramp(p, FLOOR.0, FLOOR.1) } else { 0.0 };
    let cap = if inside {
        1.0
    } else if negated {
        0.0
    } else {
        ramp(p, CAP.0, CAP.1)
    };
    a.max(floor).min(cap.max(floor))
}

fn ramp(x: f32, a: f32, b: f32) -> f32 {
    ((x - a) / (b - a)).clamp(0.0, 1.0)
}

/// `plane` (`w` × `h`) at (u, v) in fractions, bilinearly.
fn sample(plane: &[f32], w: usize, h: usize, u: f32, v: f32) -> f32 {
    let fx = (u * w as f32 - 0.5).max(0.0);
    let fy = (v * h as f32 - 0.5).max(0.0);
    let x0 = (fx as usize).min(w - 1);
    let y0 = (fy as usize).min(h - 1);
    let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
    let (tx, ty) = (fx - x0 as f32, fy - y0 as f32);
    let top = plane[y0 * w + x0] + (plane[y0 * w + x1] - plane[y0 * w + x0]) * tx;
    let bottom = plane[y1 * w + x0] + (plane[y1 * w + x1] - plane[y1 * w + x0]) * tx;
    top + (bottom - top) * ty
}

/// A pixel's place on the line from the not-sky colour to the sky colour and how far off the
/// line it is, both in the line's lengths; `None` where the two colours are too close to tell
/// apart (`floor` is the least squared length).
fn project(p: [f32; 3], sky: [f32; 3], not: [f32; 3], floor: f32) -> Option<(f32, f32)> {
    let d = [sky[0] - not[0], sky[1] - not[1], sky[2] - not[2]];
    let dd = d[0] * d[0] + d[1] * d[1] + d[2] * d[2];
    if dd < floor {
        return None;
    }
    let q = [p[0] - not[0], p[1] - not[1], p[2] - not[2]];
    let a = (q[0] * d[0] + q[1] * d[1] + q[2] * d[2]) / dd;
    let off = [q[0] - a * d[0], q[1] - a * d[1], q[2] - a * d[2]];
    Some((a, ((off[0] * off[0] + off[1] * off[1] + off[2] * off[2]) / dd).sqrt()))
}

fn luminance(p: [f32; 3]) -> f32 {
    0.2126 * p[0] + 0.7152 * p[1] + 0.0722 * p[2]
}

/// The matte, `out_w` × `out_h`, from the outline (one or nothing at the prior's size), the
/// prior, and the frame's linear picture at its own size, holding the sure sky up as `hold` says.
/// `negatives` are a person's negative picks in the preview's fractions. `None` when the frame is
/// empty, not the prior's shape, or has no known sky, for the caller to fall back on.
pub fn color_line(outline: &[f32], prior: &Prior, linear: &RgbImage<'_>, negatives: &[[f32; 2]], hold: Hold, out_w: usize, out_h: usize) -> Option<Vec<f32>> {
    let (w, h) = (prior.width, prior.height);
    let (fw, fh) = (linear.w, linear.h);
    if fw == 0 || fh == 0 || w == 0 || h == 0 || linear.px.len() != fw * fh {
        return None;
    }
    // The same picture: the aspects agree to a pixel of the preview.
    if ((fw as f32 / fh as f32) - (w as f32 / h as f32)).abs() > 2.0 / h.min(w) as f32 {
        return None;
    }
    let mut map = trimap(outline, prior);
    let lin_p = area_rgb(&linear.px, fw, fh, w, h);
    let long = w.max(h);
    let (cw, ch) = if long > COLOR_SIDE {
        (((w * COLOR_SIDE) as f32 / long as f32).round().max(1.0) as usize, ((h * COLOR_SIDE) as f32 / long as f32).round().max(1.0) as usize)
    } else {
        (w, h)
    };
    let lin_c = area_rgb(&lin_p, w, h, cw, ch);
    let as_plane = |map: &[Known], k: Known| -> Vec<f32> {
        let p: Vec<f32> = map.iter().map(|&m| if m == k { 1.0 } else { 0.0 }).collect();
        area_plane(&p, w, h, cw, ch)
    };
    // The sky's own brightness sets the scale of "too close to tell apart" and of the guide.
    let (ysum, yn) = map.iter().zip(&lin_p).filter(|(m, _)| **m == Known::Sky).fold((0.0f64, 0usize), |(s, n), (_, p)| (s + luminance(*p) as f64, n + 1));
    let y_sky = if yn > 0 { (ysum / yn as f64) as f32 } else { 0.0 };
    if y_sky <= 1e-6 {
        return None;
    }
    let floor = 1e-4 * y_sky * y_sky;
    // The growth reads the kept map within the labelled sky, the full one elsewhere.
    let grow_p = |i: usize| if prior.labels[i] == SKY_CLASS { prior.sky_kept[i] } else { prior.sky[i] };
    let mut colors = Colors::of(&lin_c, cw, ch, &as_plane(&map, Known::Sky), &as_plane(&map, Known::NotSky));
    for _ in 1..PASSES {
        let joined: Vec<usize> = (0..w * h)
            .into_par_iter()
            .filter(|&i| {
                if map[i] != Known::Unknown {
                    return false;
                }
                let Some((sky, not)) = colors.at(((i % w) as f32 + 0.5) / w as f32, ((i / w) as f32 + 0.5) / h as f32) else { return false };
                let p = lin_p[i];
                (treeish(prior.labels[i]) || grow_p(i) >= CAP.1)
                    && chroma_distance(p, sky) < HUE.0
                    && matches!(project(p, sky, not, floor), Some((a, off)) if (CLEARLY..=BEYOND.0).contains(&a) && off < OFF_LINE.0)
            })
            .collect();
        if joined.is_empty() {
            break;
        }
        joined.into_iter().for_each(|i| map[i] = Known::Sky);
        colors = Colors::of(&lin_c, cw, ch, &as_plane(&map, Known::Sky), &as_plane(&map, Known::NotSky));
    }
    let m = outline;
    let negated_map = negated(m, prior, negatives);
    let near_negative = |u: f32, v: f32| negated_map[((v * h as f32) as usize).min(h - 1) * w + ((u * w as f32) as usize).min(w - 1)];
    let sure: Vec<bool> = match hold {
        Hold::Sure => {
            let mut sure: Vec<bool> = prior.labels.iter().zip(m).map(|(&l, &o)| l == SKY_CLASS && o > 0.5).collect();
            mark_pockets(m, prior, &mut sure);
            sure
        }
        Hold::None => vec![false; w * h],
    };
    let alpha_at = |x: usize, y: usize| -> f32 {
        let i = (y * h / fh).min(h - 1) * w + (x * w / fw).min(w - 1);
        match map[i] {
            Known::Sky => 1.0,
            Known::NotSky => 0.0,
            Known::Unknown => {
                let p = linear.px[y * fw + x];
                let (u, v) = ((x as f32 + 0.5) / fw as f32, (y as f32 + 0.5) / fh as f32);
                let local = colors.at(u, v);
                let projected = local.and_then(|(sky, not)| project(p, sky, not, floor).map(|t| (t, sky)));
                let a = projected.map_or(m[i], |((a, off), sky)| share(a, off) * hue(p, sky, a));
                // Both floors are for a pixel darker than the local sky and nowhere near a
                // person's word that it is not sky.
                let dark = || local.is_some_and(|(sky, _)| luminance(p) < luminance(sky));
                let (a, dark, negated) = if treeish(prior.labels[i]) {
                    if !sure[i] {
                        return a;
                    }
                    (a, dark(), near_negative(u, v))
                } else {
                    let (dark, negated) = (dark(), near_negative(u, v));
                    (bounded(a, sample(&prior.sky, w, h, u, v), m[i] > 0.5, dark && !negated, negated), dark, negated)
                };
                match projected {
                    Some(((t, _), sky)) if sure[i] && dark && !negated => {
                        // The place on the line from the frame's pixel; whether it is the sky's
                        // colour at all from the preview's, whose noise is averaged out.
                        let q = lin_p[i];
                        let off = local.and_then(|(sky, not)| project(q, sky, not, floor)).map_or(1.0, |(_, off)| off);
                        a.max(
                            ramp(sample(&prior.sky_kept, w, h, u, v), FLOOR.0, FLOOR.1)
                                * ramp(t, LINE_FLOOR.0, LINE_FLOOR.1)
                                * hue(q, sky, 1.0)
                                * (1.0 - ramp(off, OFF_LINE.0, OFF_LINE.1)),
                        )
                    }
                    _ => a,
                }
            }
        }
    };
    let guide_at = |x: usize, y: usize| -> f32 { (luminance(linear.px[y * fw + x]).max(0.0) / y_sky).powf(1.0 / 2.2) };
    let unknown_near = |x0: usize, y0: usize, x1: usize, y1: usize| -> bool {
        let (px0, py0) = (x0 * w / fw, y0 * h / fh);
        let (px1, py1) = (((x1 * w).div_ceil(fw)).min(w), ((y1 * h).div_ceil(fh)).min(h));
        (py0..py1).any(|py| (px0..px1).any(|px| map[py * w + px] == Known::Unknown))
    };
    // The matte over a region of the frame, filtered, the filter's margin taken from beyond it.
    let region = |x0: usize, y0: usize, x1: usize, y1: usize| -> Vec<f32> {
        let margin = 2 * RADIUS + 2;
        let (ex0, ey0) = (x0.saturating_sub(margin), y0.saturating_sub(margin));
        let (ex1, ey1) = ((x1 + margin).min(fw), (y1 + margin).min(fh));
        let (rw, rh) = (ex1 - ex0, ey1 - ey0);
        let (mut a, mut g) = (vec![0.0f32; rw * rh], vec![0.0f32; rw * rh]);
        a.par_chunks_mut(rw).zip(g.par_chunks_mut(rw)).enumerate().for_each(|(ry, (ar, gr))| {
            for rx in 0..rw {
                ar[rx] = alpha_at(ex0 + rx, ey0 + ry);
                gr[rx] = guide_at(ex0 + rx, ey0 + ry);
            }
        });
        let f = guided_filter_gray(&g, &a, rw, rh, RADIUS, EPS);
        (y0..y1).flat_map(|y| f[(y - ey0) * rw + x0 - ex0..(y - ey0) * rw + x1 - ex0].iter().map(|v| v.clamp(0.0, 1.0)).collect::<Vec<_>>()).collect()
    };
    let (ow, oh) = (out_w.max(1), out_h.max(1));
    if fw * fh <= ow * oh {
        let full = if unknown_near(0, 0, fw, fh) { region(0, 0, fw, fh) } else { (0..fw * fh).map(|i| alpha_at(i % fw, i / fw)).collect() };
        return Some(resampled(&full, fw, fh, ow, oh));
    }
    // A block of the output, averaged from the frame's pixels under it.
    let block = |bx: usize, by: usize| -> Vec<f32> {
        let (ox0, oy0) = (bx * BLOCK, by * BLOCK);
        let (ox1, oy1) = ((ox0 + BLOCK).min(ow), (oy0 + BLOCK).min(oh));
        let (x0, y0) = (span(ox0, ow, fw).0, span(oy0, oh, fh).0);
        let (x1, y1) = (span(ox1 - 1, ow, fw).1, span(oy1 - 1, oh, fh).1);
        let rw = x1 - x0;
        let margin = 2 * RADIUS + 2;
        let full = if unknown_near(x0.saturating_sub(margin), y0.saturating_sub(margin), (x1 + margin).min(fw), (y1 + margin).min(fh)) {
            region(x0, y0, x1, y1)
        } else {
            (y0..y1).flat_map(|y| (x0..x1).map(move |x| (x, y))).map(|(x, y)| alpha_at(x, y)).collect()
        };
        let mut out = Vec::with_capacity((ox1 - ox0) * (oy1 - oy0));
        for oy in oy0..oy1 {
            let (ya, yb) = span(oy, oh, fh);
            for ox in ox0..ox1 {
                let (xa, xb) = span(ox, ow, fw);
                let acc: f32 = (ya..yb).map(|y| full[(y - y0) * rw + xa - x0..(y - y0) * rw + xb - x0].iter().sum::<f32>()).sum();
                out.push(acc / ((yb - ya) * (xb - xa)) as f32);
            }
        }
        out
    };
    let mut data = vec![0.0f32; ow * oh];
    data.par_chunks_mut(BLOCK * ow).enumerate().for_each(|(by, rows)| {
        let done: Vec<Vec<f32>> = (0..ow.div_ceil(BLOCK)).into_par_iter().map(|bx| block(bx, by)).collect();
        for (bx, b) in done.iter().enumerate() {
            let ox0 = bx * BLOCK;
            let bw = (ox0 + BLOCK).min(ow) - ox0;
            for (k, row) in b.chunks(bw).enumerate() {
                rows[k * ow + ox0..k * ow + ox0 + bw].copy_from_slice(row);
            }
        }
    });
    Some(data)
}

#[cfg(test)]
mod tests;
