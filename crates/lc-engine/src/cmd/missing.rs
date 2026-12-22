//! Missing originals: photos whose file is no longer where the library expects it (moved,
//! renamed, on an unplugged drive), and relinking them — one at a time (`photo.relink`) or by
//! searching a folder for files with the same name and size, or the same content
//! (`library.findMissing`).

use std::collections::{HashMap, HashSet};
use std::path::Path;

use lightcraft_catalog::{Catalog, Op, Photo, PhotoId, Source};
use serde_json::{Value, json};

use super::{CommandSpec, always, bad, cmd, str_param};
use crate::{Result, Session};

/// The file Missing Photos checks for `p`, if it is in scope: a library photo (not in Recently
/// Deleted, not a Local-only record seen while browsing a folder) whose original is a file.
///
/// Local browse records are out of scope on purpose: browsing can leave tens of thousands of
/// them in the catalog, they never show in library views (Missing Photos included), and a
/// folder that is gone is simply not browsed again. The sidebar count, the Missing Photos view,
/// `library.missing` and Find Missing Photos all use this one rule.
pub fn checked_path(p: &Photo) -> Option<&str> {
    match &p.source {
        Source::File { path } if p.in_library() => Some(path),
        _ => None,
    }
}

/// Every in-scope photo's file ([`checked_path`]), without touching the disk.
pub fn candidates(cat: &Catalog) -> Vec<String> {
    cat.photos().filter_map(|p| checked_path(p).map(str::to_string)).collect()
}

/// [`missing`] with the existence check supplied (tests count the file-system calls).
pub fn missing_with(cat: &Catalog, mut exists: impl FnMut(&str) -> bool) -> Vec<(PhotoId, String)> {
    cat.photos().filter_map(|p| checked_path(p).filter(|f| !exists(f)).map(|f| (p.id, f.to_string()))).collect()
}

/// Library photos whose original file can't be found: (id, path).
pub fn missing(s: &Session) -> Vec<(PhotoId, String)> {
    if cfg!(target_arch = "wasm32") {
        return Vec::new();
    }
    missing_with(&s.catalog, |f| Path::new(f).exists())
}

/// Whether photo `id` is in scope and its file is gone (the Missing Photos view checks only
/// the photos its query already narrowed to). In the app `avail` answers from its cache (files
/// not checked yet count as present until the background check finds them gone).
pub fn is_missing(cat: &Catalog, avail: &crate::availability::Availability, id: PhotoId) -> bool {
    !cfg!(target_arch = "wasm32") && cat.photo(id).and_then(|p| checked_path(p)).is_some_and(|f| avail.is_offline(f))
}

pub(crate) fn relink_op(id: PhotoId, path: &str) -> Op {
    let file_name = Path::new(path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| path.to_string());
    Op::Relink { id, file_name, source: Source::File { path: path.to_string() }, format: None }
}

pub(crate) fn family_ids(s: &Session, id: PhotoId) -> Vec<PhotoId> {
    let root = s.catalog.photo(id).and_then(|p| p.copy_of).unwrap_or(id);
    s.catalog.photos().filter(|p| p.id == root || p.copy_of == Some(root)).map(|p| p.id).collect()
}

fn relink(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "photo.relink";
    let id = super::photo_id(p, C)?.or(s.active()).ok_or_else(|| bad(C, "no photo (give `id`)"))?;
    let path = str_param(p, "path").ok_or_else(|| bad(C, "missing `path`"))?;
    let abs = std::path::absolute(path).map_err(|e| bad(C, e.to_string()))?;
    if !abs.is_file() {
        return Err(bad(C, format!("{path}: no such file")));
    }
    if !matches!(s.catalog.photo(id).map(|p| &p.source), Some(Source::File { .. })) {
        return Err(bad(C, "only photos from files can be relinked"));
    }
    let abs = abs.to_string_lossy().to_string();
    // the file may differ from the one imported (another export, a raw that decodes now or not):
    // its size, dimensions and preview-only state follow it
    let family = family_ids(s, id);
    let info = if s.media.file_probe.is_some() { crate::import::probe_paths(s, std::slice::from_ref(&abs)).pop().and_then(|r| r.ok()) } else { None };
    let mut ops = Vec::new();
    for member in &family {
        ops.push(relink_op(*member, &abs));
        if let (Some(info), Some(ph)) = (&info, s.catalog.photo(*member)) {
            ops.extend(crate::cmd::convert::content_op(*member, ph, info.clone()));
        }
    }
    let op = match <[Op; 1]>::try_from(ops) {
        Ok([op]) => op,
        Err(ops) => Op::Batch { ops },
    };
    s.commit("Relink Photo", op)?;
    for member in family {
        s.media.forget(member);
    }
    Ok(json!({"id": id.0, "path": abs}))
}

