//! ICC colour management: craft-cms from craft-libs, plus Local Image's bridge to li-color.
//!
//! Everything in [`craft_cms`] is re-exported under this crate's name, so callers keep writing
//! `photocraft_cms::`. [`builtin`] adds the built-in for each li-color [`NamedSpace`] that
//! Develop shares and the linear Rec. 2020 working profile; [`from_li_curve`] and [`to_li_curve`]
//! convert between li-color's and craft-cms's tone curves.
//!
//! [`NamedSpace`]: li_color::space::NamedSpace
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

pub use craft_cms::*;

pub mod builtin;
pub mod linear;

/// li-color's tone curve as a craft-cms curve (the two enums have the same variants).
pub fn from_li_curve(c: &li_color::curve::Curve) -> Curve {
    use li_color::curve::Curve as Li;
    match c {
        Li::Identity => Curve::Identity,
        Li::Gamma(g) => Curve::Gamma(*g),
        Li::Parametric { kind, p } => Curve::Parametric { kind: *kind, p: *p },
        Li::Table(t) => Curve::Table(t.clone()),
    }
}

/// A craft-cms curve as li-color's tone curve.
pub fn to_li_curve(c: &Curve) -> li_color::curve::Curve {
    use li_color::curve::Curve as Li;
    match c {
        Curve::Identity => Li::Identity,
        Curve::Gamma(g) => Li::Gamma(*g),
        Curve::Parametric { kind, p } => Li::Parametric { kind: *kind, p: *p },
        Curve::Table(t) => Li::Table(t.clone()),
    }
}
