//! What a suggestion offers, worked out the plain way: one title, value,
//! chip or word after the other, one segment after the other, every match
//! walked and every term of a dictionary compared. The tests hold the
//! shared-out work ([`super::counts`]) to it (X-suggest-parallel).

use std::sync::OnceLock;

use lodestar_bencode::{OwnedValue, to_vec};
use lodestar_store::{NewTorrent, SourceId, Store, StoreConfig, flags};
use proptest::prelude::*;
use tantivy::TERMINATED;
use tantivy::query::EnableScoring;

use super::*;
use crate::count::Matcher;
use crate::testing::delete;

const NOW: i64 = 1_700_000_100;

/// Words an edit or two apart, and words that aren't near any. Some have
/// letters the tokenizer keeps as they are, of two bytes (`ə`, `ħ`, and
/// the Cyrillic `т`, `о` and `а`) and of three (the Georgian `ა`), alone or
/// among plain ones. The first are the common ones.
const WORDS: &[&str] = &[
    "knight",
    "azərbaycan",
    "tоwer",
    "knights",
    "knightт",
    "night",
    "nights",
    "light",
    "lights",
    "fight",
    "might",
    "eight",
    "dark",
    "dart",
    "darт",
    "bark",
    "darker",
    "tower",
    "azerbaycana",
    "tоwerт",
    "towers",
    "power",
    "powers",
    "рыцарь",
    "рыцари",
    "lower",
    "matrix",
    "matter",
    "batter",
    "better",
    "letter",
    "falcon",
    "falconა",
    "planet",
    "plаnet",
    "planets",
    "plant",
    "garden",
    "gardens",
    "għarden",
];

/// The plain letter typed for one of [`WORDS`]' others.
fn plain(c: char) -> char {
    match c {
        'ə' => 'e',
        'ħ' => 'h',
        'т' => 't',
        'о' => 'o',
        'а' => 'a',
        c if c.is_ascii() => c,
        _ => 'x',
    }
}

/// Torrent `i`'s name, and whether a filter rule hid it. The titles are
/// one to three words, few of them common; one in nine is Adult.
fn torrent(i: usize) -> (String, bool) {
    // A fixed scramble, skewed to the first words.
    let mut x = (i as u64 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    let mut next = |n: usize| {
        x ^= x >> 29;
        x = x.wrapping_mul(0xbf58_476d_1ce4_e5b9);
        x ^= x >> 32;
        (x % n as u64) as usize
    };
    let title: Vec<&str> = (0..1 + next(3))
        .map(|_| {
            let near = 1 + next(WORDS.len());
            WORDS[next(near)]
        })
        .collect();
    let res = ["720p", "1080p", "2160p"][next(3)];
    let codec = ["x264", "x265"][next(2)];
    let tag = if next(9) == 0 { ".XXX" } else { "" };
    let ext = ["mkv", "mp4", "avi"][next(3)];
    let name = format!(
        "{}.{}.{res}{tag}.WEB-DL.{codec}-GRP{}.{ext}",
        title.join("."),
        2015 + next(8),
        next(5)
    );
    (name, next(8) == 0)
}

/// 1,500 torrents in several segments, every seventh of the first 900
/// deleted since the title set was built: some segments have deletes and
/// some none.
fn index() -> &'static SearchIndex {
    static INDEX: OnceLock<SearchIndex> = OnceLock::new();
    INDEX.get_or_init(|| {
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let index = SearchIndex::in_memory().unwrap();
        for part in 0..5 {
            for i in part * 300..(part + 1) * 300 {
                insert(&mut store, i);
            }
            while lodestar_pipeline::enrich::enrich_stored(&mut store, 0, 100)
                .unwrap()
                .is_some()
            {}
            let mut w = index.writer(15 << 20).unwrap();
            w.catch_up(&mut store, 1000).unwrap();
            w.commit().unwrap();
        }
        index.titles().rebuild_from(&store).unwrap();
        delete(&index, (1..=900).filter(|id| id % 7 == 0));
        let s = index.searcher();
        let whole = s.segment_readers().iter().filter(|r| !r.has_deletes());
        let whole = whole.count();
        assert!(whole >= 1 && s.segment_readers().len() >= whole + 2);
        index
    })
}

