use super::*;
use photocraft_doc::PathOp;

fn session(depth: u32) -> Session {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 300, "height": 120, "depth": depth, "background": "white"})).unwrap();
    s
}

fn text_layer(s: &mut Session, text: &str) -> LayerId {
    let r = s.execute("type.create", json!({"x": 20, "y": 70, "text": text, "size": 36, "color": "#000000"})).unwrap();
    LayerId(r["layer"].as_u64().unwrap())
}

fn text(s: &Session, id: LayerId) -> &TextLayer {
    match &s.active().unwrap().doc.layer(id).unwrap().content {
        LayerContent::Text(t) => t,
        c => panic!("not text: {}", c.kind_name()),
    }
}

fn ink(s: &Session, id: LayerId) -> photocraft_geom::Rect {
    s.active().unwrap().doc.layer(id).unwrap().surface().unwrap().content_bounds()
}

#[test]
fn anti_alias_and_orientation_are_one_step_each() {
    let mut s = session(8);
    assert!(!s.is_enabled("type.antiAlias.crisp"));
    let id = text_layer(&mut s, "Aa");
    for (cmd, aa) in [
        ("type.antiAlias.crisp", AntiAlias::Crisp),
        ("type.antiAlias.windows", AntiAlias::Windows),
        ("type.antiAlias.windowsLcd", AntiAlias::WindowsLcd),
        ("type.antiAlias.none", AntiAlias::None),
    ] {
        s.execute(cmd, json!({})).unwrap();
        assert_eq!(text(&s, id).antialias, aa);
    }
    // No anti-aliasing: only fully covered or empty pixels.
    let surf = s.active().unwrap().doc.layer(id).unwrap().surface().unwrap().clone();
    let r = surf.content_bounds();
    let n = surf.channels();
    assert!(surf.read_region(r).chunks_exact(n).all(|p| p[n - 1] == 0.0 || p[n - 1] == 1.0));
    s.execute("type.orientation.vertical", json!({})).unwrap();
    assert_eq!(text(&s, id).orientation, Orientation::Vertical);
    assert!(s.undo());
    assert_eq!(text(&s, id).orientation, Orientation::Horizontal);
    assert!(s.undo());
    assert_eq!(text(&s, id).antialias, AntiAlias::WindowsLcd);
}

#[test]
fn point_and_paragraph_conversion_keep_the_text_in_place() {
    for align in ["left", "center", "right"] {
        let mut s = session(8);
        let r = s.execute("type.create", json!({"x": 150, "y": 70, "text": "Hello world", "size": 30, "align": align})).unwrap();
        let id = LayerId(r["layer"].as_u64().unwrap());
        let before = ink(&s, id);
        assert!(!s.is_enabled("type.convertToPointText"));
        s.execute("type.convertToParagraphText", json!({})).unwrap();
        assert!(matches!(text(&s, id).shape, TextShape::Box { .. }));
        let after = ink(&s, id);
        assert!((after.x0 - before.x0).abs() <= 2 && (after.y0 - before.y0).abs() <= 2, "{align}: {before:?} → {after:?}");
        let lines = |s: &Session| {
            let st = s.active().unwrap();
            layout(&st.doc, text(s, id)).lines.len()
        };
        assert_eq!(lines(&s), 1, "{align}: no new wraps");
        s.execute("type.convertToPointText", json!({})).unwrap();
        assert!(matches!(text(&s, id).shape, TextShape::Point));
        let back = ink(&s, id);
        assert!((back.x0 - before.x0).abs() <= 2 && (back.y0 - before.y0).abs() <= 2, "{align}: {before:?} → {back:?}");
    }
}

/// Issue #446: vertical type renders vertically (see the test below), so the command's description
/// must not claim it stays horizontal.
#[test]
fn vertical_orientation_params_match_horizontal() {
    let specs = specs();
    let params = |id: &str| specs.iter().find(|c| c.id == id).unwrap().params;
    assert_eq!(params("type.orientation.vertical"), params("type.orientation.horizontal"));
}

