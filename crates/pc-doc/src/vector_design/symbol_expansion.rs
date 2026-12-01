//! Shared, data-only symbol projection using ordinary Layer objects, not a second document tree.
//! Transforms accompany the projected layer IDs; rendering/export applies each exactly once.
use super::symbol_validation::{self as validation, Result};
use crate::{Affine, Document, Group, Layer, LayerContent, LayerId, SymbolDef};
use std::collections::BTreeMap;

#[derive(Clone, Debug)]
pub struct Expansion {
    pub layers: Vec<Layer>,
    pub transforms: BTreeMap<u64, Affine>,
}
fn project(
    layers: &[Layer],
    symbols: &BTreeMap<u64, &SymbolDef>,
    inherited: Affine,
    template: bool,
    transforms: &mut BTreeMap<u64, Affine>,
) -> Result<Vec<Layer>> {
    layers
        .iter()
        .map(|source| {
            let mut layer = source.clone();
            if template {
                layer.id = LayerId::fresh();
                layer.psd_id = None;
                layer.link_group = None;
            }
            validation::affine(inherited)?;
            transforms.insert(layer.id.0, inherited);
            layer.content = match &source.content {
                LayerContent::Symbol(instance) => {
                    let def = symbols.get(&instance.symbol.0).ok_or_else(|| validation::error("missing symbol"))?;
                    let a = inherited.mul(&instance.transform);
                    validation::affine(a)?;
                    LayerContent::Group(Group {
                        children: project(&def.layers, symbols, a, true, transforms)?,
                        expanded: true,
                        artboard: None,
                        isolation: crate::GroupIsolation::Auto,
                    })
                }
                LayerContent::Group(g) => LayerContent::Group(Group {
                    children: project(&g.children, symbols, inherited, template, transforms)?,
                    expanded: g.expanded,
                    artboard: g.artboard.clone(),
                    isolation: g.isolation,
                }),
                content => content.clone(),
            };
            Ok(layer)
        })
        .collect()
}
/// Export adapters and scaled display consume this public projection.
/// The outer instance's blend/masks/effects stay on its isolated ordinary group.
pub fn expand(doc: &Document, layers: &[Layer]) -> Result<Expansion> {
    validation::document(doc)?;
    validation::validate_selection(&doc.symbols, layers)?;
    let mut transforms = BTreeMap::new();
    let defs = doc.symbols.iter().map(|s| (s.id.0, s)).collect();
    let layers = project(layers, &defs, Affine::IDENTITY, false, &mut transforms)?;
    Ok(Expansion { layers, transforms })
}

