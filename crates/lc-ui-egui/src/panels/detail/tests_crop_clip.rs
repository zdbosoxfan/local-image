use std::time::Duration;

use crate::headless::Headless;
use crate::state::{RightPanel, ViewMode, Zoom};
use crate::{LightcraftApp, Services};

/// Zoomed in, the crop box reaches past the bottom of the loupe: its frame, guides and handles
/// stop at the loupe and are not painted over the filmstrip below it (upstream lightcraft #3966).
#[test]
fn the_crop_box_is_not_painted_over_the_filmstrip() {
    let mut app = LightcraftApp::new(lightcraft_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    app.ui.settings.gpu = false;
    app.ui.view = ViewMode::Detail;
    app.ui.right = RightPanel::Crop;
    app.ui.filmstrip = true;
    app.ui.zoom = Zoom::Percent(400);
    app.ui.pan = (0.5, 0.5);
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    assert!(h.settle(Duration::from_secs(40)));
    let canvas = h.app.canvas_rect.expect("the loupe is drawn");
    assert!(canvas.bottom() < 900.0 - 20.0, "the filmstrip shows below the loupe ({canvas:?})");
    // the crop box's frame: a closed white line through its four corners
    let white = egui::epaint::ColorMode::Solid(egui::Color32::WHITE);
    let frames: Vec<_> = h
        .view
        .shapes()
        .iter()
        .filter_map(|c| match &c.shape {
            egui::epaint::Shape::Path(p) if p.closed && p.points.len() == 4 && p.stroke.width == 1.0 && p.stroke.color == white => Some((c, p)),
            _ => None,
        })
        .collect();
    assert_eq!(frames.len(), 1, "the crop box is drawn once");
    let (c, p) = frames[0];
    assert!(p.points.iter().any(|q| q.y > canvas.bottom() + 50.0), "zoomed in, the box reaches past the loupe ({:?}, loupe {canvas:?})", p.points);
    assert!(c.clip_rect.bottom() <= canvas.bottom() + 0.5, "the box is clipped to the loupe, not {:?} (loupe {canvas:?})", c.clip_rect);
}
