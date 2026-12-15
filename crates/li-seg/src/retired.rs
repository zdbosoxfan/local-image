//! Model files earlier versions of the app downloaded and nothing reads since the Greycard models
//! replaced them. Settings lists the ones still on disk with their sizes; they are removed only
//! when the user asks.

use std::path::{Path, PathBuf};

use anyhow::Context;

/// The retired files, relative to the model folder.
const FILES: &[&str] = &[
    // Subject: InSPyReNet and the fp32 BiRefNet lite, and the choice between them (BiRefNet lite
    // fp16 replaced both)
    "segmentation/inspyrenet-swinb-plus-ultra.onnx",
    "segmentation/birefnet-lite.onnx",
    "segmentation/subject-tier.txt",
    // Sky: PP-MobileSeg (EoMT-S replaced it)
    "segmentation/pp_mobileseg_base_ade20k_512.onnx",
    // AI Remove: the fixed 512 px big-LaMa (the dynamic export replaced it)
    "segmentation/big-lama-fp32.onnx",
    // Object and Describe: the candle SAM 3 checkpoint (SAM 2.1 and the people model replaced it)
    "sam3/model.safetensors",
    "sam3/vocab.json",
    "sam3/merges.txt",
];

/// The retired files under `models_dir` that are still there, with their sizes.
pub fn found(models_dir: &Path) -> Vec<(PathBuf, u64)> {
    FILES
        .iter()
        .map(|file| models_dir.join(file))
        .filter_map(|path| std::fs::metadata(&path).ok().filter(std::fs::Metadata::is_file).map(|m| (path, m.len())))
        .collect()
}

/// Removes the retired files under `models_dir`: `dispose` gets each one (to move it to the
/// Trash, or delete it). Returns the bytes freed.
pub fn remove(models_dir: &Path, dispose: &dyn Fn(&Path) -> std::io::Result<()>) -> anyhow::Result<u64> {
    let mut freed = 0;
    for (path, bytes) in found(models_dir) {
        dispose(&path).with_context(|| format!("Could not remove {}", path.display()))?;
        freed += bytes;
    }
    Ok(freed)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only the retired files are listed and removed; a current model beside them stays.
    #[test]
    fn retired_files_are_listed_with_sizes_and_removed_alone() {
        let dir = std::env::temp_dir().join(format!("li-seg-retired-{}", std::process::id()));
        let current = crate::model_path(&dir, crate::Group::Subject.official());
        for (file, bytes) in [("segmentation/birefnet-lite.onnx", 5), ("sam3/model.safetensors", 7), ("segmentation/subject-tier.txt", 6)] {
            let path = dir.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, vec![0u8; bytes]).unwrap();
        }
        std::fs::write(&current, b"current").unwrap();
        let listed: Vec<_> = found(&dir).into_iter().map(|(p, b)| (p.strip_prefix(&dir).unwrap().to_owned(), b)).collect();
        assert_eq!(
            listed,
            [
                (PathBuf::from("segmentation/birefnet-lite.onnx"), 5),
                (PathBuf::from("segmentation/subject-tier.txt"), 6),
                (PathBuf::from("sam3/model.safetensors"), 7)
            ]
        );
        assert_eq!(remove(&dir, &|p| std::fs::remove_file(p)).unwrap(), 18);
        assert!(found(&dir).is_empty());
        assert!(current.is_file(), "the current model stays");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
