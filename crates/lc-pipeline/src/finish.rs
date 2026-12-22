//! The per-pixel stage: everything after the spatial planes are ready, in one parallel pass.

use li_color::luminance_2020;
use li_color::spline::{Lut1, MonotoneCurve};
use li_color::transfer::linear_to_srgb;
use li_raster::Rgba8;
use lightcraft_develop::{DevelopSettings, LocalAdjustments, ToneCurve, VignetteStyle};
use lightcraft_geom::Point;

use crate::colorops::ColorOps;
use crate::geometry::Frame;
use crate::local::log_lum;
use crate::output::{DeepImage, DeepSamples, OutputDepth, OutputSpace, OutputTrc};
use crate::scope::ScopeSamples;
use crate::tone::ToneMap;
use crate::{Prepared, SourceInfo, for_rows};

#[inline]
fn smooth(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Parametric region curve (encoded domain) composed with the master point curve.
pub fn curve_luts(c: &ToneCurve) -> Option<CurveTables> {
    let parametric = c.highlights != 0.0 || c.lights != 0.0 || c.darks != 0.0 || c.shadows != 0.0;
    let master = !ToneCurve::point_curve_is_identity(&c.master);
    let chans = [&c.red, &c.green, &c.blue].map(|p| !ToneCurve::point_curve_is_identity(p));
    if !parametric && !master && !chans.iter().any(|b| *b) {
        return None;
    }
    const N: usize = 1024;
    let mut base = crate::curve::ParametricCurve::new(c).to_lut();
    let to_pts = |p: &[Point]| p.iter().map(|q| (q.x, q.y)).collect::<Vec<_>>();
    if master {
        base = MonotoneCurve::new(&to_pts(&c.master)).to_lut(N).compose(&base);
    }
    let per = [&c.red, &c.green, &c.blue];
    Some(CurveTables {
        tables: std::array::from_fn(|i| {
            if i == 0 {
                base.clone()
            } else if chans[i - 1] {
                MonotoneCurve::new(&to_pts(per[i - 1])).to_lut(N)
            } else {
                Lut1::identity(N)
            }
        }),
        luminance: c.mode == lightcraft_develop::CurveMode::Luminance,
    })
}

/// Master/parametric table followed by three independent channel tables, in working RGB.
pub struct CurveTables {
    pub tables: [Lut1; 4],
    pub luminance: bool,
}

impl CurveTables {
    /// Linear Rec.2020 in/out. The master uses encoded luminance or encoded RGB; channel
    /// curves follow it. Keeping this before the output conversion makes export spaces agree.
    pub fn apply(&self, c: [f32; 3], refine: f32) -> [f32; 3] {
        self.apply_mode(c, refine, false)
    }
    fn apply_mode(&self, c: [f32; 3], refine: f32, working: bool) -> [f32; 3] {
        let eval = |table: &Lut1, x: f32| table.eval(x) + if working { x - x.clamp(0.0, 1.0) } else { 0.0 };
        use li_color::transfer::srgb_to_linear;
        let mut d = if self.luminance {
            let y = luminance_2020(c).max(0.0);
            let z = srgb_to_linear(eval(&self.tables[0], linear_to_srgb(y)));
            if y > 1e-9 { c.map(|x| x * z / y) } else { [z; 3] }
        } else {
            let e = c.map(linear_to_srgb);
            let q = e.map(|x| eval(&self.tables[0], x));
            refine_saturation(e, q, refine).map(srgb_to_linear)
        };
        // Smooth hue-preserving path to white when a luminance lift exceeds the RGB cube.
        let y = luminance_2020(d).clamp(0.0, 1.0);
        let mx = d[0].max(d[1]).max(d[2]);
        if mx > 1.0 && !working {
            let k = (1.0 - y) / (mx - y).max(1e-9);
            d = d.map(|x| y + (x - y) * k);
        }
        std::array::from_fn(|i| srgb_to_linear(eval(&self.tables[i + 1], linear_to_srgb(if working { d[i] } else { d[i].max(0.0) }))))
    }
}

/// Position-hashed TPDF noise shared with WGSL; exactly representable 16-bit fractions.
pub const DITHER_HASH: [u32; 3] = [0x7feb_352d, 0x846c_a68b, 0x9e37_79b9];

pub fn dither8(v: f32, x: usize, y: usize, _channel: usize) -> u8 {
    let mut h = (x as u32).wrapping_mul(DITHER_HASH[2]) ^ (y as u32).wrapping_mul(DITHER_HASH[0]);
    h ^= h >> 16;
    h = h.wrapping_mul(DITHER_HASH[0]);
    h ^= h >> 15;
    h = h.wrapping_mul(DITHER_HASH[1]);
    h ^= h >> 16;
    let noise = (h & 65535) as f32 / 65536.0 - (h >> 16) as f32 / 65536.0;
    let q = v.clamp(0.0, 1.0) * 255.0;
    let fade = q.min(255.0 - q).clamp(0.0, 1.0);
    (q + noise * fade + 0.5).clamp(0.0, 255.0) as u8
}

/// The paint of the Paint Overlay vignette: its level above black when it darkens, below white when
/// it lightens. A painted corner settles there, losing contrast and saturation, where the other
/// styles scale it (shared with the GPU kernel).
pub const VIG_PAINT_LEVEL: f32 = 0.08;

/// Vignette (post-crop) parameters.
#[derive(Clone, Copy, Debug)]
pub struct Vig {
    pub amount: f32,
    pub start: f32,
    pub width: f32,
    pub aspect_mix: f32,
    pub power: f32,
    pub highlights: f32,
    pub style: VignetteStyle,
}

pub(crate) fn vignette(s: &DevelopSettings) -> Option<Vig> {
    let v = &s.vignette;
    (v.amount != 0.0).then(|| {
        let r = (v.roundness / 100.0) as f32;
        Vig {
            amount: (v.amount / 100.0) as f32,
            start: 0.15 + (v.midpoint / 100.0) as f32 * 0.95,
            width: 0.05 + (v.feather / 100.0) as f32 * 1.1,
            aspect_mix: ((r + 1.0) / 2.0).clamp(0.0, 1.0),
            power: if r >= 0.0 { 2.0 } else { 2.0 + (-r) * 6.0 },
            highlights: (v.highlights / 100.0) as f32,
            style: v.style,
        }
    })
}

/// Grain parameters of `s` (amount, cell size px, roughness, seed) for a `px_per_long` render. None
/// on a degenerate frame (a zero-width crop makes `px_per_long` infinite), which has no finite grain
/// mapping.
pub(crate) fn grain(s: &DevelopSettings, px_per_long: f64) -> Option<(f32, f32, f32, u32)> {
    (s.grain.amount > 0.0 && px_per_long.is_finite() && px_per_long > 0.0).then(|| {
        let cell = (0.0006 + (s.grain.size / 100.0) as f32 * 0.0024) * px_per_long as f32;
        ((s.grain.amount / 100.0) as f32 * 0.13, cell.max(0.6), (s.grain.roughness / 100.0) as f32, s.grain.seed)
    })
}

/// Hash constants of [`grain_noise`] (shared with the GPU kernel).
pub const GRAIN_HASH: [u32; 4] = [0x8da6_b343, 0xd816_3841, 0xcb1a_b31f, 0x5bd1_e995];

#[inline]
fn grain_noise(x: f32, y: f32, seed: u32) -> f32 {
    // a degenerate frame maps pixels to NaN / infinite coordinates: no grain there
    if !x.is_finite() || !y.is_finite() {
        return 0.0;
    }
    let (x0, y0) = (x.floor(), y.floor());
    let (fx, fy) = (x - x0, y - y0);
    let h = |i: i32, j: i32| {
        let mut v = (i as u32).wrapping_mul(GRAIN_HASH[0]) ^ (j as u32).wrapping_mul(GRAIN_HASH[1]) ^ seed.wrapping_mul(GRAIN_HASH[2]);
        v ^= v >> 13;
        v = v.wrapping_mul(GRAIN_HASH[3]);
        v ^= v >> 15;
        (v & 0xffff) as f32 / 32768.0 - 1.0
    };
    let (i, j) = (x0 as i32, y0 as i32);
    let (u, v) = (fx * fx * (3.0 - 2.0 * fx), fy * fy * (3.0 - 2.0 * fy));
    let a = h(i, j) + (h(i + 1, j) - h(i, j)) * u;
    let b = h(i, j + 1) + (h(i + 1, j + 1) - h(i, j + 1)) * u;
    a + (b - a) * v
}

/// Number of per-mask terms in [`mask_terms`].
pub const MASK_TERMS: usize = 21;

/// Number of alpha-weighted terms at the start of [`mask_terms`].
pub const MASK_SUMS: usize = 17;

/// A mask's local adjustments as the per-pixel stage uses them (alpha-weighted sums), in order:
/// exposure, temp, tint, contrast, highlights, shadows, whites, blacks, texture, clarity, dehaze,
/// saturation, hue, sharpness, noise, moiré, defringe, then the colour overlay: on (0/1), cos and
/// sin of its OkLCh hue, and its strength.
pub fn mask_terms(j: &LocalAdjustments) -> [f32; MASK_TERMS] {
    let (on, cos, sin, amt) = if j.color_sat > 0.0 {
        let hue = crate::colorops::oklch_hue_of_srgb_hue(j.color_hue);
        (1.0, hue.cos(), hue.sin(), (j.color_sat / 100.0) as f32)
    } else {
        (0.0, 0.0, 0.0, 0.0)
    };
    [
        j.exposure as f32,
        (j.temp / 100.0) as f32,
        (j.tint / 100.0) as f32,
        (j.contrast / 100.0) as f32,
        (j.highlights / 100.0) as f32,
        (j.shadows / 100.0) as f32,
        (j.whites / 100.0) as f32,
        (j.blacks / 100.0) as f32,
        (j.texture / 100.0) as f32,
        (j.clarity / 100.0) as f32,
        (j.dehaze / 100.0) as f32,
        (j.saturation / 100.0) as f32,
        (j.hue / 100.0) as f32 * 0.6,
        (j.sharpness / 100.0) as f32,
        (j.noise / 100.0) as f32,
        (j.moire / 100.0) as f32,
        (j.defringe / 100.0) as f32,
        on,
        cos,
        sin,
        amt,
    ]
}

/// Internal render boundary; never persisted in settings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FinishMode {
    #[default]
    Display,
    /// Background finish without an output transform.
    Working,
    /// A developed-image adjustment; no camera tone map.
    Layer,
    /// Only the final output transform, encoding and quantization.
    Output,
}

