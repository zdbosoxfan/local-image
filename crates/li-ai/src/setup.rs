//! Finding, starting and stopping a local ComfyUI installation, and the GPU guide.
//!
//! An installation is a folder with `main.py`, `folder_paths.py` and `comfy/`; the interpreter is
//! the portable `python_embeded`, a `.venv`/`venv`, or ComfyUI Desktop's `standalone-env`. The app
//! starts it on loopback with our model folder added through an extra-model-paths file, and keeps
//! every file ComfyUI creates in our profile.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use anyhow::{Context, Result, bail};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::settings::{AiSettings, data_root, state_dir};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Installation {
    pub id: String,
    pub code: PathBuf,
    pub python: PathBuf,
    pub kind: &'static str,
}

impl Installation {
    pub fn label(&self) -> String {
        format!("ComfyUI {} — {}", self.kind, self.code.display())
    }
}

fn is_code_root(p: &Path) -> bool {
    p.join("main.py").is_file() && p.join("folder_paths.py").is_file() && p.join("comfy").is_dir()
}

/// Recognises a ComfyUI folder (or its portable parent); never guesses an arbitrary executable.
pub fn installation(path: &Path, python: Option<&Path>) -> Option<Installation> {
    for code in [path.to_path_buf(), path.join("ComfyUI"), path.join("ComfyUI_windows_portable").join("ComfyUI"), path.join("Contents/Resources/ComfyUI")] {
        if !is_code_root(&code) {
            continue;
        }
        let parent = code.parent().map(Path::to_path_buf).unwrap_or_else(|| code.clone());
        let portable = parent.join("python_embeded").join("python.exe");
        let standalone_win = parent.join("standalone-env").join("python.exe");
        let mut candidates: Vec<PathBuf> = python.map(|p| vec![p.to_path_buf()]).unwrap_or_default();
        candidates.extend([portable.clone(), code.join(".venv/Scripts/python.exe"), parent.join(".venv/Scripts/python.exe"), standalone_win.clone()]);
        if !cfg!(windows) {
            for base in [&code, &parent] {
                for name in [".venv", "venv", "standalone-env"] {
                    candidates.push(base.join(name).join("bin").join("python"));
                }
            }
        }
        let interp = candidates.into_iter().find(|p| p.is_file())?;
        let kind = if interp == portable {
            "portable"
        } else if interp == standalone_win || interp.components().any(|c| c.as_os_str() == "standalone-env") {
            "desktop"
        } else {
            "source"
        };
        let id = hex::encode(&Sha256::digest(code.to_string_lossy().to_lowercase().as_bytes())[..12]);
        return Some(Installation { id, code, python: interp, kind });
    }
    None
}

/// Every installation found in the usual places, the configured one first.
pub fn detect(settings: &AiSettings) -> Vec<Installation> {
    let home = dirs::home_dir().unwrap_or_default();
    let mut candidates: Vec<PathBuf> = Vec::new();
    if !settings.comfy_directory.is_empty() {
        candidates.push(PathBuf::from(&settings.comfy_directory));
    }
    candidates.extend([
        data_root().join("ai").join("LocalImage-ComfyUI"),
        home.join("ComfyUI"),
        home.join("ComfyUI_windows_portable"),
        home.join("Documents").join("ComfyUI"),
        home.join("Documents").join("ComfyUI_windows_portable"),
        home.join("Downloads").join("ComfyUI_windows_portable"),
        home.join(".local/share/comfyui/ComfyUI"),
        home.join("Library/Application Support/ComfyUI"),
        home.join("Library/Application Support/Comfy Desktop"),
    ]);
    if let Ok(v) = std::env::var("LOCAL_IMAGE_COMFY_CANDIDATES") {
        candidates.extend(std::env::split_paths(&v));
    }
    for parent in [
        home.join("ComfyUI-Installs"),
        dirs::data_local_dir().unwrap_or_default().join("Comfy-Desktop").join("ComfyUI-Installs"),
        home.join("Library/Application Support/Comfy Desktop/ComfyUI-Installs"),
    ] {
        if let Ok(rd) = std::fs::read_dir(parent) {
            for e in rd.flatten().take(40) {
                candidates.push(e.path());
            }
        }
    }
    let python = (!settings.comfy_python.is_empty()).then(|| PathBuf::from(&settings.comfy_python));
    let mut out: Vec<Installation> = Vec::new();
    for (i, c) in candidates.iter().enumerate() {
        let py = if i == 0 { python.as_deref() } else { None };
        if let Some(inst) = installation(c, py)
            && !out.iter().any(|o| o.id == inst.id)
        {
            out.push(inst);
        }
    }
    out
}

