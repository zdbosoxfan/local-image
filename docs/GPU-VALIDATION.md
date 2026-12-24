# GPU render path on real hardware (Develop toolset, October 2026)

## Required hosted-CI and physical-hardware gates

Hosted Linux CI uses Vulkan numerical tests, including llvmpipe when physical hardware is
unavailable. This validates shader calculations, not physical GPU execution or performance.
Production continues to reject software adapters. The ordinary workspace suite and its CPU
quantile regression remain required; no crate is excluded to accommodate hosted runners.

The named Linux CI step runs this explicit Vulkan conformance gate. It requires an adapter
and fails if none is available; software adapters are allowed and logged as such:

```sh
cargo test --locked -p lightcraft-gpu --lib \
  render::remaining_tests::haze_selection_numerical_vulkan_matches_sorted_quantile \
  -- --ignored --exact --nocapture --test-threads=1
```

The conformance gate and physical haze gate share all 24 original kernel comparisons against
the independent sorted-quantile oracle: the two short cases, three large sizes × five
distributions, and seven compacted brightness counts, with poisoned unused storage. They
differ only in adapter admission.

**All twenty-one physical gates below are required final acceptance on the exact release candidate.**
Their `ignore` attributes schedule them explicitly; they do not waive coverage. Hosted CI
success is insufficient for release acceptance. Run them serially on the approved RTX 5090
machine, using the existing isolated validation profile and persistent target/toolchain,
with other builds, GPU tests and inference idle. Preserve source manifests, commands and
adapter logs. Each command must report exactly one test passed, no skipped test, and no
unexpected fallback. Record RTX 5090, Vulkan and DiscreteGpu identity; do not infer hardware
from environment flags. These are numerical/correctness gates, not performance measurements.
The GPU gates share one adapter check (`li_testkit::gpu`): a hardware Vulkan adapter (Metal on
macOS), discrete before integrated, never a software one. `LI_GPU_TEST_ADAPTER` makes them
insist on one card by name.

```sh
export LC_REQUIRE_GPU=1 LOCAL_IMAGE_REQUIRE_GPU=1 LIGHTCRAFT_GPU=1 LI_GPU_TEST_ADAPTER="RTX 5090"
export LOCAL_IMAGE_GPU_BACKEND=vulkan WGPU_BACKEND=vulkan
export CARGO_BUILD_JOBS=4 RUST_TEST_THREADS=1

cargo +1.98.1 test --offline --frozen -p lightcraft-gpu --lib \
  render::remaining_tests::ds_finding_native_haze_selection_matches_sorted_quantile \
  -- --ignored --exact --nocapture --test-threads=1
cargo +1.98.1 test --offline --frozen -p lightcraft-gpu --test denoise \
  denoiser_retains_its_device_across_context_release \
  -- --ignored --exact --nocapture --test-threads=1
cargo +1.98.1 test --offline --frozen -p lightcraft-gpu --test denoise \
  ai_denoise_gpu_convolves_tiles_past_one_dispatch_dimension \
  -- --ignored --exact --nocapture --test-threads=1
cargo +1.98.1 test --offline --frozen -p lightcraft-gpu --test denoise \
  ai_denoise_gpu_cancel_reads_as_a_cancelled_job \
  -- --ignored --exact --nocapture --test-threads=1
cargo +1.98.1 test --offline --frozen -p lightcraft-gpu --test denoise \
  ai_denoise_gpu_transpose_and_shuffle \
  -- --ignored --exact --nocapture --test-threads=1
cargo +1.98.1 test --offline --frozen -p lightcraft-gpu --test denoise \
  ai_denoise_gpu_conv_pool_skip_and_sigmoid \
  -- --ignored --exact --nocapture --test-threads=1
cargo +1.98.1 test --offline --frozen -p photocraft-gpu --test scaled_view \
  scaled_view_rtx5090_vulkan_mixed_masks_clips_effects_tiled_parity \
  -- --ignored --exact --nocapture --test-threads=1
```

The haze gate asserts a non-CPU adapter and acquires only a production device.
Invoking it without physical hardware must fail. The denoiser graph tests require no model
downloads. The separately existing `ai_denoise_real_models_match_tract_on_hardware` keeps its
original pinned-model prerequisite and opt-in schedule; it is not included by a broad
`--ignored` command here.

The other fourteen gates drive the full offscreen Photocraft app (real pointer input, live
view textures) against independent CPU oracles. Their harness asserts the shared adapter check
with Rgba32Float accumulation and f16 canvas support; a Mac's Metal adapter passes it, which is
useful for local checks but is not acceptance. Run
them in the same environment, one test per command:

```sh
for t in \
  scaled_full_app_rtx5090_parity_2_4_8x_hidpi_flip_and_warm_cache \
  scaled_full_app_actual_pan_zoom_pointer_events \
  scaled_full_app_node_drag_preview_release_and_cancel_rtx5090 \
  scaled_full_app_display_p3_and_float_hdr_texture_rtx5090 \
  scaled_compositor_reuses_pipelines_across_zoom_buckets \
  closed_secondary_views_release_scaled_resources_and_restore_budget \
  scaled_compositor_reuses_pipelines_across_viewport_aprons \
  scaled_projection_refusal_is_memoized_only_for_exact_source_and_view \
  scaled_pipeline_refusal_keeps_correct_cpu_rendering_without_repeated_construction \
  rotated_presentation_rtx5090_raster_proxy_and_live_move_keep_pixels_and_coverage \
  rotated_scaled_projection_covers_inverse_viewport_corners \
  rotated_shadow_rtx5090_preserves_interior_and_screen_down_light \
  rotate_view_full_app_rtx5090_pointer_angle_pixels_and_reset
do
  cargo +1.98.1 test --offline --frozen -p photocraft-ui-egui --lib "gpu_canvas::view_tests::$t" \
    -- --ignored --exact --nocapture --test-threads=1 || break
done
cargo +1.98.1 test --offline --frozen -p photocraft-ui-egui --lib \
  direct_select::tests::node_full_app_gpu_drag_preview_release_escape_pixels_rtx5090 \
  -- --ignored --exact --nocapture --test-threads=1
```

The same module holds one release acceptance benchmark, outside the twenty-one gates: on a
6000x4000 document with 500 shapes, the warm median frame while dragging a node must stay under
16 ms. It refuses to run in a debug build. Run it on the same machine before a release
candidate ships:

```sh
cargo +1.98.1 test --offline --frozen --release -p photocraft-ui-egui --lib \
  gpu_canvas::view_tests::scaled_release_6000x4000_500_shapes_node_pointer_frames_rtx5090 \
  -- --ignored --exact --nocapture --test-threads=1
```

The editor's tool-icon gate uploads the SVG tool icons through egui-wgpu at 1x and 2x, switches
icon styles and clicks the real tool buttons. Run it in the same environment:

```sh
cargo +1.98.1 test --offline --frozen -p photocraft-ui-egui --lib \
  tool_icon_tests::gpu_tool_icons_upload_and_switch_styles_on_hardware \
  -- --ignored --exact --nocapture --test-threads=1
```

## Linux PDF-raster containment gates

The system PDF renderer (`apps/local-image/src/services/pdf_raster.rs`: Poppler in a per-job
systemd scope and a private bubblewrap namespace, with no unconfined retry) is covered only by
the two ignored tests below. Hosted CI has no systemd user session or namespace entitlement, so
run them on a Linux desktop with a systemd user session, bubblewrap, prlimit, ldd and Poppler
(`pdfinfo`, `pdftoppm`) before a release candidate ships. Each command must report exactly one
test passed.

```sh
cargo test --locked -p local-image --bin local-image \
  services::pdf_raster::tests::pdf_raster_linux_runtime_geometry_calculator_cancel_and_output_limit \
  -- --ignored --exact --nocapture --test-threads=1
cargo test --locked -p local-image --bin local-image \
  services::pdf_raster::tests::pdf_raster_parent_crash_reaps_namespace_descendants \
  -- --ignored --exact --nocapture --test-threads=1
```

The first checks page geometry and pixels against independent oracles, cancellation and the
output cap. The second kills the process that started a contained job and checks that every
process in its scope exits; it starts `pdf_raster_owned_crash_child` itself, so do not run that
child alone.

## Raw corpus DNG gates

Convert to DNG and DNG export on a real camera raw are covered only by the two ignored tests
below. They need `corpus/raw/nef-nikon-d5100-uncompressed.nef`, the Nikon D5100 uncompressed
NEF from raw.pixls.us (CC0), which is not in the repository; `LIGHTCRAFT_CORPUS` overrides the
corpus root. Without the file each test fails. Run them before a release candidate ships; each
command must report exactly one test passed.

```sh
cargo test --locked -p lightcraft-engine --lib tests_xmp::convert_raw_to_dng \
  -- --ignored --exact
cargo test --locked -p lightcraft-engine --lib tests_xmp::dng_export_compression_choices \
  -- --ignored --exact
```

## Library and Develop app gates

These ignored `lightcraft-ui-egui` tests drive the whole headless app on a physical GPU and fail
without one. Run them serially on the RTX 5090 machine with the environment of the physical gates
above before a release candidate ships; each command must report exactly one test passed. The
layer-drag gate also needs `LC_DEVELOP_A_RAW` (a raw of at least 45 MP) and asserts a 16.7 ms UI
frame; the AI Denoise gate needs `LOCAL_IMAGE_DENOISE_RAW` (a raw) and `LOCAL_IMAGE_DENOISE_MODELS`
(the model cache). On macOS they accept a hardware Metal adapter.

```sh
cargo test --locked -p lightcraft-ui-egui --lib \
  tests_develop_a::develop_a_layer_drag_interactive_gpu_budget \
  -- --ignored --exact --nocapture --test-threads=1
cargo test --locked -p lightcraft-ui-egui --lib \
  tests_develop_a::develop_gpu_pressure_recovery_slider_remains_responsive \
  -- --ignored --exact --nocapture --test-threads=1
cargo test --locked -p lightcraft-ui-egui --lib \
  library_safety_tests::safety_proof_sheet_gpu_quality_and_interactive_timing \
  -- --ignored --exact --nocapture --test-threads=1
cargo test --locked -p lightcraft-ui-egui --lib \
  tests_masking::dsfix_gpu_stack_preserves_background_range_overlay \
  -- --ignored --exact --nocapture --test-threads=1
cargo test --locked -p lightcraft-ui-egui --lib \
  tests_ai::ai_denoise_real_app_preview_and_strength_latency \
  -- --ignored --exact --nocapture --test-threads=1
```

