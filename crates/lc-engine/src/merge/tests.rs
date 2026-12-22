use super::*;

fn batch_fixture() -> BatchMergeJob {
    oriented_batch_fixture(|_| lightcraft_geom::Orientation::Normal)
}

fn oriented_batch_fixture(orientation: impl Fn(usize) -> lightcraft_geom::Orientation) -> BatchMergeJob {
    let evs = [-2.0, 0.0, 2.0, -2.0, 0.0, 2.0, 0.0];
    let mut bytes = std::collections::HashMap::new();
    for (i, ev) in evs.into_iter().enumerate() {
        let image = RgbFrame::from_fn(48, 32, |x, y| {
            let signal = (0.04 + 0.002 * x as f32 + 0.001 * y as f32) * 2f32.powf(ev);
            [signal, signal * 0.9, signal * 0.8]
        });
        let color = Frame::from_linear_rec2020(image.clone(), None).color;
        let metadata = lightcraft_meta::Metadata {
            exposure_time: Some(2f64.powf(ev as f64) / 125.0),
            f_number: Some(8.0),
            iso: Some(100),
            ..Default::default()
        };
        let dng =
            lightcraft_merge::write_linear_dng(&image, &color, orientation(i), &metadata, 0.0, lightcraft_merge::DngSamples::Float, None).unwrap();
        bytes.insert(format!("frame{i}.dng"), dng);
    }
    BatchMergeJob {
        source: MergeJob {
            kind: MergeKind::Hdr { hdr: HdrOptions { align: false, deghost: Deghost::None } },
            finish: MergeFinish::default(),
            sources: (0..7).map(|i| (PhotoId(i + 1), format!("frame{i}.dng"))).collect(),
            preview: None,
            read: Arc::new(move |path| bytes.get(path).cloned().ok_or_else(|| format!("missing {path}"))),
        },
        captured: [0, 1, 2, 20, 21, 22, 50].into_iter().map(|s| Some(format!("2026-10-14T12:00:{s:02}"))).collect(),
        brackets: lightcraft_merge::brackets::BracketOptions::default(),
    }
}

#[test]
fn batch_detects_and_streams_float_dngs() {
    let batch = batch_fixture();
    let mut delivered = Vec::new();
    let progress = std::sync::Mutex::new(Vec::new());
    let summary = batch
        .run(
            &|fraction, _| {
                progress.lock().unwrap().push(fraction);
                true
            },
            &mut |job, output| {
                let raw = lightcraft_raw::probe_info(&output.dng).map_err(err)?;
                assert_eq!(raw.bits, 32, "library HDR output must use full float samples");
                assert_eq!(raw.developed_size(), (48, 32));
                delivered.push(job.sources.iter().map(|(id, _)| *id).collect::<Vec<_>>());
                Ok(())
            },
        )
        .unwrap();
    assert_eq!((summary.groups, summary.completed), (2, 2));
    assert_eq!(summary.skipped, vec![PhotoId(7)]);
    assert!(summary.failed.is_empty());
    assert_eq!(delivered, vec![vec![PhotoId(1), PhotoId(2), PhotoId(3)], vec![PhotoId(4), PhotoId(5), PhotoId(6)]]);
    let fractions = progress.lock().unwrap();
    assert!(fractions.windows(2).all(|pair| pair[0] <= pair[1]), "{fractions:?}");
    assert_eq!(fractions.last(), Some(&1.0));
}

#[test]
fn batch_groups_brackets_whose_orientation_tag_changed_mid_set() {
    let batch = oriented_batch_fixture(|i| if i == 1 { lightcraft_geom::Orientation::Rotate90 } else { lightcraft_geom::Orientation::Normal });
    let jobs = batch.detect(&|_, _| true).unwrap();
    let groups: Vec<Vec<PhotoId>> = jobs.iter().map(|job| job.sources.iter().map(|(id, _)| *id).collect()).collect();
    assert_eq!(groups, vec![vec![PhotoId(1), PhotoId(2), PhotoId(3)], vec![PhotoId(4), PhotoId(5), PhotoId(6)]]);
    let output = jobs[0].run(&|_, _| true).unwrap();
    let merged = lightcraft_raw::probe_info(&output.dng).unwrap();
    assert_eq!((merged.developed_size(), merged.orientation), ((48, 32), lightcraft_geom::Orientation::Normal));
}

