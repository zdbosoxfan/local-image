use photocraft_geom::Rect;
use photocraft_paint::render::{CoverageMap, mask_combine};
use photocraft_paint::{BrushContext, BrushSettings, Dab, MaskMode, Stroke, StrokePoint, StrokeRenderer, dabs, grid_center, grid_square};

/// One hard round dab of size 10 at (5, 5), with its context and pixel bounds.
fn round_dab() -> (BrushContext, Dab, Rect) {
    let brush = BrushSettings { size: 10.0, hardness: 1.0, ..Default::default() };
    let ctx = BrushContext::new(&brush);
    let dab = dabs(&Stroke { brush, points: vec![StrokePoint::new(5.0, 5.0, 1.0)] })[0];
    let rect = ctx.dab_rect(&dab, false);
    (ctx, dab, rect)
}

#[test]
fn grid_center_odd_even_diameter_snap() {
    assert_eq!(grid_center(3.0, 7.0, 1.0), (3.5, 7.5));
    assert_eq!(grid_center(3.0, 7.0, 2.0), (3.0, 7.0));
    assert_eq!(grid_center(3.2, 7.8, 2.0), (3.0, 8.0));
    assert_eq!(grid_center(3.2, 7.8, 1.0), (3.5, 7.5));
    assert_eq!(grid_center(10.0, 10.0, f32::NAN), (10.5, 10.5));
    assert_eq!(grid_center(10.0, 10.0, f32::INFINITY), (10.5, 10.5));
}

#[test]
fn grid_square_uses_diameter_parity_and_clamps() {
    assert_eq!(grid_square(10.0, 10.0, 1.0), [10.0, 10.0, 11.0, 11.0]);
    assert_eq!(grid_square(10.0, 10.0, 2.0), [9.0, 9.0, 11.0, 11.0]);
    assert_eq!(grid_square(10.0, 10.0, 0.0), [10.0, 10.0, 11.0, 11.0]);
    assert_eq!(grid_square(10.0, 10.0, f32::NAN), [10.0, 10.0, 11.0, 11.0]);

    let big = grid_square(0.0, 0.0, 1_000_000.0_f32);
    assert_eq!(big[3] - big[1], 100_000.0);
    assert!(big.iter().all(|v| v.is_finite()));
}

#[test]
fn mask_combine_basic_formulas() {
    let (v, t, d) = (0.9, 0.2, 0.6);

    let multiply = mask_combine(MaskMode::Multiply, v, t, d);
    assert!((multiply - 0.468).abs() < 1e-6);

    let subtract = mask_combine(MaskMode::Subtract, v, t, d);
    assert!((subtract - 0.42).abs() < 1e-6);

    let darken = mask_combine(MaskMode::Darken, v, t, d);
    assert!((darken - 0.52).abs() < 1e-6);
}

#[test]
fn mask_combine_results_are_finite_and_clamped() {
    let modes = [
        MaskMode::Multiply,
        MaskMode::Subtract,
        MaskMode::Darken,
        MaskMode::Overlay,
        MaskMode::ColorDodge,
        MaskMode::ColorBurn,
        MaskMode::LinearBurn,
        MaskMode::HardMix,
        MaskMode::LinearHeight,
        MaskMode::Height,
    ];

    for mode in modes {
        for (v, t, d) in [
            (0.9, 0.2, 0.6),
            (1.0, 0.0, 1.0),
            (0.5, 0.5, 0.5),
            (0.1, 0.9, 0.9),
            (0.0, 0.0, 0.0),
            (1.0, 1.0, 1.0),
            (0.7, 0.3, 0.0),
            (0.3, 0.7, 1.0),
            (0.8, 0.8, 0.8),
        ] {
            let r = mask_combine(mode, v, t, d);
            assert!(r.is_finite());
            assert!((0.0..=1.0).contains(&r));
        }
    }
}

#[test]
fn brush_context_default_texture_at_is_one() {
    let brush = BrushSettings { size: 10.0, hardness: 1.0, ..Default::default() };
    let ctx = BrushContext::new(&brush);
    assert_eq!(ctx.texture_at(3, 7), 1.0);
}

#[test]
fn brush_context_dab_rect_contains_dab_center() {
    let (_, dab, rect) = round_dab();

    assert!(!rect.is_empty());
    assert!(rect.width() >= 2);
    assert!(rect.height() >= 2);

    let cx = dab.center.x as i32;
    let cy = dab.center.y as i32;
    assert!(cx >= rect.x0 && cx < rect.x1);
    assert!(cy >= rect.y0 && cy < rect.y1);
}

