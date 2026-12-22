use super::*;
use lightcraft_catalog::MemStore;
use lightcraft_engine::{
    Session,
    import::{ImportJob, ImportMode, ImportOptions, Organize},
    library::LibraryStores,
};
use std::sync::{Arc, atomic::AtomicBool};

fn switch_library(app: &mut LightcraftApp) -> lightcraft_engine::Result<()> {
    app.session
        .open_library_in(
            LibraryStores { dir: "other-library".into(), catalog: Box::new(MemStore::new()), files: Box::new(MemStore::new()), on_disk: false },
            false,
        )
        .map(|_| ())
}

#[test]
fn library_origin_rejects_readied_moves_and_cleans_abandoned_channels() {
    for disposition in ["commit", "queued-drop", "late-send"] {
        let root = std::env::temp_dir().join(format!("li-import-origin-{}-{disposition}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let source = root.join("source.png");
        let pixels = li_raster::Rgba8::from_fn(8, 6, |_, _| [31, 93, 151, 255]);
        let bytes = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&pixels), &Default::default()).unwrap();
        std::fs::write(&source, &bytes).unwrap();
        let destination = root.join("copies");
        let mut app = LightcraftApp::new(Session::new().with_fs(), Default::default());
        app.session.open_library(root.join("library-a"), false).unwrap();
        let generation = app.session.library_generation;
        let options = ImportOptions {
            mode: ImportMode::Move,
            destination: Some(destination.to_string_lossy().into_owned()),
            organize: Organize::Flat,
            ..Default::default()
        };
        let mut job = ImportJob::new(&mut app.session, options).unwrap();
        let prepared = job.prepare_files(vec![source.to_string_lossy().into_owned()], &AtomicBool::new(false));
        assert_eq!(prepared.len(), 1);
        assert!(destination.join("source.png").is_file());
        let (tx, rx) = std::sync::mpsc::channel();
        let mut task = ImportTask::new(Vec::new(), json!({}), generation, false);
        task.run = Some(ImportRun {
            runner: Runner::Thread(rx),
            cancel: Arc::new(AtomicBool::new(false)),
            total: job.total.clone(),
            done: job.done.clone(),
            opts: job.opts.clone(),
            now: job.now().into(),
            album: None,
            album_name: None,
        });
        switch_library(&mut app).unwrap();
        let before = serde_json::to_value(&app.session.catalog).unwrap();
        match disposition {
            "commit" => commit_batch(&mut app, &mut task, prepared),
            "queued-drop" => {
                assert!(tx.send(PendingImport(Some(prepared))).is_ok());
                task.run = None;
            }
            _ => {
                task.run = None;
                assert!(tx.send(PendingImport(Some(prepared))).is_err());
            }
        }
        assert_eq!(serde_json::to_value(&app.session.catalog).unwrap(), before);
        assert!(app.session.undo.is_empty());
        assert_eq!(std::fs::read(&source).unwrap(), bytes, "discarded Move removed its original");
        assert!(!destination.join("source.png").exists(), "discarded Move left its placed copy");
        drop(task);
        drop(app);
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn library_origin_rejects_queued_import_before_start_and_finished_scan() {
    let mut app = LightcraftApp::new(Session::new(), Default::default());
    start_paths(&mut app, vec!["not-read.png".into()]).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let progress = Arc::new(ScanProgress::default());
    app.scan = Some(ScanTask {
        library_generation: app.session.library_generation,
        progress: progress.clone(),
        rx,
        copy: false,
        browse: false,
        sources: vec!["old".into()],
        scoped: false,
        scoped_ready: None,
    });
    tx.send(Ok(ScanOutput { candidates: vec![ImportCandidate { path: "old.png".into(), ..Default::default() }], probes: Default::default() }))
        .unwrap();
    switch_library(&mut app).unwrap();
    let before = serde_json::to_value(&app.session.catalog).unwrap();
    let ctx = egui::Context::default();
    poll_scan(&mut app, &ctx);
    tick(&mut app, &ctx);
    assert!(app.import.is_none() && app.scan.is_none());
    assert!(app.ui.dialog.is_none());
    assert!(progress.cancel.load(Ordering::Relaxed));
    assert_eq!(serde_json::to_value(&app.session.catalog).unwrap(), before);
    assert!(app.session.undo.is_empty());
}

#[test]
fn library_origin_switch_is_refused_before_mutating_active_import() {
    let mut app = LightcraftApp::new(Session::with_demo(), Default::default());
    start_paths(&mut app, vec!["not-read.png".into()]).unwrap();
    let generation = app.session.library_generation;
    let before = serde_json::to_value(&app.session.catalog).unwrap();
    let error = crate::panels::settings::open_library(&mut app, &json!({"path":"unused-library"})).unwrap_err();
    assert!(error.contains("Finish or cancel"));
    assert_eq!(app.session.library_generation, generation);
    assert_eq!(serde_json::to_value(&app.session.catalog).unwrap(), before);
    assert!(app.import.is_some());
}
