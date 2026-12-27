//! `/torrents/{hash}`: one torrent's details and its file list. Display
//! data comes from SQLite, not the index (§8).

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use tokio::time::Instant;

use axum::extract::{Extension, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use lodestar_metainfo::{FileAttrs, InfoHash, Text};
use lodestar_search::flag_names;
use lodestar_search::query::Network;
use lodestar_store::claims::{AdultEnrichment as StoredMatch, Claims, MAX_FILES, MAX_NAME};
use lodestar_store::unverified::StoredClaims;
use lodestar_store::{FileTree, MAX_SOURCES, SourceId, Store, TorrentRow, flags as store_flags};
use tokio::sync::OnceCell;
use utoipa::OpenApi;

use crate::auth::Access;
use crate::dto::error::ErrorEnvelope;
use crate::dto::ops::{ConsentClass, SourceAttribution};
use crate::dto::search::{HitSource, SearchHit};
use crate::dto::torrents::{
    AdultEnrichment, ClaimDifferences, ClaimedNumber, ClaimedText, EnrichmentSource, FileEntry,
    FilesPage, FilesQuery, Identification, IdentifiedAs, IdentifiedId, IdentifiedTitle, Provenance,
    ProvenanceSource, TorrentDetail,
};
use crate::error::{ApiError, ApiResult, internal};
use crate::extract::{ClientIp, Path, Query, same_origin_json};
use crate::ops::OpsApi;
use crate::swarm::{Detail, Summary};
use crate::{ApiState, auth, swarm};

/// This module's half of `/openapi.json`.
#[derive(OpenApi)]
#[openapi(paths(detail, files, opened))]
pub(crate) struct ApiDoc;

/// Files in the detail response; more via `/files` (§9).
pub const DETAIL_FILES: usize = 500;
const MAX_FILES_PAGE: usize = 1000;

/// Takes an API key with the `search` scope too (APISEC-01): a torrent
/// a key's search wouldn't show is `404 torrent_not_found` to it.
pub fn routes() -> Router<ApiState> {
    auth::key_or_session(
        Router::new()
            .route("/torrents/{hash}", get(detail))
            .route("/torrents/{hash}/files", get(files)),
        crate::keys::scope::SEARCH,
    )
    // A person's alone: an app with a key opens nothing.
    .merge(auth::protected(
        Router::new().route("/torrents/{hash}/opened", post(opened)),
    ))
}

pub(crate) fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub(crate) fn parse_hash(s: &str) -> ApiResult<InfoHash> {
    let bad = || {
        ApiError::bad_request("bad_hash", "Expected a 40-character hex info hash.").field("hash")
    };
    if s.len() != 40 {
        return Err(bad());
    }
    let mut out = [0u8; 20];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(s.get(2 * i..2 * i + 2).ok_or_else(bad)?, 16).map_err(|_| bad())?;
    }
    Ok(InfoHash(out))
}

/// Who a provenance answer is for (§18.7). Private sources' names and
/// claims go to the admin session only: never to an API key or feed
/// token, and so never to Torznab, feeds, exports or any public route.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Viewer {
    /// The signed-in browser, or the trusted proxy's user.
    Admin,
    /// Anyone else: an API key or a feed token.
    Public,
}

impl Viewer {
    /// From the request's [`Access`], which [`auth::protected`] and
    /// [`auth::key_or_session`] both put there. A request without one
    /// (a handler called as a function, or mounted without a guard)
    /// fails closed: it's public.
    pub(crate) fn of(access: Option<&Access>) -> Viewer {
        match access {
            Some(Access::Session) => Viewer::Admin,
            None | Some(Access::Key { .. } | Access::Feed { .. }) => Viewer::Public,
        }
    }
}

/// A source plugin of this build, as provenance shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PluginName {
    pub name: String,
    /// Its consent class isn't `account` (§18.7: Prowlarr, Jackett,
    /// private-tracker announces and your own clients are), and its
    /// manifest doesn't say its finds are private (Sonarr and Radarr
    /// webhooks), and it isn't purged or being purged. Its results may be
    /// public.
    pub public: bool,
    /// The hosts its manifest contacts, as `protocol://host`: the only
    /// places an adult-enrichment link of its may point.
    pub endpoints: Vec<String>,
    /// Everything it finds is Adult (its manifest's `always_adult`).
    pub always_adult: bool,
    /// What its service asks to be credited with, from its plugin's own
    /// terms as the host lists them (ENR-terms-api).
    pub attribution: Option<SourceAttribution>,
}

/// Display names and privacy by manifest id.
pub(crate) type PluginNames = HashMap<String, PluginName>;

/// How long a failed listing is kept before a request asks again, so a
/// pipeline whose `sources()` keeps failing takes the writer's lock at
/// most once per this, not once per request. Meanwhile every source
/// shows by plugin id and counts as private (a public caller sees none).
const NAMES_RETRY: Duration = Duration::from_secs(5);

/// How long a listing may take before it counts as failed, so a
/// `sources()` that hangs (the writer's lock held elsewhere) holds up
/// each search with a viewer for at most this, then backs off.
const NAMES_TIMEOUT: Duration = Duration::from_secs(10);

/// One pipeline's names: listed once, single-flight. Manifests are fixed
/// for the life of the process, so a listing that succeeds is kept for
/// good; one that fails, times out or panics is retried after `retry`.
#[derive(Debug)]
struct NamesSlot {
    names: OnceCell<Arc<PluginNames>>,
    /// When the last listing failed. The listing holds it until it has
    /// an answer, so the requests that arrive meanwhile wait for that
    /// answer rather than each listing again.
    failed: Arc<tokio::sync::Mutex<Option<Instant>>>,
    retry: Duration,
    timeout: Duration,
}

impl NamesSlot {
    fn new(retry: Duration, timeout: Duration) -> NamesSlot {
        NamesSlot {
            names: OnceCell::new(),
            failed: Arc::new(tokio::sync::Mutex::new(None)),
            retry,
            timeout,
        }
    }

    /// The names, from `list` at most once at a time; empty while the
    /// last listing failed less than `retry` ago.
    async fn get<F, Fut>(self: &Arc<Self>, list: F) -> Arc<PluginNames>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Option<PluginNames>> + Send + 'static,
    {
        if let Some(names) = self.names.get() {
            return names.clone();
        }
        let failed = self.failed.clone().lock_owned().await;
        // Listed while this request waited.
        if let Some(names) = self.names.get() {
            return names.clone();
        }
        if failed.is_some_and(|at| at.elapsed() < self.retry) {
            return Arc::default();
        }
        // Detached, with the lock: a request dropped mid-listing (its
        // client gone) leaves the listing running, `sources()`'s blocking
        // job with it, and the next request waits for its answer instead
        // of starting a second one beside it.
        let slot = self.clone();
        let listing = tokio::spawn(async move {
            let mut failed = failed;
            // Its own task, so a panic in it is a failure like any other.
            let job = tokio::spawn(list());
            let abort = job.abort_handle();
            let answer = match tokio::time::timeout(slot.timeout, job).await {
                Ok(Ok(answer)) => answer,
                Ok(Err(_panicked)) => None,
                Err(_elapsed) => {
                    abort.abort();
                    None
                }
            };
            match answer {
                Some(names) => {
                    let names = Arc::new(names);
                    // Only the holder of `failed` sets it, so this can't
                    // race another set.
                    let _ = slot.names.set(names.clone());
                    *failed = None;
                    names
                }
                None => {
                    *failed = Some(Instant::now());
                    Arc::default()
                }
            }
        });
        // Only the runtime shutting down fails this join.
        listing.await.unwrap_or_default()
    }
}

/// Each live pipeline's slot, by pointer.
type NamesCache = Vec<(Weak<dyn OpsApi>, Arc<NamesSlot>)>;
static PLUGIN_NAMES: Mutex<NamesCache> = Mutex::new(Vec::new());

/// The plugins of this build by manifest id; empty when no pipeline is
/// served or it couldn't list them (then every source shows by id and
/// counts as private, so a public caller sees none).
pub(crate) async fn plugin_names(s: &ApiState) -> Arc<PluginNames> {
    let names = match s.ops.clone() {
        Some(ops) => names_for(ops).await,
        None => return Arc::default(),
    };
    // The listing is kept for the pipeline's life; a source's state is
    // read from the store each time, so one purged, or being purged,
    // since is no public source from that request on.
    let reader = s.reader.clone();
    let leaving = tokio::task::spawn_blocking(move || {
        let store = reader.lock().unwrap_or_else(|e| e.into_inner());
        leaving_sources(&store)
    })
    .await;
    match leaving {
        Ok(Ok(leaving)) => without_public(names, &leaving),
        // Unreadable: no source is public, as with no listing.
        _ => Arc::default(),
    }
}

/// The plugins of the sources that are purged, or being purged.
fn leaving_sources(store: &Store) -> lodestar_store::Result<Vec<String>> {
    let mut leaving = Vec::new();
    for row in store.sources()? {
        if row.state == lodestar_store::SourceState::Purged
            || store.source_purge_started(&row.plugin)?.is_some()
        {
            leaving.push(row.plugin);
        }
    }
    Ok(leaving)
}

/// `names` with each of `leaving` not public.
fn without_public(names: Arc<PluginNames>, leaving: &[String]) -> Arc<PluginNames> {
    if !leaving
        .iter()
        .any(|p| names.get(p).is_some_and(|n| n.public))
    {
        return names;
    }
    let mut names = (*names).clone();
    for p in leaving {
        if let Some(n) = names.get_mut(p) {
            n.public = false;
        }
    }
    Arc::new(names)
}

/// [`plugin_names`] for the pipeline `ops`, from its slot.
async fn names_for(ops: Arc<dyn OpsApi>) -> Arc<PluginNames> {
    let key = Arc::downgrade(&ops);
    let slot = {
        let mut cache = PLUGIN_NAMES.lock().unwrap_or_else(|e| e.into_inner());
        cache.retain(|(w, _)| w.strong_count() > 0);
        match cache.iter().find(|(w, _)| Weak::ptr_eq(w, &key)) {
            Some((_, slot)) => slot.clone(),
            None => {
                let slot = Arc::new(NamesSlot::new(NAMES_RETRY, NAMES_TIMEOUT));
                cache.push((key, slot.clone()));
                slot
            }
        }
    };
    slot.get(move || async move {
        let list = ops.sources().await.ok()?;
        Some(list.into_iter().map(plugin_name).collect())
    })
    .await
}

/// A listed source's name, and whether a public viewer may see it: never
/// an account's, nor one whose finds reflect your own setup (§18.7: your
/// clients, your indexers, the releases your Sonarr or Radarr grabbed),
/// even on a torrent that's also stored publicly.
fn plugin_name(src: crate::ops::Source) -> (String, PluginName) {
    let public = src.consent != ConsentClass::Account && !src.finds_private;
    (
        src.plugin,
        PluginName {
            name: src.name,
            public,
            endpoints: src.endpoints,
            always_adult: src.always_adult,
            attribution: src.attribution,
        },
    )
}

/// One registered source, as provenance shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SourceEntry {
    pub id: u8,
    pub plugin: String,
    pub name: String,
    /// See [`PluginName::public`]; `None` for a plugin this build doesn't
    /// run (or no pipeline is served), whose class isn't known: a public
    /// caller sees none of those.
    pub public: Option<bool>,
    /// Everything it finds is Adult; `None` when this build doesn't run
    /// its plugin (or no pipeline is served), whose manifest isn't known.
    pub always_adult: Option<bool>,
    /// See [`PluginName::attribution`]; `None` for a plugin this build
    /// doesn't run too.
    pub attribution: Option<SourceAttribution>,
}

/// The store's sources by id, named from [`plugin_names`].
#[derive(Debug, Clone, Default)]
pub(crate) struct Catalogue {
    by_id: Vec<Option<SourceEntry>>,
}

impl Catalogue {
    pub(crate) fn read(store: &Store, names: &PluginNames) -> lodestar_store::Result<Catalogue> {
        let mut by_id = vec![None; usize::from(MAX_SOURCES)];
        for row in store.sources()? {
            let known = names.get(&row.plugin);
            by_id[usize::from(row.id.get())] = Some(SourceEntry {
                id: row.id.get(),
                name: known.map_or_else(|| row.plugin.clone(), |n| n.name.clone()),
                public: known.map(|n| n.public),
                always_adult: known.map(|n| n.always_adult),
                attribution: known.and_then(|n| n.attribution.clone()),
                plugin: row.plugin,
            });
        }
        Ok(Catalogue { by_id })
    }

    /// A catalogue of `entries`, for tests.
    #[cfg(test)]
    pub(crate) fn of(entries: Vec<SourceEntry>) -> Catalogue {
        let mut by_id = vec![None; usize::from(MAX_SOURCES)];
        for e in entries {
            let i = usize::from(e.id);
            by_id[i] = Some(e);
        }
        Catalogue { by_id }
    }

    /// The registered sources whose every find is Adult, as a bitset over
    /// source ids: the same rule `AdultSources::of` applies to the
    /// pipeline's manifests (X-always-adult-detail-mask), read from the
    /// listing the host always serves. Only the known ones: a source
    /// whose manifest isn't known isn't in it ([`Catalogue::adult_or_unknown`]).
    pub(crate) fn always_adult_bits(&self) -> u64 {
        self.by_id
            .iter()
            .flatten()
            .filter(|e| e.always_adult == Some(true))
            .fold(0, |bits, e| {
                bits | 1u64.checked_shl(u32::from(e.id)).unwrap_or(0)
            })
    }

    /// Of `bits` (a torrent's finders), the sources that are always adult
    /// **or can't be confirmed not to be**: a bit with no registered
    /// source, or a source whose plugin this build doesn't run. For a
    /// check that must fail closed.
    pub(crate) fn adult_or_unknown(&self, bits: u64) -> u64 {
        // Covers every bit of `bits` only while a source id fits a u64's
        // bit, which is what `MAX_SOURCES` promises (`torrents.sources`).
        const _: () = assert!(MAX_SOURCES == 64);
        (0..MAX_SOURCES)
            .filter(|&id| bits & (1u64 << id) != 0)
            .filter(|&id| self.get(id).is_none_or(|e| e.always_adult != Some(false)))
            .fold(0, |out, id| out | (1u64 << id))
    }

