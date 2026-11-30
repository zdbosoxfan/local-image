//! The import review dialog (File → Import Photos… / Import from Folder… / Import from Device):
//! the source it scanned (a scanned folder is *not* added to Local), the files found under it as
//! a grid of thumbnails with checkboxes (duplicates marked and unchecked), the destination (add in
//! place / copy or move into the library's `Originals/` or a chosen folder, filed by day, by month,
//! into one folder or by a custom folder template, optionally renamed), an album
//! (existing or new), a preset and keywords to apply. Importing runs on a worker thread (files are
//! probed, copied or moved there) and its batches join the catalog between frames, with a progress
//! window and Cancel. Adjacent batches form one undo step; edits between batches stay separate.

use egui::{Align2, Color32, Rect, Sense, Stroke, StrokeKind, pos2, vec2};
use lightcraft_engine::import::{ImportCandidate, ScanInput, ScanOutput, ScanProgress, scan_with};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::atomic::Ordering;

use crate::LightcraftApp;
use crate::render::Slot;
use crate::theme::Tokens;
use crate::widgets::register;

/// Files per batch (each batch joins the catalog as it is ready, so the progress window updates).
pub(crate) const BATCH: usize = 8;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ImportDialog {
    /// The files / folders that were scanned (shown as the source).
    pub sources: Vec<String>,
    pub candidates: Vec<ImportCandidate>,
    pub checked: Vec<bool>,
    /// Copy into the library (else add in place).
    pub copy: bool,
    /// With `copy`: move instead — the originals are removed from the source once each copy is
    /// verified and catalogued (`library.import` mode `move`).
    pub move_files: bool,
    /// Existing album to add to.
    pub album: Option<u64>,
    /// …or a new album with this name.
    pub new_album: String,
    /// Preset id ("" = none).
    pub preset: String,
    /// Comma-separated keywords.
    pub keywords: String,
    /// Copy: destination folder ("" = the library's Originals/).
    pub destination: String,
    /// Copy: `date` (YYYY/YYYY-MM-DD), `month`, `flat` or `custom` ([`ImportDialog::folder_template`]).
    pub organize: String,
    /// Copy, `custom`: the folder template, e.g. `{date:%Y}/{date:%Y%m%d}`.
    pub folder_template: String,
    /// Copy: file-name template for the copies ("" = keep the names).
    pub rename: String,
    /// Metadata preset name ("" = none).
    pub metadata_preset: String,
    /// Copy: raws are copied as DNG.
    pub dng: bool,
    pub previews: String,
    pub second_copy_enabled: bool,
    pub second_copy: String,
    /// Per candidate: the library already has it in Recently Deleted ([`ImportDialog::set_trashed`]):
    /// importing it restores that photo with its edits (the engine's default `onDeleted: restore`).
    pub trashed: Vec<bool>,
}

/// Import choices remembered across reviews and launches; sources and Library ids stay per import.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ImportPreferences {
    pub copy: bool,
    pub move_files: bool,
    pub preset: String,
    pub keywords: String,
    pub destination: String,
    pub organize: String,
    pub folder_template: String,
    pub rename: String,
    pub metadata_preset: String,
    pub dng: bool,
    pub previews: String,
    pub second_copy_enabled: bool,
    pub second_copy: String,
}
impl ImportPreferences {
    pub fn from_dialog(d: &ImportDialog) -> Self {
        Self {
            copy: d.copy,
            move_files: d.move_files,
            preset: d.preset.clone(),
            keywords: d.keywords.clone(),
            destination: d.destination.clone(),
            organize: d.organize.clone(),
            folder_template: d.folder_template.clone(),
            rename: d.rename.clone(),
            metadata_preset: d.metadata_preset.clone(),
            dng: d.dng,
            previews: d.previews.clone(),
            second_copy_enabled: d.second_copy_enabled,
            second_copy: d.second_copy.clone(),
        }
    }
    pub fn review(&self, candidates: Vec<ImportCandidate>) -> ImportDialog {
        ImportDialog {
            copy: self.copy,
            move_files: self.move_files,
            preset: self.preset.clone(),
            keywords: self.keywords.clone(),
            destination: self.destination.clone(),
            organize: self.organize.clone(),
            folder_template: self.folder_template.clone(),
            rename: self.rename.clone(),
            metadata_preset: self.metadata_preset.clone(),
            dng: self.dng,
            previews: self.previews.clone(),
            second_copy_enabled: self.second_copy_enabled,
            second_copy: self.second_copy.clone(),
            ..ImportDialog::new(candidates)
        }
    }
}

impl ImportDialog {
    pub fn new(candidates: Vec<ImportCandidate>) -> Self {
        let checked = candidates.iter().map(|c| c.duplicate.is_none() && c.error.is_none()).collect();
        ImportDialog { candidates, checked, ..Default::default() }
    }
    /// Mark the candidates whose photo is in Recently Deleted and check them: importing such a file
    /// brings the photo back (upstream LightCraft 3285e02, issue #706), so a photo deleted by mistake
    /// returns by importing its file again.
    pub fn set_trashed(&mut self, trashed: Vec<bool>) {
        self.trashed = trashed;
        for i in 0..self.candidates.len() {
            if self.is_trashed(i)
                && let Some(c) = self.checked.get_mut(i)
            {
                *c = self.candidates[i].error.is_none();
            }
        }
    }
    /// A duplicate of a photo in Recently Deleted (restored by the import).
    pub fn is_trashed(&self, i: usize) -> bool {
        self.trashed.get(i).copied().unwrap_or(false) && self.candidates.get(i).is_some_and(|c| c.duplicate.is_some())
    }
    /// Candidate `i` is a file whose photo is only browsed (Local): the scan offers it (it isn't in the
    /// library). Importing it brings that record into the library where the file is, whatever the
    /// transfer mode.
    pub fn is_browsed(&self, i: usize) -> bool {
        self.candidates.get(i).is_some_and(|c| c.error.is_none() && c.duplicate.is_none() && c.local)
    }
    /// Candidate `i` can be checked: a readable file the library doesn't have, or one whose photo
    /// is in Recently Deleted. A browsed photo can't be copied or moved: the engine would add it in
    /// place, so copying leaves it out.
    pub fn importable(&self, i: usize) -> bool {
        self.candidates.get(i).is_some_and(|c| c.error.is_none() && (c.duplicate.is_none() || self.is_trashed(i)))
            && !(self.copy && self.candidates.get(i).is_some_and(|c| c.local))
    }
    pub fn selected_paths(&self) -> Vec<String> {
        (0..self.candidates.len())
            .filter(|&i| self.checked.get(i).copied().unwrap_or(false) && self.importable(i))
            .map(|i| self.candidates[i].path.clone())
            .collect()
    }
    /// The `organize` param of `library.import` (`None` = the default, by day); an unusable
    /// custom folder template is an error.
    pub fn organize_param(&self) -> Result<Option<String>, String> {
        match self.organize.as_str() {
            "" => Ok(None),
            "custom" => {
                let t = self.folder_template.trim();
                if let Some(e) = lightcraft_engine::rename::folder_template_error(t) {
                    return Err(e);
                }
                // a plain folder name ("Imports") is a one-level template too
                Ok(Some(if t.contains(['{', '/', '\\']) { t.to_string() } else { format!("{t}/") }))
            }
            o => Ok(Some(o.to_string())),
        }
    }
    /// Keywords or a preset are set while a checked browsed photo would join the library as it is:
    /// the engine applies them to new files only, so the review says so.
    fn options_skip_browsed(&self) -> bool {
        let has_options = !self.keywords().is_empty() || !self.preset.is_empty() || !self.metadata_preset.is_empty();
        has_options && !self.copy && (0..self.candidates.len()).any(|i| self.checked.get(i).copied().unwrap_or(false) && self.is_browsed(i))
    }
    fn keywords(&self) -> Vec<String> {
        self.keywords.split(',').map(str::trim).filter(|k| !k.is_empty()).map(str::to_string).collect()
    }
}

/// A running import (see the module docs). The file-system work — expanding folders, probing,
/// reading sidecars, copying or placing files — runs on a worker thread
/// ([`lightcraft_engine::import::ImportJob`]); each batch it readies is added to the catalog on the
/// UI thread between frames, so a slow drive never stalls the window.
#[derive(Debug, Default)]
pub struct ImportTask {
    group: u64,
    library_generation: u64,
    selection0: Option<lightcraft_engine::Selection>,
    /// Files and folders to import (handed to the worker when the task starts).
    queue: Vec<String>,
    pub total: usize,
    pub done: usize,
    params: Value,
    pub imported: usize,
    /// Photos brought back from Recently Deleted (their files were imported again).
    pub restored: usize,
    pub duplicates: usize,
    /// The library photos the skipped duplicates match (shown when nothing new was added).
    existing: Vec<u64>,
    pub failed: usize,
    second_copy_failed: usize,
    /// Move: originals moved, and sources left in place (reported by the engine with a reason).
    pub moved: usize,
    pub kept: usize,
    first: Option<u64>,
    preview_ids: Vec<u64>,
    /// Reading a folder for the Local view: the photos stay out of the library, and nothing is
    /// selected or announced as added.
    browse: bool,
    /// Cancel was pressed: no further files are started; batches already readied are added.
    pub cancelled: bool,
    /// Auto Import (the watched folder): the selection stays as it is, a short toast when done.
    auto: bool,
    run: Option<ImportRun>,
}

impl ImportTask {
    /// An import of `paths` (files or folders) with `library.import` params (without `paths`).
    pub fn new(paths: Vec<String>, params: Value, library_generation: u64, browse: bool) -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        ImportTask {
            group: NEXT.fetch_add(1, Ordering::Relaxed),
            library_generation,
            total: paths.len(),
            queue: paths,
            params,
            browse,
            ..Default::default()
        }
    }

    /// An Auto Import (see [`ImportTask::auto`]).
    pub fn auto(mut self) -> Self {
        self.auto = true;
        // a photo deleted from the library doesn't come back on its own because its file is still
        // in the watched folder
        if let Some(p) = self.params.as_object_mut() {
            p.insert("onDeleted".into(), json!("skip"));
        }
        self
    }

    /// `{done, total, imported, cancelled}` for `ui.inspect`.
    pub fn status(&self) -> Value {
        json!({"done": self.done, "total": self.total, "imported": self.imported, "cancelled": self.cancelled})
    }
}

/// Where an import's batches are readied: a worker thread, or (browser build: no threads, and no
/// slow drives) inline, one batch per frame.
enum Runner {
    #[cfg(not(target_arch = "wasm32"))]
    Thread(std::sync::mpsc::Receiver<PendingImport>),
    #[cfg(target_arch = "wasm32")]
    Inline { job: Box<lightcraft_engine::import::ImportJob>, queue: Vec<String>, files: Option<std::collections::VecDeque<String>> },
}

/// A readied Move must roll back if its receiver disappears, including the race
/// between a successful send and dropping the receiver. Copies follow engine policy.
#[cfg(not(target_arch = "wasm32"))]
struct PendingImport(Option<lightcraft_engine::import::Prepared>);

