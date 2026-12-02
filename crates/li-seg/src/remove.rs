//! Greycard Remove, AI Remove's default: a hole made up by RORem (Li et al., CVPR 2025), SDXL
//! inpainting fine-tuned on removal pairs, in Greycard's ONNX export, where LaMa ([`crate::lama`])
//! would smear. It runs on ONNX Runtime's WebGPU provider alone: on the CPU a removal takes
//! minutes, so where WebGPU is not offered, or RORem is not downloaded, LaMa fills instead
//! ([`sampler`]), as Greycard's Patch does.
//!
//! The arithmetic is diffusers' SDXL inpainting pipeline at guidance 1.0 and the empty prompt,
//! which RORem was trained on, so there is one UNet call a step and no text encoder: the prompt's
//! embeddings are constants among the model's files. Each hole's window ([`lama::repair`]), no
//! side over [`MAX`], is mirrored out to a square of 512 or 1024 ([`size_for`]), the sizes the
//! graphs are exported at; a window up to [`FACTOR`] times that is taken down to [`MAX`] first
//! and its fill brought back up ([`scaled`]), and a larger one is LaMa's. The VAE encoder makes
//! latents of the window with the hole filled smoothly from round it ([`prefilled`]), which the
//! sampler starts from, and of the window with the hole blanked, which the UNet is conditioned on;
//! the hole is taken to the latents' grid ([`latent_mask`]). [`Steps::Euler25`] runs Euler
//! discrete steps over the model's own schedule ([`schedule`]) from [`STRENGTH`], 24 UNet calls;
//! [`Steps::Lcm4`] runs the same UNet with Greycard's LCM LoRA beside its weights ([`FAST`]) by
//! LCM's sampler ([`Lcm`]), 3 calls. The noise comes from the seed ([`normals`]), so a seed makes
//! the same fill each time. The decoder brings the latents back, at 1024 as the 512 graph over
//! overlapping tiles ([`blend`]), which lowers the peak on the card by about a gigabyte.
//!
//! The answer goes under the hole alone, brought first to the picture's level in a ring round it
//! ([`level`]). How far the decoder's answer strays from the picture outside the hole is the check
//! on the WebGPU provider, which answers a card out of memory with finite garbage rather than an
//! error ([`drift`]). One graph is open at a time, about 7 GB of the card at 1024.
//!
//! Ported from Greycard's remove (`crates/greycard-ai/src/remove.rs`, `remove/start.rs` and
//! `remove/scale.rs`, GPL-3.0-or-later, see `docs/PORTS.md`); the model files are its
//! `registry.rs` `REMOVE` and `REMOVE_FAST`. The weights are under the CreativeML Open RAIL++-M
//! License with its use restrictions (`licenses/rorem-NOTICE.txt`).

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use image::GrayImage;
use li_raster::{Filter, Frame};
use tract_onnx::prelude::f16;

use crate::lama::{self, Lama, Rgb};
use crate::ort::{self, Data, Input, Provider, Session, Tensor};
use crate::{Companion, ModelSpec, Task};

mod start;
pub(crate) use start::prefilled;

/// RORem-mixed in Greycard's fp16 export: the UNet at 1024 and 512 over one data file, the VAE's
/// encoder and decoder at each size, and the empty prompt's embeddings (`prompt_embeds.f16`
/// [1, 77, 2048], `text_embeds.f16` [1, 1280], `time_ids.f16` [1, 6]) as raw little-endian fp16.
pub const MODEL: ModelSpec = ModelSpec {
    id: "rorem-mixed-fp16",
    label: "Greycard Remove",
    file: "unet-1024.onnx",
    companions: &[
        Companion {
            file: "unet-512.onnx",
            url: "https://huggingface.co/jessolmstead/greycard-rorem/resolve/1d63598ef6ff2d1a08ffb0a7b8eb6aa5cd563896/unet-512.onnx",
            bytes: 2_520_999,
            sha256: "0cfff605ed573a5695ccee47b91fec586b03464f421c8ceb37834db2218e9796",
        },
        Companion {
            file: "unet.onnx_data",
            url: "https://huggingface.co/jessolmstead/greycard-rorem/resolve/1d63598ef6ff2d1a08ffb0a7b8eb6aa5cd563896/unet.onnx_data",
            bytes: 5_134_931_840,
            sha256: "3c883667b7e45d131d0d45d1339e28d38dfa3c210a3258f2afb637e58cfe50a5",
        },
        Companion {
            file: "vae-encoder-512.onnx",
            url: "https://huggingface.co/jessolmstead/greycard-rorem/resolve/1d63598ef6ff2d1a08ffb0a7b8eb6aa5cd563896/vae-encoder-512.onnx",
            bytes: 68_427_415,
            sha256: "0d5368ce83a6a6a5cdcac5ffbb082f5102b9557441e7df8436949a0648290ca1",
        },
        Companion {
            file: "vae-encoder-1024.onnx",
            url: "https://huggingface.co/jessolmstead/greycard-rorem/resolve/1d63598ef6ff2d1a08ffb0a7b8eb6aa5cd563896/vae-encoder-1024.onnx",
            bytes: 68_427_415,
            sha256: "8175c93cb33d553325ce940be504a61adca76ec0fbe1ed41c8e5bc46402044e6",
        },
        Companion {
            file: "vae-decoder-512.onnx",
            url: "https://huggingface.co/jessolmstead/greycard-rorem/resolve/1d63598ef6ff2d1a08ffb0a7b8eb6aa5cd563896/vae-decoder-512.onnx",
            bytes: 99_084_062,
            sha256: "2acf1e075627ec41e68a243f048a5fd0bcee57548dc3b41eef4e5d101b2d8e6a",
        },
        Companion {
            file: "vae-decoder-1024.onnx",
            url: "https://huggingface.co/jessolmstead/greycard-rorem/resolve/1d63598ef6ff2d1a08ffb0a7b8eb6aa5cd563896/vae-decoder-1024.onnx",
            bytes: 99_084_064,
            sha256: "25bcb399f90e732cac2fa8d28c15b61acf2872f095737c870df99160b34e1a7f",
        },
        Companion {
            file: "prompt_embeds.f16",
            url: "https://huggingface.co/jessolmstead/greycard-rorem/resolve/1d63598ef6ff2d1a08ffb0a7b8eb6aa5cd563896/prompt_embeds.f16",
            bytes: 315_392,
            sha256: "739efee6b5c6deb2c4ecf3d1bf8908242e9e1a5b27ae8896d16fc904873b2eb0",
        },
        Companion {
            file: "text_embeds.f16",
            url: "https://huggingface.co/jessolmstead/greycard-rorem/resolve/1d63598ef6ff2d1a08ffb0a7b8eb6aa5cd563896/text_embeds.f16",
            bytes: 2_560,
            sha256: "c2e5c4dff874db93dc53e5cc78d9c3fb3789f1342738729eb755c9fe5a2b82fa",
        },
        Companion {
            file: "time_ids.f16",
            url: "https://huggingface.co/jessolmstead/greycard-rorem/resolve/1d63598ef6ff2d1a08ffb0a7b8eb6aa5cd563896/time_ids.f16",
            bytes: 12,
            sha256: "4c84e226abda27b53afd64b62938667278fc0d8b0babc9bbb0c384b49cde554c",
        },
    ],
    bytes: 2_521_003,
    sha256: "d81aed3cc00059e60e7c476be8aa679a9c78e3872cc73848bdd01b02c4b5fdf2",
    url: "https://huggingface.co/jessolmstead/greycard-rorem/resolve/1d63598ef6ff2d1a08ffb0a7b8eb6aa5cd563896/unet-1024.onnx",
    size: MAX,
    isnet: false,
    licence: LICENCE,
    task: Task::Inpaint,
    group: None,
    about: "Removes what you brush and makes up what was behind it with RORem, a diffusion model, on a GPU through WebGPU. Without WebGPU, AI Remove uses LaMa.",
};

