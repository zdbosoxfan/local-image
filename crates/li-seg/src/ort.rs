//! ONNX Runtime, the app's runtime for its models: CUDA on Linux and Core ML on a Mac when the
//! loaded library offers them, then WebGPU, then its CPU kernels. The packages ship the library
//! beside the executable (`scripts/ort_runtime.py` builds it); nothing of it is linked. It is
//! opened the first time a model loads, from `LOCAL_IMAGE_ORT_DYLIB`, beside the executable, or
//! where a system package installs it. Masking models and LaMa run on it alone ([`runtime`],
//! [`required`]); with no library, or one that will not load, they are unavailable with the
//! reason, and the other models run on tract ([`session`]).
//!
//! Where the library is looked for, that a library named by hand is taken on its word (and one
//! named but missing turns the runtime off rather than falling back to another copy), and that the
//! shipped library is left alone on an x86-64 processor without the instructions it was built for,
//! are ported from Greycard's `crates/greycard-ai/src/runtime/dylib.rs` (GPL-3.0-or-later, see
//! docs/PORTS.md). Trying the providers in order and moving a model that fails on one to the CPU
//! follows the idea of its `runtime.rs`.
//!
//! The C API is called through [`api`], by index into its function table, so no binding crate or
//! build script is needed. Version 1.12 is the oldest library accepted; Core ML needs 1.20.
#![allow(unsafe_code, reason = "calls ONNX Runtime's C API in a library opened at run time")]

mod api;

use std::ffi::{CStr, CString, OsStr, c_char, c_int, c_void};
use std::fmt;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Once, OnceLock, PoisonError, RwLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, ensure};
use api::{Api, OrtEnv, OrtSession, OrtSessionOptions, OrtTensorTypeAndShapeInfo, OrtTypeInfo, OrtValue, Status};
use lightcraft_sysmem::jobs::Cancelled;
use tract_onnx::prelude::f16;

/// Names the library to load (`off`: run everything on tract).
pub(crate) const ENV: &str = "LOCAL_IMAGE_ORT_DYLIB";

/// The library's file name on this platform.
pub(crate) const LIBRARY: &str = if cfg!(windows) {
    "onnxruntime.dll"
} else if cfg!(target_os = "macos") {
    "libonnxruntime.dylib"
} else {
    "libonnxruntime.so"
};

/// Why ONNX Runtime is not used.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Unavailable {
    /// `LOCAL_IMAGE_ORT_DYLIB=off`.
    Off,
    /// `LOCAL_IMAGE_ORT_DYLIB` names a file that is not there.
    NotAt(PathBuf),
    /// No library in any of these places.
    NotFound(Vec<PathBuf>),
    /// The shipped library needs instructions this processor lacks, and no system one is there.
    Processor(Vec<&'static str>),
    WouldNotLoad {
        path: PathBuf,
        why: String,
    },
}

impl fmt::Display for Unavailable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Off => write!(f, "ONNX Runtime is off ({ENV}=off)"),
            Self::NotAt(path) => write!(f, "{ENV} names {}, which is not there", path.display()),
            Self::NotFound(looked) => {
                let places: Vec<String> = looked.iter().map(|p| p.display().to_string()).collect();
                write!(f, "no ONNX Runtime library (looked for {})", places.join(", "))
            }
            Self::Processor(missing) => write!(f, "this processor lacks {}, which the bundled ONNX Runtime needs", missing.join(", ")),
            Self::WouldNotLoad { path, why } => write!(f, "ONNX Runtime at {} would not load: {why}", path.display()),
        }
    }
}

impl std::error::Error for Unavailable {}

/// The library to load: the one `env` names, taken on its word (relative to the executable when
/// there is a file there); else the first of `exe`'s [`candidates`] and `system` that `exists`.
pub(crate) fn decide(env: Option<&OsStr>, exe: Option<&Path>, system: &[PathBuf], exists: impl Fn(&Path) -> bool) -> Result<PathBuf, Unavailable> {
    if let Some(env) = env.filter(|e| !e.is_empty()) {
        if env == "off" {
            return Err(Unavailable::Off);
        }
        let named = PathBuf::from(env);
        let path = match exe.and_then(Path::parent) {
            Some(dir) if named.is_relative() && exists(&dir.join(&named)) => dir.join(&named),
            _ => named,
        };
        return if exists(&path) { Ok(path) } else { Err(Unavailable::NotAt(path)) };
    }
    let looked: Vec<PathBuf> = exe.map(candidates).unwrap_or_default().into_iter().chain(system.iter().cloned()).collect();
    looked.iter().find(|p| exists(p)).cloned().ok_or(Unavailable::NotFound(looked))
}

/// Where a library shipped with the app sits for `exe`: beside it; in a macOS bundle, in
/// `Contents/Frameworks`; and for a test or an example (`target/<profile>/deps`, `.../examples`),
/// in the profile directory above.
pub(crate) fn candidates(exe: &Path) -> Vec<PathBuf> {
    let Some(dir) = exe.parent() else { return Vec::new() };
    let named = |d: &Path, name: &str| d.file_name().is_some_and(|n| n == name);
    let mut out = vec![dir.join(LIBRARY)];
    if let Some(up) = dir.parent() {
        if named(dir, "deps") || named(dir, "examples") {
            out.push(up.join(LIBRARY));
        }
        if cfg!(target_os = "macos") && named(dir, "MacOS") && named(up, "Contents") {
            out.push(up.join("Frameworks").join(LIBRARY));
        }
    }
    out
}

/// Where system packages install the library.
fn system() -> Vec<PathBuf> {
    let (dirs, names): (&[&str], &[&str]) = if cfg!(target_os = "macos") {
        (&["/opt/homebrew/lib", "/usr/local/lib"], &[LIBRARY])
    } else if cfg!(target_os = "linux") {
        (&["/usr/lib64", "/usr/lib/x86_64-linux-gnu", "/usr/lib/aarch64-linux-gnu", "/usr/lib", "/usr/local/lib"], &[LIBRARY, "libonnxruntime.so.1"])
    } else {
        (&[], &[])
    };
    dirs.iter().flat_map(|d| names.iter().map(move |n| Path::new(d).join(n))).collect()
}

