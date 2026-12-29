//! One pass against two (X-search-one-pass): a lease taken for a page
//! counts and keeps that page's candidates at once, and has to give the
//! same matches, order, totals and cursors as counting first and scanning
//! for each page, and as reading every document's match by itself.

use std::sync::LazyLock;
use std::time::Duration;

use lodestar_store::{HotColumns, SwarmHot};
use proptest::prelude::*;
use tantivy::TantivyDocument;
use tantivy::indexer::NoMergePolicy;
use tantivy::query::{BooleanQuery, Occur, Query};

use super::scan::Pieces;
use super::*;
use crate::testing::{delete, hot_index, index_with, merge, tripwire};

const NOW: i64 = 1_700_000_100;
/// A small vocabulary, so random names share words and form phrases often.
const WORDS: [&str; 6] = ["alpha", "bravo", "carol", "delta", "echo", "foxtrot"];

/// One random torrent.
#[derive(Debug, Clone)]
struct Doc {
    words: Vec<usize>,
    size: u64,
    hidden: bool,
    movie: bool,
    /// Its one file's word.
    file: usize,
    /// Seeders, leechers and trackers, when it was ever scraped.
    swarm: Option<(u32, u32, u32)>,
}

fn doc() -> impl Strategy<Value = Doc> {
    (
        proptest::collection::vec(0..WORDS.len(), 1..7),
        1u64..40,
        proptest::bool::weighted(0.15),
        any::<bool>(),
        0..WORDS.len(),
        proptest::option::weighted(0.8, (0u32..9, 0u32..9, 0u32..5)),
    )
        .prop_map(|(words, size, hidden, movie, file, swarm)| Doc {
            words,
            size,
            hidden,
            movie,
            file,
            swarm,
        })
}

/// Adds `docs` as ids `from..`, `per` to a segment, and their files.
fn add(index: &SearchIndex, hot: &HotColumns, from: u64, docs: &[Doc], per: usize) {
    let (f, ff) = (*index.fields(), *index.file_fields());
    let (raw, reader) = index.raw();
    let (raw_files, files_reader) = index.raw_files();
    let mut w: tantivy::IndexWriter = raw.writer_with_num_threads(1, 15 << 20).unwrap();
    let mut fw: tantivy::IndexWriter = raw_files.writer_with_num_threads(1, 15 << 20).unwrap();
    w.set_merge_policy(Box::new(NoMergePolicy));
    fw.set_merge_policy(Box::new(NoMergePolicy));
    for (part, chunk) in docs.chunks(per.max(1)).enumerate() {
        for (i, doc) in chunk.iter().enumerate() {
            let id = from + (part * per.max(1) + i) as u64;
            let words: Vec<&str> = doc.words.iter().map(|&w| WORDS[w]).collect();
            let name = words.join(" ");
            let mut d = TantivyDocument::new();
            d.add_u64(f.id, id);
            d.add_text(f.name, &name);
            d.add_text(f.title, &name);
            d.add_text(f.text, &name);
            if let Some(grams) = crate::doc::trigram_tokens(&name) {
                d.add_pre_tokenized_text(f.name_trigram, grams);
            }
            d.add_u64(f.size, doc.size);
            d.add_u64(f.files, 1);
            d.add_i64(f.discovered, 1_700_000_000 + (id % 11) as i64);
            if doc.hidden {
                d.add_text(f.flag, "hidden");
            }
            d.add_text(f.tag, if doc.movie { "type:movie" } else { "type:tv" });
            w.add_document(d).unwrap();
            if let Some((seeders, leechers, trackers)) = doc.swarm {
                hot.set_swarm(
                    id,
                    SwarmHot {
                        seeders,
                        leechers,
                        trackers,
                        dht: NEVER,
                    },
                );
            }
            let mut file = TantivyDocument::new();
            file.add_u64(ff.torrent, id);
            file.add_u64(ff.index, 0);
            file.add_text(ff.name, WORDS[doc.file]);
            file.add_u64(ff.size, doc.size);
            fw.add_document(file).unwrap();
        }
        w.commit().unwrap();
        fw.commit().unwrap();
    }
    reader.reload().unwrap();
    files_reader.reload().unwrap();
}

