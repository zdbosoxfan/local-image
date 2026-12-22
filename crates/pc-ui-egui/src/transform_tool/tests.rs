use super::*;

fn session() -> TransformSession {
    TransformSession {
        session: 1,
        layer: 1,
        rect: [0.0, 0.0, 100.0, 50.0],
        quad: corners([0.0, 0.0, 100.0, 50.0]),
        pivot: [50.0, 25.0],
        interpolation: "bicubic".into(),
        warp: None,
        selection: false,
        target: None,
        made: None,
        mode: Default::default(),
    }
}

#[test]
fn transform_bar_pins_warp_cancel_and_commit() {
    use egui_kittest::Harness;
    use egui_kittest::kittest::Queryable;
    let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
    app.ui.transform = Some(session());
    let width = 720.0;
    let mut h = Harness::builder().with_size(vec2(width, 48.0)).build_ui_state(
        |ui, app: &mut PhotocraftApp| {
            if !ui.ctx().fonts(|f| f.families().contains(&egui::FontFamily::Name("medium".into()))) {
                return;
            }
            ui.horizontal_centered(|ui| options_bar(app, ui));
        },
        app,
    );
    PhotocraftApp::setup_context(&h.ctx, crate::theme::ThemeKind::Studio);
    h.run_steps(6);
    let commit = h.get_by_label("Commit transform").rect();
    let cancel = h.get_by_label("Cancel transform").rect();
    let mode = h.get_by_label("Switch between free transform and warp modes").rect();
    assert!(commit.right() > width - 36.0, "commit sits on the right: {commit:?}");
    assert!(cancel.right() < commit.left() + 1.0, "cancel is left of commit");
    assert!(mode.right() < cancel.left() + 1.0, "warp switch is left of cancel");
    h.get_by_label("Switch between free transform and warp modes").click();
    h.run_steps(2);
    assert!(h.state().ui.transform.as_ref().unwrap().warp.is_some());
    h.get_by_label("Switch between free transform and warp modes").click();
    h.run_steps(2);
    assert!(h.state().ui.transform.as_ref().unwrap().warp.is_none());
    h.get_by_label("Cancel transform").click();
    h.run_steps(2);
    assert!(h.state().ui.transform.is_none());
}

fn drag(s: &mut TransformSession, from: [f64; 2], to: [f64; 2], mods: egui::Modifiers) {
    let g = Gesture { hit: hit(s, from, 8.0), start: from, quad0: s.quad, pivot0: s.pivot };
    apply_drag(s, g, to, mods);
}

fn close(a: [[f64; 2]; 4], b: [[f64; 2]; 4]) -> bool {
    a.iter().flatten().zip(b.iter().flatten()).all(|(x, y)| (x - y).abs() < 1e-6)
}

/// On a box smaller than the handles' grab areas the nearest handle wins, so the reference
/// point at the centre doesn't take presses on the corners and edges.
#[test]
fn the_nearest_handle_wins_on_a_small_box() {
    let mut s = session();
    s.quad = corners([0.0, 0.0, 16.0, 16.0]);
    s.pivot = [8.0, 8.0];
    assert_eq!(hit(&s, [0.0, 0.0], 12.0), Hit::Corner(0));
    assert_eq!(hit(&s, [16.0, 17.0], 12.0), Hit::Corner(2));
    assert_eq!(hit(&s, [8.0, -1.0], 12.0), Hit::Edge(0));
    assert_eq!(hit(&s, [8.0, 8.0], 12.0), Hit::Pivot);
    assert_eq!(hit(&s, [40.0, 40.0], 12.0), Hit::Outside);
}

#[test]
fn interior_patch_points_are_hidden_and_grid_anchors_stay() {
    assert!(on_section_edge(0, 0) && on_section_edge(1, 0) && on_section_edge(0, 2));
    assert!(!on_section_edge(1, 1) && !on_section_edge(2, 2));
    let b = [0.0, 0.0, 30.0, 30.0];
    let w = Warp::custom(BezierMesh::identity(b, 1, 1), b);
    assert!(warp_hit(&w, [10.0, 10.0], 4.0).is_none(), "the point inside the patch is not shown");
    assert_eq!(warp_hit(&w, [0.0, 0.0], 4.0), Some(0));
    let grid = Warp::custom(BezierMesh::identity(b, 3, 3), b);
    assert_eq!(warp_hit(&grid, [10.0, 10.0], 4.0), Some(33), "a grid-corner anchor stays draggable");
    assert!(warp_hit(&grid, [30.0 / 9.0, 30.0 / 9.0], 2.0).is_none());
}

#[test]
fn grid_menu_reads_default_and_even_presets() {
    let b = [0.0, 0.0, 100.0, 80.0];
    let plain = BezierMesh::identity(b, 1, 1);
    assert_eq!(warp_grid_id(&plain), "default");
    assert_eq!(warp_grid_id(&BezierMesh::identity(b, 3, 3)), "3");
    assert_eq!(warp_grid_id(&BezierMesh::identity(b, 4, 4)), "4");
    assert_eq!(warp_grid_id(&BezierMesh::identity(b, 5, 5)), "5");
    assert_eq!(warp_grid_id(&BezierMesh::identity(b, 2, 2)), "custom");
    let mut split = plain.clone();
    assert!(split.split_u(0.5));
    assert_eq!(warp_grid_id(&split), "custom");
    assert!(single_patch(&plain));
    assert!(!single_patch(&BezierMesh::identity(b, 3, 3)));
}

