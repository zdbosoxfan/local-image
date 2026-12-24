//! Filter › Lens Correction, Filter › Adaptive Wide Angle, Filter › Camera Raw Filter and
//! File › Automate › Lens Correction (the batch twin).
//!
//! The three filters act on the active pixel layer (inside the selection) or, on a smart
//! object, record a smart filter whose params are fully resolved (EXIF-derived values are
//! written into them), so re-rendering is deterministic. Algorithms: [`photocraft_algo::lens`],
//! [`photocraft_algo::wideangle`], [`photocraft_io::develop_filter`].
//!
//! Lens Correction's `"profile": "auto"` is the Library's lens database: the document's EXIF
//! camera, lens and focal length looked up and corrected exactly as Develop's lensfun profile
//! ([`develop_filter::LensProfile`]), on the camera's whole frame; Photoshop's manual terms
//! follow in the same resample. Without a known lens it falls back to the generic profile. The
//! resolved lens is stored as `"profile": "database"` with `"lensProfile"`.

use photocraft_algo::camera_raw::CameraRaw;
use photocraft_algo::exif;
use photocraft_algo::lens::{self, EdgeMode, LensCorrection};
use photocraft_algo::transform::Interp;
use photocraft_algo::wideangle::{self, WideAngle};
use photocraft_color::ColorMode;
use photocraft_doc::{Document, LayerContent, LayerId, SmartFilter};
use photocraft_geom::Rect;
use photocraft_io::develop_filter::{self, LensProfile};
use photocraft_raster::Surface;
use serde_json::{Value, json};

use crate::commands::CommandSpec;
use crate::photo_cmds::Stopwatch;
use crate::{EngineError, Result, Session};

pub const LENS: &str = "filter.lensCorrection";
pub const WIDE: &str = "filter.adaptiveWideAngle";
pub const RAW: &str = "filter.cameraRaw";
pub const LENS_BATCH: &str = "file.automate.lensCorrection";

fn bad(cmd: &str, msg: impl Into<String>) -> EngineError {
    EngineError::BadParams { cmd: cmd.into(), msg: msg.into() }
}

fn num(p: &Value, k: &str, d: f64) -> f64 {
    p.get(k).and_then(Value::as_f64).filter(|v| v.is_finite()).unwrap_or(d)
}

fn flag(p: &Value, k: &str, d: bool) -> bool {
    p.get(k).and_then(Value::as_bool).unwrap_or(d)
}

// Params

/// Lens Correction settings from params; `exif` resolves `"profile":"auto"`.
pub fn lens_params(cmd: &str, p: &Value, frame: Rect, info: Option<&exif::CameraInfo>) -> Result<LensCorrection> {
    let mut lc = LensCorrection {
        correct_distortion: flag(p, "correctDistortion", true),
        correct_vignette: flag(p, "correctVignette", true),
        correct_ca: flag(p, "correctCA", true),
        distortion: num(p, "distortion", 0.0).clamp(-100.0, 100.0),
        red_cyan: num(p, "redCyan", 0.0).clamp(-100.0, 100.0),
        blue_yellow: num(p, "blueYellow", 0.0).clamp(-100.0, 100.0),
        vignette_amount: num(p, "vignetteAmount", 0.0).clamp(-100.0, 100.0),
        vignette_midpoint: num(p, "vignetteMidpoint", 50.0).clamp(0.0, 100.0),
        vertical: num(p, "vertical", 0.0).clamp(-100.0, 100.0),
        horizontal: num(p, "horizontal", 0.0).clamp(-100.0, 100.0),
        angle: num(p, "angle", 0.0),
        scale: num(p, "scale", 100.0).clamp(50.0, 150.0),
        ..Default::default()
    };
    lc.edge = match p.get("edge").and_then(Value::as_str).unwrap_or("transparency") {
        "transparency" => EdgeMode::Transparency,
        "edgeExtension" | "extension" => EdgeMode::Extension,
        "black" => EdgeMode::Color([0.0, 0.0, 0.0, 1.0]),
        "white" => EdgeMode::Color([1.0, 1.0, 1.0, 1.0]),
        "background" | "color" => EdgeMode::Color(crate::commands::color_param(cmd, p, "edgeColor", [0.0, 0.0, 0.0, 1.0])?),
        other => return Err(bad(cmd, format!("unknown edge `{other}` (transparency|edgeExtension|black|white|color)"))),
    };
    let focal = num(p, "focalLength", 0.0);
    lc.profile = match p.get("profile").and_then(Value::as_str).unwrap_or("none") {
        "none" | "" => None,
        "generic" => Some(lens::generic_profile(if focal > 0.0 { focal } else { 50.0 })),
        "auto" => info.and_then(|i| i.focal_length_35mm.or(i.focal_length)).or((focal > 0.0).then_some(focal)).map(lens::generic_profile),
        // The lens database's profile is a separate stage (see `lens_setup`).
        "database" => None,
        other => return Err(bad(cmd, format!("unknown profile `{other}` (none|auto|generic|database)"))),
    };
    if let Some(Value::Array(line)) = p.get("straighten") {
        let pt = |v: &Value| -> Option<[f64; 2]> { Some([v.get(0)?.as_f64()?, v.get(1)?.as_f64()?]) };
        let (Some(a), Some(b)) = (line.first().and_then(pt), line.get(1).and_then(pt)) else {
            return Err(bad(cmd, "`straighten` is [[x0,y0],[x1,y1]]"));
        };
        lc.angle += lens::straighten_angle(a, b);
    }
    if flag(p, "autoScale", false) {
        lc.scale = lens::auto_scale(&lc, frame);
    }
    Ok(lc)
}

