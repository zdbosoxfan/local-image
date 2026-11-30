//! Shared slider geometry, continuous gradient painting and pointer/keyboard interaction.
//! Domain formatting, reset policy and numeric-edit ownership remain in UI adapters.

use egui::{Color32, Rect, Response, Sense, Stroke, Ui, pos2, vec2};

use crate::theme::Tokens;
use crate::widget_style as m;

/// Slider range and quantization, independent of Develop control specifications.
#[derive(Clone, Copy, Debug)]
pub struct Scale {
    pub min: f64,
    pub max: f64,
    pub step: Option<f64>,
}

impl Scale {
    fn span(self) -> f64 {
        (self.max - self.min).max(1e-9)
    }

    pub fn fraction(self, value: f64) -> f32 {
        ((value - self.min) / self.span()).clamp(0.0, 1.0) as f32
    }

    pub fn position(self, track: Rect, value: f64) -> f32 {
        track.left() + self.fraction(value) * track.width()
    }

    fn value_at(self, track: Rect, x: f32) -> f64 {
        self.min + ((x - track.left()) / track.width().max(f32::EPSILON)).clamp(0.0, 1.0) as f64 * self.span()
    }

    fn quantize(self, value: f64) -> f64 {
        let value = if let Some(step) = self.step {
            let step = step.max(1e-9);
            (value / step).round() * step
        } else {
            value
        };
        value.clamp(self.min, self.max)
    }

    /// A keyboard nudge is a whole number of steps, roughly 1/200 of the range.
    /// Adapters may override the unit (e.g. white-balance temperature uses 50 K).
    pub fn nudged(self, value: f64, steps: f64, unit: Option<f64>) -> f64 {
        let step = self.step.unwrap_or(self.span() / 200.0).max(1e-9);
        let unit = unit.unwrap_or_else(|| (self.span() / 200.0 / step).round().max(1.0) * step);
        self.quantize(value + unit * steps)
    }
}

#[derive(Clone, Copy)]
pub struct Interaction<'a> {
    pub scale: Scale,
    pub fine_factor: Option<f64>,
    pub epsilon: f64,
    pub hover_nudge: Option<Rect>,
    /// Next value for a wheel or arrow-key nudge of signed whole steps from the current value.
    /// Without it a step is `scale.nudged` with the default unit.
    pub nudge: Option<&'a dyn Fn(f64, f64) -> f64>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct InteractionOut {
    pub value: Option<f64>,
    pub drag_started: bool,
    pub drag_stopped: bool,
    /// A pointer gesture owns the value and goes on next frame. It can start before egui
    /// counts a drag (a track press, or travel past the dead zone but under egui's threshold).
    pub dragging: bool,
}

/// A press within this distance of the thumb centre grabs it instead of jumping the value.
const GRAB_RADIUS: f32 = 8.0;
/// Pointer travel before a press on the thumb becomes a drag. The drag starts at the zone's
/// edge, so a drag from the thumb moves the value by its travel less this distance.
pub const DRAG_DEAD_ZONE: f32 = 4.0;
/// Wheel travel in points that makes one step; a line-unit event counts this much per line.
const WHEEL_NOTCH: f32 = 40.0;

/// One primary-button press on a slider, carried in egui temp memory until release.
#[derive(Clone, Copy)]
struct Gesture {
    press_x: f32,
    /// The value follows the pointer: the press left the dead zone or landed off the thumb.
    live: bool,
    /// Unclamped, so a drag past an end and back returns to where it left.
    anchor_value: f64,
    anchor_x: f32,
    last_x: f32,
    fine: bool,
    /// The pass that last carried it. One that missed a pass lost its widget mid-press.
    pass: u64,
}

impl Gesture {
    fn at(&self, x: f32, per_point: f64) -> f64 {
        self.anchor_value + f64::from(x - self.anchor_x) * per_point
    }
}

fn propose(out: &mut InteractionOut, config: &Interaction, value: f64, continuous: f64) {
    let next = config.scale.quantize(continuous);
    if (next - value).abs() > config.epsilon {
        out.value = Some(next);
    }
}

