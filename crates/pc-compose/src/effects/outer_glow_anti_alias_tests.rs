//! Anti-aliased on a Softer Outer Glow, measured in Photoshop on a 400 x 300 RGB 8-bit document
//! with a white background and a layer over x 100..=299, y 75..=224; the glow is black, Normal
//! 100 %, Spread 0, Size 10, Range 50 %, Contour Gaussian.

use super::{Contour, FxPaint, Glow, GlowSource, GlowTechnique, Map, glow_map};
use photocraft_color::{BlendMode, Color};
use photocraft_doc::FxCommon;
use photocraft_doc::adjust::CurvePoint;

/// Levels allowed off the measured profiles. The largest error is 6.0 (top and left, 3 px out),
/// where Range 50 % puts the coverage on the steepest part of the contour: ours is a smooth curve
/// through the preset's points, Photoshop's runs straight between them.
const TOLERANCE: f32 = 6.5;

fn curve(name: &str, points: &[(f32, f32)]) -> Contour {
    Contour::Custom { name: name.into(), points: points.iter().map(|&(input, output)| CurvePoint { input, output }).collect() }
}

fn gaussian() -> Contour {
    curve(
        "Gaussian",
        &[
            (0.0, 0.0),
            (0.117, 0.023),
            (0.172, 0.055),
            (0.234, 0.117),
            (0.305, 0.234),
            (0.383, 0.414),
            (0.523, 0.688),
            (0.617, 0.812),
            (0.703, 0.891),
            (0.805, 0.953),
            (1.0, 1.0),
        ],
    )
}

fn sized_map((size, spread): (f32, f32), contour: Contour, technique: GlowTechnique, inner: bool, anti_alias: bool) -> Map {
    let mut shape = Map::new(400, 300, 0.0);
    for row in shape.v.as_chunks_mut::<400>().0.iter_mut().skip(75).take(150) {
        row[100..300].fill(1.0);
    }
    let glow = Glow {
        common: FxCommon::new(BlendMode::Normal, 1.0),
        paint: FxPaint::Color(Color::BLACK),
        technique,
        spread,
        size,
        contour,
        anti_alias,
        range: 0.5,
        jitter: 0.0,
        noise: 0.0,
        source: GlowSource::Edge,
    };
    glow_map(&shape, &glow, inner, (0, 0))
}

fn map(contour: Contour, technique: GlowTechnique, inner: bool, anti_alias: bool) -> Map {
    sized_map((10.0, 0.0), contour, technique, inner, anti_alias)
}

fn gaussian_outer_glow(anti_alias: bool) -> Map {
    map(gaussian(), GlowTechnique::Softer, false, anti_alias)
}

/// Each edge's name, its first pixel outside the layer and the step outwards.
const EDGES: [(&str, (i64, i64), (i64, i64)); 4] =
    [("top", (200, 74), (0, -1)), ("left", (99, 150), (-1, 0)), ("bottom", (200, 225), (0, 1)), ("right", (300, 150), (1, 0))];

/// Compares the red channel of the white background under the glow, outwards from each edge in
/// the order of [`EDGES`].
fn assert_profiles(m: &Map, measured: [&[f32]; 4]) {
    for ((side, (x, y), (dx, dy)), want) in EDGES.into_iter().zip(measured) {
        for (k, want) in (0i64..).zip(want) {
            let got = 255.0 * (1.0 - m.get(x + k * dx, y + k * dy));
            assert!((got - want).abs() <= TOLERANCE, "{side} edge, {k} px out: {got:.1}, measured {want}");
        }
    }
}

/// How many pixels the glow reaches past each edge, in the order of [`EDGES`]. The running-sum
/// blur leaves residues far below any visible level.
fn reach(m: &Map) -> [usize; 4] {
    EDGES.map(|(_, (x, y), (dx, dy))| (0i64..).take_while(|k| m.get(x + k * dx, y + k * dy) > 1e-6).count())
}

#[test]
fn anti_aliased_gaussian_gives_both_measured_profiles() {
    let top_left: &[f32] = &[2.0, 17.0, 51.0, 108.0, 175.0, 223.0, 245.0, 252.0, 254.0, 255.0];
    let bottom_right: &[f32] = &[11.0, 37.0, 86.0, 153.0, 210.0, 240.0, 251.0, 254.0];
    assert_profiles(&gaussian_outer_glow(true), [top_left, top_left, bottom_right, bottom_right]);
}

#[test]
fn without_anti_alias_every_edge_has_the_same_measured_profile() {
    let measured: &[f32] = &[6.0, 25.0, 67.0, 131.0, 196.0, 234.0, 249.0, 253.0, 255.0];
    assert_profiles(&gaussian_outer_glow(false), [measured; 4]);
}

#[test]
fn anti_aliased_reaches_one_pixel_further_at_the_top_and_left() {
    assert_eq!(reach(&gaussian_outer_glow(false)), [10, 10, 10, 10]);
    assert_eq!(reach(&gaussian_outer_glow(true)), [11, 11, 10, 10]);
}

#[test]
fn the_glow_stays_full_under_the_layer() {
    for anti_alias in [false, true] {
        let m = gaussian_outer_glow(anti_alias);
        for (x, y) in [(200, 75), (200, 150)] {
            assert!((m.get(x, y) - 1.0).abs() < 1e-6, "({x}, {y}) with Anti-aliased {anti_alias}: {}", m.get(x, y));
        }
    }
}

#[test]
fn unmeasured_cases_ignore_anti_alias() {
    let cone = || curve("Cone", &[(0.0, 0.0), (0.5, 1.0), (1.0, 0.0)]);
    for (case, contour, technique, inner) in [
        ("Linear contour", Contour::Linear, GlowTechnique::Softer, false),
        ("Cone contour", cone(), GlowTechnique::Softer, false),
        ("Precise technique", gaussian(), GlowTechnique::Precise, false),
        ("Inner Glow", gaussian(), GlowTechnique::Softer, true),
    ] {
        assert!(map(contour.clone(), technique, inner, true).v == map(contour, technique, inner, false).v, "{case}");
    }
}

/// Anti-aliased moves the map at every Size and Spread that only blurs the shape, not just the
/// measured Size 10, and leaves the map alone where the Spread dilates it or the blur is 1 px.
#[test]
fn anti_alias_applies_where_the_glow_is_only_a_blur() {
    for (size, spread, applies) in [
        (1.5, 0.0, true),
        (2.0, 0.0, true),
        (20.0, 0.0, true),
        (250.0, 0.0, true),
        (10.0, 0.04, true),
        (1.0, 0.0, false),
        (2.0, 0.5, false),
        (10.0, 0.05, false),
        (10.0, 0.5, false),
    ] {
        let [on, off] = [true, false].map(|anti_alias| sized_map((size, spread), gaussian(), GlowTechnique::Softer, false, anti_alias));
        assert_eq!(on.v != off.v, applies, "Size {size}, Spread {spread}");
    }
}