/// Greycard's LCM LoRA for [`MODEL`], distilled at 1024 on the empty prompt: two UNet graphs that
/// read [`MODEL`]'s `unet.onnx_data` and their own `unet-lora.onnx_data`, so it runs only beside it.
pub const FAST: ModelSpec = ModelSpec {
    id: "rorem-mixed-fast-fp16",
    label: "Greycard Remove · Fast",
    file: "unet-lcm-1024.onnx",
    companions: &[
        Companion {
            file: "unet-lcm-512.onnx",
            url: "https://huggingface.co/jessolmstead/greycard-rorem-fast/resolve/b3551ec94e811043db42dae7ee9fdb11a9e6dc49/unet-lcm-512.onnx",
            bytes: 3_419_472,
            sha256: "c12747ce96160ec6ad0c89a941fc70452ad8784d563594183a18a5cb905bfc62",
        },
        Companion {
            file: "unet-lora.onnx_data",
            url: "https://huggingface.co/jessolmstead/greycard-rorem-fast/resolve/b3551ec94e811043db42dae7ee9fdb11a9e6dc49/unet-lora.onnx_data",
            bytes: 393_502_720,
            sha256: "2beaa20d700c59e191e51fd1d9a0698110a9354c6ec16b7c570ba96e7bff6d33",
        },
    ],
    bytes: 3_419_476,
    sha256: "0b5320148e08fc354f2b4e6b1f2f1927d8fb3c8bf2f522188db193d3ad90f4f2",
    url: "https://huggingface.co/jessolmstead/greycard-rorem-fast/resolve/b3551ec94e811043db42dae7ee9fdb11a9e6dc49/unet-lcm-1024.onnx",
    size: MAX,
    isnet: false,
    licence: LICENCE,
    task: Task::Inpaint,
    group: None,
    about: "Greycard Remove in four steps instead of 25: quicker, rougher on large areas. Needs Greycard Remove's files and a GPU with WebGPU.",
};

/// The weights' licence. SDXL's CreativeML Open RAIL++-M carries through RORem's fine-tune with its
/// use restrictions, which bind whoever uses the model.
const LICENCE: &str = "CreativeML Open RAIL++-M, with use restrictions (RORem, Li et al.; ONNX export by Greycard)";

/// The longest side of a window run as it is, the larger export's.
pub const MAX: usize = 1024;
/// The square sizes the graphs are exported at.
const SIZES: [usize; 2] = [512, 1024];
/// The most a window is taken down by: past [`FACTOR`] × [`MAX`] a side, LaMa fills it.
pub const FACTOR: usize = 4;
/// The decoder's tiles at 1024, the smaller export's, and how far neighbours overlap.
const TILE: usize = 512;
const OVERLAP: usize = 256;
/// SDXL's VAE latent scaling factor.
const SCALE: f32 = 0.13025;
/// The schedule's length, and how far into it the image is noised: at 0.99 the first step is
/// skipped.
const STEPS: usize = 25;
const STRENGTH: f64 = 0.99;
/// The 4-step schedule's length, entered at the same [`STRENGTH`].
const LCM_STEPS: usize = 4;
/// The training schedule's length, from which both samplers pick.
const TRAIN: usize = 1000;
/// The LCM LoRA's distillation schedule (`original_inference_steps`): every 20th timestep.
const LCM_ORIGINAL: usize = 50;
/// How LCM's boundary scalings stretch a timestep, and the data's standard deviation they assume.
const LCM_TIME_SCALE: f64 = 10.0;
const LCM_SIGMA_DATA: f64 = 0.5;
/// The prompt's embeddings' sizes, as the files hold them.
const PROMPT: usize = 77 * 2048;
const POOLED: usize = 1280;

/// Which sampler and UNet a removal runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Steps {
    /// Euler discrete over 25 steps, RORem's UNet ([`MODEL`]).
    Euler25,
    /// LCM over 4 steps, the UNet with the LCM LoRA ([`FAST`] beside [`MODEL`]).
    Lcm4,
}

impl Steps {
    /// How many latents of noise a removal takes: Euler's one to start from; LCM's that and one
    /// for each call but the last, which re-noises to the next timestep.
    fn noises(self) -> usize {
        match self {
            Steps::Euler25 => 1,
            Steps::Lcm4 => Lcm::new(LCM_STEPS, STRENGTH).timesteps.len(),
        }
    }

