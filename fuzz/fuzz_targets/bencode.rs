//! Lenient and strict decoding never panic; strict success means the input
//! was canonical; lenient success re-encodes to a stable canonical form.
//! A decode given a slot budget takes at most that budget, and decodes
//! exactly what an unbudgeted one does whenever that fits it.
#![no_main]

use lodestar_bencode::{
    DecodeOptions, ErrorKind, decode, decode_prefix, decode_sized, decode_strict, to_vec,
};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(v) = decode_strict(data) {
        assert_eq!(to_vec(&v), data, "strict decode accepted non-canonical input");
    }
    if let Ok(v) = decode(data) {
        let canonical = to_vec(&v);
        let again = decode_strict(&canonical).expect("canonical re-encoding must decode strictly");
        assert_eq!(again.to_owned_value(), v.to_owned_value());
    }
    if let Ok((_, used)) = decode_prefix(data, &Default::default()) {
        assert!(used <= data.len());
    }
    let max = data.len().saturating_mul(4);
    let budgeted = decode_sized(data, &DecodeOptions::lenient().with_max_bytes(max));
    match (decode_sized(data, &DecodeOptions::lenient()), budgeted) {
        (Ok((v, n)), Ok((b, m))) => {
            assert!(m <= max && m == n, "took {m} of {max}");
            assert_eq!(to_vec(&v), to_vec(&b));
        }
        // Past the budget in slots, or with an unsorted dict's duplicate-key
        // scratch (a key slot per input pair, at most 8 bytes an input
        // byte) on top.
        (Ok((_, n)), Err(e)) => {
            assert!(e.kind == ErrorKind::MemoryLimit && n + data.len() * 8 > max)
        }
        (Err(_), _) => {}
    }
});
