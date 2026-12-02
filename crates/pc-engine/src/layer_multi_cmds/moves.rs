use super::damage::note_damage;
use super::selection::{reselect, selected, top_level};
use super::*;

// Moving layers

pub(super) fn link_groups(doc: &Document, ids: &[LayerId]) -> Vec<u64> {
    let mut g: Vec<u64> = ids.iter().filter_map(|id| doc.layer(*id)?.link_group).collect();
    g.sort_unstable();
    g.dedup();
    g
}

/// `ids` plus every layer linked to one of them.
pub(crate) fn with_links(doc: &Document, ids: &[LayerId]) -> Vec<LayerId> {
    let groups = link_groups(doc, ids);
    let mut out = ids.to_vec();
    if !groups.is_empty() {
        for (_, _, l) in doc.walk() {
            if l.link_group.is_some_and(|g| groups.contains(&g)) && !out.contains(&l.id) {
                out.push(l.id);
            }
        }
    }
    out
}

/// Move layers by whole pixels the way the Move tool does: pixels, linked masks, type and
/// vector content (shapes, linked vector masks) all move together.
pub(crate) fn move_layers(doc: &mut Document, moves: &[(LayerId, i32, i32)]) -> Result<()> {
    let snapshot = doc.clone();
    for &(id, dx, dy) in moves {
        if dx == 0 && dy == 0 {
            continue;
        }
        let locks = doc.effective_locks(id);
        let l = doc.layer_mut(id).ok_or(EngineError::NoLayer(id))?;
        if locks.position || locks.all {
            return Err(EngineError::Other(format!("layer \"{}\" is position-locked", l.name)));
        }
        crate::commands::translate_layer(&snapshot, l, dx, dy)?;
        crate::vector_cmds::translate_vectors(&snapshot, l, dx as f64, dy as f64)?;
        crate::vector_packages::symbols::refresh_layer_symbols(&snapshot, l)?;
    }
    Ok(())
}

/// `layer.translate`: the explicit layer, or every selected layer, plus their linked layers.
pub fn translate(s: &mut Session, p: &Value) -> Result<Value> {
    let dx = int_i32("layer.translate", p, "dx")?.unwrap_or(0);
    let dy = int_i32("layer.translate", p, "dy")?.unwrap_or(0);
    if dx == 0 && dy == 0 {
        return Ok(Value::Null);
    }
    let roots = match p.get("layer").and_then(Value::as_u64) {
        Some(id) => vec![LayerId(id)],
        None => selected(s),
    };
    if roots.is_empty() {
        return Err(EngineError::Other("no active layer".into()));
    }
    let before = s.active().ok_or(EngineError::NoDocument)?.doc.clone();
    let copy = p.get("copy").and_then(Value::as_bool).unwrap_or(false);
    let old_active = s.active().and_then(|st| st.active_layer);
    let ids = s.edit(if copy { "Duplicate + Move" } else { "Move" }, |doc, active| {
        if copy {
            let (duplicated, copies, next_active) = duplicated_for_move(doc, &roots, old_active)?;
            *doc = duplicated;
            *active = next_active;
            let moves: Vec<_> = copies.iter().map(|&id| (id, dx, dy)).collect();
            move_layers(doc, &moves)?;
            return Ok(copies);
        }
        let ids = move_targets(doc, &roots);
        if ids.is_empty() {
            return Err(EngineError::NoLayer(roots[0]));
        }
        let moves: Vec<_> = ids.iter().map(|&id| (id, dx, dy)).collect();
        move_layers(doc, &moves)?;
        Ok(ids)
    })?;
    if copy {
        let active = s.active().and_then(|st| st.active_layer);
        reselect(s, ids.clone(), active);
    }
    note_damage(s, &before, &ids);
    Ok(Value::Null)
}

