//! Estimate the Camera look of any decoded raw from its own JPEG. Colour and luminance are fitted separately; the JPEG supplies correspondences only,
//! never output pixels or a replacement for RAW editing.
//! A global matrix can't follow the camera's hue-dependent rendering (the best matrix rendered a
//! lime shirt olive that the camera kept lime): a hue/saturation table fitted to the residuals
//! (applied like a DNG `ProfileHueSatMap`) corrects that when it also improves the held-out pixels.
use li_color::perceptual::oklab_from_2020;
use li_color::{D50, D65, Mat3, PROPHOTO, REC2020, bradford, luminance_2020};
use li_raster::RgbFrame;
use li_raster::resample::Filter;
use lightcraft_pipeline::tone::{CameraTone, ToneMap};
use lightcraft_raw::{RawFormat, RawImage, color::CameraTransform, profile::HsvTable};

#[derive(Clone, Debug)]
pub(crate) struct CameraLook {
    pub matrix: Mat3,
    pub tone: CameraTone,
    /// Hue/saturation correction after `matrix`, in linear ProPhoto RGB (DNG `ProfileHueSatMap`).
    pub hue_sat: Option<HsvTable>,
}

/// Long edge of the sensor/JPEG proxy a single photo's look is fitted on (the acceptance gates
/// below were set at this size).
const PROXY: usize = 96;
/// Long edge of the proxies pooled for a camera profile: small objects (a shirt) get 4× the samples.
pub(crate) const PROFILE_PROXY: usize = 192;

/// Raw formats whose decoder supplies vendor white-balance multipliers but no camera colour matrix:
/// their starting look is fitted to the file's own JPEG, and white balance is relative to the
/// as-shot look. The catalog's `Photo::relative_wb` matches the
/// same formats by file extension.
pub(crate) fn file_local_look(format: RawFormat) -> bool {
    matches!(format, RawFormat::Arw | RawFormat::Nef | RawFormat::Nrw | RawFormat::Rw2)
}

pub(crate) fn fit_preview(
    raw: &RawImage,
    bytes: &[u8],
    transform: &CameraTransform,
    lens: Option<&lightcraft_develop::EmbeddedLens>,
) -> Option<CameraLook> {
    let (sensor, reference) = proxies(raw, bytes, transform, PROXY, lens)?;
    // A camera profile pooled from many photos knows colours this photo shows too little of;
    // only the tone and chroma curves are fitted per photo (DRO and picture styles vary).
    let profile = raw.metadata.model.as_deref().and_then(crate::camera_profiles::get);
    let profile_colour = profile
        .as_ref()
        .filter(|_| transform.matrix_is_fallback)
        .and_then(|p| Some((p.matrix().mul(&transform.matrix.inverse()?), p.hue_sat.clone())));
    let colour = if transform.matrix_is_fallback { profile_colour.clone() } else { Some((Mat3::IDENTITY, None)) };
    let fitted = fit_pairs_with(&sensor, &reference, colour);
    let look = with_profile_colour(fitted, profile_colour, || {
        lightcraft_pipeline::basecurves::camera(raw.metadata.make.as_deref().unwrap_or_default(), raw.metadata.model.as_deref().unwrap_or_default())
    })?;
    if lightcraft_pipeline::profiling() {
        log::debug!(
            "[profile] {:?} camera look: {:?}, {:?}, hue/sat table {}, camera profile {}",
            raw.format,
            look.matrix.0,
            look.tone,
            look.hue_sat.is_some(),
            profile.is_some()
        );
    }
    Some(look)
}

/// `fitted`, the photo's own look, or when its JPEG is too dark or too colourless to fit one, its camera profile's
/// `colour` with the `maker` base curve (the curve the Camera look has without a fit), so that an underexposed
/// photo pushed back up does not lose the profile's colour to the generic camera matrix.
fn with_profile_colour(
    fitted: Option<CameraLook>,
    colour: Option<(Mat3, Option<HsvTable>)>,
    maker: impl FnOnce() -> Option<CameraTone>,
) -> Option<CameraLook> {
    fitted.or_else(|| {
        let (matrix, hue_sat) = colour?;
        Some(CameraLook { matrix, tone: maker()?, hue_sat })
    })
}

/// Same-size proxies of the sensor (white-balanced, baseline exposure, through `transform`'s
/// matrix: the generic camera ≈ sRGB model) and of the file's embedded camera JPEG (linear Rec.2020).
fn proxies(
    raw: &RawImage,
    bytes: &[u8],
    transform: &CameraTransform,
    size: usize,
    lens: Option<&lightcraft_develop::EmbeddedLens>,
) -> Option<(RgbFrame, RgbFrame)> {
    let jpeg = lightcraft_raw::embedded_preview(bytes)?;
    let edge = (2 * size).max(384) as u32;
    let decoded = lightcraft_codecs::decode(&jpeg, lightcraft_codecs::DecodeOptions { max_size: Some((edge, edge)), max_pixels: 64_000_000 }).ok()?;
    let mut reference = decoded.into_working();
    let (a, crop) = (raw.active_area, raw.crop.clipped(raw.active_area.width, raw.active_area.height));
    if crop.width == 0 || crop.height == 0 || reference.width == 0 || reference.height == 0 {
        return None;
    }
    let matches = |w: usize, h: usize, rw: usize, rh: usize| (rw as f64 / rh as f64 / (w as f64 / h as f64) - 1.0).abs() <= 0.02;
    if !matches(crop.width, crop.height, reference.width, reference.height) {
        // Panasonic previews show the whole active area while the default crop is the in-camera aspect ratio
        if !matches(a.width, a.height, reference.width, reference.height) {
            return None;
        }
        let (sx, sy) = (reference.width as f64 / a.width as f64, reference.height as f64 / a.height as f64);
        let (x, y) = ((crop.x as f64 * sx).round() as usize, (crop.y as f64 * sy).round() as usize);
        let (w, h) = ((crop.width as f64 * sx).round() as usize, (crop.height as f64 * sy).round() as usize);
        if w < 16 || h < 16 || x + w > reference.width || y + h > reference.height {
            return None;
        }
        reference = reference.into_crop(x, y, w, h);
    }
    // Fixed, bounded proxy: the selected look cannot depend on thumbnail/export resolution.
    let k = (crop.width.max(crop.height).div_ceil(edge as usize).max(2)).div_ceil(2) * 2;
    let sensor = sensor_proxy(raw, k, edge as usize)?.into_oriented(raw.orientation);
    let sensor = corrected_proxy(&sensor, lens);
    let mut sensor = sensor.fit(size, size, Filter::Box);
    let reference = reference.into_oriented(raw.orientation).fit(sensor.width, sensor.height, Filter::Box);
    let gain = 2f32.powf(transform.baseline_exposure as f32);
    let tables = lightcraft_raw::profile::ProfileTables::new_weighted(
        &raw.color.profile,
        lightcraft_raw::color::illuminant_weights(&raw.color, transform.white_xy),
    );
    sensor.map_in_place(|p| {
        let p = transform.matrix.apply_f32(std::array::from_fn(|i| p[i] * transform.wb[i]));
        tables.as_ref().map_or_else(|| p.map(|v| v * gain), |t| t.apply(p, gain))
    });
    Some((sensor, reference))
}

/// Colour training pairs of one raw for a camera profile: white-balanced camera RGB (with the
/// baseline exposure) → its camera JPEG (linear Rec.2020). `None` for formats with their own
/// colour matrices, other files or unusable previews.
pub(crate) fn profile_pairs(raw: &RawImage, bytes: &[u8]) -> Option<Vec<([f64; 3], [f64; 3])>> {
    if !file_local_look(raw.format) || lightcraft_raw::color::has_matrix(&raw.color) {
        return None;
    }
    let transform = lightcraft_raw::color::camera_transform(raw, lightcraft_raw::color::as_shot_white_xy(raw));
    let lens = crate::files::embedded_lens(&raw.info());
    let (sensor, reference) = proxies(raw, bytes, &transform, PROFILE_PROXY, lens.as_ref())?;
    let to_camera = transform.matrix.inverse()?;
    let (pairs, _) = collect_pairs(&sensor, &reference)?;
    Some(pairs.into_iter().map(|(x, y)| (to_camera.apply(x), y)).collect())
}

/// A camera profile's colour model (matrix from white-balanced camera RGB, hue/saturation table)
/// fitted to pairs pooled from many photos.
pub(crate) fn fit_profile(pairs: &[([f64; 3], [f64; 3])]) -> Option<(Mat3, Option<HsvTable>)> {
    let (matrix, _) = fit_matrix(pairs, false)?;
    Some((matrix, fit_hue_sat(pairs, &matrix)))
}

