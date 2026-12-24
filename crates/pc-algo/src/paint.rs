//! Paint helpers: bucket fill and the gradient tool.

use photocraft_color::blend::{self, BlendMode};
use photocraft_geom::Rect;
use photocraft_raster::{Surface, from_rgba_into};
use serde::{Deserialize, Serialize};

/// Gradient tool shape.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum GradientShape {
    #[default]
    Linear,
    Radial,
    Angle,
    Reflected,
    Diamond,
}

/// Gradient tool parameter `t` for a drag from `from` to `to`.
pub fn tool_gradient_t(shape: GradientShape, from: (f32, f32), to: (f32, f32), x: f32, y: f32) -> f32 {
    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
    let len = (dx * dx + dy * dy).sqrt().max(1e-6);
    let (ux, uy) = (dx / len, dy / len);
    let (px, py) = (x - from.0, y - from.1);
    let along = px * ux + py * uy;
    let across = -px * uy + py * ux;
    let t = match shape {
        GradientShape::Linear => along / len,
        GradientShape::Radial => (px * px + py * py).sqrt() / len,
        GradientShape::Reflected => along.abs() / len,
        GradientShape::Diamond => (along.abs() + across.abs()) / len,
        GradientShape::Angle => (across.atan2(along) / std::f32::consts::TAU).rem_euclid(1.0),
    };
    t.clamp(0.0, 1.0)
}

/// Samples RGBA stops (sorted by position) at `t`.
pub fn sample_stops(stops: &[(f32, [f32; 4])], t: f32) -> [f32; 4] {
    match stops {
        [] => [0.0; 4],
        [s] => s.1,
        _ => {
            if t <= stops[0].0 {
                return stops[0].1;
            }
            for w in stops.windows(2) {
                if t <= w[1].0 {
                    let k = if w[1].0 > w[0].0 { (t - w[0].0) / (w[1].0 - w[0].0) } else { 0.0 };
                    return std::array::from_fn(|i| w[0].1[i] + (w[1].1[i] - w[0].1[i]) * k);
                }
            }
            stops[stops.len() - 1].1
        }
    }
}

/// Composites `color(i)` over `area` of the surface with per-pixel coverage. Where the coverage is
/// zero, `rim(x, y)` (when given) is the strength of a bucket's transparent-seed fringe there: the
/// pixel takes the fill at coverage `rim × (1 − α)`, its own transparency (see
/// [`bucket_fill_src`]). Lock Transparent Pixels ignores it.
fn composite_area(
    s: &mut Surface,
    area: Rect,
    blend_mode: BlendMode,
    coverage: impl Fn(i32, i32) -> f32 + Sync,
    color: impl Fn(i32, i32) -> [f32; 4] + Sync,
    lock_transparency: bool,
    rim: Option<&(dyn Fn(i32, i32) -> f32 + Sync)>,
) {
    // Composite tile by tile (in parallel on native); tiles with zero coverage are left untouched,
    // so their copy-on-write storage (and GPU residency) survives.
    let fmt = s.format();
    let n = fmt.channels();
    let tiles: Vec<Rect> = area.tiles().map(|tc| tc.rect().intersect(&area)).filter(|r| !r.is_empty()).collect();
    let src: &Surface = s;
    let work = |r: &Rect| -> Option<(Rect, Vec<f32>)> {
        let w = r.width() as usize;
        let mut any = false;
        let mut region: Vec<f32> = Vec::new();
        let mut enc = [0.0f32; 8];
        for y in r.y0..r.y1 {
            for x in r.x0..r.x1 {
                let mut k = coverage(x, y);
                let on_rim = match rim {
                    Some(rim) if k <= 0.0 && !lock_transparency => rim(x, y),
                    _ => 0.0,
                };
                if k <= 0.0 && on_rim <= 0.0 {
                    continue;
                }
                if !any {
                    region = src.read_region(*r);
                    any = true;
                }
                let i = ((y - r.y0) as usize * w + (x - r.x0) as usize) * n;
                let px = &mut region[i..i + n];
                let d = photocraft_raster::to_rgba(&fmt, px);
                if k <= 0.0 {
                    // A rim pixel: only its transparency takes the fill, so opaque art stays as it is.
                    k = on_rim * (1.0 - d[3].clamp(0.0, 1.0));
                    if k.is_nan() || k <= 0.0 {
                        continue;
                    }
                }
                let mut o = blend::composite(blend_mode, d, color(x, y), k);
                if lock_transparency {
                    o[3] = d[3];
                }
                from_rgba_into(&fmt, o, &mut enc);
                px.copy_from_slice(&enc[..n]);
            }
        }
        any.then_some((*r, region))
    };
    #[cfg(not(target_arch = "wasm32"))]
    let done: Vec<(Rect, Vec<f32>)> = {
        use rayon::prelude::*;
        tiles.par_iter().filter_map(work).collect()
    };
    #[cfg(target_arch = "wasm32")]
    let done: Vec<(Rect, Vec<f32>)> = tiles.iter().filter_map(work).collect();
    for (r, region) in done {
        s.write_region(r, &region);
    }
}

