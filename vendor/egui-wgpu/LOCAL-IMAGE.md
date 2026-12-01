# egui-wgpu 0.36.2 display patch

Source: crates.io `egui-wgpu` 0.36.2, checksum
`5cef1f6d1bba40b09a4d0d62cb822b81030922cfbf65c5373398c3a3caafc5bd`.
Upstream: <https://github.com/emilk/egui/tree/0.36.2/crates/egui-wgpu>.
The upstream MIT / Apache-2.0 notices accompany this copy. No new unsafe code or dependencies.

Only `src/capture.rs`, `src/lib.rs` and `src/winit.rs` differ; `local-image.patch` is the exact
diff:

- `WgpuConfiguration::preferred_formats`, read by the private `framebuffer_format` in
  `RenderState::create`: choose the first requested format in actual surface capabilities.
  Empty/unsupported preferences retain upstream's selection.
- `SurfaceConfig::color_space`: propagate wgpu 30's standard-space surface tag at every configure,
  including resize and recreation. The default remains `Auto`.
- Disable `RendererOptions::dithering` on `Rgb10a2Unorm`, after negotiation (the upstream shader's
  noise has a fixed 8-bit amplitude). Keep the caller's setting on fallback surfaces.
- Screen capture reads `Rgb10a2Unorm` surfaces back, rounded to 8 bits per channel. Upstream
  (0.37.0 too) captures only `Rgba8Unorm`/`Bgra8Unorm` and silently drops other requests, so a
  screenshot of the 10-bit window never arrived.

Local Image requests `Rgb10a2Unorm`, unless `LOCAL_IMAGE_OUTPUT_DEPTH=8`, and requests Display P3
on macOS. `NativeOptions::dithering` stays enabled so negotiation can choose its correct value.
No HDR/fp16 surfaces are requested. The patch does not infer panel/scanout depth from client format.

Rebase: replace the copy with the next locked upstream crate, apply the three-file patch, review API
changes, and run this crate's `framebuffer_format_prefers_first_supported_requested_format` and
`rgb10a2_surface_texels_are_captured` tests plus `pc-ui-egui`'s
`display_output_hardware_10bit_and_dithered_8bit_readback` (needs a hardware GPU). Do not format
the entire vendored crate using the workspace's different rustfmt style. The normalized Cargo
manifest and `Cargo.toml.orig` are unchanged.