fn sensor_proxy(raw: &RawImage, k: usize, edge: usize) -> Option<RgbFrame> {
    let unbaked = (raw.opcodes.list3.iter().any(crate::files::is_lens_opcode) && crate::files::embedded_lens(&raw.info()).is_some()).then(|| {
        let mut source = raw.clone();
        source.opcodes.list3.retain(|op| !crate::files::is_lens_opcode(op));
        source
    });
    let raw = unbaked.as_ref().unwrap_or(raw);
    Some(match raw.develop_binned(k, 0.99).ok()? {
        Some(sensor) => sensor,
        None if raw.cpp == 3 && raw.cfa.is_none() => raw.develop(lightcraft_raw::Method::Bilinear).ok()?.fit(edge, edge, Filter::Box),
        None => return None,
    })
}

// This proxy is camera RGB: correcting it before the colour matrix prevents
// lens shading/geometry from being fitted into the global colour/tone look.
fn corrected_proxy(sensor: &RgbFrame, lens: Option<&lightcraft_develop::EmbeddedLens>) -> RgbFrame {
    let Some(lens) = lens else { return sensor.clone() };
    let mut settings = lightcraft_develop::DevelopSettings::default();
    settings.optics.lens_profile = true;
    lightcraft_pipeline::geometry::Frame::with_lens(sensor.width, sensor.height, &settings, false, Some(lens)).sample(
        sensor,
        sensor.width,
        sensor.height,
    )
}

/// A fit must cut the held-out squared error to below this share of the fallback's.
const MIN_IMPROVEMENT: f64 = 0.7;
/// ...and stay within this per-channel RMS of the camera JPEG (linear display values). On public
/// raw.pixls.us samples (eight Sony bodies) good fits that still beat the fallback 1.5–3× landed
/// at 0.065–0.093 (camera local tone, vignetting and lens processing that a global matrix + curve
/// cannot follow): visibly better renders that 0.055 rejected.
const MAX_HOLDOUT_RMS: f64 = 0.10;

fn luma(p: [f64; 3]) -> f64 {
    li_color::luminance_2020_f64(p)
}

/// The finish stage's tone map and chroma curve (`lightcraft_pipeline::finish`).
fn displayed(scene: [f64; 3], tone: &ToneMap) -> [f64; 3] {
    lightcraft_pipeline::tone2::tone_px(tone, &tone.method(), scene.map(|v| v as f32)).map(f64::from)
}

#[cfg(test)]
fn fit_pairs(sensor: &RgbFrame, reference: &RgbFrame) -> Option<CameraLook> {
    fit_pairs_with(sensor, reference, None)
}

/// Training pairs (sensor → JPEG, unclipped midtones) and the wider set including highlights
/// (for the chroma curve); `None` when too few valid pixels remain. A known colour matrix also permits a neutral-only fit.
type Pairs = Vec<([f64; 3], [f64; 3])>;
fn collect_pairs(sensor: &RgbFrame, reference: &RgbFrame) -> Option<(Pairs, Pairs)> {
    if (sensor.width, sensor.height) != (reference.width, reference.height) || sensor.data.len() != reference.data.len() {
        return None;
    }
    let mut pairs = Vec::new();
    // Highlights too (camera JPEGs bleach colours toward white there), for the chroma curve only.
    let mut bright = Vec::new();
    for (input, output) in sensor.data.iter().zip(&reference.data) {
        let y = luminance_2020(*output);
        if !input.iter().all(|v| v.is_finite() && *v > 0.001 && *v < 1.5) || !output.iter().all(|v| v.is_finite() && *v >= 0.0) {
            continue;
        }
        if (0.015..=1.0).contains(&y) {
            bright.push((input.map(f64::from), output.map(f64::from)));
        }
        if !output.iter().all(|v| *v > 0.004 && *v < 0.98) || !(0.015..0.85).contains(&y) {
            continue;
        }
        pairs.push((input.map(f64::from), output.map(f64::from)));
    }
    (pairs.len() >= 256).then_some((pairs, bright))
}

/// How many times a row's own weight must exceed any positive weight of another channel's input
/// ([`plausible_matrix`]). Refused fits measured 0.87 to 1.15 on their blue rows and turned oranges magenta or
/// greens blue; a Canon EOS 6D fit that renders a turquoise scene like its camera JPEG has 2.08.
const MIN_OWN_TO_CROSS: f64 = 1.5;

/// Whether a matrix fitted to camera JPEGs can be a camera's colour: in every row the channel's own input weighs
/// at least [`MIN_OWN_TO_CROSS`] times any other channel's positive weight. A fit on a proxy with few saturated
/// colours can pass the holdout gates with a row such as blue = 2.97·R - 4.50·G + 2.57·B, which gives a saturated
/// orange as much blue as red.
pub(crate) fn plausible_matrix(m: &Mat3) -> bool {
    (0..3).all(|r| (0..3).all(|c| c == r || m.0[r][c] <= 0.0 || m.0[r][r] >= MIN_OWN_TO_CROSS * m.0[r][c]))
}

/// How much a matrix tints grey: the largest over the smallest row sum, i.e. of the channels of the image of
/// (1, 1, 1). 1 is neutral; infinite when a row sum is not positive or not finite.
fn neutral_tint(m: &Mat3) -> f64 {
    let sums = m.0.map(|row| row.iter().sum::<f64>());
    let (min, max) = sums.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), &v| (lo.min(v), hi.max(v)));
    if sums.iter().all(|v| v.is_finite()) && min > 0.0 { max / min } else { f64::INFINITY }
}

/// The largest [`neutral_tint`] a single photo's fit keeps without anchoring grey. Camera JPEGs render greys neutral
/// at the as-shot white the fit trains on, so a good fit is near 1: a Nikon Z 7II photo's 1.013, pooled profiles 1.010
/// to 1.070. A Sony ILCE-7RM3 frame of almost only olive and yellow bokeh passed the holdout gates with 1.45, which
/// renders whites cream and blues grey.
const MAX_NEUTRAL_TINT: f64 = 1.10;

/// Weights of the grey anchor tried by [`fit_matrix`], in increasing order, as multiples of the training gram's mean
/// diagonal.
const ANCHOR_SHARES: [f64; 8] = [1.0 / 16.0, 1.0 / 8.0, 1.0 / 4.0, 1.0 / 2.0, 1.0, 2.0, 4.0, 8.0];

/// Solve the ridge-regularised least squares `M·gram = cross` with the pair grey to grey added at weight `anchor`
/// (0 is the plain fit).
fn solve_matrix(gram: &[[f64; 3]; 3], cross: &[[f64; 3]; 3], regularization: f64, anchor: f64) -> Option<Mat3> {
    let (mut gram, mut cross) = (*gram, *cross);
    for row in 0..3 {
        for col in 0..3 {
            gram[row][col] += anchor;
            cross[row][col] += anchor;
        }
        gram[row][row] += regularization;
        cross[row][row] += regularization;
    }
    Some(Mat3(cross).mul(&Mat3(gram).inverse()?))
}

fn bounded_matrix(m: &Mat3) -> bool {
    m.0.iter().flatten().all(|v| v.is_finite() && v.abs() < 8.0)
}

/// Ridge-regularised 3×3 chromaticity matrix (luminance-normalised RGB) on the training pairs.
///
/// A proxy dominated by one hue leaves grey extrapolated: the fit can pass every holdout gate and still tint it
/// ([`MAX_NEUTRAL_TINT`]). With `keep_grey` such a fit is solved again with the pair grey to grey added at the smallest
/// of [`ANCHOR_SHARES`] that brings grey back, so the colours the JPEG did measure keep as much weight as possible; when
/// none does, the fit is refused. The pairs of a camera profile, pooled from many photos, measure grey themselves.
///
/// Returned with the plain least-squares solution of the same pairs, without the ridge's pull toward identity or the
/// grey anchor and not checked (see [`improves_chromaticity`]).
fn fit_matrix(pairs: &[([f64; 3], [f64; 3])], keep_grey: bool) -> Option<(Mat3, Mat3)> {
    let mut gram = [[0.0; 3]; 3];
    let mut cross = [[0.0; 3]; 3];
    for (i, (x, y)) in pairs.iter().enumerate() {
        if i % 3 == 0 {
            continue;
        }
        let (lx, ly) = (luma(*x), luma(*y));
        if lx <= 0.0 || ly <= 0.0 {
            continue;
        }
        for row in 0..3 {
            for col in 0..3 {
                // Normalising by luminance prevents a camera S-curve from corrupting colour.
                gram[row][col] += x[row] * x[col] / (lx * lx);
                cross[row][col] += y[row] * x[col] / (ly * lx);
            }
        }
    }
    let trace: f64 = (0..3).map(|i| gram[i][i]).sum();
    let inverse = Mat3(gram).inverse()?;
    let condition = trace * (0..3).map(|i| inverse.0[i][i].abs()).sum::<f64>();
    if trace <= 0.0 || !condition.is_finite() || condition > 1e6 {
        return None;
    }
    let least_squares = Mat3(cross).mul(&inverse);
    let regularization = trace * 1e-4;
    let matrix = solve_matrix(&gram, &cross, regularization, 0.0)?;
    if !bounded_matrix(&matrix) {
        return None;
    }
    let tint = neutral_tint(&matrix);
    if !keep_grey || tint <= MAX_NEUTRAL_TINT {
        let plausible = plausible_matrix(&matrix);
        if !plausible && lightcraft_pipeline::profiling() {
            log::debug!("[profile] fitted matrix {:?} refused: a row's own weight is under {MIN_OWN_TO_CROSS}× another channel's", matrix.0);
        }
        return plausible.then_some((matrix, least_squares));
    }
    let anchored = ANCHOR_SHARES.iter().find_map(|share| {
        let candidate = solve_matrix(&gram, &cross, regularization, share * trace / 3.0)?;
        (bounded_matrix(&candidate) && plausible_matrix(&candidate) && neutral_tint(&candidate) <= MAX_NEUTRAL_TINT).then_some(candidate)
    });
    if lightcraft_pipeline::profiling() {
        log::debug!("[profile] fitted matrix {:?} tints grey by {tint:.3}×; with grey anchored: {:?}", matrix.0, anchored.map(|m| m.0));
    }
    anchored.map(|matrix| (matrix, least_squares))
}

