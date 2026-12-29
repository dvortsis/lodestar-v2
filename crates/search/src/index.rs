//! The torrent and file indexes on disk, near-real-time indexing and
//! searching.
//!
//! Indexing follows the store in id order. Ids are allocated in the single
//! writer's transactions and committed in order, so "everything up to
//! the watermark is indexed" is all the state there is. Each index saves
//! its watermark in its own Tantivy commit payload, atomically with the
//! documents it covers: a crash can only lose work, never skip or
//! duplicate a torrent. If it strikes between the two commits, the next
//! catch-up brings the index that's behind up to the other.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, PoisonError, RwLock};

use lodestar_classify::{Composition, Record};
use lodestar_metainfo::InfoHash;
use lodestar_store::{Col, HotColumns, NEVER, Store};
use tantivy::collector::{Count, TopDocs};
use tantivy::directory::MmapDirectory;
use tantivy::query::{BooleanQuery, EnableScoring, Occur, Query, TermQuery};
use tantivy::schema::{Field, IndexRecordOption, Schema, Value};
use tantivy::{
    DocAddress, DocSet, Index, IndexReader, IndexWriter, ReloadPolicy, Searcher, TantivyDocument,
    Term,
};

use crate::compile;
use crate::doc::{DocEnrichment, TorrentDoc};
use crate::files::{self, FileFields};
use crate::filter::{FastRange, PostFilter};
use crate::hashes::{HashIds, Resolved};
use crate::lease::scan::{Pieces, score_top};
use crate::population::{self, Availability, FieldAvailability, Generations, PopState};
use crate::query::{Node, When};
use crate::retry_dir::Retrying;
use crate::schema::{self, Fields, SCHEMA_VERSION, TOKENIZER_VERSION};
use crate::sorted::{self, By, SegmentCache};
use crate::tokenizer::{NAME_TOKENIZER, NameTokenizer};

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[derive(Debug)]
pub enum Error {
    Tantivy(tantivy::TantivyError),
    Store(lodestar_store::Error),
    Io(std::io::Error),
    /// A file a cut-short commit left couldn't be cleared when a writer
    /// opened (X-index-enospc-recover). The live indexer retries the open.
    Unfinished(std::io::Error),
    /// The index's commit payload isn't ours.
    Corrupt(&'static str),
    /// Another process (or handle) is serving the index root.
    Locked(PathBuf),
    /// The index root's lock couldn't be taken at all, which some network
    /// shares (SMB, some NAS mounts) don't support.
    LockFailed {
        root: PathBuf,
        error: std::io::Error,
    },
    /// An older index kept serving during a rebuild takes no writes.
    ReadOnly,
    /// The search's [`CancelToken`](crate::CancelToken) was cancelled.
    Cancelled,
    /// The search ran out of its time budget.
    OutOfTime,
    /// The searcher lease a cursor names expired or never existed.
    LeaseExpired,
    /// A rebuild stopped, or didn't start, because the index's volume
    /// lacks the free space it needs (SEARCH-07): about `need` bytes,
    /// with `free` free.
    NoSpace {
        need: u64,
        free: u64,
    },
    /// A query with a `/…/` clause on an index built without its trigram
    /// field (`search.trigram` off, X-trigram-switch): refused rather
    /// than verified against every name.
    RegexOff,
    /// The query names an info hash and this index has nowhere to look it
    /// up ([`SearchIndex::with_hash_ids`]).
    NoHashes,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Tantivy(e) => write!(f, "index: {e}"),
            Error::Store(e) => e.fmt(f),
            Error::Io(e) => write!(f, "index directory: {e}"),
            Error::Unfinished(e) => write!(f, "index directory: clearing a cut-short commit: {e}"),
            Error::Corrupt(what) => write!(f, "corrupt index: {what}"),
            Error::Locked(root) => write!(f, "{} is in use by another instance", root.display()),
            Error::LockFailed { root, error } => write!(
                f,
                "can't lock {}: {error} (network shares may not support file locks; use a local disk for the index)",
                root.display()
            ),
            Error::ReadOnly => write!(f, "this index is read-only while it's rebuilt"),
            Error::Cancelled => write!(f, "the search was cancelled"),
            Error::OutOfTime => write!(f, "the search ran out of time"),
            Error::LeaseExpired => write!(f, "the searcher lease expired"),
            Error::NoSpace { need, free } => write!(
                f,
                "not enough free disk space to rebuild the search index: it needs about {} free \
                 and {} is free. Searching keeps working on the current index, but torrents found \
                 from now on may not be searchable until the rebuild finishes. Free some space on \
                 the disk that holds the index, then restart Lodestar to try again",
                crate::space::bytes_text(*need),
                crate::space::bytes_text(*free)
            ),
            Error::RegexOff => write!(
                f,
                "regex search is off on this server: its trigram index isn't built \
                 (search.trigram is off)"
            ),
            Error::NoHashes => write!(f, "this index has no store to look info hashes up in"),
        }
    }
}

impl std::error::Error for Error {}

impl From<tantivy::TantivyError> for Error {
    fn from(e: tantivy::TantivyError) -> Self {
        Error::Tantivy(e)
    }
}

impl From<lodestar_store::Error> for Error {
    fn from(e: lodestar_store::Error) -> Self {
        Error::Store(e)
    }
}

impl From<tantivy::directory::error::OpenDirectoryError> for Error {
    fn from(e: tantivy::directory::error::OpenDirectoryError) -> Self {
        Error::Tantivy(e.into())
    }
}

const PAYLOAD_PREFIX: &str = "lodestar-watermark:";

/// Below this many exact matches, a search also tries the stem tier
/// ([`SearchIndex::search_with_fallback`]). The second pass roughly
/// doubles the cost of only these queries; broad ones never pay for it.
pub const STEM_FALLBACK_BELOW: usize = 10;

/// The index directory for this build's schema and tokenizer, under
/// `root` (e.g. `data/index`).
pub fn index_dir(root: &Path) -> PathBuf {
    root.join(format!("v{SCHEMA_VERSION}-t{TOKENIZER_VERSION}"))
}

/// What a [`SearchIndex`]'s caches hold: the `file:(…)` id sets (an
/// 8 MiB budget, `files.rs`) and the browse cache's segment tops
/// (bounded in entries, `sorted.rs`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CacheUsage {
    pub file_set_entries: u64,
    /// Retained bytes, as the budget charges them.
    pub file_set_bytes: u64,
    pub browse_entries: u64,
    /// Estimated: keys and tops at capacity, plus the map's slots.
    pub browse_bytes: u64,
}

#[derive(Clone)]
pub struct SearchIndex {
    index: Index,
    reader: IndexReader,
    fields: Fields,
    cache: Arc<SegmentCache>,
    files: FileIndex,
    /// Swarm stats and last seen (§7), for filters, sorts and ranking.
    /// Without them, hot-column clauses match nothing and relevance is
    /// text only.
    hot: Option<Arc<HotColumns>>,
    weights: RankWeights,
    penalty: Option<Penalty>,
    /// Documents per parallel piece of a cold top-k ([`sorted`]).
    sort_piece: u32,
    /// An older index serving during a rebuild whose schema differs from
    /// this build's: its fields are mapped by name, and documents built
    /// for this schema can't be written to it.
    read_only: bool,
    /// The fields of [`SearchIndex::missing_fields`].
    missing: Arc<[String]>,
    /// Held by every clone, so [`SearchIndex::holders`] tells when the
    /// last one (a lease's included) is gone.
    holders: Arc<()>,
    /// The title FST beside this index (B7, `suggest::titles`).
    titles: Arc<crate::suggest::Titles>,
    /// The two indexes' mmap caches, pruned after each commit.
    mmaps: MmapCaches,
    /// The tracked fields' generations this index is built to.
    generations: Arc<Generations>,
    /// What the torrent and file indexes' latest commits record for the
    /// tracked fields, brought up to `generations`; the writer updates it
    /// at each commit ([`SearchIndex::availability`]).
    population: Arc<RwLock<PopView>>,
    /// The `/…/` verify permits (X-regex-permit): the process's pool,
    /// unless [`SearchIndex::with_regex_permits`] gave this index its own.
    regex_permits: Arc<crate::regex_permit::Permits>,
    /// Where `hash:` is resolved ([`crate::hashes`]).
    hash_ids: Option<Arc<dyn HashIds>>,
}

/// Tantivy's `MmapDirectory` (0.27) caches a weak entry for every file it
/// has ever mapped, keyed by path. Deleting a file leaves its entry, and
/// only `get_cache_info()` drops the dead ones, so without a prune every
/// commit's new segment files (and every merge's) stay in the map for the
/// life of the process: about 2 MiB/h at a live crawl's commit rate
/// (X-mmap-cache-prune). The directories are `Arc`s inside, so these
/// clones share the caches the indexes use.
#[derive(Clone)]
struct MmapCaches {
    /// The torrent and file indexes' directories; none for a RAM index.
    dirs: Arc<[MmapDirectory]>,
    /// Their roots, in the same order.
    roots: Arc<[PathBuf]>,
    /// Live mappings each cache kept at its latest prune.
    entries: Arc<[AtomicU64; 2]>,
    /// Off only for the regression test's and M1-exp's control.
    on: Arc<AtomicBool>,
}

impl MmapCaches {
    fn new(dirs: Vec<MmapDirectory>, roots: Vec<PathBuf>) -> MmapCaches {
        MmapCaches {
            dirs: dirs.into(),
            roots: roots.into(),
            entries: Arc::default(),
            on: Arc::new(AtomicBool::new(true)),
        }
    }

    /// Drops the entries of files no longer mapped. It takes each cache's
    /// write lock for a scan of its entries (a few hundred live files).
    fn prune(&self) {
        if !self.on.load(Ordering::Relaxed) {
            return;
        }
        for (dir, n) in self.dirs.iter().zip(self.entries.iter()) {
            n.store(dir.get_cache_info().mmapped.len() as u64, Ordering::Relaxed);
        }
    }
}

/// A per-torrent ranking multiplier in `0..=1`, by torrent id: the hook
/// for penalties computed outside the index, such as the scraper's
/// swarm-consistency check (§8: one tracker claiming a huge swarm that
/// nothing else sees).
pub type Penalty = Arc<dyn Fn(u64) -> f32 + Send + Sync>;

/// The phase-2 ranking priors (§8). Each multiplies the text score; the
/// defaults keep text relevance first and let swarm health and freshness
/// order near-ties.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RankWeights {
    /// `1 + seeders · ln(1 + s)`.
    pub seeders: f32,
    /// Seeders assumed for a torrent never scraped: neutral, between a
    /// dead swarm (0) and a live one, so new torrents aren't buried
    /// before their first scrape.
    pub unscraped_seeders: u32,
    /// `floor + (1 − floor) · ½^(age / half-life)` on the time since the
    /// torrent was last seen in the DHT.
    pub freshness_floor: f32,
    pub freshness_half_life_days: f32,
    /// `1 + trackers · min(t, cap) / cap`: a nudge for trackers reporting.
    pub trackers: f32,
    pub trackers_cap: u32,
    /// Trackers assumed for a torrent never scraped.
    pub unscraped_trackers: u32,
    /// `1 − junk · score / 100` (the junk score, 0–100).
    pub junk: f32,
}

impl Default for RankWeights {
    fn default() -> Self {
        RankWeights {
            seeders: 0.2,
            unscraped_seeders: 1,
            freshness_floor: 0.75,
            freshness_half_life_days: 30.0,
            trackers: 0.1,
            trackers_cap: 5,
            unscraped_trackers: 1,
            junk: 0.5,
        }
    }
}

/// How one hit's score was made (`?explain=1`): the text score times each
/// prior gives `score`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScoreParts {
    /// Phase 1 (BM25) plus the name and title boosts.
    pub text: f32,
    pub seeders: f32,
    pub freshness: f32,
    pub trackers: f32,
    pub junk: f32,
    pub penalty: f32,
    pub score: f32,
}

/// How an existing index can serve this build ([`SearchIndex::open_existing`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Compat {
    /// Same schema: it can keep following the store.
    Exact,
    /// Another schema, read by field name: it serves queries and takes
    /// no writes.
    ReadOnly,
}

/// Fields an index can't serve without: ids, names, words and dates.
/// Every schema since v1 has them.
const REQUIRED: [&str; 4] = ["id", "name", "text", "discovered"];
/// The file index's: what a clause's result is made of.
const FILE_REQUIRED: [&str; 2] = ["torrent", "index"];

/// Resolves this build's fields (in `from`) in an older index's schema
/// (`to`) by name. A field it lacks, or has with another value type,
/// becomes [`compile::ABSENT`] and its name is recorded.
struct Resolver<'a> {
    from: &'a Schema,
    to: &'a Schema,
    absent: std::cell::RefCell<Vec<String>>,
}

impl Resolver<'_> {
    fn get(&self, f: Field) -> Field {
        let entry = self.from.get_field_entry(f);
        let found = self.to.get_field(entry.name()).ok().filter(|g| {
            self.to.get_field_entry(*g).field_type().value_type() == entry.field_type().value_type()
        });
        found.unwrap_or_else(|| {
            self.absent.borrow_mut().push(entry.name().to_owned());
            compile::ABSENT
        })
    }
}

/// This build's fields resolved in another schema. The literal names
/// every field, so a new one can't be forgotten here.
fn resolve_fields(f: &Fields, r: &Resolver<'_>) -> Fields {
    let m = |f: Field| r.get(f);
    Fields {
        id: m(f.id),
        // Set by the caller from the index's own schema: v10's has none.
        hash: compile::ABSENT,
        name: m(f.name),
        path: m(f.path),
        text: m(f.text),
        ext: m(f.ext),
        flag: m(f.flag),
        size: m(f.size),
        filter_size: m(f.filter_size),
        files: m(f.files),
        filter_files: m(f.filter_files),
        largest: m(f.largest),
        piece_len: m(f.piece_len),
        discovered: m(f.discovered),
        metadata: m(f.metadata),
        title: m(f.title),
        title_stem: m(f.title_stem),
        tag: m(f.tag),
        year: m(f.year),
        season: m(f.season),
        episode: m(f.episode),
        release_year: m(f.release_year),
        junk: m(f.junk),
        cat_count: f.cat_count.map(m),
        cat_bytes: f.cat_bytes.map(m),
        verified: m(f.verified),
        source: m(f.source),
        network: m(f.network),
        payload_sig: m(f.payload_sig),
        payload_sig_key: m(f.payload_sig_key),
        payload_sig_flags: m(f.payload_sig_flags),
        group_key: m(f.group_key),
        group_minhash: m(f.group_minhash),
        name_trigram: m(f.name_trigram),
        file_bucket: m(f.file_bucket),
        file_ext_bucket: m(f.file_ext_bucket),
        title_identity: m(f.title_identity),
        // Decided by the caller from the index's own schema
        // ([`narrow_keys`]).
        narrow_keys: f.narrow_keys,
    }
}

/// Whether an index with `schema` holds v10's 32-bit key terms: whether
/// it has `payload_sig_key`. Before v10 `payload_sig`, `title_identity`
/// and `group_minhash` hold full 64-bit terms, and `payload_sig` is its
/// own term.
fn narrow_keys(schema: &Schema) -> bool {
    schema.get_field("payload_sig_key").is_ok()
}

/// The info-hash terms of an index with `schema`: before v10, its `hash`
/// field; [`compile::ABSENT`] since.
fn hash_terms(schema: &Schema) -> Field {
    schema
        .get_field("hash")
        .ok()
        .filter(|f| {
            schema.get_field_entry(*f).field_type().value_type() == tantivy::schema::Type::Bytes
        })
        .unwrap_or(compile::ABSENT)
}

fn resolve_file_fields(f: &FileFields, r: &Resolver<'_>) -> FileFields {
    let m = |f: Field| r.get(f);
    FileFields {
        torrent: m(f.torrent),
        index: m(f.index),
        name: m(f.name),
        dir: m(f.dir),
        ext: m(f.ext),
        size: m(f.size),
        size_bucket: m(f.size_bucket),
        category: m(f.category),
        pieces_root: m(f.pieces_root),
    }
}

/// The file index (§8, [`crate::files`]), in the `files` directory
/// inside the torrent index's.
#[derive(Clone)]
struct FileIndex {
    index: Index,
    reader: IndexReader,
    fields: FileFields,
    cache: Arc<files::FileSetCache>,
    /// The file clauses' torrent-index documents, across searches.
    docs: Arc<files::DocSetCache>,
}

/// What an index's latest commit payload records:
/// `lodestar-watermark:{id};reindex:{seq};pop:{population}`. Indexes
/// from before `reindex:` (v1) or `pop:` (v6, SB-6) lack those parts.
#[derive(Debug, Default)]
struct Payload {
    last_id: i64,
    reindex_seq: i64,
    /// `None` without a `pop:` part, or with no commit at all.
    population: Option<PopState>,
    /// Whether the index has any commit of ours.
    committed: bool,
}

fn payload_of(index: &Index) -> Result<Payload> {
    let Some(p) = index.load_metas()?.payload else {
        return Ok(Payload::default());
    };
    let bad = || Error::Corrupt("unknown commit payload");
    let rest = p.strip_prefix(PAYLOAD_PREFIX).ok_or_else(bad)?;
    let (rest, population) = match rest.split_once(";pop:") {
        Some((rest, pop)) => (rest, Some(PopState::decode(pop).ok_or_else(bad)?)),
        None => (rest, None),
    };
    let (id, seq) = match rest.split_once(";reindex:") {
        Some((id, seq)) => (id, seq),
        None => (rest, "0"),
    };
    Ok(Payload {
        last_id: id.parse().map_err(|_| bad())?,
        reindex_seq: seq.parse().map_err(|_| bad())?,
        population,
        committed: true,
    })
}

fn watermarks_of(index: &Index) -> Result<(i64, i64)> {
    let p = payload_of(index)?;
    Ok((p.last_id, p.reindex_seq))
}

/// An index's population state brought up to `gens`: a new index (no
/// commit of ours) is complete at them, since this build writes all it
/// will hold; a committed one keeps what it recorded, and a field at
/// another generation, or not recorded (an index from before `pop:`),
/// is backfilled over every torrent it holds.
fn population_of(p: &Payload, gens: &Generations, side: population::Side) -> PopState {
    if !p.committed {
        return PopState::fresh(gens, side);
    }
    let mut state = p.population.clone().unwrap_or_default();
    state.reconcile(gens, side, p.last_id);
    state
}

/// Bytes by (component, field) across an index's live segments, largest
/// first.
pub(crate) fn space_by_field(reader: &IndexReader) -> Result<Vec<(String, u64)>> {
    let mut totals: std::collections::BTreeMap<String, u64> = Default::default();
    let searcher = reader.searcher();
    for seg in searcher.segment_readers() {
        let u = seg.space_usage().map_err(Error::Io)?;
        let parts = [
            ("terms", u.termdict()),
            ("postings", u.postings()),
            ("positions", u.positions()),
            ("fast", u.fast_fields()),
            ("norms", u.fieldnorms()),
        ];
        for (component, per_field) in parts {
            for f in per_field.fields() {
                *totals
                    .entry(format!("{component} {}", f.field_name()))
                    .or_default() += f.total().get_bytes();
            }
        }
        *totals.entry("docstore".into()).or_default() += u.store().total().get_bytes();
    }
    let mut out: Vec<(String, u64)> = totals.into_iter().collect();
    out.sort_by_key(|e| std::cmp::Reverse(e.1));
    Ok(out)
}

/// Segments searched in parallel, and the name tokenizer registered.
fn prepare(index: &mut Index) -> Result<IndexReader> {
    // Broad queries visit every match, so searching segments in parallel
    // is most of the latency budget at 10M (§16).
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get().min(SEARCH_THREADS));
    if threads > 1 {
        index.set_multithread_executor(threads)?;
    }
    index
        .tokenizers()
        .register(NAME_TOKENIZER, NameTokenizer::default());
    index
        .tokenizers()
        .register(schema::TRIGRAM_TOKENIZER, schema::trigram_analyzer());
    Ok(index
        .reader_builder()
        .reload_policy(ReloadPolicy::Manual)
        .try_into()?)
}

impl std::fmt::Debug for SearchIndex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SearchIndex").finish_non_exhaustive()
    }
}

/// One result.
#[derive(Debug, Clone, PartialEq)]
pub struct Hit {
    pub id: u64,
    pub score: f32,
}

/// Result order. Relevance is phase-1 BM25, re-ranked in phase 2 with the
/// name boosts and, with hot columns, the swarm and freshness priors (§8).
/// Never-scraped torrents sort after every scraped one, either way.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Sort {
    #[default]
    Relevance,
    Discovered {
        desc: bool,
    },
    Size {
        desc: bool,
    },
    Files {
        desc: bool,
    },
    Seeders {
        desc: bool,
    },
    Leechers {
        desc: bool,
    },
    Trackers {
        desc: bool,
    },
    /// Last seen in the DHT.
    Seen {
        desc: bool,
    },
}

/// A query ready to run: the Tantivy query, plus top-level ranges that
/// the collector checks against fast fields (see `filter`).
pub struct Compiled {
    pub(crate) query: Box<dyn Query>,
    pub(crate) filters: Vec<FastRange>,
    /// Scores added to the phase-1 candidates (name boosts).
    pub(crate) boosts: Option<Box<dyn Query>>,
    /// Identifies the query for the segment cache.
    pub(crate) key: String,
    /// The search time (unix seconds), for freshness.
    pub(crate) now: i64,
    /// The query reads hot columns, so cached results expire with them.
    pub(crate) reads_hot: bool,
    /// The hot columns its swarm clauses, sorts and priors read.
    pub(crate) hot: Option<Arc<HotColumns>>,
    /// It has a `/…/` clause, which may stop partway: its per-segment
    /// tops aren't kept in the segment cache (`sorted`).
    pub(crate) regex: bool,
    /// Its `sig:<info hash>` references, which resolve against the whole
    /// snapshot searched: the segment cache keys on what each resolves to
    /// there (`sorted::cache_key`, SEARCH-02).
    pub(crate) refs: Vec<compile::SamePayload>,
    /// What its info hashes resolved to; also part of `key`. A lease's
    /// later passes reuse it ([`How`]).
    pub(crate) hashes: Arc<Resolved>,
    /// Its file clauses' per-segment document sets, dropped when the last
    /// pass running over them ends ([`Compiled::pass`]).
    pub(crate) joins: files::Joins,
    /// How a relevance scan cuts segments for the search threads. The
    /// query's, so every page of a lease scans alike.
    pub(crate) pieces: Pieces,
}

/// How a compile departs from a search's own: what it takes from an
/// earlier compile on the same snapshot, and whose sizes it reads.
#[derive(Clone, Copy, Default)]
pub(crate) struct How<'a> {
    /// An earlier compile's verified `/…/` clauses.
    pub regex: Option<&'a crate::regex_verify::Shared>,
    /// What an earlier compile's info hashes resolved to.
    pub hashes: Option<&'a Resolved>,
    /// `size:` and `files:` read the filter's own ([`Fields::filter_size`],
    /// [`Fields::filter_files`]).
    pub rule_sizes: bool,
}

impl Compiled {
    /// Drops the document sets its file clauses hold, unless a pass is
    /// running ([`Compiled::pass`]; the last to end drops them). A lease
    /// calls it once its count is taken, and every later pass holds a
    /// guard, so a kept lease holds none (X-search-load-10m): the sets
    /// are a bitset over each segment, which no lease budget counts.
    pub(crate) fn release_joins(&self) {
        self.joins.release();
    }

    /// Holds the sets for one pass: they're dropped when the last guard
    /// running goes, so a pass nested in another, or one running beside
    /// it on the same lease, never loses them partway.
    pub(crate) fn pass(&self) -> PassGuard<'_> {
        self.joins.enter();
        PassGuard(self)
    }
}

/// Ends a pass over a compiled query's file-clause sets when it goes
/// ([`Compiled::pass`]).
pub(crate) struct PassGuard<'a>(&'a Compiled);

impl Drop for PassGuard<'_> {
    fn drop(&mut self) {
        self.0.joins.exit();
    }
}

impl std::fmt::Debug for Compiled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Compiled")
            .field("query", &self.query)
            .field("filters", &self.filters)
            .field("boosts", &self.boosts)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Results {
    pub hits: Vec<Hit>,
    /// Exact number of matches.
    pub total: usize,
    /// One per hit when asked for ([`SearchIndex::search_page_explained`])
    /// and the order is relevance; empty otherwise.
    pub explain: Vec<ScoreParts>,
}

/// Whether `node` has a date relative to now.
pub(crate) fn relative(node: &Node) -> bool {
    match node {
        Node::And { of } | Node::Or { of } => of.iter().any(relative),
        Node::Not { of } => relative(of),
        Node::Date { from, to, .. } => [from, to].iter().any(|w| matches!(w, Some(When::Ago(_)))),
        _ => false,
    }
}

/// Phase-1 candidates re-ranked for a relevance page: four pages of 50.
/// §8 sketched ~1,000; at 10M torrents a window that size costs about a
/// quarter of the keyword budget in top-k upkeep alone (§16).
pub(crate) const RERANK_WINDOW: usize = 200;

/// The swarm and freshness priors for phase 2.
pub(crate) struct Priors<'a> {
    hot: &'a HotColumns,
    weights: &'a RankWeights,
    now: i64,
    penalty: Option<&'a Penalty>,
}

