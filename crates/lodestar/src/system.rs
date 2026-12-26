//! `/system` for the running server (architecture §10.10.6, §10.10.9,
//! §10.10.13): [`System`] implements `lodestar_api::system::SystemApi`
//! over the registry, the pipeline, the index and the data directory.
//!
//! - [`info`]: the build, the host, the deployment and the data
//!   directory's sizes (cached for a minute).
//! - [`restart`]: the request flag `main.rs` races with the stop signals,
//!   and the re-exec.
//! - [`address`]: the HTTP address's keep-or-revert timer.

pub mod address;
pub mod info;
pub mod restart;

use std::sync::{Arc, Mutex};

use lodestar_api::companions::CompanionsApi;
use lodestar_api::dto::events::{RebuildEvent, RebuildPhase};
use lodestar_api::dto::ops::InterfaceState;
use lodestar_api::ops::{BoxFuture, OpsApi};
use lodestar_api::settings::{SettingSource, SettingsApi};
use lodestar_api::system::{
    AddressOutcome, ChangedSetting, Connection, ConnectionKind, ConnectionState, DataFormats,
    DataInfo, Diagnostics, RestartInfo, SystemApi, SystemError, SystemInfo,
};
use lodestar_search::{IndexVersion, RebuildProgress, SearchHandle};
use lodestar_sources_plugins::arr;
use lodestar_store::Store;

use lodestar_api::dto::workers::WorkerList;
use lodestar_api::events::EventHub;
use lodestar_api::workers::WorkersApi;
use lodestar_companions::manager::Snapshot;
use tokio::sync::watch;

use crate::config::Config;
use crate::settings::Registry;
use crate::settings::crawler::Crawler;
use crate::settings::integrations::Integrations;
use crate::settings::notifications::Notifications;

pub use address::Address;
pub use restart::Restart;

/// The running server, as `/system` reports it.
pub struct System {
    pub settings: Arc<dyn SettingsApi>,
    /// The pipeline's sources; `None` when none runs (tests).
    pub ops: Option<Arc<dyn OpsApi>>,
    /// The registry's crawler section: whether the crawler is paused.
    pub crawler: watch::Receiver<Crawler>,
    pub data_dir: std::path::PathBuf,
    /// A read-only connection: the schema version and the subscriptions.
    pub reader: Arc<Mutex<Store>>,
    pub search: Option<SearchHandle>,
    pub address: Arc<Address>,
    pub restart: Arc<Restart>,
    pub sizes: Arc<info::Sizes>,
    /// Whether the DHT runs in this process.
    pub dht: bool,
    /// How many trackers this process asks; 0 with lookups off.
    pub trackers: u64,
    /// The update engine's row: whether updates are on and the last
    /// completed check; `None` without an engine.
    pub updates: Option<UpdatesRow>,
    /// The companion manager's snapshot (CMP-6's row); `None` when
    /// companions are off for this run.
    pub companions: Option<watch::Receiver<Snapshot>>,
    pub companions_api: Option<Arc<dyn CompanionsApi>>,
    /// The saved download clients and Torznab address, and the channels.
    pub integrations: watch::Receiver<Integrations>,
    pub notifications: watch::Receiver<Notifications>,
    pub workers: Arc<dyn WorkersApi>,
}

/// What `/system`'s rows read from other services.
pub struct Rows {
    pub trackers: u64,
    pub updates: Option<UpdatesRow>,
    pub companions: Option<watch::Receiver<Snapshot>>,
    pub companions_api: Option<Arc<dyn CompanionsApi>>,
    pub workers: Arc<dyn WorkersApi>,
}

/// What `/system`'s Updates row reads from the update engine.
pub type UpdatesRow = Arc<dyn Fn() -> (bool, Option<i64>) + Send + Sync>;

impl std::fmt::Debug for System {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("System").finish_non_exhaustive()
    }
}

