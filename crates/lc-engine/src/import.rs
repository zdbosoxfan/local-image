//! Import: files and folders (recursive) → photos.
//!
//! 1. Expand folders recursively into supported files (hidden entries and the library's own
//!    folder are skipped), sorted for a stable order.
//! 2. Skip paths already in the catalog.
//! 3. Probe the rest — dimensions, metadata, and the **content hash** of the bytes — in parallel
//!    on native targets.
//! 4. Skip **duplicates by content** (same bytes already in the library, or twice in this batch).
//!    A duplicate (by path or content) of a photo in Recently Deleted is restored instead, with
//!    its edits, unless the import says otherwise ([`OnDeleted`]).
//! 5. *Add* in place (the photo points at the original file), *copy* into the library's
//!    `Originals/YYYY/YYYY-MM-DD/` folder (names made unique) and point at the copy, or *move*
//!    there: placed like a copy (with its XMP sidecars), and the original removed only once its
//!    catalog record is committed and saved (see [`crate::import_move`] for the safety rules).
//! 6. Apply each photo's XMP sidecar (or a raw/DNG, JPEG, TIFF, PNG or WebP file's embedded XMP): the sidecar wins for
//!    metadata and develop settings are restored (see [`crate::sidecar`]). Its capture time fills
//!    in when the file has none (read before step 5, so it also files and names the copy).
//! 7. Optionally apply a preset and add keywords (the import dialog's options).
//! 8. Commit all new photos as one undoable op. (Undoing a move removes the catalog records;
//!    the files stay at the destination — undo never moves files back over a card.)
//!
//! The import dialog first calls [`scan`] (`library.importPreview`): the same expansion, probing
//! and duplicate detection without adding anything, so the user can review the candidates. The
//! probes are kept and reused by the import that follows.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use lightcraft_catalog::{MediaKind, Op, Photo, PhotoId, Source};
use serde::{Deserialize, Serialize};

use crate::Session;
use crate::media::ProbeInfo;

/// File extensions LightCraft imports (lower case).
pub const EXTENSIONS: &[&str] = lightcraft_codecs::PHOTO_EXTENSIONS;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ImportMode {
    /// Reference the files where they are.
    #[default]
    Add,
    /// Copy the files into the library's `Originals/` folder.
    Copy,
    /// Move the files there: as Copy, then each original (and its sidecars) is removed from the
    /// source once the copy is verified and catalogued.
    Move,
}

/// Organisational metadata inherited by a newly saved derivative. Kept separate
/// from technical metadata and Develop settings probed from the new file.
#[derive(Clone, Debug)]
pub struct InheritedOrganization {
    pub rating: u8,
    pub flag: lightcraft_catalog::Flag,
    pub label: Option<lightcraft_catalog::ColorLabel>,
    pub keywords: Vec<String>,
    /// IPTC text: a non-empty value fills the field when the new file has none of its own.
    pub title: String,
    pub caption: String,
    pub copyright: String,
    pub creator: String,
    pub location: String,
    pub city: String,
    pub state: String,
    pub country: String,
}

/// What an import does with a file the library already has in Recently Deleted (ported from
/// upstream LightCraft 2928880 + 3285e02, without the `fresh` mode).
///
/// Someone who imports such a file wants the photo in the library again, so the default brings
/// it back: before, the import skipped it as "already in the library" while the grid showed it
/// deleted. Restoring loses nothing — the edits, rating and albums come back with the photo.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OnDeleted {
    /// Bring the trashed photo back, with its edits ([`ImportReport::restored`]); a photo matched
    /// by content whose file is no longer where the library had it is relinked to the imported file.
    #[default]
    Restore,
    /// Leave it there; the report says so ([`Duplicate::existing_deleted`]). Browsing a folder,
    /// Auto Import and other imports the user didn't ask for keep deleted photos deleted.
    Skip,
}

impl OnDeleted {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "restore" => Some(Self::Restore),
            "skip" => Some(Self::Skip),
            _ => None,
        }
    }
}

/// What an import does besides adding the photos.
#[derive(Clone, Debug, Default)]
pub struct ImportOptions {
    /// A file whose photo is in Recently Deleted: restore it (default) or skip it.
    pub on_deleted: OnDeleted,
    /// Internal editor-save handoff; applied only to newly added records, after
    /// sidecars/import defaults and within the same atomic AddPhoto batch.
    pub inherited_organization: Option<InheritedOrganization>,
    pub mode: ImportMode,
    /// Applied to every imported photo (one History entry).
    pub preset: Option<lightcraft_develop::Preset>,
    /// Added to every imported photo.
    pub keywords: Vec<String>,
    /// Browsing a folder: photos come in as `local` (not in the library), and a file with the
    /// same content as one already known is still listed.
    pub local: bool,
    /// Copy: where the copies go (default: the library's `Originals/`).
    pub destination: Option<String>,
    /// Verified, independent copy of the original before import or Move removes it.
    pub second_copy: Option<String>,
    /// Copy: the folders inside the destination.
    pub organize: Organize,
    /// Copy: a file-name template for the copies ([`crate::rename::expand`] tokens: `{name}`,
    /// `{seq:N}`, `{date:%Y%m%d}`, `{camera}`…), numbered from `rename_start`.
    pub rename: Option<String>,
    pub rename_start: usize,
    /// A metadata preset (by name) applied to every imported photo.
    pub metadata_preset: Option<String>,
    /// Copy: raws are copied as DNG (Copy as DNG).
    pub convert_dng: bool,
}

/// How copies are filed in the destination. The date is the capture time, else the time of the
/// import.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Organize {
    /// `YYYY/YYYY-MM-DD/` by capture date.
    #[default]
    ByDay,
    /// `YYYY/YYYY-MM/`.
    ByMonth,
    /// All in the destination itself.
    Flat,
    /// A folder template, e.g. `{date:%Y}/{date:%Y%m%d}` → `2026/20260114/`: the template's own
    /// `/` make the levels, each expanded with the file-name tokens ([`crate::rename::expand_folder`];
    /// never outside the destination).
    Template(String),
}

impl Organize {
    /// `date` | `month` | `flat`, or a folder template (anything with a `{`, `/` or `\`).
    pub fn parse(s: &str) -> Option<Organize> {
        match s {
            "date" | "day" | "byDay" => Some(Organize::ByDay),
            "month" | "byMonth" => Some(Organize::ByMonth),
            "flat" | "none" | "intoOneFolder" => Some(Organize::Flat),
            t if t.contains(['{', '/', '\\']) => Some(Organize::Template(t.trim().to_string())),
            _ => None,
        }
    }

    /// The folders (inside the destination) a copy of `p` goes to.
    pub fn folders(&self, p: &Photo) -> Vec<String> {
        let date = p.date();
        let day = date.get(..10).filter(|d| d.len() == 10).unwrap_or("undated");
        let year = day.get(..4).unwrap_or("undated");
        match self {
            Organize::ByDay => vec![year.into(), day.into()],
            Organize::ByMonth => vec![year.into(), day.get(..7).unwrap_or("undated").into()],
            Organize::Flat => Vec::new(),
            Organize::Template(t) => crate::rename::expand_folder(t, p, 1),
        }
    }
}

/// A file found by [`scan`], for the import review.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ImportCandidate {
    pub path: String,
    pub name: String,
    pub format: String,
    pub kind: MediaKind,
    pub width: u32,
    pub height: u32,
    pub file_size: u64,
    pub captured: Option<String>,
    /// `"path"` (already in the library), `"content"` (same bytes in the library or earlier in this
    /// list): skipped by the import.
    pub duplicate: Option<String>,
    /// The photo that already has it. On a browsed candidate (`local`): its record.
    pub existing: Option<u64>,
    /// The file was only browsed in Local: the library has a record of it (`existing`) that is not in
    /// the library, so it is not a duplicate and importing it promotes that record.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub local: bool,
    /// Not readable.
    pub error: Option<String>,
    /// A raw variant that can't be decoded yet (why): it imports as preview only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview_only: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Duplicate {
    pub path: String,
    /// The photo that already has these bytes (or this path).
    pub existing: Option<u64>,
    /// `"path"` (already imported from there) or `"content"` (same bytes elsewhere).
    pub reason: &'static str,
    /// That photo is in Recently Deleted (see [`OnDeleted`]).
    #[serde(rename = "existingDeleted", skip_serializing_if = "std::ops::Not::not")]
    pub existing_deleted: bool,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct ImportReport {
    pub imported: Vec<u64>,
    pub duplicates: Vec<Duplicate>,
    /// [`OnDeleted::Restore`]: photos brought back from Recently Deleted instead of imported.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub restored: Vec<u64>,
    /// Move: the originals that were moved (and removed from the source).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub moved: Vec<Moved>,
    /// Move: originals (or sidecars) left at the source, and why — the photo may still have been
    /// imported (from its copy, or in place).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub kept: Vec<Kept>,
    /// (path, error)
    pub failed: Vec<(String, String)>,
    /// Files found after expanding folders.
    pub scanned: usize,
    /// Photos whose metadata/develop settings were read from an XMP sidecar (or embedded XMP).
    pub sidecars: usize,
}

/// A file moved by an import.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Moved {
    pub from: String,
    pub to: String,
    /// Its sidecars' new paths.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub sidecars: Vec<String>,
}

/// A source a Move left where it was.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Kept {
    pub path: String,
    pub reason: String,
}

/// The develop settings a photo gets on import: raws start from their as-shot white balance with
/// default sharpening / colour noise reduction, and file-embedded lens corrections on (as the
/// camera intended); a user default preset ([`ImportDefaults`]) goes on top.
pub fn import_defaults(p: &Photo) -> lightcraft_develop::DevelopSettings {
    p.import_defaults()
}

/// Does the photo still look as the camera rendered it (its embedded camera preview is then a
/// fair stand-in)? Not when a default preset changed it on import.
pub fn has_import_look(p: &Photo) -> bool {
    *p.develop == p.camera_defaults()
}

/// User defaults applied on import (Settings → Import; saved in the library's `prefs.json`).
/// Presets are referenced by id; a preset that no longer exists is ignored.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ImportDefaults {
    /// Preset applied to raw files (`None` = the LightCraft default).
    pub raw_preset: Option<String>,
    /// Use a camera's own default (below) when the photo's camera has one.
    pub per_camera: bool,
    /// Per-camera raw defaults, keyed by the camera's make + model as shown in Info
    /// (`"Canon EOS R5"`).
    pub cameras: Vec<CameraDefault>,
    /// Preset applied to non-raw images (JPEG, PNG, TIFF, HEIC…; `None` = none).
    pub other_preset: Option<String>,
    /// Copyright notice given to imported photos that don't carry one (empty = none).
    pub copyright: String,
    /// Creator given to imported photos that don't name one (empty = none).
    pub creator: String,
    /// Metadata preset applied to every imported photo (`metadata.*`; `None` = none).
    pub metadata_preset: Option<String>,
    /// Auto import: a watched folder whose new photos are added as they arrive (`None` = off),
    /// copied into the library's Originals instead of added in place when `auto_copy`, and an
    /// album they go to.
    pub auto_folder: Option<String>,
    pub auto_copy: bool,
    pub auto_album: Option<String>,
    /// The look new raw photos start with (Settings → Import, "Default look
    /// for new photos"; each photo can change it in Develop).
    pub look: lightcraft_develop::Look,
    /// Read user camera profiles without copying them into the library.
    pub camera_profiles_folder: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct CameraDefault {
    /// Make + model (`Meta::camera`).
    pub camera: String,
    /// Preset id; `None` = the LightCraft default for this camera.
    pub preset: Option<String>,
}