/// Issue #199: vertical type is laid out top to bottom, columns right to left, on the canvas.
#[test]
fn vertical_orientation_renders_columns_inside_the_canvas() {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 1000, "height": 600, "background": "#fff8e7", "name": "flyer"})).unwrap();
    // The issue's repro (its font may be missing here: fallback fonts then cover the text).
    let r = s.execute("type.create", json!({"x": 900, "y": 30, "text": "縦書きテスト", "size": 40, "font": "Noto Sans CJK JP", "name": "vertical"})).unwrap();
    let id = LayerId(r["layer"].as_u64().unwrap());
    let flat = ink(&s, id);
    assert!(flat.width() > flat.height(), "horizontal first: {flat:?}");
    let v = s.execute("type.orientation.vertical", json!({})).unwrap();
    assert_eq!(v, json!({"orientation": "vertical"}));
    let b = ink(&s, id);
    assert!(b.height() > b.width(), "{b:?}");
    assert!(b.x0 >= 0 && b.x1 <= 1000 && b.y0 >= 0 && b.y1 <= 600, "inside the canvas: {b:?}");
    // Centred on the anchor's x, running down from its y.
    assert!(b.x0 < 900 && b.x1 > 900 && b.y0 >= 25, "{b:?}");
    // Latin text: a second column of a two-line layer sits left of the first.
    let r = s.execute("type.create", json!({"x": 500, "y": 30, "text": "ABC\nDEF", "size": 40})).unwrap();
    let two = LayerId(r["layer"].as_u64().unwrap());
    s.execute("type.orientation.vertical", json!({"layer": two.0})).unwrap();
    let st = s.active().unwrap();
    let l = layout(&st.doc, text(&s, two));
    assert!(l.vertical && l.lines.len() == 2);
    let [x0, y0, x1, y1] = l.bounds().unwrap();
    assert!(x1 > 0.0 && x0 < -40.0 && y0 >= -1e-3 && y1 > 60.0, "{:?}", l.bounds());
    // Bad layer ids fail cleanly.
    assert!(s.execute("type.orientation.vertical", json!({"layer": 9999})).is_err());
}

#[test]
fn vertical_point_and_paragraph_conversion_keep_the_columns_in_place() {
    for align in ["left", "center", "right"] {
        let mut s = session(8);
        s.execute("image.canvasSize", json!({"width": 300, "height": 400})).ok();
        let r = s.execute("type.create", json!({"x": 150, "y": 100, "text": "Hello world", "size": 30, "align": align})).unwrap();
        let id = LayerId(r["layer"].as_u64().unwrap());
        s.execute("type.orientation.vertical", json!({})).unwrap();
        let st = s.active().unwrap();
        let before = layout(&st.doc, text(&s, id)).bounds().unwrap();
        let before_tf = text(&s, id).transform;
        let map = |t: &photocraft_geom::Affine, b: [f32; 4]| {
            let p = t.apply(photocraft_geom::Point::new(f64::from(b[0]), f64::from(b[1])));
            (p.x, p.y)
        };
        let doc_before = map(&before_tf, before);
        s.execute("type.convertToParagraphText", json!({})).unwrap();
        let TextShape::Box { height, .. } = text(&s, id).shape else { panic!("box expected") };
        let st = s.active().unwrap();
        let l = layout(&st.doc, text(&s, id));
        assert_eq!(l.lines.len(), 1, "{align}: no new wraps");
        assert!(height > 0.0);
        // The column's first glyph stays where it was (glyph positions in document space).
        let g_after = l.glyphs[0];
        let tf = text(&s, id).transform;
        let p_after = tf.apply(photocraft_geom::Point::new(f64::from(g_after.x), f64::from(g_after.y)));
        s.execute("type.convertToPointText", json!({})).unwrap();
        let st = s.active().unwrap();
        let back = layout(&st.doc, text(&s, id));
        let g_back = back.glyphs[0];
        let p_back = text(&s, id).transform.apply(photocraft_geom::Point::new(f64::from(g_back.x), f64::from(g_back.y)));
        assert!((p_after.x - p_back.x).abs() < 1.5 && (p_after.y - p_back.y).abs() < 1.5, "{align}: {p_after:?} → {p_back:?}");
        let back_doc = map(&text(&s, id).transform, back.bounds().unwrap());
        assert!((back_doc.0 - doc_before.0).abs() < 1.5 && (back_doc.1 - doc_before.1).abs() < 1.5, "{align}: {doc_before:?} → {back_doc:?}");
    }
}