/// Shared pointer, wheel and hover-key engine. Call only when editing is admissible.
///
/// A press on the thumb never changes the value: after a dead zone the value moves by the
/// pointer's travel from the press. A press elsewhere on the track jumps there and drags on
/// from it. Shift (with `fine_factor`) scales travel; toggling it mid-drag re-anchors at the
/// current pointer and value, so nothing jumps. The wheel edits only a hovered slider that has
/// keyboard focus, so scrolling the panel never edits values.
pub fn interact(ui: &Ui, response: &Response, track: Rect, value: f64, config: Interaction<'_>) -> InteractionOut {
    let mut out = InteractionOut::default();
    if !ui.is_enabled() || !ui.memory(|m| m.is_above_modal_layer(ui.layer_id())) {
        return out;
    }
    let scale = config.scale;
    let id = response.id.with("continuous-value");
    let per_point = scale.span() / f64::from(track.width().max(f32::EPSILON));
    let gain = |fine: bool| if fine { config.fine_factor.unwrap_or(1.0) } else { 1.0 };
    let nudged = |steps: f64| config.nudge.map_or_else(|| scale.nudged(value, steps, None), |nudge| nudge(value, steps));
    let fine = config.fine_factor.is_some() && ui.input(|i| i.modifiers.shift);
    let pressed = response.is_pointer_button_down_on();
    let pointer = response.interact_pointer_pos();
    let thumb_x = scale.position(track, value);
    let pass = ui.ctx().cumulative_pass_nr();
    // An orphan's start went to a layout that is gone, so it ends without reporting a stop.
    let mut gesture = ui.data(|d| d.get_temp::<Gesture>(id)).filter(|g| g.pass + 1 >= pass);
    if pressed && ui.input(|i| i.pointer.primary_pressed()) {
        let x = ui.input(|i| i.pointer.press_origin()).or(pointer).map_or(thumb_x, |p| p.x);
        let mut press = Gesture { press_x: x, live: false, anchor_value: value, anchor_x: x, last_x: x, fine, pass };
        if (x - thumb_x).abs() > GRAB_RADIUS {
            press.live = true;
            press.anchor_value = scale.value_at(track, x);
            out.drag_started = true;
        }
        gesture = Some(press);
    }
    if let Some(mut g) = gesture {
        // egui ends a drag it was told to stop (undo, selection) while the button is still held.
        let cancelled = pressed && response.drag_stopped();
        if let Some(x) = pointer.map(|p| p.x).filter(|_| !cancelled) {
            if !g.live && (x - g.press_x).abs() > DRAG_DEAD_ZONE {
                // From the zone's edge, so the value leaves its press value smoothly.
                g.live = true;
                g.anchor_value = value;
                g.anchor_x = g.press_x + DRAG_DEAD_ZONE.copysign(x - g.press_x);
                g.last_x = g.anchor_x;
                g.fine = fine;
                out.drag_started = true;
            }
            if g.live {
                if fine != g.fine {
                    g.anchor_value = g.at(g.last_x, per_point * gain(g.fine)).clamp(scale.min, scale.max);
                    g.anchor_x = g.last_x;
                    g.fine = fine;
                }
                g.last_x = x;
                propose(&mut out, &config, value, g.at(x, per_point * gain(g.fine)));
            }
        }
        if !pressed || cancelled {
            out.drag_stopped = g.live;
            ui.data_mut(|d| d.remove::<Gesture>(id));
        } else {
            out.dragging = g.live;
            g.pass = pass;
            ui.data_mut(|d| d.insert_temp(id, g));
        }
    } else if response.clicked()
        && let Some(pointer) = pointer
        && (pointer.x - thumb_x).abs() > GRAB_RADIUS
    {
        // Pressed and released within one frame.
        propose(&mut out, &config, value, scale.value_at(track, pointer.x));
        out.drag_started = true;
        out.drag_stopped = true;
    }
    if gesture.is_none() && response.has_focus() && response.hovered() {
        let notches = wheel_notches(ui, response.id.with("wheel"));
        if notches != 0.0 {
            let next = nudged(notches);
            if (next - value).abs() > config.epsilon {
                out.value = Some(next);
                out.drag_started = true;
                out.drag_stopped = true;
            }
        }
    }
    if out.value.is_none() && !ui.ctx().egui_wants_keyboard_input() && config.hover_nudge.is_some_and(|row| ui.rect_contains_pointer(row)) {
        let (up, down, shift) = ui.input_mut(|i| {
            let shift = i.modifiers.shift;
            let modifiers = if shift { egui::Modifiers::SHIFT } else { egui::Modifiers::NONE };
            (i.consume_key(modifiers, egui::Key::ArrowUp), i.consume_key(modifiers, egui::Key::ArrowDown), shift)
        });
        if up || down {
            let next = nudged(if up { 1.0 } else { -1.0 } * if shift { 5.0 } else { 1.0 });
            if (next - value).abs() > config.epsilon {
                out.value = Some(next);
                out.drag_started = true;
                out.drag_stopped = true;
            }
        }
    }
    out
}

