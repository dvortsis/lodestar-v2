//! `/parse` and `/search` (§8, §9), and the query AST they carry.

use lodestar_search::query::Node;
use serde::{Deserialize, Deserializer, Serialize};
use utoipa::{IntoParams, ToSchema};

/// `GET /parse?q=`.
#[derive(Debug, Clone, Default, Deserialize, IntoParams)]
#[serde(default)]
#[into_params(parameter_in = Query)]
pub struct ParseQuery {
    /// The query text; empty matches everything. Sizes read as typed:
    /// `GB` is 10^9 bytes, `GiB` 2^30 (on `size:` and `largest:`; stored
    /// filter rules keep the 1,024 reading).
    pub q: String,
    /// Also read `q` as natural phrasing ("4k movies from 2020 over
    /// 10gb") and propose the query it means, in `natural`.
    pub natural: bool,
}

/// `GET /parse`: the AST and the canonical text it prints as.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ParseResponse {
    #[serde(serialize_with = "super::sorted")]
    #[schema(value_type = AstNode)]
    pub ast: Node,
    pub canonical: String,
    /// With `natural=true`: the query `q` means as natural phrasing, for
    /// the UI to preview as chips. Nothing applies it.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        serialize_with = "super::sorted_some"
    )]
    #[schema(nullable = false)]
    pub natural: Option<NaturalProposal>,
}

/// What natural phrasing proposes (§10.4): recognised words become
/// clauses, and every other word stays as text.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[schema(example = json!({
    "ast": { "op": "and", "of": [] },
    "canonical": "res:2160p type:movie year:2020 size:>=10GB",
    "chips": [
        { "from": { "end": 2, "start": 0 }, "text": "res:2160p" },
        { "from": { "end": 9, "start": 3 }, "text": "type:movie" }
    ],
    "text": []
}))]
pub struct NaturalProposal {
    #[serde(serialize_with = "super::sorted")]
    #[schema(value_type = AstNode)]
    pub ast: Node,
    /// The proposed query; it parses back to the same AST under the
    /// typed reading (`10GB` is 10^9 bytes), as `q` does.
    pub canonical: String,
    /// The recognised clauses, in the order they appear.
    pub chips: Vec<NaturalChip>,
    /// The words kept as text.
    pub text: Vec<String>,
}

/// One recognised clause and the words it came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct NaturalChip {
    /// Characters of `q`, end exclusive.
    pub from: super::suggest::CharRange,
    /// The clause as query text (`res:2160p`).
    pub text: String,
}

/// `POST /search`'s body, and `GET /search`'s parameters (where `ast` is
/// refused: send an AST with POST).
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct SearchRequest {
    /// The query text. Send `q` or `ast`, not both. Sizes read as typed:
    /// `GB` is 10^9 bytes, `GiB` 2^30 (on `size:` and `largest:`; stored
    /// filter rules keep the 1,024 reading).
    pub q: Option<String>,
    /// A query AST, as `/parse` returns it; it must be one the parser
    /// could produce.
    #[schema(value_type = Option<AstNode>)]
    pub ast: Option<Node>,
    /// `relevance` (the default), or `discovered`, `size`, `files`,
    /// `seeders`, `leechers`, `trackers` or `seen` with an optional `+`
    /// (ascending) or `-` (descending, the default). Never-scraped
    /// torrents sort last either way.
    #[schema(example = "-discovered")]
    pub sort: Option<String>,
    /// Results per page: 1–200, 50 by default.
    pub limit: Option<usize>,
    /// `offset + limit` may not pass 10,000. Not with `cursor`.
    pub offset: Option<usize>,
    /// Include torrents a filter rule hid (§20.3).
    pub hidden: Option<bool>,
    /// The user's zone for `time:`, in minutes east of UTC (−840 to 840);
    /// 0 by default.
    pub tz: Option<i32>,
    /// The previous page's `next_cursor`, to read the next page from the
    /// same index snapshot. Send the same `q` (or `ast`), `sort` and
    /// `hidden` with it.
    pub cursor: Option<String>,
    /// `group` to show one row per group of versions (the best version
    /// under `sort`, with `others` on the row), or `none` (the default).
    /// While group data isn't ready the results come ungrouped and
    /// `collapse_unavailable` says why; never an error. Send the same
    /// value with a `cursor`.
    ///
    /// Left out of the body's schema, as `explain` is: a new field would
    /// become required in the generated client types for every caller.
    /// `GET` lists it as a parameter; `POST` accepts it the same way.
    #[schema(ignore)]
    pub collapse: Option<String>,
    /// With `collapse=group`, count the groups exactly, up to about a
    /// million of them and within a time budget (`groups_approx` says
    /// whether it made it). `total` is exact without it. `1` or `true`.
    #[serde(deserialize_with = "flag")]
    #[schema(value_type = Option<bool>)]
    pub exact: Option<bool>,
    /// Explain how each hit was scored (`explain` in the response): the
    /// first page only (no `offset` or `cursor`), and at most 100 hits,
    /// so `limit` is capped at 100. `1` or `true`.
    ///
    /// Left out of the schema: every other field has a default, which
    /// makes the generated client types require it, and an optional
    /// debugging flag shouldn't make every caller send it. `GET` lists it
    /// as a parameter; `POST` accepts it the same way.
    #[serde(deserialize_with = "flag")]
    #[schema(ignore)]
    pub explain: Option<bool>,
}