/// Filter › Lens Correction resolved: Photoshop's manual terms ([`LensCorrection`], its own
/// profile only the generic fallback) and the lens database's profile when the lens is known.
#[derive(Clone, Debug, PartialEq)]
pub struct LensSetup {
    pub manual: LensCorrection,
    pub database: Option<LensProfile>,
}

/// [`lens_params`] with the lens-database stage: `"profile": "auto"` looks the document's
/// `exif` up (whole camera frame only, see [`LensProfile::from_exif`]); `"database"` reads the
/// stored `"lensProfile"`. Auto Scale then covers the frame through both stages.
pub fn lens_setup(cmd: &str, p: &Value, frame: Rect, info: Option<&exif::CameraInfo>, exif: Option<&[u8]>) -> Result<LensSetup> {
    let database = match p.get("profile").and_then(Value::as_str) {
        Some("auto") => exif.and_then(|e| LensProfile::from_exif(e, frame.width(), frame.height())),
        Some("database") => Some(LensProfile::from_json(p.get("lensProfile").unwrap_or(&Value::Null)).map_err(|e| bad(cmd, e))?),
        _ => None,
    };
    let Some(database) = database else {
        return Ok(LensSetup { manual: lens_params(cmd, p, frame, info)?, database: None });
    };
    let mut q = p.clone();
    if let Value::Object(m) = &mut q {
        m.insert("profile".into(), json!("none"));
        m.remove("autoScale");
    }
    let mut manual = lens_params(cmd, &q, frame, info)?;
    if flag(p, "autoScale", false) {
        manual.scale = develop_filter::lens_auto_scale(&manual, frame, Some(&database));
    }
    Ok(LensSetup { manual, database: Some(database) })
}

/// Renders a resolved Lens Correction over `canvas` through the Develop bridge
/// ([`develop_filter::lens_correction_surface`]; the document's RGB `profile`).
pub fn lens_surface(surf: &Surface, canvas: Rect, setup: &LensSetup, profile: &photocraft_cms::Profile) -> Result<Surface> {
    develop_filter::lens_correction_surface(surf, canvas, &setup.manual, setup.database.as_ref(), profile).map_err(EngineError::Other)
}

/// Writes the resolved profile / angle / scale back into the params (for smart filters).
fn resolved_lens_params(p: &Value, setup: &LensSetup) -> Value {
    let lc = &setup.manual;
    let mut q = p.clone();
    if let Value::Object(m) = &mut q {
        m.remove("straighten");
        m.remove("autoScale");
        m.remove("layer");
        m.insert("angle".into(), json!(lc.angle));
        m.insert("scale".into(), json!(lc.scale));
        if let Some(db) = &setup.database {
            m.insert("profile".into(), json!("database"));
            m.insert("lensProfile".into(), db.to_json());
            return q;
        }
        m.remove("lensProfile");
        match &lc.profile {
            Some(pr) => {
                m.insert("profile".into(), json!("generic"));
                let f = pr.name.trim_start_matches("Generic Lens (").split(' ').next().and_then(|v| v.parse::<f64>().ok()).unwrap_or(50.0);
                m.insert("focalLength".into(), json!(f));
            }
            None => {
                m.insert("profile".into(), json!("none"));
            }
        }
    }
    q
}

/// Adaptive Wide Angle settings; a zero focal length is taken from EXIF when present.
pub fn wide_params(cmd: &str, p: &Value, info: Option<&exif::CameraInfo>) -> Result<WideAngle> {
    let mut wa: WideAngle = serde_json::from_value(p.clone())
        .map_err(|e| bad(cmd, format!("bad params: {e} (constraints: [{{\"a\":[x,y],\"b\":[x,y],\"orientation\":\"free|horizontal|vertical\"}}])")))?;
    if wa.constraints.iter().any(|c| c.a.iter().chain(&c.b).any(|v| !v.is_finite())) {
        return Err(bad(cmd, "constraint points must be finite"));
    }
    wa.scale = wa.scale.clamp(50.0, 150.0);
    wa.crop_factor = wa.crop_factor.clamp(0.1, 10.0);
    if wa.focal_length <= 0.0
        && let Some(i) = info
    {
        if let Some(f) = i.focal_length {
            wa.focal_length = f;
            if let Some(f35) = i.focal_length_35mm {
                wa.crop_factor = (f35 / f).clamp(0.1, 10.0);
            }
        } else if let Some(f35) = i.focal_length_35mm {
            wa.focal_length = f35;
            wa.crop_factor = 1.0;
        }
    }
    Ok(wa)
}

