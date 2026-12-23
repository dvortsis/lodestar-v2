//! The general enrichment runtime (ENR-10, `docs/decisions/2026-11-12-ENR-10.md`):
//! what may be sent to a service such as Wikidata or TMDB, and what
//! becomes of the answer.
//!
//! - no ineligible item is ever handed to a plugin (a property test over
//!   stored items and switches, through the running runtime): private,
//!   held, hidden, filtered, Adult, unverified, partial, unconsented, off,
//!   behind a tripped kill switch;
//! - only the parsed title, year and type are sent, never the hash, the
//!   raw name or a file name;
//! - the day's cap, the cache (hit and miss), interest before the
//!   backfill, and a restart going on where it stopped;
//! - an answer is judged by the core before storage, stricter only, and a
//!   held one is never stored;
//! - the refile's judged-bytes budget in its Items phase;
//! - each plugin's terms (ENR-terms): no background walk unless allowed,
//!   the adult marker, a stale claim refreshed and dropped on a miss, the
//!   retention sweep (bounded, only its own source, a clock stepping back
//!   included, and a property test over random terms, claims and clocks),
//!   and only a redistributable answer renaming the record.
//!
//! No fixed sleeps: every wait is for a condition, with a 10 s deadline.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lodestar_bencode::{OwnedValue, to_vec};
use lodestar_classify::{ContentType, Record, ResolvedVia};
use lodestar_filter::{
    Action, Core, CsList, Engine, Handle, Lists, Switches as CoreSwitches, TermSet,
};
use lodestar_metainfo::{Info, InfoHash};
use lodestar_pipeline::enrich::{enrich_with_rule, file_infos};
use lodestar_pipeline::identify::{
    self, Config, IdentifySource, IdentifyStats, Ineligible, Interest, STRATEGY, Switches,
};
use lodestar_pipeline::source_adult::AdultSources;
use lodestar_pipeline::unverified::{self, Ctx, Phase, REFILE_JUDGED_BYTES, UnverifiedStats};
use lodestar_sources::claims::{self, AltTitle, ExternalId};
use lodestar_sources::identify::{
    Identification, Identifier, Lookup, MediaKind, Query, Retention, Terms,
};
use lodestar_sources::{
    BoxFuture, Consent, Discovery, Emitter, Endpoint, Fetch, Found, HostLimiter, HttpError, Kind,
    Kit, Manifest, MemoryState, Network, PluginError, PluginState as _, Policy, Priority, Request,
    Response, Risk, Shutdown, SourceCtx, SourcePlugin,
};
use lodestar_store::unverified::{Network as Net, NewUnverified};
use lodestar_store::{
    ClassCorrection, NewTorrent, SourceId, SourceState, Store, StoreConfig, flags,
};
use proptest::prelude::*;
use tokio::sync::mpsc;

#[path = "support/remote.rs"]
mod remote;

const T: i64 = 1_700_000_000;
const DEADLINE: Duration = Duration::from_secs(10);

static MANIFEST: Manifest = Manifest {
    id: "test-identify",
    name: "Test identification",
    version: "1",
    kinds: &[Kind::Enrichment],
    networks: &[Network::Bt],
    endpoints: &[],
    risk: Risk::Low,
    consent: Consent::Account,
    default_priority: Priority::Normal,
    enabled_by_default: false,
    always_adult: false,
    finds_private: false,
};

/// An info dict named `name` holding one 900 MB video file.
fn info_dict(name: &str) -> Vec<u8> {
    info_with_file(name, &format!("{}.mkv", name.replace(' ', ".")))
}

/// An info dict named `name` holding one 900 MB file called `file`.
fn info_with_file(name: &str, file: &str) -> Vec<u8> {
    let mut f = BTreeMap::new();
    f.insert(b"length".to_vec(), OwnedValue::Int(900 << 20));
    f.insert(
        b"path".to_vec(),
        OwnedValue::List(vec![OwnedValue::from(file)]),
    );
    let mut d = BTreeMap::new();
    d.insert(
        b"files".to_vec(),
        OwnedValue::List(vec![OwnedValue::Dict(f)]),
    );
    d.insert(b"name".to_vec(), OwnedValue::from(name));
    d.insert(b"piece length".to_vec(), OwnedValue::Int(1 << 18));
    d.insert(b"pieces".to_vec(), OwnedValue::Bytes(vec![0; 20 * 3600]));
    to_vec(&OwnedValue::Dict(d))
}

/// Stores a verified torrent named `name`, classified Adult when `adult`
/// (as an Is adult rule makes it), with `extra` flags.
fn put(
    store: &mut Store,
    name: &str,
    source: SourceId,
    extra: i64,
    adult: bool,
) -> (i64, InfoHash) {
    put_raw(store, name, &info_dict(name), source, extra, adult)
}

fn put_raw(
    store: &mut Store,
    name: &str,
    raw: &[u8],
    source: SourceId,
    extra: i64,
    adult: bool,
) -> (i64, InfoHash) {
    let raw = raw.to_vec();
    let info = Info::parse(&raw).unwrap();
    let id = store
        .insert(&[NewTorrent {
            info: &info,
            raw_info: None,
            discovered_at: T,
            metadata_at: T,
            extra_flags: extra & !flags::REMOTE_UNVERIFIED,
            source,
        }])
        .unwrap()[0]
        .id();
    // A remote row comes only from a worker's record (WK-12's rail):
    // set its bit as one would leave it.
    if extra & flags::REMOTE_UNVERIFIED != 0 {
        remote::mark_remote_unverified(store, id);
    }
    let files = file_infos(
        &info.files,
        info.path_encoding,
        lodestar_classify::payload::Layout::of(&info),
    );
    let e = enrich_with_rule(name, &files, adult.then_some(true));
    store.set_enrichments(&[(id, e)]).unwrap();
    (id, info.swarm_hashes().next().unwrap())
}

/// A movie's name the parser reads a title and year from.
fn movie(i: usize, word: &str) -> String {
    format!("Item{i} {word} Film 2010 1080p BluRay x264")
}

/// A store with the plugin's source registered, enabled and consented to
/// (its Account credential stored), and a DHT source.
fn store() -> (Store, SourceId, SourceId) {
    let mut s = Store::open_in_memory(StoreConfig::default()).unwrap();
    let dht = s.register_source("dht", "1", 0).unwrap();
    let src = s.register_source(MANIFEST.id, "1", 0).unwrap();
    s.update_source_secrets(
        src,
        &[("api_key", b"sealed")],
        &[],
        Some(SourceState::Enabled),
    )
    .unwrap();
    // As the runtime records them when it starts, for `stored_title`.
    s.set_plugin_state(src, identify::TERMS_KEY, Some(&OPEN.record()))
        .unwrap();
    (s, dht, src)
}

/// The core with stand-in term lists: `lexa` is sexual, `rolea` a child
/// role, so "rolea lexa" is a CS pattern hit.
fn stand_in() -> Arc<Handle> {
    let lists = Lists {
        sexual: TermSet::of(&["lexa"]),
        child_roles: TermSet::of(&["rolea"]),
        codes: TermSet::of(&["codex"]),
    };
    Arc::new(Handle::new(Engine::new(Core::new(
        lists,
        CsList::default(),
        CoreSwitches::default(),
    ))))
}

fn rules(filter: &Handle, rows: &[(&str, Action)]) {
    let rows = rows
        .iter()
        .enumerate()
        .map(|(n, (q, a))| lodestar_store::RuleRow {
            id: n as i64 + 1,
            query: (*q).into(),
            action: a.code(),
            enabled: true,
            shadow_until: None,
            unless_query: None,
        })
        .collect();
    filter.update_engine(|e| {
        let notes = e.load_rules(&lodestar_store::RuleSet {
            rules: rows,
            ..Default::default()
        });
        assert!(notes.is_empty(), "{notes:?}");
        e.version += 1;
    });
}

#[derive(Default)]
struct Flags {
    tripped: AtomicBool,
}

impl Switches for Flags {
    fn kill_switch_tripped(&self) -> bool {
        self.tripped.load(Ordering::SeqCst)
    }
}

/// A plugin that records every query, sends each as one request through
/// its kit, and answers with `answer`.
struct Recorder {
    queries: Mutex<Vec<Query>>,
    answer: Mutex<Option<Identification>>,
    kinds: Vec<MediaKind>,
    fail: AtomicBool,
    /// Never answers the first lookup.
    hang_first: AtomicBool,
    terms: Terms,
    /// Waits here before each request, as a request waits in its client
    /// for the host's pacing, until the test lets it go.
    hold: Option<Arc<Hold>>,
}

/// Where a lookup waits before its request: `waiting` counts lookups that
/// reached it, and each permit added lets one go on.
struct Hold {
    waiting: AtomicU64,
    go: tokio::sync::Semaphore,
}

impl Default for Hold {
    fn default() -> Hold {
        Hold {
            waiting: AtomicU64::new(0),
            go: tokio::sync::Semaphore::new(0),
        }
    }
}

/// The loosest terms: these tests are about ENR-10's runtime, and
/// `identify_terms.rs` tests each rule of ENR-terms.
const OPEN: Terms = Terms {
    background_walk: true,
    redistribute: true,
    retention: Retention::DEFAULT,
    attribution: None,
    adult_marker_required: false,
};

impl Recorder {
    fn new(answer: Option<Identification>) -> Arc<Recorder> {
        Arc::new(Recorder {
            queries: Mutex::default(),
            answer: Mutex::new(answer),
            kinds: MediaKind::ALL.to_vec(),
            fail: AtomicBool::new(false),
            hang_first: AtomicBool::new(false),
            terms: OPEN,
            hold: None,
        })
    }

    fn with_terms(answer: Option<Identification>, terms: Terms) -> Arc<Recorder> {
        let mut r = Arc::try_unwrap(Recorder::new(answer)).ok().unwrap();
        r.terms = terms;
        Arc::new(r)
    }

    fn titles(&self) -> Vec<String> {
        self.queries
            .lock()
            .unwrap()
            .iter()
            .map(|q| q.title().to_owned())
            .collect()
    }
}

impl Identifier for Recorder {
    fn manifest(&self) -> &Manifest {
        &MANIFEST
    }

    fn terms(&self) -> &Terms {
        &self.terms
    }

    fn kinds(&self) -> &[MediaKind] {
        &self.kinds
    }

    fn min_interval(&self) -> Duration {
        Duration::ZERO
    }

    fn policy(&self) -> &Policy {
        static FAST: std::sync::OnceLock<Policy> = std::sync::OnceLock::new();
        FAST.get_or_init(fast)
    }

    fn lookup<'a>(
        &'a self,
        kit: &'a Kit,
        query: &'a Query,
    ) -> BoxFuture<'a, Result<Lookup, PluginError>> {
        Box::pin(async move {
            self.queries.lock().unwrap().push(query.clone());
            if let Some(hold) = &self.hold {
                hold.waiting.fetch_add(1, Ordering::SeqCst);
                hold.go.acquire().await.unwrap().forget();
            }
            let url = format!(
                "https://api.example.test/search?q={}&y={}",
                query.title().replace(' ', "+"),
                query.year().unwrap_or(0)
            );
            let _ = kit.http.send(&Request::get(&url)).await;
            if self.hang_first.swap(false, Ordering::SeqCst) {
                std::future::pending::<()>().await;
            }
            if self.fail.load(Ordering::SeqCst) {
                return Err(PluginError("down".into()));
            }
            Ok(match &*self.answer.lock().unwrap() {
                Some(a) => Lookup::Match(a.clone()),
                None => Lookup::NoMatch,
            })
        })
    }
}