    /// The UNet graph a removal by these steps runs at `size`.
    fn unet(self, size: usize) -> String {
        match self {
            Steps::Euler25 => format!("unet-{size}.onnx"),
            Steps::Lcm4 => format!("unet-lcm-{size}.onnx"),
        }
    }
}

/// The sampler a removal asked for by `wanted` runs, given whether ONNX Runtime offers WebGPU and
/// which files are downloaded; `None`: LaMa fills. `wanted` where it can run, else the other
/// sampler where that can, else LaMa: Greycard's choice of what makes a Fill.
pub fn sampler(wanted: Steps, webgpu: bool, have_remove: bool, have_fast: bool) -> Option<Steps> {
    let runs = |s: Steps| webgpu && have_remove && (s == Steps::Euler25 || have_fast);
    let other = match wanted {
        Steps::Euler25 => Steps::Lcm4,
        Steps::Lcm4 => Steps::Euler25,
    };
    [wanted, other].into_iter().find(|&s| runs(s))
}

/// Whether ONNX Runtime offers its WebGPU provider here.
pub fn webgpu() -> bool {
    ort::runtime().is_ok_and(|rt| rt.providers().contains(&Provider::WebGpu))
}

/// [`sampler`] for this computer and the files in `models_dir`.
pub fn choice(models_dir: &Path, wanted: Steps) -> Option<Steps> {
    let have = |spec: &ModelSpec| crate::installed_bytes(models_dir, spec).is_some();
    sampler(wanted, webgpu(), have(&MODEL), have(&FAST))
}

/// The model AI Remove offers to download here: Greycard Remove where WebGPU runs it, else LaMa.
pub fn spec_for() -> &'static ModelSpec {
    crate::spec(if webgpu() { MODEL.id } else { lama::MODEL_ID }).expect("both are in MODELS")
}

/// The square a window of `width` × `height` is run at: the smaller export that holds it, or
/// `None` past [`MAX`] or for nothing.
fn size_for(width: usize, height: usize) -> Option<usize> {
    if width == 0 || height == 0 {
        return None;
    }
    SIZES.into_iter().find(|&s| width.max(height) <= s)
}

/// Whether a window of `width` × `height` is RORem's: no side past [`FACTOR`] × [`MAX`].
fn fits(width: usize, height: usize) -> bool {
    width > 0 && height > 0 && width.max(height) <= FACTOR * MAX
}

/// The Euler discrete schedule RORem ships with (scaled linear betas from 0.00085 to 0.012 over
/// 1000 training steps, leading spacing, offset 1), `steps` long and entered at `strength`: the
/// timesteps run, and their sigmas with a final zero.
fn schedule(steps: usize, strength: f64) -> (Vec<f32>, Vec<f32>) {
    let acp = alphas_cumprod();
    let ratio = TRAIN / steps;
    let all: Vec<usize> = (0..steps).rev().map(|i| i * ratio + 1).collect();
    let start = steps - ((steps as f64 * strength) as usize).min(steps);
    let ts = &all[start..];
    let mut sigmas: Vec<f32> = ts.iter().map(|&t| ((1.0 - acp[t]) / acp[t]).sqrt() as f32).collect();
    sigmas.push(0.0);
    (ts.iter().map(|&t| t as f32).collect(), sigmas)
}

/// The training schedule's cumulative products of the alphas.
fn alphas_cumprod() -> Vec<f64> {
    let (b0, b1) = (0.00085f64.sqrt(), 0.012f64.sqrt());
    let mut prod = 1.0f64;
    (0..TRAIN)
        .map(|i| {
            let b = b0 + (b1 - b0) * i as f64 / (TRAIN - 1) as f64;
            prod *= 1.0 - b * b;
            prod
        })
        .collect()
}

/// diffusers' `LCMScheduler` (Luo et al., Latent Consistency Models, 2023) over the same training
/// schedule: `steps` timesteps picked evenly from every 20th training step from 999 down, then cut
/// at `strength` as [`schedule`] is. At 4 and 0.99: 759, 499 and 259.
struct Lcm {
    timesteps: Vec<usize>,
    acp: Vec<f64>,
}

impl Lcm {
    fn new(steps: usize, strength: f64) -> Self {
        let k = TRAIN / LCM_ORIGINAL;
        let origin: Vec<usize> = (1..=LCM_ORIGINAL).rev().map(|i| i * k - 1).collect();
        let all: Vec<usize> = (0..steps).map(|i| origin[i * origin.len() / steps]).collect();
        let start = steps - ((steps as f64 * strength) as usize).min(steps);
        Self { timesteps: all[start..].to_vec(), acp: alphas_cumprod() }
    }

    /// The cumulative alpha at the `i`th timestep run.
    fn alpha(&self, i: usize) -> f64 {
        self.acp[self.timesteps[i]]
    }

    /// The image's latents noised to the first timestep: √ᾱ z + √(1 − ᾱ) ε.
    fn start(&self, latents: &[f32], noise: &[f32]) -> Vec<f32> {
        let a = self.alpha(0);
        let (s, n) = (a.sqrt() as f32, (1.0 - a).sqrt() as f32);
        latents.iter().zip(noise).map(|(z, e)| s * z + n * e).collect()
    }

    /// The `i`th step: the clean latents predicted from the UNet's noise `eps` through the
    /// consistency boundary's scalings, then noised again to the next timestep with `noise`; the
    /// last step gives the prediction alone.
    fn step(&self, i: usize, x: &mut [f32], eps: &[f32], noise: Option<&[f32]>) {
        let a = self.alpha(i);
        let t = self.timesteps[i] as f64 * LCM_TIME_SCALE;
        let sd2 = LCM_SIGMA_DATA * LCM_SIGMA_DATA;
        let c_skip = (sd2 / (t * t + sd2)) as f32;
        let c_out = (t / (t * t + sd2).sqrt()) as f32;
        let (sa, sb) = (a.sqrt() as f32, (1.0 - a).sqrt() as f32);
        let next = (i + 1 < self.timesteps.len()).then(|| self.alpha(i + 1));
        for (k, (v, e)) in x.iter_mut().zip(eps).enumerate() {
            let denoised = c_out * ((*v - sb * e) / sa) + c_skip * *v;
            *v = match (next, noise) {
                (Some(an), Some(n)) => an.sqrt() as f32 * denoised + (1.0 - an).sqrt() as f32 * n[k],
                _ => denoised,
            };
        }
    }
}