#[test]
fn bracket_size_is_detected_from_the_photos_headers() {
    let source = batch_fixture().source;
    let exposures: Vec<_> = source.sources[..6].iter().map(|(_, path)| header_exposure(path, &(source.read)(path).unwrap()).unwrap()).collect();
    // log2(t · ISO / N²) at 1/125 s, ISO 100, f/8, shifted by each frame's bracket step
    for (exposure, step) in exposures.iter().zip([-2.0, 0.0, 2.0, -2.0, 0.0, 2.0]) {
        assert!((exposure.unwrap() - step + 6.3219).abs() < 0.01, "{exposure:?} at {step}");
    }
    assert_eq!(detect_bracket(&exposures), Some(3));
}

#[test]
fn batch_cancels_before_delivering_and_checks_memory_overflow() {
    let batch = batch_fixture();
    let mut delivered = false;
    let result = batch.run(&|fraction, _| fraction < 0.2, &mut |_, _| {
        delivered = true;
        Ok(())
    });
    assert!(matches!(result, Err(error) if error == "cancelled"));
    assert!(!delivered);
    assert!(hdr_memory_bytes(usize::MAX, usize::MAX, 3, 1).is_err());
    assert!(hdr_memory_bytes(48, 32, 1, 1).is_err());
    assert!(hdr_memory_bytes(48, 32, 3, 1).unwrap() > (48 * 32 * 3 * 4) as u64);
}

