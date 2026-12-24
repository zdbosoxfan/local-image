//! AI settings (Remove spots, Denoise, adaptive masks): round-trips, older edits, and what copies carry.

use serde_json::json;

use crate::{AiPatch, DevelopSettings, SettingsGroup, Spot, SpotMode, extract_groups};

fn old_json() -> serde_json::Value {
    let mut v = DevelopSettings::default().to_json();
    v["spots"] = json!([{"mode": "heal", "points": [{"x": 0.2, "y": 0.3}], "size": 0.02, "feather": 50.0, "opacity": 100.0, "source_offset": {"x": 0.05, "y": 0.0}}]);
    v["enhance"] = json!({"denoise": 0.0, "raw_details": false, "super_resolution": false});
    v
}

#[test]
fn older_settings_load_and_serialize_unchanged() {
    let v = old_json();
    let s = DevelopSettings::from_json(&v).unwrap();
    assert_eq!(s.spots[0].mode, SpotMode::Heal);
    assert!(s.spots[0].polygon.is_empty() && s.spots[0].mask.is_none() && s.spots[0].patch.is_none());
    // A zero denoise strength is left out when serialized.
    let mut expected = v.clone();
    expected["enhance"].as_object_mut().unwrap().remove("denoise");
    assert_eq!(s.to_json(), expected);
    assert_eq!(DevelopSettings::from_json(&s.to_json()).unwrap().hash64(), s.hash64());
}

fn ai() -> DevelopSettings {
    let mut s = DevelopSettings::from_json(&old_json()).unwrap();
    s.spots.push(Spot {
        mode: SpotMode::Ai,
        points: vec![lightcraft_geom::Point::new(0.5, 0.5)],
        polygon: vec![],
        mask: Some(3),
        patch: Some(AiPatch {
            orientation: Default::default(),
            key: "ab".repeat(16),
            source: "cd".repeat(16),
            rect: [0.4, 0.4, 0.6, 0.6],
            engine: "klein".into(),
            seed: 42,
            geometry: "g".into(),
        }),
        ..Default::default()
    });
    s
}

#[test]
fn ai_spots_round_trip_and_denoise_restore_compatibility() {
    let s = ai();
    let v = s.to_json();
    assert_eq!(v["spots"][1]["mode"], "ai");
    assert_eq!(v["spots"][1]["patch"]["engine"], "klein");
    assert_eq!(DevelopSettings::from_json(&v).unwrap(), s);
    let mut bad = v.clone();
    bad["enhance"]["ai"] = json!({"key": "xyz", "source": null});
    bad["enhance"]["denoise"] = json!(100);
    assert!(DevelopSettings::from_json(&bad).is_err(), "malformed non-null references must not be silently lost");
    bad["enhance"]["ai"] = serde_json::Value::Null;
    let restored = DevelopSettings::from_json(&bad).unwrap();
    assert!(restored.enhance.ai.is_none(), "null references still load");
    assert_eq!(restored.enhance.denoise, 100.0);
    assert_eq!(s.to_json_full()["enhance"]["denoise"], 0.0);
}

#[test]
fn copies_leave_photo_bound_ai_results_behind() {
    let s = ai();
    let c = extract_groups(&s, &[SettingsGroup::Spots, SettingsGroup::Detail]);
    let spots = c["spots"].as_array().unwrap();
    assert_eq!(spots.len(), 1, "the heal spot is copied, the AI spot is not");
    assert_eq!(spots[0]["mode"], "heal");
    assert!(c["enhance"].get("ai").is_none());
}

/// Pasting, syncing or applying a preset with the Remove group keeps the target photo's own AI
/// removals and replaces only its Remove / Heal / Clone spots.
#[test]
fn pasted_spots_keep_the_targets_ai_removals() {
    let target = ai(); // a heal spot and an AI spot
    let clone = Spot { mode: SpotMode::Clone, points: vec![lightcraft_geom::Point::new(0.8, 0.8)], ..Default::default() };
    let source = DevelopSettings { spots: vec![clone], ..Default::default() };
    let clip = extract_groups(&source, &[SettingsGroup::Spots]);
    let pasted = crate::apply_partial(&target, &clip, 1.0);
    assert_eq!(pasted.spots.len(), 2, "{:?}", pasted.spots);
    assert_eq!(pasted.spots[0], target.spots[1], "the AI removal stays as it was");
    assert_eq!(pasted.spots[1].mode, SpotMode::Clone, "the heal spot is replaced by the pasted clone spot");
    // a preset holding spots, at a partial amount, likewise
    let preset = crate::Preset { id: "p".into(), name: "P".into(), group: "G".into(), settings: clip.clone(), favorite: false, builtin: false };
    let applied = preset.apply(&target, 0.7);
    assert!(applied.spots.iter().filter(|x| x.is_ai()).count() == 1 && applied.spots.iter().any(|x| x.mode == SpotMode::Clone));
    // pasting "no spots" clears the others but not the AI removal
    let none = extract_groups(&DevelopSettings::default(), &[SettingsGroup::Spots]);
    assert_eq!(crate::apply_partial(&target, &none, 1.0).spots, vec![target.spots[1].clone()]);
    // the photo's own settings read back (with its AI spot): not doubled
    let own = json!({"spots": target.to_json()["spots"]});
    assert_eq!(crate::apply_partial(&target, &own, 1.0).spots.iter().filter(|x| x.is_ai()).count(), 1);
    // settings without a spots key leave every spot alone
    assert_eq!(crate::apply_partial(&target, &json!({"light": {"exposure": 1.0}}), 1.0).spots, target.spots);
}

