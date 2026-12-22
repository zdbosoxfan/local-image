//! Sampling commands: Point Color, the targeted adjustment tool, red eye.

use serde_json::json;

use crate::Session;

fn demo() -> Session {
    Session::with_demo()
}

fn active_dev(s: &Session) -> lightcraft_develop::DevelopSettings {
    (*s.develop_of(s.active().unwrap()).unwrap()).clone()
}

/// Spread of the channels (a saturation proxy) at normalized `(x, y)`.
fn chroma_at(img: &li_raster::Rgba8, x: f64, y: f64) -> i32 {
    let p = img.data[(img.height as f64 * y) as usize * img.width + (img.width as f64 * x) as usize];
    p[0].max(p[1]).max(p[2]) as i32 - p[0].min(p[1]).min(p[2]) as i32
}

#[test]
fn point_color_pick_and_adjust() {
    let mut s = demo();
    let id = s.active().unwrap();
    let before = s.render_now(id, 384, 384).unwrap().image;
    let r = s.execute("pointColor.pick", &json!({"x": 0.5, "y": 0.08})).unwrap();
    assert_eq!(r["index"], 0);
    let d = active_dev(&s);
    assert_eq!(d.point_colors.len(), 1);
    assert!(d.point_colors[0].chroma > 0.01, "the sky has colour: {r}");
    // the sample's sliders are develop controls (and listed as such)
    s.execute("develop.set", &json!({"control": "pointColor.0.satShift", "value": -100})).unwrap();
    assert_eq!(active_dev(&s).point_colors[0].sat_shift, -100.0);
    let ctl = s.execute("develop.controls", &json!({"section": "pointColor"})).unwrap();
    assert!(ctl.as_array().unwrap().iter().any(|c| c["id"] == "pointColor.0.satShift" && c["value"] == -100.0), "{ctl}");
    // the picked colour is desaturated in the render
    let after = s.render_now(id, 384, 384).unwrap().image;
    assert!(
        chroma_at(&after, 0.5, 0.08) + 8 < chroma_at(&before, 0.5, 0.08),
        "{} vs {}",
        chroma_at(&after, 0.5, 0.08),
        chroma_at(&before, 0.5, 0.08)
    );
    // at most 8 samples; delete
    for _ in 0..7 {
        s.execute("pointColor.pick", &json!({"x": 0.3, "y": 0.5})).unwrap();
    }
    assert!(s.execute("pointColor.pick", &json!({"x": 0.3, "y": 0.5})).is_err());
    s.execute("pointColor.delete", &json!({"index": 3})).unwrap();
    assert_eq!(active_dev(&s).point_colors.len(), 7);
    // survives the settings JSON (what the catalog and XMP sidecars store)
    let d = active_dev(&s);
    assert_eq!(lightcraft_develop::DevelopSettings::from_json(&d.to_json()).unwrap(), d);
}

#[test]
fn red_eye_commands_and_controls() {
    let mut s = demo();
    let r = s.execute("redeye.add", &json!({"center": [0.3, 0.4], "rx": 0.03, "ry": 0.02})).unwrap();
    assert_eq!(r["index"], 0);
    s.execute("redeye.add", &json!({"center": [0.6, 0.4], "rx": 0.03, "ry": 0.02, "darken": 80})).unwrap();
    let d = active_dev(&s);
    assert_eq!(d.red_eye.len(), 2);
    assert_eq!((d.red_eye[0].pupil_size, d.red_eye[0].darken, d.red_eye[1].darken), (50.0, 50.0, 80.0));
    // per-eye sliders are develop controls
    s.execute("develop.set", &json!({"values": {"redEye.1.pupilSize": 70, "redEye.0.darken": 140}})).unwrap();
    let d = active_dev(&s);
    assert_eq!((d.red_eye[1].pupil_size, d.red_eye[0].darken), (70.0, 100.0));
    let ctl = s.execute("develop.controls", &json!({"section": "redEye"})).unwrap();
    assert_eq!(ctl.as_array().unwrap().len(), 4, "{ctl}");
    // the render runs with eyes (detection falls back gracefully on a photo without red pupils)
    let id = s.active().unwrap();
    assert!(s.render_now(id, 200, 200).is_ok());
    s.execute("redeye.delete", &json!({"index": 0})).unwrap();
    assert_eq!(active_dev(&s).red_eye.len(), 1);
    assert!(s.execute("redeye.delete", &json!({"index": 5})).is_err());
    assert!(s.execute("redeye.add", &json!({"rx": 0.03})).is_err());
    // at most MAX_RED_EYES: every pixel goes through every eye
    while active_dev(&s).red_eye.len() < lightcraft_develop::MAX_RED_EYES {
        s.execute("redeye.add", &json!({"center": [0.5, 0.5], "rx": 0.01, "ry": 0.01})).unwrap();
    }
    assert!(s.execute("redeye.add", &json!({"center": [0.5, 0.5], "rx": 0.01, "ry": 0.01})).is_err());
    assert_eq!(active_dev(&s).red_eye.len(), lightcraft_develop::MAX_RED_EYES);
    let d = active_dev(&s);
    assert_eq!(lightcraft_develop::DevelopSettings::from_json(&d.to_json()).unwrap(), d);
}