/// The layers a move of `roots` takes along: their linked layers, without layers whose group
/// is also moving (the group carries them).
pub fn move_targets(doc: &Document, roots: &[LayerId]) -> Vec<LayerId> {
    top_level(doc, &with_links(doc, roots))
}

/// `doc` with the layers `ids` ([`move_targets`]) moved by whole pixels, as `layer.translate`
/// leaves them: the Move tool's live preview while it drags. Type, shape and smart-object pixels
/// shift as they are instead of re-rendering (the commit re-renders them), so a drag frame costs
/// copying the moving pixels only.
pub fn moved(doc: &Document, ids: &[LayerId], dx: i32, dy: i32) -> Result<Document> {
    let mut out = doc.clone();
    for &id in ids {
        let locks = doc.effective_locks(id);
        let l = out.layer_mut(id).ok_or(EngineError::NoLayer(id))?;
        if locks.position || locks.all {
            return Err(EngineError::Other(format!("layer \"{}\" is position-locked", l.name)));
        }
        shift_shown(doc, l, dx, dy)?;
    }
    Ok(out)
}

/// Lossless Move preview translation, retaining pixel lineage for the stroked-shape split cache.
pub(crate) fn shift_surface(s: &photocraft_raster::Surface, dx: i32, dy: i32) -> photocraft_raster::Surface {
    s.translated(dx, dy)
}

/// [`crate::commands::translate_layer`] plus the vector side, without re-rendering anything.
fn shift_shown(doc: &Document, l: &mut Layer, dx: i32, dy: i32) -> Result<()> {
    use self::shift_surface as translate_surface;
    let a = photocraft_geom::Affine::translate(f64::from(dx), f64::from(dy));
    crate::vector_cmds::transform_vector_metadata(&mut l.vector, &a);
    if let Some(r) = &mut l.effects.reference {
        *r = (r.0 + f64::from(dx), r.1 + f64::from(dy));
    }
    if let Some(m) = l.mask.as_mut().filter(|m| m.linked) {
        m.surface = translate_surface(&m.surface, dx, dy);
    }
    if let Some(vm) = l.vector_mask.as_mut().filter(|v| v.linked) {
        vm.path = vm.path.transform(&a);
    }
    match &mut l.content {
        LayerContent::Raster(s) => *s = translate_surface(s, dx, dy),
        LayerContent::Text(t) => {
            t.transform = a.mul(&t.transform);
            if let Some(c) = &mut t.cache {
                *c = translate_surface(c, dx, dy);
            }
        }
        LayerContent::Shape(sh) => {
            // The rendered shape is cut at the canvas: one that reaches past it renders again.
            let canvas = doc.bounds();
            let inside = sh.cache.as_ref().is_some_and(|c| {
                let b = photocraft_compose::bounds::content_bounds(c);
                b.is_empty() || (b.x0 > canvas.x0 && b.y0 > canvas.y0 && b.x1 < canvas.x1 && b.y1 < canvas.y1)
            });
            crate::vector_cmds::transform_vector_shape(sh, &mut l.vector, &a)?;
            match &mut sh.cache {
                Some(c) if inside => *c = translate_surface(c, dx, dy),
                _ => crate::vector_cmds::refresh_shape(doc, sh),
            }
        }
        LayerContent::Smart(sm) => crate::smart_cmds::shift_smart(sm, dx, dy),
        LayerContent::Symbol(s) => {
            s.transform = photocraft_geom::Affine::translate(f64::from(dx), f64::from(dy)).mul(&s.transform);
            s.cache = s.cache.as_ref().map(|c| translate_surface(c, dx, dy));
        }
        LayerContent::Group(g) => {
            if let Some(ab) = &mut g.artboard {
                ab.rect = ab.rect.translate(dx, dy);
            }
            for child in &mut g.children {
                shift_shown(doc, child, dx, dy)?;
            }
        }
        LayerContent::Adjustment(_) | LayerContent::Fill(_) => {}
    }
    Ok(())
}
