use super::*;
use lightcraft_develop::MaskComponent;
use lightcraft_geom::Rect;

fn frame(w: usize, h: usize) -> Frame {
    Frame::new(w, h, &DevelopSettings::default(), true)
}

#[test]
fn color_range_evaluation_ignores_samples_past_the_limit() {
    let img = RgbFrame::from_fn(2, 2, |_, _| [0.3, 0.2, 0.1]);
    let log_l = img.map(crate::local::log_lum);
    let mut samples = vec![[10.0, 10.0, 10.0]; 64];
    let bounded = shape_alpha(&MaskShape::ColorRange { samples: samples.clone(), refine: 50.0 }, &frame(2, 2), 2, 2, &img, &log_l, 0.0);
    let matching = li_color::perceptual::oklab_from_2020(tonemap_for_select(img.data[0])).map(f64::from);
    samples.push(matching);
    let oversized = shape_alpha(&MaskShape::ColorRange { samples, refine: 50.0 }, &frame(2, 2), 2, 2, &img, &log_l, 0.0);
    assert_eq!(bounded.data, vec![0.0; 4]);
    assert_eq!(oversized.data, bounded.data);
}

/// A mask whose first component is Intersect takes that component as its base selection, as a
/// first Add or Subtract does, instead of rendering empty.
#[test]
fn intersect_first_component_selects_its_shape() {
    let f = frame(100, 100);
    let img = RgbFrame::new(100, 100);
    let l = GrayFrame::new(100, 100);
    let shape = MaskShape::Radial { center: Point::new(0.5, 0.5), rx: 0.2, ry: 0.2, angle: 0.0, feather: 20.0, invert: false };
    let m = Mask { components: vec![MaskComponent { enabled: true, name: None, op: MaskOp::Intersect, invert: false, shape }], ..Default::default() };
    let a = evaluate_one(&m, &f, 100, 100, &img, &l, 0.0);
    assert!(a.get(50, 50) > 0.99 && a.get(5, 5) < 0.01, "intersect first: {} {}", a.get(50, 50), a.get(5, 5));
    let full = Mask {
        components: vec![MaskComponent { enabled: true, name: None, op: MaskOp::Intersect, invert: false, shape: MaskShape::Full }],
        ..Default::default()
    };
    assert_eq!(scalar_alpha(&full), Some(1.0));
}

/// Components that are off are left out of the join: a subtraction after a switched-off
/// first shape has nothing to cut, a live shape after it still adds, and a mask with every
/// component off is not evaluated at all, inverted or not.
#[test]
fn components_that_are_off_are_left_out() {
    let f = frame(100, 100);
    let (img, l) = (RgbFrame::new(100, 100), GrayFrame::new(100, 100));
    let radial = |x| MaskShape::Radial { center: Point::new(x, 0.5), rx: 0.1, ry: 0.1, angle: 0.0, feather: 1.0, invert: false };
    let c = |op, enabled, shape| MaskComponent { enabled, name: None, op, invert: false, shape };
    let m = Mask { components: vec![c(MaskOp::Add, false, MaskShape::Full), c(MaskOp::Subtract, true, radial(0.5))], ..Default::default() };
    assert_eq!(scalar_alpha(&m), None);
    assert!(evaluate_one(&m, &f, 100, 100, &img, &l, 0.0).data.iter().all(|v| *v == 0.0));
    let m = Mask {
        components: vec![c(MaskOp::Add, false, MaskShape::Full), c(MaskOp::Intersect, true, radial(0.3)), c(MaskOp::Add, true, radial(0.7))],
        ..Default::default()
    };
    let a = evaluate_one(&m, &f, 100, 100, &img, &l, 0.0);
    assert!(a.get(30, 50) < 0.01 && a.get(70, 50) > 0.99, "{} {}", a.get(30, 50), a.get(70, 50));
    // a single live Full is still a constant
    let m = Mask { components: vec![c(MaskOp::Add, false, radial(0.5)), c(MaskOp::Add, true, MaskShape::Full)], ..Default::default() };
    assert_eq!(scalar_alpha(&m), Some(1.0));
    let off = Mask { components: vec![c(MaskOp::Add, false, MaskShape::Full)], invert: true, ..Default::default() };
    assert!(off.is_empty_live());
    assert!(evaluate(&[off], &f, 100, 100, &img, &l, 0.0).is_empty());
}

/// A lone live Full after a switched-off shape that subtracts starts from nothing, as the
/// join says, not from full coverage.
#[test]
fn a_lone_live_full_that_subtracts_selects_nothing() {
    let f = frame(20, 20);
    let (img, l) = (RgbFrame::new(20, 20), GrayFrame::new(20, 20));
    let c = |op, enabled| MaskComponent { enabled, name: None, op, invert: false, shape: MaskShape::Full };
    let m = Mask { components: vec![c(MaskOp::Add, false), c(MaskOp::Subtract, true)], ..Default::default() };
    assert_eq!(scalar_alpha(&m), None);
    assert!(evaluate_one(&m, &f, 20, 20, &img, &l, 0.0).data.iter().all(|v| *v == 0.0));
}

/// A shape whose model was declined holds a selection of nothing: no classical estimate.
#[test]
fn a_selection_of_nothing_renders_nothing() {
    let f = frame(20, 20);
    let (img, l) = (RgbFrame::new(20, 20), GrayFrame::new(20, 20));
    for shape in [
        MaskShape::Subject { seg: Some(SegMask::nothing()) },
        MaskShape::Background { seg: Some(SegMask::nothing()) },
        MaskShape::Sky { seg: Some(SegMask::nothing()), hint: vec![], exclude: vec![] },
    ] {
        assert!(shape_alpha(&shape, &f, 20, 20, &img, &l, 0.0).data.iter().all(|v| *v == 0.0), "{shape:?}");
    }
}

