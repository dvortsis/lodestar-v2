use lodestar_bencode::{self as bencode, DecodeOptions, Dict, Encoder, Value};
use sha1::{Digest, Sha1};
use sha2::Sha256;

use crate::error::{Error, Warning};
use crate::hash::{InfoHash, InfoHashV2, decode_hex};
use crate::text::{Text, TextEncoding};

/// Caps on hostile input. Defaults follow architecture §6.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Info dictionaries larger than this are rejected (recorded upstream as
    /// "oversize" with hash and size only).
    pub max_info_bytes: usize,
    /// Cap for a whole `.torrent` file, which can carry v2 piece layers.
    pub max_torrent_bytes: usize,
    /// Bencode value budget; bounds decoder memory.
    pub max_items: usize,
    pub max_files: usize,
    /// Segments per path.
    pub max_path_depth: usize,
    /// Bytes per path, summed over segments.
    pub max_path_bytes: usize,
    pub max_name_bytes: usize,
    /// Path segments summed over every file path and symlink target the
    /// parse builds, so the whole file tree's cost is bounded, not only
    /// each path's.
    pub max_total_path_segments: usize,
    /// Path bytes summed the same way, before and after the encoding is
    /// resolved.
    pub max_total_path_bytes: usize,
    /// Unknown info keys are kept as a bencode blob up to this size.
    pub max_extra_bytes: usize,
    /// A cap on one decode's slot memory below [`Limits::decode_budget`]'s
    /// own, for a caller with less room; `usize::MAX` sets none. A torrent
    /// that needs more is refused as too large to read.
    pub max_decoded_bytes: usize,
    /// A cap on what one parse holds at once: the decoded tree beside what's
    /// read out of it, then that beside the file list built from it. For a
    /// caller with less room; `usize::MAX` sets none. A torrent that needs
    /// more is refused as too large to read.
    pub max_parse_bytes: usize,
}

/// Slot memory a decode may take per byte of input: enough for every info
/// dict within the default limits (`tests/decode_budget.rs` holds each
/// generated legal shape under it).
pub const DECODED_PER_BYTE: usize = 32;
/// Slot memory every decode may take whatever its size.
pub const DECODED_SLACK: usize = 64 << 10;
/// The least ceiling on one decode's slot memory ([`Limits::decode_ceiling`]).
pub const MIN_DECODE_CEILING: usize = 64 << 20;

/// Slot memory a v1 file with an 8-segment path takes decoded, at most:
/// its slot in `files` (up to twice its size, as the list grows by
/// doubling), its dictionary's two entries, and the path's eight values.
const FILE_SLOTS: usize = 2 * std::mem::size_of::<bencode::Value<'static>>()
    + 2 * std::mem::size_of::<(&'static [u8], bencode::Value<'static>)>()
    + 8 * std::mem::size_of::<bencode::Value<'static>>();

impl Limits {
    pub const DEFAULT: Limits = Limits {
        max_info_bytes: 16 << 20,
        max_torrent_bytes: 32 << 20,
        max_items: 2_000_000,
        max_files: 200_000,
        max_path_depth: 64,
        max_path_bytes: 4096,
        max_name_bytes: 4096,
        // 200,000 files of 8 segments and 100 bytes fit with room to spare;
        // see docs/decisions/2026-11-14-X-metainfo01-fix.md.
        max_total_path_segments: 2_000_000,
        max_total_path_bytes: 32 << 20,
        max_extra_bytes: 64 << 10,
        max_decoded_bytes: usize::MAX,
        max_parse_bytes: usize::MAX,
    };

    /// The most slot memory one decode may take, whatever its input: room
    /// for [`Limits::max_files`] files with 8-segment paths, rounded up to a
    /// whole MiB, and never under [`MIN_DECODE_CEILING`]. A torrent whose
    /// decoded form needs more is refused as too large to read.
    pub fn decode_ceiling(&self) -> usize {
        const MIB: usize = 1 << 20;
        self.max_files
            .saturating_mul(FILE_SLOTS)
            .div_ceil(MIB)
            .saturating_mul(MIB)
            .max(MIN_DECODE_CEILING)
    }

    /// The most memory one whole parse may hold at once, for a caller to
    /// reserve before parsing: the decoded tree, then the file list built
    /// from it after the tree is dropped. [`Limits::decode_ceiling`] times
    /// 1.6, rounded up to a whole MiB. Measured 2026-12-04 (peak resident
    /// set over a parse, one process per shape, release build): the largest
    /// legal file lists, up to `max_files`, peaked at 1.54 times the
    /// ceiling at most (179 MiB for 180,000 files of 8 path segments).
    pub fn parse_reserve(&self) -> usize {
        const MIB: usize = 1 << 20;
        self.decode_ceiling()
            .saturating_mul(8)
            .div_ceil(5)
            .div_ceil(MIB)
            .saturating_mul(MIB)
    }

    /// The slot memory a decode of `len` bytes of input may take: at most
    /// [`DECODED_PER_BYTE`] times the input (plus [`DECODED_SLACK`]), never
    /// more than [`Limits::decode_ceiling`] or [`Limits::max_decoded_bytes`].
    pub fn decode_budget(&self, len: usize) -> usize {
        len.saturating_mul(DECODED_PER_BYTE)
            .saturating_add(DECODED_SLACK)
            .min(self.decode_ceiling())
            .min(self.max_decoded_bytes)
    }

    /// The decoder's options for `len` bytes of input: these limits, and
    /// slot memory of at most [`Limits::decode_budget`].
    pub(crate) fn decode_options(&self, len: usize) -> DecodeOptions {
        DecodeOptions::lenient()
            .with_limits(self.bencode())
            .with_max_bytes(self.decode_budget(len))
    }

    pub(crate) fn bencode(&self) -> bencode::Limits {
        // A v2 file tree nests one dictionary per path segment plus a few
        // structural levels (info → file tree → … → "" → properties).
        bencode::Limits {
            max_depth: self.max_path_depth.saturating_add(8),
            max_items: self.max_items,
        }
    }
}

impl Default for Limits {
    fn default() -> Self {
        Limits::DEFAULT
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ParseOptions {
    pub limits: Limits,
    /// Encoding for non-UTF-8 names when the source says which one it is
    /// (a `.torrent`'s top-level `encoding` key). Detection is used otherwise.
    pub encoding_hint: Option<TextEncoding>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MetaVersion {
    V1,
    V2,
    /// Carries both a v1 file list and a v2 file tree (BEP 52).
    Hybrid,
}

/// BEP 47 file attributes, plus legacy padding-file detection.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct FileAttrs(u8);

impl FileAttrs {
    pub const PADDING: FileAttrs = FileAttrs(1);
    pub const HIDDEN: FileAttrs = FileAttrs(2);
    pub const EXECUTABLE: FileAttrs = FileAttrs(4);
    pub const SYMLINK: FileAttrs = FileAttrs(8);
    const ALL: u8 = 0x0f;

    pub const fn empty() -> FileAttrs {
        FileAttrs(0)
    }

    pub const fn bits(self) -> u8 {
        self.0
    }

    pub const fn from_bits_truncate(bits: u8) -> FileAttrs {
        FileAttrs(bits & Self::ALL)
    }

    pub const fn contains(self, other: FileAttrs) -> bool {
        self.0 & other.0 == other.0
    }

    pub fn insert(&mut self, other: FileAttrs) {
        self.0 |= other.0;
    }

    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    fn parse(attr: &[u8]) -> FileAttrs {
        let mut out = FileAttrs::empty();
        for c in attr {
            match c {
                b'p' => out.insert(FileAttrs::PADDING),
                b'h' => out.insert(FileAttrs::HIDDEN),
                b'x' => out.insert(FileAttrs::EXECUTABLE),
                b'l' => out.insert(FileAttrs::SYMLINK),
                _ => {}
            }
        }
        out
    }
}

/// Optional per-file content hashes some creators embed in v1 torrents.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct FileHashes {
    pub md5: Option<[u8; 16]>,
    pub sha1: Option<[u8; 20]>,
    pub ed2k: Option<[u8; 16]>,
}

impl FileHashes {
    pub fn is_empty(&self) -> bool {
        self.md5.is_none() && self.sha1.is_none() && self.ed2k.is_none()
    }
}

/// One file. Paths are relative to the torrent root (the `name` directory
/// for multi-file torrents); a single-file torrent has one file whose path is
/// `[name]`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct File {
    /// Raw path segments, in [`Info::path_encoding`]. Never empty.
    pub path: Vec<Vec<u8>>,
    pub size: u64,
    pub attrs: FileAttrs,
    /// Link target segments (BEP 47), present only with [`FileAttrs::SYMLINK`].
    pub symlink_target: Option<Vec<Vec<u8>>>,
    /// v2 Merkle root: exact file identity across torrents.
    pub pieces_root: Option<[u8; 32]>,
    pub hashes: FileHashes,
}

impl File {
    /// The bytes of the root and the hashes it has.
    pub fn hash_bytes(&self) -> usize {
        let h = &self.hashes;
        self.pieces_root.map_or(0, |r| r.len())
            + h.md5.map_or(0, |m| m.len())
            + h.sha1.map_or(0, |s| s.len())
            + h.ed2k.map_or(0, |e| e.len())
    }