fn insert(store: &mut Store, i: usize) {
    let (name, hidden) = torrent(i);
    insert_named(store, i, &name, hidden);
}

fn insert_named(store: &mut Store, i: usize, name: &str, hidden: bool) {
    let b = |s: &str| OwnedValue::Bytes(s.as_bytes().to_vec());
    let raw = to_vec(&OwnedValue::Dict(
        [
            ("length", OwnedValue::Int((1 << 30) + i as i64)),
            ("name", b(name)),
            ("piece length", OwnedValue::Int(1 << 16)),
            ("pieces", OwnedValue::Bytes(vec![0; 20])),
        ]
        .into_iter()
        .map(|(k, v)| (k.as_bytes().to_vec(), v))
        .collect(),
    ));
    let info = lodestar_metainfo::Info::parse(&raw).unwrap();
    store
        .insert(&[NewTorrent {
            info: &info,
            raw_info: Some(&raw),
            discovered_at: 1_700_000_000,
            metadata_at: 1_700_000_001,
            extra_flags: if hidden { flags::HIDDEN } else { 0 },
            source: SourceId::new(0).unwrap(),
        }])
        .unwrap();
}

/// `/search`'s base query for what `shown` may see.
fn restrict(shown: Shown) -> impl Fn(Node) -> Node + Sync {
    move |n: Node| {
        let n = if shown.hidden { n } else { n.without_hidden() }.without_unverified();
        let adult = Node::Not {
            of: Box::new(Node::Tag {
                key: TagKey::Type,
                any: vec!["adult".into()],
            }),
        };
        crate::with_filters(
            n,
            if shown.adult {
                &[]
            } else {
                std::slice::from_ref(&adult)
            },
        )
    }
}

