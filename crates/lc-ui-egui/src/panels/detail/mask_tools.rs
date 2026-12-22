//! The mask tools on the photo: outlines, handles and pins of the masks, and the tool in hand
//! (brush, gradients, Object and Pick Sky picks and boxes, the people a People part may be of),
//! which K / M / Shift+M take up and Esc, Enter or another panel put down.

use egui::{PointerButton, Pos2, Rect, Stroke, StrokeKind, vec2};
use lightcraft_develop::{BrushStroke, DevelopSettings, MaskOp, MaskShape};
use lightcraft_geom::Point;
use serde_json::{Value, json};

use super::{CanvasMap, Gesture, pin};
use crate::LightcraftApp;
use crate::mask_ui::{self, BrushMode, Tool};
use crate::state::RightPanel;
use crate::theme::Tokens;
use crate::widgets::register;

/// How far an Object press travels (a fraction of the photo's width on screen) before it is a box.
const MIN_BOX: f32 = 0.005;
/// A live box is asked for again once it has moved this far (screen points).
const BOX_RESEND: f32 = 1.0;
/// Brush size factor per wheel step.
const WHEEL_STEP: f32 = 1.1;
/// Shift steps a linear gradient's direction by this many degrees.
const ANGLE_STEP: f32 = 15.0;

/// Where a mask component's pin sits (normalized), for shapes that have a place on the photo: an
/// Object at its first click, a Describe mask on what its segmentation found.
pub(crate) fn component_pin(shape: &MaskShape) -> Option<Point> {
    match shape {
        MaskShape::Radial { center, .. } => Some(*center),
        MaskShape::Linear { start, end } => Some(Point::new((start.x + end.x) / 2.0, (start.y + end.y) / 2.0)),
        MaskShape::Brush { strokes } => strokes.iter().find(|s| !s.erase).and_then(|s| s.points.first()).copied(),
        MaskShape::Object { hint, boxes, seg, .. } => hint
            .first()
            .copied()
            .or_else(|| boxes.first().map(|[a, b]| Point::new((a.x + b.x) / 2.0, (a.y + b.y) / 2.0)))
            .or_else(|| seg.as_ref().and_then(seg_center)),
        MaskShape::Prompt { seg, .. } => seg.as_ref().and_then(seg_center),
        _ => None,
    }
}

/// The middle of what a segmentation selects (the mean of its cells inside the mask), else of the
/// part of the image it covers; `None` when it is damaged.
fn seg_center(seg: &lightcraft_develop::SegMask) -> Option<Point> {
    let [x0, y0, x1, y1] = seg.bounds()?;
    let logits = seg.logits()?;
    let side = seg.side as usize;
    let (mut sx, mut sy, mut n) = (0.0, 0.0, 0usize);
    for (i, _) in logits.iter().enumerate().filter(|(_, l)| **l > 0.0) {
        sx += (i % side) as f64 + 0.5;
        sy += (i / side) as f64 + 0.5;
        n += 1;
    }
    let cells = n as f64 * side as f64;
    let (u, v) = if n == 0 { (0.5, 0.5) } else { (sx / cells, sy / cells) };
    Some(Point::new(x0 + u * (x1 - x0), y0 + v * (y1 - y0)))
}

/// Whether the photo hands the pointer to the mask tools: a mask tool in hand (Colour Range's
/// picker excepted), or a mask chosen and no other tool.
pub(super) fn on_photo(app: &LightcraftApp) -> bool {
    !matches!(Tool::of(&app.ui.tool), Tool::None | Tool::ColorPick) || (app.session.active_mask.is_some() && app.ui.tool.is_empty())
}

/// Whether Object or Pick Sky is in hand: a right-click picks, so the photo's menu stays shut and
/// ⌥ means "leave out", not the Alt preview.
pub(crate) fn picking(app: &LightcraftApp) -> bool {
    matches!(app.ui.right, RightPanel::Edit | RightPanel::Masking) && matches!(Tool::of(&app.ui.tool), Tool::Object | Tool::SkyPick)
}

/// K, M and Shift+M: a new mask with `tool` (Brush, Linear, Radial) in hand, as Greycard's keys do.
/// Put down with nothing placed, the mask goes again ([`tool_down`]).
pub(crate) fn new_mask_with(app: &mut LightcraftApp, tool: Tool) -> Result<Value, String> {
    let made = app.session.execute("mask.add", &json!({"kind": "empty"})).map_err(|e| e.to_string())?;
    let id = app.session.active_mask.ok_or("the new mask is not selected")?;
    app.ui.mask.fresh_mask = Some(id);
    let mut component = None;
    if matches!(tool, Tool::Linear | Tool::Radial) {
        let label = app.session.layer_label("Draw Mask", Some(id));
        app.session.begin_interaction(&label).map_err(|e| e.to_string())?;
        app.session.execute("mask.addComponent", &json!({"kind": tool.as_str()})).map_err(|e| e.to_string())?;
        app.ui.pending_mask_shape = Some((id, 0));
        component = Some(0);
    }
    mask_ui::take_tool(app, tool, id, component);
    Ok(made)
}

