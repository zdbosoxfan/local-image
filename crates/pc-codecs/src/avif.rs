//! AVIF encoder (ravif/rav1e, pure Rust): 8-bit RGB(A) as is, 16-bit RGB(A) as 10-bit AV1.
use crate::{CodecError, EncodeOptions, Format, Image};
#[cfg(all(feature = "avif", not(target_arch = "wasm32")))]
use crate::{ChannelLayout, SampleType};

fn error(message: impl Into<String>) -> CodecError {
    CodecError::encode(Format::Avif, message.into())
}

/// Encode `src` as AVIF (sRGB, 4:4:4, 10-bit AV1) with `ravif` (rav1e). The image is converted to
/// RGB or RGBA; 16-bit samples keep 10 bits of precision (BT.601 full-range YCbCr computed here),
/// anything else is encoded from 8-bit samples. `quality` 1..=100, `speed` 1 (slow) ..= 10. EXIF
/// is embedded under `opts`' metadata policy; ICC is not supported by the muxer (the file is tagged
/// sRGB via `nclx`).
#[cfg(all(feature = "avif", not(target_arch = "wasm32")))]
pub fn encode_image(src: &Image, quality: u8, speed: u8, opts: &EncodeOptions) -> Result<Vec<u8>, CodecError> {
    if src.width() == 0 || src.height() == 0 {
        return Err(error("zero dimension"));
    }
    let alpha = src.layout().has_alpha();
    let layout = if alpha { ChannelLayout::Rgba } else { ChannelLayout::Rgb };
    let depth = if src.sample_type() == SampleType::U16 { SampleType::U16 } else { SampleType::U8 };
    let img = src.convert(layout, depth);
    let quality = quality.clamp(1, 100) as f32;
    let mut enc = ravif::Encoder::new().with_quality(quality).with_alpha_quality(quality).with_speed(speed.clamp(1, 10));
    if opts.embed_metadata
        && let Some(exif) = img.meta.exif.as_deref()
    {
        enc = enc.with_exif(crate::orientation::encoded_exif(exif, opts.keep_orientation).into_owned());
    }
    let (w, h) = (img.width() as usize, img.height() as usize);
    if depth == SampleType::U16 {
        let samples: Vec<u16> = img.data().as_chunks::<2>().0.iter().map(|b| u16::from_ne_bytes(*b)).collect();
        return avif_10bit(&enc, w, h, layout.channels(), &samples);
    }
    let px: Vec<ravif::RGBA8> = if alpha {
        img.data().as_chunks::<4>().0.iter().map(|&[r, g, b, a]| ravif::RGBA8::new(r, g, b, a)).collect()
    } else {
        img.data().as_chunks::<3>().0.iter().map(|&[r, g, b]| ravif::RGBA8::new(r, g, b, 255)).collect()
    };
    Ok(enc.encode_rgba(ravif::Img::new(&px[..], w, h)).map_err(|e| error(e.to_string()))?.avif_file)
}

/// AVIF needs the `avif` feature on a native target; this build has neither, so it always errors.
#[cfg(not(all(feature = "avif", not(target_arch = "wasm32"))))]
pub fn encode_image(_src: &Image, _quality: u8, _speed: u8, _opts: &EncodeOptions) -> Result<Vec<u8>, CodecError> {
    Err(error("AVIF encoding is not available in this build"))
}

/// 16-bit RGB(A) to 10-bit BT.601 full-range YCbCr planes (the matrix `ravif` uses for 8-bit input).
#[cfg(all(feature = "avif", not(target_arch = "wasm32")))]
fn avif_10bit(enc: &ravif::Encoder, w: usize, h: usize, channels: usize, s: &[u16]) -> Result<Vec<u8>, CodecError> {
    const K: [f32; 3] = li_color::convert::LUMA_601;
    let v = |x: u16| x as f32 * (1023.0 / 65535.0);
    let planes = s.chunks_exact(channels).map(|c| {
        let rgb = [v(c[0]), v(c[1]), v(c[2])];
        let y = li_color::convert::rgb_to_gray(rgb);
        let cb = (rgb[2] - y) * (0.5 / (1.0 - K[2])) + 512.0;
        let cr = (rgb[0] - y) * (0.5 / (1.0 - K[0])) + 512.0;
        [y, cb, cr].map(|v| v.round().clamp(0.0, 1023.0) as u16)
    });
    let alpha_at = |c: &[u16]| if channels == 4 { c[3] } else { u16::MAX };
    let has_alpha = s.chunks_exact(channels).any(|c| alpha_at(c) != u16::MAX);
    let alpha = has_alpha.then(|| s.chunks_exact(channels).map(move |c| ((alpha_at(c) as u32 * 1023 + 32767) / 65535) as u16));
    let r = enc
        .encode_raw_planes_10_bit(w, h, planes, alpha, ravif::PixelRange::Full, ravif::MatrixCoefficients::BT601)
        .map_err(|e| error(e.to_string()))?;
    Ok(r.avif_file)
}
