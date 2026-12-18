//! The adult-enrichment runtime (architecture §18.1, §18.7, §20.5, §20.9;
//! plan `docs/plan/2026-11-04-v06-rulepacks.md` ENR-1 and Q2, Q3, Q11,
//! Q15; `docs/decisions/2026-11-05-ENR-1.md`): the part that decides what
//! leaves the install when ThePornDB or StashDB is asked about an item,
//! and what becomes of the answer.
//!
//! - **One gate** ([`check`], over [`eligible`]). Every lookup, user
//!   interest or background, goes through it right before the plugin is
//!   called. An item is eligible only when it's a stored, verified torrent,
//!   classified Adult (or found by an always-adult source, through
//!   [`AdultSources`] only), the plugin's source is enabled and its consent
//!   condition holds, and "Show adult content" is on (Q11). Never: a hash
//!   the floor, the core or a filter holds (tombstone, quarantine, a drop
//!   or quarantine verdict now, a hide), a `private_source` key, an
//!   unverified item, or anything while the plugin's egress kill switch is
//!   tripped (SRC-5).
//!   Each of the plugin's requests asks the same gate again, for the same
//!   item and query, after the client's waits and just before it's handed
//!   to egress ([`crate::presend`]).
//! - **What is sent** is a [`Query`]: the display name, or the release
//!   parser's site, date and title, whichever the plugin asks for. The info
//!   hash, files and trackers stay here: a [`Query`] has no field for them.
//! - **Order** (Q15): user interest first ([`Interest::opened`], the detail
//!   drawer), then a background backfill over stored torrents, within one
//!   cap for both: at most [`BACKGROUND_PER_DAY`] lookups a UTC day, every
//!   lookup at least [`MIN_INTERVAL`] apart. With the day's budget spent,
//!   an opened item waits first in line.
//! - **Results** are emitted as claims under the plugin's own source id, so
//!   they go through SRC-2's filter-before-storage path in the writer
//!   (`unverified::ingest`): the child-safety core judges the enrichment
//!   text, stricter only, and a match pins the adult kind
//!   (`enrich::apply_matches`).
//! - **Caches** in the plugin's `source_state` (Q15): a hit for
//!   [`HIT_TTL_SECS`], a miss for [`MISS_TTL_SECS`].
//!
//! Nothing here logs a name, a query or a hash.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lodestar_classify::{ContentType, Correction, ENRICHMENT_VERSION, Record, classify_corrected};
use lodestar_filter::{Action, Engine, Facts, Handle, Item};
use lodestar_metainfo::InfoHash;
use lodestar_sources::claims::ReleaseDate;
use lodestar_sources::enrich::{
    AdultEnricher, BACKGROUND_PER_DAY, HIT_TTL_SECS, Lookup, MIN_INTERVAL, MISS_TTL_SECS, Query,
    QueryForm, RUNTIME_PREFIX,
};
use lodestar_sources::state::MAX_VALUE;
use lodestar_sources::{
    BoxFuture, Claims, Found, Kit, Manifest, PluginError, PluginState, Policy, SourceCtx,
    SourcePlugin, StateError,
};
use lodestar_store::{SourceId, SourceState, Store, flags};
use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::readings::Other;
use crate::source_adult::AdultSources;

/// The pipeline's own strategy code for an enrichment match, beside the
/// DHT's and verification's (`unverified::VERIFY_STRATEGY`).
pub const STRATEGY: u8 = 202;

/// Whether `d` is an enrichment answer: an adult-enrichment section from
/// an enrichment source, listed or not. The writer keeps one only from a
/// listed source and refuses a section-only one from an unlisted source
/// (`unverified::ingest`), so neither is a find. The strategy code isn't
/// part of it. Intake doesn't count an answer as harvested (ENR-1b);
/// another source's discovery always is.
pub fn is_match(d: &lodestar_sources::Discovery, enrichers: EnrichSources) -> bool {
    let Some(c) = d.found.claims.as_deref().filter(|c| c.adult.is_some()) else {
        return false;
    };
    // A listed source's section is a match. From an unlisted enrichment
    // source, only a section alone is refused; with other claims, they're
    // stored as its find, and harvested.
    enrichers.has(d.source) || (enrichers.of_kind(d.source) && section_only(c))
}

/// Claims holding nothing but an adult-enrichment section.
fn section_only(c: &Claims) -> bool {
    Claims {
        adult: None,
        ..c.clone()
    }
    .is_empty()
}

/// User-interest lookups waiting at most; more are dropped. Each takes a
/// [`MIN_INTERVAL`], so this is about a minute of opened drawers.
pub const INTEREST_QUEUE: usize = 64;

/// Stored torrents one background page reads at most. Only the adult ones
/// among them are offered to the gate.
pub const PAGE: usize = 1024;

/// After the background cursor reaches the last torrent, it starts over
/// this much later (seconds).
pub const ROUND_REST_SECS: i64 = 86_400;

/// How long the runtime waits for user interest when it has nothing else
/// to do, or nothing may be looked up, before trying again
/// ([`Config::idle`]).
pub const IDLE: Duration = Duration::from_secs(60);

/// The shortest [`Config::idle`] a host can set.
pub const MIN_IDLE: Duration = Duration::from_millis(10);

/// The pause between two background pages that held nothing adult.
const SCAN_PAUSE: Duration = Duration::from_millis(50);

/// The listed adult-enrichment sources, as bitsets over [`SourceId`]s
/// (the same layout as a torrent's `sources`).
///
/// - **Listed** ([`has`](Self::has)): the [`AdultEnrichSource`] plugins the
///   host runs (`PipelineConfig::adult_enrichers`, ENR-1c). Only these may
///   attach an adult-enrichment section to a claim
///   (`unverified::Ctx::enrichers`). Empty: none may.
/// - **Of the kind** ([`of_kind`](Self::of_kind)): every registered
///   `Kind::Enrichment` source, listed or not (the torrent cache is one). A
///   section-only claim from one that isn't listed is refused, never stored
///   as a find, since its answers aren't finds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EnrichSources {
    pub listed: u64,
    pub kind: u64,
}

