# Develop everywhere: one engine, develop layers, AI in the Library

Decisions taken with the owner are in §0. Answers: how Lightroom-style develop, Capture One-style layers,
AI masks and AI Remove work in the Library *and* the Editor, without TIFF round-trips, with settings
and metadata kept re-editable, and with a Camera Raw Filter that has the same tools.

## 0. Decisions

* **Modules, not "Edit in…":** the title bar switches **Library | Develop | Compositing** (⌘⌥1 / ⌘⌥2 / ⌘⌥3), as Lightroom's module picker does. Develop → Compositing carries the photo across as a Develop layer; Compositing → Develop goes to the active Develop layer's photo; double-clicking a Develop layer goes to Develop. *(Shipped: module switch, Develop layers, live follow on return from Develop.)*
* **Keymaps per module:** Library and Develop keep Lightroom Classic's keys, Compositing keeps Photoshop's; only the module switch is global.
* **Develop layers follow the Library** (live link): coming back from Develop re-renders every Develop layer of that photo, one undo step per document. When Develop changed the photo's size (crop, rotation, perspective), a document that is still just the photo takes the new canvas size in that step; one with compositing work keeps the photo as it was and says so. The layer stores the settings too, so a document opened without the Library still renders.
* **darktable: port, don't track.** We do **not** vendor darktable or pull its updates automatically: it is C/GTK/OpenCL built around its own pipeline API, so its code can't be merged into our Rust code mechanically. Porting stays the default: each algorithm is ported to Rust with its upstream path and commit recorded in `docs/PORTS.md`; `cargo xtask upstream-check` lists upstream commits that touched those files since the recorded commit, so improvements are reviewed and re-ported deliberately. Since Rust became the base rather than the only language (2026-11-30), depending on a darktable C library is now an option when it is clearly better, recorded in `docs/native-deps.toml` (see `docs/DEVELOPMENT.md#native-dependencies`).
* **Film negatives:** darktable's negadoctor, ported (Develop › Negative).
* **Quick selections:** Subject, Background (BiRefNet lite, on ONNX Runtime) and Sky with Water, Foliage, Mountain and Building (EoMT-S, MIT, 96 MB, on ONNX Runtime, its outline traced by SAM 2.1 when installed) run with no AI server, in Compositing (Select › Subject / Sky) and the Library's masks.

## 1. What we have today (audit)

| Area | Today | Problem |
|---|---|---|
| Develop engine | LightCraft `lc-pipeline::render(RgbFrame linear Rec.2020, SourceInfo, &DevelopSettings)`: pure, cached by stage (`render_cached`), GPU path in `lc-gpu`, a non-raw entry (`lc-engine/src/files.rs` `to_working`) | Good. RGB only (no alpha); crop/geometry change the frame |
| Editor's Camera Raw Filter | A **second, simpler engine** (`pc-algo/src/camera_raw.rs`) on sRGB pixels: basic, curves, HSL, grading, detail, effects | No masks, optics, geometry, point colour, profiles; results differ from the Library |
| Local adjustments | `DevelopSettings.masks`, each with `LocalAdjustments` (a **subset**: temp/tint, light, texture/clarity/dehaze, hue/sat, sharpness, noise, moiré, defringe, colour overlay) | No curve, HSL, grading, point colour per mask; not Capture One-style |
| AI masks in the Library | On-device models on ONNX Runtime, downloaded on first use: Subject and Background (BiRefNet lite), Sky and Landscape (EoMT-S), Object (SAM 2.1), People's parts (SAM 3), Depth (Depth Anything V2). The Masking panel follows Greycard's layout: New Mask, then one Add Shape menu | Masks made with a model store their selection in the edit, so renders need no model |
| Removal in the Library | Clone / Heal / Remove (classical), dust finder, red eye | No AI Remove (that is editor-only, via li-ai / ComfyUI) |
| Library → Editor | `photo.editExternal` renders a **16-bit TIFF** `-Edit.tif`, stacks it; `editOriginal` opens a JPEG directly but **without** its develop settings | TIFF copies; develop is baked in; raw opened in the editor gets default settings and **loses EXIF/XMP** |
| Editor → Library | The Library reads a PSD/TIFF's flattened composite only | Layers invisible; no develop on a composite |
| Smart objects | `SmartObject { source: Embedded/Linked, smart_filters: Vec<SmartFilter{command, params}>, cache }`; an embedded raw already decodes through LightCraft (default settings) | The building block we need — it just doesn't carry develop settings yet |
| Adjustment layers | Per-tile, per-pixel (CPU tiles and GPU kernels) | A full develop (clarity, NR, masks, spots need neighbourhoods) can't be a plain adjustment layer |

