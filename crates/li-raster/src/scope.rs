//! Scopes of a finished render, from its unquantized display values: the encoded output RGB in
//! the output space, before 8-bit quantization and dither. The CPU and GPU finishes sample the
//! same grid, so both feed identical positions to the same binning.

use li_color::space::OutputSpace;

use crate::Rgba8;
use crate::histogram::{Histogram, LumaWeights, RgbHistogram};
use crate::vectorscope::Vectorscope;

/// Most samples a render's scopes read; the grid stride grows with the image.
const BUDGET: usize = 1 << 17;

/// Every `stride`-th pixel of every `stride`-th row, numbered row-major.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScopeGrid {
    pub stride: usize,
    pub cols: usize,
    pub rows: usize,
}

impl ScopeGrid {
    pub fn new(width: usize, height: usize) -> Self {
        let stride = ((width.saturating_mul(height) as f64 / BUDGET as f64).sqrt().ceil() as usize).max(1);
        Self { stride, cols: width.div_ceil(stride), rows: height.div_ceil(stride) }
    }

    pub fn len(&self) -> usize {
        self.cols * self.rows
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The slot of pixel (`x`, `y`), if it is on the grid.
    pub fn slot(&self, x: usize, y: usize) -> Option<usize> {
        (x.is_multiple_of(self.stride) && y.is_multiple_of(self.stride)).then(|| (y / self.stride) * self.cols + x / self.stride)
    }
}

/// Histogram (luma weighted for `space`'s primaries) and vectorscope of opaque display samples.
/// Non-finite samples (slots a failed render never wrote) count in neither.
pub fn scopes(samples: &[[f32; 4]], space: OutputSpace) -> (Histogram, Vectorscope) {
    let weights = LumaWeights::new(space.luma().map(f64::from)).unwrap_or_default();
    (Histogram::of_rgb(&RgbHistogram::from_rgba_with_weights(samples, weights)), Vectorscope::from_rgba(samples))
}

/// Vectorscope of an 8-bit stand-in (a cached or quick image), read on the same grid.
pub fn vectorscope_of_rgba8(img: &Rgba8) -> Vectorscope {
    let grid = ScopeGrid::new(img.width, img.height);
    let samples: Vec<[f32; 4]> = img
        .data
        .chunks(img.width.max(1))
        .step_by(grid.stride)
        .flat_map(|row| row.iter().step_by(grid.stride))
        .map(|p| p.map(|v| f32::from(v) / 255.0))
        .collect();
    Vectorscope::from_rgba(&samples)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_stays_within_budget_and_numbers_its_points() {
        for (w, h) in [(1, 1), (300, 200), (6000, 4000), (8192, 3)] {
            let g = ScopeGrid::new(w, h);
            assert!(g.len() <= BUDGET + g.cols + g.rows, "{w}x{h}: {g:?}");
            let on_grid = (0..h).flat_map(|y| (0..w).map(move |x| (x, y))).filter_map(|(x, y)| g.slot(x, y)).count();
            if w * h < 1_000_000 {
                assert_eq!(on_grid, g.len(), "{w}x{h}");
            }
        }
        let g = ScopeGrid::new(1000, 1000);
        assert_eq!(g.stride, 3);
        assert_eq!((g.slot(0, 0), g.slot(3, 0), g.slot(0, 3), g.slot(1, 0)), (Some(0), Some(1), Some(g.cols), None));
    }

    #[test]
    fn histogram_luma_follows_the_output_primaries_and_skips_unwritten_slots() {
        let green = [0.0, 1.0, 0.0, 1.0];
        let (srgb, _) = scopes(&[green], OutputSpace::Srgb);
        let (rec2020, scope) = scopes(&[green, [f32::NAN; 4]], OutputSpace::Rec2020);
        assert_eq!(srgb.luma[182], 1);
        assert_eq!(rec2020.luma[173], 1);
        assert_eq!((rec2020.total, scope.samples), (1, 1));
    }
}