impl ImportDefaults {
    /// The preset id that applies to a photo of this kind and camera, if any.
    pub fn preset_for(&self, raw: bool, camera: &str) -> Option<&str> {
        if !raw {
            return self.other_preset.as_deref();
        }
        if self.per_camera
            && let Some(c) = self.cameras.iter().find(|c| !camera.is_empty() && c.camera.eq_ignore_ascii_case(camera))
        {
            return c.preset.as_deref();
        }
        self.raw_preset.as_deref()
    }
}

/// Give a freshly imported photo its default settings: the camera defaults, then the matching
/// default preset ([`ImportDefaults::preset_for`]), remembered as the photo's import look.
pub fn apply_import_defaults(s: &Session, p: &mut Photo) {
    // photos added from now on use the preferred look
    p.look = s.import_defaults.look;
    // metadata defaults fill gaps only: the file's own copyright / creator win
    let d = &s.import_defaults;
    if p.meta.copyright.trim().is_empty() && !d.copyright.trim().is_empty() {
        p.meta.copyright = d.copyright.trim().to_string();
    }
    if p.meta.creator.trim().is_empty() && !d.creator.trim().is_empty() {
        p.meta.creator = d.creator.trim().to_string();
    }
    if let Some(mp) = d.metadata_preset.as_ref().and_then(|n| s.metadata_presets.iter().find(|m| m.name.eq_ignore_ascii_case(n))) {
        crate::cmd::metadata::apply_to(&mut p.meta, &mp.fields);
    }
    let base = p.camera_defaults();
    // a raw shown from its embedded JPEG gets the rendered-file default, not the raw one
    let raw = p.develops_raw();
    let preset = s.import_defaults.preset_for(raw, &p.meta.camera).and_then(|id| s.presets.iter().find(|x| x.id == id));
    match preset {
        Some(pr) => {
            let look = std::sync::Arc::new(pr.apply(&base, 1.0));
            p.develop = look.clone();
            p.import_look = (*look != base).then_some(look);
        }
        None => {
            p.develop = std::sync::Arc::new(base);
            p.import_look = None;
        }
    }
}

pub fn is_supported(path: &Path) -> bool {
    path.extension().is_some_and(|e| lightcraft_codecs::is_readable_extension(&e.to_string_lossy(), true))
}

/// Expand files and folders (recursively) into supported files. `skip` (e.g. the library folder)
/// is never descended into. Each folder's walk is bounded ([`crate::walk::Limits::default`]: 32
/// folder levels, 1,000,000 entries, links to folders followed once so a link loop ends); a walk
/// that stops at a bound is logged.
pub fn expand(paths: &[String], skip: Option<&Path>) -> Vec<String> {
    expand_within(paths, skip, crate::walk::Limits::default()).0
}

/// [`expand`] with the walk bounded by `limits` → (files, whether a walk stopped at a bound).
pub fn expand_within(paths: &[String], skip: Option<&Path>, limits: crate::walk::Limits) -> (Vec<String>, bool) {
    let mut out = Vec::new();
    let mut truncated = false;
    for p in paths {
        let p = Path::new(p);
        if p.components().any(|part| part.as_os_str().to_string_lossy().starts_with("Local Image Move Recovery - ")) {
            continue;
        }
        if skip.is_some_and(|s| p == s) {
            continue;
        }
        if p.is_dir() {
            let w = crate::walk::files_in(p, skip, limits, is_supported);
            if w.truncated {
                log::warn!(
                    "import: stopped looking in {} after {} entries (limits: {} entries, {} folder levels)",
                    p.display(),
                    w.entries,
                    limits.max_entries,
                    limits.max_depth
                );
            }
            truncated |= w.truncated;
            out.extend(w.files.into_iter().map(|f| f.to_string_lossy().to_string()));
        } else {
            // explicitly named files are attempted even with an unknown extension (sniffed)
            out.push(p.to_string_lossy().to_string());
        }
    }
    let mut seen = std::collections::HashSet::new();
    out.retain(|p| seen.insert(p.clone()));
    (out, truncated)
}

/// Probe files (headers + content hash) as an import would. These are library photos read again
/// (Reload, Relink, convert).
pub(crate) fn probe_paths(s: &Session, paths: &[String]) -> Vec<Result<ProbeInfo, String>> {
    probe_all(s.media.file_probe.as_ref(), paths, &ScanProgress::default())
}

fn probe_all(probe: Option<&crate::media::FileProbe>, paths: &[String], progress: &ScanProgress) -> Vec<Result<ProbeInfo, String>> {
    use std::sync::atomic::Ordering::Relaxed;
    let Some(probe) = probe.cloned() else {
        return paths
            .iter()
            .map(|p| {
                Ok(ProbeInfo {
                    format: Path::new(p).extension().map(|e| e.to_string_lossy().to_uppercase()).unwrap_or_default(),
                    ..Default::default()
                })
            })
            .collect();
    };
    #[cfg(not(target_arch = "wasm32"))]
    {
        // reading headers and hashing whole files: the compute budget, at most 8 at once
        let n = lightcraft_sysmem::profile().threads.clamp(1, 8).min(paths.len().max(1));
        if n > 1 {
            let mut results: Vec<Option<Result<ProbeInfo, String>>> = vec![None; paths.len()];
            let next = std::sync::atomic::AtomicUsize::new(0);
            let out = std::sync::Mutex::new(&mut results);
            std::thread::scope(|sc| {
                for _ in 0..n {
                    sc.spawn(|| {
                        loop {
                            let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            if i >= paths.len() {
                                break;
                            }
                            if progress.cancel.load(Relaxed) {
                                break;
                            }
                            let r = probe_file(&probe, &paths[i]);
                            progress.done.fetch_add(1, Relaxed);
                            out.lock().unwrap_or_else(|e| e.into_inner())[i] = Some(r);
                        }
                    });
                }
            });
            return results.into_iter().map(|r| r.unwrap_or_else(|| Err("not probed".into()))).collect();
        }
    }
    paths
        .iter()
        .map(|p| {
            if progress.cancel.load(Relaxed) {
                return Err("cancelled".into());
            }
            let r = probe_file(&probe, p);
            progress.done.fetch_add(1, Relaxed);
            r
        })
        .collect()
}

/// Copy `src` into `root`/`folders` as `name` (default: its own name), made unique with -1, -2…;
/// returns the new path. The copy is verified ([`crate::import_move::copy_new`]: a new file,
/// synced and checked against `probe_hash`, the content hash the probe computed — or compared
/// byte for byte with the source when there is none); a bad one is removed and the photo
/// reported as failed.
fn copy_into(root: &Path, src: &str, folders: &[String], name: Option<&str>, probe_hash: Option<&str>) -> Result<String, String> {
    let dir = folders.iter().fold(root.to_path_buf(), |d, f| d.join(f));
    let name = name
        .map(str::to_string)
        .unwrap_or_else(|| Path::new(src).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "photo".into()));
    let expect = probe_hash.and_then(lightcraft_preview::ContentId::parse);
    crate::import_move::copy_new(Path::new(src), &dir, &name, expect).map(|p| p.to_string_lossy().to_string())
}

/// What a [`scan`] needs from the session, so it can run on another thread (a folder on a network
/// share can take minutes to read).
pub struct ScanInput {
    probe: Option<crate::media::FileProbe>,
    skip: Option<PathBuf>,
    /// path → (photo, its summary, its content hash) for files the catalog has (browsed ones too).
    by_path: HashMap<PathBuf, (PhotoId, ImportCandidate, Option<String>)>,
    /// content hash → photo of the library (a copy that was only browsed in Local isn't in it)
    by_hash: HashMap<String, PhotoId>,
    cache: HashMap<String, ProbeInfo>,
}

/// Progress and cancellation of a running [`scan_with`].
#[derive(Default)]
pub struct ScanProgress {
    /// Files to probe, set once the folders are expanded.
    pub total: std::sync::atomic::AtomicUsize,
    pub done: std::sync::atomic::AtomicUsize,
    pub cancel: std::sync::atomic::AtomicBool,
}

/// The result of [`scan_with`]: the candidates, and the probes to keep for the import that follows.
pub struct ScanOutput {
    pub candidates: Vec<ImportCandidate>,
    pub probes: HashMap<String, ProbeInfo>,
}

impl ScanInput {
    pub fn new(s: &mut Session, paths: &[String]) -> (Self, Vec<String>) {
        let skip = s.library.as_ref().filter(|l| l.on_disk).map(|l| l.dir.clone());
        let mut by_path = HashMap::new();
        let mut by_hash = HashMap::new();
        for p in s.catalog.photos() {
            if let Source::File { path } = &p.source {
                let c = ImportCandidate {
                    path: path.clone(),
                    format: p.format.clone(),
                    kind: p.kind,
                    width: p.width,
                    height: p.height,
                    file_size: p.file_size,
                    captured: p.captured.clone(),
                    // a file that was only browsed (Local) is not in the library: importing it promotes it
                    // (a trashed browse record still counts as the path's)
                    duplicate: (!p.local || p.deleted).then(|| "path".into()),
                    existing: Some(p.id.0),
                    local: p.local && !p.deleted,
                    ..Default::default()
                };
                // a virtual copy shares its original's file: the path is the original's
                if p.copy_of.is_none() || !by_path.contains_key(Path::new(path)) {
                    by_path.insert(PathBuf::from(path), (p.id, c, p.content_hash.clone()));
                }
            }
            if !p.local
                && let Some(h) = &p.content_hash
            {
                by_hash.insert(h.clone(), p.id);
            }
        }
        let input = ScanInput { probe: s.media.file_probe.clone(), skip, by_path, by_hash, cache: std::mem::take(&mut s.import_probes) };
        (input, paths.to_vec())
    }
}

/// Whether the file of a browsed (Local) record is no longer the one that was browsed: its size on disk is not the
/// recorded one, the check the probes kept from a scan go by. A record without a size and a file that can't be read
/// count as unchanged (a file that is gone is the record's own business).
fn local_file_changed(path: &str, recorded: u64) -> bool {
    !cfg!(target_arch = "wasm32") && recorded > 0 && std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() != recorded)
}

