//! Each payload signature variant is indexed (schema v9): `sig:<16 hex>`
//! finds a torrent by its `payload_sig` or by the signature its padding
//! flags alone give (`payload_sig_flags`), as CS-8a matches either.
//! `sig:<info hash>` still reads the reference's `payload_sig` only.

use std::path::Path;

use lodestar_bencode::{OwnedValue, to_vec};
use lodestar_classify::payload::payload_sig_of_sizes;
use lodestar_metainfo::Info;
use lodestar_search::{Availability, SearchIndex, index_dir, parse, query::sig_hex};
use lodestar_store::{NewTorrent, SourceId, Store, StoreConfig};

const HEAP: usize = 15 << 20;
const NOW: i64 = 1_700_000_100;
const PIECE: i64 = 1 << 16;
/// A file flagged as padding but not honoured as padding: its name isn't
/// a padding file's, so it's content to `payload_sig`, and left out by
/// the flags alone.
const ODD: i64 = 777;

/// One file of a torrent: `(name, size, flagged as padding)`.
type File<'a> = (&'a [&'a str], i64, bool);

fn torrent(name: &str, files: &[File<'_>]) -> Vec<u8> {
    let d = |entries: Vec<(&str, OwnedValue)>| {
        OwnedValue::Dict(
            entries
                .into_iter()
                .map(|(k, v)| (k.as_bytes().to_vec(), v))
                .collect(),
        )
    };
    let b = |s: &str| OwnedValue::Bytes(s.as_bytes().to_vec());
    let list = files
        .iter()
        .map(|(path, len, pad)| {
            let mut e = vec![
                ("length", OwnedValue::Int(*len)),
                (
                    "path",
                    OwnedValue::List(path.iter().map(|p| b(p)).collect()),
                ),
            ];
            if *pad {
                e.push(("attr", b("p")));
            }
            d(e)
        })
        .collect();
    to_vec(&d(vec![
        ("files", OwnedValue::List(list)),
        ("name", b(name)),
        ("piece length", OwnedValue::Int(PIECE)),
        ("pieces", OwnedValue::Bytes(vec![0; 20])),
    ]))
}

/// The four torrents, by name:
/// - `Flagged`: content 1000, 2000, 3000 and a flagged file that isn't
///   honoured as padding; its two variants differ;
/// - `Plain`: content 1000, 2000, 3000;
/// - `Longer`: content 1000, 2000, 3000 and an ordinary file of `ODD`
///   bytes, whose `payload_sig` is `Flagged`'s;
/// - `Padded`: content 1000, 2000, 3000 with a padding file honoured as
///   padding (named, flagged and ending on a piece boundary): both its
///   variants are `Plain`'s.
const NAMES: [&str; 4] = ["Flagged.Item", "Plain.Item", "Longer.Item", "Padded.Item"];

fn raws() -> Vec<Vec<u8>> {
    let content: [File<'_>; 3] = [
        (&["a.bin"], 1000, false),
        (&["b.bin"], 2000, false),
        (&["c.bin"], 3000, false),
    ];
    let mut flagged = content.to_vec();
    flagged.push((&["extra.bin"], ODD, true));
    let mut longer = content.to_vec();
    longer.push((&["extra.bin"], ODD, false));
    let pad = PIECE - 1000;
    let padded: Vec<File<'_>> = vec![
        (&["a.bin"], 1000, false),
        (&[".pad", "1"], pad, true),
        (&["b.bin"], 2000, false),
        (&["c.bin"], 3000, false),
    ];
    vec![
        torrent(NAMES[0], &flagged),
        torrent(NAMES[1], &content),
        torrent(NAMES[2], &longer),
        torrent(NAMES[3], &padded),
    ]
}

fn store(root: &Path) -> (Store, Vec<Info>) {
    let mut store = Store::open(root.join("s.db"), StoreConfig::default()).unwrap();
    store.register_source("dht", "1", 1).unwrap();
    let raws = raws();
    let infos: Vec<Info> = raws.iter().map(|t| Info::parse(t).unwrap()).collect();
    let batch: Vec<NewTorrent<'_>> = infos
        .iter()
        .zip(&raws)
        .map(|(info, raw)| NewTorrent {
            info,
            raw_info: Some(raw),
            discovered_at: 1_700_000_000,
            metadata_at: 1_700_000_001,
            extra_flags: 0,
            source: SourceId::new(0).unwrap(),
        })
        .collect();
    store.insert(&batch).unwrap();
    (store, infos)
}

fn index(root: &Path, store: &mut Store) -> SearchIndex {
    let ids =
        lodestar_search::hashes::StoreHashes::open(&root.join("s.db"), StoreConfig::default());
    let index = SearchIndex::open(&index_dir(root))
        .unwrap()
        .with_hash_ids(std::sync::Arc::new(ids.unwrap()));
    let mut w = index.writer(HEAP).unwrap();
    while w.catch_up(store, 1000).unwrap() > 0 {}
    w.commit().unwrap();
    w.finish().unwrap();
    index
}

/// The names a query finds, sorted.
fn names(index: &SearchIndex, q: &str) -> Vec<String> {
    let hits = index
        .search(&index.query(&parse(q).unwrap(), NOW), 100)
        .unwrap()
        .hits;
    let mut out: Vec<String> = hits
        .iter()
        .map(|h| NAMES[h.id as usize - 1].to_string())
        .collect();
    out.sort();
    out
}

/// What each variant is, as CS-8a computes it from the parsed info dict.
fn variants(info: &Info) -> (Option<u64>, Option<u64>) {
    let files = lodestar_classify::file_infos(
        &info.files,
        info.path_encoding,
        lodestar_classify::payload::Layout::of(info),
    );
    (
        lodestar_classify::payload::payload_sig(&files),
        lodestar_classify::payload::payload_sig_by_flags(&files),
    )
}

/// How many documents hold `sig` in `payload_sig_flags`, read from the
/// index directory as Tantivy wrote it.
fn flags_terms(root: &Path, sig: u64) -> usize {
    use tantivy::collector::Count;
    use tantivy::query::TermQuery;
    use tantivy::schema::IndexRecordOption;
    let index = tantivy::Index::open_in_dir(index_dir(root)).unwrap();
    let field = index.schema().get_field("payload_sig_flags").unwrap();
    let q = TermQuery::new(
        tantivy::Term::from_field_u64(field, sig),
        IndexRecordOption::Basic,
    );
    index
        .reader()
        .unwrap()
        .searcher()
        .search(&q, &Count)
        .unwrap()
}

#[test]
fn a_signature_finds_a_torrent_by_either_variant() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut store, infos) = store(tmp.path());
    let index = index(tmp.path(), &mut store);
    let plain = payload_sig_of_sizes(vec![1000, 2000, 3000]).unwrap();
    let longer = payload_sig_of_sizes(vec![1000, 2000, 3000, ODD as u64]).unwrap();
    // The fixture is what it says: only `Flagged`'s variants differ.
    assert_eq!(variants(&infos[0]), (Some(longer), Some(plain)));
    assert_eq!(variants(&infos[1]), (Some(plain), Some(plain)));
    assert_eq!(variants(&infos[2]), (Some(longer), Some(longer)));
    assert_eq!(variants(&infos[3]), (Some(plain), Some(plain)));

    // `Flagged` is found by its own signature and by its flags'.
    assert_eq!(
        names(&index, &format!("sig:{}", sig_hex(plain))),
        ["Flagged.Item", "Padded.Item", "Plain.Item"]
    );
    assert_eq!(
        names(&index, &format!("sig:{}", sig_hex(longer))),
        ["Flagged.Item", "Longer.Item"]
    );
    // Negated, the same documents leave.
    assert_eq!(
        names(&index, &format!("item -sig:{}", sig_hex(plain))),
        ["Longer.Item"]
    );
    assert_eq!(index.availability("payload_sig_flags"), Availability::Ready);
}

