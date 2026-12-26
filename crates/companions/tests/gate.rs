//! CMP-G, the companion gate (architecture §18.9 "Companion tests", §18.10,
//! §12; plan `docs/plan/2026-11-06-v06-companions.md` CMP-G; decisions
//! `docs/decisions/2026-11-28-CMP-G.md`).
//!
//! One test per guarantee, each through the crate's public API as serve
//! wires it, and each failing if its guarantee broke:
//!
//! 1. a download that fails its checksum, or a signature that fails, is
//!    refused, and nothing is installed or run;
//! 2. managed companions bind to loopback, and a container's ports stay on
//!    the internal network unless you publish one;
//! 3. a companion's traffic follows its route, and with the VPN route
//!    chosen and down it isn't running (the kill switch);
//! 4. a companion that's missing, or whose route isn't set up, leaves its
//!    dependants waiting ("Needs setup") and is never started;
//! 5. a credential is sealed at rest and never reaches a log line, a
//!    companion's log ring, a journal, a compose file or a `Debug`;
//! 6. a companion left running by an earlier run is killed before anything
//!    starts, and an uninstall leaves nothing of it behind;
//! 7. the install smoke: a test companion from the test-only catalogue
//!    (`tests/data/test-catalogue/`) is installed, checked, run under the
//!    real supervisor and sandbox, and removed;
//! 8. a release build can't load any catalogue but the compiled-in one.
//!
//! **The test companion is this test binary,** packed as the artifact a
//! catalogue pin names (a `.tar.gz` on Linux, a `.zip` on Windows, as
//! Prowlarr ships). Run with `FAKE_MODE` set and filtered to
//! [`fake_companion`], it acts as a companion; on Linux the launcher is this
//! binary too ([`fake_launcher`]). The manager's own [`Run`] is a fake that
//! records the launch, because the manager starts the real program with
//! its real flags (`-nobrowser -data=…`), which a test binary can't take;
//! the tests then start the installed bytes themselves under the real
//! supervisor, sandbox and route gate.
//!
//! No network beyond loopback. Every wait is a condition with a deadline
//! of at least 10 s.

#![cfg(any(target_os = "linux", windows))]

use std::collections::HashMap;
use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use lodestar_companions::adapter::{
    AdapterError, BoxFuture, Credentials, GuardedHttp, ProbeRequest, ProbeResponse, Target,
};
use lodestar_companions::catalogue::{self, Catalogue, Exposure, Need, PortName, Rule, Sha256};
use lodestar_companions::compose::{
    self, Bind, DataFolders, Paths, Publish, Route as ComposeRoute, ServiceInput, TemplateError,
};
use lodestar_companions::config_files::{self, PasswordHash, ReplacedLogin, Username};
use lodestar_companions::configure::prowlarr::{LoginState, LoginUser, Mark};
use lodestar_companions::configure::{InstallReceipt, Socks5Proxy};
use lodestar_companions::credentials::{self, CredentialKey, Field, SealedRow};
use lodestar_companions::fetch::{self, Chunks, FetchError, Opened, Source};
use lodestar_companions::inputs::{NetworkName, Pgid, PortNumber, Puid};
use lodestar_companions::login_ask::{self, LoginAsk};
use lodestar_companions::manager::{
    ApiConfigure, Downloader, Health, Host, InstallToken, Launch, Manager, ManagerError, Parts,
    Prelaunch, Routes, RowError, Rows, Run, Supervised, launch_env, login_changed_key, login_key,
    login_set_key, reads_proxy_env,
};
use lodestar_companions::requires;
use lodestar_companions::supervise::egress::{self, Decision, Follows, GateError, Route};
use lodestar_companions::supervise::{
    Companion, Confinement, EnvName, Launcher, Limits, LogRing, NoHook, Prepare, Sandbox,
    SpawnSpec, State, Status, Supervisor, Timings, pidfile,
};
use lodestar_companions::verify::{self, VerifyError};
use lodestar_companions::{CompanionId, Version};
use lodestar_integrations::secret::{SealedSecret, Secret, SecretStore};
use lodestar_sources::egress::{DownReason, RouteKind, RouteState};
use lodestar_update::testing::TestKey;
use reqwest::Url;
use sha2::Digest;
use tokio::sync::watch;

const DEADLINE: Duration = Duration::from_secs(60);

/// The test companion's version in the test catalogue.
const VERSION: &str = "1.0.0.1";

/// A SOCKS5 proxy on the VPN, as a companion's route names it. Nothing
/// listens there: the gate's companions never send anything.
const PROXY: &str = "10.8.0.1:1080";

/// The test catalogue: the shipped entries for qBittorrent, Prowlarr and
/// gluetun with test image digests, and no pins. The gate pins Prowlarr's
/// build for this platform to the test companion's archive at run time.
const TEST_CATALOGUE: &str = include_str!("data/test-catalogue/catalogue.json");

/// The download slot is per companion and per process: installs take
/// turns.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

// ─── The test companion ─────────────────────────────────────────────────

/// The test companion's modes. Never returns when `FAKE_MODE` is set.
#[test]
fn fake_companion() {
    let Ok(mode) = std::env::var("FAKE_MODE") else {
        return;
    };
    let mut out = std::io::stdout();
    match mode.as_str() {
        // Says which proxy it was launched with and, when `FAKE_CONFIG`
        // names its config file, the API key in it, as a companion that
        // logs its own key would. Then answers HTTP on
        // 127.0.0.1:`FAKE_PORT`.
        "serve" => {
            let proxy = std::env::var("ALL_PROXY").unwrap_or_else(|_| "none".into());
            let _ = writeln!(out, "PROXY {proxy}");
            if let Some(conf) = std::env::var_os("FAKE_CONFIG") {
                let text = std::fs::read_to_string(conf).unwrap_or_default();
                let key = text
                    .split("<ApiKey>")
                    .nth(1)
                    .and_then(|r| r.split("</ApiKey>").next())
                    .unwrap_or("unreadable");
                let _ = writeln!(out, "KEY {key}");
            }
            let _ = out.flush();
            let port: u16 = std::env::var("FAKE_PORT")
                .ok()
                .and_then(|p| p.parse().ok())
                .unwrap_or_else(|| panic!("FAKE_PORT"));
            let listener =
                std::net::TcpListener::bind(("127.0.0.1", port)).unwrap_or_else(|e| panic!("{e}"));
            let _ = writeln!(out, "READY");
            let _ = out.flush();
            for sock in listener.incoming() {
                let Ok(mut sock) = sock else { continue };
                let mut buf = [0u8; 1024];
                let _ = sock.read(&mut buf);
                let _ = sock.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                );
            }
            hang()
        }
        "hang" => {
            let _ = writeln!(out, "READY");
            let _ = out.flush();
            hang()
        }
        // An earlier run's work child: supervises the installed companion
        // `FAKE_EXE`, until it's killed.
        "work" => {
            let data = PathBuf::from(std::env::var_os("FAKE_DATA").unwrap_or_default());
            let exe = PathBuf::from(std::env::var_os("FAKE_EXE").unwrap_or_default());
            let rt = tokio::runtime::Runtime::new().unwrap_or_else(|e| panic!("{e}"));
            rt.block_on(async move {
                let mut sup = Supervisor::new(data.clone(), Arc::new(NoHook), Timings::default())
                    .await
                    .unwrap_or_else(|e| panic!("{e}"));
                let spawn = spec(&data, exe, &[("FAKE_MODE", "hang".into())]);
                sup.add(companion(spawn, Vec::new()))
                    .unwrap_or_else(|e| panic!("{e}"));
                std::future::pending::<()>().await;
            });
            hang()
        }
        _ => std::process::exit(64),
    }
}

/// Lodestar's launcher, on Linux: with the sandbox's plan in its
/// environment, applies it and execs the companion. Otherwise nothing.
#[test]
fn fake_launcher() {
    #[cfg(target_os = "linux")]
    if std::env::var_os(lodestar_companions::supervise::limits_linux::PLAN_ENV).is_some() {
        std::process::exit(lodestar_companions::supervise::limits_linux::run_launcher());
    }
}

fn hang() -> ! {
    loop {
        std::thread::sleep(Duration::from_secs(3600));
    }
}

fn me() -> PathBuf {
    std::env::current_exe().unwrap_or_else(|e| panic!("{e}"))
}

fn args_for(test: &str) -> Vec<OsString> {
    [test, "--exact", "--nocapture", "--test-threads=1", "-q"]
        .map(OsString::from)
        .to_vec()
}

fn prowlarr() -> CompanionId {
    CompanionId::parse("prowlarr").unwrap_or_else(|e| panic!("{e:?}"))
}

fn qbt() -> CompanionId {
    CompanionId::parse("qbittorrent").unwrap_or_else(|e| panic!("{e:?}"))
}

/// The installed companion's spawn, as `Supervised` builds it, but with
/// this binary's test filter for arguments and `allow_privileged` (CI's
/// Windows runners are administrators; `Supervised` refuses that, and
/// `tests/supervise.rs` checks it).
fn spec(data: &Path, exe: PathBuf, env: &[(&str, OsString)]) -> SpawnSpec {
    spec_for(prowlarr(), data, exe, env)
}

fn spec_for(id: CompanionId, data: &Path, exe: PathBuf, env: &[(&str, OsString)]) -> SpawnSpec {
    SpawnSpec {
        id,
        executable: exe,
        args: args_for("fake_companion"),
        env: env
            .iter()
            .map(|(k, v)| {
                (
                    EnvName::parse(k).unwrap_or_else(|e| panic!("{e}")),
                    v.clone(),
                )
            })
            .collect(),
        data_dir: data.to_owned(),
        allow_privileged: true,
    }
}

fn companion(spawn: SpawnSpec, secrets: Vec<Secret>) -> Companion {
    Companion {
        spawn,
        depends_on: Vec::new(),
        probe: None,
        secrets,
        stop: None,
        prepare: None,
    }
}

// ─── The test catalogue and the artifact ───────────────────────────────

/// The test companion's archive: this binary as `Prowlarr/Prowlarr(.exe)`
/// beside a .NET 8 `runtimeconfig.json` (so a SOCKS5 route can be launched
/// on), packed as Prowlarr ships for this platform. Built once.
fn artifact() -> &'static [u8] {
    static A: OnceLock<Vec<u8>> = OnceLock::new();
    A.get_or_init(|| {
        let exe = std::fs::read(me()).unwrap_or_else(|e| panic!("{e}"));
        let config = br#"{"runtimeOptions":{"tfm":"net8.0","includedFrameworks":[{"name":"Microsoft.NETCore.App","version":"8.0.11"}]}}"#;
        pack(&exe, config)
    })
}

#[cfg(target_os = "linux")]
fn pack(exe: &[u8], config: &[u8]) -> Vec<u8> {
    let gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let mut tar = tar::Builder::new(gz);
    for (name, body, mode) in [
        ("Prowlarr/Prowlarr", exe, 0o755),
        ("Prowlarr/Prowlarr.runtimeconfig.json", config, 0o644),
    ] {
        let mut h = tar::Header::new_gnu();
        h.set_size(body.len() as u64);
        h.set_mode(mode);
        h.set_entry_type(tar::EntryType::Regular);
        h.set_cksum();
        tar.append_data(&mut h, name, body)
            .unwrap_or_else(|e| panic!("{e}"));
    }
    tar.into_inner()
        .and_then(|gz| gz.finish())
        .unwrap_or_else(|e| panic!("{e}"))
}

#[cfg(windows)]
fn pack(exe: &[u8], config: &[u8]) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .compression_level(Some(1));
    for (name, body) in [
        ("Prowlarr/Prowlarr.exe", exe),
        ("Prowlarr/Prowlarr.runtimeconfig.json", config),
    ] {
        zip.start_file(name, opts).unwrap_or_else(|e| panic!("{e}"));
        zip.write_all(body).unwrap_or_else(|e| panic!("{e}"));
    }
    zip.finish().unwrap_or_else(|e| panic!("{e}")).into_inner()
}

/// Where the pin says the artifact is, under Prowlarr's release folder.
fn artifact_url() -> String {
    let file = if cfg!(windows) {
        "windows-core-x64.zip"
    } else if cfg!(target_arch = "aarch64") {
        "linux-core-arm64.tar.gz"
    } else {
        "linux-core-x64.tar.gz"
    };
    format!(
        "https://github.com/Prowlarr/Prowlarr/releases/download/v{VERSION}/Prowlarr.master.{VERSION}.{file}"
    )
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn sha_of(b: &[u8]) -> Sha256 {
    Sha256::parse_hex(&hex(&sha2::Sha256::digest(b))).unwrap_or_else(|e| panic!("{e:?}"))
}

/// The test catalogue's text, as JSON.
fn template() -> serde_json::Value {
    serde_json::from_str(TEST_CATALOGUE).unwrap_or_else(|e| panic!("{e}"))
}

/// The test catalogue with Prowlarr's build for this platform pinned to
/// [`artifact`].
fn test_catalogue() -> &'static Catalogue {
    static C: OnceLock<&'static Catalogue> = OnceLock::new();
    C.get_or_init(|| {
        let c = Catalogue::from_json(&test_text()).unwrap_or_else(|e| panic!("{e:?}"));
        &*Box::leak(Box::new(c))
    })
}

fn platform_name(p: catalogue::Platform) -> &'static str {
    match p {
        catalogue::Platform::Linux => "linux",
        _ => "windows",
    }
}

fn token() -> InstallToken {
    InstallToken {
        id: prowlarr(),
        version: Version::parse(VERSION).unwrap_or_else(|e| panic!("{e:?}")),
        sha256: sha_of(artifact()),
        // These tests aren't about the sandbox level, which is this
        // computer's: the ones that are set it (`set_sandbox`).
        accept_unsandboxed: true,
    }
}

// ─── The manager's world ────────────────────────────────────────────────

/// Serves `body` at the artifact's URL, in 1 MiB chunks; nothing else.
struct Net {
    body: Arc<Vec<u8>>,
    asked: AtomicUsize,
}

impl Net {
    fn serving(body: Vec<u8>) -> Arc<Net> {
        Arc::new(Net {
            body: Arc::new(body),
            asked: AtomicUsize::new(0),
        })
    }
}

struct Body(Arc<Vec<u8>>, usize);

impl Chunks for Body {
    fn next(&mut self) -> BoxFuture<'_, Result<Option<Vec<u8>>, FetchError>> {
        let end = (self.1 + (1 << 20)).min(self.0.len());
        let chunk = (self.1 < end).then(|| self.0[self.1..end].to_vec());
        self.1 = end;
        Box::pin(async move { Ok(chunk) })
    }
}

impl Source for Net {
    fn open<'a>(&'a self, u: &'a Url) -> BoxFuture<'a, Result<Opened, FetchError>> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        let found = u.as_str() == artifact_url();
        let body = self.body.clone();
        Box::pin(async move {
            Ok(Opened {
                status: if found { 200 } else { 404 },
                location: None,
                body: Box::new(Body(if found { body } else { Arc::default() }, 0)),
            })
        })
    }
}

/// Credential rows in `settings`.
#[derive(Default)]
struct Memory(
    Mutex<HashMap<String, SealedSecret>>,
    Mutex<HashMap<String, String>>,
    /// How many of the next plain writes fail.
    Mutex<usize>,
    /// How many plain writes there were.
    AtomicUsize,
);

impl Rows for Memory {
    fn put(&self, row: &SealedRow) -> Result<(), RowError> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(row.key.clone(), row.value.clone());
        Ok(())
    }
    fn get(&self, key: &str) -> Result<Option<SealedSecret>, RowError> {
        Ok(self
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(key)
            .cloned())
    }
    fn note(&self, key: &str, value: Option<&str>) -> Result<(), RowError> {
        self.3.fetch_add(1, Ordering::SeqCst);
        let mut failing = self.2.lock().unwrap();
        if let Some(left) = failing.checked_sub(1) {
            *failing = left;
            return Err(RowError);
        }
        let mut notes = self.1.lock().unwrap();
        match value {
            Some(v) => notes.insert(key.to_owned(), v.to_owned()),
            None => {
                self.0.lock().unwrap().remove(key);
                notes.remove(key)
            }
        };
        Ok(())
    }
    fn noted(&self, key: &str) -> Result<Option<String>, RowError> {
        match self.1.lock().unwrap().get(key) {
            Some(v) if v == "unreadable" => Err(RowError),
            v => Ok(v.cloned()),
        }
    }
    fn forget(&self, id: &CompanionId) -> Result<(), RowError> {
        let prefix = format!("companions.{id}.secret.");
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|k, _| !k.starts_with(&prefix));
        Ok(())
    }
}

impl Memory {
    /// Drops one credential, as restoring an older backup may.
    fn drop_one(&self, id: &CompanionId, field: Field) {
        let key = CredentialKey::new(id.clone(), field).row_key();
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&key);
    }

    fn rows(&self) -> Vec<(String, SealedSecret)> {
        let mut r: Vec<_> = self
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        r.sort_by(|a, b| a.0.cmp(&b.0));
        r
    }
}

/// What the manager launched, kept for the test to run itself.
struct Launched {
    executable: PathBuf,
    install: PathBuf,
    args: Vec<OsString>,
    target: Target,
    secrets: Vec<Secret>,
    prepare: Option<Prepare>,
}

/// The manager's `Run`: records the launch and stands in for the program
/// (see the module docs). `refuse` makes every start fail with that code,
/// as `Supervised` refuses a companion with no route.
#[derive(Default)]
struct Recorder {
    launched: Mutex<Option<Launched>>,
    starts: AtomicUsize,
    refuse: Mutex<Option<&'static str>>,
    /// What the check after a configuration says of its listener.
    listener: Mutex<Option<&'static str>>,
    /// That check never answers.
    recheck_hangs: AtomicBool,
    /// Its next health check fails.
    unwell: AtomicBool,
    /// Every health check fails.
    ill: AtomicBool,
    /// None ever answers.
    ill_hangs: AtomicBool,
    /// The first check this long after the first one fails, as its process
    /// is replaced meanwhile, and the new one is well.
    replaced_after: Mutex<Option<(Duration, Option<Instant>)>>,
    status: Mutex<Option<watch::Sender<Status>>>,
    /// What its state becomes at each next look, last first.
    looks: Mutex<Vec<State>>,
}

impl Recorder {
    fn launched(&self) -> Launched {
        self.launched
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            .unwrap_or_else(|| panic!("nothing was launched"))
    }
}

