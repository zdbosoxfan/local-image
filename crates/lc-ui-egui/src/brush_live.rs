//! The mask stroke being painted, tinted by what it will cover once committed: a coverage buffer
//! over the canvas that each frame adds the pointer's new dabs to, with the renderer's own dabs,
//! Flow and Feather ([`lightcraft_pipeline::masks`]). An Auto Mask stroke shows where its dabs
//! reach; which pixels match under them is the render's to find.

use std::ops::Range;

use egui::{Color32, ColorImage, Painter, Rect, TextureHandle, TextureOptions, pos2, vec2};
use lightcraft_develop::BrushStroke;
use lightcraft_geom::Affine;
use lightcraft_pipeline::masks::{self, MAX_STROKE_DABS};

/// The largest buffer edge and brush radius (pixels): a larger canvas or brush is painted at a
/// lower resolution, so a dab costs the same at any size.
const MAX_EDGE: f32 = 2048.0;
const MAX_RADIUS: f32 = 256.0;
/// The tint's alpha at full coverage.
const TINT_ALPHA: u8 = 110;

/// The coverage of one stroke in progress.
pub struct LiveStroke {
    brush: Brush,
    size: [usize; 2],
    /// Dabs of the stroke already in the planes.
    painted: usize,
    /// The stroke's build-up, and its edge when it has [one](masks::BrushDabs::one_edge).
    build: Vec<f32>,
    edge: Option<Vec<f32>>,
    texture: Option<TextureHandle>,
}

/// What the planes are painted with; a change repaints the stroke.
#[derive(Clone, PartialEq)]
struct Brush {
    /// The stroke without its points.
    settings: BrushStroke,
    /// Normalized photo coordinates → buffer pixels, and those pixels per long edge of the photo.
    to_px: Affine,
    px_per_long: f64,
    colour: [u8; 3],
}

