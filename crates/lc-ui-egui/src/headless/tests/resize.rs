use super::*;

#[test]
fn invalid_control_resize_preserves_the_headless_viewport() {
    let mut app = LightcraftApp::new(lightcraft_engine::Session::new(), crate::Services::default());
    app.ui.settings.gpu = false;
    let mut h = Headless::new(app, [480.0, 320.0], 2.0);
    h.step();
    let size = h.size;
    let t = Duration::from_secs(5);
    for bad in [
        json!({"width": 9000, "height": 8000}),
        json!({"width": 1e30, "height": 240}),
        json!({"width": "320", "height": 240}),
        json!({"width": 320, "height": null}),
        json!({"width": true}),
    ] {
        let rejected = h.request("ui.resize", bad, t);
        assert_eq!(rejected["ok"], false, "{rejected}");
        assert_eq!(h.size, size);
    }
    let accepted = h.request("ui.resize", json!({"width": 320, "height": 240}), t);
    assert_eq!(accepted["ok"], true, "{accepted}");
    assert_eq!(h.size, egui::vec2(320.0, 240.0));
    assert_eq!(h.view.size_px(), [640, 480]);
}
