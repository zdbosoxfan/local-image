//! TIFF / IFD reading and writing: craft-tiff from craft-libs, plus Local Image's own modules.
//!
//! Everything in [`craft_tiff`] is re-exported under this crate's name, so callers keep writing
//! `lightcraft_tiff::`. A parse whose values are written back (a metadata copy) must set
//! [`ParseOptions::exact_ascii`]; the default parse normalises ASCII fields and would change
//! padded, multi-string or non-UTF-8 text on the way out.
//!
//! Local Image adds [`directory`], a zero-copy directory reader for the pixel codecs, and
//! [`exif`], small EXIF block helpers built on it.
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

pub use craft_tiff::*;

pub mod directory;
pub mod exif;
