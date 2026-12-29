//! The search engine (architecture §8): the name tokenizer, the torrent
//! index schema, near-real-time indexing that follows the store, and
//! queries, paged through searcher leases and cursors.

mod cache;
mod cancel;
pub mod catalogue;
pub mod collapse;
mod compile;
mod count;
mod cursor;
mod delete;
mod disk;
mod doc;
mod explain;
pub mod facets;
pub mod files;
mod filter;
mod handle;
pub mod hashes;
mod index;
mod keep_score;
mod key;
mod lease;
mod live;
pub mod log_events;
pub mod natural;
mod percolate;
mod phrase;
pub mod population;
mod prefix;
pub mod query;
mod rebuild;
pub mod recovery;
pub mod regex;
pub(crate) mod regex_permit;
pub mod regex_verify;
mod retry_dir;
pub mod saved_rewrite;
pub mod schema;
pub mod searching;
mod seek_guard;
mod sorted;
mod space;
mod stem;
pub mod suggest;
#[cfg(test)]
mod testing;
pub mod tokenizer;
mod unfinished;
pub mod warm;

pub use cache::{
    CacheConfig, CacheStats, CachedFacets, CachedSearch, FacetSpec, Generation, KindStats, Outcome,
    ResultCache, SearchSpec,
};
pub use cancel::{CancelOnDrop, CancelToken};
pub use collapse::{CollapsedPage, Row, Unavailable};
pub use count::{EXACT_UP_TO, Total};
pub use cursor::{Cursor, KeyCursor, LeaseId, Mark, Position, StepId};
pub use disk::{DiskStats, space_by_field_at};
pub use doc::{
    DocEnrichment, DocProvenance, REMOTE_UNVERIFIED_TERM, RuleEnrichment, TRIGRAM_PREFIX_BYTES,
    TitleIdentityParts, TorrentDoc, class_tags, class_titles, extension, flag_names,
    stored_verified, title_identity_parts,
};
pub use explain::{EXPLAIN_MAX, Explained, Explanation, Parts, Priors, WEIGHTS, Weights, explain};
pub use facets::{
    Bin, Facet, FacetParams, Facets, Histo, Histogram, TermCounts, Unit, ValueCount, facets,
    with_filters,
};
pub use filter::{in_time, minute_of_day};
pub use handle::SearchHandle;
pub use index::{
    BUILD_MERGE_THREADS, CacheUsage, CatchUp, Compiled, Error, Hit, Indexer, MERGE_THREADS,
    Penalty, RankWeights, Result, Results, SEARCH_THREADS, STEM_FALLBACK_BELOW, ScoreParts,
    SearchIndex, Sort, index_dir,
};
pub use lease::{EXACT_BUDGET, FirstRead, Lease, LeaseConfig, Leases, Page, Start};
pub use live::{CommitHook, Committed, IndexStats, LiveConfig, LiveIndexer, RECORD_PATIENCE};
pub use percolate::{Due, Matched, PercolateLimits, Percolation, percolate, percolate_one};
pub use population::{Availability, FieldAvailability, Generations};
pub use query::{MAX_REGEX_CLAUSES, Node, ParseError, REGEX_TOO_MANY, Units, parse, parse_with};
pub use rebuild::{
    IndexVersion, Ranking, Rebuild, RebuildPhase, RebuildProgress, Serving, ServingConfig,
    repair_store_behind_index,
};
pub use space::FreeSpace;
pub use warm::{WARM_AT_MOST, Warmed};