/// A clause that finds, and one that narrows: every kind the lease's paths
/// tell apart (a lone phrase and words are scanned in pieces, others whole).
fn clause() -> impl Strategy<Value = String> {
    let word = || (0..WORDS.len()).prop_map(|i| WORDS[i]);
    prop_oneof![
        4 => (word(), word()).prop_map(|(a, b)| format!("\"{a} {b}\"")),
        1 => (word(), word(), word()).prop_map(|(a, b, c)| format!("\"{a} {b} {c}\"")),
        3 => word().prop_map(str::to_owned),
        1 => (word(), word()).prop_map(|(a, b)| format!("({a} OR {b})")),
        1 => (word(), word()).prop_map(|(a, b)| format!("(\"{a} {b}\" OR {b})")),
        1 => (word(), word()).prop_map(|(a, b)| format!("-\"{a} {b}\"")),
        1 => (word(), word()).prop_map(|(a, b)| format!("{a} NEAR {b}")),
        1 => word().prop_map(|a| format!("name:{a}")),
        1 => word().prop_map(|a| format!("{}*", &a[..2])),
        1 => word().prop_map(|a| format!("/{}/", &a[1..4])),
        2 => word().prop_map(|a| format!("file:({a})")),
        2 => (1u64..40).prop_map(|n| format!("size:>={n}")),
        2 => (1u32..9, 1u32..5).prop_map(|(s, t)| format!("(seeders:>={s} OR trackers:>={t})")),
        1 => Just("type:movie".to_owned()),
        1 => Just("-type:movie".to_owned()),
        1 => Just("hidden:true".to_owned()),
        2 => (word(), word()).prop_map(|(a, b)| format!("{a} {b}")),
        1 => (word(), word()).prop_map(|(a, b)| format!("{a}-{b}")),
    ]
}

fn sort() -> impl Strategy<Value = Sort> {
    prop_oneof![
        4 => Just(Sort::Relevance),
        2 => any::<bool>().prop_map(|desc| Sort::Seeders { desc }),
        1 => any::<bool>().prop_map(|desc| Sort::Trackers { desc }),
        1 => any::<bool>().prop_map(|desc| Sort::Size { desc }),
        1 => any::<bool>().prop_map(|desc| Sort::Discovered { desc }),
    ]
}

/// Every document `l`'s query matches, best first, each looked at by
/// itself: its own scorer sought to it, the deletes, the ranges, then a
/// sort. Nothing of the scans' loops, heaps, pieces or phrase ranges.
fn by_hand(l: &Lease) -> Vec<u64> {
    let (s, c) = (&l.searcher, &l.compiled);
    let _pass = c.pass();
    let weight = c
        .query
        .weight(EnableScoring::enabled_from_searcher(s))
        .unwrap();
    let mut found = Vec::new();
    for (ord, reader) in s.segment_readers().iter().enumerate() {
        let checks = filter::checks(&c.filters, reader, c.hot.as_ref()).unwrap();
        let alive = reader.alive_bitset();
        let mut scorer = weight.scorer(reader, 1.0).unwrap();
        while scorer.doc() < reader.max_doc() {
            let doc = scorer.doc();
            if alive.is_none_or(|a| a.is_alive(doc)) && checks.iter().all(|c| c.passes(doc)) {
                found.push(Scored {
                    score: scorer.score(),
                    addr: DocAddress::new(ord as u32, doc),
                });
            }
            scorer.advance();
        }
    }
    let addrs: Vec<DocAddress> = match l.mode() {
        Mode::Field(order) => {
            let addrs: Vec<DocAddress> = found.iter().map(|f| f.addr).collect();
            let mut ranks = field_ranks(s, c, order, &addrs).unwrap();
            ranks.sort_unstable_by(|a, b| b.cmp(a));
            ranks.iter().map(|r| r.addr).collect()
        }
        mode => {
            found.sort_unstable_by(|a, b| b.rank(a));
            match mode {
                Mode::Plain => found.iter().map(|f| f.addr).collect(),
                _ => {
                    let priors = l.index.priors(c.now);
                    found
                        .chunks(RERANK_WINDOW)
                        .flat_map(|w| {
                            let w = w.iter().map(|f| (f.score, f.addr)).collect();
                            index::rerank(s, c.boosts.as_deref(), priors.as_ref(), w).unwrap()
                        })
                        .map(|(addr, _)| addr)
                        .collect()
                }
            }
        }
    };
    let ranked: Vec<Scored> = addrs
        .into_iter()
        .map(|addr| Scored { score: 0.0, addr })
        .collect();
    hits(s, &ranked).unwrap().iter().map(|h| h.id).collect()
}

