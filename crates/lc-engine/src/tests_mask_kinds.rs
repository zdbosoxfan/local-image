//! The mask kind table and the mask commands that read it, run against the test masker (no
//! models): naming, the first shape's op, People parts, per-shape switches, retries, taking back
//! a fresh mask, and the on-device model list.

use lightcraft_develop::{KINDS, MaskOp, MaskShape, SegMask};
use serde_json::json;

use crate::Session;

fn masks(s: &Session) -> Vec<lightcraft_develop::Mask> {
    s.develop_of(s.active().unwrap()).unwrap().masks.clone()
}

/// Waits for the background mask runs and applies them.
fn settle(s: &mut Session) -> crate::enhance::Polled {
    while s.enhance.busy() {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    s.enhance_poll()
}

/// Every model a kind names is a function of `li_seg`, and every kind can be made by the
/// commands.
#[test]
fn kinds_name_real_model_groups_and_every_kind_can_be_made() {
    let keys: Vec<&str> = li_seg::Group::ALL.iter().map(|g| g.key()).collect();
    for k in KINDS {
        for key in k.models.required.iter().chain(k.models.optional) {
            assert!(keys.contains(key), "{}: {key}", k.id);
        }
    }
    let mut s = Session::with_test_masker();
    for k in KINDS {
        let p = match k.id {
            "landscape" => json!({"kind": k.id, "class": "water"}),
            "people" => json!({"kind": k.id, "phrase": "hair"}),
            "prompt" => json!({"kind": k.id, "text": "hair"}),
            "object" => json!({"kind": k.id, "seg": SegMask::from_logits(1, &[3.0])}),
            _ => json!({"kind": k.id}),
        };
        s.execute("mask.add", &p).unwrap_or_else(|e| panic!("{}: {e}", k.id));
        let last = masks(&s).last().cloned().unwrap();
        assert_eq!(lightcraft_develop::kind_of(&last.components[0].shape).id, k.id);
    }
    assert!(s.execute("mask.add", &json!({"kind": "lasso"})).unwrap_err().to_string().contains("people"), "the error lists the kinds");
}

/// An empty layer's first shape adds whatever the op asked, and takes the shape's name; a name
/// the user gave stays.
#[test]
fn a_first_shape_adds_and_names_its_placeholder_mask() {
    let mut s = Session::with_test_masker();
    s.execute("mask.add", &json!({"kind": "empty"})).unwrap();
    s.execute("mask.addComponent", &json!({"kind": "subject", "op": "subtract"})).unwrap();
    s.execute("mask.addComponent", &json!({"kind": "radial", "op": "subtract"})).unwrap();
    let m = &masks(&s)[0];
    assert_eq!(m.name, "Subject 1");
    assert_eq!((m.components[0].op, m.components[1].op), (MaskOp::Add, MaskOp::Subtract));
    s.execute("mask.add", &json!({"kind": "empty"})).unwrap();
    s.execute("mask.brushStroke", &json!({"points": [[0.5, 0.5]]})).unwrap();
    assert_eq!(masks(&s)[1].name, "Brush 1");
    s.execute("mask.add", &json!({"kind": "empty"})).unwrap();
    s.execute("mask.rename", &json!({"name": "Faces"})).unwrap();
    s.execute("mask.addComponent", &json!({"kind": "sky"})).unwrap();
    assert_eq!(masks(&s)[2].name, "Faces");
}

/// People parts are found by the people model on everyone (here the test masker): one stored
/// selection, the model mask's edge refinement, a part changed in place as one step, a part found
/// nowhere selecting nothing, and an unknown part refused with the parts named.
#[test]
fn people_parts_are_found_changed_and_reported() {
    let mut s = Session::with_test_masker();
    s.execute("mask.add", &json!({"kind": "people", "phrase": "Facial skin"})).unwrap();
    let m = masks(&s)[0].clone();
    assert!(matches!(&m.components[0].shape, MaskShape::People { parts, seg: Some(_), .. } if parts == &["facial skin"]));
    assert!(crate::quickseg::is_model_mask(&m.components[0].shape));
    assert_eq!((m.name.as_str(), m.refine), ("People 1", crate::quickseg::MODEL_EDGE_REFINE));
    let e = s.execute("mask.add", &json!({"kind": "people", "phrase": "the red car"})).unwrap_err().to_string();
    assert!(e.contains("upper body clothing"), "{e}");

    s.segmenter.background = true;
    let out = s.execute("mask.people.set", &json!({"component": 0, "phrase": "shoes"})).unwrap();
    assert_eq!(out["pending"], true);
    assert_eq!(s.undo_entry().unwrap().label, "Change Part");
    let polled = settle(&mut s);
    let landed = &polled.landed[0];
    assert_eq!((landed.mask, landed.comp, landed.name.as_str(), landed.asked, landed.empty), (m.id, 0, "Shoes", true, true));
    let MaskShape::People { seg: Some(seg), .. } = &masks(&s)[0].components[0].shape else { panic!("filled") };
    assert!(crate::quickseg::selects_nothing(seg));
}

/// A shape a background run filled says which provider ran the model and how long it took.
#[test]
fn a_landed_shape_names_its_provider_and_time() {
    let mut s = Session::with_test_masker();
    s.segmenter.background = true;
    s.execute("mask.add", &json!({"kind": "subject"})).unwrap();
    let polled = settle(&mut s);
    let landed = &polled.landed[0];
    assert_eq!((landed.name.as_str(), landed.provider.as_deref(), landed.secs), ("Subject", Some("test"), Some(0.01)));
}

/// A component switched off is one step, and a mask's sky the model finds none of is not added.
#[test]
fn switching_a_component_off_is_one_step_and_an_empty_sky_is_not_added() {
    let mut s = Session::with_test_masker();
    s.execute("mask.add", &json!({"kind": "subject"})).unwrap();
    s.execute("mask.addComponent", &json!({"kind": "radial", "op": "add"})).unwrap();
    s.execute("mask.component", &json!({"component": 0, "action": "enabled", "enabled": false})).unwrap();
    assert!(!masks(&s)[0].components[0].enabled && masks(&s)[0].components[1].enabled);
    assert_eq!(s.undo_entry().unwrap().label, "Turn Component On/Off");
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(masks(&s)[0].components[0].enabled);
    let nothing = SegMask::from_logits(2, &[-4.0; 4]);
    let out = s.execute("mask.add", &json!({"kind": "sky", "seg": nothing})).unwrap();
    assert_eq!(out["empty"], true);
    assert_eq!(masks(&s).len(), 1);
}

/// In the app a Sky runs in the background: when it finds no sky it is taken out again (its new
/// mask with it) and reported as found empty.
#[test]
fn a_sky_found_empty_in_the_background_is_not_kept() {
    let mut s = Session::with_test_masker();
    s.segmenter.background = true;
    s.test_masker.as_mut().unwrap().no_sky = true;
    s.execute("mask.add", &json!({"kind": "radial"})).unwrap();
    let before = masks(&s);
    s.execute("mask.addComponent", &json!({"kind": "sky", "op": "add"})).unwrap();
    s.execute("mask.add", &json!({"kind": "sky"})).unwrap();
    let polled = settle(&mut s);
    assert_eq!(masks(&s), before);
    assert_eq!(polled.landed.iter().map(|l| (l.name.as_str(), l.empty)).collect::<Vec<_>>(), [("Sky", true), ("Sky", true)]);
}

/// A stroke passes over a brush that is switched off: a new brush that is on takes it. A stroke
/// may name its brush component.
#[test]
fn a_stroke_lands_in_a_brush_that_is_on() {
    let mut s = Session::with_test_masker();
    s.execute("mask.add", &json!({"kind": "brush"})).unwrap();
    s.execute("mask.brushStroke", &json!({"points": [[0.5, 0.5]]})).unwrap();
    s.execute("mask.component", &json!({"component": 0, "action": "enabled", "enabled": false})).unwrap();
    s.execute("mask.brushStroke", &json!({"points": [[0.6, 0.5]]})).unwrap();
    let strokes = |s: &Session| -> Vec<usize> {
        masks(s)[0].components.iter().map(|c| if let MaskShape::Brush { strokes } = &c.shape { strokes.len() } else { 0 }).collect()
    };
    assert_eq!(strokes(&s), [1, 1]);
    assert!(masks(&s)[0].components[1].enabled);
    s.execute("mask.brushStroke", &json!({"component": 0, "points": [[0.7, 0.5]], "erase": true})).unwrap();
    assert_eq!(strokes(&s), [2, 1]);
}

/// Retrying an Object runs its clicks again.
#[test]
fn a_retried_object_runs_its_clicks_again() {
    let mut s = Session::with_test_masker();
    s.execute("mask.add", &json!({"kind": "object", "points": [[0.5, 0.5]]})).unwrap();
    let id = masks(&s)[0].id;
    let mut d = (*s.develop_of(s.active().unwrap()).unwrap()).clone();
    let MaskShape::Object { seg, .. } = &mut d.masks[0].components[0].shape else { panic!("an Object") };
    *seg = None;
    s.set_develop(s.active().unwrap(), d, "test").unwrap();
    assert_eq!(s.execute("mask.retry", &json!({"id": id, "component": 0})).unwrap()["pending"], false);
    assert!(matches!(&masks(&s)[0].components[0].shape, MaskShape::Object { seg: Some(_), .. }));
}

/// At the click limit a box still being dragged moves; a new pick is refused.
#[test]
fn a_live_box_at_the_click_limit_moves() {
    let mut s = Session::with_test_masker();
    let points: Vec<[f64; 2]> = (0..crate::segment::MAX_CLICKS - 1).map(|i| [0.1 + 0.01 * i as f64, 0.5]).collect();
    s.execute("mask.add", &json!({"kind": "object", "points": points})).unwrap();
    let drag = |s: &mut Session, to: f64| s.execute("mask.objectBox", &json!({"from": [0.2, 0.2], "to": [to, to], "live": true}));
    drag(&mut s, 0.5).unwrap_or_else(|e| panic!("{e}"));
    assert!(drag(&mut s, 0.6).is_ok(), "the live box is replaced, not added");
    assert!(s.execute("mask.objectPoint", &json!({"x": 0.9, "y": 0.9})).is_err());
}

/// A run that fails is reported with its component, and a retry fills it.
#[test]
fn a_failed_run_is_reported_and_retried() {
    let mut s = Session::with_test_masker();
    s.segmenter.background = true;
    s.test_masker.as_ref().unwrap().fail.store(true, std::sync::atomic::Ordering::SeqCst);
    s.execute("mask.add", &json!({"kind": "subject"})).unwrap();
    let polled = settle(&mut s);
    let id = masks(&s)[0].id;
    assert_eq!((polled.failed[0].mask, polled.failed[0].comp), (id, 0));
    assert!(polled.failed[0].message.contains("test masker"), "{:?}", polled.failed);
    assert_eq!(masks(&s)[0].components[0].shape, MaskShape::Subject { seg: None });
    assert_eq!(s.execute("mask.retry", &json!({"id": id, "component": 0})).unwrap()["pending"], true);
    assert_eq!(settle(&mut s).landed.len(), 1);
    assert!(crate::quickseg::is_model_mask(&masks(&s)[0].components[0].shape));
    assert!(s.execute("mask.retry", &json!({"id": id, "component": 0})).is_err(), "it has its selection");
}

/// A new mask nothing was added to is taken back with its step, which is not redone; one that
/// was touched, or with another step on top, stays.
#[test]
fn a_fresh_mask_is_taken_back_with_its_step() {
    let mut s = Session::with_test_masker();
    s.execute("mask.add", &json!({"kind": "radial"})).unwrap();
    let before = masks(&s);
    let id = s.execute("mask.add", &json!({"kind": "empty"})).unwrap()["activeMask"].as_u64().unwrap();
    assert_eq!(s.execute("mask.discardFresh", &json!({"id": id})).unwrap()["discarded"], true);
    assert_eq!(masks(&s), before);
    assert!(s.redo_entry().is_none(), "nothing to redo");
    let id = s.execute("mask.add", &json!({"kind": "empty"})).unwrap()["activeMask"].as_u64().unwrap();
    s.execute("mask.setOpacity", &json!({"id": id, "value": 50})).unwrap();
    assert_eq!(s.execute("mask.discardFresh", &json!({"id": id})).unwrap()["discarded"], false);
    let other = s.execute("mask.add", &json!({"kind": "empty"})).unwrap()["activeMask"].as_u64().unwrap();
    s.execute("mask.add", &json!({"kind": "empty"})).unwrap();
    assert_eq!(s.execute("mask.discardFresh", &json!({"id": other})).unwrap()["discarded"], false, "another step is on top");
    assert_eq!(masks(&s).len(), 4);
}

/// A pasted People part is found again on the photo it lands on (the copy carries no selection;
/// the test masker finds the same one everywhere).
#[test]
fn pasted_people_parts_are_found_again() {
    let mut s = Session::with_test_masker();
    let a = s.active().unwrap();
    let b = lightcraft_catalog::PhotoId(2);
    s.execute("mask.add", &json!({"kind": "people", "phrase": "hair"})).unwrap();
    s.execute("develop.copy", &json!({"groups": ["masks"]})).unwrap();
    s.selection = crate::Selection::single(b);
    s.execute("develop.paste", &json!({})).unwrap();
    let pasted = &s.develop_of(b).unwrap().masks[0].components[0].shape;
    assert!(matches!(pasted, MaskShape::People { parts, seg: Some(_), .. } if parts == &["hair"]), "{pasted:?}");
    assert_eq!(s.develop_of(a).unwrap().masks[0].components[0].shape, *pasted);
}

/// In the app a pasted Object is found again on the model's worker: the paste does not wait for
/// it, and the selection lands after.
#[test]
fn a_pasted_object_is_found_again_in_the_background() {
    let mut s = Session::with_test_masker();
    let b = lightcraft_catalog::PhotoId(2);
    s.execute("mask.add", &json!({"kind": "object", "points": [[0.5, 0.5]]})).unwrap();
    s.segmenter.background = true;
    s.execute("develop.copy", &json!({"groups": ["masks"]})).unwrap();
    s.selection = crate::Selection::single(b);
    s.execute("develop.paste", &json!({})).unwrap();
    let object = |s: &Session| s.develop_of(b).unwrap().masks[0].components[0].shape.clone();
    assert!(matches!(object(&s), MaskShape::Object { seg: None, .. }));
    while s.segmenter.busy() {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(s.segment_poll().changed);
    assert!(matches!(object(&s), MaskShape::Object { seg: Some(_), .. }));
}

/// The on-device models are listed with their group and whether they are installed.
#[test]
fn on_device_models_are_listed() {
    let mut s = Session::new();
    let dir = std::env::temp_dir().join(format!("lc-mask-kinds-models-{}", std::process::id()));
    s.quick_seg_dir = Some(dir);
    let all = s.execute("ai.model.status", &json!({})).unwrap();
    assert_eq!(all["models"].as_array().unwrap().len(), li_seg::MODELS.len());
    let people = s.execute("ai.model.status", &json!({"model": li_seg::sam3::MODEL.id})).unwrap();
    assert_eq!(people["models"][0]["group"], "people");
    assert_eq!((&people["models"][0]["installed"], &people["models"][0]["custom"]), (&json!(false), &json!(false)));
    assert!(s.execute("ai.model.status", &json!({"model": "nope"})).is_err());
}

/// `ai.model.download` asks for the user's agreement first, and the status and cancel commands
/// see a download of the model whichever surface started it.
#[test]
fn on_device_model_downloads_are_shared_and_cancelled() {
    use li_ai::download::jobs;
    let mut s = Session::new();
    let id = li_seg::sam3::MODEL.id;
    let e = s.execute("ai.model.download", &json!({"model": id})).unwrap_err().to_string();
    assert!(e.contains("acknowledged") && e.contains(li_seg::sam3::MODEL.licence), "{e}");
    assert!(s.execute("ai.model.download", &json!({"model": "nope", "acknowledged": true})).is_err());
    assert!(s.execute("ai.model.download", &json!({"model": id, "acknowledged": true})).unwrap_err().to_string().contains("no model folder"));
    assert_eq!(s.execute("ai.model.cancel", &json!({"model": id})).unwrap()["cancelled"], false);
    // a download another surface started
    let key = jobs::on_device_key(id);
    let (ended_tx, ended) = std::sync::mpsc::channel();
    let work = |ctl: &li_ai::JobControl| {
        while !ctl.is_cancelled() {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        ctl.check()
    };
    assert!(jobs::spawn(key.clone(), jobs::Download { done: 7, total: 9, ..Default::default() }, "test-download", work, move || ended_tx
        .send(())
        .unwrap()));
    let download = |s: &mut Session| s.execute("ai.model.status", &json!({"model": id})).unwrap()["models"][0]["download"].clone();
    assert_eq!(download(&mut s), json!({"running": true, "done": 7, "total": 9, "error": null, "finished": false}));
    assert_eq!(s.execute("ai.model.cancel", &json!({"model": id})).unwrap()["cancelled"], true);
    ended.recv().unwrap();
    assert_eq!(download(&mut s), json!({"running": false, "done": 7, "total": 9, "error": "Cancelled", "finished": true}));
    jobs::jobs().lock().unwrap().remove(&key);
}

/// A small part (the iris) is found by the crop cascade: the whole photo's grid selects nothing
/// and a zoomed-in patch holds the part, so the shape is made and its landing is not empty.
#[test]
fn small_parts_land_as_zoomed_in_patches() {
    let mut s = Session::with_test_masker();
    s.segmenter.background = true;
    s.execute("mask.add", &json!({"kind": "people", "phrase": "Iris"})).unwrap();
    let polled = settle(&mut s);
    assert_eq!((polled.landed[0].name.as_str(), polled.landed[0].empty), ("Iris", false));
    let MaskShape::People { parts, seg: Some(seg), detail, .. } = &masks(&s)[0].components[0].shape else { panic!("filled") };
    assert_eq!(parts, &["iris of the eye"]);
    assert!(crate::quickseg::selects_nothing(seg) && detail.len() == 1);
    assert_eq!(detail[0].bounds(), Some([0.45, 0.45, 0.55, 0.55]));
    assert!(crate::quickseg::is_model_mask(&masks(&s)[0].components[0].shape));
}

/// A mask of small parts only is not edge-refined, at once or in the background: the filter would
/// wash out the iris; a whole part beside them is refined as before.
#[test]
fn a_mask_of_small_parts_only_starts_without_edge_refinement() {
    for background in [false, true] {
        let mut s = Session::with_test_masker();
        s.segmenter.background = background;
        s.execute("mask.add", &json!({"kind": "people", "phrase": "Iris"})).unwrap();
        settle(&mut s);
        assert_eq!(masks(&s)[0].refine, 0.0, "background {background}");
        s.execute("mask.add", &json!({"kind": "people", "phrase": "hair"})).unwrap();
        settle(&mut s);
        assert_eq!(masks(&s)[1].refine, crate::quickseg::MODEL_EDGE_REFINE, "background {background}");
    }
}

/// The test masker's people on every photo from now on.
fn people_are(s: &Session, people: &[([f32; 4], [u8; 3])]) {
    let masker = s.test_masker.as_ref().unwrap();
    *masker.people.lock().unwrap() = people.iter().map(|&(face, clothes)| crate::quickseg::TestPerson { face, clothes }).collect();
}

/// Whether `seg` selects the point (x, y) of the photo.
fn selects(seg: &SegMask, x: f64, y: f64) -> bool {
    let (l, n) = (seg.logits().unwrap(), seg.side as usize);
    l[((y * n as f64) as usize).min(n - 1) * n + ((x * n as f64) as usize).min(n - 1)] > 0.0
}

fn people_shape(s: &Session, id: lightcraft_catalog::PhotoId) -> MaskShape {
    s.develop_of(id).unwrap().masks[0].components[0].shape.clone()
}

const LEFT: ([f32; 4], [u8; 3]) = ([0.2, 0.2, 0.3, 0.3], [200, 30, 40]);
const RIGHT: ([f32; 4], [u8; 3]) = ([0.7, 0.2, 0.8, 0.3], [40, 160, 60]);

/// The people on a photo are found once and outlined; a part picked on one of them is theirs
/// alone (the engine fills their signature and the photo's hash), on all people without a pick;
/// changing the person is one step and runs again.
#[test]
fn a_people_part_is_of_the_person_picked() {
    let mut s = Session::with_test_masker();
    let id = s.active().unwrap();
    people_are(&s, &[LEFT, RIGHT]);
    let out = s.execute("mask.people.find", &json!({})).unwrap();
    let faces = out["faces"].as_array().unwrap();
    assert_eq!(faces.len(), 2);
    assert_eq!((faces[1]["box"][0].as_f64(), faces[1]["at"][0].as_f64()), (Some(0.7f32 as f64), Some(0.75)));
    s.execute("mask.add", &json!({"kind": "people", "phrase": "hair", "at": [0.75, 0.6]})).unwrap();
    let MaskShape::People { seg: Some(seg), pick: Some(pick), .. } = people_shape(&s, id) else { panic!("found") };
    assert!(selects(&seg, 0.75, 0.25) && !selects(&seg, 0.25, 0.25), "the right person alone");
    assert!((pick.at.x - 0.75).abs() < 1e-6 && (pick.at.y - 0.25).abs() < 1e-6, "the click on the body takes their face: {:?}", pick.at);
    assert!(pick.signature.is_some());
    assert_eq!(pick.picture, Some(crate::enhance::source_hash(s.catalog.photo(id).unwrap())));
    assert!(
        s.execute("mask.addComponent", &json!({"kind": "people", "phrase": "hair", "at": [0.5, 0.1]}))
            .unwrap_err()
            .to_string()
            .contains("no one there")
    );

    s.execute("mask.people.set", &json!({"component": 0, "at": [0.25, 0.25]})).unwrap();
    assert_eq!(s.undo_entry().unwrap().label, "Change Person");
    let MaskShape::People { seg: Some(seg), parts, .. } = people_shape(&s, id) else { panic!("found") };
    assert!(selects(&seg, 0.25, 0.25) && !selects(&seg, 0.75, 0.25) && parts == ["hair"]);
    s.execute("mask.people.set", &json!({"component": 0, "all": true})).unwrap();
    let MaskShape::People { seg: Some(seg), pick: None, .. } = people_shape(&s, id) else { panic!("everyone") };
    assert!(selects(&seg, 0.25, 0.25) && selects(&seg, 0.75, 0.25), "All people");
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(matches!(people_shape(&s, id), MaskShape::People { pick: Some(_), .. }), "one step back is the left person");
}

/// Pasted onto photos of someone else, a People part selects nothing and asks, as made for
/// someone else; a person picked on one of them is offered for the others, which take them as one
/// step each. Pasted onto a photo of the same people, it finds its person again.
#[test]
fn a_pasted_people_part_asks_for_someone_else_and_uses_the_person_on_all() {
    let mut s = Session::with_test_masker();
    let a = s.active().unwrap();
    let ids: Vec<_> = s.catalog.photos().map(|p| p.id).filter(|&p| p != a).take(3).collect();
    let (same, b, c) = (ids[0], ids[1], ids[2]);
    people_are(&s, &[LEFT, RIGHT]);
    s.execute("mask.add", &json!({"kind": "people", "phrase": "hair", "at": [0.75, 0.25]})).unwrap();
    s.execute("develop.copy", &json!({"groups": ["masks"]})).unwrap();
    s.execute("develop.paste", &json!({"ids": [same.0]})).unwrap();
    let MaskShape::People { seg: Some(seg), .. } = people_shape(&s, same) else { panic!("found again") };
    assert!(selects(&seg, 0.75, 0.25) && !selects(&seg, 0.25, 0.25));

    let blue = ([0.45, 0.2, 0.55, 0.3], [30, 50, 160]);
    people_are(&s, &[blue]);
    s.execute("develop.paste", &json!({"ids": [b.0, c.0]})).unwrap();
    let carried = people_shape(&s, b);
    assert!(matches!(&carried, MaskShape::People { seg: None, pick: Some(_), .. }), "selects nothing, so exports nothing");
    s.selection = crate::Selection::single(b);
    let asks = s.execute("mask.people.asks", &json!({})).unwrap()["asks"].clone();
    assert_eq!((asks[0]["someoneElse"].as_bool(), asks[0]["faces"].as_array().map(Vec::len), &asks[0]["guess"]), (Some(true), Some(1), &json!(null)));

    let out = s.execute("mask.people.set", &json!({"component": 0, "at": [0.5, 0.25]})).unwrap();
    assert_eq!(out["useOnAll"], json!({"photos": [c.0], "count": 2}));
    assert!(s.execute("mask.people.asks", &json!({})).unwrap()["asks"].as_array().unwrap().is_empty());
    let MaskShape::People { seg: Some(seg), .. } = people_shape(&s, b) else { panic!("picked") };
    assert!(selects(&seg, 0.5, 0.25));
    assert_eq!(s.execute("mask.people.useOnAll", &json!({"component": 0})).unwrap()["photos"], json!([c.0]));
    let MaskShape::People { seg: Some(seg), pick: Some(pick), .. } = people_shape(&s, c) else { panic!("found on c") };
    assert!(selects(&seg, 0.5, 0.25));
    assert_eq!(pick.picture, Some(crate::enhance::source_hash(s.catalog.photo(b).unwrap())), "the person picked on b");
    assert_eq!(s.catalog.photo(c).unwrap().history.last().map(|h| h.label.as_str()), Some("Use Person on All"));
    assert!(s.execute("mask.people.useOnAll", &json!({"component": 0})).is_err(), "the offer is taken");
}

/// In the app the people are found in the background and reported by the poll, and an asking
/// shape lands with its ask.
#[test]
fn people_are_found_and_asked_for_in_the_background() {
    let mut s = Session::with_test_masker();
    let b = lightcraft_catalog::PhotoId(2);
    s.segmenter.background = true;
    people_are(&s, &[LEFT, RIGHT]);
    assert_eq!(s.execute("mask.people.find", &json!({})).unwrap(), json!({"pending": true}));
    let polled = settle(&mut s);
    assert_eq!(polled.people.len(), 1);
    assert_eq!(polled.people[0].1.len(), 2);
    assert_eq!(s.execute("mask.people.find", &json!({})).unwrap()["faces"].as_array().map(Vec::len), Some(2), "kept for the photo");
    s.execute("mask.add", &json!({"kind": "people", "phrase": "hair", "at": [0.25, 0.25]})).unwrap();
    settle(&mut s);
    people_are(&s, &[([0.45, 0.2, 0.55, 0.3], [30, 50, 160])]);
    s.execute("develop.copy", &json!({"groups": ["masks"]})).unwrap();
    s.execute("develop.paste", &json!({"ids": [b.0]})).unwrap();
    let polled = settle(&mut s);
    let asked = polled.landed.iter().find(|l| l.photo == b).expect("landed");
    assert!(asked.empty && asked.ask.as_ref().is_some_and(|a| a.someone_else && a.faces.len() == 1), "{asked:?}");
    assert_eq!(s.people_asks(b).len(), 1);
}

/// The Landscape find offers only what the scene model found, the largest share first, and keeps
/// its labelling for the photo's look: a Sky or a Landscape added from the offer needs no second
/// run, a changed look does. In the app the offer follows from the background; nothing found is an
/// empty offer.
#[test]
fn the_landscape_find_offers_what_it_found_and_its_shapes_need_no_second_run() {
    use std::sync::atomic::Ordering;
    let mut s = Session::with_test_masker();
    let runs = s.test_masker.as_ref().unwrap().scene_runs.clone();
    let out = s.execute("mask.landscape.find", &json!({})).unwrap();
    assert_eq!(
        out,
        json!({"offers": [{"class": "foliage", "share": 0.4f32}, {"class": "sky", "share": 1.0f32 / 3.0}, {"class": "building", "share": 0.09f32}]})
    );
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    s.execute("mask.landscape.find", &json!({})).unwrap();
    s.execute("mask.add", &json!({"kind": "landscape", "class": "foliage"})).unwrap();
    s.execute("mask.addComponent", &json!({"kind": "sky", "op": "add"})).unwrap();
    assert!(masks(&s)[0].components.iter().all(|c| crate::quickseg::is_model_mask(&c.shape)));
    assert_eq!(runs.load(Ordering::SeqCst), 1, "the find's labels made both");
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.5})).unwrap();
    s.execute("mask.add", &json!({"kind": "landscape", "class": "building"})).unwrap();
    assert_eq!(runs.load(Ordering::SeqCst), 2, "another look is labelled again");

    s.segmenter.background = true;
    s.test_masker.as_mut().unwrap().no_sky = true;
    s.test_masker.as_mut().unwrap().no_landscape = true;
    assert_eq!(s.execute("mask.landscape.find", &json!({})).unwrap(), json!({"pending": true}));
    let offers = settle(&mut s).offers.expect("the offer");
    assert_eq!((offers.photo, offers.offers, offers.provider.as_deref()), (s.active().unwrap(), vec![], Some("test")));
}

