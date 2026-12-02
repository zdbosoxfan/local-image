//! Toolset upgrades in the engine: the raw loader's default path (demosaic, highlight
//! reconstruction, no capture sharpening, no lens database) has colour/tone golden hashes;
//! raw options preserve explicit methods; Automatic is checked against measured noise selection.

use li_raster::RgbFrame;

/// A 640 × 480 Bayer DNG with texture, colour and a clipped highlight.
pub(crate) fn textured_dng() -> Vec<u8> {
    use lightcraft_raw::*;
    let (w, h) = (640usize, 480usize);
    let cfa = Cfa::bayer("RGGB").unwrap();
    let data: Vec<u16> = (0..w * h)
        .map(|i| {
            let (x, y) = (i % w, i / w);
            let c = cfa.color_at(x, y) as usize;
            let base = 400.0 + 9000.0 * (x as f32 / w as f32) * [0.8, 1.0, 0.6][c];
            let checker = if (x / 24 + y / 24) % 2 == 0 { 1.0 } else { 0.55 };
            let fine = 1.0 + 0.08 * (((x * 7 + y * 13) % 11) as f32 / 11.0 - 0.5);
            let v = 256.0 + base * checker * fine;
            let v = if (x as i32 - 520).pow(2) + (y as i32 - 120).pow(2) < 60 * 60 { 20000.0 } else { v };
            v.min(16000.0) as u16
        })
        .collect();
    let raw = RawImage {
        format: RawFormat::Dng,
        width: w,
        height: h,
        cpp: 1,
        data: RawData::U16(data),
        cfa: Some(cfa),
        bits: 14,
        black: BlackLevel::uniform(256.0),
        white: vec![16000.0],
        active_area: Rect::new(0, 0, w, h),
        crop: Rect::new(0, 0, w, h),
        orientation: Orientation::Normal,
        color: ColorData {
            illuminant: [17, 21],
            color_matrix: [
                Some(li_color::Mat3([[0.9, 0.2, -0.15], [-0.3, 1.25, 0.08], [0.02, -0.12, 0.85]])),
                Some(li_color::Mat3([[0.7, 0.3, -0.1], [-0.35, 1.3, 0.1], [0.05, -0.2, 1.0]])),
            ],
            as_shot_neutral: Some([0.5, 1.0, 0.7]),
            ..Default::default()
        },
        wb_multipliers: None,
        linearized: false,
        vendor_lens: None,
        opcodes: Default::default(),
        metadata: Default::default(),
    };
    write_dng(&raw, &Default::default()).unwrap()
}

pub(crate) fn hash_img(img: &RgbFrame) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for p in &img.data {
        for v in p {
            for b in v.to_bits().to_le_bytes() {
                h ^= b as u64;
                h = h.wrapping_mul(0x0100_0000_01b3);
            }
        }
    }
    h ^ ((img.width as u64) << 32 | img.height as u64)
}

/// Loader output hashes at a binned preview size, a bilinear thumbnail size and full size
/// (explicit legacy AHD), recorded on x86_64 Linux. The 200px colour/tone golden retains negative scene channels.
const GOLDEN: [(usize, u64); 3] = [(200, 0x1ce5_8e40_d2f5_4b2d), (500, 0x7a5c_1e3a_da48_4712), (usize::MAX, 0x51fe_67d7_d3fb_ddaa)];

#[test]
fn legacy_ahd_raw_loading_matches_colour_tone_goldens() {
    let dng = textured_dng();
    let mut got = Vec::new();
    for (edge, _) in GOLDEN {
        let (img, _) = crate::files::load_bytes_with(
            &dng,
            edge,
            &crate::files::RawOptions { demosaic: lightcraft_develop::Demosaic::Ahd, ..Default::default() },
        )
        .unwrap();
        got.push((edge, hash_img(&img)));
    }
    if std::env::var_os("LC_GOLDEN_PRINT").is_some() {
        println!("{got:x?}");
    }
    if cfg!(all(target_arch = "x86_64", target_os = "linux")) {
        for ((edge, h), (_, g)) in got.iter().zip(GOLDEN) {
            assert_eq!(*h, g, "load at {edge}: source changed");
        }
    }
}

