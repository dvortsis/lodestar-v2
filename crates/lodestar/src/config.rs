//! `config.toml` plus `LODESTAR_*` environment overrides (architecture
//! §11). Every field has a default, so an empty file (or none) works.

use std::collections::HashSet;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use lodestar_dht::node::{self as dht, HarvestConfig, Intensity};
use lodestar_log::url::scrub_text;
use lodestar_network_policy::iface::{Interface, InvalidName};
use lodestar_peer_wire::{Encryption, FetchOptions};
use lodestar_pipeline::PipelineConfig;
use lodestar_pipeline::health::HealthConfig;
use lodestar_search::RankWeights;
use lodestar_sources::PoolConfig;
use lodestar_store::StoreConfig;
use lodestar_tracker_scrape::TrackerUrl;
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Which values `config.toml` and the environment set, for the
    /// settings registry's sources (`settings`). Not a config key.
    #[serde(skip)]
    pub layers: Layers,
    /// Holds `lodestar.db`, `dht-state.bin` and (by default) the config.
    pub data_dir: PathBuf,
    /// `error`, `warn`, `info`, `debug` or a `tracing` filter.
    pub log: String,
    pub http: Http,
    pub dht: Dht,
    pub fetch: Fetch,
    pub store: Store,
    pub search: Search,
    pub scrape: Scrape,
    pub ranking: Ranking,
    pub content: Content,
    pub blocklist: Blocklist,
    pub subscriptions: Subscriptions,
    pub updates: Updates,
    pub cluster: Cluster,
    /// The watch folder (X-watch-env): the setting `watch.folder`, set in
    /// the file or `LODESTAR_WATCH_DIR` too.
    pub watch: WatchFolder,
    /// `LODESTAR_EXIT_ON_NETWORK_LOSS` (X-gluetun-restart-recover): exit
    /// when only `lo` is left for 30 s, so a restart policy reattaches a
    /// container that shares another's network. Environment only, off by
    /// default, Linux only (`net_watch`).
    #[serde(skip)]
    pub exit_on_network_loss: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            layers: Layers::default(),
            data_dir: PathBuf::from("data"),
            log: "info".into(),
            http: Http::default(),
            dht: Dht::default(),
            fetch: Fetch::default(),
            store: Store::default(),
            search: Search::default(),
            scrape: Scrape::default(),
            ranking: Ranking::default(),
            content: Content::default(),
            blocklist: Blocklist::default(),
            subscriptions: Subscriptions::default(),
            updates: Updates::default(),
            cluster: Cluster::default(),
            watch: WatchFolder::default(),
            exit_on_network_loss: false,
        }
    }
}

/// What set a [`Config`]'s values beyond the defaults.
#[derive(Debug, Clone, Default)]
pub struct Layers {
    /// `config.toml` as written (empty without a file).
    pub file: toml::Table,
    /// The `LODESTAR_*` variables that were set, from [`ENV_VARS`].
    pub env: Vec<&'static str>,
}

impl Layers {
    /// Whether the file sets the key at a dotted `path` (`dht.bind`).
    pub fn in_file(&self, path: &str) -> bool {
        let mut table = &self.file;
        let mut parts = path.split('.').peekable();
        while let Some(part) = parts.next() {
            match table.get(part) {
                None => return false,
                Some(_) if parts.peek().is_none() => return true,
                Some(toml::Value::Table(t)) => table = t,
                Some(_) => return false,
            }
        }
        false
    }

    pub fn in_env(&self, var: &str) -> bool {
        self.env.contains(&var)
    }
}

/// Every environment variable [`Config::load`] reads.
pub const ENV_VARS: &[&str] = &[
    "LODESTAR_DATA_DIR",
    "LODESTAR_LOG",
    "LODESTAR_HTTP_BIND",
    "LODESTAR_HTTP_ALLOWED_HOSTS",
    "LODESTAR_DHT_PORT",
    "LODESTAR_INTENSITY",
    "LODESTAR_DHT_ENABLED",
    "LODESTAR_DHT_SAFE_RESTART",
    "LODESTAR_DHT_COORDINATED_ADMISSION",
    "LODESTAR_DHT_RESPONDER_HINTS",
    "LODESTAR_DHT_HINT_FIRST",
    "LODESTAR_DHT_LOOKUP_END",
    "LODESTAR_DHT_SOFT_TIMEOUT",
    "LODESTAR_DHT_PRESET_SLOTS",
    "LODESTAR_DHT_STREAMING_PEERS",
    "LODESTAR_DHT_TARGET_PREFIXES",
    "LODESTAR_DHT_SAMPLER_COOLDOWN_SPLIT",
    "LODESTAR_DHT_SAMPLE_BACKOFF_ESCALATE",
    "LODESTAR_DHT_UTP",
    "LODESTAR_DHT_ROUTE_BACKOFF",
    "LODESTAR_DHT_WITNESS_DIR",
    "LODESTAR_SECURE_COOKIES",
    "LODESTAR_SHOW_ADULT",
    "LODESTAR_SCRAPE_ENABLED",
    "LODESTAR_UPDATES",
    "LODESTAR_UPDATES_LEVEL",
    "LODESTAR_UPDATES_SECURITY_FIXES",
    "LODESTAR_UPDATES_CHANNEL",
    "LODESTAR_UPDATES_WAIT_DAYS",
    "LODESTAR_UPDATES_WINDOW",
    "LODESTAR_UPDATES_ALLOW_REINDEX",
    "LODESTAR_UPDATES_NOTIFY_BEFORE",
    "LODESTAR_UPDATES_NOTIFY_AFTER",
    "LODESTAR_UPDATES_NOTIFY_FAILURE",
    "LODESTAR_WATCH_DIR",
];

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Http {
    pub bind: SocketAddr,
    /// Mark the session cookie `Secure` (set when serving over HTTPS,
    /// e.g. behind a TLS reverse proxy).
    pub secure_cookies: bool,
    /// Names the web UI and API answer to beyond the built-in ones (IP
    /// addresses, `localhost`, one-label names, `.local` and other local
    /// endings): an exact name, or `.example.com` for that domain and its
    /// subdomains. A reverse proxy's public name goes here.
    /// `LODESTAR_HTTP_ALLOWED_HOSTS` takes a comma-separated list and
    /// replaces the file's.
    pub allowed_hosts: Vec<String>,
}

impl Default for Http {
    fn default() -> Self {
        Http {
            bind: SocketAddr::from(([0, 0, 0, 0], 8090)),
            secure_cookies: false,
            allowed_hosts: Vec::new(),
        }
    }
}

impl Http {
    /// [`Http::allowed_hosts`] as the server checks them; refuses an
    /// entry that isn't a host name.
    pub fn allowed_hosts(&self) -> Result<lodestar_api::extract::AllowedHosts, ConfigError> {
        lodestar_api::extract::AllowedHosts::new(&self.allowed_hosts).map_err(|bad| {
            let entry = self.allowed_hosts.iter().position(|h| h.trim() == bad);
            ConfigError(format!(
                "http.allowed_hosts entry {} isn't a host name (write a name such as \
                 lodestar.example.com, or .example.com for a whole domain)",
                entry.unwrap_or_default() + 1
            ))
        })
    }
}

/// The web UI's address on this PC only: `127.0.0.1` at the default port.
pub const LOCAL_ONLY_BIND: SocketAddr =
    SocketAddr::new(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), 8090);

