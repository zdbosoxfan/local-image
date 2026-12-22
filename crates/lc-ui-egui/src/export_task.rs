//! Background export: the Export dialog, File → Export with Preset and Export with Previous hand
//! their batch to a worker thread so the window stays responsive. Photos are prepared on the UI
//! thread ([`lightcraft_engine::export::prepare_export`]: cheap, needs the session) and rendered,
//! encoded and written on the worker. The task carries one `JobCtl` (`step` = photos started /
//! total, message = the file in progress); its Cancel stops the batch and any AI enlargement in
//! it (the same job reaches the renderer as an `enhance::JobCtl` view), and it shows in the
//! Library's task panel (`tasks::progress`).
//!
//! Needs [`crate::Services::write_shared`] (a thread-safe writer); without it (web) the batch runs
//! synchronously as before.

use std::sync::mpsc::{Receiver, channel};

use lightcraft_engine::catalog::PhotoId;
use lightcraft_engine::export::{Destination, ExportOptions, PreparedExport, folder_is_missing, run_batch_with_ctl};
use lightcraft_sysmem::JobCtl;
use serde_json::{Value, json};

use crate::LightcraftApp;
use crate::panels::export_dialog::{apply_export_params, new_dialog, ready_to_export};
use crate::state::Dialog;

pub struct ExportTask {
    library_generation: u64,
    pub total: usize,
    /// Cancel and progress: `step` = photos started so far / total, message = the file in
    /// progress.
    pub job: JobCtl,
    rx: Receiver<Result<Vec<Value>, String>>,
    /// What to do with the files once they are written (add to the library, show the folder…).
    after: crate::control::AfterExport,
}

impl ExportTask {
    /// `{total, done, current}` for `ui.inspect`.
    pub fn status(&self) -> Value {
        let status = self.job.status();
        json!({"total": self.total, "done": status.step.map_or(0, |s| s.0), "current": status.message})
    }

    /// Stop the batch at the next photo (and any AI enlargement in progress).
    pub fn cancel(&self) {
        self.job.cancel();
    }

    #[cfg(test)]
    pub(crate) fn for_test(library_generation: u64, total: usize, job: JobCtl, rx: Receiver<Result<Vec<Value>, String>>) -> Self {
        Self { library_generation, total, job, rx, after: Default::default() }
    }
}

/// Start exporting `items` in the background. Errors per photo are collected, not fatal.
pub fn start(
    app: &mut LightcraftApp,
    items: Vec<PreparedExport>,
    opts: ExportOptions,
    to: Destination,
    after: crate::control::AfterExport,
) -> Result<Value, String> {
    if app.export.is_some() {
        return Err("an export is already running".into());
    }
    let write = app.services.write_shared.clone().ok_or("no background writer")?;
    let total = items.len();
    let job = JobCtl::new();
    job.set_step(0, u32::try_from(total).unwrap_or(u32::MAX));
    // One job: the batch's photo count and the renderer's AI enlargement see the same cancel.
    let worker_ctl = job.clone();
    let (tx, rx) = channel();
    let work = move || {
        let mut w = |path: &str, bytes: &[u8]| write(path, bytes);
        let r = run_batch_with_ctl(
            items,
            &opts,
            &to,
            &mut w,
            &|path| std::path::Path::new(path).exists(),
            false,
            &mut |done, name| {
                worker_ctl.set_step(u32::try_from(done).unwrap_or(u32::MAX), u32::try_from(total).unwrap_or(u32::MAX));
                worker_ctl.set_message(name);
                !worker_ctl.is_cancelled()
            },
            &worker_ctl,
        );
        let _ = tx.send(r);
    };
    #[cfg(not(target_arch = "wasm32"))]
    std::thread::Builder::new()
        .name("export".into())
        .spawn(move || {
            lightcraft_sysmem::set_current_thread_class(lightcraft_sysmem::ThreadClass::Utility);
            work()
        })
        .map_err(|e| e.to_string())?;
    #[cfg(target_arch = "wasm32")]
    work();
    app.export = Some(ExportTask { library_generation: app.session.library_generation, total, job, rx, after });
    Ok(json!({"background": true, "total": total}))
}

