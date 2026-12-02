//! Colour calibration: chromatic adaptation of a picture already white balanced for one white, as
//! if its scene were lit by another illuminant, with a choice of adaptation space (CAT16, Bradford
//! — linear or the original non-linear one — or plain XYZ scaling), and a gamut compression that
//! pulls colours the adaptation pushed outside the spectral locus back towards white. The balance
//! is made in camera space (see [`crate::local::wb_matrix_for`]). The adaptation un-adapts from
//! the balanced white with the same transform it adapts from the illuminant with, so at the
//! balanced white it is the identity whatever the space.
//!
//! Ported from darktable's `src/iop/channelmixerrgb.c` (`_gamut_mapping`, the adaptation part of
//! `_loop_switch`) and `src/common/chromatic_adaptation.h` (CAT16 / Bradford LMS matrices,
//! `bradford_adapt_*`, `CAT16_adapt_*`, `XYZ_adapt_*`; GPL-3.0-or-later, Aurélien Pierre and
//! the darktable developers), see `docs/PORTS.md`. Differences: the target white is D65 (this
//! pipeline's Rec.2020 working space; darktable adapts to D50), adaptation is always complete,
//! and the channel mixer part of the module is not ported. Standard illuminant chromaticities
//! are the CIE's (1931 2° observer).

use li_color::{Mat3, REC2020, Xy};

/// Space the adaptation scales the white in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Cat {
    /// CIECAM16's CAT16 (darktable's default).
    #[default]
    Cat16,
    /// Linear Bradford (ICC v4).
    LinearBradford,
    /// The original Bradford with its non-linear blue response.
    FullBradford,
    /// von Kries scaling in XYZ.
    Xyz,
}

use li_color::cms_math::{BRADFORD, CAT16, valid_adaptation_white};

impl Cat {
    fn lms(self) -> Mat3 {
        match self {
            Cat::Cat16 => Mat3(CAT16),
            Cat::LinearBradford | Cat::FullBradford => Mat3(BRADFORD),
            Cat::Xyz => Mat3::IDENTITY,
        }
    }
}

/// CIE standard illuminants (1931 2° chromaticities).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Standard {
    A,
    D50,
    D55,
    D65,
    D75,
    /// Cool white fluorescent.
    F2,
    /// Broadband daylight fluorescent.
    F7,
    /// Narrow tri-band fluorescent.
    F11,
    E,
}

impl Standard {
    pub fn xy(self) -> Xy {
        match self {
            Standard::A => Xy::new(0.44757, 0.40745),
            Standard::D50 => Xy::new(0.34567, 0.35850),
            Standard::D55 => Xy::new(0.33242, 0.34743),
            Standard::D65 => Xy::new(0.31271, 0.32902),
            Standard::D75 => Xy::new(0.29902, 0.31485),
            Standard::F2 => Xy::new(0.37208, 0.37529),
            Standard::F7 => Xy::new(0.31292, 0.32933),
            Standard::F11 => Xy::new(0.38052, 0.37713),
            Standard::E => Xy::new(1.0 / 3.0, 1.0 / 3.0),
        }
    }
}

/// A colour calibration for one render.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ColorCal {
    /// Linear Rec.2020 → linear Rec.2020: the whole adaptation when it is linear; for the full
    /// Bradford only RGB → XYZ.
    pub matrix: [[f32; 3]; 3],
    /// Full Bradford: the source white in Bradford LMS, its blue exponent, the D65 white in LMS.
    full: Option<([f32; 3], f32, [f32; 3])>,
    /// Full Bradford: the balanced white in Bradford LMS and the inverse of its blue exponent,
    /// undone before `full` adapts.
    undo: Option<([f32; 3], f32)>,
    to_xyz: [[f32; 3]; 3],
    from_xyz: [[f32; 3]; 3],
    lms: [[f32; 3]; 3],
    lms_inv: [[f32; 3]; 3],
    /// Gamut compression exponent (darktable's `1 / gamut`; 0 = off) and negative clipping.
    pub compression: f32,
    pub clip: bool,
}

#[inline]
fn mul(m: &[[f32; 3]; 3], v: [f32; 3]) -> [f32; 3] {
    std::array::from_fn(|r| m[r][0] * v[0] + m[r][1] * v[1] + m[r][2] * v[2])
}

/// D65 in CIE 1976 u′v′ (the gamut compression's white).
const WHITE_UV: [f32; 2] = [0.197_83, 0.468_32];

