//! Demosaicing: CFA mosaic → camera RGB ([`RgbFrame`]), values as normalised (white = 1.0).
//!
//! Methods (all from published descriptions, see the README):
//! - [`Method::Bilinear`] — average of same-colour neighbours (drafts / thumbnails); works for any pattern.
//! - [`Method::Ppg`] — Patterned Pixel Grouping (Chuan-kai Lin): gradient-selected green, colour-difference R/B.
//! - [`Method::Ahd`] — Adaptive Homogeneity-Directed (Hirakawa & Parks, IEEE TIP 2005): horizontal/vertical
//!   candidates chosen per pixel by CIELab homogeneity. The `Default` value; [`Method::Auto`] picks RCD or dual
//!   RCD/VNG on Bayer sensors instead.
//! - [`Method::Rcd`] — Ratio Corrected Demosaicing (Luis Sanz Rodríguez), ported from darktable (`rcd`):
//!   ratio-corrected directional green, diagonal-discriminated red/blue. Sharp, few artefacts, fast.
//! - [`Method::DualRcd`] — RCD where the image has detail, bilinear in flat areas, blended by a
//!   local-contrast mask ([`DemosaicOptions::dual_threshold`]; darktable's dual demosaic, `dual`).
//! - [`Method::Vng4`] — full four-colour VNG with all 64 gradient terms, ported from darktable.
//! - [`Method::Amaze`] — Emil Martinec's full AMaZE kernel, including Nyquist refinement.
//! - [`Method::DualRcdVng`] / [`Method::DualAmazeVng`] — upstream VNG-linear with two median
//!   colour-smoothing passes in flat areas, RCD/AMaZE in detail; legacy bilinear dual is preserved.
//! - X-Trans uses darktable Markesteijn three-pass (or its dual VNG-linear blend).
//! - LMMSE and DCB are additional Bayer methods; Auto uses measured noise curves.
//! - Other CFA layouts retain generic edge-weighted interpolation.
//!
//! Every method reproduces a constant-colour mosaic exactly.

mod ahd;
mod amaze;
mod bilinear;
mod dcb;
mod dual;
mod lmmse;
mod markesteijn;
mod ppg;
mod rcd;
mod vng;
mod xtrans;

use crate::{Cfa, Normalized, RgbFrame};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Method {
    Bilinear,
    Ppg,
    #[default]
    Ahd,
    /// Ratio Corrected Demosaicing (Bayer; other patterns use the X-Trans method).
    Rcd,
    /// RCD blended with bilinear in flat areas (Bayer only).
    DualRcd,
    /// Full four-colour variable-number-of-gradients demosaic.
    Vng4,
    /// Aliasing Minimization and Zipper Elimination (Bayer).
    Amaze,
    /// AMaZE with smoothed four-colour linear VNG in flat areas.
    DualAmazeVng,
    /// RCD with darktable four-colour linear VNG and colour smoothing in flat areas.
    DualRcdVng,
    /// Choose by measured sensor noise (Bayer) or Markesteijn three-pass (X-Trans).
    Auto,
    Lmmse,
    Dcb,
    Markesteijn3,
    DualMarkesteijnVng,
    /// Original edge-weighted X-Trans method, retained for comparison/override.
    XtransDirectional,
}

/// Parameters of the demosaic methods that have any.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DemosaicOptions {
    /// All dual methods: contrast threshold 0..1 below which an area counts as flat
    /// (darktable's default 0.2; 0 = the high-detail method everywhere).
    pub dual_threshold: f32,
}

impl Default for DemosaicOptions {
    fn default() -> Self {
        DemosaicOptions { dual_threshold: 0.2 }
    }
}

/// Mirror-reflected access to a single-plane mosaic (reflection keeps Bayer parity: −k → k, w−1+k → w−1−k).
#[derive(Clone, Copy)]
pub(crate) struct Mosaic<'a> {
    pub w: usize,
    pub h: usize,
    pub data: &'a [f32],
    pub cfa: &'a Cfa,
}