/// A [`Fetch`] that records every request and answers 200, or the next
/// of the answers a test queued.
#[derive(Default)]
struct Wire(Mutex<Vec<Request>>, Mutex<VecDeque<Response>>);

impl Fetch for Wire {
    fn fetch<'a>(&'a self, req: &'a Request) -> BoxFuture<'a, Result<Response, HttpError>> {
        self.0.lock().unwrap().push(req.clone());
        let res = self.1.lock().unwrap().pop_front().unwrap_or(Response {
            status: 200,
            headers: Vec::new(),
            body: b"{}".to_vec(),
        });
        Box::pin(async { Ok(res) })
    }
}

/// The runtime running as a source, with its context's parts.
struct Running {
    task: tokio::task::JoinHandle<Result<(), PluginError>>,
    stop: tokio::sync::watch::Sender<bool>,
    found: mpsc::Receiver<Discovery>,
    interest: Interest,
    stats: Arc<IdentifyStats>,
    wire: Arc<Wire>,
    /// The kit's limiter (clones share its hosts).
    limiter: HostLimiter,
}

impl Running {
    async fn stop(self) -> mpsc::Receiver<Discovery> {
        let _ = self.stop.send(true);
        let _ = self.task.await;
        self.found
    }
}

#[allow(clippy::too_many_arguments)]
fn run(
    plugin: Arc<dyn Identifier>,
    store: Arc<Mutex<Store>>,
    filter: Arc<Handle>,
    adult: AdultSources,
    switches: Arc<Flags>,
    source: SourceId,
    config: Config,
    state: Arc<MemoryState>,
    opened: &[i64],
) -> Running {
    run_rearming(
        plugin, store, filter, adult, switches, source, config, state, opened, None,
    )
}

/// [`run`], the runtime raising `reenrich` (the writer's backfill flag)
/// when recording its terms marks torrents.
#[allow(clippy::too_many_arguments)]
fn run_rearming(
    plugin: Arc<dyn Identifier>,
    store: Arc<Mutex<Store>>,
    filter: Arc<Handle>,
    adult: AdultSources,
    switches: Arc<Flags>,
    source: SourceId,
    config: Config,
    state: Arc<MemoryState>,
    opened: &[i64],
    reenrich: Option<Arc<AtomicBool>>,
) -> Running {
    let (mut src, interest) =
        IdentifySource::new(plugin, store, filter, adult, switches, config).unwrap();
    if let Some(flag) = reenrich {
        src = src.with_reenrich(flag);
    }
    // Opened before the runtime starts, so they're first in line.
    for &id in opened {
        assert!(interest.opened(id));
    }
    let stats = src.stats();
    let (tx, found) = mpsc::channel(256);
    let (stop, shutdown) = Shutdown::new();
    let wire = Arc::new(Wire::default());
    // Fast enough for tests; the runtime's own pacing is what's tested.
    let limiter = HostLimiter::new(fast().limits(&Default::default()));
    let kit = Kit::with_limiter(state, wire.clone(), limiter.clone());
    let ctx = SourceCtx {
        source,
        emitter: Emitter::new(source, tx),
        peer_requests: None,
        peer_replies: None,
        shutdown,
        kit,
    };
    let task = tokio::spawn(async move { src.run(ctx).await });
    Running {
        task,
        stop,
        found,
        interest,
        stats,
        wire,
        limiter,
    }
}

fn fast() -> Policy {
    Policy {
        caps: lodestar_sources::Caps {
            per_host: lodestar_sources::HostRate::per_second(1000),
            ..lodestar_sources::Caps::STRICT
        },
        ..Policy::STRICT
    }
}

/// Fast pacing, no background: only what the test opens is looked up.
fn interest_only() -> Config {
    Config {
        background: false,
        ..background()
    }
}

/// Noon UTC on a fixed day: the day's count never rolls over mid-test.
fn noon() -> i64 {
    20_000 * 86_400 + 43_200
}

fn background() -> Config {
    Config {
        idle: Duration::from_millis(10),
        clock: noon,
        ..Config::default()
    }
}

/// Waits for `cond`, failing with `what` after the deadline.
async fn until(what: &str, mut cond: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + DEADLINE;
    while !cond() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

fn n(c: &AtomicU64) -> u64 {
    c.load(Ordering::SeqCst)
}

fn answer(canonical: &str) -> Identification {
    Identification {
        ids: vec![
            ExternalId {
                scheme: "imdb".into(),
                value: "tt0111161".into(),
            },
            ExternalId {
                scheme: "wikidata".into(),
                value: "Q172241".into(),
            },
        ],
        canonical_title: Some(canonical.into()),
        alt_titles: vec![AltTitle {
            language: "ja".into(),
            title: "某映画".into(),
        }],
        genres: vec!["Drama".into()],
        year: Some(1994),
        confidence: 92,
        adult: Some(false),
    }
}

/// The facts one generated item is stored with.
#[derive(Debug, Clone)]
struct Spec {
    adult: bool,
    /// Found by an always-adult source.
    masked: bool,
    hidden: bool,
    private: bool,
    bep27: bool,
    floor: bool,
    not_adult: bool,
    unverified: bool,
    partial: bool,
    /// Your rule matches it now: hide, drop or quarantine.
    rule: Option<Action>,
}

fn spec() -> impl Strategy<Value = Spec> {
    let rule = prop_oneof![
        3 => Just(None),
        1 => Just(Some(Action::Hide)),
        1 => Just(Some(Action::Drop)),
        1 => Just(Some(Action::Quarantine)),
    ];
    (
        proptest::collection::vec(proptest::bool::weighted(0.2), 10),
        rule,
    )
        .prop_map(|(b, rule)| Spec {
            adult: b[0],
            masked: b[1],
            hidden: b[2],
            private: b[3],
            bep27: b[4],
            floor: b[5],
            not_adult: b[6],
            unverified: b[7],
            partial: b[8],
            rule,
        })
}

fn rule_word(a: Option<Action>) -> &'static str {
    match a {
        None => "Plain",
        Some(Action::Hide) => "Hidex",
        Some(Action::Drop) => "Dropx",
        Some(_) => "Quarx",
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 32, ..ProptestConfig::default() })]

    /// Whatever is stored and whatever the switches say, the plugin is
    /// handed exactly the eligible items, through the running runtime.
    #[test]
    fn no_ineligible_item_is_ever_handed_to_a_plugin(
        specs in proptest::collection::vec(spec(), 1..7),
        tripped in proptest::bool::weighted(0.2),
        enabled in proptest::bool::weighted(0.8),
        consented in proptest::bool::weighted(0.8),
    ) {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async move {
            let (mut s, dht, src) = store();
            let sukebei = s.register_source("sukebei", "1", 0).unwrap();
            let mask = AdultSources(1 << sukebei.get());
            if !consented {
                s.update_source_secrets(src, &[], &["api_key"], None).unwrap();
            }
            if !enabled {
                s.set_source_state(src, SourceState::Disabled).unwrap();
            }
            let filter = stand_in();
            let mut ids = Vec::new();
            let mut want = Vec::new();
            for (i, sp) in specs.iter().enumerate() {
                let name = movie(i, rule_word(sp.rule));
                if sp.unverified {
                    let key = [i as u8 + 100; 20];
                    let c = lodestar_store::claims::Claims {
                        name: Some(name.clone()),
                        ..Default::default()
                    };
                    let put = s.put_unverified(&[NewUnverified {
                        network: Net::Bt, key: &key, source: dht, private_source: false,
                        claims: Some(&c), at: T,
                    }]).unwrap();
                    let lodestar_store::unverified::Put::New(id) = put[0] else { panic!("new") };
                    assert!(s.torrent(id).unwrap().is_none());
                    ids.push(id);
                    continue;
                }
                let extra = if sp.hidden { flags::HIDDEN } else { 0 }
                    | if sp.private { flags::PRIVATE_SOURCE } else { 0 }
                    | if sp.bep27 {
                        if i % 2 == 0 { flags::PRIVATE } else { flags::REMOTE_UNVERIFIED }
                    } else {
                        0
                    }
                    | if sp.partial { flags::FILES_PARTIAL | flags::IMPORTED } else { 0 };
                let source = if sp.masked { sukebei } else { dht };
                let (id, key) = put(&mut s, &name, source, extra, sp.adult);
                if sp.not_adult {
                    s.set_correction(id, ClassCorrection { adult: Some(false), not_junk: false })
                        .unwrap();
                }
                if sp.floor {
                    filter.update(|core| core.cs.add_hash(key.0, lodestar_filter::Origin::Imported));
                }
                ids.push(id);
                // An always-adult source's find is adult whatever your
                // correction says.
                let adult = sp.adult || sp.masked;
                let ok = !tripped && enabled && consented && !adult
                    && !sp.hidden && !sp.private && !sp.bep27 && !sp.partial
                    && !sp.floor && sp.rule.is_none();
                if ok {
                    want.push(format!("Item{i} Plain Film"));
                }
            }
            rules(&filter, &[
                ("hidex", Action::Hide),
                ("dropx", Action::Drop),
                ("quarx", Action::Quarantine),
            ]);
            let flags = Flags::default();
            flags.tripped.store(tripped, Ordering::SeqCst);
            let plugin = Recorder::new(None);
            let r = run(plugin.clone(), Arc::new(Mutex::new(s)), filter, mask,
                Arc::new(flags), src, interest_only(), Arc::new(MemoryState::new()), &ids);
            let total = ids.len() as u64;
            until("every item", || n(&r.stats.done) + n(&r.stats.deferred) >= total).await;
            r.stop().await;
            let mut got = plugin.titles();
            got.sort();
            want.sort();
            assert_eq!(got, want);
        });
    }
}

/// A torrent paired with a held hash is held.
#[test]
fn a_held_hashs_partner_is_held() {
    let (mut s, dht, src) = store();
    let engine = stand_in().current();
    let flags = Flags::default();
    let ctx = identify::GateCtx {
        manifest: &MANIFEST,
        source: src,
        kinds: &MediaKind::ALL,
        adult: AdultSources::default(),
        switches: &flags,
    };
    let (id, key) = put(&mut s, &movie(0, "Plain"), dht, 0, false);
    let other = [0x5a; 20];
    s.connection()
        .execute(
            "INSERT INTO swarm_pair_keys (k, sealed)
             VALUES (pair_k(?1), pair_open(?1, ?2)), (pair_k(?2), pair_open(?2, ?1))",
            [&key.0[..], &other[..]],
        )
        .unwrap();
    assert!(
        identify::check(&mut s, &engine, ctx, id, T)
            .unwrap()
            .is_ok()
    );
    s.connection()
        .execute(
            "INSERT INTO tombstones (hash, rule, at) VALUES (?1, 'CS-2a', 0)",
            [&other[..]],
        )
        .unwrap();
    let got = identify::check(&mut s, &engine, ctx, id, T).unwrap();
    assert_eq!(got.err(), Some(Ineligible::Held));
    // On a child-safety list by its own hash, before the engine knows.
    s.connection()
        .execute_batch("DELETE FROM tombstones")
        .unwrap();
    s.connection()
        .execute(
            "INSERT INTO cs_hashes (hash, origin, added_at) VALUES (?1, 1, 0)",
            [&key.0[..]],
        )
        .unwrap();
    let got = identify::check(&mut s, &engine, ctx, id, T).unwrap();
    assert_eq!(got.err(), Some(Ineligible::Held));
}

