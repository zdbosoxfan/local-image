use li_raster::RgbFrame;
use lightcraft_develop::{DevelopSettings, Spot, SpotMode};
use lightcraft_geom::Point;
use lightcraft_pipeline::geometry::Frame;
use lightcraft_pipeline::spots;

/// Deterministic textured test image: gradients, a hash noise grain.
fn synthetic(w: usize, h: usize) -> RgbFrame {
    RgbFrame::from_fn(w, h, |x, y| {
        let n = (x as u32).wrapping_mul(0x9E37_79B1) ^ (y as u32).wrapping_mul(0x85EB_CA6B);
        let n = (n ^ (n >> 15)).wrapping_mul(0x2C1B_3C6D);
        let grain = ((n >> 8) & 0xFFFF) as f32 / 65535.0 - 0.5;
        let base = 0.25 + 0.3 * (x as f32 / w as f32) + 0.15 * ((y as f32 * 0.01).sin());
        [base + grain * 0.04, base * 0.9 + grain * 0.03, base * 0.8 + grain * 0.05]
    })
}

/// Half dark, half bright image.
fn half_half(w: usize, h: usize) -> RgbFrame {
    RgbFrame::from_fn(w, h, |x, _| if x < w / 2 { [0.1; 3] } else { [0.9; 3] })
}

fn make_spot(mode: SpotMode, points: Vec<Point>, size: f64, feather: f64, source_offset: Option<Point>) -> Spot {
    Spot { mode, points, size, feather, source_offset, ..Default::default() }
}

#[test]
fn empty_spots_leave_image_unchanged() {
    let mut img = synthetic(64, 48);
    let original = img.clone();
    let frame = Frame::new(64, 48, &DevelopSettings::default(), true);
    let ppl = frame.px_per_long(64);
    spots::apply(&mut img, &[], &frame, ppl);
    assert_eq!(img.data, original.data);
}

#[test]
fn apply_multiple_spots_sequentially() {
    let mut img = synthetic(200, 150);
    let frame = Frame::new(200, 150, &DevelopSettings::default(), true);
    let ppl = frame.px_per_long(200);
    let spot1 = make_spot(SpotMode::Clone, vec![Point::new(0.2, 0.2)], 0.05, 0.0, Some(Point::new(0.1, 0.0)));
    let spot2 = make_spot(SpotMode::Heal, vec![Point::new(0.8, 0.8)], 0.05, 20.0, None);
    let original = img.clone();
    spots::apply(&mut img, &[spot1, spot2], &frame, ppl);
    assert_ne!(img.data, original.data, "image should change after applying two spots");
    // Both areas should differ from original
    assert_ne!(img.get(40, 30), original.get(40, 30));
    assert_ne!(img.get(160, 120), original.get(160, 120));
}

#[test]
fn boundary_spot_near_edge_does_not_panic() {
    let mut img = synthetic(10, 10);
    let frame = Frame::new(10, 10, &DevelopSettings::default(), true);
    let ppl = frame.px_per_long(10);
    // Spot at top-left corner, large radius
    let spot = make_spot(SpotMode::Heal, vec![Point::new(0.0, 0.0)], 0.5, 20.0, None);
    spots::apply(&mut img, &[spot], &frame, ppl);
    // All pixels must be non-negative and finite
    for px in &img.data {
        for &v in px.iter() {
            assert!(v.is_finite() && v >= 0.0, "found invalid pixel {v}");
        }
    }
}

#[test]
fn tiny_image_1x1_does_not_panic() {
    let mut img = RgbFrame::new(1, 1);
    img.set(0, 0, [0.5; 3]);
    let frame = Frame::new(1, 1, &DevelopSettings::default(), true);
    let ppl = frame.px_per_long(1);
    let spot = make_spot(SpotMode::Heal, vec![Point::new(0.5, 0.5)], 1.0, 0.0, None);
    spots::apply(&mut img, &[spot], &frame, ppl);
    assert!(img.get(0, 0)[0].is_finite());
}

#[test]
fn odd_sizes_work() {
    for (w, h) in [(5, 3), (7, 1), (3, 5)] {
        let mut img = synthetic(w, h);
        let frame = Frame::new(w, h, &DevelopSettings::default(), true);
        let ppl = frame.px_per_long(w);
        let spot = make_spot(SpotMode::Heal, vec![Point::new(0.5, 0.5)], 0.1, 10.0, None);
        spots::apply(&mut img, &[spot], &frame, ppl);
        for px in &img.data {
            for &v in px.iter() {
                assert!(v.is_finite() && v >= 0.0);
            }
        }
    }
}

