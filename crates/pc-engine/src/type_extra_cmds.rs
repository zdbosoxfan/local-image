//! The Type menu: anti-aliasing, orientation, point ⇄ paragraph conversion, Create Work Path,
//! Convert to Shape, Rasterize, Warp Text, the OpenType toggles, Paste Lorem Ipsum, Update All
//! Text Layers, missing-font replacement and the default type styles.
//!
//! Everything edits the typed [`TextLayer`] model and re-renders through
//! `vector_integration::refresh_text` (plain, framed or on-path layout),
//! so the PSD `TySh` data (and with it warp, anti-aliasing and the OpenType flags) is regenerated
//! and the layer saves as editable text.

use photocraft_doc::text::{AntiAlias, FontFeature, Orientation, TextAlign, TextShape, TextWarp};
use photocraft_doc::vector::Path;
use photocraft_doc::{Affine, Document, Fill, Layer, LayerContent, LayerId, ShapeLayer, TextLayer};
use serde_json::{Value, json};

use crate::commands::{CommandSpec, check_layer_unlocked, layer_param};
use crate::type_cmds::{is_auto_named, layer_name, replace_text, style_paragraphs, style_range};
use crate::vector_integration::refresh_text;
use crate::{EngineError, Result, Session};

/// Photoshop's Paste Lorem Ipsum filler.
pub const LOREM_IPSUM: &str = "Lorem ipsum dolor sit amet, consectetur adipiscing elit, sed do eiusmod tempor incididunt ut labore et dolore magna aliqua. Ut enim ad minim veniam, quis nostrud exercitation ullamco laboris nisi ut aliquip ex ea commodo consequat. Duis aute irure dolor in reprehenderit in voluptate velit esse cillum dolore eu fugiat nulla pariatur. Excepteur sint occaecat cupidatat non proident, sunt in culpa qui officia deserunt mollit anim id est laborum.";

// Predicates

fn has_doc(s: &Session) -> std::result::Result<(), String> {
    s.active().map(|_| ()).ok_or_else(|| "no document open".into())
}

fn active_text(s: &Session) -> std::result::Result<&TextLayer, String> {
    let d = s.active().ok_or("no document open")?;
    match d.active_layer.and_then(|id| d.doc.layer(id)).map(|l| &l.content) {
        Some(LayerContent::Text(t)) => Ok(t),
        _ => Err("the active layer is not a type layer".into()),
    }
}

fn has_text(s: &Session) -> std::result::Result<(), String> {
    active_text(s).map(|_| ())
}

fn has_point_text(s: &Session) -> std::result::Result<(), String> {
    match active_text(s)?.shape {
        TextShape::Point => Ok(()),
        TextShape::Box { .. } => Err("the type layer is already paragraph text".into()),
    }
}

fn has_box_text(s: &Session) -> std::result::Result<(), String> {
    match active_text(s)?.shape {
        TextShape::Box { .. } => Ok(()),
        TextShape::Point => Err("the type layer is already point text".into()),
    }
}

fn any_text(s: &Session) -> std::result::Result<(), String> {
    let d = s.active().ok_or("no document open")?;
    if d.doc.walk().iter().any(|(_, _, l)| matches!(l.content, LayerContent::Text(_))) { Ok(()) } else { Err("the document has no type layers".into()) }
}

fn has_defaults(s: &Session) -> std::result::Result<(), String> {
    has_text(s)?;
    s.type_defaults.as_ref().map(|_| ()).ok_or_else(|| "no default type styles have been saved".into())
}

// Helpers

/// Edits a type layer as one history step and re-renders it.
fn with_text<R>(s: &mut Session, p: &Value, label: &str, f: impl FnOnce(&mut TextLayer, &Document) -> Result<R>) -> Result<R> {
    let id = layer_param(s, p)?;
    check_layer_unlocked(&s.active().ok_or(EngineError::NoDocument)?.doc, id, false)?;
    s.edit(label, |doc, _| {
        let snapshot = doc.clone();
        let l = doc.layer_mut(id).ok_or(EngineError::NoLayer(id))?;
        let auto_named = is_auto_named(l);
        let LayerContent::Text(t) = &mut l.content else {
            return Err(EngineError::Other(format!("layer {} is a {} layer, not a type layer", id.0, l.content.kind_name())));
        };
        let r = f(t, &snapshot)?;
        refresh_text(&snapshot, t, &l.vector)?;
        let name = auto_named.then(|| layer_name(&t.text));
        if let Some(n) = name {
            l.name = n;
        }
        Ok(r)
    })
}

