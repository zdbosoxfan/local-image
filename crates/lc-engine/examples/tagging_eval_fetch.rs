//! Fetch only the licensed evaluation photos, never model weights or owner-library data.
//! Curl supplies HTTP and sha256sum supplies hashing; neither is linked into the app.
use serde_json::Value;
use std::{
    error::Error,
    path::{Path, PathBuf},
    process::Command,
};

fn main() -> Result<(), Box<dyn Error>> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let manifest = root.join("crates/lc-engine/tests/references/tagging-eval/manifest.json");
    let rows: Vec<Value> = serde_json::from_slice(&std::fs::read(manifest)?)?;
    let dir = root.join("target/tagging-eval/images");
    std::fs::create_dir_all(&dir)?;
    for row in rows {
        let name = row["file"].as_str().ok_or("file")?;
        if name.contains(['/', '\\']) || name.starts_with('.') {
            return Err("invalid fixture filename".into());
        }
        let file = dir.join(name);
        if !file.exists() {
            let url = row["download_url"].as_str().ok_or("download_url")?;
            if !url.starts_with("https://") {
                return Err("HTTPS required".into());
            }
            let part = file.with_extension("part");
            let result = Command::new("curl")
                .args([
                    "--fail",
                    "--location",
                    "--silent",
                    "--show-error",
                    "--retry",
                    "3",
                    "--retry-delay",
                    "6",
                    "--max-time",
                    "120",
                    "--user-agent",
                    "LocalImageEvaluation/1.0 (open-source GPL application; local research)",
                    "--output",
                ])
                .arg(&part)
                .arg(url)
                .status()?;
            if !result.success() {
                return Err(format!("fetch failed: {name}").into());
            }
            install(&part, &file, &row)?;
            std::thread::sleep(std::time::Duration::from_millis(500));
        } else {
            verify(&file, &row)?;
        }
        println!("verified {name}");
    }
    Ok(())
}

/// Moves a finished download into place only after it verifies, so a bad
/// download is fetched again on the next run instead of failing forever.
fn install(part: &Path, file: &Path, row: &Value) -> Result<(), Box<dyn Error>> {
    if let Err(e) = verify(part, row) {
        std::fs::remove_file(part)?;
        return Err(e);
    }
    std::fs::rename(part, file)?;
    Ok(())
}

fn verify(path: &Path, row: &Value) -> Result<(), Box<dyn Error>> {
    let name = row["file"].as_str().ok_or("file")?;
    if std::fs::metadata(path)?.len() != row["bytes"].as_u64().ok_or("bytes")? {
        return Err(format!("size mismatch: {name}").into());
    }
    let hash = Command::new("sha256sum").arg(path).output()?;
    let hash = String::from_utf8(hash.stdout)?;
    if hash.split_whitespace().next() != row["sha256"].as_str() {
        return Err(format!("SHA-256 mismatch: {name}").into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejected_download_is_not_kept_for_later_runs() {
        let dir = std::env::temp_dir().join(format!("tagging-eval-fetch-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("photo.jpg");
        let part = file.with_extension("part");
        std::fs::write(&part, b"truncated").unwrap();
        let row = serde_json::json!({"file": "photo.jpg", "bytes": 1000, "sha256": "00"});

        let result = install(&part, &file, &row);
        let kept = file.exists() || part.exists();
        std::fs::remove_dir_all(&dir).unwrap();

        assert!(result.is_err());
        assert!(!kept, "a download that fails verification must not be left on disk");
    }
}
