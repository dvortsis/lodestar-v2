//! Builds and wires every long-running service of `lodestar serve`: the
//! store and its readers, the blocklist subscriptions, the pipeline, the
//! live indexer, the filters API, the settings registry, the API state
//! and the HTTP server. `main.rs` parses the command line and calls
//! [`Services::start`]; [`Services::run`] serves until a signal, then
//! shuts down in order.
//!
//! A new service is built in [`Services::start`], keeps its handle in
//! [`Handles`], and stops in [`Handles::shutdown`].

use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Extension;
use lodestar_api::dto::events::CrawlerEvent;
use lodestar_api::events::{EventHub, EventSources, EventsConfig};
use lodestar_filter::Sealer;
use lodestar_filter::lists::SharedIps;
use lodestar_pipeline::gate::GateStats;
use lodestar_pipeline::health::HealthHandle;
use lodestar_pipeline::{Control, DhtSource, HealthSetup, Pipeline, Rollups, metric};
use lodestar_search::{CommitHook, LiveConfig, Ranking, SearchHandle, Serving, ServingConfig};
use lodestar_sources::SourcePlugin;
use lodestar_store::{HotColumns, Store, hot};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::config::Config;
use crate::{floor, http, insights, ops, settings, subscriptions, system};

pub type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// Everything `serve` runs, started and wired.
pub struct Services {
    /// The API's state (auth, index, reader), as `/api/v1` sees it.
    pub api: lodestar_api::ApiState,
    /// Export's own adult setting, followed live (§20.9).
    pub export_adult: lodestar_api::export::ExportAdult,
    /// Torznab's own adult setting, followed live (§20.9).
    pub torznab_adult: lodestar_api::torznab::TorznabAdult,
    /// The status page's and metrics' state.
    pub http: http::AppState,
    /// `/api/v1/events`: the live stream's hub.
    pub events: Arc<EventHub>,
    pub handles: Handles,
    /// The names the web UI and API answer to (`http.allowed_hosts`).
    allowed_hosts: Arc<lodestar_api::extract::AllowedHosts>,
    listener: TcpListener,
    /// `/system` (B2c), layered beside the hub.
    system: Arc<dyn lodestar_api::system::SystemApi>,
    /// `/updates` (B-update), beside `/system`.
    updates: Arc<dyn lodestar_api::updates::UpdatesApi>,
    /// `/workers` (WK-14), beside `/system`.
    workers: Arc<dyn lodestar_api::workers::WorkersApi>,
    /// `/companions` (CMP-6); none when companions are off for this run.
    companions_api: Option<Arc<dyn lodestar_api::companions::CompanionsApi>>,
    /// `/companions/…` guided and detected (CMP-5g-2); none with
    /// companions off or the wiring failed.
    guided_api: Option<Arc<dyn lodestar_api::companions_guided::CompanionsGuidedApi>>,
    /// `POST /webhooks/{integration}` (SRC-11c), over the plugin's inbox.
    webhooks: Arc<lodestar_api::webhooks::Webhooks>,
}

/// What has to be stopped on the way out.
pub struct Handles {
    /// The blocklist refresher (§20.13) and its stop signal.
    subscriptions: (watch::Sender<bool>, JoinHandle<()>),
    pipeline: Pipeline,
    /// The index, its live indexer and any rebuild (§8).
    search: Option<Arc<Serving>>,
    /// Swarm stats (§7), snapshotted to `hot_dir` after the pipeline stops.
    hot: Arc<HotColumns>,
    hot_dir: std::path::PathBuf,
    /// Insights' searchable-time recorder and its stop signal.
    insights: (watch::Sender<bool>, JoinHandle<()>),
    /// Saved searches → alerts (B9), while search is on.
    percolator: Option<(watch::Sender<bool>, JoinHandle<()>)>,
    /// The update engine's scheduled checks (B-update).
    updates: Option<(watch::Sender<bool>, JoinHandle<()>)>,
    /// The notification dispatcher (X-notify-dispatch), when its store
    /// connection opened.
    notify: Option<(watch::Sender<bool>, JoinHandle<()>)>,
    /// The storage size sampler (R-gauges).
    storage: (watch::Sender<bool>, JoinHandle<()>),
    /// The torrent cache's feeder (SRC-13b), while it's enabled.
    torrent_cache: Option<(watch::Sender<bool>, JoinHandle<()>)>,
    /// The cluster port (WK-1), stopped before the pipeline.
    cluster: crate::cluster::Cluster,
    /// The companion manager, its snapshot and the supervisor (CMP-5,
    /// CMP-5g-3); none in a fixture.
    companions: Option<crate::companions::Companions>,
    /// The companion gate's feed and the watch (CMP-5g-1), stopped when
    /// dropped.
    #[allow(dead_code, reason = "held for its Drop")]
    companion_wiring: Option<crate::companion_wiring::Wired>,
}

/// The data folder couldn't be created. The OS error stays its source,
/// so a full disk is told apart from other failures
/// (X-diskfull-folder-create); the text is unchanged.
#[derive(Debug)]
pub(crate) struct CreateDataDir {
    pub(crate) path: std::path::PathBuf,
    pub(crate) source: std::io::Error,
}

impl std::fmt::Display for CreateDataDir {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "creating {}: {}", self.path.display(), self.source)
    }
}

impl std::error::Error for CreateDataDir {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

/// `auth.json` couldn't be read. It keeps the error, so whose file it is
/// can be said (`data_dir::owner`).
#[derive(Debug)]
struct ReadAuth(std::io::Error);

impl std::fmt::Display for ReadAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "loading auth: {}", self.0)
    }
}

impl std::error::Error for ReadAuth {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.0)
    }
}

