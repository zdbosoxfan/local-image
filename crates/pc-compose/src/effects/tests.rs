use super::*;
use crate::pattern::PREPARED_PATTERN_BYTES;

#[test]
fn edt_is_exact() {
    let (w, h) = (7, 5);
    let mut inside = vec![false; w * h];
    inside[2 * w + 3] = true;
    let d = edt(&inside, w, h);
    assert_eq!(d[2 * w + 3], 0.0);
    assert!((d[2 * w + 6] - 3.0).abs() < 1e-6);
    assert!((d[0] - (9.0f32 + 4.0).sqrt()).abs() < 1e-5);
    assert!((d[4 * w + 5] - (4.0f32 + 4.0).sqrt()).abs() < 1e-5);
}

/// Stops stored out of order are sampled by position, not by their order in the file.
#[test]
fn unsorted_gradient_stops_are_sampled_by_position() {
    let g = Gradient { stops: vec![(1.0, photocraft_color::Color::WHITE), (0.0, photocraft_color::Color::BLACK)], ..Gradient::default() };
    let c = sample_gradient(&g, 0.5);
    assert!(c[..3].iter().all(|v| (v - 0.5).abs() < 1e-4), "{c:?}");
    assert_eq!(sample_gradient(&g, f32::NAN)[..3], [1.0; 3]);
}

/// A plane with no pixels sizes no scratch from its other dimension: one too large to
/// allocate at all still returns empty.
#[test]
fn an_empty_distance_transform_allocates_nothing() {
    let (d, n) = edt_nearest(&[], 0, usize::MAX / 2);
    assert!(d.is_empty() && n.is_empty());
    assert!(edt(&[], usize::MAX / 2, 0).is_empty());
}

#[test]
fn edt_two_seeds() {
    let (w, h) = (10, 1);
    let mut inside = vec![false; w];
    inside[0] = true;
    inside[9] = true;
    let d = edt(&inside, w, h);
    assert_eq!(d, vec![0.0, 1.0, 2.0, 3.0, 4.0, 4.0, 3.0, 2.0, 1.0, 0.0]);
}

#[test]
fn blur_preserves_mass() {
    let mut m = Map::new(21, 21, 0.0);
    m.v[10 * 21 + 10] = 1.0;
    blur(&mut m, 6.0);
    let sum: f32 = m.v.iter().sum();
    assert!((sum - 1.0).abs() < 1e-4, "{sum}");
    assert!(m.v[10 * 21 + 10] < 1.0);
}

#[test]
fn gradient_geometry() {
    let b = Rect::new(0, 0, 100, 100);
    let t = |s, x, y| gradient_t(s, 0.0, 1.0, false, (0.0, 0.0), b, x, y);
    assert!(t(GradientStyle::Linear, 0.0, 50.0) < 0.01);
    // Linear / reflected sample pixel corners: the centre is reached half a pixel later.
    assert!((t(GradientStyle::Linear, 50.5, 50.0) - 0.5).abs() < 1e-6);
    assert!(t(GradientStyle::Linear, 100.0, 50.0) > 0.99);
    assert!(t(GradientStyle::Reflected, 50.5, 50.0) < 1e-6);
    assert!((t(GradientStyle::Reflected, 0.0, 50.0) - 1.0).abs() < 1e-6);
    assert!(t(GradientStyle::Radial, 50.0, 50.0) < 1e-6);
    assert!((t(GradientStyle::Radial, 50.0, 0.0) - 1.0).abs() < 1e-6);
    assert!((t(GradientStyle::Diamond, 75.0, 75.0) - 1.0).abs() < 1e-6);
    let ang = t(GradientStyle::Angle, 50.0, 0.0);
    assert!((ang - 0.75).abs() < 1e-3, "{ang}");
    let rev = gradient_t(GradientStyle::Linear, 0.0, 1.0, true, (0.0, 0.0), b, 0.0, 50.0);
    assert!(rev > 0.99);
}

