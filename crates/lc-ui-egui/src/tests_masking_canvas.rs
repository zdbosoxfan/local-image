//! Headless tests of the mask tools on the photo: Object and Pick Sky picks and boxes, the
//! brush's modes and wheel, putting a tool down, and the overlays.

use lightcraft_develop::{MaskOp, MaskShape};
use lightcraft_geom::Point;
use serde_json::{Value, json};

use crate::headless::Headless;
use crate::mask_ui::{self, BrushMode, Tool};
use crate::state::{BeforeAfter, RightPanel, ViewMode};
use crate::tests_masking::{T, click_new_mask, develop, exec, pick_shape};
use crate::theme::Tokens;
use crate::{LightcraftApp, Services};

/// The loupe with `panel` open on the demo photo, the test masker answering every model.
fn canvas(panel: RightPanel) -> Headless {
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_test_masker(), Services { png: None, ..Default::default() });
    app.ui.settings.gpu = false;
    app.ui.view = ViewMode::Detail;
    app.ui.right = panel;
    app.ui.filmstrip = false;
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    assert!(h.settle(T));
    h
}

/// `ui.pointer` with `events` and the other parameters in `with` (button, modifiers).
fn pointer(h: &mut Headless, events: Value, with: Value) {
    let mut p = with;
    p["events"] = events;
    let r = h.request("ui.pointer", p, T);
    assert_eq!(r["ok"], true, "{r}");
}

fn click(h: &mut Headless, x: f64, y: f64, with: Value) {
    pointer(h, json!([{"kind": "down", "x": x, "y": y}, {"kind": "up", "x": x, "y": y}]), with);
}

fn key(h: &mut Headless, key: &str, shift: bool) {
    let r = h.request("ui.key", json!({"key": key, "shift": shift}), T);
    assert_eq!(r["ok"], true, "{r}");
}

/// Run frames until the Object picks on their way to the model have landed.
fn landed(h: &mut Headless) {
    assert!(h.step_until(T, |h| h.app.session.segmenter.pending_clicks().is_none() && !h.app.session.segmenter.busy()));
}

/// The chosen mask's last component.
fn last_shape(h: &Headless) -> MaskShape {
    let d = develop(h);
    let m = d.masks.iter().find(|m| Some(m.id) == h.app.session.active_mask).expect("a chosen mask");
    m.components.last().expect("a component").shape.clone()
}

/// A new Object shape on a new mask, with Object in hand on it and the overlay off before.
fn object_in_hand(h: &mut Headless) -> u32 {
    exec(h, "mask.add", json!({"kind": "object"}));
    let id = h.app.session.active_mask.expect("the new mask");
    h.app.ui.mask_overlay = false;
    mask_ui::take_tool(&mut h.app, Tool::Object, id, Some(0));
    id
}

#[test]
fn object_clicks_include_and_right_or_option_clicks_leave_out() {
    let mut h = canvas(RightPanel::Masking);
    object_in_hand(&mut h);
    click(&mut h, 0.3, 0.4, json!({}));
    landed(&mut h);
    click(&mut h, 0.7, 0.6, json!({"button": "right"}));
    landed(&mut h);
    h.step();
    assert!(!egui::Popup::is_any_open(&h.view.ctx), "a right-click picks: the photo's menu stays shut");
    click(&mut h, 0.7, 0.3, json!({"alt": true}));
    landed(&mut h);
    let MaskShape::Object { hint, exclude, seg, .. } = last_shape(&h) else { panic!("an Object") };
    assert_eq!((hint.len(), exclude.len(), seg.is_some()), (1, 2, true), "{hint:?} {exclude:?}");
    assert!(h.app.ui.mask_overlay, "the overlay shows while the tool is in hand");
    // Esc puts the tool down and the overlay goes back to how it was
    key(&mut h, "Escape", false);
    assert_eq!((h.app.ui.mask.placing.clone(), h.app.ui.tool.as_str(), h.app.ui.mask_overlay), (None, "", false));
    assert_eq!(h.app.ui.view, ViewMode::Detail, "the first Esc only puts the tool down");
}

#[test]
fn the_photo_menu_opens_on_a_right_click_with_no_tool_in_hand() {
    let mut h = canvas(RightPanel::Masking);
    click(&mut h, 0.5, 0.5, json!({"button": "right"}));
    h.step();
    assert!(egui::Popup::is_any_open(&h.view.ctx));
}

