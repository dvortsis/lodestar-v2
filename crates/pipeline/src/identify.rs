//! The general enrichment runtime (architecture §6, §18.1, §18.2, §18.7,
//! §20.9; plan `docs/plan/2026-11-05-v07-m7.md` ENR-10, Q5 and Q12;
//! `docs/decisions/2026-11-12-ENR-10.md`): what leaves the install when a
//! service such as Wikidata or TMDB is asked about an item, and what
//! becomes of the answer. ENR-1's [`adult_enrich`](crate::adult_enrich)
//! is the adult path; nothing here touches it.
//!
//! - **One gate** ([`check`], over [`eligible`]). Every lookup, user
//!   interest or background, goes through it right before the plugin is
//!   called. An item is eligible only when it's a stored torrent with
//!   verified metadata (not a partial import), the plugin's source is
//!   enabled and its consent condition holds, and its egress kill switch
//!   hasn't tripped (SRC-5). Never (Q5): a hash the floor, the core or a
//!   filter holds (tombstone, quarantine, a drop, quarantine or hide
//!   verdict now, a stored hide), a `private_source` or BEP 27 private
//!   torrent, an unverified item, or anything Adult: stored as adult,
//!   found by an always-adult source, made adult by your correction or
//!   rule, or detected as adult now. Adult goes only to ENR-1's services.
//!   Each of the plugin's requests asks the same gate again, for the same
//!   item and query, after the client's waits and just before it's handed
//!   to egress ([`crate::presend`]).
//! - **What is sent** is a [`Query`]: the title and year the release
//!   parser reads from the torrent's name alone, and its kind of work.
//!   Never the hash, the raw name, files or trackers: a [`Query`] has no
//!   field for them. A name that says nothing (ambiguous, or resolved from
//!   the files) sends nothing, and neither does an item of a kind the
//!   plugin doesn't serve.
//! - **Order** (Q12): user interest first ([`Interest::opened`], the detail
//!   drawer), then a background backfill over stored torrents, within one
//!   cap for both: at most [`PER_DAY`] lookups a UTC day. Every lookup is
//!   at least the plugin's interval apart.
//! - **Results** are emitted as claims under the plugin's own source id
//!   ([`Identification::into_claims`]: ids and a details section that
//!   always holds the match confidence). They go through the writer's
//!   filter-before-storage path (`unverified::ingest`), which judges every
//!   text with the core, stricter only, and never stores a held one. This
//!   module doesn't judge the answer itself (ENR-9b's rule), but never
//!   skips that path either.
//! - **Caches** in the plugin's `source_state`: a hit for
//!   [`HIT_TTL_SECS`], a miss for [`MISS_TTL_SECS`]. The cursor and the
//!   day's counts live there too, so a restart goes on where it stopped.
//! - **Terms** (ENR-terms, `docs/decisions/2026-11-16-ENR-terms.md`):
//!   each plugin's [`Terms`] decide whether it may walk the index in the
//!   background (otherwise opened items only), how long its claims are
//!   kept ([`sweep_expired`] drops them before the limit, and an opened
//!   item's old claim is refreshed), whether its answers may rename the
//!   record other apps are served ([`stored_title`]), and whether an
//!   answer without the service's adult marker is refused.
//! - **Off by default** (§18.7): nothing runs until a host registers a
//!   plugin, and nothing is sent until you enable it and its consent holds.
//!
//! Nothing here logs a name, a query or a hash.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lodestar_classify::{
    Classification, ContentType, Correction, ENRICHMENT_VERSION, PluginTitle, Record,
    classify_corrected, via_plugin,
};
use lodestar_filter::{Action, Engine, Facts, Handle, Item};
use lodestar_metainfo::InfoHash;
use lodestar_sources::identify::{
    HIT_TTL_SECS, Identifier, Lookup, MIN_INTERVAL_FLOOR, MISS_TTL_SECS, MediaKind, PER_DAY, Query,
    RUNTIME_PREFIX, Retention, Terms,
};
use lodestar_sources::state::MAX_VALUE;
use lodestar_sources::{
    BoxFuture, Found, Kit, Manifest, PluginError, PluginState, Policy, SourceCtx, SourcePlugin,
    StateError,
};
use lodestar_store::{Enriched, SourceId, SourceState, Store, flags};
use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::readings::Other;
use crate::source_adult::AdultSources;

/// The pipeline's strategy code for an identification, beside the DHT's,
/// verification's (201) and adult enrichment's (202).
pub const STRATEGY: u8 = 203;

/// User-interest lookups waiting at most; more are dropped and wait for
/// the background.
pub const INTEREST_QUEUE: usize = 64;

/// Stored torrents one background page reads at most.
pub const PAGE: usize = 1024;

/// After the background cursor reaches the last torrent, it starts over
/// this much later (seconds).
pub const ROUND_REST_SECS: i64 = 86_400;

/// How long the runtime waits for user interest when it has nothing else
/// to do, or nothing may be looked up, before trying again.
pub const IDLE: Duration = Duration::from_secs(60);

/// How long one lookup may take by default ([`Config::lookup_timeout`]).
pub const LOOKUP_TIMEOUT: Duration = Duration::from_secs(60);

/// The shortest [`Config::lookup_timeout`] a host can set. The runtime
/// also keeps it at least twice the plugin's own per-host interval (its
/// `Policy`, floored as its client floors it), so a lookup always has
/// time to wait for its first request's token and send it.
pub const MIN_LOOKUP_TIMEOUT: Duration = Duration::from_secs(1);

/// The longest [`Config::lookup_timeout`] a host can set: a lookup is a
/// few requests at the plugins' rate caps (AniDB's one per 2 s is the
/// slowest), so five minutes is ample, and a hung plugin holds the
/// runtime no longer.
pub const MAX_LOOKUP_TIMEOUT: Duration = Duration::from_secs(300);

/// The shortest [`Config::idle`] a host can set.
pub const MIN_IDLE: Duration = Duration::from_millis(10);

/// Times in a row the store may fail on one background item before it's
/// passed over until the next round, so one unreadable row can't stall the
/// walk.
pub const MAX_TRIES: u32 = 3;

/// Claim rows one retention sweep step deletes at most ([`sweep_expired`]).
pub const SWEEP_BATCH: usize = 256;

/// How often the runtime sweeps its plugin's expired claims while the
/// last step left none over.
pub const SWEEP_EVERY: Duration = Duration::from_secs(600);

/// A claim stamped further ahead of the retention clock than this (in
/// seconds) has no age that can be trusted, so the sweep drops it. Well
/// under the one-day drop margin, so even such a claim goes before its
/// limit.
pub const FUTURE_SLACK_SECS: i64 = 3_600;

/// The pause after a background item the gate refused, so a round over a
/// large store is a light, steady load (about 200 items a second).
const SKIP_PAUSE: Duration = Duration::from_millis(5);

/// What the gate needs from outside the store. The host implements it.
pub trait Switches: Send + Sync {
    /// The plugin's egress kill switch has tripped (SRC-5): its route is
    /// down, so nothing may be sent through it.
    fn kill_switch_tripped(&self) -> bool;
}

/// Everything the gate looks at for one item. [`eligible`] decides from
/// this alone.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Gate {
    pub kill_switch_tripped: bool,
    pub source_enabled: bool,
    /// Its consent condition holds (SRC-4).
    pub consent_met: bool,
    /// A stored torrent with verified metadata: not an unverified item,
    /// and not a partial import (`FILES_PARTIAL`).
    pub stored: bool,
    /// One of its swarm hashes is tombstoned, quarantined, or on the
    /// floor's or a dropping list.
    pub held: bool,
    /// A rule hides it (stored), or would drop, quarantine or hide it now.
    pub filtered: bool,
    /// Only private sources reported it (§18.7), or it's a private torrent
    /// (BEP 27, verified or not).
    pub private_source: bool,
    /// Adult by any reading: stored, an always-adult source, your
    /// correction or rule, or detection now.
    pub adult: bool,
    /// Its stored classification is marked to be redone: until the
    /// backfill reaches it, its type may be stale, so it waits.
    pub pending: bool,
}

/// Why an item may not be looked up.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Ineligible {
    KillSwitch,
    SourceOff,
    NoConsent,
    NotStored,
    Held,
    Filtered,
    PrivateSource,
    Adult,
    Pending,
    /// Eligible, but there's nothing to send: the name says nothing, or
    /// the item is a kind of work the plugin doesn't serve.
    NoQuery,
}

impl Ineligible {
    /// A plugin-wide condition: nothing may be looked up until it changes.
    fn plugin_wide(self) -> bool {
        matches!(
            self,
            Ineligible::KillSwitch | Ineligible::SourceOff | Ineligible::NoConsent
        )
    }
}

/// The eligibility rule (plan Q5): `Ok` only when every condition holds.
/// The plugin-wide conditions come first, then the never-rules.
pub fn eligible(g: &Gate) -> Result<(), Ineligible> {
    let checks = [
        (g.kill_switch_tripped, Ineligible::KillSwitch),
        (!g.source_enabled, Ineligible::SourceOff),
        (!g.consent_met, Ineligible::NoConsent),
        (!g.stored, Ineligible::NotStored),
        (g.held, Ineligible::Held),
        (g.filtered, Ineligible::Filtered),
        (g.private_source, Ineligible::PrivateSource),
        (g.adult, Ineligible::Adult),
        (g.pending, Ineligible::Pending),
    ];
    match checks.into_iter().find(|(fails, _)| *fails) {
        Some((_, why)) => Err(why),
        None => Ok(()),
    }
}

/// The kind of work a classification names, if a plugin could know it.
pub fn media_kind(t: ContentType) -> Option<MediaKind> {
    Some(match t {
        ContentType::Movie => MediaKind::Movie,
        ContentType::Tv => MediaKind::Tv,
        ContentType::Music => MediaKind::Music,
        ContentType::Audiobook => MediaKind::Audiobook,
        ContentType::Ebook => MediaKind::Ebook,
        ContentType::Comic => MediaKind::Comic,
        ContentType::Software => MediaKind::Software,
        ContentType::Game => MediaKind::Game,
        ContentType::Images | ContentType::Video | ContentType::Other | ContentType::Adult => {
            return None;
        }
    })
}

/// An item the gate passed: what to send, and the key the answer is
/// stored under. The key never leaves the install, and `Debug` prints
/// neither it nor the query's text.
#[derive(Clone, PartialEq, Eq)]
pub struct Candidate {
    pub id: i64,
    pub key: InfoHash,
    pub query: Query,
}

impl std::fmt::Debug for Candidate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Candidate")
            .field("id", &self.id)
            .field("query", &self.query)
            .finish_non_exhaustive()
    }
}

/// What the plugin-wide part of the gate reads, besides the store.
#[derive(Clone, Copy)]
pub struct GateCtx<'a> {
    pub manifest: &'a Manifest,
    pub source: SourceId,
    /// The kinds of work the plugin serves.
    pub kinds: &'a [MediaKind],
    pub adult: AdultSources,
    pub switches: &'a dyn Switches,
}

impl std::fmt::Debug for GateCtx<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GateCtx")
            .field("plugin", &self.manifest.id)
            .field("source", &self.source)
            .field("kinds", &self.kinds)
            .field("adult", &self.adult)
            .finish_non_exhaustive()
    }
}