/// A shape added without its model (Not Now) selects nothing; once the model is there,
/// `mask.retry` makes it.
#[test]
fn a_shape_added_without_its_model_is_made_on_retry() {
    let mut s = Session::with_test_masker();
    let masker = s.test_masker.take();
    s.execute("mask.add", &json!({"kind": "subject", "seg": SegMask::nothing()})).unwrap();
    assert!(crate::quickseg::declined(&masks(&s)[0].components[0].shape));
    s.test_masker = masker;
    s.execute("mask.retry", &json!({"component": 0})).unwrap();
    let shape = &masks(&s)[0].components[0].shape;
    assert!(crate::quickseg::is_model_mask(shape) && !crate::quickseg::declined(shape), "{shape:?}");
}

/// A background People run whose photo was turned while it ran lands nothing: neither its
/// selection nor its ask, whose faces were found where they no longer are.
#[test]
fn a_people_ask_made_before_the_photo_turned_is_dropped() {
    let mut s = Session::with_test_masker();
    let b = lightcraft_catalog::PhotoId(2);
    s.segmenter.background = true;
    people_are(&s, &[LEFT, RIGHT]);
    s.execute("mask.add", &json!({"kind": "people", "phrase": "hair", "at": [0.25, 0.25]})).unwrap();
    settle(&mut s);
    people_are(&s, &[([0.45, 0.2, 0.55, 0.3], [30, 50, 160])]);
    s.execute("develop.copy", &json!({"groups": ["masks"]})).unwrap();
    s.execute("develop.paste", &json!({"ids": [b.0]})).unwrap();
    s.selection = crate::Selection::single(b);
    s.execute("develop.set", &json!({"control": "geometry.rotate", "value": 5.0})).unwrap();
    let polled = settle(&mut s);
    assert!(polled.landed.iter().all(|l| l.ask.is_none()), "{:?}", polled.landed);
    assert!(s.people_asks(b).is_empty());
}

