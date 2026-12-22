//! Panorama stitching on synthetic input: a procedural scene is used as a spherical environment
//! (longitude/latitude map) and photographed by pinhole cameras with known rotations and focal
//! length. The stitch must recover the geometry and reproduce the environment without seams.

use li_raster::RgbFrame;
use lightcraft_geom::{Homography, Point};
use lightcraft_merge::features::{Features, Keypoint};
use lightcraft_merge::frame::Frame;
use lightcraft_merge::linalg::{self, M3};
use lightcraft_merge::no_progress;
use lightcraft_merge::pano::camera::{PairStatus, match_pairs};
use lightcraft_merge::pano::{PanoOptions, Projection, register, stitch, stitch_with};
use lightcraft_merge::ransac::Rng;

const THETA: f64 = 200.0; // degrees of longitude covered by the environment map
const PHI: f64 = 70.0;

fn env() -> RgbFrame {
    let scene = lightcraft_scenes::demo_library().into_iter().find(|s| s.kind == lightcraft_scenes::Kind::Canyon).unwrap();
    let img = scene.render(2400, 840);
    let mut l: Vec<f32> = img.data.iter().map(|p| p[1]).collect();
    l.sort_by(|a, b| a.total_cmp(b));
    let s = 0.25 / l[l.len() / 2].max(1e-6);
    img.map(|p| p.map(|v| (v * s).min(0.98)))
}

fn sample_env(e: &RgbFrame, d: [f64; 3]) -> Option<[f32; 3]> {
    let n = linalg::norm(d);
    let t = d[0].atan2(d[2]).to_degrees();
    let p = (d[1] / n).asin().to_degrees();
    if t.abs() > THETA / 2.0 || p.abs() > PHI / 2.0 {
        return None;
    }
    let x = (t / THETA + 0.5) * e.width as f64;
    let y = (p / PHI + 0.5) * e.height as f64;
    Some(e.sample_bilinear(x as f32, y as f32))
}

fn rot(yaw: f64, pitch: f64, roll: f64) -> M3 {
    // camera-to-world = Ry(yaw) · Rx(pitch) · Rz(roll); world→camera is its transpose
    let ry = linalg::rodrigues([0.0, yaw.to_radians(), 0.0]);
    let rx = linalg::rodrigues([pitch.to_radians(), 0.0, 0.0]);
    let rz = linalg::rodrigues([0.0, 0.0, roll.to_radians()]);
    linalg::transpose3(&linalg::mul3(&linalg::mul3(&ry, &rx), &rz))
}

fn shoot(e: &RgbFrame, r: &M3, f: f64, w: usize, h: usize, gain: f32) -> Frame {
    let rt = linalg::transpose3(r);
    let img = RgbFrame::from_fn(w, h, |x, y| {
        let d = [(x as f64 + 0.5 - w as f64 / 2.0) / f, (y as f64 + 0.5 - h as f64 / 2.0) / f, 1.0];
        sample_env(e, linalg::apply3(&rt, d)).map(|p| p.map(|v| v * gain)).unwrap_or([0.0; 3])
    });
    Frame::from_linear_rec2020(img, None)
}

fn angle_between(a: &M3, b: &M3) -> f64 {
    let d = linalg::mul3(a, &linalg::transpose3(b));
    linalg::norm(linalg::rotation_vector(&d)).to_degrees()
}

struct Shot {
    yaw: f64,
    pitch: f64,
    roll: f64,
    gain: f32,
}