fn layout(doc: &Document, t: &TextLayer) -> photocraft_text::TextLayout {
    photocraft_text::shared().lock().unwrap_or_else(|e| e.into_inner()).layout(t, doc.resolution_dpi)
}

/// `m ∘ translate(tx, ty)`.
fn then_translate(m: &Affine, tx: f64, ty: f64) -> Affine {
    let [a, b, c, d, e, f] = m.m;
    Affine { m: [a, b, c, d, a * tx + c * ty + e, b * tx + d * ty + f] }
}

fn first_align(t: &TextLayer) -> TextAlign {
    t.paragraph_runs().first().map(|p| p.style.align).unwrap_or_default()
}

fn char_index(text: &str, byte: usize) -> usize {
    text[..byte.min(text.len())].chars().count()
}

fn byte_index(text: &str, ci: usize) -> usize {
    text.char_indices().nth(ci).map_or(text.len(), |(b, _)| b)
}

// Anti-aliasing / orientation

pub fn aa_name(a: AntiAlias) -> &'static str {
    match a {
        AntiAlias::None => "none",
        AntiAlias::Sharp => "sharp",
        AntiAlias::Crisp => "crisp",
        AntiAlias::Strong => "strong",
        AntiAlias::Smooth => "smooth",
        AntiAlias::Windows => "windows",
        AntiAlias::WindowsLcd => "windowsLcd",
    }
}

fn set_aa(s: &mut Session, p: &Value, aa: AntiAlias) -> Result<Value> {
    with_text(s, p, "Anti-Alias", |t, _| {
        t.antialias = aa;
        Ok(())
    })?;
    Ok(json!({"antialias": aa_name(aa)}))
}

fn set_orientation(s: &mut Session, p: &Value, o: Orientation) -> Result<Value> {
    with_text(s, p, "Change Text Orientation", |t, _| {
        t.orientation = o;
        Ok(())
    })?;
    Ok(json!({"orientation": if o == Orientation::Vertical { "vertical" } else { "horizontal" }}))
}

// Point ⇄ paragraph

fn to_paragraph(s: &mut Session, p: &Value) -> Result<Value> {
    let r = with_text(s, p, "Convert to Paragraph Text", |t, doc| {
        let l = layout(doc, t);
        let size_px = t.char_runs().iter().map(|r| r.style.size_pt).fold(t.size_pt, f32::max) * doc.resolution_dpi / 72.0;
        let ps = t.paragraph_runs().first().map(|p| p.style.clone()).unwrap_or_default();
        let indents = (ps.start_indent_pt + ps.end_indent_pt).max(0.0) * doc.resolution_dpi / 72.0;
        if l.vertical {
            // Line space: u along the columns, v across them (first column centred on v = 0).
            let [u0, v0, u1, v1] = l.line_bounds().unwrap_or([0.0, -size_px / 2.0, size_px, size_px / 2.0]);
            let height = (u1 - u0).max(1.0) + indents + (size_px * 0.5).max(4.0);
            let width = (v1 - v0).max(1.0) + size_px * 0.5;
            let y = match ps.align {
                TextAlign::Center | TextAlign::JustifyCenter => -height / 2.0,
                TextAlign::Right | TextAlign::JustifyRight => -height,
                _ => 0.0,
            };
            // The box's right edge is the first column's right edge, so the columns stay put.
            let x = -v0 - width;
            t.shape = TextShape::Box { x: 0.0, y: 0.0, width, height };
            t.transform = then_translate(&t.transform, f64::from(x), f64::from(y));
            return Ok(json!([x, y, width, height]));
        }
        let [x0, y0, x1, y1] = l.bounds().unwrap_or([0.0, -t.size_pt, t.size_pt, 0.0]);
        // A little slack so no line re-wraps; the box keeps the text where it was.
        let width = (x1 - x0).max(1.0) + indents + (size_px * 0.5).max(4.0);
        let height = (y1 - y0).max(1.0) + size_px * 0.5;
        let x = match ps.align {
            TextAlign::Center | TextAlign::JustifyCenter => -width / 2.0,
            TextAlign::Right | TextAlign::JustifyRight => -width,
            _ => 0.0,
        };
        let mut probe = t.clone();
        probe.shape = TextShape::Box { x, y: y0, width, height };
        // Box text puts the first baseline at the box top plus the ascender height: measure it and
        // shift the box so that baseline stays at the point-text anchor (y = 0).
        let b0 = layout(doc, &probe).lines.first().map_or(0.0, |ln| ln.baseline);
        let y = y0 - b0;
        t.shape = TextShape::Box { x: 0.0, y: 0.0, width, height };
        t.transform = then_translate(&t.transform, f64::from(x), f64::from(y));
        Ok(json!([x, y, width, height]))
    })?;
    Ok(json!({"box": r}))
}

