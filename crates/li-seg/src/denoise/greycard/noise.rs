//! The noise of a raw mosaic, measured from the frame itself: the model Greycard's learned
//! denoiser stabilises its input with.
//!
//! Ported from Greycard's `crates/greycard-core/src/develop/noise.rs` (`estimate_noise` and its
//! mosaic line fit) and `crates/greycard-core/src/develop/sites.rs` (`of_color`,
//! `planar_weights`), copyright Jess Olmstead, GPL-3.0-or-later; see docs/PORTS.md. Local
//! deviations: only the mosaic's fit (Greycard's picture estimators and grain shape are not
//! needed here), and the pattern is a [`Mosaic`]'s.
//!
//! A sensor's noise at a level `x` (normalised, before white balance) has variance `a x + b`. The
//! frame is cut into 16x16 blocks; in each, per filter colour, every sample's residual against
//! its same-colour neighbours is squared and averaged. On Bayer the neighbours are the four two
//! sites away (white noise reads 1.25 times its variance); on X-Trans they are the colour's sites
//! in the 5x5, weighted to be exact on a plane, each squared residual scaled to the same 1.25.
//! Blocks are binned by level, evenly in its square root; the quietest quarter of each bin is the
//! noise, corrected for the bias of picking it, and a weighted line through the bins is the model.
//! Clipped blocks are left out.

use rayon::prelude::*;

use super::{Layout, Mosaic};

/// Variance as a straight line in level, per RGB channel.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct NoiseModel {
    /// Shot noise: variance per unit of level.
    pub a: [f32; 3],
    /// Read noise: variance at zero level.
    pub b: [f32; 3],
}

impl NoiseModel {
    /// The model of the same data with each channel multiplied by a gain: `y = g x` has variance
    /// `g a y + g^2 b`.
    pub fn after_gains(&self, gains: [f32; 3]) -> Self {
        Self { a: std::array::from_fn(|c| gains[c] * self.a[c]), b: std::array::from_fn(|c| gains[c] * gains[c] * self.b[c]) }
    }
}

const BLOCK: usize = 16;
const BINS: usize = 32;
/// Blocks a bin needs before its quietest quarter means anything.
const MIN_BLOCKS_PER_BIN: usize = 8;
/// Same-colour samples a block needs to be counted.
const MIN_SAMPLES: usize = 32;
/// A sample at or above this is clipped; its block is left out.
const CLIP: f32 = 0.98;
/// The residual against four neighbours has 1 + 4/16 of the variance.
const RESIDUAL_GAIN: f32 = 1.25;
/// A bin whose quiet variance is past this many times the line is texture, not grain.
const TEXTURE_BIN: f64 = 3.0;
/// A bin under the line by more than this is crushed or clipped shadow, left out of the line.
const QUIET_FLOOR: f64 = 16.0;
/// The first weights treat no bin as quieter than the bins' median over this.
const START_FLOOR: f64 = 16.0;

/// Per channel, per level bin: each block's (mean level, noise variance, samples).
type Bins = [Vec<Vec<(f32, f32, usize)>>; 3];

/// The noise model of `m`, a mosaic of `layout`. A frame too small for one block, or with no
/// unclipped blocks, gives a silent model.
pub(super) fn estimate(m: &Mosaic, layout: Layout) -> NoiseModel {
    let (w, h) = (m.width, m.height);
    if w < BLOCK + 4 || h < BLOCK + 4 {
        return NoiseModel::default();
    }
    let s = m.samples;
    let rows = match layout {
        Layout::Bayer => block_rows(m, |i, v| {
            let r = v - (s[i - 2] + s[i + 2] + s[i - 2 * w] + s[i + 2 * w]) * 0.25;
            r * r
        }),
        Layout::XTrans => {
            // Per site of the period: its taps (a buffer offset and a weight) and the factor that
            // puts its squared residual on the 1.25 scale.
            let (pw, ph) = (m.cfa_width, m.cfa_height());
            let table: Vec<(Vec<(isize, f32)>, f32)> = (0..ph * pw)
                .map(|k| {
                    let (y, x) = (k / pw, k % pw);
                    let offsets = of_color(m, y, x, m.color(x, y), 2);
                    let weights = planar_weights(&offsets).expect("X-Trans sites of a colour span a plane");
                    let gain = 1.0 + weights.iter().map(|w| w * w).sum::<f32>();
                    let taps = offsets.iter().zip(weights).map(|(&(dy, dx), wt)| (dy * w as isize + dx, wt)).collect();
                    (taps, RESIDUAL_GAIN / gain)
                })
                .collect();
            block_rows(m, |i, v| {
                let (taps, scale) = &table[(i / w % ph) * pw + i % w % pw];
                let r = v - taps.iter().map(|&(o, wt)| wt * s[(i as isize + o) as usize]).sum::<f32>();
                r * r * scale
            })
        }
    };
    fit_bins(rows)
}

