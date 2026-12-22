//! Convert to DNG: a raw photo's original is re-encoded as a lossless DNG (its develop settings
//! embedded as XMP) next to it, and the photo is relinked to the DNG. The original stays on
//! disk; undo relinks the photo to it.

use std::path::Path;

use lightcraft_catalog::{MediaKind, Op, Source};
use serde_json::{Value, json};

use super::{CommandSpec, bad, cmd, has_active, has_selection};
use crate::{Result, Session};

/// `<stem>.dng`, then `<stem>-2.dng`, `<stem>-3.dng`… next to `path`.
fn dng_names(path: &str) -> impl Iterator<Item = std::path::PathBuf> {
    let p = Path::new(path);
    let dir = p.parent().unwrap_or(Path::new("")).to_path_buf();
    let stem = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "photo".into());
    (1u64..).map(move |n| if n == 1 { dir.join(format!("{stem}.dng")) } else { dir.join(format!("{stem}-{n}.dng")) })
}

/// Write the DNG for raw file `path` (develop settings in `packet`) next to it under a free name;
/// returns the new path. An empty `packet` writes no XMP.
///
/// The DNG is checked before anyone relies on it (Convert to DNG relinks the photo to it, Copy as
/// DNG deletes the raw copy): the encoded file must decode to the same raw data, and it is
/// written to a temp file, synced, read back identical and only then given its name — never
/// replacing an existing file. On any failure no DNG is left behind and the raw stays in use.
pub(crate) fn write_dng_for(s: &Session, path: &str, packet: String) -> std::result::Result<String, String> {
    write_dng_with(s.media.file_bytes.as_ref(), path, packet)
}

/// [`write_dng_for`] without the session (imports convert on a worker thread).
pub(crate) fn write_dng_with(file_bytes: Option<&crate::merge::ByteReader>, path: &str, packet: String) -> std::result::Result<String, String> {
    let bytes = match file_bytes {
        Some(r) => r(path)?,
        None => std::fs::read(path).map_err(|e| format!("{path}: {e}"))?,
    };
    let raw = lightcraft_raw::decode(&bytes).map_err(|e| format!("{path}: {e}"))?;
    drop(bytes);
    let dng = lightcraft_raw::write_dng(&raw, &lightcraft_raw::DngWriteOptions { xmp: (!packet.is_empty()).then_some(packet), ..Default::default() })
        .map_err(|e| e.to_string())?;
    let back = lightcraft_raw::decode(&dng).map_err(|e| format!("{path}: the DNG written for it doesn't decode ({e}); the raw is kept"))?;
    let same = match (&back.data, &raw.data) {
        (lightcraft_raw::RawData::U16(a), lightcraft_raw::RawData::U16(b)) => a == b,
        (lightcraft_raw::RawData::F32(a), lightcraft_raw::RawData::F32(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.to_bits() == y.to_bits())
        }
        _ => false,
    };
    if (back.width, back.height, back.cpp) != (raw.width, raw.height, raw.cpp) || !same {
        return Err(format!("{path}: the DNG written for it doesn't hold the same raw data; the raw is kept"));
    }
    drop((raw, back));
    let out = li_fs::write_new_unique(&mut dng_names(path), &dng).map_err(|e| format!("{path}: could not write its DNG ({e}); the raw is kept"))?;
    Ok(out.to_string_lossy().to_string())
}

