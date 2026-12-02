//! AgX as a display transform, the AgX look: Blender's wide-gamut formation with its "Punchy"
//! look. The working colour's negative channels are offset away at held luminance, its primaries
//! inset toward white by a matrix, each channel log-encoded and put through a sigmoid to a
//! 2.4-encoded value, decoded, its HSV hue partly put back to what it was before the curve, and
//! the primaries outset again: display-linear Rec. 2020 in the unit cube, which the rest of the
//! finish takes as it takes any look's output.
//!
//! Ported from Greycard's `crates/greycard-render/src/agx.rs` (GPL-3.0-or-later, see
//! `docs/PORTS.md`), itself ported from darktable's AgX module, `src/iop/agx.c`,
//! GPL-3.0-or-later, written by Kofa in 2025, copyright (C) 2025-2026 darktable developers:
//! the compression of a colour outside the base gamut (`_compress_into_gamut`), the log encoding
//! about mid grey (`_apply_log_encoding`), the sigmoid with a toe and a shoulder of their own
//! powers about a pivot, each scaled so the curve passes through the range's ends (`_sigmoid`,
//! `_scale`, `_calculate_tone_mapping_params`), the decode by the curve's gamma, and the mix of the
//! input's HSV hue back into the output's (`_lerp_hue`). The defaults are Blender's: the inset,
//! rotation and outset of Eary Chow's formation (on Troy Sobotka's AgX), a slope of 2.4 with toe
//! and shoulder powers of 1.5 about mid grey at an encoded 0.18^(1/2.4), a gamma of 2.4, and 40 %
//! of the per-channel hue shift kept. The sigmoid is Jed Smith's. The matrices are taken as
//! numbers, the inset as Blender's config writes it and the outset as its generator builds it.
//!
//! The look is Blender's "AgX - Punchy": a shadows tone grade and a power of 1.0912 in the
//! 25-stop "AgX Log" encoding. The shadows grade is OpenColorIO's `GradingToneTransform`, whose
//! per-channel shadows curve (`FauxCubicFwdEval` and `ComputeHSFwd` in
//! `src/OpenColorIO/ops/gradingtone`) is ported as [`Shadows`], forward only. That code is under
//! the BSD-3-Clause licence, whose notice follows and covers [`Shadows`] here and `agx_shadows`
//! in `lightcraft-gpu`'s `finish.wgsl` (also in `licenses/greycard-OpenColorIO-BSD-3-Clause.txt`):
//!
//! > Copyright Contributors to the OpenColorIO Project.
//! >
//! > Redistribution and use in source and binary forms, with or without modification, are
//! > permitted provided that the following conditions are met:
//! >
//! > 1. Redistributions of source code must retain the above copyright notice, this list of
//! >    conditions and the following disclaimer.
//! > 2. Redistributions in binary form must reproduce the above copyright notice, this list of
//! >    conditions and the following disclaimer in the documentation and/or other materials
//! >    provided with the distribution.
//! > 3. Neither the name of the copyright holder nor the names of its contributors may be used to
//! >    endorse or promote products derived from this software without specific prior written
//! >    permission.
//! >
//! > THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS" AND ANY EXPRESS
//! > OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE IMPLIED WARRANTIES OF
//! > MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE
//! > COPYRIGHT HOLDER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL,
//! > EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF
//! > SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION)
//! > HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR
//! > TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS
//! > SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
//!
//! Departures from Blender, both found at construction ([`Agx::fitted`]): a gain before the
//! chain puts scene mid grey where the Sigmoid look puts it, so switching looks changes the
//! rendering and not the exposure; and the curve's top is not Blender's 6.5 stops over mid grey
//! but where a neutral at the sensor's clip after a typical baseline exposure ([`WHITE`]) just
//! reaches display white (Blender's value renders that clip as a flat grey, 226 of 255). The
//! formation is clipped to the Rec. 2020 cube, which the output stage's gamut roll then fits to
//! narrower outputs. Contrast, Whites and Blacks reshape the scene's exposure before the chain
//! (`tone2`).

use std::sync::LazyLock;

use li_color::convert::mat3_mul;

type M3 = [[f32; 3]; 3];

/// Mid grey in the scene, where the log encodings are anchored.
const MID_GREY: f64 = 0.18;
/// darktable's `_epsilon`: the guard on the scale's divisions.
const EPSILON: f64 = 1e-6;

