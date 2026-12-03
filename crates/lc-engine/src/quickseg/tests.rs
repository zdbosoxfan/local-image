use super::*;

#[test]
fn crop_pieces_become_one_patch_over_the_box_that_holds_them() {
    use li_seg::sam3::crops::{Piece, Rect};
    let piece = |x0, y0| Piece { rect: Rect { x0, y0, x1: x0 + 100, y1: y0 + 100 }, w: 50, h: 50, mask: vec![0.9; 2500] };
    assert!(patch(&[], (2000, 1000)).is_none());
    let p = patch(&[piece(200, 100), piece(500, 300)], (2000, 1000)).unwrap();
    assert_eq!(p.bounds(), Some([0.1, 0.1, 0.3, 0.4]));
    assert_eq!(p.side, 400);
    let logits = p.logits().unwrap();
    assert!(logits[50 * 400 + 50] > 0.0, "inside the first piece");
    assert!(logits[50 * 400 + 350] < 0.0, "between the pieces, nothing");
}

/// The stored grid keeps the probabilities' sides: high where the map is high, low elsewhere,
/// and Background is its complement.
#[test]
fn probabilities_become_a_logit_grid() {
    let (w, h) = (40, 20);
    let prob: Vec<f32> = (0..w * h).map(|i| if i % w < w / 2 { 0.95 } else { 0.05 }).collect();
    for invert in [false, true] {
        let seg = to_segmask(&prob, w, h, invert, GRID);
        assert_eq!(seg.side as usize, GRID);
        let logits = seg.logits().expect("decodes");
        let (left, right) = (logits[GRID * GRID / 2 + 10], logits[GRID * GRID / 2 + GRID - 10]);
        if invert {
            assert!(left < 0.0 && right > 0.0, "{left} {right}");
        } else {
            assert!(left > 0.0 && right < 0.0, "{left} {right}");
        }
    }
}

/// A sky over a sloped roofline at 3600 × 2400 (sky at 4.0, wall at 0.05), what a 1024 px model
/// sees of it (the sky's share of each of its pixels, or with `soft` a logistic edge that many
/// model pixels wide) and where each column's 50 % sky contour should be.
fn roofline(soft: Option<f32>) -> (li_raster::RgbFrame, Vec<f32>, (usize, usize), impl Fn(f32) -> f32) {
    let (w, h) = (3600usize, 2400usize);
    let edge = move |x: f32| 0.42 * h as f32 + 0.06 * x;
    let img = li_raster::RgbFrame::from_fn(w, h, |x, y| if (y as f32 + 0.5) < edge(x as f32 + 0.5) { [4.0; 3] } else { [0.05; 3] });
    let (mw, mh) = (1024usize, 683usize);
    let (sx, sy) = (w as f32 / mw as f32, h as f32 / mh as f32);
    let prob = (0..mw * mh)
        .map(|i| {
            let (x, y) = ((i % mw) as f32 * sx, (i / mw) as f32 * sy);
            match soft {
                Some(soft) => 1.0 / (1.0 + (-(edge(x + sx / 2.0) - y - sy / 2.0) / (soft * sy)).exp()),
                None => {
                    (0..16).filter(|k| y + (*k / 4) as f32 * sy / 4.0 + sy / 8.0 < edge(x + (*k % 4) as f32 * sx / 4.0 + sx / 8.0)).count() as f32
                        / 16.0
                }
            }
        })
        .collect();
    (img, prob, (mw, mh), edge)
}

/// The mean alpha error within 20 px of the roofline, and the farthest any column's 50 %
/// contour lies from it.
fn edge_error(alpha: &li_raster::GrayFrame, edge: &impl Fn(f32) -> f32) -> (f32, f32) {
    let (mut sum, mut n, mut worst) = (0.0f32, 0usize, 0.0f32);
    for x in (40..alpha.width - 40).step_by(7) {
        let e = edge(x as f32 + 0.5);
        let column = |y: usize| alpha.get(x, y);
        for y in (e as usize).saturating_sub(20)..(e as usize + 20).min(alpha.height) {
            let truth = (e - y as f32).clamp(0.0, 1.0);
            sum += (column(y) - truth).abs();
            n += 1;
        }
        let contour = (1..alpha.height).find(|&y| column(y) < 0.5).map_or(alpha.height as f32, |y| {
            let (a, b) = (column(y - 1), column(y));
            y as f32 - 0.5 + (a - 0.5) / (a - b).max(1e-6)
        });
        worst = worst.max((contour - e).abs());
    }
    (sum / n.max(1) as f32, worst)
}

