# Develop tools: sources

Where each Library and Develop tool came from. [`DEVELOP-DESIGN.md`](DEVELOP-DESIGN.md) has the
assessment, the research on other editors, the decisions (§0), what was deferred and the
follow-ups (§4.1); [`GPU-VALIDATION.md`](GPU-VALIDATION.md) has the GPU checks on real hardware.
[`PORTS.md`](PORTS.md) lists every ported file with the upstream commit it came from. Notices are
in [`licenses/`](../licenses).

Only GPL-3.0-or-later or more permissive code is ported; the whole app is GPL-3.0-or-later.
RapidRAW (AGPL-3.0) was a design reference only; none of its code was copied.

## Each tool and where it came from

**How** says how each tool came in:
* **Port:** an algorithm re-implemented in Rust from the named source file.
* **Library:** a Rust crate we depend on.
* **Model:** a downloaded network weight file. Our code runs it.
* **Concept:** the behaviour is modelled on another product; the code is our own.
* **Existing:** already in LightCraft or PhotoCraft, the MIT OR Apache-2.0 projects Local Image grew from.

### Raw processing

| Tool | Status | How | Source | Licence | Our file |
|---|---|---|---|---|---|
| AHD, PPG, bilinear, X-Trans demosaic | Existing | Existing | LightCraft | MIT OR Apache-2.0 | `crates/lc-raw/src/demosaic/` |
| RCD demosaic | Built | Port | darktable `src/iop/demosaicing/rcd.c` (credits RawTherapee / Luis Sanz Rodríguez) | GPL-3.0-or-later | `crates/lc-raw/src/demosaic/rcd.rs` |
| Dual demosaic (RCD + bilinear) | Built | Port | darktable `src/iop/demosaicing/dual.c`, `src/develop/masks/detail.c` | GPL-3.0-or-later | `crates/lc-raw/src/demosaic/dual.rs` |
| VNG4 demosaic | Built | Port | darktable `src/iop/demosaicing/vng.c`, `src/iop/demosaicing/basics.c` | GPL-3.0-or-later | `crates/lc-raw/src/demosaic/vng.rs` |
| AMaZE demosaic | Built | Port | darktable `src/iop/demosaicing/amaze.cc` (originally RawTherapee) | GPL-3.0-or-later | `crates/lc-raw/src/demosaic/amaze.rs` |
| Dual demosaic (RCD or AMaZE + VNG4) | Built | Port | darktable `src/iop/demosaicing/vng.c`, `src/iop/demosaicing/dual.c` | GPL-3.0-or-later | `crates/lc-raw/src/demosaic/dual.rs` |
| LMMSE demosaic | Built | Port | darktable `src/iop/demosaicing/lmmse.c` | GPL-3.0-or-later | `crates/lc-raw/src/demosaic/lmmse.rs` |
| DCB demosaic | Built | Port | RawTherapee `rtengine/demosaic_algos.cc` | BSD-3-Clause AND GPL-3.0-or-later | `crates/lc-raw/src/demosaic/dcb.rs` |
| X-Trans Markesteijn demosaic (and its VNG dual) | Built | Port | darktable `src/iop/demosaicing/xtrans.c`, `src/iop/demosaicing/vng.c`, `src/iop/demosaicing/dual.c` | GPL-3.0-or-later | `crates/lc-raw/src/demosaic/markesteijn.rs` |
| Highlights: Reconstruct | Existing | Existing | LightCraft | MIT OR Apache-2.0 | `crates/lc-raw/src/highlight.rs` |
| Highlights: Inpaint Opposed | Built | Port | darktable `src/iop/hlreconstruct/opposed.c` | GPL-3.0-or-later | `crates/lc-raw/src/highlight/opposed.rs` |
| Highlights: Segmentation | Built | Port | darktable `src/iop/hlreconstruct/segbased.c`, `segmentation.c`, `opposed.c`, `src/common/distance_transform.c`, `src/common/box_filters.cc`, `src/develop/noise_generator.h` | GPL-3.0-or-later | `crates/lc-raw/src/highlight/segbased.rs`, `crates/lc-raw/src/highlight/segmentation.rs` |
| Capture sharpening (auto radius) | Built | Port | darktable `src/iop/demosaicing/capture.c`, radius estimation (originally RawTherapee) | GPL-3.0-or-later | `crates/lc-raw/src/capture.rs` |
| Capture sharpening (deconvolution) | Built | Port | darktable `src/iop/demosaicing/capture.c`, Richardson–Lucy deconvolution and blend mask | GPL-3.0-or-later | `crates/lc-pipeline/src/capture.rs` |