fn to_point(s: &mut Session, p: &Value) -> Result<Value> {
    let r = with_text(s, p, "Convert to Point Text", |t, doc| {
        let TextShape::Box { x, y, width, height } = t.shape else { return Err(EngineError::Other("already point text".into())) };
        let l = layout(doc, t);
        // Vertical type: columns run along the box height.
        let (x, width) = if l.vertical { (y, height) } else { (x, width) };
        let baseline = l.lines.first().map_or(0.0, |ln| ln.baseline);
        // Photoshop inserts a hard return at every soft line break.
        let mut breaks: Vec<usize> = l.lines.windows(2).filter(|w| w[0].paragraph == w[1].paragraph).map(|w| w[1].range.start).collect();
        // Lines a box overflows are dropped from the layout; keep their text after a break.
        breaks.sort_unstable();
        breaks.dedup();
        for at in breaks.iter().rev() {
            replace_text(t, *at, *at, "\n");
        }
        let ax = match first_align(t) {
            TextAlign::Center | TextAlign::JustifyCenter => x + width / 2.0,
            TextAlign::Right | TextAlign::JustifyRight => x + width,
            _ => x,
        };
        t.shape = TextShape::Point;
        // `baseline` is in line space (it already includes the box edge).
        let (tx, ty) = l.to_text(ax, baseline);
        t.transform = then_translate(&t.transform, f64::from(tx), f64::from(ty));
        Ok(breaks.len())
    })?;
    Ok(json!({"inserted": r}))
}

// Outlines → paths

/// The type layer's contours as a document-space path. Each glyph is one nonzero-winding
/// component; its counters must not subtract the artwork of earlier overlapping glyphs.
pub fn text_path(doc: &Document, t: &TextLayer) -> Result<Path> {
    path_from_layout(t, layout(doc, t))
}
pub(crate) fn text_path_with_vector(doc: &Document, t: &TextLayer, vector: &photocraft_doc::VectorData) -> Result<Path> {
    let mut engine = photocraft_text::shared().lock().map_err(|_| EngineError::Other("text engine unavailable".into()))?;
    path_from_layout(t, crate::vector_integration::text_layout(&mut engine, doc, t, vector)?)
}
fn painted_paths(t: &TextLayer, layout: photocraft_text::TextLayout) -> Result<Vec<(photocraft_doc::Color, Path)>> {
    let paints = crate::vector_packages::transform_tools::ordinary_text_outlines(t, layout)?;
    Ok(crate::vector_packages::path_text::curves::paths(&paints))
}
fn path_from_layout(t: &TextLayer, layout: photocraft_text::TextLayout) -> Result<Path> {
    Ok(Path::new(painted_paths(t, layout)?.into_iter().flat_map(|(_, path)| path.subpaths).collect()))
}

