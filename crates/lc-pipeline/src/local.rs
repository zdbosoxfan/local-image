//! Scene-linear preparation: white balance + exposure, and the spatial planes the per-pixel stage
//! needs (edge-aware base layer for highlights/shadows, clarity/texture bands, dehaze veil).

use crate::blur::gaussian;
use li_color::cct::{temp_tint_to_xy, wb_matrix};
use li_color::{REC2020, luminance_2020};
use lightcraft_develop::DevelopSettings;
use std::sync::Arc;

use li_raster::{GrayFrame, RgbFrame, par_join};

use crate::geometry::Frame;
use crate::{Prepared, Quality, SourceInfo, for_rows, masks, timed};

/// White balance (relative to the source's as-shot white), the film negative conversion and
/// exposure, in place.
pub fn scene_linear_pre(img: &mut RgbFrame, info: &SourceInfo, s: &DevelopSettings) {
    let gain = 2f32.powf(s.light.exposure as f32);
    match crate::negative::params(s) {
        Some(k) => {
            wb_gain(img, info, s, 1.0);
            crate::negative::apply_params(img, &k);
            img.map_in_place(|p| p.map(|v| v * gain));
        }
        None => wb_gain(img, info, s, gain),
    }
}

/// The camera look's hue/saturation table that a raw's decoder leaves to the render
/// ([`SourceInfo::source_hue_sat`]), in place: it comes before white balance.
pub fn source_look(img: &mut RgbFrame, info: &SourceInfo) {
    if let Some(look) = info.source_hue_sat.as_deref().and_then(crate::source_color::HueSat::new) {
        img.map_in_place(|rgb| look.apply(rgb));
    }
}

/// White balance only (exposure is applied by the per-pixel stage, see [`crate::Prepared`]).
pub fn white_balance(img: &mut RgbFrame, info: &SourceInfo, s: &DevelopSettings) {
    wb_gain(img, info, s, 1.0);
}

/// The white-balance matrix (linear Rec.2020, luminance-preserving) for the settings, or `None`
/// when the as-shot white is kept. Colour calibration starts from the same camera-space balance and
/// adapts from its white: folded in here when it is linear, its per-pixel part following in
/// [`white_balance`] otherwise.
pub fn wb_matrix_for(info: &SourceInfo, s: &DevelopSettings) -> Option<[[f32; 3]; 3]> {
    let wb = white_change_for(info, s);
    let Some(cc) = crate::colorcal::of(info, s) else {
        return wb.map(keep_neutral_luminance);
    };
    let base = wb.unwrap_or(li_color::Mat3::IDENTITY);
    Some(if cc.is_linear() {
        keep_neutral_luminance(li_color::Mat3(cc.matrix.map(|r| r.map(f64::from))).mul(&base))
    } else {
        let m = keep_neutral_luminance(base);
        let gain = cc.white_gain(m.map(|r| r.iter().sum()));
        m.map(|r| r.map(|v| v * gain))
    })
}

/// The White Balance section's change from the as-shot white: in camera space (the decoder's
/// matrix and multipliers undone, then those of the new white) when the source has a camera model.
fn white_change_for(info: &SourceInfo, s: &DevelopSettings) -> Option<li_color::Mat3> {
    let (t, tint) = effective_wb(info, s);
    if (t - info.as_shot_temp).abs() < 1e-6 && (tint - info.as_shot_tint).abs() < 1e-6 {
        return None;
    }
    Some(match info.camera_color {
        Some(camera) => camera.change(temp_tint_to_xy(t, tint)),
        None => white_change((info.as_shot_temp, info.as_shot_tint), (t, tint)),
    })
}

/// The white-balance change from white `from` to white `to` (temperature K, tint), as
/// [`wb_matrix_for`] builds it (linear Rec.2020, neutral luminance kept); `None` when they match.
pub fn wb_change(from: (f64, f64), to: (f64, f64)) -> Option<[[f32; 3]; 3]> {
    if (from.0 - to.0).abs() < 1e-6 && (from.1 - to.1).abs() < 1e-6 {
        return None;
    }
    Some(keep_neutral_luminance(white_change(from, to)))
}

/// The plain Rec.2020 white-balance change from white `from` to white `to` (temperature K, tint).
fn white_change(from: (f64, f64), to: (f64, f64)) -> li_color::Mat3 {
    let set = wb_matrix(&REC2020, temp_tint_to_xy(to.0, to.1));
    let shot = wb_matrix(&REC2020, temp_tint_to_xy(from.0, from.1));
    set.mul(&shot.inverse().unwrap_or(li_color::Mat3::IDENTITY))
}

