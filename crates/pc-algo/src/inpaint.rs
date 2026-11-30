//! Hole filling for Spot Healing: patch-based completion, proximity match and texture synthesis.
//!
//! * [`complete`], content-aware fill: the multi-scale "space-time completion" EM scheme of
//!   Y. Wexler, E. Shechtman, M. Irani, *Space-Time Completion of Video*, IEEE TPAMI 2007, with the
//!   nearest-neighbour field computed by C. Barnes, E. Shechtman, A. Finkelstein, D. B. Goldman,
//!   *PatchMatch: A Randomized Correspondence Algorithm for Structural Image Editing*, SIGGRAPH 2009
//!   (random init, propagation, exponentially shrinking random search). Each EM iteration finds, for
//!   every patch overlapping the hole, its most similar fully-known patch, then re-estimates hole
//!   pixels by a similarity-weighted vote of the overlapping matches. Coarse-to-fine over an image
//!   pyramid (the coarsest level is initialised by membrane interpolation), so large holes stay cheap.
//! * [`best_offset`], proximity match: the single displacement whose surrounding ring best matches the
//!   ring around the hole (sum of squared differences), i.e. an automatic Healing Brush source.
//! * [`synthesize`], create texture: patch-based texture synthesis in the style of A. Efros,
//!   W. Freeman, *Image Quilting for Texture Synthesis and Transfer*, SIGGRAPH 2001 (blocks picked from
//!   random candidates by overlap error, feathered overlap instead of a min-cut seam).
//!
//! All functions take interleaved `w × h × ch` normalised floats (any colour model/depth) and a
//! `w × h` hole mask, and return a full buffer equal to the input outside the hole. They are
//! deterministic (fixed-seed hash RNG, results independent of thread count).

use crate::poisson::membrane_fill;

/// Below this many grid cells a level runs single-threaded (thread hand-off costs more than it saves).
#[cfg(not(target_arch = "wasm32"))]
const PAR_MIN: usize = 128 * 128;

/// SplitMix64: tiny deterministic RNG.
#[derive(Clone)]
struct Rng(u64);
impl Rng {
    fn new(seed: u64) -> Self {
        Rng(seed ^ 0x9E37_79B9_7F4A_7C15)
    }
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    /// Uniform integer in `lo..=hi`.
    fn range(&mut self, lo: i32, hi: i32) -> i32 {
        if hi <= lo {
            return lo;
        }
        lo + (self.next() % (hi - lo + 1) as u64) as i32
    }
}

/// Parameters for [`complete`].
#[derive(Clone, Debug, PartialEq)]
pub struct CompleteParams {
    /// Patch radius (patches are `2r+1` square).
    pub patch_radius: usize,
    /// EM iterations at the coarsest level (finer levels use fewer, down to `min_em_iters`).
    pub em_iters: usize,
    pub min_em_iters: usize,
    /// PatchMatch passes per EM iteration.
    pub pm_iters: usize,
    /// Levels where the hole is wider than this (in that level's pixels) only *refine* the upsampled
    /// match field (one local PatchMatch pass and one vote), which keeps big holes tractable: the
    /// structure is decided at coarse scale, fine levels just add detail.
    pub refine_extent: usize,
    pub seed: u64,
}

impl Default for CompleteParams {
    fn default() -> Self {
        // local-image: full EM up to 400 px holes (was 96), which left big fills blurry.
        Self { patch_radius: 3, em_iters: 8, min_em_iters: 2, pm_iters: 2, refine_extent: 400, seed: 1 }
    }
}

/// One pyramid level.
#[derive(Clone)]
struct Level {
    w: usize,
    h: usize,
    img: Vec<f32>,
    hole: Vec<bool>,
}

/// A hole at most `1 / THIN_RATIO` as thick as its bounds are long (a wire, a string, a hair) is
/// thin: its pyramid stops by thickness, not by bounds, since shrunk until its bounds are a few
/// patches across it swallows its surroundings and the fill keeps the removed object's outline.
const THIN_RATIO: usize = 4;

/// How thick a hole is: twice the greatest distance from a hole pixel to the nearest pixel that is
/// not one (the image boundary counts as not hole).
fn hole_thickness(w: usize, (x0, y0, x1, y1): (usize, usize, usize, usize), hole: &[bool]) -> usize {
    let (bw, bh) = (x1 - x0, y1 - y0);
    let Some(gw) = bw.checked_add(2) else { return usize::MAX };
    let Some(gh) = bh.checked_add(2) else { return usize::MAX };
    let Some(len) = gw.checked_mul(gh) else { return usize::MAX };
    let outside: Vec<bool> = (0..len)
        .map(|i| {
            let (x, y) = (i % gw, i / gw);
            x == 0 || y == 0 || x > bw || y > bh || !hole[(y0 + y - 1) * w + x0 + x - 1]
        })
        .collect();
    let deepest = li_matte::distance::edt(&outside, gw, gh).into_iter().fold(0.0f32, f32::max);
    (2.0 * deepest).ceil() as usize
}

fn downsample(l: &Level, ch: usize) -> Level {
    let (w, h) = (l.w.div_ceil(2), l.h.div_ceil(2));
    let mut img = vec![0.0f32; w * h * ch];
    let mut hole = vec![false; w * h];
    for y in 0..h {
        for x in 0..w {
            let mut n = 0.0f32;
            let o = (y * w + x) * ch;
            for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                let (sx, sy) = (x * 2 + dx, y * 2 + dy);
                if sx >= l.w || sy >= l.h {
                    continue;
                }
                let si = sy * l.w + sx;
                if l.hole[si] {
                    hole[y * w + x] = true;
                } else {
                    for c in 0..ch {
                        img[o + c] += l.img[si * ch + c];
                    }
                    n += 1.0;
                }
            }
            if n > 0.0 {
                for c in 0..ch {
                    img[o + c] /= n;
                }
            }
        }
    }
    Level { w, h, img, hole }
}

