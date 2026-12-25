//! The sessions that signed out before they expired, saved in `auth.json`.
//!
//! Each is a hash of the session's nonce, which names one sign-in and
//! stays the same when it's renewed, and when the last cookie under it
//! expires. The nonce itself isn't kept.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// The most sessions held at once (about 200 kB of `auth.json`). Adding
/// one takes a sign-in, so only someone with the password can fill it.
pub(super) const MAX: usize = 4_096;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub(super) struct SignedOut(BTreeMap<String, u64>);

impl SignedOut {
    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(super) fn holds(&self, nonce: &str) -> bool {
        !self.0.is_empty() && self.0.contains_key(&name(nonce))
    }

    /// Adds the session `nonce` names, whose last cookie expires at `ends`
    /// (Unix seconds). A full list first drops those that ended by `now`:
    /// no sooner, so a clock that was wrong for a while costs nothing.
    /// `false`, and nothing is added, when it's still full.
    #[must_use]
    pub(super) fn add(&mut self, nonce: &str, ends: u64, now: u64) -> bool {
        if self.0.len() >= MAX {
            self.0.retain(|_, ends| *ends > now);
        }
        if self.0.len() >= MAX {
            return false;
        }
        self.0.insert(name(nonce), ends);
        true
    }
}

/// What a session is saved as: 128 bits of a hash of its nonce, in hex.
fn name(nonce: &str) -> String {
    let mut h = Sha256::new();
    h.update(b"lodestar-signed-out-v1|");
    h.update(nonce.as_bytes());
    super::hex(&h.finalize()[..16])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn holds_what_was_added() {
        let mut list = SignedOut::default();
        assert!(list.is_empty() && !list.holds("a"));
        assert!(list.add("a", 100, 10) && list.add("b", 50, 10));
        assert!(list.holds("a") && list.holds("b") && !list.holds("c"));
        // With room left, a clock far ahead drops nothing.
        assert!(list.add("c", 200, u64::MAX));
        assert!(list.holds("a") && list.holds("b") && list.holds("c"));
    }

    #[test]
    fn takes_no_more_than_its_bound() {
        let mut list = SignedOut::default();
        for i in 0..MAX {
            assert!(list.add(&i.to_string(), 100, 0), "{i}");
        }
        assert!(!list.add("more", 100, 99) && !list.holds("more"));
        assert!(list.holds("0"));
        // Room again once the others have ended.
        assert!(list.add("more", 200, 100) && list.holds("more") && !list.holds("0"));
    }

    #[test]
    fn saves_a_hash_and_an_end_and_reads_them_back() {
        let mut list = SignedOut::default();
        assert!(list.add("65f0-secret", 1_900_000_000, 0));
        let text = serde_json::to_string(&list).unwrap();
        assert!(
            !text.contains("secret") && !text.contains("65f0-"),
            "{text}"
        );
        assert_eq!(text.len(), 32 + 2 + 1 + 10 + 2, "{text}");
        assert_eq!(serde_json::from_str::<SignedOut>(&text).unwrap(), list);
    }
}
