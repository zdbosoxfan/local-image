//! Primary Develop tools. Scene-linear, unclipped Rec.2020, after WB/reconstruction.
//! LI Tone uses vkdt's local-Laplacian construction (BSD-2-Clause) with a smooth
//! EV remap, a fixed EV grid of intensity samples, and a pyramid reaching 1×1, applied as a
//! ratio-preserving gain. Its Highlights and Shadows ramps are placed by the frame's own key
//! ([`tone_pivot`]), the idea of Greycard's region-placed tone sliders (GPL-3.0-or-later, see
//! `docs/PORTS.md`).
use crate::{Plan, SourceInfo, eigf, llf, ucs};
use li_raster::resample::Filter;
use li_raster::{GrayFrame, RgbFrame};
use lightcraft_develop::{ClarityMode, DevelopSettings, SkinTone};
use std::sync::Arc;

pub const PROXY_PIXELS: usize = 2_000_000;
/// LI Tone's γ grid, fixed in EV so Highlights and Shadows never depend on unrelated content
/// (a dark corner, a crop, a bright lamp); values beyond it use the end samples.
pub const TONE_LO: f32 = -14.;
pub const TONE_HI: f32 = 8.;
pub const TONE_GAMMA: usize = 19;
/// How far [`tone_pivot`] follows the frame's key from mid grey, in stops either way.
pub const TONE_PIVOT: (f32, f32) = (-2., 2.);
/// Highlights at ±1 moves the tones over the pivot by up to `HIGHLIGHTS_STOPS` stops, its ramp
/// rising over `HIGHLIGHTS_REACH` stops; Shadows likewise under it. A smoothstep's steepest slope
/// is 1.5 over its width, so at a slider's limit a ramp changes the large-scale curve's slope by
/// at most `1.5 * STOPS / REACH` ([`TONE_MAX_SLOPE`]); the ramps meet at the pivot and never
/// overlap, so the curve never turns back.
const HIGHLIGHTS_STOPS: f32 = 1.6;
pub(crate) const HIGHLIGHTS_REACH: f32 = 4.;
const SHADOWS_STOPS: f32 = 1.8;
const SHADOWS_REACH: f32 = 6.;
/// The most either ramp changes the slope of `x + tone_gain(x)` at a slider's limit (Highlights';
/// Shadows' is 0.45).
pub const TONE_MAX_SLOPE: f32 = 1.5 * HIGHLIGHTS_STOPS / HIGHLIGHTS_REACH;
/// Clarity's γ samples over its −12..+12 EV map: 0.5 EV apart, a third of its σ, so the
/// interpolated detail gain (and Clarity's strength) is the same at every tone.
pub const CLARITY_GAMMA: usize = 48;
/// Scales Clarity's detail term: the overall strength of the slider.
pub const CLARITY_GAIN: f32 = 0.38;

/// Independent stage guards. Neutral controls never build a plane or run a pixel pass.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stages {
    pub calibration: bool,
    pub tone: bool,
    pub clarity: bool,
    pub texture: bool,
    pub structure: bool,
    pub equalizer: bool,
    pub balance: bool,
    pub skin: bool,
}
impl Stages {
    pub fn of(s: &DevelopSettings) -> Self {
        Self {
            calibration: calibration(s).is_some(),
            tone: s.light.highlights != 0. || s.light.shadows != 0.,
            clarity: s.section_enabled("effects") && s.effects.clarity != 0.,
            texture: s.section_enabled("effects") && s.effects.texture != 0.,
            structure: s.section_enabled("effects") && s.effects.structure != 0.,
            equalizer: !s.mixer.is_neutral() || crate::is_bw(s),
            balance: s.color.vibrance != 0. || s.color.saturation != 0. || !s.grading.is_neutral(),
            skin: s.section_enabled("skinTone") && s.skin_tone.reference.is_some() && (s.skin_tone.uniformity != 0. || s.skin_tone.lightness != 0.),
        }
    }
    pub fn any(self) -> bool {
        self.calibration || self.tone || self.clarity || self.texture || self.structure || self.equalizer || self.balance || self.skin
    }
    pub fn proxy(self) -> bool {
        self.tone || self.clarity
    }
}

