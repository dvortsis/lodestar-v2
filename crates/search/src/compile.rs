//! Query AST → Tantivy query (architecture §8).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ops::Bound;
use std::sync::{Arc, Mutex};

use lodestar_classify::Category;
use lodestar_store::{Col, HotColumns};
use tantivy::Searcher;
use tantivy::Term;
use tantivy::query::{
    AllQuery, BooleanQuery, BoostQuery, ConstScoreQuery, EmptyQuery, EnableScoring, FuzzyTermQuery,
    Occur, Query, RangeQuery, RegexQuery, TermQuery, TermSetQuery, Weight,
};
use tantivy::schema::{Field, IndexRecordOption};

use crate::files::{IdSet, IdsQuery};
use crate::filter::{CheckQuery, FastRange};
use crate::hashes::{self, Hash};
use crate::keep_score::KeepScore;
use crate::key::KeyQuery;
use crate::prefix::PrefixQuery;
use crate::query::{
    DateField, MAX_PHRASE_POSITIONS, MAX_QUERY_PHRASE_POSITIONS, Network, Node, NumField, ShareBy,
    TagKey, TextField, Verified, When,
};
use crate::regex_verify::{Kept, ScopeItem, holds_regex};
use crate::schema::{Fields, NAME_BOOST, PATH_BOOST, STEM_SCORE, TITLE_BOOST, share_field};
use crate::seek_guard::{Fence, SeekGuard};
use crate::tokenizer::{self, Tok, TokKind};

type Q = Box<dyn Query>;

/// A field of this build's schema that the index being queried lacks:
/// an older index serving while a newer one is built (§8). A clause on it
/// matches nothing. Tantivy must never see it: it isn't in the schema.
/// (Documents hold field ids up to `u16::MAX`; no schema has that many.)
pub(crate) const ABSENT: Field = Field::from_field_id(u16::MAX as u32);

/// The torrent ids with a matching file, for each `file:(…)` clause in
/// a query, keyed by the clause's inner node (`{:?}`). The caller runs
/// them on the file index first.
pub(crate) type FileSets = std::collections::HashMap<String, Arc<IdSet>>;

/// What compiling needs: the torrent index's fields (it derefs to them),
/// the `file:(…)` results, whether words may also match by their stem in
/// the title (the fallback tier, §8), the hot columns and the user's zone.
#[derive(Clone, Copy)]
pub(crate) struct Cx<'a> {
    pub fields: &'a Fields,
    pub files: &'a FileSets,
    /// Where file clauses keep their torrent-index documents across
    /// searches ([`crate::files::DocSetCache`]); `None` keeps nothing.
    pub doc_sets: Option<&'a Arc<crate::files::DocSetCache>>,
    /// Where file clauses list their per-segment sets, for the compiled
    /// query to drop them after each pass ([`crate::files::Joins`]).
    pub joins: Option<&'a crate::files::Joins>,
    pub stems: bool,
    pub hot: Option<&'a Arc<HotColumns>>,
    /// Seconds east of UTC, for `time:`.
    pub utc_offset: i32,
    /// Whether the torrent index's v7 bucket terms (`file_bucket`,
    /// `file_ext_bucket`) are complete, so [`bucket_clause`]s read them
    /// ([`search_file_clauses`] says which file sets that needs).
    pub buckets: bool,
    /// The query's visibility clauses, compiled ([`visibility_clause`]):
    /// set by [`compile`] for `sig:<info hash>`, whose reference torrent
    /// must pass them ([`SamePayload`]). Callers pass `&[]`.
    pub visible: &'a [Q],
    /// The query's `sig:<info hash>` references, built once by
    /// [`compile`] ([`payload_refs`]): every [`SamePayload`] in the
    /// compiled query is a clone of one, sharing its resolution, so the
    /// segment cache's key and the query's weight read one answer per
    /// snapshot (SEARCH-02). Callers pass `&[]`.
    pub refs: &'a [SamePayload],
    /// What the query's info hashes resolved to ([`crate::hashes`]);
    /// empty on an index with `hash` terms of its own.
    pub hashes: &'a hashes::Resolved,
    /// Whether `size:` and `files:` read the filter's own where a document
    /// has one ([`Fields::filter_size`], [`Fields::filter_files`]): a
    /// filter rule's search.
    pub rule_sizes: bool,
    /// Whether `name_trigram` is complete in the snapshot searched, so a
    /// `/…/` clause may prefilter on it (RX-1); otherwise it verifies
    /// every name.
    pub trigrams: bool,
    /// Whether `verified` is complete in the snapshot searched, so every
    /// document carries `flag:remote_unverified` when its row is a remote
    /// worker's unhashed find ([`crate::doc::REMOTE_UNVERIFIED_TERM`]).
    /// Until then that clause also matches every `verified:imported`
    /// document, so its negation (an API key's view) leaves out every
    /// import: it fails closed while the walk runs.
    pub remote_terms: bool,
    /// The search's regex deadline ([`crate::CancelToken::regex_deadline`]):
    /// every `/…/` clause verifies against it. `None` (callers outside a
    /// search) gives each clause [`crate::regex_verify::VERIFY_BUDGET`]
    /// from its compile.
    pub regex_deadline: Option<std::time::Instant>,
    /// A lease's `/…/` clauses by pattern, already verified on the
    /// snapshot this compiles for: a clause with the same pattern reuses
    /// one, its matches and its stop, instead of verifying again (facet
    /// variants and recovery counts on a lease, RX-1).
    pub regex_shared: Option<&'a crate::regex_verify::Shared>,
    /// The verify permits a `/…/` clause's verifies take
    /// ([`crate::regex_permit`]).
    pub regex_permits: &'a Arc<crate::regex_permit::Permits>,
    /// The positions the query's phrases may still take, one per query.
    pub phrases: &'a PhraseLimits,
    /// Whether the clause being compiled sits under an odd number of
    /// negations ([`Cx::exact`] flips it).
    pub negated: bool,
}

/// The positions a compile's phrase-like clauses (a phrase, a word of
/// several parts, a NEAR chain) keep: each at most
/// [`MAX_PHRASE_POSITIONS`], and all of them together at most
/// [`MAX_QUERY_PHRASE_POSITIONS`], in the order compiling meets them, but
/// each at least one. A clause cut short keeps its first positions, so it
/// matches more, never less; under a negation, where that would make the
/// query match less, it matches nothing instead. Either way the query
/// matches more, never less. A clause compiled twice keeps the same.
///
/// Clauses are told apart by where their text lives, so every node
/// compiled within one `PhraseLimits` must stay alive as long as it does.
pub(crate) struct PhraseLimits {
    left: Cell<usize>,
    kept: RefCell<HashMap<usize, usize>>,
}

impl PhraseLimits {
    pub(crate) fn new() -> Self {
        Self {
            left: Cell::new(MAX_QUERY_PHRASE_POSITIONS),
            kept: RefCell::new(HashMap::new()),
        }
    }

    /// How many of its `units` the clause whose text starts at `key`
    /// keeps.
    fn keep(&self, key: *const u8, units: usize) -> usize {
        if units <= 1 {
            return units;
        }
        let key = key as usize;
        if let Some(&kept) = self.kept.borrow().get(&key) {
            return kept;
        }
        let kept = units.min(MAX_PHRASE_POSITIONS).min(self.left.get()).max(1);
        self.left.set(self.left.get().saturating_sub(kept));
        self.kept.borrow_mut().insert(key, kept);
        kept
    }

    /// A word's tokens with its units cut to what it keeps. Its compounds
    /// all stay: each is a term of its own. `None`: a word cut short
    /// under a negation, which then matches nothing.
    pub(crate) fn word(&self, word: &str, toks: Vec<Tok>, negated: bool) -> Option<Vec<Tok>> {
        let parts = units(&toks);
        let keep = self.keep(word.as_ptr(), parts.len());
        let Some(cut) = parts.get(keep).map(|t| t.position) else {
            return Some(toks);
        };
        if negated {
            return None;
        }
        Some(
            toks.into_iter()
                .filter(|t| t.kind == TokKind::Compound || t.position < cut)
                .collect(),
        )
    }

    /// A phrase's or NEAR chain's units, cut to what it keeps. `None`: a
    /// clause cut short under a negation, which then matches nothing.
    pub(crate) fn parts(
        &self,
        key: *const u8,
        mut parts: Vec<Tok>,
        negated: bool,
    ) -> Option<Vec<Tok>> {
        let keep = self.keep(key, parts.len());
        if keep < parts.len() && negated {
            return None;
        }
        parts.truncate(keep);
        Some(parts)
    }
}

/// How many positions a phrase-like clause holds (a phrase, a word, a
/// NEAR chain), as compiling counts them; `None` for any other node.
pub(crate) fn phrase_units(node: &Node) -> Option<usize> {
    Some(match node {
        Node::Word { word, .. } => units(&tokenizer::tokenize(word)).len(),
        Node::Phrase { text, .. } => units(&tokenizer::tokenize(text)).len(),
        Node::Near { words, .. } => near_units(words).len(),
        _ => return None,
    })
}

/// A NEAR chain's units: units per word (offsets restart in each word),
/// positions running on across words.
pub(crate) fn near_units(words: &[String]) -> Vec<Tok> {
    let mut parts = Vec::new();
    let mut next = 0;
    for w in words {
        let mut toks = Vec::new();
        next = tokenizer::tokenize_into(w, next, &mut toks, 512);
        parts.extend(units(&toks));
    }
    parts
}

impl std::ops::Deref for Cx<'_> {
    type Target = Fields;

    fn deref(&self) -> &Fields {
        self.fields
    }
}

impl Cx<'_> {
    /// Negated clauses match exactly: the stem tier widens what a query
    /// finds, never what it excludes.
    fn exact(&self) -> Self {
        Cx {
            stems: false,
            negated: !self.negated,
            ..*self
        }
    }

    fn ids(&self, of: &Node) -> Arc<IdSet> {
        self.files
            .get(&file_set_key(of, self.negated))
            .cloned()
            .unwrap_or_default()
    }
}

