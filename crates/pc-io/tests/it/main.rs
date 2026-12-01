//! Single integration-test binary for this crate (one link instead of one per file).
#![expect(clippy::allow_attributes_without_reason, clippy::let_underscore_must_use, reason = "baseline 2026-10-25: unreviewed")]

mod adjust_blend_roundtrip;
mod annotations;
mod artboard_guide_order;
mod banded;
#[cfg(feature = "corpus")]
mod blend_modes_corpus;
mod cancel;
mod channels;
mod cmyk_export;
mod color;
mod common;
mod composite;
mod comps_artboards;
#[cfg(feature = "corpus")]
mod corpus;
mod corpus_regressions;
mod develop_layer_psd;
mod effects_multi;
mod flat;
#[cfg(all(feature = "corpus", feature = "heif"))]
mod heif;
#[cfg(not(feature = "heif"))]
mod heif_unsupported;
mod lab16;
mod large_psb;
mod modes;
mod multichannel_resources;
mod orientation;
mod overwrite_original;
mod pattern_fill_psd;
mod psd32_export;
mod psd_block_alignment;
mod psd_block_layout;
mod psd_damaged_merged;
mod psd_empty_channels;
mod psd_font_identity;
mod psd_kerning;
mod psd_structure;
mod psd_type_bounds;
mod psd_vertical_type;
mod raw;
mod roundtrip;
#[cfg(feature = "corpus")]
mod smart_corpus;
mod text_corpus;
mod text_styles;
#[cfg(feature = "corpus")]
mod tiff_corpus;
mod tiff_layers;
mod tiff_pages;
mod tiff_save_options;
mod vector;
mod xmp_export;

#[path = "../vector_fallback/roundtrip.rs"]
mod vector_fallback;
