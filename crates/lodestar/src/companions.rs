//! The companion manager in the binary (CMP-5; plan
//! 2026-11-06-v06-companions §4.3; decisions
//! `docs/decisions/2026-11-08-CMP-5.md`):
//!
//! - [`StoreRows`]: companion credential rows in `settings`, through the
//!   store, each write one committed transaction;
//! - [`host`]: the platform, and whether Lodestar runs in a container (Q17);
//! - [`start`]: at serve, journal recovery for every companion before
//!   anything else touches them, and the snapshot channel CMP-10 reads,
//!   with whether any download client is set up.
//!
//! - [`Wiring`]: at serve, CMP-4a's supervisor in CMP-4b's sandbox
//!   ([`Supervised`]) and CMP-8b's configuration ([`Api`]), handed to the
//!   manager once it holds the companion lock; every installed companion
//!   is then started (CMP-5g-3). The CLI's manager and a container's stay
//!   [`Unwired`], which refuses every start.
//! - [`CompanionRoutes`]: each companion's route (Q18), from its
//!   `companions.<id>.egress` setting, set from the plugin that needs it
//!   when it's first started, so nothing runs on a route nobody chose.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use lodestar_api::companions::{CompanionsApi, CompanionsError, Revealed};
use lodestar_api::dto::companions::{
    Companion, CompanionAdded, CompanionEgress, CompanionEgressChanged, CompanionFailure,
    CompanionHealth, CompanionInterface, CompanionLogin, CompanionLoginChanged, CompanionRuns,
    CompanionSandbox, CompanionSeen, CompanionTemplate, EgressFrom, InstallOffer, LoginAsk,
    LoginWas, RemovalItem, RemovalItemKind, RemovalPlan, SandboxLevel, SandboxReason, TemplateKind,
    TemplateRequest, TemplateRoute, UnraidField, UnraidFile,
};
use lodestar_companions::adapter::{AdapterError, BoxFuture, Credentials, Target};
use lodestar_companions::catalogue::{Sha256, TemplateId};
use lodestar_companions::compose::{
    self, DataFolder, DataFolders, GluetunPaths, MountRole, Paths, ServiceInput, TemplateError,
};
use lodestar_companions::config_files::ReplacedLogin;
use lodestar_companions::configure::prowlarr::LoginState;
use lodestar_companions::configure::{self, InstallReceipt, Socks5Proxy};
use lodestar_companions::credentials::{self, CredentialKey, Field, SealedRow};
use lodestar_companions::detect::CompanionHttp;
use lodestar_companions::fetch::{self, Guarded};
use lodestar_companions::inputs::{ContainerName, HostPath, NetworkName, Pgid, Puid};
use lodestar_companions::log_events::INSTALL_FAILED;
use lodestar_companions::loopback::Approved;
use lodestar_companions::manager::{
    Api, ApiConfigure, DOWNLOADS_HOME, Downloader, Health, Host, InstallToken, Launch, Manager,
    ManagerError, Outcome, Parts, Prelaunch, Refusal, Routes, RowError, Rows, Run, STORE_FAILED,
    Snapshot, Supervised, Undone, field_of, fields_of, monitored,
};
use lodestar_companions::supervise::bind::Bindings;
use lodestar_companions::supervise::egress::Follows;
use lodestar_companions::supervise::limits::{Level, Sandboxed};
use lodestar_companions::supervise::limits::{LimitsError, check_downloads};
use lodestar_companions::supervise::logs::Redactor;
use lodestar_companions::supervise::process::PORT_IN_USE;
use lodestar_companions::supervise::{Launcher, Limits, Sandbox, Status, Supervisor, Timings};
use lodestar_companions::{Catalogue, CompanionId, Entry, Version, guided, unraid};
use lodestar_integrations::net::Route;
use lodestar_integrations::secret::{SealedSecret, Secret, SecretStore};
use lodestar_pipeline::control::{EgressSetting, SavedEgress, Unreadable};
use lodestar_sources::egress::{
    DownReason, Egress, EgressFactory, Endpoints, NoCredentials, RouteKind,
};
use lodestar_store::Store;
use tokio::sync::watch;

/// A `settings` row as the store reads it: text, or the bytes of a blob.
type RawRow = (String, Result<String, Vec<u8>>);

/// Companion credential rows in the store's `settings` table.
#[derive(Debug, Clone)]
pub struct StoreRows(pub Arc<Mutex<Store>>);

impl Rows for StoreRows {
    fn put(&self, row: &SealedRow) -> Result<(), RowError> {
        let mut s = self.0.lock().map_err(|_| RowError)?;
        s.update_settings_raw(&[(&row.key, row.value.as_bytes())], &[])
            .map_err(|_| RowError)
    }

    fn get(&self, key: &str) -> Result<Option<SealedSecret>, RowError> {
        let s = self.0.lock().map_err(|_| RowError)?;
        let rows = s.settings_with_prefix_raw(key).map_err(|_| RowError)?;
        match rows.into_iter().find(|(k, _)| k == key) {
            None => Ok(None),
            Some((_, Err(bytes))) => SealedSecret::from_bytes(bytes)
                .map(Some)
                .map_err(|_| RowError),
            Some((_, Ok(_))) => Err(RowError),
        }
    }

    fn note(&self, key: &str, value: Option<&str>) -> Result<(), RowError> {
        let mut s = self.0.lock().map_err(|_| RowError)?;
        match value {
            Some(v) => s.update_settings_text(&[(key, v)], &[]),
            None => s.update_settings_text(&[], &[key]),
        }
        .map_err(|_| RowError)
    }

    fn noted(&self, key: &str) -> Result<Option<String>, RowError> {
        let s = self.0.lock().map_err(|_| RowError)?;
        s.setting_text(key).map_err(|_| RowError)
    }

    fn forget(&self, id: &CompanionId) -> Result<(), RowError> {
        // The credentials, and the folders its template mounted (CMP-03).
        let keys: Vec<String> = Field::ALL
            .iter()
            .map(|f| CredentialKey::new(id.clone(), *f).row_key())
            .chain([
                lodestar_companions::guided::folders_key(id),
                lodestar_companions::guided::downloads_key(id),
                lodestar_companions::manager::login_key(id),
                lodestar_companions::manager::login_changed_key(id),
                lodestar_companions::manager::login_set_key(id),
            ])
            .collect();
        let keys: Vec<&str> = keys.iter().map(String::as_str).collect();
        let mut s = self.0.lock().map_err(|_| RowError)?;
        s.update_settings_raw(&[], &keys).map_err(|_| RowError)
    }
}

/// A path as you'd type it: on Windows, without the verbatim form's prefix.
fn shown_path(p: &Path) -> String {
    let p = p.display().to_string();
    p.strip_prefix(r"\\?\").map_or(p.clone(), str::to_owned)
}

/// How far a start that never got well got ([`Outcome::code`]).
const START_CODES: [&str; 4] = [
    "start_not_made",
    "start_port_taken",
    "start_ended",
    "start_no_answer",
];

/// [`Manager::not_configured`]'s code, for a companion whose own settings
/// are in `home`, as the row says it.
fn failure_of(code: &str, home: &Path) -> Option<CompanionFailure> {
    use lodestar_companions::configure::prowlarr;
    use lodestar_companions::manager::{KEY_MISSING, SETTINGS_DAMAGED};
    let file = || Some(shown_path(&home.join("config.xml")));
    let (code, file, setting) = match code {
        prowlarr::LOGIN_NOT_ASKED | KEY_MISSING | DOWNLOADS_HOME => (code, None, None),
        c if START_CODES.contains(&c) => (code, None, None),
        STORE_FAILED => ("login_not_saved", None, None),
        SETTINGS_DAMAGED => (code, file(), None),
        _ => {
            let setting = prowlarr::settings_refused(code)?;
            let file = setting.and_then(|_| file());
            (prowlarr::HOST_SETTINGS_REFUSED, file, setting)
        }
    };
    Some(CompanionFailure {
        code: code.to_owned(),
        file,
        setting: setting.map(str::to_owned),
    })
}

/// [`failure_of`], as the row shows it: one tried again while it runs says
/// nothing yet, and one stopped for any other reason says what to try.
fn failure_shown(code: &str, supervised: bool, home: &Path) -> Option<CompanionFailure> {
    let known = failure_of(code, home);
    let passing = code == STORE_FAILED || known.is_none();
    if passing && supervised {
        return None;
    }
    known.or_else(|| {
        Some(CompanionFailure {
            code: "not_confirmed".to_owned(),
            file: None,
            setting: None,
        })
    })
}

/// Whether a row shows `f`. An install whose first start failed was undone
/// (it isn't `ours`), and its row still says why until the next try. One you
/// run yourself isn't Lodestar's to explain.
fn failure_on_row(f: &CompanionFailure, ours: bool, runs: CompanionRuns) -> bool {
    ours || runs == CompanionRuns::Lodestar && START_CODES.contains(&f.code.as_str())
}

/// This platform, and whether it's a container. Stricter than the About
/// screen's detection, which lets `LODESTAR_DEPLOYMENT` say otherwise:
/// here any sign of one refuses native installs (Q17).
pub fn host() -> Host {
    let hinted =
        std::env::var("LODESTAR_DEPLOYMENT").is_ok_and(|d| matches!(d.trim(), "docker" | "unraid"));
    Host::this(hinted || in_container(|p| std::fs::read(p).ok()))
}

/// Docker's `/.dockerenv`, Podman's `/run/.containerenv`, a container
/// cgroup (v1), or `container=` in PID 1's environment (LXC,
/// systemd-nspawn, Podman). On cgroup v2 the cgroup alone says nothing.
fn in_container(read: impl Fn(&str) -> Option<Vec<u8>>) -> bool {
    let has = |p: &str| read(p).is_some();
    let cgroup = read("/proc/1/cgroup").is_some_and(|c| {
        let c = String::from_utf8_lossy(&c);
        c.contains("/docker") || c.contains("/kubepods") || c.contains("/containerd")
    });
    let env = read("/proc/1/environ")
        .is_some_and(|e| e.split(|b| *b == 0).any(|v| v.starts_with(b"container=")));
    has("/.dockerenv") || has("/run/.containerenv") || cgroup || env
}

/// Refuses every start: the CLI's manager, a container's, and serve's
/// when the supervisor couldn't be built. Stopping is a no-op: nothing
/// was started.
#[derive(Debug)]
pub struct Unwired;

impl Run for Unwired {
    fn ready(&self) -> Result<(), &'static str> {
        Err("not_wired")
    }
    fn start(&self, _: Launch) -> BoxFuture<'_, Result<(), &'static str>> {
        Box::pin(async { Err("not_wired") })
    }
    fn healthy<'a>(&'a self, _: &'a CompanionId, _: &'a Target) -> BoxFuture<'a, bool> {
        Box::pin(async { false })
    }
    fn stop<'a>(&'a self, _: &'a CompanionId) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
    fn ready_run(&self, _: &CompanionId) -> Option<u64> {
        None
    }
    fn recheck<'a>(&'a self, _: &'a CompanionId, _: &'a Target) -> BoxFuture<'a, bool> {
        Box::pin(async { false })
    }
    fn refusal(&self, _: &CompanionId) -> Option<&'static str> {
        None
    }
    fn outcome(&self, _: &CompanionId) -> Option<Outcome> {
        None
    }
    fn keep_log(&self, _: &CompanionId) {}
}

impl ApiConfigure for Unwired {
    fn configure<'a>(
        &'a self,
        _: &'a CompanionId,
        _: &'a Target,
        _: InstallReceipt,
        _: &'a dyn Credentials,
    ) -> BoxFuture<'a, Result<(), AdapterError>> {
        Box::pin(async { Err(AdapterError::Refused("not_wired")) })
    }
}

/// The manager over this data folder and store, with nothing started or
/// released ([`Unwired`]): the CLI uses [`cli_manager`]; tests hold
/// the companion lock with this. Downloads go direct, as the updater's do
/// (CMP-1's decision). Blocking (the store, the secrets file, the lock):
/// async callers use `spawn_blocking`.
#[cfg(test)]
pub fn manager(
    data: PathBuf,
    store: Arc<Mutex<Store>>,
    catalogue: &'static Catalogue,
) -> Result<Manager, OpenError> {
    manager_on(data, store, catalogue, host())
}

/// The CLI's manager: nothing is started. With `settings`, a removal takes
/// qBittorrent's managed download client out of Integrations first, as
/// serve's does (CMP-04); the CLI gives them to `remove` only.
pub fn cli_manager(
    data: PathBuf,
    store: Arc<Mutex<Store>>,
    catalogue: &'static Catalogue,
    settings: Option<Arc<crate::settings::Registry>>,
) -> Result<Manager, OpenError> {
    let api: Arc<dyn ApiConfigure> = match settings {
        Some(s) => Arc::new(Releasing(s, store.clone())),
        None => Arc::new(Unwired),
    };
    manager_with(data, store, catalogue, host(), Arc::new(Unwired), api).map(|(m, _)| m)
}

/// The CLI's companion settings: nothing is started or configured (as
/// [`Unwired`]), but a removal first takes qBittorrent's managed download
/// client out of `integrations.clients`, as serve's [`Wiring::release`]
/// does. Without it `lodestar companion remove --yes` left the entry and
/// its sealed password behind (CMP-04). A failed save refuses the
/// removal before anything is deleted.
///
/// A Prowlarr handed to the Prowlarr source (CMP-05) is refused
/// [`RELEASE_IN_APP`] while the source still has its address: taking it
/// out goes through the running server's sources, so you remove it in the
/// app, which takes the address and key out too.
pub(crate) struct Releasing(Arc<crate::settings::Registry>, Arc<Mutex<Store>>);

/// The CLI's refusal to remove a Prowlarr the Prowlarr source still uses
/// (CMP-05).
pub const RELEASE_IN_APP: &str = "release_in_app";

/// Whether the Prowlarr source still holds what Lodestar handed it: the
/// marked address and a key. A marker whose address you've changed since
/// is cleared, as the app's release does, so it can't later make your own
/// Prowlarr on that address count as Lodestar's (runner's review I5).
/// Blocking.
fn prowlarr_still_handed(store: &Mutex<Store>) -> Result<bool, ()> {
    let (config, marker) = crate::companion_wiring::source_and_marker(store)?;
    if !crate::companion_wiring::handed(config.as_deref(), marker.as_deref()) {
        if marker.is_some() {
            crate::companion_wiring::set_marker(store, None)?;
        }
        return Ok(false);
    }
    let names = store
        .lock()
        .map_err(|_| ())?
        .source_secret_names("prowlarr")
        .map_err(|_| ())?;
    if names.iter().any(|n| n == "api_key") {
        return Ok(true);
    }
    if config.is_none() {
        // It names no address and came with no key: nothing was handed.
        crate::companion_wiring::set_marker(store, None)?;
    }
    Ok(false)
}

impl ApiConfigure for Releasing {
    fn configure<'a>(
        &'a self,
        _id: &'a CompanionId,
        _target: &'a Target,
        _receipt: InstallReceipt,
        _credentials: &'a dyn Credentials,
    ) -> BoxFuture<'a, Result<(), AdapterError>> {
        Box::pin(async { Err(AdapterError::Refused("not_wired")) })
    }

    fn release<'a>(&'a self, id: &'a CompanionId) -> BoxFuture<'a, Result<(), AdapterError>> {
        Box::pin(async move {
            if id.as_str() == configure::prowlarr::ID {
                let store = self.1.clone();
                let handed = tokio::task::spawn_blocking(move || prowlarr_still_handed(&store))
                    .await
                    .map_err(|_| AdapterError::Refused(configure::SINK_REFUSED))?
                    .map_err(|()| AdapterError::Refused(configure::SINK_REFUSED))?;
                return match handed {
                    true => Err(AdapterError::Refused(RELEASE_IN_APP)),
                    false => Ok(()),
                };
            }
            if id.as_str() != configure::qbittorrent::ID {
                return Ok(());
            }
            let settings = self.0.clone();
            tokio::task::spawn_blocking(move || crate::companion_wiring::forget_client(&settings))
                .await
                .map_err(|_| AdapterError::Refused(configure::SINK_REFUSED))?
                .map_err(|_| AdapterError::Refused(configure::SINK_REFUSED))
        })
    }
}

#[cfg(test)]
fn manager_on(
    data: PathBuf,
    store: Arc<Mutex<Store>>,
    catalogue: &'static Catalogue,
    host: Host,
) -> Result<Manager, OpenError> {
    let unwired = Arc::new(Unwired);
    manager_with(data, store, catalogue, host, unwired.clone(), unwired).map(|(m, _)| m)
}

/// [`manager_on`], with the secrets file the manager seals with, for the
/// API's reveal.
fn manager_with(
    data: PathBuf,
    store: Arc<Mutex<Store>>,
    catalogue: &'static Catalogue,
    host: Host,
    run: Arc<dyn Run>,
    api: Arc<dyn ApiConfigure>,
) -> Result<(Manager, Arc<SecretStore>), OpenError> {
    let fail = |code: &'static str, message: String| OpenError { code, message };
    let secrets =
        SecretStore::open_or_create(&data).map_err(|e| fail("secrets", format!("secrets: {e}")))?;
    let client = fetch::client(&Route::Direct).map_err(|e| fail(e.code(), e.code().to_owned()))?;
    let downloader =
        Downloader::new(Guarded::new(client).map_err(|e| fail(e.code(), e.code().to_owned()))?);
    let secrets = Arc::new(secrets);
    Manager::open(Parts {
        data,
        host,
        catalogue,
        downloader,
        secrets: secrets.clone(),
        rows: Arc::new(StoreRows(store)),
        run,
        api,
    })
    .map_err(|e| match e {
        lodestar_companions::manager::ManagerError::Refused(_) => fail(
            "busy",
            "another Lodestar process is managing companions".to_owned(),
        ),
        e => fail(e.code(), e.code().to_owned()),
    })
    .map(|m| (m, secrets))
}

/// Why the manager couldn't be opened: a stable code for the log, and a
/// sentence for the CLI.
#[derive(Debug)]
pub struct OpenError {
    pub code: &'static str,
    pub message: String,
}

/// What serve keeps: the manager, the snapshot channel, and what runs
/// the companions.
#[derive(Debug)]
pub struct Companions {
    /// `/companions` (CMP-6), layered over the API.
    pub api: Arc<Service>,
    /// The installed companions, which `companion_wiring` folds into the
    /// pipeline's companion gate (CMP-5g-1).
    pub snapshot: watch::Receiver<Snapshot>,
    wiring: Arc<Wiring>,
    /// Following `integrations.clients`, and starting the installed
    /// companions: both stopped at shutdown.
    tasks: Vec<tokio::task::JoinHandle<()>>,
    /// Releasing what crashes left handed over, once the sink is wired.
    release: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// The one client every companion request goes through: the managed
    /// path's, the watch's and the guided path's. It knows the ports of
    /// the companions Lodestar runs ([`Bindings`]), so a request to one
    /// goes only to `127.0.0.1`, and one that carries anything only while
    /// the child started there is running and was found ready. `None`
    /// when it couldn't be built (logged as `companion_http`).
    pub(crate) http: Option<Arc<CompanionHttp>>,
    /// The listener you approved on each loopback port of a companion you
    /// run yourself, read by `http` (`lodestar_companions::loopback`) and
    /// written by the guided path.
    pub(crate) approved: Arc<Approved>,
    /// The companions' ports and readiness, behind the loopback gate and
    /// `http`: read by tests.
    #[cfg(test)]
    pub(crate) bindings: Arc<Bindings>,
    /// The peer check this start built, handed to `set_peer_check`.
    #[cfg(test)]
    pub(crate) peer: Arc<lodestar_companions::loopback::PeerGuard>,
}

impl Companions {
    /// Hands the sink a native install is handed over to (X-cmp-native-
    /// handover); until then an install or removal of qBittorrent is
    /// refused at its hand-over (`not_wired`).
    pub(crate) fn wire_sink(&self, sink: Arc<dyn ManagedSink>) {
        let _ = self.wiring.sink.set(sink);
        // What a crash's undone first install had handed over goes now
        // (#679's I2), under the lock the guided steps share: none can
        // write the managed entry while it's released. A guided
        // confirmation clears the marker first, so this never takes out
        // an entry you added since.
        let manager = self.api.manager.clone();
        let changing = self.api.changes();
        let task = tokio::spawn(async move {
            let _one = changing.lock_owned().await;
            manager.release_pending().await;
        });
        if let Ok(mut t) = self.release.lock() {
            *t = Some(task);
        }
    }

    /// Serve's shutdown (#619 N3): stops following the integrations and
    /// starting companions, then stops every companion, each bounded.
    pub async fn shutdown(self) {
        for t in &self.tasks {
            t.abort();
        }
        if let Some(t) = self.release.lock().ok().and_then(|mut t| t.take()) {
            t.abort();
        }
        if let Some(s) = self.wiring.supervised.get() {
            s.shutdown().await;
        }
    }
}

/// At serve: recovers what a crash interrupted, publishes the installed
/// companions, starts each one Lodestar installed, and follows whether any
/// download client is set up. A bad catalogue turns companions off for the
/// run (CMP-0); a failed recovery is logged by code and leaves that
/// companion as it is.
pub async fn start(
    data: PathBuf,
    store: Arc<Mutex<Store>>,
    integrations: watch::Receiver<crate::settings::integrations::Integrations>,
    crawl_interface: Option<String>,
) -> Option<Companions> {
    // No catalogue, no companions this run, and no gate. It can't happen:
    // the catalogue is compiled in, and its tests load it.
    let catalogue = lodestar_companions::builtin().ok()?;
    start_with(
        data,
        store,
        integrations,
        catalogue,
        host(),
        crawl_interface,
    )
    .await
}

async fn start_with(
    data: PathBuf,
    store: Arc<Mutex<Store>>,
    mut integrations: watch::Receiver<crate::settings::integrations::Integrations>,
    catalogue: &'static Catalogue,
    host: Host,
    crawl_interface: Option<String>,
) -> Option<Companions> {
    let rows = StoreRows(store.clone());
    let folder = data.clone();
    let wiring = Arc::new(Wiring::default());
    let crawl_interface = crawl_interface.filter(|n| !n.is_empty());
    let routes = Arc::new(CompanionRoutes::new(store.clone()).following(crawl_interface.clone()));
    let (run, api) = (wiring.clone(), wiring.clone());
    let bindings = Arc::new(Bindings::new());
    // Before any source or download client is built (serve starts the
    // companions first): from here, a request through any guarded client
    // to a companion's port waits for that companion to be ready.
    // `CompanionHttp`'s own loopback client applies its finer rule instead.
    // Set once per process; a later start in the same process (tests)
    // keeps the first.
    reserve_installed(&bindings, &data, catalogue, host);
    let _ = lodestar_integrations::net::set_loopback_gate(Arc::new(ReadyPorts(bindings.clone())));
    // The same approvals, read by the companions' own client and by every
    // other guarded client's connections to this machine: a connection to
    // loopback or one of the host's addresses goes ahead only when its
    // server side is trusted (`lodestar_companions::loopback::PeerGuard`).
    // Set once per process, like the gate.
    let approved = Arc::new(Approved::new());
    let peer = Arc::new(peer_guard(approved.clone(), bindings.clone()));
    let _ = lodestar_integrations::net::set_peer_check(peer.clone());
    let http = CompanionHttp::new().ok().map(|h| {
        Arc::new(
            own_peers_in_tests(h)
                .with_bindings(bindings.clone())
                .with_approved(approved.clone()),
        )
    });
    let opened =
        tokio::task::spawn_blocking(move || manager_with(data, store, catalogue, host, run, api))
            .await
            .unwrap_or_else(|_| {
                Err(OpenError {
                    code: "panicked",
                    message: String::new(),
                })
            });
    let (manager, secrets) = match opened {
        Ok((m, secrets)) => (Arc::new(m), secrets),
        Err(e) => {
            // Companions are off for this run.
            lodestar_log::log_event!(
                INSTALL_FAILED,
                companion = "all",
                version = "",
                step = "open",
                reason = e.code
            );
            return None;
        }
    };
    // Only once this process holds the companion lock: the supervisor
    // kills companions an earlier run left behind. Nothing is native in a
    // container (Q17).
    if !host.in_container {
        match supervise(&folder, routes, http.clone(), bindings.clone()).await {
            Ok((supervised, api)) => wiring.wire(supervised, api),
            Err(code) => lodestar_log::log_event!(
                INSTALL_FAILED,
                companion = "all",
                version = "",
                step = "supervise",
                reason = code
            ),
        }
    }
    let mut started = Vec::new();
    for (id, r) in manager.recover().await {
        match r {
            Ok(Some(_)) => started.push(id),
            Ok(None) => {}
            Err(e) => {
                let companion = catalogue
                    .get(id.as_str())
                    .map_or("unknown", |e| e.id.as_str());
                lodestar_log::log_event!(
                    INSTALL_FAILED,
                    companion = companion,
                    version = "",
                    step = "recover",
                    reason = e.code()
                );
            }
        }
    }
    let mut tasks = Vec::new();
    if wiring.supervised.get().is_some() {
        // One at a time, in the background: each waits for its health.
        // A failure is logged by the manager (step `start`).
        let m = manager.clone();
        tasks.push(tokio::spawn(async move {
            for id in started {
                let _ = m.start(&id).await;
            }
        }));
    }
    let m = manager.clone();
    m.set_download_clients(!integrations.borrow_and_update().clients.is_empty());
    tasks.push(tokio::spawn(async move {
        while integrations.changed().await.is_ok() {
            let any = !integrations.borrow_and_update().clients.is_empty();
            m.set_download_clients(any);
        }
    }));
    let snapshot = manager.snapshot();
    let live: Arc<dyn Live> = match wiring.supervised.get() {
        Some(s) => Arc::new(Supervision {
            manager: manager.clone(),
            supervised: s.clone(),
        }),
        None => Arc::new(Unwired),
    };
    let api = Arc::new(Service {
        manager: manager.clone(),
        catalogue,
        host,
        data: folder,
        secrets,
        rows,
        live,
        crawl_interface,
        changing: Arc::default(),
        routing: Arc::default(),
        watched: Arc::default(),
        mounted: mounted_read_only,
        #[cfg(test)]
        park: None,
    });
    Some(Companions {
        api,
        snapshot,
        wiring,
        tasks,
        release: Mutex::new(None),
        http,
        approved,
        #[cfg(test)]
        bindings,
        #[cfg(test)]
        peer,
    })
}

/// The process's peer check, over `approved` and the companions Lodestar
/// runs.
fn peer_guard(
    approved: Arc<Approved>,
    bindings: Arc<Bindings>,
) -> lodestar_companions::loopback::PeerGuard {
    let guard = lodestar_companions::loopback::PeerGuard::new(approved).with_bindings(bindings);
    // Tests' servers run in this process; where the system can't tell
    // (macOS, where no companion runs natively), they're taken as its own.
    #[cfg(all(test, not(any(target_os = "linux", windows))))]
    let guard = guard.with_read(Arc::new(own_peer));
    guard
}

/// The companions' client, reading connections' server sides as
/// [`peer_guard`] does.
fn own_peers_in_tests(http: CompanionHttp) -> CompanionHttp {
    #[cfg(all(test, not(any(target_os = "linux", windows))))]
    let http = http.with_peer(Arc::new(own_peer));
    http
}

/// A connection's server side taken as this process's own (tests, where
/// the system can't tell).
#[cfg(all(test, not(any(target_os = "linux", windows))))]
pub(crate) fn own_peer(
    _: std::net::SocketAddr,
    remote: std::net::SocketAddr,
    _: std::time::SystemTime,
) -> Option<lodestar_companions::loopback::Listening> {
    use lodestar_companions::loopback::{Account, Holder, Listening};
    let own = Account::Uid(u32::MAX - 1);
    Some(Listening {
        holders: vec![Holder {
            bound: remote.ip(),
            account: Some(own.clone()),
            program: None,
            kin: lodestar_companions::loopback::Kin::Apart,
        }],
        own,
        console: None,
    })
}

/// The process's loopback gate (X-cmp09-fix-2): a port Lodestar runs a
/// companion on is allowed only while that companion is ready; every
/// other port always.
struct ReadyPorts(Arc<Bindings>);

impl lodestar_integrations::net::LoopbackGate for ReadyPorts {
    fn allow(&self, port: u16) -> bool {
        !self.0.managed(port) || self.0.ready(port)
    }
}

/// At serve, before recovery and before any start: the port of every
/// catalogue companion with a folder here (installed, or left mid-install
/// by a crash) or a hand-over marker is a managed port from now on, not
/// ready, so neither the gate nor `CompanionHttp` treats it as a hand-run
/// companion's. Only a start that claims it and is found ready opens it; a
/// failed recovery or a start that fails first leaves it refused. A folder
/// or marker that can't be read counts as there. Nothing is native in a
/// container (Q17).
fn reserve_installed(bindings: &Bindings, data: &Path, catalogue: &Catalogue, host: Host) {
    if host.in_container {
        return;
    }
    for entry in catalogue.entries() {
        let there = !matches!(
            lodestar_companions::layout::Install::existing(data, &entry.id),
            Ok(None)
        ) || lodestar_companions::manager::handed_over(data, &entry.id);
        if let Some(p) = loopback_port(catalogue, &entry.id).filter(|_| there) {
            // Claimed and let go at once: managed, held by none, not ready.
            if bindings.claim(p) {
                bindings.release(p);
            }
        }
    }
}

/// The loopback port a catalogue companion is reached on, as the manager
/// starts it: its health check's port.
fn loopback_port(catalogue: &Catalogue, id: &CompanionId) -> Option<u16> {
    let entry = catalogue.get(id.as_str())?;
    let health = entry.health.as_ref()?;
    Some(entry.port(health.port.as_str())?.number.get())
}

/// The supervisor in its sandbox, with the guarded client, and CMP-8b's
/// configuration on each companion's route. A failure's code otherwise.
async fn supervise(
    data: &Path,
    routes: Arc<CompanionRoutes>,
    http: Option<Arc<CompanionHttp>>,
    bindings: Arc<Bindings>,
) -> Result<(Arc<Supervised>, Api), &'static str> {
    let http: Arc<dyn lodestar_companions::adapter::GuardedHttp> = http.ok_or("companion_http")?;
    let launcher = Launcher::lodestar().map_err(|e| e.code())?;
    let sandbox = Sandbox::new(Limits::default(), launcher).map_err(|e| e.code())?;
    let supervisor = Supervisor::new(data.to_path_buf(), sandbox.hook(), Timings::default())
        .await
        .map_err(|e| e.code())?;
    let api = Api {
        http: http.clone(),
        route: Arc::new({
            let routes = routes.clone();
            move |id: &CompanionId| routes.configured(id)
        }),
        // Its save path, set at every configuration (CMP-02).
        downloads: Arc::new({
            let store = routes.store.clone();
            move |id: &CompanionId| configured_downloads(&store, id)
        }),
    };
    let supervised = Supervised::new(data.to_path_buf(), supervisor, sandbox, http, routes, None)
        .with_bindings(bindings);
    Ok((Arc::new(supervised), api))
}

/// What the manager starts and configures with at serve: [`Supervised`]
/// and [`Api`], once [`supervise`] has built them; until then, or if it
/// couldn't, it refuses as [`Unwired`] does.
#[derive(Default)]
struct Wiring {
    supervised: OnceLock<Arc<Supervised>>,
    api: OnceLock<Api>,
    /// Where a companion Lodestar installed is handed over to: CMP-5g-1's
    /// `Sink`, the guided path's own, set once `companion_wiring` has
    /// built it.
    sink: OnceLock<Arc<dyn ManagedSink>>,
}

/// CMP-8b's `ConfigSink`, and taking its managed download client out
/// again (`companion_wiring::Sink`).
pub(crate) trait ManagedSink: lodestar_companions::configure::ConfigSink {
    /// Whether a [`crate::companion_wiring::MANAGED_CLIENT`] entry is
    /// saved. A read that can't be made answers yes: it fails closed.
    fn has_download_client(&self) -> BoxFuture<'_, bool>;
    /// Removes the [`crate::companion_wiring::MANAGED_CLIENT`] entry from
    /// `integrations.clients`, keeping every other one. Nothing when
    /// there's none.
    fn forget_download_client(
        &self,
    ) -> BoxFuture<'_, Result<(), lodestar_companions::configure::SinkError>>;
    /// Whether the Prowlarr source has an address Lodestar didn't hand it:
    /// your own Prowlarr (X-crfix-companions CMP-05). Refused when the
    /// source isn't registered or can't be read: it fails closed.
    fn indexer_manager_yours(
        &self,
    ) -> BoxFuture<'_, Result<bool, lodestar_companions::configure::SinkError>>;
    /// Takes the companion's key out of the Prowlarr source, only while
    /// its address is still the one Lodestar handed it (CMP-05).
    fn forget_indexer_manager(
        &self,
    ) -> BoxFuture<'_, Result<(), lodestar_companions::configure::SinkError>>;
}

/// The companions whose hand-over a native install makes (CMP-8b's sink):
/// qBittorrent to Integrations, Prowlarr to the Prowlarr source
/// (X-crfix-companions CMP-05).
pub(crate) fn hands_over_to_settings(id: &CompanionId) -> bool {
    matches!(
        id.as_str(),
        configure::qbittorrent::ID | configure::prowlarr::ID
    )
}

impl std::fmt::Debug for Wiring {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Wiring")
            .field("wired", &self.supervised.get().is_some())
            .finish_non_exhaustive()
    }
}

impl Wiring {
    fn wire(&self, supervised: Arc<Supervised>, api: Api) {
        // Configuration first: nothing starts until both are set.
        let _ = self.api.set(api);
        let _ = self.supervised.set(supervised);
    }
}

impl Run for Wiring {
    fn ready(&self) -> Result<(), &'static str> {
        match (self.supervised.get(), self.api.get()) {
            (Some(s), Some(_)) => s.ready(),
            _ => Err("not_wired"),
        }
    }
    fn start(&self, l: Launch) -> BoxFuture<'_, Result<(), &'static str>> {
        match self.supervised.get() {
            Some(s) => s.start(l),
            None => Box::pin(async { Err("not_wired") }),
        }
    }
    fn healthy<'a>(&'a self, id: &'a CompanionId, t: &'a Target) -> BoxFuture<'a, bool> {
        match self.supervised.get() {
            Some(s) => s.healthy(id, t),
            None => Box::pin(async { false }),
        }
    }
    fn stop<'a>(&'a self, id: &'a CompanionId) -> BoxFuture<'a, ()> {
        match self.supervised.get() {
            Some(s) => s.stop(id),
            None => Box::pin(async {}),
        }
    }
    fn status(&self, id: &CompanionId) -> Option<watch::Receiver<Status>> {
        self.supervised.get().and_then(|s| s.status(id))
    }
    fn ready_run(&self, id: &CompanionId) -> Option<u64> {
        self.supervised.get().and_then(|s| s.ready_run(id))
    }
    fn recheck<'a>(&'a self, id: &'a CompanionId, t: &'a Target) -> BoxFuture<'a, bool> {
        match self.supervised.get() {
            Some(s) => s.recheck(id, t),
            None => Box::pin(async { false }),
        }
    }
    fn refusal(&self, id: &CompanionId) -> Option<&'static str> {
        self.supervised.get().and_then(|s| s.refusal(id))
    }
    fn outcome(&self, id: &CompanionId) -> Option<Outcome> {
        self.supervised.get().and_then(|s| s.outcome(id))
    }
    fn keep_log(&self, id: &CompanionId) {
        if let Some(s) = self.supervised.get() {
            s.keep_log(id);
        }
    }
}