/// The scene value of a neutral that renders display white: the sensor's clip (1.0) after a
/// baseline exposure of +0.8 EV (2^0.8), about 3.27 stops over mid grey.
pub const WHITE: f32 = 1.741_101_1;

/// The largest channel, scene-linear before the gain, from which [`Agx::apply`] returns white
/// without working it out: 2^64. Every colour with a channel past 2^6 is white already (the inset
/// mixes at least a twentieth of the largest channel into every channel, and the curve is past
/// white for all three), and the look's power stretches the log, so a channel near 2^108 would
/// overflow `f32` inside the look.
pub const WHITE_PAST: f32 = 18_446_744_073_709_551_616.0;

/// Rec. 2020's luminance weights the lower rail reads: darktable's `_compress_into_gamut`
/// constants, the set Blender's formation LUTs were made with.
pub const LUMA_2020: [f32; 3] = [0.265_818_04, 0.598_469_86, 0.135_712_1];

/// Jed Smith's sigmoid about a pivot: a toe and a shoulder, each `scale * t / (1 + t^power)^(1 /
/// power)` of the slope's run from the pivot, scaled so the curve reaches (0, 0) and (1, 1)
/// exactly, with no linear section between them. It keeps rising past (1, 1), so a channel over
/// the range's top keeps pulling on the others through the outset.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Curve {
    pub pivot_x: f32,
    pub pivot_y: f32,
    pub slope: f32,
    pub toe_power: f32,
    pub shoulder_power: f32,
    pub toe_scale: f32,
    pub shoulder_scale: f32,
}

impl Curve {
    /// darktable's `_calculate_tone_mapping_params` with no linear section, black at 0 and white
    /// at 1.
    fn new(pivot_x: f32, pivot_y: f32, slope: f32, toe_power: f32, shoulder_power: f32) -> Self {
        let (px, py, m) = (f64::from(pivot_x), f64::from(pivot_y), f64::from(slope));
        // the toe is the shoulder's calculation flipped left for right and up for down
        let toe_scale = -scale(1.0 - px, 1.0 - py, m, f64::from(toe_power));
        let shoulder_scale = scale(px, py, m, f64::from(shoulder_power));
        let curve = Self { pivot_x, pivot_y, slope, toe_power, shoulder_power, toe_scale: toe_scale as f32, shoulder_scale: shoulder_scale as f32 };
        // darktable falls back to a power curve where the slope is too shallow to reach the ends;
        // no construction here needs it
        debug_assert!(py / px <= m && (1.0 - py) / (1.0 - px) <= m, "a sigmoid too shallow for its chords");
        curve
    }

    #[inline]
    pub fn at(&self, x: f32) -> f32 {
        let (scale, power) = if x < self.pivot_x { (self.toe_scale, self.toe_power) } else { (self.shoulder_scale, self.shoulder_power) };
        // never negative: the toe's scale is negative and its x under the pivot
        let t = (self.slope * (x - self.pivot_x) / scale).max(0.0);
        // `t^1.5` as `t * sqrt(t)`, as the shader has it
        let tp = if power == 1.5 { t * t.sqrt() } else { t.powf(power) };
        (scale * t / (1.0 + tp).powf(1.0 / power) + self.pivot_y).max(0.0)
    }
}

/// darktable's `_scale` toward the limit (1, 1): the scale that takes the sigmoid from the
/// transition at `(tx, ty)` with `slope` exactly to the limit.
fn scale(tx: f64, ty: f64, slope: f64, power: f64) -> f64 {
    let projected = slope * (1.0 - tx).max(EPSILON);
    let actual = (1.0 - ty).max(EPSILON);
    let base = (actual.powf(-power) - projected.powf(-power)).max(EPSILON);
    base.powf(-1.0 / power).min(1e9)
}

/// OpenColorIO's shadows tone grade on one channel, forward: a faux cubic from `(x0, x0)` with
/// slope `m0` to `(x2, x2)` with slope one, the line of slope `m0` under `x0` and the identity
/// over `x2`; `x1` the midpoint and `y1` the curve there.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Shadows {
    pub x0: f32,
    pub x1: f32,
    pub x2: f32,
    pub y1: f32,
    pub m0: f32,
}

