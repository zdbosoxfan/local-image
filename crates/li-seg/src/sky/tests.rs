//! Ported from Greycard's `crates/greycard-ai/src/sky.rs` tests (GPL-3.0-or-later).

use super::*;

#[test]
fn logits_that_are_not_finite_or_of_another_shape_are_refused() {
    let class = || vec![0.5; QUERIES * CLASSES];
    let masks = || vec![-1.0; QUERIES * MASK_SIDE * MASK_SIDE];
    assert!(Logits::checked(class(), masks()).is_ok());
    let mut nan = class();
    nan[7] = f32::NAN;
    assert!(Logits::checked(nan, masks()).is_err());
    let mut inf = masks();
    inf[QUERIES * MASK_SIDE * MASK_SIDE - 1] = f32::INFINITY;
    assert!(Logits::checked(class(), inf).is_err());
    assert!(Logits::checked(vec![0.5; 10], masks()).is_err());
}

/// A prior of `w` × `h` from a soft sky map, labelled sky where it is over a half, tree where not.
fn prior_of(w: usize, h: usize, sky: impl Fn(usize, usize) -> f32) -> Prior {
    let map: Vec<f32> = (0..w * h).map(|i| sky(i % w, i / w)).collect();
    let labels = map.iter().map(|&p| if p > 0.5 { SKY_CLASS } else { 116 }).collect();
    Prior { width: w, height: h, sky_kept: map.clone(), sky: map, labels, sure: 0.999 }
}

/// A gradient sky over a dark block: sure of the top third, sure of the block, unsure between.
fn sky_over_block(w: usize, h: usize) -> Prior {
    prior_of(w, h, |_, y| {
        let t = y as f32 / h as f32;
        if t < 0.33 {
            0.95
        } else if t < 0.4 {
            0.95 - (t - 0.33) / 0.07 * 0.9
        } else {
            0.02
        }
    })
}

/// Logits for a picture split at `split` of its height: query 0 says sky above (its sky logit
/// `sky_class`), query 1 building below, the rest say nothing.
fn logits_split(content: (usize, usize), split: f32, sky_class: f32) -> Logits {
    let mut class = vec![-10.0f32; QUERIES * CLASSES];
    for q in 0..QUERIES {
        class[q * CLASSES + CLASSES - 1] = 10.0;
    }
    class[SKY_CLASS as usize] = sky_class;
    class[CLASSES - 1] = -10.0;
    class[CLASSES + 130] = 10.0;
    class[2 * CLASSES - 1] = -10.0;
    let mut masks = vec![-20.0f32; QUERIES * MASK_SIDE * MASK_SIDE];
    let mh = content.1 as f32 * MASK_SIDE as f32 / SIZE as f32;
    for y in 0..MASK_SIDE {
        let above = (y as f32 + 0.5) < split * mh;
        for x in 0..MASK_SIDE {
            masks[y * MASK_SIDE + x] = if above { 20.0 } else { -20.0 };
            masks[MASK_SIDE * MASK_SIDE + y * MASK_SIDE + x] = if above { -20.0 } else { 20.0 };
        }
    }
    Logits { class, masks }
}

fn flat(w: usize, h: usize, v: f32) -> Vec<[f32; 3]> {
    vec![[v; 3]; w * h]
}

#[test]
fn the_letterbox_keeps_the_aspect_and_pads_with_black() {
    let boxed = letterbox(&flat(400, 200, 255.0), 400, 200);
    assert_eq!((boxed.width, boxed.height), (640, 320));
    let white = (1.0 - MEAN[0]) / STD[0];
    let black = -MEAN[0] / STD[0];
    assert!((boxed.planes[100 * SIZE + 100] - white).abs() < 1e-5);
    assert!((boxed.planes[500 * SIZE + 100] - black).abs() < 1e-5);
    let tall = letterbox(&flat(300, 600, 0.0), 300, 600);
    assert_eq!((tall.width, tall.height), (320, 640));
}

#[test]
fn the_resize_averages_rather_than_aliases() {
    let checker: Vec<[f32; 3]> = (0..64 * 64).map(|i| if (i % 64 + i / 64) % 2 == 0 { [255.0; 3] } else { [0.0; 3] }).collect();
    let out = resize_triangle(&checker, 64, 64, 16, 16);
    assert!(out.iter().all(|v| (v[0] - 127.5).abs() < 20.0), "{:?}", &out[..3]);
    let out = resize_triangle(&flat(30, 20, 80.0), 30, 20, 13, 7);
    assert!(out.iter().all(|v| v.iter().all(|c| (c - 80.0).abs() < 1e-3)));
}