/// Summed-area table of a boolean grid (`(w+1) × (h+1)`).
fn integral(w: usize, h: usize, m: &[bool]) -> Vec<u32> {
    let mut s = vec![0u32; (w + 1) * (h + 1)];
    for y in 0..h {
        let mut row = 0u32;
        for x in 0..w {
            row += u32::from(m[y * w + x]);
            s[(y + 1) * (w + 1) + x + 1] = s[y * (w + 1) + x + 1] + row;
        }
    }
    s
}

/// Count of set cells in the clipped window `[x0, x1) × [y0, y1)`.
fn window_count(s: &[u32], gw: usize, gh: usize, x0: i32, y0: i32, x1: i32, y1: i32) -> u32 {
    let (x0, y0) = (x0.max(0) as usize, y0.max(0) as usize);
    let (x1, y1) = ((x1.max(0) as usize).min(gw), (y1.max(0) as usize).min(gh));
    if x1 <= x0 || y1 <= y0 {
        return 0;
    }
    let w1 = gw + 1;
    s[y1 * w1 + x1] + s[y0 * w1 + x0] - s[y0 * w1 + x1] - s[y1 * w1 + x0]
}

fn hole_bbox(w: usize, h: usize, hole: &[bool]) -> Option<(usize, usize, usize, usize)> {
    let mut b: Option<(usize, usize, usize, usize)> = None;
    for y in 0..h {
        for x in 0..w {
            if hole[y * w + x] {
                b = Some(match b {
                    None => (x, y, x + 1, y + 1),
                    Some((x0, y0, x1, y1)) => (x0.min(x), y0.min(y), x1.max(x + 1), y1.max(y + 1)),
                });
            }
        }
    }
    b
}

/// Per-level PatchMatch/EM state.
struct Solver<'a> {
    w: usize,
    h: usize,
    ch: usize,
    r: i32,
    img: &'a mut Vec<f32>,
    hole: &'a [bool],
    /// Valid source centres: the whole patch is inside the grid and contains no hole pixel.
    valid: Vec<bool>,
    valid_list: Vec<(i32, i32)>,
    /// Target centres (patch overlaps the hole), row-major.
    targets: Vec<bool>,
    /// Cancellation: checked per row band; a cancelled solve's output is discarded.
    ctl: lightcraft_sysmem::jobs::Interrupt<'a>,
}

