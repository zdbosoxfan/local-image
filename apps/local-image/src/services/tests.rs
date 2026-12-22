use super::*;
use photocraft_engine::Session;
use photocraft_format::list_recovery;
use photocraft_ui_egui::{PhotocraftApp, prefs_ui};
use serde_json::json;

#[test]
fn shared_decode_open_dialog_registry_includes_jxl_raw_and_native_documents() {
    let extensions = open_extensions();
    for ext in ["jxl", "heic", "heif", "hif", "arq", "crw", "pcraft", "svg", "pdf", "abr", "grd"] {
        assert!(extensions.contains(&ext), "{ext}");
    }
    assert!(!extensions.contains(&"avif"));
}

/// Upstream 9b4562f2 / LightCraft e2d35de: File › Open shows IMG_0001.JPG, DSC_0001.NEF and
/// .CR3 on Linux, where the portal matches rfd's `*.ext` globs case-sensitively.
#[test]
fn open_filters_cover_uppercase_and_mixed_case_extensions() {
    use photocraft_ui_egui::dialog_filter::{dialog_extensions_for, glob_ext};
    let globs = dialog_extensions_for(OPEN_EXTS, true);
    for ext in OPEN_EXTS {
        let alternating = |upper_first: bool| -> String {
            ext.chars().enumerate().map(|(i, c)| if (i % 2 == 0) == upper_first { c.to_ascii_uppercase() } else { c }).collect()
        };
        for name in [ext.to_string(), ext.to_ascii_uppercase(), alternating(true), alternating(false)] {
            assert!(globs.iter().any(|g| glob_ext(g, &name)), "File › Open hides .{name}");
        }
        assert!(!globs.iter().any(|g| glob_ext(g, &format!("{ext}x"))), "{ext}");
    }
    for name in ["JPG", "NEF", "CR3", "Jpeg"] {
        assert!(globs.iter().any(|g| glob_ext(g, name)), "{name}");
    }
    assert!(!globs.iter().any(|g| glob_ext(g, "txt")));
    // Windows and macOS keep plain extensions.
    assert_eq!(dialog_extensions_for(OPEN_EXTS, false), OPEN_EXTS);
}

/// Every `.rs` file under `dir`, skipping build output.
fn rust_sources(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            if path.file_name().is_some_and(|n| n != "target") {
                rust_sources(&path, out);
            }
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// No file dialog blocks the event loop: rfd's blocking `FileDialog` froze the window on Linux
/// and aborted the app on macOS. Every dialog is an `AsyncFileDialog` parented to the window
/// (only the parent template is made without one), and every filter matches any letter case.
#[test]
fn every_file_dialog_is_asynchronous_parented_and_case_insensitive() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut files = Vec::new();
    for dir in ["crates", "apps"] {
        rust_sources(&root.join(dir), &mut files);
    }
    assert!(files.len() > 100, "found {} sources", files.len());
    let blocking = concat!("rfd::", "FileDialog");
    let unparented = concat!("rfd::AsyncFileDialog::", "new()");
    for file in files {
        let src = std::fs::read_to_string(&file).unwrap();
        let name = file.strip_prefix(&root).unwrap_or(&file).display().to_string();
        assert!(!src.contains(blocking), "{name} uses rfd's blocking FileDialog; ask through the app's file_dialog service");
        let (any, asynchronous) = (concat!("FileDialog::", "new()"), concat!("AsyncFileDialog::", "new()"));
        assert_eq!(src.matches(any).count(), src.matches(asynchronous).count(), "{name} uses a blocking FileDialog");
        if src.contains(unparented) {
            assert!(name.ends_with("dialog_filter.rs") || name.ends_with("main.rs"), "{name} opens an unparented dialog; use async_file_dialog()");
        }
        if !name.ends_with("dialog_filter.rs") {
            assert!(!src.contains(concat!(".add_filter", "(")), "{name} calls rfd's add_filter; use add_filter_nocase");
        }
    }
    assert!(include_str!("../services.rs").contains(".add_filter_nocase("));
}

#[test]
fn block_on_waits_for_a_wake_from_another_thread() {
    let (tx, rx) = std::sync::mpsc::channel::<std::task::Waker>();
    let mut woken = false;
    let ready = std::future::poll_fn(move |cx| {
        if woken {
            return std::task::Poll::Ready(7);
        }
        woken = true;
        let _ = tx.send(cx.waker().clone());
        std::task::Poll::Pending
    });
    let waker = std::thread::spawn(move || rx.recv().unwrap().wake());
    assert_eq!(block_on(ready), 7);
    waker.join().unwrap();
}

