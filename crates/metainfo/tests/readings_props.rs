//! Every text field of a torrent the parse accepts, plain and `.utf-8`
//! alike, reads as UTF-8 and in the torrent's legacy encoding only as the
//! torrent's view (`Info::other_readings`) and its kept text hold.
//! Synthetic, generated inputs only.

use lodestar_bencode::{OwnedValue, to_vec};
use lodestar_metainfo::{Info, TextEncoding};
use proptest::prelude::*;
use unicode_normalization::UnicodeNormalization;

fn d(entries: Vec<(&str, OwnedValue)>) -> OwnedValue {
    OwnedValue::Dict(
        entries
            .into_iter()
            .map(|(k, v)| (k.as_bytes().to_vec(), v))
            .collect(),
    )
}

fn b(s: impl AsRef<[u8]>) -> OwnedValue {
    OwnedValue::Bytes(s.as_ref().to_vec())
}

const TEXTS: &[&str] = &[
    "第一集 高清中文字幕",
    "日本語のファイル名",
    "電視劇合集",
    "한국어 자막",
    "Sample.mkv",
    "Ünïcödé façade",
    "Việt Nam",
    "ガイド",
    "Ελληνικά",
];

const LEGACY: [&str; 5] = ["gbk", "shift_jis", "euc-kr", "big5", "windows-1258"];

/// How a field's plain bytes are written, and what twin it has.
#[derive(Debug, Clone)]
struct FieldSpec {
    text: usize,
    /// Plain bytes in the legacy encoding, else UTF-8.
    legacy: bool,
    /// Plain bytes decomposed (NFD) first.
    nfd: bool,
    /// 0: no twin; 1: the text; 2: its NFC form; 3: placeholders; 4:
    /// another text.
    twin: u8,
    other: usize,
}

fn spec() -> impl Strategy<Value = FieldSpec> {
    (
        0..TEXTS.len(),
        any::<bool>(),
        any::<bool>(),
        0u8..5,
        0..TEXTS.len(),
    )
        .prop_map(|(text, legacy, nfd, twin, other)| FieldSpec {
            text,
            legacy,
            nfd,
            twin,
            other,
        })
}

/// The plain bytes and the twin's, or `None` where the legacy encoding
/// can't write the text.
fn field(e: TextEncoding, s: &FieldSpec) -> Option<(Vec<u8>, Option<Vec<u8>>)> {
    let text: String = if s.nfd {
        TEXTS[s.text].nfd().collect()
    } else {
        TEXTS[s.text].to_owned()
    };
    let plain = if s.legacy {
        e.encode_exact(&text)?
    } else {
        text.clone().into_bytes()
    };
    let twin = match s.twin {
        0 => None,
        1 => Some(text.into_bytes()),
        2 => Some(text.nfc().collect::<String>().into_bytes()),
        3 => Some(
            text.chars()
                .map(|c| if c.is_ascii() { c } else { '?' })
                .collect::<String>()
                .into_bytes(),
        ),
        _ => Some(TEXTS[s.other].as_bytes().to_vec()),
    };
    // Placeholders stand in the plain field, the text in the twin.
    Some(match (s.twin, twin) {
        (3, Some(marks)) => (marks, Some(TEXTS[s.text].as_bytes().to_vec())),
        (_, twin) => (plain, twin),
    })
}

/// Whether `reading`, a reading of a field's bytes, is the kept text, in
/// the field's view, or only placeholders and the kept text's ASCII. In a
/// torrent with no legacy encoding (`utf8_only`), text canonically
/// equivalent to the kept text reads as it.
fn shown(reading: &str, kept: &str, view: &str, utf8_only: bool) -> bool {
    if utf8_only && reading.nfc().eq(kept.nfc()) {
        return true;
    }
    let marks_only = reading.chars().all(|c| c.is_ascii() || c == '\u{fffd}')
        && reading
            .chars()
            .filter(|c| c.is_ascii() && *c != '?')
            .eq(kept.chars().filter(|c| c.is_ascii() && *c != '?'));
    reading == kept || view.contains(reading) || marks_only
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(8192))]

    #[test]
    fn every_reading_of_an_accepted_field_is_in_the_view(
        e in 0..LEGACY.len(),
        name in spec(),
        paths in prop::collection::vec(spec(), 1..4),
        filler in 0..TEXTS.len(),
    ) {
        let legacy = TextEncoding::for_label(LEGACY[e].as_bytes()).unwrap();
        let Some((name_raw, name_twin)) = field(legacy, &name) else {
            return Ok(());
        };
        let mut fields = Vec::new();
        for p in &paths {
            let Some(f) = field(legacy, p) else {
                return Ok(());
            };
            fields.push(f);
        }
        // A file in the legacy encoding gives detection text to read.
        let Some(fill) = legacy.encode_exact(TEXTS[filler]) else {
            return Ok(());
        };
        let mut files: Vec<OwnedValue> = fields
            .iter()
            .map(|(plain, twin)| {
                let mut f = vec![
                    ("length", OwnedValue::Int(1)),
                    ("path", OwnedValue::List(vec![b(plain)])),
                ];
                if let Some(t) = twin {
                    f.push(("path.utf-8", OwnedValue::List(vec![b(t)])));
                }
                d(f)
            })
            .collect();
        files.push(d(vec![
            ("length", OwnedValue::Int(1)),
            ("path", OwnedValue::List(vec![b(fill)])),
        ]));
        let mut top = vec![
            ("files", OwnedValue::List(files)),
            ("name", b(&name_raw)),
            ("piece length", OwnedValue::Int(16_384)),
            ("pieces", b([0; 20])),
        ];
        if let Some(t) = &name_twin {
            top.push(("name.utf-8", b(t)));
        }
        let Ok(info) = Info::parse(&to_vec(&d(top))) else {
            return Ok(());
        };
        let l = info.legacy_encoding;
        let view = info.other_readings(1 << 20).unwrap();
        let kept_name = info.name.decode().into_owned();
        let view_name = view.as_ref().map_or(kept_name.clone(), |v| v.name.clone());
        let check = |raw: &[u8], kept: &str, view: &str| -> Result<(), TestCaseError> {
            let as_utf8 = String::from_utf8_lossy(raw);
            prop_assert!(shown(&as_utf8, kept, view, l == TextEncoding::UTF8), "{as_utf8:?} of {kept:?}");
            let as_legacy = l.decode(raw);
            prop_assert!(shown(&as_legacy, kept, view, l == TextEncoding::UTF8), "{as_legacy:?} of {kept:?}");
            Ok(())
        };
        check(&name_raw, &kept_name, &view_name)?;
        if let Some(t) = &name_twin {
            check(t, &kept_name, &view_name)?;
        }
        for (i, (plain, twin)) in fields.iter().enumerate() {
            let kept = info.path_encoding.decode(&info.files[i].path[0]).into_owned();
            let view = view.as_ref().map_or(kept.clone(), |v| v.paths[i][0].clone());
            check(plain, &kept, &view)?;
            if let Some(t) = twin {
                check(t, &kept, &view)?;
            }
        }
    }
}
