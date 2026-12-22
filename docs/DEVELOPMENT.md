# Build, test and package Local Image 2

Local Image 2 is one Rust workspace (edition 2024, Rust 1.98.1 toolchain) on `main`.
The earlier 0.7 Python/WebView implementation remains available in Git history.

## Prerequisites

* Rust 1.98.1 (`rustup toolchain install 1.98.1`) with `rustfmt` and `clippy`.
* Linux: the windowing and dialog libraries egui, winit and rfd need:
  ```sh
  sudo apt-get install libxkbcommon-dev libwayland-dev libx11-dev libxrandr-dev libxi-dev \
    libgl1-mesa-dev libgtk-3-dev mesa-vulkan-drivers
  ```
* macOS: Apple Silicon, macOS 13+, Apple command line tools (Metal kernels compile through the system runtime).
  See [MACOS.md](MACOS.md) for native packaging, Metal validation and remote generation.
* Windows: the MSVC toolchain (Visual Studio Build Tools) and the Windows SDK.
* [craft-fonts](https://github.com/storytold/craft-fonts) supplies Japanese, Simplified Chinese,
  Arabic and Thai fallback fonts. CI and release builds use commit
  `3d9ab3a132ed0eff457e424226a435a901da30d3`, with `CRAFT_FONTS_DIR` pointing at that checkout
  and `CRAFT_FONTS_REQUIRED=1`. Local builds may omit it, but then cannot prove those scripts render.
* Full SVG/PDF export tests require **Inkscape 1.4+** with `--app-id-tag`, and Poppler's
  **pdftoppm** on `PATH`. These are independent test renderers, not runtime app requirements.
  On Ubuntu use the [official stable Inkscape PPA](https://wiki.inkscape.org/wiki/Installing_Inkscape)
  if the distribution package is too old, then install `inkscape poppler-utils`.
  Experimental Windows test hosts can use Chocolatey [Inkscape 1.4.4](https://community.chocolatey.org/packages/inkscape)
  and [Poppler 26.7.0](https://community.chocolatey.org/packages/poppler/26.7.0).
  Set `LOCAL_IMAGE_INKSCAPE` to the executable when it is not on `PATH`; on Windows use
  `C:\Program Files\Inkscape\bin\inkscape.com`. Full nightly hosts must verify both tools before starting the workspace suite.

## Native dependencies

Rust is the base and the default (owner decision, 2026-11-30, replacing the earlier pure-Rust
rule). A non-Rust dependency (C/C++, assembly, a system library or one loaded at run time) is
allowed when it is clearly the better option, and only with an entry in
[`docs/native-deps.toml`](native-deps.toml) that records:

* **reason:** why it beats the Rust options, and who decided it and when;
* **licence:** the SPDX expression of the native code (it must also pass `deny.toml`);
* **platforms:** where it is compiled or loaded;
* **shipping:** how it is built or shipped: static, vendored, system or dynamic library;
* **fallback:** how the app behaves without it: a Cargo feature or a graceful fallback where
  reasonable, or why there is none.

`cargo xtask deps-native` enforces the list over the `cargo tree` of every platform: a crate
that is native itself (ring, openssl-sys, openssl-src, aws-lc-sys, aws-lc-rs) or that
build-depends on `cc`, `cmake` or `bindgen` must have an entry, and every
entry must have all five fields. An entry's `only-under` limits which dependents may pull the crate
in, and its `build-tools` (default `["cc"]`) lists the build tools it may build-depend on: an
approved crate that moves to `cmake` or `bindgen` fails until its entry is reviewed. The check
cannot see system libraries linked through `pkg-config` or `links`, or libraries opened at run
time; record those in the same file by hand.

### ONNX Runtime

ONNX Runtime is the app's runtime for its on-device models (`crates/li-seg/src/ort.rs`). The
packages ship it beside the executable; the masking models, LaMa and Greycard's raw denoise run on
it alone and are unavailable, with the reason, without it. Depth, Restore and custom models run on
it when it loads and on tract otherwise.
Nothing is linked: the library is opened the first time a model loads, from
`LOCAL_IMAGE_ORT_DYLIB` (a path; `off` turns it off), beside the executable
(`Contents/Frameworks` in the macOS bundle), or a system library directory (`/opt/homebrew/lib`,
`/usr/local/lib`, `/usr/lib64`, `/usr/lib`). On an x86-64 processor without the x86-64-v3
instructions the shipped build needs, the shipped library is left alone. Any release from 1.12
works; CUDA is used when the Linux library carries it, Core ML from 1.20 on (fixed-shape models,
GPU and CPU), then WebGPU when the library carries it, the CPU otherwise. A provider that fails a
model moves it to the CPU. On battery a model runs on one thread, as on tract; one opened on mains
power is opened again with one thread at its next run on battery, and back.
`LOCAL_IMAGE_SEG_THREADS` sets tract's threads only. The log says which library loaded and how long
each model took on which provider. CLIP and the face models stay on tract, and RawNIND and NIND
denoise on the GPU path.

`python3 scripts/ort_runtime.py` puts the library a package would ship into `target/debug` and
`target/release` (or the directories named), where the app, its tests and examples find it; run it
once after a clone or a `cargo clean`. It fetches pyke's pinned static build of ONNX Runtime 1.28.0
(with WebGPU and Dawn; with Core ML on Apple silicon; CPU only on ARM64 Linux) into
`target/ort-runtime/` and links it with the host's C++ toolchain (`c++`, or `link.exe` from a
Visual Studio x64 developer prompt); the Linux archive needs glibc 2.38 or newer. `cargo xtask
package` runs it for the release build.

Tests find the library as the app does, so on a machine with one installed the li-seg, li-ai and
app tests run their models on it; `LOCAL_IMAGE_ORT_DYLIB=off` keeps depth, Restore and custom
models on tract and makes the masking models, LaMa and the Greycard denoise refuse. The li-seg
tests of tract's own behaviour (plans per shape, a cancel check per stage, thread counts) build
their models on tract either way. The ignored `onnx_runtime_masks_match_tract` test (listed in `docs/GPU-VALIDATION.md`) compares the
two runtimes on every provider (BiRefNet lite and any other official mask model in
`LI_SEG_TEST_MODELS`, within 1/255):

```sh
LOCAL_IMAGE_ORT_DYLIB=/path/to/libonnxruntime.dylib LI_SEG_TEST_MODELS=/path/to/models \
  cargo test -p li-seg --lib --locked -- --ignored onnx_runtime_masks_match_tract --nocapture
```

## Crypto provider exception

TLS uses rustls with the ring provider because the pure-Rust rustls-rustcrypto provider carried
unfixed RustSec advisories. Under the 2026-10-25 TLS security decision, ring (`Apache-2.0 AND ISC`)
is the C/assembly dependency added for TLS, and only under rustls (directly or via
rustls-webpki). Its entry in `docs/native-deps.toml` enforces this with
`only-under = ["rustls", "rustls-webpki"]`.

## Build and run

```sh
cargo run --release -p local-image                 # the app
cargo run --release -p local-image -- photo.jpg    # open files
cargo run --release -p local-image-cli -- --help   # headless: convert, info, run, batch, MCP
cargo build --release -p local-image --features heif   # with HEIC/HEIF support
```

Generative workflows can use a local or remote [ComfyUI](https://github.com/comfyanonymous/ComfyUI)
server, configured in **Edit › Preferences › Local AI…**, or an optional cloud provider with
your own credentials. Native selection, tagging and other on-device tools use separately
downloaded models; native RAW and RGB AI denoise require a supported GPU. Core editing
does not require an AI server. See [MACOS.md](MACOS.md) for backend requirements.

## Layout

```
apps/local-image       the desktop app (window, services, raw import, Library mode host, branding)
apps/local-image-cli   the command line (a library the app also links: packages ship one executable,
                       and `local-image` started as `local-image-cli` runs the CLI)
crates/pc-*            the editor: document model, engine and commands, compositor, PSD, colour
                       management, paint, text, codecs, egui UI (from PhotoCraft)
crates/lc-*            raw development, pipeline, catalogue, export, Library UI (from LightCraft)
crates/li-ai           ComfyUI client, model families, detection, workflow builders, custom
                       workflows, presets, Model Browser data, verified downloads, mock server
crates/li-ai/families  one JSON profile per model family, plus index.json (versions)
crates/li-seg          the CPU segmentation model behind Quick selection and backgrounds
tools/updater          the upstream updater window (`cargo updater`)
```

## Tests

```sh
cargo +1.98.1 xtask test-fast    # portable PR lane (core, updates, upstream; name parts to run fewer), warm cache target: < 5 minutes
cargo +1.98.1 test --offline --workspace --no-fail-fast # nightly full lane
cargo test -p li-ai             # AI: graphs, detection, profiles, browser, every operation vs the mock
cargo test -p photocraft-engine -p photocraft-ui-egui --lib
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
```

During development, run focused regressions first (for example,
`cargo test -p photocraft-engine --lib prefs::tests`), then affected suites at a stable integration
boundary. Run the workspace suite and strict lint for the final candidate. Keep one Cargo build
lane per target directory, retain its cache, and avoid routine `cargo clean` or overlapping full
suites.
See [RELEASE.md](RELEASE.md) for the full nightly and mandatory hardware GPU lanes.

### The mock ComfyUI

`li-ai`'s tests run every AI operation against an in-process mock of ComfyUI's HTTP API that also
serves stand-ins for Hugging Face, Civitai, the ComfyUI-Manager list and the official workflow
templates (fixtures in `crates/li-ai/tests/fixtures/templates`). For demos and screenshots, run it
as a server and point a debug build of the app at it (model installs from the mock need
`LOCAL_IMAGE_TEST_DOWNLOAD_HOST`, which release builds ignore):

```sh
cargo run --release -p li-ai --example mock_comfy -- 8199 /tmp/li-models &
export LOCAL_IMAGE_COMFY=127.0.0.1:8199 LOCAL_IMAGE_TEST_DOWNLOAD_HOST=127.0.0.1:8199 \
  LOCAL_IMAGE_HF_BASE=http://127.0.0.1:8199/hf LOCAL_IMAGE_CIVITAI_BASE=http://127.0.0.1:8199/civitai \
  LOCAL_IMAGE_MANAGER_LIST=http://127.0.0.1:8199/manager/model-list.json \
  LOCAL_IMAGE_MODELS_DIR=/tmp/li-models LOCAL_IMAGE_DATA_DIR=/tmp/li-data
cargo run -p local-image
```

### Screenshots

The `snapshot` example renders the whole UI offscreen and saves a PNG; `--script` drives it with
control-protocol calls plus `sleep` and `click` steps:

```sh
cargo run -p photocraft-ui-egui --example snapshot -- --out browser.png --size 1440x900 --scale 1 \
  --script '[["ui.menu.invoke", {"id": "li.browseModels"}], ["sleep", {"ms": 1500}]]'
```

For synthetic Set Up Models states, build the `snapshot` example with `snapshot-fixtures` and
pass `--model-setup-scene ready-check` (or a scene listed in `model_setup/snapshots.rs`). This
uses the real window and shared widgets without a server or model renders; `ui.set` can select
`pro` or `studioLight` for the usual 1440x900 and 1024x700 comparisons.

## De-slop gate

Every pull request needs two checks, `.github/workflows/deslop.yml` and `deslop-review.yml`:

* **slop-check** runs `cargo xtask slop-check <base> <head>` on the lines the pull request adds
  since its merge base. It reads git objects only (no build, no network, no writes), so a reviewer
  may run it too. Blocking rules: agent litter (`wip/`, `scratch/`, `target/`, `*-REPORT-*.md`,
  logs outside `fixtures/`), a new top-level test binary, a Rust file over 1,500 lines growing by
  more than 20, `#[allow]`/`#[expect]` without `reason`, `todo!`/`unimplemented!`, a new
  `#[ignore]` that is not a physical GPU gate named in [GPU-VALIDATION.md](GPU-VALIDATION.md), and,
  in shipped code (not tests, examples, benches, build scripts or xtask), `dbg!`, `cfg!(test)` and
  `.unwrap()`; `print!`/`println!`/`eprintln!` in
  library code; `TODO`/`FIXME`/`XXX` without an issue number; process narration ("package 12",
  job ids, "as requested", "finding 3", `TEST-CHANGED`); two or more lines of commented-out code;
  divider comments; and tests with an empty body or a tautological assertion. Report-only leads
  (`.expect`, `let _ =`, sleeps, placeholder wording, tolerance edits, fewer tests) are printed for
  the reviewer and do not fail the check. Each rule prints the policy it comes from. Test code is
  `tests/`, `tests.rs`, `tests_*.rs`, `*_tests.rs`, `#[cfg(test)]` items and files that only a
  test-only `mod` declares. A line identical to one the branch deletes counts as moved, not new.
* **deslop-review** passes only when the `deslop-reviewed` label was added after the head commit
  arrived (the latest of its committer date, its first workflow run and the last force push) and
  after a comment or review was posted. It runs when the label changes, so after a push
  the check is missing, and the merge blocked, until a fresh de-slop review is posted and the label
  is removed and added again.

Run the ratchet locally before asking for review:

```sh
cargo build --locked -p xtask
target/debug/xtask slop-check origin/main HEAD   # exit 1 on a blocking hit
```

`cargo xtask slop-check origin/main` works too once the workspace dependencies are fetched. Fix
every blocking hit; answer each report-only lead in the review with a fix or a one-line reason.

The checks block merging only while `main`'s branch protection requires the `slop-check` and
`deslop-review` status checks, next to ci.yml's `result`.

## Upstream updater

Nothing runs the upstream updater on a schedule: the owner starts it when he wants updates
(decided 2026-12-02). Three ways, all by hand:

* **The updater window**, `cargo updater` (on macOS, double-click `scripts/Local Image
  Updater.command` in Finder): previews what the next run would do, then runs it.
* **The preview alone**, `cargo xtask auto-port --preview [--json] [--repo R] [--limit N]`: each
  upstream commit past its review cutoff in [PORTS.md](PORTS.md), as the next run would leave it
  (updates cleanly, patched with our add-ons, needs manual review, not relevant, or waiting on
  another change) and the packages of ours it lands in. When an `auto-port/<repo>` branch the run
  would continue exists, it judges from that branch, after the ports waiting on it. It writes
  nothing to the tree, index, refs, ledger or PORTS.md; it keeps a cache in
  `target/upstream/preview/`.
* **The run**, `scripts/auto-port-run.sh CHECKOUT [--limit N] [--no-push]` in a checkout kept for
  it: fetches the upstreams, runs `cargo xtask auto-port`, then pushes each `auto-port/<repo>`
  branch and opens or updates its draft pull request (`--no-push` stops before that). Reports,
  as text and JSON, land in `CHECKOUT/target/upstream/auto-port-reports/`.

The window and the runner use `cargo`, or the command named by `LOCAL_IMAGE_CARGO` (a wrapper
such as a build gate); `CARGO` does not work for the window, since `cargo run` sets it.

In the window:

- **Updater checkout** is a checkout kept for the updater alone, `~/local-image-auto-port` unless
  you type another path. When it is missing, **Create it** adds it as a detached worktree of
  origin/main of the repository the window was built from. The path cannot change while a job
  runs.
- **Check for updates** drops what a stopped run left in that checkout (only when it is detached
  or on an `auto-port/*` branch), moves it to origin/main, downloads the locked crates, refreshes
  the upstream clones and runs the preview. The window shows how many changes each upstream has
  past its cutoff, which parts of our code they land on, and how each would be taken. Click a part
  or a category to filter the commit list; a commit's hash opens it on GitHub. The last check is
  kept in the checkout (`target/upstream/updater-preview.json`) and shown when the window opens.
- **Auto update** asks first, then runs the runner with `--limit N` (and `--no-push` when "Push
  and open draft pull requests" is off). Nothing is merged. The button is off while a job runs and
  when the checkout's disk has under 150 GB free. Cancel stops the run and every command it
  started (killing them after 10 seconds); the next Check or Auto update drops what it left half
  done. The **Last run** view reads the reports.

`cargo updater --preview FILE` opens on a saved preview instead of the checkout's last check.

`.github/workflows/upstream-check.yml` is started by hand too (Actions › Upstream check › Run
workflow) and runs on GitHub, so no workstation or app has to be up. It clones the upstreams
blob-less, runs `cargo xtask upstream-check`, `upstream-report`, `upstream-drift` and
`upstream-status`, and writes the result into the one issue titled **Upstream check** (created on
the first run, reopened if closed): per storytold upstream, the commits past its review cutoff,
counted as mapped (`cargo xtask port` can apply them), unmapped (a hand port), skipped paths only
or already ported, listing the oldest 30 to port; then auto-port's ledger counts and open items on
main, the borrowed sources' file rows with newer upstream commits, and the drift of the mapped
directories. The run fails when `upstream-check` does, and its `upstream-report` artifact keeps
the full text. Triage the commits, then move the cutoff with `cargo xtask upstream-reviewed <repo>
<sha>`.

## Model family profiles

A family is a JSON file in `crates/li-ai/families/` (schema in `crates/li-ai/src/family.rs`).
Derived families set `base` and override only what differs. To add or change one:

1. Edit or add the profile; bump its `version` and the matching entry in `index.json`.
2. `cargo test -p li-ai` checks every profile (files need a 64-hex SHA-256, a size, and a
   `.safetensors` or `.gguf` name) and builds every family's graphs against the mock.
3. Once merged to `main`, apps pick it up with **Model Browser › Update Model Profiles**.
   A profile with a newer `schema` than the released app reads is skipped by that app (it keeps
   its built-in copy), so publish schema-2 profiles to `main` only after the app release that
   reads them.

A model that ComfyUI ships an official template for needs no profile to run (see
[MODEL-SETUP.md](MODEL-SETUP.md)). A profile then adds polish: a `detect` block (tensor rules for
a new architecture; a block that claims a built-in architecture's tensors must name it in
`refines`), variants, LoRA rules and a `template` block (stems for renamed files, preferred
templates, value fixes by role such as `"edit.cfg": 3.5`, the negative prompt and fill method).
`families/runtime.json` holds the data model setup shares across models (equivalent files, VAE
latent channels, pinned mirrors, precision and GPU rules, custom-node packs, error patterns); bump
its `version` with each change. The template fixtures under
`crates/li-ai/tests/fixtures/comfy-0.42.5/` are refreshed with `cargo test -p li-ai --test
ai_fixtures -- --ignored` (see that test for its inputs) when a ComfyUI release changes templates.

## Packaging

Packaging is Rust too (`xtask/`, run through the `cargo xtask` alias):

* **macOS:** `cargo xtask package macos` creates an ARM64 `.app` and `.pkg` installer with
  HEIF enabled and SAM off, plus its checksum. See [MACOS.md](MACOS.md) for signing.
* **Linux:** `cargo xtask package linux` writes
  `dist/release/local-image-<version>-linux-<arch>.tar.gz` and its `.sha256` (app, CLI, README,
  licences and all referenced attribution texts). Run `cargo xtask attributions` after changing
  the curated credits, port records or dependency graph. From the unpacked folder, run
  `./local-image --install`: it copies the app to `~/.local/bin`,
  links `local-image-cli` to it and adds the menu entry. Use `sudo ./local-image --install --system`
  for `/usr/local`, `local-image --uninstall` to remove a user install, or
  `sudo /usr/local/bin/local-image --uninstall --system` to remove a system install.
* **Windows:** `cargo xtask package windows --arch x64` builds with a static CRT, checks the PE
  headers, and writes an MSI (WiX v5: `dotnet tool install -g wix`) and a portable zip
  (`portable.txt` keeps settings and AI data in `LocalImageData\` beside the exe). Both carry the
  README, licences and all referenced attribution texts, and both are signed when
  `WINDOWS_CERTIFICATE` or the Azure Trusted Signing variables are set (`cargo xtask sign`).
* `cargo xtask check-icons` checks the MSI's shortcut icons (ICE50) without building.
* `cargo xtask deps-native` rejects native-code crates across all platforms unless
  [`docs/native-deps.toml`](native-deps.toml) approves them (see
  [Native dependencies](#native-dependencies)); `ring` is approved only under `rustls` or
  `rustls-webpki` ([2026-10-25 TLS security decision](#crypto-provider-exception)). It also runs
  as an xtask unit test. HTTPS uses rustls
  with ring's C/assembly crypto (set per agent in `crates/li-ai/src/tls.rs`), and blake3 uses
  its `pure` feature.

The version comes from `[workspace.package] version` in the root `Cargo.toml`.