    pub fn is_padding(&self) -> bool {
        self.attrs.contains(FileAttrs::PADDING)
    }
}

/// How large a file list is, for a caller to work out what handling it
/// takes ([`ListSize::of`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ListSize {
    pub files: usize,
    /// Path segments of every file, and of every symlink target.
    pub segments: usize,
    /// Their bytes, as stored.
    pub bytes: usize,
    /// Those bytes outside ASCII, which decoding may grow.
    pub beyond_ascii: usize,
    /// Folders, counted again wherever a file's path leaves the one before
    /// it: never fewer than there are.
    pub folders: usize,
    /// The files' roots and hashes ([`File::hash_bytes`]).
    pub hash_bytes: usize,
}

impl ListSize {
    pub fn of(files: &[File]) -> ListSize {
        let mut size = ListSize {
            files: files.len(),
            ..ListSize::default()
        };
        let mut last: &[Vec<u8>] = &[];
        for f in files {
            size.hash_bytes += f.hash_bytes();
            let (_, folders) = f.path.split_last().unwrap_or((&EMPTY, &[]));
            let same = folders.iter().zip(last).take_while(|(a, b)| a == b);
            size.folders += folders.len() - same.count();
            last = folders;
            for s in f.path.iter().chain(f.symlink_target.iter().flatten()) {
                size.segments += 1;
                size.bytes += s.len();
                if !s.is_ascii() {
                    size.beyond_ascii += s.iter().filter(|b| !b.is_ascii()).count();
                }
            }
        }
        size
    }
}

/// A parsed info dictionary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Info {
    /// SHA-1 of the info dict; absent for pure v2 torrents.
    pub v1: Option<InfoHash>,
    /// SHA-256 of the info dict; present for v2 and hybrid torrents.
    pub v2: Option<InfoHashV2>,
    pub version: MetaVersion,
    pub name: Text,
    pub piece_length: u64,
    pub piece_count: u64,
    /// Sum of non-padding file sizes.
    pub total_size: u64,
    pub private: bool,
    /// The `source` key (private-tracker tagging), raw.
    pub source: Option<Vec<u8>>,
    /// v1 single-file layout (`length` rather than `files`).
    pub single_file: bool,
    /// Files in torrent order (v1 order; sorted path order for pure v2).
    pub files: Vec<File>,
    pub path_encoding: TextEncoding,
    /// The torrent's legacy encoding: the one its text that isn't UTF-8 is
    /// read in, the plain `name` and `path` beside a `.utf-8` twin
    /// included. UTF-8 where all of it is UTF-8.
    pub legacy_encoding: TextEncoding,
    /// Unknown info keys as a canonical bencode dictionary.
    pub extra: Option<Vec<u8>>,
    /// Size of the raw info dictionary in bytes.
    pub info_size: usize,
    pub warnings: Vec<Warning>,
}

const KNOWN_KEYS: &[&[u8]] = &[
    b"attr",
    b"ed2k",
    b"file tree",
    b"files",
    b"length",
    b"md5sum",
    b"meta version",
    b"name",
    b"name.utf-8",
    b"piece length",
    b"pieces",
    b"private",
    b"sha1",
    b"source",
    b"symlink path",
];

/// The path given to a padding file that has none (BEP 47 allows that).
/// Files need a non-empty path; `.pad/` is the usual padding directory, so
/// the file also reads as padding by name.
const PADDING_PATH: &[&[u8]] = &[b".pad", b"padding"];

/// A file before the torrent-wide encoding decision is made.
struct Draft<'a> {
    path: Vec<&'a [u8]>,
    path_utf8: Option<Vec<&'a [u8]>>,
    size: u64,
    attrs: FileAttrs,
    symlink_target: Option<Vec<&'a [u8]>>,
    pieces_root: Option<[u8; 32]>,
    hashes: FileHashes,
}

#[derive(Default)]
struct Warnings(Vec<Warning>);

impl Warnings {
    fn push(&mut self, w: Warning) {
        if !self.0.contains(&w) {
            self.0.push(w);
        }
    }
}

/// The combined cost of the paths a parse builds, charged before each
/// file's path is copied out of the input.
struct PathBudget {
    segments: usize,
    bytes: usize,
    max_segments: usize,
    max_bytes: usize,
    /// What the parse holds, against [`Limits::max_parse_bytes`].
    held: usize,
    max_held: usize,
}

impl PathBudget {
    /// A budget for paths read or built beside `held` bytes.
    fn new(limits: &Limits, held: usize) -> PathBudget {
        PathBudget {
            held,
            max_held: limits.max_parse_bytes,
            segments: 0,
            bytes: 0,
            max_segments: limits.max_total_path_segments,
            max_bytes: limits.max_total_path_bytes,
        }
    }

    fn charge(&mut self, segments: usize, bytes: usize) -> Result<(), Error> {
        self.segments = self.segments.saturating_add(segments);
        self.bytes = self.bytes.saturating_add(bytes);
        if self.segments > self.max_segments {
            return Err(Error::LimitExceeded {
                what: "total path segments",
                limit: self.max_segments,
            });
        }
        if self.bytes > self.max_bytes {
            return Err(Error::LimitExceeded {
                what: "total path bytes",
                limit: self.max_bytes,
            });
        }
        Ok(())
    }

    /// `bytes` more held.
    fn hold(&mut self, bytes: usize) -> Result<(), Error> {
        self.held = self.held.saturating_add(bytes);
        if self.held > self.max_held {
            return Err(Error::LimitExceeded {
                what: "parse memory",
                limit: self.max_held,
            });
        }
        Ok(())
    }

    /// `bytes` let go again.
    fn release(&mut self, bytes: usize) {
        self.held = self.held.saturating_sub(bytes);
    }

    fn charge_path(&mut self, path: &[impl AsRef<[u8]>]) -> Result<(), Error> {
        let bytes = path.iter().map(|s| s.as_ref().len()).sum();
        self.charge(path.len(), bytes)
    }
}

impl Info {
    pub fn parse(raw: &[u8]) -> Result<Info, Error> {
        Info::parse_with(raw, &ParseOptions::default())
    }