/// Camera Raw settings (ACR names in camelCase).
pub fn raw_params(cmd: &str, p: &Value) -> Result<CameraRaw> {
    let mut q = p.clone();
    if let Value::Object(m) = &mut q {
        m.remove("layer");
    }
    let mut cr: CameraRaw = serde_json::from_value(q).map_err(|e| bad(cmd, format!("bad params: {e}")))?;
    // The noise stages turn these straight into a guided-filter radius and a
    // blur sigma, so an out-of-range value means unbounded work. Clamp to the
    // documented 0..100 (part of #707).
    cr.noise_luminance = cr.noise_luminance.clamp(0.0, 100.0);
    cr.noise_luminance_detail = cr.noise_luminance_detail.clamp(0.0, 100.0);
    cr.noise_color = cr.noise_color.clamp(0.0, 100.0);
    cr.noise_color_detail = cr.noise_color_detail.clamp(0.0, 100.0);
    Ok(cr)
}

// Pixels

/// The shared Develop engine, with the same RGB profile used by preview and commit.
pub fn camera_raw_surface_in(surf: &Surface, area: Rect, p: &CameraRaw, profile: &photocraft_cms::Profile) -> Result<Surface> {
    photocraft_io::develop_filter::camera_raw_surface(surf, area, p, profile).map_err(EngineError::Other)
}

/// Mixes `new` over `old` by the selection's coverage.
pub(crate) fn mix_by_selection(old: &Surface, new: &Surface, sel: &Surface) -> Surface {
    let area = old.content_bounds().union(&new.content_bounds());
    let fmt = new.format();
    let old = if old.format() == fmt { old.clone() } else { old.convert(fmt) };
    let mut out = new.clone();
    if area.is_empty() {
        return out;
    }
    let n = fmt.channels();
    let (o, w) = (old.read_region(area), new.read_region(area));
    let aw = area.width() as usize;
    let mut r = vec![0.0f32; o.len()];
    for (i, ((op, np), rp)) in o.chunks_exact(n).zip(w.chunks_exact(n)).zip(r.chunks_exact_mut(n)).enumerate() {
        let k = sel.sample_channel(area.x0 + (i % aw) as i32, area.y0 + (i / aw) as i32, 0).clamp(0.0, 1.0);
        if !fmt.alpha {
            for c in 0..n {
                rp[c] = op[c] + (np[c] - op[c]) * k;
            }
            continue;
        }
        let a = n - 1;
        let oa = op[a] + (np[a] - op[a]) * k;
        rp[a] = oa;
        for c in 0..a {
            let pm = op[c] * op[a] + (np[c] * np[a] - op[c] * op[a]) * k;
            rp[c] = if oa > 0.0 { pm / oa } else { 0.0 };
        }
    }
    out.write_region(area, &r);
    out.prune();
    out
}

/// Smart-filter hook: re-applies a stored filter of this module (`Ok(None)` for other ids).
pub fn apply_to_surface(id: &str, params: &Value, surf: &Surface, canvas: Rect) -> Result<Option<Surface>> {
    apply_to_surface_in(id, params, surf, canvas, None)
}

/// Smart-filter adapter with the document's RGB profile (`None` = sRGB). Stored params that no
/// longer parse are an `Err`, so the filter is not silently dropped from the render.
pub fn apply_to_surface_in(id: &str, params: &Value, surf: &Surface, canvas: Rect, profile: Option<&photocraft_cms::Profile>) -> Result<Option<Surface>> {
    let profile = profile.unwrap_or_else(|| photocraft_cms::Builtin::Srgb.profile());
    let out = match id {
        LENS => lens_surface(surf, canvas, &lens_setup(id, params, canvas, None, None)?, profile)?,
        WIDE => wideangle::apply(surf, canvas, &wide_params(id, params, None)?, Interp::Bicubic),
        RAW => camera_raw_surface_in(surf, canvas.union(&surf.content_bounds()), &raw_params(id, params)?, profile)?,
        _ => return Ok(None),
    };
    Ok(Some(out))
}

// Commands

pub(crate) fn target(s: &Session, p: &Value) -> Result<LayerId> {
    match p.get("layer").and_then(Value::as_u64) {
        Some(v) => Ok(LayerId(v)),
        None => s.active().and_then(|d| d.active_layer).ok_or(EngineError::Other("no active layer".into())),
    }
}

fn camera_info(doc: &Document) -> Option<exif::CameraInfo> {
    doc.metadata.exif.as_ref().map(|e| exif::read(e))
}

fn filterable(s: &Session) -> std::result::Result<(), String> {
    let d = s.active().ok_or("no document open")?;
    let id = d.active_layer.ok_or("no active layer")?;
    match &d.doc.layer(id).ok_or("no active layer")?.content {
        LayerContent::Raster(_) => Ok(()),
        LayerContent::Smart(sm) if sm.cache.is_some() => Ok(()),
        other => Err(format!("filters need a pixel layer (active layer is a {} layer)", other.kind_name())),
    }
}

pub(crate) fn raw_enabled(s: &Session) -> std::result::Result<(), String> {
    filterable(s)?;
    let d = s.active().ok_or("no document open")?;
    match d.doc.mode {
        ColorMode::Rgb | ColorMode::Grayscale => Ok(()),
        m => Err(format!("Camera Raw Filter needs an RGB or Grayscale document (this one is {m:?})")),
    }
}

