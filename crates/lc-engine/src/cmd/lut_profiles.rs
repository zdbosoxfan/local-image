//! Imported profiles: `.cube`, `.3dl` and `.look` 3D LUTs used as creative profiles (Amount 0–200 % like the
//! built-in ones). A library on disk keeps a copy of each file in its `Profiles/` folder; the
//! list lives in the library's prefs and the LUTs are registered with the pipeline when the
//! library opens.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::{CommandSpec, always, bad, cmd, str_param};
use crate::{Result, Session};

/// One imported LUT profile.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct LutProfile {
    /// `lut:<slug>`.
    pub id: String,
    pub name: String,
    pub group: String,
    /// The library's copy of the LUT file (empty without a library on disk).
    pub file: String,
}

fn profiles_dir(s: &Session) -> Option<PathBuf> {
    s.library.as_ref().filter(|l| l.on_disk).map(|l| l.dir.join("Profiles"))
}

/// The whole of the regular file at `path`: a FIFO, device or oversized file is refused, not read.
fn read_input(path: &Path) -> std::io::Result<Vec<u8>> {
    li_fs::read::file(path, li_fs::read::MAX_FILE_BYTES, &lightcraft_sysmem::jobs::Interrupt::NONE)
}

/// The copy of saved LUT file `file` in the open library's profiles folder `dir`, when it is there under the
/// same name and `file` is not already it.
fn library_copy(dir: &Path, file: &str) -> Option<PathBuf> {
    let saved = Path::new(file);
    let here = dir.join(saved.file_name()?);
    (here != saved && here.is_file()).then_some(here)
}

/// Register every imported profile's LUT with the pipeline. A missing or damaged file is skipped: its entry is kept,
/// but `develop.profile` refuses it until the file is back.
///
/// `profiles` is the `Profiles/` folder of the library being opened (`None`: not on disk). A copy found there is used
/// wherever the saved path points, and the path is updated, so a moved or restored library keeps its LUTs.
pub fn register_all(s: &mut Session, profiles: Option<&Path>) {
    if let Some(dir) = profiles {
        for p in &mut s.lut_profiles {
            if let Some(here) = library_copy(dir, &p.file) {
                p.file = here.to_string_lossy().to_string();
            }
        }
    }
    for p in &s.lut_profiles {
        // an entry without a file (imported with no library on disk) has only its registration
        if p.file.is_empty() {
            continue;
        }
        // the registry outlives a library: a LUT loaded under this id before (this library opened earlier in the
        // session, or another one) goes first, so a file that can't be read leaves the profile unloaded
        lightcraft_pipeline::lut::unregister(&p.id);
        if let Some(l) = read_input(Path::new(&p.file)).ok().and_then(|b| lightcraft_pipeline::lut::Lut3d::parse(&p.file, &b).ok()) {
            lightcraft_pipeline::lut::register(&p.id, l);
        }
    }
}

fn lut_extension(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?;
    ["cube", "3dl", "look"].into_iter().find(|candidate| ext.eq_ignore_ascii_case(candidate))
}

/// One LUT file found for import.
struct Found {
    name: String,
    data: Vec<u8>,
    group: Option<String>,
    extension: &'static str,
}

/// Supported LUT files in `paths` (folders searched, zip bundles opened), and the inputs that
/// couldn't be read with the reason (`[name, reason]`).
fn lut_files(paths: &[String]) -> (Vec<Found>, Vec<Value>) {
    let mut out = Vec::new();
    let mut failed = Vec::new();
    let stem = |f: &Path| f.file_stem().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let parent_name = |f: &Path| f.parent().and_then(|d| d.file_name()).map(|n| n.to_string_lossy().to_string());
    for p in paths {
        let path = Path::new(p);
        if path.is_dir() {
            let is_lut = |f: &Path| lut_extension(f).is_some();
            let walked = crate::walk::files_in(path, None, crate::walk::Limits::default(), is_lut);
            if walked.truncated {
                failed.push(json!([stem(path), format!("stopped looking after {} entries", walked.entries)]));
            }
            for ep in walked.files {
                let Some(extension) = lut_extension(&ep) else { continue };
                match read_input(&ep) {
                    Ok(data) => out.push(Found { name: stem(&ep), data, group: parent_name(&ep), extension }),
                    Err(e) => failed.push(json!([stem(&ep), e.to_string()])),
                }
            }
        } else if path.extension().is_some_and(|x| x.eq_ignore_ascii_case("zip")) {
            let entries = read_input(path).map_err(|e| e.to_string()).and_then(|b| crate::preset_import::read_zip(&b));
            let entries = match entries {
                Ok(entries) => entries,
                Err(e) => {
                    failed.push(json!([stem(path), e]));
                    continue;
                }
            };
            for (inner, data) in entries {
                let ip = Path::new(&inner);
                if let Some(extension) = lut_extension(ip) {
                    let group = parent_name(ip).or_else(|| Some(stem(path)));
                    out.push(Found { name: stem(ip), data, group, extension });
                }
            }
        } else {
            // a named file is read whatever its extension; without a LUT one it is parsed as .cube
            let extension = lut_extension(path).unwrap_or("cube");
            match read_input(path) {
                Ok(data) => out.push(Found { name: stem(path), data, group: None, extension }),
                Err(e) => failed.push(json!([stem(path), e.to_string()])),
            }
        }
    }
    (out, failed)
}