fn convert(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "photo.convertToDng";
    let ids = s.targets(p)?;
    let mut ops = Vec::new();
    let mut converted = Vec::new();
    let mut skipped = Vec::new();
    for id in ids {
        let Some(ph) = s.catalog.photo(id).cloned() else { continue };
        let Source::File { path } = &ph.source else {
            skipped.push(json!([id.0, "not a file"]));
            continue;
        };
        if ph.kind != MediaKind::Raw || ph.format.eq_ignore_ascii_case("DNG") || ph.copy_of.is_some() {
            skipped.push(json!([
                id.0,
                if ph.kind != MediaKind::Raw {
                    "not a raw photo"
                } else if ph.copy_of.is_some() {
                    "a virtual copy"
                } else {
                    "already a DNG"
                }
            ]));
            continue;
        }
        let packet = crate::sidecar::sidecar_packet(&ph, &s.catalog);
        match write_dng_for(s, path, packet) {
            Ok(out) => {
                let file_name = Path::new(&out).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                let bytes = std::fs::read(&out).map_err(|e| bad(C, e.to_string()))?;
                let size = bytes.len() as u64;
                let hash = lightcraft_preview::ContentId::of(&bytes).to_string();
                drop(bytes);
                let info = crate::import::probe_paths(s, std::slice::from_ref(&out)).pop().and_then(|r| r.ok());
                for member in super::missing::family_ids(s, id) {
                    ops.push(Op::Relink {
                        id: member,
                        file_name: file_name.clone(),
                        source: Source::File { path: out.clone() },
                        format: Some("DNG".into()),
                    });
                    ops.push(Op::SetContent {
                        id: member,
                        width: info.as_ref().map_or(ph.width, |i| i.width),
                        height: info.as_ref().map_or(ph.height, |i| i.height),
                        file_size: size,
                        content_hash: Some(hash.clone()),
                        preview_only: None,
                    });
                }
                converted.push(json!({"id": id.0, "path": out, "original": path}));
            }
            Err(e) => skipped.push(json!([id.0, e])),
        }
    }
    if !ops.is_empty() {
        let n = converted.len();
        s.commit(&format!("Convert {n} Photo{} to DNG", if n == 1 { "" } else { "s" }), Op::Batch { ops }).map_err(|e| bad(C, e.to_string()))?;
    }
    Ok(json!({"converted": converted, "skipped": skipped}))
}

pub fn specs() -> Vec<CommandSpec> {
    vec![cmd!(
        "photo.convertToDng",
        "Convert to DNG",
        ["Photo"],
        None,
        "{ids?} — write each raw photo as a lossless DNG next to it (settings embedded) and relink the photo to it; originals are kept → {converted: [{id, path, original}], skipped}",
        has_selection,
        convert
    )]
}

/// Edit in an external editor, the engine half: render the photo with its edits as a 16-bit
/// TIFF next to the original (`<name>-Edit.tif`, never overwriting), add it to the library and
/// stack it on top of the original. The host opens the file in the editor.
fn edit_external(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "photo.editExternal";
    let id = s.active().ok_or_else(|| bad(C, "no active photo"))?;
    let ph = s.catalog.photo(id).cloned().ok_or_else(|| bad(C, "no photo"))?;
    let dir = match &ph.source {
        Source::File { path } => Path::new(path).parent().map(|d| d.to_string_lossy().to_string()).unwrap_or_default(),
        Source::Demo { .. } => match super::str_param(p, "dir") {
            Some(d) => d.to_string(),
            None => return Err(bad(C, "a generated demo photo has no folder: give `dir`")),
        },
    };
    let space = match super::str_param(p, "colorSpace").unwrap_or("adobeRgb") {
        "srgb" => lightcraft_pipeline::OutputSpace::Srgb,
        "displayP3" => lightcraft_pipeline::OutputSpace::DisplayP3,
        "prophoto" | "proPhoto" => lightcraft_pipeline::OutputSpace::ProPhoto,
        _ => lightcraft_pipeline::OutputSpace::AdobeRgb,
    };
    let opts = crate::export::ExportOptions {
        format: crate::export::ExportFormat::Tiff,
        bit_depth: Some(16),
        color_space: space,
        naming: "{name}-Edit".into(),
        conflict: crate::export::Conflict::Unique,
        ..Default::default()
    };
    let mut written = Vec::new();
    let mut write = |path: &str, bytes: &[u8]| -> std::result::Result<(), String> {
        // durable: the TIFF becomes a library photo the external editor then changes
        crate::export::write_file_durable(path, bytes)?;
        written.push(path.to_string());
        Ok(())
    };
    let to = crate::export::Destination { dir: dir.clone(), exact: None };
    crate::export::export_batch(s, &[id], &opts, &to, &mut write, &|path| Path::new(path).exists()).map_err(|e| bad(C, e))?;
    let out = written.into_iter().find(|w| w.ends_with(".tif")).ok_or_else(|| bad(C, "nothing was written"))?;
    let r = s.execute("library.import", &json!({"paths": [out]}))?;
    let Some(new) = r["imported"].get(0).and_then(Value::as_u64) else {
        // the render is the same bytes as a copy the library already has (the last one was never changed): that copy
        // is the one to open, and the file just written is an orphan nobody would ever see, unless import
        // restored a trashed copy that uses this very file
        let existing = r["restored"]
            .get(0)
            .and_then(Value::as_u64)
            .or_else(|| r["duplicates"].get(0).and_then(|d| d["existing"].as_u64()))
            .and_then(|i| s.catalog.photo(lightcraft_catalog::PhotoId(i)))
            .filter(|p| !p.deleted)
            .and_then(|p| match &p.source {
                // the same bytes alone don't make another photo this one's copy, and the editor needs a file that exists
                Source::File { path } if is_edit_copy(&opts, &ph, &dir, path) && Path::new(path).is_file() => Some((p.id, path.clone())),
                _ => None,
            });
        if existing.as_ref().is_none_or(|(_, path)| *path != out)
            && let Err(e) = std::fs::remove_file(&out)
        {
            log::warn!("{out}: the unused edit copy could not be removed: {e}");
        }
        let (copy, path) = existing.ok_or_else(|| bad(C, "the edit copy could not be added"))?;
        // like a new copy, it ends on top of the original's stack with the stack open, so both show: it may have been
        // taken out, or be under the original or collapsed
        if !s.catalog.stack_of(copy).is_some_and(|st| st.photos.contains(&id) && st.top() == copy && !st.collapsed) {
            stack_on_top(s, copy.0, id.0, &path)?;
        }
        s.selection = crate::Selection::single(copy);
        return Ok(json!({"path": path, "id": copy.0, "original": id.0}));
    };
    stack_on_top(s, new, id.0, &out)?;
    s.selection = crate::Selection::single(lightcraft_catalog::PhotoId(new));
    Ok(json!({"path": out, "id": new, "original": id.0}))
}

