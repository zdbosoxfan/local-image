//! Vector tools: Shape tools (U), Pen (P), Path Selection (A), path overlays and the Paths panel.
//! Direct Selection (A) lives in `direct_select`.
//! All edits go through the engine's `shape.*` / `path.*` commands.

use egui::{Color32, Pos2, Rect, Sense, Stroke, pos2, vec2};
use photocraft_doc::vector::Path;
use photocraft_doc::{Document, LayerContent};
use photocraft_geom::Affine;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::PhotocraftApp;
use crate::canvas::ViewXform;
use crate::state::{Tool, ToolOptions};
use crate::theme::Tokens;

/// Pen tool path under construction: knots as [anchor, in, out] (document px).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PenPath {
    pub knots: Vec<[[f64; 2]; 3]>,
    #[serde(skip)]
    pub dragging: bool,
    #[serde(skip)]
    pub shared: crate::vector_packages::pen::State,
}

impl PartialEq for PenPath {
    fn eq(&self, other: &Self) -> bool {
        self.knots == other.knots && self.dragging == other.dragging
    }
}
impl PenPath {
    fn inspect(&mut self) {
        if let Some(g) = &self.shared.gesture {
            let knots = g.path().subpaths.last().map(|s| s.knots.as_slice()).unwrap_or_default();
            self.knots.resize(knots.len(), [[0.; 2]; 3]);
            for (dst, k) in self.knots.iter_mut().zip(knots) {
                *dst = [[k.anchor.x, k.anchor.y], [k.in_ctrl.x, k.in_ctrl.y], [k.out_ctrl.x, k.out_ctrl.y]];
            }
            self.dragging = g.captured();
        }
    }
}
pub fn is_shape_tool(t: Tool) -> bool {
    matches!(t, Tool::Rectangle | Tool::EllipseShape | Tool::Triangle | Tool::Polygon | Tool::Line | Tool::CustomShape)
}

fn rgb32(c: [f32; 4]) -> Color32 {
    let b = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    Color32::from_rgb(b(c[0]), b(c[1]), b(c[2]))
}

fn hex(c: [f32; 4]) -> String {
    let c = rgb32(c);
    format!("#{:02x}{:02x}{:02x}", c.r(), c.g(), c.b())
}

fn stroke_param(app: &PhotocraftApp) -> Value {
    let o = &app.ui.tool_options;
    if o.stroke_width > 0.0 { json!({"width": o.stroke_width, "color": hex(app.session.tools.background)}) } else { Value::Null }
}

/// Live design geometry of a Shape-tool drag (None when too small): ⇧ constrains proportions, ⌥ draws from the centre. Custom shapes give their box as a `rect`.
fn shape_geometry(
    o: &ToolOptions,
    tool: Tool,
    start: [f64; 2],
    end: [f64; 2],
    mods: egui::Modifiers,
) -> Option<photocraft_doc::vector_design::drawing::DesignShape> {
    use photocraft_doc::vector_design::drawing::{CornerKind, DesignShape, ShapeParameters};
    use photocraft_geom::Point;
    let parameters = match tool {
        Tool::Rectangle | Tool::CustomShape => ShapeParameters::Rect { radii: [f64::from(o.corner_radius); 4], kinds: [CornerKind::Round; 4] },
        Tool::Polygon => ShapeParameters::Polygon { sides: o.polygon_sides.max(3), curved: 0., corner: 0. },
        Tool::EllipseShape => ShapeParameters::Ellipse,
        Tool::Triangle => ShapeParameters::Triangle { top: 0.5 },
        Tool::Line => ShapeParameters::Line { from: start, to: end },
        _ => return None,
    };
    let original = DesignShape { rect: [start[0], start[1], 1., 1.], angle: 0., parameters };
    let d = crate::vector_packages::drawing::drag_design(&original, Point::new(start[0], start[1]), Point::new(end[0], end[1]), mods, |p, _, _| p);
    if tool == Tool::Line {
        if (end[0] - start[0]).hypot(end[1] - start[1]) < 1. {
            return None;
        }
    } else if d.rect[2] < 1. || d.rect[3] < 1. {
        return None;
    }
    Some(d)
}

/// Finish a Shape-tool drag: ⇧ constrains proportions, ⌥ draws from the centre.
pub fn finish_shape(app: &mut PhotocraftApp, tool: Tool, start: [f64; 2], end: [f64; 2], mods: egui::Modifiers) {
    let Some(design) = shape_geometry(&app.ui.tool_options, tool, start, end, mods) else { return };
    let (fill, stroke) = crate::shared_tools::shape_paints(app, &design.parameters);
    if tool == Tool::CustomShape {
        crate::preset_panels::finish_custom_shape(
            app,
            design.rect,
            mods.shift,
            if fill.is_some() { json!(hex(app.session.tools.foreground)) } else { Value::Null },
            stroke_param(app),
        );
        return;
    }
    let Some(st) = app.session.active() else { return };
    let p = json!({"document":st.doc.id.0,"revision":st.revision,"above":st.active_layer.map(|id|id.0),"design":design,"fill":fill,"stroke":stroke});
    if let Err(e) = app.run("shape.design.create", p) {
        app.ui.status = e;
        app.ui.status_error = true;
    }
}

/// Shape-tool drag preview: the shape `finish_shape` will create, filled and stroked, under its
/// path outline. Custom shapes show their box outline only.
pub fn draw_shape_preview(app: &PhotocraftApp, painter: &egui::Painter, xf: &ViewXform, tool: Tool, start: [f64; 2], end: [f64; 2], mods: egui::Modifiers) {
    let o = &app.ui.tool_options;
    let Some(path) = shape_geometry(o, tool, start, end, mods).and_then(|p| photocraft_engine::vector_packages::drawing::geometry::generate(&p).ok()) else {
        return;
    };
    let custom = tool == Tool::CustomShape;
    // ponytail: preview colours skip the canvas's colour management; the commit renders them exactly.
    let fill = if o.shape_fill && !custom { rgb32(app.session.tools.foreground) } else { Color32::TRANSPARENT };
    let stroke = if o.stroke_width > 0.0 && !custom { Stroke::new(o.stroke_width * xf.zoom, rgb32(app.session.tools.background)) } else { Stroke::NONE };
    let accent = Tokens::get(painter.ctx()).accent;
    for (pts, _) in path_lines(&path, &|q| xf.to_screen(q[0] as f32, q[1] as f32)) {
        // Every tool's own shape is convex (custom shapes aren't, and draw no fill).
        painter.add(egui::Shape::convex_polygon(pts.clone(), fill, stroke));
        // The accent path over a dark halo: visible on any pixels (#172).
        painter.extend(crate::tool_feedback::contrast_path(pts, true, accent));
    }
}

// Pen

/// Compatibility entrypoints delegate to the full shared Pen handler. The new router
/// passes live modifiers through pen_pointer; historic callers use their current drag.
pub fn pen_pointer(app: &mut PhotocraftApp, ev: crate::canvas::ToolEvent, mods: egui::Modifiers) {
    let mut facade = app.ui.pen.take().unwrap_or_default();
    facade.shared.options = app.ui.tool_options.pen_options.clone();
    let paints = crate::shared_tools::pen_paints(app, facade.shared.options.mode);
    let zoom = f64::from(app.current_zoom());
    let result = crate::shared_tools::pen_pointer(
        &mut facade.shared,
        &mut app.session,
        ev,
        mods,
        app.ui.tool_options.vector_mode == "shape",
        app.ui.vector_mask_target,
        zoom,
        paints,
    );
    match result {
        Ok(()) if facade.shared.gesture.is_some() => {
            facade.inspect();
            app.ui.pen = Some(facade);
        }
        Ok(()) => {}
        Err(e) => {
            app.ui.status = e.to_string();
            app.ui.status_error = true;
        }
    }
}
pub fn pen_down(app: &mut PhotocraftApp, x: f64, y: f64) {
    pen_pointer(app, crate::canvas::ToolEvent::Down { x, y, pressure: 1. }, egui::Modifiers::NONE);
}
pub fn pen_move(app: &mut PhotocraftApp, x: f64, y: f64) {
    pen_pointer(app, crate::canvas::ToolEvent::Move { x, y, pressure: 1. }, egui::Modifiers::NONE);
}
pub fn pen_up(app: &mut PhotocraftApp) {
    // Release the placed knot without moving a handle back to its anchor.
    let result = app.ui.pen.as_mut().map(|p| p.shared.up(&mut app.session));
    if let Some(Err(e)) = result {
        app.ui.status = e.to_string();
        app.ui.status_error = true;
        app.ui.pen = None;
    }
    if app.ui.pen.as_ref().is_some_and(|p| p.shared.gesture.is_none()) {
        app.ui.pen = None;
    }
    if let Some(p) = &mut app.ui.pen {
        p.inspect();
    }
}

/// Finish every Pen path being drawn (the canvas Pen's and an old serialized draft), so it stays
/// in the document it was drawn on when another one is created.
pub fn finish_pen_drafts(app: &mut PhotocraftApp) {
    if app.shared_tools.pen.gesture.is_some()
        && let Err(e) = app.shared_tools.pen.enter(&mut app.session)
    {
        app.ui.status = e.to_string();
        app.ui.status_error = true;
    }
    if app.ui.pen.is_some() {
        pen_commit(app, false);
    }
}

/// Finish through the same atomic command as the Pen tool, including old serialized drafts.
pub fn pen_commit(app: &mut PhotocraftApp, closed: bool) {
    let Some(mut pen) = app.ui.pen.take() else { return };
    let result = if pen.shared.gesture.is_some() {
        pen.shared.enter(&mut app.session)
    } else if pen.knots.len() >= 2 {
        use photocraft_doc::{Knot, Path, Subpath};
        use photocraft_geom::Point;
        let path = Path {
            subpaths: vec![Subpath {
                closed,
                knots: pen
                    .knots
                    .iter()
                    .map(|k| Knot {
                        anchor: Point::new(k[0][0], k[0][1]),
                        in_ctrl: Point::new(k[1][0], k[1][1]),
                        out_ctrl: Point::new(k[2][0], k[2][1]),
                        smooth: k[0] != k[1] || k[0] != k[2],
                    })
                    .collect(),
                ..Default::default()
            }],
            ..Default::default()
        };
        crate::shared_tools::commit_legacy_pen(app, path)
    } else {
        Ok(())
    };
    if let Err(e) = result {
        app.ui.status = e.to_string();
        app.ui.status_error = true;
    }
}