impl Solver<'_> {
    #[inline]
    fn is_valid(&self, x: i32, y: i32) -> bool {
        x >= 0 && y >= 0 && (x as usize) < self.w && (y as usize) < self.h && self.valid[y as usize * self.w + x as usize]
    }

    /// SSD between the (clipped) target patch at `t` and the source patch at `s`, per sample.
    fn dist(&self, t: (i32, i32), s: (i32, i32), cutoff: f32) -> f32 {
        let (w, h, ch, r) = (self.w as i32, self.h as i32, self.ch, self.r);
        let full = ((2 * r + 1) * (2 * r + 1)) as f32 * ch as f32;
        let mut sum = 0.0f32;
        let mut n = 0usize;
        for dy in -r..=r {
            let ty = t.1 + dy;
            if ty < 0 || ty >= h {
                continue;
            }
            let sy = s.1 + dy;
            for dx in -r..=r {
                let tx = t.0 + dx;
                if tx < 0 || tx >= w {
                    continue;
                }
                let ti = (ty as usize * self.w + tx as usize) * ch;
                let si = (sy as usize * self.w + (s.0 + dx) as usize) * ch;
                for c in 0..ch {
                    let d = self.img[ti + c] - self.img[si + c];
                    sum += d * d;
                }
                n += ch;
            }
            // Early out: the mean can only be ≥ sum / (full patch size).
            if sum > cutoff * full {
                return f32::INFINITY;
            }
        }
        if n == 0 { f32::INFINITY } else { sum / n as f32 }
    }

    /// One PatchMatch pass over all target rows, in parallel bands (each band propagates within itself).
    fn patchmatch(&self, nnf: &mut [(i32, i32)], cost: &mut [f32], pass: usize, seed: u64, search_radius: i32) {
        const BAND: usize = 16;
        let w = self.w;
        let reverse = pass % 2 == 1;
        let band_fn = |bi: usize, nn: &mut [(i32, i32)], co: &mut [f32]| {
            if self.ctl.cancelled() {
                return;
            }
            let mut rng = Rng::new(seed ^ (bi as u64).wrapping_mul(0x2545_F491_4F6C_DD1D) ^ ((pass as u64) << 40));
            let y0 = bi * BAND;
            let rows = nn.len() / w;
            let step: i32 = if reverse { -1 } else { 1 };
            for ry in 0..rows {
                let ly = if reverse { rows - 1 - ry } else { ry };
                let y = y0 + ly;
                for rx in 0..w {
                    let x = if reverse { w - 1 - rx } else { rx };
                    let li = ly * w + x;
                    if !self.targets[y * w + x] {
                        continue;
                    }
                    let t = (x as i32, y as i32);
                    let (mut best, mut bc) = (nn[li], co[li]);
                    // Propagation from the already-visited neighbours (within this band).
                    let nx = x as i32 - step;
                    if nx >= 0 && (nx as usize) < w {
                        let c = nn[ly * w + nx as usize];
                        let cand = (c.0 + step, c.1);
                        if self.is_valid(cand.0, cand.1) && cand != best {
                            let d = self.dist(t, cand, bc);
                            if d < bc {
                                (best, bc) = (cand, d);
                            }
                        }
                    }
                    let nly = ly as i32 - step;
                    if nly >= 0 && (nly as usize) < rows {
                        let c = nn[nly as usize * w + x];
                        let cand = (c.0, c.1 + step);
                        if self.is_valid(cand.0, cand.1) && cand != best {
                            let d = self.dist(t, cand, bc);
                            if d < bc {
                                (best, bc) = (cand, d);
                            }
                        }
                    }
                    // Random search in exponentially shrinking windows.
                    let mut rad = search_radius;
                    while rad >= 1 {
                        let cand = (best.0 + rng.range(-rad, rad), best.1 + rng.range(-rad, rad));
                        if self.is_valid(cand.0, cand.1) && cand != best {
                            let d = self.dist(t, cand, bc);
                            if d < bc {
                                (best, bc) = (cand, d);
                            }
                        }
                        rad /= 2;
                    }
                    nn[li] = best;
                    co[li] = bc;
                }
            }
        };
        #[cfg(not(target_arch = "wasm32"))]
        if w * self.h >= PAR_MIN {
            use rayon::prelude::*;
            nnf.par_chunks_mut(BAND * w).zip(cost.par_chunks_mut(BAND * w)).enumerate().for_each(|(bi, (nn, co))| band_fn(bi, nn, co));
            return;
        }
        for (bi, (nn, co)) in nnf.chunks_mut(BAND * w).zip(cost.chunks_mut(BAND * w)).enumerate() {
            band_fn(bi, nn, co);
        }
    }

    /// Re-estimate hole pixels by a similarity-weighted vote of all overlapping patch matches.
    fn vote(&mut self, nnf: &[(i32, i32)], cost: &[f32]) {
        self.vote_sharp(nnf, cost, 0.75, 0.0);
    }

    /// The robust cost scale: the `q`-quantile of the target patches' match costs.
    fn cost_scale(&self, cost: &[f32], q: f32) -> f32 {
        let mut cs: Vec<f32> = cost.iter().zip(&self.targets).filter(|(c, t)| **t && c.is_finite()).map(|(c, _)| *c).collect();
        if cs.is_empty() {
            return 1.0;
        }
        let k = ((cs.len() as f32 * q) as usize).min(cs.len() - 1);
        let (_, v, _) = cs.select_nth_unstable_by(k, |a, b| a.total_cmp(b));
        v.max(1e-6)
    }

    /// The vote for one pixel (hole or not): similarity-weighted (scale from the `q` quantile) and,
    /// with `spatial > 0`, favouring patches centred near the pixel (σ = `spatial` patch radii),
    /// which keeps the final pass sharp.
    fn vote_at(&self, nnf: &[(i32, i32)], cost: &[f32], x: usize, y: usize, sigma2: f32, spatial: f32, out: &mut [f32]) -> bool {
        let (w, h, ch, r) = (self.w, self.h, self.ch, self.r);
        out.iter_mut().for_each(|v| *v = 0.0);
        let mut wsum = 0.0f32;
        let sp2 = (spatial * r as f32).powi(2).max(1e-6);
        for dy in -r..=r {
            let ty = y as i32 + dy;
            if ty < 0 || ty as usize >= h {
                continue;
            }
            for dx in -r..=r {
                let tx = x as i32 + dx;
                if tx < 0 || tx as usize >= w {
                    continue;
                }
                let ti = ty as usize * w + tx as usize;
                if !self.targets[ti] || !cost[ti].is_finite() {
                    continue;
                }
                let s = nnf[ti];
                let (sx, sy) = (s.0 - dx, s.1 - dy);
                if sx < 0 || sy < 0 || sx as usize >= w || sy as usize >= h {
                    continue;
                }
                let mut wt = (-cost[ti] / (2.0 * sigma2)).exp().max(1e-8);
                if spatial > 0.0 {
                    wt *= (-((dx * dx + dy * dy) as f32) / (2.0 * sp2)).exp();
                }
                let si = (sy as usize * w + sx as usize) * ch;
                for c in 0..ch {
                    out[c] += self.img[si + c] * wt;
                }
                wsum += wt;
            }
        }
        if wsum > 0.0 {
            out.iter_mut().for_each(|v| *v /= wsum);
            true
        } else {
            false
        }
    }

    /// [`Solver::vote`] with an explicit cost quantile and spatial falloff (see [`Solver::vote_at`]).
    fn vote_sharp(&mut self, nnf: &[(i32, i32)], cost: &[f32], q: f32, spatial: f32) {
        let (w, h, ch, r) = (self.w, self.h, self.ch, self.r);
        let _ = r;
        let sigma2 = self.cost_scale(cost, q);
        if spatial > 0.0 || q != 0.75 {
            let this = &*self;
            let row = |y: usize| -> Vec<(usize, Vec<f32>)> {
                let mut out = Vec::new();
                let mut v = vec![0.0f32; ch];
                for x in 0..w {
                    if this.hole[y * w + x] && this.vote_at(nnf, cost, x, y, sigma2, spatial, &mut v) {
                        out.push((x, v.clone()));
                    }
                }
                out
            };
            #[cfg(not(target_arch = "wasm32"))]
            let rows: Vec<Vec<(usize, Vec<f32>)>> = {
                use rayon::prelude::*;
                (0..h).into_par_iter().map(row).collect()
            };
            #[cfg(target_arch = "wasm32")]
            let rows: Vec<Vec<(usize, Vec<f32>)>> = (0..h).map(row).collect();
            for (y, r) in rows.into_iter().enumerate() {
                for (x, v) in r {
                    self.img[(y * w + x) * ch..(y * w + x + 1) * ch].copy_from_slice(&v);
                }
            }
            return;
        }
        let img = &*self.img;
        let row = |y: usize| -> Vec<(usize, Vec<f32>)> {
            let mut out = Vec::new();
            if self.ctl.cancelled() {
                return out;
            }
            for x in 0..w {
                if !self.hole[y * w + x] {
                    continue;
                }
                let mut acc = vec![0.0f32; ch];
                let mut wsum = 0.0f32;
                for dy in -r..=r {
                    let ty = y as i32 + dy;
                    if ty < 0 || ty as usize >= h {
                        continue;
                    }
                    for dx in -r..=r {
                        let tx = x as i32 + dx;
                        if tx < 0 || tx as usize >= w {
                            continue;
                        }
                        let ti = ty as usize * w + tx as usize;
                        if !self.targets[ti] || !cost[ti].is_finite() {
                            continue;
                        }
                        let s = nnf[ti];
                        let (sx, sy) = (s.0 - dx, s.1 - dy);
                        let wt = (-cost[ti] / (2.0 * sigma2)).exp().max(1e-8);
                        let si = (sy as usize * w + sx as usize) * ch;
                        for c in 0..ch {
                            acc[c] += img[si + c] * wt;
                        }
                        wsum += wt;
                    }
                }
                if wsum > 0.0 {
                    acc.iter_mut().for_each(|v| *v /= wsum);
                    out.push((x, acc));
                }
            }
            out
        };
        #[cfg(not(target_arch = "wasm32"))]
        let rows: Vec<Vec<(usize, Vec<f32>)>> = if w * h >= PAR_MIN {
            use rayon::prelude::*;
            (0..h).into_par_iter().map(row).collect()
        } else {
            (0..h).map(row).collect()
        };
        #[cfg(target_arch = "wasm32")]
        let rows: Vec<Vec<(usize, Vec<f32>)>> = (0..h).map(row).collect();
        for (y, r) in rows.into_iter().enumerate() {
            for (x, v) in r {
                self.img[(y * w + x) * ch..(y * w + x + 1) * ch].copy_from_slice(&v);
            }
        }
    }
}