impl Shadows {
    fn new(pivot: f32, start: f32, value: f32) -> Self {
        let (x0, x2, m0, m2) = (pivot, start, value.max(0.01), 1.0f32);
        let x1 = x0 + (x2 - x0) * 0.5;
        let (y0, y2) = (x0, x2);
        let y1 = (0.5 / (x2 - x0)) * ((2.0 * y0 + m0 * (x1 - x0)) * (x2 - x1) + (2.0 * y2 - m2 * (x2 - x1)) * (x1 - x0));
        Self { x0, x1, x2, y1, m0 }
    }

    #[inline]
    pub fn at(&self, t: f32) -> f32 {
        let Self { x0, x1, x2, y1, m0 } = *self;
        if t < x0 {
            return x0 + (t - x0) * m0;
        }
        if t > x2 {
            return t;
        }
        if t < x1 {
            let tl = (t - x0) / (x1 - x0);
            x0 * (1.0 - tl * tl) + y1 * tl * tl + m0 * (1.0 - tl) * tl * (x1 - x0)
        } else {
            let tr = (t - x1) / (x2 - x1);
            y1 * (1.0 - tr) * (1.0 - tr) + x2 * (2.0 - tr) * tr + (tr - 1.0) * tr * (x2 - x1)
        }
    }
}

/// The lower guard rail, darktable's `_compress_into_gamut` (Eary Chow's method): a colour with a
/// channel under zero is offset until its lowest channel is zero, then scaled so its luminance,
/// corrected for the negative part by the opponent colour, is what it was. A colour with no
/// channel under zero comes back exactly. `weights` are its space's luminance weights.
#[inline]
pub fn compensate_low_side(c: [f32; 3], weights: [f32; 3]) -> [f32; 3] {
    let lo = c[0].min(c[1]).min(c[2]);
    if lo >= 0.0 {
        return c;
    }
    let dot = |v: [f32; 3]| weights[0] * v[0] + weights[1] * v[1] + weights[2] * v[2];
    let compensated = |v: [f32; 3]| {
        let hi = v[0].max(v[1]).max(v[2]);
        let opponent = v.map(|x| hi - x);
        opponent[0].max(opponent[1]).max(opponent[2]) - dot(opponent) + dot(v)
    };
    let offset = c.map(|v| v - lo);
    let (y, y_new) = (compensated(c), compensated(offset));
    let ratio = if y_new > y && y_new > EPSILON as f32 { y / y_new } else { 1.0 };
    offset.map(|v| v * ratio)
}

/// HSV's hue in turns (0 to 1), saturation and value. darktable's operation order, which
/// `finish.wgsl` mirrors and the oracle bounds were measured with; `li_color`'s turn-valued pair
/// orders the sector arithmetic differently.
#[inline]
fn hsv(c: [f32; 3]) -> (f32, f32, f32) {
    let hi = c[0].max(c[1]).max(c[2]);
    let d = hi - c[0].min(c[1]).min(c[2]);
    if d <= 0.0 {
        return (0.0, 0.0, hi);
    }
    let h = if hi == c[0] {
        (c[1] - c[2]) / d
    } else if hi == c[1] {
        2.0 + (c[2] - c[0]) / d
    } else {
        4.0 + (c[0] - c[1]) / d
    } / 6.0;
    let s = if hi == 0.0 { 0.0 } else { d / hi };
    (h.rem_euclid(1.0), s, hi)
}

#[inline]
fn hsv_to_rgb(h: f32, s: f32, v: f32) -> [f32; 3] {
    let h6 = h * 6.0;
    let f = h6 - h6.floor();
    let (p, q, t) = (v * (1.0 - s), v * (1.0 - s * f), v * (1.0 - s * (1.0 - f)));
    match (h6.floor() as i32).rem_euclid(6) {
        0 => [v, t, p],
        1 => [q, v, p],
        2 => [p, v, t],
        3 => [p, q, v],
        4 => [t, p, v],
        _ => [v, p, q],
    }
}

/// `h1` moved toward `h2` by `t`, the short way round the circle.
#[inline]
fn lerp_hue(h1: f32, h2: f32, t: f32) -> f32 {
    let d = h2 - h1;
    let d = if d > 0.5 {
        d - 1.0
    } else if d < -0.5 {
        d + 1.0
    } else {
        d
    };
    (h1 + t * d).rem_euclid(1.0)
}

/// Blender's inset of the Rec. 2020 primaries toward white, rotated, rows, from its config.
const BLENDER_INSET: M3 =
    [[0.856_627_15, 0.095_121_24, 0.048_251_606], [0.137_319, 0.761_242, 0.101_439_04], [0.111_898_21, 0.076_799_42, 0.811_302_37]];