/// The path that path commands act on without a name: the one selected in the Paths panel, else
/// the work path, else the selected layer's shape path or vector mask; `None` when there's none.
pub fn active_path_name(app: &PhotocraftApp) -> Option<String> {
    let st = app.session.active()?;
    let rows = path_rows(&st.doc, st.active_layer);
    let key = |r: &PathEntry| match r.kind {
        PathRow::Work => "work".to_string(),
        PathRow::Layer => "layer".to_string(),
        PathRow::Saved => r.name.clone(),
    };
    let selected = app.ui.selected_path.as_deref().filter(|s| rows.iter().any(|r| key(r) == *s)).map(str::to_string);
    selected.or_else(|| rows.iter().find(|r| r.kind == PathRow::Work).map(key)).or_else(|| rows.iter().find(|r| r.kind == PathRow::Layer).map(key))
}

/// ⌘↩ / Ctrl+Enter (#306): load a path as a selection, like Photoshop with a Pen or Path
/// Selection tool or a path selected in the Paths panel. A path being drawn with the Pen is
/// finished first and loads; otherwise [`active_path_name`]. `params` may set feather, mode…
pub fn path_to_selection(app: &mut PhotocraftApp, params: Value) -> Result<Value, String> {
    if let Some(gesture) = &app.shared_tools.pen.gesture {
        let target = gesture.request().target.clone();
        app.shared_tools.pen.enter(&mut app.session).map_err(|e| e.to_string())?;
        app.ui.selected_path = Some(if matches!(target, photocraft_engine::vector_packages::pen::Target::Work) { "work" } else { "layer" }.into());
    }
    if app.ui.pen.as_ref().is_some_and(|p| p.knots.len() >= 2) {
        // The finished path becomes the work path, or a shape layer's path or a vector mask.
        let on_layer = app.ui.tool_options.vector_mode == "shape" || targeted_vector_mask(app).is_some();
        pen_commit(app, false);
        app.ui.selected_path = Some(if on_layer { "layer" } else { "work" }.into());
    }
    let name = active_path_name(app)
        .ok_or_else(|| tl!("No path to make a selection from: draw one with the Pen tool or select one in the Paths panel.").to_string())?;
    let mut p = params.as_object().cloned().unwrap_or_default();
    p.insert("name".into(), json!(name));
    app.run("path.toSelection", Value::Object(p))
}

// Path Selection

/// What Path Selection edits.
enum PathTarget {
    Shape(u64),
    /// The active layer's vector mask, when its Layers thumbnail is targeted (#196).
    VectorMask(u64),
    Work,
}

/// The targeted vector mask of the active layer, if the Layers panel targets it.
pub(crate) fn targeted_vector_mask_ref(app: &PhotocraftApp) -> Option<(u64, &Path)> {
    let st = app.session.active()?;
    let l = st.active_layer.and_then(|id| st.doc.layer(id))?;
    (app.ui.vector_mask_target && !matches!(l.content, LayerContent::Shape(_))).then_some(())?;
    l.vector_mask.as_ref().map(|m| (l.id.0, &m.path))
}
pub(crate) fn targeted_vector_mask(app: &PhotocraftApp) -> Option<(u64, Path)> {
    targeted_vector_mask_ref(app).map(|(id, path)| (id, path.clone()))
}

/// The active shape layer's path, if the active layer is a shape layer.
pub(crate) fn active_shape_path(app: &PhotocraftApp) -> Option<(u64, Path)> {
    let st = app.session.active()?;
    let l = st.active_layer.and_then(|id| st.doc.layer(id))?;
    match &l.content {
        LayerContent::Shape(sh) => Some((l.id.0, sh.path.clone())),
        _ => None,
    }
}

/// Does ⌫ / Delete delete the work path? With the Pen or Path Selection tool, no
/// path being drawn and the work path the one these tools show and edit (no shape layer or
/// targeted vector mask in front of it), as in Photoshop. It was drawn whenever one of these
/// tools was active, but the key reached Edit › Clear, so it looked impossible to delete.
/// Direct Selection and the Curvature Pen delete selected anchors in Photoshop, not the path.
pub(crate) fn delete_key_deletes_work_path(app: &PhotocraftApp) -> bool {
    matches!(app.ui.tool, Tool::Pen | Tool::PathSelection)
        && app.ui.pen.is_none()
        && app.shared_tools.pen.gesture.is_none()
        && app.ui.transform.is_none()
        && app.ui.view.shows(app.ui.view.show.target_path)
        && matches!(target_path(app), Some((PathTarget::Work, _)))
}

/// The path Path Selection edits: the targeted vector mask, the active shape layer's path, else
/// the work path.
fn target_path(app: &PhotocraftApp) -> Option<(PathTarget, Path)> {
    if let Some((id, p)) = targeted_vector_mask(app) {
        return Some((PathTarget::VectorMask(id), p));
    }
    if let Some((id, p)) = active_shape_path(app) {
        return Some((PathTarget::Shape(id), p));
    }
    app.session.active()?.doc.work_path.clone().map(|p| (PathTarget::Work, p))
}

pub fn path_selection_finish(app: &mut PhotocraftApp, start: [f64; 2], end: [f64; 2]) {
    let (dx, dy) = (end[0] - start[0], end[1] - start[1]);
    if dx.abs() + dy.abs() < 0.5 {
        return;
    }
    let Some((target, path)) = target_path(app) else { return };
    let _ = match target {
        PathTarget::Shape(id) => app.run("shape.edit", json!({"layer": id, "move": [dx.round(), dy.round()]})),
        PathTarget::VectorMask(id) => {
            let moved = path.transform(&Affine::translate(dx.round(), dy.round()));
            app.run("layer.vectorMask.edit", json!({"layer": id, "path": photocraft_engine::vector_cmds::path_json(&moved)}))
        }
        PathTarget::Work => {
            let moved = path.transform(&Affine::translate(dx.round(), dy.round()));
            app.run("path.set", json!({"name": "work", "path": photocraft_engine::vector_cmds::path_json(&moved)}))
        }
    };
}

// Drawing

fn bezier(p0: [f64; 2], c0: [f64; 2], c1: [f64; 2], p1: [f64; 2], t: f64) -> [f64; 2] {
    let u = 1.0 - t;
    let f = |a: f64, b: f64, c: f64, d: f64| u * u * u * a + 3.0 * u * u * t * b + 3.0 * u * t * t * c + t * t * t * d;
    [f(p0[0], c0[0], c1[0], p1[0]), f(p0[1], c0[1], c1[1], p1[1])]
}

/// Screen polylines for a path (one per subpath).
pub(crate) fn path_lines(path: &Path, xf: &dyn Fn([f64; 2]) -> Pos2) -> Vec<(Vec<Pos2>, bool)> {
    path.subpaths
        .iter()
        .map(|s| {
            let n = s.knots.len();
            let mut pts = Vec::new();
            let segs = if s.closed { n } else { n.saturating_sub(1) };
            for i in 0..segs {
                let (a, b) = (&s.knots[i], &s.knots[(i + 1) % n]);
                for k in 0..=16 {
                    let q =
                        bezier([a.anchor.x, a.anchor.y], [a.out_ctrl.x, a.out_ctrl.y], [b.in_ctrl.x, b.in_ctrl.y], [b.anchor.x, b.anchor.y], k as f64 / 16.0);
                    pts.push(xf(q));
                }
            }
            if pts.is_empty()
                && let Some(k) = s.knots.first()
            {
                pts.push(xf([k.anchor.x, k.anchor.y]));
            }
            (pts, s.closed)
        })
        .collect()
}

/// A path's outline in the accent colour.
pub(crate) fn draw_outline(painter: &egui::Painter, p: &Path, to_scr: &dyn Fn([f64; 2]) -> Pos2, accent: Color32) {
    for (pts, closed) in path_lines(p, to_scr) {
        if closed {
            painter.add(egui::Shape::closed_line(pts, Stroke::new(1.0, accent)));
        } else {
            painter.add(egui::Shape::line(pts, Stroke::new(1.0, accent)));
        }
    }
}

/// An anchor point's square: filled with the accent when selected, else hollow (white).
pub(crate) fn draw_anchor(painter: &egui::Painter, c: Pos2, selected: bool, accent: Color32) {
    let r = Rect::from_center_size(c, vec2(6.0, 6.0));
    painter.rect_filled(r, 0.0, if selected { accent } else { Color32::WHITE });
    painter.rect_stroke(r, 0.0, Stroke::new(1.0, accent), egui::StrokeKind::Inside);
}

/// A direction handle: the line from its anchor and the round handle end.
pub(crate) fn draw_handle(painter: &egui::Painter, anchor: Pos2, handle: Pos2, accent: Color32) {
    painter.line_segment([anchor, handle], Stroke::new(1.0, accent));
    painter.circle_filled(handle, 3.0, accent);
}

/// Work path / active shape path outlines, anchors, and the pen path in progress.
pub fn draw_overlay(app: &PhotocraftApp, painter: &egui::Painter, xf: &ViewXform, doc: &Document) {
    let tool = app.ui.tool;
    let vector_tool = matches!(tool, Tool::Pen | Tool::PathSelection) || is_shape_tool(tool);
    let accent = Tokens::get(painter.ctx()).accent;
    let to_scr = |q: [f64; 2]| xf.to_screen(q[0] as f32, q[1] as f32);
    let draw_path = |p: &Path, anchors: bool| {
        draw_outline(painter, p, &to_scr, accent);
        if anchors {
            for k in p.subpaths.iter().flat_map(|s| &s.knots) {
                draw_anchor(painter, to_scr([k.anchor.x, k.anchor.y]), false, accent);
            }
        }
    };
    if crate::direct_select::shows(app, painter.ctx().input(|i| i.modifiers)) {
        // Direct Selection (or the Pen with ⌘/Ctrl held) draws the paths it edits (#790).
        crate::direct_select::draw_overlay(app, painter, &to_scr, accent);
    } else {
        if vector_tool {
            if let Some(wp) = &doc.work_path {
                draw_path(wp, tool == Tool::PathSelection);
            }
            let st = app.session.active();
            if let Some(l) = st.and_then(|s| s.active_layer.and_then(|id| s.doc.layer(id)))
                && let LayerContent::Shape(sh) = &l.content
            {
                draw_path(&sh.path, tool == Tool::PathSelection);
            }
        }
        // A targeted vector mask shows its path with any tool (#196).
        if let Some((_, p)) = targeted_vector_mask_ref(app) {
            draw_path(p, tool == Tool::PathSelection);
        }
    }
    if let Some(pen) = &app.ui.pen {
        crate::vector_packages::pen::paint_overlay(&pen.shared, painter, |p| xf.to_screen(p.x as f32, p.y as f32));
    }
}

