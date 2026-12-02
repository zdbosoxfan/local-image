# On-device AI Remove

`li-ai::catalog::Catalog` exposes on-device descriptors by borrowing
`li-seg::MODELS`. The manager and LaMa service resolve the default through that
catalog; the runner accepts that descriptor. `download_seg_files` is the only
installer for this model.

Preferences → AI → On-device Tools → AI Remove downloads big-LaMa (209 MB) and
verifies its pinned size and SHA-256. Manage offers the shared remove/download
controls. It runs on ONNX Runtime (on the GPU where ONNX Runtime has one, never Core ML);
no ComfyUI, Python or internet connection is needed after installation. Without ONNX
Runtime, AI Remove says so instead of running. The model lives in the AI model folder's
`segmentation/big-lama-dynamic-fp32.onnx`.

Compositing and Develop offer **Automatic**, **On-device · LaMa** and FLUX.2 Klein.
Automatic uses LaMa when the background poller reports ComfyUI disconnected, and
Klein when connected. Explicit engine selections persist; a saved `klein`
choice loads, and a saved `qwen-*` choice runs as Automatic. Missing LaMa does not submit
or discard a painted mask: the user can open On-device Tools and download it.
Painting, adding/subtracting and confirmation work as for every engine. Develop
keeps its patch store, opacity, regeneration, deletion, copy/sync and undo; the
editor keeps its separate repair layer and one-step undo. LaMa is deterministic,
so regenerate with the same mask/model has the same pixels (a new seed has no effect).

## Model and contract

The original [LaMa](https://github.com/advimman/lama) is Apache-2.0. The model is
Greycard's export (`tools/ai/lama_export.py`, published at
[jessolmstead/greycard-lama](https://huggingface.co/jessolmstead/greycard-lama)): the
big-lama generator with its Fourier transforms written as matrix products, LaMa's own
masking and compositing around it, the weights untouched. It replaced Carve's fixed 512
export. License and attribution: `licenses/lama-*` and the app's Attributions list.

- Revision: `935b224346521b6202d45d482b82a04b30d9c92d`.
- File: `big-lama-dynamic-fp32.onnx`, 209,024,270 bytes.
- SHA-256: `5f39f5e80b91596fd50f3227858c97912dabc0ffbd4796f21ca688529abb8771`.
- Inputs: float32 `image [1,3,H,W]` RGB in 0–1 and `mask [1,1,H,W]` (1 removes,
  0 keeps), H and W any multiples of 8 from 32.
- Output: float32 RGB `[1,3,H,W]` in 0–1: the answer inside the hole, the image outside.

UI readiness reads file metadata and whether ONNX Runtime loaded. Downloads use the shared
verified atomic publisher; inference workers check the hash and cache the session by file
path/size/modification stamp. Removing a model releases the cached session; a running job
keeps its own reference. Inference checks cancellation while the model runs, between holes
and while compositing; no partial patch is published. A shared inference lane bounds
concurrency and memory.

## Large photographs

Separate distant holes at empty bands at least 64 pixels wide; at most 32 holes, retaining
all remaining ones in a larger window. Each hole is filled at the photo's own pixels in a
window round its box (half its longer side each way, at least 32 and at most twice its
depth), grown to multiples of 8 inside the photo; a side that is no multiple of 8 is
mirrored out to one and cut back. A hole deeper than 64 pixels from its known edge is filled
at the scale that brings it to 64 and taken back up under the hole alone; a window over
1024 a side is filled in tiles overlapping by at least 64 and blended across the overlap. An
answer that changed the picture outside the hole is refused. Only the original coverage is
published; soft coverage is applied once by the patch/layer compositor. The window, depth,
scale and tiles are Greycard's (`crates/greycard-ai/src/fill.rs`, see `docs/PORTS.md`).
LaMa can blur/reinvent hidden lines or texture; the FLUX.2 Klein engine remains useful when
semantic reconstruction is needed.

## Reproduce

Use CC0 photos and keep inputs and outputs under `target/` or outside the repository.
`MODELS_DIR` is a models root holding `segmentation/big-lama-dynamic-fp32.onnx`, and
`LOCAL_IMAGE_ORT_DYLIB` names ONNX Runtime where it is not found by itself.

```sh
LOCAL_IMAGE_SEG_MODELS=MODELS_DIR \
  cargo +1.98.1 run --offline -p photocraft-engine --example lama_real -- IMAGE OUTPUT
LOCAL_IMAGE_SEG_MODELS=MODELS_DIR \
  cargo +1.98.1 test --offline -p photocraft-engine lama_real_rtx5090 -- --ignored --nocapture
cargo +1.98.1 test --offline -p photocraft-ui-egui lama_model_manager_rtx5090_screens -- --ignored
```

The Add/Subtract → Remove interaction follows
[Adobe's Lightroom Classic Remove help](https://helpx.adobe.com/ie/lightroom-classic/desktop/process-and-develop-photos/remove-tool.html).
All controls use the shared dropdown, buttons, model rows, tokens and Preferences shell.
