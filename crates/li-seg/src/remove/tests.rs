//! Ported from Greycard's remove tests (`crates/greycard-ai/src/remove.rs` and
//! `remove/start.rs`, GPL-3.0-or-later); the schedule's expected values are diffusers 0.41.0's.
use super::*;

fn picture(w: usize, h: usize, f: impl Fn(usize, usize) -> [f32; 3]) -> Rgb {
    Frame::from_fn(w, h, f)
}

fn flat(w: usize, h: usize, v: f32) -> Rgb {
    Frame::filled(w, h, [v; 3])
}

fn disk(w: usize, h: usize, cx: f32, cy: f32, r: f32) -> Vec<f32> {
    (0..w * h)
        .map(|i| {
            let (x, y) = ((i % w) as f32 - cx, (i / w) as f32 - cy);
            f32::from(u8::from(x * x + y * y <= r * r))
        })
        .collect()
}

#[test]
fn the_files_are_greycards() {
    // Greycard's `REMOVE` and `REMOVE_FAST` (`crates/greycard-ai/src/registry.rs` at 808317f7).
    let rorem = "https://huggingface.co/jessolmstead/greycard-rorem/resolve/1d63598ef6ff2d1a08ffb0a7b8eb6aa5cd563896/";
    let fast = "https://huggingface.co/jessolmstead/greycard-rorem-fast/resolve/b3551ec94e811043db42dae7ee9fdb11a9e6dc49/";
    let files = |spec: &ModelSpec| spec.files().map(|f| (f.file, f.url.to_owned(), f.bytes, f.sha256)).collect::<Vec<_>>();
    let at = |base: &str, name: &'static str, bytes: u64, sha256: &'static str| (name, format!("{base}{name}"), bytes, sha256);
    assert_eq!(
        files(&MODEL),
        [
            at(rorem, "unet-1024.onnx", 2_521_003, "d81aed3cc00059e60e7c476be8aa679a9c78e3872cc73848bdd01b02c4b5fdf2"),
            at(rorem, "unet-512.onnx", 2_520_999, "0cfff605ed573a5695ccee47b91fec586b03464f421c8ceb37834db2218e9796"),
            at(rorem, "unet.onnx_data", 5_134_931_840, "3c883667b7e45d131d0d45d1339e28d38dfa3c210a3258f2afb637e58cfe50a5"),
            at(rorem, "vae-encoder-512.onnx", 68_427_415, "0d5368ce83a6a6a5cdcac5ffbb082f5102b9557441e7df8436949a0648290ca1"),
            at(rorem, "vae-encoder-1024.onnx", 68_427_415, "8175c93cb33d553325ce940be504a61adca76ec0fbe1ed41c8e5bc46402044e6"),
            at(rorem, "vae-decoder-512.onnx", 99_084_062, "2acf1e075627ec41e68a243f048a5fd0bcee57548dc3b41eef4e5d101b2d8e6a"),
            at(rorem, "vae-decoder-1024.onnx", 99_084_064, "25bcb399f90e732cac2fa8d28c15b61acf2872f095737c870df99160b34e1a7f"),
            at(rorem, "prompt_embeds.f16", 315_392, "739efee6b5c6deb2c4ecf3d1bf8908242e9e1a5b27ae8896d16fc904873b2eb0"),
            at(rorem, "text_embeds.f16", 2_560, "c2e5c4dff874db93dc53e5cc78d9c3fb3789f1342738729eb755c9fe5a2b82fa"),
            at(rorem, "time_ids.f16", 12, "4c84e226abda27b53afd64b62938667278fc0d8b0babc9bbb0c384b49cde554c"),
        ]
    );
    assert_eq!(
        files(&FAST),
        [
            at(fast, "unet-lcm-1024.onnx", 3_419_476, "0b5320148e08fc354f2b4e6b1f2f1927d8fb3c8bf2f522188db193d3ad90f4f2"),
            at(fast, "unet-lcm-512.onnx", 3_419_472, "c12747ce96160ec6ad0c89a941fc70452ad8784d563594183a18a5cb905bfc62"),
            at(fast, "unet-lora.onnx_data", 393_502_720, "2beaa20d700c59e191e51fd1d9a0698110a9354c6ec16b7c570ba96e7bff6d33"),
        ]
    );
    // The prompt constants are the sizes the runner reads.
    assert_eq!(MODEL.companions[6].bytes, 2 * PROMPT as u64);
    assert_eq!(MODEL.companions[7].bytes, 2 * POOLED as u64);
    // Several gigabytes, said as they are.
    assert_eq!(MODEL.download_bytes(), 5_475_314_762);
    assert_eq!(FAST.download_bytes(), 400_341_668);
    for spec in [&MODEL, &FAST] {
        assert_eq!(crate::spec(spec.id), Some(spec));
        assert!(spec.licence.contains("RAIL++-M") && spec.licence.contains("use restrictions"));
    }
}