/// The gate's reasons, one condition at a time, from the store: private,
/// held, Adult, consent not given.
#[test]
fn each_refusal_has_its_reason() {
    let (mut s, dht, src) = store();
    let filter = stand_in();
    let engine = filter.current();
    let flags = Flags::default();
    let kinds = MediaKind::ALL;
    let ctx = identify::GateCtx {
        manifest: &MANIFEST,
        source: src,
        kinds: &kinds,
        adult: AdultSources::default(),
        switches: &flags,
    };
    let (plain, _) = put(&mut s, &movie(0, "Plain"), dht, 0, false);
    let (private, _) = put(
        &mut s,
        &movie(1, "Plain"),
        dht,
        flags::PRIVATE_SOURCE,
        false,
    );
    let (adult, _) = put(&mut s, &movie(2, "Plain"), dht, 0, true);
    let (held, h) = put(&mut s, &movie(3, "Plain"), dht, 0, false);
    filter.update(|core| core.cs.add_hash(h.0, lodestar_filter::Origin::Imported));
    let engine2 = filter.current();
    let (unnamed, _) = put(&mut s, "New Folder", dht, 0, false);
    // BEP 27 private, verified or (a remote worker's row) not yet.
    let (bep27, _) = put(&mut s, &movie(4, "Plain"), dht, flags::PRIVATE, false);
    let (remote, _) = put(
        &mut s,
        &movie(5, "Plain"),
        dht,
        flags::REMOTE_UNVERIFIED,
        false,
    );
    // An uninformative name over a show's episode: classified TV from its
    // files, but the name says nothing, so nothing is sent.
    let raw = info_with_file("New Folder (2)", "Show.Name.S01E02.1080p.WEB-DL.mkv");
    let (episode, _) = put_raw(&mut s, "New Folder (2)", &raw, dht, 0, false);
    let why = |s: &mut Store, e: &Engine, id| identify::check(s, e, ctx, id, T).unwrap().err();
    let c = identify::check(&mut s, &engine, ctx, plain, T)
        .unwrap()
        .unwrap();
    assert_eq!(
        (c.query.title(), c.query.year(), c.query.kind()),
        ("Item0 Plain Film", Some(2010), MediaKind::Movie)
    );
    assert_eq!(
        why(&mut s, &engine, private),
        Some(Ineligible::PrivateSource)
    );
    assert_eq!(why(&mut s, &engine, bep27), Some(Ineligible::PrivateSource));
    assert_eq!(
        why(&mut s, &engine, remote),
        Some(Ineligible::PrivateSource)
    );
    assert_eq!(
        lodestar_classify::ContentType::from_code(s.content_type(episode).unwrap().unwrap()),
        Some(ContentType::Tv),
        "a kind the plugin serves"
    );
    assert_eq!(why(&mut s, &engine, episode), Some(Ineligible::NoQuery));
    assert_eq!(why(&mut s, &engine, adult), Some(Ineligible::Adult));
    assert_eq!(
        why(&mut s, &engine, held),
        None,
        "the old engine didn't hold it"
    );
    assert_eq!(why(&mut s, &engine2, held), Some(Ineligible::Held));
    assert_eq!(why(&mut s, &engine2, unnamed), Some(Ineligible::NoQuery));
    // A kind the plugin doesn't serve sends nothing.
    let music_only = identify::GateCtx {
        kinds: &[MediaKind::Music],
        ..ctx
    };
    assert_eq!(
        identify::check(&mut s, &engine2, music_only, plain, T)
            .unwrap()
            .err(),
        Some(Ineligible::NoQuery)
    );
    // An Is adult rule now, though stored as a film.
    filter.update_engine(|e| e.load_class_rules(&[(1, "plain".into(), true)]));
    assert_eq!(
        why(&mut s, &filter.current(), plain),
        Some(Ineligible::Adult)
    );
    // Marked for reclassification: its kind may be stale, so it waits.
    s.mark_unenriched(&[plain]).unwrap();
    assert_eq!(why(&mut s, &engine, plain), Some(Ineligible::Pending));
    // Consent withdrawn: plugin-wide, before anything about the item.
    s.update_source_secrets(src, &[], &["api_key"], None)
        .unwrap();
    assert_eq!(why(&mut s, &engine, plain), Some(Ineligible::NoConsent));
    flags.tripped.store(true, Ordering::SeqCst);
    assert_eq!(why(&mut s, &engine, plain), Some(Ineligible::KillSwitch));
}

/// An always-adult source's find is Adult at the gate, and to
/// [`identify::adult_now`], whatever its correction says.
#[test]
fn an_always_adult_sources_find_is_adult_at_the_gate_under_any_correction() {
    let (mut s, _dht, src) = store();
    let sukebei = s.register_source("sukebei", "1", 0).unwrap();
    let mask = AdultSources(1 << sukebei.get());
    let filter = stand_in();
    let engine = filter.current();
    let flags = Flags::default();
    let kinds = MediaKind::ALL;
    let ctx = identify::GateCtx {
        manifest: &MANIFEST,
        source: src,
        kinds: &kinds,
        adult: mask,
        switches: &flags,
    };
    let (found, _) = put(&mut s, &movie(0, "Plain"), sukebei, 0, false);
    s.set_correction(
        found,
        ClassCorrection {
            adult: Some(false),
            not_junk: false,
        },
    )
    .unwrap();
    assert_eq!(
        identify::check(&mut s, &engine, ctx, found, T)
            .unwrap()
            .err(),
        Some(Ineligible::Adult)
    );
    assert!(identify::adult_now(&mut s, &engine, mask, found, T).unwrap());
    // Without the source in the mask, the correction is all there is.
    let plain = identify::GateCtx {
        adult: AdultSources::default(),
        ..ctx
    };
    assert_eq!(
        identify::check(&mut s, &engine, plain, found, T)
            .unwrap()
            .err(),
        None
    );
}

/// Only the parsed title and year leave: never the hash (hex or raw), the
/// raw name or a file name, in the query or on the wire.
#[tokio::test]
async fn only_the_parsed_title_and_year_are_sent() {
    let (mut s, dht, src) = store();
    let name = movie(0, "Plain");
    let (id, key) = put(&mut s, &name, dht, 0, false);
    let plugin = Recorder::new(None);
    let r = run(
        plugin.clone(),
        Arc::new(Mutex::new(s)),
        stand_in(),
        AdultSources::default(),
        Arc::default(),
        src,
        interest_only(),
        Arc::new(MemoryState::new()),
        &[id],
    );
    until("the lookup", || n(&r.stats.done) >= 1).await;
    let wire = r.wire.clone();
    r.stop().await;
    assert_eq!(plugin.titles(), vec!["Item0 Plain Film"]);
    let hex: String = key.0.iter().map(|b| format!("{b:02x}")).collect();
    let sent = wire.0.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    for req in sent {
        let text = format!("{req:?}");
        for bad in [
            hex.as_str(),
            &hex.to_uppercase(),
            "1080p",
            "BluRay",
            "x264",
            ".mkv",
        ] {
            assert!(!text.contains(bad), "{bad} in {text}");
        }
        assert!(
            req.url.contains("Item0+Plain+Film") && req.url.contains("y=2010"),
            "{}",
            req.url
        );
    }
}

/// A match is emitted under the key as ids and a details section that
/// holds the confidence, cached as a hit; a miss is cached too, so neither
/// is asked again while fresh.
#[tokio::test]
async fn hits_and_misses_are_cached() {
    let (mut s, dht, src) = store();
    let (hit, key) = put(&mut s, &movie(0, "Plain"), dht, 0, false);
    let (miss, _) = put(&mut s, &movie(1, "Plain"), dht, 0, false);
    let store = Arc::new(Mutex::new(s));
    let state = Arc::new(MemoryState::new());
    let plugin = Recorder::new(Some(answer("The Film")));
    let mut r = run(
        plugin.clone(),
        store.clone(),
        stand_in(),
        AdultSources::default(),
        Arc::default(),
        src,
        interest_only(),
        state.clone(),
        &[hit],
    );
    let d = tokio::time::timeout(DEADLINE, r.found.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (d.source, d.found.key, d.found.strategy),
        (src, key, STRATEGY)
    );
    assert!(!d.found.private_source);
    let c = d.found.claims.as_deref().unwrap();
    let det = c.details.as_deref().unwrap();
    assert_eq!(det.match_confidence, Some(92));
    assert_eq!(det.canonical_title.as_deref(), Some("The Film"));
    assert_eq!(det.genres, vec!["drama"]);
    assert_eq!(c.ids.len(), 2);
    assert!(c.name.is_none() && c.files.is_empty());
    *plugin.answer.lock().unwrap() = None;
    assert!(r.interest.opened(miss));
    until("the miss", || n(&r.stats.missed) == 1).await;
    // Both again: both cached, nothing sent.
    assert!(r.interest.opened(hit));
    assert!(r.interest.opened(miss));
    until("the cache", || n(&r.stats.cached) == 2).await;
    r.stop().await;
    assert_eq!(plugin.titles().len(), 2);
    // A failed lookup isn't cached: it's asked again.
    let plugin = Recorder::new(None);
    plugin.fail.store(true, Ordering::SeqCst);
    let (fresh, _) = put(
        &mut store.lock().unwrap(),
        &movie(2, "Plain"),
        dht,
        0,
        false,
    );
    let r = run(
        plugin.clone(),
        store,
        stand_in(),
        AdultSources::default(),
        Arc::default(),
        src,
        interest_only(),
        state,
        &[fresh, fresh],
    );
    until("two failures", || n(&r.stats.failed) == 2).await;
    r.stop().await;
}

/// Opened items go first; the background then walks the store, all
/// within one day's cap, and nothing goes once it's spent, an opened item
/// included.
#[tokio::test]
async fn interest_comes_before_the_capped_backfill() {
    let (mut s, dht, src) = store();
    let ids: Vec<i64> = (0..6)
        .map(|i| put(&mut s, &movie(i, "Plain"), dht, 0, false).0)
        .collect();
    let plugin = Recorder::new(None);
    let config = Config {
        per_day: 5,
        ..background()
    };
    let r = run(
        plugin.clone(),
        Arc::new(Mutex::new(s)),
        stand_in(),
        AdultSources::default(),
        Arc::default(),
        src,
        config,
        Arc::new(MemoryState::new()),
        &[ids[5], ids[4]],
    );
    // Two opened, three background, then the fourth is spent.
    until("the cap", || {
        n(&r.stats.looked_up) == 5 && n(&r.stats.deferred) >= 1
    })
    .await;
    // Spent: an opened item waits too, however long the runtime runs.
    assert!(r.interest.opened(ids[3]));
    let spent = n(&r.stats.deferred);
    until("more turns", || n(&r.stats.deferred) >= spent + 3).await;
    assert_eq!(n(&r.stats.looked_up), 5);
    r.stop().await;
    let got = plugin.titles();
    assert_eq!(
        got,
        [
            "Item5 Plain Film",
            "Item4 Plain Film",
            "Item0 Plain Film",
            "Item1 Plain Film",
            "Item2 Plain Film"
        ],
        "interest first"
    );
}