#[test]
fn split_tool_places_the_line_where_the_pointer_releases() {
    let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
    app.session.execute("file.new", json!({"width": 64, "height": 64})).unwrap();
    app.sync_views();
    app.session.execute("layer.new.layer", json!({})).unwrap();
    app.session
        .edit("paint", |doc, a| {
            doc.layer_mut(a.unwrap()).unwrap().surface_mut().unwrap().fill_rect(photocraft_geom::Rect::new(8, 8, 32, 32), &[1.0, 0.0, 0.0, 1.0]);
            Ok(())
        })
        .unwrap();
    begin_warp(&mut app, &egui::Context::default()).unwrap();
    app.transform_preview.as_mut().unwrap().split_tool = Some(SplitTool::Vertical);
    let knots = |app: &PhotocraftApp| app.ui.transform.as_ref().unwrap().warp.as_ref().unwrap().mesh.as_ref().unwrap().us.clone();
    assert_eq!(knots(&app).len(), 2);
    let mods = egui::Modifiers::NONE;
    warp_pointer(&mut app, ToolEvent::Down { x: 20.0, y: 20.0, pressure: 1.0 }, 2.0, mods);
    warp_pointer(&mut app, ToolEvent::Move { x: 14.0, y: 20.0, pressure: 1.0 }, 2.0, mods);
    assert_eq!(knots(&app).len(), 2, "the line is only a guide until release");
    warp_pointer(&mut app, ToolEvent::Up { x: 14.0, y: 20.0 }, 2.0, mods);
    let us = knots(&app);
    let has = |ks: &[f64], u: f64| ks.iter().any(|k| (k - u).abs() < 0.02);
    // The default grid's thirds stay; the release cuts the section that contains it.
    assert!(has(&us, 0.25) && has(&us, 1.0 / 3.0) && has(&us, 2.0 / 3.0), "{us:?}");
    let vs = app.ui.transform.as_ref().unwrap().warp.as_ref().unwrap().mesh.as_ref().unwrap().vs.clone();
    assert!(has(&vs, 1.0 / 3.0) && has(&vs, 2.0 / 3.0), "horizontal sections stay: {vs:?}");
    assert!(app.transform_preview.as_ref().unwrap().split_tool.is_some(), "the tool stays armed");
    // Option-click in the open places both lines, without a button armed.
    app.transform_preview.as_mut().unwrap().split_tool = None;
    let alt = egui::Modifiers::ALT;
    warp_pointer(&mut app, ToolEvent::Down { x: 20.0, y: 20.0, pressure: 1.0 }, 2.0, alt);
    warp_pointer(&mut app, ToolEvent::Up { x: 20.0, y: 20.0 }, 2.0, alt);
    let m = app.ui.transform.as_ref().unwrap().warp.as_ref().unwrap().mesh.as_ref().unwrap();
    assert!(m.us.len() == us.len() + 1 && has(&m.vs, 0.5), "crosswise cuts the open section: us {:?} vs {:?}", m.us, m.vs);
}

#[test]
fn split_of_a_grid_cuts_one_section_and_keeps_the_rest() {
    let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
    app.session.execute("file.new", json!({"width": 64, "height": 64})).unwrap();
    app.sync_views();
    app.session.execute("layer.new.layer", json!({})).unwrap();
    app.session
        .edit("paint", |doc, a| {
            doc.layer_mut(a.unwrap()).unwrap().surface_mut().unwrap().fill_rect(photocraft_geom::Rect::new(8, 8, 32, 32), &[1.0, 0.0, 0.0, 1.0]);
            Ok(())
        })
        .unwrap();
    begin_warp(&mut app, &egui::Context::default()).unwrap();
    let rect = app.ui.transform.as_ref().unwrap().rect;
    let before = BezierMesh::identity(rect, 3, 3);
    app.ui.transform.as_mut().unwrap().warp = Some(Warp::custom(before.clone(), rect));
    // Middle of the centre column (s = 0.5), inside the top row of cells.
    let x = rect[0] + 0.5 * (rect[2] - rect[0]);
    let y = rect[1] + (1.0 / 6.0) * (rect[3] - rect[1]);
    app.transform_preview.as_mut().unwrap().split_tool = Some(SplitTool::Vertical);
    let mods = egui::Modifiers::NONE;
    warp_pointer(&mut app, ToolEvent::Down { x, y, pressure: 1.0 }, 2.0, mods);
    warp_pointer(&mut app, ToolEvent::Up { x, y }, 2.0, mods);
    let m = app.ui.transform.as_ref().unwrap().warp.as_ref().unwrap().mesh.as_ref().unwrap();
    assert_eq!(m.vs.len(), before.vs.len(), "horizontal sections are not rebuilt: {:?}", m.vs);
    for (a, b) in m.vs.iter().zip(&before.vs) {
        assert!((a - b).abs() < 1e-6, "{:?} vs {:?}", m.vs, before.vs);
    }
    assert_eq!(m.us.len(), before.us.len() + 1, "one cut: {:?}", m.us);
    for u in [0.0, 1.0 / 3.0, 0.5, 2.0 / 3.0, 1.0] {
        assert!(m.us.iter().any(|k| (k - u).abs() < 1e-3), "missing {u} in {:?}", m.us);
    }
    let (nx0, nx1) = (before.nx(), m.nx());
    for j in 0..before.ny() {
        for i in 0..3 {
            let a = before.points[j * nx0 + i];
            let b = m.points[j * nx1 + i];
            assert!((a[0] - b[0]).abs() < 1e-6 && (a[1] - b[1]).abs() < 1e-6, "left section moved");
        }
    }
}

#[test]
fn corner_drag_scales_proportionally_about_opposite_corner() {
    let mut s = session();
    drag(&mut s, [100.0, 50.0], [200.0, 60.0], egui::Modifiers::NONE);
    assert!(close(s.quad, corners([0.0, 0.0, 200.0, 100.0])), "{:?}", s.quad);
    let mut s = session();
    drag(&mut s, [100.0, 50.0], [200.0, 60.0], egui::Modifiers::SHIFT);
    assert!(close(s.quad, corners([0.0, 0.0, 200.0, 60.0])), "shift = free: {:?}", s.quad);
}

#[test]
fn alt_scales_about_reference_point_and_edges_scale_one_axis() {
    let mut s = session();
    drag(&mut s, [100.0, 25.0], [150.0, 25.0], egui::Modifiers::ALT);
    assert!(close(s.quad, corners([-50.0, 0.0, 150.0, 50.0])), "{:?}", s.quad);
    let mut s = session();
    drag(&mut s, [50.0, 50.0], [50.0, 80.0], egui::Modifiers::NONE);
    assert!(close(s.quad, corners([0.0, 0.0, 100.0, 80.0])), "{:?}", s.quad);
}

/// A reference point moved off the centre (⌥-click) is the centre of ⌥-scaling too, not just
/// of rotation: it stays put and the box scales away from it.
#[test]
fn alt_scales_about_a_moved_reference_point() {
    let alt = egui::Modifiers::ALT;
    // Reference point on the top-left corner: the bottom-right corner to (200, 100) doubles
    // the box, top-left fixed (not centred on the reference point).
    let mut s = session();
    s.pivot = [0.0, 0.0];
    drag(&mut s, [100.0, 50.0], [200.0, 100.0], alt);
    assert!(close(s.quad, corners([0.0, 0.0, 200.0, 100.0])), "{:?}", s.quad);
    assert_eq!(s.pivot, [0.0, 0.0]);
    // Reference point at (25, 25): the right edge to x = 175 is 2x about x = 25; an edge scales
    // its own axis only.
    let mut s = session();
    s.pivot = [25.0, 25.0];
    drag(&mut s, [100.0, 25.0], [175.0, 25.0], alt);
    assert!(close(s.quad, corners([-25.0, 0.0, 175.0, 50.0])), "{:?}", s.quad);
    // A corner scales proportionally about it.
    let mut s = session();
    s.pivot = [25.0, 25.0];
    drag(&mut s, [100.0, 50.0], [175.0, 50.0], alt);
    assert!(close(s.quad, corners([-25.0, -25.0, 175.0, 75.0])), "{:?}", s.quad);
    // Reference point in line with the dragged corner horizontally: that axis has nothing to
    // scale against and stays, the other doubles about it.
    let mut s = session();
    s.pivot = [100.0, 50.0];
    drag(&mut s, [100.0, 0.0], [150.0, -50.0], egui::Modifiers { alt: true, shift: true, ..Default::default() });
    assert!(close(s.quad, corners([0.0, -50.0, 100.0, 50.0])), "{:?}", s.quad);
}

