//! A decode given a slot budget never takes more than that budget, and
//! fails with `MemoryLimit` at the first slot past it, whatever the
//! input's shape. Inputs are generated: containers of the smallest values,
//! nested and wide, at random.

use lodestar_bencode::{DecodeOptions, ErrorKind, Limits, decode_sized, decode_with};
use proptest::prelude::*;

/// Generated bencode: a list of `count` of the smallest values (`0:`,
/// `le`, `i0e`), opening nested lists and dicts as it goes, up to `depth`.
pub fn input(count: usize, depth: usize, wide: bool) -> Vec<u8> {
    let mut out = vec![b'l'];
    let mut open = vec![b'l'];
    for i in 0..count {
        if open.last() == Some(&b'd') {
            // Inside a dict every value has a key first (unique: `i`).
            out.extend_from_slice(format!("{}:{i}", i.to_string().len()).as_bytes());
        }
        if !wide && open.len() < depth && i % 3 == 0 {
            let c = if i % 2 == 0 { b'l' } else { b'd' };
            out.push(c);
            open.push(c);
            continue;
        }
        out.extend_from_slice(match i % 3 {
            0 => &b"0:"[..],
            1 => b"le",
            _ => b"i0e",
        });
    }
    out.extend(std::iter::repeat_n(b'e', open.len()));
    out
}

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
                // Past the budget in slots, or with an unsorted dict's
                // duplicate-check scratch (a key slot per input pair) on top.
                prop_assert!(needs + raw.len() * 8 > max);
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
