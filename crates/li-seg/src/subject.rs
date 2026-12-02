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

// Subject: BiRefNet lite in fp16, Greycard's `SUBJECT` and `SUBJECT_WEBGPU`.
pub(crate) const CPU: ModelSpec = ModelSpec {
    id: CPU_ID,
    label: "BiRefNet lite",
    file: "birefnet-lite-fp16.onnx",
    companions: &[],
    bytes: 114538221,
    sha256: "d39b897ceb16ae654c1731f3dba0cf9b368d9cae74b5a57459b455cc8bfec402",
    url: "https://huggingface.co/onnx-community/BiRefNet_lite-ONNX/resolve/de15b22ba131738a16dff04aab8bdf8dc32e3ac1/onnx/model_fp16.onnx",
    size: 1024,
    isnet: false,
    licence: "MIT (BiRefNet, ZhengPeng7; ONNX export by onnx-community)",
    task: crate::Task::Subject,
    group: Some(crate::Group::Subject),
    about: "Clean edges around the subject, with hair, fur and fine detail. A few seconds per photo on ONNX Runtime; no AI server needed.",
};

pub(crate) const GPU: ModelSpec = ModelSpec {
    id: GPU_ID,
    label: "BiRefNet lite · GPU",
    file: "birefnet-lite-fp16-webgpu.onnx",
    companions: &[],
    bytes: 113778088,
    sha256: "0a019d6ba73c9cedc9a251f8c9390b196ff6399acd281a2872692861abbd78c2",
    url: "https://huggingface.co/jessolmstead/BiRefNet_lite-ONNX-webgpu/resolve/0333e93b8f3f76f89ae7c6942b0d53ac1ed21318/model_fp16_webgpu.onnx",
    size: 1024,
    isnet: false,
    licence: "MIT (BiRefNet, ZhengPeng7; ONNX export by onnx-community, rewritten for the GPU by Greycard)",
    task: crate::Task::Subject,
    group: Some(crate::Group::Subject),
    about: "The same model rewritten so a GPU runs all of it, with the same masks. Offered where ONNX Runtime has a GPU; no AI server needed.",
};

pub(crate) fn is_birefnet(id: &str) -> bool {
    id == CPU_ID || id == GPU_ID
}

fn model(id: &str) -> &'static ModelSpec {
    crate::spec(id).expect("both Subject files are in MODELS")
}

/// Whether ONNX Runtime offers Subject a GPU here.
fn gpu() -> bool {
    ort::runtime().is_ok_and(|rt| ort::without_core_ml(rt.providers()).iter().any(|p| *p != Provider::Cpu))
}

/// The Subject file to use, or to offer to download, for `models_dir`: see [`pick`].
pub fn spec_for(models_dir: &Path) -> &'static ModelSpec {
    pick(|spec| crate::installed_bytes(models_dir, spec).is_some(), gpu)
}

/// What is installed comes first, so the same weights are never fetched twice: one file alone is
/// that file, on either machine. With both or neither, the rewrite where a GPU provider runs
/// Subject, else the original. `gpu` is asked only then (it opens ONNX Runtime).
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