/// A people selection renders its stored segmentation; without one, nothing.
#[test]
fn people_render_their_segmentation() {
    let f = frame(40, 40);
    let (img, l) = (RgbFrame::new(40, 40), GrayFrame::new(40, 40));
    let people = |seg| MaskShape::People { person: 0, parts: vec!["hair".into()], seg, pick: None, detail: vec![] };
    let a = shape_alpha(&people(Some(SegMask::from_logits(2, &[8.0, -8.0, 8.0, -8.0]))), &f, 40, 40, &img, &l, 0.0);
    assert!(a.get(5, 20) > 0.99 && a.get(34, 20) < 0.01, "{} {}", a.get(5, 20), a.get(34, 20));
    assert!(shape_alpha(&people(None), &f, 40, 40, &img, &l, 0.0).data.iter().all(|v| *v == 0.0));
}

/// A caller that will not look past its own threshold builds to that threshold, not to the
/// stroke budget, and a result short of the budget is the whole stroke.
#[test]
fn a_stroke_is_built_only_as_far_as_the_caller_will_look() {
    let f = frame(4000, 4000);
    let points: Vec<Point> =
        (0..20).map(|i| if i % 2 == 0 { Point::new(0.02, 0.02 + i as f64 * 0.04) } else { Point::new(0.98, 0.02 + i as f64 * 0.04) }).collect();
    let s = BrushStroke { points, size: 0.002, feather: 50.0, flow: 100.0, density: 100.0, ..Default::default() };
    let whole = brush_dabs(&s, &f, 4000, 4000);
    assert!(whole.dabs.len() > 20_000, "the stroke really is large: {}", whole.dabs.len());
    for max in [1usize, 2, 500, 4097] {
        assert!(brush_dabs_within(&s, &f, 4000, 4000, max).dabs.len() <= max, "{max}");
    }
    assert_eq!(brush_dabs_within(&s, &f, 4000, 4000, whole.dabs.len() + 1000).dabs, whole.dabs);
}

/// Past the shared dab budget a brush mask is reported; strokes that fill it exactly are not
/// over it, one more stroke is.
#[test]
fn an_over_budget_brush_mask_is_reported() {
    let (w, h) = (64, 64);
    let far = BrushStroke { points: vec![Point::new(-4000.0, 0.5), Point::new(4000.0, 0.5)], size: 0.05, ..Default::default() };
    let near = BrushStroke { points: vec![Point::new(0.1, 0.1), Point::new(0.9, 0.9)], size: 0.05, ..Default::default() };
    assert!(!brush_over_budget(std::slice::from_ref(&near), &frame(w, h), w, h));
    assert!(brush_over_budget(&vec![far; 10], &frame(w, h), w, h));
    let stroke = |x: f64| BrushStroke { points: vec![Point::new(0.0, 0.5), Point::new(x, 0.5)], size: 0.05, ..Default::default() };
    let (s, m) = (0..14_000)
        .map(|i| stroke(6.0 + f64::from(i) * 0.001))
        .map(|s| {
            let m = brush_dabs(&s, &frame(w, h), w, h).dabs.len();
            (s, m)
        })
        .find(|(_, m)| *m >= 500 && MAX_STROKE_DABS.is_multiple_of(*m))
        .expect("a stroke whose dabs divide the budget");
    let k = MAX_STROKE_DABS / m;
    assert!(!brush_over_budget(&vec![s.clone(); k], &frame(w, h), w, h), "{k} strokes of {m} dabs fill the budget exactly");
    assert!(brush_over_budget(&vec![s; k + 1], &frame(w, h), w, h), "one more stroke is over it");
}

#[test]
fn the_alpha_planes_a_render_holds_are_bounded_by_their_memory() {
    assert!(max_planes(6000, 4000) as u64 * 6000 * 4000 * 4 <= MAX_ALPHA_BYTES);
    assert_eq!(max_planes(20_000, 20_000), MIN_PLANES);
    assert!(max_planes(1, 1) >= 1000);
    assert!(max_planes(0, 0) >= MIN_PLANES);
}

/// A render keeps the first masks that fit the plane budget; hidden, empty and Full-only masks
/// take no share of it, and a mask past it keeps its layer tools. `check_mask_budget` reports
/// a size at which masks would be left out.
#[test]
fn masks_past_the_plane_budget_are_left_out_and_reported() {
    let src = RgbFrame::from_fn(4, 4, |_, _| [0.2; 3]);
    let info = crate::SourceInfo::default();
    let huge = crate::RenderRequest::fit(20_000, 20_000);
    let mask = |id: u32, shape: MaskShape| Mask {
        id,
        components: vec![MaskComponent { enabled: true, name: None, op: MaskOp::Add, invert: false, shape }],
        adjust: LocalAdjustments { exposure: 0.1, ..Default::default() },
        ..Default::default()
    };
    let linear = || MaskShape::Linear { start: Point::new(0.0, 0.0), end: Point::new(1.0, 0.0) };
    let mut s = DevelopSettings::default();
    s.masks.push(Mask { visible: false, ..mask(100, linear()) });
    s.masks.push(Mask { components: Vec::new(), ..mask(101, linear()) });
    s.masks.push(mask(102, MaskShape::Full));
    s.masks.extend((1..=MIN_PLANES as u32).map(|id| mask(id, linear())));
    assert!(crate::check_mask_budget(&src, &info, &s, &huge).is_ok());
    s.masks.extend((17..=20).map(|id| mask(id, linear())));
    let ids = |s: &DevelopSettings| s.masks.iter().map(|m| m.id).collect::<Vec<_>>();
    let kept: Vec<u32> = [100, 101, 102].into_iter().chain(1..=16).collect();
    assert_eq!(ids(&crate::plan(&src, &info, &s, &huge).settings), kept);
    assert!(crate::check_mask_budget(&src, &info, &s, &huge).unwrap_err().starts_with("20 masks"));
    let small = crate::RenderRequest::fit(64, 64);
    assert_eq!(ids(&crate::plan(&src, &info, &s, &small).settings), ids(&s));
    assert!(crate::check_mask_budget(&src, &info, &s, &small).is_ok());

    // the last one is a layer as well: its tools stay, its imported adjustments don't
    s.masks.last_mut().unwrap().tools.light = Some(lightcraft_develop::Light { exposure: 1.0, ..Default::default() });
    let plan = crate::plan(&src, &info, &s, &huge);
    assert_eq!(ids(&plan.settings), kept.into_iter().chain([20]).collect::<Vec<_>>());
    let last = plan.settings.masks.last().unwrap();
    assert_eq!((&last.tools, last.adjust), (&s.masks.last().unwrap().tools, LocalAdjustments::default()));
}