#[test]
fn the_flags_variant_is_written_only_where_it_differs() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut store, _) = store(tmp.path());
    drop(index(tmp.path(), &mut store));
    let plain = payload_sig_of_sizes(vec![1000, 2000, 3000]).unwrap();
    let longer = payload_sig_of_sizes(vec![1000, 2000, 3000, ODD as u64]).unwrap();
    // `Flagged` alone carries it; `Plain` and `Padded`, whose variants
    // agree, don't.
    assert_eq!(flags_terms(tmp.path(), plain), 1);
    assert_eq!(flags_terms(tmp.path(), longer), 0);
}

#[test]
fn same_payload_as_a_torrent_reads_its_own_signature_only() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut store, infos) = store(tmp.path());
    let index = index(tmp.path(), &mut store);
    let hash = |i: usize| infos[i].v1.unwrap().to_string();
    // `Flagged`'s own signature is `Longer`'s: those two, not the torrents
    // its flags' variant matches.
    assert_eq!(
        names(&index, &format!("sig:{}", hash(0))),
        ["Flagged.Item", "Longer.Item"]
    );
    // `Plain`'s: the two whose own signature it is, not `Flagged`,
    // which has it only as its flags' variant.
    assert_eq!(
        names(&index, &format!("sig:{}", hash(1))),
        ["Padded.Item", "Plain.Item"]
    );
}