fn run(shots: &[Shot], f: f64, opts: &PanoOptions) -> (lightcraft_merge::pano::PanoResult, Vec<M3>, RgbFrame) {
    let e = env();
    let rs: Vec<M3> = shots.iter().map(|s| rot(s.yaw, s.pitch, s.roll)).collect();
    let frames: Vec<Frame> = shots.iter().zip(&rs).map(|(s, r)| shoot(&e, r, f, 800, 600, s.gain)).collect();
    let t0 = std::time::Instant::now();
    let res = stitch(frames, opts, &no_progress).unwrap();
    eprintln!(
        "stitch {} frames → {}×{} ({:?}) in {:?}; BA rms {:.3} → {:.3} px; fov {:.0}°×{:.0}°",
        shots.len(),
        res.image.width,
        res.image.height,
        res.projection,
        t0.elapsed(),
        res.rms_before,
        res.rms,
        res.fov.0,
        res.fov.1
    );
    (res, rs, e)
}

/// Check the recovered geometry and compare the panorama with the environment rendered through the
/// recovered projection; returns (median, p99, seam): the median and p99 of the log error over
/// covered pixels, and the largest gap between panorama and truth in the 5-column change of mean
/// log luminance.
fn check(res: &lightcraft_merge::pano::PanoResult, rs: &[M3], e: &RgbFrame, f: f64) -> (f32, f32, f32) {
    let cams: Vec<_> = res.cameras.iter().map(|c| c.expect("all frames used")).collect();
    for c in &cams {
        assert!((c.f - f).abs() / f < 0.01, "focal {} vs {f}", c.f);
    }
    for i in 0..cams.len() {
        for j in i + 1..cams.len() {
            let truth = linalg::mul3(&rs[i], &linalg::transpose3(&rs[j]));
            let got = linalg::mul3(&cams[i].r, &linalg::transpose3(&cams[j].r));
            let err = angle_between(&truth, &got);
            assert!(err < 0.1, "relative rotation {i}-{j} off by {err:.3}°");
        }
    }
    // world alignment: recovered world → environment world
    let mut acc = [[0.0; 3]; 3];
    for (c, r) in cams.iter().zip(rs) {
        let m = linalg::mul3(&linalg::transpose3(r), &c.r);
        for a in 0..3 {
            for b in 0..3 {
                acc[a][b] += m[a][b];
            }
        }
    }
    let wmap = linalg::orthonormalize(&acc);
    let (w, h) = (res.image.width, res.image.height);
    let scale = res.focal;
    let (bx, by) = res.origin;
    // the environment rendered through the recovered geometry (alpha 0 where it has no data)
    let mut truth = RgbFrame::new(w, h);
    let mut talpha = li_raster::GrayFrame::new(w, h);
    for y in 0..h {
        for x in 0..w {
            let d = res.projection.inverse(x as f64 + 0.5 + bx, y as f64 + 0.5 + by, scale);
            if let Some(t) = sample_env(e, linalg::apply3(&wmap, d))
                && res.alpha.get(x, y) >= 1.0
            {
                truth.set(x, y, t);
                talpha.set(x, y, 1.0);
            }
        }
    }
    // global level (exposure compensation fixes relative, not absolute, exposure)
    let mut lr: Vec<f32> =
        (0..w * h).filter(|&k| talpha.data[k] > 0.0).map(|k| (res.image.data[k][1] + 0.01).ln() - (truth.data[k][1] + 0.01).ln()).collect();
    lr.sort_by(|a, b| a.total_cmp(b));
    let offset = lr[lr.len() / 2];
    let mut errs = Vec::new();
    let mut emap = RgbFrame::new(w, h);
    for k in 0..w * h {
        if talpha.data[k] == 0.0 {
            continue;
        }
        let (g, t) = (res.image.data[k], truth.data[k]);
        let er = (0..3).map(|c| ((g[c] + 0.01).ln() - offset - (t[c] + 0.01).ln()).abs()).fold(0.0, f32::max);
        errs.push(er);
        emap.data[k] = [er * 5.0, 1.0 - er * 5.0, 0.0];
    }
    if let Ok(dir) = std::env::var("LC_MERGE_DUMP") {
        let tag = format!("{:?}-{}", res.projection, w);
        ppm(&format!("{dir}/{tag}.ppm"), &res.image);
        ppm(&format!("{dir}/{tag}-err.ppm"), &emap);
    }
    // seams: the column-to-column change of mean log luminance must follow the truth's
    let steps = column_steps(&res.image, &talpha);
    let tsteps = column_steps(&truth, &talpha);
    // summed over 5 columns: resampling legitimately spreads a sharp scene edge over neighbours
    let win = |v: &[Option<f32>], x: usize| -> Option<f32> { (x..x + 5).map(|k| v.get(k).copied().flatten()).sum() };
    let seam = (0..steps.len().saturating_sub(5)).filter_map(|x| Some((win(&steps, x)? - win(&tsteps, x)?).abs())).fold(0.0, f32::max);
    errs.sort_by(|a, b| a.total_cmp(b));
    (errs[errs.len() / 2], errs[errs.len() * 99 / 100], seam)
}