impl ColorCal {
    /// Resolved scalar and matrix metadata for the device transcription of `apply`.
    pub fn gpu_words(&self) -> Vec<u32> {
        let mut p = vec![self.clip as u32, self.compression.to_bits(), self.full.is_some() as u32];
        for m in [self.matrix, self.to_xyz, self.from_xyz, self.lms, self.lms_inv] {
            p.extend(m.into_iter().flatten().map(f32::to_bits));
        }
        let (src, exponent, dst) = self.full.unwrap_or(([1.0; 3], 1.0, [1.0; 3]));
        p.extend(src.map(f32::to_bits));
        p.push(exponent.to_bits());
        p.extend(dst.map(f32::to_bits));
        let (base, inverse) = self.undo.unwrap_or(([1.0; 3], 1.0));
        p.push(self.undo.is_some() as u32);
        p.extend(base.map(f32::to_bits));
        p.push(inverse.to_bits());
        p
    }
    /// Adapt a picture white balanced for `from` (which it shows as D65) as if its scene were lit
    /// by `illuminant`, with `cat`; `gamut` 0..12 (darktable's slider: 0 = off, 1 = default),
    /// `clip` negative RGB. `None` when either white or `gamut` would make the adaptation
    /// non-finite.
    pub fn try_new(cat: Cat, illuminant: Xy, from: Xy, gamut: f64, clip: bool) -> Option<ColorCal> {
        let valid = |xy: Xy| valid_adaptation_white([xy.x, xy.y], &cat.lms().0);
        if !valid(illuminant) || !valid(from) || !gamut.is_finite() {
            return None;
        }
        let to_xyz = REC2020.to_xyz();
        let from_xyz = REC2020.from_xyz();
        let lms = cat.lms();
        let lms_inv = lms.inverse().unwrap_or(Mat3::IDENTITY);
        let norm = |xy: Xy| {
            let v = xy.to_xyz();
            [v[0] / v[1], 1.0, v[2] / v[1]]
        };
        let src = lms.apply(norm(illuminant));
        let base = lms.apply(norm(from));
        let dst = lms.apply(norm(REC2020.white));
        // un-adapt from `from` to D65 (base / dst), then adapt from the illuminant (dst / src)
        let matrix = match cat {
            Cat::FullBradford => to_xyz,
            _ => from_xyz.mul(&lms_inv).mul(&Mat3::diag(base[0] / src[0], base[1] / src[1], base[2] / src[2])).mul(&lms).mul(&to_xyz),
        };
        let exponent = |white: [f64; 3]| (white[2] / dst[2]).powf(0.0834);
        let full = (cat == Cat::FullBradford).then(|| (src.map(|v| v as f32), exponent(src) as f32, dst.map(|v| v as f32)));
        let undo = (cat == Cat::FullBradford).then(|| (base.map(|v| v as f32), (1.0 / exponent(base)) as f32));
        Some(ColorCal {
            matrix: matrix.to_f32(),
            full,
            undo,
            to_xyz: to_xyz.to_f32(),
            from_xyz: from_xyz.to_f32(),
            lms: lms.to_f32(),
            lms_inv: lms_inv.to_f32(),
            compression: if gamut > 0.0 { (1.0 / gamut) as f32 } else { 0.0 },
            clip,
        })
    }

    /// Whether the whole calibration is one matrix (it can then be folded into white balance).
    pub fn is_linear(&self) -> bool {
        self.full.is_none() && self.compression == 0.0 && !self.clip
    }

    /// The gain that brings `white` (where white balance puts the source's neutral) back to
    /// luminance 1 after the adaptation.
    pub fn white_gain(&self, white: [f32; 3]) -> f32 {
        let plain = ColorCal { compression: 0.0, clip: false, ..*self };
        1.0 / li_color::luminance_2020(plain.apply(white)).max(1e-6)
    }

