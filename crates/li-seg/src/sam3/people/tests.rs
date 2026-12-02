//! Ported from Greycard's `crates/greycard-ai/src/sam3.rs` and
//! `crates/greycard-engine/src/ai/parts.rs` tests (GPL-3.0-or-later, see `docs/PORTS.md`), on
//! synthetic pictures and masks.

use super::*;

/// A `MASK` square mask of `inside` within the rectangle `r` (fractions), nearly nought elsewhere.
fn rect_mask(r: [f32; 4], inside: f32) -> Vec<f32> {
    (0..MASK * MASK)
        .map(|i| {
            let (u, v) = ((i % MASK) as f32 / MASK as f32, (i / MASK) as f32 / MASK as f32);
            if (r[0]..r[2]).contains(&u) && (r[1]..r[3]).contains(&v) { inside } else { 0.02 }
        })
        .collect()
}

/// A `person` instance: its box, and a mask of `inside` within `r`.
fn body(bbox: [f32; 4], r: [f32; 4], inside: f32) -> Instance {
    Instance { score: 0.9, bbox, mask: rect_mask(r, inside) }
}

fn face(bbox: [f32; 4], score: f32) -> Instance {
    Instance { score, bbox, mask: box_mask(bbox) }
}

/// Two people on grey, 400 square: skin heads over a red top (left) and a green one (right); and
/// their face boxes.
fn two_people() -> (Vec<u8>, [[f32; 4]; 2]) {
    let (w, h) = (400usize, 400usize);
    let mut data = vec![128u8; w * h * 3];
    for (left, top_color) in [(60usize, [200u8, 30, 40]), (260, [40, 160, 60])] {
        for y in 40..380 {
            for x in left..left + 80 {
                let c = if y < 100 { [220, 180, 150] } else { top_color };
                data[(y * w + x) * 3..(y * w + x) * 3 + 3].copy_from_slice(&c);
            }
        }
    }
    (data, [[0.2, 0.1, 0.3, 0.25], [0.7, 0.1, 0.8, 0.25]])
}

fn sig(top: [f32; 3], size: f32) -> Signature {
    let band = |mean: [f32; 3]| Band { mean, std: [5.0, 3.0, 3.0], fill: 0.6 };
    Signature::colors([band([60.0, 15.0, 20.0]), band(top), band([30.0, 5.0, -30.0])], size).unwrap()
}

/// `s` with only the bands `keep` says.
fn only(s: &Signature, keep: [bool; 3]) -> Signature {
    let mut b = s.bands().unwrap();
    for (band, k) in b.iter_mut().zip(keep) {
        if !k {
            *band = Band::default();
        }
    }
    Signature::colors(b, s.size().unwrap()).unwrap()
}

#[test]
fn lab_is_cielab_under_d65() {
    let close = |a: [f32; 3], b: [f32; 3]| a.iter().zip(&b).all(|(x, y)| (x - y).abs() < 0.05);
    assert!(close(lab([255, 255, 255]), [100.0, 0.0, 0.0]));
    assert!(close(lab([0, 0, 0]), [0.0, 0.0, 0.0]));
    assert!(close(lab([255, 0, 0]), [53.24, 80.09, 67.20]), "{:?}", lab([255, 0, 0]));
    assert!(close(lab([0, 0, 255]), [32.30, 79.19, -107.86]));
    assert!(close(lab([128, 128, 128]), [53.59, 0.0, 0.0]));
}

