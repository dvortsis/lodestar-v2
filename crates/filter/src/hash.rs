//! Hashed terms (§20.4, §20.5.1). Core term lists and the core's
//! fixtures exist only as hashes of normalized tokens, so no indicative
//! text is in the repository or the binary, and matching runs on hashes.
//!
//! The hash is FNV-1a over a domain prefix and the token, finished with
//! the MurmurHash3 64-bit mixer: stable forever (stored fixtures and
//! shipped lists depend on it), and fast enough to hash every token of a
//! torrent within the per-torrent budget. It hides text from casual
//! reading, not from a dictionary attack, which no unsalted hash can.

use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasher, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};

const DOMAIN: &[u8] = b"lodestar/term/v1\0";

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

/// FNV-1a one byte at a time, from [`fnv_start`]; [`fmix64`] finishes
/// it. The result equals [`term_hash`] of the same bytes.
pub(crate) fn fnv_byte(h: u64, b: u8) -> u64 {
    (h ^ b as u64).wrapping_mul(FNV_PRIME)
}

pub(crate) fn fnv_start() -> u64 {
    PREFIXED
}

const fn fnv(mut h: u64, bytes: &[u8]) -> u64 {
    let mut i = 0;
    while i < bytes.len() {
        h ^= bytes[i] as u64;
        h = h.wrapping_mul(FNV_PRIME);
        i += 1;
    }
    h
}

/// The state after the domain prefix, computed once.
const PREFIXED: u64 = fnv(FNV_OFFSET, DOMAIN);

/// The hash of one normalized token.
pub fn term_hash(token: &str) -> u64 {
    fmix64(fnv(PREFIXED, token.as_bytes()))
}

pub(crate) fn fmix64(mut h: u64) -> u64 {
    h ^= h >> 33;
    h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
    h ^= h >> 33;
    h = h.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    h ^ (h >> 33)
}

/// The filter's tables keyed by term hashes. Each table is keyed per
/// process: two 64-bit keys, from keys drawn once per process and a count
/// of tables built on the thread, mix each hash with a folded 128-bit
/// multiply. Nothing the filter decides reads a table's order.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Seeded {
    k0: u64,
    k1: u64,
}

/// The process's keys: from the system's randomness, or where that can't
/// answer, from the clock and an address, so judging goes on either way.
fn process_keys() -> (u64, u64) {
    static KEYS: std::sync::LazyLock<(u64, u64)> = std::sync::LazyLock::new(|| {
        let mut key = [0u8; 16];
        if getrandom::fill(&mut key).is_err() {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos() as u64);
            let here = &key as *const _ as u64;
            // Std's own keys where they can be had; never a stop.
            let std_keys =
                std::panic::catch_unwind(|| std::hash::RandomState::new().hash_one((nanos, here)))
                    .unwrap_or(0);
            key[..8].copy_from_slice(&fmix64(nanos ^ std_keys).to_le_bytes());
            key[8..].copy_from_slice(&fmix64(here ^ nanos.rotate_left(32)).to_le_bytes());
        }
        let half = |b: &[u8]| u64::from_le_bytes(b.try_into().unwrap_or_default());
        (half(&key[..8]), half(&key[8..]))
    });
    *KEYS
}

impl Default for Seeded {
    fn default() -> Seeded {
        // Counted per thread, each thread starting at its own place.
        static THREADS: AtomicU64 = AtomicU64::new(0);
        thread_local! {
            static BUILT: std::cell::Cell<u64> = std::cell::Cell::new(
                THREADS.fetch_add(1, Ordering::Relaxed) << 40,
            );
        }
        let n = BUILT.with(|b| {
            let n = b.get();
            b.set(n.wrapping_add(1));
            n
        });
        let (a, b) = process_keys();
        Seeded {
            k0: a ^ fmix64(n),
            // Odd, so the multiply loses no bits.
            k1: (b ^ fmix64(!n)) | 1,
        }
    }
}

impl BuildHasher for Seeded {
    type Hasher = SeededHasher;

