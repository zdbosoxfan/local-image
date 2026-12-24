//! File-menu commands beyond New/Close: Close All / Others, Revert, Save a Copy, Open As, Place
//! Embedded / Linked, File Info, the Automate and Scripts items (Fit Image, Conditional Mode
//! Change, Batch, Image Processor, Load Files into Stack, Flatten All Layer Effects / Masks),
//! Export › Layers to Files and Color Lookup Tables, plus the document-level guide layouts of the
//! View menu (New Guide Layout, New Guides From Shape, Clear Canvas Guides).
//!
//! Commands that touch the file system take explicit paths (the UI asks for them with its own
//! pickers) and are unavailable on the web, where there is no file system; their byte-level
//! cores ([`place_bytes`], [`open_bytes_as`]) work everywhere.

use std::sync::Arc;

use li_raster::resample::Resample;
use photocraft_algo::resample::{resize_surface, translate_surface};
use photocraft_color::{ColorMode, PixelFormat, SampleType};
use photocraft_doc::{Affine, Document, Layer, LayerContent, LayerId, SmartObject, SmartSource};
use photocraft_geom::Rect;
use photocraft_raster::{Surface, from_rgba_into};
use serde_json::{Value, json};

use crate::commands::{CommandSpec, layer_param};
use crate::{EngineError, Result, Session};

// Predicates

fn has_doc(s: &Session) -> std::result::Result<(), String> {
    s.active().map(|_| ()).ok_or_else(|| "no document open".into())
}

/// The file system is reachable (not on the web).
pub(crate) fn native(_: &Session) -> std::result::Result<(), String> {
    if cfg!(target_arch = "wasm32") { Err("not available on the web (no file system)".into()) } else { Ok(()) }
}

pub(crate) fn native_doc(s: &Session) -> std::result::Result<(), String> {
    native(s)?;
    has_doc(s)
}

fn can_revert(s: &Session) -> std::result::Result<(), String> {
    native(s)?;
    let d = s.active().ok_or("no document open")?;
    let path = d.path.as_deref().ok_or("the document has never been saved")?;
    if !is_file(path) {
        return Err(format!("{path} is not a file on disk"));
    }
    Ok(())
}

fn has_adjustments(s: &Session) -> std::result::Result<(), String> {
    let d = s.active().ok_or("no document open")?;
    if d.doc.layers.iter().any(|l| l.visible && matches!(l.content, LayerContent::Adjustment(_))) {
        Ok(())
    } else {
        Err("the document has no visible adjustment layers to export".into())
    }
}

fn has_shape(s: &Session) -> std::result::Result<(), String> {
    let d = s.active().ok_or("no document open")?;
    match d.active_layer.and_then(|id| d.doc.layer(id)).map(|l| &l.content) {
        Some(LayerContent::Shape(_)) => Ok(()),
        _ => Err("the active layer is not a shape layer".into()),
    }
}

// File system (native only)

#[cfg(not(target_arch = "wasm32"))]
fn is_file(path: &str) -> bool {
    std::path::Path::new(path).is_file()
}
#[cfg(target_arch = "wasm32")]
fn is_file(_path: &str) -> bool {
    false
}

#[cfg(not(target_arch = "wasm32"))]
/// Every file the engine opens is read here: in bounded reads, with a clear error when it does
/// not fit in memory (see [`photocraft_format::read`]).
pub(crate) fn read_file(path: &str) -> Result<Vec<u8>> {
    photocraft_format::read_file(std::path::Path::new(path)).map_err(|e| EngineError::Other(format!("{path}: {e}")))
}
#[cfg(target_arch = "wasm32")]
pub(crate) fn read_file(path: &str) -> Result<Vec<u8>> {
    Err(EngineError::Other(format!("cannot read {path}: no file system on the web")))
}

#[cfg(not(target_arch = "wasm32"))]
/// Every file the engine writes goes through here: crash-safe (temp file + fsync + rename, see
/// [`li_fs`]), so a failed save never destroys the previous file.
pub(crate) fn write_file(path: &str, bytes: &[u8]) -> Result<()> {
    let path = std::path::Path::new(path);
    li_fs::refuse_read_only(path).and_then(|()| li_fs::atomic_write(path, bytes)).map_err(|e| EngineError::Other(e.to_string()))
}
#[cfg(target_arch = "wasm32")]
pub(crate) fn write_file(path: &str, _bytes: &[u8]) -> Result<()> {
    Err(EngineError::Other(format!("cannot write {path}: no file system on the web")))
}

/// Writes `bytes` to `path`, or when that name is taken to the first free `<stem>_<n>.<ext>` beside
/// it, never replacing a file (upstream PhotoCraft 2fc63aee). Returns the path written.
#[cfg(not(target_arch = "wasm32"))]
fn write_new_unique(path: &str, bytes: &[u8]) -> Result<String> {
    let first = std::path::Path::new(path);
    let name = file_name(path);
    let (stem, ext) = name.rsplit_once('.').map_or((name.as_str(), String::new()), |(stem, ext)| (stem, format!(".{ext}")));
    let mut names = std::iter::once(first.to_path_buf()).chain((1..).map(|n| first.with_file_name(format!("{stem}_{n}{ext}"))));
    let fail = |e: std::io::Error| EngineError::Other(format!("{path}: {e}"));
    std::fs::create_dir_all(first.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(std::path::Path::new("."))).map_err(fail)?;
    li_fs::write_new_unique(&mut names, bytes).map(|p| p.to_string_lossy().into_owned()).map_err(fail)
}
#[cfg(target_arch = "wasm32")]
fn write_new_unique(path: &str, _bytes: &[u8]) -> Result<String> {
    Err(EngineError::Other(format!("cannot write {path}: no file system on the web")))
}

/// Whether `path` is named like an image we can open: a native `.pcraft` document or a format
/// this build reads.
pub(crate) fn image_name(path: &std::path::Path) -> bool {
    path.extension().and_then(|x| x.to_str()).is_some_and(|x| x.eq_ignore_ascii_case("pcraft") || photocraft_codecs::is_readable_extension(x, true))
}

/// Files of a folder that look like images we can open, sorted by name.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn list_images(dir: &str) -> Result<Vec<String>> {
    let rd = std::fs::read_dir(dir).map_err(|e| EngineError::Other(format!("{dir}: {e}")))?;
    let mut out: Vec<String> =
        rd.filter_map(|e| e.ok()).map(|e| e.path()).filter(|p| p.is_file() && image_name(p)).map(|p| p.to_string_lossy().into_owned()).collect();
    out.sort();
    Ok(out)
}
#[cfg(target_arch = "wasm32")]
pub(crate) fn list_images(dir: &str) -> Result<Vec<String>> {
    Err(EngineError::Other(format!("cannot list {dir}: no file system on the web")))
}

pub(crate) fn file_name(path: &str) -> String {
    path.rsplit(['/', '\\']).next().unwrap_or(path).to_string()
}

/// The lower-case extension of the file name in `path` (none for `.hidden` or `name`).
pub fn extension(path: &str) -> Option<String> {
    file_name(path).rsplit_once('.').filter(|(base, ext)| !base.is_empty() && !ext.is_empty()).map(|(_, ext)| ext.to_ascii_lowercase())
}

/// Whether a save without a new path may write back to `path`: only layered files (PSD, PSB,
/// .pcraft). A flat file goes through Save As instead, so it is never flattened over the original.
pub fn saves_in_place(path: &str) -> bool {
    extension(path).is_some_and(|ext| matches!(ext.as_str(), "psd" | "psb" | "pcraft"))
}

/// Whether `path` names a document template (.psdt). A template opens as a new untitled document
/// without its path, so a save never writes over the template.
pub fn is_template(path: &str) -> bool {
    extension(path).as_deref() == Some("psdt")
}

/// The first "`base`-N" that isn't `taken`.
pub fn untitled_name(base: &str, taken: impl Fn(&str) -> bool) -> String {
    (1..).map(|i| format!("{base}-{i}")).find(|n| !taken(n)).unwrap_or_default()
}

/// The name a document opened from `path` gets when `path` is a template: the first "Untitled-N"
/// no open document has.
pub fn template_name(s: &Session, path: &str) -> Option<String> {
    is_template(path).then(|| untitled_name("Untitled", |n| s.documents().iter().any(|d| d.doc.name == n)))
}

pub(crate) fn stem(path: &str) -> String {
    let n = file_name(path);
    match n.rfind('.') {
        Some(i) if i > 0 => n[..i].to_string(),
        _ => n,
    }
}

pub(crate) fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_string()
    } else if dir.ends_with('/') || dir.ends_with('\\') {
        format!("{dir}{name}")
    } else {
        format!("{dir}/{name}")
    }
}

/// A file-name-safe version of a layer name.
pub(crate) fn sanitize(name: &str) -> String {
    let s: String = name.chars().map(|c| if c.is_alphanumeric() || matches!(c, '-' | '_' | ' ' | '.') { c } else { '_' }).collect();
    let s = s.trim().trim_matches('.').to_string();
    if s.is_empty() { "layer".into() } else { s }
}

pub(crate) fn import(name: &str, bytes: &[u8]) -> Result<Document> {
    photocraft_io::import(name, bytes).map(|r| r.document).map_err(|e| EngineError::Other(format!("{name}: {e}")))
}

/// What a headless save writes beyond the format: JPEG quality and the TIFF Options.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct SaveOpts {
    /// Photoshop's 0–12 JPEG scale.
    pub quality: Option<f64>,
    /// TIFF: keep the layers. Off unless a command's params ask (`"tiffLayers": true`).
    pub tiff_layers: bool,
    /// TIFF: the compression (`"tiffCompression": "none" | "lzw" | "zip"`); unset keeps the
    /// encoder's default, ZIP.
    pub tiff_compression: Option<photocraft_codecs::TiffCompression>,
    /// TIFF: Save Transparency (`"tiffTransparency": bool`); unset, the transparency is kept
    /// ([`photocraft_io::ExportOptions::tiff_transparency`]).
    pub tiff_transparency: Option<bool>,
    /// TIFF: Save Image Pyramid (`"tiffPyramid": bool`); unset, off.
    pub tiff_pyramid: bool,
}

impl SaveOpts {
    /// `quality`, `tiffLayers` and the TIFF Options from command `cmd`'s params; a TIFF Option
    /// of the wrong kind is a bad parameter.
    pub(crate) fn from_params(p: &Value, cmd: &str) -> Result<Self> {
        Ok(SaveOpts {
            quality: f64_param(p, "quality"),
            tiff_layers: p.get("tiffLayers").and_then(Value::as_bool).unwrap_or(false),
            tiff_compression: tiff_compression_param(p, cmd)?,
            tiff_transparency: tiff_bool_param(p, "tiffTransparency", cmd)?,
            tiff_pyramid: tiff_bool_param(p, "tiffPyramid", cmd)?.unwrap_or(false),
        })
    }