/// [`decide`], when the processor lacks the `missing` instructions the shipped library was built
/// for: then only a library named by hand or a system one is taken, never one beside `exe`.
fn decide_for(
    missing: Vec<&'static str>,
    env: Option<&OsStr>,
    exe: Option<&Path>,
    system: &[PathBuf],
    exists: impl Fn(&Path) -> bool,
) -> Result<PathBuf, Unavailable> {
    if missing.is_empty() || env.is_some_and(|e| !e.is_empty()) {
        return decide(env, exe, system, exists);
    }
    let shipped = exe.map(candidates).unwrap_or_default().iter().any(|p| exists(p));
    decide(None, None, system, exists).map_err(|e| if shipped { Unavailable::Processor(missing) } else { e })
}

/// The x86-64-v3 instructions the shipped Linux and Windows library is built for (pyke's build of
/// ONNX Runtime, and Dawn's with it) that this processor lacks. Loading it there would end the
/// process on an illegal instruction. The Apple silicon and ARM64 Linux builds assume nothing a
/// machine of theirs lacks.
fn missing_instructions() -> Vec<&'static str> {
    #[cfg(all(target_arch = "x86_64", not(target_os = "macos")))]
    {
        let mut missing = Vec::new();
        macro_rules! want {
            ($($feature:tt => $name:literal),*) => {
                $(if !std::arch::is_x86_feature_detected!($feature) {
                    missing.push($name);
                })*
            };
        }
        want!("avx" => "AVX", "avx2" => "AVX2", "bmi1" => "BMI1", "bmi2" => "BMI2", "f16c" => "F16C", "fma" => "FMA", "lzcnt" => "LZCNT", "movbe" => "MOVBE");
        missing
    }
    #[cfg(not(all(target_arch = "x86_64", not(target_os = "macos"))))]
    {
        Vec::new()
    }
}

fn probe() -> Result<PathBuf, Unavailable> {
    let env = std::env::var_os(ENV);
    // Followed through links: the library sits beside the file, not beside a link to it.
    let exe = std::env::current_exe().ok().map(|e| if cfg!(unix) { std::fs::canonicalize(&e).unwrap_or(e) } else { e });
    decide_for(missing_instructions(), env.as_deref(), exe.as_deref(), &system(), Path::is_file)
}

/// An execution provider, in the order they are tried.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Provider {
    Cuda,
    CoreMl,
    /// Any Vulkan, Metal or Direct3D 12 GPU through Dawn, in a library built with it.
    WebGpu,
    Cpu,
}

impl Provider {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Cuda => "CUDA",
            Self::CoreMl => "Core ML",
            Self::WebGpu => "WebGPU",
            Self::Cpu => "CPU",
        }
    }
}

thread_local! {
    static LAST_PROVIDER: std::cell::Cell<Option<Provider>> = const { std::cell::Cell::new(None) };
}

/// The name of the provider ("WebGPU", "CPU"…) the last model run on this thread finished on,
/// and forgets it: `None` when no model ran on ONNX Runtime here since the last call.
pub fn take_provider() -> Option<&'static str> {
    LAST_PROVIDER.take().map(Provider::name)
}

/// `given` without Core ML, for the models it cannot take: its static shapes send a free size (a
/// denoise tile, a LaMa window) to the CPU, its ML Program builder refuses BiRefNet's dilated
/// convolutions, and the SAM models would only gain extra sessions and warm runs at every load.
pub(crate) fn without_core_ml(given: &[Provider]) -> Vec<Provider> {
    given.iter().copied().filter(|p| *p != Provider::CoreMl).collect()
}

/// The loaded library.
pub(crate) struct Runtime {
    api: Api,
    env: *mut OrtEnv,
    /// The providers to try, fastest first; always ends with the CPU.
    providers: Vec<Provider>,
    library: libloading::Library,
}

// SAFETY: the function table is read-only and an `OrtEnv` may be shared by threads; the library
// stays loaded for the life of the process.
unsafe impl Send for Runtime {}
unsafe impl Sync for Runtime {}

static RUNTIME: OnceLock<Result<Runtime, Unavailable>> = OnceLock::new();

/// The process's ONNX Runtime, found and loaded on first use, or why there is none to use (said
/// once in the log). Loading opens the library and its providers: call it on a worker, never from
/// paint, where [`loaded`] and [`found`] answer.
pub(crate) fn runtime() -> Result<&'static Runtime, &'static Unavailable> {
    RUNTIME.get_or_init(load).as_ref()
}

fn load() -> Result<Runtime, Unavailable> {
    let loaded = probe().and_then(|path| Runtime::load(&path).map_err(|e| Unavailable::WouldNotLoad { path, why: format!("{e:#}") }));
    if let Err(why) = &loaded {
        let level = if *why == Unavailable::Off { log::Level::Debug } else { log::Level::Warn };
        log::log!(level, "{why}; the masking tools are unavailable and the other models run on tract");
    }
    loaded
}

/// [`runtime`] once something has loaded it, else `None` without loading it here: the first asking
/// starts the load on a thread of its own, so a later one has the answer.
pub(crate) fn loaded() -> Option<Result<&'static Runtime, &'static Unavailable>> {
    static STARTED: Once = Once::new();
    in_background(&RUNTIME, &STARTED, load).map(Result::as_ref)
}

/// The library [`runtime`] would load, or why there is none, from the files alone (looked for once).
pub(crate) fn found() -> Result<&'static PathBuf, &'static Unavailable> {
    static FOUND: OnceLock<Result<PathBuf, Unavailable>> = OnceLock::new();
    FOUND.get_or_init(probe).as_ref()
}