/// A boolean that a query string may also spell `1` or `0`.
fn flag<'de, D: Deserializer<'de>>(d: D) -> Result<Option<bool>, D::Error> {
    struct Flag;
    impl<'de> serde::de::Visitor<'de> for Flag {
        type Value = Option<bool>;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("true, false, 1 or 0")
        }

        fn visit_bool<E: serde::de::Error>(self, v: bool) -> Result<Self::Value, E> {
            Ok(Some(v))
        }

        fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
            match v {
                "true" | "1" => Ok(Some(true)),
                "false" | "0" => Ok(Some(false)),
                _ => Err(E::invalid_value(serde::de::Unexpected::Str(v), &self)),
            }
        }

        fn visit_none<E: serde::de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_some<E: Deserializer<'de>>(self, d: E) -> Result<Self::Value, E::Error> {
            d.deserialize_any(Flag)
        }
    }
    d.deserialize_any(Flag)
}

/// `GET`/`POST /search`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SearchResponse {
    /// The query as the server understood it, as the user would type it
    /// (sizes in the unit typed, `size:>10GB`): it reads back the same
    /// as `q`.
    pub canonical: String,
    /// Present only when asked for with `explain`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub explain: Option<SearchExplain>,
    pub hits: Vec<SearchHit>,
    pub limit: usize,
    /// Pass as `cursor` for the next page, read from the same index
    /// snapshot (§8); null on the last page. Opaque, URL-safe, at most
    /// 256 characters, valid for 10 minutes after its last use.
    #[schema(required = true)]
    pub next_cursor: Option<String>,
    /// What the server left out of these results, for the UI to say:
    /// `adult_hidden` when the query asks for Adult (`type:adult`,
    /// `adult:…`) while "Show adult content" is off, so it matched
    /// nothing adult (§20.9); `fields_incomplete` when a clause names a
    /// field still being filled in (see `incomplete_fields`).
    pub notices: Vec<SearchNotice>,
    /// The fields this query's clauses name that the index can't fully
    /// answer for yet, when `notices` has `fields_incomplete`; empty
    /// otherwise.
    /// Always sent; optional in the schema so older clients and
    /// fixtures stay valid.
    #[serde(default)]
    pub incomplete_fields: Vec<UnpopulatedField>,
    /// Hits before this page.
    pub offset: usize,
    /// Present only on a first page with no matches whose query has two
    /// or more top-level clauses: what removing each would give (§10.4
    /// "No results").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub recovery: Option<SearchRecovery>,
    /// Few exact matches: plural forms in titles were included too (§8),
    /// ranked after the exact ones.
    pub stemmed: bool,
    pub took_ms: f64,
    /// Matches in all, not just this page.
    pub total: usize,
    /// `total` is an estimate (shown with "≈"). A search counts every
    /// match, however many, so it's exact but for one case: `total` is
    /// corrected by the rows this page left out, and with more matches
    /// past the page, that makes it an estimate.
    pub total_approx: bool,
    /// A `/…/` term ran out of its time budget (RX-1): the hits and
    /// `total` are what was checked in time, so show the count with "≈"
    /// and say the search stopped. `total` can be too low, or too high
    /// when the pattern is excluded (`-/x/`). Every page of the search
    /// says the same. Never the same as `total_approx`. Sent only when
    /// true, so other responses are as before.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stopped: bool,
    /// The time budget the patterns ran out of, in whole seconds ("Stopped
    /// after 2 s"); sent only with `stopped`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub stopped_after_secs: Option<u64>,
    /// The rows are groups of versions (`collapse=group` with group data
    /// ready): each hit has `others`, `offset` counts groups, and
    /// `groups` is sent. `total` still counts torrents. A collapsed page
    /// can come back short, even empty, with a `next_cursor`: it stopped
    /// at its scan bound, and the next page carries on. Sent only when
    /// true, so ungrouped responses are as before.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub collapsed: bool,
    /// Why `collapse=group` came back ungrouped; absent otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub collapse_unavailable: Option<CollapseUnavailable>,
    /// Groups among all the matches, when `collapsed`: exact up to at
    /// least 100,000 matches, and may be an estimate above that
    /// (`groups_approx`); `exact` asks for the exact count.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub groups: Option<usize>,
    /// `groups` is an estimate (shown with "≈"); sent with `groups`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub groups_approx: Option<bool>,
}