/// Blender's outset after the curve, rows, from its generator's construction.
const BLENDER_OUTSET: M3 =
    [[1.127_100_6, -0.110_606_64, -0.016_493_931], [-0.141_329_75, 1.157_823_7, -0.016_493_931], [-0.141_329_75, -0.110_606_64, 1.251_936_4]];

/// The transform: its matrices, its log ranges, its curve and its look. `lightcraft-gpu` builds
/// its shader constants from [`punchy`]'s fields.
#[derive(Debug, Clone, PartialEq)]
pub struct Agx {
    pub inset: M3,
    pub inset_inverse: M3,
    pub outset: M3,
    /// `log2` of the scene value at the bottom of the curve's range (ten stops under mid grey),
    /// and the range's width in stops.
    pub log_min: f32,
    pub log_range: f32,
    /// The look's log: Blender's "AgX Log", 25 stops from 12.47 under mid grey.
    pub look_log_min: f32,
    pub look_log_range: f32,
    pub curve: Curve,
    /// The curve's output is decoded by this power.
    pub gamma: f32,
    /// How much of the per-channel hue shift is kept; the input's HSV hue is put back by the rest.
    pub hue_kept: f32,
    /// The look: the shadows grade on each channel, then on all three as the master, then the
    /// power, all in the look's log.
    pub look_shadows: Shadows,
    pub look_master: Shadows,
    pub look_power: f32,
    /// A gain on the scene before the chain that holds mid grey (see [`Agx::fitted`]).
    pub gain: f32,
}

