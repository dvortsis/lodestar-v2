//! The watch folder's index of its own copies in `added/`: the watch
//! folder's path, and for each file it moved there, the torrent's info
//! hash, the name it was given, and the file's size and identity at the
//! move. Kept in the data directory, never in the watch folder, readable
//! by Lodestar's user only, and written whole to a temporary file that
//! then replaces the last one. It holds nothing else.
//!
//! The file: `LWI1`, the watch folder's path (so a different folder starts
//! afresh), then each entry: hash (20 bytes), size, identity and time (8
//! bytes each, little-endian), the name's length (2 bytes) and its bytes. Any
//! file that doesn't read so is taken as empty.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

/// The index's file name in the data directory.
pub const FILE: &str = "watch-index";

const MAGIC: &[u8; 4] = b"LWI1";

/// Entries kept, at most (a §2.26 number). Past it, a file accepted from
/// the folder is deleted instead of moved to `added/`. Tests use 80, more
/// than a listing batch there (`MAX_SCAN`).
pub const MAX_ENTRIES: usize = if cfg!(test) { 80 } else { 100_000 };

/// The longest name an entry may have, in bytes.
const MAX_NAME: usize = 1_024;
/// The longest watch folder path the index records, in bytes.
const MAX_FOLDER: usize = 64 * 1_024;
/// The largest index file read: anything larger reads as empty.
const MAX_BYTES: u64 = (4 + 4 + MAX_FOLDER + 4 + MAX_ENTRIES * (20 + 24 + 2 + MAX_NAME)) as u64;

/// The characters refused in a name besides control characters: a
/// separator, and on Windows also those it refuses in a file name.
const REFUSED: &[u8] = if cfg!(windows) { b"/\\<>:\"|?*" } else { b"/" };

/// Whether `name` is a plain `.torrent` file name the index may hold: one
/// plain name, with no control character and none of [`REFUSED`].
pub fn plain_name(name: &OsStr) -> bool {
    let b = name.as_encoded_bytes();
    if b.is_empty()
        || b.len() > MAX_NAME
        || b.iter()
            .any(|&c| c < 0x20 || c == 0x7f || REFUSED.contains(&c))
    {
        return false;
    }
    let ext = b".torrent";
    if b.len() <= ext.len() || !b[b.len() - ext.len()..].eq_ignore_ascii_case(ext) {
        return false;
    }
    let mut parts = Path::new(name).components();
    matches!(
        (parts.next(), parts.next()),
        (Some(Component::Normal(n)), None) if n == name
    )
}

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
    entries: Vec<Copy>,
    /// The entries' names, for lookups.
    names: HashSet<OsString>,
    /// Where the next bounded check starts: in memory only.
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
        let entries = read_capped(&path)
            .and_then(|b| decode(&b, &folder))
            .unwrap_or_default();
        let names = entries.iter().map(|e| e.name.clone()).collect();
        Index {
            path,
            folder,
            entries,
            names,
            next: 0,
            dirty: false,
        }
    }

    pub fn entries(&self) -> &[Copy] {
        &self.entries
    }

    pub fn full(&self) -> bool {
        self.entries.len() >= MAX_ENTRIES
    }

    pub fn has(&self, name: &OsStr) -> bool {
        self.names.contains(name)
    }

    /// Records a copy, unless the name isn't one it holds or the index is
    /// full. A copy under a name it holds already replaces that entry where
    /// it stands. Whether it was recorded.
    pub fn add(&mut self, copy: Copy) -> bool {
        if !plain_name(&copy.name) {
            return false;
        }
        if self.names.contains(&copy.name)
            && let Some(e) = self.entries.iter_mut().find(|e| e.name == copy.name)
        {
            *e = copy;
            self.dirty = true;
            return true;
        }
        if self.full() {
            return false;
        }
        self.names.insert(copy.name.clone());
        self.entries.push(copy);
        self.dirty = true;
        true
    }

    /// Drops the entries named in `gone`, keeping the bounded check's
    /// place: every entry after it is still checked before any before it.
    pub fn drop_names(&mut self, gone: &HashSet<OsString>) {
        if gone.is_empty() {
            return;
        }
        let before = self.entries[..self.next.min(self.entries.len())]
            .iter()
            .filter(|e| gone.contains(&e.name))
            .count();
        self.entries.retain(|e| !gone.contains(&e.name));
        for g in gone {
            self.names.remove(g);
        }
        self.next = match self.entries.len() {
            0 => 0,
            n => (self.next - before) % n,
        };
        self.dirty = true;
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
    if len > MAX_FOLDER || take(len)? != folder {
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
        let name = os_from_bytes(name)?;
        if !plain_name(&name) {
            return None;
        }
        out.push(Copy {
            hash,
            name,
            ident: Ident { size, id, time },
        });
    }
    b.is_empty().then_some(out)
}

