//! Load Files into Stack puts the first file of the list on top and the last at the bottom; the
//! last file gives the stack its mode, depth, resolution and profile.
use super::*;

/// Layer names top to bottom.
fn top_down(layers: &[Layer]) -> Vec<&str> {
    layers.iter().rev().map(|l| l.name.as_str()).collect()
}

/// Two RGB files and a Grayscale one at 150 ppi.
fn three(dir: &str) -> Vec<String> {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 10, "height": 12, "mode": "grayscale", "resolution": 150, "background": "#808080"})).unwrap();
    let gray = join(dir, "c_gray.png");
    save_doc(doc(&s), &gray, None).unwrap();
    vec![png(dir, "a_red.png", 20, 10, "#ff0000"), png(dir, "b_green.png", 30, 15, "#00ff00"), gray]
}

#[test]
fn the_first_file_is_the_top_layer_and_the_last_the_base() {
    let dir = tmp("stack-order");
    let mut s = Session::new();
    s.execute("file.scripts.loadFilesIntoStack", json!({"paths": three(&dir)})).unwrap();
    assert_eq!(top_down(&doc(&s).layers), ["a_red.png", "b_green.png", "c_gray.png"]);
    // The base is the last file: Grayscale at 150 ppi; the canvas still holds the largest file.
    assert_eq!(doc(&s).mode, ColorMode::Grayscale);
    assert!((doc(&s).resolution_dpi - 150.0).abs() < 0.5, "{}", doc(&s).resolution_dpi);
    assert_eq!((doc(&s).size.width, doc(&s).size.height), (30, 15));
    // The red file, now Grayscale, is still the top layer's content at its own spot.
    let top = composite(&s, 1, 1);
    assert!(top[3] > 0.99 && (top[0] - top[1]).abs() < 0.01, "{top:?}");
}

#[test]
fn reversing_the_list_reverses_the_stack_and_its_base() {
    let dir = tmp("stack-reversed");
    let mut files = three(&dir);
    files.reverse();
    let mut s = Session::new();
    s.execute("file.scripts.loadFilesIntoStack", json!({"paths": files})).unwrap();
    assert_eq!(top_down(&doc(&s).layers), ["c_gray.png", "b_green.png", "a_red.png"]);
    assert_eq!(doc(&s).mode, ColorMode::Rgb, "the base is now a_red.png");
}

#[test]
fn the_smart_object_keeps_the_order_inside() {
    let dir = tmp("stack-smart");
    let files = [png(&dir, "c_wide.png", 40, 10, "#0000ff"), png(&dir, "a_base.png", 20, 10, "#ff0000"), png(&dir, "b_shift.png", 20, 10, "#00ff00")];
    let mut s = Session::new();
    s.execute("file.scripts.loadFilesIntoStack", json!({"paths": files, "createSmartObject": true})).unwrap();
    assert_eq!(doc(&s).layers.len(), 1);
    let LayerContent::Smart(smart) = &doc(&s).layers[0].content else { panic!("not a smart object") };
    let SmartSource::Embedded { file_name, bytes } = &smart.source else { panic!("not embedded") };
    let contents = import(file_name, bytes).unwrap();
    assert_eq!(top_down(contents.layers[0].children().unwrap()), ["c_wide.png", "a_base.png", "b_shift.png"]);
}