/// Capture One's E: the brush in Erase, on the mask it is in hand on, else taken up on the chosen
/// mask (no new mask) in the Masking panel; with no mask chosen there is nothing to erase from,
/// and a toast says so.
pub(crate) fn take_eraser(app: &mut LightcraftApp, ctx: &egui::Context) {
    let brush_in_hand = app.ui.mask.placing.as_ref().is_some_and(|p| p.tool == Tool::Brush);
    if !brush_in_hand {
        if app.ui.mask.placing.is_some() {
            tool_down(app, ctx);
        }
        let Some(mask) = app.session.active_mask else {
            app.toast(ctx, li_i18n::library::t("Choose a mask, or New Mask to start one."));
            return;
        };
        app.ui.right = RightPanel::Masking;
        app.ui.view = crate::state::ViewMode::Detail;
        mask_ui::take_tool(app, Tool::Brush, mask, None);
    }
    app.ui.mask.brush_mode = BrushMode::Erase;
}

/// Put the mask tool in hand down (Esc, Enter, another tool or panel). A gradient taken up and
/// never drawn is taken back, and so is the mask New Mask (or K, M, Shift+M) made for the tool
/// when nothing changed it since: History is left as it was and the status says so.
pub(crate) fn tool_down(app: &mut LightcraftApp, ctx: &egui::Context) {
    let mask = app.ui.mask.placing.as_ref().map(|p| p.mask);
    let undrawn = app.ui.pending_mask_shape.take().is_some();
    app.ui.pending_mask_origin = None;
    let ended = if undrawn { app.session.cancel_interaction() } else { app.session.end_interaction() };
    if let Err(e) = ended {
        app.toast_error(ctx, e.to_string());
    }
    mask_ui::put_down(app);
    app.ui.tool.clear();
    let fresh = app.ui.mask.fresh_mask.take();
    if let Some(id) = mask.filter(|m| fresh == Some(*m))
        && app.run("mask.discardFresh", json!({"id": id})).is_ok_and(|r| r["discarded"] == true)
    {
        crate::panels::ai_status::tell(app, ctx, li_i18n::library::t("Nothing placed"), 2.0);
    }
}

/// `shape` moved by `dn` (normalized); `handle` 1/2 = a linear gradient's start/end set to `at`.
/// `alt` scales a radial's other axis along; `shift` makes a radial a circle and steps a linear
/// gradient's direction by [`ANGLE_STEP`].
fn moved_shape(shape: &MaskShape, handle: u8, dn: Point, at: Point, map: &CanvasMap, alt: bool, shift: bool) -> MaskShape {
    let mv = |p: Point| Point::new(p.x + dn.x, p.y + dn.y);
    match shape.clone() {
        MaskShape::Radial { center, rx, ry, angle, feather, invert } => match handle {
            1 | 3 => {
                let l = frame_long_norm(map);
                let dx = (at.x - center.x) / l.0;
                let dy = (at.y - center.y) / l.1;
                let (s, co) = angle.to_radians().sin_cos();
                let new_rx = (dx * co + dy * s).abs().max(0.01);
                let mut new_ry = ry;
                if alt {
                    new_ry = ry * (new_rx / rx.max(0.01));
                }
                if shift || (new_rx - new_ry).abs() / new_rx.max(new_ry) < 0.05 {
                    new_ry = new_rx;
                }
                MaskShape::Radial { center, rx: new_rx, ry: new_ry, angle, feather, invert }
            }
            2 | 4 => {
                let l = frame_long_norm(map);
                let dx = (at.x - center.x) / l.0;
                let dy = (at.y - center.y) / l.1;
                let (s, co) = angle.to_radians().sin_cos();
                let new_ry = (dx * (-s) + dy * co).abs().max(0.01);
                let mut new_rx = rx;
                if alt {
                    new_rx = rx * (new_ry / ry.max(0.01));
                }
                if shift || (new_rx - new_ry).abs() / new_rx.max(new_ry) < 0.05 {
                    new_rx = new_ry;
                }
                MaskShape::Radial { center, rx: new_rx, ry: new_ry, angle, feather, invert }
            }
            5 => {
                let l = frame_long_norm(map);
                let dx = (at.x - center.x) / l.0;
                let dy = (at.y - center.y) / l.1;
                let new_angle = dy.atan2(dx).to_degrees();
                MaskShape::Radial { center, rx, ry, angle: new_angle, feather, invert }
            }
            _ => MaskShape::Radial { center: mv(center), rx, ry, angle, feather, invert },
        },
        MaskShape::Linear { start, end } => match handle {
            1 => MaskShape::Linear { start: stepped(map, end, at, shift), end },
            2 => MaskShape::Linear { start, end: stepped(map, start, at, shift) },
            _ => MaskShape::Linear { start: mv(start), end: mv(end) },
        },
        MaskShape::Brush { mut strokes } => {
            for st in &mut strokes {
                st.points.iter_mut().for_each(|p| *p = mv(*p));
            }
            MaskShape::Brush { strokes }
        }
        s => s,
    }
}

/// `to`, turned about `from` on the screen to the nearest [`ANGLE_STEP`] when `shift` is held.
fn stepped(map: &CanvasMap, from: Point, to: Point, shift: bool) -> Point {
    if !shift {
        return to;
    }
    let (a, b) = (map.screen(from), map.screen(to));
    let v = b - a;
    let step = ANGLE_STEP.to_radians();
    let angle = (v.y.atan2(v.x) / step).round() * step;
    map.norm(a + vec2(angle.cos(), angle.sin()) * v.length())
}