Three tests in the ordinary `-p lightcraft-ui-egui` run also need an adapter and fail without one:
`tool_icon_tests::library_shutdown_waits_for_kernel_warm_up_even_without_a_photo`,
`render::thumbnail_tests::full_size_renders_take_their_turn_on_the_gpu` and
`tests_slider_speed::develop_slider_gpu_step_timings`.

Two editor and app tests need a hardware adapter and fail without one. The hardware job of `nightly.yml`
runs them:

```sh
cargo test --locked -p photocraft-ui-egui --lib \
  canvas::tests::gpu_display_luts_are_per_display -- --ignored --exact --test-threads=1
cargo test --locked -p local-image --bin local-image \
  library_host::tests::roundtrip_gpu_grid_loupe_and_save_shortcut_show_the_edited_pixels \
  -- --ignored --exact --test-threads=1
```

The macOS display-profile reader asks NSScreen through `osascript`, so it needs a login session
with a display, not a headless runner. Run it by hand on a Mac when `monitor_profile.rs` changes:

```sh
cargo test --locked -p local-image --bin local-image \
  monitor_profile::tests::detected_displays_parse -- --ignored --exact
```

## Tone equalizer diagnostic dump (not a gate)

`native_toneeq_extreme_fixture_dump` renders the extreme-tone fixture of
`native_toneeq_extreme_depth_mask_fixture_matches` and prints the final differences, inputs,
bin decisions and intermediate float words, including the (333, 52) pixel of the 5090
follow-up below. It still fails on GPU errors or a host-stage fallback but skips the LSB
limits, so it is not acceptance. Run it by hand on the machine that shows a tone-guidance
mismatch:

```sh
cargo test --locked -p lightcraft-gpu --lib \
  render::remaining_tests::native_toneeq_extreme_fixture_dump \
  -- --ignored --exact --nocapture --test-threads=1
```

## Live Qwen Image 2.1 cutout

`live_qwen_21_cuts_out_a_photo` cuts out one photo on the memory-capped test ComfyUI. Hosted CI has
neither the server nor the model. Set the variables as in `docs/MODEL-SETUP.md#live-test`, then run
it by hand when the cutout graph, the picture sizes or the retry limits change:

```sh
cargo test --locked -p li-ai --test live_models live_qwen_21_cuts_out_a_photo \
  -- --ignored --exact --nocapture
```

## Opt-in sample-file tests (not GPU)

These tests need sample folders or external tools that are not in the repository, so they
are `#[ignore]`. Two `lc-meta` reference tests fail with a message when run without their
variable. Run them by hand when the metadata readers change:

```sh
LOCAL_IMAGE_OWNER_SHOTS=<session root> cargo test --locked -p lightcraft-meta --lib \
  sony_dji_owner_tests::sony_dji_owner_metadata_matches_exiftool_reference_and_export -- --ignored --exact
LOCAL_IMAGE_SONY_METADATA_CC0=<folder> cargo test --locked -p lightcraft-meta --lib \
  sony_cc0_metadata_tests::sony_metadata_cc0_reference_across_body_generations -- --ignored --exact
```

The `pc-trace` reference regeneration harness runs vtracer 1.0.0-alpha.4, potrace 1.16 and
Inkscape 1.4.4 from PATH and refuses any other version. Run it by hand to regenerate the
external-tracer references:

```sh
cargo test --locked -p pc-trace --test it \
  regenerate::regenerate_competitor_references -- --ignored --exact
```

The ONNX Runtime comparison needs an ONNX Runtime library and the official mask models, neither
in the repository. Run it by hand on each platform's providers (Core ML on a Mac, CUDA on Linux)
when `crates/li-seg/src/ort.rs` or a mask model changes (`docs/DEVELOPMENT.md`, ONNX Runtime):

```sh
LOCAL_IMAGE_ORT_DYLIB=<libonnxruntime> LI_SEG_TEST_MODELS=<models folder> cargo test --locked -p li-seg --lib \
  tests::onnx_runtime_masks_match_tract -- --ignored --exact --nocapture
```

The masking models run on ONNX Runtime only, so their real-model checks need the library and the
models too: BiRefNet lite finding a subject, EoMT-S finding a sky and no water, and SAM 2.1
picking an object from a click and a box (`LI_SEG_TEST_MODELS`: a models folder holding each
file, SAM 2.1 in its `segmentation/`). The Photocraft cutout timing runs Remove Background three
times in the real app on a photo of your own and prints the seconds. Run them by hand when a
masking model or `crates/li-seg/src/ort.rs` changes:

```sh
LOCAL_IMAGE_ORT_DYLIB=<libonnxruntime> LI_SEG_TEST_MODELS=<models folder> cargo test --locked -p li-seg --lib \
  tests::birefnet::birefnet_finds_a_centred_subject_on_onnx_runtime -- --ignored --exact --nocapture
LOCAL_IMAGE_ORT_DYLIB=<libonnxruntime> LI_SEG_TEST_MODELS=<models folder> cargo test --locked -p li-seg --lib \
  tests::scene_model_finds_the_sky -- --ignored --exact --nocapture
LOCAL_IMAGE_ORT_DYLIB=<libonnxruntime> LI_SEG_TEST_MODELS=<models folder> cargo test --locked -p photocraft-engine --lib \
  smartselect_cmds::tests::sam_picks_the_disc_from_a_click_and_a_box -- --ignored --exact --nocapture
LOCAL_IMAGE_ORT_DYLIB=<libonnxruntime> LOCAL_IMAGE_SEG_MODELS=<models folder> BGREMOVE_PHOTO=<photo> cargo test --locked \
  -p photocraft-ui-egui --lib background_ui::tests::background_ui_real_app_timing -- --ignored --exact --nocapture
```

The Depth Anything V2 Small check needs that model in `LI_SEG_TEST_MODELS` and fails with a
message without it. Run it by hand when the depth model or its pre- or post-processing changes:

```sh
LI_SEG_TEST_MODELS=<models folder> cargo test --locked -p li-seg --lib \
  tests::depth_model_finds_the_near_ground -- --ignored --exact
```

The colour chart report scores a real ColorChecker 24 raw in CIEDE2000 after the whole raw
path. The raw never enters the repository; the grid is the chart's outer corners in pixels of
the full-size developed image. Run it by hand when camera colour or the default tone changes:

```sh
LOCAL_IMAGE_CHART_RAW=<chart raw> LOCAL_IMAGE_CHART_GRID=x0,y0,x1,y1 cargo test --locked -p lightcraft-engine \
  --test coverage colour_chart::own_chart_raw_de2000 -- --ignored --exact --nocapture
```

## Historical hardware results

The develop GPU renderer (`lightcraft-gpu`) and the compositing GPU renderer (`photocraft-gpu`)
were written in a container without a GPU adapter, where every GPU test skipped itself. This
records their first run on a real GPU, the tests added for the §4.1 toolset
([DEVELOP-DESIGN.md](DEVELOP-DESIGN.md)), the bugs found and what still needs a human eye.

## Machine

- NVIDIA GeForce RTX 5090, **Vulkan**, driver NVIDIA 615.71.09 (wgpu picks it as the
  high-performance adapter). Also present: AMD Radeon 610M (RADV, Mesa 26.2.3) and llvmpipe, not
  used by the renderer.
- AMD Ryzen 7 9800X3D (16 threads), Fedora 44, Rust 1.98.1.

The GPU tests print the adapter (`toolset.rs`); no test skipped.

## Tests

| Suite | Result |
| --- | --- |
| `lightcraft-gpu` unit tests | 10 passed, 1 ignored (`bench_kernels`) |
| `lightcraft-gpu` `equivalence.rs` (incl. layer opacity, masks, overlays, output spaces) | 10 passed, worst max 1 LSB (2 LSB on the point-colour overlay) |
| `lightcraft-gpu` `fallback.rs` (incl. `layers_need_cpu`, new absurd-size case) | 3 passed |
| `lightcraft-gpu` `memory.rs` | 1 passed |
| `lightcraft-gpu` `it/toolset.rs` (new) | 12 passed, 1 ignored (`bench_toolset_24mp`); 187 comparisons, all max ≤ 1 LSB |
| `photocraft-gpu` | 45 passed (after the Normal-blend fix below) |
| `lightcraft-engine` (incl. new `tests_gpu.rs`, golden hashes) | all passed |
| `lightcraft-pipeline` (golden hashes `tests_toolset`, `tests_layers`) | all passed, CPU output unchanged |

New GPU ↔ CPU equivalence coverage (`lc-gpu/tests/it/toolset.rs`, bounds as `equivalence.rs`):

- **Lens profiles** (lens database): poly3 / poly5 / ptlens distortion, linear and poly3 TCA,
  vignetting, off-centre axis; each part and all together at 0 %, 100 %, 200 %; with crop,
  straighten, flips, orientations, perspective + constrain crop, manual CA, edits and a mask;
  strength changes on a cached view. The original RTX run resampled geometry on the CPU;
  the native GPU warp now evaluates these models (RTX rerun described below).
- **Tone equalizer (historical initial run)**: `render` returned `None` with the reason; the Show Mask overlay
  (`Overlay::ToneEqMask`) falls back too, even with every zone at 0, and draws a grey mask that
  follows the image; with the section off the GPU renders again.
- **Colour calibration**: CAT16 / linear Bradford / XYZ × six illuminants with gamut 0 and clip off
  (GPU, folded into the WB matrix) on raw and rendered sources; non-linear Bradford, gamut > 0,
  clip and the defaults (CPU linear stage, then GPU); with WB, edits and a saturated scene;
  switching between the two paths on a cached view.
