//! Greycard's learned raw denoise: one network that denoises and demosaics the raw mosaic, in
//! three tiers, each with a Bayer network and an X-Trans twin ([`TIERS`]).
//!
//! Ported from Greycard's `crates/greycard-ai/src/denoise.rs` (the tiling, the phase-keeping
//! mirrors, the packing and the plausibility check) and the variance-stabilising transform `Vst`
//! of `crates/greycard-core/src/develop/denoise.rs`, copyright Jess Olmstead, GPL-3.0-or-later;
//! see docs/PORTS.md and licenses/greycard-NOTICE.md. The noise model is measured by its estimator
//! ([`noise`]).
//!
//! A Bayer network's input is `[1, 4, h, w]`: the white-balanced mosaic, each sample stabilised
//! by its colour's noise model (`2x / (sqrt(a x + s0^2) + s0)`), packed as R, G1, G2, B at half
//! resolution from an RGGB phase. An X-Trans network's input is `[1, 1, h, w]`, the stabilised
//! mosaic at full resolution with sample (0, 0) at the canonical phase ([`CANONICAL_XTRANS`]),
//! sides in whole [`XTRANS_STEP`]s. Both answer `[1, 3, H, W]`, stabilised RGB per photosite,
//! inverted with the transform's algebraic inverse. A frame runs in tiles with a margin, mirrored
//! at its edges in a way that keeps the pattern's phase.
//!
//! Local deviations: the samples come before white balance with the gains beside them, and the
//! answer goes back before white balance (camera RGB, as RawNIND's Bayer head answers); one
//! tiling, Greycard's default, on every provider; never on Core ML (Greycard fixes the tile's
//! size and opens an fp16 file for it), and no result cache.

mod noise;

use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use anyhow::{Context, Result, bail, ensure};

use super::Cancelled;
use crate::{ArtifactIdentity, ort};

/// The tiers' model ids in [`crate::MODELS`], fastest first. Each spec's file is the Bayer
/// network and its one companion the X-Trans twin.
pub const TIERS: [&str; 3] = ["greycard-denoise-fast-v19", "greycard-denoise-balanced-v15", "greycard-denoise-best-v20"];

// Greycard's learned raw denoise, one spec per tier: the Bayer network and its X-Trans twin
// (Greycard's registry.rs, DENOISE_*).
pub(crate) const FAST: crate::ModelSpec = crate::ModelSpec {
    id: "greycard-denoise-fast-v19",
    label: "Greycard Fast",
    file: "denoise-v19.onnx",
    companions: &[crate::Companion {
        file: "xtrans-fast.onnx",
        url: "https://huggingface.co/jessolmstead/greycard-denoise/resolve/39bced6dec9a9d61ff07b888d55c814fa3cc9064/xtrans-fast.onnx",
        bytes: 4959937,
        sha256: "ee4100d7899ee523b73b4c1dcc874455d088969ef04484f3c6f7b3fd34a0138f",
    }],
    bytes: 4932834,
    sha256: "319d024a39d3e31c95e99c91bb5c089691707cbf13f4f077c1c6e49d10235c49",
    url: "https://huggingface.co/jessolmstead/greycard-denoise/resolve/0b468a819b7eb3e40280b52d1475713bff3d373b/denoise-v19.onnx",
    size: 1024,
    isnet: false,
    licence: "GPL-3.0-or-later (Greycard denoise, Jess Olmstead)",
    task: crate::Task::MosaicDenoise,
    group: None,
    about: "Greycard's learned raw denoise and demosaic, the speed tier (v19). Bayer and X-Trans raws; runs on ONNX Runtime.",
};

pub(crate) const BALANCED: crate::ModelSpec = crate::ModelSpec {
    id: "greycard-denoise-balanced-v15",
    label: "Greycard Balanced",
    file: "denoise-v15.onnx",
    companions: &[crate::Companion {
        file: "xtrans-balanced.onnx",
        url: "https://huggingface.co/jessolmstead/greycard-denoise/resolve/39bced6dec9a9d61ff07b888d55c814fa3cc9064/xtrans-balanced.onnx",
        bytes: 9071315,
        sha256: "4e171a34abda0cfd2db683138e8b459b9ce3227b2ab494a361a4cf10cb271ed5",
    }],
    bytes: 9037296,
    sha256: "f5845119e0b0ee63c57aad38129aed1c8925e60ec9b7838c6b7a0fa23a84a546",
    url: "https://huggingface.co/jessolmstead/greycard-denoise/resolve/0b468a819b7eb3e40280b52d1475713bff3d373b/denoise-v15.onnx",
    size: 1024,
    isnet: false,
    licence: "GPL-3.0-or-later (Greycard denoise, Jess Olmstead)",
    task: crate::Task::MosaicDenoise,
    group: None,
    about: "Greycard's learned raw denoise and demosaic, the middle tier (v15). Bayer and X-Trans raws; runs on ONNX Runtime.",
};

