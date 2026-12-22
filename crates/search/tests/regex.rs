//! Regex search end to end (architecture §8, RX-1): `/…/` and
//! `name:/…/` parse, run the trigram prefilter (`marker OR plan`) and
//! verify the stored name; what they find is exactly what the pattern
//! matches, whether or not the prefilter ran, and a stop is reported.

use lodestar_bencode::{OwnedValue, to_vec};
use lodestar_metainfo::Info;
use std::sync::Arc;
use std::time::{Duration, Instant};

use lodestar_search::{
    CancelToken, Due, FacetParams, Lease, LeaseConfig, Leases, MAX_REGEX_CLAUSES, Node,
    PercolateLimits, REGEX_TOO_MANY, SearchIndex, Sort, Start, facets, parse, percolate, recovery,
    regex_verify,
};
use lodestar_store::{NewTorrent, SourceId, Store, StoreConfig};
use proptest::prelude::*;

const NOW: i64 = 1_767_225_600;

fn info_of(name: &str, i: usize, length: i64) -> Vec<u8> {
    let d = |e: Vec<(&str, OwnedValue)>| {
        OwnedValue::Dict(
            e.into_iter()
                .map(|(k, v)| (k.as_bytes().to_vec(), v))
                .collect(),
        )
    };
    to_vec(&d(vec![
        ("length", OwnedValue::Int(length)),
        ("name", OwnedValue::Bytes(name.as_bytes().to_vec())),
        ("piece length", OwnedValue::Int(1 << 18)),
        // Distinct pieces, so equal names are distinct torrents.
        (
            "pieces",
            OwnedValue::Bytes((i as u32).to_le_bytes().repeat(5)),
        ),
    ]))
}

fn index_of(names: &[String]) -> SearchIndex {
    index_in(names, 1, false)
}

/// `names` indexed in `commits` commits, each a segment of its own. With
/// `varied`, each torrent's size and each commit's discovery date
/// differ, for the range and date clauses of the property tests.
fn index_in(names: &[String], commits: usize, varied: bool) -> SearchIndex {
    let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
    let index = SearchIndex::in_memory().unwrap();
    let mut w = index.writer(15 << 20).unwrap();
    let per = names.len().div_ceil(commits.max(1)).max(1);
    for (c, chunk) in names.chunks(per).enumerate() {
        let first = c * per;
        let raws: Vec<Vec<u8>> = chunk
            .iter()
            .enumerate()
            .map(|(j, n)| {
                let i = first + j;
                let length = if varied {
                    (1 << 20) * (1 + i as i64 % 7)
                } else {
                    1 << 20
                };
                info_of(n, i, length)
            })
            .collect();
        let infos: Vec<Info> = raws.iter().map(|r| Info::parse(r).unwrap()).collect();
        // Ten days apart a commit, the last one at `NOW`.
        let discovered_at = if varied {
            NOW - (commits - 1 - c) as i64 * 10 * 86_400
        } else {
            NOW
        };
        let batch: Vec<NewTorrent<'_>> = infos
            .iter()
            .zip(&raws)
            .map(|(info, raw)| NewTorrent {
                info,
                raw_info: Some(raw),
                discovered_at,
                metadata_at: discovered_at,
                extra_flags: 0,
                source: SourceId::new(0).unwrap(),
            })
            .collect();
        store.insert(&batch).unwrap();
        while w.catch_up(&mut store, 1000).unwrap() > 0 {}
        w.commit().unwrap();
    }
    index
}

fn found(index: &SearchIndex, ast: &Node) -> Vec<String> {
    let hits = index.search(&index.query(ast, NOW), 1000).unwrap().hits;
    let mut names = index.names(&hits).unwrap();
    names.sort();
    names
}

fn find(index: &SearchIndex, q: &str) -> Vec<String> {
    found(index, &parse(q).unwrap_or_else(|e| panic!("{q}: {e}")))
}

/// What `pattern` matches among `names`, by brute force.
fn expected(names: &[String], pattern: &str) -> Vec<String> {
    let re = regex::Regex::new(&format!("(?i){pattern}")).unwrap();
    let mut out: Vec<String> = names.iter().filter(|n| re.is_match(n)).cloned().collect();
    out.sort();
    out
}

fn long_name() -> String {
    // Past the trigram prefix: its grams aren't indexed, the marker is.
    format!("{} Tail.Zqxv.Part", "Filler.Words.".repeat(10))
}