fn ppm(path: &str, img: &RgbFrame) {
    let mut b = format!("P6 {} {} 255\n", img.width, img.height).into_bytes();
    for p in &img.data {
        for c in 0..3 {
            b.push((p[c].clamp(0.0, 1.0).powf(1.0 / 2.2) * 255.0) as u8);
        }
    }
    std::fs::write(path, b).unwrap();
}

/// Per column: mean change of log luminance to the next column (where both are covered).
fn column_steps(img: &RgbFrame, alpha: &li_raster::GrayFrame) -> Vec<Option<f32>> {
    let (w, h) = (img.width, img.height);
    (0..w - 1)
        .map(|x| {
            let mut s = 0.0;
            let mut n = 0;
            for y in 0..h {
                if alpha.get(x, y) >= 1.0 && alpha.get(x + 1, y) >= 1.0 {
                    s += (img.get(x + 1, y)[1] + 0.01).ln() - (img.get(x, y)[1] + 0.01).ln();
                    n += 1;
                }
            }
            (n > h / 3).then(|| s / n as f32)
        })
        .collect()
}

#[test]
fn spherical_panorama_recovers_geometry_without_seams() {
    let shots = [
        Shot { yaw: -60.0, pitch: 1.5, roll: 0.8, gain: 1.0 },
        Shot { yaw: -30.0, pitch: -1.0, roll: -0.5, gain: 1.0 },
        Shot { yaw: 0.0, pitch: 0.5, roll: 1.0, gain: 1.0 },
        Shot { yaw: 31.0, pitch: -1.5, roll: 0.0, gain: 1.3 }, // auto exposure drifted
        Shot { yaw: 61.0, pitch: 1.0, roll: -1.0, gain: 1.0 },
    ];
    let f = 700.0;
    let opts = PanoOptions { projection: Projection::Spherical, max_megapixels: 100.0, ..Default::default() };
    let (res, rs, e) = run(&shots, f, &opts);
    assert_eq!(res.used.len(), 5);
    assert!(res.rms < 0.5, "BA rms {}", res.rms);
    assert!((res.fov.0 - 182.0).abs() < 8.0, "fov {:?}", res.fov);
    // exposure compensation undid the 1.3× drift (relative to its neighbours)
    let g = &res.gains;
    let rel = g[3] / ((g[2] + g[4]) / 2.0);
    assert!((rel - 1.0 / 1.3).abs() < 0.03, "gains {g:?}");
    let (med, p99, seam) = check(&res, &rs, &e, f);
    eprintln!("log error vs environment: median {med:.4}, p99 {p99:.4}, seam step {seam:.4}");
    assert!(med < 0.02 && p99 < 0.15, "median {med}, p99 {p99}");
    // (an unblended 1.3× exposure seam would be a step of ln 1.3 ≈ 0.26)
    assert!(seam < 0.05, "a column step of {seam} beyond the scene's suggests a seam");
}

