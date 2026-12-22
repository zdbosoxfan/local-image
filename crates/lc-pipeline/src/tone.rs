//! The global tone map: scene luminance → display-linear luminance.
//!
//! Built in the log domain around middle grey (0.18): contrast scales log-exposure about grey,
//! whites move the shoulder (white point), blacks move the toe. The shoulder is an extended
//! Reinhard curve so highlights roll off smoothly instead of clipping.
//!
//! Rendered (display-referred) sources such as JPEGs use [`ToneMap::display`] instead: identity at
//! neutral settings (an unedited JPEG renders exactly as the file), with contrast/whites/blacks as
//! S-curve adjustments in a gamma-2.2 perceptual domain and a short shoulder above 0.95.

pub const GREY: f32 = 0.18;
/// The tone LUT spans `LUT_MIN_EV..LUT_MAX_EV` around grey in `LUT_N` steps.
pub const LUT_MIN_EV: f32 = -14.0;
pub const LUT_MAX_EV: f32 = 10.0;
pub const LUT_N: usize = 4096;
/// Nodes of a camera chroma curve, evenly spaced over display luminance 0..=1.
pub const CHROMA_N: usize = 8;
const NO_CHROMA: [f32; CHROMA_N] = [1.0; CHROMA_N];

/// A file-local camera look, fitted independently of the scene-linear colour transform.
/// Knots are scene/display-linear luminance pairs. Keeping this in the finish stage preserves
/// RAW exposure and highlight headroom; it is never baked into the decoded sensor pixels.
/// `chroma` scales colourfulness by display luminance after the curve (a camera's per-channel
/// curve saturates shadows and bleaches highlights toward white, which a luminance curve can't).
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize)]
pub struct CameraTone {
    knots: [[f32; 2]; 32],
    chroma: [f32; CHROMA_N],
    #[serde(skip_serializing_if = "Option::is_none")]
    preset: Option<usize>,
}

impl<'de> serde::Deserialize<'de> for CameraTone {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(serde::Deserialize)]
        struct Wire {
            knots: [[f32; 2]; 32],
            chroma: [f32; CHROMA_N],
            #[serde(default)]
            preset: Option<usize>,
        }
        let w = Wire::deserialize(d)?;
        let mut tone = Self::new(w.knots).ok_or_else(|| serde::de::Error::custom("invalid camera tone curve"))?;
        if let Some(index) = w.preset {
            if crate::basecurves::points(index).is_none() {
                return Err(serde::de::Error::custom("invalid camera preset"));
            }
            tone.preset = Some(index);
        }
        tone.with_chroma(w.chroma).ok_or_else(|| serde::de::Error::custom("invalid camera chroma curve"))
    }
}

impl CameraTone {
    pub fn new(knots: [[f32; 2]; 32]) -> Option<Self> {
        let mut previous = [0.0, 0.0];
        for p in knots {
            if !p.iter().all(|v| v.is_finite()) || p[0] <= previous[0] || p[1] < previous[1] || p[1] >= 1.0 {
                return None;
            }
            previous = p;
        }
        Some(Self { knots, chroma: NO_CHROMA, preset: None })
    }

    /// Exact upstream spline, retaining all original preset knots rather than resampling them.
    pub fn from_preset(index: usize) -> Option<Self> {
        crate::basecurves::points(index)?;
        let knots = std::array::from_fn(|i| {
            let x = (i + 1) as f32 / 32.0;
            [x, x * 0.99]
        });
        Some(Self { knots, chroma: NO_CHROMA, preset: Some(index) })
    }

    /// The curve with chroma scales at display luminance 0, 1/7 … 1 (each finite, 0..=4).
    pub fn with_chroma(self, chroma: [f32; CHROMA_N]) -> Option<Self> {
        chroma.iter().all(|k| k.is_finite() && (0.0..=4.0).contains(k)).then_some(Self { chroma, ..self })
    }

    pub fn chroma(&self) -> &[f32; CHROMA_N] {
        &self.chroma
    }

