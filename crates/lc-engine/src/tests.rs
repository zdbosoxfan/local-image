use serde_json::{Value, json};

use crate::{Session, command_specs};

fn demo() -> Session {
    Session::with_demo()
}

fn active_dev(s: &Session) -> lightcraft_develop::DevelopSettings {
    (*s.develop_of(s.active().unwrap()).unwrap()).clone()
}

#[test]
fn changing_one_wb_control_resolves_as_shot_without_stale_tint() {
    use lightcraft_catalog::{Photo, PhotoId, Source};
    use lightcraft_develop::{DevelopSettings, WbMode};
    let mut s = demo();
    let id = PhotoId(100);
    let mut p = Photo::new(id, Source::File { path: "synthetic.arw".into() }, "synthetic.arw", "ARW", 16, 16, "");
    // A catalog made by the old generic-matrix Kelvin inference.
    p.as_shot_wb = Some((6829.0, -127.0));
    p.develop = std::sync::Arc::new(DevelopSettings::for_raw(6829.0, -127.0));
    s.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(p) }).unwrap();
    s.execute("library.select", &json!({"ids": [100], "active": 100})).unwrap();
    s.execute("develop.set", &json!({"control": "wb.temp", "value": 8000})).unwrap();
    let d = active_dev(&s);
    assert_eq!(d.wb.mode, WbMode::Custom);
    assert_eq!(d.wb.temp, 8000.0);
    assert_eq!(d.wb.tint, 0.0, "untouched tint comes from the current as-shot reference");
    s.execute("develop.wb", &json!({"mode": "asShot"})).unwrap();
    s.execute("develop.set", &json!({"control": "wb.tint", "value": 10})).unwrap();
    assert_eq!(active_dev(&s).wb.temp, 6500.0);
    s.execute("develop.reset", &json!({})).unwrap();
    assert_eq!((active_dev(&s).wb.temp, active_dev(&s).wb.tint), (6500.0, 0.0));
}

#[test]
fn demo_library_loads() {
    let mut s = demo();
    assert_eq!(s.visible().len(), 24);
    assert!(s.active().is_some());
    let st = s.execute("catalog.stats", &json!({})).unwrap();
    assert_eq!(st["photos"], 24);
    let albums = s.execute("albums.list", &json!({})).unwrap();
    assert!(albums.as_array().unwrap().iter().any(|a| a["folder"] == true));
}

#[test]
fn rating_flag_undo_redo() {
    let mut s = demo();
    let id = s.active().unwrap();
    s.execute("photo.rate", &json!({"rating": 5})).unwrap();
    s.execute("photo.flag", &json!({"flag": "reject"})).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().rating, 5);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_ne!(s.catalog.photo(id).unwrap().flag, lightcraft_catalog::Flag::Reject);
    s.execute("edit.redo", &json!({})).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().flag, lightcraft_catalog::Flag::Reject);
    assert!(s.execute("photo.rate", &json!({"rating": 7})).is_err());
}

#[test]
fn develop_set_and_interaction_coalesces() {
    let mut s = demo();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.5})).unwrap();
    assert_eq!(active_dev(&s).light.exposure, 0.5);
    let undo_before = s.undo.len();
    s.execute("develop.beginInteraction", &json!({"label": "Exposure"})).unwrap();
    for v in [0.6, 0.8, 1.2] {
        s.execute("develop.set", &json!({"control": "light.exposure", "value": v})).unwrap();
    }
    s.execute("develop.endInteraction", &json!({})).unwrap();
    assert_eq!(s.undo.len(), undo_before + 1, "a drag is one undo step");
    assert_eq!(active_dev(&s).light.exposure, 1.2);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(active_dev(&s).light.exposure, 0.5);
    // unknown control and bad values are rejected
    assert!(s.execute("develop.set", &json!({"control": "nope", "value": 1})).is_err());
    assert!(s.execute("develop.set", &json!({"values": {"light.contrast": "x"}})).is_err());
    // clamped
    s.execute("develop.set", &json!({"values": {"light.contrast": 500}})).unwrap();
    assert_eq!(active_dev(&s).light.contrast, 100.0);
}

#[test]
fn copy_paste_sync_presets() {
    let mut s = demo();
    let vis = s.visible_cloned();
    s.execute("develop.set", &json!({"values": {"effects.clarity": 30, "light.shadows": 20}})).unwrap();
    s.execute("develop.copy", &json!({})).unwrap();
    s.execute("library.select", &json!({"ids": [vis[1].0, vis[2].0]})).unwrap();
    s.execute("develop.paste", &json!({})).unwrap();
    assert_eq!(s.develop_of(vis[2]).unwrap().effects.clarity, 30.0);
    s.execute("preset.apply", &json!({"id": "lc.bw-high-contrast", "amount": 100})).unwrap();
    assert_eq!(s.develop_of(vis[1]).unwrap().treatment, lightcraft_develop::Treatment::Bw);
    let r = s.execute("preset.create", &json!({"name": "Mine", "groups": ["light", "effects"]})).unwrap();
    assert!(r["id"].as_str().unwrap().starts_with("user."));
    assert!(s.execute("preset.delete", &json!({"id": "lc.moody"})).is_err());
}

/// What is copied is what the photo shows: a section switched off is copied at its defaults, and one
/// pasted whole is switched back on.
#[test]
fn copy_and_paste_follow_the_section_switches() {
    let mut s = demo();
    let vis = s.visible_cloned();
    let select = |s: &mut Session, i: usize| s.execute("library.select", &json!({"ids": [vis[i].0]})).unwrap();
    let switch = |s: &mut Session, on: bool| s.execute("develop.sectionEnabled", &json!({"section": "effects", "enabled": on})).unwrap();
    select(&mut s, 0);
    s.execute("develop.set", &json!({"control": "effects.clarity", "value": 60})).unwrap();
    switch(&mut s, false);
    s.execute("develop.copy", &json!({})).unwrap();
    select(&mut s, 1);
    s.execute("develop.paste", &json!({})).unwrap();
    assert_eq!(s.develop_of(vis[1]).unwrap().effects.clarity, 0.0, "the copied photo shows no clarity");

    select(&mut s, 0);
    switch(&mut s, true);
    s.execute("develop.copy", &json!({})).unwrap();
    select(&mut s, 1);
    switch(&mut s, false);
    s.execute("develop.paste", &json!({"groups": ["effects"]})).unwrap();
    assert!(!s.develop_of(vis[1]).unwrap().section_enabled("effects"), "its own vignette and grain stay switched off");
    s.execute("develop.paste", &json!({})).unwrap();
    let pasted = s.develop_of(vis[1]).unwrap();
    assert!(pasted.section_enabled("effects") && pasted.effects.clarity == 60.0, "the pasted section shows");

    let pid = s.execute("preset.create", &json!({"name": "Punch", "groups": ["effects"]})).unwrap()["id"].as_str().unwrap().to_string();
    let clarity = |s: &Session| s.presets.iter().find(|p| p.id == pid).unwrap().settings["effects"]["clarity"].clone();
    assert_eq!(clarity(&s), 60.0);
    switch(&mut s, false);
    s.execute("preset.update", &json!({"id": pid})).unwrap();
    assert_eq!(clarity(&s), 0.0, "the updated preset holds no hidden clarity");
}

#[test]
fn bugfix_develop_redo_ends_slider_interaction() {
    let mut s = demo();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 1.0})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    s.begin_interaction("Exposure").unwrap();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.5})).unwrap();
    let _ = s.execute("edit.redo", &json!({}));
    assert!(s.interaction.is_none());
    assert_eq!(active_dev(&s).light.exposure, 0.5);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(active_dev(&s).light.exposure, 0.0);
}

#[test]
fn bugfix_develop_rotation_keeps_crop_and_spots_on_content() {
    let mut s = demo();
    s.execute("crop.set", &json!({"rect": [0.1, 0.2, 0.7, 0.8]})).unwrap();
    s.execute("spot.add", &json!({"mode": "clone", "points": [[0.2, 0.3]], "sourceOffset": [0.1, 0.2]})).unwrap();
    let before = active_dev(&s);
    s.execute("photo.rotateRight", &json!({})).unwrap();
    let after = active_dev(&s);
    assert!((after.crop.geometry.rect.x0 - 0.2).abs() < 1e-9);
    assert!((after.crop.geometry.rect.y0 - 0.1).abs() < 1e-9);
    assert!((after.spots[0].points[0].x - 0.7).abs() < 1e-9);
    assert!((after.spots[0].points[0].y - 0.2).abs() < 1e-9);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(active_dev(&s), before);
}

#[test]
fn albums_crud() {
    let mut s = demo();
    let f = s.execute("album.create", &json!({"name": "Trips", "folder": true})).unwrap()["id"].as_u64().unwrap();
    let a = s.execute("album.create", &json!({"name": "Best", "parent": f, "addSelected": true})).unwrap()["id"].as_u64().unwrap();
    s.execute("library.source", &json!({"kind": "album", "id": a})).unwrap();
    assert_eq!(s.visible().len(), 1);
    s.execute("album.rename", &json!({"id": a, "name": "Best of"})).unwrap();
    s.execute("library.source", &json!({"kind": "all"})).unwrap();
    s.execute("library.selectAll", &json!({})).unwrap();
    s.execute("album.addPhotos", &json!({"id": a})).unwrap();
    assert_eq!(s.catalog.album(lightcraft_catalog::AlbumId(a)).unwrap().photos.len(), 24);
    assert!(s.execute("album.delete", &json!({"id": f})).is_err(), "non-empty folder");
    s.execute("album.delete", &json!({"id": a})).unwrap();
    s.execute("album.delete", &json!({"id": f})).unwrap();
}

#[test]
fn filters_and_delete_restore() {
    let mut s = demo();
    s.execute("library.filter", &json!({"rating": 4})).unwrap();
    let n = s.visible().len();
    assert!(n > 0 && n < 24);
    s.execute("library.clearFilter", &json!({})).unwrap();
    s.execute("photo.delete", &json!({})).unwrap();
    assert_eq!(s.visible().len(), 23);
    s.execute("library.source", &json!({"kind": "recentlyDeleted"})).unwrap();
    assert_eq!(s.visible().len(), 1);
    s.execute("photo.restore", &json!({})).unwrap();
    s.execute("library.source", &json!({"kind": "all"})).unwrap();
    assert_eq!(s.visible().len(), 24);
}

