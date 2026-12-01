# li-color

The shared colour formulas for Local Image. Production dependencies are limited to `serde`.
ICC profile parsing and transforms come from craft-cms, re-exported as `photocraft-cms`
(`crates/pc-cms`); profile-dependent CMYK state lives in `pc-color`. This crate depends on
neither.

Use explicit colour domains:

- `perceptual::oklab_from_2020` takes **linear Rec.2020**. `srgb_perceptual` takes **linear
  sRGB**, with f32 and f64 entry points. Neither takes encoded image values.
- `cms_math::{xyz_to_lab,lab_to_xyz}` take an explicit reference white. ICC's nominal/stored
  D50, chromaticity-derived D50 and D65 are distinct inputs.
- HSV/HSL adapters name degrees or turns. Grey thresholds and remembered UI hue are caller
  policy. Native-unit adapters avoid unnecessary rounding through another hue unit.
- Rec.601, Rec.709 and Rec.2020 luminance helpers preserve their respective coefficients.
  The caller decides whether the input is linear luminance or encoded-domain luma.
- `curve::Curve` evaluates ICC `curv`/`para` tone curves; `photocraft-cms` converts it to and
  from craft-cms's `Curve`. `space::Trc`, `OutputTrc` and `OutputSpace` are the serialized/Copy
  forms. They use shared formula kernels with explicit precision, clamping and extrapolation
  policies.

`lutfile::parse_with_domain` reads Cube, 3DL and unmasked baked Look tables, retaining Cube
input domains. 3DL shapers are applied before the table; masked Look files are rejected explicitly. Use
`lut::{normalize_domain,sample_rgb}` for table evaluation. Tetrahedral accumulation rounds
once from f64; trilinear remains available for existing document choices. GPU execution uses
the corresponding native-f32 shader implementation.

Every Library/Develop and editor crate imports `li-color` directly; do not add private copies.