// Options bars

/// Options bar for vector tools; false for other tools. As in Photoshop, while a shape layer is
/// selected the Shape tools, the Pen (in Shape mode) and the path selection tools show *that
/// layer's* fill, stroke and geometry and edit it; otherwise the Shape tools show their defaults.
pub fn options_bar(app: &mut PhotocraftApp, ui: &mut egui::Ui, tool: Tool) -> bool {
    if matches!(tool, Tool::DirectSelection | Tool::Rectangle | Tool::EllipseShape | Tool::Polygon | Tool::Triangle | Tool::Line) {
        return false;
    }
    if !(is_shape_tool(tool) || matches!(tool, Tool::Pen | Tool::PathSelection | Tool::DirectSelection)) {
        return false;
    }
    let t = Tokens::get(ui.ctx());
    let lbl = |ui: &mut egui::Ui, s: &str| {
        ui.label(egui::RichText::new(s).color(t.text_dim).size(12.0));
    };
    if tool == Tool::PathSelection {
        if !app.ui.vector_mask_target && shape_layer_bar(app, ui) {
            return true;
        }
        lbl(ui, if app.ui.vector_mask_target { "Drag to move the targeted vector mask" } else { tl!("Drag to move the active shape's path or the Work Path") });
        return true;
    }
    if tool == Tool::DirectSelection {
        if !app.ui.vector_mask_target && shape_layer_bar(app, ui) {
            return true;
        }
        let (shift, alt) = (crate::shortcuts::pretty("Shift"), crate::shortcuts::pretty("Alt"));
        lbl(
            ui,
            &li_i18n::fmt(
                tl!("Click: select anchor · Drag: move anchor, handle or segment · {shift}-click: add · {alt}-click: whole subpath"),
                &[("shift", &shift), ("alt", &alt)],
            ),
        );
        return true;
    }
    if tool == Tool::Pen {
        let opts = [("path".to_string(), tl!("Path")), ("shape".to_string(), tl!("Shape"))];
        crate::widgets::dropdown(ui, "pen-mode", &mut app.ui.tool_options.vector_mode, &opts, 80.0);
        crate::widgets::vline(ui, 22.0);
        if crate::vector_packages::pen::context_options(ui, &mut app.ui.tool_options.pen_options) {
            app.ui.pen = None;
        }
        if app.ui.tool_options.vector_mode == "shape" && app.ui.pen.is_none() && shape_layer_bar(app, ui) {
            return true;
        }
        lbl(
            ui,
            &li_i18n::fmt(tl!("Click: corner · Drag: smooth · Click first point: close · {key} or Esc finish"), &[("key", &crate::shortcuts::pretty("Enter"))]),
        );
        return true;
    }
    let mut mode = "shape".to_string();
    crate::widgets::dropdown(ui, "shape-mode", &mut mode, &[("shape".to_string(), tl!("Shape"))], 80.0);
    crate::widgets::vline(ui, 22.0);
    if shape_layer_bar(app, ui) {
        return true;
    }
    // No shape layer selected: the tool's defaults (fill = foreground, stroke = background colour).
    let (fg, bg) = (app.session.tools.foreground, app.session.tools.background);
    let solid = |c: [f32; 4]| photocraft_doc::Fill::Solid(photocraft_doc::Color::rgba(c[0], c[1], c[2], 1.0));
    lbl(ui, tl!("Fill:"));
    let fill = app.ui.tool_options.shape_fill.then(|| solid(fg));
    if let Some(c) = swatch(ui, fill.as_ref(), tl!("Set shape fill type")) {
        app.ui.tool_options.shape_fill = c != "none";
        if c != "none" {
            let _ = app.run("tools.setColors", json!({ "foreground": c }));
        }
    }
    lbl(ui, tl!("Stroke:"));
    let stroke = (app.ui.tool_options.stroke_width > 0.0).then(|| solid(bg));
    if let Some(c) = swatch(ui, stroke.as_ref(), tl!("Set shape stroke type")) {
        if c == "none" {
            app.ui.tool_options.stroke_width = 0.0;
        } else {
            let _ = app.run("tools.setColors", json!({ "background": c }));
            if app.ui.tool_options.stroke_width <= 0.0 {
                app.ui.tool_options.stroke_width = 1.0;
            }
        }
    }
    let o = &mut app.ui.tool_options;
    crate::widgets::value_field(ui, &mut o.stroke_width, 0.0..=288.0, "px", 58.0).on_hover_text(tl!("Set shape stroke width"));
    match tool {
        Tool::Rectangle => {
            crate::widgets::vline(ui, 22.0);
            lbl(ui, tl!("Radius:"));
            crate::widgets::value_field(ui, &mut o.corner_radius, 0.0..=10000.0, "px", 62.0);
        }
        Tool::Polygon => {
            crate::widgets::vline(ui, 22.0);
            lbl(ui, tl!("Sides:"));
            let mut s = o.polygon_sides as f32;
            if crate::widgets::value_field(ui, &mut s, 3.0..=100.0, "", 48.0).changed() {
                o.polygon_sides = s.round().clamp(3.0, 100.0) as u32;
            }
        }
        Tool::Line => {
            crate::widgets::vline(ui, 22.0);
            lbl(ui, tl!("Weight:"));
            crate::widgets::value_field(ui, &mut o.line_weight, 1.0..=1000.0, "px", 58.0);
        }
        Tool::CustomShape => {
            crate::widgets::vline(ui, 22.0);
            crate::preset_panels::shape_picker(app, ui);
        }
        _ => {}
    }
    true
}

// Shape layer editing: the options bar, the Properties panel and the Contextual Task Bar share
// these controls, so each edits the selected layer the same way (`shape.edit`).

/// The active layer when it is a shape layer.
pub fn active_shape(app: &PhotocraftApp) -> Option<(photocraft_doc::LayerId, photocraft_doc::vector::ShapeLayer)> {
    let st = app.session.active()?;
    let id = st.active_layer?;
    match &st.doc.layer(id)?.content {
        LayerContent::Shape(sh) => Some((id, sh.clone())),
        _ => None,
    }
}

/// One `shape.edit` per gesture: edits sharing a key coalesce into one history step.
fn key(id: photocraft_doc::LayerId, k: &str) -> String {
    format!("shape-{}-{k}", id.0)
}

fn dim(ui: &mut egui::Ui, s: &str) {
    let t = Tokens::get(ui.ctx());
    ui.label(egui::RichText::new(s).color(t.text_dim).size(12.0));
}

/// Runs a `shape.edit` built by the controls below on layer `id`.
pub fn apply_shape_edit(app: &mut PhotocraftApp, id: photocraft_doc::LayerId, edit: Option<Value>) {
    let Some(mut p) = edit else { return };
    p["layer"] = json!(id.0);
    if let Err(e) = app.run("shape.edit", p) {
        app.ui.status = e;
        app.ui.status_error = true;
    }
}

/// The Fill swatch (a colour picker, plus No Color).
pub fn fill_control(ui: &mut egui::Ui, sh: &photocraft_doc::vector::ShapeLayer, id: photocraft_doc::LayerId) -> Option<Value> {
    let c = swatch(ui, sh.fill.as_ref(), tl!("Set shape fill type"))?;
    Some(if c == "none" { json!({"fill": null}) } else { json!({"fill": c, "coalesce": key(id, "fill")}) })
}

/// The Stroke swatch (a colour picker, plus No Color).
pub fn stroke_color_control(ui: &mut egui::Ui, sh: &photocraft_doc::vector::ShapeLayer, id: photocraft_doc::LayerId) -> Option<Value> {
    let c = swatch(ui, sh.stroke.as_ref().map(|s| &s.paint), tl!("Set shape stroke type"))?;
    Some(if c == "none" {
        json!({"stroke": null})
    } else {
        json!({"stroke": {"color": c, "width": sh.stroke.as_ref().map_or(3.0, |s| s.width)}, "coalesce": key(id, "stroke")})
    })
}

/// The stroke width (0 removes the stroke).
pub fn stroke_width_control(ui: &mut egui::Ui, sh: &photocraft_doc::vector::ShapeLayer, id: photocraft_doc::LayerId, width: f32) -> Option<Value> {
    let mut w = sh.stroke.as_ref().map_or(0.0, |s| s.width);
    let resp = crate::widgets::value_field(ui, &mut w, 0.0..=288.0, "px", width).on_hover_text(tl!("Set shape stroke width"));
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::DragValue, true, tl!("Set shape stroke width")));
    if !resp.changed() {
        return None;
    }
    Some(if w <= 0.0 { json!({"stroke": null}) } else { json!({"stroke": {"width": w}, "coalesce": key(id, "stroke-w")}) })
}

/// Photoshop's stroke types: solid, dashed (4 on, 2 off) and dotted (round dots), in multiples
/// of the stroke width.
pub fn stroke_type_control(ui: &mut egui::Ui, sh: &photocraft_doc::vector::ShapeLayer, id: photocraft_doc::LayerId) -> Option<Value> {
    let s = sh.stroke.as_ref()?;
    let mut kind = match (s.dashes.as_slice(), s.cap) {
        ([], _) => "solid",
        ([on, ..], photocraft_doc::vector::LineCap::Round) if *on <= 0.0 => "dotted",
        _ => "dashed",
    }
    .to_string();
    let opts = [("solid".to_string(), "Solid"), ("dashed".to_string(), "Dashed"), ("dotted".to_string(), "Dotted")];
    if !crate::widgets::dropdown(ui, &key(id, "dash"), &mut kind, &opts, 84.0) {
        return None;
    }
    Some(json!({"stroke": match kind.as_str() {
        "dashed" => json!({"dashes": [4.0, 2.0], "cap": "butt"}),
        "dotted" => json!({"dashes": [0.0, 2.0], "cap": "round"}),
        _ => json!({"dashes": null}),
    }}))
}

