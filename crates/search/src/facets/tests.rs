use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use lodestar_classify::Category;
use lodestar_store::flags;
use tantivy::indexer::NoMergePolicy;

use super::*;
use crate::cancel::CHECK_EVERY;
use crate::count::Total;
use crate::doc::{DocEnrichment, TorrentDoc};
use crate::index::{Error, SearchIndex};
use crate::query::{Node, ShareBy};
use crate::testing::tripwire;

const NOW: i64 = 1_700_000_100;
/// The first torrent's discovery time; one every three hours after.
const T0: i64 = 1_690_000_000;
const TYPES: [&str; 5] = ["movie", "tv", "music", "software", "adult"];
const RES: [&str; 3] = ["1080p", "2160p", "720p"];
const LANGS: [&str; 4] = ["en", "fr", "de", "ja"];
const EXTS: [&str; 6] = ["mkv", "mp4", "srt", "flac", "nfo", "exe"];

/// Torrent `i` of the fixture: every facet field varies with `i`, some
/// multi-valued, some missing.
fn doc(i: u64) -> TorrentDoc {
    let mut tags = vec![format!("type:{}", TYPES[(i % 5) as usize])];
    if i % 5 == 4 {
        tags.push(format!("adult:{}", ["scene", "vr"][(i % 2) as usize]));
    }
    // A Not-adult correction keeps the kind the classifier gave (§20.9).
    if i % 5 == 3 && i.is_multiple_of(7) {
        tags.push("adult:scene".into());
    }
    if i % 4 != 3 {
        tags.push(format!("res:{}", RES[((i / 2) % 3) as usize]));
    }
    tags.push(format!("lang:{}", LANGS[(i % 4) as usize]));
    if i.is_multiple_of(3) {
        tags.push(format!("lang:{}", LANGS[((i + 1) % 4) as usize]));
    }
    tags.push(format!("group:g{}", i % 13));
    if i.is_multiple_of(5) {
        tags.push("has:nfo".into());
    }
    if i.is_multiple_of(7) {
        tags.push("has:subs".into());
    }
    let mut exts = vec![EXTS[(i % 6) as usize].to_owned()];
    if i.is_multiple_of(2) {
        exts.push(EXTS[((i + 3) % 6) as usize].to_owned());
    }
    let mut bits = 0;
    for (on, bit) in [
        (i.is_multiple_of(4), flags::PRIVATE),
        (i.is_multiple_of(6), flags::V2),
        (i.is_multiple_of(9), flags::IMPORTED),
        (i.is_multiple_of(10), flags::BACKFILL),
    ] {
        if on {
            bits |= bit;
        }
    }
    let years = match i % 10 {
        0 | 3 | 6 => Vec::new(),
        1 => vec![2000, 2001, 2002],
        _ => vec![1990 + i % 30],
    };
    let mut shares = Vec::new();
    if i.is_multiple_of(2) {
        shares.push((Category::Video, 50, 80));
    }
    if i.is_multiple_of(3) {
        shares.push((Category::Audio, 10, 5));
    }
    if i.is_multiple_of(4) {
        shares.push((Category::Subtitle, 5, 1));
    }
    let name = format!(
        "Show{i} {}{}",
        if i.is_multiple_of(2) { "Common" } else { "Odd" },
        if i.is_multiple_of(3) { " Third" } else { "" }
    );
    TorrentDoc {
        id: i + 1,
        name: name.clone(),
        path_entries: vec![format!("{name}.{}", exts[0])],
        exts,
        flags: bits,
        size: 1 << (10 + i % 32),
        filter_size: None,
        filter_files: None,
        files: 1 + i % 7,
        largest: 1 << (10 + i % 32),
        piece_len: 1 << 16,
        discovered_at: T0 + i as i64 * 3 * 3600,
        metadata_at: T0 + i as i64 * 3 * 3600 + 5,
        enriched: DocEnrichment {
            titles: Vec::new(),
            tags,
            years,
            seasons: Vec::new(),
            episodes: Vec::new(),
            junk: i % 100,
            ambiguous: i.is_multiple_of(8),
            shares,
            title_identity: None,
        },
        provenance: provenance(i),
        file_buckets: Vec::new(),
        file_ext_buckets: Vec::new(),
        payload_sig: None,
        payload_sig_flags: None,
        group_minhash: Vec::new(),
    }
}

/// A verified clearnet torrent's provenance, with no sources yet.
fn verified_bt() -> crate::doc::DocProvenance {
    crate::doc::DocProvenance {
        verified: Verified::Yes,
        network: Network::Bt,
        sources: Vec::new(),
    }
}

/// Torrent `i`'s provenance: mostly verified clearnet torrents the DHT
/// found, with some unverified, imported, other-tier and source-less
/// ones.
fn provenance(i: u64) -> crate::doc::DocProvenance {
    let mut p = verified_bt();
    if i % 11 == 5 {
        p.verified = Verified::No;
    } else if i % 11 == 8 {
        p.verified = Verified::Imported;
    }
    if i.is_multiple_of(13) {
        p.network = Network::Ipfs;
    } else if i % 13 == 7 {
        p.network = Network::Ed2k;
    }
    if !i.is_multiple_of(17) {
        p.sources.push("dht".into());
    }
    if i.is_multiple_of(3) {
        p.sources.push("nyaa".into());
    }
    p
}

/// The values torrent `d` has for facet `f`.
fn values(f: Facet, d: &TorrentDoc) -> Vec<String> {
    // The adult facet counts within the Adult class only.
    if f == Facet::Adult && !d.enriched.tags.iter().any(|t| t == "type:adult") {
        return Vec::new();
    }
    match f.source() {
        Source::Tag(k) => {
            let prefix = format!("{}:", k.as_str());
            d.enriched
                .tags
                .iter()
                .filter_map(|t| t.strip_prefix(&prefix).map(str::to_owned))
                .collect()
        }
        Source::Ext => d.exts.clone(),
        Source::Flag(name) => {
            let on = if name == "ambiguous" {
                d.enriched.ambiguous
            } else {
                crate::doc::flag_names(d.flags).any(|n| n == name)
            };
            vec![yes_no(on).to_owned()]
        }
        Source::Category => d
            .enriched
            .shares
            .iter()
            .filter(|s| s.1 > 0)
            .map(|s| s.0.as_str().to_owned())
            .collect(),
        Source::Prov { field, .. } => match field {
            "verified" => vec![d.provenance.verified.as_str().to_owned()],
            "network" => vec![d.provenance.network.as_str().to_owned()],
            _ => d.provenance.sources.clone(),
        },
    }
}

/// An index of `docs`, in `segments` segments that are never merged.
fn build(docs: &[TorrentDoc], segments: usize) -> Arc<SearchIndex> {
    let index = SearchIndex::in_memory().unwrap();
    add(&index, docs, segments);
    Arc::new(index)
}

fn add(index: &SearchIndex, docs: &[TorrentDoc], segments: usize) {
    let f = *index.fields();
    let (raw, reader) = index.raw();
    let per = docs.len().div_ceil(segments.max(1)).max(1);
    for chunk in docs.chunks(per) {
        // Heap enough for each chunk to stay one segment.
        let mut w: tantivy::IndexWriter = raw.writer_with_num_threads(1, 200 << 20).unwrap();
        w.set_merge_policy(Box::new(NoMergePolicy));
        for d in chunk {
            w.add_document(d.to_document(&f)).unwrap();
        }
        w.commit().unwrap();
    }
    reader.reload().unwrap();
}

fn corpus(n: u64) -> Vec<TorrentDoc> {
    (0..n).map(doc).collect()
}

fn lease(index: &Arc<SearchIndex>, node: &Node) -> Lease {
    Lease::new(
        index.clone(),
        node,
        NOW,
        crate::Sort::Relevance,
        &CancelToken::new(),
    )
    .unwrap()
}

fn run(index: &Arc<SearchIndex>, q: &str, params: &FacetParams) -> (Node, Lease, Facets) {
    let node = crate::parse(q).unwrap();
    let l = lease(index, &node);
    let f = facets(&l, &node, &[], params, &CancelToken::new()).unwrap();
    (node, l, f)
}

/// The ids `node` matches, from the index.
fn ids_of(index: &SearchIndex, node: &Node) -> Vec<u64> {
    index
        .matching_ids(&index.query(node, NOW), usize::MAX)
        .unwrap()
        .0
}

fn total(index: &SearchIndex, node: &Node) -> usize {
    index.search(&index.query(node, NOW), 1).unwrap().total
}

/// A query matching value `v` of facet `f`.
fn leaf(f: Facet, v: &str) -> Node {
    if f == Facet::Adult {
        return Node::And {
            of: vec![
                Node::Tag {
                    key: TagKey::Adult,
                    any: vec![v.to_owned()],
                },
                adult_class(),
            ],
        };
    }
    match f.source() {
        Source::Tag(key) => Node::Tag {
            key,
            any: vec![v.to_owned()],
        },
        Source::Ext => Node::Ext {
            any: vec![v.to_owned()],
        },
        Source::Flag(name) => Node::Flag {
            name: name.to_owned(),
            value: v == "yes",
        },
        Source::Category => Node::Share {
            by: ShareBy::Count,
            cat: v.to_owned(),
            lo: 1,
            hi: 100,
        },
        Source::Prov { field, .. } => match field {
            "verified" => Node::Verified {
                any: vec![Verified::ALL.into_iter().find(|x| x.as_str() == v).unwrap()],
            },
            "network" => Node::Network {
                any: vec![Network::from_name(v).unwrap()],
            },
            _ => Node::Source {
                any: vec![v.to_owned()],
            },
        },
    }
}