/// Whether the file `copy` is where and as [`edit_external`] writes the copies of `original`: in `dir`, with the name
/// `opts` gives it (a `-2` for a taken name follows it).
fn is_edit_copy(opts: &crate::export::ExportOptions, original: &lightcraft_catalog::Photo, dir: &str, copy: &str) -> bool {
    use lightcraft_catalog::query::folder_key;
    let stem = |path: &str| Path::new(path).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    Path::new(copy).parent().is_some_and(|p| folder_key(&p.to_string_lossy()) == folder_key(dir))
        && stem(copy).starts_with(&stem(&opts.file_name_for(original, 1)))
}

/// Stack an edit copy (the file at `path`) on top of its original, expanded so both show.
fn stack_on_top(s: &mut Session, copy: u64, original: u64, path: &str) -> Result<()> {
    s.execute("stack.group", &json!({"ids": [copy, original], "top": copy, "collapsed": false}))
        .map_err(|e| bad("photo.editExternal", format!("{path} was saved and added to the library, but couldn't be stacked on the original: {e}")))?;
    Ok(())
}

/// The op that brings a photo up to date with what its file is now (`info`, a fresh probe), or
/// `None` when nothing changed. Covers a raw that became decodable (or stopped being: a different
/// file relinked), i.e. a change of [`lightcraft_catalog::Photo::preview_only`].
pub(crate) fn content_op(id: lightcraft_catalog::PhotoId, ph: &lightcraft_catalog::Photo, info: crate::media::ProbeInfo) -> Option<Op> {
    // the same bytes keep their stored hash (and any `:dupN` suffix)
    let content_hash = crate::media::refreshed_hash(ph.content_hash.as_deref(), &info);
    let same = content_hash == ph.content_hash
        && info.file_size == ph.file_size
        && (info.width, info.height) == (ph.width, ph.height)
        && info.preview_only == ph.preview_only;
    (!same).then_some(Op::SetContent {
        id,
        width: info.width,
        height: info.height,
        file_size: info.file_size,
        content_hash,
        preview_only: info.preview_only,
    })
}

/// The ops that bring photo `id` (and its virtual copies, which share the file) up to date with
/// what its file is now (`info`, a fresh probe): content, and camera fields the catalog lacks.
/// Each photo whose record changes is pushed to `changed` (its cached sources are stale).
pub(crate) fn reload_ops(
    cat: &lightcraft_catalog::Catalog,
    id: lightcraft_catalog::PhotoId,
    info: &crate::media::ProbeInfo,
    ops: &mut Vec<Op>,
    changed: &mut Vec<lightcraft_catalog::PhotoId>,
) {
    let Some(ph) = cat.photo(id) else { return };
    // camera fields the catalog lacks (e.g. a raw imported before its format was read) are filled in;
    // nothing already set is overwritten
    let mut mine: Vec<Op> = content_op(id, ph, info.clone()).into_iter().chain(fill_missing_meta(id, ph, info)).collect();
    if !mine.is_empty() {
        ops.append(&mut mine);
        changed.push(id);
    }
    for c in cat.photos().filter(|c| c.copy_of == Some(id)) {
        if let Some(op) = content_op(c.id, c, info.clone()) {
            ops.push(op);
            changed.push(c.id);
        }
    }
}