/// Where the stroke sits: inside, centred on or outside the path.
pub fn stroke_align_control(ui: &mut egui::Ui, sh: &photocraft_doc::vector::ShapeLayer, id: photocraft_doc::LayerId) -> Option<Value> {
    let s = sh.stroke.as_ref()?;
    let mut align = match s.align {
        photocraft_doc::vector::StrokeAlign::Inside => "inside",
        photocraft_doc::vector::StrokeAlign::Outside => "outside",
        _ => "center",
    }
    .to_string();
    let opts = [("inside".to_string(), "Inside"), ("center".to_string(), "Center"), ("outside".to_string(), "Outside")];
    crate::widgets::dropdown(ui, &key(id, "align"), &mut align, &opts, 84.0).then(|| json!({"stroke": {"align": align}}))
}

/// The box W/H/X/Y show: the live shape's rectangle, a line's bounding box, else the path's.
fn shape_box(sh: &photocraft_doc::vector::ShapeLayer) -> Option<[f64; 4]> {
    use photocraft_doc::vector::LiveShape;
    match &sh.live {
        Some(LiveShape::Rect { rect, .. } | LiveShape::Ellipse { rect } | LiveShape::Polygon { rect, .. }) => Some(*rect),
        _ => sh.path.control_bounds().map(|(x0, y0, x1, y1)| [x0, y0, x1 - x0, y1 - y0]),
    }
}

/// W, H, X and Y of the shape (a line shows its length and angle instead of W and H).
pub fn box_controls(ui: &mut egui::Ui, sh: &photocraft_doc::vector::ShapeLayer, id: photocraft_doc::LayerId, width: f32) -> Option<Value> {
    use photocraft_doc::vector::LiveShape;
    let [x, y, w, h] = shape_box(sh)?;
    let mut edit = None;
    let field = |ui: &mut egui::Ui, label: &str, v: f64, range: std::ops::RangeInclusive<f32>, unit: &str| -> Option<f64> {
        dim(ui, label);
        let mut f = v as f32;
        let resp = crate::widgets::value_field(ui, &mut f, range, unit, width);
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::DragValue, true, label));
        resp.changed().then_some(f64::from(f))
    };
    const BIG: f32 = 300_000.0;
    if let Some(LiveShape::Line { from, to, .. }) = &sh.live {
        let (dx, dy) = (to[0] - from[0], to[1] - from[1]);
        let (len, ang) = (dx.hypot(dy), -dy.atan2(dx).to_degrees());
        if let Some(l) = field(ui, tl!("L"), len.round(), 1.0..=BIG, "px") {
            let a = (-ang).to_radians();
            edit = Some(json!({"to": [from[0] + l * a.cos(), from[1] + l * a.sin()], "coalesce": key(id, "len")}));
        }
        if let Some(a) = field(ui, "∠", (ang * 10.0).round() / 10.0, -360.0..=360.0, "°") {
            let r = (-a).to_radians();
            edit = Some(json!({"to": [from[0] + len * r.cos(), from[1] + len * r.sin()], "coalesce": key(id, "angle")}));
        }
    } else {
        let live_box = matches!(sh.live, Some(LiveShape::Rect { .. } | LiveShape::Ellipse { .. } | LiveShape::Polygon { .. }));
        let resize = |nw: f64, nh: f64| {
            if live_box {
                json!({"rect": [x, y, nw.round().max(1.0), nh.round().max(1.0)], "coalesce": key(id, "wh")})
            } else {
                // A free-form path scales about its top-left corner.
                let (sx, sy) = (if w > 1e-9 { nw / w } else { 1. }, if h > 1e-9 { nh / h } else { 1. });
                json!({"transform": [sx, 0.0, 0.0, sy, x - sx * x, y - sy * y], "coalesce": key(id, "wh")})
            }
        };
        if let Some(v) = field(ui, "W", w.round(), if live_box { 1.0 } else { 0.0 }..=BIG, "px") {
            edit = Some(resize(v, h));
        }
        if let Some(v) = field(ui, "H", h.round(), if live_box { 1.0 } else { 0.0 }..=BIG, "px") {
            edit = Some(resize(w, v));
        }
    }
    let to_xy = |nx: f64, ny: f64| {
        if matches!(sh.live, Some(LiveShape::Rect { .. } | LiveShape::Ellipse { .. } | LiveShape::Polygon { .. })) {
            json!({"rect": [nx.round(), ny.round(), w, h], "coalesce": key(id, "xy")})
        } else {
            json!({"move": [nx.round() - x, ny.round() - y], "coalesce": key(id, "xy")})
        }
    };
    if let Some(v) = field(ui, "X", x.round(), -BIG..=BIG, "px") {
        edit = Some(to_xy(v, y));
    }
    if let Some(v) = field(ui, "Y", y.round(), -BIG..=BIG, "px") {
        edit = Some(to_xy(x, v));
    }
    edit
}

/// The live shape's own parameters: corner radius (one field, or all four corners when
/// `corners`), polygon sides and star ratio, line weight.
pub fn kind_controls(ui: &mut egui::Ui, sh: &photocraft_doc::vector::ShapeLayer, id: photocraft_doc::LayerId, corners: bool) -> Option<Value> {
    use photocraft_doc::vector::LiveShape;
    let mut edit = None;
    let num = |ui: &mut egui::Ui, label: &str, v: f64, range: std::ops::RangeInclusive<f32>, unit: &str, tip: &str| -> Option<f64> {
        dim(ui, label);
        let mut f = v as f32;
        let resp = crate::widgets::value_field(ui, &mut f, range, unit, 58.0).on_hover_text(tip);
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::DragValue, true, tip));
        resp.changed().then_some(f64::from(f))
    };
    match sh.live.as_ref()? {
        LiveShape::Rect { radii, .. } if corners => {
            for (i, (label, tip)) in [
                ("TL", tl!("Top-left corner radius")),
                ("TR", tl!("Top-right corner radius")),
                ("BR", tl!("Bottom-right corner radius")),
                ("BL", tl!("Bottom-left corner radius")),
            ]
            .into_iter()
            .enumerate()
            {
                if let Some(v) = num(ui, label, radii[i], 0.0..=100_000.0, "px", tip) {
                    let mut r = *radii;
                    r[i] = v.max(0.0);
                    edit = Some(json!({"radii": r, "coalesce": key(id, &format!("radius-{i}"))}));
                }
            }
        }
        LiveShape::Rect { radii, .. } => {
            if let Some(v) = num(ui, tl!("Radius:"), radii[0], 0.0..=100_000.0, "px", tl!("Set radius of all corners")) {
                edit = Some(json!({"radii": v.max(0.0), "coalesce": key(id, "radius")}));
            }
        }
        LiveShape::Polygon { sides, star_ratio, .. } => {
            if let Some(v) = num(ui, tl!("Sides:"), f64::from(*sides), 3.0..=100.0, "", tl!("Number of sides")) {
                edit = Some(json!({"sides": v.round() as u32, "coalesce": key(id, "sides")}));
            }
            if corners && let Some(v) = num(ui, tl!("Star ratio"), (star_ratio * 100.0).round(), 1.0..=100.0, "%", tl!("Star ratio")) {
                edit = Some(json!({"starRatio": v / 100.0, "coalesce": key(id, "star")}));
            }
        }
        LiveShape::Line { weight, .. } => {
            if let Some(v) = num(ui, tl!("Weight:"), *weight, 1.0..=10_000.0, "px", tl!("Line weight")) {
                edit = Some(json!({"weight": v, "coalesce": key(id, "weight")}));
            }
        }
        LiveShape::Ellipse { .. } => {}
    }
    edit
}

/// Options bar for the selected shape layer: Fill, Stroke (colour, width, type), W/H/X/Y and
/// the shape's own parameters, all editing the layer. False when no shape layer is selected.
pub fn shape_layer_bar(app: &mut PhotocraftApp, ui: &mut egui::Ui) -> bool {
    let Some(st) = app.session.active() else { return false };
    let Some(id) = st.active_layer else { return false };
    let doc = st.doc.clone();
    let Some(layer) = doc.layer(id) else { return false };
    let LayerContent::Shape(sh) = &layer.content else { return false };
    let mut edit = None;
    dim(ui, tl!("Fill:"));
    edit = fill_control(ui, sh, id).or(edit);
    dim(ui, tl!("Stroke:"));
    edit = stroke_color_control(ui, sh, id).or(edit);
    edit = stroke_width_control(ui, sh, id, 58.0).or(edit);
    edit = stroke_type_control(ui, sh, id).or(edit);
    crate::widgets::vline(ui, 22.0);
    edit = box_controls(ui, sh, id, 62.0).or(edit);
    if sh.live.as_ref().is_some_and(|l| !matches!(l, photocraft_doc::vector::LiveShape::Ellipse { .. })) {
        crate::widgets::vline(ui, 22.0);
        edit = kind_controls(ui, sh, id, false).or(edit);
        if matches!(sh.live, Some(photocraft_doc::vector::LiveShape::Rect { .. })) {
            let corners = ui.button(tl!("Corners"));
            egui::Popup::menu(&corners).show(|ui| {
                ui.set_min_width(190.0);
                ui.horizontal_wrapped(|ui| {
                    edit = kind_controls(ui, sh, id, true).or(edit.take());
                });
            });
        }
    }
    apply_shape_edit(app, id, edit);
    if let Some(design) = &layer.vector.live_shape {
        let mut design = design.clone();
        if let photocraft_doc::vector_design::drawing::ShapeParameters::Rect { radii, .. } = &mut design.parameters {
            let corners = ui.button(tl!("Corners"));
            let mut changed = false;
            egui::Popup::menu(&corners).show(|ui| {
                for (label, radius) in [tl!("Top left"), tl!("Top right"), tl!("Bottom right"), tl!("Bottom left")].into_iter().zip(radii.iter_mut()) {
                    ui.horizontal(|ui| {
                        let label = ui.label(label);
                        changed |= ui.add(egui::DragValue::new(radius).range(0.0..=1e6)).labelled_by(label.id).changed();
                    });
                }
            });
            if changed {
                let Some(st) = app.session.active() else {
                    return true;
                };
                let params = json!({"document":st.doc.id.0,"revision":st.revision,"edits":[{"layer":id.0,"design":design}]});
                if let Err(e) = app.run("shape.design.set", params) {
                    app.ui.status = e;
                    app.ui.status_error = true;
                }
            }
        }
    }
    true
}