fn create_work_path(s: &mut Session, p: &Value) -> Result<Value> {
    let id = layer_param(s, p)?;
    let d = s.active().ok_or(EngineError::NoDocument)?;
    let Some(LayerContent::Text(t)) = d.doc.layer(id).map(|l| &l.content) else { return Err(EngineError::Other("not a type layer".into())) };
    let layer = d.doc.layer(id).ok_or(EngineError::NoLayer(id))?;
    let path = if let Some(path) = &layer.vector.on_path {
        let mut engine = photocraft_text::shared().lock().map_err(|_| EngineError::Other("text engine unavailable".into()))?;
        let layout = crate::vector_packages::path_text::project(&mut engine, &d.doc, t, path)?;
        let paints = photocraft_text::on_path::validated_outlines(&layout, &t.transform).map_err(|e| EngineError::Other(e.to_string()))?;
        Path::new(crate::vector_packages::path_text::curves::paths(&paints).into_iter().flat_map(|(_, p)| p.subpaths).collect())
    } else if crate::vector_integration::frame_options(&layer.vector).enabled {
        text_path_with_vector(&d.doc, t, &layer.vector)?
    } else {
        text_path(&d.doc, t)?
    };
    let n = path.subpaths.len();
    s.edit("Create Work Path", |doc, _| {
        doc.work_path = Some(path);
        Ok(())
    })?;
    Ok(json!({"subpaths": n}))
}

fn convert_to_shape(s: &mut Session, p: &Value) -> Result<Value> {
    let id = layer_param(s, p)?;
    if let Some(st) = s.active()
        && st.doc.layer(id).is_some_and(|layer| layer.vector.on_path.is_some())
    {
        let request = serde_json::json!({"document":st.doc.id.0,"revision":st.revision,"layers":[id.0]});
        return crate::vector_packages::path_text::convert(s, &request);
    }
    let n = s.edit("Convert to Shape", |doc, _| {
        let snapshot = doc.clone();
        let l = doc.layer_mut(id).ok_or(EngineError::NoLayer(id))?;
        let LayerContent::Text(t) = &l.content else { return Err(EngineError::Other("not a type layer".into())) };
        let mut engine = photocraft_text::shared().lock().map_err(|_| EngineError::Other("text engine unavailable".into()))?;
        let layout = crate::vector_integration::text_layout(&mut engine, &snapshot, t, &l.vector)?;
        drop(engine);
        let mut children = Vec::new();
        let mut n = 0;
        for (color, path) in painted_paths(t, layout)? {
            n += path.subpaths.len();
            let mut shape = ShapeLayer { path, fill: Some(Fill::Solid(color)), ..Default::default() };
            crate::vector_cmds::refresh_shape(&snapshot, &mut shape);
            children.push(Layer::new("Text curves", LayerContent::Shape(shape)));
        }
        l.content = if children.len() == 1 {
            children.remove(0).content
        } else {
            if snapshot.path_of(id).is_some_and(|path| path.len() >= photocraft_doc::MAX_GROUP_DEPTH) {
                return Err(EngineError::Other("text conversion exceeds the group depth limit".into()));
            }
            Layer::group("Text curves", children).content
        };
        l.vector.frame_compose = None;
        l.psd_blocks.retain(|(k, _)| k != b"TySh");
        Ok(n)
    })?;
    Ok(json!({"layer": id.0, "subpaths": n}))
}

// Warp

fn warp_text(s: &mut Session, p: &Value) -> Result<Value> {
    let cmd = "type.warpText";
    let style = p.get("style").and_then(Value::as_str).unwrap_or("arc");
    let psd =
        photocraft_text::warp::psd_style(style).ok_or_else(|| EngineError::BadParams { cmd: cmd.into(), msg: format!("unknown warp style \"{style}\"") })?;
    let f = |k: &str, d: f64| p.get(k).and_then(Value::as_f64).unwrap_or(d).clamp(-100.0, 100.0) as f32;
    let warp = (psd != "warpNone").then(|| TextWarp {
        style: psd.into(),
        value: f("bend", 50.0),
        horizontal_distortion: f("horizontalDistortion", 0.0),
        vertical_distortion: f("verticalDistortion", 0.0),
        horizontal: p.get("orientation").and_then(Value::as_str) != Some("vertical"),
    });
    let out = json!({"warp": warp});
    with_text(s, p, "Warp Text", |t, _| {
        t.warp = warp;
        Ok(())
    })?;
    Ok(out)
}

// OpenType toggles