/// local-image: Poisson seam correction. The synthesised texture is evaluated (voted) on a ring
/// of 2 px just outside the hole; the mismatch with the real pixels there is interpolated
/// harmonically into the hole and added, so the fill matches its surroundings with no visible
/// border while keeping its own detail (P. Pérez, M. Gangnet, A. Blake, "Poisson Image
/// Editing", SIGGRAPH 2003, membrane form).
fn seam_correct(solver: &mut Solver, nnf: &[(i32, i32)], cost: &[f32]) {
    let (w, h, ch) = (solver.w, solver.h, solver.ch);
    let sigma2 = solver.cost_scale(cost, 0.25);
    // Ring: non-hole pixels within 2 px of the hole.
    let mut ring = vec![false; w * h];
    for y in 0..h {
        for x in 0..w {
            if solver.hole[y * w + x] {
                continue;
            }
            'n: for dy in -2i32..=2 {
                for dx in -2i32..=2 {
                    let (nx, ny) = (x as i32 + dx, y as i32 + dy);
                    if nx >= 0 && ny >= 0 && (nx as usize) < w && (ny as usize) < h && solver.hole[ny as usize * w + nx as usize] {
                        ring[y * w + x] = true;
                        break 'n;
                    }
                }
            }
        }
    }
    let mut diff = vec![0.0f32; w * h * ch];
    let mut v = vec![0.0f32; ch];
    let mut any = false;
    for i in 0..w * h {
        if ring[i] && solver.vote_at(nnf, cost, i % w, i / w, sigma2, 0.6, &mut v) {
            for c in 0..ch {
                diff[i * ch + c] = solver.img[i * ch + c] - v[c];
            }
            any = true;
        }
    }
    if !any {
        return;
    }
    let corr = membrane_fill(w, h, ch, &diff, solver.hole);
    for i in 0..w * h {
        if solver.hole[i] {
            for c in 0..ch {
                solver.img[i * ch + c] += corr[i * ch + c];
            }
        }
    }
}

/// Content-aware completion of `hole` (see module docs). Returns `None` when there is no fully-known
/// patch to copy from (the caller can fall back to [`membrane_fill`]).
pub fn complete(w: usize, h: usize, ch: usize, img: &[f32], hole: &[bool], p: &CompleteParams) -> Option<Vec<f32>> {
    // Never cancelled, so never `Err`.
    complete_with(w, h, ch, img, hole, p, &lightcraft_sysmem::jobs::Interrupt::NONE).unwrap_or(None)
}