    pub fn apply(&self, y: f32) -> f32 {
        if !y.is_finite() || y <= 0.0 {
            return 0.0;
        }
        if let Some(index) = self.preset {
            return crate::basecurves::eval(index, y);
        }
        let mut previous = [0.0, 0.0];
        for p in self.knots {
            if y <= p[0] {
                let t = (y - previous[0]) / (p[0] - previous[0]);
                return previous[1] + t * (p[1] - previous[1]);
            }
            previous = p;
        }
        let a = self.knots[30];
        let b = self.knots[31];
        // Extend beyond observed (unclipped) highlights with a continuous, bounded shoulder.
        let slope = ((b[1] - a[1]) / (b[0] - a[0])).clamp(0.1, 16.0);
        1.0 - (1.0 - b[1]) * (-(y - b[0]) * slope / (1.0 - b[1]).max(0.01)).exp()
    }
}

#[derive(Clone, Debug)]
pub struct ToneMap {
    working_identity: bool,
    lut: Vec<f32>,
    chroma: [f32; CHROMA_N],
    chroma_need: [f32; 2],
    method: crate::tone2::ToneMethod,
}

impl ToneMap {
    /// Mask selection on a developed stack input needs no further tone map or clipping.
    pub fn working_identity() -> Self {
        let mut t = Self::display(0.0, 0.0, 0.0);
        t.working_identity = true;
        t
    }
    pub fn is_working_identity(&self) -> bool {
        self.working_identity
    }

    pub fn camera(curve: &CameraTone, contrast: f64, whites: f64, blacks: f64) -> ToneMap {
        Self::scene(&crate::tone2::BaseCurve::Camera(*curve), lightcraft_develop::ToneBase::Standard, 0.75, contrast, whites, blacks)
    }

    pub fn new(contrast: f64, whites: f64, blacks: f64) -> ToneMap {
        Self::scene(&crate::tone2::BaseCurve::Adobe, lightcraft_develop::ToneBase::Standard, 0.75, contrast, whites, blacks)
    }

    pub fn display(contrast: f64, whites: f64, blacks: f64) -> ToneMap {
        Self::rendered(0.75, contrast, whites, blacks)
    }

    pub(crate) fn from_tables(lut: Vec<f32>, chroma: [f32; CHROMA_N], method: crate::tone2::ToneMethod) -> ToneMap {
        ToneMap { working_identity: false, lut, chroma, chroma_need: chroma_need(&chroma), method }
    }

    pub fn method(&self) -> crate::tone2::ToneMethod {
        self.method
    }

    /// The table (`LUT_N` entries, see [`ToneMap::apply`]).
    pub fn lut(&self) -> &[f32] {
        &self.lut
    }

    /// The chroma curve (`CHROMA_N` entries, see [`ToneMap::chroma_scale`]).
    pub fn chroma_lut(&self) -> &[f32] {
        &self.chroma
    }

    /// The steepest rise and fall the chroma curve asks of `o * chroma_scale(o)`: a colour that
    /// allows both keeps the curve's scale (see [`ToneMap::chroma_scale_on`]).
    pub fn chroma_need(&self) -> [f32; 2] {
        self.chroma_need
    }

    /// Chroma scale at display luminance `o` (exactly 1 everywhere unless a camera look sets it).
    #[inline]
    pub fn chroma_scale(&self, o: f32) -> f32 {
        if !o.is_finite() {
            return 1.0;
        }
        let f = o.clamp(0.0, 1.0) * (CHROMA_N - 1) as f32;
        let i = (f as usize).min(CHROMA_N - 2);
        let t = f - i as f32;
        let (a, b) = (self.chroma.get(i).copied().unwrap_or(1.0), self.chroma.get(i + 1).copied().unwrap_or(1.0));
        if a == b { a } else { a + (b - a) * t }
    }

