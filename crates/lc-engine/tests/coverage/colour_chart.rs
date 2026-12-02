//! Colour accuracy fixture: a ColorChecker 24 scored in CIEDE2000 after the whole raw path
//! (DNG bytes, raw decode and demosaic, develop at the import defaults, sRGB output).
//!
//! The synthetic chart is the baseline every colour change is measured against. Print its table:
//! `cargo test -p lightcraft-engine --test coverage colour_chart -- --nocapture`
//!
//! A real chart raw (ignored test; the raw never enters the repo):
//! `LOCAL_IMAGE_CHART_RAW=/path/chart.ARW LOCAL_IMAGE_CHART_GRID=x0,y0,x1,y1 \
//!  cargo test -p lightcraft-engine --test coverage colour_chart -- --ignored --nocapture`
//! The grid is the outer corners of the 24 patches (top left of dark skin, bottom right of black)
//! in pixels of the full-size developed image as the app shows it, chart upright.
use li_color::{D50, D65, Mat3, SRGB, bradford, cms_math};
use li_raster::RgbFrame;
use lightcraft_develop::DevelopSettings;
use lightcraft_pipeline::metrics::delta_e;
use lightcraft_pipeline::{DeepSamples, OutputDepth, RenderRequest, SourceInfo};
use lightcraft_raw::testgen::{DngSpec, mosaic};

/// ColorChecker Classic, CIE L*a*b* under D50 (2 degree observer), charts made before November
/// 2014 (these match GretagMacbeth's 2005 data). Source: X-Rite (2016), "New color specifications
/// for ColorChecker SG and Classic Charts",
/// http://xritephoto.com/ph_product_overview.aspx?ID=938&Action=Support&SupportID=5884 ;
/// transcribed from colour-science 0.4.6 (BSD-3-Clause),
/// colour/characterisation/datasets/colour_checkers/chromaticity_coordinates.py,
/// `DATA_COLORCHECKER24_BEFORE_NOV2014_CIE_LAB`. Row-major, dark skin top left.
const CHART: [(&str, [f64; 3]); 24] = [
    ("dark skin", [37.986, 13.555, 14.059]),
    ("light skin", [65.711, 18.13, 17.81]),
    ("blue sky", [49.927, -4.88, -21.905]),
    ("foliage", [43.139, -13.095, 21.905]),
    ("blue flower", [55.112, 8.844, -25.399]),
    ("bluish green", [70.719, -33.397, -0.199]),
    ("orange", [62.661, 36.067, 57.096]),
    ("purplish blue", [40.02, 10.41, -45.964]),
    ("moderate red", [51.124, 48.239, 16.248]),
    ("purple", [30.325, 22.976, -21.587]),
    ("yellow green", [72.532, -23.709, 57.255]),
    ("orange yellow", [71.941, 19.363, 67.857]),
    ("blue", [28.778, 14.179, -50.297]),
    ("green", [55.261, -38.342, 31.37]),
    ("red", [42.101, 53.378, 28.19]),
    ("yellow", [81.733, 4.039, 79.819]),
    ("magenta", [51.935, 49.986, -14.574]),
    ("cyan", [51.038, -28.631, -28.638]),
    ("white 9.5", [96.539, -0.425, 1.186]),
    ("neutral 8", [81.257, -0.638, -0.335]),
    ("neutral 6.5", [66.766, -0.734, -0.504]),
    ("neutral 5", [50.867, -0.153, -0.27]),
    ("neutral 3.5", [35.656, -0.421, -1.231]),
    ("black 2", [20.461, -0.079, -0.973]),
];

/// The synthetic camera: XYZ -> camera RGB, the D65 ColorMatrix lc-raw's camera table holds for
/// the Sony ILCE-7M3 (copied so a table regeneration cannot move the baseline).
const CAMERA: Mat3 = Mat3([[0.7374, -0.2389, -0.0551], [-0.5435, 1.3162, 0.2519], [-0.1006, 0.1795, 0.6552]]);

/// Today's CIEDE2000 per patch for the synthetic chart (CHART order), measured 2026-12-01 on
/// origin/main 666be172 (mean 8.168, max 11.306). Most of it is lightness: the default base
/// curve lifts mid tones by about 10 L*. A colour change that lowers these updates them in the
/// same PR.
const BASELINE: [f64; 24] = [
    7.623, 9.585, 10.721, 9.685, 10.883, 8.783, 7.510, 7.904, 9.883, 5.629, 8.036, 6.369, //
    5.427, 11.306, 9.576, 4.109, 10.324, 10.269, 7.742, 5.839, 10.010, 10.798, 5.916, 2.110,
];
/// Slack for float differences between platforms; a real regression is larger.
const PATCH_TOLERANCE: f64 = 0.1;
const MEAN_TOLERANCE: f64 = 0.02;