impl Services {
    /// Opens the data directory and starts every service. The HTTP
    /// listener is bound but serves nothing until [`Services::run`].
    pub async fn start(config: &Config) -> Result<Services, BoxError> {
        // Owner-only: created so, or tightened when Lodestar's user owns
        // it; one it doesn't own is warned about, never changed (S8-01).
        crate::data_dir::ensure(&config.data_dir).map_err(|source| CreateDataDir {
            path: config.data_dir.clone(),
            source,
        })?;
        crate::data_dir::secure(&config.data_dir);
        // Every store this run opens holds its pair records under the
        // folder's key, before any of them opens (X-pair-keys).
        config.install_pair_key()?;
        // `/system`'s start time, whichever entry point runs this (B2c).
        system::Restart::global().started();
        // A pending HTTP-address change, before the registry loads (B2c).
        let address = system::address::prepare(config, &system::address::SystemClock).await;
        // The settings registry (§11) over its own connection: saved
        // values join the file and environment before anything starts.
        let settings = {
            let (db, store_config, base) =
                (config.db_path(), config.store_config(), config.clone());
            tokio::task::spawn_blocking(move || {
                let store = Arc::new(Mutex::new(Store::open(&db, store_config)?));
                Ok::<_, BoxError>(Arc::new(settings::Registry::load(&base, store)?))
            })
            .await??
        };
        let config = &settings.effective_config(config);
        // PK-exc: Insights' port check uses the pool's real socket count.
        crate::windows::ports::set_max_sockets(
            config.pipeline_config().map_or(0, |p| p.pool.max_sockets),
        );
        // The crawler's pause (B14) outlives a restart: everything starts
        // paused, so nothing is harvested or fetched before it applies.
        let crawl_settings = settings
            .subscribe::<settings::crawler::Crawler>()
            .borrow()
            .clone();
        let mut pipeline_config = config.pipeline_config()?;
        if config.max_metadata_clamped() {
            lodestar_log::log_event!(crate::logging::events::FETCH_METADATA_LIMIT_CLAMPED);
        }
        pipeline_config.pool.paused = crawl_settings.paused;
        // X-vpn-bind: with an interface set, one guard watches it, and
        // the DHT, the fetches and the scrapes all pin their sockets to it
        // and hold while it's down. Without one, nothing changes.
        let vpn = config
            .dht
            .crawl_interface()?
            .map(lodestar_network_policy::iface::Guard::new);
        if let Some(guard) = &vpn {
            tokio::spawn(
                guard
                    .clone()
                    .run(lodestar_network_policy::iface::CHECK_EVERY),
            );
            pipeline_config.fetch.guard = Some(guard.clone());
            pipeline_config.vpn = Some(guard.clone());
        }
        let key = crate::config::seal_key(&config.data_dir.join("seal.key"))?;
        pipeline_config.sealer = Some(Arc::new(Sealer::new(&key)));
        // The core re-judge's readers wait while a search runs.
        pipeline_config.rejudge_yield =
            Some(lodestar_pipeline::core_rejudge::YieldHook::new(|| {
                lodestar_search::searching::SEARCHES
                    .yield_to_searches(lodestar_search::searching::YIELD_AT_MOST);
            }));
        // A fixture is served offline: no tracker is ever asked (its swarm
        // rows come from the manifest).
        let health = config
            .health_config()?
            .filter(|_| !crate::fixture::active());
        let trackers = health.as_ref().map_or(0, |(_, t)| t.len() as u64);
        // Subscribed IP lists (§20.13): one shared set, consulted by the
        // fetch pool, the DHT and the tracker scraper before talking to
        // anyone.
        let ips = Arc::new(SharedIps::default());
        let denied = {
            let ips = ips.clone();
            Arc::new(move |ip: IpAddr| ips.contains(ip))
        };
        pipeline_config.fetch.deny = Some(lodestar_peer_wire::Deny(denied.clone()));
        // Fetch attempts and successes per transport, for /metrics.
        let fetch_stats = pipeline_config.fetch.stats.clone();
        let db = config.db_path();
        let store_config = config.store_config();
        let search = config.search.enabled;
        // The root holds one directory per index version (§8); this
        // build's is the one `index_path` names.
        let index_path = config.index_path();
        let index_root = index_path.parent().unwrap_or(&index_path).to_path_buf();
        // The storage sampler walks the same root (R-gauges).
        let storage_index = index_root.clone();
        let heap = config.search.heap_mib.max(16) << 20;
        // `search.trigram` (X-trigram-switch): off builds the index
        // without trigrams and refuses `/…/` searches.
        let trigram = config.search.trigram;
        let filter = pipeline_config.filter.clone();
        let subs_config = config.subscriptions.clone();
        let blocklist = config.blocklist_files()?;
        let subs_ips = ips.clone();
        let hot_dir = config.data_dir.join("hot");
        let weights = config.ranking.weights();
        let suspect_penalty = config.ranking.suspect.clamp(0.0, 1.0);
        // Settings and lists change through a second connection, so they
        // never wait behind the ingest writer for long. Opened first: a
        // pending HTTP-address change is armed through it (`arm`, below).
        let control = {
            let (db, store_config) = (db.clone(), store_config.clone());
            tokio::task::spawn_blocking(move || {
                let mut store = Store::open(&db, store_config)?;
                // With the store held open here, no offline command or
                // migration is writing a copy of it. A copy that can't be
                // removed is tried again at the next start (`lodestar
                // rollback` refuses until it's gone).
                let _ = crate::cli::util::remove_stale_copies(&db);
                // Nor is an import running: one holds the store to itself
                // for its whole run, and the server drives none. A job
                // still marked as reading had its process die, so it
                // resumes only through revalidation (IMP-1's restart rule).
                store.interrupt_import_jobs(crate::unix_now())?;
                Ok::<_, BoxError>(store)
            })
            .await??
        };
        let control = Arc::new(Mutex::new(control));
        // The HTTP listener binds before anything runs (PLAT-01): a port
        // that's taken (a second copy, a mistyped `http.bind`) fails the
        // start before the hot columns open or the pipeline starts, so
        // nothing is crawled and nothing needs saving. A pending address
        // change is armed (`arm`, below) only once the start has run.
        let (listener, listening) = system::address::listen(address, config).await?;
        // Every hold a filter change took on the log goes, before the API
        // serves: once this copy holds the address, so a second copy that
        // can't bind never touches the running one's.
        control
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear_aside_pins()?;
        // The scrape scheduler opens its own connection (below).
        let (db2, store_config2, hot_dir2) = (db.clone(), store_config.clone(), hot_dir.clone());
        let block_control = control.clone();
        let (store, user_data, reader, serving, (percolation, notifying), hot) =
            tokio::task::spawn_blocking(move || {
                let (db, store_config) = (db2, store_config2);
                let mut store = Store::open(&db, store_config.clone())?;
                // STORE-03: a store a power loss left behind its search
                // index is repaired before anything below writes to it
                // (the blocklist's deletions log `reindex_log` entries).
                lodestar_search::repair_store_behind_index(
                    &index_root,
                    &db,
                    &ServingConfig {
                        live: LiveConfig {
                            heap_bytes: heap,
                            ..LiveConfig::default()
                        },
                        store: store_config.clone(),
                        ..ServingConfig::default()
                    },
                )?;
                // After an unclean stop, the counts a crash can lose are
                // recounted (§7), before the pipeline writes any.
                match insights::repair_after_unclean_stop(&mut store) {
                    Ok(Some(r)) if r.changed() => {
                        lodestar_log::log_event!(crate::logging::events::INSIGHTS_REPAIRED)
                    }
                    Ok(_) => {}
                    Err(e) => lodestar_log::log_event!(
                        crate::logging::events::INSIGHTS_STEP_FAILED,
                        step = "repair",
                        error = lodestar_log::Error::new(&e)
                    ),
                }
                // The pipeline loads the rest of the filter at its start
                // (`filter_load`, shared with `lodestar import`).
                let mut control = block_control.lock().unwrap_or_else(|e| e.into_inner());
                crate::filter_load::sync_sources(
                    &mut control,
                    &subs_config,
                    &blocklist,
                    &filter,
                    &subs_ips,
                    crate::unix_now(),
                )?;
                floor::report(&control)?;
                // A drop by file sizes whose confirmation was taken back
                // while the batch that dropped it was under way: nothing
                // holds it any more. If this fails it stays refused.
                let _ = control.release_unfounded(|_| {});
                drop(control);
                // Swarm stats for search and the writer (§7): last run's
                // snapshot, or rebuilt from SQLite after a crash.
                let started = std::time::Instant::now();
                let (hot, from_snapshot) = lodestar_pipeline::open_hot(&mut store, &hot_dir2)?;
                lodestar_log::log_event!(
                    crate::logging::events::APP_HOT_COLUMNS,
                    torrents = hot.torrents(),
                    ms = started.elapsed().as_millis() as u64,
                    from = if from_snapshot { "snapshot" } else { "store" }
                );
                let hot = Arc::new(hot);
                // `open_hot` cleared the snapshot's stamp: a failure from
                // here saves the snapshot again, so the next start loads
                // it rather than rebuilding (PLAT-01).
                let rest = (|| {
                    // Before the percolator compiles any saved search
                    // (X-saved-verified-rewrite).
                    let (user_data, _) = open_user_data(&db, store_config.clone())?;
                    let reader = Store::open_reader(&db, store_config.clone())?;
                    // The percolator records alerts through its own connection.
                    let percolation = search
                        .then(|| Store::open(&db, store_config.clone()))
                        .transpose()?;
                    // The notification dispatcher's, likewise.
                    let notifying = Store::open(&db, store_config.clone())?;
                    // The index this build serves (rebuilt in the background from
                    // an older one if need be); its indexer follows the store
                    // through its own connection. Every index it serves ranks
                    // with the swarm stats.
                    let serving = if search {
                        let suspect = hot.clone();
                        let ranking = Ranking {
                            hot: Some(hot.clone()),
                            weights,
                            // §8: a fake-seeding swarm ranks well below its claim.
                            penalty: Some(Arc::new(move |id| {
                                if suspect.flags(id) & hot::flags::SUSPECT != 0 {
                                    suspect_penalty
                                } else {
                                    1.0
                                }
                            })),
                        };
                        let config = ServingConfig {
                            live: LiveConfig {
                                heap_bytes: heap,
                                ..LiveConfig::default()
                            },
                            store: store_config,
                            ranking,
                            trigram,
                            ..ServingConfig::default()
                        };
                        Some(Arc::new(Serving::open_or_rebuild(
                            &index_root,
                            &db,
                            config,
                        )?))
                    } else {
                        None
                    };
                    Ok::<_, BoxError>((user_data, reader, serving, (percolation, notifying)))
                })();
                match rest {
                    Ok((user_data, reader, serving, percolation)) => {
                        Ok((store, user_data, reader, serving, percolation, hot))
                    }
                    Err(e) => {
                        save_hot_again(&mut store, &hot, &hot_dir2);
                        Err(e)
                    }
                }
            })
            .await??;
        // From here a failure stops whatever has started before the start
        // returns its error, as a stop would (PLAT-01, [`Abandon`]).
        let mut abandon = Abandon {
            hot: hot.clone(),
            hot_dir: hot_dir.clone(),
            control: control.clone(),
            search: serving.clone(),
            companions: None,
        };
        // Before the pipeline runs: the snapshot is saved again.
        macro_rules! before_pipeline {
            ($e:expr) => {
                match $e {
                    Ok(v) => v,
                    Err(e) => return Err(abandon.before_pipeline(BoxError::from(e)).await),
                }
            };
        }

        // The one planner (WK-14): the cluster tick syncs it (WK-10), and
        // `/workers` saves pins and budgets into it. Made before anything
        // dials: a worker cut off just before this start may still be
        // dialling, so for a while the enrolled ones have their share
        // (X-worker-cutoff-pause).
        let placement = Arc::new(crate::cluster::placement::Placement::new(
            config.dht.enabled,
        ));
        let enrolled = if crate::fixture::active() {
            Vec::new()
        } else {
            let control = control.clone();
            before_pipeline!(before_pipeline!(
                tokio::task::spawn_blocking(move || {
                    let store = control.lock().unwrap_or_else(|e| e.into_inner());
                    lodestar_cluster::enrolled(
                        &store,
                        lodestar_cluster::Clock::now_secs(&lodestar_cluster::SystemClock),
                    )
                })
                .await
            ))
        };
        let first_share = (!enrolled.is_empty()).then(|| {
            let heartbeat = lodestar_cluster::ServerConfig::default().heartbeat;
            let after = lodestar_cluster::cutoff::hand_over(heartbeat);
            placement.expect(enrolled, std::time::Instant::now(), after);
            placement.coordinator().politeness
        });
        if let Some(share) = first_share {
            let cap = crate::worker::runtime::ShareCap(share);
            pipeline_config.pool.ip_cap = lodestar_sources::IpCap(Some(Arc::new(cap)));
        }

        let mut plugins: Vec<Arc<dyn SourcePlugin>> = Vec::new();
        let mut dht_stats = None;
        let mut dht_node = None;
        let mut dht_source = None;
        if config.dht.enabled {
            let mut dht_config = config.dht_config();
            dht_config.deny = Some(lodestar_dht::node::Deny(denied.clone()));
            // The node doesn't serve hashes the content filter holds,
            // and answers held while the set is written.
            let held = pipeline_config.held.clone();
            let holds = move |h: &lodestar_metainfo::InfoHash| held.serves_held(&h.0);
            dht_config.held = Some(lodestar_dht::node::HeldFilter::new(holds));
            dht_config.paused = crawl_settings.paused;
            dht_config.guard = vpn.clone();
            if let Some(share) = first_share {
                dht_config.sample_interval_scale = share.bep51_interval_scale;
            }
            // CR-4 (`dht.utp`): fetches try uTP first over a socket that
            // shares the DHT's port; the DHT attaches its sockets when it
            // binds and hands it the uTP datagrams. Off leaves both alone.
            if config.dht.utp {
                // With an interface set the DHT's node may be made again
                // on fresh sockets (X-vpn-bind), so its port can be
                // re-attached; without one it's attached once, lock-free.
                let port = if vpn.is_some() {
                    lodestar_peer_wire::utp::SharedPort::reattachable(Default::default())
                } else {
                    lodestar_peer_wire::utp::SharedPort::new(Default::default())
                };
                pipeline_config.fetch.transport = lodestar_peer_wire::Transport::Utp;
                pipeline_config.fetch.utp = Some(port.socket());
                fetch_stats.attach_utp(port.socket());
                dht_config.utp = Some(port);
            }
            let dht = Arc::new(DhtSource::new(dht_config));
            dht_stats = Some(dht.stats_handle());
            dht_node = Some(dht.node_handle());
            settings::crawler::follow_intensity(settings.subscribe(), dht.node_handle());
            dht_source = Some(dht.clone());
            plugins.push(dht);
        }
        // The torrent cache (SRC-13b): registered from its saved settings,
        // off until you enable it, and its consent covers its listed hosts.
        let cache_config = {
            let control = control.clone();
            before_pipeline!(
                tokio::task::spawn_blocking(move || {
                    crate::torrent_cache::saved_config(
                        &control.lock().unwrap_or_else(|e| e.into_inner()),
                    )
                })
                .await
            )
        };
        let cache = crate::torrent_cache::build(cache_config);
        plugins.push(cache.plugin.clone());
        pipeline_config.torrent_cache = Some(crate::torrent_cache::ID);
        // Sonarr and Radarr webhooks (SRC-11c): off until you enable it.
        // The API's route hands authenticated bodies to its inbox, and
        // its finds take the pipeline's path as every source's do.
        let arr = Arc::new(lodestar_sources_plugins::arr::ArrWebhooks::new());
        let webhooks = lodestar_api::webhooks::Webhooks::new(Arc::new(ArrSink(arr.inbox())));
        plugins.push(arr);
        pipeline_config.hot = Some(hot.clone());
        // The gate's searchable count follows the serving index (below).
        pipeline_config.gate_follows_index = serving.is_some();
        pipeline_config.health = health.map(|(cfg, trackers)| HealthSetup {
            config: lodestar_pipeline::health::HealthConfig {
                deny: Some(lodestar_tracker_scrape::Deny(denied.clone())),
                udp: lodestar_tracker_scrape::UdpConfig {
                    guard: vpn.clone(),
                    ..cfg.udp
                },
                ..cfg
            },
            trackers,
            db: db.clone(),
            store: store_config.clone(),
            dht: dht_node.clone(),
        });
        let dht_ops_node = dht_node.clone();
        let port = before_pipeline!(listener.local_addr()).port();
        let auth = Arc::new(before_pipeline!(
            lodestar_api::Auth::load(
                &config.data_dir.join("auth.json"),
                config.http.secure_cookies,
            )
            .map(|a| {
                a.on_port(port)
                    // Written by a DHT node that ran: this folder has
                    // crawled, so a new password asks nothing.
                    .crawled_before(config.data_dir.join("dht-state.bin").exists())
            })
            .map_err(ReadAuth)
        ));
        // The way back in after a proxy change locks you out (§12).
        let proxy_env = std::env::var(lodestar_api::auth::PROXY_AUTH_ENV).ok();
        if auth.apply_proxy_override(proxy_env.as_deref()) {
            lodestar_log::log_event!(lodestar_api::auth::log_events::AUTH_PROXY_FORCED_OFF);
        }
        if let Some(token) = auth.setup_token() {
            // §12: whoever can read the logs claims the instance. The
            // console shows the token right after the message.
            lodestar_log::log_event!(
                crate::logging::events::AUTH_SETUP_TOKEN,
                token = lodestar_log::SetupToken(&token),
                address = lodestar_log::Listen(config.http.bind)
            );
        }
        let filter = pipeline_config.filter.clone();
        // The torrent cache's checks read the same rules (X-tcache-recheck).
        let cache_filter = filter.clone();
        let held = pipeline_config.held.clone();
        let sealer = pipeline_config.sealer.clone();
        let reenrich = pipeline_config.reenrich.clone();
        let quarantine_secs = pipeline_config.quarantine.as_secs() as i64;
        // Prowlarr / Jackett (SRC-7, X-prowlarr-register): an Account
        // source, registered off. It's turned on with a saved address, its
        // API key and the admin password (`Control::update_source`), as the
        // Legal Notice says (section 2).
        // Its saved address and its API key are read here, once, so both
        // apply together at the next start. A store that can't be read
        // fails the start rather than registering it unconfigured.
        let prowlarr = {
            use lodestar_sources_plugins::prowlarr::{self, Prowlarr};
            let store = control.clone();
            let saved = before_pipeline!(prowlarr_saved(before_pipeline!(
                tokio::task::spawn_blocking(move || {
                    let store = store.lock().unwrap_or_else(|e| e.into_inner());
                    store.source_setting(prowlarr::ID, lodestar_store::SourceSetting::Config)
                })
                .await
            )));
            let credentials = Arc::new(lodestar_sources::consent::SourceCredentials::new(
                control.clone(),
                config.data_dir.clone(),
            ));
            Prowlarr::at_start(saved.as_deref(), credentials).await
        };
        plugins.push(Arc::new(prowlarr));
        // Companion recovery runs before anything could start one (CMP-5).
        let companions = if crate::fixture::active() {
            None
        } else {
            crate::companions::start(
                config.data_dir.clone(),
                control.clone(),
                settings.subscribe(),
                // Companions follow the crawl interface too
                // (X-vpn-companions, owner §1.7.2).
                before_pipeline!(config.dht.crawl_interface()).map(|i| i.name().to_owned()),
            )
            .await
        };
        // The companion gate (CMP-10): fed by the wiring once the sources'
        // ops exist. Until then it holds `Unknown`, so nothing gated starts.
        let (gate_tx, gate_rx) = crate::companion_wiring::gate(companions.as_ref());
        pipeline_config.companions = gate_rx;
        // Stopped if the start fails from here on; handed back below.
        abandon.companions = companions;
        // Each enabled plugin's HTTP client is built on its egress
        // setting, with its SOCKS5 credentials from the per-source store
        // (SRC-4, SRC-5). A fixture is served offline: plugins get no
        // egress, so nothing leaves the machine.
        // Whether a source is on is read before each request on a
        // read-only connection of its own, so a long hold of the shared
        // store's lock can't stall plugins' requests (X-egress-state-watch).
        pipeline_config.egress = if crate::fixture::active() {
            None
        } else {
            let (db, store_config) = (config.db_path(), config.store_config());
            let states = before_pipeline!(before_pipeline!(
                tokio::task::spawn_blocking(move || Store::open_reader(db, store_config)).await
            ));
            Some(lodestar_sources::EgressFactory::new(Arc::new(
                lodestar_sources::consent::SourceCredentials::new(
                    control.clone(),
                    config.data_dir.clone(),
                )
                .reading_states_from(Arc::new(Mutex::new(states))),
            )))
        };
        // The setup hold (LEGAL-2): until someone sets the instance up and
        // answers whether they use a VPN, no source starts (the DHT
        // doesn't even bind), no tracker is scraped and nothing is fetched.
        // An instance that was never asked starts as before; a new one
        // waits for `POST /setup`, then `POST /crawler/start`.
        pipeline_config.setup_done = Some(auth.watch_may_crawl());
        // Late results need the queue this run starts from (plan Q7).
        pipeline_config.remote_workers = config.cluster.enabled;
        let pipeline = before_pipeline!(Pipeline::start(pipeline_config, store, plugins).await);
        // Once it runs: the pipeline stops as at a stop, then the same tail
        // (the snapshot, the indexer, the stop event), with whatever else
        // had started (`cluster`, the blocklist refresher).
        macro_rules! after_pipeline {
            ($e:expr, $cluster:expr, $subscriptions:expr) => {
                match $e {
                    Ok(v) => v,
                    Err(e) => {
                        let started = StartedAfter {
                            cluster: $cluster,
                            subscriptions: $subscriptions,
                        };
                        return Err(abandon
                            .after_pipeline(pipeline, started, BoxError::from(e))
                            .await);
                    }
                }
            };
        }
        // The cluster port (WK-1, §19.6, plan Q3): until "Allow workers" is
        // on, nothing is bound and no cluster CA is opened or created. A
        // fixture is served offline, so never there.
        let cluster = crate::cluster::Cluster::start(crate::cluster::Wiring {
            db: config.db_path(),
            store: config.store_config(),
            data_dir: config.data_dir.clone(),
            authority: pipeline.monitor().lease_authority().clone(),
            remote: Some(pipeline.monitor().remote().clone()),
            settings: crate::config::Cluster {
                enabled: config.cluster.enabled && !crate::fixture::active(),
                ..config.cluster.clone()
            },
            clock: Arc::new(lodestar_cluster::SystemClock),
            placement: placement.clone(),
            // Its address vote is the coordinator's public address (WK-5).
            coordinator_dht: dht_node.clone(),
            // Its own share of the plan: the pool's per-peer-IP cap and the
            // DHT's BEP 51 scale (WK-10e).
            coordinator_share: Some(Arc::new(crate::cluster::serve::CoordinatorShare {
                pool: pipeline.pool().clone(),
                dht: dht_source.clone(),
            })),
            // A worker's floor report reaches the built-in worker at once.
            held: Some(held.clone()),
            fleet: Some(crate::cluster::serve::Fleet {
                stored: Arc::new(pipeline.monitor()),
                filter: filter.clone(),
                seal_key: key,
            }),
        })
        .await;
        let cluster = after_pipeline!(cluster, None, None);
        // `/workers` (WK-14): the planner WK-10's tick syncs, with saved
        // pins, budgets and pauses re-applied.
        let workers = crate::cluster::ops::Workers::open(
            cluster.handle(),
            placement,
            &config.db_path(),
            config.store_config(),
        );
        let workers = after_pipeline!(workers, Some(cluster), None);
        // Fed and drained only while it's enabled at this start with a
        // cache listed: with none, it stops at "needs setup".
        let cache_feed = pipeline
            .torrent_cache_feed()
            .filter(|_| !cache.plugin.config().caches().is_empty());
        // Pause, resume, sources and the network check (B14), applied
        // however the registry's crawler section changes.
        let crawl = Control::start(
            pipeline.monitor(),
            dht_source,
            control.clone(),
            crawl_settings.paused,
            crawl_settings.intensity.into(),
        )
        .await;
        let crawl = after_pipeline!(crawl, Some(cluster), None);
        settings::crawler::follow_control(settings.subscribe(), crawl.clone());
        // The watch folder (UP-1): its files go the uploads' way.
        crate::watch::follow(
            settings.subscribe(),
            config.data_dir.clone(),
            pipeline.uploads(),
            Arc::new(crate::watch::StoreHolds::new(
                config.db_path(),
                config.store_config(),
            )),
        );
        let search = serving.clone().map(SearchHandle::serving);
        let filters = Arc::new(lodestar_api::filters::FiltersApi {
            store: control.clone(),
            engine: filter.clone(),
            held,
            sealer,
            ips: ips.clone(),
            index: search.clone(),
            reenrich,
            jobs: Default::default(),
            quarantine_secs,
            shutdown: Default::default(),
            adult_sources: pipeline.adult_sources().0,
        });
        let (stop_subscriptions, subscriptions_stopped) = watch::channel(false);
        let subscriptions_stopped = crate::fixture::unless_offline(subscriptions_stopped);
        // Lists are fetched the way updates are: through the crawl
        // interface when one is set, never around it.
        let refresher = tokio::spawn(subscriptions::run(
            control.clone(),
            subscriptions::Limits::from_config(&config.subscriptions),
            crate::update::route::UpdateRoute::from_config(config.dht.crawl_interface()),
            filter,
            ips,
            subscriptions_stopped,
        ));
        let reader = Arc::new(Mutex::new(reader));
        let (cache_hints, cache_task) = match cache_feed {
            Some(feed) => {
                // Its own read-only connection, so its store reads never
                // wait on the API's.
                let (db, store_config) = (config.db_path(), config.store_config());
                let cache_reader =
                    tokio::task::spawn_blocking(move || Store::open_reader(db, store_config)).await;
                let cache_reader = after_pipeline!(
                    after_pipeline!(
                        cache_reader,
                        Some(cluster),
                        Some((stop_subscriptions, refresher))
                    ),
                    Some(cluster),
                    Some((stop_subscriptions, refresher))
                );
                let (hints, interest) = crate::torrent_cache::InterestHints::new();
                let (stop, stopped) = watch::channel(false);
                let task = crate::torrent_cache::run(
                    crate::torrent_cache::Wiring {
                        plugin: cache.plugin.clone(),
                        filter: cache_filter,
                        feed,
                        verified: cache.verified,
                        queue: cache.queue,
                        reader: Arc::new(Mutex::new(cache_reader)),
                        interest,
                        page_every: crate::torrent_cache::PAGE_EVERY,
                    },
                    stopped,
                );
                (Some(hints), Some((stop, task)))
            }
            None => (None, None),
        };
        // Nothing fails from here on (the listener is already bound).
        let companions = abandon.companions.take();
        drop(abandon);
        let search_state = serving.as_ref().map(|s| http::SearchState {
            index: SearchHandle::serving(s.clone()),
            stats: s.stats(),
        });
        let paused_now = crawl.clone();
        if let Some(s) = &serving {
            follow_gate(pipeline.monitor().gate().clone(), s.commit_hook());
        }
        // Insights (B11a): searchable time from the index's commits.
        let insights = Arc::new(insights::Insights::new(pipeline.monitor()));
        // What the stage pages read beside `OpsApi` (B11b).
        if let Some(dht) = dht_stats.clone() {
            insights.set_snapshot(Box::new(move || lodestar_api::insights::StageSnapshot {
                dht_reply_ratio: (*dht.lock().unwrap_or_else(|e| e.into_inner()))
                    .and_then(|d| d.reply_ratio()),
            }));
        }
        let (stop_insights, insights_stopped) = watch::channel(false);
        let recorder = {
            let crawl = crawl.clone();
            insights::spawn(
                insights.clone(),
                insights::Follow {
                    db: config.db_path(),
                    store: config.store_config(),
                    index: serving
                        .as_ref()
                        .map(|s| (s.commit_hook().clone(), s.stats())),
                    paused: Box::new(move || crawl.status().paused),
                    // As `/stats` counts them.
                    searchable: {
                        let index = search.clone();
                        Box::new(move || index.as_ref().map(|i| i.index().num_docs()))
                    },
                    tick: insights::TICK,
                },
                insights_stopped,
            )
        };
        let ops = Arc::new(
            ops::Ops::new(
                crawl,
                settings.subscribe(),
                pipeline.monitor(),
                search_state.clone(),
                config.data_dir.clone(),
            )
            .with_dht(
                dht_stats
                    .clone()
                    .zip(dht_ops_node)
                    .map(|(stats, node)| ops::DhtReport { stats, node }),
            )
            .on_source_saved({
                let settings = settings.clone();
                move || settings.source_saved()
            }),
        );
        let (companion_wiring, guided_api) = match &companions {
            Some(c) => crate::companion_wiring::serve(
                c,
                settings.clone(),
                ops.clone(),
                control.clone(),
                gate_tx,
            )
            .await
            .map(|(w, g)| {
                (
                    Some(w),
                    Some(g as Arc<dyn lodestar_api::companions_guided::CompanionsGuidedApi>),
                )
            })
            .unwrap_or((None, None)),
            None => (None, None),
        };
        let monitor = pipeline.monitor();
        let api = lodestar_api::ApiState {
            auth,
            index: search.clone(),
            reader: reader.clone(),
            filters: Some(filters),
            settings: Some(settings.clone()),
            hot: Some(hot.clone()),
            events: Some(Arc::new(Events {
                health: monitor.health().cloned(),
                rollups: monitor.rollups().clone(),
                torrent_cache: cache_hints,
                verify: asked_on_open(monitor.health().is_some(), monitor.verify_opened()),
            })),
            ops: Some(ops),
            user_data: Some(Arc::new(Mutex::new(user_data))),
            adult: settings::content::follow(settings.subscribe()),
            insights: Some(insights),
        };
        settings::log::follow(settings.subscribe());
        let storage = Arc::new(crate::storage::Gauges::default());
        let (stop_storage, storage_stopped) = watch::channel(false);
        let sampler = crate::storage::spawn(
            crate::storage::Paths {
                db: config.db_path(),
                index: storage_index,
            },
            storage.clone(),
            crate::storage::INTERVAL,
            storage_stopped,
        );
        let http = http::AppState {
            monitor: pipeline.monitor(),
            dht: dht_stats,
            fetch: fetch_stats,
            reader,
            search: search_state,
            storage: Some(storage),
            filter: api.filters.as_ref().map(|f| f.engine.clone()),
            torrent_cache: cache_task.as_ref().map(|_| cache.stats.clone()),
            crawl: Some(paused_now.clone()),
            cluster: Some(cluster.handle()),
            uploads: Some(crate::upload::uploader(pipeline.uploads())),
            // The same resolved `[dht]` the DHT and the pool were built
            // from above (X-dht-switch-identity).
            switches: Some(config.dht.switches()),
        };
        // The live stream (§9): new torrents from the serving index's
        // commits, crawler snapshots from the status page's counters, and
        // rebuild progress.
        let crawler = {
            let (monitor, dht) = (http.monitor.clone(), http.dht.clone());
            // The serving index, as `/stats` counts `searchable_torrents`.
            let index = http.search.as_ref().map(|s| s.index.clone());
            let control = paused_now;
            let auth = api.auth.clone();
            move || {
                let get = |a: &std::sync::atomic::AtomicU64| a.load(Ordering::Relaxed);
                let p = monitor.pool_stats();
                let st = control.status();
                CrawlerEvent {
                    at: crate::unix_now().max(0) as u64,
                    dht_nodes: dht
                        .as_ref()
                        .and_then(|d| *d.lock().unwrap_or_else(|e| e.into_inner()))
                        .map(|d| d.routing_nodes),
                    fetch_active: get(&p.active),
                    fetch_pending: get(&p.pending),
                    fetched: get(&p.fetched),
                    harvested: get(&monitor.intake_stats().received),
                    paused: st.paused,
                    searchable: index.as_ref().map(|i| i.index().num_docs()),
                    stored: get(&monitor.writer_stats().stored),
                    torrents: monitor.torrents(),
                    // X-vpn-bind-ui: the reason only, never the name.
                    // An unknown code still reads as down (`down`).
                    vpn_down: st.vpn.and_then(|v| v.down).map(vpn_reason),
                    waiting: auth.crawl_wait(),
                }
            }
        };
        let events = EventHub::start(
            EventsConfig::default(),
            EventSources {
                commits: serving.as_ref().map(|s| s.commit_hook().clone()),
                crawler: Some(Arc::new(crawler)),
                rebuild: search.clone(),
                adult: api.adult.clone(),
                insights: Some(api.clone()),
            },
        );
        // Notifications are delivered (X-notify-dispatch), through a
        // connection of the dispatcher's own; never in fixture mode.
        let (notify, notify_wake) = {
            let (stop, stopped) = watch::channel(false);
            let dispatcher = crate::notify_dispatch::Dispatcher::new(
                notifying,
                settings.subscribe(),
                settings.subscribe(),
                api.adult.clone(),
                Arc::new(crate::notify_dispatch::FromSettings),
                crate::notify_dispatch::DispatchConfig::default(),
            )
            .with_health(Arc::new(crate::notify_dispatch::ApiHealth(api.clone())))
            .with_digest(
                Arc::new(crate::notify_dispatch::ApiDigest(api.clone())),
                settings.subscribe(),
            );
            let offline = crate::fixture::active();
            if !offline {
                crate::notify_dispatch::publish(Some(dispatcher.stats.clone()));
            }
            let (wiring, task) = dispatcher.spawn(crate::fixture::unless_offline(stopped));
            if !offline {
                crate::notify_dispatch::tee_updates(Some(wiring.inbox));
            }
            (Some((stop, task)), Some(wiring.wake))
        };
        // Saved searches → alerts (B9): it follows the serving index's
        // commits and publishes on the hub, and wakes the dispatcher.
        // Never in fixture mode.
        let percolator = serving.as_ref().zip(percolation).map(|(s, store)| {
            let (stop, stopped) = watch::channel(false);
            let task = crate::percolator::spawn_with(
                SearchHandle::serving(s.clone()),
                s.commit_hook(),
                store,
                events.clone(),
                api.adult.clone(),
                crate::fixture::unless_offline(stopped),
                crate::percolator::PercolatorConfig::default(),
                notify_wake,
            );
            (stop, task)
        });
        // A pending address change's window to confirm starts now.
        let bound =
            system::address::arm(listening, config, &control, &system::address::SystemClock).await;
        let served = bound.serving;
        // The update engine (B-update): none for a fixture.
        let rebuilding = search.clone();
        let updates = crate::update::start(
            config,
            &settings,
            &events,
            Box::new(move || {
                rebuilding
                    .as_ref()
                    .and_then(|s| s.progress())
                    .filter(|p| p.phase != lodestar_search::RebuildPhase::Failed)
                    .map(|_| "rebuild_running")
            }),
        );
        let companions_api = companions
            .as_ref()
            .map(|c| c.api.clone() as Arc<dyn lodestar_api::companions::CompanionsApi>);
        let system = system::System::start(
            config,
            bound,
            &api,
            &settings,
            control,
            &events,
            system::Rows {
                trackers,
                updates: updates.row.clone(),
                companions: companions.as_ref().map(|c| c.snapshot.clone()),
                companions_api: companions_api.clone(),
                workers: workers.clone(),
            },
        );
        // The start is done: a failure from here on isn't a failure at
        // start (a relaunch's window doesn't wait), and the time to here is
        // what a restart costs. Not at the bind, which now comes first.
        system::Restart::global().listening();
        lodestar_log::log_event!(
            crate::logging::events::APP_SERVING,
            address = lodestar_log::Listen(served),
            path = lodestar_log::Path::new(&config.data_dir)
        );
        Ok(Services {
            allowed_hosts: Arc::new(config.http.allowed_hosts()?),
            export_adult: settings::content::follow_export(settings.subscribe()),
            torznab_adult: settings::content::follow_torznab(settings.subscribe()),
            api,
            http,
            events,
            handles: Handles {
                subscriptions: (stop_subscriptions, refresher),
                pipeline,
                search: serving,
                hot,
                hot_dir,
                insights: (stop_insights, recorder),
                percolator,
                updates: updates.task,
                notify,
                storage: (stop_storage, sampler),
                torrent_cache: cache_task,
                cluster,
                companions,
                companion_wiring,
            },
            listener,
            system,
            companions_api,
            guided_api,
            updates: updates.api,
            webhooks,
            workers,
        })
    }