/// Camera Calibration's primaries matrix and shadows tint, when the section changes colours.
pub fn calibration(s: &DevelopSettings) -> Option<(Option<[[f32; 3]; 3]>, f32)> {
    if !s.section_enabled("calibration") {
        return None;
    }
    let tint = (s.calibration.shadows_tint / 100.) as f32;
    let m = crate::colorops::calibration_matrix(&s.calibration);
    (m.is_some() || tint != 0.).then_some((m, tint))
}

pub fn needs_proxy(s: &DevelopSettings) -> bool {
    Stages::of(s).proxy()
        || s.masks.iter().any(|m| {
            m.visible && !m.is_empty_live() && {
                let mut d = m.tools.view((6500., 0.));
                d.light.highlights += m.adjust.highlights;
                d.light.shadows += m.adjust.shadows;
                d.effects.clarity += m.adjust.clarity;
                d.disabled_sections = s.disabled_sections.clone();
                Stages::of(&d).proxy()
            }
        })
}

pub fn smooth(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0., 1.);
    t * t * (3. - 2. * t)
}
/// `x` with slope 1 at 0, approaching `lo` (< 0) and `hi` (> 0) smoothly (tanh), monotone.
/// The exponential form stays finite for any `x`, as on the GPU.
pub fn soft_bound(x: f32, lo: f32, hi: f32) -> f32 {
    let limit = if x < 0. { -lo } else { hi };
    let e = (-2. * x.abs() / limit).exp();
    (limit * (1. - e) / (1. + e)).copysign(x)
}
fn norm(c: [f32; 3]) -> f32 {
    ((c[0] * c[0] + c[1] * c[1] + c[2] * c[2]) / 3.).sqrt()
}
pub fn log_light(c: [f32; 3]) -> f32 {
    let n = norm(c).max(1e-7);
    let mx = c[0].max(c[1]).max(c[2]);
    let t = smooth(0., 3., (n / 0.18).log2());
    ((n + (mx - n) * t).max(1e-7) / 0.18).log2()
}
/// The slider remap, in stops at log light `l` for a frame whose ramps meet at `pivot`
/// ([`tone_pivot`]). Its slope is bounded ([`TONE_MAX_SLOPE`]), its first derivative continuous,
/// and for sliders within ±1 ([`tone_sliders`]) it preserves ordering.
/// Whites and Blacks are not local: they reshape the global tone map in the finish stage.
pub fn tone_gain(l: f32, hl: f32, sh: f32, pivot: f32) -> f32 {
    let u = l - pivot;
    HIGHLIGHTS_STOPS * hl * smooth(0., HIGHLIGHTS_REACH, u) + SHADOWS_STOPS * sh * (1. - smooth(-SHADOWS_REACH, 0., u))
}

/// Where Highlights' and Shadows' ramps meet in log light `l`: the frame's key, its mean log light
/// with each value held to the γ grid (so a black or blown pixel moves it by no more than its share
/// of the frame), held to [`TONE_PIVOT`]. A frame whose key is mid grey keeps the placement the
/// ramps had at mid grey; on a low-key frame Highlights reaches its brightest regions, and on a
/// high-key one it leaves the frame's middle to Shadows.
pub fn tone_pivot(l: &GrayFrame) -> f32 {
    if l.data.is_empty() {
        return 0.;
    }
    let sum: f64 = l.data.iter().map(|&v| f64::from(v.clamp(TONE_LO, TONE_HI))).sum();
    ((sum / l.len() as f64) as f32).clamp(TONE_PIVOT.0, TONE_PIVOT.1)
}

/// Highlights and Shadows as LI Tone takes them, −1..1. A mask's tool value plus its adjustment
/// can reach ±2, which would take a ramp past the slope where the curve turns back.
pub fn tone_sliders(s: &DevelopSettings) -> [f32; 2] {
    [s.light.highlights, s.light.shadows].map(|v| (v as f32 / 100.).clamp(-1., 1.))
}

fn plane_from_fn(w: usize, h: usize, f: impl Fn(usize, usize) -> f32 + Sync + Send) -> GrayFrame {
    let mut out = GrayFrame::new(w, h);
    crate::for_rows(&mut out.data, w, |y, row| {
        for (x, v) in row.iter_mut().enumerate() {
            *v = f(x, y);
        }
    });
    out
}