/// Whether the plain `least_squares` matrix is one a photo may use and follows the held-out pairs' chromaticity clearly
/// better than the `regularized` one. The ridge penalty scales with the whole gram matrix: in a mostly neutral photo
/// the neutral direction dominates it, so it can suppress even a well-measured difference between channels (a small
/// green subject turns olive).
fn improves_chromaticity(pairs: &[([f64; 3], [f64; 3])], regularized: &Mat3, least_squares: &Mat3) -> bool {
    if !bounded_matrix(least_squares) || !plausible_matrix(least_squares) || neutral_tint(least_squares) > MAX_NEUTRAL_TINT {
        return false;
    }
    let (mut before, mut after) = (0.0, 0.0);
    for (x, y) in pairs.iter().step_by(3) {
        let (lx, ly) = (luma(*x), luma(*y));
        let (x, y) = (x.map(|v| v / lx), y.map(|v| v / ly));
        let (a, b) = (regularized.apply(x), least_squares.apply(x));
        for c in 0..3 {
            before += (a[c] - y[c]).powi(2);
            after += (b[c] - y[c]).powi(2);
        }
    }
    after < before * MIN_IMPROVEMENT
}

/// The photo's look: its own matrix (with and without a hue/saturation table), or the given
/// colour model (a camera profile's, in the sensor proxy's space), each completed with a tone
/// and chroma curve fitted to this photo. The plain least-squares matrix replaces the accepted ridge
/// fit when the held-out pixels show its colour is better.
fn fit_pairs_with(sensor: &RgbFrame, reference: &RgbFrame, colour: Option<(Mat3, Option<HsvTable>)>) -> Option<CameraLook> {
    let (pairs, bright) = collect_pairs(sensor, reference)?;
    if let Some(given) = colour {
        return fit_colour(&pairs, &bright, vec![given]);
    }
    let (matrix, least_squares) = fit_matrix(&pairs, true)?;
    let own = |m: Mat3| fit_colour(&pairs, &bright, vec![(m, fit_hue_sat(&pairs, &m)), (m, None)]);
    let ridge = own(matrix)?;
    if improves_chromaticity(&pairs, &matrix, &least_squares)
        && let Some(plain) = own(least_squares)
        && held_colour_error(&pairs, &plain) < held_colour_error(&pairs, &ridge)
    {
        return Some(plain);
    }
    Some(ridge)
}

/// The held-out error of a completed look in the two colour axes of Oklab, as rendered: a luminance difference in a
/// bright neutral area must not outweigh missing colour on a subject.
fn held_colour_error(pairs: &[([f64; 3], [f64; 3])], look: &CameraLook) -> f64 {
    let tone = ToneMap::camera(&look.tone, 0.0, 0.0, 0.0);
    let table = look.hue_sat.as_ref().and_then(HueSat::new);
    pairs
        .iter()
        .step_by(3)
        .map(|(x, y)| {
            let scene = look.matrix.apply(*x);
            let scene = table.as_ref().map_or(scene, |t| t.apply(scene.map(|v| v as f32)).map(f64::from));
            let p = oklab_from_2020(displayed(scene, &tone).map(|v| v as f32));
            let target = oklab_from_2020(y.map(|v| v as f32));
            f64::from((p[1] - target[1]).powi(2) + (p[2] - target[2]).powi(2))
        })
        .sum()
}

/// The best of the colour models `candidates`, completed with a tone and chroma curve; `None` when it fails the
/// acceptance gates.
fn fit_colour(pairs: &[([f64; 3], [f64; 3])], bright: &[([f64; 3], [f64; 3])], candidates: Vec<(Mat3, Option<HsvTable>)>) -> Option<CameraLook> {
    // Matrix + table when the table helps the held-out pixels, else the matrix alone. Chosen by
    // error in gamma-encoded display values (closer to what is seen: in linear values a slightly
    // missed bright rock outweighs a clearly wrong dark shirt); the acceptance gates below stay linear.
    let mut best: Option<(f64, f64, usize, CameraLook)> = None;
    for (matrix, hue_sat) in candidates {
        let correction = hue_sat.as_ref().and_then(HueSat::new);
        let colour = |x: [f64; 3]| {
            let p = matrix.apply(x);
            correction.as_ref().map_or(p, |c| c.apply(p.map(|v| v as f32)).map(f64::from))
        };
        let tone_pairs: Vec<_> =
            pairs.iter().enumerate().filter(|(i, _)| i % 3 != 0).map(|(_, (x, y))| (luma(colour(*x).map(|v| v.max(0.0))), luma(*y))).collect();
        let Some(curve) = fit_tone(tone_pairs) else { continue };
        let mut look = CameraLook { matrix, tone: curve, hue_sat: hue_sat.clone() };
        if let Some(tone) = fit_chroma(bright, &look) {
            look.tone = tone;
        }
        let tone = ToneMap::camera(&look.tone, 0.0, 0.0, 0.0);
        let (mut linear, mut perceptual, mut samples) = (0.0, 0.0, 0);
        for (x, target) in pairs.iter().step_by(3) {
            let corrected = displayed(colour(*x), &tone);
            for c in 0..3 {
                linear += (corrected[c] - target[c]).powi(2);
                perceptual += (corrected[c].max(0.0).powf(1.0 / 2.2) - target[c].max(0.0).powf(1.0 / 2.2)).powi(2);
                samples += 1;
            }
        }
        if linear.is_finite() && perceptual.is_finite() && best.as_ref().is_none_or(|b| perceptual < b.0) {
            best = Some((perceptual, linear, samples, look));
        }
    }
    let (_, after, samples, look) = best?;
    let original_tone = ToneMap::new(0.0, 0.0, 0.0);
    let before: f64 = pairs
        .iter()
        .step_by(3)
        .map(|(x, target)| {
            let original = displayed(*x, &original_tone);
            (0..3).map(|c| (original[c] - target[c]).powi(2)).sum::<f64>()
        })
        .sum();
    if lightcraft_pipeline::profiling() {
        log::debug!(
            "[profile] camera look holdout RMS {:.5} -> {:.5} ({samples} channels)",
            (before / samples as f64).sqrt(),
            (after / samples as f64).sqrt()
        );
    }
    if samples == 0 || after >= before * MIN_IMPROVEMENT || after / samples as f64 > MAX_HOLDOUT_RMS.powi(2) {
        return None;
    }
    Some(look)
}

/// Linear Rec.2020 D65 → linear ProPhoto RGB D50, the space DNG hue/saturation tables work in.
fn to_prophoto() -> Mat3 {
    PROPHOTO.from_xyz().mul(&bradford(D65, D50)).mul(&REC2020.to_xyz())
}

pub(crate) use lightcraft_pipeline::source_color::HueSat;

/// HSV hue (degrees) and saturation; `None` for black or non-finite colours.
fn hue_saturation(p: [f64; 3]) -> Option<(f64, f64)> {
    let max = p[0].max(p[1]).max(p[2]);
    let min = p[0].min(p[1]).min(p[2]);
    if !(max.is_finite() && min.is_finite()) || max <= 0.0 {
        return None;
    }
    let d = max - min;
    if d <= 0.0 {
        return Some((0.0, 0.0));
    }
    let h = if max == p[0] {
        ((p[1] - p[2]) / d).rem_euclid(6.0)
    } else if max == p[1] {
        (p[2] - p[0]) / d + 2.0
    } else {
        (p[0] - p[1]) / d + 4.0
    };
    Some((h * 60.0, d / max))
}