    /// What an update's self-test probes (§12.2, B-update): the bound HTTP
    /// address, whether the DHT is up (when it's on), and the index.
    #[cfg(unix)]
    pub fn probe(&self) -> crate::update::probation::Probe {
        crate::update::probation::Probe {
            http: self
                .listener
                .local_addr()
                .unwrap_or_else(|_| SocketAddr::from(([127, 0, 0, 1], 0))),
            dht: self.http.dht.clone().map(|d| {
                let up: Arc<dyn Fn() -> bool + Send + Sync> =
                    Arc::new(move || d.lock().is_ok_and(|s| s.is_some()));
                up
            }),
            search: self.handles.search.clone().map(SearchHandle::serving),
        }
    }

    /// The Windows portable update's self-test probe (PK-win-portable-upd):
    /// the same as [`Services::probe`]'s.
    #[cfg(windows)]
    pub fn portable_probe(&self) -> crate::update::windows::portable::Probe {
        crate::update::windows::portable::Probe {
            http: self
                .listener
                .local_addr()
                .unwrap_or_else(|_| SocketAddr::from(([127, 0, 0, 1], 0))),
            dht: self.http.dht.clone().map(|d| {
                let up: Arc<dyn Fn() -> bool + Send + Sync> =
                    Arc::new(move || d.lock().is_ok_and(|s| s.is_some()));
                up
            }),
            search: self.handles.search.clone().map(SearchHandle::serving),
        }
    }