impl Priors<'_> {
    /// The multipliers for torrent `id` with junk score `junk`, into
    /// `parts` (whose `text` is already set).
    fn apply(&self, id: u64, junk: Option<u64>, parts: &mut ScoreParts) {
        let w = self.weights;
        let hot = |c| Some(self.hot.get(c, id)).filter(|v| *v != NEVER);
        let s = hot(Col::Seeders).unwrap_or(w.unscraped_seeders);
        parts.seeders = 1.0 + w.seeders * (1.0 + s as f32).ln();
        // Unknown last seen counts as one half-life ago.
        let age_days = hot(Col::LastSeen).map_or(w.freshness_half_life_days, |t| {
            (self.now - i64::from(t)).max(0) as f32 / 86_400.0
        });
        let decay = 0.5f32.powf(age_days / w.freshness_half_life_days.max(f32::MIN_POSITIVE));
        parts.freshness = w.freshness_floor + (1.0 - w.freshness_floor) * decay;
        let t = hot(Col::Trackers).unwrap_or(w.unscraped_trackers);
        let cap = w.trackers_cap.max(1);
        parts.trackers = 1.0 + w.trackers * t.min(cap) as f32 / cap as f32;
        parts.junk = 1.0 - w.junk * junk.unwrap_or(0).min(100) as f32 / 100.0;
        parts.penalty = self.penalty.map_or(1.0, |p| p(id).clamp(0.0, 1.0));
        parts.score = parts.text
            * parts.seeders
            * parts.freshness
            * parts.trackers
            * parts.junk
            * parts.penalty;
    }
}

/// Phase 2 (§8): adds each candidate's score under `boosts`, multiplies
/// in the `priors`, and sorts best first, ties by address.
pub(crate) fn rerank(
    searcher: &Searcher,
    boosts: Option<&dyn Query>,
    priors: Option<&Priors<'_>>,
    hits: Vec<(f32, DocAddress)>,
) -> Result<Vec<(DocAddress, ScoreParts)>> {
    let weight = boosts
        .map(|b| b.weight(EnableScoring::enabled_from_searcher(searcher)))
        .transpose()?;
    let mut hits: Vec<(DocAddress, ScoreParts)> = hits
        .into_iter()
        .map(|(score, addr)| {
            let parts = ScoreParts {
                text: score,
                seeders: 1.0,
                freshness: 1.0,
                trackers: 1.0,
                junk: 1.0,
                penalty: 1.0,
                score,
            };
            (addr, parts)
        })
        .collect();
    hits.sort_unstable_by_key(|(a, _)| *a);
    let mut i = 0;
    while i < hits.len() {
        let seg = hits[i].0.segment_ord;
        let reader = searcher.segment_reader(seg);
        let mut scorer = weight.as_ref().map(|w| w.scorer(reader, 1.0)).transpose()?;
        let columns = match priors {
            Some(_) => {
                let fast = reader.fast_fields();
                Some((fast.u64("id")?, fast.u64("junk").ok()))
            }
            None => None,
        };
        while let Some((addr, parts)) = hits.get_mut(i).filter(|(a, _)| a.segment_ord == seg) {
            if let Some(scorer) = &mut scorer {
                if scorer.doc() < addr.doc_id {
                    scorer.seek(addr.doc_id);
                }
                if scorer.doc() == addr.doc_id {
                    parts.text += scorer.score();
                }
            }
            parts.score = parts.text;
            if let (Some(p), Some((ids, junk))) = (priors, &columns)
                && let Some(id) = ids.first(addr.doc_id)
            {
                let junk = junk.as_ref().and_then(|j| j.first(addr.doc_id));
                p.apply(id, junk, parts);
            }
            i += 1;
        }
    }
    hits.sort_by(|a, b| b.1.score.total_cmp(&a.1.score).then(a.0.cmp(&b.0)));
    Ok(hits)
}

/// The fast field a sort orders by, and whether it's signed.
pub(crate) fn sort_field(sort: Sort) -> Option<(&'static str, bool)> {
    match sort {
        Sort::Relevance => None,
        Sort::Discovered { .. } => Some(("discovered", true)),
        Sort::Size { .. } => Some(("size", false)),
        Sort::Files { .. } => Some(("files", false)),
        // Hot columns, not index fields.
        Sort::Seeders { .. }
        | Sort::Leechers { .. }
        | Sort::Trackers { .. }
        | Sort::Seen { .. } => None,
    }
}

/// Segments searched at once, at most: the §3 targets assume 4 cores.
pub const SEARCH_THREADS: usize = 4;

impl SearchIndex {
    /// Opens the index in `dir`, creating it if absent.
    pub fn open(dir: &Path) -> Result<SearchIndex> {
        SearchIndex::open_wrapped(dir, |d, _| Retrying::new(d))
    }

    /// [`SearchIndex::open`], failing each delete that `fault` returns true
    /// for; it's given the file's whole path (PK-win-soak-ci's
    /// fault-injection test).
    #[cfg(test)]
    pub(crate) fn open_with_delete_fault(
        dir: &Path,
        fault: crate::retry_dir::PathFault,
    ) -> Result<SearchIndex> {
        SearchIndex::open_wrapped(dir, |d, root| {
            let (f, root) = (fault.clone(), root.to_path_buf());
            Retrying::new(d).with_delete_fault(crate::retry_dir::PathFault(Arc::new(move |p| {
                (f.0)(&root.join(p))
            })))
        })
    }

    /// [`SearchIndex::open`], each new file `fault` returns true for (given
    /// its whole path) created and then failing as on a full disk.
    #[cfg(test)]
    pub(crate) fn open_with_write_fault(
        dir: &Path,
        fault: crate::retry_dir::PathFault,
    ) -> Result<SearchIndex> {
        SearchIndex::open_wrapped(dir, |d, root| {
            let (f, root) = (fault.clone(), root.to_path_buf());
            Retrying::new(d).with_write_fault(crate::retry_dir::PathFault(Arc::new(move |p| {
                (f.0)(&root.join(p))
            })))
        })
    }

    /// Opens the index in `dir`, each directory wrapped by `wrap` (given
    /// its root). The prune keeps its own clones of the two
    /// `MmapDirectory`s, which share their caches with the wrapped ones.
    fn open_wrapped(
        dir: &Path,
        wrap: impl Fn(MmapDirectory, &Path) -> Retrying<MmapDirectory>,
    ) -> Result<SearchIndex> {
        let files_dir = dir.join("files");
        std::fs::create_dir_all(&files_dir).map_err(Error::Io)?;
        let (schema, fields) = schema::build();
        let (main, file) = (MmapDirectory::open(dir)?, MmapDirectory::open(&files_dir)?);
        let index = Index::builder()
            .schema(schema)
            .settings(schema::settings())
            .open_or_create(wrap(main.clone(), dir))?;
        let (file_schema, file_fields) = files::schema();
        let file_index = Index::builder()
            .schema(file_schema)
            .settings(files::settings())
            .open_or_create(wrap(file.clone(), &files_dir))?;
        let roots = vec![dir.to_path_buf(), files_dir];
        let mut s = SearchIndex::wrap(
            index,
            fields,
            file_index,
            file_fields,
            vec![main, file],
            roots,
        )?;
        s.titles = Arc::new(crate::suggest::Titles::at(
            dir.join(crate::suggest::titles::TITLES_DIR),
        ));
        Ok(s)
    }

    /// Opens the existing index in `dir` with the schema it was built
    /// with, for serving while a newer one is built. Fields this build
    /// added (or retyped) are absent there: clauses on them match nothing
    /// and sorts on them are skipped ([`SearchIndex::missing_fields`]).
    /// `None` when it lacks a field no search works without, which is a
    /// schema mismatch; an error opening it is just an error.
    pub(crate) fn open_existing(dir: &Path) -> Result<Option<(SearchIndex, Compat)>> {
        let main = MmapDirectory::open(dir)?;
        let file = MmapDirectory::open(dir.join("files"))?;
        let index = Index::open(Retrying::new(main.clone()))?;
        let file_index = Index::open(Retrying::new(file.clone()))?;
        let (schema, fields) = schema::build();
        let (file_schema, file_fields) = files::schema();
        let compat = if index.schema() == schema && file_index.schema() == file_schema {
            Compat::Exact
        } else {
            Compat::ReadOnly
        };
        let (old, old_files) = (index.schema(), file_index.schema());
        let r = Resolver {
            from: &schema,
            to: &old,
            absent: Default::default(),
        };
        let mut fields = resolve_fields(&fields, &r);
        fields.narrow_keys = narrow_keys(&old);
        fields.hash = hash_terms(&old);
        let fr = Resolver {
            from: &file_schema,
            to: &old_files,
            absent: Default::default(),
        };
        let file_fields = resolve_file_fields(&file_fields, &fr);
        let mut absent = r.absent.into_inner();
        // v10's fields are never reported: an older index's `payload_sig`
        // is its own term, which `sig:` reads there (an index without
        // `payload_sig` already reports that), and without `filter_size` a
        // rule reads `size`.
        absent.retain(|n| !schema::V10_FIELDS.contains(&n.as_str()));
        let file_absent = fr.absent.into_inner();
        if absent.iter().any(|n| REQUIRED.contains(&n.as_str()))
            || file_absent
                .iter()
                .any(|n| FILE_REQUIRED.contains(&n.as_str()))
        {
            return Ok(None);
        }
        let roots = vec![dir.to_path_buf(), dir.join("files")];
        let mut s = SearchIndex::wrap(
            index,
            fields,
            file_index,
            file_fields,
            vec![main, file],
            roots,
        )?;
        s.titles = Arc::new(crate::suggest::Titles::at(
            dir.join(crate::suggest::titles::TITLES_DIR),
        ));
        s.read_only = compat == Compat::ReadOnly;
        if s.read_only {
            s.population = Arc::new(RwLock::new(PopView::new(
                read_only_population(&s.index, &s.files.index)?,
                last_ids(&s.index, &s.files.index)?,
            )));
        }
        s.missing = absent
            .into_iter()
            .chain(file_absent.into_iter().map(|n| format!("file.{n}")))
            .collect();
        Ok(Some((s, compat)))
    }

    /// The torrent index and its reader, for tests that write raw
    /// documents.
    #[cfg(test)]
    pub(crate) fn raw(&self) -> (&Index, &IndexReader) {
        (&self.index, &self.reader)
    }

    /// The file index and its reader, for tests that write raw file
    /// documents.
    #[cfg(test)]
    pub(crate) fn raw_files(&self) -> (&Index, &IndexReader) {
        (&self.files.index, &self.files.reader)
    }

    /// The file index's fields, for tests.
    #[cfg(test)]
    pub(crate) fn file_fields(&self) -> &FileFields {
        &self.files.fields
    }

    /// A RAM index, for tests.
    pub fn in_memory() -> Result<SearchIndex> {
        let (schema, fields) = schema::build();
        let (file_schema, file_fields) = files::schema();
        SearchIndex::wrap(
            Index::builder()
                .schema(schema)
                .settings(schema::settings())
                .create_in_ram()?,
            fields,
            Index::builder()
                .schema(file_schema)
                .settings(files::settings())
                .create_in_ram()?,
            file_fields,
            Vec::new(),
            Vec::new(),
        )
    }

    fn wrap(
        mut index: Index,
        fields: Fields,
        mut file_index: Index,
        file_fields: FileFields,
        mmaps: Vec<MmapDirectory>,
        roots: Vec<PathBuf>,
    ) -> Result<SearchIndex> {
        let reader = prepare(&mut index)?;
        let file_reader = prepare(&mut file_index)?;
        let mmaps = MmapCaches::new(mmaps, roots);
        // Opening read every live segment's files: start from them.
        mmaps.prune();
        let generations = Arc::new(Generations::current());
        let population = Arc::new(RwLock::new(PopView::new(
            read_population(&index, &file_index, &generations)?,
            last_ids(&index, &file_index)?,
        )));
        Ok(SearchIndex {
            index,
            reader,
            fields,
            cache: Arc::default(),
            files: FileIndex {
                index: file_index,
                reader: file_reader,
                fields: file_fields,
                cache: Arc::default(),
                docs: Arc::default(),
            },
            hot: None,
            weights: RankWeights::default(),
            penalty: None,
            sort_piece: sorted::PIECE_DOCS,
            read_only: false,
            missing: Arc::new([]),
            holders: Arc::default(),
            titles: Arc::default(),
            mmaps,
            generations,
            population,
            regex_permits: crate::regex_permit::shared(),
            hash_ids: None,
        })
    }

    /// Live mappings each mmap cache (torrent index, file index) kept at
    /// its latest prune; `None` for a RAM index. It can't count dead
    /// entries: a prune drops them. Compare it with the live segment files.
    pub fn mmap_cache_entries(&self) -> Option<[u64; 2]> {
        (!self.mmaps.dirs.is_empty()).then(|| {
            let [a, b] = &*self.mmaps.entries;
            [a.load(Ordering::Relaxed), b.load(Ordering::Relaxed)]
        })
    }

    /// Live segments in each index's current searcher (torrent index,
    /// file index), for `/metrics`. Loads each reader's current searcher:
    /// an atomic pointer load and an `Arc` clone, no lock.
    pub fn segment_counts(&self) -> [u64; 2] {
        [
            self.reader.searcher().segment_readers().len() as u64,
            self.files.reader.searcher().segment_readers().len() as u64,
        ]
    }

    /// Turns the prune after each commit off (or back on), for every clone
    /// of this index. Only the regression test and M1-exp's control arm
    /// turn it off.
    #[doc(hidden)]
    pub fn set_mmap_cache_pruning(&self, on: bool) {
        self.mmaps.on.store(on, Ordering::Relaxed);
    }

    /// Gives this index a pool of its own of `permits` `/…/` verifies at
    /// once ([`crate::regex_permit`]), instead of the process's (half the
    /// cores, 1 to 4). With 0, every regex verify stops at once, as one
    /// out of time does. Set it before cloning the index for other
    /// threads.
    pub fn with_regex_permits(mut self, permits: usize) -> SearchIndex {
        self.regex_permits = crate::regex_permit::Permits::new(permits);
        self
    }

    /// Resolves `hash:` and `sig:<info hash>` in `source`, the store this
    /// index follows ([`crate::hashes`]). [`crate::Serving`] sets it. Set
    /// it before cloning the index for other threads.
    pub fn with_hash_ids(mut self, source: Arc<dyn HashIds>) -> SearchIndex {
        self.hash_ids = Some(source);
        self
    }

    /// Searches with these hot columns (§7). Set it before cloning the
    /// index for other threads.
    pub fn with_hot(mut self, hot: Arc<HotColumns>) -> SearchIndex {
        self.hot = Some(hot);
        self
    }

    /// The file clauses' document cache with its own byte budget, `0`
    /// keeping nothing (for benchmarks: a search then finds each
    /// segment's documents afresh, as a clause seen for the first time
    /// does).
    pub fn with_doc_cache_budget(mut self, bytes: usize) -> SearchIndex {
        self.files.docs = Arc::new(files::DocSetCache::with_budget(bytes));
        self
    }

    pub fn hot(&self) -> Option<&Arc<HotColumns>> {
        self.hot.as_ref()
    }

    /// Ranking priors other than the defaults (config, §8: "all weights
    /// live in config").
    pub fn with_weights(mut self, weights: RankWeights) -> SearchIndex {
        self.weights = weights;
        self
    }

    /// Ranks every torrent by this multiplier as well (see [`Penalty`]).
    pub fn with_penalty(mut self, penalty: Penalty) -> SearchIndex {
        self.penalty = Some(penalty);
        self
    }