/// The index file's bytes: read without following a link, only from a
/// regular file, and only up to [`MAX_BYTES`]; anything else reads as
/// nothing.
fn read_capped(path: &Path) -> Option<Vec<u8>> {
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // Never waits on something that isn't a file, either.
        opts.custom_flags(
            (rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32,
        );
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // The link itself, not its target; refused below.
        opts.custom_flags(0x0020_0000);
    }
    let file = opts.open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > MAX_BYTES {
        return None;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // FILE_ATTRIBUTE_REPARSE_POINT
        if meta.file_attributes() & 0x400 != 0 {
            return None;
        }
    }
    let mut out = Vec::new();
    file.take(MAX_BYTES + 1).read_to_end(&mut out).ok()?;
    (out.len() as u64 <= MAX_BYTES).then_some(out)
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
        assert!(i.entries().is_empty());
        assert!(i.add(copy(1)) && i.add(copy(2)));
        i.save().unwrap();
        assert_eq!(
            Index::load(data.path(), Path::new("/w")).entries(),
            [copy(1), copy(2)]
        );
        assert!(
            Index::load(data.path(), Path::new("/other"))
                .entries()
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
        for bad in ["", ".", "..", "a/b.torrent", "a\u{1}.torrent", "plain"] {
            let mut c = copy(1);
            c.name = OsString::from(bad);
            assert_eq!(decode(&encode(&folder, &[c]), &folder), None, "{bad:?}");
        }
    }

    #[test]
    fn only_plain_torrent_names_are_held() {
        assert!(plain_name(OsStr::new("Some Title (2019).torrent")));
        assert!(plain_name(OsStr::new("x.TORRENT")));
        for bad in [
            "",
            ".torrent",
            "a.txt",
            "../a.torrent",
            "a/b.torrent",
            "a\nb.torrent",
            "a\u{7f}b.torrent",
        ] {
            assert!(!plain_name(OsStr::new(bad)), "{bad:?}");
        }
        // Characters Windows refuses in a name are refused there only.
        for name in [
            "a\\b.torrent",
            "C:a.torrent",
            "a<b.torrent",
            "a|b.torrent",
            "a\"b.torrent",
            "a*b.torrent",
            "a?.torrent",
        ] {
            assert_eq!(plain_name(OsStr::new(name)), !cfg!(windows), "{name:?}");
        }
        let mut i = Index::load(tempfile::tempdir().unwrap().path(), Path::new("/w"));
        let mut c = copy(1);
        c.name = OsString::from("a/b.torrent");
        assert!(!i.add(c));
        assert!(i.entries().is_empty());
    }

    /// A copy under a name the index holds replaces that entry where it
    /// stands, even when the index is full, and the check's place stays.
    #[test]
    fn a_reused_name_replaces_its_entry() {
        let data = tempfile::tempdir().unwrap();
        let mut i = Index::load(data.path(), Path::new("/w"));
        for n in 0..MAX_ENTRIES as u8 {
            assert!(i.add(copy(n)));
        }
        i.next = 3;
        let mut c = copy(7);
        c.hash = [0xee; 20];
        c.ident.time += 1;
        assert!(i.add(c.clone()));
        assert_eq!(i.entries()[7], c);
        assert_eq!((i.entries().len(), i.next), (MAX_ENTRIES, 3));
    }

    /// Dropping entries keeps the bounded check's place: what follows it is
    /// checked next, wherever the dropped entries were.
    #[test]
    fn dropping_entries_keeps_the_checks_place() {
        let data = tempfile::tempdir().unwrap();
        for (next, gone, want) in [
            // Dropped before the place: it moves back with them.
            (4usize, vec![0u8, 1], 4u8),
            // Dropped at and after it: the next one left.
            (2, vec![2, 3], 4),
            // All after it dropped: it wraps to the start.
            (5, vec![5, 6, 7], 0),
            // Some on each side.
            (3, vec![1, 6], 3),
        ] {
            let mut i = Index::load(data.path(), Path::new("/w"));
            for k in 0..8 {
                assert!(i.add(copy(k)));
            }
            i.next = next;
            let gone: HashSet<OsString> = gone.iter().map(|&k| copy(k).name).collect();
            i.drop_names(&gone);
            assert_eq!(
                i.entries()[i.next],
                copy(want),
                "next {next}, gone {gone:?}"
            );
            assert!(gone.iter().all(|g| !i.has(g)));
        }
    }

    #[cfg(unix)]
    #[test]
    fn an_index_that_is_a_link_or_too_large_reads_as_empty() {
        let data = tempfile::tempdir().unwrap();
        let mut i = Index::load(data.path(), Path::new("/w"));
        i.add(copy(1));
        i.save().unwrap();
        let real = data.path().join("real");
        std::fs::rename(data.path().join(FILE), &real).unwrap();
        std::os::unix::fs::symlink(&real, data.path().join(FILE)).unwrap();
        assert!(
            Index::load(data.path(), Path::new("/w"))
                .entries()
                .is_empty()
        );
        std::fs::remove_file(data.path().join(FILE)).unwrap();
        let big = std::fs::File::create(data.path().join(FILE)).unwrap();
        big.set_len(MAX_BYTES + 1).unwrap();
        assert!(
            Index::load(data.path(), Path::new("/w"))
                .entries()
                .is_empty()
        );
    }
}