    /// [`ToneMap::chroma_scale`] for the display-linear Rec. 2020 colour `d` of luminance `o`, held
    /// back where the curve would darken a channel as the colour brightens: a recovering scale the
    /// weakest channel, a steep drop the strongest.
    ///
    /// With `r = d / o - 1` a channel becomes `o + r * q(o)`, `q(o) = o * k(o)`. The bound is taken
    /// against linear sRGB whatever the output: with `s` as `r` in sRGB, R = 1/max(-s) and
    /// F = 1/max(s). While the colour is inside sRGB's lower faces (k <= R) q may rise no faster than
    /// R, and outside them k may not rise. While it is under sRGB's top (q/(1-o) <= F) q may fall no
    /// faster than F, and over it q/(1-o) may not fall. The result is the greatest q at or below the
    /// curve's that keeps both (`chroma_envelope`).
    ///
    /// For a fixed `r` no channel then falls as `o` rises, also after [`crate::finish::gamut_map`]
    /// into a gamut that contains sRGB. Under a Hue Preservation below 100 `r` itself changes with
    /// brightness, and a strong channel can still fall slightly. Keep in step with `finish.wgsl`.
    #[inline]
    pub fn chroma_scale_on(&self, d: [f32; 3], o: f32) -> f32 {
        let k = self.chroma_scale(o);
        if o <= 0.0 {
            return k;
        }
        let s = li_color::convert::mat3_mul(crate::gamut::srgb_from_working(), d.map(|v| v / o - 1.0));
        let rise = 1.0 / (-s[0].min(s[1]).min(s[2])).max(1e-9);
        let fall = 1.0 / s[0].max(s[1]).max(s[2]).max(1e-9);
        if rise >= self.chroma_need[0] && fall >= self.chroma_need[1] {
            return k;
        }
        let x = o * (CHROMA_N - 1) as f32;
        chroma_envelope(&self.chroma, x * k, x, rise, fall) / x
    }

    /// Scene luminance → display-linear luminance.
    #[inline]
    pub fn apply(&self, y: f32) -> f32 {
        if y.is_nan() || y <= 0.0 {
            return 0.0;
        }
        let ev = (y / GREY).log2();
        let f = ((ev - LUT_MIN_EV) / (LUT_MAX_EV - LUT_MIN_EV)).clamp(0.0, 1.0) * (LUT_N - 1) as f32;
        let i = (f as usize).min(LUT_N - 2);
        let t = f - i as f32;
        let v = self.lut[i] + (self.lut[i + 1] - self.lut[i]) * t;
        // (a neutral rendered-source table runs past 1 so that white is not cut off by the
        // interpolation; the output never exceeds 1)
        if ev < LUT_MIN_EV { v * (y / (GREY * 2f32.powf(LUT_MIN_EV))) } else { v.min(1.0) }
    }
}

/// [`ToneMap::chroma_need`]. The slope of `x * k(x)` is linear between nodes, so its extremes are at
/// them. A constant scale reorders no channels and needs nothing.
fn chroma_need(chroma: &[f32; CHROMA_N]) -> [f32; 2] {
    if chroma.iter().all(|k| *k == chroma[0]) {
        return [0.0; 2];
    }
    let (mut rise, mut fall) = (0.0f32, 0.0f32);
    for (i, k) in chroma.windows(2).enumerate() {
        let delta = k[1] - k[0];
        let (left, right) = (k[0] + i as f32 * delta, k[1] + (i + 1) as f32 * delta);
        rise = rise.max(left).max(right);
        fall = fall.max(-left).max(-right);
    }
    [rise, fall]
}

/// The greatest q at `x`, at most `fit`, under [`ToneMap::chroma_scale_on`]'s rule, luminance and q
/// both in chroma nodes (white is the last node, W). Every t left of x bounds q by
/// max(q(t) + rise*(x-t), x*k(t)), every t right of it by max(q(t) + fall*(t-x), (W-x)*q(t)/(W-t)).
/// With k >= 0 the least of these over an interval is at a node, except where q' = rise on a rising
/// interval left of x: the two arms of a max slope the same way where they cross, q/(W-t) has no
/// minimum inside an interval, and q' cannot be -fall where k rises.
fn chroma_envelope(chroma: &[f32; CHROMA_N], fit: f32, x: f32, rise: f32, fall: f32) -> f32 {
    let white = (CHROMA_N - 1) as f32;
    let mut q = fit;
    let mut prev = 0.0;
    for (j, &k) in chroma.iter().enumerate() {
        let t = j as f32;
        if x > t {
            q = q.min((t * k + (x - t) * rise).max(x * k));
        } else if t < white {
            // (at white the second arm is unbounded)
            q = q.min((t * k + (t - x) * fall).max((white - x) * (t * k) / (white - t)));
        }
        let delta = k - prev;
        if j > 0 && delta > 0.0 && x > t - 1.0 {
            // At t-u, q' = k + (t - 2u)*delta.
            let u = (k + t * delta - rise) / (2.0 * delta);
            if u > 0.0 && u < 1.0 && x >= t - u {
                // (k < rise there, so the first arm is the larger one)
                q = q.min((t - u) * (k - u * delta) + (x - (t - u)) * rise);
            }
        }
        prev = k;
    }
    q
}