/// `POST /search/hidden`: what "N hidden · Show" says beside the results.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[schema(example = json!({"hidden_total": 12}))]
pub struct SearchHiddenCount {
    /// Matches of the query a filter rule hid, which `hidden=true` would
    /// add: counted under the request's verified default and Adult
    /// visibility, so never Adult while it's hidden, and never unverified
    /// torrents ("Show" doesn't bring them back). Quarantined and dropped
    /// torrents are never indexed. 0 at once when nothing in the index is
    /// hidden. Null when there's nothing to offer: the request already
    /// sends `hidden=true`, the query names `hidden` itself, the count ran
    /// out of its time budget, or it would be an estimate.
    #[schema(required = true)]
    pub hidden_total: Option<usize>,
}

/// `collapse` on `GET /search`: `group` for one row per group of
/// versions, `none` (the default) for every torrent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CollapseMode {
    Group,
    None,
}

impl CollapseMode {
    /// Every mode, in the order an error lists them.
    pub const ALL: [CollapseMode; 2] = [CollapseMode::Group, CollapseMode::None];

    /// The query value, as serde (and so the OpenAPI schema) spells it.
    pub fn as_str(self) -> &'static str {
        match self {
            CollapseMode::Group => "group",
            CollapseMode::None => "none",
        }
    }
}

/// Parses the query value through serde, so the accepted spellings are
/// the schema's own.
impl std::str::FromStr for CollapseMode {
    type Err = serde::de::value::Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        use serde::de::IntoDeserializer;
        CollapseMode::deserialize(s.into_deserializer())
    }
}

/// Why a search asked to collapse came back ungrouped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CollapseUnavailable {
    /// Group data (`group_key`) is still being written, after an upgrade
    /// or during a rebuild.
    GroupKeyNotReady,
}

/// Zero-result recovery: up to [`MAX_CLAUSES`] top-level clauses of the
/// query (the `of` of a root `and`), each with the total the
/// query has without it, counted on the same snapshot and with the same
/// visibility as the search (filter-hidden torrents and Adult stay out
/// as they did; removing `adult:…` or `hidden:…` never brings them back).
///
/// [`MAX_CLAUSES`]: lodestar_search::recovery::MAX_CLAUSES
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SearchRecovery {
    /// In query order.
    pub clauses: Vec<ClauseRemoval>,
    /// Top-level clauses past the 8 counted (filters are counted before
    /// free text), left out.
    pub skipped: usize,
}

/// One top-level clause and what the query gives without it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ClauseRemoval {
    /// The clause's position among the AST's top-level clauses, as the
    /// active-filter strip numbers them.
    pub index: usize,
    /// The clause as query text (`trackers:>=3`).
    pub clause: String,
    /// The query without the clause: search with it to remove it.
    #[serde(serialize_with = "super::sorted")]
    #[schema(value_type = AstNode)]
    pub without: Node,
    /// `without` as canonical query text.
    pub canonical: String,
    /// Matches without the clause. Absent when the shared deadline passed
    /// before it was fully counted (never 0 or a guess for that): show
    /// nothing for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub total: Option<usize>,
    /// `total` is an estimate (shown with "≈"): exact up to 10,000
    /// matches, and may be an estimate above that. The search without the
    /// clause then gives its exact count.
    pub total_approx: bool,
}