#[test]
fn hostile_stroke_segments_stay_within_the_dab_budget() {
    let f = frame(100, 100);
    let far = |x: f64| Point::new(x, 0.0);
    let s = BrushStroke { points: vec![far(0.0), far(1e12), far(0.0), far(1e12), far(0.5)], ..Default::default() };
    let d = brush_dabs(&s, &f, 100, 100);
    assert!(d.dabs.len() <= MAX_STROKE_DABS, "{} dabs", d.dabs.len());
    let s = BrushStroke { points: vec![far(0.0), far(f64::INFINITY), far(f64::NAN), far(0.5)], ..Default::default() };
    let d = brush_dabs(&s, &f, 100, 100);
    assert!(d.dabs.iter().all(|p| p.x.is_finite() && p.y.is_finite()), "non-finite points lay nothing");
    assert!(d.dabs.len() <= 3, "{} dabs", d.dabs.len());
}

#[test]
fn subject_matting_follows_a_colour_edge_luminance_cannot_see() {
    for (w, h) in [(96, 64), (384, 256)] {
        let scale = w as f32 / 96.0;
        let truth = GrayFrame::from_fn(w, h, |x, y| {
            let d = ((x as f32 - 48.0 * scale).powi(2) + (y as f32 - 32.0 * scale).powi(2)).sqrt();
            ((23.0 * scale - d) / (6.0 * scale)).clamp(0.0, 1.0)
        });
        // Equal Rec.2020 luminance, different color: grayscale cannot recover this edge.
        let fg = [0.9, 0.2, 0.1];
        let bg = [0.1, 0.2 + 0.8 * 0.2627 / 0.6780, 0.1];
        let img = RgbFrame::from_fn(w, h, |x, y| {
            let a = truth.get(x, y);
            [0, 1, 2].map(|c| a * fg[c] + (1.0 - a) * bg[c])
        });
        let log_l = img.map(crate::local::log_lum);
        let logits: Vec<f32> = (0..w * w)
            .map(|i| {
                let x = i % w;
                let y = ((i / w) as f32 * h as f32 / w as f32).floor() as usize;
                if truth.get(x, y.min(h - 1)) >= 0.5 { 12.0 } else { -12.0 }
            })
            .collect();
        let mask = Mask {
            components: vec![MaskComponent {
                enabled: true,
                name: None,
                op: MaskOp::Add,
                invert: false,
                shape: MaskShape::Subject { seg: Some(SegMask::from_logits(w, &logits)) },
            }],
            refine: 100.0,
            ..Default::default()
        };
        let frame = frame(w, h);
        let raw = evaluate_one(&Mask { refine: 0.0, ..mask.clone() }, &frame, w, h, &img, &log_l, 0.0);
        // the same mask refined by a luminance-guided filter, which cannot see this edge
        let luminance_guided = guided_cross(&log_l, &raw, 0.04 * w as f32, 0.02);
        let after = evaluate_one(&mask, &frame, w, h, &img, &log_l, 0.0);
        let err = |p: &GrayFrame| p.data.iter().zip(&truth.data).map(|(a, b)| (a - b).abs()).sum::<f32>() / (w * h) as f32;
        let (before, after_err) = (err(&luminance_guided), err(&after));
        assert!(after_err < before * 0.6, "{after_err} vs {before}");
        assert_eq!(after.get(0, 0), raw.get(0, 0));
        assert_eq!(after.get(w / 2, h / 2), raw.get(w / 2, h / 2));
        let inverted = evaluate_one(&Mask { invert: true, ..mask }, &frame, w, h, &img, &log_l, 0.0);
        assert!(inverted.data.iter().zip(&after.data).all(|(a, b)| (a + b - 1.0).abs() < 1e-6));
    }
}

#[test]
fn prompt_detail_patches_follow_the_crop_and_old_masks_load() {
    let mut settings = DevelopSettings::default();
    settings.crop.geometry.rect = lightcraft_geom::Rect::from_center(Point::new(0.75, 0.5), 0.5, 1.0);
    let (w, h) = (80, 40);
    let frame = Frame::new(w, h, &settings, true);
    let img = RgbFrame::new(w, h);
    let log_l = GrayFrame::new(w, h);
    let coarse = SegMask::from_logits(8, &[-12.0; 64]);
    let patch = SegMask::from_logits_in(8, &[12.0; 64], [0.5, 0.0, 0.75, 1.0]);
    let shape = MaskShape::Prompt { text: "test".into(), seg: Some(coarse), detail: vec![patch], edge: 100.0 };
    let a = shape_alpha(&shape, &frame, w, h, &img, &log_l, 0.0);
    assert!(a.get(4, 20) > 0.9 && a.get(75, 20) < 0.1);
    for edge in [-77.3f64, -0.004, 0.0, 13.7, 100.0] {
        let e = (edge / 100.0).clamp(-1.0, 1.0) as f32;
        let gain = if e < 0.0 { 1.0 - 7.0 * e } else { 1.0 };
        assert_eq!(li_matte::refine::edge_gain(edge), gain);
    }
    let mut no_edge = shape.clone();
    if let MaskShape::Prompt { edge, .. } = &mut no_edge {
        *edge = 0.0;
    }
    let b = shape_alpha(&no_edge, &frame, w, h, &img, &log_l, 0.0);
    let expected = li_matte::refine::feather_edge(&b.data, w, h, 100.0, frame_px(&frame, w));
    assert_eq!(a.data, expected);
    let old: Mask = serde_json::from_str(r#"{"id":7,"components":[],"refine":30.0}"#).unwrap();
    assert_eq!(old.refine, 30.0);
    assert_eq!(old.opacity, 100.0);
    assert!(!uses_subject_matting(&old));
    let depth = Mask {
        components: vec![MaskComponent {
            enabled: true,
            name: None,
            op: MaskOp::Add,
            invert: false,
            shape: MaskShape::DepthRange { lo: 0.3, hi: 0.7, feather: 0.1, seg: None },
        }],
        ..Default::default()
    };
    assert!(!uses_subject_matting(&depth));
}

#[test]
fn guided_cross_matches_its_frozen_hash() {
    let (w, h) = (39, 23);
    let mask = GrayFrame::from_fn(w, h, |x, _| if x < 19 { 1.0 } else { 0.0 });
    // A frozen guide plane, so a platform's native log2 cannot change the input.
    let bytes = include_bytes!("../../tests/fixtures/guided-log-guide.f32le");
    assert_eq!(bytes.len(), w * h * 4);
    let guide = GrayFrame { width: w, height: h, data: bytes.as_chunks::<4>().0.iter().map(|v| f32::from_le_bytes(*v)).collect() };
    let q = guided_cross(&guide, &mask, 2.7, 0.02);
    let hash = q.data.iter().fold(0xcbf29ce484222325u64, |h, v| (h ^ u64::from(v.to_bits())).wrapping_mul(0x100000001b3));
    assert_eq!(hash, 9236099489760829479);
    // The guide computed with log2 instead: its hash was recorded on x86-64 Linux, so it runs only there.
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        let guide = GrayFrame::from_fn(w, h, |x, y| (0.03 + (x * 7 + y * 11) as f32 / 400.0).log2());
        let q = guided_cross(&guide, &mask, 2.7, 0.02);
        let hash = q.data.iter().fold(0xcbf29ce484222325u64, |h, v| (h ^ u64::from(v.to_bits())).wrapping_mul(0x100000001b3));
        assert_eq!(hash, 7702663797854729420);
    }
}

