//! Facets (architecture §8 "Results, facets and features", §10.4): term
//! counts per value and histograms over the documents a search returns,
//! a separate request from the results.
//!
//! **Same documents as the search.** Facets run on a [`Lease`]: its
//! snapshot, its compiled query (with the hidden-torrent clause and
//! whatever else the API put in the AST, and the stem-tier decision) and
//! its `now`. The API takes a new lease the way `/search` does, or the
//! one a search's cursor names.
//!
//! **Disjunctive counts.** A facet's counts ignore its own selection, so
//! a user can pick several values: they come from the query with the
//! facet's own clauses removed and every other clause kept. A facet's
//! own clauses ([`Facet::owns`]) are the conjuncts of the top-level
//! `AND` (or the whole query, when it isn't one) built only from that
//! facet's field:
//! - a leaf on the field (`res:1080p`, `ext:mkv,mp4`, `private:no`,
//!   `cat:video` for `category`);
//! - an `OR` or a parenthesised `AND` whose every branch is the field's
//!   own (`res:1080p | res:720p`);
//! - a negation of one (`-res:480p`, `-(res:480p | res:576p)`).
//!
//! A conjunct that mixes fields (`res:1080p | type:movie`) belongs to no
//! facet: it stays in every facet's query, as any other filter does. A
//! clause inside `file:(…)` is about one file, not the torrent's field,
//! and stays too. Values a facet's own clauses name are always listed:
//! as `selected`, or `excluded` under an odd number of negations.
//! Removing nothing (no own clause) means the facet's counts come from
//! the search's own query, which every facet without a selection and
//! every histogram share: one pass over the matches for all of them,
//! plus one per facet with a selection.
//!
//! **Sampling.** A pass over more than [`SAMPLE_ABOVE`] matches (the
//! search's count for the shared pass, the count estimate for a facet's
//! own), or over more than [`BIG_SEGMENT`] when the snapshot has a
//! segment of more than [`BIG_SEGMENT`] documents, visits only the
//! slices `count.rs` samples, 1/16 of each segment above 65,536
//! documents, and scales each segment's counts by its documents over
//! those visited. Its groups say `approx`. The second rule is for time:
//! a pass counts each segment on one thread, so a big merged segment
//! (a live index's merges make one of about 640k at a million torrents)
//! costs what its matches cost, about 130 ns each per pass, not what
//! the matches spread over parallel segments cost.
//! **Error bound:** a count `c` from a sample of 1/16 has a standard
//! deviation of about `sqrt(16 c) = 4 sqrt(c)` when its documents spread
//! over the doc-id space (a binomial count scaled by 16): ±4,000 (0.4%)
//! at a million, ±400 (4%) at 10,000, so a small value's relative error
//! is large while its absolute one stays small. Values packed into a
//! narrow doc-id range (a few days' discoveries) are off by up to one
//! stratum per edge, as `count.rs` documents for counts. Tested against
//! six standard deviations on a synthetic set.
//!
//! **The total** is the search's own. On a search's lease it's what that
//! search counted: exact, since its page met every match (`/search` then
//! takes off the rows its page had to leave out). Facets that
//! take their own lease only count for it (`count.rs`), and that may
//! estimate; a shared pass that isn't sampled then gives the exact number
//! (`Facets::total`). No pass is added for it.
//!
//! **Histograms** count the search's own matches (no disjunction), so
//! their bins plus `missing` sum to the result count. Edges are explicit:
//! size in bytes on fixed powers of two, discovered in UTC seconds on
//! bins chosen from the range, years as `[year, year + 1)`.
//!
//! The result is a pure function of (snapshot, AST, parameters), so the
//! result cache (B5c) can keep it.

use std::collections::{BTreeMap, HashMap};
use std::ops::{Bound, Range};

use tantivy::columnar::{Column, StrColumn};
use tantivy::{DocId, SegmentReader, TERMINATED};

use crate::cancel::CancelToken;
use crate::count::{self, Matcher, SAMPLE_ABOVE as SEGMENT_SAMPLE_ABOVE, Total};
use crate::index::{Compiled, Result};
use crate::lease::Lease;
use crate::query::{Network, Node, ShareBy, TagKey, Verified};

/// Above this many matches, a pass is computed on a sample (§8).
pub const SAMPLE_ABOVE: usize = 1_000_000;
/// And above this many when a segment holds more than this many
/// documents: an exact pass over one such segment would be all on one
/// thread (§3's 100 ms; see the module docs).
pub const BIG_SEGMENT: usize = 300_000;
/// Values listed per facet unless the request asks for more.
pub const DEFAULT_LIMIT: usize = 8;
/// The most values a request may ask for per facet.
pub const MAX_LIMIT: usize = 100;
/// Seeders and trackers-reporting buckets (§10.4: ≥ 1 / ≥ 5 / ≥ 50 and
/// never scraped). Off until M4's swarm fields are in the index; until
/// then they're `unavailable`, never zeros.
pub const SWARM_BUCKETS: bool = false;
/// The bucket thresholds, once [`SWARM_BUCKETS`] is on.
pub const SWARM_THRESHOLDS: [u64; 3] = [1, 5, 50];

/// A term facet: a field whose values are counted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Facet {
    /// The media category (`ContentType`, §6).
    Type,
    Ext,
    /// File categories present: a torrent with any `video` file counts
    /// for `video` (`cat:video` selects it).
    Category,
    Res,
    Lang,
    Group,
    Codec,
    Audio,
    Hdr,
    /// Structural presence: `nfo`, `subs`, `cue`, `sample`, `sfv`.
    Has,
    /// Adult subtypes (§20.9), counted only over torrents whose class is
    /// Adult: an `adult:<kind>` tag can outlive a Not-adult correction.
    /// Not served while Adult is hidden ([`FacetParams::hide_adult`]),
    /// and listed only when there's a value to list.
    Adult,
    Private,
    V2,
    Ambiguous,
    Imported,
    Backfill,
    /// The network tier (§18.6): `bt`, `bt-i2p`, …; one per document.
    Network,
    /// The sources that found it, by plugin id (several per document).
    Source,
    /// `yes` (verified metadata) or `no` (claims only), one per document.
    Verified,
}

/// Where a facet's values are in the index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Source {
    /// `key:value` terms of the `tag` column.
    Tag(TagKey),
    /// The `ext` column.
    Ext,
    /// One term of the `flag` column, as `yes`/`no`.
    Flag(&'static str),
    /// `cat:<category>` terms of the `tag` column, one per file
    /// category the torrent has (`doc.rs`): read in the same pass as the
    /// tags, where ten share columns per document would double its cost.
    Category,
    /// A v6 provenance column (SRC-3). `default` is the value a document
    /// indexed before SRC-3 has without carrying it (`verified:yes`,
    /// `network:bt`; see `compile.rs`'s `provenance`): it's counted as
    /// the documents without another value, so a partly backfilled
    /// index counts it right. `None` for `source`, which counts only
    /// documents that carry it.
    Prov {
        field: &'static str,
        default: Option<&'static str>,
    },
}

impl Facet {
    /// Every facet, in §10.4's decision order: the default groups, then
    /// "More filters".
    pub const ALL: [Facet; 19] = [
        Facet::Type,
        Facet::Ext,
        Facet::Res,
        Facet::Category,
        Facet::Lang,
        Facet::Group,
        Facet::Codec,
        Facet::Audio,
        Facet::Hdr,
        Facet::Private,
        Facet::V2,
        Facet::Has,
        Facet::Ambiguous,
        Facet::Imported,
        Facet::Backfill,
        Facet::Network,
        Facet::Source,
        Facet::Verified,
        Facet::Adult,
    ];