#[test]
fn masks_crop_and_render() {
    let mut s = demo();
    s.execute("mask.add", &json!({"kind": "radial", "center": [0.5, 0.5]})).unwrap();
    s.execute("mask.adjust", &json!({"values": {"exposure": 1.0}})).unwrap();
    s.execute("mask.brushStroke", &json!({"points": [[0.2, 0.2], [0.3, 0.3]], "size": 0.05})).unwrap();
    let d = active_dev(&s);
    assert_eq!(d.masks.len(), 1);
    assert_eq!(d.masks[0].components.len(), 2);
    s.execute("crop.aspect", &json!({"aspect": "1x1"})).unwrap();
    s.execute("crop.straighten", &json!({"angle": 5.0})).unwrap();
    let id = s.active().unwrap();
    let r = s.render_now(id, 200, 200).unwrap();
    assert_eq!((r.image.width, r.image.height), (200, 200));
    s.execute("develop.auto", &json!({})).unwrap();
    s.execute("develop.wb", &json!({"mode": "auto"})).unwrap();
    s.execute("develop.wbPick", &json!({"x": 0.5, "y": 0.5})).unwrap();
}

/// Auto applies to every selected photo, not only the highlighted one, each measured on its own
/// source.
#[test]
fn auto_applies_to_every_selected_photo() {
    use crate::media::SourceLevel;
    use lightcraft_catalog::PhotoId;
    let mut s = demo();
    let ids: Vec<u64> = s.catalog.photos().take(3).map(|p| p.id.0).collect();
    assert_eq!(ids.len(), 3, "the demo library has enough photos to select");
    let contrast: Vec<f64> = ids
        .iter()
        .map(|id| {
            let id = PhotoId(*id);
            let src = s.source_now(id, SourceLevel::Thumb).unwrap();
            let d = s.develop_of(id).unwrap();
            lightcraft_pipeline::auto::auto_tone(&src, &s.source_info(id), &d).contrast
        })
        .collect();
    s.execute("library.select", &json!({"ids": ids.clone(), "active": ids[1]})).unwrap();
    s.execute("develop.auto", &json!({})).unwrap();
    for (id, contrast) in ids.into_iter().zip(contrast) {
        let d = (*s.develop_of(PhotoId(id)).unwrap()).clone();
        assert_eq!(d.light.contrast, contrast, "photo {id} got Auto's contrast");
        assert_eq!(d.color.vibrance, 12.0, "photo {id} got Auto's vibrance");
    }
}

/// A photo that can't be read is left out: the rest of the selection still gets Auto.
#[test]
fn auto_skips_a_selected_photo_it_cannot_read() {
    use lightcraft_catalog::{Op, Photo, PhotoId, Source};
    let mut s = demo();
    let good = s.catalog.photos().next().unwrap().id;
    let missing = s.catalog.alloc_photo_id();
    let photo = Photo::new(missing, Source::File { path: "/local-image-test/missing.jpg".into() }, "missing.jpg", "JPEG", 100, 100, "");
    s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    s.execute("library.select", &json!({"ids": [missing.0, good.0], "active": good.0})).unwrap();
    s.execute("develop.auto", &json!({})).unwrap();
    assert_eq!(s.develop_of(PhotoId(good.0)).unwrap().color.vibrance, 12.0, "the readable photo got Auto");
    s.execute("library.select", &json!({"ids": [missing.0], "active": missing.0})).unwrap();
    assert!(s.execute("develop.auto", &json!({})).is_err(), "with nothing readable the error is reported");
    assert!(s.execute("develop.auto", &json!({"ids": [good.0, 999_999]})).is_err(), "a wrong id is refused, not skipped");
}

#[test]
fn versions_history_and_reset() {
    let mut s = demo();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 1.0})).unwrap();
    s.execute("version.create", &json!({"name": "bright"})).unwrap();
    s.execute("develop.reset", &json!({})).unwrap();
    assert!(active_dev(&s).is_unedited());
    s.execute("version.restore", &json!({"index": 0})).unwrap();
    assert_eq!(active_dev(&s).light.exposure, 1.0);
    let h = s.execute("history.list", &json!({})).unwrap();
    assert!(h["history"].as_array().unwrap().len() >= 3);
}

/// An `index` that is negative, fractional or past `usize` is an error on every indexed command,
/// never element 0 (`-1.0 as usize` saturates to 0, `0.9 as usize` truncates to 0).
#[test]
fn invalid_command_indices_leave_the_catalog_unchanged() {
    let mut s = demo();
    for name in ["A", "B"] {
        s.execute("version.create", &json!({"name": name})).unwrap();
    }
    s.execute("pointColor.pick", &json!({"x": 0.5, "y": 0.08})).unwrap();
    s.execute("redeye.add", &json!({"center": [0.3, 0.4], "rx": 0.03, "ry": 0.02, "pet": true})).unwrap();
    let before = s.catalog.to_snapshot();
    // An integer beyond u64 is parsed as a float by serde_json; it must not saturate to usize::MAX.
    let oversized: Value = serde_json::from_str("18446744073709551616").unwrap();
    for command in [
        "version.delete",
        "version.rename",
        "version.update",
        "version.restore",
        "pointColor.delete",
        "redeye.delete",
        "redeye.catchlight",
        "history.restore",
    ] {
        for index in [json!(0.5), json!(0.9), json!(-1), json!(-0.5), json!("0"), json!(null), json!(u64::MAX), oversized.clone()] {
            let result = s.execute(command, &json!({"index": index, "name": "Changed"}));
            assert!(result.is_err(), "{command} accepted {index}: {result:?}");
            assert_eq!(s.catalog.to_snapshot(), before, "{command} changed the catalog for {index}");
        }
    }
    // Whole floating-point numbers stay valid for existing control and MCP callers.
    s.execute("version.rename", &json!({"index": 1.0, "name": "Second"})).unwrap();
    let id = s.active().unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().versions[1].name, "Second");
}

/// A call that names its photos with a malformed `id` or `ids` (a string, a mixed list) is refused
/// and changes nothing, instead of acting on the selection or on the valid part of the list.
/// Leaving the targets out still means the selection.
#[test]
fn malformed_photo_targets_are_refused_not_widened() {
    use lightcraft_catalog::PhotoId;
    let mut s = demo();
    let ids: Vec<u64> = s.catalog.photos().take(3).map(|p| p.id.0).collect();
    s.execute("library.select", &json!({"ids": [ids[0], ids[1]]})).unwrap();
    let rating = |s: &Session, i: u64| s.catalog.photo(PhotoId(i)).unwrap().rating;
    let before: Vec<u8> = ids.iter().map(|i| rating(&s, *i)).collect();
    for bad in [
        json!({"rating": 5, "id": "5"}),
        json!({"rating": 5, "ids": [ids[2], "x"]}),
        json!({"rating": 5, "ids": ids[2].to_string()}),
        json!({"rating": 5, "id": -1}),
    ] {
        let err = s.execute("photo.rate", &bad).unwrap_err();
        assert!(matches!(&err, crate::EngineError::BadParams { cmd, .. } if cmd == "photo.rate"), "{bad}: {err}");
        assert_eq!(ids.iter().map(|i| rating(&s, *i)).collect::<Vec<_>>(), before, "{bad} changed a rating");
    }
    let snapshot = s.catalog.to_snapshot();
    assert!(s.execute("photo.deletePermanently", &json!({"id": "5"})).is_err());
    assert_eq!(s.catalog.to_snapshot(), snapshot, "nothing deleted");
    s.execute("photo.rate", &json!({"rating": 4, "id": null})).unwrap();
    assert_eq!((rating(&s, ids[0]), rating(&s, ids[1]), rating(&s, ids[2])), (4, 4, before[2]));
    // A preset's id is not a photo target.
    let preset = s.presets.first().unwrap().id.clone();
    s.execute("preset.apply", &json!({"id": preset})).unwrap();
}

#[test]
fn op_log_replay_reproduces_catalog() {
    let mut s = demo();
    let snap = s.catalog.to_snapshot();
    let _ = s.drain_log();
    s.execute("photo.rate", &json!({"rating": 2})).unwrap();
    s.execute("develop.set", &json!({"control": "effects.dehaze", "value": 40})).unwrap();
    s.execute("album.create", &json!({"name": "X"})).unwrap();
    s.execute("edit.undo", &json!({})).unwrap();
    let log: String = s.drain_log().iter().map(lightcraft_catalog::Catalog::op_to_log_line).collect();
    let mut c = lightcraft_catalog::Catalog::from_snapshot(&snap).unwrap();
    c.replay(&log).unwrap();
    assert_eq!(c.to_snapshot(), s.catalog.to_snapshot());
}

/// Every command runs (or fails cleanly with an error) with empty params and has metadata.
#[test]
fn command_sweep() {
    let mut s = demo();
    let mut ids = std::collections::HashSet::new();
    for c in command_specs() {
        assert!(ids.insert(c.id), "duplicate {}", c.id);
        assert!(!c.label.is_empty() && !c.params.is_empty(), "{}", c.id);
        let _ = s.execute(c.id, &Value::Null);
    }
    assert!(s.commands().len() >= 70, "{}", s.commands().len());
}

#[test]
fn upright_and_guides_commands() {
    let mut s = demo();
    let r = s.execute("geometry.upright", &json!({"mode": "level"})).unwrap();
    assert_eq!(r["mode"], "level");
    let d = active_dev(&s);
    assert_eq!(d.geometry.upright, lightcraft_develop::Upright::Level);
    assert!(d.geometry.upright_transform.is_some(), "analysis result is stored");
    s.execute("geometry.upright", &json!({"mode": "off"})).unwrap();
    assert!(active_dev(&s).geometry.upright_transform.is_none());
    for i in 0..5 {
        let x = 0.1 + 0.15 * i as f64;
        s.execute("geometry.guides", &json!({"guides": [[x, 0.2, x + 0.02, 0.8]], "add": true})).unwrap();
    }
    let d = active_dev(&s);
    assert_eq!(d.geometry.upright, lightcraft_develop::Upright::Guided);
    assert_eq!(d.geometry.guides.len(), 4, "at most four guides");
    assert!((d.geometry.guides[0].0.x - 0.25).abs() < 1e-9, "oldest dropped");
    let id = s.active().unwrap();
    assert!(s.render_now(id, 160, 160).is_ok());
    assert!(s.execute("geometry.upright", &json!({"mode": "sideways"})).is_err());
}