pub(crate) const BEST: crate::ModelSpec = crate::ModelSpec {
    id: "greycard-denoise-best-v20",
    label: "Greycard Best",
    file: "denoise-v20.onnx",
    companions: &[crate::Companion {
        file: "xtrans-best.onnx",
        url: "https://huggingface.co/jessolmstead/greycard-denoise/resolve/39bced6dec9a9d61ff07b888d55c814fa3cc9064/xtrans-best.onnx",
        bytes: 20345043,
        sha256: "3b483e25841561db314c9f864df3c6179271a9c278f18bdf83e25d9ac02654f0",
    }],
    bytes: 20297204,
    sha256: "c20aed71a45b2a984570e09d8456c54ce8eff43a334b54c7ebb480c21518f9be",
    url: "https://huggingface.co/jessolmstead/greycard-denoise/resolve/0b468a819b7eb3e40280b52d1475713bff3d373b/denoise-v20.onnx",
    size: 1024,
    isnet: false,
    licence: "GPL-3.0-or-later (Greycard denoise, Jess Olmstead)",
    task: crate::Task::MosaicDenoise,
    group: None,
    about: "Greycard's learned raw denoise and demosaic, the quality tier (v20). Bayer and X-Trans raws; runs on ONNX Runtime.",
};

/// Mosaic samples on a tile's side, before the margin.
const DEFAULT_TILE: usize = 1024;
/// Mosaic samples of margin on every side of a tile: more than the network's reach, so seams do
/// not show.
const DEFAULT_MARGIN: usize = 96;
/// An X-Trans tile's side, margins in, is a whole number of these: the pattern's period of 6
/// times the network's 16.
const XTRANS_STEP: usize = 48;
/// In the stabilised space the noise has unit variance, so a denoised sample sits within a unit
/// or so of its input. A tile whose answer is further off on average than this, plus a
/// twentieth of the tile's own range, is not a picture.
const PLAUSIBLE: f32 = 3.0;
const PLAUSIBLE_RANGE: f32 = 0.05;
/// The read-noise variance a silent channel is given (a sigma of 1e-4), so the network sees a
/// finite picture.
const SILENT_B: f32 = 1e-8;

/// The X-Trans layout the networks were trained at, by row (0 red, 1 green, 2 blue).
pub const CANONICAL_XTRANS: [[u8; 6]; 6] =
    [[1, 2, 1, 1, 0, 1], [0, 1, 0, 2, 1, 2], [1, 2, 1, 1, 0, 1], [1, 0, 1, 1, 2, 1], [2, 1, 2, 0, 1, 0], [1, 0, 1, 1, 2, 1]];

/// A raw mosaic: one sample per photosite, levels normalised to 0..1 before white balance.
pub struct Mosaic<'a> {
    pub samples: &'a [f32],
    pub width: usize,
    pub height: usize,
    /// One period of the colour filter (0 red, 1 green, 2 blue), row-major, anchored at sample
    /// (0, 0).
    pub cfa: &'a [u8],
    pub cfa_width: usize,
}

impl Mosaic<'_> {
    fn cfa_height(&self) -> usize {
        self.cfa.len() / self.cfa_width.max(1)
    }

    fn color(&self, x: usize, y: usize) -> usize {
        self.cfa[(y % self.cfa_height()) * self.cfa_width + x % self.cfa_width] as usize
    }

    /// The offset within the period at which the pattern reads as `target` (`n` x `n`, by row)
    /// from its top left, the first in row order.
    fn phase_of<const N: usize>(&self, target: &[[u8; N]; N]) -> Option<(usize, usize)> {
        if (self.cfa_width, self.cfa_height()) != (N, N) {
            return None;
        }
        (0..N)
            .flat_map(|dy| (0..N).map(move |dx| (dx, dy)))
            .find(|&(dx, dy)| (0..N).all(|y| (0..N).all(|x| self.color(x + dx, y + dy) == target[y][x] as usize)))
    }
}

/// The colour filter layouts the networks take.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layout {
    Bayer,
    XTrans,
}

impl Layout {
    /// The layout of `m`'s colour filter, when it is one the networks take: a 2x2 Bayer pattern
    /// at any phase, or X-Trans at any of its 36.
    pub fn of(m: &Mosaic) -> Option<Self> {
        if m.phase_of(&[[0, 1], [1, 2]]).is_some() {
            Some(Self::Bayer)
        } else if m.phase_of(&CANONICAL_XTRANS).is_some() {
            Some(Self::XTrans)
        } else {
            None
        }
    }