/// `cell`'s value when it is set; else `None`, and the first call starts `init` on a thread of its
/// own (`started` keeps it to one), so the caller never waits for it.
fn in_background<T: Send + Sync>(cell: &'static OnceLock<T>, started: &'static Once, init: fn() -> T) -> Option<&'static T> {
    if let Some(value) = cell.get() {
        return Some(value);
    }
    started.call_once(|| {
        if let Err(e) = std::thread::Builder::new().name("onnx-runtime".into()).spawn(move || {
            cell.get_or_init(init);
        }) {
            log::warn!("could not start loading ONNX Runtime in the background: {e}");
        }
    });
    None
}

/// `Err` with ONNX Runtime's message when `status` is one.
fn check(api: Api, status: Status) -> Result<()> {
    if status.is_null() {
        return Ok(());
    }
    // SAFETY: a non-null status is an error the API made, read and released once here.
    let message = unsafe { CStr::from_ptr(api.get_error_message(status)) }.to_string_lossy().into_owned();
    unsafe { api.release_status(status) };
    Err(anyhow!(message))
}

/// An object of the C API, released when dropped.
struct Owned<T> {
    api: Api,
    ptr: *mut T,
    release: unsafe fn(Api, *mut T),
}

impl<T> Owned<T> {
    fn new(api: Api, ptr: *mut T, release: unsafe fn(Api, *mut T)) -> Self {
        Self { api, ptr, release }
    }
}

impl<T> Drop for Owned<T> {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: `ptr` came from the API and nothing else releases it.
            unsafe { (self.release)(self.api, self.ptr) }
        }
    }
}

impl Runtime {
    fn load(path: &Path) -> Result<Self> {
        // SAFETY: opening the library runs its initialisers; it is the ONNX Runtime named by the
        // user or installed where ONNX Runtime is installed.
        let library = unsafe { libloading::Library::new(path) }?;
        let base = {
            // SAFETY: `OrtGetApiBase` takes nothing and returns a static table.
            let get: libloading::Symbol<'_, unsafe extern "system" fn() -> *const api::OrtApiBase> =
                unsafe { library.get(b"OrtGetApiBase\0") }.context("not an ONNX Runtime library")?;
            // SAFETY: as above.
            unsafe { get() }
        };
        ensure!(!base.is_null(), "OrtGetApiBase returned nothing");
        // SAFETY: checked non-null; the base table is static in the library.
        let base = unsafe { &*base };
        // SAFETY: the base table's functions return a static string and a static table.
        let version = unsafe { CStr::from_ptr((base.get_version_string)()) }.to_string_lossy().into_owned();
        let table = unsafe { (base.get_api)(api::VERSION) };
        ensure!(!table.is_null(), "version {version} is older than 1.12");
        // SAFETY: a non-null table of at least API version `api::VERSION`.
        let api = unsafe { Api::new(table) };
        let mut env = null_mut();
        // SAFETY: a static C string and an out-pointer to a local.
        check(api, unsafe { api.create_env(api::LOG_ERROR, c"local-image".as_ptr(), &mut env) })?;
        let providers = offered(api, at_least(&version, (1, 20)))?;
        let names: Vec<&str> = providers.iter().map(|p| p.name()).collect();
        log::info!("ONNX Runtime {version} from {}: {}", path.display(), names.join(", "));
        Ok(Self { api, env, providers, library })
    }

    pub(crate) fn providers(&self) -> &[Provider] {
        &self.providers
    }

    /// Adds `provider` to `options`.
    fn append(&self, options: *mut OrtSessionOptions, provider: Provider) -> Result<()> {
        match provider {
            Provider::Cpu => Ok(()),
            // Fixed shapes only (a free-size graph stays on the CPU), and the GPU rather than the
            // Neural Engine, which computes in half precision.
            Provider::CoreMl => {
                let keys = [c"ModelFormat", c"MLComputeUnits", c"RequireStaticInputShapes"].map(|k| k.as_ptr());
                let values = [c"MLProgram", c"CPUAndGPU", c"1"].map(|v| v.as_ptr());
                // SAFETY: two arrays of `keys.len()` C strings that outlive the call.
                let named =
                    check(self.api, unsafe { self.api.append_execution_provider(options, c"CoreML".as_ptr(), keys.as_ptr(), values.as_ptr(), keys.len()) });
                if named.is_ok() {
                    return named;
                }
                // Older libraries (1.20 among them) add Core ML only through its factory function,
                // with the same choices as flags (`coreml_provider_factory.h`): static shapes, ML
                // Program, CPU and GPU.
                type AppendCoreMl = unsafe extern "system" fn(*mut OrtSessionOptions, u32) -> Status;
                const FLAGS: u32 = 0x008 | 0x010 | 0x020;
                // SAFETY: the provider factory's exported function.
                let append: libloading::Symbol<'_, AppendCoreMl> = unsafe { self.library.get(b"OrtSessionOptionsAppendExecutionProvider_CoreML\0") }?;
                // SAFETY: `options` is a live session options object.
                check(self.api, unsafe { append(options, FLAGS) })
            }
            Provider::WebGpu => {
                // SAFETY: no options, so empty arrays.
                check(self.api, unsafe { self.api.append_execution_provider(options, c"WebGPU".as_ptr(), null(), null(), 0) })
            }
            Provider::Cuda => {
                type AppendCuda = unsafe extern "system" fn(*mut OrtSessionOptions, c_int) -> Status;
                // SAFETY: the provider factory's exported function, `cuda_provider_factory.h`.
                let append: libloading::Symbol<'_, AppendCuda> = unsafe { self.library.get(b"OrtSessionOptionsAppendExecutionProvider_CUDA\0") }?;
                // SAFETY: `options` is a live session options object; device 0.
                check(self.api, unsafe { append(options, 0) })
            }
        }
    }
}

/// Whether the version string `version` ("1.20.1") is `min` (major, minor) or later.
fn at_least(version: &str, min: (u32, u32)) -> bool {
    let mut parts = version.split('.').map(|p| p.parse::<u32>().ok());
    matches!((parts.next().flatten(), parts.next().flatten()), (Some(major), Some(minor)) if (major, minor) >= min)
}