/// The sampler's loop, from the image's scaled latents and `noise` ([`Steps::noises`] latents of
/// it, one after another) to the clean latents, `unet` answering the noise for its input and a
/// timestep.
fn sample(steps: Steps, latents: &[f32], noise: &[f32], mut unet: impl FnMut(&[f32], f32) -> Result<Vec<f32>>) -> Result<Vec<f32>> {
    let n = latents.len();
    ensure!(noise.len() == steps.noises() * n, "{} noise values for {n} latents and {steps:?}", noise.len());
    let mut call = |x: &[f32], t: f32| -> Result<Vec<f32>> {
        let eps = unet(x, t)?;
        ensure!(eps.len() == n, "{} values from the UNet", eps.len());
        Ok(eps)
    };
    match steps {
        Steps::Euler25 => {
            let (ts, sigmas) = schedule(STEPS, STRENGTH);
            let mut x: Vec<f32> = latents.iter().zip(noise).map(|(z, e)| z + e * sigmas[0]).collect();
            for (i, &t) in ts.iter().enumerate() {
                let scale = 1.0 / (sigmas[i] * sigmas[i] + 1.0).sqrt();
                let input: Vec<f32> = x.iter().map(|&v| v * scale).collect();
                let eps = call(&input, t)?;
                let dt = sigmas[i + 1] - sigmas[i];
                x.iter_mut().zip(&eps).for_each(|(v, e)| *v += dt * e);
            }
            Ok(x)
        }
        Steps::Lcm4 => {
            let lcm = Lcm::new(LCM_STEPS, STRENGTH);
            let mut x = lcm.start(latents, &noise[..n]);
            let calls = lcm.timesteps.len();
            for i in 0..calls {
                let eps = call(&x, lcm.timesteps[i] as f32)?;
                let fresh = (i + 1 < calls).then(|| &noise[(i + 1) * n..(i + 2) * n]);
                lcm.step(i, &mut x, &eps, fresh);
            }
            Ok(x)
        }
    }
}

/// `n` standard normals from `seed`: SplitMix64 (Steele, Lea and Flood, 2014) for the uniforms,
/// two a normal through Box-Muller's cosine.
fn normals(n: usize, seed: u64) -> Vec<f32> {
    let mut state = seed;
    let mut next = move || {
        state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^= z >> 31;
        ((z >> 11) as f64 + 0.5) / (1u64 << 53) as f64
    };
    (0..n)
        .map(|_| {
            let (u, v) = (next(), next());
            ((-2.0 * u.ln()).sqrt() * (std::f64::consts::TAU * v).cos()) as f32
        })
        .collect()
}

/// The hole of a `size` square taken to the latents' grid, `size / 8` a side: a latent is in the
/// hole when any pixel of its 8 × 8 block is, so a stroke thinner than 8 pixels is never missed.
fn latent_mask(hole: &[bool], size: usize) -> Vec<f32> {
    let l = size / 8;
    (0..l * l)
        .map(|i| {
            let (x, y) = (i % l * 8, i / l * 8);
            f32::from(u8::from((y..y + 8).any(|yy| hole[yy * size + x..yy * size + x + 8].contains(&true))))
        })
        .collect()
}

/// Where tiles of `tile` start along a side of `len` so that neighbours overlap by at least
/// `overlap`: evenly spaced from 0 to `len - tile`, on the latents' grid.
fn starts(len: usize, tile: usize, overlap: usize) -> Vec<usize> {
    if len <= tile {
        return vec![0];
    }
    let n = (len - overlap).div_ceil(tile - overlap);
    let span = len - tile;
    (0..n).map(|i| span * i / (n - 1) / 8 * 8).collect()
}

/// The weight of the `i`th sample of the `k`th tile along a side: rising linearly across its
/// overlap with the tile before, falling across its overlap with the one after, 1 elsewhere.
fn ramp(starts: &[usize], k: usize, tile: usize, i: usize) -> f32 {
    let mut w = 1.0f32;
    if k > 0 {
        let up = (starts[k - 1] + tile).saturating_sub(starts[k]);
        if up > 0 {
            w = w.min((i as f32 + 0.5) / up as f32);
        }
    }
    if let Some(&next) = starts.get(k + 1) {
        let down = (starts[k] + tile).saturating_sub(next);
        if down > 0 {
            w = w.min(((tile - i) as f32 - 0.5) / down as f32);
        }
    }
    w
}

/// A `tile` square at (`x0`, `y0`) of planar `channels` × `side` squares.
fn crop(planes: &[f32], channels: usize, side: usize, x0: usize, y0: usize, tile: usize) -> Vec<f32> {
    let mut out = Vec::with_capacity(channels * tile * tile);
    for c in 0..channels {
        for y in y0..y0 + tile {
            let row = c * side * side + y * side + x0;
            out.extend_from_slice(&planes[row..row + tile]);
        }
    }
    out
}

/// A planar `channels` × `side` square made of `run`'s answers for the `tile` squares at `xs` ×
/// `ys`, weighted by the product of their [`ramp`]s and divided by the weights' sum: diffusers'
/// tiled VAE decode with each overlap ramped from both sides. Zero where no tile reaches.
fn blend(side: usize, channels: usize, tile: usize, xs: &[usize], ys: &[usize], mut run: impl FnMut(usize, usize) -> Result<Vec<f32>>) -> Result<Vec<f32>> {
    let n = side * side;
    let mut sum = vec![0.0f32; channels * n];
    let mut weight = vec![0.0f32; n];
    let ramps = |starts: &[usize], k| -> Vec<f32> { (0..tile).map(|i| ramp(starts, k, tile, i)).collect() };
    for (ky, &y0) in ys.iter().enumerate() {
        let wy = ramps(ys, ky);
        for (kx, &x0) in xs.iter().enumerate() {
            let wx = ramps(xs, kx);
            let t = run(x0, y0)?;
            ensure!(t.len() == channels * tile * tile, "{} values for a tile of {tile}", t.len());
            for y in 0..tile {
                for x in 0..tile {
                    let w = wy[y] * wx[x];
                    let d = (y0 + y) * side + x0 + x;
                    weight[d] += w;
                    for c in 0..channels {
                        sum[c * n + d] += w * t[c * tile * tile + y * tile + x];
                    }
                }
            }
        }
    }
    for (d, &w) in weight.iter().enumerate().filter(|(_, w)| **w > 0.0) {
        for c in 0..channels {
            sum[c * n + d] /= w;
        }
    }
    Ok(sum)
}

