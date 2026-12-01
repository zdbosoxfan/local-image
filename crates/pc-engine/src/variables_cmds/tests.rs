use super::*;
use photocraft_doc::{Layer, TextLayer};
use photocraft_geom::Rect;

/// A document with a raster layer "photo", a togglable raster "badge" and a text layer "title".
fn session() -> (Session, LayerId, LayerId, LayerId) {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 64, "height": 48})).unwrap();
    let ids = s
        .edit("setup", |doc, _| {
            let fmt = doc.pixel_format();
            let mut photo = Layer::raster("photo", fmt);
            photo.surface_mut().unwrap().fill_rect(Rect::new(0, 0, 64, 48), &photocraft_raster::from_rgba(&fmt, [0.5, 0.5, 0.5, 1.0]));
            let mut badge = Layer::raster("badge", fmt);
            badge.surface_mut().unwrap().fill_rect(Rect::new(0, 0, 10, 10), &photocraft_raster::from_rgba(&fmt, [1.0, 0.0, 0.0, 1.0]));
            let title = Layer::new("title", LayerContent::Text(TextLayer { text: "Old".into(), ..Default::default() }));
            let (p, b, t) = (photo.id, badge.id, title.id);
            doc.layers.push(photo);
            doc.layers.push(badge);
            doc.layers.push(title);
            Ok((p, b, t))
        })
        .unwrap();
    (s, ids.0, ids.1, ids.2)
}

fn doc(s: &Session) -> &Document {
    &s.active().unwrap().doc
}

fn text_of(s: &Session, id: LayerId) -> String {
    match &doc(s).layer(id).unwrap().content {
        LayerContent::Text(t) => t.text.clone(),
        _ => panic!("not a text layer"),
    }
}

fn tmp(name: &str) -> String {
    let d = std::env::temp_dir().join(format!("pc-vars-{}-{name}", std::process::id()));
    let _ = std::fs::create_dir_all(&d);
    d.to_string_lossy().into_owned()
}

#[test]
fn define_apply_visibility_and_text() {
    let (mut s, _photo, badge, title) = session();
    s.execute(
        "image.variables.define",
        json!({"defs": [
            {"name": "showBadge", "layer": badge.0, "type": "visibility"},
            {"name": "headline", "layer": title.0, "type": "textReplacement"},
        ]}),
    )
    .unwrap();
    s.execute(
        "image.variables.dataSets",
        json!({"dataSets": [
            {"name": "A", "values": [
                {"variable": "showBadge", "kind": "visibility", "value": false},
                {"variable": "headline", "kind": "text", "value": "Hello"},
            ]},
        ]}),
    )
    .unwrap();
    assert!(doc(&s).layer(badge).unwrap().visible);
    assert_eq!(text_of(&s, title), "Old");

    // document.inspect surfaces the variables for agents.
    let insp = s.execute("document.inspect", json!({})).unwrap();
    assert_eq!(insp["variables"]["defs"].as_array().unwrap().len(), 2);
    assert_eq!(insp["variables"]["dataSets"][0], "A");

    let r = s.execute("image.applyDataSet", json!({"name": "A"})).unwrap();
    assert_eq!(r["applied"], "A");
    assert!(!doc(&s).layer(badge).unwrap().visible, "visibility applied");
    assert_eq!(text_of(&s, title), "Hello", "text applied");
    assert_eq!(doc(&s).variables.active, Some(0));

    // One history step, undoable back to the original.
    assert_eq!(s.active().unwrap().history.entries().last().map(|e| e.as_str()), Some("Apply Data Set \"A\""));
    assert!(s.undo());
    assert!(doc(&s).layer(badge).unwrap().visible);
    assert_eq!(text_of(&s, title), "Old");
}

#[test]
fn bad_params_are_errors() {
    let (mut s, _p, badge, _t) = session();
    assert!(s.execute("image.variables.define", json!({"defs": [{"name": "x", "layer": 999999, "type": "visibility"}]})).is_err());
    assert!(s.execute("image.variables.define", json!({"defs": [{"name": "x", "layer": badge.0, "type": "nope"}]})).is_err());
    assert!(s.execute("image.applyDataSet", json!({"name": "missing"})).is_err());
}