/// Select Mask chooses one of the active photo's masks or Background, and refuses any other id.
#[test]
fn only_a_mask_of_the_photo_can_be_selected() {
    let mut s = Session::with_test_masker();
    let id = s.execute("mask.add", &json!({"kind": "radial"})).unwrap()["activeMask"].as_u64().unwrap();
    let e = s.execute("mask.select", &json!({"id": id + 7})).unwrap_err();
    assert!(e.to_string().contains(&format!("no mask {}", id + 7)), "{e}");
    assert_eq!(s.active_mask, Some(id as u32), "the refused id leaves the selection");
    s.execute("mask.select", &json!({"id": null})).unwrap();
    assert_eq!(s.active_mask, None);
    s.execute("mask.select", &json!({"id": id})).unwrap();
    assert_eq!(s.active_mask, Some(id as u32));
}

/// A Sky added to a mask that was there before (New Mask, then Sky) and found empty in the
/// background goes, and the mask stays; a retried Sky that finds none stays and is reported.
#[test]
fn a_sky_found_empty_keeps_a_mask_it_did_not_make() {
    let mut s = Session::with_test_masker();
    s.segmenter.background = true;
    s.test_masker.as_mut().unwrap().no_sky = true;
    let id = s.execute("mask.add", &json!({"kind": "empty", "name": "Evening"})).unwrap()["activeMask"].as_u64().unwrap() as u32;
    s.execute("mask.addComponent", &json!({"id": id, "kind": "sky", "op": "add"})).unwrap();
    let polled = settle(&mut s);
    assert_eq!(polled.landed.iter().map(|l| (l.name.as_str(), l.empty)).collect::<Vec<_>>(), [("Sky", true)]);
    assert_eq!(masks(&s).iter().map(|m| (m.id, m.name.as_str(), m.components.len())).collect::<Vec<_>>(), [(id, "Evening", 0)]);

    s.test_masker.as_ref().unwrap().fail.store(true, std::sync::atomic::Ordering::SeqCst);
    let sky = s.execute("mask.add", &json!({"kind": "sky"})).unwrap()["activeMask"].as_u64().unwrap() as u32;
    assert_eq!(settle(&mut s).failed.len(), 1);
    s.execute("mask.adjust", &json!({"id": sky, "values": {"exposure": 0.5}})).unwrap();
    assert_eq!(s.execute("mask.retry", &json!({"id": sky, "component": 0})).unwrap()["pending"], true);
    let polled = settle(&mut s);
    assert_eq!(polled.landed.iter().map(|l| (l.mask, l.asked, l.empty)).collect::<Vec<_>>(), [(sky, true, true)]);
    let m = masks(&s).into_iter().find(|m| m.id == sky).expect("the retried mask stays");
    assert_eq!(m.adjust.exposure, 0.5);
    assert!(matches!(&m.components[..], [c] if matches!(c.shape, MaskShape::Sky { seg: Some(_), .. })));
}

