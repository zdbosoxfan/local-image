//! High-quality separable resampling; shared kernels with tile-aware Surface adapters.
use li_raster::resample::Resample;
use photocraft_geom::{Rect, TILE_SIZE};
use photocraft_raster::Surface;
fn region(r: Rect) -> li_raster::Region {
    li_raster::Region::new(r.x0, r.y0, r.x1, r.y1)
}
fn rect(r: li_raster::Region) -> Rect {
    Rect::new(r.x0, r.y0, r.x1, r.y1)
}
struct Source<'a>(&'a Surface);
impl li_raster::resample::Source for Source<'_> {
    fn channels(&self) -> usize {
        self.0.channels()
    }
    fn alpha(&self) -> bool {
        self.0.format().alpha
    }
    fn default_pixel(&self) -> Vec<f32> {
        self.0.default_pixel()
    }
    fn content_bounds(&self) -> li_raster::Region {
        region(self.0.content_bounds())
    }
    fn tile_size(&self) -> i32 {
        TILE_SIZE
    }
    fn has_tiles_in(&self, r: li_raster::Region) -> bool {
        self.0.has_tiles_in(rect(r))
    }
    fn read_region_into(&self, r: li_raster::Region, out: &mut Vec<f32>) {
        self.0.read_region_into(rect(r), out);
    }
}
pub fn scaled_rect(r: Rect, sx: f64, sy: f64) -> Rect {
    rect(li_raster::resample::scaled_rect(region(r), sx, sy))
}
pub fn resize_surface(s: &Surface, sx: f64, sy: f64, filter: Resample) -> Surface {
    resize(s, sx, sy, filter, None)
}
pub fn resize_surface_in_canvas(s: &Surface, sx: f64, sy: f64, filter: Resample, canvas: Rect) -> Surface {
    let area = s.content_bounds().union(&canvas);
    resize(s, sx, sy, filter, (!area.is_empty()).then_some(area))
}
const READ_BUDGET: usize = 1 << 24;
fn resize(s: &Surface, sx: f64, sy: f64, filter: Resample, edge: Option<Rect>) -> Surface {
    resize_with_budget(s, sx, sy, filter, edge, READ_BUDGET)
}
fn resize_with_budget(s: &Surface, sx: f64, sy: f64, filter: Resample, edge: Option<Rect>, budget: usize) -> Surface {
    let mut out = Surface::with_default(s.format(), &s.default_pixel());
    if !sx.is_finite() || !sy.is_finite() || sx <= 0.0 || sy <= 0.0 {
        return out;
    }
    for (r, d) in li_raster::resample::resize_source(&Source(s), sx, sy, filter, edge.map(region), budget) {
        out.write_region(rect(r), &d);
    }
    let dst = scaled_rect(s.content_bounds(), sx, sy);
    if filter == Resample::PreserveDetails && (sx > 1.0 || sy > 1.0) && !dst.is_empty() {
        out = preserve_details_sharpen(out, s, sx, sy, edge, dst);
    }
    out.prune();
    out
}
/// Preserve Details' sharpening of `out`, the Lanczos resize of `src` by `(sx, sy)` onto `dst` (the
/// Image Size rule; Library export calls it too so both export dialogs give the same result).
/// `edge` is the source area that repeats outwards, if any. An enlargement gets an Unsharp Mask
/// that steepens its edges, with every sample held to the source pixels around it before and
/// after, so a hard edge gets no halo. When one axis shrinks, its samples average more pixels than
/// that, so the image only gets a light mask.
pub fn preserve_details_sharpen(mut out: Surface, src: &Surface, sx: f64, sy: f64, edge: Option<Rect>, dst: Rect) -> Surface {
    // local-image: at every depth and scale; upstream does this only for 8-bit images enlarged
    // exactly 2x and gives the rest the light mask.
    let enlarges = sx >= 1.0 && sy >= 1.0;
    if enlarges {
        dering(&mut out, src, sx, sy, edge, dst);
    }
    let amount = if enlarges { ENLARGEMENT_AMOUNT } else { 30.0 };
    let p = crate::FilterParams::UnsharpMask { amount, radius: 0.6 * sx.max(sy) as f32, threshold: 0.0 };
    let area = crate::output_area(&p, out.content_bounds(), dst, None);
    out = crate::apply(&out, &p, area, dst, None);
    if enlarges {
        dering(&mut out, src, sx, sy, edge, dst);
    }
    out
}
/// The Unsharp Mask amount (%) that gives Photoshop's edge when it enlarges a hard edge 2x with
/// Preserve Details.
const ENLARGEMENT_AMOUNT: f32 = 127.0;
/// Output rows [`dering`] computes together, and how many such bands it holds before writing them.
const DERING_BAND: i32 = 64;
const DERING_BANDS_HELD: usize = 16;
/// Holds each sample of `out` in `dst` (an enlargement of `src` by `(sx, sy)`) within the range of
/// the two by two source pixels around its source position, channel by channel. Transparent source
/// pixels only count for alpha. Beyond `edge` the source repeats it; without one, what lies beyond
/// the content is the default pixel.
fn dering(out: &mut Surface, src: &Surface, sx: f64, sy: f64, edge: Option<Rect>, dst: Rect) {
    let area = edge.unwrap_or_else(|| src.content_bounds().inflate(1));
    if area.is_empty() {
        return;
    }
    let (n, alpha) = (src.channels(), src.format().alpha);
    let around = |o: i32, scale: f64, lo: i32, hi: i32| {
        let i = ((f64::from(o) + 0.5) / scale - 0.5).floor() as i32;
        [i, i.saturating_add(1)].map(|i| i.clamp(lo, hi - 1))
    };
    let xs: Vec<[i32; 2]> = (dst.x0..dst.x1).map(|x| around(x, sx, area.x0, area.x1)).collect();
    let band = |out: &Surface, r: Rect| -> Vec<f32> {
        let ys: Vec<[i32; 2]> = (r.y0..r.y1).map(|y| around(y, sy, area.y0, area.y1)).collect();
        let (Some([x0, _]), Some([_, x1]), Some([y0, _]), Some([_, y1])) = (xs.first(), xs.last(), ys.first(), ys.last()) else { return Vec::new() };
        let read = Rect::new(*x0, *y0, x1 + 1, y1 + 1);
        let source = src.read_region(read);
        let at = |x: i32, y: i32| {
            let i = ((y - read.y0) as usize * read.width() as usize + (x - read.x0) as usize) * n;
            &source[i..i + n]
        };
        let mut data = out.read_region(r);
        for (row, &[ya, yb]) in data.chunks_exact_mut(xs.len() * n).zip(&ys) {
            for (px, &[xa, xb]) in row.chunks_exact_mut(n).zip(&xs) {
                let near = [at(xa, ya), at(xb, ya), at(xa, yb), at(xb, yb)];
                for (c, v) in px.iter_mut().enumerate() {
                    let counts = |p: &&&[f32]| !alpha || c == n - 1 || p[n - 1] > 0.0;
                    let (lo, hi) = near.iter().filter(counts).fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), p| (lo.min(p[c]), hi.max(p[c])));
                    if lo <= hi {
                        *v = v.clamp(lo, hi);
                    }
                }
            }
        }
        data
    };
    let bands: Vec<Rect> =
        (dst.y0..dst.y1).step_by(DERING_BAND as usize).map(|y| Rect::new(dst.x0, y, dst.x1, y.saturating_add(DERING_BAND).min(dst.y1))).collect();
    for group in bands.chunks(DERING_BANDS_HELD) {
        let done = li_raster::par_map(group.len(), |i| band(out, group[i]));
        for (r, data) in group.iter().zip(done) {
            out.write_region(*r, &data);
        }
    }
}
/// Moves a surface by whole pixels (default pixel kept).
pub fn translate_surface(s: &Surface, dx: i32, dy: i32) -> Surface {
    s.translated(dx, dy)
}