/// Find and probe what importing `paths` would add, marking duplicates (by path, or by content
/// against the library and earlier candidates). Nothing is added; the probes are kept for the
/// import that follows.
pub fn scan(s: &mut Session, paths: &[String]) -> Vec<ImportCandidate> {
    let (input, paths) = ScanInput::new(s, paths);
    let out = scan_with(input, &paths, &ScanProgress::default());
    s.import_probes = out.probes;
    out.candidates
}

/// [`scan`] without the session, so it can run on a worker thread. Stops early (returning what it
/// has) when `progress.cancel` is set.
pub fn scan_with(input: ScanInput, paths: &[String], progress: &ScanProgress) -> ScanOutput {
    let files = expand(paths, input.skip.as_deref());
    scan_listed(input, files, progress, false)
}

/// Scan an already capability-enumerated file list. No ambient expansion or metadata reads;
/// one worker invokes the supplied probe serially and observes cancellation between files.
pub fn scan_scoped_with(input: ScanInput, files: &[String], progress: &ScanProgress) -> ScanOutput {
    scan_listed(input, files.to_vec(), progress, true)
}

fn scan_listed(mut input: ScanInput, files: Vec<String>, progress: &ScanProgress, scoped: bool) -> ScanOutput {
    use std::sync::atomic::Ordering::Relaxed;
    // a browsed file that was replaced since is not the one its record describes: it is read again like a new file
    // (the record's stored content, kept from the browse, would give the wrong answer against the library), and
    // its candidate still names the record and says it was only browsed, unless the library has that content
    // (only the files being scanned are checked: the catalog's other records are never looked up)
    let replaced: HashMap<PathBuf, PhotoId> = files
        .iter()
        .filter_map(|f| {
            let (id, c, _) = input.by_path.get(Path::new(f))?;
            (c.local && local_file_changed(f, c.file_size)).then(|| (PathBuf::from(f), *id))
        })
        .collect();
    for path in replaced.keys() {
        input.by_path.remove(path);
    }
    let todo: Vec<String> = files.iter().filter(|f| !input.by_path.contains_key(Path::new(f))).cloned().collect();
    progress.total.store(todo.len(), Relaxed);
    // Reuse only files with the same size and timestamp as the preceding probe.
    let cached: Vec<Option<ProbeInfo>> = todo
        .iter()
        .map(|f| {
            if scoped {
                return None;
            }
            let info = input.cache.remove(f)?;
            (cfg!(target_arch = "wasm32")
                || std::fs::metadata(f)
                    .is_ok_and(|m| m.is_file() && m.len() == info.file_size && info.modified.is_some() && m.modified().ok() == info.modified))
            .then_some(info)
        })
        .collect();
    let missing: Vec<String> = todo.iter().zip(&cached).filter(|(_, c)| c.is_none()).map(|(f, _)| f.clone()).collect();
    progress.done.store(todo.len() - missing.len(), Relaxed);
    let fresh = if scoped {
        missing
            .iter()
            .map(|path| {
                if progress.cancel.load(Relaxed) {
                    return Err("scan cancelled".into());
                }
                let result = match &input.probe {
                    Some(probe) => crate::memory::in_background(|| probe(path)),
                    None => Err("no capability-backed photo probe".into()),
                };
                progress.done.fetch_add(1, Relaxed);
                result
            })
            .collect()
    } else {
        probe_all(input.probe.as_ref(), &missing, progress)
    };
    let mut fresh = fresh.into_iter();
    let probed: Vec<Result<ProbeInfo, String>> =
        cached.into_iter().map(|c| c.map(Ok).unwrap_or_else(|| fresh.next().unwrap_or_else(|| Err("not probed".into())))).collect();
    crate::memory::release();
    let mut probes: HashMap<String, Result<ProbeInfo, String>> = todo.into_iter().zip(probed).collect();
    let mut seen_hash: HashMap<String, Option<u64>> = input.by_hash.into_iter().map(|(h, id)| (h, Some(id.0))).collect();
    let mut out = Vec::with_capacity(files.len());
    let mut kept = HashMap::new();
    for f in files {
        if let Some((id, c, hash)) = input.by_path.get(Path::new(&f)) {
            let mut c = c.clone();
            c.name = Path::new(&f).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| f.clone());
            // a browsed file the library has the content of (or an earlier file here promotes) is a duplicate
            if c.local
                && let Some(h) = hash
            {
                match seen_hash.get(h) {
                    Some(existing) => {
                        c.duplicate = Some("content".into());
                        c.existing = *existing;
                    }
                    None => {
                        seen_hash.insert(h.clone(), Some(id.0));
                    }
                }
            }
            out.push(c);
            continue;
        }
        let name = Path::new(&f).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| f.clone());
        let mut c = ImportCandidate { path: f.clone(), name, ..Default::default() };
        match probes.remove(&f) {
            Some(Ok(info)) => {
                (c.format, c.kind, c.width, c.height, c.file_size, c.captured) =
                    (info.format.clone(), info.kind, info.width, info.height, info.file_size, info.captured.clone());
                c.preview_only = info.preview_only.clone();
                if let Some(h) = &info.content_hash {
                    match seen_hash.get(h) {
                        Some(existing) => {
                            c.duplicate = Some("content".into());
                            c.existing = *existing;
                        }
                        None => {
                            seen_hash.insert(h.clone(), None);
                        }
                    }
                }
                if let Some(id) = replaced.get(Path::new(&f)) {
                    // still the browsed record's file, as for one that is as browsed: Copy and Move leave it out
                    c.local = true;
                    if c.duplicate.is_none() {
                        c.existing = Some(id.0);
                    }
                }
                kept.insert(f, info);
            }
            Some(Err(e)) => c.error = Some(e),
            None => c.error = Some("not probed".into()),
        }
        out.push(c);
    }
    ScanOutput { candidates: out, probes: kept }
}

/// Import files/folders. See the module docs.
pub fn import(s: &mut Session, paths: &[String], mode: ImportMode) -> crate::Result<ImportReport> {
    import_with(s, paths, &ImportOptions { mode, ..Default::default() })
}

/// Import files/folders with options (preset, keywords). See the module docs.
///
/// The file-system half ([`ImportJob::prepare`]: expanding folders, probing, reading sidecars,
/// copying / placing files) and the catalog half ([`commit_prepared`]) are separate so the app can
/// run the first on a worker thread; here both run in turn.
pub fn import_with(s: &mut Session, paths: &[String], opts: &ImportOptions) -> crate::Result<ImportReport> {
    let mut job = ImportJob::new(s, opts.clone())?;
    let prepared = job.prepare(paths, &std::sync::atomic::AtomicBool::new(false));
    // probes a scan left for files not imported now stay for a later import
    s.import_probes.extend(std::mem::take(&mut job.cache));
    commit_prepared(s, &job.opts, &job.now, prepared)
}

/// Everything the file-system half of an import needs, detached from the session so it can run
/// on another thread (a network share or a card can take minutes). Built by [`ImportJob::new`];
/// [`ImportJob::prepare`] may be called for several batches in turn (renamed copies keep counting,
/// duplicates are found across batches); each batch is then [`commit_prepared`] on the session.
pub struct ImportJob {
    pub opts: ImportOptions,
    /// The mode in effect (Copy / Move become Add in a library without its own folder).
    mode: ImportMode,
    lib_dir: Option<PathBuf>,
    copy_root: Option<PathBuf>,
    /// path → (photo, a Local browse record?, its content hash)
    by_path: HashMap<String, (PhotoId, bool, Option<String>)>,
    /// path → the size the record of a browsed (Local) file has: a file of another size has been replaced since
    /// it was browsed ([`local_file_changed`])
    local_sizes: HashMap<String, u64>,
    /// content hash → the photo that has it (`None`: a file earlier in this import)
    by_hash: HashMap<String, Option<PhotoId>>,
    probe: Option<crate::media::FileProbe>,
    file_bytes: Option<crate::merge::ByteReader>,
    /// Probes from a preceding scan (not read again).
    cache: HashMap<String, ProbeInfo>,
    naming: crate::sidecar::SidecarNaming,
    /// The library's files each batch's arrivals are ranked against for the ownership of the
    /// shared stem sidecars they read ([`crate::sidecar::ImportStems`]); each batch adds its own
    /// arrivals, so a file in a later batch than its raw still yields the stem sidecar to it.
    stem_library: Vec<(String, MediaKind, u64)>,
    now: String,
    seq: usize,
    /// Files found so far (folders expanded) and handled so far, for progress.
    pub total: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    pub done: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// Copies run at once (`None`: as many as the heavy-job permits allow); tests compare 1 and N.
    pub(crate) copy_workers: Option<usize>,
}

/// The outcome of [`ImportJob::prepare`] for one batch, in file order.
#[derive(Debug, Default)]
pub struct Prepared {
    pub scanned: usize,
    items: Vec<PreparedItem>,
}

#[derive(Debug)]
enum PreparedItem {
    /// A Local (browsed) record imported for real; with what its file is now when the file was replaced since it was
    /// browsed (the record is brought up to date).
    Promote(PhotoId, Option<Box<ProbeInfo>>),
    Duplicate {
        path: String,
        existing: Option<PhotoId>,
        reason: &'static str,
        hash: Option<String>,
    },
    Failed(String, String),
    Kept(Kept),
    Ready(Box<ReadyFile>),
}

#[derive(Debug)]
struct ReadyFile {
    path: String,
    stored: String,
    info: ProbeInfo,
    sidecar: Option<crate::sidecar::SidecarData>,
    placed: Option<crate::import_move::Placed>,
}

impl Prepared {
    /// Undo what the batch did on disk that only a commit would make permanent: files placed by a
    /// Move (their sources were never touched). Copies stay, like copies of a failed commit.
    pub fn rollback(&self) {
        for it in &self.items {
            if let PreparedItem::Ready(r) = it
                && let Some(pl) = &r.placed
            {
                crate::import_move::rollback(pl);
            }
        }
    }