/// Ops that fill a photo's empty camera fields (camera, lens, exposure, GPS, capture time) from a fresh probe.
fn fill_missing_meta(id: lightcraft_catalog::PhotoId, ph: &lightcraft_catalog::Photo, info: &crate::media::ProbeInfo) -> Vec<Op> {
    let (mut m, src) = (ph.meta.clone(), &info.meta);
    let before = m.clone();
    if m.camera.is_empty() {
        m.camera = src.camera.clone();
    }
    if m.lens.is_empty() {
        m.lens = src.lens.clone();
    }
    if m.make.is_empty() {
        m.make = src.make.clone();
    }
    if m.lens_make.is_empty() {
        m.lens_make = src.lens_make.clone();
    }
    if m.shutter.is_empty() {
        m.shutter = src.shutter.clone();
    }
    m.focal_mm = m.focal_mm.or(src.focal_mm);
    m.aperture = m.aperture.or(src.aperture);
    m.iso = m.iso.or(src.iso);
    m.gps = m.gps.or(src.gps);
    let mut ops = Vec::new();
    if m != before {
        ops.push(Op::SetMeta { id, meta: Box::new(m) });
    }
    if ph.captured.is_none() && info.captured.is_some() {
        ops.push(Op::SetCaptured { id, captured: info.captured.clone() });
    }
    ops
}

/// Re-read photos whose files changed on disk (an external editor saved them): new size,
/// dimensions and content hash, cached sources dropped. → {reloaded: [ids]}
pub(crate) fn reload(s: &mut Session, p: &Value) -> Result<Value> {
    let ids = s.targets(p)?;
    let paths: Vec<(lightcraft_catalog::PhotoId, String)> = ids
        .iter()
        .filter_map(|id| match s.catalog.photo(*id).map(|ph| ph.source.clone()) {
            Some(Source::File { path }) => Some((*id, path)),
            _ => None,
        })
        .collect();
    let probed = crate::import::probe_paths(s, &paths.iter().map(|(_, p)| p.clone()).collect::<Vec<_>>());
    let mut ops = Vec::new();
    let mut reloaded = Vec::new();
    for ((id, _), info) in paths.into_iter().zip(probed) {
        let Ok(info) = info else { continue };
        if s.catalog.photo(id).is_none() {
            continue;
        }
        if super::bool_or(p, "resetDevelop", false) {
            ops.push(Op::SetDevelop { id, settings: Default::default(), label: "Reset after Overwrite".into(), edited: None });
            for copy in s.catalog.photos().filter(|c| c.copy_of == Some(id)) {
                ops.push(Op::SetDevelop { id: copy.id, settings: Default::default(), label: "Reset after Overwrite".into(), edited: None });
            }
            reloaded.push(id);
        }
        reload_ops(&s.catalog, id, &info, &mut ops, &mut reloaded);
    }
    reloaded.sort_unstable();
    reloaded.dedup();
    for id in &reloaded {
        s.media.forget(*id);
    }
    if !ops.is_empty() {
        s.commit("Reload Changed Files", Op::Batch { ops })?;
    }
    Ok(json!({"reloaded": reloaded.iter().map(|i| i.0).collect::<Vec<_>>()}))
}