// vkdt reduce.comp's exact 1,4,6,4,1 stencil path. Unlike darktable's padded pyramid,
// clamp-to-edge lets rectangular/tiny levels safely reach 1px, with bounded memory.
fn reduce(p: &GrayFrame) -> GrayFrame {
    const W: [f32; 5] = [1. / 16., 4. / 16., 6. / 16., 4. / 16., 1. / 16.];
    plane_from_fn(p.width.div_ceil(2), p.height.div_ceil(2), |x, y| {
        let mut s = 0.;
        for j in 0..5 {
            for i in 0..5 {
                let xx = (2 * x + i).saturating_sub(2).min(p.width - 1);
                let yy = (2 * y + j).saturating_sub(2).min(p.height - 1);
                s += p.get(xx, yy) * W[i] * W[j];
            }
        }
        s
    })
}
fn expand(p: &GrayFrame, w: usize, h: usize) -> GrayFrame {
    // vkdt assemble.comp's 5-tap polyphase stencil path.
    plane_from_fn(w, h, |x, y| {
        let even = [(-1, 0.125), (0, 0.75), (1, 0.125)];
        let odd = [(0, 0.5), (1, 0.5)];
        let xs: &[(isize, f32)] = if x % 2 == 0 { &even } else { &odd };
        let ys: &[(isize, f32)] = if y % 2 == 0 { &even } else { &odd };
        let mut s = 0.;
        for &(j, wy) in ys {
            for &(i, wx) in xs {
                s += wx
                    * wy
                    * p.get(
                        (x as isize / 2 + i).clamp(0, p.width as isize - 1) as usize,
                        (y as isize / 2 + j).clamp(0, p.height as isize - 1) as usize,
                    );
            }
        }
        s
    })
}
fn pyramid(p: GrayFrame) -> Vec<GrayFrame> {
    let mut v = vec![p];
    while v.last().is_some_and(|p| p.width > 1 || p.height > 1) {
        let p = &v[v.len() - 1];
        v.push(reduce(p));
    }
    v
}
/// Log-EV extension of vkdt llap: interpolated remapped Laplacians, remapped residual.
/// Detail's slope is one near gamma; large-scale beta is the derivative of the slider curve.
pub fn li_tone(l: &GrayFrame, hl: f32, sh: f32) -> GrayFrame {
    if hl == 0. && sh == 0. {
        return GrayFrame::new(l.width, l.height);
    }
    let ng = TONE_GAMMA;
    let step = (TONE_HI - TONE_LO) / (ng - 1) as f32;
    let sigma = step.max(1.0);
    let lower = |v: f32| ((v - TONE_LO) / step).clamp(0., (ng - 1) as f32).floor().min((ng - 2) as f32) as usize;
    let orig = pyramid(l.clone());
    let mut acc: Vec<_> = orig.iter().map(|p| GrayFrame::new(p.width, p.height)).collect();
    // Every level lies within the input's range, so samples bracketing neither end of it get zero
    // weight everywhere: skipping them leaves the sums unchanged.
    let (min, max) = l.data.iter().fold((f32::INFINITY, f32::NEG_INFINITY), |(a, b), &v| (a.min(v), b.max(v)));
    let used = if min <= max { lower(min)..=lower(max) + 1 } else { 0..=ng - 1 };
    let pivot = tone_pivot(l);
    for k in used {
        let g = TONE_LO + k as f32 * step;
        let remap = |x: f32| {
            let d = x - g;
            let keep = (-1.5 * d * d / (sigma * sigma)).exp();
            x + tone_gain(g, hl, sh, pivot) * keep + tone_gain(x, hl, sh, pivot) * (1. - keep)
        };
        let remapped = pyramid(l.map(remap));
        for lev in 0..orig.len() {
            let p = &orig[lev];
            let ex = if lev + 1 < orig.len() { Some(expand(&remapped[lev + 1], p.width, p.height)) } else { None };
            for i in 0..p.len() {
                let t = ((p.data[i] - TONE_LO) / step).clamp(0., (ng - 1) as f32);
                let a = lower(p.data[i]);
                let f = t - a as f32;
                let weight = if k == a {
                    1. - f
                } else if k == a + 1 {
                    f
                } else {
                    0.
                };
                let lap = remapped[lev].data[i] - ex.as_ref().map_or(0., |q| q.data[i]);
                acc[lev].data[i] += weight * lap;
            }
        }
    }
    let mut out = acc.pop().unwrap_or_else(|| l.clone());
    for p in acc.into_iter().rev() {
        let ex = expand(&out, p.width, p.height);
        out = p.zip_map(&ex, |a, b| a + b);
    }
    out.zip_map(l, |a, b| (a - b).clamp(-3., 3.))
}