/// Whole wheel steps this frame, swallowing the scroll so the panel under the slider stays put.
/// An event of a notch or more is one step, so a wheel click never counts twice or not at all;
/// smaller touchpad deltas add up across frames.
fn wheel_notches(ui: &Ui, id: egui::Id) -> f64 {
    let mut carry = ui.data(|d| d.get_temp::<f32>(id)).unwrap_or(0.0);
    let mut notches = 0.0;
    ui.input_mut(|i| {
        for event in &i.events {
            let egui::Event::MouseWheel { unit, delta, modifiers, .. } = event else { continue };
            if modifiers.command || modifiers.ctrl {
                continue;
            }
            let delta = if delta.y != 0.0 { delta.y } else { delta.x };
            let delta = if *unit == egui::MouseWheelUnit::Point { delta } else { delta * WHEEL_NOTCH };
            if delta.abs() >= WHEEL_NOTCH {
                carry = 0.0;
                notches += f64::from(delta.signum());
            } else {
                carry += delta;
                if carry.abs() >= WHEEL_NOTCH {
                    notches += f64::from(carry.signum());
                    carry = 0.0;
                }
            }
        }
        i.smooth_scroll_delta = egui::Vec2::ZERO;
    });
    ui.data_mut(|d| d.insert_temp(id, carry));
    notches
}

/// One mesh for every stop interval, preserving exact colors at each stop. Compared with
/// sampled rectangle bands this eliminates quantization in position and overlapping edges.
pub fn gradient_mesh(track: Rect, colors: &[Color32]) -> egui::Mesh {
    let mut mesh = egui::Mesh::default();
    let intervals = colors.len().saturating_sub(1);
    if intervals == 0 {
        return mesh;
    }
    for (index, colors) in colors.windows(2).enumerate() {
        let left = track.left() + track.width() * index as f32 / intervals as f32;
        let right = track.left() + track.width() * (index + 1) as f32 / intervals as f32;
        let rect = Rect::from_min_max(pos2(left, track.top()), pos2(right, track.bottom()));
        let base = mesh.vertices.len() as u32;
        mesh.colored_vertex(rect.left_top(), colors[0]);
        mesh.colored_vertex(rect.right_top(), colors[1]);
        mesh.colored_vertex(rect.right_bottom(), colors[1]);
        mesh.colored_vertex(rect.left_bottom(), colors[0]);
        mesh.add_triangle(base, base + 1, base + 2);
        mesh.add_triangle(base, base + 2, base + 3);
    }
    mesh
}

fn paint_gradient(ui: &Ui, track: Rect, colors: Option<&[Color32]>) -> bool {
    if let Some(colors) = colors.filter(|colors| colors.len() >= 2) {
        ui.painter().add(gradient_mesh(track, colors));
        true
    } else {
        false
    }
}