/// A restart goes on where the background stopped, with the day's count
/// it had.
#[tokio::test]
async fn a_restart_resumes_the_backfill() {
    let (mut s, dht, src) = store();
    for i in 0..4 {
        put(&mut s, &movie(i, "Plain"), dht, 0, false);
    }
    let store = Arc::new(Mutex::new(s));
    let state = Arc::new(MemoryState::new());
    let first = Recorder::new(None);
    let r = run(
        first.clone(),
        store.clone(),
        stand_in(),
        AdultSources::default(),
        Arc::default(),
        src,
        Config {
            per_day: 2,
            ..background()
        },
        state.clone(),
        &[],
    );
    // Two looked up, then the third is spent: both saved by then.
    until("the day's two", || {
        n(&r.stats.looked_up) == 2 && n(&r.stats.deferred) >= 1
    })
    .await;
    r.stop().await;
    assert_eq!(first.titles(), ["Item0 Plain Film", "Item1 Plain Film"]);
    assert!(state.get(identify::CURSOR_KEY).await.unwrap().is_some());
    // Restarted with a cap of 3 the same day: one more, after the cursor.
    let again = Recorder::new(None);
    let r = run(
        again.clone(),
        store,
        stand_in(),
        AdultSources::default(),
        Arc::default(),
        src,
        Config {
            per_day: 3,
            ..background()
        },
        state,
        &[],
    );
    until("one more, then spent", || {
        n(&r.stats.looked_up) == 1 && n(&r.stats.deferred) >= 1
    })
    .await;
    r.stop().await;
    assert_eq!(
        again.titles(),
        ["Item2 Plain Film"],
        "the count and cursor survived"
    );
}

/// Runs `found` through the writer's ingest, with `enrichers` the
/// registered enrichment sources (none listed as adult enrichers).
fn ingest(
    store: &mut Store,
    filter: &Handle,
    found: &[Discovery],
    enrichers: u64,
) -> UnverifiedStats {
    ingest_out(store, filter, found, enrichers).0
}

fn ingest_out(
    store: &mut Store,
    filter: &Handle,
    found: &[Discovery],
    enrichers: u64,
) -> (UnverifiedStats, unverified::Ingested) {
    let stats = UnverifiedStats::default();
    let ctx = Ctx {
        quarantine_secs: 86_400,
        enrichers: lodestar_pipeline::adult_enrich::EnrichSources {
            listed: 0,
            kind: enrichers,
        },
        ..Ctx::default()
    };
    let out =
        unverified::ingest(store, &filter.current(), ctx, found, &stats, T, &|_, _| {}).unwrap();
    (stats, out)
}

fn discovery(key: InfoHash, source: SourceId, a: Identification) -> Discovery {
    let mut found = Found::key(key, STRATEGY).with_claims(a.into_claims());
    found.clamp();
    Discovery {
        source,
        found,
        at: T,
        reply: false,
    }
}

/// An answer is judged before storage with the torrent's verified name:
/// a clean one is stored as the plugin's v3 claims; a child-safety hit in
/// any field, alone or with the name, holds the hash and stores nothing;
/// your rule on it drops the plugin's claims only.
#[test]
fn answers_are_judged_before_storage() {
    let (mut s, dht, src) = store();
    let filter = stand_in();
    let bit = 1u64 << src.get();
    let (clean, ck) = put(&mut s, &movie(0, "Plain"), dht, 0, false);
    let st = ingest(
        &mut s,
        &filter,
        &[discovery(ck, src, answer("The Film"))],
        bit,
    );
    assert_eq!(n(&st.held), 0);
    let row = s.torrent_claims(clean).unwrap();
    let c = row
        .iter()
        .find(|c| c.source == src)
        .and_then(|c| c.claims.clone())
        .unwrap();
    assert_eq!(
        c.details.as_deref().and_then(|d| d.match_confidence),
        Some(92)
    );
    assert_eq!(c.ids.len(), 2);

    // A core pattern split between the canonical title and the genre.
    let (_, hk) = put(&mut s, &movie(1, "Plain"), dht, 0, false);
    let bad = Identification {
        genres: vec!["Lexa".into()],
        ..answer("A Rolea Story")
    };
    let st = ingest(&mut s, &filter, &[discovery(hk, src, bad)], bit);
    assert_eq!(n(&st.held), 1);
    assert!(s.held_among(&[hk.0]).unwrap()[0], "held");
    assert!(
        s.find(&hk).unwrap().is_none(),
        "the torrent is gone with it"
    );

    // Completed only by the verified name: still held.
    let (_, nk) = put(&mut s, "Lexa Film 2010 1080p BluRay x264", dht, 0, false);
    let st = ingest(&mut s, &filter, &[discovery(nk, src, answer("Rolea"))], bit);
    assert_eq!(n(&st.held), 1);
    assert!(s.held_among(&[nk.0]).unwrap()[0]);

    // Your rule drops the plugin's claims, holds nothing (stricter only:
    // the torrent's own metadata is judged on its own).
    rules(&filter, &[("badword", Action::Drop)]);
    let (rid, rk) = put(&mut s, &movie(3, "Plain"), dht, 0, false);
    let st = ingest(
        &mut s,
        &filter,
        &[discovery(rk, src, answer("Badword"))],
        bit,
    );
    assert_eq!((n(&st.held), n(&st.dropped)), (0, 1));
    assert!(s.torrent(rid).unwrap().is_some());
    assert!(
        s.torrent_claims(rid)
            .unwrap()
            .iter()
            .all(|c| c.source != src)
    );
}

/// The effective title of an ambiguous torrent resolves via the plugin's
/// stored answer; an informative name keeps its own.
#[test]
fn an_identification_resolves_an_ambiguous_title() {
    let (mut s, dht, src) = store();
    let filter = stand_in();
    let bit = 1u64 << src.get();
    let (id, key) = put(&mut s, "New Folder", dht, 0, false);
    ingest(
        &mut s,
        &filter,
        &[discovery(key, src, answer("The Film"))],
        bit,
    );
    let row = s.torrent(id).unwrap().unwrap();
    let tree = s.files(id).unwrap().unwrap();
    let files = file_infos(
        &tree.files,
        tree.encoding,
        lodestar_store::hold_sig::layout(row.piece_len, row.flags),
    );
    let class = lodestar_classify::classify(&row.name, &files);
    let before = s.enrichment(id).unwrap().unwrap();
    let after = identify::with_identified(&s, &row, &class, before.clone()).unwrap();
    let rec = Record::decode(&after.data).unwrap();
    assert_eq!(rec.release("title"), Some("The Film"));
    assert_eq!(rec.release("year"), Some("1994"));
    assert_eq!(rec.resolved, Some(ResolvedVia::Plugin));
    assert_eq!(
        (after.content_type, after.junk_score),
        (before.content_type, before.junk_score)
    );
    // Not from a source that found the torrent: a feed's canonical title
    // names nothing.
    let finder = lodestar_store::TorrentRow {
        sources: row.sources | bit,
        ..row.clone()
    };
    assert_eq!(
        identify::with_identified(&s, &finder, &class, before.clone()).unwrap(),
        before
    );
    // An informative name keeps its own title.
    let (fid, fkey) = put(&mut s, &movie(0, "Plain"), dht, 0, false);
    ingest(
        &mut s,
        &filter,
        &[discovery(fkey, src, answer("The Film"))],
        bit,
    );
    let row = s.torrent(fid).unwrap().unwrap();
    let class = lodestar_classify::classify(&row.name, &[]);
    let before = s.enrichment(fid).unwrap().unwrap();
    assert_eq!(
        identify::with_identified(&s, &row, &class, before.clone()).unwrap(),
        before
    );
    assert_eq!(
        ContentType::from_code(before.content_type),
        Some(ContentType::Movie)
    );
}

/// The refile's judged-bytes budget holds in its Items phase too:
/// unverified items with full sections and long claimed names end steps
/// early, every step moves on, and the sweep reaches every item
/// (`docs/decisions/2026-11-07-runner-followups.md`).
#[test]
fn an_items_refile_step_stops_at_its_judging_budget() {
    let (mut s, _, feed) = store();
    let section = claims::Details {
        alt_titles: (0..claims::MAX_ALT_TITLES)
            .map(|i| AltTitle {
                language: format!(
                    "x{}{}",
                    char::from(b'a' + (i % 26) as u8),
                    "x".repeat(i / 26)
                ),
                title: format!("title {i}"),
            })
            .collect(),
        genres: (0..claims::MAX_GENRES)
            .map(|i| format!("genre {i}"))
            .collect(),
        canonical_title: Some("Plain Show".into()),
        match_confidence: Some(90),
        ..claims::Details::default()
    };
    let long = |i: usize| format!("{i:03} {}", "word ".repeat(200));
    let mut one = claims::Claims {
        name: Some(long(0)),
        details: Some(Box::new(section.clone())),
        ..claims::Claims::default()
    };
    one.clamp();
    let cost = {
        let d = Discovery {
            source: feed,
            found: Found::key(InfoHash([1; 20]), 0).with_claims(one),
            at: T,
            reply: false,
        };
        unverified::judged_len(&unverified::store_claims(&d).unwrap(), None)
    };
    let rows = 2 * REFILE_JUDGED_BYTES / cost + 2;
    assert!(rows < 1000, "each row costs {cost}");
    let filter = stand_in();
    let batch: Vec<Discovery> = (0..rows)
        .map(|i| {
            let mut c = claims::Claims {
                name: Some(long(i)),
                details: Some(Box::new(section.clone())),
                ..claims::Claims::default()
            };
            c.clamp();
            let mut k = [0u8; 20];
            k[..8].copy_from_slice(&(i as u64 + 1).to_be_bytes());
            Discovery {
                source: feed,
                found: Found::key(InfoHash(k), 0).with_claims(c),
                at: T,
                reply: false,
            }
        })
        .collect();
    let st = ingest(&mut s, &filter, &batch, 0);
    assert_eq!(n(&st.stored), rows as u64);
    let ctx = Ctx {
        quarantine_secs: 86_400,
        ..Ctx::default()
    };
    let version = filter.current().version;
    let (mut after, mut steps) = (0, 0);
    loop {
        let st = unverified::refile_step(
            &mut s,
            &filter,
            version,
            Phase::Items,
            after,
            (0, 0),
            ctx,
            T,
            &|_, _| {},
        )
        .unwrap();
        assert!(!st.rejected);
        if st.end {
            break;
        }
        assert_ne!(st.after_item, after, "every step goes on");
        after = st.after_item;
        steps += 1;
    }
    assert!(steps >= 3, "{rows} rows of {cost} bytes took {steps} steps");
    // A rule now reaches every item.
    rules(&filter, &[("plain", Action::Drop)]);
    let version = filter.current().version;
    let (mut after, mut removed) = (0, 0);
    loop {
        let st = unverified::refile_step(
            &mut s,
            &filter,
            version,
            Phase::Items,
            after,
            (0, 0),
            ctx,
            T,
            &|_, _| {},
        )
        .unwrap();
        removed += st.removed;
        if st.end {
            break;
        }
        after = st.after_item;
    }
    assert_eq!(removed, rows);
}