/// What the reader gives: the store's schema version and the enabled
/// subscriptions with their last check.
fn from_store(store: &Store) -> (Option<i64>, Option<(u64, Option<u64>)>) {
    let schema = store
        .connection()
        .query_row("SELECT max(version) FROM schema_migrations", [], |r| {
            r.get::<_, Option<i64>>(0)
        })
        .ok()
        .flatten();
    let subscriptions = store.subscriptions().ok().map(|subs| {
        let enabled: Vec<_> = subs.iter().filter(|s| s.enabled).collect();
        let last = enabled
            .iter()
            .filter_map(|s| s.checked_at)
            .max()
            .map(|t| t.max(0) as u64);
        (enabled.len() as u64, last)
    });
    (schema, subscriptions)
}

/// Saved settings waiting for a restart, and every field not at its
/// default with its source: names only, never values.
fn settings_state(settings: &dyn SettingsApi) -> (Vec<String>, Vec<ChangedSetting>) {
    let mut restart = Vec::new();
    let mut changed = Vec::new();
    for section in settings.index().sections {
        let Some(values) = settings.section(&section.section) else {
            continue;
        };
        restart.extend(
            values
                .restart_required
                .iter()
                .map(|f| format!("{}.{f}", values.section)),
        );
        for (name, field) in &values.fields {
            if field.source != SettingSource::Default {
                changed.push(ChangedSetting {
                    name: format!("{}.{name}", values.section),
                    source: field.source,
                });
            }
        }
    }
    (restart, changed)
}

fn on_off(on: bool) -> ConnectionState {
    if on {
        ConnectionState::On
    } else {
        ConnectionState::Off
    }
}

/// The state of what crawls: `paused` is the reader's own choice, so it
/// comes before waiting for the interface.
fn crawl_state(on: bool, paused: bool, waiting: bool) -> ConnectionState {
    match (on, paused, waiting) {
        (false, ..) => ConnectionState::Off,
        (_, true, _) => ConnectionState::Paused,
        (.., true) => ConnectionState::Waiting,
        _ => ConnectionState::On,
    }
}

/// The Companions row: how many Lodestar installed, and how many you added
/// yourself, which it talks to as well. `off` with neither, and when
/// companions are off for this run.
fn companions_row(snapshot: Option<&watch::Receiver<Snapshot>>, added: Option<u64>) -> Connection {
    let installed = snapshot.map(|rx| {
        rx.borrow()
            .companions
            .iter()
            .filter(|c| c.version.is_some())
            .count() as u64
    });
    Connection {
        added,
        count: installed,
        kind: ConnectionKind::Companions,
        last_checked_at: None,
        settings: "companions".to_string(),
        state: Some(on_off(installed.unwrap_or(0) + added.unwrap_or(0) > 0)),
    }
}

/// The Integrations and notifications row: how many are set up, counting
/// what Lodestar has an address for and would connect to. A send, a test
/// or a notification opens the connection, never this.
fn integrations_row(integrations: &Integrations, notifications: &Notifications) -> Connection {
    use crate::settings::notifications::Channel::{Discord, Email, Ntfy, Webhook};
    let channels = [Ntfy, Discord, Email, Webhook]
        .into_iter()
        // As delivery builds it: a channel it can't send on isn't counted.
        .filter(|c| matches!(notifications.build_sender(*c), Ok(Some(_))))
        .count();
    let set_up =
        integrations.clients.len() + usize::from(!integrations.torznab_url.is_empty()) + channels;
    Connection {
        added: None,
        count: Some(set_up as u64),
        kind: ConnectionKind::Integrations,
        last_checked_at: None,
        settings: "integrations".to_string(),
        state: Some(on_off(set_up > 0)),
    }
}

/// The Workers row: `on` while the cluster port serves, with how many
/// workers have joined. `None` when that couldn't be read.
pub fn workers_row(list: Option<&WorkerList>) -> Connection {
    Connection {
        added: None,
        count: list.map(|l| l.workers.len() as u64),
        kind: ConnectionKind::Workers,
        last_checked_at: None,
        settings: "workers".to_string(),
        state: list.map(|l| on_off(l.allowed)),
    }
}