#[test]
fn brush_context_rasterize_round_dab_covers_center_finite() {
    let (ctx, dab, rect) = round_dab();
    let mut out = Vec::new();

    ctx.rasterize(&dab, false, rect, &mut out);

    assert_eq!(out.len(), (rect.width() * rect.height()) as usize);
    assert!(out.iter().all(|v| v.is_finite()));

    let max_val = out.iter().copied().fold(0.0f32, f32::max);
    assert!(max_val > 0.0);
    assert!(max_val <= dab.alpha + 1e-6);

    // Radius 5, hardness 1: the solid core reaches 3.8 px, so the centre pixel is the full dab alpha.
    let w = rect.width() as i32;
    let at = |x: i32, y: i32| out[((y - rect.y0) * w + (x - rect.x0)) as usize];
    assert_eq!(at(dab.center.x.floor() as i32, dab.center.y.floor() as i32), dab.alpha);
    // The rectangle keeps one pixel of slack past the reach, so its border is unpainted.
    for x in rect.x0..rect.x1 {
        assert_eq!(at(x, rect.y0), 0.0, "top border at x {x}");
        assert_eq!(at(x, rect.y1 - 1), 0.0, "bottom border at x {x}");
    }
    for y in rect.y0..rect.y1 {
        assert_eq!(at(rect.x0, y), 0.0, "left border at y {y}");
        assert_eq!(at(rect.x1 - 1, y), 0.0, "right border at y {y}");
    }
}

#[test]
fn coverage_map_default_zero_and_empty_bounds() {
    let cm = CoverageMap::new(0);
    assert_eq!(cm.get(10, 10), 0.0);
    assert_eq!(cm.get(-1, -1), 0.0);
    assert!(cm.bounds().is_empty());
}

#[test]
fn coverage_map_accumulate_updates_bounds_and_coverage() {
    let (ctx, dab, rect) = round_dab();
    let mut vals = Vec::new();
    ctx.rasterize(&dab, false, rect, &mut vals);

    let mut cm = CoverageMap::new(0);
    cm.accumulate(rect, &vals, 1.0, None, None);

    assert!(!cm.bounds().is_empty());
    let cx = dab.center.x.floor() as i32;
    let cy = dab.center.y.floor() as i32;
    assert!(cm.get(cx, cy) > 0.0);

    // From empty coverage with ceiling 1, c + v·(1 − c) is v: the map holds the dab exactly.
    assert_eq!(cm.bounds(), rect);
    let w = rect.width() as i32;
    for y in rect.y0..rect.y1 {
        for x in rect.x0..rect.x1 {
            assert_eq!(cm.get(x, y), vals[((y - rect.y0) * w + (x - rect.x0)) as usize], "pixel ({x}, {y})");
        }
    }
}

#[test]
fn coverage_map_accumulate_flow_ceiling_builds_up() {
    let (_, _, rect) = round_dab();
    let area = (rect.width() * rect.height()) as usize;
    let half = vec![0.5; area];
    let full = vec![1.0; area];

    let mut cm = CoverageMap::new(0);
    cm.accumulate(rect, &half, 1.0, None, None);
    let px = rect.x0;
    let py = rect.y0;
    assert!((cm.get(px, py) - 0.5).abs() < 1e-6);

    cm.accumulate(rect, &full, 1.0, None, None);
    assert!((cm.get(px, py) - 1.0).abs() < 1e-6);
}

#[test]
fn stroke_renderer_empty_points_finish_is_noop() {
    let brush = BrushSettings { size: 10.0, hardness: 1.0, ..Default::default() };
    let mut r = StrokeRenderer::new(&brush, None, 1.0);

    r.finish();

    assert_eq!(r.dab_count(), 0);
    assert!(r.bounds().is_empty());
    let (b, cov) = r.dense_coverage();
    assert!(b.is_empty());
    assert!(cov.is_empty());
}

#[test]
fn stroke_renderer_single_point_paints() {
    let brush = BrushSettings { size: 10.0, hardness: 1.0, ..Default::default() };
    let pts = vec![StrokePoint::new(5.0, 5.0, 1.0)];
    let mut r = StrokeRenderer::new(&brush, None, 1.0);

    r.push(&pts);
    r.finish();

    assert!(r.dab_count() > 0);
    assert!(!r.bounds().is_empty());
    assert!(r.coverage_at(5, 5) > 0.0);

    // One point stamps one dab; a hard tip at full flow and opacity covers its centre fully.
    assert_eq!(r.dab_count(), 1);
    assert_eq!(r.coverage_at(5, 5), 1.0);
}

#[test]
fn stroke_renderer_record_dabs_matches_dab_count() {
    let brush = BrushSettings { size: 10.0, hardness: 1.0, spacing: 0.5, ..Default::default() };
    let pts = vec![StrokePoint::new(0.0, 0.0, 1.0), StrokePoint::new(10.0, 0.0, 1.0)];

    let mut r = StrokeRenderer::new(&brush, None, 1.0).record_dabs();
    r.push(&pts);
    r.finish();

    assert_eq!(r.dabs().len(), r.dab_count());
    assert!(!r.dabs().is_empty());
}

#[test]
fn stroke_renderer_finish_is_idempotent() {
    let brush = BrushSettings { size: 10.0, hardness: 1.0, spacing: 0.5, ..Default::default() };
    let pts = vec![StrokePoint::new(0.0, 0.0, 1.0), StrokePoint::new(10.0, 10.0, 0.8)];

    let mut r = StrokeRenderer::new(&brush, None, 1.0);
    r.push(&pts);
    r.finish();

    let count = r.dab_count();
    let dense = r.dense_coverage();

    r.finish();

    assert_eq!(r.dab_count(), count);
    assert_eq!(r.dense_coverage(), dense);
}