#[test]
fn a_dragged_object_box_is_asked_for_live_and_is_one_undo_step() {
    let mut h = canvas(RightPanel::Masking);
    object_in_hand(&mut h);
    let undo = h.app.session.undo.len();
    pointer(
        &mut h,
        json!([{"kind": "down", "x": 0.2, "y": 0.2}, {"kind": "move", "x": 0.3, "y": 0.35}, {"kind": "move", "x": 0.35, "y": 0.45},
               {"kind": "move", "x": 0.4, "y": 0.5}, {"kind": "up", "x": 0.4, "y": 0.5}]),
        json!({}),
    );
    landed(&mut h);
    let MaskShape::Object { hint, boxes, seg, .. } = last_shape(&h) else { panic!("an Object") };
    assert!(hint.is_empty() && seg.is_some(), "a box, not a click: {hint:?}");
    assert_eq!(boxes.len(), 1, "live boxes replace each other: {boxes:?}");
    let near = |p: Point, x: f64, y: f64| (p.x - x).abs() < 0.01 && (p.y - y).abs() < 0.01;
    assert!(near(boxes[0][0], 0.2, 0.2) && near(boxes[0][1], 0.4, 0.5), "{boxes:?}");
    assert_eq!(h.app.session.undo.len(), undo + 1, "the whole drag is one undo step");
    assert_eq!(h.app.ui.tool, "object", "the tool stays in hand for more picks");
}

#[test]
fn pick_sky_clicks_add_sky_and_right_clicks_remove_it() {
    let mut h = canvas(RightPanel::Masking);
    exec(&mut h, "mask.add", json!({"kind": "sky"}));
    assert!(h.step_until(T, |h| matches!(last_shape(h), MaskShape::Sky { seg: Some(_), .. })), "the sky is found");
    let id = h.app.session.active_mask.expect("the sky mask");
    mask_ui::take_tool(&mut h.app, Tool::SkyPick, id, Some(0));
    click(&mut h, 0.5, 0.5, json!({}));
    click(&mut h, 0.5, 0.1, json!({"button": "right"}));
    assert!(
        h.step_until(T, |h| matches!(last_shape(h), MaskShape::Sky { seg: Some(_), ref hint, ref exclude } if hint.len() == 1 && exclude.len() == 1))
    );
    h.step();
    assert!(!egui::Popup::is_any_open(&h.view.ctx));
}

#[test]
fn picks_are_painted_in_token_colours() {
    let mut h = canvas(RightPanel::Masking);
    let object = MaskShape::Object {
        hint: vec![Point::new(0.3, 0.4)],
        exclude: vec![Point::new(0.7, 0.6)],
        boxes: vec![],
        seg: None,
        detail: vec![],
        edge: 0.0,
    };
    exec(&mut h, "mask.add", json!({"kind": "radial"}));
    exec(&mut h, "mask.update", json!({"shape": object}));
    assert!(h.settle(T));
    let t = Tokens::get(&h.view.ctx);
    let img = h.app.image_rect.expect("the photo on screen");
    let pixels = h.paint();
    // inside the dot, off its glyph
    let at = |x: f32, y: f32| pixels[((img.left() + x * img.width() + 2.5) as usize, (img.top() + y * img.height() - 2.5) as usize)];
    let close = |a: egui::Color32, b: egui::Color32| a.to_array().iter().zip(b.to_array()).all(|(a, b)| a.abs_diff(b) <= 10);
    assert!(close(at(0.3, 0.4), t.accent), "include {:?} vs {:?}", at(0.3, 0.4), t.accent);
    assert!(close(at(0.7, 0.6), t.overlay_reject), "leave out {:?} vs {:?}", at(0.7, 0.6), t.overlay_reject);
}

#[test]
fn the_wheel_sizes_the_brush_in_hand_and_nothing_else() {
    let mut h = canvas(RightPanel::Masking);
    key(&mut h, "k", false);
    assert_eq!(h.app.ui.tool, "brush");
    let c = h.app.canvas_rect.expect("the loupe").center();
    h.request("ui.move", json!({"x": c.x, "y": c.y}), T);
    let line = h.view.ctx.options(|o| o.input_options.line_scroll_speed) as f64;
    let size = h.app.ui.brush_size;
    h.request("ui.scroll", json!({"dy": line}), T);
    assert!((h.app.ui.brush_size / size - 1.1).abs() < 1e-4, "{} → {}", size, h.app.ui.brush_size);
    // a touchpad's small deltas add up to a step
    h.request("ui.scroll", json!({"dy": -line / 2.0}), T);
    h.request("ui.scroll", json!({"dy": -line / 2.0}), T);
    assert!((h.app.ui.brush_size / size - 1.0).abs() < 1e-4);
    key(&mut h, "Escape", false);
    let before = (h.app.ui.brush_size, h.app.ui.zoom, h.app.ui.pan);
    h.request("ui.scroll", json!({"dy": line}), T);
    assert_eq!((h.app.ui.brush_size, h.app.ui.zoom, h.app.ui.pan), before);
}