/// Cross fast guided upsampling of a gain field, guide = full-resolution log EV.
pub fn upsample_gain(proxy_l: &GrayFrame, gain: &GrayFrame, full_l: &GrayFrame) -> GrayFrame {
    let sigma = (proxy_l.width.max(proxy_l.height) as f32 * 0.002).max(1.);
    let mean = |p: &GrayFrame| crate::blur::gaussian(p, sigma);
    let ml = mean(proxy_l);
    let mg = mean(gain);
    let var = mean(&proxy_l.map(|v| v * v));
    let cov = mean(&proxy_l.zip_map(gain, |a, b| a * b));
    let mut a = GrayFrame::new(proxy_l.width, proxy_l.height);
    let mut b = a.clone();
    for i in 0..a.len() {
        a.data[i] = (cov.data[i] - ml.data[i] * mg.data[i]) / ((var.data[i] - ml.data[i] * ml.data[i]).max(0.) + 0.05);
        b.data[i] = mg.data[i] - a.data[i] * ml.data[i];
    }
    let up = |p: &GrayFrame| mean(p).resize(full_l.width, full_l.height, Filter::Bilinear);
    let (a, b) = (up(&a), up(&b));
    GrayFrame::from_fn(full_l.width, full_l.height, |x, y| a.get(x, y) * full_l.get(x, y) + b.get(x, y))
}

/// A fixed-size proxy of the same geometric frame, independent of requested export/preview, and
/// whether it may be kept for a later render (see [`crate::source_stage`]).
pub fn proxy_for(src: &RgbFrame, info: &SourceInfo, plan: &Plan<'_>) -> (RgbFrame, bool) {
    let p = proxy_plan(src, plan);
    let mut img = p.frame.sample(src, p.w, p.h);
    let keep = crate::source_stage(&mut img, info, &p);
    crate::lin_cpu(&mut img, info, &p);
    (img, keep)
}

/// The CPU and GPU proxy resolve precisely the same frame, WB, retouching and NR parameters.
pub fn proxy_plan<'a>(src: &RgbFrame, plan: &Plan<'a>) -> Plan<'a> {
    let (nw, nh) = plan.frame.native_size();
    let scale = ((PROXY_PIXELS as f64 / (nw * nh).max(1.)).sqrt()).min(1.);
    let (w, h) = plan.frame.fit((nw * scale).round().max(1.) as usize, (nh * scale).round().max(1.) as usize);
    // Reuse the resolved frame/settings: applying a profile or Upright again, or
    // restoring a crop suppressed by the render request, would change this proxy.
    let px_per_long = plan.frame.px_per_long(w);
    let mut p = Plan {
        settings: plan.settings.clone(),
        frame: plan.frame.clone(),
        w,
        h,
        px_per_long,
        src_long: plan.src_long,
        geo: 0,
        nr_key: plan.nr_key,
        lin_key: 0,
        eyes: Vec::new(),
    };
    p.eyes = crate::redeye::resolve(src, &p.settings.red_eye, p.settings.orientation, &p.frame, w, h, px_per_long);
    p
}