#[test]
fn the_labelling_rule_gives_each_pixel_its_query() {
    let logits = logits_split((640, 427), 0.4, 10.0);
    let l = labeled(&logits, (640, 427), 300, 200);
    let prior = &l.prior;
    assert_eq!((prior.width, prior.height), (300, 200));
    assert!(prior.is_sky(20 * 300 + 150));
    assert_eq!(prior.labels[150 * 300 + 150], 130);
    assert!(prior.sky[20 * 300 + 150] > 0.99);
    assert!(prior.sky[150 * 300 + 150] < 0.01);
    assert!((prior.sky_area() - 0.4).abs() < 0.03, "{}", prior.sky_area());
    assert!(prior.sure > 0.999, "{}", prior.sure);
    assert_eq!(l.work, (300, 200), "a small picture is labelled at its own size");
}

/// A query the model is not sure of labels nothing, adds nothing to the soft map, and the gate
/// says so.
#[test]
fn an_unsure_query_labels_nothing() {
    let mut logits = logits_split((640, 640), 1.0, 0.0);
    logits.class[CLASSES - 1] = 0.0;
    let prior = labeled(&logits, (640, 640), 64, 64).prior;
    assert!(prior.labels.iter().all(|&l| l == UNLABELED));
    assert!(prior.sky.iter().all(|&p| p < 0.01), "{}", prior.sky[0]);
    assert_eq!(prior.sure, 0.0);
    assert_eq!(gate(&prior), Err(NoSky::Unsure(0.0)));
}

/// A sky query kept but under 98% sure labels its pixels a doubt, not sky.
#[test]
fn a_kept_sky_the_model_is_unsure_of_is_a_doubt() {
    let mut logits = logits_split((640, 640), 0.5, 10.0);
    // sky 0.9 against no-object: kept, not sure
    logits.class[CLASSES - 1] = 10.0 - 9.0f32.ln();
    let prior = labeled(&logits, (640, 640), 64, 64).prior;
    assert_eq!(prior.labels[5 * 64 + 32], DOUBT);
    assert!((prior.sure - 0.9).abs() < 0.01, "{}", prior.sure);
    assert!(matches!(gate(&prior), Err(NoSky::Unsure(_))));
}

#[test]
fn the_gate_passes_a_sky_over_a_block_and_refuses_what_is_no_sky() {
    assert_eq!(gate(&sky_over_block(300, 200)), Ok(()));
    assert_eq!(gate(&prior_of(300, 200, |_, _| 0.03)), Err(NoSky::NoCore(0.0)));
    // sure sky, but a speck in the middle: no core survives the erosion, too small, or away
    // from the frame's edges
    assert!(gate(&prior_of(300, 200, |x, y| if (140..150).contains(&x) && (90..100).contains(&y) { 0.99 } else { 0.02 })).is_err());
    let island = prior_of(300, 200, |x, y| if (100..200).contains(&x) && (60..140).contains(&y) { 0.99 } else { 0.02 });
    assert_eq!(gate(&island), Err(NoSky::AwayFromEdges));
}

#[test]
fn seeds_sit_inside_the_confident_regions_and_spread() {
    let prior = sky_over_block(600, 400);
    let s = seeds(&prior);
    assert!(!s.positive.is_empty() && s.positive.len() <= MAX_SEEDS);
    assert!(!s.negative.is_empty() && s.negative.len() <= MAX_SEEDS);
    assert!(s.positive.iter().all(|p| p[1] < 0.342 - 0.014), "{:?}", s.positive);
    assert!(s.negative.iter().all(|p| p[1] > 0.396 + 0.014), "{:?}", s.negative);
    let (lo, hi) = s.positive.iter().fold((1.0f32, 0.0f32), |a, p| (a.0.min(p[0]), a.1.max(p[0])));
    assert!(hi - lo > 0.4);
    assert_eq!(seeds(&prior), s, "the same picture, the same seeds");
}

/// A decoder standing in for SAM: whatever `region` says of the preview, at the preview's size.
fn fake_sam(w: usize, h: usize, region: impl Fn(f32, f32) -> bool) -> impl FnMut(&[Prompt]) -> Result<Vec<f32>> {
    move |prompts: &[Prompt]| {
        assert!(matches!(prompts[0], Prompt::Point { positive: true, .. }));
        Ok((0..w * h).map(|i| if region((i % w) as f32 / w as f32, (i / w) as f32 / h as f32) { 1.0 } else { 0.0 }).collect())
    }
}