/// The [`FileSets`] key of a `file:(…)` clause's set: the clause, and
/// whether it sits under an odd number of negations, which its phrases
/// compile by ([`PhraseLimits`]).
pub(crate) fn file_set_key(of: &Node, negated: bool) -> String {
    if negated {
        format!("{of:?}@negated")
    } else {
        format!("{of:?}")
    }
}

/// Every `file:(…)` clause's inner node, in order, with whether it sits
/// under an odd number of negations.
pub(crate) fn file_clauses(node: &Node, out: &mut Vec<(Node, bool)>) {
    file_clauses_in(node, false, out);
}

/// [`file_clauses`], each with whether it sits under an odd number of
/// negations, starting from `negated`.
fn file_clauses_in(node: &Node, negated: bool, out: &mut Vec<(Node, bool)>) {
    match node {
        Node::And { of } | Node::Or { of } => {
            for n in of {
                file_clauses_in(n, negated, out);
            }
        }
        Node::Not { of } => file_clauses_in(of, !negated, out),
        Node::File { of } => out.push(((**of).clone(), negated)),
        _ => {}
    }
}

/// The extensions of a `file:(…)` clause that asks for nothing else
/// (`file:(ext:mkv)`, `file:(ext:flac,mp3)`), which the torrent index
/// answers: its `ext` holds every file's extension, so no file-index scan
/// or join is needed (X-search-files-4, option (a), runner 2026-11-05).
/// It differs from the file index only by coverage: smart coverage
/// leaves small images and documents out of a large pack's file
/// documents, and the torrent's extensions keep them. A clause of two or
/// more atoms still runs on the file index, since it asks about one file;
/// alternatives of extensions alone (`file:(ext:a | ext:b)`) are one
/// clause, `ext:a,b`.
///
/// Such a clause is still listed by [`file_clauses`], for its matched
/// files; `files::compile` marks it so the search's file pass skips it.
/// The torrent index has had `ext` since its first schema, so it's never
/// `ABSENT` on an index that opens; one built without it (only tests do)
/// matches nothing here, as any clause on a missing field does.
pub(crate) fn file_exts(of: &Node) -> Option<Vec<String>> {
    match of {
        Node::Ext { any } => Some(any.clone()),
        // `ext:a | ext:b` is `ext:a,b`.
        Node::Or { of } if !of.is_empty() => {
            let mut all = Vec::new();
            for n in of {
                all.extend(file_exts(n)?);
            }
            Some(all)
        }
        _ => None,
    }
}

/// What the search's file pass runs on the file index for `node`: as
/// [`file_clauses`], except that a [`bucket_clause`] the torrent index
/// answers (when `buckets`) needs only its edge buckets' files, and none
/// when its range is whole buckets ([`bucket_edges`]).
pub(crate) fn search_file_clauses(node: &Node, buckets: bool, out: &mut Vec<(Node, bool)>) {
    search_file_clauses_in(node, buckets, false, out);
}

/// [`search_file_clauses`], each with whether it sits under an odd
/// number of negations, starting from `negated`.
fn search_file_clauses_in(node: &Node, buckets: bool, negated: bool, out: &mut Vec<(Node, bool)>) {
    match node {
        Node::And { of } | Node::Or { of } => {
            for n in of {
                search_file_clauses_in(n, buckets, negated, out);
            }
        }
        Node::Not { of } => search_file_clauses_in(of, buckets, !negated, out),
        Node::File { of } if buckets && bucket_clause(of).is_some() => {
            out.extend(bucket_edges(of).map(|e| (e, negated)));
        }
        Node::File { of } => out.push(((**of).clone(), negated)),
        _ => {}
    }
}

/// A `file:(…)` clause the torrent index's v7 bucket terms answer
/// (X-search-files-5): one size range, alone or beside one extension
/// atom (`file:(size:>1GB)`, `file:(ext:mkv,mp4 size:>1GB)`). A file has
/// one size, so one bucket, and one extension, so the torrent's
/// `file_bucket` and `file_ext_bucket` terms say exactly whether one of
/// its covered files is in a bucket (with that extension). Buckets wholly
/// inside the range are answered there; the file index checks the files
/// of the (at most two) edge buckets ([`bucket_edges`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BucketClause {
    pub exts: Option<Vec<String>>,
    pub lo: u64,
    pub hi: u64,
}

pub(crate) fn bucket_clause(of: &Node) -> Option<BucketClause> {
    let range = |n: &Node| match n {
        Node::Range {
            field: NumField::Size,
            lo,
            hi,
        } => Some((lo.unwrap_or(0), hi.unwrap_or(u64::MAX))),
        _ => None,
    };
    let (exts, (lo, hi)) = match of {
        n @ Node::Range { .. } => (None, range(n)?),
        Node::And { of } if of.len() == 2 => match (file_exts(&of[0]), file_exts(&of[1])) {
            (Some(e), None) => (Some(e), range(&of[1])?),
            (None, Some(e)) => (Some(e), range(&of[0])?),
            _ => return None,
        },
        _ => return None,
    };
    // An empty range matches nothing either way; leave it to the file
    // index, which says so without a term.
    (lo <= hi).then_some(BucketClause { exts, lo, hi })
}

/// The file-index clause for a [`bucket_clause`]'s edge buckets: its
/// extension (if any) and the part of its range in each edge bucket.
/// `None` when the range covers whole buckets only.
pub(crate) fn bucket_edges(of: &Node) -> Option<Node> {
    let b = bucket_clause(of)?;
    let (_, edges) = crate::files::code_plan(b.lo, b.hi);
    let mut ranges: Vec<Node> = edges
        .into_iter()
        .map(|(lo, hi)| Node::Range {
            field: NumField::Size,
            lo: Some(lo),
            hi: Some(hi),
        })
        .collect();
    let sizes = match ranges.len() {
        0 => return None,
        1 => ranges.pop().expect("one"),
        _ => Node::Or { of: ranges },
    };
    Some(match b.exts {
        None => sizes,
        Some(any) => Node::And {
            of: vec![Node::Ext { any }, sizes],
        },
    })
}

/// A `file:(…)` clause of one extension atom and negated words
/// (`file:(ext:mkv,mp4,avi -path:sample)`), which the torrent index
/// answers with the file index's help when the words are rare
/// (X-search-files-6): a torrent matches when one of its covered files
/// has one of the extensions and none of the words. So it matches
/// exactly when it has a covered file with the extensions
/// (`file_ext_bucket`, the candidates) and isn't one of the *bad*
/// torrents: those with such a file that has a word (the suspects, read
/// from the file index driven by the words' postings) and none without
/// (checked in the file index on the suspects' files only). The file
/// pass computes the bad set ([`crate::files::bad_torrents`]) and
/// stores it under [`bad_key`]; when it doesn't (a common word, or
/// the bucket terms not ready), the clause runs on the file index whole.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NegatedWords {
    pub exts: Vec<String>,
    /// The negated words, each a `Node::Word` that isn't on the title.
    pub words: Vec<Node>,
}

pub(crate) fn negated_words(of: &Node) -> Option<NegatedWords> {
    if !negated_shape(of) {
        return None;
    }
    let Node::And { of } = of else {
        return None;
    };
    let mut exts = None;
    let mut words = Vec::new();
    for n in of {
        match n {
            Node::Not { of: w } if matches!(**w, Node::Word { field, .. } if field != TextField::Title) =>
            {
                words.push((**w).clone());
            }
            n => match file_exts(n) {
                Some(e) if exts.is_none() => exts = Some(e),
                _ => return None,
            },
        }
    }
    let exts = exts?;
    (!words.is_empty() && !exts.is_empty()).then_some(NegatedWords { exts, words })
}

/// Whether `of` is a [`negated_words`] clause, without building one:
/// one extension atom and at least one negated word not on the title.
fn negated_shape(of: &Node) -> bool {
    fn exts_only(n: &Node) -> bool {
        match n {
            Node::Ext { any } => !any.is_empty(),
            Node::Or { of } => !of.is_empty() && of.iter().all(exts_only),
            _ => false,
        }
    }
    let Node::And { of } = of else {
        return false;
    };
    let (mut exts, mut words) = (0, 0);
    for n in of {
        match n {
            Node::Not { of: w } if matches!(**w, Node::Word { field, .. } if field != TextField::Title) => {
                words += 1
            }
            n if exts_only(n) => exts += 1,
            _ => return false,
        }
    }
    exts == 1 && words > 0
}

/// The [`FileSets`] key of a [`negated_words`] clause's bad torrents.
pub(crate) fn bad_key(of: &Node) -> String {
    format!("{of:?}@bad")
}

/// Whether the torrent index answers a `file:(…)` clause itself: a lone
/// extension ([`file_exts`]), or a [`bucket_clause`] when its terms are
/// complete.
/// It also answers a [`negated_words`] clause whose bad torrents the
/// file pass found.
fn torrent_level(of: &Node, f: &Cx<'_>) -> bool {
    file_exts(of).is_some()
        || (f.buckets
            && (bucket_clause(of).is_some()
                || (negated_shape(of) && f.files.contains_key(&bad_key(of)))))
}

/// The torrent-index query for a [`torrent_level`] clause, unscored.
fn torrent_level_query(of: &Node, f: &Cx<'_>, now: i64) -> Option<Q> {
    if let Some(any) = file_exts(of) {
        return compile_opt(&Node::Ext { any }, f, now);
    }
    if let Some(neg) = negated_words(of) {
        return Some(negated_query(&neg, f, f.files.get(&bad_key(of))?));
    }
    let b = bucket_clause(of)?;
    let (codes, _) = crate::files::code_plan(b.lo, b.hi);
    let mut clauses: Vec<(Occur, Q)> = Vec::new();
    for bucket in codes {
        match &b.exts {
            None if f.file_bucket != ABSENT => clauses.push((
                Occur::Should,
                Box::new(TermQuery::new(
                    Term::from_field_u64(f.file_bucket, bucket),
                    IndexRecordOption::Basic,
                )),
            )),
            Some(any) => {
                for e in any {
                    clauses.push((
                        Occur::Should,
                        term(
                            f.file_ext_bucket,
                            &crate::files::ext_bucket_term(e, bucket),
                            IndexRecordOption::Basic,
                        ),
                    ));
                }
            }
            None => {}
        }
    }
    // The edge buckets' files, from the file pass.
    if let Some(edges) = bucket_edges(of) {
        let ids = f.ids(&edges);
        if !ids.is_empty() {
            clauses.push((
                Occur::Should,
                Box::new(IdsQuery::new(ids, f.doc_sets.cloned(), f.joins)),
            ));
        }
    }
    Some(if clauses.is_empty() {
        Box::new(EmptyQuery)
    } else {
        Box::new(BooleanQuery::new(clauses))
    })
}

