//! The one strict real-GPU test prelude.
//!
//! GPU parity gates must run on real hardware and fail (never skip, never fall back to a software
//! adapter) when it is missing. Every gate gets the same rules:
//! - backend: Vulkan, or Metal on macOS;
//! - adapter: a hardware GPU (discrete or integrated, so Apple Silicon passes); CPU/software
//!   adapters (llvmpipe, WARP, SwiftShader) and virtual/unknown devices fail;
//! - `LI_GPU_TEST_ADAPTER=<text>` pins the adapter name (e.g. `RTX 5090` on an integration box)
//!   so a gate can still insist on one specific card without hard-coding it in every test.
//!
//! Tests that share one process serialise device lifetimes with [`lock`].

use std::sync::{Mutex, MutexGuard};

static GPU: Mutex<()> = Mutex::new(());

/// Serialise GPU tests in one process: overlapping Vulkan device lifetimes are flaky on some
/// drivers. Hold the guard for the whole test.
pub fn lock() -> MutexGuard<'static, ()> {
    GPU.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Environment variable that, when set, requires the adapter name to contain its value.
pub const ADAPTER_PIN_ENV: &str = "LI_GPU_TEST_ADAPTER";

/// The backend a strict gate runs on: Metal on macOS, Vulkan elsewhere.
pub fn required_backend() -> wgpu::Backend {
    if cfg!(target_os = "macos") { wgpu::Backend::Metal } else { wgpu::Backend::Vulkan }
}

/// Why `info` is not an acceptable strict-gate adapter, or `Ok` when it is. `pin` is the
/// optional required name fragment ([`ADAPTER_PIN_ENV`]).
pub fn check_adapter(info: &wgpu::AdapterInfo, pin: Option<&str>) -> Result<(), String> {
    if info.backend != required_backend() {
        return Err(format!("{:?} backend required, got {info:?}", required_backend()));
    }
    if !matches!(info.device_type, wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu) {
        return Err(format!("hardware GPU required (software/virtual adapters never pass): {info:?}"));
    }
    if let Some(pin) = pin.map(str::trim).filter(|p| !p.is_empty())
        && !info.name.contains(pin)
    {
        return Err(format!("{ADAPTER_PIN_ENV}={pin:?} but the adapter is {info:?}"));
    }
    Ok(())
}

/// The adapter name fragment [`ADAPTER_PIN_ENV`] requires, if set.
pub fn adapter_pin() -> Option<String> {
    std::env::var(ADAPTER_PIN_ENV).ok()
}

/// Panic unless `info` passes [`check_adapter`] under the environment's pin: for gates whose
/// adapter another library (egui-wgpu, the app's shared device) already chose.
pub fn assert_adapter(info: &wgpu::AdapterInfo) {
    if let Err(e) = check_adapter(info, adapter_pin().as_deref()) {
        panic!("real GPU required: {e}");
    }
}

/// The strict-gate adapter among `adapters`, for egui-wgpu's `native_adapter_selector`: the first
/// discrete GPU that passes [`check_adapter`] under the environment's pin, else the first
/// integrated one.
pub fn select_adapter(adapters: &[wgpu::Adapter]) -> Result<wgpu::Adapter, String> {
    let infos: Vec<_> = adapters.iter().map(wgpu::Adapter::get_info).collect();
    pick_adapter(&infos, adapter_pin().as_deref()).map(|i| adapters[i].clone())
}

fn pick_adapter(infos: &[wgpu::AdapterInfo], pin: Option<&str>) -> Result<usize, String> {
    let ok = |i: &wgpu::AdapterInfo| check_adapter(i, pin).is_ok();
    infos.iter().position(|i| i.device_type == wgpu::DeviceType::DiscreteGpu && ok(i)).or_else(|| infos.iter().position(ok)).ok_or_else(|| {
        let why: Vec<_> = infos.iter().filter_map(|i| check_adapter(i, pin).err()).collect();
        if why.is_empty() { format!("no {:?} adapter", required_backend()) } else { why.join("; ") }
    })
}

/// A validated hardware adapter with its device and queue.
pub struct HardwareGpu {
    pub adapter: wgpu::Adapter,
    pub info: wgpu::AdapterInfo,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
}

/// Request the high-performance hardware adapter and a default device, panicking with a clear
/// message when the machine has none (a gate failure, not a skip). `label` names the gate in the
/// adapter line printed to stderr. Does not take [`lock`]; callers hold it.
pub fn hardware_device(label: &str) -> HardwareGpu {
    hardware_device_with(label, |_| wgpu::DeviceDescriptor::default())
}

/// [`hardware_device`] with a caller-built device descriptor (e.g. the adapter's full limits).
pub fn hardware_device_with(label: &str, desc: impl FnOnce(&wgpu::Adapter) -> wgpu::DeviceDescriptor<'static>) -> HardwareGpu {
    request_hardware_device(label, desc).unwrap_or_else(|e| panic!("{label}: real GPU required: {e}"))
}

