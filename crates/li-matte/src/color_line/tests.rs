//! Ported from Greycard's `crates/greycard-ai/src/matte.rs` tests (GPL-3.0-or-later), with a
//! two-colour edge of our own.

use super::*;

const PERSON: u8 = 0;

struct Scene {
    prior: Prior,
    outline: Vec<f32>,
    linear: Vec<[f32; 3]>,
}

/// A frame `s` times the prior's `w` × `h`: a gradient sky over a dark ground from 0.7 of the
/// height, thin dark vertical lines (a canopy) from 0.35 to the ground every 24 frame pixels, 4
/// wide, and a yellow thing the prior calls a person at `thing` if given.
fn scene(w: usize, h: usize, s: usize, thing: Option<(usize, usize, usize)>) -> Scene {
    let (fw, fh) = (w * s, h * s);
    let (canopy, ground) = (0.35, 0.7);
    let dark = [0.03, 0.025, 0.02];
    let mut linear = vec![[0.0f32; 3]; fw * fh];
    for y in 0..fh {
        for x in 0..fw {
            let v = y as f32 / fh as f32;
            let mut p = if v < ground { [0.3 + 0.25 * v, 0.4 + 0.3 * v, 0.65 + 0.35 * v] } else { dark };
            if (canopy..ground).contains(&v) && x % 24 < 4 {
                p = dark;
            }
            if let Some((tx, ty, r)) = thing
                && (x as f32 / s as f32 - tx as f32).abs() < r as f32
                && (y as f32 / s as f32 - ty as f32).abs() < r as f32
            {
                p = [0.5, 0.45, 0.05];
            }
            linear[y * fw + x] = p;
        }
    }
    let (mut labels, mut sky, mut outline) = (vec![0u8; w * h], vec![0.0f32; w * h], vec![0.0f32; w * h]);
    for y in 0..h {
        for x in 0..w {
            let v = y as f32 / h as f32;
            let i = y * w + x;
            (labels[i], sky[i]) = if v < canopy {
                (SKY_CLASS, 0.97)
            } else if v < ground {
                (TREE_CLASS, 0.2)
            } else {
                (130, 0.01)
            };
            if v < canopy {
                outline[i] = 1.0;
            }
            if let Some((tx, ty, r)) = thing
                && x.abs_diff(tx) < r
                && y.abs_diff(ty) < r
            {
                labels[i] = PERSON;
                sky[i] = 0.02;
            }
        }
    }
    Scene { prior: Prior { width: w, height: h, sky_kept: sky.clone(), sky, labels, sure: 0.999 }, outline, linear }
}

#[test]
fn sky_between_thin_lines_is_found_and_the_lines_are_not() {
    let (w, h, s) = (200usize, 150usize, 4usize);
    let sc = scene(w, h, s, None);
    let map = trimap(&sc.outline, &sc.prior);
    assert_eq!(map[(0.5 * h as f32) as usize * w + 100], Known::Unknown);
    assert_eq!(map[10 * w + 100], Known::Sky);
    assert_eq!(map[(h - 5) * w + 100], Known::NotSky);
    let (fw, fh) = (w * s, h * s);
    let matte = color_line(&sc.outline, &sc.prior, &RgbImage::borrowed(fw, fh, &sc.linear), &[], Hold::Sure, fw, fh).expect("a matte");
    let at = |x: usize, y: usize| matte[y * fw + x];
    let row = (0.55 * fh as f32) as usize;
    let (mut gaps, mut lines) = (Vec::new(), Vec::new());
    for x in 20..fw - 20 {
        match x % 24 {
            12 => gaps.push(at(x, row)),
            1 => lines.push(at(x, row)),
            _ => {}
        }
    }
    let mean = |v: &[f32]| v.iter().sum::<f32>() / v.len() as f32;
    assert!(mean(&gaps) > 0.8, "gaps {}", mean(&gaps));
    assert!(mean(&lines) < mean(&gaps) - 0.3, "lines {} gaps {}", mean(&lines), mean(&gaps));
    assert!(at(fw / 2, fh / 10) > 0.98);
    assert!(at(fw / 2, fh - 10) < 0.02);
}