/// Brush and spot sizes are in units of the uncropped photo's long edge, so on a cropped photo the
/// rings are as large as what the render paints, not sized from the crop on screen.
#[test]
fn brush_rings_on_a_cropped_photo_are_the_size_the_render_paints() {
    for panel in [RightPanel::Masking, RightPanel::Remove] {
        let mut h = canvas(panel);
        if panel == RightPanel::Masking {
            key(&mut h, "k", false);
        }
        exec(&mut h, "crop.set", json!({"rect": [0.25, 0.25, 0.75, 0.75]}));
        assert!(h.settle(T));
        let photo = h.app.image_rect.expect("the photo on screen");
        h.request("ui.move", json!({"x": photo.center().x, "y": photo.center().y}), T);
        let size = if panel == RightPanel::Masking { h.app.ui.brush_size } else { h.app.ui.remove_size };
        // the crop shows half of each edge
        let want = size * 2.0 * photo.width().max(photo.height());
        let radii: Vec<f32> =
            h.view.shapes().iter().filter_map(|s| if let egui::Shape::Circle(c) = &s.shape { Some(c.radius) } else { None }).collect();
        assert!(radii.iter().any(|r| (r - want).abs() < 0.5), "{panel:?}: no ring of radius {want} in {radii:?}");
    }
}

#[test]
fn brush_modes_paint_add_subtract_and_erase() {
    let mut h = canvas(RightPanel::Masking);
    key(&mut h, "k", false);
    let stroke = |h: &mut Headless, y: f64, with: Value| {
        pointer(h, json!([{"kind": "down", "x": 0.3, "y": y}, {"kind": "move", "x": 0.4, "y": y}, {"kind": "up", "x": 0.5, "y": y}]), with)
    };
    stroke(&mut h, 0.3, json!({}));
    // Subtract starts a brush shape of its own: the stroke and the new shape are one undo step
    h.app.ui.mask.brush_mode = BrushMode::Subtract;
    let undo = h.app.session.undo.len();
    stroke(&mut h, 0.5, json!({}));
    assert_eq!(h.app.session.undo.len(), undo + 1);
    let ops = |h: &Headless| develop(h).masks[0].components.iter().map(|c| c.op).collect::<Vec<_>>();
    assert_eq!(ops(&h), [MaskOp::Add, MaskOp::Subtract]);
    // Shift+click: a straight line on from the last stroke's end
    let MaskShape::Brush { strokes } = last_shape(&h) else { panic!("a brush") };
    let end = *strokes[0].points.last().expect("a painted point");
    click(&mut h, 0.6, 0.8, json!({"shift": true}));
    let MaskShape::Brush { strokes } = last_shape(&h) else { panic!("a brush") };
    let line = &strokes.last().expect("the line").points;
    assert_eq!(line.len(), 2, "{line:?}");
    assert!(line[0] == end && (line[1].x - 0.6).abs() < 0.01 && (line[1].y - 0.8).abs() < 0.01, "{end:?} {line:?}");
    // Erase erases inside the last brush shape
    h.app.ui.mask.brush_mode = BrushMode::Erase;
    stroke(&mut h, 0.7, json!({}));
    let MaskShape::Brush { strokes } = last_shape(&h) else { panic!("a brush") };
    assert!(strokes.last().is_some_and(|s| s.erase));
    assert_eq!(ops(&h).len(), 2);
    // with no brush shape there is nothing to erase
    key(&mut h, "k", false);
    h.app.ui.mask.brush_mode = BrushMode::Erase;
    stroke(&mut h, 0.3, json!({}));
    assert!(develop(&h).masks.iter().find(|m| Some(m.id) == h.app.session.active_mask).is_some_and(|m| m.components.is_empty()));
    assert_eq!(h.app.ui.toast.as_ref().map(|t| t.0.as_str()), Some("Choose a brush component to erase from"));
}

/// While the pointer is down the stroke is tinted as it will cover: unbroken between far-apart
/// pointer samples, fading out over the Feather. Letting go commits it and takes the tint away.
#[test]
fn a_stroke_under_way_shows_its_coverage() {
    let mut h = canvas(RightPanel::Masking);
    key(&mut h, "k", false);
    (h.app.ui.brush_flow, h.app.ui.brush_feather, h.app.ui.brush_size) = (100.0, 100.0, 0.06);
    let img = h.app.image_rect.expect("the photo on the canvas");
    let before = h.paint();
    // each in a frame of its own: a frame takes one sample
    for event in
        [json!({"kind": "down", "x": 0.2, "y": 0.5}), json!({"kind": "move", "x": 0.25, "y": 0.5}), json!({"kind": "move", "x": 0.75, "y": 0.5})]
    {
        pointer(&mut h, json!([event]), json!({}));
    }
    h.step();
    let held = h.paint();
    let long = img.width().max(img.height());
    // how far the photo has moved towards the tint, midway between two samples
    let tint = |out: f32| {
        let at = [(img.left() + 0.5 * img.width()) as usize, (img.center().y + out * 0.06 * long) as usize];
        let (a, b) = (before[(at[0], at[1])], held[(at[0], at[1])]);
        (0..3).map(|c| i32::from(a[c]).abs_diff(i32::from(b[c]))).sum::<u32>()
    };
    let (centre, half, outside) = (tint(0.0), tint(0.6), tint(1.2));
    assert!(centre > 40 && half > 5 && half < centre && outside == 0, "{centre} {half} {outside}");
    assert!(develop(&h).masks.iter().all(|m| m.components.is_empty()), "nothing is committed yet");
    pointer(&mut h, json!([{"kind": "up", "x": 0.75, "y": 0.5}]), json!({}));
    let MaskShape::Brush { strokes } = last_shape(&h) else { panic!("a brush") };
    assert!(strokes[0].by_stroke && h.app.live_stroke.is_none());
}