#[inline]
pub(crate) fn reflect(i: isize, n: usize) -> usize {
    if i >= 0 && (i as usize) < n {
        return i as usize;
    }
    let n = n as isize;
    if n == 1 {
        return 0;
    }
    let period = 2 * (n - 1);
    let mut i = i.rem_euclid(period);
    if i >= n {
        i = period - i;
    }
    i as usize
}

/// `v` clamped between `a` and `b`: `v.clamp(a.min(b), a.max(b))`, except that it returns `v` as is when both
/// bounds are NaN (NaN samples in a float raw), where `f32::clamp` panics.
#[inline]
pub(crate) fn clamp_between(v: f32, a: f32, b: f32) -> f32 {
    let (lo, hi) = (a.min(b), a.max(b));
    if lo <= hi { v.clamp(lo, hi) } else { v }
}

impl Mosaic<'_> {
    #[inline]
    pub fn get(&self, x: isize, y: isize) -> f32 {
        self.data[reflect(y, self.h) * self.w + reflect(x, self.w)]
    }
    #[inline]
    pub fn color(&self, x: isize, y: isize) -> u8 {
        self.cfa.color_at(reflect(x, self.w), reflect(y, self.h))
    }
}

/// Demosaic normalised raw data. `cpp == 3` data is returned as is; monochrome data is replicated to grey.
pub fn demosaic(n: &Normalized, method: Method) -> RgbFrame {
    demosaic_with(n, method, &DemosaicOptions::default())
}

/// [`demosaic`] with the methods' parameters.
pub fn demosaic_with(n: &Normalized, method: Method, opts: &DemosaicOptions) -> RgbFrame {
    demosaic_mosaic(n, method, opts, [1.0; 3])
}

/// [`demosaic_with`] on the white-balanced mosaic, returning camera RGB again (the multipliers
/// are divided back out, so every later stage sees what [`demosaic_with`] returns). The
/// colour-difference methods (AMaZE, RCD, AHD, LMMSE, the dual blends) assume R−G and B−G vary
/// smoothly; across a neutral edge that holds only once the mosaic is balanced, which is why
/// darktable and RawTherapee demosaic balanced data too. `wb` are the multipliers the image
/// will get (any scale, as-shot is close enough); [`Method::Auto`] is chosen on the unbalanced
/// mosaic, where its noise crossover was measured.
pub fn demosaic_balanced(mut n: Normalized, method: Method, opts: &DemosaicOptions, wb: [f32; 3]) -> RgbFrame {
    let (Some(wb), Some(cfa)) = (mosaic_balance(&n, wb), n.cfa.clone()) else {
        return demosaic_with(&n, method, opts);
    };
    let auto = method == Method::Auto && cfa.is_bayer() && n.width >= 4 && n.height >= 4;
    let (method, opts) = if auto { (automatic_method(&n), DemosaicOptions::default()) } else { (method, *opts) };
    use rayon::prelude::*;
    let w = n.width;
    n.data.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        for (x, v) in row.iter_mut().enumerate() {
            *v *= wb[cfa.color_at(x, y) as usize];
        }
    });
    let mut rgb = demosaic_mosaic(&n, method, &opts, wb);
    drop(n);
    let inv = wb.map(|v| 1.0 / v);
    rgb.data.par_iter_mut().for_each(|p| *p = [p[0] * inv[0], p[1] * inv[1], p[2] * inv[2]]);
    rgb
}

/// Green-normalised multipliers to balance `n` with; `None` when there is nothing to balance (not a
/// single-plane mosaic, unusable or neutral multipliers).
fn mosaic_balance(n: &Normalized, wb: [f32; 3]) -> Option<[f32; 3]> {
    if n.cpp != 1 || n.cfa.is_none() || !wb.iter().all(|v| v.is_finite() && *v > 0.0) {
        return None;
    }
    let wb = wb.map(|v| (v / wb[1]).clamp(1.0 / 16.0, 16.0));
    (wb != [1.0; 3]).then_some(wb)
}

