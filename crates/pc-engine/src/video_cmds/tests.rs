use super::*;
use photocraft_doc::LayerId;
use serde_json::json;

fn session() -> Session {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 16, "height": 12})).unwrap();
    s
}

fn frames(s: &Session, id: LayerId) -> usize {
    s.active().unwrap().doc.layer(id).unwrap().video.as_ref().unwrap().frames.len()
}

#[test]
fn new_blank_insert_duplicate_delete_frames() {
    let mut s = session();
    let r = s.execute("layer.videoLayers.newBlankVideoLayer", json!({})).unwrap();
    let id = LayerId(r["layer"].as_u64().unwrap());
    assert!(s.active().unwrap().doc.layer(id).unwrap().video.is_some());
    assert!(s.active().unwrap().doc.timeline.is_some());
    let start = frames(&s, id);
    s.execute("layer.videoLayers.insertBlankFrame", json!({})).unwrap();
    assert_eq!(frames(&s, id), start + 1);
    s.execute("layer.videoLayers.duplicateFrame", json!({})).unwrap();
    assert_eq!(frames(&s, id), start + 2);
    s.execute("layer.videoLayers.deleteFrame", json!({})).unwrap();
    assert_eq!(frames(&s, id), start + 1);
    assert!(s.active().unwrap().doc.timeline.as_ref().unwrap().duration >= frames(&s, id));
}

/// Insert Blank Frame and Duplicate Frame refuse a frame past the timeline's limit and leave the
/// layer as it was.
#[test]
fn frame_growth_stops_at_the_frame_limit() {
    let mut s = session();
    let r = s.execute("layer.videoLayers.newBlankVideoLayer", json!({})).unwrap();
    let id = LayerId(r["layer"].as_u64().unwrap());
    let limit = crate::timeline_cmds::MAX_DURATION;
    s.edit("setup", |doc, _| {
        // Empty sparse frames keep a full stack small.
        let fmt = doc.pixel_format();
        doc.layer_mut(id).unwrap().video.as_mut().unwrap().frames = vec![blank_of(fmt); limit];
        Ok(())
    })
    .unwrap();
    for cmd in ["layer.videoLayers.insertBlankFrame", "layer.videoLayers.duplicateFrame"] {
        assert!(s.execute(cmd, json!({})).is_err(), "{cmd}");
        assert_eq!(frames(&s, id), limit, "{cmd}");
    }
}

#[test]
fn rasterize_drops_the_stack() {
    let mut s = session();
    s.execute("layer.videoLayers.newBlankVideoLayer", json!({})).unwrap();
    let r = s.execute("layer.videoLayers.rasterize", json!({})).unwrap();
    assert_eq!(r["rasterized"], true);
    let id = s.active().unwrap().active_layer.unwrap();
    assert!(s.active().unwrap().doc.layer(id).unwrap().video.is_none());
    assert!(matches!(s.active().unwrap().doc.layer(id).unwrap().content, LayerContent::Raster(_)));
}

#[test]
fn frame_ops_need_a_video_layer() {
    let mut s = session();
    assert!(s.execute("layer.videoLayers.insertBlankFrame", json!({})).is_err());
}

#[test]
fn scrub_keeps_content_a_raster() {
    let mut s = session();
    let r = s.execute("layer.videoLayers.newBlankVideoLayer", json!({})).unwrap();
    let id = LayerId(r["layer"].as_u64().unwrap());
    s.execute("layer.videoLayers.insertBlankFrame", json!({})).unwrap();
    s.execute("timeline.setFrame", json!({"frame": 1})).unwrap();
    assert!(matches!(s.active().unwrap().doc.layer(id).unwrap().content, LayerContent::Raster(_)));
}

fn write_png(path: &str, w: u32, h: u32, color: &str) {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": w, "height": h, "background": color})).unwrap();
    let bytes = photocraft_io::export(&s.active().unwrap().doc, "png", &photocraft_io::ExportOptions::default()).unwrap().bytes;
    std::fs::write(path, bytes).unwrap();
}

fn tmpdir(name: &str) -> String {
    let d = std::env::temp_dir().join(format!("pc-video-{}-{name}", std::process::id()));
    let _ = std::fs::create_dir_all(&d);
    d.to_string_lossy().into_owned()
}

#[test]
fn new_video_layer_from_image_sequence() {
    let dir = tmpdir("seq");
    write_png(&format!("{dir}/f01.png"), 16, 12, "#ff0000");
    write_png(&format!("{dir}/f02.png"), 16, 12, "#00ff00");
    write_png(&format!("{dir}/f03.png"), 16, 12, "#0000ff");
    let mut s = session();
    let r = s.execute("layer.videoLayers.newVideoLayerFromFile", json!({"path": dir})).unwrap();
    assert_eq!(r["frames"], 3);
    let id = LayerId(r["layer"].as_u64().unwrap());
    assert_eq!(frames(&s, id), 3);
    assert!(s.active().unwrap().doc.timeline.as_ref().unwrap().duration >= 3);
}