/// Everything the per-pixel stage computes once per render: the CPU loop below and the GPU kernel
/// (`lightcraft-gpu`) both read their parameters from here, so the two cannot drift apart.
pub struct FinishParams {
    pub mode: FinishMode,
    /// Developed-image contrast, independent of the Background tone map.
    pub layer_contrast: f32,
    /// A LUT profile and its amount (0..2, `None` at 0), applied to sRGB display values in every
    /// mode but [`FinishMode::Output`] and in every output space. Its result is inside sRGB, so the
    /// output hard clip is left out after it (in the Output pass of a layered render too).
    pub lut: Option<(std::sync::Arc<crate::lut::Lut3d>, f32)>,
    pub tone: ToneMap,
    pub ops: ColorOps,
    /// Tone curves (parametric ∘ point, per channel) on encoded values, 1024 entries each.
    pub curves: Option<CurveTables>,
    /// Refine Saturation as 0..1 (1 = the curves' own saturation).
    pub refine_sat: f32,
    /// The RAW output gamut roll into `out_space` ([`crate::gamut::Op`]); other sources take
    /// [`gamut_map`].
    pub hard_clip: Option<&'static crate::gamut::Op>,
    pub vig: Option<Vig>,
    /// Linear Rec.2020 → linear output RGB, the output's luminance weights (gamut mapping) and its
    /// encoding curve (see [`crate::output`]).
    pub to_out: [[f32; 3]; 3],
    pub out_luma: [f32; 3],
    pub out_trc: OutputTrc,
    pub out_space: OutputSpace,
    /// Soft proofing (CPU only; the GPU path declines proof renders).
    pub proof: Option<std::sync::Arc<crate::output::ProofParams>>,
    pub hl: f32,
    pub sh: f32,
    pub clar: f32,
    pub tex: f32,
    pub dehaze: f32,
    /// Pixel-scale detail tools (see [`crate::detail`]): sharpening Amount / 100,
    /// Detail and Masking (0..1), the sharpening planes' blur radius (output px), and the
    /// dehaze airlight before exposure (the last two from the prepared planes, see
    /// [`FinishParams::with_planes`]).
    pub sharp_amount: f32,
    pub sharp_detail: f32,
    pub sharp_masking: f32,
    pub sharp_sigma: f32,
    pub haze_air: [f32; 3],
    pub haze_distance: f32,
    /// Exposure gain and EV (see [`crate::Prepared`]).
    pub gain: f32,
    pub ev: f32,
    /// Grain: amount, cell size (px), roughness, seed.
    pub grain: Option<(f32, f32, f32, u32)>,
    /// Output px → normalized oriented coordinates.
    pub out_to_norm: lightcraft_geom::Affine,
    pub ow: f64,
    pub oh: f64,
    pub w: usize,
    pub h: usize,
    pub px_per_long: f64,
    /// Develop layers that change something, shared with the native GPU finish stage.
    pub layers: Vec<crate::layers::LayerK>,
    /// The tone equalizer's curve and mask compensation, shared by both renderers.
    pub tone_eq: Option<(crate::toneeq::Curve, crate::toneeq::MaskAdjust)>,
}

impl FinishParams {
    /// Parameters for a `w × h` render into `space`; `ev` as in [`crate::Prepared`].
    #[allow(clippy::too_many_arguments)]
    pub fn new(s: &DevelopSettings, frame: &Frame, info: &SourceInfo, w: usize, h: usize, px_per_long: f64, space: OutputSpace) -> FinishParams {
        let effects = s.section_enabled("effects");
        let (clar, tex, dehaze) = if effects {
            ((s.effects.clarity / 100.0) as f32, (s.effects.texture / 100.0) as f32, (s.effects.dehaze / 100.0) as f32)
        } else {
            (0.0, 0.0, 0.0)
        };
        let ev = s.light.exposure as f32;
        let gain = 2f32.powf(ev);
        let out_to_norm = frame.out_to_norm(w, h);
        let finite_frame =
            frame.ow.is_finite() && frame.oh.is_finite() && frame.ow.max(frame.oh) > 0.0 && out_to_norm.0.iter().all(|v| v.is_finite());
        let grain = if effects && finite_frame { grain(s, px_per_long) } else { None };
        FinishParams {
            mode: FinishMode::Display,
            layer_contrast: 0.0,
            tone: crate::tone2::tone_map(s, info, s.light.contrast, s.light.whites, s.light.blacks),
            layers: crate::layers::resolve(s, info, px_per_long),
            tone_eq: crate::toneeq::of(s),
            lut: crate::lut::get(&s.profile.id).map(|l| (l, (s.profile.amount / 100.0).clamp(0.0, 2.0) as f32)).filter(|(_, amount)| *amount > 0.0),
            ops: ColorOps::new(s),
            curves: curve_luts(&s.curve),
            hard_clip: info.raw.then(|| crate::gamut::Op::of(space)),
            refine_sat: (s.curve.refine_saturation / 100.0).clamp(0.0, 1.0) as f32,
            vig: if effects { vignette(s) } else { None },
            to_out: space.from_working(),
            out_luma: space.luma(),
            out_trc: space.trc(),
            out_space: space,
            proof: None,
            hl: (s.light.highlights / 100.0) as f32,
            sh: (s.light.shadows / 100.0) as f32,
            clar,
            tex,
            dehaze,
            sharp_amount: if s.section_enabled("detail") { (s.detail.sharpen_amount / 100.0).clamp(0.0, 1.5) as f32 } else { 0.0 },
            sharp_detail: (s.detail.sharpen_detail / 100.0).clamp(0.0, 1.0) as f32,
            sharp_masking: (s.detail.sharpen_masking / 100.0).clamp(0.0, 1.0) as f32,
            sharp_sigma: 0.0,
            haze_air: [1.0; 3],
            haze_distance: 0.0,
            gain,
            ev,
            grain,
            out_to_norm,
            ow: frame.ow,
            oh: frame.oh,
            w,
            h,
            px_per_long,
        }
    }
}