#[test]
fn memory_report_counts_decoded_sources_and_renders() {
    let mut s = demo();
    let r = s.execute("library.memory", &json!({})).unwrap();
    assert_eq!(r["previewSources"]["count"], 0);
    assert!(r["gpu"]["allocated"].is_u64() && r.get("engineBytes").is_some());
    let id = s.active().unwrap();
    s.render_now(id, 800, 600).unwrap();
    let m = s.memory_report();
    assert_eq!(m.preview_sources.count, 1);
    // a 2560 px linear float source: 12 bytes per pixel
    assert!(m.preview_sources.bytes >= 12 * 2560 * 1000, "{:?}", m.preview_sources);
    assert_eq!(m.engine_bytes, m.thumb_sources.bytes + m.preview_sources.bytes + m.full_source.bytes + m.rendered.bytes);
    let r = s.thumb_job(id, 200).unwrap().run();
    s.accept(&r);
    let m = s.memory_report();
    assert_eq!(m.thumb_sources.count, 1);
    assert!(m.rendered.count >= 1, "the thumbnail render is cached");
}

#[test]
fn paste_selected_settings_pastes_only_chosen_copied_groups() {
    let mut s = demo();
    let ids: Vec<_> = s.visible().iter().copied().take(2).collect();
    s.execute("library.select", &json!({"ids": [ids[0].0]})).unwrap();
    s.execute("develop.set", &json!({"values": {"light.exposure": 1.0, "color.vibrance": 30, "detail.sharpenAmount": 90}})).unwrap();
    s.execute("develop.copy", &json!({"groups": ["light", "color"]})).unwrap();
    // `detail` was not copied: asking for it pastes nothing for it
    s.execute("develop.paste", &json!({"ids": [ids[1].0], "groups": ["light", "detail"]})).unwrap();
    let d = s.develop_of(ids[1]).unwrap();
    let base = lightcraft_develop::DevelopSettings::default();
    assert_eq!(d.light.exposure, 1.0);
    assert_eq!(d.color.vibrance, base.color.vibrance);
    assert_ne!(d.detail.sharpen_amount, 90.0);
    // without groups: everything copied
    s.execute("develop.paste", &json!({"ids": [ids[1].0]})).unwrap();
    assert_eq!(s.develop_of(ids[1]).unwrap().color.vibrance, 30.0);
}

#[test]
fn malformed_settings_groups_are_refused_without_changes() {
    let mut s = demo();
    let ids: Vec<_> = s.visible().iter().copied().take(2).collect();
    let (a, b) = (ids[0], ids[1]);
    s.execute("library.select", &json!({"ids": [a.0]})).unwrap();
    s.execute("develop.set", &json!({"values": {"light.exposure": 1.0, "color.vibrance": 30}})).unwrap();
    s.execute("develop.copy", &json!({"groups": ["light"]})).unwrap();
    let pid = s.execute("preset.create", &json!({"name": "Mine", "groups": ["light"]})).unwrap()["id"].as_str().unwrap().to_string();
    // b is active and a is the previous photo, so every command has something to change
    s.execute("library.select", &json!({"ids": [a.0, b.0], "active": b.0})).unwrap();
    let state = |s: &Session| {
        let photo = |id| (s.develop_of(id).unwrap(), s.catalog.photo(id).unwrap().history.len());
        (photo(a), photo(b), s.copy_groups.clone(), s.clipboard.clone(), s.presets.clone())
    };
    let before = state(&s);
    let commands = ["develop.copy", "develop.pastePrevious", "develop.paste", "develop.sync", "preset.create", "preset.update"];
    for cmd in commands {
        for groups in [json!(["lihgt"]), json!("light"), json!([1]), json!(["light", null])] {
            let err = s.execute(cmd, &json!({"id": pid, "name": "Typo", "groups": groups})).unwrap_err();
            assert!(matches!(&err, crate::EngineError::BadParams { cmd: c, .. } if c == cmd), "{cmd} {groups}: {err}");
            assert!(state(&s) == before, "{cmd} {groups} changed something");
        }
    }
    // null means the same as leaving `groups` out: paste every copied group
    s.execute("develop.paste", &json!({"ids": [b.0], "groups": null})).unwrap();
    assert_eq!(s.develop_of(b).unwrap().light.exposure, 1.0);
    assert_ne!(s.develop_of(b).unwrap().color.vibrance, 30.0, "color was not copied");
}

/// Store a crop as a sidecar can, without `crop.set`'s minimum size, kept inside the turned photo.
fn set_crop_unchecked(s: &mut Session, [x0, y0, x1, y1]: [f64; 4], angle: f64) {
    let id = s.active().unwrap();
    let p = s.catalog.photo(id).unwrap();
    let (w, h) = (p.width as f64, p.height as f64);
    let mut d = active_dev(s);
    d.crop.geometry = lightcraft_geom::CropGeometry { rect: lightcraft_geom::Rect::new(x0, y0, x1, y1), angle }.constrained(w, h);
    s.set_develop(id, d, "Crop").unwrap();
}

/// A crop of no size (or a hair wide), as a sidecar can set it, made the render's
/// samplers read at infinite coordinates and its blurs ask for sigmas of millions of pixels: with a
/// healing spot and masks on, render workers panicked (an i32 square in the blur, a bilinear
/// neighbour past isize::MAX). Such a photo renders, quickly.
#[test]
fn degenerate_crops_render_with_spots_and_masks() {
    for rect in [[0.5, 0.5, 0.5, 0.5], [0.0, 0.0, 1e-9, 1.0]] {
        let mut s = demo();
        let id = s.active().unwrap();
        s.execute("spot.add", &json!({"points": [[0.5, 0.5]], "size": 0.2, "mode": "heal"})).unwrap();
        s.execute("mask.add", &json!({"kind": "radial", "rx": 0.3, "ry": 0.3})).unwrap();
        s.execute("mask.add", &json!({"kind": "linear"})).unwrap();
        s.execute("develop.set", &json!({"control": "effects.clarity", "value": 80})).unwrap();
        s.execute("develop.set", &json!({"control": "effects.dehaze", "value": 50})).unwrap();
        set_crop_unchecked(&mut s, rect, 30.0);
        let t = std::time::Instant::now();
        let r = s.render_now(id, 700, 450).unwrap();
        assert!(r.image.width >= 1 && r.image.height >= 1, "{rect:?}");
        assert!(t.elapsed().as_secs_f64() < 60.0, "{rect:?}: {:?}", t.elapsed());
    }
}

/// `crop.set` took a crop of no size (or a sliver), and the next export wrote a 1×1 image. It
/// refuses a crop smaller than a drag of the crop tool can make, and keeps the one it had.
#[test]
fn crop_set_refuses_a_crop_smaller_than_the_tool_allows() {
    let mut s = demo();
    s.execute("crop.set", &json!({"rect": [0.1, 0.1, 0.9, 0.9]})).unwrap();
    let before = active_dev(&s).crop.geometry;
    for rect in [[0.5, 0.5, 0.5, 0.5], [0.2, 0.2, 0.2, 0.8], [0.2, 0.4, 0.8, 0.4], [0.0, 0.0, 1e-9, 1.0]] {
        let e = s.execute("crop.set", &json!({"rect": rect})).unwrap_err();
        assert!(e.to_string().contains("smaller"), "{rect:?}: {e}");
        assert_eq!(active_dev(&s).crop.geometry, before, "{rect:?}");
    }
    s.execute("crop.set", &json!({"rect": [0.45, 0.45, 0.55, 0.55]})).unwrap();
    assert_eq!(active_dev(&s).crop.geometry.rect, lightcraft_geom::Rect::new(0.45, 0.45, 0.55, 0.55));
}

/// A rect far wider or taller than the photo passes the minimum as given, then is shrunk to fit
/// the photo and comes out a sliver: `crop.set` refuses it too and keeps the crop it had (upstream
/// LightCraft be34283943).
#[test]
fn crop_set_refuses_an_oversized_rect_that_fits_to_a_sliver() {
    let mut s = demo();
    s.execute("crop.set", &json!({"rect": [0.1, 0.1, 0.9, 0.9]})).unwrap();
    let before = active_dev(&s).crop.geometry;
    for rect in [[0.0, 0.0, 1e6, 1.0], [0.0, 0.0, 1.0, 1e6]] {
        let e = s.execute("crop.set", &json!({"rect": rect})).unwrap_err();
        assert!(e.to_string().contains("smaller"), "{rect:?}: {e}");
        assert_eq!(active_dev(&s).crop.geometry, before, "{rect:?}");
    }
}

/// `mask.move` with a delta near `i64::MAX` overflowed `index + delta` (a panic wherever overflow
/// checks are on); extreme deltas and indices now move the mask to the bottom or the top.
#[test]
fn mask_move_with_extreme_deltas() {
    let mut s = demo();
    for kind in ["linear", "radial", "brush"] {
        s.execute("mask.add", &json!({"kind": kind})).unwrap();
    }
    let ids = |s: &Session| active_dev(s).masks.iter().map(|m| m.id).collect::<Vec<_>>();
    let [a, b, c] = ids(&s)[..] else { panic!("{:?}", ids(&s)) };
    s.execute("mask.move", &json!({"id": b, "delta": i64::MAX})).unwrap();
    assert_eq!(ids(&s), [a, c, b], "to the bottom");
    s.execute("mask.move", &json!({"id": b, "delta": i64::MIN})).unwrap();
    assert_eq!(ids(&s), [b, a, c], "to the top");
    s.execute("mask.move", &json!({"id": c, "to": i64::MIN})).unwrap();
    assert_eq!(ids(&s), [c, b, a]);
    s.execute("mask.move", &json!({"id": c, "to": i64::MAX})).unwrap();
    assert_eq!(ids(&s), [b, a, c]);
}

#[test]
fn masks_reorder_and_duplicate_and_invert() {
    let mut s = demo();
    for kind in ["linear", "radial", "brush"] {
        s.execute("mask.add", &json!({"kind": kind})).unwrap();
    }
    let ids = |s: &Session| active_dev(s).masks.iter().map(|m| m.id).collect::<Vec<_>>();
    let [a, b, c] = ids(&s)[..] else { panic!("{:?}", ids(&s)) };
    s.execute("mask.move", &json!({"id": c, "to": 0})).unwrap();
    assert_eq!(ids(&s), [c, a, b]);
    s.execute("mask.move", &json!({"id": c, "delta": 1})).unwrap();
    assert_eq!(ids(&s), [a, c, b]);
    s.execute("mask.move", &json!({"id": a, "delta": -5})).unwrap();
    assert_eq!(ids(&s), [a, c, b], "clamped at the top");
    assert!(s.execute("mask.move", &json!({"id": a})).is_err());
    // one undo step per move
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(ids(&s), [c, a, b]);
    // duplicate and invert: right after the original, inverted, selected
    let r = s.execute("mask.duplicate", &json!({"id": a, "invert": true})).unwrap();
    let copy = r["activeMask"].as_u64().unwrap() as u32;
    let d = active_dev(&s);
    let pos = d.masks.iter().position(|m| m.id == copy).unwrap();
    assert_eq!(d.masks[pos - 1].id, a);
    assert!(d.masks[pos].invert && !d.masks[pos - 1].invert);
    assert_eq!(d.masks[pos].components, d.masks[pos - 1].components);
    assert_eq!(s.active_mask, Some(copy));
}