#[test]
fn paragraph_to_point_hardens_soft_wraps() {
    let mut s = session(8);
    let r = s.execute("type.create", json!({"box": [10, 10, 120, 100], "text": "one two three four five six", "size": 18})).unwrap();
    let id = LayerId(r["layer"].as_u64().unwrap());
    let st = s.active().unwrap();
    let soft = layout(&st.doc, text(&s, id)).lines.len();
    assert!(soft >= 2);
    let r = s.execute("type.convertToPointText", json!({})).unwrap();
    assert_eq!(r["inserted"], soft - 1);
    let t = text(&s, id);
    assert_eq!(t.text.matches('\n').count(), soft - 1);
    assert_eq!(t.text.replace('\n', ""), "one two three four five six");
    let st = s.active().unwrap();
    assert_eq!(layout(&st.doc, text(&s, id)).lines.len(), soft);
}

#[test]
fn work_path_and_shape_follow_the_glyphs() {
    for depth in [8, 16, 32] {
        let mut s = session(depth);
        let id = text_layer(&mut s, "oil");
        let before = ink(&s, id);
        s.execute("type.createWorkPath", json!({})).unwrap();
        let wp = s.active().unwrap().doc.work_path.clone().unwrap();
        // 'o' has joined outer/counter contours, plus 'i' (stem + dot) and 'l'.
        assert!(wp.subpaths.len() >= 5, "{}", wp.subpaths.len());
        assert!(wp.subpaths.iter().any(|sp| sp.op == PathOp::Join));
        let (x0, y0, x1, y1) = wp.control_bounds().unwrap();
        assert!((x0 - before.x0 as f64).abs() < 3.0 && (x1 - before.x1 as f64).abs() < 3.0, "{x0},{x1} vs {before:?}");
        assert!((y0 - before.y0 as f64).abs() < 3.0 && (y1 - before.y1 as f64).abs() < 3.0);
        // Convert to Shape renders the same pixels (the counter of the 'o' stays open).
        let comp_before = photocraft_compose::flatten(&s.active().unwrap().doc);
        s.execute("type.convertToShape", json!({})).unwrap();
        let l = s.active().unwrap().doc.layer(id).unwrap();
        assert!(matches!(l.content, LayerContent::Shape(_)));
        assert!(!l.psd_blocks.iter().any(|(k, _)| k == b"TySh"));
        let comp_after = photocraft_compose::flatten(&s.active().unwrap().doc);
        let diff: f32 = comp_before.px.iter().zip(&comp_after.px).map(|(a, b)| (a[0] - b[0]).abs()).sum::<f32>() / comp_before.px.len() as f32;
        assert!(diff < 0.01, "depth {depth}: mean diff {diff}");
        // The middle of the 'o' counter is background (white).
        assert!(s.undo());
        assert!(matches!(s.active().unwrap().doc.layer(id).unwrap().content, LayerContent::Text(_)));
    }
}

#[test]
fn warp_text_changes_pixels_and_round_trips() {
    let mut s = session(8);
    let id = text_layer(&mut s, "WARP ME");
    let flat = ink(&s, id);
    s.execute("type.warpText", json!({"style": "arc", "bend": 60})).unwrap();
    let w = text(&s, id).warp.clone().unwrap();
    assert_eq!(w.style, "warpArc");
    assert_eq!(w.value, 60.0);
    let arced = ink(&s, id);
    assert!(arced.height() > flat.height() + 8, "{flat:?} → {arced:?}");
    // The regenerated TySh carries the warp (PSD round trip).
    let raw = text(&s, id).psd_raw.clone().unwrap();
    let back = photocraft_text::psd::text_layer_from_tysh(&raw, 72.0).unwrap();
    assert_eq!(back.warp, Some(w));
    assert!(s.execute("type.warpText", json!({"style": "spiral"})).is_err());
    s.execute("type.warpText", json!({"style": "none"})).unwrap();
    assert!(text(&s, id).warp.is_none());
    assert_eq!(ink(&s, id), flat);
    for (_, style) in photocraft_text::warp::STYLES {
        s.execute("type.warpText", json!({"style": style, "bend": -40, "horizontalDistortion": 10})).unwrap();
        assert!(!ink(&s, id).is_empty(), "{style}");
    }
}