/// Interpret Footage and New Video Layer from File reject an fps that isn't a finite number in
/// `(0, MAX_FPS]` and keep the layer as it was. 1e39 used to become an infinite rate the next
/// `.pcraft` save refused.
#[test]
fn an_invalid_frame_rate_is_an_error_and_changes_nothing() {
    let mut s = session();
    let id = LayerId(s.execute("layer.videoLayers.newBlankVideoLayer", json!({})).unwrap()["layer"].as_u64().unwrap());
    let fps = |s: &Session| s.active().unwrap().doc.layer(id).unwrap().video.as_ref().unwrap().fps;
    assert_eq!(fps(&s), 30.0);
    for bad in [json!(0), json!(-1), json!(1e39), json!("x")] {
        assert!(s.execute("layer.videoLayers.interpretFootage", json!({"fps": bad})).is_err(), "fps {bad}");
        assert_eq!(fps(&s), 30.0, "fps {bad}");
    }
    s.execute("layer.videoLayers.interpretFootage", json!({"fps": 24})).unwrap();
    assert_eq!(fps(&s), 24.0);

    let dir = tmpdir("badfps");
    let path = format!("{dir}/f01.png");
    write_png(&path, 16, 12, "#ff0000");
    let layers = s.active().unwrap().doc.layer_count();
    for bad in [json!(0), json!(-1), json!(1e39), json!("x")] {
        assert!(s.execute("layer.videoLayers.newVideoLayerFromFile", json!({"path": path, "fps": bad})).is_err(), "fps {bad}");
        assert_eq!(s.active().unwrap().doc.layer_count(), layers, "fps {bad}");
    }
}

#[test]
fn frames_to_layers_and_render_video() {
    let dir = tmpdir("ftl");
    write_png(&format!("{dir}/a.png"), 10, 8, "#112233");
    write_png(&format!("{dir}/b.png"), 10, 8, "#445566");
    let mut s = session();
    let r = s.execute("file.import.videoFramesToLayers", json!({"path": dir})).unwrap();
    assert_eq!(r["layers"], 2);
    // Build a 2-frame video layer and render.
    let v = s.execute("layer.videoLayers.newVideoLayerFromFile", json!({"path": dir})).unwrap();
    assert_eq!(v["frames"], 2);
    let out = tmpdir("render");
    let rr = s.execute("file.export.renderVideo", json!({"dir": out, "format": "png"})).unwrap();
    assert!(rr["frames"].as_u64().unwrap() >= 2);
    assert!(std::path::Path::new(&out).exists());
}

#[test]
fn render_video_to_animated_gif() {
    let dir = tmpdir("gifsrc");
    write_png(&format!("{dir}/a.png"), 10, 8, "#ff0000");
    write_png(&format!("{dir}/b.png"), 10, 8, "#00ff00");
    write_png(&format!("{dir}/c.png"), 10, 8, "#0000ff");
    let mut s = session();
    s.execute("layer.videoLayers.newVideoLayerFromFile", json!({"path": dir})).unwrap();
    let out = tmpdir("gifout");
    let r = s.execute("file.export.renderVideo", json!({"dir": out, "format": "gif"})).unwrap();
    assert_eq!(r["frames"], 3);
    let gif = std::fs::read(r["file"].as_str().unwrap()).unwrap();
    assert_eq!(&gif[..6], b"GIF89a");
    assert_eq!(gif.iter().filter(|&&b| b == 0x2C).count(), 3); // 3 frames
}

#[test]
fn inspect_reports_video_layer() {
    let dir = tmpdir("vinsp");
    write_png(&format!("{dir}/a.png"), 6, 4, "#ff0000");
    write_png(&format!("{dir}/b.png"), 6, 4, "#00ff00");
    let mut s = session();
    s.execute("layer.videoLayers.newVideoLayerFromFile", json!({"path": dir})).unwrap();
    let r = s.execute("document.inspect", json!({})).unwrap();
    // Find any layer node carrying a "video" block.
    fn find_video(v: &serde_json::Value) -> Option<serde_json::Value> {
        if let Some(vid) = v.get("video") {
            return Some(vid.clone());
        }
        v.get("children").and_then(|c| c.as_array()).and_then(|a| a.iter().find_map(find_video))
    }
    let layers = r["layers"].as_array().expect("layers array");
    let vid = layers.iter().find_map(find_video).expect("a video layer is reported");
    assert_eq!(vid["frames"], 2);
    assert_eq!(vid["source"]["file"].as_str(), Some(dir.as_str()));
}