    /// The name in the API (and the query language's field, but for
    /// `category`, which is `cat:`).
    pub fn name(self) -> &'static str {
        match self.source() {
            Source::Tag(k) => k.as_str(),
            Source::Ext => "ext",
            Source::Flag(f) => f,
            Source::Category => "category",
            Source::Prov { field, .. } => field,
        }
    }

    pub fn from_name(name: &str) -> Option<Facet> {
        Facet::ALL.into_iter().find(|f| f.name() == name)
    }

    fn source(self) -> Source {
        match self {
            Facet::Type => Source::Tag(TagKey::Type),
            Facet::Ext => Source::Ext,
            Facet::Category => Source::Category,
            Facet::Res => Source::Tag(TagKey::Res),
            Facet::Lang => Source::Tag(TagKey::Lang),
            Facet::Group => Source::Tag(TagKey::Group),
            Facet::Codec => Source::Tag(TagKey::Codec),
            Facet::Audio => Source::Tag(TagKey::Audio),
            Facet::Hdr => Source::Tag(TagKey::Hdr),
            Facet::Has => Source::Tag(TagKey::Has),
            Facet::Adult => Source::Tag(TagKey::Adult),
            Facet::Private => Source::Flag("private"),
            Facet::V2 => Source::Flag("v2"),
            Facet::Ambiguous => Source::Flag("ambiguous"),
            Facet::Imported => Source::Flag("imported"),
            Facet::Backfill => Source::Flag("backfill"),
            Facet::Network => Source::Prov {
                field: "network",
                default: Some(Network::Bt.as_str()),
            },
            Facet::Source => Source::Prov {
                field: "source",
                default: None,
            },
            Facet::Verified => Source::Prov {
                field: "verified",
                default: Some(Verified::Yes.as_str()),
            },
        }
    }

    /// The index fields the facet reads (for an older index that lacks
    /// them, `SearchIndex::missing_fields`).
    fn index_fields(self) -> Vec<String> {
        match self.source() {
            Source::Tag(_) => vec!["tag".into()],
            Source::Ext => vec!["ext".into()],
            Source::Flag(_) => vec!["flag".into()],
            // The `cat:` terms arrived with schema v5, as `release_year`
            // did: an older index lacks that field, and the terms too.
            Source::Category => vec!["tag".into(), "release_year".into()],
            Source::Prov { field, .. } => vec![field.into()],
        }
    }

    /// Whether `node` is one of this facet's own clauses (module docs):
    /// a leaf on its field, or `AND`/`OR`/`NOT` made only of them.
    pub fn owns(self, node: &Node) -> bool {
        match node {
            Node::And { of } | Node::Or { of } => !of.is_empty() && of.iter().all(|n| self.owns(n)),
            Node::Not { of } => self.owns(of),
            leaf => self.leaf_values(leaf).is_some(),
        }
    }

    /// The values a leaf on this facet's field names, and whether the leaf
    /// excludes them; `None` for any other node. A category share is the
    /// facet's only as "has some" (`cat:video`, 1–100%), which is what
    /// the facet counts, or "has none" (`cat:video=0`); any other range
    /// (`cat:video>=80%`, `cat:video<50`) is a filter like any other.
    fn leaf_values(self, node: &Node) -> Option<(Vec<String>, bool)> {
        match (self.source(), node) {
            (Source::Tag(k), Node::Tag { key, any }) if *key == k => Some((any.clone(), false)),
            (Source::Ext, Node::Ext { any }) => Some((any.clone(), false)),
            (Source::Flag(f), Node::Flag { name, value }) if name == f => {
                Some((vec![yes_no(*value).to_owned()], false))
            }
            (
                Source::Prov {
                    field: "verified", ..
                },
                Node::Verified { any },
            ) => Some((any.iter().map(|v| v.as_str().to_owned()).collect(), false)),
            (
                Source::Prov {
                    field: "network", ..
                },
                Node::Network { any },
            ) => Some((any.iter().map(|v| v.as_str().to_owned()).collect(), false)),
            (
                Source::Prov {
                    field: "source", ..
                },
                Node::Source { any },
            ) => Some((any.clone(), false)),
            (
                Source::Category,
                Node::Share {
                    by: ShareBy::Count,
                    cat,
                    lo,
                    hi,
                },
            ) => match (lo, hi) {
                (1, 100) => Some((vec![cat.clone()], false)),
                (0, 0) => Some((vec![cat.clone()], true)),
                _ => None,
            },
            _ => None,
        }
    }

    /// The values this facet's own clauses in `node` name, with whether
    /// each is negated.
    fn selection(self, node: &Node) -> Vec<(String, bool)> {
        let mut out = Vec::new();
        for c in conjuncts(node).into_iter().filter(|c| self.owns(c)) {
            self.collect(c, false, &mut out);
        }
        out
    }

    fn collect(self, node: &Node, negated: bool, out: &mut Vec<(String, bool)>) {
        match node {
            Node::And { of } | Node::Or { of } => {
                of.iter().for_each(|n| self.collect(n, negated, out));
            }
            Node::Not { of } => self.collect(of, !negated, out),
            leaf => {
                let Some((values, excludes)) = self.leaf_values(leaf) else {
                    return;
                };
                let negated = negated != excludes;
                for v in values {
                    if !out.iter().any(|(w, n)| *w == v && *n == negated) {
                        out.push((v, negated));
                    }
                }
            }
        }
    }
}

fn yes_no(v: bool) -> &'static str {
    if v { "yes" } else { "no" }
}

/// The top-level conjuncts of a query: an `AND`'s children, or the
/// query itself.
fn conjuncts(node: &Node) -> Vec<&Node> {
    match node {
        Node::And { of } => of.iter().collect(),
        n => vec![n],
    }
}

/// `node` without `facet`'s own clauses (everything when nothing else is
/// left), or `None` when it has none.
pub fn without_facet(node: &Node, facet: Facet) -> Option<Node> {
    let all = conjuncts(node);
    let kept: Vec<Node> = all
        .iter()
        .filter(|c| !facet.owns(c))
        .map(|c| (*c).clone())
        .collect();
    if kept.len() == all.len() {
        return None;
    }
    Some(match kept.len() {
        0 => Node::All,
        1 if !matches!(node, Node::And { .. }) => kept.into_iter().next().expect("one"),
        _ => Node::And { of: kept },
    })
}

/// The torrents whose class is Adult, which the `adult` facet counts
/// within.
fn adult_class() -> Node {
    Node::Tag {
        key: TagKey::Type,
        any: vec!["adult".to_owned()],
    }
}

/// `node` ANDed with `filters`: the query a search of the user's `node`
/// under the server's always-on `filters` runs, and the one its lease
/// must be taken for (see [`facets`]). The API's `BaseQuery` builds its
/// query with this too.
pub fn with_filters(node: Node, filters: &[Node]) -> Node {
    filters
        .iter()
        .cloned()
        .fold(node, |node, clause| match node {
            Node::All => clause,
            Node::And { mut of } => {
                of.push(clause);
                Node::And { of }
            }
            other => Node::And {
                of: vec![other, clause],
            },
        })
}

/// A histogram.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Histo {
    /// Bytes, on powers of two from 1 MiB to 1 TiB, plus under and over.
    Size,
    /// UTC seconds, in hour, day, week or month bins chosen from the
    /// range of the matches.
    Discovered,
    /// The release's first year, one bin per year.
    Year,
}

impl Histo {
    pub const ALL: [Histo; 3] = [Histo::Size, Histo::Discovered, Histo::Year];

    pub fn name(self) -> &'static str {
        match self {
            Histo::Size => "size",
            Histo::Discovered => "discovered",
            Histo::Year => "year",
        }
    }

    fn index_field(self) -> &'static str {
        match self {
            Histo::Size => "size",
            Histo::Discovered => "discovered",
            Histo::Year => "release_year",
        }
    }
}

/// What a histogram's bin edges measure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unit {
    Bytes,
    Hour,
    Day,
    /// Seven UTC days from a Thursday 00:00 (Unix epoch weeks, as
    /// `docs/metrics.md` §7.2's swarm history).
    Week,
    /// A calendar month in UTC.
    Month,
    Year,
}

impl Unit {
    pub fn as_str(self) -> &'static str {
        match self {
            Unit::Bytes => "bytes",
            Unit::Hour => "hour",
            Unit::Day => "day",
            Unit::Week => "week",
            Unit::Month => "month",
            Unit::Year => "year",
        }
    }
}