    pub(crate) fn get(&self, id: u8) -> Option<&SourceEntry> {
        self.by_id.get(usize::from(id)).and_then(Option::as_ref)
    }

    /// The source with manifest id `plugin`.
    pub(crate) fn by_plugin(&self, plugin: &str) -> Option<&SourceEntry> {
        self.by_id.iter().flatten().find(|e| e.plugin == plugin)
    }

    /// Whether `viewer` may see the name `plugin` (a `source` facet
    /// value): always the admin; anyone else only a known public source.
    pub(crate) fn shows_plugin(&self, plugin: &str, viewer: Viewer) -> bool {
        viewer == Viewer::Admin
            || self
                .by_plugin(plugin)
                .is_some_and(|e| e.public == Some(true))
    }

    /// The ids in `bits`, the first source first, then by id.
    fn ordered(bits: u64, first: Option<SourceId>) -> impl Iterator<Item = u8> {
        let first = first.map(SourceId::get).filter(|f| bits & (1u64 << f) != 0);
        first
            .into_iter()
            .chain((0..MAX_SOURCES).filter(move |i| bits & (1u64 << i) != 0 && Some(*i) != first))
    }

    /// `row`'s sources `viewer` may see, the first first, and whether
    /// any was left out. A `private_source` torrent's are all private.
    ///
    /// Whether a source's name is shown depends on the torrent and the
    /// source's class only, so a hit and the detail view always agree; a
    /// private claim from a public source is withheld on its own
    /// ([`Catalogue::provenance`]).
    fn visible<'a>(
        &'a self,
        row: &TorrentRow,
        viewer: Viewer,
    ) -> (Vec<(&'a SourceEntry, bool)>, bool) {
        let private_item = row.flags & store_flags::PRIVATE_SOURCE != 0;
        let mut shown = Vec::new();
        let mut withheld = false;
        for id in Self::ordered(row.sources, row.first_source) {
            // A bit with no source row isn't one the store wrote.
            let Some(e) = self.get(id) else { continue };
            // Known to be private, which the admin is told.
            let private = private_item || e.public == Some(false);
            if (private || e.public.is_none()) && viewer == Viewer::Public {
                withheld = true;
            } else {
                shown.push((e, private));
            }
        }
        (shown, withheld)
    }

    /// A hit's source: the first one `viewer` may see.
    pub(crate) fn hit_source(&self, row: &TorrentRow, viewer: Viewer) -> Option<HitSource> {
        let (shown, _) = self.visible(row, viewer);
        shown.first().map(|(e, _)| HitSource {
            name: e.name.clone(),
            plugin: e.plugin.clone(),
        })
    }

    /// The detail view's provenance of `row`, from its stored claims.
    /// `closed` is what this caller may not be given under the sources'
    /// terms ([`TermsClosed`]): a public caller gets those claims left
    /// out, with `withheld` set, as for a private claim. `imported` is
    /// whether its metadata was never hashed here (another indexer's
    /// database, or a remote worker's find not yet re-verified:
    /// `search::is_import`): such a torrent isn't `verified`.
    pub(crate) fn provenance(
        &self,
        row: &TorrentRow,
        claims: &[StoredClaims],
        viewer: Viewer,
        closed: TermsClosed,
        imported: bool,
    ) -> Provenance {
        let claim_of = |id: u8| claims.iter().find(|c| c.source.get() == id);
        let (shown, mut withheld) = self.visible(row, viewer);
        let first = row.first_source.map(SourceId::get);
        let mut sources = Vec::with_capacity(shown.len());
        for (e, private) in shown {
            let stored = claim_of(e.id);
            let private_claim = stored.is_some_and(|c| c.private_source);
            let terms_closed = stored.is_some() && closed.keeps(viewer, e.id);
            // A public source's name stays; its private claim doesn't, nor
            // one its terms keep inside Lodestar (ENR-terms).
            let claim = if (private_claim || terms_closed) && viewer == Viewer::Public {
                withheld = true;
                None
            } else {
                stored
                    .and_then(|c| c.claims.as_ref())
                    .map(|c| differences(row, c))
            };
            sources.push(ProvenanceSource {
                claim,
                first: first == Some(e.id),
                first_seen_at: (first == Some(e.id)).then_some(row.discovered_at),
                id: e.id,
                name: e.name.clone(),
                plugin: e.plugin.clone(),
                // Only the admin is told a claim was private.
                private: private || (private_claim && viewer == Viewer::Admin),
            });
        }
        // Claims from a source that's no longer in the bitset (purged
        // since) aren't shown; to a public caller, nor is their existence.
        if viewer == Viewer::Public && claims.iter().any(|c| c.private_source) {
            withheld = true;
        }
        Provenance {
            network: Network::Bt.as_str().to_owned(),
            sources,
            verified: !imported,
            imported: imported.then_some(true),
            withheld,
        }
    }
}

/// Source `id`'s bit in a source bitset; 0 for an id past the set.
fn bit(id: u8) -> u64 {
    1u64.checked_shl(u32::from(id)).unwrap_or(0)
}

/// The sources whose claims a caller may not be given under their terms
/// (ENR-terms-api), read for one caller. Only [`TermsClosed::read`] makes
/// one, so the detail view can't pass "nothing closed" by mistake: the
/// admin is held to no terms and reads nothing; any other caller gets
/// [`terms_closed`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct TermsClosed {
    /// The caller it was read for.
    viewer: Viewer,
    /// For a public caller, the closed sources' bits.
    bits: u64,
}

impl TermsClosed {
    /// What `viewer` may not be given of `claims`.
    pub(crate) fn read(
        viewer: Viewer,
        store: &Store,
        claims: &[StoredClaims],
    ) -> lodestar_store::Result<TermsClosed> {
        let bits = match viewer {
            Viewer::Admin => 0,
            Viewer::Public => terms_closed(store, claims)?,
        };
        Ok(TermsClosed { viewer, bits })
    }

    /// Whether source `id`'s claims are kept from `viewer`. The admin is
    /// given everything. A public caller is kept from a closed source's,
    /// and from every source's when this was read for the admin (nothing
    /// was read for it): a mix-up fails closed.
    pub(crate) fn keeps(&self, viewer: Viewer, id: u8) -> bool {
        match viewer {
            Viewer::Admin => false,
            Viewer::Public => self.viewer != Viewer::Public || self.bits & bit(id) != 0,
        }
    }
}

/// Of the sources behind `claims`, those whose terms don't let their
/// claims leave Lodestar's own UI (ENR-terms, ENR-terms-api), as a bitset
/// over source ids: what a caller other than the admin is never given.
///
/// A claims row is governed by its source's terms when the source has a
/// terms record (a lookup plugin: everything it says is its service's
/// data), or when the row is an identification answer (a details section
/// with a match confidence, ENR-10's rule) whatever its source, since an
/// answer whose terms weren't recorded is under the strictest ones. A
/// governed row passes only when its source's record allows
/// redistribution: [`Store::redistributes`], the reader search, Torznab
/// and export already go by (ENR-11), held to `identify::may_redistribute`
/// by a property test. A missing or unreadable record doesn't.
///
/// Reads the store only for a source with a claims row, once per source.
pub(crate) fn terms_closed(store: &Store, claims: &[StoredClaims]) -> lodestar_store::Result<u64> {
    let mut closed = 0;
    for c in claims {
        let b = bit(c.source.get());
        if closed & b != 0 {
            continue;
        }
        let answer = c
            .claims
            .as_ref()
            .and_then(|s| s.details.as_deref())
            .is_some_and(|d| d.match_confidence.is_some());
        let governed = answer
            || store
                .plugin_state(c.source, lodestar_store::identify_sweep::TERMS_KEY)?
                .is_some();
        if governed && !store.redistributes(c.source)? {
            closed |= b;
        }
    }
    Ok(closed)
}

/// `s` cut to [`MAX_NAME`] bytes on a character boundary.
fn bounded(s: &str) -> String {
    let mut end = s.len().min(MAX_NAME);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_owned()
}

/// What `c` claims that `row`'s verified metadata contradicts (§18.5).
pub(crate) fn differences(row: &TorrentRow, c: &Claims) -> ClaimDifferences {
    let name = c
        .name
        .as_deref()
        .filter(|n| *n != row.name)
        .map(|n| ClaimedText {
            claimed: bounded(n),
            verified: bounded(&row.name),
        });
    let size = c.size.filter(|s| *s != row.size).map(|s| ClaimedNumber {
        claimed: s,
        verified: row.size,
    });
    let claimed = c.files.len() as u64;
    // A list cut at the limit says "at least this many".
    let cut = claimed >= MAX_FILES as u64 && row.file_count >= claimed;
    let file_count = (claimed > 0 && claimed != row.file_count && !cut).then_some(ClaimedNumber {
        claimed,
        verified: row.file_count,
    });
    ClaimDifferences {
        matches: name.is_none() && size.is_none() && file_count.is_none(),
        file_count,
        name,
        size,
    }
}

fn flags(row: &TorrentRow) -> Vec<String> {
    flag_names(row.flags).map(str::to_string).collect()
}

/// A search result row. The classification fields are filled from the
/// stored enrichment by `search::enrich`.
pub(crate) fn hit(
    row: &TorrentRow,
    score: f32,
    matched_files: Option<(Vec<u64>, u64)>,
    swarm: Summary,
) -> SearchHit {
    let (matched_files, matched_file_count) = matched_files.unzip();
    SearchHit {
        adult_kind: None,
        completed: swarm.completed,
        composition: Vec::new(),
        content_type: None,
        discovered_at: row.discovered_at,
        files: row.file_count,
        flags: flags(row),
        hash: hex(&row.info_hash.0),
        hash_v2: row.info_hash_v2.map(|h| hex(&h.0)),
        id: Some(row.id),
        junk_reasons: Vec::new(),
        junk_score: None,
        last_scrape_at: swarm.last_scrape_at,
        last_seen_at: swarm.last_seen_at,
        leechers: swarm.leechers,
        others: None,
        matched_files,
        matched_file_count,
        metadata_at: row.metadata_at,
        name: row.name.clone(),
        piece_len: row.piece_len,
        resolution: None,
        resolved_via: None,
        // As `json!` widened it.
        score: Some(f64::from(score)),
        seeders: swarm.seeders,
        seeders_approx: swarm.seeders_approx,
        size: row.size,
        source: None,
        swarm_suspect: swarm.swarm_suspect,
        title: None,
        trackers_checked: swarm.trackers_checked,
        trackers_reporting: swarm.trackers_reporting,
        verified: None,
        imported: None,
    }
}

fn file_entry(tree: &FileTree, f: &lodestar_metainfo::File) -> FileEntry {
    let path: Vec<String> = f
        .path
        .iter()
        .map(|seg| {
            Text {
                raw: seg.clone(),
                encoding: tree.encoding,
            }
            .decode()
            .into_owned()
        })
        .collect();
    let mut attrs = Vec::new();
    for (bit, name) in [
        (FileAttrs::PADDING, "padding"),
        (FileAttrs::HIDDEN, "hidden"),
        (FileAttrs::EXECUTABLE, "executable"),
        (FileAttrs::SYMLINK, "symlink"),
    ] {
        if f.attrs.contains(bit) {
            attrs.push(name.to_string());
        }
    }
    FileEntry {
        attrs,
        path: path.join("/"),
        size: f.size,
    }
}

/// Reads a torrent and its files by any swarm hash. An Adult torrent
/// while "Show adult content" is off (`adult_shown`) is a 404
/// `adult_hidden`, so a pasted hash doesn't get round the preference
/// (§20.9).
/// For [`Viewer::Public`] (an API key), a torrent its search wouldn't
/// show ([`crate::search::withheld_from_key`]) is no torrent at all:
/// the same 404 as an unknown hash, so a key can't tell it exists.
fn load(
    s: &ApiState,
    hash: &str,
    adult_shown: bool,
    viewer: Viewer,
) -> ApiResult<(TorrentRow, FileTree)> {
    let hash = parse_hash(hash)?;
    let mut store = s.reader.lock().expect("reader lock");
    let not_found = || {
        ApiError::new(
            StatusCode::NOT_FOUND,
            "torrent_not_found",
            "There's no torrent with that hash.",
        )
    };
    let id = store.find(&hash).map_err(internal)?.ok_or_else(not_found)?;
    // One the store doesn't serve is no torrent here; this is checked
    // first.
    let row = store.torrent(id).map_err(internal)?.ok_or_else(not_found)?;
    if viewer == Viewer::Public {
        let e = store.enrichment(id).map_err(internal)?;
        if crate::search::withheld_from_key(&store, &row, e.as_ref()).map_err(internal)? {
            return Err(not_found());
        }
    }
    if !adult_shown
        && store
            .enrichment(id)
            .map_err(internal)?
            .is_some_and(|e| crate::search::is_adult(&e))
    {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "adult_hidden",
            "This torrent is Adult, which is hidden: turn on Show adult content in Settings to see it.",
        ));
    }
    let tree = store.files(id).map_err(internal)?.ok_or_else(not_found)?;
    Ok((row, tree))
}

/// A torrent's parsed release attributes (the release fields its stored
/// enrichment record holds: `title`, `year`, `res`, `vcodec`, `group`,
/// …), as `/compare` and `/torrents/{hash}` both show them: each key
/// once, its values comma-joined in the record's order (`alt` repeats
/// in the record, one entry per alternative title). The one definition,
/// so a torrent reads the same in both.
pub(crate) fn release_attributes(r: &lodestar_classify::Record) -> BTreeMap<String, String> {
    let mut out: BTreeMap<String, String> = BTreeMap::new();
    for (k, v) in &r.release {
        out.entry(k.clone())
            .and_modify(|all| {
                all.push_str(", ");
                all.push_str(v);
            })
            .or_insert_with(|| v.clone());
    }
    out
}