/// A [`negated_words`] clause on the torrent index: a covered file with
/// one of the extensions (any of its `{ext}:{code}` terms), less the
/// file pass's bad torrents (by their indexed `id`).
fn negated_query(neg: &NegatedWords, f: &Cx<'_>, bad: &IdSet) -> Q {
    if f.file_ext_bucket == ABSENT {
        return Box::new(EmptyQuery);
    }
    let exts: Vec<String> = neg.exts.iter().map(|e| regex_escape(e)).collect();
    let pattern = format!("({}):[0-9]+", exts.join("|"));
    let candidates: Q = match RegexQuery::from_pattern(&pattern, f.file_ext_bucket) {
        Ok(q) => Box::new(q),
        Err(_) => return Box::new(EmptyQuery),
    };
    // Every index that opens has `id` (since v1); one without can't
    // leave the bad torrents out, so it matches nothing.
    if f.id == ABSENT {
        return Box::new(EmptyQuery);
    }
    let bad = bad.to_vec();
    if bad.is_empty() {
        return candidates;
    }
    let ids = TermSetQuery::new(bad.into_iter().map(|id| Term::from_field_u64(f.id, id)));
    Box::new(BooleanQuery::new(vec![
        (Occur::Must, candidates),
        (Occur::MustNot, Box::new(ids)),
    ]))
}

/// A compiled query in its parts.
pub(crate) struct Parts {
    /// Selects the matches and gives the phase-1 score.
    pub query: Q,
    /// Top-level ranges, checked in the collector (`filter`).
    pub filters: Vec<FastRange>,
    /// Name boosts of top-level words, added to the phase-1 candidates
    /// only (phase 2, §8).
    pub boosts: Option<Q>,
    /// The `sig:<info hash>` references the query resolves against the
    /// whole searcher ([`SamePayload`]); the segment cache keys on what
    /// each resolves to (`sorted::cache_key`).
    pub refs: Vec<SamePayload>,
}

/// Compiles `node`; `now` (unix seconds) resolves relative dates.
///
/// The top-level conjunction gets two treatments:
/// - Ranges come back separately, to be checked in the collector,
///   whenever another clause can drive the query; otherwise the first
///   one stays in the query to drive it.
/// - An unfielded word matches on `text` alone; its name boost comes
///   back separately for the re-ranker. A conjunction of plain terms is
///   a flat intersection, about twice as fast as one carrying optional
///   boost clauses.
pub(crate) fn compile(node: &Node, f: &Cx<'_>, now: i64) -> Parts {
    let of: Vec<&Node> = match node {
        Node::And { of } => of.iter().collect(),
        n => vec![n],
    };
    let visible: Vec<Q> = of
        .iter()
        .filter(|n| visibility_clause(n))
        .filter_map(|n| compile_opt(n, f, now))
        .collect();
    let refs = payload_refs(node, f, &visible);
    let cx = Cx {
        visible: &visible,
        refs: &refs,
        ..*f
    };
    let f = &cx;
    // Hot-column and time-of-day clauses aren't in the index: at the top
    // level they're always checked in the collector, negated ones too, and
    // never drive (a filter-only query becomes everything, checked).
    let (checked, of): (Vec<&Node>, Vec<&Node>) = of.into_iter().partition(|n| match n {
        Node::Not { of } => always_lifted(of),
        n => always_lifted(n),
    });
    let (ranges, mut rest): (Vec<&Node>, Vec<&Node>) = of.into_iter().partition(|n| liftable(n, f));
    // A clause drives when it narrows the matches by itself; a negation
    // (`-x`, `private:no`) only removes a few from everything.
    let drives = |n: &&Node| {
        !matches!(n, Node::Not { .. } | Node::Flag { value: false, .. })
            && !excludes_only(n)
            && compile_opt(n, f, now).is_some()
    };
    let keep = usize::from(!rest.iter().any(drives)).min(ranges.len());
    rest.extend(&ranges[..keep]);
    let filters: Vec<FastRange> = ranges[keep..]
        .iter()
        .chain(&checked)
        .map(|n| fast_range(n, f, now).expect("liftable"))
        .collect();
    // Whether a clause other than a lone extension drives the query, for
    // a lone extension's score below.
    let lone_ext = |n: &&Node| matches!(n, Node::File { of } if torrent_level(of, f));
    let others_drive = rest.iter().any(|n| drives(n) && !lone_ext(n));
    let mut scored_lone = false;
    let mut clauses = Vec::new();
    let mut boosts = Vec::new();
    // A `/…/` clause verifies only what the other clauses keep
    // (X-regex-lazy-verify). The ranges and checks lifted into the
    // collector aren't among them: only clauses the query itself runs.
    let level = regex_level(&rest, f, now);
    for (i, n) in rest.into_iter().enumerate() {
        let scope = regex_scope(&level, i, n, &[]);
        match n {
            Node::Not { of } => {
                if let Some(q) = compile_in(of, &f.exact(), now, &scope) {
                    clauses.push((Occur::MustNot, q));
                }
            }
            Node::Word {
                field: TextField::Any,
                word,
            } => {
                if let Some((m, boost)) = any_word(word, f) {
                    let at = clauses.len();
                    push_must(&mut clauses, m);
                    // The first word keeps a scan of part of a segment
                    // there, which only words with a check beside them
                    // have (`Pieces::of`, `lease/scan.rs`).
                    if !filters.is_empty()
                        && boosts.is_empty()
                        && let Some((Occur::Must, q)) = clauses.get_mut(at)
                    {
                        let clause = std::mem::replace(q, Box::new(EmptyQuery));
                        *q = Box::new(Fence::new(clause));
                    }
                    boosts.push((Occur::Should, boost));
                }
            }
            // `verified:yes` (the hidden-by-default clause on every
            // search) and `network:bt`: their excluded terms join the
            // top-level conjunction as plain `MustNot`s, so it stays one
            // flat intersection and the score is untouched.
            n if excludes_only(n) => {
                for (field, t) in excluded(n, f) {
                    clauses.push((Occur::MustNot, term(field, t, IndexRecordOption::Basic)));
                }
            }
            // `file:(ext:…)` at the top level scores as the id set it
            // replaced did (X-search-files-4). Beside another clause that
            // drives, that set was lifted into the collector's filters and
            // added nothing: a constant in `text` would squeeze the
            // re-ranker's text differences. With nothing else to drive,
            // the first such set stayed in the query and scored 1.0
            // (`IdsQuery`), the text the priors multiply, and the rest
            // were lifted; all 0 would leave every hit at 0, unranked.
            Node::File { of } if torrent_level(of, f) => {
                if let Some(q) = torrent_level_query(of, f, now) {
                    let score = if others_drive || scored_lone {
                        0.0
                    } else {
                        1.0
                    };
                    scored_lone = true;
                    push_must(&mut clauses, Box::new(ConstScoreQuery::new(q, score)));
                }
            }
            n => {
                if let Some(q) = compile_in(n, f, now, &scope) {
                    push_must(&mut clauses, q);
                }
            }
        }
    }
    let boosts = match boosts.len() {
        0 => None,
        1 => boosts.pop().map(|(_, q)| q),
        _ => Some(Box::new(BooleanQuery::new(boosts)) as Q),
    };
    Parts {
        refs,
        query: conjunction(clauses),
        filters,
        boosts,
    }
}

/// The clauses as one query; everything when none constrain.
fn conjunction(clauses: Vec<(Occur, Q)>) -> Q {
    let mut clauses = pair_regexes(clauses);
    if clauses.iter().all(|(o, _)| *o == Occur::MustNot) {
        clauses.push((Occur::Must, Box::new(AllQuery)));
    }
    if clauses
        .iter()
        .any(|(o, q)| *o == Occur::MustNot && holds_regex(q.as_ref()))
    {
        clauses = keep_scores(clauses);
    }
    if let [(Occur::Must, _)] = clauses.as_slice() {
        return clauses.pop().expect("one").1;
    }
    Box::new(BooleanQuery::new(clauses))
}

/// Clauses beside a `/…/` clause that Tantivy may drop (an exclusion, or
/// an alternative of a `|`) where it verified no match in a segment: each
/// one without a `/…/` keeps its score where it matches everything
/// ([`KeepScore`], X-regex-tie-order). Left bare, it would make the whole
/// query everything too, which adds nothing to a query around it, so the
/// score would tell whether the `/…/` clause had verified a match there.
/// So no query that holds a `/…/` clause is ever a bare "everything": the
/// ones kept here aren't, a required `/…/` clause isn't, and nor is a
/// query built of those.
fn keep_scores(clauses: Vec<(Occur, Q)>) -> Vec<(Occur, Q)> {
    clauses
        .into_iter()
        .map(|(o, q)| {
            if o == Occur::MustNot || holds_regex(q.as_ref()) {
                (o, q)
            } else {
                (o, Box::new(KeepScore::new(q)) as Q)
            }
        })
        .collect()
}

