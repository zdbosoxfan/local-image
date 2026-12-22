//! The wgpu device, the compiled kernels, buffers, dispatch and readback.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

/// A kernel module: WGSL source, its storage bindings (name, writable, element type) after the
/// parameter block `P` (binding 0), and its entry points.
struct Module {
    src: &'static str,
    bindings: &'static [(&'static str, bool, &'static str)],
    entries: &'static [&'static str],
}

const MODULES: &[Module] = &[
    Module {
        src: include_str!("wgsl/denoise.wgsl"),
        bindings: &[("a", false, "f32"), ("b", false, "f32"), ("weights", false, "f32"), ("bias", false, "f32"), ("dst", true, "f32")],
        entries: &["denoise_conv", "denoise_point"],
    },
    #[cfg(test)]
    Module { src: include_str!("wgsl/toneeq_test.wgsl"), bindings: &[("a", false, "f32"), ("dst", true, "f32")], entries: &["teq_round_probe"] },
    #[cfg(test)]
    Module { src: include_str!("wgsl/gamut_test.wgsl"), bindings: &[("a", false, "f32"), ("dst", true, "f32")], entries: &["gamut_probe"] },
    Module {
        src: include_str!("wgsl/haze_select.wgsl"),
        bindings: &[("a", false, "f32"), ("b", true, "f32"), ("c", false, "f32"), ("dst", true, "f32")],
        entries: &["haze_quick_select", "haze_select_init", "haze_select_prepare", "haze_select_swap", "haze_select_commit"],
    },
    Module {
        src: include_str!("wgsl/haze_partition.wgsl"),
        bindings: &[("a", false, "f32"), ("b", false, "f32"), ("c", false, "f32"), ("dst", true, "f32")],
        entries: &["haze_partition_count", "haze_scan_blocks", "haze_scan_add", "haze_partition_fill", "haze_partition_split"],
    },
    Module {
        src: include_str!("wgsl/haze_stats.wgsl"),
        bindings: &[("a", false, "f32"), ("b", false, "f32"), ("c", false, "f32"), ("dst", true, "f32")],
        entries: &["haze_count", "haze_bright_fill", "haze_air_sum", "haze_air_reduce", "haze_air_finish"],
    },
    Module {
        src: include_str!("wgsl/linear.wgsl"),
        bindings: &[("a", false, "f32"), ("b", false, "f32"), ("c", false, "f32"), ("dst", true, "f32")],
        entries: &["colour_cal", "profile_tables", "patch_apply", "patch_shrink"],
    },
    Module {
        src: include_str!("wgsl/nr_stats.wgsl"),
        bindings: &[("a", false, "f32"), ("b", false, "f32"), ("c", false, "f32"), ("dst", true, "f32")],
        entries: &["nr_samples", "nr_median", "nr_vst", "nr_reduce", "nr_thresholds"],
    },
    Module {
        src: include_str!("wgsl/primary.wgsl"),
        bindings: &[("a", false, "f32"), ("b", false, "f32"), ("c", false, "f32"), ("d", false, "f32"), ("e", false, "f32"), ("out", true, "f32")],
        entries: &[
            "p_skin_moments",
            "p_skin_low",
            "p_transpose",
            "p_clip",
            "p_scale",
            "p_calibrate",
            "p_stack_anchors",
            "p_log",
            "p_biased",
            "p_interp",
            "p_deriche",
            "p_bounds",
            "p_bounds_join",
            "p_quant",
            "p_moments",
            "p_variance",
            "p_eigf_apply",
            "p_cross_pre",
            "p_cross_apply",
            "p_gain_ab",
            "p_up_gain",
            "p_gain_apply",
            "p_band",
            "p_ll_reduce",
            "p_ll_remap",
            "p_sum",
            "p_ll_acc",
            "p_ll_assemble",
            "p_ll_gain",
            "p_ll_mix",
            "p_dt_pad",
            "p_dt_remap",
            "p_dt_reduce",
            "p_dt_acc",
            "p_dt_assemble",
            "p_dt_top",
            "p_dt_crop",
            "p_detail_apply",
            "p_mix",
        ],
    },
    Module {
        src: include_str!("wgsl/primary_colour.wgsl"),
        bindings: &[("a", false, "f32"), ("b", false, "f32"), ("c", false, "f32"), ("d", false, "f32"), ("e", false, "f32"), ("out", true, "f32")],
        entries: &[
            "p_balance",
            "p_equal_pre",
            "p_uv_cov",
            "p_uv_ab",
            "p_extract",
            "p_uv_apply",
            "p_equal_uv",
            "p_equal_hsb",
            "p_equal_ab",
            "p_equal_box",
            "p_equal_corr",
            "p_equal_finish",
            "p_skin_pre",
            "p_skin_range",
            "p_skin_finish",
        ],
    },
    Module {
        src: include_str!("wgsl/capture.wgsl"),
        bindings: &[
            ("img", false, "f32"),
            ("a", false, "f32"),
            ("b", false, "f32"),
            ("blend", false, "f32"),
            ("indices", true, "u32"),
            ("kernels", false, "f32"),
            ("dst", true, "f32"),
        ],
        entries: &["capture_lum", "capture_mask", "capture_blend", "capture_div", "capture_mul", "capture_apply"],
    },
    Module {
        src: include_str!("wgsl/finish.wgsl"),
        bindings: &[
            ("img", false, "f32"),
            ("log_l", false, "f32"),
            ("base_p", false, "f32"),
            ("clar", false, "f32"),
            ("tex", false, "f32"),
            ("dark", false, "f32"),
            ("masks", false, "f32"),
            ("aux", false, "f32"),
            ("out", true, "u32"),
        ],
        entries: &["main", "select_colour"],
    },
    Module {
        src: include_str!("wgsl/present.wgsl"),
        bindings: &[("src", false, "u32"), ("unwritten", true, "atomic<u32>"), ("dst", true, "u32")],
        entries: &["present_view"],
    },
    Module {
        src: include_str!("wgsl/blur.wgsl"),
        bindings: &[("src", false, "f32"), ("dst", true, "f32")],
        entries: &["box_h", "box_v", "conv_h", "conv_v", "extrema", "mean_box"],
    },
    Module {
        src: include_str!("wgsl/resize.wgsl"),
        bindings: &[("src", false, "f32"), ("table", false, "u32"), ("dst", true, "f32"), ("exact", true, "f32")],
        entries: &["resize_h", "resize_v"],
    },
    Module {
        src: include_str!("wgsl/map.wgsl"),
        bindings: &[("a", false, "f32"), ("b", false, "f32"), ("c", false, "f32"), ("dst", true, "f32")],
        entries: &[
            "stack_exposure",
            "toneeq_lum",
            "toneeq_log",
            "toneeq_preview",
            "log_lum_k",
            "guided_pre",
            "guided_ab",
            "guided_apply",
            "wb_k",
            "chroma_k",
            "subsample",
            "redeye_k",
            "xguided_pre",
            "xguided_ab",
            "xguided_apply",
            "xguided_refine",
        ],
    },
    Module {
        src: include_str!("wgsl/detail.wgsl"),
        bindings: &[("a", false, "f32"), ("b", false, "f32"), ("c", false, "f32"), ("dst", true, "f32")],
        entries: &[
            "nr_forward",
            "nr_backward",
            "nr_eaw",
            "nr_detail",
            "nr_sum",
            "nr_synthesize",
            "nr_residual",
            "nr_join",
            "haze_guide_moments",
            "haze_input_moments",
            "haze_solve_shared",
            "haze_apply",
            "haze_dark",
            "sharp_preview",
            "sharp_detail_preview",
        ],
    },
    Module {
        src: include_str!("wgsl/mask.wgsl"),
        bindings: &[("img", false, "f32"), ("log_l", false, "f32"), ("aux", false, "f32"), ("c", true, "f32"), ("alpha", true, "f32")],
        entries: &["shape", "combine", "finalize"],
    },
    Module {
        src: include_str!("wgsl/geom.wgsl"),
        bindings: &[("src", false, "f32"), ("dst", true, "f32"), ("coverage", false, "u32")],
        entries: &["orient", "sample_affine", "sample_warp", "vignette_gain"],
    },
];