/// An identification is an answer about a stored torrent, never a find:
/// no source bit, no rediscovery, no unverified item, and PRIVACY is never
/// cleared (runner, ENR-10).
#[test]
fn an_identification_is_never_a_find() {
    let (mut s, dht, src) = store();
    let filter = stand_in();
    let bit = 1u64 << src.get();
    let (id, key) = put(&mut s, &movie(0, "Plain"), dht, 0, false);
    let before = s.torrent(id).unwrap().unwrap();
    let (st, out) = ingest_out(
        &mut s,
        &filter,
        &[discovery(key, src, answer("The Film"))],
        bit,
    );
    assert_eq!(n(&st.on_torrent), 1);
    assert!(out.touched.is_empty(), "not a rediscovery");
    assert_eq!(out.identified, vec![id]);
    let after = s.torrent(id).unwrap().unwrap();
    assert_eq!(
        (after.sources, after.flags),
        (before.sources, before.flags),
        "no bit, no flag change"
    );
    // Marked so the backfill resolves the title.
    assert_ne!(
        s.enrichment(id).unwrap().map(|e| e.version),
        Some(lodestar_classify::ENRICHMENT_VERSION)
    );

    // The torrent deleted after the lookup: nothing is created.
    let (_, gk) = put(&mut s, &movie(1, "Plain"), dht, 0, false);
    s.delete_torrents(&[gk.0]).unwrap();
    let (st, out) = ingest_out(
        &mut s,
        &filter,
        &[discovery(gk, src, answer("The Film"))],
        bit,
    );
    assert_eq!((n(&st.refused), n(&st.stored)), (1, 0));
    assert!(out.identified.is_empty());
    assert!(
        s.unverified(Net::Bt, &gk.0).unwrap().is_none(),
        "never an unverified item"
    );

    // A private torrent: refused, its flags unchanged.
    for f in [flags::PRIVATE_SOURCE, flags::PRIVATE] {
        let (pid, pk) = put(&mut s, &movie(2, &format!("P{f}")), dht, f, false);
        let before = s.torrent(pid).unwrap().unwrap();
        let (st, _) = ingest_out(
            &mut s,
            &filter,
            &[discovery(pk, src, answer("The Film"))],
            bit,
        );
        assert_eq!(n(&st.refused), 1);
        let after = s.torrent(pid).unwrap().unwrap();
        assert_eq!((after.flags, after.sources), (before.flags, before.sources));
        assert!(s.torrent_claims(pid).unwrap().is_empty());
    }

    // Through a private source: refused.
    let (_, qk) = put(&mut s, &movie(3, "Plain"), dht, 0, false);
    let mut d = discovery(qk, src, answer("The Film"));
    d.found.private_source = true;
    let (st, _) = ingest_out(&mut s, &filter, &[d], bit);
    assert_eq!(n(&st.refused), 1);

    // A source that isn't an enrichment source takes the usual path.
    let (fid, fk) = put(&mut s, &movie(4, "Plain"), dht, 0, false);
    let (_, out) = ingest_out(
        &mut s,
        &filter,
        &[discovery(fk, src, answer("The Film"))],
        0,
    );
    assert!(out.identified.is_empty());
    assert_eq!(out.touched.len(), 1, "a feed's claims are a sighting");
    assert_ne!(s.torrent(fid).unwrap().unwrap().sources & bit, 0);
}

/// A details section is charged at what ingest judges for it, joined with
/// a worst-case verified name, so the writer's step budget bounds the
/// judged bytes (runner #557).
#[test]
fn the_claims_charge_counts_the_judged_bytes() {
    let src = SourceId::new(3).unwrap();
    let full = Identification {
        alt_titles: (0..claims::MAX_ALT_TITLES)
            .map(|i| AltTitle {
                language: "en".into(),
                title: format!("title {i} {}", "x".repeat(200)),
            })
            .collect(),
        genres: (0..claims::MAX_GENRES)
            .map(|i| format!("genre {i}"))
            .collect(),
        ..answer("The Film")
    };
    let d = discovery(InfoHash([1; 20]), src, full);
    let c = d.found.claims.as_deref().unwrap();
    let judged = unverified::details_judged_len(
        c.details.as_deref().unwrap(),
        &[None, Some(&"n".repeat(unverified::JUDGED_NAME_MAX))],
    );
    let kib = unverified::claims_kib(&d) as usize;
    assert!(kib * 1024 >= judged, "{kib} KiB for {judged} judged bytes");
    assert!(kib as u32 <= unverified::CLAIMS_STEP_KIB);
    // A step of `CLAIMS_STEP_KIB` holds a bounded number of these.
    let per_step = unverified::CLAIMS_STEP_KIB as usize / kib + 1;
    assert!(per_step * judged <= 2 * (unverified::CLAIMS_STEP_KIB as usize) * 1024);
    // No section: charged as before.
    let plain = Discovery {
        source: src,
        found: Found::key(InfoHash([2; 20]), 0),
        at: T,
        reply: false,
    };
    assert_eq!(unverified::claims_kib(&plain), 1);
}

/// Consent is read right before each lookup: a missing record, or one for
/// an older consent text or other endpoints, refuses.
#[test]
fn consent_must_cover_the_plugin_as_it_is() {
    static EXTERNAL: Manifest = Manifest {
        id: "test-external",
        consent: Consent::External,
        ..MANIFEST
    };
    let mut s = Store::open_in_memory(StoreConfig::default()).unwrap();
    let dht = s.register_source("dht", "1", 0).unwrap();
    let src = s.register_source(EXTERNAL.id, "1", 0).unwrap();
    let (id, _) = put(&mut s, &movie(0, "Plain"), dht, 0, false);
    let filter = stand_in();
    let flags = Flags::default();
    let kinds = MediaKind::ALL;
    let ctx = identify::GateCtx {
        manifest: &EXTERNAL,
        source: src,
        kinds: &kinds,
        adult: AdultSources::default(),
        switches: &flags,
    };
    let why = |s: &mut Store| {
        identify::check(s, &filter.current(), ctx, id, T)
            .unwrap()
            .err()
    };
    s.enable_source(src, None).unwrap();
    assert_eq!(why(&mut s), Some(Ineligible::NoConsent), "no record");
    s.enable_source(src, Some("external|t0 stale|1")).unwrap();
    assert_eq!(why(&mut s), Some(Ineligible::NoConsent), "an older text");
    let current = format!(
        "external|{}|1",
        lodestar_sources::consent::version(&EXTERNAL)
    );
    s.enable_source(
        src,
        Some(&format!(
            "external|{}|0",
            lodestar_sources::consent::version(&EXTERNAL)
        )),
    )
    .unwrap();
    assert_eq!(why(&mut s), Some(Ineligible::NoConsent), "declined");
    s.enable_source(src, Some(&current)).unwrap();
    assert_eq!(why(&mut s), None);
    s.set_source_state(src, SourceState::Disabled).unwrap();
    assert_eq!(why(&mut s), Some(Ineligible::SourceOff));
}

/// The backfill applies a stored identification: an ambiguous torrent's
/// record is resolved via the plugin and logged for the index, and
/// `mark_matched` marks it so a rewrite without its claims is redone.
#[test]
fn the_backfill_resolves_an_identified_title() {
    let (mut s, dht, src) = store();
    let filter = stand_in();
    let (id, key) = put(&mut s, "New Folder", dht, 0, false);
    let (plain, pkey) = put(&mut s, &movie(0, "Plain"), dht, 0, false);
    let head = s.reindex_head().unwrap();
    let bit = 1u64 << src.get();
    let batch = [
        discovery(key, src, answer("The Film")),
        discovery(pkey, src, answer("The Film")),
    ];
    let (_, out) = ingest_out(&mut s, &filter, &batch, bit);
    assert_eq!(out.identified, vec![id, plain]);
    let ctx = lodestar_pipeline::enrich::Backfill::default();
    while let Some(b) = lodestar_pipeline::enrich::enrich_stored_with(&mut s, 0, 64, &ctx).unwrap()
    {
        if b.enriched == 0 && !b.rejected {
            break;
        }
    }
    let rec = Record::decode(&s.enrichment(id).unwrap().unwrap().data).unwrap();
    assert_eq!(rec.resolved, Some(ResolvedVia::Plugin));
    assert_eq!(rec.release("title"), Some("The Film"));
    let plain_rec = Record::decode(&s.enrichment(plain).unwrap().unwrap().data).unwrap();
    assert_eq!(plain_rec.release("title"), Some("Item0 Plain Film"));
    assert_eq!(plain_rec.resolved, None);
    let logged: Vec<i64> = s
        .reindex_after(head, 100)
        .unwrap()
        .into_iter()
        .map(|(_, t)| t)
        .collect();
    assert!(logged.contains(&id), "logged for the index");
    // Only the ambiguous one needs marking again.
    assert_eq!(
        lodestar_pipeline::enrich::mark_matched(&mut s, &[id, plain]).unwrap(),
        vec![id]
    );
}

/// A plugin that never answers can't stall the runtime: the lookup times
/// out, counts as failed (charged to the day's count), and the next item
/// goes.
#[tokio::test]
async fn a_hung_lookup_times_out() {
    let (mut s, dht, src) = store();
    let (a, _) = put(&mut s, &movie(0, "Plain"), dht, 0, false);
    let (b, _) = put(&mut s, &movie(1, "Plain"), dht, 0, false);
    let plugin = Recorder::new(None);
    plugin.hang_first.store(true, Ordering::SeqCst);
    let state = Arc::new(MemoryState::new());
    let config = Config {
        // Past the client's one-second host floor, so the next lookup's
        // request can go within it.
        lookup_timeout: Duration::from_secs(2),
        ..interest_only()
    };
    let r = run(
        plugin.clone(),
        Arc::new(Mutex::new(s)),
        stand_in(),
        AdultSources::default(),
        Arc::default(),
        src,
        config,
        state.clone(),
        &[a, b],
    );
    until("the timeout, then the next lookup", || {
        n(&r.stats.failed) == 1 && n(&r.stats.missed) == 1
    })
    .await;
    r.stop().await;
    assert_eq!(plugin.titles(), ["Item0 Plain Film", "Item1 Plain Film"]);
    // Both charged to the day's count.
    let v = state.get(identify::BUDGET_KEY).await.unwrap().unwrap();
    assert_eq!(u32::from_be_bytes(v[8..12].try_into().unwrap()), 2);
}

/// A claim stamped `at` from `source` on torrent `id`.
fn claim_at(s: &mut Store, id: i64, source: SourceId, at: i64) {
    let c = lodestar_store::claims::Claims {
        details: Some(Box::new(lodestar_store::claims::Details {
            canonical_title: Some("The Film".into()),
            match_confidence: Some(92),
            ..Default::default()
        })),
        ..Default::default()
    };
    assert!(s.put_claims_at(id, source, &c, false, at).unwrap());
}

const DAY: i64 = 86_400;