#[test]
fn before_is_the_import_state_and_can_be_set_copied_and_swapped() {
    let mut s = demo();
    let id = s.active().unwrap();
    let import = s.catalog.photo(id).unwrap().import_defaults();
    s.execute("develop.set", &json!({"values": {"light.exposure": 1.5}})).unwrap();
    s.execute("crop.set", &json!({"rect": [0.1, 0.1, 0.9, 0.9]})).unwrap();
    let before = |s: &Session| s.before_settings(s.catalog.photo(s.active().unwrap()).unwrap());
    // default: the import state, with the current crop so both sides line up
    let b = before(&s);
    assert_eq!(b.light.exposure, import.light.exposure);
    assert_eq!(b.crop, active_dev(&s).crop);
    // from the current settings, then a history step
    s.execute("beforeAfter.copyAfterToBefore", &json!({})).unwrap();
    assert_eq!(before(&s).light.exposure, 1.5);
    s.execute("develop.set", &json!({"values": {"light.exposure": -1.0}})).unwrap();
    let steps = s.catalog.photo(id).unwrap().history.len();
    let r = s.execute("beforeAfter.setBefore", &json!({"source": "history", "index": steps - 1})).unwrap();
    assert_eq!(r["before"], "custom");
    assert_eq!(before(&s).light.exposure, -1.0);
    assert!(s.execute("beforeAfter.setBefore", &json!({"source": "history", "index": 999})).is_err());
    // swap: the photo gets the before settings, the before side the old current ones
    s.execute("beforeAfter.setBefore", &json!({"source": "import"})).unwrap();
    s.execute("beforeAfter.swap", &json!({})).unwrap();
    assert_eq!(active_dev(&s).light.exposure, import.light.exposure);
    assert_eq!(before(&s).light.exposure, -1.0);
    // copy before → after is one undoable edit
    s.execute("beforeAfter.copyBeforeToAfter", &json!({})).unwrap();
    assert_eq!(active_dev(&s).light.exposure, -1.0);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(active_dev(&s).light.exposure, import.light.exposure);
    // the before render follows (the render key changes with the before settings)
    let k1 = s.render_job(id, 64, 64, true, true).unwrap().key;
    s.execute("beforeAfter.resetBefore", &json!({})).unwrap();
    let k2 = s.render_job(id, 64, 64, true, true).unwrap().key;
    assert_ne!(k1, k2);
}

#[test]
fn presets_versions_history_and_select_by() {
    let mut s = demo();
    s.execute("develop.set", &json!({"values": {"light.exposure": 0.5}})).unwrap();
    let pid = s.execute("preset.create", &json!({"name": "Warm", "groups": ["light"]})).unwrap()["id"].as_str().unwrap().to_string();
    let preset = |s: &Session| s.presets.iter().find(|p| p.id == pid).cloned().unwrap();
    s.execute("preset.rename", &json!({"id": pid, "name": "Warmer"})).unwrap();
    s.execute("preset.move", &json!({"id": pid, "group": "Mine"})).unwrap();
    assert_eq!((preset(&s).name.as_str(), preset(&s).group.as_str()), ("Warmer", "Mine"));
    // update keeps the preset's groups and takes the current values
    s.execute("develop.set", &json!({"values": {"light.exposure": 1.25, "color.vibrance": 40}})).unwrap();
    s.execute("preset.update", &json!({"id": pid})).unwrap();
    assert_eq!(preset(&s).settings["light"]["exposure"], 1.25);
    assert!(preset(&s).settings.get("color").is_none(), "only the groups it already had");
    let builtin = s.presets.iter().find(|p| p.builtin).unwrap().id.clone();
    assert!(s.execute("preset.rename", &json!({"id": builtin, "name": "x"})).is_err());
    // versions
    s.execute("version.create", &json!({"name": "A"})).unwrap();
    s.execute("version.rename", &json!({"index": 0, "name": "First"})).unwrap();
    s.execute("develop.set", &json!({"values": {"light.exposure": -2.0}})).unwrap();
    s.execute("version.update", &json!({"index": 0})).unwrap();
    let v = s.catalog.photo(s.active().unwrap()).unwrap().versions[0].clone();
    assert_eq!((v.name.as_str(), v.settings.light.exposure), ("First", -2.0));
    s.execute("history.clear", &json!({})).unwrap();
    let h = &s.catalog.photo(s.active().unwrap()).unwrap().history;
    assert_eq!(h.len(), 1);
    assert_eq!(h[0].settings.light.exposure, -2.0);
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(s.catalog.photo(s.active().unwrap()).unwrap().history.len() > 1, "undoable");
    // select by: the demo has rated and picked photos
    let vis = s.visible_cloned();
    let picks = vis.iter().filter(|id| s.catalog.photo(**id).unwrap().flag == lightcraft_catalog::Flag::Pick).count();
    let r = s.execute("library.selectBy", &json!({"flag": "pick"})).unwrap();
    assert_eq!(r["selected"].as_u64(), Some(picks as u64));
    assert!(picks > 0);
    let four = vis.iter().filter(|id| s.catalog.photo(**id).unwrap().rating >= 4).count();
    assert_eq!(s.execute("library.selectBy", &json!({"rating": 4})).unwrap()["selected"].as_u64(), Some(four as u64));
    let r = s.execute("library.selectBy", &json!({"rating": 0, "ratingOp": "eq", "add": true})).unwrap();
    assert!(r["selected"].as_u64().unwrap() >= four as u64);
    assert!(s.execute("library.selectBy", &json!({})).is_err());
    assert!(s.execute("library.selectBy", &json!({"label": "mauve"})).is_err());
}

/// A rotate drag straightens once per pointer move. Measured against the crop it started from,
/// each step gives the crop of its angle alone, and turning back restores the drawn crop.
#[test]
fn a_rotate_drag_keeps_the_crop_it_started_from() {
    let mut s = demo();
    let p = s.catalog.photo(s.active().unwrap()).unwrap();
    let (w, h) = (p.width as f64, p.height as f64);
    for drawn in [[0.1, 0.1, 0.9, 0.9], [0.0, 0.0, 1.0, 1.0]] {
        s.execute("crop.set", &json!({"rect": drawn})).unwrap();
        let steps = [10.0, 20.0, 30.0, 20.0, 10.0, 0.0].map(|angle| {
            s.execute("crop.straighten", &json!({"angle": angle, "from": {"rect": drawn, "angle": 0.0}})).unwrap();
            let g = active_dev(&s).crop.geometry;
            assert!(g.is_within_image(w, h), "{drawn:?} at {angle}°: {g:?}");
            let r = g.rect;
            [r.x0, r.y0, r.x1, r.y1]
        });
        assert_eq!(steps[0], steps[4], "{drawn:?}: 10° on the way out and back");
        assert_eq!(steps[5], drawn);
    }
    let before = active_dev(&s).crop.geometry;
    assert!(s.execute("crop.straighten", &json!({"angle": 5.0, "from": [0.1, 0.1]})).is_err());
    assert!(s.execute("crop.straighten", &json!({"angle": 5.0, "from": {"rect": [0.5, 0.5, 0.5, 0.5], "angle": 0.0}})).is_err(), "zero size");
    assert_eq!(active_dev(&s).crop.geometry.angle, 0.0, "a malformed `from` changes nothing");
    assert_eq!(active_dev(&s).crop.geometry, before);
}

#[test]
fn crop_aspect_lock_current_and_toggle() {
    let mut s = demo();
    s.execute("crop.set", &json!({"rect": [0.1, 0.2, 0.7, 0.6]})).unwrap();
    let rect = active_dev(&s).crop.geometry.rect;
    s.execute("crop.aspect", &json!({"aspect": "toggle"})).unwrap();
    let d = active_dev(&s);
    assert_eq!(d.crop.geometry.rect, rect, "locking keeps the rectangle");
    let (aw, ah) = d.crop.aspect.expect("locked");
    let id = s.active().unwrap();
    let p = s.catalog.photo(id).unwrap();
    let (w, h) = if d.orientation.swaps_axes() { (p.height as f64, p.width as f64) } else { (p.width as f64, p.height as f64) };
    let want = (rect.x1 - rect.x0) * w / ((rect.y1 - rect.y0) * h);
    assert!((aw as f64 / ah as f64 - want).abs() < 0.01, "{aw}:{ah} vs {want}");
    s.execute("crop.aspect", &json!({"aspect": "toggle"})).unwrap();
    assert!(active_dev(&s).crop.aspect.is_none(), "toggle unlocks");
}

#[test]
fn paste_from_previous_and_copy_paste_metadata() {
    let mut s = demo();
    let ids: Vec<_> = s.visible().iter().copied().take(3).collect();
    s.execute("library.select", &json!({"ids": [ids[0].0]})).unwrap();
    assert!(s.execute("develop.pastePrevious", &json!({})).is_err(), "nothing before");
    s.execute("develop.set", &json!({"values": {"light.exposure": 0.8}})).unwrap();
    s.execute("photo.setMeta", &json!({"title": "Dawn", "keywords": ["sky", "red"], "creator": "Me"})).unwrap();
    s.execute("photo.copyMetadata", &json!({})).unwrap();
    // move on: the first photo becomes "previous"
    s.execute("library.select", &json!({"ids": [ids[1].0]})).unwrap();
    assert_eq!(s.previous_active, Some(ids[0]));
    let r = s.execute("develop.pastePrevious", &json!({})).unwrap();
    assert_eq!(r["from"].as_u64(), Some(ids[0].0));
    assert_eq!(active_dev(&s).light.exposure, 0.8);
    // metadata: only the chosen fields
    s.execute("photo.pasteMetadata", &json!({"fields": ["title", "keywords"]})).unwrap();
    let m = &s.catalog.photo(ids[1]).unwrap().meta;
    assert_eq!((m.title.as_str(), m.keywords.clone()), ("Dawn", vec!["sky".to_string(), "red".to_string()]));
    assert_ne!(m.creator, "Me");
    s.execute("photo.pasteMetadata", &json!({"ids": [ids[2].0]})).unwrap();
    assert_eq!(s.catalog.photo(ids[2]).unwrap().meta.creator, "Me");
}