/// A figure on grey, in face heights (60 px) from the face's top: a face of skin 30 wide, a red
/// top 60 wide from 1.25 to 3.5 faces down, blue trousers from 4 to 7, at (`left`, `top`) on a
/// `w × h` picture; its mask on SAM 3's grid, and the face's box in fractions.
fn figure(w: usize, h: usize, left: usize, top: usize) -> (Vec<u8>, Vec<f32>, [f32; 4]) {
    let mut data = vec![128u8; w * h * 3];
    let parts: [(usize, usize, usize, usize, [u8; 3]); 3] =
        [(15, 45, 0, 60, [220, 180, 150]), (0, 60, 75, 210, [200, 30, 40]), (0, 60, 240, 420, [30, 50, 160])];
    let mut boxes = Vec::new();
    for (x0, x1, y0, y1, c) in parts {
        for y in (top + y0..top + y1).filter(|&y| y < h) {
            for x in left + x0..left + x1 {
                data[(y * w + x) * 3..(y * w + x) * 3 + 3].copy_from_slice(&c);
            }
        }
        boxes.push([(left + x0) as f32 / w as f32, (top + y0) as f32 / h as f32, (left + x1) as f32 / w as f32, (top + y1) as f32 / h as f32]);
    }
    let mask = (0..MASK * MASK)
        .map(|i| {
            let (u, v) = (((i % MASK) as f32 + 0.5) / MASK as f32, ((i / MASK) as f32 + 0.5) / MASK as f32);
            if boxes.iter().any(|b| (b[0]..b[2]).contains(&u) && (b[1]..b[3]).contains(&v)) { 1.0 } else { 0.0 }
        })
        .collect();
    let face = [(left + 15) as f32 / w as f32, top as f32 / h as f32, (left + 45) as f32 / w as f32, (top + 60) as f32 / h as f32];
    (data, mask, face)
}

#[test]
fn the_signature_reads_three_bands_from_the_face_down() {
    let (img, body, face) = figure(400, 500, 100, 50);
    let s = signature(&img, (400, 500), &body, face);
    assert_eq!(s.kind(), &SignatureKind::Colors1);
    let bands = s.bands().unwrap();
    // (the mask comes from SAM 3's grid, so a band's edge rows are a cell off at most)
    let close = |a: [f32; 3], b: [u8; 3]| a.iter().zip(lab(b)).all(|(x, y)| (x - y).abs() < 2.0);
    assert!(close(bands[0].mean, [220, 180, 150]), "{:?}", bands[0]);
    assert!(close(bands[1].mean, [200, 30, 40]), "{:?}", bands[1]);
    assert!(close(bands[2].mean, [30, 50, 160]), "{:?}", bands[2]);
    // The same figure, moved: the same person.
    let (moved, body2, face2) = figure(400, 500, 250, 20);
    let s2 = signature(&moved, (400, 500), &body2, face2);
    assert!(distance(&s, &s2).unwrap() < 1.0, "{:?}", distance(&s, &s2));
    // Framed at the waist: the trousers are not there, and nothing else changes much.
    let (cut, body3, face3) = figure(400, 300, 100, 50);
    let b3 = signature(&cut, (400, 300), &body3, face3).bands().unwrap();
    assert!(b3[0].is_there() && b3[1].is_there() && !b3[2].is_there(), "{b3:?}");
    // Nobody: no band, and nothing to compare.
    let empty = signature(&img, (400, 500), &vec![0.0; MASK * MASK], face);
    assert_eq!(empty.bands().unwrap(), [Band::default(); 3]);
    assert_eq!(distance(&s, &empty), None);
    // A box that is not finite: a signature compared with nothing.
    let nan = signature(&img, (400, 500), &body, [f32::NAN, 0.1, 0.2, 0.2]);
    assert!(nan.values().iter().all(|v| v.is_finite()));
    assert_eq!(distance(&nan, &nan), None);
}

#[test]
fn a_signature_of_a_later_kind_is_kept_and_never_compared() {
    let s = sig([45.0, 60.0, 40.0], 0.05);
    assert_eq!(Some(s.values().len()), SignatureKind::Colors1.count());
    assert_eq!(Signature::new(s.kind().clone(), s.values().to_vec()).as_ref(), Some(&s));
    assert_eq!(Signature::new(SignatureKind::Colors1, vec![0.0; 5]), None);
    assert_eq!(Signature::new(SignatureKind::Colors1, vec![f32::NAN; 22]), None);
    let later = Signature::new(SignatureKind::from_name("face-location-1"), vec![0.25, -3.5]).unwrap();
    assert_eq!(later.kind().name(), "face-location-1");
    assert_eq!((distance(&later, &later), distance(&s, &later)), (None, None));
    assert_eq!(choose(&later, [0.3, 0.2], &[(s.clone(), [0.3, 0.2])]), Choice::Ask { guess: None });
}