/// `m` scaled so neutral luminance is preserved (white balance does not change exposure).
fn keep_neutral_luminance(m: li_color::Mat3) -> [[f32; 3]; 3] {
    let y = li_color::luminance_2020_f64(m.apply([1.0, 1.0, 1.0]));
    m.mul(&li_color::Mat3::diag(1.0 / y, 1.0 / y, 1.0 / y)).to_f32()
}

/// A camera profile's hue/saturation map and look table at the white balance in effect, as the
/// white-balance stage applies them after its matrix.
#[derive(Clone, Debug)]
pub struct ProfileStage {
    tables: li_color::profile::ProfileTables,
    baseline: f32,
    ev: f32,
}

impl ProfileStage {
    /// `None` without a camera profile, or when it has neither table.
    pub fn of(info: &SourceInfo, s: &DevelopSettings) -> Option<ProfileStage> {
        let profile = info.camera_profile.as_ref()?;
        let (t, tint) = effective_wb(info, s);
        let weights =
            info.camera_color.map_or([1.0, 0.0, 0.0], |camera| li_color::camera::illuminant_weights(&camera.color, temp_tint_to_xy(t, tint)));
        let tables = li_color::profile::ProfileTables::new_weighted(profile, weights)?;
        // The look table comes after the user's exposure (DNG spec): it sees the exposed values,
        // which are scaled back so exposure itself still applies later. A negative's exposure
        // follows its conversion instead.
        let ev = if crate::negative::params(s).is_none() { (s.light.exposure as f32).exp2() } else { 1.0 };
        Some(ProfileStage { tables, baseline: info.baseline_gain.max(1e-9), ev })
    }

    #[inline]
    pub fn apply(&self, c: [f32; 3]) -> [f32; 3] {
        self.tables.apply(c.map(|v| v / self.baseline), self.baseline * self.ev).map(|v| v / self.ev)
    }

    /// The device transcription of [`Self::apply`]: the parameter words and the tables' entries.
    /// Parameters: baseline, exposure gain, the two ProPhoto matrices (row-major), then per table
    /// (map, look) its hue, saturation and value divisions (0 hue divisions: no table), sRGB
    /// value axis and first entry.
    pub fn gpu_words(&self) -> (Vec<u32>, Vec<u32>) {
        let t = &self.tables;
        let mut p = vec![self.baseline.to_bits(), self.ev.to_bits()];
        p.extend(t.to_prophoto.iter().chain(&t.from_prophoto).flatten().map(|v| v.to_bits()));
        let mut entries = Vec::new();
        for table in [&t.hue_sat, &t.look] {
            match table {
                Some(table) => {
                    p.extend(
                        [table.hue_divisions, table.sat_divisions, table.val_divisions, table.srgb_value.into(), entries.len() / 3].map(|v| v as u32),
                    );
                    entries.extend(table.data.iter().flatten().map(|v| v.to_bits()));
                }
                None => p.extend([0; 5]),
            }
        }
        (p, entries)
    }
}

fn wb_gain(img: &mut RgbFrame, info: &SourceInfo, s: &DevelopSettings, gain: f32) {
    let m = wb_matrix_for(info, s);
    // a non-linear colour calibration: its per-pixel part after the matrix
    let cc = crate::colorcal::of(info, s).filter(|c| !c.is_linear());
    let tables = ProfileStage::of(info, s);
    let w = img.width;
    for_rows(&mut img.data, w, |_, row| {
        for p in row.iter_mut() {
            let mut c = *p;
            if let Some(m) = &m {
                c = [
                    m[0][0] * c[0] + m[0][1] * c[1] + m[0][2] * c[2],
                    m[1][0] * c[0] + m[1][1] * c[1] + m[1][2] * c[2],
                    m[2][0] * c[0] + m[2][1] * c[1] + m[2][2] * c[2],
                ];
            }
            if let Some(tables) = &tables {
                c = tables.apply(c);
            }
            if let Some(cc) = &cc {
                c = cc.apply(c);
            }
            *p = c.map(|v| v * gain);
        }
    });
}