/// The mask whose pin is under `q` (within the 10 px a grip is grabbed at), not counting the
/// `active` mask's own pins.
fn other_pin_at(grips: &[(u32, usize, u8, Pos2)], active: Option<u32>, q: Pos2) -> Option<u32> {
    grips
        .iter()
        .filter(|g| Some(g.0) != active && g.2 == 0 && g.3.distance(q) < 10.0)
        .min_by(|a, b| a.3.distance(q).total_cmp(&b.3.distance(q)))
        .map(|g| g.0)
}

/// Where the last press (of any button) went down. egui clears its press origin on release, before the
/// click is reported, so the press is kept here: call this every frame. `None` before any press.
fn last_press(ui: &egui::Ui, id: egui::Id) -> Option<Pos2> {
    let key = id.with("press");
    let press = ui.input(|i| {
        i.events.iter().rev().find_map(|e| match e {
            egui::Event::PointerButton { pos, pressed: true, .. } => Some(*pos),
            _ => None,
        })
    });
    if let Some(q) = press {
        ui.data_mut(|m| m.insert_temp(key, q));
    }
    ui.data(|m| m.get_temp(key))
}

/// The mask tools on the photo: outlines and handles of the selected mask, a pin per mask
/// component (click selects its mask, drag moves the component), the picks of its Object and Sky
/// shapes, and the tool in hand. The mask itself shows as a rendered overlay ([`super::view_overlay`]).
///
/// `pane` is where the photo shows. Side by side that is the After pane only, while `resp` covers the
/// Before pane too: no mask is drawn or grabbed there.
pub(super) fn mask_overlay(app: &mut LightcraftApp, ui: &mut egui::Ui, resp: &egui::Response, map: &CanvasMap, d: &DevelopSettings, pane: Rect) {
    let t = Tokens::get(ui.ctx());
    let active = app.session.active_mask;
    let p = &ui.painter_at(pane);
    let outline = Stroke::new(1.5, t.overlay_fg);
    // (mask, component, handle, screen position) of everything that can be grabbed
    let mut grips: Vec<(u32, usize, u8, Pos2)> = Vec::new();
    for m in &d.masks {
        let sel = Some(m.id) == active;
        for (ci, c) in m.components.iter().enumerate() {
            match &c.shape {
                MaskShape::Radial { center, rx, ry, angle, .. } if sel => {
                    let pts: Vec<Pos2> = (0..64)
                        .map(|i| {
                            let a = i as f64 / 64.0 * std::f64::consts::TAU;
                            let (s, co) = angle.to_radians().sin_cos();
                            let (x, y) = (rx * a.cos(), ry * a.sin());
                            let l = frame_long_norm(map);
                            map.screen(Point::new(center.x + (x * co - y * s) * l.0, center.y + (x * s + y * co) * l.1))
                        })
                        .collect();
                    p.add(egui::Shape::closed_line(pts, Stroke::new(1.5, t.overlay_fg.gamma_multiply(0.9))));

                    let l = frame_long_norm(map);
                    for (i, a_deg) in [0.0_f64, 90.0_f64, 180.0_f64, 270.0_f64].into_iter().enumerate() {
                        let a_local = a_deg.to_radians();
                        let (s, co) = angle.to_radians().sin_cos();
                        let (x, y) = (rx * a_local.cos(), ry * a_local.sin());
                        let q = map.screen(Point::new(center.x + (x * co - y * s) * l.0, center.y + (x * s + y * co) * l.1));
                        p.circle_stroke(q, 5.0, outline);
                        register(ui.ctx(), format!("maskHandle:{}:{ci}:{}", m.id, i + 1), Rect::from_center_size(q, vec2(14.0, 14.0)));
                        grips.push((m.id, ci, i as u8 + 1, q));
                    }

                    let (s, co) = angle.to_radians().sin_cos();
                    let rot_r = rx + 0.08;
                    let rot_q = map.screen(Point::new(center.x + (rot_r * co) * l.0, center.y + (rot_r * s) * l.1));
                    let h1_q = map.screen(Point::new(center.x + (rx * co) * l.0, center.y + (rx * s) * l.1));
                    p.line_segment([h1_q, rot_q], Stroke::new(1.0, t.overlay_fg.gamma_multiply(0.8)));
                    p.circle_stroke(rot_q, 4.0, outline);
                    register(ui.ctx(), format!("maskHandle:{}:{ci}:5", m.id), Rect::from_center_size(rot_q, vec2(14.0, 14.0)));
                    grips.push((m.id, ci, 5, rot_q));
                }
                MaskShape::Linear { start, end } if sel => {
                    let (a, b) = (map.screen(*start), map.screen(*end));
                    let dir = (b - a).normalized();
                    let perp = vec2(-dir.y, dir.x) * 3000.0;
                    for (q, fade) in [(a, 0.9), (b, 0.45)] {
                        p.line_segment([q - perp, q + perp], Stroke::new(1.0, t.overlay_fg.gamma_multiply(fade)));
                    }
                    for (i, q) in [a, b].iter().enumerate() {
                        p.circle_stroke(*q, 5.0, outline);
                        register(ui.ctx(), format!("maskHandle:{}:{ci}:{i}", m.id), Rect::from_center_size(*q, vec2(14.0, 14.0)));
                        grips.push((m.id, ci, i as u8 + 1, *q));
                    }
                }
                _ => {}
            }
            if app.ui.mask_pins
                && let Some(at) = component_pin(&c.shape)
            {
                let q = map.screen(at);
                pin(p, q, sel);
                register(ui.ctx(), format!("maskPin:{}:{ci}", m.id), Rect::from_center_size(q, vec2(14.0, 14.0)));
                grips.push((m.id, ci, 0, q));
            }
        }
    }
    draw_picks(app, p, &t, map, d);
    let pressed = last_press(ui, resp.id).filter(|q| pane.contains(*q));
    match Tool::of(&app.ui.tool) {
        Tool::Object | Tool::SkyPick => return pick(app, ui, resp, map, d, &grips, pressed),
        Tool::Brush => return brush(app, ui, resp, map, d),
        Tool::Person => return person(app, ui, resp, map),
        _ => {}
    }
    // Newly chosen gradients are drawn from the press origin before their handles take over.
    if app.ui.pending_mask_shape.is_some() && !matches!(Tool::of(&app.ui.tool), Tool::Linear | Tool::Radial) {
        app.ui.pending_mask_shape = None;
        app.ui.pending_mask_origin = None;
        let _ = app.session.end_interaction();
    }
    if let Some((mid, ci)) = app.ui.pending_mask_shape {
        if resp.drag_started() {
            app.ui.pending_mask_origin = ui.input(|i| i.pointer.press_origin()).map(|p| map.norm(p));
        }
        if (resp.dragged() || resp.drag_stopped())
            && let Some(q) = resp.interact_pointer_pos()
        {
            let shift = ui.input(|i| i.modifiers.shift);
            let a = app.ui.pending_mask_origin.unwrap_or_else(|| map.norm(q));
            let shape = if Tool::of(&app.ui.tool) == Tool::Linear {
                MaskShape::Linear { start: a, end: stepped(map, a, map.norm(q), shift) }
            } else {
                let b = map.norm(q);
                let l = frame_long_norm(map);
                let (rx, ry) = (((b.x - a.x) / l.0).abs().max(0.001), ((b.y - a.y) / l.1).abs().max(0.001));
                let (rx, ry) = if shift { (rx.max(ry), rx.max(ry)) } else { (rx, ry) };
                MaskShape::Radial { center: a, rx, ry, angle: 0.0, feather: 50.0, invert: false }
            };
            let _ = app.run("mask.update", json!({"id":mid,"component":ci,"shape":shape}));
        }
        if resp.drag_stopped() || resp.clicked() {
            app.ui.pending_mask_origin = None;
            app.ui.pending_mask_shape = None;
            let _ = app.run("develop.endInteraction", json!({}));
            // placed: the tool goes down and the handles take over
            mask_ui::put_down(app);
            app.ui.tool.clear();
        }
        return;
    }
    // the grip under the pointer: the selected mask's first, then the nearest
    let hit = |q: Pos2| {
        grips
            .iter()
            .filter(|g| g.3.distance(q) < 10.0)
            .min_by(|a, b| {
                (Some(a.0) != active, a.3.distance(q)).partial_cmp(&(Some(b.0) != active, b.3.distance(q))).unwrap_or(std::cmp::Ordering::Equal)
            })
            .copied()
    };
    if resp.clicked()
        && pressed.is_some()
        && let Some(q) = resp.interact_pointer_pos()
        && let Some((mid, ..)) = hit(q)
        && Some(mid) != active
    {
        let _ = app.run("mask.select", json!({"id": mid}));
    }
    if resp.drag_started()
        && let Some(q) = ui.input(|i| i.pointer.press_origin()).or(resp.interact_pointer_pos())
        && pane.contains(q)
    {
        let grip = hit(q).map(|(m, c, h, _)| (m, c, h)).or_else(|| {
            // anywhere on the photo drags the selected linear gradient
            let m = d.masks.iter().find(|m| Some(m.id) == active)?;
            matches!(m.components.first()?.shape, MaskShape::Linear { .. }).then_some((m.id, 0, 0))
        });
        if let Some((mask, comp, handle)) = grip
            && let Some(original_shape) = d.masks.iter().find(|m| m.id == mask).and_then(|m| m.components.get(comp)).map(|c| c.shape.clone())
        {
            if Some(mask) != active {
                let _ = app.run("mask.select", json!({"id": mask}));
            }
            let _ = app.run("develop.beginInteraction", json!({"label": "Edit Mask"}));
            app.gesture = Some(Gesture::MaskHandle { mask, comp, handle, original_shape });
        }
    }
    if resp.dragged()
        && let (Some(Gesture::MaskHandle { mask, comp, handle, original_shape }), Some(q)) = (app.gesture.clone(), resp.interact_pointer_pos())
    {
        let n = map.norm(q);
        let press_origin = ui.input(|i| i.pointer.press_origin()).unwrap_or(q);
        let n0 = map.norm(press_origin);
        let dn = Point::new(n.x - n0.x, n.y - n0.y);
        let (alt, shift) = ui.input(|i| (i.modifiers.alt, i.modifiers.shift));
        let new_shape = moved_shape(&original_shape, handle, dn, n, map, alt, shift);
        let _ = app.run("mask.update", json!({"id": mask, "component": comp, "shape": new_shape}));
    }
    if resp.drag_stopped() && matches!(app.gesture, Some(Gesture::MaskHandle { .. })) {
        app.gesture = None;
        let _ = app.run("develop.endInteraction", json!({}));
    }
}