#[test]
fn move_rotate_and_distort() {
    let mut s = session();
    drag(&mut s, [40.0, 20.0], [50.0, 30.0], egui::Modifiers::NONE);
    assert!(close(s.quad, corners([10.0, 10.0, 110.0, 60.0])));
    assert_eq!(s.pivot, [60.0, 35.0]);
    // Rotate 90° about the centre (drag from right of the box to below it).
    let mut s = session();
    drag(&mut s, [150.0, 25.0], [50.0, 125.0], egui::Modifiers::NONE);
    let (_, _, angle, _) = readout(&s);
    assert!((angle - 90.0).abs() < 1e-6, "{angle}");
    // ⇧ snaps: a 50° drag lands on 45°.
    let mut s = session();
    let a = 50f64.to_radians();
    drag(&mut s, [150.0, 25.0], [50.0 + 100.0 * a.cos(), 25.0 + 100.0 * a.sin()], egui::Modifiers::SHIFT);
    assert!((readout(&s).2 - 45.0).abs() < 1e-6);
    // ⌘ corner = distort.
    let mut s = session();
    drag(&mut s, [100.0, 0.0], [120.0, -10.0], egui::Modifiers::COMMAND);
    assert_eq!(s.quad[1], [120.0, -10.0]);
    assert_eq!(s.quad[0], [0.0, 0.0]);
}

#[test]
fn begin_and_commit_through_the_engine() {
    let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
    app.session.execute("file.new", json!({"width": 64, "height": 64})).unwrap();
    app.sync_views();
    app.session.execute("layer.new.layer", json!({})).unwrap();
    app.session
        .edit("paint", |doc, a| {
            doc.layer_mut(a.unwrap()).unwrap().surface_mut().unwrap().fill_rect(photocraft_geom::Rect::new(8, 8, 24, 24), &[1.0, 0.0, 0.0, 1.0]);
            Ok(())
        })
        .unwrap();
    let ctx = egui::Context::default();
    begin(&mut app, &ctx).unwrap();
    assert_eq!(app.ui.transform.as_ref().unwrap().rect, [8.0, 8.0, 24.0, 24.0]);
    scale_about_pivot(&mut app, 2.0, 2.0);
    commit(&mut app);
    let st = app.session.active().unwrap();
    let b = st.doc.layer(st.active_layer.unwrap()).unwrap().surface().unwrap().content_bounds();
    assert!(b.width().abs_diff(32) <= 2 && b.x0.abs_diff(0) <= 1, "{b:?}");
    assert!(app.ui.transform.is_none() && app.transform_preview.is_none());
}

/// #352: ⌥⌘T transforms a copy. OK leaves the original and a moved copy as one history step;
/// Cancel leaves no copy and nothing to redo; with a selection the copy holds the selected
/// pixels only.
#[test]
fn free_transform_a_copy() {
    let ctx = egui::Context::default();
    let bounds = |app: &PhotocraftApp, i: usize| app.session.active().unwrap().doc.layers[i].surface().unwrap().content_bounds();
    let mut app = app_with_square(64, photocraft_geom::Rect::new(8, 8, 24, 24));
    let (layers, steps) = (app.session.active().unwrap().doc.layers.len(), app.session.active().unwrap().history.past_len());
    crate::menus::invoke(&mut app, &ctx, "edit.freeTransformCopy", json!({})).unwrap();
    assert_eq!(app.ui.transform.as_ref().unwrap().made, Some(MadeLayer::Copy));
    assert!(!crate::menus::is_enabled(&app, "edit.freeTransformCopy"), "one transform at a time");
    // Esc: the copy goes too.
    cancel(&mut app);
    let st = app.session.active().unwrap();
    assert_eq!((st.doc.layers.len(), st.history.past_len()), (layers, steps));
    assert!(!st.history.can_redo(), "nothing to redo");
    // OK: original in place, a moved copy, one step.
    crate::menus::invoke(&mut app, &ctx, "edit.freeTransformCopy", json!({})).unwrap();
    if let Some(t) = app.ui.transform.as_mut() {
        t.quad = t.quad.map(|[x, y]| [x + 20.0, y]);
    }
    commit(&mut app);
    let st = app.session.active().unwrap();
    assert_eq!((st.doc.layers.len(), st.history.past_len()), (layers + 1, steps + 1));
    assert_eq!(bounds(&app, layers - 1), photocraft_geom::Rect::new(8, 8, 24, 24), "the original stays");
    assert_eq!(bounds(&app, layers), photocraft_geom::Rect::new(28, 8, 44, 24), "the copy moved");
    app.session.undo();
    assert_eq!(app.session.active().unwrap().doc.layers.len(), layers, "one undo removes copy and move");
    // With a selection: Layer via Copy, so only the selected pixels are copied.
    app.run("select.rect", json!({"x": 8, "y": 8, "width": 8, "height": 16})).unwrap();
    crate::menus::invoke(&mut app, &ctx, "edit.freeTransformCopy", json!({})).unwrap();
    assert_eq!(app.ui.transform.as_ref().unwrap().rect, [8.0, 8.0, 16.0, 24.0]);
    cancel(&mut app);
    assert_eq!(app.session.active().unwrap().doc.layers.len(), layers);
}

/// #670: picking another tool applies the open transform, as one history step.
#[test]
fn picking_another_tool_applies_the_transform() {
    let mut app = app_with_square(64, photocraft_geom::Rect::new(8, 8, 24, 24));
    app.ui.tool = Tool::Move;
    let steps = app.session.active().unwrap().history.past_len();
    let mut h = egui_kittest::Harness::builder().with_size(vec2(1200.0, 800.0)).with_max_steps(64).build_eframe(move |cc| {
        PhotocraftApp::setup_context(&cc.egui_ctx, Default::default());
        app
    });
    h.run_steps(4);
    let ctx = h.ctx.clone();
    crate::menus::invoke(h.state_mut(), &ctx, "edit.freeTransform", json!({})).unwrap();
    if let Some(t) = h.state_mut().ui.transform.as_mut() {
        t.quad = t.quad.map(|[x, y]| [x + 20.0, y]);
    }
    h.run_steps(2);
    assert!(h.state().ui.transform.is_some(), "open while the tool stays");
    h.key_press(egui::Key::B);
    h.run_steps(2);
    let app = h.state();
    assert_eq!(app.ui.tool, Tool::Brush);
    assert!(app.ui.transform.is_none() && app.transform_preview.is_none());
    let st = app.session.active().unwrap();
    assert_eq!(st.history.past_len(), steps + 1);
    assert_eq!(st.doc.layer(st.active_layer.unwrap()).unwrap().surface().unwrap().content_bounds(), photocraft_geom::Rect::new(28, 8, 44, 24));
}