/// Table resolution: 5° hue steps (a coarser grid blurred the lime shirt into neighbouring browns
/// that want the opposite shift), saturation 0, 0.25 … 1. Value is not an axis: tone is fitted separately.
const TABLE_HUES: usize = 72;
const TABLE_SATS: usize = 5;
/// Value levels (sRGB-encoded, as DNG tables with encoding 1): cameras turn dark yellows toward
/// orange but bright yellow-greens toward green, which one shift per hue averages away.
const TABLE_VALS: usize = 5;
/// Kernel widths around each table node (hue in degrees, saturation, encoded value).
const KERNEL_HUE: f64 = 2.5;
const KERNEL_SAT: f64 = 0.15;
const KERNEL_VAL: f64 = 0.12;
/// Kernel weight at which a node keeps half of its estimate; sparse nodes shrink to identity.
const SHRINK_WEIGHT: f64 = 5.0;

/// Fit hue shifts and saturation scales of the training pairs left after `matrix`, per (hue,
/// saturation) node, kernel-weighted and shrunk toward identity where the photo has few samples.
/// Saturation 0 stays identity, so neutrals are never tinted.
fn fit_hue_sat(pairs: &[([f64; 3], [f64; 3])], matrix: &Mat3) -> Option<HsvTable> {
    let to = to_prophoto();
    let samples: Vec<(f64, f64, f64, f64, f64)> = pairs
        .iter()
        .enumerate()
        .filter(|(i, _)| i % 3 != 0)
        .filter_map(|(_, (x, y))| {
            let p = to.apply(matrix.apply(*x));
            let (hp, sp) = hue_saturation(p)?;
            let value = f64::from(li_color::transfer::linear_to_srgb(p[0].max(p[1]).max(p[2]).min(1.0) as f32));
            let (ht, st) = hue_saturation(to.apply(*y))?;
            // hue is meaningless near neutral
            if sp < 0.08 || st < 0.02 {
                return None;
            }
            let shift = ((ht - hp + 180.0).rem_euclid(360.0) - 180.0).clamp(-30.0, 30.0);
            let log_scale = (st / sp).ln().clamp(-0.7, 0.7);
            Some((hp, sp.min(1.0), value, shift, log_scale))
        })
        .collect();
    if samples.len() < 64 {
        return None;
    }
    // Samples by table hue step: a node only looks at hues within its kernel's reach.
    let step = 360.0 / TABLE_HUES as f64;
    let mut by_hue: Vec<Vec<(f64, f64, f64, f64, f64)>> = vec![Vec::new(); TABLE_HUES];
    for sample in samples {
        if let Some(bin) = by_hue.get_mut(((sample.0.rem_euclid(360.0) / step) as usize).min(TABLE_HUES - 1)) {
            bin.push(sample);
        }
    }
    let reach = (4.0 * KERNEL_HUE / step).ceil() as usize + 1;
    use rayon::prelude::*;
    let data: Vec<[f32; 3]> = (0..TABLE_VALS * TABLE_HUES * TABLE_SATS)
        .into_par_iter()
        .map(|index| {
            let (v, h, s) = (index / (TABLE_HUES * TABLE_SATS), index / TABLE_SATS % TABLE_HUES, index % TABLE_SATS);
            if s == 0 {
                return [0.0, 1.0, 1.0];
            }
            let (val, hue, sat) = (v as f64 / (TABLE_VALS - 1) as f64, h as f64 * step, s as f64 / (TABLE_SATS - 1) as f64);
            let (mut weight, mut shift, mut log_scale) = (0.0, 0.0, 0.0);
            for offset in 0..=2 * reach {
                let Some(bin) = by_hue.get((h + TABLE_HUES * 2 + offset - reach) % TABLE_HUES) else { continue };
                for &(hp, sp, vp, dh, ls) in bin {
                    let dhue = (hp - hue + 180.0).rem_euclid(360.0) - 180.0;
                    if dhue.abs() > 4.0 * KERNEL_HUE {
                        continue;
                    }
                    let d2 = (dhue / KERNEL_HUE).powi(2) + ((sp - sat) / KERNEL_SAT).powi(2) + ((vp - val) / KERNEL_VAL).powi(2);
                    let k = (-0.5 * d2).exp() * sp;
                    weight += k;
                    shift += k * dh;
                    log_scale += k * ls;
                }
            }
            if weight <= 0.0 {
                return [0.0, 1.0, 1.0];
            }
            let shrink = 1.0 / (weight + SHRINK_WEIGHT);
            [(shift * shrink) as f32, (log_scale * shrink).exp() as f32, 1.0]
        })
        .collect();
    data.iter().all(|e| e.iter().all(|v| v.is_finite())).then_some(HsvTable {
        hue_divisions: TABLE_HUES,
        sat_divisions: TABLE_SATS,
        val_divisions: TABLE_VALS,
        data,
        srgb_value: true,
    })
}

/// Kernel width of the chroma curve's nodes (display luminance) and the weight at which a node
/// keeps half of its estimate.
const CHROMA_KERNEL: f64 = 0.08;
const CHROMA_SHRINK: f64 = 2.0;

/// The look's tone curve with a chroma-by-display-luminance curve fitted to `pairs` (two thirds
/// train, one third held out), when that lowers the held-out error. Colourfulness is compared as
/// the distance from neutral of luminance-normalised RGB.
fn fit_chroma(pairs: &[([f64; 3], [f64; 3])], look: &CameraLook) -> Option<CameraTone> {
    let correction = look.hue_sat.as_ref().and_then(HueSat::new);
    let scene = |x: &[f64; 3]| {
        let p = look.matrix.apply(*x);
        correction.as_ref().map_or(p, |c| c.apply(p.map(|v| v as f32)).map(f64::from))
    };
    let tone = ToneMap::camera(&look.tone, 0.0, 0.0, 0.0);
    let predict = |x: &[f64; 3]| displayed(scene(x), &tone);
    let chroma = |p: [f64; 3]| {
        let y = luma(p);
        (y > 0.0).then(|| p.iter().map(|v| (v / y - 1.0).powi(2)).sum::<f64>().sqrt())
    };
    let samples: Vec<(f64, f64, f64)> = pairs
        .iter()
        .enumerate()
        .filter(|(i, _)| i % 3 != 0)
        .filter_map(|(_, (x, y))| {
            let p = predict(x);
            let (cp, cy) = (chroma(p)?, chroma(*y)?);
            (cp > 0.05).then(|| (luma(p), cp, (cy.max(1e-3) / cp).ln().clamp(0.05f64.ln(), 2.5f64.ln())))
        })
        .collect();
    if samples.len() < 64 {
        return None;
    }
    let mut curve = [1.0f32; lightcraft_pipeline::tone::CHROMA_N];
    for (j, node) in curve.iter_mut().enumerate() {
        let at = j as f64 / (lightcraft_pipeline::tone::CHROMA_N - 1) as f64;
        let (mut weight, mut sum) = (0.0, 0.0);
        for &(o, cp, log_ratio) in &samples {
            let k = (-0.5 * ((o - at) / CHROMA_KERNEL).powi(2)).exp() * cp;
            weight += k;
            sum += k * log_ratio;
        }
        *node = (sum / (weight + CHROMA_SHRINK)).exp() as f32;
    }
    let fitted = look.tone.with_chroma(curve)?;
    let with = ToneMap::camera(&fitted, 0.0, 0.0, 0.0);
    let error = |map: &ToneMap| -> f64 {
        pairs
            .iter()
            .step_by(3)
            .map(|(x, y)| {
                let p = displayed(scene(x), map);
                (0..3).map(|c| (p[c] - y[c]).powi(2)).sum::<f64>()
            })
            .sum()
    };
    let (before, after) = (error(&tone), error(&with));
    if lightcraft_pipeline::profiling() {
        log::debug!("[profile] ARW chroma curve {curve:?}: held-out error {before:.4} -> {after:.4}");
    }
    (after.is_finite() && after < before).then_some(fitted)
}

fn median(values: &mut [f64]) -> Option<f64> {
    values.sort_by(f64::total_cmp);
    values.get(values.len() / 2).copied()
}