#[cfg(not(target_arch = "wasm32"))]
impl Drop for PendingImport {
    fn drop(&mut self) {
        if let Some(prepared) = &self.0 {
            prepared.rollback();
        }
    }
}

struct ImportRun {
    runner: Runner,
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    total: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    done: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    opts: lightcraft_engine::import::ImportOptions,
    now: String,
    album: Option<u64>,
    album_name: Option<String>,
}

impl std::fmt::Debug for ImportRun {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImportRun").field("cancel", &self.cancel.load(Ordering::Relaxed)).finish()
    }
}

impl Drop for ImportRun {
    /// A dropped import (replaced, or the app closing) stops its worker at the next file.
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl ImportRun {
    fn start(
        job: lightcraft_engine::import::ImportJob,
        queue: Vec<String>,
        album: Option<u64>,
        album_name: Option<String>,
        ctx: &egui::Context,
    ) -> Result<Self, String> {
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (total, done) = (job.total.clone(), job.done.clone());
        let (opts, now) = (job.opts.clone(), job.now().to_string());
        let runner = Self::spawn(job, queue, cancel.clone(), ctx)?;
        Ok(ImportRun { runner, cancel, total, done, opts, now, album, album_name })
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn spawn(
        mut job: lightcraft_engine::import::ImportJob,
        queue: Vec<String>,
        cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
        ctx: &egui::Context,
    ) -> Result<Runner, String> {
        let (tx, rx) = std::sync::mpsc::channel();
        let ctx = ctx.clone();
        let work = move || {
            lightcraft_sysmem::set_current_thread_class(lightcraft_sysmem::ThreadClass::Utility);
            let files = job.expand(&queue);
            for chunk in files.chunks(BATCH) {
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                let prepared = match lightcraft_engine::guard::catch("import", || job.prepare_files(chunk.to_vec(), &cancel)) {
                    Ok(p) => p,
                    Err(_) => break, // logged; the files readied so far are added
                };
                if tx.send(PendingImport(Some(prepared))).is_err() {
                    // The unsent payload rolls back the Move on drop.
                    break;
                }
                ctx.request_repaint();
            }
            ctx.request_repaint();
        };
        std::thread::Builder::new().name("lc-import".into()).spawn(work).map(|_| Runner::Thread(rx)).map_err(|e| format!("could not start: {e}"))
    }

    #[cfg(target_arch = "wasm32")]
    fn spawn(
        job: lightcraft_engine::import::ImportJob,
        queue: Vec<String>,
        _cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
        _ctx: &egui::Context,
    ) -> Result<Runner, String> {
        Ok(Runner::Inline { job: Box::new(job), queue, files: None })
    }

    /// Readied batches (at most a few per frame). `None` once the worker is done.
    fn next_batches(&mut self) -> Option<Vec<lightcraft_engine::import::Prepared>> {
        match &mut self.runner {
            #[cfg(not(target_arch = "wasm32"))]
            Runner::Thread(rx) => {
                let mut out = Vec::new();
                while out.len() < 4 {
                    match rx.try_recv() {
                        Ok(mut p) => {
                            if let Some(prepared) = p.0.take() {
                                out.push(prepared);
                            }
                        }
                        Err(std::sync::mpsc::TryRecvError::Empty) => return Some(out),
                        Err(std::sync::mpsc::TryRecvError::Disconnected) => return if out.is_empty() { None } else { Some(out) },
                    }
                }
                Some(out)
            }
            #[cfg(target_arch = "wasm32")]
            Runner::Inline { job, queue, files } => {
                if self.cancel.load(Ordering::Relaxed) {
                    return None;
                }
                if files.is_none() {
                    *files = Some(job.expand(queue).into());
                    return Some(Vec::new());
                }
                let Some(files) = files.as_mut() else { return None };
                if files.is_empty() {
                    return None;
                }
                let n = files.len().min(BATCH);
                let batch: Vec<String> = files.drain(..n).collect();
                Some(vec![job.prepare_files(batch, &self.cancel)])
            }
        }
    }
}

/// A folder scan running on a worker thread (a network share can take minutes to read; the
/// window must keep answering meanwhile).
pub struct ScanTask {
    library_generation: u64,
    progress: std::sync::Arc<ScanProgress>,
    rx: std::sync::mpsc::Receiver<Result<ScanOutput, String>>,
    /// Open the review with "copy into the library" checked (a camera / card).
    pub copy: bool,
    /// Browsing a folder (Local): the photos are read in place instead of opening the review.
    browse: bool,
    /// What is being scanned (the review's source).
    sources: Vec<String>,
    scoped: bool,
    scoped_ready: Option<ScopedBrowseReady>,
}

struct ScopedBrowseReady {
    photos: std::collections::VecDeque<(String, lightcraft_engine::media::ProbeInfo)>,
    existing: std::collections::HashSet<String>,
}

/// A capability-backed scan submitted to the host's bounded worker. The UI owns only its
/// result receiver and cancellation flag; actual source reads never run during admission.
pub struct ScopedScanJob {
    pub input: ScanInput,
    pub files: Vec<String>,
    pub progress: std::sync::Arc<ScanProgress>,
    pub reply: std::sync::mpsc::Sender<Result<ScanOutput, String>>,
}

pub fn can_browse(app: &LightcraftApp) -> Result<(), String> {
    if app.scan.as_ref().is_some_and(|task| !task.browse) || app.import.as_ref().is_some_and(|task| !task.browse) {
        return Err("an import is running".into());
    }
    Ok(())
}

/// Admit an explicit capability-enumerated folder without filesystem work. Results use the
/// ordinary scan generation/cancellation guard and join Local in bounded metadata-only batches.
pub fn browse_scoped(
    app: &mut LightcraftApp,
    folder: String,
    files: Vec<String>,
    submit: impl FnOnce(ScopedScanJob) -> Result<(), String>,
) -> Result<(), String> {
    can_browse(app)?;
    let (input, _) = ScanInput::new(&mut app.session, &files);
    let progress = std::sync::Arc::new(ScanProgress::default());
    let (reply, rx) = std::sync::mpsc::channel();
    submit(ScopedScanJob { input, files, progress: progress.clone(), reply })?;
    if let Some(previous) = app.scan.take() {
        previous.progress.cancel.store(true, Ordering::Relaxed);
    }
    app.import = None;
    app.session.browse = Some(lightcraft_engine::Browse { path: folder, subfolders: false });
    app.session.source = lightcraft_engine::LibrarySource::Folder;
    app.scan = Some(ScanTask {
        library_generation: app.session.library_generation,
        progress,
        rx,
        copy: false,
        browse: true,
        sources: Vec::new(),
        scoped: true,
        scoped_ready: None,
    });
    app.renderer.forget_imports();
    Ok(())
}

impl Drop for ScanTask {
    fn drop(&mut self) {
        self.progress.cancel.store(true, Ordering::Relaxed);
    }
}

/// Scan `paths` in the background, then open the review dialog (see [`poll_scan`]).
pub fn open(app: &mut LightcraftApp, paths: Vec<String>) -> Result<Value, String> {
    if app.import.is_some() {
        return Err(li_i18n::library::t("An import is running").into());
    }
    if app.scan.is_some() {
        return Err("a scan is already running".into());
    }
    let sources = paths.clone();
    let (input, paths) = ScanInput::new(&mut app.session, &paths);
    let progress = std::sync::Arc::new(ScanProgress::default());
    let (tx, rx) = std::sync::mpsc::channel();
    let p = progress.clone();
    let job = move || {
        let _ = tx.send(lightcraft_engine::guard::catch("Scan", || scan_with(input, &paths, &p)));
    };
    #[cfg(not(target_arch = "wasm32"))]
    std::thread::spawn(job);
    #[cfg(target_arch = "wasm32")]
    job();
    app.scan = Some(ScanTask {
        library_generation: app.session.library_generation,
        progress,
        rx,
        copy: false,
        browse: false,
        sources,
        scoped: false,
        scoped_ready: None,
    });
    Ok(json!({"scanning": true}))
}

/// Show a folder's photos in the Local view (`library.browse` from the UI): the view switches at
/// once, the folder is listed and read on a worker thread (a network share can take minutes),
/// and the photos then join the view in small batches under a progress window. A browse already
/// running is replaced; the import review's scan is not.
pub fn browse(app: &mut LightcraftApp, path: &str, subfolders: Option<bool>) -> Result<Value, String> {
    let dir = std::path::absolute(std::path::Path::new(path)).map_err(|e| e.to_string())?;
    if !dir.is_dir() {
        return Err(format!("{path}: not a folder"));
    }
    can_browse(app)?;
    let dir_s = dir.to_string_lossy().trim_end_matches(['/', '\\']).to_string();
    let subfolders = subfolders.unwrap_or_else(|| app.session.browse.as_ref().is_some_and(|b| b.subfolders));
    let running = app.scan.as_ref().is_some_and(|t| t.browse) || app.import.as_ref().is_some_and(|t| t.browse);
    if running && app.session.browse.as_ref().is_some_and(|b| b.path == dir_s && b.subfolders == subfolders) {
        // already reading this folder: clicking it again must not restart the progress
        app.session.source = lightcraft_engine::LibrarySource::Folder;
        return Ok(json!({"path": dir_s, "subfolders": subfolders, "scanning": true}));
    }
    if let Some(t) = app.scan.take() {
        t.progress.cancel.store(true, Ordering::Relaxed);
    }
    app.import = None;
    app.session.browse = Some(lightcraft_engine::Browse { path: dir_s.clone(), subfolders });
    app.session.source = lightcraft_engine::LibrarySource::Folder;
    let (input, _) = ScanInput::new(&mut app.session, std::slice::from_ref(&dir_s));
    let progress = std::sync::Arc::new(ScanProgress::default());
    let (tx, rx) = std::sync::mpsc::channel();
    let p = progress.clone();
    let root = dir_s.clone();
    let job = move || {
        let files: Vec<String> = if subfolders {
            lightcraft_engine::import::expand(&[root], None)
        } else {
            let mut v: Vec<String> = std::fs::read_dir(&root)
                .map(|rd| {
                    rd.flatten()
                        .map(|e| e.path())
                        .filter(|f| {
                            f.is_file()
                                && lightcraft_engine::import::is_supported(f)
                                && !f.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.'))
                        })
                        .map(|f| f.to_string_lossy().to_string())
                        .collect()
                })
                .unwrap_or_default();
            v.sort();
            v
        };
        let _ = tx.send(lightcraft_engine::guard::catch("Scan", || scan_with(input, &files, &p)));
    };
    #[cfg(not(target_arch = "wasm32"))]
    std::thread::spawn(job);
    #[cfg(target_arch = "wasm32")]
    job();
    app.scan = Some(ScanTask {
        library_generation: app.session.library_generation,
        progress,
        rx,
        copy: false,
        browse: true,
        sources: Vec::new(),
        scoped: false,
        scoped_ready: None,
    });
    app.renderer.forget_imports();
    Ok(json!({"path": dir_s, "subfolders": subfolders, "scanning": true}))
}

/// Collect a finished scan and open the review (called every frame).
pub fn poll_scan(app: &mut LightcraftApp, ctx: &egui::Context) {
    let Some(task) = app.scan.as_ref() else { return };
    if task.library_generation != app.session.library_generation {
        task.progress.cancel.store(true, Ordering::Relaxed);
        app.scan = None;
        return;
    }
    if task.scoped && task.progress.cancel.load(Ordering::Relaxed) {
        app.scan = None;
        return;
    }
    ctx.request_repaint_after(std::time::Duration::from_millis(100));
    if task.scoped_ready.is_some() {
        publish_scoped_batch(app, ctx);
        return;
    }
    let out = match task.rx.try_recv() {
        Ok(Ok(o)) => o,
        Ok(Err(error)) => {
            app.scan = None;
            app.toast_error(ctx, format!("Scan failed: {error}"));
            return;
        }
        Err(std::sync::mpsc::TryRecvError::Empty) => return,
        Err(_) => {
            app.scan = None;
            app.toast_error(ctx, "Scan failed: scan worker disconnected");
            return;
        }
    };
    if app.scan.as_ref().is_some_and(|task| task.scoped) {
        let mut probes = out.probes;
        let photos = out
            .candidates
            .into_iter()
            .filter(|candidate| candidate.error.is_none() && candidate.duplicate.as_deref() != Some("path") && !candidate.local)
            .filter_map(|candidate| probes.remove(&candidate.path).map(|probe| (candidate.path, probe)))
            .collect();
        let existing = app
            .session
            .catalog
            .photos()
            .filter_map(|photo| match &photo.source {
                lightcraft_catalog::Source::File { path } => Some(path.clone()),
                lightcraft_catalog::Source::Demo { .. } => None,
            })
            .collect();
        if let Some(task) = &mut app.scan {
            task.scoped_ready = Some(ScopedBrowseReady { photos, existing });
        }
        publish_scoped_batch(app, ctx);
        return;
    }
    let Some(task) = app.scan.take() else { return };
    if task.progress.cancel.load(Ordering::Relaxed) {
        return;
    }
    app.session.import_probes = out.probes;
    if task.browse {
        // what the library doesn't know yet joins the Local view
        let queue: Vec<String> =
            out.candidates.iter().filter(|c| c.duplicate != Some("path".into()) && !c.local && c.error.is_none()).map(|c| c.path.clone()).collect();
        if !queue.is_empty() {
            let total = queue.len();
            let _ = total;
            app.import = Some(ImportTask::new(queue, json!({"mode": "add", "local": true}), app.session.library_generation, true));
        }
        return;
    }
    if out.candidates.is_empty() {
        app.toast(ctx, li_i18n::library::t("No photos found"));
        return;
    }
    app.renderer.forget_imports();
    let mut d = app.ui.settings.import_defaults.review(out.candidates);
    d.copy |= task.copy;
    d.sources = task.sources.clone();
    let trashed = d
        .candidates
        .iter()
        .map(|c| {
            c.duplicate.is_some()
                && c.existing.is_some_and(|id| app.session.catalog.photo(lightcraft_catalog::PhotoId(id)).is_some_and(|p| p.deleted))
        })
        .collect();
    d.set_trashed(trashed);
    app.ui.dialog = Some(crate::state::Dialog::Import { opts: Box::new(d) });
}

fn publish_scoped_batch(app: &mut LightcraftApp, ctx: &egui::Context) {
    let Some(task) = &mut app.scan else { return };
    let Some(ready) = &mut task.scoped_ready else { return };
    let mut batch = Vec::new();
    for _ in 0..BATCH {
        let Some((path, info)) = ready.photos.pop_front() else { break };
        if ready.existing.insert(path.clone()) {
            batch.push((path, info));
        }
    }
    let finished = ready.photos.is_empty();
    for (path, info) in batch {
        use lightcraft_catalog::{Op, Photo, Source};
        let name = std::path::Path::new(&path).file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_else(|| path.clone());
        let id = app.session.catalog.alloc_photo_id();
        let mut photo = Photo::new(id, Source::File { path }, &name, &info.format, info.width.max(1), info.height.max(1), "");
        photo.kind = info.kind;
        photo.file_size = info.file_size;
        photo.captured = info.captured;
        photo.meta = info.meta;
        photo.as_shot_wb = info.as_shot_wb;
        photo.measured_wb = info.measured_wb;
        photo.content_hash = info.content_hash;
        photo.embedded_lens = info.embedded_lens;
        photo.preview_only = info.preview_only;
        photo.local = true;
        lightcraft_engine::import::apply_import_defaults(&app.session, &mut photo);
        photo.set_local_baseline();
        if let Err(error) = app.session.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }) {
            app.scan = None;
            app.toast_error(ctx, format!("Browse failed: {error}"));
            return;
        }
    }
    if finished {
        app.scan = None;
    } else {
        ctx.request_repaint();
    }
}

