//! The store keeps its own copy of CS-8a's specificity rule
//! (`crates/store/src/hold_sig.rs`), since it can't call the filter's
//! (`crates/filter/src/payload.rs`; the filter depends on the store).
//! These tests hold the two equal: a change to either copy fails here.

use lodestar_classify::FileInfo;
use proptest::prelude::*;

/// The filter's key for these files, if CS-8a would use one.
fn filter_key(files: &[FileInfo]) -> Option<u64> {
    lodestar_filter::payload_sig(files)
        .filter(|s| s.specific)
        .map(|s| s.sig)
}

/// The store's key for the same files.
fn store_key(files: &[FileInfo]) -> Option<u64> {
    lodestar_store::hold_sig::specific_sig(
        files
            .iter()
            .filter(|f| !f.padding)
            .map(|f| f.size)
            .collect(),
    )
}

fn files(sizes: &[(u64, bool)]) -> Vec<FileInfo> {
    sizes
        .iter()
        .enumerate()
        .map(|(i, &(size, padding))| FileInfo {
            padding,
            ..FileInfo::new(vec![format!("f{i}")], size)
        })
        .collect()
}

#[test]
fn the_two_copies_agree_at_each_threshold() {
    const KIB64: u64 = 64 << 10;
    const MB50: u64 = 50 << 20;
    let cases: &[&[(u64, bool)]] = &[
        &[],
        &[(0, false)],
        &[(MB50, true)],
        &[(MB50 - 1, false)],
        &[(MB50, false)],
        &[(MB50 - 1, false), (1, false)],
        &[(MB50 - 1, false), (1, true)],
        &[(KIB64 + 1, false)],
        &[(KIB64 + 1, false), (KIB64 + 2, false)],
        &[(KIB64 + 1, false), (KIB64 + 2, true)],
        &[(KIB64, false), (KIB64 * 2, false)],
        &[(KIB64 - 1, false), (KIB64 + 3, false)],
        &[(u64::MAX, false), (u64::MAX, false)],
    ];
    for c in cases {
        let f = files(c);
        assert_eq!(store_key(&f), filter_key(&f), "{c:?}");
    }
}

proptest! {
    #[test]
    fn the_two_copies_agree(
        sizes in prop::collection::vec(
            (prop_oneof![
                0u64..(256 << 10),
                (1u64..4).prop_map(|k| k * (64 << 10)),
                (40u64 << 20)..(60u64 << 20),
                any::<u64>(),
            ], any::<bool>()),
            0..12,
        )
    ) {
        let f = files(&sizes);
        prop_assert_eq!(store_key(&f), filter_key(&f));
    }
}

/// A metainfo file at `path`, flagged by BEP 47's attribute when `flag`.
fn mfile(path: &str, size: u64, flag: bool) -> lodestar_metainfo::File {
    lodestar_metainfo::File {
        path: path.split('/').map(|s| s.as_bytes().to_vec()).collect(),
        size,
        attrs: if flag {
            lodestar_metainfo::FileAttrs::PADDING
        } else {
            lodestar_metainfo::FileAttrs::empty()
        },
        symlink_target: None,
        pieces_root: None,
        hashes: lodestar_metainfo::FileHashes::default(),
    }
}

/// Arbitrary parsed lists: any name, size and flag, any piece length.
fn arbitrary_list() -> impl Strategy<Value = (Vec<lodestar_metainfo::File>, u64)> {
    (
        prop::collection::vec(
            (
                prop_oneof![
                    Just(".pad/1"),
                    Just(".pad/x"),
                    Just("dir/a.bin"),
                    Just("_____padding_file_0_")
                ],
                prop_oneof![0u64..(1 << 17), (40u64 << 20)..(60u64 << 20)],
                any::<bool>(),
            ),
            0..10,
        ),
        prop_oneof![
            (14u32..20).prop_map(|k| 1u64 << k),
            Just(1u64 << 29),
            1u64..(1 << 20)
        ],
    )
        .prop_map(|(files, piece_len)| {
            let files = files.into_iter().map(|(p, s, f)| mfile(p, s, f)).collect();
            (files, piece_len)
        })
}

/// Lists laid out to piece boundaries, with flagged files of varied names
/// and sizes.
fn aligned_list() -> impl Strategy<Value = (Vec<lodestar_metainfo::File>, u64)> {
    (
        14u32..=22,
        prop::collection::vec(
            (
                prop_oneof![0u64..(1 << 16), (40u64 << 20)..(60u64 << 20)],
                0u8..4,
            ),
            1..8,
        ),
    )
        .prop_map(|(k, entries)| {
            let piece_len = 1u64 << k;
            let mut files = Vec::new();
            let mut end = 0u64;
            for (i, (size, after)) in entries.into_iter().enumerate() {
                files.push(mfile(&format!("dir/f{i}.bin"), size, false));
                end += size;
                let pad = (piece_len - end % piece_len) % piece_len;
                let next = match after {
                    0 | 1 if pad > 0 => Some(mfile(&format!(".pad/{pad}"), pad, true)),
                    2 => Some(mfile(&format!("dir/g{i}.bin"), pad.max(1), true)),
                    3 => Some(mfile(".pad/1", pad + 1, true)),
                    _ => None,
                };
                if let Some(f) = next {
                    end += f.size;
                    files.push(f);
                }
            }
            (files, piece_len)
        })
}

proptest! {
    /// From a parsed file list and its piece length, the store's key and
    /// the filter's read the same files as padding.
    #[test]
    fn the_two_copies_agree_on_parsed_lists(
        (files, piece_len) in prop_oneof![arbitrary_list(), aligned_list()],
        pure_v2 in any::<bool>(),
    ) {
        let layout = lodestar_classify::payload::Layout::new(piece_len, pure_v2);
        let infos = lodestar_classify::file_infos(&files, lodestar_metainfo::TextEncoding::UTF8, layout);
        prop_assert_eq!(
            lodestar_store::hold_sig::of_files(&files, layout).map(|p| p.sig),
            filter_key(&infos)
        );
    }

}
