//! Photo > Edit In when the other application does not start.

use serde_json::json;

use crate::headless::Headless;
use crate::tests_masking::T;
use crate::{LightcraftApp, Services};

/// An editor that can't be started is the error of Edit In, with no message that the copy was opened.
#[test]
fn edit_in_reports_an_editor_that_does_not_start() {
    let dir = std::env::temp_dir().join(format!("lc-ui-ext-fail-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let services = Services { open_with: Some(Box::new(|_: &str, _: &str| Err("no such application".into()))), ..Default::default() };
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo().with_fs(), services);
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    h.app.ui.settings.external_editor = "Other Editor".into();
    let r = h.request("engine.execute", json!({"command": "photo.editInExternal", "params": {"dir": dir.to_string_lossy()}}), T);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(r["ok"], false, "{r}");
    assert!(r.to_string().contains("no such application"), "{r}");
    assert!(!h.app.ui.toast.as_ref().is_some_and(|(text, _)| text.contains("opened for editing")), "{:?}", h.app.ui.toast);
}