struct Kernel {
    pipeline: wgpu::ComputePipeline,
    layout: wgpu::BindGroupLayout,
    nbuf: usize,
}

/// A device buffer of `len` 32-bit values.
///
/// Dropped buffers are recycled: they first wait in a per-thread list (commands recorded on this
/// thread may still use them) and become reusable once this thread submits ([`Gpu::submitted`]),
/// as the queue then runs every earlier use before any later one. Reuse matters: allocating (and
/// zero-filling) a fresh 100–300 MB buffer per pass costs as much as the pass itself.
pub struct Buf {
    buf: Option<Tracked>,
    pub len: usize,
}

impl Buf {
    pub fn raw(&self) -> &wgpu::Buffer {
        // `buf` is `Some` from construction (`Gpu::buffer`/`upload`) until `Drop` takes it back
        // for the pool, so a live `Buf` always has it.
        #[allow(clippy::expect_used)]
        &self.buf.as_ref().expect("live buffer").0
    }
}

impl Drop for Buf {
    fn drop(&mut self) {
        let Some(b) = self.buf.take() else { return };
        // Outside a render this thread has no commands recorded (only renders record), so the
        // buffer is reusable at once; without this, buffers dropped on threads that rarely
        // submit (the UI thread clearing a view's stages) would wait indefinitely.
        let Ok(in_render) = IN_RENDER.try_with(|c| c.get() > 0) else {
            // thread teardown: wgpu's thread-locals may be gone too, and dropping (or trimming
            // the pool, which drops) could abort — leak it (the device owns its memory)
            std::mem::forget(b);
            return;
        };
        if !in_render {
            if let Some(g) = crate::existing_device() {
                g.pool([b]);
            } else {
                // Shutdown removed the context. There are no unsubmitted
                // commands on this thread; release late cache buffers now.
                drop(b);
            }
            return;
        }
        // during thread teardown the list may already be gone: then the buffer leaks
        let size = b.0.size();
        let mut b = Some(b);
        let _ = RETIRED.try_with(|r| r.0.borrow_mut().extend(b.take()));
        match b {
            Some(b) => std::mem::forget(b),
            None => {
                RETIRED_BYTES.fetch_add(size, Ordering::Relaxed);
            }
        }
    }
}

/// Buffers dropped on a thread since its last submit.
struct Retired(std::cell::RefCell<Vec<Tracked>>);

impl Drop for Retired {
    /// At thread exit wgpu's own thread-locals may already be destroyed, and dropping a buffer
    /// then aborts the process: leak the few buffers left instead (the device owns their memory).
    fn drop(&mut self) {
        for b in self.0.get_mut().drain(..) {
            RETIRED_BYTES.fetch_sub(b.0.size(), Ordering::Relaxed);
            std::mem::forget(b);
        }
    }
}

/// This thread's retired buffers (empty during thread teardown).
fn take_retired() -> Vec<Tracked> {
    let retired = RETIRED.try_with(|r| std::mem::take(&mut *r.0.borrow_mut())).unwrap_or_default();
    RETIRED_BYTES.fetch_sub(retired.iter().map(|b| b.0.size()).sum(), Ordering::Relaxed);
    retired
}

