//! Edge refinement ("Select and Mask" / Refine Edge) and colour decontamination.
//!
//! * Soft edges come from the **guided filter** (K. He, J. Sun and X. Tang, "Guided Image
//!   Filtering", ECCV 2010 / PAMI 2013): filtering the binary selection with the image as guide
//!   fits a local linear model `α ≈ aᵀI + b` in every window, so the mask takes on the image's
//!   soft transitions (hair, blur) inside a band of `radius` pixels around the selection edge.
//!   "Smart radius" adapts the band per pixel to the transition width observed in the image.
//! * Then, in Photoshop's order: Smooth, Feather (Gaussian, σ from `FEATHER_SIGMAS`), Contrast and
//!   Shift Edge (a curve on each pixel's coverage).
//! * **Decontaminate colours** replaces fringe colours by the normalised-convolution average of
//!   nearby fully selected pixels, blended by `amount` and the fringe's transparency.
//!
//! Work is tiled: only tiles near the selection boundary are processed (in parallel on native
//! targets), so cost scales with the boundary length rather than the selection area.

use serde::{Deserialize, Serialize};

use crate::RgbImage;
use crate::distance::edt;
use li_raster::par_rows;

/// Select and Mask parameters (Photoshop's units).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RefineParams {
    /// Edge-detection band radius in pixels (0 = no edge detection).
    pub radius: f32,
    /// Adapt the band to the edge's observed softness.
    pub smart_radius: bool,
    /// 0–100.
    pub smooth: f32,
    /// Pixels.
    pub feather: f32,
    /// 0–100.
    pub contrast: f32,
    /// −100–100. A curve on the refined coverage, applied last: each pixel's odds (`a / (1 − a)`)
    /// are multiplied by `49^(shift / 100)`, so at −100% a half-covered pixel drops to 2% and at
    /// +100% it rises to 98%. Fully selected and unselected pixels never change, so Shift Edge
    /// moves only soft borders and a hard edge stays put (measured against the reference
    /// application: the fit holds within ±0.05 in log-odds at feathers of 2, 5 and 10 px).
    pub shift_edge: f32,
}

impl Default for RefineParams {
    fn default() -> Self {
        Self { radius: 0.0, smart_radius: false, smooth: 0.0, feather: 0.0, contrast: 0.0, shift_edge: 0.0 }
    }
}

/// Guided-filter regulariser (colour guide, samples in 0–1).
pub const EPS: f32 = 1e-4;
/// Feather (px) → Gaussian σ (px), fitted so a straight 8-bit edge reproduces the reference
/// application's coverage at its measured feathers: the two pixels beside the edge, and the width
/// of the transition. σ between points is interpolated linearly.
const FEATHER_SIGMAS: [(f32, f32); 5] = [(0.0, 0.0), (0.5, 0.7), (1.0, 1.07), (2.0, 1.79), (4.0, 4.07)];

impl RefineParams {
    fn gf_radius(&self) -> usize {
        self.radius.ceil().clamp(1.0, 64.0) as usize
    }
    fn smooth_sigma(&self) -> f32 {
        self.smooth.clamp(0.0, 100.0) / 100.0 * 4.0
    }
    fn feather_sigma(&self) -> f32 {
        let f = self.feather.max(0.0);
        let (last_f, last_sigma) = FEATHER_SIGMAS[FEATHER_SIGMAS.len() - 1];
        if f >= last_f {
            // Not measured past the table: σ grows by half the feather, continuing from the last point.
            return last_sigma + (f - last_f) / 2.0;
        }
        let i = FEATHER_SIGMAS.partition_point(|&(x, _)| x <= f);
        let ((f0, s0), (f1, s1)) = (FEATHER_SIGMAS[i - 1], FEATHER_SIGMAS[i]);
        s0 + (s1 - s0) * (f - f0) / (f1 - f0)
    }
    /// The factor Shift Edge multiplies each pixel's odds by: `49^(shift / 100)`, 1 at 0%.
    fn shift_odds(&self) -> f32 {
        let s = self.shift_edge.clamp(-100.0, 100.0) / 100.0;
        if s.is_finite() { 49f32.powf(s) } else { 1.0 }
    }
    pub fn uses_image(&self) -> bool {
        self.radius > 0.0
    }
    /// Pixels read around an output pixel.
    pub fn halo(&self) -> i32 {
        let edge = if self.uses_image() {
            let g = self.gf_radius() as i32;
            (self.radius.ceil() as i32).max(2 * g + if self.smart_radius { g + 1 } else { 0 })
        } else {
            0
        };
        edge.saturating_add((3.0 * self.smooth_sigma()).ceil() as i32).saturating_add((3.0 * self.feather_sigma()).ceil() as i32).saturating_add(2)
    }
    /// How far the refined mask can extend beyond the original.
    pub fn spread(&self) -> i32 {
        (if self.uses_image() { self.radius.ceil() as i32 } else { 0 })
            .saturating_add((3.0 * self.smooth_sigma()).ceil() as i32)
            .saturating_add((3.0 * self.feather_sigma()).ceil() as i32)
            .saturating_add(1)
    }
}