#[test]
fn linear_gradient_ramps() {
    let f = frame(100, 50);
    let img = RgbFrame::new(100, 50);
    let l = GrayFrame::new(100, 50);
    let a = shape_alpha(&MaskShape::Linear { start: Point::new(0.0, 0.0), end: Point::new(1.0, 0.0) }, &f, 100, 50, &img, &l, 0.0);
    assert!(a.get(1, 25) > 0.99 && a.get(98, 25) < 0.01);
    assert!((a.get(50, 25) - 0.5).abs() < 0.05);
}

#[test]
fn stored_segmentations_render_at_any_size_and_follow_the_crop() {
    // the left half selected, on a 16² logit grid
    let side = 16;
    let logits: Vec<f32> = (0..side * side).map(|i| if i % side < side / 2 { 12.0 } else { -12.0 }).collect();
    let seg = SegMask::from_logits(side, &logits);
    for shape in [
        MaskShape::Object { hint: vec![Point::new(0.25, 0.5)], exclude: vec![], boxes: vec![], seg: Some(seg.clone()), detail: vec![], edge: 0.0 },
        MaskShape::Prompt { text: "left".into(), seg: Some(seg.clone()), detail: vec![], edge: 0.0 },
    ] {
        for (w, h) in [(40, 20), (400, 200)] {
            let a = shape_alpha(&shape, &frame(w, h), w, h, &RgbFrame::new(w, h), &GrayFrame::new(w, h), 0.0);
            assert!(a.get(1, h / 2) > 0.99 && a.get(w - 2, h / 2) < 0.01, "{w}×{h}");
            if w >= 400 {
                let soft = (0..w).filter(|x| (0.05..0.95).contains(&a.get(*x, h / 2))).count();
                assert!((2..30).contains(&soft), "an anti-aliased edge, not a ramp: {soft} px");
            }
        }
    }
    // cropped to the right half: nothing left selected
    let mut d = DevelopSettings::default();
    d.crop.geometry.rect = lightcraft_geom::Rect::from_center(Point::new(0.75, 0.5), 0.5, 1.0);
    let f = Frame::new(40, 20, &d, true);
    let shape = MaskShape::Prompt { text: "left".into(), seg: Some(seg), detail: vec![], edge: 0.0 };
    let a = shape_alpha(&shape, &f, 20, 20, &RgbFrame::new(20, 20), &GrayFrame::new(20, 20), 0.0);
    assert!(a.data.iter().all(|v| *v < 0.05));
}

/// A dark disc (radius 0.3 of the frame) on a light background, `n × n`: the photo, its log
/// luminance, and a model's view of it on a `side²` grid (each cell's logit from how much of the
/// cell the disc covers, as a low-resolution segmenter sees it).
fn disc_scene(n: usize, side: usize) -> (RgbFrame, GrayFrame, SegMask) {
    const R: f64 = 0.3;
    let dark = |x: f64, y: f64| (x - 0.5).hypot(y - 0.5) < R;
    let lum = |x: usize, y: usize| if dark((x as f64 + 0.5) / n as f64, (y as f64 + 0.5) / n as f64) { 0.05f32 } else { 0.6 };
    let img = RgbFrame::from_fn(n, n, |x, y| [lum(x, y); 3]);
    let log_l = img.map(crate::local::log_lum);
    let sub = 8;
    let logits: Vec<f32> = (0..side * side)
        .map(|i| {
            let (cx, cy) = (i % side, i / side);
            let cover = (0..sub * sub)
                .filter(|k| {
                    dark((cx as f64 + (k % sub) as f64 / sub as f64) / side as f64, (cy as f64 + (k / sub) as f64 / sub as f64) / side as f64)
                })
                .count() as f32
                / (sub * sub) as f32;
            12.0 * (2.0 * cover - 1.0)
        })
        .collect();
    (img, log_l, SegMask::from_logits(side, &logits))
}

