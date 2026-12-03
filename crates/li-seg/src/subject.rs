//! Subject & Background: BiRefNet lite (Zheng et al.) in fp16, two files of the same model.
//! onnx-community's export, and Greycard's rewrite of it that ONNX Runtime's WebGPU provider runs
//! whole and the CPU runs to the same answer. Both run on ONNX Runtime only, never on Core ML.
//!
//! Which file to use and which providers to offer it are ported from Greycard's `subject.rs`
//! (`crates/greycard-ai/src/subject.rs`, GPL-3.0-or-later, see `docs/PORTS.md`).

use std::path::Path;

use crate::ModelSpec;
use crate::ort::{self, Provider};

/// onnx-community's fp16 export, for the CPU.
pub const CPU_ID: &str = "birefnet-lite-2024-fp16";
/// Greycard's rewrite of it, for a GPU provider.
pub const GPU_ID: &str = "birefnet-lite-2024-fp16-webgpu";

pub(crate) fn is_birefnet(id: &str) -> bool {
    id == CPU_ID || id == GPU_ID
}

fn model(id: &str) -> &'static ModelSpec {
    crate::spec(id).expect("both Subject files are in MODELS")
}

/// Whether ONNX Runtime offers Subject a GPU here, as far as is known without opening it on this
/// thread: `false` until it is loaded (see [`load_runtime`]).
fn gpu() -> bool {
    ort::loaded().is_some_and(|rt| rt.is_ok_and(|rt| ort::without_core_ml(rt.providers()).iter().any(|p| *p != Provider::Cpu)))
}

/// Loads ONNX Runtime on this thread, a worker's, so that [`spec_for`] knows whether a GPU runs
/// Subject before a file is chosen to load.
pub(crate) fn load_runtime() {
    let _ = ort::runtime();
}

/// The Subject file to use, or to offer to download, for `models_dir`: see [`pick`].
pub fn spec_for(models_dir: &Path) -> &'static ModelSpec {
    pick(|spec| crate::installed_bytes(models_dir, spec).is_some(), gpu)
}

/// What is installed comes first, so the same weights are never fetched twice: one file alone is
/// that file, on either machine. With both or neither, the rewrite where a GPU provider runs
/// Subject, else the original. `gpu` is asked only then.
fn pick(have: impl Fn(&ModelSpec) -> bool, gpu: impl FnOnce() -> bool) -> &'static ModelSpec {
    let (cpu, rewrite) = (model(CPU_ID), model(GPU_ID));
    match (have(rewrite), have(cpu)) {
        (true, false) => rewrite,
        (false, true) => cpu,
        _ if gpu() => rewrite,
        _ => cpu,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(gpu: bool, have: &[&str]) -> &'static str {
        pick(|m| have.contains(&m.id), || gpu).id
    }

    #[test]
    fn what_is_installed_comes_first() {
        assert_eq!(id(true, &[GPU_ID, CPU_ID]), GPU_ID);
        assert_eq!(id(false, &[GPU_ID, CPU_ID]), CPU_ID);
        assert_eq!(id(true, &[CPU_ID]), CPU_ID);
        assert_eq!(id(false, &[GPU_ID]), GPU_ID);
    }

    #[test]
    fn with_neither_the_rewrite_is_offered_only_with_a_gpu_provider() {
        assert_eq!(id(true, &[]), GPU_ID);
        assert_eq!(id(false, &[]), CPU_ID);
    }

    #[test]
    fn the_gpu_is_not_asked_about_when_one_file_is_installed() {
        for have in [[CPU_ID], [GPU_ID]] {
            assert_eq!(pick(|m| have.contains(&m.id), || panic!("asked")).id, have[0]);
        }
    }

    #[test]
    fn subject_is_never_tried_on_core_ml() {
        let all = [Provider::Cuda, Provider::CoreMl, Provider::Cpu];
        assert_eq!(ort::without_core_ml(&all), [Provider::Cuda, Provider::Cpu]);
        assert_eq!(ort::without_core_ml(&[Provider::CoreMl, Provider::Cpu]), [Provider::Cpu]);
    }
}