/// Gradient tool over `area` (the selection bounds or canvas).
#[allow(clippy::too_many_arguments)]
pub fn paint_gradient(
    s: &mut Surface,
    area: Rect,
    from: (f32, f32),
    to: (f32, f32),
    shape: GradientShape,
    stops: &[(f32, [f32; 4])],
    reverse: bool,
    opacity: f32,
    blend_mode: BlendMode,
    dither: bool,
    selection: Option<&Surface>,
) {
    // 16-bit documents get no dither noise: the reference's dither on and off give the same
    // smooth ramp there (#17544). 8 and 32 bit keep the one 8-bit step of noise.
    let dither = dither && s.format().sample != photocraft_color::SampleType::U16;
    composite_area(
        s,
        area,
        blend_mode,
        |x, y| opacity * selection.map_or(1.0, |m| m.sample_channel(x, y, 0)),
        |x, y| {
            let t = tool_gradient_t(shape, from, to, x as f32 + 0.5, y as f32 + 0.5);
            let mut c = sample_stops(stops, if reverse { 1.0 - t } else { t });
            if dither {
                // One quantisation step of monochromatic noise breaks 8-bit banding without speckle.
                let n = (photocraft_color::dither_noise(x, y) - 0.5) / 255.0;
                for ch in c.iter_mut().take(3) {
                    *ch = (*ch + n).clamp(0.0, 1.0);
                }
            }
            c
        },
        false,
        None,
    );
}

/// Paint bucket: fills the region similar to the seed pixel (on the layer's
/// own pixels) within `area`, respecting the selection.
#[allow(clippy::too_many_arguments)]
pub fn bucket_fill(
    s: &mut Surface,
    area: Rect,
    seed: (i32, i32),
    tolerance: f32,
    contiguous: bool,
    anti_alias: bool,
    color: [f32; 4],
    opacity: f32,
    selection: Option<&Surface>,
) -> bool {
    let img = crate::selection::rgba8_image(s, area);
    bucket_fill_src(s, img, area, seed, tolerance, contiguous, anti_alias, opacity, selection, |_, _| color)
}

