//! Upstream #14933: a Size 1 Inner Shadow.
//!
//! Measured on the issue's test document: 400 × 300 px, 72 ppi, RGB 8 bit, white Background, an
//! orange (255, 128, 0) pixel layer covering x 100..299, y 75..224. Inner Shadow black, Normal,
//! 100 %, Use Global Light off, Distance 0, Choke 0, Contour Linear, Anti-aliased off, Noise 0.
//! The issue's table is the G channel of the flattened image read from a layer edge inwards:
//! 128 is the layer's own orange (no shadow), 0 is full shadow.

use super::*;

const DOC_W: usize = 400;
const DOC_H: usize = 300;

/// The layer's alpha over the whole document: solid over x 100..=299, y 75..=224.
fn document_shape() -> Map {
    let mut m = Map::new(DOC_W, DOC_H, 0.0);
    for y in 75..=224 {
        for x in 100..=299 {
            m.v[y * DOC_W + x] = 1.0;
        }
    }
    m
}

/// The issue's Inner Shadow settings: black, Normal, 100 %, global light off, Choke `spread`.
fn shadow(size: f32, distance: f32, angle: f32, spread: f32) -> Shadow {
    Shadow {
        common: photocraft_doc::FxCommon::new(BlendMode::Normal, 1.0),
        color: photocraft_color::Color::BLACK,
        angle,
        use_global_light: false,
        distance,
        spread,
        size,
        contour: Contour::Linear,
        anti_alias: false,
        noise: 0.0,
        knocks_out: false,
    }
}

fn map(size: f32, distance: f32, angle: f32, spread: f32) -> Map {
    shadow_map(&document_shape(), &shadow(size, distance, angle, spread), &GlobalLight::default(), true, (0, 0))
}

/// The G channel of the orange layer under a black Normal inner shadow of coverage `c`.
fn g(c: f32) -> f32 {
    128.0 * (1.0 - c)
}

/// The twenty G values inwards from each of the four edges, in the order the issue reads them:
/// top = column x 200 from y 75 down, left = row y 150 from x 100, bottom = column x 200 from
/// y 224 up, right = row y 150 from x 299 left.
fn ramps(m: &Map) -> [Vec<f32>; 4] {
    let line = |first: (i64, i64), step: (i64, i64)| (0..20).map(|k| g(m.get(first.0 + k * step.0, first.1 + k * step.1))).collect();
    [line((200, 75), (0, 1)), line((100, 150), (1, 0)), line((200, 224), (0, -1)), line((299, 150), (-1, 0))]
}

/// Assert the ten-pixel G ramp of every edge against `want`, within 2 levels (the issue's
/// tolerance) and the same on all four sides.
fn assert_edges(m: &Map, want: &[f32], what: &str) {
    let [top, left, bottom, right] = ramps(m);
    for (side, r) in ["top", "left", "bottom", "right"].iter().zip([top.as_slice(), left.as_slice(), bottom.as_slice(), right.as_slice()]) {
        for (d, w) in want.iter().enumerate() {
            assert!((r[d] - *w).abs() <= 2.0, "{what}, {side} edge, {d} px in: {} vs measured {w}", r[d]);
        }
    }
}

/// Size 1, Distance 0 puts G 96 (within 2 levels) on the first pixel inside every edge and leaves
/// the second one at the layer's own 128. A width-1 box blur is the identity, so without the Size 1
/// kernel the map stays the hard inverted alpha and the clip to the layer removes the shadow
/// completely: every pixel stays 128.
#[test]
fn size_one_draws_the_measured_edge_pixel() {
    assert_edges(&map(1.0, 0.0, 0.0, 0.0), &[96.0, 128.0], "Size 1");
    // Outside the layer nothing changes: the map is still clipped to the shape, so white stays white
    // at y 74 and x 99.
    let m = map(1.0, 0.0, 0.0, 0.0);
    for (x, y) in [(200i64, 74), (99, 150), (200, 225), (300, 150)] {
        assert_eq!(m.get(x, y), 0.0, "no inner shadow outside the layer at ({x},{y})");
    }
}

/// Sizes 3, 10 and 20 keep the measured profiles.
#[test]
fn sizes_three_ten_and_twenty_keep_the_measured_profiles() {
    let table: [(f32, &[f32]); 3] = [
        (3.0, &[85.0, 114.0, 128.0]),
        (10.0, &[70.0, 82.0, 92.0, 101.0, 109.0, 115.0, 120.0, 124.0, 126.0, 128.0]),
        (20.0, &[67.0, 73.0, 79.0, 84.0, 89.0, 94.0, 99.0, 103.0, 107.0, 110.0, 113.0, 116.0, 119.0, 121.0, 123.0, 125.0, 126.0, 127.0, 127.0, 128.0]),
    ];
    for (size, want) in table {
        assert_edges(&map(size, 0.0, 0.0, 0.0), want, &format!("Size {size}"));
    }
}