#[test]
fn effect_gradients_snap_end_points_and_sample_corners() {
    // 87° over 600 × 60 at (99, 422): end points (397, 482) and (400, 422), so the overlay runs
    // along (3, -60) from its midpoint (398.5, 452), sampled at pixel corners.
    let frame = Rect::new(99, 422, 699, 482);
    let (a, sc, o) = crate::fill_layout::gradient_layout(GradientStyle::Linear, 87.0, 1.0, (0.0, 0.0), frame);
    assert!((a - (60f32).atan2(3.0).to_degrees()).abs() < 1e-3, "{a}");
    let t = |x: f32, y: f32| gradient_t(GradientStyle::Linear, a, sc, false, o, frame, x, y);
    assert!((t(399.0, 452.5) - 0.5).abs() < 1e-4, "{}", t(399.0, 452.5));
    assert!(t(400.5, 422.5) > 0.99 && t(397.5, 482.5) < 0.01);
}

#[test]
fn chamfer_uses_euclidean_step_lengths() {
    let (w, h) = (9, 9);
    let mut inside = vec![false; w * h];
    inside[0] = true;
    let (d, near) = chamfer_nearest(&inside, w, h);
    let at = |x: usize, y: usize| d[y * w + x];
    assert!((at(3, 0) - 3.0).abs() < 1e-5);
    assert!((at(2, 2) - 2.0 * std::f32::consts::SQRT_2).abs() < 1e-5);
    assert!((at(1, 2) - 5f32.sqrt()).abs() < 1e-5);
    assert!((at(1, 3) - (5f32.sqrt() + 1.0)).abs() < 1e-5, "knight + straight, not √10");
    assert!((at(2, 3) - (5f32.sqrt() + std::f32::consts::SQRT_2)).abs() < 1e-5);
    assert!(near.iter().all(|&n| n == 0));
}

#[test]
fn spread_dilates_with_the_chamfer_metric() {
    // One opaque pixel grown by 3 px: at offset (1, 3) the chamfer distance is √5 + 1 = 3.236
    // (Euclidean 3.162), so the anti-aliased rim keeps 3 + 0.5 − (3.236 − 0.5) = 0.764.
    let mut m = Map::new(9, 9, 0.0);
    m.v[4 * 9 + 4] = 1.0;
    let d = dilate(&m, 3.0);
    assert!((d.v[7 * 9 + 5] - 0.764).abs() < 1e-3, "{}", d.v[7 * 9 + 5]);
    // (2, 3): √5 + √2 = 3.650 (Euclidean 3.606) leaves 0.350; axis steps are exact.
    assert!((d.v[7 * 9 + 6] - (4.0 - 5f32.sqrt() - std::f32::consts::SQRT_2)).abs() < 1e-4, "{}", d.v[7 * 9 + 6]);
    assert_eq!(d.v[4 * 9 + 7], 1.0);
}

#[test]
fn running_sum_tent_matches_the_kernel() {
    let (w, h) = (37usize, 23usize);
    let src: Vec<f32> = (0..w * h).map(|i| ((i * 7919) % 101) as f32 / 100.0).collect();
    for width in [1.0f32, 2.0, 3.5, 5.0, 8.25, 41.0] {
        let mut m = Map { w, h, v: src.clone() };
        tent(&mut m, width);
        let mut want = Map { w, h, v: src.clone() };
        tent_direct(&mut want, width);
        for (a, b) in m.v.iter().zip(&want.v) {
            assert!((a - b).abs() < 1e-5, "width {width}: {a} vs {b}");
        }
    }
}

#[test]
fn tent_kernel_is_two_boxes() {
    let (r, k) = tent_kernel(5.0);
    assert_eq!(r, 4);
    let sum: f32 = k.iter().sum();
    assert!((sum - 1.0).abs() < 1e-6);
    assert!((k[4] - 5.0 / 25.0).abs() < 1e-6 && (k[0] - 1.0 / 25.0).abs() < 1e-6);
    // Fractional widths taper the end taps; width 1 is the identity.
    let (r, k) = tent_kernel(4.0);
    assert_eq!(r, 4);
    assert!(k[0] > 0.0 && k[0] < 1.0 / 25.0);
    assert_eq!(tent_kernel(1.0), (0, vec![1.0]));
    // Upstream f82a55f0 (#1543): a huge, infinite or NaN width is capped, not turned into a
    // kernel of 2^62 taps.
    for w in [1e30, f32::INFINITY, f32::MAX] {
        assert_eq!(tent_kernel(w), tent_kernel(MAX_REACH), "{w}");
    }
    assert_eq!(tent_kernel(f32::NAN), (0, vec![1.0]));
}

