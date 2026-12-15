//! Ported from Greycard's `crates/greycard-ai/src/landscape.rs` tests (GPL-3.0-or-later).

use li_matte::RgbImage;

use super::*;
use crate::sky::{CLASSES, Logits, MASK_SIDE, QUERIES, labeled};

type Region<'a> = &'a dyn Fn(usize, usize) -> bool;

/// Logits for a list of queries: (class, class probability, mask region on the 160 grid), every
/// other query "no object".
fn logits_of(queries: &[(usize, f32, Region)]) -> Logits {
    let mut class = vec![0.0f32; QUERIES * CLASSES];
    let mut masks = vec![-10.0f32; QUERIES * MASK_SIDE * MASK_SIDE];
    for q in 0..QUERIES {
        class[q * CLASSES + CLASSES - 1] = 20.0;
    }
    for (q, (c, p, region)) in queries.iter().enumerate() {
        let row = &mut class[q * CLASSES..(q + 1) * CLASSES];
        row.fill(0.0);
        // One class at L, 133 at 0: p = e^L / (e^L + 133).
        row[*c] = (p * 133.0 / (1.0 - p)).ln();
        for i in 0..MASK_SIDE * MASK_SIDE {
            if region(i % MASK_SIDE, i / MASK_SIDE) {
                masks[q * MASK_SIDE * MASK_SIDE + i] = 10.0;
            }
        }
    }
    Logits { class, masks }
}

const SEA: usize = 103;
const MOUNTAIN: usize = 124;

/// A coast: sky at the top, a mountain, then the sea, the sea's query `sea` sure.
fn coast(sea: f32) -> Scene {
    let logits = logits_of(&[(SKY_CLASS as usize, 0.999, &|_, y| y < 40), (MOUNTAIN, 0.97, &|_, y| (40..80).contains(&y)), (SEA, sea, &|_, y| y >= 80)]);
    Scene::of(labeled(&logits, (640, 640), 320, 320))
}

#[test]
fn every_part_is_measured_from_the_one_labelling() {
    let scene = coast(0.9);
    let water = scene.measure(Part::Water);
    assert!((water.area - 0.5).abs() < 0.02 && (water.mean - 0.9).abs() < 1e-3 && water.core > 0.4, "{water:?}");
    let mountain = scene.measure(Part::Mountain);
    assert!((mountain.area - 0.25).abs() < 0.02 && (mountain.mean - 0.97).abs() < 1e-3, "{mountain:?}");
    assert_eq!(scene.measure(Part::Building), Measure::default());
    assert_eq!(scene.gate(Part::Building), Err(Why::Absent));
    assert_eq!(scene.gate(Part::Water), Ok(()));
}

#[test]
fn the_offer_is_what_passes_its_gate_largest_first() {
    let offers = coast(0.9).offers();
    let classes: Vec<Class> = offers.iter().map(|o| o.class).collect();
    assert_eq!(classes, [Class::Part(Part::Water), Class::Part(Part::Mountain), Class::Sky]);
    assert!(offers.windows(2).all(|w| w[0].share >= w[1].share));
    assert!(!coast(0.8).offers().iter().any(|o| o.class == Class::Part(Part::Water)), "a sea under its bar is not offered");
}

#[test]
fn a_part_under_its_bar_is_not_there() {
    let scene = coast(0.8);
    assert!(matches!(scene.gate(Part::Water), Err(Why::Unsure(m)) if (m - 0.8).abs() < 1e-3));
    assert_eq!(gate(Part::Foliage, Measure { area: 0.3, mean: 0.95, core: 0.001 }), Err(Why::NoCore(0.001)));
}

#[test]
fn the_matte_reads_the_part_as_its_sky() {
    let scene = coast(0.9);
    let as_sky = scene.as_sky(Part::Water);
    let (w, h) = (as_sky.width, as_sky.height);
    assert_eq!(as_sky.labels[(h - 10) * w + 10], SKY_CLASS);
    assert_eq!(as_sky.labels[10 * w + 10], 202, "the real sky is moved out of the way");
    assert!(as_sky.sky[(h - 10) * w + 10] > 0.9 && as_sky.sky[10 * w + 10] < 0.1);
}

#[test]
fn a_part_is_known_by_its_stored_key() {
    for part in Part::ALL {
        assert_eq!(Part::of_key(part.key()), Some(part));
    }
    assert_eq!(Part::of_key("sky"), None);
}

#[test]
fn a_class_is_known_by_its_stored_key_and_named() {
    for class in std::iter::once(Class::Sky).chain(Part::ALL.map(Class::Part)) {
        assert_eq!(Class::of_key(class.key()), Some(class));
        assert_eq!(label_of(class.key()), Some(class.label()));
    }
    assert_eq!((Class::Sky.label(), Class::Part(Part::Water).label()), ("Sky", "Water"));
    assert_eq!(Class::of_key("cloud"), None);
}

/// A canopy under a sky with gaps of sky between its branches: Foliage alone takes the gaps, cut
/// by the found sky it gives them up and keeps the branches, and the two never sum over one.
#[test]
fn foliage_is_cut_by_the_found_sky() {
    let logits = logits_of(&[(SKY_CLASS as usize, 0.999, &|_, y| y < 40), (TREE_CLASS as usize, 0.99, &|_, y| y >= 40)]);
    let (w, h) = (320usize, 320usize);
    let scene = Scene::of(labeled(&logits, (640, 640), w, h));
    let gap = |x: usize| (x / 6).is_multiple_of(2);
    let linear: Vec<[f32; 3]> = (0..w * h).map(|i| if i / w < 80 || (i / w < 200 && gap(i % w)) { [0.3, 0.45, 0.8] } else { [0.03, 0.04, 0.02] }).collect();
    let preview: Vec<[f32; 3]> = linear.iter().map(|p| p.map(|v| li_color::transfer::linear_to_srgb(v) * 255.0)).collect();
    let linear = RgbImage::borrowed(w, h, &linear);
    let frame = Frame { preview: &preview, linear: &linear };
    let sky = sky::find(&scene.prior, &frame, &[], None, (w, h)).expect("the sky is found");
    let mean = |m: &[f32], gaps: bool| {
        let v: Vec<f32> = (90..110).flat_map(|y| (20..300).filter(|x| x % 6 >= 2 && x % 6 <= 3 && gap(*x) == gaps).map(move |x| m[y * w + x])).collect();
        v.iter().sum::<f32>() / v.len() as f32
    };
    let whole = find(&scene, Part::Foliage, &frame, (w, h), None).expect("the canopy is there");
    assert!(mean(&whole, true) > 0.9, "uncut, the gaps are foliage");
    let cut = find(&scene, Part::Foliage, &frame, (w, h), Some(&sky)).expect("the canopy is there");
    assert!(mean(&cut, true) < 0.3, "the gaps cut: {}", mean(&cut, true));
    assert!(mean(&cut, false) > 0.7, "the branches kept: {}", mean(&cut, false));
    assert!(cut.iter().zip(&sky).all(|(c, s)| c + s <= 1.0 + 1e-6));
}
