//! Pixel Replacement on a smart object: the image becomes its contents, placed in the layer's
//! bounds by the variable's method and alignment as on a pixel layer.

use super::*;
use photocraft_color::{Color, ColorMode, PixelFormat, SampleType};
use photocraft_geom::Size;

/// A fresh scratch folder for one test.
fn scratch(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("pc-vars-{}-smart-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Writes `doc` as a PNG into `dir` and returns its path.
fn write_png(dir: &Path, name: &str, doc: &Document) -> String {
    let path = dir.join(name);
    std::fs::write(&path, photocraft_io::export(doc, "png", &photocraft_io::ExportOptions::default()).unwrap().bytes).unwrap();
    path.to_string_lossy().into_owned()
}

/// Writes a `w`×`h` PNG filled with `rgb` into `dir` and returns its path.
fn png(dir: &Path, name: &str, w: u32, h: u32, [r, g, b]: [f32; 3]) -> String {
    write_png(dir, name, &Document::with_background("fill", Size::new(w, h), ColorMode::Rgb, SampleType::U8, Color::rgba(r, g, b, 1.0)))
}

/// Writes a `w`×`h` PNG opaque blue only in columns `x0..x1` into `dir` and returns its path.
fn band_png(dir: &Path, name: &str, w: u32, h: u32, (x0, x1): (i32, i32)) -> String {
    let mut band = Document::new("band", Size::new(w, h), ColorMode::Rgb, SampleType::U8);
    let fmt = band.pixel_format();
    let mut l = Layer::raster("band", fmt);
    l.surface_mut().unwrap().fill_rect(Rect::new(x0, 0, x1, h as i32), &photocraft_raster::from_rgba(&fmt, [0.0, 0.0, 1.0, 1.0]));
    band.layers.push(l);
    write_png(dir, name, &band)
}

const RED: [f32; 3] = [1.0, 0.0, 0.0];
const GREEN: [f32; 3] = [0.0, 1.0, 0.0];
const BLUE: [f32; 3] = [0.0, 0.0, 1.0];

/// A 300×300 document with `red` (100×100) placed as a smart object (or as a pixel layer) at the
/// centre. Returns the placed layer.
fn placed(s: &mut Session, red: &str, smart: bool) -> LayerId {
    s.execute("file.new", json!({"width": 300, "height": 300})).unwrap();
    let r = s.execute("file.placeEmbedded", json!({"path": red, "center": [150, 150]})).unwrap();
    let layer = LayerId(r["layer"].as_u64().unwrap());
    if !smart {
        s.execute("layer.rasterize.smartObject", json!({"layer": layer.0})).unwrap();
    }
    layer
}

fn define(s: &mut Session, layer: LayerId, extra: Value) {
    let def = merged(json!({"name": "photo", "layer": layer.0, "type": "pixelReplacement", "method": "fit"}), extra);
    s.execute("image.variables.define", json!({"defs": [def]})).unwrap();
}

fn sets(s: &mut Session, rows: &[(&str, &str)]) {
    let rows: Vec<Value> = rows.iter().map(|(n, p)| json!({"name": n, "values": [{"variable": "photo", "kind": "pixels", "value": p}]})).collect();
    s.execute("image.variables.dataSets", json!({"dataSets": rows})).unwrap();
}

fn doc(s: &Session) -> &Document {
    &s.active().unwrap().doc
}

/// The RGBA of the document's composite at (x, y).
fn composite_at(doc: &Document, x: i32, y: i32) -> [u8; 4] {
    let flat = crate::file_cmds::flattened(doc, PixelFormat::RGBA8).unwrap();
    let mut px = [[0u8; 4]; 1];
    flat.read_rgba8_into(Rect::new(x, y, x + 1, y + 1), &mut px);
    px[0]
}

/// The RGBA at (x, y) of an exported PNG.
fn file_at(path: &Path, x: i32, y: i32) -> [u8; 4] {
    let bytes = std::fs::read(path).unwrap();
    composite_at(&photocraft_io::import(&path.to_string_lossy(), &bytes).unwrap().document, x, y)
}

fn layer_bounds(doc: &Document, id: LayerId) -> Rect {
    doc.layer(id).and_then(|l| l.surface()).map(|s| s.content_bounds()).unwrap()
}

fn is_smart(doc: &Document, id: LayerId) -> bool {
    matches!(doc.layer(id).unwrap().content, LayerContent::Smart(_))
}

/// The file name and bytes of smart object `id`'s contents.
fn contents_of(doc: &Document, id: LayerId) -> (String, Arc<Vec<u8>>) {
    let LayerContent::Smart(sm) = &doc.layer(id).unwrap().content else { panic!("not a smart object") };
    crate::smart_cmds::source_bytes(&doc.metadata, &sm.source).unwrap()
}

#[test]
fn data_sets_as_files_replace_the_pixels_of_a_smart_object() {
    let dir = scratch("export");
    let (red, blue, green) = (png(&dir, "red.png", 100, 100, RED), png(&dir, "blue.png", 100, 100, BLUE), png(&dir, "green.png", 100, 100, GREEN));
    let mut s = Session::new();
    let layer = placed(&mut s, &red, true);
    assert!(is_smart(doc(&s), layer));
    define(&mut s, layer, json!({}));
    sets(&mut s, &[("one", &blue), ("two", &green)]);
    let out = dir.join("out");
    let r = s.execute("file.export.dataSetsAsFiles", json!({"dir": out.to_string_lossy(), "format": "png", "naming": "{name}"})).unwrap();
    assert_eq!(r["count"], 2);
    assert_eq!(file_at(&out.join("one.png"), 150, 150), [0, 0, 255, 255]);
    assert_eq!(file_at(&out.join("two.png"), 150, 150), [0, 255, 0, 255]);
    // Outside the layer's bounds the background shows.
    assert_eq!(file_at(&out.join("one.png"), 50, 50), composite_at(doc(&s), 50, 50));
    // The export leaves the document as it was.
    assert_eq!(composite_at(doc(&s), 150, 150), [255, 0, 0, 255]);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn apply_data_set_keeps_the_layer_a_smart_object_with_the_image_as_its_contents() {
    let dir = scratch("apply");
    let (red, blue) = (png(&dir, "red.png", 100, 100, RED), png(&dir, "blue.png", 100, 100, BLUE));
    let mut s = Session::new();
    let layer = placed(&mut s, &red, true);
    define(&mut s, layer, json!({}));
    sets(&mut s, &[("one", &blue)]);
    s.execute("image.applyDataSet", json!({"name": "one"})).unwrap();
    assert!(is_smart(doc(&s), layer));
    assert_eq!(composite_at(doc(&s), 150, 150), [0, 0, 255, 255]);
    let (name, bytes) = contents_of(doc(&s), layer);
    assert_eq!(name, "blue.png");
    assert_eq!(bytes.as_slice(), std::fs::read(&blue).unwrap().as_slice());
    // One undo brings the red contents back.
    s.execute("edit.undo", json!({})).unwrap();
    assert_eq!(composite_at(doc(&s), 150, 150), [255, 0, 0, 255]);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_smart_object_lands_where_a_pixel_layer_would_for_each_method() {
    // A 50×20 image into the 100×100 layer: the methods and alignments place it as on a pixel layer.
    let dir = scratch("methods");
    let (red, wide) = (png(&dir, "red.png", 100, 100, RED), png(&dir, "wide.png", 50, 20, BLUE));
    let cases = [
        json!({"method": "fit"}),
        json!({"method": "asIs", "align": "topLeft"}),
        json!({"method": "asIs", "align": "bottomRight"}),
        json!({"method": "conform"}),
        json!({"method": "fill"}),
        json!({"method": "fill", "clip": true}),
        json!({"method": "asIs", "align": "centerLeft", "clip": true}),
    ];
    for extra in cases {
        let [a, b] = [false, true].map(|smart| {
            let mut s = Session::new();
            let layer = placed(&mut s, &red, smart);
            define(&mut s, layer, extra.clone());
            sets(&mut s, &[("one", &wide)]);
            s.execute("image.applyDataSet", json!({"name": "one"})).unwrap();
            assert_eq!(is_smart(doc(&s), layer), smart, "{extra}");
            let b = layer_bounds(doc(&s), layer);
            assert_eq!(composite_at(doc(&s), (b.x0 + b.x1) / 2, (b.y0 + b.y1) / 2), [0, 0, 255, 255], "{extra} smart={smart}");
            b
        });
        // The smart object is rendered from the file by its transform, so its edges may pick up one
        // pixel of anti-aliasing the resampled pixel layer doesn't have.
        let near = [(a.x0, b.x0), (a.y0, b.y0), (a.x1, b.x1), (a.y1, b.y1)].iter().all(|(p, q)| (p - q).abs() <= 1);
        assert!(near, "{extra}: pixel layer {a:?} vs smart object {b:?}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn only_the_bound_copy_of_a_smart_object_changes() {
    let dir = scratch("instances");
    let (red, blue) = (png(&dir, "red.png", 100, 100, RED), png(&dir, "blue.png", 100, 100, BLUE));
    let mut s = Session::new();
    let layer = placed(&mut s, &red, true);
    let copy = s
        .edit("duplicate", |doc, _| {
            let mut l = doc.layer(layer).unwrap().duplicate();
            if let LayerContent::Smart(sm) = &mut l.content {
                sm.transform = Affine::IDENTITY;
            }
            let id = l.id;
            doc.layers.push(l);
            crate::smart_cmds::refresh(doc, id)?;
            Ok(id)
        })
        .unwrap();
    define(&mut s, layer, json!({}));
    sets(&mut s, &[("one", &blue)]);
    s.execute("image.applyDataSet", json!({"name": "one"})).unwrap();
    assert_eq!(composite_at(doc(&s), 150, 150), [0, 0, 255, 255]);
    assert_eq!(composite_at(doc(&s), 50, 50), [255, 0, 0, 255], "the other copy keeps its contents");
    assert_eq!(contents_of(doc(&s), copy).0, "red.png");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn clipping_that_leaves_nothing_visible_empties_the_smart_object_as_it_empties_a_pixel_layer() {
    // A 100×20 image opaque only in its 10 left columns, filled into the 100×100 layer (×5, centred)
    // and clipped: the visible part is columns 40..60, all transparent.
    let dir = scratch("clipped-away");
    let (red, edge) = (png(&dir, "red.png", 100, 100, RED), band_png(&dir, "edge.png", 100, 20, (0, 10)));
    for smart in [false, true] {
        let mut s = Session::new();
        let layer = placed(&mut s, &red, smart);
        define(&mut s, layer, json!({"method": "fill", "clip": true}));
        sets(&mut s, &[("one", &edge)]);
        s.execute("image.applyDataSet", json!({"name": "one"})).unwrap();
        assert_eq!(is_smart(doc(&s), layer), smart);
        assert!(layer_bounds(doc(&s), layer).is_empty(), "smart={smart}");
        assert_eq!(composite_at(doc(&s), 150, 150), composite_at(doc(&s), 20, 20), "smart={smart}: the background shows");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_clipped_smart_object_shows_nothing_outside_the_layer_bounds() {
    // The band filled into the 100×100 layer at (100, 100) is 200×100 at (50, 100). Its opaque part
    // (100..200) fits the bounds, but the image does not, so it is clipped: the smart object shows
    // nothing left of x = 100, where the file's own edge would blur in.
    let dir = scratch("clip-edge");
    let (red, band) = (png(&dir, "red.png", 100, 100, RED), band_png(&dir, "band.png", 100, 50, (25, 75)));
    let mut s = Session::new();
    let layer = placed(&mut s, &red, true);
    define(&mut s, layer, json!({"method": "fill", "clip": true}));
    sets(&mut s, &[("one", &band)]);
    s.execute("image.applyDataSet", json!({"name": "one"})).unwrap();
    assert!(is_smart(doc(&s), layer));
    assert_eq!(layer_bounds(doc(&s), layer), Rect::new(100, 100, 200, 200));
    assert_eq!(composite_at(doc(&s), 99, 150), composite_at(doc(&s), 20, 20));
    assert_eq!(composite_at(doc(&s), 125, 150), [0, 0, 255, 255]);
    std::fs::remove_dir_all(dir).unwrap();
}