impl Config {
    /// The default for a Windows `serve` that isn't the service (the
    /// portable build, a run by hand): the web UI answers on this PC only
    /// ([`LOCAL_ONLY_BIND`]) unless `config.toml` or `LODESTAR_HTTP_BIND`
    /// sets `http.bind`. An address saved in the app wins over this
    /// default at start, as it wins over the file's, so Settings → Network
    /// opens it to other PCs (`LODESTAR_HTTP_BIND` still wins over both).
    pub fn local_only_by_default(&mut self) {
        if !self.layers.in_file("http.bind") && !self.layers.in_env("LODESTAR_HTTP_BIND") {
            self.http.bind = LOCAL_ONLY_BIND;
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IntensityName {
    Low,
    Balanced,
    Aggressive,
}

impl From<IntensityName> for Intensity {
    fn from(i: IntensityName) -> Intensity {
        match i {
            IntensityName::Low => Intensity::Low,
            IntensityName::Balanced => Intensity::Balanced,
            IntensityName::Aggressive => Intensity::Aggressive,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Dht {
    pub enabled: bool,
    /// At most one IPv4 and one IPv6 address.
    pub bind: Vec<SocketAddr>,
    pub intensity: IntensityName,
    pub virtual_ids: usize,
    pub bootstrap: Vec<String>,
    /// BEP 51 traversal.
    pub sample: bool,
    /// Harvest `get_peers`/`announce_peer` queries we receive.
    pub passive: bool,
    /// BEP 43: don't answer queries.
    pub read_only: bool,
    /// CR-0d: after a clean restart the crash-safe proof allows, honour
    /// the last run's per-node BEP 51 intervals instead of asking those
    /// nodes again early. Sampling starts at once either way (owner §2.77).
    /// On by default since CR-0w (docs/decisions/2026-11-27-CR-0w.md); not
    /// in the Settings UI.
    pub safe_restart: bool,
    /// Where the restart proof keeps its generation witness. It must be
    /// outside the data directory and must not be backed up with it. Unset
    /// means the platform default ([`default_witness_dir`]), where there is
    /// one.
    pub restart_witness_dir: Option<PathBuf>,
    /// CR-ADM: the fetch pool asks the DHT for peers only with one of its
    /// request permits, and queues for one otherwise. On by default since
    /// CR-COMB (docs/decisions/2026-10-30-CR-ADM.md); not in the Settings UI.
    pub coordinated_admission: bool,
    /// CR-1a-H: a peer lookup first asks the BEP 51 responder that listed
    /// the hash. On by default since CR-COMB
    /// (docs/decisions/2026-10-30-CR-1a-H.md); not in the Settings UI.
    pub responder_hints: bool,
    /// CR-HINT-FIRST: a hash captured from a BEP 51 reply waits for its
    /// first lookup in the fetch pool's T1 tier, one hash per responder,
    /// and that lookup first asks the responder. On by default since CR-COMB
    /// (docs/decisions/2026-11-21-CR-HINT-FIRST.md); not in the Settings UI.
    pub hint_first: bool,
    /// CR-LOOKUP-END: a peer lookup ends, and frees its slot, once it holds
    /// enough values or its closest set has answered, and starts as soon
    /// as it's admitted. On by default since CR-COMB
    /// (docs/decisions/2026-11-20-CR-LOOKUP-END.md); not in the Settings UI.
    pub lookup_end: bool,
    /// CR-SOFT-TIMEOUT: a peer lookup stops waiting on a DHT query left
    /// unanswered for 1–2 s: it moves past it once a lane frees, never with
    /// more queries out than before, and a late answer still counts. On by
    /// default since CR-COMB (docs/decisions/2026-11-23-CR-SOFT-TIMEOUT.md);
    /// not in the Settings UI.
    pub soft_timeout: bool,
    /// CR-1c: the DHT runs up to the intensity preset's count of peer
    /// lookups at once (32, 128 or 256 for Low, Balanced, Aggressive) instead
    /// of 32, for the intensity it starts with. On by default since CR-COMB
    /// (docs/decisions/2026-11-21-CR-1c.md); not in the Settings UI.
    pub preset_slots: bool,
    /// CR-1a-S: a peer lookup hands the fetch pool its peers in bounded
    /// batches as they arrive. On by default since CR-COMB
    /// (docs/decisions/2026-10-31-CR-1a-S.md); not in the Settings UI.
    pub streaming_peers: bool,
    /// CR-1b: BEP 51 sample and exploration targets sweep 256 eight-bit
    /// prefixes instead of drawing uniformly. On by default since CR-COMB
    /// (docs/decisions/2026-11-01-CR-1b.md); not in the Settings UI.
    pub target_prefixes: bool,
    /// CR-4: metadata fetches try uTP first, over a uTP socket sharing
    /// the DHT's port, and fall back to TCP. On by default since CR-COMB
    /// (docs/decisions/2026-11-02-CR-4.md); not in the Settings UI (the
    /// `transport` settings there are saved only and don't set it).
    pub utp: bool,
    /// CR-4: skip peers whose address family has no local route (a
    /// cached UDP-connect probe). Off by default
    /// (docs/decisions/2026-11-02-CR-4.md); not in the Settings UI.
    pub route_backoff: bool,
    /// X-sampler-cooldown-split: a full BEP 51 sampler table moves its
    /// soonest-ending cooldowns into a bounded filter instead of stopping
    /// admission. On by default since CR-COMB
    /// (docs/decisions/2026-11-20-X-sampler-cooldown-split.md); not in the
    /// Settings UI.
    pub sampler_cooldown_split: bool,
    /// CR-SAMPLE-BACKOFF-ESCALATE: a node's first failed BEP 51 sample in a
    /// row cools it briefly, and only a second in a row for six hours. On by
    /// default since CR-COMB
    /// (docs/decisions/2026-11-21-CR-SAMPLE-BACKOFF-ESCALATE.md); not in the
    /// Settings UI.
    pub sample_backoff_escalate: bool,
    /// X-vpn-bind: crawl only through this network interface (`wg0`,
    /// `tun0`; on Windows the adapter's name). Every DHT, peer and tracker
    /// socket is pinned to it, and while it's missing or down the crawl
    /// pauses ("VPN down") rather than use the normal route. Unset or
    /// empty: any route, as before. Takes effect at the next start. Only
    /// in `config.toml` for now; the Settings field comes with the UI
    /// (X-vpn-bind-ui).
    pub interface: Option<String>,
}

impl Default for Dht {
    fn default() -> Self {
        let d = dht::Config::default();
        Dht {
            enabled: true,
            bind: d.bind,
            intensity: IntensityName::Balanced,
            virtual_ids: d.virtual_ids,
            bootstrap: d.bootstrap,
            sample: d.harvest.sample,
            passive: d.harvest.passive,
            read_only: d.read_only,
            safe_restart: true,
            restart_witness_dir: None,
            // The settings G-cr-qual qualified at Balanced (CR-COMB,
            // docs/decisions/2026-12-29-CR-COMB.md): changing one needs a
            // fresh qualification run.
            coordinated_admission: true,
            responder_hints: true,
            hint_first: true,
            lookup_end: true,
            soft_timeout: true,
            preset_slots: true,
            streaming_peers: true,
            target_prefixes: true,
            utp: true,
            route_backoff: false,
            sampler_cooldown_split: true,
            sample_backoff_escalate: true,
            interface: None,
        }
    }
}

impl Dht {
    /// `interface` checked ([`Interface::parse`]); `None` for any route.
    ///
    /// The value may have been saved in the app (`crawler.interface`,
    /// kept even when invalid so the start fails on it), so each refusal
    /// says how to reset that too.
    pub fn crawl_interface(&self) -> Result<Option<Interface>, ConfigError> {
        let refused = |why: String| ConfigError(format!("{why}{RESET_SAVED_INTERFACE}"));
        let iface = match crawl_interface_name(self.interface.as_deref()) {
            Ok(None) => return Ok(None),
            Ok(Some(iface)) => iface,
            Err(e) => return Err(refused(format!("dht.interface: {e}"))),
        };
        if !bind_allows_interface(&self.bind) {
            return Err(refused(format!("dht.interface: {BIND_WITH_INTERFACE}")));
        }
        Ok(Some(iface))
    }
}

/// X-vpn-bind: the one rule for a crawl interface name, as `config.toml`'s
/// load and the Settings field (`crawler.interface`) both apply it. Unset
/// or empty is any route; any other value must pass this platform's
/// [`Interface::parse`] (Windows too, since X-vpn-bind-win pins its
/// sockets with `IP_UNICAST_IF`).
pub fn crawl_interface_name(name: Option<&str>) -> Result<Option<Interface>, InvalidName> {
    match name {
        None | Some("") => Ok(None),
        Some(name) => Interface::parse(name).map(Some),
    }
}

/// Why a specific `dht.bind` address can't go with an interface: it may
/// belong to another interface (Linux would then send through the VPN
/// with that address), and Windows binds the interface's own address
/// anyway.
pub const BIND_WITH_INTERFACE: &str = "dht.bind must use the unspecified address (0.0.0.0 or \
     [::]) with an interface; the interface's own address is used";

/// Whether every `dht.bind` address may go with a crawl interface: only
/// the unspecified ones may.
pub fn bind_allows_interface(bind: &[SocketAddr]) -> bool {
    bind.iter().all(|a| a.ip().is_unspecified())
}

/// X-vpn-serve-env: the crawl interface variable of `lodestar worker`
/// (X-vpn-bind-worker). `serve` never reads it: its own setting is
/// `crawler.interface` ([`Dht::interface`]).
pub const WORKER_INTERFACE_ENV: &str = "LODESTAR_DHT_INTERFACE";

/// Why `serve` won't start while [`WORKER_INTERFACE_ENV`] is set. The
/// value is never quoted: it may not even be text.
pub const SERVE_REFUSES_WORKER_INTERFACE: &str = "LODESTAR_DHT_INTERFACE is set, but only \
     `lodestar worker` reads it: this server would ignore it and crawl by any route, so it \
     won't start. Limit this server's crawl with its own setting, VPN interface in Settings → \
     Crawler (crawler.interface): with Lodestar stopped, run `lodestar settings set \
     crawler.interface wg0` with your interface's name, or set interface under [dht] in \
     config.toml. Then remove LODESTAR_DHT_INTERFACE and start Lodestar again";

/// X-vpn-serve-env: `serve` refuses to start while
/// [`WORKER_INTERFACE_ENV`] is set to anything, so nobody takes the crawl
/// for pinned when `serve` ignores the variable (fail closed).
///
/// - **Any value:** a name, an empty or blank one, or one that isn't
///   valid Unicode (non-UTF-8 bytes on Unix, an unpaired surrogate on
///   Windows). It's read with `var_os`, so such a value isn't taken for
///   unset as `std::env::var(..).ok()` would take it.
/// - **Blank too, unlike the worker** (which reads blank as unset, as
///   `LODESTAR_TOKEN` and `LODESTAR_JOIN` do): blank isn't unset for every
///   `LODESTAR_*` variable (`LODESTAR_HTTP_BIND` and `LODESTAR_DHT_PORT`
///   refuse it, `LODESTAR_LOG` takes it), and on the main process it can
///   only mean the variable was put on the wrong container.
///
/// Every `serve` start calls it before anything is bound: `main`'s `serve`
/// (Linux and Docker, the Unix supervisor and its child, Windows' portable
/// and hand-run) before its config is read, and the Windows service's
/// serve role first thing. Other commands, `lodestar worker` among them,
/// never call it.
pub fn refuse_worker_interface(
    var_os: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> Result<(), ConfigError> {
    match var_os(WORKER_INTERFACE_ENV) {
        None => Ok(()),
        Some(_) => Err(ConfigError(SERVE_REFUSES_WORKER_INTERFACE.to_owned())),
    }
}

/// Appended to every start refusal of the crawl interface: the value may
/// be the one saved in the app.
const RESET_SAVED_INTERFACE: &str = " (if it was saved in the app as the VPN interface, \
     `lodestar settings reset crawler.interface` removes it)";

/// X-vpn-logs: `lodestar worker`'s hints in place of
/// [`RESET_SAVED_INTERFACE`]. A worker has no settings saved in the app:
/// its `dht.interface` and `dht.bind` are its own config file's, and the
/// load refuses them there before `LODESTAR_DHT_INTERFACE` (or the
/// flag) is read. For a name the platform refuses: fix it or remove it.
pub const WORKER_INTERFACE_HINT: &str =
    " (fix or remove interface under [dht] in this worker's config file)";

/// For a specific `dht.bind` with an interface: fix the address, and keep
/// the interface, since removing it would crawl by any route.
pub const WORKER_BIND_HINT: &str = " (fix bind under [dht] in this worker's config file, and \
     keep interface so the crawl stays limited to it)";

/// X-vpn-logs: a config refusal as `lodestar worker` gives it. A crawl
/// interface refusal ([`Dht::crawl_interface`]) ends with the worker's
/// hint ([`WORKER_BIND_HINT`] for a specific `dht.bind`, else
/// [`WORKER_INTERFACE_HINT`]) in place of the hint on resetting a value
/// saved in the app; any other message is returned as it is. Only the
/// hint changes: the refusal itself, and when it happens, are `serve`'s.
pub fn for_worker(message: &str) -> String {
    match message.strip_suffix(RESET_SAVED_INTERFACE) {
        Some(why) if why.ends_with(BIND_WITH_INTERFACE) => format!("{why}{WORKER_BIND_HINT}"),
        Some(why) => format!("{why}{WORKER_INTERFACE_HINT}"),
        None => message.to_owned(),
    }
}

/// Set when this process is `lodestar worker` ([`load_for_worker`]).
static LOADS_FOR_WORKER: std::sync::OnceLock<()> = std::sync::OnceLock::new();

/// X-vpn-logs: says, once and before the config is read, that this
/// process is `lodestar worker` (`main`'s worker path), so
/// [`Config::load`] words a crawl interface refusal for a worker
/// ([`for_worker`]). The load and its message are the shared CLI's
/// (`cli::run`), outside the worker's own code, so this flag stands in
/// for the command there: every config this process loads is the
/// worker's. The Windows service's worker never runs `main`'s worker
/// path, so it maps its load's error itself (`windows::service::loaded_for`).
pub fn load_for_worker() {
    let _ = LOADS_FOR_WORKER.set(());
}

/// The crawler switches' effective values (X-dht-switch-identity), one per
/// `[dht]` switch, in a fixed order with names from code. The serving
/// process exports them once at start as `lodestar_dht_switch{switch}`.
pub type Switches = [(&'static str, bool); 13];

impl Dht {
    /// The value of each crawler switch after the compiled default, the
    /// config file and the environment are combined: the same fields
    /// [`Config::dht_config`] and [`Config::pipeline_config`] build the
    /// crawler from, so the gauge can't disagree with what runs.
    pub fn switches(&self) -> Switches {
        [
            ("coordinated_admission", self.coordinated_admission),
            ("responder_hints", self.responder_hints),
            ("streaming_peers", self.streaming_peers),
            ("target_prefixes", self.target_prefixes),
            ("utp", self.utp),
            ("lookup_end", self.lookup_end),
            ("preset_slots", self.preset_slots),
            ("hint_first", self.hint_first),
            ("sampler_cooldown_split", self.sampler_cooldown_split),
            ("sample_backoff_escalate", self.sample_backoff_escalate),
            ("soft_timeout", self.soft_timeout),
            ("route_backoff", self.route_backoff),
            ("safe_restart", self.safe_restart),
        ]
    }
}

/// The witness dir when neither the config nor `LODESTAR_DHT_WITNESS_DIR`
/// sets one (CR-0d §1.5): a native install's state directory. The Docker
/// image and the systemd unit set the variable; the Windows service picks
/// `%ProgramData%\Lodestar-witness` (`windows::service`).
pub fn default_witness_dir(env: &impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    let non_empty = |k: &str| env(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    if cfg!(windows) {
        non_empty("LOCALAPPDATA").map(|d| d.join("Lodestar").join("witness"))
    } else {
        non_empty("XDG_STATE_HOME")
            .map(|d| d.join("lodestar"))
            .or_else(|| non_empty("HOME").map(|h| h.join(".local").join("state").join("lodestar")))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EncryptionName {
    Prefer,
    Require,
    Disable,
}

/// The largest `fetch.max_metadata_mib` the main node uses: what fits
/// beside the fetch pool's floor ([`lodestar_sources::pool::largest_dict`]),
/// as a whole number of MiB so the setting's help can say it plainly.
/// Higher values act as this (X-fetch-room-fix).
pub const MAX_METADATA_MIB: usize = 47;
const _: () = assert!(
    MAX_METADATA_MIB << 20
        <= lodestar_sources::pool::largest_dict(lodestar_sources::pool::MAX_HELD_BYTES)
);
// Whatever a node fetches is stored, and read again later under the
// stored limits.
const _: () =
    assert!(MAX_METADATA_MIB << 20 <= lodestar_pipeline::parse::STORED_LIMITS.max_info_bytes);

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Fetch {
    pub encryption: EncryptionName,
    /// Concurrent metadata fetches; unset or 0 follows the DHT intensity.
    pub max_sockets: Option<usize>,
    pub timeout_secs: u64,
    pub max_metadata_mib: usize,
}

impl Default for Fetch {
    fn default() -> Self {
        Fetch {
            encryption: EncryptionName::Prefer,
            max_sockets: None,
            timeout_secs: 8,
            max_metadata_mib: 16,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Store {
    pub mmap_mib: u64,
    /// Keep the info dict minus `pieces` (§3; off by default).
    pub archive_raw: bool,
}

impl Default for Store {
    fn default() -> Self {
        Store {
            mmap_mib: 256,
            archive_raw: false,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Search {
    /// Keep the torrent index up to date (§8).
    pub enabled: bool,
    /// Index writer heap.
    pub heap_mib: usize,
    /// Build the trigram index `/…/` searches prefilter on (§8, RX-1).
    /// Off is the low-resource mode: documents are built without it and
    /// regex searches are refused (X-trigram-switch). On by default.
    pub trigram: bool,
}

impl Default for Search {
    fn default() -> Self {
        Search {
            enabled: true,
            heap_mib: 256,
            trigram: true,
        }
    }
}

/// Public UDP trackers that answer scrapes and have stayed up for years.
/// Scraping announces nothing, so our address never enters a swarm (§6).
pub const DEFAULT_TRACKERS: &[&str] = &[
    "udp://tracker.opentrackr.org:1337/announce",
    "udp://open.demonii.com:1337/announce",
    "udp://open.stealth.si:80/announce",
    "udp://tracker.torrent.eu.org:451/announce",
    "udp://exodus.desync.com:6969/announce",
    "udp://explodie.org:6969/announce",
    "udp://tracker.theoks.net:6969/announce",
    "udp://opentracker.io:6969/announce",
    "udp://tracker.dler.org:6969/announce",
    "udp://tracker.tiny-vps.com:6969/announce",
];

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Scrape {
    /// Keep seeders and trackers-reporting fresh (§15).
    pub enabled: bool,
    /// Announce URLs (udp, http or https) to scrape.
    pub trackers: Vec<String>,
    /// BEP 33 DHT scrapes for new, viewed and rediscovered torrents.
    pub dht: bool,
    /// Seconds between requests to one UDP tracker; unset follows the
    /// DHT intensity (Low 5, Balanced 2, Aggressive 1).
    pub interval_secs: Option<u64>,
    /// Seconds between requests to one HTTP tracker; unset is three
    /// times the UDP interval.
    pub http_interval_secs: Option<u64>,
}

impl Default for Scrape {
    fn default() -> Self {
        Scrape {
            enabled: true,
            trackers: DEFAULT_TRACKERS.iter().map(|s| s.to_string()).collect(),
            dht: true,
            interval_secs: None,
            http_interval_secs: None,
        }
    }
}

/// Relevance priors (§8): each multiplies the text score, so text stays
/// first and these order near-ties. `?explain=1` shows their effect.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Ranking {
    /// `1 + seeders · ln(1 + s)`.
    pub seeders: f32,
    /// Seeders assumed before a torrent's first scrape.
    pub unscraped_seeders: u32,
    /// Freshness never drops a score below this share.
    pub freshness_floor: f32,
    pub freshness_half_life_days: f32,
    /// `1 + trackers · min(t, cap) / cap`.
    pub trackers: f32,
    pub trackers_cap: u32,
    pub unscraped_trackers: u32,
    /// `1 − junk · score / 100`.
    pub junk: f32,
    /// The multiplier for a swarm flagged as fake seeding.
    pub suspect: f32,
}

impl Default for Ranking {
    fn default() -> Self {
        let w = RankWeights::default();
        Ranking {
            seeders: w.seeders,
            unscraped_seeders: w.unscraped_seeders,
            freshness_floor: w.freshness_floor,
            freshness_half_life_days: w.freshness_half_life_days,
            trackers: w.trackers,
            trackers_cap: w.trackers_cap,
            unscraped_trackers: w.unscraped_trackers,
            junk: w.junk,
            suspect: 0.2,
        }
    }
}

impl Ranking {
    /// Refuses a weight that isn't a finite number: TOML takes `nan` and
    /// `inf`, and clamping passes NaN through, which would make every
    /// relevance score NaN.
    fn check(&self) -> Result<(), ConfigError> {
        let fields = [
            ("seeders", self.seeders),
            ("freshness_floor", self.freshness_floor),
            ("freshness_half_life_days", self.freshness_half_life_days),
            ("trackers", self.trackers),
            ("junk", self.junk),
            ("suspect", self.suspect),
        ];
        match fields.iter().find(|(_, v)| !v.is_finite()) {
            Some((name, _)) => Err(ConfigError(format!(
                "ranking.{name} must be a finite number"
            ))),
            None => Ok(()),
        }
    }

    pub fn weights(&self) -> RankWeights {
        RankWeights {
            seeders: self.seeders.max(0.0),
            unscraped_seeders: self.unscraped_seeders,
            freshness_floor: self.freshness_floor.clamp(0.0, 1.0),
            freshness_half_life_days: self.freshness_half_life_days.max(0.1),
            trackers: self.trackers.max(0.0),
            trackers_cap: self.trackers_cap.max(1),
            unscraped_trackers: self.unscraped_trackers,
            junk: self.junk.clamp(0.0, 1.0),
        }
    }
}

/// What's shown (§20.9). Set here or in `LODESTAR_SHOW_ADULT`, Adult is
/// shown without the app's 18+ confirmation: whoever edits the server's
/// configuration has decided.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Content {
    /// Show adult content in search (off by default).
    pub show_adult: bool,
}

/// Self-updates (§12.2, owner §2.13): off until chosen. The settings
/// section `updates` shows and saves the same keys.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Updates {
    pub mode: UpdateMode,
    pub level: UpdateLevel,
    pub security_fixes: SecurityFixes,
    pub channel: UpdateChannel,
    /// Set when `channel` said `nightly` and now reads as Beta: where it
    /// was said. Never read from the file itself.
    #[serde(skip)]
    pub channel_moved: Option<ChannelMoved>,
    /// Days a release waits after its date before it installs (0–14).
    pub wait_days: u32,
    /// The install window, local time, `HH:MM-HH:MM` (may wrap midnight).
    pub window: String,
    /// Install releases that rebuild the search index.
    pub allow_reindex: bool,
    pub notify_before: bool,
    pub notify_after: bool,
    pub notify_failure: bool,
}

impl Default for Updates {
    fn default() -> Self {
        Updates {
            mode: UpdateMode::Off,
            level: UpdateLevel::Fixes,
            security_fixes: SecurityFixes::Auto,
            channel: UpdateChannel::Stable,
            channel_moved: None,
            wait_days: 3,
            window: "03:00-05:00".into(),
            allow_reindex: true,
            notify_before: false,
            notify_after: true,
            notify_failure: true,
        }
    }
}

impl Updates {
    /// The checks a value from the file or the environment must pass
    /// (the settings section repeats them for the app's own).
    pub fn check(&self) -> Result<(), ConfigError> {
        if self.wait_days > 14 {
            return Err(ConfigError(format!(
                "updates.wait_days: {} is more than 14",
                self.wait_days
            )));
        }
        crate::update::window::Window::parse(&self.window).map_err(|_| {
            ConfigError(
                "updates.window isn't a window like 03:00-05:00, with two different times".into(),
            )
        })?;
        if self.mode == UpdateMode::Image {
            crate::settings::updates::image_ok(crate::system::info::deployment_here().kind)
                .map_err(|e| ConfigError(format!("updates.mode: {e}")))?;
        }
        Ok(())
    }
}

/// Remote workers' cluster port (architecture §19.2, §19.6). Off by
/// default: until `enabled` ("Allow workers") is on, nothing is bound and
/// no cluster CA is opened or created (workers plan Q3).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Cluster {
    /// Allow workers: bind the cluster port and open the cluster PKI.
    pub enabled: bool,
    /// The cluster port's address (§19.2: `8091/tcp`). The port can't be 0
    /// (only the binary's own unit tests use any free port).
    pub listen: SocketAddr,
    /// A worker whose clock is further off than this is flagged (§19.3).
    pub max_skew_ms: i64,
    /// A connection must finish its TLS handshake (and its upgrade or
    /// join request) within this.
    pub handshake_timeout_secs: u64,
    /// Connections in their handshake at once, in total and from one
    /// address (IPv6 by /64).
    pub max_pending: usize,
    pub max_pending_per_ip: usize,
    /// Bytes queued to one worker's session.
    pub session_queue_mib: usize,
}

impl Default for Cluster {
    fn default() -> Self {
        Cluster {
            enabled: false,
            listen: SocketAddr::from(([0, 0, 0, 0], 8091)),
            max_skew_ms: 60_000,
            handshake_timeout_secs: 10,
            max_pending: 256,
            max_pending_per_ip: 8,
            session_queue_mib: 8,
        }
    }
}

impl Cluster {
    /// Every number in range, so nothing out of range reaches the server
    /// (whose skew check takes `max_skew_ms.abs()`).
    pub fn check(&self) -> Result<(), ConfigError> {
        let range = |name: &str, v: i128, low: i128, high: i128| {
            if (low..=high).contains(&v) {
                Ok(())
            } else {
                Err(ConfigError(format!(
                    "cluster.{name}: {v} is outside {low}..={high}"
                )))
            }
        };
        // Workers dial a fixed port; 0 (any free port) is for tests only.
        if self.listen.port() == 0 && !cfg!(test) {
            return Err(ConfigError(
                "cluster.listen: the port can't be 0; workers need a fixed port".into(),
            ));
        }
        range("max_skew_ms", self.max_skew_ms.into(), 1_000, 3_600_000)?;
        range(
            "handshake_timeout_secs",
            self.handshake_timeout_secs.into(),
            1,
            120,
        )?;
        let max_pending = self.max_pending as i128;
        range("max_pending", max_pending, 1, 4096)?;
        range(
            "max_pending_per_ip",
            self.max_pending_per_ip as i128,
            1,
            max_pending,
        )?;
        range("session_queue_mib", self.session_queue_mib as i128, 1, 256)?;
        Ok(())
    }
}

/// The watch folder (UP-1, X-watch-env): `[watch] folder` here, or
/// `LODESTAR_WATCH_DIR` for Docker, is the setting `watch.folder`
/// (`settings::watch_folder`), with the registry's usual layering: a saved
/// value beats the file's, and the variable beats both and makes the field
/// read-only in the app. Empty, the default, is off. `after` stays an
/// app-only setting.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WatchFolder {
    /// An absolute path to a folder outside the data directory.
    pub folder: String,
}

impl WatchFolder {
    /// The setting's own load-time check (absolute or empty), so a value
    /// from the file or the environment passes exactly what a saved one
    /// must. What depends on the disk (there, a directory, not a link, the
    /// data-directory rule) is checked where the watch applies it and on
    /// every poll (`watch`), against the data directory the service
    /// really uses: a problem there pauses the watch with its reason
    /// (`watch.disabled`), and a share mounted after start is picked up.
    fn check(&self, from_env: bool) -> Result<(), ConfigError> {
        use crate::settings::Section;
        let setting = crate::settings::watch_folder::Watch {
            folder: self.folder.clone(),
            ..Default::default()
        };
        setting.check("folder").map_err(|m| {
            let name = if from_env {
                "LODESTAR_WATCH_DIR"
            } else {
                "watch.folder"
            };
            ConfigError(format!("{name}: {m}"))
        })
    }
}

/// `off` (the default), `notify` (check and notify), `auto` (install
/// automatically) or `image` (the container image updates it).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UpdateMode {
    #[default]
    Off,
    Notify,
    Auto,
    Image,
}

/// Which releases install automatically: fixes ≤ features ≤ all.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UpdateLevel {
    #[default]
    Fixes,
    Features,
    All,
}

/// "Always install security fixes": `auto` is on under `auto`, off
/// under `notify`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SecurityFixes {
    #[default]
    Auto,
    On,
    Off,
}

/// The update channel. 1.0 offers Stable and Beta only
/// (`docs/owner-decisions.md` §2.113, item 3): there's no nightly signing
/// key, so `nightly` in `config.toml` or `LODESTAR_UPDATES_CHANNEL` reads
/// as Beta, and [`Updates::channel_moved`] records that it did. The start
/// never fails on it: an install set to Nightly keeps starting, on a
/// channel it can verify.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(from = "ChannelWord")]
pub enum UpdateChannel {
    #[default]
    Stable,
    Beta,
}

/// What `config.toml` and the environment may say for the channel.
#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum ChannelWord {
    Stable,
    Beta,
    Nightly,
}

impl From<ChannelWord> for UpdateChannel {
    fn from(w: ChannelWord) -> Self {
        match w {
            ChannelWord::Stable => UpdateChannel::Stable,
            // For 1.1: Nightly returns with its signing key.
            ChannelWord::Beta | ChannelWord::Nightly => UpdateChannel::Beta,
        }
    }
}

/// Where a `nightly` channel was read and moved to Beta.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChannelMoved {
    /// `updates.channel` in `config.toml`.
    File,
    /// `LODESTAR_UPDATES_CHANNEL`.
    Env,
    /// A value saved in the app, rewritten to `beta` at start
    /// (`settings::Registry::load`).
    Db,
}

impl ChannelMoved {
    pub fn label(self) -> &'static str {
        match self {
            ChannelMoved::File => "file",
            ChannelMoved::Env => "env",
            ChannelMoved::Db => "db",
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Blocklist {
    /// Files of hex info hashes, one per line (`#` starts a comment).
    /// Their hashes join the child-safety floor as imported CS-1b entries
    /// (§20.5.2). A file only adds (owner's decision §2.7): a hash deleted
    /// from it, or a file dropped from this list, stays blocked until it's
    /// removed in the app with the effect warning and the password.
    pub files: Vec<PathBuf>,
}

/// Blocklist subscriptions (§20.13). None by default: fetching a list
/// reveals your address to its host.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Subscriptions {
    /// Lists from the built-in catalog, by key (see `lodestar lists`).
    pub catalog: Vec<String>,
    /// Lists by URL.
    pub lists: Vec<SubscribedList>,
    /// Default refresh interval.
    pub refresh_hours: u64,
    /// Download cap (compressed).
    pub max_download_mib: u64,
    /// Cap on the expanded list.
    pub max_expanded_mib: u64,
}

impl Default for Subscriptions {
    fn default() -> Self {
        Subscriptions {
            catalog: Vec::new(),
            lists: Vec::new(),
            refresh_hours: 24,
            max_download_mib: 64,
            max_expanded_mib: 256,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubscribedList {
    pub url: String,
    pub name: Option<String>,
    pub kind: ListKind,
    /// Detected from the content when left out.
    pub format: Option<String>,
    /// For content lists: `drop` (default) or `quarantine`.
    #[serde(default)]
    pub action: ListAction,
    /// A vetted child-abuse hash list: its hashes join the locked floor as
    /// CS-1b (§20.13). Only for lists you have deliberately chosen.
    #[serde(default)]
    pub floor: bool,
    pub refresh_hours: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ListKind {
    Content,
    Ip,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ListAction {
    #[default]
    Drop,
    Quarantine,
}

#[derive(Debug)]
pub struct ConfigError(pub String);

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ConfigError {}

/// The line `offset` falls on, counting from 1.
pub(crate) fn line_of(text: &str, offset: usize) -> usize {
    text.as_bytes()[..offset.min(text.len())]
        .iter()
        .filter(|&&b| b == b'\n')
        .count()
        + 1
}

/// Why `text`, a config file, was refused: the line, the key and what was
/// expected there, never a value. Starts with `, line N: ` (or `: `), to
/// follow the file's path.
fn toml_error(text: &str, e: &toml::de::Error) -> String {
    let at = e.span().map(|s| s.start);
    let line = at.map_or_else(String::new, |at| format!(", line {}", line_of(text, at)));
    let Ok(table) = toml::de::DeTable::parse(text) else {
        // Not TOML: the parser's message is its own words.
        return format!("{line}: {}", scrub_text(e.message()));
    };
    let key = at
        .and_then(|at| key_in(table.get_ref(), at))
        .map_or_else(|| "a value".to_owned(), |k| format!("`{k}`"));
    let message = e.message();
    // What was expected is always the code's own text, and comes last.
    let expected = message.rsplit_once(", expected ").map(|(_, x)| match x {
        "a sequence" => "a list in square brackets",
        x if x.starts_with("struct ") => "a table",
        x => x,
    });
    let why = if message.starts_with("unknown field ") {
        match expected {
            Some(x) => format!("{key} isn't a setting; expected {x}"),
            None => format!("{key} isn't a setting"),
        }
    } else if let Some(field) = message
        .strip_prefix("missing field `")
        .and_then(|m| m.strip_suffix('`'))
    {
        format!("{key} needs `{field}`")
    } else {
        // Only serde's own forms end with what was expected.
        let known = [
            "invalid type: ",
            "invalid value: ",
            "invalid length ",
            "unknown variant ",
        ];
        match expected.filter(|_| known.iter().any(|k| message.starts_with(k))) {
            Some(x) => format!("{key} isn't valid; expected {x}"),
            // What a wrong address says, whatever it holds.
            None if message == "invalid socket address syntax" => {
                format!("{key} isn't valid; expected an address and port like 0.0.0.0:8090")
            }
            None => format!("{key} isn't valid"),
        }
    };
    format!("{line}: {why}")
}

/// The dotted key whose name or value holds the byte at `at`.
fn key_in(table: &toml::de::DeTable<'_>, at: usize) -> Option<String> {
    table.iter().find_map(|(k, v)| {
        let name = shown_key(k.get_ref());
        match below(v, at) {
            Some(rest) => Some(name + &rest),
            None => (k.span().contains(&at) || v.span().contains(&at)).then_some(name),
        }
    })
}

/// What follows a key's name when `at` is inside its value: `.name` in a
/// table, `[N]` (from 1) in a list.
fn below(value: &toml::Spanned<toml::de::DeValue<'_>>, at: usize) -> Option<String> {
    match value.get_ref() {
        toml::de::DeValue::Table(t) => key_in(t, at).map(|k| format!(".{k}")),
        toml::de::DeValue::Array(a) => a.iter().enumerate().find_map(|(i, v)| {
            let n = i + 1;
            match below(v, at) {
                Some(rest) => Some(format!("[{n}]{rest}")),
                None => v.span().contains(&at).then(|| format!("[{n}]")),
            }
        }),
        _ => None,
    }
}

/// A key's name as an error shows it: a plain word as it is, anything else
/// hidden.
fn shown_key(name: &str) -> String {
    let plain = (1..=40).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        && scrub_text(name) == name;
    if plain { name } else { lodestar_log::HIDDEN }.to_owned()
}

/// The most of a config file read.
const CONFIG_MAX: u64 = 4 << 20;

/// Reads a config file: a regular file only, opened without waiting on a
/// FIFO, without following a link unless `follow`, and at most
/// [`CONFIG_MAX`] bytes.
fn read_file(path: &Path, follow: bool) -> std::io::Result<String> {
    use std::io::Read;
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut flags = rustix::fs::OFlags::NONBLOCK;
        if !follow {
            flags |= rustix::fs::OFlags::NOFOLLOW;
        }
        options.custom_flags(flags.bits() as i32);
    }
    #[cfg(not(unix))]
    if !follow && std::fs::symlink_metadata(path)?.file_type().is_symlink() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "a link",
        ));
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    let mut bytes = Vec::new();
    file.take(CONFIG_MAX + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > CONFIG_MAX {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("larger than {} MiB", CONFIG_MAX >> 20),
        ));
    }
    String::from_utf8(bytes).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

impl Config {
    /// Reads `path` if given (it must exist), else `$LODESTAR_DATA_DIR/
    /// config.toml` or `data/config.toml` if present, then applies the
    /// environment.
    pub fn load(
        path: Option<&Path>,
        env: impl Fn(&str) -> Option<String>,
    ) -> Result<Config, ConfigError> {
        // Blank (a container template's empty field) counts as unset.
        let data_dir = env("LODESTAR_DATA_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        // The file and whether a link to it is followed: a named file may
        // be one, the data folder's own may not.
        let file = match path {
            Some(p) => Some((p.to_path_buf(), true)),
            None => {
                let dir = data_dir.clone().unwrap_or_else(|| PathBuf::from("data"));
                let p = dir.join("config.toml");
                std::fs::symlink_metadata(&p).is_ok().then_some((p, false))
            }
        };
        // A blank variable (a container template's empty field) is unset,
        // so it neither turns the watch off nor locks the setting.
        let watch_dir = env("LODESTAR_WATCH_DIR").filter(|v| !v.trim().is_empty());
        // A blank `LODESTAR_HTTP_ALLOWED_HOSTS` (a container template's empty field) is
        // unset too, so it leaves the file's list in place.
        let allowed_hosts = env("LODESTAR_HTTP_ALLOWED_HOSTS").filter(|v| !v.trim().is_empty());
        // A blank `LODESTAR_INTENSITY` too: the app's setting then applies,
        // where Unraid's template otherwise locks it.
        let intensity = env("LODESTAR_INTENSITY").filter(|v| !v.trim().is_empty());
        // And a blank `LODESTAR_DHT_PORT`, a field of the gluetun template.
        let dht_port = env("LODESTAR_DHT_PORT").filter(|v| !v.trim().is_empty());
        let mut file_table = toml::Table::new();
        let mut config: Config = match file {
            Some((p, follow)) => {
                let text = read_file(&p, follow)
                    .map_err(|e| ConfigError(format!("reading {}: {e}", p.display())))?;
                let refused = |e| ConfigError(format!("{}{}", p.display(), toml_error(&text, &e)));
                file_table = toml::from_str(&text).map_err(refused)?;
                toml::from_str(&text).map_err(refused)?
            }
            None => Config::default(),
        };
        let file_channel = file_table
            .get("updates")
            .and_then(|u| u.get("channel"))
            .and_then(|c| c.as_str());
        if file_channel == Some("nightly") {
            config.updates.channel_moved = Some(ChannelMoved::File);
        }
        config.layers = Layers {
            file: file_table,
            env: ENV_VARS
                .iter()
                .copied()
                .filter(|k| match *k {
                    "LODESTAR_WATCH_DIR" => watch_dir.is_some(),
                    "LODESTAR_HTTP_ALLOWED_HOSTS" => allowed_hosts.is_some(),
                    "LODESTAR_DATA_DIR" => data_dir.is_some(),
                    "LODESTAR_INTENSITY" => intensity.is_some(),
                    "LODESTAR_DHT_PORT" => dht_port.is_some(),
                    _ => env(k).is_some(),
                })
                .collect(),
        };
        if let Some(dir) = data_dir {
            config.data_dir = dir;
        }
        let parse = |name: &str, v: &str| ConfigError(format!("{name}: can't parse {v:?}"));
        if let Some(v) = env("LODESTAR_LOG") {
            config.log = v;
        }
        if let Some(v) = env("LODESTAR_HTTP_BIND") {
            config.http.bind = v.parse().map_err(|_| parse("LODESTAR_HTTP_BIND", &v))?;
        }
        if let Some(v) = allowed_hosts {
            config.http.allowed_hosts = v
                .split(',')
                .map(str::trim)
                .filter(|h| !h.is_empty())
                .map(str::to_owned)
                .collect();
        }
        if let Some(v) = dht_port {
            let port: u16 = v.parse().map_err(|_| parse("LODESTAR_DHT_PORT", &v))?;
            for addr in &mut config.dht.bind {
                addr.set_port(port);
            }
        }
        if let Some(v) = intensity {
            config.dht.intensity = toml::Value::String(v.clone())
                .try_into()
                .map_err(|_| parse("LODESTAR_INTENSITY", &v))?;
        }
        if let Some(v) = env("LODESTAR_DHT_ENABLED") {
            config.dht.enabled = v.parse().map_err(|_| parse("LODESTAR_DHT_ENABLED", &v))?;
        }
        if let Some(v) = env("LODESTAR_EXIT_ON_NETWORK_LOSS") {
            config.exit_on_network_loss = v.parse().map_err(|_| {
                // Blank isn't unset here: that would mean off, and the
                // gluetun template's field is on for a reason.
                ConfigError(format!(
                    "LODESTAR_EXIT_ON_NETWORK_LOSS: can't parse {v:?}: use true or false"
                ))
            })?;
        }
        if let Some(v) = env("LODESTAR_DHT_SAFE_RESTART") {
            config.dht.safe_restart = v
                .parse()
                .map_err(|_| parse("LODESTAR_DHT_SAFE_RESTART", &v))?;
        }
        if let Some(v) = env("LODESTAR_DHT_COORDINATED_ADMISSION") {
            config.dht.coordinated_admission = v
                .parse()
                .map_err(|_| parse("LODESTAR_DHT_COORDINATED_ADMISSION", &v))?;
        }
        if let Some(v) = env("LODESTAR_DHT_RESPONDER_HINTS") {
            config.dht.responder_hints = v
                .parse()
                .map_err(|_| parse("LODESTAR_DHT_RESPONDER_HINTS", &v))?;
        }
        if let Some(v) = env("LODESTAR_DHT_HINT_FIRST") {
            config.dht.hint_first = v
                .parse()
                .map_err(|_| parse("LODESTAR_DHT_HINT_FIRST", &v))?;
        }
        if let Some(v) = env("LODESTAR_DHT_LOOKUP_END") {
            config.dht.lookup_end = v
                .parse()
                .map_err(|_| parse("LODESTAR_DHT_LOOKUP_END", &v))?;
        }
        if let Some(v) = env("LODESTAR_DHT_SOFT_TIMEOUT") {
            config.dht.soft_timeout = v
                .parse()
                .map_err(|_| parse("LODESTAR_DHT_SOFT_TIMEOUT", &v))?;
        }
        if let Some(v) = env("LODESTAR_DHT_PRESET_SLOTS") {
            config.dht.preset_slots = v
                .parse()
                .map_err(|_| parse("LODESTAR_DHT_PRESET_SLOTS", &v))?;
        }
        if let Some(v) = env("LODESTAR_DHT_STREAMING_PEERS") {
            config.dht.streaming_peers = v
                .parse()
                .map_err(|_| parse("LODESTAR_DHT_STREAMING_PEERS", &v))?;
        }
        if let Some(v) = env("LODESTAR_DHT_TARGET_PREFIXES") {
            config.dht.target_prefixes = v
                .parse()
                .map_err(|_| parse("LODESTAR_DHT_TARGET_PREFIXES", &v))?;
        }
        if let Some(v) = env("LODESTAR_DHT_SAMPLER_COOLDOWN_SPLIT") {
            config.dht.sampler_cooldown_split = v
                .parse()
                .map_err(|_| parse("LODESTAR_DHT_SAMPLER_COOLDOWN_SPLIT", &v))?;
        }
        if let Some(v) = env("LODESTAR_DHT_SAMPLE_BACKOFF_ESCALATE") {
            config.dht.sample_backoff_escalate = v
                .parse()
                .map_err(|_| parse("LODESTAR_DHT_SAMPLE_BACKOFF_ESCALATE", &v))?;
        }
        if let Some(v) = env("LODESTAR_DHT_UTP") {
            config.dht.utp = v.parse().map_err(|_| parse("LODESTAR_DHT_UTP", &v))?;
        }
        if let Some(v) = env("LODESTAR_DHT_ROUTE_BACKOFF") {
            config.dht.route_backoff = v
                .parse()
                .map_err(|_| parse("LODESTAR_DHT_ROUTE_BACKOFF", &v))?;
        }
        // Packaging sets this (the Docker image, the systemd unit).
        if let Some(v) = env("LODESTAR_DHT_WITNESS_DIR").filter(|v| !v.is_empty()) {
            config.dht.restart_witness_dir = Some(PathBuf::from(v));
        }
        if config.dht.restart_witness_dir.is_none() {
            config.dht.restart_witness_dir = default_witness_dir(&env);
        }
        if let Some(v) = env("LODESTAR_SCRAPE_ENABLED") {
            config.scrape.enabled = v
                .parse()
                .map_err(|_| parse("LODESTAR_SCRAPE_ENABLED", &v))?;
        }
        if let Some(v) = env("LODESTAR_SECURE_COOKIES") {
            config.http.secure_cookies = v
                .parse()
                .map_err(|_| parse("LODESTAR_SECURE_COOKIES", &v))?;
        }
        if let Some(v) = env("LODESTAR_SHOW_ADULT") {
            config.content.show_adult = v.parse().map_err(|_| parse("LODESTAR_SHOW_ADULT", &v))?;
        }
        config.updates_from_env(&env)?;
        if let Some(v) = watch_dir {
            config.watch.folder = v;
        }
        config
            .dht
            .crawl_interface()
            .map_err(|e| match LOADS_FOR_WORKER.get() {
                Some(()) => ConfigError(for_worker(&e.0)),
                None => e,
            })?;
        config.http.allowed_hosts()?;
        config.ranking.check()?;
        config.updates.check()?;
        config.cluster.check()?;
        config
            .watch
            .check(config.layers.in_env("LODESTAR_WATCH_DIR"))?;
        Ok(config)
    }

    pub fn db_path(&self) -> PathBuf {
        self.data_dir.join("lodestar.db")
    }

    pub fn index_path(&self) -> PathBuf {
        lodestar_search::index_dir(&self.data_dir.join("index"))
    }

    /// Installs the data folder's pair key ([`lodestar_store::pair_key`])
    /// for every store this process opens under it, from `seal.key`,
    /// which it creates if missing (only once the folder exists). Every
    /// entry point that may open a store calls this first: the CLI's
    /// config load, `serve`'s start and the Windows service's.
    pub fn install_pair_key(&self) -> Result<(), String> {
        self.install_pair_key_with(true)
    }

    /// [`install_pair_key`](Self::install_pair_key), but with `create`
    /// false a missing `seal.key` is left missing and nothing installed:
    /// for the verbs that only read the store, which never write a pair
    /// record and mustn't make the key (a healthcheck run before the
    /// server's first start would make it with the wrong owner).
    pub fn install_pair_key_with(&self, create: bool) -> Result<(), String> {
        install_folder_pair_key(&self.data_dir, create)
    }

    pub fn store_config(&self) -> StoreConfig {
        StoreConfig {
            mmap_size: self.store.mmap_mib << 20,
            archive_raw: self.store.archive_raw,
            ..StoreConfig::default()
        }
    }

    /// The main process's DHT node. A remote worker's is
    /// [`worker_dht_config`](Self::worker_dht_config).
    pub fn dht_config(&self) -> dht::Config {
        self.node_config(&self.dht)
    }

    /// A remote worker's DHT node (X-worker-switches): [`worker_dht`]'s
    /// settings, never [`dht_config`]'s. The shard and the intensity come
    /// from `Assign`, and the worker puts the state in its own folder.
    ///
    /// [`worker_dht`]: Self::worker_dht
    /// [`dht_config`]: Self::dht_config
    pub fn worker_dht_config(&self) -> dht::Config {
        self.node_config(&self.worker_dht())
    }

    /// The `[dht]` settings of a remote worker (X-worker-switches). A
    /// crawler switch that this worker's own `config.toml` or environment
    /// sets keeps that value; any other has a worker's default, whatever
    /// [`Dht`]'s is: a change of the main process's defaults is qualified
    /// for the main process, and may not fit a worker's 256 MB (§19.8).
    ///
    /// The node's defaults are [`dht::Config::worker`]'s, which
    /// `lodestar-dht`'s `dht_memory` test measures.
    fn worker_dht(&self) -> Dht {
        let own = |name: &str, value: bool, default: bool| {
            let set = self.layers.in_file(&format!("dht.{name}"))
                || self
                    .layers
                    .in_env(&format!("LODESTAR_DHT_{}", name.to_uppercase()));
            if set { value } else { default }
        };
        let d = &self.dht;
        let node = dht::Config::worker();
        Dht {
            responder_hints: own("responder_hints", d.responder_hints, node.responder_hints),
            hint_first: own("hint_first", d.hint_first, node.hint_first),
            lookup_end: own("lookup_end", d.lookup_end, node.lookup_end),
            soft_timeout: own("soft_timeout", d.soft_timeout, node.soft_timeout),
            preset_slots: own("preset_slots", d.preset_slots, node.preset_slots),
            target_prefixes: own("target_prefixes", d.target_prefixes, node.target_prefixes),
            sampler_cooldown_split: own(
                "sampler_cooldown_split",
                d.sampler_cooldown_split,
                node.sampler_cooldown_split,
            ),
            sample_backoff_escalate: own(
                "sample_backoff_escalate",
                d.sample_backoff_escalate,
                node.sample_backoff_escalate,
            ),
            safe_restart: own("safe_restart", d.safe_restart, true),
            // A worker's pool and fetches don't read these four yet.
            coordinated_admission: own("coordinated_admission", d.coordinated_admission, false),
            streaming_peers: own("streaming_peers", d.streaming_peers, false),
            utp: own("utp", d.utp, false),
            route_backoff: own("route_backoff", d.route_backoff, false),
            ..d.clone()
        }
    }

    fn node_config(&self, d: &Dht) -> dht::Config {
        dht::Config {
            bind: d.bind.clone(),
            virtual_ids: d.virtual_ids,
            intensity: d.intensity.into(),
            bootstrap: d.bootstrap.clone(),
            state_path: Some(self.data_dir.join("dht-state.bin")),
            read_only: d.read_only,
            harvest: HarvestConfig {
                sample: d.sample,
                passive: d.passive,
            },
            restart: d
                .safe_restart
                .then(|| dht::RestartConfig::new(d.restart_witness_dir.clone())),
            responder_hints: d.responder_hints,
            hint_first: d.hint_first,
            lookup_end: d.lookup_end,
            soft_timeout: d.soft_timeout,
            preset_slots: d.preset_slots,
            target_prefixes: d.target_prefixes,
            sampler_cooldown_split: d.sampler_cooldown_split,
            sample_backoff_escalate: d.sample_backoff_escalate,
            allow_private: dht_test::allow_private(),
            ..dht::Config::default()
        }
    }

    /// The largest info dict the main node fetches: the setting, held to
    /// [`MAX_METADATA_MIB`] (X-fetch-room-fix).
    pub fn max_metadata(&self) -> usize {
        self.fetch.max_metadata_mib.min(MAX_METADATA_MIB) << 20
    }

    /// Whether the setting is above [`MAX_METADATA_MIB`].
    pub fn max_metadata_clamped(&self) -> bool {
        self.fetch.max_metadata_mib > MAX_METADATA_MIB
    }

    pub fn pipeline_config(&self) -> Result<PipelineConfig, ConfigError> {
        // §6: 400 sockets at Balanced; the presets scale with it. 0, as
        // unset, follows the intensity (as the settings registry shows it).
        let sockets =
            self.fetch
                .max_sockets
                .filter(|&n| n > 0)
                .unwrap_or(match self.dht.intensity {
                    IntensityName::Low => 100,
                    IntensityName::Balanced => 400,
                    IntensityName::Aggressive => 1000,
                });
        let fetch = FetchOptions {
            timeout: Duration::from_secs(self.fetch.timeout_secs.max(1)),
            max_metadata: self.max_metadata(),
            encryption: match self.fetch.encryption {
                EncryptionName::Prefer => Encryption::Prefer,
                EncryptionName::Require => Encryption::Require,
                EncryptionName::Disable => Encryption::Disable,
            },
            // CR-4's uTP half needs the DHT's socket, so it's wired where
            // the DHT starts (`services`), not here.
            route_backoff: self.dht.route_backoff,
            ..FetchOptions::default()
        };
        // Config files add to the floor through the store at start
        // (`floor::sync_files`), so the store's floor is the only one.
        let filter = lodestar_pipeline::default_filter();
        Ok(PipelineConfig {
            pool: PoolConfig {
                max_sockets: sockets,
                coordinated_admission: self.dht.coordinated_admission,
                // The DHT's slots (CR-1c: the start preset's with
                // `dht.preset_slots` on), so a permit is always a slot.
                finder_capacity: self.dht_config().peer_slots(),
                streaming_peers: self.dht.streaming_peers,
                // The pipeline names the trusted sources (`hint_sources`).
                hint_first: self.dht.hint_first,
                ..PoolConfig::default()
            },
            fetch,
            filter: Arc::new(filter),
            ..PipelineConfig::default()
        })
    }
}

impl Config {
    /// The `LODESTAR_UPDATES*` variables.
    fn updates_from_env(
        &mut self,
        env: &impl Fn(&str) -> Option<String>,
    ) -> Result<(), ConfigError> {
        fn word<T: serde::de::DeserializeOwned>(name: &str, v: &str) -> Result<T, ConfigError> {
            toml::Value::String(v.to_string())
                .try_into()
                .map_err(|_| ConfigError(format!("{name}: can't parse {v:?}")))
        }
        fn flag(name: &str, v: &str) -> Result<bool, ConfigError> {
            v.parse()
                .map_err(|_| ConfigError(format!("{name}: can't parse {v:?}")))
        }
        let u = &mut self.updates;
        if let Some(v) = env("LODESTAR_UPDATES") {
            u.mode = word("LODESTAR_UPDATES", &v)?;
        }
        if let Some(v) = env("LODESTAR_UPDATES_LEVEL") {
            u.level = word("LODESTAR_UPDATES_LEVEL", &v)?;
        }
        if let Some(v) = env("LODESTAR_UPDATES_SECURITY_FIXES") {
            u.security_fixes = word("LODESTAR_UPDATES_SECURITY_FIXES", &v)?;
        }
        if let Some(v) = env("LODESTAR_UPDATES_CHANNEL") {
            u.channel = word("LODESTAR_UPDATES_CHANNEL", &v)?;
            u.channel_moved = (v == "nightly").then_some(ChannelMoved::Env);
        }
        if let Some(v) = env("LODESTAR_UPDATES_WAIT_DAYS") {
            u.wait_days = v.parse().map_err(|_| {
                ConfigError(format!("LODESTAR_UPDATES_WAIT_DAYS: can't parse {v:?}"))
            })?;
        }
        if let Some(v) = env("LODESTAR_UPDATES_WINDOW") {
            u.window = v;
        }
        if let Some(v) = env("LODESTAR_UPDATES_ALLOW_REINDEX") {
            u.allow_reindex = flag("LODESTAR_UPDATES_ALLOW_REINDEX", &v)?;
        }
        if let Some(v) = env("LODESTAR_UPDATES_NOTIFY_BEFORE") {
            u.notify_before = flag("LODESTAR_UPDATES_NOTIFY_BEFORE", &v)?;
        }
        if let Some(v) = env("LODESTAR_UPDATES_NOTIFY_AFTER") {
            u.notify_after = flag("LODESTAR_UPDATES_NOTIFY_AFTER", &v)?;
        }
        if let Some(v) = env("LODESTAR_UPDATES_NOTIFY_FAILURE") {
            u.notify_failure = flag("LODESTAR_UPDATES_NOTIFY_FAILURE", &v)?;
        }
        Ok(())
    }
}

/// A `blocklist.files` path, as written, and its hashes.
pub type BlocklistFile = (String, Vec<[u8; 20]>);

impl Config {
    /// Each `blocklist.files` entry's hashes, keyed by the path as written.
    pub fn blocklist_files(&self) -> Result<Vec<BlocklistFile>, ConfigError> {
        let mut out = Vec::new();
        for path in &self.blocklist.files {
            let text = std::fs::read_to_string(path)
                .map_err(|e| ConfigError(format!("blocklist {}: {e}", path.display())))?;
            let mut hashes = HashSet::new();
            parse_blocklist(&text, &mut hashes).map_err(|line| {
                ConfigError(format!("blocklist {}: bad line {line}", path.display()))
            })?;
            out.push((path.display().to_string(), hashes.into_iter().collect()));
        }
        Ok(out)
    }
}

impl Config {
    /// The scrape scheduler's settings and trackers, or `None` when
    /// scraping is off. Tracker URLs that name the same tracker count
    /// once; a URL that can't be scraped is an error, so typos surface.
    pub fn health_config(&self) -> Result<Option<(HealthConfig, Vec<TrackerUrl>)>, ConfigError> {
        if !self.scrape.enabled {
            return Ok(None);
        }
        let mut trackers: Vec<TrackerUrl> = Vec::new();
        // Errors name the entry by position: an HTTP tracker URL may carry
        // a passkey, and errors end up in logs.
        for (i, raw) in self.scrape.trackers.iter().enumerate() {
            let entry = i + 1;
            let url = TrackerUrl::parse(raw)
                .map_err(|e| ConfigError(format!("scrape.trackers entry {entry}: {e}")))?;
            if url.scheme() != lodestar_tracker_scrape::Scheme::Udp && url.scrape_url().is_none() {
                return Err(ConfigError(format!(
                    "scrape.trackers entry {entry}: an HTTP tracker URL must end in /announce \
                     (BEP 48) to be scraped"
                )));
            }
            if !trackers.iter().any(|t| t.as_str() == url.as_str()) {
                trackers.push(url);
            }
        }
        let interval = Duration::from_secs(self.scrape.interval_secs.unwrap_or(
            match self.dht.intensity {
                IntensityName::Low => 5,
                IntensityName::Balanced => 2,
                IntensityName::Aggressive => 1,
            },
        ))
        .max(Duration::from_secs(1));
        let http_interval = self
            .scrape
            .http_interval_secs
            .map_or(interval * 3, Duration::from_secs)
            .max(Duration::from_secs(1));
        // Scrapes leave from the crawler's address, so they take the same
        // route (and VPN) as the DHT (§5).
        let bind = self
            .dht
            .bind
            .iter()
            .find(|a| a.is_ipv4() && !a.ip().is_unspecified())
            .map(|a| SocketAddr::new(a.ip(), 0));
        let mut cfg = HealthConfig {
            interval,
            http_interval,
            dht: self.scrape.dht && self.dht.enabled,
            ..HealthConfig::default()
        };
        cfg.udp.bind = bind;
        Ok(Some((cfg, trackers)))
    }
}

/// Hex info hashes, one per line; blank lines and `#` comments skipped.
/// Returns the 1-based number of the first bad line.
pub fn parse_blocklist(text: &str, out: &mut HashSet<[u8; 20]>) -> Result<(), usize> {
    for (n, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let hash = parse_hex20(line).ok_or(n + 1)?;
        out.insert(hash);
    }
    Ok(())
}

fn parse_hex20(s: &str) -> Option<[u8; 20]> {
    let bytes = s.as_bytes();
    if bytes.len() != 40 {
        return None;
    }
    let mut out = [0u8; 20];
    for (i, pair) in bytes.chunks(2).enumerate() {
        let hi = (pair[0] as char).to_digit(16)?;
        let lo = (pair[1] as char).to_digit(16)?;
        out[i] = (hi * 16 + lo) as u8;
    }
    Some(out)
}

/// Installs the pair key of the data folder `dir` from its `seal.key`
/// ([`Config::install_pair_key_with`]); with `create` false a missing key
/// is left missing and nothing is installed. A missing folder installs
/// nothing.
pub(crate) fn install_folder_pair_key(dir: &Path, create: bool) -> Result<(), String> {
    if !dir.is_dir() {
        return Ok(());
    }
    let path = dir.join("seal.key");
    let seal = if create {
        seal_key(&path)?
    } else {
        match crate::filter_load::read_seal_key(&path)? {
            Some(seal) => seal,
            None => return Ok(()),
        }
    };
    lodestar_store::pair_key::install(dir, lodestar_store::pair_key::PairKey::from_seal_key(&seal))
        .map_err(|e| format!("{}: {e}", dir.display()))
}

/// The install's seal key at `path` (`seal.key`): read if it exists, else
/// made and written owner-only. It seals quarantined names, and the pair
/// records' key derives from it ([`Config::install_pair_key`]). Errors name
/// the file, never the key.
pub(crate) fn seal_key(path: &Path) -> Result<[u8; 32], String> {
    if let Some(key) = crate::filter_load::read_seal_key(path)? {
        return Ok(key);
    }
    let key = lodestar_filter::Sealer::generate_key().map_err(|e| e.to_string())?;
    write_seal_key(path, key)
}

/// Writes `key` as a new `seal.key` at `path` (owner-only); if another
/// process made one first, that one's key.
pub(crate) fn write_seal_key(path: &Path, key: [u8; 32]) -> Result<[u8; 32], String> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = match options.open(path) {
        Ok(f) => f,
        // Another process made it first: use its key.
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            return crate::filter_load::read_seal_key(path)?
                .ok_or_else(|| format!("reading {}: gone", path.display()));
        }
        Err(e) => return Err(format!("creating {}: {e}", path.display())),
    };
    file.write_all(&key)
        .and_then(|()| file.sync_all())
        .map_err(|e| format!("writing {}: {e}", path.display()))?;
    Ok(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// X-pair-keys, every entry that may open a store: the CLI's config
    /// load (every verb, `serve` and `worker` go through it) installs the
    /// data folder's pair key from `seal.key`, made there if missing,
    /// before anything opens a store; a store opened as the binary opens
    /// it then records under that key. (`serve`'s own start is
    /// `services`' `a_taken_http_port_fails_the_start_before_anything_runs`;
    /// the Windows service's load calls [`Config::install_pair_key`] too.)
    #[test]
    fn a_verb_that_only_reads_never_makes_the_seal_key() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir(&data).unwrap();
        let d = data.to_string_lossy().into_owned();
        let env = move |k: &str| (k == "LODESTAR_DATA_DIR").then(|| d.clone());
        crate::cli::load_config(
            &crate::cli::Command::Healthcheck,
            None,
            &crate::cli::Install::here(),
            env.clone(),
            |_| Ok(()),
        )
        .unwrap();
        assert!(!data.join("seal.key").exists(), "a fresh folder keeps none");
        let stats = crate::cli::Command::Stats(crate::cli::StatsArgs { json: false });
        crate::cli::load_config(
            &stats,
            None,
            &crate::cli::Install::here(),
            env.clone(),
            |_| Ok(()),
        )
        .unwrap();
        assert!(!data.join("seal.key").exists(), "a read makes none");
        // A malformed one fails a verb that reads the store, naming the
        // file; a verb that opens no store never reads it.
        std::fs::write(data.join("seal.key"), b"short").unwrap();
        let err = crate::cli::load_config(
            &stats,
            None,
            &crate::cli::Install::here(),
            env.clone(),
            |_| Ok(()),
        )
        .expect_err("refused");
        assert!(format!("{err:?}").contains("seal.key"), "{err:?}");
        for verb in [crate::cli::Command::Healthcheck, crate::cli::Command::Lists] {
            crate::cli::load_config(
                &verb,
                None,
                &crate::cli::Install::here(),
                env.clone(),
                |_| Ok(()),
            )
            .unwrap();
        }
    }

    #[test]
    fn every_entry_installs_the_pair_key_before_a_store_opens() {
        use lodestar_store::Store;
        use lodestar_store::pair_key::{CHECK_SETTING, PairKey, install};
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir(&data).unwrap();
        let d = data.to_string_lossy().into_owned();
        let env = move |k: &str| (k == "LODESTAR_DATA_DIR").then(|| d.clone());
        let (config, _) = crate::cli::load_config(
            &crate::cli::Command::Vacuum,
            None,
            &crate::cli::Install::here(),
            env,
            |_| Ok(()),
        )
        .unwrap();
        let seal = crate::filter_load::read_seal_key(&data.join("seal.key"))
            .unwrap()
            .expect("made at the load");
        let key = PairKey::from_seal_key(&seal);
        // Installed for the folder: another key for it is refused.
        assert!(install(&data, PairKey::development()).is_err());
        install(&data, key.clone()).unwrap();
        let store = Store::open(config.db_path(), config.store_config()).unwrap();
        store
            .connection()
            .execute(
                "INSERT INTO settings (key, value) VALUES (?1, pair_check())",
                [CHECK_SETTING],
            )
            .unwrap();
        let check: String = store
            .connection()
            .query_row(
                "SELECT value FROM settings WHERE key = ?1",
                [CHECK_SETTING],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(check, key.check());
        assert_ne!(check, PairKey::development().check());
    }

    #[test]
    fn the_config_is_read_within_its_cap() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let with_len = |len: usize| {
            let line = "log = \"debug\"\n";
            let mut text = "#".repeat(len - line.len() - 1);
            text.push('\n');
            text.push_str(line);
            std::fs::write(&path, text).unwrap();
            Config::load(Some(&path), |_| None)
        };
        assert_eq!(with_len(CONFIG_MAX as usize).unwrap().log, "debug");
        let e = with_len(CONFIG_MAX as usize + 1).unwrap_err();
        assert!(e.0.contains("larger than 4 MiB"), "{e}");
        // Past the cap inside a character, the size is what's told.
        let mut text = vec![b'#'; CONFIG_MAX as usize - 1];
        text.extend_from_slice("é\n".as_bytes());
        std::fs::write(&path, text).unwrap();
        let e = Config::load(Some(&path), |_| None).unwrap_err();
        assert!(e.0.contains("larger than 4 MiB"), "{e}");
    }

    /// A blank `LODESTAR_DATA_DIR` counts as unset.
    #[test]
    fn a_blank_data_dir_variable_counts_as_unset() {
        let blank = |k: &str| (k == "LODESTAR_DATA_DIR").then(String::new);
        let c = Config::load(None, blank).unwrap();
        assert_eq!(c.data_dir, Config::default().data_dir);
        assert!(!c.layers.env.contains(&"LODESTAR_DATA_DIR"));
    }

    /// The data folder's own `config.toml` is read only from a regular
    /// file, never through a link; a named one may be a link.
    #[cfg(unix)]
    #[test]
    fn the_data_folders_config_is_read_only_from_a_regular_file() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir(&data).unwrap();
        let real = dir.path().join("real.toml");
        std::fs::write(&real, "log = \"debug\"\n").unwrap();
        let d = data.to_str().unwrap().to_owned();
        let load = move || Config::load(None, |k| (k == "LODESTAR_DATA_DIR").then(|| d.clone()));
        let config = data.join("config.toml");
        std::os::unix::fs::symlink(&real, &config).unwrap();
        assert!(load().is_err());
        assert_eq!(Config::load(Some(&config), |_| None).unwrap().log, "debug");
        std::fs::remove_file(&config).unwrap();
        // rustix has no mknodat/mkfifoat on macOS, and the workspace forbids
        // unsafe, so the FIFO comes from mkfifo(1), which every Unix ships.
        let made = std::process::Command::new("mkfifo")
            .arg(&config)
            .status()
            .unwrap();
        assert!(made.success(), "mkfifo failed: {made}");
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(load().is_err());
        });
        let refused = rx
            .recv_timeout(std::time::Duration::from_secs(20))
            .expect("reading the config didn't return within 20 s");
        assert!(refused);
        std::fs::remove_file(&config).unwrap();
        std::fs::copy(&real, &config).unwrap();
        let d = data.to_str().unwrap().to_owned();
        let c = Config::load(None, |k| (k == "LODESTAR_DATA_DIR").then(|| d.clone())).unwrap();
        assert_eq!(c.log, "debug");
    }

    /// X-vpn-bind-win: Windows accepts a crawl interface at start, as every
    /// platform does: its sockets are pinned with `IP_UNICAST_IF`.
    #[cfg(windows)]
    #[test]
    fn this_windows_build_accepts_a_crawl_interface() {
        let dht = Dht {
            interface: Some("WireGuard Tunnel".into()),
            ..Dht::default()
        };
        assert_eq!(
            dht.crawl_interface().unwrap().unwrap().name(),
            "WireGuard Tunnel"
        );
        // And from config.toml: the load takes it.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[dht]\ninterface = \"WireGuard Tunnel\"\n").unwrap();
        let c = Config::load(Some(&path), no_env).unwrap();
        assert_eq!(c.dht.interface.as_deref(), Some("WireGuard Tunnel"));
        // Windows' own rule still refuses a stray space.
        let dht = Dht {
            interface: Some(" wg0".into()),
            ..Dht::default()
        };
        assert!(dht.crawl_interface().is_err());
    }

    /// X-trigram-switch: the trigram index is on unless `config.toml`
    /// turns it off (low-resource mode off by default).
    #[test]
    fn the_trigram_index_is_on_unless_the_file_turns_it_off() {
        assert!(Config::default().search.trigram);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[search]\nheap_mib = 64\n").unwrap();
        assert!(Config::load(Some(&path), no_env).unwrap().search.trigram);
        std::fs::write(&path, "[search]\ntrigram = false\n").unwrap();
        let c = Config::load(Some(&path), no_env).unwrap();
        assert!(!c.search.trigram);
        assert!(
            c.search.enabled,
            "the rest of the section keeps its defaults"
        );
    }

    /// X-vpn-bind: `dht.interface` is checked at load (Linux's rules).
    #[test]
    fn the_crawl_interface_is_checked() {
        let dht = |interface: Option<&str>, bind: &str| Dht {
            interface: interface.map(str::to_owned),
            bind: vec![bind.parse().unwrap()],
            ..Dht::default()
        };
        // Unset or empty: any route.
        assert!(
            dht(None, "0.0.0.0:6881")
                .crawl_interface()
                .unwrap()
                .is_none()
        );
        assert!(
            dht(Some(""), "0.0.0.0:6881")
                .crawl_interface()
                .unwrap()
                .is_none()
        );
        assert_eq!(
            dht(Some("wg0"), "0.0.0.0:6881")
                .crawl_interface()
                .unwrap()
                .unwrap()
                .name(),
            "wg0"
        );
        // A name the platform's rule refuses: a newline is whitespace to
        // Linux and a control character to Windows (whose friendly names
        // may hold a `/`).
        let bad = "wg\n0";
        let e = dht(Some(bad), "0.0.0.0:6881")
            .crawl_interface()
            .unwrap_err();
        assert!(e.to_string().starts_with("dht.interface:"), "{e}");
        // A specific bind address could belong to another interface.
        let e = dht(Some("wg0"), "192.168.1.5:6881")
            .crawl_interface()
            .unwrap_err();
        assert!(e.to_string().contains("unspecified"), "{e}");
        // Without an interface a specific bind is fine, as before.
        assert!(dht(None, "192.168.1.5:6881").crawl_interface().is_ok());
    }

    /// X-vpn-logs: a worker's crawl interface refusal ends with its own
    /// hint (its config.toml) instead of the one on resetting a value
    /// saved in the app, which a worker has none of. The refusal before
    /// the hint is word for word `serve`'s, and any other message is left
    /// as it is.
    #[test]
    fn a_worker_gets_its_own_hint_for_a_refused_crawl_interface() {
        let refused = |interface: &str, bind: &str| {
            Dht {
                interface: Some(interface.to_owned()),
                bind: vec![bind.parse().unwrap()],
                ..Dht::default()
            }
            .crawl_interface()
            .unwrap_err()
            .0
        };
        for (serve, hint) in [
            (refused("wg\n0", "0.0.0.0:6881"), WORKER_INTERFACE_HINT),
            // The bind's hint never says to remove the interface.
            (refused("wg0", "192.0.2.5:6881"), WORKER_BIND_HINT),
        ] {
            assert!(serve.ends_with(RESET_SAVED_INTERFACE), "{serve}");
            let worker = for_worker(&serve);
            let why = serve.strip_suffix(RESET_SAVED_INTERFACE).unwrap();
            assert_eq!(worker, format!("{why}{hint}"));
            assert!(!worker.contains("saved in the app"), "{worker}");
            assert!(!worker.contains("lodestar settings"), "{worker}");
            assert!(
                !worker.contains("--interface"),
                "the service takes no flag: {worker}"
            );
            assert!(worker.contains("this worker's config file"), "{worker}");
            // As the services' load gives it, `config: ` first.
            assert_eq!(
                for_worker(&format!("config: {serve}")),
                format!("config: {worker}")
            );
            // Mapped once is mapped for good.
            assert_eq!(for_worker(&worker), worker);
        }
        for other in [
            SERVE_REFUSES_WORKER_INTERFACE.to_owned(),
            "LODESTAR_HTTP_BIND: can't parse \"x\"".to_owned(),
            String::new(),
        ] {
            assert_eq!(for_worker(&other), other);
        }
        // `serve`'s own load keeps its hint: nothing in this test binary
        // says it's a worker ([`load_for_worker`] is `main`'s).
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[dht]\ninterface = \"wg\\n0\"\n").unwrap();
        let e = Config::load(Some(&path), no_env).unwrap_err().0;
        assert!(e.ends_with(RESET_SAVED_INTERFACE), "{e}");
    }

    fn no_env(_: &str) -> Option<String> {
        None
    }

    /// X-vpn-serve-env: `serve` refuses the worker's crawl interface
    /// variable whatever its value (a name, empty, blank, or not valid
    /// Unicode), naming its own setting; unset, it starts.
    #[test]
    fn serve_refuses_the_workers_crawl_interface_variable() {
        use std::ffi::OsString;
        // The variable the worker reads, by its own constant.
        assert_eq!(WORKER_INTERFACE_ENV, crate::cli::worker::INTERFACE_ENV);
        let with =
            |key: &'static str, value: OsString| move |k: &str| (k == key).then(|| value.clone());
        assert!(refuse_worker_interface(|_: &str| None).is_ok(), "unset");
        assert!(
            refuse_worker_interface(with("LODESTAR_DHT_PORT", "6881".into())).is_ok(),
            "another variable"
        );
        #[cfg(unix)]
        let undecodable = {
            use std::os::unix::ffi::OsStrExt;
            std::ffi::OsStr::from_bytes(b"wg\xff0").to_owned()
        };
        #[cfg(windows)]
        let undecodable = {
            use std::os::windows::ffi::OsStringExt;
            // An unpaired surrogate.
            OsString::from_wide(&[0x77, 0x67, 0xD800, 0x30])
        };
        assert!(undecodable.to_str().is_none());
        for value in [
            OsString::from("wg0"),
            OsString::from("WireGuard Tunnel"),
            OsString::from(""),
            OsString::from("  "),
            undecodable,
        ] {
            let e = refuse_worker_interface(with(WORKER_INTERFACE_ENV, value.clone()))
                .expect_err(&format!("{value:?}"))
                .0;
            assert_eq!(e, SERVE_REFUSES_WORKER_INTERFACE);
        }
        // What it says: the variable, who reads it, and the server's own
        // setting, where it is and how to set it with the app stopped. The
        // value is never echoed.
        for part in [
            "LODESTAR_DHT_INTERFACE is set",
            "`lodestar worker`",
            "crawl by any route",
            "VPN interface in Settings → Crawler (crawler.interface)",
            "`lodestar settings set crawler.interface wg0`",
            "[dht]",
        ] {
            assert!(SERVE_REFUSES_WORKER_INTERFACE.contains(part), "{part}");
        }
    }

    /// Only `serve` refuses it: the config load every command shares
    /// (`lodestar worker` and `lodestar settings` among them) ignores the
    /// variable, and it never becomes the server's crawl interface.
    #[test]
    fn the_config_load_leaves_the_workers_variable_alone() {
        let env = |k: &str| (k == WORKER_INTERFACE_ENV).then(|| "wg0".to_string());
        let c = Config::load(None, env).unwrap();
        assert_eq!(c.dht.interface, None);
        assert!(c.dht.crawl_interface().unwrap().is_none());
    }

    #[test]
    fn defaults_follow_the_plan() {
        let c = Config::load(None, no_env).unwrap();
        assert_eq!(c.http.bind.port(), 8090);
        assert_eq!(c.dht.bind[0].port(), 6881);
        assert!(c.dht.enabled);
        let p = c.pipeline_config().unwrap();
        assert_eq!(p.pool.max_sockets, 400);
        assert_eq!(p.fetch.encryption, Encryption::Prefer);
        assert_eq!(
            c.dht_config().state_path,
            Some(PathBuf::from("data").join("dht-state.bin"))
        );
    }

    #[test]
    fn file_then_environment() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            r#"
            data_dir = "/srv/lodestar"
            [dht]
            intensity = "low"
            bind = ["0.0.0.0:7000", "[::]:7000"]
            [fetch]
            encryption = "require"
            "#,
        )
        .unwrap();
        let env = |k: &str| match k {
            "LODESTAR_DHT_PORT" => Some("6999".to_string()),
            "LODESTAR_HTTP_BIND" => Some("127.0.0.1:9000".to_string()),
            "LODESTAR_INTENSITY" => Some("aggressive".to_string()),
            _ => None,
        };
        let c = Config::load(Some(&path), env).unwrap();
        assert_eq!(c.data_dir, PathBuf::from("/srv/lodestar"));
        assert!(c.dht.bind.iter().all(|a| a.port() == 6999));
        assert_eq!(c.http.bind, "127.0.0.1:9000".parse().unwrap());
        assert_eq!(c.dht.intensity, IntensityName::Aggressive);
        assert_eq!(c.pipeline_config().unwrap().pool.max_sockets, 1000);
        assert_eq!(
            c.pipeline_config().unwrap().fetch.encryption,
            Encryption::Require
        );
    }

    #[test]
    fn local_only_by_default_yields_to_the_file_and_the_environment() {
        let mut c = Config::load(None, no_env).unwrap();
        c.local_only_by_default();
        assert_eq!(c.http.bind, LOCAL_ONLY_BIND);
        assert!(c.http.bind.ip().is_loopback());
        assert_eq!(c.http.bind.port(), Http::default().bind.port());

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[http]\nbind = \"0.0.0.0:8090\"\n").unwrap();
        let mut c = Config::load(Some(&path), no_env).unwrap();
        c.local_only_by_default();
        assert_eq!(c.http.bind, "0.0.0.0:8090".parse().unwrap());

        // Another key in [http] leaves the address to the default.
        std::fs::write(&path, "[http]\nsecure_cookies = true\n").unwrap();
        let mut c = Config::load(Some(&path), no_env).unwrap();
        c.local_only_by_default();
        assert_eq!(c.http.bind, LOCAL_ONLY_BIND);

        let env = |k: &str| (k == "LODESTAR_HTTP_BIND").then(|| "192.168.1.20:8090".to_string());
        let mut c = Config::load(None, env).unwrap();
        c.local_only_by_default();
        assert_eq!(c.http.bind, "192.168.1.20:8090".parse().unwrap());
    }

    /// The portable launcher opens the page where the local-only default
    /// answers, by address, so no name lookup comes first.
    #[test]
    fn the_portable_launcher_opens_the_local_only_address() {
        let cmd = include_str!("../../../packaging/windows/portable/Start Lodestar.cmd");
        let url = format!("http://{LOCAL_ONLY_BIND}/");
        assert!(cmd.contains(&format!("start {url}")), "{cmd}");
        assert!(!cmd.contains("localhost"), "{cmd}");
        let readme = include_str!("../../../packaging/windows/portable/README.txt");
        assert!(readme.contains(&url), "{readme}");
    }

    /// `http.allowed_hosts` from the file, replaced by the environment's
    /// comma-separated list; an entry that isn't a host name stops the
    /// load and is named by its place.
    #[test]
    fn allowed_hosts_come_from_the_file_or_the_environment() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            "[http]\nallowed_hosts = [\"lodestar.example.com\", \".home.example.net\"]\n",
        )
        .unwrap();
        let c = Config::load(Some(&path), no_env).unwrap();
        assert_eq!(
            c.http.allowed_hosts,
            ["lodestar.example.com", ".home.example.net"]
        );
        let hosts = c.http.allowed_hosts().unwrap();
        assert!(hosts.allows("lodestar.example.com:443") && hosts.allows("nas.home.example.net"));
        assert!(!hosts.allows("example.com"));
        assert!(Config::default().http.allowed_hosts.is_empty());

        let env = |k: &str| {
            (k == "LODESTAR_HTTP_ALLOWED_HOSTS").then(|| " a.example.com, ,b.example.org ".into())
        };
        let c = Config::load(Some(&path), env).unwrap();
        assert_eq!(c.http.allowed_hosts, ["a.example.com", "b.example.org"]);
        assert!(c.layers.in_env("LODESTAR_HTTP_ALLOWED_HOSTS"));

        // Blank is unset: the file's list stays, and the setting isn't marked as set there.
        let blank = |k: &str| (k == "LODESTAR_HTTP_ALLOWED_HOSTS").then(|| "  ".into());
        let c = Config::load(Some(&path), blank).unwrap();
        assert_eq!(
            c.http.allowed_hosts,
            ["lodestar.example.com", ".home.example.net"]
        );
        assert!(!c.layers.in_env("LODESTAR_HTTP_ALLOWED_HOSTS"));

        let bad = |k: &str| (k == "LODESTAR_HTTP_ALLOWED_HOSTS").then(|| "*.example.com".into());
        let e = Config::load(None, bad).unwrap_err();
        assert!(
            e.0.contains("http.allowed_hosts entry 1 ") && !e.0.contains("*.example.com"),
            "{}",
            e.0
        );
    }

    /// A blank `LODESTAR_INTENSITY`, which a container template's empty
    /// field passes, is unset: the file's value stays, and the app's
    /// setting isn't locked.
    #[test]
    fn a_blank_intensity_variable_counts_as_unset() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[dht]\nintensity = \"low\"\n").unwrap();
        for value in ["", "  "] {
            let blank = |k: &str| (k == "LODESTAR_INTENSITY").then(|| value.to_owned());
            let c = Config::load(Some(&path), blank).unwrap();
            assert_eq!(c.dht.intensity, IntensityName::Low, "{value:?}");
            assert!(!c.layers.in_env("LODESTAR_INTENSITY"), "{value:?}");
            let c = Config::load(None, blank).unwrap();
            assert_eq!(c.dht.intensity, Config::default().dht.intensity);
        }
        let set = |k: &str| (k == "LODESTAR_INTENSITY").then(|| "aggressive".to_owned());
        let c = Config::load(Some(&path), set).unwrap();
        assert_eq!(c.dht.intensity, IntensityName::Aggressive);
        assert!(c.layers.in_env("LODESTAR_INTENSITY"));
        // A word it doesn't know still stops the start, and is named.
        let wrong = |k: &str| (k == "LODESTAR_INTENSITY").then(|| "turbo".to_owned());
        let e = Config::load(None, wrong).unwrap_err();
        assert_eq!(e.0, "LODESTAR_INTENSITY: can't parse \"turbo\"");
    }

    /// A blank `LODESTAR_DHT_PORT` is unset too: the file's port stays.
    #[test]
    fn a_blank_dht_port_variable_counts_as_unset() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[dht]\nbind = [\"0.0.0.0:7000\"]\n").unwrap();
        let ports = |c: &Config| c.dht.bind.iter().map(|a| a.port()).collect::<Vec<_>>();
        for value in ["", "  "] {
            let blank = |k: &str| (k == "LODESTAR_DHT_PORT").then(|| value.to_owned());
            let c = Config::load(Some(&path), blank).unwrap();
            assert_eq!(ports(&c), [7000], "{value:?}");
            assert!(!c.layers.in_env("LODESTAR_DHT_PORT"), "{value:?}");
            let c = Config::load(None, blank).unwrap();
            assert_eq!(ports(&c), ports(&Config::default()));
        }
        let set = |v: &'static str| move |k: &str| (k == "LODESTAR_DHT_PORT").then(|| v.into());
        let c = Config::load(Some(&path), set("6999")).unwrap();
        assert_eq!(ports(&c), [6999]);
        assert!(c.layers.in_env("LODESTAR_DHT_PORT"));
        let e = Config::load(None, set("port")).unwrap_err();
        assert_eq!(e.0, "LODESTAR_DHT_PORT: can't parse \"port\"");
    }

    /// Restart with gluetun can't be emptied by mistake: the start stops
    /// and says what to enter.
    #[test]
    fn a_blank_exit_on_network_loss_says_what_to_enter() {
        for value in ["", "yes"] {
            let env = |k: &str| (k == "LODESTAR_EXIT_ON_NETWORK_LOSS").then(|| value.to_owned());
            let e = Config::load(None, env).unwrap_err();
            assert_eq!(
                e.0,
                format!("LODESTAR_EXIT_ON_NETWORK_LOSS: can't parse {value:?}: use true or false")
            );
        }
    }

    #[test]
    fn layers_record_what_the_file_and_environment_set() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "log = \"debug\"\n[dht]\nintensity = \"low\"\n").unwrap();
        let env = |k: &str| (k == "LODESTAR_HTTP_BIND").then(|| "127.0.0.1:1".to_string());
        let c = Config::load(Some(&path), env).unwrap();
        assert!(c.layers.in_file("log"));
        assert!(c.layers.in_file("dht.intensity"));
        assert!(!c.layers.in_file("dht.bind"));
        assert!(!c.layers.in_file("log.level"));
        assert!(!c.layers.in_file("http.bind"));
        assert_eq!(c.layers.env, ["LODESTAR_HTTP_BIND"]);
        assert!(c.layers.in_env("LODESTAR_HTTP_BIND"));
        let c = Config::load(None, no_env).unwrap();
        assert!(c.layers.file.is_empty() && c.layers.env.is_empty());
    }

    #[test]
    fn zero_sockets_follow_the_intensity() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            "[fetch]\nmax_sockets = 0\n[dht]\nintensity = \"low\"\n",
        )
        .unwrap();
        let c = Config::load(Some(&path), no_env).unwrap();
        assert_eq!(c.pipeline_config().unwrap().pool.max_sockets, 100);
    }

    #[test]
    fn updates_come_from_the_file_and_the_environment() {
        assert_eq!(
            Config::load(None, no_env).unwrap().updates,
            Updates::default()
        );
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            "[updates]\nmode = \"notify\"\nlevel = \"features\"\nwindow = \"23:00-01:00\"\nwait_days = 5\n",
        )
        .unwrap();
        let c = Config::load(Some(&path), no_env).unwrap();
        assert_eq!(
            (
                c.updates.mode,
                c.updates.level,
                c.updates.wait_days,
                c.updates.window.as_str()
            ),
            (UpdateMode::Notify, UpdateLevel::Features, 5, "23:00-01:00")
        );
        let env = |k: &str| match k {
            "LODESTAR_UPDATES" => Some("auto".to_string()),
            "LODESTAR_UPDATES_CHANNEL" => Some("beta".to_string()),
            "LODESTAR_UPDATES_SECURITY_FIXES" => Some("off".to_string()),
            "LODESTAR_UPDATES_WAIT_DAYS" => Some("0".to_string()),
            "LODESTAR_UPDATES_NOTIFY_AFTER" => Some("false".to_string()),
            _ => None,
        };
        let c = Config::load(Some(&path), env).unwrap();
        assert_eq!(
            (
                c.updates.mode,
                c.updates.channel,
                c.updates.security_fixes,
                c.updates.wait_days
            ),
            (UpdateMode::Auto, UpdateChannel::Beta, SecurityFixes::Off, 0)
        );
        assert!(!c.updates.notify_after);
        assert!(c.layers.in_env("LODESTAR_UPDATES"));
    }

    /// 1.0 offers no Nightly (owner-decisions §2.113, item 3): a
    /// `nightly` channel in the file or the environment reads as Beta,
    /// says where it was set, and never fails the start.
    #[test]
    fn a_nightly_channel_reads_as_beta() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[updates]\nchannel = \"nightly\"\n").unwrap();
        let c = Config::load(Some(&path), no_env).unwrap();
        assert_eq!(c.updates.channel, UpdateChannel::Beta);
        assert_eq!(c.updates.channel_moved, Some(ChannelMoved::File));

        let env = |v: &'static str| {
            move |k: &str| (k == "LODESTAR_UPDATES_CHANNEL").then(|| v.to_string())
        };
        let c = Config::load(None, env("nightly")).unwrap();
        assert_eq!(c.updates.channel, UpdateChannel::Beta);
        assert_eq!(c.updates.channel_moved, Some(ChannelMoved::Env));
        // The environment wins over the file, and so does its word.
        let c = Config::load(Some(&path), env("stable")).unwrap();
        assert_eq!(c.updates.channel, UpdateChannel::Stable);
        assert_eq!(c.updates.channel_moved, None);
        let c = Config::load(Some(&path), env("nightly")).unwrap();
        assert_eq!(c.updates.channel_moved, Some(ChannelMoved::Env));
        // Stable and Beta are read as they are, with nothing moved.
        for (word, channel) in [
            ("stable", UpdateChannel::Stable),
            ("beta", UpdateChannel::Beta),
        ] {
            std::fs::write(&path, format!("[updates]\nchannel = \"{word}\"\n")).unwrap();
            let c = Config::load(Some(&path), no_env).unwrap();
            assert_eq!(
                (c.updates.channel, c.updates.channel_moved),
                (channel, None)
            );
        }
        // Anything else is still an error.
        assert!(Config::load(None, env("Nightly")).is_err());
        assert!(Config::load(None, env("dev")).is_err());
    }

    #[test]
    fn bad_update_values_are_errors() {
        for (var, value) in [
            ("LODESTAR_UPDATES", "sometimes"),
            ("LODESTAR_UPDATES_LEVEL", "everything"),
            ("LODESTAR_UPDATES_WAIT_DAYS", "15"),
            ("LODESTAR_UPDATES_WAIT_DAYS", "-1"),
            ("LODESTAR_UPDATES_WINDOW", "03:00-03:00"),
            ("LODESTAR_UPDATES_WINDOW", "3am"),
            ("LODESTAR_UPDATES_ALLOW_REINDEX", "yes"),
        ] {
            let env = |k: &str| (k == var).then(|| value.to_string());
            assert!(Config::load(None, env).is_err(), "{var}={value}");
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[updates]\nwait_days = 30\n").unwrap();
        assert!(Config::load(Some(&path), no_env).is_err());
    }

    #[test]
    fn typos_and_bad_values_are_errors() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[dht]\nintensty = \"low\"\n").unwrap();
        assert!(Config::load(Some(&path), no_env).is_err());
        let bad = |k: &str| (k == "LODESTAR_INTENSITY").then(|| "turbo".to_string());
        assert!(Config::load(None, bad).is_err());
        assert!(Config::load(Some(&dir.path().join("missing.toml")), no_env).is_err());
    }

    /// A refused file is named with the line, the key and what goes there.
    #[test]
    fn a_refused_file_is_named_with_its_line_and_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        for (text, says) in [
            (
                "log = \"info\"\n[http]\nbind = \"word\"\n",
                ", line 3: `http.bind` isn't valid; expected an address and port",
            ),
            (
                "[http]\nbnd = 1\n",
                ", line 2: `http.bnd` isn't a setting; expected one of `bind`",
            ),
            (
                "[dht]\nenabled = 5\n",
                ", line 2: `dht.enabled` isn't valid; expected a boolean",
            ),
            (
                "[[subscriptions.lists]]\nurl = \"word\"\n",
                ", line 1: `subscriptions.lists[1]` needs `kind`",
            ),
            // What was expected follows the value, whatever that says.
            (
                "[dht]\nintensity = \"one, expected two\"\n",
                ", line 2: `dht.intensity` isn't valid; expected one of `low`",
            ),
            // A key's name is shown only when it's a plain word.
            (
                "[http]\n\"two words\" = 1\n",
                ", line 2: `http.[hidden]` isn't a setting",
            ),
            (
                "[http]\n0123456789abcdef0123456789abcdef01234567 = 1\n",
                ", line 2: `http.[hidden]` isn't a setting",
            ),
            ("\n[http\n", ", line 2: "),
        ] {
            std::fs::write(&path, text).unwrap();
            let e = Config::load(Some(&path), no_env).unwrap_err().0;
            assert!(e.starts_with(&format!("{}{says}", path.display())), "{e}");
        }
    }

    /// The keys a table of the config takes, by its header, as the type
    /// itself lists them; `None` when `header` names no such table.
    fn keys_of(header: &str) -> Option<Vec<String>> {
        let e = toml::from_str::<Config>(&format!("{header}\nnosuchkey = 1\n")).unwrap_err();
        let known = e.message().strip_prefix("unknown field `nosuchkey`, ")?;
        Some(
            known
                .split('`')
                .skip(1)
                .step_by(2)
                .map(str::to_owned)
                .collect(),
        )
    }

    /// Every key that isn't a table, with its table's header.
    fn every_key(header: &str, within: &str, out: &mut Vec<(String, String)>) {
        for key in keys_of(header).unwrap() {
            let path = format!("{within}{key}");
            let table = [format!("[{path}]"), format!("[[{path}]]")]
                .into_iter()
                .find(|h| keys_of(h).is_some());
            match table {
                Some(h) => every_key(&h, &format!("{path}."), out),
                None => out.push((header.to_owned(), key)),
            }
        }
    }

    /// Every key the config has, one added later included: a random word in
    /// its value never shows in a refusal, however its line is broken.
    #[test]
    fn no_key_of_a_refused_file_shows_its_value() {
        let mut keys = Vec::new();
        every_key("", "", &mut keys);
        assert!(keys.len() >= 60, "{} keys: {keys:?}", keys.len());
        // Letters alone, which nothing else hides, so only the refusal's own
        // words can keep it out.
        let mut raw = [0u8; 16];
        getrandom::fill(&mut raw).unwrap();
        let marker: String = raw.iter().map(|b| char::from(b'g' + b % 16)).collect();
        assert_eq!(scrub_text(&marker), marker);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        for (header, key) in &keys {
            // One value and a list: whichever the key takes, the other is
            // the wrong type.
            for (value, always_refused) in [
                (format!("\"{marker}\""), false),
                (format!("[\"{marker}\"]"), false),
                // Without its closing quote.
                (format!("\"{marker}"), true),
                (format!("[\"{marker}]"), true),
                // Beside a key there's no setting for.
                (format!("\"{marker}\"\nnosuchkey = \"{marker}\""), true),
                (format!("[\"{marker}\"]\nnosuchkey = \"{marker}\""), true),
            ] {
                let text = format!("{header}\n{key} = {value}\n");
                std::fs::write(&path, &text).unwrap();
                match Config::load(Some(&path), no_env) {
                    Err(e) => assert!(!e.0.contains(&marker), "{header} {key}: {e}"),
                    Ok(_) => assert!(!always_refused, "loaded: {text}"),
                }
            }
        }
    }

    #[test]
    fn blocklists_parse_hex_lines() {
        let mut set = HashSet::new();
        let text = "# comment\n\nABCDEF0123456789abcdef0123456789abcdef01  # trailing\n";
        parse_blocklist(text, &mut set).unwrap();
        assert_eq!(set.len(), 1);
        assert!(set.contains(&parse_hex20("abcdef0123456789abcdef0123456789abcdef01").unwrap()));
        assert_eq!(parse_blocklist("zz\n", &mut set), Err(1));
        assert_eq!(parse_blocklist("\n\nabcd", &mut set), Err(3));
    }

    #[test]
    fn scrape_settings() {
        let c = Config::load(None, no_env).unwrap();
        let (h, trackers) = c.health_config().unwrap().unwrap();
        assert_eq!(trackers.len(), DEFAULT_TRACKERS.len());
        assert_eq!(h.interval, Duration::from_secs(2));
        assert_eq!(h.http_interval, Duration::from_secs(6));
        assert!(h.dht);
        assert_eq!(h.udp.bind, None, "unspecified DHT bind: any address");

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            r#"
            [dht]
            intensity = "low"
            bind = ["10.8.0.2:6881"]
            [scrape]
            trackers = ["udp://a.example:1/announce", "udp://A.example:1", "http://b.example/announce"]
            "#,
        )
        .unwrap();
        let c = Config::load(Some(&path), no_env).unwrap();
        let (h, trackers) = c.health_config().unwrap().unwrap();
        assert_eq!(trackers.len(), 2, "the same tracker counts once");
        assert_eq!(h.interval, Duration::from_secs(5));
        assert_eq!(h.udp.bind, Some("10.8.0.2:0".parse().unwrap()));

        std::fs::write(&path, "[scrape]\ntrackers = [\"wss://x.example\"]\n").unwrap();
        let c = Config::load(Some(&path), no_env).unwrap();
        assert!(c.health_config().is_err());
        std::fs::write(
            &path,
            "[scrape]\ntrackers = [\"udp://a.example:1\", \"https://t.example/secret123/x\"]\n",
        )
        .unwrap();
        let c = Config::load(Some(&path), no_env).unwrap();
        let e = c.health_config().unwrap_err().to_string();
        assert!(e.contains("entry 2") && !e.contains("secret123"), "{e}");

        let off = |k: &str| (k == "LODESTAR_SCRAPE_ENABLED").then(|| "false".to_string());
        let c = Config::load(None, off).unwrap();
        assert!(c.health_config().unwrap().is_none());
    }

    #[test]
    fn ranking_weights() {
        let c = Config::load(None, no_env).unwrap();
        assert_eq!(c.ranking.weights(), RankWeights::default());
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[ranking]\nseeders = 0.5\nfreshness_floor = 3.0\n").unwrap();
        let w = Config::load(Some(&path), no_env).unwrap().ranking.weights();
        assert_eq!(w.seeders, 0.5);
        assert_eq!(w.freshness_floor, 1.0, "clamped");
        std::fs::write(&path, "[ranking]\nseeder = 0.5\n").unwrap();
        assert!(Config::load(Some(&path), no_env).is_err());
        for bad in ["seeders = nan", "junk = inf", "suspect = -inf"] {
            std::fs::write(&path, format!("[ranking]\n{bad}\n")).unwrap();
            let e = Config::load(Some(&path), no_env).unwrap_err();
            let field = bad.split(' ').next().unwrap();
            assert!(e.0.contains(&format!("ranking.{field}")), "{bad}: {e}");
        }
    }

    #[test]
    fn exit_on_network_loss_is_off_unless_asked_for() {
        let c = Config::load(None, no_env).unwrap();
        assert!(!c.exit_on_network_loss, "never on in a native default");
        let c = Config::load(None, |k: &str| {
            (k == "LODESTAR_EXIT_ON_NETWORK_LOSS").then(|| "true".to_string())
        })
        .unwrap();
        assert!(c.exit_on_network_loss);
        let e = Config::load(None, |k: &str| {
            (k == "LODESTAR_EXIT_ON_NETWORK_LOSS").then(|| "yes".to_string())
        });
        assert!(e.is_err(), "only true or false");
        // Not a config.toml key: the file can't turn it on.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "exit_on_network_loss = true\n").unwrap();
        assert!(Config::load(Some(&path), no_env).is_err());
    }

    /// X-dht-switch-identity: the value for one switch name.
    fn switch(c: &Config, name: &str) -> bool {
        c.dht
            .switches()
            .iter()
            .find(|(n, _)| *n == name)
            .unwrap_or_else(|| panic!("no switch {name}"))
            .1
    }

    #[test]
    fn switches_match_the_compiled_defaults() {
        let c = Config::load(None, no_env).unwrap();
        let s = c.dht.switches();
        // 12 crawler switches and `safe_restart`, each named once.
        let names: std::collections::BTreeSet<_> = s.iter().map(|(n, _)| *n).collect();
        assert_eq!(names.len(), 13);
        // What G-cr-qual qualified (CR-COMB): every switch but `route_backoff`.
        for (name, on) in s {
            assert_eq!(on, name != "route_backoff", "{name}");
        }
        assert_eq!(c.dht.intensity, IntensityName::Balanced);
        assert_eq!(Dht::default().switches(), s);
    }

    #[test]
    fn each_switch_follows_its_own_variable_and_key() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let defaults = Dht::default().switches();
        for (name, default) in defaults {
            let want = !default;
            let var = format!("LODESTAR_DHT_{}", name.to_uppercase());
            let env = |k: &str| (k == var).then(|| want.to_string());
            let by_env = Config::load(None, env).unwrap();
            std::fs::write(&path, format!("[dht]\n{name} = {want}\n")).unwrap();
            let by_file = Config::load(Some(&path), no_env).unwrap();
            for (how, c) in [("environment", by_env), ("file", by_file)] {
                // Exactly this switch moves, set by `how`.
                for ((other, v), (_, d)) in c.dht.switches().into_iter().zip(defaults) {
                    let expect = if other == name { want } else { d };
                    assert_eq!(v, expect, "{other} with {name} set by {how}");
                }
            }
        }
        // The environment wins over the file, as for every other key.
        std::fs::write(&path, "[dht]\nutp = false\nsafe_restart = false\n").unwrap();
        let env = |k: &str| (k == "LODESTAR_DHT_UTP").then(|| "true".to_string());
        let c = Config::load(Some(&path), env).unwrap();
        assert!(switch(&c, "utp") && !switch(&c, "safe_restart"));
    }

    /// What a worker's node is built with, by switch name.
    fn node_switches(d: &dht::Config) -> [(&'static str, bool); 9] {
        [
            ("responder_hints", d.responder_hints),
            ("target_prefixes", d.target_prefixes),
            ("lookup_end", d.lookup_end),
            ("preset_slots", d.preset_slots),
            ("hint_first", d.hint_first),
            ("sampler_cooldown_split", d.sampler_cooldown_split),
            ("sample_backoff_escalate", d.sample_backoff_escalate),
            ("soft_timeout", d.soft_timeout),
            ("safe_restart", d.restart.is_some()),
        ]
    }

    /// X-worker-switches: a worker's defaults are its own. `safe_restart`
    /// is on and every other switch off, whatever `Dht`'s defaults are:
    /// here each of those is the opposite.
    #[test]
    fn the_main_defaults_never_reach_a_worker() {
        let opposite = |k: &str| {
            let name = k.strip_prefix("LODESTAR_DHT_")?.to_lowercase();
            let known = Dht::default().switches().iter().any(|(n, _)| *n == name);
            known.then(|| (name != "safe_restart").to_string())
        };
        let mut c = Config::load(None, opposite).unwrap();
        // As if the defaults had put the values there.
        c.layers = Layers::default();
        for (name, on) in c.dht.switches() {
            assert_eq!(on, name != "safe_restart", "{name}: the main process's");
        }
        for (name, on) in c.worker_dht().switches() {
            assert_eq!(on, name == "safe_restart", "{name}: a worker's");
        }
        let node = c.worker_dht_config();
        for (name, on) in node_switches(&node) {
            assert_eq!(on, name == "safe_restart", "{name}: a worker's node");
        }
        // The node `dht_memory` measures.
        let measured = dht::Config::worker();
        assert_eq!(node_switches(&node)[..8], node_switches(&measured)[..8]);
    }

    /// X-worker-switches: with the defaults as they are, a worker's node
    /// is the one this pins. The keys that aren't switches still come from
    /// `Dht`'s defaults: one that changes stops here, to be decided (and
    /// measured) for a worker too.
    #[test]
    fn a_workers_node_is_pinned() {
        let d = Config::load(None, no_env).unwrap().worker_dht_config();
        assert_eq!(d.virtual_ids, 4);
        assert!(d.harvest.sample && d.harvest.passive && !d.read_only);
        assert_eq!(d.bind, dht::Config::default().bind);
        assert_eq!(d.bootstrap, dht::DEFAULT_BOOTSTRAP);
        assert!(d.utp.is_none() && !d.allow_private && !d.paused);
    }

    /// X-worker-switches: a switch set for the worker itself, in its file
    /// or its environment, is the worker's, and moves no other.
    #[test]
    fn a_worker_keeps_the_switches_set_for_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let defaults = Config::load(None, no_env).unwrap().worker_dht().switches();
        for (name, default) in defaults {
            for want in [default, !default] {
                let var = format!("LODESTAR_DHT_{}", name.to_uppercase());
                let env = |k: &str| (k == var).then(|| want.to_string());
                let by_env = Config::load(None, env).unwrap();
                std::fs::write(&path, format!("[dht]\n{name} = {want}\n")).unwrap();
                let by_file = Config::load(Some(&path), no_env).unwrap();
                for (how, mut c) in [("environment", by_env), ("file", by_file)] {
                    let expect = defaults.map(|(n, d)| (n, if n == name { want } else { d }));
                    assert_eq!(c.worker_dht().switches(), expect, "{name} set by {how}");
                    let node = c.worker_dht_config();
                    for (n, on) in node_switches(&node) {
                        assert!(expect.contains(&(n, on)), "{n} with {name} set by {how}");
                    }
                    // The other switches' main defaults still don't show.
                    c.dht.lookup_end |= name != "lookup_end";
                    c.dht.soft_timeout |= name != "soft_timeout";
                    assert_eq!(c.worker_dht().switches(), expect, "{name} set by {how}");
                }
            }
        }
    }

    #[test]
    fn switches_agree_with_what_the_crawler_is_built_from() {
        // A mix, so a swapped pair of names would show.
        let on = [
            "LODESTAR_DHT_COORDINATED_ADMISSION",
            "LODESTAR_DHT_TARGET_PREFIXES",
            "LODESTAR_DHT_LOOKUP_END",
            "LODESTAR_DHT_HINT_FIRST",
            "LODESTAR_DHT_SAMPLE_BACKOFF_ESCALATE",
            "LODESTAR_DHT_ROUTE_BACKOFF",
        ];
        let names = Dht::default()
            .switches()
            .map(|(name, _)| format!("LODESTAR_DHT_{}", name.to_uppercase()));
        let env = |k: &str| {
            names
                .iter()
                .any(|n| n == k)
                .then(|| on.contains(&k).to_string())
        };
        for c in [
            Config::load(None, no_env).unwrap(),
            Config::load(None, env).unwrap(),
        ] {
            let d = c.dht_config();
            let p = c.pipeline_config().unwrap();
            let built = [
                ("coordinated_admission", p.pool.coordinated_admission),
                ("responder_hints", d.responder_hints),
                ("streaming_peers", p.pool.streaming_peers),
                ("target_prefixes", d.target_prefixes),
                ("lookup_end", d.lookup_end),
                ("preset_slots", d.preset_slots),
                ("hint_first", d.hint_first && p.pool.hint_first),
                ("sampler_cooldown_split", d.sampler_cooldown_split),
                ("sample_backoff_escalate", d.sample_backoff_escalate),
                ("soft_timeout", d.soft_timeout),
                ("route_backoff", p.fetch.route_backoff),
                ("safe_restart", d.restart.is_some()),
            ];
            // `utp` has no built field here: `services` wires its socket
            // from `dht.utp` where the DHT starts, so the real binary's
            // test (`tests/dht_switch.rs`) checks it end to end.
            let reported: Vec<_> = c
                .dht
                .switches()
                .into_iter()
                .filter(|(n, _)| *n != "utp")
                .collect();
            assert_eq!(reported, built);
        }
    }

    #[test]
    fn safe_restart_is_on_unless_turned_off() {
        // On by default (CR-0w): the restart proof runs, and the start
        // never waits either way.
        let c = Config::load(None, no_env).unwrap();
        assert!(c.dht.safe_restart);
        assert!(c.dht_config().restart.is_some());
        assert_eq!(c.dht_config().sample_start_delay, None, "no start wait");
        // The environment or the file turns it off.
        let off = |k: &str| (k == "LODESTAR_DHT_SAFE_RESTART").then(|| "false".to_string());
        let c = Config::load(None, off).unwrap();
        assert!(!c.dht.safe_restart);
        assert!(c.dht_config().restart.is_none());
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[dht]\nsafe_restart = false\n").unwrap();
        assert!(
            Config::load(Some(&path), no_env)
                .unwrap()
                .dht_config()
                .restart
                .is_none()
        );
        // The witness dir defaults to the platform's state directory.
        let env = |k: &str| match k {
            "LODESTAR_DHT_SAFE_RESTART" => Some("true".to_string()),
            "HOME" => Some("/home/me".to_string()),
            "LOCALAPPDATA" => Some(r"C:\Users\me\AppData\Local".to_string()),
            _ => None,
        };
        let c = Config::load(None, env).unwrap();
        let restart = c.dht_config().restart.expect("on");
        let want = if cfg!(windows) {
            PathBuf::from(r"C:\Users\me\AppData\Local")
                .join("Lodestar")
                .join("witness")
        } else {
            PathBuf::from("/home/me/.local/state/lodestar")
        };
        assert_eq!(restart.witness_dir, Some(want));
        // A configured dir wins over the default.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            "[dht]\nsafe_restart = true\nrestart_witness_dir = \"/srv/witness\"\n",
        )
        .unwrap();
        let c = Config::load(Some(&path), env).unwrap();
        assert_eq!(
            c.dht_config().restart.unwrap().witness_dir,
            Some(PathBuf::from("/srv/witness"))
        );
        assert!(
            Config::load(None, |k: &str| {
                (k == "LODESTAR_DHT_SAFE_RESTART").then(|| "maybe".to_string())
            })
            .is_err()
        );
        // Packaging's variable wins over the file and the default.
        let packaged = |k: &str| match k {
            "LODESTAR_DHT_SAFE_RESTART" => Some("true".to_string()),
            "LODESTAR_DHT_WITNESS_DIR" => Some("/var/lib/lodestar-witness".to_string()),
            "HOME" => Some("/home/me".to_string()),
            _ => None,
        };
        let c = Config::load(Some(&path), packaged).unwrap();
        assert_eq!(
            c.dht_config().restart.unwrap().witness_dir,
            Some(PathBuf::from("/var/lib/lodestar-witness"))
        );
        assert!(c.layers.in_env("LODESTAR_DHT_WITNESS_DIR"));
    }

    #[test]
    fn target_prefixes_is_on_unless_turned_off() {
        let c = Config::load(None, no_env).unwrap();
        assert!(c.dht.target_prefixes);
        assert!(c.dht_config().target_prefixes);
        let env = |k: &str| (k == "LODESTAR_DHT_TARGET_PREFIXES").then(|| "false".to_string());
        assert!(
            !Config::load(None, env)
                .unwrap()
                .dht_config()
                .target_prefixes
        );
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[dht]\ntarget_prefixes = false\n").unwrap();
        let c = Config::load(Some(&path), no_env).unwrap();
        assert!(!c.dht_config().target_prefixes);
        std::fs::write(&path, "[dht]\ntarget_prefixes = 1\n").unwrap();
        assert!(Config::load(Some(&path), no_env).is_err());
        let bad = |k: &str| (k == "LODESTAR_DHT_TARGET_PREFIXES").then(|| "on".to_string());
        assert!(Config::load(None, bad).is_err());
    }

    #[test]
    fn sampler_cooldown_split_is_on_unless_turned_off() {
        let c = Config::load(None, no_env).unwrap();
        assert!(c.dht.sampler_cooldown_split);
        assert!(c.dht_config().sampler_cooldown_split);
        let env =
            |k: &str| (k == "LODESTAR_DHT_SAMPLER_COOLDOWN_SPLIT").then(|| "false".to_string());
        assert!(
            !Config::load(None, env)
                .unwrap()
                .dht_config()
                .sampler_cooldown_split
        );
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[dht]\nsampler_cooldown_split = false\n").unwrap();
        let c = Config::load(Some(&path), no_env).unwrap();
        assert!(!c.dht_config().sampler_cooldown_split);
        std::fs::write(&path, "[dht]\nsampler_cooldown_split = 1\n").unwrap();
        assert!(Config::load(Some(&path), no_env).is_err());
        let bad = |k: &str| (k == "LODESTAR_DHT_SAMPLER_COOLDOWN_SPLIT").then(|| "on".to_string());
        assert!(Config::load(None, bad).is_err());
    }

    #[test]
    fn sample_backoff_escalate_is_on_unless_turned_off() {
        let c = Config::load(None, no_env).unwrap();
        assert!(c.dht.sample_backoff_escalate);
        assert!(c.dht_config().sample_backoff_escalate);
        let env =
            |k: &str| (k == "LODESTAR_DHT_SAMPLE_BACKOFF_ESCALATE").then(|| "false".to_string());
        assert!(
            !Config::load(None, env)
                .unwrap()
                .dht_config()
                .sample_backoff_escalate
        );
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[dht]\nsample_backoff_escalate = false\n").unwrap();
        let c = Config::load(Some(&path), no_env).unwrap();
        assert!(!c.dht_config().sample_backoff_escalate);
        std::fs::write(&path, "[dht]\nsample_backoff_escalate = 1\n").unwrap();
        assert!(Config::load(Some(&path), no_env).is_err());
        let bad = |k: &str| (k == "LODESTAR_DHT_SAMPLE_BACKOFF_ESCALATE").then(|| "on".to_string());
        assert!(Config::load(None, bad).is_err());
    }

    /// The metadata size limit is used as it is up to 47 MiB and held to
    /// 47 MiB above.
    #[test]
    fn the_metadata_limit_is_held_to_47_mib() {
        let mut c = Config::load(None, no_env).unwrap();
        for (mib, used, clamped) in [
            (16, 16, false),
            (47, 47, false),
            (48, 47, true),
            (64, 47, true),
        ] {
            c.fetch.max_metadata_mib = mib;
            assert_eq!(
                c.pipeline_config().unwrap().fetch.max_metadata,
                used << 20,
                "{mib}"
            );
            assert_eq!(c.max_metadata_clamped(), clamped, "{mib}");
        }
    }

    #[test]
    fn utp_is_on_and_route_backoff_off_unless_changed() {
        let c = Config::load(None, no_env).unwrap();
        assert!(c.dht.utp && !c.dht.route_backoff);
        // `services` puts uTP in both where the DHT starts, not here.
        let fetch = c.pipeline_config().unwrap().fetch;
        assert_eq!(fetch.transport, lodestar_peer_wire::Transport::Tcp);
        assert!(fetch.utp.is_none() && !fetch.route_backoff);
        assert!(c.dht_config().utp.is_none());
        let env = |k: &str| match k {
            "LODESTAR_DHT_UTP" => Some("false".into()),
            "LODESTAR_DHT_ROUTE_BACKOFF" => Some("true".into()),
            _ => None,
        };
        let c = Config::load(None, env).unwrap();
        assert!(!c.dht.utp && c.pipeline_config().unwrap().fetch.route_backoff);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[dht]\nutp = false\nroute_backoff = true\n").unwrap();
        let c = Config::load(Some(&path), no_env).unwrap();
        assert!(!c.dht.utp && c.dht.route_backoff);
        std::fs::write(&path, "[dht]\nutp = 1\n").unwrap();
        assert!(Config::load(Some(&path), no_env).is_err());
        let bad = |k: &str| (k == "LODESTAR_DHT_UTP").then(|| "on".to_string());
        assert!(Config::load(None, bad).is_err());
    }

    #[test]
    fn responder_hints_is_on_unless_turned_off() {
        let c = Config::load(None, no_env).unwrap();
        assert!(c.dht.responder_hints);
        assert!(c.dht_config().responder_hints);
        let env = |k: &str| (k == "LODESTAR_DHT_RESPONDER_HINTS").then(|| "false".to_string());
        assert!(
            !Config::load(None, env)
                .unwrap()
                .dht_config()
                .responder_hints
        );
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[dht]\nresponder_hints = false\n").unwrap();
        assert!(
            !Config::load(Some(&path), no_env)
                .unwrap()
                .dht_config()
                .responder_hints
        );
        std::fs::write(&path, "[dht]\nresponder_hints = \"yes\"\n").unwrap();
        assert!(Config::load(Some(&path), no_env).is_err());
        assert!(
            Config::load(None, |k: &str| {
                (k == "LODESTAR_DHT_RESPONDER_HINTS").then(|| "maybe".to_string())
            })
            .is_err()
        );
    }

    #[test]
    fn hint_first_is_on_unless_turned_off() {
        let pool = |c: &Config| c.pipeline_config().unwrap().pool;
        let c = Config::load(None, no_env).unwrap();
        assert!(c.dht.hint_first);
        assert!(c.dht_config().hint_first);
        assert!(pool(&c).hint_first);
        // It doesn't name sources itself.
        assert!(pool(&c).hint_sources.is_empty());
        let env = |k: &str| (k == "LODESTAR_DHT_HINT_FIRST").then(|| "false".to_string());
        let off = Config::load(None, env).unwrap();
        assert!(!off.dht_config().hint_first && !pool(&off).hint_first);
        // CR-1a-H's switch is its own.
        assert!(off.dht_config().responder_hints);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[dht]\nhint_first = false\n").unwrap();
        assert!(
            !Config::load(Some(&path), no_env)
                .unwrap()
                .dht_config()
                .hint_first
        );
        std::fs::write(&path, "[dht]\nhint_first = \"yes\"\n").unwrap();
        assert!(Config::load(Some(&path), no_env).is_err());
        assert!(
            Config::load(None, |k: &str| {
                (k == "LODESTAR_DHT_HINT_FIRST").then(|| "maybe".to_string())
            })
            .is_err()
        );
    }

    #[test]
    fn soft_timeout_is_on_unless_turned_off() {
        let c = Config::load(None, no_env).unwrap();
        assert!(c.dht.soft_timeout);
        assert!(c.dht_config().soft_timeout);
        let env = |k: &str| (k == "LODESTAR_DHT_SOFT_TIMEOUT").then(|| "false".to_string());
        assert!(!Config::load(None, env).unwrap().dht_config().soft_timeout);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[dht]\nsoft_timeout = false\n").unwrap();
        assert!(
            !Config::load(Some(&path), no_env)
                .unwrap()
                .dht_config()
                .soft_timeout
        );
        std::fs::write(&path, "[dht]\nsoft_timeout = \"yes\"\n").unwrap();
        assert!(Config::load(Some(&path), no_env).is_err());
        assert!(
            Config::load(None, |k: &str| {
                (k == "LODESTAR_DHT_SOFT_TIMEOUT").then(|| "maybe".to_string())
            })
            .is_err()
        );
    }

    #[test]
    fn lookup_end_is_on_unless_turned_off() {
        let c = Config::load(None, no_env).unwrap();
        assert!(c.dht.lookup_end);
        assert!(c.dht_config().lookup_end);
        let env = |k: &str| (k == "LODESTAR_DHT_LOOKUP_END").then(|| "false".to_string());
        assert!(!Config::load(None, env).unwrap().dht_config().lookup_end);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[dht]\nlookup_end = false\n").unwrap();
        assert!(
            !Config::load(Some(&path), no_env)
                .unwrap()
                .dht_config()
                .lookup_end
        );
        std::fs::write(&path, "[dht]\nlookup_end = \"yes\"\n").unwrap();
        assert!(Config::load(Some(&path), no_env).is_err());
        assert!(
            Config::load(None, |k: &str| {
                (k == "LODESTAR_DHT_LOOKUP_END").then(|| "maybe".to_string())
            })
            .is_err()
        );
    }

    #[test]
    fn preset_slots_is_on_unless_turned_off() {
        let finders = |c: &Config| c.pipeline_config().unwrap().pool.finder_capacity;
        let c = Config::load(None, no_env).unwrap();
        assert!(c.dht.preset_slots);
        assert!(c.dht_config().preset_slots);
        // The pool's permits are the DHT's slots, for the start preset.
        assert_eq!(c.dht_config().peer_slots(), 128);
        assert_eq!(finders(&c), 128);
        let env = |k: &str| (k == "LODESTAR_DHT_PRESET_SLOTS").then(|| "false".to_string());
        let off = Config::load(None, env).unwrap();
        assert!(!off.dht_config().preset_slots);
        assert_eq!(finders(&off), dht::PEER_REQUEST_CAPACITY);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        for (name, slots) in [("low", 32), ("balanced", 128), ("aggressive", 256)] {
            std::fs::write(&path, format!("[dht]\nintensity = \"{name}\"\n")).unwrap();
            let c = Config::load(Some(&path), no_env).unwrap();
            assert!(c.dht_config().preset_slots, "{name}");
            assert_eq!(finders(&c), slots, "{name}");
            assert_eq!(c.dht_config().peer_slots(), slots, "{name}");
        }
        // Off, every preset keeps 32.
        std::fs::write(
            &path,
            "[dht]\npreset_slots = false\nintensity = \"aggressive\"\n",
        )
        .unwrap();
        assert_eq!(
            finders(&Config::load(Some(&path), no_env).unwrap()),
            dht::PEER_REQUEST_CAPACITY
        );
        std::fs::write(&path, "[dht]\npreset_slots = \"yes\"\n").unwrap();
        assert!(Config::load(Some(&path), no_env).is_err());
        assert!(
            Config::load(None, |k: &str| {
                (k == "LODESTAR_DHT_PRESET_SLOTS").then(|| "maybe".to_string())
            })
            .is_err()
        );
    }

    #[test]
    fn streaming_peers_is_on_unless_turned_off() {
        let pool = |c: &Config| c.pipeline_config().unwrap().pool;
        let c = Config::load(None, no_env).unwrap();
        assert!(c.dht.streaming_peers);
        assert!(pool(&c).streaming_peers);
        let env = |k: &str| (k == "LODESTAR_DHT_STREAMING_PEERS").then(|| "false".to_string());
        assert!(!pool(&Config::load(None, env).unwrap()).streaming_peers);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[dht]\nstreaming_peers = false\n").unwrap();
        assert!(!pool(&Config::load(Some(&path), no_env).unwrap()).streaming_peers);
        std::fs::write(&path, "[dht]\nstreaming_peers = 1\n").unwrap();
        assert!(Config::load(Some(&path), no_env).is_err());
        assert!(
            Config::load(None, |k: &str| {
                (k == "LODESTAR_DHT_STREAMING_PEERS").then(|| "maybe".to_string())
            })
            .is_err()
        );
    }

    #[test]
    fn coordinated_admission_is_on_unless_turned_off() {
        let pool = |c: &Config| c.pipeline_config().unwrap().pool;
        let c = Config::load(None, no_env).unwrap();
        assert!(c.dht.coordinated_admission);
        assert!(pool(&c).coordinated_admission);
        assert_eq!(
            pool(&c).finder_capacity,
            dht::Intensity::Balanced.peer_slots()
        );
        let env =
            |k: &str| (k == "LODESTAR_DHT_COORDINATED_ADMISSION").then(|| "false".to_string());
        assert!(!pool(&Config::load(None, env).unwrap()).coordinated_admission);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[dht]\ncoordinated_admission = false\n").unwrap();
        assert!(!pool(&Config::load(Some(&path), no_env).unwrap()).coordinated_admission);
        assert!(
            Config::load(None, |k: &str| {
                (k == "LODESTAR_DHT_COORDINATED_ADMISSION").then(|| "maybe".to_string())
            })
            .is_err()
        );
    }

    #[test]
    fn the_default_witness_dir_needs_a_home() {
        assert_eq!(default_witness_dir(&no_env), None);
        if !cfg!(windows) {
            let xdg = |k: &str| (k == "XDG_STATE_HOME").then(|| "/state".to_string());
            assert_eq!(
                default_witness_dir(&xdg),
                Some(PathBuf::from("/state/lodestar"))
            );
            let empty = |k: &str| (k == "HOME").then(String::new);
            assert_eq!(default_witness_dir(&empty), None);
        }
    }

    #[test]
    fn the_cluster_port_is_off_until_allowed() {
        let c = Config::load(None, no_env).unwrap();
        assert!(!c.cluster.enabled);
        assert_eq!(c.cluster.listen, SocketAddr::from(([0, 0, 0, 0], 8091)));
        assert_eq!(c.cluster.max_skew_ms, 60_000);
    }

    #[test]
    fn cluster_numbers_out_of_range_are_refused_at_load() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let load = |body: &str| {
            std::fs::write(&path, format!("[cluster]\n{body}\n")).unwrap();
            Config::load(Some(&path), no_env)
        };
        let ok = load("enabled = true\nlisten = \"127.0.0.1:9100\"\nmax_skew_ms = 1000").unwrap();
        assert!(ok.cluster.enabled);
        assert_eq!(ok.cluster.listen.port(), 9100);
        for (body, name) in [
            // `abs()` of this would panic in the server.
            (format!("max_skew_ms = {}", i64::MIN), "max_skew_ms"),
            ("max_skew_ms = -60000".to_string(), "max_skew_ms"),
            ("max_skew_ms = 0".to_string(), "max_skew_ms"),
            ("max_skew_ms = 3600001".to_string(), "max_skew_ms"),
            (
                "handshake_timeout_secs = 0".to_string(),
                "handshake_timeout_secs",
            ),
            (
                "handshake_timeout_secs = 121".to_string(),
                "handshake_timeout_secs",
            ),
            ("max_pending = 0".to_string(), "max_pending"),
            ("max_pending = 4097".to_string(), "max_pending"),
            ("max_pending_per_ip = 0".to_string(), "max_pending_per_ip"),
            (
                "max_pending = 4\nmax_pending_per_ip = 5".to_string(),
                "max_pending_per_ip",
            ),
            ("session_queue_mib = 0".to_string(), "session_queue_mib"),
            ("session_queue_mib = 257".to_string(), "session_queue_mib"),
        ] {
            let e = load(&body).expect_err(&body).0;
            assert!(e.starts_with(&format!("cluster.{name}: ")), "{body}: {e}");
        }
        // Unknown keys and wrong types are refused like every section's.
        assert!(load("enable = true").is_err());
        assert!(load("max_pending = -1").is_err());
        assert!(load("listen = \"nowhere\"").is_err());
    }

    /// X-watch-env: `[watch] folder` and `LODESTAR_WATCH_DIR` set the
    /// watch folder, the variable over the file, each recorded in the
    /// layers the settings registry reads.
    #[test]
    fn the_watch_folder_comes_from_the_file_or_the_environment() {
        let dir = tempfile::tempdir().unwrap();
        let from_file = dir.path().join("from-file");
        let from_env = dir.path().join("from-env");
        let (from_file, from_env) = (
            from_file.to_string_lossy().into_owned(),
            from_env.to_string_lossy().into_owned(),
        );
        let path = dir.path().join("config.toml");
        // A literal TOML string, so a Windows path's `\` stays as it is.
        std::fs::write(&path, format!("[watch]\nfolder = '{from_file}'\n")).unwrap();
        // Off by default, and in neither layer.
        let none = Config::load(None, no_env).unwrap();
        assert_eq!(none.watch, WatchFolder::default());
        assert!(!none.layers.in_file("watch.folder"));
        assert!(!none.layers.in_env("LODESTAR_WATCH_DIR"));
        // The file alone.
        let c = Config::load(Some(&path), no_env).unwrap();
        assert_eq!(c.watch.folder, from_file);
        assert!(c.layers.in_file("watch.folder"));
        assert!(!c.layers.in_env("LODESTAR_WATCH_DIR"));
        // The variable alone, then over the file.
        let env = |k: &str| (k == "LODESTAR_WATCH_DIR").then(|| from_env.clone());
        let c = Config::load(None, env).unwrap();
        assert_eq!(c.watch.folder, from_env);
        assert!(c.layers.in_env("LODESTAR_WATCH_DIR"));
        let c = Config::load(Some(&path), env).unwrap();
        assert_eq!(c.watch.folder, from_env);
        assert!(c.layers.in_file("watch.folder") && c.layers.in_env("LODESTAR_WATCH_DIR"));
        // Unknown keys in the table are refused like every section's.
        std::fs::write(&path, "[watch]\ndir = '/x'\n").unwrap();
        assert!(Config::load(Some(&path), no_env).is_err());
    }

    /// A blank variable, which a container template's empty field passes,
    /// is unset: the file's folder stays and the setting isn't locked.
    #[test]
    fn a_blank_watch_variable_is_unset() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().to_string_lossy().into_owned();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, format!("[watch]\nfolder = '{folder}'\n")).unwrap();
        for blank in ["", "   "] {
            let env = |k: &str| (k == "LODESTAR_WATCH_DIR").then(|| blank.to_string());
            let c = Config::load(Some(&path), env).unwrap();
            assert_eq!(c.watch.folder, folder, "{blank:?}");
            assert!(!c.layers.in_env("LODESTAR_WATCH_DIR"), "{blank:?}");
            let c = Config::load(None, env).unwrap();
            assert_eq!(c.watch.folder, "", "{blank:?}");
        }
    }

    /// A relative folder is refused at start, naming where it came from,
    /// as a saved one is refused on every load. Nothing on the disk is
    /// looked at here: a missing folder (a share not mounted yet) loads,
    /// and the watch reports it (`settings::watch_folder` tests).
    #[test]
    fn a_relative_watch_folder_is_refused_at_start() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        for relative in ["drop", "relative/folder", "./incoming", "../incoming"] {
            let env = |k: &str| (k == "LODESTAR_WATCH_DIR").then(|| relative.to_string());
            let e = Config::load(None, env).expect_err(relative).0;
            assert!(e.starts_with("LODESTAR_WATCH_DIR: "), "{relative}: {e}");
            assert!(e.contains("full path"), "{e}");
            // The variable is named, the value isn't quoted.
            assert!(!e.contains(relative), "{e}");
            std::fs::write(&path, format!("[watch]\nfolder = '{relative}'\n")).unwrap();
            let e = Config::load(Some(&path), no_env).expect_err(relative).0;
            assert!(e.starts_with("watch.folder: "), "{relative}: {e}");
        }
        let missing = dir.path().join("not-there").to_string_lossy().into_owned();
        let env = |k: &str| (k == "LODESTAR_WATCH_DIR").then(|| missing.clone());
        assert_eq!(Config::load(None, env).unwrap().watch.folder, missing);
    }
}

