//! Texel formats of layer and mask pages, and the conversion of document tiles into them.

use std::collections::HashMap;
use std::sync::Arc;

use photocraft_color::{PixelFormat, SampleType};
use photocraft_geom::{TILE_SIZE, TileCoord};
use photocraft_raster::{Surface, Tile};

use crate::fx;
use crate::plan::Role;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TexKind {
    /// RGBA8 tiles copied verbatim.
    Rgba8Direct,
    /// Other 8-bit formats converted to RGBA8.
    Rgba8,
    /// 16/32-bit formats converted to RGBA16F.
    Rgba16F,
    /// CPU-decoded float32 for Blend If and native tones, including RGB8: a UNORM load's
    /// implementation-dependent rounding must not decide an inclusive threshold.
    Rgba32F,
    /// GRAY8 masks copied verbatim.
    R8Direct,
    /// Other masks as R32F.
    R32F,
}

impl TexKind {
    pub(crate) fn for_surface(role: Role, f: PixelFormat, precise: bool) -> Self {
        match role {
            Role::Content | Role::ShapeFill | Role::Stroke if precise => TexKind::Rgba32F,
            Role::Content | Role::ShapeFill | Role::Stroke if f == PixelFormat::RGBA8 => TexKind::Rgba8Direct,
            Role::Content | Role::ShapeFill | Role::Stroke if f.sample == SampleType::U8 => TexKind::Rgba8,
            Role::Content | Role::ShapeFill | Role::Stroke => TexKind::Rgba16F,
            Role::Mask if f == PixelFormat::GRAY8 => TexKind::R8Direct,
            Role::Mask => TexKind::R32F,
        }
    }
    pub(crate) fn format(self) -> wgpu::TextureFormat {
        match self {
            TexKind::Rgba8Direct | TexKind::Rgba8 => wgpu::TextureFormat::Rgba8Unorm,
            TexKind::Rgba16F => wgpu::TextureFormat::Rgba16Float,
            TexKind::Rgba32F => wgpu::TextureFormat::Rgba32Float,
            TexKind::R8Direct => wgpu::TextureFormat::R8Unorm,
            TexKind::R32F => wgpu::TextureFormat::R32Float,
        }
    }
    pub(crate) fn bytes_per_pixel(self) -> usize {
        match self {
            TexKind::Rgba8Direct | TexKind::Rgba8 => 4,
            TexKind::Rgba16F => 8,
            TexKind::Rgba32F => 16,
            TexKind::R8Direct => 1,
            TexKind::R32F => 4,
        }
    }
}

/// Distinct tiles converted per parallel batch: bounds the converted texels held at once (64 MiB
/// of RGBA32F).
const CONVERT_BATCH: usize = 64;

/// Convert `tiles` of `surface` to `kind` texels and hand each distinct tile, the coordinates
/// sharing it and its texels to `put`. Coordinates that share one `Arc` (a solid fill) take one
/// conversion.
pub(crate) fn convert_tiles(surface: &Surface, tiles: Vec<(TileCoord, &Arc<Tile>)>, kind: TexKind, mut put: impl FnMut(&Arc<Tile>, &[TileCoord], &[u8])) {
    let mut groups: Vec<(&Arc<Tile>, Vec<TileCoord>)> = Vec::new();
    let mut index: HashMap<*const Tile, usize> = HashMap::new();
    for (c, t) in tiles {
        let i = *index.entry(Arc::as_ptr(t)).or_insert_with(|| {
            groups.push((t, Vec::new()));
            groups.len() - 1
        });
        groups[i].1.push(c);
    }
    let space = photocraft_color::convert::active_cmyk_space();
    for batch in groups.chunks(CONVERT_BATCH) {
        let jobs: Vec<(&Arc<Tile>, TileCoord)> = batch.iter().map(|(t, cs)| (*t, cs[0])).collect();
        let converted = fx::par_map(jobs, |(t, c)| {
            // The CMYK profile is thread-local, so each worker enters the caller's.
            photocraft_color::convert::with_cmyk_space(space.as_ref(), || convert_tile(surface, Some(t), kind, c))
        });
        for ((t, cs), bytes) in batch.iter().zip(&converted) {
            put(t, cs, bytes);
        }
    }
}