/// Is the OpenType toggle `tag` on for a character style? (`liga`/`dlig` have dedicated fields.)
pub fn feature_on(st: &photocraft_doc::text::CharStyle, tag: &str) -> bool {
    match tag {
        "liga" => st.ligatures,
        "dlig" => st.discretionary_ligatures,
        _ => st.features.iter().any(|f| f.tag == tag && f.value > 0),
    }
}

fn set_feature(st: &mut photocraft_doc::text::CharStyle, tag: &str, on: bool) {
    match tag {
        "liga" => st.ligatures = on,
        "dlig" => st.discretionary_ligatures = on,
        _ => {
            st.features.retain(|f| f.tag != tag);
            if on {
                st.features.push(FontFeature { tag: tag.into(), value: 1 });
            }
        }
    }
}

fn toggle_opentype(s: &mut Session, p: &Value, tag: &'static str) -> Result<Value> {
    let cur = active_text(s).ok().and_then(|t| t.char_runs().first().map(|r| feature_on(&r.style, tag))).unwrap_or(false);
    let on = p.get("on").and_then(Value::as_bool).unwrap_or(!cur);
    with_text(s, p, "Change OpenType Feature", |t, _| {
        let (a, b) = match p.get("range").and_then(Value::as_array) {
            Some(r) if r.len() == 2 => (byte_index(&t.text, r[0].as_u64().unwrap_or(0) as usize), byte_index(&t.text, r[1].as_u64().unwrap_or(0) as usize)),
            _ => (0, t.text.len()),
        };
        style_range(t, a.min(b), a.max(b), &|st| set_feature(st, tag, on));
        Ok(())
    })?;
    Ok(json!({"feature": tag, "on": on}))
}

// Lorem ipsum / update / fonts / defaults

fn paste_lorem(s: &mut Session, p: &Value) -> Result<Value> {
    if has_text(s).is_ok() && p.get("new").and_then(Value::as_bool) != Some(true) {
        let caret = with_text(s, p, "Paste Lorem Ipsum", |t, _| {
            let at = p.get("at").and_then(Value::as_u64).map_or(t.text.len(), |c| byte_index(&t.text, c as usize));
            replace_text(t, at, at, LOREM_IPSUM);
            Ok(char_index(&t.text, at + LOREM_IPSUM.len()))
        })?;
        return Ok(json!({"caret": caret}));
    }
    // No type layer active: a paragraph text box over most of the canvas.
    let d = s.active().ok_or(EngineError::NoDocument)?;
    let (w, h) = (d.doc.size.width as f64, d.doc.size.height as f64);
    let size = p.get("size").and_then(Value::as_f64).unwrap_or((h / 20.0 * 72.0 / f64::from(d.doc.resolution_dpi)).clamp(6.0, 72.0));
    let r = s.execute("type.create", json!({"box": [w * 0.1, h * 0.1, w * 0.8, h * 0.8], "text": LOREM_IPSUM, "size": size}))?;
    Ok(json!({"layer": r["layer"]}))
}

fn update_all(s: &mut Session) -> Result<Value> {
    let mut n = 0;
    s.edit("Update All Text Layers", |doc, _| {
        let snapshot = doc.clone();
        let ids: Vec<LayerId> = snapshot.walk().into_iter().filter(|(_, _, l)| matches!(l.content, LayerContent::Text(_))).map(|(_, _, l)| l.id).collect();
        for id in ids {
            if let Some(Layer { content: LayerContent::Text(t), vector, .. }) = doc.layer_mut(id) {
                refresh_text(&snapshot, t, vector)?;
                n += 1;
            }
        }
        Ok(())
    })?;
    Ok(json!({"updated": n}))
}

fn style_font_missing(fonts: &mut photocraft_text::FontDb, style: &photocraft_doc::text::CharStyle) -> bool {
    missing_font_name(fonts, style).is_some()
}