/// The window mirrored out to a `size` square, as the model takes it: the picture in -1 to 1, the
/// same with the hole blanked to 0, both planar, and the hole, mirrored too so nothing under it
/// shows as known in the margin.
fn squared(image: &Rgb, hole: &[f32], size: usize) -> (Vec<f32>, Vec<f32>, Vec<bool>) {
    let (w, h) = image.dimensions();
    let n = size * size;
    let mut picture = vec![0.0f32; 3 * n];
    let mut masked = vec![0.0f32; 3 * n];
    let mut mask = vec![false; n];
    for y in 0..size {
        let sy = lama::mirror(y, h);
        for x in 0..size {
            let s = sy * w + lama::mirror(x, w);
            let d = y * size + x;
            let m = hole[s] > 0.0;
            mask[d] = m;
            for c in 0..3 {
                let v = image.data[s][c].clamp(0.0, 1.0) * 2.0 - 1.0;
                picture[c * n + d] = v;
                masked[c * n + d] = if m { 0.0 } else { v };
            }
        }
    }
    (picture, masked, mask)
}

/// The decoder's planar square in -1 to 1, cut back to `width` × `height` in 0 to 1.
fn cut(planes: &[f32], size: usize, width: usize, height: usize) -> Result<Rgb> {
    let n = size * size;
    ensure!(planes.len() == 3 * n, "the decoder gave {} values for {size}", planes.len());
    Ok(Frame::from_fn(width, height, |x, y| [0, 1, 2].map(|c| ((planes[c * n + y * size + x] + 1.0) * 0.5).clamp(0.0, 1.0))))
}

/// How far, on average, the decoder's answer outside the hole may stray from the picture before it
/// is taken for garbage, for a window of `detail` ([`Drift::detail`]): the VAE round trip loses
/// fine detail, so honest answers stray with it (Greycard measured off over detail of 0.93 to 1.11
/// end to end); an unrelated picture, which a card out of memory gives, is off by 0.2 or more.
fn bound(detail: f32) -> f32 {
    0.02 + 2.0 * detail
}

/// The least correlation of the answer outside the hole with the picture, on the latents' grid,
/// that is taken for the picture: a flat answer on a busy window, or the picture shifted, are off
/// by little on average but do not follow it.
const CORRELATION: f32 = 0.5;
/// The standard deviation of the picture's block means outside the hole under which no
/// correlation is asked: a flat sky has no structure to follow.
const FLAT: f32 = 0.005;
/// The side of the blocks the correlation is taken over: a latent's.
const BLOCK: usize = 8;

/// The decoder's answer outside the hole against the picture: the mean absolute difference, the
/// picture's mean local gradient there, and the normalised correlation of the two's 8 × 8 block
/// means mostly outside the hole, or `None` where the picture is too flat for it to mean anything.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Drift {
    off: f32,
    detail: f32,
    correlation: Option<f32>,
}

/// [`Drift`] of `decoded` from `image` where `hole` is zero.
fn drift(image: &Rgb, hole: &[f32], decoded: &Rgb) -> Drift {
    let (w, h) = image.dimensions();
    let p = |i: usize, c: usize| image.data[i][c].clamp(0.0, 1.0);
    let (mut off, mut detail, mut n, mut pairs) = (0.0f64, 0.0f64, 0usize, 0usize);
    let bw = w.div_ceil(BLOCK);
    let mut blocks = vec![([0.0f64; 3], [0.0f64; 3], 0usize); bw * h.div_ceil(BLOCK)];
    for (i, _) in hole.iter().enumerate().filter(|(_, m)| **m <= 0.0) {
        let (x, y) = (i % w, i / w);
        let b = &mut blocks[(y / BLOCK) * bw + x / BLOCK];
        b.2 += 1;
        for c in 0..3 {
            b.0[c] += f64::from(p(i, c));
            b.1[c] += f64::from(decoded.data[i][c]);
            off += f64::from((p(i, c) - decoded.data[i][c]).abs());
            if x + 1 < w {
                detail += f64::from((p(i, c) - p(i + 1, c)).abs());
                pairs += 1;
            }
            if y + 1 < h {
                detail += f64::from((p(i, c) - p(i + w, c)).abs());
                pairs += 1;
            }
        }
        n += 3;
    }
    // The blocks at least half outside the hole, by their means: the sums of the picture's, the
    // answer's, their squares and their product, by channel.
    let mut sums = [[0.0f64; 5]; 3];
    let mut k = 0.0f64;
    for (j, (a, b, count)) in blocks.iter().enumerate() {
        let (bx, by) = (j % bw * BLOCK, j / bw * BLOCK);
        let area = (w - bx).min(BLOCK) * (h - by).min(BLOCK);
        if *count == 0 || 2 * count < area {
            continue;
        }
        k += 1.0;
        for (c, s) in sums.iter_mut().enumerate() {
            let (a, b) = (a[c] / *count as f64, b[c] / *count as f64);
            s[0] += a;
            s[1] += b;
            s[2] += a * a;
            s[3] += b * b;
            s[4] += a * b;
        }
    }
    let (mut cov, mut va, mut vb) = (0.0f64, 0.0f64, 0.0f64);
    if k > 0.0 {
        for s in &sums {
            va += s[2] - s[0] * s[0] / k;
            vb += s[3] - s[1] * s[1] / k;
            cov += s[4] - s[0] * s[1] / k;
        }
    }
    let flat = k < 2.0 || (va.max(0.0) / (3.0 * k)).sqrt() < f64::from(FLAT);
    Drift {
        off: if n > 0 { (off / n as f64) as f32 } else { 0.0 },
        detail: if pairs > 0 { (detail / pairs as f64) as f32 } else { 0.0 },
        // A flat answer on a picture that is not flat has no variance, and correlates not at all.
        correlation: (!flat).then(|| if vb <= 1e-12 { 0.0 } else { (cov / (va * vb).sqrt()) as f32 }),
    }
}