/// A fresh mask is taken back on the photo it was made on after another photo became active;
/// with a step of the other photo on top it stays.
#[test]
fn a_fresh_mask_is_taken_back_on_its_own_photo() {
    let mut s = Session::with_test_masker();
    let (a, b) = (s.active().unwrap(), lightcraft_catalog::PhotoId(2));
    let id = s.execute("mask.add", &json!({"kind": "empty"})).unwrap()["activeMask"].as_u64().unwrap();
    s.selection = crate::Selection::single(b);
    let out = s.execute("mask.discardFresh", &json!({"id": id, "photo": a.0})).unwrap();
    assert_eq!(out["discarded"], true);
    assert!(s.develop_of(a).unwrap().masks.is_empty());
    assert!(s.undo_entry().is_none() && s.redo_entry().is_none(), "the step is gone, not redoable");

    s.selection = crate::Selection::single(a);
    let id = s.execute("mask.add", &json!({"kind": "empty"})).unwrap()["activeMask"].as_u64().unwrap();
    s.selection = crate::Selection::single(b);
    s.execute("mask.add", &json!({"kind": "radial"})).unwrap();
    let out = s.execute("mask.discardFresh", &json!({"id": id, "photo": a.0})).unwrap();
    assert_eq!(out["discarded"], false, "another photo's step is on top");
    assert_eq!(s.develop_of(a).unwrap().masks.len(), 1);
    assert_eq!(s.develop_of(b).unwrap().masks.len(), 1);
    assert_eq!(s.undo_entry().unwrap().label, "Add Mask");
}

