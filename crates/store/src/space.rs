//! The free space on a volume: what a pre-migration snapshot checks before
//! it's taken ([`crate::schema`]), and what the updater checks before an
//! install (X-aud-snapshot-space). One reading for both.

use std::path::Path;

/// Bytes free to this process on the volume that holds `dir`; `None`
/// where that can't be read.
///
/// PENDING (step 0): reading it needs a dependency the store doesn't have
/// yet; until it's granted this answers `None`, which makes no check.
pub fn free_bytes(dir: &Path) -> Option<u64> {
    let _ = dir;
    None
}
