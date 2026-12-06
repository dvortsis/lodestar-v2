//! The payload signature (§6 "Grouping/dedup"): a hash of the sorted
//! sizes of a torrent's non-padding files ([`honoured_padding`]), the
//! same under any name and in any file order. Search indexes it for
//! `sig:` and filter's CS-8a blocks reposts by it, so both read this one
//! function (plan v0.7 §3).
//!
//! The value is stored (the search index's `payload_sig` field and the
//! filter's CS-8 keys), so it must never change: the goldens below pin
//! it. A change would need every index backfilled and every stored key
//! rewritten. CS-8a also checks [`payload_sig_by_flags`], the signature
//! the padding flags alone give.

use crate::FileInfo;

/// The largest piece length whose padding files count as padding.
pub const MAX_PADDED_PIECE: u64 = 1 << 28;

/// What decides which flagged files count as padding
/// ([`honoured_padding`]): the torrent's piece length, and whether it's a
/// pure v2 torrent (BEP 52 with no v1 file list), where none does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    pub piece_len: u64,
    pub pure_v2: bool,
}

impl Layout {
    pub fn new(piece_len: u64, pure_v2: bool) -> Layout {
        Layout { piece_len, pure_v2 }
    }

    /// A parsed info dict's.
    pub fn of(info: &lodestar_metainfo::Info) -> Layout {
        Layout::new(
            info.piece_length,
            info.version == lodestar_metainfo::MetaVersion::V2,
        )
    }
}

/// Which of `files` count as padding, in order: none in a pure v2
/// torrent; otherwise a file the torrent flags as padding
/// ([`lodestar_metainfo::File::is_padding`]) that is also named as one
/// ([`padding_named`]), has no v2 Merkle root (so is in no v2 file tree),
/// is smaller than the piece length, which is a power of two of at most
/// [`MAX_PADDED_PIECE`], and ends on a piece boundary, counting every file
/// before it. Any other file, flagged or not, is content.
pub fn honoured_padding(files: &[lodestar_metainfo::File], layout: Layout) -> Vec<bool> {
    let piece_len = layout.piece_len;
    let mut end: u128 = 0;
    files
        .iter()
        .map(|f| {
            end += u128::from(f.size);
            !layout.pure_v2
                && f.is_padding()
                && f.pieces_root.is_none()
                && padding_named(&f.path)
                && piece_len.is_power_of_two()
                && piece_len <= MAX_PADDED_PIECE
                && f.size < piece_len
                && end.is_multiple_of(u128::from(piece_len))
        })
        .collect()
}

/// The text BitComet's padding file names end with.
const BITCOMET_TAIL: &[u8] = b"if you see this file, please update to BitComet 0.85 or above____";

/// A padding file's usual path: `.pad/<digits>`, `.pad/padding` (what
/// metainfo names one given none), or a single `_____padding_file_<digits>_`,
/// followed by nothing, by `____` or by BitComet's notice.
fn padding_named(path: &[Vec<u8>]) -> bool {
    match path {
        [dir, name] if dir == b".pad" => name == b"padding" || digits(name),
        [name] => name
            .strip_prefix(b"_____padding_file_".as_slice())
            .and_then(|rest| {
                let n = rest.iter().take_while(|b| b.is_ascii_digit()).count();
                (n > 0).then(|| &rest[n..])
            })
            .and_then(|rest| rest.strip_prefix(b"_".as_slice()))
            .is_some_and(|tail| tail.is_empty() || tail == b"____" || tail == BITCOMET_TAIL),
        _ => false,
    }
}

/// Whether `s` is one or more ASCII digits.
fn digits(s: &[u8]) -> bool {
    !s.is_empty() && s.iter().all(u8::is_ascii_digit)
}

/// The signature of a torrent's files: `None` when it has no content
/// files (none at all, or only BEP 47 padding).
pub fn payload_sig(files: &[FileInfo]) -> Option<u64> {
    payload_sig_of_sizes(
        files
            .iter()
            .filter(|f| !f.padding)
            .map(|f| f.size)
            .collect(),
    )
}

/// [`payload_sig`] with every file the torrent flags as padding left
/// out, whether or not it counts as padding: the signature as the flags
/// alone give it.
pub fn payload_sig_by_flags(files: &[FileInfo]) -> Option<u64> {
    payload_sig_of_sizes(
        files
            .iter()
            .filter(|f| !f.padding && !f.claims_padding)
            .map(|f| f.size)
            .collect(),
    )
}