/// The gate, for torrent `id`: every fact [`eligible`] needs, read now,
/// then the query. Every lookup goes through it. The plugin-wide
/// conditions are read first; while one fails, nothing is read about the
/// item.
///
/// [`check_with`] for a plugin that declares no credentials.
pub fn check(
    store: &mut Store,
    engine: &Engine,
    ctx: GateCtx<'_>,
    id: i64,
    now: i64,
) -> Result<Result<Candidate, Ineligible>, lodestar_store::Error> {
    check_with(store, engine, ctx, &[], id, now)
}

/// [`check`] for a plugin declaring `credentials` (its
/// `Policy::credentials`): its consent condition is judged against them
/// ([`lodestar_sources::consent::need_with`]), as `Control` judges it, so
/// the two never disagree about an Account plugin (X-consent-gate-lift r2).
pub fn check_with(
    store: &mut Store,
    engine: &Engine,
    ctx: GateCtx<'_>,
    credentials: &[lodestar_sources::consent::CredentialSpec],
    id: i64,
    now: i64,
) -> Result<Result<Candidate, Ineligible>, lodestar_store::Error> {
    let mut g = Gate {
        kill_switch_tripped: ctx.switches.kill_switch_tripped(),
        ..Gate::default()
    };
    if !g.kill_switch_tripped {
        g.source_enabled = store
            .sources()?
            .iter()
            .any(|s| s.id == ctx.source && s.state == SourceState::Enabled);
        g.consent_met = crate::adult_enrich::consent_met(store, ctx.manifest, credentials)?;
    }
    let plugin_wide = Gate { stored: true, ..g };
    if let Err(why) = eligible(&plugin_wide) {
        return Ok(Err(why));
    }
    // An unverified item's id isn't a torrent's: not stored.
    let (Some(row), Some(hashes)) = (store.torrent_any(id)?, store.torrent_swarm_hashes(id)?)
    else {
        return Ok(Err(Ineligible::NotStored));
    };
    // A partial import's file list came from another indexer's database,
    // not from metadata that hashed to the key: not verified.
    g.stored = row.flags & flags::FILES_PARTIAL == 0;
    g.private_source = row.flags & flags::PRIVACY != 0;
    g.held =
        store.held_among(&hashes)?.into_iter().any(|h| h) || engine.blocked_hash(&hashes).is_some();
    g.filtered = row.flags & (flags::HIDDEN | flags::UNSERVED) != 0;
    let own = own_correction(store, &row, ctx.adult, id)?;
    // An always-adult source's find is adult whatever your correction says.
    let source_adult = ctx.adult.any(row.sources);
    let stored_type = store.content_type(id)?;
    g.adult =
        stored_type == Some(ContentType::Adult.code()) || own.adult == Some(true) || source_adult;
    g.pending = store
        .enrichment(id)?
        .is_none_or(|e| e.version != ENRICHMENT_VERSION);
    // Cheap reasons first: what follows is only for an item that could
    // otherwise go.
    if let Err(why) = eligible(&g) {
        return Ok(Err(why));
    }
    let Some(now_read) = read_now(store, engine, &row, &hashes, own, source_adult, id, now)? else {
        return Ok(Err(Ineligible::NotStored));
    };
    g.filtered |= now_read.filtered;
    g.adult |= now_read.adult;
    if let Err(why) = eligible(&g) {
        return Ok(Err(why));
    }
    let Some(kind) = media_kind(now_read.content_type).filter(|k| ctx.kinds.contains(k)) else {
        return Ok(Err(Ineligible::NoQuery));
    };
    // The torrent's name alone, never with its files: with no files, the
    // parse can't take a title from a file or folder name (Q5: never the
    // files). A name that says nothing useful sends nothing.
    let named = classify_corrected(&row.name, &[], Correction::default());
    if named.title.ambiguous || named.title.resolved.is_some() {
        return Ok(Err(Ineligible::NoQuery));
    }
    let release = &named.title.release;
    let year = release.year.map(|y| y.first);
    Ok(Query::new(&release.title, year, kind)
        .map(|query| Candidate {
            id,
            key: row.info_hash,
            query,
        })
        .ok_or(Ineligible::NoQuery))
}

/// Your correction of torrent `id`, with an always-adult source among
/// its finders making it Is adult unless you said Not adult.
fn own_correction(
    store: &Store,
    row: &lodestar_store::TorrentRow,
    adult: AdultSources,
    id: i64,
) -> Result<Correction, lodestar_store::Error> {
    let own = store
        .correction(id)?
        .map(crate::enrich::correction)
        .unwrap_or_default();
    Ok(crate::source_adult::correction(own, row.sources, adult))
}

/// How a stored torrent reads at the check, from its files and the filter
/// as it is, judged as adult too when an always-adult source found it
/// (`source_adult`).
struct ReadNow {
    content_type: ContentType,
    /// A rule would drop, quarantine or hide it now.
    filtered: bool,
    /// Detected as adult now, or an Is adult rule makes it so.
    adult: bool,
}

#[allow(clippy::too_many_arguments)]
fn read_now(
    store: &mut Store,
    engine: &Engine,
    row: &lodestar_store::TorrentRow,
    hashes: &[[u8; 20]],
    own: Correction,
    source_adult: bool,
    id: i64,
    now: i64,
) -> Result<Option<ReadNow>, lodestar_store::Error> {
    let Some(tree) = crate::enrich::stored_files(store, id)? else {
        return Ok(None);
    };
    let files = crate::enrich::file_infos(
        &tree.files,
        tree.encoding,
        lodestar_store::hold_sig::layout(row.piece_len, row.flags),
    );
    let class = classify_corrected(&row.name, &files, own);
    let facts = Facts {
        class: &class,
        size: row.size,
        piece_len: row.piece_len,
        flags: row.flags,
        discovered_at: row.discovered_at,
        now,
    };
    let item = Item {
        hashes,
        name: &row.name,
        files: &files,
        content_type: class.content_type,
    };
    // As it would be judged now: a rule changed since it was stored can't
    // be outrun, and an Is adult rule makes it adult.
    let legacy = store.legacy_encoding(id, tree.encoding)?;
    let other = Other::of(&row.name, &files, legacy);
    let (verdict, fix) =
        crate::source_adult::judge_maybe(engine, &item, &facts, source_adult, now, &other);
    Ok(Some(ReadNow {
        content_type: class.content_type,
        filtered: verdict
            .decision
            .as_ref()
            .is_some_and(|d| matches!(d.action, Action::Drop | Action::Quarantine | Action::Hide)),
        adult: class.content_type == ContentType::Adult || fix == Some(true) || source_adult,
    }))
}

/// Whether stored torrent `id` is Adult now by any reading the gate uses:
/// stored as adult, an always-adult source, your correction or rule, or
/// detection now. The writer asks it before it stores an identification
/// ([`crate::unverified::ingest`]), so an item that became Adult after its
/// lookup keeps no answer from a general service (Q5). An item that's no
/// longer stored reads as adult (fail closed).
pub fn adult_now(
    store: &mut Store,
    engine: &Engine,
    adult: AdultSources,
    id: i64,
    now: i64,
) -> Result<bool, lodestar_store::Error> {
    let (Some(row), Some(hashes)) = (store.torrent_any(id)?, store.torrent_swarm_hashes(id)?)
    else {
        return Ok(true);
    };
    let own = own_correction(store, &row, adult, id)?;
    // An always-adult source's find, whatever your correction says.
    if store.content_type(id)? == Some(ContentType::Adult.code())
        || own.adult == Some(true)
        || adult.any(row.sources)
    {
        return Ok(true);
    }
    Ok(read_now(store, engine, &row, &hashes, own, false, id, now)?.is_none_or(|r| r.adult))
}

/// The runtime's limits.
#[derive(Debug, Clone, Copy)]
pub struct Config {
    /// Lookups a UTC day, opened and background together (Q12); never
    /// above [`PER_DAY`].
    pub per_day: u32,
    /// The least time between two lookups; never below the plugin's own
    /// interval.
    pub interval: Duration,
    /// Stored torrents one background page reads.
    pub page: usize,
    /// The rest after a full background round, in seconds.
    pub rest_secs: i64,
    /// Run the background backfill. Off: opened items only. Always off for
    /// a plugin whose [`Terms`] don't allow a background walk.
    pub background: bool,
    /// The wait before trying again when there's nothing to do, or nothing
    /// may be looked up.
    pub idle: Duration,
    /// The longest one lookup may take; past it, the lookup counts as
    /// failed (already charged to the day's count) and the runtime goes on,
    /// so a plugin that never answers can't stall it.
    pub lookup_timeout: Duration,
    /// The clock, in Unix seconds (the day's count, the cache, the round's
    /// rest). Tests pin it.
    pub clock: fn() -> i64,
    /// How often the retention sweep runs; never longer than
    /// [`SWEEP_EVERY`]. Tests shorten it.
    pub sweep_every: Duration,
}

impl Default for Config {
    fn default() -> Config {
        Config {
            per_day: PER_DAY,
            interval: Duration::ZERO,
            page: PAGE,
            rest_secs: ROUND_REST_SECS,
            background: true,
            idle: IDLE,
            lookup_timeout: LOOKUP_TIMEOUT,
            clock: crate::unix_now,
            sweep_every: SWEEP_EVERY,
        }
    }
}

/// Counters for metrics and the status page.
#[derive(Debug, Default)]
pub struct IdentifyStats {
    /// Items handed to the plugin.
    pub looked_up: AtomicU64,
    pub matched: AtomicU64,
    pub missed: AtomicU64,
    /// Lookups that failed (the plugin's error).
    pub failed: AtomicU64,
    /// Answers refused for the service's adult marker: marked adult, or
    /// unmarked while its terms require the marker. Counted as misses too.
    pub refused_adult: AtomicU64,
    /// An opened item's old claim was dropped: the refresh didn't match.
    pub refresh_dropped: AtomicU64,
    /// Claims the retention sweep dropped.
    pub expired: AtomicU64,
    /// Sweeps that found the wall clock behind the retention mark by more
    /// than [`FUTURE_SLACK_SECS`]: the clock stepped back, or once ran
    /// ahead. Until real time catches up, the plugin's claims read as old
    /// and are dropped (fail closed); the status page shows it.
    pub clock_ahead: AtomicU64,
    /// Runs where the terms record or the retention mark couldn't be
    /// written ([`record_terms`]). Readers then take the strictest terms.
    pub unrecorded: AtomicU64,
    /// Items the gate refused.
    pub ineligible: AtomicU64,
    /// Lookups whose request the gate refused just before it went
    /// ([`crate::presend`]): nothing was sent, and the answer is dropped.
    pub withheld: AtomicU64,
    /// Items passed over because a fresh hit or miss is cached.
    pub cached: AtomicU64,
    /// Items the runtime finished with, whatever the outcome.
    pub done: AtomicU64,
    /// Turns where nothing could go: a plugin-wide condition, the day's
    /// count spent, the plugin's host held, or the store couldn't answer.
    /// The item waits (or, if opened while a condition failed, is
    /// dropped); it isn't done.
    pub deferred: AtomicU64,
    /// Turns where the plugin's host was held (blocked by the source, or
    /// backing off): nothing was sent or counted, and the item waited.
    pub held: AtomicU64,
    /// Background items passed over because the store failed on them
    /// [`MAX_TRIES`] times in a row, or the gate panicked: tried again next
    /// round.
    pub unreadable: AtomicU64,
}

