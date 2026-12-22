use super::*;

fn tagged(spec: &str) -> Document {
    let mut d = Document::with_background("t", photocraft_doc::Size::new(8, 8), ColorMode::Rgb, SampleType::U8, Color::rgba(0.2, 0.6, 0.9, 1.0));
    d.icc_profile = Some(Builtin::from_id(spec).unwrap().profile().to_bytes());
    d
}

fn desc(d: &Document) -> Option<String> {
    d.icc_profile.as_ref().map(|b| profile_from_bytes(b).unwrap().description.clone())
}

#[test]
fn color_settings_validate_and_report() {
    let mut s = Session::new();
    let r = s.execute("edit.colorSettings", json!({})).unwrap();
    assert_eq!(r["settings"]["workingRgb"], "srgb");
    assert!(s.execute("edit.colorSettings", json!({"workingRgb": "coated-cmyk"})).is_err());
    assert!(s.execute("edit.colorSettings", json!({"policyRgb": "sometimes"})).is_err());
    assert!(s.execute("edit.colorSettings", json!({"intent": "vivid"})).is_err());
    let r = s.execute("edit.colorSettings", json!({"workingRgb": "adobe-rgb-compat", "intent": "perceptual", "bpc": false})).unwrap();
    assert!(r["working"]["rgb"].as_str().unwrap().starts_with("Adobe RGB"));
    assert_eq!(s.color.settings.intent(), Intent::Perceptual);
    // Settings travel with the preferences file.
    let mut t = Session::new();
    t.load_prefs_json(&s.prefs_to_json()).unwrap();
    assert_eq!(t.color.settings, s.color.settings);
}

// The Blend Text Colors Using Gamma test is `tests/text_gamma.rs`: it changes the
// process-wide text gamma, which would race every unit test here that composites type.

#[test]
fn open_policies() {
    let mut s = Session::new();
    // Preserve (default): an Adobe RGB file keeps its profile and asks.
    let (_, r) = s.open_document(tagged("adobe-rgb-compat"), None);
    assert_eq!((r["action"].as_str(), r["mismatch"].as_bool(), r["ask"].as_bool()), (Some("kept"), Some(true), Some(true)));
    assert!(desc(&s.active().unwrap().doc).unwrap().starts_with("Adobe RGB"));
    // Matching profiles never ask.
    let (_, r) = s.open_document(tagged("srgb"), None);
    assert_eq!(r["mismatch"], false);
    // Nor does the same space in other bytes: sRGB as Photoshop embeds it (v2, 1024-entry
    // tables) is the working sRGB, even under Convert, and the file keeps its own profile.
    s.execute("edit.colorSettings", json!({"policyRgb": "convert"})).unwrap();
    let mut v2 = Builtin::Srgb.profile().clone();
    let trc = v2.trc.clone().unwrap();
    let table = |c: &photocraft_cms::Curve| photocraft_cms::Curve::Table((0..1024).map(|i| c.eval64(f64::from(i) / 1023.0) as f32).collect());
    v2.trc = Some([table(&trc[0]), table(&trc[1]), table(&trc[2])]);
    v2.version = (2, 0x10);
    let bytes = v2.with_encoded_bytes().to_bytes();
    assert_ne!(bytes, Builtin::Srgb.profile().to_bytes());
    let mut d = tagged("srgb");
    d.icc_profile = Some(bytes.clone());
    let (_, r) = s.open_document(d, None);
    assert_eq!((r["action"].as_str(), r["mismatch"].as_bool(), r.get("ask")), (Some("kept"), Some(false), None));
    assert_eq!(s.active().unwrap().doc.icc_profile.as_ref(), Some(&bytes));
    // A 32-bit document in Photoshop's linear sRGB (a v2 profile recording the D65 display
    // white) stays linear without asking, like one tagged with our own linear sRGB.
    let mut lin = Builtin::LinearSrgb.profile().clone();
    lin.version = (2, 0x10);
    lin.white_point = [0.95047, 1.0, 1.08905];
    let bytes = lin.with_encoded_bytes().to_bytes();
    assert_ne!(bytes, Builtin::LinearSrgb.profile().to_bytes());
    let mut d = Document::with_background("t", photocraft_doc::Size::new(8, 8), ColorMode::Rgb, SampleType::F32, Color::rgba(0.2, 0.6, 0.9, 1.0));
    d.icc_profile = Some(bytes.clone());
    let (_, r) = s.open_document(d, None);
    assert_eq!((r["action"].as_str(), r.get("ask")), (Some("kept"), None));
    assert_eq!(s.active().unwrap().doc.icc_profile.as_ref(), Some(&bytes));
    s.execute("edit.colorSettings", json!({"policyRgb": "preserve"})).unwrap();
    // Convert to working: pixels converted and the document tagged with sRGB.
    s.execute("edit.colorSettings", json!({"policyRgb": "convert"})).unwrap();
    let (_, r) = s.open_document(tagged("adobe-rgb-compat"), None);
    assert_eq!(r["action"], "converted");
    let d = &s.active().unwrap().doc;
    assert!(desc(d).unwrap().starts_with("sRGB"));
    assert!((d.layers[0].surface().unwrap().pixel(1, 1)[0] - 0.2).abs() > 0.01, "values changed by the conversion");
    // Off: the embedded profile is discarded.
    s.execute("edit.colorSettings", json!({"policyRgb": "off"})).unwrap();
    let (_, r) = s.open_document(tagged("display-p3"), None);
    assert_eq!(r["action"], "discarded");
    assert!(s.active().unwrap().doc.icc_profile.is_none());
    // Untagged files are assumed to be in a non-default working space and tagged with it.
    s.execute("edit.colorSettings", json!({"policyRgb": "preserve", "workingRgb": "display-p3"})).unwrap();
    let mut d = tagged("srgb");
    d.icc_profile = None;
    let (_, r) = s.open_document(d, None);
    assert_eq!(r["action"], "assigned");
    assert_eq!(desc(&s.active().unwrap().doc).as_deref(), Some("Display P3"));
}

