use super::*;

fn tmp(name: &str) -> String {
    let d = std::env::temp_dir().join(format!("photocraft-file-cmds-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d.to_string_lossy().into_owned()
}

fn session(w: u32, h: u32, depth: u32) -> Session {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": w, "height": h, "depth": depth})).unwrap();
    s
}

fn doc(s: &Session) -> &Document {
    &s.active().unwrap().doc
}

/// Writes a solid-colour PNG of `w × h` and returns its path.
fn png(dir: &str, name: &str, w: u32, h: u32, color: &str) -> String {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": w, "height": h, "background": color})).unwrap();
    let path = join(dir, name);
    save_doc(doc(&s), &path, None).unwrap();
    path
}

fn composite(s: &Session, x: i32, y: i32) -> [f32; 4] {
    let b = photocraft_compose::render(doc(s), Rect::new(x, y, x + 1, y + 1));
    b.px[0]
}

#[test]
fn close_all_and_close_others() {
    let mut s = session(8, 8, 8);
    s.execute("file.new", json!({"width": 9, "height": 9})).unwrap();
    s.execute("file.new", json!({"width": 10, "height": 10})).unwrap();
    s.set_active(1);
    assert_eq!(s.execute("file.closeOthers", json!({})).unwrap()["closed"], 2);
    assert_eq!(s.documents().len(), 1);
    assert_eq!(doc(&s).size.width, 9);
    assert_eq!(s.active_index(), Some(0));
    assert!(s.execute("file.closeOthers", json!({"document": 5})).is_err());
    s.execute("file.new", json!({})).unwrap();
    assert_eq!(s.execute("file.closeAll", json!({})).unwrap()["closed"], 2);
    assert!(s.documents().is_empty());
    assert!(!s.is_enabled("file.closeAll"));
}

#[test]
fn camera_raw_opens_as_16_bit_with_notes() {
    use lightcraft_raw::testgen::{DngSpec, mosaic, scene};
    let (w, h) = (24, 16);
    let mut spec = DngSpec::cfa(w, h, mosaic(&scene(w, h), w, [0, 1, 1, 2], 0, 65535));
    spec.as_shot_neutral = Some([0.5, 1.0, 0.7]);
    let mut s = Session::new();
    let r = open_bytes_as(&mut s, "IMG_0001.dng", &spec.build(), None, None).unwrap();
    assert!(r["warnings"].as_array().is_some_and(|w| w.iter().any(|m| m.as_str().is_some_and(|m| m.contains("DNG")))), "{r}");
    assert_eq!((doc(&s).size.width, doc(&s).size.height), (24, 16));
    assert_eq!(doc(&s).depth, photocraft_color::SampleType::U16);
    // Damaged raw data never crashes: LightCraft's decoder shows what decodes (as the Library
    // does) or reports an error.
    let mut bad = spec.build();
    bad.truncate(bad.len() / 2);
    let _ = open_bytes_as(&mut s, "bad.dng", &bad, None, None);
    let mut worse = spec.build();
    worse.truncate(64);
    assert!(open_bytes_as(&mut s, "worse.dng", &worse, None, None).is_err());
}

#[test]
fn revert_reloads_as_one_undoable_step() {
    let dir = tmp("revert");
    let path = png(&dir, "a.png", 16, 12, "#ff0000");
    let mut s = Session::new();
    assert!(!s.is_enabled("file.revert"));
    let bytes = std::fs::read(&path).unwrap();
    open_bytes_as(&mut s, &path, &bytes, None, Some(path.clone())).unwrap();
    let id = doc(&s).id;
    assert!(s.is_enabled("file.revert"));
    s.execute("layer.new.layer", json!({})).unwrap();
    s.execute("edit.fill", json!({"color": "#0000ff"})).unwrap();
    assert!(s.active().unwrap().is_dirty());
    s.execute("file.revert", json!({})).unwrap();
    assert_eq!(doc(&s).layers.len(), 1);
    assert_eq!(doc(&s).id, id, "identity kept");
    assert!(!s.active().unwrap().is_dirty());
    assert!(composite(&s, 3, 3)[0] > 0.99);
    // Revert is a history state: undo brings the edits back.
    assert!(s.undo());
    assert_eq!(doc(&s).layers.len(), 2);
    // An unsaved document cannot revert.
    s.execute("file.new", json!({})).unwrap();
    assert!(s.execute("file.revert", json!({})).is_err());
}

#[test]
fn save_a_copy_keeps_path_and_dirty_state() {
    let dir = tmp("copy");
    let mut s = session(20, 10, 16);
    s.execute("layer.new.layer", json!({})).unwrap();
    let rev = s.active().unwrap().revision;
    let out = join(&dir, "copy.psd");
    s.execute("file.saveACopy", json!({"path": out})).unwrap();
    assert!(std::fs::metadata(&out).unwrap().len() > 0);
    assert_eq!(s.active().unwrap().path, None);
    assert_eq!(s.active().unwrap().revision, rev);
    assert!(s.active().unwrap().is_dirty());
    let back = photocraft_io::import("copy.psd", &std::fs::read(&out).unwrap()).unwrap().document;
    assert_eq!(back.layers.len(), 2);
    assert_eq!(back.depth, photocraft_color::SampleType::U16);
    // Flattened copy.
    let flat = join(&dir, "flat.psd");
    s.execute("file.saveACopy", json!({"path": flat, "layers": false})).unwrap();
    assert_eq!(photocraft_io::import("flat.psd", &std::fs::read(&flat).unwrap()).unwrap().document.layers.len(), 1);
    assert!(s.execute("file.saveACopy", json!({})).is_err());
}

/// A copy over the document's own file, however the path is spelt, would replace it (a lossy
/// re-encode can't be undone), so it is refused unless `overwrite` is passed.
#[test]
fn save_a_copy_refuses_the_documents_own_file() {
    let dir = tmp("copy-own");
    let path = png(&dir, "own.png", 6, 4, "#ff0000");
    let bytes = std::fs::read(&path).unwrap();
    let mut s = Session::new();
    open_bytes_as(&mut s, &path, &bytes, None, Some(path.clone())).unwrap();
    s.execute("layer.new.layer", json!({})).unwrap();
    s.execute("edit.fill", json!({"color": "#00ff00"})).unwrap();
    let link = join(&dir, "link.png");
    std::fs::hard_link(&path, &link).unwrap();
    let rev = s.active().unwrap().revision;
    for p in [path.clone(), format!("{dir}/./own.png"), link] {
        let r = s.execute("file.saveACopy", json!({"path": p}));
        assert!(r.as_ref().is_err_and(|e| e.to_string().contains("overwrite")), "{p}: {r:?}");
        assert!(s.execute("file.saveACopy", json!({"path": p, "overwrite": false})).is_err(), "{p}");
        assert_eq!(std::fs::read(&path).unwrap(), bytes, "{p}");
        let st = s.active().unwrap();
        assert_eq!(st.path.as_deref(), Some(path.as_str()), "{p}");
        assert_eq!(st.revision, rev, "{p}");
        assert!(st.is_dirty(), "{p}");
    }
    let other = join(&dir, "other.png");
    s.execute("file.saveACopy", json!({"path": other})).unwrap();
    assert!(std::fs::metadata(&other).unwrap().len() > 0);
    s.execute("file.saveACopy", json!({"path": path, "overwrite": true})).unwrap();
    assert_ne!(std::fs::read(&path).unwrap(), bytes);
    assert_eq!(s.active().unwrap().path.as_deref(), Some(path.as_str()));
    assert!(s.active().unwrap().is_dirty());

    // A document that was never saved has no file of its own: it copies anywhere, as before.
    let mut fresh = session(4, 4, 8);
    fresh.execute("file.saveACopy", json!({"path": path})).unwrap();
    assert_eq!(fresh.active().unwrap().path, None);
}

#[test]
fn open_as_forces_the_decoder() {
    let dir = tmp("openas");
    let path = png(&dir, "a.png", 6, 5, "#00ff00");
    let renamed = join(&dir, "mystery.bin");
    std::fs::copy(&path, &renamed).unwrap();
    let mut s = Session::new();
    s.execute("file.openAs", json!({"path": renamed, "as": "png"})).unwrap();
    assert_eq!(doc(&s).size.width, 6);
    assert_eq!(doc(&s).name, "mystery.bin");
    assert_eq!(s.active().unwrap().path.as_deref(), Some(renamed.as_str()));
    assert!(s.execute("file.openAs", json!({"path": join(&dir, "missing.png")})).is_err());
}

/// A caller-chosen placement scale cannot ask for an image beyond the render limit.
#[test]
fn placing_refuses_a_scale_that_would_exceed_the_pixel_limit() {
    let dir = tmp("place-huge-scale");
    let small = png(&dir, "small.png", 200, 100, "#ff0000");
    let mut s = session(100, 100, 8);
    // 200 × 100 px passes 2^30 px from about 23171 %.
    for scale in [1e11, 1e300, 1e308, 23_171.0] {
        assert!(matches!(s.execute("file.placeEmbedded", json!({"path": small, "scale": scale})), Err(EngineError::BadParams { .. })), "{scale}");
    }
    assert!(s.execute("file.placeEmbedded", json!({"path": small, "scale": 50})).is_ok());
}

/// The layer export's `format` is an extension, never a path: separators and `..` are refused.
#[test]
fn layer_export_format_cannot_carry_path_components() {
    let dir = tmp("fmt-path");
    let mut s = session(8, 8, 8);
    for bad in ["png/../../x", "..\\x", "a/b", ""] {
        let r = s.execute("file.export.layersToFiles", json!({"dir": dir, "format": bad}));
        assert!(matches!(r, Err(EngineError::BadParams { .. })), "{bad}: {r:?}");
    }
}

#[test]
fn place_embedded_centres_fits_and_embeds() {
    let dir = tmp("place");
    let big = png(&dir, "big.png", 200, 100, "#ff0000");
    let small = png(&dir, "small.png", 10, 10, "#0000ff");
    for depth in [8, 16, 32] {
        let mut s = session(100, 100, depth);
        let r = s.execute("file.placeEmbedded", json!({"path": big})).unwrap();
        assert!((r["scale"].as_f64().unwrap() - 50.0).abs() < 1e-9);
        let d = s.active().unwrap();
        let l = d.doc.layer(d.active_layer.unwrap()).unwrap();
        assert_eq!(l.name, "big");
        let LayerContent::Smart(so) = &l.content else { panic!("smart object expected") };
        assert!(matches!(&so.source, SmartSource::Embedded { file_name, bytes } if file_name == "big.png" && !bytes.is_empty()));
        assert_eq!(so.transform.m[0], 0.5);
        // Fitted to the canvas width, centred vertically: rows 25..75 red.
        assert!(composite(&s, 50, 50)[0] > 0.99 && composite(&s, 50, 50)[2] < 0.01);
        assert!(composite(&s, 50, 10)[1] > 0.99, "white background above");
        // Small images keep their size, centred.
        s.execute("file.placeLinked", json!({"path": small})).unwrap();
        assert!(composite(&s, 50, 50)[2] > 0.99);
        assert!(composite(&s, 40, 40)[2] < 0.01);
        let d = s.active().unwrap();
        let l = d.doc.layer(d.active_layer.unwrap()).unwrap();
        assert!(matches!(&l.content, LayerContent::Smart(so) if matches!(&so.source, SmartSource::Linked { path } if path == &small)));
        // One step each.
        assert!(s.undo() && s.undo());
        assert_eq!(doc(&s).layers.len(), 1);
    }
}

/// A 40×20 JPEG (left half red, right half blue) tagged EXIF Orientation = 6: shown upright it
/// is 20×40, red on top.
fn rotated_jpeg(dir: &str) -> String {
    let px: Vec<u8> = (0..20).flat_map(|_| (0..40).flat_map(|x| if x < 20 { [230, 20, 20] } else { [20, 20, 230] })).collect();
    let img = photocraft_codecs::Image::from_u8(40, 20, photocraft_codecs::ChannelLayout::Rgb, px).unwrap();
    let jpeg = photocraft_codecs::encode(&img, photocraft_codecs::Format::Jpeg, &Default::default()).unwrap();
    let mut seg = b"Exif\0\0II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0".to_vec();
    let mut file = vec![0xFF, 0xD8, 0xFF, 0xE1];
    file.extend_from_slice(&((seg.len() + 2) as u16).to_be_bytes());
    file.append(&mut seg);
    file.extend_from_slice(&jpeg[2..]);
    let path = join(dir, "IMG_0001.jpg");
    std::fs::write(&path, file).unwrap();
    path
}

#[test]
fn rotated_jpegs_open_and_place_upright() {
    let dir = tmp("orientation");
    let path = rotated_jpeg(&dir);
    let mut s = Session::new();
    s.execute("file.openAs", json!({"path": path, "as": "jpg"})).unwrap();
    assert_eq!((doc(&s).size.width, doc(&s).size.height), (20, 40));
    assert!(composite(&s, 10, 5)[0] > 0.8 && composite(&s, 10, 35)[2] > 0.8, "red on top, blue below");
    // Placed as a smart object: upright too, and it renders upright from its embedded bytes.
    let mut s = session(100, 100, 8);
    let r = s.execute("file.placeEmbedded", json!({"path": path})).unwrap();
    assert_eq!(r["bounds"], json!([40.0, 30.0, 60.0, 70.0]));
    assert!(composite(&s, 50, 35)[0] > 0.8 && composite(&s, 50, 65)[2] > 0.8);
}

#[test]
fn file_info_round_trips_through_xmp_and_psd() {
    let mut s = session(8, 8, 8);
    let empty = s.execute("file.fileInfo", json!({})).unwrap();
    assert_eq!(empty["title"], "");
    assert!(!s.undo(), "reading is not a history step");
    s.execute("file.fileInfo", json!({"title": "Starry <Night>", "author": "V. van Gogh", "keywords": ["stars", "night"], "copyright": "Public domain", "copyrightStatus": "publicDomain", "description": "Oil & canvas"})).unwrap();
    let info = s.execute("file.fileInfo", json!({})).unwrap();
    assert_eq!(info["title"], "Starry <Night>");
    assert_eq!(info["author"], "V. van Gogh");
    assert_eq!(info["keywords"], json!(["stars", "night"]));
    assert_eq!(info["description"], "Oil & canvas");
    assert_eq!(info["copyrightStatus"], "publicDomain");
    // Editing one field keeps the others and replaces, not duplicates.
    s.execute("file.fileInfo", json!({"title": "The Starry Night"})).unwrap();
    let xmp = doc(&s).metadata.xmp.clone().unwrap();
    assert_eq!(xmp.matches("<dc:title>").count(), 1);
    assert_eq!(read_file_info(Some(&xmp))["author"], "V. van Gogh");
    // PSD round trip.
    let (bytes, _) = encode(doc(&s), "x.psd", None).unwrap();
    let back = photocraft_io::import("x.psd", &bytes).unwrap().document;
    let info = read_file_info(back.metadata.xmp.as_deref());
    assert_eq!(info["title"], "The Starry Night");
    assert_eq!(info["keywords"], json!(["stars", "night"]));
    // Foreign XMP (attribute form, other namespaces) keeps its other properties.
    let foreign = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:CreatorTool="Other App" photoshop:AuthorsPosition="Painter"/></rdf:RDF></x:xmpmeta>"#;
    assert_eq!(read_file_info(Some(foreign))["authorTitle"], "Painter");
    let out = lightcraft_meta::try_write_file_info(Some(foreign), &json!({"authorTitle": "Artist"})).unwrap();
    assert!(out.contains("xmp:CreatorTool=\"Other App\""));
    assert_eq!(read_file_info(Some(&out))["authorTitle"], "Artist");
}

#[test]
fn fit_image_and_conditional_mode_change() {
    let mut s = session(400, 200, 8);
    s.execute("file.automate.fitImage", json!({"width": 100, "height": 100})).unwrap();
    assert_eq!((doc(&s).size.width, doc(&s).size.height), (100, 50));
    let r = s.execute("file.automate.fitImage", json!({"width": 1000, "height": 1000, "dontEnlarge": true})).unwrap();
    assert_eq!(r["changed"], false);
    s.execute("file.automate.fitImage", json!({"width": 1000, "height": 1000})).unwrap();
    assert_eq!(doc(&s).size.width, 1000);
    let r = s.execute("file.automate.conditionalModeChange", json!({"from": ["cmyk"], "to": "grayscale"})).unwrap();
    assert_eq!(r["changed"], false);
    s.execute("file.automate.conditionalModeChange", json!({"from": ["rgb", "lab"], "to": "grayscale"})).unwrap();
    assert_eq!(doc(&s).mode, ColorMode::Grayscale);
    s.execute("file.automate.conditionalModeChange", json!({"to": "rgb"})).unwrap();
    assert_eq!(doc(&s).mode, ColorMode::Rgb);
    assert!(s.execute("file.automate.conditionalModeChange", json!({"to": "duotone"})).is_err());
}

#[test]
fn conditional_mode_change_single_gray_source_matches_grayscale() {
    // A single `"from"` string is normalised like the array form: "gray" names Grayscale (#7042).
    let mut s = session(4, 4, 8);
    s.execute("image.mode.grayscale", json!({})).unwrap();
    let r = s.execute("file.automate.conditionalModeChange", json!({"from": "rgb", "to": "rgb"})).unwrap();
    assert_eq!(r["changed"], false);
    assert_eq!(doc(&s).mode, ColorMode::Grayscale);
    let r = s.execute("file.automate.conditionalModeChange", json!({"from": "gray", "to": "rgb"})).unwrap();
    assert_eq!(r["changed"], true, "{r}");
    assert_eq!(doc(&s).mode, ColorMode::Rgb);
    s.execute("image.mode.grayscale", json!({})).unwrap();
    let r = s.execute("file.automate.conditionalModeChange", json!({"from": "Gray", "to": "rgb"})).unwrap();
    assert_eq!(r["changed"], true, "{r}");
    assert_eq!(doc(&s).mode, ColorMode::Rgb);
}

#[test]
fn conditional_mode_change_cannot_run_a_mode_change_the_gate_denies() {
    fn deny_mode(id: &str, _: &Value) -> Result<()> {
        if id.starts_with("image.mode.") { Err(EngineError::Other(format!("automation command `{id}` is disabled"))) } else { Ok(()) }
    }
    let mut s = session(4, 4, 8);
    s.authorize = Some(deny_mode);
    let e = s.execute("file.automate.conditionalModeChange", json!({"to": "grayscale"})).unwrap_err();
    assert!(e.to_string().contains("image.mode.grayscale"), "{e}");
    assert_eq!(doc(&s).mode, ColorMode::Rgb, "the refused nested step leaves the document alone");
    // Commands that compose only allowed steps still run.
    s.execute("file.automate.fitImage", json!({"width": 2, "height": 2})).unwrap();
    assert_eq!(doc(&s).size.width, 2);
}

#[test]
fn flatten_all_layer_effects_and_masks() {
    for depth in [8, 16, 32] {
        let mut s = session(40, 40, depth);
        s.execute("layer.new.layer", json!({})).unwrap();
        s.execute("select.rect", json!({"x": 10, "y": 10, "width": 20, "height": 20})).unwrap();
        s.execute("edit.fill", json!({"color": "#ff0000"})).unwrap();
        s.execute("select.deselect", json!({})).unwrap();
        let id = s.active().unwrap().active_layer.unwrap();
        s.edit("fx", |doc, _| {
            let l = doc.layer_mut(id).unwrap();
            l.effects.enabled = true;
            l.effects.items.push(photocraft_doc::Effect::ColorOverlay {
                common: photocraft_doc::effects::FxCommon::new(photocraft_color::BlendMode::Normal, 1.0),
                color: photocraft_color::Color::rgb(0.0, 1.0, 0.0),
            });
            Ok(())
        })
        .unwrap();
        let before = composite(&s, 15, 15);
        assert!(before[1] > 0.99, "overlay renders green");
        assert_eq!(s.execute("file.scripts.flattenAllLayerEffects", json!({})).unwrap()["flattened"], 1);
        let l = doc(&s).layer(id).unwrap();
        assert!(l.effects.items.is_empty() && matches!(l.content, LayerContent::Raster(_)));
        let after = composite(&s, 15, 15);
        assert!((after[1] - before[1]).abs() < 0.01 && after[0] < 0.01, "{after:?}");
        // Masks: hide the left half, flatten, mask gone, pixels gone.
        s.execute("select.rect", json!({"x": 0, "y": 0, "width": 20, "height": 40})).unwrap();
        s.execute("select.inverse", json!({})).unwrap();
        s.execute("layer.layerMask.revealSelection", json!({})).unwrap();
        s.execute("select.deselect", json!({})).unwrap();
        assert!(composite(&s, 15, 15)[1] > 0.99 && composite(&s, 15, 15)[0] > 0.99, "white shows through the mask");
        let r = s.execute("file.scripts.flattenAllMasks", json!({})).unwrap();
        assert_eq!(r["flattened"], 1);
        let l = doc(&s).layer(id).unwrap();
        assert!(l.mask.is_none());
        assert!(l.surface().unwrap().content_bounds().x0 >= 20);
        assert!(composite(&s, 25, 15)[1] > 0.99 && composite(&s, 25, 15)[0] < 0.01);
        // Each script is a single history step.
        assert!(s.undo());
        assert!(doc(&s).layer(id).unwrap().mask.is_some());
    }
}

/// Flatten All Layer Effects must bake the effect visuals without destroying the layer's masks:
/// an enabled raster mask and a vector mask on one layer, a disabled raster mask on another
/// (upstream 3cc0d484, #3804). The command is a visual no-op; the masks (pixels and state)
/// survive, including a `.pcraft` round trip.
#[test]
fn flatten_all_layer_effects_keeps_masks() {
    for depth in [8, 16, 32] {
        let mut s = session(40, 40, depth);
        // Layer 1: a red square with a green colour overlay, an enabled raster mask revealing
        // x < 20 and a vector mask revealing x 15..30.
        s.execute("layer.new.layer", json!({})).unwrap();
        s.execute("select.rect", json!({"x": 10, "y": 10, "width": 20, "height": 20})).unwrap();
        s.execute("edit.fill", json!({"color": "#ff0000"})).unwrap();
        s.execute("select.deselect", json!({})).unwrap();
        let id1 = s.active().unwrap().active_layer.unwrap();
        s.edit("fx", |doc, _| {
            let l = doc.layer_mut(id1).unwrap();
            l.effects.enabled = true;
            l.effects.items.push(photocraft_doc::Effect::ColorOverlay {
                common: photocraft_doc::effects::FxCommon::new(photocraft_color::BlendMode::Normal, 1.0),
                color: photocraft_color::Color::rgb(0.0, 1.0, 0.0),
            });
            l.vector_mask = Some(photocraft_doc::VectorMask::new(photocraft_doc::Path::new(vec![photocraft_doc::Subpath::polygon(&[
                (15.0, 15.0),
                (30.0, 15.0),
                (30.0, 30.0),
                (15.0, 30.0),
            ])])));
            Ok(())
        })
        .unwrap();
        s.execute("select.rect", json!({"x": 0, "y": 0, "width": 20, "height": 40})).unwrap();
        s.execute("layer.layerMask.revealSelection", json!({})).unwrap();
        s.execute("select.deselect", json!({})).unwrap();
        // Layer 2: a red square at the bottom-right with the same overlay and a *disabled* mask.
        s.execute("layer.new.layer", json!({})).unwrap();
        s.execute("select.rect", json!({"x": 30, "y": 30, "width": 8, "height": 8})).unwrap();
        s.execute("edit.fill", json!({"color": "#ff0000"})).unwrap();
        s.execute("select.deselect", json!({})).unwrap();
        let id2 = s.active().unwrap().active_layer.unwrap();
        s.edit("fx", |doc, _| {
            let l = doc.layer_mut(id2).unwrap();
            l.effects.enabled = true;
            l.effects.items.push(photocraft_doc::Effect::ColorOverlay {
                common: photocraft_doc::effects::FxCommon::new(photocraft_color::BlendMode::Normal, 1.0),
                color: photocraft_color::Color::rgb(0.0, 1.0, 0.0),
            });
            Ok(())
        })
        .unwrap();
        s.execute("select.rect", json!({"x": 34, "y": 34, "width": 2, "height": 2})).unwrap();
        s.execute("layer.layerMask.revealSelection", json!({})).unwrap();
        s.execute("select.deselect", json!({})).unwrap();
        s.edit("disable", |doc, _| {
            if let Some(m) = doc.layer_mut(id2).and_then(|l| l.mask.as_mut()) {
                m.enabled = false;
            }
            Ok(())
        })
        .unwrap();
        let m1 = doc(&s).layer(id1).unwrap().mask.clone();
        let v1 = doc(&s).layer(id1).unwrap().vector_mask.clone();
        let m2 = doc(&s).layer(id2).unwrap().mask.clone();
        assert_eq!(m1.as_ref().map(|m| m.enabled), Some(true), "layer 1 raster mask is enabled");
        assert!(v1.as_ref().is_some_and(|v| v.enabled), "layer 1 vector mask is enabled");
        assert_eq!(m2.as_ref().map(|m| m.enabled), Some(false), "layer 2 raster mask is disabled");
        let before = [
            composite(&s, 17, 15), // layer 1: inside both masks
            composite(&s, 22, 15), // layer 1: raster mask hides
            composite(&s, 12, 15), // layer 1: vector mask hides
            composite(&s, 34, 34), // layer 2: the disabled mask does not hide
        ];
        assert!(before[0][1] > 0.99 && before[0][0] < 0.01, "overlay renders green: {:?}", before[0]);
        // The white background shows where a mask hides the layer.
        assert!(before[1][0] > 0.99 && before[1][1] > 0.99, "the raster mask hides: {:?}", before[1]);
        assert!(before[2][0] > 0.99 && before[2][1] > 0.99, "the vector mask hides: {:?}", before[2]);
        assert!(before[3][1] > 0.99, "the disabled mask does not hide");
        let r = s.execute("file.scripts.flattenAllLayerEffects", json!({})).unwrap();
        assert_eq!(r["flattened"], 2);
        {
            let d = doc(&s);
            assert_eq!(d.layer(id1).unwrap().mask, m1, "layer 1 raster mask survives");
            assert_eq!(d.layer(id1).unwrap().vector_mask, v1, "layer 1 vector mask survives");
            assert_eq!(d.layer(id2).unwrap().mask, m2, "the disabled mask survives");
        }
        let after = [composite(&s, 17, 15), composite(&s, 22, 15), composite(&s, 12, 15), composite(&s, 34, 34)];
        for (a, b) in after.iter().zip(&before) {
            for k in 0..4 {
                assert!((a[k] - b[k]).abs() < 0.01, "flattening is a visual no-op: {after:?} vs {before:?}");
            }
        }
        // One history step: undo restores the effects, redo re-flattens, and the masks stay.
        assert!(s.undo());
        assert!(!doc(&s).layer(id1).unwrap().effects.items.is_empty());
        assert_eq!(doc(&s).layer(id1).unwrap().mask, m1);
        assert!(s.redo());
        assert_eq!(doc(&s).layer(id1).unwrap().mask, m1);
        assert_eq!(doc(&s).layer(id1).unwrap().vector_mask, v1);
        assert_eq!(doc(&s).layer(id2).unwrap().mask, m2);
        // The masks survive a `.pcraft` save and reopen.
        let dir = tmp("flatten-effects-masks");
        let path = join(&dir, "masks.pcraft");
        save_doc(doc(&s), &path, None).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let mut s2 = Session::new();
        open_bytes_as(&mut s2, "masks.pcraft", &bytes, None, None).unwrap();
        let layers: Vec<_> = doc(&s2).walk().into_iter().map(|(_, _, l)| l).collect();
        assert!(layers.iter().any(|l| l.mask == m1 && l.vector_mask == v1), "the raster and vector masks survive .pcraft");
        assert!(layers.iter().any(|l| l.mask == m2), "the disabled mask survives .pcraft");
    }
}

#[test]
fn layers_to_files_writes_each_visible_layer() {
    let dir = tmp("layers");
    let mut s = session(12, 12, 8);
    s.execute("layer.new.layer", json!({"name": "Ink/1"})).unwrap();
    s.execute("layer.new.layer", json!({"name": "Hidden"})).unwrap();
    s.execute("layer.setProps", json!({"visible": false})).unwrap();
    let r = s.execute("file.export.layersToFiles", json!({"dir": dir, "prefix": "doc", "format": "png"})).unwrap();
    let files: Vec<String> = r["files"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_string()).collect();
    assert_eq!(files.len(), 2, "{files:?}");
    assert!(files[0].ends_with("doc_0001_Ink_1.png"), "{files:?}");
    assert!(files.iter().all(|f| std::path::Path::new(f).is_file()));
    let r = s.execute("file.export.layersToFiles", json!({"dir": dir, "visibleOnly": false, "format": "psd"})).unwrap();
    assert_eq!(r["files"].as_array().unwrap().len(), 3);
}

/// Upstream ac7c119f: a layer skipped by Visible Layers Only keeps its number, so a file keeps the
/// same name whether the option is on or off.
#[test]
fn layers_to_files_leaves_a_hidden_layers_number_unused() {
    let dir = tmp("layers-hidden-number");
    let mut s = session(4, 4, 8);
    for name in ["Blue", "Hidden", "Top"] {
        s.execute("layer.new.layer", json!({"name": name})).unwrap();
        if name == "Hidden" {
            s.execute("layer.setProps", json!({"visible": false})).unwrap();
        }
    }
    let mut export = |visible_only: bool| -> Vec<String> {
        let r = s.execute("file.export.layersToFiles", json!({"dir": dir, "prefix": "doc", "visibleOnly": visible_only})).unwrap();
        r["files"].as_array().unwrap().iter().map(|f| std::path::Path::new(f.as_str().unwrap()).file_name().unwrap().to_string_lossy().into_owned()).collect()
    };
    assert_eq!(export(true), ["doc_0000_Top.png", "doc_0002_Blue.png", "doc_0003_Background.png"]);
    assert_eq!(export(false), ["doc_0000_Top.png", "doc_0001_Hidden.png", "doc_0002_Blue.png", "doc_0003_Background.png"]);
}

/// Upstream 7d21778f: an explicitly empty Layers to Files prefix stays empty instead of becoming
/// sanitize's "layer" fallback; an omitted prefix still defaults to the document name.
#[test]
fn layers_to_files_keeps_an_empty_prefix() {
    let dir = tmp("layers-empty-prefix");
    let mut s = session(4, 3, 8);
    s.execute("layer.new.layer", json!({"name": "Type"})).unwrap();
    let background = sanitize(&doc(&s).layers[0].name);
    let names = |r: Value| -> Vec<String> {
        r["files"].as_array().unwrap().iter().map(|f| std::path::Path::new(f.as_str().unwrap()).file_name().unwrap().to_string_lossy().into_owned()).collect()
    };
    let r = s.execute("file.export.layersToFiles", json!({"dir": dir, "prefix": ""})).unwrap();
    assert_eq!(names(r), ["_0000_Type.png".to_string(), format!("_0001_{background}.png")]);
    let r = s.execute("file.export.layersToFiles", json!({"dir": dir, "prefix": "..."})).unwrap();
    assert_eq!(names(r)[0], "layer_0000_Type.png", "a prefix that sanitizes to nothing keeps the fallback");
}

#[test]
fn load_files_into_stack_and_image_processor_and_batch() {
    let dir = tmp("batch");
    let input = join(&dir, "in");
    std::fs::create_dir_all(&input).unwrap();
    let a = png(&input, "a.png", 40, 20, "#ff0000");
    let b = png(&input, "b.png", 30, 30, "#0000ff");
    std::fs::write(join(&input, "notes.txt"), "not an image").unwrap();
    let mut s = Session::new();
    let r = s.execute("file.scripts.loadFilesIntoStack", json!({"paths": [a, b]})).unwrap();
    assert_eq!(r["layers"], 2);
    assert_eq!((doc(&s).size.width, doc(&s).size.height), (40, 30));
    // The first file is the top layer: b.png, the last, is the bottom one.
    assert_eq!(doc(&s).layers[0].name, "b.png");
    // Image Processor: fit into 20×20 JPEGs.
    let out = join(&dir, "jpg");
    let r = s.execute("file.scripts.imageProcessor", json!({"input": input, "output": out, "format": "jpg", "width": 20, "height": 20})).unwrap();
    let files = r["files"].as_array().unwrap();
    assert_eq!(files.len(), 2, "{r}");
    let back = photocraft_io::import("a.jpg", &std::fs::read(files[0].as_str().unwrap()).unwrap()).unwrap().document;
    assert_eq!((back.size.width, back.size.height), (20, 10));
    // Batch: run an action (invert) over the folder, save PNGs.
    let out = join(&dir, "png");
    let r = s.execute("file.automate.batch", json!({"steps": [["image.adjustments.invert", {}]], "input": input, "output": out, "format": "png"})).unwrap();
    assert_eq!(r["files"].as_array().unwrap().len(), 2, "{r}");
    assert!(r["errors"].as_array().unwrap().is_empty());
    let inv = photocraft_io::import("a.png", &std::fs::read(join(&out, "a.png")).unwrap()).unwrap().document;
    let px = photocraft_compose::render(&inv, Rect::new(1, 1, 2, 2)).px[0];
    assert!(px[0] < 0.01 && px[1] > 0.99 && px[2] > 0.99, "red inverted to cyan: {px:?}");
    // Recorded Quick Export and Save a Copy steps write to the recorded location, but Batch owns
    // the destination (upstream 4fdf1a72). Replaying them would fail for scratch documents with no
    // save path, or overwrite the recorded file once per input.
    let quick_out = join(&dir, "batch-with-save-steps");
    let recorded = join(&dir, "recorded.png");
    let steps = json!([["image.adjustments.invert", {}], ["file.export.quickExport", {}], ["file.saveACopy", {"path": recorded}]]);
    let r = s.execute("file.automate.batch", json!({"steps": steps, "input": input, "output": quick_out, "format": "png"})).unwrap();
    assert_eq!(r["files"].as_array().unwrap().len(), 2, "{r}");
    assert!(r["errors"].as_array().unwrap().is_empty(), "{r}");
    assert!(std::path::Path::new(&join(&quick_out, "a.png")).is_file());
    assert!(!std::path::Path::new(&recorded).exists(), "the recorded Save a Copy destination is not written");
    assert!(s.execute("file.automate.batch", json!({"steps": [["no.such.command", {}]], "input": input, "output": out})).is_err());
}

#[test]
fn color_lookup_table_bakes_the_adjustment_stack() {
    let mut s = session(8, 8, 8);
    assert!(!s.is_enabled("file.export.colorLookupTables"));
    s.execute("layer.newAdjustmentLayer.invert", json!({})).unwrap();
    let r = s.execute("file.export.colorLookupTables", json!({"size": 3})).unwrap();
    let cube = r["cube"].as_str().unwrap();
    assert!(cube.contains("LUT_3D_SIZE 3"));
    let rows: Vec<Vec<f32>> =
        cube.lines().filter(|l| l.chars().next().is_some_and(|c| c.is_ascii_digit())).map(|l| l.split(' ').map(|v| v.parse().unwrap()).collect()).collect();
    assert_eq!(rows.len(), 27);
    // First entry (0,0,0) → white; second (r = 0.5) → 0.5; last (1,1,1) → black.
    assert!(rows[0].iter().all(|v| (v - 1.0).abs() < 1e-3), "{:?}", rows[0]);
    assert!((rows[1][0] - 0.5).abs() < 0.01 && (rows[1][1] - 1.0).abs() < 1e-3);
    assert!(rows[2][0].abs() < 1e-3 && (rows[2][2] - 1.0).abs() < 1e-3, "red fastest");
    assert!(rows[26].iter().all(|v| v.abs() < 1e-3));
    let dir = tmp("lut");
    let path = join(&dir, "invert.cube");
    s.execute("file.export.colorLookupTables", json!({"path": path, "size": 17})).unwrap();
    assert!(std::fs::read_to_string(&path).unwrap().contains("LUT_3D_SIZE 17"));
}

#[test]
fn guide_layouts() {
    let mut s = session(100, 50, 8);
    let r = s.execute("view.newGuideLayout", json!({"columns": 2, "gutter": 10, "margin": [5, 10, 5, 10]})).unwrap();
    assert_eq!(r["vertical"], 4);
    let g = &doc(&s).guides;
    assert_eq!(g.vertical, vec![10.0, 90.0, 45.0, 55.0]);
    assert_eq!(g.horizontal, vec![5.0, 45.0]);
    s.execute("view.newGuideLayout", json!({"rows": 2, "clearExisting": true})).unwrap();
    let g = &doc(&s).guides;
    assert!(g.vertical.is_empty());
    assert_eq!(g.horizontal, vec![0.0, 25.0, 50.0]);
    // Fixed-width centred columns.
    s.execute("view.newGuideLayout", json!({"columns": 2, "width": 20, "gutter": 10, "centerColumns": true, "clearExisting": true})).unwrap();
    assert_eq!(doc(&s).guides.vertical, vec![25.0, 45.0, 55.0, 75.0]);
    assert!(s.execute("view.newGuideLayout", json!({})).is_err());
    assert_eq!(s.execute("view.clearCanvasGuides", json!({})).unwrap()["cleared"], 4);
    assert!(doc(&s).guides.vertical.is_empty());
    assert!(!s.is_enabled("view.newGuidesFromShape"));
    s.execute("shape.create", json!({"kind": "rect", "rect": [10, 10, 40, 20]})).unwrap();
    s.execute("view.newGuidesFromShape", json!({})).unwrap();
    let g = &doc(&s).guides;
    assert_eq!(g.vertical, vec![10.0, 30.0, 50.0]);
    assert_eq!(g.horizontal, vec![10.0, 20.0, 30.0]);
}

#[test]
fn only_layered_files_save_in_place() {
    for path in ["a.psd", "dir/a.PSB", r"C:\w\a.pcraft", "my.dir/a.psd"] {
        assert!(saves_in_place(path), "{path}");
    }
    // Flat formats, no extension, a dotted folder with an extensionless file, a dot file.
    for path in ["a.png", "a.jpg", "a", "my.psd/a", ".psd", "a.", ""] {
        assert!(!saves_in_place(path), "{path}");
    }
    assert_eq!(extension("dir/Photo.JPEG").as_deref(), Some("jpeg"));
    assert_eq!(extension("my.dir/name"), None);
}

#[test]
fn templates_open_untitled_without_their_path() {
    assert!(is_template("dir/card.PSDT") && !is_template("card.psd") && !is_template("psdt"));
    let dir = tmp("template");
    let path = format!("{dir}/card.psdt");
    let mut s = session(8, 8, 8);
    std::fs::write(&path, encode(doc(&s), "x.psd", None).unwrap().0).unwrap();
    s.execute("file.openAs", json!({"path": path})).unwrap();
    s.execute("file.openAs", json!({"path": path, "as": "psd"})).unwrap();
    let opened: Vec<_> = s.documents()[1..].iter().map(|d| (d.doc.name.as_str(), d.path.as_deref())).collect();
    assert_eq!(opened, [("Untitled-1", None), ("Untitled-2", None)]);
}

/// Two inputs with one output name: the first result is kept and the second is an error, never
/// a silent overwrite listed as written (#422).
#[test]
fn batch_reports_inputs_that_share_an_output_name() {
    let dir = tmp("collide");
    let input = join(&dir, "in");
    std::fs::create_dir_all(&input).unwrap();
    png(&input, "a.png", 8, 8, "#ff0000");
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 8, "height": 8, "background": "#0000ff"})).unwrap();
    save_doc(doc(&s), &join(&input, "a.jpg"), None).unwrap();
    png(&input, "B.png", 8, 8, "#00ff00");
    png(&input, "b.tif", 8, 8, "#00ff00");
    for (cmd, extra) in [
        ("file.automate.batch", json!({"steps": [], "format": "jpg"})),
        ("file.scripts.imageProcessor", json!({})),
        ("file.automate.lensCorrection", json!({"format": "jpg"})),
    ] {
        let out = join(&dir, cmd);
        let mut p = extra;
        p["input"] = json!(input);
        p["output"] = json!(out);
        let r = s.execute(cmd, p).unwrap();
        let files = r["files"].as_array().unwrap();
        let errors = r["errors"].as_array().unwrap();
        // `a.*` and `B.png`/`b.tif` (names that differ only in case) each collide once.
        assert_eq!((files.len(), errors.len()), (2, 2), "{cmd}: {r}");
        assert!(errors.iter().all(|e| e["error"].as_str().unwrap().contains("not written")), "{r}");
        let mut written: Vec<_> = files.iter().map(|f| f.as_str().unwrap().to_lowercase()).collect();
        written.dedup();
        assert_eq!(written.len(), 2, "each listed file is distinct: {r}");
    }
    // Keeping each file's format, nothing collides.
    let out = join(&dir, "same");
    let r = s.execute("file.automate.batch", json!({"steps": [], "input": input, "output": out})).unwrap();
    assert_eq!((r["files"].as_array().unwrap().len(), r["errors"].as_array().unwrap().len()), (4, 0), "{r}");
    // A droplet over two folders holding the same name.
    let other = join(&dir, "other");
    std::fs::create_dir_all(&other).unwrap();
    png(&other, "a.png", 8, 8, "#ffffff");
    let droplet = join(&dir, "d.pcdroplet");
    std::fs::write(&droplet, json!({"photocraftDroplet": 1, "name": "d", "action": {"steps": []}, "options": {"format": "png"}}).to_string()).unwrap();
    let out = join(&dir, "droplet");
    let r = s.execute("file.automate.runDroplet", json!({"droplet": droplet, "input": [join(&input, "a.png"), other], "output": out})).unwrap();
    assert_eq!((r["files"].as_array().unwrap().len(), r["errors"].as_array().unwrap().len()), (1, 1), "{r}");
    let kept = photocraft_io::import("a.png", &std::fs::read(join(&out, "a.png")).unwrap()).unwrap().document;
    let px = photocraft_compose::render(&kept, Rect::new(1, 1, 2, 2)).px[0];
    assert!(px[0] > 0.99 && px[1] < 0.01, "the first input's result is kept: {px:?}");
}