thread_local! {
    /// Renders running on this thread (they may hold recorded, unsubmitted commands).
    static IN_RENDER: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Marks a render on this thread; when it ends, the buffers it released join the pool (everything
/// it recorded has been submitted by then).
pub(crate) struct RenderScope<'a>(&'a Gpu);

impl<'a> RenderScope<'a> {
    pub fn new(g: &'a Gpu) -> RenderScope<'a> {
        IN_RENDER.with(|c| c.set(c.get() + 1));
        *RUNNING.0.lock().unwrap_or_else(|e| e.into_inner()) += 1;
        RenderScope(g)
    }
}

impl Drop for RenderScope<'_> {
    fn drop(&mut self) {
        let _end = RenderEnd; // declared first, so it drops last: after the buffers are pooled
        let outer = IN_RENDER.with(|c| {
            c.set(c.get().saturating_sub(1));
            c.get() == 0
        });
        if outer {
            self.0.pool(take_retired());
        }
    }
}

/// Renders and background kernel initialization, and the condvar [`quiesce`] waits on.
static RUNNING: (std::sync::Mutex<u32>, std::sync::Condvar) = (std::sync::Mutex::new(0), std::sync::Condvar::new());

/// Counts a render out when it ends.
struct RenderEnd;

impl Drop for RenderEnd {
    fn drop(&mut self) {
        let mut n = RUNNING.0.lock().unwrap_or_else(|e| e.into_inner());
        *n = n.saturating_sub(1);
        RUNNING.1.notify_all();
    }
}

/// Wait (at most `timeout`) for initialization and every running render, then for the queue.
/// Returns false when work exceeds the deadline or the device poll fails.
pub(crate) fn quiesce(timeout: std::time::Duration) -> bool {
    let deadline = std::time::Instant::now() + timeout;
    let mut n = RUNNING.0.lock().unwrap_or_else(|e| e.into_inner());
    while *n > 0 {
        let Some(left) = deadline.checked_duration_since(std::time::Instant::now()) else { return false };
        n = RUNNING.1.wait_timeout(n, left).unwrap_or_else(|e| e.into_inner()).0;
    }
    drop(n);
    let shared = li_gpu::device::current();
    if let Some(shared) = &shared
        && !drain_device(&shared.device, &shared.health, deadline)
    {
        return false;
    }
    if let Some(g) = crate::existing_device()
        && shared.as_ref().is_none_or(|shared| shared.id() != g.service_id)
    {
        return drain_device(&g.device, &g.health, deadline);
    }
    true
}

fn drain_device(device: &wgpu::Device, health: &li_gpu::DeviceHealth, deadline: std::time::Instant) -> bool {
    // A lost device has no queue left to drain; recording/init work was drained first.
    if health.fault().is_some_and(|fault| fault.is_lost()) {
        return true;
    }
    let left = deadline.saturating_duration_since(std::time::Instant::now());
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| device.poll(wgpu::PollType::Wait { submission_index: None, timeout: Some(left) })))
    {
        Ok(Ok(_)) => true,
        Ok(Err(_)) => health.fault().is_some_and(|fault| fault.is_lost()),
        Err(_) => {
            health.mark(li_gpu::Fault::Lost("the device stopped responding during teardown".into()));
            true
        }
    }
}

/// Count background device/kernel initialization before spawning its thread, so even an
/// immediate exit waits for it. Like renders, compilation must finish before driver teardown.
pub(crate) struct InitWork;

impl InitWork {
    pub(crate) fn new() -> Self {
        *RUNNING.0.lock().unwrap_or_else(|e| e.into_inner()) += 1;
        Self
    }
}

impl Drop for InitWork {
    fn drop(&mut self) {
        drop(RenderEnd);
    }
}

/// A device buffer, counted in [`ALLOCATED`] while it exists.
pub(crate) struct Tracked(wgpu::Buffer, u64);

impl Tracked {
    fn new(b: wgpu::Buffer, context: u64) -> Tracked {
        ALLOCATED.fetch_add(b.size(), Ordering::Relaxed);
        Tracked(b, context)
    }
}

impl Drop for Tracked {
    fn drop(&mut self) {
        ALLOCATED.fetch_sub(self.0.size(), Ordering::Relaxed);
    }
}

thread_local! {
    static RETIRED: Retired = const { Retired(std::cell::RefCell::new(Vec::new())) };
}

/// Bytes of device buffers that exist (in use, retired or pooled).
static ALLOCATED: AtomicU64 = AtomicU64::new(0);
/// Bytes waiting in per-thread retired lists.
static RETIRED_BYTES: AtomicU64 = AtomicU64::new(0);
/// Bytes in the free pool.
static POOLED: AtomicU64 = AtomicU64::new(0);
/// Most bytes kept in the free pool (see [`crate::set_pool_limit`]).
pub(crate) static POOL_LIMIT: AtomicU64 = AtomicU64::new(DEFAULT_POOL_BYTES);

/// Default for the most bytes kept in the free pool (apps derive it from their memory budget).
pub(crate) const DEFAULT_POOL_BYTES: u64 = 256 << 20;

/// Device buffers held by the renderer (bytes).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GpuMemory {
    /// Every buffer that exists (in use + retired + pooled).
    pub allocated: u64,
    /// Of which recycled buffers waiting in the free pool.
    pub pooled: u64,
    /// Of which buffers dropped since their thread's last submit (pooled at its next submit).
    pub retired: u64,
}

pub(crate) fn memory() -> GpuMemory {
    GpuMemory { allocated: ALLOCATED.load(Ordering::Relaxed), pooled: POOLED.load(Ordering::Relaxed), retired: RETIRED_BYTES.load(Ordering::Relaxed) }
}

pub struct Gpu {
    // wgpu handle IDs are local to an Instance and can compare equal across
    // distinct instances. Use our own identity for buffer-pool ownership.
    id: u64,
    pub service_id: u64,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub info: wgpu::AdapterInfo,
    pub health: li_gpu::DeviceHealth,
    kernels: HashMap<&'static str, Kernel>,
    dummy: wgpu::Buffer,
    /// Recycled buffers (see [`Buf`]).
    free: std::sync::Mutex<Vec<Tracked>>,
    /// Largest storage buffer the device accepts (bytes).
    pub max_buffer: u64,
}

impl Drop for Gpu {
    fn drop(&mut self) {
        // A released context must remove its free pool's bytes from global bookkeeping.
        let free = self.free.get_mut().unwrap_or_else(std::sync::PoisonError::into_inner);
        POOLED.fetch_sub(free.iter().map(|buffer| buffer.0.size()).sum(), Ordering::Relaxed);
        free.clear();
    }
}

