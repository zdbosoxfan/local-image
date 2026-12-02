//! Which layers Layers to Files writes and how each file is numbered. Groups are walked, as the
//! reference walks them: a group gets no file, every layer in it does, numbered
//! `<group index>s_<index in group>` (one `<index>s_` per level, so two groups deep is
//! `0000s_0000s_0000`). Art layers and groups are counted separately at each level, top to
//! bottom, and a skipped layer keeps its number. With Visible Layers Only, the layers of a hidden
//! group are skipped too.

use photocraft_doc::{Layer, LayerContent};

use crate::{EngineError, Result};

/// How deep [`plan`] follows groups before refusing the document.
const MAX_GROUP_DEPTH: usize = 128;

/// One layer Layers to Files writes: the layer, its groups (outermost first) and its number.
pub(super) struct PlannedLayer<'a> {
    layer: &'a Layer,
    groups: Vec<&'a Layer>,
    pub number: String,
}

impl PlannedLayer<'_> {
    pub fn name(&self) -> &str {
        &self.layer.name
    }

    /// The layer, shown and unclipped, inside its groups, each shown and holding only the next
    /// one in.
    pub fn isolated(&self) -> Layer {
        let mut only = self.layer.clone();
        only.visible = true;
        only.clipped = false;
        for group in self.groups.iter().rev() {
            let mut g = (*group).clone();
            g.visible = true;
            g.clipped = false;
            if let Some(children) = g.children_mut() {
                *children = vec![only];
            }
            only = g;
        }
        only
    }
}

/// The layers of `layers` (bottom first, as stored) to write, top to bottom.
pub(super) fn plan(layers: &[Layer], visible_only: bool) -> Result<Vec<PlannedLayer<'_>>> {
    let mut planned = Vec::new();
    walk(layers, &mut Vec::new(), "", visible_only, &mut planned)?;
    Ok(planned)
}

/// One level of [`plan`]; `path` is the group part of the number so far.
fn walk<'a>(layers: &'a [Layer], groups: &mut Vec<&'a Layer>, path: &str, visible_only: bool, planned: &mut Vec<PlannedLayer<'a>>) -> Result<()> {
    if groups.len() > MAX_GROUP_DEPTH {
        return Err(EngineError::Other(format!("Layers to Files: groups nested more than {MAX_GROUP_DEPTH} deep")));
    }
    let (mut art, mut group) = (0usize, 0usize);
    for l in layers.iter().rev() {
        if let Some(children) = l.children() {
            let number = group;
            group += 1;
            if !l.visible && visible_only {
                continue;
            }
            groups.push(l);
            let r = walk(children, groups, &format!("{path}{number:04}s_"), visible_only, planned);
            groups.pop();
            r?;
            continue;
        }
        let number = format!("{path}{art:04}");
        art += 1;
        if (!l.visible && visible_only) || matches!(l.content, LayerContent::Adjustment(_)) {
            continue;
        }
        planned.push(PlannedLayer { layer: l, groups: groups.clone(), number });
    }
    Ok(())
}
