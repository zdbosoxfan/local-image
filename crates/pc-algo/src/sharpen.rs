//! Unsharp Mask, Smart Sharpen (basic), High Pass.

use photocraft_geom::Rect;

use crate::Ctx;
use crate::image::Image;

fn with_blur(src: &Image, out: Rect, ctx: &Ctx, radius: f32, mut f: impl FnMut(f32, f32) -> f32) -> Vec<f32> {
    // local-image: the same blur as Gaussian Blur (running-sum boxes above r = 4), instead of a
    // direct O(r) kernel: Unsharp Mask r = 40 on 24 MP took 31x as long as Gaussian Blur r = 40.
    let blurred = crate::blur::gaussian(src, out, ctx, radius);
    let mut res = src.crop(out);
    let n = src.ch;
    let cc = if ctx.alpha { n - 1 } else { n };
    for (px, bl) in res.chunks_exact_mut(n).zip(blurred.chunks_exact(n)) {
        if ctx.alpha && px[n - 1] <= 0.0 {
            continue;
        }
        for c in 0..cc {
            px[c] = f(px[c], bl[c]);
        }
    }
    res
}

pub(crate) fn unsharp(src: &Image, out: Rect, ctx: &Ctx, amount: f32, radius: f32, threshold: f32) -> Vec<f32> {
    let k = amount / 100.0;
    let t = threshold / 255.0;
    with_blur(src, out, ctx, radius, |o, b| {
        let d = o - b;
        if d.abs() + 1e-6 >= t { o + k * d } else { o }
    })
}

pub(crate) fn smart(src: &Image, out: Rect, ctx: &Ctx, amount: f32, radius: f32, reduce_noise: f32) -> Vec<f32> {
    let k = amount / 100.0;
    let nr = (reduce_noise / 100.0).clamp(0.0, 1.0);
    with_blur(src, out, ctx, radius, |o, b| {
        let d = o - b;
        // Suppress small (noise-level) differences.
        let keep = 1.0 - nr * (-(d.abs() * 40.0)).exp();
        o + k * d * keep
    })
}

pub(crate) fn high_pass(src: &Image, out: Rect, ctx: &Ctx, radius: f32) -> Vec<f32> {
    with_blur(src, out, ctx, radius, |o, b| 0.5 + (o - b))
}

#[cfg(test)]
mod tests {
    use photocraft_geom::Rect;

    use crate::image::Image;
    use crate::{ColorMode, Ctx, FilterParams, kernel};

    /// Unsharp Mask blurs with Gaussian Blur itself (running-sum boxes at large radii), so it
    /// costs no more than Gaussian Blur at the same radius and its halo matches.
    #[test]
    fn unsharp_mask_sharpens_against_the_gaussian_blur() {
        let (w, h, radius) = (48, 32, 12.0f32);
        let m = (radius * 3.0).ceil() as i32 + 1;
        let src_rect = Rect::new(-m, -m, w + m, h + m);
        let mut img = Image::new(src_rect, 3);
        let mut s = 0x9e37_79b9u32;
        for v in img.data.iter_mut() {
            s ^= s << 13;
            s ^= s >> 17;
            s ^= s << 5;
            *v = (s % 256) as f32 / 255.0;
        }
        let out = Rect::new(0, 0, w, h);
        let ctx = Ctx { bounds: src_rect, mode: ColorMode::Rgb, alpha: false };
        let blurred = kernel(&FilterParams::GaussianBlur { radius }, &img, out, &ctx);
        let expected: Vec<f32> = img.crop(out).iter().zip(&blurred).map(|(o, b)| o + (o - b)).collect();
        let sharpened = kernel(&FilterParams::UnsharpMask { amount: 100.0, radius, threshold: 0.0 }, &img, out, &ctx);
        assert_eq!(sharpened, expected);
    }
}
