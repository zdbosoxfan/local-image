//! Downloads running in the background, by key, shared by every surface that starts, shows or
//! cancels one: the editor's AI settings, the Library's model sheet and the engine's `ai.model.*`
//! commands see the same entries. An on-device model's download is keyed [`on_device_key`]; a
//! ComfyUI preset's by the preset id.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, PoisonError};

use crate::comfy::JobControl;

/// A download in flight, or the last one under its key once it ended.
#[derive(Clone, Default)]
pub struct Download {
    pub done: u64,
    pub total: u64,
    /// The file being fetched.
    pub file: String,
    pub error: Option<String>,
    pub finished: bool,
    pub ctl: JobControl,
}

static JOBS: Mutex<BTreeMap<String, Download>> = Mutex::new(BTreeMap::new());

/// Every download, by key.
pub fn jobs() -> &'static Mutex<BTreeMap<String, Download>> {
    &JOBS
}

fn lock() -> MutexGuard<'static, BTreeMap<String, Download>> {
    JOBS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The download under `key`, as it stands now.
pub fn job(key: &str) -> Option<Download> {
    lock().get(key).cloned()
}

/// Changes the download under `key`, if there is one.
pub fn update(key: &str, change: impl FnOnce(&mut Download)) {
    if let Some(d) = lock().get_mut(key) {
        change(d);
    }
}

/// The key of on-device model `id`'s download.
pub fn on_device_key(id: &str) -> String {
    format!("seg:{id}")
}

/// Runs `work` on a background thread named `thread` as the download under `key`, starting from
/// `entry`; false when one under `key` is still running. The entry is marked finished, with
/// `work`'s error, when it returns; then `ended` runs.
pub fn spawn(
    key: String,
    entry: Download,
    thread: &str,
    work: impl FnOnce(&JobControl) -> anyhow::Result<()> + Send + 'static,
    ended: impl FnOnce() + Send + 'static,
) -> bool {
    let ctl = entry.ctl.clone();
    {
        let mut jobs = lock();
        if jobs.get(&key).is_some_and(|d| !d.finished) {
            return false;
        }
        jobs.insert(key.clone(), entry);
    }
    let k = key.clone();
    let spawned = std::thread::Builder::new().name(thread.into()).spawn(move || {
        lightcraft_sysmem::set_current_thread_class(lightcraft_sysmem::ThreadClass::Background);
        let r = work(&ctl);
        update(&k, |d| {
            d.finished = true;
            d.error = r.err().map(|e| format!("{e:#}"));
        });
        ended();
    });
    if let Err(e) = spawned {
        update(&key, |d| {
            d.finished = true;
            d.error = Some(format!("could not start the download: {e}"));
        });
    }
    true
}

/// Downloads on-device model `spec` into `models_dir` in the background, under
/// [`on_device_key`]; false when that download is running already.
pub fn start_on_device(spec: &'static li_seg::ModelSpec, models_dir: PathBuf, ended: impl FnOnce() + Send + 'static) -> bool {
    let key = on_device_key(spec.id);
    let entry = Download { total: spec.download_bytes(), file: spec.file.to_owned(), ..Default::default() };
    let progress_key = key.clone();
    let work = move |ctl: &JobControl| crate::inventory::download_on_device(spec, &models_dir, ctl, &|done| update(&progress_key, |d| d.done = done));
    spawn(key, entry, "seg-download", work, ended)
}

/// Asks the running download under `key` to stop; false when none runs.
pub fn cancel(key: &str) -> bool {
    lock().get(key).filter(|d| !d.finished).map(|d| d.ctl.cancel()).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_running_key_is_not_started_twice_and_cancel_reaches_its_work() {
        let key = "test:jobs-once".to_owned();
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let (ended_tx, ended) = std::sync::mpsc::channel();
        let work = move |ctl: &JobControl| {
            wait.recv().ok();
            ctl.check()
        };
        assert!(spawn(key.clone(), Download { total: 10, ..Default::default() }, "test-download", work, move || ended_tx.send(()).unwrap()));
        assert!(!spawn(key.clone(), Download::default(), "test-download", |_| Ok(()), || {}), "the first one still runs");
        update(&key, |d| d.done = 4);
        assert_eq!(job(&key).map(|d| (d.done, d.total, d.finished)), Some((4, 10, false)));
        assert!(cancel(&key));
        go.send(()).unwrap();
        ended.recv().unwrap();
        let d = job(&key).unwrap();
        assert!(d.finished && d.error.as_deref() == Some("Cancelled"), "the work saw the cancel");
        assert!(!cancel(&key), "nothing runs under the key now");
        jobs().lock().unwrap().remove(&key);
    }
}