#[cfg(test)]
mod tests {
    use super::*;

    fn knots() -> [[f32; 2]; 32] {
        std::array::from_fn(|i| {
            let x = 0.004 * 1.18f32.powi(i as i32);
            [x, 1.0 - (-2.0 * x).exp()]
        })
    }

    #[test]
    fn chroma_curve_is_identity_unless_set_and_survives_serde() {
        let plain = CameraTone::new(knots()).unwrap();
        let map = ToneMap::camera(&plain, 0.0, 0.0, 0.0);
        assert!([0.0, 0.3, 0.77, 1.0, 2.0].iter().all(|o| map.chroma_scale(*o) == 1.0));
        assert!([0.0, 0.5, 1.0].iter().all(|o| ToneMap::new(0.0, 0.0, 0.0).chroma_scale(*o) == 1.0));
        // the chroma curve is part of the format: a curve without one is refused (and a smart
        // preview holding it renders without the stored camera tone)
        let old = serde_json::json!({ "knots": knots() });
        assert!(serde_json::from_value::<CameraTone>(old).is_err());
        assert_eq!(serde_json::from_value::<CameraTone>(serde_json::to_value(plain).unwrap()).unwrap(), plain);
        let tone = plain.with_chroma([1.4, 1.3, 1.1, 1.0, 0.7, 0.4, 0.25, 0.2]).unwrap();
        let back: CameraTone = serde_json::from_value(serde_json::to_value(tone).unwrap()).unwrap();
        assert_eq!(back, tone);
        let map = ToneMap::camera(&tone, 0.0, 0.0, 0.0);
        assert!((map.chroma_scale(0.0) - 1.4).abs() < 1e-6 && (map.chroma_scale(1.0) - 0.2).abs() < 1e-6);
        assert!((map.chroma_scale(0.5 / 7.0) - 1.35).abs() < 1e-5, "interpolates between nodes");
        assert_eq!(map.chroma_scale(f32::NAN), 1.0);
        // hostile values are rejected, also when deserialized
        assert!(plain.with_chroma([f32::NAN; CHROMA_N]).is_none());
        assert!(plain.with_chroma([-1.0; CHROMA_N]).is_none());
        let bad = serde_json::json!({ "knots": knots(), "chroma": [9.0, 1, 1, 1, 1, 1, 1, 1] });
        assert!(serde_json::from_value::<CameraTone>(bad).is_err());
    }

    /// The search visits a few t per interval; its result is the greatest q under the rule over
    /// every t, never above the fit, and the fit for a constant scale.
    #[test]
    fn chroma_envelope_matches_a_dense_search_over_every_t() {
        let white = (CHROMA_N - 1) as f32;
        let scale = |k: &[f32; CHROMA_N], t: f32| {
            let i = (t as usize).min(CHROMA_N - 2);
            let f = t - i as f32;
            (1.0 - f) * k[i] + f * k[i + 1]
        };
        let fits = [
            [1.15, 1.1, 1.05, 1.0, 0.9, 0.55, 0.45, 0.8],
            [1.0, 1.0, 1.0, 1.0, 1.0, 0.9, 0.2, 0.1],
            [0.6, 0.6, 0.6, 0.6, 0.7, 1.0, 0.1, 1.3],
            [0.2, 2.0, 0.3, 1.8, 0.2, 1.5, 0.1, 0.0],
            [0.7; CHROMA_N],
        ];
        for k in fits {
            let grid: Vec<(f32, f32)> = (0..=14_000).map(|i| i as f32 / 2000.0).map(|t| (t, scale(&k, t))).collect();
            for (rise, fall) in [(0.6, 0.4), (1.1, 1.0), (2.5, 0.2)] {
                for j in 1..40 {
                    let x = white * j as f32 / 40.0;
                    let fit = x * scale(&k, x);
                    let dense = grid.iter().fold(fit, |q, &(t, kt)| {
                        if t <= x {
                            q.min((t * kt + (x - t) * rise).max(x * kt))
                        } else if t < white {
                            q.min((t * kt + (t - x) * fall).max((white - x) * (t * kt) / (white - t)))
                        } else {
                            q
                        }
                    });
                    let q = chroma_envelope(&k, fit, x, rise, fall);
                    assert!(q <= fit && q <= dense + 1e-4 && q >= dense - 5e-3, "{k:?} {rise} {fall} at {x}: {q} vs {dense}");
                    if k == [0.7; CHROMA_N] {
                        assert!(q >= fit - 1e-5 * fit, "constant scale at {x}: {q} vs {fit}");
                    }
                }
            }
        }
    }

