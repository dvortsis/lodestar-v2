//! The runtime contract between a source plugin and the rest of Lodestar
//! (architecture §18.1).

use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use lodestar_metainfo::InfoHash;
use lodestar_store::SourceId;
use tokio::sync::{mpsc, oneshot, watch};

use crate::claims::{Claims, Provenance};
use crate::egress::Endpoints;
use crate::http::{Client, Fetch, HostLimiter, NoEgress};
use crate::manifest::{Manifest, Policy, UserLimits};
use crate::state::{MemoryState, PluginState};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// How a streamed lookup ended (CR-1a-S). It carries no peers: they came
/// as batches. A finder never sends [`Terminal::SourceFailed`]; a dropped
/// terminal sender reads as it, never as success.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Terminal {
    Complete = 0,
    Deadline = 1,
    Cancelled = 2,
    SourceFailed = 3,
}

impl Terminal {
    pub const ALL: [Terminal; 4] = [
        Terminal::Complete,
        Terminal::Deadline,
        Terminal::Cancelled,
        Terminal::SourceFailed,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Terminal::Complete => "complete",
            Terminal::Deadline => "deadline",
            Terminal::Cancelled => "cancelled",
            Terminal::SourceFailed => "source_failed",
        }
    }
}

/// An accepted streaming lookup (CR-1a-S): bounded peer batches as they
/// arrive, and a separate terminal. Dropping it cancels the work.
#[derive(Debug)]
pub struct LookupSession {
    pub batches: mpsc::Receiver<Vec<SocketAddr>>,
    pub terminal: oneshot::Receiver<Terminal>,
}

/// A streaming admission: `Some` acknowledges ownership with the session,
/// allocated only once the finder admits the request; `None` rejects.
pub type SessionAdmission = oneshot::Sender<Option<LookupSession>>;

/// A bounded peer lookup. `Some` acknowledges ownership; `None` rejects
/// without consuming an attempt. Dropping either receiver cancels work.
#[derive(Debug)]
pub struct PeerRequest {
    pub key: InfoHash,
    pub admit: oneshot::Sender<Option<oneshot::Receiver<Vec<SocketAddr>>>>,
    /// Streaming peers (CR-1a-S, `dht.streaming_peers`): the pool asks for
    /// a [`LookupSession`]. A finder that streams answers here and drops
    /// `admit`; one that doesn't answers `admit` as before and drops this.
    /// `None` when the switch is off. Declared before `permit` for the same
    /// reason as `admit`.
    pub session: Option<SessionAdmission>,
    /// Coordinated admission (CR-ADM): this request's slot at the finder.
    /// A finder holds it for as long as the request holds a slot and
    /// drops it to give the slot back. `None` when the switch is off.
    /// Keep it after `admit`: fields drop in order, so a request dropped
    /// whole closes its admission before its permit returns, and the pool
    /// reads the closed admission before it can reuse the permit.
    pub permit: Option<tokio::sync::OwnedSemaphorePermit>,
}

/// A source of keys (and, later, claims, name hints and enrichment).
///
/// Plugins are compiled in. Each runs as one task that [`run`]s until its
/// context's shutdown fires; everything it finds goes out through the
/// context's [`Emitter`].
///
/// [`run`]: SourcePlugin::run
pub trait SourcePlugin: Send + Sync {
    fn manifest(&self) -> &Manifest;

    /// Politeness caps, config schema, placement and schedule (manifest
    /// v2). Plugins that don't say get [`Policy::STRICT`].
    fn policy(&self) -> &Policy {
        &Policy::STRICT
    }

    /// Where its requests may go (SRC-5's egress host list): its
    /// manifest's own endpoints, unless the plugin's settings name them
    /// (a torrent cache's list). `None` reaches nothing at all.
    fn endpoints(&self) -> Option<Endpoints> {
        Some(Endpoints::manifest(self.manifest().endpoints))
    }

    /// Whether its settings can be written through the API
    /// (`PATCH /sources/{id}`'s `config`). Plugins that don't say can't.
    fn config_editable(&self) -> bool {
        false
    }