/// A control-channel stroke that picks another tool applies the box first, then paints.
#[test]
fn a_pointer_request_with_another_tool_applies_the_transform_first() {
    let ctx = egui::Context::default();
    let mut app = app_with_square(64, photocraft_geom::Rect::new(8, 8, 24, 24));
    app.ui.tool = Tool::Move;
    crate::menus::invoke(&mut app, &ctx, "edit.freeTransform", json!({})).unwrap();
    if let Some(t) = app.ui.transform.as_mut() {
        t.quad = t.quad.map(|[x, y]| [x + 20.0, y]);
    }
    let steps = app.session.active().unwrap().history.past_len();
    let ev = |kind: &str, x: f64| json!({"kind": kind, "x": x, "y": 50.0});
    let events = json!([ev("down", 4.0), ev("move", 32.0), ev("move", 60.0), ev("up", 60.0)]);
    let (req, _rx) = crate::control::ControlRequest::new("ui.pointer", json!({"tool": "brush", "events": events}));
    let _ = crate::control::handle(&mut app, &ctx, &req);
    assert!(app.ui.transform.is_none());
    let st = app.session.active().unwrap();
    assert_eq!(st.history.past_len(), steps + 2, "the transform, then the stroke");
    let b = st.doc.layer(st.active_layer.unwrap()).unwrap().surface().unwrap().content_bounds();
    assert!(b.x0 < 8 && b.x1 >= 44 && b.y0 == 8 && b.y1 > 50, "moved square and stroke: {b:?}");
}

/// Drags with real pointer events (snapping off so the drops land exactly).
fn press_drag(app: &mut PhotocraftApp, from: [f64; 2], to: [f64; 2], m: egui::Modifiers) {
    crate::canvas::tool_event(app, ToolEvent::Down { x: from[0], y: from[1], pressure: 1.0 }, m);
    crate::canvas::tool_event(app, ToolEvent::Up { x: to[0], y: to[1] }, m);
}

#[test]
fn distort_mode_moves_one_corner_and_ignores_rotate_and_edges() {
    let mut app = app_with_square(64, photocraft_geom::Rect::new(8, 8, 24, 24));
    app.ui.extras.snap = false;
    let ctx = egui::Context::default();
    crate::menus::invoke(&mut app, &ctx, "edit.transform.distort", json!({})).unwrap();
    let q0 = app.ui.transform.as_ref().unwrap().quad;
    assert_eq!(app.ui.transform.as_ref().unwrap().mode, TransformMode::Distort);
    // Outside (rotate) and an edge handle do nothing in Distort.
    press_drag(&mut app, [44.0, 44.0], [54.0, 10.0], egui::Modifiers::NONE);
    press_drag(&mut app, [24.0, 16.0], [34.0, 16.0], egui::Modifiers::NONE);
    assert_eq!(app.ui.transform.as_ref().unwrap().quad, q0);
    // A corner moves alone, with no keys held.
    press_drag(&mut app, q0[1], [q0[1][0] + 7.0, q0[1][1] - 5.0], egui::Modifiers::NONE);
    let q = app.ui.transform.as_ref().unwrap().quad;
    assert_eq!(q[1], [q0[1][0] + 7.0, q0[1][1] - 5.0]);
    assert_eq!([q[0], q[2], q[3]], [q0[0], q0[2], q0[3]]);
    // Free Transform from the menu switches the live box back.
    crate::menus::invoke(&mut app, &ctx, "edit.freeTransform", json!({})).unwrap();
    assert_eq!(app.ui.transform.as_ref().unwrap().mode, TransformMode::Free);
}

/// Perspective mode's side handles skew: the edge slides along itself and the opposite edge
/// stays, as in Photoshop, instead of scaling the box.
#[test]
fn perspective_mode_side_handles_slide_their_edge() {
    let mut app = app_with_square(64, photocraft_geom::Rect::new(8, 8, 24, 24));
    app.ui.extras.snap = false;
    let ctx = egui::Context::default();
    crate::menus::invoke(&mut app, &ctx, "edit.transform.perspective", json!({})).unwrap();
    let q0 = app.ui.transform.as_ref().unwrap().quad;
    let top = [(q0[0][0] + q0[1][0]) / 2.0, q0[0][1]];
    press_drag(&mut app, top, [top[0] + 6.0, top[1] + 9.0], egui::Modifiers::NONE);
    let q = app.ui.transform.as_ref().unwrap().quad;
    assert_eq!([q[0], q[1]], [[q0[0][0] + 6.0, q0[0][1]], [q0[1][0] + 6.0, q0[1][1]]], "the top edge slides along itself");
    assert_eq!([q[2], q[3]], [q0[2], q0[3]], "the bottom edge stays");
}

/// A Perspective side handle on a box whose opposite edge isn't parallel stops before the
/// box folds over: a long slide along the top edge used to turn it concave.
#[test]
fn perspective_mode_edge_slide_stops_before_the_box_folds() {
    let mut s = session();
    s.quad = [[0.0, 0.0], [100.0, -20.0], [100.0, 70.0], [0.0, 50.0]];
    let start = turns(&s.quad);
    // Along the top edge, (5, -1), 100 steps the other way.
    let g = Gesture { hit: Hit::Edge(0), start: [50.0, -10.0], quad0: s.quad, pivot0: s.pivot };
    apply_mode_drag(&mut s, g, [-450.0, 90.0], TransformMode::Perspective, egui::Modifiers::NONE);
    let q = s.quad;
    assert!(turns(&q).iter().zip(start).all(|(t, t0)| t * t0.signum() > 0.0), "still convex: {q:?}");
    assert!(q.iter().flatten().all(|v| v.is_finite()), "{q:?}");
    assert_eq!((q[2], q[3]), (g.quad0[2], g.quad0[3]), "the other corners stay");
    assert!(((q[0][0] - g.quad0[0][0]) + (q[0][1] - g.quad0[0][1]) * 5.0).abs() < 1e-9, "slid along the edge: {q:?}");
    assert!([q[1][0] - q[0][0] - 100.0, q[1][1] - q[0][1] + 20.0].iter().all(|v| v.abs() < 1e-9), "{q:?}");
    assert!(q[0][0] < -1.0, "it still slid: {q:?}");
}