    /// Entries in the batch (after expanding folders).
    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

/// Independent, verified original/sidecar copy, including Local records promoted on import.
fn copy_second_original(path: &str, folder: &str, expected: Option<lightcraft_preview::ContentId>) -> Result<(), String> {
    let src = Path::new(path);
    let root = Path::new(folder);
    if !root.is_dir() || crate::import_move::inside(src, root) {
        return Err("second copy folder is unavailable or contains the source".to_string());
    }
    let name = src.file_name().ok_or("source has no filename")?.to_string_lossy();
    let dst = crate::import_move::copy_new(src, root, &name, expected)?;
    // Keep the sidecars under the collision-resolved backup name.
    let mut sidecar_copies = Vec::new();
    for (sidecar, stem) in crate::import_move::sidecars_of(src) {
        let extension = sidecar.extension().unwrap_or_default().to_string_lossy();
        let target = if stem { dst.with_extension(extension.as_ref()) } else { PathBuf::from(format!("{}.{extension}", dst.display())) };
        if target.exists() && crate::import_move::same_bytes(&sidecar, &target).unwrap_or(false) {
            continue;
        }
        if let Err(e) = crate::import_move::copy_verified(&sidecar, &target, None) {
            for copy in sidecar_copies {
                let _ = std::fs::remove_file(copy);
            }
            let _ = std::fs::remove_file(&dst);
            return Err(format!("second copy sidecar: {e}"));
        }
        sidecar_copies.push(target);
    }
    Ok(())
}

impl ImportJob {
    /// Snapshot what an import with `opts` needs from the session (no file-system calls). Takes
    /// the probes a preceding scan left ([`Session::import_probes`]).
    pub fn new(s: &mut Session, opts: ImportOptions) -> crate::Result<Self> {
        let mode = opts.mode;
        // Only a library on disk has an `Originals/` folder. The browser build keeps the bytes of
        // every added file in its own storage already, so "copy" there means "add".
        let transfer = matches!(mode, ImportMode::Copy | ImportMode::Move);
        let mode = if transfer && s.library.as_ref().is_some_and(|l| !l.on_disk) { ImportMode::Add } else { mode };
        if mode == ImportMode::Move && opts.local {
            return Err(crate::EngineError::Other("browsing a folder never moves its files".into()));
        }
        let lib_dir = s.library.as_ref().filter(|l| l.on_disk).map(|l| l.dir.clone());
        // where copies go: the chosen folder, else the library's Originals/
        let copy_root = opts
            .destination
            .as_deref()
            .filter(|d| !d.trim().is_empty())
            .map(std::path::PathBuf::from)
            .or_else(|| lib_dir.as_ref().map(|l| l.join("Originals")));
        if matches!(mode, ImportMode::Copy | ImportMode::Move) && copy_root.is_none() {
            return Err(crate::EngineError::Other("copying or moving needs a destination folder or an open library".into()));
        }
        if let Some(folder) = &opts.second_copy {
            let root = Path::new(folder);
            if !root.is_absolute() || !root.is_dir() {
                return Err(crate::EngineError::Other("second copy needs an existing absolute folder (connect the backup drive)".into()));
            }
            if copy_root
                .as_ref()
                .is_some_and(|primary| primary == root || primary.canonicalize().ok().is_some_and(|p| root.canonicalize().ok() == Some(p)))
            {
                return Err(crate::EngineError::Other("choose a separate folder for the second copy".into()));
            }
        }
        let mut by_path = HashMap::new();
        let mut local_sizes = HashMap::new();
        let mut by_hash = HashMap::new();
        for p in s.catalog.photos() {
            if let Source::File { path } = &p.source {
                // a virtual copy shares its original's file: the path is the original's
                if p.copy_of.is_none() || !by_path.contains_key(path.as_str()) {
                    by_path.insert(path.clone(), (p.id, p.local, p.content_hash.clone()));
                }
                if p.local {
                    local_sizes.insert(path.clone(), p.file_size);
                }
            }
            // (a copy that was only browsed in Local isn't in the library)
            if !p.local
                && let Some(h) = &p.content_hash
            {
                by_hash.insert(h.clone(), Some(p.id));
            }
        }
        Ok(ImportJob {
            seq: opts.rename_start.max(1),
            opts,
            mode,
            lib_dir,
            copy_root,
            by_path,
            local_sizes,
            by_hash,
            probe: s.media.file_probe.clone(),
            file_bytes: s.media.file_bytes.clone(),
            cache: std::mem::take(&mut s.import_probes),
            naming: s.xmp.naming,
            stem_library: crate::sidecar::ImportStems::library_files(&s.catalog),
            now: (s.clock)(),
            total: Default::default(),
            done: Default::default(),
            copy_workers: None,
        })
    }

    /// The file-system half of importing `paths`: expand folders, skip known paths, probe, skip
    /// duplicates by content, read sidecars, copy or place (Move) the files. Nothing in the
    /// catalog changes. Stops before the next file once `cancel` is set.
    pub fn prepare(&mut self, paths: &[String], cancel: &std::sync::atomic::AtomicBool) -> Prepared {
        let files = self.expand(paths);
        self.prepare_files(files, cancel)
    }

    /// Expand `paths` (folders recursively, the library's own folder skipped) into the files an
    /// import would handle; counted in [`ImportJob::total`].
    pub fn expand(&self, paths: &[String]) -> Vec<String> {
        if self.mode == ImportMode::Move {
            for path in paths {
                let path = Path::new(path);
                crate::import_move::recover_pending(if path.is_dir() { path } else { path.parent().unwrap_or(Path::new(".")) });
            }
        }
        let files = expand(paths, self.lib_dir.as_deref());
        self.total.fetch_add(files.len(), std::sync::atomic::Ordering::Relaxed);
        files
    }

    /// When the import started ([`Session::clock`]), for [`commit_prepared`].
    pub fn now(&self) -> &str {
        &self.now
    }