/// Per block row, in parallel: each channel's level bins of block (mean, variance, samples), and
/// the blocks counted. `residual(i, v)` is the squared residual of sample `v` at index `i` on the
/// scale where white noise reads [`RESIDUAL_GAIN`] times its variance; it reads up to two sites
/// out either way.
fn block_rows(m: &Mosaic, residual: impl Fn(usize, f32) -> f32 + Sync) -> Vec<(Bins, [usize; 3])> {
    let (w, h) = (m.width, m.height);
    let starts: Vec<usize> = (2..h - 2 - BLOCK + 1).step_by(BLOCK).collect();
    starts
        .par_iter()
        .map(|&by| {
            let mut bins: Bins = std::array::from_fn(|_| vec![Vec::new(); BINS]);
            let mut blocks = [0usize; 3];
            for bx in (2..w - 2 - BLOCK + 1).step_by(BLOCK) {
                let (mut sum, mut sq, mut n) = ([0.0f64; 3], [0.0f64; 3], [0usize; 3]);
                let mut clipped = false;
                'block: for y in by..by + BLOCK {
                    for x in bx..bx + BLOCK {
                        let i = y * w + x;
                        let v = m.samples[i];
                        if v >= CLIP {
                            clipped = true;
                            break 'block;
                        }
                        let c = m.color(x, y);
                        sum[c] += v as f64;
                        sq[c] += residual(i, v) as f64;
                        n[c] += 1;
                    }
                }
                if clipped {
                    continue;
                }
                for c in 0..3 {
                    if n[c] < MIN_SAMPLES {
                        continue;
                    }
                    let mean = (sum[c] / n[c] as f64) as f32;
                    let var = (sq[c] / n[c] as f64) as f32 / RESIDUAL_GAIN;
                    let bin = ((mean.max(0.0).sqrt() * BINS as f32) as usize).min(BINS - 1);
                    bins[c][bin].push((mean, var, n[c]));
                    blocks[c] += 1;
                }
            }
            (bins, blocks)
        })
        .collect()
}

/// The model from the blocks: per channel, the quietest quarter of each bin, and [`mosaic_line`]
/// through the bins.
fn fit_bins(rows: Vec<(Bins, [usize; 3])>) -> NoiseModel {
    let mut bins: Bins = std::array::from_fn(|_| vec![Vec::new(); BINS]);
    for (row, _) in rows {
        for c in 0..3 {
            for (bin, more) in bins[c].iter_mut().zip(&row[c]) {
                bin.extend_from_slice(more);
            }
        }
    }
    let mut model = NoiseModel::default();
    for c in 0..3 {
        let mut points = Vec::new();
        for bin in bins[c].iter_mut() {
            if bin.len() < MIN_BLOCKS_PER_BIN {
                continue;
            }
            bin.sort_by(|a, b| a.1.total_cmp(&b.1));
            let quiet = &bin[..(bin.len() / 4).max(2)];
            let count = quiet.len() as f64;
            let mean = quiet.iter().map(|q| q.0 as f64).sum::<f64>() / count;
            let var = quiet.iter().map(|q| q.1 as f64).sum::<f64>() / count;
            let n = quiet.iter().map(|q| q.2).sum::<usize>() as f64 / count;
            // The quietest quarter of unbiased variance estimates with relative spread
            // sqrt(2/n) averages 1 - 1.271 sqrt(2/n) of the truth (a normal's lowest quartile).
            let bias = 1.0 - 1.271 * (2.0 / n).sqrt();
            points.push((mean, var / bias.max(0.5), bin.len() as f64));
        }
        if points.is_empty() {
            continue;
        }
        let (a, b) = mosaic_line(&points);
        model.a[c] = a as f32;
        model.b[c] = b as f32;
    }
    model
}

/// Least squares of variance on level through `points`, each (level, variance, weight), held to
/// a slope and a foot of 0 or more.
fn weighted_line(points: &[(f64, f64, f64)]) -> (f64, f64) {
    let (mut sw, mut swx, mut swy, mut swxx, mut swxy) = (0.0f64, 0.0f64, 0.0f64, 0.0f64, 0.0f64);
    for &(x, y, w) in points {
        sw += w;
        swx += w * x;
        swy += w * y;
        swxx += w * x * x;
        swxy += w * x * y;
    }
    if sw <= 0.0 {
        return (0.0, 0.0);
    }
    let det = sw * swxx - swx * swx;
    let (mut a, mut b) =
        if points.len() >= 2 && det.abs() > 1e-18 { ((sw * swxy - swx * swy) / det, (swxx * swy - swx * swxy) / det) } else { (0.0, swy / sw) };
    if a < 0.0 {
        a = 0.0;
        b = swy / sw;
    }
    if b < 0.0 {
        b = 0.0;
        a = if swxx > 0.0 { swxy / swxx } else { 0.0 };
    }
    (a, b)
}