impl FinishParams {
    /// The pixel-scale values that come with the planes: the sharpening radius (output px; 0
    /// when the planes aren't there) and the dehaze airlight (before exposure).
    pub fn with_planes(mut self, sharp_sigma: Option<f32>, haze: Option<([f32; 3], f32)>) -> FinishParams {
        self.sharp_sigma = sharp_sigma.unwrap_or(0.0);
        (self.haze_air, self.haze_distance) = haze.unwrap_or(([1.0; 3], 0.0));
        self
    }
}

/// Finish into unquantized linear Rec.2020 for the next adjustment layer.
pub(crate) fn working(
    p: &Prepared,
    s: &DevelopSettings,
    plan: &crate::Plan<'_>,
    info: &SourceInfo,
    layer: bool,
    coverage: Option<&crate::masks::Alpha>,
) -> li_raster::RgbFrame {
    let mut fp = FinishParams::new(s, &plan.frame, info, plan.w, plan.h, plan.px_per_long, OutputSpace::Srgb)
        .with_planes(p.sharp.as_ref().map(|x| x.2), p.haze.as_ref().map(|x| (x.air, x.distance)));
    fp.mode = if layer { FinishMode::Layer } else { FinishMode::Working };
    fp.layer_contrast = s.light.contrast as f32;
    li_raster::RgbFrame { width: plan.w, height: plan.h, data: finish_with_mask(p, &fp, true, coverage, |c, _, _| c) }
}

pub(crate) fn finish(
    p: &Prepared,
    s: &DevelopSettings,
    frame: &Frame,
    info: &SourceInfo,
    space: OutputSpace,
    proof: Option<crate::Proof>,
    scope: Option<&ScopeSamples>,
) -> Rgba8 {
    finish_mode(p, s, frame, info, space, proof, FinishMode::Display, scope)
}