    /// [`ImportJob::prepare`] for files [`ImportJob::expand`] returned.
    pub fn prepare_files(&mut self, files: Vec<String>, cancel: &std::sync::atomic::AtomicBool) -> Prepared {
        use std::sync::atomic::Ordering::Relaxed;
        let opts = self.opts.clone();
        let mode = self.mode;
        let mut out = Prepared { scanned: files.len(), items: Vec::new() };
        let mut todo = Vec::new();
        // browsed files replaced since: probed again with `todo`, their records brought up to date as they join the library
        let mut changed: HashMap<String, PhotoId> = HashMap::new();
        for f in files {
            match self.by_path.get(f.as_str()).cloned() {
                Some((id, true, hash)) if !opts.local => {
                    if local_file_changed(&f, self.local_sizes.get(f.as_str()).copied().unwrap_or(0)) {
                        changed.insert(f.clone(), id);
                        todo.push(f);
                        continue;
                    }
                    // a library photo with the same content comes first, and a file promoted earlier
                    // (here or in a previous batch) counts as the library's from then on
                    if let Some(h) = &hash
                        && let Some(existing) = self.by_hash.get(h)
                    {
                        out.items.push(PreparedItem::Duplicate { path: f, existing: *existing, reason: "content", hash });
                        self.done.fetch_add(1, Relaxed);
                        continue;
                    }
                    // a file that was only browsed (Local) joins the library when it is imported for real
                    if let Some(folder) = &opts.second_copy
                        && let Err(error) = copy_second_original(&f, folder, None)
                    {
                        out.items.push(PreparedItem::Failed(f, format!("second copy: {error}")));
                        self.done.fetch_add(1, Relaxed);
                        continue;
                    }
                    if let Some(h) = &hash {
                        self.by_hash.insert(h.clone(), Some(id));
                    }
                    self.by_path.insert(f, (id, false, hash));
                    out.items.push(PreparedItem::Promote(id, None));
                    self.done.fetch_add(1, Relaxed);
                }
                Some((id, _, _)) => {
                    out.items.push(PreparedItem::Duplicate { path: f, existing: Some(id), reason: "path", hash: None });
                    self.done.fetch_add(1, Relaxed);
                }
                None => todo.push(f),
            }
        }

        // files a preceding scan already probed are not read again (a network share is slow to read),
        // as long as they are still there, as they were: a file gone or changed since is probed again
        // (upstream LightCraft 5a21fc9)
        // Copy/move still transfer the version the user reviewed, even when a timestamp
        // mismatch makes us refresh its metadata. Do not silently accept changed contents.
        let reviewed_hashes: HashMap<String, String> = if matches!(self.mode, ImportMode::Copy | ImportMode::Move) {
            todo.iter().filter_map(|path| Some((path.clone(), self.cache.get(path)?.content_hash.clone()?))).collect()
        } else {
            HashMap::new()
        };
        let cached: Vec<Option<ProbeInfo>> = todo
            .iter()
            .map(|f| {
                // (the web's files are not std::fs files: kept as probed)
                self.cache.remove(f).filter(|info| {
                    cfg!(target_arch = "wasm32")
                        || std::fs::metadata(f)
                            .is_ok_and(|m| m.is_file() && m.len() == info.file_size && info.modified.is_some() && m.modified().ok() == info.modified)
                })
            })
            .collect();
        let missing: Vec<String> = todo.iter().zip(&cached).filter(|(_, c)| c.is_none()).map(|(f, _)| f.clone()).collect();
        let progress = ScanProgress::default();
        let mut fresh = probe_all(self.probe.as_ref(), &missing, &progress).into_iter();
        let probed: Vec<Result<ProbeInfo, String>> =
            cached.into_iter().map(|c| c.map(Ok).unwrap_or_else(|| fresh.next().unwrap_or_else(|| Err("not probed".into())))).collect();
        crate::memory::release();
        // Who owns the shared stem sidecar (`IMG_0001.xmp`) among the library's files and the ones
        // arriving with this import: a JPEG or a TIFF arriving beside its raw reads its own sidecar
        // and never the raw's packet.
        let arrivals: Vec<(&str, MediaKind)> =
            todo.iter().zip(&probed).filter_map(|(path, info)| info.as_ref().ok().map(|i| (path.as_str(), i.kind))).collect();
        let stems = crate::sidecar::ImportStems::for_import(&self.stem_library, arrivals.iter().copied());
        // the ids they draw when the import commits are above every catalogued one
        self.stem_library.extend(arrivals.into_iter().map(|(path, kind)| (path.to_string(), kind, u64::MAX)));
        // Copies (copy, sync, verify; optional DNG conversion) run on a bounded group of threads
        // while this loop goes on in file order; everything that decides names, folders, sequence
        // numbers and duplicates stays here, in order.
        // never more copy threads than files (a single file is copied right here)
        let workers = if cfg!(target_arch = "wasm32") {
            1
        } else {
            self.copy_workers.unwrap_or_else(|| lightcraft_sysmem::heavy_jobs().max_jobs()).min(todo.len())
        };
        let copies = Copies::new(workers, self.file_bytes.clone(), self.done.clone(), cancel, lightcraft_sysmem::heavy_jobs());
        let mut entries: Vec<Entry> = Vec::new();
        // content hash → the copy (task) of an earlier file in this batch that had it, until known
        let mut pending_hash: HashMap<String, usize> = HashMap::new();
        copies.run(cancel, |copies| {
            for (path, info) in todo.into_iter().zip(probed) {
                if cancel.load(Relaxed) {
                    break;
                }
                let mut info = match info {
                    Ok(i) => i,
                    Err(e) => {
                        self.done.fetch_add(1, Relaxed);
                        log::warn!("import {path}: {e}");
                        entries.push(Entry::Done(PreparedItem::Failed(path, e)));
                        continue;
                    }
                };
                if let Some(reviewed) = reviewed_hashes.get(&path)
                    && info.content_hash.as_ref() != Some(reviewed)
                {
                    self.done.fetch_add(1, Relaxed);
                    entries.push(Entry::Done(PreparedItem::Failed(
                        path,
                        "the file changed meanwhile after import review; review it again before copying or moving".into(),
                    )));
                    continue;
                }
                // a file earlier in this batch with the same bytes: a duplicate once its copy is
                // known to have worked (a failed copy imported nothing)
                if let Some(h) = &info.content_hash
                    && !opts.local
                    && let Some(task) = pending_hash.remove(h)
                    && copies.outcome(task).is_copied()
                {
                    self.by_hash.insert(h.clone(), None);
                }
                if !opts.local
                    && let Some(h) = info.content_hash.clone()
                    && let Some(existing) = self.by_hash.get(&h).copied()
                {
                    self.done.fetch_add(1, Relaxed);
                    entries.push(Entry::Done(PreparedItem::Duplicate { path, existing, reason: "content", hash: Some(h) }));
                    continue;
                }
                // a browsed file replaced since it was browsed, and not a copy of what the library has: its record takes what the
                // file is now (size, dimensions, content) as it joins the library
                if let Some(id) = changed.remove(&path) {
                    self.done.fetch_add(1, Relaxed);
                    if let Some(folder) = &opts.second_copy
                        && let Err(e) =
                            copy_second_original(&path, folder, info.content_hash.as_deref().and_then(lightcraft_preview::ContentId::parse))
                    {
                        entries.push(Entry::Done(PreparedItem::Failed(path, format!("second copy: {e}"))));
                        continue;
                    }
                    if let Some(h) = &info.content_hash {
                        self.by_hash.insert(h.clone(), Some(id));
                    }
                    self.by_path.insert(path, (id, false, info.content_hash.clone()));
                    entries.push(Entry::Done(PreparedItem::Promote(id, Some(Box::new(info)))));
                    continue;
                }
                // the XMP sidecar (or a file's embedded XMP), read before copying: its capture time files
                // and names the copy when the file itself has none
                let raw = info.kind == MediaKind::Raw;
                let has_embedded_xmp = raw || matches!(info.format.to_ascii_uppercase().as_str(), "JPEG" | "JPG" | "TIFF" | "TIF" | "PNG" | "WEBP");
                let mut embedded_sidecar =
                    info.xmp.as_deref().filter(|_| has_embedded_xmp).and_then(|x| match crate::sidecar::parse_sidecar(x, raw) {
                        Ok(sc) => Some(sc),
                        Err(e) => {
                            log::warn!("import {path}: embedded XMP: {e}");
                            None
                        }
                    });
                // Embedded XMP on a rendered file (JPEG, TIFF, PNG, WebP) has develop adjustments
                // already baked into the pixels; only raws/DNGs keep foreign develop settings from embedded XMP.
                if !raw && let Some(sc) = &mut embedded_sidecar {
                    sc.develop = None;
                }
                let external_sidecar = crate::sidecar::find_sidecar_for_import(&stems, self.naming, &path)
                    .and_then(|f| crate::sidecar::read_sidecar_text(&f))
                    .and_then(|x| match crate::sidecar::parse_sidecar(&x, raw) {
                        Ok(sc) => Some(sc),
                        Err(e) => {
                            log::warn!("import {path}: XMP: {e}");
                            None
                        }
                    });
                // the sidecar wins for what it states; the file's own XMP fills in the rest
                let sidecar = match (embedded_sidecar, external_sidecar) {
                    (Some(mut embedded), Some(external)) => {
                        embedded.override_with(external);
                        Some(embedded)
                    }
                    (Some(embedded), None) => Some(embedded),
                    (None, Some(external)) => Some(external),
                    (None, None) => None,
                };
                if info.captured.is_none() {
                    info.captured = sidecar.as_ref().and_then(|sc| sc.captured.clone());
                }
                if let Some(folder) = &opts.second_copy {
                    let result = copy_second_original(&path, folder, info.content_hash.as_deref().and_then(lightcraft_preview::ContentId::parse));
                    if let Err(e) = result {
                        self.done.fetch_add(1, Relaxed);
                        entries.push(Entry::Done(PreparedItem::Failed(path, format!("second copy: {e}"))));
                        continue;
                    }
                }
                let mut placed = None;
                let stored = match (mode, &self.copy_root) {
                    (ImportMode::Copy | ImportMode::Move, Some(root))
                        if !crate::import_move::inside(Path::new(&path), root)
                            && !self.lib_dir.as_ref().is_some_and(|l| crate::import_move::inside(Path::new(&path), l)) =>
                    {
                        // the templates see the photo as it will be catalogued (undated: the import time)
                        let own = Path::new(&path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                        let mut q = Photo::new(PhotoId(0), Source::File { path: path.clone() }, &own, &info.format, 0, 0, &self.now);
                        q.captured = info.captured.clone();
                        q.meta = info.meta.clone();
                        if let Some(sc) = &sidecar {
                            crate::sidecar::merge_into(&mut q, sc, &self.now);
                        }
                        let name = opts.rename.as_deref().filter(|t| !t.trim().is_empty()).map(|t| {
                            let n = crate::rename::expand(t, &q, self.seq);
                            self.seq += 1;
                            n
                        });
                        let folders = opts.organize.folders(&q);
                        if mode == ImportMode::Move && !crate::import_move::is_symlink(Path::new(&path)) {
                            self.done.fetch_add(1, Relaxed);
                            let dir = folders.iter().fold(root.to_path_buf(), |d, f| d.join(f));
                            let name = name.unwrap_or(own);
                            // a copy queued before it that could take the same name goes first
                            copies.wait_for_name(&name_key(&dir, &name));
                            match crate::import_move::place(Path::new(&path), &dir, &name) {
                                Ok(pl) => {
                                    let dst = pl.dst.to_string_lossy().to_string();
                                    placed = Some(pl);
                                    dst
                                }
                                Err(e) => {
                                    entries.push(Entry::Done(PreparedItem::Failed(path, e)));
                                    continue;
                                }
                            }
                        } else {
                            if mode == ImportMode::Move {
                                let reason = "a symbolic link: the file it points to was copied, the link and its target stay";
                                entries.push(Entry::Done(PreparedItem::Kept(Kept { path: path.clone(), reason: reason.into() })));
                            }
                            // Copy as DNG: the copied raw becomes a DNG (the copy is ours to replace)
                            let dng = opts.convert_dng
                                && mode == ImportMode::Copy
                                && info.kind == MediaKind::Raw
                                && !info.format.eq_ignore_ascii_case("DNG");
                            let task = copies.submit(CopyTask {
                                root: root.clone(),
                                src: path.clone(),
                                folders,
                                name,
                                hash: info.content_hash.clone(),
                                dng,
                                cost: copy_cost(info.file_size, dng),
                            });
                            if let Some(h) = &info.content_hash {
                                pending_hash.insert(h.clone(), task);
                            }
                            entries.push(Entry::Copy(Box::new(PendingCopy { task, path, info, sidecar })));
                            continue;
                        }
                    }
                    (ImportMode::Move, _) => {
                        self.done.fetch_add(1, Relaxed);
                        let reason = "already inside the destination or the library: added where it is";
                        entries.push(Entry::Done(PreparedItem::Kept(Kept { path: path.clone(), reason: reason.into() })));
                        path.clone()
                    }
                    _ => {
                        self.done.fetch_add(1, Relaxed);
                        path.clone()
                    }
                };
                if let Some(h) = &info.content_hash {
                    self.by_hash.insert(h.clone(), None);
                }
                entries.push(Entry::Done(PreparedItem::Ready(Box::new(ReadyFile { path, stored, info, sidecar, placed }))));
            }
        });
        // Cancellation can leave holes: an earlier task may still be waiting for memory or
        // a colliding name while a later independent copy has already finished. Publish every
        // completed operation in file order, skipping only operations that never started.
        append_completed_entries(entries, &copies.into_outcomes(), &mut self.by_hash, &mut out.items);
        out
    }
}

/// One file of [`ImportJob::prepare_files`] in file order: decided, or waiting for its copy.
enum Entry {
    Done(PreparedItem),
    Copy(Box<PendingCopy>),
}

/// Reconcile completed file effects without assuming cancellation left a prefix. This also
/// retains already prepared Move entries after a skipped symlink-copy task; their normal
/// commit/rollback ownership remains with Prepared and commit_prepared.
fn append_completed_entries(
    entries: Vec<Entry>,
    outcomes: &[CopyOutcome],
    by_hash: &mut HashMap<String, Option<PhotoId>>,
    items: &mut Vec<PreparedItem>,
) {
    for entry in entries {
        match entry {
            Entry::Done(item) => items.push(item),
            Entry::Copy(pending) => {
                let PendingCopy { task, path, mut info, sidecar } = *pending;
                match outcomes.get(task).cloned().unwrap_or(CopyOutcome::Skipped) {
                    CopyOutcome::Copied { stored, dng } => {
                        if let Some(hash) = &info.content_hash {
                            by_hash.insert(hash.clone(), None);
                        }
                        if dng {
                            info.format = "DNG".into();
                        }
                        items.push(PreparedItem::Ready(Box::new(ReadyFile { path, stored, info, sidecar, placed: None })));
                    }
                    CopyOutcome::Failed(error) => items.push(PreparedItem::Failed(path, error)),
                    CopyOutcome::Skipped => {}
                }
            }
        }
    }
}

/// A file whose copy is queued ([`Copies`]) and what it becomes once copied.
struct PendingCopy {
    task: usize,
    path: String,
    info: ProbeInfo,
    sidecar: Option<crate::sidecar::SidecarData>,
}

/// One file to copy into the library (and, with Copy as DNG, convert).
struct CopyTask {
    root: PathBuf,
    src: String,
    folders: Vec<String>,
    name: Option<String>,
    hash: Option<String>,
    dng: bool,
    /// Working memory (heavy-job permit).
    cost: u64,
}

impl CopyTask {
    /// Files whose copies could take each other's names (`IMG.jpg`, `img-1.JPG`, `IMG.CR2` → a
    /// DNG) share a key: they are copied one after the other, in file order, so the names they get
    /// don't depend on which thread is faster.
    fn name_key(&self) -> String {
        let dir = self.folders.iter().fold(self.root.clone(), |d, f| d.join(f));
        let name = self.name.clone().unwrap_or_else(|| Path::new(&self.src).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default());
        name_key(&dir, &name)
    }

