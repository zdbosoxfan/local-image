//! Multi-layer selection and the commands that act on it: ⌘/⇧-click selection, Select › All /
//! Deselect / Find Layers, Layer › Align and Distribute, Link Layers, Merge Layers, Group from
//! Layers, Arrange › Reverse, Lock Layers and Rename Layer.
//!
//! The selection itself lives in [`DocState::selected_layers`] (UI state, like the active layer):
//! changing it never adds a history step. Every structural change below is one history step.

use photocraft_color::PixelFormat;
use photocraft_doc::{Document, Layer, LayerContent, LayerId};
use photocraft_geom::Rect;
use serde_json::{Value, json};

use crate::commands::{CommandSpec, int_i32};
use crate::{DocState, EngineError, Result, Session};
mod align;
mod damage;
mod moves;
mod selection;
mod structure;
use align::{align, distribute};
pub use damage::{layer_bounds, layers_damage};
pub(crate) use damage::{note_damage, step_damage};
use moves::link_groups;
#[cfg(test)]
pub(crate) use moves::with_links;
pub(crate) use moves::{move_layers, shift_surface};
pub use moves::{move_targets, moved, translate};
use selection::{doc_state, find_layers, select_all_layers, select_linked};
pub(crate) use selection::{reselect, top_level};
pub use selection::{select, selected, set_selection};
pub(crate) use structure::check_group_depth;
pub use structure::{delete_selected, duplicate_selected, group_layers, set_visible_selected};
use structure::{link_layers, lock_layers, merge_layers, rename_layer, reverse};

fn is_locked_background(l: &Layer) -> bool {
    l.name == "Background" && l.locks.transparency && matches!(l.content, LayerContent::Raster(_))
}

// Enabled predicates

fn has_layer(s: &Session) -> std::result::Result<(), String> {
    if selected(s).is_empty() { Err("no layer selected".into()) } else { Ok(()) }
}
fn has_doc(s: &Session) -> std::result::Result<(), String> {
    doc_state(s).map(|_| ())
}
fn two_plus(s: &Session) -> std::result::Result<(), String> {
    if selected(s).len() >= 2 { Ok(()) } else { Err("select two or more layers".into()) }
}
fn can_align(s: &Session) -> std::result::Result<(), String> {
    let d = doc_state(s)?;
    match d.selected_layers().len() {
        0 => Err("no layer selected".into()),
        // Photoshop aligns a single layer to the canvas (or to an active selection); 2+ align to each other.
        _ => Ok(()),
    }
}
fn can_distribute(s: &Session) -> std::result::Result<(), String> {
    if selected(s).len() >= 3 { Ok(()) } else { Err("select three or more layers to distribute".into()) }
}
fn can_link(s: &Session) -> std::result::Result<(), String> {
    let d = doc_state(s)?;
    let sel = d.selected_layers();
    match sel.len() {
        0 => Err("no layer selected".into()),
        1 if d.doc.layer(sel[0]).is_none_or(|l| l.link_group.is_none()) => Err("select two or more layers to link".into()),
        _ => Ok(()),
    }
}
fn has_linked(s: &Session) -> std::result::Result<(), String> {
    let d = doc_state(s)?;
    if link_groups(&d.doc, &d.selected_layers()).is_empty() { Err("the selected layers are not linked".into()) } else { Ok(()) }
}

fn bad(cmd: &str, msg: impl Into<String>) -> EngineError {
    EngineError::BadParams { cmd: cmd.into(), msg: msg.into() }
}

