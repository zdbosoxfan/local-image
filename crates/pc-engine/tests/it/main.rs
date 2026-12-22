//! Single integration-test binary for this crate (one link instead of one per file).
#![expect(clippy::let_underscore_must_use, reason = "baseline 2026-10-25: unreviewed")]

mod brush_smoothing;
mod camera_raw_noise_clamp;
mod convert_profile_dither;
mod eraser_locked;
mod finite_command_params;
mod gallery_colours;
mod gauss_small_sigma;
mod guide_layout_limit;
mod hdr_gamma_direction;
mod keyboard_shortcut_bulk;
mod layer_props_several;
mod move_bounds_after_erase;
mod panic_hunt;
mod path_blur_speed_clamp;
#[cfg(feature = "corpus")]
mod photoshop_oracles;
mod prefs_usage;
mod rendering_preferences;
mod shape_pattern_paint;
mod smart_psd;
mod text_gamma;
mod unicode_colors;
mod vectorize;

mod vector_foundation_gpu;

mod export_shape_strokes;