    fn run(self, file_bytes: Option<&crate::merge::ByteReader>) -> CopyOutcome {
        let stored = match copy_into(&self.root, &self.src, &self.folders, self.name.as_deref(), self.hash.as_deref()) {
            Ok(p) => p,
            Err(e) => return CopyOutcome::Failed(e),
        };
        if self.dng {
            match crate::cmd::convert::write_dng_with(file_bytes, &stored, String::new()) {
                Ok(dng) => {
                    let _ = std::fs::remove_file(&stored);
                    return CopyOutcome::Copied { stored: dng, dng: true };
                }
                Err(e) => log::warn!("import {}: copy as DNG: {e}", self.src),
            }
        }
        CopyOutcome::Copied { stored, dng: false }
    }
}

/// The key of [`CopyTask::name_key`] for file `name` in `dir`: the folder and the name without
/// extension, case or a `-N` suffix (names made unique, DNGs named after the raw).
fn name_key(dir: &Path, name: &str) -> String {
    let stem = name.rsplit_once('.').map_or(name, |(s, _)| if s.is_empty() { name } else { s }).to_lowercase();
    let base = match stem.rsplit_once('-') {
        Some((b, n)) if !b.is_empty() && !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()) => b.to_string(),
        _ => stem,
    };
    format!("{}/{base}", dir.to_string_lossy().to_lowercase())
}

/// Working memory of one import copy: the copy and verify buffers, plus for Copy as DNG the raw
/// decoded twice and the DNG written (about 6× the file).
fn copy_cost(file_size: u64, dng: bool) -> u64 {
    (16 << 20) + if dng { file_size.saturating_mul(6) } else { 0 }
}

#[cfg(test)]
#[test]
fn cancelled_import_releases_permit_wait_without_starting_copy() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    };
    use std::time::Duration;
    for workers in [1, 2] {
        let permits = lightcraft_sysmem::HeavyJobs::new(1, 1024, || lightcraft_sysmem::MemoryNow { available: 4 << 30, rss: None });
        let held = permits.try_admit(1).unwrap();
        let cancel = AtomicBool::new(false);
        let copies = Copies::new(workers, None, Arc::new(AtomicUsize::new(0)), &cancel, &permits);
        let (finished, result) = mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                copies.run(&cancel, |copies| {
                    copies.submit(CopyTask {
                        root: PathBuf::new(),
                        src: "must-not-read".into(),
                        folders: vec![],
                        name: None,
                        hash: None,
                        dng: false,
                        cost: 1,
                    });
                });
                finished.send(()).unwrap();
            });
            assert!(result.recv_timeout(Duration::from_millis(30)).is_err(), "the unrelated permit remains held");
            cancel.store(true, Ordering::Relaxed);
            result.recv_timeout(Duration::from_secs(2)).expect("cancel must finish without the unrelated job releasing its permit");
        });
        assert_eq!(copies.into_outcomes(), vec![CopyOutcome::Skipped]);
        drop(held);
    }
}

#[cfg(test)]
#[test]
fn cancellation_keeps_later_completed_copies_and_prepared_moves_after_a_skipped_waiter() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };
    use std::time::{Duration, Instant};

    let root = std::env::temp_dir().join(format!("li-import-cancel-hole-{}", uuid::Uuid::new_v4()));
    let source = root.join("source");
    let library = root.join("library");
    let destination = library.join("Originals");
    std::fs::create_dir_all(&source).unwrap();
    let image = li_raster::Rgba8::filled(2, 2, [120, 30, 80, 255]);
    let bytes = lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&image), &Default::default()).unwrap();
    for name in ["waiting.png", "copied.png", "moved.png"] {
        std::fs::write(source.join(name), &bytes).unwrap();
    }
    let mut session = Session::new().with_fs();
    session.open_library(&library, false).unwrap();
    let info = ProbeInfo { format: "PNG".into(), width: 2, height: 2, file_size: bytes.len() as u64, ..Default::default() };

    // One unrelated reservation leaves one byte of room. The earlier expensive copy must
    // wait, while the later cheap copy can finish; this order is independent of scheduling.
    let permits = lightcraft_sysmem::HeavyJobs::new(2, 2, || lightcraft_sysmem::MemoryNow { available: (1 << 30) + 2, rss: None });
    let held = permits.try_admit(1).unwrap();
    let cancel = AtomicBool::new(false);
    let copies = Copies::new(2, None, Arc::new(AtomicUsize::new(0)), &cancel, &permits);
    let mut completed_move = None;
    copies.run(&cancel, |copies| {
        for (name, cost) in [("waiting.png", 2), ("copied.png", 1)] {
            copies.submit(CopyTask {
                root: destination.clone(),
                src: source.join(name).to_string_lossy().into_owned(),
                folders: vec![],
                name: None,
                hash: None,
                dng: false,
                cost,
            });
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while Copies::lock(&copies.outcomes).get(1).is_none_or(Option::is_none) && Instant::now() < deadline {
            std::thread::yield_now();
        }
        // A Move prepared before cancellation also remains a completed file effect after the
        // skipped copy, as can happen when Move falls back to copying a symlink first.
        completed_move = Some(crate::import_move::place(&source.join("moved.png"), &destination, "moved.png"));
        cancel.store(true, Ordering::Relaxed);
    });
    let outcomes = copies.into_outcomes();
    assert_eq!(outcomes[0], CopyOutcome::Skipped);
    assert!(matches!(outcomes[1], CopyOutcome::Copied { .. }), "later copy must complete before cancellation: {outcomes:?}");
    let placed = completed_move.unwrap().unwrap();
    let entries = vec![
        Entry::Copy(Box::new(PendingCopy {
            task: 0,
            path: source.join("waiting.png").to_string_lossy().into_owned(),
            info: info.clone(),
            sidecar: None,
        })),
        Entry::Copy(Box::new(PendingCopy {
            task: 1,
            path: source.join("copied.png").to_string_lossy().into_owned(),
            info: info.clone(),
            sidecar: None,
        })),
        Entry::Done(PreparedItem::Ready(Box::new(ReadyFile {
            path: placed.src.to_string_lossy().into_owned(),
            stored: placed.dst.to_string_lossy().into_owned(),
            info,
            sidecar: None,
            placed: Some(placed),
        }))),
    ];
    let mut prepared = Prepared { scanned: 3, items: Vec::new() };
    append_completed_entries(entries, &outcomes, &mut HashMap::new(), &mut prepared.items);
    assert_eq!(prepared.len(), 2);
    let report = commit_prepared(&mut session, &ImportOptions { mode: ImportMode::Move, ..Default::default() }, "2026-10-16", prepared).unwrap();
    assert_eq!(report.imported.len(), 2);
    assert!(source.join("waiting.png").exists());
    assert!(!destination.join("waiting.png").exists());
    assert!(source.join("copied.png").exists(), "Copy keeps its source");
    assert!(!source.join("moved.png").exists(), "the committed Move finishes normally");
    for name in ["copied.png", "moved.png"] {
        let path = destination.join(name);
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        assert!(
            session.catalog.photos().any(|photo| matches!(&photo.source, Source::File { path: stored } if Path::new(stored) == path)),
            "completed destination must be catalogued"
        );
    }
    drop(held);
    session.close_library().unwrap();
    drop(session);
    std::fs::remove_dir_all(root).unwrap();
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum CopyOutcome {
    Copied {
        stored: String,
        dng: bool,
    },
    Failed(String),
    /// Not started: the import was cancelled first.
    Skipped,
}

impl CopyOutcome {
    fn is_copied(&self) -> bool {
        matches!(self, CopyOutcome::Copied { .. })
    }
}

/// The copies of one import batch: submitted in file order, run by up to `workers` threads (one:
/// right away on the submitting thread), each admitted with a heavy-job permit, files that could
/// take each other's names one after the other ([`CopyTask::name_key`]). A cancel skips queued
/// work and interruptible admission waits. Independent later copies may already have finished;
/// append_completed_entries retains them even when an earlier task was skipped.
struct Copies<'a> {
    cancel: &'a std::sync::atomic::AtomicBool,
    permits: &'a lightcraft_sysmem::HeavyJobs,
    workers: usize,
    file_bytes: Option<crate::merge::ByteReader>,
    done: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    outcomes: std::sync::Mutex<Vec<Option<CopyOutcome>>>,
    finished: std::sync::Condvar,
    queue: std::sync::Mutex<Option<std::sync::mpsc::SyncSender<(usize, Option<usize>, CopyTask)>>>,
    last_by_key: std::sync::Mutex<HashMap<String, usize>>,
}

impl<'a> Copies<'a> {
    fn new(
        workers: usize,
        file_bytes: Option<crate::merge::ByteReader>,
        done: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        cancel: &'a std::sync::atomic::AtomicBool,
        permits: &'a lightcraft_sysmem::HeavyJobs,
    ) -> Copies<'a> {
        Copies {
            cancel,
            permits,
            workers: workers.max(1),
            file_bytes,
            done,
            outcomes: Default::default(),
            finished: Default::default(),
            queue: Default::default(),
            last_by_key: Default::default(),
        }
    }

    fn lock<T>(m: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
        m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn set(&self, task: usize, outcome: CopyOutcome) {
        if outcome != CopyOutcome::Skipped {
            self.done.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        if let Some(slot) = Self::lock(&self.outcomes).get_mut(task) {
            *slot = Some(outcome);
        }
        self.finished.notify_all();
    }

    /// Wait for copy `task`'s outcome.
    fn outcome(&self, task: usize) -> CopyOutcome {
        let mut all = Self::lock(&self.outcomes);
        loop {
            match all.get(task) {
                Some(Some(o)) => return o.clone(),
                Some(None) => all = self.finished.wait(all).unwrap_or_else(std::sync::PoisonError::into_inner),
                None => return CopyOutcome::Skipped,
            }
        }
    }

    /// Wait for the last copy queued under name key `key` ([`name_key`]), if any.
    fn wait_for_name(&self, key: &str) {
        let last = Self::lock(&self.last_by_key).get(key).copied();
        if let Some(task) = last {
            let _ = self.outcome(task);
        }
    }

    /// Queue `task` (or, with one worker, copy it now); returns its number.
    fn submit(&self, task: CopyTask) -> usize {
        let n = {
            let mut all = Self::lock(&self.outcomes);
            all.push(None);
            all.len() - 1
        };
        let after = Self::lock(&self.last_by_key).insert(task.name_key(), n);
        let queue = Self::lock(&self.queue).clone();
        match queue {
            Some(tx) => {
                if let Err(e) = tx.send((n, after, task)) {
                    // no worker left (can't happen while `run` is active): copy it here
                    let (_, _, task) = e.0;
                    self.set(n, self.copy(task));
                }
            }
            None => {
                self.set(n, self.copy(task));
            }
        }
        n
    }

    fn copy(&self, task: CopyTask) -> CopyOutcome {
        let cancelled = || self.cancel.load(std::sync::atomic::Ordering::Relaxed);
        let Some(_permit) = self.permits.admit(task.cost, &cancelled) else { return CopyOutcome::Skipped };
        if cancelled() {
            return CopyOutcome::Skipped;
        }
        task.run(self.file_bytes.as_ref())
    }

    /// Run `plan` (which submits copies) with the worker threads going; returns once every copy
    /// has an outcome.
    fn run(&self, cancel: &std::sync::atomic::AtomicBool, plan: impl FnOnce(&Copies)) {
        if self.workers <= 1 {
            return plan(self);
        }
        let (tx, rx) = std::sync::mpsc::sync_channel::<(usize, Option<usize>, CopyTask)>(self.workers);
        let rx = std::sync::Mutex::new(rx);
        std::thread::scope(|sc| {
            let mut started = 0;
            for n in 0..self.workers {
                let spawned = std::thread::Builder::new().name(format!("lc-import-copy-{n}")).spawn_scoped(sc, || {
                    lightcraft_sysmem::set_current_thread_class(lightcraft_sysmem::ThreadClass::Utility);
                    loop {
                        // taken in order; a cancel skips the copies not taken up yet
                        let (next, cancelled) = {
                            let rx = Self::lock(&rx);
                            (rx.recv(), cancel.load(std::sync::atomic::Ordering::Relaxed))
                        };
                        let Ok((task_n, after, task)) = next else { break };
                        if cancelled {
                            self.set(task_n, CopyOutcome::Skipped);
                            continue;
                        }
                        // a file that could take the same name waits for the one before it
                        // (taken up earlier, so never waiting on a later copy); then a permit
                        if let Some(a) = after {
                            let _ = self.outcome(a);
                        }
                        self.set(task_n, self.copy(task));
                    }
                });
                match spawned {
                    Ok(_) => started += 1,
                    Err(e) => log::warn!("import: could not start a copy thread ({e})"),
                }
            }
            // without any copy thread the copies are made one at a time as they are submitted
            if started > 0 {
                *Self::lock(&self.queue) = Some(tx);
            }
            plan(self);
            // no more copies: the workers finish what is queued and stop
            Self::lock(&self.queue).take();
        });
    }

    fn into_outcomes(self) -> Vec<CopyOutcome> {
        self.outcomes.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner).into_iter().map(|o| o.unwrap_or(CopyOutcome::Skipped)).collect()
    }
}

