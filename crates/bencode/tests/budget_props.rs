//! A decode given a slot budget never takes more than that budget, and
//! fails with `MemoryLimit` at the first slot past it, whatever the
//! input's shape. Inputs are generated: containers of the smallest values,
//! nested and wide, at random.

use lodestar_bencode::{DecodeOptions, ErrorKind, Limits, decode_sized, decode_with};
use proptest::prelude::*;

mod common;
use common::input;

const LIMITS: Limits = Limits {
    max_depth: 64,
    max_items: 10_000_000,
};

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    #[test]
    fn a_decode_takes_at_most_its_budget(
        count in 1usize..50_000,
        depth in 1usize..32,
        wide in any::<bool>(),
        per_byte in 1usize..40,
    ) {
        let raw = input(count, depth, wide);
        let opts = DecodeOptions::lenient().with_limits(LIMITS);
        let (_, needs) = decode_sized(&raw, &opts).unwrap();
        let max = raw.len() * per_byte;
        match decode_sized(&raw, &opts.with_max_bytes(max)) {
            Ok((_, took)) => {
                prop_assert!(took <= max);
                prop_assert_eq!(took, needs);
            }
            Err(e) => {
                prop_assert_eq!(e.kind, ErrorKind::MemoryLimit);
                prop_assert!(needs > max);
            }
        }
    }
}

#[test]
fn the_budget_is_exact_and_changes_nothing_under_it() {
    let raw = input(40_000, 12, false);
    let opts = DecodeOptions::lenient().with_limits(LIMITS);
    let (unbounded, n) = decode_sized(&raw, &opts).unwrap();
    let at = decode_with(&raw, &opts.with_max_bytes(n)).unwrap();
    assert_eq!(
        lodestar_bencode::to_vec(&unbounded),
        lodestar_bencode::to_vec(&at)
    );
    assert_eq!(
        decode_with(&raw, &opts.with_max_bytes(n - 1))
            .unwrap_err()
            .kind,
        ErrorKind::MemoryLimit
    );
}

/// An unsorted dict's duplicate-key check holds its keys' scratch for a
/// moment, and that counts: it needs more than the same dict sorted.
#[test]
fn a_duplicate_key_check_counts_toward_the_budget() {
    let opts = DecodeOptions::lenient().with_limits(LIMITS);
    let sorted = b"d1:a1:x1:b1:y1:c1:ze";
    let unsorted = b"d1:c1:z1:b1:y1:a1:xe";
    let (_, plain) = decode_sized(sorted, &opts).unwrap();
    let (_, checked) = decode_sized(unsorted, &opts).unwrap();
    assert!(checked > plain, "{checked} vs {plain}");
    assert_eq!(
        decode_with(unsorted, &opts.with_max_bytes(checked - 1))
            .unwrap_err()
            .kind,
        ErrorKind::MemoryLimit
    );
    assert!(decode_with(sorted, &opts.with_max_bytes(plain)).is_ok());
}
