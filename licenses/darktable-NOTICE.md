# darktable: ported code and notices

Local Image is GPL-3.0-or-later (see `LICENSE`). Parts of its develop module are Rust ports of
algorithms from **darktable** — <https://github.com/darktable-org/darktable> — which is licensed
under the GNU General Public License, version 3 or (at your option) any later version. No darktable
C code is compiled or shipped: the math was re-implemented in Rust, and each ported file names its
upstream source in its module documentation. The project-wide list of ports is
[`docs/PORTS.md`](../docs/PORTS.md).

## Ported files

| Our file | Upstream file | Upstream commit | Copyright | Licence |
|---|---|---|---|---|
| `crates/lc-pipeline/src/detail/nr.rs`, GPU detail/blur/finish WGSL | [`src/iop/denoiseprofile.c`](https://github.com/darktable-org/darktable/blob/733bd69f32cac7ff5e41025115942772add1f088/src/iop/denoiseprofile.c) | `733bd69f32cac7ff5e41025115942772add1f088` | Copyright (C) 2012-2026 darktable developers | GPL-3.0-or-later |
| `crates/lc-pipeline/src/detail/nr.rs`, GPU detail/blur/finish WGSL | [`src/common/eaw.c`](https://github.com/darktable-org/darktable/blob/733bd69f32cac7ff5e41025115942772add1f088/src/common/eaw.c) | `733bd69f32cac7ff5e41025115942772add1f088` | Copyright (C) 2017-2024 darktable developers | GPL-3.0-or-later |
| `crates/lc-pipeline/src/detail/nr.rs`, GPU detail/blur/finish WGSL | [`src/common/math.h`](https://github.com/darktable-org/darktable/blob/733bd69f32cac7ff5e41025115942772add1f088/src/common/math.h) | `733bd69f32cac7ff5e41025115942772add1f088` | Copyright (C) 2018-2025 darktable developers | GPL-3.0-or-later |
| `crates/lc-pipeline/src/detail/haze.rs`, GPU detail/blur/finish WGSL | [`src/iop/hazeremoval.c`](https://github.com/darktable-org/darktable/blob/733bd69f32cac7ff5e41025115942772add1f088/src/iop/hazeremoval.c) | `733bd69f32cac7ff5e41025115942772add1f088` | Copyright (C) 2017-2025 darktable developers | GPL-3.0-or-later |
| `crates/lc-pipeline/src/detail/haze.rs`, GPU detail/blur/finish WGSL | [`src/common/guided_filter.c`](https://github.com/darktable-org/darktable/blob/733bd69f32cac7ff5e41025115942772add1f088/src/common/guided_filter.c) | `733bd69f32cac7ff5e41025115942772add1f088` | Copyright (C) 2017-2026 darktable developers | GPL-3.0-or-later |
| `crates/lc-pipeline/src/detail/haze.rs`, GPU detail/blur/finish WGSL | [`src/common/box_filters.cc`](https://github.com/darktable-org/darktable/blob/733bd69f32cac7ff5e41025115942772add1f088/src/common/box_filters.cc) | `733bd69f32cac7ff5e41025115942772add1f088` | Copyright (C) 2009-2026 darktable developers | GPL-3.0-or-later |
| `crates/lc-pipeline/src/negative.rs` | [`src/iop/negadoctor.c`](https://github.com/darktable-org/darktable/blob/733bd69f32cac7ff5e41025115942772add1f088/src/iop/negadoctor.c) | `733bd69f32cac7ff5e41025115942772add1f088` | Copyright (C) 2020-2026 darktable developers | GPL-3.0-or-later |
| `crates/lc-raw/src/demosaic/vng.rs` | [`src/iop/demosaicing/vng.c`](https://github.com/darktable-org/darktable/blob/733bd69f32cac7ff5e41025115942772add1f088/src/iop/demosaicing/vng.c) | `733bd69f32cac7ff5e41025115942772add1f088` | Copyright (C) 2010-2026 darktable developers; dcraw VNG by Dave Coffin | GPL-3.0-or-later |
| `crates/lc-raw/src/demosaic/vng.rs` | [`src/iop/demosaicing/basics.c`](https://github.com/darktable-org/darktable/blob/733bd69f32cac7ff5e41025115942772add1f088/src/iop/demosaicing/basics.c) | `733bd69f32cac7ff5e41025115942772add1f088` | Copyright (C) 2010-2026 darktable developers (median colour smoothing) | GPL-3.0-or-later |
| `crates/lc-raw/src/demosaic/amaze.rs` | [`src/iop/demosaicing/amaze.cc`](https://github.com/darktable-org/darktable/blob/733bd69f32cac7ff5e41025115942772add1f088/src/iop/demosaicing/amaze.cc) | `733bd69f32cac7ff5e41025115942772add1f088` | Copyright (C) 2011-2024 darktable developers; 2008-2010 Emil Martinec; Ingo Weyrich (optimization); ideas of Luis Sanz Rodrigues and Paul Lee | GPL-3.0-or-later |
| `crates/lc-raw/src/highlight/segbased.rs` | [`src/iop/hlreconstruct/segbased.c`](https://github.com/darktable-org/darktable/blob/733bd69f32cac7ff5e41025115942772add1f088/src/iop/hlreconstruct/segbased.c) | `733bd69f32cac7ff5e41025115942772add1f088` | Copyright (C) 2022-2026 darktable developers; Hanno Schwalm | GPL-3.0-or-later |
| `crates/lc-raw/src/highlight/segmentation.rs` | [`src/iop/hlreconstruct/segmentation.c`](https://github.com/darktable-org/darktable/blob/733bd69f32cac7ff5e41025115942772add1f088/src/iop/hlreconstruct/segmentation.c) | `733bd69f32cac7ff5e41025115942772add1f088` | Copyright (C) 2022-2026 darktable developers; Hanno Schwalm | GPL-3.0-or-later |
| `crates/lc-raw/src/highlight/segbased.rs` | [`src/common/distance_transform.c`](https://github.com/darktable-org/darktable/blob/733bd69f32cac7ff5e41025115942772add1f088/src/common/distance_transform.c) | `733bd69f32cac7ff5e41025115942772add1f088` | Copyright (C) 2022-2026 darktable developers; original Copyright (C) 2006 Pedro Felzenszwalb, GPL-2.0-or-later; Pedro F. Felzenszwalb and Daniel P. Huttenlocher | GPL-3.0-or-later |
| `crates/lc-raw/src/highlight/segbased.rs` | [`src/common/box_filters.cc`](https://github.com/darktable-org/darktable/blob/733bd69f32cac7ff5e41025115942772add1f088/src/common/box_filters.cc) | `733bd69f32cac7ff5e41025115942772add1f088` | Copyright (C) 2009-2026 darktable developers | GPL-3.0-or-later |
| `crates/lc-raw/src/highlight/segbased.rs` | [`src/develop/noise_generator.h`](https://github.com/darktable-org/darktable/blob/733bd69f32cac7ff5e41025115942772add1f088/src/develop/noise_generator.h) | `733bd69f32cac7ff5e41025115942772add1f088` | Copyright (C) 2020-2023 darktable developers | GPL-3.0-or-later |
| `crates/lc-raw/src/numerics.rs` | [`src/common/gaussian.c`](https://github.com/darktable-org/darktable/blob/733bd69f32cac7ff5e41025115942772add1f088/src/common/gaussian.c) | `733bd69f32cac7ff5e41025115942772add1f088` | Copyright (C) 2012-2026 darktable developers | GPL-3.0-or-later |
| `crates/lc-raw/src/numerics.rs` | [`src/common/math.h`](https://github.com/darktable-org/darktable/blob/733bd69f32cac7ff5e41025115942772add1f088/src/common/math.h) | `733bd69f32cac7ff5e41025115942772add1f088` | Copyright (C) 2018-2025 darktable developers | GPL-3.0-or-later |
| `crates/lc-raw/src/demosaic/rcd.rs` | [`src/iop/demosaicing/rcd.c`](https://github.com/darktable-org/darktable/blob/733bd69f32cac7ff5e41025115942772add1f088/src/iop/demosaicing/rcd.c) | `733bd69f32cac7ff5e41025115942772add1f088` | Copyright (C) 2010-2026 darktable developers; RCD by Luis Sanz Rodríguez; tiling by Ingo Weyrich (RawTherapee); Hanno Schwalm | GPL-3.0-or-later |
| `crates/lc-raw/src/demosaic/dual.rs` | [`src/iop/demosaicing/dual.c`](https://github.com/darktable-org/darktable/blob/733bd69f32cac7ff5e41025115942772add1f088/src/iop/demosaicing/dual.c), [`src/develop/masks/detail.c`](https://github.com/darktable-org/darktable/blob/733bd69f32cac7ff5e41025115942772add1f088/src/develop/masks/detail.c) | `733bd69f32cac7ff5e41025115942772add1f088` | Copyright (C) 2010-2025 / 2013-2025 darktable developers; dual demosaic by Ingo Weyrich (RawTherapee), adapted by Hanno Schwalm | GPL-3.0-or-later |
| `crates/lc-raw/src/highlight/opposed.rs` | [`src/iop/hlreconstruct/opposed.c`](https://github.com/darktable-org/darktable/blob/733bd69f32cac7ff5e41025115942772add1f088/src/iop/hlreconstruct/opposed.c) | `733bd69f32cac7ff5e41025115942772add1f088` | Copyright (C) 2022-2026 darktable developers | GPL-3.0-or-later |
| `crates/lc-raw/src/capture.rs`, `crates/lc-pipeline/src/capture.rs` | [`src/iop/demosaicing/capture.c`](https://github.com/darktable-org/darktable/blob/733bd69f32cac7ff5e41025115942772add1f088/src/iop/demosaicing/capture.c) | `733bd69f32cac7ff5e41025115942772add1f088` | Copyright (C) 2025-2026 darktable developers; algorithm by Ingo Weyrich (RawTherapee) | GPL-3.0-or-later |
| `crates/lc-pipeline/src/toneeq.rs` | [`src/iop/toneequal.c`](https://github.com/darktable-org/darktable/blob/733bd69f32cac7ff5e41025115942772add1f088/src/iop/toneequal.c), [`src/iop/gaussian_elimination.h`](https://github.com/darktable-org/darktable/blob/733bd69f32cac7ff5e41025115942772add1f088/src/iop/gaussian_elimination.h), [`src/common/luminance_mask.h`](https://github.com/darktable-org/darktable/blob/733bd69f32cac7ff5e41025115942772add1f088/src/common/luminance_mask.h) | `733bd69f32cac7ff5e41025115942772add1f088` | Copyright (C) 2018-2026 / 2017-2023 / 2019-2026 darktable developers (Aurélien Pierre) | GPL-3.0-or-later |
| `crates/lc-pipeline/src/colorcal.rs` | [`src/iop/channelmixerrgb.c`](https://github.com/darktable-org/darktable/blob/733bd69f32cac7ff5e41025115942772add1f088/src/iop/channelmixerrgb.c), [`src/common/chromatic_adaptation.h`](https://github.com/darktable-org/darktable/blob/733bd69f32cac7ff5e41025115942772add1f088/src/common/chromatic_adaptation.h) | `733bd69f32cac7ff5e41025115942772add1f088` | Copyright (C) 2010-2026 / 2020-2025 darktable developers (Aurélien Pierre) | GPL-3.0-or-later |
| `crates/lc-pipeline/src/agx.rs`, `tone_agx` and the `agx_` functions in GPU finish WGSL (via Greycard's `crates/greycard-render/src/agx.rs`, see `docs/PORTS.md`) | [`src/iop/agx.c`](https://github.com/darktable-org/darktable/blob/master/src/iop/agx.c) | TBD (Greycard does not record it) | Copyright (C) 2025-2026 darktable developers (Kofa) | GPL-3.0-or-later |

### `negadoctor.c` → film negative conversion

What was ported: the per-pixel inversion and print model (`commit_params`, `_process_pixel`: Cineon
densitometry with D-min as the fulcrum, density rescaling by D-max, log-space white balance and
offset, paper black / exposure / grade, the highlight soft clip), the parameter set with its units,
ranges and defaults (`dt_iop_negadoctor_params_t`, `init`), and the automatic colour-picker
estimates (`apply_auto_Dmin`, `apply_auto_Dmax`, `apply_auto_offset`, `apply_auto_black`,
`apply_auto_exposure`). The settings live in `crates/lc-develop/src/settings.rs` (`Negative`), the
picker commands in `crates/lc-engine/src/cmd/negative.rs` and the panel in
`crates/lc-ui-egui/src/panels/edit.rs`.

Differences from upstream: a "slide" film stock passes the scan through unchanged; for B&W film the
film-base picker stores one grey (the area's mean of the three channels); the automatic print
exposure includes the highlights white balance in the density offset exactly as the conversion
applies it (upstream's picker leaves it out; both agree at the neutral balance); image-wide
estimates ignore 0.1 % tails per channel.

Upstream header (`src/iop/negadoctor.c`):

```
    This file is part of darktable,
    Copyright (C) 2020-2026 darktable developers.

    darktable is free software: you can redistribute it and/or modify
    it under the terms of the GNU General Public License as published by
    the Free Software Foundation, either version 3 of the License, or
    (at your option) any later version.

    darktable is distributed in the hope that it will be useful,
    but WITHOUT ANY WARRANTY; without even the implied warranty of
    MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
    GNU General Public License for more details.

    You should have received a copy of the GNU General Public License
    along with darktable.  If not, see <http://www.gnu.org/licenses/>.
```

The module's documentation credits its references: Kodak's sensitometry workbook, the Cineon
format paper (digital-intermediate.co.uk) and an OpenEXR mailing-list post on highlight
compression (lists.gnu.org/archive/html/openexr-devel/2005-03/msg00009.html).

### Develop toolset upgrades (2026-10-09)

All of these are off by default (or at the behaviour photos had before), so earlier edits render
as before by default; the X-Trans capture-radius row offset was deliberately corrected. Each
file's module documentation lists the upstream functions it follows and how it differs from them.
Several of the algorithms started in **RawTherapee** (GPL-3.0-or-later,
<https://github.com/RawTherapee/RawTherapee>) and **ART** (GPL-3.0-or-later). The ports here were
made from darktable's versions. The authors named in the upstream headers are credited above and
in the module documentation.

* **`rcd.c` → RCD demosaic** (`Demosaic::Rcd`). Ratio Corrected Demosaicing v2.3 by Luis Sanz
  Rodríguez. The tiling is Ingo Weyrich's from RawTherapee. Differences: the mosaic is read
  mirror-reflected, so the borders are interpolated like the interior; the input is not rescaled;
  the diagonal high-pass filters are read at the site itself. Upstream's half-width packing reads
  the neighbouring column on some rows, while the original RCD code reads the site.
* **`vng.c`, `basics.c` → VNG4 and median colour smoothing.** The full four-colour gradient
  interpolation (all 64 terms) is available separately. The new RCD/AMaZE dual options use
  upstream's VNG-linear + two median passes with its exact 9x9 disc Gaussian detail mask.
  The `dualRcd` bilinear decode and historical separable-Gaussian mask remain unchanged for
  saved settings. Masks use unbalanced camera RGB, equivalent to upstream undoing WB.
* **`amaze.cc` → AMaZE and dual-AMaZE.** Emil Martinec's full algorithm, optimized by Ingo
  Weyrich, with ideas from Luis Sanz Rodrigues and Paul Lee. Shared scratch-plane lifetimes,
  border reflection, tile overlaps, Nyquist refinement and diagonal interpolation are retained
  in safe Rust. Tiny crops get parity-preserving mirror extension. Finite negatives/HDR are
  preserved like darktable; RawTherapee clamps negative outputs. See its separate notice.
* **`segbased.c`, `segmentation.c` → segmentation-based CFA highlights.** The opposed CFA
  fallback, morphological combination, scanline segments, per-segment candidates, Euclidean
  distance transform, ring-gradient recovery, box/Gaussian filtering and Poisson noise are
  ported. All seven recovery modes are available in the raw API. WB is temporarily applied and
  undone; host GUI diagnostic masks/chroma caches are omitted. Bayer preview reductions keep
  the four CFA phases and clipped maxima before the CFA hook. X-Trans runs the full CFA hook.
* **`opposed.c` → inpaint-opposed highlights** (`HighlightMode::Opposed`). This is the linear
  (demosaiced) variant, by Hanno Schwalm with @garagecoder and @Iain (G'MIC). Differences: it runs
  on camera RGB before white balance; the clipped test reads each channel; the superpixel grid
  rounds up.
* **`capture.c` → capture sharpening.** The radius estimation is in `lc-raw/src/capture.rs`. The
  Richardson–Lucy deconvolution, the per-pixel kernel table with corner boost, and the blend mask
  are in `lc-pipeline/src/capture.rs`. The algorithm is Ingo Weyrich's from RawTherapee.
  Differences: the deconvolution runs on the scene-linear Rec.2020 source with Rec.2020 luminance
  weights. The X-Trans radius scan now uses the upstream post-search row offset.
* **`toneequal.c`, `gaussian_elimination.h`, `luminance_mask.h` → tone equalizer**, by Aurélien
  Pierre. Ported: the Gaussian interpolation matrix, the least-squares solve, the correction
  table and the per-pixel correction. Differences: the mask is a guided filter of the log2
  Euclidean-norm luminance; upstream uses a guided filter or EIGF of the linear luminance.
* **`channelmixerrgb.c`, `chromatic_adaptation.h` → colour calibration** (adaptation and gamut
  compression only, not the channel mixer), by Aurélien Pierre. It supports the CAT16, Bradford
  (linear and non-linear) and XYZ adaptations. Differences: the target white is D65, which is
  this pipeline's Rec.2020 working space (upstream: D50), and adaptation is always complete.

The upstream headers of these files are the same GPL-3.0-or-later notice as `negadoctor.c` above,
with the copyright years listed in the table.

### Colour and tone (2026-10-09)

At **733bd69f32cac7ff5e41025115942772add1f088**:

| Our file | Upstream file | Copyright / authors | Licence |
|---|---|---|---|
| `crates/lc-pipeline/src/tone2.rs`, GPU `finish.wgsl` | `src/iop/sigmoid.c` | Copyright (C) 2020-2026 darktable developers; sigmoid by Jakob Andrén | GPL-3.0-or-later |
| `crates/lc-pipeline/src/base_curve_data.rs`, `basecurves.rs` | `src/iop/basecurve.c` | Copyright (C) 2010-2026 darktable developers and preset contributors | GPL-3.0-or-later |
| `crates/lc-pipeline/src/basecurves.rs` | `src/common/curve_tools.c` | Copyright (C) 2011-2022 darktable developers; based in part on UFraw `nikon_curve.c`, Shawn Freeman and Udi Fuchs (2004-2008) | GPL-3.0-or-later |

Sigmoid: `commit_params`, `_generalized_loglogistic_sigmoid`, negative desaturation, channel
ordering and `_preserve_hue_and_energy` are faithful scalar ports. With upstream default
primaries (work profile, zero attenuation/rotation/purity), the extra primary transforms are
identity. Those optional darktable controls are not exposed. The runtime curve is log-sampled
for matching CPU/GPU interpolation; exposure is +0.7 EV, hue preservation defaults to 75%,
and the absolute black endpoint is extended continuously to zero.

Base curves: all 31 active monotone camera/maker presets and the upstream monotone Hermite
polynomial are retained. Above 90% display luminance a C1 asymptotic shoulder replaces the
upstream unbounded exponential extrapolation and clipping, retaining highlight headroom.
The Camera JPEG fit uses the luminance norm and scales all channels together, then applies its
fitted chroma curve and hue-preserving gamut containment. The hue slider blends the
luminance-ratio colour with a per-channel curve at the same luminance (a documented extension;
at 100% the luminance-ratio port is exact). Soft Film is an independently fitted
parametric curve; **no Adobe DNG SDK / ACR3 table is copied**. Standard, Extra Shadow, High
Contrast and Linear variants are our own scene-exposure shapers (Linear is identity in scene light
below 80%, with a continuous output shoulder). C fixtures test the extracted upstream scalar functions;
see `crates/lc-pipeline/tests/fixtures/README.md`.

Independent extracted upstream fixtures and regeneration recipes accompany every listed raw
quality port under the raw/pipeline `tests/fixtures/README.md` files. No C/C++ is part of the build.
The distance transform retains Pedro Felzenszwalb's original GPL-2.0-or-later authorship and
algorithm attribution (compatible with this GPL-3.0-or-later combined work).

### Detail tools: wavelet NR and haze removal (2026-10-09)

The wavelet port retains `set_up_conversion_matrices` (including its WB-adaptive
Y0 row), newer `precondition_Y0U0V0`/`backtransform_Y0U0V0`, scale selection,
`variance_stabilizing_xform` BayesShrink thresholds, `eaw_dn_decompose`,
`accumulate` soft thresholding and `fast_mexp2f`'s historical bit approximation.
No NLMeans, neural model or camera noise database is included.

Host mapping: image-tile 2x2 diagonal high-pass MAD estimates the Poisson slope;
read-noise intercept is zero, with generic a=1e-4 fallback. WB is unity after the
pipeline's working-RGB conversion. Let L/C be Amount/100. Modified 2026-10-24: the
analysis rows are a Rec.2020 luminance row (in camera-profiled NR, the working
luminance gradient in the stabilized camera channels) with upstream Y0's gain on
neutral, and upstream's U0/V0 rows kept orthogonal to neutral; the inverse is solved
exactly. The Y row's strength is 0.4+1.6L and the U/V rows' 0.4+1.6C, each multiplied
by upstream's 2.5 and preview scale; the backtransform bias uses max(L,C). Y force is
sqrt(band multiplier) and U/V force half sqrt(multiplier), each faded in over its
slider's first 10 units. The Y factor is calibrated for the amplified upstream Y0 row. Luminance Detail
sets the first two multipliers to 1.2-0.8D and 1.1-0.6D; Contrast sets remaining
multipliers to 1-0.85K. Colour Detail similarly sets the first two chroma bands;
Smoothness sets the remaining chroma bands to 0.5+1.5S. Preview scale shifts the
band index to original pixels. The exact upstream threshold uses 4*force².
Neutral generic/manual shadow bias is used (plus upstream preview correction),
since an image estimate cannot justify camera-profile colour-bias inference.
This avoids an artificial mean-brightness reduction. Wide deterministic variance
summation replaces upstream's parallel f32 sum. Tiny images use safe clamped taps;
colour-only output preserves Rec.2020 luminance, luminance-only preserves RGB ratios.

Haze retains the modern percentile indices and 95% dark/brightness airlight selection,
depth estimate, normalized dark channel, transmission closing, RGB covariance/Cramer's
solve, cropped Kahan boxes and scene-linear inversion. Modified 2026-10-24: the window
radii are upstream's full-size 6 and 9 px scaled with the output (upstream adapts them as
2+⌈4s⌉ and 3+⌈6s⌉), and the finish stage bounds positive Dehaze: the dark value is capped
at the pixel's own, and each channel darkens by at most 1.5·strength stops through a
smooth floor.
`Dehaze/100` maps to strength; its absolute value maps to distance. Both signs'
dark-channel planes are cached. Linearity of RGB guidance lets the normalized
plane be filtered before applying strength. Airlight summation uses f64; zero
airlight is guarded at 1e-6 so black images stay finite. GPU buffer-limit fallback
is confined to haze preparation. No clipping is introduced into scene-linear output.
The inherited `_quick_select` partition was corrected on 2026-10-10: Rust uses
`select_nth_unstable_by`, and the GPU keeps the pivot outside the partition scan.
An independent C `qsort` rank oracle checks the corrected selection while the
remaining upstream haze kernels and reference tolerances stay unchanged.
Sharpening is Local Image's own log-luminance USM with local-range halo control.

Independent extracted C/C++ fixtures and complete regeneration instructions are
in `crates/lc-pipeline/tests/fixtures/README.md`. Cargo compiles only Rust/WGSL;
no C/C++, neural weights or additional dependency are linked or shipped.

## Primary sliders

The UCS/local-Laplacian work and the primary slider integration use these additional
files at `733bd69f32cac7ff5e41025115942772add1f088`, GPL-3.0-or-later:

| Rust files | Upstream files | Copyright |
|---|---|---|
| `lc-pipeline/src/ucs.rs` | `common/colorspaces_inline_conversions.h`, `common/darktable_ucs_22_helpers.h` | darktable developers; UCS22 by Aurélien Pierre |
| `lc-pipeline/src/llf.rs` | `common/locallaplacian.c/.h` | darktable developers; local Laplacian by Johannes Hanika |
| `lc-pipeline/src/eigf.rs`, `toneeq.rs` | `common/eigf.h`, `common/fast_guided_filter.h`, `common/gaussian.c`, `common/luminance_mask.h` | darktable developers, including Copyright (C) 2019–2024 for EIGF |
| `lc-pipeline/src/balance.rs` | `iop/colorbalancergb.c`, `common/math.h` | Copyright (C) 2020–2026 darktable developers |
| `lc-pipeline/src/colorequal.rs` | `iop/colorequal.c` | Copyright (C) 2022–2026 darktable developers |

Out-of-build C reference harnesses are generated in ignored `target/refvec/sliders/`.
No C/C++ kernels or new dependencies enter the Rust workspace build. The separately
licensed vkdt local-Laplacian construction is covered by [vkdt-NOTICE.md](vkdt-NOTICE.md).

Native WGSL twins of these primary ports are in `lc-gpu/src/wgsl/ucs.wgsl`,
`primary_colour.wgsl` and the darktable filter sections of `primary.wgsl`. They
retain the same GPL-3.0-or-later attribution. The four-channel LI Tone response
cache, GPU reductions and tiled transposes are Local Image orchestration changes.

## Whole noise profiles and white-balance presets

`crates/lc-raw/data/cameras/noiseprofiles.json` and `wb_presets.json` are distributed whole and
unmodified from `733bd69f32cac7ff5e41025115942772add1f088`. Credit: darktable developers and the
per-camera contributors recorded in each file. Noise profile handling follows
`src/common/noiseprofiles.c` (copyright 2015-2023 darktable developers, GPL-3.0-or-later).
White-balance data originated in `src/external/wb_presets.c` (GPL-2.0-or-later); the distributed JSON
retains all names and measurements. Local Image is GPL-3.0-or-later. See the data manifest and
`docs/CAMERA-DATA.md` for exact hashes, precedence and the whole-file refresh procedure.

### Demosaic extension (2026-10-13)

`lc-raw/src/demosaic/markesteijn.rs` ports Frank Markesteijn's X-Trans three-pass algorithm
from darktable `xtrans.c`; `markesteijn.rs`/`dual.rs` use the X-Trans VNG-linear/dual branch.
`lc-raw/src/demosaic/lmmse.rs` ports `lmmse.c`: L. Zhang and X. Wu's directional LMMSE,
adapted by Jacques Desmis and Ingo Weyrich for RawTherapee and by Hanno Schwalm for darktable.
Copyright (C) 2010–2026 darktable developers, GPL-3.0-or-later. All ports use commit
`733bd69f32cac7ff5e41025115942772add1f088`; see docs/PORTS.md. Rayon output bands replace
OpenMP and raw pointer writes; the LMMSE/DCB image border is mirror-reflected.