    pub fn parse_with(raw: &[u8], opts: &ParseOptions) -> Result<Info, Error> {
        let limits = &opts.limits;
        if raw.len() > limits.max_info_bytes {
            return Err(Error::TooLarge {
                size: raw.len(),
                limit: limits.max_info_bytes,
            });
        }
        // Anything but a dictionary is refused before it's decoded.
        if raw.first() != Some(&b'd') {
            return Err(wrong_type("info", "dictionary"));
        }
        let (value, tree_bytes) = bencode::decode_sized(raw, &limits.decode_options(raw.len()))?;
        let dict = value.as_dict().ok_or(wrong_type("info", "dictionary"))?;
        let mut warnings = Warnings::default();

        let version = match get_int(dict, "meta version")?.unwrap_or(1) {
            1 => MetaVersion::V1,
            2 if [&b"pieces"[..], b"length", b"files"]
                .iter()
                .any(|k| dict.contains_key(k)) =>
            {
                MetaVersion::Hybrid
            }
            2 => MetaVersion::V2,
            v => return Err(Error::UnsupportedMetaVersion(v)),
        };

        let piece_length =
            get_u64(dict, "piece length")?.ok_or(Error::MissingField("piece length"))?;
        if piece_length == 0 {
            return Err(invalid("piece length", "zero"));
        }
        if version != MetaVersion::V1
            && (piece_length < 16 << 10 || !piece_length.is_power_of_two())
        {
            return Err(invalid(
                "piece length",
                "v2 requires a power of two of at least 16 KiB",
            ));
        }

        let name_raw = get_bytes(dict, "name")?.ok_or(Error::MissingField("name"))?;
        // A `name.utf-8` that can't be read must hold the name's own bytes.
        let name_utf8 = match (dict.get(b"name.utf-8"), get_bytes(dict, "name.utf-8")) {
            (None, _) => None,
            (Some(_), Ok(Some(n))) if std::str::from_utf8(n).is_ok() => Some(n),
            (Some(_), Ok(Some(n))) if n == name_raw => None,
            (Some(_), _) => return Err(invalid("name.utf-8", "can't be read")),
        };
        // A name is held to the name limit in both its forms.
        if name_raw.len().max(name_utf8.map_or(0, <[u8]>::len)) > limits.max_name_bytes {
            return Err(Error::LimitExceeded {
                what: "name length",
                limit: limits.max_name_bytes,
            });
        }
        if let Some(twin) = name_utf8
            && twin_differs(&[name_raw], &[twin])
        {
            return Err(invalid("name.utf-8", "differs from a UTF-8 name"));
        }

        let (mut drafts, single_file) = match version {
            MetaVersion::V2 => (
                parse_file_tree(dict, limits, tree_bytes, &mut warnings)?,
                false,
            ),
            MetaVersion::V1 | MetaVersion::Hybrid => {
                parse_v1_files(dict, name_raw, name_utf8, limits, tree_bytes, &mut warnings)?
            }
        };

        for d in &mut drafts {
            let path = d.path_utf8.as_ref().unwrap_or(&d.path);
            let legacy_padding = path.first() == Some(&&b".pad"[..])
                || path
                    .last()
                    .is_some_and(|s| s.starts_with(b"_____padding_file_"));
            if legacy_padding {
                d.attrs.insert(FileAttrs::PADDING);
            }
            if path.iter().any(|s| suspicious_segment(s)) {
                warnings.push(Warning::SuspiciousPath);
            }
        }

        let tree = match version {
            MetaVersion::Hybrid => {
                let held = tree_bytes.saturating_add(drafts.iter().map(draft_bytes).sum());
                Some(parse_file_tree(dict, limits, held, &mut warnings)?)
            }
            MetaVersion::V1 | MetaVersion::V2 => None,
        };

        let mut all_bytes: u64 = 0;
        let mut total_size: u64 = 0;
        for d in &drafts {
            // Capped at i64::MAX so sizes fit SQLite integers downstream.
            all_bytes = all_bytes
                .checked_add(d.size)
                .filter(|&n| i64::try_from(n).is_ok())
                .ok_or(invalid("length", "total size overflows"))?;
            if !d.attrs.contains(FileAttrs::PADDING) {
                total_size += d.size;
            }
        }

        let piece_count = match version {
            MetaVersion::V2 => drafts.iter().map(|d| d.size.div_ceil(piece_length)).sum(),
            MetaVersion::V1 | MetaVersion::Hybrid => {
                let pieces = get_bytes(dict, "pieces")?.ok_or(Error::MissingField("pieces"))?;
                if pieces.len() % 20 != 0 {
                    return Err(invalid("pieces", "length is not a multiple of 20"));
                }
                let actual = (pieces.len() / 20) as u64;
                let expected = all_bytes.div_ceil(piece_length);
                if actual != expected {
                    warnings.push(Warning::PieceCountMismatch { expected, actual });
                }
                actual
            }
        };

        // Beside the tree and the drafts: what's kept of the other keys, and
        // the list their encoding sorts.
        let mut held = PathBudget::new(limits, tree_bytes);
        held.hold(drafts.iter().map(draft_bytes).sum())?;
        held.hold(tree.iter().flatten().map(draft_bytes).sum())?;
        held.hold(dict.len() * size_of::<(&[u8], &Value<'_>)>())?;
        held.hold(
            get_bytes(dict, "source")
                .ok()
                .flatten()
                .map_or(0, <[u8]>::len),
        )?;
        let extra = encode_extras(dict, limits, &mut warnings);
        held.hold(extra.as_ref().map_or(0, Vec::len))?;
        let private = get_int(dict, "private").ok().flatten() == Some(1);
        let source = get_bytes(dict, "source").ok().flatten().map(<[u8]>::to_vec);
        // The decoded tree is done with: what's left (the file drafts and a
        // hybrid's tree drafts) borrows the input or is owned, so the paths
        // are built without the tree held beside them.
        drop(value);

        // One encoding decision per torrent (see `TextEncoding::detect`).
        // Each file prefers its own valid `path.utf-8`; the name (unless
        // `name.utf-8` labels it), the legacy paths left and the symlink
        // targets share one encoding.
        // Read in place: a list of them would be held beside the drafts.
        let unlabelled =
            name_utf8
                .is_none()
                .then_some(name_raw)
                .into_iter()
                .chain(drafts.iter().flat_map(|d| {
                    let path = d.path_utf8.is_none().then_some(&d.path);
                    // BEP 52 strings are UTF-8, so a pure v2 target can't sway
                    // the encoding of every file name.
                    let target = d
                        .symlink_target
                        .as_ref()
                        .filter(|_| version != MetaVersion::V2);
                    path.into_iter().chain(target).flatten().copied()
                }));
        let hint = opts.encoding_hint.filter(TextEncoding::is_name_encoding);
        let detected = legacy_encoding(unlabelled, &drafts, hint);
        let legacy = match detected {
            TextEncoding::UTF8 => twin_plain_encoding(name_raw, name_utf8, &drafts, hint),
            e => e,
        };
        // A plain field beside a twin reads only as the twin's view holds.
        if let Some(twin) = name_utf8
            && plain_differs(legacy, &[name_raw], &[twin])
        {
            return Err(invalid("name.utf-8", "differs from the name"));
        }
        for d in &drafts {
            if let Some(twin) = &d.path_utf8
                && plain_differs(legacy, &d.path, twin)
            {
                return Err(invalid("path.utf-8", "differs from the path"));
            }
        }
        // Text that isn't UTF-8 reads as UTF-8 as its text written back in
        // the legacy encoding does (`crate::writes_back`).
        let writes_back =
            |s: &&[u8]| std::str::from_utf8(s).is_ok() || crate::writes_back(s, legacy);
        if !writes_back(&name_raw) {
            return Err(invalid("name", "reads otherwise when written back"));
        }
        if !drafts.iter().all(|d| d.path.iter().all(writes_back)) {
            return Err(invalid("path", "reads otherwise when written back"));
        }
        let name = match name_utf8 {
            Some(n) => Text {
                raw: n.to_vec(),
                encoding: TextEncoding::UTF8,
            },
            // A name that is valid UTF-8 reads as UTF-8, whatever the
            // other text is in.
            None if utf8_reading(detected, name_raw).is_some() => Text {
                raw: name_raw.to_vec(),
                encoding: TextEncoding::UTF8,
            },
            None => Text {
                raw: name_raw.to_vec(),
                encoding: detected,
            },
        };
        let drafts_bytes: usize = (drafts.iter())
            .chain(tree.iter().flatten())
            .map(draft_bytes)
            .sum();
        let kept = [source.as_ref(), extra.as_ref(), Some(&name.raw)];
        let kept: usize = kept.into_iter().flatten().map(Vec::len).sum();
        let held = drafts_bytes + kept;
        let (path_encoding, mut paths) = resolve_paths(&drafts, held, detected, limits)?;
        enforce_path_limits(&mut paths, limits)?;
        if let Some(tree) = &tree {
            pair_hybrid(&mut drafts, &paths, tree, path_encoding)?;
        }
        drop(tree);

        let files = drafts
            .into_iter()
            .zip(paths)
            .map(|(d, (path, symlink_target))| File {
                path,
                size: d.size,
                attrs: d.attrs,
                symlink_target,
                pieces_root: d.pieces_root,
                hashes: d.hashes,
            })
            .collect();

        Ok(Info {
            v1: (version != MetaVersion::V2).then(|| InfoHash(Sha1::digest(raw).into())),
            v2: (version != MetaVersion::V1).then(|| InfoHashV2(Sha256::digest(raw).into())),
            version,
            name,
            piece_length,
            piece_count,
            total_size,
            private,
            source,
            single_file,
            files,
            path_encoding,
            legacy_encoding: legacy,
            extra,
            info_size: raw.len(),
            warnings: warnings.0,
        })
    }

    /// How large the file list is.
    pub fn list_size(&self) -> ListSize {
        ListSize::of(&self.files)
    }

    /// The bytes it holds beside its file list: its name and the keys kept
    /// as they are.
    pub fn other_bytes(&self) -> usize {
        let kept = [self.source.as_ref(), self.extra.as_ref()];
        let kept = kept.into_iter().flatten().map(Vec::len).sum::<usize>();
        self.name.raw.len() + kept
    }

    /// The 20-byte identity used for storage and DHT lookups: the v1 hash,
    /// or the truncated v2 hash for pure v2 torrents.
    pub fn primary_hash(&self) -> InfoHash {
        match (self.v1, self.v2) {
            (Some(v1), _) => v1,
            (None, Some(v2)) => v2.truncated(),
            (None, None) => unreachable!("an Info always has at least one hash"),
        }
    }

    /// Every 20-byte hash this torrent's swarms are announced under.
    pub fn swarm_hashes(&self) -> impl Iterator<Item = InfoHash> + '_ {
        self.v1.into_iter().chain(self.v2.map(|h| h.truncated()))
    }

    /// The torrent's other readings ([`crate::other_readings`]), with at
    /// most `max_bytes` of text.
    pub fn other_readings(
        &self,
        max_bytes: usize,
    ) -> Result<Option<crate::OtherReadings>, crate::ReadingsTooLarge> {
        if self.legacy_encoding == TextEncoding::UTF8 {
            return Ok(None);
        }
        let paths: Vec<Vec<String>> = self
            .files
            .iter()
            .map(|f| {
                f.path
                    .iter()
                    .map(|s| self.path_encoding.decode(s).into_owned())
                    .collect()
            })
            .collect();
        crate::other_readings(
            &self.name.decode(),
            paths.iter().map(|p| p.iter().map(String::as_str)),
            self.legacy_encoding,
            max_bytes,
        )
    }

    /// The file's path decoded and joined with `/`.
    pub fn path_string(&self, file: &File) -> String {
        let mut out = String::new();
        for (i, seg) in file.path.iter().enumerate() {
            if i > 0 {
                out.push('/');
            }
            out.push_str(&self.path_encoding.decode(seg));
        }
        out
    }
}

static EMPTY: Vec<u8> = Vec::new();

type RawPath<'a> = Vec<&'a [u8]>;

/// Files that carry both a legacy `path` and its `path.utf-8` show which
/// encoding the creator wrote; at most this many are compared.
const MAX_ENCODING_PAIRS: usize = 16;

/// The encoding of the legacy text in `unlabelled`.
///
/// Valid UTF-8 wins. Otherwise detection also reads the legacy `path` bytes
/// of files that have a `path.utf-8`: the same client wrote them, so they're
/// more evidence. Those files also give ground truth: if another encoding
/// decodes more of their legacy paths to exactly their `path.utf-8`, that
/// encoding is taken over the statistical guess (or the hint).
fn legacy_encoding<'b>(
    unlabelled: impl Iterator<Item = &'b [u8]> + Clone,
    drafts: &[Draft<'b>],
    hint: Option<TextEncoding>,
) -> TextEncoding {
    if unlabelled.clone().all(|s| std::str::from_utf8(s).is_ok()) {
        return TextEncoding::UTF8;
    }
    let pairs: Vec<(&[&[u8]], &RawPath<'_>)> = drafts
        .iter()
        .filter_map(|d| Some((&d.path[..], d.path_utf8.as_ref()?)))
        .filter(|(raw, _)| raw.iter().any(|s| std::str::from_utf8(s).is_err()))
        .take(MAX_ENCODING_PAIRS)
        .collect();
    let evidence = unlabelled.chain(pairs.iter().flat_map(|(raw, _)| raw.iter().copied()));
    let detected = TextEncoding::detect(evidence, hint);
    let fits = |e: TextEncoding| {
        pairs
            .iter()
            .filter(|(raw, utf8)| {
                raw.len() == utf8.len()
                    && raw
                        .iter()
                        .zip(utf8.iter())
                        .all(|(r, u)| e.decode(r).as_bytes() == *u)
            })
            .count()
    };
    let baseline = fits(detected);
    if baseline == pairs.len() {
        return detected;
    }
    // The first best candidate, so ties keep the table's order.
    let (best, count) = TextEncoding::legacy_candidates()
        .map(|e| (e, fits(e)))
        .fold(
            (detected, baseline),
            |acc, c| if c.1 > acc.1 { c } else { acc },
        );
    if count > baseline { best } else { detected }
}

/// The legacy encoding of a torrent whose other text is all UTF-8: the
/// one its plain `name` and `path` fields beside a `.utf-8` twin are in,
/// where some aren't UTF-8. UTF-8 where all are.
fn twin_plain_encoding(
    name_raw: &[u8],
    name_utf8: Option<&[u8]>,
    drafts: &[Draft<'_>],
    hint: Option<TextEncoding>,
) -> TextEncoding {
    let not_utf8 = |s: &&[u8]| std::str::from_utf8(s).is_err();
    let mut plain: Vec<&[u8]> = Vec::new();
    if name_utf8.is_some() && not_utf8(&name_raw) {
        plain.push(name_raw);
    }
    for d in drafts.iter().filter(|d| d.path_utf8.is_some()) {
        if plain.len() >= MAX_ENCODING_PAIRS {
            break;
        }
        if d.path.iter().any(not_utf8) {
            plain.extend(d.path.iter().copied());
        }
    }
    if plain.is_empty() {
        return TextEncoding::UTF8;
    }
    legacy_encoding(plain.iter().copied(), drafts, hint)
}

/// Whether a plain field beside its `.utf-8` twin reads, as UTF-8 or in
/// `legacy`, otherwise than the twin's view holds ([`crate::reads_within`]).
/// Each segment is accepted where it is the twin's bytes; where both its
/// readings are in the twin's view; where both read as placeholders for
/// the twin ([`placeholder_for`]); or where it equals the twin after NFC
/// normalization: as UTF-8 text when `legacy` is UTF-8, and otherwise in
/// `legacy`, with its UTF-8 reading holding only the twin's ASCII, in
/// order, and U+FFFD. With a different number of segments, every segment
/// must read only as `?` and U+FFFD.
fn plain_differs(legacy: TextEncoding, plain: &[&[u8]], twin: &[&[u8]]) -> bool {
    let marks = |s: &str| s.chars().all(|c| c == '?' || c == '\u{fffd}');
    if plain.len() != twin.len() {
        return !plain
            .iter()
            .all(|p| marks(&String::from_utf8_lossy(p)) && marks(&legacy.decode(p)));
    }
    plain.iter().zip(twin).any(|(p, t)| {
        let Ok(t) = std::str::from_utf8(t) else {
            return true;
        };
        if *p == t.as_bytes() || crate::reads_within(p, t, legacy) {
            return false;
        }
        let as_utf8 = String::from_utf8_lossy(p);
        let as_legacy = legacy.decode(p);
        if placeholder_for(&as_utf8, t) && placeholder_for(&as_legacy, t) {
            return false;
        }
        let nfc = if legacy == TextEncoding::UTF8 {
            std::str::from_utf8(p).is_ok_and(|p| same_after_nfc(p, t))
        } else {
            same_after_nfc(&as_legacy, t)
                && as_utf8.chars().all(|c| c.is_ascii() || c == '\u{fffd}')
                && as_utf8
                    .chars()
                    .filter(char::is_ascii)
                    .eq(t.chars().filter(char::is_ascii))
        };
        !nfc
    })
}

type OwnedPath = Vec<Vec<u8>>;

/// Picks each file's path and the one encoding every stored path and
/// symlink target is in.
///
/// A file with a valid `path.utf-8` uses it. Other path and target
/// segments (BEP 47 has no UTF-8 variant for targets) read as UTF-8 where
/// they are valid UTF-8, and are otherwise judged to be in `detected`.
/// When `detected` isn't UTF-8, the UTF-8 text is re-encoded into it so
/// the legacy raw bytes survive. Only if some of it can't be written
/// losslessly in `detected` is the legacy text decoded to UTF-8 instead,
/// because the right file name matters more than the legacy bytes.
type Resolved = (TextEncoding, Vec<(OwnedPath, Option<OwnedPath>)>);

fn resolve_paths(
    drafts: &[Draft<'_>],
    held: usize,
    detected: TextEncoding,
    limits: &Limits,
) -> Result<Resolved, Error> {
    let raw = |s: &[u8]| s.to_vec();
    let legacy = drafts
        .iter()
        .any(|d| d.path_utf8.is_none() || d.symlink_target.is_some());
    if !legacy || detected == TextEncoding::UTF8 {
        return Ok((
            TextEncoding::UTF8,
            map_paths(drafts, held, raw, raw, limits)?,
        ));
    }
    // Every segment that reads as UTF-8: the `path.utf-8` ones, and the
    // legacy path and target segments that are valid UTF-8.
    let mut texts = drafts.iter().flat_map(|d| {
        let legacy_path = d.path_utf8.is_none().then_some(&d.path);
        d.path_utf8
            .iter()
            .chain(legacy_path)
            .chain(&d.symlink_target)
            .flatten()
            .filter_map(|s| utf8_reading(detected, s))
    });
    let reencode = |t: &str| detected.encode_exact(t);
    Ok(if texts.all(|t| reencode(t).is_some()) {
        let to_detected = |s: &[u8]| {
            utf8_reading(detected, s)
                .and_then(reencode)
                .unwrap_or_else(|| s.to_vec())
        };
        (
            detected,
            map_paths(drafts, held, to_detected, to_detected, limits)?,
        )
    } else {
        let to_utf8 = |s: &[u8]| match utf8_reading(detected, s) {
            Some(_) => s.to_vec(),
            None => detected.decode(s).into_owned().into_bytes(),
        };
        (
            TextEncoding::UTF8,
            map_paths(drafts, held, raw, to_utf8, limits)?,
        )
    })
}

/// The UTF-8 text of `raw` where it is valid UTF-8 and reads otherwise
/// in `detected`; `None` where the two readings agree or `raw` isn't
/// UTF-8.
fn utf8_reading(detected: TextEncoding, raw: &[u8]) -> Option<&str> {
    let text = std::str::from_utf8(raw).ok()?;
    (detected.decode(raw) != text).then_some(text)
}

/// Whether a legacy field differs from its `.utf-8` twin: some segment is
/// valid UTF-8, and the two have a different number of segments or that
/// segment is neither the twin's segment at the same place, nor equal to
/// it after NFC normalization, nor a placeholder for it
/// ([`placeholder_for`]).
fn twin_differs(legacy: &[&[u8]], twin: &[&[u8]]) -> bool {
    let utf8 = |s: &[u8]| std::str::from_utf8(s).is_ok();
    if legacy.len() != twin.len() {
        return legacy.iter().any(|s| utf8(s));
    }
    legacy.iter().zip(twin).any(|(s, t)| {
        std::str::from_utf8(s).is_ok_and(|text| {
            t != s
                && !std::str::from_utf8(t)
                    .is_ok_and(|t| same_after_nfc(text, t) || placeholder_for(text, t))
        })
    })
}

/// Whether `a` and `b` are equal after NFC normalization.
fn same_after_nfc(a: &str, b: &str) -> bool {
    use unicode_normalization::UnicodeNormalization;
    a.nfc().eq(b.nfc())
}

/// Whether `legacy` is what a creator writes for `twin` in a code page
/// that lacks some of its characters: only placeholders (`?` or U+FFFD),
/// or `twin` with each non-ASCII character written as one U+FFFD or as
/// one `?` per UTF-16 unit.
fn placeholder_for(legacy: &str, twin: &str) -> bool {
    if legacy.chars().all(|c| c == '?' || c == '\u{fffd}') {
        return true;
    }
    let mut rest = legacy;
    for c in twin.chars() {
        let next = if c.is_ascii() {
            rest.strip_prefix(c)
        } else {
            rest.strip_prefix('\u{fffd}').or_else(|| {
                let marks = &"??"[..c.len_utf16()];
                rest.strip_prefix(marks)
            })
        };
        match next {
            Some(r) => rest = r,
            None => return false,
        }
    }
    rest.is_empty()
}

/// Re-checks the byte limit on resolved paths: decoding legacy text to
/// UTF-8 (up to 3 bytes per input byte) or re-encoding into a stateful
/// encoding such as ISO-2022-JP can grow them. An over-limit path rejects
/// the torrent, as it would have in the input; an over-limit symlink target
/// is dropped and the link kept, as the parser does for input targets.
/// Segment counts never change, so depth needs no re-check.
fn enforce_path_limits(
    paths: &mut [(OwnedPath, Option<OwnedPath>)],
    limits: &Limits,
) -> Result<(), Error> {
    let bytes = |p: &OwnedPath| p.iter().map(Vec::len).sum::<usize>();
    for (path, target) in paths {
        if bytes(path) > limits.max_path_bytes {
            return Err(Error::LimitExceeded {
                what: "path length",
                limit: limits.max_path_bytes,
            });
        }
        if target
            .as_ref()
            .is_some_and(|t| bytes(t) > limits.max_path_bytes)
        {
            *target = None;
        }
    }
    Ok(())
}

/// Converts every path and target segment: `labelled` for `path.utf-8`
/// segments, `legacy` for everything else. Conversion can grow text, so the
/// total budget is charged again, file by file, on what's built beside the
/// `held` bytes of the drafts, and the file list it goes into.
fn map_paths(
    drafts: &[Draft<'_>],
    held: usize,
    labelled: impl Fn(&[u8]) -> Vec<u8>,
    legacy: impl Fn(&[u8]) -> Vec<u8>,
    limits: &Limits,
) -> Result<Vec<(OwnedPath, Option<OwnedPath>)>, Error> {
    let mut budget = PathBudget::new(limits, held);
    let each = size_of::<(OwnedPath, Option<OwnedPath>)>() + size_of::<File>();
    budget.hold(drafts.len().saturating_mul(each))?;
    // Converted into room for the worst case: every one is kept.
    let fitted = |mut s: Vec<u8>| {
        s.shrink_to_fit();
        s
    };
    let legacy_path = |p: &[&[u8]]| -> OwnedPath { p.iter().map(|s| fitted(legacy(s))).collect() };
    let mut out = Vec::with_capacity(drafts.len());
    for d in drafts {
        let path = match &d.path_utf8 {
            Some(p) => p.iter().map(|s| fitted(labelled(s))).collect(),
            None => legacy_path(&d.path),
        };
        budget.charge_path(&path)?;
        budget.hold(owned_bytes(&path))?;
        let target = d.symlink_target.as_deref().map(legacy_path);
        if let Some(t) = &target {
            budget.charge_path(t)?;
            budget.hold(owned_bytes(t))?;
        }
        out.push((path, target));
    }
    Ok(out)
}

/// What an owned path holds.
fn owned_bytes(path: &OwnedPath) -> usize {
    path.len() * size_of::<Vec<u8>>() + path.iter().map(Vec::len).sum::<usize>()
}

/// What a draft holds: itself, and its paths' slices into the input.
fn draft_bytes(d: &Draft<'_>) -> usize {
    let slices = |p: &Option<Vec<&[u8]>>| p.as_ref().map_or(0, Vec::len);
    size_of::<Draft<'_>>()
        + (d.path.len() + slices(&d.path_utf8) + slices(&d.symlink_target)) * size_of::<&[u8]>()
}

/// The info dictionary re-encoded without `pieces`, for the optional raw
/// archive (architecture §3: `pieces` is never stored).
pub fn info_without_pieces(raw: &[u8]) -> Result<Vec<u8>, Error> {
    if raw.first() != Some(&b'd') {
        return Err(wrong_type("info", "dictionary"));
    }
    let value = bencode::decode_with(raw, &Limits::DEFAULT.decode_options(raw.len()))?;
    let dict = value.as_dict().ok_or(wrong_type("info", "dictionary"))?;
    Ok(encode_sorted(dict.iter().filter(|(k, _)| *k != b"pieces")))
}

fn encode_sorted<'v, 'a: 'v>(entries: impl Iterator<Item = (&'a [u8], &'v Value<'a>)>) -> Vec<u8> {
    let mut entries: Vec<_> = entries.collect();
    entries.sort_unstable_by_key(|(k, _)| *k);
    let mut out = Vec::new();
    Encoder::new(&mut out).dict(|d| {
        for (k, v) in entries {
            d.entry(k).value(v);
        }
    });
    out
}

fn encode_extras(dict: &Dict<'_>, limits: &Limits, warnings: &mut Warnings) -> Option<Vec<u8>> {
    let unknown = || dict.iter().filter(|(k, _)| !KNOWN_KEYS.contains(k));
    unknown().next()?;
    // Sized first, then written.
    let size = 2 + unknown()
        .map(|(k, v)| string_len(k) + encoded_len(v))
        .sum::<usize>();
    if size > limits.max_extra_bytes {
        warnings.push(Warning::ExtrasDropped { size });
        return None;
    }
    let out = encode_sorted(unknown());
    debug_assert_eq!(out.len(), size);
    Some(out)
}

/// The length of a bencoded string.
fn string_len(s: &[u8]) -> usize {
    s.len().checked_ilog10().unwrap_or(0) as usize + 2 + s.len()
}

/// The length of `v` as it's encoded again. Its depth is bounded by the
/// bencode depth limit.
fn encoded_len(v: &Value<'_>) -> usize {
    match v {
        Value::Int(n) => {
            let digits = n.unsigned_abs().checked_ilog10().unwrap_or(0) as usize + 1;
            2 + usize::from(*n < 0) + digits
        }
        Value::Bytes(b) => string_len(b),
        Value::List(l) => 2 + l.iter().map(encoded_len).sum::<usize>(),
        Value::Dict(d) => {
            let entries = d.iter().map(|(k, v)| string_len(k) + encoded_len(v));
            2 + entries.sum::<usize>()
        }
    }
}

fn parse_v1_files<'a>(
    dict: &Dict<'a>,
    name_raw: &'a [u8],
    name_utf8: Option<&'a [u8]>,
    limits: &Limits,
    held: usize,
    warnings: &mut Warnings,
) -> Result<(Vec<Draft<'a>>, bool), Error> {
    match (dict.get(b"length"), dict.get(b"files")) {
        (Some(_), Some(_)) => Err(invalid("files", "both length and files are present")),
        (Some(_), None) => {
            let mut draft = file_props(dict, "length", limits, warnings)?;
            draft.path = vec![name_raw];
            draft.path_utf8 = name_utf8.map(|n| vec![n]);
            let mut budget = PathBudget::new(limits, held);
            budget.hold(size_of::<Draft<'_>>())?;
            charge_draft(&mut budget, &draft)?;
            Ok((vec![draft], true))
        }
        (None, Some(files)) => {
            let files = files
                .as_list()
                .ok_or(wrong_type("files", "list of dictionaries"))?;
            if files.is_empty() {
                return Err(invalid("files", "empty file list"));
            }
            if files.len() > limits.max_files {
                return Err(Error::LimitExceeded {
                    what: "file count",
                    limit: limits.max_files,
                });
            }
            let mut budget = PathBudget::new(limits, held);
            budget.hold(files.len() * size_of::<Draft<'_>>())?;
            let mut out = Vec::with_capacity(files.len());
            for f in files.iter() {
                let f = f
                    .as_dict()
                    .ok_or(wrong_type("files", "list of dictionaries"))?;
                let mut draft = file_props(f, "length", limits, warnings)?;
                let path = f.get(b"path");
                if let Some(p) = path {
                    draft.path = path_list(p, "path", limits)?;
                }
                if draft.path.is_empty() {
                    // BEP 47 lets padding files omit their path.
                    if draft.attrs.contains(FileAttrs::PADDING) {
                        draft.path = PADDING_PATH.to_vec();
                        charge_draft(&mut budget, &draft)?;
                        out.push(draft);
                        continue;
                    }
                    return Err(match path {
                        None => Error::MissingField("path"),
                        Some(_) => invalid("path", "empty path"),
                    });
                }
                // A `path.utf-8` that can't be read must hold the path's own
                // bytes, and then `path` is used.
                draft.path_utf8 = match f.get(b"path.utf-8") {
                    None => None,
                    Some(p) => match path_list(p, "path.utf-8", limits) {
                        Ok(p)
                            if !p.is_empty()
                                && p.iter().all(|s| std::str::from_utf8(s).is_ok()) =>
                        {
                            Some(p)
                        }
                        Ok(p) if p == draft.path => None,
                        _ => return Err(invalid("path.utf-8", "can't be read")),
                    },
                };
                if let Some(twin) = &draft.path_utf8
                    && twin_differs(&draft.path, twin)
                {
                    return Err(invalid("path.utf-8", "differs from a UTF-8 path"));
                }
                charge_draft(&mut budget, &draft)?;
                out.push(draft);
            }
            Ok((out, false))
        }
        (None, None) => Err(Error::MissingField("length or files")),
    }
}

/// Charges the path a draft will be stored under (its `path.utf-8` when it
/// has one) and its symlink target, and the memory the draft holds. A legacy
/// `path` kept beside a `path.utf-8` is only a list of slices into the
/// input, one bencode item each, so the item budget bounds it.
fn charge_draft(budget: &mut PathBudget, d: &Draft<'_>) -> Result<(), Error> {
    budget.charge_path(d.path_utf8.as_ref().unwrap_or(&d.path))?;
    if let Some(t) = &d.symlink_target {
        budget.charge_path(t)?;
    }
    // Its place in the list is held already.
    budget.hold(draft_bytes(d) - size_of::<Draft<'_>>())
}

/// Size, attributes, symlink target and hashes from a v1 file dictionary
/// (or the info dictionary itself for single-file torrents).
fn file_props<'a>(
    d: &Dict<'a>,
    length_key: &'static str,
    limits: &Limits,
    warnings: &mut Warnings,
) -> Result<Draft<'a>, Error> {
    let attrs = file_attrs(d);
    let size = file_size(d, length_key, attrs)?;
    let symlink_target = symlink_target(d, attrs, limits);
    let hashes = FileHashes {
        md5: file_hash::<16>(d, "md5sum", warnings),
        sha1: file_hash::<20>(d, "sha1", warnings),
        ed2k: file_hash::<16>(d, "ed2k", warnings),
    };
    Ok(Draft {
        path: Vec::new(),
        path_utf8: None,
        size,
        attrs,
        symlink_target,
        pieces_root: None,
        hashes,
    })
}

fn file_attrs(d: &Dict<'_>) -> FileAttrs {
    get_bytes(d, "attr")
        .ok()
        .flatten()
        .map(FileAttrs::parse)
        .unwrap_or_default()
}

/// BEP 47 lets a symlink omit its length, which is then zero.
fn file_size(d: &Dict<'_>, length_key: &'static str, attrs: FileAttrs) -> Result<u64, Error> {
    match get_u64(d, length_key)? {
        Some(size) => Ok(size),
        None if attrs.contains(FileAttrs::SYMLINK) => Ok(0),
        None => Err(Error::MissingField("length")),
    }
}

/// A malformed or over-limit target is dropped; the link itself is kept.
fn symlink_target<'a>(d: &Dict<'a>, attrs: FileAttrs, limits: &Limits) -> Option<Vec<&'a [u8]>> {
    if !attrs.contains(FileAttrs::SYMLINK) {
        return None;
    }
    d.get(b"symlink path")
        .and_then(|p| path_list(p, "symlink path", limits).ok())
}

/// Accepts the raw digest or its hex form; anything else is ignored with a warning.
fn file_hash<const N: usize>(d: &Dict<'_>, key: &str, warnings: &mut Warnings) -> Option<[u8; N]> {
    let value = d.get(key.as_bytes())?;
    let parsed = value.as_bytes().and_then(|b| {
        if b.len() == N {
            b.try_into().ok()
        } else {
            decode_hex::<N>(b)
        }
    });
    if parsed.is_none() {
        warnings.push(Warning::BadFileHash);
    }
    parsed
}

fn path_list<'a>(
    v: &Value<'a>,
    field: &'static str,
    limits: &Limits,
) -> Result<Vec<&'a [u8]>, Error> {
    let list = v
        .as_list()
        .ok_or(wrong_type(field, "list of byte strings"))?;
    if list.len() > limits.max_path_depth {
        return Err(Error::LimitExceeded {
            what: "path depth",
            limit: limits.max_path_depth,
        });
    }
    let mut out = Vec::with_capacity(list.len());
    let mut bytes = 0usize;
    for seg in list.iter() {
        let seg = seg
            .as_bytes()
            .ok_or(wrong_type(field, "list of byte strings"))?;
        bytes += seg.len();
        if bytes > limits.max_path_bytes {
            return Err(Error::LimitExceeded {
                what: "path length",
                limit: limits.max_path_bytes,
            });
        }
        out.push(seg);
    }
    Ok(out)
}