#[test]
fn pet_eye_catchlight_command() {
    let mut s = demo();
    s.execute("redeye.add", &json!({"center": [0.3, 0.4], "rx": 0.03, "ry": 0.03})).unwrap();
    s.execute("redeye.add", &json!({"center": [0.6, 0.4], "rx": 0.03, "ry": 0.03, "pet": true})).unwrap();
    assert!(s.execute("redeye.catchlight", &json!({"index": 0})).is_err(), "red eyes have no catchlight");
    s.execute("redeye.catchlight", &json!({"index": 1})).unwrap();
    assert_eq!(active_dev(&s).red_eye[1].catchlight, Some(lightcraft_geom::Point::new(-0.35, -0.35)));
    s.execute("redeye.catchlight", &json!({"index": 1, "offset": [0.2, -3.0]})).unwrap();
    assert_eq!(active_dev(&s).red_eye[1].catchlight, Some(lightcraft_geom::Point::new(0.2, -1.0)));
    s.execute("redeye.catchlight", &json!({"index": 1, "on": false})).unwrap();
    assert_eq!(active_dev(&s).red_eye[1].catchlight, None);
}

#[test]
fn targeted_adjustment_on_curve_and_mixer() {
    let mut s = demo();
    // the bright sky lies in the upper regions of the parametric curve
    let r = s.execute("develop.targeted", &json!({"target": "curve", "x": 0.5, "y": 0.35, "delta": 20})).unwrap();
    let (k, v) = r.as_object().unwrap().iter().next().map(|(k, v)| (k.clone(), v.clone())).unwrap();
    assert!(k == "curve.lights" || k == "curve.highlights", "{r}");
    assert_eq!(v, 20.0);
    assert_eq!(lightcraft_develop::controls::get(&active_dev(&s), &k), Some(20.0));
    // the dark trees in the lower ones
    let r = s.execute("develop.targeted", &json!({"target": "curve", "x": 0.4, "y": 0.62, "delta": -10})).unwrap();
    assert!(r.get("curve.shadows").is_some() || r.get("curve.darks").is_some(), "{r}");
    // point curve: a point appears at the sampled input, raised by delta levels
    s.execute("develop.targeted", &json!({"target": "curve", "channel": "master", "x": 0.5, "y": 0.35, "delta": 12.75})).unwrap();
    let m = active_dev(&s).curve.master;
    assert_eq!(m.len(), 3);
    assert!((m[1].y - m[1].x - 0.05).abs() < 1e-6, "{m:?}");
    // a second step moves the same point
    s.execute("develop.targeted", &json!({"target": "curve", "channel": "master", "x": 0.5, "y": 0.35, "delta": 12.75})).unwrap();
    assert_eq!(active_dev(&s).curve.master.len(), 3);
    // colour mixer: the purple sky's bands lose saturation, the dominant one by the full delta
    let r = s.execute("develop.targeted", &json!({"target": "sat", "x": 0.5, "y": 0.1, "delta": -30})).unwrap();
    let o = r.as_object().unwrap();
    assert!(!o.is_empty() && o.keys().all(|k| k.starts_with("mixer.") && k.ends_with(".sat")), "{r}");
    assert!(o.values().any(|v| v.as_f64() == Some(-30.0)), "{r}");
    assert!(o.values().all(|v| v.as_f64().unwrap() < 0.0));
    assert!(s.execute("develop.targeted", &json!({"target": "nope", "x": 0.5, "y": 0.5, "delta": 1})).is_err());
}