pub use li_raster::blur::box_mean;

/// Guided filter with a grayscale guide.
pub fn guided_filter_gray(guide: &[f32], p: &[f32], w: usize, h: usize, r: usize, eps: f32) -> Vec<f32> {
    guided_gray(guide, p, w, h, eps, false, |v| box_mean(v, w, h, r))
}

/// Gaussian-weighted grayscale guided filter for log-EV Develop masks and Auto Mask.
/// This preserves Develop's box Gaussian policy, nonnegative variance and output clamp.
pub fn guided_filter_gaussian(guide: &[f32], p: &[f32], w: usize, h: usize, sigma: f32, eps: f32) -> Vec<f32> {
    guided_gray(guide, p, w, h, eps, true, |v| li_raster::blur::gaussian_with_policy(v, w, h, sigma, li_raster::blur::GaussianPolicy::Boxes))
        .into_iter()
        .map(|v| v.clamp(0.0, 1.0))
        .collect()
}

fn guided_gray(guide: &[f32], p: &[f32], w: usize, h: usize, eps: f32, clamp_variance: bool, mean: impl Fn(&[f32]) -> Vec<f32>) -> Vec<f32> {
    assert_eq!(guide.len(), w * h);
    assert_eq!(p.len(), w * h);
    let mi = mean(guide);
    let mp = mean(p);
    let ip: Vec<f32> = guide.iter().zip(p).map(|(a, b)| a * b).collect();
    let ii: Vec<f32> = guide.iter().map(|a| a * a).collect();
    let mip = mean(&ip);
    let mii = mean(&ii);
    let mut a = vec![0.0f32; w * h];
    let mut b = vec![0.0f32; w * h];
    for i in 0..w * h {
        let var = mii[i] - mi[i] * mi[i];
        let var = if clamp_variance { var.max(0.0) } else { var };
        let cov = mip[i] - mi[i] * mp[i];
        a[i] = cov / (var + eps);
        b[i] = mp[i] - a[i] * mi[i];
    }
    let ma = mean(&a);
    let mb = mean(&b);
    (0..w * h).map(|i| ma[i] * guide[i] + mb[i]).collect()
}