/// Like [`bucket_fill`] but the fill colour comes from `src(x, y)` — e.g. a pattern sampled at the
/// canvas position — so the Paint Bucket can fill with a pattern as well as a solid colour, and the
/// colours are compared in `img`, the 8-bit RGBA of `area` (row-major).
#[allow(clippy::too_many_arguments)]
pub fn bucket_fill_src(
    s: &mut Surface,
    img: Vec<[u8; 4]>,
    area: Rect,
    seed: (i32, i32),
    tolerance: f32,
    contiguous: bool,
    anti_alias: bool,
    opacity: f32,
    selection: Option<&Surface>,
    src: impl Fn(i32, i32) -> [f32; 4] + Sync,
) -> bool {
    if !area.contains(seed.0, seed.1) {
        return false;
    }
    let Some(region) = crate::selection::wand_region(&img, area, seed, tolerance, contiguous, anti_alias) else { return false };
    // Clicked on transparency with Anti-alias on: the wand's fringe gives the partly transparent
    // pixels around the flood no coverage (their alpha is measured against the seed's 0), but the
    // reference application fills each pixel 8-adjacent to the flood at coverage `1 − α`, so the
    // soft rim a cleared selection leaves rises partly (α 187 → 205, 56 → 211, 3 → 252) and a
    // black edge pixel of alpha 40 filled green becomes (0, 248, 0, 221). Pixels further out stay
    // as they are; with Anti-alias off nothing outside the flood changes.
    let empty_seed = anti_alias && img[(seed.1 - area.y0) as usize * area.width() as usize + (seed.0 - area.x0) as usize][3] == 0;
    drop(img);
    // Composite only over the filled region's box (with Anti-alias on it already holds the
    // one-pixel ring around the flood).
    let b = region.bbox;
    let strength = |x: i32, y: i32| opacity * selection.map_or(1.0, |m| m.sample_channel(x, y, 0));
    // The ring is empty when the region covers every pixel, so it is not built then: on a large
    // canvas it is a bool per pixel plus a full scan of the mask.
    let ring = if empty_seed && region.mask.contains(&0) { rim_ring(&region) } else { Vec::new() };
    let on_ring = |x: i32, y: i32| {
        let at = usize::try_from(y - b.y0).ok().zip(usize::try_from(x - b.x0).ok()).filter(|_| b.contains(x, y));
        let hit = at.and_then(|(yy, xx)| yy.checked_mul(b.width() as usize)?.checked_add(xx)).and_then(|i| ring.get(i));
        if hit == Some(&true) { strength(x, y) } else { 0.0 }
    };
    let rim: Option<&(dyn Fn(i32, i32) -> f32 + Sync)> = if ring.is_empty() { None } else { Some(&on_ring) };
    composite_area(s, b, BlendMode::Normal, |x, y| region.at(x, y) * strength(x, y), src, false, rim);
    true
}

/// Over `region.bbox` (row-major): the pixels the region leaves uncovered that touch one of its
/// fully covered pixels, diagonals included.
fn rim_ring(region: &crate::selection::Region) -> Vec<bool> {
    let (w, h) = (region.bbox.width() as usize, region.bbox.height() as usize);
    let full = |x: usize, y: usize| y.checked_mul(w).and_then(|r| r.checked_add(x)).and_then(|i| region.mask.get(i)) == Some(&255);
    let n = w.saturating_mul(h).min(region.mask.len());
    (0..n)
        .map(|i| {
            let (x, y) = (i % w, i / w);
            region.mask.get(i) == Some(&0)
                && (y.saturating_sub(1)..=(y + 1).min(h - 1)).any(|ny| (x.saturating_sub(1)..=(x + 1).min(w - 1)).any(|nx| (nx, ny) != (x, y) && full(nx, ny)))
        })
        .collect()
}