    /// The file of tier `spec` whose network takes this layout: the spec's own for Bayer, its
    /// companion for X-Trans.
    pub fn file(self, spec: &crate::ModelSpec) -> Option<&'static str> {
        match self {
            Self::Bayer => Some(spec.file),
            Self::XTrans => spec.companions.first().map(|c| c.file),
        }
    }

    fn channels(self) -> i64 {
        if self == Self::Bayer { 4 } else { 1 }
    }
}

/// Why `m` cannot be denoised by a tier, in words for the person who asked.
const NOT_A_MOSAIC: &str = "Greycard denoise works on Bayer and X-Trans raws; this raw's colour filter is neither. Choose RawNIND for it.";

/// Denoise and demosaic `m` with tier `spec` (one of [`TIERS`]) installed in `models_dir`, on
/// ONNX Runtime: camera RGB per photosite, before white balance. `gains` are the white-balance
/// multipliers (green 1) the network sees the mosaic under; they are taken off its answer.
/// `progress(done, total)` is asked before each tile, and `false` cancels.
pub fn denoise(
    models_dir: &Path,
    spec: &crate::ModelSpec,
    m: &Mosaic,
    gains: [f32; 3],
    progress: &(dyn Fn(usize, usize) -> bool + Sync),
) -> Result<Vec<[f32; 3]>> {
    ensure!(m.samples.len() == m.width * m.height && m.cfa_width > 0, "invalid mosaic");
    ensure!(gains.iter().all(|g| g.is_finite() && *g > 0.0), "invalid white balance");
    let layout = Layout::of(m).context(NOT_A_MOSAIC)?;
    if crate::verified_bytes(models_dir, spec).is_none() {
        bail!("{} is not installed or failed verification. Download it in AI Denoise.", spec.label);
    }
    let file = layout.file(spec).context("the tier has no network for this mosaic")?;
    let session = session(&crate::companion_path(models_dir, file), spec.label)?;
    ensure!(session.input_dims(0).get(1) == Some(&layout.channels()), "{} does not take a {layout:?} mosaic", spec.label);
    let noise = noise::estimate(m, layout);
    let mut net = |input: &[f32], shape: [i64; 4]| -> Result<Vec<f32>> { Ok(session.run(&[ort::Input { data: input, shape: &shape }], &crate::never)?.data) };
    run_tiles(m, layout, gains, noise, Tiling::default(), &mut net, progress)
}

static OPEN: Mutex<Option<(ArtifactIdentity, Arc<ort::Session>)>> = Mutex::new(None);

/// The tier's network open in ONNX Runtime, on its first provider other than Core ML (whose static
/// shapes would send the free tile size to the CPU), kept for the next run of the same file.
fn session(path: &Path, label: &str) -> Result<Arc<ort::Session>> {
    let identity = ArtifactIdentity::read(path)?;
    let mut open = OPEN.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((id, s)) = open.as_ref()
        && *id == identity
    {
        return Ok(s.clone());
    }
    *open = None;
    let rt = ort::runtime().with_context(|| format!("{label} runs on ONNX Runtime"))?;
    let session = Arc::new(ort::Session::open_on(rt, path.to_owned(), label, &ort::without_core_ml(rt.providers()))?);
    *open = Some((identity, session.clone()));
    Ok(session)
}

/// Drops the open network (after its tier is removed). A run in flight keeps its own.
pub(crate) fn forget() {
    *OPEN.lock().unwrap_or_else(PoisonError::into_inner) = None;
}

/// How to cut a frame for the network.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Tiling {
    tile: usize,
    margin: usize,
}

impl Default for Tiling {
    fn default() -> Self {
        Self { tile: DEFAULT_TILE, margin: DEFAULT_MARGIN }
    }
}

impl Tiling {
    /// The Bayer tile and margin: even, and not below 32 and 2.
    fn even(self) -> (usize, usize) {
        (self.tile.max(32) & !1, self.margin.max(2) & !1)
    }

    /// The X-Trans tile and margin: the tile to the nearest whole [`XTRANS_STEP`]s (one at
    /// least), the margin up to whole half steps, so every tile's side is whole steps and starts
    /// at the pattern's phase. The default is 1008 and 96, 1200 a side.
    fn xtrans(self) -> (usize, usize) {
        let half = XTRANS_STEP / 2;
        (((self.tile + half) / XTRANS_STEP).max(1) * XTRANS_STEP, self.margin.max(1).div_ceil(half) * half)
    }
}