/// The picks of the selected mask's Object and Sky shapes, those still on their way to the model
/// included: a dot per click and the Object's boxes.
fn draw_picks(app: &LightcraftApp, p: &egui::Painter, t: &Tokens, map: &CanvasMap, d: &DevelopSettings) {
    let Some(m) = d.masks.iter().find(|m| Some(m.id) == app.session.active_mask) else { return };
    let photo = app.session.active();
    let pending = app.session.segmenter.pending_clicks().filter(|q| Some(q.photo) == photo && q.mask == m.id);
    for (k, c) in m.components.iter().enumerate() {
        let (hint, exclude, boxes) = match &c.shape {
            MaskShape::Object { hint, exclude, boxes, .. } => match pending.filter(|q| q.comp == k) {
                Some(q) => (&q.hint, &q.exclude, &q.boxes),
                None => (hint, exclude, boxes),
            },
            MaskShape::Sky { hint, exclude, .. } => (hint, exclude, &Vec::new()),
            _ => continue,
        };
        for [a, b] in boxes {
            pick_box(p, t, Rect::from_two_pos(map.screen(*a), map.screen(*b)));
        }
        for (pts, include) in [(hint, true), (exclude, false)] {
            for q in pts {
                pick_dot(p, t, map.screen(*q), include);
            }
        }
    }
}