#[test]
fn csv_import_and_apply() {
    let (mut s, _p, badge, title) = session();
    s.execute(
        "image.variables.define",
        json!({"defs": [
            {"name": "showBadge", "layer": badge.0, "type": "visibility"},
            {"name": "headline", "layer": title.0, "type": "textReplacement"},
        ]}),
    )
    .unwrap();
    let dir = tmp("csv");
    let csv = format!("{dir}/sets.csv");
    std::fs::write(&csv, "DataSet,showBadge,headline\nrow-on,true,On Sale\nrow-off,false,Sold Out\n").unwrap();
    let r = s.execute("file.import.variableDataSets", json!({"path": csv})).unwrap();
    assert_eq!(r["imported"], 2);

    s.execute("image.applyDataSet", json!({"name": "row-off"})).unwrap();
    assert!(!doc(&s).layer(badge).unwrap().visible);
    assert_eq!(text_of(&s, title), "Sold Out");

    s.execute("image.applyDataSet", json!({"name": "row-on"})).unwrap();
    assert!(doc(&s).layer(badge).unwrap().visible);
    assert_eq!(text_of(&s, title), "On Sale");
}

#[test]
fn export_data_sets_as_files() {
    let (mut s, _p, badge, title) = session();
    s.execute(
        "image.variables.define",
        json!({"defs": [
            {"name": "showBadge", "layer": badge.0, "type": "visibility"},
            {"name": "headline", "layer": title.0, "type": "textReplacement"},
        ]}),
    )
    .unwrap();
    s.execute(
        "image.variables.dataSets",
        json!({"dataSets": [
            {"name": "one", "values": [{"variable": "headline", "kind": "text", "value": "1"}]},
            {"name": "two", "values": [{"variable": "showBadge", "kind": "visibility", "value": false}]},
        ]}),
    )
    .unwrap();
    let dir = tmp("out");
    let r = s.execute("file.export.dataSetsAsFiles", json!({"dir": dir, "format": "png"})).unwrap();
    assert_eq!(r["count"], 2);
    assert!(std::path::Path::new(&format!("{dir}/one.png")).exists());
    assert!(std::path::Path::new(&format!("{dir}/two.png")).exists());
    // Filename template with {index}.
    let d2 = tmp("tmpl");
    s.execute("file.export.dataSetsAsFiles", json!({"dir": d2, "format": "png", "naming": "row-{index}"})).unwrap();
    assert!(std::path::Path::new(&format!("{d2}/row-001.png")).exists());
    assert!(std::path::Path::new(&format!("{d2}/row-002.png")).exists());
    // Exporting doesn't mutate the live document.
    assert!(doc(&s).layer(badge).unwrap().visible);
    assert_eq!(text_of(&s, title), "Old");
}