/// Nests a conjunction's required clauses so that no `/…/` clause decides
/// the order their scores are added in (X-regex-tie-order). Tantivy adds
/// an intersection's scores cheapest clause first, a `/…/` clause costs
/// as many documents as it verified matches, and `f32` addition rounds by
/// order: with three clauses or more, a score's last bits, and so the
/// order of near-equal hits, would depend on how much was verified (every
/// candidate or only its [`Scope`](crate::regex_verify::Scope), one
/// lease's or an extended one). The clauses without one stay one flat
/// intersection, whose order is their own; each clause holding one then
/// joins in a pair, where either order gives the same sum.
fn pair_regexes(clauses: Vec<(Occur, Q)>) -> Vec<(Occur, Q)> {
    let required = clauses.iter().filter(|(o, _)| *o == Occur::Must).count();
    if required < 3 || !clauses.iter().any(|(o, q)| pairs(*o, q)) {
        return clauses;
    }
    let (required, mut out): (Vec<_>, Vec<_>) =
        clauses.into_iter().partition(|(o, _)| *o == Occur::Must);
    let (held, mut plain): (Vec<_>, Vec<_>) = required.into_iter().partition(|(o, q)| pairs(*o, q));
    if plain.len() > 1 {
        plain = vec![(Occur::Must, Box::new(BooleanQuery::new(plain)))];
    }
    for clause in held {
        if plain.len() == 2 {
            plain = vec![(Occur::Must, Box::new(BooleanQuery::new(plain)))];
        }
        plain.push(clause);
    }
    plain.append(&mut out);
    plain
}

/// Whether a clause is a required one that holds a `/…/` clause
/// ([`pair_regexes`]).
fn pairs(occur: Occur, q: &Q) -> bool {
    occur == Occur::Must && holds_regex(q.as_ref())
}

/// An unfielded word: required on `text` (or by its stem in the title),
/// plus its boosts on `name` and `title`.
fn any_word(word: &str, f: &Cx<'_>) -> Option<(Q, Q)> {
    let Some(toks) = f.phrases.word(word, tokenizer::tokenize(word), f.negated) else {
        return Some((Box::new(EmptyQuery), Box::new(EmptyQuery)));
    };
    if toks.is_empty() {
        return None;
    }
    let boost = BooleanQuery::new(vec![
        (
            Occur::Should,
            Box::new(BoostQuery::new(word_query(f.name, &toks, true), NAME_BOOST)) as Q,
        ),
        (
            Occur::Should,
            Box::new(BoostQuery::new(
                word_query(f.title, &toks, true),
                TITLE_BOOST,
            )),
        ),
    ]);
    Some((
        with_stem(word_query(f.text, &toks, false), &toks, f),
        Box::new(boost),
    ))
}

/// In the fallback tier (`f.stems`): `exact`, or the word's light stem
/// in `title_stem` when it's a single stemmable word. This is §8's
/// "plurals and suffixes" tier, scored as a constant below exact
/// matches. Otherwise just `exact`.
fn with_stem(exact: Q, toks: &[Tok], f: &Cx<'_>) -> Q {
    if !f.stems {
        return exact;
    }
    let units = units(toks);
    let [one] = units.as_slice() else {
        return exact;
    };
    let Some(stem) = crate::stem::light_stem(&one.text) else {
        return exact;
    };
    let by_stem = ConstScoreQuery::new(
        term(f.title_stem, &stem, IndexRecordOption::Basic),
        STEM_SCORE,
    );
    Box::new(BooleanQuery::new(vec![
        (Occur::Should, exact),
        (Occur::Should, Box::new(by_stem)),
    ]))
}

fn resolve(w: &When, now: i64) -> i64 {
    match w {
        When::Ago(s) => now.saturating_sub(*s),
        When::At(t) => *t,
    }
}

fn num_field(field: NumField, f: &Fields) -> Field {
    match field {
        NumField::Size => f.size,
        NumField::Files => f.files,
        NumField::Largest => f.largest,
        NumField::Piece => f.piece_len,
        NumField::Year => f.year,
        NumField::Season => f.season,
        NumField::Episode => f.episode,
        NumField::Junk => f.junk,
        NumField::Seeders | NumField::Leechers | NumField::Trackers | NumField::Dht => {
            unreachable!("hot columns aren't indexed")
        }
    }
}

fn fast_name(field: NumField) -> &'static str {
    match field {
        NumField::Size => "size",
        NumField::Files => "files",
        NumField::Largest => "largest",
        NumField::Piece => "piece_len",
        NumField::Junk => "junk",
        NumField::Year
        | NumField::Season
        | NumField::Episode
        | NumField::Seeders
        | NumField::Leechers
        | NumField::Trackers
        | NumField::Dht => unreachable!("not fast"),
    }
}

/// The hot column a count field reads.
pub(crate) fn hot_col(field: NumField) -> Option<Col> {
    Some(match field {
        NumField::Seeders => Col::Seeders,
        NumField::Leechers => Col::Leechers,
        NumField::Trackers => Col::Trackers,
        NumField::Dht => Col::Dht,
        _ => return None,
    })
}

/// Whether a clause reads what the index doesn't hold (hot columns, the
/// time of day), so it's always checked rather than searched.
fn always_lifted(n: &Node) -> bool {
    match n {
        Node::Range { field, .. } => field.is_hot(),
        Node::Date { field, .. } => *field == DateField::Seen,
        Node::TimeOfDay { .. } => true,
        // Combinations of them are one check too: `(seeders:>=5 |
        // trackers:>=3)` is checked on the candidates, not run as a
        // query that reads every document of the segment.
        Node::Or { of } | Node::And { of } => !of.is_empty() && of.iter().all(always_lifted),
        Node::Not { of } => always_lifted(of),
        _ => false,
    }
}

/// Whether a query reads the hot columns anywhere.
pub(crate) fn reads_hot(n: &Node) -> bool {
    match n {
        Node::And { of } | Node::Or { of } => of.iter().any(reads_hot),
        Node::Not { of } => reads_hot(of),
        Node::Range { field, .. } => field.is_hot(),
        Node::Date { field, .. } => *field == DateField::Seen,
        _ => false,
    }
}

/// Whether a query has a time-of-day clause (which depends on the zone).
pub(crate) fn has_time_of_day(n: &Node) -> bool {
    match n {
        Node::And { of } | Node::Or { of } => of.iter().any(has_time_of_day),
        Node::Not { of } => has_time_of_day(of),
        Node::TimeOfDay { .. } => true,
        _ => false,
    }
}

/// A category by name, or `None` for a name that isn't one (only
/// possible in AST JSON).
fn category(cat: &str) -> Option<Category> {
    Category::ALL.into_iter().find(|c| c.as_str() == cat)
}

fn share_name(by: ShareBy, cat: &str) -> Option<String> {
    category(cat).map(|c| share_field(by == ShareBy::Bytes, c))
}

/// Whether a top-level clause can be checked in the collector.
fn liftable(n: &Node, f: &Cx<'_>) -> bool {
    match n {
        Node::Range { field, .. } => field.is_fast() || field.is_hot(),
        Node::Date { .. } | Node::TimeOfDay { .. } => true,
        // `file:(ext:…)` and bucketed sizes are the torrent's own
        // terms, searched.
        Node::File { of } => !torrent_level(of, f),
        Node::Share { by, cat, .. } => share_name(*by, cat).is_some(),
        _ => false,
    }
}

/// A liftable node as a fast-field check.
fn fast_range(node: &Node, cx: &Cx<'_>, now: i64) -> Option<FastRange> {
    Some(match node {
        // The filter's own size: `filter_size` where a document has one,
        // else `size`.
        Node::Range {
            field: NumField::Size,
            lo,
            hi,
        } if cx.rule_sizes => FastRange::First {
            fields: ["filter_size", "size"],
            lo: lo.unwrap_or(0),
            hi: hi.unwrap_or(u64::MAX),
        },
        // And its own file count.
        Node::Range {
            field: NumField::Files,
            lo,
            hi,
        } if cx.rule_sizes => FastRange::First {
            fields: ["filter_files", "files"],
            lo: lo.unwrap_or(0),
            hi: hi.unwrap_or(u64::MAX),
        },
        Node::Range { field, lo, hi } if field.is_fast() => FastRange::U64 {
            field: fast_name(*field).to_owned(),
            lo: lo.unwrap_or(0),
            hi: hi.unwrap_or(u64::MAX),
            missing: None,
        },
        Node::Range { field, lo, hi } => FastRange::Hot {
            col: hot_col(*field)?,
            lo: lo.unwrap_or(0),
            hi: hi.unwrap_or(u64::MAX),
        },
        Node::Date {
            field: DateField::Discovered,
            from,
            to,
        } => FastRange::I64 {
            field: "discovered",
            lo: from.as_ref().map_or(i64::MIN, |w| resolve(w, now)),
            hi: to.as_ref().map_or(i64::MAX, |w| resolve(w, now)),
        },
        // Last seen is unix seconds in a u32 column; a bound before 1970
        // can't be met and one past 2106 is no bound.
        Node::Date {
            field: DateField::Seen,
            from,
            to,
        } => {
            let lo = from.as_ref().map_or(0, |w| resolve(w, now).max(0) as u64);
            let hi = match to.as_ref().map(|w| resolve(w, now)) {
                None => u64::MAX,
                Some(t) if t < 0 => return Some(nothing()),
                Some(t) => t as u64,
            };
            FastRange::Hot {
                col: Col::LastSeen,
                lo,
                hi,
            }
        }
        Node::TimeOfDay { from, to } => FastRange::TimeOfDay {
            from: *from,
            to: *to,
            offset: cx.utc_offset,
        },
        Node::Not { of } if always_lifted(of) => FastRange::Not(Box::new(fast_range(of, cx, now)?)),
        Node::Or { of } if always_lifted(node) => FastRange::Any(
            of.iter()
                .map(|n| fast_range(n, cx, now))
                .collect::<Option<_>>()?,
        ),
        Node::And { of } if always_lifted(node) => FastRange::All(
            of.iter()
                .map(|n| fast_range(n, cx, now))
                .collect::<Option<_>>()?,
        ),
        Node::Share { by, cat, lo, hi } => {
            let c = category(cat)?;
            let fld = match by {
                ShareBy::Count => cx.cat_count[c.index()],
                ShareBy::Bytes => cx.cat_bytes[c.index()],
            };
            FastRange::U64 {
                field: share_name(*by, cat)?,
                lo: u64::from(*lo),
                hi: u64::from(*hi),
                // Unwritten shares are 0, but a field the index lacks
                // matches nothing.
                missing: (fld != ABSENT).then_some(0),
            }
        }
        Node::File { of } if !torrent_level(of, cx) => FastRange::Ids { ids: cx.ids(of) },
        _ => return None,
    })
}

