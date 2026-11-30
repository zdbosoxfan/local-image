//! Read-only camera/lens profiles from the user's own Adobe install or chosen folder.
//! Original files stay whole on disk. No Adobe profiles are redistributed.
use lightcraft_raw::{RawImage, camera_matrices::normalized, dcp::Dcp};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        Arc, OnceLock, PoisonError, RwLock,
        atomic::{AtomicBool, Ordering},
    },
};

#[derive(Clone, Debug)]
pub struct ProfileInfo {
    pub id: String,
    pub name: String,
    pub group: String,
    pub model: String,
    pub path: PathBuf,
}
#[derive(Default)]
struct Registry {
    profiles: BTreeMap<String, (ProfileInfo, Arc<Dcp>)>,
    lenses: BTreeMap<String, (ProfileInfo, Arc<lightcraft_raw::lcp::LcpProfile>)>,
    skipped: usize,
}
/// The profile files under one set of roots. Building it only walks the folders: with Adobe's
/// ~1.3 GB of profiles installed, parsing them takes seconds, which opening a library must not wait
/// for. The files are parsed once, by the first lookup or the thread [`Scan::start`] begins.
struct Scan {
    roots: Vec<PathBuf>,
    /// The files to parse and how many the size limit and read budgets leave out, from [`budgeted`].
    files: Vec<PathBuf>,
    left_out: usize,
    /// Changes when a file to parse is added, removed or rewritten.
    key: u64,
    registry: OnceLock<Registry>,
    /// Set when [`reload`] puts another scan in its place.
    replaced: AtomicBool,
}
impl Scan {
    fn new(roots: Vec<PathBuf>) -> Self {
        let (files, left_out, key) = budgeted(&roots);
        Scan { roots, files, left_out, key, registry: OnceLock::new(), replaced: AtomicBool::new(false) }
    }
    fn start(roots: Vec<PathBuf>) -> Arc<Self> {
        let scan = Arc::new(Scan::new(roots));
        let ahead = scan.clone();
        let started = std::thread::Builder::new().name("lc-camera-profiles".into()).spawn(move || read_ahead(&ahead));
        if let Err(e) = started {
            log::warn!("camera profiles: no background reader ({e}); the first lookup reads them");
        }
        scan
    }
    /// Waits while another thread parses the files.
    fn registry(&self) -> &Registry {
        self.registry.get_or_init(|| read_paths(&self.files, self.left_out))
    }
}
/// A scan replaced before its reader got to it is not parsed: back-to-back reloads would otherwise
/// each parse every profile. A lookup still holding it parses it on its own thread.
fn read_ahead(scan: &Scan) {
    if !scan.replaced.load(Ordering::Relaxed) {
        scan.registry();
    }
}
static SCAN: RwLock<Option<Arc<Scan>>> = RwLock::new(None);
fn scan() -> Arc<Scan> {
    if let Some(scan) = &*SCAN.read().unwrap_or_else(PoisonError::into_inner) {
        return scan.clone();
    }
    SCAN.write().unwrap_or_else(PoisonError::into_inner).get_or_insert_with(|| Scan::start(standard_roots())).clone()
}
pub fn cache_key() -> u64 {
    scan().key
}
fn roots_with(folder: &str) -> Vec<PathBuf> {
    let mut roots = standard_roots();
    if !folder.trim().is_empty() {
        roots.push(PathBuf::from(folder));
    }
    roots
}
/// Use the profiles under the platform locations and `folder`. Folders already in use are not
/// read again; [`reload`] does that.
pub fn configure(folder: &str) {
    let roots = roots_with(folder);
    if SCAN.read().unwrap_or_else(PoisonError::into_inner).as_ref().is_some_and(|scan| scan.roots == roots) {
        return;
    }
    reload(folder);
}
/// Read the profiles under the platform locations and `folder` again, picking up changed files.
pub fn reload(folder: &str) {
    let scan = Scan::start(roots_with(folder));
    if let Some(old) = SCAN.write().unwrap_or_else(PoisonError::into_inner).replace(scan) {
        old.replaced.store(true, Ordering::Relaxed);
    }
}
/// Platform locations documented by Adobe/RawPedia. Linux can choose a copied installation folder.
/// `LOCAL_IMAGE_CAMERA_PROFILE_ROOTS`, a path list, replaces them; empty means none.
pub fn standard_roots() -> Vec<PathBuf> {
    if let Some(list) = std::env::var_os("LOCAL_IMAGE_CAMERA_PROFILE_ROOTS") {
        return std::env::split_paths(&list).filter(|p| !p.as_os_str().is_empty()).collect();
    }
    let mut roots = Vec::new();
    if cfg!(target_os = "macos") {
        roots.push(PathBuf::from("/Library/Application Support/Adobe/CameraRaw"));
        if let Some(home) = std::env::var_os("HOME") {
            roots.push(PathBuf::from(home).join("Library/Application Support/Adobe/CameraRaw"));
        }
        roots.push(PathBuf::from("/Applications/Adobe DNG Converter.app/Contents/Resources/CameraRaw"));
        roots.push(PathBuf::from("/Applications/Adobe DNG Converter.app/Contents/Resources"));
    }
    if cfg!(target_os = "windows") {
        for name in ["PROGRAMDATA", "ALLUSERSPROFILE", "APPDATA"] {
            if let Some(dir) = std::env::var_os(name) {
                roots.push(PathBuf::from(dir).join("Adobe/CameraRaw"));
            }
        }
        for name in ["PROGRAMFILES", "PROGRAMFILES(X86)"] {
            if let Some(dir) = std::env::var_os(name) {
                roots.push(PathBuf::from(dir).join("Common Files/Adobe/Camera Raw"));
            }
        }
    }
    roots.sort();
    roots.dedup();
    roots
}
fn hash_bytes(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf29ce484222325, |h, b| (h ^ u64::from(*b)).wrapping_mul(0x100000001b3))
}
pub fn selection_key(id: &str) -> u64 {
    match id {
        "" => 0,
        "matrix" => 1,
        _ => hash_bytes(id.as_bytes()).max(2),
    }
}
fn matches(model: &str, make: &str, camera: &str) -> bool {
    let n = normalized(model);
    !n.is_empty() && (n == normalized(camera) || n == normalized(&format!("{make}{camera}")))
}
/// Every compatible input profile, preserving alternate Adobe Standard/Camera Matching looks.
pub fn available(make: &str, model: &str) -> Vec<ProfileInfo> {
    let scan = scan();
    let reg = scan.registry();
    let mut out: Vec<_> = reg.profiles.values().filter(|(i, _)| matches(&i.model, make, model)).map(|(i, _)| i.clone()).collect();
    if let Some(p) = Dcp::bundled(make, model) {
        out.push(ProfileInfo {
            id: "bundled".into(),
            name: if p.name.is_empty() { "Bundled Camera Profile".into() } else { p.name },
            group: "Camera Profiles".into(),
            model: p.model,
            path: PathBuf::new(),
        });
    }
    out.sort_by(|a, b| (&a.group, &a.name, &a.id).cmp(&(&b.group, &b.name, &b.id)));
    out
}
pub fn name(id: &str) -> String {
    match id {
        "" => "Automatic".into(),
        "matrix" => "Matrix Only".into(),
        "bundled" => "Bundled Camera Profile".into(),
        _ => scan().registry().profiles.get(id).map(|(i, _)| i.name.clone()).unwrap_or_else(|| "Missing Camera Profile".into()),
    }
}
/// Bound traversal, do not follow symlinks (cycles or paths outside the chosen folder).
/// The explicitly configured root (last) is read first so the budgets in [`budgeted`] cannot
/// fill with Adobe's system profiles before reaching it. Each root is read breadth-first: Adobe's
/// one Adobe Standard profile per camera (CameraProfiles/Adobe Standard) comes before the per-camera
/// alternates nested one level deeper (CameraProfiles/Camera/<model>).
fn profile_paths(roots: &[PathBuf]) -> Vec<(&Path, PathBuf)> {
    let mut paths = Vec::new();
    let mut visited = 0;
    for root in roots.iter().rev() {
        let mut pending = std::collections::VecDeque::from([(root.clone(), 0)]);
        while let Some((dir, depth)) = pending.pop_front() {
            if depth > 12 || visited >= 65536 {
                continue;
            }
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            let mut entries: Vec<_> = entries.flatten().take(65536 - visited).collect();
            entries.sort_by_key(|e| e.path());
            for e in entries {
                visited += 1;
                if visited > 65536 {
                    break;
                }
                let Ok(kind) = e.file_type() else {
                    continue;
                };
                let path = e.path();
                if kind.is_dir() {
                    pending.push_back((path, depth + 1));
                } else if kind.is_file() && path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("dcp") || ext.eq_ignore_ascii_case("lcp")) {
                    paths.push((root.as_path(), path));
                }
            }
        }
    }
    let mut seen = std::collections::BTreeSet::new();
    paths.retain(|(_, path)| seen.insert(path.clone()));
    paths
}
/// The profile files under `roots` that [`read_paths`] parses, in walk order; how many the size limit
/// and read budgets leave out; and their [`cache_key`]. The key hashes each file's path below its
/// root, size and modification time, so a folder keys the same wherever it is mounted, and is 0 with
/// no files to parse.
fn budgeted(roots: &[PathBuf]) -> (Vec<PathBuf>, usize, u64) {
    // (files, bytes) read per kind, camera then lens: Adobe installs hundreds of MB of lens
    // profiles, which must not use up the camera profiles' share.
    let mut budgets = [(0usize, 0u64); 2];
    let (mut files, mut left_out, mut key) = (Vec::new(), 0, 0u64);
    for (root, path) in profile_paths(roots) {
        let lens = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("lcp"));
        let meta = match path.metadata() {
            Ok(m) if m.len() <= 32 * 1024 * 1024 => m,
            _ => {
                left_out += 1;
                continue;
            }
        };
        let (count, total) = &mut budgets[usize::from(lens)];
        if *count == 4096 || *total + meta.len() > 256 * 1024 * 1024 {
            left_out += 1;
            continue;
        }
        *count += 1;
        *total += meta.len();
        let modified = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).unwrap_or_default();
        let below: Vec<_> = path.strip_prefix(root).unwrap_or(&path).iter().map(|part| part.to_string_lossy()).collect();
        key = key.wrapping_add(hash_bytes(format!("{}\0{}\0{}", below.join("/"), meta.len(), modified.as_nanos()).as_bytes()));
        files.push(path);
    }
    (files, left_out, key)
}
fn read_paths(files: &[PathBuf], left_out: usize) -> Registry {
    let mut reg = Registry { skipped: left_out, ..Default::default() };
    // Parsed in parallel, inserted in walk order: a later file with the same content replaces an
    // earlier one exactly as a sequential read would. Plain threads, not rayon: renders on rayon
    // workers wait for this parse in `Scan::registry`, so a parse that needed a rayon worker could
    // be left with none, or be waited on by the worker running it.
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    let chunk = files.len().div_ceil(threads).max(1);
    let parsed: Vec<_> = std::thread::scope(|s| {
        let readers: Vec<_> = files
            .chunks(chunk)
            .map(|part| {
                let parse = move || part.iter().map(|path| read_profile(path)).collect::<Vec<_>>();
                (parse, std::thread::Builder::new().name("lc-camera-profiles".into()).spawn_scoped(s, parse).ok())
            })
            .collect();
        readers
            .into_iter()
            .flat_map(|(parse, reader)| match reader {
                Some(reader) => reader.join().unwrap_or_else(|e| std::panic::resume_unwind(e)),
                None => parse(),
            })
            .collect()
    });
    for profile in parsed {
        match profile {
            Parsed::Camera(info, p) => {
                reg.profiles.insert(info.id.clone(), (info, p));
            }
            Parsed::Lens(info, p) => {
                reg.lenses.insert(info.id.clone(), (info, p));
            }
            Parsed::Malformed => reg.skipped += 1,
            Parsed::Unused => {}
        }
    }
    reg
}
enum Parsed {
    Camera(ProfileInfo, Arc<Dcp>),
    Lens(ProfileInfo, Arc<lightcraft_raw::lcp::LcpProfile>),
    Malformed,
    /// Unreadable, or a camera profile naming no camera.
    Unused,
}
fn read_profile(path: &Path) -> Parsed {
    let lens = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("lcp"));
    let Ok(bytes) = std::fs::read(path) else {
        return Parsed::Unused;
    };
    if lens {
        let Ok(p) = lightcraft_raw::lcp::LcpProfile::parse(&bytes) else {
            return Parsed::Malformed;
        };
        let id = format!("lcp:{:016x}", hash_bytes(&bytes));
        let name = if p.name.is_empty() { p.lens_name.clone() } else { p.name.clone() };
        return Parsed::Lens(
            ProfileInfo { id, name, group: "Lens Profiles".into(), model: p.lens_name.clone(), path: path.to_path_buf() },
            Arc::new(p),
        );
    }
    let Ok(p) = Dcp::parse(&bytes) else {
        return Parsed::Malformed;
    };
    if p.model.is_empty() {
        return Parsed::Unused;
    }
    let name = if p.name.is_empty() { path.file_stem().unwrap_or_default().to_string_lossy().into_owned() } else { p.name.clone() };
    let group = if name.starts_with("Adobe ") {
        "Adobe"
    } else if name.starts_with("Camera ") {
        "Camera Matching"
    } else {
        "Custom Camera Profiles"
    };
    // Content identity survives moving folders and sharing settings across machines.
    let id = format!("dcp:{:016x}", hash_bytes(&bytes));
    Parsed::Camera(ProfileInfo { id, name, group: group.into(), model: p.model.clone(), path: path.to_path_buf() }, Arc::new(p))
}
pub fn apply(raw: &mut RawImage) {
    apply_selected(raw, 0);
}
pub fn apply_selected(raw: &mut RawImage, key: u64) {
    if key == 1 {
        raw.color.profile = Default::default();
        return;
    }
    apply_from(raw, key, scan().registry());
}
fn apply_from(raw: &mut RawImage, key: u64, reg: &Registry) {
    let (make, model) = (raw.metadata.make.as_deref().unwrap_or_default(), raw.metadata.model.as_deref().unwrap_or_default());
    let picked = if key == 0 {
        // Automatic preserves the existing choice; an embedded DNG profile takes precedence.
        if !raw.color.profile.is_empty() {
            return;
        }
        reg.profiles.values().filter(|(i, _)| matches(&i.model, make, model)).min_by_key(|(i, _)| (&i.group, &i.name, &i.id)).map(|(_, p)| p.clone())
    } else {
        reg.profiles.iter().find(|(id, (i, _))| selection_key(id) == key && matches(&i.model, make, model)).map(|(_, (_, p))| p.clone())
    };
    // A picked profile that is gone renders with the bundled colour model, but the Camera look
    // must not take the bundled tone curve for the user's pick.
    let lost = key != 0 && key != selection_key("bundled") && picked.is_none();
    let profile = picked.or_else(|| Dcp::bundled(make, model).map(Arc::new));
    if let Some(d) = profile {
        raw.color.color_matrix = d.color.color_matrix;
        raw.color.illuminant = d.color.illuminant;
        raw.color.forward_matrix = d.color.forward_matrix;
        raw.color.illuminant_3 = d.color.illuminant_3;
        raw.color.illuminant_white_xy = d.color.illuminant_white_xy;
        raw.color.color_matrix_3 = d.color.color_matrix_3;
        raw.color.forward_matrix_3 = d.color.forward_matrix_3;
        // CameraCalibration belongs to the input file, not a profile.
        // The exposure offset belongs to the active profile: the new one replaces the embedded one's.
        raw.color.baseline_exposure += d.color.baseline_exposure_offset - raw.color.baseline_exposure_offset;
        raw.color.baseline_exposure_offset = d.color.baseline_exposure_offset;
        raw.color.profile_calibration_signature = d.color.profile_calibration_signature.clone();
        raw.color.profile = d.color.profile.clone();
        if lost {
            raw.color.profile.tone_curve = None;
        }
    }
}