/// WGSL constants shared by every module (generated from the CPU pipeline's values).
fn constants() -> String {
    use lightcraft_pipeline::finish::{GRAIN_HASH, MASK_SUMS, MASK_TERMS, SRGB_LUT_N, VIG_PAINT_LEVEL};
    use lightcraft_pipeline::tone::{CHROMA_N, LUT_MAX_EV, LUT_MIN_EV, LUT_N};
    let mut s = String::new();
    let [to_lms, from_lms, to_lab, from_lab] = li_color::perceptual::oklab_matrices();
    let agx = lightcraft_pipeline::agx::punchy();
    for (name, m) in [
        ("OK_TO_LMS", to_lms),
        ("OK_FROM_LMS", from_lms),
        ("OK_TO_LAB", to_lab),
        ("OK_FROM_LAB", from_lab),
        ("GAMUT_TO_SRGB", lightcraft_pipeline::OutputSpace::Srgb.from_working()),
        ("GAMUT_FROM_SRGB", li_color::SRGB.to_space(&li_color::REC2020).to_f32()),
        ("AGX_INSET", agx.inset),
        ("AGX_UNINSET", agx.inset_inverse),
        ("AGX_OUTSET", agx.outset),
    ] {
        let rows: Vec<String> = m.iter().map(|r| format!("vec3<f32>({:?}, {:?}, {:?})", r[0], r[1], r[2])).collect();
        s += &format!("const {name} = array<vec3<f32>, 3>({});\n", rows.join(", "));
    }
    s += &format!(
        "const TONE_MIN_EV: f32 = {LUT_MIN_EV:?};\nconst TONE_MAX_EV: f32 = {LUT_MAX_EV:?};\nconst TONE_N: u32 = {LUT_N}u;\nconst CHROMA_N: u32 = {CHROMA_N}u;\n"
    );
    s += &format!("const TONE_MIN_GAIN: f32 = {:?};\n", 2f32.powf(LUT_MIN_EV));
    use lightcraft_pipeline::ucs;
    for (name, m) in [
        ("UCS_RGB_XYZ", ucs::mats().rgb_to_xyz),
        ("UCS_XYZ_RGB", ucs::mats().xyz_to_rgb),
        ("UCS_RGB_LMS", ucs::mats().rgb_to_lms),
        ("UCS_LMS_RGB", ucs::mats().lms_to_rgb),
        ("UCS_LMS_XYZ", ucs::LMS_TO_XYZ),
        ("UCS_LMS_GRADING", ucs::LMS_TO_GRADING),
        ("UCS_GRADING_LMS", ucs::GRADING_TO_LMS),
    ] {
        let rows: Vec<String> = m.iter().map(|r| format!("vec3<f32>({:?}, {:?}, {:?})", r[0], r[1], r[2])).collect();
        s += &format!("const {name} = array<vec3<f32>, 3>({});\n", rows.join(", "));
    }
    let b = lightcraft_pipeline::geometry::BLANK;
    s += &format!("const BLANK_R: f32 = {:?};\nconst BLANK_G: f32 = {:?};\nconst BLANK_B: f32 = {:?};\n", b[0], b[1], b[2]);
    s += &format!(
        "const CUBIC_MAX_STRETCH: f32 = {:?};\nconst CUBIC_TAPS: u32 = {}u;\n",
        li_raster::frame::CUBIC_MAX_STRETCH,
        li_raster::frame::CUBIC_TAPS
    );
    s += &format!(
        "const SRGB_N: u32 = {SRGB_LUT_N}u;\nconst CURVE_N: u32 = {}u;\nconst MASK_TERMS: u32 = {MASK_TERMS}u;\nconst MASK_SUMS: u32 = {MASK_SUMS}u;\n",
        crate::params::CURVE_N
    );
    s += &format!("const POINT_WORDS: u32 = {}u;\n", lightcraft_pipeline::colorops::POINT_WORDS);
    s += &format!("const EYE_WORDS: u32 = {}u;\n", lightcraft_pipeline::redeye::EYE_WORDS);
    use lightcraft_pipeline::masks::{AUTO_TOL_CHROMA, AUTO_TOL_EV};
    s += &format!("const AUTO_TOL_EV: f32 = {AUTO_TOL_EV:?};\nconst AUTO_TOL_CHROMA: f32 = {AUTO_TOL_CHROMA:?};\n");
    s += &format!("const SHADOW_TINT_K: f32 = {:?};\n", lightcraft_pipeline::colorops::SHADOW_TINT);
    s += &format!("const DEHAZE_FLOOR_EV: f32 = {:?};\n", lightcraft_pipeline::detail::haze::SHADOW_FLOOR_EV);
    use lightcraft_pipeline::gamut::{BISECT, MAX_CHROMA, POWER, SPRING, STEPS};
    s += &format!(
        "const GAMUT_MAX_CHROMA: f32 = {MAX_CHROMA:?};\nconst GAMUT_STEPS: u32 = {STEPS}u;\nconst GAMUT_POWER: f32 = {POWER:?};\nconst GAMUT_SPRING: f32 = {SPRING:?};\nconst GAMUT_BISECT: u32 = {BISECT}u;\n"
    );
    use lightcraft_pipeline::tone2::{SCENE_GAMUT_KNEE, SCENE_GAMUT_LIMIT};
    s += &format!("const SCENE_GAMUT_KNEE: f32 = {SCENE_GAMUT_KNEE:?};\nconst SCENE_GAMUT_LIMIT: f32 = {SCENE_GAMUT_LIMIT:?};\n");
    let (curve, shadows, master) = (agx.curve, agx.look_shadows, agx.look_master);
    for (name, v) in [
        ("AGX_GAIN", agx.gain),
        ("AGX_LOG_MIN", agx.log_min),
        ("AGX_LOG_RANGE", agx.log_range),
        ("AGX_LOOK_LOG_MIN", agx.look_log_min),
        ("AGX_LOOK_LOG_RANGE", agx.look_log_range),
        ("AGX_LOOK_POWER", agx.look_power),
        ("AGX_PIVOT_X", curve.pivot_x),
        ("AGX_PIVOT_Y", curve.pivot_y),
        ("AGX_SLOPE", curve.slope),
        ("AGX_TOE_SCALE", curve.toe_scale),
        ("AGX_SHOULDER_SCALE", curve.shoulder_scale),
        ("AGX_TOE_POWER", curve.toe_power),
        ("AGX_SHOULDER_POWER", curve.shoulder_power),
        ("AGX_GAMMA", agx.gamma),
        ("AGX_HUE_KEPT", agx.hue_kept),
        ("AGX_WHITE_PAST", lightcraft_pipeline::agx::WHITE_PAST),
        ("AGX_SHADOWS_Y1", shadows.y1),
        ("AGX_SHADOWS_M0", shadows.m0),
        ("AGX_MASTER_Y1", master.y1),
        ("AGX_MASTER_M0", master.m0),
    ] {
        s += &format!("const {name}: f32 = {v:?};\n");
    }
    // the look's two grades share their pivot and start
    debug_assert_eq!([shadows.x0, shadows.x1, shadows.x2], [master.x0, master.x1, master.x2]);
    for (name, v) in [("AGX_LUMA", lightcraft_pipeline::agx::LUMA_2020), ("AGX_SHADOWS_X", [shadows.x0, shadows.x1, shadows.x2])] {
        s += &format!("const {name} = vec3<f32>({:?}, {:?}, {:?});\n", v[0], v[1], v[2]);
    }
    s += &format!("const VIG_PAINT_LEVEL: f32 = {VIG_PAINT_LEVEL:?};\n");
    for (i, h) in GRAIN_HASH.iter().enumerate() {
        s += &format!("const GRAIN_H{i}: u32 = {h}u;\n");
    }
    for (name, idx) in crate::params::finish_fields() {
        s += &format!("const F_{name}: u32 = {idx}u;\n");
    }
    s
}