    /// The phase-2 priors at `now`, when hot columns are attached.
    pub(crate) fn priors(&self, now: i64) -> Option<Priors<'_>> {
        self.hot.as_deref().map(|hot| Priors {
            hot,
            weights: &self.weights,
            now,
            penalty: self.penalty.as_ref(),
        })
    }

    /// Documents per parallel piece of a cold sorted search.
    pub(crate) fn sort_piece(&self) -> u32 {
        self.sort_piece
    }

    /// Splits cold sorted searches into pieces of `docs` documents, for
    /// tests: small indexes are otherwise one piece per segment.
    #[doc(hidden)]
    pub fn with_sort_pieces(mut self, docs: u32) -> SearchIndex {
        self.sort_piece = docs.max(1);
        self.cache.clear();
        self
    }

    pub fn fields(&self) -> &Fields {
        &self.fields
    }

    /// Builds to these generations instead of this build's, for tests
    /// that play a producer shipping (and the bench that measures a
    /// backfill), and for `search.trigram` off
    /// ([`crate::ServingConfig::trigram`]). Set it before taking a writer
    /// or cloning the index.
    #[doc(hidden)]
    pub fn with_generations(mut self, generations: Generations) -> Result<SearchIndex> {
        let state = if self.read_only {
            read_only_population(&self.index, &self.files.index)?
        } else {
            read_population(&self.index, &self.files.index, &generations)?
        };
        self.generations = Arc::new(generations);
        let ids = last_ids(&self.index, &self.files.index)?;
        self.population = Arc::new(RwLock::new(PopView::new(state, ids)));
        Ok(self)
    }

    /// Whether the v7 bucket terms answer `file:(size:…)` here: both are
    /// in this index and complete ([`crate::population`]) in the snapshot
    /// the query runs on (`snapshot`, a searcher's generation; `None` for
    /// the latest, which a search without a lease reads). An older index
    /// serving during the rebuild lacks them, and a backfill of them
    /// isn't complete until it is, in that snapshot: either way the file
    /// index answers. The terms are [`crate::files::size_code`]s, which a
    /// generation numbers differently from another, so they answer only
    /// where the index records this build's generation of both: an older
    /// index serving read-only during a rebuild reports its own
    /// generation's terms as complete, never reconciled
    /// (X-files-si-floors).
    pub(crate) fn bucket_terms_ready(&self, snapshot: Option<u64>) -> bool {
        const FIELDS: [&str; 2] = ["file_bucket", "file_ext_bucket"];
        let ours = {
            let population = self
                .population
                .read()
                .unwrap_or_else(PoisonError::into_inner);
            FIELDS.iter().all(|f| {
                let recorded = population
                    .states
                    .iter()
                    .find_map(|s| s.get(f))
                    .map(|r| r.generation);
                recorded.is_some() && recorded == self.generations.get(f)
            })
        };
        ours && FIELDS
            .iter()
            .all(|f| self.availability_at(f, snapshot) == Availability::Ready)
    }

    /// Whether every document in the snapshot of generation `snapshot`
    /// (`None`: the latest) carries `flag:remote_unverified` when its row
    /// is a remote worker's unhashed find: the index records `verified` at
    /// [`crate::doc::REMOTE_TERM_GENERATION`] or later, and the field is
    /// complete there. An index that records an older generation (a
    /// read-only one serving during a rebuild reports what it recorded,
    /// never reconciled) or none never wrote the term, whatever its
    /// availability says.
    pub(crate) fn remote_terms_ready(&self, snapshot: Option<u64>) -> bool {
        let recorded = self
            .population
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .states
            .iter()
            .find_map(|s| s.get("verified"))
            .map(|r| r.generation);
        recorded.is_some_and(|g| g >= crate::doc::REMOTE_TERM_GENERATION)
            && self.availability_at("verified", snapshot) == Availability::Ready
    }

    /// Whether `/…/` searches are refused here ([`Error::RegexOff`]): the
    /// index is built without its trigram field (`search.trigram` off).
    pub fn regex_off(&self) -> bool {
        !crate::doc::trigram_producer(&self.generations)
    }

    /// How much of `field` this index can answer for (file-index fields
    /// as `file.<name>`). A field this build added that the index lacks
    /// is [`Availability::Missing`], and so is a name neither index has;
    /// a field v6 added is tracked
    /// ([`crate::population`]); any other is [`Availability::Ready`].
    /// It follows the writer's latest commit, which a lease's older
    /// snapshot may predate: a prefilter asks [`SearchIndex::prefilter`],
    /// which checks the snapshot it runs on.
    pub fn availability(&self, field: &str) -> Availability {
        let known = match field.strip_prefix("file.") {
            Some(name) => self.files.index.schema().get_field(name).is_ok(),
            None => self.index.schema().get_field(field).is_ok(),
        };
        // A name no index has (a typo, say) fails closed: it's missing,
        // so nothing ever narrows by it.
        if !known || self.missing.iter().any(|m| m == field) {
            return Availability::Missing;
        }
        self.population
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .availability(field)
            .unwrap_or(Availability::Ready)
    }

    /// Whether the index is catching up with the store: a walk that reads
    /// every stored torrent again ([`crate::population::RESYNC`]) is under
    /// way in either index, so a document may not match its row yet,
    /// whatever [`SearchIndex::availability`] says of a field.
    pub fn resyncing(&self) -> bool {
        self.population
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .states
            .iter()
            .any(|s| {
                s.get(crate::population::RESYNC)
                    .is_some_and(|r| r.walk.is_some())
            })
    }

    /// Marks the torrent index (`files` false) or the file index (`files`
    /// true) as catching up with the store up to `last_id`, as a walk of
    /// [`SearchIndex::resyncing`] does: for tests of what reads it.
    #[doc(hidden)]
    pub fn start_resync_for_test(&self, files: bool, last_id: i64) {
        self.population
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .states[usize::from(files)]
        .resync(last_id);
    }

    /// Every field that isn't [`Availability::Ready`]: the missing ones
    /// ([`SearchIndex::missing_fields`]) first, then the tracked ones
    /// without a producer or being backfilled, so a query or the status
    /// page can say what's partial and how far along it is.
    pub fn unpopulated(&self) -> Vec<FieldAvailability> {
        let mut out: Vec<FieldAvailability> = self
            .missing
            .iter()
            .map(|f| FieldAvailability {
                field: f.clone(),
                availability: Availability::Missing,
            })
            .collect();
        let view = self
            .population
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        for s in view.states.iter() {
            for f in s.fields() {
                if out.iter().any(|o| o.field == f) {
                    continue;
                }
                match s.availability(f) {
                    Some(Availability::Ready) | None => {}
                    Some(availability) => out.push(FieldAvailability {
                        field: f.to_owned(),
                        availability,
                    }),
                }
            }
        }
        out
    }

    /// `query` as a prefilter on `field`, to run on `searcher` (a
    /// snapshot of the index the field is in: the file index's for a
    /// `file.` field), or `None` when the field isn't complete in that
    /// snapshot: a document a backfill hadn't reached there (or written
    /// before any producer) would fail it and look like "no match", so
    /// the caller must not narrow by it and verifies every candidate
    /// instead. Every prefilter on a tracked field goes through here.
    pub(crate) fn prefilter(
        &self,
        field: &str,
        searcher: &Searcher,
        query: Box<dyn Query>,
    ) -> Option<Box<dyn Query>> {
        if !self.availability(field).complete() {
            return None;
        }
        let view = self
            .population
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        let seen = searcher.generation().generation_id();
        view.ready_since
            .get(field)
            .is_none_or(|&(since, _)| seen >= since)
            .then_some(query)
    }

    /// [`SearchIndex::availability`] as `lease`'s snapshot sees it: a
    /// torrent-index field that completed after the lease's snapshot is
    /// still what it was there (SRC-3: a later page of a lease from
    /// mid-backfill keeps its "partial" notice). File-index fields
    /// follow the latest commit.
    pub fn availability_in(&self, field: &str, lease: &crate::Lease) -> Availability {
        self.availability_at(field, Some(lease.searcher().generation().generation_id()))
    }

    /// [`SearchIndex::availability`] as of the snapshot of generation
    /// `snapshot` (`None`: the latest).
    fn availability_at(&self, field: &str, snapshot: Option<u64>) -> Availability {
        let now = self.availability(field);
        let Some(seen) = snapshot else {
            return now;
        };
        if now != Availability::Ready || field.starts_with("file.") {
            return now;
        }
        let view = self
            .population
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        match view.ready_since.get(field) {
            Some(&(since, before)) if seen < since => before,
            _ => now,
        }
    }

    /// Alive while any clone of this index is: a retired index's
    /// directory is deleted only after that (leases, `lease.rs`).
    pub(crate) fn holders(&self) -> std::sync::Weak<()> {
        Arc::downgrade(&self.holders)
    }

    /// The title set typeahead completes from (B7), rebuilt as the live
    /// indexer commits.
    pub fn titles(&self) -> &Arc<crate::suggest::Titles> {
        &self.titles
    }

    /// The current snapshot, which a lease pins.
    pub(crate) fn searcher(&self) -> Searcher {
        self.reader.searcher()
    }

    /// The file index's current snapshot (the result cache's key).
    pub(crate) fn files_searcher(&self) -> Searcher {
        self.files.reader.searcher()
    }

    pub(crate) fn segment_cache(&self) -> &SegmentCache {
        &self.cache
    }

    /// Fields of this build's schema this index lacks: an older index
    /// serving during a rebuild (file-index fields as `file.<name>`).
    /// Clauses on them match nothing and sorts on them fall back to
    /// relevance, so the API can say "index rebuilding; … not yet
    /// available". Empty for this build's own index.
    pub fn missing_fields(&self) -> &[String] {
        &self.missing
    }

    /// Whether `sort` works on this index; otherwise it's by relevance.
    pub fn sort_available(&self, sort: Sort) -> bool {
        sort_field(sort).is_none_or(|(field, _)| !self.missing.iter().any(|m| m == field))
    }

    /// Makes everything committed so far visible to this handle's
    /// searches (the live indexer does this after each commit).
    pub fn refresh(&self) -> Result<()> {
        self.reader.reload()?;
        Ok(())
    }

    /// The highest torrent id indexed (0 for a new index).
    pub fn watermark(&self) -> Result<i64> {
        Ok(watermarks_of(&self.index)?.0)
    }

    /// The last `reindex_log` entry both indexes have committed (0 for a
    /// new index). A torrent id that entry names is searchable once this
    /// handle is [refreshed](Self::refresh): the file index commits and
    /// reloads before the torrent index commits.
    pub fn reindex_watermark(&self) -> Result<i64> {
        Ok(watermarks_of(&self.index)?
            .1
            .min(watermarks_of(&self.files.index)?.1))
    }

    /// The highest torrent id and `reindex_log` seq either of the two
    /// indexes has committed: what the store must have issued (STORE-03).
    pub(crate) fn high_water(&self) -> Result<(i64, i64)> {
        let (t, f) = (
            watermarks_of(&self.index)?,
            watermarks_of(&self.files.index)?,
        );
        Ok((t.0.max(f.0), t.1.max(f.1)))
    }

    /// The highest torrent id whose files are indexed.
    pub fn files_watermark(&self) -> Result<i64> {
        Ok(watermarks_of(&self.files.index)?.0)
    }

    /// Documents in the file index's current searcher.
    pub fn num_files(&self) -> u64 {
        self.files.reader.searcher().num_docs()
    }

    /// Bytes on disk across the file index's live segments.
    pub fn files_disk_bytes(&self) -> Result<u64> {
        let searcher = self.files.reader.searcher();
        let mut total = 0;
        for seg in searcher.segment_readers() {
            total += seg.space_usage().map_err(Error::Io)?.total().get_bytes();
        }
        Ok(total)
    }

    /// Adult documents (`type:adult`) with ids in `(after, upto]`, in
    /// the current searcher: what an index swap made visible that's
    /// hidden while Adult is.
    pub(crate) fn adult_between(&self, after: i64, upto: i64) -> Result<u64> {
        let f = &self.fields;
        // Torrent ids come from SQLite's rowid sequence and start at 1;
        // a watermark is 0 at the lowest, so `max(0)` never changes one.
        let id = |v: i64| Term::from_field_u64(f.id, v.max(0) as u64);
        let adult: Box<dyn Query> = Box::new(TermQuery::new(
            Term::from_field_text(f.tag, &adult_tag()),
            IndexRecordOption::Basic,
        ));
        let range: Box<dyn Query> = Box::new(tantivy::query::RangeQuery::new(
            std::ops::Bound::Excluded(id(after)),
            std::ops::Bound::Included(id(upto)),
        ));
        let q = BooleanQuery::new(vec![(Occur::Must, adult), (Occur::Must, range)]);
        Ok(self.searcher().search(&q, &Count)? as u64)
    }

    /// Documents in the current searcher.
    /// The live torrents whose name is longer than
    /// [`crate::doc::TRIGRAM_PREFIX_BYTES`]: those carrying
    /// [`crate::doc::TRIGRAM_MARKER`], which every `/…/` prefilter lets
    /// through to the verifier (RX-1). `size-report` prints it, as the
    /// share of names a regex always verifies (G-v07-scale).
    pub fn long_names(&self) -> Result<u64> {
        if self.fields.name_trigram == compile::ABSENT {
            return Ok(0);
        }
        let term = Term::from_field_text(self.fields.name_trigram, crate::doc::TRIGRAM_MARKER);
        let q = TermQuery::new(term, IndexRecordOption::Basic);
        Ok(self.searcher().search(&q, &tantivy::collector::Count)? as u64)
    }

    pub fn num_docs(&self) -> u64 {
        self.reader.searcher().num_docs()
    }

    /// Bytes by (component, field) across live segments, largest first,
    /// for the size report.
    pub fn space_by_field(&self) -> Result<Vec<(String, u64)>> {
        space_by_field(&self.reader)
    }

    /// The same for the file index.
    pub fn files_space_by_field(&self) -> Result<Vec<(String, u64)>> {
        space_by_field(&self.files.reader)
    }

    /// Live segments in the current searcher.
    pub fn segments(&self) -> usize {
        self.reader.searcher().segment_readers().len()
    }

    /// Bytes on disk across the live segments.
    pub fn disk_bytes(&self) -> Result<u64> {
        let searcher = self.reader.searcher();
        let mut total = 0;
        for seg in searcher.segment_readers() {
            total += seg.space_usage().map_err(Error::Io)?.total().get_bytes();
        }
        Ok(total)
    }

    /// The writer for both indexes. `heap_bytes` is split between them:
    /// a quarter goes to the file index, which has smaller documents.
    /// Each index's writer runs up to [`MERGE_THREADS`] merges at once.
    pub fn writer(&self, heap_bytes: usize) -> Result<Indexer> {
        self.writer_merging(heap_bytes, MERGE_THREADS)
    }

    /// [`SearchIndex::writer`] with each index's writer running at most
    /// `merge_threads` merges at once (at least one). A merge holds memory
    /// in proportion to the documents it merges, so this also bounds what
    /// merging holds (X-rebuild-scale-cpu): the rebuild's writers run
    /// [`BUILD_MERGE_THREADS`].
    pub fn writer_merging(&self, heap_bytes: usize, merge_threads: usize) -> Result<Indexer> {
        if self.read_only {
            return Err(Error::ReadOnly);
        }
        // Tantivy wants at least 15 MB per writer.
        let file_heap = (heap_bytes / 4).max(15 << 20);
        let gens = &self.generations;
        let merge_threads = merge_threads.max(1);
        let torrents = Side::new(
            &self.index,
            heap_bytes.saturating_sub(file_heap).max(15 << 20),
            merge_threads,
            gens,
            population::Side::Torrents,
        )?;
        let files = Side::new(
            &self.files.index,
            file_heap,
            merge_threads,
            gens,
            population::Side::Files,
        )?;
        // X-index-enospc-recover: before this writer's first commit. Its
        // errors are `Error::Unfinished`, which the live indexer retries
        // at startup.
        let root = |i: usize| self.mmaps.roots.get(i).map(PathBuf::as_path);
        crate::unfinished::clear(&self.index, &torrents.writer, root(0))?;
        crate::unfinished::clear(&self.files.index, &files.writer, root(1))?;
        Ok(Indexer {
            index: self.clone(),
            torrents,
            files,
            pending: 0,
            sources: SourceNames::default(),
            // The first pass waits `FIRST_PURGE_AFTER`, so a start doesn't
            // begin with rewrites.
            last_purge: std::time::Instant::now(),
            purged: false,
            #[cfg(test)]
            fail_doc: None,
            #[cfg(test)]
            after_rows: None,
            #[cfg(test)]
            no_skips: false,
        })
    }

    /// Compiles a parsed query; `now` (unix seconds) resolves relative
    /// dates. Times of day are UTC; see [`SearchIndex::query_at`].
    pub fn query(&self, node: &Node, now: i64) -> Compiled {
        self.query_at(node, now, 0)
    }

    /// Compiles a parsed query for a user whose zone is `utc_offset`
    /// seconds east of UTC (it only affects `time:`).
    pub fn query_at(&self, node: &Node, now: i64, utc_offset: i32) -> Compiled {
        self.compile(node, now, utc_offset, false)
    }

    /// [`SearchIndex::query_at`] under `cancel`: its `file:(…)` clauses
    /// stop scanning the file index once the token stops, and nothing is
    /// cached for a scan cut short. `Err(Cancelled)` or `Err(OutOfTime)`
    /// then.
    pub fn query_cancelled(
        &self,
        node: &Node,
        now: i64,
        utc_offset: i32,
        cancel: &crate::CancelToken,
    ) -> Result<Compiled> {
        self.compile_cancelled(node, now, utc_offset, false, cancel)
    }

    /// Whether a rule's `size:` and `files:` ([`SearchIndex::query_rule`])
    /// read each torrent's size and file count as the filter does. An index
    /// without the columns (before v10) reads those shown.
    pub fn reads_rule_sizes(&self) -> bool {
        self.fields.filter_size != compile::ABSENT && self.fields.filter_files != compile::ABSENT
    }

    /// [`SearchIndex::query_cancelled`] for a filter rule's query, at UTC:
    /// its `size:` reads each torrent's size as the filter does
    /// ([`Fields::filter_size`]), where a search reads the size shown. On
    /// an index without that column (before v10) both read the size shown.
    pub fn query_rule(
        &self,
        node: &Node,
        now: i64,
        cancel: &crate::CancelToken,
    ) -> Result<Compiled> {
        let how = How {
            rule_sizes: true,
            ..How::default()
        };
        self.compile_shared(node, now, 0, false, cancel, None, how)
    }

    /// `node`, compiled, and narrowed to the torrents whose v7
    /// `title_identity` term is `key` ([`crate::doc::TitleIdentityParts::key`]):
    /// "other versions of this" by one term (B13b), where a phrase query
    /// over a short title can match too many torrents to rank them all.
    /// The term adds nothing to the score, so `node` ranks as it would
    /// alone. `None` when this index can't answer it: the field is
    /// missing (an older index serving during the rebuild) or not
    /// complete (a backfill of it running), so the caller searches
    /// without it rather than read an unpopulated field as "none".
    /// Decided by [`SearchIndex::prefilter`] on the current snapshot: a
    /// search without a lease reads that one or a newer one, and a field
    /// complete in a snapshot stays complete in every later one.
    pub fn query_title_identity(
        &self,
        node: &Node,
        key: u64,
        now: i64,
        utc_offset: i32,
        cancel: &crate::CancelToken,
    ) -> Result<Option<Compiled>> {
        if self.fields.title_identity == compile::ABSENT {
            return Ok(None);
        }
        // v10: the 32-bit term, each match checked against `group_key`.
        let term: Box<dyn Query> = Box::new(tantivy::query::ConstScoreQuery::new(
            crate::key::KeyQuery::identity(&self.fields, key),
            0.0,
        ));
        let Some(term) = self.prefilter("title_identity", &self.searcher(), term) else {
            return Ok(None);
        };
        let mut compiled = self.compile_cancelled(node, now, utc_offset, false, cancel)?;
        let query = std::mem::replace(&mut compiled.query, Box::new(tantivy::query::EmptyQuery));
        compiled.query = Box::new(BooleanQuery::new(vec![
            (Occur::Must, query),
            (Occur::Must, term),
        ]));
        compiled.key.push_str(&format!("@identity{key}"));
        Ok(Some(compiled))
    }

    /// `node`, compiled, and narrowed to the torrents whose
    /// `payload_sig` is `sig`: unlike `sig:`, it leaves out a torrent
    /// that holds `sig` only as its flags' variant (`payload_sig_flags`).
    /// For a caller that ranks a capped window of candidates and confirms
    /// each by its stored files, so those can't take a place in it. The
    /// term adds nothing to the score. Matches nothing on an index
    /// without the field.
    pub fn query_payload_sig(
        &self,
        node: &Node,
        sig: u64,
        now: i64,
        cancel: &crate::CancelToken,
    ) -> Result<Compiled> {
        // v10: the 32-bit term, each match checked against the column.
        let term: Box<dyn Query> = Box::new(tantivy::query::ConstScoreQuery::new(
            crate::key::KeyQuery::sig(&self.fields, sig),
            0.0,
        ));
        let mut compiled = self.compile_cancelled(node, now, 0, false, cancel)?;
        let query = std::mem::replace(&mut compiled.query, Box::new(tantivy::query::EmptyQuery));
        compiled.query = Box::new(BooleanQuery::new(vec![
            (Occur::Must, query),
            (Occur::Must, term),
        ]));
        compiled.key.push_str(&format!("@payload{sig:016x}"));
        Ok(compiled)
    }

    /// The same query with the stem tier: each stemmable word also
    /// matches by its light stem in the title (§8). `None` when no word
    /// has a stem alternative, so it would match the same torrents.
    pub fn query_stemmed(&self, node: &Node, now: i64, utc_offset: i32) -> Option<Compiled> {
        compile::has_stem_alternative(node).then(|| self.compile(node, now, utc_offset, true))
    }

    /// One page of results, falling back to the stem tier when the exact
    /// query finds fewer than [`STEM_FALLBACK_BELOW`] torrents and the
    /// tier finds more. The flag says whether it did. Stem-only matches
    /// rank after exact ones, and a query's total decides, so every page
    /// of it takes the same branch. Times of day are UTC.
    pub fn search_with_fallback(
        &self,
        node: &Node,
        now: i64,
        sort: Sort,
        limit: usize,
        offset: usize,
    ) -> Result<(Results, bool)> {
        self.search_with_fallback_at(node, now, 0, sort, limit, offset)
    }

    /// [`SearchIndex::search_with_fallback`] for a user `utc_offset`
    /// seconds east of UTC.
    pub fn search_with_fallback_at(
        &self,
        node: &Node,
        now: i64,
        utc_offset: i32,
        sort: Sort,
        limit: usize,
        offset: usize,
    ) -> Result<(Results, bool)> {
        let exact = self.try_compile(node, now, utc_offset, false)?;
        let exact = self.search_page(&exact, sort, limit, offset)?;
        if exact.total >= STEM_FALLBACK_BELOW {
            return Ok((exact, false));
        }
        if !compile::has_stem_alternative(node) {
            return Ok((exact, false));
        }
        let stemmed = self.try_compile(node, now, utc_offset, true)?;
        let wider = self.search_page(&stemmed, sort, limit, offset)?;
        Ok(if wider.total > exact.total {
            (wider, true)
        } else {
            (exact, false)
        })
    }

    /// Infallible, so never refused: with `search.trigram` off a `/…/`
    /// clause verifies every name, as on an index still backfilling its
    /// grams. Searches compile through [`SearchIndex::compile_shared`],
    /// which refuses it ([`Error::RegexOff`]). A query whose info hashes
    /// can't be looked up matches nothing here; whoever must tell that from
    /// no match uses [`SearchIndex::try_compile`].
    pub(crate) fn compile(&self, node: &Node, now: i64, utc_offset: i32, stems: bool) -> Compiled {
        self.try_compile(node, now, utc_offset, stems)
            .unwrap_or_else(|_| {
                let nothing = Node::Not {
                    of: Box::new(Node::All),
                };
                self.try_compile(&nothing, now, utc_offset, stems)
                    .expect("nothing to look up and nothing to cancel")
            })
    }

    /// [`SearchIndex::compile`], with a failed look-up as the error it is.
    pub(crate) fn try_compile(
        &self,
        node: &Node,
        now: i64,
        utc_offset: i32,
        stems: bool,
    ) -> Result<Compiled> {
        let cancel = crate::CancelToken::new();
        self.compile_unrefused(node, now, utc_offset, stems, &cancel, None, How::default())
    }

    pub(crate) fn compile_cancelled(
        &self,
        node: &Node,
        now: i64,
        utc_offset: i32,
        stems: bool,
        cancel: &crate::CancelToken,
    ) -> Result<Compiled> {
        self.compile_at(node, now, utc_offset, stems, cancel, None)
    }

    /// [`SearchIndex::compile_cancelled`] for a query that runs on the
    /// snapshot of generation `snapshot` (a lease's): what it may read
    /// is decided as of that snapshot, not the latest commit.
    pub(crate) fn compile_at(
        &self,
        node: &Node,
        now: i64,
        utc_offset: i32,
        stems: bool,
        cancel: &crate::CancelToken,
        snapshot: Option<u64>,
    ) -> Result<Compiled> {
        self.compile_shared(
            node,
            now,
            utc_offset,
            stems,
            cancel,
            snapshot,
            How::default(),
        )
    }

    /// `node` compiled for `lease`'s snapshot, its `/…/` clauses reusing
    /// the lease's where the pattern is the same: their verified matches
    /// and their stop, with nothing verified again and no budget spent
    /// (facet variants and recovery counts, RX-1). Counts on the lease
    /// then agree with its own, however long after it was taken.
    pub(crate) fn compile_on_lease(
        &self,
        lease: &crate::Lease,
        node: &Node,
        stems: bool,
        cancel: &crate::CancelToken,
    ) -> Result<Compiled> {
        let shared = crate::regex_verify::Shared::of(lease.compiled().query.as_ref());
        self.compile_shared(
            node,
            lease.now(),
            lease.utc_offset(),
            stems,
            cancel,
            Some(lease.searcher().generation().generation_id()),
            How {
                regex: Some(&shared),
                hashes: Some(&lease.compiled().hashes),
                ..How::default()
            },
        )
    }

    /// [`SearchIndex::compile_at`], its `/…/` clauses and info hashes taken
    /// from `how` where it has them (see [`SearchIndex::compile_on_lease`]).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn compile_shared(
        &self,
        node: &Node,
        now: i64,
        utc_offset: i32,
        stems: bool,
        cancel: &crate::CancelToken,
        snapshot: Option<u64>,
        how: How<'_>,
    ) -> Result<Compiled> {
        if self.regex_off() && node.regex_clauses() > 0 {
            return Err(Error::RegexOff);
        }
        self.compile_unrefused(node, now, utc_offset, stems, cancel, snapshot, how)
    }

    /// [`SearchIndex::compile_shared`] without its `search.trigram` check:
    /// for a promoted torrent's one-name pass (`percolate_one`).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn compile_unrefused(
        &self,
        node: &Node,
        now: i64,
        utc_offset: i32,
        stems: bool,
        cancel: &crate::CancelToken,
        snapshot: Option<u64>,
        how: How<'_>,
    ) -> Result<Compiled> {
        cancel.check()?;
        // The search's regex budget starts before anything is planned,
        // so planning and compiling its patterns count (S8-11).
        let regexes = node.regex_clauses();
        let regex_deadline =
            (regexes > 0).then(|| cancel.regex_deadline(crate::regex_verify::budget()));
        // One look-up for every info hash the query names, unless the
        // index has terms of its own for them (before v10).
        let hashes = if self.fields.hash == compile::ABSENT {
            crate::hashes::resolve(node, self.hash_ids.as_ref(), how.hashes, cancel)?
        } else {
            Resolved::new()
        };
        let rule_sizes = how.rule_sizes && self.reads_rule_sizes();
        // `file:(…)` clauses run on the file index first, but for what
        // the torrent index's bucket terms answer (X-search-files-5).
        let buckets = self.bucket_terms_ready(snapshot);
        // Whether `flag:remote_unverified` can be trusted in this snapshot
        // (X-search-key-view); until then it fails closed (`Cx::remote_terms`).
        let remote_terms = self.remote_terms_ready(snapshot);
        let mut clauses = Vec::new();
        compile::search_file_clauses(node, buckets, &mut clauses);
        // One for the query: its file clauses (alive until it returns)
        // and the torrent index's compile.
        let phrases = compile::PhraseLimits::new();
        let mut sets = compile::FileSets::new();
        // Read before the file searcher is taken, so it holds at least
        // the files these say it does ([`PopView::last_ids`]).
        let files_caught_up = self.files_caught_up();
        let files_searcher = self.files.reader.searcher();
        for (of, negated) in &clauses {
            let key = compile::file_set_key(of, *negated);
            cancel.check()?;
            // A clause of extensions less rare words: the bad torrents
            // only, read through the words (X-search-files-6).
            // Only once the file index has every torrent the torrent
            // index has: while it lags (rebuilt or recreated behind the
            // torrent index, until it catches up) a lagging torrent's
            // files would be missing from the bad set, and the candidates
            // would let it in whatever its files hold.
            if let Some(neg) = compile::negated_words(of).filter(|_| buckets && files_caught_up) {
                match files::bad_torrents(
                    &files_searcher,
                    &self.files.fields,
                    &neg,
                    &self.files.cache,
                    cancel,
                ) {
                    Ok(Some(bad)) => {
                        sets.insert(compile::bad_key(of), Arc::new(bad));
                        continue;
                    }
                    Ok(None) => {}
                    Err(e @ (Error::Cancelled | Error::OutOfTime)) => return Err(e),
                    // The whole clause on the file index, below.
                    Err(_) => {
                        lodestar_log::log_event!(
                            crate::log_events::FILE_SEARCH_FAILED,
                            error = lodestar_log::Error::kind("tantivy")
                        );
                    }
                }
            }
            let query = files::compile(of, &self.files.fields, &phrases, *negated);
            // Tests swap in a query that cancels partway (`testing`).
            #[cfg(test)]
            let query = crate::testing::FILE_QUERY
                .with(|q| q.borrow_mut().take())
                .or(query);
            let ids = match query {
                Some(q) => match files::torrent_ids(
                    &files_searcher,
                    q.as_ref(),
                    &key,
                    &self.files.cache,
                    cancel,
                ) {
                    Ok(ids) => ids,
                    Err(e @ (Error::Cancelled | Error::OutOfTime)) => return Err(e),
                    Err(_) => {
                        lodestar_log::log_event!(
                            crate::log_events::FILE_SEARCH_FAILED,
                            error = lodestar_log::Error::kind("tantivy")
                        );
                        files::IdSet::default()
                    }
                },
                None => files::IdSet::default(),
            };
            sets.insert(key, Arc::new(ids));
        }
        let joins = files::Joins::default();
        let cx = compile::Cx {
            fields: &self.fields,
            files: &sets,
            doc_sets: Some(&self.files.docs),
            joins: Some(&joins),
            stems,
            hot: self.hot.as_ref(),
            utc_offset,
            buckets,
            visible: &[],
            refs: &[],
            // Only a query with a `/…/` clause reads it.
            trigrams: regexes > 0
                && self.availability_at("name_trigram", snapshot) == Availability::Ready,
            remote_terms,
            regex_deadline,
            regex_shared: how.regex,
            hashes: &hashes,
            rule_sizes,
            regex_permits: &self.regex_permits,
            phrases: &phrases,
            negated: false,
        };
        // The parser refuses more than `MAX_REGEX_CLAUSES`; a stored node
        // over it isn't trusted, and matches nothing, verifying nothing
        // (S8-10).
        let compile::Parts {
            query,
            filters,
            boosts,
            refs,
        } = if regexes > crate::query::MAX_REGEX_CLAUSES {
            compile::Parts {
                query: Box::new(tantivy::query::EmptyQuery),
                filters: Vec::new(),
                boosts: None,
                refs: Vec::new(),
            }
        } else {
            compile::compile(node, &cx, now)
        };
        // Relative dates resolve against `now`, so they're part of the key,
        // and file clauses against the file index's generation. What a
        // `sig:<info hash>` reference resolves to depends on the snapshot
        // searched, so the segment cache adds it there (`refs`, SEARCH-02).
        let mut key = format!("{node:?}");
        if stems {
            key.push_str("@stems");
        }
        if relative(node) {
            key.push_str(&format!("@{now}"));
        }
        if !clauses.is_empty() {
            key.push_str(&format!(
                "@files{}",
                files_searcher.generation().generation_id()
            ));
        }
        if compile::has_time_of_day(node) {
            key.push_str(&format!("@tz{utc_offset}"));
        }
        // A bucket clause is a different query with the bucket terms than
        // without them (X-search-files-5).
        if buckets {
            key.push_str("@buckets");
        }
        // So is `flag:remote_unverified` before and after its terms are
        // complete.
        if remote_terms {
            key.push_str("@remote");
        }
        // And a rule's `size:`, which reads another column.
        if rule_sizes {
            key.push_str("@rule-sizes");
        }
        // The ids its hashes name now: a hash stored since, or stored
        // under a second torrent, is another query.
        for (hash, ids) in &hashes {
            key.push_str("@hash");
            hash.iter().for_each(|b| key.push_str(&format!("{b:02x}")));
            key.push_str(&format!("={ids:?}"));
        }
        cancel.check()?;
        let pieces = Pieces::of(node, query.as_ref(), self.sort_piece, !filters.is_empty());
        Ok(Compiled {
            query,
            filters,
            boosts,
            key,
            now,
            reads_hot: compile::reads_hot(node),
            hot: self.hot.clone(),
            regex: regexes > 0,
            refs,
            hashes: Arc::new(hashes),
            joins,
            pieces,
        })
    }

    /// What this index's own caches hold, for `/metrics`.
    pub fn cache_usage(&self) -> CacheUsage {
        let (file_set_entries, file_set_bytes) = self.files.cache.usage();
        let (browse_entries, browse_bytes) = self.cache.usage();
        CacheUsage {
            file_set_entries,
            file_set_bytes,
            browse_entries,
            browse_bytes,
        }
    }

    /// The file-set cache's hits and misses since start (one per clause
    /// and file-index segment), for benchmarks.
    pub fn file_cache_hits(&self) -> (u64, u64) {
        self.files.cache.hits()
    }

    /// The file clauses' document cache: hits and misses since start
    /// (one per clause and torrent-index segment), then the entries held
    /// and their charged bytes, for benchmarks.
    pub fn doc_cache_stats(&self) -> ((u64, u64), (usize, usize)) {
        (self.files.docs.hits(), self.files.docs.usage())
    }

    /// Empties the browse cache (for benchmarks).
    pub fn clear_cache(&self) {
        self.cache.clear();
        self.files.cache.clear();
        self.files.docs.clear();
    }

    /// The torrent with this swarm hash, if indexed.
    pub fn find_hash(&self, hash: &InfoHash) -> Result<Option<u64>> {
        let ids = match &self.hash_ids {
            _ if self.fields.hash != compile::ABSENT => Vec::new(),
            None => return Err(Error::NoHashes),
            Some(s) => s
                .ids(&[hash.0], &crate::CancelToken::new())?
                .remove(&hash.0)
                .unwrap_or_default(),
        };
        let q = Compiled {
            query: compile::hash_query(&self.fields, &hash.0, &ids),
            filters: Vec::new(),
            boosts: None,
            key: String::new(),
            now: 0,
            reads_hot: false,
            hot: None,
            regex: false,
            refs: Vec::new(),
            hashes: Arc::default(),
            joins: files::Joins::default(),
            pieces: Pieces::WHOLE,
        };
        Ok(self.search(&q, 1)?.hits.first().map(|h| h.id))
    }

    /// Verifies `compiled`'s `/…/` clauses on every segment of
    /// `searcher` here, on the caller's thread, before a pass searches
    /// it (X-regex-permit): a pass otherwise verifies inside its
    /// scorers, on the index's few search threads that every search
    /// shares, where a verify waiting for a permit or holding one would
    /// hold up plain searches. Under the clauses' deadline only, as a
    /// pass that doesn't seal verifies.
    fn seal_regex(&self, compiled: &Compiled, searcher: &tantivy::Searcher) -> Result<()> {
        if compiled.regex {
            crate::regex_verify::seal(
                compiled.query.as_ref(),
                searcher,
                &crate::CancelToken::new(),
            )?;
        }
        Ok(())
    }

    pub fn search(&self, query: &Compiled, limit: usize) -> Result<Results> {
        self.search_page(query, Sort::Relevance, limit, 0)
    }

    /// One page of results in `sort` order, with the exact total.
    pub fn search_page(
        &self,
        compiled: &Compiled,
        sort: Sort,
        limit: usize,
        offset: usize,
    ) -> Result<Results> {
        self.page(compiled, sort, limit, offset, false)
    }

    /// [`SearchIndex::search_page`] with each relevance hit's score parts
    /// in [`Results::explain`] (`?explain=1`).
    pub fn search_page_explained(
        &self,
        compiled: &Compiled,
        sort: Sort,
        limit: usize,
        offset: usize,
    ) -> Result<Results> {
        self.page(compiled, sort, limit, offset, true)
    }

    fn page(
        &self,
        compiled: &Compiled,
        sort: Sort,
        limit: usize,
        offset: usize,
        explain: bool,
    ) -> Result<Results> {
        // The rebuild yields to this search while it runs (X-rebuild-scale-cpu).
        let _running = crate::searching::SEARCHES.start();
        let searcher = self.reader.searcher();
        self.seal_regex(compiled, &searcher)?;
        let mut parts = Vec::new();
        let (scored, total): (Vec<(f32, DocAddress)>, usize) = match sort {
            Sort::Relevance => {
                let priors = self.priors(compiled.now);
                let best = |k: usize| {
                    let never = crate::CancelToken::new();
                    let (top, n) = score_top(&searcher, compiled, None, k, &never)?;
                    let top: Vec<_> = top.iter().map(|s| (s.score, s.addr)).collect();
                    Ok::<_, Error>((top, n))
                };
                if compiled.boosts.is_none() && priors.is_none() && !explain {
                    let (mut top, n) = best(offset + limit.max(1))?;
                    top.drain(..offset.min(top.len()));
                    (top, n)
                } else {
                    // Two-phase (§8): the best candidates by phase-1
                    // score, re-ranked with the name boosts and the
                    // priors. Order is exact within the window.
                    let window = (offset + limit).max(RERANK_WINDOW);
                    let (candidates, n) = best(window)?;
                    // Only the first window is re-ranked, whatever page is
                    // asked: re-ranking a deeper window would reorder hits
                    // other pages already showed. Past it, phase-1 order
                    // holds (with the parts still computed for explain).
                    let mut candidates = candidates;
                    let tail = candidates.split_off(candidates.len().min(RERANK_WINDOW));
                    let mut ranked = rerank(
                        &searcher,
                        compiled.boosts.as_deref(),
                        priors.as_ref(),
                        candidates,
                    )?;
                    if !tail.is_empty() {
                        let order: std::collections::HashMap<DocAddress, usize> =
                            tail.iter().enumerate().map(|(i, (_, a))| (*a, i)).collect();
                        let mut rest =
                            rerank(&searcher, compiled.boosts.as_deref(), priors.as_ref(), tail)?;
                        rest.sort_by_key(|(a, _)| order[a]);
                        ranked.extend(rest);
                    }
                    let page: Vec<_> = ranked.into_iter().skip(offset).take(limit).collect();
                    if explain {
                        parts = page.iter().map(|(_, p)| *p).collect();
                    }
                    (page.into_iter().map(|(a, p)| (p.score, a)).collect(), n)
                }
            }
            Sort::Discovered { desc }
            | Sort::Size { desc }
            | Sort::Files { desc }
            | Sort::Seeders { desc }
            | Sort::Leechers { desc }
            | Sort::Trackers { desc }
            | Sort::Seen { desc } => {
                // An older index serving during a rebuild may lack the
                // field: relevance instead (B5b).
                if !self.sort_available(sort) {
                    return self.page(compiled, Sort::Relevance, limit, offset, explain);
                }
                let by = match (sort_field(sort), sort) {
                    (Some((field, signed)), _) => By::Fast { field, signed },
                    (None, Sort::Seeders { .. }) => By::Hot(Col::Seeders),
                    (None, Sort::Leechers { .. }) => By::Hot(Col::Leechers),
                    (None, Sort::Trackers { .. }) => By::Hot(Col::Trackers),
                    _ => By::Hot(Col::LastSeen),
                };
                let order = sorted::Order { by, desc };
                let (page, n) = sorted::search(
                    &searcher,
                    &self.cache,
                    compiled,
                    order,
                    offset..offset + limit,
                    self.sort_piece,
                )?;
                (page.into_iter().map(|a| (0.0, a)).collect(), n)
            }
        };
        // Ids come from the fast field: the docstore is only for names.
        let mut columns = std::collections::HashMap::new();
        let mut hits = Vec::with_capacity(scored.len());
        for (score, addr) in scored {
            let col = match columns.entry(addr.segment_ord) {
                std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                std::collections::hash_map::Entry::Vacant(e) => e.insert(
                    searcher
                        .segment_reader(addr.segment_ord)
                        .fast_fields()
                        .u64("id")?,
                ),
            };
            let id = col
                .first(addr.doc_id)
                .ok_or(Error::Corrupt("document without an id"))?;
            hits.push(Hit { id, score });
        }
        Ok(Results {
            hits,
            total,
            explain: parts,
        })
    }

    /// The ids of every torrent `compiled` matches, at most `limit`, in no
    /// particular order: for jobs over a query's whole result set (a
    /// classification rule's torrents, §20.9), not for display.
    /// `true` with them when more matched than `limit`.
    pub fn matching_ids(&self, compiled: &Compiled, limit: usize) -> Result<(Vec<u64>, bool)> {
        // The rebuild yields to this search while it runs (X-rebuild-scale-cpu).
        let _running = crate::searching::SEARCHES.start();
        let searcher = self.reader.searcher();
        self.seal_regex(compiled, &searcher)?;
        let left = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(limit));
        let over = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let collector = PostFilter {
            ranges: &compiled.filters,
            hot: compiled.hot.as_ref(),
            inner: IdsCollector {
                left: left.clone(),
                over: over.clone(),
            },
        };
        let ids = searcher.search(compiled.query.as_ref(), &collector)?;
        Ok((ids, over.load(std::sync::atomic::Ordering::Relaxed)))
    }

    /// The positions (in the torrent's file list) of the files of torrent
    /// `id` that match any `file:(…)` clause of `node`, at most `limit`:
    /// the "matched files" a result shows (§8).
    pub fn matched_files(&self, node: &Node, id: u64, limit: usize) -> Result<Vec<u64>> {
        Ok(self.matched_files_counted(node, id, limit)?.0)
    }

    /// [`SearchIndex::matched_files`], with how many of the torrent's
    /// files match in all: exact, however many there are beyond `limit`.
    pub fn matched_files_counted(
        &self,
        node: &Node,
        id: u64,
        limit: usize,
    ) -> Result<(Vec<u64>, u64)> {
        let mut page = self.matched_files_page(node, &[id], limit, &crate::CancelToken::new())?;
        Ok(page.remove(&id).unwrap_or_default())
    }

    /// [`SearchIndex::matched_files_counted`] for every torrent of `ids`
    /// at once, under `cancel` (SEARCH-05): each `file:(…)` clause's
    /// scorer is built once per file-index segment for the whole page,
    /// not once per hit, and a prefix in it stops with `cancel`. A
    /// torrent with no matching file maps to an empty list.
    pub fn matched_files_page(
        &self,
        node: &Node,
        ids: &[u64],
        limit: usize,
        cancel: &crate::CancelToken,
    ) -> Result<std::collections::HashMap<u64, (Vec<u64>, u64)>> {
        let mut found: std::collections::HashMap<u64, Vec<u64>> =
            ids.iter().map(|&id| (id, Vec::new())).collect();
        if ids.is_empty() {
            return Ok(Default::default());
        }
        let mut clauses = Vec::new();
        compile::file_clauses(node, &mut clauses);
        let searcher = self.files.reader.searcher();
        let torrent = self.files.fields.torrent;
        let phrases = compile::PhraseLimits::new();
        for (of, negated) in &clauses {
            let Some(q) = files::compile(of, &self.files.fields, &phrases, *negated) else {
                continue;
            };
            let page = tantivy::query::TermSetQuery::new(
                ids.iter().map(|&id| Term::from_field_u64(torrent, id)),
            );
            let both = BooleanQuery::new(vec![
                (Occur::Must, q),
                (Occur::Must, Box::new(page) as Box<dyn Query>),
            ]);
            let weight = both.weight(EnableScoring::disabled_from_searcher(&searcher))?;
            for seg in searcher.segment_readers() {
                cancel.check()?;
                let torrents = seg.fast_fields().u64("torrent")?;
                let indexes = seg.fast_fields().u64("index")?;
                let alive = seg.alive_bitset();
                let mut scorer = crate::prefix::scorer(weight.as_ref(), seg, cancel)
                    .map_err(|e| crate::cancel::stopped_or(cancel, e))?;
                let mut doc = scorer.doc();
                let mut n = 0u32;
                while doc != tantivy::TERMINATED {
                    n = n.wrapping_add(1);
                    if n.is_multiple_of(crate::cancel::CHECK_EVERY) {
                        cancel.check()?;
                    }
                    if alive.is_none_or(|a| a.is_alive(doc))
                        && let (Some(t), Some(i)) = (torrents.first(doc), indexes.first(doc))
                        && let Some(list) = found.get_mut(&t)
                    {
                        list.push(i);
                    }
                    doc = scorer.advance();
                }
            }
        }
        Ok(found
            .into_iter()
            .map(|(id, mut list)| {
                list.sort_unstable();
                list.dedup();
                let count = list.len() as u64;
                list.truncate(limit);
                (id, (list, count))
            })
            .collect())
    }

    /// The torrents with a file of one of `files`' (size, v2 `pieces_root`)
    /// pairs ("the same file elsewhere", GS-1), matched on both in the file
    /// index so a root claimed with another size never takes a place, that
    /// `visible` also matches (the
    /// caller's visibility clauses, the ones its search applies, with no
    /// relative dates): the `limit` highest ids, sorted, and whether more
    /// matched. Visibility is applied before the limit, so torrents the
    /// caller may not see never fill it or show in the flag. The file
    /// index's ids are matched on the torrent index's snapshot, under
    /// `cancel`, checked before and during collection. Whether the answer
    /// is complete is [`SearchIndex::availability`] of `file.pieces_root`
    /// and [`SearchIndex::files_caught_up`]; a file index without the
    /// field answers no torrent.
    pub fn torrents_with_pieces_roots(
        &self,
        files: &[(u64, [u8; 32])],
        visible: &Node,
        limit: usize,
        cancel: &crate::CancelToken,
    ) -> Result<(Vec<u64>, bool)> {
        debug_assert!(
            !relative(visible),
            "visibility clauses have no relative dates"
        );
        cancel.check()?;
        let f = &self.files.fields;
        if files.is_empty() || f.pieces_root == compile::ABSENT || f.size == compile::ABSENT {
            return Ok((Vec::new(), false));
        }
        let pairs: Vec<(Occur, Box<dyn Query>)> = files
            .iter()
            .map(|&(size, root)| {
                let both = BooleanQuery::new(vec![
                    (
                        Occur::Must,
                        Box::new(TermQuery::new(
                            Term::from_field_bytes(f.pieces_root, &root),
                            IndexRecordOption::Basic,
                        )) as Box<dyn Query>,
                    ),
                    (
                        Occur::Must,
                        Box::new(tantivy::query::RangeQuery::new(
                            std::ops::Bound::Included(Term::from_field_u64(f.size, size)),
                            std::ops::Bound::Included(Term::from_field_u64(f.size, size)),
                        )),
                    ),
                ]);
                (Occur::Should, Box::new(both) as Box<dyn Query>)
            })
            .collect();
        let query = BooleanQuery::new(pairs);
        // The file-set cache's key: the pairs hashed (128 bits, two
        // independent runs), not spelled out, so it stays small.
        let half = |salt: u8| {
            use std::hash::{Hash, Hasher};
            let mut h = std::hash::DefaultHasher::new();
            salt.hash(&mut h);
            files.hash(&mut h);
            h.finish()
        };
        let key = format!(
            "pieces_root:{:016x}{:016x}:{}",
            half(0),
            half(1),
            files.len()
        );
        let files = self.files.reader.searcher();
        let ids = files::torrent_ids(&files, &query, &key, &self.files.cache, cancel)?;
        if ids.is_empty() {
            return Ok((Vec::new(), false));
        }
        let compiled = self.query_cancelled(visible, 0, 0, cancel)?;
        let both = BooleanQuery::new(vec![
            (Occur::Must, compiled.query),
            (
                Occur::Must,
                Box::new(files::IdsQuery::new(
                    Arc::new(ids),
                    Some(self.files.docs.clone()),
                    None,
                )) as Box<dyn Query>,
            ),
        ]);
        let stopped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let collector = PostFilter {
            ranges: &compiled.filters,
            hot: compiled.hot.as_ref(),
            inner: crate::percolate::TopIds {
                keep: limit,
                cancel: Some(cancel.clone()),
                stopped: stopped.clone(),
            },
        };
        let (top, more, _) = self.reader.searcher().search(&both, &collector)?;
        newest_or_stopped(
            top,
            more,
            stopped.load(std::sync::atomic::Ordering::Relaxed),
            cancel,
        )
    }

    /// The torrents with any of `bands` among their `group_minhash`
    /// terms ("similar payloads", GS-2: candidates by band term, which
    /// the caller confirms on the stored sizes) that `visible` also
    /// matches (the caller's visibility clauses, no relative dates): the
    /// `limit` highest ids, sorted, and whether more matched. As
    /// [`SearchIndex::torrents_with_pieces_roots`]: visibility is applied
    /// before the limit, `cancel` is checked before and during
    /// collection, and an index without the field answers no torrent.
    /// Torrents whose `payload_sig` is `except_sig` (the caller's
    /// identical clones) are left out before the limit.
    /// Whether the answer is complete is
    /// [`SearchIndex::availability`] of `group_minhash`.
    pub fn torrents_with_minhash_bands(
        &self,
        bands: &[u64],
        except_sig: Option<u64>,
        visible: &Node,
        limit: usize,
        cancel: &crate::CancelToken,
    ) -> Result<(Vec<u64>, bool)> {
        debug_assert!(
            !relative(visible),
            "visibility clauses have no relative dates"
        );
        cancel.check()?;
        let field = self.fields().group_minhash;
        if bands.is_empty() || field == compile::ABSENT {
            return Ok((Vec::new(), false));
        }
        // v10's 32-bit terms: two bands can share one, which only adds a
        // candidate the caller's check on the stored sizes turns down.
        let any: Vec<(Occur, Box<dyn Query>)> = bands
            .iter()
            .map(|&band| {
                let q = TermQuery::new(
                    crate::key::band_term(self.fields(), band),
                    IndexRecordOption::Basic,
                );
                (Occur::Should, Box::new(q) as Box<dyn Query>)
            })
            .collect();
        let compiled = self.query_cancelled(visible, 0, 0, cancel)?;
        let mut clauses = vec![
            (Occur::Must, compiled.query),
            (
                Occur::Must,
                Box::new(BooleanQuery::new(any)) as Box<dyn Query>,
            ),
        ];
        // The caller's identical clones share its bands but are never
        // "similar": leave them out before the limit, so they don't take
        // places in the window.
        // Exactly those: the 32-bit term checked against the column, so
        // a torrent whose signature only shares its term stays in.
        if let Some(sig) = except_sig
            && self.fields().sig_terms() != compile::ABSENT
        {
            clauses.push((
                Occur::MustNot,
                crate::key::KeyQuery::sig(self.fields(), sig),
            ));
        }
        let both = BooleanQuery::new(clauses);
        let stopped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let collector = PostFilter {
            ranges: &compiled.filters,
            hot: compiled.hot.as_ref(),
            inner: crate::percolate::TopIds {
                keep: limit,
                cancel: Some(cancel.clone()),
                stopped: stopped.clone(),
            },
        };
        let (top, more, _) = self.reader.searcher().search(&both, &collector)?;
        newest_or_stopped(
            top,
            more,
            stopped.load(std::sync::atomic::Ordering::Relaxed),
            cancel,
        )
    }

    /// Whether the file index holds every torrent the torrent index does
    /// (its committed watermark has reached the torrent index's). It lags
    /// after it's recreated or rebuilt, until it catches up: a file-index
    /// answer is then incomplete, whatever its fields' population says.
    pub fn files_caught_up(&self) -> bool {
        let view = self
            .population
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        view.last_ids[1] >= view.last_ids[0]
    }

    /// The stored names of some hits (for tests and tools; the API reads
    /// names from SQLite).
    pub fn names(&self, hits: &[Hit]) -> Result<Vec<String>> {
        let searcher = self.reader.searcher();
        let mut out = Vec::with_capacity(hits.len());
        for h in hits {
            let q = TermQuery::new(
                Term::from_field_u64(self.fields.id, h.id),
                IndexRecordOption::Basic,
            );
            let top = searcher.search(&q, &TopDocs::with_limit(1).order_by_score())?;
            let name = match top.first() {
                Some((_, addr)) => {
                    let doc: TantivyDocument = searcher.doc(*addr)?;
                    doc.get_first(self.fields.name)
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string()
                }
                None => String::new(),
            };
            out.push(name);
        }
        Ok(out)
    }
}