/// Writes the extra-model-paths file that adds our model folder to ComfyUI.
pub fn write_model_paths(settings: &AiSettings) -> Result<PathBuf> {
    let path = state_dir().join("local-image-model-paths.yaml");
    let models = settings.model_dir();
    // JSON is valid YAML; ComfyUI reads it as such.
    let v = serde_json::json!({ "local_image": {
        "base_path": models, "diffusion_models": "diffusion_models", "text_encoders": "text_encoders",
        "vae": "vae", "loras": "loras", "checkpoints": "checkpoints", "upscale_models": "upscale_models" } });
    li_fs::atomic_write(&path, serde_json::to_string_pretty(&v)?.as_bytes())?;
    Ok(path)
}

/// The command line that starts `inst` on loopback.
pub fn launch_command(inst: &Installation, settings: &AiSettings) -> Result<Command> {
    if settings.is_remote() {
        bail!("Remote ComfyUI is managed on the server. Connect using its address, or an SSH tunnel.");
    }
    if !is_code_root(&inst.code) || !inst.python.is_file() {
        bail!("The selected ComfyUI installation is incomplete. Choose another folder.");
    }
    let extra = write_model_paths(settings)?;
    let mut cmd = watched(&inst.python, &inst.code.join("main.py"));
    cmd.args(["--listen", "127.0.0.1", "--port", &settings.comfy_port.to_string(), "--disable-auto-launch"]);
    cmd.arg("--extra-model-paths-config").arg(extra);
    if inst.kind == "portable" {
        cmd.arg("--windows-standalone-build");
    }
    let runtime = data_root().join("comfy-runtime").join(&inst.id);
    for name in ["input", "output", "temp", "user"] {
        let d = runtime.join(name);
        std::fs::create_dir_all(&d)?;
        cmd.arg(format!("--{name}-directory")).arg(d);
    }
    // MPS remains the primary device; unsupported PyTorch operators can fall back to CPU.
    // Never force --cpu or CUDA flags on Apple Silicon.
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    cmd.env("PYTORCH_ENABLE_MPS_FALLBACK", "1");
    cmd.current_dir(&inst.code);
    for var in ["LD_LIBRARY_PATH", "QT_PLUGIN_PATH", "PYTHONHOME", "PYTHONPATH", "DYLD_LIBRARY_PATH", "DYLD_FRAMEWORK_PATH"] {
        cmd.env_remove(var);
    }
    Ok(cmd)
}

/// Runs `script` the way `python -s script` would, and ends the interpreter when its stdin
/// reaches end of file. [`start`] gives it a pipe held by the returned [`Child`]: the operating
/// system closes that pipe when Local Image exits, crashes or is killed, so ComfyUI never
/// outlives the app that started it.
const WATCHDOG: &str = "import os, runpy, sys, threading\n\
def watch():\n    sys.stdin.buffer.read()\n    os._exit(0)\n\
threading.Thread(target=watch, daemon=True).start()\n\
sys.argv = sys.argv[1:]\n\
sys.path[0] = os.path.dirname(os.path.abspath(sys.argv[0]))\n\
runpy.run_path(sys.argv[0], run_name='__main__')\n";

fn watched(python: &Path, script: &Path) -> Command {
    let mut cmd = Command::new(python);
    cmd.arg("-s").arg("-c").arg(WATCHDOG).arg(script);
    cmd
}

/// Starts ComfyUI with its output in `logs/comfyui.log`; it stops when the returned [`Child`]
/// (and with it the pipe on its stdin) is gone.
pub fn start(inst: &Installation, settings: &AiSettings) -> Result<Child> {
    let mut cmd = launch_command(inst, settings)?;
    let logs = data_root().join("logs");
    std::fs::create_dir_all(&logs)?;
    let log = std::fs::File::create(logs.join("comfyui.log"))?;
    cmd.stdin(Stdio::piped()).stdout(log.try_clone()?).stderr(log);
    cmd.spawn().with_context(|| format!("Could not start {}", inst.python.display()))
}

/// One GPU as reported by ComfyUI.
#[derive(Clone, Debug, PartialEq)]
pub struct Gpu {
    pub name: String,
    pub vram_total: u64,
    pub vram_used: Option<u64>,
}