#[test]
fn the_match_decides_alone_only_where_it_can() {
    let red = sig([45.0, 60.0, 40.0], 0.05);
    let white = sig([90.0, 0.0, 2.0], 0.05);
    let green = sig([50.0, -40.0, 30.0], 0.05);
    // On the photo it was made on: the person picked, however many people; two alike, the place.
    assert_eq!(choose(&red, [0.3, 0.2], &[(white.clone(), [0.7, 0.2]), (red.clone(), [0.3, 0.2])]), Choice::Person(1, 0.0));
    assert_eq!(choose(&red, [0.3, 0.2], &[(red.clone(), [0.7, 0.2]), (red.clone(), [0.31, 0.21])]), Choice::Person(1, 0.0));
    // Another photo of one person: them within the bound, else nobody.
    let red_again = sig([48.0, 57.0, 38.0], 0.055);
    let d = distance(&red, &red_again).unwrap();
    assert!(!same_render(&red, &red_again) && d < 4.0, "{d}");
    assert_eq!(choose(&red, [0.3, 0.2], &[(red_again.clone(), [0.7, 0.2])]), Choice::Person(0, d));
    assert_eq!(choose(&red, [0.3, 0.2], &[(green.clone(), [0.3, 0.2])]), Choice::Nobody);
    assert_eq!(choose(&red, [0.3, 0.2], &[]), Choice::Nobody);
    // Another photo of two: always asked, the clear nearest as the guess; two alike, none.
    assert_eq!(choose(&red, [0.3, 0.2], &[(green.clone(), [0.3, 0.2]), (red_again.clone(), [0.7, 0.2])]), Choice::Ask { guess: Some(1) });
    let red_too = sig([47.0, 58.0, 39.0], 0.055);
    assert_eq!(choose(&red, [0.3, 0.2], &[(red_again.clone(), [0.7, 0.2]), (red_too, [0.3, 0.2])]), Choice::Ask { guess: None });
    // Someone who cannot be compared is unknown, not far.
    let head_only = only(&green, [true, false, false]);
    assert_eq!(distance(&red, &head_only), None);
    assert_eq!(choose(&red, [0.3, 0.2], &[(red_again, [0.7, 0.2]), (head_only.clone(), [0.3, 0.2])]), Choice::Ask { guess: None });
    assert_eq!(choose(&red, [0.3, 0.2], &[(head_only, [0.3, 0.2])]), Choice::Ask { guess: None });
    // The upper band alone is enough to compare; the head alone or the lower alone is not.
    assert!(distance(&red, &only(&white, [false, true, false])).is_some());
    assert_eq!(distance(&red, &only(&white, [false, false, true])), None);
}

#[test]
fn faces_pair_with_the_body_whose_mask_holds_them() {
    // An adult holding a baby: the adult's mask covers the baby too; the smaller box wins the tie.
    let adult = body([0.3, 0.1, 0.8, 1.0], [0.3, 0.1, 0.8, 1.0], 0.97);
    let baby = body([0.5, 0.5, 0.65, 0.7], [0.5, 0.5, 0.65, 0.7], 0.965);
    let (adult_face, baby_face) = ([0.42, 0.15, 0.5, 0.25], [0.55, 0.52, 0.6, 0.58]);
    assert_eq!(pair(&[adult_face, baby_face], &[&adult, &baby]), vec![Some(0), Some(1)]);
    assert_eq!(pair(&[baby_face, adult_face], &[&adult, &baby]), vec![Some(1), Some(0)]);
    // A clearly higher mask wins over a smaller box.
    let faint = body([0.5, 0.5, 0.65, 0.7], [0.5, 0.5, 0.65, 0.7], 0.6);
    assert_eq!(pair(&[baby_face], &[&adult, &faint]), vec![Some(0)]);
    // Two faces, one body: the better face has it, the other none.
    let other_face = [0.65, 0.3, 0.72, 0.4];
    assert_eq!(pair(&[adult_face, other_face], &[&adult]), vec![Some(0), None]);
    // A body whose box holds the face but whose mask does not.
    let beside = body([0.0, 0.0, 1.0, 1.0], [0.0, 0.0, 0.3, 1.0], 0.95);
    assert_eq!(pair(&[adult_face], &[&beside]), vec![None]);
}