/// A trashed photo's file is not where the library had it (never on the web, where paths are
/// storage keys, not files).
fn trashed_file_is_gone(cat: &lightcraft_catalog::Catalog, id: PhotoId) -> bool {
    !cfg!(target_arch = "wasm32")
        && match cat.photo(id).map(|p| &p.source) {
            Some(Source::File { path }) => !Path::new(path).exists(),
            _ => false,
        }
}

/// The catalog half of an import: add the photos [`ImportJob::prepare`] readied (one undoable op;
/// a Move's sources are removed once it is saved). On a failed commit a Move's placed files are
/// taken back.
pub fn commit_prepared(s: &mut Session, opts: &ImportOptions, now: &str, prepared: Prepared) -> crate::Result<ImportReport> {
    let now = now.to_string();
    let mut report = ImportReport { scanned: prepared.scanned, ..Default::default() };
    let mut ops = Vec::new();
    // Move: placed at the destination, sources untouched until the records are committed
    let mut placed: Vec<crate::import_move::Placed> = Vec::new();
    // photos added by this batch, by content (a duplicate of a file earlier in the import names it)
    let mut new_hash: HashMap<String, PhotoId> = HashMap::new();
    // browsed records brought up to date with their replaced files: their cached previews are stale
    let mut stale: Vec<PhotoId> = Vec::new();
    for it in prepared.items {
        match it {
            PreparedItem::Promote(id, fresh) => {
                // the file was replaced since it was browsed: the record takes what it is now before it joins the library
                if let Some(info) = &fresh {
                    crate::cmd::convert::reload_ops(&s.catalog, id, info, &mut ops, &mut stale);
                }
                if s.catalog.photo(id).is_some_and(|p| p.local) {
                    ops.push(Op::SetLocal { id, local: false });
                }
                report.imported.push(id.0);
            }
            PreparedItem::Duplicate { path, existing, reason, hash } => {
                let existing = existing.or_else(|| {
                    let h = hash?;
                    new_hash
                        .get(&h)
                        .copied()
                        .or_else(|| s.catalog.photos().find(|p| !p.local && p.content_hash.as_deref() == Some(h.as_str())).map(|p| p.id))
                });
                let trashed = existing.filter(|id| s.catalog.photo(*id).is_some_and(|p| p.deleted));
                match trashed {
                    // (browsing a folder in Local only looks: it never restores)
                    Some(id) if opts.on_deleted == OnDeleted::Restore && !opts.local => {
                        if !report.restored.contains(&id.0) {
                            ops.push(Op::SetDeleted { id, deleted: false, deleted_at: None });
                            // matched by content from another path, and the file the record points
                            // at is gone (moved, renamed): the photo follows the file (not onto a
                            // path another record holds, a file only browsed in Local)
                            if reason == "content"
                                && trashed_file_is_gone(&s.catalog, id)
                                && !s.catalog.photos().any(|p| matches!(&p.source, Source::File { path: held } if *held == path))
                            {
                                ops.push(crate::cmd::missing::relink_op(id, &path));
                            }
                            report.restored.push(id.0);
                        }
                    }
                    _ => report.duplicates.push(Duplicate { path, existing: existing.map(|i| i.0), reason, existing_deleted: trashed.is_some() }),
                }
            }
            PreparedItem::Failed(path, e) => report.failed.push((path, e)),
            PreparedItem::Kept(k) => report.kept.push(k),
            PreparedItem::Ready(r) => {
                let ReadyFile { path, stored, info, sidecar, placed: pl } = *r;
                placed.extend(pl);
                let id = s.catalog.alloc_photo_id();
                if let Some(h) = &info.content_hash {
                    new_hash.insert(h.clone(), id);
                }
                let sidecar = sidecar.map(|sc| sc.resolve_label(&s.catalog)).filter(|sc| *sc != crate::sidecar::SidecarData::default());
                // the photo is upright as the file's own orientation turns it, when the file states one
                let sidecar = sidecar.map(|sc| crate::sidecar::SidecarData { orientation: info.orientation.or(sc.orientation), ..sc });
                // a copy is catalogued under its new name
                let name = Path::new(&stored).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| path.clone());
                let mut p = Photo::new(id, Source::File { path: stored }, &name, &info.format, info.width, info.height, &now);
                p.kind = info.kind;
                p.file_size = info.file_size;
                p.captured = info.captured;
                p.meta = info.meta;
                p.as_shot_wb = info.as_shot_wb;
                p.measured_wb = info.measured_wb;
                p.content_hash = info.content_hash;
                p.embedded_lens = info.embedded_lens;
                p.preview_only = info.preview_only.clone();
                apply_import_defaults(s, &mut p);
                if let Some(sc) = &sidecar {
                    crate::sidecar::merge_into(&mut p, sc, &now);
                    report.sidecars += 1;
                }
                if let Some(mp) = opts.metadata_preset.as_ref().and_then(|n| s.metadata_presets.iter().find(|m| m.name.eq_ignore_ascii_case(n))) {
                    crate::cmd::metadata::apply_to(&mut p.meta, &mp.fields);
                }
                for k in &opts.keywords {
                    let k = lightcraft_catalog::keywords::clean(k);
                    if !k.is_empty() && !p.meta.keywords.iter().any(|x| x.eq_ignore_ascii_case(&k)) {
                        p.meta.keywords.push(k);
                    }
                }
                if let Some(inherited) = &opts.inherited_organization {
                    p.rating = inherited.rating.min(5);
                    p.flag = inherited.flag;
                    p.label = inherited.label;
                    for keyword in &inherited.keywords {
                        if !p.meta.keywords.iter().any(|existing| existing.eq_ignore_ascii_case(keyword)) {
                            p.meta.keywords.push(keyword.clone());
                        }
                    }
                    let m = &mut p.meta;
                    if m.creator.is_empty() && !inherited.creator.is_empty() {
                        m.creators.clear();
                    }
                    for (field, value) in [
                        (&mut m.title, &inherited.title),
                        (&mut m.caption, &inherited.caption),
                        (&mut m.copyright, &inherited.copyright),
                        (&mut m.creator, &inherited.creator),
                        (&mut m.location, &inherited.location),
                        (&mut m.city, &inherited.city),
                        (&mut m.state, &inherited.state),
                        (&mut m.country, &inherited.country),
                    ] {
                        if field.is_empty() && !value.is_empty() {
                            field.clone_from(value);
                        }
                    }
                }
                if let Some(preset) = &opts.preset {
                    let d = std::sync::Arc::new(preset.apply(&p.develop, 1.0));
                    let label = format!("Preset: {}", preset.name);
                    p.develop = d.clone();
                    p.edited = Some(now.clone());
                    p.history.push(lightcraft_catalog::HistoryStep { label, settings: d });
                }
                report.imported.push(id.0);
                p.local = opts.local;
                if opts.local {
                    // the state as browsed: a later change keeps the record from being forgotten
                    p.set_local_baseline();
                }
                ops.push(Op::AddPhoto { photo: Box::new(p) });
            }
        }
    }
    let log0 = s.pending_log.len();
    let (verb, n) = if report.imported.is_empty() && !report.restored.is_empty() {
        ("Restore", report.restored.len())
    } else {
        ("Add", (report.imported.len() + report.restored.len()).max(1))
    };
    if !ops.is_empty()
        && let Err(e) = s.commit(&format!("{verb} {n} Photo{}", if n == 1 { "" } else { "s" }), Op::Batch { ops })
    {
        // nothing was catalogued: take the moves back (their sources were never touched)
        placed.iter().for_each(crate::import_move::rollback);
        return Err(e);
    }
    for id in stale {
        s.media.forget(id);
    }
    if opts.inherited_organization.is_some() && s.xmp.auto_write {
        s.auto_write_sidecars_for(&report.imported.iter().copied().map(PhotoId).collect::<Vec<_>>());
    }
    if !placed.is_empty() {
        finish_moves(s, placed, log0, &mut report);
    }
    Ok(report)
}