#[test]
fn ai_denoise_settings_roundtrip_and_copies_keep_only_controls() {
    use crate::{AiKey, DenoiseModel, DenoiseRef};
    let mut s = DevelopSettings::default();
    s.enhance.denoise = 67.0;
    s.enhance.denoise_model = DenoiseModel::Rgb;
    s.enhance.ai = Some(DenoiseRef { key: AiKey(123), source: AiKey(456), model: DenoiseModel::Rgb, preview: true, raw: 0, region: None });
    assert_eq!(DevelopSettings::from_json(&s.to_json()).unwrap(), s);
    let copied = extract_groups(&s, &[SettingsGroup::Detail]);
    assert!(copied["enhance"].get("ai").is_none());
    assert_eq!(copied["enhance"]["denoise"], 67.0);
}

#[test]
fn raw_denoiser_choice_persists_copies_and_defaults_to_rawnind() {
    use crate::RawDenoiser;
    let mut s = DevelopSettings::default();
    assert_eq!(DevelopSettings::from_json(&old_json()).unwrap().enhance.raw_denoiser, RawDenoiser::RawNind, "an older edit runs RawNIND");
    assert!(s.to_json()["enhance"].get("raw_denoiser").is_none(), "the default is not written");
    s.enhance.raw_denoiser = RawDenoiser::GreycardBest;
    assert_eq!(s.to_json()["enhance"]["raw_denoiser"], "greycardBest");
    assert_eq!(DevelopSettings::from_json(&s.to_json()).unwrap(), s);
    assert_eq!(extract_groups(&s, &[SettingsGroup::Detail])["enhance"]["raw_denoiser"], "greycardBest");
}

#[test]
fn copied_masks_drop_segmentation_and_detail_but_keep_their_shape() {
    use crate::{Mask, MaskComponent, MaskShape, SegMask};
    use lightcraft_geom::Point;
    let seg = SegMask::from_logits(2, &[4.0; 4]);
    let shapes = vec![
        MaskShape::Subject { seg: Some(seg.clone()) },
        MaskShape::Sky { seg: Some(seg.clone()), hint: vec![], exclude: vec![] },
        MaskShape::Background { seg: Some(seg.clone()) },
        MaskShape::DepthRange { lo: 0.2, hi: 0.8, feather: 0.1, seg: Some(seg.clone()) },
        MaskShape::Object {
            hint: vec![Point::new(0.2, 0.3)],
            exclude: vec![],
            boxes: vec![],
            seg: Some(seg.clone()),
            detail: vec![seg.clone()],
            edge: 4.0,
        },
        MaskShape::Prompt { text: "the tree".into(), seg: Some(seg.clone()), detail: vec![seg], edge: 4.0 },
        MaskShape::Linear { start: Point::new(0.0, 0.0), end: Point::new(1.0, 1.0) },
    ];
    let source = DevelopSettings {
        masks: vec![Mask {
            id: 1,
            components: shapes
                .into_iter()
                .map(|shape| MaskComponent { enabled: true, name: None, op: Default::default(), invert: false, shape })
                .collect(),
            ..Default::default()
        }],
        ..Default::default()
    };
    let clip = extract_groups(&source, &[SettingsGroup::Masks]);
    for comp in clip["masks"][0]["components"].as_array().unwrap() {
        assert!(comp["shape"].get("seg").is_none(), "copied selection must be recomputed on its target");
        assert!(comp["shape"].get("detail").is_none());
    }
    let copied = crate::apply_partial(&DevelopSettings::default(), &clip, 1.0);
    assert_eq!(copied.masks[0].components.len(), 7);
    let MaskShape::Object { hint, edge, .. } = &copied.masks[0].components[4].shape else { panic!() };
    assert_eq!(hint, &[Point::new(0.2, 0.3)]);
    assert_eq!(*edge, 4.0);
    assert_eq!(source.masks[0].components[6], copied.masks[0].components[6]);
    assert_eq!(DevelopSettings::from_json(&source.to_json()).unwrap(), source, "native save retains masks");
}