/// TEST ONLY: a debug-only DHT override (`LODESTAR_DHT_TEST`, JSON), for
/// `tests/log_canary.rs` on the real binary, on the pattern of
/// `update::testing`. `allow_private` is read only under
/// `cfg(debug_assertions)`; release builds ignore the variable and keep
/// it off.
mod dht_test {
    #[derive(Debug, Default, serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Overrides {
        #[serde(default)]
        allow_private: bool,
    }

    /// Read only by the debug build; release builds ignore it.
    #[cfg(debug_assertions)]
    const ENV: &str = "LODESTAR_DHT_TEST";

    /// TEST ONLY: whether the DHT may use private and loopback addresses.
    #[cfg(debug_assertions)]
    pub(super) fn allow_private() -> bool {
        parse(std::env::var(ENV).ok().as_deref())
    }

    #[cfg(not(debug_assertions))]
    pub(super) fn allow_private() -> bool {
        false
    }

    /// The override's `allow_private`; off when unset or unreadable.
    #[cfg_attr(not(debug_assertions), allow(dead_code))]
    fn parse(text: Option<&str>) -> bool {
        let Some(text) = text else { return false };
        match serde_json::from_str::<Overrides>(text) {
            Ok(o) => o.allow_private,
            Err(e) => {
                eprintln!("LODESTAR_DHT_TEST: {e}");
                false
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::parse;

        #[test]
        fn the_dht_override_is_off_unless_set_exactly() {
            assert!(!parse(None));
            assert!(!parse(Some("")));
            assert!(!parse(Some("{}")));
            assert!(!parse(Some(r#"{"allow_private":false}"#)));
            assert!(!parse(Some(r#"{"allow_private":true,"other":1}"#)));
            assert!(!parse(Some(r#"{"allow_private":"yes"}"#)));
            assert!(parse(Some(r#"{"allow_private":true}"#)));
        }
    }
}