/// Every value's count for facet `f` over the torrents `ids`, by brute
/// force.
fn truth(docs: &[TorrentDoc], ids: &[u64], f: Facet) -> BTreeMap<String, u64> {
    let mut out = BTreeMap::new();
    for id in ids {
        for v in values(f, &docs[*id as usize - 1]) {
            *out.entry(v).or_default() += 1;
        }
    }
    out
}

fn all_values() -> FacetParams {
    FacetParams {
        limits: Facet::ALL.into_iter().map(|f| (f, MAX_LIMIT)).collect(),
        ..FacetParams::default()
    }
}

/// The analytics-validation checks (§10.17) for one query, every facet:
/// - each value's count equals a brute-force count over the torrents the
///   query matches without the facet's own clauses, and the index's own
///   count of that query narrowed to the value;
/// - single-valued facets (`type`, the flags) sum to that query's count,
///   and over the selected values to the result count;
/// - histogram bins plus `missing` sum to the result count, and match a
///   brute-force binning.
fn validate(docs: &[TorrentDoc], index: &Arc<SearchIndex>, q: &str) {
    let (node, l, got) = run(index, q, &all_values());
    let result = ids_of(index, &node);
    assert_eq!(l.total().value, result.len(), "{q}");
    assert_eq!(got.matches, result.len() as u64, "{q}");
    for (f, counts) in &got.terms {
        let variant = without_facet(&node, *f);
        let base = variant.clone().unwrap_or_else(|| node.clone());
        let ids = ids_of(index, &base);
        let want = truth(docs, &ids, *f);
        let listed: BTreeMap<String, u64> = counts
            .values
            .iter()
            .filter(|v| v.count > 0 || matches!(f.source(), Source::Flag(_)))
            .map(|v| (v.value.clone(), v.count))
            .collect();
        let want_nonzero: BTreeMap<String, u64> = want
            .iter()
            .filter(|(_, c)| **c > 0)
            .map(|(k, v)| (k.clone(), *v))
            .collect();
        let listed_nonzero: BTreeMap<String, u64> = listed
            .iter()
            .filter(|(_, c)| **c > 0)
            .map(|(k, v)| (k.clone(), *v))
            .collect();
        assert_eq!(listed_nonzero, want_nonzero, "{q}: {}", f.name());
        assert_eq!(counts.other, 0, "{q}: {} lists everything", f.name());
        assert!(!counts.approx);
        for v in &counts.values {
            let narrowed = Node::And {
                of: vec![base.clone(), leaf(*f, &v.value)],
            };
            assert_eq!(
                v.count as usize,
                total(index, &narrowed),
                "{q}: {}={}",
                f.name(),
                v.value
            );
        }
        let single = matches!(
            f.source(),
            Source::Flag(_)
                | Source::Prov {
                    default: Some(_),
                    ..
                }
        );
        if single || *f == Facet::Type {
            let sum: u64 = counts.values.iter().map(|v| v.count).sum();
            assert_eq!(sum as usize, ids.len(), "{q}: {} sums", f.name());
            // The result count is the selected values' disjunctive counts.
            let picked: Vec<&ValueCount> = counts.values.iter().filter(|v| v.selected).collect();
            let only_positive = f.selection(&node).iter().all(|(_, negated)| !negated);
            if !picked.is_empty() && only_positive {
                let sum: u64 = picked.iter().map(|v| v.count).sum();
                assert_eq!(sum as usize, result.len(), "{q}: {} selected", f.name());
            }
        }
    }
    for (h, hist) in &got.histograms {
        let sum: u64 = hist.bins.iter().map(|b| b.count).sum::<u64>() + hist.missing;
        assert_eq!(sum as usize, result.len(), "{q}: {} sums", h.name());
        for b in &hist.bins {
            let inside = |v: i64| v >= b.lo && b.hi.is_none_or(|hi| v < hi);
            let want = result
                .iter()
                .map(|id| &docs[*id as usize - 1])
                .filter(|d| match h {
                    Histo::Size => inside(d.size as i64),
                    Histo::Discovered => inside(d.discovered_at),
                    Histo::Year => d.enriched.years.first().is_some_and(|y| inside(*y as i64)),
                })
                .count();
            assert_eq!(b.count as usize, want, "{q}: {} bin {b:?}", h.name());
        }
    }
}

#[test]
fn counts_reconcile_with_brute_force_and_the_index() {
    let docs = corpus(600);
    let index = build(&docs, 3);
    for q in [
        "",
        "common",
        "common res:1080p,720p",
        "res:1080p | res:2160p",
        "-res:720p third",
        "-(res:720p | res:1080p) ext:mkv",
        "(res:2160p | type:movie) lang:fr",
        "type:movie,tv private:no",
        "common -private:yes v2:yes",
        "cat:video ext:mkv,flac -ext:exe",
        "cat:audio=0 common",
        "cat:video<60 cat:subtitle",
        "cat:video>=80% common",
        "lang:ja lang:en has:nfo",
        "group:g3 | group:g4",
        "ambiguous:yes imported:no backfill:no",
        "adult:scene",
        "size:>1GB discovered:<30d",
        "year:2000..2010 common",
        // Provenance (SRC-3's fields): `verified:yes` alone takes the
        // `no`-only pass.
        "verified:yes",
        "common verified:yes",
        "verified:no",
        "verified:yes,no third",
        "-verified:no",
        "network:bt",
        "network:ipfs,ed2k common",
        "-network:bt",
        "source:nyaa",
        "-source:dht common",
        "source:dht verified:yes network:bt",
    ] {
        validate(&docs, &index, q);
    }
}

#[test]
fn own_clauses_are_top_level_and_single_field() {
    let p = |q: &str| crate::parse(q).unwrap();
    let res = Facet::Res;
    // A leaf, an OR of the field, a negation, a parenthesised AND.
    for q in [
        "res:1080p",
        "res:1080p | res:720p",
        "-res:720p",
        "-(res:720p | res:1080p)",
        "!(res:720p res:1080p)",
    ] {
        let n = p(q);
        assert!(res.owns(&n), "{q}");
        assert_eq!(without_facet(&n, res), Some(Node::All), "{q}");
    }
    // Other fields stay, the hidden clause too.
    let n = p("dark -res:720p ext:mkv").without_hidden();
    assert_eq!(
        without_facet(&n, res),
        Some(p("dark ext:mkv").without_hidden())
    );
    assert_eq!(
        without_facet(&n, Facet::Ext),
        Some(p("dark -res:720p").without_hidden())
    );
    // Mixed fields, nested below the top level, or inside a file clause:
    // nobody's.
    for q in [
        "dark (res:1080p | type:movie)",
        "dark -(res:1080p ext:mkv)",
        "dark file:(ext:mkv)",
        "dark (ext:mkv (res:720p | type:tv))",
    ] {
        let n = p(q);
        for f in Facet::ALL {
            assert_eq!(without_facet(&n, f), None, "{q}: {}", f.name());
        }
    }
    // Flags and categories.
    assert!(Facet::Private.owns(&p("private:no")));
    assert!(Facet::Private.owns(&p("-private:yes")));
    assert!(!Facet::V2.owns(&p("private:no")));
    assert!(Facet::Category.owns(&p("cat:video | cat:audio")));
    assert!(!Facet::Category.owns(&p("bytes:video>50")));
    // Shares: "has some" (what the facet counts) is a selection, "has
    // none" an exclusion, any other range a plain filter.
    for (q, want) in [
        ("cat:video", Some(false)),
        ("cat:video>0", Some(false)),
        ("cat:video>=80%", None),
        ("cat:video=10..50", None),
        ("cat:video=0", Some(true)),
        ("-cat:video=0", Some(false)),
        ("cat:video<50", None),
        ("cat:video=0..100", None),
    ] {
        let n = p(q);
        let got = Facet::Category.selection(&n).first().map(|(v, neg)| {
            assert_eq!(v, "video");
            *neg
        });
        assert_eq!(got, want, "{q}");
        assert_eq!(Facet::Category.owns(&n), want.is_some(), "{q}");
    }
    assert!(Facet::Has.owns(&p("has:nfo")));
    assert!(Facet::Adult.owns(&p("adult:scene,vr")));
    // Selections, with negations.
    let n = p("dark (res:1080p | res:720p) -res:480p -(-res:2160p)");
    assert_eq!(
        res.selection(&n),
        [
            ("1080p".to_owned(), false),
            ("720p".to_owned(), false),
            ("480p".to_owned(), true),
            ("2160p".to_owned(), false),
        ]
    );
}

#[test]
fn always_on_filters_hold_in_every_pass() {
    // Adult hidden (§20.9): the visibility clause is a top-level
    // `-type:adult`, which would read as the `type` facet's own clause.
    let docs = corpus(500);
    let index = build(&docs, 2);
    let hide = vec![crate::parse("-type:adult").unwrap()];
    for q in [
        "",
        "type:movie,tv",
        "res:1080p private:no",
        "-type:music common",
    ] {
        let node = crate::parse(q).unwrap();
        let full = with_filters(node.clone(), &hide);
        let l = lease(&index, &full);
        let got = facets(&l, &node, &hide, &all_values(), &CancelToken::new()).unwrap();
        let types = got.term(Facet::Type).unwrap();
        assert!(
            types.values.iter().all(|v| v.value != "adult"),
            "{q}: {types:?}"
        );
        assert!(got.term(Facet::Adult).is_none(), "{q}");
        // Every pass counts within the filter: each facet's query, with
        // the filter, as the index counts it.
        for (f, t) in &got.terms {
            let base = with_filters(without_facet(&node, *f).unwrap_or(node.clone()), &hide);
            for v in &t.values {
                let narrowed = Node::And {
                    of: vec![base.clone(), leaf(*f, &v.value)],
                };
                assert_eq!(
                    v.count as usize,
                    total(&index, &narrowed),
                    "{q}: {}={}",
                    f.name(),
                    v.value
                );
            }
        }
        assert_eq!(got.matches as usize, l.total().value, "{q}");
    }
}

