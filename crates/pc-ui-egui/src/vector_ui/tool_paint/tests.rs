use egui::{Event, Modifiers, PointerButton, Pos2, vec2};
use egui_kittest::{Harness, kittest::Queryable};
use photocraft_doc::{Color, Fill, ShapeLayer};
use photocraft_engine::{toolsets::Persona, vector_packages::pen::Mode};
use serde_json::json;

use super::super::tests::app;
use super::super::{active_shape, finish_pen_drafts, finish_shape, pen_commit, pen_down, pen_up};
use crate::PhotocraftApp;
use crate::canvas::ToolEvent;
use crate::state::Tool;

/// `#cc3366`, `#336699`: exact in the 8-bit hex the custom shapes are placed with.
const FILL: [f32; 4] = [0.8, 0.2, 0.4, 1.0];
const STROKE: [f32; 4] = [0.2, 0.4, 0.6, 1.0];
const BLACK: [f32; 4] = [0.0, 0.0, 0.0, 1.0];
const WHITE: [f32; 4] = [1.0; 4];

fn solid([r, g, b, a]: [f32; 4]) -> Fill {
    Fill::Solid(Color::rgba(r, g, b, a))
}

fn drawn(app: &PhotocraftApp) -> ShapeLayer {
    active_shape(app).expect("a shape layer").1
}

/// Fill and stroke colours of the shape just drawn.
fn paints(app: &PhotocraftApp) -> (Option<Fill>, Option<Fill>) {
    let sh = drawn(app);
    (sh.fill, sh.stroke.map(|s| s.paint))
}

fn main_colors(app: &PhotocraftApp) -> [[f32; 4]; 2] {
    [app.session.tools.foreground, app.session.tools.background]
}

fn canvas_drag(app: &mut PhotocraftApp, tool: &str, clicks: &[[f64; 2]]) {
    let mut tools = std::mem::take(&mut app.shared_tools);
    assert!(tools.activate(app, tool, app.session.prefs().toolbar.persona), "{tool}");
    tools.shape_mode = true;
    tools.pen.options = app.ui.tool_options.pen_options.clone();
    tools.snapping.enabled = false;
    if tool == "Pen" {
        for &[x, y] in clicks {
            tools.pointer(app, ToolEvent::Down { x, y, pressure: 1.0 }, Modifiers::NONE).unwrap();
            tools.pointer(app, ToolEvent::Up { x, y }, Modifiers::NONE).unwrap();
        }
    } else {
        let ([x, y], [x1, y1]) = (clicks[0], clicks[1]);
        tools.pointer(app, ToolEvent::Down { x, y, pressure: 1.0 }, Modifiers::NONE).unwrap();
        tools.pointer(app, ToolEvent::Move { x: x1, y: y1, pressure: 1.0 }, Modifiers::NONE).unwrap();
        tools.pointer(app, ToolEvent::Up { x: x1, y: y1 }, Modifiers::NONE).unwrap();
    }
    app.shared_tools = tools;
    finish_pen_drafts(app);
}

#[test]
fn every_way_to_draw_a_shape_uses_the_shape_tools_own_paint() {
    type Draw = fn(&mut PhotocraftApp);
    let filled: [(&str, Draw); 6] = [
        ("Rectangle drag", |app| finish_shape(app, Tool::Rectangle, [20.0, 20.0], [100.0, 80.0], Modifiers::NONE)),
        ("Custom Shape drag", |app| finish_shape(app, Tool::CustomShape, [20.0, 20.0], [100.0, 80.0], Modifiers::NONE)),
        ("Rectangle on the canvas", |app| canvas_drag(app, "Rectangle", &[[20.0, 20.0], [100.0, 80.0]])),
        ("Pen on the canvas", |app| canvas_drag(app, "Pen", &[[20.0, 20.0], [100.0, 20.0], [60.0, 90.0]])),
        ("Pen", |app| {
            for (x, y) in [(20.0, 20.0), (100.0, 20.0), (60.0, 90.0)] {
                pen_down(app, x, y);
                pen_up(app);
            }
            pen_commit(app, false);
        }),
        ("saved Pen draft", |app| {
            let knots = [[20.0, 20.0], [100.0, 20.0], [60.0, 90.0]].map(|p| [p; 3]).to_vec();
            app.ui.pen = Some(super::super::PenPath { knots, ..Default::default() });
            pen_commit(app, true);
        }),
    ];
    let stroked: [(&str, Draw); 4] = [
        ("Line drag", |app| finish_shape(app, Tool::Line, [20.0, 20.0], [100.0, 80.0], Modifiers::NONE)),
        ("Line on the canvas", |app| canvas_drag(app, "Line", &[[20.0, 20.0], [100.0, 80.0]])),
        ("Spiral on the canvas", |app| canvas_drag(app, "Spiral", &[[20.0, 20.0], [100.0, 80.0]])),
        ("Pen in Line mode", |app| {
            app.ui.tool_options.pen_options.mode = Mode::Line;
            canvas_drag(app, "Pen", &[[20.0, 20.0], [100.0, 80.0]]);
        }),
    ];
    let expected = [(Some(solid(FILL)), Some(solid(STROKE))), (None, Some(solid(FILL)))];
    for (cases, expected) in [(&filled[..], &expected[0]), (&stroked[..], &expected[1])] {
        for (name, draw) in cases {
            let mut app = app();
            app.ui.tool_options.vector_mode = "shape".into();
            app.ui.tool_options.shape_fill_color = FILL;
            app.ui.tool_options.shape_stroke_color = STROKE;
            app.ui.tool_options.stroke_width = 4.0;
            app.run("tools.setColors", json!({"foreground": "#00ff00", "background": "#ffff00"})).unwrap();
            draw(&mut app);
            assert!(!app.ui.status_error, "{name}: {}", app.ui.status);
            assert_eq!(&paints(&app), expected, "{name}");
        }
    }
}