/// Inherited hollow-thumb profile, with all palette roles supplied by theme tokens.
#[derive(Clone, Copy)]
pub struct HollowStyle {
    pub track: Color32,
    pub background: Color32,
    pub thumb: Color32,
    pub thumb_hover: Color32,
    pub disabled: Color32,
}

pub fn paint_hollow(ui: &Ui, track: Rect, colors: Option<&[Color32]>, thumb_x: f32, enabled: bool, hovered: bool, style: HollowStyle) {
    let y = track.center().y;
    let gradient = Rect::from_center_size(track.center(), vec2(track.width(), m::SLIDER_HOLLOW_GRADIENT_HEIGHT));
    if !paint_gradient(ui, gradient, colors) {
        ui.painter().rect_filled(
            Rect::from_center_size(track.center(), vec2(track.width(), m::SLIDER_HOLLOW_TRACK_HEIGHT)),
            m::SLIDER_HOLLOW_TRACK_RADIUS,
            style.track,
        );
    }
    let ring = m::SLIDER_HOLLOW_RADIUS;
    let thumb = pos2(thumb_x, y);
    let painter = ui.painter();
    painter.rect_filled(Rect::from_center_size(thumb, vec2(ring * 2.0 + m::SLIDER_HOLLOW_GAP_EXTRA, m::SLIDER_HOLLOW_GAP_HEIGHT)), 0.0, style.background);
    let color = if !enabled {
        style.disabled
    } else if hovered {
        style.thumb_hover
    } else {
        style.thumb
    };
    painter.circle_filled(thumb, ring, style.background);
    painter.circle_stroke(thumb, ring, Stroke::new(m::SLIDER_THUMB_STROKE, color));
}