/// Saving into the source folder, `a.png` saved as JPEG would replace the source `a.jpg` before
/// the batch reads it: that input is reported and `a.jpg` is saved over itself.
#[test]
fn batch_into_the_source_folder_does_not_replace_an_unread_source() {
    let dir = tmp("in-place");
    let red = png(&dir, "a.png", 8, 8, "#ff0000");
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 8, "height": 8, "background": "#0000ff"})).unwrap();
    let blue = join(&dir, "a.jpg");
    save_doc(doc(&s), &blue, None).unwrap();
    let r = s.execute("file.automate.batch", json!({"steps": [], "input": [red, blue], "output": dir, "format": "jpg"})).unwrap();
    let errors = r["errors"].as_array().unwrap();
    assert_eq!(errors.len(), 1, "{r}");
    assert_eq!(errors[0]["file"], json!(red), "{r}");
    assert_eq!(r["files"], json!([blue]), "{r}");
    let kept = photocraft_io::import("a.jpg", &std::fs::read(&blue).unwrap()).unwrap().document;
    let px = photocraft_compose::render(&kept, Rect::new(1, 1, 2, 2)).px[0];
    assert!(px[2] > 0.9 && px[0] < 0.1, "a.jpg still holds its own image: {px:?}");
}

/// The same when the two names differ only in how the accent is encoded: APFS takes them for one file.
#[test]
fn batch_into_the_source_folder_does_not_replace_a_source_in_another_unicode_form() {
    let dir = tmp("in-place-unicode");
    let red = png(&dir, "caf\u{e9}.png", 8, 8, "#ff0000");
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 8, "height": 8, "background": "#0000ff"})).unwrap();
    let blue = join(&dir, "cafe\u{301}.jpg");
    save_doc(doc(&s), &blue, None).unwrap();
    let r = s.execute("file.automate.batch", json!({"steps": [], "input": [red, blue], "output": dir, "format": "jpg"})).unwrap();
    assert_eq!(r["errors"].as_array().unwrap().iter().map(|e| &e["file"]).collect::<Vec<_>>(), [&json!(red)], "{r}");
    let kept = photocraft_io::import("a.jpg", &std::fs::read(&blue).unwrap()).unwrap().document;
    let px = photocraft_compose::render(&kept, Rect::new(1, 1, 2, 2)).px[0];
    assert!(px[2] > 0.9 && px[0] < 0.1, "the source still holds its own image: {px:?}");
}