/// A mask from a low-resolution model grid spilled 1–2 px onto the background (a bright outline
/// once its Exposure was raised). Enlarged along the photo's edges, it is ≈ 0 one and two pixels
/// outside the subject, ≈ 1 inside, and exactly what it was away from the edge.
#[test]
fn ai_masks_follow_the_photos_edge_when_enlarged() {
    let (n, side) = (512, 32); // 16 px cells, as a 288² grid on a ~4600 px export
    let (img, log_l, seg) = disc_scene(n, side);
    let shape = MaskShape::Prompt { text: "disc".into(), seg: Some(seg), detail: vec![], edge: 0.0 };
    let f = frame(n, n);
    let a = shape_alpha(&shape, &f, n, n, &img, &log_l, 0.0);
    // along the horizontal radius: the first background pixel on the right is at 0.8 of the width
    let edge = (0.8 * n as f64).round() as usize;
    for d in [1, 2] {
        let (outside, inside) = (a.get(edge + d - 1, n / 2), a.get(edge - d, n / 2));
        assert!(outside < 0.05, "{d} px outside: {outside}");
        assert!(inside > 0.95, "{d} px inside: {inside}");
    }
    // all around the disc, not only along one row
    let r_px = 0.3 * n as f64;
    for k in 0..64 {
        let t = k as f64 / 64.0 * std::f64::consts::TAU;
        let at = |r: f64| a.get((256.0 + r * t.cos()) as usize, (256.0 + r * t.sin()) as usize);
        assert!(at(r_px + 2.5) < 0.05 && at(r_px - 2.5) > 0.95, "at {t:.2} rad: {} / {}", at(r_px + 2.5), at(r_px - 2.5));
    }
    // away from the edge the selection is the plain sample of the grid, to the bit
    let plain = shape_alpha(&shape, &f, n, n, &img, &GrayFrame::new(n, n), 0.0);
    for (x, y) in [(256, 256), (200, 300), (10, 10), (500, 256), (256, 505)] {
        assert_eq!(a.get(x, y), plain.get(x, y), "({x}, {y})");
    }
}

#[test]
fn detail_patches_replace_the_coarse_mask_inside_their_rectangle() {
    // coarse: nothing; a patch over the right half selects its own left half (x 0.5..0.75)
    let coarse = SegMask::from_logits(4, &[-12.0; 16]);
    let side = 16;
    let l: Vec<f32> = (0..side * side).map(|i| if i % side < side / 2 { 12.0 } else { -12.0 }).collect();
    let patch = SegMask::from_logits_in(side, &l, [0.5, 0.0, 1.0, 1.0]);
    let shape =
        MaskShape::Object { hint: vec![Point::new(0.6, 0.5)], exclude: vec![], boxes: vec![], seg: Some(coarse), detail: vec![patch], edge: 0.0 };
    let (w, h) = (200, 100);
    let a = shape_alpha(&shape, &frame(w, h), w, h, &RgbFrame::new(w, h), &GrayFrame::new(w, h), 0.0);
    assert!(a.get(20, 50) < 0.01, "outside the patch: the coarse mask");
    assert!(a.get(120, 50) > 0.99, "inside the patch, its selected half");
    assert!(a.get(190, 50) < 0.01, "inside the patch, its unselected half");
}

#[test]
fn a_hostile_number_of_detail_patches_is_capped() {
    // built in memory (a deserialized document is capped already): only the first
    // MAX_DETAIL are decoded and sampled, so this needs 4 × 4 MB, not 20 000 × 4 MB
    let side = 1024;
    let l: Vec<f32> = vec![12.0; side * side];
    let patch = SegMask::from_logits_in(side, &l, [0.0, 0.0, 0.5, 1.0]);
    let shape =
        MaskShape::Object { hint: vec![Point::new(0.2, 0.5)], exclude: vec![], boxes: vec![], seg: None, detail: vec![patch; 20_000], edge: 0.0 };
    let (w, h) = (64, 32);
    let t = std::time::Instant::now();
    let a = shape_alpha(&shape, &frame(w, h), w, h, &RgbFrame::new(w, h), &GrayFrame::new(w, h), 0.0);
    assert!(a.get(5, 16) > 0.99 && a.get(60, 16) < 0.01);
    assert!(t.elapsed() < std::time::Duration::from_secs(20), "{:?}", t.elapsed());
}

#[test]
fn the_edge_setting_hardens_or_feathers_the_transition() {
    let side = 16;
    let l: Vec<f32> = (0..side * side).map(|i| ((i % side) as f32 - 7.5) * -0.6).collect(); // a gentle ramp
    let seg = SegMask::from_logits(side, &l);
    let (w, h) = (400, 40);
    let soft_px = |edge: f64| {
        let shape = MaskShape::Prompt { text: "x".into(), seg: Some(seg.clone()), detail: vec![], edge };
        let a = shape_alpha(&shape, &frame(w, h), w, h, &RgbFrame::new(w, h), &GrayFrame::new(w, h), 0.0);
        assert!(a.get(2, h / 2) > 0.9 && a.get(w - 3, h / 2) < 0.1, "still the same selection at {edge}");
        (0..w).filter(|x| (0.1..0.9).contains(&a.get(*x, h / 2))).count()
    };
    let (hard, plain, soft) = (soft_px(-100.0), soft_px(0.0), soft_px(100.0));
    assert!(hard < plain && plain < soft, "transition widths {hard} < {plain} < {soft}");
}

#[test]
fn ai_shapes_without_a_segmentation_select_nothing() {
    let f = frame(30, 30);
    let (img, l) = (RgbFrame::new(30, 30), GrayFrame::new(30, 30));
    for shape in [
        MaskShape::Object { hint: vec![], exclude: vec![], boxes: vec![], seg: None, detail: vec![], edge: 0.0 },
        MaskShape::Object { hint: vec![Point::new(0.1, 0.5)], exclude: vec![], boxes: vec![], seg: None, detail: vec![], edge: 0.0 },
        MaskShape::Prompt { text: "sky".into(), seg: None, detail: vec![], edge: 0.0 },
        MaskShape::Prompt { text: "sky".into(), seg: Some(SegMask { side: 4, data: "damaged!".into(), rect: None }), detail: vec![], edge: 0.0 },
    ] {
        assert!(shape_alpha(&shape, &f, 30, 30, &img, &l, 0.0).data.iter().all(|v| *v == 0.0));
    }
}