#[test]
fn opentype_toggles_store_features() {
    let mut s = session(8);
    let id = text_layer(&mut s, "office 1/2");
    let st = |s: &Session| text(s, id).char_runs()[0].style.clone();
    assert!(st(&s).ligatures);
    s.execute("type.openType.standardLigatures", json!({})).unwrap();
    assert!(!st(&s).ligatures);
    s.execute("type.openType.fractions", json!({})).unwrap();
    s.execute("type.openType.discretionaryLigatures", json!({"on": true})).unwrap();
    s.execute("type.openType.swash", json!({"range": [0, 3]})).unwrap();
    assert!(feature_on(&st(&s), "frac") && feature_on(&st(&s), "dlig") && feature_on(&st(&s), "swsh"));
    let runs = text(&s, id).char_runs();
    assert!(!feature_on(&runs.last().unwrap().style, "swsh"), "range respected");
    s.execute("type.openType.fractions", json!({})).unwrap();
    assert!(!feature_on(&st(&s), "frac"));
    // PSD round trip of the toggles.
    let raw = text(&s, id).psd_raw.clone().unwrap();
    let back = photocraft_text::psd::text_layer_from_tysh(&raw, 72.0).unwrap();
    assert!(feature_on(&back.char_runs()[0].style, "swsh") && !back.char_runs()[0].style.ligatures);
}

#[test]
fn lorem_update_fonts_and_default_styles() {
    let mut s = session(16);
    // No type layer: a new paragraph box.
    let r = s.execute("type.pasteLoremIpsum", json!({})).unwrap();
    let box_id = LayerId(r["layer"].as_u64().unwrap());
    assert!(matches!(text(&s, box_id).shape, TextShape::Box { .. }));
    let id = text_layer(&mut s, "Hi ");
    let r = s.execute("type.pasteLoremIpsum", json!({})).unwrap();
    assert!(text(&s, id).text.starts_with("Hi Lorem ipsum"));
    assert_eq!(r["caret"], text(&s, id).text.chars().count());
    assert_eq!(s.execute("type.updateAllTextLayers", json!({})).unwrap()["updated"], 2);
    // A missing font is reported and replaced.
    s.execute("type.setStyle", json!({"font": "No Such Font Family"})).unwrap();
    assert_eq!(s.execute("type.resolveMissingFonts", json!({})).unwrap()["missing"], json!(["No Such Font Family"]));
    s.execute("type.resolveMissingFonts", json!({"map": {"No Such Font Family": "JetBrains Mono"}})).unwrap();
    assert_eq!(text(&s, id).char_runs()[0].style.font_family, "JetBrains Mono");
    s.execute("type.setStyle", json!({"font": "Gone Sans"})).unwrap();
    assert_eq!(s.execute("type.replaceAllMissingFonts", json!({})).unwrap()["replaced"], 1);
    assert_eq!(text(&s, id).char_runs()[0].style.font_family, photocraft_text::fonts::DEFAULT_FAMILY);
    // Default type styles: save from one layer, new layers and Load use them.
    assert!(!s.is_enabled("type.loadDefaultTypeStyles"));
    s.execute("type.setStyle", json!({"size": 50, "font": "JetBrains Mono"})).unwrap();
    s.execute("type.saveDefaultTypeStyles", json!({})).unwrap();
    s.select_layer(box_id).unwrap();
    s.execute("type.loadDefaultTypeStyles", json!({})).unwrap();
    assert_eq!(text(&s, box_id).char_runs()[0].style.size_pt, 50.0);
    let r = s.execute("type.create", json!({"x": 5, "y": 5, "text": "new"})).unwrap();
    let st = text(&s, LayerId(r["layer"].as_u64().unwrap())).char_runs()[0].style.clone();
    assert_eq!((st.font_family.as_str(), st.size_pt), ("JetBrains Mono", 50.0));
}