/// The name the missing-font reports give `style`'s font, or `None` when the font database
/// supplies it: its family, or its family and face when the family is installed without the face
/// the file stored.
fn missing_font_name(fonts: &mut photocraft_text::FontDb, style: &photocraft_doc::text::CharStyle) -> Option<String> {
    if style.font_family.is_empty() {
        return None;
    }
    if fonts.has_family(&style.font_family) {
        if !face_missing(fonts, style) {
            return None;
        }
        let face =
            if style.font_style.is_empty() { photocraft_text::fonts::fallback_style(f32::from(style.weight), style.italic) } else { style.font_style.clone() };
        return Some(format!("{} {face}", style.font_family));
    }
    // Match layout's choice: an exact PostScript face wins over the import-time family guess;
    // a heuristic family is usable only when the stored family is unavailable.
    if let Some(ps) = &style.postscript_name {
        let resolved = fonts.resolve_postscript(ps);
        if resolved.exact || fonts.has_family(&resolved.family) {
            return None;
        }
    }
    Some(style.font_family.clone())
}

/// Whether `style`'s installed family lacks the face its PostScript name stores, so layout draws
/// the text in another face of the family (an imported "Montserrat-Black" where only Montserrat
/// Regular is installed). Only a PostScript name of the stored family counts: a name that
/// belongs to another family, or a style without one, keeps the family's own face.
fn face_missing(fonts: &mut photocraft_text::FontDb, style: &photocraft_doc::text::CharStyle) -> bool {
    let Some(ps) = style.postscript_name.as_deref() else { return false };
    let key = |s: &str| s.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_lowercase();
    key(&photocraft_text::fonts::guess_from_postscript(ps).family) == key(&style.font_family)
        && !fonts.family_draws_face(&style.font_family, style.weight, style.italic)
        && !fonts.resolve_postscript(ps).exact
}

/// Whether a type layer uses a font the font database cannot supply ([`missing_font_name`]).
pub(crate) fn has_missing_font(t: &TextLayer) -> bool {
    let mut engine = photocraft_text::shared().lock().unwrap_or_else(|e| e.into_inner());
    t.char_runs().iter().any(|r| style_font_missing(&mut engine.fonts, &r.style))
}

/// Fonts used by type layers that the font database cannot supply ([`missing_font_name`]).
pub fn missing_fonts(doc: &Document) -> Vec<String> {
    let mut engine = photocraft_text::shared().lock().unwrap_or_else(|e| e.into_inner());
    let mut out: Vec<String> = Vec::new();
    for (_, _, l) in doc.walk() {
        if let LayerContent::Text(t) = &l.content {
            for r in t.char_runs() {
                if let Some(name) = missing_font_name(&mut engine.fonts, &r.style)
                    && !out.contains(&name)
                {
                    out.push(name);
                }
            }
        }
    }
    out
}

/// Replace missing fonts per `map` (missing → installed family; unmapped ones → the default family).
fn replace_fonts(s: &mut Session, map: &serde_json::Map<String, Value>, all: bool) -> Result<Value> {
    let d = s.active().ok_or(EngineError::NoDocument)?;
    let missing = missing_fonts(&d.doc);
    let pick = |f: &str| -> Option<String> {
        if !missing.iter().any(|m| m == f) {
            return None;
        }
        map.get(f).and_then(Value::as_str).map(str::to_string).or_else(|| all.then(|| photocraft_text::fonts::DEFAULT_FAMILY.to_string()))
    };
    let ids: Vec<LayerId> = d.doc.walk().into_iter().filter(|(_, _, l)| matches!(l.content, LayerContent::Text(_))).map(|(_, _, l)| l.id).collect();
    if missing.is_empty() {
        return Ok(json!({"missing": [], "replaced": 0}));
    }
    let mut n = 0;
    s.edit("Replace Missing Fonts", |doc, _| {
        let snapshot = doc.clone();
        for id in &ids {
            if let Some(Layer { content: LayerContent::Text(t), vector, .. }) = doc.layer_mut(*id) {
                let mut changed = false;
                let runs = t.char_runs();
                let mut at = 0;
                for r in runs {
                    let missing = {
                        let mut engine = photocraft_text::shared().lock().unwrap_or_else(|e| e.into_inner());
                        missing_font_name(&mut engine.fonts, &r.style)
                    };
                    if let Some(to) = missing.and_then(|font| pick(&font)) {
                        style_range(t, at, at + r.len, &|st| {
                            st.font_family = to.clone();
                            st.postscript_name = None;
                        });
                        changed = true;
                    }
                    at += r.len;
                }
                if changed {
                    refresh_text(&snapshot, t, vector)?;
                    n += 1;
                }
            }
        }
        Ok(())
    })?;
    Ok(json!({"missing": missing, "replaced": n}))
}