/// Editor thin slider profile. Callers supply label metadata through their labelled row.
pub fn editor(ui: &mut Ui, value: &mut f32, scale: Scale, colors: Option<&[Color32]>) -> Response {
    let tokens = Tokens::get(ui.ctx());
    let palette = tokens.slider_colors();
    let width = ui.available_width().max(m::SLIDER_EDITOR_MIN_WIDTH);
    let (rect, mut response) = ui.allocate_exact_size(vec2(width, m::SLIDER_EDITOR_HEIGHT), Sense::click_and_drag());
    let track = Rect::from_center_size(
        rect.center(),
        vec2(rect.width() - m::SLIDER_EDITOR_TRACK_INSET, if colors.is_some() { m::SLIDER_EDITOR_GRADIENT_HEIGHT } else { m::SLIDER_EDITOR_TRACK_HEIGHT }),
    );
    let result = interact(
        ui,
        &response,
        track,
        f64::from(*value),
        Interaction { scale, fine_factor: None, epsilon: f64::from(f32::EPSILON), hover_nudge: None, nudge: None },
    );
    if let Some(next) = result.value
        && (next - f64::from(*value)).abs() > f64::from(f32::EPSILON)
    {
        *value = next as f32;
        response.mark_changed();
    }
    // Hosts commit on `drag_stopped() || (changed() && !dragged())`, so egui's drag must span
    // every frame the gesture moves the value, or a gesture commits more than once.
    response.flags.set(egui::response::Flags::DRAGGED, response.dragged() || result.dragging);
    response.flags.set(egui::response::Flags::DRAG_STOPPED, response.drag_stopped() || result.drag_stopped);
    let thumb = pos2(scale.position(track, f64::from(*value)), rect.center().y);
    let painter = ui.painter();
    if !paint_gradient(ui, track, colors) {
        painter.rect_filled(track, m::SLIDER_EDITOR_TRACK_RADIUS, tokens.field_border);
        painter.rect_filled(
            Rect::from_min_max(track.min, pos2(thumb.x, track.max.y)),
            m::SLIDER_EDITOR_TRACK_RADIUS,
            if tokens.bevel { tokens.accent } else { tokens.text_dim },
        );
    }
    if tokens.bevel {
        let knob = Rect::from_center_size(thumb, m::SLIDER_CLASSIC_KNOB_SIZE);
        crate::widgets::surface(ui, knob, tokens.card, true);
    } else {
        let radius = if tokens.pro { m::SLIDER_PRO_KNOB_RADIUS } else { m::SLIDER_STUDIO_KNOB_RADIUS };
        painter.circle_filled(thumb + m::SLIDER_KNOB_SHADOW_OFFSET, radius + m::SLIDER_KNOB_SHADOW_GROWTH, palette.knob_shadow);
        painter.circle_filled(thumb, radius, palette.knob);
        if tokens.pro {
            painter.circle_stroke(thumb, radius, Stroke::new(m::STROKE, palette.knob_border));
        }
        if response.hovered() || response.dragged() {
            painter.circle_stroke(thumb, m::SLIDER_KNOB_HOVER_RADIUS, Stroke::new(m::SLIDER_KNOB_HOVER_STROKE, tokens.accent_soft));
        }
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::Pos2;

    fn frame(ctx: &egui::Context, events: Vec<egui::Event>, value: &mut f64, fine: bool, enabled: bool) -> (Rect, InteractionOut) {
        frame_focused(ctx, events, value, fine, enabled, false)
    }

    fn frame_focused(ctx: &egui::Context, events: Vec<egui::Event>, value: &mut f64, fine: bool, enabled: bool, focus: bool) -> (Rect, InteractionOut) {
        let mut events = events;
        events.insert(0, egui::Event::ModifiersChanged(if fine { egui::Modifiers::SHIFT } else { egui::Modifiers::NONE }));
        let mut track = Rect::NOTHING;
        let mut result = InteractionOut::default();
        let mut output =
            ctx.run_ui(egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(250.0, 100.0))), events, ..Default::default() }, |ui| {
                ui.add_enabled_ui(enabled, |ui| {
                    let (rect, response) = ui.allocate_exact_size(vec2(200.0, 18.0), Sense::click_and_drag());
                    if focus {
                        response.request_focus();
                    }
                    track = rect;
                    result = interact(
                        ui,
                        &response,
                        track,
                        *value,
                        Interaction {
                            scale: Scale { min: 0.0, max: 100.0, step: Some(1.0) },
                            fine_factor: Some(0.1),
                            epsilon: 1e-12,
                            hover_nudge: Some(track),
                            nudge: None,
                        },
                    );
                    if let Some(next) = result.value {
                        *value = next;
                    }
                });
            });
        output.textures_delta.clear();
        (track, result)
    }

    fn button(pos: egui::Pos2, pressed: bool, fine: bool) -> egui::Event {
        egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: if fine { egui::Modifiers::SHIFT } else { egui::Modifiers::NONE },
        }
    }

    #[test]
    fn slider_pointer_drag_clamps_and_commits_release() {
        let ctx = egui::Context::default();
        let mut value = 50.0;
        let (track, _) = frame(&ctx, vec![], &mut value, false, true);
        let origin = track.center();
        frame(&ctx, vec![egui::Event::PointerMoved(origin), button(origin, true, false)], &mut value, false, true);
        let (_, moved) = frame(&ctx, vec![egui::Event::PointerMoved(track.right_center() + vec2(40.0, 0.0))], &mut value, false, true);
        assert!(moved.drag_started);
        assert_eq!(value, 100.0);
        let end = track.left_center() - vec2(20.0, 0.0);
        let (_, released) = frame(&ctx, vec![egui::Event::PointerMoved(end), button(end, false, false)], &mut value, false, true);
        assert!(released.drag_stopped);
        assert_eq!(value, 0.0, "release must retain the last pointer motion");
    }

    #[test]
    fn slider_shift_drag_retains_substep_motion_and_disabled_is_inert() {
        let ctx = egui::Context::default();
        let mut value = 50.0;
        let (track, _) = frame(&ctx, vec![], &mut value, true, true);
        let origin = track.center();
        frame(&ctx, vec![egui::Event::PointerMoved(origin), button(origin, true, true)], &mut value, true, true);
        for pixels in 8..=20 {
            frame(&ctx, vec![egui::Event::PointerMoved(origin + vec2(pixels as f32, 0.0))], &mut value, true, true);
        }
        assert_eq!(value, 51.0, "fine motion must accumulate instead of sticking after rounding each delta");
        frame(&ctx, vec![button(origin + vec2(20.0, 0.0), false, true)], &mut value, true, true);
        frame(&ctx, vec![egui::Event::PointerMoved(origin), button(origin, true, false)], &mut value, false, false);
        let (_, disabled) = frame(&ctx, vec![egui::Event::PointerMoved(track.right_center())], &mut value, false, false);
        assert!(disabled.value.is_none());
        assert_eq!(value, 51.0);
    }

    fn wheel(lines: f32) -> egui::Event {
        egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Line, delta: vec2(0.0, lines), phase: egui::TouchPhase::Move, modifiers: egui::Modifiers::NONE }
    }

    #[test]
    fn slider_press_on_thumb_keeps_value_and_drags_relative() {
        let ctx = egui::Context::default();
        let mut value = 50.0;
        let (track, _) = frame(&ctx, vec![], &mut value, false, true);
        let grab = track.center() + vec2(5.0, 0.0);
        let (_, press) = frame(&ctx, vec![egui::Event::PointerMoved(grab), button(grab, true, false)], &mut value, false, true);
        let (_, release) = frame(&ctx, vec![button(grab, false, false)], &mut value, false, true);
        assert!(press.value.is_none() && release.value.is_none() && !press.drag_started && !release.drag_stopped);
        assert_eq!(value, 50.0, "a press on the thumb must not jump the value");

        let nudge = grab + vec2(3.0, 0.0);
        frame(&ctx, vec![egui::Event::PointerMoved(grab), button(grab, true, false)], &mut value, false, true);
        let (_, moved) = frame(&ctx, vec![egui::Event::PointerMoved(nudge)], &mut value, false, true);
        frame(&ctx, vec![button(nudge, false, false)], &mut value, false, true);
        assert!(!moved.drag_started);
        assert_eq!(value, 50.0, "3 px stays inside the dead zone");

        frame(&ctx, vec![egui::Event::PointerMoved(grab), button(grab, true, false)], &mut value, false, true);
        let (_, dragged) = frame(&ctx, vec![egui::Event::PointerMoved(grab + vec2(10.0, 0.0))], &mut value, false, true);
        assert!(dragged.drag_started);
        assert_eq!(value, 53.0, "6 px past the dead zone on a 200 px track over 0..100");
        let (_, released) = frame(&ctx, vec![button(grab + vec2(10.0, 0.0), false, false)], &mut value, false, true);
        assert!(released.drag_stopped);
    }

    #[test]
    fn slider_press_on_bare_track_jumps_there() {
        let ctx = egui::Context::default();
        let mut value = 50.0;
        let (track, _) = frame(&ctx, vec![], &mut value, false, true);
        let at = track.left_center() + vec2(20.0, 0.0);
        let (_, press) = frame(&ctx, vec![egui::Event::PointerMoved(at), button(at, true, false)], &mut value, false, true);
        assert!(press.drag_started);
        assert_eq!(value, 10.0);
        frame(&ctx, vec![egui::Event::PointerMoved(at + vec2(4.0, 0.0))], &mut value, false, true);
        assert_eq!(value, 12.0, "a track press drags on from where it jumped");
        let (_, release) = frame(&ctx, vec![button(at + vec2(4.0, 0.0), false, false)], &mut value, false, true);
        assert!(release.drag_stopped);
    }

    #[test]
    fn slider_hidden_mid_press_does_not_stop_on_return() {
        // pc-ui-egui ORs `drag_stopped` into the editor's DRAG_STOPPED and commits on it, so a
        // stop without a start on screen is a spurious history step.
        let ctx = egui::Context::default();
        let mut value = 50.0;
        let (track, _) = frame(&ctx, vec![], &mut value, false, true);
        let at = track.left_center() + vec2(20.0, 0.0);
        let (_, press) = frame(&ctx, vec![egui::Event::PointerMoved(at), button(at, true, false)], &mut value, false, true);
        assert!(press.drag_started);
        let mut hidden = ctx.run_ui(egui::RawInput { events: vec![button(at, false, false)], ..Default::default() }, |_| {});
        hidden.textures_delta.clear();
        let (_, back) = frame(&ctx, vec![], &mut value, false, true);
        assert!(!back.drag_stopped && back.value.is_none() && !back.dragging, "a gesture orphaned while hidden must not report a stop");
    }

    #[test]
    fn slider_shift_toggle_mid_drag_rebases_without_jump() {
        let ctx = egui::Context::default();
        let mut value = 50.0;
        let (track, _) = frame(&ctx, vec![], &mut value, false, true);
        let origin = track.center();
        frame(&ctx, vec![egui::Event::PointerMoved(origin), button(origin, true, false)], &mut value, false, true);
        let x = origin + vec2(30.0, 0.0);
        frame(&ctx, vec![egui::Event::PointerMoved(x)], &mut value, false, true);
        assert_eq!(value, 63.0);
        let (_, shift_down) = frame(&ctx, vec![], &mut value, true, true);
        assert!(shift_down.value.is_none(), "pressing Shift must not move the value");
        let x = x + vec2(20.0, 0.0);
        frame(&ctx, vec![egui::Event::PointerMoved(x)], &mut value, true, true);
        assert_eq!(value, 64.0, "20 px at a tenth of the gain");
        let (_, shift_up) = frame(&ctx, vec![], &mut value, false, true);
        assert!(shift_up.value.is_none(), "releasing Shift must not move the value");
        frame(&ctx, vec![egui::Event::PointerMoved(x + vec2(2.0, 0.0))], &mut value, false, true);
        assert_eq!(value, 65.0);
        frame(&ctx, vec![button(x + vec2(2.0, 0.0), false, false)], &mut value, false, true);
    }

    #[test]
    fn slider_wheel_edits_only_a_focused_hovered_slider() {
        let ctx = egui::Context::default();
        let mut value = 50.0;
        let (track, _) = frame(&ctx, vec![], &mut value, false, true);
        let (_, unfocused) = frame(&ctx, vec![egui::Event::PointerMoved(track.center()), wheel(1.0)], &mut value, false, true);
        assert!(unfocused.value.is_none());
        assert_eq!(value, 50.0, "scrolling over an unfocused slider must not edit it");
        frame_focused(&ctx, vec![egui::Event::PointerMoved(track.center() + vec2(0.0, 60.0))], &mut value, false, true, true);
        frame_focused(&ctx, vec![wheel(1.0)], &mut value, false, true, true);
        assert_eq!(value, 50.0, "a focused slider ignores the wheel when the pointer is elsewhere");
        frame_focused(&ctx, vec![egui::Event::PointerMoved(track.center())], &mut value, false, true, true);
        let (_, stepped) = frame_focused(&ctx, vec![wheel(1.0)], &mut value, false, true, true);
        assert!(stepped.drag_started && stepped.drag_stopped);
        assert_eq!(value, 51.0, "one wheel notch is one step");
        frame_focused(&ctx, vec![wheel(-3.0)], &mut value, false, true, true);
        assert_eq!(value, 50.0, "one event of several lines is still one step");
    }

    #[test]
    fn editor_slider_changes_value_only_inside_an_egui_drag_or_click() {
        // pc-ui-egui commits on `drag_stopped() || (changed() && !dragged())` (adjust_editors.rs Edit::of,
        // adjust_ui.rs); a change before egui decides on a drag (6 px) is an extra history step mid-gesture.
        let ctx = egui::Context::default();
        let run = |events: Vec<egui::Event>, value: &mut f32| {
            let mut seen = (Rect::NOTHING, false, false);
            let mut output =
                ctx.run_ui(egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(250.0, 100.0))), events, ..Default::default() }, |ui| {
                    let r = editor(ui, value, Scale { min: 0.0, max: 100.0, step: None }, None);
                    seen = (r.rect, r.changed(), r.dragged());
                });
            output.textures_delta.clear();
            seen
        };
        let mut value = 50.0_f32;
        let (rect, _, _) = run(vec![], &mut value);
        let thumb = rect.center();
        run(vec![egui::Event::PointerMoved(thumb), button(thumb, true, false)], &mut value);
        let (_, changed, dragged) = run(vec![egui::Event::PointerMoved(thumb + vec2(5.0, 0.0))], &mut value);
        assert!(!changed || dragged, "5 px from the thumb: value changed while egui reports no drag");
        run(vec![button(thumb + vec2(5.0, 0.0), false, false)], &mut value);

        let at = rect.left_center() + vec2(30.0, 0.0);
        let (_, changed, dragged) = run(vec![egui::Event::PointerMoved(at), button(at, true, false)], &mut value);
        assert!(!changed || dragged, "track press: value jumped on the press frame while egui reports no drag");
    }

    #[test]
    fn slider_scale_matches_develop_quantization_and_nudges() {
        for (min, max, step, unit) in [(-5.0, 5.0, 0.01, None), (-100.0, 100.0, 1.0, None), (2000.0, 50000.0, 1.0, Some(50.0))] {
            let scale = Scale { min, max, step: Some(step) };
            for value in [min, (min + max) / 2.0, max] {
                for steps in [-5.0, -1.0, 1.0, 5.0] {
                    let inherited_unit = unit.unwrap_or_else(|| ((max - min) / 200.0 / step).round().max(1.0) * step);
                    let inherited = (((value + inherited_unit * steps) / step).round() * step).clamp(min, max);
                    assert_eq!(scale.nudged(value, steps, unit), inherited);
                }
            }
        }
        let fixed = Scale { min: 7.0, max: 7.0, step: None };
        assert_eq!(fixed.fraction(7.0), 0.0);
        assert_eq!(fixed.value_at(Rect::ZERO, 0.0), 7.0);
    }

    #[test]
    fn slider_gradient_improves_sample_error_and_reduces_primitives() {
        let track = Rect::from_min_size(Pos2::ZERO, vec2(200.0, 3.0));
        let mesh = gradient_mesh(track, &[Color32::BLACK, Color32::WHITE]);
        assert_eq!(mesh.vertices.len(), 4);
        assert_eq!(mesh.indices.len(), 6);
        let mut inherited_max = 0.0_f32;
        let mut shared_max = 0.0_f32;
        for index in 0..=96 {
            let fraction = index as f32 / 96.0;
            let ideal = 255.0 * fraction;
            let sampled = (((fraction * 48.0).floor().min(47.0) / 48.0) * 255.0).round();
            let shared = f32::from(mesh.vertices[0].color.r()) * (1.0 - fraction) + f32::from(mesh.vertices[1].color.r()) * fraction;
            inherited_max = inherited_max.max((sampled - ideal).abs());
            shared_max = shared_max.max((shared - ideal).abs());
        }
        assert_eq!(inherited_max, 5.0);
        assert_eq!(shared_max, 0.0);
        println!(
            "gradient: 97 edge/midpoint samples, maximum grayscale channel error {inherited_max} -> {shared_max}; Library gradient primitives 48 rectangles -> 1 mesh (2 triangles for two stops)"
        );
        for count in 2..=8 {
            let colors: Vec<_> = (0..count).map(|index| Color32::from_rgb(index as u8 * 30, 0, 0)).collect();
            let mesh = gradient_mesh(track, &colors);
            assert_eq!(mesh.indices.len(), (count - 1) * 6);
            for (index, pair) in colors.windows(2).enumerate() {
                assert_eq!(mesh.vertices[index * 4].color, pair[0]);
                assert_eq!(mesh.vertices[index * 4 + 1].color, pair[1]);
            }
        }
    }
}
