//! V1 constructive geometry commands, one journaled history step per gesture.
//! Paths use pc-doc data and pc-vector caches; the calculation kernel is pc-pathops.
//! Layer inputs are ordered by document stacking (bottom to top), independently of ID order.

use crate::{
    EngineError, Result, Session,
    commands::CommandSpec,
    vector_cmds::{SHAPE_BLOCKS, bad, has_doc, refresh_shape},
};
use photocraft_doc::{Layer, LayerContent, LayerId, Path, PathOp};
use photocraft_pathops as ops;
use serde_json::{Value, json};

#[derive(Clone, Copy)]
enum Operation {
    Boolean,
    Pathfinder,
    Outline,
    Offset,
    Simplify,
    Smooth,
    Reverse,
    Join,
    Split,
    Finish,
}

fn selected(s: &Session, p: &Value, cmd: &str) -> Result<Vec<Layer>> {
    let st = s.active().ok_or(EngineError::NoDocument)?;
    let ids: Vec<LayerId> = match p.get("layers") {
        Some(v) => v
            .as_array()
            .ok_or_else(|| bad(cmd, "layers must be an array"))?
            .iter()
            .map(|v| v.as_u64().map(LayerId).ok_or_else(|| bad(cmd, "layer IDs must be unsigned integers")))
            .collect::<Result<_>>()?,
        None => st.selected_layers(),
    };
    if ids.is_empty() {
        return Err(bad(cmd, "select at least one shape layer"));
    }
    let mut positioned = Vec::new();
    for id in ids {
        if positioned.iter().any(|(_, l): &(Vec<usize>, Layer)| l.id == id) {
            return Err(bad(cmd, "duplicate layer ID"));
        }
        let layer = st.doc.layer(id).ok_or(EngineError::NoLayer(id))?;
        if !matches!(layer.content, LayerContent::Shape(_)) {
            return Err(bad(cmd, "all inputs must be shape layers"));
        }
        if st.doc.effective_locks(id).all {
            return Err(bad(cmd, format!("layer {} is locked", id.0)));
        }
        let at = st.doc.path_of(id).ok_or(EngineError::NoLayer(id))?;
        positioned.push((at, layer.clone()));
    }
    positioned.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(positioned.into_iter().map(|(_, l)| l).collect())
}
fn number(p: &Value, k: &str, default: f64, cmd: &str) -> Result<f64> {
    let v = match p.get(k) {
        Some(v) => v.as_f64().ok_or_else(|| bad(cmd, format!("{k} must be a number")))?,
        None => default,
    };
    if v.is_finite() { Ok(v) } else { Err(bad(cmd, format!("{k} must be finite"))) }
}
fn index(p: &Value, k: &str, cmd: &str) -> Result<usize> {
    match p.get(k) {
        Some(v) => v.as_u64().and_then(|v| usize::try_from(v).ok()).ok_or_else(|| bad(cmd, format!("{k} must be an index"))),
        None => Ok(0),
    }
}
fn bool_op(p: &Value, cmd: &str) -> Result<Option<ops::BoolOp>> {
    Ok(
        match match p.get("op") {
            None => "add",
            Some(v) => v.as_str().ok_or_else(|| bad(cmd, "op must be add|subtract|intersect|xor|divide"))?,
        } {
            "add" => Some(ops::BoolOp::Union),
            "subtract" => Some(ops::BoolOp::Difference),
            "intersect" => Some(ops::BoolOp::Intersect),
            "xor" => Some(ops::BoolOp::Xor),
            "divide" => None,
            _ => return Err(bad(cmd, "op must be add|subtract|intersect|xor|divide")),
        },
    )
}
fn join_option(p: &Value, cmd: &str) -> Result<ops::Join> {
    let invalid = || bad(cmd, "join must be miter|round|bevel");
    let join = match p.get("join") {
        None => "miter",
        Some(v) => v.as_str().ok_or_else(invalid)?,
    };
    Ok(match join {
        "miter" => ops::Join::Miter,
        "round" => ops::Join::Round,
        "bevel" => ops::Join::Bevel,
        _ => return Err(invalid()),
    })
}
/// The Pathfinder operation and the name its results take.
fn pathfinder_op(p: &Value, cmd: &str) -> Result<(ops::PathfinderOp, &'static str)> {
    let invalid = || bad(cmd, "op must be trim|merge|crop|outline|minusBack");
    let op = match p.get("op") {
        None => "trim",
        Some(v) => v.as_str().ok_or_else(invalid)?,
    };
    Ok(match op {
        "trim" => (ops::PathfinderOp::Trim, "Trim"),
        "merge" => (ops::PathfinderOp::Merge, "Merge"),
        "crop" => (ops::PathfinderOp::Crop, "Crop"),
        "outline" => (ops::PathfinderOp::Outline, "Outline"),
        "minusBack" => (ops::PathfinderOp::MinusBack, "Minus Back"),
        _ => return Err(invalid()),
    })
}
fn generated_result_name(operation: Operation, p: &Value, cmd: &str) -> Result<Option<String>> {
    if !matches!(operation, Operation::Boolean | Operation::Pathfinder) {
        return Ok(None);
    }
    if let Some(value) = p.get("name").filter(|v| !v.is_null()) {
        let name = value.as_str().ok_or_else(|| bad(cmd, "name must be a string"))?;
        if !name.trim().is_empty() {
            return Ok(Some(name.to_owned()));
        }
    }
    // Name results after the Vector Geometry button that made them, so a Divide's pieces
    // read "Divide" instead of repeating the first source's name. "Add" reads as a command, so its
    // result is the noun "Union". Absent/blank optional names never produce an unnamed layer.
    let name = match operation {
        Operation::Boolean => match bool_op(p, cmd)? {
            Some(ops::BoolOp::Union) => "Union",
            Some(ops::BoolOp::Difference) => "Subtract",
            Some(ops::BoolOp::Intersect) => "Intersect",
            Some(ops::BoolOp::Xor) => "Xor",
            None => "Divide",
        },
        Operation::Pathfinder => pathfinder_op(p, cmd)?.1,
        _ => return Ok(None),
    };
    Ok(Some(name.into()))
}
fn run(s: &mut Session, p: &Value, operation: Operation, cmd: &str, label: &str) -> Result<Value> {
    let input = selected(s, p, cmd)?;
    let result_name = generated_result_name(operation, p, cmd)?;
    if matches!(operation, Operation::Outline) {
        return outline_layers(s, &input, label);
    }
    let paths: Vec<Path> = input
        .iter()
        .filter_map(|l| match &l.content {
            LayerContent::Shape(sh) => Some(sh.path.clone()),
            _ => None,
        })
        .collect();
    let error = |e: ops::PathOpsError| bad(cmd, e.to_string());
    let clip = s.active().ok_or(EngineError::NoDocument)?.doc.bounds();
    let clip = ops::geom::Rect::new(f64::from(clip.x0), f64::from(clip.y0), f64::from(clip.x1), f64::from(clip.y1));
    let baked = || paths.iter().map(|p| ops::finish_compound(p, Some(clip)).map_err(error)).collect::<Result<Vec<_>>>();
    let keep = match p.get("keep_compound") {
        Some(v) => v.as_bool().ok_or_else(|| bad(cmd, "keep_compound must be boolean"))?,
        None => false,
    };
    let mut results: Vec<(usize, Path)> = Vec::new();
    let combine = matches!(operation, Operation::Boolean | Operation::Pathfinder | Operation::Join);
    // One gesture over many layers folds them through a growing result, so it spends one budget.
    let _budget = matches!(operation, Operation::Boolean | Operation::Pathfinder).then(ops::WorkBudget::begin);
    match operation {
        Operation::Boolean => {
            if paths.len() < 2 {
                return Err(bad(cmd, "boolean requires at least two shape layers"));
            }
            let op = bool_op(p, cmd)?;
            if keep && op.is_none() {
                return Err(bad(cmd, "divide cannot be a live compound"));
            }
            let paths = baked()?;
            if let Some(op) = op {
                let mut out = paths[0].clone();
                if keep && out.subpaths.is_empty() {
                    out.subpaths.push(photocraft_doc::Subpath::default());
                }
                for path in &paths[1..] {
                    if keep {
                        let operation = match op {
                            ops::BoolOp::Union => PathOp::Combine,
                            ops::BoolOp::Difference => PathOp::Subtract,
                            ops::BoolOp::Intersect => PathOp::Intersect,
                            ops::BoolOp::Xor => PathOp::Exclude,
                        };
                        if path.subpaths.is_empty() {
                            out.subpaths.push(photocraft_doc::Subpath { op: operation, ..Default::default() });
                        }
                        for (i, sp) in path.subpaths.iter().enumerate() {
                            let mut sp = sp.clone();
                            sp.op = if i == 0 { operation } else { PathOp::Join };
                            out.subpaths.push(sp);
                        }
                    } else {
                        out = ops::boolean(&out, path, op).map_err(error)?;
                    }
                }
                results.push((0, out));
            } else {
                let shapes: Vec<_> = paths.into_iter().enumerate().map(|(i, p)| ops::Shape::new(p, i as u64)).collect();
                results.extend(ops::pathfinder(ops::PathfinderOp::Divide, &shapes).map_err(error)?.into_iter().map(|s| (0, s.path)));
            }
        }
        Operation::Pathfinder => {
            if paths.len() < 2 {
                return Err(bad(cmd, "pathfinder requires at least two shape layers"));
            }
            let (op, _) = pathfinder_op(p, cmd)?;
            // Merge paint keys follow appearance equality. All results inherit the bottom layer's
            // appearance, as required by Local Image's Geometry contract.
            let mut keys = Vec::new();
            let shapes: Vec<_> = baked()?
                .into_iter()
                .enumerate()
                .map(|(i, path)| {
                    let sh = match &input[i].content {
                        LayerContent::Shape(s) => Some((&s.fill, &s.stroke)),
                        _ => None,
                    };
                    let key = keys.iter().position(|old| *old == sh).unwrap_or_else(|| {
                        keys.push(sh);
                        keys.len() - 1
                    });
                    ops::Shape::new(path, key as u64)
                })
                .collect();
            results.extend(ops::pathfinder(op, &shapes).map_err(error)?.into_iter().map(|s| (0, s.path)));
        }
        Operation::Join => {
            let tol = number(p, "tolerance", 0.5, cmd)?;
            results.push((0, ops::join(&paths, tol).map_err(error)?));
        }
        _ => {
            for (i, path) in paths.iter().enumerate() {
                let out = match operation {
                    Operation::Offset => {
                        let source = if path.inverted { ops::finish_compound(path, Some(clip)).map_err(error)? } else { path.clone() };
                        ops::offset_path(&source, number(p, "delta", 0.0, cmd)?, join_option(p, cmd)?, number(p, "miter", 4.0, cmd)?)
                    }
                    Operation::Simplify => ops::simplify(path, number(p, "tolerance", 0.5, cmd)?),
                    Operation::Smooth => ops::smooth(path, number(p, "amount", 0.5, cmd)?),
                    Operation::Reverse => ops::reverse(path),
                    Operation::Finish => ops::finish_compound(path, Some(clip)),
                    Operation::Split => {
                        let split = ops::split_at(path, index(p, "subpath", cmd)?, index(p, "segment", cmd)?, number(p, "t", 0.5, cmd)?).map_err(error)?;
                        results.extend(split.into_iter().map(|p| (i, p)));
                        continue;
                    }
                    _ => return Err(bad(cmd, "invalid operation")),
                }
                .map_err(error)?;
                results.push((i, out));
            }
        }
    }
    // All options and geometry have succeeded before the document is mutated.
    let ids = s.edit(label, |doc, active| {
        let snapshot = doc.clone();
        let mut first_for = std::collections::BTreeSet::new();
        let mut ids = Vec::new();
        let mut last_for = std::collections::BTreeMap::new();
        for (source, path) in results {
            let template = &input[source];
            let mut layer = template.clone();
            if let Some(name) = &result_name {
                layer.name = name.clone();
            }
            // Geometry results are curves: regenerating the source parameters would erase them.
            layer.vector.live_shape = None;
            layer.vector.corners.clear();
            let LayerContent::Shape(sh) = &mut layer.content else { return Err(bad(cmd, "shape missing")) };
            sh.path = path;
            sh.live = None;
            sh.psd_raw = None;
            if matches!(operation, Operation::Pathfinder) && p.get("op").and_then(Value::as_str) == Some("outline") {
                let paint = sh.fill.clone();
                sh.fill = None;
                if sh.stroke.is_none() {
                    sh.stroke = Some(photocraft_doc::ShapeStroke {
                        width: 1.0,
                        paint: paint.unwrap_or(photocraft_doc::Fill::Solid(photocraft_color::Color::BLACK)),
                        ..Default::default()
                    });
                }
            }
            layer.psd_blocks.retain(|(k, _)| !SHAPE_BLOCKS.contains(&k));
            refresh_shape(&snapshot, sh);
            if first_for.insert(source) {
                let id = template.id;
                *doc.layer_mut(id).ok_or(EngineError::NoLayer(id))? = layer;
                ids.push(id);
                last_for.insert(source, id);
            } else {
                layer.id = LayerId::fresh();
                let id = doc.insert_above(last_for.get(&source).copied(), layer);
                ids.push(id);
                last_for.insert(source, id);
            }
        }
        for (i, layer) in input.iter().enumerate() {
            if (combine && i != 0) || !first_for.contains(&i) {
                doc.remove(layer.id);
            }
        }
        *active = ids.first().copied();
        Ok(ids)
    })?;
    Ok(select_results(s, ids))
}