/// The detail view: the summary, the swarm section and the first files.
#[allow(
    clippy::too_many_arguments,
    reason = "one argument per section of the body, each built by its own reader"
)]
fn detail_of(
    row: &TorrentRow,
    tree: &FileTree,
    swarm: Summary,
    more: Detail,
    provenance: Provenance,
    adult_enrichment: Option<AdultEnrichment>,
    identified_as: Option<IdentifiedAs>,
    attributes: Option<BTreeMap<String, String>>,
) -> TorrentDetail {
    TorrentDetail {
        adult_enrichment,
        attributes,
        identified_as,
        completed: swarm.completed,
        dht_peers: more.dht_peers,
        dht_seeds: more.dht_seeds,
        discovered_at: row.discovered_at,
        file_list: tree
            .files
            .iter()
            .take(DETAIL_FILES)
            .map(|f| file_entry(tree, f))
            .collect(),
        file_list_total: tree.files.len(),
        files: row.file_count,
        flags: flags(row),
        hash: hex(&row.info_hash.0),
        hash_v2: row.info_hash_v2.map(|h| hex(&h.0)),
        id: Some(row.id),
        last_scrape_at: swarm.last_scrape_at,
        last_seen_at: swarm.last_seen_at,
        leechers: swarm.leechers,
        // Empty for a v2-only torrent with no v2 hash stored: no link
        // would resolve, and the UI shows no magnet for one.
        magnet: magnet(row, usize::MAX).unwrap_or_default(),
        metadata_at: row.metadata_at,
        name: row.name.clone(),
        piece_len: row.piece_len,
        provenance,
        seeders: swarm.seeders,
        seeders_approx: swarm.seeders_approx,
        size: row.size,
        swarm_history: more.swarm_history,
        swarm_suspect: swarm.swarm_suspect,
        swarm_trackers: more.swarm_trackers,
        swarm_trend: more.swarm_trend,
        trackers_checked: swarm.trackers_checked,
        trackers_reporting: swarm.trackers_reporting,
    }
}

/// Whether the detail view treats `row` as one an adult-enrichment source
/// may know: for the admin with "Show adult content" on, stored as Adult or
/// found by an `always_adult` source unless you said Not adult (as ENR-1's
/// gate reads it), and never one a filter or the core holds back.
fn may_be_adult(
    store: &Store,
    row: &TorrentRow,
    enrichment: Option<&lodestar_store::Enriched>,
    always_adult: u64,
    adult_shown: bool,
    viewer: Viewer,
) -> lodestar_store::Result<bool> {
    if !adult_asked(adult_shown, viewer) {
        return Ok(false);
    }
    let adult = enrichment.is_some_and(crate::search::is_adult)
        || (always_adult & row.sources != 0
            && !store
                .correction(row.id)?
                .is_some_and(|c| c.adult == Some(false)));
    Ok(adult && !held_back(store, row)?)
}

/// Says that somebody opened a torrent
///
/// The detail drawer and the torrent's page send it once when they open.
/// Lodestar then asks others about that torrent, as your settings allow: the
/// trackers for its peer counts, the sources you turned on that look a
/// torrent up, and the network for the metadata of an import that isn't
/// verified yet. Loading the details asks nobody: the app also does that for
/// a result the pointer rests on.
#[utoipa::path(
    operation_id = "openTorrent",
    post,
    path = "/torrents/{hash}/opened",
    tag = "torrents",
    params(("hash" = String, Path, description = "A 40-character hex info hash.")),
    responses(
        (status = 204, description = "Always, whatever the torrent: one that's unknown, hidden or withheld answers the same and is left alone. It promises nothing."),
        (status = 400, body = ErrorEnvelope, description = "`bad_hash`."),
        (status = 401, body = ErrorEnvelope, description = "`login_required`: a session, never an API key."),
        (status = 415, body = ErrorEnvelope, description = "`unsupported_media_type`: not JSON."),
    )
)]
pub(crate) async fn opened(
    State(s): State<ApiState>,
    interest: Option<Extension<DrawerInterest>>,
    ClientIp(client): ClientIp,
    headers: HeaderMap,
    Path(hash): Path<String>,
) -> ApiResult<StatusCode> {
    same_origin_json(&headers)?;
    parse_hash(&hash)?;
    let adult_shown = s.adult.shown();
    let names = match &interest {
        Some(_) => plugin_names(&s).await,
        None => Default::default(),
    };
    let drawer_adult = interest.as_ref().map_or(0, |i| i.0.0.always_adult);
    let wanted = tokio::task::spawn_blocking(move || {
        // One that can't be shown isn't opened, and the answer doesn't say
        // which it is.
        let (row, _) = load(&s, &hash, adult_shown, Viewer::Admin).ok()?;
        if let Some(e) = &s.events {
            e.opened(row.id);
        }
        let store = s.reader.lock().expect("reader lock");
        let catalogue = Catalogue::read(&store, &names).ok()?;
        let always_adult = catalogue.always_adult_bits() | drawer_adult;
        let enrichment = store.enrichment(row.id).ok()?;
        let adult = may_be_adult(
            &store,
            &row,
            enrichment.as_ref(),
            always_adult,
            adult_shown,
            Viewer::Admin,
        );
        (adult.is_ok_and(|a| a) && lookup_wanted(&row)).then_some(row.id)
    })
    .await
    .map_err(internal)?;
    if let (Some(id), Some(Extension(interest))) = (wanted, interest) {
        interest.offer(client, id);
    }
    Ok(StatusCode::NO_CONTENT)
}

/// One torrent by any of its swarm hashes.
#[utoipa::path(
    operation_id = "getTorrent",
    get,
    path = "/torrents/{hash}",
    tag = "torrents",
    params(("hash" = String, Path, description = "A 40-character hex info hash.")),
    responses(
        (status = 200, body = TorrentDetail),
        (status = 404, body = ErrorEnvelope, description = "`torrent_not_found`, or `adult_hidden`: an Adult torrent while \"Show adult content\" is off. An API key gets `torrent_not_found` for any torrent its search wouldn't show."),
    )
)]
pub(crate) async fn detail(
    State(s): State<ApiState>,
    access: Option<Extension<Access>>,
    interest: Option<Extension<DrawerInterest>>,
    Path(hash): Path<String>,
) -> ApiResult<Json<TorrentDetail>> {
    let viewer = Viewer::of(access.as_ref().map(|a| &a.0));
    // Read once, so the 404, the section and the lookup agree.
    let adult_shown = s.adult.shown();
    let names = plugin_names(&s).await;
    // The drawer's mask, when the host installs one; the catalogue's,
    // from the manifests, always (X-always-adult-detail-mask). They should
    // agree (a host builds the drawer's from `AdultSources` over the same
    // manifests); the union keeps any extra drawer bit.
    let drawer_adult = interest.as_ref().map_or(0, |i| i.0.0.always_adult);
    let detail = tokio::task::spawn_blocking(move || {
        let (row, tree) = load(&s, &hash, adult_shown, viewer)?;
        let store = s.reader.lock().expect("reader lock");
        let summary = swarm::summary(&store, s.hot.as_deref(), &row).map_err(internal)?;
        let more = swarm::detail(&store, &summary, row.id).map_err(internal)?;
        let catalogue = Catalogue::read(&store, &names).map_err(internal)?;
        let always_adult = catalogue.always_adult_bits() | drawer_adult;
        let claims = store.torrent_claims(row.id).map_err(internal)?;
        // Only a caller other than the admin is held to the terms: the
        // admin's own UI may show every answer (ENR-terms).
        let closed = TermsClosed::read(viewer, &store, &claims).map_err(internal)?;
        let imported = crate::search::is_import(&store, &row).map_err(internal)?;
        let provenance = catalogue.provenance(&row, &claims, viewer, closed, imported);
        // Only for the admin with "Show adult content" on (§20.9), only
        // for a torrent that could be adult, and never for one a filter or
        // the core holds back.
        // Shared by the adult gate and the release attributes (`load` and
        // `identified_section` read it on their own).
        let enrichment = store.enrichment(row.id).map_err(internal)?;
        let section = if may_be_adult(
            &store,
            &row,
            enrichment.as_ref(),
            always_adult,
            adult_shown,
            viewer,
        )
        .map_err(internal)?
        {
            adult_section(&claims, &catalogue, &names)
        } else {
            None
        };
        // The finders that are always adult, or can't be confirmed not to
        // be (fail closed). `None` only when the plugins couldn't be listed
        // at all: nothing is known, so no section shows.
        let finders_adult = (!names.is_empty())
            .then(|| catalogue.adult_or_unknown(row.sources) | (drawer_adult & row.sources));
        let identified = identified_section(
            &store,
            &row,
            &claims,
            &catalogue,
            viewer,
            closed,
            finders_adult,
        )
        .map_err(internal)?;
        // The release fields as classify stored them: no parse runs here.
        // Null without a record, or with one this build can't read.
        let record = enrichment.and_then(|e| lodestar_classify::Record::decode(&e.data).ok());
        let attributes = match record {
            // The hold is a store read: only for a plugin-resolved title.
            Some(r) if r.resolved == Some(lodestar_classify::ResolvedVia::Plugin) => {
                let closed = plugin_text_closed(&row, finders_adult)
                    || swarm_held(&store, &row).map_err(internal)?;
                Some(detail_attributes(&r, closed))
            }
            Some(r) => Some(release_attributes(&r)),
            None => None,
        };
        drop(store);
        let mut detail = detail_of(
            &row, &tree, summary, more, provenance, section, identified, attributes,
        );
        // An API key's view also bounds ids.
        if viewer == Viewer::Public {
            detail.id = None;
        }
        Ok::<_, ApiError>(detail)
    })
    .await
    .map_err(internal)??;
    Ok(Json(detail))
}

/// A page of a torrent's file list.
#[utoipa::path(
    operation_id = "listTorrentFiles",
    get,
    path = "/torrents/{hash}/files",
    tag = "torrents",
    params(
        ("hash" = String, Path, description = "A 40-character hex info hash."),
        FilesQuery,
    ),
    responses(
        (status = 200, body = FilesPage),
        (status = 400, body = ErrorEnvelope, description = "`repeated_parameter` (a parameter sent more than once), `bad_parameter` (`offset` or `limit` isn't a whole number) or `bad_hash` (not a 40-character hex info hash). Each names the parameter at fault in `field` where there is one."),
        (status = 404, body = ErrorEnvelope, description = "`torrent_not_found`, or `adult_hidden`: an Adult torrent while \"Show adult content\" is off. An API key gets `torrent_not_found` for any torrent its search wouldn't show."),
    )
)]
pub(crate) async fn files(
    State(s): State<ApiState>,
    access: Option<Extension<Access>>,
    Path(hash): Path<String>,
    Query(p): Query<FilesQuery>,
) -> ApiResult<Json<FilesPage>> {
    let viewer = Viewer::of(access.as_ref().map(|a| &a.0));
    tokio::task::spawn_blocking(move || {
        let (_, tree) = load(&s, &hash, s.adult.shown(), viewer)?;
        let limit = p.limit.unwrap_or(MAX_FILES_PAGE).clamp(1, MAX_FILES_PAGE);
        let files = tree
            .files
            .iter()
            .skip(p.offset)
            .take(limit)
            .map(|f| file_entry(&tree, f))
            .collect();
        Ok(Json(FilesPage {
            files,
            offset: p.offset,
            total: tree.files.len(),
        }))
    })
    .await
    .map_err(internal)?
}

// ── Identified as (ENR-12, §6, §10.5) ───────────────────────────────────

/// The "Identified as" section of `row`'s detail: each general
/// enrichment plugin's stored answer (ENR-10), for `viewer`. `None` when
/// there's nothing to show.
///
/// - **Fails closed on always-adult finders.** `always_adult` is the
///   torrent's finders that are always adult or can't be confirmed not to
///   be ([`Catalogue::adult_or_unknown`]); any one hides the section.
///   `None` when nothing is known (the plugins couldn't be listed): no
///   section at all.
/// - **Never wider than the detail view, and stricter where unsure.**
///   None for a torrent that's hidden, held (a tombstone or quarantine on
///   a swarm hash), private in any way (`PRIVACY`: a private source, BEP
///   27, or a remote worker's unconfirmed bit), or Adult by its stored
///   type or an always-adult finder. ENR-10 never looks those up, so an
///   answer on one is stale, and Adult goes only through ENR-1's section.
/// - **An answer** is a claims row from a source that didn't find the
///   torrent (its bit isn't in `row.sources`), not through a private
///   source, with a details section holding a match confidence: ENR-10's
///   own rule (`identify::stored_title`), so a feed's claims never read as
///   one.
/// - **Sources:** the admin sees every answer with its source. Any other
///   caller sees only answers from a source known to be public whose
///   terms allow passing its answers on (`closed`, [`TermsClosed`]); the
///   rest are left out, unannounced, as provenance leaves out private
///   sources.
/// - **Attribution:** each answer carries what its service asks to be
///   credited with, from its plugin's own terms as the host lists them;
///   none when they ask for none.
/// - **Stored text only, bounded again:** each list cut to its stored cap,
///   ids kept only in the closed schemes, each text cut to its limit.
fn identified_section(
    store: &Store,
    row: &TorrentRow,
    claims: &[StoredClaims],
    catalogue: &Catalogue,
    viewer: Viewer,
    closed: TermsClosed,
    always_adult: Option<u64>,
) -> lodestar_store::Result<Option<IdentifiedAs>> {
    // Unknown always-adult sources: nothing can be confirmed, so nothing
    // shows.
    if plugin_text_closed(row, always_adult) {
        return Ok(None);
    }
    // Every stored answer, surest first, ties by source id: the order
    // ENR-10's `identify::stored_title` reads them in, so the first with a
    // canonical title is the one a resolved record shows. Chosen over all
    // of them, before any is left out for this caller.
    let mut answers: Vec<(u8, &Claims, &lodestar_store::claims::Details, u8)> = Vec::new();
    for c in claims {
        let id = c.source.get();
        if row.sources & bit(id) != 0 || c.private_source {
            continue;
        }
        let Some(stored) = c.claims.as_ref().filter(|s| s.adult.is_none()) else {
            continue;
        };
        let Some(d) = stored.details.as_deref() else {
            continue;
        };
        let Some(confidence) = d.match_confidence else {
            continue;
        };
        answers.push((id, stored, d, confidence));
    }
    // Most torrents have none: the store reads below are only for those
    // that do.
    if answers.is_empty() {
        return Ok(None);
    }
    let enrichment = store.enrichment(row.id)?;
    if enrichment.as_ref().is_some_and(crate::search::is_adult) {
        return Ok(None);
    }
    if swarm_held(store, row)? {
        return Ok(None);
    }
    let resolved = enrichment
        .and_then(|e| lodestar_classify::Record::decode(&e.data).ok())
        .and_then(|r| r.resolved);
    answers.sort_by_key(|&(id, _, _, conf)| (std::cmp::Reverse(conf), id));
    // Only when the record really shows a plugin's title: then it's this
    // answer's. Otherwise none is chosen, so no answer claims a title the
    // record doesn't show (today, always: ENR-10's lookups never resolve).
    let chosen = answers
        .iter()
        .find(|(_, _, d, _)| d.canonical_title.is_some())
        .map(|&(id, ..)| id)
        .filter(|_| resolved == Some(lodestar_classify::ResolvedVia::Plugin));
    let alternatives: Vec<Identification> = answers
        .into_iter()
        .filter_map(|(id, stored, d, confidence)| {
            let source = catalogue.get(id)?;
            if viewer == Viewer::Public && (source.public != Some(true) || closed.keeps(viewer, id))
            {
                return None;
            }
            let mut a = identification(stored, d, confidence, source);
            a.chosen = chosen == Some(id);
            Some(a)
        })
        .collect();
    if alternatives.is_empty() {
        return Ok(None);
    }
    let resolved_via = resolved
        // Only the listed methods; `plugin` isn't one yet (ENR-10).
        .filter(|v| lodestar_classify::ResolvedVia::ALL.contains(v))
        .map(|v| v.as_str().to_owned());
    Ok(Some(IdentifiedAs {
        alternatives,
        resolved_via,
    }))
}