/// The people on the two-person picture with `bodies`, and the `person` phrase asked of each.
fn whole_people(bodies: Vec<Instance>) -> (Vec<Person>, Vec<Vec<f32>>) {
    let (img, faces) = two_people();
    let faces = vec![face(faces[0], 0.9), face(faces[1], 0.85)];
    let over: Vec<&Instance> = bodies.iter().collect();
    let everyone = people(&faces, &over, &img, (400, 400));
    let each = everyone.iter().map(|who| kept(PERSON, &bodies, &faces, &over, &everyone, who)).collect();
    (everyone, each)
}

#[test]
fn a_whole_person_is_their_own_body_or_their_share_of_a_merged_one() {
    let a = body([0.15, 0.05, 0.35, 0.95], [0.15, 0.05, 0.35, 0.95], 0.95);
    let b = body([0.65, 0.05, 0.85, 0.95], [0.65, 0.05, 0.85, 0.95], 0.95);
    let (everyone, each) = whole_people(vec![a, b]);
    assert!(everyone.iter().all(|p| p.body.is_some()));
    for (m, (mine, theirs)) in each.iter().zip([(0.25, 0.75), (0.75, 0.25)]) {
        for y in [0.1, 0.5, 0.9] {
            assert!(value_at(m, [mine, y]) > 0.8 && value_at(m, [theirs, y]) < 0.1, "{mine}, {y}");
        }
    }
    // One body SAM merged over both: each their own side of it.
    let (_, each) = whole_people(vec![body([0.1, 0.05, 0.9, 0.95], [0.1, 0.05, 0.9, 0.95], 0.95)]);
    assert!(value_at(&each[0], [0.25, 0.5]) > 0.8 && value_at(&each[0], [0.75, 0.5]) < 0.1);
    assert!(value_at(&each[1], [0.75, 0.5]) > 0.8 && value_at(&each[1], [0.25, 0.5]) < 0.1);
    // The second's head is all SAM saw: their face.
    let (everyone, each) = whole_people(vec![body([0.15, 0.05, 0.35, 0.95], [0.15, 0.05, 0.35, 0.95], 0.95)]);
    assert!(everyone[1].body.is_none());
    assert!(value_at(&each[1], [0.75, 0.17]) > 0.8 && value_at(&each[1], [0.75, 0.5]) < 0.1 && value_at(&each[1], [0.25, 0.5]) < 0.1);
}

#[test]
fn a_part_of_one_person_keeps_to_them() {
    let (img, boxes) = two_people();
    let faces = vec![face(boxes[0], 0.9), face(boxes[1], 0.85)];
    let mut bodies = vec![body([0.15, 0.05, 0.35, 0.95], [0.15, 0.05, 0.35, 0.95], 0.95), body([0.65, 0.05, 0.85, 0.95], [0.65, 0.05, 0.85, 0.95], 0.95)];
    let over: Vec<&Instance> = bodies.iter().collect();
    let everyone = people(&faces, &over, &img, (400, 400));
    // Each one's top, and a top found over both of them.
    let tops = vec![
        body([0.15, 0.25, 0.35, 0.95], [0.15, 0.25, 0.35, 0.95], 0.9),
        body([0.65, 0.25, 0.85, 0.95], [0.65, 0.25, 0.85, 0.95], 0.9),
    ];
    let first = kept("upper body clothing", &tops, &faces, &over, &everyone, &everyone[0]);
    assert!(value_at(&first, [0.25, 0.5]) > 0.8 && value_at(&first, [0.75, 0.5]) < 0.1);
    let second = kept("upper body clothing", &tops, &faces, &over, &everyone, &everyone[1]);
    assert!(value_at(&second, [0.75, 0.5]) > 0.8 && value_at(&second, [0.25, 0.5]) < 0.1);
    // A face no body went with: what reaches into the region under their face is theirs.
    bodies.truncate(1);
    let over: Vec<&Instance> = bodies.iter().collect();
    let everyone = people(&faces, &over, &img, (400, 400));
    let second = kept("upper body clothing", &tops, &faces, &over, &everyone, &everyone[1]);
    assert!(value_at(&second, [0.75, 0.5]) > 0.8 && value_at(&second, [0.25, 0.5]) < 0.1);
}

