//! Headless tests of masks that need a model: the download offered when it is missing.

use serde_json::json;

use crate::tests_masking::{SETTLE, T, detail, develop};

/// Object without SAM 2.1: the download is offered (never started without a yes), the dialog
/// says why it can't start when no model folder is set, nothing freezes and no empty mask is left
/// behind.
#[test]
fn ai_masks_without_the_model_offer_the_download() {
    use crate::state::Dialog;
    let mut h = detail("panel.masking");
    let model = li_seg::Group::Objects.official().id;
    h.app.session.quick_seg_dir = None;
    let t = std::time::Instant::now();
    let r = h.request("ui.clickWidget", json!({"id": "maskNew:object"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(develop(&h).masks.is_empty());
    assert_eq!(h.app.ui.dialog, Some(Dialog::ModelDownload { model: model.into(), then: Some(("object".into(), "new".into())), error: None }));
    assert_eq!(h.app.model_status(model)["download"], serde_json::Value::Null, "nothing downloads without a yes");
    // no model folder: no Download button (only Close), and an agent confirming anyway gets the
    // reason; the dialog stays
    h.step();
    let r = h.request("ui.clickWidget", json!({"id": "button:dialogOk"}), T);
    assert_eq!(r["ok"], false, "{r}");
    let r = h.request("ui.dialog.confirm", json!({}), T);
    assert_eq!(r["ok"], false, "{r}");
    assert!(r["error"].as_str().unwrap_or_default().contains("no model folder"), "{r}");
    assert!(matches!(h.app.ui.dialog, Some(Dialog::ModelDownload { .. })), "stays open");
    // (the panel's "Mask On" notice sits over the dialog's buttons for a moment: Esc closes it)
    let r = h.request("ui.key", json!({"key": "Escape"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert_eq!(h.app.ui.dialog, None);
    // a click command from an agent gets the not-installed error at once, and the app offers the model
    let dir = std::env::temp_dir().join(format!("lc-ui-no-sam2-{}", std::process::id()));
    h.app.session.quick_seg_dir = Some(dir);
    let e = h.app.run("mask.add", json!({"kind": "object", "points": [[0.5, 0.5]]})).unwrap_err();
    assert!(e.starts_with(lightcraft_engine::segment::NOT_INSTALLED), "{e}");
    assert!(develop(&h).masks.is_empty());
    assert!(t.elapsed() < SETTLE, "{:?}", t.elapsed());
}