/// What a filter on layer `id` refuses before its job starts: a missing layer, locked pixels, a
/// layer that is neither pixels nor a smart object (a smart object takes a smart filter instead).
pub(crate) fn check_target(doc: &Document, id: LayerId, label: &str) -> Result<()> {
    let l = doc.layer(id).ok_or(EngineError::NoLayer(id))?;
    if matches!(l.content, LayerContent::Smart(_)) {
        return Ok(());
    }
    let locks = doc.effective_locks(id);
    if locks.all || locks.pixels {
        return Err(EngineError::Other(format!("layer \"{}\" is locked", l.name)));
    }
    if matches!(l.content, LayerContent::Raster(_)) { Ok(()) } else { Err(EngineError::Other(format!("{label} needs a pixel layer"))) }
}

/// Runs `f` on the target layer (pixel layer edited in place inside the selection; smart object
/// gets a smart filter with `stored` params), as a background job when started with
/// [`Session::start`]. `finish` makes the command's result from the target layer and the
/// milliseconds the filter took.
fn run_filter(
    s: &mut Session,
    cmd: &'static str,
    label: &'static str,
    mut stored: Value,
    float_bg: bool,
    f: impl FnOnce(&Surface, Rect) -> Result<Surface> + Send + 'static,
    finish: impl FnOnce(LayerId, f64) -> Value + Send + 'static,
) -> Result<Value> {
    let id = target(s, &stored)?;
    if let Value::Object(m) = &mut stored {
        m.remove("layer");
    }
    check_target(&s.active().ok_or(EngineError::NoDocument)?.doc, id, label)?;
    crate::jobs::edit_job(
        s,
        label,
        move |doc, _, ctx| {
            ctx.check()?;
            ctx.report(0.0, label);
            let t0 = Stopwatch::start();
            let canvas = doc.bounds();
            let selection = doc.selection.clone();
            let l = doc.layer_mut(id).ok_or(EngineError::NoLayer(id))?;
            if let LayerContent::Smart(_) = l.content {
                let sf = SmartFilter { command: cmd.to_string(), params: stored, blend: photocraft_color::BlendMode::Normal, opacity: 1.0, visible: true };
                crate::smart_cmds::add_smart_filter(doc, id, sf, selection.as_ref())?;
                return Ok(t0.ms());
            }
            // A Background layer gains transparency when the edge mode exposes it (as in Photoshop).
            if float_bg && l.locks.position && l.name == "Background" {
                l.locks.position = false;
                l.locks.transparency = false;
                l.name = "Layer 0".into();
            }
            let LayerContent::Raster(surf) = &mut l.content else {
                return Err(EngineError::Other(format!("{label} needs a pixel layer")));
            };
            let out = f(surf, canvas)?;
            // The filters themselves take no cancel.
            ctx.check()?;
            *surf = match &selection {
                Some(sel) => mix_by_selection(surf, &out, sel),
                None => out,
            };
            Ok(t0.ms())
        },
        move |ms| finish(id, ms),
    )
}

fn lens_correction(s: &mut Session, p: &Value) -> Result<Value> {
    let st = s.active().ok_or(EngineError::NoDocument)?;
    let frame = st.doc.bounds();
    let info = camera_info(&st.doc);
    let recorded = crate::linear_light::stored_filter(&st.doc, LENS, p.clone());
    let setup = lens_setup(LENS, &recorded, frame, info.as_ref(), st.doc.metadata.exif.as_deref().map(Vec::as_slice))?;
    let profile = crate::color_cmds::composite_profile(&st.doc);
    let lc = &setup.manual;
    let (stored, resolved) = (resolved_lens_params(&recorded, &setup), resolved_lens_params(p, &setup));
    let name = setup.database.as_ref().map(LensProfile::label).or_else(|| lc.profile.as_ref().map(|p| p.name.clone()));
    let (database, angle, scale, float_bg) = (setup.database.is_some(), lc.angle, lc.scale, matches!(lc.edge, EdgeMode::Transparency));
    run_filter(
        s,
        LENS,
        "Lens Correction",
        stored,
        float_bg,
        move |surf, canvas| lens_surface(surf, canvas, &setup, &profile),
        move |id, ms| json!({"layer": id.0, "profile": name, "lensDatabase": database, "angle": angle, "scale": scale, "params": resolved, "ms": ms}),
    )
}

fn adaptive_wide_angle(s: &mut Session, p: &Value) -> Result<Value> {
    let st = s.active().ok_or(EngineError::NoDocument)?;
    let frame = st.doc.bounds();
    let info = camera_info(&st.doc);
    let wa = wide_params(WIDE, p, info.as_ref())?;
    let t0 = Stopwatch::start();
    let mesh = wideangle::solve(&wa, frame);
    let solve_ms = t0.ms();
    let cam = wideangle::Camera::new(&wa, frame);
    let params = serde_json::to_value(&wa).unwrap_or(Value::Null);
    let mut stored = params.clone();
    if let Some(l) = p.get("layer") {
        stored["layer"] = l.clone();
    }
    let interp = Interp::parse(p.get("interpolation").and_then(Value::as_str).unwrap_or("bicubic")).map_err(|e| bad(WIDE, e))?;
    let model = match cam.model {
        wideangle::WideModel::Fisheye => "fisheye",
        wideangle::WideModel::Perspective => "perspective",
        wideangle::WideModel::FullSpherical => "fullSpherical",
        wideangle::WideModel::Auto => "auto",
    };
    let (constraints, curves, residual) = (wa.constraints.len(), mesh.curves.clone(), mesh.residual);
    run_filter(
        s,
        WIDE,
        "Adaptive Wide Angle",
        stored,
        true,
        move |surf, canvas| {
            let tris = mesh.triangles();
            Ok(if canvas == frame {
                photocraft_algo::warp::warp_triangles(surf, canvas, &mesh.verts, &tris, interp)
            } else {
                wideangle::apply(surf, canvas, &wa, interp)
            })
        },
        move |id, ms| {
            json!({
                "layer": id.0,
                "model": model,
                "focalPx": cam.f,
                "constraints": constraints,
                "curves": curves,
                "residual": residual,
                "params": params,
                "ms": solve_ms + ms,
            })
        },
    )
}

