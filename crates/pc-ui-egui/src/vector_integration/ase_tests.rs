//! Swatch files read by the Document Palette.
use super::*;

#[test]
fn an_ase_file_comes_into_a_document_of_linear_light_as_picked() {
    use photocraft_doc::vector_design::swatches::{Swatch, SwatchBook, SwatchId};
    let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), Default::default());
    app.run("file.new", serde_json::json!({"width": 8, "height": 8})).unwrap();
    app.run("image.mode.bits32", serde_json::json!({})).unwrap();
    let picked = photocraft_doc::Color::rgb(133. / 255., 200. / 255., 40. / 255.);
    let paint = photocraft_doc::Fill::Solid(picked);
    let swatch = Swatch { id: SwatchId(1), name: "Leaf".into(), paint, global: false, spot: false, group: None, stops: vec![] };
    let (tx, rx) = std::sync::mpsc::channel();
    let capture = photocraft_engine::vector_packages::colours::Capture::begin(&app.session).unwrap();
    tx.send((capture, Ok((SwatchBook { swatches: vec![swatch], ..Default::default() }, Vec::new())))).unwrap();
    app.vector_runtime.ase = Some(rx);
    poll_ase(&mut app);
    let doc = &app.session.active().unwrap().doc;
    let photocraft_doc::Fill::Solid(mut stored) = doc.swatches.swatches[0].paint.clone() else { panic!("a solid swatch") };
    photocraft_engine::linear_light::picking(doc)(&mut stored);
    assert_eq!(stored.to_rgba8(), [133, 200, 40, 255]);
}