#[test]
fn auto_projection_and_finishing() {
    let shots = [
        Shot { yaw: -22.0, pitch: 0.5, roll: 0.3, gain: 1.0 },
        Shot { yaw: 0.0, pitch: -0.4, roll: 0.0, gain: 1.0 },
        Shot { yaw: 21.0, pitch: 0.8, roll: -0.4, gain: 1.0 },
    ];
    let f = 800.0;
    let (res, rs, e) = run(&shots, f, &PanoOptions { projection: Projection::Auto, auto_crop: true, max_megapixels: 100.0, ..Default::default() });
    assert_eq!(res.projection, Projection::Perspective, "a ~90° set is shown rectilinear");
    let (med, p99, seam) = check(&res, &rs, &e, f);
    eprintln!("perspective: median {med:.4}, p99 {p99:.4}, seam step {seam:.4}");
    assert!(med < 0.02 && p99 < 0.1 && seam < 0.05);
    // the recorded 35 mm-equivalent focal length is the panorama's own: over the canvas diagonal
    // it is the shots' focal length (the canvas is at their resolution)
    let f35 = res.metadata.focal_length_35mm.expect("a 35 mm-equivalent focal length");
    let f_canvas = f35 * (res.image.width as f64).hypot(res.image.height as f64) / 36f64.hypot(24.0);
    assert!((f_canvas / f - 1.0).abs() < 0.02, "{f35} mm equivalent is {f_canvas} px over the canvas, the shots' is {f} px");
    let c = res.crop.expect("auto crop");
    assert!(c[2] * c[3] > 0.6, "crop {c:?}");
    let (w, h) = (res.image.width as f64, res.image.height as f64);
    for y in (c[1] * h) as usize..((c[1] + c[3]) * h) as usize {
        for x in (c[0] * w) as usize..((c[0] + c[2]) * w) as usize {
            assert!(res.alpha.get(x, y) >= 0.999, "crop must be inside the image data");
        }
    }
    // boundary warp fills the canvas; cylindrical also works
    let (warped, _, _) =
        run(&shots, f, &PanoOptions { projection: Projection::Cylindrical, boundary_warp: 100.0, fill_edges: true, ..Default::default() });
    let cover = warped.alpha.data.iter().filter(|a| **a >= 0.5).count() as f64 / warped.alpha.data.len() as f64;
    assert!(cover > 0.97, "boundary warp coverage {cover}");
    assert!(warped.image.data.iter().all(|p| p.iter().all(|v| v.is_finite())));
}

#[test]
fn panoramas_carry_no_source_lens_model() {
    let shots = [Shot { yaw: -12.0, pitch: 0.5, roll: 0.3, gain: 1.0 }, Shot { yaw: 12.0, pitch: -0.4, roll: 0.0, gain: 1.0 }];
    let e = env();
    let lens = lightcraft_meta::SonyLensCorrection {
        distortion: vec![-100, 0, 417],
        ca_red: vec![128, 256, 640],
        ca_blue: vec![512, 0, -256],
        vignetting: vec![0, 32, 6144],
    };
    let frames: Vec<Frame> = shots
        .iter()
        .map(|s| {
            let mut frame = shoot(&e, &rot(s.yaw, s.pitch, s.roll), 800.0, 800, 600, s.gain);
            frame.metadata.sony = Some(lightcraft_meta::SonyMetadata { lens_correction: Some(lens.clone()), ..Default::default() });
            frame
        })
        .collect();
    let res = stitch(frames, &PanoOptions { projection: Projection::Perspective, ..Default::default() }, &no_progress).unwrap();
    assert!(res.metadata.lens_corrections_baked);
    assert!(res.metadata.sony.is_some_and(|sony| sony.lens_correction.is_none()));
}

#[test]
fn unrelated_photos_do_not_stitch() {
    let a = lightcraft_scenes::demo_library();
    let frames: Vec<Frame> = a.iter().take(2).map(|s| Frame::from_linear_rec2020(s.render(400, 300), None)).collect();
    assert!(stitch(frames, &PanoOptions::default(), &no_progress).is_err());
}