/// How wide the ring round the hole is that the answer is matched to the picture in, in the run's
/// pixels, and the radius of the box blur both are low-passed with first, so the grain and the
/// model's own texture stay out of the match.
const RING: usize = 24;
const LOWPASS: usize = 8;
/// The least spread of the answer's low-passed values in the ring, per channel, and the least ring
/// in boxes of the low-pass, for a gain to be fitted as well as an offset; and the gains a fit may
/// give before it is taken for a bad one.
const SPREAD: f64 = 0.1;
const SAMPLES: usize = 16;
const GAINS: (f64, f64) = (0.9, 1.1);

/// A per-channel gain and offset that takes the decoder's answer to the picture's level.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Level {
    gain: [f32; 3],
    offset: [f32; 3],
}

impl Level {
    const NONE: Level = Level { gain: [1.0; 3], offset: [0.0; 3] };

    /// `image` through the gain and offset, clamped to 0 to 1.
    fn apply(&self, image: &Rgb) -> Rgb {
        image.map(|p| [0, 1, 2].map(|c| (p[c] * self.gain[c] + self.offset[c]).clamp(0.0, 1.0)))
    }
}

/// The pixels outside `hole` within `r` of it, a square's reach, in a `width` × `height` window.
fn ring(hole: &[f32], width: usize, height: usize, r: usize) -> Vec<bool> {
    // Dilate by a square: along rows, then along columns, each by the nearest hole pixel's
    // distance in a forward and a backward sweep.
    let reach = |len: usize, at: &dyn Fn(usize) -> bool| -> Vec<bool> {
        let mut near = vec![usize::MAX; len];
        let mut last = None;
        for (i, n) in near.iter_mut().enumerate() {
            if at(i) {
                last = Some(i);
            }
            if let Some(l) = last {
                *n = i - l;
            }
        }
        last = None;
        for i in (0..len).rev() {
            if at(i) {
                last = Some(i);
            }
            if let Some(l) = last {
                near[i] = near[i].min(l - i);
            }
        }
        near.iter().map(|&d| d <= r).collect()
    };
    let mut rows = vec![false; width * height];
    for y in 0..height {
        rows[y * width..(y + 1) * width].copy_from_slice(&reach(width, &|x| hole[y * width + x] > 0.0));
    }
    let mut out = vec![false; width * height];
    for x in 0..width {
        for (y, c) in reach(height, &|y| rows[y * width + x]).into_iter().enumerate() {
            out[y * width + x] = c && hole[y * width + x] <= 0.0;
        }
    }
    out
}

/// `image`'s channels box-blurred by `radius` over the pixels `known` marks, each the mean of the
/// known pixels round it (0 where none is).
fn known_blur(image: &Rgb, known: &[bool], radius: usize) -> Vec<[f64; 3]> {
    let (w, h) = image.dimensions();
    // A summed-area table of the values and of the count, one wider and taller than the window.
    let stride = w + 1;
    let mut table = vec![[0.0f64; 4]; stride * (h + 1)];
    for y in 0..h {
        let mut row = [0.0f64; 4];
        for x in 0..w {
            let i = y * w + x;
            if known[i] {
                for (r, v) in row.iter_mut().zip(image.data[i]) {
                    *r += f64::from(v.clamp(0.0, 1.0));
                }
                row[3] += 1.0;
            }
            let above = table[y * stride + x + 1];
            table[(y + 1) * stride + x + 1] = std::array::from_fn(|k| above[k] + row[k]);
        }
    }
    let mut out = vec![[0.0f64; 3]; w * h];
    for y in 0..h {
        let (y0, y1) = (y.saturating_sub(radius), (y + radius + 1).min(h));
        for x in 0..w {
            let (x0, x1) = (x.saturating_sub(radius), (x + radius + 1).min(w));
            let s: [f64; 4] =
                std::array::from_fn(|k| table[y1 * stride + x1][k] - table[y0 * stride + x1][k] - table[y1 * stride + x0][k] + table[y0 * stride + x0][k]);
            if s[3] > 0.0 {
                out[y * w + x] = [s[0] / s[3], s[1] / s[3], s[2] / s[3]];
            }
        }
    }
    out
}

/// The gain and offset that take `decoded` to `image`'s level, fitted per channel over the
/// [`RING`] round `hole`, both low-passed over the known pixels alone: the fp16 VAE gives the
/// window back a little darker than it went in, which the blend would show as a dark rim. An
/// offset alone by default; a gain as well only where the ring spans a wide range over enough
/// samples, and only within [`GAINS`].
fn level(image: &Rgb, hole: &[f32], decoded: &Rgb) -> Level {
    let (w, h) = image.dimensions();
    let ring = ring(hole, w, h, RING);
    let n = ring.iter().filter(|&&r| r).count();
    if n == 0 || decoded.dimensions() != (w, h) {
        return Level::NONE;
    }
    let known: Vec<bool> = hole.iter().map(|&m| m <= 0.0).collect();
    let (a, b) = (known_blur(decoded, &known, LOWPASS), known_blur(image, &known, LOWPASS));
    let mut level = Level::NONE;
    for c in 0..3 {
        let (mut sx, mut sy, mut sxx, mut sxy) = (0.0f64, 0.0f64, 0.0f64, 0.0f64);
        for (i, _) in ring.iter().enumerate().filter(|(_, r)| **r) {
            let (x, y) = (a[i][c], b[i][c]);
            sx += x;
            sy += y;
            sxx += x * x;
            sxy += x * y;
        }
        let k = n as f64;
        let (mx, my) = (sx / k, sy / k);
        let var = sxx / k - mx * mx;
        let wide = var >= SPREAD * SPREAD && n >= SAMPLES * (2 * LOWPASS + 1).pow(2);
        let fitted = if wide { (sxy / k - mx * my) / var } else { 1.0 };
        let gain = if (GAINS.0..=GAINS.1).contains(&fitted) {
            fitted
        } else {
            log::info!("Greycard Remove: a gain of {fitted:.3} on channel {c} round the hole is past {GAINS:?}; matched by the offset alone");
            1.0
        };
        level.gain[c] = gain as f32;
        level.offset[c] = (my - gain * mx) as f32;
    }
    level
}