/// Draw `stroke` over `area` in `colour`: `to_screen` maps normalized photo coordinates to screen
/// points, `per_long` of them to the photo's long edge. `live` holds the stroke's coverage between
/// frames; clear it when a stroke starts.
pub fn draw(live: &mut Option<LiveStroke>, painter: &Painter, area: Rect, stroke: &BrushStroke, to_screen: &Affine, per_long: f32, colour: [u8; 3]) {
    if !area.is_positive() {
        return;
    }
    let scale = (MAX_EDGE / area.width().max(area.height())).min(MAX_RADIUS / (stroke.size as f32 * per_long).max(1.0)).min(1.0);
    let size = [area.width(), area.height()].map(|v| (v * scale).ceil() as usize);
    let origin = lightcraft_geom::Point::new(f64::from(area.min.x), f64::from(area.min.y)).to_vec();
    let to_px = Affine::scale(f64::from(scale), f64::from(scale)) * Affine::translate(-origin) * *to_screen;
    let brush = Brush { settings: BrushStroke { points: vec![], ..stroke.clone() }, to_px, px_per_long: f64::from(per_long * scale), colour };
    let live = match live {
        Some(l) if l.brush == brush && l.size == size => l,
        _ => live.insert(LiveStroke::new(brush, size)),
    };
    let changed = live.add(stroke);
    live.upload(painter.ctx(), changed);
    if let Some(texture) = &live.texture {
        let covered = Rect::from_min_size(area.min, vec2(size[0] as f32, size[1] as f32) / scale);
        painter.image(texture.id(), covered, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
    }
}

impl LiveStroke {
    fn new(brush: Brush, size: [usize; 2]) -> LiveStroke {
        LiveStroke { brush, size, painted: 0, build: vec![0.0; size[0] * size[1]], edge: None, texture: None }
    }

    /// Paint the dabs `stroke` has gained since the last call; the columns and rows they reach.
    fn add(&mut self, stroke: &BrushStroke) -> (Range<usize>, Range<usize>) {
        let dabs = masks::stroke_dabs(stroke, &self.brush.to_px, self.brush.px_per_long, MAX_STROKE_DABS);
        let [w, h] = self.size;
        if dabs.one_edge() && self.edge.is_none() {
            self.edge = Some(vec![0.0; w * h]);
        }
        let from = self.painted.min(dabs.dabs.len());
        for (i, d) in dabs.dabs.iter().enumerate().skip(from) {
            let flow = dabs.dab_flow(i);
            masks::stamp_dab(*d, dabs.r, dabs.hard, w, h, |x, y, falloff| {
                let i = y * w + x;
                match &mut self.edge {
                    Some(edge) => masks::feather_dab(&mut self.build[i], &mut edge[i], falloff, flow),
                    None => self.build[i] = masks::accumulate(self.build[i], falloff, flow, dabs.density),
                }
            });
        }
        self.painted = dabs.dabs.len();
        masks::dabs_pixels(&dabs.dabs[from..], dabs.r, w, h)
    }

    /// What the stroke covers of pixel `i`.
    fn coverage(&self, i: usize) -> f32 {
        let density = (self.brush.settings.density / 100.0).clamp(0.0, 1.0) as f32;
        self.edge.as_ref().map_or(self.build[i], |edge| masks::stroke_coverage(self.build[i], edge[i], density))
    }

    /// Bring the texture up to date with the pixels of `cols` × `rows`.
    fn upload(&mut self, ctx: &egui::Context, (cols, rows): (Range<usize>, Range<usize>)) {
        let [w, h] = self.size;
        let fresh = self.texture.is_none();
        let (cols, rows) = if fresh { (0..w, 0..h) } else { (cols, rows) };
        if cols.is_empty() || rows.is_empty() {
            return;
        }
        let [r, g, b] = self.brush.colour;
        let tints: Vec<Color32> = (0..=TINT_ALPHA).map(|a| egui::Rgba::from_srgba_unmultiplied(r, g, b, a).into()).collect();
        let pixels = rows.clone().flat_map(|y| cols.clone().map(move |x| y * w + x));
        let pixels = pixels.map(|i| tints[(self.coverage(i).clamp(0.0, 1.0) * f32::from(TINT_ALPHA)).round() as usize]).collect();
        let image = ColorImage::new([cols.len(), rows.len()], pixels);
        match &mut self.texture {
            Some(texture) => texture.set_partial([cols.start, rows.start], image, TextureOptions::LINEAR),
            None => self.texture = Some(ctx.load_texture("mask-stroke", image, TextureOptions::LINEAR)),
        }
    }
}

#[cfg(test)]
mod tests {
    use li_raster::{GrayFrame, RgbFrame};
    use lightcraft_develop::{DevelopSettings, MaskShape};
    use lightcraft_geom::Point;
    use lightcraft_pipeline::geometry::Frame;

    use super::*;

    /// Painted a pointer sample at a time, the live stroke covers what the renderer gives the
    /// committed one, soft or hard, at any Flow, and with Auto Mask no
    /// more than it.
    #[test]
    fn the_live_stroke_covers_what_the_committed_one_does() {
        let (w, h) = (300, 200);
        let frame = Frame::new(w, h, &DevelopSettings::default(), true);
        let points = [(0.1, 0.2), (0.12, 0.21), (0.5, 0.6), (0.5, 0.6), (0.95, 0.4)].map(|(x, y)| Point::new(x, y));
        for (feather, flow, auto_mask) in [(100.0, 25.0, false), (50.0, 100.0, false), (0.0, 60.0, false), (100.0, 40.0, true)] {
            let stroke =
                |n: usize| BrushStroke { points: points[..n].to_vec(), size: 0.06, feather, flow, auto_mask, by_stroke: true, ..Default::default() };
            let brush = Brush {
                settings: BrushStroke { points: vec![], ..stroke(0) },
                to_px: frame.norm_to_out(w, h),
                px_per_long: frame.px_per_long(w),
                colour: [255, 0, 0],
            };
            let mut live = LiveStroke::new(brush, [w, h]);
            for n in 1..=points.len() {
                live.add(&stroke(n));
            }
            let shape = MaskShape::Brush { strokes: vec![stroke(points.len())] };
            let committed = masks::shape_alpha(&shape, &frame, w, h, &RgbFrame::new(w, h), &GrayFrame::new(w, h), 0.0);
            for (i, want) in committed.data.iter().enumerate() {
                let got = live.coverage(i);
                // the render also carries an Auto Mask stroke on to the photo's edges
                let same = if auto_mask { got <= want + 1e-4 } else { (got - want).abs() < 1e-4 };
                assert!(same, "feather {feather}, flow {flow}, auto {auto_mask}, pixel {i}: {got} vs {want}");
            }
            assert!((0..w * h).any(|i| live.coverage(i) > 0.2));
        }
    }
}