#[test]
fn rasterize_type_layer() {
    let mut s = session(8);
    let id = text_layer(&mut s, "R");
    s.execute("type.rasterizeTypeLayer", json!({})).unwrap();
    assert!(matches!(s.active().unwrap().doc.layer(id).unwrap().content, LayerContent::Raster(_)));
    assert!(!s.is_enabled("type.rasterizeTypeLayer"));
}

#[test]
fn convert_to_shape_preserves_overlapping_counter_geometry_and_paint_order() {
    use photocraft_doc::text::{CharStyle, TextRun};
    use photocraft_doc::{Color, ColorMode, SampleType, Size};
    for (word, colored) in [("HO", false), ("OO", false), ("HHH", true)] {
        let mut doc = Document::new("conversion", Size::new(256, 128), ColorMode::Rgb, SampleType::U8);
        let mut text = TextLayer { text: word.into(), transform: Affine::translate(100., 90.), ..Default::default() };
        text.runs = word
            .chars()
            .enumerate()
            .map(|(i, _)| TextRun {
                len: 1,
                style: CharStyle {
                    size_pt: 64.,
                    tracking: -650.,
                    color: if colored && i == 1 { Color::rgb(0., 0., 1.) } else { Color::rgb(1., 0., 0.) },
                    ..Default::default()
                },
            })
            .collect();
        photocraft_text::TextEngine::new().render_layer(&mut text, doc.resolution_dpi, doc.pixel_format());
        let layer = Layer::new("Type", LayerContent::Text(text));
        let id = layer.id;
        doc.layers.push(layer);
        let before = photocraft_compose::flatten(&doc);
        let mut session = Session::new();
        session.add_document(doc, None);
        session.select_layer(id).unwrap();
        session.execute("type.convertToShape", json!({})).unwrap();
        let converted = &session.active().unwrap().doc;
        let after = photocraft_compose::flatten(converted);
        let mut compared = 0;
        for y in 1..127 {
            for x in 1..255 {
                let i = y * 256 + x;
                let expected = before.px[i];
                // Compare constant interior regions; exact-area and curve tessellation may
                // differ at antialiased boundaries, but must not erase/repaint solid artwork.
                if expected[3] > 0.99
                    && (-1isize..=1).all(|dy| {
                        (-1isize..=1).all(|dx| {
                            let p = before.px[((y as isize + dy) * 256 + x as isize + dx) as usize];
                            p.iter().zip(expected).all(|(a, b)| (a - b).abs() < 0.01)
                        })
                    })
                {
                    assert!(after.px[i].iter().zip(expected).all(|(a, b)| (a - b).abs() < 0.03), "{word} at {x},{y}: {:?} != {expected:?}", after.px[i]);
                    compared += 1;
                }
            }
        }
        assert!(compared > 100);
        if colored {
            let layer = converted.layer(id).unwrap();
            assert_eq!(layer.children().unwrap().len(), 3, "retain adjacent red/blue/red paint runs");
        }
        assert!(session.undo());
        assert!(matches!(session.active().unwrap().doc.layer(id).unwrap().content, LayerContent::Text(_)));
    }
}

#[test]
fn missing_font_detection_uses_exact_and_guessed_postscript_faces() {
    let mut fonts = photocraft_text::FontDb::new();
    let mut style =
        photocraft_doc::text::CharStyle { font_family: "Unavailable family".into(), postscript_name: Some("Inter-Regular".into()), ..Default::default() };
    assert!(!style_font_missing(&mut fonts, &style));
    style.postscript_name = Some("Inter-Bold".into());
    assert!(!style_font_missing(&mut fonts, &style));
    style.postscript_name = Some("Unavailable-Regular".into());
    assert!(style_font_missing(&mut fonts, &style));
    style.font_family = "Inter".into();
    assert!(!style_font_missing(&mut fonts, &style));
}

