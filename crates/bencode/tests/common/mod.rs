//! Generated bencode for the budget tests.
#![allow(dead_code)]

/// A list of `count` values (`0:`, `le`, `i0e`), opening nested lists and
/// dicts as it goes, up to `depth`.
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

/// A seeded pseudo-random stream: the same shapes every run.
pub struct Seeded(pub u64);

impl Seeded {
    pub fn next(&mut self, below: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % below
    }
}