/// Capture One's E erases on the chosen mask: no new mask, and the stroke lands in its brush.
#[test]
fn the_erase_key_erases_on_the_chosen_mask() {
    let mut h = canvas(RightPanel::Masking);
    h.app.shortcut_overrides.insert("library::__profile".into(), "Capture One".into());
    exec(&mut h, "mask.add", json!({"kind": "brush"}));
    exec(&mut h, "mask.brushStroke", json!({"points": [[0.3, 0.3], [0.5, 0.3]]}));
    h.step();
    key(&mut h, "e", false);
    assert_eq!((h.app.ui.tool.as_str(), h.app.ui.mask.brush_mode), ("brush", BrushMode::Erase));
    pointer(
        &mut h,
        json!([{"kind": "down", "x": 0.3, "y": 0.3}, {"kind": "move", "x": 0.4, "y": 0.3}, {"kind": "up", "x": 0.5, "y": 0.3}]),
        json!({}),
    );
    assert_eq!(develop(&h).masks.len(), 1, "no new mask");
    let MaskShape::Brush { strokes } = last_shape(&h) else { panic!("a brush") };
    assert_eq!(strokes.iter().map(|s| s.erase).collect::<Vec<_>>(), [false, true]);
}

/// Strokes follow the chosen brush component and pass over one switched off or renamed: a
/// switched-off brush gets a new one, and Erase never adds a component.
#[test]
fn brush_strokes_land_in_the_chosen_brush_that_is_on() {
    let mut h = canvas(RightPanel::Masking);
    exec(&mut h, "mask.add", json!({"kind": "brush"}));
    exec(&mut h, "mask.brushStroke", json!({"points": [[0.3, 0.3], [0.5, 0.3]]}));
    exec(&mut h, "mask.component", json!({"component": 0, "action": "enabled", "enabled": false}));
    h.step();
    let id = h.app.session.active_mask.expect("the mask");
    mask_ui::take_tool(&mut h.app, Tool::Brush, id, None);
    let stroke = |h: &mut Headless| {
        pointer(h, json!([{"kind": "down", "x": 0.3, "y": 0.6}, {"kind": "move", "x": 0.4, "y": 0.6}, {"kind": "up", "x": 0.5, "y": 0.6}]), json!({}))
    };
    stroke(&mut h);
    let comps = develop(&h).masks[0].components.clone();
    assert_eq!(comps.len(), 2, "the stroke went into a new brush, not the switched-off one");
    assert!(comps[1].enabled && matches!(&comps[1].shape, MaskShape::Brush { strokes } if strokes.len() == 1));
    assert_eq!(h.app.ui.mask.chosen_component, Some(1));
    // a renamed brush chosen: Erase erases in it and adds nothing
    exec(&mut h, "mask.component", json!({"component": 1, "action": "rename", "name": "Sky edge"}));
    h.app.ui.mask.brush_mode = BrushMode::Erase;
    stroke(&mut h);
    let comps = develop(&h).masks[0].components.clone();
    assert_eq!(comps.len(), 2);
    assert!(matches!(&comps[1].shape, MaskShape::Brush { strokes } if strokes.last().is_some_and(|s| s.erase)));
}

#[test]
fn a_tool_put_down_with_nothing_placed_takes_its_new_mask_back() {
    let mut h = canvas(RightPanel::Masking);
    let undo = h.app.session.undo.len();
    for (k, shift) in [("m", false), ("m", true), ("k", false)] {
        key(&mut h, k, shift);
        assert_eq!(develop(&h).masks.len(), 1, "{k}");
        key(&mut h, "Escape", false);
        assert!(develop(&h).masks.is_empty(), "{k} {shift}: nothing placed, the mask goes");
        assert_eq!(h.app.session.undo.len(), undo, "History is as it was");
        assert_eq!(h.app.ai_status.note.as_ref().map(|n| n.0.as_str()), Some("Nothing placed"));
    }
    // a mask renamed meanwhile stays
    key(&mut h, "k", false);
    exec(&mut h, "mask.rename", json!({"name": "Shadows"}));
    key(&mut h, "Escape", false);
    assert_eq!(develop(&h).masks.len(), 1);
}