/// A pick on the photo: a dot with a + (include, accent) or − (leave out, overlay_reject), so the
/// glyph tells them apart without the colour.
fn pick_dot(p: &egui::Painter, t: &Tokens, at: Pos2, include: bool) {
    p.circle_filled(at, 6.0, if include { t.accent } else { t.overlay_reject });
    p.circle_stroke(at, 6.0, Stroke::new(1.5, t.overlay_bg));
    let glyph = Stroke::new(1.5, t.overlay_fg);
    p.line_segment([at - vec2(3.0, 0.0), at + vec2(3.0, 0.0)], glyph);
    if include {
        p.line_segment([at - vec2(0.0, 3.0), at + vec2(0.0, 3.0)], glyph);
    }
}

/// An Object box: a line in the overlay's foreground with one in its background just inside it.
fn pick_box(p: &egui::Painter, t: &Tokens, r: Rect) {
    p.rect_stroke(r, 0.0, Stroke::new(1.0, t.overlay_fg), StrokeKind::Outside);
    p.rect_stroke(r, 0.0, Stroke::new(1.0, t.overlay_bg), StrokeKind::Inside);
}

/// A person to pick (Greycard's chooser, `viewport.slint` 1350-1383): each face outlined, the
/// likely one in the accent and heavier, and All people over the photo. A click on a face picks
/// them, one elsewhere the person whose body is there; All people takes everyone.
fn person(app: &mut LightcraftApp, ui: &mut egui::Ui, resp: &egui::Response, map: &CanvasMap) {
    let Some(ask) = app.ui.mask.choosing.as_ref().and_then(|c| c.ask.clone()) else { return };
    let t = Tokens::get(ui.ctx());
    let clip = app.canvas_rect.unwrap_or(map.rect);
    let p = ui.painter_at(clip);
    let mut boxes = Vec::with_capacity(ask.faces.len());
    for (i, f) in ask.faces.iter().enumerate() {
        let [x0, y0, x1, y1] = f.bounds;
        let r = Rect::from_two_pos(map.screen(Point::new(x0, y0)), map.screen(Point::new(x1, y1))).expand(4.0);
        let (width, colour) = if ask.guess == Some(i) { (3.0, t.accent) } else { (1.5, t.overlay_fg) };
        p.rect_stroke(r, 6.0, Stroke::new(width, colour), StrokeKind::Inside);
        p.rect_stroke(r.shrink(width), 5.0, Stroke::new(1.0, t.overlay_bg), StrokeKind::Inside);
        register(ui.ctx(), format!("maskPerson:{i}"), r);
        boxes.push(r);
    }
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
    }
    let mut everyone = false;
    egui::Area::new(egui::Id::new("maskAllPeople"))
        .order(egui::Order::Foreground)
        .pivot(egui::Align2::CENTER_TOP)
        .fixed_pos(egui::pos2(clip.center().x, clip.top() + 12.0))
        .show(ui.ctx(), |ui| {
            egui::Frame::popup(ui.style()).inner_margin(egui::Margin::same(4)).show(ui, |ui| {
                everyone = crate::widgets::text_button(ui, "maskAllPeople", "All people", true).clicked();
            });
        });
    let at = if everyone {
        None
    } else if resp.clicked()
        && let Some(q) = resp.interact_pointer_pos()
    {
        let n = map.norm(q);
        Some(boxes.iter().position(|r| r.contains(q)).map_or([n.x, n.y], |i| ask.faces[i].at))
    } else {
        return;
    };
    crate::panels::masking::people::pick(app, ui.ctx(), at);
}

