//! Magnet links handed to download clients.
//!
//! A magnet comes from Lodestar's own index, but it can also come from a
//! user or a source plugin, so it's parsed as untrusted input. Two things
//! matter downstream:
//! - **No whitespace or control characters.** Several clients take a list
//!   of magnets separated by newlines (qBittorrent's `urls` field); one
//!   magnet with an embedded newline would smuggle in another URL.
//! - **A torrent ID** the client uses in its API afterwards: the v1
//!   info-hash in lowercase hex, or for a v2-only magnet the first 20 bytes
//!   of the v2 hash (qBittorrent's "torrent ID").

use std::fmt;

/// A checked magnet link.
#[derive(Clone, PartialEq, Eq)]
pub struct Magnet {
    uri: String,
    id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MagnetError {
    /// Not a `magnet:?` URI.
    NotMagnet,
    /// Longer than [`Magnet::MAX_LEN`].
    TooLong,
    /// Has whitespace, control or non-ASCII characters (they must be
    /// percent-encoded).
    BadCharacters,
    /// No `xt=urn:btih:` or `xt=urn:btmh:` with a valid hash.
    NoInfoHash,
}

impl fmt::Display for MagnetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            MagnetError::NotMagnet => "not a magnet link",
            MagnetError::TooLong => "the magnet link is too long",
            MagnetError::BadCharacters => "the magnet link has unencoded characters",
            MagnetError::NoInfoHash => "the magnet link has no valid info-hash",
        })
    }
}

impl std::error::Error for MagnetError {}

impl Magnet {
    /// The longest magnet accepted (trackers lists make them long, but not
    /// this long).
    pub const MAX_LEN: usize = 16 * 1024;

    pub fn parse(uri: &str) -> Result<Magnet, MagnetError> {
        if uri.len() > Self::MAX_LEN {
            return Err(MagnetError::TooLong);
        }
        let scheme = uri.get(..8).ok_or(MagnetError::NotMagnet)?;
        if !scheme.eq_ignore_ascii_case("magnet:?") {
            return Err(MagnetError::NotMagnet);
        }
        if !uri.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(MagnetError::BadCharacters);
        }
        let mut v1 = None;
        let mut v2 = None;
        for pair in uri[8..].split('&') {
            let Some((key, value)) = pair.split_once('=') else {
                continue;
            };
            // `xt`, or `xt.1`, `xt.2`… for several exact topics.
            let key = key.to_ascii_lowercase();
            if key != "xt" && !key.strip_prefix("xt.").is_some_and(|n| !n.is_empty()) {
                continue;
            }
            let value = percent_decode(value).ok_or(MagnetError::NoInfoHash)?;
            let lower = value.to_ascii_lowercase();
            if let Some(hash) = lower.strip_prefix("urn:btih:") {
                v1 = v1.or(btih(hash));
            } else if let Some(hash) = lower.strip_prefix("urn:btmh:") {
                v2 = v2.or(btmh(hash));
            }
        }
        let id = v1.or(v2).ok_or(MagnetError::NoInfoHash)?;
        Ok(Magnet {
            uri: uri.to_owned(),
            id,
        })
    }

    pub fn as_str(&self) -> &str {
        &self.uri
    }

    /// The torrent ID a client's API uses: 40 lowercase hex digits.
    pub fn torrent_id(&self) -> &str {
        &self.id
    }
}

impl fmt::Debug for Magnet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Magnet({})", self.id)
    }
}

/// The magnet link for an indexed torrent: every place Lodestar hands one
/// out (the detail view, export, the Torznab feed, a saved search's RSS
/// feed and "Send to client") builds it here, so they all agree.
///
/// - v1 or hybrid: `xt=urn:btih:<v1 hex>`, and a hybrid's v2 hash as a
///   second `xt=urn:btmh:1220<v2 hex>` when it's stored (BEP 52).
/// - v2-only: `xt=urn:btmh:1220<v2 hex>` alone. Its stored v1 slot holds
///   the truncated v2 hash, which no client can use as a v1 hash.
/// - v2-only with no v2 hash stored: `None`, since no link would resolve.
///
/// Then `&dn=` and the name cut to `max_name` bytes on a character
/// boundary and percent-encoded (everything but RFC 3986's unreserved
/// characters), so the link has no whitespace or control characters. No
/// trackers: none are stored for DHT finds.
pub fn link(
    v1: &[u8; 20],
    v2: Option<&[u8; 32]>,
    v2_only: bool,
    name: &str,
    max_name: usize,
) -> Option<String> {
    use fmt::Write;
    let mut out = String::from("magnet:?");
    match (v2_only, v2) {
        (true, None) => return None,
        (true, Some(v2)) => {
            out.push_str("xt=urn:btmh:1220");
            push_hex(&mut out, v2);
        }
        (false, v2) => {
            out.push_str("xt=urn:btih:");
            push_hex(&mut out, v1);
            if let Some(v2) = v2 {
                out.push_str("&xt=urn:btmh:1220");
                push_hex(&mut out, v2);
            }
        }
    }
    out.push_str("&dn=");
    let mut end = name.len().min(max_name);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    for b in name[..end].bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    Some(out)
}

