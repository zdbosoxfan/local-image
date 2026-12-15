use super::*;
#[test]
fn layer_skin_tone_controls_are_routed() {
    let tools = LayerTools::default().set_controls((5000.0, 0.0), &[("skinTone.uniformity".into(), 25.0)]).unwrap();
    assert_eq!(tools.skin_tone.unwrap().uniformity, 25.0);
}
#[test]
fn denoise_references_reject_invalid_non_null_values() {
    use serde_json::json;
    for ai in [json!({}), json!({"key":"bad", "source":"bad"}), json!(5)] {
        assert!(serde_json::from_value::<Enhance>(json!({"ai": ai})).is_err());
    }
    assert!(serde_json::from_value::<Enhance>(json!({"ai":null})).unwrap().ai.is_none());
    let value = Enhance {
        ai: Some(DenoiseRef {
            model: DenoiseModel::Raw,
            preview: false,
            key: AiKey(7),
            source: AiKey(9),
            raw: 5,
            region: Some([0.1, 0.2, 0.3, 0.4]),
        }),
        ..Default::default()
    };
    assert_eq!(serde_json::from_value::<Enhance>(serde_json::to_value(value).unwrap()).unwrap(), value);
}
#[test]
fn full_document_loads_when_new_marker_is_unknown() {
    let d = DevelopSettings {
        masks: vec![Mask {
            components: vec![MaskComponent { enabled: true, name: None, op: MaskOp::Add, invert: false, shape: MaskShape::Full }],
            ..Default::default()
        }],
        ..Default::default()
    };
    let mut json = serde_json::to_value(&d).unwrap();
    let shape = json["masks"][0]["components"][0]["shape"].clone();
    assert_eq!(shape["kind"], "brush");
    // This is the exact pre-Full variant schema: unknown fields are ignored by serde.
    #[derive(Deserialize)]
    #[serde(tag = "kind", rename_all = "camelCase")]
    enum OlderShape {
        Brush { strokes: Vec<BrushStroke> },
    }
    #[derive(Deserialize)]
    struct OlderComponent {
        shape: OlderShape,
    }
    #[derive(Deserialize)]
    struct OlderMask {
        components: Vec<OlderComponent>,
    }
    #[derive(Deserialize)]
    struct OlderDevelop {
        masks: Vec<OlderMask>,
        light: Light,
    }
    let legacy: OlderDevelop = serde_json::from_value(json.clone()).unwrap();
    assert_eq!(legacy.light, d.light);
    assert!(matches!(&legacy.masks[0].components[0].shape,OlderShape::Brush { strokes } if strokes.is_empty()));
    let OlderShape::Brush { strokes } = serde_json::from_value(shape.clone()).unwrap();
    assert!(strokes.is_empty());
    assert_eq!(serde_json::from_value::<DevelopSettings>(json.clone()).unwrap(), d);
    // Simulate the downgrade writing its known fields back. The complete document still
    // loads, retains settings, and safely maps coverage to an empty brush.
    json["masks"][0]["components"][0]["shape"].as_object_mut().unwrap().remove("full");
    let old = serde_json::from_value::<DevelopSettings>(json).unwrap();
    assert!(matches!(&old.masks[0].components[0].shape,MaskShape::Brush { strokes } if strokes.is_empty()));
}
#[test]
fn layer_used_set_excludes_global_only_tools() {
    let tools = LayerTools {
        vignette: Some(Default::default()),
        grain: Some(Default::default()),
        treatment: Some(Treatment::Bw),
        bw_mix: Some(Default::default()),
        light: Some(Default::default()),
        ..Default::default()
    };
    assert_eq!(tools.used_keys(), vec!["light"]);
}
#[test]
fn old_settings_and_profile_copy_roundtrip_camera_and_lens_profiles() {
    let old: DevelopSettings = serde_json::from_str(r#"{"light":{"exposure":1}}"#).unwrap();
    assert!(old.camera_profile.is_empty());
    assert!(old.lens_profile.is_empty());
    let mut custom = old.clone();
    custom.camera_profile = "dcp:custom".into();
    custom.lens_profile = "lcp:custom".into();
    assert_eq!(serde_json::from_str::<DevelopSettings>(&serde_json::to_string(&custom).unwrap()).unwrap(), custom);
    let copy = crate::extract_groups(&custom, &[crate::SettingsGroup::Profile, crate::SettingsGroup::Optics]);
    assert_eq!(old.merged(&copy).unwrap().camera_profile, "dcp:custom");
    let reset = crate::extract_groups(&old, &[crate::SettingsGroup::Profile, crate::SettingsGroup::Optics]);
    let restored = custom.merged(&reset).unwrap();
    assert!(restored.camera_profile.is_empty());
    assert!(restored.lens_profile.is_empty());
    assert_ne!(old.hash64(), custom.hash64());
}
