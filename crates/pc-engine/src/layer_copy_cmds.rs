//! Copy layers into another open document (#589): what Photoshop does when layers are dragged from
//! the Layers panel, or with the Move tool from the canvas, onto another document's tab or window.
//! Photoshop has no menu item for it; `layer.copyToDocument` is the command the drag dispatches and
//! agents call.
//!
//! The copies keep their names, content, masks, styles and blending; they land above the
//! destination's active layer as one history step there, and the destination becomes the active
//! document. Pixels are converted to the destination's colour profile (Color Settings' intent and
//! black point compensation) and bit depth, as Photoshop converts dragged layers.

use std::collections::HashSet;
use std::sync::Arc;

use photocraft_color::ColorMode;
use photocraft_compose::{effects, masks};
use photocraft_doc::{Document, Layer, LayerContent, LayerId, PsdGlobalBlock, SmartObject, SmartSource};
use photocraft_geom::Rect;
use photocraft_io::linked::{block_uuids, rebuild_block};
use photocraft_raster::Surface;
use serde_json::{Value, json};

use crate::commands::CommandSpec;
use crate::{EngineError, Result, Session};

const CMD: &str = "layer.copyToDocument";

fn bad(msg: impl Into<String>) -> EngineError {
    EngineError::BadParams { cmd: CMD.into(), msg: msg.into() }
}

fn enabled(s: &Session) -> std::result::Result<(), String> {
    let d = s.active().ok_or("no document open")?;
    d.active_layer.ok_or("no active layer")?;
    if s.documents().len() < 2 { Err("no other document is open".into()) } else { Ok(()) }
}

/// A document index param (`None` when absent), checked against the open documents.
fn doc_index(s: &Session, p: &Value, key: &str) -> Result<Option<usize>> {
    let Some(v) = p.get(key) else { return Ok(None) };
    let i = v.as_u64().and_then(|i| usize::try_from(i).ok()).ok_or_else(|| bad(format!("`{key}` must be a document index")))?;
    if i >= s.documents().len() {
        return Err(bad(format!("no document {i} (there are {})", s.documents().len())));
    }
    Ok(Some(i))
}

/// An `[x, y]` param of finite numbers within ±10⁷ pixels.
fn point(p: &Value, key: &str) -> Result<Option<[f64; 2]>> {
    let Some(v) = p.get(key) else { return Ok(None) };
    let xy = v.as_array().filter(|a| a.len() == 2).and_then(|a| Some([a[0].as_f64()?, a[1].as_f64()?]));
    match xy {
        Some(xy) if xy.iter().all(|c| c.is_finite() && c.abs() <= 1e7) => Ok(Some(xy)),
        _ => Err(bad(format!("`{key}` must be [x, y] (pixels)"))),
    }
}

/// Modes whose layers convert through the colour engine.
fn layered(mode: ColorMode) -> bool {
    matches!(mode, ColorMode::Rgb | ColorMode::Grayscale | ColorMode::Cmyk | ColorMode::Lab)
}

fn center(r: Rect) -> [f64; 2] {
    [(f64::from(r.x0) + f64::from(r.x1)) / 2.0, (f64::from(r.y0) + f64::from(r.y1)) / 2.0]
}

/// The bounds of the pixels of `area` where the given channel of every one of `planes` is above zero.
fn lit_bounds(area: Rect, planes: &[(&Surface, usize)]) -> Rect {
    let w = area.width() as usize;
    let mut rows = vec![Vec::new(); planes.len()];
    let mut lit = Rect::EMPTY;
    // A row at a time, so a large sparse layer never needs its whole rectangle in memory.
    for y in area.y0..area.y1 {
        for ((surface, _), row) in planes.iter().zip(&mut rows) {
            surface.read_region_into(Rect::new(area.x0, y, area.x1, y + 1), row);
        }
        let hit = |i: &usize| planes.iter().zip(&rows).all(|((surface, channel), row)| row[i * surface.channels() + channel] > 0.0);
        if let (Some(a), Some(b)) = ((0..w).find(hit), (0..w).rev().find(hit)) {
            lit = lit.union(&Rect::new(area.x0 + a as i32, y, area.x0 + b as i32 + 1, y + 1));
        }
    }
    lit
}