impl ApiConfigure for Wiring {
    fn configure<'a>(
        &'a self,
        id: &'a CompanionId,
        target: &'a Target,
        receipt: InstallReceipt,
        credentials: &'a dyn Credentials,
    ) -> BoxFuture<'a, Result<(), AdapterError>> {
        match self.api.get() {
            Some(a) => a.configure(id, target, receipt, credentials),
            None => Box::pin(async { Err(AdapterError::Refused("not_wired")) }),
        }
    }

    fn login<'a>(
        &'a self,
        id: &'a CompanionId,
        target: &'a Target,
        receipt: InstallReceipt,
        credentials: &'a dyn Credentials,
    ) -> BoxFuture<'a, Result<Option<LoginState>, AdapterError>> {
        match self.api.get() {
            Some(a) => a.login(id, target, receipt, credentials),
            None => Box::pin(async { Err(AdapterError::Refused("not_wired")) }),
        }
    }

    fn set_login<'a>(
        &'a self,
        id: &'a CompanionId,
        target: &'a Target,
        receipt: InstallReceipt,
        credentials: &'a dyn Credentials,
        ask: lodestar_companions::login_ask::LoginAsk,
        password: Option<&'a Secret>,
    ) -> BoxFuture<'a, Result<(), AdapterError>> {
        match self.api.get() {
            Some(a) => a.set_login(id, target, receipt, credentials, ask, password),
            None => Box::pin(async { Err(AdapterError::Refused("not_wired")) }),
        }
    }

    fn asks_for_login<'a>(
        &'a self,
        id: &'a CompanionId,
        target: &'a Target,
    ) -> BoxFuture<'a, Result<bool, AdapterError>> {
        match self.api.get() {
            Some(a) => a.asks_for_login(id, target),
            None => Box::pin(async { Err(AdapterError::Refused("not_wired")) }),
        }
    }

    /// qBittorrent becomes the managed download client, and Prowlarr the
    /// Prowlarr source's indexer manager (X-crfix-companions CMP-05),
    /// through CMP-8b's `hand_over` and the guided path's sink, on the
    /// receipt the manager minted for this install.
    fn hand_over<'a>(
        &'a self,
        id: &'a CompanionId,
        target: &'a Target,
        receipt: InstallReceipt,
        credentials: &'a dyn Credentials,
    ) -> BoxFuture<'a, Result<(), AdapterError>> {
        Box::pin(async move {
            let input =
                lodestar_companions::adapter::ConfigureInput::new(credentials).installed(receipt);
            hand_over_to(self.sink.get().map(|s| &**s), id, target, &input).await
        })
    }

    /// A first install refuses an entry already there: it's one you added
    /// (a guided qBittorrent you forgot keeps its entry, CMP-5g-2's L3, and
    /// it's then your own working client) or one a crash left. Neither is
    /// this install's to overwrite, nor its removal's to delete. You
    /// remove it in Integrations first (#674's self-review B1).
    ///
    /// Prowlarr likewise (X-crfix-companions CMP-05): an install or update
    /// refuses `managed_source_in_use` while the Prowlarr source has an
    /// address Lodestar didn't hand it, since the hand-over would replace
    /// your key and address. It's refused too when the source isn't there
    /// to hand over to. The sink checks again right before it writes.
    fn can_hand_over<'a>(
        &'a self,
        id: &'a CompanionId,
        fresh: bool,
    ) -> BoxFuture<'a, Result<(), AdapterError>> {
        Box::pin(async move {
            if !hands_over_to_settings(id) {
                return Ok(());
            }
            let sink = self.sink.get().ok_or(AdapterError::Refused("not_wired"))?;
            if id.as_str() == configure::prowlarr::ID {
                let yours = sink
                    .indexer_manager_yours()
                    .await
                    .map_err(|_| AdapterError::Refused(configure::SINK_REFUSED))?;
                return match yours {
                    true => Err(AdapterError::Refused(MANAGED_SOURCE_IN_USE)),
                    false => Ok(()),
                };
            }
            if fresh && sink.has_download_client().await {
                return Err(AdapterError::Refused("managed_client_in_use"));
            }
            Ok(())
        })
    }

    fn release<'a>(&'a self, id: &'a CompanionId) -> BoxFuture<'a, Result<(), AdapterError>> {
        Box::pin(async move {
            if !hands_over_to_settings(id) {
                return Ok(());
            }
            let sink = self.sink.get().ok_or(AdapterError::Refused("not_wired"))?;
            let released = match id.as_str() == configure::prowlarr::ID {
                true => sink.forget_indexer_manager().await,
                false => sink.forget_download_client().await,
            };
            released.map_err(|_| AdapterError::Refused(configure::SINK_REFUSED))
        })
    }
}

/// [`Wiring::hand_over`] once its input is built (testable without the
/// receipt only the manager can mint): only companions that hand over to
/// settings, and Prowlarr only while the source isn't your own, so a
/// restart or regenerate refused for that says so
/// (`managed_source_in_use`, runner's review B2). The sink checks again
/// right before it writes.
async fn hand_over_to(
    sink: Option<&dyn ManagedSink>,
    id: &CompanionId,
    target: &Target,
    input: &lodestar_companions::adapter::ConfigureInput<'_>,
) -> Result<(), AdapterError> {
    if !hands_over_to_settings(id) {
        return Ok(());
    }
    let sink = sink.ok_or(AdapterError::Refused("not_wired"))?;
    if id.as_str() == configure::prowlarr::ID
        && sink
            .indexer_manager_yours()
            .await
            .map_err(|_| AdapterError::Refused(configure::SINK_REFUSED))?
    {
        return Err(AdapterError::Refused(MANAGED_SOURCE_IN_USE));
    }
    configure::hand_over(sink, id, target, input).await
}

/// A first native Prowlarr install, refused while the Prowlarr source has
/// someone else's address (X-crfix-companions CMP-05).
pub const MANAGED_SOURCE_IN_USE: &str = "managed_source_in_use";

/// The saved downloads folder of `id` ([`guided::downloads_key`]).
/// Blocking.
pub(crate) fn downloads_row(store: &Mutex<Store>, id: &CompanionId) -> Option<PathBuf> {
    store
        .lock()
        .ok()?
        .setting_text(&guided::downloads_key(id))
        .ok()?
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
}

/// The saved downloads folder of `id` as its save path, for its
/// configuration. A row that no longer reads as one sets none. Blocking.
fn configured_downloads(store: &Mutex<Store>, id: &CompanionId) -> Option<configure::Downloads> {
    let path = downloads_row(store, id)?;
    let host = HostPath::parse(path.to_str()?).ok()?;
    configure::Downloads::new(host, Vec::new()).ok()
}

/// The `settings` row of a companion's route (Q18): the same text as a
/// source's `sources.egress.<plugin>` ([`EgressSetting::encode`]):
/// `direct`, or `socks5 <host> <port> <auto|proxy|local>`. Not a
/// registry setting, so a settings import can't write it (only registry
/// sections are imported).
pub fn egress_key(id: &CompanionId) -> String {
    format!(
        "{}{id}.egress",
        lodestar_companions::credentials::ROW_PREFIX
    )
}

/// The source plugin a companion serves, whose egress it's set from at
/// its first start (Q18): the download-client source for qBittorrent,
/// the Prowlarr plugin for Prowlarr and FlareSolverr. The ids are
/// CMP-10's (`lodestar_companions::requires`).
fn plugin_for(id: &CompanionId) -> Option<&'static str> {
    match id.as_str() {
        "qbittorrent" => Some("download_clients"),
        "prowlarr" | "flaresolverr" => Some("prowlarr"),
        _ => None,
    }
}

/// Where `id`'s route comes from, as its next start would read it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum RouteRow {
    /// Its own `companions.<id>.egress` row.
    Own(SavedEgress),
    /// No row yet: the route of the plugin it serves, copied at its start.
    Source(SavedEgress),
    /// No row, and it serves no plugin: it takes no route.
    None,
}

/// `id`'s route as [`egress_setting`] reads it, writing nothing. `Err` when
/// the store can't be read. Blocking (the caller holds the store).
fn egress_row(s: &Store, id: &CompanionId) -> Result<RouteRow, ()> {
    if let Some(text) = s.setting_text(&egress_key(id)).map_err(drop)? {
        return Ok(RouteRow::Own(
            EgressSetting::decode(&text).ok_or(Unreadable),
        ));
    }
    let Some(plugin) = plugin_for(id) else {
        return Ok(RouteRow::None);
    };
    let saved = lodestar_pipeline::control::saved_settings(s, plugin, false)
        .map_err(drop)?
        .egress;
    Ok(RouteRow::Source(saved))
}

/// `id`'s saved route. With no row yet, the route of the plugin it serves
/// is saved as its own and used (Q18: "set at install to the egress of
/// the plugin that needs it"); an unreadable one of the plugin's is used
/// but not saved, so it's read again next time. A row that doesn't decode
/// is [`Unreadable`]: the route stays down, never direct. `None` when the
/// store can't be read or written, or it serves no plugin: it isn't
/// started. Blocking.
fn egress_setting(store: &Mutex<Store>, id: &CompanionId) -> Option<SavedEgress> {
    let mut s = store.lock().ok()?;
    match egress_row(&s, id).ok()? {
        RouteRow::Own(saved) => Some(saved),
        RouteRow::None => None,
        RouteRow::Source(saved) => {
            if let Ok(e) = &saved {
                s.update_settings_text(&[(&egress_key(id), &e.encode())], &[])
                    .ok()?;
            }
            Some(saved)
        }
    }
}

/// A saved route as the API shows it: a setting that doesn't decode is
/// null, never direct.
fn shown(saved: &SavedEgress) -> Option<lodestar_api::dto::ops::EgressSetting> {
    saved.as_ref().ok().map(crate::ops::egress_setting)
}

/// Each companion's route (Q18), built for every start from its saved
/// setting ([`egress_setting`]) through its own [`EgressFactory`], and
/// kept fresh by [`monitored`] (CMP-5's #608 follow-up). The route a
/// companion is configured for (its bind or proxy setting, CMP-8b) is the
/// one its last start was built with.
pub struct CompanionRoutes {
    store: Arc<Mutex<Store>>,
    /// The crawl interface (`crawler.interface`, X-vpn-companions): with
    /// one set, a companion whose own setting is direct follows it
    /// instead (owner §1.7.2), or doesn't start if it can't.
    crawl_interface: Option<String>,
    /// No SOCKS5 credentials: a companion's own proxy setting has none
    /// (CMP-8b's `Socks5Proxy` is an address), and the probe only connects.
    factory: EgressFactory,
    configured: Mutex<HashMap<CompanionId, configure::Route>>,
}

impl std::fmt::Debug for CompanionRoutes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CompanionRoutes").finish_non_exhaustive()
    }
}

impl CompanionRoutes {
    pub fn new(store: Arc<Mutex<Store>>) -> CompanionRoutes {
        CompanionRoutes {
            store,
            crawl_interface: None,
            factory: EgressFactory::new(Arc::new(NoCredentials)),
            configured: Mutex::new(HashMap::new()),
        }
    }

    /// Routes that follow the crawl interface `name`, when one is set.
    pub fn following(mut self, name: Option<String>) -> CompanionRoutes {
        self.crawl_interface = name.filter(|n| !n.is_empty());
        self
    }

    /// CMP-8b's form of the route `id` was last started on. `None` when it
    /// was built from an unreadable setting or a proxy that didn't
    /// resolve: that route is down for good, so the companion never runs.
    fn configured(&self, id: &CompanionId) -> Option<configure::Route> {
        self.configured
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .cloned()
    }
}

impl Routes for CompanionRoutes {
    fn route<'a>(&'a self, id: &'a CompanionId) -> BoxFuture<'a, Option<Prelaunch>> {
        Box::pin(async move {
            let (store, cid) = (self.store.clone(), id.clone());
            let saved = tokio::task::spawn_blocking(move || egress_setting(&store, &cid))
                .await
                .ok()??;
            let label = format!("companion.{id}");
            // The probe is all that's used: the companion makes its own
            // connections, and this client may reach nothing.
            let none = || Endpoints::manifest(&[]);
            let (egress, config) = match (&saved, &self.crawl_interface) {
                // The crawl interface instead of the direct route
                // (X-vpn-companions). Its probe holds the companion while
                // the interface is down or missing; a name this crate
                // can't write into a companion's config is down for good,
                // so the companion never starts.
                (Ok(EgressSetting::Direct), Some(name)) => {
                    match configure::InterfaceName::parse(name) {
                        Ok(iface) => (
                            self.factory
                                .build(&label, &Egress::Interface(name.clone()), none())
                                .await,
                            Some(configure::Route::Interface(iface)),
                        ),
                        Err(_) => (
                            self.factory.unavailable(
                                &label,
                                RouteKind::Interface,
                                DownReason::InvalidInterface,
                                none(),
                            ),
                            None,
                        ),
                    }
                }
                (Ok(EgressSetting::Direct), None) => (
                    self.factory.build(&label, &Egress::Direct, none()).await,
                    Some(configure::Route::Direct),
                ),
                (Ok(EgressSetting::Socks5(spec)), _) => {
                    let (e, built) = self.factory.build_socks5(&label, spec, none()).await;
                    let config = match built {
                        Some(Egress::Socks5 { proxy, .. }) => {
                            Socks5Proxy::new(proxy).ok().map(configure::Route::Socks5)
                        }
                        _ => None,
                    };
                    (e, config)
                }
                (Err(Unreadable), _) => (
                    self.factory.unavailable(
                        &label,
                        RouteKind::Socks5,
                        DownReason::SettingUnreadable,
                        none(),
                    ),
                    None,
                ),
            };
            let proxy = match &config {
                Some(configure::Route::Socks5(p)) => Some(*p),
                _ => None,
            };
            let interface = match &config {
                Some(configure::Route::Interface(i)) => Some(i.clone()),
                _ => None,
            };
            {
                let mut c = self.configured.lock().unwrap_or_else(|e| e.into_inner());
                match config {
                    Some(r) => c.insert(id.clone(), r),
                    None => c.remove(id),
                };
            }
            // The relay stops once the gate and the supervisor's copy of
            // this route are dropped, at the companion's stop.
            let (route, _relay) =
                monitored(Arc::new(egress), lodestar_pipeline::EGRESS_PROBE_EVERY);
            // Launched on the same proxy it's configured for
            // (X-cmp-egress-prelaunch).
            // The folder granted to it at this start (CMP-02).
            let downloads = {
                let (store, cid) = (self.store.clone(), id.clone());
                tokio::task::spawn_blocking(move || downloads_row(&store, &cid))
                    .await
                    .ok()
                    .flatten()
            };
            // A native qBittorrent never starts without its folder, which
            // would put its downloads back in its own folder (second read,
            // I1): an install always saves one.
            if downloads.is_none() && id.as_str() == configure::qbittorrent::ID {
                return None;
            }
            Some(Prelaunch {
                route,
                proxy,
                interface,
                downloads,
            })
        })
    }
}

/// [`Live`] over the manager and the supervisor.
struct Supervision {
    manager: Arc<Manager>,
    supervised: Arc<Supervised>,
}

impl Live for Supervision {
    fn restart<'a>(&'a self, id: &'a CompanionId) -> BoxFuture<'a, Result<(), CompanionsError>> {
        Box::pin(async move { self.manager.restart(id).await.map(drop).map_err(refused) })
    }
    fn logs(&self, id: &CompanionId) -> Result<Vec<String>, CompanionsError> {
        Ok(self.supervised.logs(id).unwrap_or_default())
    }
    fn regenerate<'a>(
        &'a self,
        id: &'a CompanionId,
        field: Field,
    ) -> BoxFuture<'a, Result<(), CompanionsError>> {
        Box::pin(async move {
            if field_of(id) == Some(field) {
                return self.manager.regenerate(id).await.map(drop).map_err(refused);
            }
            // Its web login: waited for, since nothing restarts to show it.
            let pending = self.manager.regenerate_login(id).await.map_err(refused)?;
            pending.finished().await.map_err(refused)
        })
    }
    fn set_login<'a>(
        &'a self,
        id: &'a CompanionId,
        ask: LoginAsk,
    ) -> BoxFuture<'a, Result<bool, CompanionsError>> {
        use lodestar_companions::login_ask::LoginAsk as Ask;
        let ask = match ask {
            LoginAsk::Always => Ask::Always,
            LoginAsk::NotLocal => Ask::NotLocal,
        };
        Box::pin(async move { self.manager.set_login_ask(id, ask).await.map_err(refused) })
    }
    fn use_lodestar_login<'a>(
        &'a self,
        id: &'a CompanionId,
    ) -> BoxFuture<'a, Result<(), CompanionsError>> {
        Box::pin(async move {
            let pending = self.manager.use_own_login(id).await.map_err(refused)?;
            pending.finished().await.map_err(refused)
        })
    }
    fn busy(&self, id: &CompanionId) -> bool {
        self.manager.busy(id)
    }
    fn accept_sandbox<'a>(
        &'a self,
        id: &'a CompanionId,
        level: Level,
    ) -> BoxFuture<'a, Result<(), CompanionsError>> {
        let (m, id) = (self.manager.clone(), id.clone());
        Box::pin(async move {
            tokio::task::spawn_blocking(move || m.accept_sandbox(&id, level))
                .await
                .map_err(|_| CompanionsError::Internal("panicked"))?
                .map(drop)
                .map_err(refused)
        })
    }
}

/// What only a running supervisor can do ([`Supervision`] at serve):
/// restart, recent output and regenerating a credential, which rewrites
/// the companion's own config and restarts it. Restart and regenerate
/// answer once they've begun (the API's `202`); the manager refuses
/// `busy` while another operation on it runs. [`Service`] calls them only
/// for a companion Lodestar installed. [`Unwired`] refuses each with
/// `not_wired`.
pub trait Live: Send + Sync {
    fn restart<'a>(&'a self, id: &'a CompanionId) -> BoxFuture<'a, Result<(), CompanionsError>>;
    /// Its recent output, as the supervisor's ring holds it (redacted
    /// once there; [`Service`] redacts it again). Empty when it hasn't
    /// been started in this run of Lodestar.
    fn logs(&self, id: &CompanionId) -> Result<Vec<String>, CompanionsError>;
    fn regenerate<'a>(
        &'a self,
        id: &'a CompanionId,
        field: Field,
    ) -> BoxFuture<'a, Result<(), CompanionsError>>;
    /// Asks for its web login as `ask` says ([`Manager::set_login_ask`]).
    /// `not_wired` by default, as nothing runs without a supervisor.
    fn set_login<'a>(
        &'a self,
        id: &'a CompanionId,
        ask: LoginAsk,
    ) -> BoxFuture<'a, Result<bool, CompanionsError>> {
        let _ = (id, ask);
        Box::pin(async { Err(CompanionsError::Refused("not_wired")) })
    }
    /// Lodestar's own web login in place of yours
    /// ([`Manager::use_own_login`]). `not_wired` by default.
    fn use_lodestar_login<'a>(
        &'a self,
        id: &'a CompanionId,
    ) -> BoxFuture<'a, Result<(), CompanionsError>> {
        let _ = id;
        Box::pin(async { Err(CompanionsError::Refused("not_wired")) })
    }
    /// Whether another operation holds it now, so a restart would be
    /// refused `busy` ([`Manager::busy`]). Nothing runs without a
    /// supervisor, so `false` by default.
    fn busy(&self, id: &CompanionId) -> bool {
        let _ = id;
        false
    }
    /// Records `level`, the one you were shown, as accepted for a
    /// companion held below its confirmed sandbox level
    /// ([`Manager::accept_sandbox`]). Nothing runs without a supervisor,
    /// so `not_wired` by default.
    fn accept_sandbox<'a>(
        &'a self,
        id: &'a CompanionId,
        level: Level,
    ) -> BoxFuture<'a, Result<(), CompanionsError>> {
        let _ = (id, level);
        Box::pin(async { Err(CompanionsError::Refused("not_wired")) })
    }
}

impl Live for Unwired {
    fn restart<'a>(&'a self, _: &'a CompanionId) -> BoxFuture<'a, Result<(), CompanionsError>> {
        Box::pin(async { Err(CompanionsError::Refused("not_wired")) })
    }
    fn logs(&self, _: &CompanionId) -> Result<Vec<String>, CompanionsError> {
        Err(CompanionsError::Refused("not_wired"))
    }
    fn regenerate<'a>(
        &'a self,
        _: &'a CompanionId,
        _: Field,
    ) -> BoxFuture<'a, Result<(), CompanionsError>> {
        Box::pin(async { Err(CompanionsError::Refused("not_wired")) })
    }
}

/// `/companions` over the manager (CMP-6), with `live` the supervisor at
/// serve.
pub struct Service {
    manager: Arc<Manager>,
    catalogue: &'static Catalogue,
    host: Host,
    /// Compared against in templates, never returned.
    data: PathBuf,
    secrets: Arc<SecretStore>,
    rows: StoreRows,
    live: Arc<dyn Live>,
    /// The crawl interface, never empty (X-vpn-companions). It's read at
    /// start, as the routes read it: changing it takes a restart.
    crawl_interface: Option<String>,
    /// One change to a qBittorrent's hand-over at a time: a native install
    /// (its checks, hand-over and undo) and every guided step take it, so
    /// neither writes the managed entry while the other is deciding
    /// (#679's review, Important 1).
    changing: Arc<tokio::sync::Mutex<()>>,
    /// One route change at a time, held from its `busy` check until its
    /// restart has claimed the companion: a second change then sees that
    /// restart and is refused `busy` before it saves, so the route a
    /// started restart reads is the one its answer reports.
    routing: Arc<tokio::sync::Mutex<()>>,
    /// What the watch last saw of the companions you added, once it runs.
    watched: Arc<OnceLock<tokio::sync::watch::Receiver<lodestar_companions::watch::Watched>>>,
    /// Whether the file system at a path is mounted read-only
    /// ([`mounted_read_only`]); another answer only in tests.
    mounted: fn(&Path) -> Option<bool>,
    /// A test's pause inside a native install, once it holds the lock:
    /// says so on the first, waits for the second.
    #[cfg(test)]
    park: Option<Arc<(tokio::sync::Notify, tokio::sync::Notify)>>,
}

impl std::fmt::Debug for Service {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Service").finish_non_exhaustive()
    }
}

/// How long the row says what Lodestar changed about a login of your own.
const LOGIN_NOTICE_SECS: i64 = 30 * 86_400;

/// Saves `previous` as `id`'s downloads folder again after its install
/// failed, for the manager to run ahead of the earlier version's start
/// ([`Manager::install_or`]).
fn put_back(store: Arc<Mutex<Store>>, id: CompanionId, previous: Option<String>) -> Undone {
    Arc::new(move || {
        if save_downloads(&store, &id, previous.as_deref()).is_err() {
            lodestar_log::log_event!(
                INSTALL_FAILED,
                companion = configure::qbittorrent::ID,
                version = "",
                step = "downloads_restore",
                reason = "store"
            );
        }
    })
}

/// The manager's answer as the API's stable code.
fn refused(e: ManagerError) -> CompanionsError {
    match e {
        // An install's start refused its downloads folder: said of the field,
        // as the check ahead of the install does.
        ManagerError::Step {
            step: "start",
            code: DOWNLOADS_HOME,
        } => CompanionsError::BadInput {
            field: Some("downloads"),
            code: "bad_downloads",
        },
        ManagerError::Refused(Refusal::Unknown) => CompanionsError::Unknown,
        ManagerError::Refused(Refusal::Confirmation) => CompanionsError::Mismatch,
        ManagerError::Refused(r) => CompanionsError::Refused(r.code()),
        ManagerError::Step {
            code: "not_wired", ..
        } => CompanionsError::Refused("not_wired"),
        // The hand-over to Integrations or Sources, or taking it out again,
        // refused: nothing was installed or removed, and the code says why
        // (`managed_client_in_use`, `managed_source_in_use`, `sink_refused`,
        // `timed_out`; `not_wired` above). Any other failure stays an
        // internal one.
        ManagerError::Step {
            step: "handover" | "release",
            code:
                code
                @ ("managed_client_in_use" | "managed_source_in_use" | "sink_refused" | "timed_out"),
        } => CompanionsError::Refused(code),
        ManagerError::Step {
            code: code @ "login_restart_failed",
            ..
        } => CompanionsError::Refused(code),
        ManagerError::Step {
            step: "login",
            code: STORE_FAILED,
        } => CompanionsError::Refused("login_not_saved"),
        // It was started and never answered: undone, and the code says how
        // far it got.
        ManagerError::Step {
            step: "health",
            code,
        } if START_CODES.contains(&code) => CompanionsError::Refused(code),
        // Told before a start was tried.
        ManagerError::Step {
            step: "start",
            code: PORT_IN_USE,
        } => CompanionsError::Refused("start_port_taken"),
        // A new password for its web login: yours to change in it, or it
        // didn't take the new one (it isn't running, say).
        ManagerError::Step {
            step: "regenerate",
            code,
        } => CompanionsError::Refused(match code {
            "login_yours" => "login_yours",
            _ => "login_not_set",
        }),
        e => CompanionsError::Internal(e.code()),
    }
}

fn health(h: Health) -> CompanionHealth {
    match h {
        Health::Unknown => CompanionHealth::Unknown,
        Health::Healthy => CompanionHealth::Healthy,
        Health::Unhealthy => CompanionHealth::Unhealthy,
    }
}

fn field(name: &str) -> Result<Field, CompanionsError> {
    Field::ALL
        .into_iter()
        .find(|f| f.as_str() == name)
        .ok_or(CompanionsError::NoCredential)
}

fn bad(field: &'static str) -> impl Fn(lodestar_companions::inputs::InputError) -> CompanionsError {
    move |_| CompanionsError::BadInput {
        field: Some(field),
        code: "bad_template_input",
    }
}

/// A template refusal as the API's code. `path` names the folder a
/// folder rule refused, once [`Service::template`] has found which.
fn template_error(e: TemplateError, path: Option<&'static str>) -> CompanionsError {
    match e {
        TemplateError::UnknownCompanion => CompanionsError::Unknown,
        TemplateError::NoTemplate | TemplateError::NotAvailable(_) => {
            CompanionsError::Refused(e.code())
        }
        TemplateError::MissingPath(r) | TemplateError::UnexpectedPath(r) => {
            CompanionsError::BadInput {
                field: Some(role_field(r)),
                code: e.code(),
            }
        }
        TemplateError::DataFolder | TemplateError::OtherCompanion | TemplateError::DotFolder => {
            CompanionsError::BadInput {
                field: path,
                code: e.code(),
            }
        }
        TemplateError::FoldersOverlap(_, r) => CompanionsError::BadInput {
            field: Some(role_field(r)),
            code: e.code(),
        },
        TemplateError::Encode | TemplateError::DataFolderUnreadable => {
            CompanionsError::Internal(e.code())
        }
        // No one field is to blame (a character rule, a port rule).
        _ => CompanionsError::BadInput {
            field: None,
            code: e.code(),
        },
    }
}

fn role_field(r: MountRole) -> &'static str {
    match r {
        MountRole::Config => "config_dir",
        MountRole::Downloads => "downloads",
    }
}

/// Whether a folder rule refused it: it names a folder, not which.
fn folder_rule(e: TemplateError) -> bool {
    matches!(
        e,
        TemplateError::DataFolder | TemplateError::OtherCompanion | TemplateError::DotFolder
    )
}

/// Which folder a folder rule refused. CMP-7 checks the settings folder
/// first, so with the downloads folder set to it, the same refusal blames
/// the settings folder, and none (or another) blames downloads.
fn blame<T>(
    input: &ServiceInput,
    err: TemplateError,
    generate: impl Fn(&ServiceInput) -> Result<T, TemplateError>,
) -> &'static str {
    if input.paths.downloads.is_none() {
        return "config_dir";
    }
    let mut probe = input.clone();
    probe.paths.downloads = probe.paths.config.clone();
    match generate(&probe) {
        Err(again) if again == err => "config_dir",
        _ => "downloads",
    }
}