#[test]
fn stacks_move_and_split() {
    let mut s = demo();
    let ids: Vec<_> = s.visible().iter().copied().take(5).collect();
    s.execute("library.select", &json!({"ids": ids.iter().map(|i| i.0).collect::<Vec<_>>(), "active": ids[0].0})).unwrap();
    s.execute("stack.group", &json!({"collapsed": false})).unwrap();
    let order = |s: &Session| s.catalog.stack_of(ids[0]).or(s.catalog.stack_of(ids[4])).map(|st| st.photos.clone()).unwrap_or_default();
    let before = order(&s);
    assert_eq!(before.len(), 5);
    s.execute("stack.moveUp", &json!({"id": before[2].0})).unwrap();
    assert_eq!(order(&s)[1], before[2]);
    s.execute("stack.moveDown", &json!({"id": before[2].0})).unwrap();
    assert_eq!(order(&s), before);
    // split at the 4th photo: 3 stay, 2 form a new stack
    s.execute("stack.split", &json!({"id": before[3].0})).unwrap();
    assert_eq!(s.catalog.stack_of(before[0]).unwrap().photos, before[..3].to_vec());
    assert_eq!(s.catalog.stack_of(before[3]).unwrap().photos, before[3..].to_vec());
    // splitting at the last photo of a 2-stack leaves both unstacked
    s.execute("stack.split", &json!({"id": before[4].0})).unwrap();
    assert!(s.catalog.stack_of(before[3]).is_none() && s.catalog.stack_of(before[4]).is_none());
    assert!(s.execute("stack.split", &json!({"id": before[0].0})).is_err(), "the top can't split");
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.catalog.stack_of(before[3]).unwrap().photos.len(), 2);
}

#[test]
fn filter_presets_save_and_apply() {
    let mut s = demo();
    assert!(s.execute("filter.savePreset", &json!({"name": "Empty"})).is_err(), "nothing to save");
    s.execute("library.filter", &json!({"rating": 4})).unwrap();
    let four = s.visible_cloned().len();
    s.execute("filter.savePreset", &json!({"name": "Best"})).unwrap();
    s.execute("library.clearFilter", &json!({})).unwrap();
    assert!(s.visible_cloned().len() > four);
    let r = s.execute("filter.applyPreset", &json!({"name": "best"})).unwrap();
    assert_eq!(r["photos"].as_u64(), Some(four as u64));
    s.execute("filter.deletePreset", &json!({"name": "Best"})).unwrap();
    assert!(s.filter_presets.is_empty());
}

#[test]
fn auto_bw_mix_separates_colours() {
    let mut s = demo();
    s.execute("develop.autoBwMix", &json!({})).unwrap();
    let d = active_dev(&s);
    assert_eq!(d.treatment, lightcraft_develop::Treatment::Bw);
    let m = d.bw_mix.bands();
    assert!(m.iter().any(|v| *v != 0.0), "some band moved: {m:?}");
    assert!(m.iter().all(|v| v.abs() <= 60.0));
    s.execute("edit.undo", &json!({})).unwrap();
    assert_ne!(active_dev(&s).treatment, lightcraft_develop::Treatment::Bw, "one undo step");
}

#[test]
fn auto_sync_carries_only_the_changed_settings() {
    use lightcraft_catalog::PhotoId;
    let mut s = demo();
    let ids: Vec<u64> = s.catalog.photos().take(3).map(|p| p.id.0).collect();
    // the second photo has its own contrast, which must survive
    s.execute("library.select", &json!({"ids": [ids[1]]})).unwrap();
    s.execute("develop.set", &json!({"control": "light.contrast", "value": 25})).unwrap();
    s.execute("library.select", &json!({"ids": ids})).unwrap();
    s.selection.active = Some(PhotoId(ids[0]));
    assert_eq!(s.execute("develop.autoSync", &json!({})).unwrap(), json!({"on": true}));
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.7})).unwrap();
    for id in &ids {
        assert_eq!(s.develop_of(PhotoId(*id)).unwrap().light.exposure, 0.7, "photo {id}");
    }
    assert_eq!(s.develop_of(PhotoId(ids[1])).unwrap().light.contrast, 25.0, "untouched settings stay");
    // a slider drag syncs once, on release
    let shadows: Vec<f64> = ids.iter().map(|id| s.develop_of(PhotoId(*id)).unwrap().light.shadows).collect();
    s.begin_interaction("Shadows").unwrap();
    let mut d = (*s.develop_of(PhotoId(ids[0])).unwrap()).clone();
    d.light.shadows = 40.0;
    s.set_develop(PhotoId(ids[0]), d, "Shadows").unwrap();
    assert_eq!(s.develop_of(PhotoId(ids[2])).unwrap().light.shadows, shadows[2], "not while dragging");
    s.end_interaction().unwrap();
    assert_eq!(s.develop_of(PhotoId(ids[2])).unwrap().light.shadows, 40.0);
    // one undo step reverts every photo
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(ids.iter().map(|id| s.develop_of(PhotoId(*id)).unwrap().light.shadows).collect::<Vec<_>>(), shadows);
    // spot removal belongs to one photo
    let mut d = (*s.develop_of(PhotoId(ids[0])).unwrap()).clone();
    d.spots.push(lightcraft_develop::Spot::default());
    s.set_develop(PhotoId(ids[0]), d, "Remove").unwrap();
    assert!(s.develop_of(PhotoId(ids[1])).unwrap().spots.is_empty());
    // off: only the active photo
    s.execute("develop.autoSync", &json!({"on": false})).unwrap();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": -1})).unwrap();
    assert_eq!(s.develop_of(PhotoId(ids[1])).unwrap().light.exposure, 0.7);
}

/// An edit of only the active photo's crop rectangle gives the others that rectangle and its
/// straighten angle, not the rectangle in their own rotated frame.
#[test]
fn auto_sync_carries_the_crop_rectangle_with_its_angle() {
    let mut s = demo();
    let ids: Vec<_> = s.catalog.photos().take(2).map(|p| p.id).collect();
    let (a, b) = (ids[0], ids[1]);
    s.selection = crate::Selection::single(b);
    s.execute("crop.straighten", &json!({"angle": 7.0})).unwrap();
    let b_angle = s.develop_of(b).unwrap().crop.geometry.angle;
    s.selection = crate::Selection { ids: vec![a, b], active: Some(a) };
    s.execute("develop.autoSync", &json!({"on": true})).unwrap();
    assert_ne!(s.develop_of(a).unwrap().crop.geometry.angle, b_angle, "the angles differ");
    s.execute("crop.set", &json!({"rect": [0.2, 0.2, 0.7, 0.8]})).unwrap();
    let (ga, gb) = (s.develop_of(a).unwrap().crop.geometry, s.develop_of(b).unwrap().crop.geometry);
    assert_eq!(gb.rect, ga.rect, "the rectangle reached the other photo");
    assert_eq!(gb.angle, ga.angle, "and its angle came with it");
}

#[test]
fn json_delta_keeps_only_changes() {
    let a = json!({"light": {"exposure": 0, "contrast": 5}, "masks": [1], "x": 1});
    let b = json!({"light": {"exposure": 1, "contrast": 5}, "masks": [1, 2], "x": 1});
    assert_eq!(crate::json_delta(&a, &b), Some(json!({"light": {"exposure": 1}, "masks": [1, 2]})));
    assert_eq!(crate::json_delta(&a, &a), None);
}

#[test]
fn build_previews_fills_the_cache() {
    use lightcraft_catalog::PhotoId;
    let mut s = demo();
    let ids: Vec<u64> = s.catalog.photos().take(3).map(|p| p.id.0).collect();
    let cached = |s: &mut Session, id: u64| {
        let t = s.thumb_job(PhotoId(id), 512).unwrap();
        let (c, k) = t.cache.clone().unwrap();
        let q = s.quick_view_job(PhotoId(id), 1024, true).unwrap();
        let (vc, vk) = q.cached[0].clone();
        (c.get(k).is_some(), vc.get(vk).is_some())
    };
    assert_eq!(cached(&mut s, ids[0]), (false, false));
    let r = s.execute("library.buildPreviews", &json!({"ids": [ids[0], ids[1]], "size": "standard", "edge": 512, "wait": true})).unwrap();
    assert_eq!((r["total"].as_u64(), r["done"].as_u64(), r["failed"].as_u64(), r["running"].as_bool()), (Some(2), Some(2), Some(0), Some(false)));
    // view previews are written to the cache in the background
    let t0 = std::time::Instant::now();
    while cached(&mut s, ids[1]) != (true, true) && t0.elapsed().as_secs() < 20 {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert_eq!(cached(&mut s, ids[0]), (true, true), "thumbnail and loupe view are ready");
    assert_eq!(cached(&mut s, ids[2]), (false, false), "only the photos asked for");
    // background build: returns at once, progress by command
    let r = s.execute("library.buildPreviews", &json!({"ids": [ids[2]], "edge": 512})).unwrap();
    assert_eq!(r["total"], 1);
    let t0 = std::time::Instant::now();
    loop {
        let p = s.execute("library.previewProgress", &json!({})).unwrap();
        if p["running"] == false {
            assert_eq!(p["done"], 1);
            break;
        }
        assert!(t0.elapsed().as_secs() < 60, "build finishes");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(s.execute("library.buildPreviews", &json!({"size": "huge"})).is_err());
}

/// Colour range: a click samples the colour under it, so the mask selects that colour (white
/// in the mask view) and not a different one; ⇧ adds samples, up to five.
#[test]
fn color_range_sampling_selects_the_clicked_colour() {
    use lightcraft_pipeline::{MaskView, Overlay};
    let mut s = demo();
    // a flower: magenta petals at the centre, green around them
    let id = s.catalog.photos().find(|p| p.meta.keywords.iter().any(|k| k == "flower")).unwrap().id;
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    s.execute("mask.add", &json!({"kind": "colorRange"})).unwrap();
    let mask = |s: &mut Session| {
        let m = s.develop_of(id).unwrap().masks[0].clone();
        let job = s.render_job(id, 200, 200, false, true).unwrap().with_overlay(Overlay::Mask {
            id: m.id as u16,
            view: MaskView::WhiteOnBlack,
            color: [255, 0, 0],
            opacity: 100,
        });
        job.run().rendered.unwrap().image
    };
    let at = |img: &li_raster::Rgba8, x: f64, y: f64| img.data[(y * img.height as f64) as usize * img.width + (x * img.width as f64) as usize][0];
    let r = s.execute("mask.sampleColor", &json!({"x": 0.5, "y": 0.5})).unwrap();
    assert_eq!(r["samples"].as_array().unwrap().len(), 1);
    let img = mask(&mut s);
    let (centre, corner) = (at(&img, 0.5, 0.5), at(&img, 0.03, 0.03));
    assert!(centre > 200 && corner < centre / 2, "the sampled colour is selected: centre {centre}, corner {corner}");
    // ⇧-click adds, at most five
    for _ in 0..6 {
        s.execute("mask.sampleColor", &json!({"x": 0.03, "y": 0.03, "add": true})).unwrap();
    }
    let n = s.execute("mask.sampleColor", &json!({"x": 0.5, "y": 0.52, "add": true})).unwrap()["samples"].as_array().unwrap().len();
    assert_eq!(n, 5);
    assert!(at(&mask(&mut s), 0.03, 0.03) > 200, "the added colour is selected too");
    // a plain click starts over
    assert_eq!(s.execute("mask.sampleColor", &json!({"x": 0.5, "y": 0.5})).unwrap()["samples"].as_array().unwrap().len(), 1);
    assert!(s.execute("mask.sampleColor", &json!({"x": 1.5, "y": 0.5})).is_err());
}

#[test]
fn leaving_an_edited_photo_keeps_an_auto_version() {
    use lightcraft_catalog::PhotoId;
    let mut s = demo();
    let ids: Vec<u64> = s.catalog.photos().take(2).map(|p| p.id.0).collect();
    s.execute("library.select", &json!({"ids": [ids[0]]})).unwrap();
    let before = s.catalog.photo(PhotoId(ids[0])).unwrap().versions.len();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.4})).unwrap();
    let undo = s.undo.len();
    s.execute("library.select", &json!({"ids": [ids[1]]})).unwrap();
    let v = s.catalog.photo(PhotoId(ids[0])).unwrap().versions.clone();
    assert_eq!(v.len(), before + 1);
    assert!(v.last().unwrap().auto && v.last().unwrap().settings.light.exposure == 0.4);
    assert_eq!(s.undo.len(), undo, "not an undo step");
    // back and away again without changes: nothing new
    s.execute("library.select", &json!({"ids": [ids[0]]})).unwrap();
    s.execute("library.select", &json!({"ids": [ids[1]]})).unwrap();
    assert_eq!(s.catalog.photo(PhotoId(ids[0])).unwrap().versions.len(), before + 1);
    // at most AUTO_VERSIONS
    for i in 0..(crate::AUTO_VERSIONS + 5) {
        s.execute("library.select", &json!({"ids": [ids[0]]})).unwrap();
        s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.01 * i as f64 + 0.5})).unwrap();
        s.execute("library.select", &json!({"ids": [ids[1]]})).unwrap();
    }
    let autos = s.catalog.photo(PhotoId(ids[0])).unwrap().versions.iter().filter(|v| v.auto).count();
    assert_eq!(autos, crate::AUTO_VERSIONS);
}