fn no_tex() -> TextureCtx<'static> {
    TextureCtx { rect: Rect::new(0, 0, 1, 1), patterns: &[], anchor: (0.0, 0.0) }
}

fn square(n: usize, x0: usize, x1: usize) -> Map {
    let mut m = Map::new(n, n, 0.0);
    for y in x0..x1 {
        for x in x0..x1 {
            m.v[y * n + x] = 1.0;
        }
    }
    m
}

fn bevel_of(style: BevelStyle, technique: BevelTechnique) -> Bevel {
    Bevel {
        enabled: true,
        style,
        technique,
        depth: 1.0,
        up: true,
        size: 5.0,
        soften: 0.0,
        angle: 90.0,
        altitude: 30.0,
        use_global_light: false,
        gloss_contour: Contour::Linear,
        highlight: photocraft_doc::FxCommon::new(BlendMode::Screen, 0.75),
        highlight_color: photocraft_color::Color::WHITE,
        shadow: photocraft_doc::FxCommon::new(BlendMode::Multiply, 0.75),
        shadow_color: photocraft_color::Color::BLACK,
        contour: None,
        texture: None,
    }
}

#[test]
fn smooth_inner_bevel_lights_the_top_edge_inside_only() {
    let shape = square(40, 10, 30);
    let (maps, paint) = bevel_maps(
        &shape,
        &bevel_of(BevelStyle::InnerBevel, BevelTechnique::Smooth),
        &GlobalLight::default(),
        &no_tex(),
        &PreparedPatterns::new(&[], PREPARED_PATTERN_BYTES),
    );
    assert_eq!(paint, BevelPaint::Inner);
    let at = |m: &Map, x: usize, y: usize| m.v[y * 40 + x];
    // Light from the top: highlight along the top edge, shadow along the bottom, flat middle.
    assert!(at(&maps[0], 20, 10) > 0.5 && at(&maps[1], 20, 10) == 0.0);
    assert!(at(&maps[1], 20, 29) > 0.5);
    assert!(at(&maps[0], 20, 20) < 1e-3 && at(&maps[1], 20, 20) < 1e-3);
    // Nothing outside the shape; the ramp reaches about `size` inside.
    assert_eq!(at(&maps[0], 20, 8), 0.0);
    assert!(at(&maps[0], 20, 15) < 0.05);
}

/// A gloss contour from Photoshop's 0-255 contour editor points.
fn gloss_of(points: &[(f32, f32)]) -> Contour {
    Contour::Custom {
        name: "gloss".into(),
        points: points.iter().map(|&(i, o)| photocraft_doc::adjust::CurvePoint { input: i / 255.0, output: o / 255.0 }).collect(),
    }
}

/// Smooth inner bevel highlight and shadow maps of `shape` with `gloss`, light from `angle` at
/// `altitude`.
fn gloss_maps(shape: &Map, gloss: Contour, angle: f32, altitude: f32, size: f32, depth: f32) -> Vec<Map> {
    let mut b = bevel_of(BevelStyle::InnerBevel, BevelTechnique::Smooth);
    (b.angle, b.altitude, b.size, b.depth, b.gloss_contour) = (angle, altitude, size, depth, gloss);
    bevel_maps(shape, &b, &GlobalLight::default(), &no_tex(), &PreparedPatterns::new(&[], PREPARED_PATTERN_BYTES)).0
}

/// The gloss contour maps the shading, and the flat face's own unmapped shading
/// `sin(altitude)` stays the neutral. Photoshop's composite of a style pack's type (Rolling
/// Slope - Descending at altitude 69, 16 px smooth inner bevel at 358 %): the face stays at its
/// colour, with white glints only where the shading is within ~0.015 of zero. With the mapped
/// `lut(sin 69°)` = 0.16 as the neutral, every slope pixel whose mapped shading came out above
/// it took the full highlight, and the type rendered white.
#[test]
fn high_altitude_descending_gloss_only_glints_where_the_light_misses() {
    let n = 80;
    let mut shape = Map::new(n, n, 0.0);
    for y in 10..70 {
        for x in 20..60 {
            shape.v[y * n + x] = 1.0;
        }
    }
    let rolling = gloss_of(&[(2.0, 255.0), (53.0, 100.0), (97.0, 107.0), (179.0, 153.0), (252.0, 0.0)]);
    // Light from the left: the bar's right slope faces away from it.
    let maps = gloss_maps(&shape, rolling, 180.0, 69.0, 16.0, 3.58);
    let row: Vec<f32> = (20..60).map(|x| maps[0].v[40 * n + x]).collect();
    let lit = row.iter().filter(|v| **v > 0.05).count();
    assert!(lit <= 8, "only a few glint pixels, not the whole face: {row:?}");
    assert!(row[..20].iter().all(|v| *v < 0.05), "no highlight on the slope facing the light: {row:?}");
    assert!(row[20..].iter().any(|v| *v > 0.9), "a full glint where the slope faces away: {row:?}");
}