fn ids(page: &Page) -> impl Iterator<Item = u64> {
    page.hits.iter().map(|h| h.id)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// Random torrents, queries and sorts, some deleted, a commit between
    /// two pages. The lease taken for a page and one that only counted, on
    /// one snapshot, give equal pages (hits, scores, explain parts and
    /// cursors), and both give what a look at each document gives.
    #[test]
    fn one_pass_gives_what_counting_then_scanning_gave(
        docs in proptest::collection::vec(doc(), 1..420),
        late in proptest::collection::vec(doc(), 1..20),
        clauses in proptest::collection::vec(clause(), 0..3),
        visible in any::<bool>(),
        sort in sort(),
        per in 40usize..260,
        piece in prop_oneof![1u32..90, Just(1 << 19)],
        gone in 2u64..12,
        offset in prop_oneof![3 => Just(0usize), 1 => 0usize..260],
        // Mostly fewer than match, so the best are chosen.
        size in prop_oneof![1usize..30, 1usize..210, Just(50), Just(200)],
        first in prop_oneof![1usize..30, 1usize..210],
        hot in proptest::bool::weighted(0.7),
    ) {
        let columns = Arc::new(HotColumns::new());
        let index = SearchIndex::in_memory().unwrap().with_sort_pieces(piece);
        let index = if hot { index.with_hot(columns.clone()) } else { index };
        add(&index, &columns, 1, &docs, per);
        delete(&index, (1..=docs.len() as u64).filter(|id| id % gone == 0));
        // Settle the epoch those writes started, as a server's has.
        columns.epoch();
        let index = Arc::new(index);
        let text = clauses.join(" ");
        let asked = crate::parse(&text).unwrap();
        // Unless the query asks about hidden torrents itself, as `/search`.
        let gated = visible && !asked.mentions_flag("hidden");
        let node = if visible { asked.without_hidden() } else { asked };
        let cancel = CancelToken::new();
        let take = |read| {
            Lease::new_at(index.clone(), &node, NOW, 0, sort, read, &cancel).unwrap()
        };
        let one = take(FirstRead::Page { offset, limit: first });
        // Counts first, keeps nothing and scans whole segments.
        let mut two = take(FirstRead::Count);
        two.compiled.pieces = Pieces::WHOLE;
        prop_assert!(lock(&two.first).is_none());
        prop_assert_eq!(one.total(), two.total(), "{} {:?}", text, sort);
        prop_assert_eq!(one.stemmed(), two.stemmed());
        let want = by_hand(&two);
        prop_assert_eq!(one.total().value, want.len(), "{} {:?}", text, sort);
        prop_assert!(!one.total().approx);
        if gated {
            for id in &want {
                prop_assert!(!docs[*id as usize - 1].hidden, "{} is hidden", id);
            }
        }

        // The search without a lease, which re-ranks its first window only.
        if offset + size <= RERANK_WINDOW || one.compiled.boosts.is_none() && !hot {
            let direct = index.search_page(&one.compiled, sort, size, offset).unwrap();
            prop_assert_eq!(direct.total, want.len());
            let skipped: Vec<u64> = want.iter().copied().skip(offset).take(size).collect();
            let got: Vec<u64> = direct.hits.iter().map(|h| h.id).collect();
            prop_assert_eq!(got, skipped, "{} {:?} without a lease", text, sort);
        }

        let mut start = Start::Offset(offset);
        let mut got = Vec::new();
        for n in 0.. {
            let a = one.page(start, size, &cancel).unwrap();
            let b = two.page(start, size, &cancel).unwrap();
            prop_assert_eq!(&a, &b, "{} {:?} page {}", text, sort, n);
            prop_assert!(lock(&one.first).is_none(), "kept after a page");
            got.extend(ids(&a));
            if n == 0 {
                // A commit between two pages: adds, and deletes of matches
                // not yet served. The leases' snapshot has neither.
                add(&index, &columns, docs.len() as u64 + 1, &late, 7);
                delete(&index, want.iter().copied().skip(size).step_by(3));
            }
            let Some(next) = a.next else { break };
            start = Start::After(next);
        }
        let skip = offset.min(want.len());
        prop_assert_eq!(&got[..], &want[skip..], "{} {:?}", text, sort);
    }
}