// Properties (shape layers)

fn color_of(f: &photocraft_doc::Fill) -> Option<Color32> {
    match f {
        photocraft_doc::Fill::Solid(c) => {
            let v = c.to_rgba8();
            Some(Color32::from_rgb(v[0], v[1], v[2]))
        }
        _ => None,
    }
}

/// Asks the Fill swatch of the shape properties to open its picker (double-click on a shape
/// layer's thumbnail, as in Photoshop).
pub fn open_fill_picker(ctx: &egui::Context, id: photocraft_doc::LayerId) {
    ctx.data_mut(|d| d.insert_temp(egui::Id::new("shape-open-fill"), id.0));
}

/// A colour swatch that opens a picker; returns the new `#rrggbb` when changed.
fn swatch(ui: &mut egui::Ui, fill: Option<&photocraft_doc::Fill>, tip: &str) -> Option<String> {
    swatch_opening(ui, fill, tip, false)
}

fn swatch_opening(ui: &mut egui::Ui, fill: Option<&photocraft_doc::Fill>, tip: &str, open: bool) -> Option<String> {
    let t = Tokens::get(ui.ctx());
    let (r, resp) = ui.allocate_exact_size(vec2(26.0, 18.0), Sense::click());
    let current = fill.and_then(color_of);
    match (current, fill) {
        (Some(c), _) => {
            ui.painter().rect_filled(r, 2.0, c);
        }
        (None, Some(photocraft_doc::Fill::Gradient { stops, .. })) if !stops.is_empty() => {
            // Gradient fills preview as a left-to-right ramp through their stops.
            let rgb = |c: &photocraft_doc::Color| {
                let v = c.to_rgba8();
                Color32::from_rgb(v[0], v[1], v[2])
            };
            let mut mesh = egui::Mesh::default();
            let mut ramp: Vec<(f32, Color32)> = stops.iter().map(|(p, c)| (p.clamp(0.0, 1.0), rgb(c))).collect();
            ramp.insert(0, (0.0, ramp[0].1));
            ramp.push((1.0, ramp[ramp.len() - 1].1));
            for (i, (p, c)) in ramp.iter().enumerate() {
                let x = r.left() + r.width() * p;
                mesh.colored_vertex(egui::pos2(x, r.top()), *c);
                mesh.colored_vertex(egui::pos2(x, r.bottom()), *c);
                if i > 0 {
                    let k = (i as u32) * 2;
                    mesh.add_triangle(k - 2, k - 1, k);
                    mesh.add_triangle(k - 1, k, k + 1);
                }
            }
            ui.painter().add(mesh);
        }
        (None, Some(_)) => {
            // Pattern fill: a neutral checker hint.
            crate::widgets::checker(ui.painter(), r, 4.0);
        }
        (None, None) => {
            // "No colour": white with a red slash, like Photoshop.
            ui.painter().rect_filled(r, 2.0, Color32::WHITE);
            ui.painter().line_segment([r.left_bottom(), r.right_top()], Stroke::new(1.5, Color32::from_rgb(220, 40, 40)));
        }
    };
    ui.painter().rect_stroke(r, 2.0, Stroke::new(1.0, t.field_border), egui::StrokeKind::Outside);
    let resp = resp.on_hover_text(tip);
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::ColorButton, true, tip));
    if open {
        egui::Popup::open_id(ui.ctx(), egui::Popup::default_response_id(&resp));
    }
    let mut out = None;
    crate::widgets::swatch_popup(&resp).show(|ui| {
        let mut c = current.unwrap_or(Color32::BLACK);
        if egui::color_picker::color_picker_color32(ui, &mut c, egui::color_picker::Alpha::Opaque) {
            out = Some(format!("#{:02x}{:02x}{:02x}", c.r(), c.g(), c.b()));
        }
        // With No Color selected, the picker's initial black is already its current value;
        // choosing it needs an explicit way to enable the paint without first changing hue.
        if fill.is_none() && ui.button(tl!("Solid Color")).clicked() {
            out = Some(format!("#{:02x}{:02x}{:02x}", c.r(), c.g(), c.b()));
        }
        if fill.is_some() && ui.button(tl!("No Color")).clicked() {
            out = Some("none".into());
        }
    });
    out
}

/// Properties panel for a shape layer: Appearance (fill, stroke) and the shape's geometry: W, H,
/// X, Y for any shape, and the live shape's corner radii, sides or line weight.
pub fn shape_properties(app: &mut PhotocraftApp, ui: &mut egui::Ui, id: photocraft_doc::LayerId) {
    let Some(sh) = app.session.active().and_then(|s| s.doc.layer(id)).and_then(|l| match &l.content {
        LayerContent::Shape(sh) => Some(sh.clone()),
        _ => None,
    }) else {
        return;
    };
    let t = Tokens::get(ui.ctx());
    let mut edit: Option<Value> = None;
    // A double-click on the layer's thumbnail opens the fill picker.
    let open_key = egui::Id::new("shape-open-fill");
    let open = ui.ctx().data_mut(|d| d.get_temp::<u64>(open_key).filter(|v| *v == id.0).inspect(|_| d.remove::<u64>(open_key))).is_some();
    if open {
        ui.data_mut(|d| d.insert_temp(egui::Id::new(("props-section", "appearance")), true));
    }
    // The shared collapsible section headers (#155).
    if crate::props_layout::section(ui, "appearance", tl!("Appearance")) {
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(tl!("Fill")).color(t.text_dim).size(12.0));
            if let Some(c) = swatch_opening(ui, sh.fill.as_ref(), tl!("Set shape fill type"), open) {
                edit = Some(if c == "none" { json!({"fill": null}) } else { json!({"fill": c, "coalesce": key(id, "fill")}) });
            }
            ui.add_space(12.0);
            ui.label(egui::RichText::new(tl!("Stroke")).color(t.text_dim).size(12.0));
            edit = stroke_color_control(ui, &sh, id).or(edit.take());
            edit = stroke_width_control(ui, &sh, id, 60.0).or(edit.take());
        });
        if sh.stroke.is_some() {
            ui.horizontal(|ui| {
                edit = stroke_type_control(ui, &sh, id).or(edit.take());
                edit = stroke_align_control(ui, &sh, id).or(edit.take());
            });
        }
    }
    if crate::props_layout::section(ui, "liveShape", tl!("Shape")) {
        ui.horizontal_wrapped(|ui| {
            edit = box_controls(ui, &sh, id, 64.0).or(edit.take());
        });
        if sh.live.is_some() {
            ui.horizontal_wrapped(|ui| {
                edit = kind_controls(ui, &sh, id, true).or(edit.take());
            });
        }
    }
    apply_shape_edit(app, id, edit);
}

// Paths panel

fn thumb(ui: &egui::Ui, r: Rect, path: &Path, doc: &Document) {
    let t = Tokens::get(ui.ctx());
    // At the document's aspect ratio, like the Channels thumbnails.
    let r = crate::channels_panel::fit_thumb(r, doc.size.width, doc.size.height).0;
    ui.painter().rect_filled(r, 0.0, Color32::from_gray(if t.pro { 222 } else { 240 }));
    let (w, h) = (doc.size.width.max(1) as f64, doc.size.height.max(1) as f64);
    let s = (r.width() as f64 / w).min(r.height() as f64 / h);
    let off = r.center() - vec2((w * s) as f32 / 2.0, (h * s) as f32 / 2.0);
    let map = |q: [f64; 2]| pos2(off.x + (q[0] * s) as f32, off.y + (q[1] * s) as f32);
    for (pts, closed) in path_lines(path, &map) {
        if closed && pts.len() >= 3 {
            ui.painter().add(egui::Shape::closed_line(pts, Stroke::new(1.0, Color32::from_gray(40))));
        } else {
            ui.painter().add(egui::Shape::line(pts, Stroke::new(1.0, Color32::from_gray(40))));
        }
    }
}

/// What a Paths panel row is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathRow {
    Saved,
    Work,
    /// The selected layer's shape path or vector mask (temporary, italic).
    Layer,
}

/// A Paths panel row.
#[derive(Clone, Debug)]
pub struct PathEntry {
    pub name: String,
    pub path: Path,
    pub kind: PathRow,
}

/// The Paths panel's rows, top to bottom: saved paths, the work path, then the selected layer's
/// shape path ("<Layer> Shape Path") or vector mask ("<Layer> Vector Mask"), like Photoshop.
pub fn path_rows(doc: &Document, active: Option<photocraft_doc::LayerId>) -> Vec<PathEntry> {
    let mut rows: Vec<_> = doc.paths.iter().map(|p| PathEntry { name: p.name.clone(), path: p.path.clone(), kind: PathRow::Saved }).collect();
    if let Some(wp) = &doc.work_path {
        rows.push(PathEntry { name: "Work Path".into(), path: wp.clone(), kind: PathRow::Work });
    }
    if let Some(l) = active.and_then(|id| doc.layer(id)) {
        let layer_path = match &l.content {
            LayerContent::Shape(sh) => Some((format!("{} Shape Path", l.name), sh.path.clone())),
            _ => l.vector_mask.as_ref().map(|v| (format!("{} Vector Mask", l.name), v.path.clone())),
        };
        if let Some((name, path)) = layer_path {
            rows.push(PathEntry { name, path, kind: PathRow::Layer });
        }
    }
    rows
}

fn footer_id() -> egui::Id {
    egui::Id::new("paths-footer")
}

fn ctx_data_footer(ctx: &egui::Context, r: Rect) {
    ctx.data_mut(|d| d.insert_temp(footer_id(), r));
}