/// Guided filter with a colour guide (He et al., Eq. 19–21: `a_k = (Σ_k + εU)⁻¹ cov_k(I, p)`).
pub fn guided_filter_color(guide: &RgbImage<'_>, p: &[f32], r: usize, eps: f32) -> Vec<f32> {
    let (w, h) = (guide.w, guide.h);
    let n = w * h;
    let ch = |c: usize| -> Vec<f32> { guide.px.iter().map(|q| q[c]).collect() };
    let chans = [ch(0), ch(1), ch(2)];
    let m: Vec<Vec<f32>> = chans.iter().map(|c| box_mean(c, w, h, r)).collect();
    let mp = box_mean(p, w, h, r);
    let mip: Vec<Vec<f32>> = chans.iter().map(|c| box_mean(&c.iter().zip(p).map(|(a, b)| a * b).collect::<Vec<_>>(), w, h, r)).collect();
    let pairs = [(0, 0), (0, 1), (0, 2), (1, 1), (1, 2), (2, 2)];
    let mii: Vec<Vec<f32>> = pairs.iter().map(|&(a, b)| box_mean(&chans[a].iter().zip(&chans[b]).map(|(x, y)| x * y).collect::<Vec<_>>(), w, h, r)).collect();
    let mut av = [vec![0.0f32; n], vec![0.0f32; n], vec![0.0f32; n]];
    let mut bv = vec![0.0f32; n];
    for i in 0..n {
        let mu = [m[0][i] as f64, m[1][i] as f64, m[2][i] as f64];
        let s = |k: usize, a: usize, b: usize| mii[k][i] as f64 - mu[a] * mu[b];
        let e = eps as f64;
        let sigma = [s(0, 0, 0) + e, s(1, 0, 1), s(2, 0, 2), s(3, 1, 1) + e, s(4, 1, 2), s(5, 2, 2) + e];
        let cov = [mip[0][i] as f64 - mu[0] * mp[i] as f64, mip[1][i] as f64 - mu[1] * mp[i] as f64, mip[2][i] as f64 - mu[2] * mp[i] as f64];
        let ([i00, i01, i02, i11, i12, i22], det) = sym3_cofactors(sigma);
        let (a0, a1, a2) = match det {
            None => (0.0, 0.0, 0.0),
            Some(det) => (
                (i00 * cov[0] + i01 * cov[1] + i02 * cov[2]) / det,
                (i01 * cov[0] + i11 * cov[1] + i12 * cov[2]) / det,
                (i02 * cov[0] + i12 * cov[1] + i22 * cov[2]) / det,
            ),
        };
        av[0][i] = a0 as f32;
        av[1][i] = a1 as f32;
        av[2][i] = a2 as f32;
        bv[i] = (mp[i] as f64 - a0 * mu[0] - a1 * mu[1] - a2 * mu[2]) as f32;
    }
    let ma: Vec<Vec<f32>> = av.iter().map(|a| box_mean(a, w, h, r)).collect();
    let mb = box_mean(&bv, w, h, r);
    (0..n).map(|i| ma[0][i] * chans[0][i] + ma[1][i] * chans[1][i] + ma[2][i] * chans[2][i] + mb[i]).collect()
}

/// Cofactors of the symmetric 3×3 matrix `[rr, rg, rb, gg, gb, bb]` (upper triangle, row-major),
/// in the same order, and its determinant; `None` when `|det| < 1e-30` (treated as singular).
/// The inverse is each cofactor divided by the determinant.
pub(crate) fn sym3_cofactors([rr, rg, rb, gg, gb, bb]: [f64; 6]) -> ([f64; 6], Option<f64>) {
    let i00 = gg * bb - gb * gb;
    let i01 = gb * rb - rg * bb;
    let i02 = rg * gb - gg * rb;
    let i11 = rr * bb - rb * rb;
    let i12 = rb * rg - rr * gb;
    let i22 = rr * gg - rg * rg;
    let det = rr * i00 + rg * i01 + rb * i02;
    ([i00, i01, i02, i11, i12, i22], if det.abs() < 1e-30 { None } else { Some(det) })
}

/// Shared exact-small / running-sum-large Gaussian (replicated borders).
pub fn gaussian_blur(src: &[f32], w: usize, h: usize, sigma: f32) -> Vec<f32> {
    let mut out = src.to_vec();
    li_raster::blur::gaussian_n(&mut out, w, h, 1, sigma, false);
    out
}