/// The line through `points`, each (level, variance, blocks): [`line_by`], then again a few times
/// without the bins whose level is under the line's sigma there. Their noise reaches black, where
/// levels are clamped at zero, so they read quieter than it and would tilt the line up.
fn mosaic_line(points: &[(f64, f64, f64)]) -> (f64, f64) {
    let (mut a, mut b) = line_by(points);
    let mut kept = points.to_vec();
    for _ in 0..3 {
        let clear: Vec<_> = points.iter().copied().filter(|&(x, _, _)| x * x >= a * x + b).collect();
        if clear.len() < 2 || clear == kept {
            break;
        }
        (a, b) = line_by(&clear);
        kept = clear;
    }
    (a, b)
}

/// The line through `points`, weighted by the blocks over the variance: first the bin's own (a
/// bin far under the others counted as no quieter than [`START_FLOOR`] under their median), then
/// the line's, a few times over without the bins past [`TEXTURE_BIN`] times the line or under it
/// by more than [`QUIET_FLOOR`]. Weights are scaled to a mean of 1, which moves no line.
fn line_by(points: &[(f64, f64, f64)]) -> (f64, f64) {
    const TINY: f64 = 1e-30;
    let weigh = |mut p: Vec<(f64, f64, f64)>| {
        let mean = p.iter().map(|q| q.2).sum::<f64>() / p.len().max(1) as f64;
        if mean > 0.0 {
            for q in &mut p {
                q.2 /= mean;
            }
        }
        p
    };
    let mut ys: Vec<f64> = points.iter().map(|p| p.1).collect();
    ys.sort_by(f64::total_cmp);
    let low = (ys[ys.len() / 2] / START_FLOOR).max(TINY);
    let (mut a, mut b) = weighted_line(&weigh(points.iter().map(|&(x, y, n)| (x, y, n / y.max(low))).collect()));
    let mut was: Vec<bool> = Vec::new();
    for _ in 0..4 {
        let at = |x: f64| (a * x + b).max(TINY);
        let keep: Vec<bool> = points.iter().map(|&(x, y, _)| y <= TEXTURE_BIN * at(x) && y * QUIET_FLOOR >= at(x)).collect();
        if keep == was || !keep.contains(&true) {
            break;
        }
        let kept = points.iter().zip(&keep).filter(|(_, k)| **k).map(|(&(x, y, n), _)| (x, y, n / at(x))).collect();
        (a, b) = weighted_line(&weigh(kept));
        was = keep;
    }
    (a, b)
}

/// The offsets (rows, columns) of `color`'s sites within `radius` of period site (`row`, `col`)
/// either way, row-major, the site itself left out.
fn of_color(m: &Mosaic, row: usize, col: usize, color: usize, radius: usize) -> Vec<(isize, isize)> {
    let r = radius as isize;
    // read the pattern at positive positions: whole periods added keep every offset in range
    let (y, x) = ((row + m.cfa_height() * (radius + 1)) as isize, (col + m.cfa_width * (radius + 1)) as isize);
    (-r..=r)
        .flat_map(|dy| (-r..=r).map(move |dx| (dy, dx)))
        .filter(|&d| d != (0, 0) && m.color((x + d.1) as usize, (y + d.0) as usize) == color)
        .collect()
}

/// The weights of least sum of squares that make a weighted sum of the samples at `offsets`
/// exact on a plane: they sum to one and their first moments along each axis are zero, the
/// minimum-norm solution `A^T (A A^T)^-1 e1`. `None` when the sites do not span a plane.
fn planar_weights(offsets: &[(isize, isize)]) -> Option<Vec<f32>> {
    let rows: Vec<[f64; 3]> = offsets.iter().map(|&(dy, dx)| [1.0, dy as f64, dx as f64]).collect();
    let mut m = [[0.0f64; 3]; 3];
    for r in &rows {
        for i in 0..3 {
            for j in 0..3 {
                m[i][j] += r[i] * r[j];
            }
        }
    }
    let l = solve3(m, [1.0, 0.0, 0.0])?;
    Some(rows.iter().map(|r| (r[0] * l[0] + r[1] * l[1] + r[2] * l[2]) as f32).collect())
}

/// `m x = b` for a symmetric 3x3 by Cramer's rule; `None` when `m` is singular for its size.
fn solve3(m: [[f64; 3]; 3], b: [f64; 3]) -> Option<[f64; 3]> {
    let det = |m: &[[f64; 3]; 3]| {
        m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1]) - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
            + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0])
    };
    let d = det(&m);
    let scale = m.iter().flatten().fold(0.0f64, |a, v| a.max(v.abs()));
    if scale == 0.0 || d.abs() <= 1e-9 * scale * scale * scale {
        return None;
    }
    Some(std::array::from_fn(|k| {
        let mut mk = m;
        for (row, bv) in mk.iter_mut().zip(b) {
            row[k] = bv;
        }
        det(&mk) / d
    }))
}