#[test]
fn ranked_sources_empty_near_boundary() {
    let img = synthetic(100, 100);
    let target = (1.0f32, 1.0f32);
    let r = 20.0f32;
    let ranked = spots::ranked_sources(&img, target, r);
    assert!(ranked.is_empty(), "expected empty, got {ranked:?}");
}

#[test]
fn auto_source_is_the_first_ranked_candidate() {
    let img = synthetic(200, 200);
    let target = (100.0f32, 100.0f32);
    let r = 20.0f32;
    let ranked = spots::ranked_sources(&img, target, r);
    assert!(!ranked.is_empty());
    assert!(ranked.len() <= 48);
    // The first two candidates are distinct.
    let first = ranked[0];
    assert_ne!(first, ranked[1]);
    let auto = spots::auto_source(&img, target, r);
    assert_eq!(auto, first);
}

#[test]
fn auto_source_fallback_when_no_candidates() {
    let img = synthetic(100, 100);
    let target = (1.0f32, 1.0f32);
    let r = 20.0f32;
    let auto = spots::auto_source(&img, target, r);
    assert_eq!(auto, (r * 2.5, 0.0));
}

#[test]
fn pick_source_returns_none_for_empty_spot_points() {
    let src = synthetic(100, 100);
    let info = lightcraft_pipeline::SourceInfo::default();
    let settings = DevelopSettings::default();
    let spot = make_spot(SpotMode::Heal, vec![], 0.1, 0.0, None);
    let res = spots::pick_source(&src, &info, &settings, &spot, None);
    assert!(res.is_none());
}

#[test]
fn pick_source_returns_none_when_no_candidates_fit() {
    // Small image (1x1) so rings go out of bounds
    let src = RgbFrame::from_fn(1, 1, |_, _| [0.5; 3]);
    let info = lightcraft_pipeline::SourceInfo::default();
    let settings = DevelopSettings::default();
    let spot = make_spot(SpotMode::Heal, vec![Point::new(0.5, 0.5)], 0.5, 0.0, None);
    let res = spots::pick_source(&src, &info, &settings, &spot, None);
    assert!(res.is_none());
}

#[test]
fn pick_source_respects_avoid() {
    let src = synthetic(300, 300);
    let info = lightcraft_pipeline::SourceInfo::default();
    let settings = DevelopSettings::default();
    let spot = make_spot(SpotMode::Heal, vec![Point::new(0.5, 0.5)], 0.1, 0.0, None);
    let first = spots::pick_source(&src, &info, &settings, &spot, None).expect("pick_source should return a point");
    // The textured 300x300 frame has many candidate sources, so avoiding the first still finds one.
    let second =
        spots::pick_source(&src, &info, &settings, &spot, Some(first)).expect("pick_source should find another source when avoiding the first");
    assert_ne!(first, second, "avoid should change the source");
}

/// Horizontal stripes: a source level with the target matches it exactly, however far along x.
fn striped_rows() -> RgbFrame {
    RgbFrame::from_fn(480, 320, |_, y| {
        let v = 0.3 + 0.25 * (y as f32 * 0.35).sin() + 0.15 * (y as f32 * 0.11).sin();
        [v, v * 0.8, v * 0.6]
    })
}

/// The source `pick_source` gives `spot` takes the box the stroke writes (clipped to the photo) inside the photo,
/// give or take a pixel or two of the small render it is picked on. Returns the source's offset.
fn assert_source_stays_inside(img: &RgbFrame, spot: &Spot) -> Point {
    let off = spots::pick_source(img, &lightcraft_pipeline::SourceInfo::default(), &DevelopSettings::default(), spot, None)
        .unwrap_or_else(|| panic!("no source for {spot:?}"));
    let (rx, ry) = (spot.size, spot.size * img.width as f64 / img.height as f64);
    let span = |f: fn(&Point) -> f64, r: f64| {
        let lo = spot.points.iter().map(f).fold(f64::INFINITY, f64::min) - r;
        let hi = spot.points.iter().map(f).fold(f64::NEG_INFINITY, f64::max) + r;
        (lo.max(0.0), hi.min(1.0))
    };
    let ((x0, x1), (y0, y1)) = (span(|p| p.x, rx), span(|p| p.y, ry));
    let tol = 0.004;
    assert!(
        x0 + off.x >= -tol && x1 + off.x <= 1.0 + tol && y0 + off.y >= -tol && y1 + off.y <= 1.0 + tol,
        "the source {off:?} of {:?} leaves the photo (box {x0:.3}..{x1:.3} x {y0:.3}..{y1:.3})",
        spot.points
    );
    off
}

