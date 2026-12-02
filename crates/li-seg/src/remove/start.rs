//! What the sampler starts from under the hole. RORem, like diffusers' SDXL inpainting it is run
//! as, starts at strength 0.99 from the window's own latents noised: about a tenth of their signal
//! is left at the first of 25 Euler steps and near a quarter at the first of the 4-step sampler's,
//! and what is left is the low frequencies. Under a large, smooth, strongly coloured object that is
//! the object, which the model then paints back; in training the noised latents were the target's,
//! the object already gone.
//!
//! So the start is made from the window with the hole filled smoothly from round it first: the
//! push-pull interpolation of Gortler et al., "The Lumigraph" (SIGGRAPH 1996), the known pixels
//! averaged down a pyramid by weight and the averages brought back up bilinearly where a level
//! knows nothing. Outside the hole the window is its own.
//!
//! Ported from Greycard's `crates/greycard-ai/src/remove/start.rs` (GPL-3.0-or-later, see
//! `docs/PORTS.md`).

use crate::lama::Rgb;

/// A level of the pyramid: its width and height, its colours premultiplied by its weights, and
/// the weights, at most 1.
type Level = (usize, usize, Vec<[f64; 3]>, Vec<f64>);

/// `image` with every pixel where `hole` is nonzero made up from the pixels where it is zero,
/// smoothly, by push-pull: nothing of what was under the hole kept. The picture unchanged where
/// nothing is known.
pub(crate) fn prefilled(image: &Rgb, hole: &[f32]) -> Rgb {
    let (w, h) = image.dimensions();
    let weights: Vec<f64> = hole.iter().map(|&m| f64::from(u8::from(m <= 0.0))).collect();
    let colors: Vec<[f64; 3]> = image.data.iter().zip(&weights).map(|(p, &a)| p.map(|v| f64::from(v) * a)).collect();
    let mut levels: Vec<Level> = vec![(w, h, colors, weights)];
    // Push: down by two until one pixel, a coarse pixel the sum of the fine ones it covers, its
    // weight held to 1.
    while let Some((lw, lh, colors, weights)) = levels.last().filter(|l| l.0 > 1 || l.1 > 1) {
        let (nw, nh) = (lw.div_ceil(2), lh.div_ceil(2));
        let mut nc = vec![[0.0f64; 3]; nw * nh];
        let mut na = vec![0.0f64; nw * nh];
        for y in 0..*lh {
            for x in 0..*lw {
                let (s, d) = (y * lw + x, (y / 2) * nw + x / 2);
                na[d] += weights[s];
                for c in 0..3 {
                    nc[d][c] += colors[s][c];
                }
            }
        }
        for (c, a) in nc.iter_mut().zip(na.iter_mut()) {
            if *a > 1.0 {
                c.iter_mut().for_each(|v| *v /= *a);
                *a = 1.0;
            }
        }
        levels.push((nw, nh, nc, na));
    }
    let Some((_, _, top, a)) = levels.last() else {
        return image.clone();
    };
    if a[0] <= 0.0 {
        return image.clone();
    }
    // Pull: from the top down, each level's own colours where it knows them and the coarser
    // level's, read bilinearly, where it does not.
    let mut full: Vec<[f64; 3]> = vec![top[0].map(|v| v / a[0])];
    let (mut fw, mut fh) = (1usize, 1usize);
    for (lw, lh, colors, weights) in levels.iter().rev().skip(1) {
        let (lw, lh) = (*lw, *lh);
        let at = |x: f64, len: usize| -> (usize, usize, f64) {
            let p = ((x + 0.5) / 2.0 - 0.5).clamp(0.0, (len - 1) as f64);
            let i = p.floor() as usize;
            (i, (i + 1).min(len - 1), p - i as f64)
        };
        let mut next = Vec::with_capacity(lw * lh);
        for y in 0..lh {
            let (y0, y1, ty) = at(y as f64, fh);
            for x in 0..lw {
                let (x0, x1, tx) = at(x as f64, fw);
                let i = y * lw + x;
                let a = weights[i];
                next.push(std::array::from_fn(|c| {
                    let top = full[y0 * fw + x0][c] * (1.0 - tx) + full[y0 * fw + x1][c] * tx;
                    let bottom = full[y1 * fw + x0][c] * (1.0 - tx) + full[y1 * fw + x1][c] * tx;
                    colors[i][c] + (1.0 - a) * (top * (1.0 - ty) + bottom * ty)
                }));
            }
        }
        full = next;
        (fw, fh) = (lw, lh);
    }
    let mut out = image.clone();
    for (i, _) in hole.iter().enumerate().filter(|(_, m)| **m > 0.0) {
        out.data[i] = full[i].map(|v| v as f32);
    }
    out
}