#[test]
fn shift_steps_a_new_linear_gradient_and_its_release_puts_the_tool_down() {
    let mut h = canvas(RightPanel::Masking);
    key(&mut h, "m", false);
    pointer(
        &mut h,
        json!([{"kind": "down", "x": 0.3, "y": 0.5}, {"kind": "move", "x": 0.45, "y": 0.51}, {"kind": "up", "x": 0.6, "y": 0.52}]),
        json!({"shift": true}),
    );
    let MaskShape::Linear { start, end } = last_shape(&h) else { panic!("a linear gradient") };
    assert!((end.y - start.y).abs() < 1e-6 && end.x > 0.55, "level: {start:?} {end:?}");
    assert_eq!((h.app.ui.tool.as_str(), h.app.ui.mask.placing.clone()), ("", None), "placed: the handles take over");
    assert_eq!(develop(&h).masks.len(), 1);
}

#[test]
fn masking_shows_the_alt_and_tone_equalizer_previews_as_edit_does() {
    use lightcraft_pipeline::Overlay;
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services::default());
    let mut d = lightcraft_develop::DevelopSettings::default();
    for panel in [RightPanel::Edit, RightPanel::Masking] {
        app.ui.right = panel;
        app.ui.dragging_control = Some("light.blacks".into());
        app.ui.alt_preview = true;
        assert_eq!(crate::panels::detail::view_overlay(&app, &d), Overlay::ClipShadows, "{panel:?}");
        // ⌥ leaves a pick out while Object is in hand
        app.ui.tool = Tool::Object.as_str().into();
        assert_eq!(crate::panels::detail::view_overlay(&app, &d), Overlay::None, "{panel:?}");
        app.ui.tool.clear();
        app.ui.dragging_control = None;
    }
    d.tone_eq.enabled = true;
    app.ui.toggle_flyout("toneEqMask");
    assert_eq!(crate::panels::detail::view_overlay(&app, &d), Overlay::ToneEqMask);
}

#[test]
fn hovering_a_list_row_shows_its_mask_unless_on_its_dot() {
    use lightcraft_pipeline::Overlay;
    let mut h = canvas(RightPanel::Masking);
    exec(&mut h, "mask.add", json!({"kind": "radial"}));
    exec(&mut h, "mask.add", json!({"kind": "linear"}));
    h.app.ui.mask_overlay = false;
    let d = develop(&h);
    let shown = |h: &Headless| match crate::panels::detail::view_overlay(&h.app, &d) {
        Overlay::Mask { id, .. } => Some(id),
        _ => None,
    };
    assert_eq!(shown(&h), None);
    h.app.ui.mask.hover_mask = Some(1);
    assert_eq!(shown(&h), Some(1), "whatever the overlay toggle says");
    h.app.ui.mask.hover_dot = true;
    assert_eq!(shown(&h), None);
    h.app.ui.mask.hover_mask = None;
    h.app.ui.mask.hover_dot = false;
    h.app.ui.mask_overlay = true;
    assert_eq!(shown(&h), Some(2), "the chosen mask");
}

