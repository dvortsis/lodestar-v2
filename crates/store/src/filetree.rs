//! The file-tree blob: one compact record per torrent instead of one row per
//! file (architecture §7). This module does the uncompressed serialization;
//! [`crate::compress`] wraps it in zstd with a trained dictionary.
//!
//! Layout (format 1). Integers are unsigned LEB128 varints unless noted.
//! Like values are grouped into columns because zstd compresses runs of
//! similar data far better than interleaved records.
//!
//! ```text
//! u8 format (=1) | u8 flags | u8 path encoding id
//! dir_count | file_count
//! dir parent[dir_count]         directory i (1-based) has parent < i; 0 is the root
//! dir name_len[dir_count] | dir names (concatenated)
//! file parent[file_count]       index into the directory table
//! file name_len[file_count] | file names (concatenated)
//! file size[file_count]
//! if HAS_ATTRS:    u8 attrs[file_count]
//! if HAS_SYMLINKS: per symlink file: target segment count + 1 (0 = no target),
//!                  then (len, bytes) per segment
//! if HAS_ROOTS:    presence bitmap, then 32 bytes per present root
//! if HAS_MD5 / HAS_SHA1 / HAS_ED2K: presence bitmap, then the digests
//! ```
//!
//! Names are stored as raw bytes in the path encoding, so decoding can be
//! redone if charset detection improves.

use std::collections::HashMap;
use std::fmt;

use lodestar_metainfo::{File, FileAttrs, FileHashes, TextEncoding};

pub const FORMAT_VERSION: u8 = 1;

const HAS_ATTRS: u8 = 1 << 0;
const HAS_SYMLINKS: u8 = 1 << 1;
const HAS_ROOTS: u8 = 1 << 2;
const HAS_MD5: u8 = 1 << 3;
const HAS_SHA1: u8 = 1 << 4;
const HAS_ED2K: u8 = 1 << 5;
const KNOWN_FLAGS: u8 = (1 << 6) - 1;

/// A decoded file list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileTree {
    pub encoding: TextEncoding,
    pub files: Vec<File>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum CodecError {
    /// A file has an empty path; metainfo never produces one.
    EmptyPath,
    UnsupportedFormat(u8),
    Corrupt(&'static str),
}

impl fmt::Display for CodecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CodecError::EmptyPath => f.write_str("file tree: file with an empty path"),
            CodecError::UnsupportedFormat(v) => write!(f, "file tree: unsupported format {v}"),
            CodecError::Corrupt(what) => write!(f, "file tree: corrupt blob ({what})"),
        }
    }
}

impl std::error::Error for CodecError {}

/// A blob's size at most, but for symlink targets: each folder's and
/// file's numbers, and the `rest`: the bytes of their names and hashes.
fn sized_blob(files: usize, folders: usize, rest: usize) -> usize {
    // Varints: a u32 takes 5 bytes, a size 10; a name's length 2, as no
    // path is longer than 4,096 bytes.
    const NUMBERS: usize = 5 + 2;
    // And per file its attributes, a link's mark, and its bit per hash.
    64 + folders * NUMBERS + files * (NUMBERS + 10 + 3) + rest
}

/// The blob [`encode`] makes of a list takes at most this, without its
/// symlink targets.
pub fn blob_bytes(list: &lodestar_metainfo::ListSize) -> usize {
    sized_blob(
        list.files,
        list.folders,
        list.bytes.saturating_add(list.hash_bytes),
    )
}

/// What [`encode`] and compressing its blob hold at once at most, beside
/// the list: the table of folders and the lists it fills, or those lists
/// beside the blob and its two compressed copies. Tables and lists that
/// grow are counted with the smaller one they're copied from.
pub fn encode_bytes(list: &lodestar_metainfo::ListSize) -> usize {
    // A map's slot and its control byte. It doubles once seven of eight
    // slots are taken, so it has at most 16/7 slots per entry and is copied
    // from one half as large. A list has at most twice its entries.
    const SLOT: usize = size_of::<((u32, &[u8]), u32)>() + 1;
    const FOLDER: usize = size_of::<(u32, &[u8])>();
    let table = list.folders * (SLOT * 24).div_ceil(7);
    let lists = list.folders * FOLDER * 2 + list.files * size_of::<u32>();
    let blob = blob_bytes(list);
    lists + (table + list.folders * FOLDER).max(3 * blob)
}