#[test]
fn data_set_exports_keep_document_derived_names_inside_the_folder() {
    let root = tmp("document-derived-names");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let escaped = format!("{root}/esc");
    std::fs::create_dir_all(&escaped).unwrap();

    let (mut s, _photo, badge, _title) = session();
    s.execute("image.variables.define", json!({"defs": [{"name": "showBadge", "layer": badge.0, "type": "visibility"}]})).unwrap();
    s.execute(
        "image.variables.dataSets",
        json!({"dataSets": [
            {"name": "nul", "values": [{"variable": "showBadge", "kind": "visibility", "value": false}]},
            {"name": "b", "values": [{"variable": "showBadge", "kind": "visibility", "value": true}]},
        ]}),
    )
    .unwrap();

    let traversal_dir = format!("{root}/traversal");
    s.execute("image.duplicate", json!({"name": "../esc/aped.psd"})).unwrap();
    let traversal = s.execute("file.export.dataSetsAsFiles", json!({"dir": traversal_dir, "naming": "{document}_{index}"})).unwrap();
    let traversal_safe = traversal["files"] == json!([format!("{traversal_dir}/.._esc_aped_001.png"), format!("{traversal_dir}/.._esc_aped_002.png")])
        && !std::path::Path::new(&format!("{escaped}/aped_001.png")).exists()
        && !std::path::Path::new(&format!("{escaped}/aped_002.png")).exists();

    let backslash_dir = format!("{root}/backslash");
    s.execute("image.duplicate", json!({"name": "..\\esc\\aped.psd"})).unwrap();
    let backslash = s.execute("file.export.dataSetsAsFiles", json!({"dir": backslash_dir, "naming": "{document}_{index}"})).unwrap();
    let backslash_safe = backslash["files"] == json!([format!("{backslash_dir}/.._esc_aped_001.png"), format!("{backslash_dir}/.._esc_aped_002.png")]);

    let device_file_dir = format!("{root}/device-file");
    s.execute("image.duplicate", json!({"name": "Normal.psd"})).unwrap();
    let device_file = s.execute("file.export.dataSetsAsFiles", json!({"dir": device_file_dir, "dataSets": ["nul"]})).unwrap();
    let device_file_safe = device_file["files"] == json!([format!("{device_file_dir}/nul_.png")]);

    let dotdot_dir = format!("{root}/dotdot-folder");
    s.execute("image.duplicate", json!({"name": "..."})).unwrap();
    let dotdot = s.execute("file.export.dataSetsAsFiles", json!({"dir": dotdot_dir, "dataSets": ["b"], "naming": "{document}/{name}"})).unwrap();
    let dotdot_safe = dotdot["files"] == json!([format!("{dotdot_dir}/_/b.png")]) && !std::path::Path::new(&format!("{root}/b.png")).exists();

    let dot_dir = format!("{root}/dot-stem");
    s.execute("image.duplicate", json!({"name": "."})).unwrap();
    let dot = s.execute("file.export.dataSetsAsFiles", json!({"dir": dot_dir, "dataSets": ["b"], "naming": "{document}"})).unwrap();
    let dot_safe = dot["files"] == json!([format!("{dot_dir}/_.png")]);

    let device_folder_dir = format!("{root}/device-folder");
    s.execute("image.duplicate", json!({"name": "nul.psd"})).unwrap();
    let device_folder = s.execute("file.export.dataSetsAsFiles", json!({"dir": device_folder_dir, "dataSets": ["b"], "naming": "{document}/{name}"})).unwrap();
    let device_folder_safe = device_folder["files"] == json!([format!("{device_folder_dir}/nul_/b.png")]);

    assert!(
        traversal_safe && backslash_safe && device_file_safe && dotdot_safe && dot_safe && device_folder_safe,
        "traversal={traversal_safe}, backslash={backslash_safe}, device file={device_file_safe}, dotdot={dotdot_safe}, dot={dot_safe}, device folder={device_folder_safe}"
    );
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn pixel_replacement_changes_the_layer() {
    let (mut s, photo, _b, _t) = session();
    // Make a 8x8 solid-blue PNG to drop in.
    let dir = tmp("px");
    let png = format!("{dir}/blue.png");
    {
        let mut src = Session::new();
        src.execute("file.new", json!({"width": 8, "height": 8, "background": "#0000ff"})).unwrap();
        let bytes = photocraft_io::export(&src.active().unwrap().doc, "png", &photocraft_io::ExportOptions::default()).unwrap().bytes;
        std::fs::write(&png, bytes).unwrap();
    }
    s.execute(
        "image.variables.define",
        json!({"defs": [
            {"name": "img", "layer": photo.0, "type": "pixelReplacement", "method": "conform"},
        ]}),
    )
    .unwrap();
    s.execute(
        "image.variables.dataSets",
        json!({"dataSets": [
            {"name": "blue", "values": [{"variable": "img", "kind": "pixels", "value": png}]},
        ]}),
    )
    .unwrap();
    // Before: grey.
    let before = s.execute("document.pixel", json!({"x": 32, "y": 24})).unwrap();
    s.execute("image.applyDataSet", json!({"name": "blue"})).unwrap();
    let after = s.execute("document.pixel", json!({"x": 32, "y": 24})).unwrap();
    assert_ne!(before, after, "pixel layer content changed");
    // Blue dominates.
    let rgba = after["rgba"].as_array().cloned().unwrap_or_default();
    if rgba.len() == 4 {
        let b = rgba[2].as_f64().unwrap();
        let r = rgba[0].as_f64().unwrap();
        assert!(b > r, "replacement is blue-ish: {rgba:?}");
    }
}

/// Upstream 0a328189a: a Pixel Replacement path stored in the document is taken from the document's
/// folder, and a path on another computer is not opened.
#[test]
fn pixel_replacement_follows_only_paths_from_the_document_folder() {
    let (mut s, photo, _b, _t) = session();
    let dir = tmp("px-docpath");
    let image = Document::with_background(
        "blue",
        photocraft_geom::Size::new(8, 8),
        photocraft_color::ColorMode::Rgb,
        photocraft_color::SampleType::U8,
        photocraft_color::Color::rgba(0.0, 0.0, 1.0, 1.0),
    );
    std::fs::write(format!("{dir}/blue.png"), photocraft_io::export(&image, "png", &Default::default()).unwrap().bytes).unwrap();
    s.active_mut().unwrap().path = Some(format!("{dir}/doc.pcraft"));
    s.execute("image.variables.define", json!({"defs": [{"name": "img", "layer": photo.0, "type": "pixelReplacement", "method": "conform"}]})).unwrap();
    let set = |name: &str, path: &str| json!({"name": name, "values": [{"variable": "img", "kind": "pixels", "value": path}]});
    s.execute("image.variables.dataSets", json!({"dataSets": [set("remote", "//192.0.2.1/share/blue.png"), set("relative", "blue.png")]})).unwrap();
    let centre = |s: &mut Session| s.execute("document.pixel", json!({"x": 32, "y": 24})).unwrap();
    let before = centre(&mut s);
    let err = s.execute("image.applyDataSet", json!({"name": "remote"})).unwrap_err().to_string();
    assert!(err.contains("is not opened: the path is on another computer"), "{err}");
    assert_eq!(centre(&mut s), before);
    s.execute("image.applyDataSet", json!({"name": "relative"})).unwrap();
    assert_ne!(centre(&mut s), before, "the image next to the document replaces the pixels");
    std::fs::remove_dir_all(dir).unwrap();
}

/// Upstream 25def299d: an untrusted session's gate judges the image paths a data-set export reads.
#[test]
fn gated_data_set_export_judges_pixel_replacement_paths() {
    fn deny_paths(_: &str, p: &Value) -> Result<()> {
        if p.get("path").is_some() { Err(EngineError::Other("ambient filesystem paths are disabled".into())) } else { Ok(()) }
    }
    let (mut s, photo, _b, _t) = session();
    let dir = tmp("px-gate");
    let png = format!("{dir}/blue.png");
    let image = Document::with_background(
        "blue",
        photocraft_geom::Size::new(8, 8),
        photocraft_color::ColorMode::Rgb,
        photocraft_color::SampleType::U8,
        photocraft_color::Color::rgba(0.0, 0.0, 1.0, 1.0),
    );
    std::fs::write(&png, photocraft_io::export(&image, "png", &Default::default()).unwrap().bytes).unwrap();
    s.execute("image.variables.define", json!({"defs": [{"name": "img", "layer": photo.0, "type": "pixelReplacement"}]})).unwrap();
    s.execute("image.variables.dataSets", json!({"dataSets": [{"name": "blue", "values": [{"variable": "img", "kind": "pixels", "value": png}]}]})).unwrap();
    s.authorize = Some(deny_paths);
    let out = format!("{dir}/sets");
    let err = s.execute("file.export.dataSetsAsFiles", json!({"dir": out, "format": "png"})).unwrap_err().to_string();
    assert!(err.contains("ambient filesystem paths"), "{err}");
    assert_eq!(std::fs::read_dir(&out).map_or(0, Iterator::count), 0, "nothing of the refused batch is written");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn parse_csv_keeps_utf8_quotes_and_embedded_newlines() {
    let rec = parse_csv("é,😀,\"a\nb\",\"say \"\"hi\"\"\"", ',');
    assert_eq!(rec, vec![vec!["é", "😀", "a\nb", "say \"hi\""]]);
    let rtl = parse_csv("مرحبا,שלום,日本語\n", ',');
    assert_eq!(rtl, vec![vec!["مرحبا", "שלום", "日本語"]]);
}

#[test]
fn parse_csv_strips_bom_and_accepts_crlf() {
    let rec = parse_csv("\u{feff}DataSet,headline\r\nrow,\"x\r\ny\"\r\n\r\nlast,z", ',');
    assert_eq!(rec, vec![vec!["DataSet", "headline"], vec!["row", "x\r\ny"], vec!["last", "z"]]);
    assert_eq!(parse_csv("a;b\n", ';'), vec![vec!["a", "b"]]);
    assert_eq!(parse_csv("a,\n", ','), vec![vec!["a", ""]]);
}

#[test]
fn csv_import_preserves_non_ascii_and_quoted_newlines() {
    let (mut s, _p, _badge, title) = session();
    s.execute("image.variables.define", json!({"defs": [{"name": "headline", "layer": title.0, "type": "textReplacement"}]})).unwrap();
    let dir = tmp("csv-utf8");
    let csv = format!("{dir}/sets.csv");
    std::fs::write(&csv, "\u{feff}DataSet,headline\r\ncafé 😀,\"two\nlines\"\r\n").unwrap();
    s.execute("file.import.variableDataSets", json!({"path": csv})).unwrap();
    s.execute("image.applyDataSet", json!({"name": "café 😀"})).unwrap();
    assert_eq!(text_of(&s, title), "two\nlines");
}

/// A data-set PSD made for an untrusted session embeds no file a linked smart object names.
#[test]
fn gated_data_set_psds_embed_no_linked_file() {
    let (mut s, _photo, badge, _title) = session();
    let dir = tmp("linked");
    let image = Document::with_background(
        "blue",
        photocraft_geom::Size::new(8, 8),
        photocraft_color::ColorMode::Rgb,
        photocraft_color::SampleType::U8,
        photocraft_color::Color::rgba(0.0, 0.0, 1.0, 1.0),
    );
    let png = photocraft_io::export(&image, "png", &Default::default()).unwrap().bytes;
    let outside = format!("{dir}/outside.png");
    std::fs::write(&outside, &png).unwrap();
    s.edit("link", |doc, _| {
        let source = photocraft_doc::SmartSource::Linked { path: outside.clone() };
        let smart = photocraft_doc::SmartObject::new(source, photocraft_geom::Affine::IDENTITY, image.layers[0].surface().cloned());
        doc.layers.push(Layer::new("link", LayerContent::Smart(smart)));
        Ok(())
    })
    .unwrap();
    s.execute("image.variables.define", json!({"defs": [{"name": "showBadge", "layer": badge.0, "type": "visibility"}]})).unwrap();
    s.execute("image.variables.dataSets", json!({"dataSets": [{"name": "one", "values": [{"variable": "showBadge", "kind": "visibility", "value": false}]}]}))
        .unwrap();
    let has_png = |bytes: &[u8]| bytes.windows(png.len()).any(|w| w == png.as_slice());
    let export = |s: &mut Session| {
        s.execute("file.export.dataSetsAsFiles", json!({"dir": dir, "format": "psd"})).unwrap();
        std::fs::read(format!("{dir}/one.psd")).unwrap()
    };
    assert!(has_png(&export(&mut s)), "a trusted export embeds the linked file");
    s.authorize = Some(|_, _| Ok(()));
    assert!(!has_png(&export(&mut s)), "an untrusted export does not");
    std::fs::remove_dir_all(dir).unwrap();
}

/// Upstream b056a3ee: Import Data Sets is one History step; undo brings back the previous sets.
#[test]
fn data_set_import_is_one_undoable_history_step() {
    let (mut s, _p, _badge, title) = session();
    s.execute("image.variables.define", json!({"defs": [{"name": "headline", "layer": title.0, "type": "textReplacement"}]})).unwrap();
    let before = doc(&s).clone();
    let history = s.active().unwrap().history.past_len();
    let dir = tmp("csv_history");
    let csv = format!("{dir}/sets.csv");
    std::fs::write(&csv, "DataSet,headline\nNew,Imported\n").unwrap();
    s.execute("file.import.variableDataSets", json!({"path": csv})).unwrap();
    let state = s.active().unwrap();
    assert_eq!(state.history.past_len(), history + 1);
    assert_eq!(state.history.entries().last().map(String::as_str), Some("Import Data Sets"));
    assert_eq!(state.doc.variables.data_sets[0].name, "New");
    assert!(s.undo());
    assert_eq!(*doc(&s), before, "undo restores the document as it was");
    assert!(s.redo());
    assert_eq!(doc(&s).variables.data_sets[0].name, "New");
}

#[test]
fn applied_text_is_rendered_in_the_document_and_in_exports() {
    // Applying a text value cleared the type layer's render cache and nothing rebuilt it, so the
    // text vanished from the canvas and from every exported file (#990).
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 200, "height": 60, "background": "white"})).unwrap();
    let id = s.execute("type.create", json!({"x": 4, "y": 40, "text": "HELLO", "size": 32, "color": "#000000"})).unwrap()["layer"].clone();
    let dark = |d: &Document| photocraft_compose::render(d, d.bounds()).px.iter().filter(|p| p[0] < 0.5).count();
    assert!(dark(doc(&s)) > 0);
    s.execute("image.variables.define", json!({"defs": [{"name": "headline", "layer": id, "type": "textReplacement"}]})).unwrap();
    s.execute("image.variables.dataSets", json!({"dataSets": [{"name": "row1", "values": [{"variable": "headline", "kind": "text", "value": "BYE"}]}]}))
        .unwrap();
    let dir = tmp("text-export");
    let out = s.execute("file.export.dataSetsAsFiles", json!({"dir": dir, "format": "png"})).unwrap();
    let path = out["files"][0].as_str().unwrap();
    let exported = photocraft_io::import(path, &std::fs::read(path).unwrap()).unwrap().document;
    assert!(dark(&exported) > 0, "the exported row keeps its text");
    s.execute("image.applyDataSet", json!({"name": "row1"})).unwrap();
    assert!(dark(doc(&s)) > 0, "the applied text is drawn");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A text layer created bold-italic with tracking, underline, all caps and colour, bound to a