#[test]
fn adult_facet_follows_the_class() {
    let docs = corpus(500);
    let index = build(&docs, 2);
    let stale = Node::And {
        of: vec![
            crate::parse("adult:scene").unwrap(),
            Node::Not {
                of: Box::new(adult_class()),
            },
        ],
    };
    assert!(
        total(&index, &stale) > 0,
        "the fixture has corrected torrents"
    );
    // Shown: only Adult-class torrents count, selected or not.
    for q in ["", "common", "adult:scene", "type:adult,software"] {
        let (node, _, got) = run(&index, q, &all_values());
        let adult = got.term(Facet::Adult).unwrap();
        let base = without_facet(&node, Facet::Adult).unwrap_or(node.clone());
        for v in &adult.values {
            let narrowed = Node::And {
                of: vec![base.clone(), leaf(Facet::Adult, &v.value)],
            };
            assert_eq!(
                v.count as usize,
                total(&index, &narrowed),
                "{q}: {}",
                v.value
            );
        }
        assert!(adult.values.iter().any(|v| v.count > 0), "{q}");
    }
    // A class without Adult torrents lists nothing, stale kinds or not.
    let (_, _, got) = run(&index, "type:software", &all_values());
    assert!(got.term(Facet::Adult).is_none());
    // Hidden: never served, even when the query names a kind.
    let hide = vec![crate::parse("-type:adult").unwrap()];
    let params = FacetParams {
        hide_adult: true,
        ..all_values()
    };
    for q in ["", "type:movie", "adult:scene"] {
        let node = crate::parse(q).unwrap();
        let l = lease(&index, &with_filters(node.clone(), &hide));
        let got = facets(&l, &node, &hide, &params, &CancelToken::new()).unwrap();
        assert!(got.term(Facet::Adult).is_none(), "{q}");
        assert!(!got.unavailable.contains(&"adult".to_owned()), "{q}");
        let types = got.term(Facet::Type).unwrap();
        assert!(types.values.iter().all(|v| v.value != "adult"), "{q}");
    }
}

#[test]
fn selected_values_outside_the_top_are_listed() {
    let docs = corpus(260);
    let index = build(&docs, 1);
    let params = FacetParams {
        limits: [(Facet::Group, 2), (Facet::Ext, 1)].into_iter().collect(),
        ..FacetParams::default()
    };
    // g12 is the least common group; zz names none.
    let (_, _, got) = run(&index, "group:g12,zz -ext:exe", &params);
    let groups = got.term(Facet::Group).unwrap();
    let names: Vec<&str> = groups.values.iter().map(|v| v.value.as_str()).collect();
    let top: Vec<&str> = names[..2].to_vec();
    let outside = ["g12", "zz"].iter().filter(|g| !top.contains(g)).count();
    assert_eq!(names.len(), 2 + outside, "{names:?}");
    assert!(names.contains(&"g12") && names.contains(&"zz"));
    assert!(groups.values[0].count >= groups.values[1].count);
    let zz = groups.values.iter().find(|v| v.value == "zz").unwrap();
    assert_eq!((zz.count, zz.selected, zz.excluded), (0, true, false));
    assert!(
        groups
            .values
            .iter()
            .find(|v| v.value == "g12")
            .unwrap()
            .selected
    );
    assert_eq!(groups.distinct, 13);
    let listed: u64 = groups.values.iter().map(|v| v.count).sum();
    let without_groups = total(&index, &crate::parse("-ext:exe").unwrap());
    assert_eq!(
        (listed + groups.other) as usize,
        without_groups,
        "the group facet ignores its own clause"
    );
    // The top value of `ext`, and the excluded one.
    let ext = got.term(Facet::Ext).unwrap();
    let exe = ext.values.iter().find(|v| v.value == "exe").unwrap();
    assert!(exe.excluded && !exe.selected && exe.count > 0);
    assert_eq!(
        ext.values.len(),
        if ext.values[0].value == "exe" { 1 } else { 2 }
    );
    // Default limit: 8 of 13 groups.
    let (_, _, got) = run(&index, "", &FacetParams::default());
    assert_eq!(got.term(Facet::Group).unwrap().values.len(), DEFAULT_LIMIT);
}

#[test]
fn histograms_have_explicit_edges() {
    let docs = corpus(600);
    let index = build(&docs, 2);
    let first_run = T0 + 30 * 86_400;
    let params = FacetParams {
        first_run: Some(first_run),
        ..FacetParams::default()
    };
    let (_, _, got) = run(&index, "", &params);
    let size = got.histogram(Histo::Size).unwrap();
    assert_eq!(size.unit, Unit::Bytes);
    assert_eq!(size.bins.len(), SIZE_BINS);
    assert_eq!((size.bins[0].lo, size.bins[0].hi), (0, Some(1 << 20)));
    assert_eq!((size.bins[1].lo, size.bins[1].hi), (1 << 20, Some(1 << 21)));
    assert_eq!(
        (size.bins[20].lo, size.bins[20].hi),
        (1 << 39, Some(1 << 40))
    );
    assert_eq!((size.bins[21].lo, size.bins[21].hi), (1 << 40, None));
    for w in size.bins.windows(2) {
        assert_eq!(w[0].hi, Some(w[1].lo));
    }
    // 600 torrents three hours apart: 75 days, in day bins.
    let disc = got.histogram(Histo::Discovered).unwrap();
    assert_eq!(disc.unit, Unit::Day);
    assert_eq!(disc.bins[0].lo, T0.div_euclid(DAY) * DAY);
    for w in disc.bins.windows(2) {
        assert_eq!(w[0].hi, Some(w[1].lo));
        assert_eq!(w[0].hi.unwrap() - w[0].lo, DAY);
    }
    for b in &disc.bins {
        assert_eq!(b.backfill, b.hi.unwrap() <= first_run, "{b:?}");
    }
    assert!(disc.bins.iter().any(|b| b.backfill) && disc.bins.iter().any(|b| !b.backfill));
    let year = got.histogram(Histo::Year).unwrap();
    assert_eq!(year.unit, Unit::Year);
    // `1990 + i % 30` where a year is the only one: 1992 is the first.
    assert_eq!(year.bins.first().map(|b| b.lo), Some(1992));
    assert_eq!(year.bins.last().map(|b| b.hi), Some(Some(2020)));
    assert_eq!(year.missing, 180, "no year in three of ten");
    // No first run known: nothing marked.
    let (_, _, got) = run(&index, "", &FacetParams::default());
    let disc = got.histogram(Histo::Discovered).unwrap();
    assert!(disc.bins.iter().all(|b| !b.backfill));
    // Nothing matches: no bins to choose from, but the size edges.
    let (_, _, got) = run(&index, "nosuchword", &FacetParams::default());
    assert!(got.histogram(Histo::Discovered).unwrap().bins.is_empty());
    assert!(got.histogram(Histo::Year).unwrap().bins.is_empty());
    assert!(
        got.histogram(Histo::Size)
            .unwrap()
            .bins
            .iter()
            .all(|b| b.count == 0)
    );
    assert!(
        got.terms
            .iter()
            .all(|(f, t)| *f != Facet::Adult && t.values.iter().all(|v| v.count == 0))
    );
}

#[test]
fn discovered_bins_follow_the_range() {
    let at = |s: i64| {
        let mut m = HashMap::new();
        m.insert(hour(T0), 1.0);
        m.insert(hour(T0 + s), 2.0);
        m
    };
    let unit = |s: i64| discovered_bins(&at(s), None).0;
    assert_eq!(unit(10 * HOUR), Unit::Hour);
    assert_eq!(unit(3 * DAY), Unit::Day);
    assert_eq!(unit(200 * DAY), Unit::Week);
    assert_eq!(unit(3 * 365 * DAY), Unit::Month);
    // Weeks start on a Thursday at 00:00 UTC (1970-01-01 was one).
    let (_, bins) = discovered_bins(&at(200 * DAY), None);
    assert!(bins.iter().all(|b| b.lo.rem_euclid(WEEK) == 0));
    assert_eq!(bins.iter().map(|b| b.count).sum::<u64>(), 3);
    // Months are calendar months: 2023-07-22 is in July's bin.
    let (_, bins) = discovered_bins(&at(3 * 365 * DAY), None);
    assert_eq!(bins[0].lo, days_from_civil(2023, 7, 1) * DAY);
    assert_eq!(bins[0].hi, Some(days_from_civil(2023, 8, 1) * DAY));
    assert_eq!(bins.len(), 37);
    for d in [-800_000, -1, 0, 59, 365, 11_016, 19_000, 2_000_000] {
        let (y, m, day) = civil(d);
        assert_eq!(days_from_civil(y, m, day), d);
    }
    assert_eq!(civil(0), (1970, 1, 1));
    assert_eq!(civil(days_from_civil(2024, 2, 29)), (2024, 2, 29));
}

