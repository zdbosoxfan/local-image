//! The crop model.
//!
//! The image (w × h pixels after orientation) is rotated by `angle` about its centre. The crop is an
//! axis-aligned rectangle in that rotated frame, stored *normalized* to the image size
//! (`x / w`, `y / h`), so it is independent of preview resolution. The crop must stay inside the
//! rotated image (Lightroom's "Constrain to image").

use serde::{Deserialize, Serialize};

use crate::{Affine, Point, Rect, Vec2};

/// The smallest crop side, as a fraction of the photo's shorter side: what a drag of the crop
/// tool can make, and the least `crop.set` takes (below it an export comes out 1×1).
pub const MIN_CROP_FRACTION: f64 = 0.02;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct CropGeometry {
    /// Normalized crop rectangle in the rotated frame (0..1 when angle = 0).
    pub rect: Rect,
    /// Straighten angle in degrees, clockwise positive, −45..45.
    pub angle: f64,
}

impl Default for CropGeometry {
    fn default() -> Self {
        Self { rect: Rect::UNIT, angle: 0.0 }
    }
}

impl CropGeometry {
    pub fn is_identity(&self) -> bool {
        self.angle == 0.0 && self.rect == Rect::UNIT
    }

    /// Crop rectangle in pixels of the rotated frame for an image of `w × h`.
    pub fn rect_px(&self, w: f64, h: f64) -> Rect {
        self.rect.scale(w, h)
    }

    /// Transform from *output* (cropped) pixel coordinates to *source* (oriented image) pixel
    /// coordinates, for an output of `out_w × out_h` pixels rendered from a `w × h` source.
    pub fn output_to_source(&self, w: f64, h: f64, out_w: f64, out_h: f64) -> Affine {
        let r = self.rect_px(w, h);
        // output -> crop rect in rotated frame
        let to_rot = Affine::translate(Vec2::new(r.x0, r.y0)) * Affine::scale(r.width() / out_w, r.height() / out_h);
        // rotated frame -> source: inverse rotation about the image centre
        let c = Point::new(w / 2.0, h / 2.0);
        Affine::rotate_about(-self.angle.to_radians(), c) * to_rot
    }

    /// The crop on whole pixels of a `w × h` image when it is unrotated, as Lightroom crops: a
    /// full-size render then copies pixels instead of interpolating them at the crop's sub-pixel
    /// phase. Position and size round separately, so moving a crop never changes its size. A
    /// rotated crop is returned as is.
    pub fn snapped(&self, w: f64, h: f64) -> CropGeometry {
        if self.angle != 0.0 || !(w >= 1.0 && h >= 1.0) {
            return *self;
        }
        let axis = |a: f64, b: f64, n: f64| {
            if !(a.is_finite() && b.is_finite()) {
                return (a, b);
            }
            let len = ((b - a) * n).round().clamp(0.0, n);
            let lo = (a * n).round().clamp(0.0, n - len);
            (lo / n, (lo + len) / n)
        };
        let (x0, x1) = axis(self.rect.x0, self.rect.x1, w);
        let (y0, y1) = axis(self.rect.y0, self.rect.y1, h);
        CropGeometry { rect: Rect::new(x0, y0, x1, y1), angle: self.angle }
    }

    /// This crop with values no crop tool can produce taken out, for settings read from a file or an
    /// agent: the angle within ±45° (not finite: 0), and the rect clipped to the bounding box of the
    /// image turned by that angle, which holds every crop that stays on the photo, so a real crop is
    /// unchanged while one reaching far past the photo can no longer make a full-size output of
    /// billions of pixels. A rect with nothing left (reversed, or not finite) is the whole frame.
    pub fn bounded(&self, w: f64, h: f64) -> CropGeometry {
        let angle = if self.angle.is_finite() { self.angle.clamp(-45.0, 45.0) } else { 0.0 };
        let (sin, cos) = angle.to_radians().sin_cos();
        let (bw, bh) = (w * cos.abs() + h * sin.abs(), w * sin.abs() + h * cos.abs());
        let bbox = Rect::from_center(Point::new(w / 2.0, h / 2.0), bw, bh);
        let r = self.rect_px(w, h);
        let finite = [r.x0, r.y0, r.x1, r.y1].iter().all(|v| v.is_finite());
        let inside = r.x0 >= bbox.x0 && r.y0 >= bbox.y0 && r.x1 <= bbox.x1 && r.y1 <= bbox.y1;
        let ordered = r.x0 <= r.x1 && r.y0 <= r.y1;
        if finite && inside && ordered {
            // left exactly as stored: a round trip through pixels would change its last bits
            return CropGeometry { rect: self.rect, angle };
        }
        let rect = if finite { r.intersect(&bbox) } else { Rect::new(0.0, 0.0, 0.0, 0.0) };
        let rect = if rect.is_empty() || w <= 0.0 || h <= 0.0 { Rect::UNIT } else { rect.scale(1.0 / w, 1.0 / h) };
        CropGeometry { rect, angle }
    }

