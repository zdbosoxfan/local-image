//! What the Compositing toolbar's and the Library/Develop strip's rich tool tips share: their
//! timing, size and shortcut chip. Each app keeps its own tip text and frame.
//!
//! Timing is Photoshop's: a short delay before the first tip, then moving to another button while
//! a tip is still open shows its tip straight away.

use egui::{Color32, FontId, Id, Sense, Stroke, Ui, vec2};

/// Seconds before the first tip opens.
pub const DELAY: f64 = 0.5;
/// A tip counts as still open this long after it was last drawn: moving on to the next tool in
/// that time shows its tip at once.
pub const LINGER: f64 = 0.3;
/// Widest a tip gets.
pub const MAX_WIDTH: f32 = 320.0;
/// Size of the icon slot at the left of a tip.
pub const ICON: f32 = 32.0;

/// Hover memory kept in the context's temp data under the caller's id.
#[derive(Clone, Copy, Default)]
struct Hover {
    /// The button the pointer is on and since when.
    over: Option<(Id, f64)>,
    /// When a tip was last drawn.
    shown: Option<f64>,
}

/// Should the tip of `button` be drawn this frame? `memory` keeps one app's hover state apart from
/// the other's. When the tip is not due yet, a repaint is requested for when it will be.
pub fn due(ctx: &egui::Context, memory: Id, button: Id, hovered: bool) -> bool {
    let now = ctx.input(|i| i.time);
    let mut mem: Hover = ctx.data(|d| d.get_temp(memory)).unwrap_or_default();
    if !hovered {
        if mem.over.is_some_and(|(id, _)| id == button) {
            mem.over = None;
            ctx.data_mut(|d| d.insert_temp(memory, mem));
        }
        return false;
    }
    let since = match mem.over {
        Some((id, t0)) if id == button => t0,
        _ => {
            mem.over = Some((button, now));
            now
        }
    };
    let due = mem.shown.is_some_and(|last| now - last < LINGER) || now - since >= DELAY;
    if due {
        mem.shown = Some(now);
    } else {
        ctx.request_repaint_after(std::time::Duration::from_secs_f64((DELAY - (now - since)).max(0.01)));
    }
    ctx.data_mut(|d| d.insert_temp(memory, mem));
    due
}

/// Drop the hover memory: tips are off, a button is held or a popup is open.
pub fn forget(ctx: &egui::Context, memory: Id) {
    ctx.data_mut(|d| d.remove::<Hover>(memory));
}

/// The shortcut chip beside a tip's title: a small rounded key cap.
pub fn chip(ui: &mut Ui, key: &str, font: FontId, text: Color32, fill: Color32, border: Color32) {
    let galley = ui.painter().layout_no_wrap(key.to_string(), font, text);
    let size = (galley.size() + vec2(10.0, 4.0)).max(vec2(20.0, 18.0));
    let (r, _) = ui.allocate_exact_size(size, Sense::hover());
    ui.painter().rect_filled(r, 4.0, fill);
    ui.painter().rect_stroke(r, 4.0, Stroke::new(1.0, border), egui::StrokeKind::Inside);
    ui.painter().galley(r.center() - galley.size() / 2.0, galley, text);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Run one frame at `time` seconds.
    fn frame(ctx: &egui::Context, time: f64, mut f: impl FnMut(&egui::Context)) {
        ctx.run_ui(egui::RawInput { time: Some(time), ..Default::default() }, |ui| f(ui.ctx())).textures_delta.clear();
    }

    /// One frame at `time` seconds: is the tip of `button` due?
    fn at(ctx: &egui::Context, time: f64, button: &str, hovered: bool) -> bool {
        let mut shown = false;
        frame(ctx, time, |ctx| shown = due(ctx, Id::new("tips"), Id::new(button), hovered));
        shown
    }

    #[test]
    fn the_first_tip_waits_for_the_delay() {
        let ctx = egui::Context::default();
        assert!(!at(&ctx, 1.0, "brush", true));
        assert!(!at(&ctx, 1.0 + DELAY - 0.1, "brush", true));
        assert!(at(&ctx, 1.0 + DELAY, "brush", true));
    }

    #[test]
    fn the_next_tool_shows_at_once_while_a_tip_lingers() {
        let ctx = egui::Context::default();
        at(&ctx, 1.0, "brush", true);
        assert!(at(&ctx, 1.0 + DELAY, "brush", true));
        assert!(at(&ctx, 1.0 + DELAY + LINGER / 2.0, "eraser", true), "moved on within the linger time");
        assert!(!at(&ctx, 5.0, "lasso", true), "the last tip closed long ago: wait again");
    }

    #[test]
    fn leaving_restarts_the_delay() {
        let ctx = egui::Context::default();
        at(&ctx, 1.0, "brush", true);
        assert!(!at(&ctx, 1.2, "brush", false));
        assert!(!at(&ctx, 1.0 + DELAY, "brush", true), "the pointer left: the delay starts again");
    }

    #[test]
    fn forgetting_ends_the_linger() {
        let ctx = egui::Context::default();
        at(&ctx, 1.0, "brush", true);
        assert!(at(&ctx, 1.0 + DELAY, "brush", true));
        frame(&ctx, 1.0 + DELAY, |ctx| forget(ctx, Id::new("tips")));
        assert!(!at(&ctx, 1.0 + DELAY + LINGER / 2.0, "eraser", true));
    }
}