impl System {
    fn connections(
        &self,
        sources: Option<u64>,
        workers: Option<&WorkerList>,
        added: Option<u64>,
        subscriptions: Option<(u64, Option<u64>)>,
    ) -> Vec<Connection> {
        let row = |kind, settings: &str, state, count, last_checked_at| Connection {
            added: None,
            count,
            kind,
            last_checked_at,
            settings: settings.to_string(),
            state,
        };
        let paused = self.crawler.borrow().paused;
        // The crawl's interface is down: its sockets are bound to it.
        let waiting = self
            .ops
            .as_ref()
            .and_then(|o| o.crawler_interface())
            .is_some_and(|i| i.state == InterfaceState::Down);
        vec![
            row(
                ConnectionKind::Dht,
                "network",
                Some(crawl_state(self.dht, paused, waiting)),
                None,
                None,
            ),
            row(
                ConnectionKind::Trackers,
                "trackers",
                // Pausing the crawler doesn't stop these.
                Some(crawl_state(self.trackers > 0, false, waiting)),
                Some(self.trackers),
                None,
            ),
            row(
                ConnectionKind::Sources,
                "sources",
                sources.map(|n| on_off(n > 0)),
                sources,
                None,
            ),
            row(
                ConnectionKind::BlocklistSubscriptions,
                "filters",
                subscriptions.map(|(n, _)| on_off(n > 0)),
                subscriptions.map(|(n, _)| n),
                subscriptions.and_then(|(_, at)| at),
            ),
            integrations_row(&self.integrations.borrow(), &self.notifications.borrow()),
            {
                let updates = self.updates.as_ref().map(|f| f());
                row(
                    ConnectionKind::Updates,
                    "updates",
                    updates.map(|(on, _)| on_off(on)),
                    None,
                    updates.and_then(|(_, at)| at).map(|t| t.max(0) as u64),
                )
            },
            companions_row(self.companions.as_ref(), added),
            workers_row(workers),
        ]
    }
}

impl System {
    /// Builds `/system` for `Services::start`, once the listener is bound
    /// and the hub exists, and starts the address timer.
    pub fn start(
        config: &Config,
        bound: address::Bound,
        api: &lodestar_api::ApiState,
        settings: &Arc<Registry>,
        control: Arc<Mutex<Store>>,
        events: &Arc<EventHub>,
        rows: Rows,
    ) -> Arc<dyn SystemApi> {
        let Rows {
            trackers,
            updates,
            companions,
            companions_api,
            workers,
        } = rows;
        let restart = Restart::global().clone();
        let address = Arc::new(Address::new(
            bound,
            config,
            control,
            settings.clone(),
            Some(events.clone()),
            restart.clone(),
            Arc::new(address::SystemClock),
        ));
        address.start(settings.subscribe());
        Arc::new(System {
            settings: settings.clone(),
            ops: api.ops.clone(),
            crawler: settings.subscribe(),
            data_dir: config.data_dir.clone(),
            reader: api.reader.clone(),
            search: api.index.clone(),
            address,
            restart,
            sizes: Arc::new(info::Sizes::new(config.data_dir.clone())),
            dht: config.dht.enabled,
            trackers,
            updates,
            companions,
            companions_api,
            integrations: settings.subscribe(),
            notifications: settings.subscribe(),
            workers,
        })
    }
}