#[test]
fn model_masks_follow_a_roofline_at_full_resolution() {
    use lightcraft_develop::{Mask, MaskComponent, MaskOp};
    let mask = |shape: MaskShape, refine: f64| Mask {
        components: vec![MaskComponent { enabled: true, name: None, op: MaskOp::Add, invert: false, shape }],
        refine,
        ..Default::default()
    };
    // a sky model's soft edge (3 model pixels) on the sky grid, and a sharp subject model on the
    // subject grid, each against what masks stored before: a 256 grid drawn without refinement
    for (soft, side, max_ratio) in [(Some(3.0), GRID, 0.6), (None, SUBJECT_GRID, 0.7)] {
        let (img, prob, (mw, mh), edge) = roofline(soft);
        let (w, h) = (img.width, img.height);
        let log_l = img.map(lightcraft_pipeline::local::log_lum);
        let frame = lightcraft_pipeline::geometry::Frame::new(w, h, &Default::default(), true);
        let error = |seg: SegMask, refine: f64| {
            let shape =
                if soft.is_some() { MaskShape::Sky { seg: Some(seg), hint: vec![], exclude: vec![] } } else { MaskShape::Subject { seg: Some(seg) } };
            edge_error(&lightcraft_pipeline::masks::evaluate_one(&mask(shape, refine), &frame, w, h, &img, &log_l, 0.0), &edge)
        };
        let before = error(to_segmask(&prob, mw, mh, false, GRID), 0.0);
        let (mae, worst) = error(to_segmask(&prob, mw, mh, false, side), MODEL_EDGE_REFINE);
        assert!(mae < before.0 * max_ratio, "soft {soft:?}, grid {side}: band error {mae} vs {} before", before.0);
        assert!(worst < 3.0 && worst < before.1, "soft {soft:?}, grid {side}: contour off by {worst} px vs {} before", before.1);
    }
}

#[test]
fn new_model_masks_refine_their_edges_and_other_masks_do_not() {
    use serde_json::json;
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    let prob: Vec<f32> = (0..64 * 32).map(|i| if i / 64 < 16 { 0.95 } else { 0.05 }).collect();
    let seg = serde_json::to_value(to_segmask(&prob, 64, 32, false, GRID)).unwrap();
    let last = |s: &Session| s.develop_of(id).unwrap().masks.last().cloned().unwrap();
    s.execute("mask.add", &json!({"kind": "sky", "seg": seg})).unwrap();
    assert!(matches!(last(&s).components[0].shape, MaskShape::Sky { seg: Some(_), .. }));
    assert_eq!(last(&s).refine, MODEL_EDGE_REFINE);
    s.execute("mask.add", &json!({"kind": "radial"})).unwrap();
    assert_eq!(last(&s).refine, 0.0, "only model-made masks");
    s.execute("mask.add", &json!({"kind": "sky"})).unwrap();
    assert_eq!(last(&s).refine, 0.0, "no model, no segmentation: the classical estimate as before");
    // an empty layer's first model-made shape is refined; a shape added to another isn't changed
    s.execute("mask.add", &json!({"kind": "empty"})).unwrap();
    let empty = last(&s).id;
    s.execute("mask.addComponent", &json!({"id": empty, "kind": "subject", "seg": seg})).unwrap();
    assert_eq!(last(&s).refine, MODEL_EDGE_REFINE);
    s.execute("mask.add", &json!({"kind": "linear"})).unwrap();
    let linear = last(&s).id;
    s.execute("mask.addComponent", &json!({"id": linear, "kind": "subject", "seg": seg})).unwrap();
    assert_eq!(last(&s).refine, 0.0);
}