#[test]
fn match_total_exposures() {
    use lightcraft_catalog::PhotoId;
    let mut s = demo();
    let ids: Vec<u64> = s.catalog.photos().take(3).map(|p| p.id.0).collect();
    // reference 1/100 f/4 ISO 100, slider +0.5; other 1/50 f/4 ISO 100 (one stop more light)
    for (i, (sh, ap, iso)) in [("1/100", 4.0f32, 100u32), ("1/50", 4.0, 100), ("", 4.0, 100)].iter().enumerate() {
        let mut m = s.catalog.photo(PhotoId(ids[i])).unwrap().meta.clone();
        m.shutter = sh.to_string();
        m.aperture = Some(*ap);
        m.iso = Some(*iso);
        s.commit("t", lightcraft_catalog::Op::SetMeta { id: PhotoId(ids[i]), meta: Box::new(m) }).unwrap();
    }
    s.execute("library.select", &json!({"ids": ids})).unwrap();
    s.selection.active = Some(PhotoId(ids[0]));
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.5, "ids": [ids[0]]})).unwrap();
    let r = s.execute("develop.matchExposure", &json!({})).unwrap();
    assert_eq!((r["changed"].as_u64(), r["skipped"].clone()), (Some(1), json!([ids[2]])));
    let e = s.develop_of(PhotoId(ids[1])).unwrap().light.exposure;
    assert!((e - (-0.5)).abs() < 1e-9, "one stop more light → one stop less exposure: {e}");
}

#[test]
fn find_similar_filters_to_look_alikes() {
    let mut s = demo();
    let id = s.catalog.photos().next().unwrap().id;
    let r = s.execute("library.findSimilar", &json!({"id": id.0, "similarity": 0.5})).unwrap();
    let hits: Vec<u64> = r["photos"].as_array().unwrap().iter().map(|h| h["id"].as_u64().unwrap()).collect();
    assert_eq!(hits[0], id.0, "the photo itself is the closest");
    assert!(hits.len() < s.catalog.len(), "not everything looks alike");
    let vis = s.visible_cloned();
    assert!(!vis.is_empty() && vis.iter().all(|v| hits.contains(&v.0)), "the view shows only them");
    s.execute("library.clearFilter", &json!({})).unwrap();
    assert!(s.visible_cloned().len() > vis.len());
}

/// "Exactly" or "at most" no stars in the filter bar shows the unrated photos, as in Lightroom;
/// "at least" no stars shows all.
#[test]
fn rating_exactly_or_at_most_zero_shows_the_unrated_photos() {
    let mut s = demo();
    let ids: Vec<u64> = s.catalog.photos().map(|p| p.id.0).collect();
    assert!(ids.len() >= 3);
    s.execute("photo.rate", &json!({"rating": 0, "ids": ids})).unwrap();
    s.execute("photo.rate", &json!({"rating": 2, "ids": [ids[0]]})).unwrap();
    s.execute("photo.rate", &json!({"rating": 5, "ids": [ids[1]]})).unwrap();
    let unrated = ids.len() - 2;
    for op in ["exactly", "atMost"] {
        s.execute("library.filter", &json!({"rating": 0, "ratingOp": op})).unwrap();
        let shown = s.visible_cloned();
        assert_eq!(shown.len(), unrated, "{op} 0");
        assert!(shown.iter().all(|id| s.catalog.photo(*id).unwrap().rating == 0), "{op} 0 shows only unrated photos");
        let chips = crate::filter_chips(&s.filter, &s.catalog);
        assert_eq!(chips.iter().map(|c| c.label.as_str()).collect::<Vec<_>>(), ["Unrated"], "{op}");
        s.execute("library.filter", &chips[0].clear).unwrap();
        assert_eq!(s.filter, Default::default(), "the chip clears the rule and its operator");
        assert_eq!(s.visible_cloned().len(), ids.len());
    }
    s.execute("library.filter", &json!({"rating": 0, "ratingOp": "atLeast"})).unwrap();
    assert_eq!(s.visible_cloned().len(), ids.len(), "at least no stars is every photo");
    assert!(crate::filter_chips(&s.filter, &s.catalog).is_empty());

    // a saved zero-star view must not widen an album that already leaves out the unrated photos
    for (name, rating, album_op, bar_op, expected) in [
        ("Rated", 1, "atLeast", "exactly", 0),
        ("Existing high scalar", 7, "exactly", "atMost", 0),
        ("Includes unrated", 3, "atMost", "exactly", unrated),
    ] {
        let r = s.execute("album.createSmart", &json!({"name": name, "rules": {"rating": rating, "ratingOp": album_op}})).unwrap();
        s.execute("library.source", &json!({"kind": "album", "id": r["id"]})).unwrap();
        s.execute("library.filter", &json!({"rating": 0, "ratingOp": bar_op})).unwrap();
        let expected_ids = s.visible_cloned();
        assert_eq!(expected_ids.len(), expected, "{name}: active view");
        let saved = s.execute("album.createSmart", &json!({"name": format!("Saved {name}")})).unwrap();
        assert_eq!(saved["count"], json!(expected), "{name}: save from filter");
        s.execute("library.clearFilter", &json!({})).unwrap();
        s.execute("library.source", &json!({"kind": "album", "id": saved["id"]})).unwrap();
        assert_eq!(s.visible_cloned(), expected_ids, "{name}: reopen saved view");
    }
}

#[test]
fn quick_develop_adds_to_each_photo() {
    use lightcraft_catalog::PhotoId;
    let mut s = demo();
    let ids: Vec<u64> = s.catalog.photos().take(2).map(|p| p.id.0).collect();
    s.execute("develop.set", &json!({"control": "light.exposure", "value": 0.5, "ids": [ids[0]]})).unwrap();
    s.execute("library.select", &json!({"ids": ids})).unwrap();
    let before: Vec<f64> = ids.iter().map(|i| s.develop_of(PhotoId(*i)).unwrap().light.exposure).collect();
    s.execute("develop.quickAdjust", &json!({"control": "light.exposure", "delta": 1.0 / 3.0})).unwrap();
    for (i, id) in ids.iter().enumerate() {
        let e = s.develop_of(PhotoId(*id)).unwrap().light.exposure;
        assert!((e - before[i] - 1.0 / 3.0).abs() < 0.02, "{e} vs {}", before[i]);
    }
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(s.develop_of(PhotoId(ids[0])).unwrap().light.exposure, before[0], "one undo step");
}

#[test]
fn mask_components_invert_duplicate_rename_change_mode_and_delete() {
    use lightcraft_develop::MaskOp;
    let mut s = demo();
    s.execute("mask.add", &json!({"kind": "radial"})).unwrap();
    s.execute("mask.addComponent", &json!({"op": "subtract", "kind": "linear"})).unwrap();
    let mask = |s: &Session| active_dev(s).masks[0].clone();
    let id = mask(&s).id;
    s.execute("mask.component", &json!({"component": 1, "action": "invert"})).unwrap();
    assert!(mask(&s).components[1].invert);
    s.execute("mask.component", &json!({"component": 1, "action": "op", "op": "intersect"})).unwrap();
    assert_eq!(mask(&s).components[1].op, MaskOp::Intersect);
    s.execute("mask.component", &json!({"component": 0, "action": "rename", "name": " Face "})).unwrap();
    assert_eq!(mask(&s).components[0].name.as_deref(), Some("Face"));
    s.execute("mask.component", &json!({"component": 0, "action": "duplicate"})).unwrap();
    assert_eq!(mask(&s).components.len(), 3);
    assert_eq!(mask(&s).components[1].name.as_deref(), Some("Face"));
    // a cleared name falls back to the kind; one undo step each
    s.execute("mask.component", &json!({"component": 1, "action": "rename", "name": ""})).unwrap();
    assert_eq!(mask(&s).components[1].name, None);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(mask(&s).components[1].name.as_deref(), Some("Face"));
    assert!(s.execute("mask.component", &json!({"component": 9, "action": "invert"})).is_err());
    assert!(s.execute("mask.component", &json!({"component": 0, "action": "explode"})).is_err());
    // deleting the last component deletes the mask
    for _ in 0..3 {
        s.execute("mask.component", &json!({"id": id, "component": 0, "action": "delete"})).unwrap();
    }
    assert!(active_dev(&s).masks.is_empty());
    assert_eq!(s.active_mask, None);
}

