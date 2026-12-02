use super::selection::{reselect, selected, top_level};
use super::*;

pub(super) fn link_layers(s: &mut Session) -> Result<Value> {
    let sel = selected(s);
    let linked = s.edit("Link Layers", |doc, _| {
        let groups: Vec<Option<u64>> = sel.iter().map(|id| doc.layer(*id).and_then(|l| l.link_group)).collect();
        // Already one link group (or a single linked layer): unlink, like Photoshop's toggle.
        let first = groups.first().copied().flatten();
        let unlink = first.is_some() && groups.iter().all(|g| *g == first);
        // Upstream 5049a1d0 / 0954b8c0 (#961): a loaded file can store any id up to u64::MAX, so
        // the new id must not be a bare max + 1. Unlinking needs no new id at all.
        let next = if unlink { None } else { Some(unused_link_group(doc).ok_or_else(|| bad("layer.linkLayers", "no free link group id is left"))?) };
        for id in &sel {
            let l = doc.layer_mut(*id).ok_or(EngineError::NoLayer(*id))?;
            l.link_group = next;
        }
        // A group left with a single member is no longer a link.
        let mut counts = std::collections::HashMap::<u64, usize>::new();
        for (_, _, l) in doc.walk() {
            if let Some(g) = l.link_group {
                *counts.entry(g).or_default() += 1;
            }
        }
        let lonely: Vec<LayerId> =
            doc.walk().iter().filter(|(_, _, l)| l.link_group.is_some_and(|g| counts.get(&g).is_some_and(|&c| c < 2))).map(|(_, _, l)| l.id).collect();
        for id in lonely {
            if let Some(l) = doc.layer_mut(id) {
                l.link_group = None;
            }
        }
        Ok(!unlink)
    })?;
    Ok(json!({"linked": linked}))
}

pub(super) fn lock_layers(s: &mut Session, p: &Value) -> Result<Value> {
    let sel = selected(s);
    let keys = ["transparency", "pixels", "position", "artboard", "all"];
    let mut given: Vec<(&str, bool)> = Vec::new();
    for k in keys {
        match p.get(k) {
            None | Some(Value::Null) => {}
            Some(v) => given.push((k, v.as_bool().ok_or_else(|| bad("layer.lockLayers", format!("`{k}` must be true or false")))?)),
        }
    }
    s.edit("Lock Layers", |doc, _| {
        // No explicit locks: toggle "lock all" (on unless every selected layer is already locked).
        let all_locked = sel.iter().all(|id| doc.layer(*id).is_some_and(|l| l.locks.all));
        let given: Vec<(&str, bool)> = if given.is_empty() { vec![("all", !all_locked)] } else { given.clone() };
        for id in &sel {
            let l = doc.layer_mut(*id).ok_or(EngineError::NoLayer(*id))?;
            for (k, v) in &given {
                crate::commands::set_lock(&mut l.locks, k, *v);
            }
        }
        Ok(())
    })?;
    Ok(json!({"layers": sel.len()}))
}

pub(super) fn rename_layer(s: &mut Session, p: &Value) -> Result<Value> {
    let name =
        p.get("name").and_then(Value::as_str).map(str::trim).filter(|n| !n.is_empty()).ok_or_else(|| bad("layer.renameLayer", "missing `name`"))?.to_string();
    let id = crate::commands::layer_param(s, p)?;
    s.edit("Rename Layer", |doc, _| {
        doc.layer_mut(id).ok_or(EngineError::NoLayer(id))?.name = name;
        Ok(())
    })?;
    Ok(Value::Null)
}

pub(super) fn reverse(s: &mut Session) -> Result<Value> {
    let sel = selected(s);
    s.edit("Reverse", |doc, _| {
        let ids = top_level(doc, &sel);
        if ids.len() < 2 {
            return Err(EngineError::Other("select two or more layers to reverse".into()));
        }
        let paths: Vec<Vec<usize>> = ids.iter().map(|id| doc.path_of(*id).ok_or(EngineError::NoLayer(*id))).collect::<Result<_>>()?;
        let layers: Vec<Layer> = ids.iter().map(|id| doc.layer(*id).cloned().ok_or(EngineError::NoLayer(*id))).collect::<Result<_>>()?;
        // Slots are disjoint (no layer is nested in another), so writing whole layers back to the
        // same paths never shifts another slot.
        for (path, l) in paths.iter().zip(layers.into_iter().rev()) {
            *doc.layer_at_mut(path).ok_or_else(|| EngineError::Other("layer tree changed".into()))? = l;
        }
        Ok(())
    })?;
    Ok(Value::Null)
}