/// [`complete`] that can be cancelled (checked per EM iteration, PatchMatch pass and row band)
/// and reports progress (by pyramid level). `Err(Cancelled)` when `ctl` was cancelled.
pub fn complete_with(
    w: usize,
    h: usize,
    ch: usize,
    img: &[f32],
    hole: &[bool],
    p: &CompleteParams,
    ctl: &lightcraft_sysmem::jobs::Interrupt,
) -> Result<Option<Vec<f32>>, lightcraft_sysmem::jobs::Cancelled> {
    // Checked: wrapped products must not let tiny buffers pass for huge dimensions.
    assert_eq!(w.checked_mul(h).and_then(|n| n.checked_mul(ch)), Some(img.len()));
    assert_eq!(w.checked_mul(h), Some(hole.len()));
    let Some((bx0, by0, bx1, by1)) = hole_bbox(w, h, hole) else { return Ok(Some(img.to_vec())) };
    let r = p.patch_radius.max(1);
    let psz = 2 * r + 1;
    // Pyramid: shrink until the hole is a few patches across.
    let mut levels = vec![Level { w, h, img: img.to_vec(), hole: hole.to_vec() }];
    let mut ext = (bx1 - bx0).max(by1 - by0);
    let thickness = hole_thickness(w, (bx0, by0, bx1, by1), hole);
    let thin = thickness.saturating_mul(THIN_RATIO) <= ext;
    if thin {
        ext = thickness;
    }
    let mut exts = vec![ext];
    while let Some(l) = levels.last() {
        ctl.check()?;
        if ext <= 2 * psz || l.w / 2 < 3 * psz || l.h / 2 < 3 * psz {
            break;
        }
        let d = downsample(l, ch);
        levels.push(d);
        ext = ext.div_ceil(2);
        exts.push(ext);
    }
    let nlev = levels.len();
    let mut nnf: Vec<(i32, i32)> = Vec::new();
    let mut prev: Option<(usize, usize, Vec<f32>)> = None;
    let total_px: usize = levels.iter().map(|l| l.w * l.h).sum();
    let mut done_px = 0usize;
    for li in (0..nlev).rev() {
        ctl.check()?;
        let Level { w: lw, h: lh, img: mut limg, hole: lhole } = levels[li].clone();
        // Initialise the hole: membrane at the coarsest level, upsampled result elsewhere.
        match &prev {
            None => {
                let mut unknown = lhole.clone();
                // A thin hole's membrane starts a patch radius out, past the anti-aliased fringe or
                // halo a selection drawn close to the object leaves outside it.
                if thin {
                    for (u, d) in unknown.iter_mut().zip(li_matte::distance::edt(&lhole, lw, lh)) {
                        *u |= d <= r as f32;
                    }
                }
                let membrane = membrane_fill(lw, lh, ch, &limg, &unknown);
                for (i, inside) in lhole.iter().enumerate() {
                    if *inside {
                        limg[i * ch..(i + 1) * ch].copy_from_slice(&membrane[i * ch..(i + 1) * ch]);
                    }
                }
            }
            Some((pw, ph, pimg)) => {
                for y in 0..lh {
                    for x in 0..lw {
                        if lhole[y * lw + x] {
                            let (sx, sy) = ((x / 2).min(pw - 1), (y / 2).min(ph - 1));
                            let (d, s) = ((y * lw + x) * ch, (sy * pw + sx) * ch);
                            limg[d..d + ch].copy_from_slice(&pimg[s..s + ch]);
                        }
                    }
                }
            }
        }
        let ri = r as i32;
        let hs = integral(lw, lh, &lhole);
        let mut valid = vec![false; lw * lh];
        let mut valid_list = Vec::new();
        let mut targets = vec![false; lw * lh];
        for y in 0..lh as i32 {
            if y % 32 == 0 {
                ctl.check()?;
            }
            for x in 0..lw as i32 {
                let cnt = window_count(&hs, lw, lh, x - ri, y - ri, x + ri + 1, y + ri + 1);
                let inside = x >= ri && y >= ri && x + ri < lw as i32 && y + ri < lh as i32;
                let i = y as usize * lw + x as usize;
                if inside && cnt == 0 {
                    valid[i] = true;
                    valid_list.push((x, y));
                }
                targets[i] = cnt > 0;
            }
        }
        if valid_list.is_empty() {
            if li == 0 {
                return Ok(None);
            }
            prev = Some((lw, lh, limg));
            nnf.clear();
            continue;
        }
        let mut solver = Solver { w: lw, h: lh, ch, r: ri, img: &mut limg, hole: &lhole, valid, valid_list, targets, ctl: *ctl };
        // NNF init: upsampled from the coarser level where possible, random otherwise.
        let mut rng = Rng::new(p.seed ^ (li as u64) << 20);
        let pw_prev = prev.as_ref().map_or(0, |p| p.0);
        let old = std::mem::take(&mut nnf);
        let mut new_nnf = vec![(0i32, 0i32); lw * lh];
        for y in 0..lh {
            if y % 32 == 0 {
                ctl.check()?;
            }
            for x in 0..lw {
                if !solver.targets[y * lw + x] {
                    continue;
                }
                let mut cand = None;
                if !old.is_empty() && pw_prev > 0 {
                    let pi = (y / 2) * pw_prev + (x / 2);
                    if let Some(&(sx, sy)) = old.get(pi) {
                        let c = (sx * 2 + (x % 2) as i32, sy * 2 + (y % 2) as i32);
                        if solver.is_valid(c.0, c.1) {
                            cand = Some(c);
                        }
                    }
                }
                new_nnf[y * lw + x] = cand.unwrap_or_else(|| solver.valid_list[(rng.next() % solver.valid_list.len() as u64) as usize]);
            }
        }
        nnf = new_nnf;
        // local-image: re-synthesise the hole from the upsampled match field before iterating
        // (Wexler et al.), instead of starting from the blurry coarse pixels.
        if !old.is_empty() {
            let mut c0 = vec![f32::INFINITY; lw * lh];
            for (i, c) in c0.iter_mut().enumerate() {
                if solver.targets[i] {
                    *c = solver.dist(((i % lw) as i32, (i / lw) as i32), nnf[i], f32::INFINITY);
                }
            }
            solver.vote(&nnf, &c0);
        }
        let refine_only = li + 1 < nlev && exts[li] > p.refine_extent;
        let em = if li + 1 == nlev {
            p.em_iters
        } else if refine_only {
            1
        } else {
            (p.em_iters >> (nlev - 1 - li)).max(p.min_em_iters)
        };
        let em = if refine_only { 2 } else { em };
        let pm_iters = if refine_only { 1 } else { p.pm_iters };
        let full_search = (lw.max(lh)) as i32;
        let mut cost = vec![f32::INFINITY; lw * lh];
        for it in 0..em {
            // Costs change as hole pixels are re-estimated: refresh before each PatchMatch.
            for (i, c) in cost.iter_mut().enumerate() {
                if i % (lw * 32).max(1) == 0 {
                    ctl.check()?;
                }
                if solver.targets[i] {
                    *c = solver.dist(((i % lw) as i32, (i / lw) as i32), nnf[i], f32::INFINITY);
                }
            }
            // Wide random search on coarse levels / first iteration, local refinement afterwards.
            let radius = if refine_only {
                8
            } else if li + 1 == nlev || it == 0 {
                full_search
            } else {
                (4 * psz as i32).min(full_search)
            };
            for pass in 0..pm_iters {
                ctl.check()?;
                solver.patchmatch(&mut nnf, &mut cost, pass + it * pm_iters, p.seed.wrapping_add((li * 1000 + it) as u64), radius);
            }
            ctl.check()?;
            if li == 0 && it + 1 == em {
                // local-image: the final pass at full resolution votes sharply (low-cost matches,
                // patches centred near each pixel) so the fill keeps its texture, then the seam
                // against the surroundings is removed in the gradient domain.
                solver.vote_sharp(&nnf, &cost, 0.25, 0.6);
                seam_correct(&mut solver, &nnf, &cost);
            } else {
                solver.vote(&nnf, &cost);
            }
            ctl.check()?;
        }
        // Finer levels cost ~4× the previous one: weight progress by pixel count.
        done_px += lw * lh;
        ctl.progress(done_px as f32 / total_px.max(1) as f32);
        prev = Some((lw, lh, limg));
    }
    Ok(prev.map(|(_, _, img)| img))
}