/// A plugin whose terms don't allow bulk use is never walked in the
/// background, whatever the host asks: only what you open is looked up.
#[tokio::test]
async fn only_bulk_terms_walk_the_index() {
    let (mut s, dht, src) = store();
    let ids: Vec<i64> = (0..3)
        .map(|i| put(&mut s, &movie(i, "Plain"), dht, 0, false).0)
        .collect();
    let store = Arc::new(Mutex::new(s));
    let strict = Recorder::with_terms(None, Terms::STRICT);
    let (src_strict, _) = IdentifySource::new(
        strict.clone(),
        store.clone(),
        stand_in(),
        AdultSources::default(),
        Arc::new(Flags::default()),
        background(),
    )
    .unwrap();
    assert!(!src_strict.config().background, "forced off");
    drop(src_strict);
    let r = run(
        strict.clone(),
        store.clone(),
        stand_in(),
        AdultSources::default(),
        Arc::default(),
        src,
        background(),
        Arc::new(MemoryState::new()),
        &[ids[1]],
    );
    until("the opened item", || n(&r.stats.done) == 1).await;
    r.stop().await;
    assert_eq!(strict.titles(), vec!["Item1 Plain Film"]);
    // The control: terms that allow it walk every item.
    let open = Recorder::with_terms(None, OPEN);
    let r = run(
        open.clone(),
        store,
        stand_in(),
        AdultSources::default(),
        Arc::default(),
        src,
        background(),
        Arc::new(MemoryState::new()),
        &[],
    );
    until("the walk", || n(&r.stats.missed) == 3).await;
    r.stop().await;
}

/// An answer marked adult is always refused; an unmarked one is refused
/// unless the terms opt out. A refused answer is a miss and emits nothing.
#[tokio::test]
async fn the_adult_marker_decides() {
    let cases = [
        (Terms::STRICT, None, false),
        (Terms::STRICT, Some(true), false),
        (Terms::STRICT, Some(false), true),
        (OPEN, Some(true), false),
        (OPEN, None, true),
    ];
    for (i, (terms, marker, kept)) in cases.into_iter().enumerate() {
        let (mut s, dht, src) = store();
        let (id, _) = put(&mut s, &movie(i, "Plain"), dht, 0, false);
        let a = Identification {
            adult: marker,
            ..answer("The Film")
        };
        let mut r = run(
            Recorder::with_terms(Some(a), terms),
            Arc::new(Mutex::new(s)),
            stand_in(),
            AdultSources::default(),
            Arc::default(),
            src,
            interest_only(),
            Arc::new(MemoryState::new()),
            &[id],
        );
        until("the lookup", || n(&r.stats.done) == 1).await;
        let refused = n(&r.stats.refused_adult);
        let (matched, missed) = (n(&r.stats.matched), n(&r.stats.missed));
        let found = r.found.try_recv().is_ok();
        r.stop().await;
        assert_eq!(
            (refused, missed),
            (u64::from(!kept), u64::from(!kept)),
            "{i}"
        );
        assert_eq!((matched == 1, found), (kept, kept), "{i}");
    }
}

/// A claim past its refresh age is asked again on the next user interest,
/// though the cache holds a hit, and a miss drops it (and marks the
/// torrent for the backfill), leaving every other source's claim. A young
/// claim stays cached.
#[tokio::test]
async fn a_stale_claim_is_refreshed_and_a_miss_drops_it() {
    let (mut s, dht, src) = store();
    let (id, _) = put(&mut s, &movie(0, "Plain"), dht, 0, false);
    claim_at(&mut s, id, dht, noon() - 900 * DAY);
    let store = Arc::new(Mutex::new(s));
    let plugin = Recorder::new(Some(answer("The Film")));
    let flag = Arc::new(AtomicBool::new(false));
    let r = run_rearming(
        plugin.clone(),
        store.clone(),
        stand_in(),
        AdultSources::default(),
        Arc::default(),
        src,
        interest_only(),
        Arc::new(MemoryState::new()),
        &[id],
        Some(flag.clone()),
    );
    until("the hit", || n(&r.stats.matched) == 1).await;
    // The writer would store it; stamped now, it's young and cached.
    claim_at(&mut store.lock().unwrap(), id, src, noon());
    assert!(r.interest.opened(id));
    until("the cache", || n(&r.stats.cached) == 1).await;
    assert!(!flag.load(Ordering::Acquire), "nothing marked yet");
    // 160 days old: past the 150-day refresh age.
    claim_at(&mut store.lock().unwrap(), id, src, noon() - 160 * DAY);
    *plugin.answer.lock().unwrap() = None;
    assert!(r.interest.opened(id));
    until("the refresh", || n(&r.stats.refresh_dropped) == 1).await;
    r.stop().await;
    // X-claims-refile-rearm: the drop starts the writer's backfill pass.
    assert!(flag.load(Ordering::Acquire), "the backfill starts");
    assert_eq!(plugin.titles().len(), 2);
    let s = store.lock().unwrap();
    assert_eq!(s.claims_stored_at(id, src).unwrap(), None);
    assert_eq!(
        s.claims_stored_at(id, dht).unwrap(),
        Some(noon() - 900 * DAY),
        "another source's claim is never touched"
    );
    assert!(
        s.enrichment(id)
            .unwrap()
            .is_none_or(|e| e.version != lodestar_classify::ENRICHMENT_VERSION),
        "marked for the backfill"
    );
}

/// The running runtime sweeps its own expired claims, nobody opening
/// anything, and only its own.
#[tokio::test]
async fn the_runtime_sweeps_its_expired_claims() {
    let (mut s, dht, src) = store();
    let (old, _) = put(&mut s, &movie(0, "Plain"), dht, 0, false);
    let (young, _) = put(&mut s, &movie(1, "Plain"), dht, 0, false);
    claim_at(&mut s, old, src, noon() - 179 * DAY);
    claim_at(&mut s, young, src, noon() - 178 * DAY);
    claim_at(&mut s, old, dht, noon() - 900 * DAY);
    // More than one step's worth: a full step sweeps again at once.
    for i in 2..identify::SWEEP_BATCH + 4 {
        let id = put(&mut s, &movie(i, "Plain"), dht, 0, false).0;
        claim_at(&mut s, id, src, noon() - 400 * DAY);
    }
    let due = identify::SWEEP_BATCH as u64 + 3;
    let store = Arc::new(Mutex::new(s));
    let flag = Arc::new(AtomicBool::new(false));
    let r = run_rearming(
        Recorder::new(None),
        store.clone(),
        stand_in(),
        AdultSources::default(),
        Arc::default(),
        src,
        interest_only(),
        Arc::new(MemoryState::new()),
        &[],
        Some(flag.clone()),
    );
    until("the sweeps", || n(&r.stats.expired) == due).await;
    r.stop().await;
    // X-claims-refile-rearm: the expiry starts the writer's backfill pass.
    assert!(flag.load(Ordering::Acquire), "the backfill starts");
    let s = store.lock().unwrap();
    assert_eq!(s.claims_stored_at(old, src).unwrap(), None);
    assert_eq!(
        s.claims_stored_at(young, src).unwrap(),
        Some(noon() - 178 * DAY)
    );
    assert_eq!(
        s.claims_stored_at(old, dht).unwrap(),
        Some(noon() - 900 * DAY)
    );
}

/// One step deletes at most a batch, the next goes on, and a clock that
/// steps back keeps the high-water mark, so nothing outlives its limit.
/// A claim stamped beyond the slack has no age to trust and goes.
#[test]
fn the_sweep_is_bounded_resumable_and_never_steps_back() {
    let (mut s, dht, src) = store();
    let keep = Retention::DEFAULT;
    let now = noon();
    let ids: Vec<i64> = (0..identify::SWEEP_BATCH + 5)
        .map(|i| {
            let id = put(&mut s, &movie(i, "Plain"), dht, 0, false).0;
            claim_at(&mut s, id, src, now - 400 * DAY);
            id
        })
        .collect();
    let a = identify::sweep_expired(&mut s, src, &keep, now).unwrap();
    assert_eq!(a.dropped.len(), identify::SWEEP_BATCH);
    let b = identify::sweep_expired(&mut s, src, &keep, now).unwrap();
    assert_eq!(b.dropped.len(), 5);
    assert!(
        identify::sweep_expired(&mut s, src, &keep, now)
            .unwrap()
            .dropped
            .is_empty()
    );
    let mut all: Vec<i64> = a.dropped.into_iter().chain(b.dropped).collect();
    all.sort_unstable();
    assert_eq!(all, ids);

    let id = ids[0];
    claim_at(&mut s, id, src, now);
    // 178 days on, then the clock steps back 200 days: the mark holds.
    let later = now + 178 * DAY;
    assert_eq!(
        identify::sweep_expired(&mut s, src, &keep, later)
            .unwrap()
            .now,
        later
    );
    let back = identify::sweep_expired(&mut s, src, &keep, later - 200 * DAY).unwrap();
    assert_eq!(back.now, later);
    assert!(back.dropped.is_empty(), "178 days: kept");
    assert!(
        identify::sweep_expired(&mut s, src, &keep, now)
            .unwrap()
            .dropped
            .is_empty()
    );
    // A day on (by the mark), it's 179 days old: dropped.
    let next = identify::sweep_expired(&mut s, src, &keep, later + DAY).unwrap();
    assert_eq!(next.dropped, vec![id]);
    // Stamped more than the slack ahead of the mark: dropped.
    claim_at(
        &mut s,
        id,
        src,
        later + DAY + identify::FUTURE_SLACK_SECS + 1,
    );
    let ahead = identify::sweep_expired(&mut s, src, &keep, now).unwrap();
    assert_eq!(ahead.dropped, vec![id]);
    // Refreshing follows the same clock.
    assert!(identify::needs_refresh(&keep, now, now + 150 * DAY));
    assert!(!identify::needs_refresh(&keep, now, now + 149 * DAY));
    assert!(identify::needs_refresh(&keep, now + 2 * DAY, now));
}

/// The record that search, Torznab and export serve is renamed only by
/// a plugin whose recorded terms allow redistribution; one with no record
/// reads as not allowed.
#[test]
fn only_a_redistributable_answer_renames_the_record() {
    let (mut s, dht, src) = store();
    let (id, _) = put(&mut s, "New Folder", dht, 0, false);
    claim_at(&mut s, id, src, noon());
    let finders = s.torrent(id).unwrap().unwrap().sources;
    let title = |s: &Store| identify::stored_title(s, id, finders).unwrap().map(|t| t.0);
    assert_eq!(title(&s).as_deref(), Some("The Film"));
    assert!(identify::may_redistribute(&s, src).unwrap());
    let no = Terms {
        redistribute: false,
        ..OPEN
    };
    s.set_plugin_state(src, identify::TERMS_KEY, Some(&no.record()))
        .unwrap();
    assert_eq!(title(&s), None);
    s.set_plugin_state(src, identify::TERMS_KEY, None).unwrap();
    assert_eq!(title(&s), None, "no record: strict");
    s.set_plugin_state(src, identify::TERMS_KEY, Some(b"garbage"))
        .unwrap();
    assert_eq!(title(&s), None, "an unreadable record: strict");
}

/// The runtime records its plugin's terms where `stored_title` reads
/// them, and creates the retention mark before the plugin runs.
#[tokio::test]
async fn the_runtime_records_its_terms() {
    let (mut s, _, src) = store();
    s.set_plugin_state(src, identify::TERMS_KEY, None).unwrap();
    let store = Arc::new(Mutex::new(s));
    let r = run(
        Recorder::with_terms(None, Terms::STRICT),
        store.clone(),
        stand_in(),
        AdultSources::default(),
        Arc::default(),
        src,
        interest_only(),
        Arc::new(MemoryState::new()),
        &[],
    );
    let read = |key| store.lock().unwrap().plugin_state(src, key).unwrap();
    until("the terms record", || read(identify::TERMS_KEY).is_some()).await;
    until("the mark", || read(identify::CLOCK_KEY).is_some()).await;
    r.stop().await;
    let got = read(identify::TERMS_KEY).unwrap();
    assert_eq!(Terms::from_record(&got), Some(Terms::STRICT));
}

