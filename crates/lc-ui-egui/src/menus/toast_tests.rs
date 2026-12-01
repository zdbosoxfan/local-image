use super::*;

/// A menu command's toast is timed by the app's clock, so it still shows after the app has
/// run for longer than the toast lasts.
#[test]
fn menu_command_toasts_show_after_a_while() {
    let dir = std::env::temp_dir().join(format!("lc-menu-toast-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let gpx = dir.join("walk.gpx");
    std::fs::write(
        &gpx,
        r#"<?xml version="1.0"?><gpx version="1.1" creator="test" xmlns="http://www.topografix.com/GPX/1/1"><trk><trkseg><trkpt lat="46.0" lon="7.0"><time>2026-05-01T10:00:00Z</time></trkpt></trkseg></trk></gpx>"#,
    )
    .unwrap();
    let services = crate::Services { png: None, ..Default::default() };
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), services);
    let mut h = crate::headless::Headless::new(app, [1000.0, 700.0], 1.0);
    for _ in 0..600 {
        h.step();
    }
    let timeout = std::time::Duration::from_secs(10);
    let tracklog = json!({"path": gpx.to_string_lossy(), "offset": 0});
    for (command, params, prefix) in [("view.autoAdvance", json!({}), "Auto Advance"), ("photo.tagFromTracklog", tracklog, "Tagged")] {
        let r = h.request("engine.execute", json!({"command": command, "params": params}), timeout);
        assert_eq!(r["ok"], true, "{command}: {r}");
        h.step();
        h.step();
        assert!(h.app.ui.toast.as_ref().is_some_and(|t| t.0.starts_with(prefix)), "{command}: {:?}", h.app.ui.toast);
    }
    let _ = std::fs::remove_dir_all(&dir);
}