/// Photoshop 27.11 oracles (12 px smooth inner bevel at altitude 30, Screen white and Multiply
/// black at 75 % over (90, 120, 170)): a contour that maps the flat shading 0.5 above or below
/// 0.5 lights or darkens the flat face too. Ramp-peak (0,0)(128,255)(255,0) paints the face
/// (214, 221, 234), the full highlight; double-ring (..., (128, 40), ...) paints it
/// (44, 58, 83), a 0.69 shadow.
#[test]
fn a_gloss_contour_lights_or_darkens_the_flat_face_around_the_unmapped_neutral() {
    let shape = square(40, 5, 35);
    let face = |m: &Map| m.v[20 * 40 + 20];
    let peak = gloss_maps(&shape, gloss_of(&[(0.0, 0.0), (128.0, 255.0), (255.0, 0.0)]), 120.0, 30.0, 5.0, 1.0);
    assert!(face(&peak[0]) > 0.99 && face(&peak[1]) == 0.0, "ramp-peak: full highlight, {} / {}", face(&peak[0]), face(&peak[1]));
    let ring = gloss_maps(&shape, gloss_of(&[(0.0, 0.0), (64.0, 255.0), (128.0, 40.0), (192.0, 255.0), (255.0, 0.0)]), 120.0, 30.0, 5.0, 1.0);
    // (0.5 - 40/255) / 0.5: 90 x (1 - 0.75 x 0.686) = 43.7.
    assert!(face(&ring[0]) == 0.0 && (face(&ring[1]) - 0.686).abs() < 0.02, "double-ring: shadow {}", face(&ring[1]));
}

#[test]
fn emboss_paints_both_sides_and_pillow_flips_the_outside() {
    let shape = square(40, 10, 30);
    let l = GlobalLight::default();
    let (e, paint) =
        bevel_maps(&shape, &bevel_of(BevelStyle::Emboss, BevelTechnique::Smooth), &l, &no_tex(), &PreparedPatterns::new(&[], PREPARED_PATTERN_BYTES));
    assert_eq!((paint, e.len()), (BevelPaint::Both, 2));
    let at = |m: &Map, x: usize, y: usize| m.v[y * 40 + x];
    // Emboss: the slope across the top edge faces the light on both sides.
    assert!(at(&e[0], 20, 10) > 0.3 && at(&e[0], 20, 9) > 0.3);
    let (p, _) =
        bevel_maps(&shape, &bevel_of(BevelStyle::PillowEmboss, BevelTechnique::Smooth), &l, &no_tex(), &PreparedPatterns::new(&[], PREPARED_PATTERN_BYTES));
    assert!(at(&p[0], 20, 10) > 0.3 && at(&p[1], 20, 9) > 0.3, "pillow: outside top edge in shadow");
}

#[test]
fn emboss_width_rounds_up_and_shades_past_the_blur() {
    let mut b = bevel_of(BevelStyle::Emboss, BevelTechnique::Smooth);
    b.size = 41.0;
    let g = bevel_geom(&b);
    assert_eq!((g.width, g.depth), (21.0, 21.0));
    b.size = 5.0;
    assert_eq!(bevel_geom(&b).width, 3.0);
    // The first row past the height blur's reach still slopes (its upper neighbour is raised),
    // so it shades; the row after it does not.
    let shape = square(60, 20, 40);
    b.size = 9.0;
    b.angle = 90.0;
    let (m, _) = bevel_maps(&shape, &b, &GlobalLight::default(), &no_tex(), &PreparedPatterns::new(&[], PREPARED_PATTERN_BYTES));
    let reach = tent_kernel(bevel_geom(&b).width).0 as usize;
    let row = 39 + reach + 1; // last shape row + reach + 1: height 0, neighbour above raised
    assert!(m[1].v[row * 60 + 30] > 0.0, "{}", m[1].v[row * 60 + 30]);
    assert_eq!(m[1].v[(row + 1) * 60 + 30], 0.0);
}