    /// Serves HTTP until `signal` resolves, then shuts everything down.
    #[cfg_attr(not(windows), allow(dead_code, reason = "the Windows service's"))]
    pub async fn run(
        self,
        signal: impl Future<Output = ()> + Send + 'static,
    ) -> Result<(), BoxError> {
        self.run_until(async move {
            signal.await;
            StopKind::Full
        })
        .await
    }

    /// Serves like [`Services::run`] until `signal` resolves, then stops
    /// as it says: [`StopKind::Short`] when Windows ends the process a few
    /// seconds after (PLAT-04).
    pub async fn run_until(
        self,
        signal: impl Future<Output = StopKind> + Send + 'static,
    ) -> Result<(), BoxError> {
        let Services {
            api,
            export_adult,
            torznab_adult,
            http,
            events,
            handles,
            allowed_hosts,
            listener,
            system,
            updates,
            webhooks,
            workers,
            companions_api,
            guided_api,
        } = self;
        // Exports and other background jobs (§9): one registry, closed at
        // shutdown so open downloads end rather than hold it.
        let jobs = Arc::new(lodestar_api::jobs::Jobs::default());
        let logs = crate::logging::source();
        // Classification re-queues a stop cut short, or made while search
        // was off, run again now, in the background; the shutdown stops
        // them, and they stay pending.
        let requeues = api.filters.clone();
        let requeue_stop = requeues.as_ref().map(|f| f.shutdown.clone());
        // Filter changes that come with time take the paths a change in
        // Settings takes: a tick at start and every minute, from here,
        // where the engine and the store are loaded and a change in
        // Settings could first run. The shutdown stops it, and awaits a
        // tick under way, before the store closes.
        let (clock_stop, clock_stopped) = watch::channel(false);
        let clock_task = api
            .filters
            .clone()
            .map(|f| tokio::spawn(crate::filter_clock::run(f, clock_stopped)));
        if let Some(f) = requeues {
            // A failure is logged where it happens; it stays pending.
            tokio::task::spawn_blocking(move || {
                let _ = f.resume_requeues(crate::unix_now());
            });
        }
        // Connections from a trusted proxy aren't held to one address's
        // limit; the list is read as it is when each one arrives.
        let auth = api.auth.clone();
        let app = http::router(http, api)
            .layer(Extension(events.clone()))
            .layer(Extension(logs.clone()))
            .layer(Extension(jobs.clone()))
            .layer(Extension(export_adult))
            .layer(Extension(torznab_adult))
            .layer(Extension(system))
            .layer(Extension(updates))
            .layer(Extension(workers))
            .layer(webhooks.layer());
        let app = match companions_api {
            Some(c) => app.layer(Extension(c)),
            None => app,
        };
        let app = match guided_api {
            Some(g) => app.layer(Extension(g)),
            None => app,
        };
        // Outermost: a request for a name this server doesn't answer to
        // reaches nothing else.
        let app = http::answer_hosts(app, allowed_hosts);
        // Open streams never end on their own: closing the hub ends them,
        // and closing the jobs ends open exports, so the graceful
        // shutdown doesn't wait on them.
        let hub = events.clone();
        let (stopping_tx, stopping) = watch::channel(false);
        // The updates engine hears the stop the moment the signal fires,
        // not after the serving drain below (up to SHUTDOWN_GRACE): an
        // install that reached its switch during the drain would otherwise
        // still switch (X-upd-stop-early). `Handles::shutdown` still stops
        // its task in the same place as before: on Unix with no wait, an
        // abort at once; on Windows after `UPDATES_STOP_WAIT`.
        let updates_stop = early_updates_stop(handles.updates.as_ref().map(|(s, _)| s));
        let (signal, kind_now) = remember_kind(signal);
        let signal = on_shutdown(signal, updates_stop, move || {
            if let Some(t) = &requeue_stop {
                t.cancel();
            }
            let _ = clock_stop.send(true);
            hub.close();
            jobs.close();
            logs.close();
            let _ = stopping_tx.send(true);
        });
        // Dead clients' sockets are found in minutes, not the kernel's
        // quarter hour (APIFEAT-06): the API listener only.
        let serve = crate::serve::serve(
            listener,
            app,
            crate::serve::LIMITS,
            move |ip| auth.trusts_proxy(ip),
            |tcp| tune_api_socket(tcp, API_SOCKETS),
            signal,
        );
        // A client holding a download open without reading would keep the
        // graceful shutdown waiting forever, and nothing below would run.
        // Past the bound its connections are dropped: the tasks spawned
        // for them run on, detached, until the runtime ends, and
        // hold only the router's state, nothing `shutdown` waits on.
        // Serving has no error of its own: a failed accept is retried.
        bounded(serve, stopping, || kind_now().grace()).await;
        events.close();
        if let Some(t) = clock_task {
            let _ = t.await;
        }
        let stopped = handles.shutdown(kind_now()).await;
        // Required, and last: pending fold summaries are written first.
        // Unclean too when a save failed, though the stop itself carried
        // on and the exit stays 0 (X-stop-clean-on-save-fail).
        lodestar_log::log_event!(
            crate::logging::events::APP_STOP,
            clean = matches!(stopped, Ok(Stop::Clean))
        );
        stopped.map(|_| ())
    }
}

/// The API's user-data connection, opened after stored saved searches
/// with `verified:yes,no` take `verified:yes,imported,no`, once per
/// database (X-saved-verified-rewrite). At start, before the percolator's
/// connection opens and the API serves. Logs the counts when there were
/// any, and says whether it did.
fn open_user_data(
    db: &Path,
    config: lodestar_store::StoreConfig,
) -> Result<(Store, bool), BoxError> {
    let mut store = Store::open(db, config)?;
    let logged = match store.rewrite_saved_verified(rewrite_saved_ast)? {
        Some(n) if n.rewritten + n.unparseable + n.too_long > 0 => {
            lodestar_log::log_event!(
                lodestar_search::log_events::SAVED_VERIFIED_REWRITTEN,
                rewritten = n.rewritten,
                unparseable = n.unparseable,
                too_long = n.too_long
            );
            true
        }
        _ => false,
    };
    Ok((store, logged))
}

/// A stored saved search's AST with `verified:yes,no` rewritten, as the
/// new canonical query text and AST JSON (X-saved-verified-rewrite).
/// `Ok(None)` keeps it; `Err` is an AST this build can't read.
pub(crate) fn rewrite_saved_ast(ast: &str) -> Result<Option<(String, String)>, ()> {
    let mut node: lodestar_search::Node = serde_json::from_str(ast).map_err(|_| ())?;
    if !lodestar_search::saved_rewrite::rewrite_verified_yes_no(&mut node) {
        return Ok(None);
    }
    let json = serde_json::to_string(&node).map_err(|_| ())?;
    Ok(Some((node.to_query(), json)))
}

/// The updates stop to send when the shutdown signal fires. Unix only: its
/// engine switches in-process, which the early stop closes. On Windows the
/// `Notifier` has no switch to race, and its last look at the settings must
/// stay after the drain, so a switch to Off saved by a request still being
/// served withdraws a waiting install (X-win-upd-stop-wait, owner §2.13).
fn early_updates_stop(updates: Option<&watch::Sender<bool>>) -> Option<watch::Sender<bool>> {
    if cfg!(windows) {
        return None;
    }
    updates.cloned()
}

/// The shutdown signal as the server sees it: waits for `signal`, sends the
/// updates engine its stop at once, before anything drains, then runs
/// `rest` (closing streams and starting the drain's clock).
async fn on_shutdown(
    signal: impl Future<Output = ()>,
    updates_stop: Option<watch::Sender<bool>>,
    rest: impl FnOnce(),
) {
    signal.await;
    if let Some(stop) = &updates_stop {
        let _ = stop.send(true);
    }
    rest();
}

/// How long the graceful shutdown waits for open connections once the
/// signal fires (B-log1b, §2.19).
pub const SHUTDOWN_GRACE: Duration = Duration::from_secs(10);

/// How a stop goes (PLAT-04).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopKind {
    /// Every other stop: Ctrl+C, Ctrl+Break, `SIGTERM`, the service's
    /// stop, Restart now, a lost network.
    Full,
    /// The Windows console's close, log-off and shutdown events: Windows
    /// ends the process a few seconds after (about 5 s for a closed
    /// window). The same saves in the same order, with the slow waits cut
    /// ([`SHORT_STOP_GRACE`], [`SHORT_PLUGIN_WAIT`]) and the companions
    /// stopped after the saves, so the queue, the DHT state and the hot
    /// snapshot are saved first. If Windows ends it before the stop event
    /// is written, the next start runs the unclean-stop repair, as after
    /// any crash.
    Short,
}

impl StopKind {
    /// How long serving drains open connections.
    fn grace(self) -> Duration {
        match self {
            StopKind::Full => SHUTDOWN_GRACE,
            StopKind::Short => SHORT_STOP_GRACE,
        }
    }
}

/// `signal` as the server waits for it, and how to stop: the kind it
/// resolved to once it has, else [`StopKind::Full`] (a serve that ended by
/// itself, with an error).
fn remember_kind(
    signal: impl Future<Output = StopKind> + Send + 'static,
) -> (
    impl Future<Output = ()> + Send + 'static,
    impl Fn() -> StopKind + Send + Sync + 'static,
) {
    let kind = Arc::new(std::sync::OnceLock::new());
    let set = kind.clone();
    let signal = async move {
        let _ = set.set(signal.await);
    };
    (signal, move || {
        kind.get().copied().unwrap_or(StopKind::Full)
    })
}

/// The pipeline's stop for `kind`: a short stop waits at most
/// [`SHORT_PLUGIN_WAIT`] for all the plugins together.
async fn stop_pipeline(
    pipeline: Pipeline,
    kind: StopKind,
) -> Result<lodestar_pipeline::Stopped, lodestar_pipeline::Error> {
    match kind {
        StopKind::Full => pipeline.stop().await,
        StopKind::Short => pipeline.stop_within(SHORT_PLUGIN_WAIT).await,
    }
}

/// How long a full stop waits for the notification dispatcher, from its
/// stop (sent first): past its own 3 s deadline for a send under way. A
/// send cut off stays pending and goes once more at the next start.
pub const NOTIFY_STOP_WAIT: Duration = Duration::from_secs(4);

/// Waits for the dispatcher to end ([`NOTIFY_STOP_WAIT`] at most; not at
/// all for a short stop), then aborts it.
async fn stop_notify(mut task: tokio::task::JoinHandle<()>, kind: StopKind) {
    let wait = match kind {
        StopKind::Full => NOTIFY_STOP_WAIT,
        StopKind::Short => Duration::ZERO,
    };
    if tokio::time::timeout(wait, &mut task).await.is_err() {
        task.abort();
        let _ = task.await;
    }
}

/// A short stop's drain of open connections, in place of
/// [`SHUTDOWN_GRACE`]: a request still running is cut off after it.
pub const SHORT_STOP_GRACE: Duration = Duration::from_secs(1);

/// A short stop's one deadline for all the plugins to end, after which
/// whatever is left is aborted ([`Pipeline::stop_within`]), in place of
/// the configured 15 s for each in turn. The DHT saves its state in well
/// under it; plugins that ignore their stop, however many, can no longer
/// use up the time the queue's and the writer's saves need.
pub const SHORT_PLUGIN_WAIT: Duration = Duration::from_secs(1);

/// How long the stop waits for the updates task to end by itself before
/// it's aborted: time for its last work at a stop. On Windows that's
/// taking back a waiting install when updates were just switched Off
/// (X-win-upd-stop-wait). With [`SHUTDOWN_GRACE`], the saves and
/// [`RUNTIME_GRACE`], inside the SCM's 30 s stop hint.
#[cfg(windows)]
pub const UPDATES_STOP_WAIT: Duration = Duration::from_secs(2);
/// None on Unix: the engine's task runs installs itself, and one let run
/// on at a stop could reach its switch and turn the stop into a restart
/// on the new version. It's aborted at once, as before (a poll already
/// under way on another worker still runs on to its next await).
#[cfg(not(windows))]
pub const UPDATES_STOP_WAIT: Duration = Duration::ZERO;

/// Stops the updates task: the stop is sent, the task gets `wait` to
/// finish its last work, and only then is it aborted. A check under way
/// may be mid-download and never see the stop; it's abandoned, which is
/// safe, as it writes only after it's verified, by rename. With no wait,
/// the task is aborted at once, with no wait for it to be polled.
pub(crate) async fn stop_updates(
    stop: watch::Sender<bool>,
    mut task: JoinHandle<()>,
    wait: Duration,
) {
    let _ = stop.send(true);
    if wait.is_zero() || tokio::time::timeout(wait, &mut task).await.is_err() {
        task.abort();
        let _ = task.await;
    }
}

/// How long the runtime waits, once serving has ended, for blocking tasks
/// still running (a stuck read): the exit, and the Windows service's stop,
/// never hang on one. With [`SHUTDOWN_GRACE`], [`UPDATES_STOP_WAIT`] (2 s
/// on Windows) and the saves, inside the update supervisor's and the
/// SCM's 30 s.
pub const RUNTIME_GRACE: Duration = Duration::from_secs(5);

/// How long the stop's last checkpoint waits for other connections
/// ([`empty_the_log`]). Nothing depends on it, so it takes little of the
/// time a stop has.
const LAST_CHECKPOINT_WAIT: Duration = Duration::from_secs(1);

/// `serve`'s result, or `None` once `grace` (read when `stopping` turns
/// true) has passed since: the future is dropped then, and
/// `app.shutdown_forced` is logged.
async fn bounded<T>(
    serve: impl Future<Output = T>,
    stopping: watch::Receiver<bool>,
    grace: impl FnOnce() -> Duration,
) -> Option<T> {
    tokio::select! {
        served = serve => Some(served),
        waited = forced_after(stopping, grace) => {
            lodestar_log::log_event!(
                crate::logging::events::APP_SHUTDOWN_FORCED,
                waited_s = waited.as_secs()
            );
            None
        }
    }
}