fn camera_raw_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    let cr = raw_params(RAW, p)?;
    // New settings are strict; stored Smart Filters re-apply through the lenient `raw_params`.
    cr.validate().map_err(|e| bad(RAW, e))?;
    let profile = crate::color_cmds::composite_profile(&s.active().ok_or(EngineError::NoDocument)?.doc);
    let identity = cr.is_identity();
    run_filter(
        s,
        RAW,
        "Camera Raw Filter",
        p.clone(),
        false,
        move |surf, canvas| camera_raw_surface_in(surf, canvas.union(&surf.content_bounds()), &cr, &profile),
        move |id, ms| json!({"layer": id.0, "identity": identity, "ms": ms}),
    )
}

fn lens_batch(_s: &mut Session, p: &Value) -> Result<Value> {
    let inputs = crate::file_cmds::batch_inputs(p, LENS_BATCH)?;
    let output = crate::file_cmds::str_param(p, "output", LENS_BATCH)?.to_string();
    let format = p.get("format").and_then(Value::as_str).unwrap_or("same").to_string();
    let mut params = p.clone();
    if let Value::Object(m) = &mut params {
        for k in ["input", "files", "includeSubfolders", "output", "format", "naming", "startSerial", "stopOnError", "errorLog", "quality"] {
            m.remove(k);
        }
        // Batch default: the EXIF-driven profile, as Photoshop's dialog suggests.
        m.entry("profile").or_insert(json!("auto"));
    }
    let options = crate::batch::Options::from_params(p, LENS_BATCH)?;
    crate::file_cmds::process_files(&inputs, &output, &format, crate::file_cmds::SaveOpts::from_params(p, LENS_BATCH)?, &options, None, &|scratch, _| {
        if scratch.active().is_some_and(|d| d.doc.layers.len() > 1) {
            scratch.execute("layer.flattenImage", json!({}))?;
        }
        scratch.execute(LENS, params.clone())?;
        Ok(false)
    })
}

const LENS_DOC: &str = r##"{"profile":"none|auto|generic","lensProfile":{"lens":{"maker","model"},"camera":{"maker","model"}?,"focal":mm,"aperture":f?}?,"focalLength":mm=0,"correctDistortion":bool=true,"correctVignette":bool=true,"correctCA":bool=true,"autoScale":bool=false,"distortion":-100..100=0,"redCyan":-100..100=0,"blueYellow":-100..100=0,"vignetteAmount":-100..100=0,"vignetteMidpoint":0..100=50,"vertical":-100..100=0,"horizontal":-100..100=0,"angle":-180..180=0,"scale":50..150=100,"edge":"transparency|edgeExtension|black|white","straighten":[[x,y],[x,y]]?}"##;