/// X-claims-refile-rearm: a runtime whose plugin's terms no longer allow
/// its answers to be passed on raises the writer's backfill flag when it
/// records them and marks torrents, so the titles leave the record now.
#[tokio::test]
async fn tightened_terms_start_the_backfill() {
    let (mut s, dht, src) = store();
    let (id, _) = put(&mut s, "New Folder", dht, 0, false);
    claim_at(&mut s, id, src, noon());
    let store = Arc::new(Mutex::new(s));
    let flag = Arc::new(AtomicBool::new(false));
    let r = run_rearming(
        Recorder::with_terms(None, Terms::STRICT),
        store.clone(),
        stand_in(),
        AdultSources::default(),
        Arc::default(),
        src,
        interest_only(),
        Arc::new(MemoryState::new()),
        &[],
        Some(flag.clone()),
    );
    until("the backfill flag", || flag.load(Ordering::Acquire)).await;
    r.stop().await;
    assert!(!identify::may_redistribute(&store.lock().unwrap(), src).unwrap());
}

/// A build that stops a plugin's answers from being passed on marks every
/// torrent holding them for the backfill, so the title they resolved
/// leaves the served record; recording the same terms again marks nothing.
#[test]
fn tightened_terms_take_the_title_back() {
    let (mut s, dht, src) = store();
    let (id, _) = put(&mut s, "New Folder", dht, 0, false);
    let (other, _) = put(&mut s, &movie(0, "Plain"), dht, 0, false);
    claim_at(&mut s, id, src, noon());
    claim_at(&mut s, other, dht, noon());
    let pending = |s: &Store, id| {
        s.enrichment(id)
            .unwrap()
            .is_none_or(|e| e.version != lodestar_classify::ENRICHMENT_VERSION)
    };
    assert!(!identify::record_terms(&mut s, src, &OPEN, noon()).unwrap());
    assert!(!pending(&s, id), "unchanged terms mark nothing");
    let tight = Terms {
        redistribute: false,
        ..OPEN
    };
    // The mark fails: the record stays redistributable, so a retry marks.
    s.connection()
        .execute_batch(
            "CREATE TEMP TRIGGER no_mark BEFORE UPDATE ON torrent_parsed
             BEGIN SELECT RAISE(ABORT, 'busy'); END;",
        )
        .unwrap();
    assert!(identify::record_terms(&mut s, src, &tight, noon()).is_err());
    assert!(!pending(&s, id));
    assert!(
        identify::may_redistribute(&s, src).unwrap(),
        "record unchanged"
    );
    s.connection()
        .execute_batch("DROP TRIGGER temp.no_mark;")
        .unwrap();
    assert!(
        identify::record_terms(&mut s, src, &tight, noon()).unwrap(),
        "the caller starts the backfill"
    );
    assert!(pending(&s, id), "marked for the backfill");
    assert!(!pending(&s, other), "another source's torrent isn't");
    assert!(!identify::may_redistribute(&s, src).unwrap());
}

/// The host's sweep covers every source with a terms record, running or
/// not, with the retention the record holds, and no other source.
#[test]
fn the_host_sweeps_sources_that_are_not_running() {
    let (mut s, dht, src) = store();
    let short = Terms {
        retention: Retention::days(30),
        ..OPEN
    };
    identify::record_terms(&mut s, src, &short, noon()).unwrap();
    let (id, _) = put(&mut s, &movie(0, "Plain"), dht, 0, false);
    claim_at(&mut s, id, src, noon() - 29 * DAY);
    claim_at(&mut s, id, dht, noon() - 900 * DAY);
    s.set_source_state(src, SourceState::Disabled).unwrap();
    let swept = identify::sweep_recorded(&mut s, noon()).unwrap();
    assert_eq!(swept.len(), 1, "only the source with a record");
    assert_eq!((swept[0].0, swept[0].1.dropped.clone()), (src, vec![id]));
    assert!(!swept[0].1.clock_ahead);
    assert_eq!(s.claims_stored_at(id, src).unwrap(), None);
    assert_eq!(
        s.claims_stored_at(id, dht).unwrap(),
        Some(noon() - 900 * DAY)
    );
    // A clock behind the mark is reported.
    let back = identify::sweep_recorded(&mut s, noon() - 10 * DAY).unwrap();
    assert!(back[0].1.clock_ahead);
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 32, ..ProptestConfig::default() })]

    /// Whatever the terms, claims and clock (stepping back included), after
    /// each sweep no claim of the plugin is older than its drop age by the
    /// high-water clock, none is stamped beyond the slack, every younger
    /// one is kept, and no other source's claim is touched.
    #[test]
    fn retention_holds_for_any_terms_claims_and_clocks(
        days in 0u64..400,
        claims in proptest::collection::vec((any::<bool>(), -500i64..5), 1..12),
        steps in proptest::collection::vec(-200i64..200, 1..8),
    ) {
        let (mut s, dht, src) = store();
        let keep = Retention::days(days);
        let start = noon();
        let mut rows = Vec::new();
        for (i, (own, offset)) in claims.iter().enumerate() {
            let id = put(&mut s, &movie(i, "Plain"), dht, 0, false).0;
            let source = if *own { src } else { dht };
            let at = start + offset * DAY;
            claim_at(&mut s, id, source, at);
            rows.push((id, source, at));
        }
        let mut clock = start;
        let mut high = i64::MIN;
        // Rows that were due under some mark so far: only those may be gone.
        let mut due = vec![false; rows.len()];
        for step in steps {
            clock += step * DAY;
            high = high.max(clock);
            let swept = identify::sweep_expired(&mut s, src, &keep, clock).unwrap();
            prop_assert_eq!(swept.now, high);
            prop_assert!(swept.dropped.len() < identify::SWEEP_BATCH);
            for (n, &(id, source, at)) in rows.iter().enumerate() {
                let got = s.claims_stored_at(id, source).unwrap();
                if source == dht {
                    prop_assert_eq!(got, Some(at));
                    continue;
                }
                due[n] |= at <= high - keep.drop_after()
                    || at > high + identify::FUTURE_SLACK_SECS;
                prop_assert_eq!(got, (!due[n]).then_some(at));
                // Independently of the formula: nothing kept is as old as
                // the (floored) limit.
                let limit = (days as i64).max(2) * DAY;
                prop_assert!(got.is_none() || high - at < limit);
            }
        }
    }
}

/// What can change while a lookup waits to send.
#[derive(Debug, Clone, Copy)]
enum Change {
    Nothing,
    KillSwitch,
    SourceOff,
    ConsentWithdrawn,
    Rule(Action),
    HashHeld,
    BecameAdult,
}

/// The gate is asked again when each request goes, not only when the
/// lookup starts: whatever changes between the two
/// (any plugin-wide condition, a rule, a hold, the item becoming Adult),
/// its request isn't sent and the answer is neither emitted nor cached.
/// With nothing changed, the one request goes.
/// The wire is the runtime's own client: a plugin handed that client
/// rather than the checked one would send in every case.
#[tokio::test]
async fn the_gate_is_asked_again_when_the_request_goes() {
    let changes = [
        Change::Nothing,
        Change::KillSwitch,
        Change::SourceOff,
        Change::ConsentWithdrawn,
        Change::Rule(Action::Hide),
        Change::Rule(Action::Drop),
        Change::Rule(Action::Quarantine),
        Change::HashHeld,
        Change::BecameAdult,
    ];
    for change in changes {
        let (mut s, dht, src) = store();
        let (id, key) = put(&mut s, &movie(0, "Quarx"), dht, 0, false);
        let hold = Arc::new(Hold::default());
        let mut plugin = Arc::try_unwrap(Recorder::new(Some(answer("The Film"))))
            .ok()
            .unwrap();
        plugin.hold = Some(hold.clone());
        let store = Arc::new(Mutex::new(s));
        let filter = stand_in();
        let flags = Arc::new(Flags::default());
        let state = Arc::new(MemoryState::new());
        let mut r = run(
            Arc::new(plugin),
            store.clone(),
            filter.clone(),
            AdultSources::default(),
            flags.clone(),
            src,
            interest_only(),
            state.clone(),
            &[id],
        );
        until("the lookup to wait", || n(&hold.waiting) == 1).await;
        {
            let mut s = store.lock().unwrap();
            match change {
                Change::Nothing => {}
                Change::KillSwitch => flags.tripped.store(true, Ordering::SeqCst),
                Change::SourceOff => s.set_source_state(src, SourceState::Disabled).unwrap(),
                Change::ConsentWithdrawn => {
                    s.update_source_secrets(src, &[], &["api_key"], None)
                        .unwrap();
                }
                Change::Rule(a) => rules(&filter, &[("quarx", a)]),
                Change::HashHeld => {
                    s.connection()
                        .execute(
                            "INSERT INTO quarantine (hash, rule, sealed, at, expires_at) \
                             VALUES (?1, 'CS-2a', NULL, 0, 9)",
                            [&key.0[..]],
                        )
                        .unwrap();
                }
                Change::BecameAdult => {
                    s.set_correction(
                        id,
                        ClassCorrection {
                            adult: Some(true),
                            not_junk: false,
                        },
                    )
                    .unwrap();
                }
            }
        }
        hold.go.add_permits(1);
        // A plugin-wide refusal defers the item rather than finishing it.
        until("the lookup to finish", || {
            n(&r.stats.done) + n(&r.stats.withheld) >= 1
        })
        .await;
        let sent = r.wire.0.lock().unwrap().len();
        let withheld = n(&r.stats.withheld);
        let emitted = r.found.try_recv();
        let matched = n(&r.stats.matched);
        r.stop().await;
        if matches!(change, Change::Nothing) {
            assert_eq!((sent, withheld, matched), (1, 0, 1), "{change:?}");
            assert!(emitted.is_ok(), "{change:?}: the match is emitted");
            let bucket = format!("enr10/cache/{:03}", id.rem_euclid(identify::BUCKETS));
            assert!(
                state.get(&bucket).await.unwrap().is_some(),
                "the hit is cached"
            );
        } else {
            assert_eq!((sent, withheld, matched), (0, 1, 0), "{change:?}");
            assert!(emitted.is_err(), "{change:?}: nothing is emitted");
            // Nor cached: tried again once the change is undone.
            let bucket = format!("enr10/cache/{:03}", id.rem_euclid(identify::BUCKETS));
            assert_eq!(state.get(&bucket).await.unwrap(), None, "{change:?}");
        }
    }
}