/// Resolves `grace()` after `stopping` turns true, with the time it
/// waited; never if it doesn't turn true.
async fn forced_after(
    mut stopping: watch::Receiver<bool>,
    grace: impl FnOnce() -> Duration,
) -> Duration {
    while !*stopping.borrow_and_update() {
        if stopping.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
    let grace = grace();
    tokio::time::sleep(grace).await;
    grace
}

/// How a stop that ran to its end went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stop {
    /// Every save worked, and the stop event was written last.
    Clean,
    /// These saves failed (`app.stop_saves_failed`, by their
    /// [`lodestar_pipeline::stop_save`] names): no stop event was
    /// written, so the next start runs the unclean-stop repair.
    SavesFailed(Vec<&'static str>),
}

impl Handles {
    /// Stops every service in order: the blocklist refresher, the
    /// pipeline (which saves the queue and DHT state and commits the last
    /// batch), then the indexer, then the percolator. The stop event is
    /// the last write, and only when every save before it worked: a failed
    /// save never stops the rest, but leaves the stop unclean, so the next
    /// start runs the repair (X-stop-clean-on-save-fail). A
    /// [`StopKind::Short`] stop gives the plugins one shared deadline,
    /// [`SHORT_PLUGIN_WAIT`], and stops the companions after the saves.
    pub async fn shutdown(self, kind: StopKind) -> Result<Stop, BoxError> {
        lodestar_log::log_event!(crate::logging::events::APP_STOPPING);
        // The dispatcher's stop goes first, so a send's deadline runs
        // alongside the waits below (X-notify-dispatch).
        crate::notify_dispatch::tee_updates(None);
        if let Some((stop, _)) = &self.notify {
            let _ = stop.send(true);
        }
        // First, and never waits on a sample under way.
        let (stop, sampler) = self.storage;
        let _ = stop.send(true);
        let _ = sampler.await;
        if let Some((stop, task)) = self.updates {
            stop_updates(stop, task, UPDATES_STOP_WAIT).await;
        }
        // A send under way gets its deadline, then stays pending for the
        // next start; a short stop doesn't wait for it.
        if let Some((_, task)) = self.notify {
            stop_notify(task, kind).await;
        }
        let (stop, refresher) = self.subscriptions;
        let _ = stop.send(true);
        let _ = refresher.await;
        // Before the pipeline: nothing more is queued or handed over.
        if let Some((stop, task)) = self.torrent_cache {
            let _ = stop.send(true);
            let _ = task.await;
        }
        // No remote session outlives the pipeline's save.
        self.cluster.shutdown().await;
        let pipeline = stop_pipeline(self.pipeline, kind).await;
        // After the plugins that use them, even if the pipeline's stop
        // failed; each companion's stop is bounded. A short stop saves
        // first: the companions come last.
        let mut companions = self.companions;
        if kind == StopKind::Full
            && let Some(c) = companions.take()
        {
            c.shutdown().await;
        }
        let tail = StopTail {
            hot: self.hot,
            hot_dir: self.hot_dir,
            search: self.search,
            insights: Some(self.insights),
            percolator: self.percolator,
        };
        let stopped = match pipeline {
            Ok(pipeline) => stop_after_pipeline(pipeline, tail).await,
            Err(e) => Err(e.into()),
        };
        if let Some(c) = companions {
            c.shutdown().await;
        }
        stopped
    }
}

/// What stops after the pipeline, in [`stop_after_pipeline`]'s order.
struct StopTail {
    hot: Arc<HotColumns>,
    hot_dir: std::path::PathBuf,
    search: Option<Arc<Serving>>,
    /// None when a start failed before it was spawned ([`Abandon`]).
    insights: Option<(watch::Sender<bool>, JoinHandle<()>)>,
    percolator: Option<(watch::Sender<bool>, JoinHandle<()>)>,
}

/// What a start that fails part-way stops before it returns its error
/// (PLAT-01): whatever has started, in [`Handles::shutdown`]'s order, so a
/// failed start saves what a stop saves. Without it the running pipeline,
/// index and tasks were dropped: no queue, DHT state or hot snapshot
/// saved, and the next start rebuilt the hot columns from SQLite and ran
/// the unclean-stop repair. The start's own error is returned unchanged
/// (exit 1, `app.command_failed`); a failure while stopping is logged
/// where it happens, as at a stop.
struct Abandon {
    hot: Arc<HotColumns>,
    hot_dir: std::path::PathBuf,
    /// The settings connection: the snapshot's stamp is written through it
    /// when the pipeline (which holds the writer's) never ran.
    control: Arc<Mutex<Store>>,
    search: Option<Arc<Serving>>,
    companions: Option<crate::companions::Companions>,
}

/// What had started after the pipeline when the start failed.
struct StartedAfter {
    cluster: Option<crate::cluster::Cluster>,
    /// The blocklist refresher and its stop.
    subscriptions: Option<(watch::Sender<bool>, JoinHandle<()>)>,
}

impl Abandon {
    /// The pipeline isn't running (it failed to start, or a step before
    /// it did): the companions stop, the hot snapshot is saved again, so
    /// the next start loads it, and the indexer stops. No stop event: a
    /// pipeline that failed part-way through its start may have written
    /// its start event, and then the next start runs the repair. Nor
    /// `app.stopping`, whose queue and DHT state aren't saved here: the
    /// start's error is logged (`app.command_failed`).
    async fn before_pipeline(self, error: BoxError) -> BoxError {
        if let Some(c) = self.companions {
            c.shutdown().await;
        }
        let (hot, dir, control) = (self.hot, self.hot_dir, self.control);
        let saved = tokio::task::spawn_blocking(move || {
            let mut store = control.lock().unwrap_or_else(|e| e.into_inner());
            save_hot_again(&mut store, &hot, &dir);
        })
        .await;
        if let Err(e) = saved {
            lodestar_log::log_event!(
                crate::logging::events::APP_HOT_SAVE_FAILED,
                error = lodestar_log::Error::new(&e)
            );
        }
        if let Some(search) = self.search {
            // A failure is the search crate's to log; the start's error
            // is the one returned.
            let _ = tokio::task::spawn_blocking(move || search.stop()).await;
        }
        error
    }

    /// The pipeline ran: what started after it stops first, then the
    /// pipeline (its queue, DHT state and last commit saved), the
    /// companions, and the same tail as a stop ([`stop_after_pipeline`]):
    /// the hot snapshot, the indexer, and the stop event last, only when
    /// every save worked. So the next start finds a clean stop.
    async fn after_pipeline(
        self,
        pipeline: Pipeline,
        started: StartedAfter,
        error: BoxError,
    ) -> BoxError {
        lodestar_log::log_event!(crate::logging::events::APP_STOPPING);
        if let Some((stop, refresher)) = started.subscriptions {
            let _ = stop.send(true);
            let _ = refresher.await;
        }
        if let Some(cluster) = started.cluster {
            cluster.shutdown().await;
        }
        let stopped = pipeline.stop().await;
        if let Some(c) = self.companions {
            c.shutdown().await;
        }
        // A pipeline whose stop failed (a task that panicked) has no store
        // to save through: no stop event, so the next start repairs.
        if let Ok(stopped) = stopped {
            let tail = StopTail {
                hot: self.hot,
                hot_dir: self.hot_dir,
                search: self.search,
                insights: None,
                percolator: None,
            };
            let _ = stop_after_pipeline(stopped, tail).await;
        }
        error
    }
}

/// Saves the hot snapshot again after a start failed before the pipeline
/// ran (blocking): `open_hot` cleared its stamp, and nothing has changed
/// the columns since. A failure is logged, and costs the next start a
/// rebuild from SQLite, as before.
fn save_hot_again(store: &mut Store, hot: &HotColumns, dir: &Path) {
    if let Err(e) = lodestar_pipeline::save_hot(store, hot, dir) {
        lodestar_log::log_event!(
            crate::logging::events::APP_HOT_SAVE_FAILED,
            error = lodestar_log::Error::new(&e)
        );
    }
}

/// The end of [`Handles::shutdown`], once the pipeline has stopped: the
/// hot-column snapshot, the indexer, the insights recorder and the
/// percolator, then the stop event, last ([`finish_stop`]). The stop
/// tests run this same tail.
async fn stop_after_pipeline(
    stopped: lodestar_pipeline::Stopped,
    tail: StopTail,
) -> Result<Stop, BoxError> {
    let lodestar_pipeline::Stopped {
        store,
        mut failed,
        queued,
    } = stopped;
    // A failed snapshot only costs a rebuild from SQLite at the next
    // start; the indexer still gets to stop cleanly.
    let store = save_hot_at_stop(store, tail.hot, tail.hot_dir, &mut failed).await;
    if let Some(search) = tail.search {
        // After the writer, so the last batch gets indexed too. Other
        // handles (requests still finishing) may hold it: stopping
        // works through a shared one.
        tokio::task::spawn_blocking(move || search.stop()).await??;
    }
    // After the indexer's last commit, which it then records.
    if let Some((stop, recorder)) = tail.insights {
        let _ = stop.send(true);
        let _ = recorder.await;
    }
    if let Some((stop, task)) = tail.percolator {
        // After the indexer, whose last commit it may still record.
        let _ = stop.send(true);
        let _ = task.await;
    }
    Ok(finish_stop(store, failed, queued).await)
}

/// Snapshots the hot columns through the writer's store, after the
/// pipeline stopped; a failure is added to `failed`. The store, or `None`
/// if it went with a task that panicked.
async fn save_hot_at_stop(
    store: Store,
    hot: Arc<HotColumns>,
    hot_dir: std::path::PathBuf,
    failed: &mut Vec<&'static str>,
) -> Option<Store> {
    let saved = tokio::task::spawn_blocking(move || {
        let mut store = store;
        let saved = lodestar_pipeline::save_hot(&mut store, &hot, &hot_dir);
        (store, saved)
    })
    .await;
    let (store, error) = match saved {
        Ok((store, Ok(()))) => return Some(store),
        Ok((store, Err(e))) => (Some(store), lodestar_log::Error::new(&e)),
        Err(e) => (None, lodestar_log::Error::new(&e)),
    };
    failed.push(lodestar_pipeline::stop_save::HOT);
    lodestar_log::log_event!(crate::logging::events::APP_HOT_SAVE_FAILED, error = error);
    store
}

/// The end of a stop, once every service has stopped: the stop event is
/// written last, and only when no save failed. The next start trusts it
/// and skips the repair; a write that fails here (a full disk) leaves the
/// stop unclean, which is then the truth. Logs the outcome.
async fn finish_stop(store: Option<Store>, mut failed: Vec<&'static str>, queued: usize) -> Stop {
    if let (true, Some(store)) = (failed.is_empty(), store)
        && !record_stop(store, queued).await
    {
        failed.push(lodestar_pipeline::stop_save::STOP_EVENT);
    }
    stop_outcome(failed)
}

/// Writes the stop event through `store`, then empties the WAL; whether
/// the event landed.
async fn record_stop(mut store: Store, queued: usize) -> bool {
    let written = tokio::task::spawn_blocking(move || {
        lodestar_pipeline::record_stop(&mut store, queued)?;
        empty_the_log(&store);
        Ok(())
    })
    .await;
    let error = match written {
        Ok(Ok(())) => return true,
        Ok(Err(e)) => lodestar_pipeline::log_events::store_error(&e),
        Err(_) => lodestar_log::Error::kind("join"),
    };
    lodestar_log::log_event!(
        lodestar_pipeline::log_events::STORE_WRITE_FAILED,
        error = error
    );
    false
}

/// Folds the stop's last writes into the store's main file (blocking). The
/// writer's own checkpoint came before them, and SQLite's at the last close
/// isn't certain: of two connections that close at the same moment, each can
/// take the other for one that stays (X-stop-checkpoint). A failure is
/// logged and no more: the writes are safe in the WAL, which the next open
/// reads.
fn empty_the_log(store: &Store) {
    let error = match store.checkpoint_within(LAST_CHECKPOINT_WAIT) {
        Ok(true) => return,
        Ok(false) => lodestar_log::Error::kind("busy"),
        Err(e) => lodestar_pipeline::log_events::store_error(&e),
    };
    lodestar_log::log_event!(
        lodestar_pipeline::log_events::CHECKPOINT_FAILED,
        error = error
    );
}

/// The stop's outcome from the saves that failed, logged.
fn stop_outcome(failed: Vec<&'static str>) -> Stop {
    if failed.is_empty() {
        lodestar_log::log_event!(crate::logging::events::APP_STOPPED_CLEANLY);
        return Stop::Clean;
    }
    // One line per save: a label is a fixed string, never a joined one.
    for save in &failed {
        lodestar_log::log_event!(
            crate::logging::events::APP_STOP_SAVES_FAILED,
            failed = *save
        );
    }
    Stop::SavesFailed(failed)
}

/// The webhook route's sink: the `arr_webhooks` plugin's inbox, which
/// parses with its bounded reader and never waits (SRC-11b).
struct ArrSink(lodestar_sources_plugins::arr::Inbox);

impl lodestar_api::webhooks::WebhookSink for ArrSink {
    fn deliver(
        &self,
        integration: lodestar_api::webhooks::Integration,
        body: &[u8],
    ) -> lodestar_api::webhooks::Delivered {
        use lodestar_api::webhooks::{Delivered, Integration};
        use lodestar_sources_plugins::arr::{App, Delivery};
        let app = match integration {
            Integration::Sonarr => App::Sonarr,
            Integration::Radarr => App::Radarr,
        };
        match self.0.deliver(app, body) {
            Delivery::Found => Delivered::Found,
            Delivery::Ignored => Delivered::Ignored,
            Delivery::Malformed => Delivered::Malformed,
            Delivery::Busy => Delivered::Busy,
            Delivery::Off { test } => Delivered::Off { test },
        }
    }
}

/// The API's interest hints go to the scrape scheduler; its searches to
/// the Serve rollups (§10.9.5).
#[derive(Debug)]
struct Events {
    health: Option<HealthHandle>,
    rollups: Arc<Rollups>,
    /// The torrent cache's interest hints, while it's enabled (SRC-13b).
    torrent_cache: Option<crate::torrent_cache::InterestHints>,
    /// The verify feeder, for opened torrents ([`asked_on_open`]).
    verify: Option<lodestar_pipeline::verify_feed::Opened>,
}

/// The verify feeder, if opening a torrent may ask for it: only while
/// opening one is `scraped`: with that switched off, this asks for nothing
/// either (X-verify-opened-first, runner).
fn asked_on_open<T: Clone>(scraped: bool, feeder: Option<&T>) -> Option<T> {
    feeder.filter(|_| scraped).cloned()
}

impl lodestar_api::ApiEvents for Events {
    fn interest(&self, id: i64) {
        if let Some(h) = &self.health {
            h.interest(id);
        }
        // Only an id: what it may look up, and whether it's private, is
        // read from the store (SRC-13b).
        if let Some(c) = &self.torrent_cache {
            c.hint(id);
        }
    }

    fn opened(&self, id: i64) {
        self.interest(id);
        if let Some(v) = &self.verify {
            v.ask(id);
        }
    }

    fn searched(&self, took: Duration, total: Option<usize>) {
        let now = crate::unix_now();
        let outcome = match total {
            Some(0) => 1,
            Some(_) => 0,
            None => 2,
        };
        self.rollups.add_dim(now, metric::SEARCHES, 0, outcome, 1);
        self.rollups.add_dim(
            now,
            metric::SEARCH_LATENCY,
            0,
            metric::latency_bucket(took),
            1,
        );
    }
}

/// TCP options for a socket the API accepted.
#[derive(Debug, Clone, Copy)]
struct SocketTuning {
    /// Idle time before the first keepalive probe.
    keepalive_idle: Duration,
    /// Between probes.
    keepalive_interval: Duration,
    /// How long sent data may stay unacknowledged before the kernel drops
    /// the connection (Linux's `TCP_USER_TIMEOUT`). Keepalive alone never
    /// fires while a heartbeat is waiting for its ACK: the retransmission
    /// timer governs then, about 15 minutes by default.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    user_timeout: Duration,
}

/// A client that vanished without a FIN or RST (a phone leaving Wi-Fi, a
/// dropped NAT mapping) is found within about two minutes on Linux.
/// Elsewhere keepalive covers idle sockets, and the event hub's
/// per-session replacement covers a dead event stream (its heartbeats
/// never fill the send buffer, so the send deadline doesn't). A healthy
/// client ACKs the 15 s event-stream heartbeat, so it never comes near
/// these. The trade-off: on Linux 5.11 and later, a download whose reader
/// holds the window shut for over 2 minutes (a paused browser download of
/// an export, backup or log) is cut too, and has to be restarted.
const API_SOCKETS: SocketTuning = SocketTuning {
    keepalive_idle: Duration::from_secs(60),
    keepalive_interval: Duration::from_secs(15),
    user_timeout: Duration::from_secs(120),
};

/// Best effort: a socket that refuses an option keeps the system's.
fn tune_api_socket(tcp: &mut tokio::net::TcpStream, t: SocketTuning) {
    let s = socket2::SockRef::from(&*tcp);
    let _ = s.set_tcp_keepalive(
        &socket2::TcpKeepalive::new()
            .with_time(t.keepalive_idle)
            .with_interval(t.keepalive_interval),
    );
    #[cfg(target_os = "linux")]
    let _ = s.set_tcp_user_timeout(Some(t.user_timeout));
}

#[cfg(test)]
mod socket_tests {
    use tokio::net::{TcpListener, TcpStream};

    use super::*;

    async fn pair() -> (TcpStream, TcpStream) {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let client = TcpStream::connect(l.local_addr().unwrap()).await.unwrap();
        let (server, _) = l.accept().await.unwrap();
        (server, client)
    }

    /// The options read back as set. What they do (probe an idle peer,
    /// drop one that leaves sent data unacknowledged) is the kernel's, and
    /// loopback ACKs everything at once, so a test here couldn't fail.
    #[tokio::test]
    async fn accepted_sockets_get_keepalive_and_a_user_timeout() {
        let (mut server, _client) = pair().await;
        let s = socket2::SockRef::from(&server);
        assert!(!s.keepalive().unwrap(), "off by default");
        tune_api_socket(&mut server, API_SOCKETS);
        let s = socket2::SockRef::from(&server);
        assert!(s.keepalive().unwrap());
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            assert_eq!(s.tcp_keepalive_time().unwrap(), Duration::from_secs(60));
            assert_eq!(s.tcp_keepalive_interval().unwrap(), Duration::from_secs(15));
        }
        #[cfg(target_os = "linux")]
        assert_eq!(
            s.tcp_user_timeout().unwrap(),
            Some(Duration::from_secs(120))
        );
    }
}