/// A Landscape's class is changed in place: its old selection goes, and the new class is made
/// from the labelling the find kept (no second scene run); in the app it lands from the
/// background. A class that is not a part of the landscape is refused.
#[test]
fn a_landscape_class_change_makes_the_shape_again_from_the_kept_labels() {
    use std::sync::atomic::Ordering;
    let mut s = Session::with_test_masker();
    let runs = s.test_masker.as_ref().unwrap().scene_runs.clone();
    s.execute("mask.landscape.find", &json!({})).unwrap();
    s.execute("mask.add", &json!({"kind": "landscape", "class": "foliage"})).unwrap();
    let before = masks(&s)[0].components[0].shape.clone();
    let out = s.execute("mask.update", &json!({"class": "water"})).unwrap();
    assert_eq!(out.get("pending"), None);
    let after = masks(&s)[0].components[0].shape.clone();
    assert!(matches!(&after, MaskShape::Landscape { class, seg: Some(_) } if class == "water"), "{after:?}");
    assert_ne!(after, before);
    assert_eq!(s.undo_entry().unwrap().label, "Edit Mask – Landscape 1");
    assert_eq!(runs.load(Ordering::SeqCst), 1, "made from the find's labels");

    s.segmenter.background = true;
    assert_eq!(s.execute("mask.update", &json!({"class": "building"})).unwrap()["pending"], true);
    assert!(matches!(&masks(&s)[0].components[0].shape, MaskShape::Landscape { class, seg: None } if class == "building"));
    assert_eq!(settle(&mut s).landed.len(), 1);
    assert!(matches!(&masks(&s)[0].components[0].shape, MaskShape::Landscape { class, seg: Some(_) } if class == "building"));
    assert!(s.execute("mask.update", &json!({"class": "sky"})).is_err());
    s.execute("mask.addComponent", &json!({"kind": "radial", "op": "add"})).unwrap();
    assert!(s.execute("mask.update", &json!({"component": 1, "class": "water"})).is_err(), "not a Landscape");
}

