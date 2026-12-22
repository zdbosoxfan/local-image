//! Headless tests of the Masking and Remove tools on the photo: overlay keys, pins, spot editing.

use std::time::Duration;

use lightcraft_develop::MaskShape;
use serde_json::json;

use crate::headless::Headless;
use crate::state::{RightPanel, SpotOverlay};
use crate::{LightcraftApp, Services};

pub(crate) const T: Duration = Duration::from_secs(20);
pub(crate) const SETTLE: Duration = Duration::from_secs(120);

pub(crate) fn detail(panel: &str) -> Headless {
    let services = Services { png: None, ..Default::default() };
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), services);
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("engine.execute", json!({"command": panel}), T);
    assert_eq!(r["ok"], true, "{r}");
    h
}

/// The Masking panel's two steps: New Mask, then `kind` from the Add Shape menu.
pub(crate) fn add_shape(h: &mut Headless, kind: &str) {
    click_new_mask(h);
    pick_shape(h, kind);
}

pub(crate) fn click_new_mask(h: &mut Headless) {
    let r = h.request("ui.clickWidget", json!({"id": "button:maskNew:empty"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
}

/// `kind` from the chosen mask's Add Shape menu.
pub(crate) fn pick_shape(h: &mut Headless, kind: &str) {
    for id in ["dropdown:maskAddShape".to_string(), format!("maskNew:{kind}")] {
        let r = h.request("ui.clickWidget", json!({"id": id}), T);
        assert_eq!(r["ok"], true, "{id}: {r}");
        h.step();
    }
}

pub(crate) fn exec(h: &mut Headless, command: &str, params: serde_json::Value) -> serde_json::Value {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
    r["result"].clone()
}

fn pointer(h: &mut Headless, events: serde_json::Value) {
    let r = h.request("ui.pointer", json!({"events": events}), T);
    assert_eq!(r["ok"], true, "{r}");
}

pub(crate) fn develop(h: &Headless) -> lightcraft_develop::DevelopSettings {
    let id = h.app.session.active().expect("active photo");
    (*h.app.session.develop_of(id).unwrap_or_default()).clone()
}

#[test]
fn mask_overlay_keys_and_pins() {
    use lightcraft_pipeline::{MaskView, Overlay};
    let mut h = detail("panel.masking");
    assert_eq!(h.app.ui.right, RightPanel::Masking);
    exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.3, 0.4], "rx": 0.1, "ry": 0.1}));
    exec(&mut h, "mask.add", json!({"kind": "linear", "start": [0.7, 0.2], "end": [0.7, 0.6]}));
    assert_eq!(h.app.session.active_mask, Some(2));
    // the loupe asks the renderer for the selected mask's overlay
    let d = develop(&h);
    let o = crate::panels::detail::view_overlay(&h.app, &d);
    assert_eq!(o, Overlay::Mask { id: 2, view: MaskView::Color, color: [230, 30, 40], opacity: 50 });
    // O toggles it, Shift+O cycles the colour (and leaves the crop overlay alone)
    h.request("ui.key", json!({"key": "o"}), T);
    assert!(!h.app.ui.mask_overlay);
    assert_eq!(crate::panels::detail::view_overlay(&h.app, &d), Overlay::None);
    h.request("ui.key", json!({"key": "o"}), T);
    let crop = h.app.ui.crop_overlay;
    let colour = h.app.ui.mask_overlay_color;
    h.request("ui.key", json!({"key": "o", "shift": true}), T);
    assert_ne!(h.app.ui.mask_overlay_color, colour, "the next overlay colour");
    assert_eq!(h.app.ui.mask_overlay_mode, "color", "the mode stays");
    assert_eq!(h.app.ui.crop_overlay, crop);
    exec(&mut h, "view.maskOverlayMode", json!({"mode": "whiteOnBlack"}));
    exec(&mut h, "view.maskOverlayColor", json!({"color": "#2870f0", "opacity": 80}));
    assert_eq!((h.app.ui.mask_overlay_color, h.app.ui.mask_overlay_opacity), ([0x28, 0x70, 0xf0], 80.0));
    let r = h.request("engine.execute", json!({"command": "view.maskOverlayMode", "params": {"mode": "nope"}}), T);
    assert_eq!(r["ok"], false, "{r}");
    // clicking another mask's pin selects that mask
    pointer(&mut h, json!([{"kind": "down", "x": 0.3, "y": 0.4}, {"kind": "up", "x": 0.3, "y": 0.4}]));
    assert_eq!(h.app.session.active_mask, Some(1));
    // dragging a pin moves its component (one undo step)
    pointer(
        &mut h,
        json!([{"kind": "down", "x": 0.3, "y": 0.4}, {"kind": "drag", "x": 0.35, "y": 0.45}, {"kind": "drag", "x": 0.5, "y": 0.6}, {"kind": "up", "x": 0.5, "y": 0.6}]),
    );
    let MaskShape::Radial { center, .. } = develop(&h).masks[0].components[0].shape.clone() else { panic!("radial") };
    assert!((center.x - 0.5).abs() < 0.02 && (center.y - 0.6).abs() < 0.02, "{center:?}");
    // dragging the linear gradient's pin (a non-selected mask) selects and moves it
    pointer(
        &mut h,
        json!([{"kind": "down", "x": 0.7, "y": 0.4}, {"kind": "drag", "x": 0.72, "y": 0.4}, {"kind": "drag", "x": 0.8, "y": 0.4}, {"kind": "up", "x": 0.8, "y": 0.4}]),
    );
    assert_eq!(h.app.session.active_mask, Some(2));
    let MaskShape::Linear { start, end } = develop(&h).masks[1].components[0].shape.clone() else { panic!("linear") };
    assert!((start.x - 0.8).abs() < 0.02 && (end.x - 0.8).abs() < 0.02 && (start.y - 0.2).abs() < 0.02, "{start:?} {end:?}");
    // hidden pins can't be grabbed
    exec(&mut h, "view.maskPins", json!({"show": false}));
    pointer(&mut h, json!([{"kind": "down", "x": 0.5, "y": 0.6}, {"kind": "up", "x": 0.5, "y": 0.6}]));
    assert_eq!(h.app.session.active_mask, Some(2));
    h.settle(SETTLE);
}

/// Show Pins draws a pin for an Object mask (at its first click) and a Describe mask (on what its
/// segmentation found). Clicking one selects its mask; dragging it leaves the mask and the History
/// alone, since neither can be moved.
#[test]
fn object_and_describe_masks_show_pins_that_select_but_do_not_move() {
    use lightcraft_develop::SegMask;
    use lightcraft_geom::Point;
    let mut h = detail("panel.masking");
    // a 16 × 16 segmentation found in columns 2..=5, rows 10..=13: centred on (0.25, 0.75)
    let blob: Vec<f32> = (0..16 * 16).map(|i| if (2..=5).contains(&(i % 16)) && (10..=13).contains(&(i / 16)) { 8.0 } else { -8.0 }).collect();
    let seg = SegMask::from_logits(16, &blob);
    let object =
        MaskShape::Object { hint: vec![Point::new(0.6, 0.5)], exclude: vec![], boxes: vec![], seg: Some(seg.clone()), detail: vec![], edge: 0.0 };
    let prompt = MaskShape::Prompt { text: "the boat".into(), seg: Some(seg), detail: vec![], edge: 0.0 };
    exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.5, 0.5], "rx": 0.1, "ry": 0.1}));
    exec(&mut h, "mask.update", json!({"id": 1, "shape": object}));
    exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.5, 0.5], "rx": 0.1, "ry": 0.1}));
    exec(&mut h, "mask.update", json!({"id": 2, "shape": prompt}));
    assert_eq!(h.app.session.active_mask, Some(2));
    h.settle(SETTLE);
    let pin_at = |h: &Headless, id: &str| h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| r.center());
    let (Some(object_pin), Some(prompt_pin)) = (pin_at(&h, "maskPin:1:0"), pin_at(&h, "maskPin:2:0")) else {
        panic!("both masks have a pin: {:?}", h.app.widgets.iter().filter(|(w, _)| w.starts_with("maskPin:")).collect::<Vec<_>>())
    };
    // the Describe pin sits on what was found, left of and below the Object's
    assert!(prompt_pin.x < object_pin.x && prompt_pin.y > object_pin.y, "{object_pin:?} {prompt_pin:?}");
    // clicking a pin selects its mask
    pointer(&mut h, json!([{"kind": "down", "x": 0.6, "y": 0.5}, {"kind": "up", "x": 0.6, "y": 0.5}]));
    assert_eq!(h.app.session.active_mask, Some(1));
    pointer(&mut h, json!([{"kind": "down", "x": 0.25, "y": 0.75}, {"kind": "up", "x": 0.25, "y": 0.75}]));
    assert_eq!(h.app.session.active_mask, Some(2));
    // dragging one changes nothing and adds no History step
    let id = h.app.session.active().expect("active photo");
    let before = h.app.session.catalog.photo(id).expect("photo").clone();
    pointer(
        &mut h,
        json!([{"kind": "down", "x": 0.6, "y": 0.5}, {"kind": "drag", "x": 0.65, "y": 0.55}, {"kind": "drag", "x": 0.8, "y": 0.7}, {"kind": "up", "x": 0.8, "y": 0.7}]),
    );
    assert_eq!(h.app.session.active_mask, Some(1), "the press still selects the mask");
    let after = h.app.session.catalog.photo(id).expect("photo").clone();
    assert_eq!((after.develop.clone(), after.history.len()), (before.develop.clone(), before.history.len()));
    h.settle(SETTLE);
}

