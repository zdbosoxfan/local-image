//! The colour description of a PNG `cICP` or HEIF `nclx`, and the HDR transfers it can name (PQ and
//! HLG, ITU-R BT.2100).
//!
//! No ICC tone curve describes those two, so [`linearize`] turns the samples into linear light
//! (32-bit float) instead: BT.2408's 203 cd/m² diffuse white is 1.0 and highlights stay above it.

use li_color::NamedSpace;
use li_color::transfer::{hlg_decode, pq_decode};

use crate::error::CodecError;
use crate::image::{ColorHint, Image, SampleType};
use crate::options::Limits;

const PQ: u16 = 16;
const HLG: u16 = 18;

const REFERENCE_WHITE_NITS: f64 = 203.0;
const PQ_PEAK_NITS: f64 = 10_000.0;
/// BT.2100's reference display for HLG, at which its system gamma is [`HLG_GAMMA`].
const HLG_PEAK_NITS: f64 = 1000.0;
const HLG_GAMMA: f32 = 1.2;

/// ITU-T H.273 code points, as written in the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cicp {
    /// Colour primaries: 1 BT.709, 9 BT.2020, 12 Display P3…
    pub primaries: u16,
    /// Transfer characteristics: 13 sRGB, 16 PQ, 18 HLG…
    pub transfer: u16,
}

impl Cicp {
    /// PQ or HLG: samples that [`linearize`] decodes.
    pub(crate) fn is_hdr(self) -> bool {
        matches!(self.transfer, PQ | HLG)
    }
}

/// `img`, integer gray or RGB samples in `cicp`'s PQ or HLG transfer, as linear light on its
/// primaries; alpha is unchanged. The ICC profile is dropped: it described the encoded samples.
pub(crate) fn linearize(img: Image, cicp: Cicp, limits: &Limits) -> Result<Image, CodecError> {
    let (w, h) = img.dimensions();
    let layout = img.layout();
    limits.check(w, h, layout, SampleType::F32)?;
    let hlg = cicp.transfer == HLG;
    // Unspecified primaries (2) are read as BT.709, unknown ones as BT.2020, where BT.2100 defines both.
    let space = match cicp.primaries {
        1 | 2 => NamedSpace::Srgb,
        12 => NamedSpace::DisplayP3,
        _ => NamedSpace::Rec2020,
    };
    let luma = if layout.is_gray() { [1.0, 0.0, 0.0] } else { space.rgb_space().luma().map(|v| v as f32) };
    // Every 16-bit code's light: relative to reference white for PQ, scene light for HLG.
    let light: Vec<f32> = (0..=u16::MAX)
        .map(|code| {
            let signal = f64::from(code) / f64::from(u16::MAX);
            (if hlg { hlg_decode(signal) } else { pq_decode(signal) * PQ_PEAK_NITS / REFERENCE_WHITE_NITS }) as f32
        })
        .collect();
    let mut samples = img.to_normalized();
    for pixel in samples.chunks_exact_mut(layout.channels()) {
        let color = &mut pixel[..layout.color_channels()];
        for v in color.iter_mut() {
            *v = light[usize::from((*v * f32::from(u16::MAX)).round() as u16)];
        }
        if hlg {
            // The OOTF: scene light to display light, by the luminance of the pixel.
            let y: f32 = color.iter().zip(luma).map(|(v, k)| *v * k).sum();
            let gain = y.powf(HLG_GAMMA - 1.0) * (HLG_PEAK_NITS / REFERENCE_WHITE_NITS) as f32;
            for v in color.iter_mut() {
                *v *= gain;
            }
        }
    }
    let mut out = Image::from_f32(w, h, layout, &samples)?.with_meta(img.meta);
    out.warnings = img.warnings;
    out.color_hint = Some(ColorHint::linear(space));
    out.source_bit_depth = img.source_bit_depth;
    out.source_float = img.source_float;
    out.orientation = img.orientation;
    Ok(out)
}