/// `GET /search/state`: the index's size, growth and rebuild, for the
/// search page's "Cold start" and "Index rebuilding" states (§10.4).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[schema(example = json!({
    "catching_up": null,
    "cold_start": false,
    "core_gate": null,
    "growing": true,
    "growth_hours": 24.0,
    "growth_per_hour": 2104.5,
    "rebuild": null,
    "searchable_torrents": 84210,
    "unavailable": [],
    "unpopulated": [
        {"field": "source", "state": "backfilling", "done": 41000, "upto": 84000}
    ],
    "updated_at": 1792681200
}))]
pub struct SearchIndexState {
    /// The index trails the store by more than one live commit: the
    /// "Search is still loading" banner (X-index-ready-partial). Search
    /// answers meanwhile, from what's searchable so far. Null once the
    /// index is within a commit of the store.
    /// Always sent; optional in the schema so older clients and fixtures
    /// stay valid.
    #[serde(default)]
    pub catching_up: Option<IndexCatchUp>,
    /// Fewer than 1,000 searchable torrents, and not `catching_up`: the
    /// full-page "The index is still growing" state (§10.19).
    pub cold_start: bool,
    /// Stored torrents are being checked again after a rules change, and
    /// search shows only those already checked: how far along. Null when
    /// they aren't.
    /// Always sent; optional in the schema so older clients and fixtures
    /// stay valid.
    #[serde(default)]
    pub core_gate: Option<SearchCoreGate>,
    /// Fewer than 1,000,000 searchable torrents, and not `catching_up`:
    /// the "still growing" banner (decision S-search-2a).
    pub growing: bool,
    /// Hours of the last 24 whole UTC hours the index was measured in
    /// (`COVERAGE` seconds on its index dim, `docs/metrics.md` §7.7),
    /// which `growth_per_hour` averages over.
    pub growth_hours: f64,
    /// Torrents that became searchable in the last 24 whole UTC hours
    /// (the `NEWLY_SEARCHABLE` rollup), per hour of `growth_hours`; null
    /// when nothing was measured.
    #[schema(required = true)]
    pub growth_per_hour: Option<f64>,
    /// The rebuild under way; null when none is.
    #[schema(required = true)]
    pub rebuild: Option<IndexRebuild>,
    /// Documents in the search index (as `/stats`'s
    /// `searchable_torrents`).
    pub searchable_torrents: u64,
    /// Fields the serving index lacks: clauses on them match nothing
    /// until a rebuild adds them.
    pub unavailable: Vec<String>,
    /// Every field the serving index can't fully answer for: the
    /// `unavailable` ones (as `missing`), then those nothing fills yet
    /// and those being filled in, with how far along.
    /// Always sent; optional in the schema so older clients and
    /// fixtures stay valid.
    #[serde(default)]
    pub unpopulated: Vec<UnpopulatedField>,
    /// Unix seconds these numbers were read.
    pub updated_at: i64,
}

/// `/search/state`'s `core_gate`: what the search page's line needs of the
/// Insights exception's `CoreGateProgress`, under the same names. The ids
/// and the failures stay there.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SearchCoreGate {
    /// 1 while the likeliest are checked first; 2 while every torrent is.
    pub phase: u8,
    /// Phase 2 only: the share done, in whole percent, 0 to 0.99. Absent
    /// in phase 1, and while no torrent is stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<f64>,
}

/// A rebuild's progress, as `event: rebuild` sends it, with when it
/// started.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct IndexRebuild {
    /// Torrents in the new index so far.
    pub done: u64,
    /// Why it stopped, once `failed`.
    #[schema(required = true)]
    pub error: Option<String>,
    /// The index serving meanwhile, e.g. `v3-t1`.
    pub from: String,
    pub phase: super::events::RebuildPhase,
    /// Unix seconds.
    pub started_at: u64,
    /// The index being built.
    pub to: String,
    /// Torrents to build before finishing.
    pub total: u64,
    /// Fields that match nothing until the swap.
    pub unavailable: Vec<String>,
}

/// How far the index has caught up with the store
/// (`/search/state`'s `catching_up`): after a reindex or on a new install
/// it starts empty and fills, and a backlog stored while the server was
/// stopped (an import) is indexed after the start.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct IndexCatchUp {
    /// Torrents searchable so far, as `searchable_torrents`.
    pub searchable: u64,
    /// Torrents in the store: the count the process keeps, or, before
    /// that count lands after a start, an upper bound read from the ids.
    pub total: u64,
    /// `total` is that upper bound: shown with "≈".
    pub total_approx: bool,
}

/// A note on what a search left out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SearchNotice {
    /// The query asks for Adult, which is hidden: turn on "Show adult
    /// content" in Settings to see it.
    AdultHidden,
    /// A clause names a field the serving index can't fully answer for
    /// yet (being filled in, or not in this index): some matches may be
    /// missing. `incomplete_fields` says which and how far along.
    FieldsIncomplete,
}

/// A field the serving index can't fully answer for (architecture §8,
/// the population contract): `/search/state`'s `unpopulated`, and a
/// search's `incomplete_fields`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct UnpopulatedField {
    /// The field as the query language and `/search/state` name it;
    /// file-index fields as `file.<name>`.
    #[schema(example = "source")]
    pub field: String,
    pub state: FieldState,
    /// While `backfilling`: torrents with ids up to this have the field.
    /// Null otherwise.
    #[schema(required = true)]
    pub done: Option<i64>,
    /// While `backfilling`: torrents with ids in `(done, upto]` may not
    /// have it yet; later ones do. Null otherwise.
    #[schema(required = true)]
    pub upto: Option<i64>,
}

/// Why a field isn't complete.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum FieldState {
    /// The serving index doesn't have it (an older index serving during
    /// a rebuild): clauses on it match nothing.
    Missing,
    /// Nothing fills it yet: no document has it.
    NoProducer,
    /// Being filled in for the torrents indexed before it shipped.
    Backfilling,
}