/// One channel's variance-stabilising transform for the model `var = a x + b`: the generalised
/// Anscombe transform shifted to be zero at zero, `2x / (sqrt(a x + s0^2) + s0)` with
/// `s0 = sqrt(3a^2/8 + b)`, finite for `a` at zero.
#[derive(Clone, Copy, Debug)]
struct Vst {
    a: f32,
    s0: f32,
}

impl Vst {
    fn new(a: f32, b: f32) -> Self {
        Self { a, s0: (3.0 / 8.0 * a * a + b).sqrt() }
    }

    fn forward(&self, x: f32) -> f32 {
        2.0 * x / ((self.a * x + self.s0 * self.s0).max(0.0).sqrt() + self.s0)
    }

    /// The algebraic inverse, `a d^2 / 4 + d s0`: exact for the transform of a clean signal, what
    /// a denoiser trained on transformed clean targets estimates.
    fn inverse_clean(&self, d: f32) -> f32 {
        self.a * d * d / 4.0 + d * self.s0
    }
}

/// A network run: the input and its shape in, the answer's values out.
type Net<'a> = dyn FnMut(&[f32], [i64; 4]) -> Result<Vec<f32>> + 'a;

/// Every tile of `m` through `net`, the answer in camera RGB per photosite before white balance.
fn run_tiles(
    m: &Mosaic,
    layout: Layout,
    gains: [f32; 3],
    noise: noise::NoiseModel,
    tiling: Tiling,
    net: &mut Net,
    progress: &(dyn Fn(usize, usize) -> bool + Sync),
) -> Result<Vec<[f32; 3]>> {
    let noise = noise.after_gains(gains);
    let vst: [Vst; 3] =
        std::array::from_fn(|c| if noise.a[c] <= 0.0 && noise.b[c] <= 0.0 { Vst::new(0.0, SILENT_B) } else { Vst::new(noise.a[c], noise.b[c]) });
    let mut out = match layout {
        Layout::Bayer => run_bayer(m, gains, &vst, tiling, net, progress)?,
        Layout::XTrans => run_xtrans(m, gains, &vst, tiling, net, progress)?,
    };
    for p in &mut out {
        for c in 0..3 {
            p[c] /= gains[c];
        }
    }
    Ok(out)
}

/// Colour and packed plane of the Bayer site at (`x`, `y`) of an RGGB tile.
fn bayer_site(x: usize, y: usize) -> (usize, usize) {
    [(0, 0), (1, 1), (1, 2), (2, 3)][(y & 1) * 2 + (x & 1)]
}

fn run_bayer(
    m: &Mosaic,
    gains: [f32; 3],
    vst: &[Vst; 3],
    tiling: Tiling,
    net: &mut Net,
    progress: &(dyn Fn(usize, usize) -> bool + Sync),
) -> Result<Vec<[f32; 3]>> {
    let (dx, dy) = m.phase_of(&[[0, 1], [1, 2]]).context(NOT_A_MOSAIC)?;
    let (w, h) = (m.width, m.height);
    ensure!(w >= 4 && h >= 4, "{w}x{h} is too small");
    let (tile, margin) = tiling.even();
    let side = tile + 2 * margin;
    let half = side / 2;
    let mut out = vec![[0.0f32; 3]; w * h];
    // Tile origins in the RGGB frame, whose origin is (dx, dy): the first a block before it, to
    // cover the samples on its near side.
    let total = (h + 2 * dy).div_ceil(tile) * (w + 2 * dx).div_ceil(tile);
    let mut done = 0;
    let mut ty = -2 * dy as isize;
    while ty < h as isize {
        let mut tx = -2 * dx as isize;
        while tx < w as isize {
            if !progress(done, total) {
                return Err(Cancelled.into());
            }
            let (y_in, x_in) = (ty + dy as isize - margin as isize, tx + dx as isize - margin as isize);
            let mut packed = vec![0.0f32; 4 * half * half];
            for yy in 0..side {
                let sy = fold(y_in + yy as isize, h);
                for xx in 0..side {
                    let sx = fold(x_in + xx as isize, w);
                    let (c, plane) = bayer_site(xx, yy);
                    // nothing below black, as the networks were trained
                    packed[plane * half * half + (yy / 2) * half + xx / 2] = vst[c].forward(m.samples[sy * w + sx].max(0.0) * gains[c]);
                }
            }
            let rgb = net(&packed, [1, 4, half as i64, half as i64])?;
            ensure!(rgb.len() == 3 * side * side, "the denoiser returned {} values for a {side}x{side} tile", rgb.len());
            let input_at = |xx: usize, yy: usize| {
                let (c, plane) = bayer_site(xx, yy);
                (packed[plane * half * half + (yy / 2) * half + xx / 2], c)
            };
            if let Some(why) = implausible(&rgb, side, margin, input_at) {
                bail!("the denoiser's answer is not a picture: {why}");
            }
            write_core(&mut out, &rgb, vst, (x_in, y_in), side, margin, (w, h));
            done += 1;
            tx += tile as isize;
        }
        ty += tile as isize;
    }
    if !progress(total, total) {
        return Err(Cancelled.into());
    }
    Ok(out)
}

