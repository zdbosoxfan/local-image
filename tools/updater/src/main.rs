//! Local Image Updater: a small window over the upstream auto-port. It shows how many upstream
//! changes are new, which parts of our code they land on and how auto-port would take each one,
//! and runs `scripts/auto-port-run.sh` when the owner presses Auto update. Nothing runs on a
//! schedule. `cargo updater` starts it (docs/DEVELOPMENT.md, "Upstream updater").
#![forbid(unsafe_code)]

mod app;
mod jobs;
mod report;
mod system;

use std::path::PathBuf;
use std::sync::Arc;

const USAGE: &str = "usage: local-image-updater [--preview FILE]\n  --preview FILE  open on a saved `cargo xtask auto-port --preview --json` output";

fn main() -> std::process::ExitCode {
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            std::process::ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), String> {
    let mut args = std::env::args().skip(1);
    let preview = match (args.next().as_deref(), args.next(), args.next()) {
        (None, _, _) => None,
        (Some("--preview"), Some(file), None) => {
            let json = std::fs::read_to_string(&file).map_err(|e| format!("{file}: {e}"))?;
            Some(report::parse_preview(&json)?)
        }
        _ => return Err(USAGE.into()),
    };
    // Built from this repository, so its root is two levels above the package.
    let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let repo = repo.canonicalize().unwrap_or(repo);
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_title("Local Image Updater").with_inner_size([1280.0, 820.0]).with_min_inner_size([760.0, 480.0]),
        ..Default::default()
    };
    eframe::run_native(
        "local-image-updater",
        options,
        Box::new(move |cc| {
            app::style(&cc.egui_ctx);
            let settings = cc.storage.and_then(|storage| eframe::get_value(storage, eframe::APP_KEY)).unwrap_or_default();
            Ok(Box::new(app::Updater::new(settings, repo, Arc::new(system::Host), preview)))
        }),
    )
    .map_err(|e| e.to_string())
}