    /// Whether every crop corner lies within the rotated image.
    pub fn is_within_image(&self, w: f64, h: f64) -> bool {
        let r = self.rect_px(w, h);
        let back = Affine::rotate_about(-self.angle.to_radians(), Point::new(w / 2.0, h / 2.0));
        r.corners().iter().all(|p| {
            let q = back.apply(*p);
            q.x >= -1e-6 * w && q.y >= -1e-6 * h && q.x <= w * (1.0 + 1e-6) && q.y <= h * (1.0 + 1e-6)
        })
    }

    /// This crop turned to `angle_deg` on a `w × h` image: kept if it still fits, else the largest
    /// crop of its aspect that does. A crop that is the largest of its aspect at its own angle stays
    /// the largest, so one a turn shrank grows back as the angle returns.
    pub fn with_angle(&self, angle_deg: f64, w: f64, h: f64) -> CropGeometry {
        let r = self.rect_px(w, h);
        // an empty crop has no aspect to keep: the photo's own
        let aspect = Some(r.width() / r.height()).filter(|a| a.is_finite() && *a > 0.0);
        let own = self.rect;
        let largest = crop_fit_angle(w, h, self.angle, aspect).rect;
        let is_largest =
            [(own.x0, largest.x0), (own.y0, largest.y0), (own.x1, largest.x1), (own.y1, largest.y1)].iter().all(|(a, b)| (a - b).abs() < 1e-9);
        let turned = CropGeometry { rect: own, angle: angle_deg };
        if !is_largest && turned.is_within_image(w, h) { turned } else { crop_fit_angle(w, h, angle_deg, aspect) }
    }

    /// Shrink the crop (about its centre, keeping aspect) and then shift it until it fits inside the
    /// rotated image.
    pub fn constrained(&self, w: f64, h: f64) -> CropGeometry {
        if self.is_within_image(w, h) {
            return *self;
        }
        let r = self.rect_px(w, h);
        // Try moving towards the image centre first.
        let c = Point::new(w / 2.0, h / 2.0);
        let mut best = *self;
        for i in 1..=32 {
            let t = i as f64 / 32.0;
            let nc = r.center().lerp(c, t);
            let cand = CropGeometry { rect: Rect::from_center(nc, r.width(), r.height()).scale(1.0 / w, 1.0 / h), angle: self.angle };
            if cand.is_within_image(w, h) {
                return cand;
            }
            best = cand;
        }
        // Then shrink around the centre.
        let s = max_inscribed_scale(w, h, self.angle, r.width(), r.height());
        let nr = Rect::from_center(c, r.width() * s, r.height() * s);
        let _ = best;
        CropGeometry { rect: nr.scale(1.0 / w, 1.0 / h), angle: self.angle }
    }
}

/// Largest scale `s` such that a centred `cw·s × ch·s` rectangle fits inside a `w × h` image rotated
/// by `angle_deg` about its centre.
pub fn max_inscribed_scale(w: f64, h: f64, angle_deg: f64, cw: f64, ch: f64) -> f64 {
    let a = angle_deg.to_radians().abs();
    let (s, c) = a.sin_cos();
    // Half extents of the crop must satisfy, in the image frame (rotated back):
    // |x| c + |y| s <= w/2 and |x| s + |y| c <= h/2 for the crop corner (x, y) = (cw/2, ch/2)·scale.
    let (hx, hy) = (cw / 2.0, ch / 2.0);
    let s1 = (w / 2.0) / (hx * c + hy * s);
    let s2 = (h / 2.0) / (hx * s + hy * c);
    s1.min(s2)
}

