//! The colour of the light over a whole picture, by grey-edge.
//!
//! Ported from Greycard's `auto_neutral` (`crates/greycard-core/src/color.rs`, GPL-3.0-or-later,
//! see `docs/PORTS.md`). Grey-edge (van de Weijer, Gevers and Gijsenij, "Edge-based color
//! constancy", 2007; darktable's colour calibration detects from image edges the same way): the
//! mean difference between neighbouring surfaces is grey, where grey-world takes the mean surface
//! to be. A big smooth sky or wall is a lot of pixels but few and faint edges, so it no longer
//! decides the answer by its area.

/// Below this fraction of the sensor's white a channel is noise.
const FLOOR: f64 = 0.005;
/// Above this fraction of its clip a channel has lost the ratio that says what the light was.
const CLIP: f64 = 0.95;
/// With fewer usable pixels than this there is no estimate; with fewer edges than this the usable
/// pixels themselves are the samples (grey-world).
const MIN_SAMPLES: usize = 300;
/// How far from the as-shot white a sample may be, in the log ratios of its channels, before the
/// first pass counts it at half.
const PRIOR_SPREAD: f64 = 0.25;
/// The width of the second pass's pull toward the first estimate, in the same units.
const GREY_SPREAD: f64 = 0.1;

/// The colour of the light in `pixels`, a linear picture `width` across in a space where white
/// balance is a gain per channel (a raw's camera space), as the pixel a neutral surface under it
/// would be.
///
/// `white` is the sensor's white level in that space and `clip` the level its channels clipped
/// at; `as_shot` is the camera's white as a pixel of the same space.
///
/// 1. Usable pixels have every channel above [`FLOOR`] of `white` and at most [`CLIP`] of `clip`.
/// 2. At each usable point whose right and lower neighbours are usable too, each channel's
///    gradient (the length of its two differences) is a sample. With fewer than [`MIN_SAMPLES`]
///    of them (a picture with no structure, or one column) the usable pixels are the samples.
/// 3. Their mean, each weighted `1 / (1 + (d / 0.25)^2)` by its log-ratio distance `d` from
///    `as_shot`, so a sample far off grey under the camera's own white counts for less.
/// 4. The mean again, each weighted `exp(-d^2 / (2 * 0.1^2))` by its distance from the first
///    estimate, so the result settles on the samples that estimate calls grey; when none is near
///    enough to weigh anything the first estimate stands.
///
/// The means are of the samples, not of their chromaticity, so a strong edge counts for more than
/// a faint one. `None` with fewer than [`MIN_SAMPLES`] usable pixels.
pub fn light(pixels: &[[f64; 3]], width: usize, white: f64, clip: f64, as_shot: [f64; 3]) -> Option<[f64; 3]> {
    let (floor, top) = (FLOOR * white, CLIP * clip);
    let grid: Vec<Option<[f64; 3]>> = pixels.iter().map(|&p| p.iter().all(|&v| v.is_finite() && v > floor && v <= top).then_some(p)).collect();
    let usable: Vec<[f64; 3]> = grid.iter().flatten().copied().collect();
    if usable.len() < MIN_SAMPLES {
        return None;
    }
    let edges = edges(&grid, width);
    let samples = if edges.len() >= MIN_SAMPLES { &edges } else { &usable };
    let prior = PRIOR_SPREAD * PRIOR_SPREAD;
    let first = weighted_mean(samples, |p| 1.0 / (1.0 + chroma2(p, as_shot) / prior))?;
    let spread = 2.0 * GREY_SPREAD * GREY_SPREAD;
    Some(weighted_mean(samples, |p| (-chroma2(p, first) / spread).exp()).unwrap_or(first))
}

/// A pixel's squared distance from `white` in log ratios (red and blue each over green, after
/// dividing by `white`): zero for any pixel of `white`'s colour, whatever its brightness.
fn chroma2(px: [f64; 3], white: [f64; 3]) -> f64 {
    let g = px[1] / white[1];
    let rg = (px[0] / white[0] / g).ln();
    let bg = (px[2] / white[2] / g).ln();
    rg * rg + bg * bg
}

/// The weighted mean of `samples`, or `None` when the weights add up to nothing.
fn weighted_mean(samples: &[[f64; 3]], weight: impl Fn([f64; 3]) -> f64) -> Option<[f64; 3]> {
    let (mut sum, mut total) = ([0.0f64; 3], 0.0f64);
    for &p in samples {
        let w = weight(p);
        total += w;
        for k in 0..3 {
            sum[k] += w * p[k];
        }
    }
    (total > 1e-12 && sum.iter().all(|&s| s > 0.0)).then(|| sum.map(|s| s / total))
}