/// Grey dilation (`grow`) or erosion by about `r` pixels: alternating 3×3 square and cross steps
/// (an octagonal structuring element).
pub fn morph(src: &[f32], w: usize, h: usize, r: usize, grow: bool) -> Vec<f32> {
    let mut cur = src.to_vec();
    let mut nxt = cur.clone();
    let pick = |a: f32, b: f32| if grow { a.max(b) } else { a.min(b) };
    for k in 0..r {
        let square = k % 2 == 0;
        for y in 0..h {
            for x in 0..w {
                let mut v = cur[y * w + x];
                for dy in -1i32..=1 {
                    for dx in -1i32..=1 {
                        if (dx != 0 && dy != 0 && !square) || (dx == 0 && dy == 0) {
                            continue;
                        }
                        let (nx, ny) = (x as i32 + dx, y as i32 + dy);
                        if nx >= 0 && ny >= 0 && (nx as usize) < w && (ny as usize) < h {
                            v = pick(v, cur[ny as usize * w + nx as usize]);
                        }
                    }
                }
                nxt[y * w + x] = v;
            }
        }
        std::mem::swap(&mut cur, &mut nxt);
    }
    cur
}

/// Running max (or min) over a window of radius `r` (edge-clipped), van Herk / Gil–Werman:
/// three comparisons per sample whatever the radius.
fn running_extreme(src: &[f32], out: &mut [f32], r: usize, max: bool) {
    let n = src.len();
    let k = 2 * r + 1;
    let f = |a: f32, b: f32| if max { a.max(b) } else { a.min(b) };
    let pad = if max { f32::NEG_INFINITY } else { f32::INFINITY };
    let m = (n + 2 * r).div_ceil(k) * k;
    let (mut g, mut hb) = (vec![pad; m], vec![pad; m]);
    let p = |j: usize| if j >= r && j < r + n { src[j - r] } else { pad };
    for j in 0..m {
        g[j] = if j % k == 0 { p(j) } else { f(g[j - 1], p(j)) };
    }
    for j in (0..m).rev() {
        hb[j] = if j % k == k - 1 || j == m - 1 { p(j) } else { f(hb[j + 1], p(j)) };
    }
    for (i, o) in out.iter_mut().enumerate() {
        *o = f(hb[i], g[i + 2 * r]);
    }
}

/// Running max (or min) over a square window of radius `r` (edge-clipped), separable and
/// row-parallel.
pub fn max_square(src: &[f32], w: usize, h: usize, r: usize, max: bool) -> Vec<f32> {
    let mut out = vec![0.0f32; w * h];
    par_rows(&mut out, w, |y, row| running_extreme(&src[y * w..(y + 1) * w], row, r, max));
    // The column pass fills the rows of the transposed plane.
    let mut columns = vec![0.0f32; w * h];
    par_rows(&mut columns, h, |x, column| {
        let line: Vec<f32> = (0..h).map(|y| out[y * w + x]).collect();
        running_extreme(&line, column, r, max);
    });
    par_rows(&mut out, w, |y, row| {
        for (x, v) in row.iter_mut().enumerate() {
            *v = columns[x * h + y];
        }
    });
    out
}

/// Per-pixel transition width (pixels) of the guide's luminance: local range / local max
/// gradient over a window of radius `r` (a sharp step gives ~2, a ramp of width L gives ~L).
pub fn edge_width(img: &RgbImage<'_>, r: usize) -> Vec<f32> {
    let (w, h) = (img.w, img.h);
    let y: Vec<f32> = img.px.iter().map(|p| li_color::convert::rgb_to_gray([p[0], p[1], p[2]])).collect();
    let mut g = vec![0.0f32; w * h];
    for yy in 0..h {
        for xx in 0..w {
            let at = |x: usize, y2: usize| y[y2 * w + x];
            let gx = (at((xx + 1).min(w - 1), yy) - at(xx.saturating_sub(1), yy)) / 2.0;
            let gy = (at(xx, (yy + 1).min(h - 1)) - at(xx, yy.saturating_sub(1))) / 2.0;
            g[yy * w + xx] = (gx * gx + gy * gy).sqrt();
        }
    }
    let gm = max_square(&g, w, h, r, true);
    let hi = max_square(&y, w, h, r, true);
    let lo = max_square(&y, w, h, r, false);
    (0..w * h).map(|i| (hi[i] - lo[i]) / gm[i].max(1e-4)).collect()
}