fn layer_settings(s: &DevelopSettings, m: &lightcraft_develop::Mask) -> DevelopSettings {
    let mut d = m.tools.view((6500., 0.));
    d.light.highlights += m.adjust.highlights;
    d.light.shadows += m.adjust.shadows;
    d.effects.clarity += m.adjust.clarity;
    d.effects.texture += m.adjust.texture;
    d.disabled_sections = s.disabled_sections.clone();
    d
}
pub fn layers_active(s: &DevelopSettings) -> bool {
    s.masks.iter().any(|m| {
        m.visible
            && !m.is_empty_live()
            && (Stages::of(&layer_settings(s, m)).any() || m.tools.wb.is_some() || m.adjust.temp != 0. || m.adjust.tint != 0.)
    })
}
pub fn needs_clip(s: &DevelopSettings) -> bool {
    s.light.highlights < 0. || s.masks.iter().any(|m| m.visible && !m.is_empty_live() && layer_settings(s, m).light.highlights < 0.)
}
pub fn active(s: &DevelopSettings) -> bool {
    Stages::of(s).any() || layers_active(s)
}
/// Remove only tools consumed in this scene stage; the rest retain their established stages.
pub fn remaining(s: &DevelopSettings) -> DevelopSettings {
    let mut d = s.clone();
    clear(&mut d);
    for m in &mut d.masks {
        m.adjust.temp = 0.;
        m.adjust.tint = 0.;
        m.adjust.highlights = 0.;
        m.adjust.shadows = 0.;
        m.adjust.clarity = 0.;
        m.adjust.texture = 0.;
        if let Some(l) = &mut m.tools.light {
            l.highlights = 0.;
            l.shadows = 0.;
            l.whites = 0.;
            l.blacks = 0.;
        }
        if let Some(e) = &mut m.tools.effects {
            e.clarity = 0.;
            e.texture = 0.;
            e.structure = 0.;
        }
        m.tools.light = m.tools.light.filter(|l| l.exposure != 0. || l.contrast != 0.);
        m.tools.effects = m.tools.effects.filter(|e| e.dehaze != 0.);
        m.tools.wb = None;
        m.tools.color = None;
        m.tools.mixer = None;
        m.tools.grading = None;
        m.tools.bw_mix = None;
        m.tools.treatment = None;
        m.tools.skin_tone = None;
    }
    d
}
fn clear(d: &mut DevelopSettings) {
    d.light.highlights = 0.;
    d.light.shadows = 0.;
    d.effects.clarity = 0.;
    d.effects.texture = 0.;
    d.effects.structure = 0.;
    d.color = Default::default();
    d.mixer = Default::default();
    d.grading = Default::default();
    d.bw_mix = Default::default();
    if crate::is_bw(d) {
        d.point_colors.clear();
    }
    d.treatment = lightcraft_develop::Treatment::Color;
    // Built-in monochrome profiles have already expanded their settings and have no LUT.
    if crate::profiles::is_bw_look(&d.profile.id) {
        d.profile.id = "lc.neutral".into();
    }
    d.skin_tone = Default::default();
    d.calibration = Default::default();
}

/// Fraction clipped, transformed with the same geometry. No scene-RGB clipping heuristic.
fn clips(info: &SourceInfo, plan: &Plan<'_>) -> Option<GrayFrame> {
    let c = info.clip_confidence.as_ref().filter(|c| c.is_valid())?;
    let rgb = RgbFrame { width: c.width, height: c.height, data: c.data.iter().map(|v| [*v; 3]).collect() };
    let frame = plan.frame.for_metadata();
    Some(frame.sample(&rgb, plan.w, plan.h).map(|c| c[0].clamp(0., 1.)))
}