#[test]
fn targeted_adjustment_on_every_bw_look_moves_the_bw_mix() {
    for look in ["lc.mono", "lc.bw.sepia", "lc.filmsim.classic-bw", "lc.filmsim.high-speed-bw"] {
        let mut s = demo();
        s.execute("develop.profile", &json!({"id": look})).unwrap();
        let r = s.execute("develop.targeted", &json!({"target": "lum", "x": 0.5, "y": 0.1, "delta": 20})).unwrap();
        let o = r.as_object().unwrap();
        assert!(!o.is_empty() && o.keys().all(|k| k.starts_with("bw.")), "{look}: {r}");
    }
}

/// The B&W mix comes after the colour mixer: the targeted adjustment moves the bands of the photo's own colour as the
/// mixer shifts it, not of the grey a B&W look renders.
#[test]
fn targeted_adjustment_on_a_bw_look_sees_the_colour_the_mixer_makes() {
    type Changed = serde_json::Map<String, serde_json::Value>;
    let top_band = |o: &Changed| {
        let (k, _) = o.iter().max_by(|a, b| a.1.as_f64().unwrap().abs().total_cmp(&b.1.as_f64().unwrap().abs())).unwrap();
        k.split('.').nth(1).unwrap().to_string()
    };
    let mut s = demo();
    let r = s.execute("develop.targeted", &json!({"target": "sat", "x": 0.5, "y": 0.1, "delta": -30})).unwrap();
    let sky_band = top_band(r.as_object().unwrap());
    s.execute("develop.profile", &json!({"id": "lc.bw.mono-rich"})).unwrap();
    let r = s.execute("develop.targeted", &json!({"target": "lum", "x": 0.5, "y": 0.1, "delta": 10})).unwrap();
    let neutral = r.as_object().unwrap().clone();
    assert_eq!(top_band(&neutral), sky_band, "{r}");
    // the same drag with every mixer hue shifted shares itself out over the bands differently
    let zero: Changed = neutral.keys().map(|k| (k.clone(), json!(0))).collect();
    s.execute("develop.set", &json!({ "values": zero })).unwrap();
    let shift: Changed = lightcraft_develop::MIXER_BANDS.iter().map(|b| (format!("mixer.{b}.hue"), json!(100))).collect();
    s.execute("develop.set", &json!({ "values": shift })).unwrap();
    let r = s.execute("develop.targeted", &json!({"target": "lum", "x": 0.5, "y": 0.1, "delta": 10})).unwrap();
    let shifted = r.as_object().unwrap();
    assert!(shifted.keys().all(|k| k.starts_with("bw.")), "{r}");
    assert_ne!(shifted, &neutral, "the mixer's hue shift is part of what the B&W mix sees");
}

#[test]
fn skin_reference_pick_controls_history_and_layers() {
    let mut s = demo();
    let r = s.execute("skinTone.pick", &json!({"x":0.5,"y":0.4})).unwrap();
    let reference = active_dev(&s).skin_tone.reference.unwrap();
    assert_eq!(r["reference"], json!(reference));
    assert!(reference.iter().all(|v| v.is_finite()));
    s.execute("develop.set", &json!({"values":{"skinTone.uniformity":75,"skinTone.lightness":30,"effects.structure":40}})).unwrap();
    assert_eq!(active_dev(&s).skin_tone.uniformity, 75.);
    let d = active_dev(&s);
    assert_eq!(lightcraft_develop::DevelopSettings::from_json(&d.to_json()).unwrap(), d);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(active_dev(&s).skin_tone.uniformity, 0.);
    s.execute("mask.add", &json!({"kind":"linear"})).unwrap();
    let mid = active_dev(&s).masks[0].id;
    s.execute("skinTone.pick", &json!({"x":0.4,"y":0.4,"mask":mid})).unwrap();
    assert!(active_dev(&s).masks[0].tools.skin_tone.unwrap().reference.is_some());
    assert!(s.execute("skinTone.pick", &json!({"x":-1,"y":0.5})).is_err());
}