impl SystemApi for System {
    fn info(&self) -> BoxFuture<'_, SystemInfo> {
        Box::pin(async move {
            let (sizes, reader, settings) = (
                self.sizes.clone(),
                self.reader.clone(),
                self.settings.clone(),
            );
            let blocking = tokio::task::spawn_blocking(move || {
                let data = sizes.get();
                let (schema, subscriptions) = from_store(&reader.lock().expect("reader lock"));
                let (restart_required, changed) = settings_state(settings.as_ref());
                (data, schema, subscriptions, restart_required, changed)
            })
            .await;
            let (data, schema, subscriptions, restart_required, changed) = match blocking {
                Ok(parts) => parts,
                // Only a panic gets here: unknown, rather than no answer.
                Err(_) => (
                    DataInfo {
                        cold_bytes: None,
                        database_bytes: None,
                        dir: self.data_dir.display().to_string(),
                        filesystem_warning: None,
                        free_bytes: None,
                        index_bytes: None,
                        logs_bytes: None,
                    },
                    None,
                    None,
                    Vec::new(),
                    Vec::new(),
                ),
            };
            // What connects out now: not the DHT, which has its own row, nor
            // Sonarr's and Radarr's webhooks, which only receive.
            let sources = match &self.ops {
                Some(ops) => ops.sources().await.ok(),
                None => None,
            };
            let sources = sources.map(|all| {
                all.iter()
                    .filter(|s| s.plugin != "dht" && s.plugin != arr::ID && s.health.running)
                    .count() as u64
            });
            let workers = self.workers.list().await.ok();
            let added = match &self.companions_api {
                Some(api) => api
                    .list()
                    .await
                    .ok()
                    .map(|all| all.iter().filter(|c| c.added.is_some()).count() as u64),
                None => Some(0),
            };
            // Off the runtime: a revert holds the address lock across a save.
            let address = self.address.clone();
            let address_change = tokio::task::spawn_blocking(move || address.change())
                .await
                .ok()
                .flatten();
            let started_at = self.restart.started_at();
            SystemInfo {
                address_change,
                build: info::build(),
                channel: info::channel(),
                connections: self.connections(sources, workers.as_ref(), added, subscriptions),
                data,
                data_formats: DataFormats {
                    index: IndexVersion::CURRENT.dir_name(),
                    rebuild: self
                        .search
                        .as_ref()
                        .and_then(SearchHandle::progress)
                        .map(|p| rebuild_event(&p)),
                    store_schema: schema,
                },
                deployment: info::deployment_here(),
                diagnostics: Diagnostics {
                    changed,
                    logging: None,
                    recent_errors: None,
                },
                fixture: crate::fixture::active(),
                host: info::host(),
                repository: env!("CARGO_PKG_REPOSITORY").to_string(),
                restart: self.restart.info(),
                restart_required,
                started_at,
                uptime_s: (crate::unix_now().max(0) as u64).saturating_sub(started_at),
                // The whole version, which About and the report text show.
                version: env!("LODESTAR_BUILD_VERSION").to_string(),
            }
        })
    }

    fn restart_info(&self) -> RestartInfo {
        self.restart.info()
    }

    fn prepare_restart(&self) -> Result<(), SystemError> {
        // Logged as `app.restart_failed` with the error kind; the answer
        // carries no detail.
        self.restart
            .prepare()
            .map_err(|_| SystemError::RestartFailed)
    }

    fn restart(&self) {
        self.restart.request();
    }

    fn keep_address(&self) -> BoxFuture<'_, Result<AddressOutcome, SystemError>> {
        let address = self.address.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || address.keep())
                .await
                .map_err(|e| SystemError::Internal(e.to_string()))?
        })
    }

    fn revert_address(&self) -> BoxFuture<'_, Result<AddressOutcome, SystemError>> {
        let address = self.address.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || address.revert())
                .await
                .map_err(|e| SystemError::Internal(e.to_string()))?
        })
    }
}