#[cfg(test)]
mod search_counter_tests {
    use super::*;

    /// Insights' Serve reads what `searched` writes, by the same codes,
    /// and its latency midpoints assume bucket `b` is `[2^(b-1), 2^b)` ms.
    #[test]
    fn insights_reads_the_search_counters_as_they_are_written() {
        use lodestar_api::insights::codes::metric as read;
        assert_eq!(read::SEARCHES, metric::SEARCHES);
        assert_eq!(read::SEARCH_LATENCY, metric::SEARCH_LATENCY);
        let b = |us: u64| metric::latency_bucket(Duration::from_micros(us));
        assert_eq!(b(999), 0, "under 1 ms");
        assert_eq!(b(1_000), 1);
        assert_eq!((b(4_000), b(7_999)), (3, 3), "[4, 8) ms");
        assert_eq!(b(8_000), 4);
        assert_eq!(b(16_383_999), 14);
        assert_eq!(b(32_768_000), 16, "the open last bucket");
        assert_eq!(b(3_600_000_000), 16);
    }
}

/// The crawler gate's searchable count (CR-gate-metrics) follows the
/// serving index's commits, which outlive a swap. The pipeline was
/// started with `gate_follows_index` set from the same index, so the
/// writer has handed ids over since its first commit.
fn follow_gate(gate: Arc<GateStats>, hook: &CommitHook) {
    hook.add(move |c| gate.searchable(c.max_torrent_id, c.at as i64));
}

#[cfg(test)]
mod gate_tests {
    use std::net::SocketAddr;
    use std::time::Instant;

    use lodestar_metainfo::{Info, InfoHash};
    use lodestar_peer_wire::{FailureKind, FetchStats, Fetched};
    use lodestar_pipeline::PipelineConfig;
    use lodestar_pipeline::gate::Origin;
    use lodestar_sources::{
        BoxFuture, Consent, Fetcher, Found, Kind, Manifest, Network, PluginError, Priority, Risk,
        SourceCtx,
    };
    use lodestar_store::StoreConfig;

    use super::*;

    static ONE: Manifest = Manifest {
        id: "one",
        name: "One key",
        version: "1",
        kinds: &[Kind::Discovery],
        networks: &[Network::Bt],
        endpoints: &[],
        risk: Risk::Low,
        consent: Consent::None,
        default_priority: Priority::Normal,
        enabled_by_default: true,
        always_adult: false,
        finds_private: false,
    };

    /// Reports one key, with a peer, then waits.
    struct One(InfoHash);

    impl SourcePlugin for One {
        fn manifest(&self) -> &Manifest {
            &ONE
        }

        fn run(&self, mut ctx: SourceCtx) -> BoxFuture<'_, Result<(), PluginError>> {
            let found =
                Found::key(self.0, 0).with_peers(vec![SocketAddr::from(([10, 0, 0, 1], 1))]);
            Box::pin(async move {
                ctx.emitter
                    .emit(found)
                    .await
                    .map_err(|_| PluginError("closed".into()))?;
                ctx.shutdown.requested().await;
                Ok(())
            })
        }
    }

    /// Every peer serves the same verified dictionary.
    struct Serves(Vec<u8>);

    impl Fetcher for Serves {
        fn fetch(
            &self,
            _peer: SocketAddr,
            _key: InfoHash,
        ) -> BoxFuture<'static, Result<Fetched, FailureKind>> {
            let info = self.0.clone();
            Box::pin(async move {
                Ok(Fetched {
                    info,
                    v2: false,
                    encrypted: false,
                    pex: Vec::new(),
                    client: None,
                })
            })
        }
    }

    /// The wiring `start` uses: a network-new torrent reaches the gate's
    /// searchable count through a real serving index's commit, so a
    /// broken hook can't leave the gate's numerator at 0 unnoticed.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_serving_index_commit_reaches_the_gate() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("t.db");
        let store = Store::open(&db, StoreConfig::default()).unwrap();
        let serving = Serving::open_or_rebuild(
            &dir.path().join("index"),
            &db,
            ServingConfig {
                live: LiveConfig {
                    heap_bytes: 15 << 20,
                    poll: Duration::from_millis(20),
                    commit_every: Duration::from_millis(50),
                    ..LiveConfig::default()
                },
                ..ServingConfig::default()
            },
        )
        .unwrap();
        // A single-file info dictionary, bencoded by hand (keys sorted).
        let mut raw =
            b"d6:lengthi1048576e4:name14:Gate.Probe.mkv12:piece lengthi262144e6:pieces80:".to_vec();
        raw.extend([0u8; 80]);
        raw.push(b'e');
        let key = Info::parse(&raw).unwrap().primary_hash();
        let pipeline = Pipeline::start_with(
            PipelineConfig {
                flush_every: Duration::from_millis(100),
                batch_wait: Duration::from_millis(10),
                gate_follows_index: true,
                ..PipelineConfig::default()
            },
            store,
            vec![Arc::new(One(key))],
            Arc::new(Serves(raw)),
        )
        .await
        .unwrap();
        let gate = pipeline.monitor().gate().clone();
        follow_gate(gate.clone(), serving.commit_hook());

        let deadline = Instant::now() + Duration::from_secs(20);
        while gate.searchable_new(Origin::Network) < 1 {
            assert!(
                Instant::now() < deadline,
                "not searchable: {} new verified, {} indexed, watermark {}",
                gate.new_verified(Origin::Network),
                serving.stats().indexed.load(Ordering::Relaxed),
                serving.stats().watermark.load(Ordering::Relaxed),
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(gate.new_verified(Origin::Network), 1);
        assert_eq!(gate.latency.cumulative().last().copied(), Some(1));
        let body = crate::metrics::render(&pipeline.monitor(), None, &FetchStats::default());
        assert!(
            body.contains("lodestar_searchable_new_total{origin=\"network\"} 1\n"),
            "{body}"
        );
        pipeline.shutdown().await.unwrap();
        serving.shutdown().unwrap();
    }
}

/// The Prowlarr source's saved settings as read at start: none saved, or
/// the text, passed on; a store that can't read them fails the start,
/// naming the setting and never its value (X-prowlarr-register). (A key
/// that can't be read doesn't: `Prowlarr::at_start` pins that, and every
/// run stops on it, so a restored backup without `secrets.key` still
/// starts.)
fn prowlarr_saved(
    read: lodestar_store::Result<Option<String>>,
) -> Result<Option<String>, BoxError> {
    read.map_err(|e| format!("reading the Prowlarr source's settings: {e}").into())
}

#[cfg(test)]
mod prowlarr_tests {
    use super::*;

    #[test]
    fn a_store_error_reading_prowlarrs_settings_fails_the_start() {
        let err = prowlarr_saved(Err(lodestar_store::Error::Corrupt("setting is not text")))
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("reading the Prowlarr source's settings"),
            "{err}"
        );
        assert!(err.contains("setting is not text"), "{err}");
    }

    #[test]
    fn saved_or_missing_settings_pass_through() {
        assert_eq!(prowlarr_saved(Ok(None)).unwrap(), None);
        let saved = r#"{"url":"http://prowlarr.lan:9696/","manager":"prowlarr"}"#;
        assert_eq!(
            prowlarr_saved(Ok(Some(saved.to_string())))
                .unwrap()
                .as_deref(),
            Some(saved)
        );
    }
}

#[cfg(test)]
mod bounded_tests {
    use super::*;

    /// Every case finishes well inside this; it only keeps a broken one
    /// from hanging the suite.
    const DEADLINE: Duration = Duration::from_secs(10);

    /// A serve future that never ends (a stalled client's) is dropped
    /// once the bound has passed after the signal.
    #[tokio::test]
    async fn a_serve_that_never_ends_is_dropped_after_the_bound() {
        let (tx, rx) = watch::channel(false);
        tx.send(true).unwrap();
        let got = tokio::time::timeout(
            DEADLINE,
            bounded(std::future::pending::<()>(), rx, || {
                Duration::from_millis(50)
            }),
        )
        .await
        .expect("the bound ended it");
        assert_eq!(got, None);
    }

    /// A serve future that ends wins, whatever the bound.
    #[tokio::test]
    async fn a_serve_that_ends_returns_its_result() {
        let (tx, rx) = watch::channel(false);
        tx.send(true).unwrap();
        let got = tokio::time::timeout(DEADLINE, bounded(async { 7 }, rx, || DEADLINE * 2))
            .await
            .unwrap();
        assert_eq!(got, Some(7));
    }

    /// The bound is read when the signal fires, not before (PLAT-04): a
    /// short stop's grace, chosen by the signal, is the one waited.
    #[tokio::test]
    async fn the_bound_is_read_when_the_signal_fires() {
        let (tx, rx) = watch::channel(false);
        let short = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let read = short.clone();
        let grace = move || {
            if read.load(std::sync::atomic::Ordering::SeqCst) {
                Duration::from_millis(50)
            } else {
                DEADLINE * 10
            }
        };
        let race = tokio::spawn(bounded(std::future::pending::<()>(), rx, grace));
        // Polled first (this test's runtime has one thread), so a bound
        // read up front would be the long one.
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        short.store(true, std::sync::atomic::Ordering::SeqCst);
        tx.send(true).unwrap();
        let got = tokio::time::timeout(DEADLINE, race)
            .await
            .expect("the short bound ended it")
            .unwrap();
        assert_eq!(got, None);
    }

    /// The stop's kind is the one the signal resolved to, and the full
    /// stop until it has (PLAT-04).
    #[tokio::test]
    async fn the_signal_says_how_to_stop() {
        let (fire, fired) = tokio::sync::oneshot::channel();
        let (signal, kind) = remember_kind(async move { fired.await.unwrap() });
        assert_eq!(kind(), StopKind::Full, "a serve that ends by itself");
        fire.send(StopKind::Short).unwrap();
        tokio::time::timeout(DEADLINE, signal).await.unwrap();
        assert_eq!(kind(), StopKind::Short);
        assert_eq!(StopKind::Short.grace(), SHORT_STOP_GRACE);
        assert_eq!(StopKind::Full.grace(), SHUTDOWN_GRACE);
    }

    /// Before the signal the bound never runs, even at zero: only `serve`
    /// can end the race.
    #[tokio::test]
    async fn without_the_signal_the_bound_never_runs() {
        let (_tx, rx) = watch::channel(false);
        let (done, ended) = tokio::sync::oneshot::channel();
        let serve = async move { ended.await.unwrap() };
        let race = tokio::spawn(bounded(serve, rx, || Duration::ZERO));
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        done.send("served").unwrap();
        let got = tokio::time::timeout(DEADLINE, race).await.unwrap().unwrap();
        assert_eq!(got, Some("served"));
    }
}

