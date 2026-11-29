//! File operations beneath an open folder handle, never by path.
//!
//! Every create, open, rename and delete names one entry directly inside
//! a folder that the caller holds open:
//!
//! - [`open`] and [`open_deletable`] open or create `name` with
//!   `NtCreateFile` and the folder's handle as `RootDirectory`, so the
//!   lookup starts at that folder object and nothing above it is resolved
//!   again (the name is one component, so there is none on the way).
//!   The entry itself is opened as itself (`FILE_OPEN_REPARSE_POINT`) and
//!   a link, junction or other reparse point is refused. `FILE_SHARE_DELETE`
//!   is never granted, so while the handle lives the entry can't be
//!   renamed, deleted or replaced. Every open passes a quality of service
//!   of identification only.
//! - [`rename`] renames an open file to `name` directly inside a folder
//!   handle (`RootDirectory`), replacing what was there.
//! - [`delete`] deletes the entry an open handle names, whatever path now
//!   leads to it; [`remove`] opens a name as itself and deletes it so.
//! - [`rename`] and [`delete`] take only a [`Deletable`], a handle opened
//!   with `DELETE` access. Both use the `Ex` information class and fall
//!   back to the plain one where a filesystem lacks it (FAT, exFAT).
//!
//! Names are one plain component ([`check_name`]), checked on every
//! platform, so the rules are tested everywhere. The operations exist on
//! Windows only.
//!
//! **`unsafe`:** this crate's `Cargo.toml` sets `unsafe_code = "deny"`, not
//! the workspace's `forbid`, for exactly two blocks in the Windows module
//! (one `NtCreateFile`, one `NtSetInformationFile`), each with its
//! own `#[allow(unsafe_code)]` and `// SAFETY:` comment. Everything they're
//! given is built in safe code first.

use std::io;

/// The longest name, in UTF-16 code units (NTFS's limit for one
/// component).
pub const MAX_NAME: usize = 255;

/// Refuses anything but one plain entry name: not empty, at most
/// [`MAX_NAME`] UTF-16 units, no `\`, `/` or `:` (a separator or a stream),
/// no character below U+0020 (NUL included), not `.` or `..`, and not
/// ending in a space or a dot, which Windows would strip and so name
/// another entry.
pub fn check_name(name: &str) -> io::Result<()> {
    let refused = |why: &str| {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{name:?} isn't one plain entry name: {why}"),
        ))
    };
    if name.is_empty() {
        return refused("it's empty");
    }
    if name.encode_utf16().count() > MAX_NAME {
        return refused("it's too long");
    }
    if name == "." || name == ".." {
        return refused("it names a folder by position");
    }
    if name
        .chars()
        .any(|c| matches!(c, '\\' | '/' | ':') || c < ' ')
    {
        return refused("it holds a separator, a colon or a control character");
    }
    if name.ends_with([' ', '.']) {
        return refused("it ends in a space or a dot");
    }
    Ok(())
}

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::{
    Beneath, Deletable, Disposition, Kind, delete, open, open_deletable, remove, rename,
};

#[cfg(test)]
mod tests;
