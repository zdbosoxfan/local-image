//! Equivalence + toolset GPU tests in one binary. `cr_float`, `denoise`, `fallback`, `memory`,
//! `quiesce` and `warm_up_exit` stay separate: they depend on process-global GPU state (fault
//! injection and the fatal-fault latch until `reset_failures`, buffer-pool accounting, context
//! shutdown, the exit-time quiesce barrier, the first warm-up in a process) that parallel renders
//! would disturb.
mod color_range_bounds;
mod equivalence;
mod parity;
#[path = "../support/mod.rs"]
mod support;
mod toolset;