/// `headline` text variable with one data set per value.
fn styled_text_session(values: &[&str]) -> (Session, Value) {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 400, "height": 120, "background": "white"})).unwrap();
    let id = s
        .execute(
            "type.create",
            json!({"x": 10, "y": 60, "text": "Before", "font": "Inter", "weight": 700, "italic": true, "size": 40,
                   "color": "#C0392B", "tracking": 120, "underline": true, "caps": "all"}),
        )
        .unwrap()["layer"]
        .clone();
    s.execute("image.variables.define", json!({"defs": [{"name": "headline", "layer": id, "type": "textReplacement"}]})).unwrap();
    let sets: Vec<Value> =
        values.iter().enumerate().map(|(i, v)| json!({"name": format!("s{i}"), "values": [{"variable": "headline", "kind": "text", "value": v}]})).collect();
    s.execute("image.variables.dataSets", json!({ "dataSets": sets })).unwrap();
    (s, id)
}

fn text_layer(s: &Session, id: &Value) -> TextLayer {
    match &doc(s).layer(LayerId(id.as_u64().unwrap())).unwrap().content {
        LayerContent::Text(t) => t.clone(),
        _ => panic!("not a text layer"),
    }
}

#[test]
fn applied_text_keeps_the_character_style() {
    // Applying a text value cleared the style runs, so weight, italic, tracking, underline and
    // caps fell back to the defaults (#2742). The new text takes the first character's style.
    let (mut s, id) = styled_text_session(&["After"]);
    let before = text_layer(&s, &id);
    let style = before.char_runs()[0].style.clone();
    assert_eq!((style.weight, style.italic), (700, true), "precondition: {style:?}");
    let paragraphs = before.paragraph_runs()[0].style.clone();
    s.execute("image.applyDataSet", json!({"name": "s0"})).unwrap();
    let after = text_layer(&s, &id);
    assert_eq!(after.text, "After");
    let runs = after.char_runs();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].len, "After".len());
    assert_eq!(runs[0].style, style, "the whole character style is kept");
    assert_eq!(after.paragraph_runs()[0].style, paragraphs, "paragraph settings are kept");
    assert_eq!((after.font_family.as_str(), after.size_pt, after.color), (before.font_family.as_str(), before.size_pt, before.color));
    // type.info reports the same style as before.
    let info = s.execute("type.info", json!({"layer": id})).unwrap();
    assert_eq!(info["runs"][0]["style"]["weight"], 700);
    assert_eq!(info["runs"][0]["style"]["italic"], true);

    // Undo restores the original text and runs.
    s.execute("edit.undo", json!({})).unwrap();
    let undone = text_layer(&s, &id);
    assert_eq!(undone.text, "Before");
    assert_eq!(undone.runs, before.runs);
}

