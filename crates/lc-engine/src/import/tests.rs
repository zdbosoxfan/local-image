use super::*;

#[test]
fn cancelled_import_releases_permit_wait_without_starting_copy() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    };
    use std::time::Duration;
    for workers in [1, 2] {
        let permits = lightcraft_sysmem::HeavyJobs::new(1, 1024, || lightcraft_sysmem::MemoryNow { available: 4 << 30, rss: None });
        let held = permits.try_admit(1).unwrap();
        let cancel = AtomicBool::new(false);
        let copies = Copies::new(workers, None, Arc::new(AtomicUsize::new(0)), &cancel, &permits);
        let (finished, result) = mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                copies.run(&cancel, |copies| {
                    copies.submit(CopyTask {
                        root: PathBuf::new(),
                        src: "must-not-read".into(),
                        folders: vec![],
                        name: None,
                        hash: None,
                        dng: false,
                        cost: 1,
                    });
                });
                finished.send(()).unwrap();
            });
            assert!(result.recv_timeout(Duration::from_millis(30)).is_err(), "the unrelated permit remains held");
            cancel.store(true, Ordering::Relaxed);
            result.recv_timeout(Duration::from_secs(2)).expect("cancel must finish without the unrelated job releasing its permit");
        });
        assert_eq!(copies.into_outcomes(), vec![CopyOutcome::Skipped]);
        drop(held);
    }
}

#[test]
fn cancellation_keeps_later_completed_copies_and_prepared_moves_after_a_skipped_waiter() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };
    use std::time::{Duration, Instant};

    let root = std::env::temp_dir().join(format!("li-import-cancel-hole-{}", uuid::Uuid::new_v4()));
    let source = root.join("source");
    let library = root.join("library");
    let destination = library.join("Originals");
    std::fs::create_dir_all(&source).unwrap();
    let image = li_raster::Rgba8::filled(2, 2, [120, 30, 80, 255]);
    let bytes = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&image), &Default::default()).unwrap();
    for name in ["waiting.png", "copied.png", "moved.png"] {
        std::fs::write(source.join(name), &bytes).unwrap();
    }
    let mut session = Session::new().with_fs();
    session.open_library(&library, false).unwrap();
    let info = ProbeInfo { format: "PNG".into(), width: 2, height: 2, file_size: bytes.len() as u64, ..Default::default() };

    // One unrelated reservation leaves one byte of room. The earlier expensive copy must
    // wait, while the later cheap copy can finish; this order is independent of scheduling.
    let permits = lightcraft_sysmem::HeavyJobs::new(2, 2, || lightcraft_sysmem::MemoryNow { available: (1 << 30) + 2, rss: None });
    let held = permits.try_admit(1).unwrap();
    let cancel = AtomicBool::new(false);
    let copies = Copies::new(2, None, Arc::new(AtomicUsize::new(0)), &cancel, &permits);
    let mut completed_move = None;
    copies.run(&cancel, |copies| {
        for (name, cost) in [("waiting.png", 2), ("copied.png", 1)] {
            copies.submit(CopyTask {
                root: destination.clone(),
                src: source.join(name).to_string_lossy().into_owned(),
                folders: vec![],
                name: None,
                hash: None,
                dng: false,
                cost,
            });
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while Copies::lock(&copies.outcomes).get(1).is_none_or(Option::is_none) && Instant::now() < deadline {
            std::thread::yield_now();
        }
        // A Move prepared before cancellation also remains a completed file effect after the
        // skipped copy, as can happen when Move falls back to copying a symlink first.
        completed_move = Some(crate::import_move::place(&source.join("moved.png"), &destination, "moved.png", true));
        cancel.store(true, Ordering::Relaxed);
    });
    let outcomes = copies.into_outcomes();
    assert_eq!(outcomes[0], CopyOutcome::Skipped);
    assert!(matches!(outcomes[1], CopyOutcome::Copied { .. }), "later copy must complete before cancellation: {outcomes:?}");
    let placed = completed_move.unwrap().unwrap();
    let entries = vec![
        Entry::Copy(Box::new(PendingCopy {
            task: 0,
            path: source.join("waiting.png").to_string_lossy().into_owned(),
            info: info.clone(),
            sidecar: None,
            restore: None,
        })),
        Entry::Copy(Box::new(PendingCopy {
            task: 1,
            path: source.join("copied.png").to_string_lossy().into_owned(),
            info: info.clone(),
            sidecar: None,
            restore: None,
        })),
        Entry::Done(PreparedItem::Ready(Box::new(ReadyFile {
            path: placed.src.to_string_lossy().into_owned(),
            stored: placed.dst.to_string_lossy().into_owned(),
            info,
            sidecar: None,
            placed: Some(placed),
            restore: None,
        }))),
    ];
    let mut prepared = Prepared { scanned: 3, items: Vec::new() };
    append_completed_entries(entries, &outcomes, &mut HashMap::new(), &mut prepared.items);
    assert_eq!(prepared.len(), 2);
    let report = commit_prepared(&mut session, &ImportOptions { mode: ImportMode::Move, ..Default::default() }, "2026-10-16", prepared).unwrap();
    assert_eq!(report.imported.len(), 2);
    assert!(source.join("waiting.png").exists());
    assert!(!destination.join("waiting.png").exists());
    assert!(source.join("copied.png").exists(), "Copy keeps its source");
    assert!(!source.join("moved.png").exists(), "the committed Move finishes normally");
    for name in ["copied.png", "moved.png"] {
        let path = destination.join(name);
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        assert!(
            session.catalog.photos().any(|photo| matches!(&photo.source, Source::File { path: stored } if Path::new(stored) == path)),
            "completed destination must be catalogued"
        );
    }
    drop(held);
    session.close_library().unwrap();
    drop(session);
    std::fs::remove_dir_all(root).unwrap();
}

/// A raw copied as DNG is catalogued with the size of its DNG, which Find Missing Photos looks for, and the content
/// hash of the raw, which importing the card again is compared with.
#[test]
fn a_raw_copied_as_dng_is_recorded_with_the_size_of_its_dng() {
    let dng = std::env::temp_dir().join(format!("li-import-dng-size-{}.dng", uuid::Uuid::new_v4()));
    std::fs::write(&dng, [0u8; 10]).unwrap();
    let info = ProbeInfo { format: "CR3".into(), file_size: 1000, content_hash: Some("raw".into()), ..Default::default() };
    let entries = vec![Entry::Copy(Box::new(PendingCopy { task: 0, path: "/card/IMG_1.CR3".into(), info, sidecar: None, restore: None }))];
    let outcomes = [CopyOutcome::Copied { stored: dng.to_string_lossy().into_owned(), dng: true }];
    let mut items = Vec::new();
    append_completed_entries(entries, &outcomes, &mut HashMap::new(), &mut items);
    let [PreparedItem::Ready(ready)] = items.as_slice() else { panic!("{items:?}") };
    assert_eq!((ready.info.format.as_str(), ready.info.file_size, ready.info.content_hash.as_deref()), ("DNG", 10, Some("raw")));
    std::fs::remove_file(dng).unwrap();
}