/// The progress window while a folder is being scanned.
pub fn scan_progress(app: &mut LightcraftApp, ctx: &egui::Context) {
    let Some(task) = &app.scan else { return };
    let t = Tokens::get(ctx);
    let total = task.progress.total.load(Ordering::Relaxed);
    let done = task.progress.done.load(Ordering::Relaxed);
    let text = if total == 0 {
        li_i18n::library::t(if task.browse { "Reading folder…" } else { "Looking for photos…" }).to_string()
    } else {
        li_i18n::tr_format!("Reading photos… {done} of {total}", done = done, total = total)
    };
    let mut cancel = false;
    egui::Window::new(li_i18n::library::t("Scanning"))
        .title_bar(false)
        .resizable(false)
        .anchor(Align2::CENTER_BOTTOM, [0.0, -80.0])
        .fixed_size([340.0, 80.0])
        .show(ctx, |ui| {
            ui.label(egui::RichText::new(text).color(t.text));
            ui.add(egui::ProgressBar::new(done as f32 / total.max(1) as f32).desired_width(320.0));
            let r = ui.button(li_i18n::library::t("Cancel"));
            register(ui.ctx(), "button:scanCancel", r.rect);
            cancel = r.clicked();
        });
    if cancel {
        // the worker stops at its next file; don't wait for it (a NAS read can take a while)
        task.progress.cancel.store(true, Ordering::Relaxed);
        app.scan = None;
    }
}

impl ScanTask {
    /// `{done, total}` for `ui.inspect` (total is 0 while the folders are still being listed).
    pub fn status(&self) -> Value {
        json!({"done": self.progress.done.load(Ordering::Relaxed), "total": self.progress.total.load(Ordering::Relaxed)})
    }
}

/// Start importing the dialog's checked files (the dialog's OK / `ui.dialog.confirm`).
pub fn start(app: &mut LightcraftApp, d: &ImportDialog) -> Result<Value, String> {
    // A completed browse scan starts its own import, so it owns this slot too.
    if app.import.is_some() || app.scan.as_ref().is_some_and(|task| task.browse) {
        return Err(li_i18n::library::t("An import is running").into());
    }
    let queue = d.selected_paths();
    if queue.is_empty() {
        return Err("no photos selected".into());
    }
    let mode = match (d.copy, d.move_files) {
        (false, _) => "add",
        (true, false) => "copy",
        (true, true) => "move",
    };
    let mut params = json!({"mode": mode, "keywords": d.keywords()});
    if let Some(a) = d.album {
        params["album"] = json!(a);
    } else if !d.new_album.trim().is_empty() {
        // Create the album with the first batch so it belongs to the same undo group.
        params["albumName"] = json!(d.new_album.trim());
    }
    if !d.preset.is_empty() {
        params["preset"] = json!(d.preset);
    }
    if !d.metadata_preset.is_empty() {
        params["metadataPreset"] = json!(d.metadata_preset);
    }
    if d.copy {
        if !d.destination.trim().is_empty() {
            params["destination"] = json!(d.destination.trim());
        }
        if let Some(o) = d.organize_param()? {
            params["organize"] = json!(o);
        }
        if !d.rename.trim().is_empty() {
            params["rename"] = json!(d.rename.trim());
            params["renameStart"] = json!(1);
        }
        if d.dng && !d.move_files {
            params["dng"] = json!(true);
        }
    }
    params["previews"] = json!(d.previews);
    if d.second_copy_enabled {
        if d.second_copy.trim().is_empty() {
            return Err("Choose a folder for the second copy".into());
        }
        params["secondCopy"] = json!(d.second_copy.trim());
    }
    let total = queue.len();
    app.ui.settings.import_defaults = ImportPreferences::from_dialog(d);
    app.import = Some(ImportTask::new(queue, params, app.session.library_generation, false));
    app.renderer.forget_imports();
    Ok(json!({"importing": total}))
}

/// Start importing `paths` (files or folders) in the background, e.g. dropped on the window.
pub fn start_paths(app: &mut LightcraftApp, paths: Vec<String>) -> Result<Value, String> {
    if app.import.is_some() || app.scan.is_some() {
        return Err("an import is running".into());
    }
    let total = paths.len();
    app.import = Some(ImportTask::new(paths, json!({"mode": "add"}), app.session.library_generation, false));
    Ok(json!({"importing": total}))
}

/// Advance the import in progress (called every frame): start its worker, then add the batches it
/// has readied to the catalog.
pub fn tick(app: &mut LightcraftApp, ctx: &egui::Context) {
    tick_previews(app, ctx);
    let Some(mut task) = app.import.take() else { return };
    if task.library_generation != app.session.library_generation {
        app.toast_error(ctx, "Import stopped because the library changed; original files were kept");
        return;
    }
    if task.run.is_none() {
        task.selection0 = Some(app.session.selection.clone());
        let mut p = task.params.clone();
        p["paths"] = json!(task.queue);
        let started = lightcraft_engine::cmd::library::import_params(&app.session, &p)
            .and_then(|req| Ok((lightcraft_engine::import::ImportJob::new(&mut app.session, req.opts)?, req.album, req.album_name)))
            .map_err(|e| e.to_string())
            .and_then(|(job, album, name)| ImportRun::start(job, std::mem::take(&mut task.queue), album, name, ctx));
        match started {
            Ok(run) => task.run = Some(run),
            Err(e) => {
                log::warn!("import: {e}");
                app.toast(ctx, format!("Import failed: {e}"));
                return;
            }
        }
    }
    ctx.request_repaint_after(std::time::Duration::from_millis(100));
    let Some(run) = task.run.as_mut() else { return };
    let batches = run.next_batches();
    let finished = batches.is_none();
    for prepared in batches.into_iter().flatten() {
        commit_batch(app, &mut task, prepared);
    }
    if let Some(run) = &task.run {
        task.total = run.total.load(Ordering::Relaxed).max(task.total);
        task.done = run.done.load(Ordering::Relaxed);
    }
    if !finished {
        app.import = Some(task);
        return;
    }
    finish(app, ctx, task);
}