- **Capture sharpening**: several radius / threshold / iterations / corner-boost values, a binned
  preview, a rendered source; on one cached view each change (radius, threshold, iterations, corner
  boost, off, on) invalidates the sharpened source and downstream stages (cached == fresh within
  the CPU bounds), and going back to the first values gives the first image. The original RTX
  run used CPU capture; the new native GPU implementation is awaiting the rerun described below.
- **Depth masks**: three bands, combined with an inverted linear, opacity, inverted mask, rotation
  + crop, and the mask overlay.
- **Film looks**: all eight `lc.filmsim.*` profiles at 50 / 100 / 200 % on a raw and a rendered
  scene, with edits, and in Display P3 — GPU render vs CPU export.
- **AI Remove**: a stub patch (gradient, soft alpha) at 100 % / 40 % opacity, with a
  heal spot, edits and geometry, added / removed on a cached view, a missing patch.

Through the engine (`lightcraft-engine/src/tests_gpu.rs`, a view `RenderJob` with its stage cache):
raw options RCD / Dual / Opposed / Clip each decode again and render on the GPU, and switching back
to Default gives the original image bit for bit; a real lensfun-database lens at 0 / 100 / 200 %
with crop + rotation; AI Remove (mock engine) through the commands.

Real raw files (three Sony ILCE-1 ARW, 3744 × 5616, Tamron 35-150 f/2-2.8 found in the lens
database), rendered at 3333 × 5000 through the engine's job path: default, typical edit, lens
profile 100 % and 200 % + crop/rotate, tone equalizer, colour calibration linear and mixed, capture
sharpening, RCD + Opposed, Dual + Clip, two film looks — 36 of 36 within max 1 LSB of the CPU.

## Bugs found

1. **`photocraft-gpu` Normal blend rounded differently from the CPU** (`parity::adjustment_layers`
   failed: Hue/Saturation on an 8-bit document, 230 vs 229). `compose.wgsl` always used the general
   blend formula; the CPU (`psblend::composite`) has a Normal fast path. Equal in exact arithmetic,
   1 ulp apart in f32, which flipped the adjustment's 8-bit rounding at a pixel sitting on the
   boundary. Also the 8-bit quantize step used plain GPU division (255/255 → 0.99999994 on NVIDIA)
   where the CPU's is correctly rounded. Fix: the Normal fast path term for term, and one fma
   residual step in the quantize. CPU unchanged, tolerance unchanged.
2. **`lightcraft-gpu` size guard could overflow.** `render` checked `gpu.fits(w * h * 3)` with
   unchecked arithmetic; a request whose size overflows (e.g. `RenderRequest::fit(usize::MAX, …)`,
   since `fit` scales up) wrapped to a small number, passed, and the per-pixel stage then
   dispatched bands of rows indefinitely (the GPU busy, the render never returning). The app never
   asks for such sizes, but the guard is now checked and the request is refused as over the limit
   (`fallback::absurd_render_sizes_are_refused`, which hangs without the fix).
3. **Engine test isolation.** `tests_export::export_falls_back_to_the_cpu_when_gpu_work_is_lost`
   injects a fault that stops the GPU for the whole process; tests that need the GPU path now share
   a lock with it (`tests_gpu::gpu_state`).

## CPU fallbacks and timings at 24 MP

`cargo test --release -p lightcraft-gpu --test it toolset::bench_toolset_24mp -- --ignored --nocapture`, 6000 × 4000
full-size render of a synthetic scene with a typical edit on top, warm device:

| Tool | GPU path | CPU only | Renderer |
| --- | ---: | ---: | --- |
| typical edit | 109 ms | 673 ms | GPU |
| lens profile (database, historical CPU resample) | 315 ms | 796 ms | previous hybrid implementation |
| tone equalizer | — | 772 ms | CPU fallback |
| colour calibration, linear | 111 ms | 644 ms | GPU |
| colour calibration, gamut + clip | 320 ms | 703 ms | GPU + CPU linear stage |
| colour calibration, non-linear Bradford | 285 ms | 661 ms | GPU + CPU linear stage |
| capture sharpening (historical CPU presource) | 1155 ms | 1657 ms | previous hybrid implementation |
| depth mask | 302 ms | 699 ms | GPU + CPU mask shape |
| film look | 109 ms | 723 ms | GPU |
| AI Remove patch | 282 ms | 653 ms | GPU + CPU linear stage |
| develop layer tools (curve on a mask) | — | 695 ms | CPU fallback |

Lens profiles now run in the GPU geometry kernel; the historical 315 ms row does
not measure the native implementation. The before/after benchmark below and the
current full-render lens rows await RTX measurements.

On the real ARWs (18.7 MP output) the previous CPU capture stage took 1.4–3.5 s
(radius measured from the raw). Capture now runs on the device; these historical timings do
not measure the native GPU implementation.

### Remaining stages now ported

The October 9 remaining-stage revision below replaces the historical tone-equalizer,
layer-tools, calibration, depth and NR-statistics CPU paths. These older RTX timings
and test results are retained as the baseline; they do not measure the new kernels.

## Needs a human eye

Not automatable here (no display automation was used on the photos):