/// Refuses an edit that left `doc` nested deeper than [`photocraft_doc::MAX_GROUP_DEPTH`]
/// groups. Called at the end of a `Session::edit` closure, so an `Err` leaves the document and
/// history untouched.
pub(crate) fn check_group_depth(doc: &Document, what: &str) -> Result<()> {
    if doc.max_group_depth() > photocraft_doc::MAX_GROUP_DEPTH {
        return Err(EngineError::Other(format!("{what} would nest layers deeper than {} groups", photocraft_doc::MAX_GROUP_DEPTH)));
    }
    Ok(())
}

/// Group Layers (⌘G) / Group from Layers: the explicit layer, or every selected layer, moves
/// into a new group placed where the top-most of them was. Bottom-to-top order is preserved.
pub fn group_layers(s: &mut Session, p: &Value) -> Result<Value> {
    let ids = match p.get("layer").and_then(Value::as_u64) {
        Some(id) => vec![LayerId(id)],
        None => selected(s),
    };
    if ids.is_empty() {
        return Err(EngineError::Other("no layer selected".into()));
    }
    let name = p.get("name").and_then(Value::as_str).map(str::to_string);
    let missing = ids[0];
    let gid = s.edit("Group Layers", |doc, active| {
        let ids = top_level(doc, &ids);
        let top = *ids.last().ok_or(EngineError::NoLayer(missing))?;
        let name = name.unwrap_or_else(|| doc.next_layer_name("Group"));
        let gid = doc.insert_above(Some(top), Layer::group(name, vec![]));
        let mut children = Vec::with_capacity(ids.len());
        for id in &ids {
            children.push(doc.remove(*id).ok_or(EngineError::NoLayer(*id))?);
        }
        *doc.layer_mut(gid).and_then(Layer::children_mut).ok_or(EngineError::NoLayer(gid))? = children;
        check_group_depth(doc, "Group Layers")?;
        *active = Some(gid);
        Ok(gid)
    })?;
    reselect(s, vec![gid], Some(gid));
    Ok(json!({ "layer": gid.0 }))
}

pub(super) fn merge_layers(s: &mut Session) -> Result<Value> {
    let sel = selected(s);
    if sel.len() < 2 {
        return s.execute("layer.mergeDown", json!({}));
    }
    let mid = s.edit("Merge Layers", |doc, active| {
        let ids = top_level(doc, &sel);
        let top_id = *ids.last().ok_or_else(|| EngineError::Other("Merge Layers needs two or more layers".into()))?;
        let top = doc.layer(top_id).ok_or(EngineError::NoLayer(top_id))?.clone();
        let mut solo = doc.clone();
        solo.layers = ids.iter().filter_map(|id| doc.layer(*id)).filter(|l| l.visible).cloned().collect();
        if solo.layers.is_empty() {
            return Err(EngineError::Other("the selected layers are all hidden".into()));
        }
        let reach = solo
            .layers
            .iter()
            .map(|l| {
                let bounds = photocraft_compose::layer_bounds(l, solo.bounds());
                let margin = if photocraft_compose::effects::has_effects(l) { photocraft_compose::effects::margin(l) } else { 0 };
                if bounds.is_empty() { bounds } else { bounds.inflate(margin) }
            })
            .fold(solo.bounds(), |a, b| a.union(&b));
        let area = solo.layers.iter().map(|l| photocraft_compose::composite_bounds(l, reach).unwrap_or(solo.bounds())).fold(Rect::EMPTY, |a, b| a.union(&b));
        let (w, h) = (u64::from(area.width()), u64::from(area.height()));
        if w.saturating_mul(h) > photocraft_compose::MAX_RENDER_PIXELS {
            let detail = format!("the merged layer would be {w} x {h} px, more than the {} px limit", photocraft_compose::MAX_RENDER_PIXELS);
            return Err(crate::allocation::error("merging layers", &detail));
        }
        let buf = photocraft_compose::render(&solo, area);
        let fmt = doc.pixel_format();
        let fmt = PixelFormat::new(fmt.mode, fmt.sample, true);
        let mut data = crate::allocation::capacity(buf.px.len().saturating_mul(fmt.channels()), "merging layers")?;
        data.extend(buf.px.iter().flat_map(|p| photocraft_raster::from_rgba(&fmt, *p)));
        let mut merged = Layer::raster(top.name.clone(), fmt);
        merged.locks = top.locks;
        let surf = crate::pixels_mut(&mut merged)?;
        surf.write_region(area, &data);
        surf.prune();
        let mid = merged.id;
        // Hidden selected layers are discarded, as in Photoshop.
        for id in &ids[..ids.len() - 1] {
            doc.remove(*id);
        }
        *doc.layer_mut(top_id).ok_or(EngineError::NoLayer(top_id))? = merged;
        *active = Some(mid);
        Ok(mid)
    })?;
    reselect(s, vec![mid], Some(mid));
    Ok(json!({ "layer": mid.0 }))
}