/// One stored answer as the section shows it, bounded again.
fn identification(
    c: &Claims,
    d: &lodestar_store::claims::Details,
    confidence: u8,
    source: &SourceEntry,
) -> Identification {
    use lodestar_store::claims::{
        MAX_ALT_TITLE, MAX_ALT_TITLES, MAX_CANONICAL_TITLE, MAX_GENRE, MAX_GENRES, MAX_IDS,
        MAX_MATCH_CONFIDENCE, id_ok, language_ok,
    };
    Identification {
        attribution: source.attribution.clone(),
        alt_titles: d
            .alt_titles
            .iter()
            .filter(|a| language_ok(&a.language) && !a.title.is_empty())
            .take(MAX_ALT_TITLES)
            .map(|a| IdentifiedTitle {
                language: a.language.clone(),
                title: cut(&a.title, MAX_ALT_TITLE),
            })
            .collect(),
        canonical_title: d
            .canonical_title
            .as_deref()
            .map(|t| cut(t, MAX_CANONICAL_TITLE)),
        chosen: false,
        confidence: confidence.min(MAX_MATCH_CONFIDENCE),
        genres: d
            .genres
            .iter()
            .take(MAX_GENRES)
            .map(|g| cut(g, MAX_GENRE))
            .collect(),
        ids: c
            .ids
            .iter()
            .filter(|i| id_ok(&i.scheme, &i.value))
            .take(MAX_IDS)
            .map(|i| IdentifiedId {
                scheme: i.scheme.clone(),
                value: i.value.clone(),
            })
            .collect(),
        source: EnrichmentSource {
            id: source.id,
            name: source.name.clone(),
            plugin: source.plugin.clone(),
        },
        year: d.year.filter(|y| (1..=9999).contains(y)),
    }
}

/// `s` cut to `max` bytes on a character boundary.
fn cut(s: &str, max: usize) -> String {
    let mut end = s.len().min(max);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_owned()
}

// ── Adult enrichment (ENR-7, §20.9) ─────────────────────────────────────

/// A torrent the detail view shows but whose adult-enrichment section it
/// never does, and which it never offers for a lookup: hidden by a
/// filter rule, from a private source, or with a swarm hash the core or a
/// filter holds (a tombstone or quarantine row).
fn held_back(store: &Store, row: &TorrentRow) -> lodestar_store::Result<bool> {
    if row.flags & (store_flags::HIDDEN | store_flags::PRIVATE_SOURCE) != 0 {
        return Ok(true);
    }
    swarm_held(store, row)
}

/// Whether a filter holds any of the torrent's swarm hashes, or a hash
/// paired with one.
fn swarm_held(store: &Store, row: &TorrentRow) -> lodestar_store::Result<bool> {
    let hashes = store.torrent_swarm_hashes(row.id)?.unwrap_or_default();
    store.held_with_partners(&hashes)
}

/// Whether text that came from an enrichment plugin is withheld for this
/// torrent, before any per-source terms: it's hidden or private
/// (`HIDDEN`, any [`store_flags::PRIVACY`] bit), or found by an
/// always-adult source, or the always-adult sources aren't known (fail
/// closed). `identified_as` and a plugin-resolved title in `attributes`
/// both follow it; a filter hold ([`swarm_held`]) withholds them too.
fn plugin_text_closed(row: &TorrentRow, always_adult: Option<u64>) -> bool {
    let Some(always_adult) = always_adult else {
        return true;
    };
    row.flags & (store_flags::HIDDEN | store_flags::PRIVACY) != 0 || always_adult & row.sources != 0
}

/// The fields a plugin-resolved record took from the plugin's answer.
const PLUGIN_FIELDS: [&str; 3] = ["title", "alt", "year"];

/// `release_attributes`, with the fields a plugin's answer gave left out
/// when `closed` (see [`plugin_text_closed`]) and the record's title was
/// resolved via a plugin. Every other field came from the name or the
/// file tree, which the detail body shows anyway.
fn detail_attributes(r: &lodestar_classify::Record, closed: bool) -> BTreeMap<String, String> {
    let mut out = release_attributes(r);
    if closed && r.resolved == Some(lodestar_classify::ResolvedVia::Plugin) {
        for k in PLUGIN_FIELDS {
            out.remove(k);
        }
    }
    out
}

/// Whether this request may see adult enrichment at all: "Show adult
/// content" on and the admin session asking. A public caller (an API key
/// or feed token) never does: the sources behind a match are Account
/// class, which §18.7 withholds from it.
fn adult_asked(adult_shown: bool, viewer: Viewer) -> bool {
    adult_shown && viewer == Viewer::Admin
}

/// Whether an adult torrent that isn't held back could pass ENR-1's gate
/// (`adult_enrich::check`) at all: not a BEP 27 private torrent or a
/// partial import, which the gate never looks up. The gate still decides;
/// this only keeps items it would surely refuse out of the queue.
fn lookup_wanted(row: &TorrentRow) -> bool {
    row.flags & (store_flags::PRIVACY | store_flags::FILES_PARTIAL) == 0
}

/// The stored match the detail view shows, by ENR-1's rule so the drawer
/// and the kind pin agree (`pipeline::enrich::stored_match`): the first,
/// by source id, of the sections that name a kind; failing that, the
/// first section.
fn chosen_match(claims: &[StoredClaims]) -> Option<(&StoredClaims, &StoredMatch)> {
    let mut found: Vec<(&StoredClaims, &StoredMatch)> = claims
        .iter()
        .filter_map(|c| Some((c, c.claims.as_ref()?.adult.as_ref()?)))
        .collect();
    found.sort_by_key(|(c, _)| c.source.get());
    found
        .iter()
        .find(|(_, m)| m.kind.is_some())
        .or(found.first())
        .copied()
}

/// The adult-enrichment section of a torrent's detail, from its stored
/// claims. `None` when there's no match, when the chosen match came
/// through a private source (it isn't replaced by another), or when its
/// source isn't registered.
fn adult_section(
    claims: &[StoredClaims],
    catalogue: &Catalogue,
    names: &PluginNames,
) -> Option<AdultEnrichment> {
    let (stored, m) = chosen_match(claims)?;
    if stored.private_source {
        return None;
    }
    let source = catalogue.get(stored.source.get())?;
    let endpoints = names
        .get(&source.plugin)
        .map_or(&[][..], |n| &n.endpoints[..]);
    let link = stored
        .claims
        .as_ref()
        .and_then(|c| c.provenance.external_ref.as_deref())
        .and_then(|url| scene_link(url, endpoints));
    Some(AdultEnrichment {
        link,
        performers: m.performers.clone(),
        performers_truncated: m.performers_truncated,
        released: m.released.map(|d| d.to_string()),
        scene_title: m.title.clone(),
        source: EnrichmentSource {
            id: source.id,
            name: source.name.clone(),
            plugin: source.plugin.clone(),
        },
        studio: m.studio.clone(),
    })
}

/// The longest scene link shown.
const MAX_LINK: usize = 2048;

/// `url` when it's a plain `https` URL on one of `endpoints`' hosts
/// (`https://host`, as a source's manifest lists them), exactly: no
/// other scheme, no user info, no other host or port, nothing but
/// printable ASCII that needs no quoting in HTML. `None` otherwise, and
/// the section keeps the rest.
fn scene_link(url: &str, endpoints: &[String]) -> Option<String> {
    let safe = |b: u8| b.is_ascii_graphic() && !b"\"'<>\\^`{|}".contains(&b);
    if url.len() > MAX_LINK || !url.bytes().all(safe) {
        return None;
    }
    let rest = url.strip_prefix("https://")?;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (host, tail) = rest.split_at(end);
    if host.is_empty() || !(tail.is_empty() || tail.starts_with('/')) {
        return None;
    }
    endpoints
        .iter()
        .filter_map(|e| e.strip_prefix("https://"))
        .map(|h| h.trim_end_matches('/'))
        .any(|h| !h.is_empty() && h.eq_ignore_ascii_case(host))
        .then(|| url.to_owned())
}

/// A token bucket's size and refill: `burst` at once, then one every
/// `every`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rate {
    pub burst: u32,
    pub every: Duration,
}

#[derive(Debug, Clone, Copy)]
struct Bucket {
    tokens: u32,
    /// When the tokens were last counted.
    at: std::time::Instant,
}

impl Bucket {
    fn full(rate: Rate, now: std::time::Instant) -> Bucket {
        Bucket {
            tokens: rate.burst,
            at: now,
        }
    }

    /// Adds the whole tokens earned since `at`, keeping the remainder.
    fn refill(&mut self, rate: Rate, now: std::time::Instant) {
        if self.tokens >= rate.burst {
            self.tokens = rate.burst;
            self.at = now;
            return;
        }
        let every = rate.every.as_nanos().max(1);
        let earned = now.saturating_duration_since(self.at).as_nanos() / every;
        if earned == 0 {
            return;
        }
        let tokens = u128::from(self.tokens) + earned;
        if tokens >= u128::from(rate.burst) {
            *self = Bucket::full(rate, now);
        } else {
            // `earned` < `burst` here, so it fits.
            self.tokens = tokens as u32;
            self.at += rate.every * earned as u32;
        }
    }

    /// Full again: nothing to remember about its client.
    fn is_full(&mut self, rate: Rate, now: std::time::Instant) -> bool {
        self.refill(rate, now);
        self.tokens >= rate.burst
    }
}

#[derive(Debug)]
struct Buckets {
    per_client: Rate,
    overall_rate: Rate,
    /// Clients tracked at most.
    max: usize,
    clients: HashMap<IpAddr, Bucket>,
    /// Shared by every newcomer while `clients` is full of clients still
    /// spending.
    overflow: Bucket,
    overall: Bucket,
}

impl Buckets {
    fn new(per_client: Rate, overall_rate: Rate, max: usize, now: std::time::Instant) -> Buckets {
        Buckets {
            per_client,
            overall_rate,
            max,
            clients: HashMap::new(),
            overflow: Bucket::full(per_client, now),
            overall: Bucket::full(overall_rate, now),
        }
    }

    /// Takes a token from `client`'s bucket and the overall one, or from
    /// neither: false when either is empty.
    fn take(&mut self, client: IpAddr, now: std::time::Instant) -> bool {
        let Buckets {
            per_client: per,
            overall_rate,
            max,
            clients,
            overflow,
            overall,
        } = self;
        let (per, max) = (*per, *max);
        overall.refill(*overall_rate, now);
        if !clients.contains_key(&client) && clients.len() >= max {
            clients.retain(|_, b| !b.is_full(per, now));
        }
        let bucket = if clients.contains_key(&client) || clients.len() < max {
            clients.entry(client).or_insert(Bucket::full(per, now))
        } else {
            overflow
        };
        bucket.refill(per, now);
        if bucket.tokens == 0 || overall.tokens == 0 {
            return false;
        }
        bucket.tokens -= 1;
        overall.tokens -= 1;
        true
    }
}

/// One client, as the limit counts it: an IPv4 address, or an IPv6
/// address's /64 (one subscriber's usual allocation), so rotating
/// addresses inside one network doesn't buy more lookups.
fn client_key(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V4(_) => ip,
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6((u128::from(v6) & !((1u128 << 64) - 1)).into()),
        },
    }
}

/// Where the detail view reports an opened drawer to the adult-enrichment
/// runtime (ENR-1's `Interest::opened`), behind a rate limit per client
/// and overall, so opening drawers in a loop can't keep a third-party
/// service busy: user interest skips the runtime's daily cap.
///
/// The API offers an item only when "Show adult content" is on, the
/// admin is asking, and the item isn't held back and could be adult; the
/// runtime's gate still decides. A refused offer is dropped without a
/// trace: the response is the same either way.
///
/// None is served until the host wires a plugin. The host mounts it on
/// the router: `router(state).layer(Extension(interest))`.
#[derive(Clone)]
pub struct DrawerInterest(Arc<InterestInner>);

struct InterestInner {
    opened: Box<dyn Fn(i64) -> bool + Send + Sync>,
    always_adult: u64,
    clock: Box<dyn Fn() -> std::time::Instant + Send + Sync>,
    buckets: Mutex<Buckets>,
}

impl std::fmt::Debug for DrawerInterest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DrawerInterest")
            .field("always_adult", &self.0.always_adult)
            .finish_non_exhaustive()
    }
}

impl DrawerInterest {
    /// Per client: 10 at once, then one every 30 s (runner's choice,
    /// `docs/decisions/2026-11-05-ENR-7.md`).
    pub const PER_CLIENT: Rate = Rate {
        burst: 10,
        every: Duration::from_secs(30),
    };
    /// Every client together: 30 at once, then one every 20 s: at most
    /// 4,350 a day. A second bound on how fast drawers can spend the
    /// runtime's daily cap (Q15), which interest is to count against.
    pub const OVERALL: Rate = Rate {
        burst: 30,
        every: Duration::from_secs(20),
    };
    /// Clients tracked at once; past this, newcomers share one bucket.
    pub const CLIENTS: usize = 1024;