/// RORem by the sampler asked for where WebGPU runs it, else by the other one, else LaMa.
#[test]
fn rorem_runs_on_webgpu_and_lama_everywhere_else() {
    use Steps::{Euler25, Lcm4};
    for wanted in [Euler25, Lcm4] {
        assert_eq!(sampler(wanted, false, true, true), None, "no WebGPU: LaMa");
        assert_eq!(sampler(wanted, true, false, true), None, "RORem not downloaded: LaMa");
    }
    assert_eq!(sampler(Euler25, true, true, false), Some(Euler25));
    assert_eq!(sampler(Euler25, true, true, true), Some(Euler25));
    assert_eq!(sampler(Lcm4, true, true, true), Some(Lcm4));
    assert_eq!(sampler(Lcm4, true, true, false), Some(Euler25), "the fast files missing: 25 steps");
    assert_eq!(Steps::Euler25.unet(512), "unet-512.onnx");
    assert_eq!(Steps::Lcm4.unet(1024), "unet-lcm-1024.onnx");
    assert!(MODEL.files().any(|f| f.file == Steps::Euler25.unet(1024)));
    assert!(FAST.files().any(|f| f.file == Steps::Lcm4.unet(512)));
}

#[test]
fn without_webgpu_or_its_files_rorem_says_why() {
    let dir = std::env::temp_dir().join(format!("li-seg-rorem-missing-{}", std::process::id()));
    let e = Rorem::load(&dir, Steps::Euler25).err().expect("nothing to load").to_string();
    assert!(e.contains("WebGPU") || e.contains("Download Greycard Remove"), "{e}");
}

#[test]
fn the_window_is_run_at_the_smaller_square_that_holds_it() {
    assert_eq!(size_for(1, 1), Some(512));
    assert_eq!(size_for(512, 300), Some(512));
    assert_eq!(size_for(513, 8), Some(1024));
    assert_eq!(size_for(1024, 1024), Some(1024));
    assert_eq!(size_for(1025, 10), None);
    assert_eq!(size_for(0, 10), None);
    // Taken down by four at most; past that the window is LaMa's.
    assert!(fits(4096, 3000));
    assert!(!fits(4097, 3000));
    assert!(!fits(0, 300));
}

/// diffusers' `EulerDiscreteScheduler` from RORem's own config, `set_timesteps(25)` and the
/// inpainting pipeline's cut at strength 0.99, in float32.
const TIMESTEPS: [f32; 24] = [
    921.0, 881.0, 841.0, 801.0, 761.0, 721.0, 681.0, 641.0, 601.0, 561.0, 521.0, 481.0, 441.0, 401.0, 361.0, 321.0, 281.0, 241.0, 201.0, 161.0, 121.0, 81.0,
    41.0, 1.0,
];
const SIGMAS: [f32; 25] = [
    9.338_079,
    7.562_391,
    6.197_038,
    5.134_433,
    4.297_55,
    3.630_654_3,
    3.093_010_2,
    2.654_545,
    2.292_854_8,
    1.991_091_8,
    1.736_474_4,
    1.519_217_6,
    1.331_763_6,
    1.168_216_5,
    1.023_925_8,
    0.895_172_36,
    0.778_923_8,
    0.672_633_2,
    0.574_050_8,
    0.481_003_28,
    0.391_038_36,
    0.300_580_95,
    0.201_793_57,
    0.041_314_48,
    0.0,
];