/// Add one readied batch to the catalog, coalescing only adjacent batches of this import.
fn commit_batch(app: &mut LightcraftApp, task: &mut ImportTask, prepared: lightcraft_engine::import::Prepared) {
    if task.library_generation != app.session.library_generation {
        prepared.rollback();
        task.cancelled = true;
        return;
    }
    let Some(run) = task.run.as_ref() else {
        prepared.rollback();
        return;
    };
    let n = prepared.len();
    let (opts, now, album, album_name) = (&run.opts, run.now.as_str(), run.album, run.album_name.clone());
    let r = app.session.execute_grouped("library.import", task.group, li_i18n::library::t("Add Photos"), |s| {
        let report = lightcraft_engine::import::commit_prepared(s, opts, now, prepared)?;
        lightcraft_engine::cmd::library::import_batch_done(s, report, album, album_name.as_deref())
    });
    match r {
        Ok(v) => {
            // a new album (named in the params) is created with the first photos; later batches join it
            if let (Some(a), Some(run)) = (v["album"].as_u64(), task.run.as_mut()) {
                run.album = Some(a);
            }
            let len = |k: &str| v[k].as_array().map_or(0, Vec::len);
            task.preview_ids
                .extend(["imported", "restored"].iter().flat_map(|key| v[*key].as_array().into_iter().flatten().filter_map(Value::as_u64)));
            task.imported += len("imported");
            task.restored += len("restored");
            task.duplicates += len("duplicates");
            task.existing.extend(v["duplicates"].as_array().into_iter().flatten().filter_map(|d| d["existing"].as_u64()));
            task.failed += len("failed");
            for failure in v["failed"].as_array().into_iter().flatten() {
                let reason = failure[1].as_str().unwrap_or("");
                if reason.starts_with("second copy:") {
                    task.second_copy_failed += 1;
                }
                log::warn!("import {}: {reason}", failure[0]);
            }
            task.moved += len("moved");
            task.kept += len("kept");
            for k in v["kept"].as_array().into_iter().flatten() {
                log::warn!("import: kept {}: {}", k["path"].as_str().unwrap_or(""), k["reason"].as_str().unwrap_or(""));
            }
            if task.first.is_none() {
                let first = |k: &str| v[k].as_array().and_then(|a| a.first()).and_then(Value::as_u64);
                task.first = first("imported").or_else(|| first("restored"));
            }
        }
        Err(e) => {
            log::warn!("import: {e}");
            task.failed += n;
        }
    }
}

/// Import preview requests share the existing builder, waiting for any current manual build.
fn tick_previews(app: &mut LightcraftApp, ctx: &egui::Context) {
    app.import_preview_queue.retain(|(generation, _, _)| *generation == app.session.library_generation);
    if app.session.preview_build.as_ref().is_some_and(|b| !b.finished.load(Ordering::Relaxed)) {
        return;
    }
    let Some((_, mode, ids)) = app.import_preview_queue.pop_front() else { return };
    let command = if mode == "smart" { "library.smartPreviews" } else { "library.buildPreviews" };
    let size = match mode.as_str() {
        "full" => "full",
        "standard" => "standard",
        _ => "embedded",
    };
    if let Err(e) = app.run(command, json!({"ids":ids,"size":size,"background":true})) {
        app.toast_error(ctx, format!("Preview build: {e}"));
    }
}

/// The import is done (or cancelled): select the first photo if appropriate and say what happened.
fn finish(app: &mut LightcraftApp, ctx: &egui::Context, task: ImportTask) {
    if task.library_generation != app.session.library_generation {
        return;
    }
    if !task.preview_ids.is_empty() && !task.auto && !task.browse {
        app.import_preview_queue.push_back((
            task.library_generation,
            task.params["previews"].as_str().unwrap_or("").to_string(),
            task.preview_ids.clone(),
        ));
    }
    if task.auto {
        if task.imported > 0 {
            app.toast(ctx, format!("Auto Import: added {} photo{}", task.imported, if task.imported == 1 { "" } else { "s" }));
        }
        return;
    }
    if task.browse {
        if task.failed > 0 {
            app.toast(ctx, li_i18n::tr_format!("{} photo{} not readable", task.failed, if task.failed == 1 { "" } else { "s" }));
        }
        return;
    }
    if let Some(f) = task.first
        && task.selection0.as_ref().is_none_or(|selection| *selection == app.session.selection)
        && app.session.interaction.is_none()
    {
        let _ = app.run("library.select", json!({"ids": [f]}));
    }
    let plural = |n: usize| if n == 1 { "" } else { "s" };
    // nothing new, only files the library already has: show where they are (Recently Deleted is
    // easy to miss, and the side panel that lists it starts collapsed)
    if task.imported == 0 && task.restored == 0 && task.failed == 0 && !task.cancelled && show_existing(app, ctx, &task.existing) {
        return;
    }
    let mut msg = if task.cancelled {
        li_i18n::tr_format!("Import cancelled · {} photo{} added", task.imported, plural(task.imported))
    } else if task.imported == 0 && task.restored > 0 {
        format!("Restored {} photo{} from Recently Deleted", task.restored, plural(task.restored))
    } else {
        li_i18n::tr_format!("Imported {} photo{}", task.imported, plural(task.imported))
    };
    if task.restored > 0 && (task.imported > 0 || task.cancelled) {
        msg.push_str(&format!(" · {} restored from Recently Deleted", task.restored));
    }
    if task.params["mode"] == "move" {
        msg.push_str(&li_i18n::tr_format!(" · {} moved", task.moved));
        if task.kept > 0 {
            msg.push_str(&format!(" · {} original{} left at the source", task.kept, plural(task.kept)));
        }
    }
    if task.duplicates > 0 {
        msg.push_str(&li_i18n::tr_format!(" · {} duplicate{} skipped", task.duplicates, if task.duplicates == 1 { "" } else { "s" }));
        let deleted = deleted_of(app, &task.existing).len();
        if deleted > 0 {
            msg.push_str(&li_i18n::tr_format!(" ({} in Recently Deleted)", deleted));
        }
    }
    if task.second_copy_failed > 0 {
        msg.push_str(&format!(" · {} {}", task.second_copy_failed, li_i18n::library::t("not imported: second copy could not be verified")));
    }
    if task.failed > task.second_copy_failed {
        msg.push_str(&li_i18n::tr_format!(" · {} not readable", task.failed - task.second_copy_failed));
    }
    app.toast(ctx, msg);
    tick_previews(app, ctx);
}

/// The photos among `ids` that are in Recently Deleted (each once).
fn deleted_of(app: &LightcraftApp, ids: &[u64]) -> Vec<u64> {
    let mut v: Vec<u64> =
        ids.iter().copied().filter(|&id| app.session.catalog.photo(lightcraft_catalog::PhotoId(id)).is_some_and(|p| p.deleted)).collect();
    v.sort_unstable();
    v.dedup();
    v
}

/// Select the library photos an import skipped as duplicates of, in Recently Deleted (side panel
/// opened, with how to get them back) or in All Photos, and say so. `false` when there are none.
fn show_existing(app: &mut LightcraftApp, ctx: &egui::Context, existing: &[u64]) -> bool {
    let deleted = deleted_of(app, existing);
    let (kind, mut ids) = if deleted.is_empty() { ("all", existing.to_vec()) } else { ("recentlyDeleted", deleted) };
    ids.sort_unstable();
    ids.dedup();
    ids.retain(|&id| app.session.catalog.photo(lightcraft_catalog::PhotoId(id)).is_some());
    if ids.is_empty() || app.run("library.source", json!({"kind": kind})).is_err() {
        return false;
    }
    let _ = app.run("library.select", json!({"ids": ids}));
    app.ui.left_panel = true;
    let n = ids.len();
    let plural = if n == 1 { "" } else { "s" };
    let msg = if kind == "all" {
        li_i18n::tr_format!("Already in the library: {} photo{} selected in All Photos", n, plural)
    } else {
        li_i18n::tr_format!(
            "Already in the library, in Recently Deleted: {} photo{} selected · right-click ▸ Restore, or Delete Permanently to import afresh",
            n,
            plural
        )
    };
    app.toast_for(ctx, msg, 6.0);
    true
}

/// The progress window while an import runs, with Cancel (files already copied or added stay;
/// nothing new is started).
pub fn progress(app: &mut LightcraftApp, ctx: &egui::Context) {
    let Some(task) = &app.import else { return };
    let t = Tokens::get(ctx);
    let frac = task.done as f32 / task.total.max(1) as f32;
    let text = if task.cancelled {
        li_i18n::library::t("Stopping…").to_string()
    } else if task.browse {
        li_i18n::tr_format!("Reading photos… {} of {}", task.done, task.total)
    } else {
        li_i18n::tr_format!("Adding photos… {} of {}", task.done, task.total)
    };
    let mut cancel = false;
    egui::Window::new(li_i18n::library::t("Importing"))
        .title_bar(false)
        .resizable(false)
        .anchor(Align2::CENTER_BOTTOM, [0.0, -80.0])
        .fixed_size([340.0, 80.0])
        .show(ctx, |ui| {
            ui.label(egui::RichText::new(text).color(t.text));
            ui.add(egui::ProgressBar::new(frac).desired_width(320.0));
            let r = ui.add_enabled(!task.cancelled, egui::Button::new(li_i18n::library::t("Cancel")));
            register(ui.ctx(), "button:importCancel", r.rect);
            cancel = r.clicked();
        });
    if cancel && let Some(task) = app.import.as_mut() {
        task.cancelled = true;
        if let Some(run) = &task.run {
            run.cancel.store(true, Ordering::Relaxed);
        }
    }
}