/// File ▸ Export with Previous: the selected photos, exported as the last export was. Its folder may
/// be on a network share that no longer answers, so a worker looks for it before the export starts.
pub fn export_previous(app: &mut LightcraftApp) -> Result<Value, String> {
    const CHECK: &str = "Checking previous export folder";
    let prev = app.session.last_export.clone().ok_or("nothing exported yet — use Export…")?;
    let ids = crate::control::export_targets(app);
    let dir = prev.get("dir").and_then(Value::as_str).map(str::trim).unwrap_or_default().to_string();
    if cfg!(target_arch = "wasm32") || dir.is_empty() || ExportOptions::from_json(&prev).same_folder {
        return repeat_export(app, &prev, &ids);
    }
    if !app.tasks.is_running(CHECK) {
        crate::tasks::spawn(
            app,
            CHECK,
            move || folder_is_missing(&dir),
            move |app, ctx, missing| {
                // Another export has run since: these are no longer the previous settings.
                if app.session.last_export.as_ref() != Some(&prev) {
                    return;
                }
                let done = match missing {
                    Ok(true) => {
                        if app.ui.dialog.is_none() {
                            app.ui.dialog = Some(previous_dialog(app, &prev, String::new(), ids));
                        }
                        Err(li_i18n::library::t("The previous export folder is no longer available. Choose another folder.").to_string())
                    }
                    Ok(false) => repeat_export(app, &prev, &ids),
                    Err(e) => Err(e),
                };
                if let Err(e) = done {
                    app.toast_error(ctx, e);
                }
            },
        )?;
    }
    Ok(json!({"background": true}))
}

/// The Export dialog with the params `prev` of an earlier export, for `ids` whatever is selected by the time it is confirmed.
fn previous_dialog(app: &LightcraftApp, prev: &Value, dir: String, ids: Vec<PhotoId>) -> Dialog {
    let mut dlg = new_dialog(dir);
    apply_export_params(&mut dlg, prev, true);
    if let Dialog::Export { photos, .. } = &mut dlg {
        *photos = Some((app.session.library_generation, ids));
    }
    dlg
}

/// Export `ids` with the params `prev` of an earlier export, asking first about files in the way when
/// it did. An error when it has to ask while another dialog is open, whose entries it would discard.
fn repeat_export(app: &mut LightcraftApp, prev: &Value, ids: &[PhotoId]) -> Result<Value, String> {
    let dir = prev.get("dir").and_then(Value::as_str).map(str::to_string).unwrap_or_else(crate::control::default_export_dir);
    let mut dlg = previous_dialog(app, prev, dir, ids.to_vec());
    if !ready_to_export(app, &mut dlg) {
        if app.ui.dialog.is_some() {
            return Err(li_i18n::library::t(
                "Some files already exist in the destination. Close the open dialog and choose Export with Previous again.",
            )
            .to_string());
        }
        app.ui.dialog = Some(dlg);
        return Ok(json!({"needsConflictChoice": true}));
    }
    let mut params = prev.clone();
    if let Some(o) = params.as_object_mut() {
        o.insert("ids".into(), json!(ids));
    }
    crate::control::export_active(app, &params)
}

