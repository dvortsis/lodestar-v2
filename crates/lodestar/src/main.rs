//! The `lodestar` binary (architecture §11): `serve` (the default) runs the
//! crawler with its status page and metrics; `healthcheck` probes a
//! running instance for Docker's `HEALTHCHECK`. Arguments are parsed in
//! `cli`, which also runs the maintenance commands.

#[cfg(unix)]
mod allocator;
mod cli;
mod cluster;
mod companion_wiring;
mod companions;
mod config;
mod data_dir;
mod filter_clock;
mod filter_load;
mod fixture;
mod floor;
mod fsdetect;
mod http;
mod insights;
mod logging;
mod memstats;
mod metrics;
mod net_watch;
mod notify_dispatch;
mod ops;
mod percolator;
mod privdrop;
mod serve;
mod services;
mod settings;
mod storage;
mod subscriptions;
mod system;
#[cfg(test)]
mod test_log;
mod text;
mod thp;
mod torrent_cache;
mod update;
mod upload;
mod watch;
mod web;
#[cfg(test)]
mod web_build;
mod windows;
mod worker;

use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use crate::cli::Command;
use crate::config::Config;
use crate::services::{BoxError, Services};

// musl's allocator is a severe bottleneck for multithreaded Rust (§11).
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn main() -> ExitCode {
    // Every store this process opens holds its pair records under its
    // data folder's key, never the development key (X-pair-keys).
    lodestar_store::pair_key::require_install();
    // A copy started by Restart now that fails waits for Enter on its
    // console, so its window doesn't close unread (X-win-restart-followups-2).
    // Read first, before anything runs: a bad config fails early.
    let relaunched = system::Restart::global().relaunched();
    system::restart::hold_if_relaunch_failed(relaunched, run())
}