/// Whether a clause compiles to everything minus a few terms
/// (`verified:yes`, `network:bt`; see [`provenance`]), so like a negation
/// it shouldn't drive the query.
fn excludes_only(n: &Node) -> bool {
    match n {
        Node::Verified { any } => any.contains(&Verified::Yes),
        Node::Network { any } => any.contains(&Network::Bt),
        _ => false,
    }
}

/// The terms an [`excludes_only`] clause leaves out: it matches
/// everything without them.
fn excluded(n: &Node, f: &Cx<'_>) -> Vec<(Field, &'static str)> {
    match n {
        Node::Verified { any } => Verified::ALL
            .into_iter()
            .filter(|v| !any.contains(v))
            .map(|v| (f.verified, v.as_str()))
            .collect(),
        Node::Network { any } => Network::ALL
            .into_iter()
            .filter(|t| !any.contains(t))
            .map(|t| (f.network, t.as_str()))
            .collect(),
        _ => Vec::new(),
    }
}

/// Everything but the documents with any of `terms`.
fn all_but(terms: Vec<(Field, &'static str)>) -> Q {
    let mut clauses: Vec<(Occur, Q)> = vec![(Occur::Must, Box::new(AllQuery))];
    clauses.extend(
        terms
            .into_iter()
            .map(|(fld, t)| (Occur::MustNot, term(fld, t, IndexRecordOption::Basic))),
    );
    if clauses.len() == 1 {
        return Box::new(AllQuery);
    }
    Box::new(BooleanQuery::new(clauses))
}

/// Any of `terms` in `field`.
fn any_term<'t>(field: Field, terms: impl Iterator<Item = &'t str>) -> Q {
    let mut clauses: Vec<(Occur, Q)> = terms
        .map(|t| (Occur::Should, term(field, t, IndexRecordOption::Basic)))
        .collect();
    match clauses.len() {
        0 => Box::new(EmptyQuery),
        1 => clauses.pop().expect("one").1,
        _ => Box::new(BooleanQuery::new(clauses)),
    }
}

/// `verified:`, `source:` and `network:` (§18.6, SRC-3).
///
/// While the population contract backfills these fields, documents
/// indexed before SRC-3 carry none of them, and every one of those is a
/// stored, verified clearnet torrent: unverified and other-network items
/// are only ever indexed with their fields. So the values a backfill
/// would write are compiled as "not any other value": `verified:yes` is
/// everything but `verified:no` and `verified:imported`, `network:bt`
/// everything but the other tiers. `verified:imported` and `verified:no`
/// match their own terms. A document indexed before `imported` existed
/// says `yes` even for an import until the population walk rewrites it
/// (the `verified` generation 2, X-import-verified-no); the search says
/// so for a clause that takes one of `yes` and `imported` without the
/// other ([`Node::population_fields`]). They're complete on a partly backfilled index, and hiding
/// unverified items by default never hides a torrent the walk hasn't
/// reached. `source:` has no such complement: it matches only documents
/// that carry it, and the search reports the field while it's partial
/// ([`Node::population_fields`]).
fn provenance(node: &Node, f: &Cx<'_>) -> Q {
    match node {
        n if excludes_only(n) => all_but(excluded(n, f)),
        Node::Verified { any } => any_term(f.verified, any.iter().map(|v| v.as_str())),
        Node::Network { any } => any_term(f.network, any.iter().map(|n| n.as_str())),
        Node::Source { any } => any_term(f.source, any.iter().map(String::as_str)),
        _ => unreachable!("provenance clauses only"),
    }
}

/// A check nothing passes.
fn nothing() -> FastRange {
    FastRange::Hot {
        col: Col::LastSeen,
        lo: 1,
        hi: 0,
    }
}

/// A hot-column or time-of-day clause that has to select by itself.
fn checked(node: &Node, f: &Cx<'_>, now: i64) -> Q {
    Box::new(CheckQuery {
        range: fast_range(node, f, now).unwrap_or_else(nothing),
        hot: f.hot.cloned(),
    })
}

/// `None` for a clause that constrains nothing (a word with no tokens,
/// like a lone `-`), so `And` can drop it.
fn compile_opt(node: &Node, f: &Cx<'_>, now: i64) -> Option<Q> {
    compile_in(node, f, now, &[])
}

/// Whether a clause beside a `/…/` clause narrows what it verifies
/// (X-regex-lazy-verify): one the query runs as an index query that
/// answers the same on every pass over the snapshot, so a name it drops
/// stays dropped. Not one that reads the hot columns or the time of day
/// (they change between passes), a `file:(…)` or `sig:` clause (they're
/// resolved again by each compile), a prefix or fuzzy word (their own
/// expansion budget), or a facet's own clause: facet variants drop those,
/// and their counts reuse the search's verified matches only when they
/// keep every clause it verified within.
fn narrows(n: &Node) -> bool {
    fn indexed(n: &Node) -> bool {
        match n {
            Node::And { of } | Node::Or { of } => !of.is_empty() && of.iter().all(indexed),
            Node::Not { of } => indexed(of),
            Node::Word { .. }
            | Node::Phrase { .. }
            | Node::Near { .. }
            | Node::Ext { .. }
            | Node::Flag { .. }
            | Node::Hash { .. }
            | Node::Tag { .. }
            | Node::Share { .. } => true,
            Node::Range { field, .. } => !field.is_hot(),
            Node::Date { field, .. } => *field != DateField::Seen,
            _ => false,
        }
    }
    indexed(n)
        && !crate::facets::Facet::ALL
            .into_iter()
            .any(|facet| facet.owns(n))
}

/// What each of a conjunction's `siblings` gives the scope of a `/…/`
/// clause beside it ([`regex_scope`]): the sibling compiled once, when
/// it [`narrows`], and shared by every such clause (security review,
/// low 2: one compile a conjunction, not one a pattern). Nothing is
/// compiled when no sibling holds a `/…/` clause.
fn regex_level(siblings: &[&Node], f: &Cx<'_>, now: i64) -> Vec<Option<ScopeItem>> {
    if crate::regex_verify::eager() || !siblings.iter().any(|n| n.has_regex()) {
        return Vec::new();
    }
    siblings
        .iter()
        .map(|n| {
            if !narrows(n) {
                return None;
            }
            // A required sibling narrows in its widest form, with the
            // stem tier: a superset of what it keeps in either pass, so a
            // lease's exact pass verifies all its stem fallback needs, and
            // the fallback reuses that clause as it is (RX-1's "a wide
            // pass with no budget left can't replace the exact answer").
            // An excluded one narrows exactly, as every negation compiles.
            let (occur, of, cx) = match n {
                Node::Not { of } => (Occur::MustNot, &**of, f.exact()),
                n => (Occur::Must, *n, Cx { stems: true, ..*f }),
            };
            let query = compile_opt(of, &cx, now)?;
            // The key names what the compile depended on beyond the node:
            // `now` (the stem tier follows from the occur).
            Some(ScopeItem {
                occur,
                query: Arc::from(query),
                key: format!("{occur:?} {now} {of:?}").into(),
            })
        })
        .collect()
}

/// The scope a `/…/` clause in `me`, sibling `at` of its conjunction,
/// verifies within: `outer`, the scope around the conjunction, and each
/// other sibling's item in `level` ([`regex_level`]). Empty when `me`
/// holds no `/…/` clause. A match of the conjunction passes every
/// sibling, so a name one drops is never a result, whatever the pattern
/// says; `me` under `|` or `-` included.
fn regex_scope(
    level: &[Option<ScopeItem>],
    at: usize,
    me: &Node,
    outer: &[ScopeItem],
) -> Vec<ScopeItem> {
    if !me.has_regex() {
        return Vec::new();
    }
    let mut items = outer.to_vec();
    items.extend(
        level
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != at)
            .filter_map(|(_, item)| item.clone()),
    );
    items
}