/// Serializes a file list.
pub fn encode(files: &[File], encoding: TextEncoding) -> Result<Vec<u8>, CodecError> {
    encode_with(files, encoding, true)
}

/// [`encode`] with every symlink's target left out, as the store keeps it.
pub(crate) fn encode_stored(files: &[File], encoding: TextEncoding) -> Result<Vec<u8>, CodecError> {
    encode_with(files, encoding, false)
}

fn encode_with(
    files: &[File],
    encoding: TextEncoding,
    targets: bool,
) -> Result<Vec<u8>, CodecError> {
    // Intern directories in first-seen order, so a parent always precedes
    // its children.
    let mut dir_ids: HashMap<(u32, &[u8]), u32> = HashMap::new();
    let mut dirs: Vec<(u32, &[u8])> = Vec::new();
    let mut file_parents: Vec<u32> = Vec::with_capacity(files.len());
    let mut flags = 0u8;
    let mut hashes = 0;
    for f in files {
        hashes += f.hash_bytes();
        let (_, parents) = f.path.split_last().ok_or(CodecError::EmptyPath)?;
        let mut parent = 0u32;
        for seg in parents {
            parent = *dir_ids.entry((parent, seg)).or_insert_with(|| {
                dirs.push((parent, seg));
                dirs.len() as u32
            });
        }
        file_parents.push(parent);
        if !f.attrs.is_empty() {
            flags |= HAS_ATTRS;
        }
        if f.attrs.contains(FileAttrs::SYMLINK) {
            flags |= HAS_SYMLINKS;
        }
        if f.pieces_root.is_some() {
            flags |= HAS_ROOTS;
        }
        if f.hashes.md5.is_some() {
            flags |= HAS_MD5;
        }
        if f.hashes.sha1.is_some() {
            flags |= HAS_SHA1;
        }
        if f.hashes.ed2k.is_some() {
            flags |= HAS_ED2K;
        }
    }

    // Only the list of folders is needed from here.
    drop(dir_ids);
    let mut out = Vec::with_capacity(sized_blob(
        files.len(),
        dirs.len(),
        dirs.iter().map(|(_, n)| n.len()).sum::<usize>()
            + files
                .iter()
                .filter_map(|f| f.path.last())
                .map(Vec::len)
                .sum::<usize>()
            + hashes,
    ));
    out.extend_from_slice(&[FORMAT_VERSION, flags, encoding.id()]);
    put_varint(&mut out, dirs.len() as u64);
    put_varint(&mut out, files.len() as u64);

    for (parent, _) in &dirs {
        put_varint(&mut out, u64::from(*parent));
    }
    for (_, name) in &dirs {
        put_varint(&mut out, name.len() as u64);
    }
    for (_, name) in &dirs {
        out.extend_from_slice(name);
    }

    for parent in &file_parents {
        put_varint(&mut out, u64::from(*parent));
    }
    let names = || files.iter().map(|f| f.path.last().expect("checked above"));
    for name in names() {
        put_varint(&mut out, name.len() as u64);
    }
    for name in names() {
        out.extend_from_slice(name);
    }
    for f in files {
        put_varint(&mut out, f.size);
    }

    if flags & HAS_ATTRS != 0 {
        out.extend(files.iter().map(|f| f.attrs.bits()));
    }
    if flags & HAS_SYMLINKS != 0 {
        for f in files
            .iter()
            .filter(|f| f.attrs.contains(FileAttrs::SYMLINK))
        {
            match f.symlink_target.as_ref().filter(|_| targets) {
                None => put_varint(&mut out, 0),
                Some(target) => {
                    put_varint(&mut out, target.len() as u64 + 1);
                    for seg in target {
                        put_varint(&mut out, seg.len() as u64);
                        out.extend_from_slice(seg);
                    }
                }
            }
        }
    }
    put_optional_column(&mut out, flags & HAS_ROOTS != 0, files, |f| f.pieces_root);
    put_optional_column(&mut out, flags & HAS_MD5 != 0, files, |f| f.hashes.md5);
    put_optional_column(&mut out, flags & HAS_SHA1 != 0, files, |f| f.hashes.sha1);
    put_optional_column(&mut out, flags & HAS_ED2K != 0, files, |f| f.hashes.ed2k);
    Ok(out)
}