#[test]
fn radial_inside_and_invert() {
    let f = frame(100, 100);
    let img = RgbFrame::new(100, 100);
    let l = GrayFrame::new(100, 100);
    let shape = MaskShape::Radial { center: Point::new(0.5, 0.5), rx: 0.2, ry: 0.2, angle: 0.0, feather: 20.0, invert: false };
    let a = shape_alpha(&shape, &f, 100, 100, &img, &l, 0.0);
    assert!(a.get(50, 50) > 0.99 && a.get(5, 5) < 0.01);
    let m = Mask { components: vec![MaskComponent { enabled: true, name: None, op: MaskOp::Add, invert: true, shape }], ..Default::default() };
    let e = evaluate(&[m], &f, 100, 100, &img, &l, 0.0);
    assert!(e[0].alpha.get(50, 50) < 0.01);
}

#[test]
fn brush_and_subtract() {
    let f = frame(200, 100);
    let img = RgbFrame::new(200, 100);
    let l = GrayFrame::new(200, 100);
    let stroke = BrushStroke { points: vec![Point::new(0.1, 0.5), Point::new(0.9, 0.5)], size: 0.05, ..Default::default() };
    let erase = BrushStroke { points: vec![Point::new(0.5, 0.5)], size: 0.05, erase: true, feather: 0.0, ..Default::default() };
    let m = Mask {
        components: vec![MaskComponent {
            enabled: true,
            name: None,
            op: MaskOp::Add,
            invert: false,
            shape: MaskShape::Brush { strokes: vec![stroke, erase] },
        }],
        ..Default::default()
    };
    let e = evaluate(&[m], &f, 200, 100, &img, &l, 0.0);
    let a = &e[0].alpha;
    assert!(a.get(40, 50) > 0.9, "{}", a.get(40, 50));
    assert!(a.get(100, 50) < 0.05, "erased centre {}", a.get(100, 50));
    assert!(a.get(40, 5) < 0.01);
}

#[test]
fn auto_mask_stops_at_edges() {
    // dark left half, bright right half; a stroke along the boundary, centred on the dark side
    let (w, h) = (200, 100);
    let f = frame(w, h);
    let img = RgbFrame::from_fn(w, h, |x, _| if x < 100 { [0.03; 3] } else { [0.6, 0.5, 0.4] });
    let l = img.map(crate::local::log_lum);
    let stroke = |auto_mask| BrushStroke {
        points: vec![Point::new(0.47, 0.2), Point::new(0.47, 0.8)],
        size: 0.08,
        feather: 0.0,
        auto_mask,
        ..Default::default()
    };
    let comp = |auto| MaskShape::Brush { strokes: vec![stroke(auto)] };
    let plain = shape_alpha(&comp(false), &f, w, h, &img, &l, 0.0);
    let auto = shape_alpha(&comp(true), &f, w, h, &img, &l, 0.0);
    // without Auto Mask the brush spills over the edge; with it, it stays on the dark side
    assert!(plain.get(105, 50) > 0.9, "{}", plain.get(105, 50));
    assert!(auto.get(105, 50) < 0.05, "spill {}", auto.get(105, 50));
    assert!(auto.get(110, 50) < 0.02);
    assert!(auto.get(90, 50) > 0.9, "painted side {}", auto.get(90, 50));
    assert!(auto.get(99, 50) > 0.8, "up to the edge {}", auto.get(99, 50));
    // on a flat area Auto Mask paints like the plain brush
    let flat = RgbFrame::from_fn(w, h, |_, _| [0.2; 3]);
    let fl = flat.map(crate::local::log_lum);
    let a = shape_alpha(&comp(true), &f, w, h, &flat, &fl, 0.0);
    let b = shape_alpha(&comp(false), &f, w, h, &flat, &fl, 0.0);
    assert!((a.get(94, 50) - b.get(94, 50)).abs() < 0.02, "{} vs {}", a.get(94, 50), b.get(94, 50));
}

/// Refine Edges: a soft mask over a hard edge in the photo snaps to that edge.
#[test]
fn refine_edges_follows_the_photo() {
    let (w, h) = (120usize, 80usize);
    // left half dark, right half bright
    let img = RgbFrame::from_fn(w, h, |x, _| if x < 60 { [0.05; 3] } else { [0.6; 3] });
    let log_l = GrayFrame::from_fn(w, h, |x, _| if x < 60 { (0.05f32).log2() } else { (0.6f32).log2() });
    let f = Frame::new(w, h, &Default::default(), true);
    let soft = Mask {
        components: vec![MaskComponent {
            enabled: true,
            name: None,
            op: MaskOp::Add,
            invert: false,
            shape: MaskShape::Linear { start: Point::new(0.75, 0.5), end: Point::new(0.25, 0.5) },
        }],
        ..Default::default()
    };
    let refined = Mask { refine: 100.0, ..soft.clone() };
    let step = |m: &Mask| {
        let a = evaluate_one(m, &f, w, h, &img, &log_l, 0.0);
        a.data[40 * w + 63] - a.data[40 * w + 56]
    };
    let (plain, sharp) = (step(&soft), step(&refined));
    assert!(sharp > plain * 1.5 && sharp > 0.1, "the edge in the mask follows the photo's: {plain} → {sharp}");
}

#[test]
fn refine_coverage_is_invariant_under_crop_at_the_same_pixel_scale() {
    let mask = Mask {
        refine: 100.,
        components: vec![MaskComponent {
            enabled: true,
            name: None,
            op: Default::default(),
            invert: false,
            shape: MaskShape::Linear { start: Point::new(0.499999, 0.5), end: Point::new(0.500001, 0.5) },
        }],
        ..Default::default()
    };
    let full = Frame::new(256, 256, &DevelopSettings::default(), true);
    let mut s = DevelopSettings::default();
    s.crop.geometry.rect = Rect::new(0.25, 0.25, 0.75, 0.75);
    let crop = Frame::new(256, 256, &s, true);
    let a = evaluate_one(&mask, &full, 256, 256, &RgbFrame::filled(256, 256, [0.18; 3]), &GrayFrame::new(256, 256), 0.);
    let b = evaluate_one(&mask, &crop, 128, 128, &RgbFrame::filled(128, 128, [0.18; 3]), &GrayFrame::new(128, 128), 0.);
    assert_eq!(full.px_per_long(256), crop.px_per_long(128));
    for x in 96..160 {
        assert!((a.get(x, 128) - b.get(x - 64, 64)).abs() < 2e-5, "coverage moved at source x={x}");
    }
}