/// The output encoding of a per-pixel value from [`finish_with`]: what 8- and 16-bit results
/// quantize and the scopes read.
fn encode_out(trc: OutputTrc, e: [f32; 3]) -> [f32; 3] {
    match trc {
        OutputTrc::Srgb => e,
        t => e.map(|v| t.encode(li_color::transfer::srgb_to_linear(v.clamp(0.0, 1.0)))),
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) fn finish_mode(
    p: &Prepared,
    s: &DevelopSettings,
    frame: &Frame,
    info: &SourceInfo,
    space: OutputSpace,
    proof: Option<crate::Proof>,
    mode: FinishMode,
    scope: Option<&ScopeSamples>,
) -> Rgba8 {
    let (w, h) = (p.img.width, p.img.height);
    let mut fp = FinishParams::new(s, frame, info, w, h, p.px_per_long, space)
        .with_planes(p.sharp.as_ref().map(|x| x.2), p.haze.as_ref().map(|x| (x.air, x.distance)));
    fp.proof = match proof.map(|pr| pr.try_params(space)).transpose() {
        Ok(params) => params,
        Err(_) => return Rgba8::new(0, 0),
    };
    fp.mode = mode;
    let trc = fp.out_trc;
    let data = finish_with(p, &fp, false, |e, x, y| {
        let e = encode_out(trc, e);
        if let Some(scope) = scope {
            scope.put(x, y, e);
        }
        [dither8(e[0], x, y, 0), dither8(e[1], x, y, 1), dither8(e[2], x, y, 2), 255]
    });
    Rgba8 { width: w, height: h, data }
}

/// [`finish`] into 16-bit display-encoded or 32-bit float linear samples (output primaries).
#[allow(clippy::too_many_arguments)]
pub(crate) fn finish_deep(
    p: &Prepared,
    s: &DevelopSettings,
    frame: &Frame,
    info: &SourceInfo,
    space: OutputSpace,
    depth: OutputDepth,
    proof: Option<crate::Proof>,
    scope: Option<&ScopeSamples>,
) -> DeepImage {
    finish_deep_mode(p, s, frame, info, space, depth, proof, FinishMode::Display, scope)
}
#[allow(clippy::too_many_arguments)]
pub(crate) fn finish_deep_mode(
    p: &Prepared,
    s: &DevelopSettings,
    frame: &Frame,
    info: &SourceInfo,
    space: OutputSpace,
    depth: OutputDepth,
    proof: Option<crate::Proof>,
    mode: FinishMode,
    scope: Option<&ScopeSamples>,
) -> DeepImage {
    use li_color::transfer::srgb_to_linear;
    let (w, h) = (p.img.width, p.img.height);
    let mut fp = FinishParams::new(s, frame, info, w, h, p.px_per_long, space)
        .with_planes(p.sharp.as_ref().map(|x| x.2), p.haze.as_ref().map(|x| (x.air, x.distance)));
    fp.proof = match proof.map(|pr| pr.try_params(space)).transpose() {
        Ok(params) => params,
        Err(_) => {
            return DeepImage {
                width: 0,
                height: 0,
                space,
                samples: match depth {
                    OutputDepth::F32Linear => DeepSamples::F32(Vec::new()),
                    _ => DeepSamples::U16(Vec::new()),
                },
            };
        }
    };
    fp.mode = mode;
    let trc = fp.out_trc;
    // `e` encoded for the output, as the scopes read it
    let record = |e: [f32; 3], x: usize, y: usize| {
        if let Some(scope) = scope {
            scope.put(x, y, e);
        }
    };
    let samples = match depth {
        OutputDepth::F32Linear => {
            let v = finish_with(p, &fp, true, |e, x, y| {
                record(encode_out(trc, e), x, y);
                e.map(|v| srgb_to_linear(v.clamp(0.0, 1.0)))
            });
            DeepSamples::F32(v.into_flattened())
        }
        _ => {
            let q = |v: f32| (v.clamp(0.0, 1.0) * 65535.0 + 0.5) as u16;
            let v = finish_with(p, &fp, true, |e, x, y| {
                let e = encode_out(trc, e);
                record(e, x, y);
                e.map(q)
            });
            DeepSamples::U16(v.into_flattened())
        }
    };
    DeepImage { width: w, height: h, space, samples }
}

/// The per-pixel stage: every output pixel's colour in the output primaries, encoded with the sRGB
/// curve (tone curves and grain applied; not clamped), handed to `store` for the final encoding.
/// `exact`: encode with the exact sRGB curve instead of the (8/10-bit accurate) table.
pub(crate) fn finish_with<T: Copy + Default + Send>(
    p: &Prepared,
    fp: &FinishParams,
    exact: bool,
    store: impl Fn([f32; 3], usize, usize) -> T + Sync + Send,
) -> Vec<T> {
    finish_with_mask(p, fp, exact, None, store)
}
fn finish_with_mask<T: Copy + Default + Send>(
    p: &Prepared,
    fp: &FinishParams,
    exact: bool,
    coverage: Option<&crate::masks::Alpha>,
    store: impl Fn([f32; 3], usize, usize) -> T + Sync + Send,
) -> Vec<T> {
    let (w, h) = (p.img.width, p.img.height);
    let p_lut = fp.lut.clone().filter(|_| fp.mode != FinishMode::Output).map(|(lut, amount)| (lut, amount, LutInput::new(fp.hard_clip.is_some())));
    let FinishParams { tone, ops, curves, vig, to_out, out_luma, hl, sh, clar, tex, dehaze, gain, ev, grain, .. } = fp;
    let (hl, sh, clar, tex, dehaze, gain, ev) = (*hl, *sh, *clar, *tex, *dehaze, *gain, *ev);
    let terms: Vec<[f32; MASK_TERMS]> = p.masks.iter().map(|m| mask_terms(&m.adjust)).collect();
    let out_to_norm = fp.out_to_norm;
    let long = fp.ow.max(fp.oh);
    let aspect = w as f32 / h as f32;
    // pixel-scale (see `crate::detail`)
    let sharp_k = crate::detail::SharpK::new(fp.sharp_detail, fp.sharp_masking, fp.sharp_sigma);
    let haze_air = fp.haze_air.map(|v| v * gain);

    let srgb = srgb_lut();
    let mut out = vec![T::default(); w * h];
    for_rows(&mut out, w, |y, row| {
        for (x, px) in row.iter_mut().enumerate() {
            let i = y * w + x;
            let mut raw = p.img.data[i];
            if fp.mode == FinishMode::Layer && coverage.is_some_and(|alpha| alpha.at(i) == 0.0) {
                *px = store(raw, x, y);
                continue;
            }
            let mut d = raw;
            if fp.mode != FinishMode::Output {
                // develop layers' noise reduction (see `crate::layers`)
                for (k, im) in &p.layer_nr {
                    let a = p.masks[*k].alpha.at(i);
                    if a > 0.0 {
                        raw = mix3(raw, im.data[i], a);
                    }
                }
                let mut c = if gain == 1.0 { raw } else { raw.map(|v| v * gain) };
                let l_pre = p.log_l.data[i];
                let l0 = l_pre + ev;

                // local (mask) contributions: alpha-weighted sums of the masks' terms
                let mut l = [0.0f32; MASK_SUMS];
                let mut tint_col: Option<([f32; 3], f32)> = None;
                for (m, t) in p.masks.iter().zip(&terms) {
                    let a = m.alpha.at(i);
                    if a <= 0.0 {
                        continue;
                    }
                    for k in 0..MASK_SUMS {
                        l[k] += a * t[k];
                    }
                    if t[MASK_SUMS] > 0.0 {
                        tint_col = Some(([t[MASK_SUMS + 1], t[MASK_SUMS + 2], 0.0], a * t[MASK_SUMS + 3]));
                    }
                }
                let [
                    l_exp,
                    l_temp,
                    l_tint,
                    l_con,
                    l_hl,
                    l_sh,
                    l_wh,
                    l_bl,
                    l_tex,
                    l_clar,
                    l_dehaze,
                    l_sat,
                    l_hue,
                    l_sharp,
                    l_noise,
                    l_moire,
                    l_defringe,
                ] = l;

                // local Moiré (and the colour part of Noise): chromaticity towards its blur
                let mt = (l_moire + 0.5 * l_noise.max(0.0)).clamp(-1.0, 1.0);
                if mt != 0.0
                    && let Some(cb) = &p.chroma_blur
                {
                    let (y, ch0, cb) = (luminance_2020(c), crate::masks::chromaticity(raw), cb.data[i]);
                    c = std::array::from_fn(|k| ((ch0[k] + (cb[k] - ch0[k]) * mt) * y).max(0.0));
                }
                // local Defringe: desaturate purple / green fringes along edges
                let df = l_defringe.clamp(0.0, 1.0);
                if df > 0.0
                    && let Some(b) = &p.texture_blur
                {
                    let k = df * defringe_weight(c, p.log_l.data[i] - b.data[i]);
                    if k > 0.0 {
                        let y = luminance_2020(c);
                        c = c.map(|v| v + (y - v) * k);
                    }
                }

                // dehaze (scene linear)
                let dz = dehaze + l_dehaze;
                if dz != 0.0
                    && let Some(hz) = &p.haze
                {
                    c = crate::detail::dehaze_finish(c, dz, hz.at(i, dz), haze_air, fp.haze_distance);
                }
                // layers: their dehaze, then (below) their white balance and exposure
                let mut layer_scene = false;
                for l in fp.layers.iter().filter(|l| l.scene()) {
                    let a = p.masks[l.mask].alpha.at(i);
                    if a <= 0.0 {
                        continue;
                    }
                    layer_scene = true;
                    if l.dehaze != 0.0
                        && let Some(hz) = &p.haze
                    {
                        c = mix3(c, crate::detail::dehaze_finish(c, l.dehaze, hz.at(i, l.dehaze), haze_air, fp.haze_distance), a);
                    }
                }

                // local exposure / temp / tint
                if l_exp != 0.0 {
                    let g = l_exp.exp2();
                    c = c.map(|v| v * g);
                }
                if l_temp != 0.0 || l_tint != 0.0 {
                    let y0 = luminance_2020(c);
                    c = [c[0] * (1.0 + 0.3 * l_temp), c[1] * (1.0 - 0.22 * l_tint), c[2] * (1.0 - 0.3 * l_temp).max(0.0)];
                    let y1 = luminance_2020(c).max(1e-9);
                    c = c.map(|v| v * y0 / y1);
                }
                if layer_scene {
                    for l in fp.layers.iter().filter(|l| l.wb.is_some() || l.gain.is_some()) {
                        let a = p.masks[l.mask].alpha.at(i);
                        if a <= 0.0 {
                            continue;
                        }
                        let mut q = match &l.wb {
                            Some(m) => mul3(m, c).map(|v| v.max(0.0)),
                            None => c,
                        };
                        if let Some(g) = l.gain {
                            q = q.map(|v| v * g);
                        }
                        c = mix3(c, q, a);
                    }
                }

                // tone equalizer: exposure by luminance zone (its mask is pre-exposure, see `toneeq`)
                let mut teq = false;
                if let (Some((curve, adj)), Some(m)) = (&fp.tone_eq, &p.tone_eq) {
                    let g = curve.gain(adj.zone_ev(m.data[i], ev));
                    if g != 1.0 {
                        c = c.map(|v| v * g);
                        teq = true;
                    }
                }

                // local tone in log luminance
                let l1 = if dz != 0.0 || l_exp != 0.0 || layer_scene || teq { log_lum(c) } else { l0 };
                let shift = l1 - l0;
                let base = p.base.data[i] + ev + shift;
                let mut delta = 0.0f32;
                let (hh, ss) = (hl + l_hl, sh + l_sh);
                if hh != 0.0 || ss != 0.0 {
                    let ws = 1.0 - smooth(-4.8, 0.3, base);
                    let wh = smooth(-1.0, 2.8, base);
                    delta += ss * 1.7 * ws * ws.sqrt() + hh * 1.7 * wh;
                }
                if l_wh != 0.0 {
                    delta += l_wh * 0.8 * smooth(0.5, 3.0, l1);
                }
                if l_bl != 0.0 {
                    delta += l_bl * 0.8 * (1.0 - smooth(-6.0, -1.5, l1));
                }
                if l_con != 0.0 {
                    delta += l_con * 0.14 * l1.clamp(-6.0, 4.0);
                }
                let cl = clar + l_clar;
                if cl != 0.0
                    && let Some(b) = &p.clarity_blur
                {
                    let det = (l_pre - b.data[i]).clamp(-2.5, 2.5);
                    let mid = (-(base / 3.2).powi(2)).exp();
                    delta += cl * 0.85 * det * (0.35 + 0.65 * mid);
                }
                let tx = tex + l_tex;
                if tx != 0.0
                    && let Some(b) = &p.texture_blur
                {
                    let det = l_pre - b.data[i];
                    let tame = 1.0 - 0.6 * smooth(0.4, 1.6, det.abs());
                    delta += tx * 1.1 * det.clamp(-1.0, 1.0) * tame;
                }
                // pixel-scale sharpening: pixel-scale, on its own planes (local Sharpness too)
                let sharp_amount = fp.sharp_amount + l_sharp * 0.9;
                if sharp_amount != 0.0
                    && let Some((b1, b2, _)) = &p.sharp
                {
                    delta += crate::detail::sharpen_at(sharp_amount, &sharp_k, &p.log_l.data, &b1.data, &b2.data, w, h, x, y);
                }
                // local Noise: smooth (or, negative, boost) small-amplitude detail, keep edges
                if l_noise != 0.0
                    && let Some(b) = &p.texture_blur
                {
                    let det = l_pre - b.data[i];
                    delta -= l_noise.clamp(-1.0, 1.0) * 0.9 * det * (1.0 - smooth(0.1, 0.5, det.abs()));
                }
                if delta != 0.0 {
                    let g = delta.exp2();
                    c = c.map(|v| v * g);
                }
                for l in &fp.layers {
                    let Some(lt) = &l.local else { continue };
                    let a = p.masks[l.mask].alpha.at(i);
                    if a <= 0.0 {
                        continue;
                    }
                    let mut dl =
                        layer_tone_delta(lt, base, l_pre, p.clarity_blur.as_ref().map(|b| b.data[i]), p.texture_blur.as_ref().map(|b| b.data[i]));
                    if lt.sharp_amount != 0.0
                        && let Some((_, b1, b2, sg)) = p.layer_sharp.iter().find(|(mask, _, _, _)| *mask == l.mask)
                    {
                        let k = crate::detail::SharpK::new(lt.sharpen_detail, lt.sharpen_mask, *sg);
                        dl += crate::detail::sharpen_at(lt.sharp_amount, &k, &p.log_l.data, &b1.data, &b2.data, w, h, x, y);
                    }

                    if dl != 0.0 {
                        let g = dl.exp2();
                        c = mix3(c, c.map(|v| v * g), a);
                    }
                }

                // tone map on luminance, highlight desaturation
                d = if fp.mode == FinishMode::Layer {
                    crate::layers::contrast(c, fp.layer_contrast)
                } else if fp.mode == FinishMode::Working {
                    crate::tone2::tone_px_working(tone, &tone.method(), c)
                } else {
                    tone_px(tone, c)
                };
                for l in &fp.layers {
                    if let Some(t) = &l.tone {
                        let a = p.masks[l.mask].alpha.at(i);
                        if a > 0.0 {
                            d = mix3(d, tone_px(t, c), a);
                        }
                    }
                }

                // colour
                d = ops.apply(d, l_sat, l_hue);
                if let Some((dir, amt)) = tint_col {
                    let lab = li_color::perceptual::oklab_from_2020(d);
                    d = li_color::perceptual::oklab_to_2020([lab[0], lab[1] + dir[0] * 0.08 * amt, lab[2] + dir[1] * 0.08 * amt]);
                }
                for l in &fp.layers {
                    if let Some(o) = &l.ops {
                        let a = p.masks[l.mask].alpha.at(i);
                        if a > 0.0 {
                            d = mix3(d, o.apply(d, 0.0, 0.0), a);
                        }
                    }
                }

                // vignette (display linear, post-crop)
                if let Some(v) = vig {
                    d = vignette_px(v, d, x, y, w, h, aspect);
                }
                for l in &fp.layers {
                    if let Some(v) = &l.vig {
                        let a = p.masks[l.mask].alpha.at(i);
                        if a > 0.0 {
                            d = mix3(d, vignette_px(v, d, x, y, w, h, aspect), a);
                        }
                    }
                }

                if let Some(l) = curves {
                    d = l.apply_mode(d, fp.refine_sat, fp.mode != FinishMode::Display);
                }
                for l in &fp.layers {
                    if let Some((lut, refine)) = &l.curves {
                        let a = p.masks[l.mask].alpha.at(i);
                        if a > 0.0 {
                            d = mix3(d, lut.apply(d, *refine), a);
                        }
                    }
                }
            }
            if let Some((lut, amount, input)) = &p_lut {
                d = input.apply(d, lut, *amount);
            }
            if matches!(fp.mode, FinishMode::Working | FinishMode::Layer) {
                // Grain belongs to this image/layer, before the next layer. Encode in working
                // primaries without output clipping or quantization.
                if let Some(g) = *grain {
                    let e = grain_px(d.map(linear_to_srgb), g, out_to_norm.apply(Point::new(x as f64 + 0.5, y as f64 + 0.5)), fp, long);
                    d = e.map(li_color::transfer::srgb_to_linear);
                }
                *px = store(d, x, y);
                continue;
            }

            // Proof the completed float edit in working primaries. Ordinary output
            // keeps its existing gamut mapping; a proof delegates all device mapping to CMS.
            let r = if fp.proof.is_some() {
                d
            } else {
                let hard_clip = fp.hard_clip.filter(|_| fp.lut.is_none());
                hard_clip.map_or_else(|| gamut_map(mul3(to_out, d), *out_luma).0, |op| op.apply(d))
            };

            // encode, curves, grain
            let mut e = if fp.proof.is_some() {
                r.map(linear_to_srgb)
            } else if exact {
                r.map(|v| linear_to_srgb(v.clamp(0.0, 1.0)))
            } else {
                r.map(|v| encode_srgb(srgb, v))
            };
            let n_at = || out_to_norm.apply(Point::new(x as f64 + 0.5, y as f64 + 0.5));
            if let Some(g) = *grain {
                e = grain_px(e, g, n_at(), fp, long);
            }
            for l in &fp.layers {
                if let Some(g) = l.grain {
                    let a = p.masks[l.mask].alpha.at(i);
                    if a > 0.0 {
                        e = mix3(e, grain_px(e, g, n_at(), fp, long), a);
                    }
                }
            }
            let e = fp.proof.as_ref().map_or(e, |proof| proof.finish(e.map(li_color::transfer::srgb_to_linear)));
            *px = store(e, x, y);
        }
    });
    out
}

use crate::layers::mix3;

/// Profile LUTs (`.cube`, `.3dl`, `.look`) are authored for sRGB / Rec. 709 display values, so
/// they get that input in every mode and output space: the colour in sRGB primaries, clipped and
/// mapped into the sRGB gamut as the sRGB output maps it, sRGB-encoded. The blended result returns
/// to linear Rec. 2020, so exports, soft proofs and develop layers show the same look.
struct LutInput {
    to_srgb: [[f32; 3]; 3],
    from_srgb: [[f32; 3]; 3],
    hard_clip: Option<&'static crate::gamut::Op>,
}

impl LutInput {
    fn new(hard_clip: bool) -> LutInput {
        LutInput {
            to_srgb: OutputSpace::Srgb.from_working(),
            from_srgb: li_color::SRGB.to_space(&li_color::REC2020).to_f32(),
            hard_clip: hard_clip.then(|| crate::gamut::Op::of(OutputSpace::Srgb)),
        }
    }

    fn apply(&self, d: [f32; 3], lut: &crate::lut::Lut3d, amount: f32) -> [f32; 3] {
        let r = self.hard_clip.map_or_else(|| gamut_map(mul3(&self.to_srgb, d), OutputSpace::Srgb.luma()).0, |op| op.apply(d));
        let e = r.map(|v| linear_to_srgb(v.clamp(0.0, 1.0)));
        let m = lut.apply(e);
        let e: [f32; 3] = std::array::from_fn(|i| e[i] + (m[i] - e[i]) * amount);
        mul3(&self.from_srgb, e.map(li_color::transfer::srgb_to_linear))
    }
}

/// The tone map on scene-linear `c`'s luminance, then the curve's chroma scale and highlight
/// desaturation (display linear).
#[inline]
fn tone_px(tone: &ToneMap, c: [f32; 3]) -> [f32; 3] {
    crate::tone2::tone_px(tone, &tone.method(), c)
}

/// The post-crop vignette at output pixel (x, y) of a `w × h` render on display-linear `d`.
#[inline]
fn vignette_px(v: &Vig, mut d: [f32; 3], x: usize, y: usize, w: usize, h: usize, aspect: f32) -> [f32; 3] {
    let u = (x as f32 + 0.5) / w as f32 * 2.0 - 1.0;
    let vv = (y as f32 + 0.5) / h as f32 * 2.0 - 1.0;
    let sx = 1.0 + (aspect - 1.0) * v.aspect_mix;
    let sy = 1.0 + (1.0 / aspect - 1.0) * v.aspect_mix;
    let (ax, ay) = ((u * sx.max(1.0) / sx.max(sy)).abs(), (vv * sy.max(1.0) / sx.max(sy)).abs());
    let dist = (ax.powf(v.power) + ay.powf(v.power)).powf(1.0 / v.power);
    let t = smooth(v.start, v.start + v.width, dist);
    if t > 0.0 {
        let lum = luminance_2020(d).clamp(0.0, 1.0);
        if v.style == VignetteStyle::PaintOverlay {
            let k = v.amount.abs() * t;
            d = if v.amount < 0.0 {
                d.map(|c| c + (VIG_PAINT_LEVEL - c) * k)
            } else {
                // never darkens a pixel brighter than the paint
                d.map(|c| c + (1.0 - VIG_PAINT_LEVEL - c).max(0.0) * k)
            };
        } else if v.amount < 0.0 {
            let mut f = 1.0 + v.amount * t;
            if v.style == VignetteStyle::HighlightPriority {
                f += (1.0 - f) * v.highlights * smooth(0.4, 1.0, lum);
            }
            d = d.map(|c| c * f);
        } else {
            d = d.map(|c| c + (1.0 - c) * v.amount * t * 0.85);
        }
    }
    d
}

/// Grain `(amount, cell px, roughness, seed)` on encoded `e` at normalized image point `n`.
#[inline]
fn grain_px(e: [f32; 3], (amt, cell, rough, seed): (f32, f32, f32, u32), n: Point, fp: &FinishParams, long: f64) -> [f32; 3] {
    let (gx, gy) = ((n.x * fp.ow) as f32 / long as f32, (n.y * fp.oh) as f32 / long as f32);
    let sc = fp.px_per_long as f32 / cell;
    let mut g = grain_noise(gx * sc, gy * sc, seed);
    g = g * (1.0 - rough * 0.5) + grain_noise(gx * sc * 2.3, gy * sc * 2.3, seed ^ 0x55) * rough * 0.7;
    let lum = li_color::luminance_709(e);
    let k = amt * g * (0.35 + 2.6 * lum * (1.0 - lum));
    if k.is_finite() { e.map(|v| v + k) } else { e }
}

/// A develop layer's local tone change (log2 gain) at a pixel: its highlights/shadows on the
/// edge-aware `base`, clarity and texture / sharpening on the detail of `l_pre` against the
/// photo's clarity and texture blurs (the photo's formulas, see `finish_with`).
#[inline]
fn layer_tone_delta(t: &crate::layers::LocalTone, base: f32, l_pre: f32, clar_b: Option<f32>, tex_b: Option<f32>) -> f32 {
    let mut delta = 0.0f32;
    if t.hl != 0.0 || t.sh != 0.0 {
        let ws = 1.0 - smooth(-4.8, 0.3, base);
        let wh = smooth(-1.0, 2.8, base);
        delta += t.sh * 1.7 * ws * ws.sqrt() + t.hl * 1.7 * wh;
    }
    if t.clar != 0.0
        && let Some(b) = clar_b
    {
        let det = (l_pre - b).clamp(-2.5, 2.5);
        let mid = (-(base / 3.2).powi(2)).exp();
        delta += t.clar * 0.85 * det * (0.35 + 0.65 * mid);
    }
    if t.tex != 0.0
        && let Some(b) = tex_b
    {
        let det = l_pre - b;
        let tame = 1.0 - 0.6 * smooth(0.4, 1.6, det.abs());
        delta += t.tex * 1.1 * det.clamp(-1.0, 1.0) * tame;
    }
    delta
}

#[inline]
fn mul3(m: &[[f32; 3]; 3], d: [f32; 3]) -> [f32; 3] {
    [
        m[0][0] * d[0] + m[0][1] * d[1] + m[0][2] * d[2],
        m[1][0] * d[0] + m[1][1] * d[1] + m[1][2] * d[2],
        m[2][0] * d[0] + m[2][1] * d[1] + m[2][2] * d[2],
    ]
}

/// Desaturate linear `r` towards its luminance (weights `luma`) until every channel is in 0..1;
/// returns the mapped colour and the chroma scale used (1 = already in gamut).
#[inline]
pub fn gamut_map(r: [f32; 3], luma: [f32; 3]) -> ([f32; 3], f32) {
    let yy = (luma[0] * r[0] + luma[1] * r[1] + luma[2] * r[2]).clamp(0.0, 1.0);
    let mut t = 1.0f32;
    for c in r {
        if c < 0.0 {
            t = t.min(yy / (yy - c).max(1e-9));
        } else if c > 1.0 {
            t = t.min((1.0 - yy) / (c - yy).max(1e-9));
        }
    }
    if t < 1.0 { (r.map(|c| yy + (c - yy) * t), t) } else { (r, 1.0) }
}

/// Local Defringe weight of a scene-linear colour `c` whose log luminance differs by `det` from
/// its fine blur: high on strong edges with a purple or green cast.
#[inline]
pub fn defringe_weight(c: [f32; 3], det: f32) -> f32 {
    let y = luminance_2020(c).max(1e-6);
    let purple = (c[0].min(c[2]) - c[1]) / y;
    let green = (c[1] - c[0].max(c[2])) / y;
    smooth(0.04, 0.3, det.abs()) * smooth(0.02, 0.2, purple).max(smooth(0.02, 0.2, green))
}

/// Refine Saturation: scale the curved colour's chroma (around its luma, encoded values) so its
/// saturation (chroma / luma) moves from the curve's towards the pre-curve one: the ratio is
/// `(s_curve / s_before)^refine`, so 1 keeps the curve, 0 restores the original saturation.
#[inline]
pub fn refine_saturation(before: [f32; 3], after: [f32; 3], refine: f32) -> [f32; 3] {
    let luma = li_color::luminance_709;
    let chroma = |e: [f32; 3]| e[0].max(e[1]).max(e[2]) - e[0].min(e[1]).min(e[2]);
    let (y0, y1) = (luma(before), luma(after));
    let s0 = chroma(before) / y0.max(1e-4);
    let s1 = chroma(after) / y1.max(1e-4);
    if s1 <= 1e-6 || s0 <= 1e-6 {
        return after;
    }
    let k = (s0 / s1).powf(1.0 - refine).clamp(0.0, 4.0);
    after.map(|v| y1 + (v - y1) * k)
}

pub const SRGB_LUT_N: usize = 4096;

/// Linear → sRGB-encoded table (`SRGB_LUT_N + 1` entries over 0..1), interpolated linearly.
pub fn srgb_lut() -> &'static [f32; SRGB_LUT_N + 1] {
    static LUT: std::sync::OnceLock<Box<[f32; SRGB_LUT_N + 1]>> = std::sync::OnceLock::new();
    LUT.get_or_init(|| {
        let mut t = Box::new([0.0f32; SRGB_LUT_N + 1]);
        for (i, v) in t.iter_mut().enumerate() {
            *v = linear_to_srgb(i as f32 / SRGB_LUT_N as f32);
        }
        t
    })
}