/// The stored content identity of a photo, without the `:dupN` suffix duplicates get.
pub(crate) fn stored_hash(p: &Photo) -> Option<String> {
    let id = p.content_hash.as_deref()?;
    Some(id.split(':').next().unwrap_or(id).to_string()).filter(|h| !h.is_empty())
}

/// The content identity of the file at `path` (BLAKE3, as import computes it), if it can be read.
/// Only a regular file is hashed (a FIFO or device never ends), in pieces and no further than its
/// size at open.
fn file_hash(path: &str) -> Option<String> {
    use std::io::Read;
    let file = li_fs::read::open_regular(Path::new(path), u64::MAX).ok()?;
    let len = file.metadata().ok()?.len();
    let mut file = file.take(len);
    let mut h = lightcraft_preview::ContentHasher::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        match file.read(&mut buf) {
            Ok(0) => return Some(h.finish().to_string()),
            Ok(n) => h.update(&buf[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return None,
        };
    }
}

/// An in-scope photo ([`checked_path`]) as Find Missing Photos sees it: its file, the size and
/// content hash the library knows (0 / `None` = unknown).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct FindCandidate {
    pub id: PhotoId,
    pub path: String,
    pub size: u64,
    pub hash: Option<String>,
}

/// Every in-scope photo, for [`plan_find_missing`]: the missing ones are looked for, and no
/// photo's file is used for another. No file-system calls, so the app takes this snapshot on the
/// UI thread and plans on a worker without holding the session.
pub fn find_candidates(cat: &Catalog) -> Vec<FindCandidate> {
    cat.photos()
        .filter_map(|p| checked_path(p).map(|f| FindCandidate { id: p.id, path: f.to_string(), size: p.file_size, hash: stored_hash(p) }))
        .collect()
}

/// Stands for `candidates` in a [`FindPlan`]: another value means a photo, its file or its
/// content changed.
fn snapshot_of(candidates: &[FindCandidate]) -> u64 {
    use std::hash::{BuildHasher, BuildHasherDefault, DefaultHasher};
    BuildHasherDefault::<DefaultHasher>::default().hash_one(candidates)
}

/// How a missing photo's file was recognised.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MatchBy {
    /// Same name and size (and content, when the library knows its hash).
    Name,
    /// Renamed: same content hash (and size, when the library knows it).
    Content,
}

impl MatchBy {
    pub fn as_str(self) -> &'static str {
        match self {
            MatchBy::Name => "name",
            MatchBy::Content => "content",
        }
    }
}

/// A missing photo and the file found for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoundFile {
    pub id: PhotoId,
    pub from: String,
    pub to: String,
    pub by: MatchBy,
    /// The library's content hash, when the file was read and has it. `None`: matched by name and
    /// size only.
    pub verified_hash: Option<String>,
}

/// A missing photo with several look-alike files (same name and size, no hash to tell them
/// apart): skipped, never guessed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AmbiguousFile {
    pub id: PhotoId,
    pub from: String,
    pub candidates: Vec<String>,
}

/// What Find Missing Photos found ([`plan_find_missing`]), before relinking.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FindPlan {
    /// Stands for the photos the search knew. `None` for an explicit relink list and in the
    /// command's result.
    pub snapshot: Option<u64>,
    pub found: Vec<FoundFile>,
    /// In-scope photos that stay missing (the ambiguous ones included).
    pub missing: usize,
    pub ambiguous: Vec<AmbiguousFile>,
}

impl FindPlan {
    /// `{found: [{id, from, to, by}], missing, ambiguous: [{id, from, candidates}]}` — the
    /// command's result, and what `library.findMissing {found, …}` takes back. A plan still to be
    /// relinked adds `snapshot` and each checked file's `verifiedHash`.
    pub fn to_json(&self) -> Value {
        let found: Vec<Value> = self
            .found
            .iter()
            .map(|f| {
                let mut hit = json!({"id": f.id.0, "from": f.from, "to": f.to, "by": f.by.as_str()});
                if self.snapshot.is_some()
                    && let Some(hash) = &f.verified_hash
                {
                    hit["verifiedHash"] = json!(hash);
                }
                hit
            })
            .collect();
        let ambiguous: Vec<Value> = self.ambiguous.iter().map(|a| json!({"id": a.id.0, "from": a.from, "candidates": a.candidates})).collect();
        let mut plan = json!({"found": found, "missing": self.missing, "ambiguous": ambiguous});
        if let Some(snapshot) = self.snapshot {
            plan["snapshot"] = json!(snapshot);
        }
        plan
    }