/// The temperature and tint mode `mode` stands for on a source with `info`: the as-shot white, or
/// a preset's (Lightroom's values on raws, the same shift from daylight on rendered files). `None`
/// for Auto and Custom, which carry their own numbers.
pub fn mode_wb(info: &SourceInfo, mode: lightcraft_develop::WbMode) -> Option<(f64, f64)> {
    match mode {
        lightcraft_develop::WbMode::AsShot => Some((info.as_shot_temp, info.as_shot_tint)),
        m => m.preset().map(|(t, tint)| if info.raw && !info.relative_wb { (t, tint) } else { (6500.0 * t / 5500.0, tint) }),
    }
}

/// The white balance actually in effect (presets resolve to their Kelvin values for raw files).
pub fn effective_wb(info: &SourceInfo, s: &DevelopSettings) -> (f64, f64) {
    use lightcraft_develop::WbMode;
    match s.wb.mode {
        WbMode::AsShot => (info.as_shot_temp, info.as_shot_tint),
        m if info.raw && !info.relative_wb => m.preset().unwrap_or((s.wb.temp, s.wb.tint)),
        _ => (s.wb.temp, s.wb.tint),
    }
}

/// Self-guided filter (He et al.) on a single plane with Gaussian windows of `sigma` px.
pub fn guided(p: &GrayFrame, sigma: f32, eps: f32) -> GrayFrame {
    let (ma, mb) = guided_coeffs(p, sigma, eps);
    guided_apply(p, &ma, &mb)
}

/// Blurred guided-filter coefficients (mean a, mean b) of `p`; every pass row-parallel, and the
/// two independent blurs of each step run side by side.
fn guided_coeffs(p: &GrayFrame, sigma: f32, eps: f32) -> (GrayFrame, GrayFrame) {
    let (mean, corr) = par_join(|| gaussian(p, sigma), || gaussian(&p.map(|v| v * v), sigma));
    let a = corr.zip_map(&mean, |c, m| {
        let var = (c - m * m).max(0.0);
        var / (var + eps)
    });
    let b = mean.zip_map(&a, |m, a| m - a * m);
    par_join(|| gaussian(&a, sigma), || gaussian(&b, sigma))
}

/// `q = a·p + b` per pixel.
fn guided_apply(p: &GrayFrame, a: &GrayFrame, b: &GrayFrame) -> GrayFrame {
    let mut q = GrayFrame::new(p.width, p.height);
    let w = p.width;
    for_rows(&mut q.data, w, |y, row| {
        for ((v, pv), (av, bv)) in row.iter_mut().zip(p.row(y)).zip(a.row(y).iter().zip(b.row(y))) {
            *v = av * pv + bv;
        }
    });
    q
}

/// Fast guided filter (He & Sun 2015): coefficients computed on a `s×` subsampled plane and
/// bilinearly upsampled; the output keeps full-resolution edges. Equivalent to [`guided`] for
/// large windows at a fraction of the cost.
pub fn guided_fast(p: &GrayFrame, sigma: f32, eps: f32) -> GrayFrame {
    use li_raster::resample::Filter;
    let s = guided_fast_step(sigma);
    if s <= 1 {
        return guided(p, sigma, eps);
    }
    let (lw, lh) = (p.width.div_ceil(s).max(1), p.height.div_ceil(s).max(1));
    let lo = p.resize(lw, lh, Filter::Box);
    let (ma, mb) = guided_coeffs(&lo, sigma / s as f32, eps);
    let up = |c: &GrayFrame| c.resize(p.width, p.height, Filter::Bilinear);
    guided_apply(p, &up(&ma), &up(&mb))
}

/// Subsampling step of [`guided_fast`] for `sigma` (1 = no subsampling: the plain guided filter).
pub fn guided_fast_step(sigma: f32) -> usize {
    (sigma / 3.0).floor().clamp(1.0, 16.0) as usize
}

/// Wavelet NR of a source image through the sensor model `calibration` when its pixels still follow
/// it: `info.camera_noise` for the resampled source, [`noise_calibration`] after the linear stage.
pub fn denoise_source(
    img: &mut RgbFrame,
    s: &DevelopSettings,
    src_long: usize,
    px_per_long: f64,
    info: &SourceInfo,
    calibration: Option<crate::detail::nr::NoiseCalibration>,
) {
    let scale = crate::detail::out_per_orig(px_per_long, src_long, info.sensor_scale);
    let Some(p) = crate::detail::nr_params(s, scale) else {
        return;
    };
    if let Some(calibration) = calibration {
        crate::timed("profiled wavelet NR", || crate::detail::nr::denoise_profiled(img, &p, &calibration));
    } else {
        crate::timed("wavelet NR", || crate::detail::denoise(img, &p));
    }
}