/// Type takes only affine transforms, alone or in a group: Distort and Perspective are greyed,
/// and a ⌘-drag of the box's corner scales it, so Enter commits and the type stays editable.
#[test]
fn type_and_a_group_holding_it_are_not_distorted() {
    let mut app = app_with_square(200, photocraft_geom::Rect::new(8, 8, 24, 24));
    app.ui.extras.snap = false;
    let ctx = egui::Context::default();
    let distorts = ["edit.transform.distort", "edit.transform.perspective"];
    for id in distorts {
        assert!(crate::menus::is_enabled(&app, id), "{id} is available on pixels");
    }
    let text = LayerId(app.run("type.create", json!({"x": 60, "y": 120, "text": "Type", "size": 24})).unwrap()["layer"].as_u64().unwrap());
    for id in distorts {
        assert!(!crate::menus::is_enabled(&app, id), "{id} is greyed on type");
    }
    let group = app.run("layer.groupLayers", json!({})).unwrap()["layer"].as_u64().map(LayerId);
    assert_eq!(app.session.active().unwrap().active_layer, group);
    assert!(crate::menus::is_enabled(&app, "edit.freeTransform"));
    for id in distorts {
        assert!(!crate::menus::is_enabled(&app, id), "{id} is greyed on a group holding type");
    }
    let bounds = |app: &PhotocraftApp| {
        let layer = app.session.active().unwrap().doc.layer(text).unwrap();
        assert!(matches!(layer.content, LayerContent::Text(_)), "still editable type");
        layer.surface().unwrap().content_bounds()
    };
    let before = bounds(&app);
    crate::menus::invoke(&mut app, &ctx, "edit.freeTransform", json!({})).unwrap();
    assert!(!crate::menus::is_enabled(&app, "edit.transform.distort"), "greyed in the open box too");
    let q0 = app.ui.transform.as_ref().unwrap().quad;
    press_drag(&mut app, q0[1], [q0[1][0] + 15.0, q0[1][1] - 10.0], egui::Modifiers::COMMAND);
    let q = app.ui.transform.as_ref().unwrap().quad;
    assert_ne!(q, q0, "the drag scaled the box");
    let skew = (0..2).map(|k| (q[0][k] + q[2][k] - q[1][k] - q[3][k]).abs()).fold(0.0, f64::max);
    assert!(skew < 1e-6, "the box stays a parallelogram: {q:?}");
    commit(&mut app);
    assert!(!app.ui.status_error, "the commit goes through: {}", app.ui.status);
    assert_ne!(bounds(&app), before, "the type scaled with the group");
}

#[test]
fn distort_past_a_neighbour_previews_and_commits_two_triangles() {
    let mut app = app_with_square(64, photocraft_geom::Rect::new(8, 8, 24, 24));
    app.ui.extras.snap = false;
    let ctx = egui::Context::default();
    crate::menus::invoke(&mut app, &ctx, "edit.transform.distort", json!({})).unwrap();
    let q0 = app.ui.transform.as_ref().unwrap().quad;
    // Drag the bottom-right corner inside the box: a concave quad.
    press_drag(&mut app, q0[2], [14.0, 14.0], egui::Modifiers::NONE);
    let q = app.ui.transform.as_ref().unwrap().quad;
    assert!(!photocraft_algo::transform::quad_is_convex(&q));
    commit(&mut app);
    let st = app.session.active().unwrap();
    let surf = st.doc.layer(st.active_layer.unwrap()).unwrap().surface().unwrap();
    assert!(surf.pixel(10, 10)[3] > 0.9, "the top-left keeps its pixels");
    assert!(surf.pixel(21, 21)[3] < 0.1, "the dent is empty");
    let b = surf.content_bounds();
    assert!(b.x1 <= 27 && b.y1 <= 27, "no ghost outside the quad: {b:?}");
}

#[test]
fn the_legacy_preference_swaps_corner_proportions() {
    let none = egui::Modifiers::NONE;
    let corner = Hit::Corner(1);
    // Default: proportional (⇧ frees), so the drag keeps its keys.
    assert!(!corner_mods(false, corner, none).shift);
    // Legacy: free by default, ⇧ keeps proportions; edges and ⌘ gestures are left alone.
    assert!(corner_mods(true, corner, none).shift);
    assert!(!corner_mods(true, corner, egui::Modifiers::SHIFT).shift);
    assert!(!corner_mods(true, Hit::Edge(1), none).shift);
    assert!(!corner_mods(true, corner, egui::Modifiers::COMMAND).shift);
    // Through the box: a plain corner drag on a 16×16 square.
    for (legacy, proportional) in [(false, true), (true, false)] {
        let mut app = app_with_square(64, photocraft_geom::Rect::new(8, 8, 24, 24));
        app.ui.extras.snap = false;
        app.session.prefs.edit(|p| p.general.use_legacy_free_transform = legacy);
        begin(&mut app, &egui::Context::default()).unwrap();
        let q0 = app.ui.transform.as_ref().unwrap().quad;
        press_drag(&mut app, q0[2], [q0[2][0] + 16.0, q0[2][1]], none);
        let q = app.ui.transform.as_ref().unwrap().quad;
        let (w, h) = (q[2][0] - q[0][0], q[2][1] - q[0][1]);
        assert_eq!((w - h).abs() < 1e-6, proportional, "legacy {legacy}: {w} × {h}");
    }
}

#[test]
fn right_click_while_transforming_switches_the_mode() {
    let mut app = app_with_square(64, photocraft_geom::Rect::new(8, 8, 24, 24));
    let ctx = egui::Context::default();
    begin(&mut app, &ctx).unwrap();
    assert!(crate::canvas_tool_menu::open_transform(&mut app, [10.0, 10.0]));
    let menu = app.ui.canvas_tool_menu.clone().unwrap();
    let ids: Vec<&str> = crate::canvas_tool_menu::rows(&menu).iter().flatten().map(|e| e.1).collect();
    assert!(ids.contains(&"edit.transform.distort") && ids.contains(&"edit.freeTransform"));
    crate::canvas_tool_menu::choose(&mut app, &ctx, "edit.transform.distort");
    assert_eq!(app.ui.transform.as_ref().unwrap().mode, TransformMode::Distort);
}

fn app_with_square(size: u32, fill: photocraft_geom::Rect) -> PhotocraftApp {
    let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
    app.session.execute("file.new", json!({"width": size, "height": size})).unwrap();
    app.sync_views();
    app.session.execute("layer.new.layer", json!({})).unwrap();
    app.session
        .edit("paint", |doc, a| {
            doc.layer_mut(a.unwrap()).unwrap().surface_mut().unwrap().fill_rect(fill, &[1.0, 0.0, 0.0, 1.0]);
            Ok(())
        })
        .unwrap();
    app
}

/// A context that reports a real GPU's texture limit (the default reports 2048).
fn gpu_ctx() -> egui::Context {
    let ctx = egui::Context::default();
    // Clear the font atlas delta: epaint panics on dropping unapplied deltas in debug builds.
    let mut out = ctx.run_ui(egui::RawInput { max_texture_side: Some(16384), ..Default::default() }, |_| {});
    out.textures_delta.clear();
    ctx
}