fn run_xtrans(
    m: &Mosaic,
    gains: [f32; 3],
    vst: &[Vst; 3],
    tiling: Tiling,
    net: &mut Net,
    progress: &(dyn Fn(usize, usize) -> bool + Sync),
) -> Result<Vec<[f32; 3]>> {
    let (dx, dy) = m.phase_of(&CANONICAL_XTRANS).context(NOT_A_MOSAIC)?;
    let (w, h) = (m.width, m.height);
    ensure!(w >= 6 && h >= 6, "{w}x{h} is too small");
    let (tile, margin) = tiling.xtrans();
    let side = tile + 2 * margin;
    let (mirror_x, mirror_y) = (XMirror::new(w, dx), XMirror::new(h, dy));
    // Tile origins at the canonical phase, (dx, dy) and whole tiles from it (a tile and the
    // margin are whole periods), the first at or before the frame's first sample.
    let first = |d: usize| if d == 0 { 0 } else { d as isize - 6 };
    let span = |n: usize, d: usize| (n as isize - first(d)) as usize;
    let total = span(h, dy).div_ceil(tile) * span(w, dx).div_ceil(tile);
    let mut out = vec![[0.0f32; 3]; w * h];
    let mut done = 0;
    let mut oy = first(dy);
    while oy < h as isize {
        let mut ox = first(dx);
        while ox < w as isize {
            if !progress(done, total) {
                return Err(Cancelled.into());
            }
            let (y_in, x_in) = (oy - margin as isize, ox - margin as isize);
            let mut mosaic = vec![0.0f32; side * side];
            for yy in 0..side {
                let sy = mirror_y.at(y_in + yy as isize);
                for xx in 0..side {
                    let sx = mirror_x.at(x_in + xx as isize);
                    let c = CANONICAL_XTRANS[yy % 6][xx % 6] as usize;
                    mosaic[yy * side + xx] = vst[c].forward(m.samples[sy * w + sx].max(0.0) * gains[c]);
                }
            }
            let rgb = net(&mosaic, [1, 1, side as i64, side as i64])?;
            ensure!(rgb.len() == 3 * side * side, "the denoiser returned {} values for a {side}x{side} tile", rgb.len());
            let input_at = |xx: usize, yy: usize| (mosaic[yy * side + xx], CANONICAL_XTRANS[yy % 6][xx % 6] as usize);
            if let Some(why) = implausible(&rgb, side, margin, input_at) {
                bail!("the denoiser's answer is not a picture: {why}");
            }
            write_core(&mut out, &rgb, vst, (x_in, y_in), side, margin, (w, h));
            done += 1;
            ox += tile as isize;
        }
        oy += tile as isize;
    }
    if !progress(total, total) {
        return Err(Cancelled.into());
    }
    Ok(out)
}

/// The tile's core (what its margin does not cover) into `out`, out of the stabilised space. The
/// tile's input window starts at `at` in the frame's samples.
fn write_core(out: &mut [[f32; 3]], rgb: &[f32], vst: &[Vst; 3], at: (isize, isize), side: usize, margin: usize, (w, h): (usize, usize)) {
    for yy in margin..side - margin {
        let sy = at.1 + yy as isize;
        if sy < 0 || sy >= h as isize {
            continue;
        }
        for xx in margin..side - margin {
            let sx = at.0 + xx as isize;
            if sx < 0 || sx >= w as isize {
                continue;
            }
            let o = &mut out[sy as usize * w + sx as usize];
            for c in 0..3 {
                o[c] = vst[c].inverse_clean(rgb[c * side * side + yy * side + xx]);
            }
        }
    }
}