/// Apply global and layer tools at their stage, using the shared mask alpha/opacity.
pub fn process(img: &RgbFrame, proxy: &RgbFrame, info: &SourceInfo, plan: &Plan<'_>) -> RgbFrame {
    let s = &*plan.settings;
    let mut out = img.clone();
    let gain = (s.light.exposure as f32).exp2();
    if gain != 1. {
        out.map_in_place(|p| p.map(|v| v * gain));
    }
    let mut proxy = if gain == 1. { std::borrow::Cow::Borrowed(proxy) } else { std::borrow::Cow::Owned(proxy.map(|p| p.map(|v| v * gain))) };
    // Calibration edits the camera's primaries, so every tool here (HSL bands, Skin Tone, B&W
    // mix) sees calibrated colours, as with Lightroom's profile-stage calibration. The shadows
    // tint weighs exposed luminance.
    if let Some((m, tint)) = calibration(s) {
        let calibrate = |c: [f32; 3]| crate::colorops::calibrate(c, m.as_ref(), tint);
        out.map_in_place(calibrate);
        proxy = std::borrow::Cow::Owned(proxy.map(calibrate));
    }
    let masks = if layers_active(s) {
        let log = img.map(crate::local::log_lum);
        crate::masks::evaluate_with_tone(
            &s.masks,
            &plan.frame,
            plan.w,
            plan.h,
            img,
            &log,
            s.light.exposure as f32,
            &crate::masks::selection_tone(s, info),
        )
    } else {
        Vec::new()
    };
    let clip = needs_clip(s).then(|| clips(info, plan)).flatten();
    apply_tone_detail(
        &mut out,
        &proxy,
        s,
        clip.as_ref(),
        plan.px_per_long,
        crate::detail::out_per_orig(plan.px_per_long, plan.src_long, info.sensor_scale),
    );
    apply_colour(&mut out, s, plan.px_per_long);
    for (m, alpha) in s.masks.iter().filter(|m| m.visible && !m.is_empty_live()).zip(&masks) {
        let mut d = m.tools.view(crate::local::effective_wb(info, s));
        d.light.highlights += m.adjust.highlights;
        d.light.shadows += m.adjust.shadows;
        d.effects.texture += m.adjust.texture;
        d.effects.clarity += m.adjust.clarity;
        d.disabled_sections = s.disabled_sections.clone();
        let flags = Stages::of(&d);
        let from = crate::local::effective_wb(info, s);
        let to = m.tools.wb.map_or((from.0 * (m.adjust.temp / 100. * 0.6).exp(), from.1 + m.adjust.tint * 0.4), |w| (w.temp, w.tint));
        let wb = (m.tools.wb.is_some() || m.adjust.temp != 0. || m.adjust.tint != 0.).then(|| crate::local::wb_change(from, to)).flatten();
        if wb.is_some() || flags.tone || flags.clarity || flags.texture || flags.structure {
            let mut q = out.clone();
            if let Some(mat) = wb {
                q.map_in_place(|c| ucs::mul(&mat, c));
            }
            apply_tone_detail(
                &mut q,
                &proxy,
                &d,
                clip.as_ref(),
                plan.px_per_long,
                crate::detail::out_per_orig(plan.px_per_long, plan.src_long, info.sensor_scale),
            );
            for i in 0..out.len() {
                out.data[i] = crate::layers::mix3(out.data[i], q.data[i], alpha.alpha.at(i));
            }
        }
        if flags.equalizer || flags.balance || flags.skin {
            let mut q = out.clone();
            apply_colour(&mut q, &d, plan.px_per_long);
            for i in 0..out.len() {
                out.data[i] = crate::layers::mix3(out.data[i], q.data[i], alpha.alpha.at(i));
            }
        }
    }
    if gain != 1. {
        out.map_in_place(|p| p.map(|v| v / gain));
    }
    out
}