#[test]
fn preview_texture_is_full_resolution() {
    // #91: the preview used to be sampled down to 2048 px, so big layers looked blurry at 100%.
    let mut app = app_with_square(3000, photocraft_geom::Rect::new(10, 20, 2810, 2420));
    let ctx = gpu_ctx();
    begin(&mut app, &ctx).unwrap();
    let pv = app.transform_preview.as_ref().unwrap();
    assert_eq!(pv.texture.size(), [2800, 2400], "one texel per layer pixel");
    // At 100% the texture has at least as many texels as the box covers screen pixels.
    let t = app.ui.transform.as_ref().unwrap();
    assert!(pv.texture.size()[0] as f64 >= t.rect[2] - t.rect[0]);
}

#[test]
fn shift_body_drag_locks_to_eight_directions_and_switches() {
    let mut s = session();
    let g = Gesture { hit: Hit::Inside, start: [40.0, 20.0], quad0: s.quad, pivot0: s.pivot };
    apply_drag(&mut s, g, [60.0, 23.0], egui::Modifiers::SHIFT);
    assert!(close(s.quad, corners([20.0, 0.0, 120.0, 50.0])), "horizontal: {:?}", s.quad);
    apply_drag(&mut s, g, [60.0, 39.0], egui::Modifiers::SHIFT);
    assert!((s.quad[0][0] - s.quad[0][1]).abs() < 1e-9 && s.quad[0][0] > 15.0, "diagonal: {:?}", s.quad[0]);
    apply_drag(&mut s, g, [41.0, 60.0], egui::Modifiers::SHIFT);
    assert!(close(s.quad, corners([0.0, 40.0, 100.0, 90.0])), "vertical: {:?}", s.quad);
}

#[test]
fn alt_click_moves_the_reference_point_and_edges_skew() {
    let mut app = app_with_square(64, photocraft_geom::Rect::new(8, 8, 24, 24));
    let ctx = egui::Context::default();
    begin(&mut app, &ctx).unwrap();
    assert!(pointer(&mut app, ToolEvent::Down { x: 40.0, y: 40.0, pressure: 1.0 }, egui::Modifiers::ALT));
    pointer(&mut app, ToolEvent::Up { x: 40.0, y: 40.0 }, egui::Modifiers::ALT);
    let t = app.ui.transform.as_ref().unwrap();
    assert_eq!(t.pivot, [40.0, 40.0]);
    assert_eq!(t.quad, corners(t.rect), "the box didn't move");
    // ⌘ on an edge skews: both corners of the top edge move.
    let mut s = session();
    drag(&mut s, [50.0, 0.0], [70.0, 5.0], egui::Modifiers::COMMAND);
    assert_eq!((s.quad[0], s.quad[1], s.quad[2]), ([20.0, 5.0], [120.0, 5.0], [100.0, 50.0]));
    // ⌘⇧: only along the edge.
    let mut s = session();
    drag(&mut s, [50.0, 0.0], [70.0, 5.0], egui::Modifiers::COMMAND | egui::Modifiers::SHIFT);
    assert_eq!((s.quad[0], s.quad[1]), ([20.0, 0.0], [120.0, 0.0]));
    // ⌘⌥⇧ on a corner: perspective (the paired corner mirrors).
    let mut s = session();
    drag(&mut s, [100.0, 0.0], [101.0, -10.0], egui::Modifiers::COMMAND | egui::Modifiers::ALT | egui::Modifiers::SHIFT);
    assert_eq!((s.quad[1], s.quad[2]), ([100.0, -10.0], [100.0, 60.0]));
}

#[test]
fn transform_selection_moves_only_the_outline() {
    let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
    app.session.execute("file.new", json!({"width": 64, "height": 64})).unwrap();
    app.sync_views();
    app.session.execute("select.rect", json!({"x": 8, "y": 8, "width": 16, "height": 16})).unwrap();
    let px0 = app.session.active().unwrap().doc.layers[0].surface().unwrap().read_region(photocraft_geom::Rect::new(0, 0, 64, 64));
    let ctx = egui::Context::default();
    crate::menus::invoke(&mut app, &ctx, "select.transformSelection", json!({})).unwrap();
    let t = app.ui.transform.as_ref().unwrap();
    assert!(t.selection && t.rect == [8.0, 8.0, 24.0, 24.0]);
    assert!(app.transform_preview.as_ref().unwrap().doc.selection.is_none(), "ants hidden while transforming");
    scale_about_pivot(&mut app, 2.0, 2.0);
    commit(&mut app);
    let st = app.session.active().unwrap();
    let b = st.doc.selection.as_ref().unwrap().content_bounds();
    assert!(b.width().abs_diff(32) <= 2 && b.x0.abs_diff(0) <= 1, "{b:?}");
    assert_eq!(st.doc.layers[0].surface().unwrap().read_region(photocraft_geom::Rect::new(0, 0, 64, 64)), px0);
}

#[test]
fn warp_mode_drags_anchor_with_handles_splits_and_commits() {
    let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
    app.session.execute("file.new", json!({"width": 64, "height": 64})).unwrap();
    app.sync_views();
    app.session.execute("layer.new.layer", json!({})).unwrap();
    app.session
        .edit("paint", |doc, a| {
            doc.layer_mut(a.unwrap()).unwrap().surface_mut().unwrap().fill_rect(photocraft_geom::Rect::new(8, 8, 32, 32), &[1.0, 0.0, 0.0, 1.0]);
            Ok(())
        })
        .unwrap();
    let ctx = egui::Context::default();
    begin_warp(&mut app, &ctx).unwrap();
    let w = app.ui.transform.as_ref().unwrap().warp.clone().unwrap();
    assert!(w.is_identity());
    // Drag the bottom-right anchor (point 15) by (+10, +6): its two handles follow.
    warp_pointer(&mut app, ToolEvent::Down { x: 32.0, y: 32.0, pressure: 1.0 }, 2.0, egui::Modifiers::NONE);
    warp_pointer(&mut app, ToolEvent::Up { x: 42.0, y: 38.0 }, 2.0, egui::Modifiers::NONE);
    let m = app.ui.transform.as_ref().unwrap().warp.as_ref().unwrap().mesh.clone().unwrap();
    assert_eq!(m.points[15], [42.0, 38.0]);
    let near = |a: [f64; 2], b: [f64; 2]| (a[0] - b[0]).abs() < 1e-9 && (a[1] - b[1]).abs() < 1e-9;
    assert!(near(m.points[14], [24.0 + 10.0, 38.0]), "{:?}", m.points[14]);
    assert!(near(m.points[11], [42.0, 24.0 + 6.0]), "{:?}", m.points[11]);
    split(&mut app, "edit.transform.splitWarpCrosswise", None).unwrap();
    let split_m = app.ui.transform.as_ref().unwrap().warp.as_ref().unwrap().mesh.as_ref().unwrap();
    assert_eq!(split_m.points.last().copied(), Some([42.0, 38.0]), "the corner survives the cut");
    assert!(split_m.us.iter().any(|u| (u - 1.0 / 3.0).abs() < 1e-6) && split_m.us.iter().any(|u| (u - 0.5).abs() < 1e-6));
    commit(&mut app);
    let st = app.session.active().unwrap();
    let b = st.doc.layer(st.active_layer.unwrap()).unwrap().surface().unwrap().content_bounds();
    assert!(b.x1 >= 41 && b.y1 >= 37, "{b:?}");
    assert!(app.ui.transform.is_none());
    // Toggling back to the box drops the warp.
    begin_warp(&mut app, &ctx).unwrap();
    leave_warp(&mut app);
    assert!(app.ui.transform.as_ref().unwrap().warp.is_none());
}