impl EnrichSources {
    /// The adult-enrichment sources among registered `(id, manifest)`
    /// pairs: those whose manifest id the host listed as an
    /// [`AdultEnrichSource`] (`PipelineConfig::adult_enrichers`), of kind
    /// `Enrichment`. The kind alone isn't enough: the torrent cache is that
    /// kind too, and it must not attach adult sections (ENR-1c).
    ///
    /// **An adult-enrichment source is never always adult.** Its matches
    /// are answers about stored torrents, not finds, so they never set its
    /// bit on a torrent and its mask would never apply.
    /// [`AdultEnrichSource::new`] refuses such a plugin, so none can run; a
    /// listed manifest that claims both is refused here too, and is a bug in
    /// debug builds.
    pub fn of<'a>(
        registered: impl IntoIterator<Item = (SourceId, &'a Manifest)>,
        listed: &[&str],
    ) -> EnrichSources {
        registered
            .into_iter()
            .filter(|(_, m)| {
                debug_assert!(
                    !(listed.contains(&m.id) && m.always_adult),
                    "an adult-enrichment source can't be always adult: {}",
                    m.id
                );
                m.is(lodestar_sources::Kind::Enrichment)
            })
            .fold(EnrichSources::default(), |set, (id, m)| EnrichSources {
                listed: set.listed
                    | if listed.contains(&m.id) && admitted(m) {
                        source_bit(id)
                    } else {
                        0
                    },
                kind: set.kind | source_bit(id),
            })
    }

    /// `bits` listed (and so of the kind).
    pub fn listed(bits: u64) -> EnrichSources {
        EnrichSources {
            listed: bits,
            kind: bits,
        }
    }

    /// A listed adult-enrichment source: it may attach sections.
    pub fn has(self, source: SourceId) -> bool {
        self.listed & source_bit(source) != 0
    }

    /// A registered `Kind::Enrichment` source, listed or not.
    pub fn of_kind(self, source: SourceId) -> bool {
        self.kind & source_bit(source) != 0
    }

    /// No adult-enrichment source is listed.
    pub fn is_empty(self) -> bool {
        self.listed == 0
    }
}

/// Whether `manifest`'s consent condition holds now (Account: its required
/// credentials stored, SRC-4), as the gate judges it before a lookup
/// ([`check_with`]) and the writer again before it stores an answer
/// ([`EnricherConsent`]). Blocking: reads the store.
pub fn consent_met(
    store: &Store,
    manifest: &Manifest,
    credentials: &[lodestar_sources::consent::CredentialSpec],
) -> Result<bool, lodestar_store::Error> {
    Ok(consent_holds(
        manifest,
        credentials,
        store.source_consent(manifest.id)?.as_deref(),
        &store.source_secret_names(manifest.id)?,
    ))
}

/// [`consent_met`] from what the store holds for the plugin: its consent
/// record and its stored credential names (`need_in_with`'s reads). The
/// writer judges it inside the transaction that stores an answer
/// (`Store::put_claims_at_consented`).
pub fn consent_holds(
    manifest: &Manifest,
    credentials: &[lodestar_sources::consent::CredentialSpec],
    record: Option<&str>,
    names: &[String],
) -> bool {
    let ack = record.and_then(lodestar_sources::consent::Ack::decode);
    lodestar_sources::consent::need_with(manifest, credentials, ack.as_ref(), names).is_none()
}

/// What the writer needs to judge each listed adult-enrichment source's
/// consent again when it stores an answer (ENR-G): withdrawing consent
/// between a lookup and its write must store nothing. A listed source it
/// doesn't know fails closed.
#[derive(Debug, Clone, Default)]
pub struct EnricherConsent(
    Arc<
        [(
            SourceId,
            Manifest,
            &'static [lodestar_sources::consent::CredentialSpec],
        )],
    >,
);

impl EnricherConsent {
    /// The listed ones among registered `(id, manifest, credentials)`.
    pub fn of<'a>(
        registered: impl IntoIterator<
            Item = (
                SourceId,
                &'a Manifest,
                &'static [lodestar_sources::consent::CredentialSpec],
            ),
        >,
        enrichers: EnrichSources,
    ) -> EnricherConsent {
        EnricherConsent(
            registered
                .into_iter()
                .filter(|(id, ..)| enrichers.has(*id))
                .map(|(id, m, c)| (id, m.clone(), c))
                .collect(),
        )
    }

    /// `source`'s consent condition holds now ([`consent_met`]); false for
    /// a source it doesn't know.
    pub fn met(&self, store: &Store, source: SourceId) -> Result<bool, lodestar_store::Error> {
        match self.get(source) {
            Some((m, c)) => consent_met(store, m, c),
            None => Ok(false),
        }
    }

    /// `source`'s manifest and declared credentials, if it's listed.
    pub fn get(
        &self,
        source: SourceId,
    ) -> Option<(
        &Manifest,
        &'static [lodestar_sources::consent::CredentialSpec],
    )> {
        self.0
            .iter()
            .find(|(id, ..)| *id == source)
            .map(|(_, m, c)| (m, *c))
    }
}

/// A manifest whose source may attach adult sections: an enrichment
/// source that isn't always adult.
pub(crate) fn admitted(m: &Manifest) -> bool {
    m.is(lodestar_sources::Kind::Enrichment) && !m.always_adult
}

fn source_bit(source: SourceId) -> u64 {
    1u64.checked_shl(u32::from(source.get())).unwrap_or(0)
}

/// What the gate needs from outside the store. The host implements it.
pub trait Switches: Send + Sync {
    /// "Show adult content" (§20.9). Nothing is looked up while it's off
    /// (Q11).
    fn show_adult(&self) -> bool;
    /// The plugin's egress kill switch has tripped (SRC-5): its route is
    /// down, so nothing may be sent through it.
    fn kill_switch_tripped(&self) -> bool;
}

/// Everything the gate looks at for one item. [`eligible`] decides from
/// this alone.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Gate {
    /// "Show adult content" is on.
    pub show_adult: bool,
    /// The plugin's egress kill switch has tripped.
    pub kill_switch_tripped: bool,
    /// The plugin's source is enabled.
    pub source_enabled: bool,
    /// Its consent condition holds (Account: credentials stored, SRC-4).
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
    /// (BEP 27).
    pub private_source: bool,
    /// Classified Adult, or found by an always-adult source (and you
    /// haven't said Not adult).
    pub adult: bool,
    /// Its stored classification is marked to be redone (a rules change,
    /// or a newer parser): until the backfill reaches it, its type may be
    /// stale, so it waits.
    pub pending: bool,
}