/// Keeps only the pixels inside `keep` (others become the default pixel). Tiles entirely inside
/// `keep` are shared with `s`.
pub fn crop_surface(s: &Surface, keep: Rect) -> Surface {
    let mut out = Surface::with_default(s.format(), &s.default_pixel());
    // Limited to the content, so a surface whose pixels are all cut away ends with no tiles.
    let r = s.content_bounds().intersect(&keep);
    for (coord, tile) in s.tiles() {
        let part = coord.rect().intersect(&r);
        if part.is_empty() {
            continue;
        }
        if keep.contains_rect(&coord.rect()) {
            out.put_tiles([(*coord, tile.clone())]);
        } else {
            out.write_interleaved(part, &s.to_interleaved(part));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use photocraft_color::{ColorMode, PixelFormat, SampleType};
    use photocraft_geom::TileCoord;
    use std::sync::Arc;

    fn ramp(sample: SampleType) -> Surface {
        let mut s = Surface::new(PixelFormat::new(ColorMode::Rgb, sample, true));
        let r = Rect::new(0, 0, 64, 32);
        let v: Vec<f32> = (0..32).flat_map(|_| (0..64).flat_map(|x| [x as f32 / 63.0, 0.5, 1.0 - x as f32 / 63.0, 1.0])).collect();
        s.write_region(r, &v);
        s
    }

    #[test]
    fn identity_scale_is_lossless() {
        for f in [Resample::Nearest, Resample::Bilinear, Resample::Bicubic, Resample::Lanczos] {
            let s = ramp(SampleType::U16);
            let o = resize_surface(&s, 1.0, 1.0, f);
            let r = Rect::new(0, 0, 64, 32);
            let (a, b) = (s.read_region(r), o.read_region(r));
            let d = a.iter().zip(&b).map(|(x, y)| (x - y).abs()).fold(0.0f32, f32::max);
            assert!(d < 1e-4, "{f:?} {d}");
        }
    }

    #[test]
    fn half_and_double_sizes() {
        for f in [Resample::Nearest, Resample::Bilinear, Resample::Bicubic, Resample::Lanczos, Resample::PreserveDetails] {
            let s = ramp(SampleType::F32);
            let half = resize_surface(&s, 0.5, 0.5, f);
            assert_eq!(half.content_bounds(), Rect::new(0, 0, 32, 16), "{f:?}");
            let p = half.pixel(16, 8);
            assert!((p[1] - 0.5).abs() < 0.02 && (p[3] - 1.0).abs() < 1e-3, "{f:?} {p:?}");
            let dbl = resize_surface(&s, 2.0, 2.0, f);
            assert_eq!(dbl.content_bounds(), Rect::new(0, 0, 128, 64), "{f:?}");
            // Mid-gray channel and the ramp's monotonicity are preserved.
            let row: Vec<f32> = (8..120).map(|x| dbl.pixel(x, 30)[0]).collect();
            assert!(row.windows(2).all(|w| w[1] >= w[0] - 0.02), "{f:?}");
        }
    }

    #[test]
    fn downscale_averages_checkerboard() {
        let mut s = Surface::new(PixelFormat::RGBA8);
        for y in 0..64 {
            for x in 0..64 {
                let v = ((x + y) % 2) as f32;
                s.write_pixel(x, y, &[v, v, v, 1.0]);
            }
        }
        let o = resize_surface(&s, 0.25, 0.25, Resample::Bicubic);
        let p = o.pixel(8, 8);
        assert!((p[0] - 0.5).abs() < 0.05, "{p:?}");
    }

    #[test]
    fn transparent_edges_do_not_darken() {
        let mut s = Surface::new(PixelFormat::RGBA32F);
        s.fill_rect(Rect::new(10, 10, 20, 20), &[1.0, 0.0, 0.0, 1.0]);
        let o = resize_surface(&s, 1.7, 1.7, Resample::Lanczos);
        let edge = o.pixel(17, 25);
        assert!(edge[3] > 0.0 && (edge[0] - 1.0).abs() < 0.05 && edge[1].abs() < 0.05, "{edge:?}");
    }

    /// Image Size of a layer that fills the canvas: its edges stay opaque and keep their colour,
    /// up or down, at every depth; a layer away from the edges keeps its soft border.
    #[test]
    fn canvas_edges_repeat_instead_of_fading() {
        let canvas = Rect::new(0, 0, 30, 20);
        let colour = [0.2, 0.6, 1.0, 1.0];
        let filters = [Resample::Nearest, Resample::Bilinear, Resample::Bicubic, Resample::Lanczos, Resample::PreserveDetails];
        for sample in [SampleType::U8, SampleType::U16, SampleType::F32] {
            let fmt = PixelFormat::new(ColorMode::Rgb, sample, true);
            let mut s = Surface::new(fmt);
            s.fill_rect(canvas, &colour);
            for f in filters {
                for k in [2.0, 1.37, 0.5] {
                    let o = resize_surface_in_canvas(&s, k, k, f, canvas);
                    let dst = scaled_rect(canvas, k, k);
                    assert_eq!(o.content_bounds(), dst, "{sample:?} {f:?} {k}");
                    for (x, y) in [(0, 0), (dst.x1 - 1, 0), (0, dst.y1 - 1), (dst.x1 - 1, dst.y1 - 1), (dst.x1 / 2, 0), (0, dst.y1 / 2)] {
                        let p = o.pixel(x, y);
                        let off = p.iter().zip(colour).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
                        assert!(off < 0.01, "{sample:?} {f:?} {k} ({x},{y}): {p:?}");
                    }
                }
            }
            // Inside the canvas the default pixel is still what lies around a layer.
            let mut inner = Surface::new(fmt);
            inner.fill_rect(Rect::new(10, 5, 20, 15), &[1.0, 0.0, 0.0, 1.0]);
            let r = Rect::new(0, 0, 60, 40);
            let a = resize_surface_in_canvas(&inner, 1.7, 1.7, Resample::Lanczos, canvas);
            assert_eq!(a.read_region(r), resize_surface(&inner, 1.7, 1.7, Resample::Lanczos).read_region(r), "{sample:?}");
        }
    }

    const CANVAS: Rect = Rect::new(0, 0, 400, 300);

    /// White, with a red square at (0,0), a blue one at (300,200) and a green one at (175,125).
    fn hard_edges(sample: SampleType, alpha: bool) -> Surface {
        let mut s = Surface::new(PixelFormat::new(ColorMode::Rgb, sample, alpha));
        for (r, rgb) in [
            (CANVAS, [1.0, 1.0, 1.0]),
            (Rect::new(0, 0, 100, 100), [1.0, 0.0, 0.0]),
            (Rect::new(300, 200, 400, 300), [0.0, 0.0, 1.0]),
            (Rect::new(175, 125, 225, 175), [0.0, 1.0, 0.0]),
        ] {
            let px = [rgb[0], rgb[1], rgb[2], 1.0];
            s.fill_rect(r, &px[..if alpha { 4 } else { 3 }]);
        }
        s
    }

    /// Photoshop enlarges the red/white edge 2x to these green levels with Preserve Details: no
    /// overshoot on either side, a steep edge. Measured at 8 bits; it holds at every depth.
    #[test]
    fn preserve_details_enlarges_a_hard_edge_without_ringing() {
        let photoshop = [0.0, 0.0, 0.0, 8.0, 247.0, 255.0, 255.0, 255.0, 255.0];
        for sample in [SampleType::U8, SampleType::U16, SampleType::F32] {
            for alpha in [false, true] {
                let o = resize_surface_in_canvas(&hard_edges(sample, alpha), 2.0, 2.0, Resample::PreserveDetails, CANVAS);
                let row: Vec<f32> = (196..205).map(|x| o.pixel(x, 20)[1] * 255.0).collect();
                assert!(row.iter().zip(photoshop).all(|(a, e)| (a - e).abs() <= 2.0), "{sample:?} alpha={alpha}: {row:?}");
            }
        }
    }

    /// At any scale and depth an enlargement stays within the source's levels, and flat areas stay
    /// flat.
    #[test]
    fn preserve_details_enlargements_never_overshoot() {
        for sample in [SampleType::U8, SampleType::U16, SampleType::F32] {
            let s = hard_edges(sample, true);
            for k in [1.37, 2.0, 3.0] {
                let o = resize_surface_in_canvas(&s, k, k, Resample::PreserveDetails, CANVAS);
                let dst = scaled_rect(CANVAS, k, k);
                assert_eq!(o.content_bounds(), dst, "{sample:?} {k}");
                for v in o.read_region(dst) {
                    assert!((0.0..=1.0).contains(&v), "{sample:?} {k}: {v}");
                }
                let inside_red = (50.0 * k) as i32;
                assert_eq!(o.pixel(inside_red, inside_red), vec![1.0, 0.0, 0.0, 1.0], "{sample:?} {k}");
            }
        }
    }

    /// A layer on transparency keeps its colour and its partly transparent fringe: the pixels
    /// around it don't pull its colour, and the same square in a transparent canvas matches.
    #[test]
    fn preserve_details_keeps_a_layers_transparent_fringe() {
        for sample in [SampleType::U8, SampleType::U16, SampleType::F32] {
            let mut s = Surface::new(PixelFormat::new(ColorMode::Rgb, sample, true));
            s.fill_rect(Rect::new(10, 10, 30, 30), &[0.2, 0.6, 1.0, 1.0]);
            let o = resize_surface(&s, 2.0, 2.0, Resample::PreserveDetails);
            let edge = o.pixel(20, 40);
            assert!(edge[3] > 0.0 && edge[3] < 1.0, "{sample:?} {edge:?}");
            assert!(edge.iter().zip([0.2, 0.6, 1.0]).all(|(a, b)| (a - b).abs() < 0.01), "{sample:?} {edge:?}");
            let framed = resize_surface_in_canvas(&s, 2.0, 2.0, Resample::PreserveDetails, CANVAS);
            let r = o.content_bounds().union(&framed.content_bounds());
            assert_eq!(o.read_region(r), framed.read_region(r), "{sample:?}");
        }
    }

    /// Two tiles in opposite corners of a 100000 px square: the content bounds are huge but
    /// almost nothing is stored. Shrinking it to one pixel must neither allocate a window
    /// proportional to the scale (#713) nor read the empty middle.
    #[test]
    fn tiny_target_of_a_huge_sparse_source() {
        let mut s = Surface::new(PixelFormat::RGBA32F);
        s.fill_rect(Rect::new(0, 0, 256, 256), &[1.0, 1.0, 1.0, 1.0]);
        s.fill_rect(Rect::new(99_840, 99_840, 100_096, 100_096), &[1.0, 1.0, 1.0, 1.0]);
        let k = 1.0 / 100_096.0;
        let o = resize_surface(&s, k, k, Resample::Bicubic);
        assert_eq!(o.content_bounds(), Rect::new(0, 0, 1, 1));
        let p = o.pixel(0, 0);
        // Two 256² tiles out of 100096²: nearly transparent, and white where it isn't.
        assert!(p[3] >= 0.0 && p[3] < 1e-3 && p.iter().all(|v| v.is_finite()), "{p:?}");
        // Squashed to one row but kept wide: the whole height feeds one band of output rows,
        // which must not hold a full-height intermediate.
        let o = resize_surface(&s, 1000.0 / 100_096.0, k, Resample::Bicubic);
        let b = o.content_bounds();
        assert!(b.height() == 1 && (1000..=1001).contains(&b.width()), "{b:?}");
        assert!(o.pixel(0, 0)[3] > 0.0 && o.pixel(500, 0)[3] == 0.0, "{:?} {:?}", o.pixel(0, 0), o.pixel(500, 0));
    }

    /// Tile rows with nothing stored are not read; they count as rows of the default pixel,
    /// exactly as reading them would (and within rounding for a non-zero default).
    #[test]
    fn skipped_empty_rows_match_reading_them() {
        for (fmt, def, tol) in [(PixelFormat::RGBA32F, vec![0.0, 0.0, 0.0, 0.0], 0.0), (PixelFormat::GRAY8, vec![1.0], 1e-6)] {
            let mut sparse = Surface::with_default(fmt, &def);
            sparse.fill_rect(Rect::new(0, 0, 300, 40), &vec![0.5; def.len()]);
            sparse.fill_rect(Rect::new(100, 1500, 400, 1540), &vec![0.25; def.len()]);
            // The same pixels with the empty rows stored as tiles of the default pixel.
            let mut dense = sparse.clone();
            dense.fill_rect(Rect::new(0, 40, 400, 1500), &def);
            assert!(dense.tile_count() > sparse.tile_count());
            for f in [Resample::Bilinear, Resample::Bicubic, Resample::Lanczos] {
                for (kx, ky) in [(0.013, 0.013), (0.37, 0.37), (1.0, 0.01)] {
                    let (a, b) = (resize_surface(&sparse, kx, ky, f), resize_surface(&dense, kx, ky, f));
                    let r = a.content_bounds().union(&b.content_bounds());
                    let d = a.read_region(r).iter().zip(b.read_region(r)).map(|(x, y)| (x - y).abs()).fold(0.0f32, f32::max);
                    assert!(d <= tol, "{fmt:?} {f:?} {kx} {ky}: {d}");
                }
            }
        }
    }

    /// Reading the source in row chunks gives exactly what one read of the whole window gives.
    #[test]
    fn chunked_reads_match_a_single_read() {
        let mut s = ramp(SampleType::F32);
        s.fill_rect(Rect::new(600, 700, 640, 720), &[0.3, 0.9, 0.1, 0.5]);
        let mut mask = Surface::with_default(PixelFormat::GRAY8, &[1.0]);
        mask.fill_rect(Rect::new(0, 0, 40, 30), &[0.0]);
        mask.fill_rect(Rect::new(500, 900, 530, 940), &[0.25]);
        for src in [&s, &mask] {
            for f in [Resample::Nearest, Resample::Bilinear, Resample::Bicubic, Resample::Lanczos] {
                for k in [0.013, 0.37, 1.6] {
                    let whole = resize_with_budget(src, k, k, f, None, usize::MAX);
                    let chunked = resize_with_budget(src, k, k, f, None, 1);
                    let r = whole.content_bounds().union(&chunked.content_bounds());
                    assert_eq!(whole.read_region(r), chunked.read_region(r), "{f:?} {k}");
                }
            }
        }
    }

    #[test]
    fn masks_keep_default_pixel() {
        let fmt = PixelFormat::GRAY8;
        let mut m = Surface::with_default(fmt, &[1.0]);
        m.fill_rect(Rect::new(0, 0, 10, 10), &[0.0]);
        let o = resize_surface(&m, 2.0, 2.0, Resample::Bilinear);
        assert_eq!(o.default_pixel(), vec![1.0]);
        assert!(o.pixel(5, 5)[0] < 0.01);
    }

    #[test]
    fn translate_and_crop() {
        let s = ramp(SampleType::U8);
        let t = translate_surface(&s, 5, -3);
        assert_eq!(t.pixel(15, 7), s.pixel(10, 10));
        let c = crop_surface(&s, Rect::new(0, 0, 10, 10));
        assert_eq!(c.content_bounds(), Rect::new(0, 0, 10, 10));

        // Across several tiles: every pixel inside stays, nothing outside does, whole tiles are shared.
        let area = Rect::new(-20, 10, 560, 540);
        let v: Vec<f32> = (0..area.width() * area.height()).flat_map(|i| [(i % 251) as f32 / 250.0, (i % 7) as f32 / 6.0, 0.25, 1.0]).collect();
        let mut wide = Surface::new(PixelFormat::RGBA8);
        wide.write_region(area, &v);
        let keep = Rect::new(-5, 20, 530, 512);
        let c = crop_surface(&wide, keep);
        assert_eq!(c.read_region(keep), wide.read_region(keep));
        assert_eq!(c.content_bounds(), keep);
        for whole in [TileCoord::new(0, 1), TileCoord::new(1, 1)] {
            assert!(Arc::ptr_eq(c.tile(whole).unwrap(), wide.tile(whole).unwrap()), "{whole:?} was copied");
        }

        // A tile that reaches into the crop while its pixels lie outside leaves nothing behind.
        let mut outside = Surface::new(PixelFormat::RGBA8);
        outside.fill_rect(Rect::new(200, 200, 210, 210), &[1.0; 4]);
        assert_eq!(crop_surface(&outside, Rect::new(0, 0, 100, 100)).tile_count(), 0);
    }
}

#[cfg(test)]
mod golden {
    use super::*;
    #[test]
    fn resample_adapter_byte_goldens() {
        for (f, expected) in [
            Resample::Nearest,
            Resample::Bilinear,
            Resample::Bicubic,
            Resample::Lanczos,
            Resample::PreserveDetails,
            Resample::BicubicSmoother,
            Resample::BicubicSharper,
        ]
        .into_iter()
        .zip([
            563068684180865877,
            5414249057966356400,
            5388069458813282607,
            11391420477039446530,
            16432942863708755085,
            9794917783319206443,
            10994775549111290735,
        ]) {
            let mut s = Surface::new(photocraft_color::PixelFormat::RGBA8);
            let r = Rect::new(-2, -1, 7, 6);
            let d: Vec<_> = (0..63)
                .flat_map(|i| [(i * 17 % 255) as f32 / 255.0, (i * 31 % 255) as f32 / 255.0, (i * 7 % 255) as f32 / 255.0, (i * 11 % 255) as f32 / 255.0])
                .collect();
            s.write_region(r, &d);
            let o = resize_surface_in_canvas(&s, 0.73, 1.37, f, r);
            let data = o.read_region(scaled_rect(r, 0.73, 1.37));
            let hash = data.iter().flat_map(|v| v.to_bits().to_le_bytes()).fold(14695981039346656037u64, |h, b| (h ^ u64::from(b)).wrapping_mul(1099511628211));
            assert_eq!(hash, expected, "{f:?}");
        }
    }
}