    /// `opened` hands an id to the runtime (`Interest::opened`);
    /// `always_adult` is the registered always-adult sources' bitset
    /// (`AdultSources`), so their finds count as possibly adult unless
    /// you said Not adult. The host must always pass it: without it, a
    /// torrent adult only through its source shows no section and isn't
    /// offered (fails closed).
    pub fn new(always_adult: u64, opened: impl Fn(i64) -> bool + Send + Sync + 'static) -> Self {
        Self::with_clock(always_adult, opened, std::time::Instant::now)
    }

    /// [`DrawerInterest::new`] on a clock of the caller's (tests).
    pub fn with_clock(
        always_adult: u64,
        opened: impl Fn(i64) -> bool + Send + Sync + 'static,
        clock: impl Fn() -> std::time::Instant + Send + Sync + 'static,
    ) -> Self {
        let now = clock();
        DrawerInterest(Arc::new(InterestInner {
            opened: Box::new(opened),
            always_adult,
            clock: Box::new(clock),
            buckets: Mutex::new(Buckets::new(
                Self::PER_CLIENT,
                Self::OVERALL,
                Self::CLIENTS,
                now,
            )),
        }))
    }

    /// Hands `id` on if `client` and everyone together are within their
    /// limits; drops it otherwise.
    fn offer(&self, client: IpAddr, id: i64) {
        let taken = {
            let mut buckets = self.0.buckets.lock().unwrap_or_else(|e| e.into_inner());
            // Read under the lock, so the buckets see time in order.
            let now = (self.0.clock)();
            buckets.take(client_key(client), now)
        };
        if taken {
            // A full queue drops it too; the background gets to it.
            let _ = (self.0.opened)(id);
        }
    }
}

/// A pure v2 torrent: its stored hash is its truncated v2 hash, so a
/// magnet names it by its v2 multihash alone.
pub(crate) fn v2_only(row: &TorrentRow) -> bool {
    row.flags & store_flags::V2 != 0 && row.flags & store_flags::HYBRID == 0
}

/// A stored torrent's magnet link, its name cut to `max_name` bytes: the
/// one builder every magnet the API hands out goes through
/// ([`lodestar_integrations::clients::magnet::link`]), so a v2-only
/// torrent is named by its v2 multihash and a hybrid by both hashes.
/// `None` for a v2-only torrent with no v2 hash stored.
pub(crate) fn magnet(row: &TorrentRow, max_name: usize) -> Option<String> {
    lodestar_integrations::clients::magnet::link(
        &row.info_hash.0,
        row.info_hash_v2.as_ref().map(|h| &h.0),
        v2_only(row),
        &row.name,
        max_name,
    )
}

#[cfg(test)]
pub(crate) mod tests {
    use lodestar_store::claims::ClaimedFile;

    use super::*;

    fn release_record(release: &[(&str, &str)]) -> lodestar_classify::Record {
        let mut r = lodestar_classify::Record::decode(b"e1\ntype\tother").expect("a bare record");
        r.release = release
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        r
    }

    #[test]
    fn a_record_without_release_fields_has_an_empty_map() {
        assert!(release_attributes(&release_record(&[])).is_empty());
        // `{}`, not null: classified, and the name gave nothing.
        let json = serde_json::to_value(Some(release_attributes(&release_record(&[])))).unwrap();
        assert_eq!(json, serde_json::json!({}));
    }

