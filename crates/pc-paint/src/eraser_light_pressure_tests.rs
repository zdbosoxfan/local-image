//! Tiny hard pressure-size Eraser dabs must not pile up to full erasure.

use photocraft_color::PixelFormat;
use photocraft_geom::Rect;
use photocraft_raster::Surface;

use crate::dynamics::{DabBuilder, StepInput};
use crate::retouch::stroke_coverage_within;
use crate::rng::{rand01, stream};
use crate::{BrushSettings, Control, Dynamic, GrayTile, Stroke, StrokePoint, StrokeRenderer, TipShape, dabs, render_stroke};

fn eraser(size: f32) -> BrushSettings {
    BrushSettings { size, erase: true, pressure_size: true, spacing: 0.25, ..BrushSettings::default() }
}

fn stroke(brush: BrushSettings, pressure: f32) -> Stroke {
    Stroke { brush, points: vec![StrokePoint::new(100.0, 100.0, pressure), StrokePoint::new(200.0, 100.0, pressure), StrokePoint::new(300.0, 100.0, pressure)] }
}

fn paint(stroke: &Stroke, format: PixelFormat) -> Surface {
    let mut target = Surface::with_default(format, &[0.0, 0.0, 0.0, 1.0]);
    render_stroke(&mut target, &stroke.brush, &stroke.points, None, false, 1.0);
    target
}

fn alpha_rows(surface: &Surface) -> Vec<u8> {
    (0..200).map(|y| (surface.rgba(200, y)[3] * 255.0).round() as u8).filter(|a| *a < 255).collect()
}

#[test]
fn very_light_thirteen_and_forty_one_pixel_tips_only_barely_lower_alpha() {
    for format in [PixelFormat::RGBA8, PixelFormat::RGBA16, PixelFormat::RGBA32F] {
        for (size, minimum) in [(13.0, 235), (41.0, 225)] {
            let rows = alpha_rows(&paint(&stroke(eraser(size), 0.01), format));
            assert!(!rows.is_empty());
            assert!(rows.iter().all(|a| *a >= minimum), "size={size}, {format:?}: {rows:?}");
        }
    }
}

/// The stroke covers what it covers with erase off, which takes no ceiling.
fn assert_unlimited_coverage(stroke: &Stroke) {
    let reference = Stroke { brush: BrushSettings { erase: false, ..stroke.brush.clone() }, points: stroke.points.clone() };
    let actual = stroke_coverage_within(stroke, 1_000_000).unwrap();
    let old = stroke_coverage_within(&reference, 1_000_000).unwrap();
    assert_eq!(actual.0, old.0);
    assert_eq!(actual.1.iter().map(|v| v.to_bits()).collect::<Vec<_>>(), old.1.iter().map(|v| v.to_bits()).collect::<Vec<_>>());
}

#[test]
fn larger_pressures_and_mouse_keep_the_previous_coverage_and_widths() {
    for (pressure, touched, cleared) in [(0.25, 14usize, 8usize), (0.5, 24, 18), (1.0, 44, 38)] {
        let stroke = stroke(eraser(41.0), pressure);
        assert_unlimited_coverage(&stroke);
        let rows = alpha_rows(&paint(&stroke, PixelFormat::RGBA8));
        assert!(rows.len().abs_diff(touched) <= 1, "pressure={pressure}: {rows:?}");
        assert!(rows.iter().filter(|a| **a == 0).count().abs_diff(cleared) <= 1, "pressure={pressure}: {rows:?}");
    }
    assert_unlimited_coverage(&stroke(eraser(41.0), 0.05));
    assert_unlimited_coverage(&stroke(eraser(101.0), 0.02));
    // A mouse reads as full pressure.
    assert_unlimited_coverage(&stroke(eraser(1.0), 1.0));
}

#[test]
fn soft_reduced_flow_pencil_sampled_and_smoothed_paths_keep_coverage_bits() {
    let b = eraser(41.0);
    let mut smoothed = b.clone();
    smoothed.smoothing.amount = 0.5;
    for brush in [
        BrushSettings { hardness: 0.5, ..b.clone() },
        BrushSettings { flow: 0.5, ..b.clone() },
        BrushSettings { opacity: 0.5, ..b.clone() },
        BrushSettings { aliased: true, ..b.clone() },
        BrushSettings { tip: TipShape::Sampled(GrayTile::from_f32(1, 1, &[1.0])), ..b.clone() },
        smoothed,
    ] {
        assert_unlimited_coverage(&stroke(brush, 0.01));
    }
    let mut fade = b;
    fade.shape_dynamics.enabled = true;
    fade.shape_dynamics.size = Dynamic { control: Control::Fade, ..Dynamic::default() };
    assert_unlimited_coverage(&stroke(fade, 0.01));
}

#[test]
fn small_set_tips_at_high_pressure_keep_the_full_ceiling() {
    for size in [1.0, 1.2] {
        for pressure in [0.5, 0.99, 1.0] {
            let stroke = stroke(eraser(size), pressure);
            assert!(dabs(&stroke).iter().all(|dab| dab.opacity == 1.0), "size={size}, pressure={pressure}");
            assert_unlimited_coverage(&stroke);
        }
    }
}

#[test]
fn ordinary_brush_dabs_keep_their_full_ceiling() {
    let stroke = stroke(BrushSettings { erase: false, ..eraser(41.0) }, 0.01);
    assert!(dabs(&stroke).iter().all(|dab| dab.opacity == 1.0));
}

#[test]
fn incremental_painting_matches_replay_at_each_measured_pressure() {
    let rect = Rect::new(0, 0, 400, 200);
    for (size, pressure) in [(13.0, 0.01), (41.0, 0.01), (13.0, 0.1), (41.0, 0.05)] {
        let stroke = stroke(eraser(size), pressure);
        let expected = paint(&stroke, PixelFormat::RGBA8);
        let pre = Surface::with_default(PixelFormat::RGBA8, &[0.0, 0.0, 0.0, 1.0]);
        let mut live = pre.clone();
        let mut renderer = StrokeRenderer::new(&stroke.brush, Some(PixelFormat::RGBA8), 1.0);
        for point in &stroke.points {
            renderer.push(&[*point]);
        }
        renderer.finish();
        renderer.composite(&pre, &mut live, None, false, true);
        assert_eq!(live.read_region(rect), expected.read_region(rect));
    }
}

#[test]
fn size_jitter_does_not_turn_high_pressure_into_a_light_pressure_ceiling() {
    let seed = (0..10000).find(|seed| 1.0 - rand01(*seed, 0, stream::SIZE) < 0.01).unwrap();
    let mut brush = eraser(13.0);
    brush.seed = seed;
    brush.shape_dynamics.enabled = true;
    brush.shape_dynamics.size.jitter = 1.0;
    let mut outputs = Vec::new();
    for pressure in [0.999, 1.0] {
        let mut dabs = Vec::new();
        DabBuilder::new(&brush).build(&StepInput { point: StrokePoint::new(20.0, 20.0, pressure), direction: 0.0, initial_direction: 0.0, step: 0 }, &mut dabs);
        assert_eq!(dabs.len(), 1);
        outputs.push(dabs[0]);
    }
    assert_eq!(outputs[0].radius, outputs[1].radius, "both jittered tips use the same radius floor");
    assert_eq!(outputs[0].opacity, outputs[1].opacity, "size jitter must not create a full-pressure opacity jump");
    assert_eq!(outputs[1].opacity, 1.0);
}