    pub(crate) fn or_quality(mut self, q: f64) -> Self {
        self.quality = self.quality.or(Some(q));
        self
    }
}

impl From<Option<f64>> for SaveOpts {
    fn from(quality: Option<f64>) -> Self {
        SaveOpts { quality, ..Default::default() }
    }
}

/// The TIFF compression in `p` (`"tiffCompression": "none" | "lzw" | "zip"`, Photoshop's TIFF
/// Options; absent or null: unset). Anything else is a bad parameter of command `cmd`. Shared by
/// every save that takes it (the engine's commands, the JSON-lines server and the MCP server).
pub fn tiff_compression_param(p: &Value, cmd: &str) -> Result<Option<photocraft_codecs::TiffCompression>> {
    use photocraft_codecs::TiffCompression;
    match p.get("tiffCompression") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => match v.as_str() {
            Some("none") => Ok(Some(TiffCompression::None)),
            Some("lzw") => Ok(Some(TiffCompression::Lzw)),
            Some("zip") => Ok(Some(TiffCompression::Deflate)),
            _ => Err(EngineError::BadParams { cmd: cmd.into(), msg: format!("`tiffCompression` must be \"none\", \"lzw\" or \"zip\", got {v}") }),
        },
    }
}

/// A TIFF Options checkbox in `p`: `"tiffTransparency"` (Save Transparency) or `"tiffPyramid"`
/// (Save Image Pyramid), `true` or `false`; absent or null: unset. Anything else is a bad
/// parameter of command `cmd`.
pub fn tiff_bool_param(p: &Value, key: &str, cmd: &str) -> Result<Option<bool>> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        Some(v) => Err(EngineError::BadParams { cmd: cmd.into(), msg: format!("`{key}` must be true or false, got {v}") }),
    }
}

/// Encodes `doc` for `path`'s extension.
pub(crate) fn encode(doc: &Document, path: &str, save: impl Into<SaveOpts>) -> Result<(Vec<u8>, Vec<String>)> {
    let save = save.into();
    let mut opts = photocraft_io::ExportOptions {
        tiff_layers: save.tiff_layers,
        tiff_transparency: save.tiff_transparency,
        read_linked_files: !crate::jobs::authorization_installed(),
        ..Default::default()
    };
    if let Some(q) = save.quality {
        let q = (q.clamp(0.0, 12.0) / 12.0 * 99.0 + 1.0).round() as u8;
        opts.encode.jpeg_quality = q;
        // A quality on a WebP save asks for the lossy encoder; the default WebP stays lossless.
        opts.encode.webp_quality = q;
        opts.encode.webp_lossless = false;
    }
    if let Some(compression) = save.tiff_compression {
        opts.encode.tiff_compression = compression;
    }
    opts.encode.tiff_pyramid = save.tiff_pyramid;
    crate::vector_integration::export_document(doc, path, &opts).map(|r| (r.bytes, r.warnings)).map_err(|e| EngineError::Other(format!("{path}: {e}")))
}

pub(crate) fn save_doc(doc: &Document, path: &str, save: impl Into<SaveOpts>) -> Result<Vec<String>> {
    let (bytes, warnings) = encode(doc, path, save)?;
    write_file(path, &bytes)?;
    Ok(warnings)
}

pub(crate) fn str_param<'a>(p: &'a Value, key: &str, cmd: &str) -> Result<&'a str> {
    p.get(key).and_then(Value::as_str).filter(|v| !v.is_empty()).ok_or_else(|| EngineError::BadParams { cmd: cmd.into(), msg: format!("missing \"{key}\"") })
}

pub(crate) fn f64_param(p: &Value, key: &str) -> Option<f64> {
    p.get(key).and_then(Value::as_f64).filter(|v| v.is_finite())
}

/// A size parameter; zero or negative means "not set" (dialogs send 0 for empty fields).
fn size_param(p: &Value, key: &str) -> Option<f64> {
    f64_param(p, key).filter(|v| *v > 0.0)
}

// Pixels

/// A composite buffer as a surface in `fmt` (straight RGBA → the format's model and depth).
pub(crate) fn buffer_surface(buf: &photocraft_compose::Buffer, fmt: PixelFormat) -> Surface {
    let n = fmt.channels();
    let mut data = vec![0.0f32; buf.px.len() * n];
    for (p, out) in buf.px.iter().zip(data.chunks_exact_mut(n)) {
        from_rgba_into(&fmt, *p, out);
    }
    let mut s = Surface::new(fmt);
    if !buf.rect.is_empty() {
        s.write_region(buf.rect, &data);
    }
    s.prune();
    s
}

/// The flattened image of `doc` as a surface in `fmt`, placed at the origin.
pub(crate) fn flattened(doc: &Document, fmt: PixelFormat) -> Result<Surface> {
    Ok(photocraft_compose::flatten_to_surface(&crate::vector_integration::project_for_output(doc)?, fmt, None))
}

/// Refuse file-declared canvases larger than the compositor can render before flattening.
pub(crate) fn flattened_checked(doc: &Document, fmt: PixelFormat, cmd: &str) -> Result<Surface> {
    let bounds = doc.bounds();
    if u64::from(bounds.width()) * u64::from(bounds.height()) > photocraft_compose::MAX_RENDER_PIXELS {
        return Err(EngineError::BadParams {
            cmd: cmd.into(),
            msg: format!("the document's {}×{} canvas is too large to flatten", bounds.width(), bounds.height()),
        });
    }
    flattened(doc, fmt)
}

// Close / revert / save a copy / open as

/// Dispositions use stable document IDs, so closing earlier tabs cannot retarget them.
pub(crate) fn close_document(s: &mut Session, index: usize, params: &Value) -> Result<Option<crate::DocState>> {
    let Some(id) = s.documents().get(index).map(|d| d.doc.id.0) else { return Ok(None) };
    let discard = params.get("discardDocuments").and_then(Value::as_array).is_some_and(|ids| ids.iter().any(|v| v.as_u64() == Some(id)));
    s.close_with_discard(index, discard)
}

fn close_all(s: &mut Session, p: &Value) -> Result<Value> {
    let n = s.documents().len();
    while !s.documents().is_empty() {
        close_document(s, s.documents().len() - 1, p)?;
    }
    Ok(json!({"closed": n}))
}

fn close_others(s: &mut Session, p: &Value) -> Result<Value> {
    let keep = p.get("document").and_then(Value::as_u64).map(|v| v as usize).or(s.active_index()).ok_or(EngineError::NoDocument)?;
    if keep >= s.documents().len() {
        return Err(EngineError::BadParams { cmd: "file.closeOthers".into(), msg: format!("no document {keep}") });
    }
    let n = s.documents().len() - 1;
    for i in (0..s.documents().len()).rev() {
        if i != keep {
            close_document(s, i, p)?;
        }
    }
    s.set_active(0);
    Ok(json!({"closed": n}))
}

/// File › Revert: reload the saved file as one history step (undoable, like Photoshop's
/// "Revert" history state); the document is clean afterwards.
fn revert(s: &mut Session) -> Result<Value> {
    let path = s.active().and_then(|d| d.path.clone()).ok_or(EngineError::Other("the document has never been saved".into()))?;
    let bytes = read_file(&path)?;
    let fresh = import(&file_name(&path), &bytes)?;
    s.edit("Revert", |doc, active| {
        let (id, name) = (doc.id, doc.name.clone());
        *doc = fresh;
        // Keep the identity (colour state, views and caches are keyed by it) and the tab name.
        doc.id = id;
        doc.name = name;
        *active = doc.top_layer();
        Ok(())
    })?;
    let st = s.active_mut().ok_or(EngineError::NoDocument)?;
    st.saved_revision = st.revision;
    Ok(json!({"path": path, "layers": st.doc.layers.len()}))
}

fn save_a_copy(s: &mut Session, p: &Value) -> Result<Value> {
    let path = str_param(p, "path", "file.saveACopy")?.to_string();
    let d = s.active().ok_or(EngineError::NoDocument)?;
    // A copy over the document's own file replaces it, and a flat or lossy format can't be
    // undone, so it takes an explicit `overwrite`. The desktop dialog writes through the shell,
    // after the OS has confirmed the replace.
    if d.path.as_deref().is_some_and(|own| li_fs::same_file(std::path::Path::new(&path), std::path::Path::new(own)))
        && p.get("overwrite").and_then(Value::as_bool) != Some(true)
    {
        return Err(EngineError::BadParams {
            cmd: "file.saveACopy".into(),
            msg: "`path` is the document's own file, so the copy would replace it: choose another path, or pass \"overwrite\": true".into(),
        });
    }
    let mut doc = (*d.doc).clone();
    if p.get("layers").and_then(Value::as_bool) == Some(false) {
        // "Layers" unchecked in Save a Copy: write the flattened image.
        let fmt = doc.pixel_format();
        let px = flattened_checked(&doc, fmt, "file.saveACopy")?;
        doc.layers = vec![Layer::new("Background", LayerContent::Raster(px))];
    }
    let warnings = save_doc(&doc, &path, SaveOpts::from_params(p, "file.saveACopy")?)?;
    Ok(json!({"path": path, "warnings": warnings}))
}

/// Open a file's bytes, decoding them as the format `as_ext` (Open As) when given.
pub fn open_bytes_as(s: &mut Session, name: &str, bytes: &[u8], as_ext: Option<&str>, path: Option<String>) -> Result<Value> {
    let decode_name = match as_ext {
        Some(ext) => format!("{}.{}", stem(name), ext.trim_start_matches('.')),
        None => name.to_string(),
    };
    let native_import = crate::vector_integration::is_native_vector_file(bytes);
    let vector = crate::vector_integration::read_vector_file(&decode_name, bytes, &std::sync::atomic::AtomicBool::new(false));
    let r = if let Some(vector) = vector {
        vector?
    } else {
        photocraft_io::import(&decode_name, bytes).map_err(|e| EngineError::Other(format!("{decode_name}: {e}")))?
    };
    let mut doc = r.document;
    let path = match template_name(s, name) {
        Some(untitled) => {
            doc.name = untitled;
            None
        }
        None => {
            doc.name = file_name(name);
            path
        }
    };
    // Color Settings policies (preserve / convert / discard the embedded profile).
    let (i, color) = s.open_document(doc, if native_import { None } else { path });
    // Import notes (e.g. how a camera raw was developed, or that only its preview opened).
    Ok(json!({"document": i, "color": color, "warnings": r.warnings, "nativeImport": native_import}))
}