impl Service {
    fn entry(&self, id: &str) -> Result<&'static Entry, CompanionsError> {
        CompanionId::parse(id).map_err(|_| CompanionsError::Unknown)?;
        self.catalogue.get(id).ok_or(CompanionsError::Unknown)
    }

    /// Runs the manager's or the store's blocking work off the runtime.
    async fn off<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Service) -> Result<T, CompanionsError> + Send + 'static,
    ) -> Result<T, CompanionsError> {
        let me = self.clone_parts();
        tokio::task::spawn_blocking(move || f(&me))
            .await
            .map_err(|_| CompanionsError::Internal("panicked"))?
    }

    fn clone_parts(&self) -> Service {
        Service {
            manager: self.manager.clone(),
            catalogue: self.catalogue,
            host: self.host,
            data: self.data.clone(),
            secrets: self.secrets.clone(),
            rows: self.rows.clone(),
            live: self.live.clone(),
            crawl_interface: self.crawl_interface.clone(),
            changing: self.changing.clone(),
            routing: self.routing.clone(),
            watched: self.watched.clone(),
            mounted: self.mounted,
            #[cfg(test)]
            park: self.park.clone(),
        }
    }

    /// The fields with a stored row. Blocking.
    fn stored(&self, id: &CompanionId) -> Result<Vec<Field>, CompanionsError> {
        let mut out = Vec::new();
        for f in Field::ALL {
            let key = CredentialKey::new(id.clone(), f).row_key();
            if self
                .rows
                .get(&key)
                .map_err(|_| CompanionsError::Internal("store"))?
                .is_some()
            {
                out.push(f);
            }
        }
        Ok(out)
    }

    /// The fields its row lists: those stored, and for a companion Lodestar
    /// installed (`ours`) the one Lodestar signs in with, which it can make
    /// again when it's gone (an older backup of Lodestar restored, say).
    fn listed(&self, id: &CompanionId, ours: bool) -> Result<Vec<Field>, CompanionsError> {
        let mut all = self.stored(id)?;
        if let Some(own) = field_of(id).filter(|f| ours && !all.contains(f)) {
            all.push(own);
        }
        Ok(all)
    }

    /// Opens a stored credential. Blocking.
    fn open(&self, id: &CompanionId, f: Field) -> Result<Option<Secret>, CompanionsError> {
        let key = CredentialKey::new(id.clone(), f);
        let Some(sealed) = self
            .rows
            .get(&key.row_key())
            .map_err(|_| CompanionsError::Internal("store"))?
        else {
            return Ok(None);
        };
        credentials::open(&self.secrets, &key, &sealed)
            .map(Some)
            .map_err(|_| CompanionsError::Internal("sealed"))
    }

    /// One row of the list. Blocking (the journal, the store).
    fn row(&self, e: &'static Entry) -> Result<Companion, CompanionsError> {
        let present = self
            .manager
            .snapshot()
            .borrow()
            .companions
            .iter()
            .find(|c| c.id == e.id)
            .cloned();
        let (available, refusal) = match self.manager.offer(&e.id) {
            Ok(o) => (Some(o.version.as_str().to_owned()), None),
            Err(ManagerError::Refused(Refusal::Current)) => (None, None),
            Err(ManagerError::Refused(r)) => (None, Some(r.code().to_owned())),
            // A failed read isn't a reason it can't be installed.
            Err(err) => return Err(CompanionsError::Internal(err.code())),
        };
        let installed = present.as_ref().and_then(|p| p.version.clone());
        // A journal that can't be read isn't Lodestar's install, for this.
        let ours = self.installed(&e.id).unwrap_or(false);
        // One Lodestar installed is judged by its own health, whatever
        // address was added before.
        let added = if ours { None } else { self.added_at(e)? };
        let runs = if ours {
            CompanionRuns::Lodestar
        } else if self.added(&e.id)? || present.is_some() {
            // Added, or detected running: someone else runs it.
            CompanionRuns::Yours
        } else if added.is_some() && (self.host.in_container || refusal.is_some()) {
            // Only its address was added, and there's no install to offer
            // here. Where there is one, this says where that would run.
            CompanionRuns::Yours
        } else if self.host.in_container {
            CompanionRuns::OwnContainer
        } else {
            match refusal.as_deref() {
                None => CompanionRuns::Lodestar,
                Some(code) if code == Refusal::GuidedOnly.code() => CompanionRuns::Yours,
                Some(_) => CompanionRuns::NotHere,
            }
        };
        // Its route only where Lodestar runs it, or would: elsewhere its
        // route is whatever runs it, and this setting changes nothing.
        let egress = if runs == CompanionRuns::Lodestar {
            self.egress(&e.id)?
        } else {
            None
        };
        let interface = self.interface(&e.id, runs, egress.as_ref());
        // The sandbox only where Lodestar runs it, or would.
        let sandbox =
            (runs == CompanionRuns::Lodestar).then(|| sandbox_dto(self.manager.sandbox()));
        // Against the level its install was confirmed at, only for one
        // Lodestar installed (X-companion-sandbox-start).
        let status = if ours {
            self.manager.sandbox_status(&e.id).unwrap_or(None)
        } else {
            None
        };
        let login = if ours { self.login(&e.id)? } else { None };
        // qBittorrent's is there from its first start, made with its config.
        let sign_in_as = if ours && e.id.as_str() == configure::qbittorrent::ID {
            Some(lodestar_companions::config_files::DEFAULT_USERNAME.to_owned())
        } else {
            login.as_ref().and_then(|l| l.user.clone())
        };
        Ok(Companion {
            added,
            available,
            credentials: self
                .listed(&e.id, ours)?
                .into_iter()
                .map(|f| f.as_str().to_owned())
                .collect(),
            health: installed
                .as_ref()
                .and(present.as_ref())
                .map(|p| health(p.health)),
            egress,
            failure: self
                .failure(&e.id)
                .filter(|f| failure_on_row(f, ours, runs)),
            id: e.id.as_str().to_owned(),
            installed: installed.map(|v| v.as_str().to_owned()),
            interface,
            licence: e.licence.spdx.clone(),
            login,
            sign_in_as,
            name: e.name.clone(),
            opt_in: e.opt_in,
            refusal,
            runs,
            sandbox,
            sandbox_confirmed: status.and_then(|s| s.confirmed).map(level_dto),
            held: status
                .filter(|s| s.held)
                .map(|_| Refusal::SandboxDropped.code().to_owned()),
            templates: e
                .templates
                .iter()
                .filter_map(|t| match t {
                    TemplateId::ComposeService => Some(TemplateKind::Compose),
                    TemplateId::UnraidTemplate => Some(TemplateKind::Unraid),
                    _ => None,
                })
                .collect(),
        })
    }

    /// Whether its traffic follows the crawl interface, by the rule its
    /// start uses ([`CompanionRoutes`]): only a companion Lodestar runs, on
    /// its direct route, is bound, and only where it can be. One Lodestar
    /// doesn't run is never rebound (X-vpn-companions, runner). `None`
    /// with no crawl interface, for one that takes no route or isn't
    /// here, and on a SOCKS5 or unreadable route (the route says so).
    fn interface(
        &self,
        id: &CompanionId,
        runs: CompanionRuns,
        egress: Option<&CompanionEgress>,
    ) -> Option<CompanionInterface> {
        let name = self.crawl_interface.as_ref()?;
        plugin_for(id)?;
        match runs {
            CompanionRuns::Yours | CompanionRuns::OwnContainer => {
                Some(CompanionInterface::NotRunByLodestar)
            }
            CompanionRuns::NotHere => None,
            CompanionRuns::Lodestar => {
                let setting = egress?.setting.as_ref()?;
                (setting.route == lodestar_api::dto::ops::EgressRoute::Direct).then(|| {
                    // An interface route is built on Linux only; elsewhere
                    // it stays down, so nothing starts on it. A name the
                    // crawl takes but a companion's config can't (a space)
                    // is down for good too.
                    let binds = cfg!(target_os = "linux")
                        && Follows::of(id).can(RouteKind::Interface)
                        && configure::InterfaceName::parse(name).is_ok();
                    if binds {
                        CompanionInterface::Follows
                    } else {
                        CompanionInterface::CantFollow
                    }
                })
            }
        }
    }

    /// Its route as its next start reads it, without saving the copy that
    /// start would ([`egress_row`]); `None` when it takes no route.
    /// Blocking.
    fn egress(&self, id: &CompanionId) -> Result<Option<CompanionEgress>, CompanionsError> {
        let s = self
            .rows
            .0
            .lock()
            .map_err(|_| CompanionsError::Internal("store"))?;
        Ok(
            match egress_row(&s, id).map_err(|_| CompanionsError::Internal("store"))? {
                RouteRow::Own(saved) => Some(CompanionEgress {
                    from: EgressFrom::Saved,
                    setting: shown(&saved),
                }),
                RouteRow::Source(saved) => Some(CompanionEgress {
                    from: EgressFrom::Source,
                    setting: shown(&saved),
                }),
                RouteRow::None => None,
            },
        )
    }

    /// Saves `setting` as its own route, one committed write, and returns
    /// the row it replaced. Blocking.
    fn save_egress(
        &self,
        id: &CompanionId,
        setting: &EgressSetting,
    ) -> Result<Option<String>, CompanionsError> {
        let store = || CompanionsError::Internal("store");
        let mut s = self.rows.0.lock().map_err(|_| store())?;
        let key = egress_key(id);
        let before = s.setting_text(&key).map_err(|_| store())?;
        s.update_settings_text(&[(&key, &setting.encode())], &[])
            .map_err(|_| store())?;
        Ok(before)
    }

    /// Puts back the row [`Service::save_egress`] replaced (`None`: there
    /// was none). Blocking.
    fn restore_egress(
        &self,
        id: &CompanionId,
        before: Option<&str>,
    ) -> Result<(), CompanionsError> {
        let key = egress_key(id);
        let mut s = self
            .rows
            .0
            .lock()
            .map_err(|_| CompanionsError::Internal("store"))?;
        match before {
            Some(text) => s.update_settings_text(&[(&key, text)], &[]),
            None => s.update_settings_text(&[], &[&key]),
        }
        .map_err(|_| CompanionsError::Internal("store"))
    }

    /// The secrets file credentials are sealed with (CMP-5g-2's paste).
    pub(crate) fn secrets(&self) -> Arc<SecretStore> {
        self.secrets.clone()
    }

    /// Whether Lodestar owns `id` here, for CMP-5g-2's guided endpoints:
    /// `Some("installed")` when its journal records an installed version,
    /// `Some("busy")` while an install is under way (so a guided step
    /// can't race CMP-5's first install), `None` otherwise. Inside a
    /// container nothing is native. Blocking.
    pub(crate) fn lodestar_owned(
        &self,
        id: &CompanionId,
    ) -> Result<Option<&'static str>, CompanionsError> {
        if self.host.in_container {
            return Ok(None);
        }
        let home = self.data.join("companions").join(id.as_str());
        match lodestar_companions::state::load(&home) {
            Ok(Some(r)) if r.installed.is_some() => Ok(Some("installed")),
            Ok(Some(r)) if r.op.is_some() => Ok(Some("busy")),
            Ok(_) => Ok(None),
            Err(_) => Err(CompanionsError::Internal("journal")),
        }
    }

    /// A guided confirmation is about to hand `id` over: what a crash left
    /// pending for it is no longer Lodestar's to release (#679 follow-up's
    /// self-review B2). Blocking.
    pub(crate) fn clear_handover(&self, id: &CompanionId) {
        self.manager.clear_handover(id);
    }

    /// The lock a native install and the guided steps share.
    pub(crate) fn changes(&self) -> Arc<tokio::sync::Mutex<()>> {
        self.changing.clone()
    }

    /// The watch over the companions you added runs: their rows show what
    /// it sees.
    pub(crate) fn wire_watch(
        &self,
        watched: tokio::sync::watch::Receiver<lodestar_companions::watch::Watched>,
    ) {
        let _ = self.watched.set(watched);
    }

    /// Where you added `e`, and what the watch last saw there: a result for
    /// an earlier address never shows. Blocking.
    fn added_at(&self, e: &Entry) -> Result<Option<CompanionAdded>, CompanionsError> {
        use lodestar_companions::{guided, watch::Seen};
        let runtime = crate::companion_wiring::runtime(self.host.in_container);
        let (target, confirmed) = {
            let store = self
                .rows
                .0
                .lock()
                .map_err(|_| CompanionsError::Internal("store"))?;
            let text = |k: &str| store.setting_text(k).ok().flatten();
            match guided::Record::read(e, runtime, text) {
                Some(r) => (r.target, true),
                None => match guided::unconfirmed(e, runtime, text) {
                    Some(t) => (t, false),
                    None => return Ok(None),
                },
            }
        };
        let seen = self.watched.get().and_then(|w| {
            let w = w.borrow();
            let (at, seen) = w.get(&e.id)?;
            (*at == target).then_some(match seen {
                Seen::Healthy => CompanionSeen::Answers,
                Seen::Unhealthy => CompanionSeen::AnswersOtherwise,
                Seen::Missing => CompanionSeen::NoAnswer,
            })
        });
        Ok(Some(CompanionAdded {
            address: crate::companion_wiring::target_url(&target),
            confirmed,
            seen,
        }))
    }

    /// Whether you added `id` and confirmed it (CMP-5g-2's `origin` row).
    /// Blocking.
    fn added(&self, id: &CompanionId) -> Result<bool, CompanionsError> {
        let key = lodestar_companions::guided::origin_key(id);
        self.rows
            .0
            .lock()
            .map_err(|_| CompanionsError::Internal("store"))?
            .setting_text(&key)
            .map(|v| v.is_some())
            .map_err(|_| CompanionsError::Internal("store"))
    }

    /// Why its last start failed, where the row can say what to do.
    fn failure(&self, id: &CompanionId) -> Option<CompanionFailure> {
        failure_shown(
            self.manager.not_configured(id)?,
            self.manager.supervised(id),
            &self.manager.home(id),
        )
    }

    /// The web login of a companion Lodestar installed, as its last start
    /// left it. Blocking.
    fn login(&self, id: &CompanionId) -> Result<Option<CompanionLogin>, CompanionsError> {
        let store = self
            .rows
            .0
            .lock()
            .map_err(|_| CompanionsError::Internal("store"))?;
        let text = |k: String| {
            store
                .setting_text(&k)
                .map_err(|_| CompanionsError::Internal("store"))
        };
        let user = match text(lodestar_companions::manager::login_key(id))?.as_deref() {
            Some(configure::prowlarr::LOGIN_USER) => {
                Some(configure::prowlarr::LOGIN_USER.to_owned())
            }
            Some(_) => None,
            None => return Ok(None),
        };
        let ask = match self.manager.login_ask(id) {
            lodestar_companions::login_ask::LoginAsk::Always => LoginAsk::Always,
            lodestar_companions::login_ask::LoginAsk::NotLocal => LoginAsk::NotLocal,
        };
        let changed = text(lodestar_companions::manager::login_changed_key(id))?
            .filter(|_| ask == LoginAsk::Always)
            .and_then(|v| lodestar_companions::manager::login_changed_parse(&v))
            // Your own login has no password here to show, which would end
            // the notice: it ends by itself.
            .filter(|(_, at)| {
                user.is_some() || crate::logging::unix_now().saturating_sub(*at) < LOGIN_NOTICE_SECS
            })
            .map(|(o, _)| match o {
                ReplacedLogin::None => LoginWas::None,
                ReplacedLogin::External => LoginWas::External,
                ReplacedLogin::Local => LoginWas::Local,
            });
        Ok(Some(CompanionLogin { ask, changed, user }))
    }

    /// The host's container detection, for detection's runtime.
    pub(crate) fn in_container(&self) -> bool {
        self.host.in_container
    }

    /// The catalogue it serves.
    pub(crate) fn catalogue(&self) -> &'static Catalogue {
        self.catalogue
    }

    /// Whether Lodestar installed it: its own journal (CMP-5's
    /// `state.json`) records an installed version. Never the snapshot,
    /// which detected companions join with a version too (CMP-6's
    /// decisions). Inside a container nothing is native. Blocking.
    fn installed(&self, id: &CompanionId) -> Result<bool, CompanionsError> {
        if self.host.in_container {
            return Ok(false);
        }
        let home = self.data.join("companions").join(id.as_str());
        match lodestar_companions::state::load(&home) {
            Ok(rec) => Ok(rec.is_some_and(|r| r.installed.is_some())),
            Err(_) => Err(CompanionsError::Internal("journal")),
        }
    }

    /// A companion Lodestar installed that has a web login of its own for
    /// Lodestar to look after.
    async fn with_login(&self, id: &str) -> Result<&'static Entry, CompanionsError> {
        let e = self.entry(id)?;
        let own = field_of(&e.id) != Some(Field::WebUiPassword);
        if !own || !fields_of(&e.id).contains(&Field::WebUiPassword) {
            return Err(CompanionsError::Refused("takes_no_login"));
        }
        self.ours(e).await?;
        Ok(e)
    }

    /// `not_installed` unless Lodestar installed it: only then does its
    /// supervisor run it, and only then is its credential Lodestar's alone.
    async fn ours(&self, e: &'static Entry) -> Result<(), CompanionsError> {
        if self.off(move |s| s.installed(&e.id)).await? {
            Ok(())
        } else {
            Err(CompanionsError::Refused("not_installed"))
        }
    }

    /// Every companion row, read in one query: a provenance and the
    /// credential it describes are always seen together.
    fn companion_rows(&self) -> Result<Vec<RawRow>, CompanionsError> {
        self.rows
            .0
            .lock()
            .map_err(|_| CompanionsError::Internal("store"))?
            .settings_with_prefix_raw(lodestar_companions::credentials::ROW_PREFIX)
            .map_err(|_| CompanionsError::Internal("store"))
    }

    fn generated_in(rows: &[RawRow], id: &CompanionId, field: Field) -> bool {
        let text = |key: &str| {
            rows.iter()
                .find(|(k, _)| k == key)
                .and_then(|(_, v)| v.as_ref().ok().cloned())
        };
        lodestar_companions::guided::provenance(id, field, text)
            == Some(lodestar_companions::guided::Provenance::Generated)
    }

    /// The credential, when it's one Lodestar generated (Q5: only that is
    /// ever revealed): the companion is one Lodestar installed (its
    /// journal), or one you added whose credential's provenance row says
    /// `generated` (a guided qBittorrent's replaced password, CMP-5g-2). A
    /// pasted one never is. For a
    /// companion you added, the provenance and the sealed row come from
    /// the same read, so a paste landing in between can't be shown.
    /// Blocking.
    fn revealable(&self, id: &CompanionId, f: Field) -> Result<Option<Secret>, CompanionsError> {
        if self.installed(id)? {
            return self.open(id, f);
        }
        let rows = self.companion_rows()?;
        if !Self::generated_in(&rows, id, f) {
            return Ok(None);
        }
        let key = CredentialKey::new(id.clone(), f);
        let Some((_, Err(bytes))) = rows.into_iter().find(|(k, _)| *k == key.row_key()) else {
            return Ok(None);
        };
        let sealed =
            SealedSecret::from_bytes(bytes).map_err(|_| CompanionsError::Internal("sealed"))?;
        credentials::open(&self.secrets, &key, &sealed)
            .map(Some)
            .map_err(|_| CompanionsError::Internal("sealed"))
    }

    /// Where gluetun's post-rules file is: its companion-files folder on
    /// the host, checked, and where Lodestar sees that folder. `None`, so
    /// you save the file yourself:
    /// - without `companions_dir` (there's no default anywhere);
    /// - in a container, unless privdrop saved the file at `/companions`
    ///   (exact and root-owned);
    /// - on Windows, which can't name a folder on gluetun's Linux host.
    ///
    /// Natively the host folder is the named folder itself.
    fn companion_files(
        &self,
        r: &TemplateRequest,
        input: &ServiceInput,
    ) -> Result<Option<(GluetunPaths, PathBuf)>, CompanionsError> {
        self.companion_files_at(r, input, &Container::live())
    }

    /// [`Self::companion_files`], with the container's side given: where
    /// the companion-files mount is, the mount table, and who must own the
    /// saved file. Tests give their own.
    fn companion_files_at(
        &self,
        r: &TemplateRequest,
        input: &ServiceInput,
        c: &Container,
    ) -> Result<Option<(GluetunPaths, PathBuf)>, CompanionsError> {
        const FIELD: &str = "companions_dir";
        let given = r
            .companions_dir
            .as_deref()
            .map(HostPath::parse)
            .transpose()
            .map_err(bad(FIELD))?;
        let (host, local) = if self.host.in_container {
            let Some(host) = given else {
                return Ok(None);
            };
            let local = c.root.clone();
            match std::fs::symlink_metadata(&local) {
                Ok(m) if m.file_type().is_dir() => {}
                _ => return Ok(None),
            }
            (host, local)
        } else if cfg!(windows) {
            return Ok(None);
        } else {
            // Only a folder you name: a default here would name a folder on
            // this machine in a template that may run on another.
            let Some(host) = given else {
                return Ok(None);
            };
            let local = PathBuf::from(host.as_str());
            (host, local)
        };
        let paths = GluetunPaths { companions: host };
        // Every companion's kept folders, this one's older ones included:
        // gluetun runs the post-rules as root, so the folder can't be one a
        // companion's container (from any template) may still write
        // (CMP-03).
        let mut probe = input.clone();
        probe.taken =
            self.folders(|k| k.ends_with(".folders") && k != guided::FILES_FOLDERS_KEY)?;
        paths
            .check(self.catalogue, &probe)
            .map_err(|e| CompanionsError::BadInput {
                field: Some(FIELD),
                code: e.code(),
            })?;
        // In a container privdrop saved the file as root at start-up:
        // point at it only if it holds exactly the rules.
        if self.host.in_container && !c.saved(&self.data, self.catalogue) {
            return Ok(None);
        }
        Ok(Some((paths, local)))
    }

    fn input(
        &self,
        id: &CompanionId,
        r: &TemplateRequest,
    ) -> Result<ServiceInput, CompanionsError> {
        let path = |p: &Option<String>, f: &'static str| {
            p.as_deref()
                .map(HostPath::parse)
                .transpose()
                .map_err(bad(f))
        };
        let route = match r.route {
            TemplateRoute::Direct => compose::Route::Direct,
            TemplateRoute::Gluetun => compose::Route::Gluetun,
            TemplateRoute::ExistingGluetun => compose::Route::ExistingGluetun(
                ContainerName::parse(r.gluetun_container.as_deref().unwrap_or(""))
                    .map_err(bad("gluetun_container"))?,
            ),
        };
        if r.route != TemplateRoute::ExistingGluetun && r.gluetun_container.is_some() {
            return Err(CompanionsError::BadInput {
                field: Some("gluetun_container"),
                code: "bad_template_input",
            });
        }
        // A native install knows its own data folder, which a template
        // must never mount; in a container it's the container's path.
        // It fails closed on Unix. On Windows the folder is a drive path,
        // which no template's host folder (a `/` path) can name.
        let mut data = if self.host.in_container || cfg!(windows) {
            DataFolders::none()
        } else {
            DataFolders::none().with(
                DataFolder::from_running(&self.data)
                    .map_err(|_| CompanionsError::Internal("data_folder"))?,
            )
        };
        // In a container only you know the host folder behind `/data`:
        // without it no folder could be checked against the data, so the
        // template is refused (CMP-03). Natively it's checked as well.
        match r.data_dir.as_deref().filter(|d| !d.is_empty()) {
            Some(d) => data = data.with(DataFolder::parse(d).map_err(bad("data_dir"))?),
            None if self.host.in_container => {
                return Err(CompanionsError::BadInput {
                    field: Some("data_dir"),
                    code: DATA_DIR_REQUIRED,
                });
            }
            None => {}
        }
        Ok(ServiceInput {
            puid: Puid::parse(&r.puid).map_err(bad("puid"))?,
            pgid: Pgid::parse(&r.pgid).map_err(bad("pgid"))?,
            network: NetworkName::parse(&r.network).map_err(bad("network"))?,
            route,
            paths: Paths {
                config: path(&r.config_dir, "config_dir")?,
                downloads: path(&r.downloads, "downloads")?,
            },
            publish: Vec::new(),
            data,
            taken: self.taken(id)?,
            files: self.files()?,
            // Set by `template` for an Unraid template with gluetun.
            gluetun_paths: None,
        })
    }

    /// The folders other companions' templates mount (their
    /// [`guided::folders_key`] rows), which this one's may not overlap
    /// (CMP-03). Its own are left out, so it can be built again with the
    /// same folders. A line that no longer parses is skipped. Blocking.
    fn taken(&self, id: &CompanionId) -> Result<Vec<HostPath>, CompanionsError> {
        let own = guided::folders_key(id);
        self.folders(|k| k.ends_with(".folders") && k != own && k != guided::FILES_FOLDERS_KEY)
    }

    /// The companion-files folders gluetun templates mount
    /// ([`guided::FILES_FOLDERS_KEY`]): no companion's folder may overlap
    /// one (CMP-03). Blocking.
    fn files(&self) -> Result<Vec<HostPath>, CompanionsError> {
        self.folders(|k| k == guided::FILES_FOLDERS_KEY)
    }

    /// The folders in the `companions.` rows `keep` picks. Read raw: the
    /// same prefix holds the sealed credential rows, which are blobs, and
    /// only text rows hold folders. Blocking.
    fn folders(&self, keep: impl Fn(&str) -> bool) -> Result<Vec<HostPath>, CompanionsError> {
        let rows = self
            .rows
            .0
            .lock()
            .map_err(|_| CompanionsError::Internal("store"))?
            .settings_with_prefix_raw(credentials::ROW_PREFIX)
            .map_err(|_| CompanionsError::Internal("store"))?;
        Ok(rows
            .iter()
            .filter(|(k, _)| keep(k))
            .filter_map(|(_, v)| v.as_ref().ok())
            .flat_map(|v| v.lines())
            .filter_map(|l| HostPath::parse(l).ok())
            .collect())
    }

    /// Keeps the settings and downloads folders of `id`'s template, once
    /// it's built, for [`Service::taken`], and its gluetun companion-files
    /// folder for [`Service::files`]. Each adds to what's kept: a container
    /// built from an earlier template may still mount its folders, so they
    /// stay taken until the companion is removed or forgotten. Blocking.
    fn remember(&self, id: &CompanionId, input: &ServiceInput) -> Result<(), CompanionsError> {
        let mounts = [&input.paths.config, &input.paths.downloads];
        let files = input.gluetun_paths.as_ref().map(|g| &g.companions);
        let mut s = self
            .rows
            .0
            .lock()
            .map_err(|_| CompanionsError::Internal("store"))?;
        let mut add = |key: &str, new: Vec<&HostPath>| -> Result<(), lodestar_store::Error> {
            if new.is_empty() {
                return Ok(());
            }
            let mut lines: Vec<String> = s
                .setting_text(key)?
                .map(|t| t.lines().map(str::to_owned).collect())
                .unwrap_or_default();
            for f in new {
                if !lines.iter().any(|l| l == f.as_str()) {
                    lines.push(f.as_str().to_owned());
                }
            }
            s.update_settings_text(&[(key, &lines.join("\n"))], &[])
        };
        add(
            &guided::folders_key(id),
            mounts.into_iter().flatten().collect(),
        )
        .and_then(|()| add(guided::FILES_FOLDERS_KEY, files.into_iter().collect()))
        .map_err(|_| CompanionsError::Internal("store"))
    }
}

impl Service {
    /// The downloads folder an install of `id` saves to (CMP-02), as the
    /// row's new value: for a native qBittorrent, `given`, checked as every
    /// start checks it; required at its first install, and an update
    /// keeps the saved one when none is given. `None`: nothing to save.
    /// A companion that downloads nothing refuses one. Blocking.
    fn downloads_for(
        &self,
        id: &CompanionId,
        given: Option<&str>,
    ) -> Result<Option<String>, CompanionsError> {
        // One that can't be installed here (a container, Windows' guided
        // install, no pin) is asked for no folder: the manager refuses it
        // for its own reason, as before.
        self.downloads_check(id, given, self.manager.offer(id).is_ok())
    }

    /// [`Service::downloads_for`]'s rule ([`downloads_rule`]). Blocking.
    fn downloads_check(
        &self,
        id: &CompanionId,
        given: Option<&str>,
        installable: bool,
    ) -> Result<Option<String>, CompanionsError> {
        downloads_rule(&self.rows.0, &self.data, id, given, installable).map_err(|code| {
            CompanionsError::BadInput {
                field: Some("downloads"),
                code,
            }
        })
    }

    /// [`save_downloads`] over this service's store. Blocking.
    fn save_downloads(
        &self,
        id: &CompanionId,
        folder: Option<&str>,
    ) -> Result<Option<String>, CompanionsError> {
        save_downloads(&self.rows.0, id, folder).map_err(|()| CompanionsError::Internal("store"))
    }
}

/// The downloads folder an install of `id` saves (CMP-02), or the code
/// it's refused with (`field: downloads`). Only a native qBittorrent
/// takes one: an existing folder outside Lodestar's data folder `data`
/// and outside its own folder, which a removal deletes, checked as each
/// start checks it ([`check_downloads`]) and returned as its real path.
/// A first install needs one; an update keeps the saved one unless
/// another is given. One that can't be installed here (`!installable`:
/// a container, Windows' guided install, no pin) is asked for none, so
/// the manager refuses it for its own reason. Blocking.
pub(crate) fn downloads_rule(
    store: &Mutex<Store>,
    data: &Path,
    id: &CompanionId,
    given: Option<&str>,
    installable: bool,
) -> Result<Option<String>, &'static str> {
    let given = given.map(str::trim).filter(|d| !d.is_empty());
    if id.as_str() != configure::qbittorrent::ID {
        return match given {
            Some(_) => Err("takes_no_downloads"),
            None => Ok(None),
        };
    }
    if !installable {
        return Ok(None);
    }
    let Some(folder) = given else {
        return match downloads_row(store, id) {
            Some(_) => Ok(None),
            None => Err("downloads_required"),
        };
    };
    HostPath::parse(folder).map_err(|_| "bad_downloads")?;
    let real = check_downloads(data, id, Path::new(folder)).map_err(|e| match e {
        LimitsError::DownloadsOverlapData => "downloads_overlap_data",
        LimitsError::DownloadsInsideCompanion => "downloads_inside_companion",
        LimitsError::DownloadsHome => "bad_downloads",
        _ => "downloads_not_found",
    })?;
    // Saved as the start will grant it, through any link; still a path
    // qBittorrent's save path takes.
    let real = real
        .to_str()
        .filter(|r| HostPath::parse(r).is_ok())
        .ok_or("bad_downloads")?;
    // Lodestar's process has the companion's own limits on what it may
    // write (the systemd unit's read-only file system, permissions), so a
    // folder it can't write would fail every download (second read, B1).
    if !writable(Path::new(real)) {
        return Err("downloads_not_writable");
    }
    Ok(Some(real.to_owned()))
}

/// Whether the disk is read-only for this process, as the packaged Linux
/// service's is (`ProtectSystem=strict`): the root and `/var` both. The root
/// alone isn't enough, because some systems always mount theirs that way and
/// keep what can be written under `/var`. Decided by what this process sees,
/// not by who started it. A mount that can't be read counts as writable:
/// this only says more ahead of the folder's own check. Blocking.
fn disk_read_only(mounted: impl Fn(&Path) -> Option<bool>) -> bool {
    ["/", "/var"]
        .iter()
        .all(|p| mounted(Path::new(p)) == Some(true))
}

/// Whether the file system at `path` is read-only as it's mounted here.
#[cfg(target_os = "linux")]
fn mounted_read_only(path: &Path) -> Option<bool> {
    let flags = rustix::fs::statvfs(path).ok()?.f_flag;
    Some(flags.contains(rustix::fs::StatVfsMountFlags::RDONLY))
}

#[cfg(not(target_os = "linux"))]
fn mounted_read_only(_: &Path) -> Option<bool> {
    None
}

/// Whether this process can create a file in `dir`: one it creates and
/// deletes at once. Blocking.
fn writable(dir: &Path) -> bool {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    let probe = dir.join(format!(
        ".lodestar-write-check-{}-{nanos}",
        std::process::id()
    ));
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
    {
        Ok(f) => {
            drop(f);
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

/// Saves `folder` as `id`'s downloads folder (`None` clears it), and
/// returns what was there. Blocking.
pub(crate) fn save_downloads(
    store: &Mutex<Store>,
    id: &CompanionId,
    folder: Option<&str>,
) -> Result<Option<String>, ()> {
    let key = guided::downloads_key(id);
    let mut s = store.lock().map_err(|_| ())?;
    let before = s.setting_text(&key).map_err(|_| ())?;
    match folder {
        Some(f) => s.update_settings_text(&[(&key, f)], &[]),
        None => s.update_settings_text(&[], &[&key]),
    }
    .map_err(|_| ())?;
    Ok(before)
}

/// A template asked for in a container without Lodestar's host data
/// folder (CMP-03).
pub const DATA_DIR_REQUIRED: &str = "data_dir_required";

/// The sandbox a companion runs in, as the API shows it: a level and a
/// reason from the API's closed set.
fn level_dto(l: Level) -> SandboxLevel {
    match l {
        Level::Full => SandboxLevel::Full,
        Level::Partial => SandboxLevel::Partial,
        Level::None => SandboxLevel::None,
    }
}

fn level_back(l: SandboxLevel) -> Level {
    match l {
        SandboxLevel::Full => Level::Full,
        SandboxLevel::Partial => Level::Partial,
        SandboxLevel::None => Level::None,
    }
}

fn sandbox_dto(s: Sandboxed) -> CompanionSandbox {
    let level = level_dto(s.level);
    let reason = match s.reason {
        "landlock" => SandboxReason::Landlock,
        "landlock_unix_sockets" => SandboxReason::LandlockUnixSockets,
        "landlock_no_scopes" => SandboxReason::LandlockNoScopes,
        "landlock_old_abi" => SandboxReason::LandlockOldAbi,
        "landlock_unavailable" => SandboxReason::LandlockUnavailable,
        "no_safe_wrapper" => SandboxReason::NoSafeWrapper,
        "unsupported_platform" => SandboxReason::UnsupportedPlatform,
        _ => SandboxReason::Unknown,
    };
    CompanionSandbox { level, reason }
}

impl CompanionsApi for Service {
    fn list(&self) -> lodestar_api::ops::BoxFuture<'_, Result<Vec<Companion>, CompanionsError>> {
        Box::pin(self.off(|s| s.catalogue.entries().iter().map(|e| s.row(e)).collect()))
    }

    fn get(
        &self,
        id: String,
    ) -> lodestar_api::ops::BoxFuture<'_, Result<Companion, CompanionsError>> {
        Box::pin(async move {
            let e = self.entry(&id)?;
            self.off(move |s| s.row(e)).await
        })
    }

    fn offer(
        &self,
        id: String,
    ) -> lodestar_api::ops::BoxFuture<'_, Result<InstallOffer, CompanionsError>> {
        Box::pin(async move {
            let e = self.entry(&id)?;
            let (o, disk_read_only) = self
                .off(move |s| {
                    let o = s.manager.offer(&e.id).map_err(refused)?;
                    Ok((o, disk_read_only(s.mounted)))
                })
                .await?;
            Ok(InstallOffer {
                disk_read_only,
                id: o.id.as_str().to_owned(),
                licence: o.licence,
                name: o.name,
                replaces: o.replaces.map(|v| v.as_str().to_owned()),
                sandbox: sandbox_dto(o.sandbox),
                sha256: o.sha256.to_hex(),
                size_bytes: o.size,
                version: o.version.as_str().to_owned(),
            })
        })
    }

    fn install(
        &self,
        id: String,
        version: String,
        sha256: String,
        downloads: Option<String>,
        accept_unsandboxed: bool,
    ) -> lodestar_api::ops::BoxFuture<'_, Result<Companion, CompanionsError>> {
        Box::pin(async move {
            let e = self.entry(&id)?;
            let token = InstallToken {
                id: e.id.clone(),
                version: Version::parse(&version).map_err(|_| CompanionsError::Mismatch)?,
                sha256: Sha256::parse_hex(&sha256).map_err(|_| CompanionsError::Mismatch)?,
                accept_unsandboxed,
            };
            // A companion that hands over to settings (qBittorrent, and
            // Prowlarr since CMP-05): held through the install, its
            // hand-over and any undo, so no guided
            // step runs meanwhile, and the check below is made under it
            // (#679's review, Important 1). It's held by the task that runs
            // the install, which a dropped request doesn't stop, so it's
            // never let go while the install still runs.
            let one = if hands_over_to_settings(&e.id) {
                Some(
                    self.changing
                        .clone()
                        .try_lock_owned()
                        .map_err(|_| CompanionsError::Refused("busy"))?,
                )
            } else {
                None
            };
            // One you added and confirmed is yours: an install would take
            // over its Integrations entry (#674's self-review B1). Forget
            // it first, as the guided steps refuse one Lodestar installed.
            if self.off(move |s| s.added(&e.id)).await? {
                return Err(CompanionsError::Refused("already_added"));
            }
            // Its downloads folder, saved before it's installed so its first
            // start and configuration use it, and put back if the install
            // fails (CMP-02).
            let before = self
                .off(
                    move |s| match s.downloads_for(&e.id, downloads.as_deref())? {
                        Some(folder) => s.save_downloads(&e.id, Some(&folder)).map(Some),
                        None => Ok(None),
                    },
                )
                .await?;
            let manager = self.manager.clone();
            #[cfg(test)]
            let park = self.park.clone();
            let (store, id) = (self.rows.0.clone(), e.id.clone());
            let installed = tokio::spawn(async move {
                let _one = one;
                #[cfg(test)]
                if let Some(p) = park {
                    p.0.notify_one();
                    p.1.notified().await;
                }
                // A failed install puts the earlier folder back while it
                // still holds this companion's lock, so another install
                // can't save its own in between (second read, I1), and
                // even when the request was dropped. An update has it back
                // before the earlier version starts again; any other failure,
                // here.
                let undone = before.map(|previous| put_back(store, id, previous));
                let installed = manager.install_or(&token, undone.clone()).await;
                if installed.is_err()
                    && let Some(undone) = undone
                {
                    let _ = tokio::task::spawn_blocking(move || undone()).await;
                }
                installed
            })
            .await
            .map_err(|_| CompanionsError::Internal("panicked"))?;
            if let Err(err) = installed {
                return Err(refused(err));
            }
            self.off(move |s| s.row(e)).await
        })
    }

    fn removal(
        &self,
        id: String,
    ) -> lodestar_api::ops::BoxFuture<'_, Result<RemovalPlan, CompanionsError>> {
        Box::pin(async move {
            let e = self.entry(&id)?;
            let (r, kept) = self
                .off(move |s| {
                    let r = s.manager.removal(&e.id).map_err(refused)?;
                    Ok((r, downloads_row(&s.rows.0, &e.id)))
                })
                .await?;
            Ok(plan(e, &r.rows, false, kept.as_deref()))
        })
    }

    fn remove(
        &self,
        id: String,
    ) -> lodestar_api::ops::BoxFuture<'_, Result<RemovalPlan, CompanionsError>> {
        Box::pin(async move {
            let e = self.entry(&id)?;
            // Read first: the removal clears the row (the folder stays).
            let kept = self
                .off(move |s| Ok(downloads_row(&s.rows.0, &e.id)))
                .await?;
            let r = self.manager.remove(&e.id).await.map_err(refused)?;
            Ok(plan(e, &r.rows, true, kept.as_deref()))
        })
    }

    fn restart(
        &self,
        id: String,
        accept: Option<SandboxLevel>,
    ) -> lodestar_api::ops::BoxFuture<'_, Result<(), CompanionsError>> {
        Box::pin(async move {
            let e = self.entry(&id)?;
            self.ours(e).await?;
            // The level you were shown is recorded first; the restart then
            // starts it at that level or above (X-companion-sandbox-start).
            if let Some(level) = accept {
                self.live.accept_sandbox(&e.id, level_back(level)).await?;
            }
            self.live.restart(&e.id).await
        })
    }

    fn set_egress(
        &self,
        id: String,
        egress: lodestar_api::dto::ops::EgressSetting,
    ) -> lodestar_api::ops::BoxFuture<'_, Result<CompanionEgressChanged, CompanionsError>> {
        Box::pin(async move {
            let e = self.entry(&id)?;
            if plugin_for(&e.id).is_none() {
                return Err(CompanionsError::Refused("takes_no_route"));
            }
            // The API checked it as a source's route; the pipeline's form
            // is what's saved, and it must read back as itself, so a start
            // never finds it unreadable.
            let bad = || CompanionsError::BadInput {
                field: Some("egress.proxy"),
                code: "invalid_egress",
            };
            let setting = crate::ops::egress_back(egress).map_err(|e| match e {
                lodestar_api::ops::OpsError::RouteUnavailable => {
                    CompanionsError::Refused("route_unavailable")
                }
                _ => bad(),
            })?;
            if EgressSetting::decode(&setting.encode()).as_ref() != Some(&setting) {
                return Err(bad());
            }
            // A route it can't follow would only hold it stopped
            // (`cant_follow_route` at its start), never run it direct:
            // refused here, before anything is saved.
            let kind = match setting {
                EgressSetting::Direct => RouteKind::Direct,
                EgressSetting::Socks5(_) => RouteKind::Socks5,
            };
            if !lodestar_companions::supervise::egress::Follows::of(&e.id).can(kind) {
                return Err(CompanionsError::Refused("cant_follow_route"));
            }
            // Held until the restart has claimed it (or was refused), so a
            // second change sees that restart as `busy` and saves nothing.
            let _one = self.routing.lock().await;
            if self.live.busy(&e.id) {
                return Err(CompanionsError::Refused("busy"));
            }
            self.ours(e).await?;
            let saved = setting.clone();
            let before = self.off(move |s| s.save_egress(&e.id, &saved)).await?;
            // Saved: from here the answer says whether the restart that
            // applies it began. When it didn't, it's used at the next start.
            let not_restarted = match self.live.restart(&e.id).await {
                Ok(()) => None,
                // Removed since the check above: its route goes back to
                // what it was, and the change is refused as if it had come
                // after the removal.
                Err(CompanionsError::Refused("not_installed")) => {
                    self.off(move |s| s.restore_egress(&e.id, before.as_deref()))
                        .await?;
                    return Err(CompanionsError::Refused("not_installed"));
                }
                Err(CompanionsError::Refused(code)) => Some(code),
                Err(_) => Some("restart_failed"),
            };
            Ok(CompanionEgressChanged {
                egress: CompanionEgress {
                    from: EgressFrom::Saved,
                    setting: Some(crate::ops::egress_setting(&setting)),
                },
                id: e.id.as_str().to_owned(),
                not_restarted: not_restarted.map(str::to_owned),
                restarting: not_restarted.is_none(),
            })
        })
    }

    fn set_login(
        &self,
        id: String,
        ask: LoginAsk,
    ) -> lodestar_api::ops::BoxFuture<'_, Result<CompanionLoginChanged, CompanionsError>> {
        Box::pin(async move {
            let e = self.with_login(&id).await?;
            let applied = self.live.set_login(&e.id, ask).await?;
            Ok(CompanionLoginChanged {
                applied,
                ask,
                id: e.id.as_str().to_owned(),
            })
        })
    }

    fn use_lodestar_login(
        &self,
        id: String,
    ) -> lodestar_api::ops::BoxFuture<'_, Result<(), CompanionsError>> {
        Box::pin(async move {
            let e = self.with_login(&id).await?;
            self.live.use_lodestar_login(&e.id).await
        })
    }

    fn logs(
        &self,
        id: String,
    ) -> lodestar_api::ops::BoxFuture<'_, Result<Vec<String>, CompanionsError>> {
        Box::pin(async move {
            let e = self.entry(&id)?;
            self.off(move |s| {
                // An install undone because its first start failed: what it
                // said is kept until it's started again, and may say why.
                let undone = s
                    .manager
                    .not_configured(&e.id)
                    .is_some_and(|c| START_CODES.contains(&c));
                if !undone && !s.installed(&e.id)? {
                    return Err(CompanionsError::Refused("not_installed"));
                }
                let lines = s.live.logs(&e.id)?;
                // Redacted again with its own credentials, whatever the
                // ring did (plan CMP-6).
                let mut secrets = Vec::new();
                for f in s.stored(&e.id)? {
                    secrets.extend(s.open(&e.id, f)?);
                }
                let r = Redactor::new(&secrets);
                Ok(lines.iter().map(|l| r.redact(l)).collect())
            })
            .await
        })
    }

    fn template(
        &self,
        id: String,
        request: TemplateRequest,
    ) -> lodestar_api::ops::BoxFuture<'_, Result<CompanionTemplate, CompanionsError>> {
        Box::pin(async move {
            let e = self.entry(&id)?;
            let kind = request.kind;
            self.off(move |s| {
                // One template at a time from the folder check to the save,
                // so two built at once can't both take the same folder.
                static TEMPLATING: std::sync::Mutex<()> = std::sync::Mutex::new(());
                let _one = TEMPLATING.lock().unwrap_or_else(|e| e.into_inner());
                let mut input = s.input(&e.id, &request)?;
                // Unraid's gluetun template mounts the post-rules file
                // Lodestar saves; compose carries the rules inline.
                let with_gluetun =
                    e.id.as_str() == compose::GLUETUN || input.route == compose::Route::Gluetun;
                let files = if kind == TemplateKind::Unraid && with_gluetun {
                    s.companion_files(&request, &input)?
                } else {
                    None
                };
                input.gluetun_paths = files.as_ref().map(|(p, _)| p.clone());
                let generate = |input: &ServiceInput| -> Result<(Option<String>, Vec<UnraidFile>), TemplateError> {
                    Ok(match kind {
                        TemplateKind::Compose => {
                            let text = if s.host.in_container {
                                compose::compose(s.catalogue, &e.id, input)?
                            } else {
                                compose::compose_native(s.catalogue, &e.id, input)?
                            };
                            (Some(text), Vec::new())
                        }
                        TemplateKind::Unraid => (
                            None,
                            unraid::unraid(s.catalogue, &e.id, input)?
                                .into_iter()
                                .map(|t| UnraidFile {
                                    add_container_path: t.add_container_path(),
                                    fields: t
                                        .fields
                                        .into_iter()
                                        .map(|(label, value)| UnraidField { label, value })
                                        .collect(),
                                    file_name: t.file_name,
                                    xml: t.xml,
                                })
                                .collect(),
                        ),
                    })
                };
                let run = |input: &ServiceInput| {
                    generate(input).map_err(|err| {
                        let path = folder_rule(err).then(|| blame(input, err, generate));
                        template_error(err, path)
                    })
                };
                let (mut compose, mut unraid) = run(&input)?;
                // Natively, only once the template is good: nothing is
                // written for a refused one. A file holding something else
                // is left alone, and you save the rules yourself.
                if let Some((_, local)) = &files
                    && !s.host.in_container
                    && !save_native(local, &s.data)?
                {
                    input.gluetun_paths = None;
                    (compose, unraid) = run(&input)?;
                }
                // Only a template that's built: another companion's may not
                // be given these folders now (CMP-03).
                s.remember(&e.id, &input)?;
                Ok(CompanionTemplate {
                    compose,
                    id: e.id.as_str().to_owned(),
                    kind,
                    unraid,
                })
            })
            .await
        })
    }

    fn reveal(
        &self,
        id: String,
        name: String,
    ) -> lodestar_api::ops::BoxFuture<'_, Result<Revealed, CompanionsError>> {
        Box::pin(async move {
            let e = self.entry(&id)?;
            let f = field(&name)?;
            if !fields_of(&e.id).contains(&f) {
                return Err(CompanionsError::NoCredential);
            }
            // Q5 is about generated credentials: only a companion Lodestar
            // installed has one. A pasted key or temporary password (a
            // guided or detected companion) is never shown again.
            let secret = self
                .off(move |s| {
                    let shown = s.revealable(&e.id, f)?;
                    // You've now been shown the login: its notice goes.
                    if shown.is_some() && f == Field::WebUiPassword {
                        s.rows
                            .note(
                                &lodestar_companions::manager::login_changed_key(&e.id),
                                None,
                            )
                            .map_err(|_| CompanionsError::Internal("store"))?;
                    }
                    Ok(shown)
                })
                .await?
                .ok_or(CompanionsError::NoCredential)?;
            Ok(Revealed {
                id: e.id.as_str(),
                field: f.as_str(),
                value: secret.expose().to_owned(),
            })
        })
    }

    fn regenerate(
        &self,
        id: String,
        name: String,
    ) -> lodestar_api::ops::BoxFuture<'_, Result<(), CompanionsError>> {
        Box::pin(async move {
            let e = self.entry(&id)?;
            let f = field(&name)?;
            if !fields_of(&e.id).contains(&f) {
                return Err(CompanionsError::NoCredential);
            }
            // #653's L4: a credential of a companion you added (even one
            // Lodestar generated, a guided qBittorrent's) is never rotated
            // here. Rotating it without setting it on the companion and
            // saving it in Integrations in the same step would leave the
            // stored password matching neither.
            self.ours(e).await?;
            if !self.off(move |s| s.listed(&e.id, true)).await?.contains(&f) {
                return Err(CompanionsError::NoCredential);
            }
            self.live.regenerate(&e.id, f).await
        })
    }
}