/// The sensor model of the linear stage's output, carried through the same WB matrix as its
/// pixels; `None` once a nonlinear step (the camera's tables, a negative, a nonlinear
/// calibration) lies between it and the decode.
pub fn noise_calibration(info: &SourceInfo, s: &DevelopSettings) -> Option<crate::detail::nr::NoiseCalibration> {
    let nonlinear = info.camera_profile.is_some()
        || info.source_hue_sat.is_some()
        || crate::negative::params(s).is_some()
        || crate::colorcal::of(info, s).is_some_and(|c| !c.is_linear());
    let mut profile = info.camera_noise.filter(|_| !nonlinear)?;
    if let Some(wb) = wb_matrix_for(info, s) {
        let wb = li_color::Mat3(wb.map(|r| r.map(f64::from)));
        let camera = li_color::Mat3(profile.camera_to_working.map(|r| r.map(f64::from)));
        profile.camera_to_working = wb.mul(&camera).to_f32();
    }
    Some(profile)
}

pub fn log_lum(c: [f32; 3]) -> f32 {
    (luminance_2020(c).max(1e-7) / crate::tone::GREY).log2()
}

/// Spatial planes of one (pre-exposure) image, each tagged with the radius it was computed at.
/// `key` identifies the image; see [`crate::StageCache`].
#[derive(Clone, Default)]
pub(crate) struct Planes {
    pub key: u64,
    pub log_l: Option<Arc<GrayFrame>>,
    pub base: Option<(u32, Arc<GrayFrame>)>,
    pub clarity: Option<(u32, Arc<GrayFrame>)>,
    pub texture: Option<(u32, Arc<GrayFrame>)>,
    ///  log luminance blurred once and twice by the sharpening radius.
    pub sharp: Option<(u32, Arc<GrayFrame>, Arc<GrayFrame>)>,
    ///  the refined dark channel and its coloured airlight (see [`crate::detail`]).
    pub haze: Option<Arc<crate::detail::Haze>>,
    /// Blurred chromaticity (local Moiré / Noise).
    pub chroma: Option<(u32, Arc<RgbFrame>)>,
    /// Develop layers' noise reduction: the image denoised again with a layer's settings, by
    /// their key (see [`crate::layers::nr_images`]).
    pub layer_nr: Vec<(u64, Arc<RgbFrame>)>,
    pub layer_sharp: Vec<(u32, Arc<GrayFrame>, Arc<GrayFrame>)>,
    /// The tone equalizer's mask (pre-exposure zones, see [`crate::toneeq::mask_plane`]) by the
    /// key of its radius and epsilon.
    pub tone_eq: Option<(u64, Arc<GrayFrame>)>,
    /// Log luminance of the image masks select on when it is not this one: the primary stage's
    /// input, which `key` identifies as well.
    pub selection_log: Option<Arc<GrayFrame>>,
}

/// Reuse `slot` if it was computed at `sigma`, else compute and store it.
fn plane_at(slot: &mut Option<(u32, Arc<GrayFrame>)>, sigma: f32, f: impl FnOnce() -> GrayFrame) -> Arc<GrayFrame> {
    match slot {
        Some((k, p)) if *k == sigma.to_bits() => p.clone(),
        _ => {
            let p = Arc::new(f());
            *slot = Some((sigma.to_bits(), p.clone()));
            p
        }
    }
}

/// Guided-filter epsilons (EV²) of the highlights/shadows base and the clarity band.
pub const BASE_EPS: f32 = 0.35;
pub const CLARITY_EPS: f32 = 0.8;

/// Radius of the local Moiré / colour-noise chromaticity blur, as a fraction of the long edge.
pub const CHROMA_SIGMA: f32 = 0.004;

/// Radii (px) of the spatial planes the settings need (`None` = not needed).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PlaneSigmas {
    /// Edge-aware base for highlights/shadows (fast guided filter, [`BASE_EPS`]).
    pub base: Option<f32>,
    /// Clarity band (fast guided filter, [`CLARITY_EPS`]).
    pub clarity: Option<f32>,
    /// Texture / sharpening band (Gaussian).
    pub texture: Option<f32>,
    /// Chromaticity blur for local Moiré / colour noise (Gaussian).
    pub chroma: Option<f32>,
    ///  sharpening blur (true Gaussian, output px).
    pub sharp: Option<f32>,
    ///  the dehaze plane (dark channel prior) is needed.
    pub haze: bool,
}