#[test]
fn chisel_hard_has_flat_facets() {
    let shape = square(48, 10, 38);
    let (m, _) = bevel_maps(
        &shape,
        &bevel_of(BevelStyle::InnerBevel, BevelTechnique::ChiselHard),
        &GlobalLight::default(),
        &no_tex(),
        &PreparedPatterns::new(&[], PREPARED_PATTERN_BYTES),
    );
    let at = |x: usize, y: usize| m[0].v[y * 48 + x];
    // A constant slope: equal highlight along the top facet.
    assert!(at(24, 12) > 0.1 && (at(24, 12) - at(24, 13)).abs() < 1e-3);
}

#[test]
fn bevel_contour_and_texture_shape_the_height() {
    let shape = square(40, 6, 34);
    let l = GlobalLight::default();
    let plain = bevel_of(BevelStyle::InnerBevel, BevelTechnique::Smooth);
    let (a, _) = bevel_maps(&shape, &plain, &l, &no_tex(), &PreparedPatterns::new(&[], PREPARED_PATTERN_BYTES));
    // A contour reshapes the profile (here a ramp folded at its middle).
    let mut c = plain.clone();
    let fold = vec![
        photocraft_doc::adjust::CurvePoint { input: 0.0, output: 0.0 },
        photocraft_doc::adjust::CurvePoint { input: 0.5, output: 1.0 },
        photocraft_doc::adjust::CurvePoint { input: 1.0, output: 0.0 },
    ];
    c.contour = Some(photocraft_doc::BevelContour { contour: Contour::Custom { name: "fold".into(), points: fold }, range: 1.0, anti_alias: false });
    let (b, _) = bevel_maps(&shape, &c, &l, &no_tex(), &PreparedPatterns::new(&[], PREPARED_PATTERN_BYTES));
    let diff: f32 = a[1].v.iter().zip(&b[1].v).map(|(x, y)| (x - y).abs()).sum();
    assert!(diff > 5.0, "{diff}");
    // A striped texture lights the flat middle.
    let mut sf = photocraft_raster::Surface::new(photocraft_color::PixelFormat::RGBA8);
    sf.fill_rect(Rect::new(0, 0, 4, 2), &[0.0, 0.0, 0.0, 1.0]);
    sf.fill_rect(Rect::new(0, 2, 4, 4), &[1.0, 1.0, 1.0, 1.0]);
    let pats = [Pattern::new("stripes", sf, 4, 4)];
    let mut t = plain.clone();
    t.texture =
        Some(photocraft_doc::BevelTexture { name: "stripes".into(), id: String::new(), scale: 1.0, depth: 1.0, invert: false, link: true, phase: (0.0, 0.0) });
    let tex = TextureCtx { rect: Rect::new(0, 0, 40, 40), patterns: &pats, anchor: (0.0, 0.0) };
    let (m, _) = bevel_maps(&shape, &t, &l, &tex, &PreparedPatterns::new(&pats, PREPARED_PATTERN_BYTES));
    let mid: f32 = (16..24).map(|y| m[0].v[y * 40 + 20] + m[1].v[y * 40 + 20]).sum();
    let flat: f32 = (16..24).map(|y| a[0].v[y * 40 + 20] + a[1].v[y * 40 + 20]).sum();
    assert!(mid > flat + 0.5, "{mid} vs {flat}");
}

#[test]
fn glow_range_stretches_the_contour() {
    let mut g = Glow {
        common: photocraft_doc::FxCommon::new(BlendMode::Screen, 1.0),
        paint: FxPaint::Color(photocraft_color::Color::WHITE),
        technique: GlowTechnique::Softer,
        spread: 0.0,
        size: 10.0,
        contour: Contour::Linear,
        anti_alias: false,
        range: 0.5,
        jitter: 0.0,
        noise: 0.0,
        source: GlowSource::Edge,
    };
    let l = glow_lut(&g).unwrap();
    assert!((lut_at(&l, 0.25) - 0.5).abs() < 1e-3 && (lut_at(&l, 0.75) - 1.0).abs() < 1e-6);
    g.range = 1.0;
    assert!(glow_lut(&g).is_none());
}