fn bump(c: &AtomicU64) {
    c.fetch_add(1, Ordering::Relaxed);
}

/// Where the detail drawer reports an opened item. Cheap to clone.
#[derive(Debug, Clone)]
pub struct Interest(mpsc::Sender<i64>);

impl Interest {
    /// Asks for torrent `id` to be looked up next. False when the queue is
    /// full or the runtime has gone; the item waits for the background.
    pub fn opened(&self, id: i64) -> bool {
        self.0.try_send(id).is_ok()
    }
}

/// [`IdentifySource::new`] refused a plugin: its manifest isn't an
/// enrichment source, or says it's always adult.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NotAdmitted;

/// A manifest whose source may run here: an enrichment source that isn't
/// always adult (its answers aren't finds, so an adult mask on it would
/// never apply, and Adult never goes through this path).
pub fn admitted(m: &Manifest) -> bool {
    m.is(lodestar_sources::Kind::Enrichment) && !m.always_adult
}

/// A general enrichment plugin, run as a source of its own: the pipeline
/// registers, enables and stops it like any other, gives it its kit (the
/// client behind its egress and kill switch, and its `source_state`) and
/// its emitter, under its own source id.
pub struct IdentifySource {
    plugin: Arc<dyn Identifier>,
    store: Arc<Mutex<Store>>,
    filter: Arc<Handle>,
    adult: AdultSources,
    switches: Arc<dyn Switches>,
    interest: tokio::sync::Mutex<mpsc::Receiver<i64>>,
    config: Config,
    stats: Arc<IdentifyStats>,
    /// The writer's backfill flag ([`IdentifySource::with_reenrich`]).
    reenrich: Option<Arc<AtomicBool>>,
}

impl std::fmt::Debug for IdentifySource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IdentifySource")
            .field("plugin", &self.plugin.manifest().id)
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl IdentifySource {
    /// `store` is a connection of the runtime's own (it only reads, apart
    /// from its `source_state`); `filter` is the live filter; `adult` the
    /// registered always-adult sources.
    pub fn new(
        plugin: Arc<dyn Identifier>,
        store: Arc<Mutex<Store>>,
        filter: Arc<Handle>,
        adult: AdultSources,
        switches: Arc<dyn Switches>,
        config: Config,
    ) -> Result<(IdentifySource, Interest), NotAdmitted> {
        if !admitted(plugin.manifest()) {
            return Err(NotAdmitted);
        }
        let (tx, rx) = mpsc::channel(INTEREST_QUEUE);
        let host_interval = plugin
            .policy()
            .limits(&lodestar_sources::UserLimits::default())
            .floored()
            .per_host
            .interval;
        let min_timeout = MIN_LOOKUP_TIMEOUT
            .max(host_interval.saturating_mul(2))
            .min(MAX_LOOKUP_TIMEOUT);
        let interval = config
            .interval
            .max(plugin.min_interval())
            .max(MIN_INTERVAL_FLOOR);
        // Only a service whose terms clearly allow bulk use is walked in
        // the background; every other gets opened items only.
        let background = config.background && plugin.terms().background_walk;
        let source = IdentifySource {
            plugin,
            store,
            filter,
            adult,
            switches,
            interest: tokio::sync::Mutex::new(rx),
            config: Config {
                // Never above the runner's cap, whatever the host sets.
                per_day: config.per_day.min(PER_DAY),
                interval,
                // No busy loop, whatever the host sets.
                idle: config.idle.max(MIN_IDLE),
                // Never longer than the terms' margin allows (ENR-terms).
                sweep_every: config.sweep_every.clamp(MIN_IDLE, SWEEP_EVERY),
                // Never so short that a lookup can't get its host's token,
                // never so long that a hung plugin stalls the runtime.
                lookup_timeout: config.lookup_timeout.clamp(min_timeout, MAX_LOOKUP_TIMEOUT),
                background,
                ..config
            },
            stats: Arc::default(),
            reenrich: None,
        };
        Ok((source, Interest(tx)))
    }

    /// Raises `flag`, the writer's backfill flag (the host passes
    /// `PipelineConfig::reenrich`, as the writer's other jobs get it), when
    /// the runtime marks torrents to be derived again: recording the
    /// plugin's terms ([`record_terms`]), a refresh that no longer matches,
    /// or the retention sweep. A title they no longer allow leaves the
    /// record at once. Without it, the marks wait for the writer's next
    /// backfill pass.
    pub fn with_reenrich(mut self, flag: Arc<AtomicBool>) -> IdentifySource {
        self.reenrich = Some(flag);
        self
    }

    /// Starts the writer's backfill pass ([`IdentifySource::with_reenrich`]):
    /// this runtime marked torrents to be derived again, by a terms
    /// change, a refresh's drop or the retention sweep.
    fn rearm(&self) {
        if let Some(flag) = &self.reenrich {
            flag.store(true, Ordering::Release);
        }
    }

    pub fn stats(&self) -> Arc<IdentifyStats> {
        self.stats.clone()
    }

    /// The pacing the runtime uses, after the plugin's own interval and
    /// the floor.
    pub fn config(&self) -> Config {
        self.config
    }

    async fn run_inner(&self, mut ctx: SourceCtx) -> Result<(), PluginError> {
        // One run at a time holds the interest queue.
        let mut interest = self.interest.lock().await;
        // Items opened before this run started (at most INTEREST_QUEUE) are
        // kept and tried first. Each still passes the whole gate when it's
        // tried, so nothing goes that isn't eligible then.
        let state = ctx.kit.state.clone();
        // The plugin gets the same client, and its state without the
        // runtime's keys.
        let kit = Kit {
            state: Arc::new(Guarded(state.clone())),
            http: ctx.kit.http.clone(),
            parses: ctx.kit.parses.clone(),
        };
        // The backfill's `stored_title` has no list of the plugins: it reads
        // the terms here, where the plugin can't write. Best effort: a
        // reader that finds none takes the strictest.
        let terms = *self.plugin.terms();
        let recorded = {
            let store = self.store.clone();
            let (source, now) = (ctx.source, (self.config.clock)());
            tokio::task::spawn_blocking(move || {
                let mut store = store.lock().unwrap_or_else(|e| e.into_inner());
                record_terms(&mut store, source, &terms, now)
            })
            .await
        };
        match recorded {
            Ok(Ok(marked)) => {
                if marked {
                    self.rearm();
                }
            }
            _ => bump(&self.stats.unrecorded),
        }
        let mut background = Background::load(&*state).await;
        let mut last: Option<Instant> = None;
        // The retention clock: the latest time the sweep used, and when on
        // the monotonic clock, so a wall clock stepping back never holds a
        // claim longer.
        let mut retention: Option<(i64, Instant)> = None;
        let mut sweep_at = Instant::now();
        // An opened item that arrived while the runtime waited.
        let mut waiting: Option<i64> = None;
        // The background item the store last failed on, and how often.
        let mut stuck: (i64, u32) = (0, 0);
        loop {
            if ctx.shutdown.is_requested() {
                return Ok(());
            }
            if Instant::now() >= sweep_at {
                let rnow = retention_now((self.config.clock)(), retention);
                let store = self.store.clone();
                let (source, keep) = (ctx.source, terms.retention);
                let swept = tokio::task::spawn_blocking(move || {
                    let mut store = store.lock().unwrap_or_else(|e| e.into_inner());
                    sweep_expired(&mut store, source, &keep, rnow)
                })
                .await;
                // A full step leaves more: the next turn sweeps again. An
                // error waits the interval and tries again.
                sweep_at = Instant::now() + self.config.sweep_every;
                if let Ok(Ok(swept)) = swept {
                    retention = Some((swept.now, Instant::now()));
                    // `rnow` already carries the mark: compare with the wall.
                    if swept.now > (self.config.clock)().saturating_add(FUTURE_SLACK_SECS) {
                        bump(&self.stats.clock_ahead);
                    }
                    let n = swept.dropped.len();
                    self.stats.expired.fetch_add(n as u64, Ordering::Relaxed);
                    // Each expired row marked its torrent: their titles go now.
                    if n > 0 {
                        self.rearm();
                    }
                    if n >= SWEEP_BATCH {
                        sweep_at = Instant::now();
                    }
                }
            }
            if let Some(at) = last {
                tokio::select! {
                    biased;
                    _ = ctx.shutdown.requested() => return Ok(()),
                    _ = tokio::time::sleep_until(at + self.config.interval) => {}
                }
            }
            // After the sweep, so the first item already has the mark.
            let rnow = retention_now((self.config.clock)(), retention);
            let now = (self.config.clock)();
            let next = waiting
                .take()
                .map(Ok)
                .unwrap_or_else(|| interest.try_recv());
            let (id, user) = match next {
                Ok(id) => (id, true),
                Err(_) => match self.next_background(&*state, &mut background, now).await {
                    Some(id) => (id, false),
                    None => tokio::select! {
                        biased;
                        _ = ctx.shutdown.requested() => return Ok(()),
                        Some(id) = interest.recv() => (id, true),
                        _ = tokio::time::sleep(self.config.idle) => continue,
                    },
                },
            };
            let step = self.one(&mut ctx, &kit, &*state, id, rnow).await;
            let asked = matches!(step, Step::Asked);
            match step {
                Step::Asked => last = Some(Instant::now()),
                Step::Skipped if !user => tokio::select! {
                    biased;
                    _ = ctx.shutdown.requested() => return Ok(()),
                    _ = tokio::time::sleep(SKIP_PAUSE) => {}
                },
                Step::Skipped => {}
                // The store failed on a background item too often in a row:
                // passed over until the next round.
                Step::Unreadable if !user && stuck.0 == id && stuck.1 + 1 >= MAX_TRIES => {
                    stuck = (0, 0);
                    bump(&self.stats.unreadable);
                }
                step @ (Step::Wait | Step::Spent | Step::Held(_) | Step::Unreadable) => {
                    if matches!(step, Step::Unreadable) && !user {
                        stuck = if stuck.0 == id {
                            (id, stuck.1 + 1)
                        } else {
                            (id, 1)
                        };
                    }
                    // Nothing can go now. A background item goes back to
                    // the front of the queue, never past the cursor. An
                    // opened item waits first in line only for the day's
                    // count, and is checked against every condition again
                    // when it's tried; one opened while a plugin-wide
                    // condition fails, or while the store can't answer, is
                    // dropped, never sent later.
                    // A held host keeps an opened item too: nothing about
                    // the item stopped it, only the host's wait (SRC-03).
                    if !user {
                        background.queue.push_front(id);
                    } else if matches!(step, Step::Spent | Step::Held(_)) {
                        waiting = Some(id);
                    }
                    bump(&self.stats.deferred);
                    // A held host is waited out to the end of its hold:
                    // asked sooner, it would only be held again. Never past
                    // the next retention sweep, which runs whether or not
                    // anything may be looked up (ENR-terms).
                    let wait = match step {
                        Step::Held(until) => until
                            .min(sweep_at)
                            .saturating_duration_since(Instant::now())
                            .max(MIN_IDLE),
                        _ => self.config.idle,
                    };
                    tokio::select! {
                        biased;
                        _ = ctx.shutdown.requested() => return Ok(()),
                        Some(id) = interest.recv(), if waiting.is_none() => waiting = Some(id),
                        _ = tokio::time::sleep(wait) => {}
                    }
                    continue;
                }
                Step::Shutdown => return Ok(()),
            }
            if !user {
                background.done(&*state, id, asked).await;
            }
            bump(&self.stats.done);
        }
    }

    /// The next background id to try, reading the next page when the
    /// queue is empty. `None` while there's none: the background is off,
    /// the day's count is spent, the round is resting, or the store can't
    /// be read.
    async fn next_background(
        &self,
        state: &dyn PluginState,
        bg: &mut Background,
        now: i64,
    ) -> Option<i64> {
        if let Some(id) = bg.queue.pop_front() {
            return Some(id);
        }
        if !self.config.background || now < bg.resume_at {
            return None;
        }
        if Budget::load(state, now)
            .await
            .is_none_or(|b| b.left(now, self.config.per_day) == 0)
        {
            return None;
        }
        let store = self.store.clone();
        let (after, page) = (bg.after, self.config.page.clamp(1, PAGE));
        let read = tokio::task::spawn_blocking(move || {
            let store = store.lock().unwrap_or_else(|e| e.into_inner());
            store.ids_after(after, page)
        })
        .await;
        let Ok(Ok(ids)) = read else {
            return None;
        };
        match ids.last() {
            Some(&last) => bg.after = last,
            None => {
                bg.after = 0;
                bg.resume_at = now.saturating_add(self.config.rest_secs);
                bg.save(state, 0).await;
            }
        }
        bg.queue.extend(ids);
        bg.queue.pop_front()
    }

    /// The gate for this runtime's plugin, as a call that owns what it
    /// reads: [`check_with`] for torrent `id` at `now`, read then.
    fn gate(
        &self,
        source: SourceId,
    ) -> impl Fn(i64, i64) -> BoxFuture<'static, Gated> + Send + Sync + 'static {
        let store = self.store.clone();
        let filter = self.filter.clone();
        let plugin = self.plugin.clone();
        let switches = self.switches.clone();
        let adult = self.adult;
        move |id, now| {
            let (store, plugin, switches) = (store.clone(), plugin.clone(), switches.clone());
            // The filter as it is now: a rule changed since the last check
            // can't be outrun.
            let engine = filter.current();
            Box::pin(async move {
                tokio::task::spawn_blocking(move || {
                    let mut store = store.lock().unwrap_or_else(|e| e.into_inner());
                    let ctx = GateCtx {
                        manifest: plugin.manifest(),
                        source,
                        kinds: plugin.kinds(),
                        adult,
                        switches: &*switches,
                    };
                    let credentials = plugin.policy().credentials;
                    check_with(&mut store, &engine, ctx, credentials, id, now)
                })
                .await
            })
        }
    }

    /// One item: the cache, the gate, the day's count, then the plugin.
    /// Every request the plugin makes asks the gate again just before it
    /// goes ([`crate::presend`]).
    /// `rnow` is the retention clock, which never steps back.
    async fn one(
        &self,
        ctx: &mut SourceCtx,
        kit: &Kit,
        state: &dyn PluginState,
        id: i64,
        rnow: i64,
    ) -> Step {
        let now = (self.config.clock)();
        let terms = *self.plugin.terms();
        // The plugin's own claim on the item is read only when it can change
        // the outcome: a cache hit (a stale claim is asked again) and a miss
        // (an old claim goes).
        let stored_at = |this: &Self, source: SourceId| {
            let store = this.store.clone();
            async move {
                tokio::task::spawn_blocking(move || {
                    let store = store.lock().unwrap_or_else(|e| e.into_inner());
                    store.claims_stored_at(id, source)
                })
                .await
                .ok()
                .and_then(Result::ok)
            }
        };
        if Cache::fresh(state, id, now).await {
            let Some(at) = stored_at(self, ctx.source).await else {
                bump(&self.stats.unreadable);
                return Step::Unreadable;
            };
            if !at.is_some_and(|at| needs_refresh(&terms.retention, at, rnow)) {
                bump(&self.stats.cached);
                return Step::Skipped;
            }
        }
        let gate: crate::presend::Gate<Candidate, Ineligible> = Arc::new(self.gate(ctx.source));
        let candidate = gate(id, now).await;
        let candidate = match candidate {
            Ok(Ok(Ok(c))) => c,
            Ok(Ok(Err(why))) => {
                bump(&self.stats.ineligible);
                return step_for(why);
            }
            // The store couldn't say: never asked, and tried again later.
            Ok(Err(_)) => {
                bump(&self.stats.ineligible);
                return Step::Unreadable;
            }
            // The gate panicked on this item: never asked, and passed over.
            Err(_) => {
                bump(&self.stats.ineligible);
                bump(&self.stats.unreadable);
                return Step::Skipped;
            }
        };
        // A held host would send nothing, or keep the lookup waiting in
        // its client until it timed out: the item and the day's count wait
        // for it (SRC-03). After the gate, so an item opened while a
        // plugin-wide condition fails is dropped, never kept for the hold.
        let manifest = self.plugin.manifest();
        if let Some(until) = crate::presend::held_until(kit, manifest, Instant::now()) {
            bump(&self.stats.held);
            return Step::Held(until);
        }
        // One cap for both (Q12, stricter than "after user interest"): an
        // opened item jumps the queue, within the same day's count.
        if !Budget::take(state, now, self.config.per_day).await {
            return Step::Spent;
        }
        bump(&self.stats.looked_up);
        // Asked again before each request, for the same item and the same
        // query: anything else (a refusal, an error, a changed query) sends
        // nothing, and the reason decides what the runtime does next.
        // Fail closed on a store error or a panic, as a plugin-wide
        // reason, so the runtime waits before trying again.
        let (gated, outcome) = crate::presend::for_item(
            kit,
            gate,
            id,
            candidate.clone(),
            self.config.clock,
            Ineligible::NoQuery,
            Ineligible::KillSwitch,
        );
        let lookup = tokio::select! {
            biased;
            _ = ctx.shutdown.requested() => return Step::Shutdown,
            r = tokio::time::timeout(self.config.lookup_timeout, self.plugin.lookup(&gated, &candidate.query)) => r,
        };
        // A request the gate refused: whatever the plugin made of it, the
        // answer is dropped, nothing is cached and the host isn't charged.
        if let Some((why, sent)) = outcome.refused() {
            bump(&self.stats.withheld);
            // A request of the lookup went before the refusal: the host was
            // asked, so the next lookup waits the interval.
            if sent {
                return Step::Asked;
            }
            // Nothing went: the count goes back.
            Budget::give_back(state, now).await;
            return why.map_or(Step::Wait, step_for);
        }
        // A lookup that took too long failed: dropped, as on shutdown.
        let Ok(lookup) = lookup else {
            // The client never saw an answer, so it recorded nothing: the
            // plugin's hosts are charged a failure here, and a slow host
            // backs off as any failing one does (rv-750 N7).
            timed_out(kit, self.plugin.manifest());
            bump(&self.stats.failed);
            // Nothing went (it waited in the client, or the plugin hung):
            // the count goes back. The item is passed over as before, so a
            // lookup that hangs on it can't hold up the rest; a host the
            // timeout set backing off holds the next item instead.
            if !outcome.sent() {
                Budget::give_back(state, now).await;
            }
            return Step::Asked;
        };
        // An answer its terms refuse for the adult marker is a miss.
        let lookup = match lookup {
            Ok(Lookup::Match(answer)) if !terms.accepts(answer.adult) => {
                bump(&self.stats.refused_adult);
                Ok(Lookup::NoMatch)
            }
            other => other,
        };
        match lookup {
            Ok(Lookup::Match(answer)) => {
                let found = Found::key(candidate.key, STRATEGY).with_claims(answer.into_claims());
                tokio::select! {
                    biased;
                    _ = ctx.shutdown.requested() => return Step::Shutdown,
                    sent = ctx.emitter.emit(found) => if sent.is_err() { return Step::Shutdown },
                }
                bump(&self.stats.matched);
                Cache::remember(state, id, now.saturating_add(HIT_TTL_SECS), now).await;
            }
            Ok(Lookup::NoMatch) => {
                bump(&self.stats.missed);
                // The service no longer stands behind the old answer: it
                // goes, so nothing is kept that a fresh lookup wouldn't give.
                if !matches!(stored_at(self, ctx.source).await, Some(None)) {
                    let store = self.store.clone();
                    let source = ctx.source;
                    let dropped = tokio::task::spawn_blocking(move || {
                        let mut store = store.lock().unwrap_or_else(|e| e.into_inner());
                        store.drop_claims(id, source)
                    })
                    .await;
                    if matches!(dropped, Ok(Ok(true))) {
                        bump(&self.stats.refresh_dropped);
                        // The drop marked the torrent: its title goes now.
                        self.rearm();
                    }
                }
                Cache::remember(state, id, now.saturating_add(MISS_TTL_SECS), now).await;
            }
            Err(_) => {
                bump(&self.stats.failed);
                if !outcome.sent() {
                    return self.sent_nothing(kit, state, now).await;
                }
            }
        }
        Step::Asked
    }

    /// A lookup failed before any of its requests went: its count goes
    /// back. Its host held now (the lookup met a block in the client, or a
    /// plugin's own hold), the item waits for it, as it would have before
    /// the lookup. Otherwise it's passed over, paced as a lookup: an error
    /// the plugin meets before sending is the item's own, and repeats.
    async fn sent_nothing(&self, kit: &Kit, state: &dyn PluginState, now: i64) -> Step {
        Budget::give_back(state, now).await;
        let manifest = self.plugin.manifest();
        match crate::presend::held_until(kit, manifest, Instant::now()) {
            Some(until) => {
                bump(&self.stats.held);
                Step::Held(until)
            }
            None => Step::Asked,
        }
    }
}

