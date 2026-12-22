//! Rendering that reports running out of memory.
//!
//! The compositor takes every RGBA buffer of a render from the [`BufferAlloc`] in its context:
//! [`InfallibleBufferAlloc`] aborts like any `Vec`, [`FallibleBufferAlloc`] returns the failure.

use std::convert::Infallible;

use photocraft_doc::Document;
use photocraft_geom::Rect;
use photocraft_raster::AllocationError;

use crate::{Buffer, render_bands_with};

/// Where a render gets its buffers. `Sync`, as tiles allocate in parallel.
pub(crate) trait BufferAlloc: Sync {
    type Error: Send;
    fn filled(&self, rect: Rect, color: [f32; 4]) -> Result<Buffer, Self::Error>;
    fn copy(&self, buffer: &Buffer) -> Result<Buffer, Self::Error>;

    fn transparent(&self, rect: Rect) -> Result<Buffer, Self::Error> {
        self.filled(rect, [0.0; 4])
    }

    /// A copy of `buffer` with every pixel's alpha set to 1.
    fn opaque_copy(&self, buffer: &Buffer) -> Result<Buffer, Self::Error> {
        let mut out = self.copy(buffer)?;
        for p in &mut out.px {
            p[3] = 1.0;
        }
        Ok(out)
    }
}

pub(crate) struct InfallibleBufferAlloc;

impl BufferAlloc for InfallibleBufferAlloc {
    type Error = Infallible;
    fn filled(&self, rect: Rect, color: [f32; 4]) -> Result<Buffer, Infallible> {
        Ok(Buffer::filled(rect, color))
    }
    fn copy(&self, buffer: &Buffer) -> Result<Buffer, Infallible> {
        Ok(buffer.clone())
    }
}

pub(crate) struct FallibleBufferAlloc;

impl BufferAlloc for FallibleBufferAlloc {
    type Error = AllocationError;
    fn filled(&self, rect: Rect, color: [f32; 4]) -> Result<Buffer, AllocationError> {
        let len = (rect.width() as usize).checked_mul(rect.height() as usize).ok_or(AllocationError::SizeOverflow)?;
        let mut px = reserve(len)?;
        px.resize(len, color);
        Ok(Buffer { rect, px })
    }
    fn copy(&self, buffer: &Buffer) -> Result<Buffer, AllocationError> {
        let mut px = reserve(buffer.px.len())?;
        px.extend_from_slice(&buffer.px);
        Ok(Buffer { rect: buffer.rect, px })
    }
}

/// An empty pixel vector with room for `len` pixels.
fn reserve(len: usize) -> Result<Vec<[f32; 4]>, AllocationError> {
    let bytes = len.checked_mul(std::mem::size_of::<[f32; 4]>()).ok_or(AllocationError::SizeOverflow)?;
    let mut px = Vec::new();
    if px.try_reserve_exact(len).is_err() {
        return Err(AllocationError::NotEnoughMemory { bytes });
    }
    Ok(px)
}

/// Why [`try_render_bands`] stopped. Bands before the failing one have already reached the sink.
#[derive(Debug, PartialEq, Eq)]
pub enum RenderBandsError<E> {
    /// An RGBA buffer could not be allocated. Other temporaries (masks, effect-map arrays) still
    /// abort when memory runs out.
    Allocation(AllocationError),
    /// The sink's own error.
    Sink(E),
}

/// [`crate::render_bands`], returning an error instead of aborting when the compositor cannot
/// allocate an RGBA buffer.
pub fn try_render_bands<E>(doc: &Document, rect: Rect, band_rows: i32, mut sink: impl FnMut(Buffer) -> Result<(), E>) -> Result<(), RenderBandsError<E>> {
    render_bands_with(doc, rect, band_rows, &FallibleBufferAlloc, RenderBandsError::Allocation, |band| sink(band).map_err(RenderBandsError::Sink))
}