#[test]
fn the_schedule_is_diffusers_own() {
    let (ts, sigmas) = schedule(STEPS, STRENGTH);
    assert_eq!(ts, TIMESTEPS);
    assert_eq!(sigmas.len(), SIGMAS.len());
    for (i, (a, b)) in sigmas.iter().zip(SIGMAS).enumerate() {
        assert!((a - b).abs() <= 1e-6 * b.max(1.0), "sigma {i}: {a} against {b}");
    }
    assert_eq!(schedule(STEPS, 1.0).0.len(), STEPS);
}

/// diffusers' `LCMScheduler` from RORem's Euler config, `set_timesteps(4)` and the cut at 0.99:
/// the timesteps and their cumulative alphas.
const LCM_ALL: [usize; 4] = [999, 759, 499, 259];
const LCM_ALPHAS: [f64; 4] = [4.660_095_088e-3, 5.221_289_024e-2, 2.776_694_298e-1, 6.589_752_436e-1];

#[test]
fn the_lcm_schedule_is_diffusers_own() {
    assert_eq!(Lcm::new(LCM_STEPS, STRENGTH).timesteps, LCM_ALL[1..]);
    let all = Lcm::new(LCM_STEPS, 1.0);
    assert_eq!(all.timesteps, LCM_ALL);
    for (i, want) in LCM_ALPHAS.iter().enumerate() {
        let got = all.alpha(i);
        assert!((got - want).abs() <= 1e-6 * want, "{i}: {got} against {want}");
    }
    assert_eq!(Steps::Lcm4.noises(), 3);
    assert_eq!(Steps::Euler25.noises(), 1);
}

/// One LCM step on sin(0.7 i) for the latents and cos(0.3 i) for the UNet's noise, against
/// diffusers' `LCMScheduler.step`: at 759 with the noise torch's seed 0 drew, and at 259, the
/// last, with none.
#[test]
fn an_lcm_step_is_diffusers_own() {
    let sample: Vec<f32> = (0..16).map(|i| (i as f32 * 0.7).sin()).collect();
    let eps: Vec<f32> = (0..16).map(|i| (i as f32 * 0.3).cos()).collect();
    let noise = [
        -1.125_839_8,
        -1.152_360_2,
        -0.250_578_58,
        -0.433_878_8,
        0.848_710_36,
        0.692_009_15,
        -0.316_012_77,
        -2.115_219_4,
        0.322_274_92,
        -1.263_334_8,
        0.349_983_2,
        0.308_133_93,
        0.119_841_51,
        1.237_657_9,
        1.116_777_2,
        -0.247_278_15,
    ];
    let next = [
        -3.201_925,
        -1.638_571_9,
        0.206_624_18,
        0.226_319_94,
        0.680_310_6,
        -0.379_607_08,
        -1.768_420_6,
        -2.929_927_3,
        0.473_650_7,
        0.994_773_5,
        4.035_123_3,
        4.757_647,
        4.085_919_4,
        3.417_526_2,
        1.204_688_2,
        -1.765_562_3,
    ];
    let last = [
        -0.719_38,
        0.106_343_45,
        0.620_217_56,
        0.616_189_4,
        0.151_989_56,
        -0.483_006_83,
        -0.910_224_6,
        -0.847_079_16,
        -0.247_173_19,
        0.671_083_7,
        1.521_503_9,
        1.927_669_5,
        1.697_866_4,
        0.915_309_97,
        -0.098_771_8,
        -0.932_03,
    ];
    let lcm = Lcm::new(LCM_STEPS, STRENGTH);
    for (i, noise, want) in [(0, Some(&noise[..]), next), (2, None, last)] {
        let mut x = sample.clone();
        lcm.step(i, &mut x, &eps, noise);
        for (k, (a, b)) in x.iter().zip(want).enumerate() {
            assert!((a - b).abs() <= 1e-5 * b.abs().max(1.0), "step {i}, {k}: {a} against {b}");
        }
    }
}

