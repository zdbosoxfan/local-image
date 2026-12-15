//! Subject: BiRefNet lite's two files, its logits and its input, and the old tiers it replaced.

use super::*;

/// BiRefNet lite on ONNX Runtime finds a synthetic subject (`LI_SEG_TEST_MODELS` holding the
/// file [`subject::spec_for`] picks).
#[test]
#[ignore = "needs ONNX Runtime (LOCAL_IMAGE_ORT_DYLIB) and BiRefNet lite in LI_SEG_TEST_MODELS"]
fn birefnet_finds_a_centred_subject_on_onnx_runtime() {
    let dir = PathBuf::from(std::env::var_os("LI_SEG_TEST_MODELS").expect("LI_SEG_TEST_MODELS"));
    let spec = subject::spec_for(&dir);
    let seg = Segmenter::load(spec, &dir.join(spec.file)).unwrap();
    let (w, h) = (256, 192);
    let mut img = vec![0u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let i = (y * w + x) * 4;
            let inside = ((x as f32 - 128.0) / 60.0).powi(2) + ((y as f32 - 96.0) / 70.0).powi(2) < 1.0;
            let c = if inside { [220, 60, 40] } else { [70 + (x % 9) as u8, 120, 160] };
            img[i..i + 3].copy_from_slice(&c);
            img[i + 3] = 255;
        }
    }
    let p = seg.predict(&img, w, h).unwrap().expect("a subject");
    assert!(p[96 * w + 128] > 0.5, "centre {}", p[96 * w + 128]);
    assert!(p[5 * w + 5] < 0.5, "corner {}", p[5 * w + 5]);
}

#[test]
fn birefnet_reads_its_logits_through_a_sigmoid() {
    let dir = temp_models();
    let s = 32usize;
    // mild logits, so a missing sigmoid (clamped to 0 and 1) is told apart
    let subject = |i: usize| (8..24).contains(&(i % s)) && (8..24).contains(&(i / s));
    let logits: Vec<f32> = (0..s * s).map(|i| if subject(i) { 2.0 } else { -2.0 }).collect();
    let path = picked_bytes(&dir, "birefnet.onnx", &constant_onnx(s as u64, 1, &logits, None));
    for id in [subject::CPU_ID, subject::GPU_ID] {
        let model = ModelSpec { size: s, ..*spec(id).unwrap() };
        let p = on_tract(&model, &path).predict(&synthetic(s, s), s, s).unwrap().expect("a clear subject");
        for (i, v) in p.iter().enumerate() {
            let want = if subject(i) { sigmoid(2.0) } else { sigmoid(-2.0) };
            assert!((v - want).abs() < 0.02, "{id}: {v} at {i}, want {want}");
        }
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// BiRefNet's logits for the tests below: the channel mean of its input, unchanged.
fn birefnet_logits(dir: &Path) -> Segmenter {
    let path = picked(dir, "logits.onnx", Some((8, 8)), Out::Classes(1));
    on_tract(&ModelSpec { size: 8, ..*spec(subject::CPU_ID).unwrap() }, &path)
}

#[test]
fn birefnet_keeps_constant_probabilities_and_finds_no_subject_in_the_dark() {
    let dir = temp_models();
    let seg = birefnet_logits(&dir);
    let bright = vec![255u8; 4 * 4 * 4];
    let p = seg.predict(&bright, 4, 4).unwrap().expect("bright subject");
    assert!(p.iter().all(|v| *v > 0.5 && *v < 1.0), "constant probabilities must not become zero via min–max");
    let dark: Vec<_> = (0..16).flat_map(|_| [0, 0, 0, 255]).collect();
    assert!(seg.predict(&dark, 4, 4).unwrap().is_none());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn birefnet_input_uses_255_not_image_peak() {
    let dir = temp_models();
    let seg = birefnet_logits(&dir);
    let rgba: Vec<_> = (0..16).flat_map(|_| [64, 64, 64, 255]).collect();
    assert!(seg.predict(&rgba, 4, 4).unwrap().is_none(), "dark image must not be peak-scaled to white");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn birefnet_needs_onnx_runtime_and_says_why_without_it() {
    let dir = temp_models();
    let path = picked(&dir, "sigmoid.onnx", Some((8, 8)), Out::Map);
    let model = ModelSpec { size: 8, ..*spec(subject::CPU_ID).unwrap() };
    match (ort::runtime(), Segmenter::load(&model, &path)) {
        (Err(_), Err(e)) => assert!(format!("{e:#}").contains("ONNX Runtime"), "{e:#}"),
        (Err(_), Ok(_)) => panic!("BiRefNet ran without ONNX Runtime"),
        (Ok(_), loaded) => assert!(loaded.is_ok(), "ONNX Runtime opens a plain model"),
    }
    assert_eq!(onnx_runtime_missing().is_some(), ort::runtime().is_err());
    let _ = std::fs::remove_dir_all(dir);
}

/// A models folder from the Fast / Better Quality tiers: the saved tier and the old files are
/// left alone and the Subject function is served by BiRefNet fp16 once it is installed.
#[test]
fn an_old_tier_choice_and_old_files_map_to_the_new_subject_model() {
    let dir = temp_models();
    std::fs::write(dir.join("segmentation/subject-tier.txt"), b"better").unwrap();
    for old in ["inspyrenet-swinb-plus-ultra.onnx", "birefnet-lite.onnx"] {
        std::fs::write(companion_path(&dir, old), b"installed").unwrap();
    }
    assert!(Group::Subject.in_use(&dir).is_none(), "the old tiers' files serve nothing");
    assert!(shared(&dir).unwrap().is_none() && shared_subject(&dir).unwrap().is_none());
    let birefnet = spec(subject::CPU_ID).unwrap();
    std::fs::write(model_path(&dir, birefnet), b"installed").unwrap();
    assert_eq!(Group::Subject.in_use(&dir), Some(InUse::Official(birefnet)));
    assert_eq!(subject::spec_for(&dir), birefnet);
    let _ = std::fs::remove_dir_all(dir);
}

/// The Subject files are Greycard's `SUBJECT` and `SUBJECT_WEBGPU`, byte for byte
/// (`crates/greycard-ai/src/registry.rs` at 808317f7).
#[test]
fn the_subject_files_are_greycards() {
    let pinned = |id: &str| {
        let s = spec(id).unwrap();
        (s.url, s.bytes, s.sha256)
    };
    assert_eq!(
        pinned(subject::CPU_ID),
        (
            "https://huggingface.co/onnx-community/BiRefNet_lite-ONNX/resolve/de15b22ba131738a16dff04aab8bdf8dc32e3ac1/onnx/model_fp16.onnx",
            114_538_221,
            "d39b897ceb16ae654c1731f3dba0cf9b368d9cae74b5a57459b455cc8bfec402",
        )
    );
    assert_eq!(
        pinned(subject::GPU_ID),
        (
            "https://huggingface.co/jessolmstead/BiRefNet_lite-ONNX-webgpu/resolve/0333e93b8f3f76f89ae7c6942b0d53ac1ed21318/model_fp16_webgpu.onnx",
            113_778_088,
            "0a019d6ba73c9cedc9a251f8c9390b196ff6399acd281a2872692861abbd78c2",
        )
    );
    for removed in ["inspyrenet", "birefnet-lite"] {
        assert!(spec(removed).is_none(), "{removed} is still listed");
    }
}
