//! Paths panel rows driven through the real panel UI.

use egui_kittest::kittest::Queryable;
use serde_json::json;

use super::paths_panel;
use super::tests::app;
use crate::PhotocraftApp;

#[test]
fn double_clicking_the_work_path_saves_it_under_a_free_name() {
    let mut app = app();
    let path = json!({"subpaths": []});
    for name in ["Path 1", "Path 2", "work"] {
        app.run("path.set", json!({"name": name, "path": path})).unwrap();
    }
    app.run("path.delete", json!({"name": "Path 1"})).unwrap();
    let mut h = egui_kittest::Harness::builder()
        .with_size(egui::vec2(300., 300.))
        .with_step_dt(1. / 60.)
        .build_ui_state(|ui, app: &mut PhotocraftApp| paths_panel(app, ui), app);
    PhotocraftApp::setup_context(&h.ctx, crate::theme::ThemeKind::Studio);
    h.run_steps(2);
    let row = h.get_by_label("Work Path");
    row.click();
    row.click();
    h.run_steps(2);
    let app = h.state();
    assert!(!app.ui.status_error, "{}", app.ui.status);
    let doc = &app.session.active().unwrap().doc;
    assert!(doc.work_path.is_none());
    assert_eq!(doc.paths.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["Path 2", "Path 3"]);
}