- In Develop on a real raw, toggle each tool above on and off and drag its sliders: watch for
  flicker, a frame of the previous state after toggling (stale view), or a brief colour jump when a
  tool switches the render between GPU and CPU (tone equalizer, layer tools).
- Compare the Develop view with **File › Export** for film looks, colour calibration and a lens
  profile (the tests show ≤ 1 LSB, so any visible difference is a display/colour-management issue).
- A develop layer whose mask uses several tools (curve + colour + vignette), with opacity changes:
  smoothness of the CPU fallback while dragging.
- Raw options: switching Demosaic / Highlights shows a re-decode; check the progress feedback and
  that the view never shows the old decode after the switch.
- Tone equalizer *Show Mask* overlay in the UI.

## Detail tools (2026-10-09; RTX validation pending)

`lc-gpu/tests/it/toolset.rs` adds four tests for pixel-scale log USM/halo clamping,
Alt Masking preview, Y0U0V0 wavelet NR's six sliders, RGB-guided dark-channel dehaze
with both signs, and cached slider/sensor-scale changes. Odd dimensions, HDR values,
strong colour edges, full size and two preview sizes are covered. Each comparison
requires mean absolute error <0.5 LSB and maximum <=3 LSB. The no-adapter sandbox
skips device execution; all WGSL modules are parsed and validated by Naga regardless.

The ignored `bench_toolset_24mp` includes independent sharpening, wavelet NR and
Dehaze rows. `LC_DETAIL_BENCH_ONLY=1` selects them; CPU rows run without an adapter.
GPU NR executes VST, EAW, reduction, soft-threshold synthesis and recombination.
In that earlier revision, image noise estimation and reduced band statistics ran on the host; the remaining-stage revision below removes those readbacks. The earlier GPU haze revision used host ambient-light selection, then native morphology, cropped Kahan boxes,
covariance solves and reconstruction. If its 9-channel covariance buffer exceeds
the storage-buffer limit, only haze preparation runs on the CPU inside the GPU render.

## Primary sliders (2026-10-09; native revision)

LI Tone Highlights/Shadows, Whites/Blacks, LLF Clarity modes, sensor-pixel
Texture/Structure, UCS22 colour balance/equalizer/B&W, Skin Tone and layer CAT
now use native WGSL compute passes. The former full-image CPU primary readback,
processing and upload are removed. Defaults and zero primary controls dispatch
no primary kernels, including colour picks/modes with neutral strengths.
Device caches retain amount-independent LI Tone response fields,
Clarity coefficients, detail bands, equalizer guidance and Skin Tone low fields.
Cached slider timings are included in the 24 MP bench; cache memory is counted.

The CPU reference algorithms, all seven upstream fixture sets, pixel goldens and
equivalence bounds remain unchanged in this performance revision. Shader parsing
and validation run without an adapter. Test-only CPU Vulkan execution also checks
native filter numerics, HDR renders, odd preview resampling, clipping, layers,
cache edits, skin movement and zero dispatches; production rejects software adapters.
This does not measure RTX performance or replace hardware equivalence testing.

`equivalence.rs` still covers Highlights/Shadows cold and cached, clipping metadata, preview/full
sizes, all Clarity modes, Texture/Structure, grading + mixer, Skin Tone, layers
and the tone-equalizer overlay (now native; see below). Mean <0.5 LSB and max <=3 LSB are unchanged.
`toolset.rs` retains the original 6000×4000 rows and adds primary identity and
cached single-slider drags. `LC_PRIMARY_BENCH_ONLY=1` includes typical edit too.
Targets for the RTX 5090 release run: typical <=~200 ms, primary increment <=~100 ms,
cached single-tool drags well below 100 ms. Hardware results remain pending.

The slider revision left the separate Tone Equalizer, layer finish tools and NR/dehaze
statistics on the CPU. The remaining-stage revision below ports these stages.

## Native capture sharpening (2026-10-09; RTX validation pending)

Capture is no longer a CPU stage inside GPU renders. `lc-gpu/src/capture.rs` and
`wgsl/capture.wgsl` run luminance, the black/clipped exclusion and 21-pixel variance
mask, corner-boost kernel indices, Richardson–Lucy and the final RGB gain on the
uploaded source before geometry. The 256 quarter Gaussian kernels (25 KiB) are
generated once on the host in exactly the reference's f32 order. Their disc
truncation makes them non-separable; both 5x5 and 9x9 convolution use the actual
Gaussian taps, including at small sigma. A shared-memory tile includes the 4px halo.

The mask's sigma-2 blur reuses `blur.wgsl` box kernels with whole-row horizontal
sums and 32-row vertical bands to match the CPU's addition order. RL accumulates
taps in the CPU's row-major order. Radial distance uses WGSL sqrt in place of Rust
hypot; device exp/log/division and multiply-add contraction can differ by ulps.
A residual correction on division protects the sigma-index truncation boundary.
The CPU reference and its output goldens are unchanged.