/// A stored torrent: its row, file tree and enrichment, or `None` if it
/// was deleted.
struct Loaded {
    row: lodestar_store::TorrentRow,
    tree: lodestar_store::FileTree,
    enriched: DocEnrichment,
}

impl Loaded {
    /// What decides which of its flagged files count as padding.
    fn layout(&self) -> lodestar_classify::payload::Layout {
        lodestar_store::hold_sig::layout(self.row.piece_len, self.row.flags)
    }
}

fn load(store: &mut Store, id: i64) -> Result<Option<Loaded>> {
    // A row this build can't read is passed by, never retried: the same
    // read fails the same way every time, and retrying it would stall
    // every torrent after it (SEARCH-03).
    // Indexed whatever the core gate says: search serves each hit through
    // `Store::serves`, so one the gate holds back is found once the core
    // re-judge has judged it, with no re-index.
    let row = match store.torrent_indexable(id) {
        Err(e) if e.is_row_fault() => {
            unreadable(id, "row");
            return Ok(None);
        }
        row => row?,
    };
    let Some(row) = row else { return Ok(None) };
    // The enrichment carries the `type:` tag that hides adult content, so
    // a torrent whose enrichment can't be read is never indexed without
    // it: it's left out (fail closed).
    let Some((enriched, recorded)) = stored_enrichment(store, id)? else {
        return Ok(None);
    };
    // A file list the store refuses only loses the torrent its files,
    // and its name stays searchable, but only once it has a readable
    // enrichment record. Enrichment never gets to a torrent without its
    // files, so without one it would stay untagged for good.
    let tree = match store.files(id) {
        Err(e) if e.is_row_fault() => {
            unreadable(id, "files");
            if !recorded {
                return Ok(None);
            }
            Some(lodestar_store::FileTree {
                encoding: lodestar_metainfo::TextEncoding::UTF8,
                files: Vec::new(),
            })
        }
        files => files?,
    };
    Ok(tree.map(|tree| Loaded {
        row,
        tree,
        enriched,
    }))
}

/// Logs that part of torrent `id` couldn't be read, so it was indexed
/// without it, or (its row) not at all.
/// At most this many are logged per process: a downgrade can leave every
/// row of a large store unreadable, and a rebuild would log each.
const UNREADABLE_LOGGED: u64 = 1_000;

fn unreadable(id: i64, part: &'static str) {
    static LOGGED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    if LOGGED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < UNREADABLE_LOGGED {
        lodestar_log::log_event!(
            crate::log_events::TORRENT_UNREADABLE,
            torrent_id = id as u64,
            part = part
        );
    }
}

/// `read`'s value, or `T::default()` when it failed on a row fault in the
/// part named `part` of torrent `id`.
fn or_unreadable<T: Default>(
    read: lodestar_store::Result<T>,
    id: i64,
    part: &'static str,
) -> Result<T> {
    match read {
        Err(e) if e.is_row_fault() => {
            unreadable(id, part);
            Ok(T::default())
        }
        r => Ok(r?),
    }
}

/// The torrent's document, with its enrichment when it has a readable
/// one. A record the codec rejects is left out: the writer's backfill
/// derives it again and logs the torrent for reindexing. Any other part
/// that fails on a row fault is left out too, and logged.
fn torrent_doc(store: &mut Store, t: &Loaded, sources: &mut SourceNames) -> Result<TorrentDoc> {
    let id = t.row.id;
    let mut doc = TorrentDoc::new(&t.row, &t.tree);
    doc.enriched = t.enriched.clone();
    doc.enriched.identify(&or_unreadable(
        store.served_identifications(id),
        id,
        "identifications",
    )?);
    doc.provenance.sources = sources.of(store, t.row.sources)?;
    // An imported row's verification is its import record's (IMP-1), read
    // only for imports: the crawler's rows cost nothing extra.
    if t.row.flags & lodestar_store::flags::IMPORTED != 0 {
        // An unreadable record is unknown, which reads as `imported`:
        // never the `yes` a missing record of a full import gets.
        let record = match store.import_quality(id) {
            Err(e) if e.is_row_fault() => {
                unreadable(id, "import");
                Some(lodestar_store::import::Verification::Unknown)
            }
            r => r?.map(|q| q.verification),
        };
        doc.provenance.verified = crate::doc::stored_verified(t.row.flags, t.row.info_size, record);
    }
    Ok(doc)
}

/// The `source:` term of each source bit (SRC-3), read from the store's
/// registry when a torrent names a bit not seen yet. Ids are never
/// reused and a plugin's id never changes, so an entry never goes stale.
#[derive(Debug, Default)]
struct SourceNames {
    names: Vec<Option<String>>,
    /// Bits looked up: registered, or found unregistered once (a
    /// corrupt bit, read again only after the next new source).
    known: u64,
}

impl SourceNames {
    fn of(&mut self, store: &Store, bits: u64) -> Result<Vec<String>> {
        if bits & !self.known != 0 {
            let rows = store.sources()?;
            self.names = vec![None; usize::from(lodestar_store::MAX_SOURCES)];
            for r in rows {
                self.names[usize::from(r.id.get())] = crate::doc::source_term(&r.plugin);
            }
            self.known |= bits;
            self.known |= self
                .names
                .iter()
                .enumerate()
                .filter(|(_, n)| n.is_some())
                .fold(0, |m, (i, _)| m | 1 << i);
        }
        Ok((0..64)
            .filter(|b| bits >> b & 1 == 1)
            .filter_map(|b| self.names.get(b).cloned().flatten())
            .collect())
    }
}

/// The enrichment half of torrent `id`'s document, and whether it came
/// from a record that decoded. `None` when the record's row can't be
/// read (logged): the torrent is then left out, never indexed without
/// its `type:` tag.
fn stored_enrichment(store: &mut Store, id: i64) -> Result<Option<(DocEnrichment, bool)>> {
    let e = match store.enrichment(id) {
        Err(e) if e.is_row_fault() => {
            unreadable(id, "enrichment");
            return Ok(None);
        }
        e => e?,
    };
    if let Some(e) = e {
        match Record::decode(&e.data) {
            Ok(record) => {
                // An empty or unreadable `comp` only loses the shares.
                let comp = Composition::decode(&e.comp).ok();
                return Ok(Some((DocEnrichment::new(&record, comp.as_ref()), true)));
            }
            Err(_) => lodestar_log::log_event!(
                crate::log_events::ENRICHMENT_UNREADABLE,
                torrent_id = id as u64
            ),
        }
    }
    Ok(Some((DocEnrichment::default(), false)))
}

/// The enrichment half of torrent `id`'s document.
#[cfg(test)]
fn doc_enrichment(store: &mut Store, id: i64) -> Result<DocEnrichment> {
    Ok(stored_enrichment(store, id)?.unwrap_or_default().0)
}

/// The term an Adult document is indexed with, its effective class
/// (§20.9): what B17's `-type:adult` visibility clause excludes.
fn adult_tag() -> String {
    format!(
        "{}:{}",
        crate::query::TagKey::Type.as_str(),
        lodestar_classify::ContentType::Adult.as_str()
    )
}

/// Whether a document with this enrichment is indexed with `type:adult`.
fn is_adult(e: &DocEnrichment) -> bool {
    e.tags.contains(&adult_tag())
}

/// The tracked fields' population as the latest commits record it, and
/// for each field that became complete while this index was open, the
/// first searcher generation (of its own index's reader) that sees it
/// complete: an older snapshot, such as a lease's, still lacks it there.
#[derive(Debug, Default)]
struct PopView {
    states: [PopState; 2],
    /// The torrent and file indexes' `last_id`s, as of the readers'
    /// latest reload: set at open, and by the writer after both reloads,
    /// so a file searcher taken after reading them holds at least the
    /// files of every torrent up to the second (X-search-files-6).
    last_ids: [i64; 2],
    /// The generation, and what the field was just before (its walk's
    /// last `Backfilling`), for what [`SearchIndex::availability_in`]
    /// tells a lease on an older snapshot.
    ready_since: std::collections::BTreeMap<String, (u64, Availability)>,
}

impl PopView {
    fn new(states: [PopState; 2], last_ids: [i64; 2]) -> PopView {
        PopView {
            states,
            last_ids,
            ready_since: Default::default(),
        }
    }

    fn availability(&self, field: &str) -> Option<Availability> {
        self.states.iter().find_map(|s| s.availability(field))
    }
}