#[test]
fn highlights_clipped_at_different_exposures_share_one_level() {
    // Windows far brighter than any frame holds, so every frame clips. The third frame was exposed
    // 1.6× brighter, so its clipped samples compensate to a lower level than the others'.
    let mut e = env().map(|p| p.map(|v| v * 0.35));
    for (x0, x1) in [(780, 900), (1320, 1500)] {
        for y in 360..480 {
            for x in x0..x1 {
                e.set(x, y, [3.0; 3]);
            }
        }
    }
    let shots = [
        Shot { yaw: -22.0, pitch: 0.5, roll: 0.3, gain: 1.0 },
        Shot { yaw: 0.0, pitch: -0.4, roll: 0.0, gain: 1.0 },
        Shot { yaw: 21.0, pitch: 0.8, roll: -0.4, gain: 1.6 },
    ];
    let frames: Vec<Frame> = shots
        .iter()
        .map(|s| {
            // Raw frames: camera RGB that saturates on the sensor.
            let mut frame = shoot(&e, &rot(s.yaw, s.pitch, s.roll), 800.0, 800, 600, s.gain);
            frame.image = frame.image.map(|p| p.map(|v| v.min(1.0)));
            frame.clip = lightcraft_merge::frame::detect_clip(&frame.image);
            frame.raw = true;
            frame
        })
        .collect();
    let res =
        stitch(frames, &PanoOptions { projection: Projection::Perspective, max_megapixels: 100.0, ..Default::default() }, &no_progress).unwrap();
    assert_eq!(res.used.len(), 3);
    let g = &res.gains;
    assert!((g[2] / g[1] - 1.0 / 1.6).abs() < 0.05, "gains {g:?}");
    let clip = res.clip.unwrap();
    assert!(clip.is_finite() && clip > 0.0);
    // Everything brighter than the scene is a window: it must sit at the panorama's clip level,
    // not at the 1/1.6 level the third frame's clipped samples compensate to.
    let window: Vec<_> = res.image.data.iter().zip(&res.alpha.data).filter(|(p, a)| **a >= 1.0 && p[1] > 0.5 * clip).map(|(p, _)| *p).collect();
    let at_clip = window.iter().filter(|p| p.iter().all(|v| *v >= 0.99 * clip)).count();
    assert!(window.len() > 5000, "window pixels {}", window.len());
    assert!(at_clip as f64 > 0.95 * window.len() as f64, "{at_clip} of {} window pixels at the clip level", window.len());
}

#[test]
fn float_frames_keep_highlights_above_the_white_level() {
    // Scene-linear EXR or float TIFF frames hold windows at 3× their white level, unclipped.
    let mut e = env().map(|p| p.map(|v| v * 0.35));
    for (x0, x1) in [(780, 900), (1320, 1500)] {
        for y in 360..480 {
            for x in x0..x1 {
                e.set(x, y, [3.0; 3]);
            }
        }
    }
    let shots = [
        Shot { yaw: -22.0, pitch: 0.5, roll: 0.3, gain: 1.0 },
        Shot { yaw: 0.0, pitch: -0.4, roll: 0.0, gain: 1.0 },
        Shot { yaw: 21.0, pitch: 0.8, roll: -0.4, gain: 1.0 },
    ];
    let frames: Vec<Frame> = shots.iter().map(|s| shoot(&e, &rot(s.yaw, s.pitch, s.roll), 800.0, 800, 600, s.gain)).collect();
    assert!(frames.iter().all(|f| !f.raw && f.clip < 1.0), "float frames read as clipped at their white level");
    let res =
        stitch(frames, &PanoOptions { projection: Projection::Perspective, max_megapixels: 100.0, ..Default::default() }, &no_progress).unwrap();
    assert_eq!(res.used.len(), 3);
    assert_eq!(res.clip, None);
    let window: Vec<f32> = res.image.data.iter().zip(&res.alpha.data).filter(|(p, a)| **a >= 1.0 && p[1] > 1.5).map(|(p, _)| p[1]).collect();
    assert!(window.len() > 5000, "window pixels above the white level: {}", window.len());
    let mut sorted = window.clone();
    sorted.sort_by(f32::total_cmp);
    let median = sorted[sorted.len() / 2];
    assert!((median - 3.0).abs() < 0.3, "window median {median}");
}

