//! Headless tests of masks that need a model: the download offered when it is missing, and what
//! a build without it offers.

use serde_json::json;

use crate::tests_masking::{SETTLE, T, detail, develop, exec};

/// Object without the SAM 3 model: the download is offered (never started without a
/// yes), the dialog says why it can't start when no mirror is configured, nothing freezes and no
/// empty mask is left behind.
#[test]
fn ai_masks_without_the_model_offer_the_download() {
    use crate::state::Dialog;
    use lightcraft_engine::segment::Segmenter;
    let mut h = detail("panel.masking");
    let dir = std::env::temp_dir().join(format!("lc-ui-no-sam3-{}", std::process::id()));
    h.app.session.segmenter.dir = Some(dir.clone());
    h.app.session.segmenter.mirrors_file = Some(dir.join("none.txt"));
    if !Segmenter::AVAILABLE {
        // a build without AI masks does not offer Object
        let ids: Vec<&str> = h.app.widgets.iter().map(|(id, _)| id.as_str()).collect();
        assert!(ids.contains(&"maskNew:subject"), "{ids:?}");
        assert!(!ids.contains(&"maskNew:object"), "{ids:?}");
        return;
    }
    let t = std::time::Instant::now();
    let r = h.request("ui.clickWidget", json!({"id": "maskNew:object"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(develop(&h).masks.is_empty());
    assert_eq!(
        h.app.ui.dialog,
        Some(Dialog::ModelDownload { model: lightcraft_engine::segment::MODEL_ID.into(), then: Some(("object".into(), "new".into())), error: None })
    );
    assert!(!h.app.session.segmenter.download_status().running, "nothing downloads without a yes");
    if h.app.session.segmenter.mirrors().is_empty() {
        // no location configured in this build: no Download button (only Close), and an agent
        // confirming anyway gets the reason; the dialog stays
        h.step();
        let r = h.request("ui.clickWidget", json!({"id": "button:dialogOk"}), T);
        assert_eq!(r["ok"], false, "{r}");
        let r = h.request("ui.dialog.confirm", json!({}), T);
        assert_eq!(r["ok"], false, "{r}");
        assert!(r["error"].as_str().unwrap_or_default().contains("LIGHTCRAFT_SAM3_MIRRORS"), "{r}");
        assert!(matches!(h.app.ui.dialog, Some(Dialog::ModelDownload { .. })), "stays open");
    } else {
        // with a mirror: Download starts it in the background (here it fails: nothing listens)
        let r = h.request("ui.clickWidget", json!({"id": "button:dialogOk"}), T);
        assert_eq!(r["ok"], true, "{r}");
    }
    // (a frame with the message laid out, so the buttons are where they are drawn)
    h.step();
    h.step();
    let r = h.request("ui.clickWidget", json!({"id": "button:dialogCancel"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(h.app.ui.dialog, None);
    // a click command from an agent gets the not-installed error at once, and the app offers the model
    let e = h.app.run("mask.add", json!({"kind": "object", "points": [[0.5, 0.5]]})).unwrap_err();
    assert!(e.starts_with(lightcraft_engine::segment::NOT_INSTALLED), "{e}");
    assert!(develop(&h).masks.is_empty());
    assert!(t.elapsed() < SETTLE, "{:?}", t.elapsed());
}

/// A build without SAM 3 offers no Object component under a mask's + and − menus either; the
/// menus' other components stay.
#[test]
fn a_build_without_ai_masks_offers_no_object_or_describe_component() {
    if lightcraft_engine::segment::Segmenter::AVAILABLE {
        return;
    }
    let mut h = detail("panel.masking");
    exec(&mut h, "mask.add", json!({"kind": "radial"}));
    h.step();
    for (button, op) in [("button:maskPlus:1", "add"), ("button:maskMinus:1", "subtract")] {
        let r = h.request("ui.clickWidget", json!({"id": button}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.step();
        let ids: Vec<&str> = h.app.widgets.iter().map(|(id, _)| id.as_str()).filter(|id| id.starts_with("maskComp:")).collect();
        assert!(ids.contains(&format!("maskComp:{op}:brush").as_str()), "{ids:?}");
        assert!(!ids.iter().any(|id| id.ends_with(":object")), "{ids:?}");
        h.request("ui.key", json!({"key": "Escape"}), T);
        h.step();
    }
}