fn fit_tone(mut pairs: Vec<(f64, f64)>) -> Option<CameraTone> {
    if pairs.len() < 128 || !pairs.iter().all(|(x, y)| x.is_finite() && *x > 0.0 && y.is_finite()) {
        return None;
    }
    pairs.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut knots = [[0.0; 2]; 32];
    for (i, knot) in knots.iter_mut().enumerate() {
        let bin = pairs.get(i * pairs.len() / 32..(i + 1) * pairs.len() / 32)?;
        let mut xs: Vec<_> = bin.iter().map(|p| p.0).collect();
        let mut ys: Vec<_> = bin.iter().map(|p| p.1).collect();
        *knot = [median(&mut xs)? as f32, median(&mut ys)? as f32];
    }
    if knots[31][0] < knots[0][0] * 1.5 {
        return None;
    }
    // Pool adjacent violating bins (isotonic regression): no reversals or arbitrary polynomial.
    let mut blocks: Vec<(f32, usize)> = Vec::new();
    for knot in knots {
        blocks.push((knot[1], 1));
        while blocks.len() >= 2 {
            let (a, an) = *blocks.get(blocks.len() - 2)?;
            let (b, bn) = *blocks.last()?;
            if a <= b {
                break;
            }
            blocks.truncate(blocks.len() - 2);
            blocks.push(((a * an as f32 + b * bn as f32) / (an + bn) as f32, an + bn));
        }
    }
    let mut i = 0;
    for (y, n) in blocks {
        for knot in knots.get_mut(i..i + n)? {
            knot[1] = y;
        }
        i += n;
    }
    CameraTone::new(limit_elasticity(knots, &pairs)?)
}

/// Largest log-log slope (elasticity, d ln y / d ln x with [`ELASTICITY_BLACK`] added to y) a fitted
/// tone curve may have between two knots. A much steeper segment is not a camera curve but two pixel
/// populations the camera renders at different brightness for the same scene luminance (by hue),
/// joined by a near-vertical step that amplifies the luminance noise of every pixel on it and
/// renders as contours and blotches. The bound and [`TONE_REPAIR_ELASTICITY`] are the values
/// upstream LightCraft measured on its fitted looks (issue #1904).
const MAX_TONE_ELASTICITY: f64 = 4.0;
/// Log-log slope of a curve end left free by [`limit_elasticity`], so the knots past the step
/// follow an ordinary camera curve.
const TONE_REPAIR_ELASTICITY: f64 = 2.0;
/// Display level added to both ends of a segment's elasticity, so a toe rising from black is not
/// counted as infinitely steep.
const ELASTICITY_BLACK: f64 = 0.002;