/// The part of `l`'s pixels its layer masks show, which a centred copy is centred on. An enabled,
/// fully dense mask crops the bounds to the ink it reveals (a group, or a layer with effects, which
/// reach past its ink, to all it reveals), a feathered one as far as its blur carries. A disabled
/// mask, or one below 100 % density, hides nothing completely and crops nothing.
fn shown_bounds(l: &Layer) -> Option<Rect> {
    let r = match &l.content {
        LayerContent::Group(g) => g.children.iter().filter_map(shown_bounds).fold(Rect::EMPTY, |a, b| a.union(&b)),
        _ => crate::layer_multi_cmds::layer_bounds(l)?,
    };
    let r = match l.mask.as_ref().filter(|m| m.enabled && m.density >= 1.0) {
        Some(m) => {
            let mask = (&m.surface, 0);
            let ink = l.surface().filter(|s| s.format().alpha && !effects::has_effects(l)).map(|s| (s, s.channels() - 1));
            let sigma = masks::feather_sigma(m.feather);
            if sigma > 0.0 {
                let open = lit_bounds(masks::grow(r, sigma), &[mask]);
                let reached = masks::grow(open, sigma).intersect(&r);
                ink.map_or(reached, |ink| lit_bounds(reached, &[ink]))
            } else {
                ink.map_or_else(|| lit_bounds(r, &[mask]), |ink| lit_bounds(r, &[mask, ink]))
            }
        }
        None => r,
    };
    (!r.is_empty()).then_some(r)
}

/// Renders the shape caches of `layers` (groups included) for `doc`'s canvas and pixel format:
/// every shape when `new_canvas`, otherwise only shapes that have no cache.
fn prepare_shapes(layers: &mut [Layer], doc: &Document, new_canvas: bool) {
    for layer in layers {
        match &mut layer.content {
            LayerContent::Shape(shape) if new_canvas || shape.cache.is_none() => crate::vector_cmds::refresh_shape(doc, shape),
            LayerContent::Group(group) => prepare_shapes(&mut group.children, doc, new_canvas),
            _ => {}
        }
    }
}

/// The linked-file blocks `dest` needs for the smart objects of `copies` that name their contents
/// by uuid (as PSD import leaves them): only the files they name and `dest` doesn't hold yet.
fn linked_files_to_land(copies: &mut Document, dest: &Document) -> Vec<PsdGlobalBlock> {
    let mut named = HashSet::new();
    let mut note = |l: &mut Layer| {
        if let LayerContent::Smart(SmartObject { source: SmartSource::Linked { path }, .. }) = &l.content {
            named.insert(path.clone());
        }
    };
    crate::image_cmds::for_each_layer(&mut copies.layers, &mut note);
    for master in &mut copies.symbols {
        crate::image_cmds::for_each_layer(&mut master.layers, &mut note);
    }
    let mut blocks = Vec::new();
    for (signature, key, data) in copies.metadata.psd_global_blocks.iter().filter(|(_, k, _)| matches!(k, b"lnk2" | b"lnk3" | b"lnkD" | b"lnkE")) {
        let held: HashSet<String> = dest.metadata.psd_global_blocks.iter().filter(|(_, k, _)| k == key).flat_map(|(_, _, d)| block_uuids(d)).collect();
        let lands = |uuid: &str| named.contains(uuid) && !held.contains(uuid);
        if block_uuids(data).iter().any(|uuid| lands(uuid)) {
            blocks.push((*signature, *key, rebuild_block(data, &lands, &[]).map_or_else(|| data.clone(), Arc::new)));
        }
    }
    blocks
}