fn open_as(s: &mut Session, p: &Value) -> Result<Value> {
    let path = str_param(p, "path", "file.openAs")?.to_string();
    let bytes = read_file(&path)?;
    let as_ext = p.get("as").or_else(|| p.get("format")).and_then(Value::as_str);
    open_bytes_as(s, &path, &bytes, as_ext, Some(path.clone()))
}

// Place

/// History label of an embedded place.
pub const PLACE_EMBEDDED: &str = "Place Embedded";

/// Place a file's bytes as a smart object layer, centred and (when larger than the canvas)
/// scaled down to fit, like Photoshop's Place with "Resize Image During Place". `linked` makes it
/// a linked smart object that refers to that path instead of embedding the bytes.
struct PreparedPlace {
    document: Document,
    active: Option<photocraft_doc::LayerId>,
    response: Value,
}
#[allow(clippy::too_many_arguments)]
fn prepare_place(
    destination: Arc<Document>,
    active: Option<photocraft_doc::LayerId>,
    selected: Vec<photocraft_doc::LayerId>,
    name: String,
    source: crate::jobs::OpenSource,
    linked: Option<String>,
    params: Value,
    ctx: &lightcraft_sysmem::JobCtl,
) -> Result<PreparedPlace> {
    ctx.report(0.0, "Reading");
    let bytes = match source {
        crate::jobs::OpenSource::Bytes(b) => Arc::unwrap_or_clone(b),
        crate::jobs::OpenSource::Path(p) => crate::jobs::read_path(&p)?,
    };
    ctx.check()?;
    let mut detached = Session::new();
    detached.add_document((*destination).clone(), None);
    let state = detached.active_mut().ok_or(EngineError::NoDocument)?;
    state.active_layer = active;
    state.selected_layers = selected;
    ctx.report(0.05, "Decoding");
    let response = place_decoded_with(&mut detached, &name, bytes, linked, &params, ctx)?;
    ctx.check()?;
    let state = detached.active().ok_or(EngineError::NoDocument)?;
    Ok(PreparedPlace { document: (*state.doc).clone(), active: state.active_layer, response })
}
fn apply_place(s: &mut Session, prepared: PreparedPlace, label: &str) -> Result<Value> {
    s.edit(label, |doc, active| {
        *doc = prepared.document;
        *active = prepared.active;
        Ok(())
    })?;
    Ok(prepared.response)
}
/// Read and decode Place on the established cancellable job worker.
pub fn start_place(s: &mut Session, name: &str, source: crate::jobs::OpenSource, linked: Option<String>, p: Value) -> Result<crate::jobs::Started> {
    let state = s.active().ok_or(EngineError::NoDocument)?;
    let (doc, active, selected) = (state.doc.clone(), state.active_layer, state.selected_layers.clone());
    let label = if linked.is_some() { "Place Linked" } else { PLACE_EMBEDDED };
    let name = name.to_string();
    s.start_job(
        "file.placeEmbedded",
        serde_json::json!({"name":name}),
        label,
        true,
        move |ctx| prepare_place(doc, active, selected, name, source, linked, p, ctx),
        move |s, prepared| apply_place(s, prepared, label),
    )
}
fn place_source(s: &mut Session, name: &str, source: crate::jobs::OpenSource, linked: Option<String>, p: &Value) -> Result<Value> {
    let state = s.active().ok_or(EngineError::NoDocument)?;
    let (doc, active, selected) = (state.doc.clone(), state.active_layer, state.selected_layers.clone());
    let (name, params) = (name.to_string(), p.clone());
    let label = if linked.is_some() { "Place Linked" } else { PLACE_EMBEDDED };
    crate::jobs::run(
        s,
        label,
        true,
        move |ctx| prepare_place(doc, active, selected, name, source, linked, params, ctx),
        move |s, prepared| apply_place(s, prepared, label),
    )
}
/// Synchronous for scripts; job-capable when dispatched with Session::start.
pub fn place_bytes(s: &mut Session, name: &str, bytes: Vec<u8>, linked: Option<String>, p: &Value) -> Result<Value> {
    place_source(s, name, crate::jobs::OpenSource::Bytes(Arc::new(bytes)), linked, p)
}

fn place_decoded_with(s: &mut Session, name: &str, bytes: Vec<u8>, linked: Option<String>, p: &Value, ctx: &lightcraft_sysmem::JobCtl) -> Result<Value> {
    if bytes.starts_with(b"%PDF-") {
        let request = crate::vector_packages::pdf_import::capture(s, bytes)?;
        let dpi = s.active().ok_or(EngineError::NoDocument)?.doc.resolution_dpi;
        let scene = photocraft_pdf::import_with(
            &request.pdf,
            &photocraft_doc::vector_design::exchange::ImportOptions { dpi, ..Default::default() },
            &Default::default(),
            ctx.cancel_flag(),
        )
        .map_err(|e| EngineError::Other(e.to_string()))?;
        ctx.check()?;
        return crate::vector_packages::pdf_import::publish(s, &request, &scene);
    }
    if photocraft_affinity::is_affinity(&bytes) {
        let mut request = crate::vector_packages::affinity::capture(s, bytes)?;
        request.name = name.into();
        let scene = crate::vector_packages::affinity::decode_with(s, &request, ctx.cancel_flag())?;
        ctx.check()?;
        let id = crate::vector_packages::affinity::commit(s, &request, &scene)?;
        return Ok(json!({"layer": id.0, "warnings": scene.warnings, "nativeImport": true}));
    }
    if photocraft_svg::import::recognizes(&bytes) {
        let source = photocraft_svg::import::source(&bytes, &Default::default()).map_err(|e| EngineError::Other(e.to_string()))?;
        let request = crate::vector_packages::svg_import::capture(s, source)?;
        let dpi = s.active().ok_or(EngineError::NoDocument)?.doc.resolution_dpi;
        let scene = photocraft_svg::import_with(
            request.svg.as_bytes(),
            &photocraft_doc::vector_design::exchange::ImportOptions { dpi, ..Default::default() },
            None,
            ctx.cancel_flag(),
        )
        .map_err(|e| EngineError::Other(e.to_string()))?;
        ctx.check()?;
        return crate::vector_packages::svg_import::commit_prepared(s, &request, &scene);
    }
    let d = s.active().ok_or(EngineError::NoDocument)?;
    let (cw, ch) = (d.doc.size.width as f64, d.doc.size.height as f64);
    let doc_ppi = f64::from(d.doc.resolution_dpi);
    let fmt = d.doc.pixel_format();
    let src = ctx.stage(0.05, 0.8, "Decoding", |ctl| photocraft_io::import_with(name, &bytes, ctl)).map_err(|e| EngineError::Other(e.to_string()))?.document;
    ctx.check()?;
    let (w, h) = (src.size.width as f64, src.size.height as f64);
    // A file at a higher resolution than the document keeps its physical size (300 ppi into 72 ppi
    // comes in at 0.24), before the fit to the canvas, which only a file still larger than the
    // canvas at that size gets.
    let base = physical_scale(f64::from(src.resolution_dpi), doc_ppi);
    let scale = match f64_param(p, "scale") {
        Some(k) => (k / 100.0).max(1e-4),
        None if p.get("fit").and_then(Value::as_bool) != Some(false) && (w * base > cw || h * base > ch) => (cw / w).min(ch / h),
        None => base,
    };
    let center = match p.get("center").and_then(Value::as_array) {
        Some(c) if c.len() == 2 => (c[0].as_f64().unwrap_or(cw / 2.0), c[1].as_f64().unwrap_or(ch / 2.0)),
        _ => (cw / 2.0, ch / 2.0),
    };
    // `scale` is the caller's: bound the resampled size before allocating it. Resampling rounds the
    // far edges outward; an unresampled placement keeps its size.
    let (ow, oh) = if (scale - 1.0).abs() > 1e-9 { ((w * scale).ceil(), (h * scale).ceil()) } else { (w, h) };
    let scaled = ow * oh;
    if scaled.is_nan() || scaled > photocraft_compose::MAX_RENDER_PIXELS as f64 {
        return Err(EngineError::BadParams {
            cmd: "file.place".into(),
            msg: format!("scaling {w}×{h} to {} % makes an image too large to place", scale * 100.0),
        });
    }
    let (dx, dy) = ((center.0 - w * scale / 2.0).round(), (center.1 - h * scale / 2.0).round());
    let source_bounds = src.bounds();
    let mut px = flattened_checked(&crate::linear_light::toned_like(src, &d.doc)?, fmt, "file.place")?;
    if (scale - 1.0).abs() > 1e-9 {
        px = resize_surface(&px, scale, scale, Resample::Bicubic);
    }
    let px = translate_surface(&px, dx as i32, dy as i32);
    let source = match linked {
        Some(path) => {
            crate::smart_cmds::approve_link(&path)?;
            SmartSource::Linked { path }
        }
        None => SmartSource::Embedded { file_name: file_name(name), bytes: Arc::new(bytes) },
    };
    let mut so = SmartObject::new(source, Affine { m: [scale, 0.0, 0.0, scale, dx, dy] }, Some(px));
    so.source_size = crate::smart_cmds::linked_size(&so, source_bounds);
    let layer_name = stem(name);
    let label = if matches!(so.source, SmartSource::Linked { .. }) { "Place Linked" } else { PLACE_EMBEDDED };
    let id = s.edit(label, |doc, active| {
        let id = doc.insert_above(*active, Layer::new(layer_name, LayerContent::Smart(so)));
        *active = Some(id);
        Ok(id)
    })?;
    Ok(json!({"layer": id.0, "scale": scale * 100.0, "bounds": [dx, dy, dx + w * scale, dy + h * scale]}))
}

/// The scale that gives a file at `src_ppi` its physical size in a document at `doc_ppi`: below 1
/// for a file at the higher resolution, else 1 (a file at a lower resolution, or with none stored,
/// places at its pixel size).
fn physical_scale(src_ppi: f64, doc_ppi: f64) -> f64 {
    if doc_ppi > 0.0 && src_ppi > doc_ppi && src_ppi.is_finite() { doc_ppi / src_ppi } else { 1.0 }
}