/// The planes `s` needs at `px_per_long`; `out_per_orig` (see [`crate::detail::out_per_orig`])
/// sizes the sharpening radius.
pub fn plane_sigmas(s: &DevelopSettings, px_per_long: f64, out_per_orig: f32, q: Quality) -> PlaneSigmas {
    let ppl = px_per_long as f32;
    let local_any = |f: fn(&lightcraft_develop::LocalAdjustments) -> f64| s.masks.iter().any(|m| f(&m.adjust) != 0.0);
    let tone_active =
        s.light.highlights != 0.0 || s.light.shadows != 0.0 || s.masks.iter().any(|m| m.adjust.highlights != 0.0 || m.adjust.shadows != 0.0);
    // Edge-aware base at ~1.5% of the long edge (EV² epsilon: edges of > ~0.6 EV are preserved).
    let (l_base, l_clarity, l_texture, l_dark, l_sharp) = crate::layers::planes_needed(s);
    let tone_active = tone_active || l_base;
    let base = tone_active.then(|| {
        let sigma = (0.015 * ppl).max(1.0);
        if q == Quality::Draft { sigma.min(24.0) } else { sigma }
    });
    let clarity = (s.effects.clarity != 0.0 || local_any(|a| a.clarity) || l_clarity).then(|| (0.012 * ppl).max(1.0));
    // local Noise and Defringe read the fine detail band too
    // (sharpening has planes of its own)
    let texture = (s.effects.texture != 0.0
        || local_any(|a| a.texture)
        || local_any(|a| a.sharpness)
        || local_any(|a| a.noise)
        || s.masks.iter().any(|m| m.adjust.defringe > 0.0)
        || l_texture)
        .then(|| (0.0018 * ppl).max(0.6));
    let dehaze = s.effects.dehaze != 0.0 || local_any(|a| a.dehaze) || l_dark;
    let chroma = (local_any(|a| a.moire) || s.masks.iter().any(|m| m.adjust.noise > 0.0)).then(|| (CHROMA_SIGMA * ppl).max(1.0));
    let sharp = (s.section_enabled("detail") && s.detail.sharpen_amount != 0.0 || local_any(|a| a.sharpness) || l_sharp)
        .then(|| crate::detail::sharp_sigma(s, out_per_orig))
        .filter(|sg| *sg >= crate::detail::SHARP_MIN_SIGMA);
    PlaneSigmas { base, clarity, texture, chroma, sharp, haze: dehaze }
}

