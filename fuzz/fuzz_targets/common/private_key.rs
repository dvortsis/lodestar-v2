//! Whether a JSON document uses one of `serde_json`'s private marker keys
//! as an object key (X-insights-source-names, the `fuzz (tpdb)` finding).
//!
//! The fuzz crate builds `serde_json` with `raw_value` (`fuzz/Cargo.toml`).
//! With it, `serde_json::Value` reads an object whose key is the private
//! token `$serde_json::private::RawValue` as a raw value, not as an
//! object, so a differential check against `Value` disagrees with a
//! plugin's parser that reads it, correctly, as an ordinary key. A
//! harness skips only its comparison through `Value` for such a document.
//!
//! Only a key written without escapes counts, because `serde_json`
//! matches the token on the key's raw text: `"\u0024serde_json::…"` is an
//! ordinary key to it, so a harness still compares that document
//! (`fuzz/seeds/tpdb/private_raw_value_key_escaped.json` is the evidence:
//! it never tripped the old harness). The walk reads keys through
//! `deserialize_any`, which `serde_json` never treats specially, and a key
//! counts only when it's handed over borrowed: unchanged from the input.

use std::cell::Cell;

use serde::de::{Deserializer, MapAccess, SeqAccess, Visitor};

/// The prefix of every `serde_json` private marker key (`RawValue`'s and,
/// under `arbitrary_precision`, `Number`'s).
const PRIVATE: &str = "$serde_json::private::";

/// Whether `root` has an object key starting [`PRIVATE`] anywhere before
/// the point where `serde_json` stops reading it. A key found counts even
/// when the document fails later (a number out of range further on, say):
/// `serde_json::Value` still reads that key as a raw value first, and
/// fails with "expected raw value" (X-flake-normalize-tpdb, the
/// `fuzz (shard 3)` finding). Before, a later error threw the key away.
pub fn has_private_key(root: &[u8]) -> bool {
    let found = Cell::new(false);
    let mut de = serde_json::Deserializer::from_slice(root);
    // An error ends the walk; what it found before stands.
    let _ = de.deserialize_any(Walk(&found));
    found.get()
}

/// Visits one value, setting `found` on a private key in it.
struct Walk<'a>(&'a Cell<bool>);

impl<'de> Visitor<'de> for Walk<'_> {
    type Value = ();

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("any JSON value")
    }

    fn visit_bool<E>(self, _: bool) -> Result<(), E> {
        Ok(())
    }
    fn visit_i64<E>(self, _: i64) -> Result<(), E> {
        Ok(())
    }
    fn visit_u64<E>(self, _: u64) -> Result<(), E> {
        Ok(())
    }
    fn visit_f64<E>(self, _: f64) -> Result<(), E> {
        Ok(())
    }
    fn visit_str<E>(self, _: &str) -> Result<(), E> {
        Ok(())
    }
    fn visit_unit<E>(self) -> Result<(), E> {
        Ok(())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        while seq.next_element_seed(Seed(self.0))?.is_some() {}
        Ok(())
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        while map.next_key_seed(Key(self.0))?.is_some() {
            map.next_value_seed(Seed(self.0))?;
        }
        Ok(())
    }
}

/// A key: sets `found` when it's written without escapes and starts
/// [`PRIVATE`].
struct Key<'a>(&'a Cell<bool>);

impl<'de> serde::de::DeserializeSeed<'de> for Key<'_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_str(self)
    }
}

impl<'de> Visitor<'de> for Key<'_> {
    type Value = ();

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("an object key")
    }

    /// Borrowed: the key's own bytes, with no escape in them.
    fn visit_borrowed_str<E>(self, key: &'de str) -> Result<(), E> {
        if key.starts_with(PRIVATE) {
            self.0.set(true);
        }
        Ok(())
    }

    /// Copied: it had an escape, so it isn't `serde_json`'s token.
    fn visit_str<E>(self, _: &str) -> Result<(), E> {
        Ok(())
    }
}

/// [`Walk`] as a seed, for elements and values.
struct Seed<'a>(&'a Cell<bool>);

impl<'de> serde::de::DeserializeSeed<'de> for Seed<'_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_any(Walk(self.0))
    }
}