/// Size 0 keeps the hard band of Distance pixels. Measured: Size 0, Distance 5,
/// Angle 90 reads 0 for five pixels from the top edge and 128 after that; the other edges stay 128.
#[test]
fn size_zero_keeps_the_hard_band_of_distance() {
    let m = map(0.0, 5.0, 90.0, 0.0);
    let col: Vec<f32> = (75..81).map(|y| g(m.get(200, y))).collect();
    assert_eq!(&col[..5], &[0.0f32; 5][..], "five dark pixels then 128: {col:?}");
    assert_eq!(col[5], 128.0, "the band ends after Distance pixels: {col:?}");
    // The other three edges read their own colour at the pixel the issue reads them from.
    for k in 0..6 {
        assert_eq!(g(m.get(100 + k, 150)), 128.0, "left edge keeps its own colour, x {}", 100 + k);
        assert_eq!(g(m.get(299 - k, 150)), 128.0, "right edge keeps its own colour, x {}", 299 - k);
        assert_eq!(g(m.get(200, 224 - k)), 128.0, "bottom edge keeps its own colour, y {}", 224 - k);
    }
}

/// Every other Size 1 and every other size keeps its map: these are the coverage ramps
/// `shadow_map` gave before the fix (upstream's probe run). They pin that the Size 1 kernel is
/// taken only by the Inner Shadow of Size 1 with Choke 0: sub-1 and fractional sizes (which the
/// issue leaves unmeasured), sizes 1.5..250, the Drop Shadow of the same size and a choked Size 1
/// all keep their maps.
#[test]
fn other_sizes_are_unchanged() {
    let pin = |m: &Map, want: &[f64]| {
        let got: Vec<f32> = (75..87).map(|y| m.get(200, y)).collect();
        for (d, (g, w)) in got.iter().zip(want).enumerate() {
            assert!((f64::from(*g) - *w).abs() <= 1e-6, "{d} px in: {g:.8} vs {w:.8} before the fix");
        }
    };
    let sizes: [(f32, &[f64]); 8] = [
        (0.5, &[0.0; 12]),
        (1.5, &[0.25, 0.02777778, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]),
        (2.0, &[0.3125, 0.0625, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]),
        (3.0, &[0.33333334, 0.11111111, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]),
        (6.0, &[0.42361110, 0.28472221, 0.17361110, 0.09027778, 0.03472222, 0.00694444, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]),
        (10.0, &[0.45249999, 0.36250001, 0.28250000, 0.21250001, 0.15250000, 0.10250000, 0.06250000, 0.03250000, 0.01250000, 0.00250000, 0.0, 0.0]),
        (
            20.0,
            &[0.47562501, 0.42812499, 0.38312501, 0.34062499, 0.30062500, 0.26312500, 0.22812501, 0.19562501, 0.16562501, 0.13812500, 0.11312500, 0.09062500],
        ),
        (
            250.0,
            &[0.45157880, 0.45233655, 0.45308408, 0.45382136, 0.45454839, 0.45526519, 0.45597175, 0.45666808, 0.45735416, 0.45802999, 0.45869559, 0.45935094],
        ),
    ];
    for (size, want) in sizes {
        pin(&map(size, 0.0, 0.0, 0.0), want);
    }
    // A Drop Shadow of Size 1 keeps its hard alpha.
    let drop = |size: f32| shadow_map(&document_shape(), &shadow(size, 0.0, 0.0, 0.0), &GlobalLight::default(), false, (0, 0));
    let one = drop(1.0);
    let got: Vec<f32> = (72..84).map(|y| one.get(200, y)).collect();
    assert_eq!(&got[..3], &[0.0f32; 3][..], "a Size 1 drop shadow still paints nothing outside the layer: {got:?}");
    assert_eq!(&got[3..], &[1.0f32; 9][..], "and stays hard inside it: {got:?}");
    // Size 1 with Choke 50 % is not measured either: it stays a hard 1 px band.
    let choked = map(1.0, 0.0, 0.0, 0.5);
    assert_eq!(choked.get(200, 74), 0.0);
    assert_eq!(choked.get(200, 75), 1.0, "a choked Size 1 inner shadow keeps its hard band");
    assert_eq!(choked.get(200, 76), 0.0);
}

/// The kernel is distance-independent, so a Size 1 inner shadow away from the light keeps the
/// band of Distance pixels and gains the same ¾ / ¼ coverage where the band ends. That
/// combination is not in the issue's measured table; it is spelled out here so the consequence of
/// the kernel is visible rather than assumed.
#[test]
fn size_one_at_a_distance_adds_the_ramp_at_the_band_edge() {
    let m = map(1.0, 5.0, 90.0, 0.0);
    let col: Vec<f32> = (75..83).map(|y| g(m.get(200, y))).collect();
    assert_eq!(&col[..4], &[0.0f32; 4][..], "the band of Distance pixels: {col:?}");
    assert!((col[4] - 32.0).abs() <= 2.0 && (col[5] - 96.0).abs() <= 2.0, "the quarter ramp where the band ends: {col:?}");
    assert_eq!(&col[6..], &[128.0f32; 2][..], "and nothing deeper: {col:?}");
}