/// Without the Object model Pick Sky says a click cannot add sky, and a click asks for nothing.
#[test]
fn without_the_object_model_a_pick_sky_click_adds_nothing() {
    let mut h = crate::tests_masking::detail("panel.masking");
    let dir = std::env::temp_dir().join(format!("lc-ui-no-sam2-sky-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    h.app.session.quick_seg_dir = Some(dir.clone());
    exec(&mut h, "mask.add", json!({"kind": "sky", "seg": lightcraft_develop::SegMask::from_logits(1, &[3.0])}));
    assert!(h.settle(T));
    let id = h.app.session.active_mask.expect("the sky mask");
    mask_ui::take_tool(&mut h.app, Tool::SkyPick, id, Some(0));
    let hint = crate::panels::ai_status::line(&h.app, 0.0).map(|(text, _)| text);
    assert_eq!(hint.as_deref(), Some("Right-click to remove sky (adding needs the Object model); Esc to finish"));
    let (undo, toast) = (h.app.session.undo.len(), h.app.ui.toast.clone());
    click(&mut h, 0.5, 0.5, json!({}));
    h.step();
    assert_eq!((h.app.session.undo.len(), h.app.ui.toast.clone()), (undo, toast), "the click asked for nothing");
    assert!(matches!(last_shape(&h), MaskShape::Sky { ref hint, .. } if hint.is_empty()));
    let _ = std::fs::remove_dir_all(dir);
}

/// Pick Sky taken up on a mask's first Sky corrects that Sky, not the mask's last.
#[test]
fn pick_sky_corrects_the_sky_it_was_taken_up_on() {
    let mut h = canvas(RightPanel::Masking);
    exec(&mut h, "mask.add", json!({"kind": "sky"}));
    exec(&mut h, "mask.addComponent", json!({"kind": "sky"}));
    let id = h.app.session.active_mask.expect("the sky mask");
    let hints = |h: &Headless| -> Vec<usize> {
        develop(h).masks[0]
            .components
            .iter()
            .map(|c| match &c.shape {
                MaskShape::Sky { hint, .. } => hint.len(),
                s => panic!("{s:?}"),
            })
            .collect()
    };
    mask_ui::take_tool(&mut h.app, Tool::SkyPick, id, Some(0));
    click(&mut h, 0.5, 0.5, json!({}));
    assert!(h.step_until(T, |h| hints(h) == [1, 0]), "{:?}", hints(&h));
}

/// A gradient taken up from Add Shape and never drawn is taken back when another row is chosen,
/// as Esc takes it back: the mask keeps what it had and History is as it was.
#[test]
fn an_undrawn_gradient_is_taken_back_when_another_row_is_chosen() {
    let mut h = canvas(RightPanel::Masking);
    exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.3, 0.4], "rx": 0.1, "ry": 0.1}));
    h.step();
    let undo = h.app.session.undo.len();
    pick_shape(&mut h, "linear");
    assert_eq!(h.app.ui.tool, "linear");
    let r = h.request("ui.clickWidget", json!({"id": "maskBackground"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    assert_eq!(develop(&h).masks[0].components.len(), 1, "no gradient left behind");
    assert_eq!(h.app.session.undo.len(), undo, "History is as it was");
}

/// New Mask, then a gradient from Add Shape put down undrawn: the mask goes again, as with M.
#[test]
fn new_mask_and_an_undrawn_gradient_put_down_leave_nothing() {
    let mut h = canvas(RightPanel::Masking);
    let undo = h.app.session.undo.len();
    click_new_mask(&mut h);
    pick_shape(&mut h, "linear");
    key(&mut h, "Escape", false);
    assert!(develop(&h).masks.iter().all(|m| m.components.is_empty()), "nothing placed, the mask goes");
    assert_eq!(h.app.session.undo.len(), undo, "History is as it was");
    assert_eq!(h.app.ai_status.note.as_ref().map(|n| n.0.as_str()), Some("Nothing placed"));
}

/// The brush from the Edit panel's "+" put down unused takes its mask back, and a toast says so,
/// as no status line shows there.
#[test]
fn nothing_placed_from_the_layer_bar_is_a_toast() {
    let mut h = canvas(RightPanel::Edit);
    click_widget(&mut h, "button:layerNew");
    click_widget(&mut h, "maskNew:brush");
    assert_eq!(develop(&h).masks.len(), 1);
    key(&mut h, "Escape", false);
    assert!(develop(&h).masks.is_empty());
    assert_eq!(h.app.ui.toast.as_ref().map(|t| t.0.as_str()), Some("Nothing placed"));
}

/// Add Shape › Brush adds no shape before it paints: on a new mask the first stroke adds,
/// whatever op was set on another mask; with Intersect the first stroke adds the Intersect brush
/// and the strokes paint it, and Esc before a stroke leaves nothing.
#[test]
fn the_brush_from_add_shape_paints_the_shape_its_op_makes() {
    let stroke = |h: &mut Headless| {
        pointer(h, json!([{"kind": "down", "x": 0.3, "y": 0.6}, {"kind": "move", "x": 0.4, "y": 0.6}, {"kind": "up", "x": 0.5, "y": 0.6}]), json!({}))
    };
    let mut h = canvas(RightPanel::Masking);
    h.app.ui.mask.next_op = MaskOp::Subtract;
    click_new_mask(&mut h);
    pick_shape(&mut h, "brush");
    assert_eq!(h.app.ui.tool, "brush");
    assert!(develop(&h).masks[0].components.is_empty(), "nothing added before a stroke");
    stroke(&mut h);
    let comps = develop(&h).masks[0].components.clone();
    assert_eq!(comps.len(), 1);
    assert!(comps[0].op == MaskOp::Add && matches!(&comps[0].shape, MaskShape::Brush { strokes } if strokes.len() == 1), "{comps:?}");

    key(&mut h, "Escape", false);
    h.app.ui.mask.next_op = MaskOp::Intersect;
    pick_shape(&mut h, "brush");
    assert_eq!(develop(&h).masks[0].components.len(), 1, "nothing added before a stroke");
    stroke(&mut h);
    let comps = develop(&h).masks[0].components.clone();
    assert_eq!(comps.len(), 2, "{comps:?}");
    assert!(comps[1].op == MaskOp::Intersect && matches!(&comps[1].shape, MaskShape::Brush { strokes } if strokes.len() == 1), "{comps:?}");

    key(&mut h, "Escape", false);
    let undo = h.app.session.undo.len();
    pick_shape(&mut h, "brush");
    key(&mut h, "Escape", false);
    assert_eq!(develop(&h).masks[0].components.len(), 2, "Esc leaves nothing");
    assert_eq!(h.app.session.undo.len(), undo, "History is as it was");
}

/// Add Shape › Brush on Intersect on a mask with no shape: every stroke paints the one Add brush,
/// so the mask selects each stroke, not only where they overlap.
#[test]
fn the_brush_on_intersect_on_an_empty_mask_adds_every_stroke() {
    let mut h = canvas(RightPanel::Masking);
    h.app.ui.mask.next_op = MaskOp::Intersect;
    click_new_mask(&mut h);
    pick_shape(&mut h, "brush");
    for y in [0.3, 0.6] {
        pointer(&mut h, json!([{"kind": "down", "x": 0.3, "y": y}, {"kind": "move", "x": 0.4, "y": y}, {"kind": "up", "x": 0.5, "y": y}]), json!({}));
    }
    let comps = develop(&h).masks[0].components.clone();
    assert_eq!(comps.len(), 1, "{comps:?}");
    assert!(comps[0].op == MaskOp::Add && matches!(&comps[0].shape, MaskShape::Brush { strokes } if strokes.len() == 2), "{comps:?}");
}

fn click_widget(h: &mut Headless, id: &str) {
    let r = h.request("ui.clickWidget", json!({"id": id}), T);
    assert_eq!(r["ok"], true, "{id}: {r}");
    h.step();
}

/// A component deleted from its row's menu puts the tool in hand down first, as its × does: Esc
/// afterwards brings nothing back.
#[test]
fn deleting_a_component_from_its_menu_puts_the_tool_down() {
    let mut h = canvas(RightPanel::Masking);
    exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.3, 0.4], "rx": 0.1, "ry": 0.1}));
    exec(&mut h, "mask.addComponent", json!({"kind": "radial", "op": "add", "center": [0.7, 0.4], "rx": 0.1, "ry": 0.1}));
    h.step();
    let id = h.app.session.active_mask.expect("the mask");
    pick_shape(&mut h, "linear");
    assert_eq!(h.app.ui.tool, "linear");
    let row = h.app.widgets.iter().rev().find(|(w, _)| *w == format!("maskShape:{id}:0")).expect("the first row").1;
    let r = h.request("ui.click", json!({"x": row.center().x, "y": row.center().y, "button": "right"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    click_widget(&mut h, "maskComp:delete");
    key(&mut h, "Escape", false);
    let comps = develop(&h).masks[0].components.clone();
    assert_eq!(comps.len(), 1, "{comps:?}");
    assert!(matches!(&comps[0].shape, MaskShape::Radial { center, .. } if center.x > 0.5), "the deleted one stays deleted: {comps:?}");
}

/// A Linear taken up and never drawn, deleted by its own row's ×, is only taken back: no error,
/// and the mask's other shapes stay as they were.
#[test]
fn deleting_an_undrawn_gradient_s_own_row_leaves_the_others() {
    let mut h = canvas(RightPanel::Masking);
    exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.3, 0.4], "rx": 0.1, "ry": 0.1}));
    exec(&mut h, "mask.addComponent", json!({"kind": "radial", "op": "add", "center": [0.7, 0.4], "rx": 0.1, "ry": 0.1}));
    h.step();
    let id = h.app.session.active_mask.expect("the mask");
    let before = develop(&h).masks[0].components.clone();
    pick_shape(&mut h, "linear");
    assert_eq!(h.app.ui.tool, "linear");
    h.app.ui.toast = None;
    click_widget(&mut h, &format!("icon:maskShapeDelete:{id}:2"));
    assert_eq!(h.app.ui.toast, None);
    assert_eq!(develop(&h).masks[0].components, before);
}