/// Where the Paths panel's button footer was drawn last frame.
pub fn paths_footer(ctx: &egui::Context) -> Option<Rect> {
    ctx.data(|d| d.get_temp(footer_id()))
}

/// Photoshop's default name for a saved path: the first free "Path N", counting from the number of
/// saved paths.
fn free_path_name(doc: &Document) -> String {
    let mut n = doc.paths.len().saturating_add(1);
    while doc.paths.iter().any(|p| p.name == format!("Path {n}")) {
        n = n.saturating_add(1);
        if n == usize::MAX {
            break;
        }
    }
    format!("Path {n}")
}

/// Commands offered by a Paths row's context menu. The row's path is passed explicitly so a
/// right-click acts on that row even when another path is selected in the panel.
fn path_context_actions(entry: &PathEntry, doc: &Document) -> Vec<(&'static str, &'static str, Value)> {
    let key = match entry.kind {
        PathRow::Work => "work".to_string(),
        PathRow::Layer => "layer".to_string(),
        PathRow::Saved => entry.name.clone(),
    };
    let mut actions = vec![
        ("Make Selection", "path.toSelection", json!({"name": key})),
        ("Fill Path", "path.fill", json!({"name": key})),
        ("Stroke Path…", "path.stroke", json!({"name": key})),
    ];
    if entry.kind == PathRow::Work {
        actions.push(("Save Path", "path.rename", json!({"name": "work", "to": free_path_name(doc)})));
    } else {
        let mut n = 1usize;
        while doc.paths.iter().any(|p| p.name == format!("{} copy {n}", entry.name)) {
            n = n.saturating_add(1);
            if n == usize::MAX {
                break;
            }
        }
        let copy_name = format!("{} copy {n}", entry.name);
        actions.push(("Duplicate Path", "path.set", json!({"name": copy_name, "path": photocraft_engine::vector_cmds::path_json(&entry.path)})));
    }
    if entry.kind != PathRow::Layer {
        actions.push(("Delete Path", "path.delete", json!({"name": key})));
    } else if entry.name.ends_with(" Vector Mask") {
        actions.push(("Delete Vector Mask", "layer.vectorMask.delete", json!({})));
    }
    actions
}