/// What to compute beyond the defaults.
#[derive(Debug, Clone, Default)]
pub struct FacetParams {
    /// Values listed per facet: [`DEFAULT_LIMIT`] unless set here, at
    /// most [`MAX_LIMIT`].
    pub limits: BTreeMap<Facet, usize>,
    /// When the crawler first ran (the store's `first_run_at`):
    /// discovered bins that end by then are marked `backfill` (§10.4).
    pub first_run: Option<i64>,
    /// Adult is hidden ("Show adult content" off, §20.9): the `adult`
    /// facet isn't served. The filters that hide the torrents themselves
    /// are the caller's (see [`facets`]).
    pub hide_adult: bool,
    /// The `source` values counted: every one when `None`; otherwise only
    /// these (an API key's public sources, §18.7). Any other value is
    /// neither listed nor counted in `other` or `distinct`.
    pub sources: Option<Vec<String>>,
    pub(crate) policy: Policy,
}

impl FacetParams {
    pub fn new(
        limits: BTreeMap<Facet, usize>,
        first_run: Option<i64>,
        hide_adult: bool,
    ) -> FacetParams {
        FacetParams {
            limits,
            first_run,
            hide_adult,
            sources: None,
            policy: Policy::default(),
        }
    }
}

/// When passes are sampled; tests lower the thresholds.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Policy {
    /// Matches above which a pass is sampled.
    pub sample_above: usize,
    /// Matches above which a pass is sampled when the largest segment
    /// holds more than this many documents.
    pub big_segment: usize,
    /// Segments up to this size are visited whole even then.
    pub segment_sample_above: u32,
}

impl Default for Policy {
    fn default() -> Self {
        Policy {
            sample_above: SAMPLE_ABOVE,
            big_segment: BIG_SEGMENT,
            segment_sample_above: SEGMENT_SAMPLE_ABOVE,
        }
    }
}

impl Policy {
    /// Whether a pass over `matches` in a snapshot whose largest segment
    /// holds `largest` documents is sampled.
    fn samples(self, matches: usize, largest: usize) -> bool {
        matches > self.sample_above || (largest > self.big_segment && matches > self.big_segment)
    }
}

/// The facets of one search.
#[derive(Debug, Clone, PartialEq)]
pub struct Facets {
    /// Every facet in [`Facet::ALL`] order, but those `unavailable` (and
    /// `adult` with nothing to list).
    pub terms: Vec<(Facet, TermCounts)>,
    pub histograms: Vec<(Histo, Histogram)>,
    /// The share of the documents a sampled pass visited; `None` when
    /// nothing was sampled. One value for the whole response: every
    /// sampled pass visits the same slices of the same segments, so they
    /// share it (each group says whether it was sampled).
    pub sample_rate: Option<f64>,
    /// Facets and histograms the index can't serve: fields an older
    /// index lacks while it's rebuilt, and the swarm buckets until M4.
    pub unavailable: Vec<String>,
    /// Matches the shared pass counted (scaled when sampled).
    pub matches: u64,
    /// The shared pass was sampled, so `matches` is an estimate.
    /// Otherwise it visited every match, and `matches` is their number.
    pub matches_approx: bool,
    /// A `/…/` clause of the shared pass stopped at the search's regex
    /// budget (RX-1): `matches` and the histograms are what was verified
    /// in time. Each facet says so for its own pass
    /// ([`TermCounts::stopped`]).
    pub stopped: bool,
}

impl Facets {
    pub fn term(&self, f: Facet) -> Option<&TermCounts> {
        self.terms.iter().find(|(g, _)| *g == f).map(|(_, t)| t)
    }

    pub fn histogram(&self, h: Histo) -> Option<&Histogram> {
        self.histograms
            .iter()
            .find(|(g, _)| *g == h)
            .map(|(_, t)| t)
    }

    /// The search's total, for facets counted without a search's lease:
    /// `counted` (their own lease's count) when it's exact, else the
    /// number of matches the shared pass met when it visited them all, as
    /// a search's page does. Only a sampled pass leaves the estimate.
    pub(crate) fn total(&self, counted: Total) -> Total {
        if !counted.approx || self.matches_approx {
            return counted;
        }
        Total {
            value: usize::try_from(self.matches).unwrap_or(usize::MAX),
            approx: false,
        }
    }