/// [`shape`]'s refusal of a blob claiming more directories than allowed.
pub const MORE_DIRS: &str = "more directories than allowed";
/// [`shape`]'s refusal of a blob claiming more files than allowed.
pub const MORE_FILES: &str = "more files than allowed";

/// What a file-tree blob would decode to, read without building any path
/// ([`decode`] builds every file's whole path, so a blob's decoded size can
/// be far larger than the blob). Every read checks the shape, then decodes:
/// a blob from another machine (WK-9) and one from the store alike.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shape {
    pub dirs: usize,
    pub files: usize,
    /// The deepest path, in components (a file at the root is 1).
    pub depth: usize,
    /// Path components across every directory and file path.
    pub components: u64,
    /// The longest name (one component), and the longest path (the sum of
    /// its components' names), in bytes.
    pub longest_name: usize,
    pub longest_path: u64,
    /// Bytes of every directory and file path, summed.
    pub path_bytes: u64,
    /// Path components across every file path and symlink target: what
    /// metainfo's total path budget counts, and what [`decode`] builds.
    pub listed_components: u64,
    /// Bytes across every file path and symlink target, summed: what
    /// metainfo's total path budget counts, and what [`decode`] copies,
    /// before allocator overhead.
    pub listed_bytes: u64,
    /// The deepest symlink target, in components, and the longest, in bytes.
    pub link_depth: usize,
    pub link_longest: u64,
    /// The blob is tagged UTF-8 and a directory or file name in it isn't
    /// valid UTF-8. Checked name by name over the name columns, with no
    /// path built.
    pub invalid_utf8: bool,
}

