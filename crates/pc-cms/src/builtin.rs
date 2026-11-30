//! craft-cms's built-in profiles, plus the ones Local Image ties to li-color's named spaces.

use li_color::space::NamedSpace;
use std::sync::OnceLock;

pub use craft_cms::builtin::*;

use crate::{Curve, Profile};

/// The built-in profile for a named RGB space shared with Develop.
pub fn from_named(space: NamedSpace) -> Builtin {
    match space {
        NamedSpace::Srgb => Builtin::Srgb,
        NamedSpace::DisplayP3 => Builtin::DisplayP3,
        NamedSpace::AdobeRgb => Builtin::AdobeRgbCompat,
        NamedSpace::ProPhoto => Builtin::ProPhotoCompat,
        NamedSpace::Rec2020 => Builtin::Rec2020,
    }
}

/// The shared scene-referred working profile used by Library and Compositing.
pub fn linear_rec2020() -> &'static Profile {
    static PROFILE: OnceLock<Profile> = OnceLock::new();
    PROFILE.get_or_init(|| {
        let mut p = Builtin::Rec2020.profile().clone();
        p.trc = Some([Curve::Identity, Curve::Identity, Curve::Identity]);
        p.description = "Linear Rec. 2020".into();
        p.with_encoded_bytes()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ColorSpace, Intent, Transform, math};

    /// Develop computes with li-color's named-space colorimetry and Compositing with these
    /// profiles, so the two must describe the same spaces.
    #[test]
    fn named_space_builtins_match_li_color_colorimetry() {
        for space in NamedSpace::ALL {
            let p = from_named(space).profile();
            let expected = crate::from_li_curve(&space.icc_curve());
            assert_eq!(p.trc.as_ref(), Some(&[expected.clone(), expected.clone(), expected]), "{space:?}");
            // The colorants craft-cms derives from the same primaries and white: XYZ adapted to
            // D50, then stored as s15Fixed16 with each row nudged onto the PCS white.
            let (prim, white) = space.icc_colorimetry();
            let xyz = math::rgb_to_xyz_matrix(prim[0], prim[1], prim[2], white).unwrap();
            let d50 = (white[0] - math::D50[0]).abs() < 1e-3 && (white[2] - math::D50[2]).abs() < 1e-3;
            let want = if d50 { xyz } else { math::mul(&math::bradford(white, math::D50), &xyz) };
            let m = p.matrix.unwrap();
            for (row, want_row) in m.iter().zip(want) {
                for (v, w) in row.iter().zip(want_row) {
                    assert!((v - w).abs() < 3.0 / 65536.0, "{space:?}: {m:?} vs {want:?}");
                }
            }
        }
    }

    #[test]
    fn linear_rec2020_is_rec2020_with_linear_curves() {
        let p = linear_rec2020();
        assert_eq!(p.color_space, ColorSpace::Rgb);
        assert_eq!(p.matrix, Builtin::Rec2020.profile().matrix);
        assert_eq!(Profile::parse(&p.to_bytes()).map(|q| q.description), Ok("Linear Rec. 2020".to_owned()));
        let t = Transform::new(p, Builtin::Rec2020.profile(), Intent::RelativeColorimetric, false).unwrap();
        let mut out = [0.0; 3];
        t.eval(&[0.18, 0.18, 0.18], &mut out).unwrap();
        let rec709 = 1.099 * 0.18f32.powf(0.45) - 0.099;
        assert!(out.iter().all(|v| (v - rec709).abs() < 1e-3), "{out:?}");
    }
}