/// A contour above 0 at its start (the flat "always 100 %" one, and one starting at 50 %) must
/// not light the pixels an outer glow never reaches, out to the effect's rectangle. Nothing
/// past the reach may paint: `size` px for Precise (Euclidean, a pixel's slack allowed for
/// the distance field's half-pixel origin), `size` px along each axis for Softer's tent.
#[test]
fn high_contour_outer_glow_stays_within_its_reach() {
    let n = 60;
    let mut shape = Map::new(n, n, 0.0);
    for y in 20..40 {
        for x in 20..40 {
            shape.v[y * n + x] = 1.0;
        }
    }
    // Centre-to-centre offset from a pixel to the nearest pixel of the square.
    let off = |v: usize| if v < 20 { (20 - v) as f32 } else { v.saturating_sub(39) as f32 };
    for points in [[(0.0, 1.0), (1.0, 1.0)], [(0.0, 0.5), (1.0, 1.0)]] {
        for (technique, size) in [(GlowTechnique::Precise, 4.0f32), (GlowTechnique::Precise, 10.0), (GlowTechnique::Softer, 4.0), (GlowTechnique::Softer, 10.0)]
        {
            let g = Glow {
                common: photocraft_doc::FxCommon::new(BlendMode::Normal, 1.0),
                paint: FxPaint::Color(photocraft_color::Color::BLACK),
                technique,
                spread: 0.0,
                size,
                contour: Contour::Custom {
                    name: "custom".into(),
                    points: points.iter().map(|&(input, output)| photocraft_doc::adjust::CurvePoint { input, output }).collect(),
                },
                anti_alias: false,
                range: 0.5,
                jitter: 0.0,
                noise: 0.0,
                source: GlowSource::Edge,
            };
            let m = glow_map(&shape, &g, false, (0, 0));
            let mut lit = 0;
            for y in 0..n {
                for x in 0..n {
                    let (dx, dy) = (off(x), off(y));
                    let beyond = match technique {
                        GlowTechnique::Precise => dx.hypot(dy) > size + 1.0 + 1e-3,
                        GlowTechnique::Softer => dx.max(dy) > size,
                    };
                    // The running-sum blur leaves residues far below any visible level.
                    let v = m.v[y * n + x];
                    assert!(!beyond || v < 1e-6, "{technique:?} size {size} {points:?}: ({x}, {y}) is beyond the reach but paints {v}");
                    lit += usize::from(v >= 1e-6 && (dx, dy) != (0.0, 0.0));
                }
            }
            // The band, not the rectangle: 3200 pixels lie outside the square.
            let band = ((20.0 + 2.0 * (size + 1.0)).powi(2) - 400.0) as usize;
            assert!(lit > 0 && lit <= band, "{technique:?} size {size} {points:?}: {lit} glow pixels, the band holds at most {band}");
        }
    }
}

/// The alpha, in 8-bit levels, `out` px left of a square under a black Precise Outer Glow at the
/// default Range.
fn precise_outer_glow(size: f32, spread: f32) -> impl Fn(usize) -> f32 {
    let n = 60;
    let mut shape = Map::new(n, n, 0.0);
    for y in 20..40 {
        for x in 20..40 {
            shape.v[y * n + x] = 1.0;
        }
    }
    let g = Glow {
        common: photocraft_doc::FxCommon::new(BlendMode::Normal, 1.0),
        paint: FxPaint::Color(photocraft_color::Color::BLACK),
        technique: GlowTechnique::Precise,
        spread,
        size,
        contour: Contour::Linear,
        anti_alias: false,
        range: 0.5,
        jitter: 0.0,
        noise: 0.0,
        source: GlowSource::Edge,
    };
    let m = glow_map(&shape, &g, false, (0, 0));
    move |out| 255.0 * m.v[30 * n + 20 - out]
}

/// Photoshop 27.11's black Precise glow over white, sampled across the edge of a square.
#[test]
fn precise_outer_glow_matches_photoshop() {
    let alpha = precise_outer_glow(10.0, 0.0);
    for (out, photoshop) in [(2, 47.0f32), (4, 93.0), (6, 140.0), (8, 186.0), (10, 232.0)] {
        let got = 255.0 - alpha(out);
        assert!((got - photoshop).abs() <= 1.5, "{out} px out: {got}, Photoshop {photoshop}");
    }
    // Spread 40 %: solid for the first 4 px.
    let alpha = precise_outer_glow(10.0, 0.4);
    assert!((alpha(4) - 255.0).abs() < 1e-3 && alpha(6) < 254.0, "{} {}", alpha(4), alpha(6));
}