#[test]
fn render_video_rejects_a_loaded_timeline_past_the_frame_cap() {
    let mut s = session();
    let mut doc = (*s.active().unwrap().doc).clone();
    doc.timeline = Some(Timeline::new(usize::MAX, 30.0));
    {
        let st = s.active_mut().unwrap();
        st.doc = std::sync::Arc::new(doc);
        st.revision += 1;
    }
    let err = s.execute("file.export.renderVideo", json!({"dir": tmpdir("overlong"), "format": "gif"})).unwrap_err();
    assert!(err.to_string().contains("limited to"), "{err}");
}

#[test]
fn render_video_rejects_gif_frames_too_large_to_stage() {
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 9000, "height": 8000})).unwrap();
    let err = s.execute("file.export.renderVideo", json!({"dir": tmpdir("large-gif"), "format": "gif"})).unwrap_err();
    assert!(err.to_string().contains("too large"), "{err}");
}

#[test]
fn render_video_names_frames_after_the_leaf_of_the_document_name() {
    let out = tmpdir("safe-name");
    for (i, name) in ["../../outside.png", "C:\\Users\\x\\clip.v2.gif", "..", "../..", "", "/", "a/.."].into_iter().enumerate() {
        let mut s = session();
        s.edit("name", |doc, _| {
            doc.name = name.into();
            Ok(())
        })
        .unwrap();
        let r = s.execute("file.export.renderVideo", json!({"dir": out, "format": "png"})).unwrap();
        assert_eq!(r["frames"], 1);
        let expected = format!("{out}/{}_0000.png", safe_stem(name));
        assert!(std::path::Path::new(&expected).is_file(), "case {i}: {expected}");
        assert_eq!(std::path::Path::new(&expected).parent(), Some(std::path::Path::new(&out)));
    }
    assert_eq!(safe_stem("../../outside/clip.png"), "clip");
    assert_eq!(safe_stem("C:\\Users\\x\\clip.v2.gif"), "clip.v2");
}

#[test]
fn footage_budget_counts_tiles_and_empty_frames() {
    let fmt = session().active().unwrap().doc.pixel_format();
    let mut surface = Surface::new(fmt);
    surface.fill_rect(photocraft_geom::Rect::new(0, 0, 1, 1), &[1.0; 4]);
    let mut frames = Vec::new();
    let mut bytes = MAX_FOOTAGE_BYTES;
    assert!(keep_frame(&mut frames, surface.clone(), &mut bytes).unwrap_err().to_string().contains("MiB"));
    assert!(frames.is_empty());
    bytes = 0;
    keep_frame(&mut frames, surface, &mut bytes).unwrap();
    assert_eq!(bytes, u64::from(photocraft_geom::TILE_SIZE.unsigned_abs()).pow(2) * fmt.bytes_per_pixel() as u64);
    frames.resize(crate::timeline_cmds::MAX_DURATION, Surface::new(fmt));
    assert!(keep_frame(&mut frames, Surface::new(fmt), &mut bytes).unwrap_err().to_string().contains("frames"));
}

#[cfg(target_os = "linux")]
#[test]
fn footage_refuses_kernel_paths_before_decoding() {
    let error = load_frames("/proc/version", session().active().unwrap().doc.pixel_format()).unwrap_err().to_string();
    assert!(error.contains("input paths are unavailable"), "{error}");
}

#[test]
fn restricted_video_psds_embed_no_linked_image() {
    let dir = tmpdir("gated-video");
    let mut s = session();
    let png = photocraft_io::export(&s.active().unwrap().doc, "png", &Default::default()).unwrap().bytes;
    let outside = format!("{dir}/outside.png");
    std::fs::write(&outside, &png).unwrap();
    s.execute("file.placeLinked", json!({"path": outside})).unwrap();
    let out = format!("{dir}/out");
    let save = |s: &mut Session| {
        s.execute("file.export.renderVideo", json!({"dir": out, "format": "psd"})).unwrap();
        let name = safe_stem(&s.active().unwrap().doc.name);
        std::fs::read(format!("{out}/{name}_0000.psd")).unwrap()
    };
    let contains = |bytes: &[u8]| bytes.windows(png.len()).any(|w| w == png);
    assert!(contains(&save(&mut s)));
    s.authorize = Some(|_, _| Ok(()));
    assert!(!contains(&save(&mut s)));
}

#[test]
fn render_video_rejects_a_gif_whose_frames_together_are_too_large() {
    // Each 4000 x 4000 frame is under the per-frame cap, but 100,000 of them would stage ~1.6 TB.
    let mut s = Session::new();
    s.execute("file.new", json!({"width": 4000, "height": 4000})).unwrap();
    s.execute("timeline.create", json!({"duration": 100_000, "fps": 30})).unwrap();
    let err = s.execute("file.export.renderVideo", json!({"dir": tmpdir("many-gif"), "format": "gif"})).unwrap_err();
    assert!(err.to_string().contains("staged in total"), "{err}");
}
