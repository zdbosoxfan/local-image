use super::*;

#[cfg(unix)]
#[test]
fn filmstrip_finds_a_library_photo_by_another_path_without_resolving_the_whole_catalog() {
    use photocraft_ui_egui::filmstrip_ui::PreviewRequest;
    let (dir, path, mut library, photo) = library_with_photo("filmstrip-other-path");
    for i in 0..50 {
        let id = library.session.catalog.alloc_photo_id();
        let name = format!("IMG_{i:04}.CR3");
        let source = lightcraft_catalog::Source::File { path: format!("/photos/shoot/{name}") };
        let other = lightcraft_catalog::Photo::new(id, source, &name, "cr3", 6000, 4000, "2026-10-09");
        library.session.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(other) }).unwrap();
    }
    let request = |source: PathBuf| PreviewRequest { original: source.clone(), source, epoch: 1, revision: 0, edge: 128, priority: 10 };
    let ctx = egui::Context::default();
    let mut service = FilmstripPreviews::default();

    let outside = dir.join("outside.png");
    std::fs::copy(&path, &outside).unwrap();
    service.service(&ctx, &mut library, &[request(outside.clone())], None);
    assert!(service.entries.contains_key(&outside), "a file outside the Library gets a folder preview");
    assert_eq!(service.catalog_paths_resolved, 0, "no catalog photo shares its name");

    let shortcut = dir.join("shortcut");
    std::os::unix::fs::symlink(&dir, &shortcut).unwrap();
    let linked = [request(shortcut.join("photo.png"))];
    service.service(&ctx, &mut library, &linked, None);
    assert_eq!(service.catalog_paths_resolved, 1, "only the photo with the same name");
    assert!(service.entries.is_empty(), "the Library photo needs no folder preview");
    let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while library.renderer.thumb(photo).is_none() {
        assert!(std::time::Instant::now() < until, "the Library photo's thumbnail was never rendered");
        std::thread::sleep(std::time::Duration::from_millis(1));
        service.service(&ctx, &mut library, &linked, None);
    }
    drop(service);
    library.session.media.rendered.retire();
    drop(library);
    std::fs::remove_dir_all(dir).unwrap();
}
