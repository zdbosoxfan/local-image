//! The finished picture's display values on the scope grid ([`li_raster::scope`]), collected while
//! the per-pixel stage writes the picture, so the scopes never read the dithered 8-bit result.

use std::sync::atomic::{AtomicU32, Ordering};

use li_raster::Histogram;
use li_raster::scope::ScopeGrid;
use li_raster::vectorscope::Vectorscope;

use crate::output::OutputSpace;

pub(crate) struct ScopeSamples {
    grid: ScopeGrid,
    /// f32 bits per channel; NaN until written, so a slot the finish never reached counts nowhere.
    values: Vec<[AtomicU32; 3]>,
}

impl ScopeSamples {
    pub(crate) fn new(width: usize, height: usize) -> Self {
        let grid = ScopeGrid::new(width, height);
        Self { grid, values: (0..grid.len()).map(|_| [(); 3].map(|_| AtomicU32::new(f32::NAN.to_bits()))).collect() }
    }

    /// Record pixel (`x`, `y`)'s encoded output value if it is on the grid. Each slot belongs to
    /// one pixel, so parallel rows never write the same one.
    pub(crate) fn put(&self, x: usize, y: usize, rgb: [f32; 3]) {
        if let Some(slot) = self.grid.slot(x, y).and_then(|i| self.values.get(i)) {
            for (value, c) in slot.iter().zip(rgb) {
                value.store(c.to_bits(), Ordering::Relaxed);
            }
        }
    }

    /// Histogram and vectorscope of the collected values, read after the finish has joined.
    pub(crate) fn scopes(&self, space: OutputSpace) -> (Histogram, Vectorscope) {
        let samples: Vec<[f32; 4]> = self
            .values
            .iter()
            .map(|slot| {
                let [r, g, b] = slot.each_ref().map(|c| f32::from_bits(c.load(Ordering::Relaxed)));
                [r, g, b, 1.0]
            })
            .collect();
        li_raster::scope::scopes(&samples, space)
    }
}

#[cfg(test)]
mod tests {
    use li_raster::{Histogram, RgbFrame};
    use lightcraft_develop::DevelopSettings;

    use crate::{OutputSpace, RenderRequest, SourceInfo, render};

    fn peak(bins: &[u32]) -> usize {
        (0..bins.len()).max_by_key(|&i| bins[i]).unwrap_or(0)
    }

    /// A green patch viewed in Rec.2020: the histogram's luma uses Rec.2020 weights on the
    /// unquantized values, not the 8-bit image's sRGB integer luma.
    #[test]
    fn rec2020_view_histogram_is_not_the_srgb_8_bit_one() {
        let src = RgbFrame::from_fn(64, 64, |_, _| [0.0, 0.3, 0.0]);
        let req = RenderRequest { space: OutputSpace::Rec2020, ..RenderRequest::fit(64, 64) };
        let r = render(&src, &SourceInfo::default(), &DevelopSettings::default(), &req);
        let n = r.image.data.len() as f32;
        let mean = [0, 1, 2].map(|c| r.image.data.iter().map(|p| f32::from(p[c])).sum::<f32>() / n);
        let rec2020 = OutputSpace::Rec2020.luma().iter().zip(mean).map(|(w, v)| w * v).sum::<f32>();
        let eight_bit = Histogram::of_srgb8(&r.image);
        assert!((peak(&r.histogram.luma) as f32 - rec2020).abs() <= 1.5, "{} vs {rec2020}", peak(&r.histogram.luma));
        assert!(peak(&eight_bit.luma).abs_diff(peak(&r.histogram.luma)) >= 3, "the 8-bit sRGB luma lands elsewhere");
        assert_eq!(r.histogram.total as usize, r.image.data.len());
        assert_eq!(r.vectorscope.samples as usize, r.image.data.len());
    }
}