/// With the Object tool on, a click on another mask's pin selects that mask instead of adding an
/// Object click to the selected one. The tool stays on for an Object mask (its clicks refine it)
/// and goes off for a mask with no Object selection to refine (upstream LightCraft 7174891939).
#[test]
fn the_object_tool_selects_the_mask_whose_pin_is_clicked() {
    use lightcraft_geom::Point;
    let mut h = detail("panel.masking");
    // no Object model here: a stray Object click would offer the download or show an error
    let dir = std::env::temp_dir().join(format!("lc-ui-pin-object-{}", std::process::id()));
    h.app.session.quick_seg_dir = Some(dir.clone());
    let object = |at: Point| MaskShape::Object { hint: vec![at], exclude: vec![], boxes: vec![], seg: None, detail: vec![], edge: 0.0 };
    let radial = json!({"kind": "radial", "center": [0.5, 0.5], "rx": 0.1, "ry": 0.1});
    exec(&mut h, "mask.add", radial.clone());
    exec(&mut h, "mask.update", json!({"id": 1, "shape": object(Point::new(0.6, 0.5))}));
    exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.2, 0.8], "rx": 0.05, "ry": 0.05}));
    exec(&mut h, "mask.add", radial);
    exec(&mut h, "mask.update", json!({"id": 3, "shape": object(Point::new(0.3, 0.3))}));
    assert_eq!(h.app.session.active_mask, Some(3));
    h.app.ui.mask_pins = true;
    h.app.ui.tool = "object".into();
    h.settle(SETTLE);
    let toast = h.app.ui.toast.as_ref().map(|t| t.0.clone());
    let before = develop(&h).masks;
    // the Object mask's pin: it is selected, its clicks and the selected mask's stay as they were
    pointer(&mut h, json!([{"kind": "down", "x": 0.6, "y": 0.5}, {"kind": "up", "x": 0.6, "y": 0.5}]));
    h.settle(SETTLE);
    assert_eq!(h.app.session.active_mask, Some(1), "the pinned mask is selected");
    assert_eq!(develop(&h).masks, before, "no Object click was added to any mask");
    assert_eq!(h.app.ui.dialog, None, "no Object click was tried");
    assert_eq!(h.app.ui.toast.as_ref().map(|t| t.0.clone()).filter(|t| Some(t) != toast.as_ref()), None, "no error");
    assert_eq!(h.app.ui.tool, "object", "the tool stays on to refine the Object mask");
    // the Radial mask's pin: selected, and the Object tool goes off (nothing for it to refine)
    pointer(&mut h, json!([{"kind": "down", "x": 0.2, "y": 0.8}, {"kind": "up", "x": 0.2, "y": 0.8}]));
    h.settle(SETTLE);
    assert_eq!(h.app.session.active_mask, Some(2));
    assert_eq!(develop(&h).masks, before);
    assert_eq!(h.app.ui.tool, "", "the Object tool is off");
    assert_eq!(h.app.ui.dialog, None);
}

#[test]
fn brush_strokes_carry_auto_mask() {
    let mut h = detail("panel.masking");
    let r = h.request("ui.set", json!({"brushAutoMask": true}), T);
    assert_eq!(r["ok"], true, "{r}");
    exec(&mut h, "tool.brush", json!({}));
    assert_eq!(h.app.ui.tool, "brush");
    pointer(
        &mut h,
        json!([{"kind": "down", "x": 0.3, "y": 0.5}, {"kind": "drag", "x": 0.4, "y": 0.5}, {"kind": "drag", "x": 0.5, "y": 0.5}, {"kind": "up", "x": 0.5, "y": 0.5}]),
    );
    let d = develop(&h);
    let MaskShape::Brush { strokes } = &d.masks[0].components[0].shape else { panic!("brush") };
    assert!(strokes[0].auto_mask && strokes[0].points.len() >= 2, "{strokes:?}");
    assert!(!strokes[0].erase);
    // holding ⌥ paints an erase stroke without switching the brush to Erase
    let r = h.request(
        "ui.pointer",
        json!({"events": [{"kind": "down", "x": 0.35, "y": 0.5}, {"kind": "drag", "x": 0.45, "y": 0.5}, {"kind": "up", "x": 0.45, "y": 0.5}], "alt": true}),
        T,
    );
    assert_eq!(r["ok"], true, "{r}");
    let d = develop(&h);
    let MaskShape::Brush { strokes } = &d.masks[0].components[0].shape else { panic!("brush") };
    assert_eq!(strokes.len(), 2, "{strokes:?}");
    assert!(strokes[1].erase, "⌥ erases");
    assert_ne!(h.app.ui.mask.brush_mode, crate::mask_ui::BrushMode::Erase, "the brush mode is unchanged");
    h.settle(SETTLE);
}

#[test]
fn remove_spots_by_pointer_and_keyboard() {
    let mut h = detail("panel.remove");
    assert_eq!(h.app.ui.right, RightPanel::Remove);
    let spots = |h: &Headless| develop(h).spots;
    // Clone keeps editable spots (Remove and Heal produce shared local patches).
    // Paint a spot with the brush's size/feather/opacity and select it.
    let r = h.request("ui.set", json!({"tool": "clone", "removeFeather": 30.0, "removeOpacity": 80.0}), T);
    assert_eq!(r["ok"], true, "{r}");
    pointer(&mut h, json!([{"kind": "down", "x": 0.3, "y": 0.6}, {"kind": "up", "x": 0.3, "y": 0.6}]));
    assert_eq!(spots(&h).len(), 1);
    assert_eq!((spots(&h)[0].feather, spots(&h)[0].opacity), (30.0, 80.0));
    assert_eq!(h.app.session.active_spot, Some(0));
    // [ / ] resize the selected spot, Shift+[ / Shift+] feather it
    let s0 = spots(&h)[0].size;
    h.request("ui.key", json!({"key": "]"}), T);
    assert!(spots(&h)[0].size > s0 * 1.1, "{} vs {s0}", spots(&h)[0].size);
    h.request("ui.key", json!({"key": "["}), T);
    h.request("ui.key", json!({"key": "["}), T);
    assert!(spots(&h)[0].size < s0 * 0.9);
    h.request("ui.key", json!({"key": "[", "shift": true}), T);
    assert_eq!(spots(&h)[0].feather, 20.0);
    h.request("ui.key", json!({"key": "]", "shift": true}), T);
    assert_eq!(spots(&h)[0].feather, 30.0);
    // / picks another source (and leaves the filmstrip alone)
    let (src, film) = (spots(&h)[0].source_offset, h.app.ui.filmstrip);
    h.request("ui.key", json!({"key": "/"}), T);
    assert_ne!(spots(&h)[0].source_offset, src);
    assert_eq!(h.app.ui.filmstrip, film);
    // a second spot elsewhere; clicking the first one's pin selects it
    pointer(&mut h, json!([{"kind": "down", "x": 0.7, "y": 0.3}, {"kind": "up", "x": 0.7, "y": 0.3}]));
    assert_eq!((spots(&h).len(), h.app.session.active_spot), (2, Some(1)));
    pointer(&mut h, json!([{"kind": "down", "x": 0.3, "y": 0.6}, {"kind": "up", "x": 0.3, "y": 0.6}]));
    assert_eq!((spots(&h).len(), h.app.session.active_spot), (2, Some(0)));
    // drag its target: it moves, its source offset stays
    let src = spots(&h)[0].source_offset;
    pointer(
        &mut h,
        json!([{"kind": "down", "x": 0.3, "y": 0.6}, {"kind": "drag", "x": 0.32, "y": 0.6}, {"kind": "drag", "x": 0.4, "y": 0.6}, {"kind": "up", "x": 0.4, "y": 0.6}]),
    );
    let sp = spots(&h)[0].clone();
    assert!((sp.points[0].x - 0.4).abs() < 0.01 && (sp.points[0].y - 0.6).abs() < 0.01, "{:?}", sp.points);
    assert_eq!(sp.source_offset, src);
    // drag its source to a fixed place
    let o = sp.source_offset.unwrap();
    let (sx, sy) = (sp.points[0].x + o.x, sp.points[0].y + o.y);
    pointer(
        &mut h,
        json!([{"kind": "down", "x": sx, "y": sy}, {"kind": "drag", "x": sx + 0.01, "y": sy}, {"kind": "drag", "x": 0.5, "y": 0.8}, {"kind": "up", "x": 0.5, "y": 0.8}]),
    );
    let sp = spots(&h)[0].clone();
    let o = sp.source_offset.unwrap();
    assert!((sp.points[0].x + o.x - 0.5).abs() < 0.01 && (sp.points[0].y + o.y - 0.8).abs() < 0.01, "{o:?}");
    // ⌫ deletes the selected spot, not the photo
    let photos = h.app.session.visible_cloned().len();
    h.request("ui.key", json!({"key": "delete"}), T);
    assert_eq!((spots(&h).len(), h.app.session.active_spot), (1, None));
    assert_eq!(h.app.session.visible_cloned().len(), photos);
    h.request("ui.key", json!({"key": "delete"}), T);
    assert_eq!(spots(&h).len(), 1, "nothing selected: nothing deleted");
    h.settle(SETTLE);
}

#[test]
fn delete_in_masking_removes_the_selected_mask_and_never_the_photo() {
    let mut h = detail("panel.masking");
    exec(&mut h, "mask.add", json!({"kind": "radial"}));
    assert!(h.app.session.active_mask.is_some());
    h.request("ui.key", json!({"key": "delete"}), T);
    assert!(develop(&h).masks.is_empty());
    assert_eq!(h.app.session.active_mask, None);
    h.request("ui.key", json!({"key": "delete"}), T);
    assert_eq!(h.app.ui.dialog, None, "no mask selected: no photo delete prompt");
}