/// Refines a soft mask buffer `m` (`w × h`) with `img` as guide (required when `radius > 0`).
pub fn refine_buffer(img: Option<&RgbImage<'_>>, m: &[f32], w: usize, h: usize, p: &RefineParams) -> Vec<f32> {
    let mut a = m.to_vec();
    if let (true, Some(img)) = (p.uses_image(), img) {
        let bin: Vec<bool> = m.iter().map(|v| *v >= 0.5).collect();
        let mut boundary = vec![false; w * h];
        let mut any = false;
        for y in 0..h {
            for x in 0..w {
                let i = y * w + x;
                let v = bin[i];
                let diff = (x > 0 && bin[i - 1] != v) || (x + 1 < w && bin[i + 1] != v) || (y > 0 && bin[i - w] != v) || (y + 1 < h && bin[i + w] != v);
                boundary[i] = diff;
                any |= diff;
            }
        }
        if any {
            let dist = edt(&boundary, w, h);
            let r = p.gf_radius();
            let q = guided_filter_color(img, m, r, EPS);
            let widths = p.smart_radius.then(|| edge_width(img, r));
            for i in 0..w * h {
                let reff = match &widths {
                    Some(wd) => wd[i].clamp(1.5, p.radius.max(1.5)),
                    None => p.radius,
                };
                let wgt = (reff + 1.0 - dist[i]).clamp(0.0, 1.0);
                if wgt > 0.0 {
                    a[i] = m[i] + (q[i].clamp(0.0, 1.0) - m[i]) * wgt;
                }
            }
        }
    }
    let ss = p.smooth_sigma();
    if ss >= 0.3 {
        a = gaussian_blur(&a, w, h, ss);
        let gain = 1.0 + ss;
        for v in &mut a {
            *v = ((*v - 0.5) * gain + 0.5).clamp(0.0, 1.0);
        }
    }
    a = gaussian_blur(&a, w, h, p.feather_sigma());
    if p.contrast > 0.0 {
        let gain = 1.0 / (1.0 - 0.99 * p.contrast.clamp(0.0, 100.0) / 100.0);
        for v in &mut a {
            *v = ((*v - 0.5) * gain + 0.5).clamp(0.0, 1.0);
        }
    }
    let k = p.shift_odds();
    if (k - 1.0).abs() >= 1.0e-6 {
        for v in &mut a {
            *v = shift_coverage(*v, k);
        }
    }
    a
}

/// Shift Edge on one coverage value: its odds times `k`. 0 and 1 stay exact.
fn shift_coverage(v: f32, k: f32) -> f32 {
    let v = v.clamp(0.0, 1.0);
    if v <= 0.0 || v >= 1.0 {
        return v;
    }
    let shifted = k * v / (k * v + (1.0 - v));
    if shifted.is_finite() { shifted.clamp(0.0, 1.0) } else { v }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn feather_sigma_grows_with_feather_past_the_measured_table() {
        let mut last = 0.0;
        for feather in [0.25, 0.5, 1.0, 2.0, 3.0, 4.0, 4.5, 6.0, 10.0] {
            let sigma = RefineParams { feather, ..Default::default() }.feather_sigma();
            assert!(sigma > last, "feather {feather}: sigma {sigma} did not grow past {last}");
            last = sigma;
        }
    }

    #[test]
    fn max_square_matches_naive() {
        let (w, h) = (17, 11);
        let src: Vec<f32> = (0..w * h).map(|i| ((i * 37) % 23) as f32).collect();
        for r in [1usize, 2, 5] {
            for max in [true, false] {
                let fast = max_square(&src, w, h, r, max);
                for y in 0..h {
                    for x in 0..w {
                        let mut v = if max { f32::MIN } else { f32::MAX };
                        for yy in y.saturating_sub(r)..(y + r + 1).min(h) {
                            for xx in x.saturating_sub(r)..(x + r + 1).min(w) {
                                v = if max { v.max(src[yy * w + xx]) } else { v.min(src[yy * w + xx]) };
                            }
                        }
                        assert_eq!(fast[y * w + x], v, "r={r} max={max} ({x},{y})");
                    }
                }
            }
        }
    }
}