#[test]
fn replacing_the_warp_mesh_cancels_a_pending_point_drag() {
    let mut app = app_with_square(64, photocraft_geom::Rect::new(8, 8, 32, 32));
    let ctx = egui::Context::default();
    begin_warp(&mut app, &ctx).unwrap();
    for _ in 0..3 {
        split(&mut app, "edit.transform.splitWarpCrosswise", None).unwrap();
    }

    pointer(&mut app, ToolEvent::Down { x: 32.0, y: 32.0, pressure: 1.0 }, egui::Modifiers::NONE);
    assert!(app.transform_preview.as_ref().unwrap().warp_drag.is_some(), "the anchor drag is armed");

    split(&mut app, "edit.transform.removeWarpSplit", None).unwrap();
    assert!(app.transform_preview.as_ref().unwrap().warp_drag.is_none(), "the old mesh index is discarded");

    // A later control-channel move belongs to the old gesture and must be harmless.
    pointer(&mut app, ToolEvent::Move { x: 40.0, y: 40.0, pressure: 1.0 }, egui::Modifiers::NONE);
}

/// A press on a preset warp that misses its points leaves the preset alone (no invisible undo
/// step); grabbing a point turns it into a custom mesh.
#[test]
fn a_press_on_a_preset_warp_converts_it_only_when_it_grabs_a_point() {
    let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), crate::Services::default());
    app.session.execute("file.new", json!({"width": 64, "height": 64})).unwrap();
    app.sync_views();
    app.session.execute("layer.new.layer", json!({})).unwrap();
    app.session
        .edit("paint", |doc, a| {
            doc.layer_mut(a.unwrap()).unwrap().surface_mut().unwrap().fill_rect(photocraft_geom::Rect::new(8, 8, 32, 32), &[1.0, 0.0, 0.0, 1.0]);
            Ok(())
        })
        .unwrap();
    begin_warp(&mut app, &egui::Context::default()).unwrap();
    let t = app.ui.transform.as_mut().unwrap();
    let preset = Warp::preset(WarpStyle::Arc, 50.0, t.rect);
    t.warp = Some(preset.clone());
    warp_pointer(&mut app, ToolEvent::Down { x: 20.0, y: 20.0, pressure: 1.0 }, 2.0, egui::Modifiers::NONE);
    warp_pointer(&mut app, ToolEvent::Up { x: 20.0, y: 20.0 }, 2.0, egui::Modifiers::NONE);
    assert_eq!(app.ui.transform.as_ref().unwrap().warp.as_ref(), Some(&preset), "a miss changes nothing");
    let corner = preset.to_mesh(1, 1).points[15];
    warp_pointer(&mut app, ToolEvent::Down { x: corner[0], y: corner[1], pressure: 1.0 }, 2.0, egui::Modifiers::NONE);
    assert_eq!(app.ui.transform.as_ref().unwrap().warp.as_ref().unwrap().style, WarpStyle::Custom);
}

// Layer masks (#205)

/// `app_with_square` (red over 8..24) plus a reveal-all mask hiding x < 16.
fn masked_app(linked: bool) -> PhotocraftApp {
    let mut app = app_with_square(64, photocraft_geom::Rect::new(8, 8, 24, 24));
    app.session.execute("layer.layerMask.revealAll", json!({})).unwrap();
    app.session
        .edit("mask", |doc, a| {
            let m = doc.layer_mut(a.unwrap()).unwrap().mask.as_mut().unwrap();
            m.surface.fill_rect(photocraft_geom::Rect::new(0, 0, 16, 64), &[0.0]);
            m.linked = linked;
            Ok(())
        })
        .unwrap();
    app
}

fn texel_alpha(img: &egui::ColorImage, x: usize, y: usize) -> u8 {
    img.pixels[y * img.size[0] + x].a()
}

#[test]
fn ds2_multilayer_warp_keeps_pending_box_and_preview() {
    use egui_kittest::kittest::Queryable;
    let mut app = app_with_square(64, photocraft_geom::Rect::new(8, 8, 24, 24));
    let a = app.session.active().unwrap().active_layer.unwrap();
    app.run("layer.new.layer", json!({})).unwrap();
    app.session
        .edit("paint second", |doc, id| {
            doc.layer_mut(id.unwrap()).unwrap().surface_mut().unwrap().fill_rect(photocraft_geom::Rect::new(32, 8, 40, 16), &[0., 1., 0., 1.]);
            Ok(())
        })
        .unwrap();
    app.run("layer.select", json!({"layer":a.0,"mode":"add"})).unwrap();
    let ctx = egui::Context::default();
    begin(&mut app, &ctx).unwrap();
    app.ui.transform.as_mut().unwrap().quad[1][0] += 3.;
    let before = app.ui.transform.as_ref().unwrap().quad;
    let mut initialized = false;
    let mut h = egui_kittest::Harness::builder().with_size(egui::vec2(1400., 160.)).build_ui_state(
        move |ui, app: &mut PhotocraftApp| {
            if !initialized {
                PhotocraftApp::setup_context(ui.ctx(), Default::default());
                initialized = true;
                return;
            }
            options_bar(app, ui);
        },
        app,
    );
    h.run_steps(4);
    h.get_by_label("Switch between free transform and warp modes").click();
    h.run_steps(3);
    assert!(h.state().ui.transform.as_ref().unwrap().warp.is_none());
    assert_eq!(h.state().ui.transform.as_ref().unwrap().quad, before);
    assert!(h.state().transform_preview.is_some());
    let rect = h.state().ui.transform.as_ref().unwrap().rect;
    h.state_mut().ui.transform.as_mut().unwrap().warp = Some(Warp::preset(WarpStyle::Arc, 30., rect));
    commit(h.state_mut());
    assert!(h.state().ui.transform.is_some());
    assert!(h.state().transform_preview.is_some());
}
#[test]
fn ds2_multilayer_preview_carries_only_linked_masks() {
    for linked in [false, true] {
        let mut app = masked_app(linked);
        let a = app.session.active().unwrap().active_layer.unwrap();
        app.run("layer.new.layer", json!({})).unwrap();
        app.session
            .edit("second", |d, id| {
                d.layer_mut(id.unwrap()).unwrap().surface_mut().unwrap().fill_rect(photocraft_geom::Rect::new(30, 8, 34, 12), &[0., 1., 0., 1.]);
                Ok(())
            })
            .unwrap();
        app.run("layer.select", json!({"layer":a.0,"mode":"add"})).unwrap();
        begin(&mut app, &egui::Context::default()).unwrap();
        let image = app.transform_preview.as_ref().unwrap().texture.test_image();
        assert_eq!(texel_alpha(&image, 2, 4), if linked { 0 } else { 255 });
        assert_eq!(texel_alpha(&image, 12, 4), 255);
    }
}