/// Object or Pick Sky in hand: a click picks what is under it, a right-click or ⌥-click leaves it
/// out (each one undo step). An Object press dragged past [`MIN_BOX`] draws a box, asked for live
/// while it moves and committed on release (the whole drag one undo step). A click on another
/// mask's pin selects that mask instead; the tool stays only if that mask has a shape to refine.
/// `pressed` is where the press went down, `None` when that was off the photo's pane: it picks nothing.
fn pick(
    app: &mut LightcraftApp,
    ui: &mut egui::Ui,
    resp: &egui::Response,
    map: &CanvasMap,
    d: &DevelopSettings,
    grips: &[(u32, usize, u8, Pos2)],
    pressed: Option<Pos2>,
) {
    let tool = Tool::of(&app.ui.tool);
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
    }
    let alt = ui.input(|i| i.modifiers.alt);
    if resp.drag_started_by(PointerButton::Primary)
        && let Some(placing) = app.ui.mask.placing.as_mut()
    {
        placing.press = pressed.map(|q| map.norm(q));
        placing.boxed = false;
    }
    let press = app.ui.mask.placing.as_ref().and_then(|p| p.press);
    if tool == Tool::Object
        && let Some(from) = press
        && let Some(q) = resp.interact_pointer_pos()
        && (resp.dragged_by(PointerButton::Primary) || resp.drag_stopped_by(PointerButton::Primary))
    {
        let a = map.screen(from);
        let boxed = app.ui.mask.placing.as_ref().is_some_and(|p| p.boxed) || a.distance(q) > MIN_BOX * map.rect.width();
        if let Some(placing) = app.ui.mask.placing.as_mut() {
            placing.boxed = boxed;
        }
        if boxed {
            let t = Tokens::get(ui.ctx());
            pick_box(&ui.painter_at(app.canvas_rect.unwrap_or(map.rect)), &t, Rect::from_two_pos(a, q));
            let live = !resp.drag_stopped_by(PointerButton::Primary);
            if !live || box_due(app, d, map, [from, map.norm(q)]) {
                let corner = |p: Point| [p.x.clamp(0.0, 1.0), p.y.clamp(0.0, 1.0)];
                let to = map.norm(q);
                let component = app.ui.mask.placing.as_ref().and_then(|p| p.component);
                if let Err(e) = app.run("mask.objectBox", json!({"from": corner(from), "to": corner(to), "live": live, "component": component})) {
                    app.ai_error(ui.ctx(), e, None);
                }
            }
        }
    }
    let at = if resp.drag_stopped_by(PointerButton::Primary) {
        // a press that never became a box is a click where it went down
        let boxed = app.ui.mask.placing.as_mut().map(|p| (p.press.take(), std::mem::take(&mut p.boxed)));
        match boxed {
            Some((Some(from), false)) => Some((map.screen(from), alt)),
            _ => None,
        }
    } else if resp.clicked() {
        resp.interact_pointer_pos().map(|q| (q, alt))
    } else if resp.secondary_clicked() {
        resp.interact_pointer_pos().map(|q| (q, true))
    } else {
        None
    };
    let Some((q, exclude)) = at.filter(|_| pressed.is_some()) else { return };
    if let Some(mid) = other_pin_at(grips, app.session.active_mask, q) {
        let _ = app.run("mask.select", json!({"id": mid}));
        let refine = d.masks.iter().find(|m| m.id == mid).and_then(|m| {
            m.components.iter().rposition(|c| match tool {
                Tool::Object => matches!(c.shape, MaskShape::Object { .. }),
                _ => matches!(c.shape, MaskShape::Sky { .. }),
            })
        });
        match refine {
            Some(k) => {
                if let Some(placing) = app.ui.mask.placing.as_mut() {
                    placing.mask = mid;
                    placing.component = Some(k);
                }
            }
            None => {
                mask_ui::put_down(app);
                app.ui.tool.clear();
            }
        }
        return;
    }
    // without the Object model a click adds no sky (the status line says so); a right-click still
    // takes out what is not sky
    if tool == Tool::SkyPick && !exclude && app.missing_model("object").is_some() {
        return;
    }
    let n = map.norm(q);
    let (command, then) = if tool == Tool::Object { ("mask.objectPoint", Some(("object", "new"))) } else { ("mask.skyPoint", None) };
    // the component the tool was taken up on, not the mask's last of its kind
    let component = app.ui.mask.placing.as_ref().and_then(|p| p.component);
    if let Err(e) = app.run(command, json!({"x": n.x, "y": n.y, "exclude": exclude, "component": component})) {
        app.ai_error(ui.ctx(), e, then);
    }
}

/// Whether to ask for the dragged box `b` now: no request for the Object is on its way,
/// and the box moved more than [`BOX_RESEND`] from the last one asked for.
fn box_due(app: &LightcraftApp, d: &DevelopSettings, map: &CanvasMap, b: [Point; 2]) -> bool {
    let Some(m) = d.masks.iter().find(|m| Some(m.id) == app.session.active_mask) else { return false };
    let held = app.ui.mask.placing.as_ref().and_then(|p| p.component);
    let Some(k) = held.or_else(|| m.components.iter().rposition(|c| matches!(c.shape, MaskShape::Object { .. }))) else { return false };
    let pending = app.session.segmenter.pending_clicks().filter(|q| Some(q.photo) == app.session.active() && (q.mask, q.comp) == (m.id, k));
    if pending.is_some() {
        return false;
    }
    let Some(MaskShape::Object { boxes, .. }) = m.components.get(k).map(|c| &c.shape) else { return false };
    boxes.last().is_none_or(|last| last.iter().zip(b).any(|(a, b)| map.screen(*a).distance(map.screen(b)) > BOX_RESEND))
}