    /// The settings it was built with, in the form [`check_config`] saves;
    /// `None` for a plugin whose settings can't be written.
    ///
    /// [`check_config`]: SourcePlugin::check_config
    fn config_json(&self) -> Option<String> {
        None
    }

    /// Checks settings the user sent against the plugin's own rules, and
    /// gives the form to save. They apply at the next start, when the
    /// plugin is built from what's saved. A refusal names the rule, never
    /// a value. Plugins whose settings can't be written refuse all.
    fn check_config(&self, _json: &str) -> Result<String, ConfigRefusal> {
        Err(ConfigRefusal("this source has no settings to change"))
    }

    /// Whether it reads its credentials once, when it's built, and keeps
    /// using those until the next start. A credential saved since then
    /// is shown as waiting for a restart (`restart_required`). Plugins
    /// that read them fresh at each run don't say.
    fn pins_credentials(&self) -> bool {
        false
    }

    /// Whether everything it saves at a stop has landed. A plugin that
    /// overruns its stop is aborted, and the stop still counts as clean
    /// only if this reads `true`: the abort lost nothing. Writes through
    /// its kit's state land one by one, so a plugin with no other save at
    /// the stop needn't say. **A plugin that saves state of its own at the
    /// stop (the DHT's routing table, say) must override this,** reading
    /// `false` from when that state can change until its last save has
    /// landed.
    fn saved_at_stop(&self) -> bool {
        true
    }

    fn run(&self, ctx: SourceCtx) -> BoxFuture<'_, Result<(), PluginError>>;
}

/// Why settings were refused: names the rule, never a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConfigRefusal(pub &'static str);

impl std::fmt::Display for ConfigRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

#[derive(Debug)]
pub struct PluginError(pub String);

impl std::fmt::Display for PluginError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for PluginError {}

/// What a running plugin gets.
#[derive(Debug)]
pub struct SourceCtx {
    pub source: SourceId,
    pub emitter: Emitter,
    /// Keys the fetch pool wants peers for. Set only for plugins of kind
    /// [`PeerFinder`](crate::Kind::PeerFinder); never carries a
    /// `private_source` key.
    pub peer_requests: Option<mpsc::Receiver<PeerRequest>>,
    /// Optional unsolicited peer updates, bypassing the have-filter. Owned
    /// requests return their terminal batch through `PeerRequest::admit`,
    /// never through this lossy emitter.
    pub peer_replies: Option<Emitter>,
    pub shutdown: Shutdown,
    /// State and HTTP pacing.
    pub kit: Kit,
}

/// A plugin's own state store and its HTTP client, paced per host
/// (§18.1).
#[derive(Debug, Clone)]
pub struct Kit {
    pub state: Arc<dyn PluginState>,
    /// The only way the plugin sends HTTP. Its limiter also holds the
    /// poll and full-scrape gates.
    pub http: Client,
    /// Where the plugin parses a `.torrent` it fetched: the node's parse
    /// pool once the host sets it ([`Kit::with_parses`]), a pool of its
    /// own until then.
    pub parses: crate::parse::Parses,
}

impl Kit {
    /// The client's limiter takes `policy`'s caps met with the user's
    /// settings.
    pub fn new(
        state: Arc<dyn PluginState>,
        fetch: Arc<dyn Fetch>,
        policy: &Policy,
        user: &UserLimits,
    ) -> Kit {
        Kit::with_limiter(state, fetch, HostLimiter::new(policy.limits(user)))
    }

    /// A kit for `plugin`, on its own policy.
    pub fn for_plugin(
        plugin: &dyn SourcePlugin,
        state: Arc<dyn PluginState>,
        fetch: Arc<dyn Fetch>,
        user: &UserLimits,
    ) -> Kit {
        Kit::new(state, fetch, plugin.policy(), user)
    }

    pub fn with_limiter(
        state: Arc<dyn PluginState>,
        fetch: Arc<dyn Fetch>,
        limiter: HostLimiter,
    ) -> Kit {
        Kit {
            state,
            http: Client::new(fetch, limiter),
            parses: crate::parse::Parses::main(lodestar_metainfo::Limits::DEFAULT.max_info_bytes),
        }
    }