/// `image` with `decoded` put in under `hole`, weighted by its values, brought first to the
/// picture's level round the hole ([`level`]); the rest the picture clamped to 0 to 1. An error
/// when the decoder's answer outside the hole strays from the picture past [`bound`], correlates
/// with it under [`CORRELATION`], or is not finite: what a card out of memory gives.
fn composite(image: &Rgb, hole: &[f32], decoded: &Rgb) -> Result<Rgb> {
    ensure!(decoded.data.iter().flatten().all(|v| v.is_finite()), "Greycard Remove's answer is not finite");
    let d = drift(image, hole, decoded);
    ensure!(
        d.off <= bound(d.detail),
        "Greycard Remove gave the picture outside the hole back as something else (off by {:.3} on average, where its detail is {:.3})",
        d.off,
        d.detail
    );
    if let Some(r) = d.correlation.filter(|&r| r.is_nan() || r < CORRELATION) {
        bail!("Greycard Remove gave the picture outside the hole back as something else (a correlation of {r:.3} with it)");
    }
    let leveled = level(image, hole, decoded).apply(decoded);
    let mut out = image.map(|p| p.map(|v| v.clamp(0.0, 1.0)));
    for (i, &m) in hole.iter().enumerate().filter(|(_, m)| **m > 0.0) {
        let a = m.clamp(0.0, 1.0);
        out.data[i] = [0, 1, 2].map(|c| out.data[i][c] + (leveled.data[i][c] - out.data[i][c]) * a);
    }
    if let Some(why) = lama::implausible(image, hole, &out) {
        bail!("Greycard Remove's answer cannot be right: {why}");
    }
    Ok(out)
}

/// `image` with the pixels where `hole` is nonzero made up by `run` at a size whose longer side is
/// `side`: the window taken down by a box filter in linear light and the hole with it (a small
/// pixel in the hole when any it covers is), and the answer brought back up by Lanczos 3 in linear
/// light and put in under `hole` alone, weighted by its values.
fn scaled(image: &Rgb, hole: &[f32], side: usize, run: impl FnOnce(&Rgb, &[f32]) -> Result<Rgb>) -> Result<Rgb> {
    use li_color::transfer::{linear_to_srgb, srgb_to_linear};
    let (w, h) = image.dimensions();
    ensure!(hole.len() == w * h && w > 0 && h > 0, "a hole of {} for a window of {w} × {h}", hole.len());
    let long = w.max(h) as f64;
    let at = |v: usize| ((v as f64 * side as f64 / long).round() as usize).clamp(1, side);
    let (sw, sh) = (at(w), at(h));
    let linear = |f: &Rgb| f.map(|p| p.map(|v| srgb_to_linear(v.clamp(0.0, 1.0))));
    let encoded = |f: &Rgb| f.map(|p| p.map(|v| linear_to_srgb(v.clamp(0.0, 1.0))));
    let small = encoded(&linear(image).resize(sw, sh, Filter::Box));
    let answer = run(&small, &lama::shrink_hole(hole, w, h, sw, sh))?;
    ensure!(answer.dimensions() == (sw, sh), "an answer of {} × {} for {sw} × {sh}", answer.width, answer.height);
    let back = encoded(&linear(&answer).resize(w, h, Filter::Lanczos3));
    let mut out = image.map(|p| p.map(|v| v.clamp(0.0, 1.0)));
    for (i, &m) in hole.iter().enumerate().filter(|(_, m)| **m > 0.0) {
        let a = m.clamp(0.0, 1.0);
        out.data[i] = [0, 1, 2].map(|c| out.data[i][c] + (back.data[i][c] - out.data[i][c]) * a);
    }
    Ok(out)
}

/// RORem ready to run from a models folder: its prompt constants read and the sampler chosen. Its
/// graphs are opened on WebGPU for their part of each removal and dropped after.
pub struct Rorem {
    dir: PathBuf,
    steps: Steps,
    prompt: Vec<f16>,
    pooled: Vec<f16>,
    /// The size conditioning at 1024.
    time_ids: [f32; 6],
}

impl Rorem {
    /// RORem by `steps` from `models_dir`, its files checked: an error that says why when ONNX
    /// Runtime offers no WebGPU or the files are missing or damaged.
    pub fn load(models_dir: &Path, steps: Steps) -> Result<Self> {
        ensure!(webgpu(), "Greycard Remove runs on a GPU through WebGPU, which ONNX Runtime does not offer on this computer.");
        let specs: &[&ModelSpec] = match steps {
            Steps::Euler25 => &[&MODEL],
            Steps::Lcm4 => &[&MODEL, &FAST],
        };
        for spec in specs {
            crate::installed_bytes(models_dir, spec).with_context(|| format!("Download {} in Preferences › AI › On-device Tools first.", spec.label))?;
            crate::verified_bytes(models_dir, spec).with_context(|| format!("{}'s files are damaged. Download it again.", spec.label))?;
        }
        let read = |name: &str, len: usize| -> Result<Vec<f16>> {
            let bytes = std::fs::read(crate::companion_path(models_dir, name)).with_context(|| format!("Greycard Remove could not read {name}"))?;
            ensure!(bytes.len() == 2 * len, "{name} holds {} bytes, not {len} fp16 values", bytes.len());
            Ok(bytes.as_chunks::<2>().0.iter().map(|b| f16::from_le_bytes(*b)).collect())
        };
        let ids = read("time_ids.f16", 6)?;
        Ok(Self {
            dir: models_dir.to_owned(),
            steps,
            prompt: read("prompt_embeds.f16", PROMPT)?,
            pooled: read("text_embeds.f16", POOLED)?,
            time_ids: std::array::from_fn(|i| ids[i].to_f32()),
        })
    }

    /// The graph `name`, opened on WebGPU alone.
    fn open(&self, name: &str) -> Result<Session> {
        let rt = ort::runtime().map_err(|why| anyhow::anyhow!("Greycard Remove needs ONNX Runtime: {why}"))?;
        Session::open_on(rt, crate::companion_path(&self.dir, name), name, &[Provider::WebGpu])
            .with_context(|| format!("Greycard Remove could not open {name} on the GPU"))
    }