    /// Calibrate one scene-linear Rec.2020 pixel.
    pub fn apply(&self, c: [f32; 3]) -> [f32; 3] {
        let c = if self.clip { c.map(|v| v.max(0.0)) } else { c };
        let mut xyz = match self.full {
            None => mul(&self.to_xyz, mul(&self.matrix, c)),
            Some((src, p, dst)) => {
                let xyz = mul(&self.matrix, c);
                let y = xyz[1];
                if y.abs() < 1e-9 {
                    xyz
                } else {
                    let mut lms = mul(&self.lms, xyz.map(|v| v / y));
                    if let Some((base, inverse)) = self.undo {
                        let mut u = [lms[0] / dst[0], lms[1] / dst[1], lms[2] / dst[2]];
                        if u[2] > 0.0 {
                            u[2] = u[2].powf(inverse);
                        }
                        lms = [base[0] * u[0], base[1] * u[1], base[2] * u[2]];
                    }
                    let mut t = [lms[0] / src[0], lms[1] / src[1], lms[2] / src[2]];
                    if t[2] > 0.0 {
                        t[2] = t[2].powf(p);
                    }
                    let out = [dst[0] * t[0], dst[1] * t[1], dst[2] * t[2]];
                    mul(&self.lms_inv, out).map(|v| v * y)
                }
            }
        };
        if self.compression > 0.0 {
            xyz = gamut_map(xyz, self.compression, self.clip);
        }
        let rgb = mul(&self.from_xyz, xyz);
        if self.clip { rgb.map(|v| v.max(0.0)) } else { rgb }
    }
}

/// darktable's `_gamut_mapping` around D65: in u′v′Y, chroma moves towards white by
/// `Y·|Δuv|²` raised to `compression`, never past white; xy kept inside the triangle.
fn gamut_map(xyz: [f32; 3], compression: f32, clip: bool) -> [f32; 3] {
    let sum = xyz[0] + xyz[1] + xyz[2];
    let y = xyz[1];
    let (x0, y0) = if sum > 0.0 { (xyz[0] / sum, xyz[1] / sum) } else { (0.31271, 0.32902) };
    let d = -2.0 * x0 + 12.0 * y0 + 3.0;
    let (mut u, mut v) = (4.0 * x0 / d, 9.0 * y0 / d);
    let delta = [WHITE_UV[0] - u, WHITE_UV[1] - v];
    let big = y * (delta[0] * delta[0] + delta[1] * delta[1]);
    let corr = if big > 0.0 { big.powf(compression) } else { 0.0 };
    let toward = |val: f32, dl: f32, w: f32| {
        let t = corr * dl + val;
        if val > w { t.max(w) } else { t.min(w) }
    };
    u = toward(u, delta[0], WHITE_UV[0]);
    v = toward(v, delta[1], WHITE_UV[1]);
    // back to xy
    let dd = 6.0 * u - 16.0 * v + 12.0;
    let (mut x, mut yy) = (9.0 * u / dd, 4.0 * v / dd);
    if clip {
        x = x.max(0.0);
        yy = yy.max(0.0);
    }
    yy = yy.max(1.525_878_9e-5);
    let s = x + yy;
    if s >= 1.0 {
        x /= s;
        yy /= s;
    }
    [x * y / yy, y, (1.0 - x - yy) * y / yy]
}