/// The dialog body: options, then the candidate grid.
pub fn body(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &mut ImportDialog) {
    let t = Tokens::get(ui.ctx());
    let n = d.candidates.len();
    let trashed = (0..n).filter(|&i| d.is_trashed(i)).count();
    // files of photos in Recently Deleted are not "already in the library": they are counted apart
    // (a browsed photo isn't offered while copying: it counts as already there)
    let browsed = if d.copy { (0..n).filter(|&i| d.is_browsed(i)).count() } else { 0 };
    let dups = (d.candidates.iter().filter(|c| c.duplicate.is_some()).count() + browsed).saturating_sub(trashed);
    let sel = d.selected_paths().len();
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(li_i18n::tr_format!("{n} found · {sel} selected", n = n, sel = sel)).color(t.text));
        if dups > 0 {
            ui.label(egui::RichText::new(li_i18n::tr_format!("· {dups} already in the library", dups = dups)).color(t.text_dim));
        }
        if trashed > 0 {
            ui.label(egui::RichText::new(format!("· {trashed} in Recently Deleted (checked ones are restored)")).color(t.text_dim));
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if crate::widgets::text_button(ui, "importNone", li_i18n::library::t("Uncheck All"), false).clicked() {
                d.checked.iter_mut().for_each(|c| *c = false);
            }
            if crate::widgets::text_button(ui, "importAll", li_i18n::library::t("Check All"), false).clicked() {
                for i in 0..n {
                    d.checked[i] = d.importable(i);
                }
            }
        });
    });
    if d.options_skip_browsed() {
        ui.label(
            egui::RichText::new(li_i18n::library::t("Keywords and presets apply to new files only, not to photos already in Local"))
                .color(t.text_dim)
                .small(),
        );
    }
    // candidate grid
    let cell = 116.0;
    let avail = ui.available_width();
    let cols = ((avail + 6.0) / (cell + 6.0)).floor().max(1.0) as usize;
    let rows = n.div_ceil(cols);
    egui::ScrollArea::vertical().id_salt("import-grid").max_height(330.0).auto_shrink([false, true]).show_viewport(ui, |ui, viewport| {
        let (area, _) = ui.allocate_exact_size(vec2(avail, rows as f32 * (cell + 26.0)), Sense::hover());
        for i in 0..n {
            let (c, r) = (i % cols, i / cols);
            let local = Rect::from_min_size(pos2(c as f32 * (cell + 6.0), r as f32 * (cell + 26.0)), vec2(cell, cell + 20.0));
            if !local.intersects(viewport.expand(cell)) {
                continue;
            }
            let rect = local.translate(area.min.to_vec2());
            candidate_cell(app, ui, d, i, rect);
        }
    });
    ui.add_space(4.0);
    // options
    if !d.sources.is_empty() {
        field(ui, "Source", |ui| {
            // (whether each source is a folder is checked off the UI thread, once)
            let joined = d.sources.join("\n");
            let summary = crate::panels::left::fs_cached(ui, "import-source", &joined, f64::INFINITY, |s| {
                source_summary(&s.split('\n').map(str::to_string).collect::<Vec<_>>())
            })
            .unwrap_or_else(|| format!("{} item{}", d.sources.len(), if d.sources.len() == 1 { "" } else { "s" }));
            let r = ui.label(egui::RichText::new(summary).color(t.text_label)).on_hover_text(joined);
            register(ui.ctx(), "label:importSource", r.rect);
        });
        ui.label(
            egui::RichText::new(li_i18n::library::t("Importing scans the source for photos; it doesn't add the folder to Local (use Local → Browse Folder… to work in a folder without importing)."))
                .color(t.text_dim)
                .small(),
        );
    }
    field(ui, "Transfer", |ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        if crate::widgets::text_button(ui, "importAdd", li_i18n::library::t("Add in place"), !d.copy)
            .on_hover_text(li_i18n::library::t("Reference the files where they are"))
            .clicked()
        {
            d.copy = false;
            d.move_files = false;
        }
        let can_copy = app.session.library.as_ref().is_some_and(|l| l.on_disk) || app.services.has_folder_picker();
        let r = ui
            .add_enabled_ui(can_copy, |ui| crate::widgets::text_button(ui, "importCopy", li_i18n::library::t("Copy"), d.copy && !d.move_files))
            .inner;
        if r.on_hover_text(li_i18n::library::t("Copy the files (into the library's Originals/, or a folder you choose)")).clicked() {
            d.copy = true;
            d.move_files = false;
        }
        let r = ui
            .add_enabled_ui(can_copy, |ui| crate::widgets::text_button(ui, "importMove", li_i18n::library::t("Move"), d.copy && d.move_files))
            .inner;
        if r.on_hover_text(li_i18n::library::t(
            "Move the files (into the library's Originals/, or a folder you choose), removing them from the source",
        ))
        .clicked()
        {
            d.copy = true;
            d.move_files = true;
        }
    });
    let r = ui.label(
        egui::RichText::new(li_i18n::library::t(match (d.copy, d.move_files) {
            (true, false) => {
                "Copy: the files are copied to the folder below and the library uses the copies; the originals are left as they are."
            }
            (true, true) => {
                "Move: the files are moved to the folder below; each original (and its XMP sidecar) is removed from the source only after its copy is verified. Duplicates and files that fail stay where they are."
            }
            _ => "Add in place: the library references the files where they are; nothing is copied or moved.",
        }))
        .color(if d.copy && d.move_files { t.caution } else { t.text_dim })
        .small(),
    );
    register(ui.ctx(), "label:importModeHelp", r.rect);
    safety_options(app, ui, d);
    if d.copy {
        field(ui, if d.move_files { "Move to" } else { "Copy to" }, |ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            let shown = if d.destination.trim().is_empty() { li_i18n::library::t("Library Originals").to_string() } else { d.destination.clone() };
            ui.label(egui::RichText::new(shown).color(Tokens::get(ui.ctx()).text_label));
            if app.services.has_folder_picker() && crate::widgets::text_button(ui, "importDest", li_i18n::library::t("Choose…"), false).clicked() {
                app.choose_folder("Choose Import Destination", "importDest");
            }
            if let Some(f) = app.take_chosen("importDest") {
                d.destination = f;
            }
            if !d.destination.is_empty() && crate::widgets::text_button(ui, "importDestReset", li_i18n::library::t("Library"), false).clicked() {
                d.destination.clear();
            }
        });
        field(ui, "Folders", |ui| {
            let opts = [
                ("date", "By day (YYYY/YYYY-MM-DD)"),
                ("month", "By month (YYYY/YYYY-MM)"),
                ("flat", "Into one folder"),
                ("custom", "Custom template…"),
            ];
            let key = if d.organize.is_empty() { "date".to_string() } else { d.organize.clone() };
            let cur = opts.iter().find(|o| o.0 == key).map_or(opts[0].1, |o| o.1);
            let combo = egui::ComboBox::from_id_salt("import-organize").selected_text(li_i18n::library::t(cur)).show_ui(ui, |ui| {
                for (k, label) in opts {
                    let r = ui.selectable_label(key == k, li_i18n::library::t(label));
                    register(ui.ctx(), format!("button:importOrganize-{k}"), r.rect);
                    if r.clicked() {
                        d.organize = k.to_string();
                        if k == "custom" && d.folder_template.trim().is_empty() {
                            d.folder_template = DEFAULT_FOLDER_TEMPLATE.into();
                        }
                    }
                }
            });
            register(ui.ctx(), "combo:importOrganize", combo.response.rect);
        });
        if d.organize == "custom" {
            let folders_id = egui::Id::new("import-folder-template");
            let tags_open = field(ui, "Template", |ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                let w = (ui.available_width() - 50.0).max(80.0);
                let r = ui.add(egui::TextEdit::singleline(&mut d.folder_template).id(folders_id).hint_text(DEFAULT_FOLDER_TEMPLATE).desired_width(w));
                register(ui.ctx(), "field:importFolderTemplate", r.rect);
                tag_toggle(ui, "importFolders")
            });
            if tags_open {
                tag_help(ui, "importFolders", &mut d.folder_template, folders_id);
            }
            let t = Tokens::get(ui.ctx());
            match lightcraft_engine::rename::folder_template_error(&d.folder_template) {
                Some(e) => {
                    ui.label(egui::RichText::new(e).color(t.caution));
                }
                None => unknown_tags_warning(ui, &d.folder_template),
            }
            ui.label(
                egui::RichText::new(li_i18n::library::t(
                    "Each / starts a folder level; tags are filled in per photo (a level with missing metadata is \"unknown\").",
                ))
                .color(t.text_dim)
                .small(),
            );
        }
        if !d.move_files {
            field(ui, "Raw files", |ui| {
                let r = ui.checkbox(&mut d.dng, li_i18n::library::t("Copy as DNG"));
                register(ui.ctx(), "check:importDng", r.rect);
            });
        }
        let rename_id = egui::Id::new("import-rename");
        let tags_open = field(ui, "Rename", |ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            let w = (ui.available_width() - 50.0).max(80.0);
            let r = ui.add(
                egui::TextEdit::singleline(&mut d.rename)
                    .id(rename_id)
                    .hint_text(li_i18n::library::t("keep names — or e.g. {date}_{seq:3}"))
                    .desired_width(w),
            );
            register(ui.ctx(), "field:importRename", r.rect);
            tag_toggle(ui, "importRename")
        });
        if tags_open {
            tag_help(ui, "importRename", &mut d.rename, rename_id);
        }
        unknown_tags_warning(ui, &d.rename);
        if let Some(example) = example_destination(app, d) {
            let t = Tokens::get(ui.ctx());
            let r = ui.label(egui::RichText::new(li_i18n::tr_format!("Example: {example}", example = example)).color(t.text_dim));
            register(ui.ctx(), "label:importExample", r.rect);
            ui.label(
                egui::RichText::new(li_i18n::library::t("Folders and {date} use the capture time; a photo without one uses today's date."))
                    .color(t.text_dim)
                    .small(),
            );
        }
    }
    let albums: Vec<(u64, String)> = {
        let mut v: Vec<(u64, String)> =
            app.session.catalog.albums().filter(|a| !a.folder && !a.is_smart()).map(|a| (a.id.0, a.name.clone())).collect();
        v.sort_by_key(|(_, n)| n.to_lowercase());
        v
    };
    field(ui, "Collection", |ui| {
        let cur = match d.album {
            Some(a) => albums.iter().find(|x| x.0 == a).map(|x| x.1.clone()).unwrap_or_default(),
            None if !d.new_album.is_empty() => li_i18n::library::t("New collection").into(),
            None => li_i18n::library::t("None").into(),
        };
        egui::ComboBox::from_id_salt("import-album").selected_text(cur).show_ui(ui, |ui| {
            if ui.selectable_label(d.album.is_none() && d.new_album.is_empty(), li_i18n::library::t("None")).clicked() {
                d.album = None;
                d.new_album.clear();
            }
            if ui.selectable_label(d.album.is_none() && !d.new_album.is_empty(), li_i18n::library::t("New collection…")).clicked() {
                d.album = None;
                if d.new_album.is_empty() {
                    d.new_album = li_i18n::library::t("Imported Photos").into();
                }
            }
            for (id, name) in &albums {
                if ui.selectable_label(d.album == Some(*id), name).clicked() {
                    d.album = Some(*id);
                    d.new_album.clear();
                }
            }
        });
        if d.album.is_none() && !d.new_album.is_empty() {
            let r = ui.add(egui::TextEdit::singleline(&mut d.new_album).desired_width(f32::INFINITY));
            register(ui.ctx(), "field:importAlbumName", r.rect);
        }
    });
    field(ui, "Preset", |ui| {
        let cur = app.session.presets.iter().find(|p| p.id == d.preset).map(|p| p.name.clone()).unwrap_or_else(|| li_i18n::library::t("None").into());
        egui::ComboBox::from_id_salt("import-preset").selected_text(cur).height(300.0).show_ui(ui, |ui| {
            if ui.selectable_label(d.preset.is_empty(), li_i18n::library::t("None")).clicked() {
                d.preset.clear();
            }
            for p in &app.session.presets {
                if ui.selectable_label(d.preset == p.id, format!("{} — {}", p.group, p.name)).clicked() {
                    d.preset = p.id.clone();
                }
            }
        });
    });
    if !app.session.metadata_presets.is_empty() {
        field(ui, "Metadata", |ui| {
            let cur = if d.metadata_preset.is_empty() { li_i18n::library::t("None").to_string() } else { d.metadata_preset.clone() };
            egui::ComboBox::from_id_salt("import-metadata").selected_text(cur).show_ui(ui, |ui| {
                if ui.selectable_label(d.metadata_preset.is_empty(), li_i18n::library::t("None")).clicked() {
                    d.metadata_preset.clear();
                }
                for m in &app.session.metadata_presets {
                    if ui.selectable_label(d.metadata_preset == m.name, &m.name).clicked() {
                        d.metadata_preset = m.name.clone();
                    }
                }
            });
        });
    }
    field(ui, "Keywords", |ui| {
        let r = ui.add(egui::TextEdit::singleline(&mut d.keywords).hint_text(li_i18n::library::t("comma, separated")).desired_width(f32::INFINITY));
        register(ui.ctx(), "field:importKeywords", r.rect);
    });
    app.ui.settings.import_defaults = ImportPreferences::from_dialog(d);
}

