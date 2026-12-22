use super::*;
use lightcraft_engine::Session;

/// Run the import in progress to its end.
fn finish_import(app: &mut LightcraftApp, ctx: &egui::Context) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while app.import.is_some() && std::time::Instant::now() < deadline {
        tick(app, ctx);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(app.import.is_none(), "the import ends");
}

/// A watched photo whose copy fails is announced, waits, and arrives once its folder can be made.
#[test]
fn auto_import_shows_a_placement_failure_and_retries_after_repair() {
    let root = std::env::temp_dir().join(format!("li-auto-import-retry-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (lib, watch) = (root.join("Library"), root.join("Watch"));
    std::fs::create_dir_all(&watch).unwrap();
    let image = li_raster::Rgba8::filled(2, 2, [120, 30, 80, 255]);
    let bytes = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&image), &Default::default()).unwrap();
    std::fs::write(watch.join("w.png"), bytes).unwrap();
    let folder = watch.to_string_lossy().into_owned();
    let mut app = LightcraftApp::new(Session::new().with_fs(), Default::default());
    app.session.clock = Box::new(|| "2026-01-14T05:58:48".to_string());
    app.session.open_library(&lib, false).unwrap();
    app.session.import_defaults.auto_folder = Some(folder.clone());
    app.session.import_defaults.auto_copy = true;
    // a file where the year's folder goes: the copy has nowhere to go
    let blocked = lib.join("Originals").join("2026");
    std::fs::create_dir_all(lib.join("Originals")).unwrap();
    std::fs::write(&blocked, "not a folder").unwrap();
    let ctx = egui::Context::default();
    let list = |app: &mut LightcraftApp| auto_listed(app, lightcraft_engine::cmd::library::list_auto_import_folder(&folder));
    // two listings import a file: the first notes its size, the second finds it unchanged
    list(&mut app);
    list(&mut app);
    finish_import(&mut app, &ctx);
    let toast = app.ui.toast.as_ref().map(|t| t.0.as_str()).unwrap_or_default();
    assert!(toast.contains("Auto Import") && toast.contains("failed"), "{toast}");
    assert_eq!(app.session.catalog.len(), 0);
    assert!(app.ui.auto_import_at > ctx.input(|i| i.time), "the next listing waits");
    std::fs::remove_file(&blocked).unwrap();
    list(&mut app);
    finish_import(&mut app, &ctx);
    assert_eq!(app.session.catalog.len(), 1);
    assert!(blocked.join("2026-01-14").join("w.png").is_file());
    app.session.close_library().unwrap();
    let _ = std::fs::remove_dir_all(root);
}