/// Linear → sRGB-encoded (clamped to 0..1) by an interpolated table: within 2e-5 of the exact
/// curve (≪ one 8-bit or 10-bit step), several times faster than `powf`.
#[inline]
fn encode_srgb(lut: &[f32; SRGB_LUT_N + 1], v: f32) -> f32 {
    let f = v.clamp(0.0, 1.0) * SRGB_LUT_N as f32;
    let i = (f as usize).min(SRGB_LUT_N - 1);
    let t = f - i as f32;
    lut[i] + (lut[i + 1] - lut[i]) * t
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refine_saturation_restores_the_pre_curve_saturation() {
        let before = [0.5, 0.3, 0.2];
        let after = [0.7, 0.35, 0.15]; // a contrasty curve: more saturated
        assert_eq!(refine_saturation(before, after, 1.0), after);
        let r = refine_saturation(before, after, 0.0);
        let sat = |e: [f32; 3]| (e[0] - e[2]) / (0.2126 * e[0] + 0.7152 * e[1] + 0.0722 * e[2]);
        assert!((sat(r) - sat(before)).abs() < 1e-4, "{r:?}");
        let half = refine_saturation(before, after, 0.5);
        assert!(sat(half) > sat(before) && sat(half) < sat(after));
        // luma is kept
        let y = |e: [f32; 3]| 0.2126 * e[0] + 0.7152 * e[1] + 0.0722 * e[2];
        assert!((y(r) - y(after)).abs() < 1e-5);
    }

    #[test]
    fn srgb_table_matches_the_exact_curve() {
        let lut = srgb_lut();
        let mut worst = 0.0f32;
        for i in 0..=200_000 {
            // dense near black, where the curve bends most
            let v = (i as f32 / 200_000.0).powi(3);
            worst = worst.max((encode_srgb(lut, v) - linear_to_srgb(v)).abs());
        }
        assert!(worst < 2e-5, "{worst}");
        assert_eq!(encode_srgb(lut, -1.0), 0.0);
        assert!((encode_srgb(lut, 2.0) - 1.0).abs() < 1e-6);
    }
}