/// Reads a blob's [`Shape`]. Never builds a path. An error here means
/// [`decode`] would fail too, or the blob claims more than `max_dirs`
/// directories or `max_files` files, which is refused before anything is
/// reserved for them.
///
/// Cost: one pass over the blob up to its hash columns, linear in its
/// bytes, with no recursion (a directory's depth and path length are its
/// parent's plus its own, and parents come first), so a hostile depth
/// can't grow the stack. It keeps
/// 9 bytes per directory and 4 per file, for at most `max_dirs` and
/// `max_files` of them, and, for a UTF-8 tree, 4 bytes per name in one
/// column at a time to check each name.
pub fn shape(blob: &[u8], max_dirs: usize, max_files: usize) -> Result<Shape, CodecError> {
    let mut r = Reader { buf: blob, pos: 0 };
    let version = r.u8()?;
    if version != FORMAT_VERSION {
        return Err(CodecError::UnsupportedFormat(version));
    }
    let flags = r.u8()?;
    if flags & !KNOWN_FLAGS != 0 {
        return Err(CodecError::Corrupt("unknown flags"));
    }
    let encoding = TextEncoding::from_id(r.u8()?).ok_or(CodecError::Corrupt("encoding id"))?;
    let utf8 = encoding == TextEncoding::UTF8;
    let dir_count = r.count()?;
    let file_count = r.count()?;
    if dir_count > max_dirs {
        return Err(CodecError::Corrupt(MORE_DIRS));
    }
    if file_count > max_files {
        return Err(CodecError::Corrupt(MORE_FILES));
    }
    let mut parents: Vec<u32> = Vec::with_capacity(dir_count);
    for i in 0..dir_count {
        let parent = r.varint()?;
        if parent > i as u64 {
            return Err(CodecError::Corrupt("directory parent order"));
        }
        // At most `i`, which a `usize` count below the blob's length bounds.
        parents.push(u32::try_from(parent).map_err(|_| CodecError::Corrupt("parent"))?);
    }
    // Per directory, root first: depth (saturating) and path bytes
    // (saturating; any path over metainfo's 4,096 bytes is refused anyway).
    let mut depths: Vec<u8> = Vec::with_capacity(dir_count + 1);
    let mut lens: Vec<u32> = Vec::with_capacity(dir_count + 1);
    depths.push(0);
    lens.push(0);
    let mut out = Shape {
        dirs: dir_count,
        files: file_count,
        depth: 0,
        components: 0,
        longest_name: 0,
        longest_path: 0,
        path_bytes: 0,
        listed_components: 0,
        listed_bytes: 0,
        link_depth: 0,
        link_longest: 0,
        invalid_utf8: false,
    };
    // Name lengths, kept only to check a UTF-8 blob's names one by one.
    let mut name_lens: Vec<u32> = Vec::new();
    let mut name_bytes = 0usize;
    for parent in parents {
        let len = r.count()?;
        if utf8 {
            name_lens.push(u32::try_from(len).unwrap_or(u32::MAX));
        }
        name_bytes = name_bytes.saturating_add(len);
        let p = parent as usize;
        let d = depths[p].saturating_add(1);
        let b = lens[p].saturating_add(u32::try_from(len).unwrap_or(u32::MAX));
        out.note((d, u64::from(b)), len);
        depths.push(d);
        lens.push(b);
    }
    let names = r.bytes(name_bytes)?;
    out.invalid_utf8 |= utf8 && !names_utf8(names, &name_lens);
    name_lens.clear();
    let mut file_parents: Vec<u32> = Vec::with_capacity(file_count);
    for _ in 0..file_count {
        let parent = r.varint()?;
        if parent > dir_count as u64 {
            return Err(CodecError::Corrupt("file parent"));
        }
        file_parents.push(parent as u32);
    }
    let mut file_name_bytes = 0usize;
    for parent in file_parents {
        let len = r.count()?;
        if utf8 {
            name_lens.push(u32::try_from(len).unwrap_or(u32::MAX));
        }
        file_name_bytes = file_name_bytes.saturating_add(len);
        let p = parent as usize;
        let d = depths[p].saturating_add(1);
        let b = u64::from(lens[p]).saturating_add(len as u64);
        out.note((d, b), len);
        out.listed_components = out.listed_components.saturating_add(u64::from(d));
        out.listed_bytes = out.listed_bytes.saturating_add(b);
    }
    let names = r.bytes(file_name_bytes)?;
    out.invalid_utf8 |= utf8 && !names_utf8(names, &name_lens);
    drop(name_lens);
    for _ in 0..file_count {
        r.varint()?;
    }
    let mut links = 0usize;
    if flags & HAS_ATTRS != 0 {
        for _ in 0..file_count {
            let bits = r.u8()?;
            let attrs = FileAttrs::from_bits_truncate(bits);
            if attrs.bits() != bits {
                return Err(CodecError::Corrupt("unknown attribute bits"));
            }
            links += usize::from(attrs.contains(FileAttrs::SYMLINK));
        }
    }
    if flags & HAS_SYMLINKS != 0 {
        for _ in 0..links {
            let n = r.varint()?;
            if n == 0 {
                continue;
            }
            let segs = usize::try_from(n - 1)
                .ok()
                .filter(|&n| n <= r.remaining())
                .ok_or(CodecError::Corrupt("symlink segment count"))?;
            let mut bytes = 0u64;
            for _ in 0..segs {
                let len = r.count()?;
                r.bytes(len)?;
                bytes += len as u64;
            }
            out.link_depth = out.link_depth.max(segs);
            out.link_longest = out.link_longest.max(bytes);
            out.listed_components = out.listed_components.saturating_add(segs as u64);
            out.listed_bytes = out.listed_bytes.saturating_add(bytes);
        }
    }
    Ok(out)
}

/// Whether every name in a concatenated name column, split by `lens`, is
/// valid UTF-8 on its own.
fn names_utf8(mut names: &[u8], lens: &[u32]) -> bool {
    for &len in lens {
        let Some((name, rest)) = names.split_at_checked(len as usize) else {
            return false;
        };
        if std::str::from_utf8(name).is_err() {
            return false;
        }
        names = rest;
    }
    true
}

impl Shape {
    fn note(&mut self, (depth, bytes): (u8, u64), name: usize) {
        self.depth = self.depth.max(usize::from(depth));
        self.components += u64::from(depth);
        self.longest_name = self.longest_name.max(name);
        self.longest_path = self.longest_path.max(bytes);
        self.path_bytes = self.path_bytes.saturating_add(bytes);
    }
}

