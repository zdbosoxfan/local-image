# AGENTS.md: rules for AI agents and contributors

Local Image 2 is a native Rust/egui desktop app for photo cataloguing, RAW development, layered
editing, vector design and AI, for Linux x86_64 and Apple Silicon macOS 13.4+. It merges PhotoCraft
(`crates/pc-*`, packages `photocraft-*`) and LightCraft (`crates/lc-*`, packages `lightcraft-*`) with
shared crates (`crates/li-*`). Setup, layout and test details are in
[docs/DEVELOPMENT.md](docs/DEVELOPMENT.md).

## 1. Working here

- **Package names differ from directory names.** `crates/pc-engine` is `photocraft-engine`,
  `crates/lc-engine` is `lightcraft-engine`, `apps/local-image` is `local-image`.
- **Build and test only the packages you touched:** `cargo clippy --locked -p <pkg> --all-targets -- -D warnings`
  and `cargo test --locked -p <pkg> <test name>`. While editing, run single tests by name; run each
  touched package's full tests once, when the change is finished. Toolchain: Rust 1.98.1.
- **One small change per branch, through a pull request.** One writer per set of files. Extra
  writers get their own git worktree.
- **Keep the disk lean.** One worktree's `target/` can pass 90 GB. Never copy or clone the repository
  to build it, never set `CARGO_TARGET_DIR` or `--target-dir`, don't build with under 150 GB free,
  and delete a branch's `target/` when it merges or is parked.
- **Commit no agent scratch:** plans, reports, logs, briefs, proof screenshots, `docs/wip`.

## 2. Quality gates

