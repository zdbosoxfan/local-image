//! The options bar's Fill and Stroke for the Shape tools and the Pen in Shape mode.
//!
//! The tools keep their own paint, apart from the foreground and background colours. While a
//! shape layer is selected the controls show and edit that layer, and the pick is also the next
//! shape's paint.

use photocraft_doc::{Color, Fill, LayerId, ShapeLayer};
use photocraft_engine::{
    shared_tools::{Handler, handler},
    vector_packages::pen::Mode,
};
use serde_json::{Value, json};

use super::{active_shape, apply_shape_edit, dim, fill_control, is_shape_tool, key, stroke_color_control, stroke_width_control};
use crate::PhotocraftApp;
use crate::state::Tool;

/// Whether the active tool draws with this paint rather than the foreground and background.
pub(crate) fn in_use(app: &PhotocraftApp) -> bool {
    let tool = app.ui.tool;
    is_shape_tool(tool) || handler(&format!("{tool:?}")) == Some(Handler::Shape) || tool == Tool::Pen && app.ui.tool_options.vector_mode == "shape"
}

/// `stroke_only`: the tool draws lines, which have one colour.
pub(crate) fn options(app: &mut PhotocraftApp, ui: &mut egui::Ui, stroke_only: bool) {
    let selected = active_shape(app).filter(|_| app.ui.pen.is_none());
    if stroke_only {
        line_color(app, ui, selected);
        return;
    }
    if let Some((id, shape)) = selected {
        let mut edit = controls(ui, &shape, id);
        adopt(app, &shape, edit.as_mut());
        apply_shape_edit(app, id, edit);
    } else {
        let (fill, stroke) = crate::shared_tools::paints(app);
        let next = ShapeLayer { fill, stroke, ..Default::default() };
        let mut edit = controls(ui, &next, LayerId(0));
        adopt(app, &next, edit.as_mut());
    }
}

/// Fill, Stroke and the stroke width of `shape`, as a `shape.edit` of layer `id`.
pub(super) fn controls(ui: &mut egui::Ui, shape: &ShapeLayer, id: LayerId) -> Option<Value> {
    dim(ui, tl!("Fill:"));
    let mut edit = fill_control(ui, shape, id);
    dim(ui, tl!("Stroke:"));
    edit = stroke_color_control(ui, shape, id).or(edit);
    stroke_width_control(ui, shape, id, 58.0).or(edit)
}

/// Makes the paint in a `shape.edit` of `shape` the next shape's. No Color keeps the tool's
/// colour for when the paint is turned on again; a stroke turned on by its width gets that colour.
pub(super) fn adopt(app: &mut PhotocraftApp, shape: &ShapeLayer, edit: Option<&mut Value>) {
    let Some(edit) = edit else { return };
    let line_pen = app.ui.tool == Tool::Pen && app.ui.tool_options.pen_options.mode == Mode::Line;
    let o = &mut app.ui.tool_options;
    let color = |v: &Value| v.as_str().and_then(crate::color_picker_ui::parse_hex).map(|[r, g, b]| [r, g, b, 1.0]);
    if let Some(fill) = edit.get("fill") {
        o.shape_fill = !fill.is_null();
        o.shape_fill_color = color(fill).unwrap_or(o.shape_fill_color);
    }
    if let Some(stroke) = edit.get_mut("stroke") {
        let tool_color = if line_pen { &mut o.shape_fill_color } else { &mut o.shape_stroke_color };
        if stroke.is_null() {
            o.stroke_width = 0.0;
        }
        if let Some(width) = stroke.get("width").and_then(Value::as_f64) {
            o.stroke_width = width as f32;
        }
        if let Some(picked) = stroke.get("color").and_then(color) {
            *tool_color = picked;
        } else if stroke.is_object() && shape.stroke.is_none() {
            stroke["color"] = json!(*tool_color);
        }
    }
}

/// Lines, arcs and grids are drawn in the tool's Fill colour. A selected line keeps its opacity.
fn line_color(app: &mut PhotocraftApp, ui: &mut egui::Ui, selected: Option<(LayerId, ShapeLayer)>) {
    let line = selected.filter(|(_, shape)| shape.fill.is_none()).and_then(|(id, shape)| match shape.stroke?.paint {
        Fill::Solid(color) => Some((id, color)),
        _ => None,
    });
    let [r, g, b, a] = app.ui.tool_options.shape_fill_color;
    let mut color = line.map_or(Color::rgba(r, g, b, a), |(_, color)| color);
    if !crate::widgets::opaque_color_control(ui, &mut color, tl!("Color")) {
        return;
    }
    let [r, g, b] = color.to_rgb();
    app.ui.tool_options.shape_fill_color = [r, g, b, 1.0];
    if let Some((id, _)) = line {
        apply_shape_edit(app, id, Some(json!({"stroke": {"color": [r, g, b, color.alpha]}, "coalesce": key(id, "stroke")})));
    }
}

#[cfg(test)]
mod tests;
