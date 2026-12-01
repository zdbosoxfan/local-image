//! Blurs: Gaussian, box, motion, radial, surface.

use li_raster::blur::{premultiply, unpremultiply};
use li_raster::frame::Edge;
use lightcraft_sysmem::jobs::Interrupt;
use photocraft_geom::Rect;

use crate::image::Image;
use crate::photo_util::{par_map, par_rows};
use crate::{Ctx, FilterParams, RadialMethod};

pub(crate) use li_raster::blur::gaussian_kernel;

/// Half-width of Gaussian Blur's kernel for every radius below 1 (`gaussian_kernel`'s at radius 1).
pub(crate) const SMALL_GAUSSIAN_HALF: i32 = 3;

/// Gaussian Blur's kernel for `radius` (its standard deviation). Sampling the curve at whole
/// pixels leaves a small radius almost no blur (at 0.3 the neighbour weight is a tenth of the
/// spread asked for). Below 1 the sampling width is instead chosen so the kernel has exactly the
/// variance `radius²`, at one fixed half-width so the variance rises steadily with the width and
/// the blur grows without dips; from 1 up the sampled kernel is within about 0.4% of it.
pub(crate) fn gaussian_blur_kernel(radius: f32) -> Vec<f32> {
    if !(0.05..1.0).contains(&radius) {
        return gaussian_kernel(radius);
    }
    let variance = |k: &[f32]| k.iter().zip(-SMALL_GAUSSIAN_HALF..).map(|(w, i)| w * (i * i) as f32).sum::<f32>();
    let sampled = |width: f32| {
        let k: Vec<f32> = (-SMALL_GAUSSIAN_HALF..=SMALL_GAUSSIAN_HALF).map(|i| (-(i * i) as f32 / (2.0 * width * width)).exp()).collect();
        let s: f32 = k.iter().sum();
        k.into_iter().map(|v| v / s).collect::<Vec<f32>>()
    };
    let target = radius * radius;
    // The sampled kernel's variance only falls short of sigma², so the width lies above `radius`.
    let (mut lo, mut hi) = (radius, radius + 1.0);
    for _ in 0..40 {
        let mid = 0.5 * (lo + hi);
        if variance(&sampled(mid)) < target {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    sampled(0.5 * (lo + hi))
}

/// Separable convolution of `src` (premultiplied internally) for `out`.
/// `src` must cover `out` grown by the kernel radii.
pub(crate) fn conv_sep(src: &Image, out: Rect, kx: &[f32], ky: &[f32], alpha: bool) -> Vec<f32> {
    let n = src.ch;
    let (rx, ry) = ((kx.len() / 2) as i32, (ky.len() / 2) as i32);
    let (ow, oh) = (out.width() as usize, out.height() as usize);
    // Premultiplied copy of the needed source window.
    let win = Rect::new(out.x0 - rx, out.y0 - ry, out.x1 + rx, out.y1 + ry);
    let ww = win.width() as usize;
    let mut p = vec![0.0f32; ww * win.height() as usize * n];
    for y in win.y0..win.y1 {
        for x in win.x0..win.x1 {
            let o = ((y - win.y0) as usize * ww + (x - win.x0) as usize) * n;
            for c in 0..n {
                p[o + c] = src.get(x, y, c);
            }
        }
    }
    premultiply(&mut p, n, alpha);
    let mut res = li_raster::blur::convolve_padded(&p, ow, oh, n, kx, ky);
    unpremultiply(&mut res, n, alpha);
    res
}

pub(crate) fn gaussian(src: &Image, out: Rect, ctx: &Ctx, radius: f32) -> Vec<f32> {
    // Exact kernel for small radii; beyond that three box passes approximate the Gaussian with
    // cost independent of the radius (Kovesi, "Fast almost-Gaussian filtering", 2010).
    match box_widths(&FilterParams::GaussianBlur { radius }) {
        Some(boxes) => box_passes(src, out, ctx.alpha, &boxes),
        None => {
            let k = gaussian_blur_kernel(radius);
            conv_sep(src, out, &k, &k, ctx.alpha)
        }
    }
}

/// The box widths (odd) a blur runs as running-sum passes along each axis, or `None` when it uses a
/// direct kernel (small radii, where the kernel is quicker).
pub(crate) fn box_widths(params: &FilterParams) -> Option<Vec<usize>> {
    match *params {
        FilterParams::GaussianBlur { radius } if radius > 4.0 => Some(li_raster::blur::box_radii(radius).iter().map(|r| 2 * r + 1).collect()),
        FilterParams::BoxBlur { radius } => {
            let r = box_radius(radius);
            (r > 4).then(|| vec![2 * r + 1])
        }
        _ => None,
    }
}

/// Largest box-blur radius run (Photoshop's largest is 999): the line scratch grows with the
/// radius, and `2 * r + 1` must not overflow.
const MAX_BOX_RADIUS: f32 = 16384.0;

fn box_radius(radius: f32) -> usize {
    radius.clamp(0.0, MAX_BOX_RADIUS).round() as usize
}

use li_raster::blur::{Scratch, line_passes};

/// Rows of the horizontal passes handed to one worker (they share its scratch buffers).
const ROWS_PER_TASK: usize = 8;
/// Width in pixels of the column strips the vertical passes work on (a divisor of the tile size).
pub(crate) const STRIP: i32 = 64;

/// Samples of a column strip of an output area.
pub(crate) type Strip = (Rect, Vec<f32>);

/// Box blurs of the given (odd) widths, one after another along each axis, of the `n`-channel
/// pixels of `src` extended beyond it by repeating its edge pixels (alpha-weighted when `alpha`).
/// `read(row, buf)` fills `buf` with the samples of a one-pixel-high rectangle inside `src`.
///
/// Running sums make the cost independent of the widths, and only `src`'s own rows and the output
/// columns are blurred: the repeated edges are never read or blurred as 2-D margins, so a huge
/// radius costs about what a small one does. Returns the straight results for `out` as column
/// strips (`None` when `ctl` was cancelled).
pub(crate) fn box_blur(
    src: Rect,
    read: &(dyn Fn(Rect, &mut Vec<f32>) + Sync),
    out: Rect,
    n: usize,
    alpha: bool,
    boxes: &[usize],
    ctl: &Interrupt,
) -> Option<Vec<Strip>> {
    let radii: Vec<usize> = boxes.iter().map(|w| w / 2).collect();
    let reach = i32::try_from(radii.iter().sum::<usize>()).unwrap_or(i32::MAX);
    let (ow, oh) = (out.width() as usize, out.height() as usize);
    let used = src.intersect(&out.inflate(reach));
    if used.is_empty() || n == 0 {
        // Nothing to read: transparent, as `Image::get` reads outside an image.
        return Some(strips(out).map(|t| (t, vec![0.0; t.width() as usize * oh * n])).collect());
    }
    // Horizontal passes over `used`'s rows only (the repeated rows above and below it would just
    // repeat their results), for the output columns. Each row is extended to the passes' reach by
    // repeating its end pixels.
    let mut h = vec![0.0f32; used.height() as usize * ow * n];
    let (left, right) = ((used.x0 - out.x0.saturating_sub(reach)) as usize, (out.x1.saturating_add(reach) - used.x1) as usize);
    par_rows(&mut h, ow * ROWS_PER_TASK, n, |task, chunk| {
        let (mut row, mut s) = (Vec::new(), Scratch::default());
        for (k, dst) in chunk.chunks_exact_mut(ow * n).enumerate() {
            if ctl.cancelled() {
                return;
            }
            let y = used.y0 + (task * ROWS_PER_TASK + k) as i32;
            read(Rect::new(used.x0, y, used.x1, y + 1), &mut row);
            premultiply(&mut row, n, alpha);
            let (Some(first), Some(last)) = (row.get(..n), row.get(row.len().saturating_sub(n)..)) else { return };
            s.line.clear();
            (0..left).for_each(|_| s.line.extend_from_slice(first));
            s.line.extend_from_slice(&row);
            (0..right).for_each(|_| s.line.extend_from_slice(last));
            line_passes(dst, n, &radii, &mut s);
        }
    });
    // Vertical passes, strip by strip, the same way down the columns.
    let (top, bottom) = ((used.y0 - out.y0.saturating_sub(reach)) as usize, (out.y1.saturating_add(reach) - used.y1) as usize);
    let (rows, stride) = (used.height() as usize, ow * n);
    let strips: Vec<Rect> = strips(out).collect();
    let done = par_map(strips.len(), |k| {
        let t = strips[k];
        if ctl.cancelled() {
            return (t, Vec::new());
        }
        let (sx, w) = ((t.x0 - out.x0) as usize * n, t.width() as usize * n);
        let row = |y: usize| &h[y * stride + sx..y * stride + sx + w];
        let mut s = Scratch::default();
        (0..top).for_each(|_| s.line.extend_from_slice(row(0)));
        (0..rows).for_each(|y| s.line.extend_from_slice(row(y)));
        (0..bottom).for_each(|_| s.line.extend_from_slice(row(rows - 1)));
        let mut res = vec![0.0f32; oh * w];
        line_passes(&mut res, w, &radii, &mut s);
        unpremultiply(&mut res, n, alpha);
        (t, res)
    });
    (!ctl.cancelled()).then_some(done)
}

/// Column strips of `out` at multiples of [`STRIP`], so each lies inside one tile column.
fn strips(out: Rect) -> impl Iterator<Item = Rect> {
    (out.x0.div_euclid(STRIP) * STRIP..out.x1)
        .step_by(STRIP as usize)
        .map(move |x| Rect::new(x.max(out.x0), out.y0, x.saturating_add(STRIP).min(out.x1), out.y1))
}
const _: () = assert!(photocraft_geom::TILE_SIZE % STRIP == 0);

/// [`box_blur`] of an image (edges repeated) into one interleaved buffer for `out`.
fn box_passes(src: &Image, out: Rect, alpha: bool, boxes: &[usize]) -> Vec<f32> {
    let n = src.ch;
    let read = |r: Rect, buf: &mut Vec<f32>| {
        buf.clear();
        buf.extend_from_slice(src.row(r));
    };
    let ow = out.width() as usize * n;
    let mut res = vec![0.0f32; ow * out.height() as usize];
    if res.is_empty() {
        return res;
    }
    for (t, data) in box_blur(src.rect, &read, out, n, alpha, boxes, &Interrupt::NONE).unwrap_or_default() {
        let (x0, w) = ((t.x0 - out.x0) as usize * n, t.width() as usize * n);
        for (dst, s) in res.chunks_exact_mut(ow).zip(data.chunks_exact(w)) {
            dst[x0..x0 + w].copy_from_slice(s);
        }
    }
    res
}

pub(crate) fn boxed(src: &Image, out: Rect, ctx: &Ctx, radius: f32) -> Vec<f32> {
    match box_widths(&FilterParams::BoxBlur { radius }) {
        Some(boxes) => box_passes(src, out, ctx.alpha, &boxes),
        None => {
            let r = box_radius(radius);
            let k = vec![1.0 / (2 * r + 1) as f32; 2 * r + 1];
            conv_sep(src, out, &k, &k, ctx.alpha)
        }
    }
}

fn average_samples(src: &Image, out: Rect, ctx: &Ctx, mut offsets: impl FnMut(f32, f32, &mut Vec<(f32, f32)>)) -> Vec<f32> {
    let n = src.ch;
    let mut res = Vec::with_capacity(out.width() as usize * out.height() as usize * n);
    let mut pts = Vec::new();
    let mut tmp = vec![0.0f32; n];
    let mut acc = vec![0.0f32; n];
    for y in out.y0..out.y1 {
        for x in out.x0..out.x1 {
            let (cx, cy) = (x as f32 + 0.5, y as f32 + 0.5);
            pts.clear();
            offsets(cx, cy, &mut pts);
            for a in acc.iter_mut() {
                *a = 0.0;
            }
            for &(sx, sy) in &pts {
                src.sample(sx, sy, Edge::Repeat, src.rect, ctx.alpha, &mut tmp);
                // Accumulate premultiplied.
                let a = if ctx.alpha { tmp[n - 1] } else { 1.0 };
                for c in 0..n {
                    acc[c] += if ctx.alpha && c < n - 1 { tmp[c] * a } else { tmp[c] };
                }
            }
            let k = 1.0 / pts.len().max(1) as f32;
            for a in acc.iter_mut() {
                *a *= k;
            }
            if ctx.alpha {
                let a = acc[n - 1];
                for v in acc.iter_mut().take(n - 1) {
                    *v = if a > 1e-7 { *v / a } else { 0.0 };
                }
            }
            res.extend_from_slice(&acc);
        }
    }
    res
}

pub(crate) fn motion(src: &Image, out: Rect, ctx: &Ctx, angle: f32, distance: f32) -> Vec<f32> {
    let d = distance.abs();
    if d < 0.5 {
        return src.crop(out);
    }
    let (s, c) = angle.to_radians().sin_cos();
    let steps = d.ceil() as i32;
    average_samples(src, out, ctx, |x, y, pts| {
        for i in 0..=steps {
            let t = i as f32 / steps as f32 - 0.5;
            pts.push((x + c * d * t, y - s * d * t));
        }
    })
}

pub(crate) fn radial(src: &Image, out: Rect, ctx: &Ctx, amount: f32, method: RadialMethod, center: (f32, f32)) -> Vec<f32> {
    let b = ctx.bounds;
    let (cx, cy) = (b.x0 as f32 + b.width() as f32 * center.0, b.y0 as f32 + b.height() as f32 * center.1);
    let amount = amount.clamp(0.0, 100.0);
    average_samples(src, out, ctx, |x, y, pts| {
        let (dx, dy) = (x - cx, y - cy);
        let r = (dx * dx + dy * dy).sqrt();
        match method {
            RadialMethod::Spin => {
                // Arc of `amount` degrees centred on the pixel.
                let arc = amount.to_radians();
                let n = ((arc * r).ceil() as i32).clamp(1, 64);
                for i in 0..=n {
                    let t = (i as f32 / n as f32 - 0.5) * arc;
                    let (s, c) = t.sin_cos();
                    pts.push((cx + dx * c - dy * s, cy + dx * s + dy * c));
                }
            }
            RadialMethod::Zoom => {
                // Samples along the ray, up to amount/2 % closer to the centre.
                let span = amount / 200.0;
                let n = ((span * r).ceil() as i32).clamp(1, 64);
                for i in 0..=n {
                    let k = 1.0 - span * i as f32 / n as f32;
                    pts.push((cx + dx * k, cy + dy * k));
                }
            }
        }
    })
}

/// [`surface`] for 8-bit samples (every colour sample in the window is `k / 255`; `None`
/// otherwise): a 256-bin histogram of each channel over the window slides along the row, adding
/// and removing one column per step, so a pixel costs O(radius + levels) instead of O(radius^2).
/// Each level is weighted with the same expression as the direct sum.
fn surface_8bit(src: &Image, out: Rect, ctx: &Ctx, r: i32, t: f32, reach: usize) -> Option<Vec<f32>> {
    let n = src.ch;
    let cc = if ctx.alpha { n - 1 } else { n };
    let win = out.inflate(r);
    let (ww, wh) = (win.width() as usize, win.height() as usize);
    // Level of every colour sample in the window; `SKIP` where the pixel is transparent (the
    // direct sum skips those). Outside the source reads as 0, as `Image::get` does.
    const SKIP: u16 = 256;
    let mut lv = vec![0u16; ww * wh * cc];
    for y in win.y0..win.y1 {
        for x in win.x0..win.x1 {
            let i = ((y - win.y0) as usize * ww + (x - win.x0) as usize) * cc;
            let skip = ctx.alpha && src.get(x, y, n - 1) <= 0.0;
            for c in 0..cc {
                let v = src.get(x, y, c);
                let k = (v * 255.0).round();
                if !(0.0..=255.0).contains(&k) || (k / 255.0).to_bits() != v.to_bits() {
                    return None;
                }
                lv[i + c] = if skip { SKIP } else { k as u16 };
            }
        }
    }
    let (ow, oh) = (out.width() as usize, out.height() as usize);
    let side = (2 * r + 1) as usize;
    let mut res = vec![0.0f32; ow * oh * n];
    let mut hist = [0u32; 257];
    for oy in 0..oh {
        for c in 0..cc {
            hist.fill(0);
            // Window of output column 0: window rows oy..oy + side, columns 0..side.
            let col = |hist: &mut [u32; 257], wx: usize, add: bool| {
                for wy in oy..oy + side {
                    let k = lv[(wy * ww + wx) * cc + c] as usize;
                    if add {
                        hist[k] += 1;
                    } else {
                        hist[k] -= 1;
                    }
                }
            };
            for wx in 0..side {
                col(&mut hist, wx, true);
            }
            for ox in 0..ow {
                let p = src.px(out.x0 + ox as i32, out.y0 + oy as i32);
                let v0 = p[c];
                let k0 = (v0 * 255.0).round() as usize;
                let (mut acc, mut wsum) = (0.0f64, 0.0f64);
                for (k, &cnt) in hist.iter().enumerate().take(256.min(k0 + reach + 1)).skip(k0.saturating_sub(reach)) {
                    if cnt == 0 {
                        continue;
                    }
                    let v = k as f32 / 255.0;
                    let w = (1.0 - (v - v0).abs() / t).max(0.0);
                    acc += f64::from(v * w) * f64::from(cnt);
                    wsum += f64::from(w) * f64::from(cnt);
                }
                res[(oy * ow + ox) * n + c] = if wsum > 0.0 { (acc / wsum) as f32 } else { v0 };
                if ox + 1 < ow {
                    col(&mut hist, ox, false);
                    col(&mut hist, ox + side, true);
                }
            }
        }
        if ctx.alpha {
            for ox in 0..ow {
                res[(oy * ow + ox) * n + n - 1] = src.px(out.x0 + ox as i32, out.y0 + oy as i32)[n - 1];
            }
        }
    }
    Some(res)
}

pub(crate) fn surface(src: &Image, out: Rect, ctx: &Ctx, radius: f32, threshold: f32) -> Vec<f32> {
    let r = radius.max(0.0).round() as i32;
    let t = (threshold.max(1.0) / 255.0) * 2.5;
    // Levels within the threshold of the centre (the only ones with any weight), on each side.
    let reach = ((t * 255.0).ceil() as usize).min(255);
    let side = (2 * r + 1) as usize;
    if side * side > 2 * reach + 1 + 4 * side
        && let Some(res) = surface_8bit(src, out, ctx, r, t, reach)
    {
        return res;
    }
    surface_direct(src, out, ctx, r, t)
}

/// [`surface`] by summing the whole (2r + 1)^2 window of every pixel.
fn surface_direct(src: &Image, out: Rect, ctx: &Ctx, r: i32, t: f32) -> Vec<f32> {
    let n = src.ch;
    let cc = if ctx.alpha { n - 1 } else { n };
    let mut res = Vec::with_capacity(out.width() as usize * out.height() as usize * n);
    for y in out.y0..out.y1 {
        for x in out.x0..out.x1 {
            let p = src.px(x, y);
            for (c, &v0) in p.iter().enumerate().take(cc) {
                let (mut acc, mut wsum) = (0.0, 0.0);
                for yy in y - r..=y + r {
                    for xx in x - r..=x + r {
                        if ctx.alpha && src.get(xx, yy, n - 1) <= 0.0 {
                            continue;
                        }
                        let v = src.get(xx, yy, c);
                        let w = (1.0 - (v - v0).abs() / t).max(0.0);
                        acc += v * w;
                        wsum += w;
                    }
                }
                res.push(if wsum > 0.0 { acc / wsum } else { v0 });
            }
            if ctx.alpha {
                res.push(p[n - 1]);
            }
        }
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;
    use photocraft_color::{ColorMode, PixelFormat, SampleType};
    use photocraft_raster::Surface;

    /// Gaussian Blur spreads a hard edge for every radius from 0.05, growing smoothly with the
    /// radius (no dead zone up to 0.3, then a jump, nor dips at 1/3 and 2/3); from 1 up the kernel is
    /// unchanged, and small radii stay tile independent.
    #[test]
    fn small_gaussian_radii_blur_smoothly() {
        let spread = |k: &[f32]| {
            let r = (k.len() / 2) as f32;
            k.iter().enumerate().map(|(i, w)| w * (i as f32 - r).powi(2)).sum::<f32>()
        };
        let edge = |r: f32| {
            let k = gaussian_blur_kernel(r);
            k[k.len() / 2 + 1..].iter().sum::<f32>()
        };
        let mut last = 0.0f32;
        for step in 1..=20 {
            let radius = step as f32 * 0.05;
            let k = gaussian_blur_kernel(radius);
            assert!((k.iter().sum::<f32>() - 1.0).abs() < 1e-5, "normalised at {radius}");
            if radius < 1.0 {
                assert!((spread(&k) - radius * radius).abs() < 1e-4, "variance at {radius}: {}", spread(&k));
            }
            assert!(edge(radius) > last, "radius {radius}: edge {} after {last}", edge(radius));
            if radius > 0.1 {
                assert!(edge(radius) - last < 0.05, "radius {radius}: jump from {last}");
            }
            last = edge(radius);
        }
        assert!((edge(0.999) - edge(1.0)).abs() < 0.005, "{} vs {}", edge(0.999), edge(1.0));
        for pair in [(0.33f32, 0.34f32), (0.66, 0.67)] {
            assert!(edge(pair.1) > edge(pair.0), "edge falls from {} to {}", pair.0, pair.1);
        }
        for radius in [0.98f32, 0.995, 0.998, 0.9995] {
            let k = gaussian_blur_kernel(radius);
            assert!((spread(&k) - radius * radius).abs() < 2e-5, "variance at {radius}: {}", spread(&k));
        }
        for radius in [1.0, 1.5, 3.0, 4.0] {
            assert_eq!(gaussian_blur_kernel(radius), gaussian_kernel(radius), "{radius}");
        }
        assert_eq!(gaussian_blur_kernel(0.0), vec![1.0]);

        let canvas = Rect::new(0, 0, 24, 24);
        let s = noisy(PixelFormat::RGBA32F, canvas, 7);
        let p = FilterParams::GaussianBlur { radius: 0.1 };
        let whole = crate::apply_tiled(&s, &p, canvas, canvas, None, 64, None).read_region(canvas);
        let tiled = crate::apply_tiled(&s, &p, canvas, canvas, None, 5, None).read_region(canvas);
        assert!(whole == tiled, "tiles of a 0.1 px blur match the whole image");
    }

    /// Unsharp Mask and Smart Sharpen blur through `gaussian`, so at every radius they read as far
    /// past a tile as Gaussian Blur does (below 1 its kernel has a fixed half-width).
    #[test]
    fn sharpeners_read_as_far_past_a_tile_as_their_blur() {
        for radius in [0.1f32, 0.3, 0.5, 0.9, 1.0, 2.5] {
            let blur = FilterParams::GaussianBlur { radius }.halo();
            assert_eq!(FilterParams::UnsharpMask { amount: 100.0, radius, threshold: 0.0 }.halo(), blur, "Unsharp Mask at {radius}");
            assert_eq!(FilterParams::SmartSharpen { amount: 100.0, radius, reduce_noise: 0.0 }.halo(), blur, "Smart Sharpen at {radius}");
        }
    }

    #[test]
    fn a_huge_box_blur_radius_is_held_to_its_cap() {
        let mut s = Surface::new(PixelFormat::RGBA8);
        s.fill_rect(Rect::new(0, 0, 8, 8), &[0.2, 0.4, 0.6, 1.0]);
        s.fill_rect(Rect::new(0, 0, 4, 8), &[1.0, 0.0, 0.0, 1.0]);
        let canvas = Rect::new(0, 0, 8, 8);
        let p = FilterParams::BoxBlur { radius: 1.0e30 };
        let px = crate::apply_in(&s, &p, canvas, canvas, None, canvas).read_region(canvas);
        assert!(px.iter().all(|v| v.is_finite()));
    }

    #[test]
    fn box_gaussian_matches_exact_kernel() {
        // A hard vertical edge (premultiplied RGBA-ish, 2 channels) blurred with σ = 12.
        let src_rect = Rect::new(-60, -60, 180, 68);
        let mut img = Image::new(src_rect, 2);
        for y in src_rect.y0..src_rect.y1 {
            for x in src_rect.x0..src_rect.x1 {
                let i = ((y - src_rect.y0) as usize * src_rect.width() as usize + (x - src_rect.x0) as usize) * 2;
                img.data[i] = if x < 60 { 1.0 } else { 0.0 };
                img.data[i + 1] = 1.0;
            }
        }
        let out = Rect::new(0, 0, 120, 8);
        let k = gaussian_kernel(12.0);
        let exact = conv_sep(&img, out, &k, &k, true);
        let fast = box_passes(&img, out, true, &li_raster::blur::box_radii(12.0).map(|r| 2 * r + 1));
        let err = exact.iter().zip(&fast).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
        assert!(err < 0.02, "max error {err}");
        assert_eq!(li_raster::blur::box_radii(10.0).len(), 3);
    }

    #[test]
    fn box_passes_match_the_direct_box_kernel() {
        // Noisy RGBA with varying alpha, so premultiplication and every channel are exercised.
        for r in [5usize, 17, 60] {
            let (w, h, m) = (40, 24, r as i32 + 2);
            let src_rect = Rect::new(-m, -m, w + m, h + m);
            let mut img = Image::new(src_rect, 4);
            let mut s = 0x9e37_79b9u32;
            for v in img.data.iter_mut() {
                s ^= s << 13;
                s ^= s >> 17;
                s ^= s << 5;
                *v = (s % 256) as f32 / 255.0;
            }
            let out = Rect::new(0, 0, w, h);
            let k = vec![1.0 / (2 * r + 1) as f32; 2 * r + 1];
            let direct = conv_sep(&img, out, &k, &k, true);
            let ctx = Ctx { bounds: src_rect, mode: crate::ColorMode::Rgb, alpha: true };
            let fast = boxed(&img, out, &ctx, r as f32);
            let err = direct.iter().zip(&fast).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
            assert!(err < 1e-5, "radius {r}: max error {err}");
        }
    }

    /// The definition the running sums must match: each box applied in turn as a direct
    /// convolution (cost per pixel proportional to the radius) to `img`, which covers `out` grown
    /// by every box's reach (its own edge handling included).
    fn direct_boxes(img: &Image, out: Rect, boxes: &[usize], alpha: bool) -> Vec<f32> {
        let mut cur = img.clone();
        let mut left: i32 = boxes.iter().map(|w| (w / 2) as i32).sum();
        for &w in boxes {
            left -= (w / 2) as i32;
            let k = vec![1.0 / w as f32; w];
            let rect = out.inflate(left);
            cur = Image { rect, ch: img.ch, data: conv_sep(&cur, rect, &k, &k, alpha) };
        }
        cur.data
    }

    /// Noisy pixels over `r` (alpha varying, some fully transparent).
    fn noisy(fmt: PixelFormat, r: Rect, seed: u32) -> Surface {
        let mut s = Surface::new(fmt);
        let mut st = seed;
        let mut v = Vec::new();
        for _ in 0..r.width() * r.height() {
            for c in 0..fmt.channels() {
                st ^= st << 13;
                st ^= st >> 17;
                st ^= st << 5;
                let x = (st % 256) as f32 / 255.0;
                v.push(if fmt.alpha && c + 1 == fmt.channels() && st.is_multiple_of(5) { 0.0 } else { x });
            }
        }
        s.write_region(r, &v);
        s
    }

    #[test]
    fn layer_box_blurs_match_direct_convolution_at_any_radius() {
        // Gaussian and Box Blur at radii up to several times the layer (37 × 23), filtered as a
        // document layer (canvas edge repeated, as Photoshop does) and on their own (transparent
        // beyond), at every depth, with and without alpha, 1 to 5 channels.
        let canvas = Rect::new(0, 0, 37, 23);
        let formats = [
            PixelFormat::RGBA8,
            PixelFormat::RGBA16,
            PixelFormat::RGBA32F,
            PixelFormat::GRAY8,
            PixelFormat::CMYKA8,
            PixelFormat::new(ColorMode::Lab, SampleType::F32, false),
        ];
        let params = [
            FilterParams::GaussianBlur { radius: 4.5 },
            FilterParams::GaussianBlur { radius: 9.3 },
            FilterParams::GaussianBlur { radius: 40.0 },
            FilterParams::BoxBlur { radius: 5.0 },
            FilterParams::BoxBlur { radius: 70.0 },
        ];
        for (i, fmt) in formats.into_iter().enumerate() {
            let s = noisy(fmt, canvas, 0x9e37_79b9 + i as u32);
            // A level of the depth (colour and alpha are each rounded on write) plus float noise.
            let tol = match fmt.sample {
                SampleType::U8 => 1.0 / 255.0,
                SampleType::U16 => 1.0 / 65535.0,
                _ => 0.0,
            } + 2e-5;
            for p in &params {
                let boxes = box_widths(p).expect("a box-pass blur");
                let reach: i32 = boxes.iter().map(|w| (w / 2) as i32).sum();
                let area = crate::output_area(p, s.content_bounds(), canvas, None);
                for (got, img, out) in [
                    (crate::apply_in(&s, p, area, canvas, None, canvas), Image::read_clamped(&s, canvas.inflate(reach), canvas), canvas),
                    (crate::apply(&s, p, area, canvas, None), Image::read(&s, area.inflate(reach)), area),
                ] {
                    // Compared alpha-weighted: colour is meaningless where (nearly) transparent.
                    let (mut got, mut want) = (got.read_region(out), direct_boxes(&img, out, &boxes, fmt.alpha));
                    premultiply(&mut got, img.ch, fmt.alpha);
                    premultiply(&mut want, img.ch, fmt.alpha);
                    let err = got.iter().zip(&want).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
                    assert!(err <= tol, "{} on {fmt:?} over {out:?}: max error {err}", p.label());
                }
            }
        }
    }

    #[test]
    fn layer_box_blurs_mix_by_the_selection_and_stop_when_cancelled() {
        let canvas = Rect::new(0, 0, 37, 23);
        let s = noisy(PixelFormat::RGBA32F, canvas, 7);
        let p = FilterParams::GaussianBlur { radius: 12.0 };
        let full = crate::apply_in(&s, &p, canvas, canvas, None, canvas);
        let half = Surface::with_default(PixelFormat::new(ColorMode::Grayscale, SampleType::F32, false), &[0.5]);
        let mixed = crate::apply_in(&s, &p, canvas, canvas, Some(&half), canvas);
        for (x, y) in [(0, 0), (18, 11), (36, 22)] {
            let (o, f, m) = (s.pixel(x, y), full.pixel(x, y), mixed.pixel(x, y));
            for c in 0..4 {
                assert!((m[c] - (o[c] + f[c]) / 2.0).abs() < 1e-5, "({x},{y}) channel {c}");
            }
        }
        let cancel = || true;
        let ctl = Interrupt::cancel_only(&cancel);
        assert!(crate::apply_in_with(&s, &p, canvas, canvas, None, canvas, &ctl).is_none());
    }

    #[test]
    fn surface_blur_8bit_histogram_matches_the_direct_sum() {
        // 8-bit levels with some fully transparent pixels, which the sum skips.
        let src_rect = Rect::new(-14, -14, 40, 34);
        let mut img = Image::new(src_rect, 4);
        let mut s = 0x6c07_8965u32;
        for px in img.data.as_chunks_mut::<4>().0 {
            for v in px.iter_mut() {
                s ^= s << 13;
                s ^= s >> 17;
                s ^= s << 5;
                *v = (s % 256) as f32 / 255.0;
            }
            if s.is_multiple_of(7) {
                px[3] = 0.0;
            }
        }
        let ctx = Ctx { bounds: src_rect, mode: crate::ColorMode::Rgb, alpha: true };
        // The output reaches the source edge, where samples read as transparent.
        let out = Rect::new(-2, 0, 26, 20);
        for (r, threshold) in [(1, 2.0), (4, 15.0), (12, 60.0), (12, 255.0)] {
            let t = (threshold / 255.0) * 2.5;
            let reach = ((t * 255.0f32).ceil() as usize).min(255);
            let fast = surface_8bit(&img, out, &ctx, r, t, reach).expect("8-bit input");
            let direct = surface_direct(&img, out, &ctx, r, t);
            let err = direct.iter().zip(&fast).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
            assert!(err < 1e-5, "r {r} threshold {threshold}: max error {err}");
        }
        // Not 8-bit: the histogram declines and the direct sum is used.
        // (0, 0) is inside every window above.
        let i = (14 * src_rect.width() as usize + 14) * 4;
        img.data[i] = 0.5 / 255.0;
        assert!(surface_8bit(&img, out, &ctx, 4, 0.1, 26).is_none());
    }

    #[test]
    fn streamed_box_blur_stops_when_cancelled_and_reads_an_empty_source_as_transparent() {
        let rect = Rect::new(-3, -2, 7, 5);
        let cancel = || true;
        let ctl = Interrupt::cancel_only(&cancel);
        let read = |r: Rect, buf: &mut Vec<f32>| {
            buf.clear();
            buf.resize(r.width() as usize, 0.75);
        };
        assert!(box_blur(rect, &read, rect, 1, false, &[11], &ctl).is_none());
        let empty = box_blur(Rect::new(100, 100, 101, 101), &read, rect, 1, false, &[11], &Interrupt::NONE).unwrap();
        assert!(empty.iter().all(|(_, data)| data.iter().all(|v| *v == 0.0)));
        let full = box_blur(rect, &read, rect, 1, false, &[11], &Interrupt::NONE).unwrap();
        assert!(full.iter().all(|(_, data)| data.iter().all(|v| (*v - 0.75).abs() < 1e-6)));
    }
}