/// Both samplers on a stand-in UNet that answers its input as the noise: the same seed makes the
/// same latents, another seed others, and every call sees one of the schedule's timesteps.
#[test]
fn the_samplers_are_the_seeds() {
    let n = 4 * 8 * 8;
    let latents: Vec<f32> = (0..n).map(|i| (i as f32 * 0.37).sin()).collect();
    let run = |steps: Steps, seed| {
        let mut seen = Vec::new();
        let noise = normals(steps.noises() * n, seed);
        let x = sample(steps, &latents, &noise, |input, t| {
            seen.push(t);
            Ok(input.to_vec())
        })
        .unwrap();
        (x, seen)
    };
    let (a, seen) = run(Steps::Lcm4, 7);
    assert_eq!(seen, [759.0, 499.0, 259.0]);
    assert!(a.iter().all(|v| v.is_finite()));
    assert_eq!(a, run(Steps::Lcm4, 7).0);
    assert_ne!(a, run(Steps::Lcm4, 8).0);
    let (b, seen) = run(Steps::Euler25, 7);
    assert_eq!(seen, TIMESTEPS);
    assert!(b.iter().all(|v| v.is_finite()));
    assert_ne!(b, run(Steps::Euler25, 8).0);
    // Too little noise, or a UNet answering the wrong size, is refused.
    assert!(sample(Steps::Lcm4, &latents, &normals(n, 7), |i, _| Ok(i.to_vec())).is_err());
    assert!(sample(Steps::Euler25, &latents, &normals(n, 7), |_, _| Ok(vec![0.0; 3])).is_err());
}

#[test]
fn the_noise_is_the_seeds_and_standard() {
    let a = normals(65_536, 7);
    assert_eq!(a, normals(65_536, 7));
    assert_ne!(a, normals(65_536, 8));
    let mean = a.iter().map(|&v| f64::from(v)).sum::<f64>() / a.len() as f64;
    let var = a.iter().map(|&v| (f64::from(v) - mean).powi(2)).sum::<f64>() / a.len() as f64;
    assert!(mean.abs() < 0.02, "{mean}");
    assert!((var - 1.0).abs() < 0.03, "{var}");
}

#[test]
fn a_thin_stroke_reaches_the_latents() {
    // A stroke 3 pixels wide at rows 10 to 12: every 8 × 8 block it crosses is in the hole.
    let size = 512;
    let hole: Vec<bool> = (0..size * size).map(|i| (10..13).contains(&(i / size))).collect();
    let mask = latent_mask(&hole, size);
    assert_eq!(mask.len(), 64 * 64);
    assert!(mask[64..128].iter().all(|&v| v == 1.0));
    assert_eq!(mask.iter().sum::<f32>(), 64.0);
}

#[test]
fn a_small_window_is_mirrored_out_with_its_hole() {
    let (w, h) = (5, 3);
    let image = picture(w, h, |x, y| [(y * w + x) as f32 / 20.0; 3]);
    let mut hole = vec![0.0; w * h];
    hole[w + 4] = 1.0;
    let (picture, masked, mask) = squared(&image, &hole, 512);
    let n = 512 * 512;
    // Pixel (4, 1) is the hole, and its mirror at (4, 3), and (12, 1) on the next fold.
    for (x, y) in [(4, 1), (4, 3), (12, 1)] {
        assert!(mask[y * 512 + x], "({x}, {y})");
        assert_eq!(masked[y * 512 + x], 0.0);
    }
    assert!(!mask[0]);
    // Mirrored: column 5 is column 3, row 3 is row 1.
    assert_eq!(picture[512 + 5], picture[512 + 3]);
    assert_eq!(picture[3 * 512], picture[512]);
    // In -1 to 1.
    assert_eq!(picture[0], -1.0);
    assert!((picture[2 * n + 2 * 512 + 3] - ((13.0 / 20.0) * 2.0 - 1.0)).abs() < 1e-6);
    // The decoder's square cut back to the window, in 0 to 1.
    let back = cut(&picture, 512, w, h).unwrap();
    assert_eq!(back.dimensions(), (w, h));
    for (a, b) in back.data.iter().zip(&image.data) {
        assert!((a[0] - b[0]).abs() < 1e-6);
    }
    assert!(cut(&picture[..10], 512, w, h).is_err());
}