/// The spatial planes the per-pixel stage needs for `img` (white-balanced, before exposure),
/// reusing whatever `planes` already holds for it. Missing planes are computed side by side (each
/// one alone scales poorly: the guided filters work on small subsampled grids). Masks select on
/// `selection` when given: the primary stage's input, so both stages apply the same alphas.
#[allow(clippy::too_many_arguments)]
pub(crate) fn prepare(
    img: Arc<RgbFrame>,
    selection: Option<Arc<RgbFrame>>,
    s: &DevelopSettings,
    info: &SourceInfo,
    frame: &Frame,
    px_per_long: f64,
    src_long: usize,
    q: Quality,
    planes: &mut Planes,
) -> Prepared {
    let log_l = planes.log_l.get_or_insert_with(|| Arc::new(timed("log_l", || img.map(log_lum)))).clone();
    let opo = crate::detail::out_per_orig(px_per_long, src_long, info.sensor_scale);
    let PlaneSigmas { base: base_sigma, clarity: clarity_sigma, texture: texture_sigma, chroma: chroma_sigma, sharp: sharp_sigma, haze: haze_on } =
        plane_sigmas(s, px_per_long, opo, q);

    let Planes { base: sb, clarity: sc, texture: st, chroma: sch, sharp: ssh, haze: shz, .. } = planes;
    // Detail: the sharpening blurs and the dehaze plane
    let sharp = sharp_sigma.map(|sg| match ssh {
        Some((k, b1, b2)) if *k == sg.to_bits() => (b1.clone(), b2.clone(), sg),
        _ => {
            let (b1, b2) = timed("sharpen", || crate::detail::sharp_planes(&log_l, sg));
            let (b1, b2) = (Arc::new(b1), Arc::new(b2));
            *ssh = Some((sg.to_bits(), b1.clone(), b2.clone()));
            (b1, b2, sg)
        }
    });
    let haze = haze_on.then(|| shz.get_or_insert_with(|| Arc::new(timed("dehaze", || crate::detail::haze_plane(&img, opo)))).clone());
    let chroma_blur = chroma_sigma.map(|sg| match sch {
        Some((k, c)) if *k == sg.to_bits() => c.clone(),
        _ => {
            let c = timed("chroma", || Arc::new(gaussian(&img.map(masks::chromaticity), sg)));
            *sch = Some((sg.to_bits(), c.clone()));
            c
        }
    });
    let l = &log_l;
    let (base, (clarity_blur, texture_blur)) = par_join(
        || base_sigma.map(|sg| plane_at(sb, sg, || timed("base", || guided_fast(l, sg, BASE_EPS)))),
        || {
            par_join(
                || clarity_sigma.map(|sg| plane_at(sc, sg, || timed("clarity", || guided_fast(l, sg, CLARITY_EPS)))),
                || texture_sigma.map(|sg| plane_at(st, sg, || timed("texture", || gaussian(l, sg)))),
            )
        },
    );
    let base = base.unwrap_or_else(|| log_l.clone());
    let ev = s.light.exposure as f32;
    let selection = selection.map(|src| {
        let log = planes.selection_log.get_or_insert_with(|| Arc::new(timed("selection log", || src.map(log_lum)))).clone();
        (src, log)
    });
    let (sel_img, sel_log) = selection.as_ref().map_or((&img, &log_l), |(img, log)| (img, log));
    let masks =
        timed("masks", || masks::evaluate_with_tone(&s.masks, frame, img.width, img.height, sel_img, sel_log, ev, &masks::selection_tone(s, info)));
    let mut layer_sharp = Vec::new();
    let mut wanted = Vec::new();
    for (mask, m) in s.masks.iter().filter(|m| m.visible && !m.components.is_empty()).enumerate() {
        if let Some(d) = m.tools.detail.filter(|d| d.sharpen_amount != 0.0) {
            let sg = d.sharpen_radius.clamp(0.5, 3.0) as f32 * opo;
            if sg < crate::detail::SHARP_MIN_SIGMA {
                continue;
            }
            let key = sg.to_bits();
            wanted.push(key);
            let pair = match planes.layer_sharp.iter().find(|p| p.0 == key) {
                Some((_, a, b)) => (a.clone(), b.clone()),
                None => {
                    let (a, b) = crate::detail::sharp_planes(&log_l, sg);
                    let pair = (Arc::new(a), Arc::new(b));
                    planes.layer_sharp.push((key, pair.0.clone(), pair.1.clone()));
                    pair
                }
            };
            layer_sharp.push((mask, pair.0, pair.1, sg));
        }
    }
    planes.layer_sharp.retain(|p| wanted.contains(&p.0));
    let layer_nr = timed("layer nr", || crate::layers::nr_images(&img, s, info, src_long, px_per_long, &mut planes.layer_nr));
    let tone_eq = crate::toneeq::mask_wanted(s).then(|| {
        let (sg, eps) = crate::toneeq::mask_sigma_eps(s, px_per_long);
        let k = crate::hash_of((
            sg.to_bits(),
            eps.to_bits(),
            s.light.exposure.to_bits(),
            s.tone_eq.mask_exposure.to_bits(),
            s.tone_eq.mask_contrast.to_bits(),
        ));
        match &planes.tone_eq {
            Some((kk, p)) if *kk == k => p.clone(),
            _ => {
                let p = Arc::new(timed("tone eq mask", || {
                    crate::toneeq::mask_plane_adjusted(
                        &img,
                        sg,
                        eps,
                        (s.light.exposure + s.tone_eq.mask_exposure) as f32,
                        s.tone_eq.mask_contrast as f32,
                    )
                }));
                planes.tone_eq = Some((k, p.clone()));
                p
            }
        }
    });
    Prepared { img, log_l, base, clarity_blur, texture_blur, chroma_blur, masks, layer_nr, px_per_long, tone_eq, selection, sharp, haze, layer_sharp }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guided_preserves_step_edges_and_flattens_texture() {
        let p = GrayFrame::from_fn(80, 20, |x, y| if x < 40 { -2.0 } else { 2.0 } + if (x + y) % 2 == 0 { 0.05 } else { -0.05 });
        let q = guided(&p, 4.0, 0.3);
        // edge kept
        assert!(q.get(35, 10) < -1.5 && q.get(45, 10) > 1.5);
        // checkerboard texture removed away from the edge
        assert!((q.get(10, 10) - q.get(11, 10)).abs() < 0.02);
    }

    #[test]
    fn wb_as_shot_is_identity_and_warming_adds_red() {
        let s = DevelopSettings::default();
        let info = SourceInfo::default();
        let mut img = RgbFrame::filled(4, 4, [0.3, 0.3, 0.3]);
        scene_linear_pre(&mut img, &info, &s);
        assert!((img.get(0, 0)[0] - 0.3).abs() < 1e-6);
        let mut warm = s.clone();
        warm.wb.mode = lightcraft_develop::WbMode::Custom;
        warm.wb.temp = 9000.0;
        let mut img2 = RgbFrame::filled(4, 4, [0.3, 0.3, 0.3]);
        scene_linear_pre(&mut img2, &info, &warm);
        let c = img2.get(0, 0);
        assert!(c[0] > c[2], "{c:?}");
        // luminance preserved
        assert!((luminance_2020(c) - 0.3).abs() < 0.01);
    }

    #[test]
    fn daylight_preset_neutralises_a_d55_grey() {
        // A grey card under D55 in a frame balanced for D65: Lightroom's Daylight (5500 K, +10)
        // is that light, so the card renders neutral.
        let info = SourceInfo { raw: true, as_shot_temp: 6500.0, as_shot_tint: 0.0, ..SourceInfo::default() };
        let shot = wb_matrix(&REC2020, temp_tint_to_xy(6500.0, 0.0));
        let card = shot.apply(REC2020.from_xyz().apply(li_color::Xy::new(0.33242, 0.34743).to_xyz())).map(|v| (v * 0.18) as f32);
        let mut s = DevelopSettings::default();
        s.wb.mode = lightcraft_develop::WbMode::Daylight;
        let mut img = RgbFrame::filled(2, 2, card);
        white_balance(&mut img, &info, &s);
        let c = img.get(0, 0);
        let m = (c[0] + c[1] + c[2]) / 3.0;
        assert!(c.iter().all(|v| (v / m - 1.0).abs() < 3e-3), "{c:?}");
    }

    #[test]
    fn positive_tint_pushes_the_image_magenta() {
        let info = SourceInfo { raw: true, as_shot_temp: 5000.0, as_shot_tint: 0.0, ..SourceInfo::default() };
        let s = DevelopSettings {
            wb: lightcraft_develop::WhiteBalance { mode: lightcraft_develop::WbMode::Custom, temp: 5000.0, tint: 30.0 },
            ..DevelopSettings::default()
        };
        let mut img = RgbFrame::filled(2, 2, [0.2; 3]);
        white_balance(&mut img, &info, &s);
        let c = img.get(0, 0);
        assert!(c[1] < c[0] && c[1] < c[2], "global {c:?}");
        // a mask's tint goes through the same model
        let m = wb_change((5000.0, 0.0), (5000.0, 30.0)).expect("tint changes the white");
        let g = (0..3).map(|i| m[i].iter().sum::<f32>() * 0.2).collect::<Vec<_>>();
        assert!(g[1] < g[0] && g[1] < g[2], "mask {g:?}");
    }

    /// A profile whose look table doubles saturation from value 0.5 up and keeps it below 0.25.
    fn look_table_info() -> SourceInfo {
        use li_color::profile::{HsvTable, ProfileLook};
        let scale = [1.0, 1.0, 2.0, 2.0, 2.0];
        let data = scale.iter().flat_map(|k| [[0.0, *k, 1.0]; 2]).collect();
        let table = HsvTable { hue_divisions: 1, sat_divisions: 2, val_divisions: 5, data, srgb_value: false };
        let look = ProfileLook { look_table: Some(table), ..Default::default() };
        SourceInfo { raw: true, camera_profile: Some(Arc::new(look)), ..SourceInfo::default() }
    }

    /// Saturation (HSV, linear ProPhoto as the look table reads it) of linear Rec. 2020 `c`.
    fn prophoto_saturation(c: [f32; 3]) -> f32 {
        let to = li_color::PROPHOTO.from_xyz().mul(&li_color::bradford(li_color::D65, li_color::D50)).mul(&REC2020.to_xyz());
        let p = to.apply(c.map(f64::from));
        let (mx, mn) = (p[0].max(p[1]).max(p[2]), p[0].min(p[1]).min(p[2]));
        ((mx - mn) / mx) as f32
    }

    #[test]
    fn look_table_sees_the_exposed_value() {
        // ProPhoto (0.25, 0.2, 0.2): value 0.25, saturation 0.2; +1 EV takes it to value 0.5
        let to_prophoto = li_color::PROPHOTO.from_xyz().mul(&li_color::bradford(li_color::D65, li_color::D50)).mul(&REC2020.to_xyz());
        let c = to_prophoto.inverse().expect("invertible").apply([0.25, 0.2, 0.2]).map(|v| v as f32);
        let info = look_table_info();
        let mut s = DevelopSettings::default();
        for (ev, want) in [(0.0, 0.2), (1.0, 0.4)] {
            s.light.exposure = ev;
            let mut img = RgbFrame::filled(2, 2, c);
            white_balance(&mut img, &info, &s);
            let exposed = img.get(0, 0).map(|v| v * (ev as f32).exp2());
            let sat = prophoto_saturation(exposed);
            assert!((sat - want).abs() < 0.01, "{ev} EV: saturation {sat}, want {want}");
            // the exposure itself is still applied later, once
            let mut whole = RgbFrame::filled(2, 2, c);
            scene_linear_pre(&mut whole, &info, &s);
            let w = whole.get(0, 0);
            assert!(exposed.iter().zip(w).all(|(a, b)| (a - b).abs() < 1e-5), "{exposed:?} vs {w:?}");
        }
        // the linear stage is re-keyed by exposure only when a look table needs it
        let src = RgbFrame::filled(8, 8, c);
        let key = |info: &SourceInfo, ev: f64| {
            let s = DevelopSettings { light: lightcraft_develop::Light { exposure: ev, ..Default::default() }, ..DevelopSettings::default() };
            crate::plan(&src, info, &s, &crate::RenderRequest::fit(8, 8)).lin_key
        };
        assert_ne!(key(&info, 0.0), key(&info, 1.0));
        assert_eq!(key(&SourceInfo::default(), 0.0), key(&SourceInfo::default(), 1.0));
    }

    #[test]
    fn exposure_doubles() {
        let mut s = DevelopSettings::default();
        s.light.exposure = 1.0;
        let mut img = RgbFrame::filled(2, 2, [0.1, 0.2, 0.3]);
        scene_linear_pre(&mut img, &SourceInfo::default(), &s);
        assert!((img.get(1, 1)[2] - 0.6).abs() < 1e-5);
    }
}