#[test]
fn mode_conversion_uses_working_spaces() {
    let mut s = Session::new();
    s.execute("edit.colorSettings", json!({"workingRgb": "rec2020"})).unwrap();
    for depth in [8, 16, 32] {
        s.execute("file.new", json!({"width": 8, "height": 8, "mode": "gray", "depth": depth})).unwrap();
        s.execute("image.mode.rgb", json!({})).unwrap();
        let d = &s.active().unwrap().doc;
        assert_eq!(d.mode, ColorMode::Rgb);
        assert!(desc(d).unwrap().contains("2020"), "depth {depth}: {:?}", desc(d));
    }
    // "working" specs follow the settings too.
    let p = s.color.resolve("working-rgb", None, None).unwrap();
    assert!(p.description.contains("2020"));
}

#[test]
fn profile_info_and_gamut_warning_follow_working_spaces() {
    let mut press = Builtin::from_id("coated-cmyk").unwrap().profile().clone();
    press.description = "Press CMYK".into();
    let path = std::env::temp_dir().join(format!("pc-working-cmyk-{}.icc", std::process::id()));
    std::fs::write(&path, press.with_encoded_bytes().to_bytes().as_slice()).unwrap();
    let mut s = Session::new();
    s.execute("edit.colorSettings", json!({"workingRgb": "rec2020", "workingCmyk": path.to_str().unwrap()})).unwrap();
    s.open_document(tagged("srgb"), None);
    let info = s.execute("edit.profileInfo", json!({"profile": "working-rgb"}));
    let gamut = s.execute("view.gamutWarning", json!({"on": true, "profile": "working-cmyk"}));
    std::fs::remove_file(&path).unwrap();
    let info = info.unwrap();
    assert!(info["profile"]["description"].as_str().unwrap().contains("2020"), "{info}");
    assert_eq!(gamut.unwrap()["profile"], "Press CMYK");
}

#[test]
fn mismatch_resolution_command() {
    let mut s = Session::new();
    s.open_document(tagged("adobe-rgb-compat"), None);
    s.execute("color.profileMismatch", json!({"action": "convert"})).unwrap();
    assert!(desc(&s.active().unwrap().doc).unwrap().starts_with("sRGB"));
    s.undo();
    s.execute("color.profileMismatch", json!({"action": "discard"})).unwrap();
    assert!(s.active().unwrap().doc.icc_profile.is_none());
    assert!(s.execute("color.profileMismatch", json!({"action": "explode"})).is_err());
}