/// Why a tile's answer cannot be right, if it cannot: a value that is not finite, or a core whose
/// samples sit further from the input than any denoiser moves them. `input_at(x, y)` is the
/// tile's stabilised input at a core sample and the colour it is.
fn implausible(rgb: &[f32], side: usize, margin: usize, input_at: impl Fn(usize, usize) -> (f32, usize)) -> Option<String> {
    let (mut sum, mut n) = (0.0f64, 0usize);
    let (mut lo, mut hi) = (f32::INFINITY, f32::NEG_INFINITY);
    for yy in margin..side - margin {
        for xx in margin..side - margin {
            let (input, c) = input_at(xx, yy);
            let out = rgb[c * side * side + yy * side + xx];
            if !out.is_finite() {
                return Some(format!("a value of {out} at ({xx}, {yy})"));
            }
            sum += (out - input).abs() as f64;
            n += 1;
            lo = lo.min(input);
            hi = hi.max(input);
        }
    }
    let mean = sum / n.max(1) as f64;
    let bound = PLAUSIBLE as f64 + PLAUSIBLE_RANGE as f64 * (hi - lo).max(0.0) as f64;
    (mean > bound).then(|| format!("a tile whose answer sits {mean:.1} stabilised units from its input on average"))
}

/// Reflection about the edge samples, which keeps the Bayer phase: `-1` reads `1`, `n` reads
/// `n - 2`.
fn fold(i: isize, n: usize) -> usize {
    let period = 2 * (n as isize - 1);
    let i = i.rem_euclid(period);
    (if i >= n as isize { period - i } else { i }) as usize
}

/// Reflection that keeps the X-Trans phase along one axis of `n` samples whose canonical origin
/// is at `offset`: about the samples nearest each edge whose canonical coordinate is 1 mod 3, the
/// axes the pattern is symmetric about. A frame narrower than the margin folds back and forth
/// between the two. Needs `n` of 6 at least.
struct XMirror {
    n: isize,
    lo: isize,
    hi: isize,
}

impl XMirror {
    fn new(n: usize, offset: usize) -> Self {
        let n = n as isize;
        let lo = ((offset + 1) % 3) as isize;
        Self { n, lo, hi: n - 1 - (n - 1 - lo).rem_euclid(3) }
    }

    fn at(&self, i: isize) -> usize {
        if (0..self.n).contains(&i) {
            return i as usize;
        }
        let span = self.hi - self.lo;
        let j = (i - self.lo).rem_euclid(2 * span);
        (self.lo + if j > span { 2 * span - j } else { j }) as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const GAINS: [f32; 3] = [2.1, 1.0, 1.6];

    fn model() -> noise::NoiseModel {
        noise::NoiseModel { a: [2e-4, 1e-4, 3e-4], b: [1e-6, 2e-6, 4e-6] }
    }

    /// A smooth positive field, different at every sample.
    fn field(w: usize, h: usize) -> Vec<f32> {
        (0..w * h).map(|i| 0.05 + 0.4 * (((i % w) as f32 * 0.37).sin() * 0.5 + 0.5) * (((i / w) as f32 * 0.21).cos() * 0.25 + 0.75)).collect()
    }

    /// The pattern `target` read from offset (`dx`, `dy`): a period whose sample (dx, dy) reads
    /// `target`'s top left.
    fn shifted<const N: usize>(target: &[[u8; N]; N], dx: usize, dy: usize) -> Vec<u8> {
        (0..N * N).map(|k| target[(k / N + N - dy) % N][(k % N + N - dx) % N]).collect()
    }

    /// A stand-in network that answers each site's own (stabilised) input in all three channels.
    fn echo(input: &[f32], shape: [i64; 4]) -> Result<Vec<f32>> {
        let [_, c, h, w] = shape.map(|d| d as usize);
        let side = if c == 4 { 2 * h } else { h };
        let one: Vec<f32> = (0..side * side)
            .map(|i| {
                let (xx, yy) = (i % side, i / side);
                if c == 4 { input[bayer_site(xx, yy).1 * h * w + (yy / 2) * w + xx / 2] } else { input[i] }
            })
            .collect();
        Ok(one.repeat(3))
    }

    /// Runs `m` through [`echo`] at a small tiling, checking that the tiles reported are the tiles
    /// run, and returns each sample's own colour from the answer.
    fn round_trip(m: &Mosaic, layout: Layout, tiling: Tiling) -> Vec<f32> {
        let runs = AtomicUsize::new(0);
        let total = AtomicUsize::new(0);
        let mut net = |input: &[f32], shape: [i64; 4]| {
            runs.fetch_add(1, Ordering::Relaxed);
            echo(input, shape)
        };
        let progress = |_: usize, t: usize| {
            total.store(t, Ordering::Relaxed);
            true
        };
        let out = run_tiles(m, layout, GAINS, model(), tiling, &mut net, &progress).unwrap();
        assert_eq!(runs.load(Ordering::Relaxed), total.load(Ordering::Relaxed), "every tile reported is run once");
        out.iter().enumerate().map(|(i, p)| p[m.color(i % m.width, i / m.width)]).collect()
    }

    #[test]
    fn greycard_bayer_tiles_pack_and_unpack_in_all_four_phases() {
        let bayer = [[0, 1], [1, 2]];
        for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
            let cfa = shifted(&bayer, dx, dy);
            for (w, h) in [(37, 29), (100, 70), (5, 4)] {
                let samples = field(w, h);
                let m = Mosaic { samples: &samples, width: w, height: h, cfa: &cfa, cfa_width: 2 };
                let own = round_trip(&m, Layout::Bayer, Tiling { tile: 32, margin: 8 });
                for (i, (got, want)) in own.iter().zip(&samples).enumerate() {
                    assert!((got - want).abs() < 1e-5, "phase ({dx}, {dy}) {w}x{h} sample {i}: {got} vs {want}");
                }
            }
        }
    }