/// The demosaic of a mosaic balanced by `wb` (green = 1; `[1; 3]` for raw camera data): the dual
/// masks undo the balance, and AMaZE stops trusting interpolation at the lowest balanced clip.
fn demosaic_mosaic(n: &Normalized, method: Method, opts: &DemosaicOptions, wb: [f32; 3]) -> RgbFrame {
    let (w, h) = (n.width, n.height);
    if w == 0 || h == 0 {
        return RgbFrame::new(w, h);
    }
    match (&n.cfa, n.cpp) {
        (_, 3) => RgbFrame { width: w, height: h, data: n.data.as_chunks::<3>().0.iter().map(|c| [c[0], c[1], c[2]]).collect() },
        // four colours develop from their first three; narrower data (refused by `RawImage::validate`)
        // repeats its last sample instead of reading past the pixel
        (_, cpp) if cpp != 1 => RgbFrame {
            width: w,
            height: h,
            data: n
                .data
                .chunks_exact(cpp.max(1))
                .map(|c| {
                    let s = |i: usize| c.get(i).or(c.last()).copied().unwrap_or(0.0);
                    [s(0), s(1), s(2)]
                })
                .collect(),
        },
        (None, _) => RgbFrame { width: w, height: h, data: n.data.iter().map(|&v| [v; 3]).collect() },
        (Some(cfa), _) => {
            let m = Mosaic { w, h, data: &n.data, cfa };
            if !cfa.is_bayer() {
                return match method {
                    Method::Bilinear => bilinear::bilinear(&m),
                    Method::XtransDirectional => xtrans::directional(&m),
                    _ if markesteijn::supported(&m) => {
                        let high = markesteijn::markesteijn(&m);
                        if matches!(method, Method::DualMarkesteijnVng | Method::DualRcd | Method::DualRcdVng | Method::DualAmazeVng) {
                            dual::dual_vng(&m, high, opts.dual_threshold, wb)
                        } else {
                            high
                        }
                    }
                    _ => xtrans::directional(&m),
                };
            }
            if w < 4 || h < 4 {
                return bilinear::bilinear(&m);
            }
            let auto = method == Method::Auto;
            let method = if auto { automatic_method(n) } else { method };
            let auto_opts = DemosaicOptions::default();
            let opts = if auto { &auto_opts } else { opts };
            let clip_pt = wb.iter().copied().fold(1.0, f32::min);
            match method {
                Method::Lmmse => lmmse::lmmse(&m),
                Method::Dcb => dcb::dcb(&m),
                Method::Markesteijn3 | Method::XtransDirectional => rcd::rcd(&m),
                Method::DualMarkesteijnVng => dual::dual_vng(&m, rcd::rcd(&m), opts.dual_threshold, wb),
                Method::Bilinear => bilinear::bilinear(&m),
                Method::Ppg => ppg::ppg(&m),
                Method::Ahd => ahd::ahd(&m),
                Method::Auto | Method::Rcd => rcd::rcd(&m),
                Method::DualRcd => dual::dual(&m, rcd::rcd(&m), opts.dual_threshold, wb),
                Method::Vng4 => vng::vng(&m, false),
                Method::Amaze => amaze::amaze(&m, clip_pt),
                Method::DualAmazeVng => dual::dual_vng(&m, amaze::amaze(&m, clip_pt), opts.dual_threshold, wb),
                Method::DualRcdVng => dual::dual_vng(&m, rcd::rcd(&m), opts.dual_threshold, wb),
            }
        }
    }
}