## 2. What the others do (research summary)

* **Capture One:** layers = settings + one mask (brush, magic brush, gradients, AI subject/background/people, luma range) + opacity; most tools work on a layer (not vignette, B&W, grain, crop/lens/geometry). Heal/clone layers. No generative removal. Hand-off to Photoshop renders a TIFF/PSD; layers never survive either way.
* **Lightroom 15:** AI masks Subject, Sky, Background, Objects, People (parts), Landscape; masks hold a subset of tools (now incl. a curve and point colour). Remove = generative (cloud) / content-aware / heal / clone, plus Distraction Removal (people, reflections, dust). Heavy AI results live in an `.acr` sidecar beside the XMP — **no TIFF**. *Open as Smart Object in Photoshop* embeds the raw + settings; double-click reopens Camera Raw.
* **Photoshop:** Camera Raw Filter = same UI minus raw-only tools (no crop, no Denoise / Super Resolution); used as a re-editable **smart filter**; "stamp visible → smart object → Camera Raw" is the common whole-stack workflow. Since 2026 some ACR controls (Light, Clarity & Dehaze, Color & Vibrance, Grain) exist as adjustment layers — testers find them weaker than raw processing.
* **Affinity Photo 2 / Pixelmator Pro / ON1 / Luminar:** a **RAW layer** in the layer stack that stays re-developable (Affinity: embedded or linked). Retouching *on* that layer is the weak spot (Pixelmator: destructive; Photoshop: rasterise trap) — retouch goes in layers above.
* **Open source:** darktable (GPL-3; any module maskable; best scene-referred algorithms; SAM 2.1 object masks refined with dense CRF + guided filter and vectorised), ART / RawTherapee (GPL-3; best demosaic and capture sharpening; ART's external/linked masks), vkdt (BSD-2; GPU local laplacian, OIDN denoise, wavelet highlights), RapidRAW (Rust + wgpu, Lightroom-like masks that each hold most sliders, AI subject/sky/depth, LaMa remove — **AGPL-3.0: reference only, don't copy**). PhotoFlow (every tool a layer) is the closest "layered raw editor" but abandoned. None of the open-source editors has a raw smart object: that would be ours.

## 3. Recommendation

### 3.1 One develop engine everywhere