/// Runs `f` with a request for `q` and what `shown` may see.
fn with_cx<R>(q: &str, shown: Shown, f: impl FnOnce(&Cx<'_>) -> R) -> R {
    let index = index();
    let restrict = restrict(shown);
    let req = Request {
        q,
        pos: None,
        limit: 8,
        shown,
        restrict: &restrict,
        now: NOW,
    };
    f(&Cx {
        index,
        searcher: index.searcher(),
        req: &req,
        cancel: &CancelToken::new(),
    })
}

/// Every torrent the request may see that `node` matches.
fn count(cx: &Cx<'_>, node: &Node) -> u64 {
    let compiled = cx.compiled(node.clone()).unwrap();
    let weight = compiled
        .query
        .weight(EnableScoring::disabled_from_searcher(&cx.searcher))
        .unwrap();
    cx.searcher
        .segment_readers()
        .iter()
        .map(|r| {
            let mut m = Matcher::new(weight.as_ref(), r, &compiled, cx.cancel).unwrap();
            m.visit_until(TERMINATED, &mut |_| {}).unwrap() as u64
        })
        .sum()
}

type Offer = (String, Option<u64>, bool);

fn offers(items: Vec<Suggestion>) -> Vec<Offer> {
    items
        .into_iter()
        .map(|s| (s.insert, s.count, s.count_approx))
        .collect()
}

fn plain_titles(cx: &Cx<'_>, typed: &str, limit: usize) -> Vec<Offer> {
    let prefix = fold(typed, true);
    let set = cx.index.titles().current().unwrap();
    let mut out = Vec::new();
    for t in set.lookup(&prefix, cx.req.shown, limit + TITLE_SPARE) {
        if out.len() == limit {
            break;
        }
        let node = Node::Phrase {
            field: TextField::Title,
            text: t.display.clone(),
        };
        // No title here has more torrents than the live cap.
        assert!((t.count as usize) < LIVE_CAP);
        let live = count(cx, &node).min(u64::from(t.count));
        if live > 0 {
            out.push((format!("title:\"{}\"", t.display), Some(live), false));
        }
    }
    out
}

/// The edits between two words' bytes, as the walk of a dictionary
/// counts them.
fn byte_edits(a: &str, b: &str) -> usize {
    let bytes = |s: &str| s.bytes().map(char::from).collect::<String>();
    query::edit_distance(&bytes(a), &bytes(b))
}

/// Within `edits` byte for byte, and ranked by the letters.
fn plain_correction(cx: &Cx<'_>, word: &str, edits: u8) -> Option<String> {
    let field = cx.index.fields().text;
    let mut by: HashMap<String, u64> = HashMap::new();
    for seg in cx.searcher.segment_readers() {
        let inv = seg.inverted_index(field).unwrap();
        let mut terms = inv.terms().stream().unwrap();
        while let Some((k, info)) = terms.next() {
            let t = std::str::from_utf8(k).unwrap();
            if byte_edits(word, t) <= usize::from(edits) {
                *by.entry(t.to_owned()).or_default() += u64::from(info.doc_freq);
            }
        }
    }
    let own = by.remove(word).unwrap_or(0);
    if own >= FEW as u64 {
        return None;
    }
    let mut near: Vec<(usize, std::cmp::Reverse<u64>, String)> = by
        .into_iter()
        .filter(|(_, n)| *n > own)
        .map(|(t, n)| (query::edit_distance(word, &t), std::cmp::Reverse(n), t))
        .collect();
    near.sort();
    near.into_iter()
        .take(FUZZY_CHECKED)
        .map(|(_, _, t)| t)
        .find(|t| {
            let node = Node::Word {
                field: TextField::Any,
                word: t.clone(),
            };
            query::is_plain_word(t) && count(cx, &node) > 0
        })
}

fn shown() -> impl Strategy<Value = Shown> {
    (any::<bool>(), any::<bool>()).prop_map(|(adult, hidden)| Shown { adult, hidden })
}

/// A word of the corpus in plain letters, the only ones a word to correct
/// has, with up to two changed, left out, added or swapped with the next.
fn misspelt() -> impl Strategy<Value = String> {
    let edit = (0u8..4, 0usize..8, proptest::char::range('a', 'z'));
    (
        prop::sample::select(WORDS),
        prop::collection::vec(edit, 0..=2),
    )
        .prop_map(|(word, edits)| {
            let mut w: Vec<char> = word.chars().map(plain).collect();
            for (how, at, c) in edits {
                let at = at % w.len();
                match how {
                    0 => w[at] = c,
                    1 if w.len() > 3 => {
                        w.remove(at);
                    }
                    2 if at + 1 < w.len() => w.swap(at, at + 1),
                    _ => w.insert(at, c),
                }
            }
            w.into_iter().collect()
        })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(200))]

    /// Titles by prefix, shared out: the same titles in the same order,
    /// each with the same count.
    #[test]
    fn titles_are_those_counted_one_by_one(
        first in prop::sample::select(WORDS),
        second in prop::option::of(prop::sample::select(WORDS)),
        cut in 2usize..12,
        limit in 1usize..=20,
        shown in shown(),
    ) {
        let typed: String = match second {
            Some(second) => format!("{first} {second}"),
            None => first.to_owned(),
        };
        let typed: String = typed.chars().take(cut).collect();
        with_cx(&typed, shown, |cx| {
            let got = offers(titles(cx, &typed, (0, cut), limit).unwrap());
            prop_assert_eq!(got, plain_titles(cx, &typed, limit));
            Ok(())
        })?;
    }

    /// Two misspelt words at once, over every segment's dictionary: each
    /// is corrected as it is alone, compared with every term there is.
    #[test]
    fn corrections_are_those_of_every_term_compared(
        words in prop::collection::vec(misspelt(), 1..=FUZZY_WORDS),
        shown in shown(),
    ) {
        let words: Vec<Misspelt> = words
            .into_iter()
            .filter_map(|word| {
                let edits = fuzzy::allowed(word.len())?;
                Some(Misspelt { word, edits })
            })
            .collect();
        with_cx("x", shown, |cx| {
            let got = corrections(cx, cx.index.fields().text, &words).unwrap();
            let want: Vec<_> = words
                .iter()
                .map(|w| plain_correction(cx, &w.word, w.edits))
                .collect();
            prop_assert_eq!(got, want);
            Ok(())
        })?;
    }
}