impl UnpopulatedField {
    /// `f` as reported; `None` when it's ready (nothing to report).
    pub fn of(f: &lodestar_search::FieldAvailability) -> Option<UnpopulatedField> {
        use lodestar_search::Availability as A;
        let (state, done, upto) = match f.availability {
            A::Ready => return None,
            A::Missing => (FieldState::Missing, None, None),
            A::NoProducer => (FieldState::NoProducer, None, None),
            A::Backfilling { done, upto } => (FieldState::Backfilling, Some(done), Some(upto)),
        };
        Some(UnpopulatedField {
            field: f.field.clone(),
            state,
            done,
            upto,
        })
    }
}

/// `SearchHit.resolution`'s schema: a string or null, the string one of
/// `Resolution::ALL` in its canonical form. Built from the parser's list,
/// so a new resolution reaches the document (and the web client's type)
/// on the next `cargo run -p lodestar --bin openapi`; CI's drift check
/// fails until it's committed. `schema_with` replaces the derived schema
/// whole, so the field's description is written here (and
/// `tests/openapi.rs` checks it names every value).
fn resolution_schema() -> utoipa::openapi::Object {
    use lodestar_release_parser::Resolution;
    use utoipa::openapi::{ObjectBuilder, Type, schema::SchemaType};
    let values = Resolution::ALL
        .iter()
        .map(|r| serde_json::Value::from(r.as_str()))
        .chain([serde_json::Value::Null]);
    // `example`, as the derived schemas write it; utoipa 5 deprecates it
    // for OpenAPI 3.1's `examples`.
    #[allow(deprecated)]
    ObjectBuilder::new()
        .schema_type(SchemaType::from_iter([Type::String, Type::Null]))
        .description(Some(
            "The release resolution the name gives, in the canonical form `res:`\n\
             matches: `480p`, `576p`, `720p`, `1080i`, `1080p`, `1440p`, `2160p`\n\
             or `4320p` (aliases such as `4k`, `8k` or a bare `1080` are stored\n\
             in this form). Null = none in the name, or not classified.",
        ))
        .enum_values(Some(values))
        .example(Some(Resolution::R1080p.as_str().into()))
        .build()
}

/// One search result: the torrent summary (`docs/metrics.md` §7.1), its
/// relevance and, for a query with a file clause, the files that matched.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SearchHit {
    /// `scene`, `movie`, `photos`, `comics`, `game`, `vr` or `audio`;
    /// set only when `content_type` is `adult`.
    #[schema(required = true)]
    pub adult_kind: Option<String>,
    /// Null = never scraped.
    #[schema(required = true)]
    pub completed: Option<u32>,
    /// What the torrent is made of, by colour group, in the composition
    /// bar's order; groups without files are left out, and it's empty
    /// before classification.
    pub composition: Vec<CompositionShare>,
    /// `movie`, `tv`, `music`, `audiobook`, `ebook`, `comic`, `software`,
    /// `game`, `images`, `video`, `other` or `adult`; null = not
    /// classified.
    #[schema(required = true)]
    pub content_type: Option<String>,
    pub discovered_at: i64,
    pub files: u64,
    #[schema(example = json!(["single_file"]))]
    pub flags: Vec<String>,
    /// 40 hex digits.
    pub hash: String,
    /// 64 hex digits; null for a v1-only torrent.
    #[schema(required = true)]
    pub hash_v2: Option<String>,
    /// The torrent's row id; left out for an API key, whose view also
    /// bounds ids.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub id: Option<i64>,
    /// Stable reason keys (`docs/metrics.md` §7.1); empty when there are
    /// none or before classification.
    #[schema(example = json!(["double-extension"]))]
    pub junk_reasons: Vec<String>,
    /// 0–100; null = not classified.
    #[schema(required = true)]
    pub junk_score: Option<u8>,
    /// Null = never scraped.
    #[schema(required = true)]
    pub last_scrape_at: Option<i64>,
    /// The latest DHT sighting.
    pub last_seen_at: i64,
    /// Null = never scraped.
    #[schema(required = true)]
    pub leechers: Option<u32>,
    /// Other matches in this hit's group of versions; present only on a
    /// collapsed search's hits (`collapsed`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub others: Option<u64>,
    /// Positions in the torrent's file list, at most 20; present only when
    /// the query has a file clause.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub matched_files: Option<Vec<u64>>,
    /// How many of the torrent's indexed files match, exactly, however many
    /// `matched_files` lists; present exactly when it is. Files the file
    /// index leaves out (in smart mode, some files of large packs) never
    /// count.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub matched_file_count: Option<u64>,
    pub metadata_at: i64,
    pub name: String,
    pub piece_len: u64,
    /// The release resolution the name gives; null = none. Its schema,
    /// description included, is `resolution_schema`'s.
    #[schema(required = true, schema_with = resolution_schema)]
    pub resolution: Option<String>,
    /// How the title was found when the name wasn't informative:
    /// `files`, `folder` or `structure`; null = from the name itself, or
    /// not classified.
    #[schema(required = true)]
    pub resolved_via: Option<String>,
    /// Relevance; 0 under any sort but `relevance`. Left out for an API
    /// key, whose view also bounds scores.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub score: Option<f64>,
    /// Null = never scraped.
    #[schema(required = true)]
    pub seeders: Option<u32>,
    /// No tracker reported: the counts are the DHT's estimate (show ≈).
    pub seeders_approx: bool,
    pub size: u64,
    /// The source that found it first, or the first one this caller may
    /// see (§18.7: a private source is shown only to the admin session).
    /// On `/search` hits only, and absent when none is known or visible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub source: Option<HitSource>,
    /// One tracker reports a swarm nothing else sees (§8): fake seeding.
    pub swarm_suspect: bool,
    /// The resolved title; null = not resolved.
    #[schema(required = true)]
    pub title: Option<String>,
    /// Trackers that answered in the last answered round; null = never
    /// scraped.
    #[schema(required = true)]
    pub trackers_checked: Option<u32>,
    /// Of those, trackers that reported anyone; null = never scraped.
    #[schema(required = true)]
    pub trackers_reporting: Option<u32>,
    /// The info dict was fetched and hashed to the key (§18.5). False for
    /// an unverified item (the "Unverified" badge) and for an import
    /// (`imported`). On `/search` hits only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub verified: Option<bool>,
    /// Not checked against the hash here: from another indexer's database,
    /// or a remote worker's find not yet re-verified (the "Imported"
    /// badge, in place of "Unverified"). Shown by default, like a verified
    /// torrent. On `/search` hits only, and only when true.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub imported: Option<bool>,
}