#[test]
fn minified_panorama_filters_fine_gratings() {
    let image = RgbFrame::from_fn(640, 400, |x, y| {
        if (160..480).contains(&x) && (100..300).contains(&y) {
            [0.5 + 0.4 * (std::f32::consts::TAU * 0.45 * x as f32).cos(); 3]
        } else {
            // Distinct, deterministic corners register the otherwise repetitive grating.
            let value = ((x / 11 * 73 + y / 13 * 127 + (x / 11) * (y / 13) * 17) % 251) as f32 / 251.0;
            [0.1 + value * 0.7; 3]
        }
    });
    let frames = vec![Frame::from_linear_rec2020(image.clone(), None), Frame::from_linear_rec2020(image, None)];
    let result =
        stitch(frames, &PanoOptions { projection: Projection::Perspective, max_megapixels: 0.09216, ..Default::default() }, &no_progress).unwrap();
    let camera = result.cameras[0].as_ref().unwrap();
    let mut count = 0;
    let mut squared = 0.0;
    for y in 0..result.image.height {
        for x in 0..result.image.width {
            let direction = result.projection.inverse(x as f64 + 0.5 + result.origin.0, y as f64 + 0.5 + result.origin.1, result.focal);
            let Some((sx, sy)) = camera.project(direction) else { continue };
            if (180.0..460.0).contains(&sx) && (120.0..280.0).contains(&sy) {
                let error = f64::from(result.image.get(x, y)[0]) - 0.5;
                squared += error * error;
                count += 1;
            }
        }
    }
    assert!(count > 1000, "grating samples: {count}");
    let rms = (squared / f64::from(count)).sqrt();
    assert!(rms < 0.06, "aliased grating RMS {rms}");
}

/// A few frames can settle the fitted focal length below the lens's, and a canvas sized from it
/// holds fewer pixels than the photos. EXIF's focal length sets the native scale (upstream
/// LightCraft fe632e05).
#[test]
fn the_lens_focal_length_sets_the_native_scale() {
    let e = env();
    let f = 800.0; // what the frames were shot with: the fit settles near it
    let lens = 960.0; // what EXIF says, on an 800-pixel long edge
    let shots = [
        Shot { yaw: -22.0, pitch: 0.5, roll: 0.3, gain: 1.0 },
        Shot { yaw: 0.0, pitch: -0.4, roll: 0.0, gain: 1.0 },
        Shot { yaw: 21.0, pitch: 0.8, roll: -0.4, gain: 1.0 },
    ];
    let frames: Vec<Frame> = shots
        .iter()
        .map(|s| {
            let mut frame = shoot(&e, &rot(s.yaw, s.pitch, s.roll), f, 800, 600, s.gain);
            frame.metadata.focal_length_35mm = Some(lens / 800.0 * 36.0);
            frame
        })
        .collect();
    let res = stitch(frames, &PanoOptions { projection: Projection::Spherical, ..Default::default() }, &no_progress).unwrap();
    assert_eq!(res.used.len(), 3, "all three frames must connect: {:?}", res.used);
    assert!((res.focal / lens - 1.0).abs() < 0.01, "output focal {} for a {lens} px lens", res.focal);
    // a spherical canvas is the field of view at the output focal length
    let native = res.fov.0.to_radians() * lens;
    assert!((res.image.width as f64 / native - 1.0).abs() < 0.02, "canvas {} px wide for {native} px at the lens's focal length", res.image.width);
}

