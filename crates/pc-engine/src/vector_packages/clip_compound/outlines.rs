//! Reuse pc-text's native outline adapter; do not add another text shaper.
use super::super::path_text::{curves, on_path};
use photocraft_doc::Path;

pub fn path(paints: &[on_path::PaintedOutline]) -> Path {
    let mut path = Path::default();
    for (_, part) in curves::paths(paints) {
        path.subpaths.extend(part.subpaths);
    }
    path
}