/// A transient Alt-drag document. Copies share their immutable pixel tiles with the originals;
/// creating this preview does not edit a session or its history/journal. Linked targets are
/// copied together, with links remapped so moving the copies cannot move their originals.
pub fn duplicated_for_move(doc: &Document, roots: &[LayerId], active: Option<LayerId>) -> Result<(Document, Vec<LayerId>, Option<LayerId>)> {
    let ids = move_targets(doc, roots);
    if ids.is_empty() {
        return Err(EngineError::Other("no active layer".into()));
    }
    let mut out = doc.clone();
    let mut copies = Vec::new();
    let mut next_active = None;
    let mut links = std::collections::BTreeMap::new();
    let mut used_links: std::collections::BTreeSet<u64> = doc.walk().iter().filter_map(|(_, _, l)| l.link_group).collect();
    let mut next_link = 0;
    fn remap(l: &mut Layer, links: &mut std::collections::BTreeMap<u64, u64>, next: &mut u64, used: &mut std::collections::BTreeSet<u64>) -> Result<()> {
        if let Some(g) = l.link_group {
            let mapped = match links.get(&g) {
                Some(mapped) => *mapped,
                None => {
                    loop {
                        *next = next.checked_add(1).ok_or_else(|| EngineError::Other("too many layer link groups".into()))?;
                        if used.insert(*next) {
                            break;
                        }
                    }
                    links.insert(g, *next);
                    *next
                }
            };
            l.link_group = Some(mapped);
        }
        if let Some(children) = l.children_mut() {
            for c in children {
                remap(c, links, next, used)?;
            }
        }
        Ok(())
    }
    for id in ids {
        let mut l = doc.layer(id).ok_or(EngineError::NoLayer(id))?.duplicate();
        l.name = format!("{} copy", l.name);
        remap(&mut l, &mut links, &mut next_link, &mut used_links)?;
        let new_id = out.insert_above(Some(id), l);
        if Some(id) == active {
            next_active = Some(new_id);
        }
        copies.push(new_id);
    }
    next_active = next_active.or(copies.last().copied());
    Ok((out, copies, next_active))
}

// Structural commands

/// A [`Layer::link_group`] id no layer uses yet: one above the highest stored id, or, when a loaded
/// file already holds `u64::MAX` (#961), the smallest free id from 1. Never wraps, so a new link
/// can't join an unrelated group. `None` only if every id is taken. (Upstream 0954b8c0 keeps this
/// as `Document::unused_link_group` in pc-doc, which is not ours to edit.)
fn unused_link_group(doc: &Document) -> Option<u64> {
    let mut used: Vec<u64> = doc.walk().iter().filter_map(|(_, _, l)| l.link_group).collect();
    used.sort_unstable();
    used.dedup();
    if let Some(next) = used.last().map_or(Some(1), |g| g.checked_add(1)) {
        return Some(next);
    }
    let mut free = 1u64;
    for g in used {
        if g > free {
            break;
        }
        if g == free {
            free = free.checked_add(1)?;
        }
    }
    Some(free)
}

/// The layer a clipped `id` clips to: the nearest unclipped layer below it among its siblings.
fn clip_base(doc: &Document, id: LayerId) -> Option<LayerId> {
    let path = doc.path_of(id)?;
    let (&idx, parent) = path.split_last()?;
    let siblings = if parent.is_empty() { &doc.layers[..] } else { doc.layer_at(parent)?.children()? };
    siblings[..idx].iter().rev().find(|l| !l.clipped).map(|l| l.id)
}

/// True when two or more layers in `ids` all share one parent. Fewer than two ids, or an id that
/// is not in `doc`, means false.
fn same_siblings(doc: &Document, ids: &[LayerId]) -> bool {
    let [first, rest @ ..] = ids else { return false };
    let Some(mut parent) = doc.path_of(*first) else { return false };
    parent.pop();
    !rest.is_empty()
        && rest.iter().all(|id| {
            let Some(mut path) = doc.path_of(*id) else { return false };
            path.pop();
            path == parent
        })
}

/// Is more than one layer selected (so single-layer commands should act on the whole set)?
pub fn multi(s: &Session, p: &Value) -> bool {
    p.get("layer").is_none() && selected(s).len() > 1
}

// Registry