    #[test]
    fn each_key_is_listed_once_its_values_joined_in_record_order() {
        let r = release_record(&[
            ("title", "Movie"),
            ("alt", "Film"),
            ("alt", "Pelicula"),
            ("res", "1080p"),
            ("acodec", "aac, flac"),
        ]);
        let got = release_attributes(&r);
        let want: BTreeMap<String, String> = [
            ("acodec", "aac, flac"),
            ("alt", "Film, Pelicula"),
            ("res", "1080p"),
            ("title", "Movie"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        assert_eq!(got, want);
    }

    #[test]
    fn plugin_text_is_closed_for_hidden_private_always_adult_or_unknown_finders() {
        let open = row(0b10, None, 0);
        assert!(!plugin_text_closed(&open, Some(0b100)));
        // The always-adult sources aren't known: fail closed.
        assert!(plugin_text_closed(&open, None));
        // Found by an always-adult source.
        assert!(plugin_text_closed(&open, Some(0b10)));
        for flag in [
            store_flags::HIDDEN,
            store_flags::PRIVATE,
            store_flags::PRIVATE_SOURCE,
            store_flags::REMOTE_UNVERIFIED,
        ] {
            assert!(
                plugin_text_closed(&row(0b10, None, flag), Some(0)),
                "{flag:#x}"
            );
        }
    }

    #[test]
    fn a_closed_torrent_drops_a_plugin_resolved_title_and_nothing_else() {
        let mut r = release_record(&[
            ("title", "Plugin Title"),
            ("alt", "Other"),
            ("year", "1994"),
            ("res", "1080p"),
            ("container", "mkv"),
        ]);
        r.resolved = Some(lodestar_classify::ResolvedVia::Plugin);
        let keys = |m: BTreeMap<String, String>| m.into_keys().collect::<Vec<_>>();
        assert_eq!(keys(detail_attributes(&r, true)), ["container", "res"]);
        assert_eq!(
            keys(detail_attributes(&r, false)),
            ["alt", "container", "res", "title", "year"]
        );
        // A title resolved any other way came from the name or the files,
        // which the body shows anyway: kept even when closed.
        for via in [
            None,
            Some(lodestar_classify::ResolvedVia::File),
            Some(lodestar_classify::ResolvedVia::Folder),
            Some(lodestar_classify::ResolvedVia::Structure),
        ] {
            r.resolved = via;
            assert_eq!(
                detail_attributes(&r, true),
                release_attributes(&r),
                "{via:?}"
            );
        }
    }

    proptest::proptest! {
        /// Any name, through the real parser and the stored record's
        /// round trip: every stored key appears once with every one of its
        /// values, and the map is bounded by the parser's input cap.
        #[test]
        fn attributes_follow_the_stored_record(name in "\\PC{0,600}") {
            let release = lodestar_release_parser::parse(&name);
            let mut r = release_record(&[]);
            for (k, v) in release.fields() {
                if k == "alt" {
                    r.release.extend(release.alt_titles.iter().map(|a| ("alt".to_owned(), a.clone())));
                } else {
                    r.release.push((k.to_owned(), v));
                }
            }
            let r = lodestar_classify::Record::decode(&r.encode()).expect("round trip");
            let got = release_attributes(&r);
            for (k, _) in &r.release {
                let all: Vec<&str> = r.release_all(k).collect();
                proptest::prop_assert_eq!(&got[k], &all.join(", "));
            }
            proptest::prop_assert_eq!(got.len(), r.release.iter().map(|(k, _)| k).collect::<std::collections::BTreeSet<_>>().len());
            for v in got.values() {
                proptest::prop_assert!(v.len() <= 2 * lodestar_release_parser::MAX_INPUT_BYTES);
            }
        }
    }

    /// A stored torrent for magnet tests: v1 hash `aa…`, the given flags,
    /// v2 hash and name.
    pub(crate) fn magnet_row(flags: i64, v2: Option<[u8; 32]>, name: &str) -> TorrentRow {
        TorrentRow {
            info_hash: InfoHash([0xaa; 20]),
            info_hash_v2: v2.map(lodestar_metainfo::InfoHashV2),
            name: name.into(),
            ..row(1, None, flags)
        }
    }

    #[test]
    fn magnets_name_v1_hybrid_and_v2_only_torrents() {
        let v2 = Some([0xbb; 32]);
        // v1 only: the long-standing link, byte for byte.
        assert_eq!(
            magnet(&magnet_row(0, None, "A.B 2020"), usize::MAX).unwrap(),
            format!("magnet:?xt=urn:btih:{}&dn=A.B%202020", "aa".repeat(20))
        );
        assert_eq!(
            magnet(
                &magnet_row(store_flags::V2 | store_flags::HYBRID, v2, "n"),
                usize::MAX
            )
            .unwrap(),
            format!(
                "magnet:?xt=urn:btih:{}&xt=urn:btmh:1220{}&dn=n",
                "aa".repeat(20),
                "bb".repeat(32)
            )
        );
        // v2-only: never the truncated hash as a v1 one (INTEG-02).
        assert_eq!(
            magnet(&magnet_row(store_flags::V2, v2, "n"), usize::MAX).unwrap(),
            format!("magnet:?xt=urn:btmh:1220{}&dn=n", "bb".repeat(32))
        );
        assert_eq!(
            magnet(&magnet_row(store_flags::V2, None, "n"), usize::MAX),
            None
        );
    }

    fn row(sources: u64, first: Option<u8>, flags: i64) -> TorrentRow {
        TorrentRow {
            id: 7,
            info_hash: InfoHash([1; 20]),
            info_hash_v2: None,
            name: "Some.Show.S01.1080p".into(),
            name_raw: None,
            size: 4_000,
            piece_len: 1 << 14,
            piece_count: 1,
            file_count: 3,
            info_size: 100,
            flags,
            discovered_at: 1_700_000_000,
            metadata_at: 1_700_000_001,
            last_seen_at: 1_700_000_002,
            sources,
            first_source: first.and_then(SourceId::new),
        }
    }

    /// `dht` (0, public), `prowlarr` (1, account class: private), `nyaa`
    /// (2, public) and `gone` (3, a plugin this build doesn't run).
    pub(crate) fn catalogue() -> Catalogue {
        Catalogue::of(
            [
                (0u8, "dht", "Mainline DHT", Some(true)),
                (1, "prowlarr", "Prowlarr", Some(false)),
                (2, "nyaa", "Nyaa", Some(true)),
                (3, "gone", "gone", None),
            ]
            .into_iter()
            .map(|(id, plugin, name, public)| SourceEntry {
                id,
                plugin: plugin.into(),
                name: name.into(),
                public,
                always_adult: Some(false),
                attribution: None,
            })
            .collect(),
        )
    }

    fn claims(source: u8, private: bool, c: Claims) -> StoredClaims {
        StoredClaims {
            torrent_id: 7,
            source: SourceId::new(source).unwrap(),
            private_source: private,
            claims: Some(c),
        }
    }

    fn plugins(p: &Provenance) -> Vec<&str> {
        p.sources.iter().map(|s| s.plugin.as_str()).collect()
    }

    #[test]
    fn the_viewer_is_the_admin_only_with_a_session() {
        // No guard said who it is: fail closed.
        assert_eq!(Viewer::of(None), Viewer::Public);
        assert_eq!(Viewer::of(Some(&Access::Session)), Viewer::Admin);
        assert_eq!(
            Viewer::of(Some(&Access::Key {
                id: 1,
                scopes: crate::keys::scope::ALL
            })),
            Viewer::Public
        );
        assert_eq!(
            Viewer::of(Some(&Access::Feed {
                id: 1,
                saved_search_id: None
            })),
            Viewer::Public
        );
    }

    #[test]
    fn sources_are_listed_first_found_first_then_by_id() {
        let c = catalogue();
        // dht, nyaa and an unregistered bit 9; nyaa found it first.
        let r = row(0b101 | 1 << 9, Some(2), 0);
        let p = c.provenance(&r, &[], Viewer::Admin, closing(Viewer::Admin, 0), false);
        assert_eq!(plugins(&p), ["nyaa", "dht"]);
        assert!(p.sources[0].first && !p.sources[1].first);
        assert_eq!(p.sources[0].first_seen_at, Some(r.discovered_at));
        assert_eq!(p.sources[1].first_seen_at, None);
        assert_eq!(p.sources[0].name, "Nyaa");
        assert!(p.verified && p.imported.is_none() && !p.withheld && p.network == "bt");
        // An import from another indexer's database isn't verified
        // (X-import-verified-no), whoever asks.
        for v in [Viewer::Admin, Viewer::Public] {
            let p = c.provenance(&r, &[], v, closing(v, 0), true);
            assert!(!p.verified && p.imported == Some(true), "{v:?}");
        }
        // A torrent stored before provenance has none.
        assert!(
            c.provenance(
                &row(0, None, 0),
                &[],
                Viewer::Admin,
                closing(Viewer::Admin, 0),
                false
            )
            .sources
            .is_empty()
        );
    }

    #[test]
    fn private_sources_and_claims_reach_the_admin_only() {
        let c = catalogue();
        // dht, prowlarr, nyaa (with private claims) and gone.
        let r = row(0b1111, Some(1), 0);
        let stored = [
            claims(1, true, Claims::default()),
            claims(
                2,
                true,
                Claims {
                    name: Some("leaked".into()),
                    ..Claims::default()
                },
            ),
        ];
        let admin = c.provenance(&r, &stored, Viewer::Admin, closing(Viewer::Admin, 0), false);
        assert_eq!(plugins(&admin), ["prowlarr", "dht", "nyaa", "gone"]);
        let private: Vec<bool> = admin.sources.iter().map(|s| s.private).collect();
        // Unknown isn't known to be private, but stays from the public.
        assert_eq!(private, [true, false, true, false]);
        assert!(!admin.withheld);
        assert!(admin.sources[2].claim.as_ref().unwrap().name.is_some());

        // Nyaa is a public source: its name stays, its private claim
        // doesn't.
        let public = c.provenance(
            &r,
            &stored,
            Viewer::Public,
            closing(Viewer::Public, 0),
            false,
        );
        assert_eq!(plugins(&public), ["dht", "nyaa"]);
        assert!(public.withheld);
        assert!(
            public
                .sources
                .iter()
                .all(|s| s.claim.is_none() && !s.private)
        );
        let text = serde_json::to_string(&public).unwrap();
        for hidden in ["prowlarr", "Prowlarr", "leaked", "gone"] {
            assert!(!text.contains(hidden), "{hidden} in {text}");
        }
        // Its hit shows the first source the caller may see.
        assert_eq!(c.hit_source(&r, Viewer::Admin).unwrap().plugin, "prowlarr");
        assert_eq!(c.hit_source(&r, Viewer::Public).unwrap().plugin, "dht");
    }

    #[test]
    fn a_hit_and_the_detail_agree_on_a_public_source_with_a_private_claim() {
        let c = catalogue();
        // Prowlarr found it first; Nyaa's claims came through a private
        // source. No DHT bit.
        let r = row(0b110, Some(1), 0);
        let stored = [claims(
            2,
            true,
            Claims {
                name: Some("leaked".into()),
                ..Claims::default()
            },
        )];
        let hit = c.hit_source(&r, Viewer::Public).unwrap();
        let detail = c.provenance(
            &r,
            &stored,
            Viewer::Public,
            closing(Viewer::Public, 0),
            false,
        );
        assert_eq!(plugins(&detail), [hit.plugin.as_str()]);
        assert_eq!(hit.plugin, "nyaa");
        assert!(detail.withheld && detail.sources[0].claim.is_none());
        let admin = c.provenance(&r, &stored, Viewer::Admin, closing(Viewer::Admin, 0), false);
        assert!(admin.sources[1].private && admin.sources[1].claim.is_some());
    }

    #[test]
    fn a_private_source_torrent_shows_no_source_to_the_public() {
        let c = catalogue();
        // Even public sources' bits: the flag says it was found only
        // through private ones (§18.7).
        let r = row(0b101, Some(0), store_flags::PRIVATE_SOURCE);
        let public = c.provenance(&r, &[], Viewer::Public, closing(Viewer::Public, 0), false);
        assert!(public.sources.is_empty() && public.withheld);
        assert_eq!(c.hit_source(&r, Viewer::Public), None);
        let admin = c.provenance(&r, &[], Viewer::Admin, closing(Viewer::Admin, 0), false);
        assert!(admin.sources.iter().all(|s| s.private));
        assert_eq!(c.hit_source(&r, Viewer::Admin).unwrap().plugin, "dht");
    }

    /// ENR-1's queue skips what its gate refuses: a BEP 27 private row, a
    /// remote worker's row whose BEP 27 bit isn't verified yet (WK-9), and
    /// a partial import.
    #[test]
    fn enrichment_lookups_skip_private_and_unverified_remote_rows() {
        assert!(lookup_wanted(&row(0b1, Some(0), 0)));
        for f in [
            store_flags::PRIVATE,
            store_flags::REMOTE_UNVERIFIED,
            store_flags::PRIVATE_SOURCE,
            store_flags::FILES_PARTIAL,
        ] {
            assert!(!lookup_wanted(&row(0b1, Some(0), f)), "{f:#x}");
        }
    }

    /// A torrent is held back by a hold on its own hash or on one paired
    /// with it, the child-safety lists' included.
    #[test]
    fn a_held_hashs_partner_is_held_back() {
        for hold in [
            "INSERT INTO tombstones (hash, rule, at) VALUES (?1, 'CS-2a', 0)",
            "INSERT INTO cs_hashes (hash, origin, added_at) VALUES (?1, 1, 0)",
        ] {
            for own in [true, false] {
                let (store, row) = identified_store();
                let other = [0x5a; 20];
                let c = store.connection();
                c.execute(
                    "INSERT INTO swarm_pair_keys (k, sealed)
                     VALUES (pair_k(?1), pair_open(?1, ?2)), (pair_k(?2), pair_open(?2, ?1))",
                    [&row.info_hash.0[..], &other[..]],
                )
                .unwrap();
                assert!(!held_back(&store, &row).unwrap());
                let h = if own { &row.info_hash.0 } else { &other };
                c.execute(hold, [&h[..]]).unwrap();
                assert!(held_back(&store, &row).unwrap(), "{hold} {own}");
            }
        }
    }

    #[test]
    fn a_private_claim_from_a_purged_source_is_still_withheld() {
        let c = catalogue();
        let r = row(0b1, Some(0), 0);
        let stored = [claims(2, true, Claims::default())];
        assert!(
            c.provenance(
                &r,
                &stored,
                Viewer::Public,
                closing(Viewer::Public, 0),
                false
            )
            .withheld
        );
        let admin = c.provenance(&r, &stored, Viewer::Admin, closing(Viewer::Admin, 0), false);
        assert_eq!(plugins(&admin), ["dht"]);
    }

    /// A store with one verified film found by the DHT, and two answers:
    /// Wikidata's (public) and an account-class enricher's (private).
    fn identified_store() -> (Store, TorrentRow) {
        use lodestar_bencode::{OwnedValue, to_vec};
        let mut store = Store::open_in_memory(lodestar_store::StoreConfig::default()).unwrap();
        let dht = store.register_source("dht", "1", 0).unwrap();
        let wikidata = store.register_source("wikidata", "1", 0).unwrap();
        let acct = store.register_source("acctenr", "1", 0).unwrap();
        let d = |e: Vec<(&str, OwnedValue)>| {
            OwnedValue::Dict(
                e.into_iter()
                    .map(|(k, v)| (k.as_bytes().to_vec(), v))
                    .collect(),
            )
        };
        let raw = to_vec(&d(vec![
            ("length", OwnedValue::Int(1 << 30)),
            (
                "name",
                OwnedValue::Bytes(b"Some.Film.1994.1080p.BluRay".to_vec()),
            ),
            ("piece length", OwnedValue::Int(1 << 16)),
            ("pieces", OwnedValue::Bytes(vec![0; 20])),
        ]));
        let info = lodestar_metainfo::Info::parse(&raw).unwrap();
        store
            .insert(&[lodestar_store::NewTorrent {
                info: &info,
                raw_info: None,
                discovered_at: 1,
                metadata_at: 1,
                extra_flags: 0,
                source: dht,
            }])
            .unwrap();
        let id = store.find(&info.primary_hash()).unwrap().unwrap();
        let answer = |title: &str, conf: u8| Claims {
            details: Some(Box::new(lodestar_store::claims::Details {
                canonical_title: Some(title.into()),
                match_confidence: Some(conf),
                ..Default::default()
            })),
            ..Claims::default()
        };
        assert!(
            store
                .put_claims(id, wikidata, &answer("Public Answer", 70), false)
                .unwrap()
        );
        assert!(
            store
                .put_claims(id, acct, &answer("Account Answer", 95), false)
                .unwrap()
        );
        // Wikidata's terms let its answers be passed on (CC0), as its
        // runtime records them; the account enricher has no record.
        record(&mut store, wikidata, true);
        let row = store.torrent(id).unwrap().unwrap();
        (store, row)
    }

    /// Records terms for `source` that allow redistribution or not, as the
    /// identify runtime does (`identify::record_terms`).
    /// A [`TermsClosed`] read for `viewer` with `bits` closed, as
    /// [`TermsClosed::read`] would give it.
    fn closing(viewer: Viewer, bits: u64) -> TermsClosed {
        TermsClosed { viewer, bits }
    }

    fn record(store: &mut Store, source: SourceId, redistribute: bool) {
        let terms = lodestar_sources::terms::Terms {
            redistribute,
            ..lodestar_sources::terms::Terms::STRICT
        };
        lodestar_pipeline::identify::record_terms(store, source, &terms, 0).unwrap();
        assert_eq!(
            lodestar_pipeline::identify::may_redistribute(store, source).unwrap(),
            redistribute
        );
    }

    /// A caller other than the admin never gets an answer or a claim from a
    /// source whose terms keep them inside Lodestar (ENR-terms-api): one
    /// recorded `redistribute: false`, or an answer with no record at all.
    /// The admin gets them all, and a redistributable answer reaches both.
    #[test]
    fn terms_keep_answers_and_claims_from_the_public() {
        let (mut store, row) = identified_store();
        let tmdb = store.register_source("tmdb", "1", 0).unwrap();
        let norecord = store.register_source("norecord", "1", 0).unwrap();
        let answer = |title: &str, conf: u8| Claims {
            details: Some(Box::new(lodestar_store::claims::Details {
                canonical_title: Some(title.into()),
                match_confidence: Some(conf),
                ..Default::default()
            })),
            ..Claims::default()
        };
        for (src, title) in [(tmdb, "Strict Answer"), (norecord, "Unrecorded Answer")] {
            assert!(
                store
                    .put_claims(row.id, src, &answer(title, 80), false)
                    .unwrap()
            );
        }
        record(&mut store, tmdb, false);
        let tmdb_credit = SourceAttribution {
            link: "https://www.themoviedb.org".into(),
            logo: Some("tmdb".into()),
            text: "Uses TMDB".into(),
        };
        let wikidata_credit = SourceAttribution {
            link: "https://www.wikidata.org".into(),
            logo: None,
            text: "Wikidata (CC0)".into(),
        };
        let entry =
            |id: SourceId, plugin: &str, attribution: Option<SourceAttribution>| SourceEntry {
                id: id.get(),
                plugin: plugin.into(),
                name: plugin.into(),
                public: Some(true),
                always_adult: Some(false),
                attribution,
            };
        let ids: Vec<SourceId> = store.sources().unwrap().into_iter().map(|r| r.id).collect();
        let [dht, wikidata, acct, ..] = ids[..] else {
            panic!()
        };
        let c = Catalogue::of(vec![
            entry(dht, "dht", None),
            entry(wikidata, "wikidata", Some(wikidata_credit.clone())),
            entry(acct, "acctenr", None),
            entry(tmdb, "tmdb", Some(tmdb_credit.clone())),
            entry(norecord, "norecord", None),
        ]);
        let claims = store.torrent_claims(row.id).unwrap();
        let closed = terms_closed(&store, &claims).unwrap();
        // The account enricher's answer has no record either: closed too.
        assert_eq!(
            closed,
            bit(tmdb.get()) | bit(norecord.get()) | bit(acct.get())
        );
        let plugins = |s: &IdentifiedAs| -> Vec<String> {
            s.alternatives
                .iter()
                .map(|a| a.source.plugin.clone())
                .collect()
        };
        // The admin: every answer, each with its own credit or none.
        let admin = identified_section(
            &store,
            &row,
            &claims,
            &c,
            Viewer::Admin,
            closing(Viewer::Admin, 0),
            Some(0),
        )
        .unwrap()
        .unwrap();
        assert_eq!(plugins(&admin), ["acctenr", "tmdb", "norecord", "wikidata"]);
        assert_eq!(admin.alternatives[1].attribution, Some(tmdb_credit));
        assert_eq!(admin.alternatives[2].attribution, None);
        assert_eq!(
            admin.alternatives[3].attribution,
            Some(wikidata_credit.clone())
        );
        // The public: the redistributable answer only, credited.
        let public = identified_section(
            &store,
            &row,
            &claims,
            &c,
            Viewer::Public,
            closing(Viewer::Public, closed),
            Some(0),
        )
        .unwrap()
        .unwrap();
        assert_eq!(plugins(&public), ["wikidata"]);
        assert_eq!(public.alternatives[0].attribution, Some(wikidata_credit));
        let text = format!("{public:?}");
        for hidden in ["Strict Answer", "Unrecorded Answer", "themoviedb"] {
            assert!(!text.contains(hidden), "{hidden}: {text}");
        }
        // Only closed sources left: nothing for the public.
        let all = bit(wikidata.get()) | closed;
        assert_eq!(
            identified_section(
                &store,
                &row,
                &claims,
                &c,
                Viewer::Public,
                closing(Viewer::Public, all),
                Some(0)
            )
            .unwrap(),
            None
        );
        // Closing changes nothing for the admin.
        assert_eq!(
            identified_section(
                &store,
                &row,
                &claims,
                &c,
                Viewer::Admin,
                closing(Viewer::Admin, all),
                Some(0)
            )
            .unwrap(),
            Some(admin)
        );
    }

    /// A finder's claim is held to its terms too when its source is a
    /// lookup plugin (it has a terms record): the public gets its name but
    /// not its claim, with `withheld` set; a finder with no record (a feed)
    /// isn't governed by any lookup terms and keeps its claim.
    #[test]
    fn a_closed_finders_claim_is_withheld_from_the_public() {
        let mut store = Store::open_in_memory(lodestar_store::StoreConfig::default()).unwrap();
        let ids: Vec<SourceId> = ["dht", "prowlarr", "nyaa"]
            .iter()
            .map(|p| store.register_source(p, "1", 0).unwrap())
            .collect();
        let named = |name: &str| Claims {
            name: Some(name.into()),
            ..Claims::default()
        };
        let stored = vec![
            claims(0, false, named("Dht Name")),
            claims(2, false, named("Nyaa Name")),
        ];
        let c = catalogue();
        let r = row(0b101, Some(0), 0);
        // No records: nothing closed, and the public sees both claims.
        assert_eq!(terms_closed(&store, &stored).unwrap(), 0);
        let public = c.provenance(
            &r,
            &stored,
            Viewer::Public,
            closing(Viewer::Public, 0),
            false,
        );
        assert!(!public.withheld);
        assert!(public.sources.iter().all(|s| s.claim.is_some()));
        // Nyaa as a lookup plugin whose terms keep its data inside.
        record(&mut store, ids[2], false);
        let closed = terms_closed(&store, &stored).unwrap();
        assert_eq!(closed, bit(2));
        let public = c.provenance(
            &r,
            &stored,
            Viewer::Public,
            closing(Viewer::Public, closed),
            false,
        );
        assert_eq!(plugins(&public), ["dht", "nyaa"]);
        assert!(public.withheld);
        assert!(public.sources[0].claim.is_some());
        assert_eq!(public.sources[1].claim, None);
        assert!(!format!("{public:?}").contains("Nyaa Name"));
        let admin = c.provenance(
            &r,
            &stored,
            Viewer::Admin,
            closing(Viewer::Admin, closed),
            false,
        );
        assert!(!admin.withheld);
        assert!(admin.sources[1].claim.is_some());
        // Terms that allow it: shown again.
        record(&mut store, ids[2], true);
        assert_eq!(terms_closed(&store, &stored).unwrap(), 0);
        // A source's closed bit with no claim of its withholds nothing.
        let public = c.provenance(
            &r,
            &[],
            Viewer::Public,
            closing(Viewer::Public, bit(2)),
            false,
        );
        assert!(!public.withheld);
    }

    /// The detail view's wiring: the admin reads no terms and is kept from
    /// nothing; a public caller gets exactly [`terms_closed`]; and a value
    /// read for the admin, handed a public caller by mistake, keeps every
    /// claim from it.
    #[test]
    fn terms_are_read_per_caller_and_fail_closed() {
        let mut store = Store::open_in_memory(lodestar_store::StoreConfig::default()).unwrap();
        let ids: Vec<SourceId> = ["dht", "prowlarr", "nyaa"]
            .iter()
            .map(|p| store.register_source(p, "1", 0).unwrap())
            .collect();
        record(&mut store, ids[2], false);
        let named = |name: &str| Claims {
            name: Some(name.into()),
            ..Claims::default()
        };
        let stored = vec![
            claims(0, false, named("Dht Name")),
            claims(2, false, named("Nyaa Name")),
        ];
        let admin = TermsClosed::read(Viewer::Admin, &store, &stored).unwrap();
        assert_eq!((admin.viewer, admin.bits), (Viewer::Admin, 0));
        assert!(!admin.keeps(Viewer::Admin, 2));
        let public = TermsClosed::read(Viewer::Public, &store, &stored).unwrap();
        assert_eq!(public.viewer, Viewer::Public);
        assert_eq!(public.bits, terms_closed(&store, &stored).unwrap());
        assert!(public.keeps(Viewer::Public, 2) && !public.keeps(Viewer::Public, 0));
        assert!(!public.keeps(Viewer::Admin, 2));
        // The admin's value for a public caller: everything kept.
        assert!(admin.keeps(Viewer::Public, 0) && admin.keeps(Viewer::Public, 2));
        let c = catalogue();
        let r = row(0b101, Some(0), 0);
        let mixed = c.provenance(&r, &stored, Viewer::Public, admin, false);
        assert!(mixed.withheld);
        assert!(mixed.sources.iter().all(|s| s.claim.is_none()));
        let fine = c.provenance(&r, &stored, Viewer::Public, public, false);
        assert!(fine.sources[0].claim.is_some() && fine.sources[1].claim.is_none());
    }

    /// A caller other than the admin sees only answers from a known public
    /// source.
    #[test]
    fn only_public_enrichers_reach_the_public() {
        let (store, row) = identified_store();
        let entry = |id: u8, plugin: &str, public: Option<bool>| SourceEntry {
            id,
            plugin: plugin.into(),
            name: plugin.into(),
            public,
            always_adult: Some(false),
            attribution: None,
        };
        let c = Catalogue::of(vec![
            entry(0, "dht", Some(true)),
            entry(1, "wikidata", Some(true)),
            entry(2, "acctenr", Some(false)),
        ]);
        let claims = store.torrent_claims(row.id).unwrap();
        let admin = identified_section(
            &store,
            &row,
            &claims,
            &c,
            Viewer::Admin,
            closing(Viewer::Admin, 0),
            Some(0),
        )
        .unwrap()
        .unwrap();
        let plugins: Vec<&str> = admin
            .alternatives
            .iter()
            .map(|a| a.source.plugin.as_str())
            .collect();
        assert_eq!(plugins, ["acctenr", "wikidata"]);
        // The record isn't resolved via a plugin: nothing is chosen.
        assert!(admin.alternatives.iter().all(|a| !a.chosen));
        let public = identified_section(
            &store,
            &row,
            &claims,
            &c,
            Viewer::Public,
            closing(Viewer::Public, 0),
            Some(0),
        )
        .unwrap()
        .unwrap();
        assert_eq!(public.alternatives.len(), 1);
        assert_eq!(public.alternatives[0].source.plugin, "wikidata");
        let text = format!("{public:?}");
        assert!(
            !text.contains("acctenr") && !text.contains("Account Answer"),
            "{text}"
        );
        // An unknown class is private to the public: nothing left.
        let unknown = Catalogue::of(vec![entry(1, "wikidata", None), entry(2, "acctenr", None)]);
        assert_eq!(
            identified_section(
                &store,
                &row,
                &claims,
                &unknown,
                Viewer::Public,
                closing(Viewer::Public, 0),
                Some(0)
            )
            .unwrap(),
            None
        );
        // The always-adult sources unknown: none, for anyone.
        assert_eq!(
            identified_section(
                &store,
                &row,
                &claims,
                &c,
                Viewer::Admin,
                closing(Viewer::Admin, 0),
                None
            )
            .unwrap(),
            None
        );
        // Found by an always-adult source: none, for anyone.
        assert_eq!(
            identified_section(
                &store,
                &row,
                &claims,
                &c,
                Viewer::Admin,
                closing(Viewer::Admin, 0),
                Some(1 << 0)
            )
            .unwrap(),
            None
        );
    }

    /// When the chosen answer's source is withheld from this caller, no
    /// other answer is marked in its place (rv-760).
    #[test]
    fn a_withheld_chosen_answer_marks_nothing() {
        let (mut store, row) = identified_store();
        // Resolve the record via a plugin, so the account enricher's
        // surer answer is the chosen one.
        let mut e = lodestar_filter::reclassify::enrich_corrected(
            &row.name,
            &[],
            lodestar_classify::Correction::default(),
        )
        .0;
        let mut rec = lodestar_classify::Record::decode(&e.data).unwrap();
        rec.resolved = Some(lodestar_classify::ResolvedVia::Plugin);
        e.data = rec.encode();
        store.set_enrichments(&[(row.id, e)]).unwrap();
        let entry = |id: u8, plugin: &str, public: Option<bool>| SourceEntry {
            id,
            plugin: plugin.into(),
            name: plugin.into(),
            public,
            always_adult: Some(false),
            attribution: None,
        };
        let c = Catalogue::of(vec![
            entry(0, "dht", Some(true)),
            entry(1, "wikidata", Some(true)),
            entry(2, "acctenr", Some(false)),
        ]);
        let claims = store.torrent_claims(row.id).unwrap();
        let admin = identified_section(
            &store,
            &row,
            &claims,
            &c,
            Viewer::Admin,
            closing(Viewer::Admin, 0),
            Some(0),
        )
        .unwrap()
        .unwrap();
        assert_eq!(admin.alternatives[0].source.plugin, "acctenr");
        assert!(admin.alternatives[0].chosen && !admin.alternatives[1].chosen);
        let public = identified_section(
            &store,
            &row,
            &claims,
            &c,
            Viewer::Public,
            closing(Viewer::Public, 0),
            Some(0),
        )
        .unwrap()
        .unwrap();
        assert_eq!(public.alternatives.len(), 1);
        assert_eq!(public.alternatives[0].source.plugin, "wikidata");
        assert!(
            !public.alternatives[0].chosen,
            "nothing promoted in its place"
        );
    }

    /// The catalogue's always-adult bits are the listed sources whose
    /// manifest says so, by source id (`AdultSources::of`'s rule), and
    /// every finder it can't vouch for counts as always adult where that
    /// fails closed (X-always-adult-detail-mask).
    #[test]
    fn the_always_adult_mask_follows_the_manifests_and_fails_closed() {
        let manifests = [
            (0u8, "dht", false),
            (3, "adultsite", true),
            (7, "other", true),
        ];
        let entry = |id: u8, plugin: &str, always_adult: Option<bool>| SourceEntry {
            id,
            plugin: plugin.into(),
            name: plugin.into(),
            public: Some(true),
            always_adult,
            attribution: None,
        };
        let c = Catalogue::of(
            manifests
                .iter()
                .map(|&(id, plugin, adult)| entry(id, plugin, Some(adult)))
                .chain([entry(9, "unknown", None)])
                .collect(),
        );
        assert_eq!(c.always_adult_bits(), (1 << 3) | (1 << 7));
        // Of a torrent's finders: the always-adult one, the one whose
        // manifest isn't known (9), and a bit with no source at all (12).
        let finders = 1 | (1 << 3) | (1 << 9) | (1 << 12);
        assert_eq!(c.adult_or_unknown(finders), (1 << 3) | (1 << 9) | (1 << 12));
        assert_eq!(c.adult_or_unknown(1), 0, "the DHT is vouched for");
        // An unknown source isn't counted as always adult where that would
        // widen something: only the known ones are in the bits.
        assert_eq!(c.always_adult_bits() & (1 << 9), 0);
    }

    /// The catalogue's always-adult bits are the pipeline's own rule
    /// (`AdultSources::of`) over the same registered manifests, so the
    /// detail route and the reclassification agree on every source.
    #[test]
    fn the_always_adult_bits_are_the_pipelines_adult_sources() {
        use lodestar_pipeline::source_adult::AdultSources;
        use lodestar_sources::{Consent, Kind, Manifest, Network, Priority, Risk};
        let manifest = |id: &'static str, always_adult: bool| Manifest {
            id,
            name: id,
            version: "1",
            kinds: &[Kind::Discovery],
            networks: &[Network::Bt],
            endpoints: &[],
            risk: Risk::Low,
            consent: Consent::None,
            default_priority: Priority::Normal,
            enabled_by_default: false,
            always_adult,
            finds_private: false,
        };
        let registered = [
            (0u8, manifest("dht", false)),
            (2, manifest("adultsite", true)),
            (5, manifest("feed", false)),
            (31, manifest("adultfeed", true)),
            (63, manifest("last", true)),
        ];
        let catalogue = Catalogue::of(
            registered
                .iter()
                .map(|(id, m)| SourceEntry {
                    id: *id,
                    plugin: m.id.into(),
                    name: m.name.into(),
                    public: Some(true),
                    always_adult: Some(m.always_adult),
                    attribution: None,
                })
                .collect(),
        );
        let pipeline = AdultSources::of(
            registered
                .iter()
                .map(|(id, m)| (SourceId::new(*id).unwrap(), m)),
        );
        assert_eq!(catalogue.always_adult_bits(), pipeline.0);
        assert_eq!(pipeline.0, (1 << 2) | (1 << 31) | (1 << 63));
    }

    /// Every text is cut to its limit on a character boundary, however
    /// the row was written.
    #[test]
    fn texts_are_cut_to_their_limits() {
        use lodestar_store::claims::{AltTitle, Details, MAX_ALT_TITLE, MAX_CANONICAL_TITLE};
        let d = Details {
            canonical_title: Some("é".repeat(MAX_CANONICAL_TITLE)),
            alt_titles: vec![AltTitle {
                language: "en".into(),
                title: "ü".repeat(MAX_ALT_TITLE),
            }],
            year: Some(0),
            match_confidence: Some(250),
            ..Details::default()
        };
        let src = SourceEntry {
            id: 1,
            plugin: "w".into(),
            name: "W".into(),
            public: Some(true),
            always_adult: Some(false),
            attribution: None,
        };
        let a = identification(&Claims::default(), &d, 250, &src);
        let t = a.canonical_title.unwrap();
        assert!(t.len() <= MAX_CANONICAL_TITLE && t.chars().all(|c| c == 'é'));
        assert!(a.alt_titles[0].title.len() <= MAX_ALT_TITLE);
        assert_eq!((a.confidence, a.year), (100, None));
    }

    #[test]
    fn a_scene_link_must_be_https_on_the_sources_own_host() {
        let hosts = [
            "https://stashdb.org".to_string(),
            "http://plain.example".into(),
        ];
        let ok = |u: &str| scene_link(u, &hosts).is_some();
        assert!(ok("https://stashdb.org/scenes/abc-1"));
        assert!(ok("https://StashDB.org/scenes/abc-1?x=1#y"));
        assert!(ok("https://stashdb.org"));
        for bad in [
            "http://stashdb.org/scenes/a",
            "https://plain.example/a",
            "http://plain.example/a",
            "https://stashdb.org.evil.example/a",
            "https://evil.example/stashdb.org",
            "https://user@stashdb.org/a",
            "https://stashdb.org@evil.example/a",
            "https://stashdb.org:8443/a",
            "https://stashdb.org\\@evil.example/a",
            "https://stashdb.org/a b",
            "https://stashdb.org/a\"onclick",
            "https://stashdb.org/<script>",
            "javascript:alert(1)",
            "//stashdb.org/a",
            "https:///a",
            "",
        ] {
            assert!(!ok(bad), "{bad}");
        }
        let long = format!("https://stashdb.org/{}", "a".repeat(MAX_LINK));
        assert!(!ok(&long));
        assert!(scene_link("https://stashdb.org/a", &[]).is_none());
    }

    #[test]
    fn only_the_admin_with_the_preference_on_asks_for_adult_enrichment() {
        assert!(adult_asked(true, Viewer::Admin));
        assert!(!adult_asked(false, Viewer::Admin));
        assert!(!adult_asked(true, Viewer::Public));
        assert!(!adult_asked(false, Viewer::Public));
        // A key or feed token is public, whatever the preference.
        for a in [
            Access::Key {
                id: 1,
                scopes: u32::MAX,
            },
            Access::Feed {
                id: 1,
                saved_search_id: None,
            },
        ] {
            assert!(!adult_asked(true, Viewer::of(Some(&a))));
        }
    }

    #[test]
    fn an_ipv6_client_is_its_64() {
        let a: IpAddr = "2001:db8:0:1::5".parse().unwrap();
        let b: IpAddr = "2001:db8:0:1:ffff::9".parse().unwrap();
        let c: IpAddr = "2001:db8:0:2::5".parse().unwrap();
        assert_eq!(client_key(a), client_key(b));
        assert_ne!(client_key(a), client_key(c));
        let mapped: IpAddr = "::ffff:10.1.2.3".parse().unwrap();
        assert_eq!(client_key(mapped), IpAddr::from([10, 1, 2, 3]));
    }

    #[test]
    fn a_bucket_never_holds_more_than_its_burst() {
        let now = std::time::Instant::now();
        let rate = DrawerInterest::PER_CLIENT;
        let mut b = Bucket { tokens: 0, at: now };
        b.refill(rate, now + rate.every * 1000);
        assert_eq!(b.tokens, rate.burst);
        // Part of a refill period is kept for the next token.
        let mut b = Bucket { tokens: 0, at: now };
        b.refill(rate, now + rate.every + rate.every / 2);
        assert_eq!(b.tokens, 1);
        b.refill(rate, now + rate.every * 2);
        assert_eq!(b.tokens, 2);
        // A clock that goes back earns nothing.
        let mut b = Bucket {
            tokens: 1,
            at: now + rate.every,
        };
        b.refill(rate, now);
        assert_eq!(b.tokens, 1);
    }

    #[test]
    fn the_client_map_is_bounded_and_newcomers_share_the_overflow() {
        let now = std::time::Instant::now();
        let per = DrawerInterest::PER_CLIENT;
        let unlimited = Rate {
            burst: u32::MAX,
            every: Duration::from_nanos(1),
        };
        const MAX: usize = 64;
        let mut b = Buckets::new(per, unlimited, MAX, now);
        let addr = |n: u32| IpAddr::from(n.to_be_bytes());
        for n in 0..MAX as u32 {
            assert!(b.take(addr(n), now));
        }
        assert_eq!(b.clients.len(), MAX);
        // Every tracked client is still spending: newcomers share one
        // bucket, so all of them together get one burst.
        let extra = (0..per.burst * 3)
            .filter(|i| b.take(addr(1 << 30 | i), now))
            .count();
        assert_eq!(extra, per.burst as usize);
        assert_eq!(b.clients.len(), MAX);
        // Once the tracked ones have recovered they're forgotten.
        let later = now + per.every * per.burst;
        assert!(b.take(addr(1 << 31), later));
        assert_eq!(b.clients.len(), 1);
    }

    /// `n` public plugins.
    fn names_of(n: usize) -> PluginNames {
        (0..n)
            .map(|i| {
                (
                    format!("p{i}"),
                    PluginName {
                        name: format!("P{i}"),
                        public: true,
                        endpoints: Vec::new(),
                        always_adult: false,
                        attribution: None,
                    },
                )
            })
            .collect()
    }

    #[tokio::test]
    async fn concurrent_first_requests_list_once() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        const N: usize = 16;
        let slot = Arc::new(NamesSlot::new(NAMES_RETRY, NAMES_TIMEOUT));
        let calls = Arc::new(AtomicUsize::new(0));
        // Every request starts before the listing may answer.
        let gate = Arc::new(tokio::sync::Barrier::new(N));
        let tasks: Vec<_> = (0..N)
            .map(|_| {
                let (slot, calls, gate) = (slot.clone(), calls.clone(), gate.clone());
                tokio::spawn(async move {
                    gate.wait().await;
                    slot.get(move || async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        // Let the other requests arrive while it lists.
                        for _ in 0..N {
                            tokio::task::yield_now().await;
                        }
                        Some(names_of(2))
                    })
                    .await
                })
            })
            .collect();
        for t in tasks {
            assert_eq!(t.await.unwrap().len(), 2);
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        // Kept: later requests don't list again.
        let again = slot.get(|| async { panic!("listed twice") }).await;
        assert_eq!(again.len(), 2);
    }