/// X-vpn-bind-ui: a VPN guard's reason code (`iface::Down::code`) as the
/// stream's crawler frame carries it. An unknown code still reads as down.
fn vpn_reason(code: &str) -> lodestar_api::dto::events::VpnDown {
    lodestar_api::dto::events::VpnDown::from_code(code)
        .unwrap_or(lodestar_api::dto::events::VpnDown::Down)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// X-verify-opened-first: an opened torrent goes to the verify feeder,
    /// and to nobody with scraping off. A hit in a search never does.
    #[test]
    fn an_opened_torrent_is_asked_for_only_while_scraping() {
        use lodestar_api::ApiEvents;
        for scraped in [true, false] {
            let (feeder, mut asked) = lodestar_pipeline::verify_feed::opened();
            let (hints, mut hinted) = crate::torrent_cache::InterestHints::new();
            let events = Events {
                health: None,
                rollups: Arc::default(),
                torrent_cache: Some(hints),
                verify: asked_on_open(scraped, Some(&feeder)),
            };
            events.interest(6);
            events.opened(7);
            assert_eq!(asked.try_recv().ok(), scraped.then_some(7));
            assert!(asked.try_recv().is_err());
            // Opening one is interest too, whatever the feeder does.
            assert_eq!(
                [hinted.try_recv().ok(), hinted.try_recv().ok()],
                [Some(6), Some(7)]
            );
            assert!(hinted.try_recv().is_err());
        }
    }

    /// X-diskfull-folder-create: a data folder that can't be created fails
    /// the start with `CreateDataDir`, the OS error kept as its source, so
    /// `disk_full` can see a full disk; the text is as before. Here the
    /// folder's parent is a file, so the create fails before anything
    /// else starts.
    #[tokio::test]
    async fn a_data_folder_that_cant_be_created_keeps_its_os_error() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a-file");
        std::fs::write(&file, b"").unwrap();
        let data_dir = file.join("data");
        let config = Config {
            data_dir: data_dir.clone(),
            ..Config::default()
        };
        let Err(e) = Services::start(&config).await else {
            panic!("a data folder under a file can't be created");
        };
        let create = e
            .downcast_ref::<CreateDataDir>()
            .expect("the error is CreateDataDir");
        assert_eq!(create.path, data_dir);
        let source = std::error::Error::source(create).expect("the OS error is kept");
        assert!(source.downcast_ref::<std::io::Error>().is_some());
        let text = e.to_string();
        assert!(
            text.starts_with(&format!("creating {}: ", data_dir.display())),
            "{text}"
        );
    }

    /// Every reason the VPN guard gives reaches the status pill as itself,
    /// never the "down" fallback. The match is exhaustive, so a new
    /// `iface::Down` variant fails to compile here until it's mapped.
    #[test]
    fn every_vpn_reason_reaches_the_stream_as_itself() {
        use lodestar_network_policy::host_model::HostModel;
        use lodestar_network_policy::iface::Down;
        for d in [
            Down::Missing,
            Down::Down,
            Down::NoAddress,
            Down::BindFailed,
            Down::Unsupported,
            Down::HostModel(HostModel::WeakHostSend),
            Down::HostModel(HostModel::Forwarding),
            Down::HostModel(HostModel::Unreadable),
        ] {
            match d {
                Down::Missing
                | Down::Down
                | Down::NoAddress
                | Down::BindFailed
                | Down::Unsupported
                | Down::HostModel(
                    HostModel::WeakHostSend | HostModel::Forwarding | HostModel::Unreadable,
                ) => {}
            }
            assert_eq!(
                serde_json::to_value(vpn_reason(d.code())).unwrap(),
                d.code(),
                "{d:?}"
            );
        }
        assert_eq!(
            vpn_reason("something_new"),
            lodestar_api::dto::events::VpnDown::Down
        );
    }

    /// Start opens the user-data connection through `open_user_data`, so
    /// a stored `verified:yes,no` reads `yes,imported,no` before the
    /// percolator compiles it; the event is logged only when something was
    /// counted, and a second start does nothing (X-saved-verified-rewrite).
    #[test]
    fn opening_user_data_rewrites_show_unverified_searches_once() {
        use lodestar_store::{SavedSearchInput, StoreConfig};
        let dir = tempfile::tempdir().unwrap();
        let fresh = dir.path().join("fresh.db");
        let (_, logged) = open_user_data(&fresh, StoreConfig::default()).unwrap();
        assert!(!logged, "a fresh install has nothing to report");

        let db = dir.path().join("t.db");
        let mut store = Store::open(&db, StoreConfig::default()).unwrap();
        let q = "movie verified:yes,no";
        let ast = serde_json::to_string(&lodestar_search::parse(q).unwrap()).unwrap();
        let input = SavedSearchInput {
            name: "old",
            query: q,
            ast: &ast,
            sort: None,
            alert: true,
            rss: false,
            channels: 0,
            paused: false,
        };
        let id = store.create_saved_search(&input, 5, 0).unwrap();
        drop(store);

        let (store, logged) = open_user_data(&db, StoreConfig::default()).unwrap();
        assert!(logged);
        let s = store.saved_search(id).unwrap().unwrap();
        let expected = lodestar_search::parse("movie verified:yes,imported,no").unwrap();
        assert_eq!(s.query, expected.to_query());
        assert_eq!(
            serde_json::from_str::<lodestar_search::Node>(&s.ast).unwrap(),
            expected
        );
        assert_eq!(s.watermark, 5);
        drop(store);
        let (_, logged) = open_user_data(&db, StoreConfig::default()).unwrap();
        assert!(!logged, "the second start does nothing");
    }

    /// The early stop is Unix only: on Windows the Notifier's last look at
    /// the settings stays after the drain (X-win-upd-stop-wait, owner
    /// §2.13), and Windows CI runs this to keep it so.
    #[test]
    fn the_early_updates_stop_is_unix_only() {
        let (stop, _engine) = watch::channel(false);
        let early = early_updates_stop(Some(&stop));
        if cfg!(windows) {
            assert!(early.is_none(), "Windows must keep the old stop order");
        } else {
            assert!(early.is_some(), "Unix sends the updates stop early");
        }
        assert!(early_updates_stop(None).is_none());
    }

    /// The shutdown signal reaches the updates engine while serving is
    /// still draining (X-upd-stop-early): a request held open keeps the
    /// drain going, and the engine's stop is already sent. Before, it was
    /// sent only by `Handles::shutdown`, after the drain.
    #[tokio::test]
    async fn the_updates_stop_is_sent_before_serving_drains() {
        const DEADLINE: Duration = Duration::from_secs(20);
        let (fire, fired) = tokio::sync::oneshot::channel::<()>();
        let (updates_stop, mut engine) = watch::channel(false);
        let (stopping_tx, stopping) = watch::channel(false);
        let signal = on_shutdown(
            async move {
                let _ = fired.await;
            },
            Some(updates_stop),
            move || {
                let _ = stopping_tx.send(true);
            },
        );
        // Serving: ends on the signal, then drains until the held request
        // is let go, as axum's graceful shutdown does.
        let (let_go, held) = tokio::sync::oneshot::channel::<()>();
        let drained = Arc::new(AtomicBool::new(false));
        let d = drained.clone();
        let serve = async move {
            signal.await;
            let _ = held.await;
            d.store(true, Ordering::SeqCst);
        };
        let serving = tokio::spawn(bounded(serve, stopping, || DEADLINE * 2));
        fire.send(()).unwrap();
        // The engine hears the stop while the drain is still held open.
        tokio::time::timeout(DEADLINE, engine.wait_for(|stopped| *stopped))
            .await
            .expect("the engine heard the stop before the drain ended")
            .unwrap();
        assert!(
            !drained.load(Ordering::SeqCst),
            "the drain had already ended"
        );
        let_go.send(()).unwrap();
        let served = tokio::time::timeout(DEADLINE, serving)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(served, Some(()));
        assert!(drained.load(Ordering::SeqCst));
    }

    /// No wait (Unix): a task not yet polled is aborted before it is, as
    /// the stop did before the wait existed.
    #[tokio::test]
    async fn with_no_wait_an_unpolled_task_is_never_polled() {
        let ran = Arc::new(AtomicBool::new(false));
        let r = ran.clone();
        let (stop, _stopped) = watch::channel(false);
        let task = tokio::spawn(async move { r.store(true, Ordering::SeqCst) });
        stop_updates(stop, task, Duration::ZERO).await;
        assert!(!ran.load(Ordering::SeqCst));
    }

    /// A task that ignores the stop (a check mid-download) is aborted once
    /// the wait is over, so the stop never hangs on it.
    #[tokio::test]
    async fn a_task_that_ignores_the_stop_is_aborted_after_the_wait() {
        let (stop, _stopped) = watch::channel(false);
        let task = tokio::spawn(std::future::pending::<()>());
        let stopped = tokio::time::timeout(
            Duration::from_secs(20),
            stop_updates(stop, task, Duration::from_millis(50)),
        )
        .await;
        assert!(stopped.is_ok(), "the stop hung on a task that ignores it");
    }

    /// A task that ends on the stop is waited for, not aborted: its last
    /// work finishes.
    #[tokio::test]
    async fn a_task_that_ends_on_the_stop_finishes_its_last_work() {
        let done = Arc::new(AtomicBool::new(false));
        let d = done.clone();
        let (stop, mut stopped) = watch::channel(false);
        let task = tokio::spawn(async move {
            let _ = stopped.changed().await;
            tokio::task::yield_now().await;
            d.store(true, Ordering::SeqCst);
        });
        stop_updates(stop, task, Duration::from_secs(20)).await;
        assert!(done.load(Ordering::SeqCst));
    }
}

/// A stop whose saves fail is recorded as unclean (X-stop-clean-on-save-fail):
/// the end of [`Handles::shutdown`] over a real pipeline's stop, and the
/// start's repair check ([`insights::repair_after_unclean_stop`]) after it.
#[cfg(test)]
mod stop_tests {
    use lodestar_metainfo::InfoHash;
    use lodestar_peer_wire::{FailureKind, Fetched};
    use lodestar_pipeline::{PipelineConfig, event};
    use lodestar_sources::{BoxFuture, Fetcher};
    use lodestar_store::{Event, StoreConfig, WriteBatch};

    use super::*;

    /// No peer ever answers: nothing is fetched.
    struct NoFetch;