fn resolve_missing(s: &mut Session, p: &Value) -> Result<Value> {
    match p.get("map").and_then(Value::as_object) {
        Some(m) => replace_fonts(s, &m.clone(), false),
        None => Ok(json!({"missing": missing_fonts(&s.active().ok_or(EngineError::NoDocument)?.doc)})),
    }
}

fn save_defaults(s: &mut Session) -> Result<Value> {
    let t = active_text(s).map_err(EngineError::Other)?;
    let mut c = t.char_runs().first().map(|r| r.style.clone()).unwrap_or_default();
    let pp = t.paragraph_runs().first().map(|r| r.style.clone()).unwrap_or_default();
    crate::linear_light::picking(&s.active().ok_or(EngineError::NoDocument)?.doc)(&mut c.color);
    let out = json!({"font": c.font_family, "size": c.size_pt});
    s.type_defaults = Some((c, pp));
    Ok(out)
}

fn load_defaults(s: &mut Session, p: &Value) -> Result<Value> {
    let (mut c, pp) = s.type_defaults.clone().ok_or(EngineError::Other("no default type styles have been saved".into()))?;
    crate::linear_light::storing(&s.active().ok_or(EngineError::NoDocument)?.doc)(&mut c.color);
    with_text(s, p, "Load Default Type Styles", |t, _| {
        let n = t.text.len();
        style_range(t, 0, n, &|st| *st = c.clone());
        style_paragraphs(t, 0, n, &|st| *st = pp.clone());
        Ok(())
    })?;
    Ok(json!({"font": c.font_family, "size": c.size_pt}))
}

// Registry

