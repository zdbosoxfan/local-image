use super::*;
use std::sync::{Arc, Mutex};

#[test]
fn copied_file_paste_decodes_on_a_cancellable_job() {
    let path = std::env::temp_dir().join(format!("li-clipboard-worker-{}.ppm", std::process::id()));
    std::fs::write(&path, b"P6\n1 1\n255\n\xff\0\0").unwrap();
    let text = path.to_string_lossy().to_string();
    let mut app = PhotocraftApp::new(Session::new(), Services { clipboard_get_files: Some(Box::new(move || vec![text.clone()])), ..Default::default() });
    app.session.execute("file.new", serde_json::json!({"width":16,"height":16})).unwrap();
    let before = app.session.active().unwrap().doc.layer_count();
    let value = app.run("edit.paste", serde_json::json!({})).unwrap();
    assert_eq!(value["pending"], true);
    assert_eq!(app.session.active().unwrap().doc.layer_count(), before);
    let id = photocraft_engine::jobs::JobId(value["job"].as_u64().unwrap());
    app.session.cancel_job(id);
    app.session.join_cancelled_jobs();
    assert_eq!(app.session.active().unwrap().doc.layer_count(), before);
    let value = app.run("edit.paste", serde_json::json!({})).unwrap();
    app.session.wait_job(photocraft_engine::jobs::JobId(value["job"].as_u64().unwrap())).unwrap();
    assert_eq!(app.session.active().unwrap().doc.layer_count(), before + 1);
    assert!(app.session.undo());
    assert_eq!(app.session.active().unwrap().doc.layer_count(), before);
    std::fs::remove_file(path).unwrap();
}
#[test]
fn os_clipboard_bridge() {
    let os: OsClip = Arc::default();
    let (a, b) = (os.clone(), os.clone());
    let services = Services {
        clipboard_set_image: Some(Box::new(move |w: u32, h: u32, px: &[u8]| {
            *a.lock().unwrap() = Some((w, h, px.to_vec()));
            Ok(())
        })),
        clipboard_get_image: Some(Box::new(move || b.lock().unwrap().clone())),
        ..Default::default()
    };
    let mut app = PhotocraftApp::new(Session::new(), services);
    app.session.execute("file.new", serde_json::json!({"width": 64, "height": 64})).unwrap();
    app.sync_views();
    app.run("select.rect", serde_json::json!({"x": 0, "y": 0, "width": 8, "height": 4})).unwrap();
    app.run("edit.copy", serde_json::json!({})).unwrap();
    let (w, h, px) = os.lock().unwrap().clone().unwrap();
    assert_eq!((w, h, px.len()), (8, 4, 8 * 4 * 4));
    // Our own image comes back unchanged (no re-import, keeps the original position).
    assert!(!app.import_os_clipboard());
    // Another app puts a 3×2 red image on the clipboard: ⌘V pastes it.
    *os.lock().unwrap() = Some((3, 2, [255u8, 0, 0, 255].repeat(6)));
    app.run("edit.paste", serde_json::json!({})).unwrap();
    let st = app.session.active().unwrap();
    let surf = st.doc.layer(st.active_layer.unwrap()).unwrap().surface().unwrap();
    assert_eq!(surf.content_bounds().width(), 3);
}

type OsClip = Arc<Mutex<Option<(u32, u32, Vec<u8>)>>>;

/// An app whose OS clipboard is `os`, counting every read in `reads`.
fn app_with_os_clipboard(os: &OsClip, reads: &Arc<std::sync::atomic::AtomicUsize>) -> PhotocraftApp {
    let (b, n) = (os.clone(), reads.clone());
    let get = move || {
        n.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        b.lock().unwrap().clone()
    };
    let mut app = PhotocraftApp::new(Session::new(), Services { clipboard_get_image: Some(Box::new(get)), ..Default::default() });
    app.session.execute("file.new", serde_json::json!({"width": 64, "height": 64})).unwrap();
    app.sync_views();
    app
}

/// Paste is enabled from the clipboard service alone (no read); the explicit paste imports
/// the OS image, once, and centres it in the view like Photoshop does for foreign clipboard
/// content.
#[test]
fn external_clipboard_enables_and_centres_paste() {
    let (os, reads) = (OsClip::default(), Arc::default());
    let mut app = app_with_os_clipboard(&os, &reads);
    *os.lock().unwrap() = Some((4, 4, [255u8, 0, 0, 255].repeat(16)));
    assert!(app.session.clipboard.is_none());
    assert!(crate::menus::is_enabled(&app, "edit.paste"));
    assert!(crate::menus::is_enabled(&app, "edit.pasteSpecial.pasteInPlace"));
    assert_eq!(reads.load(std::sync::atomic::Ordering::SeqCst), 0, "enablement never reads the clipboard");
    app.ui.views[0].center = [40.0, 20.0];
    let r = crate::menus::invoke(&mut app, &egui::Context::default(), "edit.paste", serde_json::json!({})).unwrap();
    assert_eq!(r["offset"], serde_json::json!([38, 18]), "external image is centred in the view: {r}");
    assert_eq!(reads.load(std::sync::atomic::Ordering::SeqCst), 1, "one read per explicit paste");
    // Without a clipboard service Paste greys until something is copied in the app.
    let mut plain = PhotocraftApp::new(Session::new(), Services::default());
    plain.session.execute("file.new", serde_json::json!({"width": 8, "height": 8})).unwrap();
    assert!(!crate::menus::is_enabled(&plain, "edit.paste"));
}