/// The colour calibration `s` asks for on a source with `info`, or `None` when it is off. It adapts
/// from the White Balance section's white, which the picture is balanced for before it.
pub fn of(info: &crate::SourceInfo, s: &lightcraft_develop::DevelopSettings) -> Option<ColorCal> {
    use lightcraft_develop::{Adaptation, Illuminant};
    let c = &s.color_cal;
    if !c.enabled || !s.section_enabled("colorCal") {
        return None;
    }
    let balanced = {
        let (t, tint) = crate::local::effective_wb(info, s);
        li_color::cct::temp_tint_to_xy(t, tint)
    };
    let xy = match c.illuminant {
        Illuminant::WhiteBalance => balanced,
        Illuminant::A => Standard::A.xy(),
        Illuminant::D50 => Standard::D50.xy(),
        Illuminant::D55 => Standard::D55.xy(),
        Illuminant::D65 => Standard::D65.xy(),
        Illuminant::D75 => Standard::D75.xy(),
        Illuminant::F2 => Standard::F2.xy(),
        Illuminant::F7 => Standard::F7.xy(),
        Illuminant::F11 => Standard::F11.xy(),
        Illuminant::Custom => Xy::new(c.x, c.y),
    };
    let cat = match c.adaptation {
        Adaptation::Cat16 => Cat::Cat16,
        Adaptation::Bradford => Cat::LinearBradford,
        Adaptation::FullBradford => Cat::FullBradford,
        Adaptation::Xyz => Cat::Xyz,
    };
    ColorCal::try_new(cat, xy, balanced, c.gamut.clamp(0.0, 12.0), c.clip)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn calibration(cat: Cat, illuminant: Xy, gamut: f64, clip: bool) -> ColorCal {
        ColorCal::try_new(cat, illuminant, REC2020.white, gamut, clip).expect("a valid standard illuminant")
    }

    fn rgb_of(xy: Xy) -> [f32; 3] {
        let v = xy.to_xyz();
        let v = [v[0] / v[1], 1.0, v[2] / v[1]];
        REC2020.from_xyz().apply(v).map(|c| c as f32)
    }

    #[test]
    fn the_illuminant_becomes_white() {
        for cat in [Cat::Cat16, Cat::LinearBradford, Cat::FullBradford, Cat::Xyz] {
            for il in [Standard::A, Standard::F11, Standard::D50] {
                let cc = calibration(cat, il.xy(), 0.0, false);
                let w = cc.apply(rgb_of(il.xy()));
                for c in w {
                    assert!((c - 1.0).abs() < 2e-3, "{cat:?} {il:?}: {w:?}");
                }
            }
        }
    }

    #[test]
    fn d65_is_the_identity_and_methods_differ_off_white() {
        let cc = calibration(Cat::Cat16, REC2020.white, 0.0, false);
        assert!(cc.is_linear());
        let p = [0.2, 0.5, 0.1];
        let q = cc.apply(p);
        assert!(p.iter().zip(q).all(|(a, b)| (a - b).abs() < 1e-5), "{q:?}");
        let a = calibration(Cat::Cat16, Standard::A.xy(), 0.0, false).apply([0.6, 0.2, 0.1]);
        let b = calibration(Cat::Xyz, Standard::A.xy(), 0.0, false).apply([0.6, 0.2, 0.1]);
        assert!(a.iter().zip(b).any(|(x, y)| (x - y).abs() > 1e-3));
        // the linear methods are one matrix
        let m = calibration(Cat::LinearBradford, Standard::A.xy(), 0.0, false);
        let lin = mul(&m.matrix, [0.6, 0.2, 0.1]);
        assert!(lin.iter().zip(m.apply([0.6, 0.2, 0.1])).all(|(x, y)| (x - y).abs() < 1e-5));
        assert!(!calibration(Cat::FullBradford, Standard::A.xy(), 0.0, false).is_linear());
    }

    #[test]
    fn gamut_compression_tames_saturated_colours_only() {
        let off = calibration(Cat::Cat16, REC2020.white, 0.0, false);
        let on = calibration(Cat::Cat16, REC2020.white, 1.0, true);
        // a neutral is unchanged
        let g = on.apply([0.3, 0.3, 0.3]);
        assert!(g.iter().all(|v| (v - 0.3).abs() < 1e-4), "{g:?}");
        // a colour outside the gamut (negative green) is pulled in
        let sat = [1.2, -0.05, 0.02];
        let (a, b) = (off.apply(sat), on.apply(sat));
        assert!(a[1] < 0.0 && b.iter().all(|v| *v >= 0.0), "{a:?} {b:?}");
        // a saturated colour moves towards white, its luminance kept
        let y = |c: [f32; 3]| li_color::luminance_2020(c);
        let chroma = |c: [f32; 3]| (c[0].max(c[1]).max(c[2]) - c[0].min(c[1]).min(c[2])) / c[0].max(c[1]).max(c[2]);
        let soft = calibration(Cat::Cat16, REC2020.white, 1.0, false);
        let red = [0.9, 0.05, 0.05];
        let r = soft.apply(red);
        assert!(chroma(r) < chroma(red) && chroma(r) > 0.3, "{r:?}");
        assert!((y(r) - y(red)).abs() < 1e-4, "{} {}", y(r), y(red));
    }
}

#[cfg(test)]
mod refvec_tests {
    use super::*;
    #[test]
    fn upstream_adaptation_vectors() {
        // Exercise the ported adaptation in LMS/XYZ coordinates; working-space matrices are
        // identity for this test, avoiding any dependence on our colour-space conventions.
        let identity = Mat3::IDENTITY.to_f32();
        let src = [0.7f32, 1.0, 1.3];
        let mut actual = Vec::new();
        for mode in 0..4 {
            let dst = match mode {
                0 | 1 => [0.941238, 1.040633, 1.088932],
                2 => [0.97553267, 1.01647859, 1.0848344],
                _ => [0.9504285453771807, 1.0, 1.0889003707981277],
            };
            let nonlinear = mode == 1;
            let cal = ColorCal {
                matrix: if nonlinear {
                    identity
                } else {
                    Mat3::diag(f64::from(dst[0] / src[0]), f64::from(dst[1] / src[1]), f64::from(dst[2] / src[2])).to_f32()
                },
                full: nonlinear.then(|| (src, (src[2] / dst[2]).powf(0.0834), dst)),
                undo: None,
                to_xyz: identity,
                from_xyz: identity,
                lms: identity,
                lms_inv: identity,
                compression: 0.0,
                clip: false,
            };
            for i in 0..256 {
                actual.extend(cal.apply([-1.0 + 3.0 * crate::test_vectors::noise(i * 2), 1.0, -1.0 + 3.0 * crate::test_vectors::noise(i * 2 + 1)]));
            }
        }
        crate::test_vectors::compare("colorcal/lms.f32", &actual, 5e-7);
    }
}

