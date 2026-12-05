//! Free disk space for a blue/green rebuild (SEARCH-07). A rebuild writes
//! a whole new index beside the one serving, so it needs about that
//! index's size again on the same volume. It checks before it starts and
//! after every step, and stops (removing its `.building` folder) rather
//! than fill the disk under the serving index's live commits and, when it
//! shares the volume, the store.

use std::io;
use std::path::Path;
use std::sync::Arc;

use crate::index::Error;

/// Kept free beyond the estimate before a build starts, and the least a
/// build leaves free while it runs: room for the serving index's live
/// commits and the store's writes.
pub const HEADROOM: u64 = 1 << 30;

/// What answers [`FreeSpace`]: a directory's free bytes, if known.
type Probe = dyn Fn(&Path) -> Option<u64> + Send + Sync;

/// Bytes free to this process on a directory's volume, or `None` where
/// that can't be told (no check is made then).
#[derive(Clone)]
pub struct FreeSpace(Arc<Probe>);

impl FreeSpace {
    /// The volume's own figure: `statvfs`'s space available to
    /// unprivileged users on Unix, `GetDiskFreeSpaceExW` on Windows (which
    /// honours quotas).
    pub fn volume() -> FreeSpace {
        FreeSpace(Arc::new(|dir: &Path| fs4::available_space(dir).ok()))
    }

    /// Answers with `f`: for tests.
    #[doc(hidden)]
    pub fn new(f: impl Fn(&Path) -> Option<u64> + Send + Sync + 'static) -> FreeSpace {
        FreeSpace(Arc::new(f))
    }

    pub(crate) fn of(&self, dir: &Path) -> Option<u64> {
        (self.0)(dir)
    }
}

impl Default for FreeSpace {
    fn default() -> Self {
        FreeSpace::volume()
    }
}

impl std::fmt::Debug for FreeSpace {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("FreeSpace")
    }
}

/// The free space a build needs before it starts: the serving index's
/// size and a quarter more (a new schema can add fields), plus
/// [`HEADROOM`], less what its `.building` folder already holds.
pub(crate) fn needed(serving: u64, building: u64) -> u64 {
    serving
        .saturating_add(serving / 4)
        .saturating_add(HEADROOM)
        .saturating_sub(building)
}

/// The least a running build leaves free: [`HEADROOM`], or a twentieth of
/// the serving index if that's more.
pub(crate) fn floor(serving: u64) -> u64 {
    HEADROOM.max(serving / 20)
}

/// Whether `e` is a write that failed because the volume is full.
pub(crate) fn is_disk_full(e: &Error) -> bool {
    use tantivy::TantivyError as T;
    use tantivy::directory::error::OpenWriteError as W;
    let full = |e: &io::Error| e.kind() == io::ErrorKind::StorageFull;
    match e {
        Error::Io(e) | Error::Unfinished(e) => full(e),
        Error::Tantivy(T::IoError(e)) => full(e),
        Error::Tantivy(T::OpenWriteError(W::IoError { io_error, .. })) => full(io_error),
        Error::Tantivy(t) => {
            let mut next: Option<&(dyn std::error::Error + 'static)> = Some(t);
            while let Some(e) = next {
                if let Some(io) = e.downcast_ref::<io::Error>() {
                    return full(io);
                }
                if let Some(io) = e.downcast_ref::<Arc<io::Error>>() {
                    return full(io);
                }
                next = e.source();
            }
            false
        }
        _ => false,
    }
}

/// `n` bytes for a person: `1.4 GB`, `820 MB`, in powers of 1000 as file
/// managers show them.
pub(crate) fn bytes_text(n: u64) -> String {
    const GB: u64 = 1_000_000_000;
    const MB: u64 = 1_000_000;
    if n >= GB {
        format!("{:.1} GB", n as f64 / GB as f64)
    } else {
        format!("{} MB", n.div_ceil(MB))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_need_is_the_serving_size_and_a_quarter_plus_headroom_less_what_is_built() {
        assert_eq!(needed(0, 0), HEADROOM);
        assert_eq!(needed(4_000, 0), 5_000 + HEADROOM);
        assert_eq!(needed(4_000, 1_000), 4_000 + HEADROOM);
        // Built past the estimate: only what's left of the headroom.
        assert_eq!(needed(4_000, 5_000 + HEADROOM + 7), 0);
        assert_eq!(needed(u64::MAX, 0), u64::MAX);
    }

    #[test]
    fn the_floor_is_the_headroom_or_a_twentieth() {
        assert_eq!(floor(0), HEADROOM);
        assert_eq!(floor(HEADROOM * 40), HEADROOM * 2);
    }

    #[test]
    fn a_full_disk_is_told_through_each_wrapping() {
        let io = || io::Error::from(io::ErrorKind::StorageFull);
        assert!(is_disk_full(&Error::Io(io())));
        assert!(is_disk_full(&Error::Unfinished(io())));
        assert!(is_disk_full(&Error::Tantivy(
            tantivy::TantivyError::IoError(Arc::new(io()))
        )));
        assert!(is_disk_full(&Error::Tantivy(
            tantivy::TantivyError::OpenWriteError(
                tantivy::directory::error::OpenWriteError::wrap_io_error(io(), "x".into())
            )
        )));
        let other = io::Error::from(io::ErrorKind::PermissionDenied);
        assert!(!is_disk_full(&Error::Io(other)));
        assert!(!is_disk_full(&Error::Corrupt("x")));
    }

    #[test]
    fn bytes_read_as_a_file_manager_shows_them() {
        assert_eq!(bytes_text(1_400_000_000), "1.4 GB");
        assert_eq!(bytes_text(819_200_001), "820 MB");
        assert_eq!(bytes_text(0), "0 MB");
    }
}