/// A mask made by the layer bar's "+" › Brush stays, with the brush in hand, when its own row is
/// double-clicked: its name can be edited before a stroke.
#[test]
fn double_clicking_a_fresh_mask_s_own_row_renames_it() {
    let mut h = canvas(RightPanel::Edit);
    click_widget(&mut h, "button:layerNew");
    click_widget(&mut h, "maskNew:brush");
    let id = h.app.session.active_mask.expect("the new mask");
    // (a pause, so egui does not count the menu's clicks with the double-click)
    for _ in 0..60 {
        h.step();
    }
    let r = h.request("ui.clickWidget", json!({"id": format!("mask:{id}"), "count": 2}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert_eq!(develop(&h).masks.len(), 1, "the mask stays");
    assert_eq!(h.app.session.active_mask, Some(id));
    assert_eq!(h.app.ui.tool, "brush");
    assert_eq!(h.app.ui.renaming_mask.as_ref().map(|(m, _)| *m), Some(id), "its name is edited");
}

/// A picker that is not a mask tool (White Balance here) is put down by a click on the chosen
/// layer's own row, as on any other row: the next click on the photo picks nothing.
#[test]
fn the_chosen_layer_s_own_row_puts_a_picker_down() {
    let mut h = canvas(RightPanel::Edit);
    click_widget(&mut h, "button:layerNew");
    click_widget(&mut h, "button:maskNew:empty");
    let id = h.app.session.active_mask.expect("the new layer");
    h.app.ui.tool = "wbPicker".into();
    click_widget(&mut h, &format!("mask:{id}"));
    assert_eq!(h.app.session.active_mask, Some(id));
    assert!(h.app.ui.tool.is_empty(), "the picker is down: {}", h.app.ui.tool);
}

/// A gradient taken up from the layer bar's Mask ▾ and never drawn is taken back when another
/// layer is clicked, as Esc takes it back: the layer keeps what it had and History is as it was.
#[test]
fn an_undrawn_gradient_is_taken_back_when_another_layer_is_clicked() {
    let mut h = canvas(RightPanel::Edit);
    exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.3, 0.4], "rx": 0.1, "ry": 0.1}));
    exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.7, 0.4], "rx": 0.1, "ry": 0.1}));
    h.step();
    let masks = develop(&h).masks;
    let (first, second) = (masks[0].id, masks[1].id);
    let undo = h.app.session.undo.len();
    for id in [format!("button:maskPlus:{second}"), "layerOp:add".into(), "maskComp:add:linear".into()] {
        click_widget(&mut h, &id);
    }
    assert_eq!(h.app.ui.tool, "linear");
    click_widget(&mut h, &format!("mask:{first}"));
    h.step();
    assert_eq!(develop(&h).masks[1].components.len(), 1, "no gradient left behind");
    assert_eq!(h.app.session.undo.len(), undo, "History is as it was");
    assert!(h.app.ui.tool.is_empty());
}