/// The providers the library offers on this platform, and the CPU.
fn offered(api: Api, core_ml: bool) -> Result<Vec<Provider>> {
    let (mut names, mut count) = (null_mut(), 0);
    // SAFETY: here and below, out-pointers to locals; the array is released once, after reading.
    check(api, unsafe { api.available_providers(&mut names, &mut count) })?;
    let mut have = Vec::new();
    for i in 0..usize::try_from(count).unwrap_or(0) {
        // SAFETY: `count` C strings, released below.
        have.push(unsafe { CStr::from_ptr(*names.add(i)) }.to_string_lossy().into_owned());
    }
    check(api, unsafe { api.release_available_providers(names, count) })?;
    Ok(choose(&have, core_ml))
}

/// Of the providers named in `have`, those used on this platform, fastest first, and the CPU last.
/// Core ML only when `core_ml` (version 1.20 on): 1.18's provider aborts the process on the flags
/// asked for (an Objective-C exception).
fn choose(have: &[String], core_ml: bool) -> Vec<Provider> {
    let has = |name: &str| have.iter().any(|h| h == name);
    let mut providers = Vec::new();
    if cfg!(target_os = "linux") && has("CUDAExecutionProvider") {
        providers.push(Provider::Cuda);
    }
    if cfg!(target_os = "macos") && core_ml && has("CoreMLExecutionProvider") {
        providers.push(Provider::CoreMl);
    }
    if has("WebGpuExecutionProvider") {
        providers.push(Provider::WebGpu);
    }
    providers.push(Provider::Cpu);
    providers
}

/// One `f32` input tensor.
pub(crate) struct Input<'a> {
    pub data: &'a [f32],
    pub shape: &'a [i64],
}