const PATCH: usize = 80;
const GAP: usize = 16;

fn white() -> [f64; 3] {
    D50.to_xyz()
}

/// Output-referred linear sRGB to L*a*b* D50 (Bradford D65 -> D50, as an ICC PCS would).
fn srgb_lab(rgb: [f64; 3]) -> [f64; 3] {
    let xyz = bradford(D65, D50).apply(SRGB.to_xyz().apply(rgb));
    cms_math::xyz_to_lab(xyz, white())
}

/// A DNG of the chart under D50, exposed so a perfect white reflector just reaches the
/// brightest camera channel's clip point. Flat patches, no noise, RGGB, 14-bit levels.
fn chart_dng() -> (Vec<u8>, usize, usize) {
    let (w, h) = (6 * PATCH + 7 * GAP, 4 * PATCH + 5 * GAP);
    let cam_white = CAMERA.apply(white());
    let peak = cam_white.into_iter().fold(0.0, f64::max);
    let camera = |lab: [f64; 3]| CAMERA.apply(cms_math::lab_to_xyz(lab, white())).map(|v| (v / peak) as f32);
    let patches: Vec<[f32; 3]> = CHART.iter().map(|(_, lab)| camera(*lab)).collect();
    let frame = patches[23];
    let rgb: Vec<[f32; 3]> = (0..w * h)
        .map(|i| {
            let (x, y) = (i % w, i / w);
            let (cx, cy) = (x / (PATCH + GAP), y / (PATCH + GAP));
            let inside = x % (PATCH + GAP) >= GAP && y % (PATCH + GAP) >= GAP && cx < 6 && cy < 4;
            if inside { patches[cy * 6 + cx] } else { frame }
        })
        .collect();
    let (black, clip) = (512u16, 16383u16);
    let mut spec = DngSpec::cfa(w, h, mosaic(&rgb, w, [0, 1, 1, 2], black, clip));
    spec.black = vec![u32::from(black)];
    spec.white = u32::from(clip);
    spec.color_matrix1 = Some((21, CAMERA.0.concat().try_into().unwrap()));
    spec.as_shot_neutral = Some(cam_white.map(|v| v / peak));
    (spec.build(), w, h)
}

/// The settings a raw gets when the Library opens it (pc-io `camera_defaults`).
fn import_defaults(info: &SourceInfo) -> DevelopSettings {
    let (temp, tint) = if info.relative_wb { (6500.0, 0.0) } else { (info.as_shot_temp, info.as_shot_tint) };
    let mut s = DevelopSettings::for_raw(temp, tint);
    s.optics.lens_profile = info.lens.is_some();
    s
}

/// Develops `src` at the import defaults to linear sRGB, at most `edge` pixels on the long side.
fn develop(src: &RgbFrame, info: &SourceInfo, edge: usize) -> RgbFrame {
    let req = RenderRequest { depth: OutputDepth::F32Linear, ..RenderRequest::fit(edge, edge) };
    let deep = lightcraft_pipeline::render(src, info, &import_defaults(info), &req).deep.unwrap();
    let DeepSamples::F32(v) = deep.samples else { panic!("asked for float output") };
    RgbFrame::from_fn(deep.width, deep.height, |x, y| {
        let i = 3 * (y * deep.width + x);
        [v[i], v[i + 1], v[i + 2]]
    })
}

/// Mean of the square of side `2 * r + 1` around each centre.
fn sample(img: &RgbFrame, centres: &[(f64, f64)], r: usize) -> Vec<[f64; 3]> {
    centres
        .iter()
        .map(|&(cx, cy)| {
            let (cx, cy) = (cx.round() as usize, cy.round() as usize);
            assert!(cx >= r && cy >= r && cx + r < img.width && cy + r < img.height, "patch centre ({cx}, {cy}) is off the image");
            let mut acc = [0.0f64; 3];
            for y in cy - r..=cy + r {
                for x in cx - r..=cx + r {
                    let p = img.get(x, y);
                    (0..3).for_each(|c| acc[c] += f64::from(p[c]));
                }
            }
            acc.map(|v| v / ((2 * r + 1) * (2 * r + 1)) as f64)
        })
        .collect()
}