/// Each channel's gradient on a grid `width` across, at every point whose right and lower
/// neighbours are there as well. A point where a channel does not change says nothing of the
/// light and is left out.
fn edges(grid: &[Option<[f64; 3]>], width: usize) -> Vec<[f64; 3]> {
    if width < 2 {
        return Vec::new();
    }
    let rows = grid.len() / width;
    let mut out = Vec::new();
    for y in 0..rows.saturating_sub(1) {
        for x in 0..width - 1 {
            let i = y * width + x;
            let (Some(a), Some(right), Some(below)) = (grid[i], grid[i + 1], grid[i + width]) else {
                continue;
            };
            let g: [f64; 3] = std::array::from_fn(|c| (right[c] - a[c]).hypot(below[c] - a[c]));
            if g.iter().all(|&v| v > 0.0) {
                out.push(g);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// [`light`] on `pixels` read as one column (grey-world over the usable pixels), sensor white
    /// and clip at one, as-shot at grey.
    fn plain(pixels: &[[f64; 3]]) -> Option<[f64; 3]> {
        light(pixels, 1, 1.0, 1.0, [1.0; 3])
    }

    /// A grey ramp from dark to bright under a light of colour `cast`, `n` pixels.
    fn cast_ramp(cast: [f64; 3], n: usize) -> Vec<[f64; 3]> {
        (0..n).map(|i| cast.map(|c| c * (0.02 + 0.6 * i as f64 / n as f64))).collect()
    }

    fn ratios(px: [f64; 3]) -> [f64; 2] {
        [px[0] / px[1], px[2] / px[1]]
    }

    /// Whether `got` names the light `cast` to within `tolerance` in each of red and blue over green.
    fn within(got: [f64; 3], cast: [f64; 3], tolerance: f64) -> bool {
        ratios(got).iter().zip(ratios(cast)).all(|(g, w)| (g / w - 1.0).abs() < tolerance)
    }

    #[test]
    fn finds_the_cast_of_a_grey_ramp() {
        let cast = [1.3, 1.0, 0.75];
        let got = plain(&cast_ramp(cast, 2000)).unwrap();
        assert!(within(got, cast, 0.01), "{got:?}");
    }

    #[test]
    fn is_not_dragged_by_a_big_blue_sky() {
        // Grey under a warm light, and a saturated blue sky that is most of the frame.
        let cast = [1.2, 1.0, 0.8];
        let mut pixels = cast_ramp(cast, 1200);
        for i in 0..2800 {
            let t = i as f64 / 2800.0;
            pixels.push([0.04 + 0.02 * t, 0.10 + 0.05 * t, 0.45 + 0.2 * t]);
        }
        let got = plain(&pixels).unwrap();
        assert!(within(got, cast, 0.03), "{got:?}");
        // Plain grey-world is far off, so the sky is big enough to matter.
        let n = pixels.len() as f64;
        let mean = [0, 1, 2].map(|k| pixels.iter().map(|p| p[k]).sum::<f64>() / n);
        assert!(!within(mean, cast, 0.2), "{mean:?}");
    }

    /// The light as the sensor sees it in [`land_under_sky`].
    const DAYLIGHT: [f64; 3] = [0.5, 1.0, 0.7];

    /// A frame 64 across under [`DAYLIGHT`]: the lower 20 rows grey ground of every lightness,
    /// changing from point to point, and above it a pale sky, brighter and most of the frame,
    /// smooth but for a faint fall from the horizon up.
    fn land_under_sky() -> Vec<[f64; 3]> {
        let sky = [0.85, 1.0, 1.35];
        (0..64 * 64)
            .map(|i| {
                let (x, y) = (i % 64, i / 64);
                if y < 44 {
                    let level = 0.45 + 0.1 * y as f64 / 44.0;
                    std::array::from_fn(|c| DAYLIGHT[c] * sky[c] * level)
                } else {
                    DAYLIGHT.map(|c| c * (0.05 + 0.25 * ((x * 7 + y * 13) % 11) as f64 / 10.0))
                }
            })
            .collect()
    }

    fn on_land(frame: &[[f64; 3]], width: usize) -> [f64; 3] {
        light(frame, width, 1.0, 1.0, [0.48, 1.0, 0.74]).unwrap()
    }

    #[test]
    fn reads_the_light_off_edges_not_a_big_sky() {
        let frame = land_under_sky();
        let got = on_land(&frame, 64);
        assert!(within(got, DAYLIGHT, 0.02), "{got:?}");
        // Read as pixels alone, even with both passes, the sky drags the light bluer than it is.
        let pixels = on_land(&frame, 1);
        assert!(!within(pixels, DAYLIGHT, 0.05), "{pixels:?}");
        assert!(ratios(pixels)[1] > ratios(DAYLIGHT)[1], "{pixels:?}");
    }

    #[test]
    fn leaves_out_edges_at_clipped_and_black_pixels() {
        // Glints dotted through the ground, green clipped and red and blue a little too strong,
        // with black noise beside them: each makes a strong edge near grey, and none counts.
        let mut frame = land_under_sky();
        let alone = on_land(&frame, 64);
        for y in 44..64 {
            for x in (y % 3..64).step_by(6) {
                frame[y * 64 + x] = if x % 4 == 1 { [0.004, 0.002, 0.003] } else { [DAYLIGHT[0] * 1.15, 1.0, DAYLIGHT[2] * 1.15] };
            }
        }
        let got = on_land(&frame, 64);
        assert!(within(got, alone, 0.01), "{got:?} {alone:?}");
    }

    #[test]
    fn wants_enough_of_the_picture() {
        let cast = [1.1, 1.0, 0.9];
        assert!(plain(&cast_ramp(cast, MIN_SAMPLES - 1)).is_none());
        assert!(plain(&cast_ramp(cast, MIN_SAMPLES)).is_some());
        // All highlight or all shadow is too little.
        let mut flat = vec![[0.001, 0.002, 0.001]; 5000];
        flat.extend(vec![[0.99; 3]; 5000]);
        assert!(plain(&flat).is_none());
    }
}