fn corpus() -> (SearchIndex, Vec<String>) {
    let names: Vec<String> = [
        "Show.Name.S01E02.1080p.WEB",
        "show name s03e10 720p",
        "Other.Show.S10E01",
        "Movie (2019) [1080p]",
        "ΣΟΦΙΑ documentary",
        "AC/DC Live",
        "ab",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .chain([long_name()])
    .collect();
    (index_of(&names), names)
}

#[test]
fn regex_literals_parse_and_render_back() {
    let n = parse(r"/S0[1-9]E\d+/").unwrap();
    assert_eq!(
        n,
        Node::Regex {
            pattern: r"S0[1-9]E\d+".into()
        }
    );
    assert_eq!(
        parse(r"name:/a b|c/").unwrap(),
        Node::Regex {
            pattern: "a b|c".into()
        }
    );
    // `\/` is a slash in the pattern; other escapes are the regex's.
    assert_eq!(
        parse(r"/AC\/DC\./").unwrap(),
        Node::Regex {
            pattern: r"AC/DC\.".into()
        }
    );
    for q in [r"/AC\/DC/", r"/a\\/", r"x -/y z/ (w | /v+/)", r"/\\\/x/"] {
        let n = parse(q).unwrap();
        assert_eq!(parse(&n.to_query()).unwrap(), n, "{q}");
    }
}

#[test]
fn bad_regexes_are_refused_with_their_code_and_place() {
    assert!(parse("//").unwrap_err().message.contains("empty"));
    let e = parse("x /a(b/").unwrap_err();
    assert!(e.message.contains("regex_syntax"), "{e}");
    assert_eq!((e.start, e.end), (2, 7));
    let e = parse(&format!("/{}/", "a".repeat(513))).unwrap_err();
    assert!(e.message.contains("regex_too_long"), "{e}");
    let e = parse(r"/(?s)a/").unwrap_err();
    assert!(e.message.contains("regex_flag_not_allowed"), "{e}");
    // `file:(…)` doesn't take one.
    assert!(parse("file:(/a/)").is_err());
}

#[test]
fn regex_search_finds_what_the_pattern_matches() {
    let (ix, names) = corpus();
    for p in [
        r"S0[1-9]E\d+",
        r"s\d\de\d\d",
        r"(?-i)S\d",
        r"\(\d{4}\)",
        "σοφ",
        "AC/DC",
        "zqxv",
        r"words\.filler",
        ".",
        "ab",
        "[^\\s\\S]",
        "1080p|720p",
    ] {
        let q = format!("/{}/", p.replace('/', "\\/"));
        assert_eq!(find(&ix, &q), expected(&names, p), "{q}");
    }
    // The long name matches past the prefix through the marker.
    assert_eq!(find(&ix, "/zqxv/"), [long_name()]);
    // With other clauses, and negated.
    assert_eq!(find(&ix, r"show /s\d\de1\d/"), ["show name s03e10 720p"]);
    let mut not_web = expected(&names, ".");
    not_web.retain(|n| !n.contains("WEB"));
    assert_eq!(find(&ix, "-/web/"), not_web);
}

/// A token whose search's regex budget is already spent.
fn spent() -> CancelToken {
    let t = CancelToken::new();
    t.regex_deadline(Duration::ZERO);
    t
}

#[test]
fn a_stopped_verify_is_reported_and_answers_consistently() {
    let (ix, _) = corpus();
    let ast = parse("/show/").unwrap();
    let full = ix.query(&ast, NOW);
    assert_eq!(ix.search(&full, 50).unwrap().total, 3);
    assert!(!regex_verify::stopped(&full));
    // The budget runs out before the first candidate: nothing verified,
    // and the result says it's partial, on every pass.
    let cut = ix.query_cancelled(&ast, NOW, 0, &spent()).unwrap();
    for _ in 0..2 {
        let r = ix.search(&cut, 50).unwrap();
        assert_eq!((r.hits.len(), r.total), (0, 0));
        assert!(regex_verify::stopped(&cut));
    }
}

/// X-regex-permit: an index whose regex verifies can get no permit
/// stops each one at once and says so: a search, a lease and every page
/// of it, never a silent short answer. Plain words are unaffected.
#[test]
fn a_verify_with_no_permit_stops_at_once_and_is_reported() {
    let (ix, names) = corpus();
    let ix = Arc::new(ix.with_regex_permits(0));
    // A long budget, so "at once" is told from "out of time" on a slow
    // runner.
    regex_verify::set_budget_on_this_thread(Some(Duration::from_secs(60)));
    let start = Instant::now();
    let q = ix.query(&parse("/show/").unwrap(), NOW);
    let r = ix.search(&q, 50).unwrap();
    assert_eq!((r.hits.len(), r.total), (0, 0));
    assert!(regex_verify::stopped(&q));
    let lease = Lease::new(
        ix.clone(),
        &parse("/show/").unwrap(),
        NOW,
        Sort::Relevance,
        &CancelToken::new(),
    )
    .unwrap();
    assert!(lease.regex_stopped());
    assert!(
        lease
            .page(Start::Offset(0), 50, &CancelToken::new())
            .unwrap()
            .hits
            .is_empty()
    );
    // Without waiting out its 60 s budget.
    assert!(start.elapsed() < Duration::from_secs(30));
    regex_verify::set_budget_on_this_thread(None);
    assert_eq!(find(&ix, "show").len(), 3, "{names:?}");
}

/// S8-10 item 6: a pass verifies under its own token, never under the
/// token of the request that compiled the query, which may be gone.
#[test]
fn a_later_pass_verifies_under_its_own_token_not_the_compiles() {
    let (ix, _) = corpus();
    let compiling = CancelToken::new();
    let q = ix
        .query_cancelled(&parse("/show/").unwrap(), NOW, 0, &compiling)
        .unwrap();
    compiling.cancel();
    let r = ix.search(&q, 50).unwrap();
    assert_eq!(r.total, 3);
    assert!(!regex_verify::stopped(&q));
}

#[test]
fn a_query_holds_at_most_four_regexes() {
    let four = "/a1/ /b2/ (/c3/ | x) -/d4/";
    assert_eq!(parse(four).unwrap().regex_clauses(), MAX_REGEX_CLAUSES);
    let five = format!("{four} name:/e5/");
    let e = parse(&five).unwrap_err();
    assert_eq!(e.reason, Some(REGEX_TOO_MANY));
    assert_eq!(e.message, "Use at most 4 /regex/ terms in one search.");
    // At the fifth.
    assert_eq!(&five[e.start..e.end], "name:/e5/");
    // Refused patterns carry their code as the reason too.
    assert_eq!(parse("/a(b/").unwrap_err().reason, Some("regex_syntax"));
    assert_eq!(parse("//").unwrap_err().reason, None);
}

#[test]
fn a_stored_query_over_the_cap_matches_nothing_and_verifies_nothing() {
    let (ix, _) = corpus();
    let every = |n: usize| Node::And {
        of: (0..n)
            .map(|_| Node::Regex {
                pattern: ".".into(),
            })
            .collect(),
    };
    assert_eq!(found(&ix, &every(MAX_REGEX_CLAUSES)).len(), 8);
    let over = ix.query(&every(MAX_REGEX_CLAUSES + 1), NOW);
    assert_eq!(ix.search(&over, 50).unwrap().total, 0);
    assert!(!regex_verify::stopped(&over));
}

#[test]
fn slashes_delimit_a_regex_only_where_a_pattern_can_start_and_end() {
    let words = |q: &str| !parse(q).unwrap().has_regex();
    // An opening `/` before a space, or a closing one inside a word, is
    // plain text.
    assert!(words("tv / movies / 1080p"));
    assert!(words("/usr/bin"));
    assert!(words("/a/b"));
    assert!(words("x / y/"));
    // Before whitespace, `)` or the end, it closes one.
    for q in [
        "/a/",
        "/a/ b",
        "(/a/)",
        "x (y | /a b/)",
        "name:/a/",
        "/a/(b)",
        "/a/|b",
    ] {
        assert!(parse(q).unwrap().has_regex(), "{q}");
    }
    // Fuzz find: `/or/` before `(` was a word that rendered as a regex.
    let n = parse("/or/(krk:ipfs) x").unwrap();
    assert_eq!(parse(&n.to_query()).unwrap(), n);
    assert!(n.has_regex());
    // Fuzz find: a phrase's text is rewritten when rendered (`\x0b`
    // becomes a space), so a bare `"` ends the scan: a slash before a
    // phrase stays a word, whatever the phrase holds.
    let q = "/a\"b\x0b\x0b/\x0bc\" d";
    let n = parse(q).unwrap();
    assert!(!n.has_regex());
    assert_eq!(parse(&n.to_query()).unwrap(), n);
    let crash = "/\0C&C\"4wn\0\0!\0teccco5 -sig| s0g44bb1 -s\x0b\x0b\x0b/\x0b\0C\"Ane8";
    let n = parse(crash).unwrap();
    assert_eq!(parse(&n.to_query()).unwrap(), n);
    assert!(words("/a\"b/\" c"));
    // A quote in a pattern is written `\"`, and renders back so.
    let n = parse(r#"/say \"hi\"/"#).unwrap();
    assert_eq!(
        n,
        Node::Regex {
            pattern: r#"say "hi""#.into()
        }
    );
    assert_eq!(n.to_query(), r#"/say \"hi\"/"#);
    let stored = Node::Regex {
        pattern: r#"a\\"b/c"#.into(),
    };
    assert_eq!(parse(&stored.to_query()).unwrap(), stored);
    // A lone `/` is a word, at the end too.
    assert!(words("x /"));
    assert!(words("/ "));
    assert!(words("(x /)"));
    // A `/` before `)` never opens one, even with a `/` further on.
    assert!(words("(x /) y/"));
    let n = parse("(x /) y/").unwrap();
    assert_eq!(parse(&n.to_query()).unwrap(), n);
    // Unclosed, it's plain words too, and the word renders back as itself.
    for q in [
        "/abc",
        "x /abc",
        "/usr",
        "movies /2023",
        "/a/b/c",
        "name:/usr/bin",
        "name:/usr",
    ] {
        let n = parse(q).unwrap();
        assert!(!n.has_regex(), "{q}");
        assert_eq!(parse(&n.to_query()).unwrap(), n, "{q}");
    }
    // `name:` is lowercase, like every field: another case is an error,
    // not a silent word search.
    for q in ["Name:/x/", "NAME:/x/ y"] {
        let e = parse(q).unwrap_err();
        assert!(e.message.contains("lowercase"), "{q}: {e}");
    }
    assert!(parse("Name:x").is_ok(), "a plain word, as `Title:x` is");
    // Still an error when it delimits one but is empty.
    assert!(parse("// x").unwrap_err().message.contains("empty"));
    // `file:(…)` is looked inside, though the parser refuses one there.
    let stored = Node::File {
        of: Box::new(Node::Regex {
            pattern: "a".into(),
        }),
    };
    assert!(stored.has_regex());
}

/// S8-11: the clauses of one search share one deadline. Spent before
/// the search, all four at the cap stop at once, not after a budget
/// each; facets and recovery under the same token share it too
/// (`cache.rs`, `recovery.rs`).
#[test]
fn every_clause_of_a_search_shares_one_regex_budget() {
    let (ix, _) = corpus();
    let ast = parse("/s/ /o/ /w/ /h/").unwrap();
    assert_eq!(found(&ix, &ast).len(), 3);
    let started = Instant::now();
    let q = ix.query_cancelled(&ast, NOW, 0, &spent()).unwrap();
    assert_eq!(ix.search(&q, 50).unwrap().total, 0);
    assert!(regex_verify::stopped(&q));
    assert!(started.elapsed() < regex_verify::VERIFY_BUDGET);
    // A child with a budget of its own shares its parent's regex budget;
    // a regex scope has its own.
    let token = spent();
    let child = token.with_budget(Duration::from_secs(60));
    let q = ix.query_cancelled(&ast, NOW, 0, &child).unwrap();
    assert_eq!(ix.search(&q, 50).unwrap().total, 0);
    let scoped = token.regex_scope();
    let q = ix.query_cancelled(&ast, NOW, 0, &scoped).unwrap();
    assert_eq!(ix.search(&q, 50).unwrap().total, 3);
}

/// S8-10: a lease keeps only the verified matches, charged at their
/// size, and its pages agree with its count.
#[test]
fn a_lease_keeps_only_its_verified_matches_and_charges_them() {
    let names: Vec<String> = (0..200).map(|i| format!("Show {i} s01e{i:02}")).collect();
    let ix = Arc::new(index_of(&names));
    let segments = ix.segments();
    let lease = |q: &str, token: &CancelToken| {
        Lease::new(ix.clone(), &parse(q).unwrap(), NOW, Sort::Relevance, token).unwrap()
    };
    // At the cap, every clause matching every name: the worst case is a
    // bitset per clause per segment, plus a fixed overhead.
    let all = lease(r"/show/ /s01/ /e/ /\d/", &CancelToken::new());
    assert_eq!(all.total().value, 200);
    let bound = MAX_REGEX_CLAUSES * (1024 + segments * (64 + 200 / 8 + 8));
    assert!(
        all.regex_bytes() > 0 && all.regex_bytes() <= bound,
        "{}",
        all.regex_bytes()
    );
    // Pages read the kept matches (the verifiers are gone), and agree
    // with the count.
    let mut seen = 0;
    let mut start = Start::Offset(0);
    loop {
        let page = all.page(start, 50, &CancelToken::new()).unwrap();
        seen += page.hits.len();
        match page.next {
            Some(p) => start = Start::After(p),
            None => break,
        }
    }
    assert_eq!(seen, 200);
    // A sparse match keeps a short id list.
    let one = lease("/show 7 /", &CancelToken::new());
    assert_eq!(one.total().value, 1);
    assert!(one.regex_bytes() < all.regex_bytes() / MAX_REGEX_CLAUSES);
    // Stopped: no matches kept, and every page says so.
    let cut = lease("/show/", &spent());
    assert!(cut.regex_stopped());
    assert_eq!(cut.total().value, 0);
    assert!(
        cut.page(Start::Offset(0), 50, &CancelToken::new())
            .unwrap()
            .hits
            .is_empty()
    );
    // Without a regex: nothing charged.
    assert_eq!(lease("show", &CancelToken::new()).regex_bytes(), 0);
    // Leases charge it. Each client may hold a quarter of
    // `max_regex_bytes`, here two leases' worth: a third pushes out its
    // own least recently used, never another client's or a plain lease.
    let at_cap = || Arc::new(lease(r"/show/ /s01/ /e/ /\d/", &CancelToken::new()));
    let bytes = all.regex_bytes();
    let leases = Leases::new(LeaseConfig {
        max_regex_bytes: 4 * 2 * bytes + 3,
        ..LeaseConfig::default()
    });
    let plain = leases.insert(Arc::new(lease("show", &CancelToken::new())), 1);
    let other = leases.insert(at_cap(), 2);
    let a = leases.insert(at_cap(), 1);
    let b = leases.insert(at_cap(), 1);
    // `a` is used again, so `b` is now the least recently used.
    leases.get(&a, 1).unwrap();
    let c = leases.insert(at_cap(), 1);
    assert!(
        leases.get(&b, 1).is_err(),
        "its own least recently used went"
    );
    for (id, client) in [(a, 1), (c, 1), (other, 2), (plain, 1)] {
        assert!(leases.get(&id, client).is_ok());
    }
    // Client 2, under its share, adds one without touching client 1's.
    let other2 = leases.insert(at_cap(), 2);
    for (id, client) in [(a, 1), (c, 1), (other, 2), (other2, 2)] {
        assert!(leases.get(&id, client).is_ok());
    }

    // Past the total with five clients each within its share: the least
    // recently used lease of the client that will hold the most goes. A
    // share of one lease: clients 1 to 4 hold one each, client 1 is used
    // again, and client 5's makes five against room for four. All hold
    // one (client 5 its incoming one, but it has none to give), so the
    // oldest of the others' goes: client 2's.
    let total = |leases: &Leases, ids: &[(lodestar_search::LeaseId, u64)]| {
        ids.iter()
            .filter_map(|(id, c)| leases.get(id, *c).ok())
            .map(|l| l.regex_bytes())
            .sum::<usize>()
    };
    let max = 4 * bytes + 3;
    let leases = Leases::new(LeaseConfig {
        max_regex_bytes: max,
        ..LeaseConfig::default()
    });
    let mut held: Vec<(lodestar_search::LeaseId, u64)> =
        (1..=4).map(|c| (leases.insert(at_cap(), c), c)).collect();
    leases.get(&held[0].0, 1).unwrap();
    held.push((leases.insert(at_cap(), 5), 5));
    let alive: Vec<u64> = held
        .iter()
        .filter(|(id, c)| leases.get(id, *c).is_ok())
        .map(|(_, c)| *c)
        .collect();
    assert_eq!(alive, [1, 3, 4, 5]);
    assert!(total(&leases, &held) <= max);
    // The incoming lease counts for its inserter: with a share of two,
    // clients 1 to 4 hold two each, and client 5's second insert leaves
    // it at two too, so on the tie its own first lease goes, not
    // another client's.
    let max = 8 * bytes + 3;
    let leases = Leases::new(LeaseConfig {
        max_regex_bytes: max,
        ..LeaseConfig::default()
    });
    let mut held: Vec<(lodestar_search::LeaseId, u64)> = Vec::new();
    for c in 1..=4 {
        for _ in 0..2 {
            held.push((leases.insert(at_cap(), c), c));
        }
    }
    let first5 = leases.insert(at_cap(), 5);
    // That one pushed out the oldest of a client with two: client 1's
    // first.
    assert!(leases.get(&held[0].0, 1).is_err());
    let second5 = leases.insert(at_cap(), 5);
    assert!(leases.get(&first5, 5).is_err(), "the inserter's own went");
    assert!(leases.get(&second5, 5).is_ok());
    for (id, c) in &held[1..] {
        assert!(leases.get(id, *c).is_ok(), "client {c} kept its leases");
    }
    held.push((second5, 5));
    assert!(total(&leases, &held) <= max);
}

/// Clears this thread's verify switches when a test ends, failed or not.
struct Reset;

impl Drop for Reset {
    fn drop(&mut self) {
        regex_verify::eager_on_this_thread(false);
        regex_verify::stop_after_candidates_on_this_thread(None);
        regex_verify::set_budget_on_this_thread(None);
    }
}

/// Every hit of `lease`, in order.
fn all_pages(lease: &Lease) -> Vec<u64> {
    let mut ids = Vec::new();
    let mut start = Start::Offset(0);
    loop {
        let page = lease.page(start, 50, &CancelToken::new()).unwrap();
        ids.extend(page.hits.iter().map(|h| h.id));
        match page.next {
            Some(p) => start = Start::After(p),
            None => return ids,
        }
    }
}

/// X-regex-lazy-verify: a word beside a pattern narrows what it
/// verifies. With a verify that stops after 20 candidates (a stop by
/// work, so it's the same on any machine), every candidate stops, as on
/// `main`, and the candidates the word keeps don't: the search, its
/// lease, the lease's facets and its recovery counts all finish, with
/// what the pattern matches.
#[test]
fn a_query_that_stopped_on_every_candidate_finishes_within_its_words() {
    let _reset = Reset;
    let mut names: Vec<String> = (0..300).map(|i| format!("Show.{i}.Common")).collect();
    names.extend(["Show.Rarity.A", "Show.Rarity.B", "Rarity.Only"].map(String::from));
    let ix = Arc::new(index_of(&names));
    let run = |q: &str| {
        let node = parse(q).unwrap();
        let compiled = ix.query(&node, NOW);
        let total = ix.search(&compiled, 1000).unwrap().total;
        let lease =
            Lease::new(ix.clone(), &node, NOW, Sort::Relevance, &CancelToken::new()).unwrap();
        (total, regex_verify::stopped(&compiled), lease)
    };
    regex_verify::stop_after_candidates_on_this_thread(Some(20));
    // As on `main`: the 303 candidates are verified first, and stop.
    regex_verify::eager_on_this_thread(true);
    for q in ["rarity /show/", "-common /show/"] {
        let (_, stopped, lease) = run(q);
        assert!(stopped && lease.regex_stopped(), "{q}");
    }
    regex_verify::eager_on_this_thread(false);
    for q in ["rarity /show/", "-common /show/", "rarity -/show/"] {
        let (total, stopped, lease) = run(q);
        assert!(!stopped && !lease.regex_stopped(), "{q}");
        let want = if q.contains("-/") { 1 } else { 2 };
        assert_eq!((total, lease.total().value), (want, want), "{q}");
        assert_eq!(all_pages(&lease).len(), want, "{q}");
        // The facet variants and recovery counts reuse the lease's
        // verified matches, or verify only what it left out.
        let got = facets(
            &lease,
            lease.node(),
            &[],
            &FacetParams::new(Default::default(), None, false),
            &CancelToken::new(),
        )
        .unwrap();
        assert!(
            !got.stopped && got.terms.iter().all(|(_, t)| !t.stopped),
            "{q}"
        );
        let removals: Vec<Node> = recovery::removals(lease.node())
            .into_iter()
            .map(|(_, n)| n)
            .collect();
        let totals = recovery::totals_on(
            &lease,
            &removals,
            &CancelToken::new(),
            Duration::from_secs(60),
        )
        .unwrap();
        // Dropping the pattern counts at once. Dropping the word leaves
        // the pattern alone, with every name a candidate: that stops as
        // it does on `main`.
        for (removed, total) in removals.iter().zip(&totals) {
            let alone = !format!("{removed:?}").contains("Word {");
            assert_eq!(total.is_none(), alone, "{q} without a clause: {removed:?}");
        }
    }
}

/// X-regex-lazy-verify: a search that finds nothing verifies
/// the candidates its words left out too, within its own budget, so its
/// recovery counts verify nothing and are those of verifying every
/// candidate (as on `main`), so they fit the API's 20 ms. A recovery
/// count that verified even one of the 20,000 names `rarity` leaves out
/// would stop here: a work limit of none is set while they're counted.
#[test]
fn recovery_counts_of_a_search_that_found_nothing_verify_nothing() {
    let _reset = Reset;
    let mut names: Vec<String> = (0..20_000).map(|i| format!("Show.{i}.Common")).collect();
    names.extend(["Rarity.Only", "Rarity.Again"].map(String::from));
    let ix = Arc::new(index_in(&names, 2, false));
    let node = parse("rarity /show/").unwrap();
    let removals: Vec<Node> = recovery::removals(&node)
        .into_iter()
        .map(|(_, n)| n)
        .collect();
    let lease = |eager| {
        regex_verify::eager_on_this_thread(eager);
        // A slow machine's debug build: the search has time to verify.
        regex_verify::set_budget_on_this_thread(Some(Duration::from_secs(120)));
        let lease =
            Lease::new(ix.clone(), &node, NOW, Sort::Relevance, &CancelToken::new()).unwrap();
        regex_verify::set_budget_on_this_thread(None);
        regex_verify::eager_on_this_thread(false);
        assert_eq!(lease.total().value, 0);
        assert!(!lease.regex_stopped());
        lease
    };
    // As on `main`: every candidate verified, counted without a limit.
    let eager = recovery::totals_on(
        &lease(true),
        &removals,
        &CancelToken::new(),
        Duration::from_secs(60),
    )
    .unwrap();
    let want = |v| {
        Some(lodestar_search::Total {
            value: v,
            approx: false,
        })
    };
    // The pattern first (a chip): without it, the two; without `rarity`,
    // every `Show` name.
    assert_eq!(eager, [want(2), want(20_000)]);
    let lazy = lease(false);
    regex_verify::stop_after_candidates_on_this_thread(Some(0));
    // A generous budget: `stop_after_candidates(Some(0))` is what proves
    // nothing is verified, and the real 20 ms would flake on a loaded runner.
    let got = recovery::totals_on(
        &lazy,
        &removals,
        &CancelToken::new(),
        Duration::from_secs(60),
    )
    .unwrap();
    assert_eq!(got, eager);
}

/// A search that found nothing but can't verify the candidates its words
/// left out in time is still whole: its own answer doesn't change, and
/// only the recovery count that needs them is absent, as on `main`
/// when the search stopped.
#[test]
fn a_search_that_found_nothing_is_whole_when_widening_runs_out() {
    let _reset = Reset;
    let mut names: Vec<String> = (0..300).map(|i| format!("Show.{i}.Common")).collect();
    names.extend(["Rarity.Only", "Rarity.Again"].map(String::from));
    let ix = Arc::new(index_in(&names, 2, false));
    let node = parse("rarity /show/").unwrap();
    // `rarity` keeps no candidate; the 300 it leaves out stop at 20.
    regex_verify::stop_after_candidates_on_this_thread(Some(20));
    let lease = Lease::new(ix.clone(), &node, NOW, Sort::Relevance, &CancelToken::new()).unwrap();
    assert_eq!(lease.total().value, 0);
    assert!(!lease.regex_stopped());
    let removals: Vec<Node> = recovery::removals(&node)
        .into_iter()
        .map(|(_, n)| n)
        .collect();
    let got = recovery::totals_on(
        &lease,
        &removals,
        &CancelToken::new(),
        Duration::from_secs(60),
    )
    .unwrap();
    let two = lodestar_search::Total {
        value: 2,
        approx: false,
    };
    assert_eq!(got, [Some(two), None]);
}

/// The budget still stops a pattern that's slow on every name, however
/// much the words beside it keep: the scope narrows the work, never the
/// bound on it (S8-11).
#[test]
fn the_budget_still_stops_a_slow_pattern_within_its_words() {
    let _reset = Reset;
    let names: Vec<String> = (0..200)
        .map(|i| format!("Show {i} {}", "word.".repeat(20)))
        .collect();
    let ix = index_of(&names);
    let slow = r"show (\w+\W?)+\d{5}";
    let run = |q: &str| {
        let compiled = ix.query(&parse(q).unwrap(), NOW);
        let total = ix.search(&compiled, 50).unwrap().total;
        (total, regex_verify::stopped(&compiled))
    };
    // A spent budget stops the verify however much the words keep.
    regex_verify::set_budget_on_this_thread(Some(Duration::ZERO));
    for q in [
        format!("/{slow}/"),
        format!("show /{slow}/"),
        format!("show word /{slow}/"),
        format!("-nothing /{slow}/"),
    ] {
        assert_eq!(run(&q), (0, true), "{q}");
    }
    // With time to spare it finishes, and nothing has five digits.
    regex_verify::set_budget_on_this_thread(Some(Duration::from_secs(60)));
    assert_eq!(run(&format!("show word /{slow}/")), (0, false));
}

/// r17: a percolation run's searches verify only within their range.
/// A stoppable search over one torrent's range stops on every candidate
/// eagerly, and finishes within the range. (A run's first search: the
/// next test; a promoted row's first due: `promoted.rs`.)
#[test]
fn a_percolation_range_narrows_what_a_stoppable_search_verifies() {
    let _reset = Reset;
    let names: Vec<String> = (0..300).map(|i| format!("Show {i}")).collect();
    let ix = index_of(&names);
    let node = parse("/show/").unwrap();
    let due = |watermark| Due {
        id: 7,
        watermark,
        query: &node,
        utc_offset: 0,
        count_only: false,
        stems: false,
        stoppable: true,
        hold_unresolved: false,
    };
    let limits = PercolateLimits {
        keep: 10,
        max_range: 1,
    };
    regex_verify::stop_after_candidates_on_this_thread(Some(20));
    regex_verify::eager_on_this_thread(true);
    let p = percolate(&ix, &[due(149)], 150, limits, NOW, &CancelToken::new()).unwrap();
    assert_eq!(p.regex_stopped, [7]);
    regex_verify::eager_on_this_thread(false);
    let p = percolate(&ix, &[due(149)], 150, limits, NOW, &CancelToken::new()).unwrap();
    assert!(p.regex_stopped.is_empty());
    assert_eq!(p.matched.len(), 1);
    assert_eq!(p.matched[0].torrent_ids, [150]);
}

/// X-regex-percolate-scope: a run's first search, which no token stops,
/// verifies only the names in its range too. `/show/` over three ids
/// verifies exactly those three: a work limit of three finishes, one of
/// two stops. Verified eagerly, the 300 candidates stop at three, as
/// the first search did when it verified while collected.
#[test]
fn a_runs_first_search_verifies_only_within_its_range() {
    let _reset = Reset;
    let names: Vec<String> = (0..300).map(|i| format!("Show {i}")).collect();
    // A pool of its own, so no other test's verify holds its permits.
    let ix = index_of(&names).with_regex_permits(2);
    let node = parse("/show/").unwrap();
    let due = Due {
        id: 7,
        watermark: 147,
        query: &node,
        utc_offset: 0,
        count_only: false,
        stems: false,
        stoppable: false,
        hold_unresolved: false,
    };
    let limits = PercolateLimits {
        keep: 10,
        max_range: 3,
    };
    let run = |limit: Option<u32>, eager: bool| {
        regex_verify::stop_after_candidates_on_this_thread(limit);
        regex_verify::eager_on_this_thread(eager);
        let p = percolate(&ix, &[due], 150, limits, NOW, &CancelToken::new()).unwrap();
        regex_verify::eager_on_this_thread(false);
        regex_verify::stop_after_candidates_on_this_thread(None);
        p
    };
    // Before: every candidate in the segment, whatever the range.
    let before = run(None, true);
    assert!(before.regex_stopped.is_empty());
    assert_eq!(before.matched[0].torrent_ids, [150, 149, 148]);
    assert_eq!(run(Some(3), true).regex_stopped, [7]);
    // Now: the three in the range, and the same answer.
    let now = run(Some(3), false);
    assert!(now.regex_stopped.is_empty());
    assert_eq!(now.matched, before.matched);
    let over = run(Some(2), false);
    assert_eq!(over.regex_stopped, [7]);
    assert!(over.matched.is_empty());
}

/// Narrowing a percolation's every search by its range changes no
/// result: over three segments, for a run's first search and the
/// stoppable ones after it, word and negated patterns included, the
/// matches, counts and stops equal verifying every candidate.
#[test]
fn percolation_results_are_those_of_verifying_every_candidate() {
    let _reset = Reset;
    let names: Vec<String> = (0..240)
        .map(|i| match i % 4 {
            0 => format!("Show {i} Common"),
            1 => format!("Movie {i} Common"),
            2 => format!("Show {i} Rare"),
            _ => format!("Other {i}"),
        })
        .collect();
    // A pool of its own, so no other test's verify holds its permits.
    let ix = index_in(&names, 3, false).with_regex_permits(2);
    let queries: Vec<Node> = [
        "/show/",
        "/show 1\\d\\d/",
        "common /show/",
        "-rare /show|movie/",
        "common -/show/",
        "/^other/ | rare",
        "/show/ /common/",
    ]
    .iter()
    .map(|q| parse(q).unwrap_or_else(|e| panic!("{q}: {e}")))
    .collect();
    let limits = PercolateLimits {
        keep: 5,
        max_range: 50,
    };
    for watermark in [0, 30, 75, 150, 200, 239] {
        // Every query in one run: the first unstoppable, the rest after it.
        let due: Vec<Due<'_>> = queries
            .iter()
            .enumerate()
            .map(|(i, q)| Due {
                id: i as i64 + 1,
                watermark,
                query: q,
                utc_offset: 0,
                count_only: false,
                stems: false,
                stoppable: false,
                hold_unresolved: false,
            })
            .collect();
        // And each as a first, unstoppable and stoppable.
        let alone = due
            .iter()
            .flat_map(|d| [false, true].map(|stoppable| vec![Due { stoppable, ..*d }]));
        for run in std::iter::once(due.clone()).chain(alone) {
            regex_verify::eager_on_this_thread(true);
            let eager = percolate(&ix, &run, 240, limits, NOW, &CancelToken::new()).unwrap();
            regex_verify::eager_on_this_thread(false);
            let lazy = percolate(&ix, &run, 240, limits, NOW, &CancelToken::new()).unwrap();
            assert_eq!(lazy, eager, "from {watermark}");
            assert!(lazy.regex_stopped.is_empty() && lazy.failed.is_empty());
            assert_eq!(lazy.matched.len(), run.len());
        }
    }
}

/// One query shape's results, every way they're read: the search's hits
/// in relevance and date order with its total, the lease's total and
/// pages, its facets and its recovery counts, and whether any stopped.
fn everything(ix: &Arc<SearchIndex>, q: &str) -> String {
    let node = parse(q).unwrap_or_else(|e| panic!("{q}: {e}"));
    let compiled = ix.query(&node, NOW);
    let mut out = String::new();
    for sort in [Sort::Relevance, Sort::Discovered { desc: true }] {
        let r = ix.search_page(&compiled, sort, 1000, 0).unwrap();
        let ids: Vec<u64> = r.hits.iter().map(|h| h.id).collect();
        out += &format!("{sort:?} {} {ids:?}\n", r.total);
    }
    out += &format!("stopped {}\n", regex_verify::stopped(&compiled));
    let lease = Lease::new(ix.clone(), &node, NOW, Sort::Relevance, &CancelToken::new()).unwrap();
    out += &format!(
        "lease {:?} {} {} {:?}\n",
        lease.total(),
        lease.stemmed(),
        lease.regex_stopped(),
        all_pages(&lease)
    );
    let got = facets(
        &lease,
        &node,
        &[],
        &FacetParams::new(Default::default(), None, false),
        &CancelToken::new(),
    )
    .unwrap();
    out += &format!("facets {got:?}\n");
    let removals: Vec<Node> = recovery::removals(&node)
        .into_iter()
        .map(|(_, n)| n)
        .collect();
    let totals = recovery::totals_on(
        &lease,
        &removals,
        &CancelToken::new(),
        Duration::from_secs(60),
    )
    .unwrap();
    out += &format!("recovery {totals:?}\n");
    out
}

/// X-regex-tie-order: a hit scores the same bits whichever way its
/// `/…/` clauses were verified, in a search and in a lease, and hits that
/// score the same rank by address (§8), so neither the order nor a page
/// depends on it. The patterns match every name (eager and lazy clauses
/// differ in cost), or only names the words beside them drop (a lazy
/// clause is empty where an eager one isn't).
#[test]
fn relevance_scores_and_ties_do_not_depend_on_the_verify_path() {
    let _reset = Reset;
    regex_verify::set_budget_on_this_thread(Some(Duration::from_secs(120)));
    // Many names repeat, so many hits tie. `Gamma` and `Delta` are never
    // beside `Alpha`.
    let names: Vec<String> = (0..240)
        .map(|i| {
            let mut words = vec!["Show"; 1 + i % 3];
            for (every, word) in [(2, "Alpha"), (3, "Beta"), (5, "Movie"), (7, "2019")] {
                if i % every == 0 {
                    words.push(word);
                }
            }
            if i % 2 == 1 {
                words.push(if i % 4 == 1 { "Gamma" } else { "Delta" });
            }
            words.join(".")
        })
        .collect();
    let indexes = [1, 3].map(|commits| Arc::new(index_in(&names, commits, false)));
    // Which sums round apart depends on the scores, so every pair and
    // triple of words is tried beside a pattern.
    let words = ["show", "alpha", "beta", "movie", "2019"];
    let mut sums = Vec::new();
    for (i, a) in words.iter().enumerate() {
        for (j, b) in words.iter().enumerate().skip(i + 1) {
            sums.push(format!("{a} {b} /./"));
            sums.extend(words[j + 1..].iter().map(|c| format!("{a} {b} {c} /./")));
        }
    }
    let shapes = [
        "alpha (seeders:>5 | movie) /./",
        "alpha beta /./ /show/",
        "movie | (alpha beta /./)",
        "alpha beta (2019 | /show/)",
        "alpha beta (2019 | /gamma/)",
        "alpha beta show -/gamma/",
        // Negated under `|`.
        "alpha (beta | -/./)",
        "alpha (-/gamma/ | -/delta/)",
        "alpha (beta | -/gamma/ | movie)",
        "alpha (beta | -/gamma/ | -/delta/)",
        "alpha (beta | (-/gamma/ -2019) | movie)",
        "alpha (beta | -(/gamma/ show) | movie)",
        "alpha show (beta | (movie -/gamma/) | 2019)",
        // Beside an alternative that matches everything.
        "alpha (-nowhere | /gamma/)",
        "alpha (beta | -nowhere | /gamma/ | movie)",
        "alpha (size:>1 | /gamma/)",
        // Left out of a clause that matches everything.
        "alpha (size:>1 -/gamma/)",
        "alpha (nowhere | (size:>1 -/gamma/))",
        "alpha (beta | (size:>1 -/gamma/) | movie)",
        "alpha ((size:>1 | movie) -/gamma/)",
    ];
    let shapes = shapes.map(String::from);
    let mut ties = 0;
    for q in sums.iter().chain(&shapes) {
        let node = parse(q).unwrap();
        for (ix, one_segment) in indexes.iter().zip([true, false]) {
            let hits = |eager: bool| -> [Vec<(u64, f32)>; 2] {
                regex_verify::eager_on_this_thread(eager);
                let cancel = CancelToken::new();
                let search = ix
                    .search_page(&ix.query(&node, NOW), Sort::Relevance, 1000, 0)
                    .unwrap()
                    .hits;
                let leased = Lease::new(ix.clone(), &node, NOW, Sort::Relevance, &cancel)
                    .unwrap()
                    .page(Start::Offset(0), 1000, &cancel)
                    .unwrap()
                    .hits;
                [search, leased].map(|h| h.iter().map(|h| (h.id, h.score)).collect())
            };
            let (eager, lazy) = (hits(true), hits(false));
            for (eager, lazy) in eager.iter().zip(&lazy) {
                let bits = |h: &[(u64, f32)]| -> Vec<(u64, u32)> {
                    h.iter().map(|(id, s)| (*id, s.to_bits())).collect()
                };
                assert_eq!(bits(lazy), bits(eager), "{q}");
                let tied: Vec<_> = lazy.windows(2).filter(|w| w[0].1 == w[1].1).collect();
                ties += tied.len();
                // One segment, indexed in id order: address order is id
                // order.
                if one_segment {
                    assert!(tied.iter().all(|w| w[0].0 < w[1].0), "{q}: {lazy:?}");
                }
            }
        }
    }
    assert!(ties > 1000, "only {ties} hits tie");
}

fn arb_words_name() -> impl Strategy<Value = String> {
    prop::collection::vec(
        prop::sample::select(vec![
            "Show", "Shows", "Alpha", "Beta", "Movie", "Movies", "1080p", "720p", "S01E02",
            "S02E01", "2019", "Story", "Stories",
        ]),
        1..6,
    )
    .prop_map(|w| w.join("."))
}

fn arb_query() -> impl Strategy<Value = String> {
    let word = || {
        prop::sample::select(vec![
            "show", "shows", "alpha", "beta", "movie", "stories", "1080p", "s01e02", "2019",
        ])
    };
    let pattern = || {
        prop::sample::select(vec![
            "show",
            r"s0\d",
            "1080p|720p",
            "a.p",
            r"\d{3}",
            ".",
            "movies?",
            "e0[12]",
            "alpha|beta",
            "(?-i)S",
        ])
    };
    let shape = prop::sample::select(vec![
        "{w1} /{p1}/",
        "{w1} {w2} /{p1}/",
        "-{w1} /{p1}/",
        "{w1} -/{p1}/",
        "({w1} | /{p1}/) {w2}",
        "{w1} ({w2} /{p1}/ | {w3})",
        "res:1080p /{p1}/",
        "{w1} res:720p /{p1}/",
        "{w3} -({w1} /{p1}/)",
        "/{p1}/ {w1} /{p2}/",
        "{w1} /{p1}/ | {w2} /{p2}/",
        "-{w1} -{w2} -/{p1}/",
        // A phrase and `near`, which narrow.
        "\"{w1} {w2}\" /{p1}/",
        "{w1} NEAR {w2} /{p1}/",
        "({w3} | \"{w1} {w2}\") -/{p1}/",
        // A flag and a tag no facet owns, which narrow.
        "hybrid:no {w1} /{p1}/",
        "-hybrid:yes /{p1}/",
        "{w1} -resolved:files /{p1}/",
        // Stored ranges and a date: lifted at the top level, narrowing
        // below it.
        "size:>2MB {w1} /{p1}/",
        "({w1} size:>2MB /{p1}/) | {w2}",
        "{w1} (year:2019 | season:1) /{p1}/",
        "{w1} discovered:<5d /{p1}/",
        "({w1} discovered:<5d /{p1}/) | {w2}",
        "{w1} -(files:1 {w2}) /{p1}/",
        // Hot ranges and prefixes, which don't narrow, nested too.
        "(seeders:>5 /{p1}/) | {w1}",
        "{w1} (seeders:>5 | {w2}) /{p1}/",
        "{w1} -seeders:>5 /{p1}/",
        "sho* /{p1}/",
        "{w1} ({w2}* /{p1}/ | {w3})",
    ]);
    (shape, word(), word(), word(), pattern(), pattern()).prop_map(|(s, w1, w2, w3, p1, p2)| {
        s.replace("{w1}", w1)
            .replace("{w2}", w2)
            .replace("{w3}", w3)
            .replace("{p1}", p1)
            .replace("{p2}", p2)
    })
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 32, ..ProptestConfig::default() })]

    /// X-regex-lazy-verify: verifying only what the rest of the query
    /// keeps answers exactly as verifying every candidate did, every way
    /// the answer is read, where both finish (no budget is reached here).
    #[test]
    fn lazy_verify_answers_as_eager_verify_did(
        names in prop::collection::vec(arb_words_name(), 1..60),
        commits in 2usize..4,
        queries in prop::collection::vec(arb_query(), 1..6),
    ) {
        let _reset = Reset;
        regex_verify::set_budget_on_this_thread(Some(Duration::from_secs(120)));
        // One segment a commit: each segment's matches are verified, and
        // extended, on their own, and the search unions them.
        let ix = Arc::new(index_in(&names, commits, true));
        for q in &queries {
            regex_verify::eager_on_this_thread(true);
            let eager = everything(&ix, q);
            regex_verify::eager_on_this_thread(false);
            let lazy = everything(&ix, q);
            prop_assert!(!eager.contains("stopped true"), "{}", eager);
            prop_assert_eq!(lazy, eager, "{}", q);
        }
    }
}

