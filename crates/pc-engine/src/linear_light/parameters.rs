//! The colours adjustments keep among their parameters. A document stores them like
//! its pixels, because they are painted without a further conversion; commands, dialogs and
//! `document.inspect` give and show them as picked.

use std::borrow::Cow;

use photocraft_color::Color;
use photocraft_doc::{Adjustment, Document, Layer, LayerContent};
use serde_json::Value;

use super::{linear_tag, picking, storing};
use crate::Result;
use crate::adjust_params::{from_params, to_params};
use crate::image_cmds::for_each_layer;

/// Applies `f` to the colours of an adjustment. Photo Filter decodes its colour itself, so that
/// one stays as picked in every document.
pub(super) fn adjustment_colors(adjustment: &mut Adjustment, f: &mut impl FnMut(&mut Color)) {
    let colors: &mut dyn Iterator<Item = &mut [f32; 3]> = match adjustment {
        Adjustment::GradientMap { stops, .. } => &mut stops.iter_mut().map(|(_, c)| c),
        Adjustment::BlackWhite { tint, .. } => &mut tint.iter_mut(),
        _ => return,
    };
    for rgb in colors {
        let mut c = Color::rgba(rgb[0], rgb[1], rgb[2], 1.0);
        f(&mut c);
        *rgb = c.to_rgb();
    }
}

/// [`from_params`] for an adjustment of the pixels of `doc`: the colours in `p` are picked.
pub fn adjustment_from_params(doc: &Document, kind: &str, p: &Value, base: Option<&Adjustment>) -> Result<Adjustment> {
    let base = base.map(|base| {
        let mut base = base.clone();
        adjustment_colors(&mut base, &mut picking(doc));
        base
    });
    let mut adjustment = from_params(kind, p, base.as_ref(), doc.mode)?;
    adjustment_colors(&mut adjustment, &mut storing(doc));
    Ok(adjustment)
}

/// [`to_params`] for an adjustment `doc` stores, with its colours as picked.
pub fn adjustment_params(doc: &Document, adjustment: &Adjustment) -> Value {
    let mut adjustment = adjustment.clone();
    adjustment_colors(&mut adjustment, &mut picking(doc));
    to_params(&adjustment)
}

/// The layers of `doc` with the colours of their adjustments as picked.
pub(crate) fn picked_layers(doc: &Document) -> Cow<'_, [Layer]> {
    if linear_tag(doc).is_none() {
        return Cow::Borrowed(&doc.layers);
    }
    let mut layers = doc.layers.clone();
    for_each_layer(&mut layers, &mut |layer| recorded_colors(layer, &mut picking(doc)));
    Cow::Owned(layers)
}

/// Applies `f` to the colours the adjustment of `layer` records.
pub(super) fn recorded_colors(layer: &mut Layer, f: &mut impl FnMut(&mut Color)) {
    if let LayerContent::Adjustment(adjustment) = &mut layer.content {
        adjustment_colors(adjustment, f);
    }
}