    /// The inverse of [`FindPlan::to_json`] (entries it can't read are dropped).
    pub fn from_json(v: &Value) -> FindPlan {
        let list = |k: &str| v.get(k).and_then(Value::as_array).cloned().unwrap_or_default();
        let found = list("found")
            .iter()
            .filter_map(|f| {
                let by = if f.get("by").and_then(Value::as_str) == Some("content") { MatchBy::Content } else { MatchBy::Name };
                Some(FoundFile {
                    id: PhotoId(f.get("id")?.as_u64()?),
                    from: str_param(f, "from")?.to_string(),
                    to: str_param(f, "to")?.to_string(),
                    by,
                    verified_hash: str_param(f, "verifiedHash").map(str::to_string),
                })
            })
            .collect();
        let ambiguous = list("ambiguous")
            .iter()
            .filter_map(|a| {
                let candidates = a.get("candidates")?.as_array()?.iter().filter_map(|c| c.as_str().map(str::to_string)).collect();
                Some(AmbiguousFile { id: PhotoId(a.get("id")?.as_u64()?), from: str_param(a, "from")?.to_string(), candidates })
            })
            .collect();
        let missing = v.get("missing").and_then(Value::as_u64).map_or(0, |n| usize::try_from(n).unwrap_or(usize::MAX));
        FindPlan { snapshot: v.get("snapshot").and_then(Value::as_u64), found, missing, ambiguous }
    }
}

/// The file-system half of Find Missing Photos: which `candidates` are gone, and which file in
/// `folder` (recursively) is each one's. Touches only the disk — never the session — so the app
/// runs it on a worker thread (walking a big folder on a network share and hashing look-alikes
/// takes a while) and relinks the result with `library.findMissing {found, missing, ambiguous}`.
///
/// Matching, per photo:
/// 1. a file with the same name (any letter case), the same size and the same content hash;
/// 2. renamed: a file with the same content hash (and the same size, when one is on record; with
///    no size on record every file is read, but the hash alone confirms identity);
/// 3. without a hash to confirm (or the file was edited in place): the one file with the same
///    name and size. Several such files are ambiguous: the photo is skipped and reported in
///    `ambiguous`, never guessed (two cameras' `IMG_0001.CR3` of one size are different photos).
///
/// Rules 1 and 2 run for every photo before rule 3: a file a photo's content confirms is that
/// photo's, even when another photo with the same name and no size or hash on record comes first
/// (camera file counters wrap, so an old and a new photo can share a name). Files that are already
/// some photo's original, or that another photo was just matched with, are not used.
pub fn plan_find_missing(candidates: &[FindCandidate], folder: &str) -> std::result::Result<FindPlan, String> {
    if !Path::new(folder).is_dir() {
        return Err(format!("{folder}: not a folder"));
    }
    if cfg!(target_arch = "wasm32") {
        return Ok(FindPlan::default());
    }
    let lost: Vec<&FindCandidate> = candidates.iter().filter(|c| !Path::new(&c.path).exists()).collect();
    if lost.is_empty() {
        return Ok(FindPlan::default());
    }
    let in_use: HashSet<&str> = candidates.iter().map(|c| c.path.as_str()).collect();
    // file name (lower case) → candidate paths; size → paths (filled lazily)
    let mut by_name: HashMap<String, Vec<String>> = HashMap::new();
    let files: Vec<String> = crate::import::expand(&[folder.to_string()], None).into_iter().filter(|f| !in_use.contains(f.as_str())).collect();
    for f in &files {
        if let Some(n) = Path::new(f).file_name() {
            by_name.entry(n.to_string_lossy().to_lowercase()).or_default().push(f.clone());
        }
    }
    let mut by_size: Option<HashMap<u64, Vec<String>>> = None;
    let mut hashes: HashMap<String, Option<String>> = HashMap::new();
    let mut hash_of = |f: &str, h: &str| hashes.entry(f.to_string()).or_insert_with(|| file_hash(f)).as_deref() == Some(h);
    let size_of = |f: &str| std::fs::metadata(f).map(|m| m.len()).ok();
    // the files with the photo's name and size
    let named = |c: &FindCandidate| {
        let name = Path::new(&c.path).file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
        by_name.get(&name).map(|v| v.iter().filter(|f| c.size == 0 || size_of(f) == Some(c.size)).collect::<Vec<_>>()).unwrap_or_default()
    };
    let mut used: HashSet<String> = HashSet::new();
    let mut confirmed: Vec<Option<(String, MatchBy)>> = vec![None; lost.len()];
    for (c, slot) in lost.iter().zip(&mut confirmed) {
        let Some(h) = c.hash.as_deref() else { continue };
        let size = c.size;
        // 1. same name and size, confirmed by the content hash
        let mut hit = named(c).into_iter().find(|f| !used.contains(*f) && hash_of(f, h)).map(|f| (f.clone(), MatchBy::Name));
        // 2. renamed: same content, and same size when one is on record
        if hit.is_none() {
            let found = if size > 0 {
                let sizes = by_size.get_or_insert_with(|| {
                    let mut m: HashMap<u64, Vec<String>> = HashMap::new();
                    for f in &files {
                        if let Some(n) = size_of(f) {
                            m.entry(n).or_default().push(f.clone());
                        }
                    }
                    m
                });
                sizes.get(&size).and_then(|v| v.iter().find(|f| !used.contains(*f) && hash_of(f, h)))
            } else {
                files.iter().find(|f| !used.contains(*f) && hash_of(f, h))
            };
            hit = found.map(|f| (f.clone(), MatchBy::Content));
        }
        if let Some((path, _)) = &hit {
            used.insert(path.clone());
        }
        *slot = hit;
    }
    let mut plan = FindPlan::default();
    for (c, mut hit) in lost.iter().zip(confirmed) {
        // 3. same name and size only (no hash, or the file was edited in place): one candidate
        //    is taken, several are ambiguous and skipped rather than guessed
        if hit.is_none() {
            let named: Vec<&String> = named(c).into_iter().filter(|f| !used.contains(*f)).collect();
            match named.as_slice() {
                [one] => hit = Some(((*one).clone(), MatchBy::Name)),
                [] => {}
                _ => {
                    plan.ambiguous.push(AmbiguousFile { id: c.id, from: c.path.clone(), candidates: named.iter().map(|f| (*f).clone()).collect() });
                    continue;
                }
            }
        }
        let Some((path, by)) = hit else { continue };
        used.insert(path.clone());
        let verified_hash = c.hash.clone().filter(|h| hash_of(&path, h));
        plan.found.push(FoundFile { id: c.id, from: c.path.clone(), to: path, by, verified_hash });
    }
    plan.missing = lost.len() - plan.found.len();
    plan.snapshot = Some(snapshot_of(candidates));
    Ok(plan)
}