/// A hit's source: the display name, and the id `source:` takes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct HitSource {
    pub name: String,
    pub plugin: String,
}

/// How a first page was ranked (`?explain=1`, architecture §8). Field
/// names are stable. Relevance is `(phase1 + phase2.name + phase2.title)`
/// times each of `priors` (to float rounding); a prior the ranking
/// doesn't apply is null, and counts as 1. The other phase-2 features
/// aren't part of ranking yet and are null.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SearchExplain {
    /// One per hit, in the hits' order.
    pub hits: Vec<ExplainHit>,
    /// `relevance`, or the field the hits are sorted by (`discovered`,
    /// `size`, `files`, `seeders`, `leechers`, `trackers`, `seen`), when
    /// no hit has relevance parts.
    pub ranked_by: String,
    /// Whether phase 2 re-ranked the phase-1 candidates: the query has
    /// unfielded words, or the server ranks with the swarm priors.
    pub two_phase: bool,
    pub weights: ExplainWeights,
}

/// The ranking's weights, as this server runs them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ExplainWeights {
    /// Boost of a word found in the name, in phase 1 (on the combined
    /// field) and phase 2.
    pub name: f64,
    /// Boost of a word found in a file or folder name, in phase 1.
    pub path: f64,
    /// Phase-1 candidates re-ranked together.
    pub rerank_window: usize,
    /// Phase-1 score of a word matched only by its stem in the title
    /// (the plurals fallback, when `stemmed`).
    pub stem_score: f64,
    /// Phase-2 boost of a word found in the parsed title.
    pub title: f64,
}

/// One hit's score in parts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ExplainHit {
    pub id: i64,
    /// BM25 over the name and paths (`text`), fielded words and
    /// filters; null under a field sort.
    #[schema(required = true)]
    pub phase1: Option<f64>,
    /// Null under a field sort.
    #[schema(required = true)]
    pub phase2: Option<ExplainPhase2>,
    pub priors: ExplainPriors,
    /// The score the hit was ranked by, as in `hits[].score`.
    pub score: f64,
}

/// Phase 2's features (§8).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ExplainPhase2 {
    /// Exact-name bonus: not ranked yet, always null.
    #[schema(required = true)]
    pub exact_name: Option<f64>,
    /// The cap on file-only matches' contribution: not ranked yet,
    /// always null.
    #[schema(required = true)]
    pub file_cap: Option<f64>,
    /// The unfielded words' name boosts, summed (0 without phase 2).
    pub name: f64,
    /// Phrase and proximity bonus: not ranked yet, always null.
    #[schema(required = true)]
    pub phrase: Option<f64>,
    /// The unfielded words' parsed-title boosts, summed.
    pub title: f64,
}

/// The quality priors (§8), multipliers on relevance from swarm health
/// (M4): null when the ranking doesn't apply them (no swarm data served,
/// or a field sort).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ExplainPriors {
    #[schema(required = true)]
    pub freshness: Option<f64>,
    #[schema(required = true)]
    pub junk: Option<f64>,
    #[schema(required = true)]
    pub seeders: Option<f64>,
    #[schema(required = true)]
    pub swarm_consistency: Option<f64>,
    #[schema(required = true)]
    pub trackers: Option<f64>,
}