/// Delete Layer with several layers selected.
pub fn delete_selected(s: &mut Session) -> Result<Value> {
    let sel = selected(s);
    s.edit("Delete Layers", |doc, active| {
        let ids = top_level(doc, &sel);
        let below = ids.first().and_then(|id| {
            let order: Vec<LayerId> = doc.walk().into_iter().map(|(_, _, l)| l.id).collect();
            let i = order.iter().position(|x| x == id)?;
            order[..i].iter().rev().find(|x| !sel.contains(x)).copied()
        });
        for id in &ids {
            doc.remove(*id).ok_or(EngineError::NoLayer(*id))?;
        }
        if doc.layers.is_empty() {
            return Err(EngineError::Other("a document must keep at least one layer".into()));
        }
        *active = below.filter(|b| doc.layer(*b).is_some()).or_else(|| doc.top_layer());
        Ok(())
    })?;
    Ok(json!({"deleted": sel.len()}))
}

/// Duplicate Layer with several layers selected: the copies of sibling layers form one block above
/// the topmost selected original, in the originals' order, as Photoshop does; a selection spanning
/// groups keeps each copy directly above its original, so no copy leaves its group, and so does a
/// clipped layer copied without its base, so the copy keeps that base. The copies become the
/// selection.
pub fn duplicate_selected(s: &mut Session) -> Result<Value> {
    let sel = selected(s);
    let old_active = s.active().and_then(|d| d.active_layer);
    let (copies, active) = s.edit("Duplicate Layers", |doc, active| {
        let ids = top_level(doc, &sel);
        let block = same_siblings(doc, &ids)
            && ids.iter().all(|id| doc.layer(*id).is_none_or(|l| !l.clipped || clip_base(doc, *id).is_some_and(|base| ids.contains(&base))));
        let mut above = ids.last().copied();
        let mut copies = Vec::new();
        let mut new_active = None;
        for id in ids {
            let mut dup = doc.layer(id).ok_or(EngineError::NoLayer(id))?.duplicate();
            dup.name = format!("{} copy", dup.name);
            let nid = doc.insert_above(if block { above } else { Some(id) }, dup);
            if block {
                above = Some(nid);
            }
            if Some(id) == old_active {
                new_active = Some(nid);
            }
            copies.push(nid);
        }
        let a = new_active.or(copies.last().copied());
        *active = a;
        Ok((copies, a))
    })?;
    let out = copies.iter().map(|l| l.0).collect::<Vec<_>>();
    reselect(s, copies, active);
    Ok(json!({"layers": out}))
}

/// Show/hide every selected layer in one step.
pub fn set_visible_selected(s: &mut Session, visible: bool) -> Result<Value> {
    let sel = selected(s);
    s.edit(if visible { "Show Layers" } else { "Hide Layers" }, |doc, _| {
        for id in &sel {
            doc.layer_mut(*id).ok_or(EngineError::NoLayer(*id))?.visible = visible;
        }
        Ok(())
    })?;
    Ok(Value::Null)
}