fn module_source(m: &Module, consts: &str) -> String {
    let mut s = String::from(consts);
    s += "@group(0) @binding(0) var<storage, read> P: array<u32>;\n";
    for (i, (name, write, ty)) in m.bindings.iter().enumerate() {
        let access = if *write { "read_write" } else { "read" };
        s += &format!("@group(0) @binding({}) var<storage, {access}> {name}: array<{ty}>;\n", i + 1);
    }
    s += li_gpu::wgsl::COMMON;
    s += include_str!("wgsl/common.wgsl");
    if m.entries.contains(&"p_deriche")
        || m.entries.contains(&"toneeq_lum")
        || m.entries.contains(&"teq_round_probe")
        || m.entries.contains(&"nr_eaw")
    {
        s += include_str!("wgsl/toneeq_round.wgsl");
    }
    if m.entries.first().is_some_and(|e| e.starts_with("p_")) {
        s += include_str!("wgsl/ucs.wgsl");
    }
    if m.src.contains("gamut_") {
        s += include_str!("wgsl/gamut.wgsl");
    }
    s += m.src;
    s
}

impl Gpu {
    /// Create a device on the best available adapter (no software fallback), or why there is none.
    pub fn new(backends: wgpu::Backends, health: li_gpu::DeviceHealth) -> Result<Gpu, String> {
        Self::new_inner(backends, false, health)
    }

    /// Numerical tests prefer hardware, with CPU Vulkan available on CI. LC_REQUIRE_GPU makes
    /// the hardware run strict: neither a software adapter nor an adapter skip can count.
    #[cfg(test)]
    pub(crate) fn numerical_test_device() -> Result<Gpu, String> {
        // The caller holds TEST_INIT_LOCK through rendering and teardown.
        let backends = li_gpu::backend::default_compute_backends(std::env::consts::OS);
        let device = Self::new_inner(backends, false, li_gpu::DeviceHealth::new()).or_else(|e| {
            if std::env::var_os("LC_REQUIRE_GPU").is_some() { Err(e) } else { Self::new_inner(backends, true, li_gpu::DeviceHealth::new()) }
        })?;
        eprintln!("numerical test device: {} ({:?})", device.info.name, device.info.backend);
        Ok(device)
    }

    fn new_inner(backends: wgpu::Backends, software_test: bool, health: li_gpu::DeviceHealth) -> Result<Gpu, String> {
        let shared = if software_test {
            std::sync::Arc::new(li_gpu::device::create_headless(backends, true, health)?)
        } else {
            li_gpu::device::acquire(backends, health)?
        };
        Self::from_shared(&shared, software_test)
    }