#[cfg(test)]
mod colour_tone_tests {
    use super::*;

    #[test]
    fn dehaze_unit_transmission_preserves_negative_scene_channels() {
        // Sky's blurred alpha can have tiny signed residues outside its support. Once
        // transmission rounds to 1, dehaze must be an identity even on negative
        // resampling/profile channels, which the tone stage desaturates later.
        for c in [[-0.004_114_710_3, 0.001_321_920_3, 0.004_300_609_7], [-0.1, 0.2, 0.3], [1.0, -0.2, 0.1]] {
            for dehaze in [crate::detail::dehaze_px, crate::detail::dehaze_finish] {
                for dz in [0.0, f32::MIN_POSITIVE, 1e-14, 1e-8, f32::EPSILON / 4.0] {
                    assert_eq!(dehaze(c, dz, 1.0, [1.0; 3], 1.0), c, "{c:?}, strength {dz}");
                }
                assert_eq!(dehaze(c, 0.4, 0.0, [1.0; 3], 1.0), c);
            }
        }
        // Actual veil removal still follows the existing dehaze formula.
        let c = [-0.1, 0.2, 0.3];
        let t = 1.0 - 0.4 * 0.5;
        assert_eq!(crate::detail::dehaze_px(c, 0.4, 0.5, [1.0; 3], 1.0), c.map(|v| (v - 1.0) / t + 1.0));
    }