#[test]
fn raw_options_change_the_decoding() {
    use crate::files::{RawOptions, load_bytes, load_bytes_with};
    use lightcraft_develop::{Demosaic, HighlightMode};
    let dng = textured_dng();
    let (base, info) = load_bytes_with(&dng, usize::MAX, &RawOptions { demosaic: Demosaic::Ahd, ..Default::default() }).unwrap();
    assert_eq!((info.sensor_scale, info.capture_radius), (1.0, None));
    assert!((0.2..=0.5).contains(&info.capture_threshold), "{}", info.capture_threshold);
    for opts in [
        RawOptions { demosaic: Demosaic::Rcd, ..Default::default() },
        RawOptions { demosaic: Demosaic::DualRcd, dual_threshold: 0.2, ..Default::default() },
        RawOptions { demosaic: Demosaic::DualRcdVng, dual_threshold: 0.2, ..Default::default() },
        RawOptions { demosaic: Demosaic::Vng4, ..Default::default() },
        RawOptions { demosaic: Demosaic::Amaze, ..Default::default() },
        RawOptions { demosaic: Demosaic::DualAmazeVng, dual_threshold: 0.2, ..Default::default() },
        RawOptions { highlights: HighlightMode::Segmentation, ..Default::default() },
        RawOptions { highlights: HighlightMode::Opposed, ..Default::default() },
        RawOptions { highlights: HighlightMode::Clip, ..Default::default() },
    ] {
        let (img, _) = load_bytes_with(&dng, usize::MAX, &opts).unwrap();
        assert_ne!(hash_img(&img), hash_img(&base), "{opts:?}");
        assert_ne!(opts.key(), 0);
    }
    assert_eq!(RawOptions::default().key(), 0);
    // the radius is measured when asked for; a binned preview knows its scale
    let (_, i) = load_bytes_with(&dng, usize::MAX, &RawOptions { capture_radius: true, ..Default::default() }).unwrap();
    assert!(i.capture_radius.is_some_and(|r| (0.0..=1.5).contains(&r)));
    let (_, i) = load_bytes(&dng, 200).unwrap();
    assert!((i.sensor_scale - 3.2).abs() < 0.01, "{}", i.sensor_scale);
}