/// Tile pixels in the texture's format. `tile = None` gives the default pixel everywhere.
pub(crate) fn convert_tile(surface: &Surface, tile: Option<&Arc<Tile>>, kind: TexKind, c: TileCoord) -> Vec<u8> {
    if let (Some(t), TexKind::Rgba8Direct | TexKind::R8Direct) = (tile, kind) {
        return t.bytes().to_vec();
    }
    let n = (TILE_SIZE * TILE_SIZE) as usize;
    let fmt = surface.format();
    let ch = fmt.channels();
    if let (Some(t), TexKind::Rgba16F) = (tile, kind)
        && let Some(out) = rgb_gray16_to_f16(&fmt, t.bytes())
    {
        return out;
    }
    let raw: Vec<f32> = match tile {
        Some(_) => surface.read_region(c.rect()),
        None => surface.default_pixel().repeat(n),
    };
    let mut out = Vec::with_capacity(n * kind.bytes_per_pixel());
    for px in raw.chunks_exact(ch) {
        match kind {
            TexKind::Rgba8Direct | TexKind::Rgba8 => {
                let v = photocraft_raster::to_rgba(&fmt, px);
                out.extend(v.map(|x| (x.clamp(0.0, 1.0) * 255.0 + 0.5) as u8));
            }
            TexKind::Rgba16F => {
                let v = photocraft_raster::to_rgba(&fmt, px);
                for x in v {
                    out.extend(half::f16::from_f32(x).to_le_bytes());
                }
            }
            TexKind::Rgba32F => {
                out.extend(photocraft_raster::to_rgba(&fmt, px).into_iter().flat_map(f32::to_le_bytes));
            }
            TexKind::R8Direct => out.push((px[0].clamp(0.0, 1.0) * 255.0 + 0.5) as u8),
            TexKind::R32F => out.extend(px[0].to_le_bytes()),
        }
    }
    out
}