/// A caller that holds a panorama to its memory needs its real size, which overlapping photos make
/// smaller than the sum of their pixels. `stitch_with` reports it before any photo is projected, and
/// its refusal ends the stitch.
#[test]
fn the_canvas_size_is_reported_before_the_stitch_and_a_refusal_ends_it() {
    let e = env();
    let shots = [(-8.0, 0.5, 0.3), (0.0, -0.4, 0.0), (8.0, 0.8, -0.4)];
    let frames = || -> Vec<Frame> { shots.iter().map(|&(y, p, r)| shoot(&e, &rot(y, p, r), 800.0, 800, 600, 1.0)).collect() };
    let opts = PanoOptions { projection: Projection::Perspective, ..Default::default() };
    let sum = 3.0 * 800.0 * 600.0 / 1e6;
    let seen = std::sync::Mutex::new(Vec::new());
    let res = stitch_with(frames(), &opts, &no_progress, &|mp| {
        seen.lock().unwrap().push(mp);
        Ok(())
    })
    .unwrap();
    let seen = seen.into_inner().unwrap();
    assert_eq!(seen.len(), 1);
    assert!(seen[0] < sum, "overlapping photos: a canvas of {} MP under their {sum} MP", seen[0]);
    assert!((seen[0] / res.native_megapixels - 1.0).abs() < 1e-6, "{} MP vs {}", seen[0], res.native_megapixels);
    let err = stitch_with(frames(), &opts, &no_progress, &|_| Err("too big".into())).unwrap_err();
    assert_eq!(err, lightcraft_merge::MergeError::Refused("too big".into()));
}

/// `n` features with random distinct descriptors in two images, the first `inliers` of them moved by `h`
/// and the rest to random places.
fn correspondences(n: usize, inliers: usize, seed: u64, h: Homography) -> [Features; 2] {
    let mut rng = Rng::new(seed);
    let mut a = Features::default();
    let mut b = Features::default();
    for k in 0..n {
        let p = Point::new(80.0 + rng.unit() * 640.0, 60.0 + rng.unit() * 480.0);
        let q = if k < inliers { h.apply(p) } else { Point::new(rng.unit() * 800.0, rng.unit() * 600.0) };
        let desc = std::array::from_fn(|_| rng.unit() as f32);
        for (f, p) in [(&mut a, p), (&mut b, q)] {
            f.points.push(Keypoint { x: p.x as f32, y: p.y as f32, level: 0, angle: 0.0, strength: 1.0 });
            f.desc.push(desc);
        }
    }
    [a, b]
}

#[test]
fn rejected_and_unmatched_pairs_are_reported_in_input_order() {
    let h = Homography([1.0, 0.0, 23.0, 0.0, 1.0, 7.0, 0.0, 0.0, 1.0]);
    let [a, b] = correspondences(104, 31, 1765, h);
    let (pairs, diagnostics) = match_pairs(&[a, b, Features::default()], &[1.0; 3]);
    assert!(pairs.is_empty());
    assert_eq!(diagnostics.iter().map(|d| (d.i, d.j)).collect::<Vec<_>>(), [(0, 1), (0, 2), (1, 2)]);
    assert_eq!((diagnostics[0].matches, diagnostics[0].inliers, diagnostics[0].status), (104, Some(31), PairStatus::Rejected));
    assert_eq!((diagnostics[1].matches, diagnostics[1].inliers, diagnostics[1].status), (0, None, PairStatus::InsufficientMatches));
    let (_, diagnostics) = match_pairs(&correspondences(120, 0, 1, h), &[1.0; 2]);
    assert_eq!((diagnostics[0].inliers, diagnostics[0].status), (None, PairStatus::NoModel));
}