fn run() -> ExitCode {
    // Started as the companion launcher (CMP-4b): apply the limits and
    // exec the companion before anything reads arguments, config or
    // logging. Returns only on failure. Linux only.
    #[cfg(target_os = "linux")]
    if let Some(code) = lodestar_companions::supervise::limits::launcher_main() {
        std::process::exit(code);
    }
    // Before any thread or arena growth; the `--child` inherits it (X-thp-off).
    thp::apply();
    if let Some(code) = windows::hook() {
        return code;
    }
    let cli = cli::parse();
    let config_path = cli.config;
    let command = cli.command.unwrap_or(Command::Serve {
        fixture: None,
        fixture_variant: None,
        child: false,
    });
    // Root is dropped first: before the config file (in the data directory)
    // is read, any socket is bound or any thread is spawned. Every command
    // that touches the data directory runs as the target account, so a
    // backup, rollback or vacuum never leaves root-owned files there; none
    // needs root. `stats` and `healthcheck` only read. `lists` prints a
    // built-in table and touches nothing, so it runs as started.
    let scope = match command {
        // `fixture::serve` drops it for the fixture's own folder, once it
        // has checked that folder; the data directory is never touched.
        // A stray `--fixture-variant` is refused below, before anything is
        // touched.
        Command::Serve {
            fixture: Some(_), ..
        }
        | Command::Serve {
            fixture_variant: Some(_),
            ..
        } => None,
        Command::Serve { fixture: None, .. }
        | Command::ImportBitmagnet(_)
        | Command::Import(_)
        | Command::Backup(_)
        | Command::Rollback(_)
        | Command::Vacuum
        | Command::Reindex
        | Command::ResetPairRecords { .. }
        | Command::Rollup(_)
        | Command::Companion(_)
        | Command::Settings(_) => Some(privdrop::Scope::DataDir),
        Command::Worker(_) => Some(privdrop::Scope::WorkerDir),
        Command::Healthcheck | Command::Stats(_) => Some(privdrop::Scope::ProcessOnly),
        Command::Lists => None,
        // Windows only, where there's no PUID/PGID drop; it reads no config.
        Command::UpdateHelper(_) => None,
    };
    // `lodestar worker --data <dir>`: that folder is the one to own, through
    // the same checks as LODESTAR_DATA_DIR (it's passed to the drop as that
    // variable); `prepare` refuses what can't be checked the same way.
    let worker_data = match &command {
        Command::Worker(a) => {
            // X-vpn-logs: its config's crawl interface refusal names the
            // worker's own config.toml, not a value saved in the app.
            config::load_for_worker();
            match cli::worker::prepare(a) {
                Ok(d) => d,
                Err(code) => return code,
            }
        }
        _ => None,
    };
    let env = |k: &str| match (k, &worker_data) {
        ("LODESTAR_DATA_DIR", Some(d)) => Some(d.clone()),
        _ => std::env::var(k).ok(),
    };
    let dropped = match scope.map(|s| privdrop::run(s, env)) {
        Some(Ok(report)) => report,
        Some(Err(e)) => {
            cli::util::say(format_args!("PUID/PGID: {e}"));
            return ExitCode::FAILURE;
        }
        None => privdrop::Report::default(),
    };
    // Hand-run `serve` and `healthcheck`: the service's folder only once
    // it's found private, as for every other command (S8-07).
    // On Windows this is never the service (its start returned from
    // `windows::hook`), so the web UI defaults to this PC only.
    let load = |path: Option<PathBuf>| {
        cli::load_serve_config(
            path.as_deref(),
            &cli::Install::here(),
            |k| std::env::var(k).ok(),
            cli::check_this_service_dir,
        )
        .map(|mut config| {
            if cfg!(windows) {
                config.local_only_by_default();
            }
            config
        })
    };
    match command {
        Command::Lists => {
            for e in subscriptions::CATALOG {
                println!(
                    "{}\n  {} ({})\n  {}\n  {}\n",
                    e.key,
                    e.name,
                    e.format.as_str(),
                    e.url,
                    e.about
                );
            }
            ExitCode::SUCCESS
        }
        Command::Healthcheck => match load(config_path) {
            Ok(config) => match healthcheck(system::address::health_bind(&config)) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("unhealthy: {e}");
                    ExitCode::FAILURE
                }
            },
            Err(e) => cli::report(&e),
        },
        Command::Serve {
            fixture: Some(dir),
            fixture_variant,
            ..
        } => fixture::serve(dir, fixture_variant, config_path.as_deref()),
        // `--fixture-variant` needs `--fixture` (clap refuses it without),
        // and plain `serve` never takes one even if a parse let it through.
        Command::Serve {
            fixture: None,
            fixture_variant: Some(_),
            ..
        } => {
            eprintln!("lodestar serve: --fixture-variant needs --fixture");
            ExitCode::from(2)
        }
        Command::Serve {
            fixture: None,
            fixture_variant: None,
            child,
        } => {
            // The worker's crawl interface variable, which `serve` doesn't
            // read: refused before anything is read or bound (X-vpn-serve-env).
            if let Err(e) = config::refuse_worker_interface(|k| std::env::var_os(k)) {
                return cli::report(&cli::LoadError::Config(e));
            }
            // The folder an implicit config.toml is read from is checked
            // ahead of that read, as the data folder is below.
            #[cfg(unix)]
            if let Err(e) = cli::check_implicit_dir(
                config_path.as_deref(),
                |k| std::env::var(k).ok(),
                cli::Install::here().working.as_deref(),
                data_dir::Prepare::Serve,
            ) {
                return serve_folder_stopped(e);
            }
            let config = match load(config_path.clone()) {
                Ok(c) => c,
                Err(e) => return cli::report_load(&e, config_path.as_deref(), None, false),
            };
            // The start-up checks the hook left here, once the service's
            // folder passed: run once either way.
            #[cfg(windows)]
            windows::STARTUP.run_deferred(|| windows::startup(&config));
            // A data folder other accounts can write to is refused ahead of
            // any read or run of what it holds.
            #[cfg(unix)]
            if let Err(e) =
                data_dir::refuse_open_to_writers(&config.data_dir, data_dir::Prepare::Serve)
            {
                return serve_folder_stopped(e);
            }
            // Before any store opens: the folder's pair key, which `serve`
            // makes if missing (its update rollbacks open snapshots
            // writable). On Unix, once the folder check above has passed;
            // on Windows, once the folder is made private (below).
            #[cfg(unix)]
            if let Err(e) = config.install_pair_key() {
                let e = match data_dir::owner::closed(&config.data_dir, data_dir::Role::Server) {
                    Some(why) => format!("{why}\n({e})"),
                    None => e,
                };
                return cli::report(&cli::LoadError::Folder(cli::util::Failure::Failed(e)));
            }
            // On Unix, `serve` is the supervisor (§12.2), still
            // single-threaded here; the work runs in its `--child`.
            #[cfg(unix)]
            if !child {
                return update::supervisor::run(
                    &config.data_dir,
                    config.db_path(),
                    config.data_dir.join("index"),
                    config_path.as_deref(),
                    &dropped,
                );
            }
            #[cfg(not(unix))]
            if child {
                eprintln!("lodestar serve: --child is the Unix supervisor's own");
                return ExitCode::from(2);
            }
            // Every store opener refuses while a rollback journal exists.
            // `serve` finishes a portable rollback itself (below), so it
            // checks only the helper's and the supervisor's marker.
            if let Err(e) = cli::util::refuse_during_helper_rollback(&config.data_dir) {
                eprintln!("lodestar serve: {e}");
                return ExitCode::from(3);
            }
            // The data folder made private before anything is written in
            // it (Lodestar's own logs among it), warned about once logging
            // is up. The service's folder, or one inside it, has passed the
            // service's own check by now (`cli::check_this_service_dir`)
            // and keeps the installer's permissions.
            #[cfg(windows)]
            let data_folder = match cli::Install::here().service_dir {
                Some(service) if windows::service::within(&config.data_dir, &service) => {
                    windows::data_folder::Outcome::Kept
                }
                _ => windows::data_folder::secure(&config.data_dir),
            };
            #[cfg(windows)]
            if let Err(e) = config.install_pair_key() {
                return cli::report(&cli::LoadError::Folder(cli::util::Failure::Failed(e)));
            }
            // Logging first, so the child's update events are kept.
            init_logging(&config.log);
            dropped.log(&config.data_dir);
            #[cfg(windows)]
            data_folder.log(&config.data_dir);
            #[cfg(unix)]
            let supervised =
                match update::probation::before_start(&config.data_dir, &config.db_path()) {
                    Ok(c) => {
                        if c.supervised {
                            system::Restart::global().set_supervised();
                        }
                        Some(c)
                    }
                    Err(e) => {
                        eprintln!("lodestar serve: {e}");
                        return ExitCode::FAILURE;
                    }
                };
            #[cfg(not(unix))]
            let supervised = None;
            // The portable build's update (PK-win-portable-upd): any step
            // left to finish, before anything opens the store.
            #[cfg(windows)]
            let probation = match update::windows::portable::serve::before(&config) {
                Ok(p) => p,
                Err(code) => return code,
            };
            #[cfg(not(windows))]
            let probation: Probation = None;
            fsdetect::warn_at_start(&config.data_dir);
            let runtime = match tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
            {
                Ok(r) => r,
                Err(e) => {
                    eprintln!("starting the runtime: {e}");
                    return ExitCode::FAILURE;
                }
            };
            // For a failure's message (X-diskfull-start-message).
            let data_dir = config.data_dir.clone();
            let served = runtime.block_on(serve_as(config, supervised, probation));
            // A blocking task still running (a stuck read, a download's
            // reader) can't hold the exit.
            runtime.shutdown_timeout(services::RUNTIME_GRACE);
            match served {
                Ok(Some(code)) => ExitCode::from(code),
                Ok(None) => ExitCode::SUCCESS,
                Err(e) => command_failed("serve", &*e, Some(&data_dir)),
            }
        }
        other => cli::run(other, config_path.as_deref(), &dropped),
    }
}

