//! The download clients' torrent lists (qBittorrent, Transmission and
//! Deluge JSON) never panic and never break their bounds, and every
//! listed torrent maps to a private find, with an exported `.torrent`.
//!
//! Input: one byte picks the client, two bytes (little-endian) give the
//! list's length, then the list, then the `.torrent` bytes every listed
//! torrent is given as its export. Keeping the two apart lets the fuzzer
//! build a list whose hash matches a real info dict, so the export branch
//! is reached.
#![no_main]

use libfuzzer_sys::fuzz_target;
use lodestar_metainfo::TorrentFile;
use lodestar_sources_plugins::clients::{
    ClientKind, MAX_LISTED, MAX_LISTED_NAME, MAX_SIZE, STRATEGY_EXPORT, parse_list, to_found,
};

fuzz_target!(|data: &[u8]| {
    let [pick, a, b, rest @ ..] = data else {
        return;
    };
    let split = usize::from(u16::from_le_bytes([*a, *b])).min(rest.len());
    let (body, export) = rest.split_at(split);
    let kind = match *pick % 3 {
        0 => ClientKind::QBittorrent,
        1 => ClientKind::Transmission,
        _ => ClientKind::Deluge,
    };
    let Ok(list) = parse_list(kind, body) else {
        return;
    };
    assert!(list.torrents.len() <= MAX_LISTED);
    for (n, t) in list.torrents.iter().enumerate() {
        assert!(t.hash.len() == 40);
        assert!(t.hash.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
        assert!(list.torrents[..n].iter().all(|u| u.hash != t.hash));
        if let Some(name) = &t.name {
            assert!(!name.is_empty() && name.len() <= MAX_LISTED_NAME);
            assert!(!name.chars().any(char::is_control));
        }
        assert!(t.size.is_none_or(|s| s > 0));
        let parses = lodestar_sources::parse::Parses::main(16 << 20);
        let f = to_found(t, Some(export), &parses).expect("a listed hash is a key");
        assert!(f.private_source && f.peers.is_empty() && !f.interest);
        // The export's claims are used only when its info dict hashes to
        // the listed key.
        if f.strategy == STRATEGY_EXPORT {
            let file = TorrentFile::parse(export).expect("an export that was used parses");
            assert_eq!(file.info.primary_hash().to_string(), t.hash);
        }
        let c = f.claims.as_deref();
        assert!(c.and_then(|c| c.size).is_none_or(|s| (1..=MAX_SIZE).contains(&s)));
        assert!(c.is_none_or(|c| c.trackers.is_empty()));
        let p = f.provenance.as_deref().expect("provenance");
        assert!(p.external_ref.is_none());
    }
});
