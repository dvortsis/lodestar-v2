//! Long phrases, words and NEAR chains: what a query keeps of them when
//! it's compiled, and what a typed query may hold.

use lodestar_bencode::{OwnedValue, to_vec};
use lodestar_metainfo::Info;
use lodestar_search::query::{MAX_PHRASE_POSITIONS, MAX_QUERY_PHRASE_POSITIONS, Units};
use lodestar_search::{SearchIndex, parse, parse_with};
use lodestar_store::{NewTorrent, SourceId, Store, StoreConfig};

const NOW: i64 = 1_767_225_600;

fn d(entries: Vec<(&str, OwnedValue)>) -> OwnedValue {
    OwnedValue::Dict(
        entries
            .into_iter()
            .map(|(k, v)| (k.as_bytes().to_vec(), v))
            .collect(),
    )
}

fn info(name: &str) -> Vec<u8> {
    to_vec(&d(vec![
        ("length", OwnedValue::Int(1 << 30)),
        ("name", OwnedValue::Bytes(name.as_bytes().to_vec())),
        ("piece length", OwnedValue::Int(1 << 20)),
        ("pieces", OwnedValue::Bytes(vec![0; 20])),
    ]))
}

/// `n` words from `w{from}`, joined by `sep`.
fn words(from: usize, n: usize, sep: &str) -> String {
    (from..from + n)
        .map(|i| format!("w{i}"))
        .collect::<Vec<_>>()
        .join(sep)
}

/// Torrents named `names`, indexed.
fn corpus(names: &[String]) -> SearchIndex {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(dir.path().join("s.db"), StoreConfig::default()).unwrap();
    let raws: Vec<Vec<u8>> = names.iter().map(|n| info(n)).collect();
    let infos: Vec<Info> = raws.iter().map(|r| Info::parse(r).unwrap()).collect();
    let batch: Vec<NewTorrent<'_>> = infos
        .iter()
        .zip(&raws)
        .map(|(info, raw)| NewTorrent {
            info,
            raw_info: Some(raw),
            discovered_at: NOW,
            metadata_at: NOW,
            extra_flags: 0,
            source: SourceId::new(0).unwrap(),
        })
        .collect();
    store.insert(&batch).unwrap();
    let index = SearchIndex::in_memory().unwrap();
    let mut w = index.writer(15 << 20).unwrap();
    w.catch_up(&mut store, 100).unwrap();
    w.commit().unwrap();
    index
}

fn found(index: &SearchIndex, q: &str) -> Vec<String> {
    let ast = parse(q).unwrap_or_else(|e| panic!("{q}: {e}"));
    let hits = index.search(&index.query(&ast, NOW), 50).unwrap().hits;
    let mut names = index.names(&hits).unwrap();
    names.sort();
    names
}

/// The full name, one that shares only its first
/// [`MAX_PHRASE_POSITIONS`] words, and one that shares fewer.
fn names() -> Vec<String> {
    let n = MAX_PHRASE_POSITIONS;
    vec![
        words(0, n + 8, " "),
        format!("{} other words", words(0, n, " ")),
        format!("{} other", words(0, n - 1, " ")),
    ]
}

/// A phrase, a word of many parts and a NEAR chain keep their first
/// [`MAX_PHRASE_POSITIONS`] positions: they find what has those, a
/// superset of what the whole would find, never less.
#[test]
fn long_phrases_compile_within_limits() {
    let names = names();
    let index = corpus(&names);
    let n = MAX_PHRASE_POSITIONS;
    let want = vec![names[0].clone(), names[1].clone()];
    let mut want_sorted = want.clone();
    want_sorted.sort();
    assert_eq!(
        found(&index, &format!("\"{}\"", words(0, n + 8, " "))),
        want_sorted
    );
    assert_eq!(found(&index, &words(0, n + 8, ".")), want_sorted);
    let chain = (0..4)
        .map(|k| words(k * 10, 10, "."))
        .collect::<Vec<_>>()
        .join(" NEAR/1 ");
    assert_eq!(found(&index, &chain), want_sorted);
    // Within the limit, a phrase is exact.
    assert_eq!(
        found(&index, &format!("\"{}\"", words(0, n, " "))),
        want_sorted
    );
    assert_eq!(
        found(&index, &format!("\"{}\"", words(0, n - 1, " "))).len(),
        3
    );
}