#[cfg(test)]
#[path = "gradient_dither_16bit_tests.rs"]
mod gradient_dither_16bit_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use photocraft_color::PixelFormat;

    #[test]
    fn gradient_t_shapes() {
        let (f, t) = ((0.0, 0.0), (10.0, 0.0));
        assert_eq!(tool_gradient_t(GradientShape::Linear, f, t, 5.0, 3.0), 0.5);
        assert_eq!(tool_gradient_t(GradientShape::Linear, f, t, -5.0, 0.0), 0.0);
        assert_eq!(tool_gradient_t(GradientShape::Radial, f, t, 0.0, 5.0), 0.5);
        assert_eq!(tool_gradient_t(GradientShape::Reflected, f, t, -5.0, 0.0), 0.5);
        assert_eq!(tool_gradient_t(GradientShape::Diamond, f, t, 2.5, 2.5), 0.5);
        assert!((tool_gradient_t(GradientShape::Angle, f, t, 0.0, 5.0) - 0.25).abs() < 1e-5);
    }

    #[test]
    fn gradient_paints_ramp_within_selection() {
        let mut s = Surface::new(PixelFormat::RGBA8);
        let a = Rect::new(0, 0, 11, 2);
        let mut sel = Surface::new(PixelFormat::GRAY8);
        sel.fill_rect(Rect::new(0, 0, 11, 1), &[1.0]);
        paint_gradient(
            &mut s,
            a,
            (0.5, 0.0),
            (10.5, 0.0),
            GradientShape::Linear,
            &[(0.0, [0.0, 0.0, 0.0, 1.0]), (1.0, [1.0, 1.0, 1.0, 1.0])],
            false,
            1.0,
            BlendMode::Normal,
            false,
            Some(&sel),
        );
        assert!(s.pixel(0, 0)[0] < 0.01 && s.pixel(10, 0)[0] > 0.99);
        assert!((s.pixel(5, 0)[0] - 0.5).abs() < 0.01);
        assert_eq!(s.pixel(5, 1)[3], 0.0, "outside the selection");
    }

    #[test]
    fn bucket_fills_contiguous_region() {
        let mut s = Surface::new(PixelFormat::RGBA8);
        let a = Rect::new(0, 0, 10, 10);
        s.fill_rect(a, &[1.0, 1.0, 1.0, 1.0]);
        s.fill_rect(Rect::new(5, 0, 6, 10), &[0.0, 0.0, 0.0, 1.0]);
        assert!(bucket_fill(&mut s, a, (1, 1), 10.0, true, false, [1.0, 0.0, 0.0, 1.0], 1.0, None));
        assert_eq!(s.pixel(2, 2), vec![1.0, 0.0, 0.0, 1.0]);
        assert_eq!(s.pixel(8, 2), vec![1.0, 1.0, 1.0, 1.0]);
        assert!(!bucket_fill(&mut s, a, (50, 1), 10.0, true, false, [1.0, 0.0, 0.0, 1.0], 1.0, None));
    }

    /// An anti-aliased fill clicked on transparency fills its edge pixels at the fill's opacity
    /// (no semi-transparent ring), and opaque pixels beside it take only the anti-aliased
    /// coverage. From an opaque seed a semi-transparent neighbour keeps its transparency.
    #[test]
    fn bucket_on_transparency_fills_its_edge_pixels_in_full() {
        let a = Rect::new(0, 0, 8, 1);
        let white = [1.0, 1.0, 1.0, 1.0];
        for fmt in [PixelFormat::RGBA8, PixelFormat::RGBA16, PixelFormat::RGBA32F] {
            for opacity in [1.0, 0.5] {
                let mut s = Surface::new(fmt);
                s.fill_rect(Rect::new(4, 0, 8, 1), &[1.0, 0.0, 0.0, 1.0]);
                assert!(bucket_fill(&mut s, a, (1, 0), 0.0, true, true, white, opacity, None));
                for x in 0..4 {
                    let p = s.rgba(x, 0);
                    assert!(p[..3].iter().all(|c| (c - 1.0).abs() < 1e-3) && (p[3] - opacity).abs() < 3e-3, "{fmt:?} {opacity} at {x}: {p:?}");
                }
                // The wand gives the red edge pixel no fringe (its colour is past the fringe's fade
                // and the transparent seed has no opacity), so it stays as it was.
                assert_eq!(s.rgba(4, 0), [1.0, 0.0, 0.0, 1.0], "{fmt:?} {opacity}: the edge");
                assert_eq!(s.rgba(6, 0), [1.0, 0.0, 0.0, 1.0], "{fmt:?} {opacity}: beyond the edge");
            }
        }
        let mut s = Surface::new(PixelFormat::RGBA8);
        s.fill_rect(Rect::new(0, 0, 4, 1), &[1.0, 1.0, 1.0, 0.5]);
        s.fill_rect(Rect::new(4, 0, 8, 1), &white);
        // From an opaque seed the fill is the wand region composited at its own coverage, no more.
        let mut plain = s.clone();
        let img = crate::selection::rgba8_image(&plain, a);
        let region = crate::selection::wand_region(&img, a, (6, 0), 0.0, true, true).unwrap();
        composite_area(&mut plain, region.bbox, BlendMode::Normal, |x, y| region.at(x, y), |_, _| white, false, None);
        assert!(bucket_fill(&mut s, a, (6, 0), 0.0, true, true, white, 1.0, None));
        for x in 0..8 {
            assert_eq!(s.rgba(x, 0), plain.rgba(x, 0), "at {x}");
        }
        assert!((s.rgba(1, 0)[3] - 0.5).abs() < 0.01, "outside the region");
    }

    /// #12528 (reference application, transparent seed, Tolerance 32, Anti-alias on): a black
    /// edge pixel bordering the filled area takes the green fill at coverage `1 − α`, so its
    /// colour as well as its alpha follow the reference within two levels; with Anti-alias off it
    /// stays as it was.
    #[test]
    fn bucket_on_transparency_blends_into_the_edge_at_its_transparency() {
        let a = Rect::new(0, 0, 8, 1);
        let green = [0.0, 1.0, 0.0, 1.0];
        let level = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as i32;
        // (edge alpha, the reference application's result)
        for (alpha, reference) in [(40, [0, 248, 0, 221]), (112, [0, 190, 0, 192]), (197, [0, 70, 0, 210]), (253, [0, 2, 0, 253])] {
            for fmt in [PixelFormat::RGBA8, PixelFormat::RGBA16, PixelFormat::RGBA32F] {
                for anti_alias in [true, false] {
                    let mut s = Surface::new(fmt);
                    s.fill_rect(Rect::new(4, 0, 5, 1), &[0.0, 0.0, 0.0, alpha as f32 / 255.0]);
                    s.fill_rect(Rect::new(5, 0, 8, 1), &[0.0, 0.0, 0.0, 1.0]);
                    let before = s.clone();
                    assert!(bucket_fill(&mut s, a, (1, 0), 32.0, true, anti_alias, green, 1.0, None));
                    let got = s.rgba(4, 0).map(level);
                    if anti_alias {
                        assert!(got.iter().zip(reference).all(|(g, r)| (g - r).abs() <= 2), "{fmt:?} alpha {alpha}: {got:?}, reference {reference:?}");
                    } else {
                        assert_eq!(s.rgba(4, 0), before.rgba(4, 0), "{fmt:?} alpha {alpha}: Anti-alias off leaves the edge");
                    }
                    for x in 5..8 {
                        assert_eq!(s.rgba(x, 0), before.rgba(x, 0), "{fmt:?} alpha {alpha}: opaque art at {x}");
                    }
                }
            }
        }
    }

    /// #11354 review (measured in the reference application with a 4 px feathered rim): only the
    /// one-pixel ring 8-adjacent to the flood rises, diagonals included; pixels further out keep
    /// their alpha exactly.
    #[test]
    fn bucket_on_transparency_raises_only_the_ring_next_to_the_flood() {
        let a = Rect::new(0, 0, 7, 7);
        let mut s = Surface::new(PixelFormat::RGBA8);
        s.fill_rect(a, &[1.0, 1.0, 1.0, 100.0 / 255.0]);
        s.fill_rect(Rect::new(3, 3, 4, 4), &[0.0; 4]);
        let before = s.clone();
        assert!(bucket_fill(&mut s, a, (3, 3), 32.0, true, true, [1.0; 4], 1.0, None));
        for y in 0..7 {
            for x in 0..7 {
                let (p, was) = (s.rgba(x, y), before.rgba(x, y));
                match ((x - 3).abs(), (y - 3).abs()) {
                    (0, 0) => assert!(p[3] > 0.999, "the flood at ({x},{y}): {p:?}"),
                    (dx, dy) if dx <= 1 && dy <= 1 => assert!(p[3] > was[3] + 0.1, "the ring at ({x},{y}) rises: {p:?}"),
                    _ => assert_eq!(p, was, "beyond the ring at ({x},{y})"),
                }
            }
        }
    }
}