/// Upstream #6501: with a selection, the box over several layers lifts the selected pixels of
/// each pixel layer, not only the active one's.
#[test]
fn a_selection_lifts_pixels_from_every_selected_layer() {
    let mut app = app_with_square(64, photocraft_geom::Rect::new(8, 8, 24, 24));
    let a = app.session.active().unwrap().active_layer.unwrap();
    app.run("layer.new.layer", json!({})).unwrap();
    let b = app.session.active().unwrap().active_layer.unwrap();
    app.session
        .edit("paint second", |doc, _| {
            doc.layer_mut(b).unwrap().surface_mut().unwrap().fill_rect(photocraft_geom::Rect::new(32, 8, 40, 16), &[0., 1., 0., 1.]);
            Ok(())
        })
        .unwrap();
    app.run("layer.select", json!({"layer":a.0,"mode":"add"})).unwrap();
    app.run("select.rect", json!({"x": 0, "y": 0, "width": 36, "height": 64})).unwrap();
    begin(&mut app, &egui::Context::default()).unwrap();
    let pv = app.transform_preview.as_ref().unwrap();
    assert_eq!(pv.layers, vec![a.0, b.0]);
    let under = |id: LayerId, x: i32| pv.doc.layer(id).unwrap().surface().unwrap().pixel(x, 10)[3];
    assert_eq!((under(a, 10), under(b, 33)), (0.0, 0.0), "the selected pixels of both layers are lifted");
    assert_eq!(under(b, 38), 1.0, "the unselected part stays");
}

/// A smart object clipped to the layer under it previewed as nothing while the box was open
/// (its flattened render hid the clipping base too).
#[test]
fn preview_of_a_clipped_smart_object_is_not_empty() {
    let mut app = app_with_square(64, photocraft_geom::Rect::new(8, 8, 24, 24));
    app.session.execute("layer.new.layer", json!({})).unwrap();
    app.session
        .edit("paint", |doc, a| {
            doc.layer_mut(a.unwrap()).unwrap().surface_mut().unwrap().fill_rect(photocraft_geom::Rect::new(0, 0, 64, 64), &[0.0, 0.0, 1.0, 1.0]);
            Ok(())
        })
        .unwrap();
    app.session.execute("layer.smartObjects.convertToSmartObject", json!({})).unwrap();
    app.session.execute("layer.createClippingMask", json!({})).unwrap();
    let st = app.session.active().unwrap();
    let id = st.active_layer.unwrap();
    assert!(st.doc.layer(id).unwrap().clipped);
    let (img, _) = preview_image(&st.doc, id, None, photocraft_geom::Rect::new(0, 0, 64, 64), 4096);
    assert_eq!(texel_alpha(&img, 32, 32), 255, "the moving object shows");
}

#[test]
fn preview_applies_the_linked_mask() {
    for linked in [true, false] {
        let app = masked_app(linked);
        let st = app.session.active().unwrap();
        let id = st.active_layer.unwrap();
        let b = photocraft_geom::Rect::new(8, 8, 24, 24);
        let (img, _) = preview_image(&st.doc, id, None, b, 4096);
        // Texel x = doc x − 8: x 10 is hidden by the mask, x 20 shows.
        assert_eq!(texel_alpha(&img, 12, 4), 255);
        assert_eq!(texel_alpha(&img, 2, 4), if linked { 0 } else { 255 }, "linked={linked}");
    }
    // With a selection the lifted pixels carry the mask too.
    let mut app = masked_app(true);
    app.session.execute("select.rect", json!({"x": 8, "y": 8, "width": 12, "height": 16})).unwrap();
    let ctx = egui::Context::default();
    begin(&mut app, &ctx).unwrap();
    let st = app.session.active().unwrap();
    let sel = st.doc.selection.clone().unwrap();
    let id = st.active_layer.unwrap();
    let (lifted, _) = photocraft_engine::transform_cmds::split_selected(st.doc.layer(id).unwrap().surface().unwrap(), &sel);
    let b = photocraft_geom::Rect::new(8, 8, 20, 24);
    let (img, _) = preview_image(&st.doc, id, Some(&lifted), b, 4096);
    assert_eq!(texel_alpha(&img, 2, 4), 0, "masked");
    assert_eq!(texel_alpha(&img, 10, 4), 255, "revealed");
}

#[test]
fn targeted_unlinked_mask_transforms_alone_through_the_box() {
    let mut app = masked_app(false);
    app.ui.mask_target = true;
    let ctx = egui::Context::default();
    begin(&mut app, &ctx).unwrap();
    let t = app.ui.transform.as_ref().unwrap();
    assert_eq!(t.target, Some(json!("mask")));
    assert_eq!(t.rect, [0.0, 0.0, 16.0, 64.0], "the box frames the mask's content");
    // The preview document shows the mask vacated (revealed).
    let pd = &app.transform_preview.as_ref().unwrap().doc;
    assert!(pd.layer(app.session.active().unwrap().active_layer.unwrap()).unwrap().mask.as_ref().unwrap().surface.sample_channel(4, 4, 0) > 0.99);
    // Move the box 20 px right and commit.
    let t = app.ui.transform.as_mut().unwrap();
    t.quad = t.quad.map(|[x, y]| [x + 20.0, y]);
    commit(&mut app);
    assert!(!app.ui.status_error, "{}", app.ui.status);
    let st = app.session.active().unwrap();
    let l = st.doc.layer(st.active_layer.unwrap()).unwrap();
    let m = &l.mask.as_ref().unwrap().surface;
    assert!(m.sample_channel(4, 30, 0) > 0.99 && m.sample_channel(30, 30, 0) < 0.01, "mask moved 20 px right");
    assert_eq!(l.surface().unwrap().content_bounds(), photocraft_geom::Rect::new(8, 8, 24, 24), "pixels untouched");
    // Warp mode doesn't apply to a lone mask.
    app.ui.mask_target = true;
    begin(&mut app, &ctx).unwrap();
    enter_warp(&mut app);
    assert!(app.ui.transform.as_ref().unwrap().warp.is_none());
}

#[test]
fn linked_mask_target_transforms_the_layer() {
    let mut app = masked_app(true);
    app.ui.mask_target = true;
    let ctx = egui::Context::default();
    begin(&mut app, &ctx).unwrap();
    assert_eq!(app.ui.transform.as_ref().unwrap().target, None);
    assert_eq!(app.ui.transform.as_ref().unwrap().rect, [8.0, 8.0, 24.0, 24.0]);
}
