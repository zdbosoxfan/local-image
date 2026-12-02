//! Vectorscope drawing shared by Camera Raw and Develop: hue around the circle and saturation out
//! from the centre, over the cells of a [`Vectorscope`]. Its six targets sit on the rim.
use crate::theme::Tokens;
use egui::{Align2, FontId, Pos2, Rect, Stroke, vec2};
use li_raster::vectorscope::{HUES, SATURATIONS, Vectorscope};

/// The six colour targets, red first, at hue `index / 6` and full saturation.
const TARGETS: [&str; 6] = ["R", "Y", "G", "C", "B", "M"];
/// Hue of the skin tone indicator, in turns.
const SKIN_HUE: f32 = 23.0 / 360.0;

fn radius(rect: Rect) -> f32 {
    (rect.width().min(rect.height()) * 0.5 - 14.0).max(1.0)
}

/// Where `hue` (turns) at `saturation` (0..1) plots; red sits at 3 o'clock or, by default,
/// 100 degrees counter-clockwise from 12.
pub fn point(rect: Rect, red_right: bool, hue: f32, saturation: f32) -> Pos2 {
    let offset = if red_right { 0.0 } else { -100.0f32.to_radians() };
    let angle = offset - hue * std::f32::consts::TAU;
    rect.center() + vec2(angle.cos(), angle.sin()) * saturation * radius(rect)
}

/// The hue and saturation cell `index` stands for.
fn cell(index: usize) -> (f32, f32) {
    ((index / SATURATIONS) as f32 / HUES as f32, (index % SATURATIONS) as f32 / (SATURATIONS - 1) as f32)
}

fn target(rect: Rect, red_right: bool, k: usize) -> Pos2 {
    point(rect, red_right, k as f32 / TARGETS.len() as f32, 1.0)
}

/// Rings, the density cloud of `data`, the six targets and, optionally, the skin tone line.
pub fn paint(painter: &egui::Painter, rect: Rect, data: Option<&Vectorscope>, red_right: bool, skin_line: bool, t: &Tokens) {
    painter.rect_filled(rect, t.radius_sm, t.histogram_background());
    let center = rect.center();
    let radius = radius(rect);
    for ring in [0.25, 0.5, 0.75, 1.0] {
        painter.circle_stroke(center, radius * ring, Stroke::new(0.7, t.text_faint.gamma_multiply(0.45)));
    }
    let mut mesh = egui::Mesh::default();
    if let Some(data) = data {
        let peak = data.counts.iter().copied().max().unwrap_or(1).max(1) as f32;
        let dot = (radius / (SATURATIONS - 1) as f32).clamp(0.7, 3.0);
        for (i, count) in data.counts.iter().enumerate().filter(|(_, c)| **c > 0) {
            let (h, s) = cell(i);
            let color = t.scope_hue(h, s).gamma_multiply(0.2 + 0.8 * (*count as f32 / peak).sqrt());
            mesh.add_colored_rect(Rect::from_center_size(point(rect, red_right, h, s), vec2(dot * 2.0, dot * 2.0)), color);
        }
    }
    painter.add(mesh);
    for (k, label) in TARGETS.iter().enumerate() {
        let h = k as f32 / TARGETS.len() as f32;
        painter.line_segment([center, target(rect, red_right, k)], Stroke::new(0.6, t.text_faint.gamma_multiply(0.4)));
        painter.circle_filled(target(rect, red_right, k), 2.0, t.scope_hue(h, 1.0));
        painter.text(point(rect, red_right, h, 1.11), Align2::CENTER_CENTER, label, FontId::proportional(10.0), t.scope_hue(h, 1.0));
    }
    if skin_line {
        painter.line_segment([center, point(rect, red_right, SKIN_HUE, 1.0)], Stroke::new(1.0, t.text_dim));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 75% colour bars, red to magenta, then white and black.
    fn colour_bars() -> Vec<[f32; 4]> {
        let bars = [[1, 0, 0], [1, 1, 0], [0, 1, 0], [0, 1, 1], [0, 0, 1], [1, 0, 1], [1, 1, 1], [0, 0, 0]];
        bars.iter().flat_map(|b| std::iter::repeat_n(b.map(|v| 0.75 * v as f32), 40)).map(|[r, g, b]| [r, g, b, 1.0]).collect()
    }

    #[test]
    fn colour_bars_hit_the_six_targets() {
        let scope = Vectorscope::from_rgba(&colour_bars());
        let rect = Rect::from_min_size(Pos2::ZERO, vec2(200.0, 200.0));
        // One hue cell's arc on the rim.
        let tolerance = std::f32::consts::TAU * radius(rect) / HUES as f32;
        for red_right in [false, true] {
            let lit: Vec<Pos2> =
                scope.counts.iter().enumerate().filter(|(_, c)| **c > 0).map(|(i, _)| cell(i)).map(|(h, s)| point(rect, red_right, h, s)).collect();
            assert_eq!(lit.len(), 7, "six bars and one neutral cell");
            for k in 0..TARGETS.len() {
                let hit = lit.iter().map(|p| p.distance(target(rect, red_right, k))).fold(f32::INFINITY, f32::min);
                assert!(hit <= tolerance, "{}: nearest cell {hit} px from its target", TARGETS[k]);
            }
            assert!(lit.iter().any(|p| *p == rect.center()), "white and black plot at the centre");
        }
    }
}