/// Records a timed-out lookup as a failure on each of the plugin's hosts
/// (its manifest's endpoints) in its client's limiter, so a slow host
/// backs off.
///
/// **Only a host that's ready.** A lookup that started while its host was
/// backing off or blocked spent the time waiting in the client's gate and
/// sent nothing; charging that host again would push its back-off out
/// with every lookup, and no request would ever reach it to clear it.
fn timed_out(kit: &Kit, manifest: &Manifest) {
    let now = Instant::now();
    let failed = Err(lodestar_sources::HttpError::Transport(
        "the lookup timed out".into(),
    ));
    for e in manifest.endpoints {
        let url = format!("{}://{}", e.protocol, e.host);
        if let Some(host) = lodestar_sources::http::host_key(&url) {
            let limiter = kit.http.limiter();
            if limiter.state(&host, now) == lodestar_sources::HostState::Ready {
                limiter.record(&host, &failed, now);
            }
        }
    }
}

/// What the runtime does after the gate refused for `why`.
fn step_for(why: Ineligible) -> Step {
    if why.plugin_wide() {
        Step::Wait
    } else {
        Step::Skipped
    }
}

/// [`check_with`]'s answer, as the gate's call hands it back.
type Gated =
    Result<Result<Result<Candidate, Ineligible>, lodestar_store::Error>, tokio::task::JoinError>;