#[test]
fn stray_dates_go_in_edge_bins() {
    // 1,000 torrents over 60 days, one at 1970 (a source's created_at of
    // 0) and one in 9999.
    let mut hours: HashMap<i64, f64> = (0..1_000).map(|i| (hour(T0 + i * 5_184), 1.0)).collect();
    let far = days_from_civil(9999, 6, 1) * DAY;
    hours.insert(0, 1.0);
    hours.insert(hour(far), 1.0);
    let (unit, bins) = discovered_bins(&hours, Some(T0 + 10 * DAY));
    assert_eq!(unit, Unit::Day, "chosen from the bulk's range");
    let (first, last) = (&bins[0], &bins[bins.len() - 1]);
    assert_eq!((first.lo, first.count), (0, 1));
    assert!(first.backfill);
    assert_eq!((last.hi, last.count), (None, 1));
    assert_eq!(last.lo, bins[bins.len() - 2].hi.unwrap());
    assert!(bins.len() <= 64, "61 days and two edges: {}", bins.len());
    assert_eq!(bins.iter().map(|b| b.count).sum::<u64>(), 1_002);
    // Bins tile: each starts where the last ended.
    for w in bins.windows(2) {
        assert_eq!(w[0].hi, Some(w[1].lo));
    }
    // A bulk spread over centuries is capped, in years.
    let wide: HashMap<i64, f64> = (0..2_000)
        .map(|y| (hour(days_from_civil(1000 + y, 3, 1) * DAY), 1.0))
        .collect();
    let (unit, bins) = discovered_bins(&wide, None);
    assert_eq!(unit, Unit::Year);
    assert!(bins.len() <= MAX_DISCOVERED_BINS, "{}", bins.len());
    assert_eq!(bins.iter().map(|b| b.count).sum::<u64>(), 2_000);
    assert_eq!(bins[1].hi, Some(bins[2].lo));
    // And no stray date makes a segment's hour counts span decades.
    let h = Hours::for_column(None, T0);
    assert!(h.dense.is_empty());
}

#[test]
fn size_bins_are_powers_of_two() {
    assert_eq!(size_bin(0), 0);
    assert_eq!(size_bin((1 << 20) - 1), 0);
    assert_eq!(size_bin(1 << 20), 1);
    assert_eq!(size_bin((1 << 21) - 1), 1);
    assert_eq!(size_bin(1 << 21), 2);
    assert_eq!(size_bin((1 << 40) - 1), 20);
    assert_eq!(size_bin(1 << 40), 21);
    assert_eq!(size_bin(u64::MAX), 21);
}

#[test]
fn a_big_segment_samples_sooner() {
    let p = Policy::default();
    // Spread over segments of 200k: exact up to a million matches.
    assert!(!p.samples(1_000_000, 200_000));
    assert!(p.samples(1_000_001, 200_000));
    // One big segment: exact up to 300k matches only.
    assert!(!p.samples(300_000, 1_000_000));
    assert!(p.samples(300_001, 640_000));
    assert!(!p.samples(300_001, 300_000));
    // In a pass: a one-segment index of 4,000 with a "big segment" of
    // 1,000 samples a 2,000-match pass that the plain threshold wouldn't.
    let docs = corpus(4_000);
    let index = build(&docs, 1);
    let params = |big| FacetParams {
        policy: Policy {
            sample_above: 1_000_000,
            big_segment: big,
            segment_sample_above: 512,
        },
        ..all_values()
    };
    let (_, l, got) = run(&index, "", &params(1_000));
    assert!(l.total().value > 1_000);
    assert!(got.sample_rate.is_some());
    assert!(got.term(Facet::Type).unwrap().approx);
    let (_, _, got) = run(&index, "", &params(10_000));
    assert!(got.sample_rate.is_none());
}

#[test]
fn large_counts_are_sampled_within_tolerance() {
    // 40,000 torrents in one segment, sampled with a 2,048-document
    // segment threshold, and "large" above 1,000 matches.
    let docs = corpus(40_000);
    let index = build(&docs, 1);
    let sampled = FacetParams {
        policy: Policy {
            sample_above: 1_000,
            segment_sample_above: 2_048,
            ..Policy::default()
        },
        ..all_values()
    };
    let exact = all_values();
    for q in [
        "",
        "common res:1080p",
        "third",
        "lang:fr | lang:de",
        // The `no`-only pass merged with a sampled shared one.
        "verified:yes",
        "common verified:yes",
    ] {
        let (_, _, est) = run(&index, q, &sampled);
        let (_, _, want) = run(&index, q, &exact);
        assert!(want.sample_rate.is_none(), "{q}: exact below the threshold");
        let rate = est.sample_rate.expect("sampled");
        assert!((rate - 1.0 / 16.0).abs() < 0.01, "{q}: rate {rate}");
        // Six standard deviations of a count scaled by 16 (module docs),
        // plus the edges of a stratum or two.
        let close = |got: u64, want: u64| {
            let bound = 6.0 * (16.0 * want as f64).sqrt() + 32.0;
            (got as f64 - want as f64).abs() <= bound
        };
        assert!(
            close(est.matches, want.matches),
            "{q}: {} vs {}",
            est.matches,
            want.matches
        );
        for (f, t) in &est.terms {
            assert!(t.approx, "{q}: {}", f.name());
            let w = want.term(*f).unwrap();
            for v in &w.values {
                let got = t
                    .values
                    .iter()
                    .find(|x| x.value == v.value)
                    .map_or(0, |x| x.count);
                assert!(
                    close(got, v.count),
                    "{q}: {}={} {got} vs {}",
                    f.name(),
                    v.value,
                    v.count
                );
            }
        }
        for (h, hist) in &est.histograms {
            assert!(hist.approx);
            let w = want.histogram(*h).unwrap();
            let sum = |h: &Histogram| h.bins.iter().map(|b| b.count).sum::<u64>() + h.missing;
            assert!(close(sum(hist), sum(w)), "{q}: {}", h.name());
        }
    }
    // A small result is exact even with sampling on: its own pass and the
    // shared one are under the threshold.
    let (_, _, small) = run(&index, "size:<2KB junk:<5", &sampled);
    assert!(small.sample_rate.is_none());
    assert!(small.terms.iter().all(|(_, t)| !t.approx));
}

#[test]
fn a_cancelled_facet_pass_stops_early() {
    // Cancelled on the 1,000th of 50,000 documents, it stops within one
    // check interval per segment.
    let docs = corpus(50_000);
    let index = build(&docs, 2);
    let cancel = CancelToken::new();
    let (compiled, visits) = tripwire(1_000, &cancel);
    let l = Lease::raw(
        index.clone(),
        compiled,
        Total {
            value: 50_000,
            approx: false,
        },
    );
    let r = facets(&l, &Node::All, &[], &FacetParams::default(), &cancel);
    assert!(matches!(r, Err(Error::Cancelled)), "{r:?}");
    let went = visits.load(Ordering::Relaxed);
    // Segments run in parallel, each checking on its own.
    let segments = l.searcher().segment_readers().len();
    let bound = 1_000 + segments * CHECK_EVERY as usize;
    assert!(bound < 50_000);
    assert!(went <= bound, "visited {went} of 50,000, bound {bound}");
    // Cancelled before it starts, it does nothing.
    let done = CancelToken::new();
    done.cancel();
    let l = lease(&index, &Node::All);
    assert!(matches!(
        facets(&l, &Node::All, &[], &FacetParams::default(), &done),
        Err(Error::Cancelled)
    ));
    // Out of its budget, it says so.
    let slow = crate::testing::slow(&index, std::time::Duration::from_micros(20));
    let l = Lease::raw(
        index.clone(),
        slow,
        Total {
            value: 50_000,
            approx: false,
        },
    );
    let budget = CancelToken::new().with_budget(std::time::Duration::from_millis(20));
    assert!(matches!(
        facets(&l, &Node::All, &[], &FacetParams::default(), &budget),
        Err(Error::OutOfTime)
    ));
}

#[test]
fn a_lease_keeps_its_snapshot_across_a_commit() {
    let docs = corpus(300);
    let index = build(&docs[..200], 1);
    let node = crate::parse("common res:1080p").unwrap();
    let l = lease(&index, &node);
    add(&index, &docs[200..], 1);
    let old = facets(&l, &node, &[], &all_values(), &CancelToken::new()).unwrap();
    let new_lease = lease(&index, &node);
    let new = facets(&new_lease, &node, &[], &all_values(), &CancelToken::new()).unwrap();
    let in_first = |n: u64| (0..n).filter(|i| i % 2 == 0 && i % 4 != 3).count();
    // `res` drops its own clause: every `common` torrent with a res.
    let res_total = |f: &Facets| -> u64 {
        f.term(Facet::Res)
            .unwrap()
            .values
            .iter()
            .map(|v| v.count)
            .sum()
    };
    assert_eq!(res_total(&old) as usize, in_first(200));
    assert_eq!(res_total(&new) as usize, in_first(300));
    assert_eq!(old.matches as usize, l.total().value);
    assert!(new.matches > old.matches);
}

#[test]
fn unavailable_groups_are_named_not_zeroed() {
    let docs = corpus(50);
    let index = build(&docs, 1);
    let (_, _, got) = run(&index, "", &FacetParams::default());
    // Swarm buckets are behind a flag until M4's fields are indexed.
    const { assert!(!SWARM_BUCKETS) };
    assert_eq!(got.unavailable, ["seeders", "trackers"]);
    // Every other facet is served, in decision order; adult only when
    // there's something to list.
    let names: Vec<&str> = got.terms.iter().map(|(f, _)| f.name()).collect();
    assert_eq!(
        names,
        [
            "type",
            "ext",
            "res",
            "category",
            "lang",
            "group",
            "codec",
            "audio",
            "hdr",
            "private",
            "v2",
            "has",
            "ambiguous",
            "imported",
            "backfill",
            "network",
            "source",
            "verified",
            "adult"
        ]
    );
    let (_, _, got) = run(&index, "-type:adult", &FacetParams::default());
    assert!(got.term(Facet::Adult).is_none());
    // Fields no torrent has: an empty list, not zeros.
    assert!(got.term(Facet::Codec).unwrap().values.is_empty());
    assert_eq!(
        Facet::ALL.map(|f| Facet::from_name(f.name())),
        Facet::ALL.map(Some)
    );
    assert_eq!(Facet::from_name("seeders"), None);
}