    /// Compile Develop kernels on the shell/CLI device; callbacks and queue ownership stay shared.
    pub(crate) fn from_shared(shared: &li_gpu::SharedDevice, software_test: bool) -> Result<Gpu, String> {
        if !software_test && let Some(reason) = shared.compute_reason() {
            return Err(reason);
        }
        if !shared.health.is_ok() {
            return Err(shared.health.fault().map_or_else(|| "shared device faulted".into(), |f| f.to_string()));
        }
        let device = shared.device.clone();
        let queue = shared.queue.clone();
        let health = shared.health.clone();
        let info = shared.adapter.get_info();
        let limits = capped(device.limits(), limits_override());
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let consts = constants();
        let mut kernels = HashMap::new();
        for m in MODULES {
            let src = module_source(m, &consts);
            let module = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: None, source: wgpu::ShaderSource::Wgsl(src.into()) });
            let mut entries = vec![storage_entry(0, true)];
            entries.extend(m.bindings.iter().enumerate().map(|(i, (_, w, _))| storage_entry(i as u32 + 1, !w)));
            let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: None, entries: &entries });
            let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: None,
                bind_group_layouts: &[Some(&layout)],
                immediate_size: 0,
            });
            for e in m.entries {
                let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                    label: Some(e),
                    layout: Some(&pl),
                    module: &module,
                    entry_point: Some(e),
                    compilation_options: Default::default(),
                    cache: None,
                });
                kernels.insert(*e, Kernel { pipeline, layout: layout.clone(), nbuf: m.bindings.len() });
            }
        }
        if let Some(e) = pollster::block_on(scope.pop()) {
            log::error!("gpu: kernels failed to build on {}: {e}", info.name);
            return Err(format!("{}: kernels failed to build ({e})", info.name));
        }
        let dummy = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("dummy"),
            size: 16,
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        let max_buffer = limits.max_storage_buffer_binding_size.min(limits.max_buffer_size);
        log::info!("gpu: {} ({:?}), buffers ≤ {} MiB", info.name, info.backend, max_buffer >> 20);
        static NEXT_CONTEXT: AtomicU64 = AtomicU64::new(1);
        Ok(Gpu {
            id: NEXT_CONTEXT.fetch_add(1, Ordering::Relaxed),
            service_id: shared.id(),
            device,
            queue,
            info,
            health,
            kernels,
            dummy,
            free: Default::default(),
            max_buffer,
        })
    }

    /// A buffer of `len` 32-bit values with undefined contents (a recycled one when possible).
    ///
    /// A buffer over the device limit fails the render ([`FailKind::Limit`]) instead of raising a
    /// validation error: the caller gets a placeholder and the render is redone on the CPU.
    pub fn buffer(&self, len: usize) -> Buf {
        let size = (len.max(1) * 4) as u64;
        if size > self.limit() {
            self.over_limit(size);
            return Buf { buf: Some(Tracked::new(self.placeholder(), self.id)), len };
        }
        let recycled = {
            let mut f = self.free.lock().unwrap_or_else(|e| e.into_inner());
            // the smallest pooled buffer that holds `size` with at most 25 % to spare: photos of
            // slightly different sizes reuse each other's buffers instead of piling up new ones
            let b = f
                .iter()
                .enumerate()
                .filter(|(_, b)| b.0.size() >= size && b.0.size() <= size + size / 4)
                .min_by_key(|(_, b)| b.0.size())
                .map(|(i, _)| i)
                .map(|i| f.swap_remove(i));
            if let Some(b) = &b {
                POOLED.fetch_sub(b.0.size(), Ordering::Relaxed);
            }
            b
        };
        let buf = recycled.unwrap_or_else(|| {
            Tracked::new(
                self.device.create_buffer(&wgpu::BufferDescriptor {
                    label: None,
                    size,
                    usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                }),
                self.id,
            )
        });
        Buf { buf: Some(buf), len }
    }

    /// Submit command buffers, then make the buffers this thread dropped before reusable.
    pub fn submit(&self, cmds: impl IntoIterator<Item = wgpu::CommandBuffer>) {
        self.queue.submit(cmds);
        let retired = take_retired();
        self.pool(retired);
    }

    /// Put reusable buffers into the free pool (trimmed to its limit).
    fn pool(&self, bufs: impl IntoIterator<Item = Tracked>) {
        let mut added = false;
        {
            let mut f = self.free.lock().unwrap_or_else(|e| e.into_inner());
            for b in bufs {
                // A cache may outlive shutdown, or a numerical test may use a
                // separate device. Never recycle its buffers on another one.
                if b.1 != self.id {
                    continue;
                }
                POOLED.fetch_add(b.0.size(), Ordering::Relaxed);
                f.push(b);
                added = true;
            }
        }
        if added {
            self.trim(POOL_LIMIT.load(Ordering::Relaxed));
        }
    }

    /// Free pooled buffers (oldest first) until at most `keep` bytes stay pooled.
    pub fn trim(&self, keep: u64) {
        let mut f = self.free.lock().unwrap_or_else(|e| e.into_inner());
        let mut total: u64 = f.iter().map(|b| b.0.size()).sum();
        let mut dropped = Vec::new();
        while total > keep && !f.is_empty() {
            let b = f.remove(0);
            total -= b.0.size();
            POOLED.fetch_sub(b.0.size(), Ordering::Relaxed);
            dropped.push(b);
        }
        drop(f);
        if !dropped.is_empty() {
            drop(dropped);
            // let wgpu release the memory now rather than at its next maintenance
            self.health.poll(&self.device);
        }
    }

    /// Upload 32-bit values.
    pub fn upload<T: bytemuck::Pod>(&self, data: &[T]) -> Buf {
        let bytes: &[u8] = bytemuck::cast_slice(data);
        let len = bytes.len() / 4;
        if bytes.is_empty() {
            return self.buffer(1);
        }
        if bytes.len() as u64 > self.limit() {
            self.over_limit(bytes.len() as u64);
            return Buf { buf: Some(Tracked::new(self.placeholder(), self.id)), len };
        }
        let buf = self.init_buffer(bytes, wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC);
        Buf { buf: Some(Tracked::new(buf, self.id)), len }
    }

    /// A buffer holding `contents` (zero-padded to the copy alignment), written through the queue. Not
    /// `create_buffer_init`: it maps the new buffer, and mapping one that couldn't be allocated (out of
    /// device memory) panics inside wgpu instead of raising an error the render's scopes catch.
    fn init_buffer(&self, contents: &[u8], usage: wgpu::BufferUsages) -> wgpu::Buffer {
        let align = wgpu::COPY_BUFFER_ALIGNMENT as usize;
        let size = contents.len().max(align).next_multiple_of(align);
        let buf = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: size as u64,
            usage: usage | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        if size == contents.len() {
            self.queue.write_buffer(&buf, 0, contents);
        } else {
            let mut padded = contents.to_vec();
            padded.resize(size, 0);
            self.queue.write_buffer(&buf, 0, &padded);
        }
        buf
    }

    fn over_limit(&self, size: u64) {
        fail(
            FailKind::Limit,
            format!("a {} MiB buffer exceeds the device's {} MiB storage-buffer limit", size.div_ceil(1 << 20), self.limit() >> 20),
        );
    }

    /// Stands in for a buffer that could not be created (the render has failed already).
    fn placeholder(&self) -> wgpu::Buffer {
        self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("placeholder"),
            size: 16,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    }

    /// Whether a buffer of `len` 32-bit values fits the device limits.
    pub fn fits(&self, len: usize) -> bool {
        (len as u64) * 4 <= self.limit()
    }

    /// Largest buffer a render may use (bytes): the device limit, or a lower one set for the
    /// render on this thread ([`LimitOverride`]).
    pub fn limit(&self) -> u64 {
        LIMIT.try_with(|l| l.get()).ok().flatten().map_or(self.max_buffer, |l| l.min(self.max_buffer))
    }

    pub fn encoder(&self) -> wgpu::CommandEncoder {
        self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None })
    }

    /// Record kernel `name` with parameters `p` over buffers `bufs` (None = unused binding).
    pub fn run(&self, enc: &mut wgpu::CommandEncoder, name: &str, p: &[u32], bufs: &[Option<&Buf>], groups: [u32; 3]) {
        if failed() {
            return; // the render is redone on the CPU: don't spend the GPU on it
        }
        let Some(k) = self.kernels.get(name) else {
            // a kernel name typo: fail this render over to the CPU instead of crashing
            fail(FailKind::Fatal, format!("unknown kernel {name}"));
            return;
        };
        assert_eq!(bufs.len(), k.nbuf, "{name}: binding count");
        let params = self.init_buffer(bytemuck::cast_slice(if p.is_empty() { &[0u32] } else { p }), wgpu::BufferUsages::STORAGE);
        let mut entries = vec![wgpu::BindGroupEntry { binding: 0, resource: params.as_entire_binding() }];
        for (i, b) in bufs.iter().enumerate() {
            let buf = b.map(|b| b.raw()).unwrap_or(&self.dummy);
            entries.push(wgpu::BindGroupEntry { binding: i as u32 + 1, resource: buf.as_entire_binding() });
        }
        let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor { label: None, layout: &k.layout, entries: &entries });
        let mut pass = enc.begin_compute_pass(&wgpu::ComputePassDescriptor { label: Some(name), timestamp_writes: None });
        pass.set_pipeline(&k.pipeline);
        pass.set_bind_group(0, &bg, &[]);
        pass.dispatch_workgroups(groups[0], groups[1], groups[2]);
    }

    /// Submit `enc`, then read back the first `len` 32-bit values of `src`.
    ///
    /// A failed readback (device lost, map error, timeout) fails the render ([`FailKind::Fatal`])
    /// and returns zeros, which the caller discards; after an earlier failure in the same render
    /// nothing more is submitted.
    pub fn finish_and_read<T: bytemuck::Pod>(&self, mut enc: wgpu::CommandEncoder, src: &Buf, len: usize) -> Vec<T> {
        assert!(len <= src.len, "readback of {len} values from a buffer of {}", src.len);
        let zeros = || vec![<T as bytemuck::Zeroable>::zeroed(); len];
        if failed() {
            return zeros();
        }
        let size = (len * 4) as u64;
        let staging = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("readback"),
            size: size.max(4),
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        enc.copy_buffer_to_buffer(src.raw(), 0, &staging, 0, size);
        self.submit([enc.finish()]);
        let slice = staging.slice(..size);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        let failed = |why: String| {
            fail(FailKind::Fatal, format!("readback failed: {why}"));
            zeros()
        };
        // A lost device makes the wait fail and the map callback never run: checking both keeps
        // this from blocking forever (or handing back an unwritten buffer as the image).
        // once a device is lost, wgpu panics in `poll` rather than returning an error: a lost
        // device is not polled again, and a poll that panics marks it lost
        if !self.health.can_present() {
            return failed("the device is lost".into());
        }
        let wait = wgpu::PollType::Wait { submission_index: None, timeout: Some(READBACK_TIMEOUT) };
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.device.poll(wait))) {
            Ok(Ok(_)) => {}
            Ok(Err(e)) => return failed(format!("{e}")),
            Err(_) => {
                self.health.mark(li_gpu::Fault::Lost("the device stopped responding".into()));
                return failed("the device is lost (Device::poll failed)".into());
            }
        }
        // another thread's poll may be the one that runs the callback: allow it a moment
        match rx.recv_timeout(std::time::Duration::from_secs(10)) {
            Ok(Ok(())) => {}
            Ok(Err(e)) => return failed(format!("{e}")),
            Err(e) => return failed(format!("map callback: {e}")),
        }
        let data = match slice.get_mapped_range() {
            Ok(d) => d,
            Err(e) => return failed(format!("{e:?}")),
        };
        let out: Vec<T> = bytemuck::cast_slice(&data).to_vec();
        drop(data);
        staging.unmap();
        out
    }
}