fn place(s: &mut Session, p: &Value, linked: bool) -> Result<Value> {
    let cmd = if linked { "file.placeLinked" } else { "file.placeEmbedded" };
    let path = str_param(p, "path", cmd)?.to_string();
    place_source(s, &path, crate::jobs::OpenSource::Path(path.clone()), linked.then(|| path.clone()), p)
}

// File Info (XMP)

// All XMP parsing and editing lives in the shared backend.
use lightcraft_meta::read_file_info;

fn file_info(s: &mut Session, p: &Value) -> Result<Value> {
    let keys = ["title", "author", "authorTitle", "description", "keywords", "copyright", "copyrightStatus", "copyrightUrl"];
    let edits = p.as_object().is_some_and(|m| m.keys().any(|k| keys.contains(&k.as_str())));
    if edits {
        let xmp = s.active().ok_or(EngineError::NoDocument)?.doc.metadata.xmp.clone();
        let new = lightcraft_meta::try_write_file_info(xmp.as_deref(), p).map_err(|e| EngineError::Other(e.to_string()))?;
        s.edit("File Info", |doc, _| {
            doc.metadata.xmp = Some(new);
            Ok(())
        })?;
    }
    let d = s.active().ok_or(EngineError::NoDocument)?;
    Ok(read_file_info(d.doc.metadata.xmp.as_deref()))
}

// Automate

fn fit_image(s: &mut Session, p: &Value) -> Result<Value> {
    let d = s.active().ok_or(EngineError::NoDocument)?;
    let (w, h) = (d.doc.size.width as f64, d.doc.size.height as f64);
    let bw = f64_param(p, "width").unwrap_or(w).max(1.0);
    let bh = f64_param(p, "height").unwrap_or(h).max(1.0);
    let k = (bw / w).min(bh / h);
    if (k > 1.0 && p.get("dontEnlarge").and_then(Value::as_bool).unwrap_or(false)) || ((w * k).round() == w && (h * k).round() == h) {
        return Ok(json!({"width": w, "height": h, "changed": false}));
    }
    let (nw, nh) = ((w * k).round().max(1.0), (h * k).round().max(1.0));
    let resample = p.get("resample").and_then(Value::as_str).unwrap_or("bicubic");
    s.execute("image.imageSize", json!({"width": nw, "height": nh, "resample": resample}))?;
    Ok(json!({"width": nw, "height": nh, "changed": true}))
}

fn mode_name(m: ColorMode) -> &'static str {
    match m {
        ColorMode::Bitmap => "bitmap",
        ColorMode::Grayscale => "grayscale",
        ColorMode::Duotone => "duotone",
        ColorMode::Indexed => "indexed",
        ColorMode::Rgb => "rgb",
        ColorMode::Cmyk => "cmyk",
        ColorMode::Lab => "lab",
        ColorMode::Multichannel => "multichannel",
    }
}

fn conditional_mode_change(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "file.automate.conditionalModeChange";
    let to = str_param(p, "to", cmd)?.to_ascii_lowercase();
    let to = match to.as_str() {
        "gray" | "grayscale" => "grayscale",
        "rgb" => "rgb",
        "cmyk" => "cmyk",
        "lab" => "lab",
        other => return Err(EngineError::BadParams { cmd: cmd.into(), msg: format!("unsupported target mode \"{other}\" (rgb, grayscale, cmyk, lab)") }),
    };
    let cur = mode_name(s.active().ok_or(EngineError::NoDocument)?.doc.mode);
    // One spelling per source mode, for the array and the single-string forms alike (#7042).
    let norm = |v: &str| {
        let v = v.to_ascii_lowercase();
        if v == "gray" { "grayscale".to_string() } else { v }
    };
    let from: Vec<String> = match p.get("from") {
        Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).map(norm).collect(),
        Some(Value::String(v)) => vec![norm(v)],
        _ => vec!["any".into()],
    };
    if cur == to || !(from.iter().any(|f| f == "any" || f == cur)) {
        return Ok(json!({"changed": false, "mode": cur}));
    }
    s.execute(&format!("image.mode.{to}"), json!({}))?;
    Ok(json!({"changed": true, "mode": to}))
}

/// One `[id, params]` / `{command, params}` / `{id, params}` step of an action.
fn parse_steps(v: &Value) -> Result<Vec<(String, Value)>> {
    let bad = |m: &str| EngineError::BadParams { cmd: "file.automate.batch".into(), msg: m.into() };
    let arr = v.as_array().ok_or_else(|| bad("\"steps\" must be an array"))?;
    arr.iter()
        .map(|st| match st {
            Value::Array(a) if !a.is_empty() => {
                Ok((a[0].as_str().ok_or_else(|| bad("step id must be a string"))?.to_string(), a.get(1).cloned().unwrap_or(json!({}))))
            }
            Value::Object(o) => {
                let id = o.get("command").or_else(|| o.get("id")).and_then(Value::as_str).ok_or_else(|| bad("step needs \"command\""))?;
                Ok((id.to_string(), o.get("params").cloned().unwrap_or(json!({}))))
            }
            Value::String(id) => Ok((id.clone(), json!({}))),
            _ => Err(bad("each step is [id, params] or {\"command\", \"params\"}")),
        })
        .collect()
}

/// Inputs of a batch command: `"input"` is a folder (with `"includeSubfolders"`, its subfolders
/// too) or an array of files. See [`crate::batch::inputs`].
pub(crate) fn batch_inputs(p: &Value, cmd: &str) -> Result<Vec<crate::batch::Input>> {
    crate::batch::inputs(p, cmd)
}

/// Opens each input in a scratch session, runs `f` on it and saves it to `output` (in the
/// input's subfolder, mirrored) as `format` (`"same"` keeps the input's extension), named by
/// `options.naming` (with `options.unique_names`, the first free variant of that name). `f` gets
/// the output path and returns `true` when it saved the result itself. Errors per file are
/// collected, not fatal, unless `options.stop_on_error`; they also go to `options.error_log` when
/// set. With a job handle, progress is reported per file and a cancel stops after the current
/// file (`Err(Cancelled)`; the files written so far stay, the log is still written).
pub(crate) fn process_files(
    inputs: &[crate::batch::Input],
    output: &str,
    format: &str,
    save: SaveOpts,
    options: &crate::batch::Options,
    ctx: Option<&lightcraft_sysmem::JobCtl>,
    f: &dyn Fn(&mut Session, &str) -> Result<bool>,
) -> Result<Value> {
    let mut files = Vec::new();
    let mut errors = Vec::new();
    let mut written = OutputClaims::default();
    let date = crate::batch::Date::today();
    let total = inputs.len();
    let mut stopped = None;
    let mut cancelled = false;
    let mut done = 0;
    let sources = sources_by_folder(inputs);
    for (i, input) in inputs.iter().enumerate() {
        if let Some(ctx) = ctx {
            if ctx.is_cancelled() {
                cancelled = true;
                break;
            }
            ctx.report(i as f32 / total.max(1) as f32, &format!("{} of {total}: {}", i + 1, file_name(&input.path)));
        }
        let path = &input.path;
        let ext =
            if format == "same" { path.rsplit('.').next().unwrap_or("png").to_ascii_lowercase() } else { format.trim_start_matches('.').to_ascii_lowercase() };
        let dir = if input.subdir.is_empty() { output.to_string() } else { join(output, &input.subdir) };
        let out = join(&dir, &options.naming.file_name(&stem(path), &ext, i as u64, date));
        let r = (|| -> Result<String> {
            written.check(&out).map_err(EngineError::Other)?;
            if let Some(source) = source_at(&sources, &dir, &out).filter(|source| *source != path.as_str()) {
                return Err(EngineError::Other(format!("not written: {out} would replace the source file {source} of this run")));
            }
            let bytes = read_file(path)?;
            let mut scratch = Session::new();
            // Nested commands answer to the gate of the request that started this run.
            scratch.authorize = crate::jobs::installed_authorization();
            let doc = import(&file_name(path), &bytes)?;
            scratch.add_document(doc, Some(path.clone()));
            if !f(&mut scratch, &out)? {
                let d = scratch.active().ok_or(EngineError::NoDocument)?;
                if options.unique_names {
                    let (bytes, _warnings) = encode(&d.doc, &out, save)?;
                    return write_new_unique(&out, &bytes);
                }
                save_doc(&d.doc, &out, save)?;
            }
            Ok(out.clone())
        })();
        done = i + 1;
        match r {
            Ok(file) => {
                // Claim the planned name, not the free variant taken, so a second input with the
                // same output name is still reported (#420, #422) even when the folder held it.
                written.record(&out, path);
                files.push(file);
            }
            Err(e) => {
                errors.push(json!({"file": path, "error": e.to_string()}));
                if options.stop_on_error {
                    stopped = Some(path.clone());
                    break;
                }
            }
        }
    }
    if let Some(log) = &options.error_log
        && !errors.is_empty()
    {
        crate::batch::write_error_log(log, &errors, date)?;
    }
    if cancelled {
        return Err(EngineError::Cancelled);
    }
    if let Some(ctx) = ctx {
        ctx.report(1.0, "");
    }
    let skipped = || inputs.iter().skip(done).map(|i| i.path.clone()).collect();
    Ok(crate::batch::outcome(files, errors, stopped.map(|at| (at, skipped())), options.error_log.as_deref()))
}

/// The inputs by resolved folder and the [`output_key`] of the file name. A run saving into a source folder
/// must not replace another input before reading it: `a.ARW` saved as JPEG would write over
/// the source `a.jpg` (upstream VectorCraft 9a05e8ad). With subfolders, any output folder can
/// be a source folder.
type Sources<'a> = std::collections::HashMap<(std::path::PathBuf, String), &'a str>;

fn sources_by_folder(inputs: &[crate::batch::Input]) -> Sources<'_> {
    inputs
        .iter()
        .filter_map(|input| {
            let path = input.path.as_str();
            let parent = std::path::Path::new(path).parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(std::path::Path::new("."));
            Some(((std::fs::canonicalize(parent).ok()?, output_key(&file_name(path))), path))
        })
        .collect()
}

/// The input that `out`, written into `dir`, would replace.
fn source_at<'a>(sources: &Sources<'a>, dir: &str, out: &str) -> Option<&'a str> {
    let folder = std::fs::canonicalize(if dir.is_empty() { "." } else { dir }).ok()?;
    sources.get(&(folder, output_key(&file_name(out)))).copied()
}

/// The output paths a batch run has written, so a later input whose output name matches an
/// earlier one's (`a.png` and `a.jpg` saved as JPEG, or the same name in two input folders) is
/// reported instead of silently replacing that result (#420, #422). Names are compared ignoring
/// case, because macOS and Windows file systems do.
#[derive(Default)]
pub struct OutputClaims(std::collections::HashMap<String, String>);