pub fn specs() -> Vec<CommandSpec> {
    macro_rules! spec {
        ($id:expr, $label:expr, $menu:expr, $sc:expr, $params:expr, $enabled:expr, $run:expr) => {
            CommandSpec { id: $id, label: $label, menu: $menu, shortcut: $sc, params: $params, enabled: $enabled, journal: true, run: $run }
        };
    }
    const ALIGN: &str = r##"{"to":"auto|layers|selection|canvas"="auto"} (auto: the selection bounds with one layer and an active selection, else the selected layers' bounds)"##;
    vec![
        spec!("select.allLayers", "All Layers", &["Select"], Some("Cmd+Alt+A"), "{}", has_doc, |s, _| select_all_layers(s)),
        spec!("select.deselectLayers", "Deselect Layers", &["Select"], None, "{}", has_layer, |s, _| {
            set_selection(s, Vec::new(), None, None)?;
            if let Some(st) = s.active_mut() {
                st.active_layer = None;
                st.selected_layers.clear();
            }
            Ok(Value::Null)
        }),
        spec!("select.findLayers", "Find Layers", &["Select"], Some("Cmd+Alt+Shift+F"), r##"{"name":str (case-insensitive substring)}"##, has_doc, find_layers),
        spec!("layer.selectLinkedLayers", "Select Linked Layers", &["Layer"], None, "{}", has_linked, |s, _| select_linked(s)),
        spec!("layer.align.topEdges", "Top Edges", &["Layer", "Align"], None, ALIGN, can_align, |s, p| align(s, p, "topEdges")),
        spec!("layer.align.verticalCenters", "Vertical Centers", &["Layer", "Align"], None, ALIGN, can_align, |s, p| align(s, p, "verticalCenters")),
        spec!("layer.align.bottomEdges", "Bottom Edges", &["Layer", "Align"], None, ALIGN, can_align, |s, p| align(s, p, "bottomEdges")),
        spec!("layer.align.leftEdges", "Left Edges", &["Layer", "Align"], None, ALIGN, can_align, |s, p| align(s, p, "leftEdges")),
        spec!("layer.align.horizontalCenters", "Horizontal Centers", &["Layer", "Align"], None, ALIGN, can_align, |s, p| align(s, p, "horizontalCenters")),
        spec!("layer.align.rightEdges", "Right Edges", &["Layer", "Align"], None, ALIGN, can_align, |s, p| align(s, p, "rightEdges")),
        spec!("layer.distribute.topEdges", "Top Edges", &["Layer", "Distribute"], None, "{}", can_distribute, |s, _| distribute(s, "topEdges")),
        spec!("layer.distribute.verticalCenters", "Vertical Centers", &["Layer", "Distribute"], None, "{}", can_distribute, |s, _| distribute(
            s,
            "verticalCenters"
        )),
        spec!("layer.distribute.bottomEdges", "Bottom Edges", &["Layer", "Distribute"], None, "{}", can_distribute, |s, _| distribute(s, "bottomEdges")),
        spec!("layer.distribute.leftEdges", "Left Edges", &["Layer", "Distribute"], None, "{}", can_distribute, |s, _| distribute(s, "leftEdges")),
        spec!("layer.distribute.horizontalCenters", "Horizontal Centers", &["Layer", "Distribute"], None, "{}", can_distribute, |s, _| distribute(
            s,
            "horizontalCenters"
        )),
        spec!("layer.distribute.rightEdges", "Right Edges", &["Layer", "Distribute"], None, "{}", can_distribute, |s, _| distribute(s, "rightEdges")),
        spec!(
            "layer.distribute.horizontally",
            "Horizontally",
            &["Layer", "Distribute"],
            None,
            "{} (equal horizontal gaps)",
            can_distribute,
            |s, _| distribute(s, "horizontally")
        ),
        spec!("layer.distribute.vertically", "Vertically", &["Layer", "Distribute"], None, "{} (equal vertical gaps)", can_distribute, |s, _| distribute(
            s,
            "vertically"
        )),
        spec!("layer.linkLayers", "Link Layers", &["Layer"], None, "{} (toggles: unlinks when the selection is already one link group)", can_link, |s, _| {
            link_layers(s)
        }),
        spec!("layer.mergeLayers", "Merge Layers", &["Layer"], Some("Cmd+E"), "{} (one layer selected: Merge Down)", has_layer, |s, _| merge_layers(s)),
        spec!("layer.new.groupFromLayers", "Group from Layers…", &["Layer", "New"], None, r##"{"name":str?}"##, has_layer, group_layers),
        spec!("layer.arrange.reverse", "Reverse", &["Layer", "Arrange"], None, "{}", two_plus, |s, _| reverse(s)),
        spec!(
            "layer.lockLayers",
            "Lock Layers…",
            &["Layer"],
            None,
            r##"{"transparency":bool?,"pixels":bool?,"position":bool?,"artboard":bool?,"all":bool?} (none given: toggle lock all)"##,
            has_layer,
            lock_layers
        ),
        spec!("layer.renameLayer", "Rename Layer", &["Layer"], None, r##"{"layer":id?,"name":str}"##, has_layer, rename_layer),
    ]
}

#[cfg(test)]
mod tests;
