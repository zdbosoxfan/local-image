//! The colours adjustments and filters keep among their parameters. A document stores them like
//! its pixels, because they are painted without a further conversion; commands, dialogs and
//! `document.inspect` give and show them as picked.

use std::borrow::Cow;

use photocraft_algo::NEON_DEFAULT;
use photocraft_color::Color;
use photocraft_doc::{Adjustment, Document, Layer, LayerContent};
use serde_json::{Value, json};

use super::{holds_linear_light, linear_tag, picking, storing};
use crate::Result;
use crate::adjust_params::{BW_TINT, from_params, to_params};
use crate::commands::parse_color;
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

/// Applies `f` to every colour among the `params` of filter `command`, and to the picked default
/// of one that is left out and is neither black nor white.
pub(super) fn filter_colors(command: &str, params: &mut Value, f: &mut impl FnMut(&mut Color)) {
    let neon = |effect: &Value| effect["filter"] == "neonGlow";
    let (key, default) = match command {
        "image.adjustments.blackWhite" if params["tint"] == true => ("tintColor", json!(BW_TINT)),
        "filter.gallery.neonGlow" => ("glowColor", json!(NEON_DEFAULT)),
        "filter.filterGallery" if params["effects"].as_array().is_some_and(|e| e.iter().any(neon)) => ("glowColor", json!(NEON_DEFAULT)),
        _ => ("", Value::Null),
    };
    if !key.is_empty()
        && let Value::Object(params) = params
    {
        params.entry(key).or_insert(default);
    }
    let mut map = |v: Option<&mut Value>| {
        let Some(v) = v else { return };
        let Some([r, g, b, a]) = parse_color(v) else { return };
        let mut c = Color::rgba(r, g, b, a);
        f(&mut c);
        let [r, g, b] = c.to_rgb();
        // A light's colour is read as exactly three numbers.
        *v = if v.as_array().is_some_and(|v| v.len() == 3) { json!([r, g, b]) } else { json!([r, g, b, a]) };
    };
    match command {
        "image.adjustments.blackWhite" => map(params.get_mut("tintColor")),
        "image.adjustments.gradientMap" => {
            for stop in params.get_mut("stops").and_then(Value::as_array_mut).into_iter().flatten() {
                map(if stop.is_array() { stop.get_mut(1) } else { stop.get_mut("color") });
            }
        }
        "filter.lensCorrection" => map(params.get_mut("edgeColor")),
        "filter.render.lightingEffects" => {
            map(params.get_mut("color"));
            for light in params.get_mut("lights").and_then(Value::as_array_mut).into_iter().flatten() {
                map(light.get_mut("color"));
            }
        }
        _ if crate::filters_ext::uses_colours(command) => {
            const KEYS: [&str; 3] = ["foreground", "background", "glowColor"];
            KEYS.iter().for_each(|k| map(params.get_mut(k)));
            for effect in params.get_mut("effects").and_then(Value::as_array_mut).into_iter().flatten() {
                let of_effect = if effect["params"].is_object() { &mut effect["params"] } else { effect };
                KEYS.iter().for_each(|k| map(of_effect.get_mut(k)));
            }
        }
        _ => {}
    }
}

/// The parameters of filter `command`, given with picked colours, as `doc` records them.
pub(crate) fn stored_filter(doc: &Document, command: &str, mut params: Value) -> Value {
    if holds_linear_light(doc) {
        filter_colors(command, &mut params, &mut storing(doc));
    }
    params
}

/// The parameters `doc` records for filter `command`, with their colours as picked: the inverse of
/// [`stored_filter`].
pub fn picked_filter(doc: &Document, command: &str, mut params: Value) -> Value {
    if holds_linear_light(doc) {
        filter_colors(command, &mut params, &mut picking(doc));
    }
    params
}

/// The layers of `doc` with the colours of their adjustments and smart filters as picked.
pub(crate) fn picked_layers(doc: &Document) -> Cow<'_, [Layer]> {
    if linear_tag(doc).is_none() {
        return Cow::Borrowed(&doc.layers);
    }
    let mut layers = doc.layers.clone();
    for_each_layer(&mut layers, &mut |layer| recorded_colors(layer, &mut picking(doc)));
    Cow::Owned(layers)
}

/// Applies `f` to the colours the adjustment or the smart filters of `layer` record.
pub(super) fn recorded_colors(layer: &mut Layer, f: &mut impl FnMut(&mut Color)) {
    match &mut layer.content {
        LayerContent::Adjustment(adjustment) => adjustment_colors(adjustment, f),
        LayerContent::Smart(smart) => smart.smart_filters.iter_mut().for_each(|filter| filter_colors(&filter.command, &mut filter.params, f)),
        _ => {}
    }
}
