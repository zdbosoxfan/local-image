//! Tells the host while a job the user started needs the machine to stay awake.

use std::sync::atomic::Ordering;

use crate::LightcraftApp;

/// Told `true` when such a job starts and `false` once none runs: only on a change, on the UI thread.
pub type KeepAwakeFn = Box<dyn FnMut(bool)>;

/// Whether a job the user is waiting for runs. The watched folder's Auto Import isn't one, and a
/// preview build that waits for AC power (`conserving`) makes no progress to stay awake for.
fn needed(app: &LightcraftApp, conserving: bool) -> bool {
    app.export.is_some()
        || app.import.as_ref().is_some_and(|import| !import.auto)
        || (!conserving && app.session.preview_build.as_ref().is_some_and(|build| !build.finished.load(Ordering::Relaxed)))
}

/// Per frame, after the jobs' own polls. While a job holds, a frame every second notices its end
/// even when nothing else repaints the window.
pub(crate) fn sync(app: &mut LightcraftApp, ctx: &egui::Context) {
    let needed = needed(app, lightcraft_sysmem::power::conserving());
    let Some(keep_awake) = app.services.keep_awake.as_mut() else { return };
    if needed {
        ctx.request_repaint_after(std::time::Duration::from_secs(1));
    }
    if needed != app.kept_awake {
        app.kept_awake = needed;
        keep_awake(needed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Services, export_task::ExportTask, headless::Headless, import::ImportTask};
    use lightcraft_engine::{Session, cmd::previews::PreviewBuild};
    use lightcraft_sysmem::JobCtl;
    use serde_json::json;
    use std::{cell::RefCell, rc::Rc, sync::Arc, sync::mpsc::channel};

    #[test]
    fn the_host_hears_once_when_an_export_starts_and_once_when_it_ends() {
        let told = Rc::new(RefCell::new(Vec::new()));
        let sink = told.clone();
        let services = Services { keep_awake: Some(Box::new(move |needed| sink.borrow_mut().push(needed))), ..Default::default() };
        let mut h = Headless::new(LightcraftApp::new(Session::new(), services), [900.0, 700.0], 1.0);
        // Under a host dialog, as in Compositing, only `background_tick` runs.
        for host_modal in [false, true] {
            told.borrow_mut().clear();
            h.app.host_modal = host_modal;
            let (tx, rx) = channel();
            h.app.export = Some(ExportTask::for_test(h.app.session.library_generation, 1, JobCtl::new(), rx));
            h.step();
            h.step();
            assert_eq!(*told.borrow(), [true], "host_modal: {host_modal}");
            tx.send(Ok(vec![])).unwrap();
            h.step();
            h.step();
            assert_eq!(*told.borrow(), [true, false], "host_modal: {host_modal}");
        }
    }

    #[test]
    fn auto_import_and_a_preview_build_paused_on_battery_let_the_machine_sleep() {
        let mut app = LightcraftApp::new(Session::new(), Services::default());
        app.session.preview_build = Some(Arc::new(PreviewBuild { total: 1, ..Default::default() }));
        assert!(needed(&app, false));
        assert!(!needed(&app, true));
        app.session.preview_build = None;
        let import = ImportTask::new(vec![], json!({}), app.session.library_generation, false);
        app.import = Some(import.auto());
        assert!(!needed(&app, false));
        app.import = Some(ImportTask::new(vec![], json!({}), app.session.library_generation, false));
        assert!(needed(&app, true));
    }
}
