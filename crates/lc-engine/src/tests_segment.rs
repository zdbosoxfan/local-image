//! Object masks (SAM 2.1, here the test masker) and Pick Sky: clicks and boxes select, a dragged
//! box is one undo step, the app never waits for the model, and without the model every request
//! is a clear error at once. Describe (SAM 3 people) says why it cannot run.

use std::time::{Duration, Instant};

use lightcraft_develop::MaskShape;
use lightcraft_geom::Point;
use serde_json::json;

use crate::Session;
use crate::segment::NOT_INSTALLED;

fn tmp(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("lc-sam2-engine-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

/// Poll until the worker and the quick models are idle (or `limit` passes), collecting messages.
fn settle(s: &mut Session, limit: Duration) -> Vec<String> {
    let t = Instant::now();
    let mut messages = Vec::new();
    loop {
        messages.extend(s.segment_poll().messages);
        messages.extend(s.enhance_poll().errors);
        if !s.segmenter.busy() && s.segmenter.pending_clicks().is_none() && s.enhance.jobs().iter().all(|j| j.finished()) {
            // what finished since the polls above
            messages.extend(s.segment_poll().messages);
            messages.extend(s.enhance_poll().errors);
            return messages;
        }
        assert!(t.elapsed() < limit, "the worker never finished");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn object(s: &Session) -> MaskShape {
    let id = s.active().unwrap();
    s.develop_of(id).unwrap().masks.last().unwrap().components.last().unwrap().shape.clone()
}

/// Whether `shape`'s selection covers the normalized point (`x`, `y`).
fn covers(shape: &MaskShape, x: f64, y: f64) -> bool {
    let (MaskShape::Object { seg: Some(seg), .. } | MaskShape::Sky { seg: Some(seg), .. }) = shape else { return false };
    let side = seg.side as usize;
    let logits = seg.logits().unwrap();
    let cell = |v: f64| ((v * side as f64) as usize).min(side - 1);
    logits[cell(y) * side + cell(x)] > 0.0
}

#[test]
fn object_clicks_and_boxes_select_and_a_dragged_box_is_one_step() {
    let mut s = Session::with_test_masker();
    s.execute("mask.add", &json!({"kind": "object", "points": [[0.3, 0.3]]})).unwrap();
    assert!(covers(&object(&s), 0.3, 0.3) && !covers(&object(&s), 0.7, 0.7));
    let r = s.execute("mask.objectPoint", &json!({"x": 0.7, "y": 0.7})).unwrap();
    assert_eq!((r["include"].as_u64(), r["exclude"].as_u64()), (Some(2), Some(0)));
    assert!(covers(&object(&s), 0.7, 0.7));
    s.execute("mask.objectPoint", &json!({"x": 0.7, "y": 0.7, "exclude": true})).unwrap();
    assert!(!covers(&object(&s), 0.7, 0.7), "an excluding click takes it out");
    assert_eq!(s.undo_entry().unwrap().label, "Object Mask");

    let steps = s.undo.len();
    for (to, live) in [([0.55, 0.2], true), ([0.6, 0.25], true), ([0.62, 0.3], false)] {
        let r = s.execute("mask.objectBox", &json!({"from": [0.5, 0.1], "to": to, "live": live})).unwrap();
        assert_eq!(r["boxes"], 1, "a live box replaces the last one");
    }
    assert_eq!(s.undo.len(), steps + 1, "the dragged box is one undo step");
    let MaskShape::Object { boxes, hint, exclude, .. } = object(&s) else { panic!("object") };
    assert_eq!((boxes, hint.len(), exclude.len()), (vec![[Point::new(0.5, 0.1), Point::new(0.62, 0.3)]], 2, 1));
    assert!(covers(&object(&s), 0.56, 0.2), "the box selects what is inside it");
    let r = s.execute("mask.objectBox", &json!({"from": [0.1, 0.8], "to": [0.2, 0.9], "live": false})).unwrap();
    assert_eq!(r["boxes"], 2, "a committed box is kept");
    assert!(s.execute("mask.objectBox", &json!({"from": [0.1, 0.8], "to": [1.2, 0.9]})).is_err());
}

#[test]
fn an_object_takes_at_most_its_clicks_and_boxes() {
    let mut s = Session::with_test_masker();
    let many: Vec<[f64; 2]> = vec![[0.5, 0.5]; crate::segment::MAX_CLICKS];
    s.execute("mask.add", &json!({"kind": "object", "points": many})).unwrap();
    let e = s.execute("mask.objectBox", &json!({"from": [0.1, 0.1], "to": [0.2, 0.2]})).unwrap_err().to_string();
    assert!(e.contains("at most"), "a box counts too: {e}");
    assert!(!s.segmenter.busy());
}

/// In the app (background mode) clicks return at once, build on the ones still on their way, and
/// land as one step.
#[test]
fn background_clicks_build_on_each_other_and_land() {
    let mut s = Session::with_test_masker();
    s.segmenter.background = true;
    s.execute("mask.add", &json!({"kind": "object"})).unwrap();
    let r = s.execute("mask.objectPoint", &json!({"x": 0.3, "y": 0.3})).unwrap();
    assert_eq!(r["pending"], true);
    let r = s.execute("mask.objectPoint", &json!({"x": 0.6, "y": 0.6})).unwrap();
    assert_eq!(r["include"], 2, "builds on the click still on its way");
    let messages = settle(&mut s, Duration::from_secs(30));
    assert!(messages.is_empty(), "{messages:?}");
    assert!(covers(&object(&s), 0.3, 0.3) && covers(&object(&s), 0.6, 0.6));
    assert_eq!(s.undo_entry().unwrap().label, "Object Mask");
}

/// A click still on its way when the photo is turned names another place on the turned photo: it is
/// dropped, and the clicks that turned with the photo stay, for a further click to build on.
#[test]
fn a_click_on_its_way_while_the_photo_is_turned_is_dropped() {
    for again in [false, true] {
        let mut s = Session::with_test_masker();
        s.execute("mask.add", &json!({"kind": "object", "points": [[0.25, 0.25]]})).unwrap();
        s.segmenter.background = true;
        s.execute("mask.objectPoint", &json!({"x": 0.25, "y": 0.75})).unwrap();
        s.execute("photo.rotateRight", &json!({})).unwrap();
        let mut kept = vec![Point::new(0.75, 0.25)];
        if again {
            s.execute("mask.objectPoint", &json!({"x": 0.5, "y": 0.5})).unwrap();
            kept.push(Point::new(0.5, 0.5));
        }
        let messages = settle(&mut s, Duration::from_secs(30));
        assert!(messages.is_empty(), "{messages:?}");
        let MaskShape::Object { hint, .. } = object(&s) else { panic!("object") };
        assert_eq!(hint, kept);
        assert!(kept.iter().all(|p| covers(&object(&s), p.x, p.y)));
        assert!(!covers(&object(&s), 0.25, 0.75), "where the dropped click was before the turn");
    }
}

/// Without the model, every request fails at once with the error the app offers the download on;
/// a stored selection needs no model.
#[test]
fn object_requests_without_the_model_fail_at_once() {
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    let dir = tmp("missing");
    std::fs::create_dir_all(&dir).unwrap();
    s.quick_seg_dir = Some(dir.clone());
    for background in [false, true] {
        s.segmenter.background = background;
        for (cmd, p) in [
            ("mask.add", json!({"kind": "object"})),
            ("mask.add", json!({"kind": "object", "boxes": [[[0.1, 0.1], [0.4, 0.4]]]})),
            ("segment.prepare", json!({})),
        ] {
            let t = Instant::now();
            let e = s.execute(cmd, &p).unwrap_err().to_string();
            assert!(t.elapsed() < Duration::from_millis(500), "{cmd}");
            assert!(e.starts_with(NOT_INSTALLED), "{cmd}: {e}");
        }
    }
    assert!(s.develop_of(id).unwrap().masks.is_empty());
    let seg = serde_json::to_value(lightcraft_develop::SegMask::from_logits(4, &[5.0; 16])).unwrap();
    s.execute("mask.add", &json!({"kind": "object", "points": [[0.5, 0.5]], "seg": seg})).unwrap();
    assert_eq!(s.develop_of(id).unwrap().masks.len(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The photo's embedding is kept for its pixels: a mask edit keeps the key, an edit that
/// changes the pixels the model sees does not.
#[test]
fn the_embedding_key_follows_the_pixels_the_model_sees() {
    let mut s = Session::with_test_masker();
    let id = s.active().unwrap();
    let key = |s: &Session| s.segment_key(id).unwrap().0;
    let before = key(&s);
    s.execute("mask.add", &json!({"kind": "radial"})).unwrap();
    assert_eq!(key(&s), before, "masks are not in the model's view");
    let mut d = (*s.develop_of(id).unwrap()).clone();
    d.light.exposure = 1.0;
    s.set_develop(id, d, "Exposure").unwrap();
    assert_ne!(key(&s), before);
}

/// Pick Sky: a click adds sky the model missed, a right-click takes out what is not sky, each one
/// undo step, the sky found again with them.
#[test]
fn sky_picks_correct_the_sky() {
    let mut s = Session::with_test_masker();
    s.execute("mask.add", &json!({"kind": "sky"})).unwrap();
    let sky = |s: &Session| object(s);
    assert!(covers(&sky(&s), 0.5, 0.1) && !covers(&sky(&s), 0.8, 0.8));
    let r = s.execute("mask.skyPoint", &json!({"x": 0.8, "y": 0.8})).unwrap();
    assert_eq!((r["hint"].as_u64(), r["exclude"].as_u64()), (Some(1), Some(0)));
    assert!(covers(&sky(&s), 0.8, 0.8), "sky it missed is added");
    assert_eq!(s.undo_entry().unwrap().label, "Pick Sky");
    s.execute("mask.skyPoint", &json!({"x": 0.5, "y": 0.1, "exclude": true})).unwrap();
    assert!(!covers(&sky(&s), 0.5, 0.1), "what is not sky is taken out");
    let MaskShape::Sky { hint, exclude, .. } = sky(&s) else { panic!("sky") };
    assert_eq!((hint, exclude), (vec![Point::new(0.8, 0.8)], vec![Point::new(0.5, 0.1)]));
    s.execute("mask.add", &json!({"kind": "radial"})).unwrap();
    assert!(s.execute("mask.skyPoint", &json!({"x": 0.5, "y": 0.5})).unwrap_err().to_string().contains("no Sky"));
}

/// A pasted Object is selected again on the target photo from its clicks and boxes.
#[test]
fn a_pasted_object_is_selected_again() {
    let mut s = Session::with_test_masker();
    let b = lightcraft_catalog::PhotoId(2);
    s.execute("mask.add", &json!({"kind": "object", "boxes": [[[0.1, 0.1], [0.3, 0.3]]]})).unwrap();
    s.execute("develop.copy", &json!({"groups": ["masks"]})).unwrap();
    s.selection = crate::Selection::single(b);
    s.execute("develop.paste", &json!({})).unwrap();
    let pasted = &s.develop_of(b).unwrap().masks[0].components[0].shape;
    assert!(matches!(pasted, MaskShape::Object { boxes, seg: Some(_), .. } if boxes.len() == 1), "{pasted:?}");
    assert!(covers(pasted, 0.2, 0.2));
}

/// An Object pasted together with Geometry is found on the photo as the paste leaves it, the frame
/// its clicks and its selection are drawn in.
#[test]
fn an_object_pasted_with_geometry_is_found_on_the_corrected_photo() {
    let b = lightcraft_catalog::PhotoId(2);
    for background in [false, true] {
        let mut s = Session::with_test_masker();
        let a = s.active().unwrap();
        let mut d = (*s.develop_of(a).unwrap()).clone();
        d.geometry.vertical = 40.0;
        s.set_develop(a, d, "Geometry").unwrap();
        s.execute("mask.add", &json!({"kind": "object", "points": [[0.3, 0.7]]})).unwrap();
        s.execute("develop.copy", &json!({"groups": ["geometry", "masks"]})).unwrap();
        s.selection = crate::Selection::single(b);
        s.segmenter.background = background;
        s.execute("develop.paste", &json!({})).unwrap();
        let messages = settle(&mut s, Duration::from_secs(30));
        assert!(messages.is_empty(), "{messages:?}");
        assert_eq!(s.develop_of(b).unwrap().geometry.vertical, 40.0);
        assert!(covers(&object(&s), 0.3, 0.7));
        let seen = s.test_masker.as_ref().unwrap().object_looks.lock().unwrap().last().copied();
        assert_eq!(seen, s.segment_key(b).map(|(key, _)| key), "background: {background}");
    }
}

/// Describe runs Greycard's SAM 3 people model in every build: a description names parts, and
/// without the model (or ONNX Runtime) the command says why at once and adds no mask. A stored
/// selection needs no model.
#[test]
fn describe_names_parts_and_says_why_it_cannot_run() {
    let mut s = Session::with_demo();
    let id = s.active().unwrap();
    let e = s.execute("mask.add", &json!({"kind": "prompt", "text": "hair"})).unwrap_err().to_string();
    assert!(e.contains("no model folder"), "{e}");
    let dir = tmp("describe");
    std::fs::create_dir_all(&dir).unwrap();
    s.quick_seg_dir = Some(dir.clone());
    for background in [false, true] {
        s.segmenter.background = background;
        let t = Instant::now();
        let e = s.execute("mask.add", &json!({"kind": "prompt", "text": "The Hair"})).unwrap_err().to_string();
        assert!(e.contains("not installed") && e.contains("Preferences › AI › On-device Tools"), "{e}");
        let e = s.execute("mask.add", &json!({"kind": "prompt", "text": "the red car"})).unwrap_err().to_string();
        assert!(e.contains("not a part") && e.contains("All clothing"), "{e}");
        assert!(t.elapsed() < Duration::from_millis(500), "nothing waited for a model");
    }
    assert!(s.develop_of(id).unwrap().masks.is_empty());
    let seg = serde_json::to_value(lightcraft_develop::SegMask::from_logits(4, &[5.0; 16])).unwrap();
    s.execute("mask.add", &json!({"kind": "prompt", "text": "hair", "seg": seg})).unwrap();
    let d = s.develop_of(id).unwrap();
    assert!(d.masks.len() == 1 && crate::quickseg::is_model_mask(&d.masks[0].components[0].shape));
    let _ = std::fs::remove_dir_all(&dir);
}