#[cfg(test)]
mod custom_white_tests {
    use super::*;
    #[test]
    fn custom_white_domain_never_constructs_nonfinite_adaptation() {
        for cat in [Cat::Cat16, Cat::LinearBradford, Cat::FullBradford, Cat::Xyz] {
            for x in [0.2, 0.3127, 0.55, f64::NAN] {
                for y in [0.2, 0.329, 0.5, f64::INFINITY] {
                    if let Some(cal) = ColorCal::try_new(cat, Xy::new(x, y), REC2020.white, 0., false) {
                        for rgb in [[0.18; 3], [1., 0., 0.], [0., 1., 0.], [0., 0., 1.], [-0.1, 2., 0.3]] {
                            assert!(cal.apply(rgb).iter().all(|v| v.is_finite()), "{cat:?} {x} {y} {rgb:?}");
                        }
                    }
                }
            }
        }
        let mut s = lightcraft_develop::DevelopSettings::default();
        s.color_cal.enabled = true;
        s.color_cal.illuminant = lightcraft_develop::Illuminant::Custom;
        s.color_cal.adaptation = lightcraft_develop::Adaptation::FullBradford;
        s.color_cal.x = 0.55;
        s.color_cal.y = 0.5;
        assert!(of(&crate::SourceInfo::default(), &s).is_none(), "direct deserializers cannot inject an invalid transform");
    }
}

#[cfg(test)]
mod balance_tests {
    use crate::SourceInfo;
    use li_color::Mat3;
    use li_color::camera::{CameraColor, CameraWhite, camera_neutral, to_working};
    use li_color::cct::temp_tint_to_xy;
    use li_raster::RgbFrame;
    use lightcraft_develop::{Adaptation, DevelopSettings, Illuminant, WbMode, WhiteBalance};

    const ADAPTATIONS: [Adaptation; 4] = [Adaptation::Cat16, Adaptation::Bradford, Adaptation::FullBradford, Adaptation::Xyz];

    /// A synthetic camera with two calibrations (StdA, D65), with or without forward matrices.
    fn camera(forward: bool) -> CameraColor {
        let color = CameraColor {
            illuminant: [17, 21],
            color_matrix: [
                Some(Mat3([[0.92, -0.38, 0.03], [-0.45, 1.22, 0.26], [-0.04, 0.09, 0.74]])),
                Some(Mat3([[0.80, -0.28, -0.07], [-0.47, 1.25, 0.24], [-0.05, 0.12, 0.66]])),
            ],
            ..Default::default()
        };
        let forward_matrix = [
            Some(Mat3([[0.62, 0.24, 0.10], [0.22, 0.84, -0.06], [0.02, -0.15, 0.96]])),
            Some(Mat3([[0.66, 0.20, 0.10], [0.25, 0.88, -0.13], [0.03, -0.10, 0.90]])),
        ];
        if forward { CameraColor { forward_matrix, ..color } } else { color }
    }

    /// A raw from `color` decoded at as-shot `shot` (K, tint) through its matrix and multipliers.
    fn raw(color: CameraColor, shot: (f64, f64)) -> (SourceInfo, Mat3) {
        let total = to_working(&color, temp_tint_to_xy(shot.0, shot.1));
        let undo = total.inverse().expect("invertible");
        let info = SourceInfo {
            raw: true,
            as_shot_temp: shot.0,
            as_shot_tint: shot.1,
            camera_color: Some(CameraWhite { color, undo }),
            ..SourceInfo::default()
        };
        (info, total)
    }

    fn calibrated(adaptation: Adaptation, illuminant: Illuminant, wb: WhiteBalance) -> DevelopSettings {
        let mut s = DevelopSettings { wb, ..DevelopSettings::default() };
        s.color_cal.enabled = true;
        s.color_cal.adaptation = adaptation;
        s.color_cal.illuminant = illuminant;
        s.color_cal.gamut = 0.0;
        s.color_cal.clip = false;
        s
    }