#[test]
fn sources_are_cached_per_raw_options() {
    use serde_json::json;
    let dir = std::env::temp_dir().join(format!("lc-toolset-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("t.dng");
    std::fs::write(&path, textured_dng()).unwrap();
    let mut s = crate::Session::new().with_fs();
    let r = s.execute("library.import", &json!({"paths": [path.to_string_lossy()]})).unwrap();
    let id = lightcraft_catalog::PhotoId(r["imported"][0].as_u64().unwrap());
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    // a fresh raw asks for Inpaint Opposed; Reconstruct is the decoder's base (key 0)
    assert_eq!(s.catalog.photo(id).unwrap().develop.raw.highlights, lightcraft_develop::HighlightMode::Opposed);
    s.execute("develop.merge", &json!({"settings": {"raw": {"highlights": "reconstruct"}}})).unwrap();
    let a = s.render_now(id, 640, 480).unwrap().image;
    // a default-decoded source is cached
    let p = s.catalog.photo(id).unwrap().clone();
    assert!(matches!(s.media.source_ref(&p, crate::SourceLevel::Preview), crate::media::SourceRef::Loaded(_)));
    s.execute("develop.merge", &json!({"settings": {"raw": {"demosaic": "rcd", "highlights": "opposed"}}})).unwrap();
    let p = s.catalog.photo(id).unwrap().clone();
    assert!(matches!(s.media.source_ref(&p, crate::SourceLevel::Preview), crate::media::SourceRef::RawFile { .. }), "decoded again");
    let b = s.render_now(id, 640, 480).unwrap().image;
    assert_ne!(a.data, b.data);
    let p = s.catalog.photo(id).unwrap().clone();
    assert!(matches!(s.media.source_ref(&p, crate::SourceLevel::Preview), crate::media::SourceRef::Loaded(_)), "and cached");
    // another white balance decodes again; a draft render meanwhile shows the source at the old one
    s.execute("develop.merge", &json!({"settings": {"wb": {"mode": "custom", "temp": 3200.0, "tint": 0.0}}})).unwrap();
    let p = s.catalog.photo(id).unwrap().clone();
    assert!(matches!(s.media.source_ref(&p, crate::SourceLevel::Preview), crate::media::SourceRef::RawFile { stand_in: Some(_), .. }));
    assert!(matches!(s.render_job(id, 640, 480, false, true).unwrap().draft().source, crate::media::SourceRef::Loaded(_)));
    // back to the defaults: the original render
    s.execute("develop.merge", &json!({"settings": {"raw": {"demosaic": "auto", "highlights": "reconstruct"}, "wb": {"mode": "asShot"}}})).unwrap();
    assert_eq!(s.render_now(id, 640, 480).unwrap().image.data, a.data);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn lens_database_corrections_follow_the_settings() {
    let db = crate::lens_db::database().unwrap();
    // a fully calibrated lens and a camera for it
    let lens = db.lenses.iter().find(|l| l.calib_distortion.len() > 1 && l.calib_vignetting.len() > 2 && !l.calib_tca.is_empty()).unwrap();
    let cam = db.cameras.iter().find(|c| lens.mounts.contains(&c.mount)).unwrap();
    let mut p = lightcraft_catalog::Photo::new(
        lightcraft_catalog::PhotoId(1),
        lightcraft_catalog::Source::File { path: "x.nef".into() },
        "x.nef",
        "NEF",
        6000,
        4000,
        "2026-10-09",
    );
    p.meta.camera = format!("{} {}", cam.maker, cam.model);
    p.meta.lens = lens.model.clone();
    p.meta.focal_mm = Some(lens.calib_distortion[0].focal);
    p.meta.aperture = Some(lens.calib_vignetting[0].aperture);
    let mut s = lightcraft_develop::DevelopSettings::default();
    assert_eq!(crate::lens_db::for_photo(&p, &s), None, "off by default");
    s.lens_db.enabled = true;
    s.optics.lens_profile = true;
    s.lens_db.lens = Some(lightcraft_develop::LensName { maker: lens.maker.clone(), model: lens.model.clone() });
    assert!(crate::lens_db::for_photo(&p, &s).is_some());
    assert!(crate::media::job_info(&p, &s).lens_db.is_some());
    s.set_section_enabled("optics", false);
    assert_eq!(crate::lens_db::for_photo(&p, &s), None);
}

#[test]
fn new_raw_option_keys_and_preview_highlights() {
    use crate::files::{RawOptions, load_bytes_with};
    use lightcraft_develop::{Demosaic, DevelopSettings, HighlightMode};
    let mut keys = std::collections::BTreeSet::new();
    for method in Demosaic::ALL.into_iter().chain([Demosaic::DualRcd]) {
        let mut s = DevelopSettings::default();
        s.raw.demosaic = method;
        let a = RawOptions::of(&s);
        assert!(keys.insert(a.key()), "{method:?}");
        if method.is_dual() {
            s.raw.dual_threshold = 35.0;
            let b = RawOptions::of(&s);
            assert_ne!(a.key(), b.key());
            assert!((b.dual_threshold - 0.35).abs() < 1e-6);
        }
    }
    let dng = textured_dng();
    for edge in [200, 500, usize::MAX] {
        let (a, _) = load_bytes_with(&dng, edge, &RawOptions::default()).unwrap();
        let (b, info) = load_bytes_with(&dng, edge, &RawOptions { highlights: HighlightMode::Segmentation, ..Default::default() }).unwrap();
        assert_eq!((a.width, a.height), (b.width, b.height));
        assert!(b.data.iter().flatten().all(|v| v.is_finite()));
        assert_ne!(hash_img(&a), hash_img(&b), "segmentation hook at {edge}");
        assert!(info.sensor_scale >= 1.0);
    }
}

#[test]
fn automatic_demosaic_matches_measured_noise_selection() {
    let bytes = textured_dng();
    let raw = lightcraft_raw::decode(&bytes).unwrap();
    let n = raw.normalized().unwrap();
    let selected = lightcraft_raw::demosaic::automatic_method(&n);
    let method = match selected {
        lightcraft_raw::Method::Rcd => lightcraft_develop::Demosaic::Rcd,
        lightcraft_raw::Method::DualRcdVng => lightcraft_develop::Demosaic::DualRcdVng,
        _ => panic!("unexpected Bayer auto choice"),
    };
    let (auto, _) = crate::files::load_bytes(&bytes, usize::MAX).unwrap();
    let (manual, _) =
        crate::files::load_bytes_with(&bytes, usize::MAX, &crate::files::RawOptions { demosaic: method, dual_threshold: 0.2, ..Default::default() })
            .unwrap();
    assert_eq!(auto.data, manual.data);
}

/// A 512 × 128 Bayer DNG lit by tungsten (as-shot white 3200 K). Left of x = 96 a white patch is
/// clipped in every channel; right of x = 128 a warm object brightens from 0.3 to 4 times the
/// sensor's white, so its channels clip one after another (red, green, then blue).
fn tungsten_dng() -> Vec<u8> {
    use lightcraft_raw::*;
    let (w, h) = (512usize, 128usize);
    let cfa = Cfa::bayer("RGGB").unwrap();
    let mut raw = RawImage {
        format: RawFormat::Dng,
        width: w,
        height: h,
        cpp: 1,
        data: RawData::U16(Vec::new()),
        cfa: Some(cfa.clone()),
        bits: 14,
        black: BlackLevel::uniform(256.0),
        white: vec![16000.0],
        active_area: Rect::new(0, 0, w, h),
        crop: Rect::new(0, 0, w, h),
        orientation: Orientation::Normal,
        color: ColorData {
            illuminant: [17, 21],
            color_matrix: [
                Some(li_color::Mat3([[0.9, 0.2, -0.15], [-0.3, 1.25, 0.08], [0.02, -0.12, 0.85]])),
                Some(li_color::Mat3([[0.7, 0.3, -0.1], [-0.35, 1.3, 0.1], [0.05, -0.2, 1.0]])),
            ],
            ..Default::default()
        },
        wb_multipliers: None,
        linearized: false,
        vendor_lens: None,
        opcodes: Default::default(),
        metadata: Default::default(),
    };
    let wb = color::camera_transform(&raw, li_color::cct::temp_tint_to_xy(3200.0, 0.0)).wb;
    let neutral = wb.map(|m| 1.0 / m as f64);
    let top = neutral.iter().cloned().fold(0.0, f64::max);
    let neutral = neutral.map(|v| v / top);
    raw.color.as_shot_neutral = Some(neutral);
    let object = [1.0, 0.8, 0.6];
    raw.data = RawData::U16(
        (0..w * h)
            .map(|i| {
                let (x, y) = (i % w, i / w);
                let c = cfa.color_at(x, y) as usize;
                let v = match x {
                    0..96 => 2.0,
                    96..128 => 0.05 * neutral[c],
                    _ => 0.3 * (12.0f64 / 0.3).powf((x - 128) as f64 / (w - 129) as f64) * neutral[c] * object[c],
                };
                (256.0 + v.min(1.0) * (16000.0 - 256.0)).round() as u16
            })
            .collect(),
    );
    write_dng(&raw, &Default::default()).unwrap()
}

#[test]
fn clipped_highlights_are_rebuilt_at_the_photos_white_balance() {
    use lightcraft_develop::{DevelopSettings, HighlightMode, WbMode, WhiteBalance};
    let dng = tungsten_dng();
    let s = DevelopSettings { wb: WhiteBalance { mode: WbMode::Custom, temp: 6500.0, tint: 0.0 }, ..Default::default() };
    let opts = crate::files::RawOptions::of(&s);
    assert_eq!((opts.highlights, opts.white), (HighlightMode::Opposed, Some((6500.0, 0.0))));
    for edge in [usize::MAX, 256] {
        let (img, info) = crate::files::load_bytes_with(&dng, edge, &opts).unwrap();
        let m = lightcraft_pipeline::local::wb_matrix_for(&info, &s).unwrap();
        let balanced = |p: [f32; 3]| -> [f32; 3] { std::array::from_fn(|i| m[i][0] * p[0] + m[i][1] * p[1] + m[i][2] * p[2]) };
        let chroma = |lab: [f32; 3]| lab[1].hypot(lab[2]);
        let k = img.width as f32 / 512.0;
        let rows = (img.height / 8)..(img.height * 7 / 8);

        // the clipped patch, each pixel scaled to diffuse white
        for y in rows.clone() {
            for x in (16.0 * k) as usize..(80.0 * k) as usize {
                let p = balanced(img.data[y * img.width + x]);
                let luma = li_color::luminance_2020_f64(p.map(f64::from)) as f32;
                let c = chroma(li_color::perceptual::oklab_from_2020(p.map(|v| v / luma)));
                assert!(c < 0.01, "at {edge}: the clipped patch has Oklab chroma {c} at ({x}, {y})");
            }
        }

        // the warm ramp into the clip, by column: brighter all the way, keeping its hue family
        // while it has colour, then desaturating into a neutral clip without coming back
        let ramp: Vec<[f32; 3]> = ((136.0 * k) as usize..(504.0 * k) as usize)
            .map(|x| {
                let sum = rows.clone().fold([0f32; 3], |a, y| {
                    let p = balanced(img.data[y * img.width + x]);
                    [a[0] + p[0], a[1] + p[1], a[2] + p[2]]
                });
                li_color::perceptual::oklab_from_2020(sum.map(|v| v / rows.len() as f32))
            })
            .collect();
        let hue = |lab: &[f32; 3]| lab[2].atan2(lab[1]).to_degrees();
        let peak = (0..ramp.len()).max_by(|&a, &b| chroma(ramp[a]).total_cmp(&chroma(ramp[b]))).unwrap();
        for (i, pair) in ramp.windows(2).enumerate() {
            assert!(pair[1][0] >= pair[0][0] - 1e-4, "at {edge}: lightness falls at column {i}: {pair:?}");
            if i >= peak {
                assert!(chroma(pair[1]) <= chroma(pair[0]) + 2e-3, "at {edge}: colour comes back at column {i}: {pair:?}");
            }
        }
        for (i, lab) in ramp.iter().enumerate().filter(|(_, lab)| chroma(**lab) > 0.02) {
            let turn = (hue(lab) - hue(&ramp[0]) + 540.0) % 360.0 - 180.0;
            assert!(turn.abs() < 30.0, "at {edge}: the hue turns {turn} degrees at column {i}");
        }
        assert!(chroma(ramp[ramp.len() - 1]) < 0.01, "at {edge}: the fully clipped end is neutral");
    }

    // an edit that stored its mode keeps it at any white balance
    let stored = serde_json::json!({"raw": {"highlights": "reconstruct"}, "wb": {"mode": "custom", "temp": 6500.0, "tint": 0.0}});
    let stored = crate::files::RawOptions::of(&DevelopSettings::from_json(&stored).unwrap());
    assert_eq!(stored, crate::files::RawOptions { highlights: HighlightMode::Reconstruct, ..opts });
}
