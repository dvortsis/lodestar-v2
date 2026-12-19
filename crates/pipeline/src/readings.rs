//! A torrent's other readings, judged beside its kept text
//! ([`lodestar_filter::readings`]).

pub use lodestar_filter::readings::{CANDIDATES, Other, VIEW_MEMORY};

/// A torrent whose legacy encoding is GBK (its one file's path is GBK),
/// named `Café` in UTF-8, and a word only a reading of its name holds:
/// the name's UTF-8 bytes read in GBK, less `Caf`. Returns the info
/// dict's bytes, its parse and the word.
#[cfg(test)]
pub(crate) fn legacy_torrent() -> (Vec<u8>, lodestar_metainfo::Info, String) {
    use lodestar_bencode::{OwnedValue, to_vec};
    let gbk = lodestar_metainfo::TextEncoding::for_label(b"gbk").unwrap();
    let name = "Caf\u{e9}";
    let read = gbk.decode(name.as_bytes()).into_owned();
    let word = read.trim_start_matches("Caf").to_owned();
    let dict = |entries: Vec<(&str, OwnedValue)>| {
        OwnedValue::Dict(
            entries
                .into_iter()
                .map(|(k, v)| (k.as_bytes().to_vec(), v))
                .collect(),
        )
    };
    let file = dict(vec![
        ("length", OwnedValue::Int(900 << 20)),
        (
            "path",
            OwnedValue::List(vec![OwnedValue::Bytes(
                gbk.encode_exact("第一集.mp4").unwrap(),
            )]),
        ),
    ]);
    let raw = to_vec(&dict(vec![
        ("files", OwnedValue::List(vec![file])),
        ("name", OwnedValue::Bytes(name.as_bytes().to_vec())),
        ("piece length", OwnedValue::Int(1 << 20)),
        ("pieces", OwnedValue::Bytes(vec![0; 20 * 900])),
    ]));
    let info = lodestar_metainfo::Info::parse(&raw).unwrap();
    assert_eq!(info.legacy_encoding, gbk);
    assert_eq!(info.name.decode(), name);
    assert!(!name.contains(word.as_str()));
    (raw, info, word)
}