    fn balanced(info: &SourceInfo, s: &DevelopSettings, colours: &[[f32; 3]]) -> Vec<[f32; 3]> {
        let mut img = RgbFrame::from_fn(colours.len(), 1, |x, _| colours[x]);
        crate::local::white_balance(&mut img, info, s);
        img.data
    }

    const COLOURS: [[f32; 3]; 7] =
        [[0.18, 0.18, 0.18], [0.9, 0.9, 0.9], [0.6, 0.08, 0.05], [0.05, 0.5, 0.1], [0.04, 0.08, 0.7], [0.4, 0.3, 0.05], [0.002, 0.003, 0.002]];

    fn assert_close(a: &[[f32; 3]], b: &[[f32; 3]], tol: f32, what: &str) {
        for (p, q) in a.iter().zip(b) {
            assert!(p.iter().zip(q).all(|(x, y)| (x - y).abs() <= tol), "{what}: {p:?} vs {q:?}");
        }
    }

    #[test]
    fn calibration_at_the_as_shot_white_is_the_identity() {
        let as_shot = WhiteBalance { mode: WbMode::AsShot, ..WhiteBalance::default() };
        for (info, what) in [(raw(camera(true), (3200.0, 6.0)).0, "raw"), (SourceInfo::default(), "rendered")] {
            for adaptation in ADAPTATIONS {
                let out = balanced(&info, &calibrated(adaptation, Illuminant::WhiteBalance, as_shot), &COLOURS);
                assert_close(&out, &COLOURS, 1e-4, &format!("{what} {adaptation:?}"));
            }
        }
    }

    #[test]
    fn calibration_from_the_white_balance_matches_the_white_balance() {
        let (info, _) = raw(camera(true), (3200.0, 6.0));
        let wb = WhiteBalance { mode: WbMode::Custom, temp: 5200.0, tint: -8.0 };
        let plain = balanced(&info, &DevelopSettings { wb, ..DevelopSettings::default() }, &COLOURS);
        for adaptation in ADAPTATIONS {
            let out = balanced(&info, &calibrated(adaptation, Illuminant::WhiteBalance, wb), &COLOURS);
            assert_close(&out, &plain, 1e-4, &format!("{adaptation:?}"));
        }
    }

    #[test]
    fn calibration_at_its_default_gamut_and_clip_keeps_grey_luminance() {
        let (info, _) = raw(camera(true), (3200.0, 6.0));
        let as_shot = WhiteBalance { mode: WbMode::AsShot, ..WhiteBalance::default() };
        let custom = WhiteBalance { mode: WbMode::Custom, temp: 5200.0, tint: -8.0 };
        let defaults = lightcraft_develop::ColorCal::default();
        let grey = [[0.18f32; 3]];
        for wb in [as_shot, custom] {
            let plain = balanced(&info, &DevelopSettings { wb, ..DevelopSettings::default() }, &grey)[0];
            for adaptation in ADAPTATIONS {
                let mut s = calibrated(adaptation, Illuminant::A, wb);
                (s.color_cal.gamut, s.color_cal.clip) = (defaults.gamut, defaults.clip);
                let out = balanced(&info, &s, &grey)[0];
                let (y, want) = (li_color::luminance_2020(out), li_color::luminance_2020(plain));
                assert!((y - want).abs() <= 1e-4, "{adaptation:?} {:?}: {y} vs {want}", wb.mode);
            }
        }
    }

    #[test]
    fn calibration_turns_a_grey_lit_by_its_illuminant_neutral() {
        // one calibration for both lights, so the camera sees each light's colour alike
        let m = camera(false).color_matrix[1];
        let color = CameraColor { color_matrix: [m, m], ..camera(false) };
        let (info, total) = raw(color, (5500.0, 0.0));
        let card = total.apply(camera_neutral(&color, super::Standard::A.xy())).map(|v| v as f32);
        let as_shot = WhiteBalance { mode: WbMode::AsShot, ..WhiteBalance::default() };
        for adaptation in ADAPTATIONS {
            let c = balanced(&info, &calibrated(adaptation, Illuminant::A, as_shot), &[card])[0];
            let (r, b) = (c[0] / c[1], c[2] / c[1]);
            assert!((r - 1.0).abs() < 0.03 && (b - 1.0).abs() < 0.03, "{adaptation:?}: {c:?} from {card:?}");
        }
    }
}
