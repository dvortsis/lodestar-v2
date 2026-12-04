//! Lenient and strict decoding never panic; strict success means the input
//! was canonical; lenient success re-encodes to a stable canonical form.
//! A decode given a memory budget holds at most that budget, and decodes
//! exactly what an unbudgeted one does whenever its high-water mark fits.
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
        (Ok((_, n)), Err(e)) => assert!(e.kind == ErrorKind::MemoryLimit && n > max),
        (Err(_), _) => {}
    }
});