/// Proximity match: the displacement `(dx, dy)` (within `max_radius`) whose surroundings best match the
/// ring of `ring` pixels around the hole, with the displaced hole fully inside the grid and outside the
/// hole. `None` if no displacement fits.
pub fn best_offset(w: usize, h: usize, ch: usize, img: &[f32], hole: &[bool], ring: usize, max_radius: i32) -> Option<(i32, i32)> {
    let (bx0, by0, bx1, by1) = hole_bbox(w, h, hole)?;
    let ring = ring.max(1) as i32;
    let hs = integral(w, h, hole);
    // Sample points: the hole's ring (dilated minus hole), subsampled for speed.
    let mut pts = Vec::new();
    let (x0, y0) = (bx0 as i32 - ring, by0 as i32 - ring);
    let (x1, y1) = (bx1 as i32 + ring, by1 as i32 + ring);
    for y in y0.max(0)..y1.min(h as i32) {
        for x in x0.max(0)..x1.min(w as i32) {
            if hole[y as usize * w + x as usize] {
                continue;
            }
            if window_count(&hs, w, h, x - ring, y - ring, x + ring + 1, y + ring + 1) > 0 {
                pts.push((x, y));
            }
        }
    }
    let stride = (pts.len() / 2000).max(1);
    let pts: Vec<(i32, i32)> = pts.into_iter().step_by(stride).collect();
    let eval = |dx: i32, dy: i32| -> Option<f32> {
        let (hx0, hy0, hx1, hy1) = (x0 + dx, y0 + dy, x1 + dx, y1 + dy);
        let inside = hx0 >= 0 && hy0 >= 0 && hx1 <= w as i32 && hy1 <= h as i32;
        if (dx, dy) == (0, 0) || !inside || window_count(&hs, w, h, hx0, hy0, hx1, hy1) != 0 {
            return None;
        }
        let mut e = 0.0f32;
        for &(x, y) in &pts {
            let (a, b) = ((y as usize * w + x as usize) * ch, ((y + dy) as usize * w + (x + dx) as usize) * ch);
            for c in 0..ch {
                let d = img[a + c] - img[b + c];
                e += d * d;
            }
        }
        // Mild preference for nearer sources on ties.
        Some(e / pts.len().max(1) as f32 * (1.0 + 1e-3 * ((dx * dx + dy * dy) as f32).sqrt() / max_radius.max(1) as f32))
    };
    // Coarse grid over the search window, then a full-resolution refinement around the winner.
    let step = (max_radius / 24).max(1);
    let mut best: Option<((i32, i32), f32)> = None;
    let consider = |dx: i32, dy: i32, best: &mut Option<((i32, i32), f32)>| {
        if let Some(e) = eval(dx, dy)
            && best.is_none_or(|(_, be)| e < be)
        {
            *best = Some(((dx, dy), e));
        }
    };
    let mut dy = -max_radius;
    while dy <= max_radius {
        let mut dx = -max_radius;
        while dx <= max_radius {
            consider(dx, dy, &mut best);
            dx += step;
        }
        dy += step;
    }
    if step > 1
        && let Some(((bx, by), _)) = best
    {
        for dy in (by - step)..=(by + step) {
            for dx in (bx - step)..=(bx + step) {
                consider(dx, dy, &mut best);
            }
        }
    }
    best.map(|b| b.0)
}