impl OutputClaims {
    /// `Err` (naming the earlier input) when `out` was already written in this run.
    pub fn check(&self, out: &str) -> std::result::Result<(), String> {
        match self.0.get(&output_key(out)) {
            Some(first) => Err(format!("not written: {out} already holds the result of {first} from this run (same output name)")),
            None => Ok(()),
        }
    }
    /// Remember that `input`'s result was written to `out`.
    pub fn record(&mut self, out: &str, input: &str) {
        self.0.insert(output_key(out), input.to_string());
    }
}

/// An output path in one case and one Unicode form: macOS and Windows take two cases for one file,
/// and APFS a composed and a decomposed accent. Lower then upper case, because APFS also takes `ß`
/// and `ss` for the same letters.
fn output_key(out: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    out.nfd().collect::<String>().to_lowercase().to_uppercase().nfd().collect()
}

mod batch_actions;
mod image_processor_formats;
mod layer_export_plan;
mod open_as_smart_object;

use batch_actions::batch;
pub(crate) use batch_actions::batch_save_point;
use open_as_smart_object::open_as_smart_object;

/// Image Processor's edits to one scratch document before it is saved.
fn process_image(scratch: &mut Session, to_srgb: bool, fit: Option<&Value>) -> Result<()> {
    if to_srgb && scratch.active().is_some_and(|d| d.doc.mode != ColorMode::Rgb) {
        scratch.execute("image.mode.rgb", json!({}))?;
    }
    if let Some(fit) = fit {
        fit_image(scratch, fit)?;
    }
    Ok(())
}

fn image_processor(_s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "file.scripts.imageProcessor";
    let inputs = batch_inputs(p, cmd)?;
    let output = str_param(p, "output", cmd)?.to_string();
    if p.get("format").is_none() && ["jpeg", "psd", "tiff"].iter().any(|key| p.get(key).is_some()) {
        return image_processor_formats::run(p, &inputs, &output);
    }
    let format = p.get("format").and_then(Value::as_str).unwrap_or("jpg").to_string();
    let fit = match (size_param(p, "width"), size_param(p, "height")) {
        (None, None) => None,
        (w, h) => Some(json!({"width": w.unwrap_or(1e9), "height": h.unwrap_or(1e9), "dontEnlarge": true})),
    };
    let to_srgb = p.get("convertToSrgb").and_then(Value::as_bool).unwrap_or(false);
    let options = crate::batch::Options { unique_names: true, ..crate::batch::Options::from_params(p, cmd)? };
    process_files(&inputs, &output, &format, SaveOpts::from_params(p, cmd)?.or_quality(8.0), &options, None, &|scratch, _| {
        process_image(scratch, to_srgb, fit.as_ref())?;
        Ok(false)
    })
}

fn load_files_into_stack(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "file.scripts.loadFilesIntoStack";
    let paths: Vec<String> = match p.get("paths").or_else(|| p.get("input")) {
        Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).map(str::to_string).collect(),
        Some(Value::String(dir)) => list_images(dir)?,
        _ => return Err(EngineError::BadParams { cmd: cmd.into(), msg: "missing \"paths\"".into() }),
    };
    let mut docs = Vec::new();
    for path in &paths {
        let bytes = read_file(path)?;
        docs.push((file_name(path), import(&file_name(path), &bytes)?));
    }
    // The last file is the bottom layer and gives the stack its mode, depth, resolution and
    // profile, as Photoshop's Load Layers does.
    let Some((_, base)) = docs.last() else { return Err(EngineError::BadParams { cmd: cmd.into(), msg: "no files to load".into() }) };
    let w = docs.iter().map(|(_, d)| d.size.width).max().unwrap_or(1);
    let h = docs.iter().map(|(_, d)| d.size.height).max().unwrap_or(1);
    // A 16-bit file raises an 8-bit stack to 16 bits/channel, so its layer keeps its values; a
    // 32-bit file doesn't, and a 16- or 32-bit base keeps its depth.
    let raise = base.depth == SampleType::U8 && docs.iter().any(|(_, d)| d.depth == SampleType::U16);
    let depth = if raise { SampleType::U16 } else { base.depth };
    let mut stack = Document::new(stem(&paths[0]), photocraft_doc::Size::new(w, h), base.mode, depth);
    stack.resolution_dpi = base.resolution_dpi;
    stack.icc_profile = base.icc_profile.clone();
    // The base's camera and photo details too, but not its PSD resources: they describe its own layers.
    stack.metadata.exif = base.metadata.exif.clone();
    stack.metadata.xmp = base.metadata.xmp.clone();
    let fmt = stack.pixel_format();
    // Layers are stored bottom first, so the first file goes in last.
    for (name, d) in docs.into_iter().rev() {
        let d = crate::linear_light::toned_like(d, &stack)?;
        stack.layers.push(Layer::new(name, LayerContent::Raster(flattened_checked(&d, fmt, cmd)?)));
    }
    let n = stack.layers.len();
    if p.get("createSmartObject").and_then(Value::as_bool).unwrap_or(false) {
        // "Create Smart Object after Loading Layers": the layers go inside one smart object, ready
        // for Layer › Smart Objects › Stack Mode.
        let children = std::mem::take(&mut stack.layers);
        let group = Layer::new(
            stem(&paths[0]),
            LayerContent::Group(photocraft_doc::Group { children, expanded: true, artboard: None, isolation: photocraft_doc::GroupIsolation::Auto }),
        );
        let smart = crate::smart_cmds::layer_to_smart(&stack, &group)?;
        stack.layers = vec![smart];
    }
    let i = s.add_unsaved_document(stack);
    Ok(json!({"document": i, "layers": n}))
}

// Scripts: flatten effects / masks

fn has_live_effects(l: &Layer) -> bool {
    l.effects.enabled && l.effects.items.iter().any(|e| e.enabled())
}

/// The layer rendered alone (keeping what `keep` says), as a surface in `fmt`. With `apply_mask`
/// off the layer's pixel and vector masks are left out of the render, so a caller that keeps them
/// live on the baked raster does not mask the pixels twice (upstream 3cc0d484).
fn bake(l: &Layer, canvas: Rect, fmt: PixelFormat, keep_effects: bool, apply_mask: bool) -> Surface {
    let mut tmp = l.clone();
    tmp.opacity = 1.0;
    tmp.blend = photocraft_color::BlendMode::Normal;
    tmp.visible = true;
    tmp.clipped = false;
    if !keep_effects {
        tmp.effects.items.clear();
        tmp.fill_opacity = 1.0;
    }
    if !apply_mask {
        tmp.mask = None;
        tmp.vector_mask = None;
    }
    // Render over the union of the canvas and the content so off-canvas pixels survive.
    let area = l.surface().map_or(canvas, |s| s.content_bounds().union(&canvas));
    let area = if keep_effects { area.inflate(256) } else { area };
    buffer_surface(&photocraft_compose::render_layer(&tmp, area), fmt)
}

fn walk_ids(doc: &Document) -> Vec<LayerId> {
    doc.walk().into_iter().map(|(_, _, l)| l.id).collect()
}

fn flatten_all_effects(s: &mut Session) -> Result<Value> {
    let mut n = 0;
    s.edit("Flatten All Layer Effects", |doc, _| {
        let canvas = doc.bounds();
        let fmt = doc.pixel_format();
        for id in walk_ids(doc) {
            let Some(l) = doc.layer(id) else { continue };
            if !has_live_effects(l) || matches!(l.content, LayerContent::Group(_) | LayerContent::Adjustment(_)) {
                continue;
            }
            // The pixel and vector masks stay on the layer (baking must not destroy them), so the
            // pixels are baked without them and each mask then applies once to the baked raster.
            let px = bake(l, canvas, fmt, true, false);
            let l = doc.layer_mut(id).ok_or(EngineError::NoLayer(id))?;
            l.content = LayerContent::Raster(px);
            l.effects = Default::default();
            l.fill_opacity = 1.0;
            l.fill_cache = None;
            l.psd_blocks.retain(|(k, _)| !matches!(k, b"TySh" | b"SoLd" | b"PlLd" | b"SoLE" | b"vmsk" | b"vsms" | b"vogk" | b"vscg" | b"vstk"));
            n += 1;
        }
        Ok(())
    })?;
    Ok(json!({"flattened": n}))
}

fn flatten_all_masks(s: &mut Session) -> Result<Value> {
    let (mut n, mut skipped) = (0, 0);
    s.edit("Flatten All Masks", |doc, _| {
        let canvas = doc.bounds();
        let fmt = doc.pixel_format();
        for id in walk_ids(doc) {
            let Some(l) = doc.layer(id) else { continue };
            let masked = l.mask.as_ref().is_some_and(|m| m.enabled) || l.vector_mask.is_some();
            if !masked {
                continue;
            }
            if !matches!(l.content, LayerContent::Raster(_)) {
                // Masks on groups, adjustment, type, shape and smart layers have no pixels to
                // fold into; Photoshop's script leaves them too.
                skipped += 1;
                continue;
            }
            let px = bake(l, canvas, fmt, false, true);
            let l = doc.layer_mut(id).ok_or(EngineError::NoLayer(id))?;
            l.content = LayerContent::Raster(px);
            l.mask = None;
            l.vector_mask = None;
            l.psd_blocks.retain(|(k, _)| !matches!(k, b"vmsk" | b"vsms"));
            n += 1;
        }
        Ok(())
    })?;
    Ok(json!({"flattened": n, "skipped": skipped}))
}

// Export

/// The `format` param (default png) of an export that writes one file per layer or artboard. It
/// becomes the extension in each file name, so it must be one plain extension: `unknown.png`
/// would name `<layer>.unknown.png` and write a PNG, and a `/` would leave the folder.
pub(crate) fn extension_param(p: &Value, cmd: &str) -> Result<String> {
    let format = p.get("format").and_then(Value::as_str).unwrap_or("png").trim_start_matches('.').to_ascii_lowercase();
    if format.is_empty() || !format.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Err(EngineError::BadParams { cmd: cmd.into(), msg: "`format` must be a file extension such as png".into() });
    }
    Ok(format)
}