pub fn paths_panel(app: &mut PhotocraftApp, ui: &mut egui::Ui) {
    let t = Tokens::get(ui.ctx());
    let Some(st) = app.session.active() else {
        ui.label(egui::RichText::new(tl!("No document")).color(t.text_faint));
        return;
    };
    let doc = st.doc.clone();
    let rows = path_rows(&doc, st.active_layer);
    let has_layer_path = rows.iter().any(|r| r.kind == PathRow::Layer);
    let mut action: Option<(&str, Value)> = None;
    let mut stroke_dialog: Option<String> = None;
    // The buttons sit in a footer at the panel's bottom, like Photoshop's.
    let footer = 34.0;
    let fill = ui.available_height() > footer + 60.0;
    let rows_h = if fill { ui.available_height() - footer } else { f32::INFINITY };
    egui::ScrollArea::vertical().id_salt("path-rows").max_height(rows_h).min_scrolled_height(if fill { rows_h } else { 0.0 }).auto_shrink([false, !fill]).show(
        ui,
        |ui| {
            if rows.is_empty() {
                ui.label(egui::RichText::new(tl!("Draw with the Pen tool (P) or make a work path from a selection.")).color(t.text_faint).size(11.5));
            }
            for PathEntry { name, path, kind } in &rows {
                let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 36.0), Sense::click());
                let key = match kind {
                    PathRow::Work => "work".to_string(),
                    PathRow::Layer => "layer".to_string(),
                    PathRow::Saved => name.clone(),
                };
                // Rows are painted: name them for screen readers and UI tests.
                resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::SelectableLabel, true, name));
                let sel = app.ui.selected_path.as_deref() == Some(key.as_str());
                if sel {
                    ui.painter().rect_filled(r, 0.0, t.row_selected);
                } else if resp.hovered() {
                    ui.painter().rect_filled(r, 0.0, t.hover.gamma_multiply(0.5));
                }
                thumb(ui, Rect::from_min_size(pos2(r.left() + 8.0, r.top() + 4.0), vec2(28.0, 28.0)), path, &doc);
                let mut job = egui::text::LayoutJob::default();
                // Temporary paths (the work path, the selected layer's shape path or vector mask) are italic.
                let italics = *kind != PathRow::Saved;
                job.append(
                    if *kind == PathRow::Work { tl!(name) } else { name },
                    0.0,
                    egui::TextFormat { font_id: egui::FontId::proportional(12.0), color: t.text, italics, ..Default::default() },
                );
                let g = ui.painter().layout_job(job);
                ui.painter().galley(pos2(r.left() + 46.0, r.center().y - g.size().y / 2.0), g, t.text);
                if resp.clicked() {
                    app.ui.selected_path = Some(key.clone());
                }
                // Double-clicking the Work Path saves it (Photoshop's "Save Path").
                if resp.double_clicked() && *kind == PathRow::Work {
                    action = Some(("path.rename", json!({"name": "work", "to": free_path_name(&doc)})));
                }
                resp.context_menu(|ui| {
                    crate::widgets::menu_scroll(ui, |ui| {
                        ui.set_min_width(190.0);
                        let entry = PathEntry { name: name.clone(), path: path.clone(), kind: *kind };
                        let can_paint = app.session.active().and_then(|s| s.active_layer.and_then(|id| s.doc.layer(id))).is_some_and(|l| l.surface().is_some());
                        for (label, cmd, params) in path_context_actions(&entry, &doc) {
                            let enabled = !matches!(cmd, "path.fill" | "path.stroke") || can_paint;
                            let enabled = enabled && !crate::command_feedback::locked_edit(app, cmd);
                            let reason = (!enabled).then(|| crate::command_feedback::disabled_reason(app, cmd));
                            let shortcut = crate::shortcuts::shortcut_label(app, cmd);
                            if crate::widgets::command_menu_item(ui, tl!(label), shortcut.as_deref(), None, reason.as_deref()).clicked() {
                                if cmd == "path.stroke" {
                                    // Stroke Path… asks for the tool first, as in Photoshop (#2978).
                                    stroke_dialog = Some(params.get("name").and_then(Value::as_str).unwrap_or("work").to_string());
                                } else {
                                    action = Some((cmd, params));
                                }
                                ui.close();
                            }
                        }
                    });
                });
                ui.painter().line_segment([r.left_bottom(), r.right_bottom()], Stroke::new(1.0, t.separator));
            }
        },
    );
    ui.add_space(4.0);
    crate::widgets::hairline(ui);
    ui.add_space(2.0);
    let sel = app.ui.selected_path.clone().filter(|s| s != "layer" || has_layer_path).unwrap_or_else(|| "work".into());
    let footer_rect = ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        let fg = hex(app.session.tools.foreground);
        let items: [(&str, &str, &str, Value); 7] = [
            ("paint-bucket", "Fill path with foreground color", "path.fill", json!({"name": sel, "color": fg})),
            ("circle", "Stroke path with brush", "path.stroke", json!({"name": sel, "tool": "brush"})),
            ("square-dashed", "Load path as a selection", "path.toSelection", json!({"name": sel})),
            ("spline", "Make work path from selection", "select.toWorkPath", json!({"tolerance": 2.0})),
            ("square", "Add vector mask", "layer.vectorMask.fromPath", json!({"name": sel})),
            ("square-plus", "Create new path", "path.set", json!({"name": free_path_name(&doc), "path": {"subpaths": []}})),
            ("trash", "Delete path", "path.delete", json!({"name": sel})),
        ];
        // The layer's own path: deleting it deletes the vector mask (a shape keeps its path).
        let shape = rows.iter().any(|r| r.kind == PathRow::Layer && r.name.ends_with(" Shape Path"));
        let delete_layer_path = sel == "layer" && !shape;
        let items = items.map(|(icon, tip, cmd, p)| {
            if cmd == "path.delete" && delete_layer_path { (icon, "Delete vector mask", "layer.vectorMask.delete", json!({})) } else { (icon, tip, cmd, p) }
        });
        for (icon, tip, cmd, p) in items {
            let icon = if li_ui_kit::icons::exists(icon) { icon } else { "square" };
            if crate::icons::button(ui, icon, 24.0, false, tip).clicked() {
                if cmd == "path.stroke" && ui.input(|i| i.modifiers.alt) {
                    stroke_dialog = Some(sel.clone());
                } else {
                    action = Some((cmd, p));
                }
            }
        }
    });
    ctx_data_footer(ui.ctx(), footer_rect.response.rect);
    if let Some(name) = stroke_dialog {
        crate::canvas_tool_menu::stroke_path_dialog(app, &name);
    }
    if let Some((cmd, p)) = action
        && let Err(e) = app.run(cmd, p)
    {
        app.ui.status = e;
        app.ui.status_error = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app() -> PhotocraftApp {
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
        app.session.execute("file.new", json!({"width": 200, "height": 200})).unwrap();
        app.sync_views();
        app
    }

    #[test]
    fn paths_context_menu_uses_the_clicked_row_and_dispatches_commands() {
        let mut app = app();
        let path = json!({"subpaths": [{"closed": true, "knots": [
            {"anchor": [10, 10], "in": [10, 10], "out": [10, 10]},
            {"anchor": [80, 10], "in": [80, 10], "out": [80, 10]},
            {"anchor": [80, 80], "in": [80, 80], "out": [80, 80]}
        ]}]});
        app.run("path.set", json!({"name": "First", "path": path})).unwrap();
        app.run("path.set", json!({"name": "Second", "path": path})).unwrap();
        let doc = &app.session.active().unwrap().doc;
        let first = path_rows(doc, None).into_iter().find(|r| r.name == "First").unwrap();
        let entries = path_context_actions(&first, doc);
        assert_eq!(entries[0].1, "path.toSelection");
        assert_eq!(entries[0].2["name"], "First");
        assert!(entries.iter().all(|(_, id, _)| photocraft_engine::commands::find(id).is_some()));
        let (_, id, params) = entries.into_iter().find(|(_, id, _)| *id == "path.toSelection").unwrap();
        app.run(id, params).unwrap();
        assert!(app.session.active().unwrap().doc.selection.is_some());
        assert_eq!(app.session.journal.last().map(|(id, _)| id.as_str()), Some("path.toSelection"));

        app.run("path.set", json!({"name": "First copy 1", "path": path})).unwrap();
        let doc = &app.session.active().unwrap().doc;
        let first = path_rows(doc, None).into_iter().find(|r| r.name == "First").unwrap();
        let (_, _, duplicate) = path_context_actions(&first, doc).into_iter().find(|(_, id, _)| *id == "path.set").unwrap();
        assert_eq!(duplicate["name"], "First copy 2", "duplicate must not overwrite an existing path");
    }

    #[test]
    fn work_path_context_save_and_layer_path_deletion_rules() {
        let mut app = app();
        let path = json!({"subpaths": []});
        app.run("path.set", json!({"name": "work", "path": path})).unwrap();
        let doc = &app.session.active().unwrap().doc;
        let work = path_rows(doc, None).into_iter().find(|r| r.kind == PathRow::Work).unwrap();
        let entries = path_context_actions(&work, doc);
        assert!(entries.iter().any(|(_, id, _)| *id == "path.rename"));
        assert!(!entries.iter().any(|(_, id, _)| *id == "path.set"));
        let layer = PathEntry { kind: PathRow::Layer, ..work };
        let entries = path_context_actions(&layer, doc);
        assert!(!entries.iter().any(|(_, id, _)| *id == "path.delete"));
    }

    #[test]
    fn double_clicking_the_work_path_saves_it_under_a_free_name() {
        use egui_kittest::kittest::Queryable;
        let mut app = app();
        let path = json!({"subpaths": []});
        for name in ["Path 1", "Path 2", "work"] {
            app.run("path.set", json!({"name": name, "path": path})).unwrap();
        }
        app.run("path.delete", json!({"name": "Path 1"})).unwrap();
        let mut h = egui_kittest::Harness::builder()
            .with_size(egui::vec2(300., 300.))
            .with_step_dt(1. / 60.)
            .build_ui_state(|ui, app: &mut PhotocraftApp| paths_panel(app, ui), app);
        PhotocraftApp::setup_context(&h.ctx, crate::theme::ThemeKind::Studio);
        h.run_steps(2);
        let row = h.get_by_label("Work Path");
        row.click();
        row.click();
        h.run_steps(2);
        let app = h.state();
        assert!(!app.ui.status_error, "{}", app.ui.status);
        let doc = &app.session.active().unwrap().doc;
        assert!(doc.work_path.is_none());
        assert_eq!(doc.paths.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["Path 2", "Path 3"]);
    }

    #[test]
    fn ds_finding_borrowed_shape_options_allow_corner_editing() {
        use egui_kittest::kittest::Queryable;
        let mut app = app();
        // This popup edits the legacy representation. finish_shape now creates native
        // DesignShape metadata, whose production context bar is covered separately below.
        app.run("shape.create", json!({"kind": "rect", "rect": [10., 10., 100., 80.]})).unwrap();
        let doc = app.session.active().unwrap().doc.clone();
        let mut h = egui_kittest::Harness::builder().with_size(egui::vec2(1400., 160.)).build_ui_state(
            |ui, app: &mut PhotocraftApp| {
                ui.horizontal(|ui| {
                    assert!(shape_layer_bar(app, ui));
                });
            },
            app,
        );
        PhotocraftApp::setup_context(&h.ctx, crate::theme::ThemeKind::Studio);
        h.run_steps(3);
        h.get_by_label("Corners").click();
        h.run_steps(2);
        let at = h.get_by_label("Top-left corner radius").rect().center();
        h.hover_at(at);
        h.run_steps(1);
        h.event(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE });
        h.run_steps(1);
        h.event(egui::Event::PointerMoved(at + egui::vec2(25., 0.)));
        h.run_steps(1);
        h.event(egui::Event::PointerButton {
            pos: at + egui::vec2(25., 0.),
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
        });
        h.run_steps(2);
        let radius = |doc: &photocraft_doc::Document| {
            let sh = match &doc.layers.last().unwrap().content {
                LayerContent::Shape(sh) => sh,
                _ => panic!("shape"),
            };
            match sh.live.as_ref().unwrap() {
                photocraft_doc::vector::LiveShape::Rect { radii, .. } => radii[0],
                _ => panic!("rect"),
            }
        };
        assert_eq!(radius(&doc), 0.);
        assert!(radius(&h.state().session.active().unwrap().doc) > 0.);
    }

    #[test]
    fn native_shape_context_allows_corner_editing_in_both_personas() {
        use egui_kittest::kittest::Queryable;
        use photocraft_doc::vector_design::drawing::ShapeParameters;
        use photocraft_engine::toolsets::Persona;
        for persona in [Persona::Pixel, Persona::Vector] {
            let mut app = app();
            app.ui.tool = Tool::Rectangle;
            app.session.edit_prefs(|p| p.toolbar.persona = persona);
            finish_shape(&mut app, Tool::Rectangle, [10., 10.], [110., 90.], egui::Modifiers::NONE);
            let before = app.session.active().unwrap().doc.clone();
            let id = app.session.active().unwrap().active_layer.unwrap();
            let steps = app.session.active().unwrap().history.past_len();
            let mut h = egui_kittest::Harness::builder().with_size(egui::vec2(1400., 700.)).build_ui_state(
                move |ui, app: &mut PhotocraftApp| {
                    let mut state = std::mem::take(&mut app.shared_tools);
                    assert!(state.activate(app, "Rectangle", persona));
                    app.shared_tools = state;
                    assert!(crate::vector_integration::context(app, ui));
                },
                app,
            );
            PhotocraftApp::setup_context(&h.ctx, crate::theme::ThemeKind::Studio);
            h.run_steps(3);
            let at = h.get_by_role_and_label(egui::accesskit::Role::SpinButton, "Top left radius").rect().center();
            h.hover_at(at);
            h.run_steps(1);
            h.event(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE });
            h.run_steps(1);
            h.event(egui::Event::PointerMoved(at + egui::vec2(25., 0.)));
            h.run_steps(1);
            assert!(std::sync::Arc::ptr_eq(&before, &h.state().session.active().unwrap().doc), "{persona:?}: held drag stays detached");
            assert!(h.state().shared_tools.drawing.preview_layer.is_some());
            h.event(egui::Event::PointerButton {
                pos: at + egui::vec2(25., 0.),
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            });
            h.run_steps(2);
            let after = h.state().session.active().unwrap().doc.clone();
            let layer = after.layer(id).unwrap();
            let design = layer.vector.live_shape.as_ref().unwrap();
            let ShapeParameters::Rect { radii, .. } = design.parameters else { panic!("rectangle") };
            assert!(radii[0] > 0., "{persona:?}: radius changed");
            assert_eq!(radii[1..], [0.; 3], "other corners remain sharp");
            let LayerContent::Shape(shape) = &layer.content else { panic!("shape") };
            assert_eq!(shape.path, photocraft_vector::design_shapes::generate(design).unwrap());
            let LayerContent::Shape(original) = &before.layer(id).unwrap().content else { panic!("shape") };
            assert_ne!(shape.path, original.path, "corner editing updates geometry");
            assert_eq!(h.state().session.active().unwrap().history.past_len(), steps + 1);
            assert!(h.state().shared_tools.drawing.preview_layer.is_none());
            assert!(h.state_mut().session.undo());
            assert_eq!(h.state().session.active().unwrap().doc, before);
            assert!(h.state_mut().session.redo());
            assert_eq!(h.state().session.active().unwrap().doc, after);
        }
    }

    #[test]
    fn shape_drag_creates_layers_with_modifiers() {
        let mut app = app();
        finish_shape(&mut app, Tool::Rectangle, [10.0, 10.0], [60.0, 30.0], egui::Modifiers::SHIFT);
        let st = app.session.active().unwrap();
        let b = st.doc.layer(st.active_layer.unwrap()).unwrap().surface().unwrap().content_bounds();
        assert_eq!((b.width(), b.height()), (50, 50), "shift = square");
        finish_shape(&mut app, Tool::EllipseShape, [100.0, 100.0], [120.0, 110.0], egui::Modifiers::ALT);
        let st = app.session.active().unwrap();
        let b = st.doc.layer(st.active_layer.unwrap()).unwrap().surface().unwrap().content_bounds();
        assert!(b.x0.abs_diff(80) <= 1 && b.width().abs_diff(40) <= 1, "alt = from centre: {b:?}");
        finish_shape(&mut app, Tool::Line, [10.0, 150.0], [90.0, 152.0], egui::Modifiers::SHIFT);
        assert_eq!(app.session.active().unwrap().doc.layers.len(), 4);
    }

    #[test]
    fn shift_pressed_during_a_shape_drag_constrains_it() {
        // #668: ⇧ only counted when held at the press; Photoshop constrains when it is pressed
        // mid-drag (and stops when it is released).
        use crate::canvas::{ToolEvent, tool_event};
        for (tool, sides) in [(Tool::Polygon, 6), (Tool::Rectangle, 4), (Tool::EllipseShape, 0)] {
            let mut app = app();
            app.ui.tool = tool;
            app.ui.tool_options.polygon_sides = 6;
            let none = egui::Modifiers::NONE;
            tool_event(&mut app, ToolEvent::Down { x: 10.0, y: 10.0, pressure: 1.0 }, none);
            tool_event(&mut app, ToolEvent::Move { x: 40.0, y: 30.0, pressure: 1.0 }, none);
            tool_event(&mut app, ToolEvent::Move { x: 70.0, y: 40.0, pressure: 1.0 }, egui::Modifiers::SHIFT);
            tool_event(&mut app, ToolEvent::Up { x: 70.0, y: 40.0 }, egui::Modifiers::SHIFT);
            let st = app.session.active().unwrap();
            let l = st.doc.layer(st.active_layer.unwrap()).unwrap();
            assert!(matches!(l.content, LayerContent::Shape(_)), "{tool:?} ({sides} sides): a shape layer");
            let b = l.surface().unwrap().content_bounds();
            // The drag is 60 × 30; constrained, the shape's box is 60 × 60 (a hexagon is narrower
            // than its box, so the height tells).
            assert!(b.height().abs_diff(60) <= 1 && b.width() <= 61, "{tool:?}: ⇧ mid-drag keeps proportions: {b:?}");
        }
    }

    #[test]
    fn shape_preview_is_the_committed_path() {
        let mut app = app();
        app.ui.tool_options.corner_radius = 8.0;
        let preview = |app: &PhotocraftApp, tool, end| {
            shape_geometry(&app.ui.tool_options, tool, [10.0, 10.0], end, egui::Modifiers::ALT)
                .and_then(|p| photocraft_engine::vector_packages::drawing::geometry::generate(&p).ok())
        };
        for tool in [Tool::Rectangle, Tool::EllipseShape, Tool::Triangle, Tool::Polygon, Tool::Line] {
            let shown = preview(&app, tool, [60.0, 30.0]).unwrap();
            finish_shape(&mut app, tool, [10.0, 10.0], [60.0, 30.0], egui::Modifiers::ALT);
            let st = app.session.active().unwrap();
            let LayerContent::Shape(sh) = &st.doc.layer(st.active_layer.unwrap()).unwrap().content else { panic!("{tool:?}: no shape layer") };
            assert_eq!(sh.path, shown, "{tool:?}");
        }
        assert!(preview(&app, Tool::Rectangle, [10.2, 40.0]).is_none(), "too thin to draw");
        assert!(photocraft_engine::vector_cmds::shape_path(&json!({"kind": "nope", "rect": [0, 0, 5, 5]})).is_err());
        assert!(photocraft_engine::vector_cmds::shape_path(&json!({"kind": "rect"})).is_err());
    }

    #[test]
    fn pen_builds_and_closes_a_work_path() {
        let mut app = app();
        app.ui.tool = Tool::Pen;
        for (x, y) in [(20.0, 20.0), (120.0, 20.0)] {
            pen_down(&mut app, x, y);
            pen_up(&mut app);
        }
        pen_down(&mut app, 120.0, 120.0);
        pen_move(&mut app, 140.0, 140.0); // smooth knot
        pen_up(&mut app);
        pen_down(&mut app, 20.5, 20.5); // click the first anchor: close
        pen_up(&mut app);
        assert!(app.ui.pen.is_none());
        let wp = app.session.active().unwrap().doc.work_path.clone().unwrap();
        assert!(wp.subpaths[0].closed && wp.subpaths[0].knots.len() == 3);
        assert!(wp.subpaths[0].knots[2].smooth);
        // Path Selection moves it.
        path_selection_finish(&mut app, [50.0, 50.0], [60.0, 55.0]);
        let wp = app.session.active().unwrap().doc.work_path.clone().unwrap();
        assert_eq!((wp.subpaths[0].knots[0].anchor.x, wp.subpaths[0].knots[0].anchor.y), (30.0, 25.0));
    }

    /// A finished work path is drawn whenever the Pen or Path Selection is active, but ⌫ / Delete
    /// reached Edit › Clear (the pixels under it), so it looked impossible to delete. With these
    /// tools the key deletes the path in one undoable step and leaves the pixels; other tools keep
    /// Edit › Clear.
    #[test]
    fn delete_with_the_pen_deletes_the_finished_work_path_not_the_pixels() {
        use egui::Key;
        let _gpu_gate = crate::gpu_test_support::lock();
        let mut h = crate::canvas_test_support::canvas_harness(Tool::Pen, None);
        h.state_mut().run("layer.new.layer", json!({})).unwrap();
        h.state_mut()
            .session
            .edit("paint", |doc, a| {
                doc.layer_mut(a.unwrap()).unwrap().surface_mut().unwrap().fill_rect(photocraft_geom::Rect::new(0, 0, 200, 150), &[1.0, 0.0, 0.0, 1.0]);
                Ok(())
            })
            .unwrap();
        let path = json!({"subpaths": [{"closed": false, "knots": [[20, 20], [120, 20], [120, 100]]}]});
        h.state_mut().run("path.set", json!({"name": "work", "path": path})).unwrap();
        h.run_steps(2);
        let work = |h: &egui_kittest::Harness<'static, PhotocraftApp>| h.state().session.active().unwrap().doc.work_path.is_some();
        let red = |h: &egui_kittest::Harness<'static, PhotocraftApp>| {
            let st = h.state().session.active().unwrap();
            st.doc.layer(st.active_layer.unwrap()).unwrap().surface().unwrap().rgba(60, 60) == [1.0, 0.0, 0.0, 1.0]
        };
        assert!(work(&h) && h.state().ui.pen.is_none(), "a finished work path");
        let steps = h.state().session.active().unwrap().history.past_len();

        h.key_press(Key::Delete);
        h.run_steps(2);
        assert!(!work(&h), "Delete deletes the work path");
        assert!(red(&h), "and leaves the pixels under it");
        assert_eq!(h.state().session.active().unwrap().history.past_len(), steps + 1, "one History step");
        h.state_mut().run("edit.undo", json!({})).unwrap();
        assert!(work(&h), "Undo brings it back");

        h.state_mut().ui.tool = Tool::PathSelection;
        h.key_press(Key::Backspace);
        h.run_steps(2);
        assert!(!work(&h), "Backspace with Path Selection deletes it too");
        h.state_mut().run("edit.undo", json!({})).unwrap();

        h.state_mut().ui.tool = Tool::Brush;
        h.key_press(Key::Delete);
        h.run_steps(2);
        assert!(work(&h), "another tool's Delete is Edit › Clear, not Delete Path");
    }

    #[test]
    fn opening_a_new_document_finishes_the_previous_pen_path() {
        let mut app = app();
        app.ui.tool = Tool::Pen;
        for (x, y) in [(20.0, 20.0), (120.0, 20.0)] {
            pen_down(&mut app, x, y);
            pen_up(&mut app);
        }
        assert!(app.ui.pen.is_some(), "the draft is open");
        let original = app.session.active().unwrap().doc.id;
        app.run("file.new", json!({"width": 300, "height": 200})).unwrap();
        assert!(app.ui.pen.is_none(), "the Pen draft must not overlay the new document");
        let docs = app.session.documents();
        assert_eq!(docs.len(), 2);
        assert_eq!(docs[0].doc.id, original);
        assert_eq!(docs[0].doc.work_path.as_ref().unwrap().subpaths[0].knots.len(), 2);
        assert!(docs[1].doc.work_path.is_none(), "the new document starts with no path");
    }

    /// #534: dragging in a shape's fill picker, opened from the Properties panel at the right edge
    /// of the window, keeps the picker in place (it flipped from side to side as its width
    /// followed the colour readouts, which moved it under the pointer).
    #[test]
    fn shape_colour_picker_stays_put_while_dragging() {
        use egui::{PointerButton, vec2};
        use egui_kittest::kittest::Queryable;
        let mut app = app();
        let id = app.run("shape.create", json!({"kind": "rect", "rect": [10, 10, 100, 60], "fill": "#3070c0"})).unwrap()["layer"].as_u64().unwrap();
        let mut h = egui_kittest::Harness::builder().with_size(vec2(1440.0, 900.0)).build_ui_state(
            move |ui, app: &mut PhotocraftApp| {
                // Fonts set up after the first frame only apply from the next one.
                if !ui.ctx().fonts(|f| f.families().contains(&egui::FontFamily::Name("medium".into()))) {
                    return;
                }
                egui::Panel::right("properties").resizable(false).exact_size(285.0).show(ui, |ui| shape_properties(app, ui, photocraft_doc::LayerId(id)));
            },
            app,
        );
        PhotocraftApp::setup_context(&h.ctx, crate::theme::ThemeKind::Pro);
        h.run_steps(4);
        let label = h.query_all(egui_kittest::kittest::by().label("Fill").include_labels()).next().expect("the Fill label").rect();
        // The swatch is right of its label.
        let swatch = egui::pos2(label.right() + 17.0, label.center().y);
        let press = |h: &mut egui_kittest::Harness<'_, PhotocraftApp>, pos, pressed| {
            h.event(egui::Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE });
            h.step();
        };
        h.hover_at(swatch);
        h.step();
        press(&mut h, swatch, true);
        press(&mut h, swatch, false);
        h.run_steps(3);
        let popup = |h: &egui_kittest::Harness<'_, PhotocraftApp>| {
            h.ctx.memory(|m| m.areas().visible_layer_ids().into_iter().filter(|l| l.order == egui::Order::Foreground).find_map(|l| m.area_rect(l.id)))
        };
        let opened = popup(&h).expect("the picker opened");
        let fill = |h: &egui_kittest::Harness<'_, PhotocraftApp>| {
            let st = h.state().session.active().unwrap();
            match &st.doc.layer(photocraft_doc::LayerId(id)).unwrap().content {
                LayerContent::Shape(sh) => sh.fill.clone(),
                _ => None,
            }
        };
        let before = fill(&h);
        // Drag across the picker's colour area.
        let start = opened.min + vec2(60.0, opened.height() * 0.5);
        h.hover_at(start);
        h.step();
        press(&mut h, start, true);
        for i in 1..=10 {
            h.event(egui::Event::PointerMoved(start + vec2(i as f32 * 5.0, i as f32)));
            h.step();
            let r = popup(&h).expect("the picker stays open");
            assert_eq!(r.left_top(), opened.left_top(), "step {i}: the picker moved from {opened:?} to {r:?}");
            assert!(h.ctx.content_rect().contains_rect(r), "step {i}: {r:?} runs off the window");
        }
        press(&mut h, start, false);
        assert_ne!(fill(&h), before, "the drag picked a colour");
    }
}

#[cfg(test)]
#[path = "path_selection_tests.rs"]
mod path_selection_tests;

#[cfg(test)]
mod zero_axis_options_regression {
    #[test]
    fn zero_height_curve_options_do_not_publish_idle_edits() {
        let shape = photocraft_doc::ShapeLayer {
            path: photocraft_doc::Path::new(vec![photocraft_doc::Subpath::polyline(&[(20., 90.), (220., 90.)])]),
            ..Default::default()
        };
        let mut h = egui_kittest::Harness::builder().with_size(egui::vec2(800., 80.)).build_ui_state(
            |ui, shape| {
                ui.horizontal(|ui| assert!(super::box_controls(ui, shape, photocraft_doc::LayerId(1), 62.).is_none()));
            },
            shape,
        );
        h.run_steps(5);
    }
}
