//! Folder membership uses the catalog's existing smart-album rules after keywords are applied.
//! Prepared exports share the normal rendering pipeline. Names are portable, and deterministic duplicates get a suffix.

use super::SortPreset;
use lightcraft_catalog::{Catalog, PhotoId, Rule, RuleSet};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct FolderDef {
    pub name: String,
    pub rules: RuleSet,
    pub enabled: bool,
    pub unsorted: bool,
    pub custom: bool,
    /// Category names used by the simple picker. Advanced rules remain authoritative.
    pub tags: Vec<String>,
    pub person_ids: Vec<u64>,
    pub combine_all: bool,
    pub people_enabled: bool,
    pub everyone: bool,
    /// false: tag/rules AND people; true: tag/rules OR people.
    pub people_or: bool,
    /// When false, this is a pure people folder.
    pub use_rules: bool,
    /// Session start timestamp, or `no-time`. Names remain editable.
    pub session: Option<String>,
    pub session_only: bool,
}
impl Default for FolderDef {
    fn default() -> Self {
        Self {
            name: "Untitled".into(),
            rules: RuleSet::default(),
            enabled: true,
            unsorted: false,
            custom: false,
            tags: Vec::new(),
            person_ids: Vec::new(),
            combine_all: false,
            people_enabled: false,
            everyone: false,
            people_or: false,
            use_rules: true,
            session: None,
            session_only: false,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Folder {
    pub name: String,
    pub ids: Vec<PhotoId>,
}

pub fn keyword_folders(preset: &SortPreset) -> Vec<FolderDef> {
    preset
        .categories
        .iter()
        .map(|c| FolderDef {
            name: c.name.clone(),
            rules: RuleSet {
                rules: vec![Rule::Field {
                    field: "keywords".into(),
                    op: "is".into(),
                    value: format!("{}|{}", lightcraft_catalog::keywords::clean(&preset.keyword_parent), c.name.trim()).into(),
                }],
                ..Default::default()
            },
            tags: vec![c.name.clone()],
            ..Default::default()
        })
        .collect()
}

pub fn sanitize(name: &str) -> Result<String, String> {
    if name.as_bytes().get(1) == Some(&b':') || name.starts_with('/') || name.starts_with('\\') || name.split(['/', '\\']).any(|s| s == "..") {
        return Err("folder must be relative and cannot contain '..'".into());
    }
    Ok(name
        .split('/')
        .map(|part| {
            let cleaned: String = part.chars().map(|c| if c.is_control() || "\\:*?\"<>|".contains(c) { '_' } else { c }).collect();
            let trimmed = cleaned.trim_matches(|c: char| c == '.' || c.is_whitespace());
            if trimmed.is_empty() { "Untitled".into() } else { trimmed.into() }
        })
        .collect::<Vec<String>>()
        .join("/"))
}

/// The simple picker compiles to the same exact-keyword rules used by smart albums.
pub fn tag_rules(parent: &str, tags: &[String], all: bool) -> RuleSet {
    RuleSet {
        mode: if all && !tags.is_empty() { lightcraft_catalog::Match::All } else { lightcraft_catalog::Match::Any },
        rules: tags
            .iter()
            .map(|tag| Rule::Field {
                field: "keywords".into(),
                op: "is".into(),
                value: format!("{}|{}", lightcraft_catalog::keywords::clean(parent), tag.trim()).into(),
            })
            .collect(),
    }
}

pub fn default_folders(preset: &SortPreset) -> Vec<FolderDef> {
    let mut folders = keyword_folders(preset);
    folders.push(FolderDef { name: "Unsorted".into(), enabled: false, unsorted: true, ..Default::default() });
    folders
}

pub fn plan(cat: &Catalog, ids: &[PhotoId], folders: &[FolderDef]) -> Result<Vec<Folder>, String> {
    plan_with_options(cat, ids, folders, false, None)
}

pub fn plan_with_options(
    cat: &Catalog,
    ids: &[PhotoId],
    folders: &[FolderDef],
    first_match: bool,
    unsorted: Option<&str>,
) -> Result<Vec<Folder>, String> {
    plan_with_sessions(cat, ids, folders, first_match, unsorted, None, false)
}

fn plan_with_sessions(
    cat: &Catalog,
    ids: &[PhotoId],
    folders: &[FolderDef],
    first_match: bool,
    unsorted: Option<&str>,
    sessions: Option<&super::sessions::Sessions>,
    numbered: bool,
) -> Result<Vec<Folder>, String> {
    let sessions = sessions.map(super::sessions::Sessions::index);
    let mut used = std::collections::BTreeSet::new();
    let mut matched = std::collections::BTreeSet::new();
    let mut out = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    let unique_ids: Vec<_> = ids
        .iter()
        .copied()
        .filter(|id| seen.insert(*id))
        .filter(|id| cat.photo(*id).is_some_and(|p| p.kind != lightcraft_catalog::MediaKind::Video))
        .collect();
    let mut unique_name = |name: &str| -> Result<String, String> {
        let base = sanitize(name)?;
        let mut name = base.clone();
        let mut n = 2;
        while !used.insert(name.to_lowercase()) {
            name = if numbered { format!("{base} ({n})") } else { format!("{base} {n}") };
            n += 1;
        }
        Ok(name)
    };
    for folder in folders.iter().filter(|f| f.enabled && !f.unsorted) {
        let name = unique_name(&folder.name)?;
        let selected = unique_ids
            .iter()
            .filter(|id| {
                (!first_match || !matched.contains(*id))
                    && cat.photo(**id).is_some_and(|p| folder.matches(p, cat))
                    && folder.session.as_ref().is_none_or(|key| sessions.as_ref().is_none_or(|s| s.key_of(**id) == key))
            })
            .copied()
            .collect::<Vec<_>>();
        matched.extend(selected.iter().copied());
        out.push(Folder { name, ids: selected });
    }
    let unsorted_def = folders.iter().find(|f| f.enabled && f.unsorted);
    let unsorted_name = unsorted_def.map(|f| f.name.as_str()).or(unsorted);
    if let Some(name) = unsorted_name {
        out.push(Folder {
            name: unique_name(name)?,
            ids: unique_ids
                .iter()
                .filter(|id| {
                    !matched.contains(*id)
                        && unsorted_def.and_then(|f| f.session.as_ref()).is_none_or(|key| sessions.as_ref().is_none_or(|s| s.key_of(**id) == key))
                })
                .copied()
                .collect(),
        });
    }
    Ok(out)
}

/// Resolve existing ancestors too, so a symlink or a not-yet-created child cannot bypass guards.
fn resolved(path: &std::path::Path) -> Result<std::path::PathBuf, String> {
    use std::path::{Component, PathBuf};
    let mut absolute = if path.is_absolute() { PathBuf::new() } else { std::env::current_dir().map_err(|e| e.to_string())? };
    for part in path.components() {
        match part {
            Component::ParentDir => {
                absolute.pop();
            }
            Component::CurDir => {}
            _ => absolute.push(part),
        }
        if absolute.exists() {
            absolute = absolute.canonicalize().map_err(|e| e.to_string())?;
        }
    }
    Ok(absolute)
}

struct DestinationGuard {
    guard: std::sync::Arc<crate::originals::OriginalGuard>,
    library: Option<std::path::PathBuf>,
    originals: std::collections::BTreeSet<std::path::PathBuf>,
}
impl DestinationGuard {
    fn new(session: &crate::Session) -> Result<Self, String> {
        let library = session.library.as_ref().filter(|l| l.on_disk).map(|l| resolved(&l.dir)).transpose()?;
        let parents: std::collections::BTreeSet<_> = session
            .catalog
            .photos()
            .filter_map(|p| if let lightcraft_catalog::Source::File { path } = &p.source { std::path::Path::new(path).parent() } else { None })
            .collect();
        let originals = parents.into_iter().map(resolved).collect::<Result<_, _>>()?;
        Ok(Self { guard: std::sync::Arc::new(session.original_guard()), library, originals })
    }
    fn check(&self, dir: &str) -> Result<(), String> {
        if dir.trim().is_empty() {
            return Err("choose an export destination".into());
        }
        let target = resolved(std::path::Path::new(dir))?;
        if self.library.as_ref().is_some_and(|l| target.starts_with(l)) {
            return Err("Smart Sort destination must be outside the library".into());
        }
        if self.originals.contains(&target) {
            return Err("Smart Sort destination cannot be an originals folder".into());
        }
        self.guard.check(std::path::Path::new(dir))
    }
}
pub fn check_destination(session: &crate::Session, dir: &str) -> Result<(), String> {
    DestinationGuard::new(session)?.check(dir)
}

pub fn prepare(
    session: &mut crate::Session,
    folders: &[Folder],
    options: &crate::export::ExportOptions,
    dir: &str,
) -> Result<Vec<crate::export::PreparedExport>, String> {
    let destinations = DestinationGuard::new(session)?;
    prepare_with_guard(session, folders, options, dir, &destinations)
}
fn prepare_with_guard(
    session: &mut crate::Session,
    folders: &[Folder],
    options: &crate::export::ExportOptions,
    dir: &str,
    destinations: &DestinationGuard,
) -> Result<Vec<crate::export::PreparedExport>, String> {
    destinations.check(dir)?;
    let guard = destinations.guard.clone();
    let mut out = Vec::new();
    for folder in folders {
        let name = sanitize(&folder.name)?;
        // Reject symlinked child folders pointing back into the library/originals as well.
        destinations.check(&std::path::Path::new(dir).join(&name).to_string_lossy())?;
        for (i, id) in folder.ids.iter().enumerate() {
            let mut item = crate::export::prepare_guarded(session, *id, options, i + 1, guard.clone())?;
            item.subfolder = Some(name.clone());
            out.push(item);
        }
    }
    Ok(out)
}

impl FolderDef {
    pub fn matches(&self, photo: &lightcraft_catalog::Photo, cat: &Catalog) -> bool {
        if self.session_only {
            return true;
        }
        let tags = self.rules.matches(photo, cat);
        if !self.people_enabled {
            return self.use_rules && tags;
        }
        let people = !self.person_ids.is_empty()
            && if self.everyone {
                self.person_ids.iter().all(|id| photo.meta.person_ids.contains(id))
            } else {
                self.person_ids.iter().any(|id| photo.meta.person_ids.contains(id))
            };
        if !self.use_rules || self.rules.rules.is_empty() {
            people
        } else if self.people_or {
            tags || people
        } else {
            tags && people
        }
    }
}

/// Session folders are independent rows; explicit rows retain their order and people rules.
pub fn folder_defs(preset: &SortPreset, sessions: &super::sessions::Sessions) -> Vec<FolderDef> {
    let mut defs = preset.folders.clone();
    if preset.sessions.enabled && preset.sessions.export_folders {
        defs.extend(sessions.sessions.iter().map(|s| FolderDef {
            name: s.name.clone(),
            session: Some(s.start.clone()),
            session_only: true,
            ..Default::default()
        }));
        if !sessions.no_time.is_empty() {
            defs.push(FolderDef { name: "No time".into(), session: Some(super::sessions::NO_TIME.into()), session_only: true, ..Default::default() });
        }
    }
    defs
}

pub fn plan_preset(cat: &Catalog, ids: &[PhotoId], preset: &SortPreset) -> Result<Vec<Folder>, String> {
    let sessions = super::sessions::split_sessions(cat, ids, &preset.sessions);
    plan_with_sessions(cat, ids, &folder_defs(preset, &sessions), preset.first_match, None, preset.sessions.enabled.then_some(&sessions), true)
}

/// Expand per-photo tokens, reserving each resolved path once per logical folder. Distinct
/// folders resolving to the same path get a numbered suffix; photos within one folder share it.
pub fn resolve_tokens(cat: &Catalog, folders: &[Folder], preset: &SortPreset, sessions: &super::sessions::Sessions) -> Result<Vec<Folder>, String> {
    Ok(resolve_groups(cat, folders, preset, sessions)?.into_iter().map(|(folder, _)| folder).collect())
}
fn resolve_groups(
    cat: &Catalog,
    folders: &[Folder],
    preset: &SortPreset,
    sessions: &super::sessions::Sessions,
) -> Result<Vec<(Folder, String)>, String> {
    let sessions = sessions.index();
    use super::tokens::{self, TokenValues};
    let pattern = if preset.folder_pattern.is_empty() { "{folder}" } else { &preset.folder_pattern };
    let mut groups = Vec::<(String, std::path::PathBuf, Vec<PhotoId>)>::new();
    for (index, folder) in folders.iter().enumerate() {
        let mut paths = std::collections::BTreeMap::<std::path::PathBuf, Vec<PhotoId>>::new();
        for id in &folder.ids {
            let photo = cat.photo(*id).ok_or("unknown export photo")?;
            let values = TokenValues {
                event: preset.event_name.clone(),
                folder: folder.name.clone(),
                session: preset.sessions.enabled.then(|| sessions.name_of(*id).to_string()),
                captured: photo.captured.clone(),
                camera: Some(photo.meta.camera.clone()),
                person: photo
                    .meta
                    .regions
                    .iter()
                    .filter(|r| matches!(r.kind, lightcraft_meta::RegionKind::Face))
                    .filter_map(|r| r.name.clone())
                    .next(),
                ..Default::default()
            };
            let path = tokens::expand_folder(pattern, &values)?;
            let path = if path.as_os_str().is_empty() { "Untitled".into() } else { path };
            paths.entry(path).or_default().push(*id);
        }
        for (path, ids) in paths {
            groups.push((index.to_string(), path, ids));
        }
    }
    let paths = tokens::dedupe_paths(groups.iter().map(|(key, path, _)| (key.clone(), path.clone())).collect());
    Ok(paths
        .into_iter()
        .zip(groups)
        .map(|((key, path), (_, _, ids))| {
            (Folder { name: path.to_string_lossy().into_owned(), ids }, folders[key.parse::<usize>().unwrap()].name.clone())
        })
        .collect())
}

pub fn prepare_preset(
    session: &mut crate::Session,
    folders: &[Folder],
    options: &crate::export::ExportOptions,
    dir: &str,
    preset: &SortPreset,
    sessions: &super::sessions::Sessions,
) -> Result<Vec<crate::export::PreparedExport>, String> {
    let groups = resolve_groups(&session.catalog, folders, preset, sessions)?;
    let sessions = sessions.index();
    let destinations = DestinationGuard::new(session)?;
    let mut out = Vec::new();
    for (folder, original_name) in groups {
        let mut items = prepare_with_guard(session, std::slice::from_ref(&folder), options, dir, &destinations)?;
        if !preset.file_pattern.is_empty() {
            for (index, item) in items.iter_mut().enumerate() {
                let photo = session.catalog.photo(item.photo).ok_or("unknown export photo")?;
                let values = super::tokens::TokenValues {
                    event: preset.event_name.clone(),
                    folder: original_name.clone(),
                    session: preset.sessions.enabled.then(|| sessions.name_of(item.photo).into()),
                    captured: photo.captured.clone(),
                    camera: Some(photo.meta.camera.clone()),
                    person: photo
                        .meta
                        .regions
                        .iter()
                        .filter(|r| matches!(r.kind, lightcraft_meta::RegionKind::Face))
                        .filter_map(|r| r.name.clone())
                        .next(),
                    original: Some(std::path::Path::new(&photo.file_name).file_stem().unwrap_or_default().to_string_lossy().into_owned()),
                    seq: Some(options.start_number.saturating_add(index as u32)),
                };
                let stem = super::tokens::expand_file(&preset.file_pattern, &values)?;
                let ext = std::path::Path::new(&item.file_name).extension().unwrap_or_default().to_string_lossy();
                item.file_name = format!("{}.{}", if stem.is_empty() { "Untitled" } else { &stem }, ext);
            }
        }
        out.extend(items);
    }
    Ok(out)
}

#[cfg(test)]
mod ds_tests {
    use super::*;
    #[test]
    fn ds_finding_session_restrictions_are_dormant_without_sessions() {
        let s = crate::Session::with_demo();
        let ids: Vec<_> = s.catalog.photos().map(|p| p.id).collect();
        let folder = FolderDef {
            session: Some("missing-session".into()),
            rules: RuleSet { mode: lightcraft_catalog::Match::All, rules: vec![] },
            ..Default::default()
        };
        let broad = FolderDef { session: None, ..folder.clone() };
        assert_eq!(plan_with_options(&s.catalog, &ids, &[broad], false, None).unwrap()[0].ids, ids);
        // Saved restrictions remain dormant when the caller disables sessions.
        assert_eq!(plan_with_options(&s.catalog, &ids, &[folder], false, None).unwrap()[0].ids, ids);
    }
    #[test]
    fn ds_finding_destination_guard_reuses_distinct_original_parents() {
        let demo = crate::Session::with_demo();
        let mut s = crate::Session::new();
        let photos: Vec<_> = demo.catalog.photos().map(|p| (**p).clone()).collect();
        let parent = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/ds/originals");
        for mut p in photos {
            p.source = lightcraft_catalog::Source::File { path: parent.join(format!("{}.jpg", p.id.0)).display().to_string() };
            s.catalog.apply(lightcraft_catalog::Op::AddPhoto { photo: Box::new(p) }).unwrap();
        }
        let guard = DestinationGuard::new(&s).unwrap();
        assert_eq!(guard.originals.len(), 1);
        assert!(guard.check(&parent.display().to_string()).is_err());
        assert!(guard.check(&parent.join("exports").display().to_string()).is_ok());
    }

    fn add_named_photo(s: &mut crate::Session) -> PhotoId {
        let id = s.catalog.alloc_photo_id();
        let mut photo =
            lightcraft_catalog::Photo::new(id, lightcraft_catalog::Source::Demo { scene: 1 }, "frame-7.jpg", "JPEG", 64, 48, "2026-10-09");
        photo.captured = Some("2026-10-09T09:00:00".into());
        photo.meta.camera = "Cam X".into();
        let region = |kind, name: &str| lightcraft_meta::Region {
            rect: lightcraft_geom::Rect { x0: 0.1, y0: 0.1, x1: 0.3, y1: 0.3 },
            kind,
            name: Some(name.into()),
            description: None,
            auto: false,
        };
        photo.meta.regions = vec![region(lightcraft_meta::RegionKind::Pet, "Rex"), region(lightcraft_meta::RegionKind::Face, "Jane")];
        s.commit("test photo", lightcraft_catalog::Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        id
    }

    #[test]
    fn preset_tokens_fill_folder_paths_and_file_names_from_each_photo() {
        let mut s = crate::Session::with_demo();
        let id = add_named_photo(&mut s);
        let mut preset = SortPreset {
            event_name: "Launch".into(),
            folder_pattern: "{event}/{person}/{session}".into(),
            file_pattern: "{folder}_{session}_{camera}_{person}_{date}_{original}_{seq:2}".into(),
            ..Default::default()
        };
        preset.sessions.enabled = true;
        preset.sessions.names.insert("2026-10-09T09:00:00".into(), "Morning".into());
        let sessions = super::super::sessions::split_sessions(&s.catalog, &[id], &preset.sessions);
        let folders = [Folder { name: "A".into(), ids: vec![id] }, Folder { name: "B".into(), ids: vec![id] }];

        let resolved: Vec<_> = resolve_tokens(&s.catalog, &folders, &preset, &sessions).unwrap().into_iter().map(|f| f.name).collect();
        let path = |last: &str| ["Launch", "Jane", last].iter().collect::<std::path::PathBuf>().to_string_lossy().into_owned();
        assert_eq!(resolved, [path("Morning"), path("Morning (2)")]);

        let options = crate::export::ExportOptions { start_number: 5, ..Default::default() };
        let dir = std::env::temp_dir().join("smart-sort-plan-tokens");
        let items = prepare_preset(&mut s, &folders, &options, &dir.to_string_lossy(), &preset, &sessions).unwrap();
        let files: Vec<_> = items.iter().map(|i| (i.subfolder.clone().unwrap(), i.file_name.clone())).collect();
        assert_eq!(
            files,
            [
                (resolved[0].clone(), "A_Morning_Cam X_Jane_2026-10-09_frame-7_05.jpg".to_string()),
                (resolved[1].clone(), "B_Morning_Cam X_Jane_2026-10-09_frame-7_05.jpg".to_string()),
            ]
        );
    }
}
