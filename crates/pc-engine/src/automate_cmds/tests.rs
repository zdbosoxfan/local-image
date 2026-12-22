use super::*;

fn tmp(name: &str) -> String {
    let d = std::env::temp_dir().join(format!("photocraft-automate-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d.to_string_lossy().into_owned()
}

/// Writes `n` small PNGs (w×h, grey level i·40) into `dir`.
fn images(dir: &str, n: usize, w: u32, h: u32) -> Vec<String> {
    (0..n)
        .map(|i| {
            let mut s = Session::new();
            let v = (i as f32 * 40.0 + 20.0) / 255.0;
            s.execute(
                "file.new",
                json!({"width": w, "height": h, "background": format!("#{:02x}{:02x}{:02x}", (v * 255.0) as u8, (v * 255.0) as u8, (v * 255.0) as u8)}),
            )
            .unwrap();
            let path = format!("{dir}/img{i}.png");
            crate::file_cmds::save_doc(&s.active().unwrap().doc, &path, None).unwrap();
            path
        })
        .collect()
}

#[test]
fn scripts_parse_json_and_lines() {
    let a = parse_script(r#"[["file.new", {"width": 10}], {"command": "layer.flattenImage"}, "edit.undo"]"#).unwrap();
    assert_eq!(a.len(), 3);
    assert_eq!(a[0].1["width"], 10);
    let b = parse_script("# make a doc\nfile.new {\"width\": 12, \"height\": 8}\n\nimage.imageRotation.90cw\n").unwrap();
    assert_eq!(b.len(), 2);
    assert_eq!(b[1].0, "image.imageRotation.90cw");
    let c = parse_script(r#"{"photocraftDroplet":1,"action":{"steps":[["file.new",{}]]}}"#).unwrap();
    assert_eq!(c.len(), 1);
    assert!(parse_script("file.new {bad json").is_err());
}

#[test]
fn browse_runs_a_script_file() {
    let dir = tmp("browse");
    let path = format!("{dir}/make.txt");
    std::fs::write(&path, "file.new {\"width\": 30, \"height\": 20}\nimage.imageRotation.90cw\n").unwrap();
    let mut s = Session::new();
    let r = s.execute("file.scripts.browse", json!({"path": path})).unwrap();
    assert_eq!(r["ok"], true);
    let d = &s.active().unwrap().doc;
    assert_eq!((d.size.width, d.size.height), (20, 30));
    assert!(s.execute("file.scripts.browse", json!({"script": "no.such.command"})).is_err());
    // A failing step stops the script and is reported.
    let r = s.execute("file.scripts.browse", json!({"steps": [["layer.delete", {"layer": 999_999}], ["image.imageRotation.90cw", {}]]})).unwrap();
    assert_eq!(r["results"].as_array().unwrap().len(), 1);
}

#[test]
fn script_events_fire_on_new_and_close() {
    let mut s = Session::new();
    let r = s
        .execute("file.scripts.scriptEventsManager", json!({"add": {"event": "newDocument", "steps": [["image.imageRotation.90cw", {}]], "name": "Rotate"}}))
        .unwrap();
    assert_eq!(r["enabled"], true);
    assert_eq!(r["bindings"].as_array().unwrap().len(), 1);
    assert!(s.execute("file.scripts.scriptEventsManager", json!({"add": {"event": "nope", "steps": []}})).is_err());
    assert!(s.execute("file.scripts.scriptEventsManager", json!({"add": {"event": "print", "steps": [["no.such", {}]]}})).is_err());
    s.execute("file.new", json!({"width": 40, "height": 10})).unwrap();
    let d = &s.active().unwrap().doc;
    assert_eq!((d.size.width, d.size.height), (10, 40), "the New Document action rotated it");
    assert_eq!(s.file_menu.event_log.len(), 1);
    // Events don't re-enter: the script's own commands fire nothing.
    s.execute("file.scripts.scriptEventsManager", json!({"add": {"event": "closeDocument", "steps": [["file.new", {"width": 5, "height": 5}]]}})).unwrap();
    s.execute("file.close", json!({})).unwrap();
    assert_eq!(s.documents().len(), 1, "closing ran the script, which made a new document");
    assert_eq!(s.documents()[0].doc.size.width, 5, "…without the New Document rotation");
    // Disabled: nothing fires.
    s.execute("file.scripts.scriptEventsManager", json!({"enabled": false})).unwrap();
    s.execute("file.new", json!({"width": 40, "height": 10})).unwrap();
    assert_eq!(s.active().unwrap().doc.size.width, 40);
    let r = s.execute("file.scripts.scriptEventsManager", json!({"removeAll": true})).unwrap();
    assert!(r["bindings"].as_array().unwrap().is_empty());
    assert_eq!(r["events"].as_array().unwrap().len(), EVENTS.len());
}

#[test]
fn droplets_are_written_and_run() {
    let dir = tmp("droplet");
    let inputs = images(&dir, 2, 40, 20);
    let mut s = Session::new();
    let path = format!("{dir}/Rotate");
    let r = s
        .execute(
            "file.automate.createDroplet",
            json!({"path": path, "steps": [["image.imageRotation.90cw", {}]], "format": "png", "output": format!("{dir}/out")}),
        )
        .unwrap();
    let dp = r["path"].as_str().unwrap().to_string();
    assert!(dp.ends_with("Rotate.pcdroplet"));
    let v: Value = serde_json::from_slice(&std::fs::read(&dp).unwrap()).unwrap();
    assert_eq!(v["photocraftDroplet"], 1);
    #[cfg(unix)]
    {
        let shim = r["shim"].as_str().unwrap();
        let text = std::fs::read_to_string(shim).unwrap();
        assert!(text.starts_with("#!/bin/sh") && text.contains("droplet"));
        use std::os::unix::fs::PermissionsExt;
        assert_ne!(std::fs::metadata(shim).unwrap().permissions().mode() & 0o111, 0, "executable");
    }
    let r = s.execute("file.automate.runDroplet", json!({"droplet": dp, "input": [dir.clone()]})).unwrap();
    assert_eq!(r["files"].as_array().unwrap().len(), inputs.len(), "{r}");
    let out = photocraft_codecs::decode(&std::fs::read(format!("{dir}/out/img0.png")).unwrap()).unwrap();
    assert_eq!(out.dimensions(), (20, 40));
    assert!(s.execute("file.automate.createDroplet", json!({"path": path, "steps": [["bogus", {}]]})).is_err());
}

#[test]
fn statistics_makes_a_stack_mode_smart_object() {
    let dir = tmp("stats");
    let files = images(&dir, 3, 16, 12);
    let mut s = Session::new();
    let r = s.execute("file.scripts.statistics", json!({"mode": "mean", "input": files})).unwrap();
    assert_eq!(r["images"], 3);
    let d = &s.active().unwrap().doc;
    assert_eq!(d.layers.len(), 1);
    let LayerContent::Smart(so) = &d.layers[0].content else { panic!("not a smart object") };
    assert_eq!(so.stack_mode, Some(photocraft_doc::StackMode::Mean));
    // Mean of 20, 60, 100 = 60.
    let px = photocraft_compose::flatten(d).px[0];
    assert!((px[0] * 255.0 - 60.0).abs() < 1.5, "{px:?}");
    assert!(s.execute("file.scripts.statistics", json!({"mode": "average", "input": dir})).is_err());
}

#[test]
fn contact_sheet_places_thumbnails_with_captions() {
    let dir = tmp("contact");
    images(&dir, 5, 60, 30);
    for depth in [8, 16] {
        let mut s = Session::new();
        let r = s
            .execute("file.automate.contactSheetII", json!({"input": dir, "units": "pixels", "width": 400, "height": 300, "resolution": 72, "columns": 2, "rows": 2, "depth": depth, "fontSize": 10, "rotateForBestFit": true}))
            .unwrap();
        assert_eq!(r["pages"], 2, "5 images on 2×2 sheets");
        assert_eq!(r["images"], 5);
        let first = r["documents"][0].as_u64().unwrap() as usize;
        let d = &s.documents()[first].doc;
        assert_eq!((d.size.width, d.size.height), (400, 300));
        let names: Vec<&str> = d.layers.iter().map(|l| l.name.as_str()).collect();
        assert!(names.contains(&"img0") && names.contains(&"img3"), "{names:?}");
        let texts = d.layers.iter().filter(|l| matches!(l.content, LayerContent::Text(_))).count();
        assert_eq!(texts, 4, "a caption per image");
        let thumb = d.layers.iter().find(|l| l.name == "img0" && matches!(l.content, LayerContent::Raster(_))).unwrap();
        let b = thumb.surface().unwrap().content_bounds();
        assert!(b.width() <= 200 && b.height() < 150, "fits its cell: {b:?}");
        // Flattened variant.
        let r = s
            .execute(
                "file.automate.contactSheetII",
                json!({"input": dir, "units": "pixels", "width": 200, "height": 200, "columns": 3, "rows": 2, "caption": false, "flatten": true}),
            )
            .unwrap();
        let d = &s.documents()[r["documents"][0].as_u64().unwrap() as usize].doc;
        assert_eq!(d.layers.len(), 1);
    }
}

#[test]
fn a_flattened_contact_sheet_ends_as_a_normal_layer() {
    let dir = tmp("contact-flat");
    images(&dir, 2, 60, 30);
    let mut s = Session::new();
    let p = json!({"input": dir, "units": "pixels", "width": 200, "height": 200, "columns": 2, "rows": 1, "caption": false, "flatten": true});
    let r = s.execute("file.automate.contactSheetII", p).unwrap();
    let st = &s.documents()[r["documents"][0].as_u64().unwrap() as usize];
    assert_eq!(st.doc.layers.len(), 1);
    let l = &st.doc.layers[0];
    assert_eq!(l.name, "Contact Sheet II");
    assert!(!l.locks.transparency && !l.locks.position, "a normal layer, not a Background");
    assert_eq!(st.active_layer, Some(l.id));
}

const COLOURS: [(&str, [u8; 3]); 5] = [("red", [255, 0, 0]), ("green", [0, 255, 0]), ("blue", [0, 0, 255]), ("black", [0, 0, 0]), ("grey", [128, 128, 128])];

/// One flat 24×24 sRGB PNG per entry of [`COLOURS`] in a fresh folder.
fn colour_files(name: &str) -> String {
    let dir = tmp(name);
    for (stem, [r, g, b]) in COLOURS {
        let mut s = Session::new();
        s.execute("file.new", json!({"width": 24, "height": 24, "background": format!("#{r:02x}{g:02x}{b:02x}")})).unwrap();
        crate::file_cmds::save_doc(&s.active().unwrap().doc, &format!("{dir}/{stem}.png"), None).unwrap();
    }
    dir
}

/// Runs Contact Sheet II on `dir` with Flatten All Layers off and returns each thumbnail layer's
/// centre pixel by name.
fn sheet_centres(s: &mut Session, dir: &str, mode: &str, depth: u32) -> Vec<(String, Vec<f32>)> {
    let p = json!({"input": dir, "units": "pixels", "width": 500, "height": 120, "resolution": 72, "columns": 5, "rows": 1, "caption": false, "mode": mode, "depth": depth, "flatten": false});
    s.execute("file.automate.contactSheetII", p).unwrap();
    let layers = &s.active().unwrap().doc.layers;
    layers
        .iter()
        .filter(|l| !crate::extra_cmds::is_background(l))
        .filter_map(|l| {
            let surf = l.surface()?;
            let b = surf.content_bounds();
            Some((l.name.clone(), surf.pixel((b.x0 + b.x1) / 2, (b.y0 + b.y1) / 2)))
        })
        .collect()
}

fn centre_of<'a>(centres: &'a [(String, Vec<f32>)], name: &str) -> &'a [f32] {
    &centres.iter().find(|(n, _)| n == name).unwrap_or_else(|| panic!("no {name} thumbnail in {centres:?}")).1
}

// Independent sRGB decoding and D50 PCS luminance from the public ICC sRGB specification:
// https://registry.color.org/rgb-registry/files/sRGB.pdf (2015, equations defining the ICC PCS).
// The selected Gray Gamma 2.2 destination encodes that luminance with exponent 1/2.2.
fn srgb_gray_gamma22(rgb: [u8; 3]) -> f32 {
    let linear = rgb.map(|v| {
        let v = f64::from(v) / 255.0;
        if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    });
    let y = linear[0] * 0.222438466210245 + linear[1] * 0.716942745571917 + linear[2] * 0.060618777416563;
    y.powf(1.0 / 2.2) as f32
}

#[test]
fn a_grayscale_16_bit_contact_sheet_follows_the_public_srgb_d50_gamma_model() {
    let dir = colour_files("gray-gamma-model");
    let mut s = Session::new();
    s.execute("edit.colorSettings", json!({"workingGray": "gray-gamma-2.2"})).unwrap();
    let centres = sheet_centres(&mut s, &dir, "gray", 16);
    for (name, rgb) in COLOURS {
        let got = centre_of(&centres, name)[0];
        let expected = srgb_gray_gamma22(rgb);
        assert!((got - expected).abs() <= 0.01, "{name}: sheet {got}, ICC D50 gamma model {expected}");
    }
}

/// A 16-bit sheet holds what `image.mode.bits16` and then Image › Mode make of each file.
#[test]
fn a_gray_cmyk_or_lab_contact_sheet_matches_image_mode() {
    let dir = colour_files("image-mode");
    for (mode, command) in [("gray", "image.mode.grayscale"), ("cmyk", "image.mode.cmyk"), ("lab", "image.mode.lab")] {
        let mut s = Session::new();
        let centres = sheet_centres(&mut s, &dir, mode, 16);
        for (name, _) in COLOURS {
            let path = format!("{dir}/{name}.png");
            let mut t = Session::new();
            t.add_document(import(&file_name(&path), &read_file(&path).unwrap()).unwrap(), None);
            t.execute("image.mode.bits16", json!({})).unwrap();
            t.execute(command, json!({})).unwrap();
            let want = t.active().unwrap().doc.layers[0].surface().unwrap().pixel(12, 12);
            let got = centre_of(&centres, name);
            let n = got.len() - 1;
            assert!(got[..n].iter().zip(&want[..n]).all(|(g, w)| (g - w).abs() <= 0.005), "{mode} {name}: sheet {got:?}, {command} {want:?}");
            assert_eq!(got[n], 1.0, "{mode} {name}: opaque");
        }
    }
}

#[test]
fn an_rgb_contact_sheet_keeps_the_file_colours() {
    let dir = colour_files("rgb-same");
    let mut s = Session::new();
    let centres = sheet_centres(&mut s, &dir, "rgb", 8);
    for (name, rgb) in COLOURS {
        let [r, g, b] = rgb.map(|v| f32::from(v) / 255.0);
        assert_eq!(centre_of(&centres, name), [r, g, b, 1.0], "{name}");
    }
}

#[test]
fn an_rgb_contact_sheet_keeps_srgb_file_colours_whatever_the_working_rgb() {
    // The untagged sheet is shown in Working RGB, so the sRGB files are converted into it; read back
    // as Working RGB, each thumbnail is the file's colour.
    let dir = colour_files("rgb-working-srgb");
    let mut s = Session::new();
    s.execute("edit.colorSettings", json!({"workingRgb": "adobe-rgb-compat"})).unwrap();
    let centres = sheet_centres(&mut s, &dir, "rgb", 8);
    let opts = photocraft_cms::TransformOptions { intent: s.color.settings.intent(), bpc: s.color.settings.bpc, ..Default::default() };
    let back = photocraft_cms::cached(&s.color.working(photocraft_color::ColorMode::Rgb), photocraft_cms::Builtin::Srgb.profile(), opts).unwrap();
    for (name, rgb) in COLOURS {
        let got = centre_of(&centres, name);
        let mut out = [0.0f32; 3];
        back.eval(&[got[0], got[1], got[2]], &mut out).unwrap();
        assert!(out.iter().zip(rgb).all(|(g, w)| (g - f32::from(w) / 255.0).abs() <= 0.02), "{name}: sheet {got:?} reads as sRGB {out:?}");
    }
}

#[test]
fn an_untagged_rgb_file_keeps_its_numbers_on_a_contact_sheet_shown_in_the_working_rgb() {
    // The untagged sheet is shown in Working RGB and so is an untagged file, so the file's numbers carry over;
    // converting the file into the built-in sRGB instead would shift them.
    let dir = tmp("rgb-working");
    let path = format!("{dir}/rust.ppm");
    std::fs::write(&path, [b"P6 24 24 255\n".as_slice(), &[200u8, 30, 30].repeat(24 * 24)].concat()).unwrap();
    let file = import(&file_name(&path), &read_file(&path).unwrap()).unwrap();
    assert!(file.icc_profile.is_none(), "the test file must be untagged");
    let want = file.layers[0].surface().unwrap().pixel(12, 12);
    let mut s = Session::new();
    s.execute("edit.colorSettings", json!({"workingRgb": "adobe-rgb-compat"})).unwrap();
    let centres = sheet_centres(&mut s, &dir, "rgb", 8);
    let got = centre_of(&centres, "rust");
    assert!(got.iter().zip(&want).all(|(g, w)| (g - w).abs() <= 0.5 / 255.0), "sheet {got:?}, file {want:?}");
}

#[test]
fn an_untagged_grey_file_is_taken_in_the_working_grey_on_a_contact_sheet() {
    // As File › Open assigns Working Gray to an untagged file, a sheet in that profile copies it.
    let dir = tmp("gray-untagged");
    // A binary PGM: grey 102 with no room for a profile.
    let path = format!("{dir}/grey.pgm");
    std::fs::write(&path, [b"P5 24 24 255\n".as_slice(), &[102u8; 24 * 24]].concat()).unwrap();
    let file = import(&file_name(&path), &read_file(&path).unwrap()).unwrap();
    assert!(file.icc_profile.is_none(), "the test file must be untagged");
    let want = file.layers[0].surface().unwrap().pixel(12, 12)[0];
    let mut s = Session::new();
    s.execute("edit.colorSettings", json!({"workingGray": "gray-gamma-2.2"})).unwrap();
    let centres = sheet_centres(&mut s, &dir, "gray", 16);
    let got = centre_of(&centres, "grey")[0];
    assert!((got - want).abs() <= 0.5 / 255.0, "sheet {got}, file {want}");
}

#[test]
fn a_contact_sheet_with_color_management_off_takes_an_adobe_rgb_file_as_file_open_does() {
    // Off discards an embedded profile other than the working one, so File › Open shows the file's own numbers.
    let dir = tmp("rgb-off");
    let path = format!("{dir}/red.png");
    let mut t = Session::new();
    t.execute("file.new", json!({"width": 24, "height": 24, "background": "#c81e1e"})).unwrap();
    t.execute("edit.assignProfile", json!({"profile": "adobe-rgb-compat"})).unwrap();
    crate::file_cmds::save_doc(&t.active().unwrap().doc, &path, None).unwrap();
    let file = import(&file_name(&path), &read_file(&path).unwrap()).unwrap();
    assert!(file.icc_profile.is_some(), "the test file must carry its Adobe RGB profile");
    let mut s = Session::new();
    s.execute("edit.colorSettings", json!({"policyRgb": "off"})).unwrap();
    s.open_document(file, None);
    let want = s.active().unwrap().doc.layers[0].surface().unwrap().pixel(12, 12);
    let centres = sheet_centres(&mut s, &dir, "rgb", 8);
    let got = centre_of(&centres, "red");
    assert!(got.iter().zip(&want).all(|(g, w)| (g - w).abs() <= 0.5 / 255.0), "sheet {got:?}, File › Open {want:?}");
}

#[test]
fn a_cmyk_contact_sheet_is_filled_in_the_profile_it_is_read_in_whatever_the_working_cmyk() {
    // The untagged CMYK sheet is read in the built-in CMYK, so the thumbnails are converted into that, not Working CMYK.
    let dir = colour_files("cmyk-working");
    let mut s = Session::new();
    let default = sheet_centres(&mut s, &dir, "cmyk", 16);
    let mut t = Session::new();
    t.execute("edit.colorSettings", json!({"workingCmyk": "coated-fogra39"})).unwrap();
    let other = sheet_centres(&mut t, &dir, "cmyk", 16);
    for (name, _) in COLOURS {
        let (a, b) = (centre_of(&default, name), centre_of(&other, name));
        assert!(a.iter().zip(b).all(|(x, y)| (x - y).abs() <= 0.005), "{name}: default {a:?}, other Working CMYK {b:?}");
    }
}

/// A droplet keeps the action's recorded saves, which mark the result as in Batch, so one made from
/// an action ending in Save As and Close writes its files instead of failing on every one.
#[test]
fn droplets_keep_the_recorded_save_that_marks_the_result() {
    let dir = tmp("droplet-save-close");
    let inputs = images(&dir, 1, 4, 2);
    let mut s = Session::new();
    let steps = json!([["image.adjustments.invert", {}], ["file.saveAs", {}], ["file.close", {}]]);
    let p = json!({"path": format!("{dir}/Invert"), "steps": steps, "format": "png", "output": format!("{dir}/out"), "shim": false});
    let dp = s.execute("file.automate.createDroplet", p).unwrap()["path"].as_str().unwrap().to_string();
    let r = s.execute("file.automate.runDroplet", json!({"droplet": dp, "input": [dir.clone()]})).unwrap();
    assert_eq!(r["errors"], json!([]), "{r}");
    assert_eq!(r["files"].as_array().unwrap().len(), inputs.len(), "{r}");
    let out = photocraft_io::import("img0.png", &std::fs::read(format!("{dir}/out/img0.png")).unwrap()).unwrap().document;
    let px = photocraft_compose::render(&out, photocraft_geom::Rect::new(1, 1, 2, 2)).px[0];
    assert!((px[0] - 235.0 / 255.0).abs() < 1e-3, "img0's gray 20 inverted: {px:?}");
}

fn script_calling(dir: &str, name: &str, callees: &[String]) -> String {
    let path = format!("{dir}/{name}.txt");
    let body: String = callees.iter().map(|c| format!("file.scripts.browse {}\n", json!({"path": c}))).collect();
    std::fs::write(&path, body).unwrap();
    path
}

#[test]
fn scripts_calling_scripts_share_one_step_budget() {
    let dir = tmp("fanout");
    let mut below = script_calling(&dir, "leaf", &[]);
    std::fs::write(&below, "actions.list {}\n").unwrap();
    for level in 0..8 {
        below = script_calling(&dir, &format!("level{level}"), &vec![below; 6]);
    }
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 8, "height": 8})).unwrap();
    let r = s.execute("file.scripts.browse", json!({"path": below})).unwrap();
    assert_eq!(r["ok"], false, "{r}");
    assert!(r.to_string().contains("steps in all"), "{r}");
    let next = s.execute("file.scripts.browse", json!({"script": "actions.list {}"})).unwrap();
    assert_eq!(next["ok"], true);
}

