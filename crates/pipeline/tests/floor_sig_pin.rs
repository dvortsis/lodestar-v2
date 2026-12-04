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