/// Documents indexed before SRC-3 carry no `verified`, `network` or
/// `source` value, and every one is a verified `bt` torrent: the
/// defaults count them, as `compile.rs`'s `provenance` reads them.
#[test]
fn documents_without_provenance_fields_count_as_the_defaults() {
    let mut docs = corpus(300);
    let index = SearchIndex::in_memory().unwrap();
    let f = *index.fields();
    let (raw, reader) = index.raw();
    let mut w: tantivy::IndexWriter = raw.writer_with_num_threads(1, 50 << 20).unwrap();
    for (i, d) in docs.iter_mut().enumerate() {
        let doc = d.to_document(&f);
        if i % 3 != 0 {
            w.add_document(doc).unwrap();
            continue;
        }
        // The shape a pre-SRC-3 build wrote.
        d.provenance = verified_bt();
        let mut old = tantivy::TantivyDocument::new();
        for (field, v) in doc.field_values() {
            if ![f.verified, f.network, f.source].contains(&field) {
                old.add_field_value(field, v);
            }
        }
        w.add_document(old).unwrap();
    }
    w.commit().unwrap();
    reader.reload().unwrap();
    let index = Arc::new(index);
    for q in [
        "",
        "verified:yes",
        "verified:no",
        "verified:imported",
        "verified:yes,imported",
        "verified:yes,no",
        "verified:yes,imported common",
        "network:bt common",
        "-network:bt",
        "source:dht",
    ] {
        validate(&docs, &index, q);
    }
}

#[test]
fn provenance_facets_count_the_default_as_the_rest() {
    let docs = corpus(200);
    let index = build(&docs, 2);
    let (_, _, got) = run(&index, "", &all_values());
    let count = |f: Facet, v: &str| {
        got.term(f)
            .unwrap()
            .values
            .iter()
            .find(|x| x.value == v)
            .map_or(0, |x| x.count)
    };
    let no = (0..200u64).filter(|i| i % 11 == 5).count() as u64;
    let imported = (0..200u64).filter(|i| i % 11 == 8).count() as u64;
    assert_eq!(count(Facet::Verified, "no"), no);
    assert_eq!(count(Facet::Verified, "imported"), imported);
    assert_eq!(count(Facet::Verified, "yes"), 200 - no - imported);
    let other = (0..200u64)
        .filter(|i| i.is_multiple_of(13) || i % 13 == 7)
        .count() as u64;
    assert_eq!(count(Facet::Network, "bt"), 200 - other);
    // `source` is many-valued, and a document without one counts under
    // none.
    let dht = (0..200u64).filter(|i| !i.is_multiple_of(17)).count() as u64;
    assert_eq!(count(Facet::Source, "dht"), dht);
    assert_eq!(count(Facet::Source, "nyaa"), 67);
    assert!(!got.term(Facet::Source).unwrap().partial);
    // The default clause is the facet's selection: imports are shown
    // and counted, and `no` still counts.
    let value = |v: &TermCounts, x: &str| v.values.iter().find(|y| y.value == x).cloned();
    let (_, _, got) = run(&index, "verified:yes,imported", &all_values());
    let v = got.term(Facet::Verified).unwrap();
    let yes = value(v, "yes").unwrap();
    assert!(yes.selected && yes.count == 200 - no - imported);
    let imp = value(v, "imported").unwrap();
    assert!(imp.selected && imp.count == imported);
    let unverified = value(v, "no").unwrap();
    assert!(!unverified.selected && unverified.count == no);
    assert_eq!(got.matches, 200 - no);
    // Every other selection that takes `yes` counts the same three.
    for q in ["verified:yes", "verified:yes,no", "verified:imported"] {
        let (_, _, got) = run(&index, q, &all_values());
        let v = got.term(Facet::Verified).unwrap();
        for (x, c) in [
            ("yes", 200 - no - imported),
            ("imported", imported),
            ("no", no),
        ] {
            assert_eq!(value(v, x).map_or(0, |y| y.count), c, "{q}: {x}");
        }
    }
    // `verified:yes` alone leaves imports out.
    let (_, _, got) = run(&index, "verified:yes", &all_values());
    assert_eq!(got.matches, 200 - no - imported);
}

mod rebuild {
    //! The schema bump: an index of the previous version serves (without
    //! the year histogram) while this build's is built, then facets come
    //! from the new one.

    use std::path::Path;
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;

    use lodestar_store::{Store, StoreConfig};
    use tantivy::TantivyDocument;

    use super::*;
    use crate::rebuild::{IndexVersion, Serving, ServingConfig};
    use crate::schema::{SCHEMA_VERSION, TOKENIZER_VERSION};
    use crate::{LiveConfig, compile};

    const HEAP: usize = 15 << 20;