fn arb_name() -> impl Strategy<Value = String> {
    // A small alphabet, so patterns match often; some names run past the
    // trigram prefix.
    prop::collection::vec(
        prop::sample::select(vec!['a', 'B', 'c', '.', ' ', '1', 'ſ', 'K']),
        0..130,
    )
    .prop_map(|cs| cs.into_iter().collect())
}

fn arb_pattern() -> impl Strategy<Value = String> {
    let leaf = prop::sample::select(vec![
        "a", "b", "c", "ab", "bc", "abc", "cab", "\\.", "1", "k", "s", "[ab]", "\\d", ".", "a+",
        "(?-i:B)", "[^a]",
    ]);
    prop::collection::vec(leaf, 1..6).prop_flat_map(|parts| {
        let joined = parts.concat();
        prop::sample::select(vec![
            joined.clone(),
            format!("{joined}|cc"),
            format!("({joined}){{2}}"),
        ])
    })
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 24, ..ProptestConfig::default() })]

    /// The prefilter never drops a match: what a search finds is exactly
    /// what the pattern matches by brute force.
    #[test]
    fn search_equals_brute_force(
        names in prop::collection::vec(arb_name(), 1..40),
        patterns in prop::collection::vec(arb_pattern(), 1..6),
    ) {
        let ix = index_of(&names);
        // The names as the store keeps them.
        let stored = found(&ix, &Node::All);
        prop_assert_eq!(stored.len(), names.len());
        for p in &patterns {
            let ast = Node::Regex { pattern: p.clone() };
            prop_assert_eq!(found(&ix, &ast), expected(&stored, p), "{}", p);
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 4000, ..ProptestConfig::default() })]

    /// The `query` fuzz target's round trip, over text full of slashes and
    /// what ends a word: whatever parses renders back to the same AST
    /// under both readings of units.
    #[test]
    fn slashy_text_round_trips(
        text in prop::collection::vec(
            prop::sample::select(vec![
                "/", "a", "or", "(", ")", " ", "\"", "|", "\\", "name:", "x:", "-", "\0", "2023",
                "/2023", "/usr", "\x0b", "\t", "\u{a0}", "\u{3000}",
            ]),
            0..16,
        )
        .prop_map(|parts| parts.concat()),
    ) {
        use lodestar_search::{Units, parse_with};
        if let Ok(ast) = parse_with(&text, Units::Typed) {
            let stored = ast.to_query();
            for units in [Units::Stored, Units::Typed] {
                let again = parse_with(&stored, units).ok();
                prop_assert_eq!(again.as_ref(), Some(&ast), "{:?} → {:?}", text, stored);
            }
        }
    }
}