/// What a removal deletes: the folder, relative to the data folder, and
/// each credential row.
fn plan(e: &Entry, rows: &[String], removed: bool, kept: Option<&Path>) -> RemovalPlan {
    let mut deletes = vec![RemovalItem {
        kind: RemovalItemKind::Folder,
        name: format!("companions/{}", e.id),
    }];
    deletes.extend(rows.iter().map(|r| RemovalItem {
        kind: RemovalItemKind::Setting,
        name: r.clone(),
    }));
    // Its downloads folder lies outside the companion's folder (CMP-02):
    // named so you know it stays.
    deletes.extend(kept.map(|k| RemovalItem {
        kind: RemovalItemKind::Kept,
        name: k.display().to_string(),
    }));
    RemovalPlan {
        deletes,
        id: e.id.as_str().to_owned(),
        removed,
    }
}

// ─── gluetun's post-rules file (X-gluetun-templates-hostfile) ───────────

/// Where a containerised Lodestar sees its companion-files folder.
pub(crate) const CONTAINER_COMPANIONS: &str = "/companions";

/// Whether privdrop saved the rules in the companion-files folder `root`.
/// The container's side of the companion-files folder: where it's
/// mounted, the mount table, and who owns what privdrop saved there.
struct Container {
    root: PathBuf,
    // Read only on Unix, where the mount check runs.
    #[cfg_attr(not(unix), allow(dead_code))]
    mountinfo: String,
    owner: u32,
}

impl Container {
    /// This container: `/companions`, its live mount table, and root. An
    /// unreadable table is empty, which refuses.
    fn live() -> Container {
        Container {
            root: PathBuf::from(CONTAINER_COMPANIONS),
            #[cfg(unix)]
            mountinfo: post_rules::read_mountinfo(),
            #[cfg(not(unix))]
            mountinfo: String::new(),
            owner: 0,
        }
    }

    /// The rules privdrop saved there can be used: see [`container_saved`].
    fn saved(&self, data: &Path, catalogue: &Catalogue) -> bool {
        #[cfg(unix)]
        return container_saved(
            &self.root,
            data,
            &companion_names(catalogue),
            &self.mountinfo,
            self.owner,
        );
        #[cfg(not(unix))]
        {
            let _ = (data, catalogue, self.owner);
            false
        }
    }
}

/// The catalogue's companions by their container (and appdata folder)
/// names.
#[cfg(unix)]
pub(crate) fn companion_names(catalogue: &Catalogue) -> Vec<&str> {
    catalogue
        .entries()
        .iter()
        .filter_map(|e| e.container.as_ref().map(|k| k.name().as_str()))
        .collect()
}

/// In a container: the rules privdrop saved in the companion-files folder
/// `root` can be used: it's a mount apart from the data folder and every
/// other folder mounted here (`mountinfo`), and the file is exact and
/// `owner`'s (root in production), in folders only `owner` can write.
#[cfg(unix)]
fn container_saved(root: &Path, data: &Path, names: &[&str], mountinfo: &str, owner: u32) -> bool {
    post_rules::mounts_apart(mountinfo, root, data, names).is_ok()
        && post_rules::saved_by(root, owner)
}

/// Natively: saves the rules in the companion-files folder `local`, never
/// in the data folder `data`. `false` when a file holding something else is
/// there.
fn save_native(local: &Path, data: &Path) -> Result<bool, CompanionsError> {
    #[cfg(unix)]
    {
        use post_rules::NativeError;
        post_rules::save_native(local, data).map_err(|e| CompanionsError::BadInput {
            field: Some("companions_dir"),
            code: match e {
                NativeError::Link => "companions_dir_link",
                NativeError::Data => "inside_data_folder",
                NativeError::Shared => "companions_dir_shared",
                NativeError::Unwritable => "companions_dir_unwritable",
            },
        })
    }
    #[cfg(not(unix))]
    {
        let _ = (local, data);
        Ok(false)
    }
}

/// gluetun's post-rules in a companion-files folder,
/// `<folder>/gluetun/post-rules.txt`, read and written through directory
/// descriptors: every open is `O_NOFOLLOW`, so a link anywhere below the
/// folder is never followed, and nothing is reached by a path twice.
///
/// In a container, privdrop writes the file as root at start-up, in a
/// root-owned `gluetun` folder, so Lodestar, once it has dropped root, can
/// only read it: nothing it runs can change what gluetun runs as root.
/// Natively, Lodestar writes it as its own user, and never over a file
/// that holds something else.
#[cfg(unix)]
pub(crate) mod post_rules {
    use std::ffi::CStr;
    use std::io::{Read, Write};
    use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
    use std::path::Path;

    use lodestar_companions::compose::GLUETUN_POST_RULES as RULES;
    use rustix::fs::{AtFlags, FileType, Mode, OFlags};
    use rustix::io::Errno;

    pub(crate) const GLUETUN: &CStr = c"gluetun";
    pub(crate) const FILE: &CStr = c"post-rules.txt";
    const DIR: OFlags = OFlags::RDONLY
        .union(OFlags::DIRECTORY)
        .union(OFlags::NOFOLLOW)
        .union(OFlags::CLOEXEC);
    /// The most read of an existing file: a little above the rules.
    const CAP: u64 = RULES.len() as u64 + 1024;

    /// Whether a folder (or file) with this status can't be changed by
    /// anyone but `owner`: theirs, with no write bit for group or others.
    /// Any other user who could write a folder could swap what's in it.
    pub(crate) fn locked(st: &rustix::fs::Stat, owner: u32) -> bool {
        st.st_uid == owner && st.st_mode & 0o022 == 0
    }

    /// What an existing file holds.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(crate) enum Found {
        /// Exactly the rules, in a regular file.
        Rules,
        /// Nothing there.
        Missing,
        /// Anything else: other bytes, too large, a link, not a file.
        Other,
    }

    /// Opens `path` as a folder, refusing a link at its last component.
    pub(crate) fn open_dir(path: &Path) -> Result<OwnedFd, Errno> {
        rustix::fs::open(path, DIR, Mode::empty())
    }

    /// Opens `name` in `at` as a folder, refusing a link.
    pub(crate) fn open_dir_at(at: BorrowedFd<'_>, name: &CStr) -> Result<OwnedFd, Errno> {
        rustix::fs::openat(at, name, DIR, Mode::empty())
    }

    /// Opens `gluetun` in the companion-files folder `at`, creating it
    /// (mode 0755) when it's missing. `true` when it was created.
    pub(crate) fn gluetun_dir(at: BorrowedFd<'_>) -> Result<(OwnedFd, bool), Errno> {
        match open_dir_at(at, GLUETUN) {
            Ok(fd) => Ok((fd, false)),
            Err(Errno::NOENT) => {
                let created = match rustix::fs::mkdirat(at, GLUETUN, Mode::from_raw_mode(0o755)) {
                    Ok(()) => true,
                    // Made by someone else in between: never changed here.
                    Err(Errno::EXIST) => false,
                    Err(e) => return Err(e),
                };
                let fd = open_dir_at(at, GLUETUN)?;
                if created {
                    // Exactly 0755, whatever the umask.
                    rustix::fs::fchmod(&fd, Mode::from_raw_mode(0o755))?;
                }
                Ok((fd, created))
            }
            Err(e) => Err(e),
        }
    }

    /// What `post-rules.txt` in the `gluetun` folder `dir` holds.
    pub(crate) fn found(dir: BorrowedFd<'_>) -> Result<Found, Errno> {
        let fd = match rustix::fs::openat(
            dir,
            FILE,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
            Mode::empty(),
        ) {
            Ok(fd) => fd,
            Err(Errno::NOENT) => return Ok(Found::Missing),
            // A link, or something that can't be opened as a file.
            Err(Errno::LOOP | Errno::NXIO | Errno::ISDIR) => return Ok(Found::Other),
            Err(e) => return Err(e),
        };
        let st = rustix::fs::fstat(&fd)?;
        if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile || st.st_size as u64 > CAP {
            return Ok(Found::Other);
        }
        let mut bytes = Vec::with_capacity(RULES.len() + 1);
        std::fs::File::from(fd)
            .take(CAP + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| Errno::from_io_error(&e).unwrap_or(Errno::IO))?;
        Ok(if bytes == RULES.as_bytes() {
            Found::Rules
        } else {
            Found::Other
        })
    }

    /// Writes the rules as `post-rules.txt` in the `gluetun` folder `dir`:
    /// a new temporary file (`O_EXCL | O_NOFOLLOW`), mode 0644 whatever the
    /// umask, fsync, a rename over the old file (which replaces a link or a
    /// hard-linked file rather than writing through it), then an fsync of
    /// the folder. The temporary file is removed if anything fails.
    pub(crate) fn write(dir: BorrowedFd<'_>) -> Result<(), Errno> {
        let mut suffix = [0u8; 8];
        getrandom::fill(&mut suffix).map_err(|_| Errno::IO)?;
        let hex: String = suffix.iter().map(|b| format!("{b:02x}")).collect();
        let tmp = std::ffi::CString::new(format!(".post-rules.txt.{hex}.tmp"))
            .map_err(|_| Errno::INVAL)?;
        let fd = rustix::fs::openat(
            dir,
            &tmp,
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::from_raw_mode(0o644),
        )?;
        let result = (|| {
            rustix::fs::fchmod(&fd, Mode::from_raw_mode(0o644))?;
            let mut file = std::fs::File::from(fd);
            file.write_all(RULES.as_bytes())
                .and_then(|()| file.sync_all())
                .map_err(|e| Errno::from_io_error(&e).unwrap_or(Errno::IO))?;
            drop(file);
            rustix::fs::renameat(dir, &tmp, dir, FILE)
        })();
        if result.is_err() {
            let _ = rustix::fs::unlinkat(dir, &tmp, AtFlags::empty());
        }
        result?;
        // Best effort: the file is in place, so an error here would wrongly
        // say it isn't.
        let _ = rustix::fs::fsync(dir.as_fd());
        Ok(())
    }

    /// The rules are saved in the companion-files folder `root`: real
    /// folders (no link), the exact rules, and both folders and the file
    /// owned by `owner` and writable by no one else. Only then can't the
    /// process that reads it change it, or swap the folder gluetun mounts
    /// it from.
    pub(crate) fn saved_by(root: &Path, owner: u32) -> bool {
        let owned = |fd: BorrowedFd<'_>| rustix::fs::fstat(fd).is_ok_and(|st| locked(&st, owner));
        let Ok(r) = open_dir(root) else { return false };
        let Ok(g) = open_dir_at(r.as_fd(), GLUETUN) else {
            return false;
        };
        // Both folders: whoever can write the outer one can swap the inner.
        if !owned(r.as_fd()) || !owned(g.as_fd()) {
            return false;
        }
        // The file's own status, not a link's target.
        let Ok(f) = rustix::fs::statat(g.as_fd(), FILE, AtFlags::SYMLINK_NOFOLLOW) else {
            return false;
        };
        locked(&f, owner) && found(g.as_fd()) == Ok(Found::Rules)
    }

    /// Natively, as Lodestar's own user: saves the rules in the
    /// companion-files folder `root`, creating it (one level) and its
    /// `gluetun` folder when missing. `Ok(false)` when a file holding
    /// something else is there: it's left as it is, and you save the file
    /// yourself. Refuses a folder reached through a link: its parent must
    /// resolve to itself before anything is created.
    pub(crate) fn save_native(root: &Path, data: &Path) -> Result<bool, NativeError> {
        let parent = root.parent().ok_or(NativeError::Link)?;
        match std::fs::canonicalize(parent) {
            Ok(real) if real == parent => {}
            Ok(_) => return Err(NativeError::Link),
            Err(_) => return Err(NativeError::Unwritable),
        }
        // Never in the data folder, however it's reached: compare where
        // both really are, before anything is created.
        let data = std::fs::canonicalize(data).map_err(|_| NativeError::Data)?;
        if root.starts_with(&data) || data.starts_with(root) || parent.starts_with(&data) {
            return Err(NativeError::Data);
        }
        // The parent opened with no link anywhere on the way (Linux): the
        // check above and this open then name the same folder, and the
        // folder is made and opened in it.
        let name = root.file_name().ok_or(NativeError::Link)?;
        let link = |e: Errno| match e {
            Errno::LOOP | Errno::NOTDIR => NativeError::Link,
            _ => NativeError::Unwritable,
        };
        let at = open_no_links(parent).map_err(link)?;
        let created = match &at {
            Some(p) => rustix::fs::mkdirat(p, name, Mode::from_raw_mode(0o755)),
            None => rustix::fs::mkdir(root, Mode::from_raw_mode(0o755)),
        };
        let created = match created {
            Ok(()) => true,
            // Yours already, or someone else's: checked below, never changed.
            Err(Errno::EXIST) => false,
            Err(_) => return Err(NativeError::Unwritable),
        };
        let r = match &at {
            Some(p) => rustix::fs::openat(p, name, DIR, Mode::empty()),
            None => open_dir(root),
        }
        .map_err(link)?;
        if created {
            // Exactly 0755, whatever the umask (002 on many desktops would
            // leave it group-writable, and then refused below).
            rustix::fs::fchmod(&r, Mode::from_raw_mode(0o755))
                .map_err(|_| NativeError::Unwritable)?;
        }
        // Both folders yours (or root's) and writable by no one else:
        // another user who could write them could swap the file gluetun
        // runs as root. The outer one first, so nothing is made in it.
        let me = rustix::process::geteuid().as_raw();
        let safe = |fd: &OwnedFd| {
            let st = rustix::fs::fstat(fd).map_err(|_| NativeError::Unwritable)?;
            if locked(&st, me) || locked(&st, 0) {
                Ok(())
            } else {
                Err(NativeError::Shared)
            }
        };
        safe(&r)?;
        let (g, _) = gluetun_dir(r.as_fd()).map_err(|e| match e {
            Errno::LOOP | Errno::NOTDIR => NativeError::Link,
            _ => NativeError::Unwritable,
        })?;
        safe(&g)?;
        match found(g.as_fd()).map_err(|_| NativeError::Unwritable)? {
            Found::Rules => Ok(true),
            Found::Other => Ok(false),
            Found::Missing => write(g.as_fd())
                .map(|()| true)
                .map_err(|_| NativeError::Unwritable),
        }
    }

    /// Opens the folder `path` with no symbolic link anywhere on the way, as
    /// a companion's sandbox opens what it grants. `None` off Linux: the
    /// caller's own checks then stand alone.
    pub(crate) fn open_no_links(path: &Path) -> Result<Option<OwnedFd>, Errno> {
        #[cfg(target_os = "linux")]
        {
            lodestar_companions::supervise::limits_linux::open_no_links(path, true).map(Some)
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = path;
            Ok(None)
        }
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(crate) enum NativeError {
        /// The folder, or `gluetun` in it, is reached through a link.
        Link,
        /// It is, holds or sits in the data folder.
        Data,
        /// It, or `gluetun` in it, is another user's or others can write it.
        Shared,
        /// It can't be created, opened or written.
        Unwritable,
    }

    /// Where the mounts are (`/proc/self/mountinfo`), and how much of it
    /// is read: a longer table, or a longer line, is refused, not cut.
    pub(crate) const MOUNTINFO: &str = "/proc/self/mountinfo";

    /// The mount table as text. A name that isn't UTF-8 is replaced, not
    /// fatal: two different names can only read alike, which refuses. An
    /// unreadable table is empty, which refuses.
    pub(crate) fn read_mountinfo() -> String {
        std::fs::read(MOUNTINFO)
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default()
    }
    const MAX_LINES: usize = 4096;
    const MAX_LINE: usize = 8192;

    /// One mount: its device, the folder of that filesystem it shows
    /// (`root`), where it's mounted, and its type.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub(crate) struct Mount {
        pub dev: (u32, u32),
        pub root: Vec<String>,
        pub point: Vec<String>,
        pub fstype: String,
        /// For ZFS, the pool: its datasets each have a device of their own,
        /// so the pool says which hold the same files.
        pub pool: Option<String>,
    }

    /// Filesystems that never hold a user's folders.
    const PSEUDO: &[&str] = &[
        "proc",
        "sysfs",
        "tmpfs",
        "devtmpfs",
        "devpts",
        "mqueue",
        "cgroup",
        "cgroup2",
        "securityfs",
        "debugfs",
        "tracefs",
        "pstore",
        "bpf",
        "configfs",
        "fusectl",
        "hugetlbfs",
        "binfmt_misc",
        "autofs",
        "nsfs",
        "overlay",
        "shm",
        "ramfs",
    ];

    /// A path's components, `/a/b` → `["a", "b"]`; `None` unless absolute
    /// and clean (no empty, `.` or `..` component).
    fn components(p: &str) -> Option<Vec<String>> {
        let rest = p.strip_prefix('/')?;
        if rest.is_empty() {
            return Some(Vec::new());
        }
        let mut out = Vec::new();
        for c in rest.split('/') {
            if c.is_empty() || c == "." || c == ".." {
                return None;
            }
            out.push(c.to_owned());
        }
        Some(out)
    }

    /// mountinfo's escapes: `\NNN` (three octal digits) for a space, tab,
    /// newline or backslash. Any other backslash is malformed.
    fn unescape(field: &str) -> Option<String> {
        let b = field.as_bytes();
        let mut out = Vec::with_capacity(b.len());
        let mut i = 0;
        while i < b.len() {
            if b[i] == b'\\' {
                let digits = b.get(i + 1..i + 4)?;
                if !digits.iter().all(|d| (b'0'..=b'7').contains(d)) {
                    return None;
                }
                let v = u32::from(digits[0] - b'0') * 64
                    + u32::from(digits[1] - b'0') * 8
                    + u32::from(digits[2] - b'0');
                out.push(u8::try_from(v).ok()?);
                i += 4;
            } else {
                out.push(b[i]);
                i += 1;
            }
        }
        String::from_utf8(out).ok()
    }

    /// Parses mountinfo strictly: every line must have the ten-plus fields
    /// of proc(5), optional fields up to `-`, a `major:minor` device and
    /// clean absolute paths. Anything else refuses the whole table.
    pub(crate) fn parse_mountinfo(text: &str) -> Result<Vec<Mount>, String> {
        let mut out = Vec::new();
        for (n, line) in text.lines().enumerate() {
            if n >= MAX_LINES {
                return Err(format!("more than {MAX_LINES} mounts"));
            }
            if line.len() > MAX_LINE {
                return Err(format!("line {} is longer than {MAX_LINE} bytes", n + 1));
            }
            let bad = || format!("line {} isn't a mountinfo line", n + 1);
            let f: Vec<&str> = line.split(' ').collect();
            if f.len() < 10 {
                return Err(bad());
            }
            let sep = f[6..].iter().position(|x| *x == "-").ok_or_else(bad)? + 6;
            if f.len() < sep + 3 {
                return Err(bad());
            }
            let (major, minor) = f[2].split_once(':').ok_or_else(bad)?;
            let dev = (
                major.parse().map_err(|_| bad())?,
                minor.parse().map_err(|_| bad())?,
            );
            let path = |s: &str| unescape(s).as_deref().and_then(components);
            // An unlinked bind source shows its old path plus `//deleted`.
            let root_field = f[3].strip_suffix("//deleted").unwrap_or(f[3]);
            let mut root = path(root_field).ok_or_else(bad)?;
            let point = path(f[4]).ok_or_else(bad)?;
            let fstype = unescape(f[sep + 1]).ok_or_else(bad)?;
            // ZFS shows a root relative to the dataset (`cache/appdata`), not
            // the pool: put the dataset's path in the pool in front, so roots
            // compare as paths in the pool, as Unraid's shares show them.
            let mut pool = None;
            if fstype == "zfs" {
                let dataset = unescape(f[sep + 2]).ok_or_else(bad)?;
                let mut parts = dataset.split('/');
                pool = parts.next().filter(|p| !p.is_empty()).map(str::to_owned);
                if pool.is_none() {
                    return Err(bad());
                }
                let inner = components(&format!("/{}", parts.collect::<Vec<_>>().join("/")))
                    .ok_or_else(bad)?;
                root = inner.into_iter().chain(root).collect();
            }
            out.push(Mount {
                dev,
                root,
                point,
                fstype,
                pool,
            });
        }
        if out.is_empty() {
            return Err("the mount table is empty or couldn't be read".into());
        }
        Ok(out)
    }

    /// The mount `path` is on (the last, as later mounts cover earlier
    /// ones), and where `path` is in that mount's filesystem.
    fn locate<'a>(mounts: &'a [Mount], path: &[String]) -> Option<(&'a Mount, Vec<String>)> {
        // The longest mount point; of equal ones, the last listed (on top).
        let mut m: Option<&Mount> = None;
        for x in mounts.iter().filter(|x| path.starts_with(&x.point)) {
            if m.is_none_or(|m| x.point.len() >= m.point.len()) {
                m = Some(x);
            }
        }
        let m = m?;
        let mut at = m.root.clone();
        at.extend_from_slice(&path[m.point.len()..]);
        Some((m, at))
    }

    /// The same files: the same device; two ZFS datasets of one pool
    /// (each has its own device, and roots are in the pool); or one of them
    /// an Unraid user share (`fuse.shfs`), which shows every pool and disk
    /// under the same paths, so its device says nothing.
    fn same_files(a: &Mount, b: &Mount) -> bool {
        a.dev == b.dev
            || (a.pool.is_some() && a.pool == b.pool)
            || a.fstype == "fuse.shfs"
            || b.fstype == "fuse.shfs"
    }

    fn nested(a: &[String], b: &[String]) -> bool {
        a.starts_with(b) || b.starts_with(a)
    }

    /// A mount table for tests: the container's root, then one line per
    /// `(device, root, mount point, type)`.
    #[cfg(test)]
    pub(crate) fn fixture(mounts: &[(&str, &str, &Path, &str)]) -> String {
        let esc = |s: &str| s.replace('\\', "\\134").replace(' ', "\\040");
        let mut out = String::from("21 1 0:30 / / rw,relatime - overlay overlay rw\n");
        for (i, (dev, root, point, fstype)) in mounts.iter().enumerate() {
            out.push_str(&format!(
                "{} 21 {dev} {} {} rw,relatime shared:1 - {fstype} /dev/x rw\n",
                30 + i,
                esc(root),
                esc(&point.display().to_string())
            ));
        }
        out
    }

    /// Refuses the companion-files folder `companions` unless it is a
    /// mount of its own whose folder, on the host's filesystem, is apart
    /// from every other folder this container mounts: the data folder `data`
    /// and any other (a companion's), equal or nested either way, with
    /// nothing mounted inside it. Also refuses one in another companion's
    /// `appdata/<name>` (`names`) or in Lodestar's own. Anything it can't
    /// tell refuses: `Err((kind, why))`.
    pub(crate) fn mounts_apart(
        mountinfo: &str,
        companions: &Path,
        data: &Path,
        names: &[&str],
    ) -> Result<(), (&'static str, String)> {
        let mounts = parse_mountinfo(mountinfo).map_err(|why| ("mounts", why))?;
        // The configured paths, normalised: `/data/` and `//data` are
        // `/data`. mountinfo's own fields stay strict.
        let path = |p: &Path| {
            use std::path::Component;
            let bad = || ("mounts", format!("{} isn't a clean path", p.display()));
            let mut parts = p.components();
            if parts.next() != Some(Component::RootDir) {
                return Err(bad());
            }
            let mut out = Vec::new();
            for c in parts {
                match c {
                    Component::Normal(n) => out.push(n.to_str().ok_or_else(bad)?.to_owned()),
                    Component::CurDir => {}
                    _ => return Err(bad()),
                }
            }
            Ok(out)
        };
        let c = path(companions)?;
        let d = path(data)?;
        let own = mounts
            .iter()
            .rev()
            .find(|m| m.point == c)
            .ok_or(("mounts", "it isn't a mount of its own".to_owned()))?;
        if PSEUDO.contains(&own.fstype.as_str()) {
            return Err(("mounts", format!("it is a {} mount", own.fstype)));
        }
        // Nothing mounted inside it: gluetun's folder must be this one's.
        if mounts
            .iter()
            .any(|m| m.point.len() > c.len() && m.point.starts_with(&c))
        {
            return Err(("nested", "another folder is mounted inside it".into()));
        }
        let at = &own.root;
        let in_appdata = at.windows(2).any(|w| {
            w[0].eq_ignore_ascii_case("appdata")
                && (names.iter().any(|n| w[1].eq_ignore_ascii_case(n))
                    || ["lodestar", "lodestar-worker"]
                        .iter()
                        .any(|n| w[1].eq_ignore_ascii_case(n)))
        });
        if in_appdata {
            return Err((
                "nested",
                "it is inside Lodestar's or another companion's appdata folder".into(),
            ));
        }
        // The data folder, wherever it is mounted.
        let (dm, data_at) = locate(&mounts, &d)
            .ok_or(("mounts", "the data folder's mount isn't listed".to_owned()))?;
        if !PSEUDO.contains(&dm.fstype.as_str()) && same_files(own, dm) && nested(at, &data_at) {
            return Err((
                "nested",
                "it is, holds or sits in the data folder on the host".into(),
            ));
        }
        // Every other folder mounted here: a companion's, or anything else.
        for m in &mounts {
            if std::ptr::eq(m, own) || m.point.is_empty() || PSEUDO.contains(&m.fstype.as_str()) {
                continue;
            }
            if same_files(own, m) && nested(at, &m.root) {
                return Err((
                    "nested",
                    format!(
                        "it is, holds or sits in the folder mounted at /{}",
                        m.point.join("/").escape_default()
                    ),
                ));
            }
        }
        Ok(())
    }
}

/// The command line's manager over `store` and the compiled-in catalogue,
/// on Linux x86-64 and outside a container, wherever the test runs.
#[cfg(all(test, target_os = "linux"))]
pub(crate) fn test_manager(dir: &std::path::Path, store: Arc<Mutex<Store>>) -> Manager {
    let host = Host {
        platform: Some((
            lodestar_companions::catalogue::Platform::Linux,
            lodestar_companions::catalogue::Arch::X86_64,
        )),
        in_container: false,
    };
    let unwired = Arc::new(Unwired);
    manager_with(
        dir.to_path_buf(),
        store,
        lodestar_companions::builtin().unwrap(),
        host,
        unwired.clone(),
        unwired,
    )
    .unwrap()
    .0
}

/// A [`Service`] over `store` and the compiled-in catalogue, on Linux
/// x86-64, with nothing started: for the guided endpoints' tests.
#[cfg(test)]
pub(crate) fn test_service(
    dir: &std::path::Path,
    store: Arc<Mutex<Store>>,
    in_container: bool,
) -> Arc<Service> {
    let catalogue = lodestar_companions::builtin().unwrap();
    let host = Host {
        platform: Some((
            lodestar_companions::catalogue::Platform::Linux,
            lodestar_companions::catalogue::Arch::X86_64,
        )),
        in_container,
    };
    let unwired = Arc::new(Unwired);
    let (m, secrets) = manager_with(
        dir.to_path_buf(),
        store.clone(),
        catalogue,
        host,
        unwired.clone(),
        unwired,
    )
    .unwrap();
    Arc::new(Service {
        manager: Arc::new(m),
        catalogue,
        host,
        data: dir.to_path_buf(),
        secrets,
        rows: StoreRows(store),
        live: Arc::new(Unwired),
        crawl_interface: None,
        changing: Arc::default(),
        routing: Arc::default(),
        watched: Arc::default(),
        mounted: mounted_read_only,
        park: None,
    })
}