#[test]
fn the_outline_is_sams_clipped_to_the_prior() {
    let prior = sky_over_block(300, 200);
    let s = seeds(&prior);
    let mut decodes = 0;
    let mut sam = fake_sam(300, 200, |_, v| v < 0.7);
    let mask = outline(&prior, &s, &[], &mut |p: &[Prompt]| {
        decodes += 1;
        sam(p)
    })
    .unwrap();
    assert_eq!(decodes, s.positive.len());
    let grown = 12.0 * 300.0 / REFERENCE;
    for y in 0..200 {
        let v = mask[y * 300 + 150];
        if (y as f32) < 0.3 * 200.0 {
            assert_eq!(v, 1.0, "row {y}");
        }
        if (y as f32) > 0.4 * 200.0 + grown + 1.0 {
            assert_eq!(v, 0.0, "row {y}");
        }
    }
    // SAM finding nothing within the clip: the prior's own labels.
    let mask = outline(&prior, &s, &[], &mut fake_sam(300, 200, |_, v| v > 0.9)).unwrap();
    assert_eq!(mask, prior.labeled_sky());
}

fn frame_parts(w: usize, h: usize) -> (Vec<[f32; 3]>, Vec<[f32; 3]>) {
    let preview: Vec<[f32; 3]> = (0..w * h).map(|i| if i / w < h / 3 { [110.0, 160.0, 235.0] } else { [60.0, 45.0, 30.0] }).collect();
    let linear = preview.iter().map(|p| p.map(|v| li_color::transfer::srgb_to_linear(v / 255.0))).collect();
    (preview, linear)
}

#[test]
fn find_makes_a_matte_on_the_sky_and_never_runs_sam_on_a_frame_without() {
    let (w, h) = (240usize, 160usize);
    let (preview, linear) = frame_parts(w, h);
    let linear = RgbImage::borrowed(w, h, &linear);
    let frame = Frame { preview: &preview, linear: &linear };
    let never: &mut Decode = &mut |_| panic!("SAM on a frame with no sky");
    assert!(matches!(find(&prior_of(w, h, |_, _| 0.04), &frame, &[], Some(never), (w, h)), Err(NoSky::NoCore(_))));
    let prior = prior_of(w, h, |_, y| if y < h / 3 { 0.96 } else { 0.03 });
    let mut sam = fake_sam(w, h, |_, v| v < 0.34);
    let matte = find(&prior, &frame, &[], Some(&mut sam), (w, h)).expect("a sky");
    assert_eq!(matte.len(), w * h);
    assert!(matte[10 * w + 120] > 0.95 && matte[150 * w + 120] < 0.05);
    let matte = find(&prior, &frame, &[], None, (w, h)).expect("a sky without SAM");
    assert!(matte[10 * w + 120] > 0.95 && matte[150 * w + 120] < 0.05);
    // a failing SAM leaves the prior's labels as the outline
    let failing: &mut Decode = &mut |_| anyhow::bail!("no memory");
    assert!(find(&prior, &frame, &[], Some(failing), (w, h)).is_ok());
}

/// A person's positive pick decodes on its own and is kept outside the prior's sky; a negative
/// pick goes with every decode (Greycard's picks).
#[test]
fn picks_add_sky_unclipped_and_negatives_join_every_decode() {
    let prior = sky_over_block(300, 200);
    let s = seeds(&prior);
    let negative = [0.5f32, 0.9f32];
    let picks = [([0.1f32, 0.8f32], true), (negative, false)];
    let mut sam = fake_sam(300, 200, |_, v| v < 0.3);
    let mut pick = fake_sam(300, 200, |u, v| u < 0.2 && v > 0.7);
    let mask = outline(&prior, &s, &picks, &mut |p: &[Prompt]| {
        assert!(p.contains(&Prompt::Point { x: negative[0], y: negative[1], positive: false }), "the negative pick joins {p:?}");
        if p[0] == (Prompt::Point { x: 0.1, y: 0.8, positive: true }) { pick(p) } else { sam(p) }
    })
    .unwrap();
    assert_eq!(mask[10 * 300 + 150], 1.0, "the seeded sky");
    assert_eq!(mask[180 * 300 + 30], 1.0, "the picked part, far outside the prior's sky");
    assert_eq!(mask[180 * 300 + 250], 0.0);
}