#[test]
fn scripts_nested_deeper_than_the_limit_fail() {
    let dir = tmp("deep");
    let mut below = script_calling(&dir, "leaf", &[]);
    for level in 0..20 {
        below = script_calling(&dir, &format!("level{level}"), &[below]);
    }
    let mut s = Session::new();
    let r = s.execute("file.scripts.browse", json!({"path": below})).unwrap();
    assert_eq!(r["ok"], false, "{r}");
    assert!(r.to_string().contains("nested more than"), "{r}");
    assert_eq!(s.actions.script_depth, 0);
}

#[test]
fn nested_script_failure_stops_the_caller_before_later_edits() {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 8, "height": 8})).unwrap();
    let r = s
        .execute(
            "file.scripts.browse",
            json!({"steps": [
                ["file.scripts.browse", {"steps": [["layer.select", {"layer": "missing"}]]}],
                ["layer.new.layer", {}]
            ]}),
        )
        .unwrap();
    assert_eq!(r["ok"], false);
    assert_eq!(r["results"].as_array().unwrap().len(), 1);
    assert_eq!(s.active().unwrap().doc.layers.len(), 1);
}

#[test]
fn recursive_batches_carry_the_depth_and_report_failure() {
    let dir = tmp("recursive-batch");
    let inputs = images(&dir, 1, 4, 2);
    let script = format!("{dir}/again.txt");
    let batch = json!({"input": inputs, "output": format!("{dir}/out"), "format": "png", "steps": [["file.scripts.browse", {"path": script}]]});
    std::fs::write(&script, format!("file.automate.batch {batch}\n")).unwrap();
    let mut s = Session::new();
    let r = s.execute("file.automate.batch", batch).unwrap();
    assert_eq!(r["files"], json!([]));
    assert!(r["errors"][0]["error"].as_str().unwrap().contains("nested more than"), "{r}");
    assert_eq!(s.actions.script_depth, 0);
    assert!(!std::path::Path::new(&format!("{dir}/out/img0.png")).exists());
}