/// Why an item may not be looked up.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Ineligible {
    AdultHidden,
    KillSwitch,
    SourceOff,
    NoConsent,
    NotStored,
    Held,
    Filtered,
    PrivateSource,
    NotAdult,
    Pending,
    /// Eligible, but there's nothing to send in the plugin's form (no
    /// name, or no parsed title).
    NoQuery,
}

/// The eligibility rule (plan Q2): `Ok` only when every condition holds.
/// The never-rules come first, so a reason is always the strictest.
pub fn eligible(g: &Gate) -> Result<(), Ineligible> {
    let checks = [
        (!g.show_adult, Ineligible::AdultHidden),
        (g.kill_switch_tripped, Ineligible::KillSwitch),
        (!g.source_enabled, Ineligible::SourceOff),
        (!g.consent_met, Ineligible::NoConsent),
        (!g.stored, Ineligible::NotStored),
        (g.held, Ineligible::Held),
        (g.filtered, Ineligible::Filtered),
        (g.private_source, Ineligible::PrivateSource),
        (!g.adult, Ineligible::NotAdult),
        (g.pending, Ineligible::Pending),
    ];
    match checks.into_iter().find(|(fails, _)| *fails) {
        Some((_, why)) => Err(why),
        None => Ok(()),
    }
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
    pub form: QueryForm,
    pub adult: AdultSources,
    pub switches: &'a dyn Switches,
}

impl std::fmt::Debug for GateCtx<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GateCtx")
            .field("plugin", &self.manifest.id)
            .field("source", &self.source)
            .field("form", &self.form)
            .field("adult", &self.adult)
            .finish_non_exhaustive()
    }
}

/// The gate, for torrent `id`: every fact [`eligible`] needs, read now,
/// then the query in the plugin's form. Every lookup goes through it. The
/// plugin-wide conditions are read first; while one fails, nothing is
/// read about the item.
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
/// ([`lodestar_sources::consent::need_with`]). Consent is one condition
/// of several: Show adult content, the kill switch, the source's state
/// and the per-item ones still apply whatever it says.
pub fn check_with(
    store: &mut Store,
    engine: &Engine,
    ctx: GateCtx<'_>,
    credentials: &[lodestar_sources::consent::CredentialSpec],
    id: i64,
    now: i64,
) -> Result<Result<Candidate, Ineligible>, lodestar_store::Error> {
    let mut g = Gate {
        show_adult: ctx.switches.show_adult(),
        kill_switch_tripped: ctx.switches.kill_switch_tripped(),
        ..Gate::default()
    };
    if g.show_adult && !g.kill_switch_tripped {
        g.source_enabled = store
            .sources()?
            .iter()
            .any(|s| s.id == ctx.source && s.state == SourceState::Enabled);
        g.consent_met = consent_met(store, ctx.manifest, credentials)?;
    }
    let item_wide = Gate {
        stored: true,
        adult: true,
        ..g
    };
    if let Err(why) = eligible(&item_wide) {
        return Ok(Err(why));
    }
    // An unverified item's id isn't a torrent's: not stored.
    let (Some(row), Some(hashes)) = (store.torrent_any(id)?, store.torrent_swarm_hashes(id)?)
    else {
        return Ok(Err(Ineligible::NotStored));
    };
    // A partial import's file list came from another indexer's database,
    // not from metadata that hashed to the key: not verified (stricter).
    g.stored = row.flags & flags::FILES_PARTIAL == 0;
    g.private_source = row.flags & flags::PRIVACY != 0;
    g.held =
        store.held_among(&hashes)?.into_iter().any(|h| h) || engine.blocked_hash(&hashes).is_some();
    let own = store.correction(id)?;
    let stored_adult = store.content_type(id)? == Some(ContentType::Adult.code());
    let not_adult = own.is_some_and(|c| c.adult == Some(false));
    g.adult = stored_adult || (ctx.adult.any(row.sources) && !not_adult);
    g.filtered = row.flags & (flags::HIDDEN | flags::UNSERVED) != 0;
    g.pending = store
        .enrichment(id)?
        .is_none_or(|e| e.version != ENRICHMENT_VERSION);
    // Cheap reasons first: the judgement below is only for an item that
    // could otherwise go.
    if let Err(why) = eligible(&g) {
        return Ok(Err(why));
    }
    let Some(tree) = crate::enrich::stored_files(store, id)? else {
        return Ok(Err(Ineligible::NotStored));
    };
    let files = crate::enrich::file_infos(
        &tree.files,
        tree.encoding,
        lodestar_store::hold_sig::layout(row.piece_len, row.flags),
    );
    let class = classify_corrected(&row.name, &files, Correction::default());
    let facts = Facts {
        class: &class,
        size: row.size,
        piece_len: row.piece_len,
        flags: row.flags,
        discovered_at: row.discovered_at,
        now,
    };
    let item = Item {
        hashes: &hashes,
        name: &row.name,
        files: &files,
        content_type: class.content_type,
    };
    // As it would be judged now, as adult too (it's adult, or it isn't
    // eligible): a rule changed since it was stored can't be outrun.
    let legacy = store.legacy_encoding(id, tree.encoding)?;
    let other = Other::of(&row.name, &files, legacy);
    let (verdict, _) = crate::source_adult::judge(engine, &item, &facts, now, &other);
    g.filtered |= verdict
        .decision
        .as_ref()
        .is_some_and(|d| matches!(d.action, Action::Drop | Action::Quarantine | Action::Hide));
    if let Err(why) = eligible(&g) {
        return Ok(Err(why));
    }
    // The torrent's name alone, never with its files: with no files, the
    // parse can't take a title from a file or folder name (Q2: never the
    // files). A name that says nothing useful ("New folder", ambiguous, or
    // resolved from the files) sends nothing in either form: it can't
    // match, costs budget, and tells the service an adult item was viewed
    // (ENR-1b, runner §2.33).
    let named = classify_corrected(&row.name, &[], Correction::default());
    if named.title.ambiguous || named.title.resolved.is_some() {
        return Ok(Err(Ineligible::NoQuery));
    }
    let query = match ctx.form {
        // The torrent's own name. A single-file torrent's name is its file
        // name, which is allowed: it's the display name.
        QueryForm::Name => Query::name(&row.name),
        QueryForm::Parsed => {
            let r = Record::new(&named);
            r.release("title").and_then(|title| {
                Query::parsed(
                    r.release("site"),
                    r.release("date").and_then(ReleaseDate::parse),
                    title,
                )
            })
        }
    };
    Ok(query
        .map(|query| Candidate {
            id,
            key: row.info_hash,
            query,
        })
        .ok_or(Ineligible::NoQuery))
}