/// Duplicate: copy the file next to itself (`<name>-copy`, never overwriting, same permissions) and
/// add it with the same settings, metadata, rating, flag, label and albums. → {ids}
fn duplicate(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "photo.duplicate";
    let mut made = Vec::new();
    for id in s.targets(p)? {
        let Some(ph) = s.catalog.photo(id).map(|p| (**p).clone()) else { continue };
        let Source::File { path } = &ph.source else { return Err(bad(C, "a generated demo photo has no file to duplicate")) };
        let src = Path::new(path);
        let stem = src.file_stem().map(|x| x.to_string_lossy().to_string()).unwrap_or_else(|| "photo".into());
        let ext = src.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
        let dir = src.parent().unwrap_or(Path::new(""));
        let mut names = (1u32..).map(|n| if n == 1 { dir.join(format!("{stem}-copy{ext}")) } else { dir.join(format!("{stem}-copy-{n}{ext}")) });
        // any size: the copy streams, so the whole-file read limit does not apply
        let dst = li_fs::read::open_regular(src, u64::MAX)
            .and_then(|original| li_fs::copy_new_unique(&mut names, &original))
            .map_err(|e| bad(C, format!("{path}: {e}")))?;
        let new = s.catalog.alloc_photo_id();
        let mut q = ph.clone();
        q.id = new;
        q.source = Source::File { path: dst.to_string_lossy().to_string() };
        q.file_name = dst.file_name().map(|x| x.to_string_lossy().to_string()).unwrap_or_default();
        // the same bytes, but its own photo: no duplicate-content clash, no shared history
        q.content_hash = q.content_hash.map(|h| format!("{h}:dup{}", new.0));
        q.copy_of = None;
        q.copy_name = None;
        q.history.clear();
        q.versions.retain(|v| !v.auto);
        let mut ops = vec![Op::AddPhoto { photo: Box::new(q) }];
        for a in s.catalog.albums().filter(|a| !a.is_smart() && !a.folder && a.photos.contains(&id)) {
            let mut photos = a.photos.clone();
            photos.push(new);
            ops.push(Op::SetAlbumPhotos { id: a.id, photos });
        }
        s.commit("Duplicate", Op::Batch { ops })?;
        made.push(new);
    }
    s.merge_undo(made.len(), "Duplicate");
    if let Some(last) = made.last() {
        s.selection = crate::Selection { ids: made.clone(), active: Some(*last) };
    }
    Ok(json!({"ids": made.iter().map(|i| i.0).collect::<Vec<_>>()}))
}