    /// `image`, a hole's window in 0 to 1 no side over [`FACTOR`] × [`MAX`], with the pixels where
    /// `hole` is nonzero made up from `seed`; one past [`MAX`] is taken down to it ([`scaled`]).
    fn remove_window(&self, image: &Rgb, hole: &[f32], seed: u64, check: &dyn Fn() -> Result<()>) -> Result<Rgb> {
        let (w, h) = image.dimensions();
        ensure!(fits(w, h) && hole.len() == w * h, "Greycard Remove takes a side of 1 to {}, not {w} × {h}", FACTOR * MAX);
        if w.max(h) <= MAX {
            return self.remove(image, hole, seed, check);
        }
        scaled(image, hole, MAX, |small, small_hole| self.remove(small, small_hole, seed, check))
    }

    /// [`Rorem::remove_window`] for a window no side over [`MAX`].
    fn remove(&self, image: &Rgb, hole: &[f32], seed: u64, check: &dyn Fn() -> Result<()>) -> Result<Rgb> {
        let decoded = self.generate(image, hole, seed, check)?;
        composite(image, hole, &decoded)
    }

    /// The decoder's answer for the whole window.
    fn generate(&self, image: &Rgb, hole: &[f32], seed: u64, check: &dyn Fn() -> Result<()>) -> Result<Rgb> {
        let (w, h) = image.dimensions();
        let size = size_for(w, h).with_context(|| format!("Greycard Remove takes a side of 1 to {MAX}, not {w} × {h}"))?;
        let (l, li) = (size / 8, (size / 8) as i64);
        let stop = || check().is_err();
        let (picture, masked, square) = squared(&prefilled(image, hole), hole, size);
        let mask = latent_mask(&square, size);
        let (image_lat, masked_lat) = {
            let encoder = self.open(&format!("vae-encoder-{size}.onnx"))?;
            let shape = [1, 3, size as i64, size as i64];
            let encode = |data: &[f32]| encoder.run(&[Input { data, shape: &shape }], &stop).map(|o| o.data);
            (encode(&picture)?, encode(&masked)?)
        };
        check()?;
        ensure!(image_lat.len() == 4 * l * l && masked_lat.len() == 4 * l * l, "the encoder gave {} latents for {size}", image_lat.len());
        let half = |v: f32| f16::from_f32(v);
        let mask16: Vec<f16> = mask.iter().copied().map(half).collect();
        let masked16: Vec<f16> = masked_lat.iter().map(|&v| half(v * SCALE)).collect();
        let ids: Vec<f16> = self.time_ids.iter().map(|&v| half(v * size as f32 / 1024.0)).collect();
        let latents: Vec<f32> = image_lat.iter().map(|z| z * SCALE).collect();
        let noise = normals(self.steps.noises() * latents.len(), seed);
        let x = {
            let unet = self.open(&self.steps.unet(size))?;
            sample(self.steps, &latents, &noise, |input, timestep| {
                check()?;
                let mut sample: Vec<f16> = Vec::with_capacity(9 * l * l);
                sample.extend(input.iter().copied().map(half));
                sample.extend_from_slice(&mask16);
                sample.extend_from_slice(&masked16);
                let inputs = [
                    Tensor { name: "sample", data: Data::F16(&sample), shape: &[1, 9, li, li] },
                    Tensor { name: "timestep", data: Data::F32(&[timestep]), shape: &[1] },
                    Tensor { name: "encoder_hidden_states", data: Data::F16(&self.prompt), shape: &[1, 77, 2048] },
                    Tensor { name: "text_embeds", data: Data::F16(&self.pooled), shape: &[1, POOLED as i64] },
                    Tensor { name: "time_ids", data: Data::F16(&ids), shape: &[1, 6] },
                ];
                let out = unet.run_named(&inputs, &[c"out_sample"], &stop)?.pop().context("the UNet returned nothing")?;
                Ok(out.data)
            })?
        };
        check()?;
        ensure!(x.iter().all(|v| v.is_finite()), "Greycard Remove's latents are not finite");
        let unscaled: Vec<f32> = x.iter().map(|v| v / SCALE).collect();
        let planes = if size > TILE {
            let decoder = self.open(&format!("vae-decoder-{TILE}.onnx"))?;
            let (lt, at) = ((TILE / 8) as i64, starts(size, TILE, OVERLAP));
            let within = |side: usize| -> Vec<usize> { at.iter().copied().filter(|&s| s < side).collect() };
            blend(size, 3, TILE, &within(w), &within(h), |x, y| {
                let tile = crop(&unscaled, 4, l, x / 8, y / 8, TILE / 8);
                decoder.run(&[Input { data: &tile, shape: &[1, 4, lt, lt] }], &stop).map(|o| o.data)
            })?
        } else {
            let decoder = self.open(&format!("vae-decoder-{size}.onnx"))?;
            decoder.run(&[Input { data: &unscaled, shape: &[1, 4, li, li] }], &stop)?.data
        };
        check()?;
        cut(&planes, size, w, h)
    }
}

/// `image` repaired under `mask` by Greycard Remove: each hole's window made up by `rorem` from
/// `seed` (each hole its own seed after it), or by `lama` past [`FACTOR`] × [`MAX`] a side. By the
/// mask's coverage when `blend`, else whole where it is nonzero (patch pixels for a compositor
/// that applies the coverage itself). Progress counts holes.
pub fn repair(
    rorem: &Rorem,
    lama: Option<&Lama>,
    image: &Rgb,
    mask: &GrayImage,
    seed: u64,
    blend: bool,
    check: &dyn Fn() -> Result<()>,
    progress: &dyn Fn(usize, usize),
) -> Result<Rgb> {
    let mut holes = 0u64;
    lama::repair(image, mask, check, progress, blend, |crop, hole, deep| {
        let (w, h) = crop.dimensions();
        holes += 1;
        match (fits(w, h), lama) {
            (true, _) => rorem.remove_window(crop, hole, seed.wrapping_add(holes - 1), check),
            (false, Some(lama)) => lama.fill_window(crop, hole, deep, check),
            (false, None) => bail!("An area over {} pixels across is filled by LaMa: download it in Preferences › AI › On-device Tools.", FACTOR * MAX),
        }
    })
}

#[cfg(test)]
mod tests;
