//! The watch folder's index of its own copies in `added/`: for each file
//! it moved there, the torrent's info hash, the name it was given, and the
//! file's size and identity at the move. Kept in the data directory, never
//! in the watch folder, readable by Lodestar's user only, and written
//! whole to a temporary file that then replaces the last one. It holds
//! nothing else.
//!
//! The file: `LWI1`, the watch folder's path (so a different folder starts
//! afresh), then each entry: hash (20 bytes), size, identity and time (8
//! bytes each, little-endian), the name's length (2 bytes) and its bytes. Any
//! file that doesn't read so is taken as empty.

use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::path::{Path, PathBuf};

/// The index's file name in the data directory.
pub const FILE: &str = "watch-index";

const MAGIC: &[u8; 4] = b"LWI1";

/// Entries kept, at most (a §2.26 number). Past it, a file accepted from
/// the folder is deleted instead of moved to `added/`. Tests use 8.
pub const MAX_ENTRIES: usize = if cfg!(test) { 8 } else { 100_000 };

/// A file's size and identity, as the index records them: its inode on
/// Unix (none elsewhere) and its modification time in nanoseconds. A file
/// in its place with another identity is someone else's, and is left
/// alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ident {
    pub size: u64,
    pub id: u64,
    pub time: u64,
}

/// One of the watch's own copies in `added/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Copy {
    pub hash: [u8; 20],
    pub name: OsString,
    pub ident: Ident,
}

/// The index for one watch folder.
#[derive(Debug)]
pub struct Index {
    path: PathBuf,
    folder: Vec<u8>,
    pub entries: Vec<Copy>,
    /// Where the next bounded check starts.
    pub next: usize,
    /// Changed since it was last written.
    pub dirty: bool,
}

impl Index {
    /// The index in `data_dir` for `folder`; empty when there's none, it
    /// doesn't read, or it was for another folder.
    pub fn load(data_dir: &Path, folder: &Path) -> Index {
        let folder = folder.as_os_str().as_encoded_bytes().to_vec();
        let path = data_dir.join(FILE);
        let entries = std::fs::read(&path)
            .ok()
            .and_then(|b| decode(&b, &folder))
            .unwrap_or_default();
        Index {
            path,
            folder,
            entries,
            next: 0,
            dirty: false,
        }
    }

    pub fn full(&self) -> bool {
        self.entries.len() >= MAX_ENTRIES
    }

    pub fn has(&self, name: &OsStr) -> bool {
        self.entries.iter().any(|e| e.name == name)
    }

    /// Records a copy, unless the index is full or the name is too long
    /// for it. Whether it was recorded.
    pub fn add(&mut self, copy: Copy) -> bool {
        if self.full() || copy.name.as_encoded_bytes().len() > usize::from(u16::MAX) {
            return false;
        }
        self.entries.retain(|e| e.name != copy.name);
        self.entries.push(copy);
        self.dirty = true;
        true
    }

    /// Writes the index if it changed: to a temporary file readable by
    /// this user only, synced, then renamed over the last one.
    pub fn save(&mut self) -> std::io::Result<()> {
        if !self.dirty {
            return Ok(());
        }
        let tmp = self.path.with_extension("tmp");
        // Created afresh: whatever was left by that name (a link, say) is
        // removed, never written through.
        match std::fs::remove_file(&tmp) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        f.write_all(&encode(&self.folder, &self.entries))?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, &self.path)?;
        self.dirty = false;
        Ok(())
    }
}

fn encode(folder: &[u8], entries: &[Copy]) -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    out.extend_from_slice(&(folder.len() as u32).to_le_bytes());
    out.extend_from_slice(folder);
    out.extend_from_slice(&(entries.len() as u32).to_le_bytes());
    for e in entries {
        let name = e.name.as_encoded_bytes();
        out.extend_from_slice(&e.hash);
        out.extend_from_slice(&e.ident.size.to_le_bytes());
        out.extend_from_slice(&e.ident.id.to_le_bytes());
        out.extend_from_slice(&e.ident.time.to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(name);
    }
    out
}