pub fn specs() -> Vec<CommandSpec> {
    vec![
        CommandSpec {
            id: LENS,
            label: "Lens Correction…",
            menu: &["Filter"],
            shortcut: Some("Cmd+Shift+R"),
            params: LENS_DOC,
            enabled: filterable,
            run: lens_correction,
            journal: true,
        },
        CommandSpec {
            id: WIDE,
            label: "Adaptive Wide Angle…",
            menu: &["Filter"],
            shortcut: Some("Cmd+Alt+Shift+A"),
            params: r##"{"model":"auto|fisheye|perspective|fullSpherical","focalLength":0..200=0,"cropFactor":0.1..10=1,"scale":50..150=100,"constraints":[{"a":[x,y],"b":[x,y],"orientation":"free|horizontal|vertical"}]}"##,
            enabled: filterable,
            run: adaptive_wide_angle,
            journal: true,
        },
        CommandSpec {
            // The original Camera Raw engine: kept for documents that use it (smart filters, the
            // control channel). Filter › Camera Raw Filter… is `filter.develop` now.
            id: RAW,
            label: "Camera Raw Filter (Legacy)…",
            menu: &[],
            shortcut: None,
            params: r##"{"temperature":-100..100=0,"tint":-100..100=0,"exposure":-5..5=0,"contrast":-100..100=0,"highlights":-100..100=0,"shadows":-100..100=0,"whites":-100..100=0,"blacks":-100..100=0,"texture":-100..100=0,"clarity":-100..100=0,"dehaze":-100..100=0,"vibrance":-100..100=0,"saturation":-100..100=0,"curveHighlights":-100..100=0,"curveLights":-100..100=0,"curveDarks":-100..100=0,"curveShadows":-100..100=0,"curveSplits":[25,50,75],"pointCurve":[[in,out]],"pointCurveRed":[[in,out]],"pointCurveGreen":[[in,out]],"pointCurveBlue":[[in,out]],"hslHue":[8],"hslSat":[8],"hslLum":[8],"gradeShadows":{"hue":deg,"sat":0..100,"lum":-100..100},"gradeMidtones":{},"gradeHighlights":{},"gradeGlobal":{},"gradeBlending":0..100=50,"gradeBalance":-100..100=0,"sharpenAmount":0..150=0,"sharpenRadius":0.5..3=1,"sharpenDetail":0..100=25,"sharpenMasking":0..100=0,"noiseLuminance":0..100=0,"noiseLuminanceDetail":0..100=50,"noiseColor":0..100=0,"noiseColorDetail":0..100=50,"grainAmount":0..100=0,"grainSize":0..100=25,"grainRoughness":0..100=50,"vignetteAmount":-100..100=0,"vignetteMidpoint":0..100=50,"vignetteRoundness":-100..100=0,"vignetteFeather":0..100=50,"vignetteHighlights":0..100=0,"vignetteStyle":"highlightPriority|colorPriority|paintOverlay","seed":u32=0}"##,
            enabled: raw_enabled,
            run: camera_raw_cmd,
            journal: true,
        },
        CommandSpec {
            id: LENS_BATCH,
            label: "Lens Correction…",
            menu: &["File", "Automate"],
            shortcut: None,
            params: r##"{"input":folder|[files],"output":folder,"format":"same|jpg|png|tif|psd","quality":0..12?, …Filter › Lens Correction params ("profile" defaults to "auto")}"##,
            enabled: crate::file_cmds::native,
            run: lens_batch,
            journal: true,
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(depth: u32) -> Session {
        let mut s = Session::new();
        s.execute("file.new", json!({"width": 120, "height": 80, "depth": depth})).unwrap();
        s.execute("layer.new.layer", json!({"name": "grid"})).unwrap();
        s.edit("grid", |doc, active| {
            let surf = doc.layer_mut(active.unwrap()).unwrap().surface_mut().unwrap();
            let fmt = surf.format();
            for y in 0..80 {
                for x in 0..120 {
                    let v = if x % 12 < 2 || y % 12 < 2 { 0.9 } else { 0.35 };
                    surf.write_pixel(x, y, &photocraft_raster::from_rgba(&fmt, [v, v * 0.9, v * 0.7, 1.0]));
                }
            }
            Ok(())
        })
        .unwrap();
        s
    }

    fn active_px(s: &Session, x: i32, y: i32) -> [f32; 4] {
        let d = s.active().unwrap();
        d.doc.layer(d.active_layer.unwrap()).unwrap().surface().unwrap().rgba(x, y)
    }

    #[test]
    fn lens_correction_runs_undoes_and_resolves_profiles() {
        for depth in [8, 16, 32] {
            let mut s = session(depth);
            assert!(s.is_enabled(LENS));
            let before = active_px(&s, 1, 1);
            let r = s.execute(LENS, json!({"distortion": -40, "vignetteAmount": -50})).unwrap();
            assert!(r["ms"].as_f64().is_some());
            let after = active_px(&s, 1, 1);
            assert!(after[3] < 0.5, "depth {depth}: corner cleared by transparency edge: {after:?}");
            s.undo();
            assert_eq!(active_px(&s, 1, 1), before);
        }
        // EXIF-driven auto profile.
        let mut s = session(8);
        s.edit("exif", |doc, _| {
            doc.metadata.exif =
                Some(std::sync::Arc::new(exif::build(&exif::CameraInfo { focal_length: Some(16.0), focal_length_35mm: Some(24.0), ..Default::default() })));
            Ok(())
        })
        .unwrap();
        let r = s.execute(LENS, json!({"profile": "auto", "autoScale": true, "edge": "edgeExtension"})).unwrap();
        assert_eq!(r["params"]["profile"], "generic");
        assert_eq!(r["params"]["focalLength"], 24.0);
        assert!(r["scale"].as_f64().unwrap() >= 100.0);
        let r = s.execute(LENS, json!({"straighten": [[0, 0], [100, 5]]})).unwrap();
        assert!((r["angle"].as_f64().unwrap() + 2.862).abs() < 0.01, "{r}");
        assert!(s.execute(LENS, json!({"edge": "rainbow"})).is_err());
        assert!(s.execute(LENS, json!({"profile": "zeiss"})).is_err());
    }

    #[test]
    fn lens_correction_as_smart_filter() {
        let mut s = session(8);
        s.execute("layer.smartObjects.convertToSmartObject", json!({})).unwrap();
        let r = s.execute(LENS, json!({"vignetteAmount": 80, "edge": "edgeExtension"})).unwrap();
        let d = s.active().unwrap();
        let l = d.doc.layer(LayerId(r["layer"].as_u64().unwrap())).unwrap();
        let LayerContent::Smart(sm) = &l.content else { panic!("smart") };
        assert_eq!(sm.smart_filters.len(), 1);
        assert_eq!(sm.smart_filters[0].command, LENS);
        let corner = active_px(&s, 3, 3);
        assert!(corner[0] > 0.4, "{corner:?}");
    }

    #[test]
    fn adaptive_wide_angle_straightens() {
        let mut s = session(8);
        let r = s
            .execute(WIDE, json!({"model": "fisheye", "focalLength": 10, "constraints": [{"a": [10, 15], "b": [110, 15], "orientation": "horizontal"}]}))
            .unwrap();
        assert_eq!(r["model"], "fisheye");
        assert!(r["residual"].as_f64().unwrap() < 2.0, "{r}");
        assert!(s.execute(WIDE, json!({"constraints": [{"a": [0, 0]}]})).is_err());
        // Smart filter re-render.
        let mut s = session(16);
        s.execute("layer.smartObjects.convertToSmartObject", json!({})).unwrap();
        s.execute(WIDE, json!({"model": "perspective", "scale": 90})).unwrap();
        assert!(active_px(&s, 1, 1)[3] < 0.5);
    }

    #[test]
    fn camera_raw_filter_on_layers_selection_and_smart_objects() {
        for depth in [8, 16, 32] {
            let mut s = session(depth);
            assert!(s.is_enabled(RAW));
            let before = active_px(&s, 60, 40);
            s.execute(RAW, json!({"exposure": 1.0, "vibrance": 30, "clarity": 20})).unwrap();
            let after = active_px(&s, 60, 40);
            assert!(after[1] > before[1] + 0.05, "depth {depth}: {before:?} → {after:?}");
            s.undo();
        }
        // Selection limits it.
        let mut s = session(8);
        s.execute("select.rect", json!({"x": 0, "y": 0, "width": 60, "height": 80})).unwrap();
        let inside_before = active_px(&s, 10, 40);
        let outside_before = active_px(&s, 100, 40);
        s.execute(RAW, json!({"exposure": -1.0})).unwrap();
        assert!(active_px(&s, 10, 40)[1] < inside_before[1]);
        assert_eq!(active_px(&s, 100, 40), outside_before);
        assert!(s.execute(RAW, json!({"exposure": "bright"})).is_err());
        let legacy_curve = json!([[0, 0], [60, 40], [60, 200], [255, 255]]);
        assert!(s.execute(RAW, json!({"pointCurve": legacy_curve})).is_err(), "new curves are validated");
        // A curve an older editor saved must still re-apply as a Smart Filter.
        let surf = s.active().unwrap().doc.layer(s.active().unwrap().active_layer.unwrap()).unwrap().surface().unwrap().clone();
        let stored = apply_to_surface(RAW, &json!({"pointCurve": legacy_curve, "exposure": 1.0}), &surf, Rect::new(0, 0, 120, 80));
        assert!(matches!(stored, Ok(Some(_))), "a stored legacy curve must not drop the whole filter");
        // Smart filter.
        let mut s = session(8);
        s.execute("layer.smartObjects.convertToSmartObject", json!({})).unwrap();
        s.execute(RAW, json!({"saturation": -100})).unwrap();
        let p = active_px(&s, 60, 40);
        assert!((p[0] - p[2]).abs() < 0.01, "{p:?}");
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn lens_correction_batch_over_files() {
        let dir = std::env::temp_dir().join(format!("pc-lens-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("in")).unwrap();
        let mut s = session(8);
        s.execute("layer.flattenImage", json!({})).unwrap();
        for k in 0..2 {
            let path = dir.join("in").join(format!("shot{k}.png"));
            crate::file_cmds::save_doc(&s.active().unwrap().doc, path.to_str().unwrap(), None).unwrap();
        }
        let r = s
            .execute(
                LENS_BATCH,
                json!({"input": dir.join("in").to_str().unwrap(), "output": dir.join("out").to_str().unwrap(), "vignetteAmount": 60, "edge": "edgeExtension"}),
            )
            .unwrap();
        assert_eq!(r["files"].as_array().unwrap().len(), 2, "{r}");
        assert!(r["errors"].as_array().unwrap().is_empty());
        assert!(dir.join("out").join("shot0.png").is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod smart_filter_tests {
    use super::*;
    use photocraft_color::{PixelFormat, SampleType};

    #[test]
    fn smart_filter_profile_and_depth_match_shared_commit() {
        // Both renders on one backend: tests elsewhere in this process make the GPU recover.
        let _cpu_only = photocraft_io::develop_filter::CpuOnlyScope::enter();
        let area = Rect::new(-3, 4, 21, 20);
        let cr = CameraRaw { exposure: 0.4, dehaze: 20.0, texture: 15.0, noise_color: 20.0, grain_amount: 30.0, seed: 27, ..Default::default() };
        let params = serde_json::to_value(&cr).unwrap();
        for sample in [SampleType::U8, SampleType::U16, SampleType::F32] {
            for mode in [ColorMode::Rgb, ColorMode::Grayscale] {
                let mut source = Surface::new(PixelFormat { mode, sample, alpha: true });
                let n = source.channels();
                let pixels: Vec<f32> = (0..24 * 16)
                    .flat_map(|i| {
                        let q = [0.2 + (i % 5) as f32 * 0.1, 0.3, 0.6, (i % 4) as f32 / 3.0];
                        photocraft_raster::from_rgba(&source.format(), q)
                    })
                    .collect();
                source.write_region(area, &pixels);
                for builtin in [photocraft_cms::Builtin::Srgb, photocraft_cms::Builtin::DisplayP3, photocraft_cms::Builtin::LinearSrgb] {
                    let profile = builtin.profile();
                    let expected = photocraft_io::develop_filter::camera_raw_surface(&source, area, &cr, profile).unwrap();
                    let filtered = crate::filters::apply_filter_to_surface_in(RAW, &params, &source, area, None, area, Some(profile)).unwrap().unwrap();
                    assert_eq!(filtered, expected, "{sample:?}/{mode:?}/{builtin:?}");
                    let original = source.read_region(area);
                    let result = filtered.read_region(area);
                    for (a, b) in original.chunks_exact(n).zip(result.chunks_exact(n)) {
                        assert_eq!(a[n - 1], b[n - 1]);
                    }
                }
            }
        }
    }

    #[test]
    fn unreadable_stored_params_fail_the_render_instead_of_skipping_the_filter() {
        let area = Rect::new(0, 0, 8, 8);
        let mut source = Surface::new(PixelFormat { mode: ColorMode::Rgb, sample: SampleType::U8, alpha: true });
        source.write_region(area, &[0.5; 8 * 8 * 4]);
        for (id, params) in [
            (LENS, json!({"edge": "mirror"})),
            (LENS, json!({"profile": "fisheye"})),
            (WIDE, json!({"constraints": [{"a": [0, 0]}]})),
            (RAW, json!({"exposure": "bright"})),
        ] {
            let r = crate::filters::apply_filter_to_surface_in(id, &params, &source, area, None, area, None);
            assert!(matches!(r, Err(EngineError::BadParams { .. })), "{id} {params}: {r:?}");
        }
    }
}

#[cfg(test)]
mod lens_database_tests {
    use super::*;

    const CAMERA: (&str, &str) = ("Canon", "Canon EOS 5D Mark II");
    const LENS_NAME: &str = "Canon EF 24-70mm f/2.8L USM";

    fn camera_exif(focal: f64, width: u32, height: u32) -> Vec<u8> {
        lightcraft_meta::write_exif(&lightcraft_meta::Metadata {
            make: Some(CAMERA.0.into()),
            model: Some(CAMERA.1.into()),
            lens_model: Some(LENS_NAME.into()),
            focal_length: Some(focal),
            f_number: Some(4.0),
            width: Some(width),
            height: Some(height),
            ..Default::default()
        })
    }

    #[test]
    fn lens_correction_command_stores_the_database_profile() {
        let mut s = Session::new();
        s.execute("file.new", json!({"width": 120, "height": 80, "depth": 16})).unwrap();
        s.execute("layer.new.layer", json!({"name": "photo"})).unwrap();
        s.edit("paint", |doc, active| {
            let surf = doc.layer_mut(active.unwrap()).unwrap().surface_mut().unwrap();
            let fmt = surf.format();
            for y in 0..80 {
                for x in 0..120 {
                    let v = if x % 12 < 2 || y % 12 < 2 { 0.9 } else { 0.35 };
                    surf.write_pixel(x, y, &photocraft_raster::from_rgba(&fmt, [v, v * 0.9, v * 0.7, 1.0]));
                }
            }
            // 70 mm: this zoom is pincushion there, so Auto Scale must enlarge.
            doc.metadata.exif = Some(std::sync::Arc::new(camera_exif(70.0, 6000, 4000)));
            Ok(())
        })
        .unwrap();
        let r = s.execute(LENS, json!({"profile": "auto", "autoScale": true, "edge": "edgeExtension"})).unwrap();
        assert_eq!(r["lensDatabase"], true, "{r}");
        assert_eq!(r["params"]["profile"], "database");
        assert!(r["profile"].as_str().unwrap().contains("24-70"), "{r}");
        assert!(r["scale"].as_f64().unwrap() > 100.0, "auto scale covers the barrel-corrected frame: {r}");
        let d = s.active().unwrap();
        let direct = d.doc.layer(d.active_layer.unwrap()).unwrap().surface().unwrap().clone();
        s.undo();
        // The stored params re-render identically without EXIF (smart filters).
        let d = s.active().unwrap();
        let before = d.doc.layer(d.active_layer.unwrap()).unwrap().surface().unwrap().clone();
        let canvas = Rect::new(0, 0, 120, 80);
        let profile = crate::color_cmds::composite_profile(&d.doc);
        let again = apply_to_surface_in(LENS, &r["params"], &before, canvas, Some(&profile)).unwrap().unwrap();
        assert_eq!(again.read_region(canvas), direct.read_region(canvas));
        // An unknown lens keeps the generic fallback; its Auto Scale leaves no half-transparent
        // corner either (border pixel centres now sample inside the frame).
        s.edit("exif", |doc, _| {
            doc.metadata.exif =
                Some(std::sync::Arc::new(exif::build(&exif::CameraInfo { lens: Some("Mystery 12mm".into()), focal_length: Some(12.0), ..Default::default() })));
            Ok(())
        })
        .unwrap();
        let r = s.execute(LENS, json!({"profile": "auto", "autoScale": true})).unwrap();
        assert_eq!(r["lensDatabase"], false, "{r}");
        assert_eq!(r["params"]["profile"], "generic");
        for (x, y) in [(0, 0), (119, 0), (0, 79), (119, 79)] {
            assert!(active_alpha(&s, x, y) > 0.999, "corner {x},{y}");
        }
    }

    fn active_alpha(s: &Session, x: i32, y: i32) -> f32 {
        let d = s.active().unwrap();
        d.doc.layer(d.active_layer.unwrap()).unwrap().surface().unwrap().rgba(x, y)[3]
    }
}