    /// Whether any group was computed on a sample.
    pub fn sampled(&self) -> bool {
        self.sample_rate.is_some()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct TermCounts {
    /// The top values by count (ties by value), then any selected or
    /// excluded value outside them.
    pub values: Vec<ValueCount>,
    /// The counts of the values not listed, summed.
    pub other: u64,
    /// Distinct values with a count, listed or not.
    pub distinct: u64,
    /// Computed on a sample.
    pub approx: bool,
    /// The facet's field is still being backfilled (the population
    /// contract): documents it hasn't reached count under no value, so
    /// the counts are low (`source`), or under the value they had before
    /// (`verified`, whose `yes` counts high and `imported` low). Only
    /// those two can be partial.
    pub partial: bool,
    /// A `/…/` clause of the query its pass ran stopped at the search's
    /// regex budget (RX-1): the counts are what was verified in time. Not
    /// `partial`, which means a backfill.
    pub stopped: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValueCount {
    pub value: String,
    pub count: u64,
    /// The query selects it.
    pub selected: bool,
    /// The query excludes it (`-res:480p`).
    pub excluded: bool,
    /// How to show it, when that differs from `value` (only `group`:
    /// the most common spelling in the stored names, [`group_labels`]).
    /// `value` stays what a query matches on and a click sends.
    pub label: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Histogram {
    pub unit: Unit,
    /// In order; empty bins are present with count 0.
    pub bins: Vec<Bin>,
    /// Matches without a value (no year parsed).
    pub missing: u64,
    pub approx: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bin {
    /// Inclusive.
    pub lo: i64,
    /// Exclusive; `None` for the open top bin.
    pub hi: Option<i64>,
    pub count: u64,
    /// Ends before the crawler's first run: discovered dates there are
    /// "when we first saw it" during the backfill (§10.4).
    pub backfill: bool,
}

/// The facets of the search `lease` holds. The lease must have been taken
/// for [`with_filters`]`(node, filters)`: the user's query `node` ANDed
/// with `filters`, clauses the server always applies (Adult visibility,
/// §20.9); one taken for anything else is a caller's bug (asserted in
/// debug builds; release builds count `with_filters(node, filters)`
/// rather than the lease's query). Disjunction removes a facet's own
/// clauses from `node` only; `filters` are ANDed onto every pass as they
/// are, so a facet never counts what they hide (`-type:adult` is not the
/// `type` facet's selection).
pub fn facets(
    lease: &Lease,
    node: &Node,
    filters: &[Node],
    params: &FacetParams,
    cancel: &CancelToken,
) -> Result<Facets> {
    cancel.check()?;
    // Variants verify under what's left of the search's regex budget.
    let scoped = lease.regex_token(cancel);
    let cancel = &scoped;
    let index = lease.index();
    let missing = index.missing_fields();
    let lacks = |names: &[String]| names.iter().any(|n| missing.contains(n));
    let mut unavailable: Vec<String> = Vec::new();
    let mut served: Vec<Facet> = Vec::new();
    for f in Facet::ALL {
        if lacks(&f.index_fields()) {
            unavailable.push(f.name().into());
        } else if !(f == Facet::Adult && params.hide_adult) {
            served.push(f);
        }
    }
    let mut histos: Vec<Histo> = Vec::new();
    for h in Histo::ALL {
        if lacks(&[h.index_field().to_owned()]) {
            unavailable.push(h.name().into());
        } else {
            histos.push(h);
        }
    }
    if !SWARM_BUCKETS {
        unavailable.extend(["seeders".into(), "trackers".into()]);
    }

    // Facets with their own clauses get a pass of their own, and so does
    // `adult`, which counts within the Adult class.
    let (own, shared): (Vec<Facet>, Vec<Facet>) = served
        .into_iter()
        .partition(|f| *f == Facet::Adult || conjuncts(node).iter().any(|c| f.owns(c)));
    let searcher = lease.searcher();
    // The lease's file-clause sets go with this pass (X-search-load-10m).
    let _pass = lease.compiled().pass();
    let policy = params.policy;
    // The values outside the Verified facet's selection, when the shared
    // pass can count the rest (see `rest` below).
    let rest = verified_rest(node).filter(|_| own.contains(&Facet::Verified));
    let mut counted = shared.clone();
    if rest.is_some() {
        counted.push(Facet::Verified);
    }
    let base = Want {
        facets: counted,
        histos,
        now: lease.now(),
    };
    let largest = searcher
        .segment_readers()
        .iter()
        .map(|r| r.max_doc() as usize)
        .max()
        .unwrap_or(0);
    let full = with_filters(node.clone(), filters);
    debug_assert_eq!(lease.node(), &full, "a lease for another query");
    let rebuilt;
    let (shared_query, base_sampled) = if lease.node() == &full {
        (
            lease.compiled(),
            policy.samples(lease.total().value, largest),
        )
    } else {
        rebuilt = index.compile_on_lease(lease, &full, lease.stemmed(), cancel)?;
        crate::regex_verify::seal(rebuilt.query.as_ref(), searcher, cancel)?;
        let estimate =
            count::estimate_with(searcher, &rebuilt, cancel, policy.segment_sample_above)?;
        (&rebuilt, policy.samples(estimate.value, largest))
    };
    let mut sample_rate = None;
    let shared_tally = pass(shared_query, searcher, &base, base_sampled, policy, cancel)?;
    if shared_tally.sampled {
        sample_rate = Some(shared_tally.rate);
    }
    // The shared pass's Verified counts, if it took them, are for the
    // facet's own tally only.
    let mut tallies: Vec<(Vec<Facet>, Tally)> = vec![(shared, shared_tally)];
    // Per tally: a `/…/` clause of its query stopped (RX-1).
    let mut stopped = vec![crate::regex_verify::stopped(shared_query)];
    for f in own {
        let mut variant = without_facet(node, f).unwrap_or_else(|| node.clone());
        // `rest`: one `verified:` clause that takes `yes`, such as the
        // `verified:yes,imported` every search adds (§18.6: unverified
        // items are hidden unless asked for). Its own values are counted
        // by the shared pass, so only the values it leaves out need a
        // pass of their own: for the default that's `no`, a few, where a
        // full pass would visit every match again on every request.
        let only_rest = f == Facet::Verified && rest.is_some();
        if let (true, Some(any)) = (only_rest, &rest) {
            variant = with_filters(variant, &[Node::Verified { any: any.clone() }]);
        }
        if f == Facet::Adult {
            variant = with_filters(variant, &[adult_class()]);
        }
        let variant = with_filters(variant, filters);
        // Its `/…/` clauses are the lease's own, already verified: no
        // verify and no budget again, and counts that agree with the
        // search's (RX-1).
        let compiled = index.compile_on_lease(lease, &variant, lease.stemmed(), cancel)?;
        // A clause the lease doesn't have (none, today: variants only drop
        // facet clauses) verifies under what's left of its budget.
        crate::regex_verify::seal(compiled.query.as_ref(), searcher, cancel)?;
        let estimate =
            count::estimate_with(searcher, &compiled, cancel, policy.segment_sample_above)?;
        let want = Want {
            facets: vec![f],
            histos: Vec::new(),
            now: lease.now(),
        };
        let t = pass(
            &compiled,
            searcher,
            &want,
            policy.samples(estimate.value, largest),
            policy,
            cancel,
        )?;
        if t.sampled {
            sample_rate = Some(t.rate);
        }
        let t = if only_rest {
            // The variant's matches hold only the values left out and the
            // shared pass's only the selected ones, each counted as terms
            // (`yes`, the default, as the rest): the facet's documents
            // are both.
            let shared = &tallies[0].1;
            let mut terms = t.terms;
            for (k, c) in shared.terms.iter().filter(|((g, _), _)| *g == f) {
                *terms.entry(k.clone()).or_default() += c;
            }
            Tally {
                docs: shared.docs + t.docs,
                sampled: shared.sampled || t.sampled,
                terms,
                ..t
            }
        } else {
            t
        };
        stopped.push(crate::regex_verify::stopped(&compiled) || (only_rest && stopped[0]));
        tallies.push((vec![f], t));
    }

    let mut terms = Vec::new();
    for f in Facet::ALL {
        let Some(at) = tallies.iter().position(|(fs, _)| fs.contains(&f)) else {
            continue;
        };
        let t = &tallies[at].1;
        let limit = params
            .limits
            .get(&f)
            .copied()
            .unwrap_or(DEFAULT_LIMIT)
            .clamp(1, MAX_LIMIT);
        let allowed = (f == Facet::Source)
            .then_some(params.sources.as_deref())
            .flatten();
        let mut counts = top(f, t, &f.selection(node), limit, allowed);
        if f == Facet::Adult && counts.values.is_empty() {
            continue;
        }
        if f == Facet::Group {
            group_labels(searcher, index.fields(), &mut counts.values, cancel)?;
        }
        // `source` has no complement (`compile.rs`'s `provenance`): while
        // it's backfilled, documents the walk hasn't reached aren't
        // counted under any source. `verified` while its generation-2
        // walk runs: a document not reached yet says `yes` even for an
        // import, so `yes` counts high and `imported` low
        // (X-import-verified-no).
        if let Source::Prov {
            field,
            default: None,
        }
        | Source::Prov {
            field: field @ "verified",
            ..
        } = f.source()
        {
            counts.partial = !index.availability_in(field, lease).complete();
        }
        counts.stopped = stopped[at];
        terms.push((f, counts));
    }
    let shared_tally = &tallies[0].1;
    let histograms = base
        .histos
        .iter()
        .map(|h| (*h, histogram(*h, shared_tally, params.first_run)))
        .collect();
    Ok(Facets {
        terms,
        histograms,
        sample_rate,
        unavailable,
        matches: shared_tally.docs.round() as u64,
        matches_approx: shared_tally.sampled,
        stopped: stopped[0],
    })
}

/// What one pass counts.
#[derive(Debug, Clone)]
struct Want {
    facets: Vec<Facet>,
    histos: Vec<Histo>,
    /// The lease's `now`, which the dense hour counts end at.
    now: i64,
}

impl Want {
    fn tags(&self) -> Vec<TagKey> {
        self.facets
            .iter()
            .filter_map(|f| match f.source() {
                Source::Tag(k) => Some(k),
                _ => None,
            })
            .collect()
    }

    fn flags(&self) -> Vec<(Facet, &'static str)> {
        self.facets
            .iter()
            .filter_map(|f| match f.source() {
                Source::Flag(n) => Some((*f, n)),
                _ => None,
            })
            .collect()
    }

    fn has(&self, f: Facet) -> bool {
        self.facets.contains(&f)
    }

    fn histo(&self, h: Histo) -> bool {
        self.histos.contains(&h)
    }
}

/// One pass's counts over every segment, scaled to the whole segment
/// where it was sampled.
#[derive(Debug, Default)]
struct Tally {
    docs: f64,
    /// Term facet values (flags as `yes`; `no` is the rest).
    terms: HashMap<(Facet, String), f64>,
    size: [f64; SIZE_BINS],
    /// By UTC hour.
    hours: HashMap<i64, f64>,
    years: HashMap<u64, f64>,
    /// Matches with a year.
    with_year: f64,
    sampled: bool,
    /// Documents visited over documents in the segments.
    rate: f64,
}

/// The `tag` key of the file-category terms (`doc.rs`); not a query
/// field (`cat:` is the share range).
pub(crate) const CATEGORY_TAG: &str = "cat";

/// Size bins: under 1 MiB, the 20 powers of two from 1 MiB to 1 TiB,
/// and 1 TiB or more.
const SIZE_BINS: usize = 22;
const SIZE_FROM_LOG2: u32 = 20;

fn size_bin(bytes: u64) -> usize {
    if bytes < 1 << SIZE_FROM_LOG2 {
        return 0;
    }
    let log2 = 63 - bytes.leading_zeros();
    ((log2 - SIZE_FROM_LOG2 + 1) as usize).min(SIZE_BINS - 1)
}

fn pass(
    compiled: &Compiled,
    searcher: &tantivy::Searcher,
    want: &Want,
    sample: bool,
    policy: Policy,
    cancel: &CancelToken,
) -> Result<Tally> {
    let parts = count::per_segment(searcher, compiled, cancel, |weight, reader| {
        let sample_above = if sample {
            policy.segment_sample_above
        } else {
            u32::MAX
        };
        segment(weight, reader, compiled, want, sample_above, cancel)
    })?;
    let mut total = Tally::default();
    let (mut visited, mut docs) = (0u64, 0u64);
    for (t, seen, max) in parts {
        visited += seen;
        docs += max;
        total.sampled |= t.sampled;
        total.docs += t.docs;
        for (k, v) in t.terms {
            *total.terms.entry(k).or_default() += v;
        }
        for (a, b) in total.size.iter_mut().zip(t.size) {
            *a += b;
        }
        for (k, v) in t.hours {
            *total.hours.entry(k).or_default() += v;
        }
        for (k, v) in t.years {
            *total.years.entry(k).or_default() += v;
        }
        total.with_year += t.with_year;
    }
    total.rate = if docs == 0 {
        1.0
    } else {
        visited as f64 / docs as f64
    };
    Ok(total)
}

/// One segment's columns for a pass.
struct Columns {
    tag: Option<StrColumn>,
    ext: Option<StrColumn>,
    flag: Option<StrColumn>,
    /// The provenance facets' columns, in [`PROV`] order.
    prov: [Option<StrColumn>; 3],
    size: Option<Column<u64>>,
    discovered: Option<Column<i64>>,
    year: Option<Column<u64>>,
}

impl Columns {
    fn open(reader: &SegmentReader, want: &Want) -> tantivy::Result<Columns> {
        let fast = reader.fast_fields();
        let str_col = |name: &str, on: bool| if on { fast.str(name) } else { Ok(None) };
        Ok(Columns {
            tag: str_col("tag", !want.tags().is_empty() || want.has(Facet::Category))?,
            ext: str_col("ext", want.has(Facet::Ext))?,
            flag: str_col("flag", !want.flags().is_empty())?,
            prov: [
                str_col(PROV[0].name(), want.has(PROV[0]))?,
                str_col(PROV[1].name(), want.has(PROV[1]))?,
                str_col(PROV[2].name(), want.has(PROV[2]))?,
            ],
            size: if want.histo(Histo::Size) {
                fast.column_opt("size")?
            } else {
                None
            },
            discovered: if want.histo(Histo::Discovered) {
                fast.column_opt("discovered")?
            } else {
                None
            },
            year: if want.histo(Histo::Year) {
                fast.column_opt("release_year")?
            } else {
                None
            },
        })
    }
}

/// The facets on a provenance column, in [`Columns::prov`]'s order.
const PROV: [Facet; 3] = [Facet::Network, Facet::Source, Facet::Verified];

/// Raw counts in one segment.
struct Counts {
    docs: u64,
    tag: Vec<u32>,
    ext: Vec<u32>,
    flag: Vec<u32>,
    prov: [Vec<u32>; 3],
    size: [u64; SIZE_BINS],
    hours: Hours,
    years: HashMap<u64, u64>,
    with_year: u64,
}

/// Counts by UTC hour: dense over the segment's hours, but at most
/// [`DENSE_HOURS`] of them ending a day past `now`, and by hash outside
/// that. A stray date (a source's `created_at` of 0, a year 9999) then
/// costs a hash entry, not a vector spanning decades.
struct Hours {
    base: i64,
    dense: Vec<u32>,
    sparse: HashMap<i64, u64>,
}

/// About 7.5 years of hours: 256 KiB of counts per segment and pass.
const DENSE_HOURS: i64 = 1 << 16;

impl Hours {
    fn for_column(col: Option<&Column<i64>>, now: i64) -> Hours {
        let mut h = Hours {
            base: 0,
            dense: Vec::new(),
            sparse: HashMap::new(),
        };
        if let Some(col) = col {
            let hi = hour(col.max_value()).min(hour(now) + 24);
            let lo = hour(col.min_value()).max(hi - DENSE_HOURS + 1);
            if let Ok(len) = usize::try_from(hi - lo + 1) {
                h.base = lo;
                h.dense = vec![0; len];
            }
        }
        h
    }

    fn add(&mut self, h: i64) {
        let slot = h
            .checked_sub(self.base)
            .and_then(|i| usize::try_from(i).ok())
            .and_then(|i| self.dense.get_mut(i));
        match slot {
            Some(c) => *c += 1,
            None => *self.sparse.entry(h).or_default() += 1,
        }
    }

    fn into_counts(self) -> impl Iterator<Item = (i64, u64)> {
        let base = self.base;
        self.dense
            .into_iter()
            .enumerate()
            .filter(|(_, c)| *c > 0)
            .map(move |(i, c)| (base + i as i64, u64::from(c)))
            .chain(self.sparse)
    }
}

fn hour(t: i64) -> i64 {
    t.div_euclid(3600)
}

impl Counts {
    fn new(cols: &Columns, now: i64) -> Counts {
        let terms = |c: &Option<StrColumn>| vec![0; c.as_ref().map_or(0, |c| c.num_terms())];
        Counts {
            docs: 0,
            tag: terms(&cols.tag),
            ext: terms(&cols.ext),
            flag: terms(&cols.flag),
            prov: [
                terms(&cols.prov[0]),
                terms(&cols.prov[1]),
                terms(&cols.prov[2]),
            ],
            size: [0; SIZE_BINS],
            hours: Hours::for_column(cols.discovered.as_ref(), now),
            years: HashMap::new(),
            with_year: 0,
        }
    }

    fn add(
        &mut self,
        cols: &Columns,
        docs: &[DocId],
        buf: &mut Vec<Option<u64>>,
        times: &mut Vec<Option<i64>>,
    ) {
        self.docs += docs.len() as u64;
        let [p0, p1, p2] = &mut self.prov;
        for (col, counts) in [
            (&cols.tag, &mut self.tag),
            (&cols.ext, &mut self.ext),
            (&cols.flag, &mut self.flag),
            (&cols.prov[0], p0),
            (&cols.prov[1], p1),
            (&cols.prov[2], p2),
        ] {
            if let Some(col) = col {
                for &d in docs {
                    for ord in col.term_ords(d) {
                        counts[ord as usize] += 1;
                    }
                }
            }
        }
        buf.resize(docs.len(), None);
        if let Some(col) = &cols.size {
            col.first_vals(docs, buf);
            for v in buf.iter().flatten() {
                self.size[size_bin(*v)] += 1;
            }
        }
        if let Some(col) = &cols.discovered {
            times.resize(docs.len(), None);
            col.first_vals(docs, times);
            for t in times.iter().flatten() {
                self.hours.add(hour(*t));
            }
        }
        if let Some(col) = &cols.year {
            col.first_vals(docs, buf);
            for y in buf.iter().flatten() {
                *self.years.entry(*y).or_default() += 1;
                self.with_year += 1;
            }
        }
    }

    /// Into a [`Tally`], each count scaled by `scale`.
    fn harvest(self, cols: &Columns, want: &Want, scale: f64) -> std::io::Result<Tally> {
        let mut t = Tally {
            docs: self.docs as f64 * scale,
            ..Tally::default()
        };
        let mut put = |f: Facet, value: &str, c: u64| {
            *t.terms.entry((f, value.to_owned())).or_default() += c as f64 * scale;
        };
        if let Some(col) = &cols.tag {
            let mut keys: Vec<(Facet, String)> = want
                .tags()
                .into_iter()
                .map(|key| {
                    let f = Facet::ALL
                        .into_iter()
                        .find(|f| f.source() == Source::Tag(key))
                        .expect("a facet per key");
                    (f, format!("{}:", key.as_str()))
                })
                .collect();
            if want.has(Facet::Category) {
                keys.push((Facet::Category, format!("{CATEGORY_TAG}:")));
            }
            for (f, prefix) in keys {
                let range = prefix_range(col, &prefix)?;
                terms(col, &self.tag, range, |term, c| {
                    put(f, term.strip_prefix(&prefix).unwrap_or(term), c)
                })?;
            }
        }
        if let Some(col) = &cols.ext {
            terms(col, &self.ext, 0..col.num_terms() as u64, |term, c| {
                put(Facet::Ext, term, c)
            })?;
        }
        if let Some(col) = &cols.flag {
            let flags = want.flags();
            terms(col, &self.flag, 0..col.num_terms() as u64, |term, c| {
                if let Some((f, _)) = flags.iter().find(|(_, n)| *n == term) {
                    put(*f, "yes", c);
                }
            })?;
        }
        for ((f, col), counts) in PROV.iter().zip(&cols.prov).zip(&self.prov) {
            let Some(col) = col else { continue };
            let default = match f.source() {
                Source::Prov { default, .. } => default,
                _ => None,
            };
            terms(col, counts, 0..col.num_terms() as u64, |term, c| {
                // The default is the documents without another value
                // (`top`), whether or not they carry it.
                if Some(term) != default {
                    put(*f, term, c);
                }
            })?;
        }
        for (a, b) in t.size.iter_mut().zip(self.size) {
            *a = b as f64 * scale;
        }
        for (h, c) in self.hours.into_counts() {
            *t.hours.entry(h).or_default() += c as f64 * scale;
        }
        t.years = self
            .years
            .into_iter()
            .map(|(y, c)| (y, c as f64 * scale))
            .collect();
        t.with_year = self.with_year as f64 * scale;
        Ok(t)
    }
}

/// The ordinals of the terms starting with `prefix`.
fn prefix_range(col: &StrColumn, prefix: &str) -> std::io::Result<Range<u64>> {
    let mut end = prefix.as_bytes().to_vec();
    // The prefix ends in `:`; `;` is the next byte.
    if let Some(last) = end.last_mut() {
        *last += 1;
    }
    let n = col.num_terms() as u64;
    let (lo, hi) = col.dictionary().term_bounds_to_ord(
        Bound::Included(prefix.as_bytes()),
        Bound::Excluded(&end[..]),
    )?;
    let lo = match lo {
        Bound::Included(o) => o,
        Bound::Excluded(o) => o.saturating_add(1),
        Bound::Unbounded => 0,
    };
    let hi = match hi {
        Bound::Included(o) => o.saturating_add(1),
        Bound::Excluded(o) => o,
        Bound::Unbounded => n,
    };
    Ok(lo.min(n)..hi.min(n).max(lo.min(n)))
}

/// Calls `f` with each term in `range` that has a count, and its count.
fn terms(
    col: &StrColumn,
    counts: &[u32],
    range: Range<u64>,
    mut f: impl FnMut(&str, u64),
) -> std::io::Result<()> {
    let ords: Vec<u64> = range.filter(|o| counts[*o as usize] > 0).collect();
    let mut i = 0;
    col.dictionary().sorted_ords_to_term_cb(&ords, |bytes| {
        let c = u64::from(counts[ords[i] as usize]);
        i += 1;
        // Keyword terms are written from `&str`.
        if let Ok(term) = std::str::from_utf8(bytes) {
            f(term, c);
        }
    })?;
    Ok(())
}

/// One segment's tally, and the documents it visited and has.
fn segment(
    weight: &dyn tantivy::query::Weight,
    reader: &SegmentReader,
    compiled: &Compiled,
    want: &Want,
    sample_above: u32,
    cancel: &CancelToken,
) -> tantivy::Result<(Tally, u64, u64)> {
    let max = reader.max_doc();
    let cols = Columns::open(reader, want)?;
    let mut counts = Counts::new(&cols, want.now);
    let mut m = Matcher::new(weight, reader, compiled, cancel)?;
    let (mut buf, mut times) = (Vec::new(), Vec::new());
    let mut add = |docs: &[DocId]| counts.add(&cols, docs, &mut buf, &mut times);
    let (scale, visited, sampled) = match count::slices(max, sample_above) {
        None => {
            m.visit_until(TERMINATED, &mut add)?;
            (1.0, u64::from(max), false)
        }
        Some(plan) => {
            for slice in &plan {
                m.seek(slice.start);
                m.visit_until(slice.end, &mut add)?;
            }
            let visited = plan.iter().map(|r| u64::from(r.end - r.start)).sum();
            (count::scale(max, &plan), visited, true)
        }
    };
    let mut t = counts
        .harvest(&cols, want, scale)
        .map_err(tantivy::TantivyError::from)?;
    t.sampled = sampled;
    Ok((t, visited, u64::from(max)))
}

/// The `verified:` values `node`'s only Verified clause leaves out, when
/// that clause is a top-level `verified:` list that takes `yes` and
/// leaves something out: the shared pass then matches exactly the
/// selected values, so the facet needs a pass over the rest only.
/// `None` for any other selection, which takes a full pass.
fn verified_rest(node: &Node) -> Option<Vec<Verified>> {
    let mut own = conjuncts(node)
        .into_iter()
        .filter(|c| Facet::Verified.owns(c));
    let (Some(Node::Verified { any }), None) = (own.next(), own.next()) else {
        return None;
    };
    let rest: Vec<Verified> = Verified::ALL
        .into_iter()
        .filter(|v| !any.contains(v))
        .collect();
    (any.contains(&Verified::Yes) && !rest.is_empty()).then_some(rest)
}

/// A facet's listed values: the top `limit` by count, then the selected
/// and excluded ones outside them. With `allowed`, only those values are
/// listed or counted ([`FacetParams::sources`]).
fn top(
    f: Facet,
    t: &Tally,
    selection: &[(String, bool)],
    limit: usize,
    allowed: Option<&[String]>,
) -> TermCounts {
    let mut all: Vec<(String, u64)> = match f.source() {
        Source::Flag(_) => {
            let yes = t.terms.get(&(f, "yes".to_owned())).copied().unwrap_or(0.0);
            vec![
                ("yes".to_owned(), yes.round() as u64),
                ("no".to_owned(), (t.docs - yes).max(0.0).round() as u64),
            ]
        }
        Source::Prov {
            default: Some(default),
            ..
        } => {
            // One value per document: the default is the rest.
            let mut rest = 0.0;
            let mut all: Vec<(String, u64)> = t
                .terms
                .iter()
                .filter(|((g, _), _)| *g == f)
                .map(|((_, v), c)| {
                    rest += c;
                    (v.clone(), c.round() as u64)
                })
                .collect();
            all.push((default.to_owned(), (t.docs - rest).max(0.0).round() as u64));
            all.retain(|(_, c)| *c > 0);
            all
        }
        _ => t
            .terms
            .iter()
            .filter(|((g, _), _)| *g == f)
            .map(|((_, v), c)| (v.clone(), c.round() as u64))
            .filter(|(_, c)| *c > 0)
            .collect(),
    };
    if let Some(allowed) = allowed {
        all.retain(|(v, _)| allowed.contains(v));
    }
    all.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let distinct = all.iter().filter(|(_, c)| *c > 0).count() as u64;
    let state = |v: &str| {
        let selected = selection.iter().any(|(w, neg)| w == v && !neg);
        let excluded = selection.iter().any(|(w, neg)| w == v && *neg);
        (selected, excluded)
    };
    let mut values: Vec<ValueCount> = Vec::new();
    let mut other = 0;
    for (i, (v, c)) in all.iter().enumerate() {
        let (selected, excluded) = state(v);
        if i < limit || selected || excluded {
            values.push(ValueCount {
                value: v.clone(),
                count: *c,
                selected,
                excluded,
                label: None,
            });
        } else {
            other += c;
        }
    }
    // Selected values nothing matches are listed too, at 0.
    for (v, _) in selection {
        if !values.iter().any(|x| x.value == *v) {
            let (selected, excluded) = state(v);
            values.push(ValueCount {
                value: v.clone(),
                count: 0,
                selected,
                excluded,
                label: None,
            });
        }
    }
    TermCounts {
        values,
        other,
        distinct,
        approx: t.sampled,
        partial: false,
        stopped: false,
    }
}

/// Stored names read per listed `group` value for its spelling, at most.
pub const LABEL_SAMPLES: usize = 8;
/// Stored names read per request for `group` spellings, at most, however
/// many values are listed (a runner call, §2.26).
pub const LABEL_READS: usize = 256;
/// Names a value needs to get a label: a long list (`limit=100`) reads
/// this many per value, and the values past what [`LABEL_READS`] allows
/// at this many each show as sent.
pub const MIN_LABEL_SAMPLES: usize = 3;
/// The longest value given a label, in bytes: the query language's
/// longest keyword value (`query::tag_value`). Real groups are far
/// shorter, and the scan of a name is bounded by it.
const MAX_LABEL_BYTES: usize = 64;

/// Sets each `group` value's `label` to its most common spelling in the
/// stored names of the torrents that carry it (the index keeps tag terms
/// lower-cased, `doc.rs`, so `rarbg` shows as "RARBG").
///
/// - **Which torrents:** up to [`LABEL_SAMPLES`] of the term's live
///   documents in the snapshot, picked by rank along its posting lists
///   ([`sample_docs`]), not from the matches of this search: every
///   search on one snapshot reads the same names for a group.
/// - **One vote per torrent:** a name votes for the last spelling of the
///   value it holds as a word of its own ([`spelling_in`]), and
///   [`choose_spelling`] takes the most votes, ties by byte order. The
///   samples are spread over the group's torrents by rank, so a spelling
///   wins only when it's on a large share of them, wherever in the index
///   a junk or hostile record sits and however recently it was written.
/// - **What may show:** names are untrusted, so a spelling is only
///   [`fit_label`]: the value char for char under lower-casing, and
///   NFKC-stable. A value longer than [`MAX_LABEL_BYTES`] gets none.
/// - **Bounded:** at most [`LABEL_READS`] names per request, at least
///   [`MIN_LABEL_SAMPLES`] per value; values in list order (the top
///   counts first) until the reads run out, the rest showing as sent. A
///   long list reads fewer names per value, so a spelling can differ
///   between the default list and "Show more"; its samples are the first
///   of the default list's ([`sample_ranks`]).
/// - **No spelling found** (the group came from a file name, or no name
///   holds a fit one): no label, and the value shows as sent.
/// - **Hidden torrents vote too.** The samples are the term's documents,
///   so a torrent the always-on filters hide can be one; all it can
///   change is the case of a value already listed.
///
/// The value itself is unchanged: it's what a query matches and a click
/// sends.
fn group_labels(
    searcher: &tantivy::Searcher,
    fields: &crate::schema::Fields,
    values: &mut [ValueCount],
    cancel: &CancelToken,
) -> Result<()> {
    if values.is_empty() {
        return Ok(());
    }
    let per = (LABEL_READS / values.len()).clamp(MIN_LABEL_SAMPLES, LABEL_SAMPLES);
    let mut left = LABEL_READS;
    for v in values.iter_mut() {
        if left < per {
            break;
        }
        if v.value.len() > MAX_LABEL_BYTES {
            continue;
        }
        cancel.check()?;
        let term = tantivy::Term::from_field_text(
            fields.tag,
            &format!("{}:{}", TagKey::Group.as_str(), v.value),
        );
        let docs = sample_docs(searcher, &term, per, cancel)?;
        left -= docs.len();
        let mut votes = Vec::new();
        for addr in docs {
            let doc: tantivy::TantivyDocument = searcher.doc(addr)?;
            let name = doc
                .get_first(fields.name)
                .and_then(|n| tantivy::schema::Value::as_str(&n));
            if let Some(s) = name.and_then(|n| spelling_in(n, &v.value)) {
                votes.push(s.to_owned());
            }
        }
        v.label = choose_spelling(votes.iter().map(String::as_str))
            .filter(|s| *s != v.value)
            .map(str::to_owned);
    }
    Ok(())
}

/// Whether `label` may show for `value` (the runner's rules, §2.26): it
/// differs from the value only by ASCII letters in upper case (`a`–`z`
/// as `A`–`Z`), every other char exactly the value's; and it's
/// NFKC-stable. So a label never holds a char the value doesn't, other
/// than a capital ASCII letter: no compatibility char (the Kelvin sign,
/// U+212A) and no other script's capital that reads as a Latin one, so a
/// label can't look like another group's ("S1-20: labels limited to
/// ASCII re-casing").
pub(crate) fn fit_label(label: &str, value: &str) -> bool {
    use unicode_normalization::UnicodeNormalization;
    let mut want = value.chars();
    for c in label.chars() {
        let Some(v) = want.next() else {
            return false;
        };
        if c != v && !(c.is_ascii_uppercase() && c.to_ascii_lowercase() == v) {
            return false;
        }
    }
    want.next().is_none() && label.nfkc().eq(label.chars())
}

/// The ranks, among `total` documents, of `k` samples: the midpoints of
/// the van der Corput sequence's first `k` points (1/2, 1/4, 3/4, 1/8,
/// …) scaled to `total`, sorted and without repeats. The first `k` of a
/// longer list are these, so a long facet list's three samples are among
/// the default list's eight, and every sample set spreads over the
/// documents by rank.
pub(crate) fn sample_ranks(total: u64, k: usize) -> Vec<u64> {
    let mut ranks: Vec<u64> = (1..=k as u64)
        .map(|j| {
            // The bits of j reversed, as a fraction of 2^32.
            let u = u128::from((j as u32).reverse_bits());
            ((u * u128::from(total)) >> 32) as u64
        })
        .collect();
    ranks.sort_unstable();
    ranks.dedup();
    ranks
}

/// Up to `k` live documents with `term`, at [`sample_ranks`] along its
/// posting lists (every segment's, in segment order). A rank on a deleted
/// document takes the next live one. Each document once; the same
/// snapshot always gives the same documents. Walks the postings up to the
/// last rank: at most the term's documents, and a document has one group,
/// so all the listed values' walks together visit each group-tagged
/// document at most once.
fn sample_docs(
    searcher: &tantivy::Searcher,
    term: &tantivy::Term,
    k: usize,
    cancel: &CancelToken,
) -> Result<Vec<tantivy::DocAddress>> {
    use tantivy::DocSet;
    use tantivy::schema::IndexRecordOption;
    let readers = searcher.segment_readers();
    let mut freqs = Vec::with_capacity(readers.len());
    for r in readers {
        let df = r
            .inverted_index(term.field())?
            .doc_freq(term)
            .map_err(crate::index::Error::Io)?;
        freqs.push(u64::from(df));
    }
    let total: u64 = freqs.iter().sum();
    let mut out: Vec<tantivy::DocAddress> = Vec::new();
    let mut ranks = sample_ranks(total, k).into_iter().peekable();
    let mut before = 0u64;
    for (seg, reader) in readers.iter().enumerate() {
        let end = before + freqs[seg];
        if ranks.peek().is_none_or(|r| *r >= end) {
            before = end;
            continue;
        }
        let Some(mut p) = reader
            .inverted_index(term.field())?
            .read_postings(term, IndexRecordOption::Basic)
            .map_err(crate::index::Error::Io)?
        else {
            before = end;
            continue;
        };
        let alive = |d: DocId| reader.alive_bitset().is_none_or(|b| b.is_alive(d));
        let mut rank = before;
        let mut d = p.doc();
        while d != TERMINATED {
            let Some(&want) = ranks.peek() else { break };
            if want >= end {
                break;
            }
            if rank.is_multiple_of(u64::from(crate::cancel::CHECK_EVERY)) {
                cancel.check()?;
            }
            if rank >= want && alive(d) {
                let addr = tantivy::DocAddress::new(seg as u32, d);
                if out.last() != Some(&addr) {
                    out.push(addr);
                }
                // Every rank this document answers for.
                while ranks.peek().is_some_and(|r| *r <= rank) {
                    ranks.next();
                }
            }
            d = p.advance();
            rank += 1;
        }
        // Ranks left in this segment fell on deleted documents at its end.
        while ranks.peek().is_some_and(|r| *r < end) {
            ranks.next();
        }
        before = end;
    }
    Ok(out)
}

/// The spelling of `value` (lower case, as the index holds a tag) in
/// `name`: the last [`fit_label`] substring that is a word of its own (no
/// letter or digit on either side); `None` when there's none. A match
/// inside another word (`flux` in "INFLUX") doesn't vote.
///
/// Linear in the name: only ASCII re-casing may differ ([`fit_label`]),
/// so the name is ASCII-lower-cased once (same bytes, same offsets) and
/// searched for non-overlapping matches; only those are checked.
pub(crate) fn spelling_in<'a>(name: &'a str, value: &str) -> Option<&'a str> {
    if value.is_empty() {
        return None;
    }
    let lowered = name.to_ascii_lowercase();
    let mut best = None;
    let mut from = 0;
    while let Some(start) = lowered[from..].find(value).map(|o| from + o) {
        let end = start + value.len();
        // `lowered` has `name`'s char boundaries, so this slice is one.
        let cut = &name[start..end];
        let edge = |c: Option<char>| !c.is_some_and(char::is_alphanumeric);
        if edge(name[..start].chars().next_back())
            && edge(name[end..].chars().next())
            && fit_label(cut, value)
        {
            best = Some(cut);
        }
        from = end;
    }
    best
}

/// The spelling with the most votes, ties going to the first in byte
/// order (`RARBG` before `Rarbg`); `None` with no votes. The order the
/// votes come in doesn't matter.
pub(crate) fn choose_spelling<'a>(votes: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
    let mut tally: BTreeMap<&str, usize> = BTreeMap::new();
    for v in votes {
        *tally.entry(v).or_default() += 1;
    }
    // `max_by_key` keeps the last of equal maxima; reversed byte order
    // makes that the first.
    tally
        .into_iter()
        .rev()
        .max_by_key(|(_, n)| *n)
        .map(|(s, _)| s)
}

fn histogram(h: Histo, t: &Tally, first_run: Option<i64>) -> Histogram {
    let round = |v: f64| v.round() as u64;
    match h {
        Histo::Size => {
            let bins = (0..SIZE_BINS)
                .map(|i| {
                    let (lo, hi) = match i {
                        0 => (0, Some(1i64 << SIZE_FROM_LOG2)),
                        i if i == SIZE_BINS - 1 => (1i64 << (SIZE_FROM_LOG2 + i as u32 - 1), None),
                        i => (
                            1i64 << (SIZE_FROM_LOG2 + i as u32 - 1),
                            Some(1i64 << (SIZE_FROM_LOG2 + i as u32)),
                        ),
                    };
                    Bin {
                        lo,
                        hi,
                        count: round(t.size[i]),
                        backfill: false,
                    }
                })
                .collect();
            Histogram {
                unit: Unit::Bytes,
                bins,
                missing: 0,
                approx: t.sampled,
            }
        }
        Histo::Discovered => {
            let (unit, bins) = discovered_bins(&t.hours, first_run);
            Histogram {
                unit,
                bins,
                missing: 0,
                approx: t.sampled,
            }
        }
        Histo::Year => {
            let bins = match (t.years.keys().min(), t.years.keys().max()) {
                (Some(&lo), Some(&hi)) => (lo..=hi)
                    .map(|y| Bin {
                        lo: y as i64,
                        hi: Some(y as i64 + 1),
                        count: round(t.years.get(&y).copied().unwrap_or(0.0)),
                        backfill: false,
                    })
                    .collect(),
                _ => Vec::new(),
            };
            Histogram {
                unit: Unit::Year,
                bins,
                missing: round((t.docs - t.with_year).max(0.0)),
                approx: t.sampled,
            }
        }
    }
}

const HOUR: i64 = 3600;
const DAY: i64 = 24 * HOUR;
const WEEK: i64 = 7 * DAY;

/// The bin unit for matches spanning `first..=last` (UTC hours): about
/// 50 to 100 bins at most, but for months (up to 120).
fn unit_for(first: i64, last: i64) -> Unit {
    let span = last - first;
    if span < 48 {
        Unit::Hour
    } else if span < 90 * 24 {
        Unit::Day
    } else if span < 104 * 7 * 24 {
        Unit::Week
    } else if span < 10 * 366 * 24 {
        Unit::Month
    } else {
        Unit::Year
    }
}

/// Discovered bins listed at most, edge bins included.
const MAX_DISCOVERED_BINS: usize = 130;

/// The start of the bin holding UTC time `t`, and the next bin's.
fn bin_of(unit: Unit, t: i64) -> (i64, i64) {
    let floor = |step: i64| t.div_euclid(step) * step;
    match unit {
        Unit::Hour => (floor(HOUR), floor(HOUR) + HOUR),
        Unit::Day => (floor(DAY), floor(DAY) + DAY),
        Unit::Week => (floor(WEEK), floor(WEEK) + WEEK),
        Unit::Year => {
            let (y, _, _) = civil(t.div_euclid(DAY));
            (
                days_from_civil(y, 1, 1) * DAY,
                days_from_civil(y + 1, 1, 1) * DAY,
            )
        }
        _ => {
            let (y, m, _) = civil(t.div_euclid(DAY));
            let next = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
            (
                days_from_civil(y, m, 1) * DAY,
                days_from_civil(next.0, next.1, 1) * DAY,
            )
        }
    }
}

/// Discovered bins over the matches' range, or over its 1st to 99th
/// percentile (widened by half on each side, to the nearest dates) when
/// the whole range is more than four times wider, so a
/// few stray dates (a source's `created_at` of 0, a year 9999) don't
/// stretch every broad search's chart across decades: what falls before
/// or after that goes in one edge bin each, `[earliest, start)` and
/// `[end, ∞)`. At most [`MAX_DISCOVERED_BINS`] bins: if the range still
/// needs more years than that, the earliest go in the lower edge bin.
fn discovered_bins(hours: &HashMap<i64, f64>, first_run: Option<i64>) -> (Unit, Vec<Bin>) {
    let mut sorted: Vec<(i64, f64)> = hours.iter().map(|(h, c)| (*h, *c)).collect();
    sorted.sort_unstable_by_key(|(h, _)| *h);
    let (Some(&(earliest, _)), Some(&(latest, _))) = (sorted.first(), sorted.last()) else {
        return (Unit::Day, Vec::new());
    };
    let total: f64 = sorted.iter().map(|(_, c)| c).sum();
    let at = |share: f64| {
        let mut seen = 0.0;
        for (h, c) in &sorted {
            seen += c;
            if seen >= share * total {
                return *h;
            }
        }
        latest
    };
    // Stray dates are the tails of a range far wider than its bulk's.
    let (p1, p99) = (at(0.01), at(0.99));
    let width = (p99 - p1).max(48);
    let (first, last) = if latest - earliest > 4 * width {
        // The bulk, and anything within half its width of it.
        let near = |h: &&(i64, f64)| (p1 - width / 2..=p99 + width / 2).contains(&h.0);
        let first = sorted.iter().find(near).map_or(p1, |h| h.0);
        let last = sorted.iter().rev().find(near).map_or(p99, |h| h.0);
        (first, last)
    } else {
        (earliest, latest)
    };
    let unit = unit_for(first, last);
    let mut start = bin_of(unit, first * HOUR).0;
    let end = bin_of(unit, last * HOUR).1;
    // Back from the end, as many bins as fit beside the two edge bins.
    let mut span = 0;
    let mut lo = end;
    while lo > start && span + 2 < MAX_DISCOVERED_BINS {
        lo = bin_of(unit, lo - 1).0;
        span += 1;
    }
    if lo > start {
        start = lo;
    }
    let mut by_bin: BTreeMap<i64, f64> = BTreeMap::new();
    let (mut under, mut over) = (0.0, 0.0);
    for (h, c) in &sorted {
        let t = h * HOUR;
        if t < start {
            under += c;
        } else if t >= end {
            over += c;
        } else {
            *by_bin.entry(bin_of(unit, t).0).or_default() += c;
        }
    }
    let backfill = |hi: Option<i64>| first_run.is_some_and(|f| hi.is_some_and(|hi| hi <= f));
    let mut bins = Vec::new();
    if earliest * HOUR < start {
        bins.push(Bin {
            lo: earliest * HOUR,
            hi: Some(start),
            count: under.round() as u64,
            backfill: backfill(Some(start)),
        });
    }
    let mut lo = start;
    while lo < end {
        let hi = bin_of(unit, lo).1;
        bins.push(Bin {
            lo,
            hi: Some(hi),
            count: by_bin.get(&lo).copied().unwrap_or(0.0).round() as u64,
            backfill: backfill(Some(hi)),
        });
        lo = hi;
    }
    if latest * HOUR >= end {
        bins.push(Bin {
            lo: end,
            hi: None,
            count: over.round() as u64,
            backfill: false,
        });
    }
    (unit, bins)
}

/// Days since 1970-01-01 → (year, month, day), proleptic Gregorian
/// (Howard Hinnant's `civil_from_days`).
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

/// The inverse of [`civil`].
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let m = i64::from(m);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests;