/// An input tensor's values, of any element type a model here takes.
#[derive(Clone, Copy)]
pub(crate) enum Data<'a> {
    F32(&'a [f32]),
    F16(&'a [f16]),
    U8(&'a [u8]),
    Bool(&'a [bool]),
    I64(&'a [i64]),
}

impl Data<'_> {
    fn element(self) -> c_int {
        match self {
            Self::F32(_) => api::FLOAT,
            Self::F16(_) => api::FLOAT16,
            Self::U8(_) => api::UINT8,
            Self::Bool(_) => api::BOOL,
            Self::I64(_) => api::INT64,
        }
    }

    fn len(self) -> usize {
        match self {
            Self::F32(d) => d.len(),
            Self::F16(d) => d.len(),
            Self::U8(d) => d.len(),
            Self::Bool(d) => d.len(),
            Self::I64(d) => d.len(),
        }
    }

    /// The values' address and size in bytes.
    fn raw(self) -> (*const c_void, usize) {
        match self {
            Self::F32(d) => (d.as_ptr().cast(), size_of_val(d)),
            Self::F16(d) => (d.as_ptr().cast(), size_of_val(d)),
            Self::U8(d) => (d.as_ptr().cast(), size_of_val(d)),
            Self::Bool(d) => (d.as_ptr().cast(), size_of_val(d)),
            Self::I64(d) => (d.as_ptr().cast(), size_of_val(d)),
        }
    }
}

/// One named input tensor of any [`Data`].
pub(crate) struct Tensor<'a> {
    pub name: &'a str,
    pub data: Data<'a>,
    pub shape: &'a [i64],
}

/// One of a model's outputs, in `f32` (an `f16` one widened).
pub(crate) struct Output {
    pub shape: Vec<usize>,
    pub data: Vec<f32>,
}

/// How much ONNX Runtime rewrites a graph before running it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Optimise {
    /// Constant folding and redundant nodes only: for exports the full set of rewrites breaks.
    Basic,
    All,
}

/// A model open on one provider.
struct Raw {
    session: Owned<OrtSession>,
    provider: Provider,
    threads: c_int,
    inputs: Vec<CString>,
    /// Each input's element type.
    input_types: Vec<c_int>,
    /// Each input's dimensions; -1 for a free one.
    input_dims: Vec<Vec<i64>>,
    output: CString,
    output_type: c_int,
}

/// A model open in ONNX Runtime. It moves to the CPU, for good, when another provider fails a
/// run or returns a value that is not finite, if the CPU was among the providers it was offered,
/// and is opened again when the power source changes its [`threads`].
pub(crate) struct Session {
    rt: &'static Runtime,
    label: String,
    path: PathBuf,
    optimise: Optimise,
    /// The CPU was offered: a failure on another provider moves the model there.
    cpu: bool,
    open: RwLock<Raw>,
    timed: AtomicBool,
}

/// ONNX Runtime's threads for a model: one on battery, as tract runs there (`cpu_compute`), else
/// the machine's.
fn threads(conserving: bool) -> c_int {
    if conserving { 1 } else { c_int::try_from(lightcraft_sysmem::profile().threads).unwrap_or(0) }
}

/// The model at `path` open on the first provider of the runtime's that takes it, or `None` (said in the
/// log) when there is no runtime or none takes it: the caller then runs the model on tract.
pub(crate) fn session(path: PathBuf, label: &str) -> Option<Session> {
    runtime().ok()?;
    required(path, label).and_then(|s| s.float_only().map(|()| s)).inspect_err(|e| log::warn!("{e:#}; running it on tract")).ok()
}

/// The model at `path` open on the first of ONNX Runtime's providers that takes it; else an error
/// that says why in plain words.
pub(crate) fn required(path: PathBuf, label: &str) -> Result<Session> {
    open_required(runtime(), path, label)
}

fn open_required(rt: Result<&'static Runtime, &Unavailable>, path: PathBuf, label: &str) -> Result<Session> {
    let rt = rt.map_err(|why| anyhow!("{label} needs ONNX Runtime: {why}"))?;
    Session::open_on(rt, path, label, rt.providers()).with_context(|| format!("{label}: ONNX Runtime could not open it"))
}

impl Session {
    /// The model at `path` open on the first of `providers` that takes it.
    pub(crate) fn open_on(rt: &'static Runtime, path: PathBuf, label: &str, providers: &[Provider]) -> Result<Self> {
        Self::open_with(rt, path, label, providers, Optimise::All)
    }

    /// [`Session::open_on`] with the graph rewritten only as far as `optimise` says.
    pub(crate) fn open_with(rt: &'static Runtime, path: PathBuf, label: &str, providers: &[Provider], optimise: Optimise) -> Result<Self> {
        let mut failed = anyhow!("no provider to try");
        let threads = threads(lightcraft_sysmem::power::conserving());
        for &provider in providers {
            match Raw::open(rt, &path, provider, threads, optimise) {
                Ok(raw) => {
                    let cpu = providers.contains(&Provider::Cpu);
                    return Ok(Self { rt, label: label.to_owned(), path, optimise, cpu, open: RwLock::new(raw), timed: AtomicBool::new(false) });
                }
                Err(e) => {
                    log::info!("{label}: {} could not open it: {e:#}", provider.name());
                    failed = e;
                }
            }
        }
        Err(failed)
    }

    /// Opens the model again with `threads`, and on the CPU when `to_cpu`, unless it is open so.
    fn reopen(&self, to_cpu: bool, threads: c_int) -> Result<()> {
        let mut open = self.open.write().unwrap_or_else(PoisonError::into_inner);
        let provider = if to_cpu { Provider::Cpu } else { open.provider };
        if (open.provider, open.threads) != (provider, threads) {
            log::info!("{}: opening it again on {} with {threads} threads", self.label, provider.name());
            *open = Raw::open(self.rt, &self.path, provider, threads, self.optimise)?;
        }
        Ok(())
    }

    /// The provider the model runs on now.
    #[cfg(test)]
    pub(crate) fn provider(&self) -> Provider {
        self.open.read().unwrap_or_else(PoisonError::into_inner).provider
    }

    /// Input `index`'s dimensions, -1 where free.
    pub(crate) fn input_dims(&self, index: usize) -> Vec<i64> {
        self.open.read().unwrap_or_else(PoisonError::into_inner).input_dims.get(index).cloned().unwrap_or_default()
    }

    /// Runs the model on `inputs` (in the model's order) for its first output, each taken to
    /// `f16` where the graph takes that. `stop()` is asked while it runs, and `true` ends the run
    /// with [`Cancelled`].
    pub(crate) fn run(&self, inputs: &[Input<'_>], stop: &dyn Fn() -> bool) -> Result<Output> {
        let (names, types, first) = {
            let open = self.open.read().unwrap_or_else(PoisonError::into_inner);
            (open.inputs.iter().map(|n| n.to_string_lossy().into_owned()).collect::<Vec<_>>(), open.input_types.clone(), open.output.clone())
        };
        ensure!(inputs.len() == names.len(), "the model takes {} inputs, not {}", names.len(), inputs.len());
        let halves: Vec<Option<Vec<f16>>> =
            inputs.iter().zip(&types).map(|(i, &t)| (t == api::FLOAT16).then(|| i.data.iter().map(|&v| f16::from_f32(v)).collect())).collect();
        let tensors: Vec<Tensor<'_>> = inputs
            .iter()
            .zip(&names)
            .zip(&halves)
            .map(|((i, name), half)| Tensor { name, data: half.as_deref().map_or(Data::F32(i.data), Data::F16), shape: i.shape })
            .collect();
        self.run_named(&tensors, &[&first], stop)?.pop().context("the model returned nothing")
    }

    /// Runs the model on `inputs`, one for each of its inputs by name, for the `f32` or `f16`
    /// outputs named `outputs`, in that order. `stop()` is asked while it runs, and `true` ends the run with [`Cancelled`].
    pub(crate) fn run_named(&self, inputs: &[Tensor<'_>], outputs: &[&CStr], stop: &dyn Fn() -> bool) -> Result<Vec<Output>> {
        let started = Instant::now();
        let threads = threads(lightcraft_sysmem::power::conserving());
        if self.open.read().unwrap_or_else(PoisonError::into_inner).threads != threads {
            self.reopen(false, threads)?;
        }
        let (ran, provider) = {
            let open = self.open.read().unwrap_or_else(PoisonError::into_inner);
            (self.run_on(&open, inputs, outputs, stop), open.provider)
        };
        let ran = match ran {
            Ok(out) if provider != Provider::Cpu && !out.iter().all(|o| o.data.iter().all(|v| v.is_finite())) => Err(anyhow!("its output is not finite")),
            other => other,
        };
        let (out, provider) = match ran {
            Ok(out) => (out, provider),
            Err(e) if provider == Provider::Cpu || !self.cpu || crate::is_cancelled(&e) => return Err(e),
            Err(e) => {
                log::warn!("{}: {} failed it ({e:#}); it runs on the CPU from now on", self.label, provider.name());
                self.reopen(true, threads)?;
                let open = self.open.read().unwrap_or_else(PoisonError::into_inner);
                (self.run_on(&open, inputs, outputs, stop)?, Provider::Cpu)
            }
        };
        LAST_PROVIDER.set(Some(provider));
        let ms = started.elapsed().as_millis();
        if self.timed.swap(true, Ordering::Relaxed) {
            log::debug!("{} ran on ONNX Runtime ({}) in {ms} ms", self.label, provider.name());
        } else {
            log::info!("{} ran on ONNX Runtime ({}) in {ms} ms", self.label, provider.name());
        }
        Ok(out)
    }

    /// Refuses a model whose inputs or first output are not all `f32`, which tract runs instead.
    fn float_only(&self) -> Result<()> {
        let open = self.open.read().unwrap_or_else(PoisonError::into_inner);
        for (name, &element) in open.inputs.iter().zip(&open.input_types) {
            ensure!(element == api::FLOAT, "input {} is not float32", name.to_string_lossy());
        }
        ensure!(open.output_type == api::FLOAT, "output {} is not float32", open.output.to_string_lossy());
        Ok(())
    }

    fn run_on(&self, raw: &Raw, inputs: &[Tensor<'_>], outputs: &[&CStr], stop: &dyn Fn() -> bool) -> Result<Vec<Output>> {
        let api = self.rt.api;
        ensure!(inputs.len() == raw.inputs.len(), "the model takes {} inputs, not {}", raw.inputs.len(), inputs.len());
        // SAFETY (unmarked blocks below): API calls on live objects this function owns, with
        // out-pointers to locals.
        let mut memory = null_mut();
        check(api, unsafe { api.create_cpu_memory_info(api::ARENA, api::MEM_DEFAULT, &mut memory) })?;
        let memory = Owned::new(api, memory, Api::release_memory_info);
        let mut values = Vec::with_capacity(inputs.len());
        for (name, &element) in raw.inputs.iter().zip(&raw.input_types) {
            let input = inputs.iter().find(|i| i.name.as_bytes() == name.to_bytes()).with_context(|| format!("no input {} given", name.to_string_lossy()))?;
            let len: i64 = input.shape.iter().product();
            ensure!(usize::try_from(len).ok() == Some(input.data.len()), "an input of {} values given the shape {:?}", input.data.len(), input.shape);
            ensure!(input.data.element() == element, "input {} takes element type {element}, not {}", name.to_string_lossy(), input.data.element());
            let (data, bytes) = input.data.raw();
            let mut value = null_mut();
            // SAFETY: the tensor borrows `input.data`, which outlives the run; ONNX Runtime does
            // not write to inputs.
            check(api, unsafe {
                api.create_tensor_with_data(memory.ptr, data.cast_mut(), bytes, input.shape.as_ptr(), input.shape.len(), element, &mut value)
            })?;
            values.push(Owned::new(api, value, Api::release_value));
        }
        let mut options = null_mut();
        check(api, unsafe { api.create_run_options(&mut options) })?;
        let options = Owned::new(api, options, Api::release_run_options);
        let names: Vec<*const c_char> = raw.inputs.iter().map(|n| n.as_ptr()).collect();
        let tensors: Vec<*const OrtValue> = values.iter().map(|v| v.ptr.cast_const()).collect();
        let wanted: Vec<*const c_char> = outputs.iter().map(|n| n.as_ptr()).collect();
        let call = Call {
            api,
            session: raw.session.ptr,
            options: options.ptr,
            names: names.as_ptr(),
            tensors: tensors.as_ptr(),
            count: tensors.len(),
            outputs: wanted.as_ptr(),
            output_count: wanted.len(),
        };
        // The run goes on another thread, so a stop can end it from this one.
        let mut stopped = false;
        let Ran(status, out) = std::thread::scope(|scope| {
            let caller = std::thread::current();
            let worker = scope.spawn(move || {
                let ran = call.run();
                caller.unpark();
                ran
            });
            while !worker.is_finished() {
                if !stopped && stop() {
                    stopped = true;
                    // SAFETY: `options` is the run's own, alive until the scope ends.
                    if let Err(e) = check(api, unsafe { api.run_options_set_terminate(options.ptr) }) {
                        log::warn!("{}: could not stop the run: {e:#}", self.label);
                    }
                }
                std::thread::park_timeout(Duration::from_millis(5));
            }
            worker.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic))
        });
        let out: Vec<Owned<OrtValue>> = out.into_iter().map(|v| Owned::new(api, v, Api::release_value)).collect();
        let status = check(api, status);
        if stopped {
            return Err(anyhow::Error::new(Cancelled));
        }
        status?;
        out.iter().zip(outputs).map(|(value, name)| read_f32(api, value, name)).collect()
    }
}

/// An output tensor's shape and values, an `f16` one widened to `f32`.
fn read_f32(api: Api, out: &Owned<OrtValue>, name: &CStr) -> Result<Output> {
    let name = name.to_string_lossy();
    ensure!(!out.ptr.is_null(), "the model returned nothing for {name}");
    let mut info = null_mut();
    // SAFETY (unmarked blocks below): API calls on the live value, with out-pointers to locals.
    check(api, unsafe { api.tensor_type_and_shape(out.ptr, &mut info) })?;
    let info = Owned::new(api, info, Api::release_tensor_type_and_shape_info);
    let (element, dims) = tensor_shape(api, info.ptr)?;
    ensure!(element == api::FLOAT || element == api::FLOAT16, "the model's output {name} is not float32 or float16");
    let shape: Vec<usize> = dims.iter().map(|&d| usize::try_from(d)).collect::<Result<_, _>>().context("a negative output dimension")?;
    let len = shape.iter().product();
    let mut data = null_mut::<c_void>();
    check(api, unsafe { api.tensor_mutable_data(out.ptr, &mut data) })?;
    ensure!(len == 0 || !data.is_null(), "the model's output {name} has no data");
    let data = if len == 0 {
        Vec::new()
    } else if element == api::FLOAT16 {
        // SAFETY: a float16 tensor of `len` values, alive until `out` drops.
        unsafe { std::slice::from_raw_parts(data.cast::<f16>(), len) }.iter().map(|v| v.to_f32()).collect()
    } else {
        // SAFETY: a float32 tensor of `len` values, alive until `out` drops.
        unsafe { std::slice::from_raw_parts(data.cast::<f32>(), len) }.to_vec()
    };
    Ok(Output { shape, data })
}

/// The arguments of one `Run`, sent to the thread that makes it.
struct Call {
    api: Api,
    session: *mut OrtSession,
    options: *mut api::OrtRunOptions,
    names: *const *const c_char,
    tensors: *const *const OrtValue,
    count: usize,
    outputs: *const *const c_char,
    output_count: usize,
}

/// `Run`'s status and outputs.
struct Ran(Status, Vec<*mut OrtValue>);

// SAFETY: `Run` may be called from any thread; everything `Call` points to outlives the scoped
// thread that uses it, and `Ran` is handed back to the thread that releases it.
unsafe impl Send for Call {}
unsafe impl Send for Ran {}

impl Call {
    fn run(self) -> Ran {
        let mut out = vec![null_mut(); self.output_count];
        // SAFETY: names and tensors are `count` long, the output names and `out` `output_count`.
        let status =
            unsafe { self.api.run(self.session, self.options, self.names, self.tensors, self.count, self.outputs, self.output_count, out.as_mut_ptr()) };
        Ran(status, out)
    }
}

impl Raw {
    fn open(rt: &Runtime, path: &Path, provider: Provider, threads: c_int, optimise: Optimise) -> Result<Self> {
        let api = rt.api;
        // SAFETY (unmarked blocks below): API calls on the live options and session made here,
        // with out-pointers to locals; each object is released by its `Owned`.
        let mut options = null_mut();
        check(api, unsafe { api.create_session_options(&mut options) })?;
        let options = Owned::new(api, options, Api::release_session_options);
        let level = match optimise {
            Optimise::Basic => api::OPTIMIZE_BASIC,
            Optimise::All => api::OPTIMIZE_ALL,
        };
        check(api, unsafe { api.set_graph_optimization_level(options.ptr, level) })?;
        check(api, unsafe { api.set_intra_op_threads(options.ptr, threads) })?;
        rt.append(options.ptr, provider)?;
        let path = path_arg(path)?;
        let mut session = null_mut();
        // SAFETY: a NUL-terminated path that outlives the call.
        check(api, unsafe { api.create_session(rt.env, path.as_ptr(), options.ptr, &mut session) })?;
        let session = Owned::new(api, session, Api::release_session);
        let mut allocator = null_mut();
        check(api, unsafe { api.default_allocator(&mut allocator) })?;
        let name = |at: unsafe fn(Api, *const OrtSession, usize, *mut api::OrtAllocator, *mut *mut c_char) -> Status, index: usize| -> Result<CString> {
            let mut name = null_mut();
            check(api, unsafe { at(api, session.ptr, index, allocator, &mut name) })?;
            // SAFETY: a C string the default allocator made, freed once copied.
            let owned = unsafe { CStr::from_ptr(name) }.to_owned();
            check(api, unsafe { api.allocator_free(allocator, name.cast()) })?;
            Ok(owned)
        };
        let typed = |at: unsafe fn(Api, *const OrtSession, usize, *mut *mut OrtTypeInfo) -> Status, index: usize| -> Result<(c_int, Vec<i64>)> {
            let mut info = null_mut();
            check(api, unsafe { at(api, session.ptr, index, &mut info) })?;
            let info = Owned::new(api, info, Api::release_type_info);
            let mut tensor = null();
            check(api, unsafe { api.cast_type_info_to_tensor_info(info.ptr, &mut tensor) })?;
            ensure!(!tensor.is_null(), "not a tensor");
            tensor_shape(api, tensor)
        };
        let mut count = 0;
        check(api, unsafe { api.session_input_count(session.ptr, &mut count) })?;
        let (mut inputs, mut input_types, mut input_dims) = (Vec::with_capacity(count), Vec::with_capacity(count), Vec::with_capacity(count));
        for i in 0..count {
            inputs.push(name(Api::session_input_name, i)?);
            let (element, dims) = typed(Api::session_input_type_info, i)?;
            input_types.push(element);
            input_dims.push(dims);
        }
        let output = name(Api::session_output_name, 0)?;
        let output_type = typed(Api::session_output_type_info, 0)?.0;
        Ok(Self { session, provider, threads, inputs, input_types, input_dims, output, output_type })
    }
}

/// A tensor's element type and dimensions.
fn tensor_shape(api: Api, info: *const OrtTensorTypeAndShapeInfo) -> Result<(c_int, Vec<i64>)> {
    let (mut element, mut count) = (0, 0);
    // SAFETY: `info` is live for the call; `dims` holds the `count` values asked for.
    check(api, unsafe { api.tensor_element_type(info, &mut element) })?;
    check(api, unsafe { api.dimensions_count(info, &mut count) })?;
    let mut dims = vec![0i64; count];
    check(api, unsafe { api.dimensions(info, dims.as_mut_ptr(), count) })?;
    Ok((element, dims))
}

#[cfg(unix)]
fn path_arg(path: &Path) -> Result<CString> {
    use std::os::unix::ffi::OsStrExt;
    Ok(CString::new(path.as_os_str().as_bytes())?)
}

#[cfg(windows)]
fn path_arg(path: &Path) -> Result<Vec<u16>> {
    use std::os::windows::ffi::OsStrExt;
    Ok(path.as_os_str().encode_wide().chain([0]).collect())
}

// SAFETY: ONNX Runtime allows `Run` on one session from several threads at once; the session is
// released only when dropped.
unsafe impl Send for Session {}
unsafe impl Sync for Session {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_background_value_is_made_off_the_asking_thread_and_read_once_made() {
        static CELL: OnceLock<std::thread::ThreadId> = OnceLock::new();
        static STARTED: Once = Once::new();
        let here = std::thread::current().id();
        assert_eq!(in_background(&CELL, &STARTED, || std::thread::current().id()), None, "the asker waits for nothing");
        let made = CELL.wait();
        assert_ne!(*made, here, "made on a thread of its own");
        assert_eq!(in_background(&CELL, &STARTED, || unreachable!("made once")), Some(made));
    }

    #[test]
    fn a_named_library_is_taken_on_its_word_and_beats_every_other_place() {
        let exe = Path::new("/opt/li/bin/local-image");
        let beside = Path::new("/opt/li/bin").join(LIBRARY);
        let named = PathBuf::from("/srv/ort/libonnxruntime.so.1.28.0");
        let system = [PathBuf::from("/usr/lib64").join(LIBRARY)];
        let everywhere = |p: &Path| p == beside || p == named || p == system[0];
        assert_eq!(decide(Some(named.as_os_str()), Some(exe), &system, everywhere), Ok(named.clone()));
        // Named and missing: off, not another copy the name was meant to replace.
        let gone = OsStr::new("/nowhere/libonnxruntime.so");
        assert_eq!(decide(Some(gone), Some(exe), &system, everywhere), Err(Unavailable::NotAt(PathBuf::from("/nowhere/libonnxruntime.so"))));
        assert_eq!(decide(Some(OsStr::new("off")), Some(exe), &system, everywhere), Err(Unavailable::Off));
        // Relative: beside the executable when it is there.
        let under = Path::new("/opt/li/bin/ort/lib.so").to_path_buf();
        assert_eq!(decide(Some(OsStr::new("ort/lib.so")), Some(exe), &system, |p| p == under), Ok(under.clone()));
        // Empty is unset: beside the executable, then the system's.
        assert_eq!(decide(Some(OsStr::new("")), Some(exe), &system, everywhere), Ok(beside.clone()));
        assert_eq!(decide(None, Some(exe), &system, |p| p == system[0]), Ok(system[0].clone()));
        assert_eq!(decide(None, Some(exe), &system, |_| false), Err(Unavailable::NotFound(vec![beside, system[0].clone()])));
    }

    #[test]
    fn a_shipped_library_is_found_beside_the_executable_and_above_a_test() {
        assert_eq!(candidates(Path::new("/t/release/local-image")), [Path::new("/t/release").join(LIBRARY)]);
        for exe in ["/t/debug/deps/li_seg-0123", "/t/debug/examples/probe"] {
            let exe = Path::new(exe);
            assert_eq!(candidates(exe), [exe.parent().unwrap().join(LIBRARY), Path::new("/t/debug").join(LIBRARY)]);
        }
        let bundled = candidates(Path::new("/Applications/Local Image.app/Contents/MacOS/local-image"));
        assert_eq!(bundled.len(), if cfg!(target_os = "macos") { 2 } else { 1 });
        if cfg!(target_os = "macos") {
            assert_eq!(bundled[1], Path::new("/Applications/Local Image.app/Contents/Frameworks").join(LIBRARY));
        }
    }

    #[test]
    fn the_library_a_package_ships_is_found_in_the_installed_folder() {
        let root = std::env::temp_dir().join(format!("li-seg-ort-package-{}", std::process::id()));
        let (exe, library) = if cfg!(target_os = "macos") {
            let contents = root.join("Local Image.app/Contents");
            (contents.join("MacOS/local-image"), contents.join("Frameworks").join(LIBRARY))
        } else {
            (root.join("local-image").join("local-image"), root.join("local-image").join(LIBRARY))
        };
        for file in [&exe, &library] {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, b"").unwrap();
        }
        assert_eq!(decide_for(Vec::new(), None, Some(&exe), &[], Path::is_file), Ok(library));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn the_shipped_library_is_left_alone_on_a_processor_it_cannot_run_on() {
        let exe = Path::new("/opt/li/local-image");
        let shipped = Path::new("/opt/li").join(LIBRARY);
        let system = [PathBuf::from("/usr/lib").join(LIBRARY)];
        let missing = || vec!["AVX2", "FMA"];
        assert_eq!(decide_for(missing(), None, Some(exe), &system, |p| p == shipped), Err(Unavailable::Processor(missing())));
        assert_eq!(decide_for(missing(), None, Some(exe), &system, |p| p == shipped || p == system[0]), Ok(system[0].clone()));
        assert_eq!(decide_for(missing(), None, Some(exe), &system, |_| false), Err(Unavailable::NotFound(system.to_vec())));
        let named = PathBuf::from("/srv/libonnxruntime.so");
        assert_eq!(decide_for(missing(), Some(named.as_os_str()), Some(exe), &system, |p| p == named), Ok(named.clone()));
        assert_eq!(decide_for(Vec::new(), None, Some(exe), &system, |p| p == shipped), Ok(shipped));
        assert!(Unavailable::Processor(missing()).to_string().contains("AVX2, FMA"));
    }

    #[test]
    fn providers_run_on_the_gpu_first_and_end_on_the_cpu() {
        let have = |names: &[&str]| names.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>();
        let all = have(&["CUDAExecutionProvider", "CoreMLExecutionProvider", "WebGpuExecutionProvider", "CPUExecutionProvider"]);
        let gpu = if cfg!(target_os = "linux") {
            vec![Provider::Cuda]
        } else if cfg!(target_os = "macos") {
            vec![Provider::CoreMl]
        } else {
            Vec::new()
        };
        assert_eq!(choose(&all, true), [gpu.as_slice(), &[Provider::WebGpu, Provider::Cpu]].concat());
        assert!(!choose(&all, false).contains(&Provider::CoreMl), "Core ML waits for 1.20");
        assert_eq!(choose(&have(&["CPUExecutionProvider"]), true), [Provider::Cpu]);
    }

    #[test]
    fn a_masking_model_without_onnx_runtime_is_refused_with_the_reason() {
        let missing = Unavailable::NotFound(vec![PathBuf::from("/opt/li").join(LIBRARY)]);
        let err = open_required(Err(&missing), PathBuf::from("/models/subject.onnx"), "Subject").err().expect("no tract fallback");
        assert_eq!(err.to_string(), format!("Subject needs ONNX Runtime: {missing}"));
    }

    #[test]
    fn one_thread_on_battery_as_on_tract() {
        assert_eq!(threads(true), 1);
        assert_eq!(threads(false), c_int::try_from(lightcraft_sysmem::profile().threads).unwrap());
    }

    #[test]
    fn core_ml_waits_for_version_1_20() {
        assert!(at_least("1.20.1", (1, 20)) && at_least("1.28.0", (1, 20)) && at_least("2.0.0", (1, 20)));
        assert!(!at_least("1.18.0", (1, 20)) && !at_least("garbled", (1, 20)));
    }

    #[test]
    fn a_file_that_is_not_onnx_runtime_does_not_load() {
        let dir = std::env::temp_dir().join(format!("li-seg-ort-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let fake = dir.join(LIBRARY);
        std::fs::write(&fake, b"not a library").unwrap();
        let err = Runtime::load(&fake).err().expect("a text file is not a library");
        assert!(format!("{err:#}").contains(LIBRARY), "{err:#}");
        let _ = std::fs::remove_dir_all(dir);
    }
}