#[test]
fn the_answer_is_the_picture_outside_and_the_removal_under_the_hole() {
    let (w, h) = (16, 16);
    let image = picture(w, h, |x, y| [((y * w + x) % 7) as f32 / 6.0; 3]);
    let mut hole = vec![0.0; w * h];
    hole[5 * w + 5] = 1.0;
    hole[5 * w + 6] = 0.5;
    let mut decoded = image.clone();
    decoded.set(5, 5, [0.9; 3]);
    decoded.set(6, 5, [0.9; 3]);
    let out = composite(&image, &hole, &decoded).unwrap();
    assert_eq!(out.get(0, 0), image.get(0, 0));
    assert!(out.get(5, 5).iter().all(|v| (v - 0.9).abs() < 1e-5), "{:?}", out.get(5, 5));
    // Half way where the hole is half.
    for (got, p) in out.get(6, 5).iter().zip(image.get(6, 5)) {
        assert!((got - (p + 0.9) / 2.0).abs() < 1e-5);
    }
    // Past 1 outside: clamped, as the fill gives it.
    let out = composite(&flat(w, h, 1.5), &hole, &flat(w, h, 1.0)).unwrap();
    assert_eq!(out.get(0, 0), [1.0; 3]);
}

#[test]
fn a_decoder_answer_far_from_the_picture_is_refused() {
    let (w, h) = (16, 16);
    let image = flat(w, h, 0.5);
    let hole: Vec<f32> = (0..w * h).map(|i| if i < 20 { 1.0 } else { 0.0 }).collect();
    assert!(composite(&image, &hole, &flat(w, h, 0.9)).is_err());
    let mut nan = flat(w, h, 0.5);
    nan.data[0][0] = f32::NAN;
    assert!(composite(&image, &hole, &nan).is_err());
    assert!(composite(&image, &hole, &flat(w, h, 0.51)).is_ok());
    // Stripes a pixel wide, 0.2 apart, have a detail of 0.1 and allow 0.22; to the latents' grid
    // they are grain, so a smooth answer is not asked to follow them.
    let stripes = picture(w, h, |x, _| [if x % 2 == 0 { 0.4 } else { 0.6 }; 3]);
    let d = drift(&stripes, &hole, &flat(w, h, 0.5));
    assert!((d.off - 0.1).abs() < 1e-5, "{d:?}");
    assert_eq!(d.correlation, None);
    assert!(composite(&stripes, &hole, &flat(w, h, 0.5)).is_ok());
    assert!(composite(&image, &hole, &flat(w, h, 0.6)).is_err());
}

/// Stripes 8 pixels wide under a fine checker: the drift bound passes a flat answer and the
/// stripes shifted a stripe over; the correlation of the blocks refuses both, and passes the
/// stripes smoothed of their checker.
#[test]
fn an_answer_that_does_not_follow_the_picture_is_refused() {
    let (w, h) = (32, 32);
    let hole: Vec<f32> = (0..w * h).map(|i| if i < 20 { 1.0 } else { 0.0 }).collect();
    let striped = |shift: usize, checker: f32| {
        picture(w, h, |x, y| [(if ((x + shift) / 8).is_multiple_of(2) { 0.4 } else { 0.6 }) + if (x + y) % 2 == 0 { checker } else { -checker }; 3])
    };
    let stripes = striped(0, 0.15);
    let d = drift(&stripes, &hole, &flat(w, h, 0.5));
    assert!(d.off < bound(d.detail), "inside the bound: {d:?}");
    assert_eq!(d.correlation, Some(0.0), "{d:?}");
    assert!(composite(&stripes, &hole, &flat(w, h, 0.5)).is_err());
    let shifted = striped(8, 0.15);
    assert!(drift(&stripes, &hole, &shifted).correlation.is_some_and(|r| r < -0.9));
    assert!(composite(&stripes, &hole, &shifted).is_err());
    let smooth = striped(0, 0.0);
    assert!(drift(&stripes, &hole, &smooth).correlation.is_some_and(|r| r > 0.99));
    assert!(composite(&stripes, &hole, &smooth).is_ok());
}

/// The decoder a level darker than the picture is brought back to it round the hole.
#[test]
fn a_darker_answer_is_brought_to_the_pictures_level() {
    let (w, h) = (128, 96);
    let hole = disk(w, h, 64.0, 48.0, 20.0);
    let image = flat(w, h, 0.5);
    let level = level(&image, &hole, &flat(w, h, 0.49));
    for c in 0..3 {
        assert_eq!(level.gain[c], 1.0, "a flat ring fits an offset alone");
        assert!((level.offset[c] - 0.01).abs() < 1e-5, "{level:?}");
    }
    let out = composite(&image, &hole, &flat(w, h, 0.49)).unwrap();
    assert!(out.get(64, 48).iter().all(|v| (v - 0.5).abs() < 1e-5));
    assert_eq!(super::level(&image, &vec![0.0; w * h], &image), Level::NONE, "no hole, no ring");
}