/// The brush in hand: its ring (the mode's colour and glyph), the wheel sizing it, and strokes
/// (Shift+click paints a straight line on from the last stroke).
fn brush(app: &mut LightcraftApp, ui: &mut egui::Ui, resp: &egui::Response, map: &CanvasMap, d: &DevelopSettings) {
    let t = Tokens::get(ui.ctx());
    let p = ui.painter_at(app.canvas_rect.unwrap_or(map.rect));
    // holding ⌥ (Alt) paints with the other mode: Erase while adding or subtracting, Add while erasing
    let (alt, shift) = ui.input(|i| (i.modifiers.alt, i.modifiers.shift));
    let mode = match (app.ui.mask.brush_mode, alt) {
        (BrushMode::Erase, true) => BrushMode::Add,
        (_, true) => BrushMode::Erase,
        (m, false) => m,
    };
    if resp.hovered() {
        let steps = wheel_steps(ui);
        if steps != 0 {
            app.ui.brush_size = (app.ui.brush_size * WHEEL_STEP.powi(steps)).clamp(0.002, 0.5);
        }
    }
    let r = app.ui.brush_size * map.per_long();
    if let Some(h) = resp.hover_pos() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::None);
        let colour = match mode {
            BrushMode::Add => t.overlay_fg,
            BrushMode::Subtract => t.overlay_caution,
            BrushMode::Erase => t.overlay_reject,
        };
        p.circle_stroke(h, r, Stroke::new(1.0, colour));
        p.circle_stroke(h, r * (1.0 - app.ui.brush_feather / 100.0).max(0.05), Stroke::new(1.0, colour.gamma_multiply(0.5)));
        let glyph = Stroke::new(1.0, colour);
        let arm = 3.0;
        match mode {
            BrushMode::Add => {
                p.line_segment([h - vec2(arm, 0.0), h + vec2(arm, 0.0)], glyph);
                p.line_segment([h - vec2(0.0, arm), h + vec2(0.0, arm)], glyph);
            }
            BrushMode::Subtract => {
                p.line_segment([h - vec2(arm, 0.0), h + vec2(arm, 0.0)], glyph);
            }
            BrushMode::Erase => {
                p.line_segment([h - vec2(arm, arm), h + vec2(arm, arm)], glyph);
                p.line_segment([h - vec2(arm, -arm), h + vec2(arm, -arm)], glyph);
            }
        }
    }
    let target = brush_target(app, d);
    if shift
        && resp.clicked()
        && let Some(q) = resp.interact_pointer_pos()
        && let Some(last) = target.and_then(|(_, _, last)| last)
    {
        app.gesture = Some(Gesture::Brush { points: vec![last, map.norm(q)] });
        app.live_stroke = None;
    } else if let Some(q) = resp.interact_pointer_pos()
        && (resp.drag_started() || resp.dragged() || resp.clicked())
    {
        let n = map.norm(q);
        match &mut app.gesture {
            Some(Gesture::Brush { points }) => points.push(n),
            _ => {
                app.gesture = Some(Gesture::Brush { points: vec![n] });
                app.live_stroke = None;
            }
        }
    }
    // the stroke being painted (the render shows it once it's committed), in the overlay's colour
    if let Some(Gesture::Brush { points }) = &app.gesture {
        let stroke = BrushStroke {
            points: points.clone(),
            size: f64::from(app.ui.brush_size),
            feather: f64::from(app.ui.brush_feather),
            flow: f64::from(app.ui.brush_flow),
            auto_mask: app.ui.brush_auto_mask,
            by_stroke: true,
            ..Default::default()
        };
        crate::brush_live::draw(&mut app.live_stroke, &p, p.clip_rect(), &stroke, &map.to_screen(), map.per_long(), app.ui.mask_overlay_color);
    }
    if (resp.drag_stopped() || resp.clicked())
        && let Some(Gesture::Brush { points }) = app.gesture.take()
    {
        app.live_stroke = None;
        stroke(app, ui.ctx(), mode, target.map(|(k, op, _)| (k, op)), &points);
    }
}

/// Wheel steps this frame (up = positive), a line of the platform's wheel each; a touchpad's
/// points add up across frames.
fn wheel_steps(ui: &egui::Ui) -> i32 {
    let line = ui.ctx().options(|o| o.input_options.line_scroll_speed);
    let id = egui::Id::new("maskBrushWheel");
    let delta: f32 = ui.input(|i| {
        i.events
            .iter()
            .map(|e| match e {
                egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Line, delta, .. } => delta.y * line,
                egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta, .. } => delta.y,
                egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Page, delta, .. } => delta.y * line * 10.0,
                _ => 0.0,
            })
            .sum()
    });
    if delta == 0.0 {
        return 0;
    }
    let acc = ui.data_mut(|m| {
        let acc = m.get_temp_mut_or_default::<f32>(id);
        if *acc * delta < 0.0 {
            *acc = 0.0;
        }
        *acc += delta;
        let steps = (*acc / line).trunc();
        *acc -= steps * line;
        steps
    });
    acc as i32
}

