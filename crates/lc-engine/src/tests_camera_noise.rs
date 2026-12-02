//! A camera profile's tables run after noise reduction, so picking one keeps the camera's
//! calibrated noise model.

use lightcraft_develop::DevelopSettings;
use lightcraft_pipeline::RenderRequest;
use lightcraft_raw::profile::{HsvTable, ProfileLook};

use crate::files::{RawOptions, load_bytes_with};

const W: usize = 192;
const H: usize = 128;

/// A flat, slightly tinted ISO 6400 frame from a camera with a noise table, with
/// Poisson-Gaussian noise at about that table's level, as a DNG that embeds `profile` (a DCP's
/// tags, as a converter writes them).
fn noisy_patch(profile: ProfileLook) -> Vec<u8> {
    let (black, white) = (512.0f64, 16383.0f64);
    let a = [3.0e-4f64, 1.2e-4, 2.3e-4];
    let level = [0.15, 0.18, 0.16];
    let data = (0..W * H)
        .map(|i| {
            let (x, y) = (i % W, i / W);
            let ch = [[0, 1], [1, 2]][y % 2][x % 2];
            // the sum of four uniforms: roughly normal, unit variance
            let n: f64 = (0..4u64)
                .map(|k| {
                    let mut v = (i as u64 * 4 + k).wrapping_mul(0x9E37_79B9_7F4A_7C15);
                    v ^= v >> 29;
                    v = v.wrapping_mul(0xBF58_476D_1CE4_E5B9);
                    v ^= v >> 32;
                    (v % 1_000_000) as f64 / 1_000_000.0 - 0.5
                })
                .sum::<f64>()
                * 3f64.sqrt();
            let v = level[ch] + n * (a[ch] * level[ch]).sqrt();
            (black + v * (white - black)).round().clamp(0.0, white) as u16
        })
        .collect();
    let raw = lightcraft_raw::RawImage {
        format: lightcraft_raw::RawFormat::Dng,
        width: W,
        height: H,
        cpp: 1,
        data: lightcraft_raw::RawData::U16(data),
        cfa: lightcraft_raw::Cfa::bayer("RGGB"),
        bits: 14,
        black: lightcraft_raw::BlackLevel::uniform(black as f32),
        white: vec![white as f32],
        active_area: lightcraft_raw::Rect::new(0, 0, W, H),
        crop: lightcraft_raw::Rect::new(0, 0, W, H),
        orientation: lightcraft_geom::Orientation::Normal,
        color: lightcraft_raw::ColorData { illuminant: [21, 0], color_matrix: [Some(li_color::Mat3::IDENTITY), None], profile, ..Default::default() },
        wb_multipliers: None,
        linearized: false,
        vendor_lens: None,
        opcodes: Default::default(),
        metadata: lightcraft_meta::Metadata { make: Some("SONY".into()), model: Some("ILCE-1".into()), iso: Some(6400), ..Default::default() },
    };
    lightcraft_raw::write_dng(&raw, &lightcraft_raw::DngWriteOptions::default()).unwrap()
}

/// A hue twist of saturated colours that leaves the patch and its noise alone.
fn hue_twist() -> ProfileLook {
    let hues = 6;
    // value, then hue, then saturation fastest
    let data: Vec<f64> = (0..hues)
        .flat_map(|h| {
            let shift = 12.0 * (h as f64 * std::f64::consts::TAU / hues as f64).sin();
            [0.0, 1.0, 1.0, 0.0, 1.0, 1.0, shift, 1.0, 1.0]
        })
        .collect();
    let table = HsvTable::from_tags(&[hues as u64, 3, 1], &data, 0).unwrap();
    ProfileLook { hue_sat_map: [Some(table), None], ..Default::default() }
}

/// Standard deviation of the luma of the frame's centre.
fn centre_sigma(img: &li_raster::Rgba8) -> f64 {
    let luma: Vec<f64> = (img.height / 4..img.height * 3 / 4)
        .flat_map(|y| (img.width / 4..img.width * 3 / 4).map(move |x| (x, y)))
        .map(|(x, y)| {
            let p = img.data[y * img.width + x];
            0.2126 * p[0] as f64 + 0.7152 * p[1] as f64 + 0.0722 * p[2] as f64
        })
        .collect();
    let mean = luma.iter().sum::<f64>() / luma.len() as f64;
    (luma.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / luma.len() as f64).sqrt()
}

#[test]
fn a_camera_profile_keeps_the_calibrated_noise_reduction() {
    let dng = noisy_patch(hue_twist());
    let render = |opts: &RawOptions| {
        let (src, info) = load_bytes_with(&dng, W, opts).unwrap();
        let s = DevelopSettings::for_raw(info.as_shot_temp, info.as_shot_tint);
        let image = lightcraft_pipeline::render(&src, &info, &s, &RenderRequest::fit(W, W)).image;
        (info, centre_sigma(&image))
    };
    let (profiled, with_profile) = render(&RawOptions::default());
    assert!(profiled.camera_profile.is_some(), "the embedded profile is picked");
    assert!(profiled.camera_noise.is_some(), "the camera's noise table survives the profile");
    let matrix = RawOptions { camera_profile: crate::dcp_profiles::selection_key("matrix"), ..Default::default() };
    let (plain, matrix_only) = render(&matrix);
    assert!(plain.camera_profile.is_none() && plain.camera_noise.is_some());
    assert!(with_profile <= matrix_only, "flat-patch noise {with_profile} with the profile, {matrix_only} matrix only");
}