/// Select the operation's result layers and report their ids.
fn select_results(s: &mut Session, ids: Vec<LayerId>) -> Value {
    if let Some(st) = s.active_mut() {
        st.selected_layers = ids.clone();
        st.layer_anchor = ids.first().copied();
        st.history.set_current_layers(photocraft_ops::LayerTarget { active: st.active_layer, selected: ids.clone() });
    }
    json!({"layers":ids.iter().map(|id|id.0).collect::<Vec<_>>()})
}

/// Keep the original fill below its expanded stroke. An isolated group retains the original
/// layer opacity, masks and effects once, rather than applying them to each paint separately.
fn outline_layers(s: &mut Session, input: &[Layer], label: &str) -> Result<Value> {
    const CMD: &str = "path.outlineStroke";
    let doc = s.active().ok_or(EngineError::NoDocument)?.doc.clone();
    let mut plans = Vec::new();
    for original in input {
        if original.vector.appearance.is_some()
            || original.vector.live_shape.is_some()
            || !original.vector.corners.is_empty()
            || original.vector.clip.is_some()
            || !original.vector.effects.is_empty()
        {
            return Err(bad(CMD, "Use Expand Appearance to outline live or advanced strokes"));
        }
        let LayerContent::Shape(shape) = &original.content else {
            return Err(bad(CMD, "shape missing"));
        };
        let stroke = shape.stroke.as_ref().ok_or_else(|| bad(CMD, "outlineStroke requires a stroke on every input"))?;
        let path = ops::outline_stroke(&shape.path, stroke, photocraft_vector::DEFAULT_TOLERANCE).map_err(|e| bad(CMD, e.to_string()))?;
        let mut outlined = photocraft_doc::ShapeLayer { path, fill: Some(stroke.paint.clone()), ..Default::default() };
        refresh_shape(&doc, &mut outlined);
        let mut layer = original.clone();
        layer.vector.live_shape = None;
        layer.vector.corners.clear();
        layer.vector.appearance = None;
        layer.psd_blocks.retain(|(k, _)| !SHAPE_BLOCKS.contains(&k));
        let ids = if shape.fill.is_some() {
            let mut fill = shape.clone();
            fill.stroke = None;
            fill.live = None;
            fill.psd_raw = None;
            refresh_shape(&doc, &mut fill);
            let base = Layer::new(original.name.clone(), LayerContent::Shape(fill));
            let mut edge = Layer::new(original.name.clone(), LayerContent::Shape(outlined));
            edge.opacity = stroke.opacity;
            let ids = vec![base.id, edge.id];
            layer.content = LayerContent::Group(photocraft_doc::Group {
                children: vec![base, edge],
                expanded: true,
                artboard: None,
                isolation: photocraft_doc::GroupIsolation::Auto,
            });
            ids
        } else {
            layer.content = LayerContent::Shape(outlined);
            layer.opacity *= stroke.opacity;
            vec![layer.id]
        };
        plans.push((layer, ids));
    }
    let ids = s.edit(label, |doc, active| {
        let mut ids = Vec::new();
        for (layer, outputs) in plans {
            let id = layer.id;
            *doc.layer_mut(id).ok_or(EngineError::NoLayer(id))? = layer;
            ids.extend(outputs);
        }
        *active = ids.first().copied();
        Ok(ids)
    })?;
    Ok(select_results(s, ids))
}