    #[tokio::test]
    async fn a_failing_listing_is_not_retried_per_request() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        const N: usize = 16;
        let slot = Arc::new(NamesSlot::new(Duration::from_secs(3600), NAMES_TIMEOUT));
        let calls = Arc::new(AtomicUsize::new(0));
        // Concurrent requests while it fails, then requests after.
        let tasks: Vec<_> = (0..N)
            .map(|_| {
                let (slot, calls) = (slot.clone(), calls.clone());
                tokio::spawn(async move {
                    slot.get(move || async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        for _ in 0..N {
                            tokio::task::yield_now().await;
                        }
                        None
                    })
                    .await
                })
            })
            .collect();
        for t in tasks {
            assert!(t.await.unwrap().is_empty());
        }
        for _ in 0..N {
            let calls = calls.clone();
            let names = slot
                .get(move || async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    None
                })
                .await;
            assert!(names.is_empty());
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_failed_listing_is_retried_after_the_back_off() {
        // No back-off: the next request asks again, and a success is kept.
        let slot = Arc::new(NamesSlot::new(Duration::ZERO, NAMES_TIMEOUT));
        assert!(slot.get(|| async { None }).await.is_empty());
        assert_eq!(slot.get(|| async { Some(names_of(1)) }).await.len(), 1);
        let kept = slot.get(|| async { panic!("listed after success") }).await;
        assert_eq!(kept.len(), 1);
    }

    #[tokio::test]
    async fn a_request_dropped_mid_listing_does_not_start_a_second() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let slot = Arc::new(NamesSlot::new(NAMES_RETRY, NAMES_TIMEOUT));
        let calls = Arc::new(AtomicUsize::new(0));
        let (started_tx, started) = tokio::sync::oneshot::channel();
        let (finish, finish_rx) = tokio::sync::oneshot::channel::<()>();
        let first = {
            let (slot, calls) = (slot.clone(), calls.clone());
            tokio::spawn(async move {
                slot.get(move || async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    let _ = started_tx.send(());
                    finish_rx.await.ok()?;
                    Some(names_of(3))
                })
                .await
            })
        };
        started.await.unwrap();
        // Its client goes away while it lists.
        first.abort();
        assert!(first.await.unwrap_err().is_cancelled());
        let second = {
            let (slot, calls) = (slot.clone(), calls.clone());
            tokio::spawn(async move {
                slot.get(move || async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Some(names_of(1))
                })
                .await
            })
        };
        finish.send(()).unwrap();
        // The first listing's answer, not a second listing's.
        assert_eq!(second.await.unwrap().len(), 3);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_hung_listing_times_out_and_backs_off() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let slot = Arc::new(NamesSlot::new(NAMES_RETRY, NAMES_TIMEOUT));
        let calls = Arc::new(AtomicUsize::new(0));
        let hang = |calls: Arc<AtomicUsize>| {
            move || async move {
                calls.fetch_add(1, Ordering::SeqCst);
                std::future::pending::<Option<PluginNames>>().await
            }
        };
        let started = Instant::now();
        assert!(slot.get(hang(calls.clone())).await.is_empty());
        assert!(started.elapsed() >= NAMES_TIMEOUT);
        // Backing off: no second listing.
        assert!(slot.get(hang(calls.clone())).await.is_empty());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        // After the back-off it asks again.
        tokio::time::advance(NAMES_RETRY).await;
        let names = slot.get(|| async { Some(names_of(2)) }).await;
        assert_eq!(names.len(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn a_panicked_listing_backs_off_like_a_failure() {
        let slot = Arc::new(NamesSlot::new(NAMES_RETRY, NAMES_TIMEOUT));
        assert!(
            slot.get(|| async { panic!("listing panicked") })
                .await
                .is_empty()
        );
        let again = slot.get(|| async { panic!("retried at once") }).await;
        assert!(again.is_empty());
        tokio::time::advance(NAMES_RETRY).await;
        assert_eq!(slot.get(|| async { Some(names_of(1)) }).await.len(), 1);
    }

    /// A pipeline that counts its `sources()` calls; everything else is
    /// unused.
    #[derive(Debug, Default)]
    pub(crate) struct CountingOps {
        pub(crate) calls: std::sync::atomic::AtomicUsize,
        pub(crate) fail: bool,
    }

    impl OpsApi for CountingOps {
        fn crawler(&self) -> crate::ops::CrawlerRuntime {
            unimplemented!()
        }
        fn sync_crawler(&self) -> crate::ops::BoxFuture<'_, ()> {
            unimplemented!()
        }
        fn stats(&self) -> crate::ops::BoxFuture<'_, crate::ops::StatsResponse> {
            unimplemented!()
        }
        fn sources(
            &self,
        ) -> crate::ops::BoxFuture<'_, Result<Vec<crate::ops::Source>, crate::ops::OpsError>>
        {
            Box::pin(async {
                self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                // Let the other requests arrive while it lists.
                for _ in 0..16 {
                    tokio::task::yield_now().await;
                }
                if self.fail {
                    Err(crate::ops::OpsError::Internal("store busy".into()))
                } else {
                    Ok(Vec::new())
                }
            })
        }
        fn patch_source(
            &self,
            _: u8,
            _: crate::ops::SourcePatch,
            _: bool,
        ) -> crate::ops::BoxFuture<'_, Result<crate::ops::Source, crate::ops::OpsError>> {
            unimplemented!()
        }
        fn patch_source_credentials(
            &self,
            _: u8,
            _: Vec<(String, Option<crate::ops::Secret>)>,
            _: Option<Vec<String>>,
        ) -> crate::ops::BoxFuture<'_, Result<crate::ops::Source, crate::ops::OpsError>> {
            unimplemented!()
        }
        fn network(&self) -> crate::ops::NetworkCheck {
            unimplemented!()
        }
        fn restart_network_check(&self) -> Result<crate::ops::NetworkCheck, crate::ops::OpsError> {
            unimplemented!()
        }
    }

    /// Through the per-pipeline cache: concurrent first requests, and
    /// requests while the listing fails, each pipeline listing once.
    /// Paused time: the back-off can't run out mid-test however slow
    /// the runner.
    #[tokio::test(start_paused = true)]
    async fn each_pipeline_lists_once_through_the_cache() {
        use std::sync::atomic::Ordering;
        const N: usize = 16;
        for fail in [false, true] {
            let ops = Arc::new(CountingOps {
                fail,
                ..CountingOps::default()
            });
            let dyn_ops: Arc<dyn OpsApi> = ops.clone();
            let gate = Arc::new(tokio::sync::Barrier::new(N));
            let tasks: Vec<_> = (0..N)
                .map(|_| {
                    let (ops, gate) = (dyn_ops.clone(), gate.clone());
                    tokio::spawn(async move {
                        gate.wait().await;
                        names_for(ops).await
                    })
                })
                .collect();
            for t in tasks {
                assert!(t.await.unwrap().is_empty());
            }
            for _ in 0..N {
                names_for(dyn_ops.clone()).await;
            }
            assert_eq!(ops.calls.load(Ordering::SeqCst), 1, "fail: {fail}");
        }
    }

    /// A listed source as `sources()` gives it, with only what
    /// [`plugin_name`] reads set.
    fn listed(plugin: &str, name: &str, consent: &str, finds_private: bool) -> crate::ops::Source {
        serde_json::from_value(serde_json::json!({
            "agents": { "count": 1, "enforced": false, "max": 1 },
            "consent": consent, "consent_required": false, "consent_version": "",
            "credentials": [], "editable": [],
            "egress": { "live": null, "setting": null, "warnings": [] },
            "enabled": true, "endpoints": [], "finds_private": finds_private,
            "health": { "harvested_24h": 0, "last_error": null, "last_run": null,
                "running": true, "stored_24h": 0, "unverified": 0 },
            "id": 0, "kinds": ["discovery"], "name": name, "needs": null, "networks": ["bt"],
            "not_yet_editable": [], "password_required": false, "plugin": plugin,
            "priority": "normal", "purge_pending": false, "restart_required": false,
            "risk": "low", "schedule": { "default": [], "enforced": false, "windows": [] },
            "state": "enabled", "version": "1"
        }))
        .unwrap()
    }

    /// SRC-11c: a Sonarr or Radarr grab of a torrent that's also stored
    /// publicly adds the webhooks' bit to that row. The webhooks source is
    /// consent None, yet a public viewer never sees it named, nor can pick
    /// it as a facet; the signed-in admin sees it, marked private.
    #[test]
    fn a_source_whose_finds_are_private_is_never_named_to_the_public() {
        let names: PluginNames = [
            listed("dht", "Mainline DHT", "none", false),
            listed("arr_webhooks", "Sonarr and Radarr webhooks", "none", true),
        ]
        .into_iter()
        .map(plugin_name)
        .collect();
        assert!(names["dht"].public);
        assert!(!names["arr_webhooks"].public);
        let c = Catalogue::of(
            [(0u8, "dht"), (1, "arr_webhooks")]
                .into_iter()
                .map(|(id, plugin)| SourceEntry {
                    id,
                    plugin: plugin.into(),
                    name: names[plugin].name.clone(),
                    public: Some(names[plugin].public),
                    always_adult: Some(names[plugin].always_adult),
                    attribution: None,
                })
                .collect(),
        );
        // Stored publicly: found by the DHT and by the webhook, no
        // private-source flag.
        let r = row(0b11, Some(0), 0);
        let public = c.provenance(&r, &[], Viewer::Public, closing(Viewer::Public, 0), false);
        assert_eq!(plugins(&public), ["dht"]);
        assert_eq!(c.hit_source(&r, Viewer::Public).unwrap().plugin, "dht");
        assert!(!c.shows_plugin("arr_webhooks", Viewer::Public));
        let admin = c.provenance(&r, &[], Viewer::Admin, closing(Viewer::Admin, 0), false);
        let mut seen = plugins(&admin);
        seen.sort_unstable();
        assert_eq!(seen, ["arr_webhooks", "dht"]);
        assert!(
            admin
                .sources
                .iter()
                .any(|s| s.plugin == "arr_webhooks" && s.private)
        );
        assert!(c.shows_plugin("arr_webhooks", Viewer::Admin));
    }

    #[test]
    fn plugin_names_follow_the_class() {
        let c = catalogue();
        for p in ["dht", "prowlarr", "nyaa", "gone", "never-registered"] {
            assert!(c.shows_plugin(p, Viewer::Admin));
        }
        assert!(c.shows_plugin("dht", Viewer::Public));
        assert!(c.shows_plugin("nyaa", Viewer::Public));
        for p in ["prowlarr", "gone", "never-registered"] {
            assert!(!c.shows_plugin(p, Viewer::Public), "{p}");
        }
    }

    #[test]
    fn differences_name_only_what_disagrees() {
        let r = row(0b1, Some(0), 0);
        let same = Claims {
            name: Some(r.name.clone()),
            size: Some(r.size),
            files: (0..3)
                .map(|i| ClaimedFile {
                    path: format!("f{i}"),
                    size: None,
                })
                .collect(),
            ..Claims::default()
        };
        let d = differences(&r, &same);
        assert!(d.matches && d.name.is_none() && d.size.is_none() && d.file_count.is_none());
        // Nothing stated is nothing to disagree with.
        assert!(differences(&r, &Claims::default()).matches);

        let long = "é".repeat(MAX_NAME);
        let other = Claims {
            name: Some(long.clone()),
            size: Some(5),
            files: vec![ClaimedFile {
                path: "x".into(),
                size: None,
            }],
            ..Claims::default()
        };
        let d = differences(&r, &other);
        assert!(!d.matches);
        let name = d.name.unwrap();
        assert!(name.claimed.len() <= MAX_NAME && long.starts_with(&name.claimed));
        assert_eq!(name.verified, r.name);
        assert_eq!(
            d.size,
            Some(ClaimedNumber {
                claimed: 5,
                verified: 4_000
            })
        );
        assert_eq!(
            d.file_count,
            Some(ClaimedNumber {
                claimed: 1,
                verified: 3
            })
        );
    }

    #[test]
    fn a_claimed_list_cut_at_the_limit_is_at_least_that_many() {
        let mut r = row(0b1, Some(0), 0);
        r.file_count = MAX_FILES as u64 + 50;
        let cut = Claims {
            files: vec![
                ClaimedFile {
                    path: "x".into(),
                    size: None,
                };
                MAX_FILES
            ],
            ..Claims::default()
        };
        assert!(differences(&r, &cut).file_count.is_none());
        r.file_count = 10;
        assert!(differences(&r, &cut).file_count.is_some());
    }
}