/// One colour group's share of a torrent (`docs/metrics.md` §4, §7.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CompositionShare {
    /// Bytes in the group, padding excluded.
    pub bytes: u64,
    /// Files in the group, padding excluded.
    pub files: u32,
    /// `video`, `audio`, `images`, `documents`, `archives`, `software` or
    /// `other`.
    pub group: String,
    /// Whole percent of the non-padding bytes: any non-zero share is at
    /// least 1, and only a complete one is 100.
    pub pct_bytes: u8,
    /// The same, of the non-padding files.
    pub pct_files: u8,
}

/// A `verified:` value (§18.6): `yes`, the info dict was fetched and
/// hashed to the key; `no`, an unverified item known only from claims;
/// `imported`, a stored torrent not checked against the hash here (from
/// another indexer's database, or a remote worker's find not yet
/// re-verified).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AstVerified {
    Yes,
    No,
    /// A stored torrent not checked against the hash here: from another
    /// indexer's database, or a remote worker's find not yet re-verified.
    Imported,
}

/// A network tier (§18.6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub enum AstNetwork {
    #[serde(rename = "bt")]
    Bt,
    #[serde(rename = "bt-i2p")]
    BtI2p,
    #[serde(rename = "ed2k")]
    Ed2k,
    #[serde(rename = "ipfs")]
    Ipfs,
    #[serde(rename = "usenet")]
    Usenet,
}

// The AST's schema. `Node` lives in `lodestar-search`, which knows
// nothing of OpenAPI; these mirror its serde shape for the schema only,
// and a test round-trips every kind of node through them.