pub fn specs() -> Vec<CommandSpec> {
    type Run = fn(&mut Session, &Value) -> Result<Value>;
    let commands: [(&str, &str, &str, Run); 10] = [
        (
            "path.boolean",
            "Boolean Paths",
            r#"{layers:[ids]?,op:add|subtract|intersect|xor|divide,keep_compound:false,name?:string} → {layers:[ids]}"#,
            |s, p| run(s, p, Operation::Boolean, "path.boolean", "Boolean Paths"),
        ),
        ("path.pathfinder", "Pathfinder", r#"{layers:[ids]?,op:trim|merge|crop|outline|minusBack,name?:string} → {layers:[ids]}"#, |s, p| {
            run(s, p, Operation::Pathfinder, "path.pathfinder", "Pathfinder")
        }),
        ("path.outlineStroke", "Outline Stroke", r#"{layers:[ids]?} → {layers:[ids]}"#, |s, p| {
            run(s, p, Operation::Outline, "path.outlineStroke", "Outline Stroke")
        }),
        ("path.offset", "Offset Path", r#"{layers:[ids]?,delta:px,join:miter|round|bevel,miter:4} → {layers:[ids]}"#, |s, p| {
            run(s, p, Operation::Offset, "path.offset", "Offset Path")
        }),
        ("path.simplify", "Simplify Paths", r#"{layers:[ids]?,tolerance:0.5} → {layers:[ids]}"#, |s, p| {
            run(s, p, Operation::Simplify, "path.simplify", "Simplify Paths")
        }),
        ("path.smooth", "Smooth Paths", r#"{layers:[ids]?,amount:0..1=0.5} → {layers:[ids]}"#, |s, p| {
            run(s, p, Operation::Smooth, "path.smooth", "Smooth Paths")
        }),
        ("path.reverse", "Reverse Paths", r#"{layers:[ids]?} → {layers:[ids]}"#, |s, p| run(s, p, Operation::Reverse, "path.reverse", "Reverse Paths")),
        ("path.join", "Join Paths", r#"{layers:[ids]?,tolerance:0.5} → {layers:[ids]}"#, |s, p| run(s, p, Operation::Join, "path.join", "Join Paths")),
        ("path.splitAt", "Split Path", r#"{layers:[ids]?,subpath:0,segment:0,t:0..1=0.5} → {layers:[ids]}"#, |s, p| {
            run(s, p, Operation::Split, "path.splitAt", "Split Path")
        }),
        ("path.finishCompound", "Finish Compound", r#"{layers:[ids]?} → {layers:[ids]}"#, |s, p| {
            run(s, p, Operation::Finish, "path.finishCompound", "Finish Compound")
        }),
    ];
    commands
        .into_iter()
        .map(|(id, label, params, run)| CommandSpec { id, label, params, run, menu: &[], shortcut: None, enabled: has_doc, journal: true })
        .collect()
}

