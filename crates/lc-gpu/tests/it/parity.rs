//! Fixtures shared by the CPU-GPU parity tests in this binary.

use std::sync::Arc;

use li_raster::RgbFrame;

pub(crate) fn require_gpu() {
    assert!(lightcraft_gpu::available(), "real GPU required: {:?}", lightcraft_gpu::unavailable_reason());
    eprintln!("adapter: {}", lightcraft_gpu::adapter_name().unwrap_or_default());
}

pub(crate) fn scene(i: usize, w: usize, h: usize) -> Arc<RgbFrame> {
    Arc::new(lightcraft_scenes::demo_library()[i].render(w, h))
}