/// Move, after the commit: save the library, then remove each source whose destination is
/// still intact. Nothing is removed when the library can't be saved.
fn finish_moves(s: &mut Session, placed: Vec<crate::import_move::Placed>, log0: usize, report: &mut ImportReport) {
    // (saving here clears the pending ops, so the sidecars `execute` would auto-write are written here)
    let auto: Vec<Op> = if s.xmp.auto_write { s.pending_log.get(log0..).map(<[Op]>::to_vec).unwrap_or_default() } else { Vec::new() };
    let before = s.pending_log.len();
    if let Err(e) = s.persist() {
        for p in placed {
            let reason = format!("the library could not be saved ({e}): the original stays; the photo uses the copy at {}", p.dst.display());
            report.kept.push(Kept { path: p.src.to_string_lossy().to_string(), reason });
        }
        return;
    }
    for p in placed {
        let from = p.src.to_string_lossy().to_string();
        match crate::import_move::finish(&p) {
            Ok(kept) => {
                let sidecars = p.sidecars.iter().map(|sc| sc.dst.to_string_lossy().to_string()).collect();
                report.moved.push(Moved { from, to: p.dst.to_string_lossy().to_string(), sidecars });
                report.kept.extend(kept.into_iter().map(|(path, reason)| Kept { path, reason }));
            }
            Err(reason) => {
                log::warn!("import: move {from}: {reason}");
                report.kept.push(Kept { path: from, reason });
            }
        }
    }
    if s.pending_log.len() < before && s.interaction.is_none() && !auto.is_empty() {
        s.auto_write_sidecars(&auto);
    }
}

/// The current local time as ISO 8601 (`YYYY-MM-DDTHH:MM:SS`, UTC on targets without a clock
/// offset); for [`Session::clock`] on native hosts.
pub fn system_clock() -> String {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
        civil(secs)
    }
    #[cfg(target_arch = "wasm32")]
    {
        "2026-01-01T00:00:00".to_string()
    }
}

/// Unix seconds → `YYYY-MM-DDTHH:MM:SS` (UTC), proleptic Gregorian.
pub fn civil(secs: i64) -> String {
    lightcraft_catalog::dates::civil(secs)
}

impl Session {
    /// A thumbnail for an import candidate (not in the catalog): a raw's embedded preview, else a
    /// small render of the file. `slot` makes the job's photo id unique (`u64::MAX - slot`).
    pub fn candidate_thumb_job(&mut self, c: &ImportCandidate, edge: usize, slot: u64) -> Option<crate::media::QuickJob> {
        if c.error.is_some() {
            return None;
        }
        let id = PhotoId(u64::MAX - slot);
        let mut p = Photo::new(id, Source::File { path: c.path.clone() }, &c.name, &c.format, c.width.max(1), c.height.max(1), "");
        p.kind = c.kind;
        if let Some(info) = self.import_probes.get(&c.path) {
            p.as_shot_wb = info.as_shot_wb;
            p.measured_wb = info.measured_wb;
            p.embedded_lens = info.embedded_lens;
            p.preview_only = info.preview_only.clone();
        }
        p.look = self.import_defaults.look;
        p.develop = std::sync::Arc::new(p.import_defaults());
        let edge = edge.clamp(64, crate::media::SourceLevel::Thumb.max_edge());
        let level = crate::media::SourceLevel::Thumb;
        let source = self.media.origin_ref(&p.source, level.max_edge());
        let key = lightcraft_preview::Hasher128::new().str(&c.path).u64(c.file_size).u64(edge as u64).finish().0 as u64;
        let small = crate::media::RenderJob {
            request_id: 0,
            cache_generation: self.media.rendered.generation(),
            source_key: None,
            photo: id,
            level,
            source,
            origin: p.source.clone(),
            info: crate::media::source_info(&p),
            develops_raw: p.develops_raw(),
            settings: p.develop.clone(),
            request: lightcraft_pipeline::RenderRequest::fit(edge, edge),
            key,
            cache: None,
            stages: None,
            view_cache: None,
            upright_source: None,
        };
        let embedded = match (&self.media.preview_loader, c.kind) {
            (Some(l), MediaKind::Raw) => Some((c.path.clone(), l.clone(), edge)),
            _ => None,
        };
        Some(crate::media::QuickJob { request_id: 0, photo: id, key, cached: Vec::new(), embedded, small: Some(Box::new(small)) })
    }

    /// Use the system clock for import/edit times (native hosts).
    pub fn with_system_clock(mut self) -> Self {
        self.clock = Box::new(system_clock);
        self
    }
}

fn probe_file(probe: &crate::media::FileProbe, path: &str) -> Result<ProbeInfo, String> {
    let before = std::fs::metadata(path).and_then(|m| m.modified()).ok();
    let mut info = probe(path)?;
    let after = std::fs::metadata(path).and_then(|m| m.modified()).ok();
    info.modified = before.filter(|t| Some(*t) == after);
    Ok(info)
}

#[cfg(test)]
mod shared_decode_registry_tests {
    #[test]
    fn shared_decode_heic_imports_and_loads_through_real_library_path() {
        let root = std::env::temp_dir().join(format!("library-heic-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("checker.HIF");
        std::fs::write(&path, include_bytes!("../../lc-codecs/tests/fixtures/shared-decode-heic/checker-64.heic")).unwrap();
        let mut session = crate::Session::new().with_fs();
        let start = std::time::Instant::now();
        let report = super::import(&mut session, &[root.to_string_lossy().into_owned()], super::ImportMode::Add).unwrap();
        assert!(report.failed.is_empty(), "{:?}", report.failed);
        assert_eq!(report.imported.len(), 1);
        let id = lightcraft_catalog::PhotoId(report.imported[0]);
        let source = session.source_now(id, crate::media::SourceLevel::Preview).unwrap();
        assert_eq!((source.width, source.height), (64, 64));
        assert!(source.data.iter().flatten().all(|v| v.is_finite()));
        eprintln!("real Library folder import + preview load,64x64 HEIC: {:?}", start.elapsed());
        drop(session);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn shared_decode_library_import_includes_heif_aliases_jxl_and_existing_arq() {
        for name in ["photo.heic", "photo.HEIF", "photo.HIF", "photo.jxl", "photo.ARQ", "photo.CRW"] {
            assert!(super::is_supported(std::path::Path::new(name)), "{name}");
        }
        assert!(!super::is_supported(std::path::Path::new("photo.avif")));
        assert!(!super::is_supported(std::path::Path::new("notes.txt")));
    }
}

/// One content identity (BLAKE3) for duplicates, Reload and Find Missing.
#[cfg(test)]
mod identity_tests {
    use lightcraft_catalog::PhotoId;
    use lightcraft_preview::ContentId;
    use serde_json::json;

    use crate::Session;
    use crate::media::{ProbeInfo, content_key, refreshed_hash};

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("lc-import-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn png(seed: u8) -> Vec<u8> {
        let (w, h) = (40usize, 24usize);
        let data: Vec<[u8; 4]> = (0..w * h).map(|i| [(i % w * 6) as u8, (i / w * 9) as u8, seed, 255]).collect();
        let img = li_raster::Rgba8 { width: w, height: h, data };
        lightcraft_codecs::encode_png(&lightcraft_codecs::EncodeImage::rgba8(&img), &lightcraft_codecs::EncodeMeta::default()).unwrap()
    }

    fn probe(b3: &str) -> ProbeInfo {
        ProbeInfo { content_hash: Some(b3.into()), ..Default::default() }
    }

    #[test]
    fn refresh_rules_keep_suffixes() {
        let b3 = ContentId::of(b"bytes").to_string();
        let other = ContentId::of(b"other bytes").to_string();
        // unchanged: the probe's own string, or the same identity with a suffix
        assert_eq!(refreshed_hash(Some(&b3), &probe(&b3)), Some(b3.clone()));
        assert_eq!(refreshed_hash(Some(&format!("{b3}:dup7")), &probe(&b3)), Some(format!("{b3}:dup7")));
        // changed files: the fresh identity
        assert_eq!(refreshed_hash(Some(&b3), &probe(&other)), Some(other.clone()));
        assert_eq!(refreshed_hash(Some(&format!("{b3}:dup7")), &probe(&other)), Some(other.clone()));
        assert_eq!(refreshed_hash(None, &probe(&b3)), Some(b3.clone()));
        // hosts' own strings: exact comparison
        assert_eq!(refreshed_hash(Some("abc"), &probe("changed")), Some("changed".into()));
        assert_eq!(refreshed_hash(Some("abc"), &ProbeInfo::default()), None);
    }

    /// Duplicates are caught by BLAKE3 (scan and import), Reload of an unchanged file keeps its
    /// identity and link key, Find Missing finds a renamed file by content, and a real change on
    /// disk gets a new identity.
    #[test]
    fn blake3_identity_finds_duplicates_reload_and_missing() {
        let dir = temp_dir("blake3");
        let (a, bytes) = (dir.join("a.png"), png(1));
        std::fs::write(&a, &bytes).unwrap();
        let mut s = Session::new().with_fs();
        s.execute("library.import", &json!({"paths": [a.to_string_lossy()]})).unwrap();
        let id = s.active().unwrap();
        let b3 = ContentId::of(&bytes).to_string();
        assert_eq!(s.catalog.photo(id).unwrap().content_hash.as_deref(), Some(b3.as_str()), "new imports: BLAKE3");
        let links = content_key(s.catalog.photo(id).unwrap());
        assert_eq!(links, b3);

        // duplicates: Review Import and the import itself
        let b = dir.join("b.png");
        std::fs::write(&b, &bytes).unwrap();
        let c = crate::import::scan(&mut s, &[b.to_string_lossy().to_string()]);
        assert_eq!((c[0].duplicate.as_deref(), c[0].existing), (Some("content"), Some(id.0)), "{c:?}");
        let r = s.execute("library.import", &json!({"paths": [b.to_string_lossy()]})).unwrap();
        assert_eq!(r["imported"], json!([]), "{r}");
        assert_eq!((r["duplicates"][0]["reason"].as_str(), r["duplicates"][0]["existing"].as_u64()), (Some("content"), Some(id.0)), "{r}");

        // Reload of the unchanged file: nothing changes, links keep their key
        assert_eq!(s.execute("photo.reload", &json!({"ids": [id.0]})).unwrap()["reloaded"], json!([]), "stable");
        assert_eq!(content_key(s.catalog.photo(id).unwrap()), links, "no link lost");
        assert_eq!(s.catalog.len(), 1);

        // Find Missing: a renamed file is found by content
        let moved = dir.join("moved");
        std::fs::create_dir_all(&moved).unwrap();
        std::fs::write(moved.join("renamed.png"), &bytes).unwrap();
        let lost = crate::cmd::missing::FindCandidate {
            id: PhotoId(id.0),
            path: dir.join("gone.png").to_string_lossy().into(),
            size: bytes.len() as u64,
            hash: Some(b3.clone()),
        };
        let plan = crate::cmd::missing::plan_find_missing(&[lost], &moved.to_string_lossy()).unwrap();
        assert_eq!(plan.found.first().map(|f| f.by), Some(crate::cmd::missing::MatchBy::Content), "{plan:?}");

        // a real change: a plain new identity
        let changed = png(2);
        std::fs::write(&a, &changed).unwrap();
        s.execute("photo.reload", &json!({"ids": [id.0]})).unwrap();
        assert_eq!(s.catalog.photo(id).unwrap().content_hash, Some(ContentId::of(&changed).to_string()));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