#[test]
fn applied_text_takes_the_first_runs_style_and_survives_empty_values() {
    let (mut s, id) = styled_text_session(&["One style", ""]);
    // Make the second half of the text regular, upright and blue: a two-run layer.
    s.execute("type.edit", json!({"layer": id, "runs": [{"start": 3, "end": 6, "weight": 400, "italic": false, "color": "#0000FF"}]})).unwrap();
    let before = text_layer(&s, &id);
    assert_eq!(before.char_runs().len(), 2, "precondition: two runs");
    let first = before.char_runs()[0].style.clone();
    s.execute("image.applyDataSet", json!({"name": "s0"})).unwrap();
    let after = text_layer(&s, &id);
    assert_eq!(after.text, "One style");
    let runs = after.char_runs();
    assert_eq!(runs.len(), 1, "the replacement is one run");
    assert_eq!(runs[0].style, first, "in the first run's style");

    // An empty value empties the layer without panicking and keeps the style for later text.
    s.execute("image.applyDataSet", json!({"name": "s1"})).unwrap();
    let empty = text_layer(&s, &id);
    assert_eq!(empty.text, "");
    assert_eq!(empty.char_runs()[0].style, first);
    s.execute("image.applyDataSet", json!({"name": "s0"})).unwrap();
    assert_eq!(text_layer(&s, &id).char_runs()[0].style, first);
}

#[test]
fn exported_data_sets_keep_the_character_style() {
    // file.export.dataSetsAsFiles applies each set to a copy of the document the same way.
    let (mut s, id) = styled_text_session(&["After"]);
    let style = text_layer(&s, &id).char_runs()[0].style.clone();
    let dir = tmp("styled-export");
    let out = s.execute("file.export.dataSetsAsFiles", json!({"dir": dir, "format": "psd"})).unwrap();
    let path = out["files"][0].as_str().unwrap();
    let exported = photocraft_io::import(path, &std::fs::read(path).unwrap()).unwrap().document;
    let t = exported
        .layers
        .iter()
        .find_map(|l| match &l.content {
            LayerContent::Text(t) => Some(t.clone()),
            _ => None,
        })
        .expect("the export keeps the type layer");
    assert_eq!(t.text, "After");
    let got = &t.char_runs()[0].style;
    assert_eq!((got.weight, got.italic, got.underline), (style.weight, style.italic, style.underline));
    let _ = std::fs::remove_dir_all(&dir);
}