fn apply_tone_detail(img: &mut RgbFrame, proxy: &RgbFrame, s: &DevelopSettings, clip: Option<&GrayFrame>, ppl: f64, band_scale: f32) {
    let stages = Stages::of(s);
    if !stages.tone && !stages.clarity && !stages.texture && !stages.structure {
        return;
    }
    let l = img.map(log_light);
    let pl = proxy.map(log_light);
    let [hl, sh] = tone_sliders(s);
    if hl != 0. || sh != 0. {
        let g = upsample_gain(&pl, &li_tone(&pl, hl, sh), &l);
        let nohl = (hl < 0. && clip.is_some_and(|p| p.data.iter().any(|v| *v > 0.66))).then(|| upsample_gain(&pl, &li_tone(&pl, 0., sh), &l));
        for (i, c) in img.data.iter_mut().enumerate() {
            let mut ev = g.data[i];
            if let (Some(cp), Some(base)) = (clip, nohl.as_ref()) {
                ev = base.data[i] + (ev - base.data[i]) * (1. - smooth(0.66, 1., cp.data[i]));
            }
            *c = c.map(|v| v * ev.exp2());
        }
    }
    if !stages.clarity && !stages.texture && !stages.structure {
        return;
    }
    let cl = s.effects.clarity as f32 / 100.;
    let tx = s.effects.texture as f32 / 100.;
    let st = s.effects.structure as f32 / 100.;
    let mut field = GrayFrame::new(img.width, img.height);
    if cl != 0. {
        // darktable's local Laplacian detail remap, only medium-scale bands. Log mapped into 0..1.
        let lo = -12.;
        let range = 24.;
        let mapped = pl.map(|v| ((v - lo) / range).clamp(0., 1.));
        let levels = llf::num_levels(mapped.width, mapped.height);
        let center = (ppl as f32 * 0.015 * (proxy.width as f32 / img.width as f32)).max(1.).log2();
        let weights = (0..levels).map(|i| (-((i as f32 - center) / 1.5).powi(2)).exp()).collect();
        // The change Clarity +1 makes to the remapping, in one pass (upstream's filter with and
        // without it, differenced).
        let p = llf::Params { remap: llf::Remap::Detail { sigma: 1.5 / range }, num_gamma: CLARITY_GAMMA, level_weights: Some(weights) };
        let detail = llf::local_laplacian_detail(&mapped, &p).map(|v| v * range * CLARITY_GAIN);
        field = upsample_gain(&pl, &detail, &l);
        for (v, &ll) in field.data.iter_mut().zip(&l.data) {
            *v *= cl * (-(ll / 3.5).powi(2)).exp();
        }
    }
    if tx != 0. || st != 0. {
        // Shadow noise bias before log/EIGF; pixel bands use the actual output-to-sensor pixel scale.
        let biased = img.map(|c| norm(c).max(0.) + 0.004);
        let band = |a: f32, b: f32| {
            let blur = |radius: f32| {
                let sigma = (radius * band_scale).max(0.01);
                if sigma < 1. { cross_eigf(&biased, &biased, sigma, 0.15) } else { eigf::filter(&biased, eigf::Params::new(sigma, 0.15)) }
            };
            let p = blur(a);
            let q = blur(b);
            p.zip_map(&q, |a, b| (a.max(1e-7) / b.max(1e-7)).log2().clamp(-0.5, 0.5))
        };
        if tx != 0. {
            for (v, b) in field.data.iter_mut().zip(band(4., 16.).data) {
                *v += tx * b;
            }
        }
        if st != 0. {
            for (v, b) in field.data.iter_mut().zip(band(2., 4.).data) {
                *v += st * b;
            }
        }
    }
    for (i, c) in img.data.iter_mut().enumerate() {
        let ev = field.data[i];
        *c = c.map(|v| v * ev.exp2());
        if cl != 0. && s.effects.clarity_mode != ClarityMode::Neutral {
            let lw = ucs::y_to_l_star(1.);
            let mut h = ucs::rgb_to_hsb(*c, lw);
            let k = match s.effects.clarity_mode {
                ClarityMode::Natural => 1. - 0.15 * cl.abs() * smooth(2., 6., l.data[i]) * h[1].clamp(0., 1.),
                ClarityMode::Punch => 1. + 0.15 * ev.abs(),
                ClarityMode::Neutral => 1.,
            };
            h[1] *= k;
            ucs::gamut_map_hsb(&mut h, lw);
            *c = ucs::hsb_to_rgb(h, lw);
        }
    }
}
fn apply_colour(img: &mut RgbFrame, s: &DevelopSettings, ppl: f64) {
    let stages = Stages::of(s);
    if stages.equalizer {
        crate::colorequal::apply(img, s, ppl);
    }
    if stages.balance {
        let k = crate::balance::Balance::new(s);
        img.map_in_place(|c| k.apply(c));
    }
    if stages.skin {
        skin(img, &s.skin_tone, ppl);
    }
}

/// The Skin Tone selection window, including neutral/lip protection (UCS22 JCh, radians).
pub fn skin_weight(c: [f32; 3], s: &SkinTone) -> f32 {
    let Some(reference) = s.reference else { return 0.0 };
    let refc = [reference[0] as f32, reference[1] as f32, (reference[2] as f32).to_radians()];
    let wrap = |v: f32| (v + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU) - std::f32::consts::PI;
    let dh = wrap(c[2] - refc[2]).abs();
    let wh = (s.hue_range as f32).to_radians().max(1e-3);
    let wc = 0.04 + s.chroma_range as f32 / 100. * 0.4;
    let wl = 0.05 + s.lightness_range as f32 / 100. * 0.5;
    let mut w = (1. - smooth(wh * 0.5, wh, dh))
        * (1. - smooth(wc * 0.5, wc, (c[1] - refc[1]).abs()))
        * (1. - smooth(wl * 0.5, wl, (c[0] - refc[0]).abs()))
        * smooth(0.005, 0.03, c[1]);
    if s.protect_lips {
        w *= 1. - smooth(0.12, 0.3, -wrap(c[2] - refc[2]));
    }
    w
}