#[test]
fn h_toggles_remove_overlay_when_panel_active() {
    let mut h = detail("panel.remove");
    assert_eq!(h.app.ui.right, RightPanel::Remove);
    assert_eq!(h.app.ui.remove_overlay, SpotOverlay::Auto, "first H opens Remove with overlay Auto");
    // H again: Never
    exec(&mut h, "panel.remove", json!({}));
    assert_eq!(h.app.ui.remove_overlay, SpotOverlay::Never);
    assert_eq!(h.app.ui.right, RightPanel::Remove, "panel stays open");
    // H again: Auto (restored)
    exec(&mut h, "panel.remove", json!({}));
    assert_eq!(h.app.ui.remove_overlay, SpotOverlay::Auto);
    assert_eq!(h.app.ui.right, RightPanel::Remove);
    // choose Always via the setting
    let r = h.request("ui.set", json!({"removeOverlay": "always"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(h.app.ui.remove_overlay, SpotOverlay::Always);
    // H -> Never (remembers Always)
    exec(&mut h, "panel.remove", json!({}));
    assert_eq!(h.app.ui.remove_overlay, SpotOverlay::Never);
    // H -> Always
    exec(&mut h, "panel.remove", json!({}));
    assert_eq!(h.app.ui.remove_overlay, SpotOverlay::Always);
    h.settle(SETTLE);
}

/// Masks list: double-click renames in place, the hover eye hides a mask, the overlay colour
/// cycles through the swatches.
#[test]
fn mask_list_rename_hide_and_overlay_colour() {
    let mut h = detail("panel.masking");
    exec(&mut h, "mask.add", json!({"kind": "linear"}));
    exec(&mut h, "mask.add", json!({"kind": "radial"}));
    h.settle(SETTLE);
    let first = develop(&h).masks[0].id;
    let r = h.request("ui.clickWidget", json!({"id": format!("mask:{first}"), "count": 2}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(Duration::from_secs(5));
    assert_eq!(h.app.ui.renaming_mask.as_ref().map(|r| r.0), Some(first), "double-click starts renaming");
    h.request("ui.key", json!({"key": "A", "cmd": true}), T);
    h.request("ui.text", json!({"text": "Sky"}), T);
    h.request("ui.key", json!({"key": "Enter"}), T);
    h.settle(Duration::from_secs(5));
    assert!(h.app.ui.renaming_mask.is_none());
    assert_eq!(develop(&h).masks[0].name, "Sky");
    // hover the row, then click its eye
    let r = h.request("ui.hoverWidget", json!({"id": format!("mask:{first}")}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(Duration::from_secs(5));
    let r = h.request("ui.clickWidget", json!({"id": format!("maskVisible:{first}")}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(!develop(&h).masks[0].visible);
    // overlay colour: no params = next swatch
    let before = h.app.ui.mask_overlay_color;
    exec(&mut h, "view.maskOverlayColor", json!({}));
    let all = crate::panels::masking::OVERLAY_COLORS;
    let i = all.iter().position(|c| *c == before).unwrap();
    assert_eq!(h.app.ui.mask_overlay_color, all[(i + 1) % all.len()]);
}

#[test]
fn command_drag_straightens_in_crop() {
    let mut h = detail("panel.crop");
    let tool = h.app.ui.tool.clone();
    let before = develop(&h).crop.geometry.angle;
    let r = h.request(
        "ui.pointer",
        json!({"events": [{"kind": "down", "x": 0.3, "y": 0.5}, {"kind": "drag", "x": 0.45, "y": 0.51}, {"kind": "drag", "x": 0.6, "y": 0.53}, {"kind": "up", "x": 0.6, "y": 0.53}], "cmd": true}),
        T,
    );
    assert_eq!(r["ok"], true, "{r}");
    let angle = develop(&h).crop.geometry.angle;
    assert!(angle != before && (1.0..15.0).contains(&angle.abs()), "a slightly tilted line straightens: {angle}");
    assert_eq!(h.app.ui.tool, tool, "the crop tool stays active");
    assert!(h.app.gesture.is_none());
    h.settle(SETTLE);
}

#[test]
fn double_click_in_crop_box_applies_the_crop() {
    let mut h = detail("panel.crop");
    h.settle(SETTLE);
    assert_eq!(h.app.ui.right, crate::state::RightPanel::Crop);
    let c = h.app.image_rect.expect("image on screen").center();
    let r = h.request("ui.click", json!({"x": c.x, "y": c.y, "count": 2}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(h.app.ui.right, crate::state::RightPanel::Edit, "double-click leaves the crop tool");
}

#[test]
fn option_digit_toggles_keyword_from_set() {
    let mut h = detail("panel.keywords");
    exec(&mut h, "photo.setMeta", json!({"addKeywords": ["alpha"]}));
    exec(&mut h, "photo.setMeta", json!({"removeKeywords": ["alpha"]}));
    let has = |h: &Headless| develop_photo_keywords(h).iter().any(|k| k == "alpha");
    assert!(!has(&h));
    let r = h.request("ui.key", json!({"key": "1", "alt": true}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(has(&h), "⌥1 adds the first recent keyword");
    let r = h.request("ui.clickWidget", json!({"id": "kwSet:1"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(!has(&h), "its button removes it again");
    h.settle(SETTLE);
}

fn develop_photo_keywords(h: &Headless) -> Vec<String> {
    let id = h.app.session.active().expect("active photo");
    h.app.session.catalog.photo(id).unwrap().meta.keywords.clone()
}

#[test]
fn smart_album_rule_editor_creates_and_edits() {
    let mut h = detail("panel.edit");
    exec(&mut h, "dialog.smartAlbum", json!({"name": "Keepers"}));
    // the editor starts with Rating ≥ 3; "+" adds a second rule
    let r = h.request("ui.clickWidget", json!({"id": "button:ruleAdd-rules-0"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let Some(crate::state::Dialog::SmartRules { rules, .. }) = &mut h.app.ui.dialog else { panic!("no rule editor") };
    assert_eq!(rules.rules.len(), 2);
    rules.rules[1] = serde_json::from_value(json!({"field": "flag", "op": "isNot", "value": "reject"})).unwrap();
    let r = h.request("ui.dialog.confirm", json!({}), T);
    assert_eq!(r["ok"], true, "{r}");
    let a = h.app.session.catalog.albums().find(|a| a.name == "Keepers").expect("album").clone();
    let n = h.app.session.catalog.photos().filter(|p| !p.deleted && p.rating >= 3 && p.flag != lightcraft_catalog::Flag::Reject).count();
    assert_eq!(h.app.session.catalog.album_count(a.id), n);
    // edit: back to one rule
    exec(&mut h, "dialog.smartAlbum", json!({"id": a.id.0}));
    let r = h.request("ui.clickWidget", json!({"id": "button:ruleRemove-rules-1"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("ui.dialog.confirm", json!({}), T);
    assert_eq!(r["ok"], true, "{r}");
    let n3 = h.app.session.catalog.photos().filter(|p| !p.deleted && p.rating >= 3).count();
    assert_eq!(h.app.session.catalog.album_count(a.id), n3);
    h.settle(SETTLE);
}

#[test]
fn g_toggles_grids_and_shift_g_starts_guided_upright() {
    let mut h = detail("panel.edit");
    let key = |h: &mut Headless, shift: bool| {
        let r = h.request("ui.key", json!({"key": "g", "shift": shift}), T);
        assert_eq!(r["ok"], true, "{r}");
    };
    key(&mut h, false);
    assert_eq!(h.app.ui.view, crate::state::ViewMode::PhotoGrid);
    key(&mut h, false);
    assert_eq!(h.app.ui.view, crate::state::ViewMode::SquareGrid);
    key(&mut h, false);
    assert_eq!(h.app.ui.view, crate::state::ViewMode::PhotoGrid);
    key(&mut h, true);
    assert_eq!((h.app.ui.view, h.app.ui.right, h.app.ui.tool.as_str()), (crate::state::ViewMode::Detail, RightPanel::Crop, "guidedUpright"));
    assert_eq!(develop(&h).geometry.upright, lightcraft_develop::Upright::Guided);
    h.settle(SETTLE);
}

#[test]
fn luminance_range_controls_and_map() {
    let mut h = detail("panel.masking");
    exec(&mut h, "mask.add", json!({"kind": "luminanceRange", "lo": 0.6, "hi": 1.0}));
    h.settle(SETTLE);
    let lum = |h: &Headless| match &develop(h).masks[0].components[0].shape {
        MaskShape::LuminanceRange { lo, hi, lo_feather, .. } => (*lo, *hi, *lo_feather),
        s => panic!("{s:?}"),
    };
    let undo0 = h.app.session.undo.len();
    // drag the high handle from the right end to 80 %
    let r = h.request("ui.dragWidget", json!({"id": "lumRange:0", "fx": 1.0, "fy": 0.5, "dx": -48.0}), T);
    assert_eq!(r["ok"], true, "{r}");
    let (lo, hi, _) = lum(&h);
    assert_eq!(lo, 0.6, "the nearer handle moves");
    assert!(hi < 0.9 && hi > 0.6, "{hi}");
    assert_eq!(h.app.session.undo.len(), undo0 + 1, "one undo step per drag");
    // Show Luminance Map: black-and-white overlay, and back
    let r = h.request("ui.clickWidget", json!({"id": "check:lumMap0"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.app.ui.mask_overlay && h.app.ui.mask_overlay_mode == "colorOnBw");
    let r = h.request("ui.clickWidget", json!({"id": "check:lumMap0"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_ne!(h.app.ui.mask_overlay_mode, "colorOnBw");
    h.settle(SETTLE);
}

#[test]
fn b_adds_to_quick_collection_in_the_grid_and_k_brushes_in_edit() {
    let mut h = detail("panel.edit");
    // in Develop K is the masking brush
    let r = h.request("ui.key", json!({"key": "k"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(h.app.ui.tool, "brush");
    assert!(h.app.session.catalog.quick_collection().is_none());
    // in the grid it adds the selection to the Quick Collection
    exec(&mut h, "view.photoGrid", json!({}));
    let r = h.request("ui.key", json!({"key": "b"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let q = h.app.session.catalog.quick_collection().expect("quick collection");
    assert_eq!(h.app.session.catalog.album_count(q), 1);
    h.settle(SETTLE);
}

#[test]
fn local_folder_tree_expands_and_browses() {
    let base = std::env::temp_dir().join(format!("lc-ui-tree-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(base.join("Trip/Day 1")).unwrap();
    std::fs::create_dir_all(base.join(".hidden")).unwrap();
    let mut h = detail("panel.edit");
    exec(&mut h, "view.leftPanel", json!({"show": true}));
    h.hide_home_above(&base);
    exec(&mut h, "local.addRoot", json!({"path": base.to_string_lossy()}));
    exec(&mut h, "library.browse", json!({"path": base.to_string_lossy()}));
    h.settle(SETTLE);
    let base_s = base.to_string_lossy().to_string();
    let r = h.request("ui.clickWidget", json!({"id": format!("folderToggle:{base_s}")}), T);
    assert_eq!(r["ok"], true, "{r}");
    let trip = base.join("Trip").to_string_lossy().to_string();
    // the folder listing can land a few frames later on a loaded machine (FreeBSD CI): wait for the row
    let row = format!("source:local:{trip}");
    h.step_until(SETTLE, |h| h.app.widgets.iter().any(|(w, _)| *w == row));
    let r = h.request("ui.clickWidget", json!({"id": format!("source:local:{trip}")}), T);
    assert_eq!(r["ok"], true, "the subfolder is listed: {r}");
    assert_eq!(h.app.session.browse.as_ref().map(|b| b.path.clone()), Some(trip.clone()), "clicking it browses it");
    let hidden = base.join(".hidden").to_string_lossy().to_string();
    let r = h.request("ui.clickWidget", json!({"id": format!("source:local:{hidden}")}), T);
    assert_ne!(r["ok"], true, "hidden folders are not listed");
    let _ = std::fs::remove_dir_all(&base);
    h.settle(SETTLE);
}

#[test]
fn slideshow_advances_pauses_and_ends() {
    let mut h = detail("panel.edit");
    let first = h.app.session.active();
    exec(&mut h, "view.slideshow", json!({"interval": 0.5}));
    assert!(h.app.ui.fullscreen && h.app.ui.slideshow.is_some());
    // simulated time runs with the frames
    let mut moved = false;
    for _ in 0..200 {
        h.step();
        if h.app.session.active() != first {
            moved = true;
            break;
        }
    }
    assert!(moved, "the next photo comes up");
    // Space pauses: nothing moves
    let r = h.request("ui.key", json!({"key": "space"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.app.ui.slideshow.is_some_and(|s| s.2), "paused");
    let held = h.app.session.active();
    for _ in 0..120 {
        h.step();
    }
    assert_eq!(h.app.session.active(), held);
    // Esc ends it
    let r = h.request("ui.key", json!({"key": "escape"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(!h.app.ui.fullscreen && h.app.ui.slideshow.is_none());
    h.settle(SETTLE);
}

#[test]
fn geometry_slider_drag_marks_the_grid() {
    let mut h = detail("panel.crop");
    let spec = lightcraft_develop::controls::find("geometry.vertical").unwrap();
    let start = crate::widgets::SliderOut { value: None, drag_started: true, drag_stopped: false, reset: false };
    crate::panels::edit::apply_slider_out(&mut h.app, spec, start, |_, _| Ok(serde_json::Value::Null));
    assert_eq!(h.app.ui.dragging_control.as_deref(), Some("geometry.vertical"));
    h.step();
    let stop = crate::widgets::SliderOut { value: None, drag_started: false, drag_stopped: true, reset: false };
    crate::panels::edit::apply_slider_out(&mut h.app, spec, stop, |_, _| Ok(serde_json::Value::Null));
    assert!(h.app.ui.dragging_control.is_none());
    h.settle(SETTLE);
}

#[test]
fn edit_in_external_editor_opens_the_copy() {
    let dir = std::env::temp_dir().join(format!("lc-ui-ext-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let opened: std::sync::Arc<std::sync::Mutex<Vec<(String, String)>>> = Default::default();
    let o = opened.clone();
    let services = Services {
        png: None,
        open_with: Some(Box::new(move |path: &str, app: &str| {
            o.lock().unwrap().push((path.to_string(), app.to_string()));
            Ok(())
        })),
        ..Default::default()
    };
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo().with_fs(), services);
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    h.app.ui.settings.external_editor = "PhotoCraft".into();
    let r = h.request("engine.execute", json!({"command": "photo.editInExternal", "params": {"dir": dir.to_string_lossy()}}), T);
    assert_eq!(r["ok"], true, "{r}");
    let calls = opened.lock().unwrap().clone();
    assert_eq!(calls.len(), 1);
    assert!(calls[0].0.ends_with("-Edit.tif") && std::path::Path::new(&calls[0].0).exists(), "{calls:?}");
    assert_eq!(calls[0].1, "PhotoCraft");
    let _ = std::fs::remove_dir_all(&dir);
    h.settle(SETTLE);
}

/// A control client can't choose the program Edit In starts: `app` may only name the configured
/// editor again or ask for Local Image's own, and `ui.set` doesn't change the setting.
#[test]
fn edit_in_starts_only_the_editor_set_in_settings() {
    let dir = std::env::temp_dir().join(format!("lc-ui-app-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let opened: std::sync::Arc<std::sync::Mutex<Vec<String>>> = Default::default();
    let o = opened.clone();
    let services = Services {
        open_with: Some(Box::new(move |_: &str, app: &str| {
            o.lock().unwrap().push(app.to_string());
            Ok(())
        })),
        ..Default::default()
    };
    let app = LightcraftApp::new(lightcraft_engine::Session::with_demo().with_fs(), services);
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    h.app.ui.settings.external_editor = "Other Editor".into();
    let demo = h.app.session.active().unwrap();
    let edit_in = |h: &mut Headless, app: serde_json::Value| {
        exec(h, "library.select", json!({"ids": [demo.0]}));
        h.request("engine.execute", json!({"command": "photo.editInExternal", "params": {"dir": dir.to_string_lossy(), "app": app}}), T)
    };

    let n = h.app.session.catalog.len();
    for other in [json!("/bin/sh"), json!("cmd.exe"), json!(crate::SYSTEM_DEFAULT_APP), json!(42)] {
        let r = edit_in(&mut h, other.clone());
        assert_eq!(r["ok"], false, "{other}: {r}");
    }
    assert_eq!(h.app.session.catalog.len(), n, "a refused Edit In makes no copy");
    assert!(opened.lock().unwrap().is_empty(), "a program the client named was started");

    for (name, starts) in [(" Other Editor ", "Other Editor"), ("Local Image", "Local Image")] {
        let r = edit_in(&mut h, json!(name));
        assert_eq!(r["ok"], true, "{name:?}: {r}");
        assert_eq!(opened.lock().unwrap().last().map(String::as_str), Some(starts));
    }

    let r = h.request("ui.set", json!({"settings": {"externalEditor": "/bin/sh"}}), T);
    assert_eq!(r["ok"], false, "{r}");
    assert_eq!(h.app.ui.settings.external_editor, "Other Editor");
    for settings in [json!({"filmNames": false}), json!({"externalEditor": "Other Editor"})] {
        let r = h.request("ui.set", json!({"settings": settings}), T);
        assert_eq!(r["ok"], true, "{settings}: {r}");
    }
    assert!(!h.app.ui.settings.film_names);
    let _ = std::fs::remove_dir_all(&dir);
    h.settle(SETTLE);
}

#[test]
fn second_window_shows_the_active_photo() {
    let mut h = detail("panel.edit");
    exec(&mut h, "view.photoGrid", json!({}));
    exec(&mut h, "view.secondWindow", json!({"show": true}));
    h.settle(SETTLE);
    // headless has no native windows: it's embedded, and renders the photo for its own slot
    let tex = h.app.renderer.textures.get(&crate::render::Slot::Second).map(|t| t.photo);
    assert_eq!(tex, h.app.session.active(), "the second window has its own render of the active photo");
    let r = h.request("ui.clickWidget", json!({"id": "view:secondWindow"}), T);
    assert_eq!(r["ok"], true, "on screen: {r}");
    exec(&mut h, "view.secondWindow", json!({}));
    assert!(!h.app.ui.second_window);
    h.settle(SETTLE);
}

#[test]
fn keyword_painter_toggles_on_click() {
    let mut h = detail("panel.edit");
    exec(&mut h, "tool.keywordPainter", json!({"keyword": "harbour"}));
    assert_eq!(h.app.ui.view, crate::state::ViewMode::PhotoGrid);
    h.settle(SETTLE);
    let target = h.app.session.visible_cloned()[0];
    let has = |h: &Headless| h.app.session.catalog.photo(target).unwrap().meta.keywords.iter().any(|k| k == "harbour");
    let sel = h.app.session.selection.clone();
    // a click: press and release on separate frames, no movement
    let click = |h: &mut Headless| {
        let w = h.request("ui.widgets", json!({}), T);
        let r = w["result"]
            .as_array()
            .and_then(|a| a.iter().find(|x| x["id"] == format!("thumb:{}", target.0)))
            .map(|x| x["rect"].clone())
            .expect("thumb on screen");
        let (x, y) = (r[0].as_f64().unwrap() + r[2].as_f64().unwrap() / 2.0, r[1].as_f64().unwrap() + r[3].as_f64().unwrap() / 2.0);
        let r = h.request("ui.drag", json!({"x": x, "y": y, "toX": x, "toY": y, "steps": 2}), T);
        assert_eq!(r["ok"], true, "{r}");
    };
    click(&mut h);
    assert!(has(&h), "painted");
    assert_eq!(h.app.session.selection, sel, "painting doesn't select");
    click(&mut h);
    assert!(!has(&h), "a second click takes it away");
    h.request("ui.key", json!({"key": "escape"}), T);
    assert!(h.app.ui.keyword_painter.is_none());
    h.settle(SETTLE);
}

#[test]
fn grid_info_cycles_caption() {
    let mut h = detail("panel.edit");
    assert_eq!(exec(&mut h, "view.gridInfo", json!({}))["info"], "exposure");
    assert_eq!(exec(&mut h, "view.gridInfo", json!({}))["info"], "date");
    assert_eq!(exec(&mut h, "view.gridInfo", json!({"info": "filename"}))["info"], "filename");
    let r = h.request("engine.execute", json!({"command": "view.gridInfo", "params": {"info": "lens"}}), T);
    assert_ne!(r["ok"], true);
    exec(&mut h, "view.squareGrid", json!({}));
    exec(&mut h, "view.gridInfo", json!({"info": "exposure"}));
    h.settle(SETTLE);
}

#[test]
fn reference_view_pins_a_photo_beside_the_active_one() {
    let mut h = detail("panel.edit");
    let first = h.app.session.active().unwrap();
    exec(&mut h, "photo.setReference", json!({}));
    let r = h.request("ui.key", json!({"key": "r", "shift": true}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(h.app.ui.view, crate::state::ViewMode::Reference);
    assert_eq!(h.app.ui.reference, Some(first.0));
    let active = h.app.session.active().unwrap();
    assert_ne!(active, first, "the next photo is the one being edited");
    // edits go to the active photo, the reference stays put
    exec(&mut h, "develop.set", json!({"control": "light.exposure", "value": 0.7}));
    assert_eq!(h.app.session.develop_of(active).unwrap().light.exposure, 0.7);
    assert_ne!(h.app.session.develop_of(first).unwrap().light.exposure, 0.7);
    h.settle(SETTLE);
    assert!(h.app.renderer.textures.get(&crate::render::Slot::Compare(0)).is_some_and(|t| t.photo == first), "the reference is drawn");
}

#[test]
fn soft_proofing_flags_out_of_gamut_colours_and_makes_proof_copies() {
    let mut h = detail("panel.edit");
    if h.app.ui.right != RightPanel::Edit {
        exec(&mut h, "panel.edit", json!({}));
    }
    assert_eq!(h.app.ui.right, RightPanel::Edit);
    h.app.renderer.keep_pixels = true;
    exec(&mut h, "develop.set", json!({"control": "color.saturation", "value": 100}));
    exec(&mut h, "develop.set", json!({"control": "color.vibrance", "value": 100}));
    let red = |h: &Headless| {
        let t = h.app.renderer.textures.get(&crate::render::Slot::Main).expect("loupe render");
        t.pixels.as_ref().expect("pixels kept").pixels.iter().filter(|c| c.r() == 255 && c.g() == 0 && c.b() == 0).count()
    };
    h.settle(SETTLE);
    let before = red(&h);
    // S in the loupe: soft proofing on; the warning is the proof's own setting
    let r = h.request("ui.key", json!({"key": "s"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.app.ui.soft_proof);
    let st = exec(&mut h, "view.softProof", json!({"space": "srgb", "destWarning": true}));
    assert_eq!(
        st,
        json!({"on": true, "space": "srgb", "destWarning": true, "displayWarning": false, "profile":"sRGB", "intent":"relativeColorimetric", "bpc":true, "simulatePaper":false})
    );
    h.settle(SETTLE);
    assert!(red(&h) > before, "out-of-gamut colours are painted red");
    let r = h.request("engine.execute", json!({"command": "view.softProof", "params": {"space": "cmyk"}}), T);
    assert_ne!(r["ok"], true);
    // Create Proof Copy: a virtual copy named after the proof
    let n = h.app.session.catalog.photos().count();
    let r = h.request("ui.clickWidget", json!({"id": "button:createProofCopy"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(h.app.session.catalog.photos().count(), n + 1);
    let copy = (**h.app.session.catalog.photos().max_by_key(|p| p.id.0).unwrap()).clone();
    assert_eq!(copy.copy_name.as_deref(), Some("Proof Copy (sRGB)"));
    // S again turns it off; in a grid S is Expand/Collapse Stack (the copy made a stack)
    h.request("ui.key", json!({"key": "s"}), T);
    assert!(!h.app.ui.soft_proof);
    exec(&mut h, "view.photoGrid", json!({}));
    let stack = h.app.session.catalog.stack_of(copy.id).cloned().expect("stacked with its original");
    h.request("ui.key", json!({"key": "s"}), T);
    assert!(!h.app.ui.soft_proof);
    assert_ne!(h.app.session.catalog.stack_of(copy.id).unwrap().collapsed, stack.collapsed, "S toggled the stack");
}

/// Develop layers: a selected mask shows its opacity, the "only tools this layer uses" filter and
/// the full tool sections, which edit the layer (a dot marks sections it sets).
#[test]
fn a_selected_mask_shows_its_layer_tools() {
    let mut h = detail("panel.masking");
    exec(&mut h, "mask.add", json!({"kind": "radial"}));
    h.app.ui.right = RightPanel::Edit;
    h.settle(SETTLE);
    let has = |h: &mut Headless, id: &str| {
        let w = h.request("ui.widgets", json!({"filter": id}), T);
        w["result"].as_array().is_some_and(|a| a.iter().any(|x| x["id"] == id))
    };
    for w in ["slider:opacity", "layerUsedOnly", "section:layer-light", "section:layer-color", "section:layer-effects", "section:layer-detail"] {
        assert!(has(&mut h, w), "{w}");
    }
    assert!(!has(&mut h, "layerSectionSet:light"), "nothing set yet");
    // a layer value marks its section, and the section's sliders show the layer's values
    exec(&mut h, "mask.setTools", json!({"values": {"light.exposure": 0.6}}));
    h.app.ui.toggle_section("layer-light");
    h.settle(Duration::from_secs(5));
    assert!(has(&mut h, "layerSectionSet:light"));
    assert!(has(&mut h, "slider:light.exposure"));
    assert_eq!(develop(&h).light.exposure, 0.0, "the photo's own exposure is untouched");
    // only the tools this layer uses
    h.app.ui.layer_used_only = true;
    h.settle(Duration::from_secs(5));
    assert!(has(&mut h, "section:layer-light"));
    assert!(!has(&mut h, "section:layer-effects"));
    // Layer reset is in the layer row's menu.
    let r = h.request("ui.clickWidget", json!({"id":"button:layerMenu:1"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    let r = h.request("ui.clickWidget", json!({"id":"button:layerMenu:Reset"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(develop(&h).masks[0].tools.is_empty());
}

#[test]
fn edit_switch_and_enter_finish_mask_tools() {
    let mut h = detail("panel.remove");
    h.app.ui.tool = "heal".into();
    exec(&mut h, "panel.edit", json!({}));
    assert!(h.app.ui.tool.is_empty());
    for tool in ["brush", "linear", "radial"] {
        exec(&mut h, &format!("tool.{tool}"), json!({}));
        assert_eq!(h.app.ui.right, RightPanel::Masking);
        h.request("ui.key", json!({"key":"enter"}), T);
        assert!(h.app.ui.tool.is_empty(), "{tool}: Enter puts the mask tool down");
        assert!(h.app.ui.pending_mask_shape.is_none());
        assert!(h.app.ui.pending_mask_origin.is_none());
    }
}

#[test]
fn pending_gradient_click_and_tool_switch_do_not_convert_shape() {
    let mut h = detail("panel.edit");
    exec(&mut h, "tool.linear", json!({}));
    pointer(&mut h, json!([{"kind":"down","x":0.4,"y":0.4},{"kind":"up","x":0.4,"y":0.4}]));
    assert!(h.app.ui.pending_mask_shape.is_none(), "a plain click ends gradient creation");
    assert!(matches!(develop(&h).masks[0].components[0].shape, MaskShape::Linear { .. }));
    for command in ["tool.none", "tool.brush", "view.back"] {
        exec(&mut h, "tool.linear", json!({}));
        assert!(h.app.ui.pending_mask_shape.is_some());
        exec(&mut h, command, json!({}));
        assert!(h.app.ui.pending_mask_shape.is_none(), "{command}");
        assert!(h.app.ui.pending_mask_origin.is_none(), "{command}");
        pointer(&mut h, json!([{"kind":"down","x":0.2,"y":0.2},{"kind":"drag","x":0.3,"y":0.3},{"kind":"up","x":0.3,"y":0.3}]));
        assert!(
            develop(&h).masks.iter().flat_map(|m| &m.components).all(|c| !matches!(c.shape, MaskShape::Radial { .. })),
            "{command} converted a linear gradient"
        );
    }
}

#[test]
#[ignore = "physical GPU acceptance; see docs/GPU-VALIDATION.md"]
fn dsfix_gpu_stack_preserves_background_range_overlay() {
    use lightcraft_develop::{LayerTools, LocalAdjustments, Mask, MaskComponent};
    use lightcraft_pipeline::{MaskView, Overlay, RenderRequest, SourceInfo};
    use std::sync::Arc;
    let _gate = crate::gpu_test_support::lock();
    lightcraft_engine::gpu::set_enabled(true);
    assert!(lightcraft_engine::gpu::available(), "hardware GPU required");
    let adapter = li_gpu::device::current().expect("shared GPU device").adapter.get_info();
    li_testkit::gpu::assert_adapter(&adapter);
    eprintln!("Background overlay adapter: {adapter:?}");
    let source = Arc::new(li_raster::RgbFrame::from_fn(64, 32, |x, _| [0.01 + x as f32 / 128.0; 3]));
    let component = |shape| MaskComponent { enabled: true, shape, name: None, op: Default::default(), invert: false };
    let settings = lightcraft_develop::DevelopSettings {
        masks: vec![
            Mask {
                id: 1,
                components: vec![component(MaskShape::Full)],
                tools: LayerTools::default().merged((6500.0, 0.0), &json!({"light":{"exposure":3.0}})).unwrap(),
                ..Default::default()
            },
            Mask {
                id: 42,
                components: vec![component(MaskShape::LuminanceRange { lo: 0.0, hi: 0.4, lo_feather: 0.01, hi_feather: 0.01 })],
                adjust: LocalAdjustments { exposure: 0.5, ..Default::default() },
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let req = RenderRequest {
        overlay: Overlay::Mask { id: 42, view: MaskView::WhiteOnBlack, color: [255, 0, 0], opacity: 100 },
        ..RenderRequest::fit(64, 32)
    };
    let info = SourceInfo::default();
    let cpu = lightcraft_pipeline::render(&source, &info, &settings, &req).image;
    let gpu = lightcraft_engine::gpu::render(&source, &info, &settings, &req, None).expect("the actual GPU render must complete").image;
    let max = cpu.data.iter().zip(&gpu.data).flat_map(|(a, b)| a.iter().zip(b).map(|(a, b)| a.abs_diff(*b))).max().unwrap();
    assert!(max <= 1, "Background overlay CPU/GPU mismatch: maximum {max} codes");
}

#[test]
fn escape_leaves_reference_view() {
    let mut h = detail("panel.edit");
    let first = h.app.session.active().unwrap();
    exec(&mut h, "photo.setReference", json!({}));
    exec(&mut h, "view.reference", json!({}));
    let r = h.request("ui.key", json!({"key":"escape"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(h.app.ui.view, crate::state::ViewMode::Detail);
    assert_eq!(h.app.ui.reference, Some(first.0));
}

#[test]
fn invalid_or_deleted_reference_pins_are_refused() {
    let mut h = detail("panel.edit");
    let first = h.app.session.active().unwrap();
    exec(&mut h, "photo.setReference", json!({}));
    for id in [json!("12"), json!(-1), json!(1.5), json!(true), json!(999999)] {
        assert!(h.app.run("photo.setReference", json!({"id":id})).is_err(), "{id}");
        assert_eq!(h.app.ui.reference, Some(first.0));
    }
}

#[test]
fn deleted_reference_photos_must_be_restored() {
    let mut h = detail("panel.edit");
    let first = h.app.session.active().unwrap();
    exec(&mut h, "photo.setReference", json!({}));
    h.app.session.commit("Delete", lightcraft_catalog::Op::SetDeleted { id: first, deleted: true, deleted_at: None }).unwrap();
    assert!(h.app.run("photo.setReference", json!({"id":first.0})).unwrap_err().contains("restore"));
    exec(&mut h, "library.source", json!({"kind":"recentlyDeleted"}));
    exec(&mut h, "library.select", json!({"ids":[first.0]}));
    assert!(h.app.run("view.reference", json!({})).unwrap_err().contains("restore"));
}

/// The People menu lists the people model's parts in order, and without the model choosing one
/// says why and adds nothing to the mask.
#[test]
fn people_lists_the_parts_and_says_why_without_the_model() {
    let mut h = detail("panel.masking");
    let dir = std::env::temp_dir().join(format!("lc-ui-no-sam3-people-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    h.app.session.quick_seg_dir = Some(dir.clone());
    add_shape(&mut h, "people");
    let ids: Vec<&str> = h.app.widgets.iter().map(|(id, _)| id.as_str()).filter(|id| id.starts_with("maskPeople:")).collect();
    let parts: Vec<String> = li_seg::sam3::PARTS.iter().map(|(_, phrase)| format!("maskPeople:{phrase}")).collect();
    assert_eq!(ids, parts, "every part, in the table's order");
    let r = h.request("ui.clickWidget", json!({"id": "maskPeople:hair"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    let Some(crate::state::Dialog::ModelDownload { model, then, .. }) = h.app.ui.dialog.clone() else { panic!("{:?}", h.app.ui.dialog) };
    assert_eq!((model.as_str(), then), (li_seg::Group::People.official().id, Some(("people".into(), "add".into()))));
    assert!(develop(&h).masks[0].components.is_empty());
    let _ = std::fs::remove_dir_all(dir);
}

/// The chosen component belongs to its mask: another mask chosen outside the Masking panel leaves
/// none chosen, so the Edit panel's Mask menus do not act on a stale one.
#[test]
fn another_mask_chosen_anywhere_chooses_no_component() {
    let mut h = detail("panel.edit");
    exec(&mut h, "mask.add", json!({"kind": "radial"}));
    exec(&mut h, "mask.addComponent", json!({"kind": "linear"}));
    let first = h.app.session.active_mask;
    h.step();
    h.app.ui.mask.chosen_component = Some(1);
    exec(&mut h, "mask.add", json!({"kind": "radial"}));
    exec(&mut h, "mask.select", json!({"id": first}));
    h.step();
    assert_eq!(h.app.ui.mask.chosen_component, None);
}

/// The Masking panel with the test masker answering for the models.
fn masker() -> Headless {
    let app = LightcraftApp::new(lightcraft_engine::Session::with_test_masker(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 900.0], 1.0);
    for (command, params) in [("ui.set", json!({"view": "detail"})), ("engine.execute", json!({"command": "panel.masking"}))] {
        let r = h.request(command, params, T);
        assert_eq!(r["ok"], true, "{r}");
    }
    h
}

fn click(h: &mut Headless, id: &str) {
    let r = h.request("ui.clickWidget", json!({"id": id}), T);
    assert_eq!(r["ok"], true, "{id}: {r}");
    h.step();
}

fn has(h: &Headless, id: &str) -> bool {
    h.app.widgets.iter().any(|(w, _)| w == id)
}

/// New Mask starts an empty mask with its name field in use; its first shape always adds and
/// names it; the mode row, shown from then on, sets the next shape's op, and rows show the sign.
#[test]
fn new_mask_then_shapes_with_the_mode_row() {
    let mut h = masker();
    click_new_mask(&mut h);
    let m = develop(&h).masks[0].clone();
    assert!(m.components.is_empty());
    assert_eq!(h.app.ui.mask.fresh_mask, Some(m.id));
    assert_eq!(h.app.ui.renaming_mask, Some((m.id, m.name.clone())), "the name field is in use");
    assert!(has(&h, "field:maskName"));
    assert!(!has(&h, "button:maskMode-add"), "no mode row on an empty mask");
    h.app.ui.mask.next_op = lightcraft_develop::MaskOp::Subtract;
    pick_shape(&mut h, "subject");
    assert!(h.settle(SETTLE));
    let m = develop(&h).masks[0].clone();
    assert_eq!(m.name, "Subject 1");
    assert_eq!(m.components[0].op, lightcraft_develop::MaskOp::Add, "a mask's first shape adds");
    assert!(matches!(m.components[0].shape, MaskShape::Subject { seg: Some(_) }));
    assert_eq!(h.app.ui.mask.fresh_mask, None);
    h.step();
    assert!(crate::tests_develop_c::texts(&h).contains("+ Subject"));
    click(&mut h, "button:maskMode-intersect");
    pick_shape(&mut h, "linear");
    let m = develop(&h).masks[0].clone();
    assert_eq!(m.components[1].op, lightcraft_develop::MaskOp::Intersect);
    assert_eq!((h.app.ui.tool.as_str(), h.app.ui.mask.chosen_component), ("linear", Some(1)));
    h.step();
    assert!(crate::tests_develop_c::texts(&h).contains("∩ Linear Gradient"));
}

/// The list row's dot shows and hides the mask; a component's dot turns it off and on, its
/// buttons invert and delete it; hovering a row (or its dot) is noted for the overlay.
#[test]
fn list_and_component_rows() {
    let mut h = masker();
    exec(&mut h, "mask.add", json!({"kind": "radial"}));
    exec(&mut h, "mask.addComponent", json!({"kind": "linear", "op": "subtract"}));
    h.step();
    let id = develop(&h).masks[0].id;
    click(&mut h, &format!("maskVisible:{id}"));
    assert!(!develop(&h).masks[0].visible);
    click(&mut h, &format!("maskShapeDot:{id}:1"));
    assert!(!develop(&h).masks[0].components[1].enabled);
    click(&mut h, &format!("icon:maskShapeInvert:{id}:0"));
    assert!(develop(&h).masks[0].components[0].invert);
    click(&mut h, &format!("icon:maskShapeDelete:{id}:1"));
    assert_eq!(develop(&h).masks[0].components.len(), 1);
    let r = h.request("ui.hoverWidget", json!({"id": format!("mask:{id}")}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert_eq!((h.app.ui.mask.hover_mask, h.app.ui.mask.hover_dot), (Some(id), false));
    let r = h.request("ui.hoverWidget", json!({"id": format!("maskVisible:{id}")}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert_eq!((h.app.ui.mask.hover_mask, h.app.ui.mask.hover_dot), (Some(id), true));
}

/// A part from the People menu adds a People component that selects it; the Part card changes it.
#[test]
fn people_part_from_the_menu_and_the_card() {
    let mut h = masker();
    add_shape(&mut h, "people");
    click(&mut h, "maskPeople:facial skin");
    assert!(h.settle(SETTLE));
    let parts = |h: &Headless| match &develop(h).masks[0].components[0].shape {
        MaskShape::People { parts, .. } => parts.clone(),
        s => panic!("{s:?}"),
    };
    assert_eq!(parts(&h), ["facial skin"]);
    let hair = li_seg::sam3::PARTS.iter().position(|(_, p)| *p == "hair").unwrap();
    click(&mut h, "dropdown:maskPeoplePart");
    click(&mut h, &format!("button:maskPeoplePart-{hair}"));
    assert!(h.settle(SETTLE));
    assert_eq!(parts(&h), ["hair"]);
}

/// A failed component's retry triangle follows it when a component before it is deleted.
#[test]
fn a_failed_component_keeps_its_retry_when_one_before_it_goes() {
    let mut h = masker();
    exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.3, 0.4], "rx": 0.1, "ry": 0.1}));
    h.app.session.test_masker.as_ref().unwrap().fail.store(true, std::sync::atomic::Ordering::SeqCst);
    exec(&mut h, "mask.addComponent", json!({"kind": "subject", "op": "add"}));
    assert!(h.settle(SETTLE));
    let (photo, id) = (h.app.session.active().unwrap(), develop(&h).masks[0].id);
    let shape = develop(&h).masks[0].components[1].shape.clone();
    assert!(matches!(shape, MaskShape::Subject { seg: None }));
    let tries = crate::mask_ui::MASK_TRIES;
    // (failed for good: its retries are spent)
    h.app.ui.mask.tried = vec![crate::mask_ui::Tried { photo, mask: id, shape, tries, failed: true }];
    h.step();
    assert!(has(&h, &format!("maskShapeRetry:{id}:1")) && !has(&h, &format!("maskShapeRetry:{id}:0")));
    click(&mut h, &format!("icon:maskShapeDelete:{id}:0"));
    h.step();
    assert!(matches!(develop(&h).masks[0].components[0].shape, MaskShape::Subject { seg: None }));
    assert!(has(&h, &format!("maskShapeRetry:{id}:0")), "the retry went with its row");
}

/// A component whose run failed for good shows the retry triangle, which runs it again.
#[test]
fn a_failed_component_retries_from_its_row() {
    let mut h = masker();
    h.app.session.test_masker.as_ref().unwrap().fail.store(true, std::sync::atomic::Ordering::SeqCst);
    add_shape(&mut h, "subject");
    assert!(h.settle(SETTLE));
    let (photo, id) = (h.app.session.active().unwrap(), develop(&h).masks[0].id);
    assert!(matches!(develop(&h).masks[0].components[0].shape, MaskShape::Subject { seg: None }));
    let shape = develop(&h).masks[0].components[0].shape.clone();
    let tries = crate::mask_ui::MASK_TRIES;
    // (failed for good: its retries are spent)
    h.app.ui.mask.tried = vec![crate::mask_ui::Tried { photo, mask: id, shape, tries, failed: true }];
    h.step();
    click(&mut h, &format!("maskShapeRetry:{id}:0"));
    assert!(h.app.ui.mask.tried.is_empty());
    assert!(h.settle(SETTLE));
    assert!(matches!(develop(&h).masks[0].components[0].shape, MaskShape::Subject { seg: Some(_) }));
}

/// With the brush in hand (on the mask, before it paints) the Add Shape menu still works: Subject
/// puts the brush down and adds. Describe is not offered, in the panel or the layer bar.
#[test]
fn the_add_shape_menu_works_while_a_tool_is_held() {
    let mut h = masker();
    add_shape(&mut h, "brush");
    assert_eq!(h.app.ui.tool, "brush");
    assert!(!has(&h, "maskNew:prompt"));
    pick_shape(&mut h, "subject");
    assert!(h.app.ui.tool.is_empty() && h.app.ui.mask.placing.is_none());
    assert!(matches!(develop(&h).masks[0].components[0].shape, MaskShape::Subject { .. }));
    h.app.ui.right = RightPanel::Edit;
    h.step();
    click(&mut h, "button:layerNew");
    let offered: Vec<&str> = lightcraft_develop::KINDS.iter().map(|k| k.id).filter(|k| *k != "prompt").collect();
    for kind in &offered {
        assert!(has(&h, &format!("maskNew:{kind}")), "{kind}");
    }
    assert!(!has(&h, "maskNew:prompt"));
}

/// The MASK card's header names the chosen mask, as the user wrote it.
#[test]
fn the_mask_card_header_names_the_mask() {
    let mut h = masker();
    exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.5, 0.5], "rx": 0.1, "ry": 0.1}));
    exec(&mut h, "mask.rename", json!({"name": "Sky edge"}));
    h.step();
    h.step();
    let header = h.app.widgets.iter().rev().find(|(w, _)| w == "section:maskCard").expect("the MASK card").1;
    let named = h.view.shapes().iter().any(|s| matches!(&s.shape, egui::Shape::Text(t) if t.galley.job.text == "Sky edge" && header.contains(t.pos)));
    assert!(named, "the header shows the name");
}

/// A model too slow on this computer's CPU is refused with its estimate in the status line, and
/// nothing is added; from the Edit panel's layer bar, where no status line shows, a toast says it.
#[test]
fn a_model_too_slow_on_the_cpu_is_refused() {
    let mut h = masker();
    h.app.session.test_masker.as_mut().unwrap().slow_cpu = true;
    h.app.ui.toast = None;
    add_shape(&mut h, "subject");
    assert!(develop(&h).masks[0].components.is_empty());
    let estimate = h.app.session.cpu_estimate(li_seg::Group::Subject).unwrap().label();
    assert_eq!(h.app.ai_status.note.as_ref().map(|n| n.0.as_str()), Some(estimate.as_str()));
    assert_eq!(h.app.ui.toast, None);
    h.app.ui.right = RightPanel::Edit;
    h.step();
    click(&mut h, "button:layerNew");
    click(&mut h, "maskNew:subject");
    assert_eq!(develop(&h).masks.len(), 1);
    assert_eq!(h.app.ui.toast.as_ref().map(|t| t.0.as_str()), Some(estimate.as_str()));
}

/// With an Object or a Sky chosen, its row reads Pick Object or Pick Sky and takes the tool up on
/// that shape; choosing the row of the tool in hand again puts it down.
#[test]
fn pick_object_and_pick_sky_continue_the_chosen_shape() {
    use crate::mask_ui::Tool;
    let mut h = masker();
    add_shape(&mut h, "object");
    let in_hand = |h: &Headless| h.app.ui.mask.placing.as_ref().map(|p| (p.tool, p.component));
    assert_eq!(in_hand(&h), Some((Tool::Object, Some(0))));
    click(&mut h, "dropdown:maskAddShape");
    assert!(crate::tests_develop_c::texts(&h).contains("Pick Object"));
    click(&mut h, "maskNew:object");
    assert_eq!(in_hand(&h), None, "the row of the tool in hand puts it down");
    pick_shape(&mut h, "object");
    assert_eq!(in_hand(&h), Some((Tool::Object, Some(0))), "Pick Object takes the tool up on the same Object");
    assert_eq!(develop(&h).masks[0].components.len(), 1);
    pick_shape(&mut h, "sky");
    assert!(h.settle(SETTLE));
    assert_eq!((in_hand(&h), h.app.ui.mask.chosen_component), (None, Some(1)), "Sky is made at once and chosen");
    click(&mut h, "dropdown:maskAddShape");
    assert!(crate::tests_develop_c::texts(&h).contains("Pick Sky"));
    click(&mut h, "maskNew:sky");
    assert_eq!(in_hand(&h), Some((Tool::SkyPick, Some(1))));
    assert_eq!(develop(&h).masks[0].components.len(), 2);
    let hint = "Click to add sky, right-click to remove; Esc to finish";
    assert!(h.step_until(T, |h| crate::panels::ai_status::line(&h.app, 0.0).is_some_and(|(text, _)| text == hint)));
    pick_shape(&mut h, "brush");
    assert_eq!(in_hand(&h), Some((Tool::Brush, None)));
    pick_shape(&mut h, "brush");
    assert_eq!((in_hand(&h), develop(&h).masks[0].components.len()), (None, 2), "Brush again puts the brush down, adding nothing");
}

/// A small part (Lips) from the People menu lands as a zoomed-in patch, and the status line
/// says it was found.
#[test]
fn a_small_people_part_lands_as_a_patch() {
    let mut h = masker();
    add_shape(&mut h, "people");
    click(&mut h, "maskPeople:lips");
    assert!(h.settle(SETTLE));
    let MaskShape::People { parts, detail, .. } = develop(&h).masks[0].components[0].shape.clone() else { panic!("a People shape") };
    assert_eq!((parts, detail.len()), (vec!["lips".to_string()], 1));
    let note = h.app.ai_status.note.as_ref().map(|(text, _)| text.clone()).unwrap_or_default();
    assert!(note.starts_with("Lips found on test"), "{note}");
}

/// Two people for the test masker to find on every photo (face boxes on a square photo), told
/// apart by their clothes.
const LEFT: ([f32; 4], [u8; 3]) = ([0.2, 0.2, 0.3, 0.3], [200, 30, 40]);
const RIGHT: ([f32; 4], [u8; 3]) = ([0.7, 0.2, 0.8, 0.3], [40, 160, 60]);

fn people_are(h: &Headless, people: &[([f32; 4], [u8; 3])]) {
    let masker = h.app.session.test_masker.as_ref().unwrap();
    *masker.people.lock().unwrap() = people.iter().map(|&(face, clothes)| lightcraft_engine::quickseg::TestPerson { face, clothes }).collect();
}

fn click_photo(h: &mut Headless, x: f64, y: f64) {
    pointer(h, json!([{"kind": "down", "x": x, "y": y}, {"kind": "up", "x": x, "y": y}]));
    h.step();
}

fn status(h: &Headless) -> String {
    crate::panels::ai_status::line(&h.app, h.view.ctx.input(|i| i.time)).map(|(text, _)| text).unwrap_or_default()
}

/// Where the person of People component `k` of the chosen mask is, rounded to a thousandth;
/// `None` for everyone.
fn picked(h: &Headless, k: usize) -> Option<[f64; 2]> {
    match &develop(h).masks.iter().find(|m| Some(m.id) == h.app.session.active_mask).unwrap().components[k].shape {
        MaskShape::People { pick, .. } => pick.as_ref().map(|p| [p.at.x, p.at.y].map(|v| (v * 1000.0).round() / 1000.0)),
        s => panic!("{s:?}"),
    }
}

/// A part chosen on a photo of two people waits with their faces outlined; a click on one makes
/// the part theirs. Esc puts the pick down and adds nothing; All people makes it everyone's; on a
/// photo of one person the part is made at once and is theirs.
#[test]
fn a_people_part_on_a_group_is_of_the_person_clicked() {
    let mut h = masker();
    people_are(&h, &[LEFT, RIGHT]);
    add_shape(&mut h, "people");
    click(&mut h, "maskPeople:hair");
    assert!(h.settle(SETTLE));
    assert_eq!(h.app.ui.tool, "person");
    assert!(has(&h, "maskPerson:0") && has(&h, "maskPerson:1") && has(&h, "button:maskAllPeople"));
    assert_eq!(status(&h), "Click the person, or All people");
    assert!(develop(&h).masks[0].components.is_empty(), "nothing is added before the pick");
    click_photo(&mut h, 0.76, 0.27);
    assert!(h.settle(SETTLE));
    assert!(h.app.ui.tool.is_empty() && h.app.ui.mask.choosing.is_none());
    assert_eq!(picked(&h, 0), Some([0.75, 0.25]), "the face clicked");
    assert!(matches!(develop(&h).masks[0].components[0].shape, MaskShape::People { seg: Some(_), .. }));

    pick_shape(&mut h, "people");
    click(&mut h, "maskPeople:face");
    assert!(h.settle(SETTLE));
    h.request("ui.key", json!({"key": "Escape"}), T);
    h.step();
    assert!(h.app.ui.tool.is_empty() && h.app.ui.mask.choosing.is_none());
    assert_eq!(develop(&h).masks[0].components.len(), 1, "Esc adds nothing");

    pick_shape(&mut h, "people");
    click(&mut h, "maskPeople:face");
    assert!(h.settle(SETTLE));
    click(&mut h, "button:maskAllPeople");
    assert!(h.settle(SETTLE));
    assert_eq!((develop(&h).masks[0].components.len(), picked(&h, 1)), (2, None), "All people");

    people_are(&h, &[RIGHT]);
    let a = h.app.session.active().unwrap();
    let b = h.app.session.catalog.photos().map(|p| p.id).find(|&p| p != a).unwrap();
    exec(&mut h, "library.select", json!({"ids": [b.0]}));
    h.step();
    add_shape(&mut h, "people");
    click(&mut h, "maskPeople:hair");
    assert!(h.settle(SETTLE));
    assert!(h.app.ui.tool.is_empty(), "one person: no pick");
    assert_eq!(picked(&h, 0), Some([0.75, 0.25]));
}

/// A People find that fails lets its part go: nothing is added, and the status line no longer
/// says the people are being found.
#[test]
fn a_people_find_that_fails_lets_its_part_go() {
    let mut h = masker();
    people_are(&h, &[LEFT, RIGHT]);
    add_shape(&mut h, "people");
    h.app.session.test_masker.as_ref().unwrap().fail.store(true, std::sync::atomic::Ordering::SeqCst);
    click(&mut h, "maskPeople:hair");
    assert!(h.settle(SETTLE));
    h.step();
    assert!(h.app.ui.mask.choosing.is_none(), "the part waits for nothing");
    assert!(develop(&h).masks[0].components.is_empty());
    assert_eq!(status(&h), "", "the status line no longer says the people are being found");
}

/// With the person to pick on a New Mask, a switch to another photo takes the empty mask and its
/// History step back on the photo it was made on.
#[test]
fn a_new_mask_waiting_for_its_person_goes_with_a_photo_switch() {
    let mut h = masker();
    people_are(&h, &[LEFT, RIGHT]);
    let a = h.app.session.active().unwrap();
    let steps = |h: &Headless| h.app.session.catalog.photo(a).unwrap().history.len();
    let before = steps(&h);
    add_shape(&mut h, "people");
    click(&mut h, "maskPeople:hair");
    assert!(h.settle(SETTLE));
    assert_eq!(h.app.ui.tool, "person");
    let b = h.app.session.catalog.photos().map(|p| p.id).find(|&p| p != a).unwrap();
    exec(&mut h, "library.select", json!({"ids": [b.0]}));
    h.step();
    assert!(h.app.ui.mask.choosing.is_none());
    assert!(h.app.session.develop_of(a).unwrap_or_default().masks.is_empty(), "no empty mask is left");
    assert_eq!(steps(&h), before, "nor its History step");
}

/// A People find that ends while a slider is dragged keeps its part waiting (the results wait for
/// the drag to end), and the people are outlined once it does.
#[test]
fn a_people_find_that_ends_during_a_drag_still_lands() {
    let mut h = masker();
    people_are(&h, &[LEFT, RIGHT]);
    add_shape(&mut h, "people");
    h.app.session.begin_interaction("Exposure").unwrap();
    click(&mut h, "maskPeople:hair");
    let ended = |h: &Headless| {
        let jobs = h.app.session.enhance.jobs();
        !jobs.is_empty() && jobs.iter().all(|j| j.finished())
    };
    assert!(h.step_until(SETTLE, ended), "the find ends");
    h.step();
    assert!(h.app.ui.mask.choosing.is_some(), "the part still waits");
    h.app.session.end_interaction().unwrap();
    assert!(h.settle(SETTLE));
    assert_eq!(h.app.ui.tool, "person");
}

/// The chosen People part's Person › Change… outlines the people again, the person it is of as
/// the guess; a click on another changes it in one step, and the part is found on them.
#[test]
fn change_person_picks_again_in_one_step() {
    let mut h = masker();
    people_are(&h, &[LEFT, RIGHT]);
    exec(&mut h, "mask.people.find", json!({}));
    assert!(h.settle(SETTLE));
    exec(&mut h, "mask.add", json!({"kind": "people", "phrase": "hair", "at": [0.75, 0.25]}));
    assert!(h.settle(SETTLE));
    click(&mut h, "button:maskPersonChange");
    assert!(h.settle(SETTLE));
    let ask = h.app.ui.mask.choosing.as_ref().and_then(|c| c.ask.clone()).expect("the people outlined");
    assert_eq!((ask.faces.len(), ask.guess), (2, Some(1)), "the right person is the guess");
    let steps = h.app.session.catalog.photo(h.app.session.active().unwrap()).unwrap().history.len();
    click_photo(&mut h, 0.25, 0.25);
    assert!(h.settle(SETTLE));
    assert_eq!(picked(&h, 0), Some([0.25, 0.25]));
    // (the model's selection lands as its own step, as every run's does)
    let photo = h.app.session.catalog.photo(h.app.session.active().unwrap()).unwrap();
    let labels: Vec<&str> = photo.history[steps..].iter().map(|s| s.label.as_str()).collect();
    assert_eq!(labels, ["Change Person", lightcraft_engine::quickseg::QUICK_LABEL]);
}

/// A People part made on a photo of two people, pasted onto two photos of someone else; the
/// first of them is shown with the mask chosen. Those photos, and the mask's id.
fn pasted_people_part(h: &mut Headless) -> (Vec<lightcraft_catalog::PhotoId>, u32) {
    let a = h.app.session.active().unwrap();
    let ids: Vec<_> = h.app.session.catalog.photos().map(|p| p.id).filter(|&p| p != a).take(2).collect();
    people_are(h, &[LEFT, RIGHT]);
    exec(h, "mask.add", json!({"kind": "people", "phrase": "hair", "at": [0.75, 0.25]}));
    assert!(h.settle(SETTLE));
    exec(h, "develop.copy", json!({"groups": ["masks"]}));
    people_are(h, &[([0.45, 0.2, 0.55, 0.3], [30, 50, 160])]);
    exec(h, "develop.paste", json!({"ids": [ids[0].0, ids[1].0]}));
    assert!(h.settle(SETTLE));
    exec(h, "library.select", json!({"ids": [ids[0].0]}));
    assert!(h.settle(SETTLE));
    let id = develop(h).masks[0].id;
    exec(h, "mask.select", json!({"id": id}));
    h.step();
    (ids, id)
}

/// An undo of the pick a "use this person on all" offer came from ends the offer.
#[test]
fn an_undo_of_the_pick_ends_its_use_on_all_offer() {
    let mut h = masker();
    pasted_people_part(&mut h);
    click(&mut h, "button:maskPersonChange");
    click_photo(&mut h, 0.5, 0.25);
    assert!(h.settle(SETTLE));
    assert!(has(&h, "button:maskPeopleUseOnAll"));
    // (the model's selection is its own step: the first undo takes it, the second the pick)
    let photo = h.app.session.active().unwrap();
    let last = |h: &Headless| h.app.session.catalog.photo(photo).unwrap().history.last().map(|s| s.label.clone());
    assert_eq!(last(&h).as_deref(), Some(lightcraft_engine::quickseg::QUICK_LABEL));
    exec(&mut h, "edit.undo", json!({}));
    assert_eq!(last(&h).as_deref(), Some("Change Person"));
    exec(&mut h, "edit.undo", json!({}));
    assert!(h.settle(SETTLE));
    assert!(!has(&h, "button:maskPeopleUseOnAll"), "no offer after the undo of the pick");
}

/// Pasted onto photos of someone else, a People part asks for its person: its card's Change…
/// says it was made for someone else; the person picked there is offered for the other photo,
/// which takes them.
#[test]
fn a_pasted_people_part_asks_and_offers_the_person_for_all() {
    let mut h = masker();
    let (ids, _) = pasted_people_part(&mut h);
    let asks = |h: &Headless| h.app.session.people_asks(ids[0]).len();
    assert_eq!(asks(&h), 1);
    click(&mut h, "button:maskPersonChange");
    assert_eq!(status(&h), "This mask was made for someone else: click a person to use it for them, or All people");
    click_photo(&mut h, 0.5, 0.25);
    assert!(h.settle(SETTLE));
    assert_eq!(picked(&h, 0), Some([0.5, 0.25]));
    assert_eq!(asks(&h), 0);
    assert!(crate::tests_develop_c::texts(&h).contains("Use this person on all 2 pictures"));
    click(&mut h, "button:maskPeopleUseOnAll");
    assert_eq!(status(&h), "Looking for this person on 1 more picture");
    assert!(h.settle(SETTLE));
    let other = h.app.session.develop_of(ids[1]).unwrap();
    assert!(matches!(&other.masks[0].components[0].shape, MaskShape::People { seg: Some(_), pick: Some(p), .. } if (p.at.x - 0.5).abs() < 1e-6));
}

/// The Add Shape menu's ids of what Landscape found, in the menu's order.
fn landscape_offers(h: &Headless) -> Vec<&str> {
    h.app.widgets.iter().map(|(id, _)| id.as_str()).filter(|id| id.starts_with("maskLandscape:")).collect()
}

/// Landscape finds what the photo holds while the menu stays open, then opens a submenu of only
/// what was found with its share, the largest first; a class chosen from it is made from the
/// find's labels, with no second run. Esc closes the offers and adds nothing.
#[test]
fn landscape_offers_only_what_its_find_found() {
    let mut h = masker();
    let runs = h.app.session.test_masker.as_ref().unwrap().scene_runs.clone();
    add_shape(&mut h, "landscape");
    assert!(has(&h, "maskNew:subject"), "the menu stays open for the find");
    assert!(h.step_until(SETTLE, |h| !landscape_offers(h).is_empty()), "the offers open by themselves");
    assert_eq!(landscape_offers(&h), ["maskLandscape:foliage", "maskLandscape:sky", "maskLandscape:building"]);
    // (the submenu's first frame only sizes it)
    h.step();
    assert!(crate::tests_develop_c::texts(&h).contains("40 %"));
    let r = h.request("ui.key", json!({"key": "Escape"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert!(landscape_offers(&h).is_empty() && develop(&h).masks[0].components.is_empty(), "Esc adds nothing");
    pick_shape(&mut h, "landscape");
    assert!(h.step_until(SETTLE, |h| !landscape_offers(h).is_empty()), "found again at once");
    click(&mut h, "maskLandscape:foliage");
    assert!(h.settle(SETTLE));
    let shape = develop(&h).masks[0].components[0].shape.clone();
    assert!(matches!(&shape, MaskShape::Landscape { class, seg: Some(_) } if class == "foliage"), "{shape:?}");
    assert_eq!(runs.load(std::sync::atomic::Ordering::SeqCst), 1, "one run found and made it");
    assert!(landscape_offers(&h).is_empty(), "the menu closed");
}

/// A Landscape's card offers its Class; another class chosen there makes the shape again from the
/// find's labels, with no second run.
#[test]
fn a_landscape_s_class_is_changed_on_its_card() {
    let mut h = masker();
    let runs = h.app.session.test_masker.as_ref().unwrap().scene_runs.clone();
    add_shape(&mut h, "landscape");
    assert!(h.step_until(SETTLE, |h| !landscape_offers(h).is_empty()), "the offers open");
    // (the submenu's first frame only sizes it)
    h.step();
    click(&mut h, "maskLandscape:foliage");
    assert!(h.settle(SETTLE));
    h.step();
    click(&mut h, "dropdown:maskLandscapeClass");
    click(&mut h, "button:maskLandscapeClass-0");
    assert!(h.settle(SETTLE));
    let shape = develop(&h).masks[0].components[0].shape.clone();
    assert!(matches!(&shape, MaskShape::Landscape { class, seg: Some(_) } if class == "water"), "{shape:?}");
    assert_eq!(runs.load(std::sync::atomic::Ordering::SeqCst), 1, "made from the find's labels");
}

/// A photo with none of the landscape: the status line says so, no menu opens and nothing is
/// added.
#[test]
fn landscape_with_nothing_found_says_so() {
    let mut h = masker();
    let masker = h.app.session.test_masker.as_mut().unwrap();
    (masker.no_sky, masker.no_landscape) = (true, true);
    add_shape(&mut h, "landscape");
    let said = "No water, foliage, mountain, building or sky found in this photo.";
    assert!(h.step_until(SETTLE, |h| h.app.ai_status.note.as_ref().is_some_and(|(text, _)| text == said)), "{:?}", h.app.ai_status.note);
    h.step();
    assert!(!has(&h, "maskNew:subject") && landscape_offers(&h).is_empty(), "no menu");
    assert!(develop(&h).masks[0].components.is_empty());
}