/// `service`, with a native install that pauses once it holds the lock:
/// it says so on `park.0` and waits for `park.1`.
#[cfg(test)]
pub(crate) fn parked_service(
    service: &Service,
    park: Arc<(tokio::sync::Notify, tokio::sync::Notify)>,
) -> Arc<Service> {
    Arc::new(Service {
        park: Some(park),
        ..service.clone_parts()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use lodestar_companions::credentials::generate;

    /// #692's review, B1: the binary marks every first install it may
    /// hand over (the trait's fail-safe yes), qBittorrent and the
    /// companions that are handed over later alike.
    #[test]
    fn every_first_install_is_marked() {
        let w = Wiring::default();
        for id in ["qbittorrent", "prowlarr", "flaresolverr"] {
            assert!(w.hands_over(&CompanionId::parse(id).unwrap()), "{id}");
        }
    }

    #[test]
    fn containers_are_recognised() {
        let only = |path: &'static str, body: &'static [u8]| {
            move |p: &str| (p == path).then(|| body.to_vec())
        };
        assert!(in_container(only("/.dockerenv", b"")));
        assert!(in_container(only("/run/.containerenv", b"")));
        assert!(in_container(only(
            "/proc/1/cgroup",
            b"12:pids:/docker/abc\n"
        )));
        assert!(in_container(only(
            "/proc/1/environ",
            b"PATH=/bin\0container=lxc\0"
        )));
        assert!(!in_container(only("/proc/1/cgroup", b"0::/\n")));
        assert!(!in_container(only("/proc/1/environ", b"PATH=/bin\0")));
    }

    fn store(dir: &std::path::Path) -> Arc<Mutex<Store>> {
        Arc::new(Mutex::new(
            Store::open(dir.join("db"), Default::default()).unwrap(),
        ))
    }

    const NATIVE: Host = Host {
        platform: Some((
            lodestar_companions::catalogue::Platform::Linux,
            lodestar_companions::catalogue::Arch::X86_64,
        )),
        in_container: false,
    };

    const CONTAINER: Host = Host {
        in_container: true,
        ..NATIVE
    };

    fn integrations() -> watch::Sender<crate::settings::integrations::Integrations> {
        watch::channel(Default::default()).0
    }

    /// #619's review (B1): a held companion lock turns companions off for
    /// the run instead of stopping serve.
    #[tokio::test]
    async fn a_held_lock_turns_companions_off() {
        let dir = tempfile::tempdir().unwrap();
        let cat = lodestar_companions::builtin().unwrap();
        let held = manager_on(dir.path().to_path_buf(), store(dir.path()), cat, NATIVE).unwrap();
        let tx = integrations();
        let got = start_with(
            dir.path().to_path_buf(),
            store(dir.path()),
            tx.subscribe(),
            cat,
            NATIVE,
            None,
        )
        .await;
        assert!(got.is_none());
        drop(held);
        let got = start_with(
            dir.path().to_path_buf(),
            store(dir.path()),
            tx.subscribe(),
            cat,
            NATIVE,
            None,
        )
        .await;
        assert!(got.is_some());
    }

    /// Recovery runs at serve start: an empty folder (a crash before
    /// `begun`) is tidied, and a folder holding files Lodestar has no
    /// record of is left as it is.
    #[tokio::test]
    async fn recovery_runs_at_start_and_spares_foreign_files() {
        let dir = tempfile::tempdir().unwrap();
        let cat = lodestar_companions::builtin().unwrap();
        let companions = dir.path().join("companions");
        std::fs::create_dir_all(companions.join("qbittorrent")).unwrap();
        let mine = companions.join("prowlarr").join("config.xml");
        std::fs::create_dir_all(mine.parent().unwrap()).unwrap();
        std::fs::write(&mine, b"<Config/>").unwrap();
        let tx = integrations();
        let got = start_with(
            dir.path().to_path_buf(),
            store(dir.path()),
            tx.subscribe(),
            cat,
            NATIVE,
            None,
        )
        .await;
        assert!(got.is_some());
        assert!(!companions.join("qbittorrent").exists());
        assert_eq!(std::fs::read(&mine).unwrap(), b"<Config/>");
    }

    /// The snapshot follows whether any download client is set up.
    #[tokio::test]
    async fn the_snapshot_follows_the_download_clients() {
        let dir = tempfile::tempdir().unwrap();
        let cat = lodestar_companions::builtin().unwrap();
        let tx = integrations();
        let c = start_with(
            dir.path().to_path_buf(),
            store(dir.path()),
            tx.subscribe(),
            cat,
            NATIVE,
            None,
        )
        .await
        .unwrap();
        let mut rx = c.snapshot.clone();
        assert!(!rx.borrow_and_update().download_clients);
        let client = serde_json::from_value(serde_json::json!({
            "id": "home",
            "name": "Home",
            "kind": "qbittorrent",
            "url": "http://127.0.0.1:8080/"
        }))
        .unwrap();
        tx.send_modify(|i| i.clients.push(client));
        let deadline = std::time::Duration::from_secs(10);
        tokio::time::timeout(deadline, rx.wait_for(|s| s.download_clients))
            .await
            .expect("the snapshot didn't follow the new client")
            .unwrap();
        tx.send_modify(|i| i.clients.clear());
        tokio::time::timeout(deadline, rx.wait_for(|s| !s.download_clients))
            .await
            .expect("the snapshot didn't follow the removed client")
            .unwrap();
    }

    #[test]
    fn rows_round_trip_and_forget_only_their_companion() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("db"), Default::default()).unwrap();
        let rows = StoreRows(Arc::new(Mutex::new(store)));
        let secrets = SecretStore::from_key(&[3u8; 32]);
        let qbt = CompanionId::parse("qbittorrent").unwrap();
        let prowlarr = CompanionId::parse("prowlarr").unwrap();
        let a = generate(
            &secrets,
            &CredentialKey::new(qbt.clone(), Field::WebUiPassword),
        )
        .unwrap();
        let b = generate(
            &secrets,
            &CredentialKey::new(prowlarr.clone(), Field::ApiKey),
        )
        .unwrap();
        rows.put(&a.row).unwrap();
        rows.put(&b.row).unwrap();
        assert_eq!(rows.get(&a.row.key).unwrap(), Some(a.row.value.clone()));
        rows.forget(&qbt).unwrap();
        assert_eq!(rows.get(&a.row.key).unwrap(), None);
        assert_eq!(rows.get(&b.row.key).unwrap(), Some(b.row.value));
    }

    /// The compiled-in catalogue. The binary can't load another (the
    /// `testing` feature stays out of it), so no test here installs: that's
    /// tested where the manager is. Only FlareSolverr still waits for its
    /// pins.
    fn pinned() -> &'static Catalogue {
        lodestar_companions::builtin().unwrap()
    }

    /// The supervisor CMP-5g hands in, as far as these tests need: its
    /// ring holds a line with the companion's own password in it.
    struct Ring(String);

    impl Live for Ring {
        fn restart<'a>(&'a self, _: &'a CompanionId) -> BoxFuture<'a, Result<(), CompanionsError>> {
            Box::pin(async { Ok(()) })
        }
        fn logs(&self, _: &CompanionId) -> Result<Vec<String>, CompanionsError> {
            Ok(vec![format!(
                "WebUI: signed in with {} from 127.0.0.1",
                self.0
            )])
        }
        fn regenerate<'a>(
            &'a self,
            _: &'a CompanionId,
            _: Field,
        ) -> BoxFuture<'a, Result<(), CompanionsError>> {
            Box::pin(async { Ok(()) })
        }
    }

    fn service(
        dir: &std::path::Path,
        catalogue: &'static Catalogue,
        host: Host,
        live: Arc<dyn Live>,
    ) -> Service {
        service_with(dir, catalogue, host, live, Arc::new(Unwired))
    }

    /// [`service`], whose manager starts with `run`.
    fn service_with(
        dir: &std::path::Path,
        catalogue: &'static Catalogue,
        host: Host,
        live: Arc<dyn Live>,
        run: Arc<dyn Run>,
    ) -> Service {
        let store = store(dir);
        let (m, secrets) = manager_with(
            dir.to_path_buf(),
            store.clone(),
            catalogue,
            host,
            run,
            Arc::new(Unwired),
        )
        .unwrap();
        Service {
            manager: Arc::new(m),
            catalogue,
            host,
            data: dir.to_path_buf(),
            secrets,
            rows: StoreRows(store),
            live,
            crawl_interface: None,
            changing: Arc::default(),
            routing: Arc::default(),
            watched: Arc::default(),
            mounted: mounted_read_only,
            park: None,
        }
    }

    /// Stores a generated credential for `id`, as an install would.
    fn stored(s: &Service, id: &str, f: Field) -> String {
        let key = CredentialKey::new(CompanionId::parse(id).unwrap(), f);
        let issued = generate(&s.secrets, &key).unwrap();
        s.rows.put(&issued.row).unwrap();
        issued.secret.expose().to_owned()
    }

    /// An install reaches the manager only with a well-formed token, and
    /// comes back with the manager's refusal; nothing is written.
    #[tokio::test]
    async fn an_install_passes_the_managers_refusal_through() {
        let dir = tempfile::tempdir().unwrap();
        let s = service(dir.path(), pinned(), NATIVE, Arc::new(Unwired));
        assert_eq!(
            s.offer("flaresolverr".into()).await,
            Err(CompanionsError::Refused("awaiting_pin"))
        );
        let got = s
            .install(
                "prowlarr".into(),
                "1.0.0".into(),
                "ab".repeat(32),
                None,
                false,
            )
            .await;
        // Not the version or the hash on offer: refused before any download.
        assert_eq!(got, Err(CompanionsError::Mismatch));
        assert!(!dir.path().join("companions/prowlarr").exists());
        for (v, sha) in [
            ("5.1.2", "nope".to_owned()),
            ("not a version!", "ab".repeat(32)),
        ] {
            assert_eq!(
                s.install("qbittorrent".into(), v.into(), sha, None, false)
                    .await,
                Err(CompanionsError::Mismatch)
            );
        }
        assert_eq!(
            s.install("nope".into(), "1".into(), "ab".repeat(32), None, false)
                .await,
            Err(CompanionsError::Unknown)
        );
    }

    /// The API's sandbox carries the manager's level, and every reason the
    /// manager can give maps to a named code of the API's closed set.
    #[test]
    fn the_sandbox_maps_onto_the_api() {
        for (level, want) in [
            (Level::Full, SandboxLevel::Full),
            (Level::Partial, SandboxLevel::Partial),
            (Level::None, SandboxLevel::None),
        ] {
            let got = sandbox_dto(Sandboxed {
                level,
                reason: "landlock",
            });
            assert_eq!(got.level, want);
        }
        for reason in lodestar_companions::supervise::limits::SANDBOX_REASONS {
            let got = sandbox_dto(Sandboxed {
                level: Level::None,
                reason,
            });
            assert_ne!(got.reason, SandboxReason::Unknown, "{reason}");
            assert_eq!(
                serde_json::to_value(got.reason).unwrap(),
                serde_json::Value::String(reason.to_owned())
            );
        }
        assert_eq!(
            sandbox_dto(Sandboxed {
                level: Level::None,
                reason: "something_else",
            })
            .reason,
            SandboxReason::Unknown
        );
    }

    #[test]
    fn manager_refusals_map_to_api_codes() {
        assert_eq!(
            refused(Refusal::Confirmation.into()),
            CompanionsError::Mismatch
        );
        assert_eq!(refused(Refusal::Unknown.into()), CompanionsError::Unknown);
        assert_eq!(
            refused(Refusal::Busy.into()),
            CompanionsError::Refused("busy")
        );
        assert_eq!(
            refused(ManagerError::Step {
                step: "start",
                code: "not_wired"
            }),
            CompanionsError::Refused("not_wired")
        );
        assert_eq!(
            refused(ManagerError::Step {
                step: "fetch",
                code: "io"
            }),
            CompanionsError::Internal("io")
        );
    }

    #[tokio::test]
    async fn the_list_says_what_can_be_installed_here_and_why_not() {
        let dir = tempfile::tempdir().unwrap();
        let s = service(dir.path(), pinned(), NATIVE, Arc::new(Unwired));
        stored(&s, "prowlarr", Field::ApiKey);
        let all = s.list().await.unwrap();
        let qbt = &all[0];
        assert_eq!(
            (
                qbt.id.as_str(),
                qbt.available.as_deref(),
                qbt.refusal.as_deref()
            ),
            ("qbittorrent", Some("5.3.1"), None)
        );
        assert_eq!((qbt.installed.as_ref(), qbt.health), (None, None));
        assert_eq!(qbt.licence, "GPL-2.0-or-later");
        assert_eq!(
            qbt.templates,
            vec![TemplateKind::Compose, TemplateKind::Unraid]
        );
        assert!(qbt.credentials.is_empty());
        let p = &all[1];
        assert_eq!(
            (p.available.as_deref(), p.refusal.as_deref()),
            (Some("3.2.1.5871"), None)
        );
        let f = all.iter().find(|c| c.id == "flaresolverr").unwrap();
        assert_eq!(
            (f.available.as_deref(), f.refusal.as_deref()),
            (None, Some("awaiting_pin"))
        );
        assert_eq!(p.credentials, vec!["api_key".to_owned()]);
        assert_eq!(s.get("prowlarr".into()).await.unwrap(), *p);
        assert_eq!(s.get("Nope".into()).await, Err(CompanionsError::Unknown));

        let dir = tempfile::tempdir().unwrap();
        let docker = Host {
            in_container: true,
            ..NATIVE
        };
        let s = service(dir.path(), pinned(), docker, Arc::new(Unwired));
        let qbt = s.get("qbittorrent".into()).await.unwrap();
        assert_eq!(qbt.refusal.as_deref(), Some("native_in_container"));
        assert_eq!(
            s.offer("qbittorrent".into()).await,
            Err(CompanionsError::Refused("native_in_container"))
        );
    }

    /// A journal saying Lodestar installed `id` at 5.1.2, read back by
    /// recovery as at serve start.
    async fn installed(s: &Service, dir: &std::path::Path, id: &str) {
        let home = dir.join("companions").join(id);
        std::fs::create_dir_all(&home).unwrap();
        lodestar_companions::state::save(
            &home,
            &lodestar_companions::state::Record {
                installed: Some(Version::parse("5.1.2").unwrap()),
                op: None,
            },
        )
        .unwrap();
        assert!(s.installed(&CompanionId::parse(id).unwrap()).unwrap());
    }

    /// The installed check reads the journal, not the snapshot: a journal
    /// recovery hasn't published yet counts, and a snapshot whose journal
    /// is gone doesn't (CMP-6's decisions: detected companions join the
    /// snapshot with a version).
    #[tokio::test]
    async fn installed_means_the_journal_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let s = service(dir.path(), pinned(), NATIVE, Arc::new(Unwired));
        let qbt = CompanionId::parse("qbittorrent").unwrap();
        assert!(!s.installed(&qbt).unwrap());
        installed(&s, dir.path(), "qbittorrent").await;
        let password = stored(&s, "qbittorrent", Field::WebUiPassword);
        assert!(s.manager.snapshot().borrow().companions.is_empty());
        let r = s
            .reveal("qbittorrent".into(), "webui_password".into())
            .await
            .unwrap();
        assert_eq!(r.value, password);
        // Published, then the journal goes: the snapshot still lists it.
        s.manager.recover().await;
        std::fs::remove_file(dir.path().join("companions/qbittorrent/state.json")).unwrap();
        assert!(
            s.manager
                .snapshot()
                .borrow()
                .companions
                .iter()
                .any(|c| c.id == qbt && c.version.is_some())
        );
        assert_eq!(
            s.reveal("qbittorrent".into(), "webui_password".into())
                .await
                .err(),
            Some(CompanionsError::NoCredential)
        );
        // Inside a container nothing is native, whatever the journal says.
        installed(&s, dir.path(), "qbittorrent").await;
        let docker = Service {
            host: Host {
                in_container: true,
                ..NATIVE
            },
            ..s.clone_parts()
        };
        assert!(!docker.installed(&qbt).unwrap());
    }

    /// Carry-over 2: a companion you added reveals its credential only
    /// when its provenance says Lodestar generated it.
    #[tokio::test]
    async fn an_added_companions_credential_reveals_only_when_generated() {
        use lodestar_companions::guided::{Provenance, provenance_key};
        let dir = tempfile::tempdir().unwrap();
        let s = service(dir.path(), pinned(), NATIVE, Arc::new(Unwired));
        let password = stored(&s, "qbittorrent", Field::WebUiPassword);
        let qbt = CompanionId::parse("qbittorrent").unwrap();
        let key = provenance_key(&qbt, Field::WebUiPassword).unwrap();
        let mark = |p: Provenance| {
            s.rows
                .0
                .lock()
                .unwrap()
                .set_settings_text(&[(&key, p.as_str())])
                .unwrap();
        };
        let reveal = || s.reveal("qbittorrent".into(), "webui_password".into());
        assert_eq!(reveal().await.err(), Some(CompanionsError::NoCredential));
        mark(Provenance::Pasted);
        assert_eq!(reveal().await.err(), Some(CompanionsError::NoCredential));
        mark(Provenance::Generated);
        assert_eq!(reveal().await.unwrap().value, password);
    }

    /// The template guard's positive path (CMP-6's delta review): on a
    /// native install the resolved data folder goes into the generator's
    /// input, so a guard that resolved it and dropped it would fail here.
    #[cfg(unix)]
    #[test]
    fn the_data_folder_reaches_the_template_input() {
        let dir = tempfile::tempdir().unwrap();
        let s = service(dir.path(), pinned(), NATIVE, Arc::new(Unwired));
        let req: TemplateRequest =
            serde_json::from_value(serde_json::json!({"kind": "compose"})).unwrap();
        let input = s
            .input(&CompanionId::parse("qbittorrent").unwrap(), &req)
            .unwrap();
        let want = format!(
            "{:?}",
            DataFolders::none().with(DataFolder::from_running(dir.path()).unwrap())
        );
        assert_eq!(format!("{:?}", input.data), want);
        assert_ne!(want, format!("{:?}", DataFolders::none()));
        let docker = Service {
            host: Host {
                in_container: true,
                ..NATIVE
            },
            ..s.clone_parts()
        };
        // CMP-03: in a container, which can't see the host folder behind
        // `/data`, a template without it is refused, never built unchecked;
        // with it, that folder is what's checked.
        let qbt = CompanionId::parse("qbittorrent").unwrap();
        assert!(matches!(
            docker.input(&qbt, &req),
            Err(CompanionsError::BadInput {
                field: Some("data_dir"),
                code: DATA_DIR_REQUIRED
            })
        ));
        let given: TemplateRequest = serde_json::from_value(
            serde_json::json!({"kind": "compose", "data_dir": "/srv/lodestar"}),
        )
        .unwrap();
        assert_eq!(
            format!("{:?}", docker.input(&qbt, &given).unwrap().data),
            format!(
                "{:?}",
                DataFolders::none().with(DataFolder::parse("/srv/lodestar").unwrap())
            )
        );
    }

    /// Q5: a credential of a companion Lodestar didn't install is a pasted
    /// one, and is never shown again.
    #[tokio::test]
    async fn a_pasted_credential_is_never_revealed() {
        let dir = tempfile::tempdir().unwrap();
        let s = service(dir.path(), pinned(), NATIVE, Arc::new(Unwired));
        stored(&s, "qbittorrent", Field::WebUiPassword);
        stored(&s, "prowlarr", Field::ApiKey);
        for (id, f) in [("qbittorrent", "webui_password"), ("prowlarr", "api_key")] {
            assert_eq!(
                s.reveal(id.into(), f.into()).await.err(),
                Some(CompanionsError::NoCredential),
                "{id}"
            );
            assert_eq!(
                s.regenerate(id.into(), f.into()).await,
                Err(CompanionsError::Refused("not_installed"))
            );
        }
    }

    /// Q5: the stored value of a companion Lodestar installed, opened from
    /// its sealed row, and nothing for a field or companion with no row.
    #[tokio::test]
    async fn reveal_opens_the_stored_credential_only() {
        let dir = tempfile::tempdir().unwrap();
        let s = service(dir.path(), pinned(), NATIVE, Arc::new(Unwired));
        installed(&s, dir.path(), "qbittorrent").await;
        let password = stored(&s, "qbittorrent", Field::WebUiPassword);
        let r = s
            .reveal("qbittorrent".into(), "webui_password".into())
            .await
            .unwrap();
        assert_eq!((r.id, r.field), ("qbittorrent", "webui_password"));
        assert_eq!(r.value, password);
        assert!(!format!("{r:?}").contains(&password));
        for (id, field, want) in [
            ("qbittorrent", "api_key", CompanionsError::NoCredential),
            ("prowlarr", "api_key", CompanionsError::NoCredential),
            ("qbittorrent", "password", CompanionsError::NoCredential),
            ("nope", "api_key", CompanionsError::Unknown),
        ] {
            assert_eq!(
                s.reveal(id.into(), field.into()).await.err(),
                Some(want),
                "{id} {field}"
            );
        }
        // Regenerate needs the supervisor: refused, and the row is kept.
        assert_eq!(
            s.regenerate("qbittorrent".into(), "webui_password".into())
                .await,
            Err(CompanionsError::Refused("not_wired"))
        );
        assert_eq!(
            s.regenerate("qbittorrent".into(), "api_key".into()).await,
            Err(CompanionsError::NoCredential)
        );
        let again = s
            .reveal("qbittorrent".into(), "webui_password".into())
            .await
            .unwrap();
        assert_eq!(again.value, password);
    }

    /// A new login password that wasn't set is refused in its own words.
    #[test]
    fn a_login_password_not_set_says_why() {
        for (code, want) in [
            ("login_yours", "login_yours"),
            ("host_settings_refused", "login_not_set"),
            ("timed_out", "login_not_set"),
        ] {
            let e = ManagerError::Step {
                step: "regenerate",
                code,
            };
            assert_eq!(refused(e), CompanionsError::Refused(want));
        }
    }

    /// The row names the web login Lodestar looks after and what it changed
    /// to ask everyone for it, until you've been shown the password.
    #[tokio::test]
    async fn the_row_names_the_login_until_its_password_is_shown() {
        let dir = tempfile::tempdir().unwrap();
        let s = service(dir.path(), pinned(), NATIVE, Arc::new(Unwired));
        let id = || "prowlarr".to_owned();
        let pid = CompanionId::parse("prowlarr").unwrap();
        installed(&s, dir.path(), "prowlarr").await;
        assert_eq!(s.get(id()).await.unwrap().login, None, "not started yet");
        let login = lodestar_companions::manager::login_key(&pid);
        let changed = lodestar_companions::manager::login_changed_key(&pid);
        s.rows.note(&login, Some("yours")).unwrap();
        let row = s.get(id()).await.unwrap().login.unwrap();
        assert_eq!((row.user, row.changed), (None, None));
        s.rows.note(&login, Some("lodestar")).unwrap();
        for (was, want) in [
            ("none", LoginWas::None),
            ("external", LoginWas::External),
            ("local", LoginWas::Local),
        ] {
            s.rows.note(&changed, Some(&format!("{was} 1"))).unwrap();
            let row = s.get(id()).await.unwrap().login.unwrap();
            assert_eq!(row.user.as_deref(), Some("lodestar"));
            assert_eq!(row.changed, Some(want));
        }
        // Yours has no password here to show: it's said for 30 days.
        s.rows.note(&login, Some("yours")).unwrap();
        let days = |n: i64| format!("local {}", crate::logging::unix_now() - n * 86_400);
        for (at, want) in [(days(29), Some(LoginWas::Local)), (days(31), None)] {
            s.rows.note(&changed, Some(&at)).unwrap();
            let row = s.get(id()).await.unwrap().login.unwrap();
            assert_eq!((row.user, row.changed), (None, want));
        }
        s.rows.note(&login, Some("lodestar")).unwrap();
        // The API key says nothing about the login: the notice stays.
        stored(&s, "prowlarr", Field::ApiKey);
        s.reveal(id(), "api_key".into()).await.unwrap();
        assert!(s.get(id()).await.unwrap().login.unwrap().changed.is_some());
        let password = stored(&s, "prowlarr", Field::WebUiPassword);
        let shown = s.reveal(id(), "webui_password".into()).await.unwrap();
        assert_eq!(shown.value, password);
        assert_eq!(s.get(id()).await.unwrap().login.unwrap().changed, None);
        // Removed with its other rows.
        let set = lodestar_companions::manager::login_set_key(&pid);
        s.rows.note(&set, Some("a digest")).unwrap();
        s.rows.forget(&pid).unwrap();
        assert_eq!(s.get(id()).await.unwrap().login, None);
        assert_eq!(s.rows.noted(&set).unwrap(), None);
    }

    /// The row says whom the login is asked of, and nothing of what was
    /// replaced once that isn't everyone. Only a companion with a login of
    /// its own that Lodestar installed takes a choice.
    #[tokio::test]
    async fn the_row_names_whom_to_sign_in_as() {
        let dir = tempfile::tempdir().unwrap();
        let s = service(dir.path(), pinned(), NATIVE, Arc::new(Unwired));
        let named = async |id: &str| s.get(id.to_owned()).await.unwrap().sign_in_as;
        assert_eq!(named("qbittorrent").await, None, "not installed");
        installed(&s, dir.path(), "qbittorrent").await;
        // The name its config is written with, whose password can be shown.
        let config = lodestar_companions::config_files::Username::default();
        assert_eq!(named("qbittorrent").await.as_deref(), Some(config.as_str()));
        installed(&s, dir.path(), "prowlarr").await;
        assert_eq!(named("prowlarr").await, None, "not started yet");
        let pid = CompanionId::parse("prowlarr").unwrap();
        let login = lodestar_companions::manager::login_key(&pid);
        s.rows.note(&login, Some("yours")).unwrap();
        assert_eq!(named("prowlarr").await, None, "yours");
        s.rows.note(&login, Some("lodestar")).unwrap();
        assert_eq!(named("prowlarr").await.as_deref(), Some("lodestar"));
    }

    #[tokio::test]
    async fn the_row_says_whom_the_login_is_asked_of() {
        use lodestar_companions::login_ask::LoginAsk as Ask;
        let dir = tempfile::tempdir().unwrap();
        let s = service(dir.path(), pinned(), NATIVE, Arc::new(Unwired));
        let id = || "prowlarr".to_owned();
        let pid = CompanionId::parse("prowlarr").unwrap();
        let refused = |code| Err(CompanionsError::Refused(code));
        for (id, code) in [
            ("prowlarr", "not_installed"),
            ("qbittorrent", "takes_no_login"),
            ("gluetun", "takes_no_login"),
        ] {
            let got = s.set_login(id.to_owned(), LoginAsk::NotLocal).await;
            assert_eq!(got, refused(code));
            let got = s.use_lodestar_login(id.to_owned()).await;
            assert_eq!(got, Err(CompanionsError::Refused(code)));
        }
        installed(&s, dir.path(), "prowlarr").await;
        let got = s.set_login(id(), LoginAsk::NotLocal).await;
        assert_eq!(got, refused("not_wired"), "asked of what runs it");

        let note = |k: String, v| s.rows.note(&k, Some(v)).unwrap();
        note(lodestar_companions::manager::login_key(&pid), "lodestar");
        note(
            lodestar_companions::manager::login_changed_key(&pid),
            "none 1",
        );
        let row = s.get(id()).await.unwrap().login.unwrap();
        assert_eq!(
            (row.ask, row.changed),
            (LoginAsk::Always, Some(LoginWas::None))
        );
        let applied = s.manager.set_login_ask(&pid, Ask::NotLocal).await;
        assert_eq!(applied, Ok(false), "it isn't running");
        let row = s.get(id()).await.unwrap().login.unwrap();
        assert_eq!((row.ask, row.changed), (LoginAsk::NotLocal, None));

        // In a container nothing is Lodestar's own, whatever its folder
        // holds: no choice is shown, and none is taken.
        drop(s);
        let s = service(dir.path(), pinned(), CONTAINER, Arc::new(Unwired));
        assert_eq!(s.get(id()).await.unwrap().login, None);
        let got = s.set_login(id(), LoginAsk::NotLocal).await;
        assert_eq!(got, refused("not_installed"));
    }

    #[test]
    fn a_login_choice_that_failed_says_how() {
        let step = |step, code| super::refused(ManagerError::Step { step, code });
        for (step_name, code, says) in [
            ("login", "login_restart_failed", "login_restart_failed"),
            ("login", "store", "login_not_saved"),
        ] {
            assert_eq!(step(step_name, code), CompanionsError::Refused(says));
        }
        // An install's start that refuses its downloads folder names the
        // field (`tests/manager.rs` has the install that answers so).
        assert_eq!(
            step("start", "downloads_home"),
            CompanionsError::BadInput {
                field: Some("downloads"),
                code: "bad_downloads"
            }
        );
        assert_eq!(step("start", "spawn"), CompanionsError::Internal("spawn"));
        // Elsewhere a failed save isn't about that.
        assert_eq!(
            step("configure", "store"),
            CompanionsError::Internal("store")
        );
    }

    /// Each reason a start failed names what to fix, and only that.
    #[test]
    fn a_failed_start_names_what_to_fix() {
        let home = Path::new("home");
        let file = home.join("config.xml").display().to_string();
        for (code, want) in [
            ("login_not_asked", ("login_not_asked", None, None)),
            ("api_key_missing", ("api_key_missing", None, None)),
            ("downloads_home", ("downloads_home", None, None)),
            ("store", ("login_not_saved", None, None)),
            ("settings_damaged", ("settings_damaged", Some(&file), None)),
            (
                "host_settings_refused",
                ("host_settings_refused", None, None),
            ),
            (
                "host_setting_log_size",
                ("host_settings_refused", Some(&file), Some("LogSizeLimit")),
            ),
        ] {
            let got = failure_of(code, home).unwrap();
            let got = (got.code.as_str(), got.file.as_ref(), got.setting.as_deref());
            assert_eq!(got, want);
        }
        assert_eq!(failure_of("timeout", home), None);

        // Tried again while it runs, it has nothing to say yet.
        let shown = |code, runs| failure_shown(code, runs, home).map(|f| f.code);
        for code in ["timeout", "unhealthy", "listener_not_ours"] {
            assert_eq!(shown(code, true), None, "{code}");
            assert_eq!(shown(code, false).as_deref(), Some("not_confirmed"));
        }
        assert_eq!(shown("store", true), None);
        assert_eq!(shown("store", false).as_deref(), Some("login_not_saved"));
        for runs in [true, false] {
            assert_eq!(
                shown("login_not_asked", runs).as_deref(),
                Some("login_not_asked")
            );
        }
    }

    /// One Lodestar installed lists the credential it signs in with even
    /// when it's gone, so a new one can be made. Any other isn't offered.
    #[tokio::test]
    async fn a_credential_thats_gone_can_be_made_again() {
        let dir = tempfile::tempdir().unwrap();
        let calls = Arc::new(Calls::default());
        let s = service(dir.path(), pinned(), NATIVE, calls.clone());
        let id = || "prowlarr".to_owned();
        assert!(s.get(id()).await.unwrap().credentials.is_empty());
        installed(&s, dir.path(), "prowlarr").await;
        assert_eq!(s.get(id()).await.unwrap().credentials, ["api_key"]);
        s.regenerate(id(), "api_key".into()).await.unwrap();
        assert_eq!(calls.n(), 1);
        assert_eq!(
            s.regenerate(id(), "webui_password".into()).await,
            Err(CompanionsError::NoCredential)
        );
        assert_eq!(calls.n(), 1);
        stored(&s, "prowlarr", Field::ApiKey);
        assert_eq!(s.get(id()).await.unwrap().credentials, ["api_key"]);
    }

    /// Restart and logs are for a companion Lodestar installed, and need
    /// the supervisor.
    #[tokio::test]
    async fn restart_and_logs_need_the_supervisor() {
        let dir = tempfile::tempdir().unwrap();
        let s = service(dir.path(), pinned(), NATIVE, Arc::new(Unwired));
        assert_eq!(
            s.restart("qbittorrent".into(), None).await,
            Err(CompanionsError::Refused("not_installed"))
        );
        assert_eq!(
            s.logs("qbittorrent".into()).await,
            Err(CompanionsError::Refused("not_installed"))
        );
        assert_eq!(
            s.removal("qbittorrent".into()).await,
            Err(CompanionsError::Refused("not_installed"))
        );
        assert_eq!(
            s.remove("qbittorrent".into()).await,
            Err(CompanionsError::Refused("not_installed"))
        );
        installed(&s, dir.path(), "qbittorrent").await;
        assert_eq!(
            s.restart("qbittorrent".into(), None).await,
            Err(CompanionsError::Refused("not_wired"))
        );
        assert_eq!(
            s.logs("qbittorrent".into()).await,
            Err(CompanionsError::Refused("not_wired"))
        );
    }

    /// The supervisor's lines are redacted again with the companion's own
    /// credentials on the way out.
    #[tokio::test]
    async fn logs_are_redacted_again() {
        let dir = tempfile::tempdir().unwrap();
        let s = service(dir.path(), pinned(), NATIVE, Arc::new(Unwired));
        installed(&s, dir.path(), "qbittorrent").await;
        let password = stored(&s, "qbittorrent", Field::WebUiPassword);
        let s = Service {
            live: Arc::new(Ring(password.clone())),
            ..s.clone_parts()
        };
        let lines = s.logs("qbittorrent".into()).await.unwrap();
        assert_eq!(lines.len(), 1);
        assert!(!lines[0].contains(&password), "{}", lines[0]);
        assert!(lines[0].contains("127.0.0.1"), "{}", lines[0]);
    }

    #[test]
    fn a_removal_names_the_folder_relative_to_the_data_folder() {
        let e = pinned().get("qbittorrent").unwrap();
        let p = plan(
            e,
            &["companions.qbittorrent.secret.webui_password".into()],
            false,
            None,
        );
        assert_eq!(
            p.deletes,
            vec![
                RemovalItem {
                    kind: RemovalItemKind::Folder,
                    name: "companions/qbittorrent".into()
                },
                RemovalItem {
                    kind: RemovalItemKind::Setting,
                    name: "companions.qbittorrent.secret.webui_password".into()
                },
            ]
        );
        assert!(!p.removed);
    }

    #[tokio::test]
    async fn templates_check_their_inputs_first() {
        let dir = tempfile::tempdir().unwrap();
        let s = service(dir.path(), pinned(), NATIVE, Arc::new(Unwired));
        let req = |v: serde_json::Value| -> TemplateRequest { serde_json::from_value(v).unwrap() };
        for (body, field) in [
            (serde_json::json!({"kind": "compose", "puid": "x"}), "puid"),
            (
                serde_json::json!({"kind": "compose", "config_dir": "relative"}),
                "config_dir",
            ),
            (
                serde_json::json!({"kind": "compose", "network": "bad net"}),
                "network",
            ),
            (
                serde_json::json!({"kind": "compose", "route": "existing_gluetun"}),
                "gluetun_container",
            ),
            (
                serde_json::json!({"kind": "compose", "gluetun_container": "vpn"}),
                "gluetun_container",
            ),
        ] {
            match s.template("qbittorrent".into(), req(body.clone())).await {
                Err(CompanionsError::BadInput { field: f, .. }) => {
                    assert_eq!(f, Some(field), "{body}")
                }
                other => panic!("{body}: {other:?}"),
            }
        }
        let ok =
            serde_json::json!({"kind": "compose", "config_dir": "/srv/q", "downloads": "/srv/d"});
        // A data folder that can't be resolved refuses rather than
        // dropping the guard against mounting it.
        #[cfg(unix)]
        {
            let gone = Service {
                data: dir.path().join("missing"),
                ..s.clone_parts()
            };
            let got = gone.template("qbittorrent".into(), req(ok.clone())).await;
            assert_eq!(got.err(), Some(CompanionsError::Internal("data_folder")));
        }
        // Valid inputs reach CMP-7's generator.
        for kind in ["compose", "unraid"] {
            let mut body = ok.clone();
            body["kind"] = kind.into();
            let made = s.template("qbittorrent".into(), req(body)).await;
            assert!(made.is_ok(), "{kind}: {:?}", made.err());
        }
        // An image that isn't pinned yet has no template.
        assert_eq!(
            s.template(
                "flaresolverr".into(),
                req(serde_json::json!({"kind": "compose"}))
            )
            .await
            .err(),
            Some(CompanionsError::Refused("awaiting_pin"))
        );
        assert_eq!(
            s.template("nope".into(), req(ok)).await.err(),
            Some(CompanionsError::Unknown)
        );
    }

    /// The folder a folder rule refused is named, not always the settings
    /// one. The generator here checks folders as CMP-7 does: settings
    /// first, then downloads, refusing a dot component.
    #[test]
    fn a_folder_refusal_names_the_folder_at_fault() {
        let generate = |i: &ServiceInput| -> Result<(), TemplateError> {
            for p in [&i.paths.config, &i.paths.downloads].into_iter().flatten() {
                if p.as_str().contains("/.") {
                    return Err(TemplateError::DotFolder);
                }
            }
            Ok(())
        };
        let s_req = |config: &str, downloads: Option<&str>| ServiceInput {
            puid: Puid::parse("1000").unwrap(),
            pgid: Pgid::parse("1000").unwrap(),
            network: NetworkName::parse("lodestar").unwrap(),
            route: compose::Route::Direct,
            paths: Paths {
                config: Some(HostPath::parse(config).unwrap()),
                downloads: downloads.map(|d| HostPath::parse(d).unwrap()),
            },
            publish: Vec::new(),
            data: DataFolders::none(),
            taken: Vec::new(),
            files: Vec::new(),
            gluetun_paths: None,
        };
        let bad_downloads = s_req("/srv/qbittorrent", Some("/srv/.hidden"));
        let e = generate(&bad_downloads).unwrap_err();
        assert_eq!(blame(&bad_downloads, e, generate), "downloads");
        let bad_config = s_req("/srv/.hidden", Some("/srv/downloads"));
        let e = generate(&bad_config).unwrap_err();
        assert_eq!(blame(&bad_config, e, generate), "config_dir");
        let only_config = s_req("/srv/.hidden", None);
        assert_eq!(
            blame(&only_config, TemplateError::DotFolder, generate),
            "config_dir"
        );
        // Two folders that overlap: the second is the one to change.
        assert_eq!(
            template_error(
                TemplateError::FoldersOverlap(MountRole::Config, MountRole::Downloads),
                None
            ),
            CompanionsError::BadInput {
                field: Some("downloads"),
                code: "folders_overlap"
            }
        );
        // A rule no one field breaks names none.
        assert_eq!(
            template_error(TemplateError::Interpolation, None),
            CompanionsError::BadInput {
                field: None,
                code: "interpolation"
            }
        );
    }

    /// Each companion's reveal and Regenerate reach only its own field.
    #[tokio::test]
    async fn only_the_companions_own_credential_is_reachable() {
        let dir = tempfile::tempdir().unwrap();
        let s = service(dir.path(), pinned(), NATIVE, Arc::new(Unwired));
        installed(&s, dir.path(), "qbittorrent").await;
        stored(&s, "qbittorrent", Field::WebUiPassword);
        // A row under the other field, which qBittorrent never has.
        stored(&s, "qbittorrent", Field::ApiKey);
        assert_eq!(
            s.reveal("qbittorrent".into(), "api_key".into()).await.err(),
            Some(CompanionsError::NoCredential)
        );
        assert_eq!(
            s.regenerate("qbittorrent".into(), "api_key".into()).await,
            Err(CompanionsError::NoCredential)
        );
        assert!(
            s.reveal("qbittorrent".into(), "webui_password".into())
                .await
                .is_ok()
        );
    }

    /// Counts the supervisor's calls.
    #[derive(Default)]
    struct Calls(std::sync::atomic::AtomicUsize);

    impl Calls {
        fn n(&self) -> usize {
            self.0.load(std::sync::atomic::Ordering::SeqCst)
        }
        fn hit(&self) {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }

    impl Live for Calls {
        fn restart<'a>(&'a self, _: &'a CompanionId) -> BoxFuture<'a, Result<(), CompanionsError>> {
            self.hit();
            Box::pin(async { Ok(()) })
        }
        fn logs(&self, _: &CompanionId) -> Result<Vec<String>, CompanionsError> {
            self.hit();
            Ok(Vec::new())
        }
        fn regenerate<'a>(
            &'a self,
            _: &'a CompanionId,
            _: Field,
        ) -> BoxFuture<'a, Result<(), CompanionsError>> {
            self.hit();
            Box::pin(async { Ok(()) })
        }
    }

    /// #653's L4: a guided qBittorrent's generated password, the one it
    /// uses now, is never rotated (nor restarted or read from a ring) by
    /// the supervisor: it's refused before the supervisor is asked, and the
    /// stored password stays the one you can reveal. A companion Lodestar
    /// installed reaches it.
    #[tokio::test]
    async fn a_guided_companions_credential_is_never_rotated() {
        use lodestar_companions::guided::{Provenance, provenance_key};
        let dir = tempfile::tempdir().unwrap();
        let calls = Arc::new(Calls::default());
        let s = service(dir.path(), pinned(), NATIVE, calls.clone());
        let password = stored(&s, "qbittorrent", Field::WebUiPassword);
        let qbt = CompanionId::parse("qbittorrent").unwrap();
        let key = provenance_key(&qbt, Field::WebUiPassword).unwrap();
        s.rows
            .0
            .lock()
            .unwrap()
            .set_settings_text(&[(&key, Provenance::Generated.as_str())])
            .unwrap();
        let row = CredentialKey::new(qbt.clone(), Field::WebUiPassword).row_key();
        let before = s.rows.get(&row).unwrap();
        let no = CompanionsError::Refused("not_installed");
        let not = Err(no.clone());
        assert_eq!(
            s.regenerate("qbittorrent".into(), "webui_password".into())
                .await,
            not
        );
        assert_eq!(s.restart("qbittorrent".into(), None).await, not);
        assert_eq!(s.logs("qbittorrent".into()).await, Err(no));
        assert_eq!(calls.n(), 0);
        assert_eq!(s.rows.get(&row).unwrap(), before);
        let r = s
            .reveal("qbittorrent".into(), "webui_password".into())
            .await
            .unwrap();
        assert_eq!(r.value, password);
        // Installed by Lodestar: each reaches the supervisor.
        installed(&s, dir.path(), "qbittorrent").await;
        s.regenerate("qbittorrent".into(), "webui_password".into())
            .await
            .unwrap();
        s.restart("qbittorrent".into(), None).await.unwrap();
        s.logs("qbittorrent".into()).await.unwrap();
        assert_eq!(calls.n(), 3);
    }

    fn egress_row(st: &Mutex<Store>, key: &str) -> Option<String> {
        st.lock().unwrap().setting_text(key).unwrap()
    }

    fn set_row(st: &Mutex<Store>, key: &str, value: &str) {
        st.lock()
            .unwrap()
            .set_settings_text(&[(key, value)])
            .unwrap();
    }

    /// The command line's removal of a Prowlarr whose marker stands beside
    /// no address: refused while the source has a key, which came with it;
    /// with none, nothing was handed and the marker goes.
    #[test]
    fn a_marker_beside_no_address_goes_once_there_is_no_key() {
        let dir = tempfile::tempdir().unwrap();
        let st = store(dir.path());
        let marked = || crate::companion_wiring::source_and_marker(&st).unwrap().1;
        crate::companion_wiring::set_marker(&st, Some("http://127.0.0.1:9696")).unwrap();
        set_row(&st, "sources.secret.prowlarr/api_key", "sealed");
        assert_eq!(prowlarr_still_handed(&st), Ok(true));
        assert!(marked().is_some());
        let gone = ["sources.secret.prowlarr/api_key"];
        let cleared = st.lock().unwrap().update_settings_text(&[], &gone);
        cleared.unwrap();
        assert_eq!(prowlarr_still_handed(&st), Ok(false));
        assert_eq!(marked(), None);
    }

    /// Q18: a companion's route is set from the plugin it serves the first
    /// time it's needed, then kept as its own: the plugin's later changes
    /// don't move it, and its own row wins.
    #[test]
    fn a_companions_route_is_set_once_from_its_plugin() {
        let dir = tempfile::tempdir().unwrap();
        let st = store(dir.path());
        let qbt = CompanionId::parse("qbittorrent").unwrap();
        let prowlarr = CompanionId::parse("prowlarr").unwrap();
        // The download-client source has none saved: direct.
        assert_eq!(egress_setting(&st, &qbt), Some(Ok(EgressSetting::Direct)));
        assert_eq!(
            egress_row(&st, "companions.qbittorrent.egress").as_deref(),
            Some("direct")
        );
        // Prowlarr's plugin has a proxy: Prowlarr gets it.
        set_row(&st, "sources.egress.prowlarr", "socks5 10.8.0.1 1080 auto");
        set_row(
            &st,
            "sources.egress.download_clients",
            "socks5 10.8.0.1 1080 auto",
        );
        let want = EgressSetting::decode("socks5 10.8.0.1 1080 auto").unwrap();
        assert_eq!(egress_setting(&st, &prowlarr), Some(Ok(want.clone())));
        assert_eq!(
            egress_row(&st, "companions.prowlarr.egress").as_deref(),
            Some("socks5 10.8.0.1 1080 auto")
        );
        // qBittorrent's was saved already: the plugin's change doesn't
        // reach it.
        assert_eq!(egress_setting(&st, &qbt), Some(Ok(EgressSetting::Direct)));
        // Its own row, set on its screen, wins.
        set_row(
            &st,
            "companions.qbittorrent.egress",
            "socks5 10.8.0.2 1080 local",
        );
        assert!(matches!(
            egress_setting(&st, &qbt),
            Some(Ok(EgressSetting::Socks5(_)))
        ));
    }

    /// An unreadable route is never read as direct, and an unreadable
    /// plugin route isn't saved as the companion's. A companion that
    /// serves no plugin has none.
    #[test]
    fn an_unreadable_route_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        let st = store(dir.path());
        let qbt = CompanionId::parse("qbittorrent").unwrap();
        set_row(&st, "companions.qbittorrent.egress", "interface tun0");
        assert_eq!(egress_setting(&st, &qbt), Some(Err(Unreadable)));
        let prowlarr = CompanionId::parse("prowlarr").unwrap();
        set_row(&st, "sources.egress.prowlarr", "socks5 nope");
        assert_eq!(egress_setting(&st, &prowlarr), Some(Err(Unreadable)));
        assert_eq!(egress_row(&st, "companions.prowlarr.egress"), None);
        let gluetun = CompanionId::parse("gluetun").unwrap();
        assert_eq!(egress_setting(&st, &gluetun), None);
        assert_eq!(egress_row(&st, "companions.gluetun.egress"), None);
    }

    /// X-vpn-companions (owner §1.7.2): with a crawl interface set, a
    /// companion whose own setting is direct follows the interface
    /// instead, and is held until it's up: a missing interface is never
    /// up. A route you chose yourself (SOCKS5) is kept, an unreadable one
    /// stays down, and a name that can't be written into a companion's
    /// config is down for good.
    #[tokio::test]
    async fn routes_follow_the_crawl_interface() {
        use lodestar_sources::egress::RouteState;
        let dir = tempfile::tempdir().unwrap();
        let st = store(dir.path());
        let missing = "lsnoiface0";
        let routes = CompanionRoutes::new(st.clone()).following(Some(missing.into()));
        let qbt = CompanionId::parse("qbittorrent").unwrap();
        save_downloads(&st, &qbt, Some("/srv/downloads")).unwrap();
        let pre = routes.route(&qbt).await.unwrap();
        assert_eq!(pre.route.kind, RouteKind::Interface);
        let name = configure::InterfaceName::parse(missing).unwrap();
        assert_eq!(pre.interface, Some(name.clone()));
        assert_eq!(pre.proxy, None);
        assert_eq!(
            routes.configured(&qbt),
            Some(configure::Route::Interface(name))
        );
        let mut state = pre.route.state;
        let down = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            state.wait_for(|s| matches!(s, RouteState::Down(_))),
        )
        .await
        .expect("a missing interface never went down");
        assert!(down.is_ok());
        drop(down);
        assert_ne!(*state.borrow(), RouteState::Up);
        // Prowlarr gets the same route, which it can't follow: the gate
        // then never starts it.
        let prowlarr = CompanionId::parse("prowlarr").unwrap();
        let p = routes.route(&prowlarr).await.unwrap();
        assert_eq!(p.route.kind, RouteKind::Interface);
        assert_eq!(
            lodestar_companions::supervise::egress::decide(
                lodestar_companions::supervise::egress::Follows::of(&prowlarr),
                p.route.kind
            )
            .map_err(|e| e.code()),
            Err("cant_follow_route")
        );
        // Your own SOCKS5 route is kept.
        set_row(&st, "companions.prowlarr.egress", "socks5 127.0.0.1 9 auto");
        let socks = routes.route(&prowlarr).await.unwrap();
        assert_eq!(socks.route.kind, RouteKind::Socks5);
        assert_eq!(socks.interface, None);
        // An unreadable setting stays down, never the interface.
        set_row(&st, "companions.qbittorrent.egress", "interface tun0");
        let bad = routes.route(&qbt).await.unwrap();
        assert_eq!(bad.interface, None);
        assert_eq!(routes.configured(&qbt), None);
        // A name no companion config can hold: down for good.
        let st2 = store(tempfile::tempdir().unwrap().path());
        save_downloads(&st2, &qbt, Some("/srv/downloads")).unwrap();
        let odd = CompanionRoutes::new(st2).following(Some("wg+0".into()));
        let pre = odd.route(&qbt).await.unwrap();
        assert_eq!(pre.route.kind, RouteKind::Interface);
        assert_eq!(pre.interface, None);
        assert_eq!(odd.configured(&qbt), None);
        let mut state = pre.route.state;
        let down = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            state.wait_for(|s| *s == RouteState::Down(DownReason::InvalidInterface)),
        )
        .await
        .expect("an unusable name never went down");
        assert!(down.is_ok());
    }

    /// Without a crawl interface nothing changes: direct stays direct.
    #[tokio::test]
    async fn no_crawl_interface_leaves_routes_alone() {
        let dir = tempfile::tempdir().unwrap();
        let st = store(dir.path());
        let routes = CompanionRoutes::new(st.clone()).following(Some(String::new()));
        let qbt = CompanionId::parse("qbittorrent").unwrap();
        save_downloads(&st, &qbt, Some("/srv/downloads")).unwrap();
        let pre = routes.route(&qbt).await.unwrap();
        assert_eq!(pre.route.kind, RouteKind::Direct);
        assert_eq!(pre.interface, None);
    }

    /// Each start's route follows the saved setting: its kind, its live
    /// state, and the form CMP-8b configures the companion for.
    #[tokio::test]
    async fn routes_are_built_from_the_saved_setting() {
        use lodestar_sources::egress::RouteState;
        let dir = tempfile::tempdir().unwrap();
        let st = store(dir.path());
        let routes = CompanionRoutes::new(st.clone());
        let prowlarr = CompanionId::parse("prowlarr").unwrap();
        let direct = routes.route(&prowlarr).await.unwrap();
        assert_eq!(direct.route.kind, RouteKind::Direct);
        assert_eq!(direct.proxy, None);
        assert_eq!(routes.configured(&prowlarr), Some(configure::Route::Direct));
        set_row(&st, "companions.prowlarr.egress", "socks5 127.0.0.1 9 auto");
        let socks = routes.route(&prowlarr).await.unwrap();
        assert_eq!(socks.route.kind, RouteKind::Socks5);
        let proxy = Socks5Proxy::new("127.0.0.1:9".parse().unwrap()).unwrap();
        // Launched on the proxy it's configured for.
        assert_eq!(socks.proxy, Some(proxy));
        assert_eq!(
            routes.configured(&prowlarr),
            Some(configure::Route::Socks5(proxy))
        );
        set_row(&st, "companions.prowlarr.egress", "socks5");
        let down = routes.route(&prowlarr).await.unwrap();
        assert_eq!(down.route.kind, RouteKind::Socks5);
        // No proxy to launch it on: it isn't started at all.
        assert_eq!(down.proxy, None);
        let mut down = down.route;
        let deadline = std::time::Duration::from_secs(10);
        let state = tokio::time::timeout(
            deadline,
            down.state
                .wait_for(|s| *s == RouteState::Down(DownReason::SettingUnreadable)),
        )
        .await
        .expect("the unreadable route never went down");
        assert!(state.is_ok());
        assert_eq!(routes.configured(&prowlarr), None);
        let gluetun = CompanionId::parse("gluetun").unwrap();
        assert!(routes.route(&gluetun).await.is_none());
    }

    /// X-cmp09-fix-2: serve's start of the companions sets the process's
    /// loopback gate.
    #[tokio::test]
    async fn the_start_sets_the_loopback_gate() {
        let dir = tempfile::tempdir().unwrap();
        let cat = lodestar_companions::builtin().unwrap();
        let tx = integrations();
        let c = start_with(
            dir.path().to_path_buf(),
            store(dir.path()),
            tx.subscribe(),
            cat,
            NATIVE,
            None,
        )
        .await
        .unwrap();
        // Set by this start or an earlier one in this process; nothing
        // else sets it.
        assert!(lodestar_integrations::net::loopback_gate_is_set());
        assert!(lodestar_integrations::net::peer_check_is_set());
        // The check it hands the process reads the approvals the guided
        // flow records, the same ones the companions' client reads.
        use lodestar_companions::loopback::{Account, Holder, Listening};
        let other = Account::Uid(1001);
        let held = other.clone();
        let guard =
            (*c.peer)
                .clone()
                .with_read(Arc::new(move |_, remote: std::net::SocketAddr, _| {
                    Some(Listening {
                        own: Account::Uid(7),
                        holders: vec![Holder {
                            bound: remote.ip(),
                            account: Some(held.clone()),
                            program: None,
                            kin: lodestar_companions::loopback::Kin::Apart,
                        }],
                        console: None,
                    })
                }));
        let (from, to) = (
            "127.0.0.1:50000".parse().unwrap(),
            "127.0.0.1:8080".parse().unwrap(),
        );
        use lodestar_integrations::net::{ListenerRefusal, PeerCheck};
        assert_eq!(
            guard.check(from, to, std::time::SystemTime::now()).await,
            Err(ListenerRefusal::Untrusted)
        );
        c.approved.set(
            8080,
            lodestar_companions::loopback::Listener::Account(other),
        );
        assert_eq!(
            guard.check(from, to, std::time::SystemTime::now()).await,
            Ok(())
        );
        c.approved.clear(8080);
        c.shutdown().await;
    }

    /// The process's peer check reads the approvals the guided flow
    /// records: a guarded client's connection to a listener under another
    /// account goes ahead once that listener is approved for its port, and
    /// nothing is sent to it otherwise.
    #[tokio::test]
    async fn the_download_client_follows_the_guided_approval() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        use lodestar_companions::loopback::{Account, Holder, Listener, Listening};
        use lodestar_integrations::net::{GuardedClient, ListenerRefusal, NetError, NetPolicy};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        const OTHER: Account = Account::Uid(1001);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let bytes = Arc::new(AtomicUsize::new(0));
        let finished = Arc::new(AtomicUsize::new(0));
        let sent = bytes.clone();
        let done = finished.clone();
        tokio::spawn(async move {
            while let Ok((mut tcp, _)) = listener.accept().await {
                let sent = sent.clone();
                let done = done.clone();
                tokio::spawn(async move {
                    // Counted as finished once it returns, every byte read.
                    struct Done(Arc<AtomicUsize>);
                    impl Drop for Done {
                        fn drop(&mut self) {
                            self.0.fetch_add(1, Ordering::SeqCst);
                        }
                    }
                    let _done = Done(done);
                    let mut buf = [0u8; 4096];
                    let mut got = Vec::new();
                    while !got.windows(4).any(|w| w == b"\r\n\r\n") {
                        match tcp.read(&mut buf).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => {
                                sent.fetch_add(n, Ordering::SeqCst);
                                got.extend_from_slice(&buf[..n]);
                            }
                        }
                    }
                    let _ = tcp
                        .write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                        )
                        .await;
                });
            }
        });
        let approved = Arc::new(Approved::new());
        // Every connection's server side is held by another account.
        let guard = peer_guard(approved.clone(), Arc::new(Bindings::new())).with_read(Arc::new(
            |_, remote, _| {
                Some(Listening {
                    own: Account::Uid(7),
                    holders: vec![Holder {
                        bound: remote.ip(),
                        account: Some(OTHER),
                        program: None,
                        kin: lodestar_companions::loopback::Kin::Apart,
                    }],
                    console: None,
                })
            },
        ));
        let client = GuardedClient::new(
            NetPolicy::download_client(),
            std::time::Duration::from_secs(15),
        )
        .unwrap()
        .with_peer_check(Arc::new(guard))
        .unwrap();
        let get = || {
            let url = format!("http://127.0.0.1:{port}/api/v2/auth/login")
                .parse()
                .unwrap();
            client.send(reqwest::Request::new(reqwest::Method::POST, url))
        };
        // Waits until the server has finished with `n` connections, so the
        // bytes counted are all that reached it.
        let settled = |n: usize| {
            let finished = finished.clone();
            async move {
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
                while finished.load(Ordering::SeqCst) < n {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "finished {finished:?} of {n}"
                    );
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                }
            }
        };
        assert_eq!(
            get().await.map(|r| r.status().as_u16()),
            Err(NetError::Listener(ListenerRefusal::Untrusted))
        );
        settled(1).await;
        assert_eq!(bytes.load(Ordering::SeqCst), 0);
        approved.set(port, Listener::Account(OTHER));
        assert_eq!(get().await.map(|r| r.status().as_u16()), Ok(200));
        settled(2).await;
        assert!(bytes.load(Ordering::SeqCst) > 0);
        // Taken back (a new address, or forget), it's refused again.
        approved.clear(port);
        let before = bytes.load(Ordering::SeqCst);
        assert_eq!(
            get().await.map(|r| r.status().as_u16()),
            Err(NetError::Listener(ListenerRefusal::Untrusted))
        );
        settled(3).await;
        assert_eq!(bytes.load(Ordering::SeqCst), before);
    }

    /// The gate allows a port no companion holds, and not a held one
    /// that isn't ready.
    #[test]
    fn the_gate_refuses_a_companions_port_until_ready() {
        use lodestar_integrations::net::LoopbackGate;
        let bindings = Arc::new(Bindings::new());
        let gate = ReadyPorts(bindings.clone());
        assert!(gate.allow(8080));
        let (_tx, rx) = tokio::sync::watch::channel(lodestar_companions::supervise::Status {
            state: lodestar_companions::supervise::State::Running,
            restarts: 0,
            last_exit: None,
            ended: None,
            not_started: None,
            run: 1,
            up: true,
            pid: None,
        });
        assert!(bindings.hold(8080, rx));
        assert!(!gate.allow(8080) && gate.allow(9696));
        // The catalogue's ports, as the manager starts them.
        let cat = lodestar_companions::builtin().unwrap();
        let qbt = CompanionId::parse("qbittorrent").unwrap();
        assert_eq!(loopback_port(cat, &qbt), Some(8080));
    }

    /// X-cmp09-fix-2: an installed companion's port is refused from serve's
    /// start, whatever its recovery or its start make of it, until a start
    /// finds it ready; a companion with no folder leaves its port alone.
    #[tokio::test]
    async fn an_installed_companions_port_is_refused_until_it_is_ready() {
        use lodestar_integrations::net::LoopbackGate;
        let dir = tempfile::tempdir().unwrap();
        // A folder that isn't a valid install: its recovery fails, and so
        // would its start.
        std::fs::create_dir_all(dir.path().join("companions/qbittorrent/9.9.9")).unwrap();
        let cat = lodestar_companions::builtin().unwrap();
        let tx = integrations();
        let c = start_with(
            dir.path().to_path_buf(),
            store(dir.path()),
            tx.subscribe(),
            cat,
            NATIVE,
            None,
        )
        .await
        .unwrap();
        let qbt = CompanionId::parse("qbittorrent").unwrap();
        let prowlarr = CompanionId::parse("prowlarr").unwrap();
        let (q, p) = (
            loopback_port(cat, &qbt).unwrap(),
            loopback_port(cat, &prowlarr).unwrap(),
        );
        let gate = ReadyPorts(c.bindings.clone());
        assert!(c.bindings.managed(q) && !c.bindings.ready(q));
        assert!(!gate.allow(q));
        // A start that fails leaves it refused.
        assert!(c.api.manager.start(&qbt).await.is_err());
        assert!(!gate.allow(q));
        // No folder: untouched, for a companion you run yourself.
        assert!(!c.bindings.managed(p) && gate.allow(p));
        c.shutdown().await;
    }

    /// X-cmp09-starting-status: a hand-over marker left with no folder
    /// reserves the companion's port too; with neither, it's left alone.
    #[test]
    fn a_hand_over_marker_alone_reserves_the_port() {
        let dir = tempfile::tempdir().unwrap();
        let cat = lodestar_companions::builtin().unwrap();
        let qbt = CompanionId::parse("qbittorrent").unwrap();
        let prowlarr = CompanionId::parse("prowlarr").unwrap();
        std::fs::create_dir_all(dir.path().join("companions")).unwrap();
        std::fs::write(dir.path().join("companions/.handed-over-qbittorrent"), b"").unwrap();
        let bindings = Bindings::new();
        reserve_installed(&bindings, dir.path(), cat, NATIVE);
        let (q, p) = (
            loopback_port(cat, &qbt).unwrap(),
            loopback_port(cat, &prowlarr).unwrap(),
        );
        assert!(bindings.managed(q) && !bindings.ready(q));
        assert!(!bindings.managed(p));
    }

    /// X-cmp09-fix: serve's runner answers the readiness methods from the
    /// supervisor, never with a permissive default: a companion that isn't
    /// running is never found ready again, wired or not. (The `Run` trait
    /// gives these no default, so a runner can't leave one out.)
    #[tokio::test]
    async fn serves_runner_answers_readiness_from_the_supervisor() {
        let qbt = CompanionId::parse("qbittorrent").unwrap();
        let target = Target::Loopback(lodestar_companions::inputs::PortNumber::new(8080).unwrap());
        let unwired = Wiring::default();
        assert!(!unwired.recheck(&qbt, &target).await);
        assert_eq!(
            (unwired.refusal(&qbt), unwired.ready_run(&qbt)),
            (None, None)
        );
        let dir = tempfile::tempdir().unwrap();
        let tx = integrations();
        let c = start_with(
            dir.path().to_path_buf(),
            store(dir.path()),
            tx.subscribe(),
            lodestar_companions::builtin().unwrap(),
            NATIVE,
            None,
        )
        .await
        .unwrap();
        assert!(c.wiring.supervised.get().is_some());
        assert!(!c.wiring.recheck(&qbt, &target).await);
        assert_eq!(
            (c.wiring.refusal(&qbt), c.wiring.ready_run(&qbt)),
            (None, None)
        );
        c.shutdown().await;
    }

    /// At serve, a native run hands the manager a supervisor, and shutdown
    /// stops it: nothing can start after.
    #[tokio::test]
    async fn serve_wires_the_supervisor_and_shuts_it_down() {
        let dir = tempfile::tempdir().unwrap();
        let cat = lodestar_companions::builtin().unwrap();
        let tx = integrations();
        let st = store(dir.path());
        // An installed native qBittorrent always has its folder (CMP-02).
        let qbt = CompanionId::parse("qbittorrent").unwrap();
        let downloads = tempfile::tempdir().unwrap();
        save_downloads(&st, &qbt, downloads.path().to_str()).unwrap();
        let c = start_with(
            dir.path().to_path_buf(),
            st,
            tx.subscribe(),
            cat,
            NATIVE,
            None,
        )
        .await
        .unwrap();
        assert!(c.wiring.supervised.get().is_some());
        assert!(c.wiring.ready().is_ok());
        let wiring = c.wiring.clone();
        // A program in an installed version's folder, so the start gets as
        // far as the supervisor's lock.
        let install = dir.path().join("companions/qbittorrent/5.1.2");
        std::fs::create_dir_all(&install).unwrap();
        let executable = install.join("qbittorrent");
        std::fs::write(&executable, b"never run").unwrap();
        let launch = |prepare| Launch {
            id: qbt.clone(),
            executable: executable.clone(),
            install: install.clone(),
            args: Vec::new(),
            target: Target::Loopback(lodestar_companions::inputs::PortNumber::new(8080).unwrap()),
            secrets: Vec::new(),
            prepare,
        };
        // How far a start got is the supervisor's answer, passed on.
        assert_eq!(wiring.outcome(&qbt), None);
        #[cfg(target_os = "linux")]
        {
            wiring
                .start(launch(Some(Arc::new(|| false))))
                .await
                .unwrap();
            let told = async {
                while !matches!(wiring.outcome(&qbt), Some(Outcome::NotStarted(_))) {
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            };
            let told = tokio::time::timeout(std::time::Duration::from_secs(20), told).await;
            told.expect("the supervisor's answer never came");
            wiring.stop(&qbt).await;
        }
        c.shutdown().await;
        assert_eq!(wiring.start(launch(None)).await, Err("shutting_down"));
        // Inside a container nothing is native: unwired.
        let dir = tempfile::tempdir().unwrap();
        let docker = Host {
            in_container: true,
            ..NATIVE
        };
        let c = start_with(
            dir.path().to_path_buf(),
            store(dir.path()),
            tx.subscribe(),
            cat,
            docker,
            None,
        )
        .await
        .unwrap();
        assert_eq!(c.wiring.ready(), Err("not_wired"));
    }

    /// A sink that records what the hand-over side asks of it.
    #[derive(Default)]
    struct FakeSink {
        has: std::sync::atomic::AtomicBool,
        forgot: std::sync::atomic::AtomicUsize,
        /// The Prowlarr source has your own address.
        yours: std::sync::atomic::AtomicBool,
        /// The source can't be read.
        unreadable: std::sync::atomic::AtomicBool,
        /// Prowlarr releases asked for.
        released: std::sync::atomic::AtomicUsize,
        /// Hand-overs made to the Prowlarr source.
        indexer_managers: std::sync::atomic::AtomicUsize,
    }

    impl lodestar_companions::configure::ConfigSink for FakeSink {
        fn download_client<'a>(
            &'a self,
            _: lodestar_companions::configure::DownloadClientEntry,
        ) -> BoxFuture<'a, Result<(), lodestar_companions::configure::SinkError>> {
            Box::pin(async { Ok(()) })
        }
        fn indexer_manager<'a>(
            &'a self,
            _: lodestar_companions::configure::IndexerManagerEntry,
        ) -> BoxFuture<'a, Result<(), lodestar_companions::configure::SinkError>> {
            self.indexer_managers
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Box::pin(async { Ok(()) })
        }
    }

    impl ManagedSink for FakeSink {
        fn has_download_client(&self) -> BoxFuture<'_, bool> {
            let has = self.has.load(std::sync::atomic::Ordering::SeqCst);
            Box::pin(async move { has })
        }
        fn forget_download_client(
            &self,
        ) -> BoxFuture<'_, Result<(), lodestar_companions::configure::SinkError>> {
            self.forgot
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Box::pin(async { Ok(()) })
        }
        fn indexer_manager_yours(
            &self,
        ) -> BoxFuture<'_, Result<bool, lodestar_companions::configure::SinkError>> {
            let yours = self.yours.load(std::sync::atomic::Ordering::SeqCst);
            let unreadable = self.unreadable.load(std::sync::atomic::Ordering::SeqCst);
            Box::pin(async move {
                match unreadable {
                    true => Err(lodestar_companions::configure::SinkError::Unavailable),
                    false => Ok(yours),
                }
            })
        }
        fn forget_indexer_manager(
            &self,
        ) -> BoxFuture<'_, Result<(), lodestar_companions::configure::SinkError>> {
            self.released
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Box::pin(async { Ok(()) })
        }
    }

    /// X-cmp-native-handover: qBittorrent's hand-over needs the guided
    /// path's sink (`not_wired` without it, before anything is
    /// downloaded), and a first install refuses an entry already there
    /// (`managed_client_in_use`: one you added, or a crash left); an
    /// update doesn't. A release takes the managed entry out through the
    /// sink. (`hand_over` itself takes a receipt only the manager can
    /// mint; its tests drive it.)
    #[tokio::test]
    async fn the_hand_over_side_needs_the_sink_and_spares_your_entry() {
        let w = Wiring::default();
        let qbt = CompanionId::parse("qbittorrent").unwrap();
        let refused = |r: Result<(), AdapterError>| match r {
            Err(AdapterError::Refused(code)) => code,
            other => panic!("{other:?}"),
        };
        assert_eq!(refused(w.can_hand_over(&qbt, true).await), "not_wired");
        assert_eq!(refused(w.release(&qbt).await), "not_wired");
        let sink = Arc::new(FakeSink::default());
        let _ = w.sink.set(sink.clone());
        assert!(w.can_hand_over(&qbt, true).await.is_ok());
        sink.has.store(true, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(
            refused(w.can_hand_over(&qbt, true).await),
            "managed_client_in_use"
        );
        assert!(w.can_hand_over(&qbt, false).await.is_ok());
        w.release(&qbt).await.unwrap();
        assert_eq!(sink.forgot.load(std::sync::atomic::Ordering::SeqCst), 1);
        // Companions that hand nothing over are asked for nothing.
        let gluetun = CompanionId::parse("gluetun").unwrap();
        assert!(w.can_hand_over(&gluetun, true).await.is_ok());
        assert!(w.release(&gluetun).await.is_ok());
    }

    /// CMP-05: Prowlarr is handed to the Prowlarr source. An install or
    /// update refuses `managed_source_in_use` while the source has an
    /// address Lodestar didn't hand it (the sink decides by its marker);
    /// otherwise it goes on, the address a release left included. A source
    /// that can't be read refuses. A release goes to the sink, which takes
    /// out only what Lodestar handed over.
    #[tokio::test]
    async fn prowlarr_is_handed_to_its_source_and_spares_yours() {
        use std::sync::atomic::Ordering::SeqCst;
        let w = Wiring::default();
        let prowlarr = CompanionId::parse("prowlarr").unwrap();
        let refused = |r: Result<(), AdapterError>| match r {
            Err(AdapterError::Refused(code)) => code,
            other => panic!("{other:?}"),
        };
        assert_eq!(refused(w.can_hand_over(&prowlarr, true).await), "not_wired");
        assert_eq!(refused(w.release(&prowlarr).await), "not_wired");
        let sink = Arc::new(FakeSink::default());
        let _ = w.sink.set(sink.clone());
        assert!(w.can_hand_over(&prowlarr, true).await.is_ok());
        assert!(w.can_hand_over(&prowlarr, false).await.is_ok());
        sink.yours.store(true, SeqCst);
        for fresh in [true, false] {
            assert_eq!(
                refused(w.can_hand_over(&prowlarr, fresh).await),
                MANAGED_SOURCE_IN_USE
            );
        }
        sink.unreadable.store(true, SeqCst);
        assert_eq!(
            refused(w.can_hand_over(&prowlarr, true).await),
            configure::SINK_REFUSED
        );
        w.release(&prowlarr).await.unwrap();
        assert_eq!(sink.released.load(SeqCst), 1);
        // The download client is never Prowlarr's to take out.
        assert_eq!(sink.forgot.load(SeqCst), 0);
    }

    /// The credential a confirmed Prowlarr's hand-over reads.
    struct OneKey;
    impl Credentials for OneKey {
        fn get(
            &self,
            field: &str,
        ) -> Result<
            Option<lodestar_integrations::secret::Secret>,
            lodestar_companions::adapter::CredentialError,
        > {
            Ok((field == "api_key").then(|| {
                lodestar_integrations::secret::Secret::new(String::from(
                    "0123456789abcdef0123456789abcdef",
                ))
            }))
        }
    }

    /// CMP-05 (runner's review B1, B2): the hand-over Lodestar makes reaches
    /// the Prowlarr source for Prowlarr (it was qBittorrent's only), and a
    /// restart or regenerate while the source is your own answers
    /// `managed_source_in_use`, not the sink's general refusal. Companions
    /// that hand nothing over need no sink.
    #[tokio::test]
    async fn the_hand_over_reaches_the_prowlarr_source_unless_its_yours() {
        use std::sync::atomic::Ordering::SeqCst;
        let prowlarr = CompanionId::parse("prowlarr").unwrap();
        let t = Target::Loopback(lodestar_companions::inputs::PortNumber::new(9696).unwrap());
        let creds = OneKey;
        let input = lodestar_companions::adapter::ConfigureInput::new(&creds)
            .confirmed(configure::Confirmation::of(t.clone()));
        let refused = |r: Result<(), AdapterError>| match r {
            Err(AdapterError::Refused(code)) => code,
            other => panic!("{other:?}"),
        };
        assert_eq!(
            refused(hand_over_to(None, &prowlarr, &t, &input).await),
            "not_wired"
        );
        let gluetun = CompanionId::parse("gluetun").unwrap();
        hand_over_to(None, &gluetun, &t, &input).await.unwrap();
        let sink = FakeSink::default();
        hand_over_to(Some(&sink), &prowlarr, &t, &input)
            .await
            .unwrap();
        assert_eq!(sink.indexer_managers.load(SeqCst), 1);
        sink.yours.store(true, SeqCst);
        assert_eq!(
            refused(hand_over_to(Some(&sink), &prowlarr, &t, &input).await),
            MANAGED_SOURCE_IN_USE
        );
        sink.unreadable.store(true, SeqCst);
        assert_eq!(
            refused(hand_over_to(Some(&sink), &prowlarr, &t, &input).await),
            configure::SINK_REFUSED
        );
        assert_eq!(sink.indexer_managers.load(SeqCst), 1);
    }

    /// The manager's hand-over refusals reach the API as their own codes,
    /// Prowlarr's included (fresh read B1: it was an internal error).
    #[test]
    fn hand_over_refusals_keep_their_codes() {
        for code in [
            "managed_client_in_use",
            MANAGED_SOURCE_IN_USE,
            "sink_refused",
            "timed_out",
        ] {
            for step in ["handover", "release"] {
                assert_eq!(
                    refused(ManagerError::Step { step, code }),
                    CompanionsError::Refused(code),
                    "{step} {code}"
                );
            }
        }
        assert_eq!(
            refused(ManagerError::Step {
                step: "handover",
                code: "something_else"
            }),
            CompanionsError::Internal("something_else")
        );
    }

    /// #674's self-review B1: a companion you added and confirmed isn't
    /// installed over (`already_added`), so its Integrations entry is
    /// never taken over; without the record the install goes on to the
    /// manager.
    #[tokio::test]
    async fn an_added_companion_is_not_installed_over() {
        let dir = tempfile::tempdir().unwrap();
        let s = service(dir.path(), pinned(), NATIVE, Arc::new(Unwired));
        let install = || {
            s.install(
                "prowlarr".into(),
                "1.0.0".into(),
                "ab".repeat(32),
                None,
                false,
            )
        };
        assert_eq!(install().await, Err(CompanionsError::Mismatch));
        let prowlarr = CompanionId::parse("prowlarr").unwrap();
        s.rows
            .0
            .lock()
            .unwrap()
            .set_settings_text(&[(
                &lodestar_companions::guided::origin_key(&prowlarr),
                "confirmed",
            )])
            .unwrap();
        assert_eq!(
            install().await,
            Err(CompanionsError::Refused("already_added"))
        );
    }

    /// The brief's item 6: the stored password is in no reply. A row of an
    /// installed companion names its credential's field, never its value,
    /// and a failed hand-over or release answers with a code.
    #[tokio::test]
    async fn no_reply_carries_the_password() {
        let dir = tempfile::tempdir().unwrap();
        let s = service(dir.path(), pinned(), NATIVE, Arc::new(Unwired));
        installed(&s, dir.path(), "qbittorrent").await;
        let password = stored(&s, "qbittorrent", Field::WebUiPassword);
        let row = s.get("qbittorrent".into()).await.unwrap();
        let text = serde_json::to_string(&row).unwrap();
        assert!(text.contains("webui_password"), "{text}");
        assert!(!text.contains(&password), "{text}");
        for step in ["handover", "release"] {
            let e = refused(ManagerError::Step {
                step,
                code: "sink_refused",
            });
            assert_eq!(e, CompanionsError::Refused("sink_refused"));
            // A failure that isn't a refusal stays one: no `409` for a
            // credential that couldn't be read (#679's review).
            for code in ["credentials", "unauthorized"] {
                assert_eq!(
                    refused(ManagerError::Step { step, code }),
                    CompanionsError::Internal(code)
                );
            }
            let body = lodestar_api::error::ApiError::from(e).body().to_string();
            assert!(!body.contains(&password), "{body}");
        }
    }

    /// The supervisor as a route change sees it: whether another operation
    /// holds the companion, what its restart answers, and its route row at
    /// each restart (saved before the restart, or not).
    struct Restarts {
        store: Arc<Mutex<Store>>,
        answer: Result<(), CompanionsError>,
        busy: std::sync::atomic::AtomicBool,
        seen: Mutex<Vec<Option<String>>>,
        /// A restart that pauses before it claims the companion: says so
        /// on the first, waits for the second, then holds it (`busy`), as
        /// a real one holds its slot until it ends.
        park: Option<Arc<(tokio::sync::Notify, tokio::sync::Notify)>>,
    }

    impl Restarts {
        fn new(s: &Service, answer: Result<(), CompanionsError>) -> Arc<Restarts> {
            Arc::new(Restarts {
                store: s.rows.0.clone(),
                answer,
                busy: Default::default(),
                seen: Mutex::default(),
                park: None,
            })
        }
        fn seen(&self) -> Vec<Option<String>> {
            self.seen.lock().unwrap().clone()
        }
    }

    impl Live for Restarts {
        fn restart<'a>(
            &'a self,
            id: &'a CompanionId,
        ) -> BoxFuture<'a, Result<(), CompanionsError>> {
            let row = egress_row(&self.store, &egress_key(id));
            self.seen.lock().unwrap().push(row);
            Box::pin(async {
                if let Some(p) = &self.park {
                    p.0.notify_one();
                    p.1.notified().await;
                    self.busy.store(true, std::sync::atomic::Ordering::SeqCst);
                }
                self.answer.clone()
            })
        }
        fn logs(&self, _: &CompanionId) -> Result<Vec<String>, CompanionsError> {
            Ok(Vec::new())
        }
        fn regenerate<'a>(
            &'a self,
            _: &'a CompanionId,
            _: Field,
        ) -> BoxFuture<'a, Result<(), CompanionsError>> {
            Box::pin(async { Ok(()) })
        }
        fn busy(&self, _: &CompanionId) -> bool {
            self.busy.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    fn api_route(v: serde_json::Value) -> lodestar_api::dto::ops::EgressSetting {
        serde_json::from_value(v).unwrap()
    }

    /// A service whose supervisor is `answer`, with Prowlarr installed
    /// (it follows direct and SOCKS5) and qBittorrent not.
    async fn routed(
        dir: &std::path::Path,
        answer: Result<(), CompanionsError>,
    ) -> (Service, Arc<Restarts>) {
        let s = service(dir, pinned(), NATIVE, Arc::new(Unwired));
        let live = Restarts::new(&s, answer);
        let s = Service {
            live: live.clone(),
            ..s.clone_parts()
        };
        installed(&s, dir, "prowlarr").await;
        (s, live)
    }

    /// X-cmp-egress-api: the route is saved in the pipeline's form, then
    /// the companion is restarted, so its next start reads the new route.
    /// The answer and GET both show what's saved.
    #[tokio::test]
    async fn a_route_change_is_saved_then_restarted() {
        let dir = tempfile::tempdir().unwrap();
        let (s, live) = routed(dir.path(), Ok(())).await;
        let key = "companions.prowlarr.egress";
        for (sent, row, shown) in [
            (
                serde_json::json!({ "route": "socks5", "proxy": "10.8.0.1:1080", "dns": "proxy" }),
                "socks5 10.8.0.1 1080 proxy",
                serde_json::json!({ "route": "socks5", "proxy": "10.8.0.1:1080", "dns": "proxy" }),
            ),
            (
                serde_json::json!({ "route": "socks5", "proxy": "GlueTun.:1080" }),
                "socks5 gluetun 1080 auto",
                serde_json::json!({ "route": "socks5", "proxy": "gluetun:1080" }),
            ),
            (
                serde_json::json!({ "route": "socks5", "proxy": "[FD00::1]:1080", "dns": "local" }),
                "socks5 fd00::1 1080 local",
                serde_json::json!({ "route": "socks5", "proxy": "[fd00::1]:1080", "dns": "local" }),
            ),
            (
                serde_json::json!({ "route": "direct" }),
                "direct",
                serde_json::json!({ "route": "direct" }),
            ),
        ] {
            let got = s
                .set_egress("prowlarr".into(), api_route(sent.clone()))
                .await
                .unwrap();
            assert!(got.restarting && got.not_restarted.is_none(), "{sent}");
            assert_eq!(got.egress.from, EgressFrom::Saved);
            assert_eq!(
                serde_json::to_value(&got.egress.setting).unwrap(),
                shown,
                "{sent}"
            );
            assert_eq!(egress_row(&s.rows.0, key).as_deref(), Some(row), "{sent}");
            // Saved before the restart that applies it.
            assert_eq!(live.seen().last().cloned().flatten().as_deref(), Some(row));
            // What GET shows is what the next start reads.
            let c = s.get("prowlarr".into()).await.unwrap();
            assert_eq!(c.egress, Some(got.egress.clone()));
            let qbt = CompanionId::parse("prowlarr").unwrap();
            assert_eq!(
                egress_setting(&s.rows.0, &qbt),
                Some(Ok(EgressSetting::decode(row).unwrap()))
            );
        }
        assert_eq!(live.seen().len(), 4);
    }

    /// Refused with its stable code, and nothing saved or restarted: an
    /// unknown id, one that takes no route, one Lodestar didn't install
    /// (or any inside a container), and one another operation holds.
    #[tokio::test]
    async fn a_refused_route_change_saves_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (s, live) = routed(dir.path(), Ok(())).await;
        let direct = || api_route(serde_json::json!({ "route": "direct" }));
        let set = |id: &str| s.set_egress(id.into(), direct());
        assert_eq!(set("nope").await, Err(CompanionsError::Unknown));
        assert_eq!(set("Qbittorrent").await, Err(CompanionsError::Unknown));
        assert_eq!(
            set("gluetun").await,
            Err(CompanionsError::Refused("takes_no_route"))
        );
        assert_eq!(
            set("qbittorrent").await,
            Err(CompanionsError::Refused("not_installed"))
        );
        live.busy.store(true, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(set("prowlarr").await, Err(CompanionsError::Refused("busy")));
        live.busy.store(false, std::sync::atomic::Ordering::SeqCst);
        let docker = Service {
            host: Host {
                in_container: true,
                ..NATIVE
            },
            ..s.clone_parts()
        };
        assert_eq!(
            docker.set_egress("prowlarr".into(), direct()).await,
            Err(CompanionsError::Refused("not_installed"))
        );
        // A route the API would have refused never reaches the store.
        for bad in [
            serde_json::json!({ "route": "socks5" }),
            serde_json::json!({ "route": "socks5", "proxy": "0.0.0.0:1080" }),
        ] {
            assert!(
                matches!(
                    s.set_egress("prowlarr".into(), api_route(bad.clone()))
                        .await,
                    Err(CompanionsError::BadInput { .. })
                ),
                "{bad}"
            );
        }
        assert!(live.seen().is_empty());
        for id in ["prowlarr", "qbittorrent", "gluetun"] {
            let key = format!("companions.{id}.egress");
            assert_eq!(egress_row(&s.rows.0, &key), None, "{id}");
        }
    }

    /// A restart that doesn't begin leaves the route saved, and the answer
    /// says it isn't applied yet, with why; never that it is.
    #[tokio::test]
    async fn a_failed_restart_keeps_the_route_and_says_so() {
        for (answer, code) in [
            (Err(CompanionsError::Refused("not_wired")), "not_wired"),
            (Err(CompanionsError::Refused("busy")), "busy"),
            (Err(CompanionsError::Internal("spawn")), "restart_failed"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let (s, live) = routed(dir.path(), answer).await;
            let got = s
                .set_egress(
                    "prowlarr".into(),
                    api_route(serde_json::json!({ "route": "socks5", "proxy": "10.8.0.1:1080" })),
                )
                .await
                .unwrap();
            assert!(!got.restarting, "{code}");
            assert_eq!(got.not_restarted.as_deref(), Some(code));
            assert_eq!(live.seen().len(), 1);
            assert_eq!(
                egress_row(&s.rows.0, "companions.prowlarr.egress").as_deref(),
                Some("socks5 10.8.0.1 1080 auto")
            );
            let c = s.get("prowlarr".into()).await.unwrap();
            assert_eq!(c.egress, Some(got.egress));
        }
    }

    /// GET shows the route a start would use, and saves nothing: the
    /// source's while the companion has none of its own, then its own;
    /// null for an unreadable row (never direct) and for gluetun.
    #[tokio::test]
    async fn get_shows_the_route_its_start_would_use() {
        let dir = tempfile::tempdir().unwrap();
        let s = service(dir.path(), pinned(), NATIVE, Arc::new(Unwired));
        installed(&s, dir.path(), "qbittorrent").await;
        installed(&s, dir.path(), "prowlarr").await;
        let st = s.rows.0.clone();
        set_row(&st, "sources.egress.prowlarr", "socks5 10.8.0.1 1080 auto");
        let route = |id: &str| s.get(id.into());
        let prowlarr = route("prowlarr").await.unwrap().egress.unwrap();
        assert_eq!(prowlarr.from, EgressFrom::Source);
        assert_eq!(
            serde_json::to_value(&prowlarr.setting).unwrap(),
            serde_json::json!({ "route": "socks5", "proxy": "10.8.0.1:1080" })
        );
        assert_eq!(egress_row(&st, "companions.prowlarr.egress"), None);
        // The start copies it: now it's its own, with the same value.
        let id = CompanionId::parse("prowlarr").unwrap();
        assert!(egress_setting(&st, &id).is_some());
        let own = route("prowlarr").await.unwrap().egress.unwrap();
        assert_eq!(own.from, EgressFrom::Saved);
        assert_eq!(own.setting, prowlarr.setting);
        // Nothing saved for the download-client source: direct.
        let qbt = route("qbittorrent").await.unwrap().egress.unwrap();
        assert_eq!(
            serde_json::to_value(&qbt.setting).unwrap(),
            serde_json::json!({ "route": "direct" })
        );
        set_row(&st, "companions.qbittorrent.egress", "interface tun0");
        let qbt = route("qbittorrent").await.unwrap().egress.unwrap();
        assert_eq!((qbt.from, qbt.setting), (EgressFrom::Saved, None));
        assert_eq!(route("gluetun").await.unwrap().egress, None);
        // The list says the same.
        let list = s.list().await.unwrap();
        let row = list.iter().find(|c| c.id == "qbittorrent").unwrap();
        assert_eq!(row.egress.as_ref().unwrap().setting, None);
    }

    /// CMP-9a's "where it runs": Lodestar's own on this computer, yours
    /// once you added it, or its own container when Lodestar runs in one.
    /// Each row names the sandbox only where Lodestar runs it.
    #[tokio::test]
    async fn get_says_where_it_runs() {
        let dir = tempfile::tempdir().unwrap();
        let s = service(dir.path(), pinned(), NATIVE, Arc::new(Unwired));
        let runs = |s: &Service, id: &'static str| {
            let s = s.clone_parts();
            async move {
                let c = s.get(id.into()).await.unwrap();
                // The sandbox is named exactly where Lodestar runs it, as the
                // manager reports it.
                let want =
                    (c.runs == CompanionRuns::Lodestar).then(|| sandbox_dto(s.manager.sandbox()));
                assert_eq!(c.sandbox, want, "{id}");
                c.runs
            }
        };
        // Not pinned yet, and never installed by Lodestar.
        assert_eq!(runs(&s, "flaresolverr").await, CompanionRuns::NotHere);
        assert_eq!(runs(&s, "gluetun").await, CompanionRuns::NotHere);
        installed(&s, dir.path(), "qbittorrent").await;
        assert_eq!(runs(&s, "qbittorrent").await, CompanionRuns::Lodestar);
        let docker = Service {
            host: Host {
                in_container: true,
                ..NATIVE
            },
            ..s.clone_parts()
        };
        assert_eq!(runs(&docker, "prowlarr").await, CompanionRuns::OwnContainer);
        let prowlarr = CompanionId::parse("prowlarr").unwrap();
        set_row(
            &s.rows.0,
            &lodestar_companions::guided::origin_key(&prowlarr),
            "added",
        );
        assert_eq!(runs(&s, "prowlarr").await, CompanionRuns::Yours);
        assert_eq!(runs(&docker, "prowlarr").await, CompanionRuns::Yours);
    }

    /// [`Live`] that records each sandbox level accepted, then restarts.
    #[derive(Default)]
    struct Accepts(Mutex<Vec<String>>);

    impl Live for Accepts {
        fn restart<'a>(
            &'a self,
            id: &'a CompanionId,
        ) -> BoxFuture<'a, Result<(), CompanionsError>> {
            self.0.lock().unwrap().push(format!("restart {id}"));
            Box::pin(async { Ok(()) })
        }
        fn logs(&self, _: &CompanionId) -> Result<Vec<String>, CompanionsError> {
            Ok(Vec::new())
        }
        fn regenerate<'a>(
            &'a self,
            _: &'a CompanionId,
            _: Field,
        ) -> BoxFuture<'a, Result<(), CompanionsError>> {
            Box::pin(async { Ok(()) })
        }
        fn accept_sandbox<'a>(
            &'a self,
            id: &'a CompanionId,
            level: Level,
        ) -> BoxFuture<'a, Result<(), CompanionsError>> {
            self.0
                .lock()
                .unwrap()
                .push(format!("accept {id} {}", level.code()));
            Box::pin(async { Ok(()) })
        }
    }

    /// X-companion-sandbox-start: the row names the confirmed level and,
    /// below it, `held`; a restart that accepts the level shown records it
    /// before it restarts. Without a supervisor nothing is recorded.
    #[tokio::test]
    async fn a_held_companion_says_why_and_a_restart_accepts_the_level_shown() {
        use lodestar_companions::sandbox_record::{self, SANDBOX_FILE, SandboxRecord};
        let dir = tempfile::tempdir().unwrap();
        let live = Arc::new(Accepts::default());
        let s = service(dir.path(), pinned(), NATIVE, live.clone());
        // This computer's own level: the row is read against it.
        let now = s.manager.sandbox().level;
        installed(&s, dir.path(), "qbittorrent").await;
        // Installed before the record existed: nothing confirmed yet.
        let c = s.get("qbittorrent".into()).await.unwrap();
        assert_eq!((c.sandbox_confirmed, c.held), (None, None));
        let home = dir.path().join("companions").join("qbittorrent");
        let confirmed = SandboxRecord {
            level: now,
            accepted: false,
        };
        sandbox_record::save(&home, &confirmed).unwrap();
        let c = s.get("qbittorrent".into()).await.unwrap();
        assert_eq!((c.sandbox_confirmed, c.held), (Some(level_dto(now)), None));
        // A record that can't be read holds it, as a lower level does.
        std::fs::write(home.join(SANDBOX_FILE), b"{").unwrap();
        let c = s.get("qbittorrent".into()).await.unwrap();
        assert_eq!(c.sandbox_confirmed, None);
        assert_eq!(c.held.as_deref(), Some("sandbox_level_dropped"));
        assert_eq!(c.sandbox.map(|s| s.level), Some(level_dto(now)));
        s.restart("qbittorrent".into(), Some(level_dto(now)))
            .await
            .unwrap();
        s.restart("qbittorrent".into(), None).await.unwrap();
        assert_eq!(
            *live.0.lock().unwrap(),
            [
                format!("accept qbittorrent {}", now.code()),
                "restart qbittorrent".to_owned(),
                "restart qbittorrent".to_owned()
            ]
        );
        // Without a supervisor: refused, and the record is as it was.
        let unwired = Service {
            live: Arc::new(Unwired),
            ..s.clone_parts()
        };
        assert_eq!(
            unwired
                .restart("qbittorrent".into(), Some(level_dto(now)))
                .await,
            Err(CompanionsError::Refused("not_wired"))
        );
        assert_eq!(std::fs::read(home.join(SANDBOX_FILE)).unwrap(), b"{");
    }

    /// The API's levels and the manager's map one to one, both ways.
    #[test]
    fn sandbox_levels_map_both_ways() {
        for l in [Level::Full, Level::Partial, Level::None] {
            assert_eq!(level_back(level_dto(l)), l);
            assert_eq!(
                serde_json::to_value(level_dto(l)).unwrap(),
                serde_json::json!(l.code())
            );
        }
    }

    /// Two route changes at once: the second waits for the first's
    /// restart to claim the companion, then sees it as `busy` and saves
    /// nothing, so the route that restart reads is the one it reported.
    #[tokio::test]
    async fn a_second_route_change_waits_and_is_refused_busy() {
        let dir = tempfile::tempdir().unwrap();
        let (s, _) = routed(dir.path(), Ok(())).await;
        let park = Arc::new((tokio::sync::Notify::new(), tokio::sync::Notify::new()));
        let live = Arc::new(Restarts {
            park: Some(park.clone()),
            ..Arc::into_inner(Restarts::new(&s, Ok(()))).unwrap()
        });
        let s = Arc::new(Service {
            live: live.clone(),
            ..s.clone_parts()
        });
        let first = tokio::spawn({
            let s = s.clone();
            async move {
                s.set_egress(
                    "prowlarr".into(),
                    api_route(serde_json::json!({ "route": "socks5", "proxy": "10.8.0.1:1080" })),
                )
                .await
            }
        });
        let deadline = std::time::Duration::from_secs(10);
        tokio::time::timeout(deadline, park.0.notified())
            .await
            .expect("the first change never reached its restart");
        let second = tokio::spawn({
            let s = s.clone();
            async move {
                s.set_egress(
                    "prowlarr".into(),
                    api_route(serde_json::json!({ "route": "direct" })),
                )
                .await
            }
        });
        // The second is waiting for the first, whatever it has checked.
        assert!(!second.is_finished());
        park.1.notify_one();
        let first = tokio::time::timeout(deadline, first)
            .await
            .expect("the first change didn't finish")
            .unwrap()
            .unwrap();
        assert!(first.restarting);
        let second = tokio::time::timeout(deadline, second)
            .await
            .expect("the second change didn't finish")
            .unwrap();
        assert_eq!(second, Err(CompanionsError::Refused("busy")));
        assert_eq!(
            egress_row(&s.rows.0, "companions.prowlarr.egress").as_deref(),
            Some("socks5 10.8.0.1 1080 auto")
        );
        assert_eq!(live.seen().len(), 1);
    }

    /// Removed between the check and the restart: the route goes back to
    /// what it was, and the change is refused `not_installed`.
    #[tokio::test]
    async fn a_route_change_raced_by_a_removal_is_undone() {
        let dir = tempfile::tempdir().unwrap();
        let (s, live) = routed(dir.path(), Err(CompanionsError::Refused("not_installed"))).await;
        let key = "companions.prowlarr.egress";
        let direct = || api_route(serde_json::json!({ "route": "direct" }));
        assert_eq!(
            s.set_egress("prowlarr".into(), direct()).await,
            Err(CompanionsError::Refused("not_installed"))
        );
        assert_eq!(egress_row(&s.rows.0, key), None);
        set_row(&s.rows.0, key, "socks5 10.8.0.2 1080 local");
        assert_eq!(
            s.set_egress("prowlarr".into(), direct()).await,
            Err(CompanionsError::Refused("not_installed"))
        );
        assert_eq!(
            egress_row(&s.rows.0, key).as_deref(),
            Some("socks5 10.8.0.2 1080 local")
        );
        // Each was saved before its restart was asked.
        assert_eq!(
            live.seen(),
            vec![Some("direct".into()), Some("direct".into())]
        );
    }

    /// The route is shown only where Lodestar runs the companion: one you
    /// added, one found running and every one inside a container show
    /// none, since whatever runs them sets their route. One found running
    /// is yours.
    #[tokio::test]
    async fn the_route_shows_only_where_lodestar_runs_it() {
        let dir = tempfile::tempdir().unwrap();
        let s = service(dir.path(), pinned(), NATIVE, Arc::new(Unwired));
        installed(&s, dir.path(), "qbittorrent").await;
        installed(&s, dir.path(), "prowlarr").await;
        let get = |s: &Service, id: &'static str| {
            let s = s.clone_parts();
            async move { s.get(id.into()).await.unwrap() }
        };
        assert!(get(&s, "prowlarr").await.egress.is_some());
        let docker = Service {
            host: Host {
                in_container: true,
                ..NATIVE
            },
            ..s.clone_parts()
        };
        let c = get(&docker, "prowlarr").await;
        assert_eq!((c.runs, c.egress), (CompanionRuns::OwnContainer, None));
        // Published, then its journal goes: found running, not Lodestar's.
        s.manager.recover().await;
        std::fs::remove_file(dir.path().join("companions/prowlarr/state.json")).unwrap();
        let c = get(&s, "prowlarr").await;
        assert_eq!((c.runs, c.egress), (CompanionRuns::Yours, None));
        // Added by you.
        let qbt = CompanionId::parse("qbittorrent").unwrap();
        std::fs::remove_file(dir.path().join("companions/qbittorrent/state.json")).unwrap();
        set_row(
            &s.rows.0,
            &lodestar_companions::guided::origin_key(&qbt),
            "added",
        );
        let c = get(&s, "qbittorrent").await;
        assert_eq!((c.runs, c.egress), (CompanionRuns::Yours, None));
    }

    /// X-vpn-companions part 2: with a crawl interface set, each row says
    /// whether its traffic follows it, by the rule its start uses. One
    /// Lodestar runs on its direct route is bound if it can be (qBittorrent
    /// on Linux) and refused if not; one it doesn't run says so; a SOCKS5
    /// route, a companion that takes no route, and no interface say
    /// nothing.
    #[tokio::test]
    async fn rows_say_whether_they_follow_the_crawl_interface() {
        use CompanionInterface::*;
        let dir = tempfile::tempdir().unwrap();
        let plain = service(dir.path(), pinned(), NATIVE, Arc::new(Unwired));
        installed(&plain, dir.path(), "qbittorrent").await;
        installed(&plain, dir.path(), "prowlarr").await;
        let s = Service {
            crawl_interface: Some("wg0".into()),
            ..plain.clone_parts()
        };
        let get = |s: &Service, id: &'static str| {
            let s = s.clone_parts();
            async move { s.get(id.into()).await.unwrap().interface }
        };
        let bound = if cfg!(target_os = "linux") {
            Follows
        } else {
            CantFollow
        };
        assert_eq!(get(&s, "qbittorrent").await, Some(bound));
        assert_eq!(get(&s, "prowlarr").await, Some(CantFollow));
        assert_eq!(get(&s, "gluetun").await, None);
        // A name the crawl takes but qBittorrent's config can't: its
        // route stays down, so it isn't started.
        let spaced = Service {
            crawl_interface: Some("Ethernet 2".into()),
            ..plain.clone_parts()
        };
        assert_eq!(get(&spaced, "qbittorrent").await, Some(CantFollow));
        // No interface: nothing to say.
        assert_eq!(get(&plain, "qbittorrent").await, None);
        assert_eq!(get(&plain, "prowlarr").await, None);
        // Its own SOCKS5 route: the route line says where it goes.
        set_row(
            &s.rows.0,
            "companions.prowlarr.egress",
            "socks5 10.8.0.1 1080 auto",
        );
        assert_eq!(get(&s, "prowlarr").await, None);
        // In a container, it's whatever runs it that routes it.
        let docker = Service {
            host: CONTAINER,
            ..s.clone_parts()
        };
        assert_eq!(get(&docker, "prowlarr").await, Some(NotRunByLodestar));
        assert_eq!(get(&docker, "gluetun").await, None);
        // Added by you: never rebound, and the row says so.
        let qbt = CompanionId::parse("qbittorrent").unwrap();
        std::fs::remove_file(dir.path().join("companions/qbittorrent/state.json")).unwrap();
        set_row(
            &s.rows.0,
            &lodestar_companions::guided::origin_key(&qbt),
            "added",
        );
        assert_eq!(get(&s, "qbittorrent").await, Some(NotRunByLodestar));
        assert_eq!(get(&plain, "qbittorrent").await, None);
    }

    fn compose_req(v: serde_json::Value) -> TemplateRequest {
        let mut r = serde_json::json!({"kind": "compose"});
        for (k, x) in v.as_object().unwrap() {
            r[k] = x.clone();
        }
        serde_json::from_value(r).unwrap()
    }

    async fn refusal(
        s: &Service,
        id: &str,
        r: TemplateRequest,
    ) -> (Option<&'static str>, &'static str) {
        match s.template(id.into(), r).await {
            Err(CompanionsError::BadInput { field, code }) => (field, code),
            other => panic!("{other:?}"),
        }
    }

    /// CMP-03: in a container, which can't see the host folder behind
    /// `/data`, a template without it is refused before anything is built,
    /// never built unchecked. (Its overlap rule is the generator's own,
    /// tested in `lodestar-companions`; the folder reaching the input is
    /// `the_data_folder_reaches_the_template_input`.)
    #[tokio::test]
    async fn a_container_template_without_the_host_data_folder_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let s = service(dir.path(), pinned(), CONTAINER, Arc::new(Unwired));
        assert_eq!(
            refusal(
                &s,
                "qbittorrent",
                compose_req(serde_json::json!({
                "config_dir": "/srv/apps/qbit"}))
            )
            .await,
            (Some("data_dir"), DATA_DIR_REQUIRED)
        );
        // An empty one counts as none.
        assert_eq!(
            refusal(
                &s,
                "qbittorrent",
                compose_req(serde_json::json!({
                "data_dir": "", "config_dir": "/srv/apps/qbit"}))
            )
            .await,
            (Some("data_dir"), DATA_DIR_REQUIRED)
        );
        // A template that isn't built (here, its downloads are in
        // Lodestar's data folder) keeps nothing.
        let row = guided::folders_key(&CompanionId::parse("qbittorrent").unwrap());
        assert!(
            s.template(
                "qbittorrent".into(),
                compose_req(serde_json::json!({"data_dir": "/srv/lodestar",
                    "config_dir": "/srv/apps/qbit", "downloads": "/srv/lodestar/downloads"})),
            )
            .await
            .is_err()
        );
        assert_eq!(egress_row(&s.rows.0, &row), None);
    }

    /// CMP-03: the folders a built template mounts are kept, and become
    /// every other companion's `taken`, never its own, so it can be built
    /// again with them; a rebuild adds to them, since a container from the
    /// earlier template may still mount the first. Before, `taken` was
    /// always empty: Prowlarr's settings folder could become qBittorrent's
    /// downloads folder. (The generator refuses an overlap with `taken`:
    /// `lodestar-companions`' tests.)
    #[test]
    fn kept_folders_are_taken_by_other_companions_only() {
        let dir = tempfile::tempdir().unwrap();
        let s = service(dir.path(), pinned(), CONTAINER, Arc::new(Unwired));
        let (qbt, prowlarr) = (
            CompanionId::parse("qbittorrent").unwrap(),
            CompanionId::parse("prowlarr").unwrap(),
        );
        let req = |config: &str| {
            compose_req(serde_json::json!({"data_dir": "/srv/lodestar", "config_dir": config}))
        };
        let built = |config: &str| s.input(&prowlarr, &req(config)).unwrap();
        s.remember(&prowlarr, &built("/srv/apps/prowlarr")).unwrap();
        s.remember(&prowlarr, &built("/srv/apps/prowlarr2"))
            .unwrap();
        // Twice the same: kept once.
        s.remember(&prowlarr, &built("/srv/apps/prowlarr")).unwrap();
        let taken = |id: &CompanionId| -> Vec<String> {
            s.input(id, &req("/srv/apps/x"))
                .unwrap()
                .taken
                .iter()
                .map(|t| t.as_str().to_owned())
                .collect()
        };
        assert_eq!(taken(&qbt), ["/srv/apps/prowlarr", "/srv/apps/prowlarr2"]);
        assert!(taken(&prowlarr).is_empty());
    }

    /// CMP-03, review B1: the kept folders share the `companions.` prefix
    /// with the sealed credential rows, which are blobs; a template is
    /// still built (its folders read) once a credential is saved.
    #[test]
    fn kept_folders_are_read_beside_sealed_credentials() {
        let dir = tempfile::tempdir().unwrap();
        let s = service(dir.path(), pinned(), CONTAINER, Arc::new(Unwired));
        stored(&s, "qbittorrent", Field::WebUiPassword);
        set_row(
            &s.rows.0,
            &guided::folders_key(&CompanionId::parse("qbittorrent").unwrap()),
            "/srv/apps/qbit",
        );
        let req = compose_req(
            serde_json::json!({"data_dir": "/srv/lodestar", "config_dir": "/srv/apps/prowlarr"}),
        );
        let input = s
            .input(&CompanionId::parse("prowlarr").unwrap(), &req)
            .unwrap();
        assert_eq!(
            input.taken.iter().map(HostPath::as_str).collect::<Vec<_>>(),
            ["/srv/apps/qbit"]
        );
    }

    /// CMP-03, review I1: gluetun's companion-files folder is checked
    /// against every companion's kept folders, the routed companion's own
    /// older ones included: a rebuilt qBittorrent's earlier `/srv/q`, which
    /// its old container may still write, can't hold what gluetun runs as
    /// root.
    #[test]
    fn the_companion_files_folder_is_none_of_the_routed_companions_old_folders() {
        let dir = tempfile::tempdir().unwrap();
        let s = service(dir.path(), pinned(), CONTAINER, Arc::new(Unwired));
        let qbt = CompanionId::parse("qbittorrent").unwrap();
        set_row(&s.rows.0, &guided::folders_key(&qbt), "/srv/q");
        let r = unraid_gluetun(serde_json::json!({"companions_dir": "/srv/q/files"}));
        let input = s.input(&qbt, &r).unwrap();
        // The companion-files mount is there: the folder is checked.
        let mounted = Container {
            root: dir.path().to_path_buf(),
            mountinfo: String::new(),
            owner: 0,
        };
        assert_eq!(
            s.companion_files_at(&r, &input, &mounted).err(),
            Some(CompanionsError::BadInput {
                field: Some("companions_dir"),
                code: "inside_other_companion"
            })
        );
    }

    /// CMP-03: the companion-files folder a gluetun template mounts, whose
    /// post-rules gluetun runs as root, is kept apart from any one
    /// companion's folders: it's every template's `files` (no companion's
    /// folder may overlap it), its own included, since every gluetun
    /// template shares it. (The generator's use of `files`:
    /// `lodestar-companions`' tests.)
    #[test]
    fn the_gluetun_companion_files_folder_is_kept_for_every_template() {
        let dir = tempfile::tempdir().unwrap();
        let s = service(dir.path(), pinned(), CONTAINER, Arc::new(Unwired));
        let qbt = CompanionId::parse("qbittorrent").unwrap();
        let req = compose_req(serde_json::json!({"data_dir": "/srv/lodestar",
            "config_dir": "/srv/apps/qbit", "downloads": "/srv/downloads"}));
        let mut input = s.input(&qbt, &req).unwrap();
        input.gluetun_paths = Some(lodestar_companions::compose::GluetunPaths {
            companions: HostPath::parse("/srv/lodestar-companions").unwrap(),
        });
        s.remember(&qbt, &input).unwrap();
        for id in ["qbittorrent", "prowlarr"] {
            let i = s.input(&CompanionId::parse(id).unwrap(), &req).unwrap();
            assert_eq!(
                i.files.iter().map(HostPath::as_str).collect::<Vec<_>>(),
                ["/srv/lodestar-companions"],
                "{id}"
            );
            // Never one companion's taken folder.
            assert!(
                !i.taken
                    .iter()
                    .any(|t| t.as_str() == "/srv/lodestar-companions")
            );
        }
    }

    /// CMP-02: a native qBittorrent's first install takes a downloads
    /// folder, checked as every start checks it: an existing folder outside
    /// Lodestar's data folder and its own folder, which a removal deletes.
    /// An update keeps the saved one; a companion that downloads nothing
    /// takes none; one that can't be installed here is asked for none.
    #[cfg(unix)]
    #[test]
    fn a_first_native_qbittorrent_install_takes_a_downloads_folder() {
        let name = "companions::tests::a_first_native_qbittorrent_install_takes_a_downloads_folder";
        let Some((_t, dir, people)) = with_a_home_of_its_own(name) else {
            return;
        };
        let s = native_in(&dir);
        let (qbt, prowlarr) = (
            CompanionId::parse("qbittorrent").unwrap(),
            CompanionId::parse("prowlarr").unwrap(),
        );
        let outside = dir.join("downloads");
        let inside = s.data.join("companions/qbittorrent/downloads");
        for d in [&outside, &inside, &s.data.join("library")] {
            md(d).unwrap();
        }
        let check = |id: &CompanionId, given: Option<&Path>| {
            s.downloads_check(id, given.map(|p| p.to_str().unwrap()), true)
        };
        let refused = |code| {
            Err(CompanionsError::BadInput {
                field: Some("downloads"),
                code,
            })
        };
        assert_eq!(check(&qbt, None), refused("downloads_required"));
        // Its account's home, what holds it and what's hidden in it, each a
        // path that's fine by its form.
        for bad in [people.join("me"), people.clone(), people.join("link")] {
            assert!(HostPath::parse(bad.to_str().unwrap()).is_ok());
            assert_eq!(check(&qbt, Some(&bad)), refused("bad_downloads"), "{bad:?}");
        }
        assert!(check(&qbt, Some(&people.join("me/dl"))).is_ok());
        let real = std::fs::canonicalize(&outside).unwrap();
        assert_eq!(
            check(&qbt, Some(&outside)),
            Ok(Some(real.to_str().unwrap().to_owned()))
        );
        assert_eq!(
            check(&qbt, Some(&inside)),
            refused("downloads_inside_companion")
        );
        assert_eq!(
            check(&qbt, Some(&s.data.join("library"))),
            refused("downloads_overlap_data")
        );
        assert_eq!(check(&qbt, Some(&dir)), refused("downloads_overlap_data"));
        assert_eq!(
            check(&qbt, Some(&dir.join("missing"))),
            refused("downloads_not_found")
        );
        assert_eq!(
            s.downloads_check(&qbt, Some("relative/dl"), true),
            refused("bad_downloads")
        );
        assert_eq!(
            check(&prowlarr, Some(&outside)),
            refused("takes_no_downloads")
        );
        assert_eq!(check(&prowlarr, None), Ok(None));
        // Not installable here: the manager refuses it for its own reason.
        assert_eq!(s.downloads_check(&qbt, None, false), Ok(None));
        // An update keeps the saved one.
        s.save_downloads(&qbt, Some(real.to_str().unwrap()))
            .unwrap();
        assert_eq!(check(&qbt, None), Ok(None));
    }

    /// A folder this process can't write is refused at install (the
    /// systemd unit's read-only file system): the probe creates and
    /// deletes one file, and fails where nothing can be created.
    #[cfg(unix)]
    #[test]
    fn the_write_probe_leaves_nothing() {
        let (_t, dir) = plain_tmp();
        assert!(writable(&dir));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        let file = dir.join("file");
        std::fs::write(&file, "x").unwrap();
        assert!(!writable(&file));
        assert!(!writable(&dir.join("missing")));
    }

    /// How far a start got is the answer to the install and what the row
    /// says, also once the install is undone; nothing else outlasts it.
    #[test]
    fn an_undone_install_still_says_why() {
        let home = Path::new("/data/home");
        for code in START_CODES {
            let e = ManagerError::Step {
                step: "health",
                code,
            };
            assert_eq!(super::refused(e), CompanionsError::Refused(code));
            // Lodestar still trying to start it hides nothing.
            for supervised in [false, true] {
                let f = failure_shown(code, supervised, home).unwrap();
                assert_eq!((f.code.as_str(), &f.file, &f.setting), (code, &None, &None));
                assert!(failure_on_row(&f, true, CompanionRuns::Lodestar));
                assert!(failure_on_row(&f, false, CompanionRuns::Lodestar));
                assert!(!failure_on_row(&f, false, CompanionRuns::Yours));
            }
        }
        let f = failure_shown("unhealthy", false, home).unwrap();
        assert!(failure_on_row(&f, true, CompanionRuns::Lodestar));
        assert!(!failure_on_row(&f, false, CompanionRuns::Lodestar));
    }

    /// Starts anything; nothing it starts gets well, and it ended.
    #[cfg(target_os = "linux")]
    struct NeverWell;

    #[cfg(target_os = "linux")]
    impl Run for NeverWell {
        fn start(&self, _: Launch) -> BoxFuture<'_, Result<(), &'static str>> {
            Box::pin(async { Ok(()) })
        }
        fn healthy<'a>(&'a self, _: &'a CompanionId, _: &'a Target) -> BoxFuture<'a, bool> {
            Box::pin(async { false })
        }
        fn stop<'a>(&'a self, _: &'a CompanionId) -> BoxFuture<'a, ()> {
            Box::pin(async {})
        }
        fn ready_run(&self, _: &CompanionId) -> Option<u64> {
            None
        }
        fn recheck<'a>(&'a self, _: &'a CompanionId, _: &'a Target) -> BoxFuture<'a, bool> {
            Box::pin(async { false })
        }
        fn refusal(&self, _: &CompanionId) -> Option<&'static str> {
            None
        }
        fn outcome(&self, _: &CompanionId) -> Option<Outcome> {
            Some(Outcome::Ended(1))
        }
        fn keep_log(&self, _: &CompanionId) {}
    }

    /// The row of an install that was undone says why, and its log can be
    /// read; one that was never tried has neither.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn an_undone_installs_row_has_its_reason_and_its_log() {
        use lodestar_companions::state::{Op, OpKind, Record, Step, save};
        let dir = tempfile::tempdir().unwrap();
        let live = Arc::new(Ring("canary".into()));
        let s = service_with(dir.path(), pinned(), NATIVE, live, Arc::new(NeverWell));
        let not = Err(CompanionsError::Refused("not_installed"));
        assert_eq!(s.get("qbittorrent".into()).await.unwrap().failure, None);
        assert_eq!(s.logs("qbittorrent".into()).await, not);

        installed(&s, dir.path(), "qbittorrent").await;
        stored(&s, "qbittorrent", Field::WebUiPassword);
        let qbt = CompanionId::parse("qbittorrent").unwrap();
        let version = Version::parse("5.1.2").unwrap();
        let home = dir.path().join("companions/qbittorrent");
        std::fs::create_dir_all(home.join(version.as_str())).unwrap();
        assert!(s.manager.start(&qbt).await.is_err());
        assert_eq!(s.manager.not_configured(&qbt), Some("start_ended"));

        // Undone, as a first install is.
        let op = Op {
            kind: OpKind::Install,
            version: Some(version),
            step: Step::Committed,
        };
        let undone = Record {
            installed: None,
            op: Some(op),
        };
        save(&home, &undone).unwrap();
        s.manager.recover().await;
        let row = s.get("qbittorrent".into()).await.unwrap();
        assert_eq!((row.installed, row.runs), (None, CompanionRuns::Lodestar));
        assert_eq!(row.failure.unwrap().code, "start_ended");
        assert_eq!(s.logs("qbittorrent".into()).await.unwrap().len(), 1);
    }

    /// What a failed install puts back: the folder saved before it, or none.
    #[tokio::test]
    async fn a_failed_install_puts_its_own_folder_back() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(dir.path());
        let qbt = CompanionId::parse("qbittorrent").unwrap();
        for previous in [Some("/srv/own"), None] {
            save_downloads(&store, &qbt, Some("/srv/new")).unwrap();
            let undone = put_back(store.clone(), qbt.clone(), previous.map(str::to_owned));
            for _ in 0..2 {
                undone();
                assert_eq!(downloads_row(&store, &qbt), previous.map(PathBuf::from));
            }
        }
    }

    /// Starts anything, and notes the folder its sandbox would be given.
    #[cfg(target_os = "linux")]
    struct Granted(CompanionRoutes, Mutex<Vec<Option<PathBuf>>>);

    #[cfg(target_os = "linux")]
    impl Run for Granted {
        fn start(&self, l: Launch) -> BoxFuture<'_, Result<(), &'static str>> {
            Box::pin(async move {
                let pre = self.0.route(&l.id).await.ok_or("no_route")?;
                self.1.lock().unwrap().push(pre.downloads);
                Ok(())
            })
        }
        fn healthy<'a>(&'a self, _: &'a CompanionId, _: &'a Target) -> BoxFuture<'a, bool> {
            Box::pin(async { false })
        }
        fn stop<'a>(&'a self, _: &'a CompanionId) -> BoxFuture<'a, ()> {
            Box::pin(async {})
        }
        fn ready_run(&self, _: &CompanionId) -> Option<u64> {
            None
        }
        fn recheck<'a>(&'a self, _: &'a CompanionId, _: &'a Target) -> BoxFuture<'a, bool> {
            Box::pin(async { false })
        }
        fn refusal(&self, _: &CompanionId) -> Option<&'static str> {
            None
        }
        fn outcome(&self, _: &CompanionId) -> Option<Outcome> {
            None
        }
        fn keep_log(&self, _: &CompanionId) {}
    }

    /// Lodestar crashed in the middle of an update that changed the
    /// downloads folder: the earlier version starts with the one folder
    /// that's saved, the new one, and saves there too.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn after_a_crash_in_an_update_the_earlier_version_has_one_folder() {
        use lodestar_companions::state::{Op, OpKind, Record, Step, save};
        let (_t, dir) = plain_tmp();
        let [(_a, own), (_b, new)] = [plain_tmp(), plain_tmp()];
        let s = service(&dir, pinned(), NATIVE, Arc::new(Unwired));
        installed(&s, &dir, "qbittorrent").await;
        stored(&s, "qbittorrent", Field::WebUiPassword);
        let qbt = CompanionId::parse("qbittorrent").unwrap();
        // The folder it had, then what an update saves ahead of its install.
        s.save_downloads(&qbt, own.to_str()).unwrap();
        s.save_downloads(&qbt, new.to_str()).unwrap();
        let store = s.rows.0.clone();
        drop(s);
        let home = dir.join("companions/qbittorrent");
        let [old, next] = ["5.1.2", "9.9.9"].map(|v| Version::parse(v).unwrap());
        for v in [&old, &next] {
            std::fs::create_dir_all(home.join(v.as_str())).unwrap();
        }
        let op = Op {
            kind: OpKind::Update,
            version: Some(next),
            step: Step::Committed,
        };
        let crashed = Record {
            installed: Some(old),
            op: Some(op),
        };
        save(&home, &crashed).unwrap();

        let run = Arc::new(Granted(
            CompanionRoutes::new(store.clone()),
            Mutex::default(),
        ));
        let (m, _) = manager_with(
            dir.clone(),
            store.clone(),
            pinned(),
            NATIVE,
            run.clone(),
            Arc::new(Unwired),
        )
        .unwrap();
        m.recover().await;
        // Its health is refused here: only what it's started with counts.
        m.start(&qbt).await.unwrap_err();
        assert_eq!(*run.1.lock().unwrap(), [Some(new.clone())]);
        let configured = configured_downloads(&store, &qbt).unwrap();
        assert_eq!(configured.save_path().as_str(), new.to_str().unwrap());
    }

    /// CMP-02: the saved folder reaches each start (its grant) and each
    /// configuration (qBittorrent's save path); removing it names the
    /// folder as kept, clears the row, and leaves the folder.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_downloads_folder_reaches_each_start_and_survives_removal() {
        let (_t, dir) = plain_tmp();
        let s = service(&dir, pinned(), NATIVE, Arc::new(Unwired));
        let qbt = CompanionId::parse("qbittorrent").unwrap();
        let (_d, outside) = plain_tmp();
        let folder = outside.to_str().unwrap();
        let routes = CompanionRoutes::new(s.rows.0.clone());
        // Without its folder a native qBittorrent isn't started (I1).
        assert!(routes.route(&qbt).await.is_none());
        s.save_downloads(&qbt, Some(folder)).unwrap();
        assert_eq!(
            routes.route(&qbt).await.unwrap().downloads,
            Some(outside.clone())
        );
        let configured = configured_downloads(&s.rows.0, &qbt).unwrap();
        assert_eq!(configured.save_path().as_str(), folder);
        // Prowlarr saves nothing.
        let prowlarr = CompanionId::parse("prowlarr").unwrap();
        assert_eq!(routes.route(&prowlarr).await.unwrap().downloads, None);
        installed(&s, &dir, "qbittorrent").await;
        let plan = s.removal("qbittorrent".into()).await.unwrap();
        assert!(
            plan.deletes.contains(&RemovalItem {
                kind: RemovalItemKind::Kept,
                name: folder.to_owned(),
            }),
            "{plan:?}"
        );
        let done = s.remove("qbittorrent".into()).await.unwrap();
        assert!(done.deletes.iter().any(|d| d.kind == RemovalItemKind::Kept));
        assert_eq!(egress_row(&s.rows.0, &guided::downloads_key(&qbt)), None);
        assert!(outside.is_dir());
    }

    /// CMP-03: removing a companion clears the folders its template
    /// mounted, so they can be given to another one again.
    #[tokio::test]
    async fn removal_clears_the_template_folders() {
        let dir = tempfile::tempdir().unwrap();
        let s = service(dir.path(), pinned(), NATIVE, Arc::new(Unwired));
        installed(&s, dir.path(), "qbittorrent").await;
        let key = guided::folders_key(&CompanionId::parse("qbittorrent").unwrap());
        set_row(&s.rows.0, &key, "/srv/apps/qbit");
        let plan = s.removal("qbittorrent".into()).await.unwrap();
        assert!(plan.deletes.iter().any(|d| d.name == key), "{plan:?}");
        s.remove("qbittorrent".into()).await.unwrap();
        assert_eq!(egress_row(&s.rows.0, &key), None);
    }

    /// Past the API's check, the binary refuses the routes it doesn't
    /// offer with the API's own code.
    #[tokio::test]
    async fn an_unoffered_route_is_refused_as_the_api_refuses_it() {
        let dir = tempfile::tempdir().unwrap();
        let (s, live) = routed(dir.path(), Ok(())).await;
        for route in ["interface", "bind_address"] {
            assert_eq!(
                s.set_egress(
                    "prowlarr".into(),
                    api_route(serde_json::json!({ "route": route }))
                )
                .await,
                Err(CompanionsError::Refused("route_unavailable"))
            );
        }
        assert!(live.seen().is_empty());
    }

    /// A route the companion can't follow is refused before it's saved:
    /// qBittorrent binds an interface or an address, never a SOCKS5 proxy,
    /// so of the routes offered here it follows only direct.
    #[tokio::test]
    async fn a_route_it_cant_follow_is_refused_before_saving() {
        let dir = tempfile::tempdir().unwrap();
        let (s, live) = routed(dir.path(), Ok(())).await;
        installed(&s, dir.path(), "qbittorrent").await;
        let socks =
            || api_route(serde_json::json!({ "route": "socks5", "proxy": "10.8.0.1:1080" }));
        assert_eq!(
            s.set_egress("qbittorrent".into(), socks()).await,
            Err(CompanionsError::Refused("cant_follow_route"))
        );
        assert_eq!(egress_row(&s.rows.0, "companions.qbittorrent.egress"), None);
        assert!(live.seen().is_empty());
        let got = s
            .set_egress(
                "qbittorrent".into(),
                api_route(serde_json::json!({ "route": "direct" })),
            )
            .await
            .unwrap();
        assert!(got.restarting);
        // Prowlarr follows SOCKS5.
        assert!(
            s.set_egress("prowlarr".into(), socks())
                .await
                .unwrap()
                .restarting
        );
        assert_eq!(live.seen().len(), 2);
    }

    /// Test setup that doesn't depend on the umask: folders 0755 (and their
    /// parent), files 0644, as Docker and a default umask would leave them.
    #[cfg(unix)]
    fn md(p: impl AsRef<Path>) -> std::io::Result<()> {
        let p = p.as_ref();
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(p)?;
        for q in [Some(p), p.parent()].into_iter().flatten() {
            std::fs::set_permissions(q, std::fs::Permissions::from_mode(0o755))?;
        }
        Ok(())
    }

    #[cfg(unix)]
    fn wf(p: impl AsRef<Path>, text: impl AsRef<[u8]>) -> std::io::Result<()> {
        let p = p.as_ref();
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(p, text)?;
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o644))
    }

    // ─── companion files (X-gluetun-templates-hostfile) ─────────────────

    /// A native service whose data folder is `<dir>/data`.
    #[cfg(unix)]
    fn native_in(dir: &Path) -> Service {
        let data = dir.join("data");
        md(&data).unwrap();
        Service {
            data,
            ..service(dir, pinned(), NATIVE, Arc::new(Unwired)).clone_parts()
        }
    }

    fn unraid_gluetun(extra: serde_json::Value) -> TemplateRequest {
        // In a container Lodestar's host data folder is required (CMP-03).
        let mut v = serde_json::json!({"kind": "unraid", "data_dir": "/srv/lodestar"});
        for (k, x) in extra.as_object().unwrap() {
            v[k] = x.clone();
        }
        serde_json::from_value(v).unwrap()
    }

    /// A temporary folder without a dot in its path, which the folder
    /// rules refuse.
    #[cfg(unix)]
    fn plain_tmp() -> (tempfile::TempDir, PathBuf) {
        let t = tempfile::Builder::new().prefix("t").tempdir().unwrap();
        let p = std::fs::canonicalize(t.path()).unwrap();
        (t, p)
    }

    /// Runs the test `name` again in a process of its own whose `HOME` is
    /// `<people>/me`: there, a temporary folder and `<people>`; here,
    /// `None`, once it passed.
    #[cfg(unix)]
    fn with_a_home_of_its_own(name: &str) -> Option<(tempfile::TempDir, PathBuf, PathBuf)> {
        const AGAIN: &str = "LODESTAR_TEST_OWN_HOME";
        if let Some(people) = std::env::var_os(AGAIN) {
            let (t, dir) = plain_tmp();
            return Some((t, dir, people.into()));
        }
        let (_t, dir) = plain_tmp();
        for d in ["me/.config", "me/dl"] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
        }
        std::os::unix::fs::symlink(dir.join("me/.config"), dir.join("link")).unwrap();
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name])
            .env("HOME", dir.join("me"))
            .env(AGAIN, &dir)
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success() && said.contains("1 passed"), "{said}");
        None
    }

    #[cfg(unix)]
    const RULES: &str = lodestar_companions::compose::GLUETUN_POST_RULES;

    #[cfg(unix)]
    #[test]
    fn natively_only_a_named_folder_is_used() {
        let (_t, dir) = plain_tmp();
        let s = native_in(&dir);
        // None named: you save the file yourself.
        let r = unraid_gluetun(serde_json::json!({}));
        let input = s
            .input(&CompanionId::parse("qbittorrent").unwrap(), &r)
            .unwrap();
        assert_eq!(s.companion_files(&r, &input).unwrap(), None);
        // Named: saved there.
        let root = dir.join("cfiles");
        let r = unraid_gluetun(serde_json::json!({"companions_dir": root.to_str().unwrap()}));
        let input = s
            .input(&CompanionId::parse("qbittorrent").unwrap(), &r)
            .unwrap();
        let (paths, local) = s.companion_files(&r, &input).unwrap().unwrap();
        assert_eq!(local, root);
        assert_eq!(
            paths.post_rules(),
            format!("{}/gluetun/post-rules.txt", root.display())
        );
        assert!(save_native(&local, &s.data).unwrap());
        assert_eq!(
            std::fs::read_to_string(root.join("gluetun/post-rules.txt")).unwrap(),
            RULES
        );
        // Again: already in place.
        assert!(save_native(&local, &s.data).unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn natively_a_file_holding_something_else_is_left_alone() {
        let (_t, dir) = plain_tmp();
        let root = dir.join("companions");
        md(root.join("gluetun")).unwrap();
        wf(root.join("gluetun/post-rules.txt"), "mine\n").unwrap();
        md(dir.join("data")).unwrap();
        assert_eq!(post_rules::save_native(&root, &dir.join("data")), Ok(false));
        assert_eq!(
            std::fs::read_to_string(root.join("gluetun/post-rules.txt")).unwrap(),
            "mine\n"
        );
    }

    /// Whatever the umask: a folder it creates is 0755, so a group-writable
    /// umask (002, common on desktops) doesn't make it refuse its own. The
    /// umask is process-wide, so the check runs in a child test process.
    #[cfg(unix)]
    #[test]
    fn natively_new_folders_are_0755_whatever_the_umask() {
        let exe = std::env::current_exe().unwrap();
        let out = std::process::Command::new("sh")
            .args(["-c", "umask 002 && exec \"$0\" \"$@\""])
            .arg(exe)
            .args([
                "companions::tests::under_umask_002",
                "--exact",
                "--ignored",
                "--test-threads=1",
            ])
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success() && text.contains("1 passed"), "{text}");
    }

    /// Run by the test above, in a process whose umask is 002.
    #[cfg(unix)]
    #[test]
    #[ignore = "run by natively_new_folders_are_0755_whatever_the_umask"]
    fn under_umask_002() {
        use std::os::unix::fs::PermissionsExt;
        let (_t, dir) = plain_tmp();
        md(dir.join("data")).unwrap();
        let probe = dir.join("probe");
        std::fs::create_dir(&probe).unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode(&probe), 0o775, "the umask is 002 here");
        let root = dir.join("c");
        assert_eq!(post_rules::save_native(&root, &dir.join("data")), Ok(true));
        assert_eq!(mode(&root), 0o755);
        assert_eq!(mode(&root.join("gluetun")), 0o755);
        assert_eq!(mode(&root.join("gluetun/post-rules.txt")), 0o644);
    }

    #[cfg(unix)]
    #[test]
    fn natively_a_folder_others_can_write_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let (_t, dir) = plain_tmp();
        md(dir.join("data")).unwrap();
        let root = dir.join("open");
        md(&root).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert_eq!(
            post_rules::save_native(&root, &dir.join("data")),
            Err(post_rules::NativeError::Shared)
        );
        assert!(!root.join("gluetun").exists(), "nothing is made in it");
    }

    /// A link anywhere in the parent's path is refused by the open itself,
    /// not only by the earlier comparison.
    #[cfg(target_os = "linux")]
    #[test]
    fn natively_no_link_is_followed_on_the_way() {
        let (_t, dir) = plain_tmp();
        md(dir.join("real/inner")).unwrap();
        std::os::unix::fs::symlink(dir.join("real"), dir.join("link")).unwrap();
        let real = post_rules::open_no_links(&dir.join("real/inner"));
        assert!(real.unwrap().is_some());
        let link = post_rules::open_no_links(&dir.join("link/inner"));
        assert_eq!(link.err(), Some(rustix::io::Errno::LOOP));
    }

    #[cfg(unix)]
    #[test]
    fn natively_the_data_folder_is_never_written_however_its_reached() {
        let (_t, dir) = plain_tmp();
        let data = dir.join("real-data");
        md(&data).unwrap();
        // Lodestar reaches its data folder through a link.
        std::os::unix::fs::symlink(&data, dir.join("data-link")).unwrap();
        let via = dir.join("data-link");
        for root in [data.join("x"), data.clone(), dir.clone()] {
            assert_eq!(
                post_rules::save_native(&root, &via),
                Err(post_rules::NativeError::Data),
                "{}",
                root.display()
            );
        }
        assert!(!data.join("x").exists(), "nothing is created first");
    }

    #[cfg(unix)]
    #[test]
    fn natively_a_folder_reached_through_a_link_is_refused_before_anything_is_made() {
        let (_t, dir) = plain_tmp();
        let real = dir.join("real");
        md(&real).unwrap();
        std::os::unix::fs::symlink(&real, dir.join("link")).unwrap();
        let data = dir.join("data");
        md(&data).unwrap();
        assert_eq!(
            post_rules::save_native(&dir.join("link/companions"), &data),
            Err(post_rules::NativeError::Link)
        );
        assert!(!real.join("companions").exists());
        // The folder itself a link, or its gluetun one.
        assert_eq!(
            post_rules::save_native(&dir.join("link"), &data),
            Err(post_rules::NativeError::Link)
        );
        let root = dir.join("c");
        md(&root).unwrap();
        std::os::unix::fs::symlink(&real, root.join("gluetun")).unwrap();
        assert_eq!(
            post_rules::save_native(&root, &data),
            Err(post_rules::NativeError::Link)
        );
        assert_eq!(std::fs::read_dir(&real).unwrap().count(), 0);
        // A missing parent can't be created through.
        assert_eq!(
            post_rules::save_native(&dir.join("no/such"), &data),
            Err(post_rules::NativeError::Unwritable)
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn companion_files_never_overlap_the_data_folder_or_a_companion() {
        let (_t, dir) = plain_tmp();
        let s = native_in(&dir);
        let data = s.data.to_str().unwrap().to_owned();
        for (given, code) in [
            (data.clone(), "inside_data_folder"),
            (format!("{data}/companions"), "inside_data_folder"),
            (dir.to_str().unwrap().into(), "inside_data_folder"),
            (
                "/mnt/user/appdata/lodestar/companions/x".into(),
                "inside_data_folder",
            ),
            (
                "/mnt/user/appdata/qbittorrent/x".into(),
                "inside_other_companion",
            ),
        ] {
            let r = unraid_gluetun(serde_json::json!({"companions_dir": given}));
            assert_eq!(
                s.template("gluetun".into(), r).await.err(),
                Some(CompanionsError::BadInput {
                    field: Some("companions_dir"),
                    code
                }),
                "{given}"
            );
        }
        // The routed companion's own folders: it could rewrite the rules.
        let r = unraid_gluetun(serde_json::json!({
            "route": "gluetun", "config_dir": "/srv/q", "downloads": "/srv/d",
            "companions_dir": "/srv/q/companions"
        }));
        assert_eq!(
            s.template("qbittorrent".into(), r).await.err(),
            Some(CompanionsError::BadInput {
                field: Some("companions_dir"),
                code: "inside_other_companion"
            })
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_refused_template_saves_nothing() {
        let (_t, dir) = plain_tmp();
        let s = native_in(&dir);
        let root = dir.join("cfiles");
        let at = root.to_str().unwrap();
        // FlareSolverr isn't pinned, so generation refuses.
        let extra = serde_json::json!({"route": "gluetun", "companions_dir": at});
        let got = s
            .template("flaresolverr".into(), unraid_gluetun(extra))
            .await;
        assert_eq!(got.err(), Some(CompanionsError::Refused("awaiting_pin")));
        assert!(!root.exists());
    }

    /// In a container the template uses the saved file only when the
    /// companion-files folder is set, mounted apart, and holds the exact,
    /// owner's rules. Every case runs here, whatever this machine mounts.
    #[cfg(unix)]
    #[test]
    fn in_a_container_only_a_saved_file_apart_from_the_data_folder_is_used() {
        use std::os::fd::AsFd;
        let (_t, dir) = plain_tmp();
        let s = Service {
            data: dir.join("data"),
            ..service(&dir, pinned(), CONTAINER, Arc::new(Unwired)).clone_parts()
        };
        md(&s.data).unwrap();
        let root = dir.join("cfiles");
        md(&root).unwrap();
        let apart = post_rules::fixture(&[
            ("8:1", "/srv/lodestar", &s.data, "ext4"),
            ("8:1", "/srv/lodestar-companions", &root, "ext4"),
        ]);
        let at = |mountinfo: &str| Container {
            root: root.clone(),
            mountinfo: mountinfo.to_owned(),
            owner: me(),
        };
        let named = unraid_gluetun(serde_json::json!({
            "companions_dir": "/mnt/user/appdata/lodestar-companions"
        }));
        let input = s
            .input(&CompanionId::parse("qbittorrent").unwrap(), &named)
            .unwrap();
        // Not saved yet: you save it yourself.
        assert_eq!(
            s.companion_files_at(&named, &input, &at(&apart)).unwrap(),
            None
        );
        let r = post_rules::open_dir(&root).unwrap();
        let (g, _) = post_rules::gluetun_dir(r.as_fd()).unwrap();
        post_rules::write(g.as_fd()).unwrap();
        // Saved, apart: used.
        let (paths, local) = s
            .companion_files_at(&named, &input, &at(&apart))
            .unwrap()
            .unwrap();
        assert_eq!(local, root);
        assert_eq!(
            paths.post_rules(),
            "/mnt/user/appdata/lodestar-companions/gluetun/post-rules.txt"
        );
        // Not set: never used.
        let unset = unraid_gluetun(serde_json::json!({}));
        assert_eq!(
            s.companion_files_at(&unset, &input, &at(&apart)).unwrap(),
            None
        );
        // Mounted from inside the data folder on the host, or from a table
        // that can't be read: not used, though the file is there.
        let nested = post_rules::fixture(&[
            ("8:1", "/srv/lodestar", &s.data, "ext4"),
            ("8:1", "/srv/lodestar/companions", &root, "ext4"),
        ]);
        for table in [nested.as_str(), "", "garbage"] {
            assert_eq!(
                s.companion_files_at(&named, &input, &at(table)).unwrap(),
                None,
                "{table}"
            );
        }
        // A bad host path is still refused.
        let r = unraid_gluetun(serde_json::json!({"companions_dir": "relative"}));
        assert_eq!(
            s.companion_files_at(&r, &input, &at(&apart)).err(),
            Some(CompanionsError::BadInput {
                field: Some("companions_dir"),
                code: "bad_template_input"
            })
        );
    }

    /// Without `/companions` there's never a saved file, wherever this
    /// runs (no folder is set, so nothing is read).
    #[test]
    fn in_a_container_without_the_field_nothing_is_used() {
        let dir = tempfile::tempdir().unwrap();
        let s = service(dir.path(), pinned(), CONTAINER, Arc::new(Unwired));
        let r = unraid_gluetun(serde_json::json!({}));
        let input = s
            .input(&CompanionId::parse("qbittorrent").unwrap(), &r)
            .unwrap();
        assert_eq!(s.companion_files(&r, &input).unwrap(), None);
    }

    // ─── mountinfo ──────────────────────────────────────────────────────

    #[cfg(unix)]
    fn apart(table: &str, c: &str, d: &str) -> Result<(), &'static str> {
        post_rules::mounts_apart(
            table,
            Path::new(c),
            Path::new(d),
            &["qbittorrent", "gluetun"],
        )
        .map_err(|(k, _)| k)
    }

    #[cfg(unix)]
    fn table(lines: &[(&str, &str, &str, &str)]) -> String {
        let owned: Vec<(&str, &str, PathBuf, &str)> = lines
            .iter()
            .map(|(d, r, p, t)| (*d, *r, PathBuf::from(p), *t))
            .collect();
        let refs: Vec<(&str, &str, &Path, &str)> = owned
            .iter()
            .map(|(d, r, p, t)| (*d, *r, p.as_path(), *t))
            .collect();
        post_rules::fixture(&refs)
    }

    #[cfg(unix)]
    #[test]
    fn mounts_nested_either_way_or_equal_are_refused() {
        let cases = [
            // (companions root, data root, verdict)
            ("/srv/lodestar-companions", "/srv/lodestar", Ok(())),
            ("/srv/lodestar/companions", "/srv/lodestar", Err("nested")),
            ("/srv/lodestar", "/srv/lodestar", Err("nested")),
            ("/srv", "/srv/lodestar", Err("nested")),
            ("/", "/srv/lodestar", Err("nested")),
        ];
        for (c, d, want) in cases {
            let t = table(&[
                ("8:1", d, "/data", "ext4"),
                ("8:1", c, "/companions", "ext4"),
            ]);
            assert_eq!(apart(&t, "/companions", "/data"), want, "{c} vs {d}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_different_device_is_apart_unless_one_is_an_unraid_share() {
        let t = table(&[
            ("8:1", "/srv/lodestar", "/data", "ext4"),
            ("8:2", "/srv/lodestar/companions", "/companions", "ext4"),
        ]);
        assert_eq!(apart(&t, "/companions", "/data"), Ok(()));
        // An Unraid user share shows a pool's files under the same paths.
        let t = table(&[
            ("0:52", "/appdata/lodestar", "/data", "btrfs"),
            (
                "0:47",
                "/appdata/lodestar/companions",
                "/companions",
                "fuse.shfs",
            ),
        ]);
        assert_eq!(apart(&t, "/companions", "/data"), Err("nested"));
        let t = table(&[
            ("0:52", "/appdata/lodestar", "/data", "btrfs"),
            (
                "0:47",
                "/appdata/lodestar-companions",
                "/companions",
                "fuse.shfs",
            ),
        ]);
        assert_eq!(apart(&t, "/companions", "/data"), Ok(()));
    }

    #[cfg(unix)]
    #[test]
    fn a_bind_of_a_subfolder_and_other_mounts_count() {
        // The data folder is a subfolder of a bigger mount.
        let t = table(&[
            ("8:1", "/srv", "/mnt", "ext4"),
            ("8:1", "/srv/x/companions", "/companions", "ext4"),
        ]);
        assert_eq!(apart(&t, "/companions", "/mnt/x"), Err("nested"));
        assert_eq!(
            apart(&t, "/companions", "/mnt/y"),
            Err("nested"),
            "inside /mnt's folder"
        );
        // Any other folder mounted here (a companion's downloads).
        let t = table(&[
            ("8:1", "/srv/lodestar", "/data", "ext4"),
            ("8:1", "/srv/downloads", "/downloads", "ext4"),
            ("8:1", "/srv/downloads/companions", "/companions", "ext4"),
        ]);
        assert_eq!(apart(&t, "/companions", "/data"), Err("nested"));
        // Pseudo filesystems never count; docker's own files don't nest.
        let t = format!(
            "{}{}",
            table(&[
                ("8:1", "/srv/lodestar", "/data", "ext4"),
                ("8:1", "/srv/lodestar-companions", "/companions", "ext4"),
                (
                    "8:1",
                    "/var/lib/docker/containers/abc/hosts",
                    "/etc/hosts",
                    "ext4"
                ),
            ]),
            "40 21 0:5 / /proc rw - proc proc rw\n41 21 0:6 / /dev rw - tmpfs tmpfs rw\n"
        );
        assert_eq!(apart(&t, "/companions", "/data"), Ok(()));
    }

    /// ZFS (Unraid 6.12+): every dataset has its own device and shows its
    /// root relative to the dataset, so the dataset's path in the pool is
    /// put in front and datasets of one pool count as the same files.
    #[cfg(unix)]
    #[test]
    fn zfs_datasets_compare_as_paths_in_their_pool() {
        let base = "21 1 0:30 / / rw - overlay overlay rw\n";
        let zfs = |id: u32, dev: &str, root: &str, point: &str, ds: &str| {
            format!("{id} 21 {dev} {root} {point} rw shared:1 - zfs {ds} rw\n")
        };
        // An appdata share of its own: another companion's folder.
        let t = format!(
            "{base}{}{}",
            zfs(30, "0:60", "/lodestar", "/data", "cache/appdata"),
            zfs(
                31,
                "0:60",
                "/qbittorrent/lodestar",
                "/companions",
                "cache/appdata"
            ),
        );
        assert_eq!(apart(&t, "/companions", "/data"), Err("nested"));
        // A child dataset inside the data folder: another device, one pool.
        let t = format!(
            "{base}{}{}",
            zfs(30, "0:60", "/lodestar", "/data", "cache/appdata"),
            zfs(31, "0:61", "/", "/companions", "cache/appdata/lodestar/c"),
        );
        assert_eq!(apart(&t, "/companions", "/data"), Err("nested"));
        // The data folder by its pool path, the companion-files folder by
        // the user share.
        let t = format!(
            "{base}{}32 21 0:47 /appdata/lodestar/c /companions rw - fuse.shfs shfs rw\n",
            zfs(30, "0:60", "/lodestar", "/data", "cache/appdata"),
        );
        assert_eq!(apart(&t, "/companions", "/data"), Err("nested"));
        // Siblings, and another pool, are apart.
        let t = format!(
            "{base}{}{}",
            zfs(30, "0:60", "/lodestar", "/data", "cache/appdata"),
            zfs(
                31,
                "0:60",
                "/lodestar-companions",
                "/companions",
                "cache/appdata"
            ),
        );
        assert_eq!(apart(&t, "/companions", "/data"), Ok(()));
        let t = format!(
            "{base}{}{}",
            zfs(30, "0:60", "/lodestar", "/data", "cache/appdata"),
            zfs(31, "0:70", "/lodestar", "/companions", "fast/other"),
        );
        assert_eq!(apart(&t, "/companions", "/data"), Ok(()));
    }

    /// Of two mounts at one point, the one on top (listed last) counts.
    #[cfg(unix)]
    #[test]
    fn a_stacked_data_mount_counts_the_one_on_top() {
        let t = table(&[
            ("8:9", "/old", "/data", "ext4"),
            ("8:1", "/srv/lodestar", "/data", "ext4"),
            ("8:1", "/srv/lodestar/c", "/companions", "ext4"),
        ]);
        assert_eq!(apart(&t, "/companions", "/data"), Err("nested"));
        let m = post_rules::parse_mountinfo(&t).unwrap();
        assert_eq!(m[2].root, ["srv", "lodestar"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_deleted_bind_source_and_a_mount_inside_are_handled() {
        // A host file replaced by rename shows `//deleted`: still read.
        let t = format!(
            "{}50 21 8:1 /var/lib/docker/containers/a/hosts//deleted /etc/hosts rw - ext4 /dev/x rw\n",
            table(&[
                ("8:1", "/srv/lodestar", "/data", "ext4"),
                ("8:1", "/srv/lodestar-companions", "/companions", "ext4"),
            ])
        );
        assert_eq!(apart(&t, "/companions", "/data"), Ok(()));
        // Something mounted inside it.
        let t = table(&[
            ("8:1", "/srv/lodestar", "/data", "ext4"),
            ("8:1", "/srv/lodestar-companions", "/companions", "ext4"),
            ("8:1", "/srv/other", "/companions/gluetun", "ext4"),
        ]);
        assert_eq!(apart(&t, "/companions", "/data"), Err("nested"));
    }

    #[cfg(unix)]
    #[test]
    fn another_companions_appdata_is_refused() {
        for root in [
            "/appdata/qbittorrent/companions",
            "/appdata/Lodestar/companions",
            "/appdata/lodestar-worker/x",
        ] {
            let t = table(&[
                ("8:1", "/appdata/lodestar", "/data", "ext4"),
                ("8:1", root, "/companions", "ext4"),
            ]);
            assert_eq!(apart(&t, "/companions", "/data"), Err("nested"), "{root}");
        }
    }

    /// The configured paths may end in `/` or repeat it, as Unraid
    /// templates often write them.
    #[cfg(unix)]
    #[test]
    fn configured_paths_with_trailing_or_repeated_slashes_are_read() {
        let apart_t = table(&[
            ("8:1", "/srv/lodestar", "/data", "ext4"),
            ("8:1", "/srv/lodestar-companions", "/companions", "ext4"),
        ]);
        let nested_t = table(&[
            ("8:1", "/srv/lodestar", "/data", "ext4"),
            ("8:1", "/srv/lodestar/c", "/companions", "ext4"),
        ]);
        for (c, d) in [
            ("/companions/", "/data/"),
            ("//companions", "/data//"),
            ("/companions/.", "/./data"),
        ] {
            assert_eq!(apart(&apart_t, c, d), Ok(()), "{c} {d}");
            assert_eq!(apart(&nested_t, c, d), Err("nested"), "{c} {d}");
        }
        // A relative or `..` path is still refused.
        assert_eq!(apart(&apart_t, "companions", "/data"), Err("mounts"));
        assert_eq!(apart(&apart_t, "/companions", "/x/../data"), Err("mounts"));
    }

    #[cfg(unix)]
    #[test]
    fn mount_points_with_escaped_spaces_are_read() {
        let t = table(&[
            ("8:1", "/srv/my data", "/data", "ext4"),
            ("8:1", "/srv/my data/c", "/my companions", "ext4"),
        ]);
        assert!(t.contains("\\040"));
        assert_eq!(apart(&t, "/my companions", "/data"), Err("nested"));
        let m = post_rules::parse_mountinfo(&t).unwrap();
        assert_eq!(m[2].point, ["my companions"]);
        assert_eq!(m[2].root, ["srv", "my data", "c"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_table_that_cant_be_read_refuses() {
        let good = table(&[
            ("8:1", "/srv/lodestar", "/data", "ext4"),
            ("8:1", "/srv/lodestar-companions", "/companions", "ext4"),
        ]);
        assert_eq!(apart(&good, "/companions", "/data"), Ok(()));
        let long = format!(
            "{good}1 2 8:1 /{} /x rw - ext4 /dev/x rw\n",
            "a".repeat(9000)
        );
        let many = good.clone() + &"50 21 8:9 / /m rw - ext4 /dev/x rw\n".repeat(4100);
        for (what, t) in [
            ("empty", String::new()),
            ("too few fields", "1 2 8:1 / /\n".to_owned()),
            ("no separator", good.replace(" - ", " ")),
            ("bad device", good.replace("8:1", "8x1")),
            (
                "bad escape",
                good.replace("/srv/lodestar ", "/srv/lo\\9de "),
            ),
            (
                "relative path",
                good.replace(" /srv/lodestar ", " srv/lodestar "),
            ),
            (
                "dot dot",
                good.replace("/srv/lodestar-companions", "/srv/../x"),
            ),
            ("over-long line", long),
            ("too many lines", many),
        ] {
            assert_eq!(apart(&t, "/companions", "/data"), Err("mounts"), "{what}");
        }
        // Not a mount of its own, or a pseudo one.
        let t = table(&[("8:1", "/srv/lodestar", "/data", "ext4")]);
        assert_eq!(apart(&t, "/companions", "/data"), Err("mounts"));
        let t = table(&[
            ("8:1", "/srv/lodestar", "/data", "ext4"),
            ("0:9", "/", "/companions", "tmpfs"),
        ]);
        assert_eq!(apart(&t, "/companions", "/data"), Err("mounts"));
    }

    // ─── post_rules ─────────────────────────────────────────────────────

    #[cfg(unix)]
    fn me() -> u32 {
        rustix::process::geteuid().as_raw()
    }

    /// What a template reads in a container: exactly the rules, in real
    /// folders and a regular file, owned by the expected user.
    #[cfg(unix)]
    #[test]
    fn a_saved_file_is_trusted_only_when_exact_and_owned() {
        use std::os::fd::AsFd;
        let (_t, dir) = plain_tmp();
        let root = dir.join("c");
        md(&root).unwrap();
        assert!(!post_rules::saved_by(&root, me()), "missing");
        let r = post_rules::open_dir(&root).unwrap();
        let (g, created) = post_rules::gluetun_dir(r.as_fd()).unwrap();
        assert!(created);
        post_rules::write(g.as_fd()).unwrap();
        assert!(post_rules::saved_by(&root, me()));
        // Owned by someone else, or writable by others: not trusted.
        assert!(!post_rules::saved_by(&root, me().wrapping_add(1)));
        {
            use std::os::unix::fs::PermissionsExt;
            let set = |p: &Path, m| {
                std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap()
            };
            for p in [
                root.clone(),
                root.join("gluetun"),
                root.join("gluetun/post-rules.txt"),
            ] {
                let was = std::fs::metadata(&p).unwrap().permissions().mode() & 0o7777;
                set(&p, was | 0o020);
                assert!(!post_rules::saved_by(&root, me()), "{}", p.display());
                set(&p, was);
            }
            assert!(post_rules::saved_by(&root, me()));
        }
        let file = root.join("gluetun/post-rules.txt");
        // Different bytes, too large, or a link: not trusted.
        wf(&file, "other\n").unwrap();
        assert!(!post_rules::saved_by(&root, me()));
        wf(&file, RULES.repeat(2)).unwrap();
        assert!(!post_rules::saved_by(&root, me()));
        let elsewhere = dir.join("rules");
        wf(&elsewhere, RULES).unwrap();
        std::fs::remove_file(&file).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &file).unwrap();
        assert!(!post_rules::saved_by(&root, me()));
        // A linked gluetun folder or companion-files folder: not trusted.
        let other = dir.join("other");
        md(other.join("gluetun")).unwrap();
        wf(other.join("gluetun/post-rules.txt"), RULES).unwrap();
        let linked = dir.join("linked");
        std::os::unix::fs::symlink(&other, &linked).unwrap();
        assert!(post_rules::saved_by(&other, me()));
        assert!(!post_rules::saved_by(&linked, me()));
        let c2 = dir.join("c2");
        md(&c2).unwrap();
        std::os::unix::fs::symlink(other.join("gluetun"), c2.join("gluetun")).unwrap();
        assert!(!post_rules::saved_by(&c2, me()));
    }

    /// The write: 0644 whatever the umask, a link or a stale file replaced
    /// rather than written through, no temporary file left.
    #[cfg(unix)]
    #[test]
    fn post_rules_are_written_whole_without_following_a_link() {
        use std::os::fd::AsFd;
        use std::os::unix::fs::PermissionsExt;
        let (_t, dir) = plain_tmp();
        let root = dir.join("c");
        md(&root).unwrap();
        let r = post_rules::open_dir(&root).unwrap();
        let (g, _) = post_rules::gluetun_dir(r.as_fd()).unwrap();
        let mode = |p: &Path| std::fs::symlink_metadata(p).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode(&root.join("gluetun")), 0o755);
        let file = root.join("gluetun/post-rules.txt");
        let victim = dir.join("victim");
        wf(&victim, "keep\n").unwrap();
        std::os::unix::fs::symlink(&victim, &file).unwrap();
        post_rules::write(g.as_fd()).unwrap();
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep\n");
        assert!(std::fs::symlink_metadata(&file).unwrap().is_file());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), RULES);
        assert_eq!(mode(&file), 0o644);
        // A stale file is replaced.
        wf(&file, "stale\n").unwrap();
        post_rules::write(g.as_fd()).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), RULES);
        let names: Vec<_> = std::fs::read_dir(root.join("gluetun"))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["post-rules.txt"]);
        // A folder where the file goes (what Docker leaves) isn't replaced.
        std::fs::remove_file(&file).unwrap();
        md(&file).unwrap();
        assert_eq!(post_rules::found(g.as_fd()), Ok(post_rules::Found::Other));
        assert!(post_rules::write(g.as_fd()).is_err());
        assert!(file.is_dir());
        assert_eq!(std::fs::read_dir(root.join("gluetun")).unwrap().count(), 1);
    }

    /// The packaged service sees `/` and `/var` read-only. A root that is
    /// always so, with a `/var` to write to, isn't that, and what can't be read
    /// is never taken for it.
    #[test]
    fn only_a_disk_that_is_read_only_throughout_counts() {
        let disk = |root: Option<bool>, var: Option<bool>| {
            disk_read_only(move |p| if p == Path::new("/") { root } else { var })
        };
        assert!(disk(Some(true), Some(true)));
        for (root, var) in [
            (Some(true), Some(false)),
            (Some(false), Some(true)),
            (Some(false), Some(false)),
            (Some(true), None),
            (None, None),
        ] {
            assert!(!disk(root, var), "{root:?} {var:?}");
        }
    }

    /// What this computer says of its mounts is what the kernel's own table
    /// says, for each one that's read-only and each one that isn't.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_mount_is_read_as_the_kernel_lists_it() {
        let table = std::fs::read_to_string("/proc/self/mounts").unwrap();
        let mounts: Vec<(&str, bool)> = table
            .lines()
            .map(|l| {
                let f: Vec<&str> = l.split(' ').collect();
                (f[1], f[3].split(',').any(|o| o == "ro"))
            })
            .collect();
        let mut checked = 0;
        for (i, (point, read_only)) in mounts.iter().enumerate() {
            // Not one that a later mount hides, or whose name is escaped.
            let hidden = mounts[i + 1..]
                .iter()
                .any(|(later, _)| Path::new(point).starts_with(later));
            if hidden || point.contains('\\') {
                continue;
            }
            if let Some(got) = mounted_read_only(Path::new(point)) {
                assert_eq!(got, *read_only, "{point}");
                checked += 1;
            }
        }
        assert!(checked > 0, "{table}");
        assert_eq!(mounted_read_only(Path::new("/proc/no-such-folder")), None);
    }

    /// The offer carries what the disk is, asked of this computer unless a
    /// test says otherwise.
    #[tokio::test]
    async fn an_offer_says_whether_the_disk_is_read_only() {
        let dir = tempfile::tempdir().unwrap();
        let s = service(dir.path(), pinned(), NATIVE, Arc::new(Unwired));
        let here = disk_read_only(mounted_read_only);
        let got = s.offer("qbittorrent".into()).await.unwrap();
        assert_eq!(got.disk_read_only, here);
        for is in [true, false] {
            let s = Service {
                mounted: if is { |_| Some(true) } else { |_| Some(false) },
                ..s.clone_parts()
            };
            let got = s.offer("qbittorrent".into()).await.unwrap();
            assert_eq!(got.disk_read_only, is);
        }
    }

    /// A template says how a Lodestar on this computer reaches the
    /// companion; one in a container is on its network already.
    #[tokio::test]
    async fn a_template_fits_where_lodestar_runs() {
        for in_container in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let host = Host {
                in_container,
                ..NATIVE
            };
            let s = service(dir.path(), pinned(), host, Arc::new(Unwired));
            let r = serde_json::from_value(serde_json::json!({
                "kind": "compose", "data_dir": "/srv/lodestar",
                "config_dir": "/srv/qbittorrent", "downloads": "/srv/downloads"
            }));
            let t = s.template("qbittorrent".into(), r.unwrap()).await.unwrap();
            let text = t.compose.unwrap();
            assert_eq!(text.contains("network create"), !in_container, "{text}");
        }
    }
}