`lc-pipeline` becomes the only develop engine: Library Develop, Develop layers in the Editor, and **Filter › Camera Raw Filter…** all render through it and share one Develop UI (the Library's panels, reused as a workspace/dialog in the Editor). Each input declares capabilities:

* **Scene-referred source** (raw, or a linear DNG): every tool.
* **Rendered pixels** (a JPEG, a layer, a composite): raw-only tools are hidden (demosaic, raw NR on mosaic data, highlight reconstruction from clipped channels, camera profiles/calibration that need a camera matrix) — exactly Adobe's split.

`pc-algo::camera_raw` is retired; its Photoshop descriptor mapping (`pc-io/src/camera_raw_map.rs`) is kept so PSDs from Photoshop still open with their Camera Raw smart filters (mapped onto `DevelopSettings`).

### 3.2 Sequential Develop adjustment layers

Layers use the existing `DevelopSettings.masks` list. Each `Mask` contains source-coordinate
components, visibility, opacity (0–100), imported Lightroom `adjust`, and sparse `LayerTools`
(14 optional sections, including Skin Tone). The JSON format and defaults are unchanged.
Vignette, Grain and B&W remain Background-only in the UI; historical layer values still load.
Geometry, lens/camera profiles, demosaic, capture sharpening and RAW reconstruction belong to
Background.

The original is at the bottom. Background finishes all its scene and finish tools, then each
visible layer applies its **whole tool set to the finished result below it**, in stored list
order (the order shown in the Develop layer bar). Each layer blends once:

```text
out_0 = Background(source)
out_k = out_(k-1) + (Tools_k(out_(k-1)) - out_(k-1)) * coverage_k * amount_k * opacity_k
output = OutputTransform(out_top)
```

The stack holds floating-point, **display-referred linear Rec.2020**. Background establishes
the developed look; calling it scene-linear after a camera tone curve would be misleading.
There is no output gamut conversion, display transfer, clipping or quantization between layers.
Exposure multiplies the current image by `2^EV` (two +0.5 EV Filled layers equal one +1 EV layer).
Layer contrast changes log slope about linear 0.18, without repeating Background's camera tone
map. WB adapts relative to Background's effective white. Highlights/Shadows/Whites/Blacks
operate on the current developed luminance (Whites targets +0.5..+2.5 EV around grey,
Blacks targets -6..-3 EV); layer Highlights is a tonal adjustment and cannot
reconstruct lost RAW sensor channels. Clarity/Texture/Structure, dehaze, NR, sharpening and
Skin Tone build their spatial fields from this layer's input. The layer's mask reads that input
too, except Color Range: it compares the photo's colours before the primary stage, under the
Background's exposure and tone, which are the colours its picker samples. HSL/mixer and grading use the
existing UCS22 implementations; Point Color uses OkLCh. Curves act on encoded working colour,
return to linear, and extend their tails beyond 0–1 so intermediate over-white exposure can be
recovered by later layers. Output-space conversion, proofing and encoding occur once at the end.

Imported `Mask.adjust` values keep their established behavior in Background, including summed
local exposure and their existing processing order. They are neither migrated nor applied twice.
New `tools` values use sequential stacking even when a mask also has imported `adjust` values.
A render without layers takes the plain CPU/GPU develop path bit-for-bit, pinned by the pipeline
golden hashes. Layers change appearance by design.

CPU and GPU cache completed prefixes per view/output size. A top-layer edit reuses Background
and all lower layers; a mask/opacity/order edit invalidates the changed suffix. Background edits
invalidate every prefix. Filled masks use scalar coverage and allocate no alpha plane. Exposure-
only layers skip all spatial preparation. Uncovered pixels skip exposure and blend arithmetic;
neighborhood filters retain full input context to avoid boundary artifacts. The existing bounded
rayon compute pool is used, with no thread pool per layer. GPU results remain on the device until
the final readback, with existing short band submissions on slow hardware. Retained stack state
is capped at 512 MiB per output size (two sizes per view); previews retain all prefixes, while
large exports can evict older prefixes. One current image remains retained even if it exceeds
the cap. Eviction changes performance only, never the rendering rule.

The existing layer bar, reused tool sections, opacity/mask controls, copy/paste/presets/sync and
undo/redo drive the stack. Reordering must change pixels for noncommuting tools, and undo must
restore the earlier displayed image, including when caches are warm.

### 3.3 AI masks and AI Remove in the Library (and the same in the Editor)

* **One segmentation service** (`li-seg` grows into it), used by both modes:
  * The models run on ONNX Runtime, which ships with the app ([ADR 0007](adr/0007-onnx-runtime-shipped.md)); each is downloaded on first use and works offline after.
  * Subject and Background: BiRefNet lite → replaces the Library's heuristics; refined with the existing guided filter (`lc-pipeline/src/local.rs` `guided`).
  * Sky, Water, Foliage, Mountain and Building: EoMT-S, its outline traced by SAM 2.1 when installed; the classical sky detector stays for documents made before.
  * Objects: SAM 2.1 (Apache-2.0); darktable's refinement idea (CRF + guided filter, optional vectorisation to an editable path).
  * People and their parts, and Describe: SAM 3.
  * Editor commands `select.subject` and `select.sky` call the same service; the Library's mask components and the Editor's selections then agree pixel for pixel.
* **AI Remove in Develop** (Lightroom's Remove tool): modes **Remove (AI)** · Content-Aware · Heal · Clone, brushed or from a mask/selection.
  * The host passes the editor's AI service into the Library (a `Services.ai_remove` callback, like `open_with`), so `lc-*` doesn't depend on ComfyUI; engines are the ones on the AI Remove tool (FLUX.2 Klein, or cloud with the user's key). Offline option: LaMa (Apache-2.0) via ONNX as a fast local engine, later.
  * **Generated pixels are stored, not baked:** a patch store beside the catalog (`<library>/Patches/<hash>.png`, 16-bit where possible; like Lightroom's `.acr`/`lrcat-data`) referenced from the layer (`Remove { patch, bbox, seed, engine, source_hash }`). Applied at the spot stage in scene-linear. If something upstream that moves pixels changes (crop/geometry, lens), the patch is marked stale and the layer offers **Regenerate**.
  * **Built (October 2026):** the Remove panel has modes **AI** · Remove (content-aware) · Heal · Clone; AI removals are brushed, lassoed or take a develop layer's area (`spot.add {mode:"ai", points|polygon|mask, engine?, seed?}`). They are spots (`SpotMode::Ai`, with `polygon`, `mask` and `patch: AiPatch {key, source, rect, engine, seed, geometry}`, all left out of the JSON when empty, so older settings hash as before). A background job (`lightcraft_engine::enhance`) samples the uncropped, lens-corrected photo around the stroke at full size, shows it to the host's engine through an exactly reversible 8-bit view (white balance, a gain putting the 99th percentile below white, Rec.2020 → sRGB) and stores the decoded patch, linear RGBA, in a content-addressed store `<library>/Patches/remove/<key>.lip` (key = photo content + stroke + engine + seed + geometry; deflated √-encoded u16, no TIFF). The pipeline composites it first in `lin_cpu`, before white balance (`lc-pipeline/src/patches.rs`), so every develop change applies to it. The engine reaches Compositing's engines through an `AiHost` on the session (`apps/local-image/src/develop_ai.rs`; a session field rather than `Services`, so commands, the CLI and tests use it), and `lc-*` stays free of `li-ai`/`pc-*`. One undo step per result ("AI Remove", "Regenerate"); AI spots can't be moved or reshaped (only faded, regenerated, deleted); copy/paste, sync, presets and Auto Sync leave them behind (`presets::strip_photo_bound`), and a render never applies a patch made from another photo. A patch made under another geometry is shown as stale (Regenerate); a missing one renders as if absent.

### 3.4 No more TIFF copies: the Develop layer (a raw smart object)

**Library → Editor** (Photo › Edit in Local Image, ⌘E-style; replaces the TIFF path for our own editor):

1. The editor opens a new document whose **Background is a Develop layer**: a `SmartObject` whose source is the original file (**Linked** to the library photo by path + photo id by default; **Embedded** on request or when saving portable PSDs) and whose new `develop: DevelopSettings` is applied *at source decode* — so a raw stays raw (full highlight recovery, white balance, lens correction).
2. EXIF/XMP/IPTC come with it: the file's own, with the Library's title, caption, copyright, creator, keywords and location written over them in the document's XMP. The saved Edit's catalog entry inherits that text where the file has none of its own. Export As still starts with Metadata: None, since All embeds the place names too.
3. Retouch, AI Remove, compositing all happen in **layers above** (the Develop layer is never rasterised; a pixel tool aimed at it offers "Work on a new layer above" — the Photoshop rasterise trap avoided).
4. **Double-click the Develop layer** → the Develop workspace opens on that layer (same panels, layers, AI masks). Change it and the layer re-renders; layers above stay put.
5. The saved document (`.pcraft`, or PSD/layered TIFF) is added to the Library **stacked with its original** as an *Edit*. Its thumbnail is the composite.

**Settings stay re-editable and metadata stays:** the Develop layer's settings are the source of truth for that document (stored in the layer, and mirrored as `lc:settings` XMP in the smart object). Editing the original photo in the Library later does not silently change an existing composite (like a virtual copy); the layer shows "The Library's edit of this photo is newer · Update / Keep". Built so far: a document with retouching keeps its layer and shows a text-only notice ("The Library's edit of ‹name› is newer"); opening Develop from that document and coming back takes the newer edit. The edit made in a Develop session entered from the document, and any edit for a document that is still only its Develop layer, applies on return as before. The Update / Keep buttons are not built. In PSD the smart object is written with its source + our XMP so Photoshop sees a raw smart object, and `crs:` values are written for the subset Camera Raw understands.

**Editor → Library with a layered document** (your "flatten or merge visible" idea, made non-destructive):

* Choosing **Develop** (or switching to Library Develop) on a layered document offers:
  * **Develop the composite (live)** — *default*: the visible layers are grouped into a smart object (contents stay editable layers) with a **Develop smart filter** on it. Change a layer inside and the develop re-applies; double-click the filter to re-develop. No pixels frozen, nothing flattened.
  * **Merge Visible to a new Develop layer** — a stamped copy (fast, frozen) when the stack is heavy.
  * **Flatten** — only on explicit request.
* Coming back from Library Develop to compositing needs no warning in the live case: the develop *is* a smart filter/Develop layer that stays editable in the Layers panel. Only the "merge visible" choice gets the note "Your develop settings apply to a merged copy; changes to the layers below won't show until you merge again."
* **Layer viewer in the Library:** for a layered document in Develop, a collapsible Layers list (visibility, which layer develop targets, open in Editor). Hidden for single-layer photos.

**Built:**
* **PSD:** a Develop layer is written as the smart object it is (source embedded, as for any
  smart object) with its develop as the existing Camera Raw Filter smart filter at the bottom of
  its stack (`filter.develop` → Photoshop's Camera Raw Filter, §3.5), carrying our private
  `localImage` record `{"command":"developLayer","settings","photo"}`; the importer takes that
  filter out of the stack and restores the layer's link (Photoshop's edits to the filter apply over
  our settings). Glue only: `smart_map::{develop_layer_filter, resolve_develop_layers}`.
* **Layers list:** Develop (Edit panel) and Library (Info) show a read-only Layers section for
  PSD/PSB, layered TIFF and `.pcraft` photos with more than one layer or a Develop layer:
  thumbnail, name, visibility, blend mode, opacity, Develop layers with the photo they follow
  (click: go to it), the note that Develop edits the merged image, and **Open in Compositing**
  (the host's editor via `Services.open_with`; an already open document comes forward; back in
  Develop the existing Composite → Develop prompt applies). The host reads the layers
  (`apps/local-image/src/doc_layers.rs`, `Services.doc_layers`), so `lc-*` crates never depend
  on `pc-*`; they are read on a worker thread once per file version.

### 3.5 Camera Raw Filter parity (Filter menu, Photoshop-style) — *shipped*

* **Filter › Camera Raw Filter…** (⇧⌘A) is `filter.develop`: the Library's engine
  (`lc-pipeline::render`, `SourceInfo::default()`) on the layer. `photocraft_io::develop_filter`
  converts the layer from the document's profile (matrix/TRC analytically — sRGB, Adobe RGB,
  ProPhoto, Display P3, linear; others through the CMS) to linear Rec.2020, develops at full size
  and converts back; **alpha is copied unchanged**, 8/16/32-bit and Grayscale work. Colours
  outside Rec.2020 (saturated ProPhoto) or above white keep the part outside it, so unchanged
  settings change nothing (identity is skipped outright; the full path is within 1/255).
* **Tools a filter can't use are off** (`develop_filter::sanitize`): crop, Geometry/Upright,
  orientation, lens profile, camera calibration, Enhance (Raw Details, Super
  Resolution). The Negative conversion, masks, point colour, spots, red eye, manual optics,
  profiles and presets stay.
* **Plain layer → smart filter**: the menu asks "Convert to Smart Object to keep it editable?"
  (default Convert; Apply Destructively edits the pixels inside the selection). On a smart object
  it is a re-editable smart filter `SmartFilter{command:"filter.develop", params: DevelopSettings
  JSON}` (the selection becomes the filter mask; blend/opacity like other smart filters);
  `filter.develop {…, index}` replaces a filter's settings. Convert + filter is one history step.
  On a Develop layer it goes to Develop on its photo (every tool, raw data).
* **The editing UI is the real Develop module.** Compositing hands the host a request (the
  layer's pixels in linear Rec.2020, the settings, a name); the host opens them as an *ephemeral
  photo* (`lc-engine/src/ephemeral.rs`: a temporary 16-bit Rec.2020 TIFF in
  `<config>/cache/camera-raw`, in memory only — never journaled, snapshotted or given a sidecar,
  deleted when the session ends and at startup), shows Develop with the banner "Camera Raw
  Filter · ‹layer› — Cancel / OK" (↩ / Esc), hides the Library's chrome and Library-only
  shortcuts, and hides the Calibration panel, Crop and the lens-profile switch. OK hands the
  settings back and runs `filter.develop` (one history step); Cancel changes nothing. The
  module switch waits until OK or Cancel. The old `filter.cameraRaw` (the earlier, simpler engine) keeps working for
  existing documents; without the Library (`LOCAL_IMAGE_NO_LIBRARY`) its dialog edits a
  `filter.develop` instead (its controls mapped onto the settings, previews from the same engine).
* **PSD**: a `filter.develop` is written as Photoshop's Camera Raw Filter (the settings Camera Raw
  understands, patched into Photoshop's own descriptor when the filter came from Photoshop), plus,
  when the settings hold more (masks, profiles, B&W, point colour…), the full settings in a
  private `localImage` key of the filter item, which Photoshop ignores and our importer reads
  back (unless Photoshop changed the descriptor since: its values then apply over ours). Photoshop
  Camera Raw filters open as `filter.develop`; our own `filter.cameraRaw` ones stay what they were.
* **Composite → Develop**: switching from Compositing to Develop on a document with no Develop
  layer asks **Develop the composite (live)** (`develop.composite {mode:"live"}`: the visible
  layers grouped into a smart object, contents still editable, with the filter), **Merge visible to
  a new layer and develop** (`mode:"stamp"`), or **Just switch**; "Don't ask again" is kept in the
  preferences (`develop.compositeChoice`). Coming back needs no warning.
* Optionally later: cheap per-pixel develop adjustment layers (Light, Color & Vibrance) like
  Photoshop 2026, for live tweaks over a stack; a cache of the developed smart filter (each
  refresh renders the full pipeline on the CPU).

## 4. Toolset additions (from darktable / RawTherapee / ART / vkdt)

LightCraft already has: AHD/PPG/bilinear/X-Trans demosaic, clip-aware highlight reconstruction, guided-filter local tone, dehaze (dark channel), NR, spots/heal, Upright, HDR/pano merge, SAM 3 masks.

| Priority | Tool | Reference (licence) |
|---|---|---|
| P1 | AI masks Subject/Sky/Background (real models), mask refine | li-seg BiRefNet lite, EoMT-S and SAM 2.1 on ONNX Runtime (ADR 0007); darktable refinement (GPL-3) |
| P1 | AI Remove in Develop + patch store (*built*, §3.3) | li-ai engines; LaMa ONNX later (Apache-2.0) |
| P1 | Develop layers holding the full toolset | Capture One model, darktable blending |
| P2 | RCD + AMaZE + dual demosaic, capture sharpening (deconvolution, auto radius) (*built*, §4.1) | RawTherapee / ART (GPL-3) |
| P2 | Tone equalizer (EIGF) driving highlights/shadows/whites/blacks (*built*, guided filter, §4.1) | darktable (GPL-3), vkdt `llap` (BSD-2) |
| P2 | Highlight reconstruction: inpaint-opposed / segmentation (*built*, §4.1) | darktable (GPL-3) |
| P2 | Lens profiles (lensfun-format reader in Rust; database CC-BY-SA) (*built*, `lensfun` crate, §4.1) | darktable lens, ART lensexif |
| P2 | Colour calibration (CAT + colour checker), colour balance rgb, colour equalizer (*CAT + gamut compression built*, §4.1) | darktable (GPL-3) |
| P3 | Diffuse or sharpen, contrast & texture (5.8), haze removal upgrade (*diffuse or sharpen deferred*, §4.1) | darktable (GPL-3) |
| P3 | Negative conversion, film simulation, focus stacking (*negative built; film looks built as profiles*, §4.1) | darktable negadoctor, vkdt (BSD-2) |
| P3 | Depth masks (Depth Anything V2-Small, Apache-2.0; not Base/Large) (*built*, MiDaS small fallback, §4.1) | — |

All ports keep their copyright notices under `licenses/`. RapidRAW (AGPL-3.0) is a design reference only.

### 4.1 Toolset upgrades — *built* (2026-10-09)

Every tool is off by default, or at the behaviour photos had before. A new settings section is left
out of the JSON while it is at its defaults, so older settings and catalogues serialize, hash and
render bit-identically. Golden hashes guard this:

* `lc-pipeline` `tests_toolset`: 14 renders of settings that predate the tools;
* `lc-engine` `tests_toolset`: the raw loader at a binned, a bilinear and a full size.

Ports are listed in `docs/PORTS.md`, with notices in `licenses/darktable-NOTICE.md`,
`licenses/rawtherapee-NOTICE.md`, `licenses/lensfun-NOTICE.md` and `licenses/model-system-NOTICE.md`.

* **Raw processing** (`DevelopSettings.raw`, raw files only; Detail copy group):
  * Demosaic: Automatic (RCD, or Dual RCD + VNG4 on noisy mosaics; also used for HDR merges) / AHD / **RCD** / **Dual (RCD + VNG4)** / **VNG4** /
    **AMaZE** / **Dual (AMaZE + VNG4)** / PPG / Bilinear. The saved `dualRcd`
    (RCD + bilinear) decoder and mask are unchanged and appear in the menu only when selected.
    New keys are `vng4`, `amaze`, `dualRcdVng`, `dualAmazeVng`.
    AMaZE and the new duals are Bayer-only; X-Trans keeps its existing decoder.
    Standalone VNG4 runs all 64 gradient terms. New duals use upstream's four-colour
    VNG-linear pass and two median colour-smoothing passes; their mask includes the
    exact upstream 9x9 disc Gaussian and exponential approximation.
  * Highlights: Reconstruct / **Inpaint Opposed** / **Segmentation** / Clip. Inpaint
    Opposed is the default (`RawProcessing::default`), and a missing `raw` section reads as
    it; only a stored `"highlights": "reconstruct"` keeps Reconstruct. The decoder's base
    options (`RawOptions::default`, used with the Raw section off and for every photo that
    isn't a raw) stay Reconstruct.
    Every mode reads clipping from the sensor and runs before opcode list 3
    (`lightcraft_raw::highlight::Highlights`). Clip, Inpaint Opposed (darktable's CFA
    variant) and `segmentation` run on normalized CFA after opcode lists 1/2, before
    demosaic; Reconstruct runs after demosaic on the channels a 3×3 clip mask of the
    mosaic flags (a pixel is clipped in every channel only when its own sample is).
    Fully clipped cores: Reconstruct continues the surrounding ring, fading to neutral;
    Opposed and Segmentation get a neutral pass on those pixels only. Binned previews use
    the block maxima; for Opposed and Segmentation, Bayer previews reduce each of the four
    CFA phases separately, preserving clipped maxima, before reconstruction with scaled
    morphology. X-Trans reconstructs its full CFA before binning. RGB/monochrome raws use
    opposed as fallback.
  * Highlights are rebuilt, and the mosaic is demosaiced, white balanced with the
    multipliers of the photo's own white balance (`RawOptions::white`; the as-shot ones
    unless it sets another, and always for a camera without its own matrices), so a fully
    clipped area renders neutral at that white. Dual masks and Auto still read unbalanced
    data. Isolated hot or dead photosites are replaced first, at the as-shot white
    (`RawImage::suppress_hot_pixels`).
    The raw API implements all seven upstream recovery modes and noise; the Develop
    menu uses upstream defaults (combine 2, candidating 0.4, recovery off).
  * **Capture sharpening**: Richardson–Lucy with an automatic radius measured from the raw,
    corner boost and an ISO-based threshold.
  * Demosaic and highlights are applied when the file is decoded (`lc-engine` `files::RawOptions`).
    The decoded source is cached per option set (`DecodedSource::raw`). A white balance change
    decodes again; while it is dragged, draft renders use the source at the earlier white,
    which differs only in clipped highlights. AI Denoise and AI mask results are keyed without
    the white, so they survive a white balance change.
  * Capture sharpening is a *presource* stage on the decoded source (`lightcraft_pipeline::presource`,
    cached in `StageCache.pre`). It runs before the CPU and the GPU renders alike.
  * Binned previews scale the radius by `SourceInfo.sensor_scale`.
  * Quality/speed: AMaZE improves fine-detail PSNR on the supersampled zone plate and
    Siemens star; RCD has the highest PSNR on the colour-edge chart. On a Ryzen 7 9800X3D
    with eight workers, 24 MP RCD takes 57 ms, VNG4 353 ms, AMaZE 1288 ms; duals take
    634 / 1860 ms. Segmentation takes 1067 ms for 24 MP CFA alone. These are single
    synthetic release runs, not camera benchmarks. Preview-versus-full segmentation
    PSNR is 62.81 / 47.71 / 41.84 / 38.31 dB at bin factors 2 / 4 / 6 / 8;
    previews are approximations.
  * Raw decoding and CFA reconstruction run on CPU before both CPU and GPU rendering;
    these options do not change the shader boundary, and default renders match the render
    goldens. X-Trans capture sharpening uses the capture-radius row offset checked against
    the upstream reference suite.
* **Lens profiles** (`DevelopSettings.lens_db`, Optics; for cameras without embedded lens data).
  * The `lensfun` crate supplies the database, lookup and interpolation; it is used only in
    `lc-engine` (`lens_db`).
  * The pipeline evaluates the rescaled correction (`lensdb::LensCorrection`) as part of the
    geometry warp: distortion, TCA and vignetting, each with a strength.
  * Lens-database frames are not GPU-samplable (`Frame::gpu_samplable`), so the GPU renderer
    resamples their geometry on the CPU.
* **Tone equalizer** (`DevelopSettings.tone_eq`, Light group).
  * Nine zones from −8 to 0 EV, fitted by 8 Gaussians.
  * The mask is a guided filter of log2 of the RGB norm. It has size, refinement and
    exposure/contrast compensation controls, and a *Show Mask* overlay (`Overlay::ToneEqMask`).
  * It renders on the CPU (`tools_need_cpu`).
* **Colour calibration** (`DevelopSettings.color_cal`, Calibration group).
  * Adaptation from a standard, custom or White Balance illuminant to D65, with CAT16,
    Bradford (linear and non-linear) or XYZ.
  * Gamut compression in u′v′, and a clip of negatives.
  * Linear cases fold into the white-balance matrix and run on the GPU. The non-linear cases
    (non-linear Bradford, gamut > 0, clip) take the CPU path for the linear stage (`lin_needs_cpu`).
* **Film looks**: eight `lc.filmsim.*` profiles in the "Film Simulation" group. Each is a profile
  delta (calibration primaries, RGB-curve fades, grading wheels) on the existing profile mechanism.
  No vkdt code is used.
* **Depth masks**: a *Depth* mask component (`MaskShape::DepthRange` with a near→far band and
  smoothness).
  * The depth map comes from `li-seg` `Task::Depth`: Depth Anything V2 Small, falling back to
    MiDaS v2.1 small.
  * It is stored as distance (0 = near) in a `SegMask` and evaluated on the CPU.

**Deferred, with reasons:**

* **Diffuse or sharpen.** This is an iterative multi-scale anisotropic diffusion with tens of
  iterations of wavelet passes. It is far too slow on the CPU at interactive preview sizes without
  a GPU (WGSL) port, which is not planned yet.
* **EIGF mask in the tone equalizer.** The existing fast guided filter (on log luminance) is used.
  EIGF would be a second filter implementation for a similar mask.
* **Colour checker calibration, colour balance rgb, colour equalizer.** Not approved for porting
  yet.

**Follow-ups:**

* Tone equalizer as a develop-layer tool (`LayerTools`).
* WGSL ports of the tone equalizer, the non-linear colour calibration and lens-database sampling,
  so they stop falling back to the CPU.
* `lensDb.*` commands for MCP and scripting (detect, search, pick).
* Depth masks in the Camera Raw Filter.
* `pc-io` develop layers decoding with the photo's raw options (`files::load_bytes_with`).

## 5. Plan

1. **Develop layer** — `SmartObject.develop`, raw/JPEG source decoded through `lc-pipeline` with the layer's settings; Library → Editor opens a Develop-layer document (linked), metadata carried; double-click opens Develop on the layer; saves to `.pcraft`/PSD; stacked back into the Library. *Retires the TIFF path for our own editor.*
2. **One engine for Camera Raw Filter** — `filter.develop` smart filter, edited in the Develop module through a host session; composite → develop (live smart object / merge visible). *(Shipped, §3.5.)*
3. **Develop layers** — `DevelopSettings.layers`, migration from masks, per-stage blending, layer UI. *(Built on the masks, §3.2.)*
4. **AI in develop** — unified segmentation service; AI Remove with the patch store.
5. **Toolset upgrades** — the P2/P3 table.

Each step ships with tests against the mock ComfyUI and pipeline golden images, like the rest of V2.