/// Deserializes a file list. Never panics, whatever the input. The paths
/// it builds are the files' paths and symlink targets alone, so their size
/// is the blob's [`Shape::listed_components`] and [`Shape::listed_bytes`]:
/// a caller that bounds those (as [`shape`] reads them) bounds the decode.
pub fn decode(blob: &[u8]) -> Result<FileTree, CodecError> {
    let mut r = Reader { buf: blob, pos: 0 };
    let version = r.u8()?;
    if version != FORMAT_VERSION {
        return Err(CodecError::UnsupportedFormat(version));
    }
    let flags = r.u8()?;
    if flags & !KNOWN_FLAGS != 0 {
        return Err(CodecError::Corrupt("unknown flags"));
    }
    let encoding = TextEncoding::from_id(r.u8()?).ok_or(CodecError::Corrupt("encoding id"))?;
    // Each directory and file costs at least two bytes, which bounds the
    // allocations below by the blob size.
    let dir_count = r.count()?;
    let file_count = r.count()?;

    let mut dir_parents = Vec::with_capacity(dir_count);
    for i in 0..dir_count {
        let parent = r.varint()?;
        if parent > i as u64 {
            return Err(CodecError::Corrupt("directory parent order"));
        }
        dir_parents.push(parent as usize);
    }
    let dir_names = r.names(dir_count)?;
    // Directories stay as parent indices; only file paths are built. Each
    // directory's depth (index 0 is the root) sizes its files' paths.
    let mut dir_depths: Vec<usize> = Vec::with_capacity(dir_count + 1);
    dir_depths.push(0);
    for &parent in &dir_parents {
        dir_depths.push(dir_depths[parent] + 1);
    }

    let mut file_parents = Vec::with_capacity(file_count);
    for _ in 0..file_count {
        let parent = r.varint()?;
        if parent > dir_count as u64 {
            return Err(CodecError::Corrupt("file parent"));
        }
        file_parents.push(parent as usize);
    }
    let file_names = r.names(file_count)?;
    let mut files = Vec::with_capacity(file_count);
    for (parent, name) in file_parents.into_iter().zip(file_names) {
        // Walk up to the root, then reverse: a parent's index is always
        // below its child's, so the walk ends.
        let mut path = Vec::with_capacity(dir_depths[parent] + 1);
        path.push(name.to_vec());
        let mut dir = parent;
        while dir != 0 {
            path.push(dir_names[dir - 1].to_vec());
            dir = dir_parents[dir - 1];
        }
        path.reverse();
        files.push(File {
            path,
            size: r.varint()?,
            attrs: FileAttrs::empty(),
            symlink_target: None,
            pieces_root: None,
            hashes: FileHashes::default(),
        });
    }

    if flags & HAS_ATTRS != 0 {
        for f in &mut files {
            let bits = r.u8()?;
            f.attrs = FileAttrs::from_bits_truncate(bits);
            if f.attrs.bits() != bits {
                return Err(CodecError::Corrupt("unknown attribute bits"));
            }
        }
    }
    if flags & HAS_SYMLINKS != 0 {
        for f in files
            .iter_mut()
            .filter(|f| f.attrs.contains(FileAttrs::SYMLINK))
        {
            let n = r.varint()?;
            if n > 0 {
                let segs = usize::try_from(n - 1)
                    .ok()
                    .filter(|&n| n <= r.remaining())
                    .ok_or(CodecError::Corrupt("symlink segment count"))?;
                let mut target = Vec::with_capacity(segs);
                for _ in 0..segs {
                    let len = r.count()?;
                    target.push(r.bytes(len)?.to_vec());
                }
                f.symlink_target = Some(target);
            }
        }
    }
    r.optional_column(flags & HAS_ROOTS != 0, &mut files, |f, v| {
        f.pieces_root = Some(v)
    })?;
    r.optional_column(flags & HAS_MD5 != 0, &mut files, |f, v| {
        f.hashes.md5 = Some(v)
    })?;
    r.optional_column(flags & HAS_SHA1 != 0, &mut files, |f, v| {
        f.hashes.sha1 = Some(v)
    })?;
    r.optional_column(flags & HAS_ED2K != 0, &mut files, |f, v| {
        f.hashes.ed2k = Some(v)
    })?;
    if r.remaining() != 0 {
        return Err(CodecError::Corrupt("trailing bytes"));
    }
    Ok(FileTree { encoding, files })
}

fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