    #[test]
    fn camera_curve_preserves_black_and_extends_headroom() {
        let knots = std::array::from_fn(|i| {
            let x = 0.005 * 1.15f32.powi(i as i32);
            [x, 1.0 - (-3.0 * x).exp()]
        });
        let curve = CameraTone::new(knots).unwrap();
        let base = ToneMap::camera(&curve, 0.0, 0.0, 0.0);
        assert_eq!(base.apply(0.0), 0.0);
        assert!(base.apply(0.1) < base.apply(0.2));
        let mut previous = 0.0;
        for i in 0..2000 {
            let y = 1e-6 * 1.01f32.powi(i);
            let v = base.apply(y);
            assert!((0.0..=1.0).contains(&v));
            assert!(v >= previous - 1e-6);
            previous = v;
        }
        assert!((base.apply(0.1) - curve.apply(0.1)).abs() < 0.001);
        assert!(ToneMap::camera(&curve, 50.0, 0.0, 0.0).apply(0.3) > base.apply(0.3));
        let mut invalid = knots;
        invalid[1][0] = invalid[0][0];
        assert!(CameraTone::new(invalid).is_none());
        assert!(serde_json::from_value::<CameraTone>(serde_json::json!({"knots": invalid})).is_err());
    }

    #[test]
    fn nan_luminance_renders_black() {
        for t in [ToneMap::new(0.0, 0.0, 0.0), ToneMap::display(0.0, 0.0, 0.0)] {
            assert_eq!(t.apply(f32::NAN), 0.0);
        }
    }

    #[test]
    fn monotone_and_bounded() {
        for (c, w, b) in [(0.0, 0.0, 0.0), (100.0, 100.0, -100.0), (-100.0, -100.0, 100.0), (50.0, -30.0, -40.0)] {
            let t = ToneMap::new(c, w, b);
            let mut prev = -1.0;
            for i in 0..2000 {
                let y = 1e-5 * 1.012f32.powi(i);
                let o = t.apply(y);
                assert!((0.0..=1.0).contains(&o));
                assert!(o >= prev - 1e-6, "{c} {w} {b} at {y}: {o} < {prev}");
                prev = o;
            }
        }
    }

    #[test]
    fn display_identity_and_monotone() {
        let t = ToneMap::display(0.0, 0.0, 0.0);
        for i in 1..=95 {
            let y = i as f32 / 100.0;
            assert!((t.apply(y) - y).abs() < 2e-3, "{y} -> {}", t.apply(y));
        }
        for (c, w, b) in [(100.0, 100.0, -100.0), (-100.0, -100.0, 100.0), (60.0, -40.0, 30.0)] {
            let t = ToneMap::display(c, w, b);
            let mut prev = -1.0;
            for i in 0..1000 {
                let o = t.apply(i as f32 / 500.0);
                assert!(o >= prev - 1e-5, "{c} {w} {b}");
                prev = o;
            }
        }
        let c = ToneMap::display(60.0, 0.0, 0.0);
        assert!(c.apply(0.05) < 0.05 && c.apply(0.7) > 0.7);
    }

    #[test]
    fn grey_stays_near_grey_and_highlights_roll_off() {
        let t = ToneMap::new(0.0, 0.0, 0.0);
        let g = t.apply(0.18);
        assert!((0.27..0.31).contains(&g), "{g}");
        assert!(t.apply(1.0) < 0.97 && t.apply(1.0) > 0.6);
        assert!(t.apply(8.0) > 0.97);
    }

    #[test]
    fn sliders_move_the_right_way() {
        let base = ToneMap::new(0.0, 0.0, 0.0);
        let contrast = ToneMap::new(60.0, 0.0, 0.0);
        assert!(contrast.apply(0.05) < base.apply(0.05));
        assert!(contrast.apply(0.8) > base.apply(0.8));
        assert!(ToneMap::new(0.0, 60.0, 0.0).apply(0.8) > base.apply(0.8));
        assert!(ToneMap::new(0.0, 0.0, -60.0).apply(0.01) < base.apply(0.01));
        assert!(ToneMap::new(0.0, 0.0, 60.0).apply(0.01) > base.apply(0.01));
    }
}