    /// The same kit, parsing within `parses`: the host's node pool.
    pub fn with_parses(mut self, parses: crate::parse::Parses) -> Kit {
        self.parses = parses;
        self
    }

    pub fn limiter(&self) -> &HostLimiter {
        self.http.limiter()
    }
}

impl Default for Kit {
    /// In-memory state, no egress ([`NoEgress`]: every request fails and
    /// nothing leaves the machine) and [`Policy::STRICT`]'s caps.
    fn default() -> Kit {
        Kit::new(
            Arc::new(MemoryState::new()),
            Arc::new(NoEgress),
            &Policy::STRICT,
            &UserLimits::default(),
        )
    }
}

/// One key as a plugin reports it: the discovery event (§18.1). The DHT
/// sends bare keys; feeds add claims and provenance, boxed so a bare key
/// stays small.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub key: InfoHash,
    /// Peers known to have it, if any. Used for this fetch only, never
    /// stored (§18.7).
    pub peers: Vec<SocketAddr>,
    /// The plugin's own harvest strategy code, for per-strategy metrics.
    pub strategy: u8,
    /// Found only through a private tracker, Usenet account, private
    /// announce channel or your own client: never sent to public peer
    /// finding (§18.7, BEP 27).
    pub private_source: bool,
    /// A user is waiting on it: it jumps the fetch queue.
    pub interest: bool,
    /// CR-HINT-FIRST (`dht.hint_first`): the DHT holds a fresh responder
    /// hint for it, so the pool may ask for it in its T1 tier. The pool
    /// honours it only from the DHT plugin's source with the switch on
    /// (`PoolConfig::hint_sources`); from any other source it's ignored.
    pub hint: bool,
    /// What the source asserted about the key. The [`Emitter`] clamps it
    /// to the [`claims`](crate::claims) limits.
    pub claims: Option<Box<Claims>>,
    pub provenance: Option<Box<Provenance>>,
    /// A usenet item's key (UN-0's `UsenetKey`), built only by
    /// [`Found::usenet`]. Such a find is stored as a usenet item and goes
    /// nowhere else: never to the fetch pool, peer finding or a hash
    /// check, since it has no swarm hash. Its [`key`](Found::key) then
    /// holds only a writer-map key (the usenet key's first 20 bytes, so
    /// maps keyed by `key` keep finds apart), never a swarm hash: nothing
    /// may look it up, fetch it or compare it with an info hash.
    pub usenet: Option<[u8; 32]>,
}

impl Found {
    pub fn key(key: InfoHash, strategy: u8) -> Found {
        Found {
            key,
            peers: Vec::new(),
            strategy,
            private_source: false,
            interest: false,
            hint: false,
            claims: None,
            provenance: None,
            usenet: None,
        }
    }

    /// A usenet result (UN-1), keyed by the indexer's id and the result's
    /// GUID (`lodestar_store::unverified::UsenetKey`), always
    /// `private_source` (§18.7). `Err` for an empty part or one over
    /// 1,024 bytes.
    pub fn usenet(indexer: &str, guid: &str, strategy: u8) -> Result<Found, lodestar_store::Error> {
        let key = *lodestar_store::unverified::UsenetKey::new(indexer, guid)?.as_bytes();
        let mut prefix = [0u8; 20];
        prefix.copy_from_slice(&key[..20]);
        let mut found = Found::key(InfoHash(prefix), strategy);
        found.usenet = Some(key);
        found.private_source = true;
        Ok(found)
    }

    /// A usenet result ([`Found::usenet`]): never an info hash.
    pub fn is_usenet(&self) -> bool {
        self.usenet.is_some()
    }

    pub fn with_peers(mut self, peers: Vec<SocketAddr>) -> Found {
        self.peers = peers;
        self
    }

    /// Attaches claims; empty ones are dropped.
    pub fn with_claims(mut self, claims: Claims) -> Found {
        self.claims = (!claims.is_empty()).then(|| Box::new(claims));
        self
    }