/// A landscape part is a mask kind of its own name, or `landscape` with its class: it keeps a
/// stored segmentation and gets the model masks' edge; an unknown part is refused.
#[test]
fn landscape_parts_are_masks_with_their_segmentation() {
    use serde_json::json;
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    let prob: Vec<f32> = (0..64 * 32).map(|i| if i / 64 >= 16 { 0.95 } else { 0.05 }).collect();
    let seg = serde_json::to_value(to_segmask(&prob, 64, 32, false, GRID)).unwrap();
    let last = |s: &Session| s.develop_of(id).unwrap().masks.last().cloned().unwrap();
    s.execute("mask.add", &json!({"kind": "water", "seg": seg})).unwrap();
    assert!(matches!(&last(&s).components[0].shape, MaskShape::Landscape { class, seg: Some(_) } if class == "water"));
    assert_eq!((last(&s).name.as_str(), last(&s).refine), ("Water 1", MODEL_EDGE_REFINE));
    s.execute("mask.add", &json!({"kind": "landscape", "class": "building"})).unwrap();
    assert!(matches!(&last(&s).components[0].shape, MaskShape::Landscape { class, seg: None } if class == "building"));
    assert!(s.execute("mask.add", &json!({"kind": "landscape", "class": "sky"})).is_err());
    assert_eq!(Kind::of(&MaskShape::Landscape { class: "foliage".into(), seg: None }), Some(Kind::Landscape(li_seg::landscape::Part::Foliage)));
}

#[test]
fn without_models_masks_keep_the_classical_estimate() {
    let mut s = Session::new();
    let mut shape = MaskShape::Subject { seg: None };
    assert_eq!(s.quick_segment(PhotoId(1), &mut shape), Quick::Nothing);
    assert_eq!(shape, MaskShape::Subject { seg: None });
}

/// A models folder whose custom sky model is a broken file.
fn broken_sky_model() -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("li-quickseg-broken-{}-{:?}", std::process::id(), std::thread::current().id()));
    let custom = li_seg::custom_dir(&dir);
    std::fs::create_dir_all(&custom).unwrap();
    std::fs::write(custom.join("sky-broken.onnx"), b"not a model").unwrap();
    std::fs::write(custom.join("custom.txt"), "sky\tsky-broken.onnx\tbroken.onnx\t32\timagenet\t1\t0\tlogits\n").unwrap();
    dir
}