/// `layer.copyToDocument`.
fn copy_to_document(s: &mut Session, p: &Value) -> Result<Value> {
    let dest = doc_index(s, p, "document")?.ok_or_else(|| bad("missing `document` (the destination's index)"))?;
    let src = match doc_index(s, p, "source")? {
        Some(i) => i,
        None => s.active_index().ok_or(EngineError::NoDocument)?,
    };
    if src == dest {
        return Err(bad("the destination is the source document (use layer.duplicate)"));
    }
    let (from, to) = (&s.documents()[src], &s.documents()[dest]);
    let (sdoc, ddoc) = (from.doc.clone(), to.doc.clone());
    let floating = crate::float_cmds::floating(from).cloned();
    let ids: Vec<LayerId> = match p.get("layers") {
        None => from.selected_layers(),
        Some(v) => v
            .as_array()
            .map(|a| a.iter().map(|id| id.as_u64().map(LayerId)).collect::<Option<Vec<_>>>())
            .and_then(|ids| ids)
            .ok_or_else(|| bad("`layers` must be an array of layer ids"))?,
    };
    if let Some(missing) = ids.iter().find(|id| sdoc.layer(**id).is_none()) {
        return Err(EngineError::NoLayer(*missing));
    }
    let ids = crate::layer_multi_cmds::top_level(&sdoc, &ids);
    if ids.is_empty() {
        return Err(bad("no layers to copy"));
    }
    let selection_only = match p.get("selectionOnly") {
        None => false,
        Some(Value::Bool(on)) => *on,
        Some(_) => return Err(bad("`selectionOnly` must be a boolean")),
    };
    if selection_only && (ids.len() != 1 || sdoc.selection.is_none()) {
        return Err(bad("copying selected pixels requires a selection and one pixel layer"));
    }
    for (doc, role) in [(&sdoc, "source"), (&ddoc, "destination")] {
        if !layered(doc.mode) {
            return Err(EngineError::Other(format!("layers can't be copied with a {:?} {role} document", doc.mode)));
        }
    }
    // The copies, bottom to top, in a scratch document of the source's colour so they convert
    // the way a whole document does.
    let mut copies = Document::new("", sdoc.size, sdoc.mode, sdoc.depth);
    copies.icc_profile = sdoc.icc_profile.clone();
    // Type re-lays out at the source's resolution, so it keeps its size in pixels.
    copies.resolution_dpi = sdoc.resolution_dpi;
    for id in &ids {
        let src_layer = sdoc.layer(*id).ok_or(EngineError::NoLayer(*id))?;
        let mut l = if selection_only {
            let parts = match floating.as_ref().filter(|f| f.layer == *id) {
                Some(f) => f.parts.clone(),
                None => std::sync::Arc::new(crate::float_cmds::CutParts::with_copy(&sdoc, *id, true)?),
            };
            if parts.selected_pixels().content_bounds().is_empty() {
                return Err(bad("the selected pixels are empty"));
            }
            let mut layer = Layer::new(src_layer.name.clone(), LayerContent::Raster(parts.selected_pixels().clone()));
            if let Some(f) = floating.as_ref().filter(|f| f.layer == *id) {
                crate::commands::translate_layer(&sdoc, &mut layer, f.offset.0, f.offset.1)?;
            }
            layer
        } else {
            src_layer.duplicate()
        };
        // A dragged Background arrives as an ordinary layer (the destination keeps its own).
        if crate::extra_cmds::is_background(src_layer) && sdoc.layers.first().is_some_and(|b| b.id == *id) {
            l.name = ddoc.next_layer_name("Layer");
            l.locks = Default::default();
        }
        copies.layers.push(l);
    }
    crate::vector_packages::symbols::transfer_definitions(&sdoc, &ddoc, &mut copies)?;
    // Smart objects imported from a PSD re-render from the files in these blocks.
    copies.metadata.psd_global_blocks = sdoc.metadata.psd_global_blocks.clone();
    copies.patterns = sdoc.patterns.iter().filter(|pat| !ddoc.patterns.iter().any(|d| d.id == pat.id)).cloned().collect();
    // A shape without a cache has no bounds to place it by: render it in the source's space.
    prepare_shapes(&mut copies.layers, &sdoc, false);
    let centred = p.get("center").and_then(Value::as_bool).unwrap_or(false);
    let at = if centred { None } else { point(p, "at")? };
    // Measured before the copies convert and re-render for the destination, which may clip them.
    let content = if centred || at.is_some() {
        let bounds = copies.layers.iter().filter_map(shown_bounds).fold(Rect::EMPTY, |a, b| a.union(&b));
        if bounds.is_empty() { sdoc.bounds() } else { bounds }
    } else {
        Rect::EMPTY
    };
    if (copies.mode, &copies.icc_profile) != (ddoc.mode, &ddoc.icc_profile) {
        // Untagged documents are read in the working space they are shown in, so the copies keep
        // their look on the destination's canvas.
        let untagged = s.color.untagged_profile(&copies);
        let profile = s.color.document_profile(&ddoc);
        crate::color_cmds::convert_document_from(&mut copies, &untagged, &profile, s.color.settings.intent(), s.color.settings.bpc)?;
    }
    if copies.depth != ddoc.depth {
        crate::image_cmds::for_each_surface(&mut copies.layers, true, &mut |surf, _| {
            let f = surf.format().with_sample(ddoc.depth);
            *surf = surf.convert(f);
        });
    }
    if copies.depth != ddoc.depth {
        for master in &mut copies.symbols {
            crate::image_cmds::for_each_surface(&mut master.layers, true, &mut |surf, _| {
                *surf = surf.convert(surf.format().with_sample(ddoc.depth));
            });
        }
    }
    let new_canvas = copies.bounds() != ddoc.bounds();
    prepare_shapes(&mut copies.layers, &ddoc, new_canvas);
    // Placement: centred on the destination's canvas, centred on a point, or offset from where
    // the layers are in the source (default: the same canvas position).
    let (dx, dy) = if centred {
        let (c, d) = (center(content), center(ddoc.bounds()));
        (d[0] - c[0], d[1] - c[1])
    } else if let Some(at) = at {
        let c = center(content);
        (at[0] - c[0], at[1] - c[1])
    } else {
        point(p, "offset")?.map_or((0.0, 0.0), |o| (o[0], o[1]))
    };
    let (dx, dy) = (dx.round() as i32, dy.round() as i32);
    if dx != 0 || dy != 0 {
        // Moving re-renders shape and type caches: clip and quantize them for the destination.
        let mut snapshot = copies.clone();
        snapshot.size = ddoc.size;
        snapshot.mode = ddoc.mode;
        snapshot.depth = ddoc.depth;
        snapshot.icc_profile = ddoc.icc_profile.clone();
        for l in &mut copies.layers {
            crate::commands::translate_layer(&snapshot, l, dx, dy)?;
            crate::vector_cmds::translate_vectors(&snapshot, l, f64::from(dx), f64::from(dy))?;
        }
    }
    if !copies.symbols.is_empty() {
        crate::vector_packages::symbols::validation::document(&copies).map_err(|e| EngineError::Other(e.to_string()))?;
    }
    let linked = linked_files_to_land(&mut copies, &ddoc);
    s.set_active(dest);
    let label = if ids.len() == 1 { "Duplicate Layer" } else { "Duplicate Layers" };
    let edited = s.edit(label, |doc, active| {
        doc.patterns.extend(copies.patterns);
        doc.symbols.extend(copies.symbols);
        doc.metadata.psd_global_blocks.extend(linked);
        let mut above = *active;
        let mut new = Vec::with_capacity(copies.layers.len());
        for l in copies.layers {
            let id = doc.insert_above(above, l);
            above = Some(id);
            new.push(id);
        }
        *active = above;
        // Copied groups keep their own nesting: repeated copies would otherwise nest without end.
        crate::layer_multi_cmds::check_group_depth(doc, "Copy Layers")?;
        Ok(new)
    });
    // Nothing changed: the source stays the active document.
    if edited.is_err() {
        s.set_active(src);
    }
    let new = edited?;
    let last = new.last().copied();
    crate::layer_multi_cmds::reselect(s, new.clone(), last);
    Ok(json!({"document": dest, "layers": new.iter().map(|l| l.0).collect::<Vec<_>>(), "offset": [dx, dy]}))
}

pub fn specs() -> Vec<CommandSpec> {
    vec![CommandSpec {
        id: CMD,
        label: "Copy Layers to Document",
        menu: &[],
        shortcut: None,
        params: r##"{"document":index (destination),"layers":[id,…]?=the source's selected layers,"source":index?=active,"selectionOnly":bool=false (copy selected pixels from one raster layer),"center":bool=false (centre on the destination's canvas),"at":[x,y]? (centre the copies on this point),"offset":[dx,dy]?=[0,0] (from their place in the source)}"##,
        enabled,
        run: copy_to_document,
        journal: true,
    }]
}

#[cfg(test)]
mod tests;