#[test]
fn the_decoders_tiles_cover_the_square_and_blend_back() {
    assert_eq!(starts(1024, TILE, OVERLAP), [0, 256, 512]);
    assert_eq!(starts(512, TILE, OVERLAP), [0]);
    let at = starts(1000, 512, 100);
    assert_eq!((at[0], *at.last().unwrap()), (0, 488));
    assert!(at.iter().all(|s| s % 8 == 0));
    let at = starts(1024, TILE, OVERLAP);
    for p in 0..1024 {
        let sum: f32 = at.iter().enumerate().filter(|(_, s)| (**s..**s + TILE).contains(&p)).map(|(k, s)| ramp(&at, k, TILE, p - s)).sum();
        assert!((sum - 1.0).abs() < 1e-6, "{p}: {sum}");
    }
    // Tiles cut from a square and blended back give the square; tiles kept only as far as a
    // narrower window leave the rest empty.
    let (side, tile, channels) = (64, 32, 2);
    let square: Vec<f32> = (0..channels * side * side).map(|i| ((i * 37) % 101) as f32 / 100.0).collect();
    let at = starts(side, tile, 16);
    assert_eq!(at, [0, 16, 32]);
    let back = blend(side, channels, tile, &at, &at, |x, y| Ok(crop(&square, channels, side, x, y, tile))).unwrap();
    assert!(back.iter().zip(&square).all(|(a, b)| (a - b).abs() < 1e-5));
    let part = blend(side, channels, tile, &at[..2], &at, |x, y| Ok(crop(&square, channels, side, x, y, tile))).unwrap();
    for i in 0..side * side {
        if i % side < 48 {
            assert!((part[i] - square[i]).abs() < 1e-5);
        } else {
            assert_eq!(part[i], 0.0);
        }
    }
    assert!(blend(side, channels, tile, &at, &at, |_, _| Ok(vec![0.0; 3])).is_err());
}

/// A window past the run's side is taken down and its fill brought back under the hole alone.
#[test]
fn a_large_window_is_filled_small_and_brought_back_under_the_hole() {
    let (w, h) = (300, 200);
    let image = picture(w, h, |x, _| [x as f32 / w as f32, 0.3, 0.6]);
    let hole = disk(w, h, 150.0, 100.0, 30.0);
    let out = scaled(&image, &hole, 100, |small, small_hole| {
        assert_eq!(small.dimensions(), (100, 67));
        assert_eq!(small_hole.len(), 100 * 67);
        assert!(small_hole.iter().any(|&m| m > 0.0));
        Ok(flat(100, 67, 0.25))
    })
    .unwrap();
    for (i, &m) in hole.iter().enumerate() {
        if m > 0.0 {
            assert!(out.data[i].iter().all(|v| (v - 0.25).abs() < 1e-3), "{:?}", out.data[i]);
        } else {
            assert_eq!(out.data[i], image.data[i]);
        }
    }
    assert!(scaled(&image, &hole, 100, |_, _| Ok(flat(10, 10, 0.0))).is_err(), "an answer of the wrong size");
}

/// Whatever was under the hole, a flat surround fills it flat for the sampler's start.
#[test]
fn the_start_has_nothing_of_what_the_hole_covers() {
    let (w, h) = (90, 70);
    let hole = disk(w, h, 70.0, 55.0, 30.0);
    let image = picture(w, h, |x, y| if hole[y * w + x] > 0.0 { [0.95, 0.42, 0.06] } else { [0.2, 0.4, 0.5] });
    let out = prefilled(&image, &hole);
    for (i, &m) in hole.iter().enumerate() {
        if m > 0.0 {
            assert!(out.data[i].iter().zip([0.2, 0.4, 0.5]).all(|(g, want)| (g - want).abs() < 1e-5), "{i}: {:?}", out.data[i]);
        } else {
            assert_eq!(out.data[i], image.data[i]);
        }
    }
    // Nothing known, nothing to fill from: the picture comes back.
    let image = picture(20, 10, |x, y| [x as f32 / 20.0, y as f32 / 10.0, 0.3]);
    assert_eq!(prefilled(&image, &[1.0; 200]).data, image.data);
}