    #[test]
    fn greycard_xtrans_tiles_keep_the_canonical_phase_at_every_offset() {
        for k in 0..36 {
            let cfa = shifted(&CANONICAL_XTRANS, k % 6, k / 6);
            let (w, h) = (61, 53);
            let samples = field(w, h);
            let m = Mosaic { samples: &samples, width: w, height: h, cfa: &cfa, cfa_width: 6 };
            let own = round_trip(&m, Layout::XTrans, Tiling { tile: 48, margin: 24 });
            for (i, (got, want)) in own.iter().zip(&samples).enumerate() {
                assert!((got - want).abs() < 1e-5, "offset {k} sample {i}: {got} vs {want}");
            }
        }
    }

    #[test]
    fn greycard_margins_mirror_onto_the_same_colour() {
        for n in [4, 7, 30] {
            for i in -40..n as isize + 40 {
                assert_eq!(fold(i, n) as isize % 2, i.rem_euclid(2), "Bayer n {n}, i {i}");
            }
        }
        for n in [6, 13, 50] {
            for offset in 0..6 {
                let mirror = XMirror::new(n, offset);
                let canonical = |i: isize| (i - offset as isize).rem_euclid(6) as usize;
                for i in -60..n as isize + 60 {
                    let at = mirror.at(i) as isize;
                    for row in CANONICAL_XTRANS {
                        assert_eq!(row[canonical(at)], row[canonical(i)], "n {n}, offset {offset}, i {i} reads {at}");
                    }
                }
            }
        }
    }

    #[test]
    fn greycard_tiers_take_bayer_and_x_trans_only() {
        let at = |cfa: &[u8], cfa_width: usize| Layout::of(&Mosaic { samples: &[], width: 0, height: 0, cfa, cfa_width });
        for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
            assert_eq!(at(&shifted(&[[0, 1], [1, 2]], dx, dy), 2), Some(Layout::Bayer));
        }
        for k in 0..36 {
            assert_eq!(at(&shifted(&CANONICAL_XTRANS, k % 6, k / 6), 6), Some(Layout::XTrans));
        }
        // the X-Trans layout as Local Image's raw decoder writes it
        let ours: Vec<u8> = ["GGRGGB", "GGBGGR", "BRGRBG", "GGBGGR", "GGRGGB", "RBGBRG"]
            .concat()
            .bytes()
            .map(|b| match b {
                b'R' => 0,
                b'G' => 1,
                _ => 2,
            })
            .collect();
        assert_eq!(at(&ours, 6), Some(Layout::XTrans));
        // greens in one column, four greens, a 4x4 quad Bayer
        assert_eq!(at(&[0, 1, 2, 1], 2), None);
        assert_eq!(at(&[1, 1, 1, 1], 2), None);
        let quad: Vec<u8> = (0..16).map(|k| [[0, 1], [1, 2]][k / 8][(k % 4) / 2]).collect();
        assert_eq!(at(&quad, 4), None);

        // a layout no tier takes is refused with its reason, before any model is looked for
        let samples = vec![0.2; 64];
        let quad_mosaic = Mosaic { samples: &samples, width: 8, height: 8, cfa: &quad, cfa_width: 4 };
        let spec = crate::spec(TIERS[0]).unwrap();
        let e = denoise(Path::new("/nonexistent"), spec, &quad_mosaic, GAINS, &|_, _| true).unwrap_err();
        assert_eq!(e.to_string(), NOT_A_MOSAIC);