/// What a read-only index (another schema's, serving during a rebuild)
/// records, as recorded: it takes no writes, so nothing is reconciled
/// with this build's generations. A field it recorded at generation 0 has
/// no producer there, an open walk is still open. Without a `pop:` part
/// it predates the contract, when a field only ever came with a full
/// rebuild: each it has is complete, so nothing is recorded.
fn read_only_population(index: &Index, files: &Index) -> Result<[PopState; 2]> {
    Ok([
        payload_of(index)?.population.unwrap_or_default(),
        payload_of(files)?.population.unwrap_or_default(),
    ])
}

/// A collection's ids, sorted, unless the token stopped it partway: then
/// what it gathered is incomplete and never returned as an answer.
fn newest_or_stopped(
    top: Vec<i64>,
    more: bool,
    stopped: bool,
    cancel: &crate::CancelToken,
) -> Result<(Vec<u64>, bool)> {
    if stopped {
        cancel.check()?;
        return Err(Error::Cancelled);
    }
    let mut out: Vec<u64> = top.into_iter().map(|id| id as u64).collect();
    out.sort_unstable();
    Ok((out, more))
}

/// Both indexes' committed `last_id`s, for [`PopView::last_ids`].
fn last_ids(index: &Index, files: &Index) -> Result<[i64; 2]> {
    Ok([payload_of(index)?.last_id, payload_of(files)?.last_id])
}

/// Both indexes' population states, brought up to `gens`.
fn read_population(index: &Index, files: &Index, gens: &Generations) -> Result<[PopState; 2]> {
    Ok([
        population_of(&payload_of(index)?, gens, population::Side::Torrents),
        population_of(&payload_of(files)?, gens, population::Side::Files),
    ])
}

/// One index's writer and how far it has followed the store.
/// X-reindex-dedupe: spans of torrent ids `(lo, hi]` a writer added in
/// one catch-up step, each with the `reindex_log` head read before their
/// rows were. A log entry's write commits with the entry, so an entry at
/// or below that head is already in the documents the step built from
/// the store: replaying it would rebuild the same document. That's what
/// an import does to a following index: enrichment logs each new torrent
/// before the index reaches it, then the index adds it, already
/// enriched, and meets the entry after.
///
/// Memory only, at most [`Fresh::MAX`] spans: a writer that starts
/// afresh (a restart, a retried step's reopened writer) knows none, and
/// only replays what it could have skipped.
#[derive(Debug, Default)]
struct Fresh {
    spans: std::collections::VecDeque<(i64, i64, i64)>,
}

impl Fresh {
    /// Spans kept; past this the two oldest merge into one, with the
    /// lower head (fewer entries covered, never a wrong one).
    const MAX: usize = 4096;

    /// The step added the ids in `(lo, hi]`, reading their rows after
    /// the log's head was `head`.
    fn note(&mut self, lo: i64, hi: i64, head: i64) {
        if hi <= lo {
            return;
        }
        // Ids only grow, so the spans stay in order and each starts where
        // the one before ended.
        debug_assert!(self.spans.back().is_none_or(|&(_, h, _)| h <= lo));
        self.spans.push_back((lo, hi, head));
        self.trim(Self::MAX);
    }

    /// Keeps at most `max` spans: the oldest two merge, with the lower
    /// head, when one starts where the other ends; across a gap (ids no
    /// step read) the older one is dropped instead, so no span claims an
    /// id a step didn't read.
    fn trim(&mut self, max: usize) {
        while self.spans.len() > max {
            let (Some(a), Some(b)) = (self.spans.pop_front(), self.spans.pop_front()) else {
                return;
            };
            if a.1 == b.0 {
                self.spans.push_front((a.0, b.1, a.2.min(b.2)));
            } else {
                self.spans.push_front(b);
            }
        }
    }

    /// Whether the entry `seq` for torrent `id` is already in the
    /// document this writer added for it.
    fn covers(&self, id: i64, seq: i64) -> bool {
        let i = self.spans.partition_point(|&(_, hi, _)| hi < id);
        self.spans
            .get(i)
            .is_some_and(|&(lo, hi, head)| lo < id && id <= hi && seq <= head)
    }

    /// Forgets the spans no entry after `seq` can be covered by.
    fn drop_through(&mut self, seq: i64) {
        while self.spans.front().is_some_and(|&(_, _, head)| head <= seq) {
            self.spans.pop_front();
        }
    }

    fn clear(&mut self) {
        self.spans.clear();
    }
}

struct Side {
    writer: IndexWriter,
    /// Merges its writer runs at once.
    merge_threads: usize,
    last_id: i64,
    /// The last `reindex_log` entry applied.
    reindex_seq: i64,
    /// Its tracked fields' population, committed with the watermarks.
    population: PopState,
    /// Committed segments queued for the purge pass, by how each came to be
    /// queued: those holding a removed torrent's documents, and, from a
    /// start, every one holding deleted documents.
    purge: std::collections::BTreeMap<tantivy::index::SegmentId, Queued>,
    /// The committed segments live at the last purge pass (or the writer's
    /// opening): a segment that appeared since may hold a queued one's
    /// documents, merged into it.
    seen: std::collections::BTreeSet<tantivy::index::SegmentId>,
    /// The torrents this writer added and the log entries their documents
    /// already hold (X-reindex-dedupe).
    fresh: Fresh,
    /// Tests only: the pass asks for nothing to be merged, as when its
    /// rewrite never happens.
    #[cfg(test)]
    hold_merges: bool,
}

impl Side {
    fn new(
        index: &Index,
        heap_bytes: usize,
        merge_threads: usize,
        gens: &Generations,
        side: population::Side,
    ) -> Result<Side> {
        let p = payload_of(index)?;
        // One indexing thread, as `writer_with_num_threads(1, ..)` gives.
        let writer: IndexWriter = index.writer_with_options(
            tantivy::indexer::IndexWriterOptions::builder()
                .num_worker_threads(1)
                .memory_budget_per_thread(heap_bytes)
                .num_merge_threads(merge_threads)
                .build(),
        )?;
        // Besides its size-tiered merges, the policy merges a segment's
        // size level once one of its segments is more than a tenth
        // deleted, for segments up to `POLICY_MAX_DOCS`.
        let mut policy = tantivy::merge_policy::LogMergePolicy::default();
        policy.set_del_docs_ratio_before_merge(MERGE_DELETED_RATIO);
        policy.set_max_docs_before_merge(POLICY_MAX_DOCS);
        writer.set_merge_policy(Box::new(policy));
        // Which committed segments hold a removed torrent isn't recorded
        // across a restart: every one with deleted documents is queued,
        // and the pass's budget bounds what that costs.
        let metas = index.searchable_segment_metas()?;
        let purge = metas
            .iter()
            .filter(|m| m.num_deleted_docs() > 0)
            .map(|m| (m.id(), Queued::Removal))
            .collect();
        let seen = metas.iter().map(|m| m.id()).collect();
        Ok(Side {
            writer,
            merge_threads,
            last_id: p.last_id,
            reindex_seq: p.reindex_seq,
            population: population_of(&p, gens, side),
            purge,
            seen,
            fresh: Fresh::default(),
            #[cfg(test)]
            hold_merges: false,
        })
    }

    /// Queues for the purge pass the committed segments holding the
    /// documents `term` matches in `reader`: a removed torrent's, about to
    /// be deleted. Documents not committed yet aren't in a segment to
    /// queue.
    fn queue_removed(&mut self, reader: &IndexReader, term: Term) -> Result<()> {
        let searcher = reader.searcher();
        let q = TermQuery::new(term, IndexRecordOption::Basic);
        let found = searcher.search(&q, &tantivy::collector::DocSetCollector)?;
        for d in found {
            let id = searcher.segment_reader(d.segment_ord).segment_id();
            // A removal since the pass asked for its rewrite counts again.
            self.purge.insert(id, Queued::Removal);
        }
        Ok(())
    }

    /// Asks the writer's merge threads to rewrite, each on its own, the
    /// queued segments that still hold deleted documents, most deleted
    /// first, up to `budget` documents (at least one segment). A
    /// rewrite drops the deleted documents, their stored fields and terms
    /// included, and the old segment's files are deleted once it's
    /// committed. A segment the merge policy merges anyway (over
    /// [`MERGE_DELETED_RATIO`] deleted, up to [`POLICY_MAX_DOCS`]) is left
    /// to it. A segment stays queued until it's gone, so one whose rewrite
    /// didn't happen is asked again next pass. Returns the segments asked
    /// for, or `None`, with nothing asked, when the segments couldn't be
    /// read. Nothing here waits for a merge.
    fn purge_deleted(&mut self, budget: usize) -> Option<usize> {
        let metas = self.writer.index().searchable_segment_metas().ok()?;
        let live: std::collections::BTreeMap<_, _> = metas.iter().map(|m| (m.id(), m)).collect();
        // A segment queued for a removal that's gone may have been merged
        // by the policy, which may have carried the removal's delete into
        // what replaced it (one committed while the merge ran), whether or
        // not a pass had asked for its rewrite: every segment new since the
        // last pass that holds deleted documents is queued in its place.
        // Those going in turn, or being asked for, trigger nothing more.
        let lost = self
            .purge
            .iter()
            .any(|(id, q)| q.fires() && !live.contains_key(id));
        if lost {
            for m in &metas {
                if !self.seen.contains(&m.id()) && m.num_deleted_docs() > 0 {
                    self.purge.entry(m.id()).or_insert(Queued::Derived);
                }
            }
        }
        self.seen = live.keys().copied().collect();
        self.purge
            .retain(|id, _| live.get(id).is_some_and(|m| m.num_deleted_docs() > 0));
        let mut due: Vec<&tantivy::SegmentMeta> = self
            .purge
            .keys()
            .filter_map(|id| live.get(id).copied())
            .filter(|m| !left_to_policy(m))
            .collect();
        due.sort_by_key(|m| std::cmp::Reverse(m.num_deleted_docs()));
        let mut docs = 0usize;
        let mut asked = 0;
        for m in due {
            if asked > 0 && docs + m.max_doc() as usize > budget {
                break;
            }
            docs += m.max_doc() as usize;
            // The merge runs in the background whether or not its result
            // is awaited.
            #[cfg(test)]
            let held = self.hold_merges;
            #[cfg(not(test))]
            let held = false;
            if !held {
                drop(self.writer.merge(&[m.id()]));
            }
            let removal = self.purge.get(&m.id()).is_some_and(|q| q.fires());
            self.purge.insert(m.id(), Queued::Asked { removal });
            asked += 1;
        }
        Some(asked)
    }

    fn commit(&mut self, reader: &IndexReader) -> Result<()> {
        let mut prepared = self.writer.prepare_commit()?;
        prepared.set_payload(&format!(
            "{PAYLOAD_PREFIX}{};reindex:{};pop:{}",
            self.last_id,
            self.reindex_seq,
            self.population.encode()
        ));
        prepared.commit()?;
        reader.reload()?;
        Ok(())
    }
}

/// Whether the writers' merge policy merges `m` anyway (over
/// [`MERGE_DELETED_RATIO`] deleted, up to [`POLICY_MAX_DOCS`]), so the
/// purge pass leaves it queued without asking for its rewrite. The policy
/// uses the same `deleted / max_doc` share, and caps by live documents
/// where this caps by `max_doc`, so this never leaves it a segment the
/// policy skips: a segment near the line may be merged by both, never by
/// neither.
fn left_to_policy(m: &tantivy::SegmentMeta) -> bool {
    let share = f64::from(m.num_deleted_docs()) / f64::from(m.max_doc().max(1));
    share > f64::from(MERGE_DELETED_RATIO) && m.max_doc() as usize <= POLICY_MAX_DOCS
}

/// How a segment came to be in the purge queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Queued {
    /// It holds a removed torrent's documents, or held deleted documents
    /// when the writer opened.
    Removal,
    /// It appeared while a removal's segment was merged away.
    Derived,
    /// A pass asked for its rewrite; `removal` when it was queued for a
    /// removal (or at open). The policy may have merged it first, carrying
    /// a removal's delete into what replaced it, so such an entry going
    /// sets off the rule for a gone segment, once: what that queues is
    /// `Derived`.
    Asked { removal: bool },
}

impl Queued {
    /// Whether this entry's segment going queues the segments that
    /// appeared since.
    fn fires(self) -> bool {
        matches!(self, Queued::Removal | Queued::Asked { removal: true })
    }
}

/// What one [`Indexer::catch_up_counted`] step did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CatchUp {
    /// Torrents new to the index. A re-indexed torrent counts only as
    /// replayed, whatever its class.
    pub added: usize,
    /// How many of `added` are Adult: indexed with `type:adult`, the term
    /// the visibility clause `-type:adult` excludes, so the count and
    /// search agree (§20.9).
    pub adult_added: usize,
    /// `reindex_log` entries replayed.
    pub replayed: usize,
    /// How many of `replayed` the step's own adds already held, so no
    /// document was rewritten for them (X-reindex-dedupe).
    pub covered: usize,
    /// Torrents re-indexed by a population backfill
    /// ([`crate::population`]), counted once whichever index needed it.
    pub backfilled: usize,
    /// Ids the watermarks moved past without adding a torrent: deleted,
    /// not served, or unreadable (SEARCH-03). Still progress: a step of
    /// nothing else hasn't caught up with the store.
    pub passed: usize,
}

/// Adds torrents to both indexes in id order and commits each with its
/// watermark.
pub struct Indexer {
    index: SearchIndex,
    torrents: Side,
    files: Side,
    pending: usize,
    sources: SourceNames,
    /// When the last purge pass ran, or the writer opened.
    last_purge: std::time::Instant,
    /// A purge pass has run since the writer opened.
    purged: bool,
    /// Tests only: the next replay of this torrent fails reading its
    /// document, once, as a store read can (a busy database).
    #[cfg(test)]
    pub(crate) fail_doc: Option<i64>,
    /// Tests only: called once, right after a step loads its first new
    /// row.
    #[cfg(test)]
    after_rows: Option<Box<dyn FnOnce() + Send>>,
    /// Tests only: replay every entry, as before X-reindex-dedupe.
    #[cfg(test)]
    no_skips: bool,
}

/// The first purge pass waits this long after the writer opens (or the
/// interval, if that's shorter); later ones wait the interval.
pub const FIRST_PURGE_AFTER: std::time::Duration = std::time::Duration::from_secs(300);

/// The documents one purge pass asks to rewrite at most, across the
/// segments it takes ([`Indexer::purge_deleted_if_due`]); a single larger
/// segment is still taken. The rest wait for the next pass.
pub const PURGE_DOCS: usize = 1_000_000;

/// The writers' merge policy merges a segment's size level once one of
/// its segments is more than this share deleted.
pub const MERGE_DELETED_RATIO: f32 = 0.1;

/// The largest segment the merge policy merges, by deletes or by size.
pub const POLICY_MAX_DOCS: usize = 10_000_000;

/// Merges each writer runs at once: tantivy's default, kept for the live
/// writers.
pub const MERGE_THREADS: usize = 4;

/// Merges each of the rebuild's writers runs at once (X-rebuild-scale-cpu,
/// the runner's call): the rebuild leaves cores to search, and one merge
/// of at most [`POLICY_MAX_DOCS`] documents holds about 0.5 GB on the
/// torrent index and 0.22 GB on the file index
/// (`docs/decisions/2026-12-18-X-rebuild-scale-mem.md`), so this bounds
/// the build's merging at about 0.72 GB.
pub const BUILD_MERGE_THREADS: usize = 1;

impl std::fmt::Debug for Indexer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Indexer")
            .field("last_id", &self.torrents.last_id)
            .field("files_last_id", &self.files.last_id)
            .field("pending", &self.pending)
            .finish()
    }
}

impl Indexer {
    /// Merges each of its writers runs at once: torrents, files.
    pub fn merge_threads(&self) -> (usize, usize) {
        (self.torrents.merge_threads, self.files.merge_threads)
    }

    /// The highest id added to the torrent index (committed or not).
    pub fn last_id(&self) -> i64 {
        self.torrents.last_id
    }

    /// Torrents added or replaced since the last commit.
    pub fn pending(&self) -> usize {
        self.pending
    }

    /// The last `reindex_log` entry both indexes have applied: what this
    /// writer records as its reader's watermark after a commit
    /// (X-reindex-log-prune). Between commits it may run ahead of what's
    /// on disk, so it's read only straight after [`Indexer::commit`].
    pub fn reindex_seq(&self) -> i64 {
        self.torrents.reindex_seq.min(self.files.reindex_seq)
    }

    /// Indexes up to `limit` torrents stored after the watermarks, then
    /// re-indexes torrents changed since (upgraded partial imports, new
    /// enrichment) and those a population backfill still has to visit.
    /// Returns how many ids it moved past (torrents added or replaced,
    /// and ids passed by: deleted, not served or unreadable): 0 once
    /// caught up, so `while catch_up(..)? > 0` never stops at a run of
    /// passed ids.
    pub fn catch_up(&mut self, store: &mut Store, limit: usize) -> Result<usize> {
        let c = self.catch_up_counted(store, limit)?;
        Ok(c.added + c.replayed + c.backfilled + c.passed)
    }

    /// [`Indexer::catch_up`], counting the torrents added and the
    /// `reindex_log` entries replayed apart (see [`CatchUp`]).
    pub fn catch_up_counted(&mut self, store: &mut Store, limit: usize) -> Result<CatchUp> {
        for side in [&mut self.torrents, &mut self.files] {
            if side.last_id == 0 && side.reindex_seq == 0 {
                // A new index reads every torrent's current data, so the
                // changes logged before it started are already in it.
                side.reindex_seq = store.reindex_head()?;
            }
        }
        // X-reindex-dedupe: the log's head, read before the step reads its
        // new rows, so every entry up to it is already in the documents
        // those rows give. Two properties make that so:
        // - An entry's seq is issued inside the write transaction that
        //   makes its change (`INSERT INTO reindex_log` beside the
        //   change), and SQLite runs one write transaction at a time: an
        //   entry at or below the head read is committed, and so is its
        //   change. An uncommitted one is invisible to the head too.
        // - The store's reader runs each statement in autocommit, each on
        //   a snapshot at least as new as the one before, so the row reads
        //   below see at least what this head read saw.
        // Read on every step, idle polls too (two primary-key lookups); a
        // step that added nothing notes no span.
        let head = store.reindex_head()?;
        let before = [self.torrents.last_id, self.files.last_id];
        let mut counted = self.catch_up_new(store, limit)?;
        for (side, lo) in [&mut self.torrents, &mut self.files]
            .into_iter()
            .zip(before)
        {
            side.fresh.note(lo, side.last_id, head);
        }
        let after = self.torrents.reindex_seq.min(self.files.reindex_seq);
        let entries = store.reindex_after(after, limit)?;
        // An entry is replayed from the row as it is now, not as the entry
        // logged it, so one whose torrent has a later entry in this step
        // adds nothing that later one won't: only the last is applied.
        let last: std::collections::HashMap<i64, i64> =
            entries.iter().map(|&(seq, id)| (id, seq)).collect();
        #[cfg(test)]
        let skips = !self.no_skips;
        #[cfg(not(test))]
        let skips = true;
        for (seq, id) in entries {
            let fields = &self.index.fields;
            // Ids past a watermark get their current data when reached;
            // those this writer added since the entry was logged already
            // have it, and an entry its torrent's later one supersedes
            // needs nothing.
            let due = |side: &Side| seq > side.reindex_seq && id <= side.last_id;
            let (torrents_due, files_due) = (due(&self.torrents), due(&self.files));
            let superseded = skips && last.get(&id).is_some_and(|&l| l > seq);
            let skipped = |side: &Side| skips && (superseded || side.fresh.covers(id, seq));
            let torrents_covered = torrents_due && skipped(&self.torrents);
            let files_covered = files_due && skipped(&self.files);
            if (torrents_due || files_due)
                && torrents_due == torrents_covered
                && files_due == files_covered
            {
                counted.covered += 1;
            }
            let torrents_due = torrents_due && !torrents_covered;
            let files_due = files_due && !files_covered;
            // Read only for an index that takes it, so an unreadable row
            // is reported once per index pass, not for every entry.
            let t = if torrents_due || files_due {
                load(store, id)?
            } else {
                None
            };
            // Every read that can fail comes first, before an index moves
            // its `reindex_seq` past the entry or queues the old
            // document's delete: a step that fails partway leaves nothing
            // half-applied that a retry on the same writer would skip
            // (SEARCH-06).
            let doc = match &t {
                Some(t) if torrents_due => {
                    #[cfg(test)]
                    if self.fail_doc == Some(id) {
                        self.fail_doc = None;
                        return Err(Error::Corrupt("test: a store read failed"));
                    }
                    Some(torrent_doc(store, t, &mut self.sources)?)
                }
                _ => None,
            };
            let term = Term::from_field_u64(fields.id, id as u64);
            let ff = &self.index.files.fields;
            let file_term = Term::from_field_u64(ff.torrent, id as u64);
            // No longer stored: its segments are queued for the purge
            // pass, whatever their deleted share.
            if t.is_none() {
                if torrents_due {
                    self.torrents
                        .queue_removed(&self.index.reader, term.clone())?;
                }
                if files_due {
                    self.files
                        .queue_removed(&self.index.files.reader, file_term.clone())?;
                }
            }
            let torrents = &mut self.torrents;
            if seq > torrents.reindex_seq {
                torrents.reindex_seq = seq;
                if torrents_due {
                    crate::delete::delete_term(&torrents.writer, term);
                    if let Some(doc) = doc {
                        torrents
                            .writer
                            .add_document(doc.to_document_for(fields, &self.index.generations))?;
                    }
                }
            }
            let files = &mut self.files;
            if seq > files.reindex_seq {
                files.reindex_seq = seq;
                if files_due {
                    crate::delete::delete_term(&files.writer, file_term);
                    if let Some(t) = &t {
                        for d in files::file_documents(id as u64, &t.tree, t.layout(), ff) {
                            files.writer.add_document(d)?;
                        }
                    }
                }
            }
            self.pending += 1;
            counted.replayed += 1;
        }
        for side in [&mut self.torrents, &mut self.files] {
            side.fresh.drop_through(side.reindex_seq);
        }
        // A backfill takes what's left of the step, but at least an
        // eighth of it, so a busy crawl slows it without starving it.
        let budget = limit
            .saturating_sub(counted.added + counted.replayed)
            .max(limit / 8)
            .max(1);
        counted.backfilled = self.backfill(store, budget)?;
        Ok(counted)
    }

    /// Re-indexes up to `budget` torrents for the indexes with a
    /// population walk under way, from the store as it is now: a torrent
    /// deleted meanwhile is dropped, one changed since is also replayed
    /// from its `reindex_log` entry. The walks' cursors commit with the
    /// documents, so a restart resumes them. Returns the torrents
    /// re-indexed.
    ///
    /// When both indexes walk, they go in lockstep from the lower cursor:
    /// each torrent is read from the store once and written to each index
    /// whose walk covers it, and only that one torrent is held at a time
    /// (its metadata, from untrusted peers, can be large).
    fn backfill(&mut self, store: &mut Store, budget: usize) -> Result<usize> {
        let ranges = [
            self.torrents.population.pending(),
            self.files.population.pending(),
        ];
        let Some(from) = ranges.iter().flatten().map(|r| r.0).min() else {
            return Ok(0);
        };
        let high = ranges.iter().flatten().map(|r| r.1).max().unwrap_or(from);
        let covers = |side: usize, id: i64| ranges[side].is_some_and(|(a, h)| id > a && id <= h);
        let ids = store.ids_after(from, budget)?;
        // Fewer than asked for: nothing more is stored up to `high`.
        let mut to = if ids.len() < budget { high } else { from };
        for &id in &ids {
            if id > high {
                to = high;
                break;
            }
            to = to.max(id);
        }
        let (fields, ff) = (self.index.fields, self.index.files.fields);
        // STORE-03's walk also clears documents with no `torrents` row at
        // all (a promotion a power loss rolled back leaves its item's id
        // unverified again): the whole span it covers goes first, then
        // what the store has comes back. A delete touches only earlier
        // adds, so the documents re-read below stay.
        for (side, field) in [(0, fields.id), (1, ff.torrent)] {
            let state = [&self.torrents.population, &self.files.population][side];
            let Some(walk) = state.get(population::RESYNC).and_then(|r| r.walk) else {
                continue;
            };
            let (a, b) = (from.max(walk.cursor), to.min(walk.high));
            if a < b {
                use std::ops::Bound::{Excluded, Included};
                let span = tantivy::query::RangeQuery::new(
                    Excluded(Term::from_field_u64(field, a.max(0) as u64)),
                    Included(Term::from_field_u64(field, b as u64)),
                );
                let w = match side {
                    0 => &mut self.torrents.writer,
                    _ => &mut self.files.writer,
                };
                w.delete_query(Box::new(span))?;
            }
        }
        let mut n = 0;
        for id in ids {
            if id > high {
                break;
            }
            let (torrents, files) = (covers(0, id), covers(1, id));
            if !torrents && !files {
                continue;
            }
            let t = load(store, id)?;
            if torrents {
                let w = &mut self.torrents.writer;
                crate::delete::delete_term(w, Term::from_field_u64(fields.id, id as u64));
                if let Some(t) = &t {
                    let doc = torrent_doc(store, t, &mut self.sources)?;
                    w.add_document(doc.to_document_for(&fields, &self.index.generations))?;
                }
            }
            if files {
                let w = &mut self.files.writer;
                crate::delete::delete_term(w, Term::from_field_u64(ff.torrent, id as u64));
                if let Some(t) = &t {
                    for d in files::file_documents(id as u64, &t.tree, t.layout(), &ff) {
                        w.add_document(d)?;
                    }
                }
            }
            n += 1;
        }
        // Every id up to `to` that a walk covers was just re-indexed.
        let mut moved = false;
        for side in [&mut self.torrents, &mut self.files] {
            let before = side.population.clone();
            side.population.advance(to);
            moved |= side.population != before;
        }
        self.pending += n;
        // A step that only moved a cursor (the walk's last ids were
        // deleted) is still work to commit: otherwise an idle indexer,
        // which commits only what's pending, would leave the field one
        // step short of complete for good.
        if moved {
            self.pending = self.pending.max(1);
        }
        Ok(n)
    }