    pub fn with_provenance(mut self, provenance: Provenance) -> Found {
        self.provenance = Some(Box::new(provenance));
        self
    }

    /// Cuts claims and provenance to their limits.
    pub fn clamp(&mut self) {
        if let Some(c) = &mut self.claims {
            c.clamp();
            if c.is_empty() {
                self.claims = None;
            }
        }
        if let Some(p) = &mut self.provenance {
            p.clamp();
        }
    }
}

/// A [`Found`] stamped with its source and time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Discovery {
    pub source: SourceId,
    pub found: Found,
    /// Unix seconds.
    pub at: i64,
    /// Peers answering the pool's request (through
    /// [`SourceCtx::peer_replies`]), not a discovery.
    pub reply: bool,
}

/// Sends discoveries to the pipeline.
#[derive(Debug, Clone)]
pub struct Emitter {
    source: SourceId,
    tx: mpsc::Sender<Discovery>,
    dropped: Arc<AtomicU64>,
    replies: bool,
}

/// The pipeline has shut down.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Closed;

impl Emitter {
    pub fn new(source: SourceId, tx: mpsc::Sender<Discovery>) -> Emitter {
        Emitter {
            source,
            tx,
            dropped: Arc::default(),
            replies: false,
        }
    }

    /// An emitter for peer replies (see [`SourceCtx::peer_replies`]).
    pub fn replies(source: SourceId, tx: mpsc::Sender<Discovery>) -> Emitter {
        Emitter {
            replies: true,
            ..Emitter::new(source, tx)
        }
    }

    pub fn source(&self) -> SourceId {
        self.source
    }

    /// Waits for room. Importers use this, so a flood backs up into the
    /// importer rather than into memory.
    pub async fn emit(&self, found: Found) -> Result<(), Closed> {
        self.tx.send(self.stamp(found)).await.map_err(|_| Closed)
    }

    /// Never waits: live sources use this, and a key that finds the
    /// pipeline full is dropped and counted.
    pub fn try_emit(&self, found: Found) -> bool {
        match self.tx.try_send(self.stamp(found)) {
            Ok(()) => true,
            Err(_) => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
                false
            }
        }
    }

    /// Keys dropped by [`try_emit`](Emitter::try_emit) so far.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    fn stamp(&self, mut found: Found) -> Discovery {
        found.clamp();
        Discovery {
            source: self.source,
            found,
            at: unix_now(),
            reply: self.replies,
        }
    }
}

/// Resolves once shutdown has been requested.
#[derive(Debug, Clone)]
pub struct Shutdown(watch::Receiver<bool>);

impl Shutdown {
    /// A trigger and the receiver plugins hold.
    pub fn new() -> (watch::Sender<bool>, Shutdown) {
        let (tx, rx) = watch::channel(false);
        (tx, Shutdown(rx))
    }

    pub fn is_requested(&self) -> bool {
        *self.0.borrow()
    }

    /// Returns when shutdown is requested or the trigger is dropped.
    pub async fn requested(&mut self) {
        let _ = self.0.wait_for(|v| *v).await;
    }
}

pub(crate) fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

#[cfg(test)]
mod usenet_tests {
    use super::*;

    #[test]
    fn a_usenet_find_is_private_and_keyed_by_its_usenet_key() {
        let f = Found::usenet("7", "a1b2c3", 1).unwrap();
        assert!(f.is_usenet() && f.private_source);
        let key = *lodestar_store::unverified::UsenetKey::new("7", "a1b2c3")
            .unwrap()
            .as_bytes();
        assert_eq!(f.usenet, Some(key));
        assert_eq!(f.key.0[..], key[..20]);
        assert!(f.claims.is_none() && f.peers.is_empty() && !f.interest);
        assert!(!Found::key(InfoHash([1; 20]), 0).is_usenet());
        // An empty or over-long part makes no find.
        assert!(Found::usenet("", "g", 1).is_err());
        assert!(Found::usenet("7", &"g".repeat(1025), 1).is_err());
    }
}