pub fn edit_specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "photo.duplicate",
            "Duplicate",
            ["Photo"],
            None,
            "{ids?} — copy each photo's file next to it (`-copy`) and add it with the same settings, metadata and albums (a real file, unlike a virtual copy) → {ids}",
            has_selection,
            duplicate
        ),
        cmd!(
            "photo.reload",
            "Reload from Disk",
            ["Photo"],
            None,
            "{ids?} — re-read photos whose files changed on disk (e.g. saved by an external editor), or raws shown from their embedded preview that can be decoded now; camera fields the catalog lacks are filled in → {reloaded}",
            has_selection,
            reload
        ),
        cmd!(
            "photo.editExternal",
            "Edit Copy for External Editor",
            [],
            None,
            "{colorSpace?: adobeRgb (default) | proPhoto | displayP3 | srgb, dir?} — render the active photo with its edits as a 16-bit TIFF `<name>-Edit.tif` next to it, add it stacked on the original and select it → {path, id, original} (the app then opens it in the external editor)",
            has_active,
            edit_external
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightcraft_catalog::{Photo, PhotoId, Source};

    /// A small Bayer mosaic as a Sony A1 raw would decode, with `metadata`.
    fn mosaic(metadata: lightcraft_meta::Metadata) -> lightcraft_raw::RawImage {
        let (w, h) = (64, 48);
        lightcraft_raw::RawImage {
            format: lightcraft_raw::RawFormat::Dng,
            width: w,
            height: h,
            cpp: 1,
            data: lightcraft_raw::RawData::U16((0..w * h).map(|i| 600 + (i % 97) as u16 * 30).collect()),
            cfa: lightcraft_raw::Cfa::bayer("RGGB"),
            bits: 14,
            black: lightcraft_raw::BlackLevel::uniform(512.0),
            white: vec![16383.0],
            active_area: lightcraft_raw::Rect::new(0, 0, w, h),
            crop: lightcraft_raw::Rect::new(0, 0, w, h),
            orientation: lightcraft_geom::Orientation::Normal,
            color: Default::default(),
            wb_multipliers: None,
            linearized: false,
            vendor_lens: None,
            opcodes: Default::default(),
            metadata: lightcraft_meta::Metadata { make: Some("SONY".into()), model: Some("ILCE-1".into()), ..metadata },
        }
    }

    /// `raw` written as `source.dng` in a fresh folder under `target/`.
    fn source_file(tag: &str, raw: &lightcraft_raw::RawImage) -> (std::path::PathBuf, std::path::PathBuf) {
        let dir = std::env::current_dir().unwrap().join("target").join(format!("convert-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let source = dir.join("source.dng");
        std::fs::write(&source, lightcraft_raw::write_dng(raw, &lightcraft_raw::DngWriteOptions::default()).unwrap()).unwrap();
        (dir, source)
    }

    /// The converted DNG keeps the capture settings and lens of the original, though the develop
    /// settings packet written into it carries none, so other raw editors can match lens profiles.
    #[test]
    fn converted_dng_keeps_capture_settings_and_lens() {
        let raw = mosaic(lightcraft_meta::Metadata {
            exposure_time: Some(1.0 / 125.0),
            f_number: Some(8.0),
            iso: Some(100),
            focal_length: Some(16.0),
            lens_model: Some("FE 16-35mm F2.8 GM II".into()),
            ..Default::default()
        });
        let (dir, source) = source_file("exif", &raw);
        let packet = lightcraft_meta::write_xmp(&lightcraft_meta::Metadata { rating: Some(4), ..Default::default() }, None);
        let out = write_dng_with(None, &source.to_string_lossy(), packet).unwrap();
        let back = lightcraft_meta::extract(&std::fs::read(&out).unwrap());
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!((back.exposure_time, back.f_number, back.iso, back.focal_length), (Some(1.0 / 125.0), Some(8.0), Some(100), Some(16.0)));
        assert_eq!(back.lens_model.as_deref(), Some("FE 16-35mm F2.8 GM II"));
        assert_eq!(back.rating, Some(4));
    }

    /// DNG export and Convert to DNG write the library's capture time, as edited, into Exif as well
    /// as XMP, so Exif-first readers (and a re-import) agree with the library.
    #[test]
    fn dngs_written_from_a_photo_carry_its_edited_capture_time() {
        let camera = lightcraft_meta::DateTime::parse_iso("2026-10-14T12:00:00.250-04:00");
        let (dir, source) = source_file("time", &mosaic(lightcraft_meta::Metadata { capture_time: camera, ..Default::default() }));
        let mut s = crate::Session::new().with_fs();
        s.execute("library.import", &json!({"paths": [source.to_string_lossy()]})).unwrap();
        let id = s.active().unwrap();
        let captured = |s: &Session| s.catalog.photo(id).and_then(|p| p.captured.as_deref()).and_then(lightcraft_meta::DateTime::parse_iso);
        assert_eq!(captured(&s), camera, "import keeps the offset and milliseconds");
        s.execute("photo.setCaptureTime", &json!({"time": "2026-10-15T09:30:05"})).unwrap();
        let edited = captured(&s);
        assert!(edited.is_some() && edited != camera);

        let options = crate::export::ExportOptions { format: crate::export::ExportFormat::Dng, ..Default::default() };
        let exported = crate::export::export_photo(&mut s, id, &options, 1).unwrap();
        assert_eq!(lightcraft_meta::extract(&exported.bytes).capture_time, edited, "DNG export");

        let photo = s.catalog.photo(id).unwrap().clone();
        let out = write_dng_with(None, &source.to_string_lossy(), crate::sidecar::sidecar_packet(&photo, &s.catalog)).unwrap();
        let converted = std::fs::read(&out).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(lightcraft_meta::extract(&converted).capture_time, edited, "Convert to DNG");
    }

    /// Reload fills camera fields a photo lacks (a CR3 imported before CR3 metadata was read) and keeps
    /// everything already set.
    #[test]
    fn reload_fills_only_missing_camera_fields() {
        let mut ph = Photo::new(PhotoId(1), Source::File { path: "/x.cr3".into() }, "x.cr3", "CR3", 1620, 1080, "2026-10-06T00:00:00");
        ph.meta.title = "Mine".into();
        ph.meta.iso = Some(800);
        let mut info = crate::media::ProbeInfo { captured: Some("2026-10-04T08:16:11".into()), ..Default::default() };
        info.meta.camera = "Canon EOS R6 Mark III".into();
        info.meta.lens = "RF24-105mm".into();
        info.meta.iso = Some(400);
        info.meta.aperture = Some(6.3);
        let ops = fill_missing_meta(PhotoId(1), &ph, &info);
        let Some(Op::SetMeta { meta, .. }) = ops.first() else { panic!("{ops:?}") };
        assert_eq!((meta.camera.as_str(), meta.lens.as_str(), meta.aperture), ("Canon EOS R6 Mark III", "RF24-105mm", Some(6.3)));
        assert_eq!((meta.title.as_str(), meta.iso), ("Mine", Some(800)), "set fields are kept");
        assert!(matches!(ops.get(1), Some(Op::SetCaptured { captured: Some(_), .. })));
        // nothing missing → nothing to do
        ph.meta = (**meta).clone();
        ph.captured = Some("2026-10-04T08:16:11".into());
        assert!(fill_missing_meta(PhotoId(1), &ph, &info).is_empty());
    }
}