/// Prints the per-patch table and returns each patch's CIEDE2000.
fn score(label: &str, rgb: &[[f64; 3]]) -> Vec<f64> {
    println!("{label}");
    println!("{:>2} {:<14} {:>22} {:>22} {:>7}", "#", "patch", "reference L* a* b*", "rendered L* a* b*", "dE2000");
    let mut out = Vec::new();
    for (i, ((name, reference), rgb)) in CHART.iter().zip(rgb).enumerate() {
        let lab = srgb_lab(*rgb);
        let e = delta_e(*reference, lab);
        let f = |l: [f64; 3]| format!("{:6.2} {:7.2} {:7.2}", l[0], l[1], l[2]);
        println!("{:>2} {:<14} {:>22} {:>22} {:7.3}", i + 1, name, f(*reference), f(lab), e);
        out.push(e);
    }
    let (mean, max) = (out.iter().sum::<f64>() / out.len() as f64, out.iter().copied().fold(0.0, f64::max));
    println!("mean dE2000 {mean:.3}, max {max:.3}");
    out
}

#[test]
fn synthetic_colorchecker_de2000_baseline() {
    let (dng, w, h) = chart_dng();
    let (src, info) = lightcraft_engine::files::load_bytes(&dng, 4096).unwrap();
    assert_eq!((src.width, src.height), (w, h), "the synthetic DNG has no crop");
    let out = develop(&src, &info, w.max(h));
    assert_eq!((out.width, out.height), (w, h));
    let step = (PATCH + GAP) as f64;
    let centres: Vec<(f64, f64)> =
        (0..24).map(|i| (GAP as f64 + (i % 6) as f64 * step + PATCH as f64 / 2.0, GAP as f64 + (i / 6) as f64 * step + PATCH as f64 / 2.0)).collect();
    let e = score("synthetic ColorChecker 24 (X-Rite 2016 / GretagMacbeth 2005 D50), import defaults, sRGB", &sample(&out, &centres, PATCH / 4));
    let mean = e.iter().sum::<f64>() / 24.0;

    // Sanity: a finite score that a working pipeline lands well inside.
    assert!(e.iter().all(|v| v.is_finite()), "{e:?}");
    assert!(mean < 15.0, "mean dE2000 {mean}");
    // Regression against today's numbers.
    let baseline_mean = BASELINE.iter().sum::<f64>() / 24.0;
    for (i, (now, then)) in e.iter().zip(BASELINE).enumerate() {
        assert!(*now <= then + PATCH_TOLERANCE, "patch {} {}: dE2000 {now:.3} was {then:.3}", i + 1, CHART[i].0);
    }
    assert!(mean <= baseline_mean + MEAN_TOLERANCE, "mean dE2000 {mean:.3} was {baseline_mean:.3}");
}

#[test]
#[ignore = "needs a local chart raw: LOCAL_IMAGE_CHART_RAW and LOCAL_IMAGE_CHART_GRID"]
fn own_chart_raw_de2000() {
    let Some(path) = std::env::var_os("LOCAL_IMAGE_CHART_RAW") else {
        println!("LOCAL_IMAGE_CHART_RAW is not set; skipping the chart raw report");
        return;
    };
    let grid = std::env::var("LOCAL_IMAGE_CHART_GRID").expect("LOCAL_IMAGE_CHART_GRID=x0,y0,x1,y1 (chart corners, full-size pixels)");
    let g: Vec<f64> = grid.split(',').map(|v| v.trim().parse().expect("LOCAL_IMAGE_CHART_GRID numbers")).collect();
    let [x0, y0, x1, y1] = g[..] else { panic!("LOCAL_IMAGE_CHART_GRID needs four numbers, got {grid}") };
    let bytes = std::fs::read(&path).unwrap();
    let (src, info) = lightcraft_engine::files::load_bytes(&bytes, usize::MAX).unwrap();
    // Patch means do not need full resolution; scale the full-size grid to the render.
    let out = develop(&src, &info, 2400);
    let k = out.width as f64 / src.width as f64;
    let (cw, ch) = ((x1 - x0) / 6.0, (y1 - y0) / 4.0);
    let centres: Vec<(f64, f64)> = (0..24).map(|i| (k * (x0 + ((i % 6) as f64 + 0.5) * cw), k * (y0 + ((i / 6) as f64 + 0.5) * ch))).collect();
    let r = (0.15 * k * cw.abs().min(ch.abs())) as usize;
    score(&format!("{} ({}x{}), import defaults, sRGB", path.to_string_lossy(), src.width, src.height), &sample(&out, &centres, r));
}