/// Longest wait for a render's GPU work: beyond it the render fails over to the CPU (drivers
/// normally reset a hung GPU much sooner).
const READBACK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// `LIGHTCRAFT_GPU_LIMITS`: lower the device limits, e.g. to reproduce a smaller adapter.
/// `webgpu` / `downlevel` = 128 MiB storage bindings and 256 MiB buffers (the WebGPU defaults),
/// `<n>` = n MiB storage bindings and 2n MiB buffers. Returns (binding bytes, buffer bytes).
fn limits_override() -> Option<(u64, u64)> {
    parse_limits(&std::env::var("LIGHTCRAFT_GPU_LIMITS").ok()?)
}

/// The largest buffer the shaders can index: wgpu's Metal backend hands each binding's size to the
/// bounds checks as a u32, so past 4 GiB writes are dropped and reads return a constant.
const SHADER_BUFFER_CAP: u64 = (1 << 32) - wgpu::COPY_BUFFER_ALIGNMENT;

/// `limits` lowered to [`SHADER_BUFFER_CAP`] (on every backend: a bigger buffer renders on the CPU)
/// and to `cap` ([`limits_override`]).
fn capped(mut limits: wgpu::Limits, cap: Option<(u64, u64)>) -> wgpu::Limits {
    let (binding, buffer) = cap.unwrap_or((SHADER_BUFFER_CAP, SHADER_BUFFER_CAP));
    limits.max_storage_buffer_binding_size = limits.max_storage_buffer_binding_size.min(SHADER_BUFFER_CAP).min(binding);
    limits.max_buffer_size = limits.max_buffer_size.min(SHADER_BUFFER_CAP).min(buffer);
    limits
}

fn parse_limits(v: &str) -> Option<(u64, u64)> {
    let v = v.trim().to_ascii_lowercase();
    match v.as_str() {
        "" => None,
        "webgpu" | "downlevel" | "default" => {
            let d = wgpu::Limits::default();
            Some((d.max_storage_buffer_binding_size, d.max_buffer_size))
        }
        n => {
            let mb: u64 = n.trim_end_matches("mib").trim_end_matches("mb").trim().parse().ok()?;
            let b = mb.max(1).checked_mul(1 << 20)?;
            Some((b, b.checked_mul(2)?))
        }
    }
}

/// How a GPU render failed (it is then redone on the CPU).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FailKind {
    /// A buffer over the device limits: this render only.
    Limit,
    /// The device ran out of memory: this render only (the buffer pool is emptied).
    OutOfMemory,
    /// The image came back entirely black: redone on the CPU in case the GPU dropped work.
    Blank,
    /// Device error or loss, readback failure, incomplete image: discard this operation and
    /// let DeviceHealth govern backoff/replacement.
    Fatal,
}

#[derive(Clone, Debug)]
pub(crate) struct Failure {
    pub kind: FailKind,
    pub reason: String,
}

thread_local! {
    /// A lower buffer limit for the render on this thread (fault injection in tests).
    static LIMIT: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

/// Lowers [`Gpu::limit`] on this thread while it lives.
pub(crate) struct LimitOverride;

impl LimitOverride {
    pub fn new(bytes: u64) -> LimitOverride {
        LIMIT.with(|l| l.set(Some(bytes)));
        LimitOverride
    }
}

impl Drop for LimitOverride {
    fn drop(&mut self) {
        let _ = LIMIT.try_with(|l| l.set(None));
    }
}

thread_local! {
    /// The first failure of the render running on this thread.
    static FAILURE: std::cell::RefCell<Option<Failure>> = const { std::cell::RefCell::new(None) };
}

/// Record a failure of the render running on this thread (the first one is kept).
pub(crate) fn fail(kind: FailKind, reason: String) {
    let _ = FAILURE.try_with(|f| {
        let mut f = f.borrow_mut();
        if f.is_none() {
            *f = Some(Failure { kind, reason });
        }
    });
}

/// Has the render on this thread failed?
pub(crate) fn failed() -> bool {
    FAILURE.try_with(|f| f.borrow().is_some()).unwrap_or(false)
}

/// The render's failure, clearing it.
pub(crate) fn take_failure() -> Option<Failure> {
    FAILURE.try_with(|f| f.borrow_mut().take()).ok().flatten()
}

/// wgpu error scopes around a render: out-of-memory, validation and internal errors raised by
/// this thread's calls are captured (instead of reaching the uncaptured-error handler) and fail
/// the render.
pub(crate) struct ErrorScopes([wgpu::ErrorScopeGuard; 3]);

impl ErrorScopes {
    pub fn push(g: &Gpu) -> ErrorScopes {
        ErrorScopes([
            g.device.push_error_scope(wgpu::ErrorFilter::OutOfMemory),
            g.device.push_error_scope(wgpu::ErrorFilter::Validation),
            g.device.push_error_scope(wgpu::ErrorFilter::Internal),
        ])
    }

    /// Pop the scopes: the most telling error captured (out of memory first — an allocation
    /// failure makes later commands invalid too — then internal, then validation).
    pub fn pop(self) -> Option<Failure> {
        let [oom, validation, internal] = self.0;
        // scopes pop in reverse order of their creation
        let internal = pollster::block_on(internal.pop());
        let validation = pollster::block_on(validation.pop());
        let oom = pollster::block_on(oom.pop());
        if let Some(e) = oom {
            return Some(Failure { kind: FailKind::OutOfMemory, reason: format!("out of device memory: {e}") });
        }
        internal.or(validation).map(|e| Failure { kind: FailKind::Fatal, reason: format!("device error: {e}") })
    }
}

fn storage_entry(binding: u32, read_only: bool) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::COMPUTE,
        ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only }, has_dynamic_offset: false, min_binding_size: None },
        count: None,
    }
}