One person or agent runs these once, on the finished batch, never per branch and never twice on the
same commit:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo deny --manifest-path ./Cargo.toml --locked check   # advisories, licences, bans, sources
cargo xtask deps-native                                   # native code only from docs/native-deps.toml
cargo xtask assets                                        # every bundled asset is attributed
cargo xtask test-fast                                     # the Fast CI lane
```

CI repeats all of them on a pull request except clippy, so a clippy failure is caught only here.

- **Every pull request needs an independent review before it merges,** by an agent or person who wrote
  none of it. The reviewer reads the diff and runs nothing. The report is posted as a comment, then
  the `deslop-reviewed` label is added; every push makes the label stale. `slop-check`
  (`cargo xtask slop-check`) finds mechanical leads and does not replace the review. See
  [the de-slop gate](docs/DEVELOPMENT.md#de-slop-gate).
- **Attributions:** after changing dependencies, AI models, licence files or `docs/PORTS.md`, run
  `cargo xtask attributions` and commit `assets/attributions.json`.
- **Advisories:** when `deny` fails without a code change, upgrade if a fix exists. Otherwise add a
  narrow `deny.toml` ignore that names the advisory, why it cannot be reached or fixed, and what
  would clear it.
- **A test your change cannot affect fails:** rerun it alone, once. Passes: report it as flaky, with
  both results. Fails again: report it as not verified unless earlier evidence shows it failing on an
  unchanged tree. Don't edit the test or build a second tree to compare.

## 3. What the app must never break

**Data safety**
- The Library catalog (`crates/lc-catalog`: JSON snapshot plus CRC-framed op log; see
  [docs/adr/0001-journal-catalog.md](docs/adr/0001-journal-catalog.md)) must keep opening existing
  libraries. New fields need serde defaults and must round-trip. Never bump `VERSION` without a
  migration and a backup-before-upgrade.
- Every catalog mutation is an undoable `Op`. Deletes are soft (Recently Deleted) and never touch
  originals. Destructive work needs undo or an explicit confirmation.
- Backups have a tested restore.
- Writes are atomic (temp file, fsync, rename via `li-fs`). Files holding secrets use
  `li_fs::atomic_write_private` (owner-only).
- Store times with their offset, and sort and display them deliberately (`lc-meta` `DateTime`).

**Untrusted input**
- Every parser (RAW, PSD, TIFF, SVG, PDF, Affinity, `.pcraft`, XMP/EXIF/IPTC, CSV) treats input as
  hostile. Enforce size, dimension and allocation limits before allocating. Use checked or saturating
  arithmetic where a value feeds a length or index; the release profile has no overflow checks.
- Never crash: no panics on malformed files. New parsers get a fuzz target (`crates/*/fuzz`) with a
  committed seed corpus; tests keep what fuzzing can't assert (the specific error, rejection before
  allocation).
- Text is UTF-8 end to end: emoji, accents, right-to-left text and apostrophes in every field and
  path. CSV import strips the BOM and handles quoted newlines. CSV export guards against formula
  injection.
- Archive and project import must not write outside its destination: no path traversal, no symlink
  creation, no permission bits applied.

**Secrets and privacy**
- No secrets in code, the repo, logs, crash reports, exports or MCP responses. Cloud API keys live
  only in the owner-only `preferences.json` and are sent only as headers to allow-listed hosts.
- Keep [PRIVACY.md](PRIVACY.md) true. Every new network call (provider, model download, update check)
  goes in its network inventory. No telemetry.
- Images sent to cloud providers are re-encoded from pixels, so EXIF and GPS never leave the machine.

**AI and automation**
- Paid cloud runs need confirmation (provider, model, count) and respect the optional session cap.
  Retry only idempotent calls or rate limits, with backoff. Never replay a POST that may have been
  billed.
- The MCP automation server is least-privilege. Irreversible commands stay behind
  `--allow-destructive`. Bridge mode never reads or sets credentials and never starts cloud
  generation without `--allow-cloud-ai`. Every tool carries accurate annotations. Don't loosen any of
  this; treat every field that reaches a model as a possible prompt injection.

**Supply chain**
- Before adding or swapping any dependency, confirm it exists and is the crate you meant: check the
  owner, age, downloads and repository on crates.io. Prefer established maintainers. A young
  single-owner fork replacing security-critical code (TLS, crypto, parsers) is a no.
- Rust is the base and the default. A non-Rust dependency (C/C++, assembly, a system library or
  one loaded at run time) is allowed only when it is clearly the better option, with an entry in
  [docs/native-deps.toml](docs/native-deps.toml): reason, licence, platforms, how it is built or
  shipped (static, vendored, system or dynamic library) and how the app behaves without it
  (a feature flag or graceful fallback where reasonable). `xtask deps-native` fails on any
  unlisted crate that builds native code. See
  [Native dependencies](docs/DEVELOPMENT.md#native-dependencies).
  No git dependencies (`deny.toml` sources), with one exception: the fork
  `zdbosoxfan/craft-libs` (branch `local-image`), which pins upstream `storytold/craft-libs`, where
  upstream moved its shared crates, plus Local Image's patches (approved 2026-11-30). Each crate is
  pinned by `rev` in the root Cargo.toml. Pin GitHub Actions to commit SHAs.
  Let Dependabot propose upgrades; review them like any other change.

**Reliability and UX**
- Long work runs off the UI thread and can be cancelled. Errors tell the user what to do next,
  never "something went wrong".
- Logs go through `log` (no stray `println!`/`eprintln!` in library code) and never contain secrets.
  Panics write a local crash report (`apps/local-image/src/crash_guard.rs`).
- Empty, loading and error states exist on every screen. Keyboard navigation and screen-reader
  labels (AccessKit) work. User-facing strings go through `tl!` (`li-i18n`).

**Release**
- CI runs tests before packaging. Stable tag builds must be signed and notarized (macOS), never
  ad-hoc. An alpha or beta tag may ship ad-hoc only when dispatched with `unsigned_prerelease`,
  and its release notes must say so.
- Update [CHANGELOG.md](CHANGELOG.md). Record architecture decisions in [docs/adr/](docs/adr/).
  Report security issues per [SECURITY.md](SECURITY.md).

## 4. Code

- **Comments** state intent or an invariant the code can't. No comments that restate the code, tell the
  story of the change ("now we", "as requested", job ids) or draw divider lines.
- **Errors:** handle or return them. No `.unwrap()`, `dbg!`, `todo!` or `cfg!(test)` in shipped code; an
  `.expect()` names the invariant that makes it safe. An `#[allow]` or `#[expect]` carries a `reason`.
- **Reuse first.** Search the shared crates (`li-*`, `photocraft-export-common`) before writing a helper.
  No pass-through wrappers: use `pub use`. No `#[path]` includes of another crate's code.
- **Nothing unused.** Delete code your change leaves dead. Add no option, layer or dependency without a
  user today. A `TODO` needs an issue number.
- **UI crates do no file IO.** Put it in an engine or service crate.
- **Split a file past about 1,500 lines** into submodules, moving the code without rewriting it.

## 5. Tests

- **A fix gets one regression test, seen failing first.** New behaviour gets tests at the crate's public
  boundary, extending an existing test where one fits. Moves, renames, constants and plumbing get none.
- **A test fails when the behaviour breaks.** Expected values come from the spec, a worked example or an
  independent reference, never from the code's current output. Assert the exact value where one is known.
- **Never change what an existing test checks to make it pass:** assertions, expected values, tolerances,
  goldens or `#[ignore]`. If a test looks wrong, stop and report expected, actual and why. When the task
  names that test, change it in its own commit that says why.
- **Delete a test only when** the behaviour is gone, it cannot fail, or a named test fails on every
  breakage it catches. Do it in its own commit that gives the reason.
- **One table, property or round-trip test beats many that differ only in literals.** Keep a case for each
  real boundary. No coverage targets.
- **New integration tests are modules of the crate's existing binary** (`tests/it/` where it exists): each
  `tests/*.rs` file is another binary to link.
- **Tests that need a GPU, model or fixture set** carry `#[ignore = "<what it needs>"]` or fail without it.
  They never print "skipped" and pass. A new `#[ignore]` is listed in `docs/GPU-VALIDATION.md`.
- **Goldens are portable.** Compare within a stated tolerance: the last bit of `powf` or `sin` differs
  between macOS and Linux.
- **Slow tests stay out of the pull request lane** (`xtask/src/test_lane.rs`). Benchmarks and screenshot
  dumps go in `benches/` or `examples/`.

## 6. Upstream

PhotoCraft (`storytold/photocraft`) and LightCraft are upstreams under MIT OR Apache-2.0. The
updater (`cargo xtask auto-port`) ports what it can onto `auto-port/<repo>` branches with draft pull
requests, only when the owner starts it from the updater window (`cargo updater`) or
`scripts/auto-port-run.sh`; nothing runs it on a schedule, and `cargo xtask auto-port --preview`
shows what a run would do. Port the rest by hand: rate each commit MUST (crash, data loss, security), SHOULD (correctness or parity in a
shipped feature), NICE or SKIP (Windows-only, web/wasm, printing, shared-UI migration, branding).
Record every ported upstream SHA in [docs/PORTS.md](docs/PORTS.md) with its licence. New upstream
dependencies must pass the native-dependency (`xtask deps-native`) and `deny.toml` gates. Skip `craft-print`, which pulls C
crypto through a git dependency.