#[test]
fn batch_steps_share_the_script_budget_across_inputs() {
    let dir = tmp("carried-budget");
    let inputs = images(&dir, 2, 4, 2);
    let mut s = Session::new();
    s.actions.script_depth = 1;
    s.actions.script_steps = MAX_SCRIPT_STEPS - 6;
    let r = s
        .execute(
            "file.automate.batch",
            json!({
                "input": inputs, "output": format!("{dir}/out"), "format": "png",
                "steps": [["file.scripts.browse", {"steps": [["actions.list", {}], ["actions.list", {}]]}]]
            }),
        )
        .unwrap();
    assert_eq!(r["files"].as_array().unwrap().len(), 1, "the first nested script spends the remaining budget: {r}");
    assert_eq!(r["errors"].as_array().unwrap().len(), 1);
    assert_eq!(s.actions.script_steps, MAX_SCRIPT_STEPS);
    assert_eq!(s.actions.script_depth, 1);
}

#[test]
fn played_actions_share_their_calling_scripts_step_budget() {
    let mut s = Session::new();
    s.actions.script_depth = 1;
    s.actions.script_steps = MAX_SCRIPT_STEPS - 3;
    s.actions
        .list
        .push(crate::actions_cmds::Action { name: "queries".into(), steps: vec![("actions.list".into(), json!({})), ("actions.list".into(), json!({}))] });
    let r = s.execute("file.scripts.browse", json!({"steps": [["actions.play", {"action": "queries"}], ["actions.play", {"action": "queries"}]]})).unwrap();
    assert_eq!(r["ok"], false, "{r}");
    assert_eq!(r["results"][0]["result"]["ran"], 2);
    assert!(r["results"][1]["error"].as_str().unwrap().contains("steps in all"), "{r}");
    assert_eq!(s.actions.script_steps, MAX_SCRIPT_STEPS);
    assert_eq!(s.actions.script_depth, 1);
    assert_eq!(s.actions.playing, 0);
}