/// A session with two raw photos whose (synthetic) sources show one grey card under a warm and
/// under a cool light at the same as-shot white, as the decoder hands them over; `presets` are the
/// camera's own white balance presets.
fn two_lights(presets: Vec<lightcraft_pipeline::CameraWbPreset>) -> (Session, lightcraft_catalog::PhotoId, lightcraft_catalog::PhotoId) {
    use lightcraft_catalog::{MediaKind, Op, Photo, Source};
    let mut s = demo();
    let synth = std::sync::Arc::new(move |path: &str| {
        let card = if path.contains("warm") { [0.24, 0.18, 0.11] } else { [0.13, 0.18, 0.26] };
        let info = lightcraft_pipeline::SourceInfo {
            raw: true,
            as_shot_temp: 5500.0,
            as_shot_tint: 0.0,
            camera_wb_presets: presets.clone(),
            ..Default::default()
        };
        Ok((li_raster::RgbFrame::filled(48, 32, card), info))
    });
    // both loaders, as `Session::with_fs` installs them: installed camera profiles (Adobe's on
    // macOS and Windows) give every raw photo non-default options, decoded by `file_loader_with`
    let with = synth.clone();
    s.media.file_loader = Some(std::sync::Arc::new(move |path: &str, _| synth(path)));
    s.media.file_loader_with = Some(std::sync::Arc::new(move |path: &str, _, _: &_| with(path)));
    let ids = ["warm.dng", "cool.dng"].map(|name| {
        let id = s.catalog.alloc_photo_id();
        let mut p = Photo::new(id, Source::File { path: format!("/synthetic/{name}") }, name, "DNG", 48, 32, "");
        p.kind = MediaKind::Raw;
        p.as_shot_wb = Some((5500.0, 0.0));
        p.measured_wb = true;
        p.develop = std::sync::Arc::new(p.camera_defaults());
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        id
    });
    (s, ids[0], ids[1])
}

fn auto_of(s: &mut Session, id: lightcraft_catalog::PhotoId) -> (f64, f64) {
    let src = s.source_now(id, crate::SourceLevel::Thumb).unwrap();
    lightcraft_pipeline::auto::auto_wb(&src, &s.source_info(id))
}

#[test]
fn pasted_synced_and_preset_auto_wb_is_measured_per_photo() {
    use lightcraft_develop::WbMode;
    let (mut s, warm, cool) = two_lights(Vec::new());
    s.execute("library.select", &json!({"ids": [warm.0], "active": warm.0})).unwrap();
    s.execute("develop.wb", &json!({"mode": "auto"})).unwrap();
    let warm_auto = active_dev(&s).wb;
    assert_eq!(warm_auto.mode, WbMode::Auto);
    let cool_auto = auto_of(&mut s, cool);
    assert!((warm_auto.temp - cool_auto.0).abs() > 1000.0, "{warm_auto:?} vs {cool_auto:?}");
    s.execute("develop.copy", &json!({"groups": ["whiteBalance"]})).unwrap();
    s.execute("develop.paste", &json!({"ids": [cool.0]})).unwrap();
    let pasted = s.develop_of(cool).unwrap().wb;
    assert_eq!((pasted.mode, pasted.temp, pasted.tint), (WbMode::Auto, cool_auto.0, cool_auto.1));
    // a preset that only says Auto measures each photo too
    s.presets.push(lightcraft_develop::Preset {
        id: "user.test.auto-wb".into(),
        name: "Auto WB".into(),
        group: "Test".into(),
        settings: json!({"wb": {"mode": "auto"}}),
        favorite: false,
        builtin: false,
    });
    s.set_develop(cool, lightcraft_develop::DevelopSettings::for_raw(5500.0, 0.0), "reset").unwrap();
    s.execute("preset.apply", &json!({"id": "user.test.auto-wb", "ids": [cool.0, warm.0]})).unwrap();
    assert_eq!((s.develop_of(cool).unwrap().wb.temp, s.develop_of(cool).unwrap().wb.tint), cool_auto);
    assert_eq!((s.develop_of(warm).unwrap().wb.temp, s.develop_of(warm).unwrap().wb.tint), (warm_auto.temp, warm_auto.tint));
    // a named mode takes the photo's values, and a custom white is copied as it is
    let preset = json!({"wb": {"mode": "daylight"}});
    let d = s.transfer_settings(cool, &s.develop_of(cool).unwrap(), &preset);
    assert_eq!((d.wb.temp, d.wb.tint), (5500.0, 10.0));
    let custom = json!({"wb": {"mode": "custom", "temp": 4100.0, "tint": -7.0}});
    let d = s.transfer_settings(cool, &s.develop_of(cool).unwrap(), &custom);
    assert_eq!((d.wb.mode, d.wb.temp, d.wb.tint), (WbMode::Custom, 4100.0, -7.0));
}