enum Step {
    /// The plugin was called: the next lookup waits the interval.
    Asked,
    /// This item isn't looked up.
    Skipped,
    /// Nothing may be looked up now (a plugin-wide condition, or the store
    /// can't answer): wait. An opened item is dropped.
    Wait,
    /// The day's count is spent, or can't be written (fail closed): wait,
    /// keeping the item's place, an opened one included.
    Spent,
    /// The plugin's host is held until then (blocked by the source, or
    /// backing off): nothing was sent or counted. Wait for it, keeping the
    /// item's place, an opened one included (SRC-03).
    Held(Instant),
    /// The store failed on this item: wait as for [`Step::Wait`], and pass
    /// a background item over after [`MAX_TRIES`] in a row.
    Unreadable,
    Shutdown,
}

impl SourcePlugin for IdentifySource {
    fn manifest(&self) -> &Manifest {
        self.plugin.manifest()
    }

    fn policy(&self) -> &Policy {
        self.plugin.policy()
    }

    fn run(&self, ctx: SourceCtx) -> BoxFuture<'_, Result<(), PluginError>> {
        Box::pin(self.run_inner(ctx))
    }
}

/// The plugin's view of its `source_state`: everything but the runtime's
/// own keys under [`RUNTIME_PREFIX`], which it can neither read nor
/// write, so a plugin can't reset the counts or caches.
#[derive(Debug)]
struct Guarded(Arc<dyn PluginState>);

impl Guarded {
    fn refuse(key: &str) -> Result<(), StateError> {
        if key.starts_with(RUNTIME_PREFIX) {
            Err(StateError::BadKey)
        } else {
            Ok(())
        }
    }
}

impl PluginState for Guarded {
    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<Vec<u8>>, StateError>> {
        Box::pin(async move {
            Guarded::refuse(key)?;
            self.0.get(key).await
        })
    }

    fn set<'a>(&'a self, key: &'a str, value: Vec<u8>) -> BoxFuture<'a, Result<(), StateError>> {
        Box::pin(async move {
            Guarded::refuse(key)?;
            self.0.set(key, value).await
        })
    }

    fn remove<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<(), StateError>> {
        Box::pin(async move {
            Guarded::refuse(key)?;
            self.0.remove(key).await
        })
    }

    fn compare_and_set<'a>(
        &'a self,
        key: &'a str,
        expected: Option<&'a [u8]>,
        new: Option<Vec<u8>>,
    ) -> BoxFuture<'a, Result<bool, StateError>> {
        Box::pin(async move {
            Guarded::refuse(key)?;
            self.0.compare_and_set(key, expected, new).await
        })
    }
}

/// The key of the background cursor in the plugin's `source_state`.
pub const CURSOR_KEY: &str = "enr10/cursor";
/// The key of the day's counts.
pub const BUDGET_KEY: &str = "enr10/budget";
/// The key of the plugin's [`Terms::record`], for readers without the
/// plugin ([`stored_title`]).
pub const TERMS_KEY: &str = "enr10/terms";
/// The key of the retention clock's high-water mark ([`sweep_expired`]).
pub const CLOCK_KEY: &str = "enr10/clock";

/// The retention clock: the wall clock `now`, but never behind the last
/// time the sweep used plus the monotonic time since.
fn retention_now(now: i64, last: Option<(i64, Instant)>) -> i64 {
    match last {
        Some((at, when)) => {
            let since = i64::try_from(when.elapsed().as_secs()).unwrap_or(i64::MAX);
            now.max(at.saturating_add(since))
        }
        None => now,
    }
}

/// A claim stored at `stored_at` is old enough to be refreshed on the
/// next user interest. One stamped in the future has no age to trust, so
/// it's refreshed too.
pub fn needs_refresh(retention: &Retention, stored_at: i64, now: i64) -> bool {
    stored_at > now.saturating_add(FUTURE_SLACK_SECS)
        || now.saturating_sub(stored_at) >= retention.refresh_after()
}

/// What one [`sweep_expired`] step did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Swept {
    /// The torrents that lost the plugin's claims, marked for the backfill.
    pub dropped: Vec<i64>,
    /// The retention clock the step used: `now`, or the high-water mark
    /// when the clock has stepped back.
    pub now: i64,
    /// The mark was ahead of `now` by more than [`FUTURE_SLACK_SECS`].
    pub clock_ahead: bool,
}

/// One bounded step of the retention sweep for the plugin running as
/// `source`: deletes at most [`SWEEP_BATCH`] of its claim rows that are
/// [`Retention::drop_after`] old, or stamped more than
/// [`FUTURE_SLACK_SECS`] ahead, and never another source's. Fewer than
/// [`SWEEP_BATCH`] dropped means none is left. Resumable without a cursor:
/// a deleted row no longer matches, so each step takes rows still due.
///
/// The clock is `now`, but never behind the high-water mark kept in the
/// plugin's `source_state` ([`CLOCK_KEY`]), so a clock that steps back
/// can't keep a claim past its limit. [`record_terms`] creates the mark
/// before the plugin first runs, so later writes never need a new state
/// key; a write that fails anyway is ignored, and the step still deletes.
///
/// The runtime sweeps while it runs. **A host also calls
/// [`sweep_recorded`]**, once at start and then on a timer, so a source
/// that isn't running (disabled, paused, or its plugin gone from the
/// build) never keeps claims past its terms.
pub fn sweep_expired(
    store: &mut Store,
    source: SourceId,
    retention: &Retention,
    now: i64,
) -> Result<Swept, lodestar_store::Error> {
    let stored = store.plugin_state(source, CLOCK_KEY)?;
    let high = stored
        .as_deref()
        .and_then(|v| i64_at(v, 0))
        .unwrap_or(i64::MIN);
    let wall = now;
    let now = now.max(high);
    if now > high {
        // Compare-and-set: a connection that raised the mark meanwhile is
        // never moved back by this one.
        let _ = store.compare_and_set_plugin_state(
            source,
            CLOCK_KEY,
            stored.as_deref(),
            Some(&now.to_be_bytes()),
        );
    }
    // Dropped at its drop age: stamped at or before `now - drop_after`.
    let before = now.saturating_sub(retention.drop_after()).saturating_add(1);
    let after = now.saturating_add(FUTURE_SLACK_SECS);
    let dropped = store.drop_claims_outside(source, before, after, SWEEP_BATCH)?;
    Ok(Swept {
        dropped,
        now,
        clock_ahead: high > wall.saturating_add(FUTURE_SLACK_SECS),
    })
}

/// Records `terms` for the plugin running as `source` ([`TERMS_KEY`]),
/// where readers without the plugin find them ([`stored_title`],
/// [`sweep_recorded`]) and the plugin can't write, and creates the
/// retention mark ([`CLOCK_KEY`]) if it has none. The runtime calls it
/// when it starts; **a host calls it when it registers the plugin**,
/// whatever its source's state, so a build that tightens a plugin's terms
/// applies them to a source that isn't running too.
///
/// Inert until called: nothing in this crate calls it but the runtime,
/// and no host registers a plugin yet.
///
/// When the record goes from redistributable to not, every torrent holding
/// the source's claims is marked for the backfill, so a title they
/// resolved leaves the record that search, Torznab and export serve. The
/// record, the marks, their `reindex_log` entries and the classification
/// generation are one transaction ([`Store::mark_claims_unenriched`]), so
/// a backfill batch reads either the old terms under the old generation,
/// and is refused, or the new terms (X-claims-refile-rearm). True when it
/// marked any: the caller raises the writer's backfill flag
/// (`PipelineConfig::reenrich`), as [`IdentifySource`] does, so the title
/// goes now, not at the writer's next start.
pub fn record_terms(
    store: &mut Store,
    source: SourceId,
    terms: &Terms,
    now: i64,
) -> Result<bool, lodestar_store::Error> {
    let record = terms.record();
    let mut marked = false;
    if !terms.redistribute && may_redistribute(store, source)? {
        // A failure writes nothing: the old record still reads as
        // redistributable, so the next call marks again.
        marked = store.mark_claims_unenriched(source, &record)? > 0;
        #[cfg(test)]
        AFTER_MARK.with_borrow_mut(|f| {
            if let Some(f) = f {
                f();
            }
        });
    } else if store.plugin_state(source, TERMS_KEY)?.as_deref() != Some(record.as_slice()) {
        store.set_plugin_state(source, TERMS_KEY, Some(&record))?;
    }
    if store.plugin_state(source, CLOCK_KEY)?.is_none() {
        store.set_plugin_state(source, CLOCK_KEY, Some(&now.to_be_bytes()))?;
    }
    Ok(marked)
}

#[cfg(test)]
thread_local! {
    /// Runs in [`record_terms`] once the marks are written: a test's
    /// backfill batch on another connection, in the window that a record
    /// write outside the marks' transaction would leave open.
    static AFTER_MARK: std::cell::RefCell<Option<Box<dyn FnMut()>>> =
        const { std::cell::RefCell::new(None) };
}

/// One [`sweep_expired`] step for every source with a terms record, with
/// the retention the record holds (an unreadable record: the default):
/// what a host runs once at start and then on a timer, so claims never
/// outlive their terms while a source is disabled, paused or its plugin is
/// gone from the build. A source whose step comes back full needs another.
///
/// Inert until a host calls it: no host wires identify plugins in yet.
pub fn sweep_recorded(
    store: &mut Store,
    now: i64,
) -> Result<Vec<(SourceId, Swept)>, lodestar_store::Error> {
    let mut out = Vec::new();
    for row in store.sources()? {
        let Some(record) = store.plugin_state(row.id, TERMS_KEY)? else {
            continue;
        };
        let keep = Terms::from_record(&record).map_or(Retention::DEFAULT, |t| t.retention);
        out.push((row.id, sweep_expired(store, row.id, &keep, now)?));
    }
    Ok(out)
}

/// Whether a stored identification from `source` may rename the record
/// that search, Torznab and export serve: its plugin's terms, as the
/// runtime recorded them, allow redistribution. A source with no record
/// (its runtime never ran, or the record doesn't read) doesn't.
pub fn may_redistribute(store: &Store, source: SourceId) -> Result<bool, lodestar_store::Error> {
    Ok(store
        .plugin_state(source, TERMS_KEY)?
        .and_then(|v| Terms::from_record(&v))
        .is_some_and(|t| t.redistribute))
}

fn i64_at(b: &[u8], at: usize) -> Option<i64> {
    Some(i64::from_be_bytes(b.get(at..at + 8)?.try_into().ok()?))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

/// The background cursor, kept in `source_state` so a restart goes on
/// where it stopped.
#[derive(Debug, Default)]
struct Background {
    after: i64,
    resume_at: i64,
    queue: VecDeque<i64>,
    /// When `done` last saved the cursor.
    saved: Option<Instant>,
}

/// The longest a background cursor goes unsaved while items are passed
/// over without a lookup.
const CURSOR_EVERY: Duration = Duration::from_secs(30);

impl Background {
    async fn load(state: &dyn PluginState) -> Background {
        let v = state
            .get(CURSOR_KEY)
            .await
            .ok()
            .flatten()
            .unwrap_or_default();
        Background {
            after: i64_at(&v, 0).unwrap_or(0),
            resume_at: i64_at(&v, 8).unwrap_or(0),
            queue: VecDeque::new(),
            saved: None,
        }
    }

    /// Saves the cursor at `through`, the last id dealt with, so a restart
    /// goes on after it and never past an item still queued. Best effort:
    /// a lost cursor only starts the round over.
    async fn save(&self, state: &dyn PluginState, through: i64) {
        let mut v = through.to_be_bytes().to_vec();
        v.extend(self.resume_at.to_be_bytes());
        let _ = state.set(CURSOR_KEY, v).await;
    }

    /// `id` is dealt with (`asked`: the plugin was called for it). The
    /// cursor is saved after a lookup, which the interval paces, at the
    /// end of a page, and otherwise at most every [`CURSOR_EVERY`]: a run
    /// of items passed over (cached, ineligible) doesn't write a row each
    /// to the store the pipeline writes to. A restart then goes back at
    /// most that far, over items passed over without a lookup.
    async fn done(&mut self, state: &dyn PluginState, id: i64, asked: bool) {
        let through = if self.queue.is_empty() {
            self.after
        } else {
            id
        };
        let due = asked
            || self.queue.is_empty()
            || self.saved.is_none_or(|at| at.elapsed() >= CURSOR_EVERY);
        if due {
            self.save(state, through).await;
            self.saved = Some(Instant::now());
        }
    }
}

/// The day's lookups (Q12), counted per UTC day: background and opened
/// items alike, against one cap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Budget {
    day: i64,
    used: u32,
}