/// [`compile_opt`], a `/…/` clause in `node` verifying within `scope`
/// ([`regex_scope`]).
fn compile_in(node: &Node, f: &Cx<'_>, now: i64, scope: &[ScopeItem]) -> Option<Q> {
    Some(match node {
        Node::All => Box::new(AllQuery),
        Node::And { of } => {
            let siblings: Vec<&Node> = of.iter().collect();
            let level = regex_level(&siblings, f, now);
            let mut clauses: Vec<(Occur, Q)> = Vec::new();
            for (i, n) in of.iter().enumerate() {
                let scope = regex_scope(&level, i, n, scope);
                match n {
                    Node::Not { of } => {
                        if let Some(q) = compile_in(of, &f.exact(), now, &scope) {
                            clauses.push((Occur::MustNot, q));
                        }
                    }
                    n => {
                        if let Some(q) = compile_in(n, f, now, &scope) {
                            push_must(&mut clauses, q);
                        }
                    }
                }
            }
            conjunction(clauses)
        }
        // Optional siblings narrow nothing: only the scope around them.
        Node::Or { of } => {
            let clauses: Vec<(Occur, Q)> = of
                .iter()
                .filter_map(|n| compile_in(n, f, now, scope))
                .map(|q| (Occur::Should, q))
                .collect();
            if clauses.is_empty() {
                return None;
            }
            if clauses.iter().any(|(_, q)| holds_regex(q.as_ref())) {
                return Some(Box::new(BooleanQuery::new(keep_scores(clauses))));
            }
            Box::new(BooleanQuery::new(clauses))
        }
        Node::Not { of } => {
            let q = compile_in(of, &f.exact(), now, scope)?;
            conjunction(vec![(Occur::MustNot, q)])
        }
        // Nested (under `|` or `-`): the boost stays inline.
        Node::Word {
            field: TextField::Any,
            word,
        } => {
            let (m, boost) = any_word(word, f)?;
            Box::new(BooleanQuery::new(vec![
                (Occur::Must, m),
                (Occur::Should, boost),
            ]))
        }
        Node::Word { field, word } => {
            let Some(toks) = f.phrases.word(word, tokenizer::tokenize(word), f.negated) else {
                return Some(Box::new(EmptyQuery));
            };
            if toks.is_empty() {
                return None;
            }
            let q = per_field(*field, f, |fld, positions| {
                word_query(fld, &toks, positions)
            });
            if *field == TextField::Title {
                with_stem(q, &toks, f)
            } else {
                q
            }
        }
        Node::Phrase { field, text } => {
            let Some(parts) =
                f.phrases
                    .parts(text.as_ptr(), units(&tokenizer::tokenize(text)), f.negated)
            else {
                return Some(Box::new(EmptyQuery));
            };
            if parts.is_empty() {
                return None;
            }
            per_field(phrase_field(*field), f, |fld, positions| {
                parts_query(fld, &parts, positions, 0)
            })
        }
        Node::Near { field, words, slop } => {
            let Some(parts) = f
                .phrases
                .parts(words.as_ptr().cast(), near_units(words), f.negated)
            else {
                return Some(Box::new(EmptyQuery));
            };
            if parts.is_empty() {
                return None;
            }
            per_field(phrase_field(*field), f, |fld, positions| {
                parts_query(fld, &parts, positions, *slop)
            })
        }
        Node::Prefix { field, prefix } => {
            let folded = folded_word(prefix)?;
            per_field(*field, f, |fld, _| {
                Box::new(PrefixQuery::new(fld, folded.clone()))
            })
        }
        Node::Fuzzy {
            field,
            word,
            distance,
        } => {
            let folded = folded_word(word)?;
            per_field(*field, f, |fld, _| {
                Box::new(FuzzyTermQuery::new(
                    Term::from_field_text(fld, &folded),
                    (*distance).min(2),
                    true,
                ))
            })
        }
        n if always_lifted(n) => checked(n, f, now),
        n @ Node::Range {
            field: NumField::Size | NumField::Files,
            ..
        } if f.rule_sizes => checked(n, f, now),
        Node::Range { field, lo, hi } => {
            let fld = num_field(*field, f);
            if fld == ABSENT {
                return Some(Box::new(EmptyQuery));
            }
            let bound = |v: &Option<u64>| match v {
                Some(v) => Bound::Included(Term::from_field_u64(fld, *v)),
                None => Bound::Unbounded,
            };
            Box::new(RangeQuery::new(bound(lo), bound(hi)))
        }
        // What the store serves under its core gate: by the `id` fast field.
        Node::IdAtMost { max } => {
            if f.id == ABSENT {
                return Some(Box::new(EmptyQuery));
            }
            Box::new(RangeQuery::new(
                Bound::Unbounded,
                Bound::Included(Term::from_field_u64(f.id, *max)),
            ))
        }
        Node::Date { from, to, .. } => {
            if f.discovered == ABSENT {
                return Some(Box::new(EmptyQuery));
            }
            let bound = |w: &Option<When>| match w {
                Some(w) => Bound::Included(Term::from_field_i64(f.discovered, resolve(w, now))),
                None => Bound::Unbounded,
            };
            Box::new(RangeQuery::new(bound(from), bound(to)))
        }
        Node::Ext { any } => {
            let clauses: Vec<(Occur, Q)> = any
                .iter()
                .map(|e| (Occur::Should, term(f.ext, e, IndexRecordOption::Basic)))
                .collect();
            Box::new(BooleanQuery::new(clauses))
        }
        Node::Flag { name, value } => {
            let q = if name == crate::doc::REMOTE_UNVERIFIED_TERM && !f.remote_terms {
                Box::new(BooleanQuery::new(vec![
                    (Occur::Should, term(f.flag, name, IndexRecordOption::Basic)),
                    (
                        Occur::Should,
                        term(
                            f.verified,
                            Verified::Imported.as_str(),
                            IndexRecordOption::Basic,
                        ),
                    ),
                ])) as Q
            } else {
                term(f.flag, name, IndexRecordOption::Basic)
            };
            if *value {
                q
            } else {
                Box::new(BooleanQuery::new(vec![
                    (Occur::Must, Box::new(AllQuery) as Q),
                    (Occur::MustNot, q),
                ]))
            }
        }
        Node::Tag { key, any } => {
            let mut clauses: Vec<(Occur, Q)> = any
                .iter()
                .map(|v| (Occur::Should, tag_term(f, *key, v)))
                .collect();
            match clauses.len() {
                0 => return None,
                1 => clauses.pop().expect("one").1,
                _ => Box::new(BooleanQuery::new(clauses)),
            }
        }
        Node::Verified { .. } | Node::Source { .. } | Node::Network { .. } => provenance(node, f),
        Node::Share { by, cat, lo, hi } => {
            let Some(c) = category(cat) else {
                return Some(Box::new(EmptyQuery));
            };
            let fld = match by {
                ShareBy::Count => f.cat_count[c.index()],
                ShareBy::Bytes => f.cat_bytes[c.index()],
            };
            if fld == ABSENT {
                return Some(Box::new(EmptyQuery));
            }
            let range = |lo: u8, hi: u8| -> Q {
                Box::new(RangeQuery::new(
                    Bound::Included(Term::from_field_u64(fld, u64::from(lo))),
                    Bound::Included(Term::from_field_u64(fld, u64::from(hi))),
                ))
            };
            match (*lo, *hi) {
                (lo, hi) if lo > hi => Box::new(EmptyQuery),
                // Shares of 0 aren't written: everything but the
                // torrents above the range.
                (0, 100..) => Box::new(AllQuery),
                (0, hi) => Box::new(BooleanQuery::new(vec![
                    (Occur::Must, Box::new(AllQuery) as Q),
                    (Occur::MustNot, range(hi + 1, 100)),
                ])),
                (lo, hi) => range(lo, hi),
            }
        }
        // A filter, scored as a file clause's id set is.
        Node::File { of } if torrent_level(of, f) => {
            Box::new(ConstScoreQuery::new(torrent_level_query(of, f, now)?, 1.0))
        }
        Node::File { of } => {
            let ids = f.ids(of);
            if ids.is_empty() {
                Box::new(EmptyQuery)
            } else {
                Box::new(IdsQuery::new(ids, f.doc_sets.cloned(), f.joins))
            }
        }
        Node::TimeOfDay { .. } => checked(node, f, now),
        // The trigram prefilter, then the stored name verified under the
        // time budget (`regex_verify`).
        Node::Regex { pattern } => {
            let trigram = (f.trigrams && f.name_trigram != ABSENT).then_some(f.name_trigram);
            let deadline = f.regex_deadline.unwrap_or_else(|| {
                let now = std::time::Instant::now();
                now.checked_add(crate::regex_verify::budget())
                    .unwrap_or(now)
            });
            let scope = crate::regex_verify::Scope::of(scope);
            // A lease's clause for the pattern: as it is when its scope
            // covers this one, else extended (`Shared::get`).
            let base = match f
                .regex_shared
                .and_then(|shared| shared.get(pattern, trigram, &scope))
            {
                Some(Kept::Same(kept)) => return Some(Box::new(kept)),
                Some(Kept::Base(base)) => Some(base),
                None => None,
            };
            Box::new(crate::regex_verify::RegexQuery::new(
                pattern,
                f.name,
                trigram,
                deadline,
                f.regex_permits.clone(),
                scope,
                base,
            ))
        }
        Node::Hash { hash } => match hex20(hash) {
            Some(hash) => hash_query(f.fields, &hash, ids_of(f.hashes, &hash)),
            None => Box::new(EmptyQuery),
        },
        Node::Sig { sig } => match (hex16(sig), hex20(sig)) {
            (Some(sig), _) => sig_term(f.fields, true, sig),
            (None, Some(hash)) => {
                let kept = f.refs.iter().find(|r| r.hash == hash);
                debug_assert!(kept.is_some(), "sig:<info hash> not in the query's refs");
                Box::new(match kept {
                    Some(r) => r.clone(),
                    None => SamePayload::new(hash, f, f.visible),
                })
            }
            _ => Box::new(EmptyQuery),
        },
    })
}

/// The ids `hash` resolved to; none when it isn't stored.
fn ids_of<'a>(hashes: &'a hashes::Resolved, hash: &Hash) -> &'a [u64] {
    hashes.get(hash).map_or(&[], Vec::as_slice)
}

/// The documents with info hash `hash`: by the index's own `hash` term
/// (before v10), else those with the `ids` the store gives it
/// ([`crate::hashes`]). An id term scores as a hash's did: both are held
/// by one document, without frequencies or norms.
pub(crate) fn hash_query(f: &Fields, hash: &Hash, ids: &[u64]) -> Q {
    if f.hash != ABSENT {
        return Box::new(TermQuery::new(
            Term::from_field_bytes(f.hash, hash),
            IndexRecordOption::Basic,
        ));
    }
    let mut terms: Vec<Q> = ids
        .iter()
        .map(|id| -> Q {
            Box::new(TermQuery::new(
                Term::from_field_u64(f.id, *id),
                IndexRecordOption::Basic,
            ))
        })
        .collect();
    match terms.len() {
        0 => Box::new(EmptyQuery),
        1 => terms.pop().expect("one term"),
        _ => Box::new(BooleanQuery::union(terms)),
    }
}

