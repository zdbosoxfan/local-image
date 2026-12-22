//! Load Files into Stack puts the first file of the list on top and the last at the bottom; the
//! last file gives the stack its mode, depth, resolution and profile, except that a 16-bit file
//! raises an 8-bit stack to 16 bits/channel.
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

/// A 12 x 8 RGB document at `depth`, filled with `rgb`, saved as `<dir>/<name>`.
fn deep_file(dir: &str, name: &str, depth: u32, [r, g, b]: [f32; 3]) -> String {
    let mut s = session(12, 8, depth);
    s.edit("fill", |doc, active| {
        let fmt = doc.pixel_format();
        let surf = doc.layer_mut(active.unwrap()).and_then(Layer::surface_mut).unwrap();
        surf.fill_rect(Rect::new(0, 0, 12, 8), &photocraft_raster::from_rgba(&fmt, [r, g, b, 1.0]));
        Ok(())
    })
    .unwrap();
    let path = join(dir, name);
    save_doc(doc(&s), &path, None).unwrap();
    path
}

/// A value 16 bits hold but 8 bits round away (8 bits give 77/255 = 0.30196).
const FINE: f32 = 0.3001;

fn load(params: Value) -> Session {
    let mut s = Session::new();
    s.execute("file.scripts.loadFilesIntoStack", params).unwrap();
    s
}

/// The colour of the layer at `index` (bottom first) at (1, 1), rendered on its own.
fn layer_px(doc: &Document, index: usize) -> [f32; 4] {
    let mut one = doc.clone();
    one.layers = vec![doc.layers[index].clone()];
    photocraft_compose::render(&one, Rect::new(1, 1, 2, 2)).px[0]
}

#[test]
fn a_16_bit_file_raises_an_8_bit_stack_and_keeps_its_values() {
    let dir = tmp("stack-16");
    let sixteen = deep_file(&dir, "e_16.tif", 16, [FINE, 0.4, 0.2]);
    let base = deep_file(&dir, "a_base.tif", 8, [1.0, 0.0, 0.0]);
    let s = load(json!({"paths": [sixteen, base]}));
    assert_eq!((doc(&s).mode, doc(&s).depth), (ColorMode::Rgb, SampleType::U16));
    let red = layer_px(doc(&s), 1)[0];
    assert!((red - FINE).abs() < 3.0 / 65535.0, "{red} went through 8 bits");
    // The 8-bit bottom layer looks as before.
    let px = layer_px(doc(&s), 0);
    assert!((px[0] - 1.0).abs() < 1e-3 && px[1] < 1e-3 && px[2] < 1e-3, "{px:?}");
}

#[test]
fn a_32_bit_file_does_not_raise_an_8_bit_stack() {
    let dir = tmp("stack-32");
    let thirty_two = deep_file(&dir, "f_32.tif", 32, [0.5, 0.5, 0.5]);
    let base = deep_file(&dir, "a_base.tif", 8, [1.0, 0.0, 0.0]);
    let s = load(json!({"paths": [thirty_two, base]}));
    assert_eq!(doc(&s).depth, SampleType::U8);
}

#[test]
fn a_16_or_32_bit_bottom_file_keeps_its_depth() {
    let dir = tmp("stack-deep-base");
    let eight = deep_file(&dir, "a_8.tif", 8, [1.0, 0.0, 0.0]);
    for (depth, expected) in [(16, SampleType::U16), (32, SampleType::F32)] {
        let base = deep_file(&dir, &format!("base_{depth}.tif"), depth, [0.2, 0.2, 0.2]);
        let s = load(json!({"paths": [eight, base]}));
        assert_eq!(doc(&s).depth, expected, "{depth}-bit base");
    }
}

#[test]
fn the_smart_object_contents_are_16_bit() {
    let dir = tmp("stack-16-smart");
    let sixteen = deep_file(&dir, "e_16.tif", 16, [FINE, 0.4, 0.2]);
    let base = deep_file(&dir, "a_base.tif", 8, [1.0, 0.0, 0.0]);
    let s = load(json!({"paths": [sixteen, base], "createSmartObject": true}));
    assert_eq!(doc(&s).depth, SampleType::U16);
    let LayerContent::Smart(smart) = &doc(&s).layers[0].content else { panic!("not a smart object") };
    let SmartSource::Embedded { file_name, bytes } = &smart.source else { panic!("not embedded") };
    assert_eq!(import(file_name, bytes).unwrap().depth, SampleType::U16);
}

/// Two photos focused on opposite halves, stacked and blended: the saved JPEG keeps the bottom
/// photo's camera (EXIF) and title (XMP).
#[test]
fn a_blended_stack_saves_the_bottom_photos_metadata() {
    let dir = tmp("stack-metadata");
    let photo = |name: &str, title: &str, sharp_left: bool| {
        let mut s = Session::new();
        s.execute("file.new", json!({"width": 48, "height": 32, "background": "#808080"})).unwrap();
        s.edit("focused half", |doc, active| {
            let fmt = doc.pixel_format();
            let surf = doc.layer_mut(active.unwrap()).and_then(Layer::surface_mut).unwrap();
            for y in 0..32 {
                for x in (0..48).filter(|x| (*x < 24) == sharp_left) {
                    let v = if (x / 3 + y / 3) % 2 == 0 { 0.2 } else { 0.8 };
                    surf.fill_rect(Rect::new(x, y, x + 1, y + 1), &photocraft_raster::from_rgba(&fmt, [v, v, v, 1.0]));
                }
            }
            let camera = photocraft_algo::exif::CameraInfo { model: Some(title.into()), ..Default::default() };
            doc.metadata.exif = Some(photocraft_algo::exif::build(&camera).into());
            Ok(())
        })
        .unwrap();
        s.execute("file.fileInfo", json!({"title": title})).unwrap();
        let path = join(&dir, name);
        save_doc(doc(&s), &path, None).unwrap();
        path
    };
    let left = photo("left.png", "Left frame", true);
    let right = photo("right.jpg", "Right frame", false);
    for (top, bottom, title) in [(&left, &right, "Right frame"), (&right, &left, "Left frame")] {
        let mut s = load(json!({"paths": [top, bottom]}));
        s.execute("select.allLayers", json!({})).unwrap();
        s.execute("edit.autoBlendLayers", json!({"method": "stack"})).unwrap();
        let out = join(&dir, "blended.jpg");
        s.execute("file.saveACopy", json!({"path": out})).unwrap();
        let saved = import("blended.jpg", &std::fs::read(&out).unwrap()).unwrap();
        let camera = photocraft_algo::exif::read(saved.metadata.exif.as_ref().unwrap());
        assert_eq!(camera.model.as_deref(), Some(title));
        assert_eq!(read_file_info(saved.metadata.xmp.as_deref())["title"], title);
    }
}