/// A parsed query (§8), tagged by `op`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum AstNode {
    /// Matches everything (an empty query: browse).
    All,
    And {
        #[schema(no_recursion)]
        of: Vec<AstNode>,
    },
    Or {
        #[schema(no_recursion)]
        of: Vec<AstNode>,
    },
    Not {
        #[schema(no_recursion)]
        of: Box<AstNode>,
    },
    /// A word, tokenized when compiled.
    Word {
        field: AstTextField,
        word: String,
    },
    Phrase {
        field: AstTextField,
        text: String,
    },
    Near {
        field: AstTextField,
        words: Vec<String>,
        slop: u32,
    },
    Prefix {
        field: AstTextField,
        prefix: String,
    },
    Fuzzy {
        field: AstTextField,
        word: String,
        distance: u8,
    },
    /// Inclusive bounds; null is open.
    Range {
        field: AstNumField,
        #[schema(required = true)]
        lo: Option<u64>,
        #[schema(required = true)]
        hi: Option<u64>,
    },
    /// Inclusive bounds; null is open.
    Date {
        field: AstDateField,
        #[schema(required = true)]
        from: Option<AstWhen>,
        #[schema(required = true)]
        to: Option<AstWhen>,
    },
    /// File extensions; matches any.
    Ext {
        any: Vec<String>,
    },
    Flag {
        name: String,
        value: bool,
    },
    /// 40 lowercase hex digits.
    Hash {
        hash: String,
    },
    /// A keyword facet; matches any of the values.
    Tag {
        key: AstTagKey,
        any: Vec<String>,
    },
    /// `verified:` (§18.6); matches any of the values.
    Verified {
        any: Vec<AstVerified>,
    },
    /// `source:`, by plugin id (lowercase letters, digits, `.`, `_`,
    /// `-`; at most 32 bytes); matches any.
    Source {
        any: Vec<String>,
    },
    /// `network:` (§18.6); matches any.
    Network {
        any: Vec<AstNetwork>,
    },
    /// Torrents with at least one file matching every clause of `of`.
    File {
        #[schema(no_recursion)]
        of: Box<AstNode>,
    },
    /// A category's share of the files or bytes, inclusive percentages.
    Share {
        by: AstShareBy,
        cat: String,
        lo: u8,
        hi: u8,
    },
    /// The time of day a torrent was discovered, in minutes after
    /// midnight, inclusive; `from > to` wraps past midnight. The search's
    /// `tz` applies.
    TimeOfDay {
        from: u16,
        to: u16,
    },
    /// Torrents with this payload signature (16 lowercase hex digits),
    /// or, given an info hash (40), those with the same payload as that
    /// torrent, itself included.
    Sig {
        sig: String,
    },
    /// `/…/` or `name:/…/`: names the pattern matches anywhere, ignoring
    /// case unless it holds `(?-i)`.
    Regex {
        pattern: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AstTextField {
    Any,
    Name,
    Path,
    Title,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AstNumField {
    Size,
    Files,
    Largest,
    Piece,
    Year,
    Season,
    Episode,
    Junk,
    Seeders,
    Leechers,
    Trackers,
    Dht,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AstTagKey {
    Type,
    Res,
    Hdr,
    Codec,
    Audio,
    Lang,
    Group,
    Has,
    Resolved,
    Adult,
    /// External ids from identification answers (ENR-11).
    Imdb,
    Tmdb,
    Tvdb,
    Anidb,
    Anilist,
    Mbid,
    Olid,
    Igdb,
    Discogs,
    Steam,
    Wikidata,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AstShareBy {
    Count,
    Bytes,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AstDateField {
    Discovered,
    /// Last seen in the DHT.
    Seen,
}

/// One end of a date range: seconds before the search (`ago`), or a Unix
/// time (`at`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AstWhen {
    Ago(i64),
    At(i64),
}

#[cfg(test)]
mod tests {
    use super::*;
    use lodestar_search::parse;
    use serde_json::Value;

    /// `ALL`, `as_str` and `FromStr` all spell every mode as serde and
    /// the OpenAPI schema do, and `ALL` lists every mode the schema has.
    #[test]
    fn collapse_modes_parse_and_print_as_the_schema_spells_them() {
        let schema =
            serde_json::to_value(<CollapseMode as utoipa::PartialSchema>::schema()).unwrap();
        let listed: Vec<&str> = CollapseMode::ALL.iter().map(|m| m.as_str()).collect();
        assert_eq!(schema["enum"], serde_json::json!(listed), "{schema}");
        for m in CollapseMode::ALL {
            let wire = serde_json::to_value(m).unwrap();
            assert_eq!(wire, Value::from(m.as_str()), "{m:?}");
            assert_eq!(m.as_str().parse::<CollapseMode>().unwrap(), m);
        }
        for bad in ["", "Group", "GROUP", "title", "group "] {
            assert!(bad.parse::<CollapseMode>().is_err(), "{bad:?}");
        }
    }

    /// Every kind of node, nested.
    const QUERIES: &[&str] = &[
        "",
        "(dark | knight) -cam \"dark knight\" dark NEAR/3 knight comput* ~knigth",
        "name:dark path:sub title:\"dark knight\"",
        "size:700MB..1.5GB files:>=10 largest:<1GB piece:16MB year:2019..2021 s:2 e:>5 junk:<20",
        "discovered:<7d discovered:2026-01-01..2026-03-31",
        "ext:mkv,mp4 private:no hidden:yes",
        "38a68a3bbc7cdb158e44c404c52c7d1ea6aa2cff",
        "type:movie,tv res:4K hdr:dv codec:x265 audio:DD+ lang:fr group:NTb has:nfo resolved:files adult:scene",
        "file:(ext:flac size:>50MB) -file:sample",
        "cat:video>=80% bytes:video=10..50",
        "seeders:>=5 leechers:<10 trackers:3.. dht:>0 seen:<7d time:22:00..02:00",
        "verified:yes,no,imported source:nyaa,dht network:bt,bt-i2p,ed2k,ipfs,usenet",
        "sig:7a9f3c12dd0e44b1 sig:38a68a3bbc7cdb158e44c404c52c7d1ea6aa2cff",
        "/lantern.*(2160p|1080p)/ -name:/cam/",
    ];

    #[test]
    fn the_ast_schema_mirrors_every_node() {
        let mut ops = std::collections::BTreeSet::new();
        for q in QUERIES {
            let node = parse(q).unwrap_or_else(|e| panic!("{q}: {e:?}"));
            let json = serde_json::to_value(&node).unwrap();
            collect_ops(&json, &mut ops);
            let mirror: AstNode =
                serde_json::from_value(json.clone()).unwrap_or_else(|e| panic!("{q}: {e}\n{json}"));
            assert_eq!(serde_json::to_value(&mirror).unwrap(), json, "{q}");
            // And back into the real thing.
            let again: Node =
                serde_json::from_value(serde_json::to_value(&mirror).unwrap()).unwrap();
            assert_eq!(again, node, "{q}");
        }
        let all = [
            "all",
            "and",
            "date",
            "ext",
            "file",
            "flag",
            "fuzzy",
            "hash",
            "near",
            "network",
            "not",
            "or",
            "phrase",
            "prefix",
            "range",
            "regex",
            "share",
            "sig",
            "source",
            "tag",
            "time_of_day",
            "verified",
            "word",
        ];
        assert_eq!(ops.into_iter().collect::<Vec<_>>(), all.map(String::from));
    }

    fn collect_ops(v: &Value, ops: &mut std::collections::BTreeSet<String>) {
        match v {
            Value::Object(m) => {
                if let Some(Value::String(op)) = m.get("op") {
                    ops.insert(op.clone());
                }
                m.values().for_each(|v| collect_ops(v, ops));
            }
            Value::Array(a) => a.iter().for_each(|v| collect_ops(v, ops)),
            _ => {}
        }
    }
}