/// The documents with `sig` as either payload signature variant: their
/// `payload_sig`, or the one the padding flags alone give
/// (`payload_sig_flags`, v9), as CS-8a matches either. A field the index
/// lacks adds nothing. While a backfill fills them, only the documents
/// done so far: the search reports it partial
/// ([`Node::population_fields`]). Each term scores a constant,
/// [`SIG_OWN_SCORE`] above [`SIG_FLAGS_SCORE`], so torrents that hold
/// `sig` as their own rank above those that hold it only as their flags'
/// variant, however rare either is. Its own signature is a 32-bit term
/// checked against the 64-bit column in v10 ([`KeyQuery::sig`]); the
/// flags' variant, without a column, stays a 64-bit term. `with_flags`
/// false leaves the flags' variant out.
fn sig_term(f: &Fields, with_flags: bool, sig: u64) -> Q {
    let own = (f.sig_terms() != ABSENT).then(|| (KeyQuery::sig(f, sig), SIG_OWN_SCORE));
    let flags = (with_flags && f.payload_sig_flags != ABSENT).then(|| {
        let q: Q = Box::new(TermQuery::new(
            Term::from_field_u64(f.payload_sig_flags, sig),
            IndexRecordOption::Basic,
        ));
        (q, SIG_FLAGS_SCORE)
    });
    let mut terms: Vec<(Occur, Q)> = own
        .into_iter()
        .chain(flags)
        .map(|(q, score)| {
            let q: Q = Box::new(ConstScoreQuery::new(q, score));
            (Occur::Should, q)
        })
        .collect();
    match terms.len() {
        0 => Box::new(EmptyQuery),
        1 => terms.pop().expect("one term").1,
        _ => Box::new(BooleanQuery::new(terms)),
    }
}

/// What a `sig:` match by a torrent's own `payload_sig` scores.
const SIG_OWN_SCORE: f32 = 1.0;
/// What a `sig:` match by only the flags' variant scores: below
/// [`SIG_OWN_SCORE`].
const SIG_FLAGS_SCORE: f32 = 0.5;

/// `sig:<info hash>`, "same payload as this torrent": the torrent with
/// that hash, and every torrent whose `payload_sig` is its. The signature
/// is read when the query runs, from the snapshot it runs on, so a lease
/// pages one answer. A torrent whose document doesn't carry it yet (a
/// backfill hasn't reached it) or that has no content files matches only
/// itself: never nothing while it's indexed. An info hash no indexed
/// torrent has matches nothing.
///
/// **A withheld reference looks unknown** (B13's rule): the reference
/// counts only if it passes the request's own visibility clauses
/// (`visible`), so a torrent a filter rule hid, or an Adult one while
/// Adult is hidden, resolves to nothing, and the query then matches only
/// that torrent, which the same clauses remove: exactly what an unknown
/// hash answers.
#[derive(Debug, Clone)]
pub(crate) struct SamePayload {
    hash: Hash,
    /// The torrent with that hash ([`hash_query`]).
    own: Arc<dyn Query>,
    /// The index's fields: `payload_sig`'s column and its terms.
    fields: Fields,
    visible: Arc<Vec<Q>>,
    /// The last resolution and the snapshot it was made on, shared by
    /// every clone: the segment cache's key and the weight of one search
    /// resolve once, to the same answer.
    memo: Arc<Mutex<Option<Resolved>>>,
    /// Resolutions made, for tests.
    #[cfg(test)]
    resolves: Arc<std::sync::atomic::AtomicUsize>,
}

/// A searcher's segments and their deletions: what a resolution depends
/// on (the segment cache keys segments the same way).
type Snapshot = Vec<(tantivy::index::SegmentId, u32)>;
/// A resolution: the snapshot it was made on and the signature found.
type Resolved = (Snapshot, Option<u64>);

fn snapshot(searcher: &Searcher) -> Snapshot {
    searcher
        .segment_readers()
        .iter()
        .map(|r| (r.segment_id(), r.num_deleted_docs()))
        .collect()
}

/// One [`SamePayload`] per distinct `sig:<info hash>` in `node`, file
/// clauses included, each checked against the query's visibility clauses
/// (`visible`).
fn payload_refs(node: &Node, f: &Cx<'_>, visible: &[Q]) -> Vec<SamePayload> {
    fn walk(n: &Node, out: &mut Vec<[u8; 20]>) {
        match n {
            Node::Sig { sig } => {
                if let (None, Some(h)) = (hex16(sig), hex20(sig))
                    && !out.contains(&h)
                {
                    out.push(h);
                }
            }
            Node::And { of } | Node::Or { of } => of.iter().for_each(|n| walk(n, out)),
            Node::Not { of } | Node::File { of } => walk(of, out),
            _ => {}
        }
    }
    let mut hashes = Vec::new();
    walk(node, &mut hashes);
    hashes
        .into_iter()
        .map(|h| SamePayload::new(h, f, visible))
        .collect()
}

/// A clause the search adds for the request's visibility, in the shape
/// it adds it (`api::search::base_query`): `hidden:no`
/// ([`Node::without_hidden`]), `verified:yes,imported`
/// ([`Node::without_unverified`]) and `-type:adult` (Adult hidden), and
/// for an API key also `private:no`, `private_source:no` and no
/// `flag:remote_unverified` (X-search-key-view). The
/// user writing the same clause asks for the same thing.
fn visibility_clause(n: &Node) -> bool {
    match n {
        Node::Flag { name, value: false } => VISIBILITY_FLAGS.contains(&name.as_str()),
        Node::Verified { any } => {
            any.len() == Verified::SHOWN.len() && Verified::SHOWN.iter().all(|v| any.contains(v))
        }
        Node::Not { of } => matches!(
            &**of,
            Node::Tag { key: TagKey::Type, any } if any.len() == 1 && any[0] == "adult"
        ),
        _ => false,
    }
}

/// The flags a visibility clause leaves out ([`visibility_clause`]).
const VISIBILITY_FLAGS: [&str; 4] = [
    "hidden",
    "private",
    "private_source",
    crate::doc::REMOTE_UNVERIFIED_TERM,
];

impl SamePayload {
    fn new(hash: Hash, f: &Cx<'_>, visible: &[Q]) -> SamePayload {
        SamePayload {
            hash,
            own: hash_query(f.fields, &hash, ids_of(f.hashes, &hash)).into(),
            fields: *f.fields,
            visible: Arc::new(visible.iter().map(|q| q.box_clone()).collect()),
            memo: Arc::default(),
            #[cfg(test)]
            resolves: Arc::default(),
        }
    }

    /// [`Self::resolve`] on `searcher`, made once per snapshot: a second
    /// call on the same segments and deletions reads the first answer.
    pub(crate) fn resolved(&self, searcher: &Searcher) -> tantivy::Result<Option<u64>> {
        let at = snapshot(searcher);
        // Only a cache: a panic in another search leaves it usable.
        let mut memo = self
            .memo
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((seen, sig)) = memo.as_ref()
            && *seen == at
        {
            return Ok(*sig);
        }
        #[cfg(test)]
        self.resolves
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let sig = self.resolve(searcher)?;
        *memo = Some((at, sig));
        Ok(sig)
    }