#[cfg(test)]
mod fast_tests {
    use super::*;

    #[test]
    fn fast_guided_close_to_reference() {
        let p = GrayFrame::from_fn(160, 120, |x, y| ((x as f32 * 0.13).sin() + (y as f32 * 0.07).cos()) * 2.0 + if x > 80 { 1.5 } else { 0.0 });
        let a = guided(&p, 12.0, 0.3);
        let b = guided_fast(&p, 12.0, 0.3);
        let err: f32 = a.data.iter().zip(&b.data).map(|(u, v)| (u - v).abs()).sum::<f32>() / a.len() as f32;
        assert!(err < 0.08, "{err}");
    }
}

#[cfg(test)]
mod nr_tests {
    use super::*;

    #[test]
    fn luminance_nr_reduces_noise_keeps_mean() {
        let mut img = RgbFrame::from_fn(64, 64, |x, y| {
            let n = (((x * 7919 + y * 104729) % 97) as f32 / 97.0 - 0.5) * 0.06;
            [0.2 + n; 3]
        });
        let var = |im: &RgbFrame| {
            let m = im.data.iter().map(|p| p[1]).sum::<f32>() / im.len() as f32;
            (im.data.iter().map(|p| (p[1] - m).powi(2)).sum::<f32>() / im.len() as f32, m)
        };
        let (v0, m0) = var(&img);
        let mut s = DevelopSettings::default();
        s.detail.nr_luminance = 80.0;
        denoise_source(&mut img, &s, 64, 64.0, &SourceInfo::default(), None);

        let (v1, m1) = var(&img);
        assert!(v1 < v0 * 0.5, "{v0} -> {v1}");
        assert!((m1 - m0).abs() < 0.01, "mean {m0} -> {m1}");
    }
}