#[test]
fn curve_reset_by_channel_and_whole() {
    let mut s = demo();
    let s_curve = [[0.0, 0.0], [0.25, 0.15], [0.75, 0.85], [1.0, 1.0]];
    for ch in ["master", "red", "green", "blue"] {
        s.execute("develop.curve", &json!({"channel": ch, "points": s_curve})).unwrap();
    }
    s.execute("develop.set", &json!({"control": "curve.shadows", "value": 30})).unwrap();
    s.execute("develop.set", &json!({"control": "curve.refineSaturation", "value": 50})).unwrap();
    // one channel
    s.execute("curve.reset", &json!({"channel": "red"})).unwrap();
    let c = active_dev(&s).curve;
    assert!(c.red.is_empty() && c.green.len() == 4 && c.master.len() == 4, "only red resets");
    assert_eq!(c.shadows, 30.0);
    // parametric only
    s.execute("curve.reset", &json!({"channel": "parametric"})).unwrap();
    let c = active_dev(&s).curve;
    assert_eq!(c.shadows, 0.0);
    assert_eq!(c.master.len(), 4, "point curves stay");
    // all point curves, then undo restores them in one step
    s.execute("curve.reset", &json!({"channel": "point"})).unwrap();
    let c = active_dev(&s).curve;
    assert!(c.master.is_empty() && c.green.is_empty() && c.blue.is_empty());
    assert_eq!(c.refine_saturation, 50.0);
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(active_dev(&s).curve.master.len(), 4);
    // everything (the default)
    s.execute("curve.reset", &json!({})).unwrap();
    assert_eq!(active_dev(&s).curve, lightcraft_develop::ToneCurve::default());
    assert!(s.execute("curve.reset", &json!({"channel": "alpha"})).is_err());
}

#[test]
fn ai_masks_without_the_model_explain_themselves() {
    let mut s = demo();
    let id = s.active().unwrap();
    // an Object mask that could never be computed is refused, not left empty
    let e = s.execute("mask.add", &json!({"kind": "object"})).unwrap_err().to_string();
    assert!(e.contains("Object Selection"), "{e}");
    assert!(!e.contains("invalid parameters"), "shown as is: {e}");
    assert!(s.develop_of(id).unwrap().masks.is_empty());
    // an empty Object component (as an older document may hold) still takes clicks
    let shape = lightcraft_develop::MaskShape::Object { hint: vec![], exclude: vec![], boxes: vec![], seg: None, detail: vec![], edge: 0.0 };
    let mut d = (*s.develop_of(id).unwrap()).clone();
    d.masks.push(lightcraft_develop::Mask {
        id: 1,
        components: vec![lightcraft_develop::MaskComponent { enabled: true, name: None, op: lightcraft_develop::MaskOp::Add, invert: false, shape }],
        ..Default::default()
    });
    s.set_develop(id, d, "test").unwrap();
    s.active_mask = Some(1);
    // clicks and descriptions need the model: an error that says what's missing, nothing changed
    let e = s.execute("mask.objectPoint", &json!({"x": 0.5, "y": 0.5})).unwrap_err().to_string();
    assert!(e.contains("Object Selection"), "{e}");
    let e = s.execute("mask.add", &json!({"kind": "prompt", "text": "sky"})).unwrap_err().to_string();
    assert!(e.contains("SAM 3") || e.contains("not available"), "{e}");
    let empty = std::env::temp_dir().join(format!("lc-no-sam2-{}", std::process::id()));
    s.quick_seg_dir = Some(empty.clone());
    let e = s.execute("mask.objectPoint", &json!({"x": 0.5, "y": 0.5})).unwrap_err().to_string();
    assert!(e.starts_with(crate::segment::NOT_INSTALLED), "says what is missing: {e}");
    assert_eq!(s.develop_of(id).unwrap().masks.len(), 1);
    // bad input is an error, not a crash
    assert!(s.execute("mask.objectPoint", &json!({"x": 1.5, "y": 0.5})).is_err());
    assert!(s.execute("mask.add", &json!({"kind": "prompt", "text": "  "})).is_err());
}

/// A People card's close-up is a square (in pixels) inside the photo, around the face, whatever the
/// face rectangle says: corners, oversized and degenerate rectangles never leave the frame or panic.
#[test]
fn face_job_crops_a_square_inside_the_photo() {
    use lightcraft_geom::Rect;
    let mut s = demo();
    let id = s.active().unwrap();
    let (w, h) = {
        let p = s.catalog.photo(id).unwrap();
        (f64::from(p.width), f64::from(p.height))
    };
    let faces = [
        Rect { x0: 0.40, y0: 0.30, x1: 0.50, y1: 0.45 },
        Rect { x0: 0.0, y0: 0.0, x1: 0.05, y1: 0.05 },
        Rect { x0: 0.95, y0: 0.95, x1: 1.0, y1: 1.0 },
        Rect { x0: -5.0, y0: -5.0, x1: 5.0, y1: 5.0 },
        Rect { x0: 0.5, y0: 0.5, x1: 0.5, y1: 0.5 },
        Rect { x0: f64::NAN, y0: 0.5, x1: 0.6, y1: f64::INFINITY },
    ];
    for face in faces {
        let job = s.face_job(id, face, 256).expect("a job for a photo in the library");
        let r = job.settings.crop.geometry.rect;
        assert!((0.0..=1.0).contains(&r.x0) && (0.0..=1.0).contains(&r.y0) && r.x1 <= 1.0 + 1e-9 && r.y1 <= 1.0 + 1e-9, "{face:?} → {r:?}");
        assert!(r.x1 > r.x0 && r.y1 > r.y0, "{face:?} → {r:?}");
        let (pw, ph) = ((r.x1 - r.x0) * w, (r.y1 - r.y0) * h);
        assert!((pw - ph).abs() < 1e-6 * w.max(h), "square in pixels: {face:?} → {pw} × {ph}");
        assert_eq!(job.settings.crop.geometry.angle, 0.0);
    }
    // a face around (0.45, 0.375) is centred in its crop (room to spare on every side)
    let r = s.face_job(id, faces[0], 256).unwrap().settings.crop.geometry.rect;
    assert!((((r.x0 + r.x1) / 2.0) - 0.45).abs() < 1e-9 && (((r.y0 + r.y1) / 2.0) - 0.375).abs() < 1e-9, "{r:?}");
    assert!(s.face_job(lightcraft_catalog::PhotoId(u64::MAX), faces[0], 256).is_none());
}

/// Regions are on the upright photo; after Rotate Right the close-up still frames the face: the box
/// is carried into the rotated frame the crop lives in, and the crop stays square in rotated pixels.
#[test]
fn face_job_follows_rotate_right() {
    use lightcraft_geom::Rect;
    let mut s = demo();
    let id = s.active().unwrap();
    let (w, h) = {
        let p = s.catalog.photo(id).unwrap();
        (f64::from(p.width), f64::from(p.height))
    };
    // a small face left of centre on the upright photo
    let face = Rect { x0: 0.30, y0: 0.45, x1: 0.35, y1: 0.50 };
    s.execute("photo.rotateRight", &json!({})).unwrap();
    let r = s.face_job(id, face, 256).unwrap().settings.crop.geometry.rect;
    // a quarter turn clockwise puts the left of the photo at the top: centre (0.325, 0.475) → (0.525, 0.325)
    assert!((((r.x0 + r.x1) / 2.0) - 0.525).abs() < 1e-9 && (((r.y0 + r.y1) / 2.0) - 0.325).abs() < 1e-9, "{r:?}");
    // the rotated photo is h × w pixels
    let (pw, ph) = ((r.x1 - r.x0) * h, (r.y1 - r.y0) * w);
    assert!((pw - ph).abs() < 1e-6 * w.max(h), "square in rotated pixels: {pw} × {ph}");
}

/// The film negative commands: the film base picker samples the (uncropped) rim, the automatic
/// estimates fill in the rest, each is one undo step and the result survives the settings JSON.
#[test]
fn negative_film_base_pick_and_auto() {
    use lightcraft_catalog::{Photo, PhotoId, Source};
    use lightcraft_develop::{FilmStock, Negative};
    let mut s = demo();
    let id = PhotoId(200);
    let (w, h) = (120, 80);
    let p = Photo::new(id, Source::File { path: "scan.tif".into() }, "scan.tif", "TIFF", w as u32, h as u32, "");
    s.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(p) }).unwrap();
    // a colour negative scan: the orange film base on the left 10 %, a denser image to the right
    let base = [0.8f32, 0.38, 0.17];
    let scan = li_raster::RgbFrame::from_fn(w, h, |x, y| if x < w / 10 { base } else { [0.3 - 0.002 * x as f32, 0.12 - 0.0005 * y as f32, 0.05] });
    s.media.insert(id, crate::SourceLevel::Thumb, std::sync::Arc::new(scan));
    s.execute("library.select", &json!({"ids": [200], "active": 200})).unwrap();
    assert!(!active_dev(&s).negative.enabled, "off until asked for");

    let r = s.execute("develop.negative.pickDmin", &json!({"x": 0.01, "y": 0.2, "w": 0.07, "h": 0.6})).unwrap();
    let d = active_dev(&s);
    assert!(d.negative.enabled, "picking the film base turns the conversion on");
    for (got, want) in d.negative.dmin.to_array().into_iter().zip(base) {
        assert!((got - want as f64).abs() < 2e-3, "{:?} vs {base:?}", d.negative.dmin);
    }
    assert_eq!(r["dmin"]["r"], json!(d.negative.dmin.r));
    // reversed corners are the same area; outside the photo is an error
    s.execute("develop.negative.pickDmin", &json!({"x": 0.08, "y": 0.8, "w": -0.07, "h": -0.6})).unwrap();
    assert!((active_dev(&s).negative.dmin.g - base[1] as f64).abs() < 2e-3);
    assert!(s.execute("develop.negative.pickDmin", &json!({"x": 3.0, "y": 3.0, "w": 0.1, "h": 0.1})).is_err());
    assert!(s.execute("develop.negative.pickDmin", &json!({"y": 0.5})).is_err(), "x is required");

    // automatic film range and print exposure from the image (the rim included: it is the thinnest)
    let before = active_dev(&s).negative;
    let r = s.execute("develop.negative.autoDmax", &json!({})).unwrap();
    let d = active_dev(&s).negative;
    assert!(d.d_max > 0.1 && d.d_max <= 6.0 && d.d_max != before.d_max, "{r}");
    assert!((-1.0..=1.0).contains(&d.offset));
    assert_eq!(d.dmin, before.dmin, "the film base is kept");
    s.execute("develop.negative.autoExposure", &json!({})).unwrap();
    let d = active_dev(&s).negative;
    assert!((-0.5..=0.5).contains(&d.black) && (0.5..=2.0).contains(&d.exposure), "{d:?}");
    // auto over an area, and all in one
    s.execute("develop.negative.auto", &json!({"x": 0.2, "y": 0.1, "w": 0.7, "h": 0.8})).unwrap();
    // each command is one undo step
    s.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(active_dev(&s).negative, d);
    // the conversion survives the settings JSON (catalog, XMP `lc:settings`)
    let dev = active_dev(&s);
    assert_eq!(lightcraft_develop::DevelopSettings::from_json(&dev.to_json()).unwrap(), dev);
    // B&W film: one grey base
    s.execute("develop.merge", &json!({"settings": {"negative": {"film": "bw"}}})).unwrap();
    s.execute("develop.negative.pickDmin", &json!({"x": 0.02, "y": 0.5, "w": 0.05, "h": 0.1})).unwrap();
    let n = active_dev(&s).negative;
    assert_eq!(n.film, FilmStock::Bw);
    assert!(n.dmin.r == n.dmin.g && n.dmin.g == n.dmin.b);
    // develop.reset turns it off again
    s.execute("develop.reset", &json!({})).unwrap();
    assert_eq!(active_dev(&s).negative, Negative::default());
}