impl Budget {
    /// The stored count, normalised to `now`'s UTC day. `None` when it
    /// can't be read: a count that can't be read is spent (fail closed). A
    /// stored day later than today (the clock stepped back) becomes today
    /// with its count, and is written back at once, so a count spent on a
    /// future day is never held until that day (as ENR-1's, #502 review).
    async fn load(state: &dyn PluginState, now: i64) -> Option<Budget> {
        let v = state.get(BUDGET_KEY).await.ok()?.unwrap_or_default();
        let today = now.div_euclid(86_400);
        let b = Budget {
            day: i64_at(&v, 0).unwrap_or(i64::MIN),
            used: u32_at(&v, 8).unwrap_or(0),
        };
        if b.day <= today {
            return Some(b);
        }
        let b = Budget { day: today, ..b };
        let _ = state.set(BUDGET_KEY, b.encode()).await;
        Some(b)
    }

    fn encode(&self) -> Vec<u8> {
        let mut v = self.day.to_be_bytes().to_vec();
        v.extend(self.used.to_be_bytes());
        v
    }

    fn left(&self, now: i64, per_day: u32) -> u32 {
        if self.day == now.div_euclid(86_400) {
            per_day.saturating_sub(self.used)
        } else {
            per_day
        }
    }

    /// Takes one lookup from today's count. False when it's spent, or the
    /// count can't be read or written: then the lookup isn't made.
    async fn take(state: &dyn PluginState, now: i64, per_day: u32) -> bool {
        let Some(b) = Budget::load(state, now).await else {
            return false;
        };
        if b.left(now, per_day) == 0 {
            return false;
        }
        let day = now.div_euclid(86_400);
        let used = if b.day == day { b.used + 1 } else { 1 };
        state
            .set(BUDGET_KEY, Budget { day, used }.encode())
            .await
            .is_ok()
    }

    /// Gives back one lookup [`take`](Self::take) took at `now`: it sent
    /// nothing. Only from that UTC day's count, and never below 0. A
    /// compare-and-set, so a count written meanwhile is read again rather
    /// than overwritten; one that can't be read or written stays as it is
    /// (the lookup stays counted: fail closed).
    async fn give_back(state: &dyn PluginState, now: i64) {
        let day = now.div_euclid(86_400);
        for _ in 0..GIVE_BACK_TRIES {
            let Ok(Some(v)) = state.get(BUDGET_KEY).await else {
                return;
            };
            let used = v
                .get(8..12)
                .and_then(|b| b.try_into().ok())
                .map(u32::from_be_bytes);
            let (Some(stored), Some(used)) = (i64_at(&v, 0), used) else {
                return;
            };
            if stored != day || used == 0 {
                return;
            }
            let back = Budget {
                day,
                used: used - 1,
            };
            match state
                .compare_and_set(BUDGET_KEY, Some(&v), Some(back.encode()))
                .await
            {
                Ok(false) => continue,
                Ok(true) | Err(_) => return,
            }
        }
    }
}

/// Times [`Budget::give_back`] reads the count again after it changed
/// under it.
const GIVE_BACK_TRIES: usize = 3;

/// Hits and misses, in [`BUCKETS`] `source_state` values keyed by torrent
/// id: each entry is the id and when it expires. A full bucket drops the
/// entries that expire soonest; an item dropped early is only asked again
/// sooner, within the day's cap.
struct Cache;

/// Cache buckets: a quarter of a plugin's 1,024 state keys, about a
/// million entries.
pub const BUCKETS: i64 = 256;
const ENTRY: usize = 16;
/// Entries one bucket holds at most.
pub const PER_BUCKET: usize = MAX_VALUE / ENTRY;

impl Cache {
    fn key(id: i64) -> String {
        format!("{RUNTIME_PREFIX}cache/{:03}", id.rem_euclid(BUCKETS))
    }

    fn decode(v: &[u8]) -> Vec<(i64, i64)> {
        v.chunks_exact(ENTRY)
            .filter_map(|c| Some((i64_at(c, 0)?, i64_at(c, 8)?)))
            .collect()
    }

    /// A fresh entry is cached for `id`. A bucket that can't be read
    /// counts as empty: the item is asked again, which the caps bound.
    async fn fresh(state: &dyn PluginState, id: i64, now: i64) -> bool {
        let v = state.get(&Cache::key(id)).await.ok().flatten();
        Cache::decode(&v.unwrap_or_default())
            .iter()
            .any(|&(i, expires)| i == id && expires > now)
    }

    /// Caches `id` until `expires`. Best effort.
    async fn remember(state: &dyn PluginState, id: i64, expires: i64, now: i64) {
        let key = Cache::key(id);
        let v = state.get(&key).await.ok().flatten().unwrap_or_default();
        let mut entries = Cache::decode(&v);
        entries.retain(|&(i, e)| i != id && e > now);
        entries.push((id, expires));
        if entries.len() > PER_BUCKET {
            entries.sort_by_key(|&(_, e)| std::cmp::Reverse(e));
            entries.truncate(PER_BUCKET);
        }
        let mut out = Vec::with_capacity(entries.len() * ENTRY);
        for (i, e) in entries {
            out.extend(i.to_be_bytes());
            out.extend(e.to_be_bytes());
        }
        let _ = state.set(&key, out).await;
    }
}

/// The identification stored on a torrent that resolves its title, of
/// its claims (`torrent_claims`): the surest one with a canonical title
/// and a match confidence, ties to the lower source id.
///
/// **Only from a source that didn't find the torrent** (its bit isn't in
/// `finders`, the torrent's `sources`). `unverified::ingest` stores an
/// identification through the match path, which never sets the plugin's
/// bit, while every finder's claims come with its bit (`put_unverified`).
/// So a feed that claims a canonical title for a torrent it found can't
/// rename it. Private claims never count. Each plugin's answer is its own
/// row, so the others are kept as alternatives; only this one names the
/// title.
///
/// **Only from a plugin whose terms allow redistribution**
/// ([`may_redistribute`], ENR-terms): the record is what search, Torznab
/// and export serve to other apps, so an answer that must stay in
/// Lodestar's own UI never names it.
pub fn stored_title(
    store: &Store,
    id: i64,
    finders: u64,
) -> Result<Option<(String, Option<u16>, u8)>, lodestar_store::Error> {
    let mut best: Option<(String, Option<u16>, u8)> = None;
    for c in store.torrent_claims(id)? {
        let bit = 1u64.checked_shl(u32::from(c.source.get())).unwrap_or(0);
        if finders & bit != 0 || c.private_source {
            continue;
        }
        let Some(d) = c.claims.as_ref().and_then(|c| c.details.as_deref()) else {
            continue;
        };
        let (Some(title), Some(conf)) = (&d.canonical_title, d.match_confidence) else {
            continue;
        };
        if best.as_ref().is_some_and(|b| conf <= b.2) || !may_redistribute(store, c.source)? {
            continue;
        }
        best = Some((title.clone(), d.year, conf));
    }
    Ok(best)
}

/// `enriched` (the record classification `class` gave the torrent `row`)
/// with its title resolved via a plugin ([`via_plugin`]), when a stored
/// identification ([`stored_title`]) resolves it. Only the title's part
/// of the record changes; the type, kind and junk score stay what
/// classification made them. `enriched` comes back unchanged otherwise,
/// and when its record doesn't decode.
pub fn with_identified(
    store: &Store,
    row: &lodestar_store::TorrentRow,
    class: &Classification,
    enriched: Enriched,
) -> Result<Enriched, lodestar_store::Error> {
    // Only an ambiguous name can be resolved, so the claims aren't read for
    // the rest.
    if !class.title.ambiguous {
        return Ok(enriched);
    }
    let Some((title, year, confidence)) = stored_title(store, row.id, row.sources)? else {
        return Ok(enriched);
    };
    Ok(resolved(class, enriched, &title, year, confidence))
}