fn push_hex(out: &mut String, bytes: &[u8]) {
    use fmt::Write;
    for b in bytes {
        let _ = write!(out, "{b:02x}");
    }
}

/// A v1 hash: 40 hex digits, or 32 base32 characters.
fn btih(hash: &str) -> Option<String> {
    match hash.len() {
        40 if hash.bytes().all(|b| b.is_ascii_hexdigit()) => Some(hash.to_owned()),
        32 => base32_to_hex(hash),
        _ => None,
    }
}

/// A v2 multihash: `1220` (SHA-256, 32 bytes) and 64 hex digits. The ID is
/// the first 20 bytes.
fn btmh(hash: &str) -> Option<String> {
    let digest = hash.strip_prefix("1220")?;
    (digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| digest[..40].to_owned())
}

fn base32_to_hex(s: &str) -> Option<String> {
    let mut bits: u64 = 0;
    let mut n = 0;
    let mut out = String::with_capacity(40);
    for c in s.bytes() {
        let v = match c {
            b'a'..=b'z' => c - b'a',
            b'2'..=b'7' => c - b'2' + 26,
            _ => return None,
        };
        bits = (bits << 5) | u64::from(v);
        n += 5;
        while n >= 4 {
            n -= 4;
            out.push(char::from_digit(((bits >> n) & 0xf) as u32, 16)?);
        }
    }
    (out.len() == 40).then_some(out)
}

