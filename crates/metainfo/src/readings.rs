//! The other readings of a torrent's text.
//!
//! Each text field of a torrent has two other readings: its UTF-8 bytes
//! read in the torrent's legacy encoding, and its bytes in the legacy
//! encoding read as UTF-8. [`other_readings`] gives a view of the torrent
//! in which each field that has another reading holds its other readings
//! ahead of its kept text.
//!
//! The readings are built from the kept text and the legacy encoding
//! alone, so a torrent read back from the store gives the same view as
//! its parse did. A field's bytes in the legacy encoding are its kept text
//! written back in it ([`legacy_bytes`]); the parse keeps only text whose
//! bytes read as UTF-8 as that does ([`writes_back`]).

use crate::text::TextEncoding;

/// A torrent's text with each field's other readings placed ahead of its
/// kept text, separated by spaces. Fields with no other reading hold their
/// kept text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OtherReadings {
    pub name: String,
    /// Each file's path segments, in file order.
    pub paths: Vec<Vec<String>>,
}

/// [`other_readings`] went past its byte cap: the view is larger than its
/// cap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadingsTooLarge;

/// The bytes `text` is written as in `legacy`: each character re-encoded,
/// with a U+FFFD written as the byte 0xFF, which no UTF-8 text holds.
/// `None` where some other character can't be written in `legacy`.
pub fn legacy_bytes(text: &str, legacy: TextEncoding) -> Option<Vec<u8>> {
    if !text.contains('\u{fffd}') {
        return legacy.encode_exact(text);
    }
    let mut out = Vec::with_capacity(text.len());
    for (i, part) in text.split('\u{fffd}').enumerate() {
        if i > 0 {
            out.push(0xff);
        }
        out.extend(legacy.encode_exact(part)?);
    }
    Some(out)
}

/// Whether `raw`, a field's bytes in `legacy`, reads as UTF-8 as its text
/// read in `legacy` and written back ([`legacy_bytes`]) does.
pub fn writes_back(raw: &[u8], legacy: TextEncoding) -> bool {
    legacy_bytes(&legacy.decode(raw), legacy)
        .is_some_and(|b| String::from_utf8_lossy(&b) == String::from_utf8_lossy(raw))
}

/// Whether `raw`, a text field's bytes, reads only as the view of the
/// text kept for it (`text`, [`other_reading`]) holds: as UTF-8, as `text`
/// or as its [`legacy_bytes`] read as UTF-8; in `legacy`, as `text` or as
/// its UTF-8 bytes read in `legacy`.
pub fn reads_within(raw: &[u8], text: &str, legacy: TextEncoding) -> bool {
    let as_utf8 = String::from_utf8_lossy(raw);
    if legacy == TextEncoding::UTF8 {
        return as_utf8 == text;
    }
    let utf8_ok = as_utf8 == text
        || legacy_bytes(text, legacy).is_some_and(|b| String::from_utf8_lossy(&b) == as_utf8);
    let as_legacy = legacy.decode(raw);
    utf8_ok && (as_legacy == text || as_legacy == legacy.decode(text.as_bytes()))
}

/// One field's other readings, placed ahead of `text` and separated by
/// spaces: its UTF-8 bytes read in `legacy`, and its [`legacy_bytes`]
/// read as UTF-8; and, for each of those and `text` that holds U+FFFD, the
/// same text with every U+FFFD left out. `None` where every reading is
/// `text`.
pub fn other_reading(text: &str, legacy: TextEncoding) -> Option<String> {
    if legacy == TextEncoding::UTF8 || (text.is_ascii() && legacy.encoding().is_ascii_compatible())
    {
        return None;
    }
    let mut found: Vec<String> = vec![legacy.decode(text.as_bytes()).into_owned()];
    if let Some(b) = legacy_bytes(text, legacy) {
        found.push(String::from_utf8_lossy(&b).into_owned());
    }
    let joined: Vec<String> = found
        .iter()
        .map(String::as_str)
        .chain([text])
        .filter(|s| s.contains('\u{fffd}'))
        .map(|s| s.replace('\u{fffd}', ""))
        .collect();
    let mut alts: Vec<String> = Vec::new();
    for s in found.into_iter().chain(joined) {
        if s != text && !alts.contains(&s) {
            alts.push(s);
        }
    }
    if alts.is_empty() {
        return None;
    }
    alts.push(text.to_owned());
    Some(alts.join(" "))
}