    fn add_torrent(store: &mut Store, name: &str) {
        use lodestar_bencode::{OwnedValue, to_vec};
        let b = |s: &str| OwnedValue::Bytes(s.as_bytes().to_vec());
        let raw = to_vec(&OwnedValue::Dict(
            [
                ("length", OwnedValue::Int(2_000_000_000)),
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
            .insert(&[lodestar_store::NewTorrent {
                info: &info,
                raw_info: Some(&raw),
                discovered_at: 1_700_000_000,
                metadata_at: 1_700_000_001,
                extra_flags: 0,
                source: lodestar_store::SourceId::new(0).unwrap(),
            }])
            .unwrap();
    }

    /// The previous version's index in `dir`: this schema without
    /// `release_year`, filled from `store`.
    fn create_previous(dir: &Path, store: &mut Store) {
        std::fs::create_dir_all(dir.join("files")).unwrap();
        let (current, _) = crate::schema::build();
        let mut b = tantivy::schema::Schema::builder();
        for (_, entry) in current.fields() {
            if entry.name() != "release_year" {
                b.add_field(entry.clone());
            }
        }
        tantivy::Index::create_in_dir(dir, b.build()).unwrap();
        tantivy::Index::builder()
            .schema(crate::files::schema().0)
            .settings(crate::files::settings())
            .create_in_dir(dir.join("files"))
            .unwrap();
        let (probe, _) = SearchIndex::open_existing(dir).unwrap().unwrap();
        assert_eq!(probe.missing_fields(), ["release_year"]);
        let (fields, file_fields) = (probe.fields(), probe.file_fields());
        let open = |d: &Path| {
            let index = tantivy::Index::open_in_dir(d).unwrap();
            index.tokenizers().register(
                crate::tokenizer::NAME_TOKENIZER,
                crate::tokenizer::NameTokenizer::default(),
            );
            index.tokenizers().register(
                crate::schema::TRIGRAM_TOKENIZER,
                crate::schema::trigram_analyzer(),
            );
            index.writer::<TantivyDocument>(HEAP).unwrap()
        };
        let (mut w, mut fw) = (open(dir), open(&dir.join("files")));
        for id in store.ids_after(0, 10_000).unwrap() {
            let row = store.torrent(id).unwrap().unwrap();
            let tree = store.files(id).unwrap().unwrap();
            let mut doc = TorrentDoc::new(&row, &tree);
            let e = store.enrichment(id).unwrap().unwrap();
            let record = lodestar_classify::Record::decode(&e.data).unwrap();
            doc.enriched = DocEnrichment::new(&record, None);
            let mut d = TantivyDocument::new();
            for (f, v) in doc.to_document(fields).field_values() {
                if f != compile::ABSENT {
                    d.add_field_value(f, v);
                }
            }
            w.add_document(d).unwrap();
            for fd in crate::files::file_docs(
                id as u64,
                &tree,
                lodestar_store::hold_sig::layout(row.piece_len, row.flags),
            ) {
                fw.add_document(fd.to_document(file_fields)).unwrap();
            }
        }
        w.commit().unwrap();
        fw.commit().unwrap();
    }

    #[test]
    fn the_previous_version_is_rebuilt_and_serves_facets_after_the_swap() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("index");
        let db = tmp.path().join("s.db");
        let mut store = Store::open(&db, StoreConfig::default()).unwrap();
        for i in 0..30 {
            add_torrent(&mut store, &format!("Film.{i}.{}.1080p.mkv", 2000 + i % 3));
        }
        lodestar_pipeline::enrich::enrich_stored(&mut store, 0, 100)
            .unwrap()
            .unwrap();
        let previous = IndexVersion {
            schema: SCHEMA_VERSION - 1,
            tokenizer: TOKENIZER_VERSION,
        };
        create_previous(&root.join(previous.dir_name()), &mut store);

        let hold = Arc::new(AtomicBool::new(true));
        let config = ServingConfig {
            live: LiveConfig {
                heap_bytes: HEAP,
                poll: Duration::from_millis(20),
                commit_every: Duration::from_millis(50),
                batch: 10,
                ..LiveConfig::default()
            },
            rebuild_commit_docs: 10,
            hold_before_finish: Some(hold.clone()),
            ..ServingConfig::default()
        };
        let serving = Serving::open_or_rebuild(&root, &db, config).unwrap();
        assert_eq!(serving.progress().unwrap().from, previous);
        let facets_now = || {
            let index = serving.index();
            let node = crate::parse("film").unwrap();
            let l = Lease::new(
                index,
                &node,
                NOW,
                crate::Sort::Relevance,
                &CancelToken::new(),
            )
            .unwrap();
            facets(&l, &node, &[], &FacetParams::default(), &CancelToken::new()).unwrap()
        };
        // The old index serves every facet it can; the year histogram
        // needs the new field.
        let before = facets_now();
        assert_eq!(before.matches, 30);
        assert_eq!(
            before.unavailable,
            ["category", "year", "seeders", "trackers"]
        );
        assert!(before.term(Facet::Category).is_none());
        assert!(before.histogram(Histo::Year).is_none());
        let res = before.term(Facet::Res).unwrap();
        assert_eq!(res.values[0].value, "1080p");
        assert_eq!(res.values[0].count, 30);

        hold.store(false, Ordering::Relaxed);
        let start = std::time::Instant::now();
        while serving.rebuilding() {
            assert!(
                start.elapsed() < Duration::from_secs(60),
                "the rebuild finishes"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            serving.progress().and_then(|p| p.error),
            None,
            "the swap succeeded"
        );
        let after = facets_now();
        assert_eq!(after.unavailable, ["seeders", "trackers"]);
        let year = after.histogram(Histo::Year).unwrap();
        let counts: Vec<(i64, u64)> = year.bins.iter().map(|b| (b.lo, b.count)).collect();
        assert_eq!(counts, [(2000, 10), (2001, 10), (2002, 10)]);
        assert_eq!(after.term(Facet::Res).unwrap().values[0].count, 30);
        let video = after.term(Facet::Category).unwrap();
        assert_eq!(
            (video.values[0].value.as_str(), video.values[0].count),
            ("video", 30)
        );
        serving.shutdown().unwrap();
    }

    /// While `source` is backfilled (a build shipping a new generation
    /// of it), documents the walk hasn't reached count under no source,
    /// so the facet says it's partial. `verified` and `network` count
    /// the rest as their default and never are.
    #[test]
    fn the_source_facet_is_partial_while_it_is_backfilled() {
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        for i in 0..10 {
            add_torrent(&mut store, &format!("Walk.{i}.mkv"));
        }
        let index = SearchIndex::in_memory().unwrap();
        let mut w = index.writer(HEAP).unwrap();
        while w.catch_up(&mut store, 100).unwrap() > 0 {}
        w.commit().unwrap();
        drop(w);
        let gens = crate::Generations::current();
        let next = gens.get("source").unwrap() + 1;
        let index = Arc::new(index.with_generations(gens.with("source", next)).unwrap());
        // Half the walk done.
        let mut w = index.writer(HEAP).unwrap();
        w.catch_up(&mut store, 5).unwrap();
        w.commit().unwrap();
        assert!(matches!(
            index.availability("source"),
            crate::Availability::Backfilling { .. }
        ));
        let (_, l, got) = run(&index, "", &all_values());
        assert!(!index.availability_in("source", &l).complete());
        assert!(got.term(Facet::Source).unwrap().partial);
        assert!(!got.term(Facet::Verified).unwrap().partial);
        assert!(!got.term(Facet::Network).unwrap().partial);
        // The walk done: complete again.
        while w.catch_up(&mut store, 100).unwrap() > 0 {}
        w.commit().unwrap();
        assert!(index.availability("source").complete());
        let (_, _, got) = run(&index, "", &all_values());
        assert!(!got.term(Facet::Source).unwrap().partial);
    }
}

/// A torrent named `name` in release group `group` (as the index holds
/// it: lower case), and nothing else.
fn grouped(id: u64, name: &str, group: &str) -> TorrentDoc {
    let mut d = doc(id);
    d.id = id + 1;
    d.name = name.to_owned();
    d.enriched.tags = vec![
        "type:movie".to_owned(),
        format!("group:{}", group.to_lowercase()),
    ];
    d
}

fn group_value<'a>(f: &'a Facets, v: &str) -> &'a ValueCount {
    f.term(Facet::Group)
        .unwrap()
        .values
        .iter()
        .find(|x| x.value == v)
        .unwrap_or_else(|| panic!("{v} listed"))
}

#[test]
fn a_group_shows_its_most_common_spelling() {
    let mut docs = Vec::new();
    let names = [
        "Movie.One.2020.1080p.BluRay.x264-RARBG",
        "Movie.Two.2021.2160p.WEB-DL-RARBG",
        "Rarbg.Collection.Movie.Three-RARBG",
        "Movie.Four.720p-Rarbg",
        "movie.five.480p-rarbg",
    ];
    for (i, n) in names.iter().enumerate() {
        docs.push(grouped(i as u64, n, "rarbg"));
    }
    // A tie: two each; byte order puts "ABC" before "AbC".
    for (i, n) in ["X-AbC", "Y-ABC", "Z-AbC", "W-ABC"].iter().enumerate() {
        docs.push(grouped(10 + i as u64, n, "abc"));
    }
    // Already lower case in the names: no label.
    docs.push(grouped(20, "Some.Show-ntb", "ntb"));
    // The group came from a file name, not the torrent's: no label.
    docs.push(grouped(21, "Ambiguous Name", "flux"));
    let index = build(&docs, 3);
    let (_, _, f) = run(&index, "", &FacetParams::default());
    assert_eq!(group_value(&f, "rarbg").label.as_deref(), Some("RARBG"));
    assert_eq!(group_value(&f, "abc").label.as_deref(), Some("ABC"));
    assert_eq!(group_value(&f, "ntb").label, None);
    assert_eq!(group_value(&f, "flux").label, None);
    // Other facets never get one.
    for (g, t) in &f.terms {
        if *g != Facet::Group {
            assert!(t.values.iter().all(|v| v.label.is_none()), "{g:?}");
        }
    }

    // Matching is unchanged: either case finds the same torrents, and the
    // value stays the code a click sends, selected under either spelling.
    let lower = ids_of(&index, &crate::parse("group:rarbg").unwrap());
    let upper = ids_of(&index, &crate::parse("group:RARBG").unwrap());
    assert_eq!(lower.len(), 5);
    assert_eq!(lower, upper);
    for q in ["group:rarbg", "group:RARBG", "group:Rarbg"] {
        let (_, _, f) = run(&index, q, &FacetParams::default());
        let v = group_value(&f, "rarbg");
        assert!(v.selected, "{q}");
        assert_eq!(v.count, 5, "{q}");
        assert_eq!(v.label.as_deref(), Some("RARBG"), "{q}");
    }
    // A selected group nothing has is listed at 0, without a label.
    let (_, _, f) = run(&index, "group:NoSuch", &FacetParams::default());
    let v = group_value(&f, "nosuch");
    assert!(v.selected && v.count == 0 && v.label.is_none());
}

#[test]
fn one_odd_record_cant_take_a_group_over() {
    // The latest-written torrent spells it oddly; the rest agree.
    let mut docs: Vec<TorrentDoc> = (0..40)
        .map(|i| grouped(i, &format!("Film.{i}.1080p-RARBG"), "rarbg"))
        .collect();
    docs.push(grouped(40, "Film.40.1080p-rArBg", "rarbg"));
    let index = build(&docs, 2);
    let (_, _, f) = run(&index, "", &FacetParams::default());
    assert_eq!(group_value(&f, "rarbg").label.as_deref(), Some("RARBG"));
    // Nor a burst of them in one stretch of the index: the samples
    // spread over the whole posting list, so a spelling needs most of
    // the group's torrents.
    for i in 41..51 {
        docs.push(grouped(i, &format!("Film.{i}-rArBg"), "rarbg"));
    }
    let index = build(&docs, 3);
    let (_, _, f) = run(&index, "", &FacetParams::default());
    assert_eq!(group_value(&f, "rarbg").label.as_deref(), Some("RARBG"));
}

#[test]
fn samples_spread_over_the_posting_list_and_skip_deleted_documents() {
    let docs: Vec<TorrentDoc> = (0..100)
        .map(|i| grouped(i, &format!("F.{i}-GRP"), "grp"))
        .collect();
    let index = build(&docs, 4);
    let term = tantivy::Term::from_field_text(index.fields().tag, "group:grp");
    let searcher = index.raw().1.searcher();
    let got = sample_docs(&searcher, &term, 8, &CancelToken::new()).unwrap();
    assert_eq!(got.len(), 8);
    // Two per segment of 25, distinct.
    for seg in 0..4u32 {
        assert_eq!(got.iter().filter(|a| a.segment_ord == seg).count(), 2);
    }
    let mut dedup = got.clone();
    dedup.dedup();
    assert_eq!(dedup, got);
    // Fewer documents than samples: each once.
    let few: Vec<TorrentDoc> = (0..3).map(|i| grouped(i, "A-G", "g")).collect();
    let small = build(&few, 2);
    let t = tantivy::Term::from_field_text(small.fields().tag, "group:g");
    assert_eq!(
        sample_docs(&small.raw().1.searcher(), &t, 8, &CancelToken::new())
            .unwrap()
            .len(),
        3
    );
    // No such term: nothing.
    let none = tantivy::Term::from_field_text(small.fields().tag, "group:zzz");
    assert!(
        sample_docs(&small.raw().1.searcher(), &none, 8, &CancelToken::new())
            .unwrap()
            .is_empty()
    );

    // Delete every "GRP" spelling: the label follows the live ones.
    let mut docs: Vec<TorrentDoc> = (0..30)
        .map(|i| grouped(i, &format!("F.{i}-GRP"), "grp"))
        .collect();
    docs.extend((30..40).map(|i| grouped(i, &format!("F.{i}-Grp"), "grp")));
    let index = build(&docs, 2);
    {
        let (raw, reader) = index.raw();
        let mut w: tantivy::IndexWriter = raw.writer_with_num_threads(1, 50 << 20).unwrap();
        w.set_merge_policy(Box::new(NoMergePolicy));
        for i in 0..30u64 {
            w.delete_term(tantivy::Term::from_field_u64(index.fields().id, i + 1));
        }
        w.commit().unwrap();
        reader.reload().unwrap();
    }
    let (_, _, f) = run(&index, "", &FacetParams::default());
    assert_eq!(group_value(&f, "grp").count, 10);
    assert_eq!(group_value(&f, "grp").label.as_deref(), Some("Grp"));
}

#[test]
fn a_long_list_reads_fewer_names_per_group() {
    // 100 groups listed: MIN_LABEL_SAMPLES names each, until LABEL_READS
    // runs out.
    let docs: Vec<TorrentDoc> = (0..300)
        .map(|i| {
            let g = format!("Grp{}", i % 100);
            grouped(i, &format!("F.{i}-{g}"), &g)
        })
        .collect();
    let index = build(&docs, 2);
    let mut limits = BTreeMap::new();
    limits.insert(Facet::Group, MAX_LIMIT);
    let params = FacetParams::new(limits, None, false);
    let (_, _, f) = run(&index, "", &params);
    let values = &f.term(Facet::Group).unwrap().values;
    assert_eq!(values.len(), 100);
    // 256 reads at 3 each: the top 85 get their spelling, the rest show
    // as sent.
    let labelled = 85;
    assert_eq!(LABEL_READS / MIN_LABEL_SAMPLES, labelled);
    for (i, v) in values.iter().enumerate() {
        let want = format!("Grp{}", v.value.trim_start_matches("grp"));
        if i < labelled {
            assert_eq!(v.label.as_deref(), Some(want.as_str()), "{i}");
        } else {
            assert_eq!(v.label, None, "{i}");
        }
    }
    // The default limit: every value gets one.
    let (_, _, f) = run(&index, "", &FacetParams::default());
    let values = &f.term(Facet::Group).unwrap().values;
    assert_eq!(values.len(), DEFAULT_LIMIT);
    assert!(values.iter().all(|v| v.label.is_some()));
}

#[test]
fn few_documents_can_give_fewer_samples() {
    // Two van der Corput points share a rank only below seven documents;
    // `sample_ranks` drops the repeat rather than invent a rank.
    assert_eq!(sample_ranks(5, 5), vec![0, 1, 2, 3]);
    assert_eq!(sample_ranks(6, 6), vec![0, 1, 2, 3, 4]);
    assert_eq!(sample_ranks(7, 7), vec![0, 1, 2, 3, 4, 5, 6]);
    assert_eq!(sample_ranks(0, 3), vec![0]);
}

#[test]
fn spellings_are_found_as_words() {
    let cases: [(&str, &str, Option<&str>); 21] = [
        ("Movie.2020.1080p-RARBG", "rarbg", Some("RARBG")),
        // The last word of its own wins over an earlier one.
        ("Rarbg.Pack.Movie-RARBG", "rarbg", Some("RARBG")),
        // A word beats a later match inside another word.
        ("Movie-RARBG.rarbgx", "rarbg", Some("RARBG")),
        // Inside other words only: no vote (`flux` in "INFLUX").
        ("xRarbgx yRARBGy", "rarbg", None),
        ("INFLUX.2020", "flux", None),
        (
            "[FitGirl Repack] Game",
            "fitgirl repack",
            Some("FitGirl Repack"),
        ),
        ("Nothing here", "rarbg", None),
        ("", "rarbg", None),
        ("RARBG", "", None),
        // Only ASCII letters are re-cased (S1-20): a non-ASCII letter keeps
        // the value's form.
        ("Ünïcode-GRÜPPE", "grüppe", None),
        ("Ünïcode-GRüPPE", "grüppe", Some("GRüPPE")),
        // Capitals of other scripts never show (S1-20): the lower-case в
        // and ν stay, or there's no label.
        ("Movie.2024.1080p-RARВG", "rarвg", None),
        ("Movie.2024.1080p-RARвG", "rarвg", Some("RARвG")),
        ("Movie-ΝTB", "νtb", None),
        ("Movie-νTB", "νtb", Some("νTB")),
        // Lower-casing that changes the char count (İ is "i̇"): not char
        // for char, so no label.
        ("Show-İSTANBUL", "i̇stanbul", None),
        // Compatibility chars lower-case to the value but aren't
        // NFKC-stable: the Kelvin sign (U+212A) and the Angstrom sign
        // (U+212B).
        ("Show-\u{212A}ING", "king", None),
        ("Show-\u{212B}NGSTROM", "ångstrom", None),
        // A fit spelling elsewhere in the name still wins.
        ("KING-\u{212A}ING", "king", Some("KING")),
        // Two whole-word spellings: the last one is taken.
        ("-S.s", "s", Some("s")),
        ("-s.S", "s", Some("S")),
    ];
    for (name, value, want) in cases {
        assert_eq!(spelling_in(name, value), want, "{name:?} {value:?}");
    }
}

#[test]
fn the_most_votes_win_ties_by_byte_order() {
    assert_eq!(choose_spelling([]), None);
    assert_eq!(choose_spelling(["Rarbg"]), Some("Rarbg"));
    assert_eq!(
        choose_spelling(["Rarbg", "RARBG", "RARBG", "rarbg"]),
        Some("RARBG")
    );
    assert_eq!(choose_spelling(["Rarbg", "RARBG"]), Some("RARBG"));
    assert_eq!(choose_spelling(["b", "a", "b", "a"]), Some("a"));
}

mod label_props {
    use proptest::prelude::*;