/// A pasted People part that asks keeps the people its run found: a click on a person's body
/// in the chooser picks them, and a click on no one is refused.
#[test]
fn a_click_on_an_asking_shape_picks_among_the_people_its_run_found() {
    let mut s = Session::with_test_masker();
    let b = lightcraft_catalog::PhotoId(2);
    people_are(&s, &[LEFT, RIGHT]);
    s.execute("mask.add", &json!({"kind": "people", "phrase": "hair", "at": [0.75, 0.25]})).unwrap();
    s.execute("develop.copy", &json!({"groups": ["masks"]})).unwrap();
    people_are(&s, &[([0.15, 0.2, 0.25, 0.3], [30, 50, 160]), ([0.65, 0.2, 0.75, 0.3], [200, 200, 40])]);
    s.execute("develop.paste", &json!({"ids": [b.0]})).unwrap();
    s.selection = crate::Selection::single(b);
    assert_eq!(s.people_asks(b).len(), 1);
    let e = s.execute("mask.people.set", &json!({"component": 0, "at": [0.45, 0.9]})).unwrap_err();
    assert!(e.to_string().contains("no one there"), "{e}");
    let out = s.execute("mask.people.set", &json!({"component": 0, "at": [0.7, 0.8]})).unwrap();
    assert_eq!(out.get("ask"), None, "{out}");
    let MaskShape::People { seg: Some(seg), .. } = people_shape(&s, b) else { panic!("picked") };
    assert!(selects(&seg, 0.7, 0.25) && !selects(&seg, 0.2, 0.25));
}