/// The runtime's limits (plan Q15).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Config {
    /// Lookups a UTC day, user interest and background together (Q15).
    pub per_day: u32,
    /// The least time between two lookups.
    pub interval: Duration,
    /// Stored torrents one background page reads.
    pub page: usize,
    /// The rest after a full background round, in seconds.
    pub rest_secs: i64,
    /// Run the background backfill. Off: opened items only.
    pub background: bool,
    /// The wait before trying again when there's nothing to do, or nothing
    /// may be looked up.
    pub idle: Duration,
}

impl Default for Config {
    fn default() -> Config {
        Config {
            per_day: BACKGROUND_PER_DAY,
            interval: MIN_INTERVAL,
            page: PAGE,
            rest_secs: ROUND_REST_SECS,
            background: true,
            idle: IDLE,
        }
    }
}

/// Counters for metrics and the status page.
#[derive(Debug, Default)]
pub struct EnrichStats {
    /// Items handed to the plugin.
    pub looked_up: AtomicU64,
    pub matched: AtomicU64,
    pub missed: AtomicU64,
    /// Lookups that failed (the plugin's error), or a match the claims
    /// limits couldn't keep.
    pub failed: AtomicU64,
    /// Items the gate refused.
    pub ineligible: AtomicU64,
    /// Lookups whose request the gate refused just before it went
    /// ([`crate::presend`]): nothing was sent, and the answer is dropped.
    pub withheld: AtomicU64,
    /// Items passed over because a fresh hit or miss is cached.
    pub cached: AtomicU64,
    /// Items the runtime finished with, whatever the outcome.
    pub done: AtomicU64,
    /// Turns where the plugin's host was held (blocked by the source, or
    /// backing off): nothing was sent or counted, and the item waited.
    pub held: AtomicU64,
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

/// [`AdultEnrichSource::new`] refused a plugin: its manifest isn't an
/// enrichment source, or says it's always adult.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NotAdmitted;

/// An adult-enrichment plugin, run as a source of its own: the pipeline
/// registers, enables and stops it like any other, gives it its kit (the
/// client behind its egress and kill switch, and its `source_state`) and
/// its emitter, under its own source id.
pub struct AdultEnrichSource {
    plugin: Arc<dyn AdultEnricher>,
    store: Arc<Mutex<Store>>,
    filter: Arc<Handle>,
    adult: AdultSources,
    switches: Arc<dyn Switches>,
    interest: tokio::sync::Mutex<mpsc::Receiver<i64>>,
    config: Config,
    /// The plugin's policy with Q15's per-request cap applied.
    policy: Policy,
    stats: Arc<EnrichStats>,
}

impl std::fmt::Debug for AdultEnrichSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AdultEnrichSource")
            .field("plugin", &self.plugin.manifest().id)
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl AdultEnrichSource {
    /// `store` is a connection of the runtime's own (it only reads, apart
    /// from its `source_state`); `filter` is the live filter; `adult` the
    /// registered always-adult sources.
    pub fn new(
        plugin: Arc<dyn AdultEnricher>,
        store: Arc<Mutex<Store>>,
        filter: Arc<Handle>,
        adult: AdultSources,
        switches: Arc<dyn Switches>,
        config: Config,
    ) -> Result<(AdultEnrichSource, Interest), NotAdmitted> {
        // Its answers aren't finds, so an always-adult mask on it would
        // never apply (ENR-1c).
        if !admitted(plugin.manifest()) {
            return Err(NotAdmitted);
        }
        let (tx, rx) = mpsc::channel(INTEREST_QUEUE);
        let policy = capped(*plugin.policy());
        let source = AdultEnrichSource {
            policy,
            plugin,
            store,
            filter,
            adult,
            switches,
            interest: tokio::sync::Mutex::new(rx),
            // Never above the owner's cap, whatever the host sets (Q15).
            config: Config {
                per_day: config.per_day.min(BACKGROUND_PER_DAY),
                // No busy loop, whatever the host sets.
                idle: config.idle.max(MIN_IDLE),
                ..config
            },
            stats: Arc::default(),
        };
        Ok((source, Interest(tx)))
    }

    pub fn stats(&self) -> Arc<EnrichStats> {
        self.stats.clone()
    }

    async fn run_inner(&self, mut ctx: SourceCtx) -> Result<(), PluginError> {
        // One run at a time holds the interest queue.
        let mut interest = self.interest.lock().await;
        let state = ctx.kit.state.clone();
        // The plugin gets the same client, and its state without the
        // runtime's keys.
        let kit = Kit {
            state: Arc::new(Guarded(state.clone())),
            http: ctx.kit.http.clone(),
            parses: ctx.kit.parses.clone(),
        };
        let mut background = Background::load(&*state).await;
        let mut last: Option<Instant> = None;
        // An opened item that arrived while the runtime waited.
        let mut waiting: Option<i64> = None;
        loop {
            if ctx.shutdown.is_requested() {
                return Ok(());
            }
            if let Some(at) = last {
                tokio::select! {
                    biased;
                    _ = ctx.shutdown.requested() => return Ok(()),
                    _ = tokio::time::sleep_until(at + self.config.interval) => {}
                }
            }
            let now = crate::unix_now();
            let next = waiting
                .take()
                .map(Ok)
                .unwrap_or_else(|| interest.try_recv());
            let (id, user) = match next {
                Ok(id) => (id, true),
                Err(_) => match self.next_background(&*state, &mut background, now).await {
                    Next::Item(id) => (id, false),
                    // A page with nothing adult: on to the next, paced so
                    // a round over a large store is a light, steady load.
                    Next::Again => {
                        tokio::select! {
                            biased;
                            _ = ctx.shutdown.requested() => return Ok(()),
                            _ = tokio::time::sleep(SCAN_PAUSE) => {}
                        }
                        continue;
                    }
                    Next::Idle => tokio::select! {
                        biased;
                        _ = ctx.shutdown.requested() => return Ok(()),
                        Some(id) = interest.recv() => (id, true),
                        _ = tokio::time::sleep(self.config.idle) => continue,
                    },
                },
            };
            let step = self.one(&mut ctx, &kit, &*state, id).await;
            let asked = matches!(step, Step::Asked);
            match step {
                Step::Asked => last = Some(Instant::now()),
                Step::Skipped => {}
                step @ (Step::Wait | Step::Spent | Step::Held(_)) => {
                    // Nothing can go now. No background item loses its
                    // place: it goes back to the front of the queue, not
                    // past the cursor. An opened item stays first in line
                    // only for the day's budget (Q15's one cap, ENR-1c), and
                    // is checked against every condition again when it's
                    // tried. One opened while a plugin-wide condition fails
                    // (Show adult content off, the kill switch, the source
                    // off or unconsented) or while the store can't answer is
                    // dropped, never sent later.
                    // A held host keeps an opened item too: nothing about
                    // the item stopped it, only the host's wait (SRC-03).
                    if !user {
                        background.queue.push_front(id);
                    } else if matches!(step, Step::Spent | Step::Held(_)) {
                        waiting = Some(id);
                    }
                    bump(&self.stats.done);
                    // A held host is waited out to the end of its hold:
                    // asked sooner, it would only be held again.
                    let wait = match step {
                        Step::Held(until) => until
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

    /// The next background id to try. [`Next::Idle`] while there's none:
    /// the day's budget is spent, the round is resting, "Show adult
    /// content" is off, or the store can't be read. A page keeps only the
    /// torrents stored as adult or found by an always-adult source, so the
    /// gate isn't asked about the rest.
    async fn next_background(
        &self,
        state: &dyn PluginState,
        bg: &mut Background,
        now: i64,
    ) -> Next {
        if let Some(id) = bg.queue.pop_front() {
            return Next::Item(id);
        }
        if !self.config.background || now < bg.resume_at || !self.switches.show_adult() {
            return Next::Idle;
        }
        if Budget::load(state, now)
            .await
            .is_none_or(|b| b.left(now, self.config.per_day) == 0)
        {
            return Next::Idle;
        }
        let store = self.store.clone();
        let (after, page, adult) = (bg.after, self.config.page.clamp(1, PAGE), self.adult);
        let read = tokio::task::spawn_blocking(move || {
            let store = store.lock().unwrap_or_else(|e| e.into_inner());
            let ids = store.ids_after(after, page)?;
            let mut keep = Vec::new();
            for &id in &ids {
                let stored_adult = store.content_type(id)? == Some(ContentType::Adult.code());
                if stored_adult
                    || (!adult.is_empty()
                        && store.torrent_any(id)?.is_some_and(|r| adult.any(r.sources)))
                {
                    keep.push(id);
                }
            }
            Ok::<_, lodestar_store::Error>((ids.last().copied(), keep))
        })
        .await;
        let Ok(Ok((last, keep))) = read else {
            return Next::Idle;
        };
        match last {
            Some(last) => bg.after = last,
            None => {
                bg.after = 0;
                bg.resume_at = now.saturating_add(self.config.rest_secs);
            }
        }
        bg.queue.extend(keep);
        if bg.queue.is_empty() {
            // Nothing on the page to try: the cursor moves past it.
            bg.save(state, bg.after).await;
        }
        match bg.queue.pop_front() {
            Some(id) => Next::Item(id),
            None if last.is_some() => Next::Again,
            None => Next::Idle,
        }
    }

    /// The plugin's consent condition holds now; false when the store
    /// can't say.
    async fn consented(&self) -> bool {
        let store = self.store.clone();
        let manifest = self.plugin.manifest().clone();
        let credentials = self.plugin.policy().credentials;
        tokio::task::spawn_blocking(move || {
            let store = store.lock().unwrap_or_else(|e| e.into_inner());
            consent_met(&store, &manifest, credentials)
        })
        .await
        .is_ok_and(|r| r.unwrap_or(false))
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
        let (form, adult) = (self.plugin.query_form(), self.adult);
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
                        form,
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

    /// One item: the cache, the gate, the host, the budget, then the
    /// plugin, whose every request asks the gate again just before it goes
    /// ([`crate::presend`]).
    async fn one(&self, ctx: &mut SourceCtx, kit: &Kit, state: &dyn PluginState, id: i64) -> Step {
        let now = crate::unix_now();
        if Cache::fresh(state, id, now).await {
            bump(&self.stats.cached);
            return Step::Skipped;
        }
        let gate: crate::presend::Gate<Candidate, Ineligible> = Arc::new(self.gate(ctx.source));
        let candidate = match gate(id, now).await {
            Ok(Ok(Ok(c))) => c,
            Ok(Ok(Err(why))) => {
                bump(&self.stats.ineligible);
                return step_for(why);
            }
            // The store couldn't say: never asked, and tried again later.
            _ => {
                bump(&self.stats.ineligible);
                return Step::Wait;
            }
        };
        // Asked again before each request, for the same item and the same
        // query: anything else (a refusal, an error, a changed query) sends
        // nothing, and the reason decides what the runtime does next.
        // Fail closed on a store error or a panic, as a plugin-wide
        // reason, so the runtime waits before trying again.
        let (kit, outcome) = crate::presend::for_item(
            kit,
            gate,
            id,
            candidate.clone(),
            crate::unix_now,
            Ineligible::NoQuery,
            Ineligible::KillSwitch,
        );
        // A held host would send nothing: the item and the day's count
        // wait for it (SRC-03). After the gate, so an item opened while a
        // plugin-wide condition fails is dropped, never kept for the hold.
        let manifest = self.plugin.manifest();
        if let Some(until) = crate::presend::held_until(&kit, manifest, Instant::now()) {
            bump(&self.stats.held);
            return Step::Held(until);
        }
        // One cap for both (plan Q15): an opened item jumps the queue, but
        // within the same day's budget (ENR-1c).
        if !Budget::take(state, now, self.config.per_day).await {
            return Step::Spent;
        }
        bump(&self.stats.looked_up);
        let lookup = tokio::select! {
            biased;
            _ = ctx.shutdown.requested() => return Step::Shutdown,
            r = self.plugin.lookup(&kit, &candidate.query) => r,
        };
        // A request the gate refused: whatever the plugin made of it, the
        // answer is dropped and nothing is cached.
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
        match lookup {
            Ok(Lookup::Match(section)) => {
                let mut claims = Claims {
                    adult: Some(section),
                    ..Claims::default()
                };
                claims.clamp();
                if claims.adult.is_none() {
                    // A section the limits can't keep is no match: and a
                    // discovery without claims would read as a sighting.
                    bump(&self.stats.failed);
                    return Step::Asked;
                }
                let found = Found::key(candidate.key, STRATEGY).with_claims(claims);
                tokio::select! {
                    biased;
                    _ = ctx.shutdown.requested() => return Step::Shutdown,
                    sent = ctx.emitter.emit(found) => if sent.is_err() { return Step::Shutdown },
                }
                bump(&self.stats.matched);
                // The writer refuses an answer whose consent was withdrawn
                // meanwhile (ENR-G): one that's no longer consented to
                // isn't cached either, so it's asked again once consent is
                // back, not a hit's lifetime later.
                if self.consented().await {
                    Cache::remember(state, id, now.saturating_add(HIT_TTL_SECS), now).await;
                }
            }
            Ok(Lookup::NoMatch) => {
                bump(&self.stats.missed);
                Cache::remember(state, id, now.saturating_add(MISS_TTL_SECS), now).await;
            }
            Err(_) => {
                bump(&self.stats.failed);
                if !outcome.sent() {
                    return self.sent_nothing(&kit, state, now).await;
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

/// What the runtime does after the gate refused for `why`.
fn step_for(why: Ineligible) -> Step {
    match why {
        Ineligible::AdultHidden
        | Ineligible::KillSwitch
        | Ineligible::SourceOff
        | Ineligible::NoConsent => Step::Wait,
        _ => Step::Skipped,
    }
}

/// [`check_with`]'s answer, as the gate's call hands it back.
type Gated =
    Result<Result<Result<Candidate, Ineligible>, lodestar_store::Error>, tokio::task::JoinError>;

enum Next {
    Item(i64),
    /// A page was read but held nothing to try: read the next.
    Again,
    Idle,
}

enum Step {
    /// The plugin was called: the next lookup waits the interval.
    Asked,
    /// This item isn't looked up.
    Skipped,
    /// Nothing may be looked up now (a plugin-wide condition, or the store
    /// can't answer): wait. An opened item is dropped.
    Wait,
    /// The day's budget is spent, or its count can't be written (fail
    /// closed): wait, keeping the item's place, an opened one included.
    Spent,
    /// The plugin's host is held until then (blocked by the source, or
    /// backing off): nothing was sent or counted. Wait for it, keeping the
    /// item's place, an opened one included (SRC-03).
    Held(Instant),
    Shutdown,
}

impl SourcePlugin for AdultEnrichSource {
    fn manifest(&self) -> &Manifest {
        self.plugin.manifest()
    }

    fn policy(&self) -> &Policy {
        &self.policy
    }

    fn run(&self, ctx: SourceCtx) -> BoxFuture<'_, Result<(), PluginError>> {
        Box::pin(self.run_inner(ctx))
    }
}

/// `p` with its per-host rate held to Q15's one request a second and no
/// burst, so the host's limiter enforces the cap per request, however
/// many requests one lookup makes.
pub fn capped(mut p: Policy) -> Policy {
    p.caps.per_host.interval = p.caps.per_host.interval.max(MIN_INTERVAL);
    p.caps.per_host.burst = 1;
    p
}

/// The plugin's view of its `source_state`: everything but the runtime's
/// own keys under [`RUNTIME_PREFIX`], which it can neither read nor
/// write, so a plugin can't reset the caps or caches.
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

const CURSOR_KEY: &str = "enr1/cursor";
const BUDGET_KEY: &str = "enr1/budget";

fn i64_at(b: &[u8], at: usize) -> Option<i64> {
    Some(i64::from_be_bytes(b.get(at..at + 8)?.try_into().ok()?))
}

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

/// The day's lookups (Q15), counted per UTC day: every lookup, user
/// interest and background alike.
struct Budget {
    day: i64,
    used: u32,
}

impl Budget {
    /// The stored budget, normalised to `now`'s UTC day. `None` when it
    /// can't be read: a budget that can't be read is spent (fail closed).
    ///
    /// A stored day later than today (the clock was ahead, and stepped
    /// back) becomes today with its count, and is written back at once,
    /// whether or not a lookup is taken. So a budget spent on a future day
    /// is never spent until that day: it's today's, and the next day starts
    /// fresh (#502 review).
    async fn load(state: &dyn PluginState, now: i64) -> Option<Budget> {
        let v = state.get(BUDGET_KEY).await.ok()?.unwrap_or_default();
        let today = now.div_euclid(86_400);
        let b = Budget {
            day: i64_at(&v, 0).unwrap_or(i64::MIN),
            used: v
                .get(8..12)
                .and_then(|b| b.try_into().ok())
                .map_or(0, u32::from_be_bytes),
        };
        if b.day <= today {
            return Some(b);
        }
        let b = Budget {
            day: today,
            used: b.used,
        };
        // Best effort: read again, it's normalised again.
        let _ = state.set(BUDGET_KEY, b.encode()).await;
        Some(b)
    }

    fn encode(&self) -> Vec<u8> {
        let mut v = self.day.to_be_bytes().to_vec();
        v.extend(self.used.to_be_bytes());
        v
    }

    /// What's left on `now`'s UTC day, of a budget [`load`](Self::load)
    /// normalised.
    fn left(&self, now: i64, per_day: u32) -> u32 {
        if self.day == now.div_euclid(86_400) {
            per_day.saturating_sub(self.used)
        } else {
            per_day
        }
    }

    /// Takes one lookup from today's budget. False when it's spent, or the
    /// count can't be read or written: then the lookup isn't made and the
    /// caller holds the item (`Step::Spent`, fail closed).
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

/// Hits and misses (Q15), in [`BUCKETS`] `source_state` values keyed by
/// torrent id: each entry is the id and when it expires, so a bucket holds
/// [`PER_BUCKET`] entries and the whole cache about half a million, well
/// past what the daily caps can fill within the hit lifetime.
struct Cache;

/// Cache buckets: an eighth of a plugin's 1,024 state keys.
pub const BUCKETS: i64 = 128;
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

    /// Caches `id` until `expires`, dropping expired entries and, in a full
    /// bucket, the ones that expire soonest. Best effort.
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
        proptest::collection::vec(any::<bool>(), 10).prop_map(|b| Gate {
            show_adult: b[0],
            kill_switch_tripped: b[1],
            source_enabled: b[2],
            consent_met: b[3],
            stored: b[4],
            held: b[5],
            filtered: b[6],
            private_source: b[7],
            adult: b[8],
            pending: b[9],
        })
    }

    proptest! {
        /// Eligible exactly when every condition holds: no never-rule can
        /// be outweighed by the others.
        #[test]
        fn eligible_only_when_every_condition_holds(g in gate()) {
            let all = g.show_adult
                && !g.kill_switch_tripped
                && g.source_enabled
                && g.consent_met
                && g.stored
                && !g.held
                && !g.filtered
                && !g.private_source
                && g.adult
                && !g.pending;
            prop_assert_eq!(eligible(&g).is_ok(), all);
        }
    }

    #[test]
    fn only_a_match_skips_the_harvest() {
        let key = InfoHash([1; 20]);
        let source = SourceId::new(3).unwrap();
        let d = |found: Found| lodestar_sources::Discovery {
            source,
            found,
            at: 0,
            reply: false,
        };
        let section = Claims {
            adult: Some(lodestar_sources::claims::AdultEnrichment::new("1")),
            ..Claims::default()
        };
        let named = Claims {
            name: Some("n".into()),
            ..Claims::default()
        };
        let enr = EnrichSources::listed(1 << source.get());
        let m = d(Found::key(key, STRATEGY).with_claims(section.clone()));
        assert!(is_match(&m, enr));
        // Another source sending a section is still harvested.
        assert!(!is_match(&m, EnrichSources::default()));
        // An unlisted enrichment source's answer isn't a find either.
        let unlisted = EnrichSources {
            listed: 0,
            kind: 1 << source.get(),
        };
        assert!(is_match(&m, unlisted));
        // With other claims, the cache's claims are a find: harvested.
        let with_name = Claims {
            name: Some("n".into()),
            ..section.clone()
        };
        let named_section = d(Found::key(key, STRATEGY).with_claims(with_name));
        assert!(!is_match(&named_section, unlisted));
        assert!(
            is_match(&named_section, enr),
            "a listed source's is a match"
        );
        assert!(!is_match(
            &d(Found::key(key, STRATEGY).with_claims(named)),
            enr
        ));
        assert!(!is_match(&d(Found::key(key, STRATEGY)), enr));
        // The writer's gate doesn't read the strategy code, so neither does
        // this: a section from a listed adult-enrichment source is a match.
        assert!(is_match(&d(Found::key(key, 0).with_claims(section)), enr));
    }

    /// Only listed adult-enrichment plugins are enrichment sources: an
    /// unlisted source of the same kind (the torrent cache) isn't.
    #[test]
    fn enrichment_sources_are_the_listed_adult_enrichers() {
        let mut m = lodestar_sources::Manifest {
            id: "x",
            name: "x",
            version: "1",
            kinds: &[lodestar_sources::Kind::Enrichment],
            networks: &[],
            endpoints: &[],
            risk: lodestar_sources::Risk::Low,
            consent: lodestar_sources::Consent::Account,
            default_priority: lodestar_sources::Priority::Normal,
            enabled_by_default: false,
            always_adult: false,
            finds_private: false,
        };
        let a = SourceId::new(2).unwrap();
        let b = SourceId::new(5).unwrap();
        let feed = lodestar_sources::Manifest {
            kinds: &[lodestar_sources::Kind::Discovery],
            ..m.clone()
        };
        m.id = "y";
        let c = SourceId::new(7).unwrap();
        let cache = lodestar_sources::Manifest {
            id: "torrent-cache",
            ..m.clone()
        };
        let set = EnrichSources::of([(a, &m), (b, &feed), (c, &cache)], &["y", "x"]);
        assert!(set.has(a) && !set.has(b), "listed and of the kind");
        assert!(!set.has(c), "the kind alone isn't enough");
        assert!(set.of_kind(a) && set.of_kind(c) && !set.of_kind(b));
        // Listing a feed doesn't make it one either.
        assert!(!EnrichSources::of([(b, &feed)], &["y"]).has(b));
        assert!(!EnrichSources::of([(a, &m)], &[]).has(a), "none listed");
        assert!(!EnrichSources::default().has(a));
        // Enrichment and always adult together is refused.
        let both = lodestar_sources::Manifest {
            always_adult: true,
            finds_private: false,
            ..m.clone()
        };
        assert!(admitted(&m) && !admitted(&both) && !admitted(&feed));
    }

    /// Registering an enrichment source that's always adult is a bug.
    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "can't be always adult")]
    fn an_always_adult_enrichment_source_is_a_bug() {
        let m = lodestar_sources::Manifest {
            id: "both",
            name: "both",
            version: "1",
            kinds: &[lodestar_sources::Kind::Enrichment],
            networks: &[],
            endpoints: &[],
            risk: lodestar_sources::Risk::Low,
            consent: lodestar_sources::Consent::Account,
            default_priority: lodestar_sources::Priority::Normal,
            enabled_by_default: false,
            always_adult: true,
            finds_private: false,
        };
        let _ = EnrichSources::of([(SourceId::new(2).unwrap(), &m)], &["both"]);
    }

    /// Consent is one condition of several (X-consent-gate-lift): an
    /// Overlay source with an accepted acknowledgement of the current text
    /// still offers nothing adult while Show adult content is off, or while
    /// its kill switch is tripped. An Account source is judged against its
    /// declared credentials.
    #[test]
    fn consent_never_bypasses_show_adult_or_the_kill_switch() {
        use lodestar_filter::{Core, CsList, Lists, Switches as FilterSwitches, TermSet};
        use lodestar_sources::consent::{Ack, CredentialKind, CredentialSpec};
        use lodestar_sources::{Consent, Endpoint, Kind, Priority, Risk};

        struct Flags(bool, bool);
        impl Switches for Flags {
            fn show_adult(&self) -> bool {
                self.0
            }
            fn kill_switch_tripped(&self) -> bool {
                self.1
            }
        }
        let manifest = |id, consent| Manifest {
            id,
            name: id,
            version: "1",
            kinds: &[Kind::Enrichment],
            networks: &[],
            endpoints: &[Endpoint {
                protocol: "https",
                host: "overlay.example",
            }],
            risk: Risk::High,
            consent,
            default_priority: Priority::Normal,
            enabled_by_default: false,
            always_adult: false,
            finds_private: false,
        };
        let overlay = manifest("ovl", Consent::Overlay);
        let account = manifest("acct", Consent::Account);
        let engine = Engine::new(Core::new(
            Lists {
                sexual: TermSet::of(&["lexa"]),
                child_roles: TermSet::of(&["rolea"]),
                codes: TermSet::of(&["codex"]),
            },
            CsList::default(),
            FilterSwitches::default(),
        ));
        let mut store = Store::open_in_memory(lodestar_store::StoreConfig::default()).unwrap();
        let ovl = store
            .register_source_as("ovl", "1", SourceState::Disabled, 0)
            .unwrap();
        store
            .enable_source(ovl, Some(&Ack::of(&overlay).encode()))
            .unwrap();
        let acct = store
            .register_source_as("acct", "1", SourceState::Disabled, 0)
            .unwrap();
        store
            .update_source_secrets(acct, &[("other", b"sealed")], &[], None)
            .unwrap();
        store.enable_source(acct, None).unwrap();
        const SPEC: &[CredentialSpec] = &[CredentialSpec {
            name: "api_key",
            label: "API key",
            kind: CredentialKind::Secret,
            required: true,
        }];
        // No torrent 1 is stored: a gate that gets past the plugin-wide
        // conditions says so, which shows consent held.
        let mut at = |m: &Manifest, source, spec: &[CredentialSpec], flags: Flags| {
            let ctx = GateCtx {
                manifest: m,
                source,
                form: QueryForm::Name,
                adult: AdultSources::default(),
                switches: &flags,
            };
            check_with(&mut store, &engine, ctx, spec, 1, 0)
                .unwrap()
                .err()
        };
        assert_eq!(
            at(&overlay, ovl, &[], Flags(false, false)),
            Some(Ineligible::AdultHidden)
        );
        assert_eq!(
            at(&overlay, ovl, &[], Flags(true, true)),
            Some(Ineligible::KillSwitch)
        );
        assert_eq!(
            at(&overlay, ovl, &[], Flags(true, false)),
            Some(Ineligible::NotStored),
            "consent held"
        );
        // An undeclared name stored doesn't meet a declared spec.
        assert_eq!(
            at(&account, acct, SPEC, Flags(true, false)),
            Some(Ineligible::NoConsent)
        );
        assert_eq!(
            at(&account, acct, &[], Flags(false, false)),
            Some(Ineligible::AdultHidden)
        );
    }

    #[test]
    fn the_strictest_reason_comes_first() {
        let g = Gate {
            held: true,
            private_source: true,
            ..Gate::default()
        };
        assert_eq!(eligible(&g), Err(Ineligible::AdultHidden));
        let g = Gate {
            show_adult: true,
            source_enabled: true,
            consent_met: true,
            stored: true,
            held: true,
            adult: true,
            ..Gate::default()
        };
        assert_eq!(eligible(&g), Err(Ineligible::Held));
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
        // Expired entries make room when the bucket is written again.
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
        assert!(Cache::fresh(&s, PER_BUCKET as i64 * BUCKETS, 1).await);
    }

    #[tokio::test]
    async fn the_daily_budget_resets_each_day() {
        let s = MemoryState::new();
        let day = 20_000 * 86_400;
        assert!(Budget::take(&s, day, 2).await);
        assert!(Budget::take(&s, day + 5, 2).await);
        assert!(!Budget::take(&s, day + 10, 2).await);
        assert_eq!(
            Budget::load(&s, day + 10).await.unwrap().left(day + 10, 2),
            0
        );
        assert!(Budget::take(&s, day + 86_400, 2).await);
        assert_eq!(
            Budget::load(&s, day + 86_400)
                .await
                .unwrap()
                .left(day + 86_400, 2),
            1
        );
    }

    /// The clock stepping back across UTC midnight keeps the count: no
    /// fresh budget on the day it's read, and the stored day becomes today.
    #[tokio::test]
    async fn a_clock_step_back_keeps_the_count() {
        let s = MemoryState::new();
        let day = 20_000 * 86_400;
        assert!(Budget::take(&s, day + 10, 2).await);
        assert!(Budget::take(&s, day + 20, 2).await);
        // Back to yesterday: still spent, and the day is rewritten.
        assert!(!Budget::take(&s, day - 5, 2).await);
        let b = Budget::load(&s, day - 5).await.unwrap();
        assert_eq!((b.day, b.used), (day.div_euclid(86_400) - 1, 2));
    }

    /// A budget spent on a far-future day isn't spent until that day: the
    /// real next day starts fresh (#502 review).
    #[tokio::test]
    async fn a_future_day_never_holds_the_budget() {
        let s = MemoryState::new();
        let today = 20_000 * 86_400;
        let future = today + 3_000 * 86_400;
        assert!(Budget::take(&s, future, 2).await);
        assert!(Budget::take(&s, future + 1, 2).await);
        // Back to the real day: it's today's, so today's spent...
        assert!(!Budget::take(&s, today + 10, 2).await);
        // ...and the real next day has its whole cap.
        let next = today + 86_400;
        assert_eq!(Budget::load(&s, next).await.unwrap().left(next, 2), 2);
        assert!(Budget::take(&s, next, 2).await);
    }

    /// A budget that can't be read is spent: nothing is looked up.
    #[tokio::test]
    async fn an_unreadable_budget_is_spent() {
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
}