fn init_logging(filter: &str) {
    // Reloadable: a saved `log_level` applies while serving.
    settings::log::init(filter);
}

#[cfg(unix)]
type Supervised = Option<&'static update::probation::Child>;
#[cfg(not(unix))]
type Supervised = Option<std::convert::Infallible>;

/// An unsupervised run: `serve --fixture`, its only caller, so release
/// builds without the `fixture` feature leave it out.
#[cfg(feature = "fixture")]
async fn serve(config: Config) -> Result<(), BoxError> {
    serve_as(config, None, None).await.map(|_| ())
}

/// `Some(code)` to exit with a reserved code for the supervisor.
/// The Windows portable build's new version on probation: `<data>\bin\.lock`,
/// held until its self-test decides.
#[cfg(windows)]
type Probation = Option<update::layout::Lock>;
#[cfg(not(windows))]
type Probation = Option<std::convert::Infallible>;

/// `probation`: the Windows portable build's new version, on probation.
async fn serve_as(
    config: Config,
    child: Supervised,
    probation: Probation,
) -> Result<Option<u8>, BoxError> {
    #[cfg(windows)]
    let mut probation = probation;
    let on_probation = probation.is_some();
    // Stop on a signal, or restart when asked (`POST /system/restart`):
    // both take the same graceful shutdown. A signal wins, even during a
    // restart's shutdown.
    let restart = system::Restart::global();
    let (signalled, mut stopped) = tokio::sync::watch::channel(None);
    tokio::spawn(async move {
        let kind = stop_signal().await;
        let _ = signalled.send(Some(kind));
    });
    let mut signal = stopped.clone();
    // `LODESTAR_EXIT_ON_NETWORK_LOSS`: the network this container shares
    // has gone (`net_watch`), so stop and exit for the restart policy.
    let network_lost = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let lost_flag = network_lost.clone();
    let watch = config.exit_on_network_loss;
    // A Windows console closing takes the short stop (PLAT-04).
    let stop = async move {
        tokio::select! {
            _ = signal.changed() => (*signal.borrow()).unwrap_or(services::StopKind::Full),
            () = restart.requested() => services::StopKind::Full,
            () = net_watch::lost(watch) => {
                lost_flag.store(true, std::sync::atomic::Ordering::SeqCst);
                services::StopKind::Full
            }
        }
    };
    let services = match Services::start(&config).await {
        Ok(s) => s,
        Err(e) => {
            #[cfg(windows)]
            if let Some(code) = probation.take().and_then(|lock| {
                update::windows::portable::serve::start_failed(&config.data_dir, lock)
            }) {
                eprintln!("lodestar serve: {e}; the previous version is starting instead");
                return Ok(Some(code));
            }
            return Err(e);
        }
    };
    #[cfg(unix)]
    if let Some(c) = child {
        c.after_start(services.probe(), update::testing::limits().deadline);
    }
    #[cfg(windows)]
    let verdict = probation.take().map(|lock| {
        update::windows::portable::serve::after_start(
            config.data_dir.clone(),
            services.portable_probe(),
            lock,
        )
    });
    services.run_until(stop).await?;
    // A graceful stop before the self-test decided gives its attempt
    // back; the verdict and this never run at once (`portable::Verdict`).
    #[cfg(windows)]
    if let Some(v) = verdict {
        update::windows::portable::serve::stopped(config.data_dir.clone(), v).await;
    }
    let _ = (on_probation, probation);
    #[cfg(unix)]
    if let Some(c) = child {
        c.record_stored();
        if update::probation::failed() {
            return Err("the self-test failed".into());
        }
    }
    // A signal during the stop still wins: then it's a plain stop.
    if network_lost.load(std::sync::atomic::Ordering::SeqCst)
        && stopped.borrow_and_update().is_none()
    {
        return Ok(Some(net_watch::EXIT_CODE));
    }
    if restart.was_requested() && stopped.borrow_and_update().is_none() {
        // Under the supervisor: the request, then its reserved code.
        #[cfg(unix)]
        if let Some(c) = child.filter(|c| c.supervised) {
            let (action, version, lost) =
                update::control::intent().unwrap_or((update::control::Action::Restart, None, None));
            let run_id = c.hint.as_ref().map_or("", |h| h.run_id.as_str());
            let code = update::control::request(&c.bin, run_id, action, version, lost)?;
            return Ok(Some(code as u8));
        }
        let _ = child;
        // Returns only if the exec failed: exit non-zero, so a restart
        // policy takes over.
        return Err(format!("restarting: {}", system::restart::reexec()).into());
    }
    Ok(None)
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// What asked the process to stop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code, reason = "each platform receives only its own")]
enum Signal {
    /// Ctrl+C, everywhere.
    Interrupt,
    /// `SIGTERM` (Unix: `docker stop`, systemd).
    Terminate,
    /// Windows: Ctrl+Break.
    Break,
    /// Windows: the console window was closed.
    Close,
    /// Windows: the user is signing out.
    Logoff,
    /// Windows: the system is shutting down.
    Shutdown,
}

impl Signal {
    /// How the stop goes: Windows ends the process a few seconds after a
    /// close, log-off or shutdown event, so those take the short stop
    /// (PLAT-04). Ctrl+C and Ctrl+Break wait for the full stop.
    fn stop_kind(self) -> services::StopKind {
        match self {
            Signal::Close | Signal::Logoff | Signal::Shutdown => services::StopKind::Short,
            Signal::Interrupt | Signal::Terminate | Signal::Break => services::StopKind::Full,
        }
    }
}

/// The next stop signal (the worker's stop: `cli/worker.rs`).
async fn shutdown_signal() {
    received_signal().await;
}

/// The next stop signal, and how serving stops for it.
async fn stop_signal() -> services::StopKind {
    received_signal().await.stop_kind()
}

#[cfg(unix)]
async fn received_signal() -> Signal {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    let term = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(_) => std::future::pending().await,
        }
    };
    tokio::select! {
        _ = ctrl_c => Signal::Interrupt,
        _ = term => Signal::Terminate,
    }
}