/// An asking People component keeps its ask when a component before it is deleted, and asks
/// again when an undo takes back the person picked for it.
#[test]
fn an_ask_follows_its_component_and_comes_back_with_an_undo() {
    let mut s = Session::with_test_masker();
    let b = lightcraft_catalog::PhotoId(2);
    people_are(&s, &[LEFT, RIGHT]);
    s.execute("mask.add", &json!({"kind": "radial"})).unwrap();
    s.execute("mask.addComponent", &json!({"kind": "people", "phrase": "hair", "at": [0.75, 0.25], "op": "add"})).unwrap();
    s.execute("develop.copy", &json!({"groups": ["masks"]})).unwrap();
    people_are(&s, &[([0.45, 0.2, 0.55, 0.3], [30, 50, 160])]);
    s.execute("develop.paste", &json!({"ids": [b.0]})).unwrap();
    s.selection = crate::Selection::single(b);
    let mask = s.develop_of(b).unwrap().masks[0].id;
    let asking = |s: &Session| s.people_asks(b).into_iter().map(|(m, k, _)| (m, k)).collect::<Vec<_>>();
    assert_eq!(asking(&s), [(mask, 1)]);
    s.execute("mask.component", &json!({"id": mask, "component": 0, "action": "delete"})).unwrap();
    assert_eq!(asking(&s), [(mask, 0)], "the ask moves with its component");
    s.execute("mask.people.set", &json!({"id": mask, "component": 0, "all": true})).unwrap();
    assert!(asking(&s).is_empty());
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(asking(&s), [(mask, 0)], "undoing Change Person asks again");
}