#[test]
fn reapplying_an_adaptive_preset_keeps_the_target_mask_once() {
    use crate::{Mask, MaskComponent, MaskShape, SegMask};
    let mut mask = Mask {
        id: 1,
        name: "Subject".into(),
        components: vec![MaskComponent { enabled: true, name: None, op: Default::default(), invert: false, shape: MaskShape::Subject { seg: None } }],
        ..Default::default()
    };
    let source = DevelopSettings { masks: vec![mask.clone()], ..Default::default() };
    let preset = crate::Preset::from_settings("adaptive", "Adaptive", "User", &source, &[SettingsGroup::Masks]);
    mask.components[0].shape = MaskShape::Subject { seg: Some(SegMask::from_logits(2, &[4.0; 4])) };
    let target = DevelopSettings { masks: vec![mask], ..Default::default() };
    assert_eq!(preset.apply(&target, 1.0).masks, target.masks, "recomputed target masks retain their cache and do not duplicate");
}

/// Masks written before per-shape switches, people selections and pick boxes (one component per
/// shape kind, and a first component that subtracts) read and write back byte for byte, so the
/// new fields are invisible until used.
#[test]
fn older_mask_components_write_back_unchanged() {
    use crate::MaskComponent;
    let seg = serde_json::to_string(&crate::SegMask::from_logits(1, &[2.0])).unwrap();
    let shapes = [
        // Full is written as an empty brush (keys sorted: it is written through a JSON value)
        r#"{"full":true,"kind":"brush","strokes":[]}"#.to_string(),
        r#"{"kind":"brush","strokes":[{"points":[{"x":0.2,"y":0.3}],"size":0.03,"feather":50.0,"flow":100.0,"density":100.0,"erase":false,"auto_mask":false}]}"#.into(),
        r#"{"kind":"linear","start":{"x":0.5,"y":0.25},"end":{"x":0.5,"y":0.6}}"#.into(),
        r#"{"kind":"radial","center":{"x":0.5,"y":0.5},"rx":0.22,"ry":0.16,"angle":0.0,"feather":50.0,"invert":false}"#.into(),
        r#"{"kind":"colorRange","samples":[[0.5,0.1,-0.1]],"refine":50.0}"#.into(),
        r#"{"kind":"luminanceRange","lo":0.6,"hi":1.0,"lo_feather":0.1,"hi_feather":0.1}"#.into(),
        format!(r#"{{"kind":"depthRange","lo":0.0,"hi":0.45,"feather":0.15,"seg":{seg}}}"#),
        format!(r#"{{"kind":"subject","seg":{seg}}}"#),
        format!(r#"{{"kind":"sky","seg":{seg}}}"#),
        r#"{"kind":"sky"}"#.into(),
        format!(r#"{{"kind":"background","seg":{seg}}}"#),
        format!(r#"{{"kind":"object","hint":[{{"x":0.4,"y":0.5}}],"exclude":[{{"x":0.6,"y":0.5}}],"seg":{seg},"detail":[{seg}],"edge":-20.0}}"#),
        format!(r#"{{"kind":"prompt","text":"hair","seg":{seg}}}"#),
        r#"{"kind":"people","person":1,"parts":["face","hair"]}"#.into(),
        format!(r#"{{"kind":"landscape","class":"water","seg":{seg}}}"#),
    ];
    for (i, shape) in shapes.iter().enumerate() {
        let op = if i == 0 { "subtract" } else { "add" };
        let old = format!(r#"{{"op":"{op}","invert":false,"shape":{shape}}}"#);
        let component: MaskComponent = serde_json::from_str(&old).unwrap();
        assert!(component.enabled, "{old}");
        assert_eq!(serde_json::to_string(&component).unwrap(), old);
    }
}

/// A switched-off component, a people selection with its person and detail, sky picks, object
/// boxes and a stroke that covers by stroke round-trip; the switch is written only when off.
#[test]
fn new_mask_fields_round_trip() {
    use crate::{MaskComponent, MaskShape, PersonPick, PersonSignature, SegMask};
    use lightcraft_geom::Point;
    let seg = SegMask::from_logits(2, &[4.0; 4]);
    let shapes = [
        MaskShape::People {
            person: 0,
            parts: vec!["facial skin".into()],
            seg: Some(seg.clone()),
            pick: Some(PersonPick {
                at: Point::new(0.3, 0.4),
                signature: Some(PersonSignature { kind: "a later kind".into(), values: vec![0.5, -1.0] }),
                picture: Some("ab".repeat(16)),
            }),
            detail: vec![seg.clone()],
        },
        MaskShape::Sky { seg: Some(seg.clone()), hint: vec![Point::new(0.1, 0.1)], exclude: vec![Point::new(0.9, 0.2)] },
        MaskShape::Object {
            hint: vec![],
            exclude: vec![],
            boxes: vec![[Point::new(0.1, 0.2), Point::new(0.5, 0.6)]],
            seg: Some(seg),
            detail: vec![],
            edge: 0.0,
        },
        MaskShape::Brush {
            strokes: vec![
                crate::BrushStroke { points: vec![Point::new(0.2, 0.3)], by_stroke: true, ..Default::default() },
                crate::BrushStroke::default(),
            ],
        },
    ];
    for shape in shapes {
        for enabled in [true, false] {
            let component = MaskComponent { name: None, op: Default::default(), invert: false, enabled, shape: shape.clone() };
            let json = serde_json::to_value(&component).unwrap();
            assert_eq!(json.get("enabled"), (!enabled).then_some(&serde_json::json!(false)));
            assert_eq!(serde_json::from_value::<MaskComponent>(json).unwrap(), component);
        }
    }
}

/// Reapplying an adaptive preset compares people selections without their cached pixels.
#[test]
fn reapplying_a_people_preset_ignores_the_cached_selection() {
    use crate::{Mask, MaskComponent, MaskShape, SegMask};
    let people = |seg: Option<SegMask>, detail: Vec<SegMask>| MaskShape::People { person: 0, parts: vec!["hair".into()], seg, pick: None, detail };
    let mut mask = Mask {
        id: 1,
        name: "Hair".into(),
        components: vec![MaskComponent { enabled: true, name: None, op: Default::default(), invert: false, shape: people(None, vec![]) }],
        ..Default::default()
    };
    let source = DevelopSettings { masks: vec![mask.clone()], ..Default::default() };
    let preset = crate::Preset::from_settings("people", "People", "User", &source, &[SettingsGroup::Masks]);
    let seg = SegMask::from_logits(2, &[4.0; 4]);
    mask.components[0].shape = people(Some(seg.clone()), vec![seg]);
    let target = DevelopSettings { masks: vec![mask], ..Default::default() };
    assert_eq!(preset.apply(&target, 1.0).masks, target.masks);
}

/// A preset saved from a People part picked on one person selects the part on everyone: the
/// person (their signature and the photo's hash) stays with the photo, as Copy keeps it for paste
/// and sync. Reapplied where a person was picked on its mask, it adds no second one.
#[test]
fn a_people_preset_leaves_the_person_behind() {
    use crate::{Mask, MaskComponent, MaskShape, PersonPick, PersonSignature};
    let pick = PersonPick {
        at: lightcraft_geom::Point::new(0.4, 0.3),
        signature: Some(PersonSignature { kind: "colors-1".into(), values: vec![0.5; 4] }),
        picture: Some("source".into()),
    };
    let people = |pick| MaskShape::People { person: 0, parts: vec!["hair".into()], seg: None, pick, detail: vec![] };
    let hair = |pick| Mask {
        id: 1,
        name: "Hair".into(),
        components: vec![MaskComponent { enabled: true, name: None, op: Default::default(), invert: false, shape: people(pick) }],
        ..Default::default()
    };
    let source = DevelopSettings { masks: vec![hair(Some(pick.clone()))], ..Default::default() };
    let copied = extract_groups(&source, &[SettingsGroup::Masks]);
    assert!(copied["masks"][0]["components"][0]["shape"]["pick"].is_object());
    let preset = crate::Preset::from_settings("hair", "Hair", "User", &source, &[SettingsGroup::Masks]);
    assert!(preset.settings["masks"][0]["components"][0]["shape"].get("pick").is_none());
    // a preset saved with the person still leaves it behind when applied
    let older = crate::Preset { settings: copied, ..preset.clone() };
    let applied = older.apply(&DevelopSettings::default(), 1.0);
    assert_eq!(applied.masks[0].components[0].shape, people(None));
    let target = DevelopSettings { masks: vec![hair(Some(pick))], ..Default::default() };
    assert_eq!(preset.apply(&target, 1.0).masks, target.masks);
}