/// [`payload_sig`] of the content files' sizes, in any order: the caller
/// has already left padding files out. `None` when there are none.
pub fn payload_sig_of_sizes(mut sizes: Vec<u64>) -> Option<u64> {
    if sizes.is_empty() {
        return None;
    }
    sizes.sort_unstable();
    let mut h: u64 = 0x6c6f_6465_7374_6172; // "lodestar"
    for s in &sizes {
        h = fmix64(h ^ s);
    }
    Some(fmix64(h ^ sizes.len() as u64))
}

/// MurmurHash3's 64-bit finalizer, as `lodestar_filter`'s term hashes use
/// it.
fn fmix64(mut h: u64) -> u64 {
    h ^= h >> 33;
    h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
    h ^= h >> 33;
    h = h.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    h ^ (h >> 33)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn files(sizes: &[u64]) -> Vec<FileInfo> {
        sizes
            .iter()
            .enumerate()
            .map(|(i, &s)| FileInfo::new(vec![format!("f{i}")], s))
            .collect()
    }

    /// The function as `lodestar_filter::payload` had it before the move
    /// (CS-8a), kept verbatim as the reference.
    fn old_filter_sig(files: &[FileInfo]) -> Option<u64> {
        let mut sizes: Vec<u64> = files
            .iter()
            .filter(|f| !f.padding)
            .map(|f| f.size)
            .collect();
        if sizes.is_empty() {
            return None;
        }
        sizes.sort_unstable();
        let mut h: u64 = 0x6c6f_6465_7374_6172;
        for s in &sizes {
            h = fmix64(h ^ s);
        }
        Some(fmix64(h ^ sizes.len() as u64))
    }

    /// Values computed before the move: stored keys depend on them.
    #[test]
    fn goldens() {
        let cases: [(&[u64], u64); 6] = [
            (&[0], 0x45c7_cc7a_d09f_1bd7),
            (&[0, 0], 0xf0f3_2bcd_c2b8_4f38),
            (&[1, 2, 3], 0xc139_462d_0f89_1eb8),
            (&[100_001, 200_003], 0xf90e_dc4d_82fd_355c),
            (&[50 << 20], 0xa89f_7740_e0f3_d1ff),
            (&[u64::MAX, 1 << 63, 4_700_000_000], 0x132d_ea17_fc37_2d7d),
        ];
        for (sizes, want) in cases {
            assert_eq!(payload_sig(&files(sizes)), Some(want), "{sizes:?}");
        }
    }

    #[test]
    fn order_and_names_dont_matter_and_counts_do() {
        assert_eq!(
            payload_sig(&files(&[3, 1, 2])),
            payload_sig(&files(&[1, 2, 3]))
        );
        assert_ne!(
            payload_sig(&files(&[1, 2, 3])),
            payload_sig(&files(&[1, 2, 4]))
        );
        assert_ne!(payload_sig(&files(&[0])), payload_sig(&files(&[0, 0])));
        let mut renamed = files(&[1, 2, 3]);
        renamed[0].path = vec!["other".into(), "name.mkv".into()];
        assert_eq!(payload_sig(&renamed), payload_sig(&files(&[1, 2, 3])));
    }

    #[test]
    fn padding_is_ignored_and_nothing_left_is_none() {
        let mut f = files(&[100_000, 200_000]);
        let plain = payload_sig(&f);
        let mut pad = FileInfo::new(vec!["pad".into()], 16 << 10);
        pad.padding = true;
        f.insert(1, pad.clone());
        assert_eq!(payload_sig(&f), plain);
        assert_eq!(payload_sig(&[]), None);
        assert_eq!(payload_sig(&[pad]), None);
        assert_eq!(payload_sig_of_sizes(Vec::new()), None);
        assert_eq!(payload_sig_of_sizes(vec![200_000, 100_000]), plain);
    }

    use lodestar_metainfo::{File, FileAttrs, FileHashes};

    /// A metainfo file at `path` (segments split on `/`), flagged by
    /// BEP 47's attribute when `attr`.
    fn mfile(path: &str, size: u64, attr: bool) -> File {
        File {
            path: path.split('/').map(|s| s.as_bytes().to_vec()).collect(),
            size,
            attrs: if attr {
                FileAttrs::PADDING
            } else {
                FileAttrs::empty()
            },
            symlink_target: None,
            pieces_root: None,
            hashes: FileHashes::default(),
        }
    }

    /// The sizes of the files that aren't padding, sorted: by the rule,
    /// and by the flags alone.
    fn content(files: &[File], piece_len: u64) -> (Vec<u64>, Vec<u64>) {
        let honoured = honoured_padding(files, Layout::new(piece_len, false));
        let mut by_rule: Vec<u64> = files
            .iter()
            .zip(&honoured)
            .filter(|(_, p)| !**p)
            .map(|(f, _)| f.size)
            .collect();
        let mut by_flags: Vec<u64> = files
            .iter()
            .filter(|f| !f.is_padding())
            .map(|f| f.size)
            .collect();
        by_rule.sort_unstable();
        by_flags.sort_unstable();
        (by_rule, by_flags)
    }

    const PL: u64 = 1 << 16;

    /// `f` with a v2 Merkle root.
    fn rooted(mut f: File) -> File {
        f.pieces_root = Some([7; 32]);
        f
    }

    #[test]
    fn padding_rule_cases() {
        let long =
            "_____padding_file_0_if you see this file, please update to BitComet 0.85 or above____";
        let cases: Vec<(Vec<File>, u64, Vec<bool>)> = vec![
            (
                vec![
                    mfile("f0", 1000, false),
                    mfile(".pad/64536", PL - 1000, true),
                    mfile("f1", 5, false),
                ],
                PL,
                vec![false, true, false],
            ),
            (
                vec![mfile("f0", 1000, false), mfile(long, PL - 1000, true)],
                PL,
                vec![false, true],
            ),
            (
                vec![mfile("f0", 1, false), mfile(".pad/padding", PL - 1, true)],
                PL,
                vec![false, true],
            ),
            (
                vec![mfile("f0", 1000, false), mfile("f1", PL - 1000, true)],
                PL,
                vec![false, false],
            ),
            (
                vec![mfile("f0", 1000, false), mfile(".pad/1", 500, true)],
                PL,
                vec![false, false],
            ),
            (
                vec![mfile(".pad/0", PL, true), mfile("f0", 7, false)],
                PL,
                vec![false, false],
            ),
            (
                vec![mfile("f0", 1000, false), mfile(".pad/2", 2000, true)],
                3000,
                vec![false, false],
            ),
            (
                vec![
                    mfile("f0", 1000, false),
                    mfile(".pad/64536", PL - 1000, false),
                ],
                PL,
                vec![false, false],
            ),
            (
                vec![
                    mfile("f0", 1000, false),
                    mfile(".pad/x", PL - 1000, true),
                    mfile("f1", 1000, false),
                    mfile(".pad/1/2", PL - 1000, true),
                    mfile("f2", 1000, false),
                    mfile("d/_____padding_file_0_", PL - 1000, true),
                ],
                PL,
                vec![false; 6],
            ),
            (
                vec![
                    mfile("f0", 1000, false),
                    mfile(".pad/1", MAX_PADDED_PIECE - 1000, true),
                ],
                MAX_PADDED_PIECE,
                vec![false, true],
            ),
            (
                vec![
                    mfile("f0", 1000, false),
                    mfile(".pad/1", 2 * MAX_PADDED_PIECE - 1000, true),
                ],
                2 * MAX_PADDED_PIECE,
                vec![false, false],
            ),
            (
                vec![
                    rooted(mfile("f0", 1000, false)),
                    rooted(mfile(".pad/64536", PL - 1000, true)),
                ],
                PL,
                vec![false, false],
            ),
            (
                vec![
                    rooted(mfile("f0", 1000, false)),
                    mfile(".pad/64536", PL - 1000, true),
                ],
                PL,
                vec![false, true],
            ),
            (
                vec![mfile("f0", PL, false), mfile(".pad/0", 0, true)],
                PL,
                vec![false, true],
            ),
            (
                vec![
                    mfile("f0", u64::MAX, false),
                    mfile("f1", u64::MAX, false),
                    mfile(".pad/2", 2, true),
                ],
                PL,
                vec![false, false, true],
            ),
        ];
        for (files, piece_len, want) in cases {
            assert_eq!(
                honoured_padding(&files, Layout::new(piece_len, false)),
                want,
                "{files:?}"
            );
        }
        // Single-segment name shapes, each after a file that leaves it on
        // a boundary.
        for (name, want) in [
            ("_____padding_file_0_", true),
            ("_____padding_file_12_____", true),
            (long, true),
            ("_____padding_file__", false),
            ("_____padding_file_x_", false),
            ("_____padding_file_0_f1", false),
            ("_____padding_file_0_f1.bin", false),
            ("_____padding_file_0______", false),
            ("_____padding_file_0_if you see this file", false),
        ] {
            let files = [mfile("f0", 1000, false), mfile(name, PL - 1000, true)];
            let got = honoured_padding(&files, Layout::new(PL, false));
            assert_eq!(got, vec![false, want], "{name}");
        }
        // A pure v2 layout counts nothing as padding, roots or none.
        let layout = [
            mfile("f0", 1000, false),
            mfile(".pad/64536", PL - 1000, true),
        ];
        assert_eq!(
            honoured_padding(&layout, Layout::new(PL, true)),
            vec![false, false]
        );
        assert!(honoured_padding(&[], Layout::new(PL, false)).is_empty());
    }

    #[test]
    fn file_infos_fields() {
        let files = [
            mfile("f0", 1000, false),
            mfile("f1", 9, true),
            mfile(".pad/1", PL - 1009, true),
        ];
        let infos = crate::file_infos(
            &files,
            lodestar_metainfo::TextEncoding::UTF8,
            Layout::new(PL, false),
        );
        let got: Vec<(bool, bool)> = infos
            .iter()
            .map(|f| (f.padding, f.claims_padding))
            .collect();
        assert_eq!(got, vec![(false, false), (false, true), (true, true)]);
        assert_eq!(payload_sig(&infos), payload_sig_of_sizes(vec![1000, 9]));
        assert_eq!(
            payload_sig_by_flags(&infos),
            payload_sig_of_sizes(vec![1000])
        );
    }

    /// A file list as torrent creators lay it out: each file but the
    /// last followed by a padding file up to the next piece boundary,
    /// in one of the usual namings, and sometimes one after the last.
    fn ordinary_layout() -> impl Strategy<Value = (Vec<File>, u64)> {
        (
            14u32..=24,
            proptest::collection::vec(prop_oneof![0u64..1 << 12, 0u64..1 << 26, 1u64..1 << 34], 1..8),
            0u8..3,
            any::<bool>(),
        )
            .prop_map(|(k, sizes, style, tail)| {
                let piece_len = 1u64 << k;
                let mut files = Vec::new();
                let mut end = 0u64;
                let n = sizes.len();
                for (i, size) in sizes.into_iter().enumerate() {
                    files.push(mfile(&format!("dir/file{i}.bin"), size, false));
                    end += size;
                    let pad = (piece_len - end % piece_len) % piece_len;
                    if pad > 0 && (i + 1 < n || tail) {
                        let path = match style {
                            0 => format!(".pad/{pad}"),
                            1 => format!("_____padding_file_{i}_if you see this file, please update to BitComet 0.85 or above____"),
                            _ => ".pad/padding".to_owned(),
                        };
                        // Flagged, as the parser flags each of these.
                        files.push(mfile(&path, pad, true));
                        end += pad;
                    }
                }
                (files, piece_len)
            })
    }
    fn file_list() -> impl Strategy<Value = Vec<FileInfo>> {
        let size = prop_oneof![0u64..4, 0u64..1 << 20, any::<u64>()];
        proptest::collection::vec((size, any::<bool>()), 0..24).prop_map(|v| {
            v.into_iter()
                .enumerate()
                .map(|(i, (size, padding))| FileInfo {
                    path: vec![format!("f{i}")],
                    size,
                    padding,
                    claims_padding: padding,
                })
                .collect()
        })
    }

    proptest! {
        /// Ordinary layouts: the rule and the flags read the same content.
        #[test]
        fn ordinary_layouts((files, piece_len) in ordinary_layout()) {
            let flagged: Vec<bool> = files.iter().map(|f| f.is_padding()).collect();
            prop_assert_eq!(honoured_padding(&files, Layout::new(piece_len, false)), flagged);
            let (by_rule, by_flags) = content(&files, piece_len);
            prop_assert_eq!(&by_rule, &by_flags);
            let infos = crate::file_infos(&files, lodestar_metainfo::TextEncoding::UTF8, Layout::new(piece_len, false));
            prop_assert_eq!(payload_sig(&infos), payload_sig_of_sizes(by_flags));
        }

        /// Lone-file layouts get the signature the padding rule gives.
        #[test]
        fn lone_padding_shapes(k in 14u32..=28, size in 1u64..(1 << 14), name in 0u8..3) {
            let piece_len = 1u64 << k;
            let path = match name {
                0 => format!(".pad/{size}"),
                1 => ".pad/padding".to_owned(),
                _ => format!("_____padding_file_0_{size}"),
            };
            let files = [mfile(&path, size, true)];
            prop_assert_eq!(honoured_padding(&files, Layout::new(piece_len, false)), vec![false]);
            let infos = crate::file_infos(&files, lodestar_metainfo::TextEncoding::UTF8, Layout::new(piece_len, false));
            prop_assert_eq!(payload_sig(&infos), payload_sig_of_sizes(vec![size]));
        }

        #[test]
        fn equals_the_old_filter_computation(f in file_list()) {
            prop_assert_eq!(payload_sig(&f), old_filter_sig(&f));
        }

        #[test]
        fn is_order_independent(mut f in file_list(), seed in any::<u64>()) {
            let want = payload_sig(&f);
            // A deterministic shuffle.
            let n = f.len();
            for i in (1..n).rev() {
                let j = (seed.wrapping_mul(i as u64 + 1) >> 7) as usize % (i + 1);
                f.swap(i, j);
            }
            prop_assert_eq!(payload_sig(&f), want);
        }
    }
}