/// The brush component a stroke lands in: the chosen component when it is a brush that is on
/// (another chosen shape has none), else the mask's last brush that is on and unnamed; with its op
/// and the last point it painted.
pub(crate) fn brush_target(app: &LightcraftApp, d: &DevelopSettings) -> Option<(usize, MaskOp, Option<Point>)> {
    let m = d.masks.iter().find(|m| Some(m.id) == app.session.active_mask)?;
    let k = match app.ui.mask.chosen_component.filter(|k| *k < m.components.len()) {
        Some(k) => Some(k).filter(|k| m.components[*k].enabled && matches!(m.components[*k].shape, MaskShape::Brush { .. }))?,
        None => m.brush_target()?,
    };
    let c = &m.components[k];
    let MaskShape::Brush { strokes } = &c.shape else { return None };
    Some((k, c.op, strokes.last().and_then(|s| s.points.last()).copied()))
}

/// Paint `points` with `mode`: Add and Subtract paint into the target brush component when its
/// op is the mode's, else into a new brush component with that op, which becomes the chosen one
/// (one undo step with the stroke); a brush taken up on Intersect paints Add as Intersect. Erase
/// erases inside the target, and says so when there is none.
fn stroke(app: &mut LightcraftApp, ctx: &egui::Context, mode: BrushMode, target: Option<(usize, MaskOp)>, points: &[Point]) {
    let op = match mode {
        BrushMode::Erase if target.is_none() => {
            app.toast(ctx, li_i18n::library::t("Choose a brush component to erase from"));
            return;
        }
        BrushMode::Erase => None,
        BrushMode::Add if app.ui.mask.placing.as_ref().is_some_and(|p| p.intersect) => Some(MaskOp::Intersect),
        BrushMode::Add => Some(MaskOp::Add),
        BrushMode::Subtract => Some(MaskOp::Subtract),
    };
    let pts: Vec<[f64; 2]> = points.iter().map(|q| [q.x, q.y]).collect();
    let mut paint = json!({"points": pts, "size": app.ui.brush_size, "feather": app.ui.brush_feather, "flow": app.ui.brush_flow,
                       "erase": mode == BrushMode::Erase, "autoMask": app.ui.brush_auto_mask});
    // a new shape is needed when the target paints the other way, or there is none on a mask
    // that has shapes (an empty mask takes the stroke's own first shape, always an Add); an
    // Intersect brush, which no mode paints, takes Add's strokes
    let empty = crate::panels::masking::last_component(app).is_none();
    let paints = |o: MaskOp, op: MaskOp| o == op || (o, op) == (MaskOp::Intersect, MaskOp::Add);
    let new_shape = op.filter(|op| app.session.active_mask.is_some() && target.map_or(!empty || *op != MaskOp::Add, |(_, o)| !paints(o, *op)));
    let r = match new_shape {
        Some(op) => {
            let label = app.session.layer_label("Brush", app.session.active_mask);
            let r = app.session.begin_interaction(&label).map_err(|e| e.to_string()).and_then(|()| {
                app.run("mask.addComponent", json!({"kind": "brush", "op": op}))?;
                let (_, k) = crate::panels::masking::last_component(app).ok_or("the brush component was not added")?;
                app.ui.mask.chosen_component = Some(k);
                paint["component"] = json!(k);
                app.run("mask.brushStroke", paint)
            });
            // (the stroke's own error is the one said)
            let ended = if r.is_ok() { app.session.end_interaction() } else { app.session.cancel_interaction() };
            r.and_then(|v| ended.map(|()| v).map_err(|e| e.to_string()))
        }
        None => {
            if let Some((k, _)) = target {
                paint["component"] = json!(k);
            }
            app.run("mask.brushStroke", paint)
        }
    };
    if let Err(e) = r {
        app.toast_error(ctx, e);
    }
}

/// Long-edge units → normalized units for x and y.
fn frame_long_norm(map: &CanvasMap) -> (f64, f64) {
    // derive from the mapping: 1 normalized unit in x and y in screen points
    let o = map.screen(Point::new(0.0, 0.0));
    let x = map.screen(Point::new(1.0, 0.0)).distance(o) as f64;
    let y = map.screen(Point::new(0.0, 1.0)).distance(o) as f64;
    let l = x.max(y);
    (l / x.max(1e-9), l / y.max(1e-9))
}

#[cfg(test)]
mod tests {
    use egui::{Event, Modifiers, pos2};

    use super::*;

    #[test]
    fn a_click_is_known_by_its_press_not_its_release() {
        let ctx = egui::Context::default();
        let frame = |events: Vec<Event>| {
            let mut seen = None;
            let mut out = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| seen = last_press(ui, egui::Id::new("canvas")));
            out.textures_delta.clear();
            seen
        };
        let button = |pos, pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        let (press, release) = (pos2(100.0, 100.0), pos2(104.0, 100.0));
        assert_eq!(frame(vec![]), None);
        frame(vec![Event::PointerMoved(press), button(press, true)]);
        assert_eq!(frame(vec![Event::PointerMoved(release), button(release, false)]), Some(press));
        // a tap: both in one frame
        let tap = pos2(300.0, 100.0);
        assert_eq!(frame(vec![Event::PointerMoved(tap), button(tap, true), button(release, false)]), Some(tap));
    }
}