/// Before and After side by side: a quarter of the canvas in from its left is on the Before pane, as far in
/// from its right on the After pane.
fn side_by_side(h: &mut Headless) -> [egui::Pos2; 2] {
    h.app.ui.before_after = BeforeAfter::SideBySide;
    assert!(h.settle(T));
    let c = h.app.canvas_rect.expect("the loupe");
    [0.25, 0.75].map(|x| egui::pos2(c.left() + x * c.width(), c.center().y))
}

/// Press at `at` on the canvas, move `by` points down in steps and let go.
fn drag_from(h: &mut Headless, at: egui::Pos2, by: f32) {
    let img = h.app.image_rect.expect("the photo");
    let x = (at.x - img.left()) / img.width();
    let y = |k: f32| (at.y + by * k - img.top()) / img.height();
    pointer(
        h,
        json!([{"kind": "down", "x": x, "y": y(0.0)}, {"kind": "move", "x": x, "y": y(0.5)}, {"kind": "move", "x": x, "y": y(1.0)},
               {"kind": "up", "x": x, "y": y(1.0)}]),
        json!({}),
    );
}

#[test]
fn a_press_on_the_before_pane_drags_no_mask() {
    let mut h = canvas(RightPanel::Masking);
    exec(&mut h, "mask.add", json!({"kind": "linear", "start": [0.5, 0.2], "end": [0.5, 0.6]}));
    let [before, after] = side_by_side(&mut h);
    let (placed, undo) = (last_shape(&h), h.app.session.undo.len());
    drag_from(&mut h, before, 60.0);
    assert_eq!((last_shape(&h), h.app.session.undo.len()), (placed.clone(), undo));
    drag_from(&mut h, after, 60.0);
    assert_ne!(last_shape(&h), placed, "a drag on the After pane moves the chosen gradient");
}

#[test]
fn object_picks_nothing_on_the_before_pane() {
    let mut h = canvas(RightPanel::Masking);
    object_in_hand(&mut h);
    let [before, after] = side_by_side(&mut h);
    let picks = |h: &Headless| {
        let MaskShape::Object { hint, boxes, .. } = last_shape(h) else { panic!("an Object") };
        (hint.len(), boxes.len())
    };
    // a click, then a box
    for by in [0.0, 60.0] {
        drag_from(&mut h, before, by);
        landed(&mut h);
        assert_eq!(picks(&h), (0, 0), "{by}");
    }
    drag_from(&mut h, after, 0.0);
    landed(&mut h);
    assert_eq!(picks(&h), (1, 0));
}