/// Size 16, Spread 40 % is solid for 6 px, not 6.4: past it the glow falls as
/// 1 - (D - 6) / 11, which reads 232 at 7 px (the unrounded width would give 241).
#[test]
fn precise_spread_rounds_to_whole_pixels() {
    let alpha = precise_outer_glow(16.0, 0.4);
    for (out, expected) in [(6, 255.0f32), (7, 232.0), (10, 162.0), (16, 23.0)] {
        let got = alpha(out);
        assert!((got - expected).abs() <= 2.0, "{out} px out: expected {expected}, got {got}");
    }
}

#[test]
fn offsets_follow_light() {
    let (dx, dy) = offset(120.0, 10.0);
    assert_eq!((dx, dy), (5.0, 9.0));
}

fn square_shape(n: usize) -> Map {
    let mut m = Map::new(n, n, 0.0);
    for y in 5..n - 5 {
        for x in 5..n - 5 {
            m.v[y * n + x] = 1.0;
        }
    }
    m
}

fn shadow(noise: f32, origin: (i32, i32)) -> Map {
    let s = Shadow {
        common: photocraft_doc::FxCommon::new(BlendMode::Multiply, 1.0),
        color: photocraft_color::Color::BLACK,
        angle: 0.0,
        use_global_light: false,
        distance: 0.0,
        spread: 0.0,
        size: 6.0,
        contour: Contour::Linear,
        anti_alias: false,
        noise,
        knocks_out: true,
    };
    shadow_map(&square_shape(40), &s, &GlobalLight::default(), false, origin)
}

#[test]
fn shadow_noise_speckles_soft_coverage_deterministically() {
    let plain = shadow(0.0, (0, 0));
    let noisy = shadow(0.5, (0, 0));
    let again = shadow(0.5, (0, 0));
    let (mut diff, mut identical) = (0.0f32, true);
    for i in 0..plain.v.len() {
        diff += (plain.v[i] - noisy.v[i]).abs();
        if noisy.v[i] != again.v[i] {
            identical = false;
        }
    }
    assert!(diff > 5.0, "noise changes the soft band: {diff}");
    assert!(identical, "same coords, same speckle");
    // Every value stays a coverage.
    assert!(noisy.v.iter().all(|v| (0.0..=1.0).contains(v)));
    // The speckle moves with the document origin, not the tile.
    let moved = shadow(0.5, (100, 100));
    assert_ne!(noisy.v, moved.v, "hashed from document coordinates");
    // Full noise can punch holes even in the solid part.
    let heavy = shadow(1.0, (0, 0));
    assert!(heavy.v.iter().any(|v| *v < 0.5) && heavy.v.iter().any(|v| *v > 0.5), "heavy noise spans the range",);
}

#[test]
fn glow_noise_follows_the_contour_and_range() {
    let g = |noise: f32| Glow {
        common: photocraft_doc::FxCommon::new(BlendMode::Screen, 1.0),
        paint: FxPaint::Color(photocraft_color::Color::WHITE),
        technique: GlowTechnique::Softer,
        spread: 0.0,
        size: 6.0,
        contour: Contour::Linear,
        anti_alias: false,
        range: 0.5,
        jitter: 0.0,
        noise,
        source: GlowSource::Edge,
    };
    let plain = glow_map(&square_shape(40), &g(0.0), false, (0, 0));
    let noisy = glow_map(&square_shape(40), &g(0.6), false, (0, 0));
    let diff: f32 = plain.v.iter().zip(&noisy.v).map(|(a, b)| (a - b).abs()).sum();
    assert!(diff > 5.0, "glow noise changes the coverage: {diff}");
}

#[test]
fn shifting_by_hostile_distances_does_not_overflow() {
    // Upstream 2842973d.
    let m = square_shape(12);
    for d in [1.0e30, -1.0e30, f32::INFINITY, f32::NAN] {
        let s = m.shifted(d, d, 0.0);
        assert_eq!(s.v.len(), 144);
    }
}
