//! Model download, masking status and on-device model strings awaiting translation (owner:
//! translation work paused). New strings go on this list; remove entries as their translations
//! land in `catalogs/library`. The gap report in `tests.rs` reads it.

/// The model sheet, the masking status line and the on-device model list (2026-12-02).
pub const PENDING_MODEL_UI_TRANSLATIONS: &[&str] = &[];