/// The editor's open, canvas-drop/Place and linked-source refresh routes all use pc-io's
/// shared Library developer. No Library host or catalog is required.
#[test]
fn raw_open_place_and_link_refresh_share_the_developer() {
    use lightcraft_raw::testgen::{mosaic, scene, tiff_ep};
    let (w, h) = (64, 40);
    let bytes = tiff_ep("NIKON CORPORATION", w, h, &mosaic(&scene(w, h), w, [0, 1, 1, 2], 0, 65535), [0, 1, 1, 2], 16, vec![]);
    raw_routes(&bytes, "shared.nef");
}

fn raw_routes(bytes: &[u8], name: &str) {
    let t = std::time::Instant::now();
    let expected = photocraft_io::import(name, bytes).unwrap().document;
    assert_eq!(expected.depth, photocraft_color::SampleType::U16, "must develop sensor data");
    eprintln!("raw initial import {}x{}: {:.2} ms", expected.size.width, expected.size.height, t.elapsed().as_secs_f64() * 1000.0);
    let expected_px = expected.layers[0].surface().unwrap().read_region(expected.bounds());
    let t = std::time::Instant::now();
    let mut opened = Session::new();
    open_bytes_as(&mut opened, name, bytes, None, None).unwrap();
    eprintln!("raw file open {}x{}: {:.2} ms", expected.size.width, expected.size.height, t.elapsed().as_secs_f64() * 1000.0);
    assert_eq!(doc(&opened).layers[0].surface().unwrap().read_region(expected.bounds()), expected_px);
    // Place starts from the same colour-managed document, to avoid conflating CMS conversion
    // with raw development; no scale or translation is applied.
    let mut placed = Session::new();
    placed.add_document(expected.clone(), None);
    let dir = tmp("shared-raw-routes");
    let path = join(&dir, name);
    std::fs::write(&path, bytes).unwrap();
    for linked in [None, Some(path.clone())] {
        let t = std::time::Instant::now();
        let r = place_bytes(&mut placed, name, bytes.to_vec(), linked, &json!({"fit":false})).unwrap();
        eprintln!("raw Place (canvas-drop backend): {:.2} ms", t.elapsed().as_secs_f64() * 1000.0);
        let id = LayerId(r["layer"].as_u64().unwrap());
        let layer = doc(&placed).layer(id).unwrap();
        let LayerContent::Smart(smart) = &layer.content else { panic!("raw stays a smart object") };
        assert!(smart.cache.is_some());
        let cached = smart.cache.as_ref().unwrap().read_region(expected.bounds());
        let maximum = cached.iter().zip(&expected_px).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
        assert!(maximum <= 3.0 / 65535.0, "Place differs by {maximum}");
        let mut fresh = layer.clone();
        assert!(crate::smart_cmds::refresh_layer(doc(&placed), &mut fresh).unwrap());
        let LayerContent::Smart(refreshed) = &fresh.content else { panic!("smart source retained") };
        assert_eq!(refreshed.source, smart.source, "embedded raw bytes / live linked path kept");
        let reloaded = refreshed.cache.as_ref().unwrap().read_region(expected.bounds());
        let maximum = cached.iter().zip(reloaded).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
        assert!(maximum <= 3.0 / 65535.0, "refresh differs by {maximum}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// Optional CC0 camera-file verification and timings in the actual editor command path.
#[test]
#[ignore = "set SHARED_CORE_NEF to a CC0 sample under target/; run explicitly"]
fn raw_cc0_nef_editor_routes() {
    let path = std::env::var("SHARED_CORE_NEF").expect("CC0 sample path");
    let bytes = std::fs::read(path).unwrap();
    assert_eq!(lightcraft_raw::probe(&bytes), Some(lightcraft_raw::RawFormat::Nef));
    raw_routes(&bytes, "CC0.nef");
}

/// Batch takes the result at the action's recorded Save, Save As or Save a Copy, as Photoshop's
/// "Override Action 'Save As' Commands" does: a document closed after its save is written as the
/// save found it. The usual "..., Save As, Close" ending failed on every file: the Save was dropped,
/// and nothing was left open to save after the action.
#[test]
fn batch_saves_at_the_recorded_save_so_a_close_after_it_keeps_the_result() {
    let dir = tmp("batch-save-close");
    let red = png(&dir, "red.png", 8, 8, "#ff0000");
    let saved = |out: &str| photocraft_io::import("red.png", &std::fs::read(join(out, "red.png")).unwrap()).unwrap().document;
    let mut s = Session::new();
    let out = join(&dir, "close");
    let steps = json!([["image.adjustments.invert", {}], ["file.saveAs", {}], ["file.close", {}]]);
    let r = s.execute("file.automate.batch", json!({"input": [red], "output": out, "format": "png", "steps": steps})).unwrap();
    assert_eq!(r["errors"], json!([]), "{r}");
    assert_eq!(r["files"], json!([join(&out, "red.png")]));
    assert_eq!(photocraft_compose::render(&saved(&out), Rect::new(1, 1, 2, 2)).px[0], [0.0, 1.0, 1.0, 1.0], "the inverted red");

    // Save a Copy marks the result the same way, and its recorded path is never written.
    let out = join(&dir, "copy");
    let elsewhere = join(&dir, "elsewhere.png");
    let steps = json!([["image.adjustments.invert", {}], ["file.saveACopy", {"path": elsewhere}], ["file.close", {}]]);
    let r = s.execute("file.automate.batch", json!({"input": [red], "output": out, "format": "png", "steps": steps})).unwrap();
    assert_eq!(r["errors"], json!([]), "{r}");
    assert_eq!(photocraft_compose::render(&saved(&out), Rect::new(1, 1, 2, 2)).px[0], [0.0, 1.0, 1.0, 1.0]);
    assert!(!std::path::Path::new(&elsewhere).exists());

    // With no Save step the result is still saved after the action; with nothing left open then,
    // the file is an error, not a silent skip.
    let out = join(&dir, "closed");
    let r = s.execute("file.automate.batch", json!({"input": [red], "output": out, "format": "png", "steps": [["file.close", {}]]})).unwrap();
    assert_eq!(r["files"], json!([]), "{r}");
    assert!(r["errors"][0]["error"].as_str().unwrap().contains("no active document"), "{r}");
}

/// The document a recorded save marked is the result, not the one left active after it closed.
/// Here the action saves and closes a second document it made, then inverts the input; the output
/// used to be the inverted input, written in place of the result without an error.
#[test]
fn batch_saves_the_document_active_at_the_save_not_the_one_left_after_it() {
    let dir = tmp("batch-save-second");
    let red = png(&dir, "red.png", 8, 8, "#ff0000");
    let out = join(&dir, "out");
    let steps = json!([
        ["file.new", {"width": 4, "height": 4, "background": "#00ff00"}],
        ["file.save", {}],
        ["file.close", {}],
        ["image.adjustments.invert", {}]
    ]);
    let r = Session::new().execute("file.automate.batch", json!({"input": [red], "output": out, "format": "png", "steps": steps})).unwrap();
    assert_eq!(r["errors"], json!([]), "{r}");
    let saved = photocraft_io::import("red.png", &std::fs::read(join(&out, "red.png")).unwrap()).unwrap().document;
    assert_eq!((saved.size.width, saved.size.height), (4, 4));
    assert_eq!(photocraft_compose::render(&saved, Rect::new(1, 1, 2, 2)).px[0], [0.0, 1.0, 0.0, 1.0]);
}

/// While the saved document is open, the steps after its save still reach the result (#3058: a
/// recorded Save then Rotate writes the rotated image). A step failing after the save writes
/// nothing, as when Batch saved only after the action.
#[test]
fn batch_applies_the_steps_after_a_save_while_its_document_is_open() {
    let dir = tmp("batch-save-then-edit");
    let red = png(&dir, "red.png", 8, 8, "#ff0000");
    let mut s = Session::new();
    let out = join(&dir, "edited");
    let steps = json!([["file.saveAs", {}], ["image.adjustments.invert", {}]]);
    let r = s.execute("file.automate.batch", json!({"input": [red], "output": out, "format": "png", "steps": steps})).unwrap();
    assert_eq!(r["errors"], json!([]), "{r}");
    let saved = photocraft_io::import("red.png", &std::fs::read(join(&out, "red.png")).unwrap()).unwrap().document;
    assert_eq!(photocraft_compose::render(&saved, Rect::new(1, 1, 2, 2)).px[0], [0.0, 1.0, 1.0, 1.0]);

    let out = join(&dir, "failed");
    let steps = json!([["image.adjustments.invert", {}], ["file.saveAs", {}], ["layer.select", {"layer": "missing"}]]);
    let r = s.execute("file.automate.batch", json!({"input": [red], "output": out, "format": "png", "steps": steps})).unwrap();
    assert_eq!(r["errors"].as_array().unwrap().len(), 1, "{r}");
    assert!(!std::path::Path::new(&join(&out, "red.png")).exists(), "{r}");
}

#[test]
fn auxiliary_flattening_refuses_oversized_native_canvases() {
    let dir = tmp("oversized-flatten");
    let mut s = session(4, 4, 8);
    s.edit("large sparse canvas", |doc, _| {
        doc.size = photocraft_doc::Size::new(100_000, 100_000);
        Ok(())
    })
    .unwrap();
    let source = join(&dir, "large.pcraft");
    save_doc(doc(&s), &source, None).unwrap();
    let copy = join(&dir, "copy.pcraft");
    let error = s.execute("file.saveACopy", json!({"path": copy, "layers": false})).unwrap_err().to_string();
    assert!(error.contains("too large to flatten"), "{error}");
    assert!(!std::path::Path::new(&copy).exists());
    let mut target = session(4, 4, 8);
    let error = target.execute("file.placeEmbedded", json!({"path": source})).unwrap_err().to_string();
    assert!(error.contains("too large to flatten"), "{error}");
    let error = target.execute("file.scripts.loadFilesIntoStack", json!({"paths": [source]})).unwrap_err().to_string();
    assert!(error.contains("too large to flatten"), "{error}");
    assert_eq!(target.documents().len(), 1);
}

#[test]
fn restricted_engine_saves_embed_no_linked_image() {
    let dir = tmp("gated-linked-save");
    let image = png(&dir, "outside.png", 4, 4, "#1234ab");
    let png_bytes = std::fs::read(&image).unwrap();
    let mut s = session(4, 4, 8);
    s.execute("file.placeLinked", json!({"path": image})).unwrap();
    let save = |s: &mut Session| {
        let path = join(&dir, "copy.psd");
        s.execute("file.saveACopy", json!({"path": path})).unwrap();
        std::fs::read(path).unwrap()
    };
    let contains = |bytes: &[u8]| bytes.windows(png_bytes.len()).any(|w| w == png_bytes);
    assert!(contains(&save(&mut s)));
    s.authorize = Some(|_, _| Ok(()));
    assert!(!contains(&save(&mut s)));
}

#[test]
fn batch_carries_the_authorization_gate_into_scratch_steps() {
    let dir = tmp("gated-batch");
    let input = png(&dir, "input.png", 4, 4, "#1234ab");
    let mut s = Session::new();
    s.authorize = Some(|id, _| if id == "image.adjustments.invert" { Err(EngineError::Other("denied test step".into())) } else { Ok(()) });
    let r = s
        .execute("file.automate.batch", json!({"input": [input], "output": join(&dir, "out"), "format": "png", "steps": [["image.adjustments.invert", {}]]}))
        .unwrap();
    assert_eq!(r["files"], json!([]));
    assert!(r["errors"][0]["error"].as_str().unwrap().contains("denied test step"), "{r}");
}

#[test]
fn image_processor_scratch_sessions_answer_to_the_authorization_gate() {
    fn deny_image(id: &str, _: &Value) -> Result<()> {
        if id.starts_with("image.") { Err(EngineError::Other(format!("automation command `{id}` is disabled"))) } else { Ok(()) }
    }
    let dir = tmp("proc-gate");
    let input = png(&dir, "a.png", 40, 20, "#ff0000");
    let mut s = Session::new();
    s.authorize = Some(deny_image);
    let r =
        s.execute("file.scripts.imageProcessor", json!({"input": [input], "output": join(&dir, "out"), "format": "jpg", "width": 20, "height": 20})).unwrap();
    assert_eq!(r["files"], json!([]), "{r}");
    assert!(r["errors"][0]["error"].as_str().unwrap().contains("image.imageSize"), "{r}");
}

#[test]
fn batch_save_points_answer_to_the_authorization_gate() {
    fn deny_save(id: &str, _: &Value) -> Result<()> {
        if id == "file.save" { Err(EngineError::Other(format!("automation command `{id}` is disabled"))) } else { Ok(()) }
    }
    let dir = tmp("batch-save-gate");
    let input = png(&dir, "a.png", 8, 8, "#ff0000");
    let out = join(&dir, "out");
    let mut s = Session::new();
    s.authorize = Some(deny_save);
    let r = s.execute("file.automate.batch", json!({"steps": [["file.save", {}]], "input": [input], "output": out, "format": "png"})).unwrap();
    assert_eq!(r["files"], json!([]), "{r}");
    assert!(r["errors"][0]["error"].as_str().unwrap().contains("file.save"), "{r}");
    assert!(!std::path::Path::new(&join(&out, "a.png")).exists());
}

#[test]
fn batch_does_not_inherit_caller_actions_or_write_their_recorded_save_paths() {
    let dir = tmp("caller-action-scope");
    let input = png(&dir, "input.png", 4, 4, "#1234ab");
    let elsewhere = join(&dir, "recorded.png");
    let mut s = Session::new();
    s.actions.list.push(crate::actions_cmds::Action { name: "save elsewhere".into(), steps: vec![("file.saveACopy".into(), json!({"path": elsewhere}))] });
    let r = s
        .execute(
            "file.automate.batch",
            json!({"input": [input], "output": join(&dir, "out"), "format": "png", "steps": [["actions.play", {"action": "save elsewhere"}]]}),
        )
        .unwrap();
    assert_eq!(r["files"], json!([]), "{r}");
    assert!(r["errors"][0]["error"].as_str().unwrap().contains("no action named"), "{r}");
    assert!(!std::path::Path::new(&elsewhere).exists());
}

/// Upstream 7b7dde38: without `format`, each jpeg/psd/tiff section writes its own copy.
#[test]
fn image_processor_writes_each_format_with_its_own_settings() {
    let cmd = "file.scripts.imageProcessor";
    let dir = tmp("processor-formats");
    let a = png(&join(&dir, "in"), "a.png", 40, 20, "#b05980");
    let out = join(&dir, "out");
    let mut s = Session::new();
    let sections = json!({
        "input": [a], "output": out,
        "jpeg": {"quality": 7, "resize": true, "width": 20, "height": 18},
        "psd": {"resize": true, "width": 10, "height": 10},
        "tiff": {"lzw": true}
    });
    let r = s.execute(cmd, sections).unwrap();
    assert_eq!(r["errors"], json!([]), "{r}");
    assert_eq!(r["files"], json!([join(&out, "a.jpg"), join(&out, "a.psd"), join(&out, "a.tif")]));
    let size = |name: &str| {
        let d = photocraft_io::import(name, &std::fs::read(join(&out, name)).unwrap()).unwrap().document;
        (d.size.width, d.size.height)
    };
    assert_eq!((size("a.jpg"), size("a.psd"), size("a.tif")), ((20, 10), (10, 5), (40, 20)));
    let tiff = photocraft_codecs::tiff_info(&std::fs::read(join(&out, "a.tif")).unwrap()).unwrap();
    assert_eq!(tiff.pages[0].compression, 5, "the TIFF is LZW compressed");

    // An input in the output folder is reported under its format, not replaced by its own copy.
    let psd = join(&out, "a.psd");
    let before = std::fs::read(&psd).unwrap();
    let r = s.execute(cmd, json!({"input": [psd], "output": out, "jpeg": {}, "psd": {}})).unwrap();
    assert_eq!(r["files"], json!([join(&out, "a_1.jpg")]), "{r}");
    assert_eq!(r["errors"][0]["format"], "psd", "{r}");
    assert_eq!(std::fs::read(&psd).unwrap(), before);

    // No enabled section, or a bad one, fails before any file is written.
    let none = join(&dir, "none");
    assert!(s.execute(cmd, json!({"input": [a], "output": none, "jpeg": false, "psd": {"enabled": false}})).is_err());
    assert!(s.execute(cmd, json!({"input": [a], "output": none, "jpeg": {}, "tiff": {"lzw": "true"}})).is_err());
    assert!(!std::path::Path::new(&none).exists());
}

/// Upstream 2fc63aee: Image Processor never replaces a file already in its output folder; it
/// takes the first free `_<n>` name. Batch keeps its plain name.
#[test]
fn image_processor_keeps_existing_files_in_the_output_folder() {
    let cmd = "file.scripts.imageProcessor";
    let dir = tmp("processor-unique");
    let a = png(&join(&dir, "in"), "a.png", 2, 1, "#ff0000");
    let out = join(&dir, "out");
    std::fs::create_dir_all(&out).unwrap();
    let old = ["a.jpg", "a_1.jpg", "a.tif"];
    for name in old {
        std::fs::write(join(&out, name), name).unwrap();
    }
    let mut s = Session::new();
    let r = s.execute(cmd, json!({"input": [a], "output": out, "jpeg": {}, "tiff": {}})).unwrap();
    assert_eq!(r, json!({"files": [join(&out, "a_2.jpg"), join(&out, "a_1.tif")], "errors": []}));
    let r = s.execute(cmd, json!({"input": [a], "output": out, "format": "jpg"})).unwrap();
    assert_eq!(r, json!({"files": [join(&out, "a_3.jpg")], "errors": []}));
    for name in old {
        assert_eq!(std::fs::read(join(&out, name)).unwrap(), name.as_bytes());
    }
    for name in ["a_2.jpg", "a_1.tif", "a_3.jpg"] {
        let d = photocraft_io::import(name, &std::fs::read(join(&out, name)).unwrap()).unwrap().document;
        assert_eq!((d.size.width, d.size.height), (2, 1));
    }
    let r = s.execute("file.automate.batch", json!({"input": [a], "output": out, "format": "jpg", "steps": []})).unwrap();
    assert_eq!(r["files"], json!([join(&out, "a.jpg")]), "{r}");
}

/// A folder or a dangling symlink at a free-name candidate is skipped and left alone, and two
/// inputs with one output name are still reported when the folder already held that name.
#[cfg(unix)]
#[test]
fn image_processor_skips_folders_and_dangling_links_at_candidate_names() {
    let dir = tmp("processor-unique-links");
    let input = join(&dir, "in");
    png(&input, "a.png", 2, 1, "#ff0000");
    png(&input, "a.tif", 2, 1, "#00ff00");
    let out = join(&dir, "out");
    std::fs::create_dir_all(join(&out, "a.jpg")).unwrap();
    std::os::unix::fs::symlink("missing", join(&out, "a_1.jpg")).unwrap();
    let r = Session::new().execute("file.scripts.imageProcessor", json!({"input": input, "output": out, "format": "jpg"})).unwrap();
    assert_eq!(r["files"], json!([join(&out, "a_2.jpg")]), "{r}");
    assert!(r["errors"][0]["error"].as_str().unwrap().contains("not written"), "{r}");
    assert!(std::path::Path::new(&join(&out, "a.jpg")).is_dir());
    assert!(std::fs::symlink_metadata(join(&out, "a_1.jpg")).unwrap().file_type().is_symlink());
}

/// Upstream 11c77d26: every non-empty choice of formats writes each input once per format.
#[test]
fn image_processor_writes_every_nonempty_format_combination() {
    let cmd = "file.scripts.imageProcessor";
    let dir = tmp("processor-combinations");
    let input = join(&dir, "in");
    let inputs = [png(&input, "first.png", 40, 20, "#b05980"), png(&input, "second.png", 40, 20, "#b05980")];
    let formats = [("jpeg", "jpg"), ("psd", "psd"), ("tiff", "tif")];
    let mut s = Session::new();
    for mask in 1..8 {
        let out = join(&dir, &format!("out-{mask}"));
        let mut params = json!({"input": inputs, "output": out});
        let mut expected = Vec::new();
        for (bit, (key, ext)) in formats.iter().enumerate() {
            let enabled = (mask & (1 << bit)) != 0;
            params[*key] = json!({"enabled": enabled});
            if enabled {
                expected.extend(["first", "second"].map(|name| join(&out, &format!("{name}.{ext}"))));
            }
        }
        let r = s.execute(cmd, params).unwrap();
        assert_eq!(r["errors"], json!([]), "{r}");
        assert_eq!(r["files"], json!(expected), "mask {mask}");
    }
}

/// Upstream 11c77d26: a bad or missing section fails the run before any format writes.
#[test]
fn image_processor_invalid_settings_fail_before_any_format_writes() {
    let cmd = "file.scripts.imageProcessor";
    let dir = tmp("processor-invalid");
    let a = png(&join(&dir, "in"), "a.png", 40, 20, "#b05980");
    let out = join(&dir, "out");
    let mut s = Session::new();
    for settings in [
        json!({"jpeg": false, "psd": {"enabled": false}, "tiff": null}),
        json!({"jpeg": {}, "psd": 7}),
        json!({"jpeg": {}, "tiff": {"lzw": "true"}}),
        json!({"jpeg": {"quality": 0}}),
        json!({"jpeg": {"quality": "5"}}),
        json!({"jpeg": {}, "psd": {"resize": true, "width": 30001}}),
        json!({"jpeg": {}, "tiff": {"resize": true, "height": 0}}),
    ] {
        let mut params = settings;
        params["input"] = json!([a]);
        params["output"] = json!(out);
        assert!(s.execute(cmd, params.clone()).is_err(), "{params}");
        assert!(!std::path::Path::new(&out).exists());
    }
}

/// Upstream e3a84b62: `tiffPyramid` writes reduced-resolution levels after the image,
/// `tiffTransparency` false composites a transparent document over white and `tiffCompression`
/// picks the compression. Bad values are refused before anything is written.
#[test]
fn save_a_copy_writes_the_tiff_options_asked_for() {
    let dir = tmp("tiff-options");
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 200, "height": 100, "background": "transparent"})).unwrap();
    let out = join(&dir, "p.tif");
    s.execute("file.saveACopy", json!({"path": out, "tiffPyramid": true})).unwrap();
    let bytes = std::fs::read(&out).unwrap();
    let sizes: Vec<(u32, u32)> = photocraft_codecs::tiff_info(&bytes).unwrap().pages.iter().map(|p| (p.width, p.height)).collect();
    assert_eq!(sizes, [(200, 100), (100, 50), (50, 25)]);
    for (t, alpha) in [(None, true), (Some(true), true), (Some(false), false)] {
        let mut p = json!({"path": out});
        if let Some(t) = t {
            p["tiffTransparency"] = json!(t);
        }
        s.execute("file.saveACopy", p).unwrap();
        let img = photocraft_codecs::decode(&std::fs::read(&out).unwrap()).unwrap();
        assert_eq!(img.layout().has_alpha(), alpha, "{t:?}");
    }
    // Unset keeps the encoder's ZIP.
    for (c, tag) in [(None, 8), (Some("none"), 1), (Some("lzw"), 5), (Some("zip"), 8)] {
        let mut p = json!({"path": out});
        if let Some(c) = c {
            p["tiffCompression"] = json!(c);
        }
        s.execute("file.saveACopy", p).unwrap();
        let info = photocraft_codecs::tiff_info(&std::fs::read(&out).unwrap()).unwrap();
        assert_eq!(info.pages[0].compression, tag, "{c:?}");
    }
    for (key, bad) in [
        ("tiffPyramid", json!("yes")),
        ("tiffPyramid", json!(1)),
        ("tiffTransparency", json!("off")),
        ("tiffTransparency", json!([])),
        ("tiffCompression", json!("jpeg")),
        ("tiffCompression", json!(5)),
    ] {
        let out = join(&dir, "bad.tif");
        let r = s.execute("file.saveACopy", json!({"path": out, key: bad}));
        assert!(matches!(r, Err(EngineError::BadParams { .. })), "{key} {bad}: {r:?}");
        assert!(!std::path::Path::new(&out).exists(), "{key} {bad}: nothing written");
    }
}

#[path = "load_stack_tests.rs"]
mod load_stack_tests;
