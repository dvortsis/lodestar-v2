//! The free space on a volume: what a pre-migration snapshot checks before
//! it's taken, and what the updater checks before an
//! install (X-aud-snapshot-space). One reading for both.

use std::path::Path;

/// Bytes free to this process on the volume that holds `dir` (`statvfs`'s
/// available blocks on Unix, `GetDiskFreeSpaceExW` on Windows); `None`
/// where that can't be read. What a caller does without a reading is its
/// own call: a snapshot makes no check, the updater refuses.
pub fn free_bytes(dir: &Path) -> Option<u64> {
    fs4::available_space(dir).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_has_a_reading() {
        let dir = tempfile::tempdir().unwrap();
        assert!(free_bytes(dir.path()).is_some());
        // Windows reads a missing folder's volume; Unix can't stat it.
        #[cfg(unix)]
        assert_eq!(free_bytes(&dir.path().join("missing")), None);
    }
}