    impl Fetcher for NoFetch {
        fn fetch(
            &self,
            _peer: SocketAddr,
            _key: InfoHash,
        ) -> BoxFuture<'static, Result<Fetched, FailureKind>> {
            Box::pin(async { Err(FailureKind::Unreachable) })
        }
    }

    /// Starts a pipeline over the store at `db` (which records a start) and
    /// stops it as `Handles::shutdown` does: the pipeline, then the same
    /// tail ([`stop_after_pipeline`]), with the hot columns saved in
    /// `hot_dir`. The insights recorder and the percolator are stand-ins
    /// that check, as they stop, that the stop event isn't written yet;
    /// there is no indexer.
    async fn run_and_stop(db: &Path, hot_dir: std::path::PathBuf) -> Stop {
        let store = Store::open(db, StoreConfig::default()).unwrap();
        let pipeline =
            Pipeline::start_with(PipelineConfig::default(), store, vec![], Arc::new(NoFetch))
                .await
                .unwrap();
        let stopped = pipeline.stop().await.unwrap();
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let tail = StopTail {
            hot: Arc::new(HotColumns::new()),
            hot_dir,
            search: None,
            insights: Some(notes_the_newest_event(db, &seen)),
            percolator: Some(notes_the_newest_event(db, &seen)),
        };
        let stop = stop_after_pipeline(stopped, tail).await.unwrap();
        // Both stopped before the stop event was written.
        let start = Some(event::START);
        assert_eq!(*seen.lock().unwrap(), [start, start]);
        stop
    }

    /// A plugin that ignores its stop, with its saves at the stop landed.
    struct IgnoresStop(lodestar_sources::Manifest);

    impl lodestar_sources::SourcePlugin for IgnoresStop {
        fn manifest(&self) -> &lodestar_sources::Manifest {
            &self.0
        }

        fn run(
            &self,
            _ctx: lodestar_sources::SourceCtx,
        ) -> BoxFuture<'_, Result<(), lodestar_sources::PluginError>> {
            Box::pin(std::future::pending())
        }
    }

    /// PLAT-04: a short stop waits [`SHORT_PLUGIN_WAIT`] for a plugin that
    /// ignores its stop, not the configured 15 s, and is still clean once
    /// its saves have landed.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_short_stop_cuts_a_hanging_plugins_wait() {
        use lodestar_sources::{Consent, Kind, Manifest, Network, Priority, Risk};
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("t.db"), StoreConfig::default()).unwrap();
        let plugin = IgnoresStop(Manifest {
            id: "hangs",
            name: "hangs",
            version: "1",
            kinds: &[Kind::Discovery],
            networks: &[Network::Bt],
            endpoints: &[],
            risk: Risk::High,
            consent: Consent::None,
            default_priority: Priority::Low,
            enabled_by_default: true,
            always_adult: false,
            finds_private: false,
        });
        let config = PipelineConfig::default();
        assert_eq!(config.plugin_stop_timeout, Duration::from_secs(15));
        let pipeline =
            Pipeline::start_with(config, store, vec![Arc::new(plugin)], Arc::new(NoFetch))
                .await
                .unwrap();
        let running = || pipeline.sources().iter().all(|s| s.running);
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while !running() {
            assert!(std::time::Instant::now() < deadline, "the plugin never ran");
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let began = std::time::Instant::now();
        let stopped = stop_pipeline(pipeline, StopKind::Short).await.unwrap();
        assert!(
            began.elapsed() < Duration::from_secs(10),
            "{:?}",
            began.elapsed()
        );
        assert!(stopped.failed.is_empty(), "{:?}", stopped.failed);
    }

    /// A service that, once told to stop, notes the kind of the store's
    /// newest start/stop event in `seen`.
    fn notes_the_newest_event(
        db: &Path,
        seen: &Arc<std::sync::Mutex<Vec<Option<u32>>>>,
    ) -> (watch::Sender<bool>, JoinHandle<()>) {
        let (stop, mut stopping) = watch::channel(false);
        let (db, seen) = (db.to_path_buf(), Arc::clone(seen));
        let task = tokio::spawn(async move {
            let _ = stopping.changed().await;
            let store = Store::open_reader(&db, StoreConfig::default()).unwrap();
            let newest = store.last_event(&[event::START, event::STOP]).unwrap();
            seen.lock().unwrap().push(newest.map(|e| e.kind));
        });
        (stop, task)
    }

    fn events(db: &Path) -> Vec<u32> {
        let store = Store::open(db, StoreConfig::default()).unwrap();
        let events = store.events(i64::MIN, i64::MAX).unwrap();
        events.iter().map(|e| e.kind).collect()
    }

    /// Whether the next start runs the unclean-stop repair, as `start`
    /// asks before anything else writes.
    fn repairs(db: &Path) -> bool {
        let mut store = Store::open(db, StoreConfig::default()).unwrap();
        insights::repair_after_unclean_stop(&mut store)
            .unwrap()
            .is_some()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_clean_stop_writes_the_stop_event_last_and_skips_the_repair() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("t.db");
        let stop = run_and_stop(&db, dir.path().join("hot")).await;
        assert_eq!(stop, Stop::Clean);
        assert_eq!(events(&db).last(), Some(&event::STOP), "{:?}", events(&db));
        assert!(!repairs(&db));
        // The snapshot it saved is the one the next start loads.
        let mut store = Store::open(&db, StoreConfig::default()).unwrap();
        let (_, from_snapshot) =
            lodestar_pipeline::open_hot(&mut store, &dir.path().join("hot")).unwrap();
        assert!(from_snapshot);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_stop_whose_save_fails_is_unclean_and_the_next_start_repairs() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("t.db");
        // The snapshot's folder can't be made: its parent is a file.
        let blocker = dir.path().join("blocker");
        std::fs::write(&blocker, b"").unwrap();
        let stop = run_and_stop(&db, blocker.join("hot")).await;
        assert_eq!(
            stop,
            Stop::SavesFailed(vec![lodestar_pipeline::stop_save::HOT])
        );
        // No stop event: the Insights timeline shows no "stopped" for it.
        let kinds = events(&db);
        assert_eq!(kinds.last(), Some(&event::START), "{kinds:?}");
        assert!(!kinds.contains(&event::STOP), "{kinds:?}");
        assert!(repairs(&db));
        // The repair's start, then a clean stop: clean again.
        assert_eq!(run_and_stop(&db, dir.path().join("hot")).await, Stop::Clean);
        assert!(!repairs(&db));
    }

    /// A stop event that couldn't be written leaves the stop unclean too.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_stop_event_that_fails_to_write_leaves_the_stop_unclean() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("t.db");
        let store = Store::open(&db, StoreConfig::default()).unwrap();
        let pipeline =
            Pipeline::start_with(PipelineConfig::default(), store, vec![], Arc::new(NoFetch))
                .await
                .unwrap();
        let lodestar_pipeline::Stopped {
            store,
            failed,
            queued,
        } = pipeline.stop().await.unwrap();
        assert!(failed.is_empty(), "{failed:?}");
        // A temporary table shadows `events` without its columns, on
        // this connection only: the stop event's write fails.
        store
            .connection()
            .execute_batch("CREATE TEMP TABLE events (x INTEGER);")
            .unwrap();
        let stop = finish_stop(Some(store), failed, queued).await;
        assert_eq!(
            stop,
            Stop::SavesFailed(vec![lodestar_pipeline::stop_save::STOP_EVENT])
        );
        assert_eq!(events(&db).last(), Some(&event::START));
        assert!(repairs(&db));
    }

    fn wal_bytes(db: &Path) -> u64 {
        let wal = db.with_file_name("t.db-wal");
        std::fs::metadata(wal).map_or(0, |m| m.len())
    }

    /// X-stop-checkpoint: a clean stop leaves nothing in the WAL, also when
    /// its connection isn't the last to close.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_clean_stop_empties_the_wal_with_another_connection_open() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("t.db");
        let mut other = Store::open(&db, StoreConfig::default()).unwrap();
        // Done before the start, so its own isn't due: the stop doesn't wait
        // for that one, whose marks could land after the last checkpoint.
        assert_eq!(
            other.sweep_pairs(&|| false).unwrap(),
            lodestar_store::pair_use::PairSweep::Done(0)
        );
        assert_eq!(run_and_stop(&db, dir.path().join("hot")).await, Stop::Clean);
        assert_eq!(wal_bytes(&db), 0);
        let newest = other.last_event(&[event::START, event::STOP]).unwrap();
        assert_eq!(newest.map(|e| e.kind), Some(event::STOP));
    }

    /// A reader that keeps the WAL from being emptied costs the stop
    /// [`LAST_CHECKPOINT_WAIT`], not the connection's busy timeout, and the
    /// stop is still clean. That timeout is 30 s here, not the store's 5, so
    /// a slow machine's stop can't be taken for one without the limit.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_reader_on_the_wal_holds_a_stop_for_its_limit_only() {
        crate::test_log::install();
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("t.db");
        let store = Store::open(&db, StoreConfig::default()).unwrap();
        let pipeline =
            Pipeline::start_with(PipelineConfig::default(), store, vec![], Arc::new(NoFetch))
                .await
                .unwrap();
        let stopped = pipeline.stop().await.unwrap();
        assert!(stopped.failed.is_empty(), "{:?}", stopped.failed);
        // Reading since before the stop event, until after the stop.
        let reader = Store::open_reader(&db, StoreConfig::default()).unwrap();
        reader
            .connection()
            .execute_batch("BEGIN; SELECT count(*) FROM events;")
            .unwrap();
        let store = stopped.store;
        let timeout = Duration::from_secs(30);
        store.connection().busy_timeout(timeout).unwrap();
        let began = std::time::Instant::now();
        let stop = finish_stop(Some(store), stopped.failed, stopped.queued).await;
        let took = began.elapsed();
        assert_eq!(stop, Stop::Clean);
        assert!(wal_bytes(&db) > 0, "the reader held nothing");
        assert!(took >= LAST_CHECKPOINT_WAIT, "{took:?}");
        assert!(took < Duration::from_secs(10), "{took:?}");
        assert!(crate::test_log::text().lines().any(|l| {
            l.contains(r#"event="pipeline.checkpoint_failed""#) && l.contains("busy")
        }));
        drop(reader);
        assert_eq!(events(&db).last(), Some(&event::STOP));
        assert!(!repairs(&db));
    }

    /// Across an upgrade, a stop event an older build's writer wrote
    /// still reads as clean, and a start with no stop after it as
    /// unclean.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_older_builds_stop_event_reads_the_same() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("t.db");
        let write = |events: &[Event]| {
            let mut store = Store::open(&db, StoreConfig::default()).unwrap();
            store
                .write(&WriteBatch {
                    events,
                    ..WriteBatch::default()
                })
                .unwrap();
        };
        let event = |at, kind, detail: &str| Event {
            at,
            kind,
            detail: detail.into(),
        };
        // As the old writer recorded them: the stop in its final commit.
        write(&[
            event(1_000, event::START, "v0.9.0"),
            event(2_000, event::STOP, "3 keys queued"),
        ]);
        assert!(!repairs(&db), "an older build's clean stop");
        write(&[event(3_000, event::START, "v0.9.0")]);
        assert!(repairs(&db), "an older build's crash");
        // This build's clean stop over that store.
        assert_eq!(run_and_stop(&db, dir.path().join("hot")).await, Stop::Clean);
        assert!(!repairs(&db));
    }

    /// A stop with failed saves logs one `app.stop_saves_failed` warning
    /// per save, by name, and isn't clean (the names are spelled so no
    /// other test logs them).
    #[test]
    fn each_failed_save_is_logged_by_name() {
        crate::test_log::install();
        let warned = |name: &str| {
            crate::test_log::text()
                .lines()
                .filter(|l| l.contains(r#"event="app.stop_saves_failed""#) && l.contains(name))
                .filter(|l| l.contains("WARN"))
                .count()
        };
        let stop = stop_outcome(vec!["zq7_save_a", "zq7_save_b"]);
        assert_eq!(stop, Stop::SavesFailed(vec!["zq7_save_a", "zq7_save_b"]));
        assert_eq!((warned("zq7_save_a"), warned("zq7_save_b")), (1, 1));
        assert_eq!(stop_outcome(Vec::new()), Stop::Clean);
    }
}

/// PLAT-01: a start that fails part-way stops what it started. A taken
/// HTTP port fails before anything runs; a failure after the pipeline
/// started stops it as a stop does; one before it saves the hot snapshot
/// again. Each reads the store afterwards as the next start would.
#[cfg(test)]
mod start_failure_tests {
    use super::*;
    use lodestar_pipeline::event::{START, STOP};

    /// Lodestar's config over `data`, the DHT off and the API on any port.
    fn config(data: &Path) -> Config {
        let mut config = Config {
            data_dir: data.to_path_buf(),
            ..Config::default()
        };
        config.http.bind = SocketAddr::from(([127, 0, 0, 1], 0));
        config.dht.enabled = false;
        config
    }

    /// The hot snapshot a clean stop leaves: saved, its stamp recorded.
    fn save_a_snapshot(config: &Config) {
        std::fs::create_dir_all(&config.data_dir).unwrap();
        let mut store = Store::open(config.db_path(), config.store_config()).unwrap();
        let hot_dir = config.data_dir.join("hot");
        lodestar_pipeline::save_hot(&mut store, &HotColumns::new(), &hot_dir).unwrap();
    }

    /// Whether this process's start is marked done (`Restart::listening`):
    /// a failure after the bind must leave it unmarked, so a relaunch that
    /// fails still holds its window (`hold_if_relaunch_failed`). Global, so
    /// it holds only while no test in this binary starts successfully.
    fn marked_listening() -> bool {
        system::Restart::global().has_listened()
    }

    /// What the next start finds: the newest start or stop event's kind,
    /// and whether the hot columns load from the snapshot.
    fn next_start_finds(config: &Config) -> (Option<u32>, bool) {
        let mut store = Store::open(config.db_path(), config.store_config()).unwrap();
        let last = store.last_event(&[START, STOP]).unwrap().map(|e| e.kind);
        let hot_dir = config.data_dir.join("hot");
        let (_, from_snapshot) = lodestar_pipeline::open_hot(&mut store, &hot_dir).unwrap();
        (last, from_snapshot)
    }

    /// The review's case: the HTTP port is taken (a second copy, a
    /// mistyped `http.bind`). The start fails with the bind's error before
    /// the hot columns open or the pipeline starts: no start event, and
    /// the snapshot's stamp is untouched. Before, the pipeline had started
    /// and was dropped, its start event left with no stop.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_taken_http_port_fails_the_start_before_anything_runs() {
        let dir = tempfile::tempdir().unwrap();
        let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = taken.local_addr().unwrap();
        let mut config = config(&dir.path().join("data"));
        config.http.bind = addr;
        save_a_snapshot(&config);
        let Err(e) = Services::start(&config).await else {
            panic!("the port is taken");
        };
        let text = e.to_string();
        assert!(text.starts_with(&format!("binding {addr}: ")), "{text}");
        assert_eq!(next_start_finds(&config), (None, true));
        // The start installed the folder's pair key before any store
        // opened (X-pair-keys): another key for the folder is refused.
        assert!(
            lodestar_store::pair_key::install(
                &config.data_dir,
                lodestar_store::pair_key::PairKey::development()
            )
            .is_err(),
            "serve's start installs the data folder's pair key"
        );
    }

    /// The cluster port is taken with workers allowed: `Cluster::start`
    /// fails after the pipeline started. The pipeline stops as at a stop:
    /// the hot snapshot is saved and the stop event written last, so the
    /// next start loads the snapshot and runs no repair.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_failure_after_the_pipeline_started_stops_it_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut config = config(&dir.path().join("data"));
        config.cluster.enabled = true;
        config.cluster.listen = taken.local_addr().unwrap();
        let Err(e) = Services::start(&config).await else {
            panic!("the cluster port is taken");
        };
        let bind = format!("binding cluster.listen {}: ", config.cluster.listen);
        assert!(e.to_string().contains(&bind), "{e}");
        assert_eq!(next_start_finds(&config), (Some(STOP), true));
        assert!(!marked_listening(), "a failure after the bind is at start");
    }

    /// `auth.json` can't be read: the start fails after the hot columns
    /// opened (which cleared the snapshot's stamp) and before the pipeline
    /// ran. The snapshot is saved again, so the next start loads it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_failure_before_the_pipeline_saves_the_hot_snapshot_again() {
        let dir = tempfile::tempdir().unwrap();
        let config = config(&dir.path().join("data"));
        save_a_snapshot(&config);
        std::fs::write(config.data_dir.join("auth.json"), "not json").unwrap();
        let Err(e) = Services::start(&config).await else {
            panic!("auth.json is unreadable");
        };
        assert!(e.to_string().starts_with("loading auth: "), "{e}");
        assert_eq!(next_start_finds(&config), (None, true));
        assert!(!marked_listening(), "a failure after the bind is at start");
    }

    /// IMP-03: an import job whose process died, left reading, is recorded
    /// as interrupted when the server opens the store, so `resume` has to
    /// revalidate it. A paused job stays paused. The store is opened, and
    /// the jobs marked, before the HTTP bind, so a start that fails there
    /// has done it too.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_start_records_an_import_that_died_as_interrupted() {
        use lodestar_store::import::{Control, NewImportJob, Phase, Reason};
        let dir = tempfile::tempdir().unwrap();
        let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut config = config(&dir.path().join("data"));
        config.http.bind = taken.local_addr().unwrap();
        std::fs::create_dir_all(&config.data_dir).unwrap();
        let (killed, paused) = {
            let mut store = Store::open(config.db_path(), config.store_config()).unwrap();
            let mut job = |dataset: &[u8], to: &[Phase]| {
                let mut j = store
                    .create_import_job(&NewImportJob {
                        adapter: "magnetico",
                        adapter_ver: 1,
                        dataset,
                        schema_sig: b"sig",
                        options: b"",
                        credential: None,
                        at: 1,
                    })
                    .unwrap();
                for &p in to {
                    j = store.set_import_phase(j.id, j.revision, p, 1).unwrap();
                }
                j
            };
            let killed = job(b"ds-1", &[Phase::Ready, Phase::Reading]);
            let paused = job(b"ds-2", &[Phase::Ready, Phase::Reading]);
            store
                .pause_import_job(paused.id, paused.revision, 1)
                .unwrap();
            (killed.id, paused.id)
        };
        assert!(Services::start(&config).await.is_err(), "the port is taken");
        let store = Store::open(config.db_path(), config.store_config()).unwrap();
        let j = store.import_job(killed).unwrap().unwrap();
        assert_eq!(
            (j.control, j.reason, j.phase),
            (Control::Blocked, Some(Reason::Interrupted), Phase::Reading)
        );
        let p = store.import_job(paused).unwrap().unwrap();
        assert_eq!((p.control, p.reason), (Control::Paused, None));
    }
}

#[cfg(test)]
mod notify_stop_tests {
    use super::*;

    /// X-notify-dispatch: a short stop never waits on the dispatcher (a
    /// send under way stays pending), and a full one doesn't wait on a
    /// task already ended.
    #[tokio::test]
    async fn a_short_stop_never_waits_on_a_send() {
        let hung = tokio::spawn(std::future::pending::<()>());
        tokio::time::timeout(Duration::from_secs(10), stop_notify(hung, StopKind::Short))
            .await
            .expect("no wait");
        let done = tokio::spawn(async {});
        let begun = std::time::Instant::now();
        stop_notify(done, StopKind::Full).await;
        assert!(begun.elapsed() < NOTIFY_STOP_WAIT, "ended at once");
    }
}