fn decode(mut b: &[u8], folder: &[u8]) -> Option<Vec<Copy>> {
    let mut take = |n: usize| -> Option<&[u8]> {
        let (head, rest) = b.split_at_checked(n)?;
        b = rest;
        Some(head)
    };
    if take(4)? != MAGIC {
        return None;
    }
    let len = u32::from_le_bytes(take(4)?.try_into().ok()?) as usize;
    if take(len)? != folder {
        return None;
    }
    let count = u32::from_le_bytes(take(4)?.try_into().ok()?) as usize;
    if count > MAX_ENTRIES {
        return None;
    }
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let hash: [u8; 20] = take(20)?.try_into().ok()?;
        let size = u64::from_le_bytes(take(8)?.try_into().ok()?);
        let id = u64::from_le_bytes(take(8)?.try_into().ok()?);
        let time = u64::from_le_bytes(take(8)?.try_into().ok()?);
        let n = u16::from_le_bytes(take(2)?.try_into().ok()?) as usize;
        let name = take(n)?;
        // Only a plain file name: no separator, never `.` or `..`.
        if name.is_empty()
            || name == b"."
            || name == b".."
            || name.iter().any(|&c| c == b'/' || c == b'\\' || c == 0)
        {
            return None;
        }
        let name = os_from_bytes(name)?;
        out.push(Copy {
            hash,
            name,
            ident: Ident { size, id, time },
        });
    }
    b.is_empty().then_some(out)
}

#[cfg(unix)]
fn os_from_bytes(b: &[u8]) -> Option<OsString> {
    use std::os::unix::ffi::OsStrExt;
    Some(OsStr::from_bytes(b).to_os_string())
}

/// Elsewhere only names that are valid UTF-8 are read back; any other is
/// dropped with the whole index, which then starts afresh.
#[cfg(not(unix))]
fn os_from_bytes(b: &[u8]) -> Option<OsString> {
    std::str::from_utf8(b).ok().map(OsString::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn copy(i: u8) -> Copy {
        Copy {
            hash: [i; 20],
            name: OsString::from(format!("f{i}.torrent")),
            ident: Ident {
                size: i as u64,
                id: 100 + i as u64,
                time: 200 + i as u64,
            },
        }
    }

    #[test]
    fn an_index_reads_back_for_its_folder_only() {
        let data = tempfile::tempdir().unwrap();
        let mut i = Index::load(data.path(), Path::new("/w"));
        assert!(i.entries.is_empty());
        assert!(i.add(copy(1)) && i.add(copy(2)));
        i.save().unwrap();
        assert_eq!(
            Index::load(data.path(), Path::new("/w")).entries,
            [copy(1), copy(2)]
        );
        assert!(
            Index::load(data.path(), Path::new("/other"))
                .entries
                .is_empty()
        );
        // No temporary file is left.
        let names: Vec<_> = std::fs::read_dir(data.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, [OsString::from(FILE)]);
    }

    #[cfg(unix)]
    #[test]
    fn the_index_is_readable_by_its_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let data = tempfile::tempdir().unwrap();
        let mut i = Index::load(data.path(), Path::new("/w"));
        i.add(copy(1));
        i.save().unwrap();
        let mode = std::fs::metadata(data.path().join(FILE))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn a_full_index_takes_no_more() {
        let data = tempfile::tempdir().unwrap();
        let mut i = Index::load(data.path(), Path::new("/w"));
        for n in 0..MAX_ENTRIES as u8 {
            assert!(i.add(copy(n)));
        }
        assert!(i.full() && !i.add(copy(200)));
    }

    #[test]
    fn a_damaged_or_foreign_index_reads_as_empty() {
        let folder = b"/w".to_vec();
        let good = encode(&folder, &[copy(1)]);
        assert_eq!(decode(&good, &folder), Some(vec![copy(1)]));
        for cut in 0..good.len() {
            assert_eq!(decode(&good[..cut], &folder), None, "cut at {cut}");
        }
        let mut extra = good.clone();
        extra.push(0);
        assert_eq!(decode(&extra, &folder), None);
        for bad in ["", ".", "..", "a/b", "a\\b"] {
            let mut c = copy(1);
            c.name = OsString::from(bad);
            assert_eq!(decode(&encode(&folder, &[c]), &folder), None, "{bad:?}");
        }
    }
}