/// Brush strokes as every build before `by_stroke` stored them (a soft low-Flow one, one held by
/// its Density, an Auto Mask one across an edge in the photo, a soft erase), rasterized.
fn stored_strokes() -> GrayFrame {
    let (w, h) = (240, 160);
    let img = RgbFrame::from_fn(w, h, |x, y| if x < 130 { [0.05, 0.05, 0.06] } else { [0.6, 0.5, 0.2 + y as f32 / 400.0] });
    let shape = serde_json::from_str(
        r#"{"kind":"brush","strokes":[
            {"points":[{"x":0.08,"y":0.15},{"x":0.6,"y":0.25},{"x":0.92,"y":0.2}],"size":0.06,"feather":100.0,"flow":25.0,"density":100.0,"erase":false,"auto_mask":false},
            {"points":[{"x":0.1,"y":0.5},{"x":0.9,"y":0.45}],"size":0.05,"feather":50.0,"flow":60.0,"density":70.0,"erase":false,"auto_mask":false},
            {"points":[{"x":0.2,"y":0.8},{"x":0.5,"y":0.78},{"x":0.8,"y":0.82}],"size":0.08,"feather":40.0,"flow":30.0,"density":100.0,"erase":false,"auto_mask":true},
            {"points":[{"x":0.75,"y":0.1},{"x":0.7,"y":0.9}],"size":0.05,"feather":100.0,"flow":50.0,"density":100.0,"erase":true,"auto_mask":false}]}"#,
    )
    .unwrap();
    shape_alpha(&shape, &frame(w, h), w, h, &img, &img.map(crate::local::log_lum), 0.0)
}