/// Write an imported LUT's copy as a new file renamed into place. A link already under the name
/// (planted in the Profiles folder) is removed first: `li_fs` would replace its target.
fn write_copy(path: &Path, data: &[u8]) -> std::io::Result<()> {
    if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        std::fs::remove_file(path)?;
    }
    li_fs::write_atomic(path, data)
}

fn import(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "profile.import";
    let paths: Vec<String> =
        p.get("paths").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default();
    if paths.is_empty() {
        return Err(bad(C, "no paths"));
    }
    let dir = profiles_dir(s);
    if let Some(d) = &dir {
        std::fs::create_dir_all(d).map_err(|e| bad(C, format!("{}: {e}", d.display())))?;
    }
    let (files, mut failed) = lut_files(&paths);
    let mut imported = Vec::new();
    for Found { name, data, group, extension } in files {
        let lut = match lightcraft_pipeline::lut::Lut3d::parse(&format!("{name}.{extension}"), &data) {
            Ok(l) => l,
            Err(e) => {
                failed.push(json!([name, e]));
                continue;
            }
        };
        let display = lut.title.clone().filter(|t| !t.trim().is_empty()).unwrap_or_else(|| name.clone());
        let group = super::super::preset_import::group_from_dir(&group.unwrap_or_default()).unwrap_or_else(|| "Imported".into());
        // the same LUT imported again (name, group and table): keep the one there is. The name already
        // stands for the title, so a file without a TITLE line, named like it, is the same LUT
        let same_table = |l: &lightcraft_pipeline::lut::Lut3d| {
            l.size == lut.size && l.data == lut.data && l.domain_min == lut.domain_min && l.domain_max == lut.domain_max
        };
        let same = s
            .lut_profiles
            .iter()
            .find(|p| p.name == display && p.group == group && lightcraft_pipeline::lut::get(&p.id).is_some_and(|l| same_table(&l)));
        if let Some(p) = same {
            imported.push(json!({"id": p.id, "name": p.name, "group": p.group, "existing": true}));
            continue;
        }
        let slug = crate::presets::slug(&format!("{group}-{display}"));
        let mut id = format!("lut:{slug}");
        let mut n = 2;
        while s.lut_profiles.iter().any(|x| x.id == id) {
            id = format!("lut:{slug}-{n}");
            n += 1;
        }
        let file = match &dir {
            Some(d) => {
                let f = d.join(format!("{}.{extension}", id.trim_start_matches("lut:")));
                write_copy(&f, &data).map_err(|e| bad(C, format!("{}: {e}", f.display())))?;
                f.to_string_lossy().to_string()
            }
            // no library on disk: the registered LUT is all this session needs (a copy would only
            // be read back when a library opens, and that takes its own list from its prefs)
            None => String::new(),
        };
        lightcraft_pipeline::lut::register(&id, lut);
        s.lut_profiles.push(LutProfile { id: id.clone(), name: display.clone(), group: group.clone(), file });
        imported.push(json!({"id": id, "name": display, "group": group}));
    }
    s.save_prefs()?;
    Ok(json!({"imported": imported, "failed": failed}))
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "profile.import",
            "Import Profiles",
            [],
            None,
            "{paths: [.cube/.3dl/.look file, folder or .zip]} — 3D LUTs become creative profiles (Amount 0–200 %; rendered on the CPU) in the profile browser's groups (folder / zip name, else Imported) → {imported: [{id, name, group, existing?: true when it was already imported}], failed}",
            always,
            import
        ),
        cmd!("profile.deleteImported", "Delete Imported Profile", [], None, "{id: lut:…}", always, |s, p| {
            let id = str_param(p, "id").ok_or_else(|| bad("profile.deleteImported", "missing id"))?.to_string();
            let Some(i) = s.lut_profiles.iter().position(|x| x.id == id) else {
                return Err(bad("profile.deleteImported", format!("no imported profile `{id}`")));
            };
            let gone = s.lut_profiles.remove(i);
            if profiles_dir(s).is_some_and(|d| Path::new(&gone.file).starts_with(d)) {
                let _ = std::fs::remove_file(&gone.file);
            }
            lightcraft_pipeline::lut::unregister(&id);
            s.save_prefs()?;
            Ok(json!({"deleted": id}))
        }),
    ]
}