/// Create texture: fill the hole with blocks of surrounding texture (see module docs).
pub fn synthesize(w: usize, h: usize, ch: usize, img: &[f32], hole: &[bool], block: usize, seed: u64) -> Vec<f32> {
    let mut out = img.to_vec();
    let Some((bx0, by0, bx1, by1)) = hole_bbox(w, h, hole) else { return out };
    // A block larger than the image fits no candidate either way: the clamp keeps the i32 math in range.
    let b = block.clamp(4, w.max(h).max(4)) as i32;
    let ov = (b / 3).max(1);
    let hs = integral(w, h, hole);
    // Candidate block origins: whole block (with overlap) inside the grid and outside the hole.
    let mut cands = Vec::new();
    for y in ov..(h as i32 - b - ov) {
        for x in ov..(w as i32 - b - ov) {
            if window_count(&hs, w, h, x - ov, y - ov, x + b + ov, y + b + ov) == 0 {
                cands.push((x, y));
            }
        }
    }
    if cands.is_empty() {
        return membrane_fill(w, h, ch, img, hole);
    }
    let mut filled: Vec<bool> = hole.iter().map(|x| !x).collect();
    let mut rng = Rng::new(seed);
    let mut by = by0 as i32;
    while by < by1 as i32 {
        let mut bx = bx0 as i32;
        while bx < bx1 as i32 {
            if window_count(&hs, w, h, bx, by, bx + b, by + b) > 0 {
                // Pick the candidate whose block best agrees with already-known pixels around/inside.
                let mut best = (cands[0], f32::INFINITY);
                for _ in 0..48 {
                    let c = cands[(rng.next() % cands.len() as u64) as usize];
                    let (mut e, mut n) = (0.0f32, 0u32);
                    for y in (by - ov)..(by + b + ov) {
                        for x in (bx - ov)..(bx + b + ov) {
                            if x < 0 || y < 0 || x >= w as i32 || y >= h as i32 || !filled[y as usize * w + x as usize] {
                                continue;
                            }
                            let (a, s) = ((y as usize * w + x as usize) * ch, ((y - by + c.1) as usize * w + (x - bx + c.0) as usize) * ch);
                            for k in 0..ch {
                                let d = out[a + k] - img[s + k];
                                e += d * d;
                            }
                            n += 1;
                        }
                    }
                    let e = if n == 0 { 0.0 } else { e / n as f32 };
                    if e < best.1 {
                        best = (c, e);
                    }
                }
                let c = best.0;
                for y in (by - ov)..(by + b + ov) {
                    for x in (bx - ov)..(bx + b + ov) {
                        if x < 0 || y < 0 || x >= w as i32 || y >= h as i32 {
                            continue;
                        }
                        let i = y as usize * w + x as usize;
                        if !hole[i] {
                            continue;
                        }
                        let (a, s) = (i * ch, ((y - by + c.1) as usize * w + (x - bx + c.0) as usize) * ch);
                        // Feather into already-synthesised overlap.
                        let k = if filled[i] { 0.5 } else { 1.0 };
                        for q in 0..ch {
                            out[a + q] += (img[s + q] - out[a + q]) * k;
                        }
                        filled[i] = true;
                    }
                }
            }
            bx += b;
        }
        by += b;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A block size beyond `i32` falls back to the membrane fill instead of stepping backwards forever.
    #[test]
    fn a_huge_synthesis_block_does_not_hang() {
        let (w, h) = (8, 8);
        let img = vec![0.5f32; w * h];
        let mut hole = vec![false; w * h];
        hole[27] = true;
        assert_eq!(synthesize(w, h, 1, &img, &hole, usize::MAX, 1).len(), w * h);
    }

    #[test]
    fn thin_hole_thickness_measures_across_the_hole_including_canvas_edges() {
        let (w, h) = (240, 120);
        let band: Vec<bool> = (0..w * h).map(|i| (20..220).contains(&(i % w)) && (50..59).contains(&(i / w))).collect();
        assert!((9..=11).contains(&hole_thickness(w, hole_bbox(w, h, &band).unwrap(), &band)));
        let disc: Vec<bool> = (0..w * h).map(|i| ((i % w) as f32 - 120.0).hypot((i / w) as f32 - 60.0) < 20.0).collect();
        assert!((39..=42).contains(&hole_thickness(w, hole_bbox(w, h, &disc).unwrap(), &disc)));
        let edge: Vec<bool> = (0..w * h).map(|i| i / w < 9).collect();
        assert!((9..=11).contains(&hole_thickness(w, hole_bbox(w, h, &edge).unwrap(), &edge)));
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn thin_hole_fill_keeps_the_surrounding_pixels_and_is_thread_independent() {
        let (w, h) = (100, 60);
        let img: Vec<f32> = (0..w * h).map(|i| 0.2 + (i % w) as f32 / 200.0).collect();
        let hole: Vec<bool> = (0..w * h).map(|i| (10..90).contains(&(i % w)) && (28..32).contains(&(i / w))).collect();
        let run = |threads| {
            rayon::ThreadPoolBuilder::new()
                .num_threads(threads)
                .build()
                .unwrap()
                .install(|| complete(w, h, 1, &img, &hole, &CompleteParams::default()).unwrap())
        };
        let out = run(1);
        assert_eq!(out, run(4));
        for i in 0..w * h {
            if hole[i] {
                assert!((out[i] - img[i]).abs() < 0.03, "pixel {i}: {} vs {}", out[i], img[i]);
            } else {
                assert_eq!(out[i], img[i]);
            }
        }
    }

    /// Smooth gradient plus deterministic fine noise.
    fn texture(w: usize, h: usize) -> Vec<f32> {
        let mut rng = Rng::new(7);
        (0..w * h)
            .flat_map(|i| {
                let (x, y) = ((i % w) as f32, (i / w) as f32);
                let n = (rng.next() % 1000) as f32 / 1000.0 * 0.04 - 0.02;
                [0.3 + 0.004 * x + n, 0.5 + 0.002 * y + n, 0.4 + n]
            })
            .collect()
    }

    fn disc(w: usize, h: usize, cx: f32, cy: f32, r: f32) -> Vec<bool> {
        (0..w * h).map(|i| ((i % w) as f32 - cx).hypot((i / w) as f32 - cy) < r).collect()
    }

    fn hole_rmse(a: &[f32], b: &[f32], hole: &[bool], ch: usize) -> f32 {
        let (mut e, mut n) = (0.0f32, 0);
        for (i, hh) in hole.iter().enumerate() {
            if *hh {
                for c in 0..ch {
                    e += (a[i * ch + c] - b[i * ch + c]).powi(2);
                    n += 1;
                }
            }
        }
        (e / n as f32).sqrt()
    }

    #[test]
    fn completion_fills_blemish_from_texture() {
        let (w, h, ch) = (96, 96, 3);
        let clean = texture(w, h);
        let hole = disc(w, h, 48.0, 48.0, 9.0);
        let mut dirty = clean.clone();
        for (i, hh) in hole.iter().enumerate() {
            if *hh {
                dirty[i * ch..i * ch + ch].copy_from_slice(&[0.02, 0.02, 0.02]);
            }
        }
        let out = complete(w, h, ch, &dirty, &hole, &CompleteParams::default()).unwrap();
        let before = hole_rmse(&dirty, &clean, &hole, ch);
        let after = hole_rmse(&out, &clean, &hole, ch);
        assert!(after < 0.06 && after < before * 0.15, "rmse before {before} after {after}");
        // Outside the hole untouched.
        assert!(out.iter().zip(&dirty).zip(hole.iter().flat_map(|h| [*h; 3])).all(|((a, b), h)| h || a == b));
        // Deterministic.
        assert_eq!(out, complete(w, h, ch, &dirty, &hole, &CompleteParams::default()).unwrap());
    }

    /// A hole over a bright spot is filled from dimmer surroundings; the fill's level is corrected
    /// to meet its border, so no seam shows where the light changes.
    #[test]
    fn completion_leaves_no_seam_where_the_light_changes() {
        let (w, h) = (96, 96);
        let mut rng = Rng::new(11);
        let clean: Vec<f32> = (0..w * h)
            .map(|i| {
                let (x, y) = ((i % w) as f32 - 48.0, (i / w) as f32 - 48.0);
                0.5 + 0.3 * (-(x * x + y * y) / 800.0).exp() + (rng.next() % 1000) as f32 / 1000.0 * 0.04 - 0.02
            })
            .collect();
        let hole = disc(w, h, 48.0, 48.0, 16.0);
        let dirty: Vec<f32> = clean.iter().zip(&hole).map(|(c, h)| if *h { 0.0 } else { *c }).collect();
        let out = complete(w, h, 1, &dirty, &hole, &CompleteParams::default()).unwrap();
        // Mean step from the known 4-neighbours into each hole pixel on the border.
        let (mut step, mut n) = (0.0f32, 0);
        for i in (0..w * h).filter(|i| hole[*i]) {
            let known: Vec<f32> = [i - 1, i + 1, i - w, i + w].into_iter().filter(|j| !hole[*j]).map(|j| out[j]).collect();
            if !known.is_empty() {
                step += out[i] - known.iter().sum::<f32>() / known.len() as f32;
                n += 1;
            }
        }
        let step = step / n as f32;
        assert!(step.abs() < 0.028, "mean step into the fill at its border: {step}");
        // The interior keeps the noise texture: its Laplacian energy, relative to the clean
        // image's there, is about 0.38 with the sharp vote; a plain vote averages the noise down
        // to about 0.28.
        let interior = disc(w, h, 48.0, 48.0, 12.0);
        let energy = |img: &[f32]| {
            let lap: Vec<f32> = (0..w * h).filter(|i| interior[*i]).map(|i| 4.0 * img[i] - img[i - 1] - img[i + 1] - img[i - w] - img[i + w]).collect();
            lap.iter().map(|v| v * v).sum::<f32>() / lap.len() as f32
        };
        let texture = energy(&out) / energy(&clean);
        assert!(texture > 0.33, "fill interior texture relative to the clean noise: {texture}");
    }

    #[test]
    fn completion_continues_structure() {
        // Vertical stripes: the filled hole should keep the stripes (not a blur).
        let (w, h, ch) = (80, 80, 1);
        let clean: Vec<f32> = (0..w * h).map(|i| if (i % w / 4) % 2 == 0 { 0.2 } else { 0.8 }).collect();
        let hole = disc(w, h, 40.0, 40.0, 7.0);
        let dirty: Vec<f32> = clean.iter().zip(&hole).map(|(c, h)| if *h { 0.5 } else { *c }).collect();
        let out = complete(w, h, ch, &dirty, &hole, &CompleteParams::default()).unwrap();
        let err = hole_rmse(&out, &clean, &hole, ch);
        assert!(err < 0.15, "{err}");
    }

    #[test]
    fn proximity_finds_matching_offset() {
        let (w, h, ch) = (80, 60, 1);
        // Periodic pattern with period 10 in x: a match is any multiple-of-10 displacement.
        let img: Vec<f32> = (0..w * h).map(|i| ((i % w) as f32 * std::f32::consts::TAU / 10.0).sin() * 0.4 + 0.5).collect();
        let hole = disc(w, h, 40.0, 30.0, 5.0);
        let (dx, dy) = best_offset(w, h, ch, &img, &hole, 3, 20).unwrap();
        assert_eq!(dx.rem_euclid(10), 0, "dx {dx} dy {dy}");
        assert!((dx, dy) != (0, 0));
    }

    #[test]
    fn synthesis_fills_hole_with_plausible_values() {
        let (w, h, ch) = (64, 64, 3);
        let clean = texture(w, h);
        let hole = disc(w, h, 32.0, 32.0, 6.0);
        let out = synthesize(w, h, ch, &clean, &hole, 8, 3);
        let err = hole_rmse(&out, &clean, &hole, ch);
        assert!(err < 0.15, "{err}");
        assert!(out.iter().all(|v| v.is_finite()));
    }
}