pub fn specs() -> Vec<CommandSpec> {
    macro_rules! spec {
        ($id:expr, $label:expr, $menu:expr, $params:expr, $enabled:expr, $run:expr) => {
            CommandSpec { id: $id, label: $label, menu: $menu, shortcut: None, params: $params, enabled: $enabled, journal: true, run: $run }
        };
    }
    const LP: &str = r##"{"layer":id?}"##;
    const OT: &str = r##"{"layer":id?,"on":bool? (default: toggle),"range":[startChar,endChar]? (default all)}"##;
    vec![
        spec!("type.antiAlias.none", "None", &["Type", "Anti-Alias"], LP, has_text, |s, p| set_aa(s, p, AntiAlias::None)),
        spec!("type.antiAlias.sharp", "Sharp", &["Type", "Anti-Alias"], LP, has_text, |s, p| set_aa(s, p, AntiAlias::Sharp)),
        spec!("type.antiAlias.crisp", "Crisp", &["Type", "Anti-Alias"], LP, has_text, |s, p| set_aa(s, p, AntiAlias::Crisp)),
        spec!("type.antiAlias.strong", "Strong", &["Type", "Anti-Alias"], LP, has_text, |s, p| set_aa(s, p, AntiAlias::Strong)),
        spec!("type.antiAlias.smooth", "Smooth", &["Type", "Anti-Alias"], LP, has_text, |s, p| set_aa(s, p, AntiAlias::Smooth)),
        spec!("type.antiAlias.windowsLcd", "Windows LCD", &["Type", "Anti-Alias"], LP, has_text, |s, p| set_aa(s, p, AntiAlias::WindowsLcd)),
        spec!("type.antiAlias.windows", "Windows", &["Type", "Anti-Alias"], LP, has_text, |s, p| set_aa(s, p, AntiAlias::Windows)),
        spec!("type.orientation.horizontal", "Horizontal", &["Type", "Orientation"], LP, has_text, |s, p| set_orientation(s, p, Orientation::Horizontal)),
        spec!("type.orientation.vertical", "Vertical", &["Type", "Orientation"], LP, has_text, |s, p| set_orientation(s, p, Orientation::Vertical)),
        spec!("type.openType.standardLigatures", "Standard Ligatures", &["Type", "OpenType"], OT, has_text, |s, p| toggle_opentype(s, p, "liga")),
        spec!("type.openType.contextualAlternates", "Contextual Alternates", &["Type", "OpenType"], OT, has_text, |s, p| toggle_opentype(s, p, "calt")),
        spec!("type.openType.discretionaryLigatures", "Discretionary Ligatures", &["Type", "OpenType"], OT, has_text, |s, p| toggle_opentype(s, p, "dlig")),
        spec!("type.openType.swash", "Swash", &["Type", "OpenType"], OT, has_text, |s, p| toggle_opentype(s, p, "swsh")),
        spec!("type.openType.oldstyle", "Oldstyle", &["Type", "OpenType"], OT, has_text, |s, p| toggle_opentype(s, p, "onum")),
        spec!("type.openType.stylisticAlternates", "Stylistic Alternates", &["Type", "OpenType"], OT, has_text, |s, p| toggle_opentype(s, p, "salt")),
        spec!("type.openType.titlingAlternates", "Titling Alternates", &["Type", "OpenType"], OT, has_text, |s, p| toggle_opentype(s, p, "titl")),
        spec!("type.openType.ornaments", "Ornaments", &["Type", "OpenType"], OT, has_text, |s, p| toggle_opentype(s, p, "ornm")),
        spec!("type.openType.ordinals", "Ordinals", &["Type", "OpenType"], OT, has_text, |s, p| toggle_opentype(s, p, "ordn")),
        spec!("type.openType.fractions", "Fractions", &["Type", "OpenType"], OT, has_text, |s, p| toggle_opentype(s, p, "frac")),
        spec!("type.createWorkPath", "Create Work Path", &["Type"], LP, has_text, create_work_path),
        spec!("type.convertToShape", "Convert to Shape", &["Type"], LP, has_text, convert_to_shape),
        spec!("type.rasterizeTypeLayer", "Rasterize Type Layer", &["Type"], LP, has_text, |s, p| s.execute("type.rasterize", p.clone())),
        spec!("type.convertToParagraphText", "Convert to Paragraph Text", &["Type"], LP, has_point_text, to_paragraph),
        spec!("type.convertToPointText", "Convert to Point Text", &["Type"], LP, has_box_text, to_point),
        spec!(
            "type.warpText",
            "Warp Text…",
            &["Type"],
            r##"{"layer":id?,"style":"none|arc|arcLower|arcUpper|arch|bulge|shellLower|shellUpper|flag|wave|fish|rise|fisheye|inflate|squeeze|twist"="arc","bend":-100..100=50,"horizontalDistortion":-100..100=0,"verticalDistortion":-100..100=0,"orientation":"horizontal|vertical"="horizontal"}"##,
            has_text,
            warp_text
        ),
        spec!("type.updateAllTextLayers", "Update All Text Layers", &["Type"], "{}", any_text, |s, _| update_all(s)),
        spec!("type.replaceAllMissingFonts", "Replace All Missing Fonts", &["Type"], "{} (with the default family)", any_text, |s, _| replace_fonts(
            s,
            &serde_json::Map::new(),
            true
        )),
        spec!(
            "type.resolveMissingFonts",
            "Resolve Missing Fonts…",
            &["Type"],
            r##"{"map":{"Missing Font":"Installed Family"}?} (no map: list the missing fonts)"##,
            any_text,
            resolve_missing
        ),
        spec!(
            "type.pasteLoremIpsum",
            "Paste Lorem Ipsum",
            &["Type"],
            r##"{"layer":id?,"at":char? (default end),"new":bool=false (new paragraph text layer)}"##,
            has_doc,
            paste_lorem
        ),
        spec!(
            "type.saveDefaultTypeStyles",
            "Save Default Type Styles",
            &["Type"],
            "{} (from the active type layer; new type layers start from them)",
            has_text,
            |s, _| save_defaults(s)
        ),
        spec!("type.loadDefaultTypeStyles", "Load Default Type Styles", &["Type"], LP, has_defaults, load_defaults),
    ]
}

#[cfg(test)]
#[path = "type_extra_cmds/tests.rs"]
mod tests;
