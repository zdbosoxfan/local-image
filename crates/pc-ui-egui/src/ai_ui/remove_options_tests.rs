use super::*;

#[test]
fn remove_confirm_default_preserves_explicit_saved_immediate_choice() {
    // Owner decision: brush, adjust, then confirm. Apply-on-release is an opt-in.
    assert!(!AiOptions::default().remove_immediately);
    assert!(!serde_json::from_value::<AiOptions>(json!({})).unwrap().remove_immediately);
    let immediate: AiOptions = serde_json::from_value(json!({"remove_immediately": true})).unwrap();
    assert!(immediate.remove_immediately);
    assert!(serde_json::from_value::<AiOptions>(serde_json::to_value(immediate).unwrap()).unwrap().remove_immediately);
}