/// The writer stores no identification for an item that's Adult now, by
/// any reading the gate uses: stored as adult, your correction, or an
/// always-adult finder. A plain item's is stored.
#[test]
fn no_identification_is_stored_on_an_adult_item() {
    let (mut s, dht, src) = store();
    let filter = stand_in();
    let bit = 1u64 << src.get();
    let sukebei = s.register_source("sukebei", "1", 0).unwrap();
    let (plain, pk) = put(&mut s, &movie(0, "Plain"), dht, 0, false);
    let (stored, sk) = put(&mut s, &movie(1, "Plain"), dht, 0, true);
    let (corrected, ck) = put(&mut s, &movie(2, "Plain"), dht, 0, false);
    s.set_correction(
        corrected,
        ClassCorrection {
            adult: Some(true),
            not_junk: false,
        },
    )
    .unwrap();
    let (masked, mk) = put(&mut s, &movie(3, "Plain"), sukebei, 0, false);
    let stats = UnverifiedStats::default();
    let ctx = Ctx {
        quarantine_secs: 86_400,
        adult: AdultSources(1 << sukebei.get()),
        enrichers: lodestar_pipeline::adult_enrich::EnrichSources {
            listed: 0,
            kind: bit,
        },
        filter: Some(&filter),
        ..Ctx::default()
    };
    let found: Vec<Discovery> = [pk, sk, ck, mk]
        .into_iter()
        .map(|k| discovery(k, src, answer("The Film")))
        .collect();
    let out = unverified::ingest(
        &mut s,
        &filter.current(),
        ctx,
        &found,
        &stats,
        T,
        &|_, _| {},
    )
    .unwrap();
    assert_eq!(out.identified, vec![plain]);
    assert_eq!(n(&stats.refused), 3);
    for id in [stored, corrected, masked] {
        assert!(
            s.torrent_claims(id)
                .unwrap()
                .iter()
                .all(|c| c.source != src),
            "{id}"
        );
    }
}

// ---- A held host (SRC-03) ----

/// The plugin of [`MANIFEST`] on one host, as TMDB or Wikidata is: one
/// request a lookup, an error when it fails. With `own_hold`, a lookup
/// instead holds its own host in its client's limiter and fails before
/// it sends, as Wikidata's `maxlag` wait does.
struct OnHost {
    lookups: AtomicU64,
    own_hold: bool,
    /// The titles it was asked about, in order.
    titles: Mutex<Vec<String>>,
}

impl OnHost {
    fn new(own_hold: bool) -> Arc<OnHost> {
        Arc::new(OnHost {
            lookups: AtomicU64::new(0),
            own_hold,
            titles: Mutex::default(),
        })
    }
}

const HOST: &str = "api.example.test";

static ON_HOST: Manifest = Manifest {
    id: "test-identify",
    name: "Test identification",
    version: "1",
    kinds: &[Kind::Enrichment],
    networks: &[Network::Bt],
    endpoints: &[Endpoint {
        protocol: "https",
        host: HOST,
    }],
    risk: Risk::Low,
    consent: Consent::Account,
    default_priority: Priority::Normal,
    enabled_by_default: false,
    always_adult: false,
    finds_private: false,
};

impl Identifier for OnHost {
    fn manifest(&self) -> &Manifest {
        &ON_HOST
    }

    fn terms(&self) -> &Terms {
        &OPEN
    }

    fn kinds(&self) -> &[MediaKind] {
        &MediaKind::ALL
    }

    fn min_interval(&self) -> Duration {
        Duration::ZERO
    }

    fn policy(&self) -> &Policy {
        static FAST: std::sync::OnceLock<Policy> = std::sync::OnceLock::new();
        FAST.get_or_init(fast)
    }

    fn lookup<'a>(
        &'a self,
        kit: &'a Kit,
        query: &'a Query,
    ) -> BoxFuture<'a, Result<Lookup, PluginError>> {
        Box::pin(async move {
            self.lookups.fetch_add(1, Ordering::SeqCst);
            self.titles.lock().unwrap().push(query.title().to_owned());
            if self.own_hold {
                let now = tokio::time::Instant::now();
                kit.http
                    .limiter()
                    .block(HOST, now + Duration::from_secs(3600), now);
                return Err(PluginError("held".into()));
            }
            let res = kit
                .http
                .send(&Request::get(format!("https://{HOST}/search")))
                .await
                .map_err(|e| PluginError(e.to_string()))?;
            match res.status {
                200 => Ok(Lookup::NoMatch),
                _ => Err(PluginError("refused".into())),
            }
        })
    }
}

/// The day's count the runtime keeps, and its cursor's position.
async fn used_and_cursor(state: &MemoryState) -> (u32, i64) {
    let b = state
        .get(identify::BUDGET_KEY)
        .await
        .unwrap()
        .unwrap_or_default();
    let used = b
        .get(8..12)
        .map_or(0, |b| u32::from_be_bytes(b.try_into().unwrap()));
    let c = state
        .get(identify::CURSOR_KEY)
        .await
        .unwrap()
        .unwrap_or_default();
    let at = c
        .get(..8)
        .map_or(0, |b| i64::from_be_bytes(b.try_into().unwrap()));
    (used, at)
}

/// A 429 with `Retry-After: 3600` blocks the host: the items after it
/// wait for the hold, keeping their place, and spend none of the day's
/// count (SRC-03).
#[tokio::test]
async fn a_blocked_host_spends_nothing() {
    let (mut s, dht, src) = store();
    let ids: Vec<i64> = (0..5)
        .map(|i| put(&mut s, &movie(i, "Plain"), dht, 0, false).0)
        .collect();
    let plugin = OnHost::new(false);
    let state = Arc::new(MemoryState::new());
    let r = run(
        plugin.clone(),
        Arc::new(Mutex::new(s)),
        stand_in(),
        AdultSources::default(),
        Arc::default(),
        src,
        interest_only(),
        state.clone(),
        &[],
    );
    r.wire.1.lock().unwrap().push_back(Response {
        status: 429,
        headers: vec![("Retry-After".into(), "3600".into())],
        body: Vec::new(),
    });
    for &id in &ids {
        assert!(r.interest.opened(id));
    }
    until("the held host", || n(&r.stats.held) >= 1).await;
    assert_eq!(r.wire.0.lock().unwrap().len(), 1, "one request went");
    assert_eq!(n(&plugin.lookups), 1, "one lookup");
    assert_eq!(n(&r.stats.looked_up), 1);
    assert_eq!(used_and_cursor(&state).await.0, 1, "only what went counts");
    r.stop().await;
    assert_eq!(used_and_cursor(&state).await.0, 1);
}

/// The background keeps its place while the host is held: the cursor
/// stays before the items that wait, and their count isn't spent.
#[tokio::test]
async fn a_blocked_host_keeps_the_backfills_place() {
    let (mut s, dht, src) = store();
    let ids: Vec<i64> = (0..5)
        .map(|i| put(&mut s, &movie(i, "Plain"), dht, 0, false).0)
        .collect();
    let plugin = OnHost::new(false);
    let state = Arc::new(MemoryState::new());
    let r = run(
        plugin.clone(),
        Arc::new(Mutex::new(s)),
        stand_in(),
        AdultSources::default(),
        Arc::default(),
        src,
        Config {
            interval: Duration::ZERO,
            ..background()
        },
        state.clone(),
        &[],
    );
    r.wire.1.lock().unwrap().push_back(Response {
        status: 503,
        headers: vec![("Retry-After".into(), "3600".into())],
        body: Vec::new(),
    });
    until("the held host", || n(&r.stats.held) >= 1).await;
    r.stop().await;
    let (used, cursor) = used_and_cursor(&state).await;
    assert_eq!(n(&plugin.lookups), 1);
    assert_eq!(used, 1);
    assert!(cursor < ids[1], "{cursor} vs {ids:?}");
}

/// A lookup that fails having sent nothing, met by a hold it set itself,
/// gives its count back and waits for the hold.
#[tokio::test]
async fn a_lookup_that_sent_nothing_gives_its_count_back() {
    let (mut s, dht, src) = store();
    let (id, _) = put(&mut s, &movie(0, "Plain"), dht, 0, false);
    let plugin = OnHost::new(true);
    let state = Arc::new(MemoryState::new());
    let r = run(
        plugin.clone(),
        Arc::new(Mutex::new(s)),
        stand_in(),
        AdultSources::default(),
        Arc::default(),
        src,
        interest_only(),
        state.clone(),
        &[id],
    );
    until("the held host", || n(&r.stats.held) >= 1).await;
    let (stats, wire) = (r.stats.clone(), r.wire.clone());
    r.stop().await;
    assert_eq!(n(&stats.failed), 1);
    assert_eq!(n(&plugin.lookups), 1);
    assert_eq!(used_and_cursor(&state).await.0, 0, "nothing went");
    assert!(wire.0.lock().unwrap().is_empty());
}

/// An item opened while the kill switch is on and the host is held is
/// dropped, as one opened while any plugin-wide condition fails is: the
/// gate is asked before the host, so the hold can't keep it to be sent
/// once the switch is off.
#[tokio::test]
async fn an_item_opened_while_held_and_switched_off_is_never_sent() {
    let (mut s, dht, src) = store();
    let (first, _) = put(&mut s, &movie(0, "Plain"), dht, 0, false);
    let (second, _) = put(&mut s, &movie(1, "Plain"), dht, 0, false);
    let plugin = OnHost::new(false);
    let flags = Arc::new(Flags::default());
    let r = run(
        plugin.clone(),
        Arc::new(Mutex::new(s)),
        stand_in(),
        AdultSources::default(),
        flags.clone(),
        src,
        interest_only(),
        Arc::new(MemoryState::new()),
        &[],
    );
    let now = tokio::time::Instant::now();
    r.limiter.block(HOST, now + Duration::from_millis(300), now);
    flags.tripped.store(true, Ordering::SeqCst);
    assert!(r.interest.opened(first));
    until("the refusal", || n(&r.stats.ineligible) >= 1).await;
    assert_eq!(n(&r.stats.held), 0, "dropped, not held");
    flags.tripped.store(false, Ordering::SeqCst);
    // Opened again once the switch is off: this one goes, once the hold
    // is over, and is the only one that does.
    assert!(r.interest.opened(second));
    until("the second lookup", || n(&plugin.lookups) >= 1).await;
    r.stop().await;
    assert_eq!(*plugin.titles.lock().unwrap(), ["Item1 Plain Film"]);
}

/// A long hold doesn't put off the retention sweep: it runs on its own
/// schedule whether or not anything may be looked up (ENR-terms), so a
/// source that keeps answering `Retry-After` can't hold claims past their
/// limit.
#[tokio::test]
async fn the_retention_sweep_runs_while_the_host_is_held() {
    let (mut s, dht, src) = store();
    let (id, _) = put(&mut s, &movie(0, "Plain"), dht, 0, false);
    let (next, _) = put(&mut s, &movie(2, "Plain"), dht, 0, false);
    let (old, _) = put(&mut s, &movie(1, "Plain"), dht, 0, false);
    let store = Arc::new(Mutex::new(s));
    let plugin = OnHost::new(false);
    let r = run(
        plugin.clone(),
        store.clone(),
        stand_in(),
        AdultSources::default(),
        Arc::default(),
        src,
        Config {
            sweep_every: Duration::from_millis(50),
            ..interest_only()
        },
        Arc::new(MemoryState::new()),
        &[],
    );
    r.wire.1.lock().unwrap().push_back(Response {
        status: 429,
        headers: vec![("Retry-After".into(), "3600".into())],
        body: Vec::new(),
    });
    // The first is answered with the hold; the second waits for it.
    assert!(r.interest.opened(id));
    assert!(r.interest.opened(next));
    until("the held host", || n(&r.stats.held) >= 1).await;
    // Due once the runtime is waiting out the hold.
    claim_at(&mut store.lock().unwrap(), old, src, noon() - 400 * DAY);
    until("the sweep", || n(&r.stats.expired) >= 1).await;
    r.stop().await;
    assert_eq!(
        store.lock().unwrap().claims_stored_at(old, src).unwrap(),
        None
    );
}
