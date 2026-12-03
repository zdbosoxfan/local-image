# 0007. ONNX Runtime ships with the app and is the only runtime for masking

- Status: Accepted (2026-12-02)
- Scope: on-device models in `crates/li-seg` (`src/ort.rs` and the models that open through it),
  the packages `cargo xtask package` builds, and `docs/native-deps.toml`

## Context

The on-device models ran on tract, a pure-Rust ONNX runtime on the CPU. On 2026-11-30 the owner
dropped the pure-Rust rule and approved ONNX Runtime as the first native dependency, loaded at run
time when installed, with tract as the fallback. Greycard's models for the subject, the sky and
landscape, clicked and boxed objects (SAM 2.1), people (SAM 3), AI Remove (LaMa) and raw denoise
run on ONNX Runtime; Greycard measured it on the GPU at 5 to 18 times its own CPU speed on shared
models. Tract was not measured on these exports.

The owner decided on 2026-12-02 that Greycard's masking models replace the app's own, and that
ONNX Runtime is the point: "replace our shittier models with the masking ones and the onnx thats
the point".

## Decision

1. **The packages ship ONNX Runtime.** `scripts/ort_runtime.py` links pyke's pinned static build
   (1.28.0, with WebGPU and Dawn; with Core ML on Apple silicon) and `cargo xtask package` puts it
   beside the executable on macOS (Apple silicon), Linux (x86-64 and ARM64) and Windows x64.
   Nothing is linked into the app: the library is opened the first time a model loads.
2. **Masking models run on ONNX Runtime alone.** Subject, Sky and Landscape, SAM 2.1, SAM 3, LaMa
   and the Greycard denoise tiers have no tract fallback. Without a library that loads, they are
   unavailable and say why; nothing panics.
3. **Other models keep tract as the fallback.** Depth, Restore and custom models run on ONNX
   Runtime when it loads and on tract otherwise; CLIP and the face models stay on tract.

## Alternatives considered

- **Tract fallback for every model.** Rejected: the owner asked for the replacement, not for the
  old models kept beside it, and the new exports were made for and tested on ONNX Runtime.
- **ONNX Runtime as an optional download.** Rejected: the masking tools would then be missing on a
  fresh install, which defeats the replacement.

## Consequences

- Platforms with no shipped library have no masking tools unless the user supplies one through
  `LOCAL_IMAGE_ORT_DYLIB` or a system package: Windows x86 and ARM64, Intel Macs, and x86-64
  processors without the x86-64-v3 instructions the shipped build needs.
- The Linux library needs glibc 2.38 or newer, so the Linux release job builds on Ubuntu 24.04 and
  that is the stated baseline. The macOS library's floor is 13.4 (Dawn's).
- The packages grow by the library, Dawn and, on Windows, the DirectX Shader Compiler and the
  Visual C++ runtime, and carry their notices (`licenses/onnxruntime-*`, `licenses/dawn-LICENSE`,
  `licenses/directx-shader-compiler-LICENSE.txt`).
- `docs/native-deps.toml` records the dependency, its platforms, how it ships and its fallback.

## Revisit when

- A pure-Rust runtime runs these exports at usable speed on the GPU.
- pyke stops publishing the static builds, or a supported platform gains or loses one.