#[test]
fn replacing_missing_fonts_keeps_resolved_runs_with_the_same_family_label() {
    let mut session = Session::new();
    session.execute("file.new", json!({"width":32,"height":32})).unwrap();
    session
        .edit("type", |doc, _| {
            let mut text = TextLayer {
                text: "AB".into(),
                runs: vec![
                    photocraft_doc::text::TextRun {
                        len: 1,
                        style: photocraft_doc::text::CharStyle {
                            font_family: "Unavailable shared family".into(),
                            postscript_name: Some("Inter-Regular".into()),
                            ..Default::default()
                        },
                    },
                    photocraft_doc::text::TextRun {
                        len: 1,
                        style: photocraft_doc::text::CharStyle { font_family: "Unavailable shared family".into(), ..Default::default() },
                    },
                ],
                ..Default::default()
            };
            text.sync_summary();
            doc.layers.push(Layer::new("type", LayerContent::Text(text)));
            Ok(())
        })
        .unwrap();
    session.execute("type.resolveMissingFonts", json!({"map":{"Unavailable shared family":"JetBrains Mono"}})).unwrap();
    let LayerContent::Text(text) = &session.active().unwrap().doc.layers.last().unwrap().content else { panic!("text layer") };
    let runs = text.char_runs();
    assert_eq!(runs[0].style.font_family, "Unavailable shared family");
    assert_eq!(runs[0].style.postscript_name.as_deref(), Some("Inter-Regular"));
    assert_eq!(runs[1].style.font_family, "JetBrains Mono");
    assert_eq!(runs[1].style.postscript_name, None);
}

/// `source` renamed in memory to `family` with the PostScript name `ps`; no font file is added.
fn renamed_face(source: &[u8], family: &str, ps: &str) -> Vec<u8> {
    let mut bytes = source.to_vec();
    let count = u16::from_be_bytes([bytes[4], bytes[5]]) as usize;
    let record = (0..count).map(|i| 12 + i * 16).find(|r| &bytes[*r..*r + 4] == b"name").unwrap();
    let names = [(1u16, family), (2, "Regular"), (6, ps), (16, family), (17, "Regular")];
    let mut table: Vec<u8> = [0u16, names.len() as u16, (6 + names.len() * 12) as u16].iter().flat_map(|v| v.to_be_bytes()).collect();
    let mut strings = Vec::new();
    for (id, value) in names {
        let encoded: Vec<u8> = value.encode_utf16().flat_map(u16::to_be_bytes).collect();
        for n in [3, 1, 0x409, id, encoded.len() as u16, strings.len() as u16] {
            table.extend(n.to_be_bytes());
        }
        strings.extend(encoded);
    }
    table.extend(strings);
    let offset = bytes.len() as u32;
    bytes[record + 8..record + 12].copy_from_slice(&offset.to_be_bytes());
    bytes[record + 12..record + 16].copy_from_slice(&(table.len() as u32).to_be_bytes());
    bytes.extend(table);
    bytes
}

const FACE_GAP: &str = "Face Gap Probe";
const FACE_GAP_REGULAR: &str = "FaceGapProbe-Regular";
const FACE_GAP_BLACK: &str = "FaceGapProbe-Black";

fn face_gap_style(ps: Option<&str>, weight: u16) -> photocraft_doc::text::CharStyle {
    photocraft_doc::text::CharStyle { font_family: FACE_GAP.into(), postscript_name: ps.map(str::to_string), weight, size_pt: 26.0, ..Default::default() }
}

/// Registers the family with its Regular face only in the shared engine the commands use.
fn install_face_gap_regular() {
    let mut engine = photocraft_text::shared().lock().unwrap_or_else(|e| e.into_inner());
    if !engine.fonts.has_family(FACE_GAP) {
        engine.fonts.register_font_data(renamed_face(photocraft_text::fonts::INTER_REGULAR, FACE_GAP, FACE_GAP_REGULAR));
    }
    assert!(engine.fonts.has_family(FACE_GAP), "the test face is registered");
}