/// The torrent's other readings (see the module docs), or `None` where no
/// field has one: `name` and each file's path segments as kept, and the
/// torrent's legacy encoding (UTF-8 where it has none, and then there are
/// no other readings). Building stops once the view holds more than
/// `max_bytes` of text.
pub fn other_readings<'a, P>(
    name: &str,
    paths: impl IntoIterator<Item = P>,
    legacy: TextEncoding,
    max_bytes: usize,
) -> Result<Option<OtherReadings>, ReadingsTooLarge>
where
    P: IntoIterator<Item = &'a str>,
{
    if legacy == TextEncoding::UTF8 {
        return Ok(None);
    }
    let mut bytes = 0usize;
    let mut charge = |s: &str| {
        bytes = bytes.saturating_add(s.len());
        if bytes > max_bytes {
            Err(ReadingsTooLarge)
        } else {
            Ok(())
        }
    };
    let name_alt = other_reading(name, legacy);
    let mut any = name_alt.is_some();
    let name = name_alt.unwrap_or_else(|| name.to_owned());
    charge(&name)?;
    let mut out = Vec::new();
    for p in paths {
        let mut path = Vec::new();
        for seg in p {
            let seg = match other_reading(seg, legacy) {
                Some(alt) => {
                    any = true;
                    alt
                }
                None => seg.to_owned(),
            };
            charge(&seg)?;
            path.push(seg);
        }
        out.push(path);
    }
    Ok(any.then_some(OtherReadings { name, paths: out }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enc(label: &str) -> TextEncoding {
        TextEncoding::for_label(label.as_bytes()).unwrap()
    }

    fn view(
        name: &str,
        paths: &[&[&str]],
        legacy: TextEncoding,
        max: usize,
    ) -> Result<Option<OtherReadings>, ReadingsTooLarge> {
        other_readings(name, paths.iter().map(|p| p.iter().copied()), legacy, max)
    }

    #[test]
    fn utf8_torrents_and_plain_ascii_have_no_other_reading() {
        let gbk = enc("gbk");
        assert_eq!(other_reading("中文", TextEncoding::UTF8), None);
        assert_eq!(other_reading("plain.mkv", gbk), None);
        assert_eq!(
            view("中文", &[&["中文"]], TextEncoding::UTF8, 1 << 20),
            Ok(None)
        );
        assert_eq!(view("Name", &[&["a.txt"]], gbk, 1 << 20), Ok(None));
    }

    #[test]
    fn each_reading_comes_ahead_of_the_kept_text() {
        let gbk = enc("gbk");
        let text = "中文";
        let gbk_bytes = gbk.encode_exact(text).unwrap();
        let read = gbk.decode(text.as_bytes()).into_owned();
        let lossy = String::from_utf8_lossy(&gbk_bytes).into_owned();
        let mut want = vec![read.clone(), lossy.clone()];
        for r in [&read, &lossy] {
            if r.contains('\u{fffd}') {
                want.push(r.replace('\u{fffd}', ""));
            }
        }
        want.push(text.to_owned());
        assert_eq!(other_reading(text, gbk).unwrap(), want.join(" "));
    }

    /// A reading that holds U+FFFD is in the view with them left out too.
    #[test]
    fn a_reading_is_also_read_without_its_replacement_characters() {
        let gbk = enc("gbk");
        let text = "a\u{fffd}b\u{fffd}c 第";
        let view = other_reading(text, gbk).unwrap();
        assert!(view.contains("abc 第"), "{view}");
        assert!(view.ends_with(text));
    }

    #[test]
    fn a_replacement_character_is_written_as_an_invalid_byte() {
        let gbk = enc("gbk");
        let text = "中\u{fffd}文";
        let bytes = legacy_bytes(text, gbk).unwrap();
        assert!(bytes.contains(&0xff));
        assert!(std::str::from_utf8(&bytes).is_err());
        assert_eq!(gbk.decode(&bytes), text);
        // A character GBK can't write gives no legacy bytes.
        assert_eq!(legacy_bytes("한", gbk), None);
    }

    #[test]
    fn writes_back_cases() {
        use proptest::prelude::*;
        let gbk = enc("gbk");
        assert!(writes_back(b"a\xffb", gbk));
        // Text a legacy encoding can write writes back.
        let encodings = ["gbk", "big5", "shift_jis", "euc-kr", "windows-1252"];
        proptest!(ProptestConfig::with_cases(256), |(text in "\\PC{0,12}", e in 0..encodings.len())| {
            let legacy = enc(encodings[e]);
            if let Some(b) = legacy.encode_exact(&text) {
                prop_assert!(writes_back(&b, legacy));
            }
        });
    }

    #[test]
    fn the_view_holds_every_field_and_stops_at_its_cap() {
        let gbk = enc("gbk");
        let got = view("Name", &[&["dir", "第一集"], &["plain.txt"]], gbk, 1 << 20)
            .unwrap()
            .unwrap();
        assert_eq!(got.name, "Name");
        assert_eq!(got.paths.len(), 2);
        assert_eq!(got.paths[0][0], "dir");
        assert!(got.paths[0][1].ends_with(" 第一集"));
        assert_eq!(got.paths[1], vec!["plain.txt".to_owned()]);
        assert_eq!(
            view("Name", &[&["dir", "第一集"]], gbk, 8),
            Err(ReadingsTooLarge)
        );
    }

    /// Bytes in a legacy encoding that write back ([`writes_back`]) read
    /// as UTF-8 as the view of their text holds; a field kept as UTF-8
    /// has its own bytes read in the legacy encoding in the view.
    #[test]
    fn every_reading_is_in_the_view() {
        use proptest::prelude::*;
        let encodings = [
            "gbk",
            "big5",
            "shift_jis",
            "euc-kr",
            "euc-jp",
            "windows-1252",
        ];
        let raw = prop::collection::vec(any::<u8>(), 0..24);
        proptest!(ProptestConfig::with_cases(1024), |(raw in raw, e in 0..encodings.len())| {
            let legacy = enc(encodings[e]);
            let text = legacy.decode(&raw).into_owned();
            let view = other_reading(&text, legacy).unwrap_or_else(|| text.clone());
            prop_assert!(view.ends_with(&text));
            if writes_back(&raw, legacy) {
                let lossy = String::from_utf8_lossy(&raw);
                prop_assert!(lossy == text || view.contains(&*lossy));
            }
            if let Ok(utf8) = std::str::from_utf8(&raw) {
                let view = other_reading(utf8, legacy).unwrap_or_else(|| utf8.to_owned());
                let legacy_text = legacy.decode(utf8.as_bytes());
                prop_assert!(legacy_text == utf8 || view.contains(&*legacy_text));
            }
        });
    }
}