fn layers_to_files(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "file.export.layersToFiles";
    // Checked before the first write: with no folder the files would land in the working folder,
    // and writing into a missing one would create it.
    let dir = str_param(p, "dir", cmd).or_else(|_| str_param(p, "output", cmd)).unwrap_or_default().to_string();
    if dir.trim().is_empty() {
        return Err(EngineError::Other("Please specify destination.".into()));
    }
    #[cfg(not(target_arch = "wasm32"))]
    if matches!(std::path::Path::new(&dir).try_exists(), Ok(false)) {
        return Err(EngineError::Other(format!("Destination does not exist: {dir}")));
    }
    let format = extension_param(p, cmd)?;
    let visible_only = p.get("visibleOnly").and_then(Value::as_bool).unwrap_or(true);
    let d = s.active().ok_or(EngineError::NoDocument)?;
    let prefix = p.get("prefix").and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| stem(&d.doc.name));
    // An explicitly empty prefix stays empty; only the layer name needs sanitize's fallback.
    let prefix = if prefix.is_empty() { String::new() } else { sanitize(&prefix) };
    let doc = d.doc.clone();
    let mut files = Vec::new();
    for planned in layer_export_plan::plan(&doc.layers, visible_only)? {
        let mut one = (*doc).clone();
        one.layers = vec![planned.isolated()];
        let path = join(&dir, &format!("{prefix}_{}_{}.{format}", planned.number, sanitize(planned.name())));
        save_doc(&one, &path, SaveOpts::from_params(p, cmd)?)?;
        files.push(path);
    }
    Ok(json!({"files": files}))
}

/// The document's visible top-level adjustment layers applied to an identity lattice, as a
/// `.cube` 3D LUT (red fastest, values 0–1).
pub fn bake_cube(doc: &Document, size: usize, title: &str) -> String {
    let n = size.clamp(2, 256);
    let (w, h) = ((n * n) as u32, n as u32);
    let mut lattice = Document::new("lut", photocraft_doc::Size::new(w, h), ColorMode::Rgb, photocraft_color::SampleType::F32);
    let fmt = lattice.pixel_format();
    let step = 1.0 / (n - 1) as f32;
    let mut data = Vec::with_capacity((w * h) as usize * fmt.channels());
    for g in 0..n {
        for b in 0..n {
            for r in 0..n {
                let mut px = [0.0f32; 8];
                let k = from_rgba_into(&fmt, [r as f32 * step, g as f32 * step, b as f32 * step, 1.0], &mut px);
                data.extend_from_slice(&px[..k]);
            }
        }
    }
    let mut surf = Surface::new(fmt);
    surf.write_region(Rect::new(0, 0, w as i32, h as i32), &data);
    lattice.layers.push(Layer::new("Lattice", LayerContent::Raster(surf)));
    for l in doc.layers.iter().filter(|l| l.visible && matches!(l.content, LayerContent::Adjustment(_))) {
        let mut a = l.clone();
        // Masks and clipping are spatial; a LUT is the adjustment stack's colour mapping.
        a.mask = None;
        a.vector_mask = None;
        a.clipped = false;
        lattice.layers.push(a);
    }
    let out = photocraft_compose::flatten(&lattice);
    let mut s = format!("TITLE \"{}\"\n# Created by Photocraft\nLUT_3D_SIZE {n}\nDOMAIN_MIN 0.0 0.0 0.0\nDOMAIN_MAX 1.0 1.0 1.0\n", title.replace('"', "'"));
    // .cube order: red changes fastest, then green, then blue.
    for b in 0..n {
        for g in 0..n {
            for r in 0..n {
                let (x, y) = (b * n + r, g);
                let px = out.px[y * w as usize + x];
                s.push_str(&format!("{:.6} {:.6} {:.6}\n", px[0].clamp(0.0, 1.0), px[1].clamp(0.0, 1.0), px[2].clamp(0.0, 1.0)));
            }
        }
    }
    s
}

fn color_lookup_tables(s: &mut Session, p: &Value) -> Result<Value> {
    let d = s.active().ok_or(EngineError::NoDocument)?;
    let size = p.get("size").and_then(Value::as_u64).unwrap_or(33) as usize;
    let title = p.get("title").and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| stem(&d.doc.name));
    let cube = bake_cube(&d.doc, size, &title);
    match p.get("path").and_then(Value::as_str) {
        Some(path) => {
            write_file(path, cube.as_bytes())?;
            Ok(json!({"path": path, "size": size.clamp(2, 256)}))
        }
        None => Ok(json!({"cube": cube, "size": size.clamp(2, 256)})),
    }
}

// Guides

fn push_unique(v: &mut Vec<f32>, x: f64) {
    let x = x as f32;
    if !v.iter().any(|g| (g - x).abs() < 0.01) {
        v.push(x);
    }
}

/// Guide positions for `count` columns (or rows) across `[start, end]`, Photoshop-style: both
/// edges of every column; a fixed `width` packs columns from `start` (or centres them).
fn layout_lines(start: f64, end: f64, count: u32, width: Option<f64>, gutter: f64, center: bool, out: &mut Vec<f32>) {
    let avail = (end - start).max(0.0);
    if count == 0 {
        return;
    }
    let n = count as f64;
    let w = width.unwrap_or(((avail - (n - 1.0) * gutter) / n).max(0.0));
    let total = n * w + (n - 1.0) * gutter;
    let x0 = if center && width.is_some() { start + (avail - total) / 2.0 } else { start };
    for i in 0..count {
        let a = x0 + i as f64 * (w + gutter);
        push_unique(out, a);
        push_unique(out, a + w);
    }
}

fn new_guide_layout(s: &mut Session, p: &Value) -> Result<Value> {
    let d = s.active().ok_or(EngineError::NoDocument)?;
    let (cw, ch) = (d.doc.size.width as f64, d.doc.size.height as f64);
    let m = match p.get("margin") {
        Some(Value::Array(a)) if a.len() == 4 => [0, 1, 2, 3].map(|i| a[i].as_f64().unwrap_or(0.0)),
        Some(v) if v.is_number() => [v.as_f64().unwrap_or(0.0); 4],
        _ => [0.0; 4],
    };
    let [top, left, bottom, right] = m;
    let cols = p.get("columns").and_then(Value::as_u64).unwrap_or(0);
    let rows = p.get("rows").and_then(Value::as_u64).unwrap_or(0);
    // Each column/row costs a loop iteration plus a duplicate scan, so an
    // absurd count from the caller would block the app for minutes (#704).
    // Photoshop's own dialog caps at 32; 1000 is a generous ceiling that
    // still finishes instantly.
    const MAX_GUIDE_LINES: u64 = 1000;
    for (n, what) in [(cols, "columns"), (rows, "rows")] {
        if n > MAX_GUIDE_LINES {
            return Err(EngineError::BadParams { cmd: "view.newGuideLayout".into(), msg: format!("{what} must be {MAX_GUIDE_LINES} or fewer (got {n})") });
        }
    }
    let (cols, rows) = (cols as u32, rows as u32);
    let mut v: Vec<f32> = Vec::new();
    let mut h: Vec<f32> = Vec::new();
    let has_margin = m.iter().any(|x| *x != 0.0);
    if has_margin {
        push_unique(&mut v, left);
        push_unique(&mut v, cw - right);
        push_unique(&mut h, top);
        push_unique(&mut h, ch - bottom);
    }
    let center = p.get("centerColumns").and_then(Value::as_bool).unwrap_or(false);
    layout_lines(left, cw - right, cols, size_param(p, "width"), f64_param(p, "gutter").unwrap_or(0.0), center, &mut v);
    layout_lines(top, ch - bottom, rows, size_param(p, "height"), f64_param(p, "rowGutter").or_else(|| f64_param(p, "gutter")).unwrap_or(0.0), center, &mut h);
    if v.is_empty() && h.is_empty() {
        return Err(EngineError::BadParams { cmd: "view.newGuideLayout".into(), msg: "give \"columns\", \"rows\" or a \"margin\"".into() });
    }
    let clear = p.get("clearExisting").and_then(Value::as_bool).unwrap_or(false);
    let (nv, nh) = (v.len(), h.len());
    s.edit("New Guide Layout", |doc, _| {
        if clear {
            doc.guides.vertical.clear();
            doc.guides.horizontal.clear();
        }
        for x in v {
            push_unique(&mut doc.guides.vertical, x as f64);
        }
        for y in h {
            push_unique(&mut doc.guides.horizontal, y as f64);
        }
        Ok(())
    })?;
    Ok(json!({"vertical": nv, "horizontal": nh}))
}

fn guides_from_shape(s: &mut Session, p: &Value) -> Result<Value> {
    let id = layer_param(s, p)?;
    let d = s.active().ok_or(EngineError::NoDocument)?;
    let l = d.doc.layer(id).ok_or(EngineError::NoLayer(id))?;
    let LayerContent::Shape(sh) = &l.content else { return Err(EngineError::Other("the layer is not a shape layer".into())) };
    let (x0, y0, x1, y1) = sh.path.control_bounds().ok_or(EngineError::Other("the shape has no path".into()))?;
    s.edit("New Guides From Shape", |doc, _| {
        for x in [x0, (x0 + x1) / 2.0, x1] {
            push_unique(&mut doc.guides.vertical, x);
        }
        for y in [y0, (y0 + y1) / 2.0, y1] {
            push_unique(&mut doc.guides.horizontal, y);
        }
        Ok(())
    })?;
    Ok(json!({"bounds": [x0, y0, x1, y1]}))
}

fn clear_canvas_guides(s: &mut Session) -> Result<Value> {
    let d = s.active().ok_or(EngineError::NoDocument)?;
    // Guides inside an artboard belong to it (View › Clear Selected Artboard Guides); the rest
    // are canvas guides. Without artboards every guide is a canvas guide.
    let boards: Vec<Rect> = d.doc.artboards().iter().map(|b| b.2.rect).collect();
    let in_x = move |x: f32| boards.iter().any(|r| f64::from(x) > f64::from(r.x0) && f64::from(x) < f64::from(r.x1));
    let boards_y: Vec<Rect> = d.doc.artboards().iter().map(|b| b.2.rect).collect();
    let in_y = move |y: f32| boards_y.iter().any(|r| f64::from(y) > f64::from(r.y0) && f64::from(y) < f64::from(r.y1));
    let n = d.doc.guides.vertical.iter().filter(|x| !in_x(**x)).count() + d.doc.guides.horizontal.iter().filter(|y| !in_y(**y)).count();
    if n == 0 {
        return Ok(json!({"cleared": 0}));
    }
    s.edit("Clear Canvas Guides", |doc, _| {
        doc.guides.vertical.retain(|x| in_x(*x));
        doc.guides.horizontal.retain(|y| in_y(*y));
        Ok(())
    })?;
    Ok(json!({"cleared": n}))
}