/// Skin uniformity edits only low-frequency chroma; original pore/texture residual survives.
pub fn skin(img: &mut RgbFrame, s: &SkinTone, ppl: f64) {
    let Some(reference) = s.reference else {
        return;
    };
    if s.uniformity == 0. && s.lightness == 0. {
        return;
    }
    let lw = ucs::y_to_l_star(1.);
    let refc = [reference[0] as f32, reference[1] as f32, (reference[2] as f32).to_radians()];
    let jch: Vec<_> = img.data.iter().map(|c| ucs::xyy_to_jch(ucs::xyz_to_xyy(ucs::mul(&ucs::mats().rgb_to_xyz, *c)), lw)).collect();
    let planes: [GrayFrame; 3] = std::array::from_fn(|k| GrayFrame {
        width: img.width,
        height: img.height,
        data: jch
            .iter()
            .map(|c| {
                if k == 0 {
                    c[0]
                } else if k == 1 {
                    c[1] * c[2].cos()
                } else {
                    c[1] * c[2].sin()
                }
            })
            .collect(),
    });
    let guide = img.map(|c| norm(c).max(1e-6));
    let low: [GrayFrame; 3] = std::array::from_fn(|k| cross_eigf(&guide, &planes[k], (ppl as f32 * 0.0075).max(1.), 0.05));
    for i in 0..img.len() {
        let c = jch[i];
        let w = skin_weight(c, s);
        if w <= 0. {
            continue;
        }
        let u = w * s.uniformity as f32 / 100.;
        let v = w * s.lightness as f32 / 100. * 0.25;
        let a = planes[1].data[i] + u * (refc[1] * refc[2].cos() - low[1].data[i]);
        let b = planes[2].data[i] + u * (refc[1] * refc[2].sin() - low[2].data[i]);
        let new = [(c[0] + v * (refc[0] - low[0].data[i])).max(0.), (a * a + b * b).sqrt(), b.atan2(a)];
        let mut h = ucs::jch_to_hsb(new);
        ucs::gamut_map_hsb(&mut h, lw);
        img.data[i] = ucs::hsb_to_rgb(h, lw);
    }
}
/// EIGF covariance blend extended to signed colour planes (no floor on the guided output).
pub fn cross_eigf(guide: &GrayFrame, p: &GrayFrame, sigma: f32, eps: f32) -> GrayFrame {
    let mean = |p: &GrayFrame| GrayFrame { width: p.width, height: p.height, data: eigf::mean(&p.data, p.width, p.height, 1, sigma) };
    let mg = mean(guide);
    let mp = mean(p);
    let gg = mean(&guide.map(|v| v * v));
    let gp = mean(&guide.zip_map(p, |a, b| a * b));
    GrayFrame::from_fn(p.width, p.height, |x, y| {
        let g = guide.get(x, y);
        let m = mg.get(x, y);
        let ng = (m * g).max(1e-6);
        let a = (gp.get(x, y) - m * mp.get(x, y)) / ((gg.get(x, y) - m * m).max(0.) + eps * ng);
        a * g + mp.get(x, y) - a * m
    })
}

pub fn key(plan: &Plan<'_>, info: &SourceInfo) -> u64 {
    let s = &*plan.settings;
    let mut light = s.light;
    if !layers_active(s) {
        // Contrast, Whites and Blacks reach this stage only through its masks' selection tone.
        (light.contrast, light.whites, light.blacks) = (0., 0., 0.);
    }
    crate::hash_of((
        plan.lin_key,
        format!(
            "{:?}",
            (
                light,
                &s.color,
                &s.mixer,
                &s.grading,
                &s.skin_tone,
                &s.bw_mix,
                &s.calibration,
                crate::is_bw(s),
                (s.effects.clarity, s.effects.texture, s.effects.structure, s.effects.clarity_mode),
                (s.look, &s.look_options),
                &s.disabled_sections,
                &s.masks,
            )
        ),
        info.raw_clip_level.map(f32::to_bits),
        info.raw,
        format!("{:?}", (info.camera_tone, info.look_curve, info.profile_curve)),
        info.clip_confidence.as_ref().map(|c| Arc::as_ptr(c) as usize),
    ))
}
pub type Cached = Option<(u64, Arc<RgbFrame>)>;