/// [`with_identified`]'s rewrite, from the answer itself.
pub fn resolved(
    class: &Classification,
    enriched: Enriched,
    title: &str,
    year: Option<u16>,
    confidence: u8,
) -> Enriched {
    let p = PluginTitle {
        title,
        year,
        confidence,
    };
    let Some(effective) = via_plugin(&class.title, p) else {
        return enriched;
    };
    let Ok(mut record) = Record::decode(&enriched.data) else {
        return enriched;
    };
    let by_plugin = Record::new(&Classification {
        title: effective,
        ..class.clone()
    });
    record.release = by_plugin.release;
    record.ambiguous = by_plugin.ambiguous;
    record.resolved = by_plugin.resolved;
    record.title_confidence = by_plugin.title_confidence;
    Enriched {
        data: record.encode(),
        ..enriched
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lodestar_sources::MemoryState;
    use proptest::prelude::*;

    /// A state that counts its writes.
    #[derive(Debug, Default)]
    struct Counting(MemoryState, std::sync::atomic::AtomicUsize);

    impl PluginState for Counting {
        fn get<'a>(
            &'a self,
            key: &'a str,
        ) -> BoxFuture<'a, Result<Option<Vec<u8>>, lodestar_sources::StateError>> {
            self.0.get(key)
        }
        fn set<'a>(
            &'a self,
            key: &'a str,
            value: Vec<u8>,
        ) -> BoxFuture<'a, Result<(), lodestar_sources::StateError>> {
            self.1.fetch_add(1, Ordering::SeqCst);
            self.0.set(key, value)
        }
        fn remove<'a>(
            &'a self,
            key: &'a str,
        ) -> BoxFuture<'a, Result<(), lodestar_sources::StateError>> {
            self.1.fetch_add(1, Ordering::SeqCst);
            self.0.remove(key)
        }
        fn compare_and_set<'a>(
            &'a self,
            key: &'a str,
            expected: Option<&'a [u8]>,
            new: Option<Vec<u8>>,
        ) -> BoxFuture<'a, Result<bool, lodestar_sources::StateError>> {
            self.1.fetch_add(1, Ordering::SeqCst);
            self.0.compare_and_set(key, expected, new)
        }
    }

    impl Counting {
        fn writes(&self) -> usize {
            self.1.load(Ordering::SeqCst)
        }

        async fn cursor(&self) -> i64 {
            let v = self.0.get(CURSOR_KEY).await.unwrap().unwrap();
            i64_at(&v, 0).unwrap()
        }
    }

    /// `read_now` counts each of a stored torrent's readings: a rule
    /// that matches only a reading of the kept name in its legacy encoding
    /// filters it.
    #[test]
    fn read_now_judges_every_reading() {
        use lodestar_store::{NewTorrent, StoreConfig};
        let (_, info, word) = crate::readings::legacy_torrent();
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        let dht = store.register_source("dht", "1", 0).unwrap();
        let id = store
            .insert(&[NewTorrent {
                info: &info,
                raw_info: None,
                discovered_at: 0,
                metadata_at: 0,
                extra_flags: 0,
                source: dht,
            }])
            .unwrap()[0]
            .id();
        let row = store.torrent_any(id).unwrap().unwrap();
        let hashes = store.torrent_swarm_hashes(id).unwrap().unwrap();
        let filtered = |store: &mut Store| {
            let filter = crate::default_filter();
            let rules = crate::StoreFilter::read(store).unwrap();
            assert!(crate::load_filter(&filter, &rules).is_empty());
            read_now(
                store,
                &filter.current(),
                &row,
                &hashes,
                Correction::default(),
                false,
                id,
                0,
            )
            .unwrap()
            .unwrap()
            .filtered
        };
        assert!(!filtered(&mut store));
        store
            .add_rule(&word, Action::Hide.code(), None, None)
            .unwrap();
        assert!(filtered(&mut store));
    }

    /// The cursor is saved after a lookup and at the end of a page, and
    /// otherwise at most every [`CURSOR_EVERY`]: items passed over without
    /// a lookup don't write a row each. It never moves past an item still
    /// queued.
    #[tokio::test(start_paused = true)]
    async fn the_cursor_is_saved_after_a_lookup_a_page_or_a_while() {
        let s = Counting::default();
        let mut bg = Background {
            after: 10,
            queue: VecDeque::from([3, 4, 5]),
            ..Background::default()
        };
        // The first is saved: nothing has been yet.
        bg.done(&s, 2, false).await;
        assert_eq!((s.writes(), s.cursor().await), (1, 2));
        // Passed over: not saved.
        bg.queue.pop_front();
        bg.done(&s, 3, false).await;
        assert_eq!((s.writes(), s.cursor().await), (1, 2));
        // Asked: saved.
        bg.queue.pop_front();
        bg.done(&s, 4, true).await;
        assert_eq!((s.writes(), s.cursor().await), (2, 4));
        // The page's last: saved at the page's end.
        bg.queue.pop_front();
        bg.done(&s, 5, false).await;
        assert_eq!((s.writes(), s.cursor().await), (3, 10));
        // A new page passed over: saved once a while has gone by.
        bg.after = 20;
        bg.queue = VecDeque::from([12, 13]);
        bg.done(&s, 11, false).await;
        assert_eq!(s.writes(), 3);
        tokio::time::advance(CURSOR_EVERY).await;
        bg.queue.pop_front();
        bg.done(&s, 12, false).await;
        assert_eq!((s.writes(), s.cursor().await), (4, 12));
    }

    /// A count given back comes off that day's count only, never below
    /// 0, by compare-and-set.
    #[tokio::test]
    async fn a_count_is_given_back_from_its_own_day_only() {
        let s = MemoryState::new();
        let day = 20_000 * 86_400;
        // Nothing stored: nothing to give back.
        Budget::give_back(&s, day).await;
        assert_eq!(s.get(BUDGET_KEY).await.unwrap(), None);
        assert!(Budget::take(&s, day, 5).await);
        assert!(Budget::take(&s, day, 5).await);
        Budget::give_back(&s, day + 10).await;
        assert_eq!(Budget::load(&s, day).await.unwrap().used, 1);
        // Another day's lookup gives nothing back from this one.
        Budget::give_back(&s, day - 86_400).await;
        Budget::give_back(&s, day + 86_400).await;
        assert_eq!(Budget::load(&s, day).await.unwrap().used, 1);
        // Never below 0.
        Budget::give_back(&s, day).await;
        Budget::give_back(&s, day).await;
        assert_eq!(Budget::load(&s, day).await.unwrap().used, 0);
    }

    fn gate() -> impl Strategy<Value = Gate> {
        proptest::collection::vec(any::<bool>(), 9).prop_map(|b| Gate {
            kill_switch_tripped: b[0],
            source_enabled: b[1],
            consent_met: b[2],
            stored: b[3],
            held: b[4],
            filtered: b[5],
            private_source: b[6],
            adult: b[7],
            pending: b[8],
        })
    }

    proptest! {
        /// Eligible exactly when every condition holds.
        #[test]
        fn eligible_only_when_every_condition_holds(g in gate()) {
            let all = !g.kill_switch_tripped
                && g.source_enabled
                && g.consent_met
                && g.stored
                && !g.held
                && !g.filtered
                && !g.private_source
                && !g.adult
                && !g.pending;
            prop_assert_eq!(eligible(&g).is_ok(), all);
        }
    }

    #[test]
    fn adult_and_unnamed_kinds_are_never_looked_up() {
        assert_eq!(media_kind(ContentType::Adult), None);
        assert_eq!(media_kind(ContentType::Video), None);
        assert_eq!(media_kind(ContentType::Movie), Some(MediaKind::Movie));
        let served: Vec<_> = ContentType::ALL
            .iter()
            .filter_map(|&t| media_kind(t))
            .collect();
        assert_eq!(served, MediaKind::ALL);
    }

    #[tokio::test]
    async fn the_cache_keeps_hits_and_misses_until_they_expire() {
        let s = MemoryState::new();
        assert!(!Cache::fresh(&s, 7, 100).await);
        Cache::remember(&s, 7, 200, 100).await;
        Cache::remember(&s, 7 + BUCKETS, 150, 100).await;
        assert!(Cache::fresh(&s, 7, 199).await);
        assert!(!Cache::fresh(&s, 7, 200).await);
        assert!(Cache::fresh(&s, 7 + BUCKETS, 149).await);
        Cache::remember(&s, 7 + 2 * BUCKETS, 400, 300).await;
        let v = s.get(&Cache::key(7)).await.unwrap().unwrap();
        assert_eq!(Cache::decode(&v), vec![(7 + 2 * BUCKETS, 400)]);
    }

    #[tokio::test]
    async fn a_full_bucket_drops_what_expires_soonest() {
        let s = MemoryState::new();
        let mut v = Vec::new();
        for n in 0..PER_BUCKET as i64 {
            v.extend((n * BUCKETS).to_be_bytes());
            v.extend((1_000 + n).to_be_bytes());
        }
        s.set(&Cache::key(0), v).await.unwrap();
        Cache::remember(&s, PER_BUCKET as i64 * BUCKETS, 5_000, 0).await;
        let v = s.get(&Cache::key(0)).await.unwrap().unwrap();
        assert!(v.len() <= MAX_VALUE);
        let entries = Cache::decode(&v);
        assert_eq!(entries.len(), PER_BUCKET);
        assert!(entries.iter().all(|&(_, e)| e != 1_000), "soonest dropped");
    }

    #[tokio::test]
    async fn the_count_resets_each_day() {
        let s = MemoryState::new();
        let day = 20_000 * 86_400;
        assert!(Budget::take(&s, day, 2).await);
        assert!(Budget::take(&s, day + 5, 2).await);
        assert!(!Budget::take(&s, day + 10, 2).await);
        assert!(Budget::take(&s, day + 86_400, 2).await);
        assert_eq!(Budget::load(&s, day + 86_400).await.unwrap().used, 1);
    }

    #[tokio::test]
    async fn a_future_day_never_holds_the_count() {
        let s = MemoryState::new();
        let today = 20_000 * 86_400;
        let future = today + 3_000 * 86_400;
        assert!(Budget::take(&s, future, 1).await);
        assert!(!Budget::take(&s, today + 10, 1).await);
        let next = today + 86_400;
        assert_eq!(Budget::load(&s, next).await.unwrap().left(next, 1), 1);
    }

    #[tokio::test]
    async fn an_unreadable_count_is_spent() {
        #[derive(Debug)]
        struct Broken;
        impl PluginState for Broken {
            fn get<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<Option<Vec<u8>>, StateError>> {
                Box::pin(async { Err(StateError::Store("down".into())) })
            }
            fn set<'a>(&'a self, _: &'a str, _: Vec<u8>) -> BoxFuture<'a, Result<(), StateError>> {
                Box::pin(async { Ok(()) })
            }
            fn remove<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<(), StateError>> {
                Box::pin(async { Ok(()) })
            }
            fn compare_and_set<'a>(
                &'a self,
                _: &'a str,
                _: Option<&'a [u8]>,
                _: Option<Vec<u8>>,
            ) -> BoxFuture<'a, Result<bool, StateError>> {
                Box::pin(async { Ok(true) })
            }
        }
        assert!(Budget::load(&Broken, 0).await.is_none());
        assert!(!Budget::take(&Broken, 0, 5).await);
    }

    static MANIFEST: Manifest = Manifest {
        id: "unit-identify",
        name: "Unit",
        version: "1",
        kinds: &[lodestar_sources::Kind::Enrichment],
        networks: &[],
        endpoints: &[lodestar_sources::Endpoint {
            protocol: "https",
            host: "api.example.test",
        }],
        risk: lodestar_sources::Risk::Low,
        consent: lodestar_sources::Consent::External,
        default_priority: lodestar_sources::Priority::Normal,
        enabled_by_default: false,
        always_adult: false,
        finds_private: false,
    };

    struct Never;

    impl Identifier for Never {
        fn manifest(&self) -> &Manifest {
            &MANIFEST
        }
        fn kinds(&self) -> &[MediaKind] {
            &MediaKind::ALL
        }
        fn lookup<'a>(
            &'a self,
            _: &'a Kit,
            _: &'a Query,
        ) -> BoxFuture<'a, Result<Lookup, PluginError>> {
            Box::pin(std::future::pending())
        }
    }

    fn source_with(timeout: Duration) -> IdentifySource {
        let store = Store::open_in_memory(lodestar_store::StoreConfig::default()).unwrap();
        struct Off;
        impl Switches for Off {
            fn kill_switch_tripped(&self) -> bool {
                false
            }
        }
        IdentifySource::new(
            Arc::new(Never),
            Arc::new(Mutex::new(store)),
            Arc::new(Handle::new(Engine::new(lodestar_filter::Core::new(
                lodestar_filter::Lists {
                    sexual: lodestar_filter::TermSet::of(&["lexa"]),
                    child_roles: lodestar_filter::TermSet::of(&["rolea"]),
                    codes: lodestar_filter::TermSet::of(&["codex"]),
                },
                lodestar_filter::CsList::default(),
                lodestar_filter::Switches::default(),
            )))),
            AdultSources::default(),
            Arc::new(Off),
            Config {
                lookup_timeout: timeout,
                ..Config::default()
            },
        )
        .unwrap()
        .0
    }

    /// N6 (rv-750): the host's timeout is held between the floor and the
    /// ceiling, and passed through between them.
    #[test]
    fn the_lookup_timeout_is_clamped() {
        let t = |d| source_with(d).config().lookup_timeout;
        // `Never`'s policy is STRICT: one request per 10 s per host, so
        // the floor is two intervals.
        let floor = Duration::from_secs(20);
        assert_eq!(t(Duration::ZERO), floor);
        assert_eq!(t(Duration::from_millis(1)), floor);
        assert_eq!(t(Duration::from_secs(30)), Duration::from_secs(30));
        assert_eq!(t(Duration::from_secs(86_400)), MAX_LOOKUP_TIMEOUT);
        assert_eq!(t(LOOKUP_TIMEOUT), LOOKUP_TIMEOUT);
    }

    /// A plugin with an endpoint that never answers, on a fast policy.
    struct Slow;

    static FAST: Policy = Policy {
        caps: lodestar_sources::Caps {
            per_host: lodestar_sources::HostRate::per_second(1000),
            ..lodestar_sources::Caps::STRICT
        },
        ..Policy::STRICT
    };

    impl Identifier for Slow {
        fn manifest(&self) -> &Manifest {
            &MANIFEST
        }
        fn policy(&self) -> &Policy {
            &FAST
        }
        fn kinds(&self) -> &[MediaKind] {
            &MediaKind::ALL
        }
        fn min_interval(&self) -> Duration {
            Duration::ZERO
        }
        fn lookup<'a>(
            &'a self,
            _: &'a Kit,
            _: &'a Query,
        ) -> BoxFuture<'a, Result<Lookup, PluginError>> {
            Box::pin(std::future::pending())
        }
    }

    /// N7 through the runtime (rv-760 I1): an opened item whose lookup
    /// never answers times out, and the plugin's endpoint host backs off.
    #[tokio::test]
    async fn a_timed_out_lookup_backs_the_host_off() {
        use lodestar_bencode::{OwnedValue, to_vec};
        let mut store = Store::open_in_memory(lodestar_store::StoreConfig::default()).unwrap();
        let dht = store.register_source("dht", "1", 0).unwrap();
        let src = store.register_source(MANIFEST.id, "1", 0).unwrap();
        let ack = format!(
            "external|{}|1",
            lodestar_sources::consent::version(&MANIFEST)
        );
        store.enable_source(src, Some(&ack)).unwrap();
        let name = "Some.Film.2010.1080p.BluRay.x264.mkv";
        let d = |e: Vec<(&str, OwnedValue)>| {
            OwnedValue::Dict(
                e.into_iter()
                    .map(|(k, v)| (k.as_bytes().to_vec(), v))
                    .collect(),
            )
        };
        let raw = to_vec(&d(vec![
            ("length", OwnedValue::Int(900 << 20)),
            ("name", OwnedValue::Bytes(name.as_bytes().to_vec())),
            ("piece length", OwnedValue::Int(1 << 18)),
            ("pieces", OwnedValue::Bytes(vec![0; 20 * 3600])),
        ]));
        let info = lodestar_metainfo::Info::parse(&raw).unwrap();
        let id = store
            .insert(&[lodestar_store::NewTorrent {
                info: &info,
                raw_info: None,
                discovered_at: 1,
                metadata_at: 1,
                extra_flags: 0,
                source: dht,
            }])
            .unwrap()[0]
            .id();
        let files = crate::enrich::file_infos(
            &info.files,
            info.path_encoding,
            lodestar_classify::payload::Layout::of(&info),
        );
        let e = crate::enrich::enrich_with_rule(name, &files, None);
        store.set_enrichments(&[(id, e)]).unwrap();
        struct Off;
        impl Switches for Off {
            fn kill_switch_tripped(&self) -> bool {
                false
            }
        }
        let filter = Handle::new(Engine::new(lodestar_filter::Core::new(
            lodestar_filter::Lists {
                sexual: lodestar_filter::TermSet::of(&["lexa"]),
                child_roles: lodestar_filter::TermSet::of(&["rolea"]),
                codes: lodestar_filter::TermSet::of(&["codex"]),
            },
            lodestar_filter::CsList::default(),
            lodestar_filter::Switches::default(),
        )));
        let (runtime, interest) = IdentifySource::new(
            Arc::new(Slow),
            Arc::new(Mutex::new(store)),
            Arc::new(filter),
            AdultSources::default(),
            Arc::new(Off),
            Config {
                background: false,
                idle: Duration::from_millis(10),
                lookup_timeout: Duration::from_secs(2),
                ..Config::default()
            },
        )
        .unwrap();
        assert_eq!(runtime.config().lookup_timeout, Duration::from_secs(2));
        assert!(interest.opened(id));
        let limiter = lodestar_sources::HostLimiter::new(FAST.limits(&Default::default()));
        let kit = Kit::with_limiter(
            Arc::new(MemoryState::new()),
            Arc::new(lodestar_sources::NoEgress),
            limiter.clone(),
        );
        let (tx, _rx) = mpsc::channel(8);
        let (stop, shutdown) = lodestar_sources::Shutdown::new();
        let ctx = SourceCtx {
            source: src,
            emitter: lodestar_sources::Emitter::new(src, tx),
            peer_requests: None,
            peer_replies: None,
            shutdown,
            kit,
        };
        let stats = runtime.stats();
        let task = tokio::spawn(async move { runtime.run(ctx).await });
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let state = limiter.state("api.example.test", Instant::now());
            if matches!(state, lodestar_sources::HostState::BackingOff { .. }) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "still {state:?}; looked up {}, failed {}",
                stats.looked_up.load(Ordering::SeqCst),
                stats.failed.load(Ordering::SeqCst)
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(stats.failed.load(Ordering::SeqCst), 1);
        let _ = stop.send(true);
        let _ = task.await;
    }

    /// N7 (rv-750): a timed-out lookup counts as a failure on the
    /// plugin's hosts, so the limiter backs them off.
    #[tokio::test]
    async fn a_timeout_counts_in_the_limiter() {
        let limiter =
            lodestar_sources::HostLimiter::new(Policy::STRICT.limits(&Default::default()));
        let kit = Kit::with_limiter(
            Arc::new(MemoryState::new()),
            Arc::new(lodestar_sources::NoEgress),
            limiter.clone(),
        );
        let now = Instant::now();
        assert_eq!(
            limiter.state("api.example.test", now),
            lodestar_sources::HostState::Ready
        );
        timed_out(&kit, &MANIFEST);
        assert!(matches!(
            limiter.state("api.example.test", Instant::now()),
            lodestar_sources::HostState::BackingOff { failures: 1, .. }
        ));
        // Backing off: the lookup waited in the gate and sent nothing, so
        // the host isn't charged again.
        timed_out(&kit, &MANIFEST);
        timed_out(&kit, &MANIFEST);
        assert!(matches!(
            limiter.state("api.example.test", Instant::now()),
            lodestar_sources::HostState::BackingOff { failures: 1, .. }
        ));
    }

    #[tokio::test]
    async fn the_plugin_cannot_touch_the_runtime_keys() {
        let inner = Arc::new(MemoryState::new());
        let g = Guarded(inner.clone());
        assert_eq!(g.get(BUDGET_KEY).await, Err(StateError::BadKey));
        assert_eq!(g.set(CURSOR_KEY, vec![]).await, Err(StateError::BadKey));
        assert_eq!(g.remove(&Cache::key(1)).await, Err(StateError::BadKey));
        assert_eq!(
            g.compare_and_set(BUDGET_KEY, None, None).await,
            Err(StateError::BadKey)
        );
        g.set("own", b"x".to_vec()).await.unwrap();
        assert_eq!(inner.get("own").await, Ok(Some(b"x".to_vec())));
    }

    /// X-claims-refile-rearm: a terms change writes the new record in the
    /// transaction that marks, logs and moves the generation, so a
    /// backfill batch on another connection that runs once the marks are
    /// in reads the new terms and can't write the title back. Were the
    /// record written after the marks, the batch would read the moved
    /// generation and the old terms there, store the title under a current
    /// version, and never derive the torrent again. The batch thread and
    /// the hook meet on channels, each wait bounded at 30 s.
    #[test]
    fn a_batch_between_the_marks_and_the_record_cant_write_the_title_back() {
        use lodestar_bencode::{OwnedValue, to_vec};
        use lodestar_store::{NewTorrent, StoreConfig};
        use std::sync::mpsc;
        use std::time::Duration;
        const WAIT: Duration = Duration::from_secs(30);
        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("s.db");
        let mut store = Store::open(&db, StoreConfig::default()).unwrap();
        let dht = store.register_source("dht", "1", 0).unwrap();
        let src = store.register_source("wikidata", "1", 0).unwrap();
        let open = Terms {
            redistribute: true,
            ..Terms::STRICT
        };
        record_terms(&mut store, src, &open, 0).unwrap();
        // An ambiguous name over one video file: the answer names it.
        let b = |s: &str| OwnedValue::Bytes(s.as_bytes().to_vec());
        let dict = |e: Vec<(&str, OwnedValue)>| {
            OwnedValue::Dict(
                e.into_iter()
                    .map(|(k, v)| (k.as_bytes().to_vec(), v))
                    .collect(),
            )
        };
        let file = dict(vec![
            ("length", OwnedValue::Int(900 << 20)),
            ("path", OwnedValue::List(vec![b("New.Folder.mkv")])),
        ]);
        let raw = to_vec(&dict(vec![
            ("files", OwnedValue::List(vec![file])),
            ("name", b("New Folder")),
            ("piece length", OwnedValue::Int(1 << 18)),
            ("pieces", OwnedValue::Bytes(vec![0; 20 * 3600])),
        ]));
        let info = lodestar_metainfo::Info::parse(&raw).unwrap();
        let id = store
            .insert(&[NewTorrent {
                info: &info,
                raw_info: None,
                discovered_at: 0,
                metadata_at: 0,
                extra_flags: 0,
                source: dht,
            }])
            .unwrap()[0]
            .id();
        let answer = lodestar_store::claims::Claims {
            details: Some(Box::new(lodestar_store::claims::Details {
                canonical_title: Some("Zyzzyva Show".into()),
                match_confidence: Some(90),
                ..Default::default()
            })),
            ..Default::default()
        };
        assert!(store.put_claims(id, src, &answer, false).unwrap());
        crate::enrich::enrich_stored(&mut store, 0, 100).unwrap();
        let title = |store: &Store| {
            let e = store.enrichment(id).unwrap().unwrap();
            lodestar_classify::Record::decode(&e.data)
                .unwrap()
                .release("title")
                .map(str::to_owned)
        };
        assert_eq!(title(&store).as_deref(), Some("Zyzzyva Show"));

        let (go_tx, go_rx) = mpsc::channel::<()>();
        let (done_tx, done_rx) = mpsc::channel::<()>();
        let batch = std::thread::spawn(move || {
            let mut other = Store::open(&db, StoreConfig::default()).unwrap();
            go_rx.recv_timeout(WAIT).expect("the marks never came");
            crate::enrich::enrich_stored(&mut other, 0, 100).unwrap();
            done_tx.send(()).unwrap();
        });
        AFTER_MARK.with_borrow_mut(|f| {
            *f = Some(Box::new(move || {
                go_tx.send(()).unwrap();
                done_rx.recv_timeout(WAIT).expect("the batch never ran");
            }));
        });
        let closed = Terms {
            redistribute: false,
            ..open
        };
        let marked = record_terms(&mut store, src, &closed, 0);
        AFTER_MARK.with_borrow_mut(|f| *f = None);
        batch.join().unwrap();
        assert!(marked.unwrap(), "the writer is asked for a pass");
        assert!(!may_redistribute(&store, src).unwrap());
        // Derived again, under the new terms, whatever ran in between.
        crate::enrich::enrich_stored(&mut store, 0, 100).unwrap();
        assert_ne!(title(&store).as_deref(), Some("Zyzzyva Show"));
    }
}