fn bar_harness(app: PhotocraftApp) -> Harness<'static, PhotocraftApp> {
    let mut h = Harness::builder().with_size(vec2(1800.0, 700.0)).build_ui_state(
        |ui, app: &mut PhotocraftApp| {
            if ui.ctx().fonts(|f| f.families().contains(&egui::FontFamily::Name("medium".into()))) {
                crate::panels::options_bar(app, ui);
            }
        },
        app,
    );
    PhotocraftApp::setup_context(&h.ctx, crate::theme::ThemeKind::Pro);
    h.run_steps(4);
    h
}

fn click_at(h: &mut Harness<'_, PhotocraftApp>, pos: Pos2) {
    h.hover_at(pos);
    h.step();
    for pressed in [true, false] {
        h.event(Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE });
        h.run_steps(2);
    }
}

fn click(h: &mut Harness<'_, PhotocraftApp>, label: &str) {
    let pos = h.get_by_label(label).rect().center();
    click_at(h, pos);
}

/// Opens the swatch named `label` and picks a colour in its picker.
fn pick(h: &mut Harness<'_, PhotocraftApp>, label: &str) {
    click(h, label);
    let popup = h
        .ctx
        .memory(|m| m.areas().visible_layer_ids().into_iter().filter(|l| l.order == egui::Order::Foreground).find_map(|l| m.area_rect(l.id)))
        .expect("the picker opened");
    click_at(h, popup.min + vec2(120.0, popup.height() * 0.4));
    h.key_press(egui::Key::Escape);
    h.run_steps(3);
}

#[test]
fn picking_a_fill_or_stroke_leaves_the_foreground_and_background_alone() {
    for (tool, persona) in [
        (Tool::Rectangle, Persona::Pixel),
        (Tool::Rectangle, Persona::Vector),
        (Tool::EllipseShape, Persona::Pixel),
        (Tool::Star, Persona::Pixel),
        (Tool::CustomShape, Persona::Pixel),
        (Tool::Pen, Persona::Pixel),
    ] {
        let mut app = app();
        app.ui.tool = tool;
        app.ui.tool_options.vector_mode = "shape".into();
        app.session.edit_prefs(|p| p.toolbar.persona = persona);
        let mut h = bar_harness(app);
        pick(&mut h, "Set shape fill type");
        pick(&mut h, "Set shape stroke type");
        let o = h.state().ui.tool_options.clone();
        assert_ne!(o.shape_fill_color, BLACK, "{tool:?}: a fill was picked");
        assert_ne!(o.shape_stroke_color, WHITE, "{tool:?}: a stroke was picked");
        assert_eq!(o.stroke_width, 3.0, "{tool:?}: picking a stroke turns it on");
        assert_eq!(main_colors(h.state()), [BLACK, WHITE], "{tool:?}");

        h.state_mut().run("tools.setColors", json!({"foreground": "#00ff00", "background": "#ffff00"})).unwrap();
        h.run_steps(2);
        assert_eq!(h.state().ui.tool_options, o, "{tool:?}: a new foreground and background leave the tool's paint alone");

        click(&mut h, "Set shape fill type");
        click(&mut h, "No Color");
        assert!(!h.state().ui.tool_options.shape_fill, "{tool:?}");
        assert_eq!(h.state().ui.tool_options.shape_fill_color, o.shape_fill_color, "{tool:?}: No Color keeps the colour");
    }
}

#[test]
fn the_options_bar_swatches_show_the_tools_colours() {
    fn rects(shape: &egui::Shape, out: &mut Vec<(egui::Rect, egui::Color32)>) {
        match shape {
            egui::Shape::Rect(r) => out.push((r.rect, r.fill)),
            egui::Shape::Vec(v) => v.iter().for_each(|s| rects(s, out)),
            _ => {}
        }
    }
    let mut app = app();
    app.ui.tool = Tool::Rectangle;
    app.ui.tool_options.shape_fill_color = FILL;
    app.ui.tool_options.shape_stroke_color = STROKE;
    app.ui.tool_options.stroke_width = 4.0;
    let h = bar_harness(app);
    let mut painted = Vec::new();
    h.output().shapes.iter().for_each(|s| rects(&s.shape, &mut painted));
    for (label, color) in [("Set shape fill type", [204, 51, 102]), ("Set shape stroke type", [51, 102, 153])] {
        let at = h.get_by_label(label).rect();
        let [r, g, b] = color;
        assert!(painted.contains(&(at, egui::Color32::from_rgb(r, g, b))), "{label} at {at:?}");
    }
}