#[cfg(test)]
mod validation_tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    #[test]
    fn boolean_multi_results_use_operation_or_explicit_name_and_undo_restores_sources() {
        let cases = [
            ("path.boolean", "divide", "Divide"),
            ("path.boolean", "add", "Union"),
            ("path.boolean", "subtract", "Subtract"),
            ("path.pathfinder", "merge", "Merge"),
        ];
        for ((cmd, op, generated), name) in cases.into_iter().flat_map(|case| [None, Some(""), Some("Authored result")].map(|name| (case, name))) {
            let mut doc =
                photocraft_doc::Document::new("names", photocraft_doc::Size::new(96, 96), photocraft_doc::ColorMode::Rgb, photocraft_doc::SampleType::U8);
            let mut ids = Vec::new();
            for (label, x) in [("Source A", 10.), ("Source B", 30.)] {
                let layer = Layer::new(
                    label,
                    LayerContent::Shape(photocraft_doc::ShapeLayer {
                        path: photocraft_vector::shapes::rect(x, 10., 40., 40.),
                        fill: Some(photocraft_doc::Fill::Solid(photocraft_doc::Color::BLACK)),
                        ..Default::default()
                    }),
                );
                ids.push(layer.id.0);
                doc.layers.push(layer);
            }
            let mut s = Session::new();
            s.add_document(doc, None);
            let before = s.active().unwrap().doc.clone();
            let mut p = json!({"layers":ids,"op":op});
            if let Some(name) = name {
                p["name"] = json!(name);
            }
            let result = s.execute(cmd, p).unwrap();
            let output = result["layers"].as_array().unwrap();
            assert!(if op == "divide" { output.len() > 1 } else { !output.is_empty() }, "{op}");
            for id in output {
                assert_eq!(
                    s.active().unwrap().doc.layer(LayerId(id.as_u64().unwrap())).unwrap().name,
                    name.filter(|n| !n.is_empty()).unwrap_or(generated),
                    "{op}"
                );
            }
            let after = s.active().unwrap().doc.clone();
            assert!(s.undo());
            assert_eq!(s.active().unwrap().doc, before);
            assert!(s.redo());
            assert_eq!(s.active().unwrap().doc, after);
        }
    }
    #[test]
    fn review_regression_boolean_operation_rejects_non_string_and_unknown_values() {
        assert_eq!(bool_op(&json!({}), "path.boolean").unwrap(), Some(ops::BoolOp::Union));
        for value in [json!(null), json!(true), json!(17), json!([]), json!({}), json!("bogus")] {
            assert!(bool_op(&json!({"op":value}), "path.boolean").is_err());
        }
    }

    #[test]
    fn boolean_budget_error_reaches_command_before_document_mutation() {
        let origin = photocraft_geom::Point::new(48.0, 48.0);
        let mut knots = Vec::with_capacity(4097);
        knots.push(photocraft_doc::Knot::corner(origin.x, origin.y));
        for i in 0..2048 {
            let angle = std::f64::consts::TAU * i as f64 / 2048.0;
            knots.push(photocraft_doc::Knot::corner(origin.x + angle.cos(), origin.y + angle.sin()));
            knots.push(photocraft_doc::Knot::corner(origin.x, origin.y));
        }
        let crossing = photocraft_doc::Path::new(vec![photocraft_doc::Subpath { closed: true, knots, ..Default::default() }]);
        let mut doc =
            photocraft_doc::Document::new("budget", photocraft_doc::Size::new(96, 96), photocraft_doc::ColorMode::Rgb, photocraft_doc::SampleType::U8);
        let first = Layer::new(
            "crossing",
            LayerContent::Shape(photocraft_doc::ShapeLayer {
                path: crossing,
                fill: Some(photocraft_doc::Fill::Solid(photocraft_color::Color::BLACK)),
                ..Default::default()
            }),
        );
        let second = Layer::new(
            "rectangle",
            LayerContent::Shape(photocraft_doc::ShapeLayer {
                path: photocraft_vector::shapes::rect(20.0, 20.0, 30.0, 30.0),
                fill: Some(photocraft_doc::Fill::Solid(photocraft_color::Color::BLACK)),
                ..Default::default()
            }),
        );
        let ids = [first.id.0, second.id.0];
        doc.layers.extend([first, second]);
        let mut session = Session::new();
        session.add_document(doc, None);
        let before = session.active().map(|state| state.doc.clone());

        let error =
            session.execute("path.boolean", json!({"layers":ids,"op":"add"})).err().map_or_else(|| "command succeeded".to_owned(), |error| error.to_string());
        assert_eq!(error, "invalid parameters for `path.boolean`: the shapes cross themselves and each other too often to combine");
        assert_eq!(session.active().map(|state| state.doc.clone()), before);
    }

    #[test]
    fn dsfix_v044_boolean_op_rejects_present_nonstrings() {
        for op in [json!(5), Value::Null, json!(false), json!([]), json!({})] {
            assert!(bool_op(&json!({"op":op}), "path.boolean").is_err());
        }
        assert!(matches!(bool_op(&json!({}), "test").unwrap(), Some(ops::BoolOp::Union)));
        assert!(bool_op(&json!({"op":"divide"}), "test").unwrap().is_none());
    }

    #[test]
    fn pathfinder_op_and_offset_join_reject_present_non_strings() {
        let mut doc =
            photocraft_doc::Document::new("strict", photocraft_doc::Size::new(96, 96), photocraft_doc::ColorMode::Rgb, photocraft_doc::SampleType::U8);
        let mut ids = Vec::new();
        for x in [10., 30.] {
            let layer = Layer::new(
                "Source",
                LayerContent::Shape(photocraft_doc::ShapeLayer {
                    path: photocraft_vector::shapes::rect(x, 10., 40., 40.),
                    fill: Some(photocraft_doc::Fill::Solid(photocraft_doc::Color::BLACK)),
                    ..Default::default()
                }),
            );
            ids.push(layer.id.0);
            doc.layers.push(layer);
        }
        let mut s = Session::new();
        s.add_document(doc, None);
        let before = s.active().unwrap().doc.clone();
        for value in [json!(null), json!(true), json!(5), json!([]), json!({})] {
            assert!(s.execute("path.pathfinder", json!({"layers":ids,"op":value})).is_err(), "op {value}");
            assert!(s.execute("path.offset", json!({"layers":[ids[0]],"delta":2,"join":value})).is_err(), "join {value}");
            assert_eq!(s.active().unwrap().doc, before, "{value}");
        }
        assert!(s.execute("path.pathfinder", json!({"layers":ids})).is_ok(), "an absent op still means trim");
    }
}