The per-view device cache keeps the original upload and the last sharpened source,
keyed by source identity and all resolved capture parameters. Sampled, linear and
spatial stages also include that capture key. Other tools and output-size changes
reuse capture; radius/threshold/iterations/corner boost and sensor metadata changes
rebuild it. Device memory accounting and cache clearing include both source buffers.
Source-dependent pupil/automatic Upright analyses read back the GPU-sharpened
source. Lens-database geometry consumes it directly on the device. If capture's full
source exceeds the device buffer limit, the renderer returns `None` with a limit
reason for the ordinary CPU fallback; it does not run hidden CPU capture inside a
successful GPU render.

Adapter-independent tests compare the f32 WGSL transcription's mask and output
with the CPU at 1/2/8/50 iterations and its estimate with the independent upstream
RL fixture (4096 samples). Device tests inspect luminance, mask, kernel indices,
ratio and estimate after each iteration, exercise cache reuse/invalidation and
source-limit refusal. `toolset.rs` requires mean |delta| <0.5 LSB and max <=3 LSB
for parameter sweeps, binned previews, odd/tiny dimensions, HDR/black/negative
border pixels, cached edits and lens geometry. No adapter is available in the
sandbox, so device numerical comparisons and timings still need the RTX 5090.

`bench_capture_sharpening_24mp` measures a fresh capture render, a cached exposure
edit and a radius change that preserves the upload, plus CPU ms at 6000x4000.
`bench_toolset_24mp` retains its capture row and now reports it as GPU.

## Native lens-database geometry (2026-10-09; RTX validation pending)

Lens profiles are no longer a CPU pixel stage inside GPU renders. The existing
`geom.wgsl::sample_warp` evaluates lensfun poly3/poly5/ptlens distortion, linear
and poly3 TCA, and PA vignetting. Parameters come from the same `Warp::lensdb`
map as the CPU, including its already reoriented optical centre and pixel-centre
normalisation. The order is inverse perspective, manual distortion, embedded
warp if present, database distortion and TCA, then manual CA. The database
replaces the embedded profile under the existing `set_lensdb` rules. Gain is
evaluated at the final green source position and multiplies manual/embedded
vignetting; PA retains the reference's nonpositive/near-zero denominator guard
and strength exponent.

Positions and gains use f32 on the GPU. Distortion coefficients and linear TCA
scales incorporate their strengths in f64 on the host before packing. WGSL
sqrt/pow/division and multiply-add contraction can differ from CPU f64 math.
The host still computes the exact reference f64 coverage bit for each output
pixel, using outward-rounded block intervals and per-pixel decisions near edges;
the shader never uses rounded f32 positions to classify blank canvas. Red and
blue sample independently, and gain uses green, like `Frame::sample`.

Zero strengths and numerically identity models use the ordinary copy/affine
sample plan with no coverage mask or lens dispatch. If unrelated tools require
a warp, inactive database models bypass their coordinate/gain calculations.
Profile and strength edits invalidate sampled stages through the existing
geometry key while retaining the uploaded/capture-sharpened source. The source
buffer size limit can still require host prefiltering/resampling, as for other
geometry; this is independent of whether a lens profile is present.

Adapter-independent tests check packed f32 models against the f64 reference at
24 MP, all eight optical-centre orientations, identity/zero-strength branches,
the PA denominator guard, and every coverage bit in edge-heavy frames. Device
tests verify the rounding boundary and source upload reuse. `toolset.rs` adds 96
border comparisons with strong barrel/pincushion poly3/poly5/ptlens, an
off-centre axis, TCA at 200%, all eight orientations, native size and Mitchell
prefiltered previews with crop/rotation/flips/perspective/manual corrections;
it also checks embedded-profile replacement and PA's guard. Every rendered
comparison requires mean absolute error <0.5 LSB and max <=3 LSB.

`render::lensdb_tests::bench_lensdb_geometry_24mp` directly measures the old
CPU resample + upload against the new source upload + GPU warp, plus the GPU
warp with an existing source upload, at 0/100/200%. It synchronizes device work
and reports the minimum of three timed repeats after warm-up. The ignored
`toolset::bench_toolset_24mp` retains the full lens render row (now GPU) and adds
a zero-strength row. No GPU adapter is available in this sandbox; device parity
and before/after timings remain for the RTX 5090.

### Lens database on the GPU — RTX 5090 validation (2026-10-09)

NVIDIA GeForce RTX 5090, Vulkan, driver 615.71.09. `lightcraft-gpu` + `lightcraft-pipeline`: 242 passed, 0 failed,
no device test skipped; every lens comparison within mean < 0.5 LSB, max ≤ 1 LSB.

| 24 MP geometry | Before: CPU resample + upload | After: upload + GPU warp | After: reused upload + warp |
| --- | ---: | ---: | ---: |
| lens 0% | 96.3 ms | 36.7 ms | 0.0 ms |
| lens 100% | 274.2 ms | 48.2 ms | 5.2 ms |
| lens 200% | 260.7 ms | 51.0 ms | 5.6 ms |

Full-render toolset bench (24 MP): lens profile (db) 276 ms on the GPU path vs 2894 ms CPU (was 315 ms hybrid).

## Remaining Develop stages (2026-10-09; RTX validation pending)