/// "Use this person on all" stands while the person picked stands: an undo of the pick ends
/// it, and so does declining it.
#[test]
fn the_use_on_all_offer_goes_with_an_undo_of_its_pick() {
    let mut s = Session::with_test_masker();
    let ids: Vec<_> = s.catalog.photos().map(|p| p.id).skip(1).take(2).collect();
    let (b, c) = (ids[0], ids[1]);
    people_are(&s, &[LEFT, RIGHT]);
    s.execute("mask.add", &json!({"kind": "people", "phrase": "hair", "at": [0.75, 0.25]})).unwrap();
    s.execute("develop.copy", &json!({"groups": ["masks"]})).unwrap();
    people_are(&s, &[([0.45, 0.2, 0.55, 0.3], [30, 50, 160])]);
    s.execute("develop.paste", &json!({"ids": [b.0, c.0]})).unwrap();
    s.selection = crate::Selection::single(b);
    let out = s.execute("mask.people.set", &json!({"component": 0, "at": [0.5, 0.25]})).unwrap();
    assert_eq!(out["useOnAll"]["count"], 2);
    let asks = s.execute("mask.people.asks", &json!({})).unwrap();
    assert_eq!((&asks["useOnAll"]["component"], &asks["useOnAll"]["photos"]), (&json!(0), &json!([c.0])));
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(s.use_on_all().is_none());
    assert_eq!(s.execute("mask.people.asks", &json!({})).unwrap().get("useOnAll"), None);
    assert!(s.execute("mask.people.useOnAll", &json!({"component": 0})).is_err(), "nothing to use on c");
    assert!(matches!(people_shape(&s, c), MaskShape::People { seg: None, .. }));

    s.execute("mask.people.set", &json!({"component": 0, "at": [0.5, 0.25]})).unwrap();
    assert!(s.use_on_all().is_some());
    s.execute("mask.people.useOnAll", &json!({"decline": true})).unwrap();
    assert!(s.use_on_all().is_none());
}

/// A background Masks job names the shapes it makes, so the status line can name the one
/// being found.
#[test]
fn a_masks_job_names_the_shapes_it_makes() {
    use crate::enhance::Target;
    let mut s = Session::with_test_masker();
    s.segmenter.background = true;
    let id = s.execute("mask.add", &json!({"kind": "sky"})).unwrap()["activeMask"].as_u64().unwrap() as u32;
    s.execute("mask.addComponent", &json!({"kind": "subject", "op": "add"})).unwrap();
    let targets: Vec<Target> = s.enhance.jobs().iter().map(|j| j.target.clone()).collect();
    assert_eq!(targets, [Target::Shapes(vec![(id, 0)]), Target::Shapes(vec![(id, 1)])]);
    settle(&mut s);
}

/// An export of a photo whose People shape still asks which person it is of writes the mask
/// empty and says so.
#[test]
fn an_export_says_which_masks_still_ask_for_their_person() {
    use crate::export::{Destination, ExportFormat, ExportOptions, prepare_batch, run_batch};
    let mut s = Session::with_test_masker();
    let (a, b) = (s.active().unwrap(), lightcraft_catalog::PhotoId(2));
    people_are(&s, &[LEFT, RIGHT]);
    s.execute("mask.add", &json!({"kind": "people", "phrase": "hair", "at": [0.75, 0.25]})).unwrap();
    s.execute("develop.copy", &json!({"groups": ["masks"]})).unwrap();
    people_are(&s, &[([0.45, 0.2, 0.55, 0.3], [30, 50, 160])]);
    s.execute("develop.paste", &json!({"ids": [b.0]})).unwrap();
    let options = ExportOptions { format: ExportFormat::Png, ..Default::default() };
    let items = prepare_batch(&mut s, &[a, b], &options).unwrap();
    let warned: Vec<Vec<String>> = items.iter().map(|i| i.warnings.clone()).collect();
    assert_eq!(warned, [vec![], vec!["People 1: choose the person to include it".to_string()]]);
    let out =
        run_batch(items, &options, &Destination { dir: "/exports".into(), exact: None }, &mut |_, _| Ok(()), &|_| false, true, &mut |_, _| true)
            .unwrap();
    assert_eq!((out[0].get("warnings"), &out[1]["warnings"]), (None, &json!(["People 1: choose the person to include it"])));
}

/// A People part pasted onto two group photos asks on both, and each keeps the people its own
/// run found: a click on a person's body in the first photo's chooser still picks them.
#[test]
fn each_asking_photo_keeps_the_people_its_run_found() {
    let mut s = Session::with_test_masker();
    let (b, c) = (lightcraft_catalog::PhotoId(2), lightcraft_catalog::PhotoId(3));
    people_are(&s, &[LEFT, RIGHT]);
    s.execute("mask.add", &json!({"kind": "people", "phrase": "hair", "at": [0.75, 0.25]})).unwrap();
    s.execute("develop.copy", &json!({"groups": ["masks"]})).unwrap();
    people_are(&s, &[([0.15, 0.2, 0.25, 0.3], [30, 50, 160]), ([0.65, 0.2, 0.75, 0.3], [200, 200, 40])]);
    s.execute("develop.paste", &json!({"ids": [b.0, c.0]})).unwrap();
    assert_eq!((s.people_asks(b).len(), s.people_asks(c).len()), (1, 1));
    s.selection = crate::Selection::single(b);
    let out = s.execute("mask.people.set", &json!({"component": 0, "at": [0.7, 0.8]})).unwrap();
    assert_eq!(out.get("ask"), None, "{out}");
    let MaskShape::People { seg: Some(seg), .. } = people_shape(&s, b) else { panic!("picked") };
    assert!(selects(&seg, 0.7, 0.25) && !selects(&seg, 0.2, 0.25));
    assert_eq!(s.asks_holding_people(), 1, "the answered ask lets its people go; the other photo's keeps its own");
    s.execute("mask.people.useOnAll", &json!({"component": 0})).unwrap();
    assert_eq!(s.asks_holding_people(), 0);
}