fn percent_decode(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = s.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    const HEX: &str = "c9e15763f722f23e98a29decdfae341b98d53056";

    #[test]
    fn links_name_v1_hybrid_and_v2_only_torrents() {
        let (v1, v2) = ([0xab; 20], [0xcd; 32]);
        // v1 only: the long-standing shape, byte for byte.
        assert_eq!(
            link(&v1, None, false, "A&B é", usize::MAX).unwrap(),
            format!("magnet:?xt=urn:btih:{}&dn=A%26B%20%C3%A9", "ab".repeat(20))
        );
        // A hybrid names both hashes and is still known by its v1 hash.
        let hybrid = link(&v1, Some(&v2), false, "n", usize::MAX).unwrap();
        assert_eq!(
            hybrid,
            format!(
                "magnet:?xt=urn:btih:{}&xt=urn:btmh:1220{}&dn=n",
                "ab".repeat(20),
                "cd".repeat(32)
            )
        );
        assert_eq!(
            Magnet::parse(&hybrid).unwrap().torrent_id(),
            "ab".repeat(20)
        );
        // v2-only: the multihash alone, never the truncated hash as btih.
        let v2_only = link(&v1, Some(&v2), true, "n", usize::MAX).unwrap();
        assert_eq!(
            v2_only,
            format!("magnet:?xt=urn:btmh:1220{}&dn=n", "cd".repeat(32))
        );
        assert!(!v2_only.contains("btih"));
        assert_eq!(
            Magnet::parse(&v2_only).unwrap().torrent_id(),
            "cd".repeat(20)
        );
        // v2-only with no v2 hash stored: no link resolves.
        assert_eq!(link(&v1, None, true, "n", usize::MAX), None);
    }

    #[test]
    fn link_names_are_cut_on_a_character_and_encoded() {
        let l = link(&[1; 20], None, false, &"é".repeat(10), 5).unwrap();
        // Five bytes fit two two-byte characters.
        assert!(l.ends_with("&dn=%C3%A9%C3%A9"), "{l}");
        let l = link(&[1; 20], None, false, "a\nb\u{0}c d", usize::MAX).unwrap();
        assert!(l.ends_with("&dn=a%0Ab%00c%20d"), "{l}");
        assert!(Magnet::parse(&l).is_ok());
    }

    proptest! {
        #[test]
        fn every_link_parses(
            v1 in any::<[u8; 20]>(),
            v2 in proptest::option::of(any::<[u8; 32]>()),
            v2_only in any::<bool>(),
            name in ".{0,64}",
            cap in 0usize..80,
        ) {
            if let Some(l) = link(&v1, v2.as_ref(), v2_only, &name, cap) {
                let m = Magnet::parse(&l).unwrap();
                let want = if v2_only { &v2.unwrap()[..20] } else { &v1[..] };
                let hex: String = want.iter().map(|b| format!("{b:02x}")).collect();
                prop_assert_eq!(m.torrent_id(), hex.as_str());
            } else {
                prop_assert!(v2_only && v2.is_none());
            }
        }
    }

    #[test]
    fn parses_v1_hex_and_base32() {
        let m = Magnet::parse(&format!("magnet:?xt=urn:btih:{HEX}&dn=A+Name")).unwrap();
        assert_eq!(m.torrent_id(), HEX);
        let upper =
            Magnet::parse(&format!("MAGNET:?dn=x&XT=urn:BTIH:{}", HEX.to_uppercase())).unwrap();
        assert_eq!(upper.torrent_id(), HEX);
        // The same hash in base32.
        let b32 = Magnet::parse("magnet:?xt=urn:btih:ZHQVOY7XELZD5GFCTXWN7LRUDOMNKMCW").unwrap();
        assert_eq!(b32.torrent_id(), HEX);
        let encoded = Magnet::parse(&format!("magnet:?xt=urn%3Abtih%3A{HEX}")).unwrap();
        assert_eq!(encoded.torrent_id(), HEX);
        let numbered = Magnet::parse(&format!("magnet:?xt.1=urn:btih:{HEX}")).unwrap();
        assert_eq!(numbered.torrent_id(), HEX);
    }

    #[test]
    fn parses_v2_and_hybrid() {
        let v2 = "1220".to_owned() + &"ab".repeat(32);
        let m = Magnet::parse(&format!("magnet:?xt=urn:btmh:{v2}")).unwrap();
        assert_eq!(m.torrent_id(), "ab".repeat(20));
        let hybrid = Magnet::parse(&format!("magnet:?xt=urn:btmh:{v2}&xt=urn:btih:{HEX}")).unwrap();
        assert_eq!(hybrid.torrent_id(), HEX, "a hybrid is known by its v1 hash");
    }

    #[test]
    fn refuses_bad_magnets() {
        for (uri, want) in [
            ("", MagnetError::NotMagnet),
            ("http://x/", MagnetError::NotMagnet),
            ("magnet:", MagnetError::NotMagnet),
            ("magnet:?dn=x", MagnetError::NoInfoHash),
            ("magnet:?xt=urn:btih:abc", MagnetError::NoInfoHash),
            ("magnet:?xt=urn:sha1:abc", MagnetError::NoInfoHash),
            ("magnet:?xt=urn:btih:%zz", MagnetError::NoInfoHash),
        ] {
            assert_eq!(Magnet::parse(uri), Err(want), "{uri:?}");
        }
        let injected = format!("magnet:?xt=urn:btih:{HEX}\nhttp://evil.example/x.torrent");
        assert_eq!(Magnet::parse(&injected), Err(MagnetError::BadCharacters));
        let spaced = format!("magnet:?xt=urn:btih:{HEX}&dn=a name");
        assert_eq!(Magnet::parse(&spaced), Err(MagnetError::BadCharacters));
        let long = format!("magnet:?xt=urn:btih:{HEX}&tr={}", "a".repeat(20_000));
        assert_eq!(Magnet::parse(&long), Err(MagnetError::TooLong));
        assert_eq!(Magnet::parse("magnét:?xt"), Err(MagnetError::NotMagnet));
    }

    proptest! {
        #[test]
        fn never_panics_and_accepted_magnets_are_one_clean_line(s in "\\PC{0,200}") {
            if let Ok(m) = Magnet::parse(&s) {
                prop_assert!(m.as_str().bytes().all(|b| b.is_ascii_graphic()));
                prop_assert_eq!(m.torrent_id().len(), 40);
            }
        }

        #[test]
        fn any_hash_with_any_extra_params_parses(
            hash in "[0-9a-f]{40}",
            extra in "[a-zA-Z0-9.%=&+_-]{0,100}",
        ) {
            let m = Magnet::parse(&format!("magnet:?xt=urn:btih:{hash}&{extra}"));
            // An `extra` with its own xt can only add a second topic, and
            // the first valid v1 hash wins.
            if let Ok(m) = m {
                prop_assert_eq!(m.torrent_id(), hash.as_str());
            }
        }

        #[test]
        fn arbitrary_bytes_after_the_scheme(rest in proptest::collection::vec(any::<u8>(), 0..300)) {
            let s = format!("magnet:?{}", String::from_utf8_lossy(&rest));
            let _ = Magnet::parse(&s);
        }
    }
}
