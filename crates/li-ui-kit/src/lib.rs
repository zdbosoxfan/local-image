//! Shared design-system backend. The app UI crates re-export it and add their domain-specific controls.
#![forbid(unsafe_code)]
#![expect(clippy::let_underscore_must_use, reason = "baseline 2026-10-25: unreviewed")]

pub mod color_icon_data;
pub mod color_icons;
pub mod file_dialog;
pub mod fonts;
pub mod icon_data;
pub mod icons;
pub mod library;
pub mod library_icons;
pub mod mono_tool_icons;
pub mod theme;
pub mod tool_icon_data;
pub mod tool_tip;
pub mod vector_icon_data;
pub mod vectorscope;

pub mod histogram;
pub mod notices;
pub mod progress;
pub mod slider;
pub mod widget_style;
pub mod widgets;

#[cfg(test)]
mod tests;