### Optics and geometry

| Tool | Status | How | Source | Licence | Our file |
|---|---|---|---|---|---|
| Embedded DNG lens corrections, Upright, manual optics | Existing | Existing | LightCraft | MIT OR Apache-2.0 | `crates/lc-pipeline/src/optics.rs`, `crates/lc-pipeline/src/geometry.rs` |
| Lens profiles: database, lookup, interpolation | Built | Library | [`lensfun`](https://crates.io/crates/lensfun) crate 0.7.0 (pure Rust), with the LensFun database | Code LGPL-3.0-or-later; database CC BY-SA 3.0 | `crates/lc-engine/src/lens_db.rs` |
| Lens profiles: distortion, TCA, vignetting models | Built | Port | LensFun `libs/lensfun/mod-coord.cpp`, `mod-subpix.cpp`, `mod-color.cpp`, `modifier.cpp` | LGPL-3.0-or-later | `crates/lc-pipeline/src/lensdb.rs` |

### Tone and colour

| Tool | Status | How | Source | Licence | Our file |
|---|---|---|---|---|---|
| Light, colour, curves, HSL, grading, effects, local tone, dehaze, NR | Existing | Existing | LightCraft | MIT OR Apache-2.0 | `crates/lc-pipeline/` |
| Tone equalizer (9 zones, guided-filter mask) | Built | Port | darktable `src/iop/toneequal.c`, `src/iop/gaussian_elimination.h`, `src/common/luminance_mask.h` | GPL-3.0-or-later | `crates/lc-pipeline/src/toneeq.rs` |
| Colour calibration (CAT16 / Bradford / XYZ, gamut compression) | Built | Port | darktable `src/iop/channelmixerrgb.c`, `src/common/chromatic_adaptation.h` | GPL-3.0-or-later | `crates/lc-pipeline/src/colorcal.rs` |
| Film negative conversion | Built | Port | darktable `src/iop/negadoctor.c` | GPL-3.0-or-later | `crates/lc-pipeline/src/negative.rs` |
| Film Simulation looks (8 profiles) | Built | Our own | Profile deltas on the existing profile system. Generic names only; no vkdt code | GPL-3.0-or-later (ours) | `crates/lc-pipeline/src/profiles.rs` |

### Masks and selections

| Tool | Status | How | Source | Licence | Our file |
|---|---|---|---|---|---|
| Brush, linear, radial, colour and luminance range masks | Existing | Existing | LightCraft | MIT OR Apache-2.0 | `crates/lc-pipeline/src/masks.rs` |
| Object masks (clicks and boxes) | Built | Model | SAM 2.1 (Hiera small, onnx-community export) on ONNX Runtime, as Compositing's Object Selection; Greycard's prompts | Apache-2.0 | `crates/li-seg/src/sam.rs`, `crates/lc-engine/src/segment/` |
| Describe masks (people and their parts) | Built | Model | SAM 3 (Meta), Greycard's ONNX export and phrase table, on ONNX Runtime | SAM License | `crates/li-seg/src/sam3.rs`, `crates/lc-engine/src/quickseg.rs` |
| Quick Subject and Background | Built | Model | BiRefNet lite fp16 (Zheng et al.) on ONNX Runtime, the GPU rewrite by Greycard where ONNX Runtime has a GPU; or a custom ONNX model the user picks (Settings › Local AI) | MIT | `crates/li-seg`, `crates/lc-engine/src/quickseg.rs` |
| Quick Sky and Landscape | Built | Model | EoMT-S (COCO panoptic; Greycard's ONNX export) with SAM 2.1 outline and Greycard's colour-line matte | MIT (SAM 2.1: Apache-2.0) | `crates/li-seg`, `crates/li-matte` |
| Depth masks | Built | Model | Depth Anything V2 Small (Yang et al. 2024; ONNX export by fabio-sim) | Apache-2.0 | `crates/li-seg`, `crates/lc-engine/src/quickseg.rs` |
| Capture One-style develop layers (any tool per mask, opacity) | Built | Concept | Capture One's layers. Blending inspired by darktable's "any module is maskable" | ours | `crates/lc-pipeline/src/layers.rs`, `crates/lc-develop` |

### Removal and AI

| Tool | Status | How | Source | Licence | Our file |
|---|---|---|---|---|---|
| Clone, Heal, Remove (classical), dust finder, red eye | Existing | Existing | LightCraft | MIT OR Apache-2.0 | `crates/lc-pipeline/src/spots.rs` |
| AI Remove in Develop | Built | Our own + Concept | Reuses Compositing's AI Remove engines (Greycard Remove on this computer, the default, or FLUX.2 Klein via ComfyUI when picked). The patch store follows Lightroom's idea of keeping AI results beside the catalog instead of in TIFF copies | ours | `crates/lc-engine/src/enhance/`, `crates/lc-pipeline/src/patches.rs` |
| On-device AI Remove engine | Built | Model | big-LaMa, FP32 ONNX export by Greycard at any multiple of 8, on ONNX Runtime ([details](LAMA-MODELS.md)) | Apache-2.0 | `crates/li-seg/src/lama.rs`, `crates/li-ai/src/ops.rs` |
| Greycard Remove, AI Remove's default | Built | Port + Model | Greycard's remove: RORem (Li et al., SDXL inpainting fine-tuned on removal pairs) in Greycard's fp16 ONNX export, 25 Euler steps or Greycard's four-step LCM LoRA, on ONNX Runtime's WebGPU provider; LaMa where WebGPU is missing, RORem is not downloaded, or an area is past 4096 px | GPL-3.0-or-later (code); CreativeML Open RAIL++-M with use restrictions (weights, downloaded separately) | `crates/li-seg/src/remove.rs`, `crates/li-ai/src/ops.rs` |
| AI Denoise, Greycard raw tiers | Built | Port + Model | Greycard's learned raw denoise and demosaic (Fast, Balanced and Best, each with a Bayer and an X-Trans network), its phase-keeping tiles and variance-stabilising transform, on ONNX Runtime; a Raw model choice beside RawNIND, which stays the default | GPL-3.0-or-later | `crates/li-seg/src/denoise/greycard.rs`, `crates/lc-engine/src/enhance/denoise.rs` |

### Develop ↔ Compositing

| Tool | Status | How | Source | Licence | Our file |
|---|---|---|---|---|---|
| Develop layer (raw smart object in Compositing) | Built | Concept | Lightroom's "Open as Smart Object", Affinity's RAW layer | ours | `crates/pc-engine/src/develop_layer_cmds.rs` |
| Camera Raw Filter on the shared engine | Built | Concept + Existing | Photoshop's Camera Raw Filter as a smart filter. The Photoshop descriptor mapping is PhotoCraft's existing `camera_raw_map.rs` | ours; MIT OR Apache-2.0 | `crates/pc-io/src/develop_filter.rs`, `crates/pc-engine/src/develop_filter_cmds.rs` |
| Develop layers in PSD | Built | Existing | Existing PSD smart-object and Camera Raw Filter export, plus a private `localImage` record | MIT OR Apache-2.0 + ours | `crates/pc-io/src/smart_map.rs` |
| Layers panel in Library and Develop | Built | Our own | Reads files with the existing PSD and `.pcraft` importers | ours | `crates/lc-ui-egui/src/panels/doc_layers.rs`, `apps/local-image/src/doc_layers.rs` |


## Open items

* **AI Remove in Develop** has run only against a mock engine in tests.
* Stored AI results that nothing uses any more are not cleaned up.