#[test]
fn hotfix_native_roundtrip_export_supports_placed_vector_crop() {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 32, "height": 24})).unwrap();
    let mut doc = (*s.active().unwrap().doc).clone();
    let mut group = photocraft_doc::Layer::group("Placed", doc.layers.iter().map(photocraft_doc::Layer::duplicate).collect());
    group.vector.clip = Some(photocraft_doc::Path::new(vec![photocraft_doc::Subpath::polygon(&[(0., 0.), (20., 0.), (20., 20.), (0., 20.)])]));
    doc.layers.push(group);
    let services = native(None);
    let export = services.export.unwrap();
    for path in ["photo-Edit.psd", "photo-Edit.tif"] {
        let (bytes, warnings) = export(&doc, path, &photocraft_ui_egui::ExportSettings { tiff_layers: true, ..Default::default() }).unwrap();
        assert!(warnings.iter().any(|w| w.contains("vector crop controls") && w.contains("editability lost")));
        assert!(photocraft_io::import(path, &bytes).unwrap().document.layers.len() >= 2);
    }
}

#[test]
fn recovery_shutdown_finishes_pending_discard_and_preserves_other_documents() {
    let dir = std::env::temp_dir().join(format!("li-quit-discard-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut services = recovery_services(Some(dir.clone()));
    let mut session = Session::new();
    session.execute("file.new", json!({"width": 64, "height": 64})).unwrap();
    let discarded = session.active().unwrap().doc.clone();
    session.execute("file.new", json!({"width": 8, "height": 8})).unwrap();
    let retained = session.active().unwrap().doc.clone();
    // Queue writes and immediately request deletion: a late writer must not resurrect it.
    services.autosave.as_mut().unwrap()(&discarded, 1, None).unwrap();
    services.autosave.as_mut().unwrap()(&retained, 1, None).unwrap();
    services.discard_autosave.as_mut().unwrap()(discarded.id.0);
    services.finish_autosave_cleanup.as_mut().unwrap()();
    drop(services); // flush the retained writer, as a crash/restart would
    let entries = list_recovery(&dir);
    assert_eq!(entries.len(), 1);
    assert_eq!(photocraft_format::recover(&entries[0]).unwrap().id, retained.id);
    let mut relaunched = recovery_services(Some(dir.clone()));
    let recovered = relaunched.recover.as_mut().unwrap()();
    assert_eq!(recovered.len(), 1);
    relaunched.adopt_autosave.as_mut().unwrap()(recovered[0].doc.id.0, &recovered[0].key);
    relaunched.discard_autosave.as_mut().unwrap()(recovered[0].doc.id.0);
    relaunched.finish_autosave_cleanup.as_mut().unwrap()();
    assert!(list_recovery(&dir).is_empty(), "adopted entries must also disappear on confirmed quit");
    drop(relaunched);
    std::fs::remove_dir_all(dir).unwrap();
}

/// "Export As" formats must lead with their own filter, or the save panel appends the first one's extension (`photo.webp.psd`).
#[test]
fn save_filters_lead_with_every_export_format() {
    for ext in ["png", "jpg", "webp", "tif", "tga", "svg", "pdf"] {
        assert!(save_filters(&format!("photo.{ext}"))[0].1.iter().any(|e| e == ext), "{ext}");
    }
    assert!(
        save_filters("drawing.psd").iter().all(|(_, extensions)| !extensions.iter().any(|e| e == "svg" || e == "pdf")),
        "ordinary Save As must not offer unsupported writer formats"
    );
    let owned = |name: &str, ext: &str| vec![(name.to_string(), vec![ext.to_string()])];
    assert_eq!(save_filters("drawing.SVG"), owned("Scalable Vector Graphics", "svg"));
    assert_eq!(save_filters("drawing.pdf"), owned("PDF document", "pdf"));
}

/// Upstream 3952fcef (#1178): a name whose extension has no listed type (.jpeg, .gif, .bmp,
/// Save for Web's .html, the Measurement Log's .csv) leads with its own type, or the dialog
/// appends the first one's (`photo.gif.psd`). No extension keeps the Photoshop default.
#[test]
fn save_filters_lead_with_the_files_own_extension() {
    for ext in ["jpeg", "gif", "bmp", "wbmp", "html", "csv", "pcpresets", "pcraft", "psb"] {
        let first = &save_filters(&format!("cat.{ext}"))[0];
        assert!(first.1.iter().any(|e| e == ext), "{ext}: {first:?}");
    }
    assert_eq!(save_filters("cat.GIF")[0], ("GIF".to_string(), vec!["gif".to_string()]));
    assert_eq!(save_filters("Untitled")[0].0, "Photoshop", "no extension keeps the default");
    assert_eq!(save_filters("Untitled").len(), SAVE_FILTERS.len());
}

const RED: [f32; 4] = [1.0, 0.0, 0.0, 1.0];
const BLUE: [f32; 4] = [0.0, 0.0, 1.0, 1.0];
const GREEN: [f32; 4] = [0.0, 1.0, 0.0, 1.0];

/// One app launch with crash recovery in `dir` (dropping it is the crash: background writes
/// already queued finish, nothing else runs).
fn launch(dir: &Path) -> PhotocraftApp {
    PhotocraftApp::new(Session::new(), recovery_services(Some(dir.to_path_buf())))
}

/// The first pixel of each open document, and whether it's unsaved.
fn open_docs(app: &PhotocraftApp) -> Vec<([f32; 4], bool)> {
    app.session.documents().iter().map(|d| (photocraft_compose::flatten(&d.doc).px.first().copied().unwrap_or_default(), d.is_dirty())).collect()
}

fn index_of(app: &PhotocraftApp, color: [f32; 4]) -> usize {
    open_docs(app).iter().position(|(c, _)| *c == color).unwrap()
}

fn new_doc(app: &mut PhotocraftApp, color: &str) {
    app.run("file.new", json!({"width": 4, "height": 4})).unwrap();
    app.run("edit.fill", json!({"color": color})).unwrap();
}

fn autosave(app: &mut PhotocraftApp, ctx: &egui::Context) {
    prefs_ui::autosave_now(app);
    prefs_ui::tick(app, ctx);
}

/// Upstream 83d5c543 (#1577): a background autosave write that fails reaches the user (status
/// bar and one notice), and the same revision is retried without another edit.
#[test]
fn failed_background_autosave_is_reported_and_retried_without_another_edit() {
    let dir = temp("autosave-retry");
    let recovery = dir.join("Recovery");
    // A regular file prevents creation of the recovery bundle directory.
    std::fs::write(&recovery, b"blocked").unwrap();
    let ctx = egui::Context::default();
    let mut app = launch(&recovery);
    new_doc(&mut app, "#ff0000");
    let revision = app.session.active().unwrap().revision;
    autosave(&mut app, &ctx);
    let mut failed = false;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while std::time::Instant::now() < deadline {
        prefs_ui::tick(&mut app, &ctx);
        if app.ui.status.starts_with("Autosave failed:") {
            failed = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(failed, "background write failures must reach the UI");
    assert!(app.ui.status_error);
    assert_eq!(app.ui.notices.iter().filter(|n| n.title == "Autosave failed" && n.error).count(), 1);
    assert!(list_recovery(&recovery).is_empty());
    // No edit occurs: retrying this very same revision must still work.
    std::fs::remove_file(&recovery).unwrap();
    std::fs::create_dir(&recovery).unwrap();
    autosave(&mut app, &ctx);
    let mut recovered = Vec::new();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while std::time::Instant::now() < deadline {
        prefs_ui::tick(&mut app, &ctx);
        recovered = list_recovery(&recovery);
        // A committed bundle is listed before its sidecar is written; wait for the sidecar.
        if recovered.first().is_some_and(|e| e.info.revision == revision) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(recovered.len(), 1, "unchanged revision should retry after failure");
    assert_eq!(recovered[0].info.revision, revision);
    let restored = photocraft_format::recover(&recovered[0]).unwrap();
    assert_eq!(photocraft_compose::flatten(&restored).px.first().copied(), Some(RED));
    drop(app);
    std::fs::remove_dir_all(dir).unwrap();
}

fn wait_for_recovery_count(dir: &Path, expected: usize) {
    let started = std::time::Instant::now();
    while list_recovery(dir).len() != expected && started.elapsed() < std::time::Duration::from_secs(10) {
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}

#[test]
fn recovered_documents_survive_a_second_crash_until_saved_or_closed() {
    let dir = std::env::temp_dir().join(format!("photocraft-recovery-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let ctx = egui::Context::default();
    // Launch 1: two unsaved documents are autosaved, then the app crashes.
    {
        let mut app = launch(&dir);
        new_doc(&mut app, "#ff0000");
        new_doc(&mut app, "#0000ff");
        autosave(&mut app, &ctx);
    }
    assert_eq!(list_recovery(&dir).len(), 2);
    // Launch 2 recovers both and crashes again before its first autosave (#444).
    {
        let mut app = launch(&dir);
        let mut docs = open_docs(&app);
        docs.sort_by(|a, b| a.0[0].total_cmp(&b.0[0]));
        assert_eq!(docs, [(BLUE, true), (RED, true)], "recovered and still unsaved");
        prefs_ui::tick(&mut app, &ctx);
    }
    assert_eq!(list_recovery(&dir).len(), 2, "recovering keeps the entries on disk");
    // Launch 3 has both again; autosaving unchanged documents adds nothing, a new document
    // (whose id may repeat one from an earlier launch) gets an entry of its own.
    {
        let mut app = launch(&dir);
        assert_eq!(app.session.documents().len(), 2);
        autosave(&mut app, &ctx);
        new_doc(&mut app, "#00ff00");
        autosave(&mut app, &ctx);
    }
    assert_eq!(list_recovery(&dir).len(), 3);
    // Launch 4: closing and saving recovered documents removes their entries, no duplicates.
    let mut app = launch(&dir);
    assert_eq!(app.session.documents().len(), 3);
    let red = index_of(&app, RED);
    app.run("file.close", json!({"document": red})).unwrap();
    // Saving marks the revision saved (the file write itself is the save service's job).
    assert!(app.session.set_active(index_of(&app, BLUE)));
    let st = app.session.active_mut().unwrap();
    st.saved_revision = st.revision;
    prefs_ui::tick(&mut app, &ctx);
    wait_for_recovery_count(&dir, 1);
    let left = list_recovery(&dir);
    assert_eq!(left.len(), 1);
    assert_eq!(photocraft_compose::flatten(&photocraft_format::recover(&left[0]).unwrap()).px.first().copied(), Some(GREEN));
    let green = index_of(&app, GREEN);
    app.run("file.close", json!({"document": green})).unwrap();
    prefs_ui::tick(&mut app, &ctx);
    wait_for_recovery_count(&dir, 0);
    assert!(list_recovery(&dir).is_empty());
    drop(app);
    let _ = std::fs::remove_dir_all(&dir);
}

use std::sync::atomic::{AtomicUsize, Ordering};

fn temp(tag: &str) -> PathBuf {
    static N: AtomicUsize = AtomicUsize::new(0);
    let d = std::env::temp_dir().join(format!("photocraft-services-{tag}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn red_png(w: u32, h: u32) -> Vec<u8> {
    let img = Image::from_u8(w, h, ChannelLayout::Rgba, [255u8, 0, 0, 255].repeat((w * h) as usize)).unwrap();
    photocraft_codecs::encode(&img, photocraft_codecs::Format::Png, &EncodeOptions::default()).unwrap()
}

/// A 1×1 uncompressed 32-bit TGA (TGA has no magic number).
pub(super) fn tga_1x1() -> Vec<u8> {
    let mut b = vec![0u8, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 1, 0, 32, 8];
    b.extend_from_slice(&[0, 0, 255, 255]); // BGRA red
    b
}

#[test]
fn copied_image_file_pastes_its_pixels() {
    let dir = temp("png");
    let png = dir.join("red.png");
    std::fs::write(&png, red_png(3, 2)).unwrap();
    let (w, h, px) = image_from_files(&[png]).unwrap();
    assert_eq!((w, h), (3, 2));
    assert_eq!(px, [255u8, 0, 0, 255].repeat(6));
}

#[test]
fn crlf_from_a_uri_list_is_ignored() {
    // arboard splits text/uri-list on LF, so GNOME Files' CRLF list leaves a '\r' behind.
    let dir = temp("crlf");
    let png = dir.join("red image.png");
    std::fs::write(&png, red_png(2, 2)).unwrap();
    let with_cr = PathBuf::from(format!("{}\r", png.display()));
    assert_eq!(image_from_files(&[with_cr]).map(|(w, h, _)| (w, h)), Some((2, 2)));
}

#[test]
fn non_images_are_skipped_for_the_first_image() {
    let dir = temp("mixed");
    let (txt, png) = (dir.join("notes.txt"), dir.join("red.png"));
    std::fs::write(&txt, b"not an image").unwrap();
    std::fs::write(&png, red_png(4, 1)).unwrap();
    let missing = dir.join("gone.png");
    assert_eq!(image_from_files(&[missing.clone(), txt.clone(), dir.clone(), png]).map(|(w, h, _)| (w, h)), Some((4, 1)));
    assert!(image_from_files(&[missing, txt, dir]).is_none());
    assert!(image_from_files(&[]).is_none());
}

#[test]
fn a_damaged_image_is_skipped_not_a_panic() {
    let dir = temp("damaged");
    let bad = dir.join("cut.png");
    std::fs::write(&bad, &red_png(8, 8)[..20]).unwrap();
    assert!(image_from_files(&[bad]).is_none());
}

#[test]
fn tga_is_trusted_only_with_its_extension() {
    let dir = temp("tga");
    let (tga, bin) = (dir.join("red.tga"), dir.join("red.bin"));
    std::fs::write(&tga, tga_1x1()).unwrap();
    std::fs::write(&bin, tga_1x1()).unwrap();
    assert_eq!(image_from_files(&[tga]), Some((1, 1, vec![255, 0, 0, 255])));
    assert!(image_from_files(&[bin]).is_none());
}