    /// Whether both indexes have followed the store up to torrent `id`
    /// and `reindex_log` entry `seq`.
    pub fn reached(&self, id: i64, seq: i64) -> bool {
        [&self.torrents, &self.files]
            .iter()
            .all(|s| s.last_id >= id && s.reindex_seq >= seq)
    }

    /// How far it is from torrent `id` and `reindex_log` entry `seq`: the
    /// ids plus the entries still ahead of the index furthest behind. An
    /// upper bound on what's left (ids can have gaps).
    pub fn behind(&self, id: i64, seq: i64) -> u64 {
        [&self.torrents, &self.files]
            .iter()
            .map(|s| (id - s.last_id).max(0) as u64 + (seq - s.reindex_seq).max(0) as u64)
            .max()
            .unwrap_or(0)
    }

    /// Adds the torrents after the watermarks and counts them.
    fn catch_up_new(&mut self, store: &mut Store, limit: usize) -> Result<CatchUp> {
        let from = self.torrents.last_id.min(self.files.last_id);
        let ids = store.ids_after(from, limit)?;
        let mut c = CatchUp::default();
        for id in ids {
            // Deleted between the reads: nothing to index.
            let t = load(store, id)?;
            #[cfg(test)]
            if let Some(f) = self.after_rows.take() {
                f();
            }
            // The class of a torrent counted here, from its document when
            // the torrent index takes it.
            let mut class = None;
            if id > self.torrents.last_id {
                if let Some(t) = &t {
                    let doc = torrent_doc(store, t, &mut self.sources)?;
                    class = Some(is_adult(&doc.enriched));
                    self.torrents.writer.add_document(
                        doc.to_document_for(&self.index.fields, &self.index.generations),
                    )?;
                }
                self.torrents.last_id = id;
            }
            if id > self.files.last_id {
                if let Some(t) = &t {
                    for d in files::file_documents(
                        id as u64,
                        &t.tree,
                        t.layout(),
                        &self.index.files.fields,
                    ) {
                        self.files.writer.add_document(d)?;
                    }
                }
                self.files.last_id = id;
            }
            if t.is_none() {
                c.passed += 1;
            } else {
                self.pending += 1;
                c.added += 1;
                // Only the file index was behind: the class it would have.
                let adult =
                    class.unwrap_or_else(|| t.as_ref().is_some_and(|t| is_adult(&t.enriched)));
                c.adult_added += usize::from(adult);
            }
        }
        Ok(c)
    }

    /// STORE-03: deletes the documents of torrents above `stored` (the
    /// store's highest id) from both indexes and commits. A power loss
    /// rolled those torrents back out of the store after this index took
    /// them; their ids are never issued again, so nothing replaces the
    /// documents. The watermarks stay where they are.
    pub(crate) fn drop_above(&mut self, stored: i64) -> Result<()> {
        use std::ops::Bound::{Excluded, Unbounded};
        let above = |field| {
            Box::new(tantivy::query::RangeQuery::new(
                Excluded(Term::from_field_u64(field, stored.max(0) as u64)),
                Unbounded,
            ))
        };
        self.torrents
            .writer
            .delete_query(above(self.index.fields.id))?;
        self.files
            .writer
            .delete_query(above(self.index.files.fields.torrent))?;
        // The documents those spans name may be gone.
        self.torrents.fresh.clear();
        self.files.fresh.clear();
        self.pending = self.pending.max(1);
        self.commit()
    }

    /// STORE-03: starts a walk, on both indexes, that re-reads every
    /// torrent up to the watermark from the store, and commits it. After
    /// a power loss rolled back `reindex_log` entries this index applied,
    /// some documents hold changes the store no longer has; the walk
    /// replaces each with the store's and drops those whose torrent is
    /// gone. It runs in bounded batches with the live indexer's other
    /// work and resumes after a restart.
    pub(crate) fn resync(&mut self) -> Result<()> {
        for side in [&mut self.torrents, &mut self.files] {
            side.population.resync(side.last_id);
        }
        self.pending = self.pending.max(1);
        self.commit()
    }

    /// X-index-watermark-guard: [`Indexer::resync`] for an index whose
    /// `reindex_log` watermark is below `through`, the highest seq the
    /// log's prune may have taken. The walk re-reads every torrent from
    /// the store, which carries every change those entries named, so the
    /// watermark rises to `through` in the same commit: the entries still
    /// in the log replay on top, and a restart mid-walk resumes it rather
    /// than finding the index behind again.
    pub(crate) fn resync_through(&mut self, through: i64) -> Result<()> {
        for side in [&mut self.torrents, &mut self.files] {
            side.population.resync(side.last_id);
            side.reindex_seq = side.reindex_seq.max(through);
        }
        self.pending = self.pending.max(1);
        self.commit()
    }

    /// Commits what's pending with the watermarks and makes it
    /// searchable. The file index commits first, so a `file:(…)` clause
    /// rarely names a torrent the torrent index doesn't have yet; if it
    /// does, that torrent simply isn't found until it's indexed.
    pub fn commit(&mut self) -> Result<()> {
        self.files.commit(&self.index.files.reader)?;
        self.torrents.commit(&self.index.reader)?;
        self.pending = 0;
        let states = [
            self.torrents.population.clone(),
            self.files.population.clone(),
        ];
        let generation = |r: &IndexReader| r.searcher().generation().generation_id();
        let seen = [
            generation(&self.index.reader),
            generation(&self.index.files.reader),
        ];
        let mut view = self
            .index
            .population
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        for (i, state) in states.iter().enumerate() {
            for f in state.fields() {
                let ready = state.availability(f) == Some(Availability::Ready);
                let was = view.availability(f);
                if ready && was != Some(Availability::Ready) {
                    let before = was.unwrap_or(Availability::NoProducer);
                    view.ready_since.insert(f.to_owned(), (seen[i], before));
                }
            }
        }
        view.states = states;
        // After both reloads: a reader of these sees searchers at least
        // as new (X-search-files-6).
        view.last_ids = [self.torrents.last_id, self.files.last_id];
        drop(view);
        // After both reloads, so the files they replaced are unmapped
        // unless a searcher still holds them.
        self.index.mmaps.prune();
        Ok(())
    }

    /// Runs the purge pass once `every` has passed since the last one, or
    /// [`FIRST_PURGE_AFTER`] (at most `every`) since the writer opened for
    /// the first: the segments holding a removed torrent's
    /// documents (no longer stored), and, from a start, every segment
    /// holding deleted documents, are rewritten without them in the
    /// background, up to [`PURGE_DOCS`] documents a pass on each side.
    /// What's left waits for the next pass. Call it with nothing pending:
    /// only committed segments are taken. Returns the segments asked for.
    /// It never waits for a merge; when the segments can't be read, it
    /// asks for nothing and tries again at the next call.
    pub fn purge_deleted_if_due(&mut self, every: std::time::Duration) -> usize {
        let now = std::time::Instant::now();
        let wait = if self.purged {
            every
        } else {
            every.min(FIRST_PURGE_AFTER)
        };
        if now.duration_since(self.last_purge) < wait {
            return 0;
        }
        let Some(asked) = self.purge_now(PURGE_DOCS) else {
            return 0;
        };
        (self.last_purge, self.purged) = (now, true);
        asked
    }

    /// One purge pass with `budget` documents a side, due or not; `None`
    /// when either side's segments couldn't be read.
    pub(crate) fn purge_now(&mut self, budget: usize) -> Option<usize> {
        let t = self.torrents.purge_deleted(budget)?;
        let f = self.files.purge_deleted(budget)?;
        Some(t + f)
    }

    /// The segments queued for the purge pass, on each side: for tests.
    #[cfg(test)]
    pub(crate) fn purge_queued(&self) -> [usize; 2] {
        [self.torrents.purge.len(), self.files.purge.len()]
    }

    /// Waits for background merges, for benchmarks and shutdown.
    pub fn finish(self) -> Result<()> {
        self.files.writer.wait_merging_threads()?;
        self.torrents.writer.wait_merging_threads()?;
        self.index.files.reader.reload()?;
        self.index.reader.reload()?;
        Ok(())
    }
}

/// Collects torrent ids from the `id` fast field: at most `left` across
/// all segments, setting `over` when a match had to be left out.
struct IdsCollector {
    left: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    over: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

struct IdsSegment {
    col: tantivy::columnar::Column<u64>,
    ids: Vec<u64>,
    left: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    over: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl tantivy::collector::Collector for IdsCollector {
    type Fruit = Vec<u64>;
    type Child = IdsSegment;

    fn for_segment(
        &self,
        _: tantivy::SegmentOrdinal,
        reader: &tantivy::SegmentReader,
    ) -> tantivy::Result<IdsSegment> {
        Ok(IdsSegment {
            col: reader.fast_fields().u64("id")?,
            ids: Vec::new(),
            left: self.left.clone(),
            over: self.over.clone(),
        })
    }

    fn requires_scoring(&self) -> bool {
        false
    }

    fn merge_fruits(&self, fruits: Vec<Vec<u64>>) -> tantivy::Result<Vec<u64>> {
        Ok(fruits.concat())
    }
}

impl tantivy::collector::SegmentCollector for IdsSegment {
    type Fruit = Vec<u64>;

    fn collect(&mut self, doc: tantivy::DocId, _: tantivy::Score) {
        use std::sync::atomic::Ordering::Relaxed;
        let Some(id) = self.col.first(doc) else {
            return;
        };
        let mut left = self.left.load(Relaxed);
        let taken = loop {
            if left == 0 {
                break false;
            }
            match self
                .left
                .compare_exchange_weak(left, left - 1, Relaxed, Relaxed)
            {
                Ok(_) => break true,
                Err(now) => left = now,
            }
        };
        if taken {
            self.ids.push(id);
        } else {
            self.over.store(true, Relaxed);
        }
    }

    fn harvest(self) -> Vec<u64> {
        self.ids
    }
}

#[cfg(test)]
mod unreadable_tests {
    use super::*;
    use lodestar_store::rusqlite::{self, ffi};

    /// SEARCH-03: a side read (enrichment, identifications) that fails on a
    /// row fault leaves that part out; any other failure still fails the
    /// step, to be retried.
    #[test]
    fn a_row_fault_in_a_side_read_is_left_out_and_anything_else_fails() {
        let left_out: Option<u8> = or_unreadable(
            Err(lodestar_store::Error::Corrupt("enrichment")),
            1,
            "enrichment",
        )
        .unwrap();
        assert_eq!(left_out, None);
        let conversion =
            lodestar_store::Error::Sqlite(rusqlite::Error::IntegralValueOutOfRange(0, 9));
        assert_eq!(
            or_unreadable::<Vec<u8>>(Err(conversion), 1, "identifications").unwrap(),
            Vec::<u8>::new()
        );
        let busy = lodestar_store::Error::Sqlite(rusqlite::Error::SqliteFailure(
            ffi::Error::new(ffi::SQLITE_BUSY),
            None,
        ));
        assert!(or_unreadable::<u8>(Err(busy), 1, "enrichment").is_err());
        assert_eq!(or_unreadable(Ok(7u8), 1, "enrichment").unwrap(), 7);
    }
}

#[cfg(test)]
mod population_tests {
    use super::*;
    use tantivy::query::AllQuery;

    const HEAP: usize = 15 << 20;

    /// This build's generations with `payload_sig`'s producer shipping
    /// its next one, so every existing index walks it.
    fn sig_shipped() -> Generations {
        let g = Generations::current();
        let next = g.get("payload_sig").unwrap() + 1;
        g.with("payload_sig", next)
    }

    fn store(n: usize) -> Store {
        let mut store = Store::open_in_memory(lodestar_store::StoreConfig::default()).unwrap();
        for i in 0..n {
            add_one(&mut store, i);
        }
        store
    }