/// Two segments, the first of them longer than what a union reads ahead
/// (4,096 documents), so that where a scan starts shows in what the union
/// still holds. Words, stems and tags are each in some share of the
/// documents up to a last one of their own, whichever way a joined word is
/// written.
fn long_index() -> &'static SearchIndex {
    static INDEX: LazyLock<SearchIndex> = LazyLock::new(|| {
        const DOCS: u64 = 11_000;
        // Text, how many documents in 100 have it, and its last document.
        let texts = [
            ("the", 60, DOCS),
            ("x264", 40, DOCS),
            ("golfs", 35, DOCS),
            ("golf", 30, 5_500),
            ("runs", 30, DOCS),
            ("run", 45, 7_000),
            ("web-dl", 30, DOCS),
            ("web dl", 20, 6_500),
            ("webdl", 40, 5_000),
            ("blu ray", 40, DOCS),
            ("bluray", 45, 6_000),
        ];
        let index = SearchIndex::in_memory().unwrap();
        let hot = Arc::new(HotColumns::new());
        let f = *index.fields();
        let (raw, reader) = index.raw();
        let mut w: tantivy::IndexWriter = raw.writer_with_num_threads(1, 64 << 20).unwrap();
        w.set_merge_policy(Box::new(NoMergePolicy));
        let mut state = 7u64;
        let mut in_100 = || {
            // An LCG's high bits.
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            (state >> 33) % 100
        };
        for i in 0..DOCS {
            let mut name = Vec::new();
            for (text, share, last) in texts {
                if i < last && in_100() < share {
                    name.push(text);
                    // Some twice, so frequencies differ too.
                    if in_100() < 20 {
                        name.push(text);
                    }
                }
            }
            let mut d = TantivyDocument::new();
            d.add_u64(f.id, i + 1);
            d.add_text(f.name, name.join(" "));
            d.add_text(f.text, name.join(" "));
            let stems = name.iter().filter_map(|t| crate::stem::light_stem(t));
            d.add_text(f.title_stem, stems.collect::<Vec<_>>().join(" "));
            d.add_u64(f.size, in_100());
            d.add_u64(f.junk, in_100());
            let movie = i < 6_000 && in_100() < 50;
            d.add_text(f.tag, if movie { "type:movie" } else { "type:tv" });
            w.add_document(d).unwrap();
            let seeders = if i < 7_500 { in_100() as u32 } else { 0 };
            let swarm = SwarmHot {
                seeders,
                leechers: in_100() as u32,
                trackers: 1,
                dht: NEVER,
            };
            hot.set_swarm(i + 1, swarm);
            if i == 9_500 {
                w.commit().unwrap();
            }
        }
        w.commit().unwrap();
        drop(w);
        reader.reload().unwrap();
        delete(&index, (1..=DOCS).filter(|id| id % 97 == 0));
        hot.epoch();
        index.with_hot(hot)
    });
    &INDEX
}