/// Per frame: when the batch finishes, report it (its progress row is drawn by the Library's task
/// panel, `tasks::progress`). A library change cancels the batch and skips its completion
/// actions.
pub fn poll(app: &mut LightcraftApp, ctx: &egui::Context) {
    let Some(task) = &app.export else { return };
    let library_changed = task.library_generation != app.session.library_generation;
    if library_changed {
        task.cancel();
    }
    match task.rx.try_recv() {
        Ok(r) => {
            let cancelled = task.job.is_cancelled();
            let total = task.total;
            let after = task.after.clone();
            app.export = None;
            let msg = match r {
                Ok(files) => {
                    let ok = files.iter().filter(|f| f.get("path").is_some()).count();
                    let failed: Vec<&Value> = files.iter().filter(|f| f.get("error").is_some()).collect();
                    let skipped = files.iter().filter(|f| f.get("skipped").is_some()).count();
                    let mut m = li_i18n::tr_format!("Exported {ok} of {total} photo{}", if total == 1 { "" } else { "s" }, ok = ok, total = total);
                    if skipped > 0 {
                        m += &li_i18n::tr_format!(" · {skipped} skipped (file exists)", skipped = skipped);
                    }
                    if let Some(first) = failed.first() {
                        m += &li_i18n::tr_format!(" · {} failed: {}", failed.len(), first["error"].as_str().unwrap_or("error"));
                    }
                    // what the files leave out (a People mask still asking for its person), once each
                    let mut warnings: Vec<&str> = Vec::new();
                    for w in files.iter().filter_map(|f| f["warnings"].as_array()).flatten().filter_map(Value::as_str) {
                        if !warnings.contains(&w) {
                            warnings.push(w);
                            m += &format!(" · {w}");
                        }
                    }
                    if cancelled {
                        m += " · cancelled";
                    }
                    if library_changed {
                        m += " · library changed; completion actions were skipped";
                    } else if let Some(note) = after.run(app, &files) {
                        m += &format!(" · {note}");
                    }
                    app.last_export_result = Some(json!({"files": files, "cancelled": cancelled, "libraryChanged": library_changed}));
                    m
                }
                Err(e) => e,
            };
            app.toast(ctx, msg);
        }
        Err(std::sync::mpsc::TryRecvError::Empty) => {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
        Err(std::sync::mpsc::TryRecvError::Disconnected) => {
            app.export = None;
            app.toast(ctx, li_i18n::library::t("Export stopped unexpectedly"));
        }
    }
}

#[cfg(test)]
mod library_origin_tests {
    use super::*;
    use std::sync::{Arc, atomic::Ordering};

    #[test]
    fn library_origin_export_never_runs_completion_actions_in_another_library() {
        let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Default::default());
        let (tx, rx) = channel();
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen = calls.clone();
        app.services.reveal = Some(Box::new(move |_| {
            seen.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }));
        let job = JobCtl::new();
        app.export = Some(ExportTask {
            library_generation: app.session.library_generation,
            total: 1,
            job: job.clone(),
            rx,
            after: crate::control::AfterExport { add_to_library: true, add_to_stack: true, after: "showInFolder".into(), app: String::new() },
        });
        assert!(crate::panels::settings::open_library(&mut app, &json!({"path":"unused-export-library"})).is_err());
        app.session
            .open_library_in(
                lightcraft_engine::library::LibraryStores {
                    dir: "other-library".into(),
                    catalog: Box::new(lightcraft_catalog::MemStore::new()),
                    files: Box::new(lightcraft_catalog::MemStore::new()),
                    on_disk: false,
                },
                false,
            )
            .unwrap();
        let before = serde_json::to_value(&app.session.catalog).unwrap();
        tx.send(Ok(vec![json!({"path":"original-export.png","photo":1})])).unwrap();
        poll(&mut app, &egui::Context::default());
        assert!(app.export.is_none());
        assert!(job.is_cancelled());
        assert_eq!(calls.load(Ordering::Relaxed), 0);
        assert_eq!(serde_json::to_value(&app.session.catalog).unwrap(), before);
        assert!(app.session.undo.is_empty());
        assert_eq!(app.last_export_result.as_ref().unwrap()["libraryChanged"], true);
    }

    #[test]
    fn a_renamed_export_folder_prompts_for_a_replacement() {
        let base = std::env::temp_dir().join(format!("lc-renamed-export-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let previous = base.join("exports");
        std::fs::create_dir_all(&previous).unwrap();
        std::fs::rename(&previous, base.join("renamed")).unwrap();
        let wrote = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let writer = wrote.clone();
        let services = crate::Services {
            write: Some(Box::new(move |_, _| {
                writer.store(true, Ordering::Relaxed);
                Ok(())
            })),
            ..Default::default()
        };
        let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), services);
        app.session.last_export = Some(json!({"dir": previous, "format": "png", "width": 32}));
        let visible = app.session.visible_cloned();
        let first = visible[0];
        app.run("library.select", json!({"ids": [first]})).unwrap();

        assert_eq!(app.run("app.exportPrevious", json!({})), Ok(json!({"background": true})));
        app.run("library.select", json!({"ids": [visible[1]]})).unwrap();
        assert!(crate::tasks::wait(&mut app, &egui::Context::default(), std::time::Duration::from_secs(60)));
        assert!(!wrote.load(Ordering::Relaxed), "no files go to the old folder");
        assert!(
            matches!(&app.ui.dialog, Some(crate::state::Dialog::Export { opts, dir, .. }) if dir.is_empty() && opts.format.extension() == "png"),
            "{:?}",
            app.ui.dialog
        );
        let mut draft = app.ui.dialog.take().unwrap();
        let replacement = base.join("renamed").to_string_lossy().into_owned();
        let Dialog::Export { dir, photos, .. } = &mut draft else { panic!("expected the replacement Export dialog") };
        assert_eq!(*photos, Some((app.session.library_generation, vec![first])));
        *dir = replacement.clone();
        let result = crate::panels::dialogs::confirm_dialog(&mut app, &draft).unwrap();
        let original = std::path::Path::new(&app.session.catalog.photo(first).unwrap().file_name).file_stem().unwrap().to_string_lossy().into_owned();
        let files = result["files"].as_array().unwrap();
        assert_eq!(files.len(), 1);
        assert!(files[0]["path"].as_str().is_some_and(|path| path.ends_with(&format!("{original}.png"))), "{files:?}");
        assert!(wrote.load(Ordering::Relaxed));
        app.run("dialog.export", json!({})).unwrap();
        assert!(matches!(&app.ui.dialog, Some(Dialog::Export { dir, photos: None, .. }) if *dir == replacement), "{:?}", app.ui.dialog);
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn files_in_the_way_leave_a_dialog_opened_during_the_folder_check() {
        let base = std::env::temp_dir().join(format!("lc-export-previous-dialog-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Default::default());
        let prev = json!({"dir": base, "format": "png", "askExisting": true});
        let ids = crate::control::export_targets(&mut app);
        let to = Destination { dir: base.to_string_lossy().into_owned(), exact: None };
        let planned = lightcraft_engine::export::planned_paths(&app.session.catalog, &ids, &ExportOptions::from_json(&prev), &to);
        std::fs::write(planned[0].as_ref().unwrap(), b"existing export").unwrap();
        app.session.last_export = Some(prev);

        assert_eq!(app.run("app.exportPrevious", json!({})), Ok(json!({"background": true})));
        let open = Some(crate::state::Dialog::NewAlbum { name: "Half typed".into(), folder: false });
        app.ui.dialog = open.clone();
        assert!(crate::tasks::wait(&mut app, &egui::Context::default(), std::time::Duration::from_secs(60)));
        assert_eq!(app.ui.dialog, open);
        let toast = &app.ui.toast.as_ref().unwrap().0;
        assert!(toast.contains("choose Export with Previous again"), "{toast}");
        std::fs::remove_dir_all(&base).unwrap();
    }

    /// An export's warnings are said with its summary, once each however many photos had them.
    #[test]
    fn export_warnings_are_said_once_each() {
        let mut app = LightcraftApp::new(lightcraft_engine::Session::new(), Default::default());
        let (tx, rx) = channel();
        app.export =
            Some(ExportTask { library_generation: app.session.library_generation, total: 2, job: JobCtl::new(), rx, after: Default::default() });
        let warned = json!(["Mask 1: choose the person to include it"]);
        tx.send(Ok(vec![json!({"path": "a.png", "photo": 1, "warnings": warned}), json!({"path": "b.png", "photo": 2, "warnings": warned})]))
            .unwrap();
        poll(&mut app, &egui::Context::default());
        let toast = &app.ui.toast.as_ref().unwrap().0;
        assert_eq!(toast.matches("Mask 1: choose the person to include it").count(), 1, "{toast}");
    }

    #[test]
    fn shared_shell_export_poll_keeps_completion_and_failure_when_modal() {
        for fail in [false, true] {
            let mut app = LightcraftApp::new(lightcraft_engine::Session::new(), Default::default());
            app.host_modal = true;
            app.ui.dialog = Some(crate::state::Dialog::Settings { tab: "interface".into() });
            let dialog = app.ui.dialog.clone();
            let (tx, rx) = channel();
            let job = JobCtl::new();
            app.export =
                Some(ExportTask { library_generation: app.session.library_generation, total: 1, job: job.clone(), rx, after: Default::default() });
            let ctx = egui::Context::default();
            poll(&mut app, &ctx);
            assert!(app.export.is_some());
            assert!(!job.is_cancelled());
            assert!(crate::widgets::take_registry(&ctx).is_empty(), "only interactive progress paint is suspended");
            tx.send(if fail { Err("injected export failure".into()) } else { Ok(vec![json!({"path":"already-written.png","photo":1})]) }).unwrap();
            poll(&mut app, &ctx);
            assert!(app.export.is_none());
            assert_eq!(app.ui.dialog, dialog);
            assert!(!job.is_cancelled());
            if fail {
                assert!(app.ui.toast.as_ref().unwrap().0.contains("injected export failure"));
            } else {
                assert_eq!(app.last_export_result.as_ref().unwrap()["files"][0]["path"], "already-written.png");
            }
        }
    }
}