/// Robust noise estimate on same-colour second differences. Lowest quartile rejects
/// edges/texture; scale by sqrt(6) and Gaussian MAD. Sensor-relative, so ISO and
/// camera gain differences are reflected in the actual normalized noise.
pub fn noise_sigma(n: &Normalized) -> f32 {
    let Some(cfa) = &n.cfa else {
        return 0.0;
    };
    if !cfa.is_bayer() || n.cpp != 1 || n.width < 8 || n.height < 8 {
        return 0.0;
    }
    use rayon::prelude::*;
    let positions: Vec<(usize, usize)> = (2..n.height - 3).step_by(32).flat_map(|y| (2..n.width - 3).step_by(32).map(move |x| (x, y))).collect();
    let mut blocks: Vec<f32> = positions
        .par_iter()
        .map(|&(bx, by)| {
            let mut v = Vec::with_capacity(2048);
            for y in by..(by + 32).min(n.height - 2) {
                for x in bx..(bx + 32).min(n.width - 2) {
                    let i = y * n.width + x;
                    v.push((n.data[i - 2] - 2.0 * n.data[i] + n.data[i + 2]).abs());
                    v.push((n.data[i - 2 * n.width] - 2.0 * n.data[i] + n.data[i + 2 * n.width]).abs());
                }
            }
            v.sort_unstable_by(f32::total_cmp);
            v[v.len() / 2] / 1.652
        })
        .collect();
    blocks.sort_unstable_by(f32::total_cmp);
    if blocks.is_empty() { 0.0 } else { blocks[blocks.len() / 4] }
}
/// Measured noisy re-mosaic crossover: RCD below sigma 0.0035, dual RCD/VNG
/// above (dual threshold 0.2). The bracket [0.002, 0.005] comes from eight CC0
/// natural crops, not an ISO assumption. See the quality harness/report.
pub fn automatic_method(n: &Normalized) -> Method {
    if n.cfa.as_ref().is_some_and(|c| !c.is_bayer()) {
        return Method::Markesteijn3;
    }
    if noise_sigma(n) >= 0.0035 { Method::DualRcdVng } else { Method::Rcd }
}

/// Build a mosaic from an RGB image by sampling each pixel's CFA colour (for tests and synthetic data).
pub fn mosaic_from_rgb(img: &RgbFrame, cfa: &Cfa) -> Normalized {
    let data = (0..img.height).flat_map(|y| (0..img.width).map(move |x| (x, y))).map(|(x, y)| img.get(x, y)[cfa.color_at(x, y) as usize]).collect();
    Normalized { width: img.width, height: img.height, cpp: 1, data, cfa: Some(cfa.clone()) }
}