/// Flattens a BEP 52 `file tree` into files in sorted path order.
fn parse_file_tree<'a>(
    dict: &Dict<'a>,
    limits: &Limits,
    held: usize,
    warnings: &mut Warnings,
) -> Result<Vec<Draft<'a>>, Error> {
    let tree = dict
        .get(b"file tree")
        .ok_or(Error::MissingField("file tree"))?
        .as_dict()
        .ok_or(wrong_type("file tree", "dictionary"))?;
    // Room for every file at once: a list that grows is held twice over
    // while it's copied.
    let files = tree_files(tree).min(limits.max_files);
    let mut budget = PathBudget::new(limits, held);
    budget.hold(files.saturating_mul(size_of::<Draft<'_>>()))?;
    let mut out = Vec::with_capacity(files);
    let mut prefix = Vec::new();
    let mut walk = Walk {
        out: &mut out,
        budget,
        limits,
        warnings,
    };
    // Recursion depth is bounded by the bencode depth limit.
    walk_tree(tree, &mut prefix, 0, &mut walk)?;
    if out.is_empty() {
        return Err(invalid("file tree", "no files"));
    }
    Ok(out)
}

/// How many files a file tree lists. Its depth is bounded by the bencode
/// depth limit.
fn tree_files(node: &Dict<'_>) -> usize {
    let children = node.iter().filter_map(|(_, v)| v.as_dict());
    children
        .map(|c| {
            if c.contains_key(b"") {
                1
            } else {
                tree_files(c)
            }
        })
        .sum()
}

/// What a file-tree walk carries down: the files so far and their budget.
struct Walk<'w, 'a> {
    out: &'w mut Vec<Draft<'a>>,
    budget: PathBudget,
    limits: &'w Limits,
    warnings: &'w mut Warnings,
}

fn walk_tree<'a>(
    node: &Dict<'a>,
    prefix: &mut Vec<&'a [u8]>,
    prefix_bytes: usize,
    walk: &mut Walk<'_, 'a>,
) -> Result<(), Error> {
    let limits = walk.limits;
    if node.is_empty() {
        walk.warnings.push(Warning::MalformedV2);
        return Ok(());
    }
    // Held until the folder is done.
    let listed = node.len() * size_of::<(&[u8], &Value<'_>)>();
    walk.budget.hold(listed)?;
    let mut entries: Vec<_> = node.iter().collect();
    if !node.is_sorted() {
        entries.sort_unstable_by_key(|(k, _)| *k);
    }
    for (name, child) in entries {
        if name.is_empty() {
            return Err(invalid("file tree", "empty path segment"));
        }
        let child = child
            .as_dict()
            .ok_or(wrong_type("file tree", "dictionary"))?;
        let bytes = prefix_bytes + name.len();
        if prefix.len() >= limits.max_path_depth {
            return Err(Error::LimitExceeded {
                what: "path depth",
                limit: limits.max_path_depth,
            });
        }
        if bytes > limits.max_path_bytes {
            return Err(Error::LimitExceeded {
                what: "path length",
                limit: limits.max_path_bytes,
            });
        }
        prefix.push(name);
        if let Some(props) = child.get(b"") {
            if child.len() != 1 {
                return Err(invalid(
                    "file tree",
                    "a node is both a file and a directory",
                ));
            }
            let props = props
                .as_dict()
                .ok_or(wrong_type("file tree", "dictionary"))?;
            if walk.out.len() >= limits.max_files {
                return Err(Error::LimitExceeded {
                    what: "file count",
                    limit: limits.max_files,
                });
            }
            let attrs = file_attrs(props);
            let size = file_size(props, "length", attrs)?;
            let pieces_root = match props.get(b"pieces root").and_then(Value::as_bytes) {
                Some(r) if r.len() == 32 => r.try_into().ok(),
                _ => None,
            };
            if size > 0 && pieces_root.is_none() {
                walk.warnings.push(Warning::MalformedV2);
            }
            // Charged before the prefix is copied into this file.
            walk.budget.charge(prefix.len(), bytes)?;
            let symlink_target = symlink_target(props, attrs, limits);
            if let Some(t) = &symlink_target {
                walk.budget.charge_path(t)?;
            }
            let draft = Draft {
                path: prefix.clone(),
                path_utf8: None,
                size,
                attrs,
                symlink_target,
                pieces_root,
                hashes: FileHashes::default(),
            };
            // Its place in the list is held already.
            let slices = draft_bytes(&draft) - size_of::<Draft<'_>>();
            walk.budget.hold(slices)?;
            walk.out.push(draft);
        } else {
            walk_tree(child, prefix, bytes, walk)?;
        }
        prefix.pop();
    }
    walk.budget.release(listed);
    Ok(())
}

/// Pairs the v1 files of a hybrid torrent, padding left out, with its v2
/// file tree in order, and copies each v2 `pieces root` onto its v1 file.
///
/// Both views must list the same files: the same count, and in each pair
/// the same size, the same symlink flag, and a path and symlink target
/// that agree segment by segment ([`segments_agree`]) with the text stored
/// for the v1 file.
fn pair_hybrid(
    drafts: &mut [Draft<'_>],
    stored: &[(OwnedPath, Option<OwnedPath>)],
    tree: &[Draft<'_>],
    encoding: TextEncoding,
) -> Result<(), Error> {
    let disagree = || invalid("file tree", "doesn't match the file list");
    let symlink = |d: &Draft<'_>| d.attrs.contains(FileAttrs::SYMLINK);
    let mut v2 = tree.iter();
    let v1 = drafts
        .iter_mut()
        .zip(stored)
        .filter(|(d, _)| !d.attrs.contains(FileAttrs::PADDING));
    for (d, (path, target)) in v1 {
        let t = v2.next().ok_or_else(disagree)?;
        let targets_agree = match (target, &t.symlink_target) {
            (None, None) => true,
            (Some(a), Some(b)) => segments_agree(a, b, encoding),
            _ => false,
        };
        if t.size != d.size
            || symlink(t) != symlink(d)
            || !segments_agree(path, &t.path, encoding)
            || !targets_agree
        {
            return Err(disagree());
        }
        d.pieces_root = t.pieces_root;
    }
    if v2.next().is_some() {
        return Err(disagree());
    }
    Ok(())
}

/// Whether stored v1 segments (in `encoding`) and v2 segments are the same
/// text: as many segments, each v2 segment valid UTF-8, and each stored
/// segment, decoded exactly in `encoding`, equal to its v2 segment or
/// equal to it after NFC normalization of both. Bytes alone don't decide,
/// since legacy bytes can also be valid UTF-8 for other text.
fn segments_agree(stored: &[Vec<u8>], v2: &[&[u8]], encoding: TextEncoding) -> bool {
    stored.len() == v2.len()
        && stored.iter().zip(v2).all(|(s, t)| {
            std::str::from_utf8(t).is_ok_and(|t| {
                encoding
                    .decode_exact(s)
                    .is_some_and(|s| s == t || same_after_nfc(&s, t))
            })
        })
}

fn suspicious_segment(s: &[u8]) -> bool {
    s.is_empty() || s == b"." || s == b".." || s.iter().any(|&b| b == b'/' || b == b'\\' || b == 0)
}

fn wrong_type(field: &'static str, expected: &'static str) -> Error {
    Error::WrongType { field, expected }
}

fn invalid(field: &'static str, reason: &'static str) -> Error {
    Error::Invalid { field, reason }
}

fn get_bytes<'a>(d: &Dict<'a>, key: &'static str) -> Result<Option<&'a [u8]>, Error> {
    match d.get(key.as_bytes()) {
        None => Ok(None),
        Some(v) => v.as_bytes().map(Some).ok_or(wrong_type(key, "byte string")),
    }
}

fn get_int(d: &Dict<'_>, key: &'static str) -> Result<Option<i64>, Error> {
    match d.get(key.as_bytes()) {
        None => Ok(None),
        Some(v) => v.as_int().map(Some).ok_or(wrong_type(key, "integer")),
    }
}

fn get_u64(d: &Dict<'_>, key: &'static str) -> Result<Option<u64>, Error> {
    match get_int(d, key)? {
        None => Ok(None),
        Some(i) => u64::try_from(i)
            .map(Some)
            .map_err(|_| invalid(key, "negative")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    /// The path rule for torrents whose legacy text all reads one way:
    /// every legacy segment in `detected`, `path.utf-8` text re-encoded
    /// into it where it can be. The oracle for those torrents.
    fn resolve_legacy_only(
        drafts: &[Draft<'_>],
        detected: TextEncoding,
        limits: &Limits,
    ) -> Result<Resolved, Error> {
        let raw = |s: &[u8]| s.to_vec();
        let legacy = drafts
            .iter()
            .any(|d| d.path_utf8.is_none() || d.symlink_target.is_some());
        let labelled = || drafts.iter().filter_map(|d| d.path_utf8.as_ref()).flatten();
        let reencode = |s: &[u8]| {
            std::str::from_utf8(s)
                .ok()
                .and_then(|t| detected.encode_exact(t))
        };
        Ok(if !legacy || detected == TextEncoding::UTF8 {
            (TextEncoding::UTF8, map_paths(drafts, 0, raw, raw, limits)?)
        } else if labelled().next().is_none() {
            (detected, map_paths(drafts, 0, raw, raw, limits)?)
        } else if labelled().all(|s| reencode(s).is_some()) {
            let reencoded = |s: &[u8]| reencode(s).unwrap_or_else(|| s.to_vec());
            (detected, map_paths(drafts, 0, reencoded, raw, limits)?)
        } else {
            let decode = |s: &[u8]| detected.decode(s).into_owned().into_bytes();
            (
                TextEncoding::UTF8,
                map_paths(drafts, 0, raw, decode, limits)?,
            )
        })
    }

    fn encodings() -> impl Strategy<Value = TextEncoding> {
        prop::sample::select(vec![
            TextEncoding::UTF8,
            TextEncoding::for_label(b"gbk").unwrap(),
            TextEncoding::for_label(b"shift_jis").unwrap(),
            TextEncoding::for_label(b"big5").unwrap(),
            TextEncoding::for_label(b"windows-1252").unwrap(),
        ])
    }

    /// Raw segments: legacy-encoded text, UTF-8 text, ASCII and noise.
    fn segment() -> impl Strategy<Value = Vec<u8>> {
        let text =
            "[a-z]{0,3}[\u{4e00}-\u{4e60}\u{3041}-\u{3090}\u{0391}-\u{03c9}\u{ac00}-\u{ac30}]{1,4}";
        prop_oneof![
            "[A-Za-z0-9 ._-]{1,8}".prop_map(String::into_bytes),
            text.prop_map(|s| encoding_rs::GBK.encode(&s).0.into_owned()),
            text.prop_map(|s| encoding_rs::SHIFT_JIS.encode(&s).0.into_owned()),
            text.prop_map(|s| encoding_rs::BIG5.encode(&s).0.into_owned()),
            text.prop_map(String::into_bytes),
            prop::collection::vec(any::<u8>(), 1..8),
        ]
    }

    fn utf8_segment() -> impl Strategy<Value = Vec<u8>> {
        "[a-z]{0,3}[\u{4e00}-\u{4e60}\u{ac00}-\u{ac30}\u{0391}-\u{03c9}]{1,4}"
            .prop_map(String::into_bytes)
    }

    type Shape = Vec<(Vec<Vec<u8>>, Option<Vec<Vec<u8>>>, Option<Vec<Vec<u8>>>)>;

    fn shapes() -> impl Strategy<Value = Shape> {
        let path = || prop::collection::vec(segment(), 1..4);
        prop::collection::vec(
            (
                path(),
                prop::option::of(prop::collection::vec(utf8_segment(), 1..3)),
                prop::option::weighted(0.2, path()),
            ),
            1..8,
        )
    }

    fn drafts(shape: &Shape) -> Vec<Draft<'_>> {
        fn slices(p: &[Vec<u8>]) -> Vec<&[u8]> {
            p.iter().map(Vec::as_slice).collect()
        }
        shape
            .iter()
            .map(|(path, twin, target)| Draft {
                path: slices(path),
                path_utf8: twin.as_deref().map(slices),
                size: 1,
                attrs: FileAttrs::empty(),
                symlink_target: target.as_deref().map(slices),
                pieces_root: None,
                hashes: FileHashes::default(),
            })
            .collect()
    }

    /// The legacy segments of a draft list: paths without a twin, and
    /// every target.
    fn legacy_segments<'a>(d: &'a [Draft<'a>]) -> impl Iterator<Item = &'a [u8]> + 'a {
        d.iter().flat_map(|d| {
            let path = d.path_utf8.is_none().then_some(&d.path);
            path.into_iter().chain(&d.symlink_target).flatten().copied()
        })
    }

    /// A value's encoded length is what encoding it writes.
    #[test]
    fn an_encoded_length_is_what_is_written() {
        let ints = [0, 1, -1, 9, 10, -10, 99, 100, i64::MAX, i64::MIN];
        let mut raw = String::from("d");
        for (n, i) in ints.iter().enumerate() {
            raw += &format!("1:{n}i{i}e");
        }
        for (n, len) in [0, 1, 9, 10, 99, 100, 1_000].iter().enumerate() {
            raw += &format!("2:k{n}{len}:{}", "s".repeat(*len));
        }
        raw += "1:lli-7el2:abed1:xi-12eeee";
        let value = bencode::decode(raw.as_bytes()).unwrap();
        let dict = value.as_dict().unwrap();
        assert_eq!(dict.len(), 18);
        for (key, v) in dict.iter() {
            let mut out = Vec::new();
            Encoder::new(&mut out).value(v);
            assert_eq!(encoded_len(v), out.len(), "{v:?}");
            assert_eq!(string_len(key), key.len() + 2);
        }
        assert_eq!(encoded_len(&value), raw.len());
    }

    /// What's read out of the decoded tree is counted beside it, to the byte,
    /// for a v1 list and for a v2 tree.
    #[test]
    fn what_is_read_is_counted_beside_the_decoded_tree() {
        let source = format!("6:source700:{}", "s".repeat(700));
        // An unknown key makes the tree the most the parse holds.
        let extra = format!("1:xl{}e", "i1e".repeat(5_000));
        let v1 = format!(
            "d5:filesl{}e4:name1:n12:piece lengthi16384e6:pieces20:{}{source}{extra}e",
            "d6:lengthi1e4:pathl1:a1:b1:cee".repeat(3),
            "p".repeat(20),
        );
        let file = "d0:d6:lengthi0eee";
        let v2 = format!(
            "d9:file treed1:ad1:bd1:c{file}1:d{file}1:e{file}eee\
             12:meta versioni2e4:name1:n12:piece lengthi16384e{source}{extra}e"
        );
        // Too large to keep, so it only adds to the decoded tree. What's
        // held beside that is every folder's entries.
        let dropped = format!("1:xl{}e", "i1e".repeat(40_000));
        let folders = format!(
            "d9:file treed1:ad1:bd1:cd1:d{file}1:e{file}1:f{file}eeee\
             12:meta versioni2e4:name1:n12:piece lengthi16384e{dropped}e"
        );
        // Long names make the list built from them the most.
        let name = "n".repeat(3_000);
        let long = format!(
            "d5:filesl{}e4:name1:n12:piece lengthi16384e6:pieces20:{}{source}e",
            format!("d6:lengthi1e4:pathl1:a1:b3000:{name}ee").repeat(3),
            "p".repeat(20),
        );
        let draft = size_of::<Draft<'_>>() + 3 * size_of::<&[u8]>();
        let built = size_of::<(OwnedPath, Option<OwnedPath>)>()
            + size_of::<File>()
            + 3 * size_of::<Vec<u8>>()
            + 3_002;
        // The list of the keys, the source and the unknown key: its name,
        // its value and its dictionary.
        let kept = |keys: usize| keys * 24 + 700 + (extra.len() + 2);
        for (raw, beside_tree, alone) in [
            (v1, 3 * draft + kept(6), 0),
            (v2, 3 * draft + kept(6), 0),
            (folders, 3 * (draft + 16) + (1 + 1 + 1 + 3) * 24, 0),
            (long, 0, 3 * (draft + built) + 700 + 1),
        ] {
            let options = Limits::DEFAULT.decode_options(raw.len());
            let (_, tree) = bencode::decode_sized(raw.as_bytes(), &options).unwrap();
            let within = |max_parse_bytes| {
                let limits = Limits {
                    max_parse_bytes,
                    ..Limits::DEFAULT
                };
                let opts = ParseOptions {
                    limits,
                    ..ParseOptions::default()
                };
                Info::parse_with(raw.as_bytes(), &opts)
            };
            let needs = if alone > 0 { alone } else { tree + beside_tree };
            assert_eq!(within(needs).unwrap().files.len(), 3);
            assert!(within(needs - 1).unwrap_err().is_oversize());
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(512))]

        #[test]
        fn legacy_only_text_resolves_as_the_oracle(shape in shapes(), detected in encodings()) {
            let drafts = drafts(&shape);
            prop_assume!(legacy_segments(&drafts).all(|s| utf8_reading(detected, s).is_none()));
            let limits = Limits::DEFAULT;
            prop_assert_eq!(
                resolve_paths(&drafts, 0, detected, &limits).unwrap(),
                resolve_legacy_only(&drafts, detected, &limits).unwrap()
            );
        }

        #[test]
        fn every_segment_reads_as_utf8_where_it_is_utf8(shape in shapes(), detected in encodings()) {
            let drafts = drafts(&shape);
            let (encoding, paths) = resolve_paths(&drafts, 0, detected, &Limits::DEFAULT).unwrap();
            for (d, (path, target)) in drafts.iter().zip(&paths) {
                let want_path = d.path_utf8.as_ref().unwrap_or(&d.path);
                let pairs = want_path
                    .iter()
                    .zip(path)
                    .chain(d.symlink_target.iter().flatten().zip(target.iter().flatten()));
                for (want, got) in pairs {
                    let read = encoding.decode(got);
                    match std::str::from_utf8(want) {
                        Ok(text) => prop_assert_eq!(&*read, text),
                        Err(_) => prop_assert_eq!(read, detected.decode(want)),
                    }
                }
            }
        }
    }

    #[test]
    fn canonically_equivalent_twins_agree() {
        let twin =
            |legacy: &str, twin: &str| twin_differs(&[legacy.as_bytes()], &[twin.as_bytes()]);
        // NFC legacy beside an NFD twin, and the reverse.
        assert!(!twin("Caf\u{e9}.txt", "Cafe\u{301}.txt"));
        assert!(!twin("Cafe\u{301}.txt", "Caf\u{e9}.txt"));
        assert!(!twin("\u{d55c}", "\u{1112}\u{1161}\u{11ab}"));
        // Compatibility forms stay distinct under NFC.
        assert!(twin("\u{fb01}le", "file"));
        assert!(twin("file", "\u{fb01}le"));
        assert!(twin("Cafe.txt", "Caf\u{e9}.txt"));
    }

    #[test]
    fn plain_field_cases() {
        let gbk = TextEncoding::for_label(b"gbk").unwrap();
        let w1258 = TextEncoding::for_label(b"windows-1258").unwrap();
        let enc = |e: TextEncoding, s: &str| e.encode_exact(s).unwrap();
        let differs = |e, p: &[&[u8]], t: &[&str]| {
            let t: Vec<&[u8]> = t.iter().map(|s| s.as_bytes()).collect();
            plain_differs(e, p, &t)
        };
        let a = enc(gbk, "第一集");
        assert!(!differs(gbk, &[&a], &["第一集"]));
        assert!(differs(gbk, &[&a], &["第二集"]));
        assert!(!differs(
            TextEncoding::UTF8,
            &["第一集".as_bytes()],
            &["第一集"]
        ));
        assert!(differs(TextEncoding::UTF8, &[b"other"], &["same"]));
        // Placeholders, in both readings.
        assert!(!differs(gbk, &[b"\xff\xff"], &["第一集"]));
        assert!(!differs(gbk, &[b"\xff\xff.srt"], &["第一.srt"]));
        assert!(!differs(gbk, &[b"?? ??.srt"], &["한국 자막.srt"]));
        // Another number of segments: placeholders only.
        assert!(!differs(gbk, &[b"\xff", b"?"], &["第一集"]));
        assert!(differs(gbk, &[&a, b"x"], &["第一集"]));
        // Canonically equivalent, in the legacy encoding: Windows-1258
        // writes a tone mark apart (`ê` then a combining dot below).
        let nfd: &[u8] = b"Vi\xea\xf2t";
        assert_eq!(w1258.decode(nfd), "Vi\u{ea}\u{323}t");
        assert!(!differs(w1258, &[nfd], &["Việt"]));
        assert!(differs(w1258, &[nfd], &["Viet"]));
        // Canonically equivalent UTF-8 text, where it reads otherwise in
        // the legacy encoding.
        let decomposed = "Vie\u{302}\u{323}t";
        assert!(!differs(
            TextEncoding::UTF8,
            &[decomposed.as_bytes()],
            &["Việt"]
        ));
        assert!(differs(gbk, &[decomposed.as_bytes()], &["Việt"]));
    }

    #[test]
    fn placeholder_cases() {
        assert!(placeholder_for("?", "한국어 자막.srt"));
        assert!(placeholder_for("\u{fffd}\u{fffd}", "한국"));
        assert!(placeholder_for("?? ??.srt", "한국 자막.srt"));
        assert!(placeholder_for("\u{fffd}?.srt", "한국.srt"));
        assert!(placeholder_for("??", "\u{1f600}"));
        assert!(!placeholder_for("?x", "\u{1f600}x"));
        assert!(!placeholder_for("?.srtx", "한.srt"));
        assert!(!placeholder_for("x", "한"));
    }
}