/// Every console event Windows sends: without a handler for close,
/// log-off and shutdown, the process was ended with no stop at all
/// (PLAT-04). If they can't be registered, nothing is waited for: Windows'
/// own handling ends the process, as it did before.
#[cfg(windows)]
async fn received_signal() -> Signal {
    match console_events() {
        Ok(mut events) => {
            let signal = events.recv().await;
            events.keep_terminating();
            signal
        }
        Err(_) => std::future::pending().await,
    }
}

#[cfg(not(any(unix, windows)))]
async fn received_signal() -> Signal {
    let _ = tokio::signal::ctrl_c().await;
    Signal::Interrupt
}

/// The console's five events, registered together. tokio's handler keeps
/// Windows from ending the process at a close, log-off or shutdown event
/// until the stop has run or Windows' own timeout has passed.
#[cfg(windows)]
struct ConsoleEvents {
    ctrl_c: tokio::signal::windows::CtrlC,
    ctrl_break: tokio::signal::windows::CtrlBreak,
    close: tokio::signal::windows::CtrlClose,
    logoff: tokio::signal::windows::CtrlLogoff,
    shutdown: tokio::signal::windows::CtrlShutdown,
}

#[cfg(windows)]
fn console_events() -> std::io::Result<ConsoleEvents> {
    use tokio::signal::windows;
    Ok(ConsoleEvents {
        ctrl_c: windows::ctrl_c()?,
        ctrl_break: windows::ctrl_break()?,
        close: windows::ctrl_close()?,
        logoff: windows::ctrl_logoff()?,
        shutdown: windows::ctrl_shutdown()?,
    })
}

#[cfg(windows)]
impl ConsoleEvents {
    /// After the first event, keeps listening for close, log-off and
    /// shutdown for the rest of the run. tokio's handler holds the process
    /// for Windows' timeout only while one of these is listened for: a
    /// window closed during a stop already under way (after Ctrl+C) then
    /// lets that stop run on for those few seconds, instead of ending the
    /// process at once. Ctrl+C and Ctrl+Break are let go, so a second
    /// Ctrl+C still ends the process at once, as before.
    fn keep_terminating(self) {
        let ConsoleEvents {
            mut close,
            mut logoff,
            mut shutdown,
            ..
        } = self;
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = close.recv() => {}
                    _ = logoff.recv() => {}
                    _ = shutdown.recv() => {}
                }
            }
        });
    }

    async fn recv(&mut self) -> Signal {
        tokio::select! {
            _ = self.ctrl_c.recv() => Signal::Interrupt,
            _ = self.ctrl_break.recv() => Signal::Break,
            _ = self.close.recv() => Signal::Close,
            _ = self.logoff.recv() => Signal::Logoff,
            _ = self.shutdown.recv() => Signal::Shutdown,
        }
    }
}

/// GET /healthz on the local instance with plain std networking (the
/// distroless image has no curl): `Ok` on a 200, otherwise the
/// response's last line.
fn healthcheck(bind: SocketAddr) -> Result<(), String> {
    match get_healthz(bind)? {
        (200, _) => Ok(()),
        (_, last) => Err(last),
    }
}