/// A thing the prior calls a person takes no alpha, though its colour is nearer the sky's.
#[test]
fn a_thing_takes_no_alpha() {
    let (w, h, s) = (200usize, 150usize, 2usize);
    let sc = scene(w, h, s, Some((100, 60, 12)));
    let (fw, fh) = (w * s, h * s);
    let matte = color_line(&sc.outline, &sc.prior, &RgbImage::borrowed(fw, fh, &sc.linear), &[], Hold::Sure, fw, fh).unwrap();
    assert!(matte[60 * s * fw + 100 * s] < 0.02, "{}", matte[60 * s * fw + 100 * s]);
}

#[test]
fn with_no_known_sky_or_another_frame_there_is_no_matte() {
    let (w, h, s) = (100usize, 80usize, 2usize);
    let sc = scene(w, h, s, None);
    let frame = RgbImage::borrowed(w * s, h * s, &sc.linear);
    assert!(color_line(&vec![0.0; w * h], &sc.prior, &frame, &[], Hold::Sure, w, h).is_none());
    assert!(color_line(&sc.outline, &sc.prior, &RgbImage::borrowed(0, 0, &[]), &[], Hold::Sure, w, h).is_none());
    let other = vec![[0.5f32; 3]; 300 * 50];
    assert!(color_line(&sc.outline, &sc.prior, &RgbImage::borrowed(300, 50, &other), &[], Hold::Sure, w, h).is_none());
}

#[test]
fn a_pixel_on_the_line_projects_to_its_share() {
    let (sky, not) = ([0.4, 0.5, 0.8], [0.05, 0.05, 0.02]);
    let mix = |t: f32| [0, 1, 2].map(|c| not[c] + t * (sky[c] - not[c]));
    let (a, off) = project(mix(0.3), sky, not, 1e-6).unwrap();
    assert!((a - 0.3).abs() < 1e-5 && off < 1e-5);
    let (_, off) = project([0.9, 0.9, 0.05], sky, not, 1e-6).unwrap();
    assert!(off > 0.3);
    assert!(project(sky, sky, sky, 1e-6).is_none());
}

/// A blue sky over a brown wall with a soft edge three frame pixels wide between: the matte is
/// all sky above, none below, and along the edge each pixel's share is how much sky it holds.
#[test]
fn a_two_colour_edge_takes_each_pixels_share_of_sky() {
    let (w, h, s) = (64usize, 48usize, 4usize);
    let (fw, fh) = (w * s, h * s);
    let (blue, wall) = ([0.25f32, 0.45, 0.9], [0.2f32, 0.1, 0.05]);
    let edge = fh as f32 / 2.0;
    let share = |y: usize| ((edge - (y as f32 + 0.5)) / 3.0 + 0.5).clamp(0.0, 1.0);
    let linear: Vec<[f32; 3]> = (0..fw * fh).map(|i| std::array::from_fn(|c| wall[c] + share(i / fw) * (blue[c] - wall[c]))).collect();
    let labels: Vec<u8> = (0..w * h).map(|i| if i / w < h / 2 { SKY_CLASS } else { 130 }).collect();
    let sky: Vec<f32> = labels.iter().map(|&l| if l == SKY_CLASS { 0.99 } else { 0.01 }).collect();
    let prior = Prior { width: w, height: h, sky_kept: sky.clone(), sky, labels, sure: 0.999 };
    let outline = prior.labeled_sky();
    let matte = color_line(&outline, &prior, &RgbImage::borrowed(fw, fh, &linear), &[], Hold::None, fw, fh).expect("a matte");
    let x = fw / 2;
    assert!(matte[10 * fw + x] > 0.99 && matte[(fh - 10) * fw + x] < 0.01);
    for y in (edge as usize - 2)..(edge as usize + 2) {
        let got = matte[y * fw + x];
        assert!((got - share(y)).abs() < 0.2, "row {y}: {got} for a share of {}", share(y));
    }
}

#[test]
fn erosion_keeps_the_frames_edge_and_dilation_grows() {
    let (w, h) = (9usize, 7usize);
    let mask: Vec<bool> = (0..w * h).map(|i| i % w < 4).collect();
    let eroded = erode(&mask, w, h, 1);
    assert!(eroded[3 * w] && eroded[3 * w + 2] && !eroded[3 * w + 3], "the left edge stays, the right shrinks");
    let grown = dilate(&mask, w, h, 2);
    assert!(grown[3 * w + 5] && !grown[3 * w + 6]);
}