/// Strokes without `by_stroke` render as they did before it existed: the coverage the renderer of
/// that time gave [`stored_strokes`] at every 24th column of every 16th row.
#[test]
fn stored_strokes_render_as_they_always_have() {
    #[rustfmt::skip]
    let before: [[f32; 10]; 10] = [
        [0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
        [0.1815424, 0.6535269, 0.5389648, 0.32822064, 0.10080403, 0.00094494614, 0.00027689338, 0.0053264857, 0.22743535, 0.0418161],
        [0.0, 0.00011879119, 0.08629513, 0.3089574, 0.5252559, 0.6481631, 0.66072446, 0.07173493, 0.41655585, 0.027944226],
        [0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
        [0.0, 0.7, 0.7, 0.7, 0.7, 0.7, 0.7, 0.23905446, 0.7, 0.0],
        [6.7711197e-12, 0.63330114, 0.3267981, 0.073100165, 0.00036425833, 0.00013689732, 4.7400965e-5, 2.606997e-6, 7.958571e-8, 1.1583445e-10],
        [3.3934132e-6, 0.021099847, 0.10840966, 0.14046985, 0.17240089, 0.11200228, 0.09747586, 0.042014945, 0.0070113363, 3.2992466e-7],
        [0.00015318066, 0.265759, 0.88107115, 0.8900866, 0.89871216, 0.695656, 0.8759064, 0.7886414, 0.16744916, 5.0868162e-5],
        [0.00013679375, 0.22125624, 0.8526593, 0.8309077, 0.7971771, 0.64120996, 0.8623557, 0.87822044, 0.2634427, 9.528324e-5],
        [2.2382828e-6, 0.0150883775, 0.06276998, 0.04829176, 0.03518518, 0.03984681, 0.0778317, 0.121575594, 0.02924446, 3.6402848e-6],
    ];
    let now = stored_strokes();
    for (j, row) in before.iter().enumerate() {
        for (i, want) in row.iter().enumerate() {
            let (x, y) = (12 + 24 * i, 8 + 16 * j);
            assert!((now.get(x, y) - want).abs() < 1e-5, "({x}, {y}): {} was {want}", now.get(x, y));
        }
    }
}

/// What `strokes` cover of a flat 400 × 100 photo.
fn painted(strokes: Vec<BrushStroke>) -> GrayFrame {
    let (w, h) = (400, 100);
    shape_alpha(&MaskShape::Brush { strokes }, &frame(w, h), w, h, &RgbFrame::new(w, h), &GrayFrame::new(w, h), 0.0)
}

/// A stroke through `points`, 20 px in radius on [`painted`]'s photo, painted as strokes are now.
fn new_stroke(points: Vec<Point>, flow: f64, feather: f64) -> BrushStroke {
    BrushStroke { points, size: 0.05, feather, flow, by_stroke: true, ..Default::default() }
}

/// A straight line along row 50.
fn line() -> Vec<Point> {
    vec![Point::new(0.1, 0.5), Point::new(0.9, 0.5)]
}

/// Flow is what a stroke adds per brush radius it travels: Lightroom Classic's hard strokes cover
/// 41 % along their centre at Flow 25 and 76 % at Flow 50 on a grey card (lightcraft #4045), and a
/// point off the centre line, under the brush for less of its way, is covered less. A stored
/// stroke's dabs each add the Flow.
#[test]
fn flow_builds_up_per_radius_travelled_as_in_lightroom() {
    for (flow, lightroom) in [(25.0, 0.41), (50.0, 0.76), (100.0, 1.0)] {
        let a = painted(vec![new_stroke(line(), flow, 0.0)]);
        let centre = a.get(200, 50);
        assert!((centre - lightroom).abs() < 0.05, "Flow {flow}: {centre}, Lightroom {lightroom}");
        // 12.5 px off the line the brush passes over for 2·√(1 − 0.625²) = 1.56 radii
        let off = a.get(200, 62);
        let want = 1.0 - (1.0 - flow as f32 / 100.0).powf(1.56);
        assert!((off - want).abs() < 0.05 && off <= centre, "Flow {flow}: {off} off the line, {want} expected");
    }
    let stored = painted(vec![BrushStroke { by_stroke: false, ..new_stroke(line(), 25.0, 0.0) }]).get(200, 50);
    assert!(stored > 0.85, "{stored}");
}

/// A slow drag samples every pixel, a fast one only its ends, and a pause repeats a sample: the
/// strokes cover the same. A click paints its Flow.
#[test]
fn coverage_does_not_depend_on_the_drag_speed() {
    let slow: Vec<Point> = (40..=360).map(|x| Point::new(f64::from(x) / 400.0, 0.5)).collect();
    let paused = slow.iter().flat_map(|p| [*p; 3]).collect();
    for feather in [0.0, 100.0] {
        let centre = |points| painted(vec![new_stroke(points, 25.0, feather)]).get(200, 50);
        let (fast, slow, paused) = (centre(line()), centre(slow.clone()), centre(Vec::clone(&paused)));
        assert!((fast - slow).abs() < 0.03 && slow == paused, "fast {fast}, slow {slow}, paused {paused}");
    }
    let click = painted(vec![new_stroke(vec![Point::new(0.5, 0.5)], 40.0, 0.0)]).get(200, 50);
    assert!((click - 0.4).abs() < 1e-6, "{click}");
}

/// A stroke's edge falls off as the edge of one click does, where a stored stroke's overlapping
/// dabs pile their soft edges up; below full Flow the centre of a soft stroke builds up as a hard
/// one's and only the edge is softer.
#[test]
fn a_stroke_is_feathered_as_one_dab_is() {
    for feather in [100.0, 50.0] {
        let click = painted(vec![new_stroke(vec![Point::new(0.5, 0.5)], 100.0, feather)]);
        let stroke = painted(vec![new_stroke(line(), 100.0, feather)]);
        for y in 50..75 {
            let (one, all) = (click.get(200, y), stroke.get(200, y));
            assert!((one - all).abs() < 0.02, "Feather {feather}, row {y}: the stroke covers {all}, a click {one}");
        }
    }
    let stored = painted(vec![BrushStroke { by_stroke: false, ..new_stroke(line(), 100.0, 100.0) }]);
    assert!(stored.get(200, 60) > 0.85, "halfway out: {}", stored.get(200, 60));
    for flow in [25.0, 50.0] {
        let (soft, hard) = (painted(vec![new_stroke(line(), flow, 100.0)]), painted(vec![new_stroke(line(), flow, 0.0)]));
        assert!((soft.get(200, 50) - hard.get(200, 50)).abs() < 0.01, "Flow {flow}: {} vs {}", soft.get(200, 50), hard.get(200, 50));
        for y in 51..75 {
            assert!(soft.get(200, y) <= soft.get(200, y - 1) && soft.get(200, y) <= hard.get(200, y), "Flow {flow}, row {y}");
        }
    }
}

/// A dab without Flow neither builds up nor sets the edge; Density bounds the two together.
#[test]
fn a_dab_without_flow_shapes_nothing() {
    let (mut build, mut edge) = (0.2, 0.3);
    feather_dab(&mut build, &mut edge, 1.0, 0.0);
    assert_eq!((build, edge), (0.2, 0.3));
    feather_dab(&mut build, &mut edge, 0.6, 0.5);
    assert!((build - 0.6).abs() < 1e-6 && edge == 0.6, "{build} {edge}");
    assert_eq!((stroke_coverage(1.0, 0.5, 1.0), stroke_coverage(1.0, 0.5, 0.25)), (0.5, 0.25));
}

/// An Auto Mask stroke's edge follows the photo, so its dabs keep accumulating: at full Flow it
/// covers exactly what a stored one does, and below it Flow counts per radius travelled.
#[test]
fn auto_mask_strokes_keep_accumulating_their_dabs() {
    let auto = |by_stroke, flow| painted(vec![BrushStroke { auto_mask: true, by_stroke, ..new_stroke(line(), flow, 100.0) }]);
    assert_eq!(auto(true, 100.0).data, auto(false, 100.0).data);
    let (new, stored) = (auto(true, 25.0).get(200, 50), auto(false, 25.0).get(200, 50));
    assert!(new < 0.3 && stored > 0.6, "{new} vs {stored}");
}

/// A stroke across the frame's corner paints what it paints inside the frame, moved; one that
/// never reaches the frame paints nothing.
#[test]
fn a_stroke_is_the_same_at_the_edge_of_the_frame() {
    let at = |dx: f64, dy: f64| painted(vec![new_stroke(vec![Point::new(-0.05 + dx, -0.1 + dy), Point::new(0.1 + dx, 0.2 + dy)], 60.0, 100.0)]);
    let (corner, inside) = (at(0.0, 0.0), at(0.25, 0.5));
    for y in 0..50 {
        for x in 0..300 {
            assert!((corner.get(x, y) - inside.get(x + 100, y + 50)).abs() < 1e-5, "({x}, {y})");
        }
    }
    assert!(corner.get(0, 0) > 0.5, "{}", corner.get(0, 0));
    assert!(at(-0.5, 0.0).data.iter().all(|v| *v == 0.0));
}

/// Stored and new strokes in one mask each keep their own look: a new one adds to the stored ones
/// under it, a new erase takes its own coverage off them.
#[test]
fn stored_and_new_strokes_mix_in_one_mask() {
    let stored = BrushStroke { by_stroke: false, ..new_stroke(line(), 25.0, 100.0) };
    let across = new_stroke(vec![Point::new(0.5, 0.0), Point::new(0.5, 1.0)], 50.0, 100.0);
    let erase = BrushStroke { erase: true, ..across.clone() };
    let (old, new) = (painted(vec![stored.clone()]), painted(vec![across.clone()]));
    let (added, erased) = (painted(vec![stored.clone(), across]), painted(vec![stored, erase]));
    for i in 0..old.data.len() {
        assert_eq!(added.data[i], old.data[i].max(new.data[i]));
        assert_eq!(erased.data[i], old.data[i] * (1.0 - new.data[i]));
    }
}