/// Relink what [`plan_find_missing`] found, in one undoable step, re-checked against the
/// catalog as it is now (the search may have run on a worker while the library changed): a
/// photo that no longer points at the path it was missing from (relinked, removed) is left
/// alone, and a file that is now some photo's original — or that the plan names twice — is not
/// used (that photo stays missing). `missing` is the plan's count, corrected for what changed
/// among the photos the plan names.
///
/// A match by name and size alone stands only because no photo's content claimed the file. When
/// any photo's file changed since the search (an Undo can bring back a missing one), such a match
/// is left for a new search; one confirmed by the content the library still records is kept.
fn commit_find(s: &mut Session, plan: FindPlan) -> Result<Value> {
    let still_at = |cat: &Catalog, id: PhotoId, from: &str| cat.photo(id).and_then(|p| checked_path(p)) == Some(from);
    let now = find_candidates(&s.catalog);
    let stale = plan.snapshot.is_some_and(|searched| searched != snapshot_of(&now));
    let mut in_use: HashSet<String> = now.into_iter().map(|c| c.path).collect();
    let mut found = Vec::new();
    let mut missing = plan.missing;
    for f in plan.found {
        if !still_at(&s.catalog, f.id, &f.from) {
            continue;
        }
        let verified = f.verified_hash.is_some() && s.catalog.photo(f.id).and_then(|p| stored_hash(p)) == f.verified_hash;
        if (stale && !verified) || in_use.contains(&f.to) {
            missing = missing.saturating_add(1);
            continue;
        }
        in_use.insert(f.to.clone());
        found.push(f);
    }
    let planned = plan.ambiguous.len();
    let ambiguous: Vec<AmbiguousFile> = plan.ambiguous.into_iter().filter(|a| still_at(&s.catalog, a.id, &a.from)).collect();
    // ambiguous photos relinked meanwhile aren't missing any more
    missing = missing.saturating_sub(planned - ambiguous.len());
    if !found.is_empty() {
        let ops = found.iter().flat_map(|f| family_ids(s, f.id).into_iter().map(|id| relink_op(id, &f.to))).collect();
        s.commit("Find Missing Photos", Op::Batch { ops })?;
        for f in &found {
            for id in family_ids(s, f.id) {
                s.media.forget(id);
            }
        }
    }
    Ok(FindPlan { snapshot: None, found, missing, ambiguous }.to_json())
}

