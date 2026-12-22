//! Installed model files: whether they are there and intact, their size, and removing them (the
//! loaded copy goes with them).

use std::path::Path;

use anyhow::{Context, Result};

use crate::{Companion, DEPTH, Group, MODELS, ModelSpec, SKY, SUBJECT, Task, clip, companion_path, denoise, lama, sam, sam3, slot};

type FileStamp = (std::path::PathBuf, u64, Option<std::time::SystemTime>, &'static str);
pub(crate) static VERIFIED_FILES: std::sync::Mutex<Vec<(FileStamp, bool)>> = std::sync::Mutex::new(Vec::new());

/// Lowercase hex SHA-256 of the file at `path`, read in parts: model files run to gigabytes.
pub(crate) fn file_sha256(path: &Path) -> std::io::Result<String> {
    use sha2::Digest;
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    let mut digest = sha2::Sha256::new();
    let mut buffer = vec![0u8; 1 << 20];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        digest.update(&buffer[..n]);
    }
    Ok(digest.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

fn verified_file(stamp: FileStamp) -> bool {
    let mut cache = VERIFIED_FILES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((_, valid)) = cache.iter().find(|(s, _)| *s == stamp) {
        return *valid;
    }
    let valid = stamp.3.is_empty() || file_sha256(&stamp.0).is_ok_and(|sha256| sha256 == stamp.3);
    // Only keep the current metadata of each file, avoiding growth after repeated reinstalls.
    cache.retain(|(s, _)| s.0 != stamp.0);
    cache.push((stamp, valid));
    valid
}

/// Whether `file` is there at its listed size. Its hash is not checked, so paint and the status
/// commands never wait for one.
pub fn file_present(models_dir: &Path, file: Companion) -> bool {
    std::fs::metadata(companion_path(models_dir, file.file)).is_ok_and(|m| m.is_file() && m.len() == file.bytes)
}

/// Verified files from an interrupted bundle download can be retained on retry. Metadata
/// invalidates the checksum cache when a file changes.
pub fn file_installed(models_dir: &Path, file: Companion) -> bool {
    let path = companion_path(models_dir, file.file);
    let Ok(m) = std::fs::metadata(&path) else {
        return false;
    };
    m.is_file() && m.len() == file.bytes && verified_file((path, m.len(), m.modified().ok(), file.sha256))
}

/// Size of the copy of `spec` that is there, going by its files' sizes. No hash is checked, so
/// paint and the status commands never wait for one; the loaders refuse a damaged copy.
pub fn present_bytes(models_dir: &Path, spec: &ModelSpec) -> Option<u64> {
    bundle_bytes(models_dir, spec, false)
}
/// Size of the installed copy of `spec`, when it is installed. The large bundles (restoration,
/// LaMa, SAM 2.1, SAM 3) are only measured here; their loaders hash them with [`verified_bytes`].
pub fn installed_bytes(models_dir: &Path, spec: &ModelSpec) -> Option<u64> {
    bundle_bytes(models_dir, spec, !matches!(spec.task, Task::Denoise { .. } | Task::MosaicDenoise | Task::Inpaint | Task::Objects | Task::Phrase))
}
/// [`installed_bytes`] with every file's hash checked: on the inference or download worker, never
/// the Settings paint thread.
pub fn verified_bytes(models_dir: &Path, spec: &ModelSpec) -> Option<u64> {
    bundle_bytes(models_dir, spec, true)
}
pub(crate) fn bundle_bytes(models_dir: &Path, spec: &ModelSpec, verify: bool) -> Option<u64> {
    let mut total = 0;
    let mut stamp = Vec::new();
    for file in spec.files() {
        let path = companion_path(models_dir, file.file);
        let m = std::fs::metadata(&path).ok()?;
        if !m.is_file() || ((!spec.companions.is_empty() || matches!(spec.task, Task::Upscale | Task::Inpaint | Task::Denoise { .. })) && m.len() != file.bytes)
        {
            return None;
        }
        total += m.len();
        stamp.push((path, m.len(), m.modified().ok(), file.sha256));
    }
    if verify
        && (!spec.companions.is_empty() || matches!(spec.task, Task::Upscale | Task::Inpaint | Task::Denoise { .. }))
        && !stamp.into_iter().all(verified_file)
    {
        return None;
    }
    Some(total)
}

/// Removes an installed model, deleting its file. See [`remove_with`].
pub fn remove(models_dir: &Path, spec: &ModelSpec) -> Result<u64> {
    remove_with(models_dir, spec, &|p| std::fs::remove_file(p))
}

/// Removes an installed model: `dispose` gets its file (to move it to the Trash, or delete it),
/// and the loaded copy is forgotten so nothing keeps using it. Returns the bytes freed (0 when it
/// wasn't installed).
pub fn remove_with(models_dir: &Path, spec: &ModelSpec, dispose: &dyn Fn(&Path) -> std::io::Result<()>) -> Result<u64> {
    let shared = shared_models(spec);
    if shared.iter().any(|other| {
        other.id != spec.id && other.files().any(|file| spec.files().any(|own| own.file == file.file) && companion_path(models_dir, file.file).is_file())
    }) {
        anyhow::bail!("This model shares files with another installed model; remove the shared bundle instead.");
    }
    remove_bundle_with(models_dir, spec, dispose)
}

/// Independent models backed by the same physical files (for example both BSRGAN scales).
/// Components of one grouped function, such as SFace/YuNet, are already a single bundle.
pub fn shared_models(spec: &ModelSpec) -> Vec<&'static ModelSpec> {
    MODELS
        .iter()
        .filter(|other| {
            (other.id == spec.id || spec.group.is_none() || spec.group != other.group) && other.files().any(|a| spec.files().any(|b| a.file == b.file))
        })
        .collect()
}

/// Explicitly remove the whole shared bundle, after showing all affected models to the user.
pub fn remove_bundle_with(models_dir: &Path, spec: &ModelSpec, dispose: &dyn Fn(&Path) -> std::io::Result<()>) -> Result<u64> {
    for other in shared_models(spec) {
        forget(other);
    }
    forget(spec);
    let mut bytes = 0;
    // Also remove a partially installed bundle, so failed downloads can be cleaned up.
    for file in spec.files() {
        let path = companion_path(models_dir, file.file);
        match std::fs::metadata(&path) {
            Ok(m) if m.is_file() => {
                dispose(&path).with_context(|| format!("Could not remove {}", path.display()))?;
                bytes += m.len();
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(bytes)
}

/// Drops the process-wide loaded copy of `spec` (after it is removed).
fn forget(spec: &ModelSpec) {
    if spec.task == Task::Inpaint {
        lama::forget();
    }
    if matches!(spec.task, Task::ImageText) {
        clip::forget();
    }
    if spec.task == Task::Objects {
        sam::forget();
    }
    if spec.task == Task::Phrase {
        sam3::forget();
    }
    if spec.task == Task::MosaicDenoise {
        denoise::greycard::forget();
    }
    for slot in [&SUBJECT, &SKY, &DEPTH] {
        slot.forget_if(|key| key.model == spec.id);
    }
}

/// Drops the loaded copy of whatever serves `group`.
pub(crate) fn forget_group(group: Group) {
    if group == Group::Tagging {
        clip::forget();
        return;
    }
    if group == Group::Objects {
        sam::forget();
        return;
    }
    if let Some(slot) = slot(group) {
        slot.forget();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{model_path, spec};

    #[test]
    fn ds2_shared_model_removal_requires_explicit_bundle() {
        let dir = std::env::temp_dir().join(format!("ds2-shared-model-{}", std::process::id()));
        let spec = spec("bsrgan-2x").unwrap();
        let path = model_path(&dir, spec);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"shared weights").unwrap();
        assert!(remove(&dir, spec).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"shared weights");
        assert_eq!(shared_models(spec).iter().map(|s| s.id).collect::<Vec<_>>(), ["bsrgan-2x", "bsrgan-4x"]);
        assert_eq!(remove_bundle_with(&dir, spec, &|p| std::fs::remove_file(p)).unwrap(), 14);
        assert!(!path.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