#[test]
fn a_failing_model_is_reported_and_the_mask_keeps_its_estimate() {
    use serde_json::json;
    let dir = broken_sky_model();
    let mut s = Session::with_demo();
    s.quick_seg_dir = Some(dir.clone());
    let id = s.active().unwrap();
    let out = s.execute("mask.add", &json!({"kind": "sky"})).unwrap();
    let warning = out["aiWarning"].as_str().expect("the failure is reported");
    assert!(warning.contains("broken.onnx") && warning.contains("estimate"), "{warning}");
    let sky = |s: &Session| s.develop_of(id).unwrap().masks.last().unwrap().components[0].shape.clone();
    assert_eq!(sky(&s), MaskShape::Sky { seg: None, hint: vec![], exclude: vec![] });
    // in the app the model runs in the background: the mask is there at once, the failure follows
    s.segmenter.background = true;
    let out = s.execute("mask.add", &json!({"kind": "sky"})).unwrap();
    assert_eq!(out["aiPending"], json!(true));
    assert_eq!(sky(&s), MaskShape::Sky { seg: None, hint: vec![], exclude: vec![] });
    while s.enhance.busy() {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let polled = s.enhance_poll();
    assert!(polled.errors.iter().any(|e| e.starts_with(QUICK_LABEL) && e.contains("broken.onnx")), "{:?}", polled.errors);
    assert_eq!(sky(&s), MaskShape::Sky { seg: None, hint: vec![], exclude: vec![] });
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_transferred_ai_selection_the_model_cannot_redo_is_logged() {
    use lightcraft_develop::{Mask, MaskComponent, MaskOp};
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    let component = |shape| MaskComponent { enabled: true, name: None, op: MaskOp::Add, invert: false, shape };
    let object = MaskShape::Object {
        hint: vec![lightcraft_geom::Point { x: 0.5, y: 0.5 }],
        exclude: vec![],
        boxes: vec![],
        seg: None,
        detail: vec![],
        edge: 0.0,
    };
    let prompt = MaskShape::Prompt { text: "sky".into(), seg: None, detail: vec![], edge: 0.0 };
    let mut settings = lightcraft_develop::DevelopSettings {
        masks: vec![Mask { components: vec![component(object), component(prompt)], ..Default::default() }],
        ..Default::default()
    };
    let warned = crate::test_log::warnings_during(|| s.refresh_transferred_masks(id, &mut settings, 0));
    assert_eq!(warned.iter().filter(|w| w.starts_with(QUICK_LABEL)).count(), 2, "{warned:?}");
    assert!(
        settings.masks[0].components.iter().all(|c| matches!(c.shape, MaskShape::Object { seg: None, .. } | MaskShape::Prompt { seg: None, .. })),
        "no selection without the model"
    );
}

#[test]
fn background_mask_results_leave_changed_shapes_alone() {
    use crate::enhance::MaskFill;
    use serde_json::json;
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    s.execute("mask.add", &json!({"kind": "sky"})).unwrap();
    let mask = s.develop_of(id).unwrap().masks.last().unwrap().id;
    let pending = MaskFill {
        geometry: mask_geometry(&s.develop_of(id).unwrap()),
        source: crate::enhance::source_hash(s.catalog.photo(id).unwrap()),
        raw: crate::enhance::denoise::source_options(&s.develop_of(id).unwrap(), false),
        shape: MaskShape::Sky { seg: None, hint: vec![], exclude: vec![] },
        mask,
        comp: 0,
        seg: Ok(Some(to_segmask(&[0.9; 64], 8, 8, false, GRID))),
        detail: vec![],
        person: None,
        provider: None,
        secs: None,
        made: Made::NewMask,
    };
    s.execute("mask.update", &json!({"id": mask, "shape": {"kind": "subject"}})).unwrap();
    let (changed, errors) = s.apply_mask_fills(id, vec![pending]);
    assert!(!changed && errors.is_empty(), "late sky coverage must not become subject coverage");
    assert_eq!(s.develop_of(id).unwrap().masks[0].components[0].shape, MaskShape::Subject { seg: None });
}

#[test]
fn background_mask_results_leave_replaced_sources_alone() {
    use crate::enhance::MaskFill;
    use lightcraft_catalog::Op;
    use serde_json::json;
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    s.execute("mask.add", &json!({"kind": "sky"})).unwrap();
    let photo = s.catalog.photo(id).unwrap().clone();
    let pending = MaskFill {
        geometry: mask_geometry(&s.develop_of(id).unwrap()),
        source: crate::enhance::source_hash(&photo),
        raw: crate::enhance::denoise::source_options(&photo.develop, photo.develops_raw()),
        shape: MaskShape::Sky { seg: None, hint: vec![], exclude: vec![] },
        mask: photo.develop.masks.last().unwrap().id,
        comp: 0,
        seg: Ok(Some(to_segmask(&[0.9; 64], 8, 8, false, GRID))),
        detail: vec![],
        person: None,
        provider: None,
        secs: None,
        made: Made::NewMask,
    };
    s.catalog
        .apply(Op::SetContent {
            id,
            width: photo.width,
            height: photo.height,
            file_size: photo.file_size,
            content_hash: Some("replacement".into()),
            preview_only: None,
        })
        .unwrap();
    let (changed, errors) = s.apply_mask_fills(id, vec![pending]);
    assert!(!changed && errors.is_empty(), "late coverage belongs to the original source");
    assert_eq!(s.develop_of(id).unwrap().masks[0].components[0].shape, MaskShape::Sky { seg: None, hint: vec![], exclude: vec![] });
}

#[test]
fn background_mask_results_leave_changed_mapping_and_decoding_alone() {
    use crate::enhance::MaskFill;
    use lightcraft_catalog::Op;
    use serde_json::json;
    for change in ["orientation", "geometry", "lens", "raw"] {
        let mut s = Session::with_demo();
        let id = s.active().unwrap();
        if change == "raw" {
            // a raw photo: its Raw Processing decodes the source
            let mut p = (**s.catalog.photo(id).unwrap()).clone();
            p.kind = lightcraft_catalog::MediaKind::Raw;
            s.catalog.apply(Op::RemovePhoto { id }).unwrap();
            s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        }
        s.execute("mask.add", &json!({"kind": "sky"})).unwrap();
        let original = s.develop_of(id).unwrap();
        let develops_raw = s.catalog.photo(id).unwrap().develops_raw();
        assert_eq!(develops_raw, change == "raw");
        let pending = MaskFill {
            geometry: mask_geometry(&original),
            source: crate::enhance::source_hash(s.catalog.photo(id).unwrap()),
            raw: crate::enhance::denoise::source_options(&original, develops_raw),
            shape: MaskShape::Sky { seg: None, hint: vec![], exclude: vec![] },
            mask: original.masks[0].id,
            comp: 0,
            seg: Ok(Some(to_segmask(&[0.9; 64], 8, 8, false, GRID))),
            detail: vec![],
            person: None,
            provider: None,
            secs: None,
            made: Made::NewMask,
        };
        let mut edited = (*original).clone();
        match change {
            "orientation" => edited.orientation = lightcraft_geom::Orientation::Rotate90,
            "geometry" => edited.geometry.vertical = 12.0,
            "lens" => edited.optics.distortion = 20.0,
            "raw" => edited.raw.demosaic = lightcraft_develop::Demosaic::Rcd,
            _ => unreachable!(),
        }
        s.set_develop(id, edited, "Edit").unwrap();
        let (changed, errors) = s.apply_mask_fills(id, vec![pending]);
        assert!(!changed && errors.is_empty(), "late coverage must not survive changed {change}");
        assert_eq!(s.develop_of(id).unwrap().masks[0].components[0].shape, MaskShape::Sky { seg: None, hint: vec![], exclude: vec![] });
    }
}

#[test]
fn background_mask_results_keep_crop_tone_depth_completed_upright_and_unused_raw_edits() {
    use crate::enhance::MaskFill;
    use serde_json::json;
    for change in ["crop", "tone", "depth", "upright", "raw"] {
        let mut s = Session::with_demo();
        let id = s.active().unwrap();
        s.execute("mask.add", &json!({"kind": if change == "depth" { "depth" } else { "sky" }})).unwrap();
        let mut original = (*s.develop_of(id).unwrap()).clone();
        if change == "upright" {
            original.geometry.upright = lightcraft_develop::Upright::Auto;
            s.set_develop(id, original.clone(), "Auto Upright").unwrap();
        }
        let seg = to_segmask(&[0.9; 64], 8, 8, false, GRID);
        let pending = MaskFill {
            geometry: mask_geometry(&original),
            source: crate::enhance::source_hash(s.catalog.photo(id).unwrap()),
            raw: crate::enhance::denoise::source_options(&original, false),
            shape: original.masks[0].components[0].shape.clone(),
            mask: original.masks[0].id,
            comp: 0,
            seg: Ok(Some(seg.clone())),
            detail: vec![],
            person: None,
            provider: None,
            secs: None,
            made: Made::NewMask,
        };
        let mut edited = original;
        match change {
            "crop" => edited.crop.geometry.rect = lightcraft_geom::Rect::new(0.1, 0.1, 0.9, 0.9),
            "tone" => {
                edited.light.exposure = 1.0;
                edited.masks[0].opacity = 40.0;
            }
            "depth" => {
                if let MaskShape::DepthRange { lo, hi, .. } = &mut edited.masks[0].components[0].shape {
                    *lo = 0.2;
                    *hi = 0.8;
                }
            }
            "upright" => edited.geometry.upright_transform = Some(lightcraft_geom::Homography::IDENTITY),
            // the demo photo isn't a raw: its Raw section doesn't decode the source
            "raw" => edited.raw.highlights = lightcraft_develop::HighlightMode::Reconstruct,
            _ => unreachable!(),
        }
        s.set_develop(id, edited.clone(), "Edit").unwrap();
        let (changed, errors) = s.apply_mask_fills(id, vec![pending]);
        assert!(changed && errors.is_empty(), "a {change} edit does not invalidate coverage");
        fill(&mut edited.masks[0].components[0].shape, seg);
        edited.masks[0].refine = MODEL_EDGE_REFINE;
        assert_eq!(*s.develop_of(id).unwrap(), edited, "the user's {change} edit must survive filling");
    }
}

#[test]
fn background_masks_fill_only_the_shapes_they_were_made_for() {
    use crate::enhance::MaskFill;
    use serde_json::json;
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    for kind in ["sky", "subject", "radial"] {
        s.execute("mask.add", &json!({"kind": kind})).unwrap();
    }
    let ids: Vec<u32> = s.develop_of(id).unwrap().masks.iter().map(|m| m.id).collect();
    let seg = to_segmask(&[0.9; 64], 8, 8, false, GRID);
    let source = crate::enhance::source_hash(s.catalog.photo(id).unwrap());
    let raw = crate::enhance::denoise::source_options(&s.develop_of(id).unwrap(), false);
    let fills = [ids[0], ids[1], ids[2], 999]
        .map(|mask| MaskFill {
            geometry: mask_geometry(&s.develop_of(id).unwrap()),
            source: source.clone(),
            raw,
            shape: s.develop_of(id).unwrap().masks.iter().find(|m| m.id == mask).map(|m| m.components[0].shape.clone()).unwrap_or(MaskShape::Sky {
                seg: None,
                hint: vec![],
                exclude: vec![],
            }),
            mask,
            comp: 0,
            seg: Ok(Some(seg.clone())),
            detail: vec![],
            person: None,
            provider: None,
            secs: None,
            made: Made::NewMask,
        })
        .to_vec();
    let (changed, errors) = s.apply_mask_fills(id, fills);
    assert!(changed && errors.is_empty());
    let d = s.develop_of(id).unwrap();
    assert_eq!(d.masks[0].components[0].shape, MaskShape::Sky { seg: Some(seg.clone()), hint: vec![], exclude: vec![] });
    assert_eq!(d.masks[1].components[0].shape, MaskShape::Subject { seg: Some(seg.clone()) });
    assert!(d.masks[..2].iter().all(|m| m.refine == MODEL_EDGE_REFINE), "filled model masks get edge refinement");
    assert!(!is_model_mask(&d.masks[2].components[0].shape) && d.masks[2].refine == 0.0, "a radial mask is not a model's");
    // a mask that has its segmentation already (filled meanwhile) is left alone
    let other = to_segmask(&[0.1; 64], 8, 8, false, GRID);
    let (changed, _) = s.apply_mask_fills(
        id,
        vec![MaskFill {
            geometry: mask_geometry(&s.develop_of(id).unwrap()),
            source: source.clone(),
            raw,
            shape: MaskShape::Sky { seg: None, hint: vec![], exclude: vec![] },
            mask: ids[0],
            comp: 0,
            seg: Ok(Some(other)),
            detail: vec![],
            person: None,
            provider: None,
            secs: None,
            made: Made::NewMask,
        }],
    );
    assert!(!changed);
    assert_eq!(s.develop_of(id).unwrap().masks[0].components[0].shape, MaskShape::Sky { seg: Some(seg.clone()), hint: vec![], exclude: vec![] });
    // a mask pasted, synced or applied from a preset keeps its own Refine Edges
    s.execute("mask.add", &json!({"kind": "sky"})).unwrap();
    let pasted = s.develop_of(id).unwrap().masks.last().unwrap().id;
    let (changed, _) = s.apply_mask_fills(
        id,
        vec![MaskFill {
            geometry: mask_geometry(&s.develop_of(id).unwrap()),
            source: source.clone(),
            raw,
            shape: MaskShape::Sky { seg: None, hint: vec![], exclude: vec![] },
            mask: pasted,
            comp: 0,
            seg: Ok(Some(seg)),
            detail: vec![],
            person: None,
            provider: None,
            secs: None,
            made: Made::Carried,
        }],
    );
    assert!(changed);
    let d = s.develop_of(id).unwrap();
    let m = d.masks.last().unwrap();
    assert!(is_model_mask(&m.components[0].shape) && m.refine == 0.0, "a transferred mask is filled but keeps refine {}", m.refine);
}

/// A Describe mask written for the model Describe used before (any text, a stored selection
/// and a detail patch) loads as it was, and is computed again by the people model when its text
/// names a part.
#[test]
fn an_old_describe_mask_loads_and_maps_to_the_people_model() {
    let seg = serde_json::to_value(SegMask::from_logits(4, &[5.0; 16])).unwrap();
    let old = |text: &str| -> MaskShape {
        let c = serde_json::json!({"op": "add", "shape": {"kind": "prompt", "text": text, "seg": seg, "detail": [seg], "edge": 4.0}});
        serde_json::from_value::<lightcraft_develop::MaskComponent>(c).unwrap().shape
    };
    let shape = old("The Hair");
    assert!(is_model_mask(&shape) && Kind::of(&shape).is_none(), "it keeps what it stored");
    let MaskShape::Prompt { text, .. } = &shape else { panic!("a Describe mask") };
    let again = MaskShape::Prompt { text: text.clone(), seg: None, detail: vec![], edge: 4.0 };
    assert_eq!(Kind::of(&again).map(Kind::group), Some(li_seg::Group::People));
    assert_eq!(li_seg::sam3::phrases(text), Ok(vec!["hair"]));
    let MaskShape::Prompt { text, .. } = old("the red car") else { panic!("a Describe mask") };
    assert!(li_seg::sam3::phrases(&text).is_err(), "no part: computing it again is refused, with the parts named");
}

fn last_sky(s: &Session) -> MaskShape {
    s.develop_of(s.active().unwrap()).unwrap().masks.last().unwrap().components[0].shape.clone()
}

fn settle(s: &mut Session) -> crate::enhance::Polled {
    while s.enhance.busy() {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    s.enhance_poll()
}

/// A Pick Sky click keeps the sky found before drawn while the model finds it again, and the
/// new one replaces it when it lands.
#[test]
fn a_pick_sky_click_keeps_the_old_sky_drawn_until_the_new_one_lands() {
    use serde_json::json;
    let mut s = Session::with_test_masker();
    s.segmenter.background = true;
    s.execute("mask.add", &json!({"kind": "sky"})).unwrap();
    settle(&mut s);
    let MaskShape::Sky { seg: Some(before), .. } = last_sky(&s) else { panic!("the sky is found") };
    assert_eq!(s.execute("mask.skyPoint", &json!({"x": 0.8, "y": 0.8})).unwrap()["pending"], true);
    assert_eq!(last_sky(&s), MaskShape::Sky { seg: Some(before.clone()), hint: vec![lightcraft_geom::Point::new(0.8, 0.8)], exclude: vec![] });
    assert_eq!(settle(&mut s).landed.len(), 1);
    let MaskShape::Sky { seg: Some(after), hint, .. } = last_sky(&s) else { panic!("a sky") };
    assert!(after != before && hint == [lightcraft_geom::Point::new(0.8, 0.8)], "the click's sky replaced the old one");
}

/// A Pick Sky click stops the run of the click before it on the same shape.
#[test]
fn a_pick_sky_click_stops_the_run_it_replaces() {
    use serde_json::json;
    let mut s = Session::with_test_masker();
    s.segmenter.background = true;
    s.execute("mask.add", &json!({"kind": "sky"})).unwrap();
    settle(&mut s);
    let turn = QUICK_TURN.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    s.execute("mask.skyPoint", &json!({"x": 0.8, "y": 0.8})).unwrap();
    s.execute("mask.skyPoint", &json!({"x": 0.2, "y": 0.8})).unwrap();
    let cancelled: Vec<bool> = s.enhance.jobs().iter().map(|j| j.ctl.is_cancelled()).collect();
    drop(turn);
    assert_eq!(cancelled, [true, false]);
    assert_eq!(settle(&mut s).landed.len(), 1, "only the last click's run lands");
    let MaskShape::Sky { seg: Some(_), hint, .. } = last_sky(&s) else { panic!("a sky") };
    assert_eq!(hint, [lightcraft_geom::Point::new(0.8, 0.8), lightcraft_geom::Point::new(0.2, 0.8)]);
}

/// Sky and Landscape mattes are made from the scene model's preview size and stored on the
/// finest grid, not on the depth map's 256 cells from a 1024 px render.
#[test]
fn mattes_are_made_and_kept_at_the_preview_s_detail() {
    for kind in [Kind::Sky, Kind::Landscape(li_seg::landscape::Part::Foliage)] {
        assert_eq!((kind.input_edge(), kind.grid()), (2048, lightcraft_develop::segmask::MAX_SIDE));
    }
    assert_eq!((Kind::Depth.input_edge(), Kind::Depth.grid()), (INPUT_EDGE, GRID));
    assert_eq!((Kind::Subject.input_edge(), Kind::Subject.grid()), (INPUT_EDGE, SUBJECT_GRID));
}