/// The rebuild's progress as the `rebuild` event carries it.
fn rebuild_event(p: &RebuildProgress) -> RebuildEvent {
    use lodestar_search::RebuildPhase as P;
    RebuildEvent {
        done: p.done,
        error: p.error.clone(),
        from: p.from.to_string(),
        phase: match p.phase {
            P::Building => RebuildPhase::Building,
            P::Finishing => RebuildPhase::Finishing,
            P::Swapping => RebuildPhase::Swapping,
            P::Failed => RebuildPhase::Failed,
        },
        to: p.to.to_string(),
        total: p.total,
        unavailable: p.unavailable.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lodestar_companions::manager::{Health, Present};
    use lodestar_companions::{CompanionId, Version};

    #[test]
    fn the_companions_row_counts_what_lodestar_installed() {
        let off = companions_row(None, Some(0));
        assert_eq!(
            (off.kind, off.state, off.count, off.settings.as_str()),
            (
                ConnectionKind::Companions,
                Some(ConnectionState::Off),
                None,
                "companions"
            )
        );
        let (tx, rx) = watch::channel(Snapshot::default());
        let none = companions_row(Some(&rx), Some(0));
        assert_eq!(
            (none.state, none.count),
            (Some(ConnectionState::Off), Some(0))
        );
        let present = |id: &str, v: Option<&str>| Present {
            id: CompanionId::parse(id).unwrap(),
            version: v.map(|v| Version::parse(v).unwrap()),
            health: Health::Unknown,
        };
        tx.send_modify(|s| {
            s.companions = vec![
                present("qbittorrent", Some("5.1.2")),
                present("prowlarr", None),
            ]
        });
        let one = companions_row(Some(&rx), Some(0));
        assert_eq!((one.state, one.count), (Some(ConnectionState::On), Some(1)));
        assert_eq!(one.last_checked_at, None);
        // One you run yourself is talked to too.
        tx.send_modify(|s| s.companions.clear());
        let own = companions_row(Some(&rx), Some(1));
        assert_eq!(
            (own.state, own.count, own.added),
            (Some(ConnectionState::On), Some(0), Some(1))
        );
    }

    #[test]
    fn what_crawls_is_on_paused_or_waiting() {
        use ConnectionState::{Off, On, Paused, Waiting};
        assert_eq!(crawl_state(false, true, true), Off);
        assert_eq!(crawl_state(true, true, true), Paused);
        assert_eq!(crawl_state(true, false, true), Waiting);
        assert_eq!(crawl_state(true, false, false), On);
    }

    #[test]
    fn the_integrations_row_counts_what_can_be_connected_to() {
        use crate::settings::SecretText;
        let row = |i: &Integrations, n: &Notifications| {
            let r = integrations_row(i, n);
            assert_eq!(r.settings, "integrations");
            (r.state, r.count)
        };
        let (mut i, mut n) = (Integrations::default(), Notifications::default());
        assert_eq!(row(&i, &n), (Some(ConnectionState::Off), Some(0)));
        // A server name with nobody to write to sends nothing.
        n.email_host = "smtp.example.com".into();
        assert_eq!(row(&i, &n), (Some(ConnectionState::Off), Some(0)));
        n.ntfy_url = SecretText("https://ntfy.sh/a-topic".into());
        assert_eq!(row(&i, &n), (Some(ConnectionState::On), Some(1)));
        i.torznab_url = "https://prowlarr.example/1/api".into();
        i.clients = vec![
            serde_json::from_value(serde_json::json!({
                "id": "home", "name": "Home", "kind": "qbittorrent",
                "url": "http://192.168.1.5:8080/"
            }))
            .unwrap(),
        ];
        assert_eq!(row(&i, &n), (Some(ConnectionState::On), Some(3)));
    }

    #[test]
    fn the_workers_row_is_on_while_the_port_serves() {
        let row = |l: Option<&WorkerList>| {
            let r = workers_row(l);
            assert_eq!(r.settings, "workers");
            (r.state, r.count)
        };
        // One that has joined: `cluster::ops`'s tests, over a real server.
        for (serving, state) in [(false, ConnectionState::Off), (true, ConnectionState::On)] {
            let list = WorkerList::new(serving, None, Vec::new());
            assert_eq!(row(Some(&list)), (Some(state), Some(0)));
        }
        assert_eq!(row(None), (None, None));
    }
}