/// [`healthcheck`] for the update probation: it also passes a 503 whose
/// only reason is [`http::STORE_WRITES_FAILING`], since a store that
/// can't write (a full disk) says nothing about the new version, and
/// rolling back wouldn't make room
/// (`docs/decisions/2026-11-30-X-healthz-store-writes.md`).
fn healthcheck_for_update(bind: SocketAddr) -> Result<(), String> {
    match get_healthz(bind)? {
        (200, _) => Ok(()),
        (503, last) if only_store_writes_failing(&last) => Ok(()),
        (_, last) => Err(last),
    }
}

/// A Lodestar server answers on `bind`: `/healthz` with any HTTP status.
/// For `stats` and `reindex`, which ask whether one is running: a 503 (a
/// stopped source, a full disk) is a running server all the same
/// (`docs/decisions/2026-11-30-X-healthz-store-writes.md`).
fn server_answers(bind: SocketAddr) -> bool {
    get_healthz(bind).is_ok_and(|(code, _)| code != 0)
}

/// `/healthz`'s 503 line names no reason but the store's writes.
fn only_store_writes_failing(line: &str) -> bool {
    line.trim()
        .split(http::REASONS)
        .all(|reason| reason == http::STORE_WRITES_FAILING)
}

/// GET /healthz: its status code, and its last line (the status line if
/// it has no body).
fn get_healthz(bind: SocketAddr) -> Result<(u16, String), String> {
    let mut addr = bind;
    if addr.ip().is_unspecified() {
        addr.set_ip(match addr.ip() {
            IpAddr::V4(_) => IpAddr::V4(Ipv4Addr::LOCALHOST),
            IpAddr::V6(_) => IpAddr::V6(Ipv6Addr::LOCALHOST),
        });
    }
    let timeout = Duration::from_secs(3);
    let mut stream = TcpStream::connect_timeout(&addr, timeout)
        .map_err(|e| format!("connecting to {addr}: {e}"))?;
    stream
        .set_read_timeout(Some(timeout))
        .and_then(|()| stream.set_write_timeout(Some(timeout)))
        .map_err(|e| e.to_string())?;
    stream
        .write_all(b"GET /healthz HTTP/1.0\r\nHost: localhost\r\n\r\n")
        .map_err(|e| e.to_string())?;
    let mut response = Vec::new();
    stream
        .take(4096)
        .read_to_end(&mut response)
        .map_err(|e| e.to_string())?;
    let text = String::from_utf8_lossy(&response);
    let status = text.lines().next().unwrap_or("");
    let code = status
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    Ok((code, text.lines().last().unwrap_or(status).to_string()))
}

/// Prints why `serve` stopped at its data folder's check, and its exit
/// status: 3 for a refusal; a folder that couldn't be created is a failed
/// start, told as [`command_failed`] tells one (a full disk included).
#[cfg(unix)]
fn serve_folder_stopped(e: data_dir::FolderError) -> ExitCode {
    match e {
        data_dir::FolderError::Refused(m) => {
            eprintln!("lodestar serve: {m}");
            ExitCode::from(3)
        }
        data_dir::FolderError::Create { path, source } => {
            let error = crate::services::CreateDataDir {
                path: path.clone(),
                source,
            };
            command_failed("serve", &error, Some(&path))
        }
    }
}