fn candidate_cell(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &mut ImportDialog, i: usize, rect: Rect) {
    let t = Tokens::get(ui.ctx());
    let c = d.candidates[i].clone();
    let ok = d.importable(i);
    let img = Rect::from_min_size(rect.min, vec2(rect.width(), rect.width()));
    let resp = ui.interact(img, egui::Id::new(("import-cell", i)), Sense::click());
    register(ui.ctx(), format!("import:{i}"), img);
    let p = ui.painter();
    p.rect_filled(img, 3.0, Color32::from_gray(30));
    // thumbnail (background job; the grid only asks for the cells in view)
    let slot = Slot::Import(i as u32);
    if !app.renderer.textures.contains_key(&slot)
        && let Some(job) = app.session.candidate_thumb_job(&c, 192, i as u64)
    {
        app.renderer.request_quick(slot, job, 4);
    }
    if let Some(tex) = app.renderer.textures.get(&slot) {
        let [tw, th] = tex.size;
        let s = ((img.width() - 8.0) / tw as f32).min((img.height() - 8.0) / th as f32);
        let fit = Rect::from_center_size(img.center(), vec2(tw as f32 * s, th as f32 * s));
        let tint = if ok { Color32::WHITE } else { Color32::from_gray(110) };
        p.image(tex.tex.id(), fit, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), tint);
    }
    let on = d.checked[i] && ok;
    if on {
        p.rect_stroke(img, 3.0, Stroke::new(2.0, t.accent), StrokeKind::Inside);
    }
    // checkbox
    let cb = Rect::from_min_size(img.min + vec2(6.0, 6.0), vec2(16.0, 16.0));
    p.rect(cb, 3.0, if on { t.accent } else { Color32::from_black_alpha(150) }, Stroke::new(1.0, Color32::from_gray(200)), StrokeKind::Inside);
    if on {
        p.line_segment([cb.left_center() + vec2(3.5, 0.5), cb.center_bottom() + vec2(-1.0, -4.0)], Stroke::new(2.0, Color32::WHITE));
        p.line_segment([cb.center_bottom() + vec2(-1.0, -4.0), cb.right_top() + vec2(-3.5, 4.0)], Stroke::new(2.0, Color32::WHITE));
    }
    let in_trash = c.existing.is_some_and(|id| app.session.catalog.photo(lightcraft_catalog::PhotoId(id)).is_some_and(|p| p.deleted));
    let badge = match (&c.duplicate, &c.error) {
        (Some(_), None) if in_trash && on => Some("Will be restored"),
        (Some(_), _) if in_trash => Some("In Recently Deleted"),
        (Some(r), _) if r == "path" => Some("In library"),
        (Some(_), _) => Some("Duplicate"),
        (None, None) if d.copy && d.is_browsed(i) => Some("In library"),
        (None, Some(_)) => Some("Unreadable"),
        _ => None,
    };
    if let Some(b) = badge {
        let g = p.layout_no_wrap(li_i18n::library::t(b).to_string(), t.semibold(10.0), Color32::WHITE);
        let br = Rect::from_min_size(pos2(img.right() - g.size().x - 12.0, img.top() + 6.0), g.size() + vec2(8.0, 4.0));
        p.rect_filled(br, 3.0, Color32::from_rgba_unmultiplied(170, 60, 50, 220));
        p.galley(br.min + vec2(4.0, 2.0), g, Color32::WHITE);
    }
    let name = if c.name.chars().count() > 18 { format!("{}…", c.name.chars().take(17).collect::<String>()) } else { c.name.clone() };
    p.text(pos2(rect.left() + 2.0, img.bottom() + 9.0), Align2::LEFT_CENTER, name, t.font(10.5), if ok { t.text_label } else { t.text_dim });
    let tip = format!(
        "{}\n{} × {} · {} · {:.1} MB{}",
        c.path,
        c.width,
        c.height,
        c.format,
        c.file_size as f64 / 1e6,
        c.captured.as_deref().map(|d| format!("\n{}", d.replace('T', " "))).unwrap_or_default()
    );
    let resp = resp.on_hover_text(tip);
    if resp.clicked() && ok {
        d.checked[i] = !d.checked[i];
    }
}

/// The "Tags" toggle beside a template field (`button:<key>Tags`); returns whether the tag help
/// ([`tag_help`]) is open.
pub(crate) fn tag_toggle(ui: &mut egui::Ui, key: &str) -> bool {
    let id = egui::Id::new((key, "tags-open"));
    let mut open = ui.ctx().data(|d| d.get_temp::<bool>(id)).unwrap_or(false);
    let r = crate::widgets::text_button(ui, &format!("{key}Tags"), li_i18n::library::t("Tags"), open)
        .on_hover_text(li_i18n::library::t("Show the template tags; click one to insert it"));
    if r.clicked() {
        open = !open;
        ui.ctx().data_mut(|d| d.insert_temp(id, open));
    }
    open
}

/// "Unknown tag {x} stays as typed" under a template field, when it has one.
pub(crate) fn unknown_tags_warning(ui: &mut egui::Ui, template: &str) {
    let unknown = lightcraft_engine::rename::unknown_tokens(template);
    if !unknown.is_empty() {
        let s = if unknown.len() == 1 { "" } else { "s" };
        let text = format!("Unknown tag{s} {} stay{} as typed (see Tags)", unknown.join(" "), if unknown.len() == 1 { "s" } else { "" });
        ui.label(egui::RichText::new(text).color(Tokens::get(ui.ctx()).caution));
    }
}

/// Insert `tag` into `text` at the text cursor of the field `edit_id` (replacing its selection);
/// appended when the field never had a cursor. The cursor ends up after the tag.
pub(crate) fn insert_at_cursor(ctx: &egui::Context, edit_id: egui::Id, text: &mut String, tag: &str) {
    use egui::text::{CCursor, CCursorRange};
    let mut state = egui::text_edit::TextEditState::load(ctx, edit_id).unwrap_or_default();
    let n = text.chars().count();
    let (a, b) = state.cursor.char_range().map_or((n, n), |r| {
        let (x, y) = (r.primary.index.0.min(n), r.secondary.index.0.min(n));
        (x.min(y), x.max(y))
    });
    let byte = |c: usize| text.char_indices().nth(c).map_or(text.len(), |(i, _)| i);
    let (ba, bb) = (byte(a), byte(b));
    text.replace_range(ba..bb, tag);
    state.cursor.set_char_range(Some(CCursorRange::one(CCursor::new(a + tag.chars().count()))));
    state.store(ctx, edit_id);
    ctx.memory_mut(|m| m.request_focus(edit_id));
}

/// The template tag help: every tag (from the engine's one list, `rename::TOKENS`) with its
/// meaning and an example, the `{date:…}` directives and how templates behave. Clicking a tag
/// (`button:<key>Tag-<i>`) inserts it at the cursor of the field `edit_id`.
pub(crate) fn tag_help(ui: &mut egui::Ui, key: &str, text: &mut String, edit_id: egui::Id) {
    use lightcraft_engine::rename::{DATE_DIRECTIVES, TEMPLATE_NOTES, TOKENS, token_example};
    let t = Tokens::get(ui.ctx());
    egui::Frame::new().fill(t.inset).corner_radius(4.0).inner_margin(6.0).show(ui, |ui| {
        ui.label(
            egui::RichText::new(li_i18n::library::t("Click a tag to insert it. Examples are for IMG_0042.CR3 taken 14 Jan 2026, 05:58:48."))
                .color(t.text_dim)
                .small(),
        );
        egui::ScrollArea::vertical().id_salt((key, "tags")).max_height(170.0).show(ui, |ui| {
            egui::Grid::new((key, "tag-grid")).num_columns(3).spacing([10.0, 2.0]).show(ui, |ui| {
                for (i, tok) in TOKENS.iter().enumerate() {
                    let r = ui.add(egui::Button::new(egui::RichText::new(tok.tag).monospace().color(t.text)).small()).on_hover_text(
                        if tok.aliases.is_empty() {
                            "Insert at the cursor".to_string()
                        } else {
                            format!("Insert at the cursor (also written {})", tok.aliases.join(", "))
                        },
                    );
                    register(ui.ctx(), format!("button:{key}Tag-{i}"), r.rect);
                    if r.clicked() {
                        insert_at_cursor(ui.ctx(), edit_id, text, tok.tag);
                    }
                    ui.label(egui::RichText::new(tok.meaning).color(t.text_label));
                    ui.label(egui::RichText::new(token_example(tok.tag)).monospace().color(t.text_dim));
                    ui.end_row();
                }
            });
            let directives: Vec<String> = DATE_DIRECTIVES.iter().map(|(d, m)| format!("{d} {m}")).collect();
            ui.label(egui::RichText::new(format!("{{date:…}} directives: {}", directives.join(" · "))).color(t.text_dim).small());
            for n in TEMPLATE_NOTES {
                ui.label(egui::RichText::new(format!("• {n}")).color(t.text_dim).small());
            }
        });
    });
}

/// Import safety options, shared by the review dialog and narrow/HiDPI visual acceptance.
pub(crate) fn safety_options(app: &mut LightcraftApp, ui: &mut egui::Ui, d: &mut ImportDialog) {
    ui.horizontal_wrapped(|ui| {
        ui.label(li_i18n::library::t("Build previews"));
        crate::widgets::choice(
            ui,
            "importPreviews",
            &mut d.previews,
            &[(String::new(), "Embedded"), ("standard".into(), "Standard"), ("full".into(), "1:1"), ("smart".into(), "Smart")],
        );
    });
    crate::widgets::checkbox(ui, "importSecondCopy", &mut d.second_copy_enabled, "Make a second copy to…");
    if d.second_copy_enabled {
        if crate::widgets::field_with_action(
            ui,
            "importSecondCopyFolder",
            &mut d.second_copy,
            "Second copy folder",
            "Choose…",
            app.services.has_folder_picker(),
        ) {
            app.choose_folder("Choose Second Copy Folder", "importSecondCopyFolder");
        }
        if let Some(folder) = app.take_chosen("importSecondCopyFolder") {
            d.second_copy = folder;
        }
        ui.label(li_i18n::library::t("Original files and sidecars are verified before importing. Use a separate backup drive."));
    }
}

/// The folder template the Custom choice starts with (`2026/20260114/`).
pub const DEFAULT_FOLDER_TEMPLATE: &str = "{date:%Y}/{date:%Y%m%d}";