#[test]
fn camera_wb_preset_renders_the_values_it_shows() {
    use lightcraft_develop::WbMode;
    use lightcraft_pipeline::{CameraWbPreset, local::effective_wb};
    let (mut s, warm, _) = two_lights(vec![CameraWbPreset { name: "Daylight".into(), temp: 5300.0, tint: 4.0 }]);
    s.execute("library.select", &json!({"ids": [warm.0], "active": warm.0})).unwrap();
    s.source_now(warm, crate::SourceLevel::Thumb).unwrap();
    s.execute("develop.wb", &json!({"mode": "daylight"})).unwrap();
    let d = active_dev(&s);
    let info = s.source_info(warm);
    assert_eq!((d.wb.temp, d.wb.tint), (5300.0, 4.0));
    assert_eq!(effective_wb(&info, &d), (d.wb.temp, d.wb.tint));
    assert_eq!(d.wb.mode, WbMode::Custom);
    // Lightroom's named mode (XMP, presets) still means Lightroom's values on such a body
    let named = lightcraft_develop::apply_partial(&d, &json!({"wb": {"mode": "daylight"}}), 1.0);
    assert_eq!(effective_wb(&info, &named), (5500.0, 10.0));
    // explicit numbers are a custom white
    s.execute("develop.wb", &json!({"mode": "cloudy", "temp": 6100})).unwrap();
    let d = active_dev(&s);
    assert_eq!((d.wb.mode, effective_wb(&info, &d)), (WbMode::Custom, (6100.0, d.wb.tint)));
}

#[test]
fn merged_auto_wb_is_measured_on_the_photo() {
    use lightcraft_develop::WbMode;
    let (mut reference, _, cool) = two_lights(Vec::new());
    let cool_auto = auto_of(&mut reference, cool);
    let (mut s, _, cool) = two_lights(Vec::new());
    s.execute("library.select", &json!({"ids": [cool.0], "active": cool.0})).unwrap();
    s.execute("develop.merge", &json!({"settings": {"wb": {"mode": "auto"}}})).unwrap();
    let wb = active_dev(&s).wb;
    assert_eq!((wb.mode, wb.temp, wb.tint), (WbMode::Auto, cool_auto.0, cool_auto.1));
}