Tone Equalizer now computes compensated Euclidean luminance, two quantized linear
EIGF iterations and the final geometric blend on device, reusing the primary
Deriche/interpolation/bounds kernels. Its log mask is cached independently of zone
gain changes. The reference correction LUT is uploaded as metadata and interpolated
at the original finish-stage position, including local exposure and layer scene
changes. Show Mask uses a native posterization kernel and the existing overlay draw.

Layer tools now blend at the CPU reference's separate stages: layer NR before exposure;
dehaze/WB/exposure before local tone; radius-specific sharpening; layer contrast tone;
Point Color; vignette; working-space/channel curves and saturation refinement; encoded
grain. The existing primary layer kernels continue to handle their earlier tools.
The engine no longer declines layers just because they contain finish tools.

Wavelet NR's 4×4 image tiles, 2×2 high-pass samples, finite guards and quantile ranks
are evaluated on device. Exact radix selection yields each pooled median; a small device sort selects the
lower tile quartile. VST parameters and per-band BayesShrink thresholds remain on
device, with recursive sum reductions replacing image and band-statistic readbacks.
The CPU retains its original f64 accumulation; GPU reductions use f32 trees, covered
by the unchanged output tolerance.

Nonlinear Bradford, gamut compression and clipping now follow WB in a native kernel
using the reference's resolved matrices and constants. AI patches upload stored RGBA,
minify with premultiplied integer averaging where required, sample and blend on device
before WB. Missing patches remain no-ops. Depth masks upload decoded stored logits and
sample the same cell-centred grid, sigmoid and feathered band through the frame transform.

Dehaze airlight/depth statistics also stay on device so its benchmark row has no host
statistics stage. Its brightness samples retain the reference's reverse-first-half
ordering; device scratch preserves the same order-sensitive median-of-three selection.
The 5090 follow-up below replaces full-image scalar selection with parallel partitions;
haze preparation and reductions remain parallel and the prepared fields are cached.

`last_cpu_stages()` now reports the host stages actually executed on the current thread.
The toolset benchmark uses this diagnostic rather than classifying settings from obsolete
fallback predicates. Device-limit geometry/haze preparation, camera profiles, negative
conversion, defringe, non-AI spots, unsupported mask shapes and hidden-mask overlays retain
correct, explicitly reported host paths. Allocation/device failure, U16/F32 output and proof
fallbacks remain intact.

New comparisons cover tiny and odd sizes, HDR/negative/zero calibration input, extreme
Tone Equalizer settings, masks, neutral overlay, compensation/zone/cache changes, layer
order/opacity/inversion, independent layer NR/sharpening radii, curves/grain/vignettes,
patch minification and depth geometry. A 2053×2049 comparison crosses finish row bands.
All final-image comparisons retain mean <0.5 LSB and max ≤3 LSB. Naga validates every
module without hardware; test-only CPU Vulkan additionally exercises the new numerics.
Production rejects software adapters. No RTX latency or hardware-equivalence claim is
made here; `bench_toolset_24mp` and the device integration suites still need an RTX 5090
run (typical-edit target ≤~200 ms).

### 5090 follow-up: tone guidance precision and dehaze selection

An RTX 5090 run at `cad2cc4` (NVIDIA 615.71.09/Vulkan) found one extreme-tone
outlier test (max 25 LSB) and a 3354 ms dehaze regression. All benchmark rows were
GPU; typical edit was 257 ms under heavy machine load. The follow-up replaces
`floor(log2(value))` tone guidance with integer selection against CPU-rounded
power-bin boundaries. A controlled three-ULP shader-log precision probe reproduced
the 25-LSB failure at (333, 52); the fixed software path has no bin discrepancy.

Dehaze now uses stable parallel Hoare partitions and hierarchical prefix scans,
preserving the reference's tie/order behavior before a small remaining selection.
The RGB guide statistics are shared between both haze signs, reducing moment/box
filter channels from 26 to 17. Normal renders have no statistics readbacks.
Updated RTX timings, including the ≤300 ms dehaze target, are pending.

## Camera-profile tables (2026-12-01; NVIDIA/Vulkan validation pending)

A DCP's HueSatMap and LookTable no longer send the linear stage to the host. The
`profile_tables` kernel (`wgsl/linear.wgsl`) runs `local::ProfileStage` between the
white-balance matrix and colour calibration, with the same trilinear lookup, hue wrap,
sRGB value axis and highlight headroom as `li_color::profile::HsvTable`. The tables go
to the device as a storage buffer, not a filtered 3D texture, so the lookup matches the
CPU's arithmetic. An Exposure drag on a photo with a LookTable still re-keys the linear
stage (the table sees the exposed values), but it now re-runs on the device.

`native_camera_profile_tables_match` compares the kernel with the CPU stage on grey,
HDR, negative and near-red inputs, both value encodings and three exposure/baseline
pairs (within 2e-4). `dual_illuminant_wb_and_dcp_inside_gpu_render` keeps mean <0.5 LSB
and max ≤3 LSB (max 1 LSB on an Apple M4 Max, Metal) and fails if an exposure drag with a
DCP reports the host `linear stage`. The fitted camera look (`SourceInfo::source_hue_sat`)
still runs on the host.
