//! Serialize all offscreen GPU device lifetimes in the UI unit-test binary.
use std::sync::{Mutex, MutexGuard};
static GPU: Mutex<()> = Mutex::new(());
pub fn lock() -> MutexGuard<'static, ()> {
    GPU.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Each eyedropper test that builds an offscreen GPU device takes `lock()` before the device exists.
#[test]
fn eyedropper_gpu_tests_lock_before_creating_a_device() {
    for src in [include_str!("vector_packages/eyedropper/tests.rs"), include_str!("vector_packages/eyedropper/app_gpu.rs")] {
        for test in src.split("#[test]").skip(1) {
            let Some(device) = test.find("create_render_state(").or_else(|| test.find(".wgpu_setup(")) else { continue };
            let name = test.lines().find(|l| l.trim_start().starts_with("fn ")).unwrap_or_default();
            assert!(test.find("gpu_test_support::lock()").is_some_and(|lock| lock < device), "{name} creates a GPU device without gpu_test_support::lock()");
        }
    }
}