impl Run for Recorder {
    fn start(&self, l: Launch) -> BoxFuture<'_, Result<(), &'static str>> {
        if let Some(code) = *self.refuse.lock().unwrap_or_else(|e| e.into_inner()) {
            return Box::pin(async move { Err(code) });
        }
        self.starts.fetch_add(1, Ordering::SeqCst);
        let up = Status {
            state: State::Running,
            restarts: 0,
            last_exit: None,
            ended: None,
            not_started: None,
            run: 0,
            up: true,
            pid: None,
        };
        *self.status.lock().unwrap_or_else(|e| e.into_inner()) = Some(watch::channel(up).0);
        *self.launched.lock().unwrap_or_else(|e| e.into_inner()) = Some(Launched {
            executable: l.executable,
            install: l.install,
            args: l.args,
            target: l.target,
            secrets: l.secrets,
            prepare: l.prepare,
        });
        Box::pin(async { Ok(()) })
    }
    fn healthy<'a>(&'a self, _: &'a CompanionId, _: &'a Target) -> BoxFuture<'a, bool> {
        let mut unwell = self.unwell.swap(false, Ordering::SeqCst);
        let mut replaced = self.replaced_after.lock().unwrap();
        if let Some((after, first)) = &mut *replaced
            && first.get_or_insert_with(Instant::now).elapsed() >= *after
        {
            *replaced = None;
            unwell = true;
            self.ill.store(false, Ordering::SeqCst);
            if let Some(status) = &*self.status.lock().unwrap() {
                status.send_modify(|s| s.run += 1);
            }
        }
        let healthy = !unwell && !self.ill.load(Ordering::SeqCst);
        let unanswered = self.ill_hangs.load(Ordering::SeqCst);
        Box::pin(async move {
            if unanswered {
                std::future::pending::<()>().await;
            }
            healthy
        })
    }
    fn stop<'a>(&'a self, _: &'a CompanionId) -> BoxFuture<'a, ()> {
        self.status.lock().unwrap_or_else(|e| e.into_inner()).take();
        Box::pin(async {})
    }
    fn status(&self, _: &CompanionId) -> Option<watch::Receiver<Status>> {
        let status = self.status.lock().unwrap_or_else(|e| e.into_inner());
        let status = status.as_ref()?;
        if let Some(next) = self.looks.lock().unwrap().pop() {
            status.send_modify(|s| s.state = next);
        }
        Some(status.subscribe())
    }
    /// The run its start's check found ready, whatever runs since.
    fn ready_run(&self, id: &CompanionId) -> Option<u64> {
        self.status(id).map(|_| 0)
    }
    fn recheck<'a>(&'a self, _: &'a CompanionId, _: &'a Target) -> BoxFuture<'a, bool> {
        let ours = self.listener.lock().unwrap().is_none();
        let unanswered = self.recheck_hangs.load(Ordering::SeqCst);
        Box::pin(async move {
            if unanswered {
                std::future::pending::<()>().await;
            }
            ours
        })
    }
    fn refusal(&self, _: &CompanionId) -> Option<&'static str> {
        *self.listener.lock().unwrap()
    }
    fn outcome(&self, _: &CompanionId) -> Option<lodestar_companions::manager::Outcome> {
        None
    }
    fn keep_log(&self, _: &CompanionId) {}
}

/// CMP-8b's configuration, which needs the companion's own API: accepted.
#[derive(Default)]
struct Api {
    configured: AtomicBool,
    /// Its web login, where a test gives it one: who it belongs to, whether
    /// everyone is asked, and the password it took.
    login: std::sync::Mutex<Option<(LoginState, Option<String>)>>,
    /// What the next `set_login`s answer, first to last; past
    /// them, it takes what it's given.
    answers: std::sync::Mutex<Vec<AdapterError>>,
    /// How often it was given settings.
    sent: AtomicUsize,
    /// Its settings say nothing of its password.
    no_mark: AtomicBool,
    /// How often `login` was asked.
    asked: AtomicUsize,
    /// `login` answers this once its run is no longer up.
    down: std::sync::Mutex<Option<Arc<Recorder>>>,
    /// `login` is refused as its process has just been replaced.
    replaced: std::sync::Mutex<Option<Arc<Recorder>>>,
    /// Past `busy`, `login` says it was asked, then waits here to be let go.
    held: std::sync::Mutex<Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>>,
    /// What `login` answers first, first to last.
    busy: std::sync::Mutex<Vec<AdapterError>>,
    /// Its page says it asked for no login.
    not_asked: AtomicBool,
}

impl ApiConfigure for Api {
    fn configure<'a>(
        &'a self,
        _: &'a CompanionId,
        _: &'a Target,
        _: InstallReceipt,
        _: &'a dyn Credentials,
    ) -> BoxFuture<'a, Result<(), AdapterError>> {
        // As Prowlarr's validator: no settings while a login is asked that
        // nobody has.
        let nobody =
            matches!(&*self.login.lock().unwrap(), Some((s, _)) if s.user == LoginUser::Nobody);
        self.configured.store(!nobody, Ordering::SeqCst);
        Box::pin(async move {
            match nobody {
                true => Err(AdapterError::Refused("host_settings_refused")),
                false => Ok(()),
            }
        })
    }
    fn login<'a>(
        &'a self,
        _: &'a CompanionId,
        _: &'a Target,
        _: InstallReceipt,
        credentials: &'a dyn Credentials,
    ) -> BoxFuture<'a, Result<Option<LoginState>, AdapterError>> {
        assert!(credentials.get("api_key").unwrap().is_some());
        self.asked.fetch_add(1, Ordering::SeqCst);
        if let Some(run) = self.down.lock().unwrap().take() {
            let status = run.status.lock().unwrap();
            let delay = Duration::from_millis(1);
            let down = State::BackingOff { delay };
            (status.as_ref().unwrap()).send_modify(|s| s.state = down);
            return Box::pin(async { Err(AdapterError::Unauthorized) });
        }
        if let Some(run) = self.replaced.lock().unwrap().take() {
            let status = run.status.lock().unwrap();
            (status.as_ref().unwrap()).send_modify(|s| s.run += 1);
            return Box::pin(async { Err(AdapterError::Unauthorized) });
        }
        let mut busy = self.busy.lock().unwrap();
        if !busy.is_empty() {
            let e = busy.remove(0);
            return Box::pin(async move { Err(e) });
        }
        if let Some((asked, go_on)) = self.held.lock().unwrap().take() {
            return Box::pin(async move {
                asked.notify_one();
                go_on.notified().await;
                Err(AdapterError::Timeout)
            });
        }
        let state = self.login.lock().unwrap().as_ref().map(|(s, took)| {
            let mark = took.as_ref().map(|p| Mark(sha2::Sha256::digest(p).into()));
            LoginState {
                mark: mark.filter(|_| !self.no_mark.load(Ordering::SeqCst)),
                ..*s
            }
        });
        Box::pin(async move { Ok(state) })
    }
    fn set_login<'a>(
        &'a self,
        _: &'a CompanionId,
        _: &'a Target,
        _: InstallReceipt,
        _: &'a dyn Credentials,
        ask: LoginAsk,
        password: Option<&'a Secret>,
    ) -> BoxFuture<'a, Result<(), AdapterError>> {
        self.sent.fetch_add(1, Ordering::SeqCst);
        let mut answers = self.answers.lock().unwrap();
        if !answers.is_empty() {
            let e = answers.remove(0);
            return Box::pin(async move { Err(e) });
        }
        let mut l = self.login.lock().unwrap();
        let (state, took) = l.as_mut().unwrap();
        state.loopback = true;
        state.hosts = true;
        state.open = match ask {
            LoginAsk::Always => None,
            LoginAsk::NotLocal => Some(ReplacedLogin::Local),
        };
        if let Some(p) = password {
            state.user = LoginUser::Lodestar;
            *took = Some(p.expose().to_owned());
        }
        Box::pin(async { Ok(()) })
    }
    fn asks_for_login<'a>(
        &'a self,
        _: &'a CompanionId,
        _: &'a Target,
    ) -> BoxFuture<'a, Result<bool, AdapterError>> {
        let asked = (self.login.lock().unwrap().as_ref().unwrap().0.open).is_none()
            && !self.not_asked.load(Ordering::SeqCst);
        Box::pin(async move { Ok(asked) })
    }
    fn hands_over(&self, _: &CompanionId) -> bool {
        false
    }
}

struct World {
    /// Kept alive for `root`.
    _dir: tempfile::TempDir,
    /// The data folder as the OS names it: the manager canonicalises its
    /// own, and on Windows that is the `\\?\` form with 8.3 names
    /// (`RUNNER~1`) expanded, not the temporary folder's spelling.
    root: PathBuf,
    secrets: Arc<SecretStore>,
    rows: Arc<Memory>,
    run: Arc<Recorder>,
    api: Arc<Api>,
}

impl World {
    fn new() -> World {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let root = std::fs::canonicalize(dir.path()).unwrap_or_else(|e| panic!("{e}"));
        World {
            _dir: dir,
            root,
            secrets: Arc::new(SecretStore::from_key(&[7u8; 32])),
            rows: Arc::default(),
            run: Arc::default(),
            api: Arc::default(),
        }
    }

    fn data(&self) -> &Path {
        &self.root
    }

    fn manager(&self, net: Arc<Net>) -> Manager {
        self.open_with(net, Host::this(false))
            .unwrap_or_else(|e| panic!("{e:?}"))
    }

    fn open(&self, host: Host) -> Result<Manager, ManagerError> {
        self.open_with(Net::serving(artifact().to_vec()), host)
    }

    fn open_with(&self, net: Arc<Net>, host: Host) -> Result<Manager, ManagerError> {
        Manager::open(Parts {
            data: self.data().to_path_buf(),
            host,
            catalogue: test_catalogue(),
            downloader: Downloader::any(net),
            secrets: self.secrets.clone(),
            rows: self.rows.clone(),
            run: self.run.clone(),
            api: self.api.clone(),
        })
    }

    /// `<data>/companions/prowlarr`.
    fn folder(&self) -> PathBuf {
        self.data().join("companions").join("prowlarr")
    }

    /// The API key the install generated, opened from its row.
    fn api_key(&self) -> Secret {
        let key = CredentialKey::new(prowlarr(), Field::ApiKey);
        let sealed = self
            .rows
            .get(&key.row_key())
            .ok()
            .flatten()
            .unwrap_or_else(|| panic!("no API key row"));
        credentials::open(&self.secrets, &key, &sealed).unwrap_or_else(|e| panic!("{e:?}"))
    }

    /// Installs the test companion, as you'd confirm it.
    async fn install(&self) -> (Manager, Launched) {
        let m = self.manager(Net::serving(artifact().to_vec()));
        let got = m.install(&token()).await;
        assert_eq!(
            got.as_ref().map(Version::as_str),
            Ok(VERSION),
            "the install failed"
        );
        (m, self.run.launched())
    }
}

