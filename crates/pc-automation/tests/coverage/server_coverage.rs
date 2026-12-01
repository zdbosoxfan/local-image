use photocraft_automation::server::{BatchParams, SaveParams};
use serde_json::json;

#[test]
fn save_params_tiff_layers_rename_and_defaults() {
    let p: SaveParams = serde_json::from_str("{}").unwrap();
    assert_eq!(p.path, None);
    assert_eq!(p.format, None);
    assert_eq!(p.quality, None);
    assert!(!p.tiff_layers);
    assert_eq!(p.index, None);

    let p: SaveParams = serde_json::from_str(r#"{"path":"out.png","format":"png","quality":85,"tiffLayers":true,"index":1}"#).unwrap();
    assert_eq!(p.path.as_deref(), Some("out.png"));
    assert_eq!(p.format.as_deref(), Some("png"));
    assert_eq!(p.quality, Some(85));
    assert!(p.tiff_layers);
    assert_eq!(p.index, Some(1));

    // quality 0 deserializes; doc_save refuses it.
    let p: SaveParams = serde_json::from_str(r#"{"quality":0}"#).unwrap();
    assert_eq!(p.quality, Some(0));
}

#[test]
fn batch_params_requires_steps() {
    assert!(serde_json::from_str::<BatchParams>("{}").is_err());
    let p: BatchParams = serde_json::from_str(r#"{"steps":[{"id":"layer.new.layer","params":{"name":"Ink"}}],"stop_on_error":false}"#).unwrap();
    assert_eq!(p.steps.len(), 1);
    assert_eq!(p.steps[0].id, "layer.new.layer");
    assert_eq!(p.steps[0].params, Some(json!({"name": "Ink"})));
    assert_eq!(p.stop_on_error, Some(false));
}