#[test]
fn library_hdr_command_roundtrip_float_precision_and_timing() {
    let fixture = batch_fixture();
    let dir = std::env::current_dir().unwrap().join("target").join(format!("library-command-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let paths: Vec<_> = fixture
        .source
        .sources
        .iter()
        .take(3)
        .map(|(_, name)| {
            let path = dir.join(name);
            std::fs::write(&path, (fixture.source.read)(name).unwrap()).unwrap();
            path.to_string_lossy().into_owned()
        })
        .collect();
    let mut session = Session::new().with_fs();
    let imported = session.execute("library.import", &json!({"paths": paths})).unwrap();
    let ids = imported["imported"].as_array().unwrap().clone();
    let start = std::time::Instant::now();
    let result = session.execute("merge.hdr", &json!({"ids": ids, "align": false, "autoSettings": false})).unwrap();
    eprintln!(
        "library_hdr_command_cpu_ms={:.3} (48x32, three sources; command decode+merge+float DNG write+catalog import)",
        start.elapsed().as_secs_f64() * 1000.0
    );
    let path = result["path"].as_str().unwrap();
    assert_eq!(lightcraft_raw::probe_info(&std::fs::read(path).unwrap()).unwrap().bits, 32);
    assert_eq!(session.catalog.photos().count(), 4);
    assert!(std::path::Path::new(path).starts_with(&dir));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn prepared_output_cleanup_and_catalog_attachment() {
    let fixture = batch_fixture();
    let dir = std::env::current_dir().unwrap().join("target").join(format!("prepared-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut job = fixture.source;
    job.sources.truncate(3);
    // Source reads remain in memory; only new generated outputs use target/.
    job.sources[0].1 = dir.join("source.dng").to_string_lossy().into_owned();
    let image = RgbFrame::from_fn(48, 32, |x, y| [0.03 + x as f32 * 0.004, 0.03 + y as f32 * 0.003, 0.07]);
    let color = Frame::from_linear_rec2020(image.clone(), None).color;
    let dng = lightcraft_merge::write_linear_dng(
        &image,
        &color,
        lightcraft_geom::Orientation::Normal,
        &lightcraft_meta::Metadata::default(),
        0.0,
        lightcraft_merge::DngSamples::Float,
        None,
    )
    .unwrap();
    let output = || MergeOutput { dng: dng.clone(), preview: None, crop: None, info: json!({}) };
    let abandoned = job.prepare_output(output()).unwrap();
    let abandoned_path = abandoned.path().to_string();
    assert!(std::path::Path::new(&abandoned_path).exists());
    drop(abandoned);
    assert!(!std::path::Path::new(&abandoned_path).exists(), "cancelled/stale result should be removed");
    let replaced = job.prepare_output(output()).unwrap();
    let replaced_path = replaced.path().to_string();
    std::fs::write(&replaced_path, b"user replacement").unwrap();
    drop(replaced);
    assert_eq!(std::fs::read(&replaced_path).unwrap(), b"user replacement", "cleanup must preserve an output replaced by the owner");
    job.finish.auto_settings = true;
    let start = std::time::Instant::now();
    let accepted = job.prepare_output(output()).unwrap();
    eprintln!("prepare_output_cpu_ms={:.3} (48x32 float DNG write+probe+Auto)", start.elapsed().as_secs_f64() * 1000.0);
    assert!(accepted.auto.is_some());
    assert!(accepted.probe.is_some());
    let mut session = Session::new().with_fs();
    let result = session.finish_prepared_merge(&job, accepted).unwrap();
    assert_eq!(session.catalog.photos().count(), 1);
    let path = result["path"].as_str().unwrap();
    assert!(std::path::Path::new(path).exists(), "accepted output must survive ownership guard drop");
    assert!(session.develop_of(PhotoId(result["id"].as_u64().unwrap())).is_some());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn merged_highlights_clipped_in_every_input_develop_neutral() {
    // Camera RGB before white balance: a window clipped on the sensor in every input.
    let window = |x: usize, y: usize| (16..32).contains(&x) && (8..24).contains(&y);
    let image = RgbFrame::from_fn(48, 32, |x, y| if window(x, y) { [1.0; 3] } else { [0.1 + 0.004 * x as f32, 0.2, 0.15] });
    let color = lightcraft_merge::FrameColor::Camera(Box::new(lightcraft_raw::ColorData {
        illuminant: [21, 0],
        color_matrix: [Some(li_color::Mat3::IDENTITY), None],
        as_shot_neutral: Some([0.5, 1.0, 2.0 / 3.0]),
        ..Default::default()
    }));
    let dng = lightcraft_merge::write_linear_dng(
        &image,
        &color,
        lightcraft_geom::Orientation::Normal,
        &lightcraft_meta::Metadata::default(),
        0.0,
        lightcraft_merge::DngSamples::Float,
        Some(1.0),
    )
    .unwrap();
    let (source, _) = crate::files::load_bytes(&dng, 48).unwrap();
    for (x, y) in [(20, 12), (24, 16), (28, 20)] {
        let p = source.get(x, y);
        assert!((p[0] - p[1]).abs() < 0.02 * p[1] && (p[2] - p[1]).abs() < 0.02 * p[1], "window at {x},{y} develops tinted: {p:?}");
    }
}

#[test]
fn previews_and_auto_settings_decode_merged_dngs_with_the_raw_processing_they_render_with() {
    // green clipped on the sensor in a window, so the highlight modes rebuild it differently
    let window = |x: usize, y: usize| (16..32).contains(&x) && (8..24).contains(&y);
    let image = RgbFrame::from_fn(48, 32, |x, y| if window(x, y) { [0.8, 1.0, 0.9] } else { [0.15 + 0.004 * x as f32, 0.3, 0.2] });
    let color = lightcraft_merge::FrameColor::Camera(Box::new(lightcraft_raw::ColorData {
        illuminant: [21, 0],
        color_matrix: [Some(li_color::Mat3::IDENTITY), None],
        as_shot_neutral: Some([0.5, 1.0, 2.0 / 3.0]),
        ..Default::default()
    }));
    let dng = lightcraft_merge::write_linear_dng(
        &image,
        &color,
        lightcraft_geom::Orientation::Normal,
        &lightcraft_meta::Metadata::default(),
        0.0,
        lightcraft_merge::DngSamples::Float,
        Some(1.0),
    )
    .unwrap();
    assert_eq!(merged_raw_options().highlights, DevelopSettings::for_raw(0.0, 0.0).raw.highlights);
    let library = |opts: &crate::files::RawOptions, auto: bool| {
        let (src, info) = crate::files::load_bytes_with(&dng, 48, opts).unwrap();
        let mut s = DevelopSettings::for_raw(info.as_shot_temp, info.as_shot_tint);
        if auto {
            apply_auto(&mut s, &src, &info);
        }
        let req = RenderRequest { quality: Quality::Full, apply_crop: false, ..RenderRequest::fit(48, 48) };
        (lightcraft_pipeline::render(&src, &info, &s, &req).image.data, s)
    };
    for auto in [false, true] {
        let preview = render_preview(&dng, 48, auto, None, None).unwrap();
        assert!(preview.data == library(&merged_raw_options(), auto).0, "preview (Auto {auto}) differs from the Library's render");
        assert!(preview.data != library(&Default::default(), auto).0, "the decoder's base mode renders the window alike");
    }

    let dir = std::env::current_dir().unwrap().join("target").join(format!("merge-auto-decode-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut job = batch_fixture().source;
    job.sources[0].1 = dir.join("source.dng").to_string_lossy().into_owned();
    job.finish.auto_settings = true;
    let prepared = job.prepare_output(MergeOutput { dng: dng.clone(), preview: None, crop: None, info: json!({}) }).unwrap();
    assert!(prepared.auto.as_ref() == Some(&library(&merged_raw_options(), true).1), "Auto Settings measured on another decode");
    drop(prepared);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn merged_dngs_measure_their_own_noise_instead_of_the_camera_table() {
    let metadata = lightcraft_meta::Metadata { make: Some("SONY".into()), model: Some("ILCE-1".into()), iso: Some(100), ..Default::default() };
    let color = lightcraft_raw::ColorData { illuminant: [21, 0], color_matrix: [Some(li_color::Mat3::IDENTITY), None], ..Default::default() };
    let (w, h) = (64, 48);
    let mosaic = lightcraft_raw::RawImage {
        format: lightcraft_raw::RawFormat::Dng,
        width: w,
        height: h,
        cpp: 1,
        data: lightcraft_raw::RawData::U16((0..w * h).map(|i| 1000 + (i % w) as u16 * 40).collect()),
        cfa: lightcraft_raw::Cfa::bayer("RGGB"),
        bits: 14,
        black: lightcraft_raw::BlackLevel::uniform(512.0),
        white: vec![16383.0],
        active_area: lightcraft_raw::Rect::new(0, 0, w, h),
        crop: lightcraft_raw::Rect::new(0, 0, w, h),
        orientation: lightcraft_geom::Orientation::Normal,
        color: color.clone(),
        wb_multipliers: None,
        linearized: false,
        vendor_lens: None,
        opcodes: Default::default(),
        metadata: metadata.clone(),
    };
    let sensor = lightcraft_raw::write_dng(&mosaic, &lightcraft_raw::DngWriteOptions::default()).unwrap();
    // Matrix Only: the decode does not depend on which Adobe DCPs are installed (macOS, Windows).
    let matrix = crate::files::RawOptions { camera_profile: crate::dcp_profiles::selection_key("matrix"), ..Default::default() };
    assert!(crate::files::load_bytes_with(&sensor, 48, &matrix).unwrap().1.camera_noise.is_some(), "the camera has a noise table");
    let image = RgbFrame::from_fn(w, h, |x, _| [0.05 + 0.01 * x as f32; 3]);
    let merged = lightcraft_merge::write_linear_dng(
        &image,
        &lightcraft_merge::FrameColor::Camera(Box::new(color)),
        lightcraft_geom::Orientation::Normal,
        &metadata,
        0.0,
        lightcraft_merge::DngSamples::Float,
        Some(4.0),
    )
    .unwrap();
    assert!(crate::files::load_bytes_with(&merged, 48, &matrix).unwrap().1.camera_noise.is_none());
}

#[test]
fn panorama_inputs_are_corrected_for_their_embedded_vignetting() {
    let metadata = lightcraft_meta::Metadata {
        make: Some("SONY".into()),
        model: Some("ILCE-1".into()),
        sony: Some(lightcraft_meta::SonyMetadata {
            lens_correction: Some(lightcraft_meta::SonyLensCorrection {
                distortion: vec![0; 3],
                ca_red: vec![0; 3],
                ca_blue: vec![0; 3],
                vignetting: vec![0, 32, 6144],
            }),
            ..Default::default()
        }),
        ..Default::default()
    };
    let color = lightcraft_merge::FrameColor::Camera(Box::new(lightcraft_raw::ColorData {
        illuminant: [21, 0],
        color_matrix: [Some(li_color::Mat3::IDENTITY), None],
        ..Default::default()
    }));
    let (w, h) = (96, 64);
    let write = |image: &RgbFrame| {
        lightcraft_merge::write_linear_dng(
            image,
            &color,
            lightcraft_geom::Orientation::Normal,
            &metadata,
            0.0,
            lightcraft_merge::DngSamples::Float,
            Some(1.0),
        )
        .unwrap()
    };
    let lens = crate::files::embedded_lens(&lightcraft_raw::probe_info(&write(&RgbFrame::filled(w, h, [0.4; 3]))).unwrap()).unwrap();
    let mut warp = lightcraft_pipeline::optics::Warp::identity(w as f64, h as f64);
    warp.lens = Some(lens);
    warp.lens_vig = 1.0;
    // A flat wall with a blown window, photographed through the lens: falloff as the embedded
    // curve describes it.
    let window = |x: usize, y: usize| (60..76).contains(&x) && (40..52).contains(&y);
    let shot = RgbFrame::from_fn(w, h, |x, y| {
        if window(x, y) { [1.0; 3] } else { [0.4 / warp.gain(lightcraft_geom::Point::new(x as f64 + 0.5, y as f64 + 0.5)); 3] }
    });
    assert!(shot.get(0, 0)[1] < 0.9 * shot.get(w / 2, h / 2)[1], "the fixture must vignette");
    let bytes = write(&shot);
    let job = MergeJob {
        kind: MergeKind::Panorama { pano: PanoOptions::default() },
        finish: MergeFinish::default(),
        sources: vec![(PhotoId(1), "a.dng".into())],
        preview: None,
        read: Arc::new(move |_| Ok(bytes.clone())),
    };
    let frame = job.load(true, true, &|_, _| true, (0.0, 1.0)).unwrap().remove(0);
    for (x, y) in [(0, 0), (w - 1, 0), (w / 2, h / 2), (10, h - 1)] {
        let v = frame.image.get(x, y)[1];
        assert!((v - 0.4).abs() < 0.004, "({x},{y}) = {v}");
    }
    assert!(frame.image.get(68, 46).iter().all(|v| *v == frame.clip), "the window stays clipped: {:?}", frame.image.get(68, 46));
    assert!(frame.metadata.lens_corrections_baked);
}

/// The frame count is known before any photo is read, so a stitch the cap refuses costs no decoding.
#[test]
fn panoramas_over_the_frame_cap_are_refused_before_reading_any_photo() {
    let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let job = |kind: MergeKind, photos: u64| {
        let reads = Arc::clone(&reads);
        MergeJob {
            kind,
            finish: MergeFinish::default(),
            sources: (0..photos).map(|i| (PhotoId(i), format!("{i}.dng"))).collect(),
            preview: None,
            read: Arc::new(move |_| {
                reads.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                Err("no such photo".into())
            }),
        }
    };
    let frames = lightcraft_merge::pano::MAX_FRAMES as u64 + 1;
    let panorama = job(MergeKind::Panorama { pano: PanoOptions::default() }, frames);
    let brackets = job(MergeKind::HdrPanorama { hdr: HdrOptions::default(), pano: PanoOptions::default(), bracket: 2 }, frames * 2);
    for merge in [panorama, brackets] {
        let error = merge.run(&|_, _| true).err().unwrap_or_default();
        assert!(error.contains("refused"), "{error}");
    }
    assert_eq!(reads.load(std::sync::atomic::Ordering::Relaxed), 0);
}

/// A cap below 0.1 MP, the smallest the stitch keeps, is refused, not exceeded.
#[test]
fn a_max_megapixels_below_the_stitch_minimum_is_refused() {
    let cap = |p: Value| match parse("merge.panorama", &p).map(|(kind, _)| kind) {
        Ok(MergeKind::Panorama { pano }) => Ok(pano.max_megapixels),
        Ok(_) => Err("not a panorama".to_owned()),
        Err(e) => Err(e.to_string()),
    };
    let refused = cap(json!({"maxMegapixels": 0.05})).unwrap_err();
    assert!(refused.contains("maxMegapixels") && refused.contains("0.1 MP"), "{refused}");
    assert_eq!(cap(json!({"maxMegapixels": 0.1})), Ok(0.1));
    assert_eq!(cap(json!({"maxMegapixels": 24.0})), Ok(24.0));
    assert_eq!(cap(json!({})), Ok(40.0), "missing: the default");
    assert_eq!(cap(json!({"maxMegapixels": 0})), Ok(40.0), "0: the default");
}

#[test]
fn panorama_lens_corrections_read_only_from_inside_the_photo() {
    // Pincushion (a tele zoom), barrel (a wide angle) and a moustache, with lateral CA: the
    // corrected frame is stitched edge to edge, so no pixel may come from beyond the frame.
    let (w, h) = (96, 64);
    for distortion in [vec![0, 150, 600], vec![0, -150, -600], vec![0, -300, 200]] {
        let metadata = lightcraft_meta::Metadata {
            make: Some("SONY".into()),
            model: Some("ILCE-1".into()),
            sony: Some(lightcraft_meta::SonyMetadata {
                lens_correction: Some(lightcraft_meta::SonyLensCorrection {
                    distortion: distortion.clone(),
                    ca_red: vec![0, 2000, 6000],
                    ca_blue: vec![0, -2000, -6000],
                    vignetting: vec![0; 3],
                }),
                ..Default::default()
            }),
            ..Default::default()
        };
        let color = lightcraft_merge::FrameColor::Camera(Box::new(lightcraft_raw::ColorData {
            illuminant: [21, 0],
            color_matrix: [Some(li_color::Mat3::IDENTITY), None],
            ..Default::default()
        }));
        let image = RgbFrame::filled(w, h, [0.4; 3]);
        let bytes = lightcraft_merge::write_linear_dng(
            &image,
            &color,
            lightcraft_geom::Orientation::Normal,
            &metadata,
            0.0,
            lightcraft_merge::DngSamples::Float,
            Some(1.0),
        )
        .unwrap();
        let warp = panorama_lens_warp(&lightcraft_raw::probe_info(&bytes).unwrap(), w, h).unwrap();
        let mut moved = 0.0f64;
        for y in 0..h {
            for x in 0..w {
                let at = lightcraft_geom::Point::new(x as f64 + 0.5, y as f64 + 0.5);
                for c in 0..3 {
                    let from = warp.to_source(at, c);
                    moved = moved.max(from.dist(at));
                    let inside = (-0.01..=w as f64 + 0.01).contains(&from.x) && (-0.01..=h as f64 + 0.01).contains(&from.y);
                    assert!(inside, "{distortion:?}: ({x},{y}) channel {c} reads {from:?}");
                }
            }
        }
        assert!(moved > 0.5, "{distortion:?}: the fixture must correct something ({moved} px)");
    }
}

#[test]
fn merged_dngs_keep_the_sources_capture_offset_and_milliseconds() {
    let captured = lightcraft_meta::DateTime::parse_iso("2026-10-14T12:00:01.250-04:00");
    let files: Vec<Vec<u8>> = [-1.0f32, 1.0]
        .into_iter()
        .map(|ev| {
            let image = RgbFrame::from_fn(48, 32, |x, y| [(0.05 + 0.003 * x as f32 + 0.001 * y as f32) * 2f32.powf(ev); 3]);
            let metadata = lightcraft_meta::Metadata {
                exposure_time: Some(2f64.powf(f64::from(ev)) / 125.0),
                f_number: Some(8.0),
                iso: Some(100),
                capture_time: captured,
                ..Default::default()
            };
            let color = Frame::from_linear_rec2020(image.clone(), None).color;
            lightcraft_merge::write_linear_dng(
                &image,
                &color,
                lightcraft_geom::Orientation::Normal,
                &metadata,
                0.0,
                lightcraft_merge::DngSamples::Float,
                None,
            )
            .unwrap()
        })
        .collect();
    let job = MergeJob {
        kind: MergeKind::Hdr { hdr: HdrOptions { align: false, deghost: Deghost::None } },
        finish: MergeFinish::default(),
        sources: vec![(PhotoId(1), "dark.dng".into()), (PhotoId(2), "bright.dng".into())],
        preview: None,
        read: Arc::new(move |path| Ok(files[usize::from(path.starts_with("bright"))].clone())),
    };
    let output = job.run(&|_, _| true).unwrap();
    let probe = crate::files::probe_bytes("merged.dng", &output.dng).unwrap();
    assert_eq!(probe.captured.as_deref(), Some("2026-10-14T12:00:01.250-04:00"));
}

#[test]
fn float_hdr_merges_keep_radiance_above_the_darkest_brackets_white_level() {
    // Scene-linear float TIFF brackets whose windows exceed 1.0 even in the darkest frame.
    let (w, h) = (64, 48);
    let window = |x: usize, y: usize| (20..36).contains(&x) && (12..28).contains(&y);
    let bracket = |k: f32, seconds: f64| {
        let image = RgbFrame::from_fn(w, h, |x, y| {
            let v = if window(x, y) { 12.0 + 0.1 * (x + y) as f32 } else { 0.2 + 0.004 * x as f32 };
            [v * k; 3]
        });
        let exif = lightcraft_meta::write_exif(&lightcraft_meta::Metadata {
            exposure_time: Some(seconds),
            f_number: Some(8.0),
            iso: Some(100),
            ..Default::default()
        });
        lightcraft_codecs::encode_tiff(
            &lightcraft_codecs::EncodeImage::new(w as u32, h as u32, 3, lightcraft_codecs::Samples::F32(image.data.as_flattened())),
            lightcraft_codecs::TiffCompression::Deflate,
            &lightcraft_codecs::EncodeMeta { exif: Some(&exif), ..Default::default() },
        )
        .unwrap()
    };
    let files = [bracket(1.0, 1.0 / 25.0), bracket(0.25, 1.0 / 100.0)];
    let job = MergeJob {
        kind: MergeKind::Hdr { hdr: HdrOptions { align: false, deghost: Deghost::None } },
        finish: MergeFinish::default(),
        sources: vec![(PhotoId(1), "bright.tif".into()), (PhotoId(2), "dark.tif".into())],
        preview: None,
        read: Arc::new(move |path| Ok(files[usize::from(path.starts_with("dark"))].clone())),
    };
    let output = job.run(&|_, _| true).unwrap();
    assert_eq!(output.info["rawDomain"], json!(false));
    let merged = lightcraft_raw::decode(&output.dng).unwrap().develop(lightcraft_raw::Method::Bilinear).unwrap();
    // Ratios to the background are independent of the writer's scale.
    let (background, highlight) = (merged.get(4, 40)[1], merged.get(28, 20)[1]);
    let want = (12.0 + 0.1 * 48.0) / (0.2 + 0.004 * 4.0);
    assert!((highlight / background / want - 1.0).abs() < 0.02, "window {highlight}, background {background}, ratio wanted {want}");
}

#[test]
fn raw_preview_fuses_full_sensor_then_resizes() {
    let mut job = batch_fixture().source;
    job.sources.truncate(3);
    job.preview = Some(24);
    let result = job.run(&|_, _| true).unwrap();
    assert_eq!(lightcraft_raw::probe_info(&result.dng).unwrap().bits, 32);
    assert_eq!((result.info["width"].as_u64(), result.info["height"].as_u64()), (Some(24), Some(16)));
    assert!(result.preview.is_some());
}