/// Every file and folder under `dir`, relative, sorted.
fn tree(dir: &Path) -> Vec<String> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<String>) {
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let p = e.path();
            out.push(
                p.strip_prefix(root)
                    .unwrap_or(&p)
                    .to_string_lossy()
                    .replace('\\', "/"),
            );
            if p.is_dir() {
                walk(root, &p, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out);
    out.sort();
    out
}

// ─── Running the installed program ──────────────────────────────────────

/// The real sandbox: on Linux the launcher is this binary.
fn sandbox() -> Sandbox {
    Sandbox::new(
        Limits::default(),
        Launcher {
            exe: me(),
            args: args_for("fake_launcher"),
        },
    )
    .unwrap_or_else(|e| panic!("{e}"))
}

fn free_port() -> u16 {
    std::net::TcpListener::bind(("127.0.0.1", 0))
        .and_then(|l| l.local_addr())
        .map(|a| a.port())
        .unwrap_or_else(|e| panic!("{e}"))
}

/// Whether something answers HTTP on 127.0.0.1:`port`.
fn answers(port: u16) -> bool {
    let Ok(mut s) = std::net::TcpStream::connect_timeout(
        &([127, 0, 0, 1], port).into(),
        Duration::from_secs(2),
    ) else {
        return false;
    };
    let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
    if s.write_all(b"GET /ping HTTP/1.1\r\nHost: x\r\n\r\n")
        .is_err()
    {
        return false;
    }
    let mut buf = [0u8; 64];
    matches!(s.read(&mut buf), Ok(n) if buf[..n].starts_with(b"HTTP/1.1 200"))
}

/// Waits for `f`, polled against [`DEADLINE`].
async fn until(what: &str, mut f: impl FnMut() -> bool) {
    let end = Instant::now() + DEADLINE;
    while !f() {
        assert!(Instant::now() < end, "waited {DEADLINE:?} for {what}");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

async fn wait_state(rx: &mut watch::Receiver<Status>, want: State) {
    let ok = matches!(
        tokio::time::timeout(DEADLINE, rx.wait_for(|s| s.state == want)).await,
        Ok(Ok(_))
    );
    assert!(ok, "waited for {want:?}; last saw {:?}", *rx.borrow());
}

async fn line(ring: &LogRing, prefix: &str) -> String {
    let mut found = None;
    until(&format!("a {prefix:?} line"), || {
        found = ring.lines().into_iter().find(|l| l.starts_with(prefix));
        found.is_some()
    })
    .await;
    found.unwrap_or_default()
}

/// The pid its record names, once the supervisor has written it.
fn recorded_pid(data: &Path) -> Option<u32> {
    let rec = std::fs::read(pidfile::run_dir(data).join("prowlarr.json")).ok()?;
    let rec: pidfile::Record = serde_json::from_slice(&rec).ok()?;
    Some(rec.pid)
}

/// Starts the installed program `l` under the real supervisor, sandbox
/// and route gate, on `route`, launched with what `launch_env` gives that
/// route (as `Supervised::start` does), answering on `port`.
async fn run_installed(
    data: &Path,
    l: &Launched,
    route: Route,
    proxy: Option<Socks5Proxy>,
    port: u16,
    extra: &[(&str, OsString)],
) -> (Supervisor, Sandbox, Result<egress::Gated, GateError>) {
    let sb = sandbox();
    // The tests read the companion's lines back whole, paths and URLs
    // included.
    let mut sup = Supervisor::new(data.to_owned(), sb.hook(), Timings::default())
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .with_shows(Arc::new(|| true));
    let pre = Prelaunch {
        route: route.clone(),
        proxy,
        interface: None,
        downloads: None,
    };
    let mut env: Vec<(String, OsString)> = launch_env(&pre)
        .unwrap_or_else(|| panic!("the route has no launch form"))
        .into_iter()
        .map(|(k, v)| (k.as_str().to_owned(), v))
        .collect();
    env.push(("FAKE_MODE".into(), "serve".into()));
    env.push(("FAKE_PORT".into(), port.to_string().into()));
    env.extend(extra.iter().map(|(k, v)| ((*k).to_owned(), v.clone())));
    let env: Vec<(&str, OsString)> = env.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
    let (spawn, _) = sb
        .prepare(
            spec(data, l.executable.clone(), &env),
            &Confinement {
                install: l.install.clone(),
                downloads: None,
            },
        )
        .unwrap_or_else(|e| panic!("{e}"));
    let c = companion(spawn, l.secrets.clone());
    let gated = egress::add(&mut sup, c, Follows::of(&prowlarr()), route);
    (sup, sb, gated)
}

/// This binary, copied to `to`. On Linux another process writes it: a child
/// another test starts meanwhile inherits this one's open files until its own
/// `exec`, and Linux refuses to run a file somebody has open for writing.
fn copy_program(to: &Path) {
    if cfg!(target_os = "linux") {
        let done = std::process::Command::new("cp").arg(me()).arg(to).status();
        assert!(done.is_ok_and(|s| s.success()), "cp to {}", to.display());
    } else {
        std::fs::copy(me(), to).unwrap_or_else(|e| panic!("{e}"));
    }
}

/// A second companion (qBittorrent's slot) on the direct route, from its
/// own install folder, answering on `port`: the control the kill-switch
/// test waits on.
fn control(data: &Path, sb: &Sandbox, sup: &mut Supervisor, port: u16) -> egress::Gated {
    let install = data.join("companions").join("qbittorrent").join("1.0.0");
    std::fs::create_dir_all(&install).unwrap_or_else(|e| panic!("{e}"));
    let exe = install.join(me().file_name().unwrap_or_default());
    copy_program(&exe);
    let env = [
        ("FAKE_MODE", OsString::from("serve")),
        ("FAKE_PORT", port.to_string().into()),
    ];
    let (spawn, _) = sb
        .prepare(
            spec_for(qbt(), data, exe, &env),
            &Confinement {
                install,
                downloads: None,
            },
        )
        .unwrap_or_else(|e| panic!("{e}"));
    let (_tx, r) = route(RouteKind::Direct, RouteState::Up);
    egress::add(sup, companion(spawn, Vec::new()), Follows::of(&qbt()), r)
        .unwrap_or_else(|e| panic!("{e}"))
}

fn route(kind: RouteKind, state: RouteState) -> (watch::Sender<RouteState>, Route) {
    let (tx, rx) = watch::channel(state);
    (tx, Route { kind, state: rx })
}

fn proxy() -> Socks5Proxy {
    Socks5Proxy::new(PROXY.parse().unwrap_or_else(|e| panic!("{e}")))
        .unwrap_or_else(|e| panic!("{e:?}"))
}

// ─── Captured log events ────────────────────────────────────────────────

/// Every log event this process emits, rendered with every kind shown.
struct Capture(Mutex<Vec<String>>);

impl lodestar_log::Sink for Capture {
    fn record(&self, r: &lodestar_log::Record<'_>) {
        let line = format!(
            "{} {}",
            r.event.id,
            r.text(lodestar_log::Mask(u32::MAX), None)
        );
        self.0.lock().unwrap_or_else(|e| e.into_inner()).push(line);
    }
}

fn captured() -> &'static Capture {
    static C: OnceLock<&'static Capture> = OnceLock::new();
    C.get_or_init(|| {
        let c: &'static Capture = Box::leak(Box::new(Capture(Mutex::new(Vec::new()))));
        lodestar_log::set_sink(c).unwrap_or_else(|e| panic!("{e}"));
        // Every event of this crate on, whatever its default.
        for e in lodestar_companions::log_events::CATALOGUE.events {
            e.set_on(true);
        }
        c
    })
}

// ─── 1. Checksum and signature refusal ──────────────────────────────────

/// A download whose bytes aren't the pin's (one byte changed, cut short,
/// one byte more) is refused at the fetch: nothing is extracted, no
/// credential is made, no file is left, nothing is started, and the
/// snapshot dependants read stays empty. A confirmation naming other
/// bytes is refused before anything is downloaded.
#[tokio::test(flavor = "multi_thread")]
async fn a_download_that_fails_its_checksum_is_refused_and_nothing_runs() {
    let _g = SERIAL.lock().await;
    let good = artifact().to_vec();
    let mut flipped = good.clone();
    let mid = flipped.len() / 2;
    flipped[mid] ^= 0x01;
    let mut longer = good.clone();
    longer.push(0);
    for (what, body) in [
        ("one byte changed", flipped),
        ("cut short", good[..good.len() - 1].to_vec()),
        ("one byte more", longer),
    ] {
        let w = World::new();
        let m = w.manager(Net::serving(body));
        let got = m.install(&token()).await;
        assert!(
            matches!(
                got,
                Err(ManagerError::Step { code, .. })
                    if code == FetchError::Mismatch.code() || code == FetchError::TooLarge.code()
            ),
            "{what}: {got:?}"
        );
        assert_eq!(w.run.starts.load(Ordering::SeqCst), 0, "{what}: it ran");
        assert!(w.rows.rows().is_empty(), "{what}: a credential was made");
        assert!(
            !w.folder().join(VERSION).exists(),
            "{what}: something was installed"
        );
        assert!(
            tree(&fetch::folder(w.data())).is_empty(),
            "{what}: the download was left behind"
        );
        assert!(m.snapshot().borrow().companions.is_empty(), "{what}");
    }
    // Bytes other than the ones you were shown.
    let w = World::new();
    let net = Net::serving(artifact().to_vec());
    let m = w.manager(net.clone());
    let mut wrong = token();
    wrong.sha256 = sha_of(b"other bytes");
    assert!(m.install(&wrong).await.is_err());
    assert_eq!(
        net.asked.load(Ordering::SeqCst),
        0,
        "downloaded unconfirmed"
    );
    assert_eq!(w.run.starts.load(Ordering::SeqCst), 0);
}

/// Upstream signatures (owner cq2). The pin is the run-time gate for every
/// artifact; upstream OpenPGP signatures are checked when a pin is made,
/// and the catalogue records that as `verified_at_pin` with the key's
/// fingerprint. A catalogue can't claim a signature kind this build
/// doesn't check, or a check without its key, and an entry that breaks a
/// rule is refused whole. `verify::minisign`, the library check for an
/// upstream that ever publishes minisign signatures, is not on the install
/// path yet (no catalogue field can name a key, CMP-1's decisions); it is
/// checked here so the day it is wired, it refuses another key's or
/// another file's signature.
#[tokio::test]
async fn a_signature_that_fails_is_refused() {
    let _g = SERIAL.lock().await;
    let data = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
    let cat = test_catalogue();
    let entry = cat.get("prowlarr").unwrap_or_else(|| panic!("no entry"));
    let (platform, arch) = Host::this(false)
        .platform
        .unwrap_or_else(|| panic!("platform"));
    let pin = entry
        .artifact(platform, arch)
        .and_then(|a| a.pin().ok())
        .unwrap_or_else(|| panic!("not pinned"));
    let net = Net::serving(artifact().to_vec());
    let mut file = fetch::fetch_from(&*net, data.path(), entry, pin, &mut |_| {})
        .await
        .unwrap_or_else(|e| panic!("{e:?}"));
    let key = TestKey::new(1);
    assert_eq!(
        verify::minisign(&mut file, &key.public(), &key.sign(artifact())),
        Ok(())
    );
    let mut other = artifact()[..4096].to_vec();
    other[0] ^= 1;
    assert_eq!(
        verify::minisign(&mut file, &key.public(), &key.sign(&other)),
        Err(VerifyError::BadSignature)
    );
    assert_eq!(
        verify::minisign(&mut file, &TestKey::new(2).public(), &key.sign(artifact())),
        Err(VerifyError::WrongKey)
    );
    assert_eq!(
        verify::minisign(&mut file, &key.public(), "not a signature"),
        Err(VerifyError::SignatureFile)
    );
    file.discard().unwrap_or_else(|e| panic!("{e}"));

    // Entries that break a rule are refused, and with them the catalogue,
    // each by the rule it breaks.
    let edit = |f: &dyn Fn(&mut serde_json::Value)| {
        let mut v = serde_json::from_str::<serde_json::Value>(&test_text()).unwrap_or_default();
        for e in v["entries"].as_array_mut().into_iter().flatten() {
            if e["id"] == "prowlarr" {
                f(e);
            }
        }
        Catalogue::from_json(&v.to_string())
            .map(|_| ())
            .map_err(|e| e.rule())
    };
    fn pinned(e: &mut serde_json::Value) -> &mut serde_json::Value {
        let arts = e["native"]["artifacts"]
            .as_array_mut()
            .unwrap_or_else(|| panic!("arts"));
        arts.iter_mut()
            .find(|a| !a["pin"].is_null())
            .map(|a| &mut a["pin"])
            .unwrap_or_else(|| panic!("no pin"))
    }
    let sig = |v: serde_json::Value| edit(&move |e| pinned(e)["upstream_sig"] = v.clone());
    let fp = "0123456789ABCDEF0123456789ABCDEF01234567";
    assert_eq!(edit(&|_| {}), Ok(()), "the unedited catalogue must load");
    for (what, v, rule) in [
        (
            "a kind the build doesn't check",
            serde_json::json!({"kind": "minisign"}),
            Rule::Syntax,
        ),
        (
            "an unknown field",
            serde_json::json!({"kind": "none", "extra": 1}),
            Rule::Syntax,
        ),
        (
            "checked at pin, no key",
            serde_json::json!({"kind": "verified_at_pin"}),
            Rule::Fingerprint,
        ),
        (
            "checked at pin, a bad key",
            serde_json::json!({"kind": "verified_at_pin", "fingerprint": "xyz"}),
            Rule::Fingerprint,
        ),
        (
            "unsigned, with a key",
            serde_json::json!({"kind": "none", "fingerprint": fp}),
            Rule::Fingerprint,
        ),
    ] {
        assert_eq!(sig(v), Err(rule), "{what}");
    }
    assert_eq!(
        sig(serde_json::json!({"kind": "verified_at_pin", "fingerprint": fp})),
        Ok(()),
        "a pin checked against a pinned key"
    );
    assert_eq!(
        edit(&|e| pinned(e)["sha256"] = serde_json::json!("00")),
        Err(Rule::Sha256),
        "a malformed hash"
    );
    let off_host = edit(&|e| {
        pinned(e)["url"] = serde_json::json!(artifact_url().replace("github.com", "evil.example"))
    });
    assert!(
        matches!(off_host, Err(Rule::Host | Rule::HostNotAllowed | Rule::Url)),
        "a URL off the entry's hosts: {off_host:?}"
    );
    assert_eq!(
        edit(&|e| e["hosts"] = serde_json::json!(["github.com", "evil.example"])),
        Err(Rule::HostNotAllowed),
        "a host off the download list"
    );
}

/// The pinned test catalogue's text.
fn test_text() -> String {
    let mut v = template();
    let a = artifact();
    let (platform, arch) = Host::this(false)
        .platform
        .unwrap_or_else(|| panic!("platform"));
    let arch = if matches!(arch, catalogue::Arch::Aarch64) {
        "aarch64"
    } else {
        "x86_64"
    };
    for e in v["entries"].as_array_mut().into_iter().flatten() {
        if e["id"] != "prowlarr" {
            continue;
        }
        for art in e["native"]["artifacts"]
            .as_array_mut()
            .into_iter()
            .flatten()
        {
            if art["platform"] == platform_name(platform) && art["arch"] == arch {
                art["pin"] = serde_json::json!({
                    "version": VERSION, "url": artifact_url(), "size": a.len(),
                    "sha256": hex(&sha2::Sha256::digest(a)), "upstream_sig": {"kind": "none"},
                });
            }
        }
    }
    v.to_string()
}

/// The stored password of the login Lodestar made.
fn stored(w: &World) -> Option<String> {
    let key = CredentialKey::new(prowlarr(), Field::WebUiPassword);
    let sealed = w.rows.get(&key.row_key()).ok().flatten()?;
    let open = credentials::open(&w.secrets, &key, &sealed).unwrap();
    Some(open.expose().to_owned())
}

/// The password the companion took last.
fn took(w: &World) -> Option<String> {
    w.api.login.lock().unwrap().clone().unwrap().1
}

fn state(user: LoginUser, asked: bool) -> Option<(LoginState, Option<String>)> {
    let open = (!asked).then_some(ReplacedLogin::None);
    let mark = None;
    let loopback = true;
    Some((
        LoginState {
            user,
            open,
            loopback,
            hosts: true,
            mark,
        },
        None,
    ))
}

/// Every run finds the login asked of everyone, a run the supervisor began
/// itself included, and Lodestar's login takes the password that's stored,
/// or a new one when none is.
#[tokio::test(flavor = "multi_thread")]
async fn every_run_finds_the_login_asked() {
    let _g = SERIAL.lock().await;
    let w = World::new();
    *w.api.login.lock().unwrap() = state(LoginUser::Nobody, true);
    let (_m, l) = w.install().await;

    // The settings file, ahead of each start of the process.
    let prepare = l.prepare.expect("run ahead of every start");
    let file = tree(w.data())
        .into_iter()
        .find(|p| p.ends_with("config.xml"))
        .map(|p| w.data().join(p))
        .expect("its settings");
    let was = std::fs::read_to_string(&file).unwrap();
    let changed = login_changed_key(&prowlarr());
    assert_eq!(
        w.rows.noted(&changed).unwrap(),
        None,
        "nothing replaced yet"
    );
    assert!(prepare());
    assert_eq!(w.rows.noted(&changed).unwrap(), None);
    for (from, to, note) in [
        (">Forms<", ">None<", "none "),
        (">Forms<", ">External<", "external "),
        (">Enabled<", ">DisabledForLocalAddresses<", "local "),
    ] {
        let edited = was.replace(from, to);
        assert_ne!(edited, was);
        std::fs::write(&file, edited).unwrap();
        assert!(prepare());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), was);
        let noted = w.rows.noted(&changed).unwrap().unwrap();
        assert!(noted.starts_with(note), "{noted}");
    }
    let login = login_key(&prowlarr());
    assert_eq!(w.rows.noted(&login).unwrap().as_deref(), Some("lodestar"));

    // And its login, once the new run is up.
    let first = stored(&w).unwrap();
    for (run, gone) in [(1, false), (2, true)] {
        *w.api.login.lock().unwrap() = state(LoginUser::Lodestar, false);
        if gone {
            w.rows.drop_one(&prowlarr(), Field::WebUiPassword);
        }
        w.api.configured.store(false, Ordering::SeqCst);
        {
            let status = w.run.status.lock().unwrap();
            status.as_ref().unwrap().send_modify(|s| s.run = run);
        }
        tokio::time::timeout(Duration::from_secs(20), async {
            // Configured last, once its page has been asked.
            while took(&w).is_none() || !w.api.configured.load(Ordering::SeqCst) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the new run's login was never settled");
        assert!(
            w.api
                .login
                .lock()
                .unwrap()
                .clone()
                .unwrap()
                .0
                .open
                .is_none()
        );
        assert_eq!(took(&w), stored(&w));
        assert_eq!(stored(&w).as_ref() == Some(&first), !gone);
    }

    // With no API key to write into the file, nothing is started.
    w.rows.drop_one(&prowlarr(), Field::ApiKey);
    assert!(!prepare());
}

/// A start with nothing to change sends Prowlarr nothing, and still looks at
/// its page. One whose password was changed or restored, or whose note is
/// gone, unreadable or can't be made, sends it once more.
#[tokio::test(flavor = "multi_thread")]
async fn a_start_with_nothing_changed_sends_nothing() {
    let _g = SERIAL.lock().await;
    let w = World::new();
    *w.api.login.lock().unwrap() = state(LoginUser::Nobody, true);
    let (m, _) = w.install().await;
    let sent = async || {
        let before = w.api.sent.load(Ordering::SeqCst);
        let pending = m.restart(&prowlarr()).await.unwrap();
        pending.finished().await.unwrap();
        assert_eq!(took(&w), stored(&w));
        w.api.sent.load(Ordering::SeqCst) - before
    };
    assert_eq!(sent().await, 0);

    // Made anew by Lodestar, which notes that too.
    let pending = m.regenerate_login(&prowlarr()).await.unwrap();
    pending.finished().await.unwrap();
    assert_eq!(sent().await, 0);

    w.api.login.lock().unwrap().as_mut().unwrap().1 = Some("restored".into());
    assert_eq!((sent().await, sent().await), (1, 0));
    w.api.login.lock().unwrap().as_mut().unwrap().0.open = Some(ReplacedLogin::None);
    assert_eq!((sent().await, sent().await), (1, 0));
    w.rows.drop_one(&prowlarr(), Field::WebUiPassword);
    assert_eq!((sent().await, sent().await), (1, 0));
    // Lodestar's own side changed: another password stored.
    let own = CredentialKey::new(prowlarr(), Field::WebUiPassword);
    let another = credentials::generate(&w.secrets, &own).unwrap();
    w.rows.put(&another.row).unwrap();
    assert_eq!((sent().await, sent().await), (1, 0));
    // Its password is kept out of its log.
    let secrets = w.run.launched().secrets;
    let password = stored(&w).unwrap();
    assert!(secrets.iter().any(|s| s.expose() == password));

    let key = login_set_key(&prowlarr());
    for note in [None, Some("unreadable"), Some("another")] {
        w.rows.note(&key, note).unwrap();
        assert_eq!((sent().await, sent().await), (1, 0), "{note:?}");
    }
    w.api.no_mark.store(true, Ordering::SeqCst);
    assert_eq!((sent().await, sent().await), (1, 1), "nothing to compare");
    w.api.no_mark.store(false, Ordering::SeqCst);
    sent().await;

    // Nothing to send, and its page opens without a login: it fails.
    let before = w.api.sent.load(Ordering::SeqCst);
    w.api.not_asked.store(true, Ordering::SeqCst);
    let pending = m.restart(&prowlarr()).await.unwrap();
    assert_eq!(
        pending.finished().await.unwrap_err().code(),
        "login_not_asked"
    );
    assert_eq!(w.api.sent.load(Ordering::SeqCst), before);
    // It's stopped by the time the start answers, and the reason stays.
    assert!(w.run.status.lock().unwrap().is_none());
    assert_eq!(m.not_configured(&prowlarr()), Some("login_not_asked"));
    w.api.not_asked.store(false, Ordering::SeqCst);
    sent().await;
    assert_eq!(m.not_configured(&prowlarr()), None);
}

/// A new run whose settings can't be read or set yet is tried again, and
/// stays supervised. A refusal stops it.
#[tokio::test(flavor = "multi_thread")]
async fn a_passing_failure_is_tried_again() {
    let _g = SERIAL.lock().await;
    let w = World::new();
    *w.api.login.lock().unwrap() = state(LoginUser::Nobody, true);
    let (m, _) = w.install().await;
    let new_run = |n: u64| {
        w.api.configured.store(false, Ordering::SeqCst);
        let status = w.run.status.lock().unwrap();
        status.as_ref().unwrap().send_modify(|s| s.run = n);
    };
    let until = async |what: &str, f: &dyn Fn() -> bool| {
        tokio::time::timeout(Duration::from_secs(30), async {
            while !f() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("waited for {what}"));
    };
    // After a restart the follower may not watch yet when a run is
    // announced here, so runs are announced until one is noticed.
    let runs = AtomicUsize::new(10);
    let run_until = async |what: &str, f: &dyn Fn() -> bool| {
        tokio::time::timeout(Duration::from_secs(30), async {
            while !f() {
                let n = runs.fetch_add(1, Ordering::SeqCst) as u64;
                if let Some(status) = &*w.run.status.lock().unwrap() {
                    status.send_modify(|s| s.run = n);
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("waited for {what}"));
    };
    let passing = [
        AdapterError::Timeout,
        AdapterError::Protocol("HTTP exchange"),
    ];
    *w.api.busy.lock().unwrap() = passing.to_vec();
    w.api.configured.store(false, Ordering::SeqCst);
    run_until("the run to be configured", &|| {
        w.api.configured.load(Ordering::SeqCst)
    })
    .await;
    assert!(w.api.busy.lock().unwrap().is_empty());
    assert!(w.run.status.lock().unwrap().is_some());
    until("no failure", &|| m.not_configured(&prowlarr()).is_none()).await;

    // It went down while it was configured: its next run is, instead.
    *w.api.down.lock().unwrap() = Some(w.run.clone());
    new_run(2);
    until("it to go down", &|| w.api.down.lock().unwrap().is_none()).await;
    {
        let status = w.run.status.lock().unwrap();
        (status.as_ref().expect("it's still supervised")).send_modify(|s| {
            s.state = State::Running;
            s.run = 3;
        });
    }
    until("the next run to be configured", &|| {
        w.api.configured.load(Ordering::SeqCst)
    })
    .await;

    // Another process took over while it was configured: what the first
    // refused isn't the new one's.
    *w.api.replaced.lock().unwrap() = Some(w.run.clone());
    new_run(4);
    until("the new process to be configured", &|| {
        w.api.replaced.lock().unwrap().is_none() && w.api.configured.load(Ordering::SeqCst)
    })
    .await;
    assert!(w.run.status.lock().unwrap().is_some(), "it still runs");
    until("no failure", &|| m.not_configured(&prowlarr()).is_none()).await;

    // A restart answered by a cut-off exchange: followed, and settled.
    w.api.configured.store(false, Ordering::SeqCst);
    *w.api.busy.lock().unwrap() = vec![AdapterError::Protocol("HTTP exchange")];
    let pending = m.restart(&prowlarr()).await.unwrap();
    assert!(pending.finished().await.is_err());
    until("the restart to be configured", &|| {
        w.api.configured.load(Ordering::SeqCst)
    })
    .await;

    // Tried again for as long as it takes, and a restart isn't kept out.
    *w.api.busy.lock().unwrap() = vec![AdapterError::Timeout; 1_000];
    run_until("a try", &|| w.api.busy.lock().unwrap().len() < 1_000).await;
    let restarted = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            match m.restart(&prowlarr()).await {
                Ok(pending) => break pending,
                Err(e) => assert_eq!(e.code(), "busy"),
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    });
    let pending = restarted.await.expect("the restart was kept out");
    w.api.busy.lock().unwrap().clear();
    let _ = pending.finished().await;
    until("the restart to be configured", &|| {
        w.api.configured.load(Ordering::SeqCst)
    })
    .await;

    *w.api.busy.lock().unwrap() = vec![AdapterError::Unauthorized];
    run_until("it to stop", &|| w.run.status.lock().unwrap().is_none()).await;
    assert_eq!(m.not_configured(&prowlarr()), Some("unauthorized"));
}

/// One that never settles is stopped at the deadline, and no try starts
/// that would only begin after it.
#[tokio::test(flavor = "multi_thread")]
async fn one_that_never_settles_is_stopped_at_the_deadline() {
    let _g = SERIAL.lock().await;
    let w = World::new();
    *w.api.login.lock().unwrap() = state(LoginUser::Nobody, true);
    let (m, _) = w.install().await;
    m.set_live_deadline(Duration::from_secs(5));
    *w.api.busy.lock().unwrap() = vec![AdapterError::Timeout; 1_000];
    let status = || w.run.status.lock().unwrap();
    // Its health checks fail too: that's still the same process.
    let sick = State::Unhealthy { failures: 1 };
    status().as_ref().unwrap().send_modify(|s| s.run = 10);
    tokio::time::timeout(Duration::from_secs(60), async {
        while status().is_some() {
            if w.api.busy.lock().unwrap().len() < 1_000
                && let Some(s) = &*status()
            {
                s.send_if_modified(|s| std::mem::replace(&mut s.state, sick) != sick);
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("it was never stopped");
    // At 0, 2 and 4 s, or fewer on a slow machine.
    let tries = 1_000 - w.api.busy.lock().unwrap().len();
    assert!((1..=3).contains(&tries), "{tries} tries");
    assert_eq!(m.not_configured(&prowlarr()), Some("timeout"));
}

/// A try that gets no answer is cut off at the deadline, counted from the
/// first try, not from its own start.
#[tokio::test(flavor = "multi_thread")]
async fn a_try_with_no_answer_ends_at_the_deadline() {
    let _g = SERIAL.lock().await;
    let w = World::new();
    *w.api.login.lock().unwrap() = state(LoginUser::Nobody, true);
    let (m, _) = w.install().await;
    let deadline = Duration::from_secs(8);
    m.set_live_deadline(deadline);
    // Tries at 0 and 2 s fail in passing; the one at 4 s is never answered.
    *w.api.busy.lock().unwrap() = vec![AdapterError::Timeout; 2];
    let asked = Arc::<tokio::sync::Notify>::default();
    *w.api.held.lock().unwrap() = Some((asked.clone(), Arc::default()));
    let status = || w.run.status.lock().unwrap();
    status().as_ref().unwrap().send_modify(|s| s.run = 10);
    let wait = Duration::from_secs(60);
    tokio::time::timeout(wait, asked.notified())
        .await
        .expect("it wasn't tried again");
    let began = std::time::Instant::now();
    tokio::time::timeout(wait, async {
        while status().is_some() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("it was never stopped");
    assert!(began.elapsed() < deadline, "{:?}", began.elapsed());
    assert_eq!(m.not_configured(&prowlarr()), Some("timed_out"));
}

/// The health check after a configuration is part of the try, so one that
/// never answers is cut off at the deadline too.
#[tokio::test(flavor = "multi_thread")]
async fn a_check_with_no_answer_ends_at_the_deadline() {
    let _g = SERIAL.lock().await;
    let w = World::new();
    *w.api.login.lock().unwrap() = state(LoginUser::Nobody, true);
    let (m, _) = w.install().await;
    m.set_live_deadline(Duration::from_secs(2));
    w.run.recheck_hangs.store(true, Ordering::SeqCst);
    let status = || w.run.status.lock().unwrap();
    status().as_ref().unwrap().send_modify(|s| s.run = 10);
    tokio::time::timeout(Duration::from_secs(60), async {
        while status().is_some() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("it was never stopped");
    assert_eq!(m.not_configured(&prowlarr()), Some("timed_out"));
}

/// A restart or a removal waits for a try that's under way, and isn't
/// refused as busy.
#[tokio::test(flavor = "multi_thread")]
async fn an_operation_waits_for_a_try_to_end() {
    let _g = SERIAL.lock().await;
    let id = prowlarr();
    let w = World::new();
    *w.api.login.lock().unwrap() = state(LoginUser::Nobody, true);
    let (m, _) = w.install().await;
    let trying = async || {
        let (asked, go_on) = (Arc::default(), Arc::<tokio::sync::Notify>::default());
        *w.api.held.lock().unwrap() = Some((Arc::clone(&asked), go_on.clone()));
        let runs = AtomicUsize::new(10);
        tokio::time::timeout(Duration::from_secs(30), async {
            // Announced until the follower watches.
            while w.api.held.lock().unwrap().is_some() {
                let n = runs.fetch_add(1, Ordering::SeqCst) as u64;
                if let Some(status) = &*w.run.status.lock().unwrap() {
                    status.send_modify(|s| s.run = n);
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            asked.notified().await;
        })
        .await
        .expect("nothing was tried");
        go_on
    };
    let go_on = trying().await;
    assert!(!m.busy(&prowlarr()), "no operation runs");
    {
        let mut restart = std::pin::pin!(m.restart(&id));
        let early = tokio::time::timeout(Duration::ZERO, restart.as_mut()).await;
        assert!(early.is_err(), "it waits: {early:?}");
        go_on.notify_one();
        let pending = restart.await.expect("the restart was refused");
        assert!(m.busy(&prowlarr()));
        // An operation still refuses another at once.
        assert_eq!(m.restart(&prowlarr()).await.unwrap_err().code(), "busy");
        pending.finished().await.unwrap();
    }
    let go_on = trying().await;
    let mut removal = std::pin::pin!(m.remove(&id));
    // It runs in a task of its own, so it's given a moment to be refused.
    let early = tokio::time::timeout(Duration::from_millis(500), removal.as_mut()).await;
    assert!(early.is_err(), "it waits: {early:?}");
    go_on.notify_one();
    removal.await.expect("the removal was refused");
}

/// The reason a start failed is that start's own: an earlier one's goes as
/// the next begins.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_start_gives_its_own_reason() {
    let _g = SERIAL.lock().await;
    let w = World::new();
    *w.api.login.lock().unwrap() = state(LoginUser::Nobody, true);
    let (m, _) = w.install().await;
    let restart = async || {
        let pending = m.restart(&prowlarr()).await.unwrap();
        let _ = pending.finished().await;
        m.not_configured(&prowlarr())
    };
    let refused = async || {
        w.api.login.lock().unwrap().as_mut().unwrap().1 = Some("changed".into());
        let e = AdapterError::Refused("host_setting_log_size");
        *w.api.answers.lock().unwrap() = vec![e];
        assert_eq!(restart().await, Some("host_setting_log_size"));
    };
    refused().await;
    *w.run.refuse.lock().unwrap() = Some("not_started");
    assert_eq!(restart().await, None, "it never got to its settings");
    // One whose downloads folder is a home folder says so, until it starts.
    *w.run.refuse.lock().unwrap() = Some("downloads_home");
    assert_eq!(restart().await, Some("downloads_home"));
    *w.run.refuse.lock().unwrap() = None;

    refused().await;
    let file = tree(w.data())
        .into_iter()
        .find(|p| p.ends_with("config.xml"))
        .map(|p| w.data().join(p))
        .expect("its settings");
    let good = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, "<Config><Port>1</Config>").unwrap();
    assert_eq!(restart().await, Some("settings_damaged"));
    // A new key can't be written there either: only its own row is undone.
    let password = stored(&w);
    w.rows.drop_one(&prowlarr(), Field::ApiKey);
    let pending = m.regenerate(&prowlarr()).await.unwrap();
    assert!(pending.finished().await.is_err());
    let key = CredentialKey::new(prowlarr(), Field::ApiKey).row_key();
    assert!(w.rows.get(&key).unwrap().is_none());
    assert_eq!(stored(&w), password);
    // So the file is what it names, until that's put right.
    assert_eq!(m.not_configured(&prowlarr()), Some("settings_damaged"));

    std::fs::write(&file, good).unwrap();
    assert_eq!(restart().await, Some("api_key_missing"));
    let pending = m.regenerate(&prowlarr()).await.unwrap();
    pending.finished().await.unwrap();
    assert_eq!(m.not_configured(&prowlarr()), None);
}

/// A listener that isn't its own after a start is looked at again by what
/// follows it, not stopped by the start.
#[tokio::test(flavor = "multi_thread")]
async fn a_listener_finding_is_followed() {
    let _g = SERIAL.lock().await;
    let w = World::new();
    *w.api.login.lock().unwrap() = state(LoginUser::Nobody, true);
    let (m, _) = w.install().await;
    *w.run.listener.lock().unwrap() = Some("listener_not_ours");
    let before = w.api.asked.load(Ordering::SeqCst);
    let pending = m.restart(&prowlarr()).await.unwrap();
    let e = pending.finished().await.unwrap_err();
    assert_eq!(e.code(), "listener_not_ours");
    tokio::time::timeout(Duration::from_secs(20), async {
        while w.api.asked.load(Ordering::SeqCst) < before + 2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("nothing followed the start");
}

/// With no API key stored it isn't started; making a new one starts it,
/// and leaves its login's password as it was.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_api_key_starts_one_whose_key_is_gone() {
    let _g = SERIAL.lock().await;
    let w = World::new();
    *w.api.login.lock().unwrap() = state(LoginUser::Nobody, true);
    let (m, _) = w.install().await;
    let password = stored(&w);
    w.rows.drop_one(&prowlarr(), Field::ApiKey);
    let starts = || w.run.starts.load(Ordering::SeqCst);
    let before = starts();
    let pending = m.restart(&prowlarr()).await.unwrap();
    assert!(pending.finished().await.is_err());
    assert_eq!(starts(), before);
    let pending = m.regenerate(&prowlarr()).await.unwrap();
    pending.finished().await.unwrap();
    assert_eq!(starts(), before + 1);
    assert!(!w.api_key().expose().is_empty());
    assert_eq!(stored(&w), password);
}

/// A page that answers without a login fails the start, whatever the
/// settings say.
#[tokio::test(flavor = "multi_thread")]
async fn a_page_that_asks_for_no_login_fails_the_start() {
    let _g = SERIAL.lock().await;
    let w = World::new();
    *w.api.login.lock().unwrap() = state(LoginUser::Nobody, true);
    w.api.not_asked.store(true, Ordering::SeqCst);
    let m = w.manager(Net::serving(artifact().to_vec()));
    assert_eq!(
        m.install(&token()).await.unwrap_err().code(),
        "login_not_asked"
    );
    assert!(w.run.status.lock().unwrap().is_none(), "it's stopped");
}

/// What's stored is what signs in: a refused new password gives way to the
/// old one, and one with no answer is sent again, then kept for the next
/// start to set.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_login_password_is_never_lost() {
    let _g = SERIAL.lock().await;
    let w = World::new();
    *w.api.login.lock().unwrap() = state(LoginUser::Nobody, true);
    let (m, _) = w.install().await;
    let renew = async |answers: &[AdapterError]| {
        *w.api.answers.lock().unwrap() = answers.to_vec();
        let pending = m.regenerate_login(&prowlarr()).await.unwrap();
        pending.finished().await.is_ok()
    };
    let first = stored(&w);
    assert!(!renew(&[AdapterError::Refused("host_settings_refused")]).await);
    assert_eq!((stored(&w), took(&w)), (first.clone(), first.clone()));

    let silent = AdapterError::Protocol("HTTP status");
    assert!(renew(std::slice::from_ref(&silent)).await);
    let second = stored(&w);
    assert_ne!(second, first);
    assert_eq!(took(&w), second);

    for then in [silent, AdapterError::Refused("host_settings_refused")] {
        let before = stored(&w);
        assert!(!renew(&[silent, then]).await);
        assert_ne!(stored(&w), before, "it may have been taken");
    }
    let pending = m.restart(&prowlarr()).await.unwrap();
    pending.finished().await.unwrap();
    assert_eq!(took(&w), stored(&w));
}

/// A managed Prowlarr always has a login: Lodestar's own, stored sealed
/// before it's used and replaced on request, or yours, which it keeps.
#[tokio::test(flavor = "multi_thread")]
async fn a_managed_companion_always_has_a_login() {
    let _g = SERIAL.lock().await;

    let w = World::new();
    *w.api.login.lock().unwrap() = state(LoginUser::Nobody, true);
    let (m, _) = w.install().await;
    let first = stored(&w).expect("a login is stored");
    assert_eq!(took(&w).as_ref(), Some(&first));
    assert!(
        w.api.configured.load(Ordering::SeqCst),
        "the login came first"
    );

    let api_key = w.api_key().expose().to_owned();
    let pending = m.regenerate_login(&prowlarr()).await.unwrap();
    pending.finished().await.unwrap();
    let second = stored(&w).unwrap();
    assert_ne!(first, second);
    assert_eq!(took(&w), Some(second));
    assert_eq!(w.api_key().expose(), api_key, "the API key stays");

    // Its user renamed in it: the password still signs in, so it stays.
    let kept = stored(&w);
    *w.api.login.lock().unwrap() = state(LoginUser::Yours, true);
    let pending = m.restart(&prowlarr()).await.unwrap();
    pending.finished().await.unwrap();
    assert_eq!((stored(&w), took(&w)), (kept, None));

    // Your own login in it: kept, asked of everyone, and none of Lodestar's.
    let w = World::new();
    *w.api.login.lock().unwrap() = state(LoginUser::Yours, false);
    let (m, _) = w.install().await;
    assert_eq!((stored(&w), took(&w)), (None, None));
    assert!(
        w.api
            .login
            .lock()
            .unwrap()
            .clone()
            .unwrap()
            .0
            .open
            .is_none()
    );
    let pending = m.regenerate_login(&prowlarr()).await.unwrap();
    assert_eq!(pending.finished().await.unwrap_err().code(), "login_yours");
}

/// The settings file as it is now.
fn settings_file(w: &World) -> PathBuf {
    let found = tree(w.data())
        .into_iter()
        .find(|p| p.ends_with("config.xml"));
    w.data().join(found.expect("its settings"))
}

fn open_to(w: &World) -> Option<ReplacedLogin> {
    w.api.login.lock().unwrap().as_ref().unwrap().0.open
}

/// Everyone is asked until you choose otherwise, whatever the companion was
/// set to before. The choice is set in a running companion at once, both
/// ways, holds through its starts, and goes with the companion.
#[tokio::test(flavor = "multi_thread")]
async fn a_login_is_asked_as_chosen() {
    let _g = SERIAL.lock().await;
    let w = World::new();
    *w.api.login.lock().unwrap() = state(LoginUser::Nobody, true);
    let (m, _) = w.install().await;
    let id = prowlarr();
    let choice = w.folder().join(login_ask::LOGIN_FILE);
    let changed = || w.rows.noted(&login_changed_key(&id)).unwrap();
    let restart = async || {
        let pending = m.restart(&id).await.unwrap();
        pending.finished().await.unwrap();
    };
    let says = |v: &str| {
        let text = std::fs::read_to_string(settings_file(&w)).unwrap();
        text.contains(&format!(
            "<AuthenticationRequired>{v}</AuthenticationRequired>"
        ))
    };
    // However an older version, or you, left it.
    for was in [
        ReplacedLogin::None,
        ReplacedLogin::External,
        ReplacedLogin::Local,
    ] {
        w.api.login.lock().unwrap().as_mut().unwrap().0.open = Some(was);
        restart().await;
        assert_eq!((m.login_ask(&id), open_to(&w)), (LoginAsk::Always, None));
        assert!(says("Enabled"));
        // Seen only in the running one here, and said on its row.
        assert!(changed().unwrap().starts_with(was.as_str()));
        w.rows.note(&login_changed_key(&id), None).unwrap();
    }

    // Chosen: it's started again once, with its hosts in its file by then,
    // and its login is as it was.
    let (starts, login) = (w.run.starts.load(Ordering::SeqCst), took(&w));
    assert_eq!(m.set_login_ask(&id, LoginAsk::NotLocal).await, Ok(true));
    assert_eq!(open_to(&w), Some(ReplacedLogin::Local));
    assert_eq!(w.run.starts.load(Ordering::SeqCst), starts + 1);
    let text = std::fs::read_to_string(settings_file(&w)).unwrap();
    assert!(text.contains("<AllowedHosts>127.0.0.1,localhost</AllowedHosts>"));
    // Chosen again, it needs no restart.
    assert_eq!(m.set_login_ask(&id, LoginAsk::NotLocal).await, Ok(true));
    assert_eq!(w.run.starts.load(Ordering::SeqCst), starts + 1);
    assert_eq!((took(&w), stored(&w)), (login.clone(), login.clone()));
    restart().await;
    assert_eq!(open_to(&w), Some(ReplacedLogin::Local));
    assert!(says("DisabledForLocalAddresses"));
    assert_eq!(changed(), None, "it's your choice");
    // Its API key and login stay in use.
    assert_eq!((took(&w), stored(&w)), (login.clone(), login));

    // And back at once, which isn't something Lodestar replaced.
    assert_eq!(m.set_login_ask(&id, LoginAsk::Always).await, Ok(true));
    assert_eq!((m.login_ask(&id), open_to(&w)), (LoginAsk::Always, None));
    assert!(!choice.exists(), "nothing left on its way back");
    restart().await;
    assert!(says("Enabled"));
    // The file said the earlier choice until then.
    m.set_login_ask(&id, LoginAsk::NotLocal).await.unwrap();
    restart().await;
    m.set_login_ask(&id, LoginAsk::Always).await.unwrap();

    // Removed and installed again, it asks everyone.
    m.set_login_ask(&id, LoginAsk::NotLocal).await.unwrap();
    m.remove(&id).await.unwrap();
    assert!(!w.folder().exists());
    std::fs::create_dir(w.folder()).unwrap();
    std::fs::write(&choice, r#"{"format":1,"ask":"not_local"}"#).unwrap();
    *w.api.login.lock().unwrap() = state(LoginUser::Nobody, true);
    m.install(&token()).await.unwrap();
    assert_eq!((m.login_ask(&id), open_to(&w)), (LoginAsk::Always, None));
}

/// Rows from an older time, as a rollback or a restored backup brings, say
/// nothing of the choice: it's what was chosen last, or everyone.
#[tokio::test(flavor = "multi_thread")]
async fn older_rows_bring_no_earlier_choice_back() {
    let _g = SERIAL.lock().await;
    let w = World::new();
    let id = prowlarr();
    *w.api.login.lock().unwrap() = state(LoginUser::Nobody, true);
    let (m, _) = w.install().await;
    m.set_login_ask(&id, LoginAsk::NotLocal).await.unwrap();
    let older = (
        w.rows.0.lock().unwrap().clone(),
        w.rows.1.lock().unwrap().clone(),
    );
    m.set_login_ask(&id, LoginAsk::Always).await.unwrap();
    *w.rows.0.lock().unwrap() = older.0;
    *w.rows.1.lock().unwrap() = older.1;
    let pending = m.restart(&id).await.unwrap();
    pending.finished().await.unwrap();
    assert_eq!((m.login_ask(&id), open_to(&w)), (LoginAsk::Always, None));
}

/// Saved for a companion that isn't running, or doesn't answer, the choice
/// is there at its next start. One that's to ask everyone again and won't
/// is stopped.
#[tokio::test(flavor = "multi_thread")]
async fn a_choice_that_cant_be_set_yet_is_kept() {
    let _g = SERIAL.lock().await;
    let w = World::new();
    let id = prowlarr();
    *w.api.login.lock().unwrap() = state(LoginUser::Nobody, true);
    let (m, _) = w.install().await;
    let restart = async || {
        let pending = m.restart(&id).await.unwrap();
        pending.finished().await.unwrap();
    };
    // It doesn't start again, or doesn't answer then: everyone is still
    // asked, and it says so.
    for refuse in [Some("no_route"), None] {
        *w.run.refuse.lock().unwrap() = refuse;
        if refuse.is_none() {
            *w.api.busy.lock().unwrap() = vec![AdapterError::Timeout];
        }
        let failed = m.set_login_ask(&id, LoginAsk::NotLocal).await;
        assert_eq!(failed.unwrap_err().code(), "login_restart_failed");
        assert_eq!((m.login_ask(&id), open_to(&w)), (LoginAsk::Always, None));
        *w.run.refuse.lock().unwrap() = None;
        restart().await;
        assert_eq!(open_to(&w), None);
        if refuse.is_some() {
            assert_eq!(w.rows.noted(&login_changed_key(&id)).unwrap(), None);
        }
        // The stand-in changes no file, as Prowlarr does once it's asked to
        // ask everyone, so its next start may find the choice still there.
        w.rows.note(&login_changed_key(&id), None).unwrap();
    }
    assert_eq!(m.set_login_ask(&id, LoginAsk::NotLocal).await, Ok(true));

    // It refuses to be less strict: it keeps running, as strict as it was.
    m.set_login_ask(&id, LoginAsk::Always).await.unwrap();
    let refused = || AdapterError::Refused("host_settings_refused");
    *w.api.answers.lock().unwrap() = vec![refused(), refused()];
    assert_eq!(m.set_login_ask(&id, LoginAsk::NotLocal).await, Ok(false));
    assert!(w.run.status.lock().unwrap().is_some());
    assert_eq!(m.not_configured(&id), None);
    // Nor is that a reason to stop it at a start.
    *w.api.answers.lock().unwrap() = vec![AdapterError::Refused("host_settings_refused")];
    restart().await;
    assert!(w.api.answers.lock().unwrap().is_empty());
    assert_eq!((open_to(&w), m.not_configured(&id)), (None, None));
    m.set_login_ask(&id, LoginAsk::NotLocal).await.unwrap();

    // It refuses to ask everyone again, once started afresh too: it's
    // stopped, and says why.
    *w.api.answers.lock().unwrap() = vec![refused(), refused()];
    assert_eq!(m.set_login_ask(&id, LoginAsk::Always).await, Ok(false));
    assert!(w.run.status.lock().unwrap().is_none(), "it's stopped");
    assert_eq!(m.not_configured(&id), Some("host_settings_refused"));
    assert_eq!(m.login_ask(&id), LoginAsk::Always);
    // Not running: saved for its next start, which notes nothing.
    assert_eq!(m.set_login_ask(&id, LoginAsk::Always).await, Ok(false));
    restart().await;
    assert_eq!(open_to(&w), None);
    assert_eq!(w.rows.noted(&login_changed_key(&id)).unwrap(), None);

    // It doesn't answer: started once more, and only once, from a file that
    // asks everyone. If it doesn't answer then either, it's tried again.
    for (silent, answers) in [(1, true), (2, false)] {
        m.set_login_ask(&id, LoginAsk::NotLocal).await.unwrap();
        let starts = w.run.starts.load(Ordering::SeqCst);
        *w.api.busy.lock().unwrap() = vec![AdapterError::Timeout; silent];
        assert_eq!(m.set_login_ask(&id, LoginAsk::Always).await, Ok(answers));
        assert!(w.run.status.lock().unwrap().is_some(), "it runs");
        wait_for("a login for everyone", || open_to(&w).is_none()).await;
        assert_eq!(w.run.starts.load(Ordering::SeqCst), starts + 1);
        let text = std::fs::read_to_string(settings_file(&w)).unwrap();
        assert!(text.contains("<AuthenticationRequired>Enabled</AuthenticationRequired>"));
    }

    // Its sandbox is now below what it was installed with: refused before
    // anything is saved, and it's left running.
    let full = r#"{"format":1,"level":"full","accepted":false}"#;
    std::fs::write(w.folder().join("sandbox.json"), full).unwrap();
    m.set_sandbox(lodestar_companions::supervise::limits::Sandboxed {
        level: lodestar_companions::supervise::limits::Level::None,
        reason: "landlock_unavailable",
    });
    let starts = w.run.starts.load(Ordering::SeqCst);
    let dropped = m.set_login_ask(&id, LoginAsk::NotLocal).await;
    assert_eq!(dropped.unwrap_err().code(), "sandbox_level_dropped");
    assert_eq!(m.login_ask(&id), LoginAsk::Always);
    assert!(w.run.status.lock().unwrap().is_some());
    assert_eq!(w.run.starts.load(Ordering::SeqCst), starts);

    // Not one with no login of its own, nor one that isn't installed.
    let none = m.set_login_ask(&qbt(), LoginAsk::NotLocal).await;
    assert_eq!(none.unwrap_err().code(), "not_installed");
    m.remove(&id).await.unwrap();
    let gone = m.set_login_ask(&id, LoginAsk::NotLocal).await;
    assert_eq!(gone.unwrap_err().code(), "not_installed");
}

/// Started to ask fewer people, it may run and not be well, or not answer.
/// Everyone is asked again by the time that's said: its file says so, and
/// it runs from that file, or not at all.
#[tokio::test(flavor = "multi_thread")]
async fn a_restart_that_fails_leaves_nobody_let_in() {
    let _g = SERIAL.lock().await;
    let (w, m) = looked_at(Duration::from_secs(300)).await;
    let id = prowlarr();
    let says_enabled = || {
        let text = std::fs::read_to_string(settings_file(&w)).unwrap();
        text.contains("<AuthenticationRequired>Enabled</AuthenticationRequired>")
    };
    // Unwell once, unwell for good, and one that doesn't take its settings.
    for how in ["unwell", "ill", "busy"] {
        let starts = w.run.starts.load(Ordering::SeqCst);
        match how {
            "unwell" => w.run.unwell.store(true, Ordering::SeqCst),
            "ill" => w.run.ill.store(true, Ordering::SeqCst),
            _ => *w.api.busy.lock().unwrap() = vec![AdapterError::Timeout],
        }
        let failed = m.set_login_ask(&id, LoginAsk::NotLocal).await.unwrap_err();
        assert_eq!(failed.code(), "login_restart_failed", "{how}");
        assert_eq!(m.login_ask(&id), LoginAsk::Always, "{how}");
        // The one that was let start with the other file was stopped.
        assert_eq!(w.run.starts.load(Ordering::SeqCst), starts + 2, "{how}");
        assert!(says_enabled(), "{how}");
        w.run.ill.store(false, Ordering::SeqCst);
        let pending = m.restart(&id).await.unwrap();
        pending.finished().await.unwrap();
        assert_eq!(open_to(&w), None, "{how}");
    }
}

/// Everyone is to be asked again and that can't be saved: it's stopped and
/// not started again, and it says why.
#[tokio::test(flavor = "multi_thread")]
async fn a_way_back_that_cant_be_saved_stops_it() {
    let _g = SERIAL.lock().await;
    let (w, m) = looked_at(Duration::from_secs(300)).await;
    let id = prowlarr();
    let choice = w.folder().join(login_ask::LOGIN_FILE);
    let starts = w.run.starts.load(Ordering::SeqCst);
    // While it's asked for its settings, a folder takes the choice's place,
    // so it can be neither written nor removed. It then gets no answer.
    m.set_live_deadline(Duration::from_secs(2));
    let asked = Arc::<tokio::sync::Notify>::default();
    *w.api.held.lock().unwrap() = Some((asked.clone(), Arc::default()));
    let blocked = async {
        asked.notified().await;
        std::fs::remove_file(&choice).unwrap();
        std::fs::create_dir_all(choice.join("in the way")).unwrap();
    };
    let both = async { tokio::join!(m.set_login_ask(&id, LoginAsk::NotLocal), blocked) };
    let (failed, ()) = tokio::time::timeout(Duration::from_secs(60), both)
        .await
        .expect("it never ended");
    assert_eq!(failed.unwrap_err().code(), "store");
    assert!(w.run.status.lock().unwrap().is_none(), "it's stopped");
    assert_eq!(w.run.starts.load(Ordering::SeqCst), starts + 1);
    assert_eq!(m.not_configured(&id), Some("store"));
}

/// The same with the choice's file still there and no room to write another:
/// it's removed, which asks everyone too, and it's started once more.
#[tokio::test(flavor = "multi_thread")]
async fn a_way_back_with_no_room_to_write_removes_the_choice() {
    let _g = SERIAL.lock().await;
    let (w, m) = looked_at(Duration::from_secs(300)).await;
    let id = prowlarr();
    let starts = w.run.starts.load(Ordering::SeqCst);
    m.set_live_deadline(Duration::from_secs(2));
    let asked = Arc::<tokio::sync::Notify>::default();
    *w.api.held.lock().unwrap() = Some((asked.clone(), Arc::default()));
    let blocked = async {
        asked.notified().await;
        std::fs::create_dir_all(w.folder().join(login_ask::LOGIN_TMP).join("x")).unwrap();
    };
    let both = async { tokio::join!(m.set_login_ask(&id, LoginAsk::NotLocal), blocked) };
    let (failed, ()) = tokio::time::timeout(Duration::from_secs(60), both)
        .await
        .expect("it never ended");
    assert_eq!(failed.unwrap_err().code(), "login_restart_failed");
    assert!(!w.folder().join(login_ask::LOGIN_FILE).exists());
    assert_eq!(m.login_ask(&id), LoginAsk::Always);
    assert_eq!(w.run.starts.load(Ordering::SeqCst), starts + 2);
    assert!(w.run.status.lock().unwrap().is_some(), "it runs again");
    let text = std::fs::read_to_string(settings_file(&w)).unwrap();
    assert!(text.contains("<AuthenticationRequired>Enabled</AuthenticationRequired>"));
}

/// Everyone is to be asked, and the choice can't be written over: it's
/// removed, and that asks everyone at once.
#[tokio::test(flavor = "multi_thread")]
async fn always_is_taken_with_no_room_to_write() {
    let _g = SERIAL.lock().await;
    let (w, m) = looked_at(Duration::from_secs(300)).await;
    let id = prowlarr();
    m.set_login_ask(&id, LoginAsk::NotLocal).await.unwrap();
    std::fs::create_dir_all(w.folder().join(login_ask::LOGIN_TMP).join("x")).unwrap();
    assert_eq!(m.set_login_ask(&id, LoginAsk::Always).await, Ok(true));
    assert!(!w.folder().join(login_ask::LOGIN_FILE).exists());
    assert_eq!((m.login_ask(&id), open_to(&w)), (LoginAsk::Always, None));
}

/// If it can't be removed either, it's stopped, and says why.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn always_that_cant_be_saved_stops_it() {
    use std::os::unix::fs::PermissionsExt;
    let _g = SERIAL.lock().await;
    let (w, m) = looked_at(Duration::from_secs(300)).await;
    let id = prowlarr();
    m.set_login_ask(&id, LoginAsk::NotLocal).await.unwrap();
    let file = w.folder().join(login_ask::LOGIN_FILE);
    std::fs::set_permissions(&file, PermissionsExt::from_mode(0o400)).unwrap();
    let mode = |mode| std::fs::set_permissions(w.folder(), PermissionsExt::from_mode(mode));
    mode(0o500).unwrap();
    // As `root`, a folder's mode stops nothing.
    if std::fs::write(w.folder().join("probe"), "").is_ok() {
        return;
    }
    let failed = m.set_login_ask(&id, LoginAsk::Always).await;
    mode(0o700).unwrap();
    assert_eq!(failed.unwrap_err().code(), "store");
    assert!(w.run.status.lock().unwrap().is_none(), "it's stopped");
    assert_eq!(m.not_configured(&id), Some("store"));
    // With room again, it's taken, and holds once it's started.
    assert_eq!(m.set_login_ask(&id, LoginAsk::Always).await, Ok(false));
    assert!(w.run.status.lock().unwrap().is_none(), "it isn't started");
    let pending = m.restart(&id).await.unwrap();
    pending.finished().await.unwrap();
    assert_eq!((m.login_ask(&id), open_to(&w)), (LoginAsk::Always, None));
}

/// With its folder closed to Lodestar, it's stopped too, and says why.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn always_with_its_folder_unreadable_stops_it() {
    use std::os::unix::fs::PermissionsExt;
    let _g = SERIAL.lock().await;
    let (w, m) = looked_at(Duration::from_secs(300)).await;
    let id = prowlarr();
    m.set_login_ask(&id, LoginAsk::NotLocal).await.unwrap();
    let mode = |mode| std::fs::set_permissions(w.folder(), PermissionsExt::from_mode(mode));
    mode(0o000).unwrap();
    // As `root`, a folder's mode stops nothing.
    if std::fs::read_dir(w.folder()).is_ok() {
        return;
    }
    let failed = m.set_login_ask(&id, LoginAsk::Always).await;
    mode(0o700).unwrap();
    assert_eq!(failed.unwrap_err().code(), "store");
    assert!(w.run.status.lock().unwrap().is_none(), "it's stopped");
    assert_eq!(m.not_configured(&id), Some("store"));
}

/// A choice that can neither be written over nor removed is emptied: that
/// asks everyone too, now and from its next start.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_choice_that_cant_be_removed_is_emptied() {
    use std::os::unix::fs::PermissionsExt;
    let _g = SERIAL.lock().await;
    let (w, m) = looked_at(Duration::from_secs(300)).await;
    let id = prowlarr();
    m.set_login_ask(&id, LoginAsk::NotLocal).await.unwrap();
    let mode = |mode| std::fs::set_permissions(w.folder(), PermissionsExt::from_mode(mode));
    mode(0o500).unwrap();
    // As `root`, a folder's mode stops nothing.
    if std::fs::write(w.folder().join("probe"), "").is_ok() {
        return;
    }
    let set = m.set_login_ask(&id, LoginAsk::Always).await;
    mode(0o700).unwrap();
    assert_eq!(set, Ok(true));
    let file = w.folder().join(login_ask::LOGIN_FILE);
    assert_eq!(std::fs::read(file).unwrap(), b"");
    let pending = m.restart(&id).await.unwrap();
    pending.finished().await.unwrap();
    assert_eq!((m.login_ask(&id), open_to(&w)), (LoginAsk::Always, None));
}

/// A choice that can't be read may be readable again later, so it's saved
/// that everyone is asked, though they are already.
#[tokio::test(flavor = "multi_thread")]
async fn always_replaces_a_choice_that_cant_be_read() {
    let _g = SERIAL.lock().await;
    let (w, m) = looked_at(Duration::from_secs(300)).await;
    let id = prowlarr();
    let file = w.folder().join(login_ask::LOGIN_FILE);
    std::fs::write(&file, "damaged").unwrap();
    assert_eq!(m.set_login_ask(&id, LoginAsk::Always).await, Ok(true));
    assert!(!file.exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |mode| std::fs::set_permissions(&file, PermissionsExt::from_mode(mode));
        m.set_login_ask(&id, LoginAsk::NotLocal).await.unwrap();
        mode(0o000).unwrap();
        assert_eq!(m.set_login_ask(&id, LoginAsk::Always).await, Ok(true));
        if file.exists() {
            mode(0o600).unwrap();
        }
        assert_eq!(m.login_ask(&id), LoginAsk::Always);
    }
}

/// Asking fewer people, written but not seen to be safe on the disk, fails,
/// and everyone is still asked from its next start.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_choice_whose_saving_failed_never_holds() {
    use std::os::unix::fs::PermissionsExt;
    let _g = SERIAL.lock().await;
    let (w, m) = looked_at(Duration::from_secs(300)).await;
    let id = prowlarr();
    let starts = w.run.starts.load(Ordering::SeqCst);
    // The folder can be written to, and can't be opened to be synced.
    let mode = |mode| std::fs::set_permissions(w.folder(), PermissionsExt::from_mode(mode));
    mode(0o300).unwrap();
    // As `root`, a folder's mode stops nothing.
    if std::fs::read_dir(w.folder()).is_ok() {
        return;
    }
    let failed = m.set_login_ask(&id, LoginAsk::NotLocal).await;
    mode(0o700).unwrap();
    failed.unwrap_err();
    assert_eq!(m.login_ask(&id), LoginAsk::Always);
    assert_eq!(w.run.starts.load(Ordering::SeqCst), starts);
    assert_eq!(open_to(&w), None);
}

/// One that was held as everyone was to be asked, and begins to start before
/// that's saved, is started again.
#[tokio::test(flavor = "multi_thread")]
async fn one_that_begins_to_start_meanwhile_is_restarted() {
    let _g = SERIAL.lock().await;
    let (w, m) = looked_at(Duration::from_secs(300)).await;
    let id = prowlarr();
    m.set_login_ask(&id, LoginAsk::NotLocal).await.unwrap();
    let starts = w.run.starts.load(Ordering::SeqCst);
    *w.run.looks.lock().unwrap() = vec![State::Starting, State::Held];
    assert_eq!(m.set_login_ask(&id, LoginAsk::Always).await, Ok(true));
    assert_eq!(w.run.starts.load(Ordering::SeqCst), starts + 1);
    assert_eq!(open_to(&w), None);
}

/// Either choice restarts one on its way up, which may have read its file
/// already. Asking fewer people restarts one that runs and isn't well, too.
#[tokio::test(flavor = "multi_thread")]
async fn one_on_its_way_up_is_restarted_too() {
    let _g = SERIAL.lock().await;
    let (w, m) = looked_at(Duration::from_secs(300)).await;
    let id = prowlarr();
    for state in [
        State::Unhealthy { failures: 1 },
        State::Starting,
        State::BackingOff {
            delay: Duration::from_secs(1),
        },
    ] {
        let starts = w.run.starts.load(Ordering::SeqCst);
        let set = |state| {
            let status = w.run.status.lock().unwrap();
            status.as_ref().unwrap().send_modify(|s| s.state = state);
        };
        set(state);
        assert_eq!(m.set_login_ask(&id, LoginAsk::NotLocal).await, Ok(true));
        assert_eq!(w.run.starts.load(Ordering::SeqCst), starts + 1, "{state:?}");
        let text = std::fs::read_to_string(settings_file(&w)).unwrap();
        assert!(text.contains("<AllowedHosts>127.0.0.1,localhost</AllowedHosts>"));
        assert_eq!(open_to(&w), Some(ReplacedLogin::Local));

        // And back: only one that's up is told without a restart.
        set(state);
        let starts = w.run.starts.load(Ordering::SeqCst);
        assert_eq!(m.set_login_ask(&id, LoginAsk::Always).await, Ok(true));
        let again = usize::from(!matches!(state, State::Unhealthy { .. }));
        assert_eq!(w.run.starts.load(Ordering::SeqCst), starts + again);
        assert_eq!((m.login_ask(&id), open_to(&w)), (LoginAsk::Always, None));
        if again == 1 {
            let text = std::fs::read_to_string(settings_file(&w)).unwrap();
            assert!(text.contains("<AuthenticationRequired>Enabled</AuthenticationRequired>"));
        }
    }
}

/// While it runs, its login is looked at now and then and set back to your
/// choice. One that won't take that is stopped.
#[tokio::test(flavor = "multi_thread")]
async fn the_login_setting_is_kept_while_it_runs() {
    let _g = SERIAL.lock().await;
    let w = World::new();
    let id = prowlarr();
    *w.api.login.lock().unwrap() = state(LoginUser::Nobody, true);
    let (m, _) = w.install().await;
    m.set_login_every(Duration::from_millis(200));
    let pending = m.restart(&id).await.unwrap();
    pending.finished().await.unwrap();
    let until = async |what: &str, f: &dyn Fn() -> bool| {
        tokio::time::timeout(Duration::from_secs(30), async {
            while !f() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("waited for {what}"));
    };
    let set = |open| w.api.login.lock().unwrap().as_mut().unwrap().0.open = open;
    let starts = w.run.starts.load(Ordering::SeqCst);
    set(Some(ReplacedLogin::External));
    until("a login for everyone", &|| open_to(&w).is_none()).await;
    let noted = w.rows.noted(&login_changed_key(&id)).unwrap().unwrap();
    assert!(noted.starts_with("external "));
    // Nothing changed: looked at, and sent nothing.
    let (sent, asked) = (&w.api.sent, &w.api.asked);
    let (n, looked) = (sent.load(Ordering::SeqCst), asked.load(Ordering::SeqCst));
    until("two looks", &|| asked.load(Ordering::SeqCst) >= looked + 2).await;
    assert_eq!(sent.load(Ordering::SeqCst), n);

    m.set_login_ask(&id, LoginAsk::NotLocal).await.unwrap();
    for open in [Some(ReplacedLogin::None), None] {
        set(open);
        until("your choice", &|| open_to(&w) == Some(ReplacedLogin::Local)).await;
    }
    // Nor does it listen anywhere but on this computer.
    let listens = |l| w.api.login.lock().unwrap().as_mut().unwrap().0.loopback = l;
    listens(false);
    until("this computer only", &|| {
        w.api.login.lock().unwrap().as_ref().unwrap().0.loopback
    })
    .await;
    assert_eq!(open_to(&w), Some(ReplacedLogin::Local));
    // And it names its hosts, without which it takes no settings.
    w.api.login.lock().unwrap().as_mut().unwrap().0.hosts = false;
    until("its hosts", &|| {
        w.api.login.lock().unwrap().as_ref().unwrap().0.hosts
    })
    .await;
    // No answer is no reason to stop it.
    *w.api.busy.lock().unwrap() = vec![AdapterError::Timeout; 3];
    until("three looks", &|| w.api.busy.lock().unwrap().is_empty()).await;
    assert!(w.run.status.lock().unwrap().is_some());
    // Only your choice did.
    assert_eq!(w.run.starts.load(Ordering::SeqCst), starts + 1);

    m.set_login_ask(&id, LoginAsk::Always).await.unwrap();
    *w.api.answers.lock().unwrap() = vec![AdapterError::Refused("host_settings_refused"); 9];
    set(Some(ReplacedLogin::None));
    until("it to stop", &|| w.run.status.lock().unwrap().is_none()).await;
    assert_eq!(m.not_configured(&id), Some("host_settings_refused"));
}

/// Waits for `f`, up to a minute.
async fn wait_for(what: &str, f: impl Fn() -> bool) {
    tokio::time::timeout(Duration::from_secs(60), async {
        while !f() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("waited for {what}"));
}

/// A companion with a login, restarted so that it's looked at `every` so
/// often.
async fn looked_at(every: Duration) -> (World, Manager) {
    let w = World::new();
    *w.api.login.lock().unwrap() = state(LoginUser::Nobody, true);
    let (m, _) = w.install().await;
    m.set_login_every(every);
    let pending = m.restart(&prowlarr()).await.unwrap();
    pending.finished().await.unwrap();
    (w, m)
}

/// One that should ask everyone, doesn't, and only ever fails to be set in
/// a way that may pass is tried again, and stopped at the deadline: it's
/// never left so.
#[tokio::test(flavor = "multi_thread")]
async fn a_login_that_cant_be_set_back_is_stopped_at_the_deadline() {
    let _g = SERIAL.lock().await;
    let (w, m) = looked_at(Duration::from_millis(200)).await;
    m.set_live_deadline(Duration::from_secs(5));
    *w.api.answers.lock().unwrap() = vec![AdapterError::Protocol("HTTP status"); 1_000];
    w.api.login.lock().unwrap().as_mut().unwrap().0.open = Some(ReplacedLogin::None);
    wait_for("it to stop", || w.run.status.lock().unwrap().is_none()).await;
    assert_eq!(m.not_configured(&prowlarr()), Some("HTTP status"));
}

/// A write of Lodestar's own that fails for a moment stops nothing, and one
/// that never works stops it at the deadline, with a reason. Nothing is
/// written while nothing changes.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_write_stops_it_only_at_the_deadline() {
    let _g = SERIAL.lock().await;
    let (w, m) = looked_at(Duration::from_millis(200)).await;
    let id = prowlarr();
    let asked = || w.api.asked.load(Ordering::SeqCst);
    let (looked, wrote) = (asked(), w.rows.3.load(Ordering::SeqCst));
    wait_for("three looks", || asked() >= looked + 3).await;
    assert_eq!(w.rows.3.load(Ordering::SeqCst), wrote);

    // Its row is gone, so it has to be written again.
    let starts = w.run.starts.load(Ordering::SeqCst);
    *w.rows.2.lock().unwrap() = 2;
    w.rows.1.lock().unwrap().remove(&login_key(&id));
    let whose = || w.rows.noted(&login_key(&id)).unwrap();
    wait_for("the write", || whose().is_some()).await;
    assert_eq!(*w.rows.2.lock().unwrap(), 0);
    wait_for("its settings", || m.not_configured(&id).is_none()).await;
    assert!(m.supervised(&id), "it still runs");
    assert_eq!(w.run.starts.load(Ordering::SeqCst), starts);

    m.set_live_deadline(Duration::from_secs(5));
    *w.rows.2.lock().unwrap() = usize::MAX;
    w.rows.1.lock().unwrap().remove(&login_key(&id));
    wait_for("it to stop", || !m.supervised(&id)).await;
    let tried = usize::MAX - *w.rows.2.lock().unwrap();
    assert!(tried >= 2, "stopped after {tried} tries");
    assert_eq!(m.not_configured(&id), Some("store"));
}

/// One whose login isn't settled, and whose health checks go on failing
/// while its process is up, is stopped at the deadline: after a look, in a
/// new run, and after a start.
#[tokio::test(flavor = "multi_thread")]
async fn one_unsettled_and_never_healthy_is_stopped_at_the_deadline() {
    let _g = SERIAL.lock().await;
    for how in ["a look", "a new run", "no answer", "unwell before the look"] {
        let (w, m) = looked_at(Duration::from_secs(1)).await;
        m.set_live_deadline(Duration::from_secs(5));
        let id = prowlarr();
        w.run.ill.store(true, Ordering::SeqCst);
        w.run.ill_hangs.store(how == "no answer", Ordering::SeqCst);
        let began = std::time::Instant::now();
        let change = |f: &dyn Fn(&mut Status)| {
            let status = w.run.status.lock().unwrap();
            status.as_ref().unwrap().send_modify(f);
        };
        match how {
            "a look" | "no answer" => *w.api.busy.lock().unwrap() = vec![AdapterError::Timeout],
            "a new run" => change(&|s| s.run += 1),
            _ => {
                change(&|s| s.state = State::Held);
                let snapshot = m.snapshot();
                wait_for("its row", || {
                    let s = snapshot.borrow();
                    (s.companions.iter()).any(|c| c.id == id && c.health == Health::Unhealthy)
                })
                .await;
                change(&|s| s.state = State::Running);
            }
        }
        wait_for(how, || !m.supervised(&id)).await;
        assert!(began.elapsed() >= Duration::from_secs(5), "{how}: too soon");
        assert_eq!(m.not_configured(&id), Some("unhealthy"), "{how}");
    }
}

/// Health checks that pass again late don't start the deadline anew.
#[tokio::test(flavor = "multi_thread")]
async fn a_late_recovery_gets_what_is_left_of_the_deadline() {
    let _g = SERIAL.lock().await;
    let (w, m) = looked_at(Duration::from_millis(200)).await;
    m.set_live_deadline(Duration::from_secs(10));
    w.run.ill.store(true, Ordering::SeqCst);
    *w.api.busy.lock().unwrap() = vec![AdapterError::Timeout; 1_000];
    let left = || w.api.busy.lock().unwrap().len();
    wait_for("the look", || left() < 1_000).await;
    let (began, before) = (std::time::Instant::now(), left());
    wait_for("most of the deadline", || {
        began.elapsed() >= Duration::from_secs(8)
    })
    .await;
    w.run.ill.store(false, Ordering::SeqCst);
    wait_for("it to stop", || !m.supervised(&prowlarr())).await;
    // Ten seconds would be five tries; fewer on a slow machine.
    let tries = before - left();
    assert!(tries <= 2, "{tries} tries");
}

/// Nothing is stopped under an operation that holds the companion, whatever
/// its health checks say.
#[tokio::test(flavor = "multi_thread")]
async fn one_never_healthy_is_not_stopped_under_an_operation() {
    let _g = SERIAL.lock().await;
    let (w, m) = looked_at(Duration::from_millis(200)).await;
    let id = prowlarr();
    m.set_live_deadline(Duration::from_secs(6));
    w.run.ill.store(true, Ordering::SeqCst);
    *w.api.busy.lock().unwrap() = vec![AdapterError::Timeout];
    wait_for("the look", || w.api.busy.lock().unwrap().is_empty()).await;
    let began = std::time::Instant::now();
    wait_for("half the deadline", || {
        began.elapsed() >= Duration::from_secs(3)
    })
    .await;
    // Never answered, so it holds the companion for its own deadline.
    *w.api.held.lock().unwrap() = Some(Default::default());
    let pending = m.regenerate_login(&id).await.unwrap();
    wait_for("it to stop", || {
        let before = m.busy(&id);
        let runs = m.supervised(&id);
        assert!(runs || !(before && m.busy(&id)), "stopped under it");
        !runs
    })
    .await;
    assert!(pending.finished().await.is_err());
}

/// A process that took over as the deadline passed isn't stopped for the
/// one before it: it's settled afresh.
#[tokio::test(flavor = "multi_thread")]
async fn one_replaced_at_the_deadline_is_settled_afresh() {
    let _g = SERIAL.lock().await;
    let (w, m) = looked_at(Duration::from_millis(200)).await;
    let id = prowlarr();
    let deadline = Duration::from_secs(5);
    m.set_live_deadline(deadline);
    w.api.configured.store(false, Ordering::SeqCst);
    w.run.ill.store(true, Ordering::SeqCst);
    *w.run.replaced_after.lock().unwrap() = Some((deadline, None));
    *w.api.busy.lock().unwrap() = vec![AdapterError::Timeout];
    wait_for("the replacement", || {
        w.run.replaced_after.lock().unwrap().is_none()
    })
    .await;
    wait_for("its settings", || {
        w.api.configured.load(Ordering::SeqCst) || !m.supervised(&id)
    })
    .await;
    assert!(m.supervised(&id), "stopped for the one before it");
    assert_eq!(m.not_configured(&id), None);
}

/// While its login is tried again it's shown as being checked, and as
/// healthy once it's settled.
#[tokio::test(flavor = "multi_thread")]
async fn one_whose_login_is_tried_again_is_shown_as_checked() {
    let _g = SERIAL.lock().await;
    let (w, m) = looked_at(Duration::from_millis(200)).await;
    let snapshot = m.snapshot();
    let shows = |h| {
        let s = snapshot.borrow();
        (s.companions.iter()).any(|c| c.id == prowlarr() && c.health == h)
    };
    assert!(shows(Health::Healthy));
    *w.api.busy.lock().unwrap() = vec![AdapterError::Timeout; 3];
    wait_for("the check", || shows(Health::Unknown)).await;
    wait_for("its settings", || shows(Health::Healthy)).await;
    assert!(w.api.busy.lock().unwrap().is_empty());
}

/// Its login is looked at on time, however often its state changes.
#[tokio::test(flavor = "multi_thread")]
async fn a_busy_state_never_puts_a_look_off() {
    let _g = SERIAL.lock().await;
    let (w, _m) = looked_at(Duration::from_secs(1)).await;
    w.api.login.lock().unwrap().as_mut().unwrap().0.open = Some(ReplacedLogin::None);
    wait_for("a login for everyone", || {
        if let Some(status) = &*w.run.status.lock().unwrap() {
            status.send_modify(|s| s.last_exit = s.last_exit.map_or(Some(0), |n| Some(n + 1)));
        }
        open_to(&w).is_none()
    })
    .await;
}

/// A run whose first health check failed is settled later, though nothing
/// says its state changed.
#[tokio::test(flavor = "multi_thread")]
async fn a_run_that_was_unwell_once_is_settled_later() {
    let _g = SERIAL.lock().await;
    let (w, m) = looked_at(Duration::from_millis(500)).await;
    w.api.configured.store(false, Ordering::SeqCst);
    w.run.unwell.store(true, Ordering::SeqCst);
    w.api.login.lock().unwrap().as_mut().unwrap().0.open = Some(ReplacedLogin::None);
    {
        let status = w.run.status.lock().unwrap();
        status.as_ref().unwrap().send_modify(|s| s.run += 1);
    }
    wait_for("the failed check", || !w.run.unwell.load(Ordering::SeqCst)).await;
    wait_for("its settings", || w.api.configured.load(Ordering::SeqCst)).await;
    assert_eq!(open_to(&w), None);
    let snapshot = m.snapshot();
    wait_for("its row", || {
        let s = snapshot.borrow();
        (s.companions.iter()).any(|c| c.id == prowlarr() && c.health == Health::Healthy)
    })
    .await;
}

/// What a process that has just been replaced refused isn't the new one's,
/// and a look that gets no answer ends in time: neither stops it.
#[tokio::test(flavor = "multi_thread")]
async fn a_look_counts_only_for_its_process_and_ends_in_time() {
    let _g = SERIAL.lock().await;
    let (w, m) = looked_at(Duration::from_millis(200)).await;
    let asked = || w.api.asked.load(Ordering::SeqCst);
    *w.api.replaced.lock().unwrap() = Some(w.run.clone());
    wait_for("the replacement", || {
        w.api.replaced.lock().unwrap().is_none()
    })
    .await;
    let before = asked();
    wait_for("the new process to be looked at", || asked() >= before + 2).await;
    assert!(w.run.status.lock().unwrap().is_some(), "it still runs");

    m.set_live_deadline(Duration::from_secs(3));
    let held = Arc::<tokio::sync::Notify>::default();
    *w.api.held.lock().unwrap() = Some((held.clone(), Arc::default()));
    let waited = tokio::time::timeout(Duration::from_secs(60), held.notified()).await;
    waited.expect("it wasn't looked at");
    let before = asked();
    wait_for("the next look", || asked() >= before + 2).await;
    assert!(w.run.status.lock().unwrap().is_some(), "it still runs");
    assert_eq!(m.not_configured(&prowlarr()), None);
}

/// Going back to everyone when its key can't be read, so nothing can be
/// set in it: it's stopped, not left as it was.
#[tokio::test(flavor = "multi_thread")]
async fn asking_everyone_again_without_a_readable_key_stops_it() {
    let _g = SERIAL.lock().await;
    let (w, m) = looked_at(Duration::from_secs(300)).await;
    let id = prowlarr();
    m.set_login_ask(&id, LoginAsk::NotLocal).await.unwrap();
    // Sealed for another row, so it doesn't open.
    let other = CredentialKey::new(id.clone(), Field::WebUiPassword);
    let value = credentials::generate(&w.secrets, &other).unwrap().row.value;
    let key = CredentialKey::new(id.clone(), Field::ApiKey).row_key();
    w.rows.put(&SealedRow { key, value }).unwrap();
    assert_eq!(m.set_login_ask(&id, LoginAsk::Always).await, Ok(false));
    assert!(w.run.status.lock().unwrap().is_none(), "it's stopped");
    assert_eq!(m.login_ask(&id), LoginAsk::Always);
    assert!(m.not_configured(&id).is_some());
}

/// A choice that gets no answer is answered in time itself. Lodestar's
/// login is made anew under the choice as it is.
#[tokio::test(flavor = "multi_thread")]
async fn a_choice_with_no_answer_ends_in_time_and_a_new_login_keeps_it() {
    let _g = SERIAL.lock().await;
    let (w, m) = looked_at(Duration::from_secs(300)).await;
    let id = prowlarr();
    m.set_live_deadline(Duration::from_secs(2));
    *w.api.held.lock().unwrap() = Some(Default::default());
    let set = m.set_login_ask(&id, LoginAsk::NotLocal);
    let set = tokio::time::timeout(Duration::from_secs(60), set).await;
    let failed = set.expect("it never ended").unwrap_err();
    assert_eq!(failed.code(), "login_restart_failed");

    assert_eq!(m.set_login_ask(&id, LoginAsk::NotLocal).await, Ok(true));
    let before = took(&w);
    let pending = m.regenerate_login(&id).await.unwrap();
    pending.finished().await.unwrap();
    assert_ne!(took(&w), before);
    assert_eq!(open_to(&w), Some(ReplacedLogin::Local));
}

/// Nothing is saved while the journal holds another operation, nor in a
/// container, where nothing is Lodestar's own.
#[tokio::test(flavor = "multi_thread")]
async fn no_choice_is_taken_during_an_operation_or_in_a_container() {
    use lodestar_companions::state::{self, Op, OpKind, Step};
    let _g = SERIAL.lock().await;
    let (w, m) = looked_at(Duration::from_secs(300)).await;
    let id = prowlarr();
    let whole = state::load(&w.folder()).unwrap().unwrap();
    let mut under_way = whole.clone();
    under_way.op = Some(Op {
        kind: OpKind::Remove,
        version: None,
        step: Step::Begun,
    });
    state::save(&w.folder(), &under_way).unwrap();
    let busy = m.set_login_ask(&id, LoginAsk::NotLocal).await;
    assert_eq!(busy.unwrap_err().code(), "busy");
    state::save(&w.folder(), &whole).unwrap();
    drop(m);

    // Its follower may hold the last of the manager for a moment.
    w.run.status.lock().unwrap().take();
    let contained = Mutex::new(None);
    wait_for("the companion folder's lock", || {
        *contained.lock().unwrap() = w.open(Host::this(true)).ok();
        contained.lock().unwrap().is_some()
    })
    .await;
    let m = contained.lock().unwrap().take().unwrap();
    let refused = m.set_login_ask(&id, LoginAsk::NotLocal).await;
    assert_eq!(refused.unwrap_err().code(), "not_installed");
    assert!(!w.folder().join(login_ask::LOGIN_FILE).exists());
}

/// Lodestar's login takes the place of one you made and lost the password
/// of: only when asked for, and stored before it's used.
#[tokio::test(flavor = "multi_thread")]
async fn lodestars_login_takes_the_place_of_yours_when_asked() {
    let _g = SERIAL.lock().await;
    let w = World::new();
    let id = prowlarr();
    *w.api.login.lock().unwrap() = state(LoginUser::Yours, true);
    let (m, _) = w.install().await;
    let whose = || w.rows.noted(&login_key(&id)).unwrap();
    assert_eq!((whose().as_deref(), stored(&w)), (Some("yours"), None));

    // Refused by the companion: yours stays.
    *w.api.answers.lock().unwrap() = vec![AdapterError::Refused("host_settings_refused")];
    let pending = m.use_own_login(&id).await.unwrap();
    assert!(pending.finished().await.is_err());
    assert_eq!((whose().as_deref(), took(&w)), (Some("yours"), None));
    assert_eq!(stored(&w), None, "nothing to show for it");

    let pending = m.use_own_login(&id).await.unwrap();
    pending.finished().await.unwrap();
    assert_eq!(whose().as_deref(), Some("lodestar"));
    assert!(stored(&w).is_some());
    assert_eq!(took(&w), stored(&w));
    let user = w.api.login.lock().unwrap().as_ref().unwrap().0.user;
    assert_eq!(user, LoginUser::Lodestar);
}

// ─── 2. Localhost binding ───────────────────────────────────────────────

fn port_name(s: &str) -> PortName {
    PortName::parse(s).unwrap_or_else(|e| panic!("{e:?}"))
}

/// A container service for `id`, with the folders the golden tests use.
fn service(route: ComposeRoute, publish: Vec<Publish>) -> ServiceInput {
    let path = |s: &str| {
        lodestar_companions::inputs::HostPath::parse(s).unwrap_or_else(|e| panic!("{e:?}"))
    };
    ServiceInput {
        puid: Puid::new(99).unwrap_or_else(|e| panic!("{e:?}")),
        pgid: Pgid::new(100).unwrap_or_else(|e| panic!("{e:?}")),
        network: NetworkName::parse("lodestar").unwrap_or_else(|e| panic!("{e:?}")),
        route,
        paths: Paths {
            config: Some(path("/mnt/user/appdata/companion")),
            downloads: None,
        },
        publish,
        data: DataFolders::new("/mnt/cache/appdata/lodestar").unwrap_or_else(|e| panic!("{e:?}")),
        taken: Vec::new(),
        files: Vec::new(),
        gluetun_paths: None,
    }
}

fn publish(port: &str, bind: Bind, host_port: u16) -> Publish {
    Publish {
        port: port_name(port),
        bind,
        host_port: PortNumber::new(host_port).unwrap_or_else(|e| panic!("{e:?}")),
    }
}

/// A managed companion is reached on 127.0.0.1 at its catalogue port, and
/// its config file binds it there before its first start, over whatever
/// an existing file said. In a container every port stays on the
/// internal network unless you publish it: on 127.0.0.1, or on every
/// address only when you ask for that. Only a download client has a peer
/// port, and a peer port is never put on loopback.
#[tokio::test(flavor = "multi_thread")]
async fn managed_companions_bind_to_loopback() {
    let _g = SERIAL.lock().await;
    let w = World::new();
    let (_m, l) = w.install().await;
    let webui = test_catalogue()
        .get("prowlarr")
        .and_then(|e| e.port("webui"))
        .map(|p| p.number)
        .unwrap_or_else(|| panic!("no webui port"));
    assert_eq!(l.target, Target::Loopback(webui));
    let home = l
        .args
        .iter()
        .find_map(|a| a.to_str().and_then(|s| s.strip_prefix("-data=")))
        .map(PathBuf::from)
        .unwrap_or_else(|| panic!("no -data= in {:?}", l.args));
    let conf = std::fs::read_to_string(home.join("config.xml")).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(conf.matches("<BindAddress>").count(), 1, "{conf}");
    assert!(
        conf.contains("<BindAddress>127.0.0.1</BindAddress>"),
        "{conf}"
    );

    // Over files that bound every address.
    let key = Secret::new("0123456789abcdef0123456789abcdef");
    let (p, _) = config_files::prowlarr_config(
        Some("<Config><BindAddress>*</BindAddress><Port>9696</Port></Config>"),
        &key,
        LoginAsk::Always,
    )
    .unwrap_or_else(|e| panic!("{e:?}"));
    assert!(p.expose().contains("<BindAddress>127.0.0.1</BindAddress>"));
    assert!(!p.expose().contains("<BindAddress>*"));
    let q = config_files::qbittorrent_conf(
        Some("[Preferences]\nWebUI\\Address=0.0.0.0\nWebUI\\Port=8080\n"),
        &Username::parse("lodestar").unwrap_or_else(|e| panic!("{e:?}")),
        &PasswordHash::new(&Secret::new("pw")).unwrap_or_else(|e| panic!("{e:?}")),
    )
    .unwrap_or_else(|e| panic!("{e:?}"));
    let binds: Vec<&str> = q
        .expose()
        .lines()
        .filter(|l| l.contains("WebUI\\Address"))
        .collect();
    assert_eq!(binds, ["WebUI\\Address=127.0.0.1"], "{}", q.expose());
    assert_eq!(config_files::BIND_ADDRESS, "127.0.0.1");

    // Only a download client has a published peer port, in both
    // catalogues.
    let shipped = lodestar_companions::builtin().unwrap_or_else(|e| panic!("{e:?}"));
    for c in [shipped, test_catalogue()] {
        for e in c.entries() {
            for p in &e.ports {
                if p.exposure == Exposure::P2p {
                    assert!(
                        e.needs(Need::DownloadClient),
                        "{} {}",
                        e.id,
                        p.name.as_str()
                    );
                }
            }
        }
    }

    // Containers.
    let cat = test_catalogue();
    let text = |id: &CompanionId, input: &ServiceInput| {
        compose::compose(cat, id, input).unwrap_or_else(|e| panic!("{e:?}"))
    };
    let internal = text(&prowlarr(), &service(ComposeRoute::Direct, Vec::new()));
    assert!(!internal.contains("\"ports\""), "{internal}");
    let local = text(
        &prowlarr(),
        &service(
            ComposeRoute::Direct,
            vec![publish("webui", Bind::Loopback, 9696)],
        ),
    );
    assert_eq!(
        local.matches("\"host_ip\": \"127.0.0.1\"").count(),
        1,
        "{local}"
    );
    assert_eq!(local.matches("\"published\"").count(), 1, "{local}");
    let lan = text(
        &prowlarr(),
        &service(
            ComposeRoute::Direct,
            vec![publish("webui", Bind::Lan, 9696)],
        ),
    );
    assert!(!lan.contains("\"host_ip\": \"127.0.0.1\""), "{lan}");
    assert_eq!(lan.matches("\"published\"").count(), 1, "{lan}");
    assert_eq!(
        compose::compose(
            cat,
            &qbt(),
            &ServiceInput {
                paths: Paths {
                    config: service(ComposeRoute::Direct, Vec::new()).paths.config,
                    downloads: Some(
                        lodestar_companions::inputs::HostPath::parse("/mnt/user/downloads")
                            .unwrap_or_else(|e| panic!("{e:?}")),
                    ),
                },
                ..service(
                    ComposeRoute::Direct,
                    vec![publish("p2p", Bind::Loopback, 6881)]
                )
            },
        )
        .err(),
        Some(TemplateError::P2pLoopback)
    );
    assert_eq!(
        compose::compose(
            cat,
            &prowlarr(),
            &service(ComposeRoute::Direct, vec![publish("p2p", Bind::Lan, 6881)]),
        )
        .err(),
        Some(TemplateError::UnknownPort),
        "a port the entry doesn't have"
    );
    let gluetun = CompanionId::parse("gluetun").unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(
        compose::compose(
            cat,
            &gluetun,
            &ServiceInput {
                paths: Paths::default(),
                ..service(
                    ComposeRoute::Direct,
                    vec![publish("control", Bind::Lan, 8000)]
                )
            },
        )
        .err(),
        Some(TemplateError::LanRefused),
        "gluetun's control port on your network"
    );
}

// ─── 3. Egress and the kill switch ──────────────────────────────────────

/// Natively a companion is launched on its route, never on another: direct
/// adds nothing; SOCKS5 (the VPN's proxy) puts every proxy variable in its
/// launch; a route kind with no launch form, or one the companion can't
/// follow, is refused, never run direct instead. In a container the VPN
/// path is gluetun: all of the companion's traffic goes through it, and
/// gluetun's post-rules keep it in the tunnel when the tunnel drops.
#[test]
fn a_companion_follows_its_route_and_no_other() {
    let (_tx, rx) = watch::channel(RouteState::Up);
    let pre = |kind, proxy| Prelaunch {
        route: Route {
            kind,
            state: rx.clone(),
        },
        proxy,
        interface: None,
        downloads: None,
    };
    let names = |p: &Prelaunch| {
        launch_env(p).map(|e| {
            e.into_iter()
                .map(|(k, v)| (k.as_str().to_owned(), v.to_string_lossy().into_owned()))
                .collect::<Vec<_>>()
        })
    };
    assert_eq!(
        names(&pre(RouteKind::Direct, Some(proxy()))),
        Some(Vec::new())
    );
    let socks = names(&pre(RouteKind::Socks5, Some(proxy()))).unwrap_or_default();
    let url = format!("socks5://{PROXY}");
    for var in ["ALL_PROXY", "HTTP_PROXY", "HTTPS_PROXY"] {
        assert!(
            socks.contains(&(var.to_owned(), url.clone())),
            "{var}: {socks:?}"
        );
    }
    let bypass: Vec<&str> = socks
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("no_proxy"))
        .map(|(_, v)| v.as_str())
        .collect();
    assert!(!bypass.is_empty());
    for v in bypass {
        assert!(
            v.split(',')
                .all(|h| ["localhost", "127.0.0.1", "::1", "[::1]"].contains(&h)),
            "only loopback bypasses the proxy: {v}"
        );
    }
    // A SOCKS5 route without its proxy, and routes with no launch form.
    for (kind, proxy) in [
        (RouteKind::Socks5, None),
        (RouteKind::Interface, None),
        (RouteKind::BindAddress, None),
    ] {
        assert_eq!(names(&pre(kind, proxy)), None, "{kind:?}");
    }
    // X-vpn-companions: an interface route with its name needs nothing in
    // the environment (the binding is in the companion's own config).
    let mut bound = pre(RouteKind::Interface, None);
    bound.interface = Some(lodestar_companions::configure::InterfaceName::parse("wg0").unwrap());
    assert_eq!(names(&bound), Some(Vec::new()));
    // Who can follow what; never direct instead.
    assert_eq!(
        egress::decide(Follows::of(&prowlarr()), RouteKind::Socks5),
        Ok(Decision::Follow(RouteKind::Socks5))
    );
    assert_eq!(
        egress::decide(Follows::of(&qbt()), RouteKind::Socks5),
        Err(GateError::CantFollow(RouteKind::Socks5))
    );
    assert_eq!(
        egress::decide(Follows::of(&prowlarr()), RouteKind::Direct),
        Ok(Decision::Direct)
    );
    // Containers.
    let cat = test_catalogue();
    let vpn = compose::compose(
        cat,
        &prowlarr(),
        &service(ComposeRoute::Gluetun, Vec::new()),
    )
    .unwrap_or_else(|e| panic!("{e:?}"));
    assert!(
        vpn.contains("\"network_mode\": \"service:gluetun\""),
        "{vpn}"
    );
    assert!(vpn.contains("\"gluetun-post-rules\""), "{vpn}");
    let direct = compose::compose(cat, &prowlarr(), &service(ComposeRoute::Direct, Vec::new()))
        .unwrap_or_else(|e| panic!("{e:?}"));
    assert!(!direct.contains("network_mode"), "{direct}");
}

/// The kill switch, against the installed program: on the VPN's SOCKS5
/// route it isn't started while the route is down, starts on the proxy
/// once it's up, is stopped the moment it goes down, and is held when its
/// route can't be read any more.
#[tokio::test(flavor = "multi_thread")]
async fn the_kill_switch_stops_a_companion_whose_vpn_route_is_down() {
    let _g = SERIAL.lock().await;
    let w = World::new();
    let (_m, l) = w.install().await;
    assert!(
        reads_proxy_env(&l.executable),
        "the test companion takes no proxy"
    );
    let port = free_port();
    let (tx, r) = route(
        RouteKind::Socks5,
        RouteState::Down(DownReason::ProxyUnreachable),
    );
    let (mut sup, sb, gated) = run_installed(w.data(), &l, r, Some(proxy()), port, &[]).await;
    let gated = gated.unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(gated.decision, Decision::Follow(RouteKind::Socks5));
    let id = prowlarr();
    let mut st = sup.status(&id).unwrap_or_else(|| panic!("not supervised"));
    // Not one instant but a whole start: a direct companion added after it
    // to the same supervisor starts and answers, and the gated one still
    // hasn't started.
    let control_port = free_port();
    let _control = control(w.data(), &sb, &mut sup, control_port);
    until("the direct control companion answers", || {
        answers(control_port)
    })
    .await;
    let now = *st.borrow();
    assert_eq!(now.state, State::Held, "{now:?}");
    assert_eq!(
        (now.run, now.up),
        (0, false),
        "started with the tunnel down"
    );
    assert_eq!(recorded_pid(w.data()), None, "started with the tunnel down");
    assert!(!answers(port));

    let _ = tx.send(RouteState::Up);
    wait_state(&mut st, State::Running).await;
    until("it answers", || answers(port)).await;
    let ring = sup.logs(&id).unwrap_or_else(|| panic!("no logs"));
    assert_eq!(
        line(&ring, "PROXY ").await,
        format!("PROXY socks5://{PROXY}")
    );
    assert!(recorded_pid(w.data()).is_some());

    let _ = tx.send(RouteState::Down(DownReason::ProxyUnreachable));
    wait_state(&mut st, State::Held).await;
    until("it stopped", || {
        !answers(port) && recorded_pid(w.data()).is_none()
    })
    .await;

    // Up again, then nothing to read the route from: down.
    let _ = tx.send(RouteState::Up);
    wait_state(&mut st, State::Running).await;
    until("it answers again", || answers(port)).await;
    drop(tx);
    wait_state(&mut st, State::Held).await;
    until("it stopped again", || !answers(port)).await;
    drop(gated);
    sup.shutdown().await;
}

// ─── 4. Needs setup ─────────────────────────────────────────────────────

/// Whether a requirement is met by what the manager's snapshot holds: a
/// healthy companion that meets it. The pipeline's own reading of the
/// snapshot (`crates/pipeline/src/requires.rs`, its `tests/requires.rs`)
/// holds the plugin while this is false.
fn met(req: &requires::Requirement, snap: &lodestar_companions::manager::Snapshot) -> bool {
    req.companions(Some(test_catalogue())).iter().any(|id| {
        snap.companions
            .iter()
            .any(|p| p.id.as_str() == *id && p.health == Health::Healthy)
    })
}

struct NoHttp;

impl GuardedHttp for NoHttp {
    fn send<'a>(
        &'a self,
        _: ProbeRequest<'a>,
    ) -> BoxFuture<'a, Result<ProbeResponse, AdapterError>> {
        Box::pin(async { Err(AdapterError::Refused("gate")) })
    }
}

struct OneRoute(Option<Prelaunch>);

impl Routes for OneRoute {
    fn route<'a>(&'a self, _: &'a CompanionId) -> BoxFuture<'a, Option<Prelaunch>> {
        let r = self.0.clone();
        Box::pin(async move { r })
    }
}

/// The Prowlarr source needs Prowlarr. While it's missing the requirement
/// is unmet and Prowlarr is the one suggested ("Needs Prowlarr · Set
/// up"). A companion whose route isn't set up is never started, by the
/// real runner, and an install that can't start it leaves nothing, so the
/// source still waits. Installed and healthy it's met; removed, unmet
/// again.
#[tokio::test(flavor = "multi_thread")]
async fn a_missing_or_unset_companion_needs_setup_and_is_not_started() {
    let _g = SERIAL.lock().await;
    let req = requires::requirement("prowlarr").unwrap_or_else(|| panic!("no requirement"));
    assert_eq!(req.suggest, "prowlarr");
    let w = World::new();
    let m = w.manager(Net::serving(artifact().to_vec()));
    assert!(!met(&req, &m.snapshot().borrow()));

    // An install whose start is refused that way is undone.
    *w.run.refuse.lock().unwrap_or_else(|e| e.into_inner()) = Some("no_route");
    let got = m.install(&token()).await;
    assert!(
        matches!(
            got,
            Err(ManagerError::Step {
                code: "no_route",
                ..
            })
        ),
        "{got:?}"
    );
    assert!(!w.folder().join(VERSION).exists(), "left installed");
    assert!(w.rows.rows().is_empty(), "left its credential");
    assert!(!met(&req, &m.snapshot().borrow()));

    *w.run.refuse.lock().unwrap_or_else(|e| e.into_inner()) = None;
    m.install(&token())
        .await
        .unwrap_or_else(|e| panic!("{e:?}"));
    assert!(met(&req, &m.snapshot().borrow()));

    // The real runner, with the program installed, with no route and with a SOCKS5 route whose proxy
    // isn't known: refused before anything is spawned.
    let l = w.run.launched();
    assert!(l.executable.is_file());
    let launched = || Launch {
        prepare: None,
        id: prowlarr(),
        executable: l.executable.clone(),
        install: l.install.clone(),
        args: args_for("fake_companion"),
        target: Target::Loopback(PortNumber::new(free_port()).unwrap_or_else(|e| panic!("{e:?}"))),
        secrets: Vec::new(),
    };
    let (_tx, rx) = watch::channel(RouteState::Up);
    for (routes, code) in [
        (OneRoute(None), "no_route"),
        (
            OneRoute(Some(Prelaunch {
                route: Route {
                    kind: RouteKind::Socks5,
                    state: rx.clone(),
                },
                proxy: None,
                interface: None,
                downloads: None,
            })),
            "route_not_expressible",
        ),
    ] {
        let sb = sandbox();
        let sup = Supervisor::new(w.data().to_owned(), sb.hook(), Timings::default())
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let s = Supervised::new(
            w.data().to_owned(),
            sup,
            sb,
            Arc::new(NoHttp),
            Arc::new(routes),
            None,
        );
        assert_eq!(s.start(launched()).await, Err(code));
        assert!(s.status(&prowlarr()).is_none(), "{code}: supervised");
        assert_eq!(recorded_pid(w.data()), None, "{code}: spawned");
    }

    m.remove(&prowlarr())
        .await
        .unwrap_or_else(|e| panic!("{e:?}"));
    assert!(!met(&req, &m.snapshot().borrow()));
}

// ─── 5. Credentials ─────────────────────────────────────────────────────

fn holds(hay: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && hay.windows(needle.len()).any(|w| w == needle)
}

/// The API key the install generated is sealed in its `settings` row,
/// under its own context, and appears in plain text only in the
/// companion's own config file (0600 on Unix), which the companion needs.
/// It never reaches a log event, the journal or any other file, the
/// companion's log ring (when the companion prints it), a compose file,
/// or the `Debug` of anything the API reads.
#[tokio::test(flavor = "multi_thread")]
async fn credentials_are_sealed_and_never_shown() {
    let _g = SERIAL.lock().await;
    let log = captured();
    let w = World::new();
    let (m, l) = w.install().await;
    let key = w.api_key();
    let k = key.expose().to_owned();
    assert_eq!(k.len(), 32);
    assert!(k.bytes().all(|b| b.is_ascii_hexdigit()));

    // Sealed, and only under its own row's context.
    let rows = w.rows.rows();
    let own = CredentialKey::new(prowlarr(), Field::ApiKey);
    assert_eq!(
        rows.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(),
        [own.row_key().as_str()]
    );
    for (name, sealed) in &rows {
        assert!(
            !holds(sealed.as_bytes(), k.as_bytes()),
            "{name} holds it in clear"
        );
        assert!(
            credentials::open(
                &w.secrets,
                &CredentialKey::new(qbt(), Field::WebUiPassword),
                sealed
            )
            .is_err(),
            "{name} opens as another companion's credential"
        );
    }

    // On disk: only the companion's own config file.
    let install = w.folder().join(VERSION);
    let mut found = Vec::new();
    for rel in tree(w.data()) {
        let p = w.data().join(&rel);
        if !p.is_file() || p.starts_with(&install) {
            // The installed program is the archive's bytes, made before
            // the key existed.
            continue;
        }
        if holds(&std::fs::read(&p).unwrap_or_default(), k.as_bytes()) {
            found.push(rel);
        }
    }
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].ends_with("/config.xml"), "{found:?}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(w.data().join(&found[0]))
            .map(|m| m.permissions().mode() & 0o777)
            .unwrap_or(0);
        assert_eq!(mode, 0o600, "config.xml is {mode:o}");
    }

    // The log events the install wrote.
    let lines = log.0.lock().unwrap_or_else(|e| e.into_inner()).clone();
    assert!(
        lines.iter().any(|l| l.starts_with("companions.installed")),
        "the capture saw no install: {lines:?}"
    );
    for l in &lines {
        assert!(!l.contains(&k), "a log event carries it: {l}");
    }

    // What the API and the CLI read.
    for shown in [
        format!("{:?}", m.removal(&prowlarr())),
        format!("{:?}", *m.snapshot().borrow()),
        format!("{:?}", l.secrets),
        format!("{:?}", w.rows.rows()),
        // Compose takes no credential at all (`ServiceInput` has no field
        // for one); this keeps it that way.
        compose::compose(
            test_catalogue(),
            &prowlarr(),
            &service(ComposeRoute::Gluetun, Vec::new()),
        )
        .unwrap_or_else(|e| panic!("{e:?}")),
    ] {
        assert!(!shown.contains(&k), "{shown}");
    }

    // The companion prints its own key: its log ring never holds it.
    let conf = found[0].clone();
    let port = free_port();
    let (_tx, r) = route(RouteKind::Direct, RouteState::Up);
    let (sup, _sb, gated) = run_installed(
        w.data(),
        &l,
        r,
        None,
        port,
        &[("FAKE_CONFIG", w.data().join(&conf).into_os_string())],
    )
    .await;
    let gated = gated.unwrap_or_else(|e| panic!("{e}"));
    let ring = sup.logs(&prowlarr()).unwrap_or_else(|| panic!("no logs"));
    let shown = line(&ring, "KEY ").await;
    assert!(!shown.contains(&k), "{shown}");
    assert_ne!(
        shown, "KEY unreadable",
        "the companion couldn't read its config"
    );
    assert_ne!(shown, "KEY ", "the companion printed nothing");
    for l in ring.lines() {
        assert!(!l.contains(&k), "{l}");
    }
    drop(gated);
    sup.shutdown().await;
    // Nor did any log event while it ran and stopped.
    for l in log.0.lock().unwrap_or_else(|e| e.into_inner()).iter() {
        assert!(!l.contains(&k), "a log event carries it: {l}");
    }
}

// ─── 6. Orphans and uninstall ───────────────────────────────────────────

/// Whether `pid` is still the program recorded for it.
fn alive(pid: u32, exe: &Path) -> bool {
    pidfile::identity(pid).is_some_and(|(_, e)| {
        let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_owned());
        canon(&e) == canon(exe)
    })
}

/// Kills what the orphan test started if it fails part-way, so no process
/// outlives it or keeps its folder open on Windows.
struct Reap {
    work: Option<std::process::Child>,
    pid: Option<u32>,
    exe: PathBuf,
}

impl Drop for Reap {
    fn drop(&mut self) {
        if let Some(mut w) = self.work.take() {
            let _ = w.kill();
            let _ = w.wait();
        }
        let Some(pid) = self.pid.filter(|p| alive(*p, &self.exe)) else {
            return;
        };
        #[cfg(unix)]
        if let Some(p) = rustix::process::Pid::from_raw(pid as i32) {
            let _ = rustix::process::kill_process(p, rustix::process::Signal::KILL);
        }
        #[cfg(windows)]
        let _ = std::process::Command::new("taskkill")
            .args(["/F", "/PID", &pid.to_string()])
            .output();
    }
}

/// An earlier run's work child is killed outright, which leaves its
/// companion running. The next start's supervisor kills it before
/// anything starts. Then an uninstall removes exactly what it listed, and
/// nothing of the companion is left under the data folder.
#[tokio::test(flavor = "multi_thread")]
async fn an_orphan_is_killed_at_start_and_an_uninstall_leaves_nothing() {
    let _g = SERIAL.lock().await;
    let w = World::new();
    let (m, l) = w.install().await;
    let mut guard = Reap {
        work: None,
        pid: None,
        exe: l.executable.clone(),
    };
    let work = std::process::Command::new(me())
        .args(args_for("fake_companion"))
        .env("FAKE_MODE", "work")
        .env("FAKE_DATA", w.data())
        .env("FAKE_EXE", &l.executable)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap_or_else(|e| panic!("{e}"));
    guard.work = Some(work);
    let mut pid = None;
    until("the earlier run's companion", || {
        pid = recorded_pid(w.data()).filter(|p| alive(*p, &l.executable));
        pid.is_some()
    })
    .await;
    let pid = pid.unwrap_or_default();
    guard.pid = Some(pid);
    if let Some(mut work) = guard.work.take() {
        let _ = work.kill();
        let _ = work.wait();
    }
    assert!(
        alive(pid, &l.executable),
        "the companion died with its parent"
    );

    let sup = Supervisor::new(w.data().to_owned(), Arc::new(NoHook), Timings::default())
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(sup.orphans.killed, 1, "{:?}", sup.orphans);
    until("the orphan is gone", || !alive(pid, &l.executable)).await;
    assert_eq!(recorded_pid(w.data()), None);
    sup.shutdown().await;

    let removal = m.removal(&prowlarr()).unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(removal.folder, w.folder());
    // Every credential field it could have, whichever it has.
    assert!(
        removal
            .rows
            .contains(&CredentialKey::new(prowlarr(), Field::ApiKey).row_key())
    );
    assert!(
        removal
            .rows
            .iter()
            .all(|r| r.starts_with("companions.prowlarr.secret.")
                || *r == lodestar_companions::guided::folders_key(&prowlarr())
                || *r == lodestar_companions::guided::downloads_key(&prowlarr())
                || *r == login_key(&prowlarr())
                || *r == login_changed_key(&prowlarr())
                || *r == login_set_key(&prowlarr())),
        "{:?}",
        removal.rows
    );
    assert_eq!(
        m.remove(&prowlarr())
            .await
            .unwrap_or_else(|e| panic!("{e:?}")),
        removal
    );
    assert!(!w.folder().exists());
    assert!(w.rows.rows().is_empty());
    assert!(m.snapshot().borrow().companions.is_empty());
    let left: Vec<String> = tree(w.data())
        .into_iter()
        .filter(|p| p.to_ascii_lowercase().contains("prowlarr"))
        .collect();
    assert!(left.is_empty(), "left behind: {left:?}");
}

// ─── 7. Install smoke ───────────────────────────────────────────────────

/// The install smoke, on every platform CI runs: the offer shows what
/// will be installed; the install puts the archive's program, byte for
/// byte, in its version folder with a clean journal; the installed
/// program runs under the real supervisor and sandbox on the direct
/// route and answers on 127.0.0.1; and the removal takes it all away.
#[tokio::test(flavor = "multi_thread")]
async fn install_smoke_installs_checks_runs_and_removes_the_test_companion() {
    let _g = SERIAL.lock().await;
    let w = World::new();
    let m = w.manager(Net::serving(artifact().to_vec()));
    let offer = m.offer(&prowlarr()).unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(offer.version.as_str(), VERSION);
    assert_eq!(offer.sha256, sha_of(artifact()));
    assert_eq!(offer.size, artifact().len() as u64);
    assert_eq!(offer.licence, "GPL-3.0-only");
    assert_eq!(offer.replaces, None);
    m.install(&token())
        .await
        .unwrap_or_else(|e| panic!("{e:?}"));
    let l = w.run.launched();

    // Checked: what runs is the archive's program, in its version folder.
    assert_eq!(l.install, w.folder().join(VERSION));
    assert!(l.executable.starts_with(&l.install));
    let installed = std::fs::read(&l.executable).unwrap_or_else(|e| panic!("{e}"));
    let original = std::fs::read(me()).unwrap_or_else(|e| panic!("{e}"));
    assert!(
        installed == original,
        "the installed program isn't the archive's"
    );
    let rec = lodestar_companions::state::load(&w.folder())
        .unwrap_or_else(|e| panic!("{e:?}"))
        .unwrap_or_else(|| panic!("no journal"));
    assert_eq!(rec.op, None, "the journal isn't clean");
    assert_eq!(rec.installed.as_ref().map(Version::as_str), Some(VERSION));
    assert!(w.api.configured.load(Ordering::SeqCst));
    let snap = m.snapshot().borrow().clone();
    assert_eq!(snap.companions.len(), 1);
    assert_eq!(snap.companions[0].health, Health::Healthy);
    assert!(
        tree(&fetch::folder(w.data())).is_empty(),
        "the download was left"
    );

    // Run: the installed bytes, under the real supervisor and sandbox.
    let port = free_port();
    let (_tx, r) = route(RouteKind::Direct, RouteState::Up);
    let (sup, _sb, gated) = run_installed(w.data(), &l, r, None, port, &[]).await;
    let gated = gated.unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(gated.decision, Decision::Direct);
    let mut st = sup
        .status(&prowlarr())
        .unwrap_or_else(|| panic!("not supervised"));
    wait_state(&mut st, State::Running).await;
    until("it answers on 127.0.0.1", || answers(port)).await;
    let ring = sup.logs(&prowlarr()).unwrap_or_else(|| panic!("no logs"));
    assert_eq!(line(&ring, "PROXY ").await, "PROXY none");
    drop(gated);
    sup.shutdown().await;
    until("it stopped", || !answers(port)).await;

    // Removed.
    m.remove(&prowlarr())
        .await
        .unwrap_or_else(|e| panic!("{e:?}"));
    assert!(!w.folder().exists());
    assert!(w.rows.rows().is_empty());
    assert!(m.snapshot().borrow().companions.is_empty());
}

// ─── 8. No catalogue override in a release ──────────────────────────────

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn source(rel: &str) -> String {
    std::fs::read_to_string(root().join(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"))
}

/// Whether the item starting `at` in `src` carries the test-only cfg.
fn test_only(src: &str, item: &str) -> bool {
    let Some(at) = src.find(item) else {
        panic!("{item} is gone; update the gate");
    };
    // The lines above the item's own line.
    let above = &src[..src[..at].rfind('\n').unwrap_or(0)];
    above
        .lines()
        .rev()
        .take_while(|l| {
            let t = l.trim_start();
            t.starts_with("#[") || t.starts_with("///")
        })
        .any(|l| l.trim() == "#[cfg(any(test, feature = \"testing\"))]")
}

/// A release build reads only the compiled-in catalogue: the only
/// constructor without the test-only `testing` feature is `builtin`, over
/// `include_str!`; nothing in the catalogue module reads a file or the
/// environment; the other ways in (another catalogue, a download from
/// anything but the guarded client, the fault points) are test-only; no
/// crate's normal dependency or feature turns `testing` on; and the
/// release workflow, the container image and the MSI build the binary with
/// only its `web` feature.
#[test]
fn a_release_build_has_no_catalogue_override() {
    let cat = source("crates/companions/src/catalogue.rs");
    assert!(cat.contains(r#"const BUILTIN_JSON: &str = include_str!("../data/catalogue.json");"#));
    assert!(test_only(&cat, "pub fn from_json("));
    for read in [
        "std::env",
        "env::var",
        "fs::read",
        "File::open",
        "OpenOptions",
        "include_bytes!",
    ] {
        assert!(!cat.contains(read), "catalogue.rs uses {read}");
    }
    let ctors: Vec<&str> = cat
        .lines()
        .filter(|l| l.trim_start().starts_with("pub fn") && l.contains("Catalogue"))
        .map(str::trim)
        .collect();
    assert_eq!(
        ctors,
        [
            "pub fn builtin() -> Result<&'static Catalogue, &'static CatalogueError> {",
            "pub fn from_json(json: &str) -> Result<Catalogue, CatalogueError> {",
        ],
        "a new way to make a catalogue: gate it"
    );
    let manager = source("crates/companions/src/manager.rs");
    assert!(test_only(&manager, "pub fn any("));
    assert!(test_only(&manager, "pub enum Fault {"));
    let fetch = source("crates/companions/src/fetch.rs");
    assert!(test_only(&fetch, "pub async fn fetch_from("));
    assert!(test_only(&fetch, "pub async fn fetch_limited("));

    // No shipped dependency or feature turns `testing` on.
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let out = std::process::Command::new(cargo)
        .args([
            "metadata",
            "--format-version",
            "1",
            "--no-deps",
            "--offline",
        ])
        .current_dir(root())
        .output()
        .unwrap_or_else(|e| panic!("cargo metadata: {e}"));
    assert!(
        out.status.success(),
        "cargo metadata: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let meta: serde_json::Value =
        serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}"));
    let members: Vec<&str> = meta["workspace_members"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| m.as_str())
        .collect();
    let mut checked = 0;
    for p in meta["packages"].as_array().into_iter().flatten() {
        if !members.contains(&p["id"].as_str().unwrap_or_default()) {
            continue;
        }
        let name = p["name"].as_str().unwrap_or_default();
        for d in p["dependencies"].as_array().into_iter().flatten() {
            if d["name"] != "lodestar-companions" || d["kind"] == "dev" {
                continue;
            }
            checked += 1;
            let features: Vec<&str> = d["features"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|f| f.as_str())
                .collect();
            assert!(!features.contains(&"testing"), "{name} turns it on");
        }
        for (feature, turns_on) in p["features"].as_object().into_iter().flatten() {
            for t in turns_on.as_array().into_iter().flatten() {
                let t = t.as_str().unwrap_or_default();
                assert!(
                    !(t.starts_with("lodestar-companions") && t.ends_with("/testing")),
                    "{name}'s feature {feature} turns it on"
                );
            }
        }
    }
    assert!(
        checked >= 2,
        "found only {checked} crates using lodestar-companions"
    );

    // Every place a shipped binary is built: the release workflow, the
    // container image and the MSI.
    for file in [
        ".github/workflows/release.yml",
        "packaging/docker/Dockerfile",
        "packaging/windows/build-msi.ps1",
    ] {
        let text = source(file);
        assert!(!text.contains("--all-features"), "{file}");
        assert!(!text.contains("lodestar-companions/testing"), "{file}");
        let builds: Vec<&str> = text
            .lines()
            .filter(|l| l.contains("-p lodestar ") || l.contains("--package lodestar "))
            // `cargo wix … --no-build` packages the binary built above.
            .filter(|l| !l.contains("--no-build"))
            .collect();
        assert!(
            !builds.is_empty(),
            "no build line in {file}; update the gate"
        );
        for l in builds {
            assert!(
                l.contains("--no-default-features --features web") && !l.contains("testing"),
                "{file}: {l}"
            );
        }
    }
    // Nothing shipped knows about the test catalogue.
    for dir in std::fs::read_dir(root().join("crates"))
        .into_iter()
        .flatten()
        .flatten()
    {
        let src = dir.path().join("src");
        for rel in tree(&src) {
            let text = std::fs::read_to_string(src.join(&rel)).unwrap_or_default();
            assert!(!text.contains("test-catalogue"), "{}/{rel}", src.display());
        }
    }
}