#[test]
fn mismatch_convert_names_the_working_space_of_the_document_mode() {
    let mut s = Session::new();
    for (mode, label) in [("rgb", "Convert to Working RGB"), ("cmyk", "Convert to Working CMYK"), ("gray", "Convert to Working Gray")] {
        s.execute("file.new", json!({"width": 4, "height": 4, "mode": mode})).unwrap();
        s.execute("color.profileMismatch", json!({"action": "convert"})).unwrap();
        assert_eq!(s.active().unwrap().history.undo_label(), Some(label), "{mode}");
    }
}

/// An untagged RGB document: one 4x4 block per entry of `values`, in columns.
fn untagged(values: &[[f32; 3]]) -> Document {
    let mut d = Document::new("t", photocraft_doc::Size::new(values.len() as u32 * 4, 4), ColorMode::Rgb, SampleType::U8);
    let mut surf = Surface::new(PixelFormat::new(ColorMode::Rgb, SampleType::U8, true));
    for (x, v) in (0..).step_by(4).zip(values) {
        surf.fill_rect(photocraft_geom::Rect::new(x, 0, x + 4, 4), &[v[0], v[1], v[2], 1.0]);
    }
    d.layers.push(Layer::new("pixels", LayerContent::Raster(surf)));
    d
}

#[test]
fn the_gamut_count_is_judged_in_the_space_the_canvas_marks_in() {
    let mut s = Session::new();
    // Colours that straddle the coated-CMYK gamut: read as sRGB some of them are inside it, read as
    // ProPhoto the same samples are far outside.
    let colours = [[0.95, 0.05, 0.05], [0.8, 0.3, 0.3], [0.6, 0.1, 0.1], [0.3, 0.85, 0.3], [0.1, 0.4, 0.9], [0.45, 0.45, 0.95]];
    s.open_document(untagged(&colours), None);
    s.execute("edit.colorSettings", json!({"workingRgb": "prophoto-compat"})).unwrap();
    s.execute("view.proofSetup", json!({"profile": "coated-cmyk", "intent": "perceptual"})).unwrap();
    let d = s.active().unwrap().doc.clone();
    let setup = s.color.proof(d.id).setup;
    // The canvas marks its out-of-gamut pixels through the display source.
    let canvas = s.color.canvas_display(&d).unwrap();
    let (mask, count) = gamut_mask_against(&d, &canvas.source, &setup, 4.0).unwrap();
    let (_, built_in) = gamut_mask(&d, &setup, 4.0).unwrap();
    assert_ne!(count, built_in, "the fixture must tell the two spaces apart");
    let warning = s.execute("view.gamutWarning", json!({"on": true, "threshold": 4.0})).unwrap();
    assert_eq!(warning["outOfGamut"].as_u64(), Some(count as u64), "Gamut Warning judged another space than the canvas");
    s.execute("select.colorRange", json!({"select": "outOfGamut"})).unwrap();
    let selection = s.active().unwrap().doc.selection.clone().expect("the selection was set");
    for (column, x) in (2..).step_by(4).take(colours.len()).enumerate() {
        let marked = mask[2 * d.size.width as usize + x] == 255;
        assert_eq!(selection.sample_channel(x as i32, 2, 0) > 0.5, marked, "Color Range marks column {column} unlike the warning");
    }
}

#[test]
fn converting_an_untagged_document_to_working_leaves_its_samples() {
    let mut s = Session::new();
    let v = [0.9, 0.2, 0.2];
    // Opened under the default settings, so nothing is assigned to it on the way in.
    s.open_document(untagged(&[v]), None);
    s.execute("edit.colorSettings", json!({"workingRgb": "prophoto-compat"})).unwrap();
    assert!(s.active().unwrap().doc.icc_profile.is_none());
    let r = s.execute("color.profileMismatch", json!({"action": "convertToWorking"})).unwrap();
    assert_eq!(r["action"], "converted");
    let d = &s.active().unwrap().doc;
    let px = d.layers[0].surface().unwrap().pixel(1, 1);
    assert!((0..3).all(|c| (px[c] - v[c]).abs() <= 2.0 / 255.0), "the answer moved the document's pixels: {px:?} vs {v:?}");
    assert_eq!(desc(d), Some(s.color.working(ColorMode::Rgb).description.clone()), "tagged with the working space");
}