/// What a scan in pieces may have beside words or a phrase, and what it
/// may not.
fn beside() -> impl Strategy<Value = String> {
    let n = || 1u64..100;
    let swarm = |n: u64| format!("seeders:>={n}");
    prop_oneof![
        4 => (n(), n()).prop_map(|(a, b)| format!("size:{}..{}", a.min(b), a.max(b))),
        3 => n().prop_map(swarm),
        2 => n().prop_map(|a| format!("junk:<{a}")),
        1 => (n(), n()).prop_map(|(a, b)| format!("(leechers:>={a} | seeders:>={b})")),
        5 => (n(), 0u64..40, n())
            .prop_map(|(a, len, b)| format!("(size:{a}..{} | seeders:>={b})", a + len)),
        2 => (n(), n()).prop_map(|(a, b)| format!("(size:<{a} | junk:>={b})")),
        1 => Just("type:movie".to_owned()),
        2 => Just("type:movie,tv".to_owned()),
        1 => Just("-type:movie".to_owned()),
        2 => Just("hidden:false".to_owned()),
        1 => Just("-(size:<20 | web-dl)".to_owned()),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(400))]

    /// Every match has the score, to the bit, that a scan of whole
    /// segments gives it, however the segments are cut: joined words, the
    /// stem tier, alternatives of ranges, and three and more clauses that
    /// score. Then the order is the same too.
    #[test]
    fn a_score_does_not_depend_on_where_a_piece_starts(
        words in prop_oneof![
            9 => proptest::collection::vec(
                proptest::sample::select(vec![
                    "the", "x264", "golfs", "golf", "runs", "web-dl", "blu-ray", "web",
                ]),
                1..4,
            ).prop_map(|w| w.join(" ")),
            1 => Just("\"web dl\"".to_owned()),
            1 => Just("\"the x264\"".to_owned()),
        ],
        beside in proptest::collection::vec(beside(), 0..4),
        stems in any::<bool>(),
        // Down to one document each, seldom: that's a scorer a document.
        piece in prop_oneof![
            1 => 1u32..4,
            4 => 30u32..600,
            12 => 600u32..9_000,
            1 => Just(4_096u32),
        ],
    ) {
        let text = format!("{words} {}", beside.join(" "));
        let index = long_index().clone().with_sort_pieces(piece);
        let node = crate::parse(&text).unwrap();
        let mut compiled = match index.query_stemmed(&node, NOW, 0) {
            Some(c) if stems => c,
            _ => index.query(&node, NOW),
        };
        let searcher = index.searcher();
        let cancel = CancelToken::new();
        let mut scan = |pieces: Option<Pieces>| {
            compiled.pieces = pieces.unwrap_or(compiled.pieces);
            let (all, n) = score_top(&searcher, &compiled, None, 20_000, &cancel).unwrap();
            let bits = all.iter().map(|s| (s.addr, s.score.to_bits()));
            (n, bits.collect::<Vec<_>>())
        };
        let cut = scan(None);
        let whole = scan(Some(Pieces::WHOLE));
        prop_assert_eq!(cut.0, whole.0, "{} in pieces of {}", text, piece);
        let differs = cut.1.iter().zip(&whole.1).find(|(a, b)| a != b);
        prop_assert!(differs.is_none(), "{text} in pieces of {piece}: {differs:?}");
    }
}

/// Pieces of 1,000 documents a segment of 20,000 is scanned in, for `q`.
fn cut(q: &str, stems: bool) -> usize {
    let index = SearchIndex::in_memory().unwrap().with_sort_pieces(1_000);
    let node = crate::parse(q).unwrap();
    let compiled = if stems {
        index.query_stemmed(&node, NOW, 0).unwrap()
    } else {
        index.query(&node, NOW)
    };
    compiled.pieces.ranges(20_000).count()
}