/// The cost of indexing the flags' variant, measured for the decisions
/// file, not a gate: `N` torrents (env `SIG_VARIANTS_N`, default 1M) of
/// three content files, indexed from scratch twice, once with no torrent
/// whose variants differ and once with every one differing (the worst
/// case). It reports the time to index, the index's live bytes and the
/// `payload_sig_flags` field's own bytes, and the latency of `sig:`
/// queries. Run in release:
/// `SIG_VARIANTS_N=1000000 cargo test --release -p lodestar-search
/// --test sig_variants -- --ignored --nocapture`.
#[test]
#[ignore = "a measurement: run by hand, in release"]
fn indexing_cost_of_the_flags_variant() {
    use std::time::Instant;
    let n: usize = std::env::var("SIG_VARIANTS_N")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1_000_000);
    for differing in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        let mut store = Store::open(tmp.path().join("s.db"), StoreConfig::default()).unwrap();
        store.register_source("dht", "1", 1).unwrap();
        let mut sigs = Vec::new();
        for chunk in (0..n).collect::<Vec<_>>().chunks(10_000) {
            let raws: Vec<Vec<u8>> = chunk
                .iter()
                .map(|&i| {
                    let base = 100_000 + 3 * i as i64;
                    let a: [&str; 1] = ["a.bin"];
                    let b: [&str; 1] = ["b.bin"];
                    let c: [&str; 1] = ["c.bin"];
                    let x: [&str; 1] = ["extra.bin"];
                    let mut files: Vec<File<'_>> = vec![
                        (&a, base, false),
                        (&b, base + 1, false),
                        (&c, base + 2, false),
                    ];
                    if differing {
                        files.push((&x, ODD, true));
                    }
                    torrent(&format!("Measured.Item.{i}"), &files)
                })
                .collect();
            let infos: Vec<Info> = raws.iter().map(|t| Info::parse(t).unwrap()).collect();
            for info in infos.iter().step_by(1_000) {
                sigs.push(variants(info).1.unwrap());
            }
            let batch: Vec<NewTorrent<'_>> = infos
                .iter()
                .zip(&raws)
                .map(|(info, raw)| NewTorrent {
                    info,
                    raw_info: Some(raw),
                    discovered_at: 1_700_000_000,
                    metadata_at: 1_700_000_001,
                    extra_flags: 0,
                    source: SourceId::new(0).unwrap(),
                })
                .collect();
            store.insert(&batch).unwrap();
        }
        let dir = index_dir(tmp.path());
        let start = Instant::now();
        let index = SearchIndex::open(&dir).unwrap();
        let mut w = index.writer(64 << 20).unwrap();
        while w.catch_up(&mut store, 50_000).unwrap() > 0 {}
        w.commit().unwrap();
        w.finish().unwrap();
        let built = start.elapsed();
        let stats = lodestar_search::DiskStats::read(&dir).unwrap();
        let field: u64 = lodestar_search::space_by_field_at(&dir)
            .unwrap()
            .iter()
            .filter(|(p, _)| p.ends_with("payload_sig_flags"))
            .map(|(_, b)| b)
            .sum();
        let mut times: Vec<f64> = sigs
            .iter()
            .cycle()
            .take(300)
            .map(|s| {
                let q = index.query(&parse(&format!("sig:{}", sig_hex(*s))).unwrap(), NOW);
                let t = Instant::now();
                let hits = index.search(&q, 50).unwrap().hits.len();
                assert!(hits >= 1);
                t.elapsed().as_secs_f64() * 1000.0
            })
            .collect();
        times.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let pct = |p: f64| times[((times.len() as f64 * p) as usize).min(times.len() - 1)];
        println!(
            "n={n} differing={differing} index_s={:.1} live_bytes={} B/torrent={:.1} \
             flags_field_bytes={} sig_p50_ms={:.3} sig_p99_ms={:.3}",
            built.as_secs_f64(),
            stats.live_file_bytes,
            stats.live_file_bytes as f64 / n as f64,
            field,
            pct(0.50),
            pct(0.99),
        );
    }
}

/// The names a compiled query finds, in rank order.
fn ranked(index: &SearchIndex, compiled: &lodestar_search::Compiled) -> Vec<&'static str> {
    index
        .search(compiled, 100)
        .unwrap()
        .hits
        .iter()
        .map(|h| NAMES[h.id as usize - 1])
        .collect()
}

/// `sig:` ranks torrents that hold the signature as their own above one
/// that holds it only as its flags' variant, however rare either is.
#[test]
fn a_signature_ranks_its_own_holders_first() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut store, _) = store(tmp.path());
    let index = index(tmp.path(), &mut store);
    let plain = payload_sig_of_sizes(vec![1000, 2000, 3000]).unwrap();
    let hits = ranked(
        &index,
        &index.query(&parse(&format!("sig:{}", sig_hex(plain))).unwrap(), NOW),
    );
    assert_eq!(hits.len(), 3, "{hits:?}");
    assert_eq!(hits[2], "Flagged.Item", "{hits:?}");
}

/// The lookup by `payload_sig` alone finds exactly the torrents that hold
/// the signature as their own, narrowed further by its node.
#[test]
fn query_payload_sig_narrows_to_its_own_signature() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut store, _) = store(tmp.path());
    let index = index(tmp.path(), &mut store);
    let plain = payload_sig_of_sizes(vec![1000, 2000, 3000]).unwrap();
    let cancel = lodestar_search::CancelToken::new();
    let by_sig = |node: &lodestar_search::Node| {
        let mut hits = ranked(
            &index,
            &index.query_payload_sig(node, plain, NOW, &cancel).unwrap(),
        );
        hits.sort();
        hits
    };
    // Not `Flagged` (the flags' variant only), nor `Longer` (unrelated).
    assert_eq!(
        by_sig(&lodestar_search::Node::All),
        ["Padded.Item", "Plain.Item"]
    );
    assert_eq!(by_sig(&parse("plain").unwrap()), ["Plain.Item"]);
}
