//! Integration coverage for the public `inpaint` and `seamless` APIs.

use photocraft_algo::inpaint::{self, CompleteParams};
use photocraft_algo::seamless;

fn disc_mask(w: usize, h: usize, cx: f64, cy: f64, r: f64) -> Vec<bool> {
    (0..w * h).map(|i| ((i % w) as f64 - cx).hypot((i / w) as f64 - cy) <= r).collect()
}

fn small_gradient(w: usize, h: usize, ch: usize) -> Vec<f32> {
    (0..w * h)
        .flat_map(|i| {
            let x = (i % w) as f32;
            let y = (i / w) as f32;
            (0..ch).map(|c| 0.1 * (c as f32 + 1.0) + 0.01 * x + 0.005 * y).collect::<Vec<_>>()
        })
        .collect()
}

fn assert_all_finite(data: &[f32]) {
    assert!(data.iter().all(|v| v.is_finite()), "non-finite value found");
}

#[test]
fn complete_empty_hole_returns_input() {
    let (w, h, ch) = (16, 16, 3);
    let img = small_gradient(w, h, ch);
    let hole = vec![false; w * h];
    let out = inpaint::complete(w, h, ch, &img, &hole, &CompleteParams::default()).unwrap();
    assert_eq!(out, img);
}

#[test]
fn complete_all_hole_returns_none() {
    let (w, h, ch) = (8, 8, 1);
    let img = vec![0.5; w * h * ch];
    let hole = vec![true; w * h];
    assert!(inpaint::complete(w, h, ch, &img, &hole, &CompleteParams::default()).is_none());
}

#[test]
fn complete_tiny_1x1_hole_returns_none() {
    let img = vec![0.5];
    let hole = vec![true];
    assert!(inpaint::complete(1, 1, 1, &img, &hole, &CompleteParams::default()).is_none());
}

#[test]
fn best_offset_no_fit_returns_none() {
    // 3x3 image, hole in the centre, max_radius=0 -> only (0,0) candidate which is disallowed.
    let img = vec![0.5; 9];
    let hole = {
        let mut m = vec![false; 9];
        m[4] = true;
        m
    };
    assert_eq!(inpaint::best_offset(3, 3, 1, &img, &hole, 1, 0), None);
}

#[test]
fn synthesize_empty_hole_returns_input() {
    let (w, h, ch) = (20, 20, 3);
    let img = small_gradient(w, h, ch);
    let hole = vec![false; w * h];
    let out = inpaint::synthesize(w, h, ch, &img, &hole, 8, 1);
    assert_eq!(out, img);
}

#[test]
fn synthesize_all_hole_returns_finite_fallback() {
    let (w, h, ch) = (16, 16, 1);
    let img = vec![0.3; w * h * ch];
    let hole = vec![true; w * h];
    let out = inpaint::synthesize(w, h, ch, &img, &hole, 8, 5);
    assert_eq!(out.len(), w * h * ch);
    assert_all_finite(&out);
}

#[test]
fn synthesize_is_deterministic_for_seed() {
    let (w, h, ch) = (24, 24, 1);
    let img = small_gradient(w, h, ch);
    let hole = disc_mask(w, h, 12.0, 12.0, 5.0);
    let a = inpaint::synthesize(w, h, ch, &img, &hole, 6, 123);
    let b = inpaint::synthesize(w, h, ch, &img, &hole, 6, 123);
    assert_eq!(a, b);
}

#[test]
fn mvc_membrane_empty_mask_returns_zeros() {
    let (w, h, ch) = (12, 12, 2);
    let mask = vec![false; w * h];
    let diff = vec![0.0; w * h * ch];
    let m = seamless::mvc_membrane(w, h, &mask, &diff, ch);
    assert_eq!(m.len(), w * h * ch);
    assert!(m.iter().all(|v| *v == 0.0));
}

#[test]
fn mvc_membrane_zero_dimensions_returns_empty() {
    let m = seamless::mvc_membrane(0, 10, &[], &[], 3);
    assert!(m.is_empty());
    let m = seamless::mvc_membrane(10, 0, &[], &[], 3);
    assert!(m.is_empty());
}

#[test]
fn mvc_membrane_insufficient_diff_returns_zeros() {
    let (w, h, ch) = (4, 4, 3);
    let mask = vec![true; w * h];
    let diff = vec![1.0; 10]; // shorter than w*h*ch=48
    let m = seamless::mvc_membrane(w, h, &mask, &diff, ch);
    assert_eq!(m.len(), w * h * ch);
    assert!(m.iter().all(|v| *v == 0.0));
}

#[test]
fn mvc_membrane_ch_greater_than_eight_respects_requested_length() {
    let (w, h, ch) = (8, 8, 10);
    let mask = vec![true; w * h];
    let diff = vec![0.5; w * h * ch];
    let m = seamless::mvc_membrane(w, h, &mask, &diff, ch);
    assert_eq!(m.len(), w * h * ch, "expected full requested length");
    // A constant boundary value is reproduced in every channel, including those past the 8th.
    for v in &m {
        assert!((v - 0.5).abs() < 0.01, "channel value {v}");
    }
}

#[test]
fn mvc_membrane_many_channels_match_individual_channel_membranes() {
    let (w, h, ch) = (9, 7, 19);
    let mask: Vec<bool> = (0..w * h).map(|i| i % w > 0 && i % w < w - 1 && i / w > 0 && i / w < h - 1).collect();
    let diff: Vec<f32> = (0..w * h).flat_map(|i| (0..ch).map(move |c| c as f32 * 0.3 + (i % w) as f32 * 0.02 + (i / w) as f32 * 0.05)).collect();
    let all = seamless::mvc_membrane(w, h, &mask, &diff, ch);
    assert_eq!(all.len(), w * h * ch);
    for c in 0..ch {
        let input: Vec<f32> = (0..w * h).map(|i| diff[i * ch + c]).collect();
        let single = seamless::mvc_membrane(w, h, &mask, &input, 1);
        for i in 0..w * h {
            assert!((all[i * ch + c] - single[i]).abs() < 1e-5, "pixel {i}, channel {c}");
        }
    }
}

#[test]
fn mvc_membrane_overflow_and_zero_channels_return_empty() {
    for (w, h, ch) in [(usize::MAX, 2, 1), (2, 2, usize::MAX), (1, 1, isize::MAX as usize), (usize::MAX, 0, 10), (2, 2, 0)] {
        assert!(seamless::mvc_membrane(w, h, &[], &[], ch).is_empty());
    }
}

#[test]
fn seamless_blend_identity_when_src_equals_dst() {
    let (w, h, n) = (16, 16, 4);
    let src = small_gradient(w, h, n);
    let dst = src.clone();
    let mask = disc_mask(w, h, 8.0, 8.0, 6.0);
    let out = seamless::seamless_blend(w, h, n, n, &src, &dst, &mask);
    assert_eq!(out, src, "identity blend should not modify");
}

#[test]
fn seamless_blend_mask_all_false_returns_src() {
    let (w, h, n) = (10, 10, 3);
    let src = small_gradient(w, h, n);
    let dst = small_gradient(w, h, n);
    let mask = vec![false; w * h];
    let out = seamless::seamless_blend(w, h, n, n, &src, &dst, &mask);
    assert_eq!(out, src);
}

#[test]
fn seamless_blend_truncated_input_does_not_panic() {
    let (w, h, n) = (8, 8, 3);
    let src = vec![0.5; 10]; // much shorter than w*h*n
    let dst = vec![0.5; 10];
    let mask = vec![true; w * h];
    seamless::seamless_blend(w, h, n, 3, &src, &dst, &mask);
}