const EVERY: [Shown; 4] = [
    Shown {
        adult: false,
        hidden: false,
    },
    Shown {
        adult: true,
        hidden: false,
    },
    Shown {
        adult: false,
        hidden: true,
    },
    Shown {
        adult: true,
        hidden: true,
    },
];

/// The corpus has what the properties above are about: titles that rank
/// apart, a title and a correction that only some may see, and words one
/// and two edits off.
#[test]
fn the_corpus_tells_the_cases_apart() {
    let titled = |shown| with_cx("x", shown, |cx| plain_titles(cx, "k", 20));
    let counts: Vec<_> = titled(EVERY[3]).into_iter().map(|t| t.1).collect();
    assert!(counts.first() > counts.last(), "{counts:?}");
    assert_ne!(titled(EVERY[0]), titled(EVERY[3]));
    let fixed = |word, edits| with_cx("x", EVERY[0], |cx| plain_correction(cx, word, edits));
    assert_eq!(fixed("knghts", 1).as_deref(), Some("knights"));
    assert_eq!(fixed("matrxi", 1), None);
    assert_eq!(fixed("matrxi", 2).as_deref(), Some("matrix"));
}

/// Every word of the corpus in plain letters, whole and with each letter
/// in turn changed, left out or doubled: corrected as compared with every
/// term there is.
#[test]
fn corrections_of_every_word_a_letter_off() {
    let mut words = std::collections::BTreeSet::new();
    for word in WORDS {
        let w: Vec<char> = word.chars().map(plain).collect();
        words.insert(w.clone());
        for at in 0..w.len() {
            let with = |new: &[char]| [&w[..at], new, &w[at + 1..]].concat();
            words.extend([with(&['z']), with(&[]), with(&[w[at], w[at]])]);
        }
    }
    let words: Vec<Misspelt> = words
        .into_iter()
        .filter_map(|w| {
            let word: String = w.into_iter().collect();
            let edits = fuzzy::allowed(word.len())?;
            Some(Misspelt { word, edits })
        })
        .collect();
    with_cx("x", EVERY[0], |cx| {
        let got = corrections(cx, cx.index.fields().text, &words).unwrap();
        for (w, got) in words.iter().zip(got) {
            assert_eq!(got, plain_correction(cx, &w.word, w.edits), "{}", w.word);
        }
    });
}

/// What "did you mean" offers for `q` in an index of just `names`.
fn fixes(names: &[(&str, usize)], q: &str) -> Vec<String> {
    let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
    let index = SearchIndex::in_memory().unwrap();
    let all = names
        .iter()
        .flat_map(|&(name, n)| (0..n).map(move |_| name));
    for (i, name) in all.enumerate() {
        insert_named(&mut store, i, name, false);
    }
    let mut w = index.writer(15 << 20).unwrap();
    w.catch_up(&mut store, 1000).unwrap();
    w.commit().unwrap();
    let restrict = |n: Node| n;
    let req = Request {
        q,
        pos: None,
        limit: 8,
        shown: EVERY[3],
        restrict: &restrict,
        now: NOW,
    };
    suggest(&index, &req, &CancelToken::new())
        .unwrap()
        .into_iter()
        .filter(|s| s.kind == Kind::DidYouMean)
        .map(|s| s.insert)
        .collect()
}

/// A letter of two bytes is one edit, as it ranks: a term one such letter
/// away isn't passed over for a rarer one a plain letter away.
#[test]
fn a_letter_the_tokenizer_keeps_is_one_edit() {
    // Azerbaijani typed without its `ə`, beside a longer form of the word.
    let azerbaijani = [("azərbaycan.1080p", 4), ("azerbaycana.1080p", 1)];
    assert_eq!(fixes(&azerbaijani, "azerbaycan 1080p"), ["azərbaycan"]);
    // A Cyrillic letter at the end of a Latin word.
    let mixed = [("knights.1080p", 1), ("knightт.1080p", 3)];
    assert_eq!(fixes(&mixed, "knightz 1080p"), ["knightт"]);
    // Otherwise the plain one, with more torrents or fewer edits.
    let plainer = [("knights.1080p", 3), ("knightт.1080p", 1)];
    assert_eq!(fixes(&plainer, "knightz 1080p"), ["knights"]);
    let nearer = [("knights.1080p", 1), ("knighтs.1080p", 3)];
    assert_eq!(fixes(&nearer, "knightz 1080p"), ["knights"]);
    // Accents are gone before a word is looked up, on both sides.
    let accented = [("télévision.1080p", 3), ("televisions.1080p", 1)];
    assert_eq!(fixes(&accented, "télévisiom 1080p"), ["television"]);
    // A word still in another script after that isn't corrected at all.
    let cyrillic = [("рыцарь.1080p", 3), ("рыцари.1080p", 1)];
    assert!(fixes(&cyrillic, "рыцорь 1080p").is_empty());
}