    fn build_hasher(&self) -> SeededHasher {
        SeededHasher { keys: *self, h: 0 }
    }
}

/// [`Seeded`]'s hasher: a term hash in, mixed with the table's keys.
#[derive(Debug, Clone, Copy)]
pub(crate) struct SeededHasher {
    keys: Seeded,
    h: u64,
}

fn fold(a: u64, b: u64) -> u64 {
    let p = u128::from(a) * u128::from(b);
    (p as u64) ^ ((p >> 64) as u64)
}

impl Hasher for SeededHasher {
    fn finish(&self) -> u64 {
        self.h
    }

    fn write(&mut self, bytes: &[u8]) {
        self.write_u64(bytes.len() as u64);
        for chunk in bytes.chunks(8) {
            let mut word = [0u8; 8];
            word[..chunk.len()].copy_from_slice(chunk);
            self.write_u64(u64::from_le_bytes(word));
        }
    }

    fn write_u64(&mut self, n: u64) {
        self.h = fold(self.h ^ n ^ self.keys.k0, self.keys.k1);
    }
}

pub(crate) type IdMap<V> = HashMap<u64, V, Seeded>;
pub(crate) type IdSet = HashSet<u64, Seeded>;

/// A set of hashed terms.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TermSet(IdSet);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TermSetError {
    pub line: usize,
}

impl std::fmt::Display for TermSetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "term list line {}: expected 16 hex digits", self.line)
    }
}

impl std::error::Error for TermSetError {}

impl TermSet {
    /// Reads a list of 16-hex-digit hashes, one per line. Blank lines
    /// and `#` comments are skipped.
    pub fn parse(text: &str) -> Result<TermSet, TermSetError> {
        let mut set = IdSet::default();
        for (i, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let ok = line.len() == 16 && line.bytes().all(|b| b.is_ascii_hexdigit());
            let h = u64::from_str_radix(line, 16)
                .ok()
                .filter(|_| ok)
                .ok_or(TermSetError { line: i + 1 })?;
            set.insert(h);
        }
        Ok(TermSet(set))
    }

    /// A set from plain terms, hashed. For words that aren't indicative
    /// (age markers, rating systems, context words).
    pub fn of(terms: &[&str]) -> TermSet {
        TermSet(terms.iter().map(|t| term_hash(t)).collect())
    }

    pub fn contains(&self, hash: u64) -> bool {
        self.0.contains(&hash)
    }

    pub fn insert(&mut self, hash: u64) -> bool {
        self.0.insert(hash)
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = u64> + '_ {
        self.0.iter().copied()
    }

    /// The list format [`TermSet::parse`] reads, sorted.
    pub fn to_list(&self) -> String {
        let mut v: Vec<u64> = self.0.iter().copied().collect();
        v.sort_unstable();
        v.iter().map(|h| format!("{h:016x}\n")).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stable() {
        // Shipped lists and stored fixtures depend on these values.
        assert_eq!(term_hash("hello"), 0xa321_5c23_e27c_fd68);
        assert_ne!(term_hash("hello"), term_hash("hellp"));
        assert_ne!(term_hash(""), term_hash("\0"));
    }

    #[test]
    fn table_seeds_differ_per_hasher_build() {
        let (a, b) = (Seeded::default(), Seeded::default());
        assert_ne!(
            a.hash_one(term_hash("hello")),
            b.hash_one(term_hash("hello"))
        );
        assert_eq!(a.hash_one(7u64), a.clone().hash_one(7u64));
    }

    #[test]
    fn lists() {
        let set = TermSet::of(&["a", "b"]);
        assert_eq!(TermSet::parse(&set.to_list()).unwrap(), set);
        assert!(TermSet::parse("# c\n\n").unwrap().is_empty());
        for bad in ["xyz", "123", "0123456789abcdefg", "+123456789abcdef"] {
            assert_eq!(TermSet::parse(bad), Err(TermSetError { line: 1 }));
        }
    }
}