/// All of a query's phrases together keep at most
/// [`MAX_QUERY_PHRASE_POSITIONS`] positions; one past that keeps its
/// first, so the query still finds what the whole would.
#[test]
fn a_querys_phrases_compile_within_limits() {
    let names = names();
    let index = corpus(&names);
    let n = MAX_PHRASE_POSITIONS;
    let phrases = MAX_QUERY_PHRASE_POSITIONS / n;
    let mut q: Vec<String> = (0..phrases)
        .map(|_| format!("\"{}\"", words(0, n, " ")))
        .collect();
    // Past the total: only `w0` is left of it, which all three hold.
    q.push(format!("\"{}\"", words(0, n + 8, " ")));
    let mut want = vec![names[0].clone(), names[1].clone()];
    want.sort();
    assert_eq!(found(&index, &q.join(" ")), want);
    // `file:(…)` clauses share the query's: past it, the last keeps
    // only what's left, `w0 w1 w2 w3`, which the third name holds too.
    let mut q: Vec<String> = (0..phrases)
        .map(|_| format!("file:(\"{}\")", words(0, n - 1, " ")))
        .collect();
    q.push(format!("file:(\"{}\")", words(0, n + 8, " ")));
    assert_eq!(found(&index, &q.join(" ")).len(), 3);
}

/// A clause cut short under a negation matches nothing, so the query
/// still finds what the whole clause would let through, never less.
#[test]
fn negated_long_phrases_compile_within_limits() {
    let names = names();
    let index = corpus(&names);
    let n = MAX_PHRASE_POSITIONS;
    let long = words(0, n + 8, " ");
    for q in [
        format!("w0 -\"{long}\""),
        format!("w0 -{}", words(0, n + 8, ".")),
        format!("w0 -(nothere | \"{long}\")"),
        format!("file:(w0 -\"{long}\")"),
        format!("w0 -file:(\"{long}\")"),
        format!("w0 -file:({})", words(0, n + 8, ".")),
    ] {
        let got = found(&index, &q);
        assert!(got.contains(&names[1]), "{q}: {got:?}");
    }
    // Twice negated, it's cut short as usual.
    let got = found(&index, &format!("w0 -(-\"{long}\")"));
    assert!(got.contains(&names[1]), "{got:?}");
}

/// A `file:(…)` clause of an extension less words, whose words together
/// pass the query's limit, still finds every torrent the whole words
/// would let through.
#[test]
fn negated_file_words_compile_within_limits() {
    let n = MAX_PHRASE_POSITIONS;
    let mut names: Vec<String> = (0..40).map(|i| format!("filler{i}.mkv")).collect();
    names.push("e0 zzz.mkv".into());
    let index = corpus(&names);
    let negated: Vec<String> = ["a", "b", "c", "d", "e"]
        .iter()
        .map(|p| {
            let w: Vec<String> = (0..n).map(|i| format!("{p}{i}")).collect();
            format!("-{}", w.join("."))
        })
        .collect();
    let q = format!("file:(ext:mkv {})", negated.join(" "));
    assert_eq!(found(&index, &q).len(), names.len(), "{q}");
}

/// A typed query over either limit is refused, with a reason; stored
/// text (filter rules, saved searches) parses as before.
#[test]
fn typed_queries_over_the_phrase_limit_are_refused() {
    let n = MAX_PHRASE_POSITIONS;
    let over = [
        format!("\"{}\"", words(0, n + 1, " ")),
        words(0, n + 1, "."),
        format!("file:({})", words(0, n + 1, ".")),
        (0..4)
            .map(|k| words(k * 9, 9, "."))
            .collect::<Vec<_>>()
            .join(" NEAR/2 "),
        (0..=MAX_QUERY_PHRASE_POSITIONS / n)
            .map(|k| format!("\"{}\"", words(k * n, n, " ")))
            .collect::<Vec<_>>()
            .join(" | "),
    ];
    for q in &over {
        let e = parse_with(q, Units::Typed).expect_err(q);
        assert!(e.message.contains("at most"), "{q}: {e}");
        assert!(parse(q).is_ok(), "{q}");
    }
    let within = [
        format!("\"{}\"", words(0, n, " ")),
        (0..MAX_QUERY_PHRASE_POSITIONS / n)
            .map(|k| format!("\"{}\"", words(k * n, n, " ")))
            .collect::<Vec<_>>()
            .join(" "),
        "Show.Name.S01E02.1080p.WEB-DL.DD+5.1.x265-GROUP".to_owned(),
    ];
    for q in &within {
        assert!(parse_with(q, Units::Typed).is_ok(), "{q}");
    }
}