/// A minority of the matches that agrees exactly on one motion, right (the still part of a moving scene)
/// or wrong (a repeated panel 160 px away), looks the same to the verification and is rejected. A slope
/// of 0.15 instead of `8 + 0.3 * matches` would accept every one of these pairs.
#[test]
fn a_minority_of_agreeing_matches_does_not_verify_a_pair() {
    let still = Homography([1.0, 0.01, 23.0, -0.01, 1.0, 7.0, 0.00001, -0.00002, 1.0]);
    let repeated = Homography([1.0, 0.0, 160.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]);
    for (h, n, inliers) in [(still, 104, 31), (still, 136, 36), (still, 100, 30), (still, 140, 30), (repeated, 136, 36)] {
        let (pairs, diagnostics) = match_pairs(&correspondences(n, inliers, 1765, h), &[1.0; 2]);
        assert!(pairs.is_empty(), "{inliers} of {n}");
        assert_eq!((diagnostics[0].matches, diagnostics[0].inliers, diagnostics[0].status), (n, Some(inliers), PairStatus::Rejected));
    }
}

#[test]
fn unrelated_low_overlap_and_ambiguous_pairs_are_not_verified_but_duplicates_are() {
    let h = Homography([1.0, 0.0, 30.0, 0.0, 1.0, 12.0, 0.0, 0.0, 1.0]);
    for seed in 1..=8 {
        for inliers in [0, 8] {
            let (pairs, _) = match_pairs(&correspondences(120, inliers, seed, h), &[1.0; 2]);
            assert!(pairs.is_empty(), "seed {seed}, {inliers} inliers");
        }
    }
    let identity = Homography([1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]);
    let mut duplicates = correspondences(100, 100, 1765, identity);
    assert_eq!(match_pairs(&duplicates, &[1.0; 2]).0.len(), 1);
    for side in &mut duplicates {
        side.desc.fill([1.0; 64]);
    }
    assert!(match_pairs(&duplicates, &[1.0; 2]).0.is_empty(), "identical descriptors are ambiguous");
}

/// Cameras with f = 800 px, 0.2 units apart, and points 1 to 5 units away: the parallax is 32 to 160 px
/// and no rotation explains it, though a slope of 0.15 would accept the pair.
#[test]
fn a_translated_camera_with_multiple_depths_does_not_verify_a_pair() {
    let identity = Homography([1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]);
    let mut views = correspondences(136, 136, 1765, identity);
    let mut rng = Rng::new(987);
    for p in &mut views[1].points {
        p.x -= (160.0 / (1.0 + 4.0 * rng.unit())) as f32;
    }
    let (pairs, diagnostics) = match_pairs(&views, &[1.0; 2]);
    assert!(pairs.is_empty());
    assert!(diagnostics[0].inliers.unwrap() as f64 > 8.0 + 0.15 * 136.0, "{:?}", diagnostics[0]);
}

/// Three overlapping frames connect until a textured band over most of each changes between exposures.
#[test]
fn frames_with_a_large_moving_texture_do_not_connect() {
    let e = env();
    let mut frames: Vec<Frame> = [-22.0, 0.0, 21.0].into_iter().map(|yaw| shoot(&e, &rot(yaw, 0.0, 0.0), 800.0, 800, 600, 1.0)).collect();
    let (cameras, ..) = register(&frames, &no_progress).unwrap();
    assert_eq!(cameras.iter().flatten().count(), 3);
    for (i, frame) in frames.iter_mut().enumerate() {
        let mut rng = Rng::new(1765 + i as u64);
        let cells: Vec<f32> = (0..80 * 36).map(|_| rng.unit() as f32).collect();
        for y in 120..480 {
            for x in 0..800 {
                let v = cells[(y - 120) / 10 * 80 + x / 10] * 0.7 + 0.1;
                frame.image.set(x, y, [v; 3]);
            }
        }
    }
    assert!(matches!(register(&frames, &no_progress), Err(lightcraft_merge::MergeError::NoOverlap(_))));
}