fn request_hardware_device(label: &str, desc: impl FnOnce(&wgpu::Adapter) -> wgpu::DeviceDescriptor<'static>) -> Result<HardwareGpu, String> {
    let instance =
        wgpu::Instance::new(wgpu::InstanceDescriptor { backends: required_backend().into(), ..wgpu::InstanceDescriptor::new_without_display_handle() });
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        force_fallback_adapter: false,
        ..Default::default()
    }))
    .map_err(|e| format!("no {:?} adapter: {e}", required_backend()))?;
    let info = adapter.get_info();
    check_adapter(&info, adapter_pin().as_deref())?;
    eprintln!("{label} adapter: {info:?}");
    let (device, queue) = pollster::block_on(adapter.request_device(&desc(&adapter))).map_err(|e| format!("request_device: {e}"))?;
    Ok(HardwareGpu { adapter, info, device, queue })
}

/// Largest difference between two RGBA pixel buffers, comparing alpha directly and colour
/// premultiplied by its alpha. A NaN anywhere makes the result NaN, so `max <= tolerance` fails.
pub fn max_premultiplied_diff(a: &[[f32; 4]], b: &[[f32; 4]]) -> f32 {
    assert_eq!(a.len(), b.len(), "pixel counts differ");
    a.iter()
        .zip(b)
        .flat_map(|(a, b)| (0..4).map(move |k| if k == 3 { (a[3] - b[3]).abs() } else { (a[k] * a[3] - b[k] * b[3]).abs() }))
        .fold(0.0, |max, d| if d.is_nan() || d > max { d } else { max })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_nan_pixel_is_never_within_tolerance() {
        let cpu = [[0.5, 0.5, 0.5, 1.0]; 3];
        let mut gpu = cpu;
        assert_eq!(max_premultiplied_diff(&cpu, &gpu), 0.0);
        gpu[1][2] = f32::NAN;
        assert!(max_premultiplied_diff(&cpu, &gpu).is_nan(), "a NaN pixel passed as a zero difference");
    }

    fn info(name: &str, backend: wgpu::Backend, device_type: wgpu::DeviceType) -> wgpu::AdapterInfo {
        wgpu::AdapterInfo { name: name.into(), ..wgpu::AdapterInfo::new(device_type, backend) }
    }

    #[test]
    fn gpu_gate_accepts_any_hardware_gpu_incl_apple_metal() {
        let b = required_backend();
        assert!(check_adapter(&info("NVIDIA GeForce RTX 5090", b, wgpu::DeviceType::DiscreteGpu), None).is_ok());
        assert!(check_adapter(&info("Apple M4 Max", b, wgpu::DeviceType::IntegratedGpu), None).is_ok());
        assert!(check_adapter(&info("AMD Radeon RX 7900", b, wgpu::DeviceType::DiscreteGpu), Some("")).is_ok());
        // Pinned name still enforced when asked for.
        assert!(check_adapter(&info("NVIDIA GeForce RTX 5090", b, wgpu::DeviceType::DiscreteGpu), Some("RTX 5090")).is_ok());
        assert!(check_adapter(&info("Apple M4 Max", b, wgpu::DeviceType::IntegratedGpu), Some("RTX 5090")).is_err());
    }

    #[test]
    fn gpu_gate_picks_a_discrete_gpu_before_an_integrated_one_and_honours_the_pin() {
        let b = required_backend();
        let software = info("llvmpipe (LLVM 19)", b, wgpu::DeviceType::Cpu);
        let integrated = info("AMD Radeon 610M", b, wgpu::DeviceType::IntegratedGpu);
        let discrete = info("NVIDIA GeForce RTX 5090", b, wgpu::DeviceType::DiscreteGpu);
        let all = [software.clone(), integrated.clone(), discrete.clone()];
        assert_eq!(pick_adapter(&all, None), Ok(2));
        assert_eq!(pick_adapter(&all, Some("Radeon")), Ok(1));
        assert_eq!(pick_adapter(&[software.clone(), integrated], None), Ok(1));
        assert!(pick_adapter(std::slice::from_ref(&software), None).is_err());
        assert!(pick_adapter(&[software, discrete], Some("Apple")).is_err());
        assert!(pick_adapter(&[], None).is_err());
    }

    #[test]
    fn gpu_gate_rejects_software_and_wrong_backend() {
        let b = required_backend();
        assert!(check_adapter(&info("llvmpipe (LLVM 19)", b, wgpu::DeviceType::Cpu), None).is_err());
        assert!(check_adapter(&info("virtio", b, wgpu::DeviceType::VirtualGpu), None).is_err());
        assert!(check_adapter(&info("unknown", b, wgpu::DeviceType::Other), None).is_err());
        assert!(check_adapter(&info("NVIDIA GeForce RTX 5090", wgpu::Backend::Gl, wgpu::DeviceType::DiscreteGpu), None).is_err());
    }
}
