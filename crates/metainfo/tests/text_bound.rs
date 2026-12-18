//! The legacy text a parse reads is bounded: a `name` is held to the name
//! limit in both its forms. Synthetic, generated inputs only.

use lodestar_bencode::{OwnedValue, to_vec};
use lodestar_metainfo::{Error, Info, Limits};
use proptest::prelude::*;

fn d(entries: Vec<(&str, OwnedValue)>) -> OwnedValue {
    OwnedValue::Dict(
        entries
            .into_iter()
            .map(|(k, v)| (k.as_bytes().to_vec(), v))
            .collect(),
    )
}

fn b(v: impl AsRef<[u8]>) -> OwnedValue {
    OwnedValue::Bytes(v.as_ref().to_vec())
}

fn single(name: &[u8], name_utf8: Option<&[u8]>) -> Vec<u8> {
    let mut e = vec![
        ("length", OwnedValue::Int(5)),
        ("name", b(name)),
        ("piece length", OwnedValue::Int(16_384)),
        ("pieces", b([0; 20])),
    ];
    if let Some(n) = name_utf8 {
        e.push(("name.utf-8", b(n)));
    }
    to_vec(&d(e))
}

proptest! {
    /// Either form of the name over the limit refuses the torrent, whichever
    /// one the parse would display.
    #[test]
    fn a_name_over_the_limit_is_refused_in_either_form(
        over in 1usize..64,
        fill in any::<u8>(),
        labelled_long in any::<bool>(),
    ) {
        let max = Limits::DEFAULT.max_name_bytes;
        let long = vec![fill; max + over];
        let short = b"Synthetic Short Name".to_vec();
        let raw = if labelled_long {
            single(&short, Some(&vec![b'a'; max + over]))
        } else {
            single(&long, Some(&short))
        };
        let refused = matches!(
            Info::parse(&raw),
            Err(Error::LimitExceeded { what: "name length", .. })
        );
        prop_assert!(refused);
        // At the limit, both forms are accepted.
        // (A plain name of placeholders, which a twin may stand beside.)
        let at = single(&vec![b'?'; max], Some(&vec![b'y'; max]));
        prop_assert!(Info::parse(&at).is_ok());
    }
}

/// Anything but a dictionary is refused as the wrong type before it's
/// decoded, however it would have decoded.
#[test]
fn a_top_level_value_that_isnt_a_dictionary_is_the_wrong_type() {
    for raw in [&b"le"[..], b"i1e", b"4:spam", b"l\xff\xff", b"x", b""] {
        assert!(
            matches!(Info::parse(raw), Err(Error::WrongType { .. })),
            "{raw:?}"
        );
        assert!(
            matches!(
                lodestar_metainfo::TorrentFile::parse(raw),
                Err(Error::WrongType { .. })
            ),
            "{raw:?}"
        );
    }
}