#[test]
fn ds_finding_reset_restores_import_preset_look() {
    use lightcraft_catalog::{Op, Photo, PhotoId, Source};
    use lightcraft_develop::{DevelopSettings, Look};
    let mut s = Session::new();
    let mut p = Photo::new(PhotoId(900), Source::File { path: "synthetic.png".into() }, "Synthetic", "PNG", 16, 16, "");
    let baseline = DevelopSettings { look: Look::Camera, ..Default::default() };
    p.import_look = Some(std::sync::Arc::new(baseline.clone()));
    p.develop = std::sync::Arc::new(baseline);
    p.look = Look::Adobe;
    s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    s.execute("library.select", &json!({"ids":[900],"active":900})).unwrap();
    s.execute("develop.look", &json!({"look":"sigmoid"})).unwrap();
    s.execute("develop.reset", &json!({})).unwrap();
    assert_eq!(s.develop_of(PhotoId(900)).unwrap().look, Look::Camera);
}

#[test]
fn bugfix_develop_settings_transfer_recomputes_photo_bound_masks() {
    use lightcraft_develop::{Mask, MaskComponent, MaskOp, MaskShape, SegMask, SettingsGroup};
    let mut s = Session::with_demo();
    let ids = s.visible_cloned();
    let a = ids[0];
    let b = ids[1];
    let mut d = (*s.develop_of(a).unwrap()).clone();
    d.masks.push(Mask {
        name: "Subject".into(),
        components: vec![MaskComponent {
            enabled: true,
            name: None,
            op: MaskOp::Add,
            invert: false,
            shape: MaskShape::Subject { seg: Some(SegMask::from_logits(2, &[10., -10., 10., -10.])) },
        }],
        ..Default::default()
    });
    s.set_develop(a, d.clone(), "Source mask").unwrap();
    s.execute("library.select", &json!({"ids":[a.0,b.0],"active":a.0})).unwrap();
    s.execute("develop.sync", &json!({"groups":["masks"]})).unwrap();
    let check = |s: &Session| {
        let d = s.develop_of(b).unwrap();
        assert!(matches!(d.masks[0].components[0].shape, MaskShape::Subject { seg: None }));
    };
    check(&s);
    // An old clipboard and an old preset still contain cached source pixels.
    s.clipboard = Some(json!({"masks":d.masks}));
    s.copy_groups = vec![SettingsGroup::Masks];
    s.execute("develop.paste", &json!({"ids":[b.0]})).unwrap();
    check(&s);
    s.presets.push(lightcraft_develop::Preset {
        id: "legacy-ai".into(),
        name: "Legacy".into(),
        group: "User".into(),
        settings: json!({"masks":d.masks}),
        favorite: false,
        builtin: false,
    });
    s.execute("preset.apply", &json!({"id":"legacy-ai","ids":[b.0]})).unwrap();
    check(&s);
    s.auto_sync = true;
    d.masks[0].adjust.exposure = 1.;
    s.set_develop(a, d, "Mask edit").unwrap();
    check(&s);
}

/// A Heal or Remove spot whose size (from a sidecar, which isn't held to the slider's range) is far past the photo
/// made the render's radius infinite: its heal blur and the source it reads went with it, overflowing the blur's box
/// radii and the bilinear sampler. Such spots render, quickly, as a spot over the whole frame.
#[test]
fn oversized_spots_render() {
    use lightcraft_develop::{Spot, SpotMode};
    for size in [10.0, 1e30, f64::MAX, f64::INFINITY, f64::NAN] {
        for mode in [SpotMode::Heal, SpotMode::Remove, SpotMode::Clone] {
            let mut s = demo();
            let id = s.active().unwrap();
            let mut dd = (*s.develop_of(id).unwrap_or_default()).clone();
            dd.spots.push(Spot { mode, points: vec![lightcraft_geom::Point::new(0.5, 0.5)], size, ..Default::default() });
            s.set_develop(id, dd, "Remove").unwrap();
            let t = std::time::Instant::now();
            let r = s.render_now(id, 300, 200).unwrap();
            assert!(r.image.width >= 1 && r.image.height >= 1, "{size} {mode:?}");
            assert!(t.elapsed().as_secs_f64() < 60.0, "{size} {mode:?}: {:?}", t.elapsed());
        }
    }
}

#[test]
fn rating_rejects_fractional_values() {
    let mut s = demo();
    let id = s.active().unwrap();
    for bad in [5.9, -0.9, 0.5] {
        let err = s.execute("photo.rate", &json!({"rating": bad})).unwrap_err();
        assert!(matches!(&err, crate::EngineError::BadParams { cmd, .. } if cmd == "photo.rate"), "{bad}: {err}");
        assert_eq!(s.catalog.photo(id).unwrap().rating, 0, "{bad} changed the rating");
    }
    s.execute("photo.rate", &json!({"rating": 5.0})).unwrap();
    s.execute("photo.rate", &json!({"rating": 3})).unwrap();
    assert_eq!(s.catalog.photo(id).unwrap().rating, 3);
}

/// Work weighed with saturating maths can ask for `usize::MAX` bytes. Adding to that overflowed (a
/// panic with the gate's mutex held in a debug build, a wrapped count that let everything in for a
/// release one). The count is exact past `usize::MAX`: later work waits, whichever permit is
/// released first, and even on a gate whose limit is `usize::MAX`.
#[test]
fn work_gate_counts_past_usize_max_instead_of_overflowing() {
    use crate::memory::WorkGate;
    use std::sync::Arc;
    // a holder of one byte, on its own thread; still waiting 50 ms later
    let waiting = |g: &Arc<WorkGate>| {
        let g2 = g.clone();
        let t = std::thread::spawn(move || {
            let _b = g2.acquire(1);
            g2.usage().0
        });
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert!(!t.is_finished(), "the next holder waits");
        t
    };

    // the huge permit released first: the urgent one is still counted
    let g = Arc::new(WorkGate::new(100));
    let huge = g.acquire(usize::MAX);
    let urgent = g.acquire_urgent(101);
    assert_eq!(g.usage().0, usize::MAX, "reported saturated");
    drop(huge);
    assert_eq!(g.usage().0, 101);
    let t = waiting(&g);
    drop(urgent);
    assert_eq!(t.join().unwrap(), 1);
    assert_eq!(g.usage().0, 0);

    // the urgent permit released first
    let huge = g.acquire(usize::MAX);
    drop(g.acquire_urgent(1));
    assert_eq!(g.usage().0, usize::MAX);
    let t = waiting(&g);
    drop(huge);
    assert_eq!(t.join().unwrap(), 1);
    assert_eq!(g.usage().0, 0);

    // a gate without a practical limit is still full when it holds usize::MAX
    let g = Arc::new(WorkGate::new(usize::MAX));
    let huge = g.acquire(usize::MAX);
    let t = waiting(&g);
    drop(huge);
    assert_eq!(t.join().unwrap(), 1);
}

/// Past the shared dab budget a brush mask fails the render, rather than rendering a mask missing
/// its later (erase) strokes.
#[test]
fn an_over_budget_brush_mask_fails_the_render() {
    use lightcraft_develop::{BrushStroke, Mask, MaskComponent, MaskOp, MaskShape};
    use lightcraft_geom::Point;
    let mut s = demo();
    let id = s.active().unwrap();
    let far = BrushStroke { points: vec![Point::new(-4000.0, 0.5), Point::new(4000.0, 0.5)], size: 0.05, ..Default::default() };
    let brush = |strokes| Mask {
        components: vec![MaskComponent { enabled: true, name: None, op: MaskOp::Add, invert: false, shape: MaskShape::Brush { strokes } }],
        ..Default::default()
    };
    let mut d = active_dev(&s);
    d.masks = vec![brush(vec![far; 10])];
    s.set_develop(id, d.clone(), "Brush").unwrap();
    let e = s.render_now(id, 64, 64).err().expect("an over-budget brush mask is an error");
    assert!(e.contains("dabs"), "{e}");
    let near = BrushStroke { points: vec![Point::new(0.1, 0.1), Point::new(0.9, 0.9)], size: 0.05, ..Default::default() };
    d.masks = vec![brush(vec![near])];
    s.set_develop(id, d, "Brush").unwrap();
    assert!(s.render_now(id, 64, 64).is_ok());
}

/// Upright that finds nothing to correct says why instead of silently doing nothing.
#[test]
fn upright_says_why_it_found_nothing_to_correct() {
    let mut s = demo();
    let mut noted = 0;
    for id in s.visible().iter().copied().take(4).collect::<Vec<_>>() {
        s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
        let r = s.execute("geometry.upright", &json!({"mode": "vertical"})).unwrap();
        let identity = r["transform"] == serde_json::to_value(lightcraft_geom::Homography::IDENTITY).unwrap();
        match r["note"].as_str() {
            Some(note) => {
                noted += 1;
                assert!(note.starts_with("No vertical correction: "), "{note}");
            }
            None => assert!(!identity, "a vertical correction was found: {r}"),
        }
    }
    assert!(noted > 0, "the demo's natural scenes have no verticals to correct");
    let r = s.execute("geometry.upright", &json!({"mode": "off"})).unwrap();
    assert!(r["note"].is_null());
}
