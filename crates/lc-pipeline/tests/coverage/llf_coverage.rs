use lightcraft_pipeline::llf::{Remap, curve_scalar, dl, expand_gaussian, fast_expf, num_levels};

#[test]
fn dl_zero_size_always_zero() {
    for level in 0..10 {
        assert_eq!(dl(0, level), 0);
    }
}

#[test]
fn dl_size_one_always_one() {
    for level in 0..10 {
        assert_eq!(dl(1, level), 1);
    }
}

#[test]
fn dl_halving_known_values() {
    let cases = [(10, 0, 10), (10, 1, 5), (10, 2, 3), (10, 3, 2), (10, 4, 1), (11, 1, 6), (11, 2, 3), (2, 1, 1), (3, 1, 2)];
    for (size, level, expected) in cases {
        assert_eq!(dl(size, level), expected, "size={size}, level={level}");
    }
}

#[test]
fn dl_does_not_increase_with_level() {
    let size = 1000;
    let mut prev = size;
    for level in 0..20 {
        let curr = dl(size, level);
        assert!(curr <= prev);
        assert!(curr > 0 || size == 0);
        prev = curr;
    }
}

#[test]
fn fast_expf_negative_infinity_is_zero() {
    assert_eq!(fast_expf(f32::NEG_INFINITY), 0.0);
}

#[test]
fn fast_expf_nan_returns_zero() {
    assert_eq!(fast_expf(f32::NAN), 0.0);
}

#[test]
fn expand_gaussian_constant_coarse_gives_same_value() {
    let wd = 10;
    let cw = (wd - 1) / 2 + 1; // 5
    let coarse = vec![0.5f32; cw * cw + 10];
    let i = 2;
    let j = 2;
    let result = expand_gaussian(&coarse, i, j, wd);
    assert!((result - 0.5).abs() < 1e-6);
}

#[test]
fn expand_gaussian_keeps_a_constant_plane_at_boundaries() {
    let wd = 10;
    let cw = (wd - 1) / 2 + 1; // 5
    let coarse = vec![0.25f32; (cw + 2) * (cw + 2)];
    for (i, j) in [(1, 1), (wd - 2, wd - 2), (2, 1), (1, 2), (wd - 2, 1), (1, wd - 2)] {
        // Each parity's weights sum to 1, so a constant plane expands to the same constant
        // (exactly: every partial sum of 0.25s is a small dyadic rational).
        let result = expand_gaussian(&coarse, i, j, wd);
        assert_eq!(result, 0.25, "({i}, {j})");
    }
}

#[test]
fn curve_scalar_identity_outside_sigma_positive() {
    let sigma = 0.2f32;
    let g = 0.5f32;
    let x = g + 0.6;
    let result = curve_scalar(x, g, sigma, 1.0, 1.0, 0.0);
    assert!((result - x).abs() < 1e-6);
}

#[test]
fn curve_scalar_extreme_inputs_stay_finite() {
    for (x, g, sigma) in [(1e10, 0.5, 0.2), (-1e10, 0.5, 0.2), (0.5, 1e10, 0.2), (0.5, -1e10, 0.2), (0.5, 0.5, 1e-10), (0.5, 0.5, 1e10)] {
        let result = curve_scalar(x, g, sigma, 0.5, 0.5, 0.1);
        assert!(result.is_finite(), "x={x}, g={g}, sigma={sigma}: {result}");
    }
}

#[test]
fn remap_darktable_identity_outside_sigma() {
    let sigma = 0.2f32;
    let remap = Remap::Darktable { sigma, shadows: 1.0, highlights: 1.0, clarity: 0.0 };
    let g = 0.5f32;
    let x_far = g + 0.6;
    let x_near = g - 0.6;
    assert!((remap.apply(x_far, g) - x_far).abs() < 1e-6);
    assert!((remap.apply(x_near, g) - x_near).abs() < 1e-6);
}

#[test]
fn num_levels_matches_log2_plus_one_for_powers_of_two() {
    let cases = [(4, 2), (8, 3), (16, 4), (32, 5), (64, 6)];
    for (size, expected) in cases {
        assert_eq!(num_levels(size, size), expected);
    }
}

#[test]
fn num_levels_small_sizes_are_one() {
    assert_eq!(num_levels(1, 1), 1);
    assert_eq!(num_levels(2, 2), 1);
    assert_eq!(num_levels(3, 3), 1);
    assert_eq!(num_levels(0, 0), 1);
}