#[test]
fn a_selected_shape_and_the_next_one_take_the_picked_fill() {
    for tool in [Tool::Rectangle, Tool::CustomShape] {
        let mut app = app();
        app.ui.tool = tool;
        finish_shape(&mut app, tool, [20.0, 20.0], [100.0, 80.0], Modifiers::NONE);
        let steps = app.session.active().unwrap().history.past_len();
        let mut h = bar_harness(app);
        pick(&mut h, "Set shape fill type");
        let app = h.state_mut();
        let picked = app.ui.tool_options.shape_fill_color;
        assert_ne!(picked, BLACK, "{tool:?}");
        assert_eq!(drawn(app).fill, Some(solid(picked)), "{tool:?}: the selected shape is recoloured");
        assert_eq!(app.session.active().unwrap().history.past_len(), steps + 1, "{tool:?}: in one step");
        assert_eq!(main_colors(app), [BLACK, WHITE], "{tool:?}");
        finish_shape(app, tool, [110.0, 20.0], [180.0, 80.0], Modifiers::NONE);
        assert_eq!(drawn(app).fill, Some(solid(picked)), "{tool:?}: and so is the next one");
    }
}

#[test]
fn a_stroke_turned_on_by_its_width_has_the_tools_stroke_colour() {
    let mut app = app();
    app.ui.tool = Tool::Rectangle;
    app.ui.tool_options.shape_stroke_color = STROKE;
    finish_shape(&mut app, Tool::Rectangle, [20.0, 20.0], [100.0, 80.0], Modifiers::NONE);
    let (id, shape) = active_shape(&app).unwrap();
    let mut edit = json!({"stroke": {"width": 5.0}});
    super::adopt(&mut app, &shape, Some(&mut edit));
    super::apply_shape_edit(&mut app, id, Some(edit));
    let stroke = drawn(&app).stroke.unwrap();
    assert_eq!((stroke.width, stroke.paint), (5.0, solid(STROKE)));
    assert_eq!((app.ui.tool_options.stroke_width, app.ui.tool_options.shape_stroke_color), (5.0, STROKE));
}

#[test]
fn the_line_tools_colour_recolours_the_selected_line_and_the_next() {
    let mut app = app();
    app.ui.tool = Tool::Line;
    finish_shape(&mut app, Tool::Line, [20.0, 20.0], [100.0, 80.0], Modifiers::NONE);
    let width = drawn(&app).stroke.unwrap().width;
    let mut h = bar_harness(app);
    assert!(h.query_by_label("Set shape fill type").is_none(), "a line has one colour");
    pick(&mut h, "Color");
    let app = h.state_mut();
    let picked = app.ui.tool_options.shape_fill_color;
    assert_ne!(picked, BLACK);
    let line = drawn(app).stroke.unwrap();
    assert_eq!((line.paint, line.width), (solid(picked), width));
    assert_eq!(main_colors(app), [BLACK, WHITE]);
    finish_shape(app, Tool::Line, [110.0, 20.0], [180.0, 80.0], Modifiers::NONE);
    assert_eq!(drawn(app).stroke.unwrap().paint, solid(picked));
}

#[test]
fn a_see_through_line_gives_the_next_shape_an_opaque_fill() {
    let mut app = app();
    app.ui.tool = Tool::Line;
    finish_shape(&mut app, Tool::Line, [20.0, 20.0], [100.0, 80.0], Modifiers::NONE);
    let (id, _) = active_shape(&app).unwrap();
    super::apply_shape_edit(&mut app, id, Some(json!({"stroke": {"color": [0.0, 0.0, 0.0, 0.5]}})));
    let mut h = bar_harness(app);
    pick(&mut h, "Color");
    let picked = h.state().ui.tool_options.shape_fill_color;
    assert_ne!(picked, BLACK);
    assert_eq!(picked[3], 1.0, "the Fill swatch has no opacity to show");
    let [r, g, b, _] = picked;
    assert_eq!(drawn(h.state()).stroke.unwrap().paint, solid([r, g, b, 0.5]), "the line keeps its own opacity");

    h.state_mut().ui.tool = Tool::Rectangle;
    finish_shape(h.state_mut(), Tool::Rectangle, [110.0, 20.0], [180.0, 80.0], Modifiers::NONE);
    assert_eq!(drawn(h.state()).fill, Some(solid(picked)));
}

#[test]
fn the_line_tools_colour_has_no_opacity_to_set() {
    let mut app = app();
    app.ui.tool = Tool::Line;
    let mut h = bar_harness(app);
    let before = h.query_all_by_label("Opacity").count();
    click(&mut h, "Color");
    h.run_steps(2);
    assert_eq!(h.query_all_by_label("Opacity").count(), before);
}