/// Devices from ComfyUI's `/system_stats` (non-CPU only).
pub fn gpus_from_stats(stats: &Value) -> Vec<Gpu> {
    stats
        .get("devices")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|d| d.get("type").and_then(Value::as_str) != Some("cpu"))
        .map(|d| {
            let raw = d.get("name").and_then(Value::as_str).unwrap_or("GPU");
            let mut name = raw.to_owned();
            if let Some(rest) = name.strip_prefix("cuda:")
                && let Some(i) = rest.find(' ')
            {
                name = rest[i + 1..].to_owned();
            }
            if let Some(i) = name.find(" : cudaMalloc") {
                name.truncate(i);
            }
            let total = d.get("vram_total").and_then(Value::as_u64).unwrap_or(0);
            let free = d.get("vram_free").and_then(Value::as_u64);
            Gpu { name: name.trim().to_owned(), vram_total: total, vram_used: free.map(|f| total.saturating_sub(f)) }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_a_source_install_with_a_venv() {
        let root = std::env::temp_dir().join(format!("li-comfy-{}", uuid::Uuid::new_v4()));
        let code = root.join("ComfyUI");
        std::fs::create_dir_all(code.join("comfy")).unwrap();
        std::fs::write(code.join("main.py"), "").unwrap();
        std::fs::write(code.join("folder_paths.py"), "").unwrap();
        assert!(installation(&root, None).is_none(), "no interpreter yet");
        let py = if cfg!(windows) { code.join(".venv/Scripts/python.exe") } else { code.join(".venv/bin/python") };
        std::fs::create_dir_all(py.parent().unwrap()).unwrap();
        std::fs::write(&py, "").unwrap();
        let inst = installation(&root, None).unwrap();
        assert_eq!(inst.code, code);
        assert_eq!(inst.kind, "source");
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn finds_macos_app_resources_with_external_venv() {
        let root = std::env::temp_dir().join(format!("li-comfy-app-{}", uuid::Uuid::new_v4()));
        let app = root.join("ComfyUI.app");
        let code = app.join("Contents/Resources/ComfyUI");
        std::fs::create_dir_all(code.join("comfy")).unwrap();
        std::fs::write(code.join("main.py"), "").unwrap();
        std::fs::write(code.join("folder_paths.py"), "").unwrap();
        let python = root.join(".venv/bin/python");
        std::fs::create_dir_all(python.parent().unwrap()).unwrap();
        std::fs::write(&python, "").unwrap();
        assert_eq!(installation(&app, Some(&python)).unwrap().code, code);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn the_engine_ends_when_the_app_closes_its_pipe() {
        use std::time::{Duration, Instant};
        let dir = std::env::temp_dir().join(format!("li-comfy-watch-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("main.py");
        let ran = dir.join("ran.txt");
        std::fs::write(dir.join("beside.py"), "NAME = '__main__'\n").unwrap();
        std::fs::write(&script, "import sys, time, beside\nassert beside.NAME == __name__\nopen(sys.argv[2], 'w').write(__name__ + ' ' + sys.argv[1])\nwhile True:\n    time.sleep(0.05)\n").unwrap();
        // killed when the test ends, passing or not, so a failure leaves no interpreter behind
        struct Reaped(std::process::Child, PathBuf);
        impl Drop for Reaped {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
                std::fs::remove_dir_all(&self.1).ok();
            }
        }
        let mut child = Reaped(
            watched(Path::new("python3"), &script)
                .current_dir(std::env::temp_dir())
                .arg("--listen")
                .arg(&ran)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("python3 on PATH"),
            dir.clone(),
        );
        let child = &mut child.0;
        let started = Instant::now();
        while !ran.exists() && started.elapsed() < Duration::from_secs(20) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(std::fs::read_to_string(&ran).unwrap(), "__main__ --listen", "runs the script with its arguments");
        assert!(child.try_wait().unwrap().is_none(), "keeps running while the pipe is open");
        drop(child.stdin.take());
        let closed = Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            assert!(closed.elapsed() < Duration::from_secs(10), "still running after its pipe closed");
            std::thread::sleep(Duration::from_millis(20));
        };
        assert!(status.success(), "{status}");
    }

    #[test]
    fn remote_launch_is_rejected_before_touching_local_files() {
        let mut settings = AiSettings::default();
        settings.setup_mode = "remote".into();
        let inst = Installation { id: "remote".into(), code: PathBuf::from("missing"), python: PathBuf::from("missing"), kind: "source" };
        let error = launch_command(&inst, &settings).unwrap_err().to_string();
        assert!(error.contains("managed on the server"), "{error}");
    }

    #[test]
    fn parses_apple_unified_memory_stats() {
        let stats = serde_json::json!({"devices": [{"name": "mps", "type": "mps", "vram_total": 24000000000u64, "vram_free": 16000000000u64}]});
        let gpu = gpus_from_stats(&stats);
        assert_eq!(gpu.len(), 1);
        assert_eq!(gpu[0].vram_used, Some(8000000000));
    }

    #[test]
    fn parses_system_stats_devices() {
        let v = serde_json::json!({"devices": [{"name": "cuda:0 NVIDIA GeForce RTX 5090 : cudaMallocAsync", "type": "cuda", "vram_total": 34359738368u64, "vram_free": 30000000000u64}, {"name": "cpu", "type": "cpu"}]});
        let g = gpus_from_stats(&v);
        assert_eq!(g.len(), 1);
        assert_eq!(g[0].name, "NVIDIA GeForce RTX 5090");
        assert_eq!(g[0].vram_used, Some(34359738368 - 30000000000));
    }
}