/// RGBA16F texels of a 16-bit RGB or grayscale tile, through a table of every sample's half: the
/// bytes [`convert_tile`] would compute one sample at a time. `None` for other formats.
fn rgb_gray16_to_f16(fmt: &PixelFormat, bytes: &[u8]) -> Option<Vec<u8>> {
    use photocraft_color::ColorMode;
    static HALF: std::sync::LazyLock<Vec<[u8; 2]>> =
        std::sync::LazyLock::new(|| (0..=u16::MAX).map(|v| half::f16::from_f32(f32::from(v) / 65535.0).to_le_bytes()).collect());
    let color = match (fmt.sample, fmt.mode) {
        (SampleType::U16, ColorMode::Rgb) => [0, 1, 2],
        (SampleType::U16, ColorMode::Grayscale | ColorMode::Bitmap | ColorMode::Duotone) => [0; 3],
        _ => return None,
    };
    let table: &[[u8; 2]] = &HALF;
    let ch = fmt.channels();
    let mut out = Vec::with_capacity((TILE_SIZE * TILE_SIZE) as usize * TexKind::Rgba16F.bytes_per_pixel());
    for px in bytes.chunks_exact(ch * 2) {
        let sample = |i: usize| table[usize::from(u16::from_ne_bytes([px[i * 2], px[i * 2 + 1]]))];
        for i in color {
            out.extend(sample(i));
        }
        out.extend(if fmt.alpha { sample(ch - 1) } else { half::f16::ONE.to_le_bytes() });
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use photocraft_geom::Rect;

    #[test]
    fn threshold_sources_upload_cpu_decoded_sample_bits() {
        for sample in [SampleType::U8, SampleType::U16, SampleType::F32] {
            let format = PixelFormat::new(photocraft_color::ColorMode::Rgb, sample, true);
            let surface = Surface::with_default(format, &[200.0 / 255.0, 50.0 / 255.0, 1.0, 0.8]);
            assert_eq!(TexKind::for_surface(Role::Content, format, true), TexKind::Rgba32F);
            let bytes = convert_tile(&surface, None, TexKind::Rgba32F, TileCoord::new(0, 0));
            let actual: [u32; 4] = std::array::from_fn(|c| u32::from_le_bytes(bytes[c * 4..c * 4 + 4].try_into().unwrap()));
            let expected = photocraft_raster::to_rgba(&format, &surface.default_pixel()).map(f32::to_bits);
            assert_eq!(actual, expected, "{sample:?}");
        }
        assert_eq!(TexKind::for_surface(Role::Content, PixelFormat::RGBA8, false), TexKind::Rgba8Direct);
    }

    #[test]
    fn sixteen_bit_tiles_upload_the_half_float_of_every_sample_value() {
        use photocraft_color::ColorMode;
        let (area, tc) = (Rect::new(0, 0, TILE_SIZE, TILE_SIZE), TileCoord::new(0, 0));
        for (mode, alpha) in [
            (ColorMode::Rgb, true),
            (ColorMode::Rgb, false),
            (ColorMode::Grayscale, true),
            (ColorMode::Grayscale, false),
            (ColorMode::Duotone, true),
            (ColorMode::Cmyk, true),
        ] {
            let fmt = PixelFormat::new(mode, SampleType::U16, alpha);
            // A tile has 65,536 pixels: every channel takes every value, each from its own start.
            let samples: Vec<u8> =
                (0..=u16::MAX).flat_map(|v| (0..fmt.channels() as u16).map(move |i| v.wrapping_add(i * 9973))).flat_map(u16::to_ne_bytes).collect();
            let s = Surface::from_interleaved(fmt, area, &samples);
            let expected: Vec<u8> = s
                .read_region(area)
                .chunks_exact(fmt.channels())
                .flat_map(|px| photocraft_raster::to_rgba(&fmt, px))
                .flat_map(|x| half::f16::from_f32(x).to_le_bytes())
                .collect();
            assert!(convert_tile(&s, s.tile(tc), TexKind::Rgba16F, tc) == expected, "{fmt:?}");
        }
    }

    #[test]
    fn shared_tiles_convert_once_in_the_callers_cmyk_profile() {
        use photocraft_color::convert::{CmykSpace, cmyk_to_rgb, with_cmyk_space};
        let profile = photocraft_cms::synth::cmyk_profile(&photocraft_cms::synth::CmykParams {
            description: "Tile conversion fixture".into(),
            tvi: [0.26, 0.26, 0.26, 0.3],
            grid_a2b: 5,
            grid_b2a: 9,
            ..Default::default()
        })
        .unwrap()
        .to_bytes();
        let space = CmykSpace::for_profile(Some(&profile)).unwrap();
        let px = [0.0, 0.5, 0.5, 0.0, 1.0];
        let ink = [px[0], px[1], px[2], px[3]];
        assert_ne!(cmyk_to_rgb(ink), with_cmyk_space(Some(&space), || cmyk_to_rgb(ink)), "the fixture profile changes the colour");
        let cmyk16 = PixelFormat::new(photocraft_color::ColorMode::Cmyk, SampleType::U16, true);
        for (fmt, wide) in [(PixelFormat::RGBA8, 3), (PixelFormat::RGBA16, CONVERT_BATCH + 5), (PixelFormat::RGBA32F, 3), (cmyk16, 3)] {
            let kind = TexKind::for_surface(Role::Content, fmt, false);
            let n = fmt.channels();
            let area = Rect::new(0, 0, wide as i32 * TILE_SIZE, 2 * TILE_SIZE);
            let mut s = Surface::new(fmt);
            // The bottom row keeps the fill's one tile; each tile of the top row gets its own.
            s.fill_rect(area, &px[..n]);
            for tx in 0..wide as i32 {
                s.fill_rect(Rect::new(tx * TILE_SIZE, 0, tx * TILE_SIZE + 1, 1), &[tx as f32 / 100.0; 5][..n]);
            }
            let tiles: Vec<_> = area.tiles().filter_map(|c| s.tile(c).map(|t| (c, t))).collect();
            let mut converted = 0;
            let mut seen = Vec::new();
            with_cmyk_space(Some(&space), || {
                convert_tiles(&s, tiles, kind, |t, cs, bytes| {
                    converted += 1;
                    assert!(bytes == convert_tile(&s, Some(t), kind, cs[0]), "{fmt:?} {cs:?}");
                    assert!(cs.iter().all(|&c| Arc::ptr_eq(s.tile(c).unwrap(), t)), "{fmt:?} {cs:?}");
                    seen.extend_from_slice(cs);
                });
            });
            assert_eq!(converted, wide + 1, "{fmt:?}");
            seen.sort();
            let mut want: Vec<_> = area.tiles().collect();
            want.sort();
            assert_eq!(seen, want, "{fmt:?}");
        }
    }
}