/// Where the first selected photo would be copied to (destination, folders, name), for the
/// dialog's example line; `None` without a photo or with an unusable folder template.
pub fn example_destination(app: &LightcraftApp, d: &ImportDialog) -> Option<String> {
    let c = d.candidates.iter().zip(&d.checked).find(|(c, on)| **on && c.duplicate.is_none() && c.error.is_none()).map(|(c, _)| c)?;
    let organize = match d.organize_param().ok()? {
        Some(o) => lightcraft_engine::import::Organize::parse(&o)?,
        None => Default::default(),
    };
    let mut q = lightcraft_catalog::Photo::new(
        lightcraft_catalog::PhotoId(0),
        lightcraft_catalog::Source::File { path: c.path.clone() },
        &c.name,
        &c.format,
        0,
        0,
        // a photo without a capture time is dated by the import (now)
        &(app.session.clock)(),
    );
    q.captured = c.captured.clone();
    // the probe's metadata, so {camera}, {title}… preview as they will import
    if let Some(info) = app.session.import_probes.get(&c.path) {
        q.meta = info.meta.clone();
    }
    let name = if d.rename.trim().is_empty() { c.name.clone() } else { lightcraft_engine::rename::expand(d.rename.trim(), &q, 1) };
    let root = if d.destination.trim().is_empty() {
        app.session.library.as_ref().map_or_else(|| "Originals".to_string(), |l| l.dir.join("Originals").to_string_lossy().to_string())
    } else {
        d.destination.trim().trim_end_matches(['/', '\\']).to_string()
    };
    let sep = std::path::MAIN_SEPARATOR_STR;
    let mut parts = vec![root];
    parts.extend(organize.folders(&q));
    parts.push(name);
    Some(parts.join(sep))
}

/// The import source in a few words: a folder's name, a file's name, or "N files and folders".
pub fn source_summary(sources: &[String]) -> String {
    let name = |p: &str| std::path::Path::new(p).file_name().map_or_else(|| p.to_string(), |n| n.to_string_lossy().to_string());
    match sources {
        [one] if std::path::Path::new(one).is_dir() => format!("Folder “{}” (and its subfolders)", name(one)),
        [one] => name(one),
        many => {
            let folders = many.iter().filter(|p| std::path::Path::new(p.as_str()).is_dir()).count();
            match folders {
                0 => li_i18n::tr_format!("{} files", many.len()),
                f if f == many.len() => li_i18n::tr_format!("{f} folders (and their subfolders)", f = f),
                f => li_i18n::tr_format!("{} files and {f} folder{}", many.len() - f, if f == 1 { "" } else { "s" }, f = f),
            }
        }
    }
}

/// Auto Import: the watched folder's listing is back from its worker thread; the files that stopped
/// growing are imported like any import.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn auto_listed(app: &mut LightcraftApp, listing: Result<Vec<(String, u64)>, String>) {
    let listing = match listing {
        Ok(l) => l,
        Err(e) => return log::debug!("auto import: {e}"),
    };
    // an import or a scan (a finished Local browse replaces `app.import`) that started while the
    // folder was listed: scanning now would mark the new files as tried without importing them; the
    // next listing picks them up
    if app.import.is_some() || app.scan.is_some() {
        return;
    }
    let p = json!({"listing": listing, "start": false});
    let Ok(r) = app.session.execute("library.autoImportScan", &p) else { return };
    let Some(mut params) = r.get("import").cloned() else { return };
    let paths: Vec<String> = params["paths"].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(str::to_string)).collect();
    if let Some(o) = params.as_object_mut() {
        o.remove("paths");
    }
    app.import = Some(ImportTask::new(paths, params, app.session.library_generation, false).auto());
}