    #[test]
    fn cpu_shape_roundoff_does_not_clip_unselected_scene_channels() {
        use lightcraft_develop::{LocalAdjustments, Mask, MaskComponent, MaskOp, MaskShape};
        use std::sync::Arc;

        // A +-1e-6 log-luminance change (CPU/GPU rounding before the CPU-evaluated
        // Sky/Background shapes) flips tiny alpha residues on negative scene colours;
        // no output channel may move by more than 1 LSB. Out-of-gamut blues give the
        // scene its negative channels.
        let src = lightcraft_scenes::demo_library()[0].render(960, 640).map(|p| [p[0], p[1], p[2] - 0.01]);
        let info = SourceInfo { raw: true, ..Default::default() };
        let s = DevelopSettings {
            masks: vec![
                Mask {
                    components: vec![MaskComponent {
                        enabled: true,
                        name: None,
                        op: MaskOp::Add,
                        invert: false,
                        shape: MaskShape::Sky { seg: None, hint: vec![], exclude: vec![] },
                    }],
                    adjust: LocalAdjustments { exposure: -0.5, dehaze: 40.0, amount: 70.0, ..Default::default() },
                    ..Default::default()
                },
                Mask {
                    components: vec![MaskComponent {
                        enabled: true,
                        name: None,
                        op: MaskOp::Add,
                        invert: true,
                        shape: MaskShape::Background { seg: None },
                    }],
                    adjust: LocalAdjustments { saturation: -60.0, ..Default::default() },
                    invert: true,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let req = crate::RenderRequest::fit(720, 720);
        let plan = crate::plan(&src, &info, &s, &req);
        let img = Arc::new(plan.frame.sample(&src, plan.w, plan.h));
        assert!(img.data.iter().any(|c| c.iter().any(|v| *v < 0.0)), "fixture must include negative scene channels");
        let mut prep = crate::local::prepare(
            img.clone(),
            None,
            &s,
            &info,
            &plan.frame,
            plan.px_per_long,
            plan.src_long,
            req.quality,
            &mut crate::local::Planes::default(),
        );
        let reference = finish(&prep, &s, &plan.frame, &info, req.space, None, None);
        let alpha = prep.masks[0].alpha.clone();
        for delta in [-1e-6, 1e-6] {
            let log_l = prep.log_l.map(|v| v + delta);
            prep.masks = crate::masks::evaluate(&s.masks, &plan.frame, plan.w, plan.h, &img, &log_l, 0.0);
            assert!(
                alpha
                    .plane()
                    .unwrap()
                    .data
                    .iter()
                    .zip(&prep.masks[0].alpha.plane().unwrap().data)
                    .zip(&img.data)
                    .any(|((a, b), c)| { (*a > 0.0) != (*b > 0.0) && a.abs().max(b.abs()) < 1e-8 && c.iter().any(|v| *v < 0.0) }),
                "fixture must flip tiny alpha residues on negative scene colours"
            );
            let actual = finish(&prep, &s, &plan.frame, &info, req.space, None, None);
            let max = reference.data.iter().zip(&actual.data).flat_map(|(a, b)| (0..3).map(move |k| a[k].abs_diff(b[k]))).max().unwrap();
            assert!(max <= 1, "mask log-luminance perturbation {delta}: {max} LSB");
        }
    }

    /// Camera Calibration runs once, in the primary stage before the colour tools. The finish
    /// stage has none of its own, so a path that hands it settings with the calibration still in
    /// them cannot calibrate the image a second time.
    #[test]
    fn the_finish_stage_never_calibrates() {
        let src = li_raster::RgbFrame::from_fn(24, 16, |x, y| [0.02 + 0.01 * x as f32, 0.08, 0.1 + 0.02 * y as f32]);
        let info = SourceInfo::default();
        let plain = DevelopSettings::default();
        let mut calibrated = plain.clone();
        calibrated.calibration.red_hue = 40.0;
        calibrated.calibration.blue_sat = 60.0;
        calibrated.calibration.shadows_tint = 50.0;
        let req = crate::RenderRequest::fit(24, 16);
        let plan = crate::plan(&src, &info, &plain, &req);
        let img = std::sync::Arc::new(plan.frame.sample(&src, plan.w, plan.h));
        let prep = crate::local::prepare(
            img,
            None,
            &plain,
            &info,
            &plan.frame,
            plan.px_per_long,
            plan.src_long,
            req.quality,
            &mut crate::local::Planes::default(),
        );
        let reference = finish(&prep, &plain, &plan.frame, &info, req.space, None, None);
        assert_eq!(finish(&prep, &calibrated, &plan.frame, &info, req.space, None, None).data, reference.data);
    }

    #[test]
    fn dither_is_deterministic_neutral_unbiased_and_keeps_endpoints() {
        let mut sum = 0u64;
        let mut lo = 255u8;
        let mut hi = 0u8;
        for y in 0..128 {
            for x in 0..128 {
                assert_eq!(dither8(0., x, y, 0), 0);
                assert_eq!(dither8(1., x, y, 0), 255);
                let v = dither8(0.501, x, y, 0);
                assert_eq!(v, dither8(0.501, x, y, 1));
                assert_eq!(v, dither8(0.501, x, y, 2));
                assert_eq!(v, dither8(0.501, x, y, 0));
                sum += u64::from(v);
                lo = lo.min(v);
                hi = hi.max(v);
            }
        }
        assert!((sum as f64 / 16384. - 0.501 * 255.).abs() < 0.02);
        assert!(hi > lo && hi - lo <= 2, "TPDF quantization support: {lo}..{hi}");
    }
    /// Colours on the Rec. 2020 gamut's edge: mixes of two primaries at full level.
    fn rec2020_edge() -> Vec<[f32; 3]> {
        let mut edge = Vec::new();
        for (i, j) in [(0, 1), (1, 2), (2, 0)] {
            for k in 0..=64 {
                let t = k as f32 / 64.0;
                let mut c = [0f32; 3];
                c[i] = 1.0 - t;
                c[j] = t;
                edge.push(c);
            }
        }
        edge
    }

    #[test]
    fn output_knee_is_identity_inside_and_brings_the_working_edge_to_the_output_edge() {
        use li_color::perceptual::{lab_to_lch, lch_to_lab, oklab_from_2020, oklab_to_2020};
        for space in [OutputSpace::Srgb, OutputSpace::DisplayP3, OutputSpace::AdobeRgb] {
            let to_out = space.from_working();
            let from_out = space.rgb_space().to_space(&li_color::REC2020).to_f32();
            let op = crate::gamut::Op::of(space);
            for r in [[0.3; 3], [0.5, 0.2, 0.3]] {
                let d = mul3(&from_out, r);
                assert_eq!(op.apply(d), mul3(&to_out, d));
            }
            let inside = |r: [f32; 3]| r.iter().all(|v| (0.0..=1.0).contains(v));
            for d in rec2020_edge() {
                let r = mul3(&to_out, d);
                let out = op.unclamped(d);
                if inside(r) {
                    // Display P3's red reaches a sliver past Rec. 2020's
                    assert_eq!(out, r, "{}: {d:?}", space.label());
                    continue;
                }
                // Rec. 2020's edge lies past the bound's onset, which moves it toward the output's
                // nearest colour: lightness by up to 0.1 and hue by up to 0.34 rad (Display P3's)
                let [l0, c0, h0] = lab_to_lch(oklab_from_2020(d));
                let [l, c, h] = lab_to_lch(oklab_from_2020(mul3(&from_out, out)));
                let hue = ((h - h0 + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU) - std::f32::consts::PI).abs();
                assert!((l - l0).abs() < 0.11 && hue < 0.35 && c < c0, "{}: {d:?} -> {out:?}", space.label());
                // it comes to the output's edge: 0.93 or more of the chroma where the line at its
                // lightness and hue first leaves the output gamut
                let at = |chroma: f32| inside(mul3(&to_out, oklab_to_2020(lch_to_lab([l, chroma, h]))));
                let first = (1..=4000).map(|i| i as f32 * c0 / 4000.0).find(|chroma| !at(*chroma)).unwrap_or(c0);
                assert!(c >= first * 0.93, "{}: {d:?} -> {out:?} stops at chroma {c}, the edge is at {first}", space.label());
            }
        }
    }

    #[test]
    fn output_knee_keeps_in_gamut_colours_in_every_output_space() {
        use crate::metrics::{delta_e, lab};
        let from_srgb = li_color::SRGB.to_space(&li_color::REC2020).to_f32();
        let out =
            |space: OutputSpace, d: [f32; 3]| mul3(&space.rgb_space().to_space(&li_color::REC2020).to_f32(), crate::gamut::Op::of(space).apply(d));
        let patch = |rgb: [u8; 3]| mul3(&from_srgb, rgb.map(|v| li_color::transfer::srgb_to_linear(v as f32 / 255.0)));
        // ColorChecker yellow and orange, and the sRGB primaries. The roll starts at 0.85 of the
        // output's edge and the rail at 0.9 of the way to white, so a saturated colour inside sRGB
        // moves a little: ColorChecker yellow by dE00 1.10 in sRGB, sRGB red by 2.33.
        for (rgb, tolerance) in [([231, 199, 31], 1.2), ([214, 126, 44], 0.5), ([255, 0, 0], 2.4), ([0, 255, 0], 2.4), ([0, 0, 255], 2.4)] {
            let d = patch(rgb);
            for space in OutputSpace::ALL {
                let e = delta_e(lab(d), lab(out(space, d)));
                assert!(e < tolerance, "{rgb:?} in {}: dE00 {e}", space.label());
            }
            let e = delta_e(lab(out(OutputSpace::Srgb, d)), lab(out(OutputSpace::ProPhoto, d)));
            assert!(e < tolerance, "{rgb:?}: sRGB vs ProPhoto dE00 {e}");
        }
        // Wider spaces hold the whole working gamut, but the rail tops every output under sRGB's
        // white so every export shows the same lights: Rec. 2020's bright edge keeps its OkLab hue
        // within 0.074 rad and 0.78 of its chroma (ProPhoto; 0.84 in Rec. 2020).
        let lch = |c: [f32; 3]| li_color::perceptual::lab_to_lch(li_color::perceptual::oklab_from_2020(c));
        for space in [OutputSpace::ProPhoto, OutputSpace::Rec2020] {
            for d in rec2020_edge() {
                let ([_, c0, h0], [_, c, h]) = (lch(d), lch(out(space, d)));
                assert!(c >= c0 * 0.78 && (h - h0).abs() < 0.075, "{}: {d:?} chroma x{}, hue {}", space.label(), c / c0, h - h0);
            }
        }
    }

    #[test]
    fn luminance_master_keeps_channel_ratios_and_rgb_mode_refines_saturation() {
        use lightcraft_geom::Point;
        let mut curve = ToneCurve { master: vec![Point::new(0., 0.), Point::new(0.4, 0.5), Point::new(1., 1.)], ..Default::default() };
        let c = [0.16, 0.08, 0.04];
        let t = curve_luts(&curve).unwrap();
        let a = t.apply(c, 1.);
        assert!((a[0] / a[1] - c[0] / c[1]).abs() < 1e-5);
        assert!((a[1] / a[2] - c[1] / c[2]).abs() < 1e-5);
        assert_eq!(t.apply(c, 0.), a, "luminance curve already preserves chroma");
        curve.mode = lightcraft_develop::CurveMode::Rgb;
        let t = curve_luts(&curve).unwrap();
        assert_ne!(t.apply(c, 0.), t.apply(c, 1.));
    }
}
