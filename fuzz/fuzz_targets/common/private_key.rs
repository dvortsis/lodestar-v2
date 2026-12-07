//! Whether `serde_json::Value` would misread a JSON document because of
//! one of `serde_json`'s private marker keys (X-insights-source-names, the
//! `fuzz (tpdb)` finding; X-flake-normalize-tpdb).
//!
//! The fuzz crate builds `serde_json` with `raw_value` (`fuzz/Cargo.toml`).
//! With it, `Value` reads an object whose first key is the private token
//! `$serde_json::private::RawValue` as a raw value, not as an object, so a
//! differential check against `Value` disagrees with a plugin's parser
//! that reads it, correctly, as an ordinary key. A harness skips only its
//! comparison through `Value` for such a document.
//!
//! The walk follows `Value`'s own rule (serde_json 1.0.157, unchanged since 1.0.154,
//! `value/de.rs`: `visit_map` and `KeyClassifier`):
//! - only an object's **first** key counts; a later key is an ordinary
//!   map key to `Value`;
//! - it counts when its **decoded** text equals a token exactly, escaped
//!   or not: `"$serde_json::private::RawValue"` counts too (an
//!   escaped root key tripped the harness);
//! - `Number`'s token counts as well, in case `arbitrary_precision` is
//!   ever unified into the fuzz build.
//!
//! From 1.0.157, `RawValue`'s own validation refuses the same first key by
//! the same rule (decoded, first key only), so a `Box<RawValue>` read agrees.
//!
//! A first key found before `serde_json` fails on something later in the
//! document still counts: `Value` reads that key first, and fails on it
//! ("expected raw value") before it reaches the later error.

use std::cell::Cell;

use serde::de::{Deserializer, MapAccess, SeqAccess, Visitor};

/// `serde_json`'s private marker keys: `RawValue`'s and, under
/// `arbitrary_precision`, `Number`'s.
const TOKENS: [&str; 2] = [
    "$serde_json::private::RawValue",
    "$serde_json::private::Number",
];

/// Whether an object in `root` has a private token as its first key,
/// before the point where `serde_json` stops reading the document.
pub fn has_private_key(root: &[u8]) -> bool {
    let found = Cell::new(false);
    let mut de = serde_json::Deserializer::from_slice(root);
    // An error ends the walk; what it found before stands.
    let _ = de.deserialize_any(Walk(&found));
    found.get()
}

/// Visits one value, setting `found` on a private first key in it.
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
        let mut first = true;
        while let Some(token) = map.next_key_seed(Key)? {
            if first && token {
                self.0.set(true);
            }
            first = false;
            map.next_value_seed(Seed(self.0))?;
        }
        Ok(())
    }
}

/// A key: whether its decoded text is one of the [`TOKENS`].
struct Key;

impl<'de> serde::de::DeserializeSeed<'de> for Key {
    type Value = bool;

    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<bool, D::Error> {
        d.deserialize_str(Key)
    }
}

impl<'de> Visitor<'de> for Key {
    type Value = bool;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("an object key")
    }

    /// Borrowed or copied (escaped) alike, as `Value`'s classifier sees it.
    fn visit_str<E>(self, key: &str) -> Result<bool, E> {
        Ok(TOKENS.contains(&key))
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