impl Agx {
    /// The largest white relative exposure at which a neutral at `white` (scene light) still
    /// renders white, with the gain that puts mid grey at `grey` found inside each step: the two
    /// depend on each other, as the pivot moves with the range and the gain with the pivot.
    fn fitted(white: f32, grey: f32) -> Self {
        // the bracket's bottom is where the shoulder's chord `(1 - 0.489) (w + 10) / w` is still
        // under the slope of 2.4, so the sigmoid reaches its ends
        let (mut lo, mut hi) = (2.8f64, 6.5f64);
        for _ in 0..40 {
            let mid = 0.5 * (lo + hi);
            if Self::with_white(mid, Some(grey)).apply([white; 3])[1] >= 1.0 - 1e-6 {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        Self::with_white(0.5 * (lo + hi), Some(grey))
    }

    /// The transform with the curve's range topping out `white_ev` stops over mid grey, and the
    /// gain that puts mid grey at `grey` (found by bisection) or none.
    fn with_white(white_ev: f64, grey: Option<f32>) -> Self {
        let black_ev = -10.0f64;
        let mut agx = Self {
            inset: BLENDER_INSET,
            inset_inverse: li_color::Mat3(BLENDER_INSET.map(|r| r.map(f64::from))).inverse().unwrap_or(li_color::Mat3::IDENTITY).to_f32(),
            outset: BLENDER_OUTSET,
            log_min: (MID_GREY.log2() + black_ev) as f32,
            log_range: (white_ev - black_ev) as f32,
            look_log_min: -12.473_93,
            look_log_range: 12.526_069 + 12.473_93,
            curve: Curve::new((-black_ev / (white_ev - black_ev)) as f32, MID_GREY.powf(1.0 / 2.4) as f32, 2.4, 1.5, 1.5),
            gamma: 2.4,
            hue_kept: 0.4,
            look_shadows: Shadows::new(0.1, 0.4, 0.2),
            look_master: Shadows::new(0.1, 0.4, 0.35),
            look_power: 1.0912,
            gain: 1.0,
        };
        if let Some(want) = grey {
            // AgX rises through mid grey, so the stops bracket the gain and halve
            let (mut lo, mut hi) = (-1.0f32, 3.0f32);
            for _ in 0..40 {
                let mid = 0.5 * (lo + hi);
                if agx.apply([MID_GREY as f32 * mid.exp2(); 3])[1] < want {
                    lo = mid;
                } else {
                    hi = mid;
                }
            }
            agx.gain = (0.5 * (lo + hi)).exp2();
        }
        agx
    }

    /// The look in the inset space's 25-stop log: the shadows grade per channel, then as the
    /// master, then the power, which is OCIO's CDL and clamps the log at zero before it. Returns
    /// the graded colour's `log2` per channel and the colour itself, linear, in the inset space.
    #[inline]
    fn look_inset(&self, c: [f32; 3]) -> ([f32; 3], [f32; 3]) {
        let c = compensate_low_side(c, LUMA_2020);
        let log2 = mat3_mul(&self.inset, c).map(|v| {
            let x = (v.max(1e-30).log2() - self.look_log_min) / self.look_log_range;
            let x = self.look_master.at(self.look_shadows.at(x));
            x.max(0.0).powf(self.look_power) * self.look_log_range + self.look_log_min
        });
        (log2, log2.map(f32::exp2))
    }

    /// The formation on a linear Rec. 2020 colour, without the look: display-linear Rec. 2020 in
    /// the unit cube, as Blender's Rec. 2020 formation LUT holds it.
    #[inline]
    pub fn form(&self, c: [f32; 3]) -> [f32; 3] {
        let inset = mat3_mul(&self.inset, compensate_low_side(c, LUMA_2020));
        // the log of zero, which the toe takes to zero, held off so the GPU and the CPU agree
        self.form_inset(inset, inset.map(|v| v.max(1e-30).log2()))
    }

    /// The formation from the inset space: the inset colour, linear, and its `log2` per channel.
    #[inline]
    fn form_inset(&self, inset: [f32; 3], log2: [f32; 3]) -> [f32; 3] {
        let (hue_before, _, _) = hsv(inset);
        let lin = log2.map(|l| self.curve.at(((l - self.log_min) / self.log_range).max(0.0)).powf(self.gamma));
        let (hue_after, s, v) = hsv(lin);
        mat3_mul(&self.outset, hsv_to_rgb(lerp_hue(hue_before, hue_after, self.hue_kept), s, v)).map(|v| v.clamp(0.0, 1.0))
    }

    /// The whole transform on a linear working-space colour: the gain, the look, the formation.
    /// Where the graded colour taken back out of the inset space has no channel under zero, the
    /// formation's rail and inset would give the inset colour back as it is, so it goes straight
    /// on with its log. Anything not finite, or past [`WHITE_PAST`], is white.
    #[inline]
    pub fn apply(&self, c: [f32; 3]) -> [f32; 3] {
        if c.iter().any(|v| !v.is_finite() || *v >= WHITE_PAST) {
            return [1.0; 3];
        }
        let (log2, inset) = self.look_inset(c.map(|v| v * self.gain));
        let back = mat3_mul(&self.inset_inverse, inset);
        if back.iter().all(|v| *v >= 0.0) { self.form_inset(inset, log2) } else { self.form(back) }
    }
}

/// The AgX look's transform: mid grey where the Sigmoid look puts it, [`WHITE`] at display white.
pub fn punchy() -> &'static Agx {
    static PUNCHY: LazyLock<Agx> = LazyLock::new(|| Agx::fitted(WHITE, sigmoid_grey()));
    &PUNCHY
}

/// Where the Sigmoid look puts scene mid grey, display-linear.
fn sigmoid_grey() -> f32 {
    use crate::tone2::{BaseCurve, Sigmoid};
    BaseCurve::Sigmoid(Sigmoid::default_curve()).eval(MID_GREY as f32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use li_color::transfer::linear_to_srgb;
    use std::collections::BTreeMap;

    const FIXTURE: &str = include_str!("../tests/fixtures/agx-oracle.txt");
    const MID: f32 = 0.18;

    /// Blender's own transform, white at 6.5 stops and no gain, which the fixture holds.
    fn blender() -> Agx {
        Agx::with_white(6.5, None)
    }

    fn colour(name: &str) -> [f32; 3] {
        match name {
            "neutral" => [1.0, 1.0, 1.0],
            "red" => [1.0, 0.0, 0.0],
            "green" => [0.0, 1.0, 0.0],
            "blue" => [0.0, 0.0, 1.0],
            "cyan" => [0.0, 1.0, 1.0],
            "magenta" => [1.0, 0.0, 1.0],
            "yellow" => [1.0, 1.0, 0.0],
            "skin" => [0.6, 0.4, 0.3],
            "sky" => [0.3, 0.5, 0.9],
            "foliage" => [0.2, 0.5, 0.1],
            ring => hsv_to_rgb(ring.trim_start_matches("ring").parse::<f32>().unwrap() / 12.0, 0.9, 1.0),
        }
    }

    fn sweep(name: &str) -> &'static str {
        match name {
            "neutral" => "neutral",
            "red" | "green" | "blue" | "cyan" | "magenta" | "yellow" => "primaries and secondaries",
            "skin" | "sky" | "foliage" => "skin, sky, foliage",
            _ => "ring outside sRGB",
        }
    }

    /// At 200 grid nodes of Blender's Rec. 2020 formation LUT inside Rec. 2020 and within the
    /// curve's range, the formation (no look, no gain) 2.4-encoded is the LUT's value to a float's
    /// rounding: at a node the LUT is the generator's own arithmetic, not an interpolation.
    #[test]
    fn the_formation_is_blenders_at_the_luts_nodes() {
        let agx = blender();
        let mut n = 0;
        let mut worst = 0.0f32;
        for line in FIXTURE.lines().filter(|l| l.starts_with("node ")) {
            let v: Vec<f32> = line.split_whitespace().skip(1).map(|s| s.parse().unwrap()).collect();
            let got = agx.form([v[0], v[1], v[2]]).map(|x| x.powf(1.0 / agx.gamma));
            worst = (0..3).fold(worst, |w, k| w.max((got[k] - v[3 + k]).abs()));
            n += 1;
        }
        assert_eq!(n, 200);
        assert!(worst < 2e-6, "{worst}");
    }

    /// The worst 8-bit difference from OpenColorIO's render over the fixture's sweep, per view and
    /// sweep: each view names its column (0 sRGB base, 1 sRGB Punchy, 2 Rec. 2020 Punchy) and
    /// renders a scene colour to 8-bit levels.
    fn against_the_oracle(views: &[(&'static str, usize, &dyn Fn([f32; 3]) -> [f32; 3])]) -> BTreeMap<(&'static str, &'static str), f32> {
        let mut by_sweep = BTreeMap::new();
        for line in FIXTURE.lines().filter(|l| l.starts_with("view ")) {
            let f: Vec<&str> = line.split_whitespace().collect();
            let stops: f32 = f[2].parse().unwrap();
            let v: Vec<f32> = f[3..].iter().map(|s| s.parse().unwrap()).collect();
            let input = colour(f[1]).map(|c| c * MID * stops.exp2());
            for (view, column, render) in views {
                let ours = render(input);
                let d = (0..3).map(|k| (ours[k] - 255.0 * v[3 * column + k]).abs()).fold(0.0, f32::max);
                let worst: &mut f32 = by_sweep.entry((*view, sweep(f[1]))).or_default();
                *worst = worst.max(d);
            }
        }
        by_sweep
    }

    /// Blender's formation (the fixture's) through the output stage a raw render takes: the
    /// finish's output gamut roll (`gamut::Op`, ADR 0006) into each display's cube, then the
    /// encode. Between its nodes OCIO interpolates a 57-cubed LUT, which lifts a channel at zero by
    /// whole levels where the formation has a corner. On sRGB a colour outside sRGB is also brought
    /// in by a different method from Blender's display rail, so those sweeps' bounds are the two
    /// methods' measured difference (2026-12-01: 48 levels on the primaries, 45 on the ring), not
    /// only the LUT's.
    #[test]
    fn the_rendered_output_is_opencolorios() {
        let agx = blender();
        let srgb = crate::gamut::Op::of(crate::OutputSpace::Srgb);
        let rec2020 = crate::gamut::Op::of(crate::OutputSpace::Rec2020);
        let worst = against_the_oracle(&[
            ("sRGB Punchy", 1, &|c| srgb.apply(agx.apply(c)).map(|x| 255.0 * linear_to_srgb(x))),
            ("Rec.2020 Punchy", 2, &|c| rec2020.apply(agx.apply(c)).map(|x| 255.0 * x.powf(1.0 / 2.4))),
        ]);
        assert_eq!(worst.len(), 8);
        for ((view, sweep), worst) in worst {
            let bound = match (view, sweep) {
                (_, "neutral") => 1.0,
                ("Rec.2020 Punchy", "skin, sky, foliage") => 4.0,
                ("Rec.2020 Punchy", "ring outside sRGB") => 15.0,
                ("Rec.2020 Punchy", _) => 60.0,
                (_, "skin, sky, foliage") => 13.0,
                (_, "ring outside sRGB") => 46.0,
                _ => 49.0,
            };
            assert!(worst < bound, "{view}, {sweep}: {worst} levels");
        }
    }

    /// The formation alone against OpenColorIO's sRGB renders, with and without the look, with
    /// Greycard's output rail standing in for Blender's display: the sRGB display's own lower
    /// rail, in sRGB with Rec. 2020's luminance weights folded through the matrix. Local Image
    /// does not run this rail (see [`the_rendered_output_is_opencolorios`]); the test holds the
    /// formation's port to Greycard's, with the bounds Greycard measured for its LUT error.
    #[test]
    fn the_formation_through_greycards_rail_is_opencolorios() {
        let agx = blender();
        let to_srgb = crate::OutputSpace::Srgb.from_working();
        let from_srgb = li_color::Mat3(to_srgb.map(|r| r.map(f64::from))).inverse().unwrap().to_f32();
        let srgb_weights: [f32; 3] = std::array::from_fn(|k| (0..3).map(|j| LUMA_2020[j] * from_srgb[j][k]).sum());
        let srgb = |d: [f32; 3]| compensate_low_side(mat3_mul(&to_srgb, d), srgb_weights).map(|x| 255.0 * linear_to_srgb(x.clamp(0.0, 1.0)));
        let worst = against_the_oracle(&[("sRGB base", 0, &|c| srgb(agx.form(c))), ("sRGB Punchy", 1, &|c| srgb(agx.apply(c)))]);
        assert_eq!(worst.len(), 8);
        for ((view, sweep), worst) in worst {
            let bound = match sweep {
                "neutral" => 1.0,
                "skin, sky, foliage" => 13.0,
                "ring outside sRGB" => 15.0,
                _ => 60.0,
            };
            assert!(worst < bound, "{view}, {sweep}: {worst} levels");
        }
    }

    /// The fitted transform: a neutral ramp stays neutral and rises, mid grey lands where the
    /// Sigmoid look puts it, display white is reached at [`WHITE`] and not before, and black,
    /// non-finite and enormous colours are black, white and white.
    #[test]
    fn the_look_holds_grey_and_reaches_white_at_the_clip() {
        let agx = punchy();
        let grey = agx.apply([MID; 3]);
        let want = sigmoid_grey();
        assert!(grey.iter().all(|g| (g / want).log2().abs() < 1e-3), "{grey:?} against {want}");
        let mut last = -1.0f32;
        for k in 0..=720 {
            let out = agx.apply([MID * (-10.0 + k as f32 * 0.025).exp2(); 3]);
            assert!(out[0].max(out[1]).max(out[2]) - out[0].min(out[1]).min(out[2]) < 1e-5, "{out:?}");
            assert!(out[1] >= last - 1e-7, "{out:?} after {last}");
            last = out[1];
        }
        assert!(agx.apply([WHITE; 3]).iter().all(|v| *v >= 1.0 - 1e-5));
        assert!(agx.apply([WHITE * 0.3f32.exp2().recip(); 3])[1] < 0.995);
        assert!(agx.apply([0.0; 3]).iter().all(|v| v.abs() < 1e-6));
        assert_eq!(agx.apply([f32::NAN, 0.1, 0.1]), [1.0; 3]);
        assert_eq!(agx.apply([f32::INFINITY; 3]), [1.0; 3]);
        for c in [[1.0, 0.0, 0.0], [0.0, 0.0, 1.0], [1.0, 0.3, 0.7], [-0.1, 0.5, 1.0]] {
            for s in [64.0, 1e6, WHITE_PAST, 1e33, f32::MAX] {
                assert_eq!(agx.apply(c.map(|v| v * s)), [1.0; 3], "{c:?} at {s:e}");
            }
        }
    }

    /// The lower rail leaves a colour inside Rec. 2020 exactly alone and takes one outside to the
    /// gamut's face with its compensated luminance held.
    #[test]
    fn the_rail_touches_only_what_is_outside() {
        for c in [[0.2f32, 0.5, 0.7], [0.0, 0.0, 1.0], [0.01, 0.0, 0.0]] {
            assert_eq!(compensate_low_side(c, LUMA_2020), c);
        }
        let c = [-0.05f32, 0.1, 0.6];
        let out = compensate_low_side(c, LUMA_2020);
        assert_eq!(out[0], 0.0);
        assert!(out[1] > 0.0 && out[2] > 0.0);
        let dot = |v: [f32; 3]| (0..3).map(|k| LUMA_2020[k] * v[k]).sum::<f32>();
        assert!(dot(out) >= dot(c) - 1e-6);
    }
}