/// A chip's count is every torrent the request may see, whichever way
/// it's taken ([`counts::exact`]): a term less what's left out, a year,
/// a flag, and a query of more than one clause.
#[test]
fn counts_of_values_and_chips_are_exact() {
    for shown in EVERY {
        with_cx("x", shown, |cx| {
            for word in ["1080p", "x265", "mkv", "2019", "mp4", "x264"] {
                let nodes = chip_nodes(word);
                assert!(!nodes.is_empty(), "{word}");
                let want: Vec<u64> = nodes.iter().map(|n| count(cx, n)).collect();
                assert!(want[0] > 0, "{word}");
                assert_eq!(cx.visible(nodes).unwrap(), want, "{word} {shown:?}");
            }
            for q in [
                "hidden:yes",
                "hidden:no",
                "private:no",
                "ext:mkv,mp4",
                "year:2016..2018",
                "dark res:1080p",
                "res:1080p,720p",
                "-dark",
                "res:1080p size:>1GiB",
                "zzqx",
            ] {
                let node = query::parse(q).unwrap();
                let want = count(cx, &node);
                assert_eq!(cx.visible(vec![node]).unwrap(), [want], "{q} {shown:?}");
            }
        });
    }
}

/// Values come in the order of their counts, and only those with one.
#[test]
fn values_are_those_counted_one_by_one() {
    for shown in EVERY {
        with_cx("x", shown, |cx| {
            for (name, prefix) in [("res", ""), ("group", "g"), ("codec", ""), ("type", "")] {
                let Some(FieldKind::Tag(key)) = query::field(name) else {
                    panic!("{name}");
                };
                let kind = FieldKind::Tag(key);
                let got = offers(values(cx, name, kind, prefix, false, (0, 0), 20).unwrap());
                let field = cx.index.fields().tag;
                let head = format!("{}:", key.as_str());
                let mut want: Vec<(u64, String)> = cx
                    .prefixed(field, &format!("{head}{prefix}"))
                    .unwrap()
                    .into_iter()
                    .map(|(term, _)| {
                        let value = term[head.len()..].to_owned();
                        let any = vec![value.clone()];
                        (count(cx, &Node::Tag { key, any }), value)
                    })
                    .filter(|(n, _)| *n > 0)
                    .collect();
                want.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
                let want: Vec<Offer> = want
                    .into_iter()
                    .map(|(n, v)| (format!("{name}:{v}"), Some(n), false))
                    .collect();
                assert!(!want.is_empty(), "{name}");
                assert_eq!(got, want, "{name} {shown:?}");
            }
        });
    }
}

/// A token that stops ends a suggestion with its error, whichever part
/// of the work it finds under way.
#[test]
fn a_stopped_token_is_an_error_everywhere() {
    with_cx("x", EVERY[0], |cx| {
        let stopped = CancelToken::new();
        stopped.cancel();
        let cx = Cx {
            index: cx.index,
            searcher: cx.searcher.clone(),
            req: cx.req,
            cancel: &stopped,
        };
        let is = |r: Result<()>| assert!(matches!(r, Err(Error::Cancelled)), "{r:?}");
        is(titles(&cx, "dark", (0, 4), 8).map(drop));
        is(chips(&cx, "1080p", false, (0, 5)).map(drop));
        let word = Misspelt {
            word: "knigth".into(),
            edits: 2,
        };
        is(corrections(&cx, cx.index.fields().text, &[word]).map(drop));
    });
}