/// Peak signal-to-noise ratio (dB, peak 1.0) between two images over an interior region (`border` pixels excluded).
pub fn psnr(a: &RgbFrame, b: &RgbFrame, border: usize) -> f64 {
    let mut se = 0.0f64;
    let mut n = 0usize;
    for y in border..a.height.saturating_sub(border) {
        for x in border..a.width.saturating_sub(border) {
            let (p, q) = (a.get(x, y), b.get(x, y));
            for c in 0..3 {
                se += ((p[c] - q[c]) as f64).powi(2);
                n += 1;
            }
        }
    }
    if n == 0 || se == 0.0 {
        return f64::INFINITY;
    }
    10.0 * (1.0 / (se / n as f64)).log10()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn smooth_scene(w: usize, h: usize) -> RgbFrame {
        RgbFrame::from_fn(w, h, |x, y| {
            let (fx, fy) = (x as f32 / w as f32, y as f32 / h as f32);
            [0.2 + 0.6 * fx * fy, 0.3 + 0.4 * (fx * 3.0).sin().abs() * 0.5 + 0.2 * fy, 0.1 + 0.5 * (1.0 - fx) * (0.5 + 0.5 * (fy * 5.0).cos())]
        })
    }

    /// A photo-like scene: sharp luminance structure (disc, stripes, diagonal edge, fine texture) modulating a
    /// smoothly varying colour — edges are mostly luminance edges, as in natural images.
    fn edgy_scene(w: usize, h: usize) -> RgbFrame {
        RgbFrame::from_fn(w, h, |x, y| {
            let (fx, fy) = (x as f32, y as f32);
            let d = ((fx - w as f32 * 0.35).powi(2) + (fy - h as f32 * 0.4).powi(2)).sqrt();
            let lum = if d < w as f32 * 0.18 {
                0.85
            } else if x > w * 2 / 3 && (y / 3) % 2 == 0 {
                0.15
            } else if fx + fy * 0.5 > w as f32 * 1.1 {
                0.7
            } else {
                0.35 + 0.1 * ((fx * 0.7).sin() * (fy * 0.9).cos())
            };
            let tint = [0.9 + 0.1 * (fx / w as f32), 0.8, 0.55 + 0.3 * (fy / h as f32)];
            [lum * tint[0], lum * tint[1], lum * tint[2]]
        })
    }

    const ALL: [Method; 11] = [
        Method::Lmmse,
        Method::Dcb,
        Method::Bilinear,
        Method::Ppg,
        Method::Ahd,
        Method::Rcd,
        Method::DualRcd,
        Method::Vng4,
        Method::Amaze,
        Method::DualRcdVng,
        Method::DualAmazeVng,
    ];

    fn run(img: &RgbFrame, cfa: &Cfa, m: Method) -> RgbFrame {
        demosaic(&mosaic_from_rgb(img, cfa), m)
    }

    #[test]
    fn constant_colour_is_exact_for_all_methods_and_phases() {
        let img = RgbFrame::filled(17, 13, [0.3, 0.55, 0.8]);
        for pat in ["RGGB", "BGGR", "GRBG", "GBRG"] {
            let cfa = Cfa::bayer(pat).unwrap();
            for m in ALL {
                let out = run(&img, &cfa, m);
                for p in &out.data {
                    for c in 0..3 {
                        assert!((p[c] - img.data[0][c]).abs() < 1e-5, "{pat} {m:?} {p:?}");
                    }
                }
            }
        }
        let out = run(&RgbFrame::filled(19, 14, [0.3, 0.55, 0.8]), &Cfa::xtrans(), Method::Ahd);
        assert!(out.data.iter().all(|p| (p[0] - 0.3).abs() < 1e-5 && (p[1] - 0.55).abs() < 1e-5 && (p[2] - 0.8).abs() < 1e-5));
    }

    #[test]
    fn known_samples_are_preserved() {
        let img = edgy_scene(40, 32);
        let cfa = Cfa::bayer("GRBG").unwrap();
        for m in ALL {
            // VNG deliberately merges the two green phases; dual blending smooths known samples.
            if matches!(m, Method::Vng4 | Method::DualRcdVng | Method::DualAmazeVng) {
                continue;
            }
            let out = run(&img, &cfa, m);
            for y in 0..32 {
                for x in 0..40 {
                    let c = cfa.color_at(x, y) as usize;
                    assert!((out.get(x, y)[c] - img.get(x, y)[c]).abs() < 1e-6, "{m:?}");
                }
            }
        }
    }

    #[test]
    fn psnr_thresholds_and_ranking() {
        let smooth = smooth_scene(96, 80);
        let edgy = edgy_scene(96, 80);
        let cfa = Cfa::bayer("RGGB").unwrap();
        let p = |img: &RgbFrame, m| psnr(img, &run(img, &cfa, m), 4);
        let (sb, sp, sa) = (p(&smooth, Method::Bilinear), p(&smooth, Method::Ppg), p(&smooth, Method::Ahd));
        assert!(sb > 38.0 && sp > 38.0 && sa > 38.0, "smooth: bilinear {sb:.1} ppg {sp:.1} ahd {sa:.1}");
        let (eb, ep, ea) = (p(&edgy, Method::Bilinear), p(&edgy, Method::Ppg), p(&edgy, Method::Ahd));
        eprintln!("smooth: bilinear {sb:.1} ppg {sp:.1} ahd {sa:.1}; edgy: bilinear {eb:.1} ppg {ep:.1} ahd {ea:.1}");
        assert!(eb > 20.0, "edgy bilinear {eb:.1}");
        assert!(ep > eb + 6.0, "ppg {ep:.1} vs bilinear {eb:.1}");
        assert!(ea > eb + 6.0, "ahd {ea:.1} vs bilinear {eb:.1}");
        let xt = Cfa::xtrans();
        let xp = psnr(&edgy, &run(&edgy, &xt, Method::Ahd), 6);
        let xb = psnr(&edgy, &run(&edgy, &xt, Method::Bilinear), 6);
        assert!(xp > 20.0 && xp >= xb - 0.5, "xtrans markesteijn {xp:.1} bilinear {xb:.1}");
    }

    #[test]
    fn rcd_and_dual_quality() {
        let edgy = edgy_scene(96, 80);
        let cfa = Cfa::bayer("GBRG").unwrap();
        let p = |m| psnr(&edgy, &run(&edgy, &cfa, m), 4);
        let (b, a, r, d) = (p(Method::Bilinear), p(Method::Ahd), p(Method::Rcd), p(Method::DualRcd));
        eprintln!("edgy: bilinear {b:.1} ahd {a:.1} rcd {r:.1} dual {d:.1}");
        assert!(r > b + 6.0, "rcd {r:.1} vs bilinear {b:.1}");
        assert!(r > a - 1.5, "rcd {r:.1} vs ahd {a:.1}");
        assert!(d >= b && d <= r + 0.5, "dual {d:.1} between bilinear {b:.1} and rcd {r:.1}");
        // a threshold of 0 is RCD itself
        let n = mosaic_from_rgb(&edgy, &cfa);
        let rcd = demosaic(&n, Method::Rcd);
        assert_eq!(demosaic_with(&n, Method::DualRcd, &DemosaicOptions { dual_threshold: 0.0 }).data, rcd.data);
        // flat noise takes the smooth method, edges keep RCD
        let flat = RgbFrame::from_fn(64, 64, |x, y| {
            let k = ((x * 7 + y * 13) % 5) as f32 * 0.0004;
            if x < 32 { [0.30 + k, 0.31 + k, 0.29 + k] } else { [0.8, 0.8, 0.8] }
        });
        let mask = dual::detail_mask(&demosaic(&mosaic_from_rgb(&flat, &cfa), Method::Rcd), 0.2, [1.0; 3]);
        assert!(mask.get(31, 32) > 0.3 && mask.get(10, 32) < 0.05, "{} {}", mask.get(10, 32), mask.get(31, 32));
    }

    /// RCD works in tiles: no seams where they meet, at any phase.
    #[test]
    fn rcd_tiles_have_no_seams() {
        let img = smooth_scene(450, 401);
        for pat in ["RGGB", "BGGR", "GRBG", "GBRG"] {
            let cfa = Cfa::bayer(pat).unwrap();
            let out = run(&img, &cfa, Method::Rcd);
            assert!(psnr(&img, &out, 0) > 38.0, "{pat}: {:.1}", psnr(&img, &out, 0));
            // across the tile boundaries (x = 192, y = 192, 384) as good as elsewhere
            for (x, y) in [(191, 100), (192, 100), (100, 191), (100, 192), (300, 384), (384, 383)] {
                for c in 0..3 {
                    assert!((out.get(x, y)[c] - img.get(x, y)[c]).abs() < 0.01, "{pat} ({x}, {y})");
                }
            }
        }
    }

    /// Mean anisotropy of a demosaiced picture's fine luminance detail: per pixel, how much more its
    /// 3 x 3 high-pass correlates with its horizontal neighbours than with its vertical ones (or the
    /// reverse). Noise has none; the short strokes of a maze pattern have a lot.
    fn anisotropy(img: &RgbFrame) -> f64 {
        let (w, h) = (img.width, img.height);
        let lum: Vec<f32> = img.data.iter().map(|p| 0.25 * p[0] + 0.5 * p[1] + 0.25 * p[2]).collect();
        let mean3 = |x: usize, y: usize| (0..9).map(|k| lum[(y + k / 3 - 1) * w + x + k % 3 - 1]).sum::<f32>() / 9.0;
        let hp: Vec<f32> =
            (0..w * h).map(|i| if i % w == 0 || i % w == w - 1 || i < w || i >= w * (h - 1) { 0.0 } else { lum[i] - mean3(i % w, i / w) }).collect();
        let (mut sum, mut n) = (0f64, 0f64);
        for y in 2..h - 2 {
            for x in 2..w - 2 {
                let i = y * w + x;
                sum += f64::from((hp[i] * (hp[i - 1] + hp[i + 1] - hp[i - w] - hp[i + w])).abs());
                n += 1.0;
            }
        }
        sum / n
    }

    #[test]
    fn flat_noise_does_not_turn_into_a_maze() {
        // a flat grey patch with sensor-like noise: AHD picked horizontal or vertical candidates per
        // pixel by a homogeneity count that noise alone decides, so the picture became short strokes
        let (w, h) = (192, 160);
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut noise = || {
            // sum of four uniforms, roughly Gaussian
            (0..4)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    (seed >> 40) as f32 / (1u64 << 24) as f32 - 0.5
                })
                .sum::<f32>()
                * 0.035
        };
        let cfa = Cfa::bayer("RGGB").unwrap();
        let data = (0..w * h).map(|_| 0.2 + noise()).collect();
        let n = Normalized { width: w, height: h, cpp: 1, data, cfa: Some(cfa) };
        let (ahd, bilinear) = (anisotropy(&demosaic(&n, Method::Ahd)), anisotropy(&demosaic(&n, Method::Bilinear)));
        // the hard choice gave about 11 times bilinear's, the blend about 7.5 times
        assert!(ahd < 9.0 * bilinear, "ahd {ahd:.3e} bilinear {bilinear:.3e}");
    }

    #[test]
    fn a_nan_sample_spreads_no_further_than_the_chosen_candidate_takes_it() {
        // vertical stripes: the vertical candidate wins outright beside them, and the horizontal one,
        // which reads two samples to each side, is the only one that sees a NaN two columns away
        let img = RgbFrame::from_fn(32, 24, |x, _| if (x / 2) % 2 == 0 { [0.2, 0.3, 0.25] } else { [0.7, 0.8, 0.6] });
        let cfa = Cfa::bayer("RGGB").unwrap();
        let mut n = mosaic_from_rgb(&img, &cfa);
        n.data[12 * 32 + 16] = f32::NAN;
        let out = demosaic(&n, Method::Ahd);
        let bad = out.data.iter().filter(|p| p.iter().any(|v| !v.is_finite())).count();
        assert!(bad <= 9, "{bad} pixels not finite");
    }

    #[test]
    fn tiny_and_degenerate_inputs() {
        let cfa = Cfa::bayer("RGGB").unwrap();
        for (w, h) in [(1, 1), (2, 2), (3, 5), (5, 3), (1, 7)] {
            let img = RgbFrame::filled(w, h, [0.5; 3]);
            for m in ALL {
                let out = run(&img, &cfa, m);
                assert_eq!((out.width, out.height), (w, h));
                assert!(out.data.iter().all(|p| p.iter().all(|v| v.is_finite())));
            }
        }
        let n = Normalized { width: 2, height: 1, cpp: 1, data: vec![0.2, 0.4], cfa: None };
        assert_eq!(demosaic(&n, Method::Ahd).data, vec![[0.2; 3], [0.4; 3]]);
        let n = Normalized { width: 1, height: 1, cpp: 3, data: vec![0.1, 0.2, 0.3], cfa: None };
        assert_eq!(demosaic(&n, Method::Ahd).data, vec![[0.1, 0.2, 0.3]]);
    }

    #[test]
    fn non_finite_samples_do_not_panic() {
        // regression: NaN samples (a float DNG) gave AHD and PPG NaN bounds for `f32::clamp`, which panics
        let cfa = Cfa::bayer("RGGB").unwrap();
        let mut patchy = mosaic_from_rgb(&edgy_scene(24, 20), &cfa);
        for (i, v) in patchy.data.iter_mut().enumerate() {
            let (x, y) = (i % 24, i / 24);
            if (8..12).contains(&x) && (6..10).contains(&y) {
                *v = f32::NAN;
            } else if i % 7 == 0 {
                *v = if i % 2 == 0 { f32::INFINITY } else { f32::NEG_INFINITY };
            }
        }
        let all_nan = Normalized { width: 9, height: 7, cpp: 1, data: vec![f32::NAN; 63], cfa: Some(cfa) };
        for n in [&patchy, &all_nan] {
            for m in [Method::Bilinear, Method::Ppg, Method::Ahd] {
                let out = demosaic(n, m);
                assert_eq!((out.width, out.height), (n.width, n.height), "{m:?}");
            }
        }
        // without NaN bounds it is the `f32::clamp` it replaced, bit for bit (finite results stay identical)
        let vals = [f32::NEG_INFINITY, -3e38, -2.5, -0.0, 0.0, 1e-40, 0.5, 1.0, 3e38, f32::INFINITY];
        for v in vals {
            for a in vals {
                for b in vals {
                    assert_eq!(clamp_between(v, a, b).to_bits(), v.clamp(a.min(b), a.max(b)).to_bits(), "{v} {a} {b}");
                }
            }
        }
    }

    #[test]
    fn reflect_indices() {
        assert_eq!(reflect(-1, 5), 1);
        assert_eq!(reflect(-2, 5), 2);
        assert_eq!(reflect(5, 5), 3);
        assert_eq!(reflect(6, 5), 2);
        assert_eq!(reflect(3, 1), 0);
        assert_eq!(reflect(-7, 2), 1);
    }

    /// Neutral bars slanted 11°, antialiased: window mullions, railings, roof lines.
    fn slanted_bars(w: usize, h: usize) -> RgbFrame {
        RgbFrame::from_fn(w, h, |x, y| {
            let mut v = 0.0;
            for s in 0..16 {
                let (fx, fy) = (x as f32 + (s % 4) as f32 / 4.0 + 0.125, y as f32 + (s / 4) as f32 / 4.0 + 0.125);
                v += if ((fx + 0.2 * fy) / 5.0).floor() as i32 % 2 == 0 { 0.75 } else { 0.12 };
            }
            [v / 16.0; 3]
        })
    }

    /// A neutral scene's colour differences jump at every edge once the mosaic is unbalanced
    /// (camera = truth / wb); demosaicing the balanced mosaic must recover it as well as the
    /// same scene shot at wb = 1, for daylight and tungsten multipliers alike.
    #[test]
    fn neutral_edges_demosaic_as_well_under_any_white_balance() {
        let cfa = Cfa::bayer("RGGB").unwrap();
        let scenes = [("Siemens star", crate::quality_support::scene(1, 192, 192)), ("slanted bars", slanted_bars(192, 192))];
        for (name, truth) in &scenes {
            for method in [Method::Rcd, Method::Amaze, Method::Ahd, Method::Lmmse, Method::DualRcdVng] {
                let reference = psnr(truth, &demosaic(&mosaic_from_rgb(truth, &cfa), method), 16);
                for wb in [[2.2, 1.0, 1.6], [1.35, 1.0, 2.9]] {
                    let camera = truth.map(|p| [p[0] / wb[0], p[1] / wb[1], p[2] / wb[2]]);
                    let unbalanced = demosaic(&mosaic_from_rgb(&camera, &cfa), method).map(|p| [p[0] * wb[0], p[1] * wb[1], p[2] * wb[2]]);
                    let out = demosaic_balanced(mosaic_from_rgb(&camera, &cfa), method, &DemosaicOptions::default(), wb)
                        .map(|p| [p[0] * wb[0], p[1] * wb[1], p[2] * wb[2]]);
                    let (balanced, before) = (psnr(truth, &out, 16), psnr(truth, &unbalanced, 16));
                    assert!(
                        balanced > reference - 0.5,
                        "{name} {method:?} {wb:?}: {balanced:.1} dB (wb = 1: {reference:.1}, unbalanced: {before:.1})"
                    );
                }
            }
        }
        // nothing to balance: the plain demosaic
        let n = mosaic_from_rgb(&scenes[0].1, &cfa);
        assert_eq!(demosaic_balanced(n.clone(), Method::Rcd, &DemosaicOptions::default(), [2.0, 2.0, 2.0]).data, demosaic(&n, Method::Rcd).data);
    }

    #[test]
    #[ignore]
    fn throughput() {
        let (w, h) = (6000, 4000);
        let img = smooth_scene(w, h);
        let cfa = Cfa::bayer("RGGB").unwrap();
        let n = mosaic_from_rgb(&img, &cfa);
        for m in ALL {
            let t = std::time::Instant::now();
            let _ = demosaic(&n, m);
            let s = t.elapsed().as_secs_f64();
            println!("{m:?}: {:.1} MP/s ({:.0} ms for 24 MP)", (w * h) as f64 / 1e6 / s, s * 1e3);
        }
        let n = mosaic_from_rgb(&img, &Cfa::xtrans());
        let t = std::time::Instant::now();
        let _ = demosaic(&n, Method::Ahd);
        println!("X-Trans Markesteijn: {:.1} MP/s", (w * h) as f64 / 1e6 / t.elapsed().as_secs_f64());
    }
}

#[cfg(test)]
mod tests_pinned;