/// The API's visibility clauses are among those a phrase, or words, are
/// split beside.
#[test]
fn a_phrase_or_words_beside_cheap_clauses_are_scanned_in_pieces() {
    for beside in [
        "size:>1GB",
        "hidden:false -type:adult size:>1GB seeders:>3",
        "(seeders:>=5 | trackers:>=3)",
        "-ext:mkv,avi,mp4,ts size:>1GB",
    ] {
        for q in ["\"alpha bravo\"", "alpha", "alpha bravo carol", "web-dl"] {
            assert_eq!(cut(&format!("{q} {beside}"), false), 20, "{q} {beside}");
        }
    }
    // As the benchmark's searches are, hidden torrents left out.
    for q in [
        "264 files:>=10 size:<500MB hidden:false",
        "264 private:no size:1GB..8GB hidden:false",
        "264 -seeders:0 hidden:false",
        "264 (dht:>100 | leechers:>=10) hidden:false",
        "264 codec:h265 res:2160p junk:<20 hidden:false",
        "\"1080p web\" hidden:false",
    ] {
        assert_eq!(cut(q, false), 20, "{q}");
    }
    // Two clauses add alike in either order, whatever they cost.
    let either = "seeders:>3 (size:>1GB | seeders:>5)";
    for q in ["alpha", "web-dl", "\"alpha bravo\""] {
        assert_eq!(cut(&format!("{q} {either}"), false), 20, "{q}");
    }
    assert_eq!(cut("runs golfs size:>1GB", true), 20);
    // Three don't, where one is a union.
    for q in [
        "alpha bravo seeders:>3 (size:>1GB | seeders:>5)",
        "alpha seeders:>3 type:movie,tv (size:>1GB | seeders:>5)",
        "\"alpha bravo\" type:movie,tv verified:yes,imported (size:>1GB | seeders:>5)",
        "the web-dl x264 seeders:6..8",
        "264 ext:flac,mp3 size:>1GB hidden:false",
    ] {
        assert_eq!(cut(q, false), 1, "{q}");
    }
    assert_eq!(cut("runs golfs the size:>1GB", true), 1);
    // Without a column to check, only a phrase is.
    assert_eq!(cut("\"alpha bravo\" type:movie", false), 20);
    assert_eq!(cut("alpha type:movie", false), 1);
    for q in [
        "",
        "size:>1GB",
        "\"alpha bravo\" carol",
        "\"alpha bravo\" \"bravo carol\"",
        "\"alpha bravo\" al*",
        "\"alpha bravo\" /lph/",
        "\"alpha bravo\" file:(carol)",
        "\"alpha bravo\" OR carol",
        "\"alpha bravo\" -carol",
        "\"alpha bravo\" type:movie,tv,music",
        "alpha file:(carol)",
        "alpha OR bravo",
        "alpha name:bravo size:>1GB",
        "alpha type:movie,tv,music size:>1GB",
    ] {
        assert_eq!(cut(q, false), 1, "{q}");
    }
}

/// The pieces of a segment follow each other from its first document to
/// its last, whatever its size.
#[test]
fn pieces_cover_a_segment() {
    let index = SearchIndex::in_memory().unwrap();
    for q in ["\"alpha bravo\"", "alpha size:>1GB", "al*"] {
        let node = crate::parse(q).unwrap();
        for docs in [1, 7, 100, u32::MAX] {
            let pieces = index
                .clone()
                .with_sort_pieces(docs)
                .query(&node, NOW)
                .pieces;
            for max in [0, 1, 6, 7, 8, 29, 1_000] {
                let mut next = 0;
                for r in pieces.ranges(max) {
                    assert_eq!(r.start, next, "{q} {docs} {max}");
                    assert!(r.end > r.start || max == 0, "{q} {docs} {max}");
                    next = r.end;
                }
                assert_eq!(next, max, "{q} {docs}");
            }
        }
    }
}