/// A labelled row (fixed label column).
fn field<R>(ui: &mut egui::Ui, label: &str, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let t = Tokens::get(ui.ctx());
    ui.horizontal(|ui| {
        ui.allocate_ui_with_layout(vec2(78.0, 24.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
            ui.set_min_width(78.0);
            ui.label(egui::RichText::new(li_i18n::library::t(label)).color(t.text_label));
        });
        add(ui)
    })
    .inner
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod bugfix_save_tests {
    use super::*;
    use lightcraft_engine::{Session, import::ImportJob};
    use std::sync::{Arc, atomic::AtomicBool};

    #[test]
    fn bugfix_save_o020_batches_never_absorb_intervening_ratings_or_develop_edits() {
        let dir = std::env::temp_dir().join(format!("bugfix-save-ui-import-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let paths: Vec<_> = (0..2)
            .map(|i| {
                let path = dir.join(format!("new{i}.png"));
                let image = li_raster::Rgba8::from_fn(8, 6, |_, _| [i * 60, 128, 10, 255]);
                let bytes = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&image), &Default::default()).unwrap();
                std::fs::write(&path, bytes).unwrap();
                path.to_string_lossy().into_owned()
            })
            .collect();
        for interleave in [false, true] {
            let mut app = LightcraftApp::new(Session::with_demo().with_fs(), Default::default());
            let original = app.session.active().unwrap();
            let mut task = ImportTask::new(Vec::new(), json!({}), app.session.library_generation, false).auto();
            let mut job = ImportJob::new(&mut app.session, Default::default()).unwrap();
            let (_, rx) = std::sync::mpsc::channel();
            task.run = Some(ImportRun {
                runner: Runner::Thread(rx),
                cancel: Arc::new(AtomicBool::new(false)),
                total: job.total.clone(),
                done: job.done.clone(),
                opts: job.opts.clone(),
                now: job.now().into(),
                album: None,
                album_name: None,
            });
            let prepared = job.prepare_files(vec![paths[0].clone()], &AtomicBool::new(false));
            commit_batch(&mut app, &mut task, prepared);
            assert_eq!(app.session.active(), Some(original));
            if interleave {
                app.run("photo.rate", json!({"rating": 5})).unwrap();
                app.run("develop.set", json!({"control": "light.exposure", "value": 1.0})).unwrap();
            }
            let prepared = job.prepare_files(vec![paths[1].clone()], &AtomicBool::new(false));
            commit_batch(&mut app, &mut task, prepared);
            finish(&mut app, &egui::Context::default(), task);
            app.session.undo_step().unwrap();
            if interleave {
                let photo = app.session.catalog.photo(original).unwrap();
                assert_eq!(photo.rating, 5);
                assert_eq!(photo.develop.light.exposure, 1.0);
                assert_eq!(app.session.catalog.len(), 25, "only the last batch is undone");
            } else {
                assert_eq!(app.session.catalog.len(), 24, "adjacent import batches are one undo step");
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn bugfix_save_o021_auto_import_keeps_selection_changed_while_worker_was_reading() {
        let dir = std::env::temp_dir().join(format!("bugfix-save-auto-import-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("new.png");
        let image = li_raster::Rgba8::from_fn(8, 6, |_, _| [60, 128, 10, 255]);
        let bytes = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&image), &Default::default()).unwrap();
        std::fs::write(&path, bytes).unwrap();
        let mut app = LightcraftApp::new(Session::with_demo().with_fs(), Default::default());
        let probe = app.session.media.file_probe.take().unwrap();
        let gate = Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
        let worker_gate = gate.clone();
        let (started, ready) = std::sync::mpsc::channel();
        app.session.media.file_probe = Some(Arc::new(move |path| {
            started.send(()).unwrap();
            let (lock, wake) = &*worker_gate;
            let mut released = lock.lock().unwrap();
            while !*released {
                released = wake.wait(released).unwrap();
            }
            probe(path)
        }));
        app.import = Some(ImportTask::new(vec![path.to_string_lossy().into_owned()], json!({}), app.session.library_generation, false).auto());
        let ctx = egui::Context::default();
        tick(&mut app, &ctx);
        ready.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        app.run("library.next", json!({})).unwrap();
        app.session.begin_interaction("light.exposure").unwrap();
        let selection = app.session.selection.clone();
        *gate.0.lock().unwrap() = true;
        gate.1.notify_all();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while app.import.is_some() && std::time::Instant::now() < deadline {
            tick(&mut app, &ctx);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(app.import.is_none());
        assert_eq!(app.session.catalog.len(), 25);
        assert_eq!(app.session.selection, selection);
        assert_eq!(app.session.interaction.as_ref().unwrap().photo, selection.active.unwrap());
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// An import that starts while Auto Import lists its watched folder: the new file is not marked
    /// as tried and skipped; the listings after that import bring it in (upstream LightCraft 5260206f).
    #[test]
    fn auto_import_waits_for_an_import_that_starts_during_its_listing() {
        let mut app = LightcraftApp::new(Session::new(), Default::default());
        app.session.import_defaults.auto_folder = Some("/watch".into());
        let listing = || -> Result<Vec<(String, u64)>, String> { Ok(vec![("/watch/new.png".to_string(), 64)]) };
        app.import = Some(ImportTask::new(Vec::new(), json!({}), app.session.library_generation, false));
        // two listings import a file: the first notes its size, the second finds it unchanged
        auto_listed(&mut app, listing());
        auto_listed(&mut app, listing());
        app.import = None;
        auto_listed(&mut app, listing());
        auto_listed(&mut app, listing());
        let task = app.import.as_ref().expect("the watched file is imported once the other import is done");
        assert_eq!(task.queue, ["/watch/new.png"]);
    }

    /// The same with a Local folder browse: a browse that finishes replaces `app.import`, so Auto
    /// Import doesn't start one beside it (upstream LightCraft 1c1bb4f632).
    #[test]
    fn auto_import_waits_for_a_browse_that_starts_during_its_listing() {
        let mut app = LightcraftApp::new(Session::new(), Default::default());
        app.session.import_defaults.auto_folder = Some("/watch".into());
        let listing = || -> Result<Vec<(String, u64)>, String> { Ok(vec![("/watch/new.png".to_string(), 64)]) };
        let (_tx, rx) = std::sync::mpsc::channel();
        app.scan = Some(ScanTask {
            library_generation: app.session.library_generation,
            progress: Default::default(),
            rx,
            copy: false,
            browse: true,
            sources: vec!["/browse".into()],
            scoped: false,
            scoped_ready: None,
        });
        auto_listed(&mut app, listing());
        auto_listed(&mut app, listing());
        assert!(app.import.is_none(), "no Auto Import for the browse to replace");
        app.scan = None;
        auto_listed(&mut app, listing());
        auto_listed(&mut app, listing());
        let task = app.import.as_ref().expect("the watched file is imported once the browse is done");
        assert_eq!(task.queue, ["/watch/new.png"]);
    }
}

#[cfg(test)]
mod bugfix_develop_tests {
    use super::*;
    #[test]
    fn bugfix_develop_folder_picker_title_reaches_import_destination() {
        let title = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        let chosen = title.clone();
        let mut app = LightcraftApp::new(lightcraft_engine::Session::new(), Default::default());
        app.services.file_dialog = Some(crate::file_dialog::answering(move |request| {
            let crate::FileDialogRequest::Folder { title: Some(purpose) } = request else { return None };
            *chosen.lock().unwrap() = purpose;
            Some(crate::FileDialogAnswer::Paths(vec!["/photos/imported".into()]))
        }));
        app.ui.dialog = Some(crate::state::Dialog::Import { opts: Box::new(ImportDialog { copy: true, ..Default::default() }) });
        let mut h = crate::headless::Headless::new(app, [1400., 1100.], 1.);
        for _ in 0..5 {
            h.step();
        }
        let result = h.request("ui.clickWidget", json!({"id":"button:importDest"}), std::time::Duration::from_secs(10));
        assert_eq!(result["ok"], true, "{result}");
        assert_eq!(*title.lock().unwrap(), "Choose Import Destination");
        let Some(crate::state::Dialog::Import { opts }) = &h.app.ui.dialog else { panic!("review closed") };
        assert_eq!(opts.destination, "/photos/imported");
    }

    #[test]
    fn bugfix_develop_import_choices_survive_settings_roundtrip_and_new_scan() {
        let d = ImportDialog {
            copy: true,
            move_files: true,
            destination: "/photos/2026".into(),
            organize: "custom".into(),
            folder_template: "{date:%Y}".into(),
            rename: "trip-{sequence}".into(),
            dng: true,
            ..Default::default()
        };
        let settings = crate::state::AppSettings { import_defaults: ImportPreferences::from_dialog(&d), ..Default::default() };
        let settings: crate::state::AppSettings = serde_json::from_value(serde_json::to_value(settings).unwrap()).unwrap();
        let mut app = LightcraftApp::new(lightcraft_engine::Session::new(), Default::default());
        app.ui.settings = settings;
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(Ok(ScanOutput {
            candidates: vec![ImportCandidate {
                path: "new/photo.png".into(),
                name: "photo.png".into(),
                format: "PNG".into(),
                kind: Default::default(),
                width: 10,
                height: 10,
                file_size: 100,
                captured: None,
                duplicate: None,
                existing: None,
                local: false,
                error: None,
                preview_only: None,
            }],
            probes: Default::default(),
        }))
        .unwrap();
        app.scan = Some(ScanTask {
            library_generation: app.session.library_generation,
            progress: Default::default(),
            rx,
            copy: false,
            browse: false,
            sources: vec!["new source".into()],
            scoped: false,
            scoped_ready: None,
        });
        poll_scan(&mut app, &egui::Context::default());
        let Some(crate::state::Dialog::Import { opts: state }) = &app.ui.dialog else { panic!("review missing") };
        assert_eq!(ImportPreferences::from_dialog(state), ImportPreferences::from_dialog(&d));
        assert_eq!(state.sources, vec!["new source"]);
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod library_origin_tests {
    use super::*;
    use lightcraft_catalog::MemStore;
    use lightcraft_engine::{
        Session,
        import::{ImportJob, ImportMode, ImportOptions, Organize},
        library::LibraryStores,
    };
    use std::sync::{Arc, atomic::AtomicBool};

    fn switch_library(app: &mut LightcraftApp) -> lightcraft_engine::Result<()> {
        app.session
            .open_library_in(
                LibraryStores { dir: "other-library".into(), catalog: Box::new(MemStore::new()), files: Box::new(MemStore::new()), on_disk: false },
                false,
            )
            .map(|_| ())
    }

    #[test]
    fn library_origin_rejects_readied_moves_and_cleans_abandoned_channels() {
        for disposition in ["commit", "queued-drop", "late-send"] {
            let root = std::env::temp_dir().join(format!("li-import-origin-{}-{disposition}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(&root).unwrap();
            let source = root.join("source.png");
            let pixels = li_raster::Rgba8::from_fn(8, 6, |_, _| [31, 93, 151, 255]);
            let bytes = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&pixels), &Default::default()).unwrap();
            std::fs::write(&source, &bytes).unwrap();
            let destination = root.join("copies");
            let mut app = LightcraftApp::new(Session::new().with_fs(), Default::default());
            app.session.open_library(root.join("library-a"), false).unwrap();
            let generation = app.session.library_generation;
            let options = ImportOptions {
                mode: ImportMode::Move,
                destination: Some(destination.to_string_lossy().into_owned()),
                organize: Organize::Flat,
                ..Default::default()
            };
            let mut job = ImportJob::new(&mut app.session, options).unwrap();
            let prepared = job.prepare_files(vec![source.to_string_lossy().into_owned()], &AtomicBool::new(false));
            assert_eq!(prepared.len(), 1);
            assert!(destination.join("source.png").is_file());
            let (tx, rx) = std::sync::mpsc::channel();
            let mut task = ImportTask::new(Vec::new(), json!({}), generation, false);
            task.run = Some(ImportRun {
                runner: Runner::Thread(rx),
                cancel: Arc::new(AtomicBool::new(false)),
                total: job.total.clone(),
                done: job.done.clone(),
                opts: job.opts.clone(),
                now: job.now().into(),
                album: None,
                album_name: None,
            });
            switch_library(&mut app).unwrap();
            let before = serde_json::to_value(&app.session.catalog).unwrap();
            match disposition {
                "commit" => commit_batch(&mut app, &mut task, prepared),
                "queued-drop" => {
                    assert!(tx.send(PendingImport(Some(prepared))).is_ok());
                    task.run = None;
                }
                _ => {
                    task.run = None;
                    assert!(tx.send(PendingImport(Some(prepared))).is_err());
                }
            }
            assert_eq!(serde_json::to_value(&app.session.catalog).unwrap(), before);
            assert!(app.session.undo.is_empty());
            assert_eq!(std::fs::read(&source).unwrap(), bytes, "discarded Move removed its original");
            assert!(!destination.join("source.png").exists(), "discarded Move left its placed copy");
            drop(task);
            drop(app);
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn library_origin_rejects_queued_import_before_start_and_finished_scan() {
        let mut app = LightcraftApp::new(Session::new(), Default::default());
        start_paths(&mut app, vec!["not-read.png".into()]).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let progress = Arc::new(ScanProgress::default());
        app.scan = Some(ScanTask {
            library_generation: app.session.library_generation,
            progress: progress.clone(),
            rx,
            copy: false,
            browse: false,
            sources: vec!["old".into()],
            scoped: false,
            scoped_ready: None,
        });
        tx.send(Ok(ScanOutput { candidates: vec![ImportCandidate { path: "old.png".into(), ..Default::default() }], probes: Default::default() }))
            .unwrap();
        switch_library(&mut app).unwrap();
        let before = serde_json::to_value(&app.session.catalog).unwrap();
        let ctx = egui::Context::default();
        poll_scan(&mut app, &ctx);
        tick(&mut app, &ctx);
        assert!(app.import.is_none() && app.scan.is_none());
        assert!(app.ui.dialog.is_none());
        assert!(progress.cancel.load(Ordering::Relaxed));
        assert_eq!(serde_json::to_value(&app.session.catalog).unwrap(), before);
        assert!(app.session.undo.is_empty());
    }

    #[test]
    fn library_origin_switch_is_refused_before_mutating_active_import() {
        let mut app = LightcraftApp::new(Session::with_demo(), Default::default());
        start_paths(&mut app, vec!["not-read.png".into()]).unwrap();
        let generation = app.session.library_generation;
        let before = serde_json::to_value(&app.session.catalog).unwrap();
        let error = crate::panels::settings::open_library(&mut app, &json!({"path":"unused-library"})).unwrap_err();
        assert!(error.contains("Finish or cancel"));
        assert_eq!(app.session.library_generation, generation);
        assert_eq!(serde_json::to_value(&app.session.catalog).unwrap(), before);
        assert!(app.import.is_some());
    }
}

#[cfg(test)]
mod trashed_review_tests {
    use super::*;

    fn candidate(path: &str, duplicate: Option<&str>, existing: Option<u64>) -> ImportCandidate {
        ImportCandidate { path: path.into(), duplicate: duplicate.map(str::to_string), existing, ..Default::default() }
    }

    /// Upstream LightCraft 3285e02: in the import review a file whose photo is in Recently Deleted
    /// is checked from the start (importing it restores the photo); unchecking leaves it; other
    /// duplicates stay out.
    #[test]
    fn trashed_duplicates_are_checked_to_be_restored() {
        let mut d = ImportDialog::new(vec![
            candidate("/a/new.jpg", None, None),
            candidate("/a/gone.jpg", Some("path"), Some(7)),
            candidate("/a/dup.jpg", Some("content"), Some(8)),
        ]);
        assert_eq!(d.selected_paths(), vec!["/a/new.jpg".to_string()]);
        d.set_trashed(vec![false, true, false]);
        assert!(d.is_trashed(1) && !d.is_trashed(2));
        assert_eq!(d.selected_paths(), vec!["/a/new.jpg".to_string(), "/a/gone.jpg".to_string()]);
        assert!(d.importable(1) && !d.importable(2));
        d.checked[1] = false;
        assert_eq!(d.selected_paths(), vec!["/a/new.jpg".to_string()], "unchecked: left in Recently Deleted");
        d.checked[2] = true;
        assert_eq!(d.selected_paths().len(), 1, "a live duplicate never imports");
    }

    /// A file whose photo is only browsed (Local) comes from the scan as an ordinary candidate that
    /// still names its record: offered when adding in place; copying or moving would not copy it
    /// (the engine adds it where it is), so there it is left out.
    #[test]
    fn a_browsed_photo_is_importable_only_when_adding_in_place() {
        let mut d = ImportDialog::new(vec![
            candidate("/a/new.jpg", None, None),
            ImportCandidate { local: true, ..candidate("/a/browsed.jpg", None, Some(9)) },
        ]);
        assert!(d.is_browsed(1) && d.importable(1));
        assert_eq!(d.selected_paths().len(), 2, "adding in place: not skipped");
        d.copy = true;
        assert!(!d.importable(1), "copying leaves it where it is");
        assert_eq!(d.selected_paths(), vec!["/a/new.jpg".to_string()]);
        assert!(!d.is_browsed(0), "a new file isn't browsed");
        // its library twin is in Recently Deleted: still offered in place, never copied
        d.copy = false;
        d.candidates[1].duplicate = Some("content".into());
        d.set_trashed(vec![false, true]);
        assert!(d.importable(1));
        d.copy = true;
        assert!(!d.importable(1), "copying would add it where it is");
    }

    /// The review warns that keywords and presets skip a browsed photo only when it matters.
    #[test]
    fn keywords_and_presets_are_flagged_only_when_a_browsed_photo_would_skip_them() {
        let c = ImportCandidate { path: "a.png".into(), local: true, ..Default::default() };
        let mut d = ImportDialog::new(vec![c]);
        assert!(!d.options_skip_browsed(), "nothing set, nothing to skip");
        d.keywords = "beach".into();
        assert!(d.options_skip_browsed());
        d.checked[0] = false;
        assert!(!d.options_skip_browsed(), "unchecked: not imported anyway");
        d.checked[0] = true;
        d.copy = true;
        assert!(!d.options_skip_browsed(), "copying doesn't offer it");
    }

    /// Auto Import never restores: a photo deleted from the library stays deleted although its file
    /// is still in the watched folder.
    #[test]
    fn auto_import_tasks_skip_deleted_photos() {
        let t = ImportTask::new(Vec::new(), json!({}), 0, false).auto();
        assert_eq!(t.params["onDeleted"], "skip");
    }
}

#[cfg(test)]
mod admission_tests;