/// A command's error: logged by its kind, and its text, scrubbed of URL
/// credentials (an import's database URL can hold a password), to stderr.
/// With `data_dir`, a full disk under it is said plainly
/// (X-diskfull-start-message).
fn command_failed(
    command: &'static str,
    e: &(dyn std::error::Error + 'static),
    data_dir: Option<&std::path::Path>,
) -> ExitCode {
    let free = data_dir.and_then(system::info::free_bytes);
    let full = data_dir.is_some() && disk_full(e, free);
    let kind = if full {
        DATA_FOLDER_DISK_FULL
    } else {
        failure_kind(e, "failed", None)
    };
    lodestar_log::log_event!(
        logging::events::APP_COMMAND_FAILED,
        command = command,
        error = lodestar_log::Error::kind(kind)
    );
    let text = lodestar_log::url::scrub_text(&e.to_string());
    // Another user's folder or database (X-data-folder-owner).
    #[cfg(unix)]
    let owner = data_dir.and_then(|dir| data_dir::owner::explain(dir, e, data_dir::Role::Server));
    #[cfg(not(unix))]
    let owner = None::<String>;
    match (data_dir.filter(|_| full), owner) {
        (Some(dir), _) => eprintln!("{}", disk_full_message(command, dir, free, &text)),
        (None, Some(why)) => eprintln!("{command}: {why}\n({text})"),
        (None, None) => eprintln!("{command}: {text}"),
    }
    ExitCode::FAILURE
}

/// The log kind for a start that failed because the disk that holds the
/// data folder is full (X-diskfull-start-message). A kind, never a path.
const DATA_FOLDER_DISK_FULL: &str = "data_folder_disk_full";

/// Below this much free space on the data folder's disk, a SQLite I/O
/// error counts as a full disk (runner's number, 3l): when the disk fills,
/// SQLite mostly says "disk I/O error", not "database or disk is full".
const NEARLY_FULL: u64 = 64 << 20;

/// Whether `e` comes from a full disk: SQLite's `SQLITE_FULL` or an OS
/// disk-full error anywhere in its chain, or a SQLite I/O error while the
/// data folder's disk has under [`NEARLY_FULL`] free. Free space that
/// can't be read never makes an I/O error a full disk.
fn disk_full(e: &(dyn std::error::Error + 'static), free: Option<u64>) -> bool {
    let chain = || std::iter::successors(Some(e), |e| e.source()).take(16);
    let code = |e: &(dyn std::error::Error + 'static)| {
        e.downcast_ref::<lodestar_store::rusqlite::Error>()
            .and_then(lodestar_store::rusqlite::Error::sqlite_error_code)
    };
    let full = chain().any(|e| {
        code(e) == Some(lodestar_store::rusqlite::ErrorCode::DiskFull)
            || e.downcast_ref::<std::io::Error>().is_some_and(os_disk_full)
    });
    let io = chain().any(|e| code(e) == Some(lodestar_store::rusqlite::ErrorCode::SystemIoFailure));
    full || (io && free.is_some_and(|f| f < NEARLY_FULL))
}

/// An OS disk-full error: ENOSPC or EDQUOT, ERROR_DISK_FULL or
/// ERROR_HANDLE_DISK_FULL (as the log file's own check, `logging::file`).
fn os_disk_full(e: &std::io::Error) -> bool {
    if matches!(
        e.kind(),
        std::io::ErrorKind::StorageFull | std::io::ErrorKind::QuotaExceeded
    ) {
        return true;
    }
    #[cfg(unix)]
    let codes = [28, 122];
    #[cfg(windows)]
    let codes = [39, 112];
    #[cfg(not(any(unix, windows)))]
    let codes: [i32; 0] = [];
    e.raw_os_error().is_some_and(|c| codes.contains(&c))
}

/// What the console says when a command failed on a full disk: the data
/// folder, its free space, the fix, and the error itself last.
fn disk_full_message(
    command: &str,
    data_dir: &std::path::Path,
    free: Option<u64>,
    error: &str,
) -> String {
    let free = match free {
        Some(b) if b >= 1 << 20 => format!("{} MiB free", b >> 20),
        Some(b) => format!("{} KiB free", b >> 10),
        None => "free space unknown".into(),
    };
    format!(
        "{command}: the disk that holds the data folder is full ({free}). \
         Free some space on it, then start Lodestar again. \
         Data folder: {}. ({error})",
        data_dir.display()
    )
}

/// A fixed label for why a command or the service failed, for the log
/// line, which gets no message because a message can name a path. The
/// store's refusal of a folder without WAL is named, as its fix is the
/// user's (X-store-wal-nits); with `data_dir`, so is a full disk under it
/// ([`DATA_FOLDER_DISK_FULL`], X-diskfull-start-message); anything else
/// is `default`.
pub(crate) fn failure_kind(
    e: &(dyn std::error::Error + 'static),
    default: &'static str,
    data_dir: Option<&std::path::Path>,
) -> &'static str {
    if data_dir.is_some_and(|d| disk_full(e, system::info::free_bytes(d))) {
        return DATA_FOLDER_DISK_FULL;
    }
    // Bounded, in case a chain loops back on itself.
    let wal = std::iter::successors(Some(e), |e| e.source())
        .take(16)
        .any(|e| {
            matches!(
                e.downcast_ref::<lodestar_store::Error>(),
                Some(lodestar_store::Error::WalUnavailable)
            )
        });
    if wal {
        "store_wal_unavailable"
    } else {
        default
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// PLAT-04: Windows ends the process a few seconds after a console
    /// close, log-off or shutdown event, so those take the short stop;
    /// Ctrl+C, Ctrl+Break and `SIGTERM` keep the full one.
    #[test]
    fn closing_logging_off_and_shutting_down_take_the_short_stop() {
        use services::StopKind::{Full, Short};
        for (signal, kind) in [
            (Signal::Interrupt, Full),
            (Signal::Terminate, Full),
            (Signal::Break, Full),
            (Signal::Close, Short),
            (Signal::Logoff, Short),
            (Signal::Shutdown, Short),
        ] {
            assert_eq!(signal.stop_kind(), kind, "{signal:?}");
        }
    }

    /// PLAT-04, on the Windows CI runner: all five console events register,
    /// so the close, log-off and shutdown events reach the stop rather
    /// than end the process. Delivering one needs `GenerateConsoleCtrlEvent`,
    /// which the workspace's no-`unsafe` rule leaves out.
    #[cfg(windows)]
    #[tokio::test]
    async fn every_console_event_registers() {
        let events = console_events();
        assert!(events.is_ok(), "{:?}", events.err());
    }

    /// The WAL refusal is named wherever it sits in the chain; any other
    /// failure keeps the caller's label.
    #[test]
    fn a_store_without_wal_is_named_in_the_failure_kind() {
        #[derive(Debug)]
        struct Wrapped(lodestar_store::Error);
        impl std::fmt::Display for Wrapped {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(f, "opening the store")
            }
        }
        impl std::error::Error for Wrapped {
            fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
                Some(&self.0)
            }
        }
        let bare: BoxError = Box::new(lodestar_store::Error::WalUnavailable);
        assert_eq!(
            failure_kind(&*bare, "failed", None),
            "store_wal_unavailable"
        );
        let wrapped: BoxError = Box::new(Wrapped(lodestar_store::Error::WalUnavailable));
        assert_eq!(
            failure_kind(&*wrapped, "serve", None),
            "store_wal_unavailable"
        );
        let other: BoxError = Box::new(lodestar_store::Error::Corrupt("x"));
        assert_eq!(failure_kind(&*other, "serve", None), "serve");
        // What the console and `docker logs` show: the plain fix.
        assert!(
            bare.to_string().starts_with(
                "the data folder can't use SQLite's WAL journal: keep it on a local disk"
            ),
            "{bare}"
        );
    }

    /// A SQLite error with `code` (an extended code is a primary one plus
    /// flags), wrapped as the store wraps it.
    fn sqlite(code: i32) -> BoxError {
        use lodestar_store::rusqlite::{Error, ffi};
        let e = Error::SqliteFailure(ffi::Error::new(code), None);
        Box::new(lodestar_store::Error::Sqlite(e))
    }

    /// A full disk is told by SQLite's "full", an OS disk-full error, or a
    /// SQLite I/O error with under 64 MiB free; never by an I/O error
    /// with room, or with free space unknown (X-diskfull-start-message).
    #[test]
    fn a_full_disk_is_told_from_the_error_and_the_free_space() {
        use lodestar_store::rusqlite::ffi;
        let lots = Some(10 << 30);
        let little = Some(3 << 20);
        // SQLITE_FULL, and an I/O error's extended code (a write).
        assert!(disk_full(&*sqlite(ffi::SQLITE_FULL), lots));
        assert!(disk_full(&*sqlite(ffi::SQLITE_FULL), None));
        let ioerr = sqlite(ffi::SQLITE_IOERR_WRITE);
        assert!(disk_full(&*ioerr, little));
        assert!(!disk_full(&*ioerr, lots), "an I/O error with room");
        assert!(!disk_full(&*ioerr, None), "free space unknown");
        assert!(!disk_full(&*ioerr, Some(NEARLY_FULL)));
        assert!(disk_full(&*ioerr, Some(NEARLY_FULL - 1)));
        // An OS disk-full error, bare and inside the store's error.
        let enospc = std::io::Error::from(std::io::ErrorKind::StorageFull);
        assert!(disk_full(&enospc, lots));
        #[cfg(unix)]
        assert!(disk_full(&std::io::Error::from_raw_os_error(28), lots));
        #[cfg(windows)]
        assert!(disk_full(&std::io::Error::from_raw_os_error(112), lots));
        let wrapped: BoxError = Box::new(lodestar_store::Error::Compression(enospc));
        assert!(disk_full(&*wrapped, lots));
        // Anything else isn't.
        assert!(!disk_full(&*sqlite(ffi::SQLITE_CORRUPT), little));
        let other: BoxError = Box::new(lodestar_store::Error::Corrupt("x"));
        assert!(!disk_full(&*other, little));
        // Without a data folder, the kind stays the caller's.
        assert_eq!(
            failure_kind(&*sqlite(ffi::SQLITE_FULL), "serve", None),
            "serve"
        );
    }

    /// X-diskfull-folder-create: a data folder that can't be created on a
    /// full disk is told as one, with the same text as before around it;
    /// any other create error keeps today's kind and text.
    #[test]
    fn a_data_folder_that_cant_be_created_on_a_full_disk_is_told() {
        let dir = tempfile::tempdir().unwrap();
        let create = |source: std::io::Error| -> BoxError {
            Box::new(crate::services::CreateDataDir {
                path: dir.path().join("data"),
                source,
            })
        };
        let full = create(std::io::Error::from(std::io::ErrorKind::StorageFull));
        assert!(disk_full(&*full, Some(10 << 30)));
        assert_eq!(
            failure_kind(&*full, "serve", Some(dir.path())),
            DATA_FOLDER_DISK_FULL
        );
        let denied = create(std::io::Error::from(std::io::ErrorKind::PermissionDenied));
        assert!(!disk_full(&*denied, Some(1)), "not a disk-full error");
        assert_ne!(
            failure_kind(&*denied, "serve", Some(dir.path())),
            DATA_FOLDER_DISK_FULL
        );
        assert_eq!(failure_kind(&*denied, "serve", Some(dir.path())), "serve");
        let text = denied.to_string();
        assert!(
            text.starts_with(&format!("creating {}: ", dir.path().join("data").display())),
            "{text}"
        );
    }

    /// The console names the data folder, its free space and the fix, and
    /// keeps the error last.
    #[test]
    fn a_full_disk_is_said_plainly_on_the_console() {
        let dir = std::path::Path::new("/srv/lodestar-data");
        let text = disk_full_message("serve", dir, Some(3 << 20), "sqlite: disk I/O error");
        assert_eq!(
            text,
            "serve: the disk that holds the data folder is full (3 MiB free). \
             Free some space on it, then start Lodestar again. \
             Data folder: /srv/lodestar-data. (sqlite: disk I/O error)"
        );
        assert!(disk_full_message("serve", dir, Some(512 << 10), "e").contains("(512 KiB free)"));
        assert!(disk_full_message("serve", dir, None, "e").contains("(free space unknown)"));
    }

    /// The log line carries the kind and no path; the console's text is
    /// the only place the folder is named.
    #[test]
    fn a_full_disk_is_logged_by_kind_without_the_path() {
        crate::test_log::install();
        let dir = tempfile::tempdir().unwrap();
        // A store error that's full whatever the free space.
        let e = sqlite(lodestar_store::rusqlite::ffi::SQLITE_FULL);
        // The Windows service's kind, which Linux doesn't compile.
        assert_eq!(
            failure_kind(&*e, "serve", Some(dir.path())),
            DATA_FOLDER_DISK_FULL
        );
        assert_eq!(
            command_failed("serve", &*e, Some(dir.path())),
            ExitCode::FAILURE
        );
        let logged = crate::test_log::text();
        let line = logged
            .lines()
            .find(|l| {
                l.contains(r#"event="app.command_failed""#) && l.contains(DATA_FOLDER_DISK_FULL)
            })
            .expect("the failure is logged with the disk-full kind");
        let path = dir.path().to_string_lossy();
        assert!(!line.contains(&*path), "no path in the event: {line}");
    }

    #[test]
    fn healthcheck_needs_a_200() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let serve = |reply: &'static str| {
            let l = listener.try_clone().unwrap();
            std::thread::spawn(move || {
                let (mut s, _) = l.accept().unwrap();
                let mut buf = [0u8; 256];
                let _ = s.read(&mut buf);
                s.write_all(reply.as_bytes()).unwrap();
            })
        };
        let t = serve("HTTP/1.1 200 OK\r\ncontent-length: 3\r\n\r\nok\n");
        assert!(healthcheck(SocketAddr::from(([0, 0, 0, 0], addr.port()))).is_ok());
        t.join().unwrap();
        let t = serve("HTTP/1.1 503 Service Unavailable\r\n\r\nstopped: dht\n");
        assert_eq!(healthcheck(addr), Err("stopped: dht".into()));
        t.join().unwrap();
        drop(listener);
        assert!(healthcheck(addr).is_err());
    }

    /// The update probation passes a 503 for the store's writes alone,
    /// and nothing else that isn't a 200 (X-healthz-store-writes).
    #[test]
    fn the_update_check_passes_a_store_that_cant_write() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let serve = |reply: &'static str| {
            let l = listener.try_clone().unwrap();
            std::thread::spawn(move || {
                let (mut s, _) = l.accept().unwrap();
                let mut buf = [0u8; 256];
                let _ = s.read(&mut buf);
                s.write_all(reply.as_bytes()).unwrap();
            })
        };
        for (reply, update, plain) in [
            ("HTTP/1.1 200 OK\r\n\r\nok\n", Ok(()), Ok(())),
            (
                "HTTP/1.1 503 Service Unavailable\r\n\r\nstore_writes_failing\n",
                Ok(()),
                Err("store_writes_failing"),
            ),
            (
                "HTTP/1.1 503 Service Unavailable\r\n\r\nstopped: dht; store_writes_failing\n",
                Err("stopped: dht; store_writes_failing"),
                Err("stopped: dht; store_writes_failing"),
            ),
            (
                "HTTP/1.1 503 Service Unavailable\r\n\r\nstopped: dht\n",
                Err("stopped: dht"),
                Err("stopped: dht"),
            ),
            ("HTTP/1.1 503 Service Unavailable\r\n\r\n", Err(""), Err("")),
            (
                "HTTP/1.1 500 Internal Server Error\r\n\r\nstore_writes_failing\n",
                Err("store_writes_failing"),
                Err("store_writes_failing"),
            ),
        ] {
            let t = serve(reply);
            assert_eq!(
                healthcheck_for_update(addr),
                update.map_err(String::from),
                "{reply:?}"
            );
            t.join().unwrap();
            let t = serve(reply);
            assert_eq!(healthcheck(addr), plain.map_err(String::from), "{reply:?}");
            t.join().unwrap();
        }
        drop(listener);
        assert!(healthcheck_for_update(addr).is_err());
    }

    /// `stats` and `reindex` count any HTTP answer from `/healthz` as a
    /// running server, a 503 included, and nothing else.
    #[test]
    fn a_server_answers_with_any_http_status() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let serve = |reply: &'static str| {
            let l = listener.try_clone().unwrap();
            std::thread::spawn(move || {
                let (mut s, _) = l.accept().unwrap();
                let mut buf = [0u8; 256];
                let _ = s.read(&mut buf);
                s.write_all(reply.as_bytes()).unwrap();
            })
        };
        for (reply, up) in [
            ("HTTP/1.1 200 OK\r\n\r\nok\n", true),
            (
                "HTTP/1.1 503 Service Unavailable\r\n\r\nstore_writes_failing\n",
                true,
            ),
            (
                "HTTP/1.1 503 Service Unavailable\r\n\r\nstopped: dht\n",
                true,
            ),
            ("SSH-2.0-OpenSSH\r\n", false),
            ("", false),
        ] {
            let t = serve(reply);
            assert_eq!(server_answers(addr), up, "{reply:?}");
            t.join().unwrap();
        }
        drop(listener);
        assert!(!server_answers(addr), "nothing listening");
    }
}