    use unicode_normalization::UnicodeNormalization;

    use super::super::{choose_spelling, fit_label, sample_ranks, spelling_in};

    /// The runner's rules (§2.26, S1-20), stated directly: the value with
    /// some ASCII letters in upper case, and NFKC-stable.
    fn fit(label: &str, value: &str) -> bool {
        label.chars().count() == value.chars().count()
            && label
                .chars()
                .zip(value.chars())
                .all(|(l, v)| l == v || (v.is_ascii_lowercase() && l == v.to_ascii_uppercase()))
            && label.nfkc().collect::<String>() == label
    }

    /// `value` with the ASCII letters `mask` picks in upper case.
    fn recased(value: &str, mask: &[bool]) -> String {
        value
            .chars()
            .zip(mask.iter().cycle())
            .map(|(c, up)| if *up { c.to_ascii_uppercase() } else { c })
            .collect()
    }

    proptest! {
        #[test]
        fn a_spelling_found_lowers_to_the_value_and_is_in_the_name(
            name in "\\PC{0,40}",
            value in "[a-zäöüßσ0-9 ]{1,12}",
        ) {
            if let Some(s) = spelling_in(&name, &value) {
                prop_assert_eq!(s.to_ascii_lowercase(), value.clone());
                prop_assert!(name.contains(s));
                prop_assert!(fit(s, &value));
                // No char outside the value's, but a capital ASCII letter.
                prop_assert!(s.chars().all(|c| value.contains(c) || c.is_ascii_uppercase()));
            }
        }

        #[test]
        fn a_label_is_the_value_re_cased_and_nfkc_stable(
            label in "[a-zA-Z0-9\u{212A}\u{212B}\u{130}\u{FB01}\u{FF21}ÅåKkσΣςВвΝν ]{0,10}",
            value in "[a-z0-9åkσςвν ]{0,10}",
        ) {
            prop_assert_eq!(fit_label(&label, &value), fit(&label, &value));
            // And against the label's own lower case.
            let own = label.to_lowercase();
            prop_assert_eq!(fit_label(&label, &own), fit(&label, &own));
            if fit_label(&label, &value) {
                prop_assert_eq!(label.chars().count(), value.chars().count());
                let banned = ['\u{212A}', '\u{212B}', '\u{FB01}', '\u{FF21}', '\u{130}', 'Å', 'Σ', 'В', 'Ν'];
                prop_assert!(!label.contains(banned), "{:?}", label);
            }
        }

        #[test]
        fn a_recased_word_is_found(
            before in "[a-zA-Z0-9.]{0,20}",
            after in "[a-zA-Z0-9.]{0,20}",
            value in "[a-zäöü0-9]{1,12}",
            mask in proptest::collection::vec(any::<bool>(), 1..12),
        ) {
            let word = recased(&value, &mask);
            prop_assume!(super::super::fit_label(&word, &value));
            // Only the word may spell the value: `spelling_in` takes the
            // last match, so another spelling in the surrounding text
            // (`-S.s` for `s`) would rightly win over it.
            prop_assume!(spelling_in(&before, &value).is_none());
            prop_assume!(spelling_in(&after, &value).is_none());
            // Mid-name or at the end.
            let name = if after.is_empty() {
                format!("{before}-{word}")
            } else {
                format!("{before}-{word}.{after}")
            };
            let got = spelling_in(&name, &value);
            prop_assert!(got.is_some(), "{:?} {:?}", name, value);
            prop_assert_eq!(got.unwrap(), word.as_str());
        }

        #[test]
        fn samples_are_nested_and_spread_by_rank(total in 0u64..100_000, k in 1usize..=8) {
            let few = sample_ranks(total, k);
            let many = sample_ranks(total, 8);
            // A short list's samples are among the long list's.
            prop_assert!(few.iter().all(|r| many.contains(r)));
            prop_assert!(few.windows(2).all(|w| w[0] < w[1]));
            prop_assert!(few.iter().all(|r| *r < total.max(1)));
            // All `k` (or `total`) ranks are distinct from seven documents
            // on; below that two points can share a rank (5 of 5 gives 4),
            // and none at all gives the one rank 0.
            if total >= 7 {
                prop_assert_eq!(few.len() as u64, (k as u64).min(total));
            } else {
                prop_assert!(few.len() as u64 <= (k as u64).min(total).max(1));
            }
            // Spread: the middle document always, and from three on,
            // documents in both halves and no two within total/16.
            if total >= 64 {
                prop_assert!(few.contains(&(total / 2)));
                if k >= 3 {
                    prop_assert!(few[0] < total / 2 && *few.last().unwrap() > total / 2);
                    prop_assert!(few.windows(2).all(|w| w[1] - w[0] >= total / 16 - 1), "{:?}", few);
                }
            }
        }

        #[test]
        fn the_choice_ignores_vote_order(
            votes in proptest::collection::vec("[aAbB]{1,3}", 0..20),
            seed in any::<u64>(),
        ) {
            let mut shuffled = votes.clone();
            // A deterministic shuffle from the seed.
            let mut s = seed | 1;
            for i in (1..shuffled.len()).rev() {
                s ^= s << 13;
                s ^= s >> 7;
                s ^= s << 17;
                shuffled.swap(i, (s % (i as u64 + 1)) as usize);
            }
            let a = choose_spelling(votes.iter().map(String::as_str));
            let b = choose_spelling(shuffled.iter().map(String::as_str));
            prop_assert_eq!(a, b);
            if let Some(w) = a {
                let n = |x: &str| votes.iter().filter(|v| *v == x).count();
                // Nothing has more votes, and nothing as many sorts before it.
                for v in &votes {
                    prop_assert!(n(v) < n(w) || (n(v) == n(w) && w <= v.as_str()));
                }
            } else {
                prop_assert!(votes.is_empty());
            }
        }
    }
}

#[test]
fn only_a_re_cased_nfkc_stable_spelling_may_show() {
    assert!(fit_label("RARBG", "rarbg"));
    assert!(fit_label("rarbg", "rarbg"));
    // Only ASCII letters re-case (S1-20): other scripts' capitals, which
    // can read as Latin ones, never show.
    assert!(!fit_label("GRÜPPE", "grüppe"));
    assert!(fit_label("GRüPPE", "grüppe"));
    assert!(!fit_label("ΑΒΓ", "αβγ"));
    assert!(!fit_label("RARВG", "rarвg"));
    assert!(fit_label("RARвG", "rarвg"));
    assert!(!fit_label("ΝTB", "νtb"));
    assert!(fit_label("νTB", "νtb"));
    // The Kelvin sign lower-cases to `k`, the Angstrom sign to `å`; NFKC
    // makes them K and Å, so they never show.
    assert!(!fit_label("\u{212A}ING", "king"));
    assert!(!fit_label("\u{212B}NGSTROM", "ångstrom"));
    // Two chars from one (İ), or another char count.
    assert!(!fit_label("İ", "i\u{307}"));
    assert!(!fit_label("İ", "i"));
    assert!(!fit_label("RARB", "rarbg"));
    assert!(!fit_label("RARBGX", "rarbg"));
    // Compatibility forms: a ligature, a full-width letter.
    assert!(!fit_label("\u{FB01}", "\u{FB01}"));
    assert!(!fit_label("\u{FF21}", "\u{FF41}"));
    assert!(!fit_label("", "a"));
    assert!(fit_label("", ""));
}

#[test]
fn a_cluster_then_a_gap_cant_hand_a_group_to_one_record() {
    // One segment: the group's 40 torrents first, 960 of another group,
    // then one odd spelling (the review's case: doc-id spreading sampled
    // only the record after the gap).
    let mut docs: Vec<TorrentDoc> = (0..40)
        .map(|i| grouped(i, &format!("Old.{i}-RARBG"), "rarbg"))
        .collect();
    docs.extend((40..1000).map(|i| grouped(i, &format!("Filler.{i}-NTB"), "ntb")));
    docs.push(grouped(1000, "New.1000-rArBg", "rarbg"));
    let index = build(&docs, 1);
    let (_, _, f) = run(&index, "", &FacetParams::default());
    assert_eq!(group_value(&f, "rarbg").label.as_deref(), Some("RARBG"));
    let term = tantivy::Term::from_field_text(index.fields().tag, "group:rarbg");
    let got = sample_docs(&index.raw().1.searcher(), &term, 8, &CancelToken::new()).unwrap();
    assert_eq!(got.len(), 8);
    // Several odd ones after the gap: still a minority of the ranks.
    for i in 1001..1006 {
        docs.push(grouped(i, &format!("New.{i}-rArBg"), "rarbg"));
    }
    let index = build(&docs, 1);
    let (_, _, f) = run(&index, "", &FacetParams::default());
    assert_eq!(group_value(&f, "rarbg").label.as_deref(), Some("RARBG"));
}

#[test]
fn long_names_and_values_are_bounded() {
    // A value past the query language's 64 bytes gets no label.
    let long = "A".repeat(80);
    let docs = vec![grouped(0, &format!("X-{long}"), &long)];
    let index = build(&docs, 1);
    let mut limits = BTreeMap::new();
    limits.insert(Facet::Group, MAX_LIMIT);
    let (_, _, f) = run(&index, "", &FacetParams::new(limits, None, false));
    assert_eq!(group_value(&f, &long.to_lowercase()).label, None);
    // A 16 KB name of near-misses, then the word: found, in one pass.
    let value = "a".repeat(63) + "b";
    let name = format!("{}-{}", "A".repeat(16_000), value.to_uppercase());
    assert_eq!(
        spelling_in(&name, &value),
        Some(value.to_uppercase().as_str())
    );
    let near = "A".repeat(16_000);
    assert_eq!(spelling_in(&near, &value), None);
}

/// X-search-key-view: with an allow list (an API key's public sources),
/// the `source` facet lists and counts only those values: any other is
/// in neither `other` nor `distinct`. Without one, every value counts.
#[test]
fn a_source_allow_list_bounds_every_source_count() {
    let docs = corpus(200);
    let index = build(&docs, 2);
    let limited = |limit| {
        let mut p = all_values();
        p.limits.insert(Facet::Source, limit);
        p
    };
    let (_, _, all) = run(&index, "", &limited(1));
    let all = all.term(Facet::Source).unwrap().clone();
    assert_eq!(all.distinct, 2);
    assert_eq!(all.values.len(), 1);
    assert!(all.other > 0, "{all:?}");
    for (allow, want) in [(vec!["dht"], "dht"), (vec!["nyaa", "absent"], "nyaa")] {
        let mut p = limited(1);
        p.sources = Some(allow.iter().map(|s| (*s).to_owned()).collect());
        let (_, _, got) = run(&index, "", &p);
        let got = got.term(Facet::Source).unwrap();
        let listed: Vec<&str> = got.values.iter().map(|v| v.value.as_str()).collect();
        assert_eq!(listed, [want], "{allow:?}");
        assert_eq!((got.distinct, got.other), (1, 0), "{allow:?}");
        assert_eq!(got.values[0].count, source_count(want), "{allow:?}");
    }
    let mut p = limited(1);
    p.sources = Some(Vec::new());
    let (_, _, got) = run(&index, "", &p);
    let got = got.term(Facet::Source).unwrap();
    assert!(got.values.is_empty());
    assert_eq!((got.distinct, got.other), (0, 0));
}

/// How many of [`corpus`]`(200)`'s torrents source `v` found
/// ([`provenance`]).
fn source_count(v: &str) -> u64 {
    match v {
        "dht" => (0..200u64).filter(|i| !i.is_multiple_of(17)).count() as u64,
        _ => (0..200u64).filter(|i| i.is_multiple_of(3)).count() as u64,
    }
}

/// `/facets`' total is the search's (`docs/metrics.md` §7.4), past the
/// 200,000 matches where a count alone only estimates: with the search's
/// lease and without it, under the clauses that hide torrents too.
#[test]
fn the_total_is_the_searchs_with_a_lease_and_without() {
    use crate::cache::{FacetSpec, ResultCache, SearchSpec};
    use crate::testing::{delete, index_with, merge};

    let (index, _) = index_with(270_000, 1);
    merge(&index);
    delete(&index, (1..=270_000).filter(|id| id % 11 == 0));
    let index = Arc::new(index);
    let cancel = CancelToken::new();
    let small = Node::Not {
        of: Box::new(crate::parse("rare").unwrap()),
    };
    for (q, filters) in [("", vec![]), ("common", vec![small])] {
        let node = crate::parse(q).unwrap();
        let query = with_filters(node.clone(), &filters);
        let search = SearchSpec {
            node: &query,
            scope: "",
            sort: crate::Sort::Relevance,
            limit: 50,
            now: NOW,
            utc_offset: 0,
        };
        let sampling = |above| FacetParams {
            policy: Policy {
                sample_above: above,
                ..Policy::default()
            },
            ..FacetParams::default()
        };
        // The lease `/facets` takes by itself only estimates here.
        let alone = Lease::new_at(
            index.clone(),
            &query,
            NOW,
            0,
            crate::Sort::Relevance,
            crate::FirstRead::Count,
            &cancel,
        )
        .unwrap();
        assert!(alone.total().approx, "{q:?}: {:?}", alone.total());
        for (above, sampled) in [(1_000_000, false), (100_000, true)] {
            let params = sampling(above);
            let spec = FacetSpec {
                query: &query,
                node: &node,
                filters: &filters,
                params: &params,
                scope: "",
                sort: crate::Sort::Relevance,
                now: NOW,
                utc_offset: 0,
            };
            let cache = ResultCache::default();
            // Without the search's lease, before any search.
            let (free, _) = cache.facets(&index, &spec, &cancel).unwrap();
            let (page, _) = cache.search(&index, &search, &cancel).unwrap();
            let want = page.lease.total();
            assert!(!want.approx && want.value > 200_000, "{q:?}: {want:?}");
            assert_eq!(free.facets.sample_rate.is_some(), sampled, "{q:?}");
            if sampled {
                // An estimate, and marked as one.
                assert!(free.total.approx, "{q:?}");
                let off = free.total.value.abs_diff(want.value);
                assert!(off * 20 < want.value, "{q:?}: {:?}", free.total);
            } else {
                assert_eq!(free.total, want, "{q:?} without a lease");
            }
            // With it: the search's number, whether the counts were kept
            // from the request above or not, sampled or not.
            for cache in [&cache, &ResultCache::default()] {
                let (on, _) = cache
                    .facets_on(&index, &page.lease, &spec, &cancel)
                    .unwrap();
                assert_eq!(on.total, want, "{q:?} on the lease");
            }
        }
    }
}