#[test]
fn a_click_picks_the_face_then_the_body_under_it() {
    let (img, boxes) = two_people();
    let faces = vec![face(boxes[0], 0.9), face(boxes[1], 0.85)];
    let bodies = [body([0.15, 0.05, 0.35, 0.95], [0.15, 0.05, 0.35, 0.95], 0.95)];
    let everyone = people(&faces, &bodies.iter().collect::<Vec<_>>(), &img, (400, 400));
    assert_eq!(picked(&everyone, [0.75, 0.15]), Some(1), "on the face");
    assert_eq!(picked(&everyone, [0.25, 0.8]), Some(0), "on the body");
    assert_eq!(picked(&everyone, [0.75, 0.8]), None, "no body went with the second face");
    assert_eq!(picked(&everyone, [1.5, 0.5]), None);
    // Where a face's centre is, within about its width.
    assert_eq!(at_face(&everyone, everyone[1].at), Some(1));
    assert_eq!(at_face(&everyone, [0.5, 0.5]), None);
}

#[test]
fn a_part_settles_on_its_own_photo_and_asks_elsewhere() {
    let (img, boxes) = two_people();
    let faces = vec![face(boxes[0], 0.9), face(boxes[1], 0.85)];
    let bodies = [body([0.15, 0.05, 0.35, 0.95], [0.15, 0.05, 0.35, 0.95], 0.95), body([0.65, 0.05, 0.85, 0.95], [0.65, 0.05, 0.85, 0.95], 0.95)];
    let everyone = people(&faces, &bodies.iter().collect::<Vec<_>>(), &img, (400, 400));
    let second = &everyone[1];
    // A fresh pick (no signature yet) on its own photo: the face at its place.
    assert_eq!(settle(None, second.at, true, &everyone), Choice::Person(1, 0.0));
    // Picked here with their signature: them, however the faces are listed.
    assert_eq!(settle(Some(&second.signature), second.at, true, &everyone), Choice::Person(1, 0.0));
    // Pasted onto another photo of the same two: the same render, so decided alone.
    assert_eq!(decided(settle(Some(&second.signature), second.at, false, &everyone), 2), Ok(1));
    // Onto a photo of someone else alone: asked as made for someone else; of no one: nobody.
    let stranger = people(&faces[..1], &[&bodies[0]], &vec![60u8; 400 * 400 * 3], (400, 400));
    let other = sig([90.0, 0.0, 2.0], 0.05);
    assert_eq!(decided(settle(Some(&other), second.at, false, &stranger), 1), Err(Unresolved::Ask { guess: None, someone_else: true }));
    assert_eq!(decided(settle(Some(&other), second.at, false, &[]), 0), Err(Unresolved::Nobody));
    // On its own photo, its face read apart from it now: asked, that face the guess.
    assert_eq!(settle(Some(&other), second.at, true, &everyone), Choice::Ask { guess: Some(1) });
}

#[test]
fn use_on_all_takes_the_guess_only_where_the_place_agrees() {
    assert_eq!(taken(Choice::Person(0, 2.0), None, false), Some(0));
    assert_eq!(taken(Choice::Person(0, 2.0), None, true), None, "picked out of a group: the place must agree");
    assert_eq!(taken(Choice::Person(0, 2.0), Some(0), true), Some(0));
    assert_eq!(taken(Choice::Ask { guess: Some(1) }, Some(1), true), Some(1));
    assert_eq!(taken(Choice::Ask { guess: Some(1) }, Some(0), true), None);
    assert_eq!(taken(Choice::Nobody, Some(0), false), None);
}