#[test]
fn deferred_auto_wb_is_measured_off_the_command() {
    use lightcraft_develop::WbMode;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let (mut reference, _, _) = two_lights(Vec::new());
    let (mut s, warm, cool) = two_lights(Vec::new());
    let cool_auto = auto_of(&mut reference, cool);
    s.defer_auto_wb = true;
    let decodes = Arc::new(AtomicUsize::new(0));
    let (counter, load) = (decodes.clone(), s.media.file_loader.clone().unwrap());
    s.media.file_loader = Some(Arc::new(move |path: &str, edge| {
        counter.fetch_add(1, Ordering::SeqCst);
        load(path, edge)
    }));
    let (counter, load) = (decodes.clone(), s.media.file_loader_with.clone().unwrap());
    s.media.file_loader_with = Some(Arc::new(move |path: &str, edge, opts: &_| {
        counter.fetch_add(1, Ordering::SeqCst);
        load(path, edge, opts)
    }));
    s.execute("library.select", &json!({"ids": [warm.0], "active": warm.0})).unwrap();
    s.execute("develop.wb", &json!({"mode": "auto"})).unwrap();
    let warm_auto = active_dev(&s).wb;
    s.execute("develop.copy", &json!({"groups": ["whiteBalance"]})).unwrap();
    let before = decodes.load(Ordering::SeqCst);
    s.execute("develop.paste", &json!({"ids": [cool.0, warm.0]})).unwrap();
    // the cool photo isn't decoded: it keeps the copied numbers until the task measures it
    assert_eq!(decodes.load(Ordering::SeqCst), before, "paste decoded a source");
    assert_eq!(s.develop_of(cool).unwrap().wb, warm_auto);
    let work = s.take_auto_wb_work().expect("the cool photo waits");
    assert_eq!(work.len(), 1, "the decoded warm photo was measured at once");
    assert!(s.take_auto_wb_work().is_none());
    let measured = work.run_job(&lightcraft_sysmem::JobCtl::new());
    assert_eq!(decodes.load(Ordering::SeqCst), before + 1);
    let undo = s.undo.len();
    assert_eq!(s.apply_auto_wb(measured).unwrap()["changed"], 1);
    let wb = s.develop_of(cool).unwrap().wb;
    assert_eq!((wb.mode, wb.temp, wb.tint), (WbMode::Auto, cool_auto.0, cool_auto.1));
    assert_eq!((s.undo.len(), s.undo.last().unwrap().label.as_str()), (undo + 1, crate::auto_wb::AUTO_WB));
    // a photo set to another white balance before the measurement arrives keeps it
    s.media.forget(cool);
    s.execute("develop.paste", &json!({"ids": [cool.0]})).unwrap();
    let work = s.take_auto_wb_work().expect("the cool photo waits again");
    let custom = lightcraft_develop::apply_partial(&s.develop_of(cool).unwrap(), &json!({"wb": {"mode": "custom", "temp": 4100.0}}), 1.0);
    s.set_develop(cool, custom, "custom").unwrap();
    assert_eq!(s.apply_auto_wb(work.run_job(&lightcraft_sysmem::JobCtl::new())).unwrap()["changed"], 0);
    assert_eq!(s.develop_of(cool).unwrap().wb.temp, 4100.0);
}

#[test]
fn an_import_default_preset_set_to_auto_wb_measures_each_photo() {
    use lightcraft_develop::WbMode;
    let src = crate::tests_import::temp_dir("auto-wb");
    crate::tests_import::write_png(&src.join("cast.png"), 250);
    let mut s = Session::new().with_fs();
    s.presets.push(lightcraft_develop::Preset {
        id: "user.test.auto-wb".into(),
        name: "Auto WB".into(),
        group: "Test".into(),
        settings: json!({"wb": {"mode": "auto"}}),
        favorite: false,
        builtin: false,
    });
    s.import_defaults.other_preset = Some("user.test.auto-wb".into());
    let r = s.execute("library.import", &json!({"paths": [src.to_string_lossy()]})).unwrap();
    let id = crate::PhotoId(r["imported"][0].as_u64().unwrap());
    let src_img = s.source_now(id, crate::SourceLevel::Thumb).unwrap();
    let expected = lightcraft_pipeline::auto::auto_wb(&src_img, &s.source_info(id));
    let wb = s.develop_of(id).unwrap().wb;
    assert_ne!((expected.0, expected.1), (6500.0, 0.0), "the blue cast measures away from neutral");
    assert_eq!((wb.mode, wb.temp, wb.tint), (WbMode::Auto, expected.0, expected.1));
    let _ = std::fs::remove_dir_all(&src);
}