/// What a lease holds before its first page, and that any page frees it.
#[test]
fn the_candidates_are_small_and_go_with_the_first_page() {
    let (index, _) = hot_index(3_000);
    let cancel = CancelToken::new();
    let kept = |l: &Lease| match &*lock(&l.first) {
        None => 0,
        Some(First::Scored { top, .. }) => top.capacity() * size_of::<Scored>(),
        Some(First::Field { top, .. }) => top.capacity() * size_of::<sorted::Rank>(),
    };
    let node = crate::parse("common").unwrap();
    for sort in [Sort::Relevance, Sort::Seeders { desc: true }] {
        let take = || Lease::new(index.clone(), &node, NOW, sort, &cancel).unwrap();
        let l = take();
        let bytes = kept(&l);
        assert!(bytes > 0 && bytes <= 101 * 24, "{sort:?}: {bytes} bytes");
        let first = l.page(Start::Offset(0), 50, &cancel).unwrap();
        assert_eq!(kept(&l), 0, "{sort:?}");
        // Read again, it scans, to the same page.
        assert_eq!(l.page(Start::Offset(0), 50, &cancel).unwrap(), first);
        // A page elsewhere frees them too.
        let l = take();
        l.page(Start::After(first.next.unwrap()), 50, &cancel)
            .unwrap();
        assert_eq!(kept(&l), 0, "{sort:?}");
    }
}

/// The first page's pass knows the number of torrents however many match,
/// but the groups of that many are still only estimated unless asked for,
/// as they were when the torrents were too.
#[test]
fn many_matches_are_counted_and_their_groups_still_estimated() {
    let n = 2 * count::EXACT_UP_TO + 1_000;
    let (index, _) = index_with(n as u64, 1);
    merge(&index);
    let index = Arc::new(index);
    let cancel = CancelToken::new();
    let take = |read| {
        let (node, sort) = (Node::All, Sort::Relevance);
        Lease::new_at(index.clone(), &node, NOW, 0, sort, read, &cancel).unwrap()
    };
    let l = take(FirstRead::USUAL);
    assert_eq!((l.total().value, l.total().approx), (n, false));
    assert!(take(FirstRead::Count).total().approx);
    assert!(crate::collapse::groups(&l, false, &cancel).unwrap().approx);
    let l = take(FirstRead::USUAL);
    let asked = crate::collapse::groups(&l, true, &cancel).unwrap();
    assert_eq!((asked.value, asked.approx), (n, false));
}

/// Cancelled partway through the one pass, relevance and a sort alike:
/// no lease with a count of part of the matches.
#[test]
fn a_cancelled_one_pass_stops_early_and_gives_nothing() {
    let (index, _) = index_with(50_000, 2);
    let s = index.searcher();
    let bound = 1_000 + s.segment_readers().len() * CHECK_EVERY as usize;
    let cancel = CancelToken::new();
    let (c, visits) = tripwire(1_000, &cancel);
    let r = score_top(&s, &c, None, 201, &cancel);
    assert!(matches!(r, Err(Error::Cancelled)), "{r:?}");
    let went = visits.load(Ordering::Relaxed);
    assert!(went <= bound, "visited {went}, bound {bound}");
    // Out of time before it starts.
    let late = CancelToken::new().with_budget(Duration::ZERO);
    let r = Lease::new(
        Arc::new(index),
        &crate::parse("common").unwrap(),
        NOW,
        Sort::Relevance,
        &late,
    );
    assert!(matches!(r, Err(Error::OutOfTime)), "{r:?}");
}