/// Presence bitmap followed by the present values, in file order.
fn put_optional_column<const N: usize>(
    out: &mut Vec<u8>,
    enabled: bool,
    files: &[File],
    get: impl Fn(&File) -> Option<[u8; N]>,
) {
    if !enabled {
        return;
    }
    let start = out.len();
    out.resize(start + files.len().div_ceil(8), 0);
    for (i, f) in files.iter().enumerate() {
        if get(f).is_some() {
            out[start + i / 8] |= 1 << (i % 8);
        }
    }
    for value in files.iter().filter_map(&get) {
        out.extend_from_slice(&value);
    }
}

struct Reader<'b> {
    buf: &'b [u8],
    pos: usize,
}

impl<'b> Reader<'b> {
    fn remaining(&self) -> usize {
        self.buf.len() - self.pos
    }

    fn u8(&mut self) -> Result<u8, CodecError> {
        let b = *self
            .buf
            .get(self.pos)
            .ok_or(CodecError::Corrupt("truncated"))?;
        self.pos += 1;
        Ok(b)
    }

    fn bytes(&mut self, len: usize) -> Result<&'b [u8], CodecError> {
        if len > self.remaining() {
            return Err(CodecError::Corrupt("truncated"));
        }
        let out = &self.buf[self.pos..self.pos + len];
        self.pos += len;
        Ok(out)
    }

    fn varint(&mut self) -> Result<u64, CodecError> {
        let mut v = 0u64;
        for shift in (0..64).step_by(7) {
            let b = self.u8()?;
            let bits = u64::from(b & 0x7f);
            if shift == 63 && bits > 1 {
                return Err(CodecError::Corrupt("varint overflow"));
            }
            v |= bits << shift;
            if b & 0x80 == 0 {
                return Ok(v);
            }
        }
        Err(CodecError::Corrupt("varint overflow"))
    }

    /// A length or count, which can never exceed the bytes left.
    fn count(&mut self) -> Result<usize, CodecError> {
        usize::try_from(self.varint()?)
            .ok()
            .filter(|&n| n <= self.remaining())
            .ok_or(CodecError::Corrupt("count exceeds blob"))
    }

    /// A column of `n` lengths followed by the concatenated names.
    fn names(&mut self, n: usize) -> Result<Vec<&'b [u8]>, CodecError> {
        let mut lens = Vec::with_capacity(n);
        for _ in 0..n {
            lens.push(self.count()?);
        }
        lens.into_iter().map(|len| self.bytes(len)).collect()
    }

    fn optional_column<const N: usize>(
        &mut self,
        enabled: bool,
        files: &mut [File],
        mut set: impl FnMut(&mut File, [u8; N]),
    ) -> Result<(), CodecError> {
        if !enabled {
            return Ok(());
        }
        let bitmap = self.bytes(files.len().div_ceil(8))?;
        for (i, f) in files.iter_mut().enumerate() {
            if bitmap[i / 8] & (1 << (i % 8)) != 0 {
                let value = self.bytes(N)?.try_into().expect("N bytes");
                set(f, value);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shape_reads_whether_each_name_is_utf8() {
        let raw = |segs: &[&[u8]]| File {
            path: segs.iter().map(|s| s.to_vec()).collect(),
            ..file(&["x"], 1)
        };
        let check = |files: &[File], enc| {
            let blob = encode(files, enc).unwrap();
            shape(&blob, 1 << 20, 1 << 20).unwrap().invalid_utf8
        };
        let utf8 = TextEncoding::UTF8;
        assert!(!check(&[raw(&["d".as_bytes(), "файл".as_bytes()])], utf8));
        assert!(check(&[raw(&[b"d", b"a\xff"])], utf8), "a file name");
        assert!(check(&[raw(&[b"d\xff", b"a"])], utf8), "a directory name");
        // "é" is C3 A9: split across two names, each name alone is invalid
        // though the column, read whole, is valid.
        assert!(
            check(&[raw(&[b"a\xc3"]), raw(&[b"\xa9b"])], utf8),
            "one name at a time"
        );
        let gbk = TextEncoding::for_label(b"gbk").unwrap();
        assert!(!check(&[raw(&[b"d", b"a\xff"])], gbk), "only a UTF-8 tree");
    }

    fn file(path: &[&str], size: u64) -> File {
        File {
            path: path.iter().map(|s| s.as_bytes().to_vec()).collect(),
            size,
            attrs: FileAttrs::empty(),
            symlink_target: None,
            pieces_root: None,
            hashes: FileHashes::default(),
        }
    }

    #[test]
    fn layout_is_compact_and_interned() {
        let files = vec![
            file(&["Season 1", "e01.mkv"], 1_000_000_000),
            file(&["Season 1", "e02.mkv"], 1_000_000_001),
            file(&["Season 1", "Subs", "e01.srt"], 50_000),
            file(&["readme.txt"], 12),
        ];
        let blob = encode(&files, TextEncoding::UTF8).unwrap();
        // Two interned directories, no optional sections.
        assert_eq!(&blob[..5], &[1, 0, 0, 2, 4]);
        let decoded = decode(&blob).unwrap();
        assert_eq!(decoded.files, files);
        assert_eq!(decoded.encoding, TextEncoding::UTF8);
    }

    #[test]
    fn optional_sections_roundtrip() {
        let mut files = vec![file(&["a"], 1), file(&["b"], 0), file(&["c"], 3)];
        files[0].pieces_root = Some([9; 32]);
        files[0].hashes.sha1 = Some([1; 20]);
        files[1].attrs = FileAttrs::SYMLINK;
        files[1].symlink_target = Some(vec![b"x".to_vec(), b"".to_vec()]);
        files[2].attrs = FileAttrs::SYMLINK;
        files[2].hashes.md5 = Some([2; 16]);
        files[2].hashes.ed2k = Some([3; 16]);
        let enc = TextEncoding::from_id(1).unwrap();
        let blob = encode(&files, enc).unwrap();
        let decoded = decode(&blob).unwrap();
        assert_eq!(decoded.files, files);
        assert_eq!(decoded.encoding, enc);
    }

    #[test]
    fn rejects_empty_paths() {
        assert_eq!(
            encode(&[file(&[], 1)], TextEncoding::UTF8),
            Err(CodecError::EmptyPath)
        );
    }

    #[test]
    fn rejects_corruption() {
        let blob = encode(&[file(&["d", "f"], 5)], TextEncoding::UTF8).unwrap();
        assert_eq!(decode(&[]), Err(CodecError::Corrupt("truncated")));
        assert_eq!(decode(&[2]), Err(CodecError::UnsupportedFormat(2)));
        let mut trailing = blob.clone();
        trailing.push(0);
        assert_eq!(
            decode(&trailing),
            Err(CodecError::Corrupt("trailing bytes"))
        );
        let mut bad_parent = blob.clone();
        bad_parent[5] = 1; // the only directory claims itself as parent
        assert_eq!(
            decode(&bad_parent),
            Err(CodecError::Corrupt("directory parent order"))
        );
        assert!(decode(&blob[..blob.len() - 1]).is_err());
        assert_eq!(
            decode(&[
                1, 0, 0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x7f
            ]),
            Err(CodecError::Corrupt("varint overflow"))
        );
    }

    #[test]
    fn varint_extremes() {
        for v in [0, 127, 128, 16_383, 16_384, u64::MAX] {
            let mut out = Vec::new();
            put_varint(&mut out, v);
            let mut r = Reader { buf: &out, pos: 0 };
            assert_eq!(r.varint().unwrap(), v);
            assert_eq!(r.remaining(), 0);
        }
    }

    /// A deep chain of directories is cheap as a blob but expensive to
    /// decode (each path is its parent's plus one): `shape` measures it
    /// without building a path.
    #[test]
    fn shape_counts_components_without_building_paths() {
        let mut blob = vec![FORMAT_VERSION, 0, TextEncoding::UTF8.id()];
        let dirs = 60_000u64;
        put_varint(&mut blob, dirs);
        put_varint(&mut blob, 1);
        for i in 0..dirs {
            put_varint(&mut blob, i);
        }
        for _ in 0..dirs {
            put_varint(&mut blob, 0);
        }
        put_varint(&mut blob, dirs);
        put_varint(&mut blob, 0);
        put_varint(&mut blob, 7);
        assert!(blob.len() < 300 << 10);
        let s = shape(&blob, usize::MAX, usize::MAX).unwrap();
        assert_eq!((s.dirs, s.files), (60_000, 1));
        assert!(s.depth >= 255, "saturated, not wrapped: {}", s.depth);
        assert!(s.components > 255 * 59_000);
        // A real tree agrees with what decode builds.
        let files = vec![
            File {
                path: vec![b"a".to_vec(), b"b".to_vec(), b"c.mkv".to_vec()],
                size: 1,
                attrs: FileAttrs::empty(),
                symlink_target: None,
                pieces_root: None,
                hashes: FileHashes::default(),
            },
            File {
                path: vec![b"a".to_vec(), b"d.nfo".to_vec()],
                size: 2,
                attrs: FileAttrs::empty(),
                symlink_target: None,
                pieces_root: None,
                hashes: FileHashes::default(),
            },
        ];
        let blob = encode(&files, TextEncoding::UTF8).unwrap();
        let s = shape(&blob, usize::MAX, usize::MAX).unwrap();
        let tree = decode(&blob).unwrap();
        assert_eq!(s.files, tree.files.len());
        assert_eq!(s.depth, 3);
        // Directories a, a/b; files a/b/c.mkv, a/d.nfo.
        assert_eq!(s.components, 1 + 2 + 3 + 2);
        // Their bytes: 1 + 2 + 7 + 6.
        assert_eq!((s.path_bytes, s.longest_path, s.longest_name), (16, 7, 5));
        // What decode builds: the two file paths alone.
        assert_eq!((s.listed_components, s.listed_bytes), (3 + 2, 7 + 6));
        for cut in 0..blob.len() {
            let _ = shape(&blob[..cut], usize::MAX, usize::MAX);
        }
    }

    /// What a shape lists is what decode builds: every file path and
    /// symlink target, in components and bytes.
    #[test]
    fn shape_lists_what_decode_builds() {
        let file = |path: &[&str], target: Option<&[&str]>| File {
            path: path.iter().map(|s| s.as_bytes().to_vec()).collect(),
            size: 3,
            attrs: if target.is_some() {
                FileAttrs::SYMLINK
            } else {
                FileAttrs::empty()
            },
            symlink_target: target.map(|t| t.iter().map(|s| s.as_bytes().to_vec()).collect()),
            pieces_root: None,
            hashes: FileHashes::default(),
        };
        let files = vec![
            file(&["a", "b", "c.mkv"], None),
            file(&["a", "link"], Some(&["b", "c.mkv"])),
            file(&["top"], Some(&["x", "y", "zz"])),
            file(&["a", "b", "d.nfo"], None),
        ];
        let blob = encode(&files, TextEncoding::UTF8).unwrap();
        let s = shape(&blob, usize::MAX, usize::MAX).unwrap();
        let tree = decode(&blob).unwrap();
        let built = |f: &File| {
            let mut parts = f.path.clone();
            parts.extend(f.symlink_target.clone().unwrap_or_default());
            (
                parts.len() as u64,
                parts.iter().map(|p| p.len() as u64).sum::<u64>(),
            )
        };
        let (components, bytes) = tree
            .files
            .iter()
            .map(built)
            .fold((0, 0), |(c, b), (fc, fb)| (c + fc, b + fb));
        assert_eq!((s.listed_components, s.listed_bytes), (components, bytes));
        assert_eq!((s.link_depth, s.link_longest), (3, 6));
        for cut in 0..blob.len() {
            let _ = shape(&blob[..cut], usize::MAX, usize::MAX);
        }
    }

    /// A blob that claims millions of directories (cheap: a parent of 0 is
    /// one byte, and zstd shrinks a run of them to almost nothing) is
    /// refused by the count check itself, before `shape` reserves anything
    /// for them; so is one that claims more files than allowed (WK-9, the
    /// security review).
    #[test]
    fn shape_refuses_a_huge_claim_before_reserving() {
        let claim = |dirs: u64, files: u64| {
            let mut blob = vec![FORMAT_VERSION, 0, TextEncoding::UTF8.id()];
            put_varint(&mut blob, dirs);
            put_varint(&mut blob, files);
            // Enough bytes for `count` to accept the claim.
            blob.resize(blob.len() + (dirs + files) as usize * 2, 0);
            blob
        };
        let over = claim(3_000_000, 0);
        assert_eq!(
            shape(&over, 2_000_000, 200_000),
            Err(CodecError::Corrupt(MORE_DIRS))
        );
        assert_eq!(
            shape(&claim(0, 200_001), 2_000_000, 200_000),
            Err(CodecError::Corrupt(MORE_FILES))
        );
        // With room for them, the same blob is read (and is valid: 3M
        // empty-named directories under the root).
        assert!(shape(&over, 3_000_000, 200_000).is_ok());
    }
}
