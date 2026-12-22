//! Number keys set opacity (#352): 1 = 10% … 9 = 90%, 0 = 100%; two digits
//! typed quickly set an exact value (4 then 5 = 45%, 0 then 0 = 0%). With the Brush, Pencil or
//! Eraser they set the brush's Opacity (⇧: Flow); with the Gradient or Paint Bucket their
//! Opacity; with tools that have no opacity of their own (Move, the selection tools, Type…) the
//! selected layers' Opacity (⇧: Fill). Tools whose number is a strength or exposure are left alone.

use egui::{Event, Key};
use photocraft_doc::LayerId;
use serde_json::json;

use crate::PhotocraftApp;
use crate::state::Tool;

/// A second digit within this long of the first makes a two-digit value.
const TWO_DIGITS_MS: f64 = 800.0;

/// The first digit of a possible two-digit value: (digit, ⇧ held, when).
pub type Pending = Option<(u8, bool, f64)>;

/// What a tool's number keys change.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Target {
    /// The shared brush settings' opacity (⇧: flow, when the tool has one).
    Brush {
        flow: bool,
    },
    /// The Gradient / Paint Bucket opacity option.
    ToolOpacity,
    /// The selected layers' opacity (⇧: fill).
    Layer,
    None,
}

fn target(tool: Tool) -> Target {
    match tool {
        Tool::Brush | Tool::Eraser => Target::Brush { flow: true },
        Tool::Pencil => Target::Brush { flow: false },
        Tool::Gradient | Tool::PaintBucket => Target::ToolOpacity,
        // Their options-bar number is a strength, exposure or tolerance, not this opacity.
        t if t.is_brushlike() || t == Tool::MagicEraser => Target::None,
        _ => Target::Layer,
    }
}

fn digit(k: Key) -> Option<u8> {
    Some(match k {
        Key::Num0 => 0,
        Key::Num1 => 1,
        Key::Num2 => 2,
        Key::Num3 => 3,
        Key::Num4 => 4,
        Key::Num5 => 5,
        Key::Num6 => 6,
        Key::Num7 => 7,
        Key::Num8 => 8,
        Key::Num9 => 9,
        _ => return None,
    })
}

/// Consumes this frame's unmodified (or ⇧) digit presses and applies them.
pub fn handle(app: &mut PhotocraftApp, ctx: &egui::Context) {
    let presses: Vec<(u8, bool)> = ctx.input_mut(|i| {
        let mut out = Vec::new();
        i.events.retain(|e| match e {
            // The physical key, so ⇧+digit is still a digit whatever symbol the layout puts there.
            Event::Key { key, physical_key, pressed: true, modifiers, .. } if !modifiers.command && !modifiers.ctrl && !modifiers.alt => {
                match physical_key.and_then(digit).or_else(|| digit(*key)) {
                    Some(d) => {
                        out.push((d, modifiers.shift));
                        false
                    }
                    None => true,
                }
            }
            _ => true,
        });
        out
    });
    let now = crate::gpu_canvas::now_ms();
    for (d, shift) in presses {
        press(app, d, shift, now);
    }
}

/// One digit press at `now` (ms).
pub fn press(app: &mut PhotocraftApp, d: u8, shift: bool, now: f64) {
    let percent = match app.opacity_keys.take() {
        Some((first, s, at)) if s == shift && now - at < TWO_DIGITS_MS && now >= at => f32::from(first * 10 + d),
        _ => {
            app.opacity_keys = Some((d, shift, now));
            if d == 0 { 100.0 } else { f32::from(d) * 10.0 }
        }
    };
    apply(app, percent, shift);
}