// Registry

pub fn specs() -> Vec<CommandSpec> {
    macro_rules! spec {
        ($id:expr, $label:expr, $menu:expr, $sc:expr, $params:expr, $enabled:expr, $run:expr) => {
            CommandSpec { id: $id, label: $label, menu: $menu, shortcut: $sc, params: $params, enabled: $enabled, journal: true, run: $run }
        };
    }
    vec![
        spec!("file.closeAll", "Close All", &["File"], Some("Cmd+Alt+W"), "{}", has_doc, |s, p| close_all(s, p)),
        spec!(
            "file.closeOthers",
            "Close Others",
            &["File"],
            Some("Cmd+Alt+P"),
            r##"{"document":index? (the one to keep; default active)}"##,
            has_doc,
            close_others
        ),
        spec!("file.revert", "Revert", &["File"], Some("F12"), "{} (reloads the saved file as one undoable step)", can_revert, |s, _| revert(s)),
        spec!(
            "file.saveACopy",
            "Save a Copy…",
            &["File"],
            Some("Cmd+Alt+S"),
            r##"{"path":str (format from the extension),"quality":0..12? (JPEG),"layers":bool=true,"overwrite":bool=false (replace the document's own file),"tiffLayers":bool=false (TIFF: keep the layers; flat by default),"tiffCompression":"none|lzw|zip"? (TIFF: image compression; unset, zip),"tiffTransparency":bool? (TIFF: Save Transparency; off composites over white; unset, kept),"tiffPyramid":bool=false (TIFF: Save Image Pyramid, half-size copies after the image)}"##,
            native_doc,
            save_a_copy
        ),
        spec!(
            "file.openAs",
            "Open As…",
            &["File"],
            Some("Cmd+Alt+Shift+O"),
            r##"{"path":str,"as":"psd|png|jpg|tiff|…"? (decode as this format)}"##,
            native,
            open_as
        ),
        spec!(
            "file.openAsSmartObject",
            "Open as Smart Object…",
            &["File"],
            None,
            r##"{"path":str} (opens the file as a new untitled document named "<file name without its last extension>-N" with the file's size, resolution, colour mode, bit depth and profile, holding one embedded smart object layer named after the file; Color Settings apply as on File › Open) → {document, documentId, name, layer, warnings, color}"##,
            native,
            open_as_smart_object
        ),
        spec!(
            "file.placeEmbedded",
            "Place Embedded…",
            &["File"],
            None,
            r##"{"path":str,"scale":%? (default: fit when larger than the canvas),"fit":bool=true,"center":[x,y]?}"##,
            native_doc,
            |s, p| place(s, p, false)
        ),
        spec!("file.placeLinked", "Place Linked…", &["File"], None, r##"{"path":str,"scale":%?,"fit":bool=true,"center":[x,y]?}"##, native_doc, |s, p| place(
            s, p, true
        )),
        spec!(
            "file.fileInfo",
            "File Info…",
            &["File"],
            Some("Cmd+Alt+Shift+I"),
            r##"{"title":str?,"author":str?,"authorTitle":str?,"description":str?,"keywords":[str]|"a; b"?,"copyright":str?,"copyrightStatus":"unknown|copyrighted|publicDomain"?,"copyrightUrl":str?} (no keys: read)"##,
            has_doc,
            file_info
        ),
        spec!(
            "file.automate.fitImage",
            "Fit Image…",
            &["File", "Automate"],
            None,
            r##"{"width":px,"height":px,"dontEnlarge":bool=false,"resample":"bicubic|bilinear|nearest|lanczos|preserveDetails"="bicubic"}"##,
            has_doc,
            fit_image
        ),
        spec!(
            "file.automate.conditionalModeChange",
            "Conditional Mode Change…",
            &["File", "Automate"],
            None,
            r##"{"from":["rgb","grayscale","cmyk","lab","indexed","bitmap",…]|"any"="any","to":"rgb|grayscale|cmyk|lab"}"##,
            has_doc,
            conditional_mode_change
        ),
        spec!(
            "file.automate.batch",
            "Batch…",
            &["File", "Automate"],
            None,
            r##"{"steps":[[commandId,params]|{"command":id,"params":{}}…] (a recorded action; Save, Save As and Save a Copy mark the output document; recorded save paths are ignored),"source":"folder|open"="folder" (open: the steps run on every open document; "input" is ignored, "output" optional: a copy of each is saved there, else they just stay changed),"input":folder|[paths],"includeSubfolders":bool=false (the output mirrors the subfolders),"output":folder,"format":"same|png|jpg|psd|tiff|…"="same","naming":"{name}.{ext}"? (template: {name} {NAME} {Name} {serial} {serial:2..4} {letter} {LETTER} {date:mmddyy|mmdd|yyyymmdd|yymmdd|yyddmm|ddmmyy} (UTC) {ext} {EXT}, other text literal),"startSerial":int=1,"stopOnError":bool=false (else every file is tried),"errorLog":path? (the errors, one per line),"quality":0..12?,"tiffLayers":bool=false,"tiffCompression":"none|lzw|zip"?,"tiffTransparency":bool?,"tiffPyramid":bool=false} → {files, errors, stopped?, skipped?, errorLog?, documents? (source open)} (runs as a job: progress per file, Cancel stops after the current one; up to 16 nested scripts/batches and 100000 input/step units per run, including nested actions; each input and action step counts once; an input whose output name was already written in the run goes to errors)"##,
            native,
            batch
        ),
        spec!(
            "file.scripts.imageProcessor",
            "Image Processor…",
            &["File", "Scripts"],
            None,
            r##"{"input":folder|[paths],"includeSubfolders":bool=false,"output":folder,"format":"jpg|png|psd|tiff|…"="jpg","naming":"{name}.{ext}"? (as file.automate.batch),"startSerial":int=1,"stopOnError":bool=false,"errorLog":path? (naming to errorLog: with format only),"quality":0..12=8,"tiffLayers":bool=false,"tiffCompression":"none|lzw|zip"?,"tiffTransparency":bool?,"tiffPyramid":bool=false,"width":px?,"height":px? (fit, never enlarge),"convertToSrgb":bool=false,"jpeg":{enabled?:bool=true,quality?:1..12=5,convertToSrgb?:bool=false,resize?:bool=false,width?:1..30000=1,height?:1..30000=1}|false?,"psd":{enabled?:bool=true,resize?:bool=false,width?:1..30000=1,height?:1..30000=1}|false?,"tiff":{enabled?:bool=true,lzw?:bool=false,resize?:bool=false,width?:1..30000=1,height?:1..30000=1}|false?} → {files, errors, stopped?, skipped?, errorLog?} (an input whose output name was already written in the run goes to errors; without format, supplying jpeg/psd/tiff writes each enabled one from every input with its own settings, the TIFF with layers; at least one must be enabled, and each error then names its format)"##,
            native,
            image_processor
        ),
        spec!(
            "file.scripts.loadFilesIntoStack",
            "Load Files into Stack…",
            &["File", "Scripts"],
            None,
            r##"{"paths":[str]|folder,"createSmartObject":bool=false} → new document with one layer per file (inside one smart object with createSmartObject). Photographic metadata comes from the bottom layer's source file"##,
            native,
            load_files_into_stack
        ),
        spec!("file.scripts.flattenAllLayerEffects", "Flatten All Layer Effects", &["File", "Scripts"], None, "{}", has_doc, |s, _| flatten_all_effects(s)),
        spec!(
            "file.scripts.flattenAllMasks",
            "Flatten All Masks",
            &["File", "Scripts"],
            None,
            "{} (pixel layers; masks on other layer kinds are left)",
            has_doc,
            |s, _| flatten_all_masks(s)
        ),
        spec!(
            "file.export.layersToFiles",
            "Layers to Files…",
            &["File", "Export"],
            None,
            r##"{"dir":folder,"format":"png|jpg|psd|tiff|…"="png","prefix":str=document name,"visibleOnly":bool=true,"quality":0..12?,"tiffLayers":bool=false,"tiffCompression":"none|lzw|zip"?,"tiffTransparency":bool?,"tiffPyramid":bool=false} → {files}"##,
            native_doc,
            layers_to_files
        ),
        spec!(
            "file.export.colorLookupTables",
            "Color Lookup Tables…",
            &["File", "Export"],
            None,
            r##"{"path":str? (.cube; omit to return the text),"size":2..256=33,"title":str?}"##,
            has_adjustments,
            color_lookup_tables
        ),
        spec!(
            "view.newGuideLayout",
            "New Guide Layout…",
            &["View"],
            None,
            r##"{"columns":n=0,"width":px?,"gutter":px=0,"rows":n=0,"height":px?,"rowGutter":px=gutter,"margin":px|[top,left,bottom,right]=0,"centerColumns":bool=false,"clearExisting":bool=false}"##,
            has_doc,
            new_guide_layout
        ),
        spec!("view.newGuidesFromShape", "New Guides From Shape", &["View"], None, r##"{"layer":id?}"##, has_shape, guides_from_shape),
        spec!("view.clearCanvasGuides", "Clear Canvas Guides", &["View"], None, "{}", has_doc, |s, _| clear_canvas_guides(s)),
    ]
}

#[cfg(test)]
#[path = "file_cmds/tests.rs"]
mod tests;

#[cfg(test)]
#[path = "file_cmds/open_as_smart_object_tests.rs"]
mod open_as_smart_object_tests;

#[cfg(test)]
#[path = "file_cmds/place_resolution_tests.rs"]
mod place_resolution_tests;

#[cfg(test)]
#[path = "file_cmds/layers_to_files_groups_tests.rs"]
mod layers_to_files_groups_tests;