/// Search `folder` (recursively) for each missing photo's file ([`plan_find_missing`]) and
/// relink every match in one undoable step. With `found` instead (what a search on a worker
/// thread returned, as `{found, missing, ambiguous}`), only the relinking is done.
fn find_missing(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "library.findMissing";
    if p.get("found").is_some_and(Value::is_array) {
        let plan = FindPlan::from_json(p);
        if p.get("snapshot").is_some() && plan.snapshot.is_none() {
            return Err(bad(C, "invalid search snapshot"));
        }
        return commit_find(s, plan);
    }
    let folder = str_param(p, "folder").ok_or_else(|| bad(C, "missing `folder`"))?;
    let plan = plan_find_missing(&find_candidates(&s.catalog), folder).map_err(|e| bad(C, e))?;
    commit_find(s, plan)
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(query "library.missing", "Missing Photos", [], None, "{} → [{id, path}] — photos whose original file isn't where the library expects it", always, |s, _| {
            Ok(Value::Array(missing(s).into_iter().map(|(id, path)| json!({"id": id.0, "path": path})).collect()))
        }),
        cmd!(
            "photo.relink",
            "Locate Photo",
            [],
            None,
            "{id?, path} — point a photo at its file's new location (undo never moves files)",
            always,
            relink
        ),
        cmd!(
            "library.findMissing",
            "Find Missing Photos",
            [],
            None,
            "{folder} — relink every missing photo whose file is somewhere in the folder: same name and size (and content, when the library knows its hash), or — renamed — same size and content; or {found, missing, ambiguous} — relink what a search already found (the app searches on a worker thread; photos relinked meanwhile and files now in use are skipped) → {found: [{id, from, to, by: name|content}], missing, ambiguous: [{id, from, candidates}] (several same-name candidates and no hash to tell them apart: skipped)}",
            always,
            find_missing
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::{FindCandidate, MatchBy, file_hash, plan_find_missing};
    use lightcraft_catalog::PhotoId;

    /// A FIFO or device in the searched folder never ends: only regular files are hashed.
    #[cfg(unix)]
    #[test]
    fn only_regular_files_are_hashed() {
        let dir = std::env::temp_dir().join(format!("lc-missing-hash-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let fifo = dir.join("IMG_0001.CR3");
        let _ = std::fs::remove_file(&fifo);
        assert!(std::process::Command::new("mkfifo").arg(&fifo).status().unwrap().success());
        let (tx, rx) = std::sync::mpsc::channel();
        let path = fifo.to_string_lossy().into_owned();
        std::thread::spawn(move || tx.send(file_hash(&path)));
        assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(5)), Ok(None), "a FIFO is not hashed");
        assert_eq!(file_hash(dir.to_str().unwrap()), None, "a folder has no content hash");
        assert_eq!(file_hash("/dev/zero"), None, "a device never ends");
        let f = dir.join("a.png");
        std::fs::write(&f, b"pixels").unwrap();
        assert_eq!(file_hash(f.to_str().unwrap()), Some(lightcraft_preview::ContentId::of(b"pixels").to_string()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A camera's file counter wraps, so an old photo with no size or hash on record and a newer one
    /// with both can share a file name. The newer photo's file is found by its content; the old
    /// photo, earlier in the catalog, must not take that file by its name alone first.
    #[test]
    fn a_content_match_takes_its_file_before_a_name_only_match() {
        let dir = std::env::temp_dir().join(format!("lc-find-confirmed-first-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let moved = dir.join("moved");
        std::fs::create_dir_all(&moved).unwrap();
        let bytes = b"the newer photo's pixels";
        std::fs::write(moved.join("DSC09354.png"), bytes).unwrap();
        let at = |sub: &str| dir.join(sub).join("DSC09354.png").to_string_lossy().into_owned();
        let old = FindCandidate { id: PhotoId(1), path: at("2025"), size: 0, hash: None };
        let hash = Some(lightcraft_preview::ContentId::of(bytes).to_string());
        let new = FindCandidate { id: PhotoId(2), path: at("2026"), size: bytes.len() as u64, hash };
        let plan = plan_find_missing(&[old, new], moved.to_str().unwrap()).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        let found: Vec<(PhotoId, MatchBy)> = plan.found.iter().map(|f| (f.id, f.by)).collect();
        assert_eq!(found, vec![(PhotoId(2), MatchBy::Name)], "{plan:?}");
        assert_eq!(plan.missing, 1, "the old photo stays missing: {plan:?}");
    }
}
