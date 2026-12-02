use super::tests::{fixture, route_app};
use super::*;

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn synchronous_place_by_path_names_the_source_by_file_name() {
    let _serial = crate::import_worker::test_serial();
    let mut app = route_app(None);
    let path = std::env::temp_dir().join(format!(
        "li-pdf-place-name-{}-{}.pdf",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
    ));
    std::fs::write(&path, fixture::artwork()).unwrap();
    let placed = offer_place_path(&mut app, path.to_str().unwrap());
    std::fs::remove_file(&path).unwrap();
    assert!(placed.unwrap());
    assert_eq!(app.pdf_import.name, path.file_name().unwrap().to_str().unwrap());
    app.pdf_import.cancel();
}