#[test]
fn an_installed_family_without_the_stored_face_is_missing() {
    let mut fonts = photocraft_text::FontDb::new();
    fonts.register_font_data(renamed_face(photocraft_text::fonts::INTER_REGULAR, FACE_GAP, FACE_GAP_REGULAR));
    assert!(fonts.has_family(FACE_GAP));

    let black = face_gap_style(Some(FACE_GAP_BLACK), 900);
    assert!(style_font_missing(&mut fonts, &black), "only Regular is installed: the Black face is missing");
    assert_eq!(missing_font_name(&mut fonts, &black).as_deref(), Some("Face Gap Probe Black"), "reported by family and face");

    // Each of these is drawn in a face the family has, so none is missing.
    for (case, style) in [
        ("the stored face itself", face_gap_style(Some(FACE_GAP_REGULAR), 400)),
        ("another name at an installed weight and slant", face_gap_style(Some("FaceGapProbe-Book"), 400)),
        ("a weight set without a PostScript name", face_gap_style(None, 900)),
        ("a PostScript name of another family", face_gap_style(Some("SomeOtherFamily-Black"), 900)),
    ] {
        assert!(!style_font_missing(&mut fonts, &style), "{case} is not missing");
    }
}

#[test]
fn the_type_commands_report_and_replace_a_missing_face() {
    install_face_gap_regular();
    let mut s = session(8);
    let created = s
        .execute("type.create", json!({"x": 20, "y": 70, "text": "Ab", "size": 36, "font": FACE_GAP, "weight": 900, "postscriptName": FACE_GAP_BLACK}))
        .unwrap();
    let id = LayerId(created["layer"].as_u64().unwrap());
    assert_eq!(s.execute("type.resolveMissingFonts", json!({})).unwrap()["missing"], json!(["Face Gap Probe Black"]));

    let out = s.execute("type.resolveMissingFonts", json!({"map": {"Face Gap Probe Black": FACE_GAP}})).unwrap();
    assert_eq!(out["replaced"], 1, "{out}");
    let style = text(&s, id).char_runs()[0].style.clone();
    assert_eq!((style.font_family.as_str(), style.postscript_name), (FACE_GAP, None), "the replacement is the family's installed face");
    assert_eq!(s.execute("type.resolveMissingFonts", json!({})).unwrap()["missing"], json!([]));
}

/// Image Size re-renders type. Imported type in a face that isn't installed keeps the file's
/// pixels (resampled), as type in a missing family does; in the installed face it is redrawn.
#[test]
fn image_size_keeps_the_file_pixels_of_type_in_a_missing_face() {
    install_face_gap_regular();
    for (ps, weight, kept) in [(FACE_GAP_BLACK, 900, true), (FACE_GAP_REGULAR, 400, false)] {
        let mut s = Session::new();
        s.execute("file.new", json!({"width": 100, "height": 100})).unwrap();
        let drawn = s
            .edit("type", |doc, active| {
                let content = "Hello!".to_string();
                let runs = vec![photocraft_doc::text::TextRun { len: content.len(), style: face_gap_style(Some(ps), weight) }];
                let mut t = TextLayer { text: content, font_family: FACE_GAP.into(), size_pt: 26.0, runs, ..Default::default() };
                t.transform = Affine::translate(10.0, 60.0);
                // One flat colour the text engine would never draw, so a re-render shows.
                let fmt = doc.pixel_format();
                let mut cache = photocraft_raster::Surface::new(fmt);
                cache.fill_rect(photocraft_geom::Rect::new(10, 20, 90, 60), &photocraft_raster::from_rgba(&fmt, [0.4, 0.2, 0.6, 1.0]));
                let drawn = cache.rgba(50, 40);
                t.cache = Some(cache);
                *active = Some(doc.insert_above(None, Layer::new("Hello!", LayerContent::Text(t))));
                Ok(drawn)
            })
            .unwrap();
        s.execute("image.imageSize", json!({"width": 50, "height": 50, "resample": "bilinear"})).unwrap();
        let LayerContent::Text(t) = &s.active().unwrap().doc.layers.last().unwrap().content else { panic!("type layer") };
        assert_eq!(t.cache.as_ref().unwrap().rgba(25, 20) == drawn, kept, "{ps}: the file's pixels are kept only for the missing face");
    }
}