/// A phrase whose words are in every document, but in its order only in
/// two: finding the second reads thousands of documents in one step. The
/// token stops in between, and each pass says so, rather than answering
/// with the part it had.
#[test]
fn a_phrase_that_ends_with_the_token_is_no_short_answer() {
    const DOCS: usize = 4_000;
    const FIRST: usize = 1_500;
    let index = SearchIndex::in_memory().unwrap();
    let f = *index.fields();
    let (raw, reader) = index.raw();
    let mut w: tantivy::IndexWriter = raw.writer_with_num_threads(1, 15 << 20).unwrap();
    for i in 0..DOCS {
        let found = i == FIRST || i + 1 == DOCS;
        let mut d = TantivyDocument::new();
        d.add_u64(f.id, i as u64 + 1);
        d.add_text(f.name, if found { "alpha bravo" } else { "bravo alpha" });
        d.add_u64(f.size, 1);
        w.add_document(d).unwrap();
    }
    w.commit().unwrap();
    reader.reload().unwrap();
    let s = index.searcher();
    // Under one check of the scans' own, so only the phrase can notice.
    assert!(DOCS < CHECK_EVERY as usize);
    let with_trip = |at: usize| {
        let token = CancelToken::new();
        let (trip, _) = tripwire(at, &token);
        let phrase = index.query(&crate::parse("\"alpha bravo\"").unwrap(), NOW);
        let clauses: Vec<(Occur, Box<dyn Query>)> =
            vec![(Occur::Must, phrase.query), (Occur::Must, trip.query)];
        let compiled = Compiled {
            query: Box::new(BooleanQuery::new(clauses)),
            ..trip
        };
        (compiled, token)
    };
    let by_size = Order {
        by: By::Fast {
            field: "size",
            signed: false,
        },
        desc: true,
    };
    type Pass<'a> = &'a dyn Fn(&Compiled, &CancelToken) -> Result<usize>;
    let passes: [(&str, Pass<'_>); 4] = [
        ("relevance", &|c, t| Ok(score_top(&s, c, None, 201, t)?.1)),
        ("sorted", &|c, t| {
            let cache = sorted::SegmentCache::default();
            Ok(sorted::search_cancellable(&s, &cache, c, by_size, 0..51, u32::MAX, t)?.1)
        }),
        ("count", &|c, t| count::exact(&s, c, t)),
        ("recovery's count", &|c, t| {
            Ok(count::total_up_to(&s, c, t, count::Policy::default())?.value)
        }),
    ];
    for (name, pass) in passes {
        let (c, token) = with_trip(usize::MAX);
        assert_eq!(pass(&c, &token).unwrap(), 2, "{name}");
        // Stopped on the way to the first match, noticed after it.
        let (c, token) = with_trip(FIRST - 10);
        let r = pass(&c, &token);
        assert!(matches!(r, Err(Error::Cancelled)), "{name}: {r:?}");
    }
    // An alternative beside the phrase carries the walk on to the end of
    // each sampled slice; the phrase still ended early.
    let token = CancelToken::new();
    let (trip, _) = tripwire(FIRST - 10, &token);
    let phrase = index.query(&crate::parse("\"alpha bravo\"").unwrap(), NOW);
    let clauses: Vec<(Occur, Box<dyn Query>)> =
        vec![(Occur::Should, trip.query), (Occur::Should, phrase.query)];
    let c = Compiled {
        query: Box::new(BooleanQuery::new(clauses)),
        ..trip
    };
    let r = count::estimate_with(&s, &c, &token, 1_000);
    assert!(matches!(r, Err(Error::Cancelled)), "a sample: {r:?}");
}

/// Swarm values that move between the lease and its first page: the page
/// is as the lease ranked it, and the next one starts after the value its
/// last hit was ranked by, so nothing that stayed put repeats or is
/// skipped.
#[test]
fn a_scrape_before_the_first_page_moves_no_other_hit() {
    let (index, hot) = hot_index(400);
    let cancel = CancelToken::new();
    let node = Node::All;
    let sort = Sort::Seeders { desc: true };
    let lease = || Lease::new(index.clone(), &node, NOW, sort, &cancel).unwrap();
    let still = lease();
    let want: Vec<u64> = ids(&still.page(Start::Offset(0), 400, &cancel).unwrap()).collect();
    for seeders in [1_000, 0] {
        let l = lease();
        let moved = want[49];
        let was = hot.get(HotCol::Seeders, moved);
        let set = |seeders| {
            hot.set_swarm(
                moved,
                SwarmHot {
                    seeders,
                    leechers: 0,
                    trackers: 0,
                    dht: NEVER,
                },
            )
        };
        set(seeders);
        let first = l.page(Start::Offset(0), 50, &cancel).unwrap();
        let mut got: Vec<u64> = ids(&first).collect();
        let next = Start::After(first.next.unwrap());
        got.extend(ids(&l.page(next, 400, &cancel).unwrap()));
        // It may come again further down; the others are as they were.
        let others =
            |v: &[u64]| -> Vec<u64> { v.iter().copied().filter(|i| *i != moved).collect() };
        assert_eq!(others(&got), others(&want), "moved to {seeders}");
        set(was);
        hot.epoch();
    }
}