#[test]
fn batch_reserves_its_input_work_before_reading_files() {
    let mut s = Session::new();
    s.actions.script_depth = 1;
    s.actions.script_steps = MAX_SCRIPT_STEPS - 1;
    let error = s
        .execute("file.automate.batch", json!({"input": ["missing-first.png", "missing-second.png"], "output": "unused", "steps": []}))
        .unwrap_err()
        .to_string();
    assert!(error.contains("step limit"), "the budget fails before either path is opened: {error}");
    assert_eq!(s.actions.script_steps, MAX_SCRIPT_STEPS - 1);
    assert_eq!(s.actions.script_depth, 1);
}

/// Upstream d38ffb3e (#13717): a dropped file that is not an image is skipped, while one with an
/// image name that does not decode still reports its error.
#[test]
fn a_droplet_skips_a_dropped_non_image() {
    let dir = tmp("droplet_skip");
    let png = images(&dir, 1, 4, 3).remove(0);
    let (txt, broken) = (format!("{dir}/notes.txt"), format!("{dir}/broken.png"));
    std::fs::write(&txt, "just some notes").unwrap();
    std::fs::write(&broken, "not a png").unwrap();
    let mut s = Session::new();
    let r = s
        .execute(
            "file.automate.createDroplet",
            json!({"path": format!("{dir}/Rotate"), "steps": [["image.imageRotation.90cw", {}]], "format": "png", "output": format!("{dir}/out")}),
        )
        .unwrap();
    let dp = r["path"].as_str().unwrap().to_string();
    let r = s.execute("file.automate.runDroplet", json!({"droplet": dp, "input": [txt, png]})).unwrap();
    assert_eq!(r["errors"], json!([]), "{r}");
    assert_eq!(r["files"].as_array().unwrap().len(), 1, "{r}");
    let r = s.execute("file.automate.runDroplet", json!({"droplet": dp, "input": [broken]})).unwrap();
    assert_eq!(r["errors"].as_array().unwrap().len(), 1, "{r}");
    assert!(r["errors"][0]["file"].as_str().unwrap().ends_with("broken.png"), "{r}");
}