/// `knots` with every segment steeper than [`MAX_TONE_ELASTICITY`] smoothed. The knots inside the
/// smallest window around the segment (widened a knot on each side at a time) whose end-to-end
/// elasticity is under the bound move onto the straight log-log line between the window's ends, so
/// the step is spread over the scene range of the populations it joined. A window that reaches an
/// end of the curve is pinned there, which can drag most of the curve onto one line, so it is
/// weighed against leaving that end free: the knots past the segment on that side move onto
/// [`TONE_REPAIR_ELASTICITY`] from the segment's other knot instead. Of the two the one closer to
/// `pairs` (absolute error) is kept. The curve outside the window and its monotonicity are kept.
/// `None` when nothing brings the curve under the bound.
fn limit_elasticity(mut knots: [[f32; 2]; 32], pairs: &[(f64, f64)]) -> Option<[[f32; 2]; 32]> {
    let (bound, repair) = (MAX_TONE_ELASTICITY, TONE_REPAIR_ELASTICITY);
    let at = |k: &[[f32; 2]; 32], i: usize| (f64::from(k[i][0]).ln(), (f64::from(k[i][1]) + ELASTICITY_BLACK).ln());
    let slope = |k: &[[f32; 2]; 32], a: usize, b: usize| {
        let ((ua, va), (ub, vb)) = (at(k, a), at(k, b));
        (vb - va) / (ub - ua)
    };
    let level = |v: f64| (v.exp() - ELASTICITY_BLACK).max(0.0) as f32;
    let error = |k: &[[f32; 2]; 32]| {
        let tone = CameraTone::new(*k)?;
        Some(pairs.iter().map(|&(x, y)| (f64::from(tone.apply(x as f32)) - y).abs()).sum::<f64>())
    };
    for _ in 0..64 {
        let Some(i) = (0..31).find(|&i| slope(&knots, i, i + 1) > bound) else { return Some(knots) };
        let (mut lo, mut hi) = (i, i + 1);
        while slope(&knots, lo, hi) > bound && !(lo == 0 && hi == 31) {
            lo = lo.saturating_sub(1);
            hi = (hi + 1).min(31);
        }
        let mut pinned = knots;
        let pinned_ok = slope(&knots, lo, hi) <= bound;
        if pinned_ok {
            let ((ua, va), (ub, vb)) = (at(&knots, lo), at(&knots, hi));
            for k in lo + 1..hi {
                pinned[k][1] = level(va + (vb - va) * (f64::from(knots[k][0]).ln() - ua) / (ub - ua));
            }
        }
        // A window that reaches an end of the curve can leave that end free instead: the knots below
        // the segment rise onto the repair slope down from knot i + 1, or the knots above it drop
        // onto it up from knot i.
        let mut free = None;
        if lo == 0 || hi == 31 {
            let mut k2 = knots;
            if lo == 0 {
                let (ub, vb) = at(&knots, i + 1);
                for k in 0..=i {
                    let (u, v) = at(&knots, k);
                    k2[k][1] = level(v.max(vb - repair * (ub - u)));
                }
            } else {
                let (ua, va) = at(&knots, i);
                for k in i + 1..32 {
                    let (u, v) = at(&knots, k);
                    k2[k][1] = level(v.min(va + repair * (u - ua)));
                }
            }
            free = Some(k2);
        }
        let next = match (pinned_ok, free) {
            (true, Some(free)) => {
                if error(&free).unwrap_or(f64::INFINITY) < error(&pinned).unwrap_or(f64::INFINITY) {
                    free
                } else {
                    pinned
                }
            }
            (true, None) => pinned,
            (false, Some(free)) => free,
            (false, None) => return None,
        };
        if lightcraft_pipeline::profiling() {
            let moved: Vec<usize> = (0..32).filter(|&k| next[k][1] != knots[k][1]).collect();
            log::debug!("[profile] camera tone: elasticity {:.1} at scene {:.4}, knots {moved:?} moved", slope(&knots, i, i + 1), knots[i][0]);
        }
        if next == knots {
            return None;
        }
        knots = next;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two populations the camera renders at different brightness for the same scene luminance
    /// (saturated blue at 1x, red at 3x) are not joined by a near-vertical step: the fitted curve
    /// stays under the bound between its knots (upstream LightCraft 3335fffb, issue #1904).
    #[test]
    fn tone_fit_does_not_step_between_two_pixel_populations() {
        let mut pairs = Vec::new();
        for i in 0..620 {
            let x = 0.040 + 0.012 * f64::from(i) / 620.0;
            pairs.push((x, x));
        }
        for i in 0..380 {
            let x = 0.02 * (10.0f64).powf(f64::from(i) / 380.0);
            pairs.push((x, 3.0 * x));
        }
        // The fit's knots sit at the median scene value of each 32nd of the pairs.
        let mut xs: Vec<f64> = pairs.iter().map(|p| p.0).collect();
        xs.sort_by(f64::total_cmp);
        let knot_x: Vec<f32> = (0..32)
            .map(|i| {
                let (a, b) = (i * xs.len() / 32, (i + 1) * xs.len() / 32);
                xs[a + (b - a) / 2] as f32
            })
            .collect();
        let tone = fit_tone(pairs).unwrap();
        let level = |x: f32| f64::from(tone.apply(x)) + ELASTICITY_BLACK;
        let steepest = knot_x.windows(2).map(|w| (level(w[1]) / level(w[0])).ln() / (f64::from(w[1]) / f64::from(w[0])).ln()).fold(0.0, f64::max);
        assert!(steepest <= MAX_TONE_ELASTICITY + 1e-3, "{steepest}");
        assert!(knot_x.windows(2).all(|w| tone.apply(w[1]) >= tone.apply(w[0])));
        // A curve within the bound is left alone.
        let smooth: [[f32; 2]; 32] = std::array::from_fn(|i| {
            let x = 0.01 * 1.15f32.powi(i as i32);
            [x, 0.9 * (x / (x + 0.18))]
        });
        assert_eq!(limit_elasticity(smooth, &[]), Some(smooth));
    }

    #[test]
    fn lenscorr_camera_look_proxy_removes_lens_falloff_before_fitting() {
        let lens = lightcraft_develop::EmbeddedLens {
            vignette: Some(lightcraft_develop::EmbeddedVignette {
                k: [0.3, 0.05, 0.0, 0.0, 0.0],
                center: lightcraft_geom::Point::new(0.5, 0.5),
                radius: 0.6,
            }),
            ..Default::default()
        };
        let v = lens.vignette.unwrap();
        let source = RgbFrame::from_fn(120, 80, |x, y| {
            let gain =
                lightcraft_pipeline::optics::embedded_vignette_gain(&v, lightcraft_geom::Point::new(x as f64 + 0.5, y as f64 + 0.5), 120.0, 80.0)
                    as f32;
            [0.4 / gain; 3]
        });
        let flat = corrected_proxy(&source, Some(&lens));
        assert!(flat.data.iter().all(|p| (p[0] - 0.4).abs() < 1e-6));
        assert_eq!(corrected_proxy(&source, None).data, source.data);
    }

    #[test]
    fn linear_arw_gets_a_sensor_proxy_without_demosaicing() {
        use lightcraft_raw::{BlackLevel, ColorData, OpcodeLists, Orientation, RawData, RawFormat, Rect};
        let mut raw = RawImage {
            format: RawFormat::Arw,
            width: 32,
            height: 32,
            cpp: 3,
            data: RawData::F32([0.2, 0.3, 0.4].repeat(32 * 32)),
            cfa: None,
            bits: 16,
            black: BlackLevel::uniform(0.0),
            white: vec![1.0],
            active_area: Rect::new(0, 0, 32, 32),
            crop: Rect::new(0, 0, 32, 32),
            orientation: Orientation::from_exif(1),
            color: ColorData::default(),
            wb_multipliers: Some([1.0; 3]),
            linearized: true,
            vendor_lens: None,
            opcodes: OpcodeLists::default(),
            metadata: lightcraft_meta::Metadata::default(),
        };
        let proxy = sensor_proxy(&raw, 2, 384).unwrap();
        assert_eq!((proxy.width, proxy.height), (32, 32));
        assert_eq!(proxy.data[0], [0.2, 0.3, 0.4]);
        raw.data = RawData::F32(Vec::new());
        assert!(sensor_proxy(&raw, 2, 384).is_none());
    }
    #[test]
    fn separates_nonlinear_tone_from_colour_and_keeps_sensor_headroom() {
        let known = Mat3([[1.8, -0.4, -0.1], [-0.2, 1.5, -0.1], [-0.05, -0.3, 1.7]]);
        let mut sensor = RgbFrame::new(64, 64);
        let mut reference = sensor.clone();
        for (i, (src, dst)) in sensor.data.iter_mut().zip(&mut reference.data).enumerate() {
            let ev = 0.05 + (i % 31) as f32 * 0.017;
            *src = [ev * (0.8 + (i % 11) as f32 * 0.025), ev, ev * (0.8 + (i % 17) as f32 * 0.014)];
            let p = known.apply_f32(*src);
            let y = luminance_2020(p);
            *dst = p.map(|v| v * (1.0 - (-2.5 * y).exp()) / y);
        }
        let original = sensor.clone();
        let fit = fit_pairs(&sensor, &reference).unwrap();
        assert_eq!(sensor.data, original.data);
        let tone = ToneMap::camera(&fit.tone, 0.0, 0.0, 0.0);
        let error: f64 = sensor
            .data
            .iter()
            .zip(&reference.data)
            .map(|(x, y)| {
                let p = displayed(fit.matrix.apply(x.map(f64::from)), &tone);
                (0..3).map(|c| (p[c] - f64::from(y[c])).powi(2)).sum::<f64>() / 3.0
            })
            .sum::<f64>()
            / sensor.data.len() as f64;
        assert!(error.sqrt() < 0.025, "{error}");
        // The colour transform is homogeneous; tone mapping happens only after exposure.
        let p = fit.matrix.apply([2.0, 2.0, 2.0]);
        assert!(luma(p) > 1.0);
        assert!(tone.apply(0.2) < tone.apply(0.4));
    }
    #[test]
    fn accepts_a_much_better_fit_despite_local_camera_processing() {
        // The camera JPEG departs from any global matrix + curve (local tone, vignetting): ±0.12
        // per-pixel deviations, ~0.07 RMS. The fit is still far closer than the fallback.
        let known = Mat3([[1.8, -0.4, -0.1], [-0.2, 1.5, -0.1], [-0.05, -0.3, 1.7]]);
        let mut sensor = RgbFrame::new(64, 64);
        let mut reference = sensor.clone();
        let mut seed = 0x2545_f491_u32;
        for (i, (src, dst)) in sensor.data.iter_mut().zip(&mut reference.data).enumerate() {
            let ev = 0.05 + (i % 31) as f32 * 0.017;
            *src = [ev * (0.8 + (i % 11) as f32 * 0.025), ev, ev * (0.8 + (i % 17) as f32 * 0.014)];
            let p = known.apply_f32(*src);
            let y = luminance_2020(p);
            *dst = p.map(|v| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                let noise = (seed % 2001) as f32 / 1000.0 - 1.0;
                (v * (1.0 - (-2.5 * y).exp()) / y + 0.12 * noise).clamp(0.005, 0.97)
            });
        }
        assert!(fit_pairs(&sensor, &reference).is_some());
    }

    /// A mostly neutral scene still measures a second colour direction in a small patch. Pulling
    /// the matrix toward identity using the energy of the entire scene leaves that patch nearly grey.
    #[test]
    fn a_small_colour_patch_keeps_its_camera_chromaticity() {
        let camera = Mat3([[3.0, -2.0, 0.0], [-0.658, 1.772, -0.114], [-0.45, -0.85, 2.30]]);
        let mut sensor = RgbFrame::new(96, 64);
        let mut reference = sensor.clone();
        let patch = |i: usize| (24..32).contains(&(i / 96)) && (48..52).contains(&(i % 96));
        for (i, (src, dst)) in sensor.data.iter_mut().zip(&mut reference.data).enumerate() {
            let level = 0.13 + ((i * 37) % 77) as f32 / 230.0;
            let red = if patch(i) { -0.12 } else { (i as i32 % 7 - 3) as f32 * 0.0004 };
            let blue = if i % 5 == 1 { 0.23 } else { (i as i32 % 13 - 6) as f32 * 0.008 };
            *src = [level * (1.0 + red), level, level * (1.0 + blue)];
            let rgb = camera.apply_f32(*src);
            let y = luminance_2020(rgb);
            *dst = rgb.map(|v| v * (1.0 - (-2.0 * y).exp()) / y);
        }
        let look = fit_pairs(&sensor, &reference).expect("a full look");
        let table = look.hue_sat.as_ref().and_then(HueSat::new);
        let tone = ToneMap::camera(&look.tone, 0.0, 0.0, 0.0);
        let (mut error, mut target_chroma) = (0.0, 0.0);
        for i in (0..sensor.data.len()).step_by(3).filter(|&i| patch(i)) {
            let rgb = look.matrix.apply_f32(sensor.data[i]);
            let p = displayed(table.as_ref().map_or(rgb, |t| t.apply(rgb)).map(f64::from), &tone);
            let target = reference.data[i].map(f64::from);
            for c in 0..3 {
                error += (p[c] / luma(p) - target[c] / luma(target)).powi(2);
                target_chroma += (target[c] / luma(target) - 1.0).powi(2);
            }
        }
        assert!(error < 0.1 * target_chroma, "held-out patch error {error}, chroma {target_chroma}");
    }

    /// A camera that rotates saturated yellow-greens toward green (like Sony's "Standard" on a lime
    /// shirt) can't be followed by a matrix alone: the fitted hue/saturation table must close most
    /// of the gap, keep neutrals neutral and keep luminance.
    #[test]
    fn hue_table_follows_a_hue_dependent_camera_rendering() {
        let to = to_prophoto();
        let from = to.inverse().unwrap();
        let mut sensor = RgbFrame::new(96, 64);
        let mut reference = sensor.clone();
        let mut lime = Vec::new();
        for (i, (src, dst)) in sensor.data.iter_mut().zip(&mut reference.data).enumerate() {
            let ev = 0.05 + (i % 29) as f32 * 0.02;
            // mostly greys and mild colours, plus a patch of saturated yellow-green
            *src = if i % 7 == 0 {
                [ev * 0.75, ev, ev * 0.2]
            } else {
                [ev * (0.85 + (i % 11) as f32 * 0.03), ev, ev * (0.85 + (i % 13) as f32 * 0.025)]
            };
            let (h, s) = hue_saturation(to.apply(src.map(f64::from))).unwrap();
            // the camera turns hues in 50°..110° (ProPhoto) by up to +15° and boosts their saturation
            let k = (1.0 - ((h - 80.0) / 30.0).powi(2)).max(0.0) * s.min(1.0);
            let mut p = to.apply(src.map(f64::from)).map(|v| v as f32);
            let table = HsvTable {
                hue_divisions: 1,
                sat_divisions: 2,
                val_divisions: 1,
                data: vec![[0.0, 1.0, 1.0], [15.0 * k as f32, 1.0 + 0.3 * k as f32, 1.0]],
                srgb_value: false,
            };
            p = table.apply(p);
            let p = from.apply(p.map(f64::from)).map(|v| v as f32);
            let scale = luminance_2020(*src) / luminance_2020(p);
            let p = p.map(|v| v * scale);
            let y = luminance_2020(p);
            *dst = p.map(|v| v * (1.0 - (-2.5 * y).exp()) / y);
            if i % 7 == 0 {
                lime.push(i);
            }
        }
        let fit = fit_pairs(&sensor, &reference).unwrap();
        let table = fit.hue_sat.as_ref().expect("a hue/saturation table is fitted");
        let hue_sat = HueSat::new(table).unwrap();
        let hue_error = |with_table: bool| {
            lime.iter()
                .map(|&i| {
                    let p = fit.matrix.apply(sensor.data[i].map(f64::from)).map(|v| v as f32);
                    let p = if with_table { hue_sat.apply(p) } else { p };
                    let (h, _) = hue_saturation(to.apply(p.map(f64::from))).unwrap();
                    let (t, _) = hue_saturation(to.apply(reference.data[i].map(f64::from))).unwrap();
                    ((h - t + 180.0).rem_euclid(360.0) - 180.0).abs()
                })
                .sum::<f64>()
                / lime.len() as f64
        };
        let (before, after) = (hue_error(false), hue_error(true));
        assert!(after < before * 0.5, "lime hue error {before:.2}° -> {after:.2}°");
        // neutrals pass through and luminance is kept
        let grey = [0.3, 0.3, 0.3];
        assert!(hue_sat.apply(grey).iter().all(|v| (v - 0.3).abs() < 1e-4), "{:?}", hue_sat.apply(grey));
        let green = [0.2, 0.4, 0.05];
        assert!((luminance_2020(hue_sat.apply(green)) - luminance_2020(green)).abs() < 1e-5);
    }

    /// A camera that saturates shadows and bleaches highlights toward white (a per-channel curve),
    /// which a luminance tone curve can't: the fitted chroma curve must follow it, so bright
    /// warm-tinted rock renders white instead of cream.
    #[test]
    fn chroma_curve_follows_highlight_bleaching() {
        let known = Mat3([[1.8, -0.4, -0.1], [-0.2, 1.5, -0.1], [-0.05, -0.3, 1.7]]);
        let camera_chroma = |o: f32| 1.3 - 1.1 * o;
        let mut sensor = RgbFrame::new(96, 64);
        let mut reference = sensor.clone();
        for (i, (src, dst)) in sensor.data.iter_mut().zip(&mut reference.data).enumerate() {
            let ev = 0.02 + (i % 37) as f32 * 0.03;
            *src = [ev * (0.75 + (i % 11) as f32 * 0.05), ev, ev * (0.7 + (i % 13) as f32 * 0.05)];
            let p = known.apply_f32(*src);
            let y = luminance_2020(p);
            let o = 1.0 - (-2.5 * y).exp();
            let k = camera_chroma(o);
            *dst = p.map(|v| (o + (v * o / y - o) * k).clamp(0.0, 0.999));
        }
        let fit = fit_pairs(&sensor, &reference).unwrap();
        // relative to the matrix, which already carries the average colourfulness
        let chroma = fit.tone.chroma();
        assert!(chroma[6] < 0.6 * chroma[1], "highlights bleach relative to shadows: {chroma:?}");
        // and the rendered highlights land on the camera's, far closer than without the curve
        let with = ToneMap::camera(&fit.tone, 0.0, 0.0, 0.0);
        let without = ToneMap::camera(&fit.tone.with_chroma([1.0; lightcraft_pipeline::tone::CHROMA_N]).unwrap(), 0.0, 0.0, 0.0);
        let highlight_error = |map: &ToneMap| -> f64 {
            sensor
                .data
                .iter()
                .zip(&reference.data)
                .filter(|(_, y)| luminance_2020(**y) > 0.7)
                .map(|(x, y)| {
                    let p = displayed(fit.matrix.apply(x.map(f64::from)), map);
                    (0..3).map(|c| (p[c] - f64::from(y[c])).powi(2)).sum::<f64>()
                })
                .sum()
        };
        let (a, b) = (highlight_error(&without), highlight_error(&with));
        assert!(b < 0.5 * a, "highlight error {a:.4} -> {b:.4}");
    }

    /// Pooled pairs of several "photos" recover the camera's matrix, and a photo given that
    /// colour model (a camera profile) keeps it, fitting only its own tone.
    #[test]
    fn profile_colour_is_pooled_and_then_used_as_given() {
        let known = Mat3([[1.8, -0.4, -0.1], [-0.2, 1.5, -0.1], [-0.05, -0.3, 1.7]]);
        let photo = |seed: usize, strength: f32| {
            let mut sensor = RgbFrame::new(64, 48);
            let mut reference = sensor.clone();
            for (i, (src, dst)) in sensor.data.iter_mut().zip(&mut reference.data).enumerate() {
                let i = i + seed * 7;
                let ev = 0.04 + (i % 23) as f32 * 0.02;
                *src = [ev * (0.7 + (i % 11) as f32 * 0.05), ev, ev * (0.7 + (i % 13) as f32 * 0.05)];
                let p = known.apply_f32(*src);
                let y = luminance_2020(p);
                // each photo has its own tone (DRO, picture style)
                *dst = p.map(|v| v * (1.0 - (-strength * y).exp()) / y);
            }
            (sensor, reference)
        };
        let mut pool = Vec::new();
        for seed in 0..4 {
            let (sensor, reference) = photo(seed, 2.0 + seed as f32 * 0.5);
            pool.extend(collect_pairs(&sensor, &reference).unwrap().0);
        }
        let (matrix, _) = fit_profile(&pool).unwrap();
        // the camera's colours (luminance-normalised: the tone curve sets brightness)
        for x in [[0.8, 1.0, 0.75], [1.1, 1.0, 0.8], [0.75, 1.0, 1.2], [1.0; 3]] {
            let (a, b) = (matrix.apply(x), known.apply(x));
            let (la, lb) = (luma(a), luma(b));
            assert!((0..3).all(|c| (a[c] / la - b[c] / lb).abs() < 0.01), "{x:?}: {a:?} vs {b:?}");
        }
        let (sensor, reference) = photo(9, 3.5);
        let look = fit_pairs_with(&sensor, &reference, Some((matrix, None))).unwrap();
        assert_eq!(look.matrix, matrix);
        assert!(look.hue_sat.is_none());
        let tone = ToneMap::camera(&look.tone, 0.0, 0.0, 0.0);
        let samples = reference.data.iter().filter(|y| y.iter().all(|v| *v > 0.004 && *v < 0.98)).count();
        let error = sensor
            .data
            .iter()
            .zip(&reference.data)
            // Real JPEG targets are bounded; synthetic out-of-display highlights aren't
            // training correspondences and our new shoulder must contain them.
            .filter(|(_, y)| y.iter().all(|v| *v > 0.004 && *v < 0.98))
            .map(|(x, y)| {
                let p = displayed(look.matrix.apply(x.map(f64::from)), &tone);
                (0..3).map(|c| (p[c] - f64::from(y[c])).powi(2)).sum::<f64>() / 3.0
            })
            .sum::<f64>()
            / samples as f64;
        assert!(error.sqrt() < 0.02, "this photo's own tone is followed: RMS {}", error.sqrt());
    }

    /// Matrices fitted to real files: rows led by another channel's input are refused, ordinary ones kept.
    #[test]
    fn a_fitted_matrix_led_by_another_channel_is_refused() {
        let eos_400d = Mat3([[1.105, 0.017, -0.158], [-0.301, 1.387, -0.076], [2.970, -4.496, 2.569]]);
        assert!(!plausible_matrix(&eos_400d), "blue row led by red");
        // only the blue row of this fit is known; the first two are ordinary
        let x_s10_row = Mat3([[1.2, -0.1, -0.1], [-0.2, 1.3, -0.1], [-1.9, 1.58, 1.39]]);
        assert!(!plausible_matrix(&x_s10_row), "blue row led by green");
        let eos_400d_all = Mat3([[1.063, 0.073, -0.169], [-0.205, 1.267, -0.055], [2.066, -3.371, 2.376]]);
        assert!(!plausible_matrix(&eos_400d_all), "red at 2.07 under a blue of only 2.38");
        let z7_ii = Mat3([[1.791, -0.633, -0.149], [-0.305, 1.390, -0.089], [-0.020, -1.653, 2.675]]);
        assert!(plausible_matrix(&z7_ii));
        // only the blue row of this fit is known; the first two are the Z 7II's
        let eos_6d_row = Mat3([z7_ii.0[0], z7_ii.0[1], [1.862, -4.651, 3.871]]);
        assert!(plausible_matrix(&eos_6d_row), "a cross weight of 1.86 under a blue of 3.87 is kept");
        assert!(plausible_matrix(&Mat3::IDENTITY));
    }

    /// Training pairs spanning only olive and yellow, made by a matrix fitted to such a photo that tints grey by 1.45,
    /// are fitted with grey pulled back to neutral; the same kind of fit from a diverse scene is kept as the
    /// least-squares solution.
    #[test]
    fn a_fit_from_one_hue_keeps_grey_neutral_and_a_diverse_fit_is_unchanged() {
        let pairs_of = |m: &Mat3, inputs: &[[f64; 3]]| -> Vec<([f64; 3], [f64; 3])> { inputs.iter().map(|x| (*x, m.apply(*x))).collect() };
        let a7r3 = Mat3([[2.1826, -1.3582, 0.2936], [-0.5026, 1.6480, -0.1712], [0.5071, -1.3923, 1.6567]]);
        assert!(neutral_tint(&a7r3) > 1.4, "the reported fit tints grey");
        // olive and yellow hues only, at three brightness levels
        let mut olive = Vec::new();
        for level in [0.15, 0.4, 0.8] {
            for r in 0..5 {
                for g in 0..5 {
                    for b in 0..5 {
                        let (r, g, b) = (0.8 + 0.1 * f64::from(r), 0.9 + 0.05 * f64::from(g), 0.2 + 0.075 * f64::from(b));
                        olive.push([level * r, level * g, level * b]);
                    }
                }
            }
        }
        let fitted = fit_matrix(&pairs_of(&a7r3, &olive), true).expect("an anchored fit is kept").0;
        assert!(neutral_tint(&fitted) <= MAX_NEUTRAL_TINT, "grey is back near neutral: {:?}", fitted.0);
        assert!(neutral_tint(&fitted) < neutral_tint(&a7r3));

        let z7_ii = Mat3([[1.791, -0.633, -0.149], [-0.305, 1.390, -0.089], [-0.020, -1.653, 2.675]]);
        assert!(neutral_tint(&z7_ii) <= MAX_NEUTRAL_TINT);
        let levels = [0.1, 0.35, 0.7, 1.0];
        let mut diverse = Vec::new();
        for r in levels {
            for g in levels {
                for b in levels {
                    diverse.push([r, g, b]);
                    diverse.push([0.5 * r + 0.05, 0.5 * g + 0.05, 0.5 * b + 0.05]);
                }
            }
        }
        let kept = fit_matrix(&pairs_of(&z7_ii, &diverse), true).expect("a neutral fit is kept").0;
        for (row, want) in kept.0.iter().zip(&z7_ii.0) {
            for (got, want) in row.iter().zip(want) {
                assert!((got - want).abs() < 0.03, "{:?} vs {:?}", kept.0, z7_ii.0);
            }
        }
    }

    #[test]
    fn a_photo_no_look_fits_keeps_its_camera_profiles_colour() {
        let table = HsvTable { hue_divisions: 1, sat_divisions: 2, val_divisions: 1, data: vec![[5.0, 1.2, 1.0]; 2], srgb_value: false };
        let colour = (Mat3([[1.8, -0.6, -0.2], [-0.3, 1.5, -0.2], [0.0, -0.4, 1.4]]), Some(table));
        let maker = lightcraft_pipeline::basecurves::camera("Nikon", "D780").unwrap();
        // a camera JPEG this dark teaches neither colour nor tone
        let sensor = RgbFrame::from_fn(32, 32, |x, y| [0.002 + 1e-4 * x as f32, 0.003, 0.002 + 1e-4 * y as f32]);
        let mut reference = sensor.clone();
        reference.map_in_place(|p| p.map(|v| 0.5 * v));
        let fitted = fit_pairs_with(&sensor, &reference, Some(colour.clone()));
        assert!(fitted.is_none());
        let look = with_profile_colour(fitted, Some(colour.clone()), || Some(maker)).expect("the profile's colour");
        assert_eq!((look.matrix, look.hue_sat, look.tone), (colour.0, colour.1.clone(), maker));
        // a photo's own look wins; without a profile there is nothing to keep
        let own = CameraLook { matrix: Mat3::IDENTITY, tone: maker, hue_sat: None };
        let kept = with_profile_colour(Some(own), Some(colour), || unreachable!()).unwrap();
        assert_eq!((kept.matrix, kept.hue_sat), (Mat3::IDENTITY, None));
        assert!(with_profile_colour(None, None, || unreachable!()).is_none());
    }

    #[test]
    fn hue_sat_passes_black_and_non_finite_pixels_through() {
        let table = HsvTable { hue_divisions: 4, sat_divisions: 2, val_divisions: 1, data: vec![[10.0, 1.5, 1.0]; 8], srgb_value: false };
        let hue_sat = HueSat::new(&table).unwrap();
        assert_eq!(hue_sat.apply([0.0; 3]), [0.0; 3]);
        let nan = hue_sat.apply([f32::NAN, 0.2, 0.1]);
        assert!(nan[0].is_nan() && nan[1] == 0.2 && nan[2] == 0.1);
        assert!(fit_hue_sat(&[], &Mat3::IDENTITY).is_none(), "too few samples");
    }

    #[test]
    fn sony_nikon_and_panasonic_raws_get_a_file_local_look() {
        assert!([RawFormat::Arw, RawFormat::Nef, RawFormat::Nrw, RawFormat::Rw2].into_iter().all(file_local_look));
        assert!(![RawFormat::Dng, RawFormat::Cr2, RawFormat::Raf].into_iter().any(file_local_look));
    }

    /// A public D7500 NEF (skipped without the corpus): its look is fitted to its own JPEG and white
    /// balance is relative to the as-shot look.
    #[test]
    fn corpus_nef_gets_a_camera_look() {
        let path = std::env::var_os("LIGHTCRAFT_CORPUS")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../corpus"))
            .join("raw/nef-nikon-d7500-lossless14.nef");
        let Ok(bytes) = std::fs::read(&path) else {
            eprintln!("skip: {} absent", path.display());
            return;
        };
        let (_, info) = crate::files::load_bytes(&bytes, 400).unwrap();
        assert!(info.camera_tone.is_some(), "no camera look fitted");
        assert!(info.relative_wb && info.as_shot_temp == 6500.0 && info.as_shot_tint == 0.0);
    }

    /// A public DC-FZ1000 II RW2 shot at 4:3 on its 3:2 sensor (skipped without the corpus): the default crop is 4:3
    /// while the embedded JPEG shows the whole sensor; the look is still fitted, against the matching part of it.
    #[test]
    fn corpus_rw2_with_an_in_camera_crop_gets_a_camera_look() {
        let path = std::env::var_os("LIGHTCRAFT_CORPUS")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../corpus"))
            .join("raw/rw2-panasonic-fz1000m2-4x3.rw2");
        let Ok(bytes) = std::fs::read(&path) else {
            eprintln!("skip: {} absent", path.display());
            return;
        };
        let (img, info) = crate::files::load_bytes(&bytes, 400).unwrap();
        assert_eq!((img.width, img.height), (400, 300), "framed in the in-camera aspect ratio");
        assert!(info.camera_tone.is_some(), "no camera look fitted");
        assert!(info.relative_wb && info.as_shot_temp == 6500.0 && info.as_shot_tint == 0.0);
    }

    #[test]
    fn rejects_monochrome_invalid_and_unrelated_previews() {
        let mut sensor = RgbFrame::new(32, 32);
        let mut reference = sensor.clone();
        for (i, p) in sensor.data.iter_mut().enumerate() {
            *p = [0.1 + (i % 13) as f32 * 0.02, 0.15, 0.1];
        }
        reference.data.fill([0.2; 3]);
        assert!(fit_pairs(&sensor, &reference).is_none());
        reference.data.fill([f32::NAN; 3]);
        assert!(fit_pairs(&sensor, &reference).is_none());
        for (i, (src, dst)) in sensor.data.iter_mut().zip(&mut reference.data).enumerate() {
            *src = [0.04 + (i % 11) as f32 * 0.02, 0.05 + (i % 17) as f32 * 0.01, 0.03 + (i % 23) as f32 * 0.01];
            *dst = [0.05 + (i % 7) as f32 * 0.07, 0.05 + (i % 19) as f32 * 0.02, 0.05 + (i % 29) as f32 * 0.01];
        }
        assert!(fit_pairs(&sensor, &reference).is_none());
        sensor.data.fill([0.1, 0.15, 0.12]);
        assert!(fit_pairs(&sensor, &reference).is_none());
        reference.data.truncate(8);
        assert!(fit_pairs(&sensor, &reference).is_none());
    }
}