#[cfg(test)]
#[path = "file_cmds/layers_to_files_destination_tests.rs"]
mod layers_to_files_destination_tests;

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod file_worker_regressions {
    use super::*;
    #[test]
    fn svg_place_is_a_job_and_cancel_never_adds_layers() {
        let mut session = Session::new();
        session.execute("file.new", json!({"width":16,"height":16})).unwrap();
        let before = session.active().unwrap().doc.layer_count();
        let bytes = br#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><rect width="8" height="8" fill="red"/></svg>"#.to_vec();
        let job = start_place(&mut session, "art.svg", crate::jobs::OpenSource::Bytes(Arc::new(bytes)), None, json!({})).unwrap();
        let crate::jobs::Started::Job(job) = job else { panic!("Place must run off the caller thread") };
        assert_eq!(session.active().unwrap().doc.layer_count(), before);
        assert!(session.cancel_job(job));
        session.poll_jobs();
        assert_eq!(session.active().unwrap().doc.layer_count(), before);
    }
    #[test]
    fn synchronous_place_is_one_undo_step() {
        let mut session = Session::new();
        session.execute("file.new", json!({"width":16,"height":16})).unwrap();
        let before = session.active().unwrap().doc.layer_count();
        let bytes = br#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><rect width="8" height="8" fill="red"/></svg>"#.to_vec();
        place_bytes(&mut session, "art.svg", bytes, None, &json!({})).unwrap();
        assert!(session.active().unwrap().doc.layer_count() > before);
        assert!(session.undo());
        assert_eq!(session.active().unwrap().doc.layer_count(), before);
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod extension_tests {
    #[test]
    fn engine_folder_expansion_uses_shared_registry() -> std::result::Result<(), Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(format!("engine-extension-registry-{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        for name in ["a.CRW", "b.QOI", "c.PSB", "d.pcraft", "unsupported.avif", "notes.txt"] {
            std::fs::write(dir.join(name), [])?;
        }
        let files = super::list_images(&dir.to_string_lossy())?;
        for (name, included) in [("a.CRW", true), ("b.QOI", true), ("c.PSB", true), ("d.pcraft", true), ("unsupported.avif", false), ("notes.txt", false)] {
            assert_eq!(files.iter().any(|f| f.ends_with(name)), included, "{name}");
        }
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod file_info_tests {
    use super::*;

    #[test]
    fn file_info_quality_sample() {
        let samples = [
            (
                r#"<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" xmlns:dc="http://purl.org/dc/elements/1.1/"><rdf:Description><dc:title>Simple</dc:title></rdf:Description></rdf:RDF>"#,
                "title",
                "Simple",
            ),
            (
                r#"<r:RDF xmlns:r="http://www.w3.org/1999/02/22-rdf-syntax-ns#" xmlns:d="http://purl.org/dc/elements/1.1/"><r:Description d:title="Aliased"/></r:RDF>"#,
                "title",
                "Aliased",
            ),
            (
                r#"<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" xmlns:dc="http://purl.org/dc/elements/1.1/"><rdf:Description><dc:title><rdf:Alt><rdf:li xml:lang="fr">Français</rdf:li><rdf:li xml:lang="x-default">Default</rdf:li></rdf:Alt></dc:title></rdf:Description></rdf:RDF>"#,
                "title",
                "Default",
            ),
            (
                r#"<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" xmlns:dc="http://purl.org/dc/elements/1.1/"><rdf:Description><dc:description><![CDATA[A & B]]></dc:description></rdf:Description></rdf:RDF>"#,
                "description",
                "A & B",
            ),
            (
                r#"<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" xmlns:dc="http://purl.org/dc/elements/1.1/"><rdf:Description dc:title="Copyright &#169;"/></rdf:RDF>"#,
                "title",
                "Copyright ©",
            ),
            (
                r#"<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" xmlns:xmpRights="http://ns.adobe.com/xap/1.0/rights/"><rdf:Description xmpRights:Marked="true"/></rdf:RDF>"#,
                "copyrightStatus",
                "copyrighted",
            ),
        ];
        let correct = samples.iter().filter(|(packet, key, want)| read_file_info(Some(packet)).get(key).and_then(Value::as_str) == Some(*want)).count();
        println!("File Info quality: {correct}/{} fields correct", samples.len());
        assert_eq!(correct, samples.len());
    }

    #[test]
    fn file_info_command_sample() {
        let mut session = Session::new();
        let doc = photocraft_doc::Document::new("Sample", photocraft_geom::Size::new(1, 1), ColorMode::Rgb, photocraft_color::SampleType::U8);
        session.add_document(doc, None);
        let sample = json!({"title":"A & B", "author":"Alice", "description":"Sample", "keywords":["one","two"], "copyright":"© Alice", "copyrightStatus":"copyrighted", "copyrightUrl":"https://example.test", "authorTitle":"Photographer"});
        session.execute("file.fileInfo", sample.clone()).unwrap();
        let start = std::time::Instant::now();
        for _ in 0..100 {
            assert_eq!(session.execute("file.fileInfo", json!({})).unwrap(), sample);
        }
        println!("File Info command read: {:.2} us/call (100 calls)", start.elapsed().as_secs_f64() * 1e4);
        let start = std::time::Instant::now();
        for i in 0..20 {
            session.execute("file.fileInfo", json!({"title":format!("Title {i}")})).unwrap();
        }
        println!("File Info command edit: {:.2} us/call (20 calls)", start.elapsed().as_secs_f64() * 5e4);
    }
    #[test]
    fn library_editor_file_info_roundtrip_and_history() {
        use lightcraft_meta::{Metadata, parse_xmp, write_xmp};
        let m = Metadata {
            title: Some("Library title".into()),
            artist: Some("Doe, Jane; Studio; Bob".into()),
            creators: vec!["Doe, Jane; Studio".into(), "Bob".into()],
            rating: Some(4),
            label: Some("Green".into()),
            hierarchical_keywords: vec!["Places|Mountain".into()],
            author_title: Some("Photographer".into()),
            keywords: vec!["clouds".into()],
            copyright: Some("© Doe, Jane; Studio".into()),
            copyright_marked: Some(true),
            copyright_url: Some("https://example.test/rights".into()),
            ..Default::default()
        };
        let old = write_xmp(&m, Some(r#"{"exposure":1.5}"#));
        let mut doc = photocraft_doc::Document::new("Interchange", photocraft_geom::Size::new(1, 1), ColorMode::Rgb, photocraft_color::SampleType::U8);
        let mut pixels = photocraft_raster::Surface::new(doc.pixel_format());
        pixels.write_region(doc.bounds(), &[0.2, 0.4, 0.6, 1.0]);
        doc.layers.push(photocraft_doc::Layer::new("Pixels", photocraft_doc::LayerContent::Raster(pixels)));
        doc.metadata.xmp = Some(old.clone());
        let mut session = Session::new();
        session.add_document(doc, None);
        let mut info = session.execute("file.fileInfo", json!({})).unwrap();
        assert_eq!(info["author"], "Doe, Jane; Studio; Bob");
        info["title"] = json!("Editor title & caption");
        info["description"] = json!("Editor description");
        session.execute("file.fileInfo", info).unwrap();
        let edited = session.active().unwrap().doc.metadata.xmp.clone().unwrap();
        let expected_info = read_file_info(Some(&edited));
        let back = parse_xmp(&edited).unwrap();
        assert_eq!(back.metadata.creators, m.creators);
        assert_eq!(back.metadata.rating, m.rating);
        assert_eq!(back.metadata.hierarchical_keywords, m.hierarchical_keywords);
        assert_eq!(back.lc_settings.as_deref(), Some(r#"{"exposure":1.5}"#));
        assert!(session.undo());
        assert_eq!(session.active().unwrap().doc.metadata.xmp.as_deref(), Some(old.as_str()));
        assert!(session.redo());
        for ext in ["psd", "tiff", "jpg"] {
            let bytes = photocraft_io::export(&session.active().unwrap().doc, ext, &photocraft_io::ExportOptions::default()).unwrap().bytes;
            let imported = photocraft_io::import(&format!("Interchange.{ext}"), &bytes).unwrap().document;
            assert_eq!(read_file_info(imported.metadata.xmp.as_deref()), expected_info, "all eight File Info fields: {ext}");
            let library = parse_xmp(imported.metadata.xmp.as_deref().unwrap()).unwrap();
            assert_eq!(library.metadata.title.as_deref(), Some("Editor title & caption"), "{ext}");
            assert_eq!(library.metadata.caption.as_deref(), Some("Editor description"), "{ext}");
            assert_eq!(library.metadata.creators, m.creators, "{ext}");
            assert_eq!(library.lc_settings, back.lc_settings, "{ext}");
        }
        let mut library = back.metadata;
        library.title = Some("Library edits again".into());
        let packet = write_xmp(&library, back.lc_settings.as_deref());
        session
            .edit("Library metadata", |doc, _| {
                doc.metadata.xmp = Some(packet);
                Ok(())
            })
            .unwrap();
        let editor = session.execute("file.fileInfo", json!({})).unwrap();
        assert_eq!(editor["title"], "Library edits again");
        assert_eq!(editor["authorTitle"], "Photographer");
    }

    #[test]
    fn file_info_command_rejects_malformed_xmp_without_mutation() {
        let old = "<rdf:RDF><rdf:Description><dc:title>bad</rdf:RDF>";
        let mut session = Session::new();
        let mut doc = photocraft_doc::Document::new("Bad XMP", photocraft_geom::Size::new(1, 1), ColorMode::Rgb, photocraft_color::SampleType::U8);
        doc.metadata.xmp = Some(old.into());
        session.add_document(doc, None);
        assert!(session.execute("file.fileInfo", json!({"title":"Replacement"})).is_err());
        assert_eq!(session.active().unwrap().doc.metadata.xmp.as_deref(), Some(old));
    }

    #[test]
    fn web_metadata_choices_preserve_rights_without_private_fields() {
        use crate::web_cmds::{WebMetadata, web_xmp};
        let m = lightcraft_meta::Metadata {
            artist: Some("A; B; C".into()),
            creators: vec!["A; B".into(), "C".into()],
            copyright: Some("© Test".into()),
            copyright_marked: Some(false),
            title: Some("Private title".into()),
            gps: Some(lightcraft_meta::Gps { latitude: 12.0, longitude: 34.0, altitude: None }),
            ..Default::default()
        };
        let mut doc = photocraft_doc::Document::new("Web", photocraft_geom::Size::new(1, 1), ColorMode::Rgb, photocraft_color::SampleType::U8);
        doc.metadata.xmp = Some(lightcraft_meta::write_xmp(&m, Some("private")));
        assert!(web_xmp(&doc, WebMetadata::None).is_none());
        assert_eq!(web_xmp(&doc, WebMetadata::All), doc.metadata.xmp);
        for choice in [WebMetadata::Copyright, WebMetadata::CopyrightAndContact] {
            let packet = web_xmp(&doc, choice).unwrap();
            let back = lightcraft_meta::parse_xmp(&packet).unwrap();
            assert_eq!(back.metadata.copyright_marked, Some(false));
            assert!(back.metadata.gps.is_none() && back.metadata.title.is_none() && back.lc_settings.is_none());
            if choice == WebMetadata::CopyrightAndContact {
                assert_eq!(back.metadata.creators, m.creators);
            } else {
                assert!(back.metadata.artist.is_none());
            }
        }
    }
}