/// Workgroups covering a `w × h` grid with `wg`-sized groups.
pub fn groups2(w: usize, h: usize, wg: [usize; 2]) -> [u32; 3] {
    [w.div_ceil(wg[0]).max(1) as u32, h.div_ceil(wg[1]).max(1) as u32, 1]
}

/// Workgroups for a 1-D kernel of `n` threads (256 per group) on a 2-D grid (see `lin_index`).
pub fn groups1(n: usize) -> [u32; 3] {
    let g = n.div_ceil(256).max(1);
    let x = g.min(32768);
    [x as u32, g.div_ceil(x) as u32, 1]
}

#[cfg(test)]
mod tests {
    #[test]
    fn limits_override_parses() {
        assert_eq!(super::parse_limits("webgpu"), Some((128 << 20, 256 << 20)));
        assert_eq!(super::parse_limits(" Downlevel "), Some((128 << 20, 256 << 20)));
        assert_eq!(super::parse_limits("64"), Some((64 << 20, 128 << 20)));
        assert_eq!(super::parse_limits("512MiB"), Some((512 << 20, 1024 << 20)));
        assert_eq!(super::parse_limits(""), None);
        assert_eq!(super::parse_limits("lots"), None);
    }

    /// A size whose byte counts do not fit in u64 is no override, not a wrapped (zero) limit.
    #[test]
    fn limits_override_refuses_a_size_that_overflows() {
        let largest = (1u64 << 43) - 1;
        assert_eq!(super::parse_limits(&largest.to_string()), Some((largest << 20, largest << 21)));
        assert_eq!(super::parse_limits(&(1u64 << 43).to_string()), None);
        assert_eq!(super::parse_limits(&(1u64 << 44).to_string()), None);
    }

    #[test]
    fn no_buffer_is_allowed_past_what_the_shaders_can_index() {
        let huge = wgpu::Limits { max_storage_buffer_binding_size: 16 << 30, max_buffer_size: 16 << 30, ..wgpu::Limits::default() };
        let c = super::capped(huge, None);
        assert!(c.max_storage_buffer_binding_size < 1 << 32 && c.max_buffer_size < 1 << 32);
        let rgb_f32_700mp = 80890u64 * 8618 * 3 * 4;
        assert!(rgb_f32_700mp > c.max_storage_buffer_binding_size.min(c.max_buffer_size));
        let small = wgpu::Limits { max_storage_buffer_binding_size: 1 << 30, max_buffer_size: 1 << 31, ..wgpu::Limits::default() };
        let c = super::capped(small, None);
        assert_eq!((c.max_storage_buffer_binding_size, c.max_buffer_size), (1 << 30, 1 << 31));
    }

    /// An upload that runs out of device memory fails the render instead of panicking.
    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    #[ignore = "fills device memory; requires a real hardware GPU"]
    fn an_upload_out_of_device_memory_is_an_error_not_a_panic() {
        let Some(g) = crate::test_device() else { return };
        let mut held = Vec::new();
        let mut full = false;
        for size in [1u64 << 28, 1 << 26] {
            for _ in 0..256 {
                let scope = g.device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
                let usage = wgpu::BufferUsages::STORAGE;
                let buf = g.device.create_buffer(&wgpu::BufferDescriptor { label: None, size, usage, mapped_at_creation: false });
                if pollster::block_on(scope.pop()).is_some() {
                    full = true;
                    break;
                }
                held.push(buf);
            }
        }
        if !full {
            return; // the device memory never ran out
        }
        let scopes = super::ErrorScopes::push(&g);
        let upload = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| g.upload(&vec![0u32; 1 << 24])));
        let failure = scopes.pop();
        drop(held);
        assert!(upload.is_ok(), "an upload out of device memory panicked");
        if let Some(f) = failure {
            assert_eq!(f.kind, super::FailKind::OutOfMemory, "{}", f.reason);
        }
    }

    #[test]
    fn dispatches_stay_within_the_workgroup_limit() {
        // 1-D kernels over a 100 MP image and 2-D ones over 16k × 16k stay under 65535 per axis
        assert!(super::groups1(100_000_000 * 3).iter().all(|g| *g <= 65535));
        assert!(super::groups2(16384, 16384, [16, 16]).iter().all(|g| *g <= 65535));
    }
}

#[cfg(test)]
mod shader_validation {
    #[test]
    fn all_wgsl_validates_without_an_adapter() {
        let constants = super::constants();
        for module in super::MODULES {
            let source = super::module_source(module, &constants);
            let parsed = wgpu::naga::front::wgsl::parse_str(&source).unwrap_or_else(|e| panic!("{}", e.emit_to_string(&source)));
            wgpu::naga::valid::Validator::new(wgpu::naga::valid::ValidationFlags::all(), wgpu::naga::valid::Capabilities::all())
                .validate(&parsed)
                .unwrap_or_else(|e| panic!("entry points {:?}: {e:?}", module.entries));
        }
    }
}

#[cfg(test)]
mod exit_barrier_tests {
    #[test]
    fn initialization_is_counted_before_the_worker_runs() {
        let work = super::InitWork::new();
        assert!(!super::quiesce(std::time::Duration::ZERO), "initialization is still in flight");
        drop(work);
    }
}