/// #368: an image copied in another app opens as a document of its own, from File › New
/// from Clipboard or from Paste with nothing open.
#[test]
fn os_clipboard_image_becomes_a_new_document() {
    let (os, reads) = (OsClip::default(), Arc::new(std::sync::atomic::AtomicUsize::new(0)));
    let (b, n) = (os.clone(), Arc::clone(&reads));
    let get = move || {
        n.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        b.lock().unwrap().clone()
    };
    let mut app = PhotocraftApp::new(Session::new(), Services { clipboard_get_image: Some(Box::new(get)), ..Default::default() });
    let ctx = egui::Context::default();
    // Listed right after File › New…, enabled without reading the clipboard.
    let items = crate::menus::menu_items(&app);
    let at = items.iter().position(|i| i.id == "file.new").unwrap();
    assert_eq!(items[at + 1].id, "file.newFromClipboard");
    assert!(items[at + 1].enabled && crate::menus::is_enabled(&app, "edit.paste"));
    assert!(!crate::menus::is_enabled(&app, "edit.pasteSpecial.pasteInPlace"), "Paste in Place needs a document");
    assert_eq!(reads.load(std::sync::atomic::Ordering::SeqCst), 0);
    // An empty clipboard is a quiet no-op.
    let r = crate::menus::invoke(&mut app, &ctx, "file.newFromClipboard", serde_json::json!({})).unwrap();
    assert_eq!(r["pasted"], serde_json::json!(false));
    assert!(app.session.documents().is_empty() && !app.ui.status_error);
    // Paste with nothing open makes the document.
    *os.lock().unwrap() = Some((5, 3, [0u8, 0, 255, 255].repeat(15)));
    crate::menus::invoke(&mut app, &ctx, "edit.paste", serde_json::json!({})).unwrap();
    let d = &app.session.active().unwrap().doc;
    assert_eq!((d.size.width, d.size.height, d.layers.len()), (5, 3, 1));
    assert_eq!(app.ui.views.len(), 1, "the new document has a view");
    // New from Clipboard with a document open adds another.
    crate::menus::invoke(&mut app, &ctx, "file.newFromClipboard", serde_json::json!({})).unwrap();
    assert_eq!(app.session.documents().len(), 2);
}

#[test]
fn pasting_an_empty_or_non_image_os_clipboard_is_a_quiet_no_op() {
    let (os, reads) = (OsClip::default(), Arc::default());
    let mut app = app_with_os_clipboard(&os, &reads);
    let layers = app.session.active().unwrap().doc.layers.len();
    let r = crate::menus::invoke(&mut app, &egui::Context::default(), "edit.paste", serde_json::json!({})).unwrap();
    assert_eq!(r["pasted"], serde_json::json!(false));
    assert_eq!(app.run("edit.pasteSpecial.pasteInPlace", serde_json::json!({})).unwrap()["pasted"], serde_json::json!(false));
    assert_eq!(app.session.active().unwrap().doc.layers.len(), layers);
    assert!(!app.ui.status_error && !app.ui.status.is_empty());
}

#[test]
fn idle_frames_never_read_the_os_clipboard() {
    let (os, reads) = (OsClip::default(), Arc::<std::sync::atomic::AtomicUsize>::default());
    *os.lock().unwrap() = Some((4, 4, [255u8, 0, 0, 255].repeat(16)));
    let (b, n) = (os.clone(), reads.clone());
    let mut h = egui_kittest::Harness::builder().with_size(egui::vec2(1200.0, 800.0)).with_max_steps(64).build_eframe(move |cc| {
        PhotocraftApp::setup_context(&cc.egui_ctx, Default::default());
        let get = move || {
            n.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            b.lock().unwrap().clone()
        };
        let mut app = PhotocraftApp::new(Session::new(), Services { clipboard_get_image: Some(Box::new(get)), ..Default::default() });
        app.session.execute("file.new", serde_json::json!({"width": 64, "height": 64})).unwrap();
        app
    });
    for _ in 0..20 {
        h.step();
    }
    assert_eq!(reads.load(std::sync::atomic::Ordering::SeqCst), 0, "the OS clipboard is read only on an explicit paste");
    assert!(h.state().session.clipboard.is_none());
}
