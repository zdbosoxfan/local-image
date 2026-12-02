//! Keys of the vector tools' preview documents, which the canvas shows in place of the session's
//! (`canvas::display_doc`).
//!
//! The CPU and GPU canvas textures and the Navigator redraw only when the document revision or
//! the preview key changes, so two tools must never hand them the same key: tools that count
//! their previews from 1 would otherwise each show the other's preview. Every kind owns the key's
//! top byte and puts its own counter below it.
//!
//! The raster previews keep their own keys: Move, Patch, brush strokes, Free Transform, Puppet
//! Warp and Duotone use bits below 56 (top byte 0), Gradient and Adjustments top bytes 4 to 15,
//! Layer Style 128 and up, and a live adjustment layer a hash of its settings. The kinds here
//! start at 16, so they meet none of the others' counters.

/// Where a vector preview comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Kind {
    Symbols = 16,
    Pen,
    Paint,
    PathText,
    Pencil,
    Layout,
    Corners,
    Shape,
    Constructive,
    VectorBrush,
    BlobEraser,
    Envelope,
    DirectSelect,
    AnchorTools,
    DistortTools,
    Eyedropper,
    PdfImport,
    PathCommands,
    GraphicStyles,
    LivePaint,
    PathEffects,
    Repeat,
    ClipCompound,
    FillStroke,
    FrameCompose,
    Blend,
    Width,
    TransformTools,
    Mesh,
    SvgImport,
    Swatches,
    Recolor,
    AffinityImport,
}

impl Kind {
    /// The key of this kind's preview number `n`.
    pub(crate) fn key(self, n: u64) -> u64 {
        (self as u64) << 56 | (n & ((1 << 56) - 1))
    }
}