/// The biggest crop of the image's own aspect (or `aspect` if given) that fits at `angle_deg`.
pub fn crop_fit_angle(w: f64, h: f64, angle_deg: f64, aspect: Option<f64>) -> CropGeometry {
    let a = aspect.unwrap_or(w / h);
    let base = Rect::new(0.0, 0.0, w, h).fit_aspect(a);
    let s = max_inscribed_scale(w, h, angle_deg, base.width(), base.height()).min(1.0);
    let r = Rect::from_center(Point::new(w / 2.0, h / 2.0), base.width() * s, base.height() * s);
    CropGeometry { rect: r.scale(1.0 / w, 1.0 / h), angle: angle_deg }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `bounded` leaves every crop that stays on the photo exactly as it was, and clips one reaching
    /// far past it to the turned photo's bounding box.
    #[test]
    fn bounded_keeps_real_crops_and_clips_the_rest() {
        for (w, h) in [(6000.0, 4000.0), (4000.0, 6000.0), (9000.0, 1000.0)] {
            for angle in [-45.0, -12.5, 0.0, 0.1, 7.0, 45.0] {
                for aspect in [None, Some(1.0), Some(3.0), Some(0.25)] {
                    let real = crop_fit_angle(w, h, angle, aspect);
                    assert_eq!(real.bounded(w, h), real, "{w}x{h} {angle} {aspect:?}");
                }
            }
            assert_eq!(CropGeometry::default().bounded(w, h), CropGeometry::default());
        }
        let (w, h) = (6000.0, 4000.0);
        let wild = CropGeometry { rect: Rect::new(0.0, 0.0, 1000.0, 1000.0), angle: 5.0 };
        let b = wild.bounded(w, h).rect_px(w, h);
        assert!(b.width() <= w * 1.5 && b.height() <= h * 1.5, "{b:?}");
        assert_eq!(CropGeometry { rect: Rect::UNIT, angle: 400.0 }.bounded(w, h).angle, 45.0);
        assert_eq!(CropGeometry { rect: Rect::UNIT, angle: f64::NAN }.bounded(w, h).angle, 0.0);
        let nan = CropGeometry { rect: Rect::new(f64::NAN, 0.0, 1.0, 1.0), angle: 3.0 }.bounded(w, h);
        assert_eq!(nan.rect, Rect::UNIT);
        // a crop entirely off the turned photo has nothing left: the whole frame
        let off = CropGeometry { rect: Rect::new(50.0, 50.0, 60.0, 60.0), angle: 10.0 }.bounded(w, h);
        assert_eq!(off.rect, Rect::UNIT);
        // a reversed rect inside the photo is the whole frame, never a negative size
        let reversed = CropGeometry { rect: Rect::new(0.8, 0.2, 0.2, 0.8), angle: 0.0 }.bounded(w, h);
        assert_eq!(reversed.rect, Rect::UNIT);
        let flipped = CropGeometry { rect: Rect::new(0.2, 0.8, 0.8, 0.2), angle: 3.0 }.bounded(w, h);
        assert_eq!(flipped.rect, Rect::UNIT);
        // a zero-size crop is left as it was
        let line = CropGeometry { rect: Rect::new(0.5, 0.2, 0.5, 0.8), angle: 0.0 };
        assert_eq!(line.bounded(w, h), line);
    }

    #[test]
    fn identity_maps_pixels() {
        let c = CropGeometry::default();
        let t = c.output_to_source(400.0, 300.0, 400.0, 300.0);
        let p = t.apply(Point::new(10.0, 20.0));
        assert!((p.x - 10.0).abs() < 1e-9 && (p.y - 20.0).abs() < 1e-9);
    }

    #[test]
    fn unrotated_crops_snap_to_whole_pixels() {
        let snap = |r: Rect| CropGeometry { rect: r, angle: 0.0 }.snapped(2000.0, 1000.0).rect_px(2000.0, 1000.0);
        let r = snap(Rect::new(0.4 / 2000.0, 0.2004, 1500.4 / 2000.0, 0.8));
        for (v, want) in [(r.x0, 0.0), (r.x1, 1500.0), (r.y0, 200.0), (r.y1, 800.0)] {
            assert!((v - want).abs() < 1e-9, "{r:?}");
        }
        // moving the crop by a fraction of a pixel never changes its size
        for dx in [0.0, 0.3, 0.5, 0.7, 1.49] {
            let r = snap(Rect::new((10.0 + dx) / 2000.0, 0.0, (1510.4 + dx) / 2000.0, 1.0));
            assert!((r.width() - 1500.0).abs() < 1e-9 && (r.x0 - r.x0.round()).abs() < 1e-9, "{dx}: {r:?}");
        }
        // a crop hanging over the edge stays inside, the whole frame is untouched, a rotated crop is kept
        let r = snap(Rect::new(0.9, -0.0004, 1.0002, 0.5));
        assert!(r.x1 <= 2000.0 + 1e-9 && r.y0 >= 0.0 && (r.width() - 200.0).abs() < 1e-9, "{r:?}");
        assert_eq!(CropGeometry::default().snapped(2000.0, 1000.0), CropGeometry::default());
        let rotated = CropGeometry { rect: Rect::new(0.1003, 0.1, 0.9, 0.9), angle: 2.0 };
        assert_eq!(rotated.snapped(2000.0, 1000.0), rotated);
    }

    #[test]
    fn rotated_fit_is_inside() {
        for ang in [-45.0, -10.0, 0.0, 3.5, 30.0, 45.0] {
            let c = crop_fit_angle(600.0, 400.0, ang, None);
            assert!(c.is_within_image(600.0, 400.0), "{ang}");
            // and maximal: 1% bigger does not fit (except angle 0 where it equals the image)
            let big = CropGeometry { rect: Rect::from_center(c.rect.center(), c.rect.width() * 1.01, c.rect.height() * 1.01), angle: ang };
            assert!(!big.is_within_image(600.0, 400.0), "{ang}");
        }
    }

    #[test]
    fn a_fitted_crop_grows_back_as_the_angle_returns() {
        // the widths of the largest 3:2 crop of a 600 × 400 image at each angle
        let start = crop_fit_angle(600.0, 400.0, 30.0, None);
        for (angle, width) in [(20.0, 413.017532), (10.0, 481.819342), (0.0, 600.0)] {
            let c = start.with_angle(angle, 600.0, 400.0);
            assert!((c.rect_px(600.0, 400.0).width() - width).abs() < 1e-6, "{angle}°: {c:?}");
        }
        // a smaller crop is one the user drew: it is kept, not grown
        let drawn = CropGeometry { rect: Rect::new(0.4, 0.4, 0.6, 0.6), angle: 30.0 };
        assert_eq!(drawn.with_angle(0.0, 600.0, 400.0), CropGeometry { rect: drawn.rect, angle: 0.0 });
    }

    #[test]
    fn an_empty_crop_turned_off_the_photo_becomes_the_largest_of_the_photos_shape() {
        let empty = CropGeometry { rect: Rect::new(0.0, 0.0, 0.0, 0.0), angle: 0.0 };
        let r = empty.with_angle(10.0, 600.0, 400.0).rect_px(600.0, 400.0);
        assert!((r.width() - 481.819342).abs() < 1e-6 && (r.height() - 321.212895).abs() < 1e-6, "{r:?}");
    }

    #[test]
    fn constrain_pulls_crop_inside() {
        let c = CropGeometry { rect: Rect::new(0.5, 0.5, 1.4, 1.2), angle: 12.0 };
        let k = c.constrained(300.0, 200.0);
        assert!(k.is_within_image(300.0, 200.0));
    }

    #[test]
    fn half_crop_maps_to_centre_quadrant() {
        let c = CropGeometry { rect: Rect::new(0.25, 0.25, 0.75, 0.75), angle: 0.0 };
        let t = c.output_to_source(100.0, 100.0, 50.0, 50.0);
        let p = t.apply(Point::new(0.0, 0.0));
        assert!((p.x - 25.0).abs() < 1e-9 && (p.y - 25.0).abs() < 1e-9);
    }
}