    /// Stores torrent number `i` of [`store`]'s kind.
    fn add_one(store: &mut Store, i: usize) {
        use lodestar_bencode::{OwnedValue, to_vec};
        {
            let b = |s: &str| OwnedValue::Bytes(s.as_bytes().to_vec());
            let raw = to_vec(&OwnedValue::Dict(
                [
                    ("length", OwnedValue::Int(1 << 20)),
                    ("name", b(&format!("Walk.{i}.mkv"))),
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
    }

    /// GS-1: torrents by a file's v2 piece root, the newest `limit`, with
    /// whether there were more, and stopped by the token.
    #[test]
    fn torrents_with_pieces_roots_is_bounded_and_cancellable() {
        use lodestar_bencode::{OwnedValue, to_vec};
        let mut store = Store::open_in_memory(lodestar_store::StoreConfig::default()).unwrap();
        // Torrent i (id i + 1): one v2 file, root [1] for even i, [2] odd;
        // torrent 6 (id 7, root [1]) is hidden by a filter rule.
        for i in 0..7u8 {
            let d = |e: Vec<(&str, OwnedValue)>| {
                OwnedValue::Dict(
                    e.into_iter()
                        .map(|(k, v)| (k.as_bytes().to_vec(), v))
                        .collect(),
                )
            };
            let b = |v: &[u8]| OwnedValue::Bytes(v.to_vec());
            let name = format!("Same.{i}.bin");
            let leaf = d(vec![(
                "",
                d(vec![
                    ("length", OwnedValue::Int(100)),
                    ("pieces root", b(&[1 + i % 2; 32])),
                ]),
            )]);
            let raw = to_vec(&d(vec![
                ("file tree", d(vec![(name.as_str(), leaf)])),
                ("meta version", OwnedValue::Int(2)),
                ("name", b(name.as_bytes())),
                ("piece length", OwnedValue::Int(16_384)),
            ]));
            let info = lodestar_metainfo::Info::parse(&raw).unwrap();
            store
                .insert(&[lodestar_store::NewTorrent {
                    info: &info,
                    raw_info: Some(&raw),
                    discovered_at: 1_700_000_000,
                    metadata_at: 1_700_000_001,
                    extra_flags: if i == 6 {
                        lodestar_store::flags::HIDDEN
                    } else {
                        0
                    },
                    source: lodestar_store::SourceId::new(0).unwrap(),
                }])
                .unwrap();
        }
        let index = SearchIndex::in_memory().unwrap();
        let mut w = index.writer(HEAP).unwrap();
        while w.catch_up(&mut store, 100).unwrap() > 0 {}
        w.commit().unwrap();
        assert!(index.files_caught_up());
        let cancel = crate::CancelToken::new();
        let visible = Node::All.without_hidden();
        let find = |roots: &[[u8; 32]], limit| {
            let pairs: Vec<(u64, [u8; 32])> = roots.iter().map(|r| (100, *r)).collect();
            index
                .torrents_with_pieces_roots(&pairs, &visible, limit, &cancel)
                .unwrap()
        };
        // The hidden torrent (id 7) is never found, counted or flagged.
        assert_eq!(find(&[[1; 32]], 10), (vec![1, 3, 5], false));
        assert_eq!(
            find(&[[1; 32], [2; 32]], 10),
            (vec![1, 2, 3, 4, 5, 6], false)
        );
        // The newest within the limit, and more said.
        assert_eq!(find(&[[1; 32], [2; 32]], 2), (vec![5, 6], true));
        assert_eq!(find(&[[1; 32]], 3), (vec![1, 3, 5], false));
        assert_eq!(find(&[[9; 32]], 10), (vec![], false));
        assert_eq!(find(&[], 10), (vec![], false));
        // With every torrent visible, it is.
        let all = index
            .torrents_with_pieces_roots(&[(100, [1; 32])], &Node::All, 3, &cancel)
            .unwrap();
        assert_eq!(all, (vec![3, 5, 7], true));
        // The size is half the identity: a root at another size is nothing.
        let other = index
            .torrents_with_pieces_roots(&[(101, [1; 32])], &Node::All, 10, &cancel)
            .unwrap();
        assert_eq!(other, (vec![], false));
        let stopped = crate::CancelToken::new();
        stopped.cancel();
        assert!(matches!(
            index.torrents_with_pieces_roots(&[(100, [1; 32])], &visible, 10, &stopped),
            Err(Error::Cancelled)
        ));
        // A token whose budget is spent is refused before any work.
        let spent = crate::CancelToken::new().with_budget(std::time::Duration::ZERO);
        assert!(matches!(
            index.torrents_with_pieces_roots(&[(100, [1; 32])], &visible, 10, &spent),
            Err(Error::OutOfTime)
        ));
        // A collection the token stopped partway (`TopIds`, checked every
        // `CHECK_EVERY` documents) is an error, never its partial ids, with
        // the token's own reason when it has one.
        let live = crate::CancelToken::new();
        assert!(matches!(
            newest_or_stopped(vec![9, 3], true, true, &live),
            Err(Error::Cancelled)
        ));
        let out = crate::CancelToken::new().with_budget(std::time::Duration::ZERO);
        assert!(matches!(
            newest_or_stopped(vec![9, 3], true, true, &out),
            Err(Error::OutOfTime)
        ));
        assert_eq!(
            newest_or_stopped(vec![9, 3], true, false, &live).unwrap(),
            (vec![3, 9], true)
        );
    }

    /// GS-2's band lookup: torrents sharing a band, under the caller's
    /// visibility applied before the limit, newest first within it, and
    /// stoppable.
    #[test]
    fn torrents_with_minhash_bands_is_bounded_and_cancellable() {
        use lodestar_bencode::{OwnedValue, to_vec};
        let mut store = Store::open_in_memory(lodestar_store::StoreConfig::default()).unwrap();
        // Torrent i (id i + 1): payload A (three distinct large sizes) for
        // even i, payload B for odd; torrent 6 (id 7, payload A) is hidden.
        let payload = |i: u8| -> [i64; 3] {
            let base = if i.is_multiple_of(2) {
                1 << 30
            } else {
                3 << 30
            };
            [base, base + 7, base + 19]
        };
        for i in 0..7u8 {
            let d = |e: Vec<(&str, OwnedValue)>| {
                OwnedValue::Dict(
                    e.into_iter()
                        .map(|(k, v)| (k.as_bytes().to_vec(), v))
                        .collect(),
                )
            };
            let b = |v: &[u8]| OwnedValue::Bytes(v.to_vec());
            let files = payload(i)
                .iter()
                .enumerate()
                .map(|(j, &len)| {
                    d(vec![
                        ("length", OwnedValue::Int(len)),
                        (
                            "path",
                            OwnedValue::List(vec![b(format!("f{j}").as_bytes())]),
                        ),
                    ])
                })
                .collect();
            let name = format!("Pack.{i}");
            let raw = to_vec(&d(vec![
                ("files", OwnedValue::List(files)),
                ("name", b(name.as_bytes())),
                ("piece length", OwnedValue::Int(1 << 16)),
                ("pieces", b(&[0; 20])),
            ]));
            let info = lodestar_metainfo::Info::parse(&raw).unwrap();
            store
                .insert(&[lodestar_store::NewTorrent {
                    info: &info,
                    raw_info: Some(&raw),
                    discovered_at: 1_700_000_000,
                    metadata_at: 1_700_000_001,
                    extra_flags: if i == 6 {
                        lodestar_store::flags::HIDDEN
                    } else {
                        0
                    },
                    source: lodestar_store::SourceId::new(0).unwrap(),
                }])
                .unwrap();
        }
        let index = SearchIndex::in_memory().unwrap();
        let mut w = index.writer(HEAP).unwrap();
        while w.catch_up(&mut store, 100).unwrap() > 0 {}
        w.commit().unwrap();
        let bands = |i: u8| {
            let sizes: Vec<u64> = payload(i).iter().map(|&s| s as u64).collect();
            lodestar_classify::group::band_terms(&sizes)
        };
        let (a, b) = (bands(0), bands(1));
        assert_eq!(a.len(), lodestar_classify::group::BANDS);
        let cancel = crate::CancelToken::new();
        let visible = Node::All.without_hidden();
        let find = |terms: &[u64], visible: &Node, limit| {
            index
                .torrents_with_minhash_bands(terms, None, visible, limit, &cancel)
                .unwrap()
        };
        // The hidden torrent (id 7) is never found, counted or flagged.
        assert_eq!(find(&a, &visible, 10), (vec![1, 3, 5], false));
        assert_eq!(find(&a[..1], &visible, 10), (vec![1, 3, 5], false));
        let both: Vec<u64> = a.iter().chain(&b).copied().collect();
        assert_eq!(find(&both, &visible, 10), (vec![1, 2, 3, 4, 5, 6], false));
        // The newest within the limit, and more said; visibility first,
        // so the hidden newest never takes a place.
        assert_eq!(find(&a, &visible, 2), (vec![3, 5], true));
        assert_eq!(find(&a, &visible, 3), (vec![1, 3, 5], false));
        assert_eq!(find(&a, &Node::All, 2), (vec![5, 7], true));
        assert_eq!(find(&[1, 2, 3], &visible, 10), (vec![], false));
        assert_eq!(find(&[], &visible, 10), (vec![], false));
        // The caller's identical clones (its payload signature) are left
        // out before the limit: payload A's torrents are all one payload.
        let sig = |i: u8| {
            let sizes: Vec<u64> = payload(i).iter().map(|&s| s as u64).collect();
            lodestar_classify::payload::payload_sig_of_sizes(sizes)
        };
        let except = |terms: &[u64], s: Option<u64>, limit| {
            index
                .torrents_with_minhash_bands(terms, s, &visible, limit, &cancel)
                .unwrap()
        };
        assert_eq!(except(&a, sig(0), 10), (vec![], false));
        assert_eq!(except(&both, sig(0), 1), (vec![6], true));
        assert_eq!(except(&a, sig(1), 10), (vec![1, 3, 5], false));
        // Before the limit, not after: the window holds exactly the rest
        // (a filter after it would give ([4, 6], true) and ([], true)).
        assert_eq!(except(&both, sig(0), 3), (vec![2, 4, 6], false));
        assert_eq!(except(&both, sig(1), 1), (vec![5], true));
        let stopped = crate::CancelToken::new();
        stopped.cancel();
        assert!(matches!(
            index.torrents_with_minhash_bands(&a, None, &visible, 10, &stopped),
            Err(Error::Cancelled)
        ));
        let spent = crate::CancelToken::new().with_budget(std::time::Duration::ZERO);
        assert!(matches!(
            index.torrents_with_minhash_bands(&a, None, &visible, 10, &spent),
            Err(Error::OutOfTime)
        ));
    }

    /// A file index catching up behind the torrent index (recreated):
    /// once its commit is on disk but before its reader reloads, a
    /// search still has the old, empty file snapshot. An extension less
    /// a word must not read the torrent's terms then, or the bad set
    /// (from that snapshot) would be empty and every candidate would
    /// match. It runs on the file index whole until the writer has
    /// reloaded both and published their watermarks (X-search-files-6).
    #[test]
    fn a_stale_file_snapshot_never_meets_the_words_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = crate::index_dir(dir.path());
        let mut s = store(20);
        {
            let index = SearchIndex::open(&path).unwrap();
            let mut w = index.writer(HEAP).unwrap();
            while w.catch_up(&mut s, 100).unwrap() > 0 {}
            w.commit().unwrap();
        }
        std::fs::remove_dir_all(path.join("files")).unwrap();
        let index = SearchIndex::open(&path).unwrap();
        assert!(!index.files_caught_up(), "the recreated file index lags");
        // `Walk.7.mkv` is torrent 8's only file: `7` is a rare word.
        let node = crate::parse("file:(ext:mkv -7)").unwrap();
        let ids = |index: &SearchIndex| {
            let mut ids: Vec<u64> = index
                .search(&index.query(&node, 0), 100)
                .unwrap()
                .hits
                .iter()
                .map(|h| h.id)
                .collect();
            ids.sort_unstable();
            ids
        };
        assert!(ids(&index).is_empty(), "behind");
        let mut w = index.writer(HEAP).unwrap();
        while w.catch_up(&mut s, 100).unwrap() > 0 {}
        // The file index's commit, as `Side::commit` writes it, with no
        // reload yet: on disk it has caught up, its reader hasn't.
        let mut prepared = w.files.writer.prepare_commit().unwrap();
        prepared.set_payload(&format!(
            "{PAYLOAD_PREFIX}{};reindex:{};pop:{}",
            w.files.last_id,
            w.files.reindex_seq,
            w.files.population.encode()
        ));
        prepared.commit().unwrap();
        assert_eq!(index.files_watermark().unwrap(), 20, "on disk");
        assert_eq!(index.num_files(), 0, "the snapshot is stale");
        assert!(ids(&index).is_empty(), "a stale snapshot");
        w.commit().unwrap();
        assert!(index.files_caught_up());
        let mut want: Vec<u64> = (1..=20).collect();
        want.retain(|&id| id != 8);
        assert_eq!(ids(&index), want);
        assert!(format!("{:?}", index.query(&node, 0)).contains("RegexQuery"));
    }

    /// An older index serving read-only during a rebuild reports what it
    /// recorded: bucket terms of another generation of the size codes
    /// read `Ready` there, yet number sizes differently. A query on it
    /// never reads them, and the file index answers (X-files-si-floors).
    #[test]
    fn a_read_only_index_of_other_size_codes_never_reads_their_terms() {
        let mut s = store(20);
        let gens = Generations::current();
        let older = gens.get("file_bucket").unwrap() - 1;
        let mut index = SearchIndex::in_memory()
            .unwrap()
            .with_generations(
                gens.clone()
                    .with("file_bucket", older)
                    .with("file_ext_bucket", older),
            )
            .unwrap();
        let mut w = index.writer(HEAP).unwrap();
        while w.catch_up(&mut s, 100).unwrap() > 0 {}
        w.commit().unwrap();
        drop(w);
        // Built to its own generation, it reads them.
        assert!(index.bucket_terms_ready(None));
        index.read_only = true;
        let index = index.with_generations(gens).unwrap();
        for f in ["file_bucket", "file_ext_bucket"] {
            assert_eq!(index.availability(f), Availability::Ready, "{f}");
        }
        assert!(!index.bucket_terms_ready(None));
        let node = crate::parse("file:(size:>1MB)").unwrap();
        let cancel = crate::CancelToken::new();
        let q = index.compile_at(&node, 0, 0, false, &cancel, None).unwrap();
        assert!(!q.key.contains("@buckets"), "{}", q.key);
    }

    /// The bucket terms answer a query only when they're complete in the
    /// snapshot it runs on (X-search-files-5): not while they're
    /// backfilled, and not on a snapshot from before the walk completed,
    /// though the latest has them (a lease taken mid-walk).
    #[test]
    fn bucket_clauses_are_decided_by_the_snapshot_they_run_on() {
        let mut s = store(20);
        let index = SearchIndex::in_memory().unwrap();
        let mut w = index.writer(HEAP).unwrap();
        while w.catch_up(&mut s, 100).unwrap() > 0 {}
        w.commit().unwrap();
        drop(w);
        assert!(index.bucket_terms_ready(None));
        let gens = Generations::current();
        let next = gens.get("file_bucket").unwrap() + 1;
        let index = index
            .with_generations(gens.with("file_bucket", next))
            .unwrap();
        let mut w = index.writer(HEAP).unwrap();
        w.catch_up(&mut s, 5).unwrap();
        w.commit().unwrap();
        assert!(!index.bucket_terms_ready(None), "mid-walk");
        let node = crate::parse("file:(size:>1MB)").unwrap();
        let cancel = crate::CancelToken::new();
        let key = |snapshot| {
            index
                .compile_at(&node, 0, 0, false, &cancel, snapshot)
                .unwrap()
                .key
        };
        assert!(!key(None).contains("@buckets"));
        let before = index.searcher().generation().generation_id();
        while w.catch_up(&mut s, 100).unwrap() > 0 {}
        w.commit().unwrap();
        assert!(index.bucket_terms_ready(None), "the walk done");
        assert!(key(None).contains("@buckets"));
        assert!(!index.bucket_terms_ready(Some(before)), "an older snapshot");
        assert!(!key(Some(before)).contains("@buckets"));
        let after = index.searcher().generation().generation_id();
        assert!(index.bucket_terms_ready(Some(after)));
    }

    /// X-search-key-view: `flag:remote_unverified` is written for a remote
    /// worker's unhashed find only, and trusted only once `verified` is
    /// complete in the snapshot searched. Until then it also matches every
    /// import, so its negation (an API key's view) leaves out every import
    /// while the walk runs, on a snapshot from mid-walk too; once the walk
    /// is done the import is back and the remote row stays out.
    #[test]
    fn the_remote_term_fails_closed_until_the_snapshot_has_it_complete() {
        use crate::query::Verified;
        let mut s = store(20);
        let (remote, import) = (3_i64, 5_i64);
        let sql = |q: &str, id: i64| {
            s.connection().execute(q, [id]).unwrap();
        };
        sql(
            &format!(
                "UPDATE torrents SET flags = flags | {} WHERE id = ?1",
                lodestar_store::flags::REMOTE_UNVERIFIED
            ),
            remote,
        );
        sql(
            &format!(
                "UPDATE torrents SET flags = flags | {}, info_size = 0 WHERE id = ?1",
                lodestar_store::flags::IMPORTED
            ),
            import,
        );
        let gens = Generations::current();
        let next = gens.get("verified").unwrap();
        let index = SearchIndex::in_memory()
            .unwrap()
            .with_generations(gens.clone().with("verified", next - 1))
            .unwrap();
        let mut w = index.writer(HEAP).unwrap();
        while w.catch_up(&mut s, 100).unwrap() > 0 {}
        w.commit().unwrap();
        drop(w);
        let flag = |value| Node::Flag {
            name: crate::doc::REMOTE_UNVERIFIED_TERM.into(),
            value,
        };
        let key_view = Node::And {
            of: vec![
                crate::parse("walk").unwrap(),
                flag(false),
                Node::Verified {
                    any: Verified::SHOWN.to_vec(),
                },
            ],
        };
        let cancel = crate::CancelToken::new();
        let ids = |index: &SearchIndex, node: &Node, snapshot| {
            let q = index
                .compile_at(node, 0, 0, false, &cancel, snapshot)
                .unwrap();
            let mut ids: Vec<i64> = index
                .search(&q, 100)
                .unwrap()
                .hits
                .iter()
                .map(|h| h.id as i64)
                .collect();
            ids.sort_unstable();
            ids
        };
        let all_but = |out: &[i64]| -> Vec<i64> { (1..=20).filter(|i| !out.contains(i)).collect() };
        // Complete at a generation before the term: never trusted, though
        // this build wrote it.
        let closed = all_but(&[remote, import]);
        assert_eq!(ids(&index, &key_view, None), closed, "an older generation");
        assert_eq!(ids(&index, &flag(true), None), [remote, import]);

        // A build shipping the next generation: a walk over everything.
        let index = index.with_generations(gens).unwrap();
        assert!(matches!(
            index.availability("verified"),
            Availability::Backfilling { .. }
        ));
        assert_eq!(ids(&index, &key_view, None), closed, "before the walk");
        assert_eq!(ids(&index, &flag(true), None), [remote, import]);
        let mut w = index.writer(HEAP).unwrap();
        w.catch_up(&mut s, 5).unwrap();
        w.commit().unwrap();
        assert_eq!(ids(&index, &key_view, None), closed, "mid-walk");
        let before = index.searcher().generation().generation_id();
        while w.catch_up(&mut s, 100).unwrap() > 0 {}
        w.commit().unwrap();
        assert_eq!(index.availability("verified"), Availability::Ready);
        assert_eq!(
            ids(&index, &key_view, None),
            all_but(&[remote]),
            "the walk done"
        );
        assert_eq!(ids(&index, &flag(true), None), [remote]);
        // A snapshot from before the walk completed stays closed, and
        // is cached apart.
        assert_eq!(
            ids(&index, &key_view, Some(before)),
            closed,
            "an older snapshot"
        );
        let key = |snapshot| {
            index
                .compile_at(&key_view, 0, 0, false, &cancel, snapshot)
                .unwrap()
                .key
        };
        assert!(!key(Some(before)).contains("@remote"));
        assert!(key(None).contains("@remote"));
    }

    /// An older index serving read-only during a rebuild reports its
    /// recorded population as it is: a `verified` generation before the
    /// remote term reads `Ready` there, yet never wrote the term. A query
    /// on it never trusts `flag:remote_unverified`, so a key's view leaves
    /// out every import there.
    #[test]
    fn a_read_only_index_from_before_the_remote_term_fails_closed() {
        use crate::query::Verified;
        let mut s = store(10);
        let import = 5_i64;
        s.connection()
            .execute(
                &format!(
                    "UPDATE torrents SET flags = flags | {}, info_size = 0 WHERE id = ?1",
                    lodestar_store::flags::IMPORTED
                ),
                [import],
            )
            .unwrap();
        let gens = Generations::current();
        let older = crate::doc::REMOTE_TERM_GENERATION - 1;
        let mut index = SearchIndex::in_memory()
            .unwrap()
            .with_generations(gens.clone().with("verified", older))
            .unwrap();
        let mut w = index.writer(HEAP).unwrap();
        while w.catch_up(&mut s, 100).unwrap() > 0 {}
        w.commit().unwrap();
        drop(w);
        index.read_only = true;
        let index = index.with_generations(gens).unwrap();
        assert_eq!(index.availability("verified"), Availability::Ready);
        assert!(!index.remote_terms_ready(None));
        let key_view = Node::And {
            of: vec![
                crate::parse("walk").unwrap(),
                Node::Flag {
                    name: crate::doc::REMOTE_UNVERIFIED_TERM.into(),
                    value: false,
                },
                Node::Verified {
                    any: Verified::SHOWN.to_vec(),
                },
            ],
        };
        let cancel = crate::CancelToken::new();
        let q = index
            .compile_at(&key_view, 0, 0, false, &cancel, None)
            .unwrap();
        assert!(!q.key.contains("@remote"), "{}", q.key);
        let mut ids: Vec<i64> = index
            .search(&q, 100)
            .unwrap()
            .hits
            .iter()
            .map(|h| h.id as i64)
            .collect();
        ids.sort_unstable();
        let want: Vec<i64> = (1..=10).filter(|i| *i != import).collect();
        assert_eq!(ids, want);
    }

    /// B13b's identity term: it narrows to the torrents with that term
    /// and leaves their scores as the query alone scores them, and it's
    /// offered only once the field is complete, never mid-backfill.
    #[test]
    fn the_identity_term_narrows_without_rescoring_and_waits_for_the_field() {
        let mut s = store(20);
        let mut after = 0;
        while let Some((last, _)) =
            lodestar_pipeline::enrich::enrich_stored(&mut s, after, 100).unwrap()
        {
            after = last;
        }
        let index = SearchIndex::in_memory().unwrap();
        let mut w = index.writer(HEAP).unwrap();
        while w.catch_up(&mut s, 100).unwrap() > 0 {}
        w.commit().unwrap();
        drop(w);
        let cancel = crate::CancelToken::new();
        let node = crate::parse("walk").unwrap();
        let plain = index.query_cancelled(&node, 0, 0, &cancel).unwrap();
        let all = index
            .search_page(&plain, crate::Sort::Relevance, 100, 0)
            .unwrap();
        assert_eq!(all.hits.len(), 20);
        let target = &all.hits[3];
        let key = doc_enrichment(&mut s, target.id as i64)
            .unwrap()
            .title_identity
            .expect("a title identity");
        let narrowed = index
            .query_title_identity(&node, key, 0, 0, &cancel)
            .unwrap()
            .expect("a complete field answers");
        assert_ne!(narrowed.key, plain.key, "cached apart");
        let got = index
            .search_page(&narrowed, crate::Sort::Relevance, 100, 0)
            .unwrap();
        // Only the torrents with that identity, scored as before.
        let want: Vec<Hit> = all
            .hits
            .iter()
            .filter(|h| doc_enrichment(&mut s, h.id as i64).unwrap().title_identity == Some(key))
            .cloned()
            .collect();
        assert!(!want.is_empty() && want.len() < 20, "{want:?}");
        assert_eq!(got.hits, want);

        // A build shipping a new generation of it: backfilling, so the
        // caller searches without it until the walk completes.
        let gens = Generations::current();
        let next = gens.get("title_identity").unwrap() + 1;
        let index = index
            .with_generations(gens.with("title_identity", next))
            .unwrap();
        let ask = || {
            index
                .query_title_identity(&node, key, 0, 0, &cancel)
                .unwrap()
        };
        assert!(ask().is_none(), "backfilling");
        let mut w = index.writer(HEAP).unwrap();
        w.catch_up(&mut s, 5).unwrap();
        w.commit().unwrap();
        assert!(ask().is_none(), "mid-walk");
        while w.catch_up(&mut s, 100).unwrap() > 0 {}
        w.commit().unwrap();
        assert!(ask().is_some(), "the walk done");
    }

    /// `store` fully indexed in RAM, then reopened by a build whose
    /// `payload_sig` producer has shipped: a walk over everything.
    fn shipped(store: &mut Store) -> SearchIndex {
        let index = SearchIndex::in_memory().unwrap();
        let mut w = index.writer(HEAP).unwrap();
        while w.catch_up(store, 100).unwrap() > 0 {}
        w.commit().unwrap();
        drop(w);
        index.with_generations(sig_shipped()).unwrap()
    }

    #[test]
    fn segment_counts_follow_each_commit_in_both_indexes() {
        let mut store = store(4);
        let index = SearchIndex::in_memory().unwrap();
        assert_eq!(index.segment_counts(), [0, 0]);
        let mut w = index.writer(HEAP).unwrap();
        w.catch_up(&mut store, 2).unwrap();
        w.commit().unwrap();
        let [main, files] = index.segment_counts();
        assert_eq!(main, index.segments() as u64);
        assert!(main >= 1 && files >= 1, "{main} {files}");
    }

    #[test]
    fn a_prefilter_waits_for_the_snapshot_that_sees_the_field_complete() {
        let mut store = store(10);
        let index = shipped(&mut store);
        let mut w = index.writer(HEAP).unwrap();
        w.catch_up(&mut store, 6).unwrap();
        w.commit().unwrap();
        let q = || -> Box<dyn Query> { Box::new(AllQuery) };
        let partial = index.searcher();
        assert!(index.prefilter("payload_sig", &partial, q()).is_none());
        while w.catch_up(&mut store, 6).unwrap() > 0 {}
        w.commit().unwrap();
        assert_eq!(index.availability("payload_sig"), Availability::Ready);
        // A lease still reading the snapshot from mid-backfill must not
        // prefilter; a search on the new one may.
        assert!(index.prefilter("payload_sig", &partial, q()).is_none());
        assert!(
            index
                .prefilter("payload_sig", &index.searcher(), q())
                .is_some()
        );
        // Fields complete since the index opened, or not tracked, are
        // complete in every snapshot (RX-1 shipped `name_trigram`, the
        // last field without a producer).
        assert!(index.prefilter("file.category", &partial, q()).is_some());
        assert!(index.prefilter("name", &partial, q()).is_some());
        assert!(index.prefilter("name_trigram", &partial, q()).is_some());
    }

    /// An on-disk index of 20 torrents in two committed segments (ids 1-10
    /// and 11-20), its store, and its writer, past its first purge pass.
    fn two_segments() -> (tempfile::TempDir, PathBuf, SearchIndex, Store, Indexer) {
        let tmp = tempfile::tempdir().unwrap();
        let dir = crate::index_dir(tmp.path());
        let index = SearchIndex::open(&dir).unwrap();
        let mut store = store(20);
        let mut w = index.writer(HEAP).unwrap();
        w.catch_up(&mut store, 10).unwrap();
        w.commit().unwrap();
        while w.catch_up(&mut store, 100).unwrap() > 0 {}
        w.commit().unwrap();
        // A pass with nothing deleted to take.
        assert_eq!(w.purge_deleted_if_due(std::time::Duration::ZERO), 0);
        (tmp, dir, index, store, w)
    }

    /// Removes torrent `id` from the store, and re-indexes torrent
    /// `changed` (still stored), committing both.
    fn remove_and_change(store: &mut Store, w: &mut Indexer, id: i64, changed: i64) {
        let gone = store.torrent(id).unwrap().unwrap().info_hash.0;
        store.delete_torrents(&[gone]).unwrap();
        store
            .connection()
            .execute(
                "INSERT INTO reindex_log (torrent_id) VALUES (?1)",
                [changed],
            )
            .unwrap();
        while w.catch_up(store, 100).unwrap() > 0 {}
        w.commit().unwrap();
    }

    /// The segments with deleted documents, and the stale files, on disk.
    fn deleted_on_disk(dir: &Path) -> (u64, u64, Vec<String>) {
        let s = crate::disk::DiskStats::read(dir).unwrap();
        (s.docs, s.deleted, s.stale_files)
    }

    /// Only a removed torrent's segment is queued, and rewritten when the
    /// pass is due: a re-indexed torrent's segment isn't queued. Nothing
    /// runs within the interval.
    #[test]
    fn the_purge_pass_rewrites_a_removed_torrents_segment() {
        let hour = std::time::Duration::from_secs(3600);
        let (_tmp, dir, _index, mut store, mut w) = two_segments();
        remove_and_change(&mut store, &mut w, 3, 15);
        assert_eq!(w.purge_queued()[0], 1, "the removed torrent's segment only");
        assert_eq!(w.purge_deleted_if_due(hour), 0, "not due yet");
        assert_eq!(deleted_on_disk(&dir).1, 2);
        assert_eq!(w.purge_now(PURGE_DOCS), Some(2), "a segment on each side");
        w.finish().unwrap();
        let (docs, deleted, stale) = deleted_on_disk(&dir);
        // The re-indexed torrent's old document is still there.
        assert_eq!((docs, deleted), (19, 1));
        // Windows keeps a file a reader still maps until it's released.
        if cfg!(not(windows)) {
            assert!(stale.is_empty(), "{stale:?}");
        }
    }

    /// A removal whose documents a merge moved into a new segment, since
    /// the reader last saw the segments, still has that segment queued and
    /// rewritten.
    #[test]
    fn a_removal_after_a_merge_queues_the_merged_segment() {
        let (_tmp, dir, _index, mut store, mut w) = two_segments();
        for side in [&mut w.torrents, &mut w.files] {
            let both = side.writer.index().searchable_segment_ids().unwrap();
            side.writer.merge(&both).wait().unwrap();
        }
        remove_and_change(&mut store, &mut w, 3, 15);
        assert_eq!(
            w.purge_now(PURGE_DOCS),
            Some(2),
            "the merged segment, each side"
        );
        w.finish().unwrap();
        assert_eq!(deleted_on_disk(&dir).1, 0);
    }

    /// Waits, up to 20 s, until no queued segment whose merge is under way
    /// is still live on either side: one a pass asked to rewrite, or one it
    /// left to the merge policy. The policy's merge, set off by the commit
    /// before the pass, runs in the background like the rewrites; until it
    /// lands, the next pass still finds that segment queued. A caller must
    /// not let a rewrite race a policy merge over the same segments: the
    /// merge that loses is dropped, and a segment left to the policy then
    /// stays live until the next commit.
    fn settle(w: &Indexer) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            let pending = [&w.torrents, &w.files].iter().any(|side| {
                let metas = side.writer.index().searchable_segment_metas().unwrap();
                side.purge.iter().any(|(id, q)| {
                    metas
                        .iter()
                        .find(|m| m.id() == *id)
                        .is_some_and(|m| matches!(q, Queued::Asked { .. }) || left_to_policy(m))
                })
            });
            if !pending {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "rewrites or policy merges still running after 20 s"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    /// After one removal, passes stop: the rewrite the pass asked for
    /// going sets off at most one more round, and the updates that follow
    /// queue nothing more.
    #[test]
    fn passes_stop_after_a_removal_while_updates_go_on() {
        let (_tmp, dir, _index, mut store, mut w) = two_segments();
        remove_and_change(&mut store, &mut w, 3, 15);
        assert_eq!(w.purge_now(PURGE_DOCS), Some(2));
        settle(&w);
        for round in 0..5 {
            // An update to a torrent in the rewritten segment, and one in
            // the other.
            for id in [5 + round, 12 + round] {
                store
                    .connection()
                    .execute("INSERT INTO reindex_log (torrent_id) VALUES (?1)", [id])
                    .unwrap();
            }
            while w.catch_up(&mut store, 100).unwrap() > 0 {}
            w.commit().unwrap();
            let asked = w.purge_now(PURGE_DOCS).unwrap();
            settle(&w);
            if round > 0 {
                assert_eq!(asked, 0, "round {round}");
                assert_eq!(w.purge_queued(), [0, 0], "round {round}");
            }
        }
        w.finish().unwrap();
        assert!(deleted_on_disk(&dir).0 > 0);
    }

    /// A segment a pass asked to rewrite for a removal, taken by another
    /// merge before its own rewrite happens: what replaced it, holding
    /// deleted documents, is queued and rewritten at the next pass.
    #[test]
    fn a_removals_segment_merged_before_its_rewrite_queues_the_result() {
        let (_tmp, dir, _index, mut store, mut w) = two_segments();
        for side in [&mut w.torrents, &mut w.files] {
            side.hold_merges = true;
        }
        let gone = store.torrent(3).unwrap().unwrap().info_hash.0;
        store.delete_torrents(&[gone]).unwrap();
        while w.catch_up(&mut store, 100).unwrap() > 0 {}
        w.commit().unwrap();
        // Asked for, but the rewrite doesn't happen...
        assert_eq!(w.purge_now(PURGE_DOCS), Some(2));
        // ...because another merge takes the segment with the other one.
        for side in [&mut w.torrents, &mut w.files] {
            let both = side.writer.index().searchable_segment_ids().unwrap();
            side.writer.merge(&both).wait().unwrap();
            side.hold_merges = false;
        }
        // A delete in what replaced it, as one carried over by that merge.
        store
            .connection()
            .execute("INSERT INTO reindex_log (torrent_id) VALUES (12)", [])
            .unwrap();
        while w.catch_up(&mut store, 100).unwrap() > 0 {}
        w.commit().unwrap();
        assert_eq!(
            w.purge_now(PURGE_DOCS),
            Some(2),
            "the merged segment, each side"
        );
        w.finish().unwrap();
        let (docs, deleted, _) = deleted_on_disk(&dir);
        assert_eq!((docs, deleted), (19, 0));
    }

    /// When a queued segment is gone (merged while a removal's delete was
    /// committed), every segment new since the last pass that holds
    /// deleted documents is queued in its place.
    #[test]
    fn a_queued_segment_merged_away_queues_the_new_ones_with_deletes() {
        let (_tmp, dir, _index, mut store, mut w) = two_segments();
        // A third segment, one in 20 of it then removed: under the ratio.
        for i in 20..40 {
            add_one(&mut store, i);
        }
        while w.catch_up(&mut store, 100).unwrap() > 0 {}
        w.commit().unwrap();
        let gone = store.torrent(21).unwrap().unwrap().info_hash.0;
        store.delete_torrents(&[gone]).unwrap();
        while w.catch_up(&mut store, 100).unwrap() > 0 {}
        w.commit().unwrap();
        // As if a merge had replaced the queued segment by the new one.
        w.torrents.purge.clear();
        w.torrents.purge.insert(
            tantivy::index::SegmentId::generate_random(),
            Queued::Removal,
        );
        assert!(w.purge_now(PURGE_DOCS).unwrap() >= 1);
        w.finish().unwrap();
        assert_eq!(deleted_on_disk(&dir).1, 0);
    }

    /// A queued segment the merge policy merges anyway, more than a tenth
    /// deleted, is left to it.
    #[test]
    fn a_segment_the_policy_merges_is_left_to_it() {
        let (_tmp, _dir, _index, mut store, mut w) = two_segments();
        // So the policy doesn't take it before the pass looks.
        for side in [&mut w.torrents, &mut w.files] {
            side.writer
                .set_merge_policy(Box::new(tantivy::merge_policy::NoMergePolicy));
        }
        for id in [3, 4] {
            let gone = store.torrent(id).unwrap().unwrap().info_hash.0;
            store.delete_torrents(&[gone]).unwrap();
        }
        while w.catch_up(&mut store, 100).unwrap() > 0 {}
        w.commit().unwrap();
        assert_eq!(w.purge_queued(), [1, 1]);
        assert_eq!(
            w.purge_now(PURGE_DOCS),
            Some(0),
            "2 in 10 is over the ratio"
        );
        assert_eq!(w.purge_queued(), [1, 1], "still queued");
    }

    /// Both writers' merge policy merges by deletes at the set ratio.
    #[test]
    fn the_writers_merge_by_deletes_at_the_ratio() {
        let (_tmp, _dir, _index, _store, w) = two_segments();
        for side in [&w.torrents, &w.files] {
            let policy = format!("{:?}", side.writer.get_merge_policy());
            assert!(
                policy.contains(&format!(
                    "del_docs_ratio_before_merge: {MERGE_DELETED_RATIO:?}"
                )),
                "{policy}"
            );
        }
    }

    /// A writer opened over an index with deleted documents queues every
    /// segment holding them, and a pass takes no more than its budget: the
    /// rest waits for the next pass.
    #[test]
    fn a_start_queues_every_deleted_segment_and_the_budget_spreads_them() {
        let (_tmp, dir, index, mut store, mut w) = two_segments();
        remove_and_change(&mut store, &mut w, 3, 15);
        w.finish().unwrap();
        let mut w = index.writer(HEAP).unwrap();
        assert_eq!(w.purge_queued(), [2, 2], "both segments hold deletes");
        // A budget of one segment's documents: one segment a side.
        assert_eq!(w.purge_now(10), Some(2));
        assert_eq!(w.purge_queued()[0], 2, "queued until it's gone");
        w.commit().unwrap();
        let mut w = {
            w.finish().unwrap();
            index.writer(HEAP).unwrap()
        };
        assert_eq!(w.purge_queued(), [1, 1], "the other one is left");
        assert_eq!(w.purge_now(10), Some(2));
        w.finish().unwrap();
        assert_eq!(deleted_on_disk(&dir).1, 0);
    }

    /// STORE-03's walk over every torrent commits its cursor, so a
    /// restart resumes it where it left off, it's dropped once complete,
    /// and it's never reported as a field (`unpopulated` is what the API
    /// and the UI list).
    #[test]
    fn a_resync_walk_resumes_after_a_restart_and_is_never_a_field() {
        let mut store = store(20);
        let index = SearchIndex::in_memory().unwrap();
        let mut w = index.writer(HEAP).unwrap();
        while w.catch_up(&mut store, 100).unwrap() > 0 {}
        w.commit().unwrap();
        w.resync().unwrap();
        assert_eq!(w.torrents.population.pending(), Some((0, 20)));
        assert!(index.unpopulated().is_empty(), "never a field");
        assert_eq!(w.catch_up_counted(&mut store, 5).unwrap().backfilled, 5);
        w.commit().unwrap();
        w.finish().unwrap();
        // A restart: the walk goes on from its committed cursor.
        let mut w = index.writer(HEAP).unwrap();
        assert_eq!(w.torrents.population.pending(), Some((5, 20)));
        assert_eq!(w.files.population.pending(), Some((5, 20)));
        assert!(index.unpopulated().is_empty());
        while w.catch_up(&mut store, 100).unwrap() > 0 {}
        w.commit().unwrap();
        assert_eq!(w.torrents.population.pending(), None);
        assert!(
            !w.torrents
                .population
                .encode()
                .contains(crate::population::RESYNC)
        );
    }

    /// Logs a `reindex_log` entry for each of `ids`, in order, as the
    /// store's writes do (without reading `torrents` in SQL: the
    /// serving-reads check counts every such read).
    fn log_ids(store: &Store, ids: impl IntoIterator<Item = i64>) {
        for id in ids {
            store
                .connection()
                .execute("INSERT INTO reindex_log (torrent_id) VALUES (?1)", [id])
                .unwrap();
        }
    }

    /// Search hits for `q`.
    fn hits(index: &SearchIndex, q: &str) -> usize {
        index
            .search(&index.query(&crate::parse(q).unwrap(), 1_800_000_000), 100)
            .unwrap()
            .hits
            .len()
    }

    /// X-reindex-dedupe: an import's new torrents, each logged before the
    /// index reaches them (as enrichment does), are added from their rows
    /// and their entries are covered: no document is rewritten. A change
    /// or a deletion logged after the add is still applied.
    #[test]
    fn entries_the_steps_own_adds_hold_are_covered_and_later_ones_applied() {
        let mut store = store(10);
        let index = SearchIndex::in_memory().unwrap();
        let mut w = index.writer(HEAP).unwrap();
        while w.catch_up(&mut store, 100).unwrap() > 0 {}
        w.commit().unwrap();
        for i in 10..20 {
            add_one(&mut store, i);
        }
        log_ids(&store, 11..=20);
        let c = w.catch_up_counted(&mut store, 100).unwrap();
        assert_eq!((c.added, c.replayed, c.covered), (10, 10, 10));
        w.commit().unwrap();
        assert_eq!(index.num_docs(), 20);
        assert_eq!(
            index.reindex_watermark().unwrap(),
            store.reindex_head().unwrap(),
            "the watermark moves past covered entries"
        );
        assert_eq!(hits(&index, "walk 15"), 1);

        // Logged after the add: replayed.
        store
            .connection()
            .execute_batch(
                "UPDATE torrents SET name = 'Renamed.Thing.mkv' WHERE id = 15;
                 INSERT INTO reindex_log (torrent_id) VALUES (15);",
            )
            .unwrap();
        let c = w.catch_up_counted(&mut store, 100).unwrap();
        assert_eq!((c.replayed, c.covered), (1, 0));
        w.commit().unwrap();
        assert_eq!(hits(&index, "renamed thing"), 1);
        assert_eq!(index.num_docs(), 20, "replaced, not added");
        let hash = store.torrent(16).unwrap().unwrap().info_hash.0;
        store.delete_torrents(&[hash]).unwrap();
        let c = w.catch_up_counted(&mut store, 100).unwrap();
        assert_eq!(c.covered, 0);
        w.commit().unwrap();
        assert_eq!(index.num_docs(), 19, "the deletion applied");
    }

    /// X-reindex-dedupe: with steps too small for the adds to outrun the
    /// log, entries met before their torrent's add or after it give the
    /// same documents as an index built from the final rows.
    #[test]
    fn covered_entries_give_the_documents_a_fresh_index_has() {
        let mut store = store(10);
        let index = SearchIndex::in_memory().unwrap();
        let mut w = index.writer(HEAP).unwrap();
        while w.catch_up(&mut store, 100).unwrap() > 0 {}
        w.commit().unwrap();
        for i in 10..30 {
            add_one(&mut store, i);
        }
        // Logged before the index reaches them, then some changed again.
        log_ids(&store, 6..=30);
        store
            .connection()
            .execute_batch(
                "UPDATE torrents SET name = 'Changed.Again.mkv' WHERE id IN (8, 25);
                 INSERT INTO reindex_log (torrent_id) VALUES (8), (25);",
            )
            .unwrap();
        let mut covered = 0;
        loop {
            let c = w.catch_up_counted(&mut store, 3).unwrap();
            covered += c.covered;
            if c.added + c.replayed + c.backfilled + c.passed == 0 {
                break;
            }
        }
        w.commit().unwrap();
        assert!(covered > 0, "some entries came after their torrent's add");
        let fresh = SearchIndex::in_memory().unwrap();
        let mut f = fresh.writer(HEAP).unwrap();
        while f.catch_up(&mut store, 100).unwrap() > 0 {}
        f.commit().unwrap();
        assert_eq!(index.num_docs(), fresh.num_docs());
        for q in [
            "walk",
            "mkv",
            "changed again",
            "walk 7",
            "walk 24",
            "walk 29",
        ] {
            assert_eq!(hits(&index, q), hits(&fresh, q), "{q}");
        }
        assert_eq!(hits(&index, "changed again"), 2);
    }

    /// The stored documents of torrent `id`: its torrent document and its
    /// file documents, as JSON, the files sorted.
    fn stored(index: &SearchIndex, id: i64) -> (Vec<String>, Vec<String>) {
        use tantivy::Document as _;
        let docs = |searcher: Searcher, field: Field| {
            let q = TermQuery::new(
                Term::from_field_u64(field, id as u64),
                IndexRecordOption::Basic,
            );
            let mut out: Vec<String> = searcher
                .search(&q, &TopDocs::with_limit(1000).order_by_score())
                .unwrap()
                .into_iter()
                .map(|(_, addr)| {
                    searcher
                        .doc::<TantivyDocument>(addr)
                        .unwrap()
                        .to_json(searcher.schema())
                })
                .collect();
            out.sort();
            out
        };
        (
            docs(index.searcher(), index.fields.id),
            docs(index.files.reader.searcher(), index.files.fields.torrent),
        )
    }

    /// X-reindex-dedupe: what [`Fresh`] covers, forgets and merges.
    #[test]
    fn fresh_spans_cover_their_ids_up_to_their_head() {
        let mut f = Fresh::default();
        f.note(0, 10, 5);
        f.note(10, 10, 9);
        f.note(10, 20, 8);
        assert!(f.covers(1, 5) && f.covers(10, 5) && !f.covers(10, 6));
        assert!(f.covers(11, 8) && f.covers(20, 1) && !f.covers(20, 9));
        assert!(!f.covers(0, 1) && !f.covers(21, 1));
        f.drop_through(5);
        assert!(!f.covers(1, 5), "no entry at or below 5 is replayed again");
        assert!(f.covers(15, 8));
        f.drop_through(8);
        assert!(f.spans.is_empty());
        // Past the cap, the oldest two merge with the lower head.
        for i in 0..=Fresh::MAX as i64 {
            f.note(i * 10, i * 10 + 10, 1000 - i);
        }
        assert_eq!(f.spans.len(), Fresh::MAX);
        assert_eq!(f.spans[0], (0, 20, 999));
        assert!(f.covers(15, 999) && !f.covers(15, 1000));
        // Across a gap (ids 10..20 no step read) the older span is dropped,
        // not merged over the gap.
        let mut g = Fresh::default();
        g.note(0, 10, 5);
        g.note(20, 30, 6);
        g.note(30, 40, 7);
        g.trim(2);
        assert_eq!(g.spans, [(20, 30, 6), (30, 40, 7)]);
        assert!(!g.covers(15, 1) && !g.covers(5, 1));
        g.trim(1);
        assert_eq!(g.spans, [(20, 40, 6)]);
    }

    /// X-reindex-dedupe: when the two indexes' watermarks differ, each
    /// side's span holds only the ids that side added in the step. An id
    /// the file index added but the torrent index already had isn't
    /// covered on the torrent side, so its entry still rewrites the
    /// torrent document.
    #[test]
    fn each_side_covers_only_the_ids_it_added() {
        let mut store = store(10);
        // A backlog longer than one step, so the spans outlive it.
        for _ in 0..3 {
            log_ids(&store, 1..=10);
        }
        let head = store.reindex_head().unwrap();
        let index = SearchIndex::in_memory().unwrap();
        let mut w = index.writer(HEAP).unwrap();
        // The torrent index ahead (it has ids up to 5 already), both
        // following the log from its first entry.
        w.torrents.last_id = 5;
        w.torrents.reindex_seq = 1;
        w.files.reindex_seq = 1;
        w.catch_up_counted(&mut store, 10).unwrap();
        assert!(w.torrents.reindex_seq < head, "a backlog left");
        assert_eq!(w.torrents.fresh.spans, [(5, 10, head)]);
        assert_eq!(w.files.fresh.spans, [(0, 10, head)]);
        assert!(!w.torrents.fresh.covers(3, head) && w.files.fresh.covers(3, head));
        assert!(w.torrents.fresh.covers(7, head) && w.files.fresh.covers(7, head));
    }

    /// X-reindex-dedupe: a write that commits once the step has loaded a
    /// new row has an entry above the head the step read first, so it's
    /// applied, not covered. Reading the head anywhere after that row
    /// would cover it and leave the document as the row was. A write not committed
    /// yet isn't covered either: its entry isn't visible to the head.
    #[test]
    fn a_write_after_the_steps_reads_is_applied() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("s.db");
        let mut writer = Store::open(&db, lodestar_store::StoreConfig::default()).unwrap();
        for i in 0..10 {
            add_one(&mut writer, i);
        }
        let mut store = Store::open_reader(&db, lodestar_store::StoreConfig::default()).unwrap();
        let index = SearchIndex::in_memory().unwrap();
        let mut w = index.writer(HEAP).unwrap();
        while w.catch_up(&mut store, 100).unwrap() > 0 {}
        w.commit().unwrap();
        for i in 10..20 {
            add_one(&mut writer, i);
        }
        log_ids(&writer, 11..=20);
        // Committed right after the step loads its first new row (id 11),
        // so that row's document is from before the write.
        let late = Store::open(&db, lodestar_store::StoreConfig::default()).unwrap();
        w.after_rows = Some(Box::new(move || {
            late.connection()
                .execute_batch(
                    "UPDATE torrents SET name = 'Late.Rename.mkv' WHERE id = 11;
                     INSERT INTO reindex_log (torrent_id) VALUES (11);",
                )
                .unwrap();
        }));
        let c = w.catch_up_counted(&mut store, 100).unwrap();
        assert_eq!((c.added, c.replayed, c.covered), (10, 11, 10));
        w.commit().unwrap();
        assert_eq!(hits(&index, "late rename"), 1, "the late write applied");

        // Uncommitted while the step runs: neither covered nor seen.
        writer
            .connection()
            .execute_batch(
                "BEGIN IMMEDIATE;
                 UPDATE torrents SET name = 'Held.Back.mkv' WHERE id = 16;
                 INSERT INTO reindex_log (torrent_id) VALUES (16);",
            )
            .unwrap();
        let c = w.catch_up_counted(&mut store, 100).unwrap();
        assert_eq!((c.added, c.replayed), (0, 0), "nothing committed to read");
        writer.connection().execute_batch("COMMIT").unwrap();
        let c = w.catch_up_counted(&mut store, 100).unwrap();
        assert_eq!((c.replayed, c.covered), (1, 0));
        w.commit().unwrap();
        assert_eq!(hits(&index, "held back"), 1);
    }

    /// X-reindex-dedupe: of a torrent's entries in one step, only the
    /// last is applied, from the row as it is now.
    #[test]
    fn a_torrents_earlier_entries_in_a_step_are_superseded() {
        let mut store = store(10);
        let index = SearchIndex::in_memory().unwrap();
        let mut w = index.writer(HEAP).unwrap();
        while w.catch_up(&mut store, 100).unwrap() > 0 {}
        w.commit().unwrap();
        store
            .connection()
            .execute_batch(
                "UPDATE torrents SET name = 'First.Name.mkv' WHERE id = 3;
                 INSERT INTO reindex_log (torrent_id) VALUES (3), (4), (3);
                 UPDATE torrents SET name = 'Second.Name.mkv' WHERE id = 3;
                 INSERT INTO reindex_log (torrent_id) VALUES (3);",
            )
            .unwrap();
        let c = w.catch_up_counted(&mut store, 100).unwrap();
        assert_eq!((c.replayed, c.covered), (4, 2));
        w.commit().unwrap();
        assert_eq!(hits(&index, "second name"), 1);
        assert_eq!(hits(&index, "first name"), 0);
        assert_eq!(index.num_docs(), 10);
        assert_eq!(
            index.reindex_watermark().unwrap(),
            store.reindex_head().unwrap()
        );
    }

    /// X-reindex-dedupe: an index built while the store takes writes
    /// (new torrents, renames, deletions, entries logged before and after
    /// the index reaches them), as a blue/green build is (its
    /// `Rebuild::step` is this catch-up), gives the same documents with
    /// the skips as with every entry replayed.
    #[test]
    fn a_build_with_live_writes_gives_the_same_documents_with_or_without_skips() {
        let mut store = store(5);
        // The stored torrents' source first, so a merged one is new.
        let dht = store.register_source("dht", "1", 1).unwrap();
        assert_eq!(dht, lodestar_store::SourceId::new(0).unwrap());
        let nyaa = store.register_source("nyaa", "1", 1).unwrap();
        let (a, b) = (
            SearchIndex::in_memory().unwrap(),
            SearchIndex::in_memory().unwrap(),
        );
        let (mut wa, mut wb) = (a.writer(HEAP).unwrap(), b.writer(HEAP).unwrap());
        wb.no_skips = true;
        let mut covered = 0;
        for round in 0..12usize {
            // The store moves between the builds' steps.
            add_one(&mut store, 5 + round * 2);
            add_one(&mut store, 6 + round * 2);
            let n = store.reindex_head().unwrap();
            let stored = store.ids_after(0, 1000).unwrap();
            log_ids(
                &store,
                stored.into_iter().filter(|id| id % 3 == (round % 3) as i64),
            );
            store
                .connection()
                .execute_batch(&format!(
                    "UPDATE torrents SET name = 'Round.{round}.Rename.mkv' WHERE id = {r};
                     INSERT INTO reindex_log (torrent_id) VALUES ({r});",
                    r = 1 + (n as usize + round) % (6 + round * 2),
                ))
                .unwrap();
            if round % 4 == 3 {
                let id = 2 + round as i64;
                if let Some(t) = store.torrent(id).unwrap() {
                    store.delete_torrents(&[t.info_hash.0]).unwrap();
                }
            }
            // A merge's new source bit, as an import's are, logged by the
            // store itself.
            let merged = 1 + (round as i64 * 5) % (6 + round as i64 * 2);
            if let Some(t) = store.torrent(merged).unwrap() {
                store
                    .write(&lodestar_store::WriteBatch {
                        touches: &[lodestar_store::Touch {
                            hash: t.info_hash,
                            sources: 1u64 << nyaa.get(),
                            at: 1_700_000_000,
                            public: false,
                        }],
                        ..lodestar_store::WriteBatch::default()
                    })
                    .unwrap();
            }
            // Put aside for a list's judgment, then served again: no
            // document while held.
            let held = 1 + (round as i64 * 7) % (6 + round as i64 * 2);
            store
                .connection()
                .execute_batch(&format!(
                    "UPDATE torrents SET flags = (flags | {flag}) - (flags & {flag}) WHERE id = {held};
                     INSERT INTO reindex_log (torrent_id) VALUES ({held});",
                    flag = lodestar_store::flags::LIST_PENDING,
                ))
                .unwrap();
            covered += wa.catch_up_counted(&mut store, 4).unwrap().covered;
            wb.catch_up_counted(&mut store, 4).unwrap();
        }
        for w in [&mut wa, &mut wb] {
            while w.catch_up(&mut store, 4).unwrap() > 0 {}
            w.commit().unwrap();
        }
        assert!(covered > 0, "the skips ran");
        assert_eq!(a.num_docs(), b.num_docs());
        assert_eq!(a.num_files(), b.num_files());
        // Each torrent's stored documents, field by field, in both indexes
        // (flags, privacy, the `type:` tag and the rest).
        let max = store.reindex_head().unwrap().max(40);
        let mut seen = 0;
        for id in 1..=max {
            let doc = stored(&a, id);
            seen += doc.0.len() as u64;
            assert_eq!(doc, stored(&b, id), "torrent {id}");
        }
        assert_eq!(seen, a.num_docs(), "every document compared");
        let mut queries: Vec<String> = (0..30).map(|i| format!("walk {i}")).collect();
        queries.extend((0..12).map(|r| format!("round {r} rename")));
        queries.extend(["mkv", "source:nyaa", "source:dht"].map(String::from));
        assert!(hits(&a, "source:nyaa") > 0, "merges reached the index");
        for q in &queries {
            assert_eq!(hits(&a, q), hits(&b, q), "{q}");
        }
    }

    /// X-index-watermark-guard: the walk starts and the `reindex_log`
    /// watermark rises to the pruned point in the same commit, on both
    /// indexes, and never goes down. A restart mid-walk resumes it from
    /// its cursor, so a torrent deleted while the index was behind (its
    /// log entry pruned) goes whether the walk had reached it or not.
    #[test]
    fn resync_through_raises_the_watermark_and_a_restart_mid_walk_skips_nothing() {
        let mut store = store(20);
        let index = SearchIndex::in_memory().unwrap();
        let mut w = index.writer(HEAP).unwrap();
        while w.catch_up(&mut store, 100).unwrap() > 0 {}
        w.commit().unwrap();
        // Deleted while the index wasn't following, and one held waiting
        // for a list's judgment (served by nothing), their entries pruned.
        for id in [3, 15] {
            let hash = store.torrent(id).unwrap().unwrap().info_hash.0;
            store.delete_torrents(&[hash]).unwrap();
        }
        store
            .connection()
            .execute(
                "UPDATE torrents SET flags = flags | ?1 WHERE id = 10",
                [lodestar_store::flags::LIST_PENDING],
            )
            .unwrap();
        store
            .connection()
            .execute("DELETE FROM reindex_log", [])
            .unwrap();
        let through = store.reindex_head().unwrap();
        assert!(index.reindex_watermark().unwrap() < through);
        w.resync_through(through).unwrap();
        assert_eq!(index.reindex_watermark().unwrap(), through, "committed");
        assert_eq!(w.torrents.population.pending(), Some((0, 20)));
        assert_eq!(w.files.population.pending(), Some((0, 20)));
        w.resync_through(through - 1).unwrap();
        assert_eq!(index.reindex_watermark().unwrap(), through, "never lower");
        // Part of the walk, then a restart.
        assert_eq!(w.catch_up_counted(&mut store, 5).unwrap().backfilled, 5);
        w.commit().unwrap();
        w.finish().unwrap();
        assert_eq!(index.num_docs(), 19, "3 gone, 15 not reached");
        let mut w = index.writer(HEAP).unwrap();
        // The first five stored ids end at 6: 3 is gone.
        assert_eq!(w.torrents.population.pending(), Some((6, 20)), "resumed");
        assert_eq!(index.reindex_watermark().unwrap(), through);
        while w.catch_up(&mut store, 3).unwrap() > 0 {}
        w.commit().unwrap();
        assert_eq!(w.torrents.population.pending(), None);
        assert_eq!(index.num_docs(), 17, "15 and the held 10 went too");
    }

    /// The walk clears a document whose torrent has no `torrents` row at
    /// all, as after a promotion a power loss rolled back (its item is
    /// unverified again, at an id below the store's highest), on both
    /// indexes, and keeps every torrent the store has.
    #[test]
    fn the_walk_clears_documents_with_no_stored_row() {
        let mut store = store(20);
        let index = SearchIndex::in_memory().unwrap();
        let mut w = index.writer(HEAP).unwrap();
        while w.catch_up(&mut store, 100).unwrap() > 0 {}
        w.commit().unwrap();
        // Gone without a log entry: nothing tells the index.
        let hash = store.torrent(5).unwrap().unwrap().info_hash.0;
        store.delete_torrents(&[hash]).unwrap();
        store
            .connection()
            .execute("DELETE FROM reindex_log WHERE torrent_id = 5", [])
            .unwrap();
        let docs = |index: &SearchIndex, id: u64| {
            let q = |f| TermQuery::new(Term::from_field_u64(f, id), IndexRecordOption::Basic);
            let t = index
                .searcher()
                .search(&q(index.fields.id), &Count)
                .unwrap();
            let f = index.files.reader.searcher();
            (t, f.search(&q(index.files.fields.torrent), &Count).unwrap())
        };
        assert_eq!(docs(&index, 5), (1, 1));
        w.resync().unwrap();
        // Small steps, so the span deleted is the step's, not the store's.
        while w.catch_up(&mut store, 3).unwrap() > 0 {}
        w.commit().unwrap();
        assert_eq!(w.torrents.population.pending(), None);
        assert_eq!(docs(&index, 5), (0, 0));
        assert_eq!(docs(&index, 4), (1, 1));
        assert_eq!(docs(&index, 6), (1, 1));
        assert_eq!(index.num_docs(), 19);
    }

    #[test]
    fn a_step_that_only_moves_the_cursor_is_committed() {
        let mut store = store(10);
        // The highest id is deleted before the walk starts: watermarks
        // never go down, so the walk runs to 10 with 9 torrents stored.
        let top = store.torrent(10).unwrap().unwrap().info_hash.0;
        let index = SearchIndex::in_memory().unwrap();
        let mut w = index.writer(HEAP).unwrap();
        while w.catch_up(&mut store, 100).unwrap() > 0 {}
        store.delete_torrents(&[top]).unwrap();
        while w.catch_up(&mut store, 100).unwrap() > 0 {}
        w.commit().unwrap();
        drop(w);
        let index = index.with_generations(sig_shipped()).unwrap();
        let mut w = index.writer(HEAP).unwrap();
        // Exactly the 9 stored: the cursor stops at 9.
        assert_eq!(w.catch_up_counted(&mut store, 9).unwrap().backfilled, 9);
        w.commit().unwrap();
        let backfilling = Availability::Backfilling { done: 9, upto: 10 };
        assert_eq!(index.availability("payload_sig"), backfilling);
        // Nothing left to read, but the walk completes: pending, so the
        // live indexer commits it.
        assert_eq!(w.catch_up_counted(&mut store, 9).unwrap().backfilled, 0);
        assert!(w.pending() > 0);
        w.commit().unwrap();
        assert_eq!(index.availability("payload_sig"), Availability::Ready);
        assert_eq!(w.catch_up(&mut store, 9).unwrap(), 0);
        assert_eq!(w.pending(), 0);
    }

    #[test]
    fn a_name_no_index_has_fails_closed() {
        let index = SearchIndex::in_memory().unwrap();
        for typo in [
            "payload_sgi",
            "file.categry",
            "file.",
            "",
            "file.payload_sig",
        ] {
            assert_eq!(index.availability(typo), Availability::Missing, "{typo:?}");
            let q: Box<dyn Query> = Box::new(AllQuery);
            assert!(index.prefilter(typo, &index.searcher(), q).is_none());
        }
        assert_eq!(index.availability("name"), Availability::Ready);
        assert_eq!(index.availability("file.name"), Availability::Ready);
        assert_eq!(index.availability("file.category"), Availability::Ready);
    }

    #[test]
    fn both_indexes_walk_in_lockstep_from_the_lower_cursor() {
        let mut store = store(30);
        let index = SearchIndex::in_memory().unwrap();
        let mut w = index.writer(HEAP).unwrap();
        while w.catch_up(&mut store, 100).unwrap() > 0 {}
        w.commit().unwrap();
        drop(w);
        // One producer ships and walks a third of the way...
        let first = sig_shipped();
        let index = index.with_generations(first.clone()).unwrap();
        let mut w = index.writer(HEAP).unwrap();
        assert_eq!(w.catch_up_counted(&mut store, 10).unwrap().backfilled, 10);
        w.commit().unwrap();
        drop(w);
        // ...then a second, on the other index, starts from the beginning.
        let index = index
            .with_generations(first.with("file.category", 2))
            .unwrap();
        let backfilling = |done, upto| Availability::Backfilling { done, upto };
        assert_eq!(index.availability("payload_sig"), backfilling(10, 30));
        assert_eq!(index.availability("file.category"), backfilling(0, 30));
        let mut w = index.writer(HEAP).unwrap();
        // One pass from the lower cursor: 20 torrents read once each, the
        // first ten only into the file index.
        assert_eq!(w.catch_up_counted(&mut store, 20).unwrap().backfilled, 20);
        w.commit().unwrap();
        assert_eq!(index.availability("payload_sig"), backfilling(20, 30));
        assert_eq!(index.availability("file.category"), backfilling(20, 30));
        while w.catch_up(&mut store, 20).unwrap() > 0 {}
        w.commit().unwrap();
        assert_eq!(index.availability("payload_sig"), Availability::Ready);
        assert_eq!(index.availability("file.category"), Availability::Ready);
        assert_eq!((index.num_docs(), index.num_files()), (30, 30));
    }

    #[test]
    fn a_read_only_index_reports_what_it_recorded() {
        let index = Index::create_in_ram(schema::build().0);
        let mut w = index
            .writer_with_num_threads::<TantivyDocument>(1, HEAP)
            .unwrap();
        let mut prepared = w.prepare_commit().unwrap();
        prepared.set_payload(&format!(
            "{PAYLOAD_PREFIX}9;reindex:0;pop:payload_sig=1@3/9,verified=0"
        ));
        prepared.commit().unwrap();
        let [t, _] = read_only_population(&index, &index).unwrap();
        // As recorded, not reconciled with this build's generations.
        assert_eq!(
            t.availability("payload_sig"),
            Some(Availability::Backfilling { done: 3, upto: 9 })
        );
        assert_eq!(t.availability("verified"), Some(Availability::NoProducer));
        // Without a `pop:` part it predates tracking: nothing recorded.
        let bare = Index::create_in_ram(schema::build().0);
        assert_eq!(
            read_only_population(&bare, &bare).unwrap()[0],
            PopState::default()
        );
    }
}