/// Counts for the import UI, including malformed/unsupported profiles.
pub fn counts() -> (usize, usize, usize) {
    let scan = scan();
    let r = scan.registry();
    (r.profiles.len(), r.lenses.len(), r.skipped)
}
fn lens_matches(profile: &lightcraft_raw::lcp::LcpProfile, camera: &str, lens: &str, raw: bool) -> bool {
    profile.is_raw == raw
        && !lens.is_empty()
        && normalized(&profile.lens_name) == normalized(lens)
        && (profile.camera_model.is_empty()
            || matches(&profile.camera_model, &profile.camera_make, camera)
            || normalized(&format!("{}{}", profile.camera_make, profile.camera_model)) == normalized(camera))
}
pub fn available_lenses(camera: &str, lens: &str, raw: bool) -> Vec<ProfileInfo> {
    scan().registry().lenses.values().filter(|(_, p)| lens_matches(p, camera, lens, raw)).map(|(i, _)| i.clone()).collect()
}
/// Resolve imported lens models using the shot's metadata. No LCP file is modified or copied.
pub fn lens_for_photo(p: &lightcraft_catalog::Photo, s: &lightcraft_develop::DevelopSettings) -> Option<lightcraft_pipeline::lcp::LcpCorrection> {
    if !s.optics.lens_profile || s.lens_profile == "none" || !s.section_enabled("optics") {
        return None;
    }
    let scan = scan();
    let r = scan.registry();
    let entry = if s.lens_profile.is_empty() {
        r.lenses.values().find(|(_, l)| lens_matches(l, &p.meta.camera, &p.meta.lens, p.develops_raw()))
    } else {
        r.lenses.get(&s.lens_profile).filter(|(_, l)| lens_matches(l, &p.meta.camera, &p.meta.lens, p.develops_raw()))
    }?;
    let c = entry.1.correction(f64::from(p.meta.focal_mm?), None, p.meta.aperture.map(f64::from))?;
    let model = |m: lightcraft_raw::lcp::LcpModel| lightcraft_pipeline::lcp::LcpModel {
        focal: m.focal,
        center: m.center,
        radial: m.radial,
        tangential: m.tangential,
        scale: m.scale,
    };
    Some(lightcraft_pipeline::lcp::LcpCorrection {
        distortion: c.distortion.map(model),
        chromatic: c.chromatic.map(|m| m.map(model)),
        vignette: c.vignette.map(model),
        exif_orientation: Default::default(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn read_roots(roots: &[PathBuf]) -> Registry {
        let (files, left_out, _) = budgeted(roots);
        read_paths(&files, left_out)
    }
    #[test]
    fn colorprofiles_explicit_folder_survives_a_full_system_profile_scan() {
        let dir = std::env::temp_dir().join(format!("lc-profile-priority-{}", std::process::id()));
        let standard = dir.join("a-system");
        let chosen = dir.join("z-chosen");
        std::fs::create_dir_all(&standard).unwrap();
        std::fs::create_dir_all(&chosen).unwrap();
        for i in 0..4096 {
            std::fs::write(standard.join(format!("{i:04}.dcp")), b"invalid").unwrap();
        }
        std::fs::write(chosen.join("custom.dcp"), include_bytes!("../../lc-raw/data/dcp/NIKON_D7500.dcp")).unwrap();
        let registry = read_roots(&[standard, chosen.clone()]);
        assert_eq!(registry.profiles.len(), 1, "the chosen folder must not be displaced by the bounded system scan");
        assert!(registry.profiles.values().all(|(info, _)| info.path.starts_with(&chosen)));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Adobe's macOS install holds ~450 MB of lens profiles and ~870 MB of camera profiles, with
    /// LensProfiles sorting after CameraProfiles and Camera/<model> alternates after Adobe Standard.
    #[test]
    fn colorprofiles_adobe_standard_survives_lens_profiles_and_camera_alternates() {
        let dir = std::env::temp_dir().join(format!("lc-profile-budgets-{}", std::process::id()));
        let standard = dir.join("CameraProfiles/Adobe Standard");
        let alternates = dir.join("CameraProfiles/Camera/Nikon D7500");
        let lenses = dir.join("LensProfiles");
        for folder in [&standard, &alternates, &lenses] {
            std::fs::create_dir_all(folder).unwrap();
        }
        // Nine files at the 32 MB per-file limit overrun a 256 MB budget.
        for i in 0..9 {
            std::fs::File::create(alternates.join(format!("{i}.dcp"))).unwrap().set_len(32 * 1024 * 1024).unwrap();
            std::fs::File::create(lenses.join(format!("{i}.lcp"))).unwrap().set_len(32 * 1024 * 1024).unwrap();
        }
        std::fs::write(standard.join("Nikon D7500 Adobe Standard.dcp"), include_bytes!("../../lc-raw/data/dcp/NIKON_D7500.dcp")).unwrap();
        let registry = read_roots(std::slice::from_ref(&dir));
        assert_eq!(registry.profiles.len(), 1, "Adobe Standard must load before the read budgets run out");
        assert!(registry.profiles.values().all(|(info, _)| info.path.starts_with(&standard)));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn colorprofiles_recursive_read_only_registry_preserves_alternates() {
        let dir = std::env::temp_dir().join(format!("lc-colorprofiles-{}", std::process::id()));
        let nested = dir.join("CameraProfiles/Camera/Nikon");
        std::fs::create_dir_all(&nested).unwrap();
        let bytes = include_bytes!("../../lc-raw/data/dcp/NIKON_D7500.dcp");
        let file = nested.join("camera.DCP");
        std::fs::write(&file, bytes).unwrap();
        let mut alternate = bytes.to_vec();
        let old_name = Dcp::parse(bytes).unwrap().name;
        let at = alternate.windows(old_name.len()).rposition(|v| v == old_name.as_bytes()).unwrap();
        alternate[at] = if alternate[at] == b'A' { b'B' } else { b'A' };
        assert_eq!(Dcp::parse(&alternate).unwrap().model, Dcp::parse(bytes).unwrap().model);
        assert_ne!(Dcp::parse(&alternate).unwrap().name, old_name);
        std::fs::write(nested.join("alternate.dcp"), &alternate).unwrap();
        std::fs::write(dir.join("broken.dcp"), b"IIRC").unwrap();
        let oversized = dir.join("oversized.dcp");
        std::fs::File::create(&oversized).unwrap().set_len(32 * 1024 * 1024 + 1).unwrap();
        let first = read_roots(std::slice::from_ref(&dir));
        assert_eq!(first.profiles.len(), 2);
        let names: std::collections::BTreeSet<_> = first.profiles.values().map(|(i, _)| &i.name).collect();
        assert_eq!(names.len(), 2);
        assert_eq!(first.profiles.values().next().unwrap().1.model, "NIKON D7500");
        let key = Scan::new(vec![dir.clone()]).key;
        assert_ne!(key, 0);
        assert_eq!(Scan::new(vec![dir.clone()]).key, key);
        assert_eq!(std::fs::read(&file).unwrap(), bytes);
        assert!(matches("NIKON D7500", "Nikon", "D7500"));
        assert!(!matches("NIKON D7500", "Nikon", "D500"));
        assert_eq!(selection_key(""), 0);
        assert_eq!(selection_key("matrix"), 1);
        assert_ne!(selection_key("a"), selection_key("b"));
        std::fs::remove_dir_all(dir).unwrap();
    }
    /// The key changes only with the files the budgets let through, and not with where the folder
    /// is mounted, so a library on a shared drive keeps its cache across machines.
    #[test]
    fn colorprofiles_cache_key_follows_the_read_files_not_the_mount_point() {
        let dir = std::env::temp_dir().join(format!("lc-profile-key-{}", std::process::id()));
        let (mac, linux, unread) = (dir.join("Volumes/share/CameraRaw"), dir.join("mnt/share/CameraRaw"), dir.join("unread"));
        let modified = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        for root in [&mac, &linux] {
            let file = root.join("CameraProfiles/Nikon D7500 Adobe Standard.dcp");
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(&file, include_bytes!("../../lc-raw/data/dcp/NIKON_D7500.dcp")).unwrap();
            std::fs::File::options().write(true).open(&file).unwrap().set_modified(modified).unwrap();
        }
        std::fs::create_dir_all(&unread).unwrap();
        std::fs::File::create(unread.join("oversized.dcp")).unwrap().set_len(32 * 1024 * 1024 + 1).unwrap();
        let key = Scan::new(vec![mac]).key;
        assert_ne!(key, 0);
        assert_eq!(Scan::new(vec![linux.clone()]).key, key);
        assert_eq!(Scan::new(vec![linux, unread.clone()]).key, key);
        assert_eq!(Scan::new(vec![unread]).key, 0, "no profile is read, so no cached render depends on one");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Lookups racing the background read get what a synchronous read of the same folders gives:
    /// same-model alternates, a file duplicated between the chosen folder and a system root, and
    /// lens profiles for one lens.
    #[test]
    fn colorprofiles_background_read_matches_a_synchronous_read() {
        let dir = std::env::temp_dir().join(format!("lc-profile-background-{}", std::process::id()));
        let (system, chosen) = (dir.join("system"), dir.join("chosen"));
        let alternates = system.join("CameraProfiles/Camera/Nikon D7500");
        for folder in [&system.join("CameraProfiles/Adobe Standard"), &alternates, &system.join("LensProfiles"), &chosen] {
            std::fs::create_dir_all(folder).unwrap();
        }
        let bytes = include_bytes!("../../lc-raw/data/dcp/NIKON_D7500.dcp");
        let renamed = |first: u8| {
            let name = Dcp::parse(bytes).unwrap().name;
            let mut out = bytes.to_vec();
            let at = out.windows(name.len()).rposition(|v| v == name.as_bytes()).unwrap();
            out[at] = first;
            out
        };
        let lens = |name: &str| {
            format!(
                "<rdf:RDF><rdf:Description stCamera:ProfileName='{name}' stCamera:Make='Nikon' stCamera:Model='D7500' stCamera:Lens='Test Lens'><stCamera:CameraProfiles><rdf:Seq><rdf:li><rdf:Description stCamera:FocalLength='35' stCamera:ApertureValue='4'><stCamera:PerspectiveModel stCamera:FocalLengthX='1' stCamera:FocalLengthY='0.8' stCamera:RadialDistortParam1='-0.1' /></rdf:Description></rdf:li></rdf:Seq></stCamera:CameraProfiles></rdf:Description></rdf:RDF>"
            )
        };
        std::fs::write(system.join("CameraProfiles/Adobe Standard/Nikon D7500 Adobe Standard.dcp"), bytes).unwrap();
        std::fs::write(alternates.join("portrait.dcp"), renamed(b'B')).unwrap();
        std::fs::write(system.join("LensProfiles/test.lcp"), lens("Adobe")).unwrap();
        std::fs::write(system.join("broken.dcp"), b"IIRC").unwrap();
        std::fs::write(chosen.join("custom.dcp"), renamed(b'C')).unwrap();
        std::fs::write(chosen.join("copy of standard.dcp"), bytes).unwrap();
        std::fs::write(chosen.join("custom.lcp"), lens("Custom")).unwrap();
        let roots = vec![system.clone(), chosen];
        let eager = read_roots(&roots);
        assert_eq!((eager.profiles.len(), eager.lenses.len(), eager.skipped), (3, 2, 1));
        let summary = |reg: &Registry| format!("{:?}", (&reg.profiles, &reg.lenses, reg.skipped));
        let scan = Scan::start(roots);
        std::thread::scope(|s| {
            let readers: Vec<_> = (0..4).map(|_| s.spawn(|| summary(scan.registry()))).collect();
            for reader in readers {
                assert_eq!(reader.join().unwrap(), summary(&eager));
            }
        });
        let mut raw = lightcraft_raw::decode(&crate::tests_xmp::synthetic_dng_with(None, Default::default())).unwrap();
        raw.metadata.make = Some("Nikon".into());
        raw.metadata.model = Some("D7500".into());
        for id in eager.profiles.keys().map(String::as_str).chain([""]) {
            let (mut a, mut b) = (raw.clone(), raw.clone());
            apply_from(&mut a, selection_key(id), &eager);
            apply_from(&mut b, selection_key(id), scan.registry());
            assert_eq!(a.color, b.color, "{id:?}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Serializes the tests that replace the process-wide scan.
    static SCAN_TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
    #[test]
    fn colorprofiles_configure_reads_unchanged_folders_once() {
        let _turn = SCAN_TURN.lock().unwrap_or_else(PoisonError::into_inner);
        configure("");
        let first = scan();
        configure("");
        assert!(Arc::ptr_eq(&first, &scan()), "opening another library must not read the same folders again");
        reload("");
        assert!(!Arc::ptr_eq(&first, &scan()), "Reload Profiles reads them again");
    }

    #[test]
    fn colorprofiles_a_replaced_scan_is_not_read_in_the_background() {
        let _turn = SCAN_TURN.lock().unwrap_or_else(PoisonError::into_inner);
        let old = Arc::new(Scan::new(Vec::new()));
        *SCAN.write().unwrap_or_else(PoisonError::into_inner) = Some(old.clone());
        reload("");
        read_ahead(&old);
        assert!(old.registry.get().is_none(), "repeated reloads must not each parse every profile");
    }

    /// cache_key() or a lookup before configure() must not leave the parse to the first lookup.
    #[test]
    fn colorprofiles_a_scan_made_before_configure_is_read_in_the_background() {
        let _turn = SCAN_TURN.lock().unwrap_or_else(PoisonError::into_inner);
        *SCAN.write().unwrap_or_else(PoisonError::into_inner) = None;
        cache_key();
        configure("");
        let scan = scan();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while scan.registry.get().is_none() {
            assert!(std::time::Instant::now() < deadline, "nothing read the profiles in the background");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    #[test]
    fn colorprofiles_selection_reaches_color_model_and_cache_keys() {
        let d = Dcp::parse(include_bytes!("../../lc-raw/data/dcp/NIKON_D7500.dcp")).unwrap();
        let mut reg = Registry::default();
        for (id, name, scale) in [("dcp:a", "Adobe Standard", 1.0), ("dcp:b", "Camera Portrait", 1.2)] {
            let mut profile = d.clone();
            profile.name = name.into();
            profile.color.forward_matrix = profile.color.forward_matrix.map(|m| m.map(|m| li_color::Mat3(m.0.map(|r| r.map(|v| v * scale)))));
            reg.profiles.insert(
                id.into(),
                (
                    ProfileInfo { id: id.into(), name: name.into(), model: d.model.clone(), group: "Test".into(), path: PathBuf::new() },
                    Arc::new(profile),
                ),
            );
        }
        let mut raw = lightcraft_raw::decode(&crate::tests_xmp::synthetic_dng_with(None, Default::default())).unwrap();
        raw.metadata.make = Some("Nikon".into());
        raw.metadata.model = Some("D7500".into());
        let mut a = raw.clone();
        let mut b = raw.clone();
        apply_from(&mut a, selection_key("dcp:a"), &reg);
        apply_from(&mut b, selection_key("dcp:b"), &reg);
        assert_ne!(a.color.forward_matrix, b.color.forward_matrix);
        let mut settings = lightcraft_develop::DevelopSettings { camera_profile: "dcp:a".into(), ..Default::default() };
        let ka = crate::files::RawOptions::of(&settings).key();
        settings.camera_profile = "dcp:b".into();
        assert_ne!(ka, crate::files::RawOptions::of(&settings).key());
        settings.set_section_enabled("raw", false);
        assert_eq!(crate::files::RawOptions::of(&settings).camera_profile, selection_key("dcp:b"));
        apply_selected(&mut b, 1);
        assert!(b.color.profile.is_empty());
        raw.metadata.model = Some("Other Camera".into());
        let old = raw.color.clone();
        apply_from(&mut raw, selection_key("dcp:a"), &reg);
        assert_eq!(old, raw.color);
    }

    #[test]
    fn a_picked_profiles_tone_curve_renders_grey_at_its_samples() {
        // a bundled profile with a 1025-sample ProfileToneCurve, picked as a user profile
        let d = Dcp::parse(include_bytes!("../../lc-raw/data/dcp/Canon_EOS_RP.dcp")).unwrap();
        let samples = d.color.profile.tone_curve.clone().expect("the profile's tone curve").points;
        assert_eq!(samples.len(), 1025);
        let mut reg = Registry::default();
        let info = ProfileInfo { id: "dcp:rp".into(), name: "Standard".into(), model: d.model.clone(), group: "Test".into(), path: PathBuf::new() };
        reg.profiles.insert("dcp:rp".into(), (info, Arc::new(d)));
        let mut raw = lightcraft_raw::decode(&crate::tests_xmp::synthetic_dng_with(None, Default::default())).unwrap();
        raw.metadata.make = Some("Canon".into());
        raw.metadata.model = Some("EOS RP".into());
        apply_from(&mut raw, selection_key("dcp:rp"), &reg);
        let source = lightcraft_pipeline::SourceInfo { raw: true, camera_profile: Some(Arc::new(raw.color.profile.clone())), ..Default::default() };
        let settings = lightcraft_develop::DevelopSettings { camera_profile: "dcp:rp".into(), ..Default::default() };
        let tone = lightcraft_pipeline::tone2::tone_map(&settings, &source, 0.0, 0.0, 0.0);
        let method = tone.method();
        for [x, y] in samples.iter().skip(64).step_by(64).copied() {
            let grey = lightcraft_pipeline::tone2::tone_px(&tone, &method, [x; 3]);
            assert!(grey.iter().all(|v| (v - y).abs() <= 1.0 / 255.0), "{x}: {grey:?} for the profile's {y}");
        }
    }

    /// DNG: total exposure = BaselineExposure + the selected profile's BaselineExposureOffset. A
    /// DNG's embedded-profile offset must not survive a switch to another profile.
    #[test]
    fn colorprofiles_selection_replaces_the_embedded_exposure_offset() {
        let d = Dcp::parse(include_bytes!("../../lc-raw/data/dcp/NIKON_D7500.dcp")).unwrap();
        let mut reg = Registry::default();
        for (id, offset) in [("dcp:minus", -0.2), ("dcp:none", 0.0)] {
            let mut profile = d.clone();
            profile.color.baseline_exposure = offset;
            profile.color.baseline_exposure_offset = offset;
            let info = ProfileInfo { id: id.into(), name: id.into(), model: d.model.clone(), group: "Test".into(), path: PathBuf::new() };
            reg.profiles.insert(id.into(), (info, Arc::new(profile)));
        }
        let mut raw = lightcraft_raw::decode(&crate::tests_xmp::synthetic_dng_with(None, Default::default())).unwrap();
        raw.metadata.make = Some("Nikon".into());
        raw.metadata.model = Some("D7500".into());
        // BaselineExposure 0.5 with an embedded profile offset of 0.3
        raw.color.baseline_exposure = 0.8;
        raw.color.baseline_exposure_offset = 0.3;
        let exposure = |key: &str| {
            let mut r = raw.clone();
            apply_from(&mut r, selection_key(key), &reg);
            let t = lightcraft_raw::color::camera_transform(&r, lightcraft_raw::color::as_shot_white_xy(&r));
            t.baseline_exposure
        };
        assert!((exposure("dcp:minus") - 0.3).abs() < 1e-9, "{}", exposure("dcp:minus"));
        assert!((exposure("dcp:none") - 0.5).abs() < 1e-9, "{}", exposure("dcp:none"));
        let mut matrix = raw.clone();
        apply_selected(&mut matrix, 1);
        assert!((matrix.color.baseline_exposure - 0.8).abs() < 1e-9, "the matrix choice keeps the embedded profile's offset");
    }

    #[test]
    fn a_missing_pick_renders_the_bundled_colour_without_its_tone_curve() {
        let bundled = Dcp::bundled("Nikon", "D7500").expect("a bundled D7500 profile");
        assert!(bundled.color.profile.tone_curve.is_some());
        let mut raw = lightcraft_raw::decode(&crate::tests_xmp::synthetic_dng_with(None, Default::default())).unwrap();
        raw.metadata.make = Some("Nikon".into());
        raw.metadata.model = Some("D7500".into());
        let decode = |id: &str| {
            let mut r = raw.clone();
            apply_from(&mut r, selection_key(id), &Registry::default());
            r.color
        };
        let (auto, chosen, lost) = (decode(""), decode("bundled"), decode("dcp:removed"));
        assert_eq!(auto.profile, bundled.color.profile);
        assert_eq!(chosen.profile, bundled.color.profile);
        assert_eq!(lost.forward_matrix, bundled.color.forward_matrix);
        assert!(lost.profile.tone_curve.is_none());
    }

    /// Renders on rayon workers (files::load_vec_with -> rayon::scope -> prepare_sensor -> apply_selected)
    /// that look up the profiles while the background reader parses them must not leave that parse
    /// without a worker.
    #[test]
    fn colorprofiles_lookups_on_every_rayon_worker_do_not_stall_the_background_parse() {
        let dir = std::env::temp_dir().join(format!("lc-profile-starve-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // Two files: rayon runs a one-item par_iter inline, without handing any of it to the pool.
        for name in ["Nikon D7500 Adobe Standard.dcp", "Nikon D7500 Camera Standard.dcp"] {
            std::fs::write(dir.join(name), include_bytes!("../../lc-raw/data/dcp/NIKON_D7500.dcp")).unwrap();
        }
        let scan = Arc::new(Scan::new(vec![dir.clone()]));
        let workers = rayon::current_num_threads();
        let gate = Arc::new(std::sync::Barrier::new(workers + 1));
        let (done, finished) = std::sync::mpsc::channel();
        // Every global worker is busy with a decode...
        for _ in 0..workers {
            let (scan, gate, done) = (scan.clone(), gate.clone(), done.clone());
            rayon::spawn(move || {
                gate.wait();
                scan.registry();
                done.send(()).unwrap();
            });
        }
        // ...when the lc-camera-profiles reader starts its parse, which is queued behind them.
        let reader = scan.clone();
        std::thread::spawn(move || {
            reader.registry();
        });
        std::thread::sleep(std::time::Duration::from_millis(300));
        gate.wait();
        for _ in 0..workers {
            finished
                .recv_timeout(std::time::Duration::from_secs(20))
                .expect("every rayon worker waits on the registry while its parse waits for a rayon worker");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