fn apply(app: &mut PhotocraftApp, percent: f32, shift: bool) {
    let v = percent / 100.0;
    match (target(app.ui.tool), shift) {
        (Target::Brush { .. }, false) => {
            let _ = app.run("tools.setBrush", json!({ "brush": { "opacity": v } }));
        }
        // The options bar's Flow field starts at 1%.
        (Target::Brush { flow: true }, true) => {
            let _ = app.run("tools.setBrush", json!({ "brush": { "flow": v.max(0.01) } }));
        }
        (Target::ToolOpacity, false) => app.ui.tool_options.fill_opacity = percent,
        (Target::Layer, _) => {
            let Some(st) = app.session.active() else { return };
            // The locked Background has no opacity or fill; the other layers change as one undo step.
            let has_opacity = |id: &LayerId| st.doc.layer(*id).is_some_and(|l| !crate::doc_props_ui::is_background(&st.doc, l));
            let ids: Vec<u64> = st.selected_layers().into_iter().filter(has_opacity).map(|id| id.0).collect();
            let key = if shift { "fill" } else { "opacity" };
            let params = match ids.as_slice() {
                [] => return,
                [id] => json!({ "layer": id, key: v }),
                _ => json!({ "layers": ids, key: v }),
            };
            let _ = app.run("layer.setProps", params);
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(tool: Tool) -> PhotocraftApp {
        let mut app = PhotocraftApp::new(photocraft_engine::Session::new(), Default::default());
        app.run("file.new", json!({"width": 32, "height": 32})).unwrap();
        app.run("layer.new.layer", json!({})).unwrap();
        app.ui.tool = tool;
        app
    }

    fn layer(app: &PhotocraftApp) -> (f32, f32) {
        let st = app.session.active().unwrap();
        let l = st.doc.layer(st.active_layer.unwrap()).unwrap();
        (l.opacity, l.fill_opacity)
    }

    #[test]
    fn digits_set_the_brush_opacity_and_shift_digits_its_flow() {
        let mut a = app(Tool::Brush);
        press(&mut a, 5, false, 0.0);
        assert_eq!(a.session.tools.brush.opacity, 0.5);
        // Two quick digits: an exact value; a slow second digit starts over.
        press(&mut a, 4, false, 1000.0);
        press(&mut a, 5, false, 1300.0);
        assert!((a.session.tools.brush.opacity - 0.45).abs() < 1e-6);
        press(&mut a, 3, false, 5000.0);
        assert!((a.session.tools.brush.opacity - 0.3).abs() < 1e-6);
        press(&mut a, 0, false, 9000.0);
        assert_eq!(a.session.tools.brush.opacity, 1.0, "0 = 100%");
        press(&mut a, 0, false, 9100.0);
        assert_eq!(a.session.tools.brush.opacity, 0.0, "00 = 0%");
        press(&mut a, 2, true, 20000.0);
        assert!((a.session.tools.brush.flow - 0.2).abs() < 1e-6);
        press(&mut a, 0, true, 30000.0);
        assert_eq!(a.session.tools.brush.flow, 1.0);
        press(&mut a, 0, true, 30100.0);
        assert_eq!(a.session.tools.brush.flow, 0.01, "flow keeps its 1% floor");
        assert_eq!(layer(&a), (1.0, 1.0), "the layer is untouched");
        // The Pencil has no flow.
        let mut p = app(Tool::Pencil);
        press(&mut p, 7, true, 0.0);
        assert_eq!(p.session.tools.brush.flow, 1.0);
    }

    #[test]
    fn other_tools_set_the_layer_or_their_own_opacity() {
        let mut a = app(Tool::Move);
        let rev = a.session.active().unwrap().revision;
        press(&mut a, 6, false, 0.0);
        press(&mut a, 3, true, 5000.0);
        assert!((layer(&a).0 - 0.6).abs() < 1e-6 && (layer(&a).1 - 0.3).abs() < 1e-6);
        assert!(a.session.active().unwrap().revision > rev, "a layer change is an edit");
        a.ui.tool = Tool::PaintBucket;
        press(&mut a, 2, false, 9000.0);
        assert_eq!(a.ui.tool_options.fill_opacity, 20.0);
        // Dodge's number is its exposure: nothing changes here.
        a.ui.tool = Tool::Dodge;
        let before = (a.session.tools.brush.clone(), layer(&a), a.ui.tool_options.fill_opacity);
        press(&mut a, 9, false, 20000.0);
        assert_eq!((a.session.tools.brush.clone(), layer(&a), a.ui.tool_options.fill_opacity), before);
        // The locked Background keeps its opacity; no document is a no-op.
        a.ui.tool = Tool::Move;
        let bg = a.session.active().unwrap().doc.layers[0].id;
        a.run("layer.select", json!({"layer": bg.0})).unwrap();
        press(&mut a, 5, false, 30000.0);
        assert_eq!(a.session.active().unwrap().doc.layers[0].opacity, 1.0);
        let mut none = PhotocraftApp::new(photocraft_engine::Session::new(), Default::default());
        press(&mut none, 5, false, 0.0);
    }

    #[test]
    fn layer_digit_keys_set_all_selected_groups_in_one_step() {
        let mut a = app(Tool::Move);
        let background = a.session.active().unwrap().doc.layers[0].id;
        let [first, second, unselected] = [("First", 0.7), ("Second", 0.8), ("Unselected", 0.9)].map(|(name, opacity)| {
            let id = a.run("layer.new.group", json!({"name": name})).unwrap()["layer"].as_u64().unwrap();
            a.run("layer.setProps", json!({"layer": id, "opacity": opacity})).unwrap();
            LayerId(id)
        });
        a.run("layer.select", json!({"layer": first.0})).unwrap();
        for id in [background, second] {
            a.run("layer.select", json!({"layer": id.0, "mode": "add"})).unwrap();
        }
        let values = |a: &PhotocraftApp| {
            let st = a.session.active().unwrap();
            assert!(crate::doc_props_ui::is_background(&st.doc, st.doc.layer(background).unwrap()), "the selected Background stays locked");
            [first, second, unselected, background].map(|id| {
                let l = st.doc.layer(id).unwrap();
                (l.opacity, l.fill_opacity)
            })
        };
        let steps = |a: &PhotocraftApp| a.session.active().unwrap().history.past_len();
        let original = [(0.7, 1.0), (0.8, 1.0), (0.9, 1.0), (1.0, 1.0)];
        assert_eq!(values(&a), original);
        let before = steps(&a);

        press(&mut a, 4, false, 0.0);
        assert_eq!(values(&a), [(0.4, 1.0), (0.4, 1.0), (0.9, 1.0), (1.0, 1.0)], "both selected groups change opacity");
        assert_eq!(steps(&a), before + 1);
        assert!(a.session.undo());
        assert_eq!(values(&a), original, "one Undo restores both opacities");

        press(&mut a, 6, true, 5000.0);
        assert_eq!(values(&a), [(0.7, 0.6), (0.8, 0.6), (0.9, 1.0), (1.0, 1.0)], "Shift changes Fill for both selected groups");
        assert_eq!(steps(&a), before + 1);
        assert!(a.session.undo());
        assert_eq!(values(&a), original, "one Undo restores both Fill values");
    }

    #[test]
    fn number_key_events_reach_the_handler_and_modified_ones_do_not() {
        let mut a = app(Tool::Brush);
        let ctx = egui::Context::default();
        let key = |k: Key, m: egui::Modifiers| Event::Key { key: k, physical_key: Some(k), pressed: true, repeat: false, modifiers: m };
        let input = egui::RawInput { events: vec![key(Key::Num7, egui::Modifiers::NONE), key(Key::Num3, egui::Modifiers::COMMAND)], ..Default::default() };
        let mut out = ctx.run_ui(input, |ui| {
            handle(&mut a, ui.ctx());
            assert_eq!(ui.input(|i| i.events.len()), 1, "⌘3 is left for its shortcut");
        });
        out.textures_delta.clear();
        assert!((a.session.tools.brush.opacity - 0.7).abs() < 1e-6);
    }

    /// Through the whole app: number keys and ⇧[ ⇧] from the canvas (no widget focused).
    #[test]
    fn keys_work_in_the_app() {
        use egui_kittest::Harness;
        let mut h = Harness::builder().with_size(egui::vec2(1200.0, 800.0)).with_max_steps(64).build_eframe(|cc| {
            PhotocraftApp::setup_context(&cc.egui_ctx, Default::default());
            let mut a = app(Tool::Brush);
            a.run("tools.setBrush", json!({"brush": {"hardness": 0.5, "opacity": 1.0, "flow": 1.0}})).unwrap();
            a
        });
        h.run_steps(4);
        let key = |h: &mut Harness<'_, PhotocraftApp>, k: Key, m: egui::Modifiers| {
            h.event(Event::Key { key: k, physical_key: Some(k), pressed: true, repeat: false, modifiers: m });
            h.event(Event::Key { key: k, physical_key: Some(k), pressed: false, repeat: false, modifiers: m });
            h.run_steps(2);
        };
        key(&mut h, Key::Num5, egui::Modifiers::NONE);
        key(&mut h, Key::CloseBracket, egui::Modifiers::SHIFT);
        let b = &h.state().session.tools.brush;
        assert_eq!((b.opacity, b.hardness), (0.5, 0.75));
        key(&mut h, Key::OpenBracket, egui::Modifiers::SHIFT);
        key(&mut h, Key::OpenBracket, egui::Modifiers::SHIFT);
        key(&mut h, Key::OpenBracket, egui::Modifiers::SHIFT);
        assert_eq!(h.state().session.tools.brush.hardness, 0.0, "stops at 0%");
        let size = h.state().session.tools.brush.size;
        key(&mut h, Key::CloseBracket, egui::Modifiers::NONE);
        assert!(h.state().session.tools.brush.size > size, "] still resizes");
    }
}