#[test]
fn a_source_picked_near_an_edge_stays_inside_the_photo() {
    let img = striped_rows();
    for (x, y) in [(0.01, 0.5), (0.99, 0.5), (0.5, 0.01), (0.5, 0.99), (0.01, 0.01), (0.99, 0.99)] {
        assert_source_stays_inside(&img, &make_spot(SpotMode::Clone, vec![Point::new(x, y)], 0.03, 50.0, None));
    }
}

#[test]
fn a_source_picked_for_a_stroke_running_into_an_edge_stays_inside_the_photo() {
    let img = striped_rows();
    // into each edge, and out from one
    for (from, to) in
        [((0.3, 0.5), (0.01, 0.5)), ((0.7, 0.5), (0.99, 0.5)), ((0.5, 0.3), (0.5, 0.01)), ((0.5, 0.7), (0.5, 0.99)), ((0.99, 0.5), (0.7, 0.5))]
    {
        let points = vec![Point::new(from.0, from.1), Point::new(to.0, to.1)];
        assert_source_stays_inside(&img, &make_spot(SpotMode::Clone, points, 0.03, 50.0, None));
    }
}

#[test]
fn a_source_picked_for_a_long_stroke_stays_off_the_stroke() {
    // a dark thin diagonal line on plain grey, brushed over end to end
    let (w, h) = (512usize, 384usize);
    let (a, b) = ((60.0f32, 50.0f32), (330.0f32, 320.0f32));
    let img = RgbFrame::from_fn(w, h, |x, y| {
        let (px, py) = (x as f32 - a.0, y as f32 - a.1);
        let (vx, vy) = (b.0 - a.0, b.1 - a.1);
        let t = ((px * vx + py * vy) / (vx * vx + vy * vy)).clamp(0.0, 1.0);
        let d = ((px - vx * t).powi(2) + (py - vy * t).powi(2)).sqrt();
        let v = if d < 1.5 { 0.1 } else { 0.5 + 0.01 * (x as f32 * 0.3).sin() * (y as f32 * 0.2).cos() };
        [v; 3]
    });
    let points: Vec<Point> = (0..48)
        .map(|i| {
            let t = 0.05 + 0.9 * i as f64 / 47.0;
            Point::new((a.0 as f64 + (b.0 - a.0) as f64 * t) / w as f64, (a.1 as f64 + (b.1 - a.1) as f64 * t) / h as f64)
        })
        .collect();
    let spot = make_spot(SpotMode::Clone, points, 0.024, 50.0, None);
    let off = assert_source_stays_inside(&img, &spot);
    let (rx, ry) = (spot.size, spot.size * w as f64 / h as f64);
    for p in &spot.points {
        for q in &spot.points {
            let gap = ((p.x + off.x - q.x) / rx).hypot((p.y + off.y - q.y) / ry);
            assert!(gap >= 1.8, "the shifted stroke comes within {gap:.2} radii of the stroke itself");
        }
    }
}

#[test]
fn clone_with_opacity_zero_leaves_image_unchanged() {
    let mut img = synthetic(80, 60);
    let original = img.clone();
    let frame = Frame::new(80, 60, &DevelopSettings::default(), true);
    let ppl = frame.px_per_long(80);
    let spot = make_spot(SpotMode::Clone, vec![Point::new(0.5, 0.5)], 0.1, 0.0, Some(Point::new(0.2, 0.0)));
    let mut spot_zero = spot.clone();
    spot_zero.opacity = 0.0;
    spots::apply(&mut img, &[spot_zero], &frame, ppl);
    assert_eq!(img.data, original.data);
}

#[test]
fn clone_with_full_opacity_and_no_feather_copies_exact() {
    let mut img = half_half(100, 100);
    let frame = Frame::new(100, 100, &DevelopSettings::default(), true);
    let ppl = frame.px_per_long(100);
    let spot = make_spot(SpotMode::Clone, vec![Point::new(0.25, 0.5)], 0.05, 0.0, Some(Point::new(0.5, 0.0)));
    spots::apply(&mut img, &[spot], &frame, ppl);
    // The target area should exactly equal the source (no feather)
    let src_val = img.get(75, 50)[0];
    let dst_val = img.get(25, 50)[0];
    assert!((dst_val - src_val).abs() < 1e-6);
}