    /// Resolutions made so far, by this reference and its clones.
    #[cfg(test)]
    pub(crate) fn resolves(&self) -> usize {
        self.resolves.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// The segment cache's key part for this reference on `searcher`:
    /// which documents of a segment match depends on the segment, its
    /// deletions and what the reference resolves to, nothing else.
    pub(crate) fn key_part(&self, searcher: &Searcher) -> tantivy::Result<String> {
        use std::fmt::Write;
        let mut part = String::from("@sig");
        for b in self.hash {
            let _ = write!(part, "{b:02x}");
        }
        match self.resolved(searcher)? {
            Some(sig) => {
                let _ = write!(part, "={sig:016x}");
            }
            None => part.push_str("=none"),
        }
        Ok(part)
    }

    /// The signature of the torrent with this hash in `searcher`'s
    /// snapshot, if it's indexed and its document carries one.
    fn resolve(&self, searcher: &Searcher) -> tantivy::Result<Option<u64>> {
        if self.fields.payload_sig == ABSENT {
            return Ok(None);
        }
        let own = self.own.box_clone();
        let reference = BooleanQuery::new(
            std::iter::once(own)
                .chain(self.visible.iter().map(|q| q.box_clone()))
                .map(|q| (Occur::Must, q))
                .collect(),
        );
        let name = searcher.schema().get_field_name(self.fields.payload_sig);
        // Usually one torrent; of two sharing the hash, the first found.
        let found = searcher.search(&reference, &tantivy::collector::DocSetCollector)?;
        let Some(addr) = found.into_iter().min() else {
            return Ok(None);
        };
        let seg = searcher.segment_reader(addr.segment_ord);
        Ok(seg
            .fast_fields()
            .column_opt::<u64>(name)?
            .and_then(|c| c.first(addr.doc_id)))
    }
}

impl Query for SamePayload {
    fn weight(&self, scoring: EnableScoring<'_>) -> tantivy::Result<Box<dyn Weight>> {
        let searcher = scoring.searcher().ok_or_else(|| {
            tantivy::TantivyError::InvalidArgument("sig: needs the searcher it runs on".into())
        })?;
        let own = self.own.box_clone();
        let q: Q = match self.resolved(searcher)? {
            Some(sig) => Box::new(BooleanQuery::new(vec![
                (Occur::Should, own),
                (Occur::Should, sig_term(&self.fields, false, sig)),
            ])),
            None => own,
        };
        q.weight(scoring)
    }
}

/// Phrases and NEAR need word order, which only `name` keeps at the
/// torrent level; file names get it with the file index (M3). An explicit
/// `path:"…"` still matches all of its words in the paths.
/// Adds a required clause to a conjunction, splicing in the clauses of a
/// conjunction it holds (required terms plus optional boosts), so the
/// required terms of every word form one flat intersection, which Tantivy
/// runs much faster than nested ones.
fn push_must(clauses: &mut Vec<(Occur, Q)>, q: Q) {
    if let Some(b) = q.downcast_ref::<BooleanQuery>() {
        let inner = b.clauses();
        let splice = inner.iter().any(|(o, _)| *o == Occur::Must)
            && inner
                .iter()
                .all(|(o, _)| matches!(o, Occur::Must | Occur::Should));
        if splice {
            for (occur, q) in inner {
                match occur {
                    Occur::Must => push_must(clauses, q.box_clone()),
                    _ => clauses.push((*occur, q.box_clone())),
                }
            }
            return;
        }
    }
    clauses.push((Occur::Must, q));
}

/// A `tag` term: `key:value`.
pub(crate) fn tag_term(f: &Fields, key: TagKey, value: &str) -> Q {
    term(
        f.tag,
        &format!("{}:{value}", key.as_str()),
        IndexRecordOption::Basic,
    )
}

fn phrase_field(field: TextField) -> TextField {
    match field {
        TextField::Any => TextField::Name,
        other => other,
    }
}

fn term(field: Field, text: &str, opt: IndexRecordOption) -> Q {
    if field == ABSENT {
        return Box::new(EmptyQuery);
    }
    Box::new(TermQuery::new(Term::from_field_text(field, text), opt))
}

/// Runs `build` for each field a text clause covers, boosted, as
/// alternatives. The bool says whether the field has positions.
fn per_field(field: TextField, f: &Fields, build: impl Fn(Field, bool) -> Q) -> Q {
    let targets: &[(Field, f32, bool)] = match field {
        TextField::Any => &[(f.name, NAME_BOOST, true), (f.path, PATH_BOOST, false)],
        TextField::Name => &[(f.name, 1.0, true)],
        TextField::Path => &[(f.path, 1.0, false)],
        TextField::Title => &[(f.title, 1.0, true)],
    };
    let build = |fld: Field, positions: bool| -> Q {
        if fld == ABSENT {
            Box::new(EmptyQuery)
        } else {
            build(fld, positions)
        }
    };
    if let [(fld, _, positions)] = targets {
        return build(*fld, *positions);
    }
    Box::new(BooleanQuery::new(
        targets
            .iter()
            .map(|(fld, boost, positions)| {
                (
                    Occur::Should,
                    Box::new(BoostQuery::new(build(*fld, *positions), *boost)) as Q,
                )
            })
            .collect(),
    ))
}

/// The matching units of one tokenized string, in order: each atom's
/// whole-word token where it has one (instead of its parts, which sit
/// inside its byte range), else its single part. Joined compounds are
/// left out.
pub(crate) fn units(toks: &[Tok]) -> Vec<Tok> {
    let mut out = Vec::new();
    let mut whole: Option<(usize, usize)> = None;
    for t in toks {
        match t.kind {
            TokKind::Whole => {
                whole = Some((t.from, t.to));
                out.push(t.clone());
            }
            TokKind::Part if whole.is_some_and(|(f, e)| t.from >= f && t.to <= e) => {}
            TokKind::Part => {
                whole = None;
                out.push(t.clone());
            }
            TokKind::Compound => {}
        }
    }
    out
}

/// One word: its units as a phrase (or all of them, in a field without
/// positions), or any compound it forms (`web-dl` ↔ `webdl`).
pub(crate) fn word_query(field: Field, toks: &[Tok], positions: bool) -> Q {
    let parts = units(toks);
    let mut alternatives: Vec<(Occur, Q)> = Vec::new();
    if !parts.is_empty() {
        alternatives.push((Occur::Should, parts_query(field, &parts, positions, 0)));
    }
    for c in toks.iter().filter(|t| t.kind == TokKind::Compound) {
        alternatives.push((
            Occur::Should,
            term(field, &c.text, IndexRecordOption::WithFreqs),
        ));
    }
    if alternatives.len() == 1 {
        return alternatives.pop().expect("one").1;
    }
    Box::new(BooleanQuery::new(alternatives))
}

/// Parts in order as a phrase (with `slop`), or all of them without
/// positions.
pub(crate) fn parts_query(field: Field, parts: &[Tok], positions: bool, slop: u32) -> Q {
    if field == ABSENT {
        return Box::new(EmptyQuery);
    }
    match parts {
        [one] => term(field, &one.text, IndexRecordOption::WithFreqs),
        many if positions => {
            let first = many[0].position;
            // Guarded: tantivy asserts in a phrase excluded with `-`.
            Box::new(SeekGuard::new(
                many.iter()
                    .map(|t| (t.position - first, Term::from_field_text(field, &t.text)))
                    .collect(),
                slop,
            ))
        }
        many => Box::new(BooleanQuery::new(
            many.iter()
                .map(|t| {
                    (
                        Occur::Must,
                        term(field, &t.text, IndexRecordOption::WithFreqs),
                    )
                })
                .collect(),
        )),
    }
}

/// A prefix or fuzzy word as it's indexed: its compound if it has one,
/// else its only part.
pub(crate) fn folded_word(word: &str) -> Option<String> {
    let toks = tokenizer::tokenize(word);
    toks.iter()
        .find(|t| t.kind == TokKind::Whole)
        .or_else(|| toks.iter().find(|t| t.kind == TokKind::Compound))
        .or_else(|| toks.first())
        .map(|t| t.text.clone())
}

pub(crate) fn regex_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if "\\.+*?()|[]{}^$#&-~".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// [`crate::query::SIG_DIGITS`] hex digits as the signature.
fn hex16(s: &str) -> Option<u64> {
    if s.len() != crate::query::SIG_DIGITS || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u64::from_str_radix(s, 16).ok()
}

pub(crate) fn hex20(s: &str) -> Option<[u8; 20]> {
    if s.len() != 40 {
        return None;
    }
    let mut out = [0u8; 20];
    for (i, pair) in s.as_bytes().chunks(2).enumerate() {
        let hi = (pair[0] as char).to_digit(16)?;
        let lo = (pair[1] as char).to_digit(16)?;
        out[i] = (hi * 16 + lo) as u8;
    }
    Some(out)
}

/// Whether the stem tier could change what `node` matches: it has a
/// positive single-word clause (unfielded or `title:`) with a light stem.
pub(crate) fn has_stem_alternative(node: &Node) -> bool {
    match node {
        Node::And { of } | Node::Or { of } => of.iter().any(has_stem_alternative),
        Node::Word {
            field: TextField::Any | TextField::Title,
            word,
        } => matches!(
            units(&tokenizer::tokenize(word)).as_slice(),
            [one] if crate::stem::light_stem(&one.text).is_some()
        ),
        _ => false,
    }
}

#[cfg(test)]
mod negated_tests {
    use super::*;

    fn inner(q: &str) -> Node {
        match crate::parse(q).unwrap() {
            Node::File { of } => *of,
            n => panic!("{n:?}"),
        }
    }

    /// One extension atom and negated words not on the title, in any
    /// order; nothing else (X-search-files-6).
    #[test]
    fn negated_words_takes_only_its_shape() {
        let n = negated_words(&inner("file:(ext:mkv,mp4 -path:sample)")).unwrap();
        assert_eq!(n.exts, ["mkv", "mp4"]);
        assert_eq!(n.words.len(), 1);
        let n = negated_words(&inner("file:(-sample -name:x ext:mkv)")).unwrap();
        assert_eq!(n.words.len(), 2);
        assert!(negated_words(&inner("file:((ext:a | ext:b) -x)")).is_some());
        for q in [
            "file:(ext:mkv)",
            "file:(-sample)",
            "file:(-a -b)",
            "file:(ext:mkv ext:mp4 -sample)",
            "file:(ext:mkv -title:sample)",
            "file:(ext:mkv -\"a sample\")",
            "file:(ext:mkv -samp*)",
            "file:(ext:mkv -sample size:>1MB)",
            "file:(ext:mkv sample)",
            "file:(ext:mkv -(a | b))",
        ] {
            // The parser refuses some of these already (`title:`).
            let Ok(Node::File { of }) = crate::parse(q) else {
                continue;
            };
            assert_eq!(negated_words(&of), None, "{q}");
        }
    }
}

#[cfg(test)]
mod regex_scope_tests {
    use crate::regex_verify::{eager_on_this_thread, scope_keys};

    /// Each `/…/` clause's scope, as the words of its keys' nodes.
    fn scopes(q: &str) -> Vec<Vec<String>> {
        let (index, _) = crate::testing::index_with(10, 1);
        let compiled = index.query(&crate::parse(q).unwrap(), 0);
        scope_keys(compiled.query.as_ref())
            .into_iter()
            .map(|keys| {
                keys.iter()
                    .map(|k| {
                        let occur = if k.starts_with("MustNot") { "-" } else { "" };
                        // The quoted word, or a range's field.
                        let word = k
                            .split('"')
                            .nth(1)
                            .or_else(|| k.split("field: ").nth(1)?.split(',').next())
                            .unwrap_or_else(|| panic!("{k}"))
                            .to_owned();
                        format!("{occur}{word}")
                    })
                    .collect::<std::collections::BTreeSet<_>>()
                    .into_iter()
                    .collect()
            })
            .collect()
    }

    /// X-regex-lazy-verify: a clause verifies within the clauses around
    /// it that every match passes and that answer the same on every
    /// pass: never a facet's own clause, a lifted range, a hot or
    /// prefix clause, another `/…/` clause or an optional sibling.
    #[test]
    fn a_regex_verifies_within_the_clauses_around_it() {
        let s = |v: &[&str]| v.iter().map(|w| (*w).to_owned()).collect::<Vec<_>>();
        assert_eq!(scopes("/x/"), [s(&[])]);
        assert_eq!(scopes("alpha /x/"), [s(&["alpha"])]);
        assert_eq!(
            scopes("alpha res:1080p -beta -/y/ /x/ seeders:>5 size:>5 gam*"),
            [s(&["-beta", "alpha"]), s(&["-beta", "alpha"])]
        );
        assert_eq!(scopes("(alpha /x/) | beta"), [s(&["alpha"])]);
        assert_eq!(scopes("alpha (/x/ | beta)"), [s(&["alpha"])]);
        assert_eq!(scopes("gamma -(alpha /x/)"), [s(&["alpha", "gamma"])]);
        assert_eq!(
            scopes(r#"(size:>5 "a b" /x/) | beta"#),
            [s(&["Size", "a b"])]
        );
        eager_on_this_thread(true);
        let eager = scopes("alpha -beta /x/");
        eager_on_this_thread(false);
        assert_eq!(eager, [s(&[])]);
    }
}