        for id in TIERS {
            let spec = crate::spec(id).unwrap();
            assert_eq!(Layout::Bayer.file(spec), Some(spec.file));
            assert_eq!(Layout::XTrans.file(spec), Some(spec.companions[0].file));
            assert!(spec.file.starts_with("denoise-v") && spec.companions[0].file.starts_with("xtrans-"));
        }
    }

    /// Greycard's registry (`crates/greycard-ai/src/registry.rs` at 808317f7, `DENOISE_*`): each
    /// tier's Bayer file, then its X-Trans twin, as (name, url, bytes, sha256).
    #[test]
    fn greycard_tiers_pin_the_files_of_greycards_registry() {
        const BAYER: &str = "https://huggingface.co/jessolmstead/greycard-denoise/resolve/0b468a819b7eb3e40280b52d1475713bff3d373b/";
        const XTRANS: &str = "https://huggingface.co/jessolmstead/greycard-denoise/resolve/39bced6dec9a9d61ff07b888d55c814fa3cc9064/";
        let registry = [
            [
                ("denoise-v19.onnx", BAYER, 4_932_834, "319d024a39d3e31c95e99c91bb5c089691707cbf13f4f077c1c6e49d10235c49"),
                ("xtrans-fast.onnx", XTRANS, 4_959_937, "ee4100d7899ee523b73b4c1dcc874455d088969ef04484f3c6f7b3fd34a0138f"),
            ],
            [
                ("denoise-v15.onnx", BAYER, 9_037_296, "f5845119e0b0ee63c57aad38129aed1c8925e60ec9b7838c6b7a0fa23a84a546"),
                ("xtrans-balanced.onnx", XTRANS, 9_071_315, "4e171a34abda0cfd2db683138e8b459b9ce3227b2ab494a361a4cf10cb271ed5"),
            ],
            [
                ("denoise-v20.onnx", BAYER, 20_297_204, "c20aed71a45b2a984570e09d8456c54ce8eff43a334b54c7ebb480c21518f9be"),
                ("xtrans-best.onnx", XTRANS, 20_345_043, "3b483e25841561db314c9f864df3c6179271a9c278f18bdf83e25d9ac02654f0"),
            ],
        ];
        for (id, files) in TIERS.into_iter().zip(registry) {
            let spec = crate::spec(id).unwrap();
            assert_eq!(spec.task, crate::Task::MosaicDenoise);
            let ours: Vec<_> = spec.files().map(|f| (f.file, f.url.to_owned(), f.bytes, f.sha256)).collect();
            let theirs: Vec<_> = files.iter().map(|&(name, at, bytes, sha)| (name, format!("{at}{name}"), bytes, sha)).collect();
            assert_eq!(ours, theirs, "{id}");
            assert_eq!(spec.download_bytes(), files[0].2 + files[1].2);
        }
    }

    /// Greycard's estimator on mosaics with known noise: a ramp in level across the frame, each
    /// sample with Gaussian noise of variance `a x + b` for its colour.
    #[test]
    fn greycard_noise_estimate_finds_the_noise_a_mosaic_was_given() {
        let truth = noise::NoiseModel { a: [3e-4, 2e-4, 4e-4], b: [4e-6, 2e-6, 6e-6] };
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut gauss = move || {
            let mut uniform = || {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                ((state >> 11) as f64 + 0.5) / (1u64 << 53) as f64
            };
            let (u, v) = (uniform(), uniform());
            ((-2.0 * u.ln()).sqrt() * (std::f64::consts::TAU * v).cos()) as f32
        };
        let (w, h) = (512, 320);
        for (cfa, cfa_width, layout) in [(shifted(&[[0, 1], [1, 2]], 1, 0), 2, Layout::Bayer), (shifted(&CANONICAL_XTRANS, 2, 3), 6, Layout::XTrans)] {
            let colour = |x: usize, y: usize| cfa[(y % cfa_width) * cfa_width + x % cfa_width] as usize;
            let samples: Vec<f32> = (0..w * h)
                .map(|i| {
                    let (x, y) = (i % w, i / w);
                    let level = 0.02 + 0.9 * x as f32 / w as f32;
                    let c = colour(x, y);
                    level + (truth.a[c] * level + truth.b[c]).sqrt() * gauss()
                })
                .collect();
            let m = Mosaic { samples: &samples, width: w, height: h, cfa: &cfa, cfa_width };
            let found = noise::estimate(&m, layout);
            for c in 0..3 {
                let sigma = |n: &noise::NoiseModel| (n.a[c] * 0.3 + n.b[c]).sqrt();
                let ratio = sigma(&found) / sigma(&truth);
                assert!((0.8..1.2).contains(&ratio), "{layout:?} channel {c}: sigma at 0.3 is {ratio} of the truth ({found:?})");
            }
        }
    }
}
