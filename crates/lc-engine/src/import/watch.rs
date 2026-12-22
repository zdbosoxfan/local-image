//! Auto Import: the files of the watched folder an import is done with.

use super::{ImportMode, ImportOptions, OnDeleted, PreparedItem};
use crate::Session;

/// The watched files among `items` that are not tried again once the batch is committed: copied,
/// already in the library, or not readable as a photo. A copy its destination couldn't take stays
/// due for the next scan. Only an import as Auto Import runs it (a copy that leaves deleted photos
/// deleted) settles watched files.
pub(super) fn settled(s: &Session, opts: &ImportOptions, items: &[PreparedItem]) -> Vec<String> {
    if opts.mode != ImportMode::Copy || opts.on_deleted != OnDeleted::Skip {
        return Vec::new();
    }
    items
        .iter()
        .filter_map(|item| match item {
            PreparedItem::Ready(file) => Some(&file.path),
            PreparedItem::Duplicate { path, .. } | PreparedItem::Failed(path, _) => Some(path),
            PreparedItem::TransferFailed(..) | PreparedItem::Kept(_) | PreparedItem::Promote(..) => None,
        })
        .filter(|path| s.auto_import_seen.contains_key(*path))
        .cloned()
        .collect()
}
