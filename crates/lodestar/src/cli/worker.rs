//! `lodestar worker` (architecture §19.6, workers plan WK-2).
//!
//! - `lodestar worker --join <url> --token-file <path|->` joins with a
//!   one-time token, saves the credentials and runs.
//! - `lodestar worker --join <url> --token-file <path|-> --join-only` joins
//!   and exits, without running (the Windows installer's one-shot join,
//!   WK-18s). It refuses a folder that has already joined.
//! - `lodestar worker [--data <dir>]` runs from the saved credentials. On
//!   Windows, plain `lodestar worker` is also a service command line
//!   (`windows::service`), stopped through [`run_until`]'s `stop`.
//! - `lodestar worker --rotate-key` (worker stopped) seals the credentials
//!   under a new secrets key.
//!
//! The token comes from a file or stdin (`-`), never the command line,
//! where it would show in process listings and shell history (§13,
//! V6-cluster2). For the container templates (plan Q2, owner §2.47) a
//! first join may also take it from `LODESTAR_TOKEN`, with the address in
//! `--join` or `LODESTAR_JOIN`: only while no credentials exist. Once the
//! worker has joined the variable is ignored, with a warning to remove
//! it. Its value is never printed.
//!
//! **Crawl interface** (X-vpn-bind-worker, X-vpn-worker-flag):
//! `--interface <name>`, `LODESTAR_DHT_INTERFACE` or `dht.interface` in the
//! worker's own `config.toml` (the first one given wins, in that order)
//! limits its crawl (DHT and peer connections) to one network interface,
//! as the setting does for the main process (X-vpn-bind): its sockets are
//! pinned to it, and while it's missing or down crawling pauses, never
//! falling back to the normal route. The connection to the coordinator
//! keeps its route.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use clap::Args;
use lodestar_cluster::{JoinToken, SystemClock, read_join_token, read_join_token_file};

use super::util::{Failure, Outcome, failed};
use crate::config::Config;
use crate::worker::session::{Exit, Report, Settings, Tcp, Worker, random_jitter, sleep};
use crate::worker::{self, JoinFailure, Layout};

#[derive(Debug, Args, PartialEq, Eq)]
#[command(after_help = INTERFACE_HELP)]
pub struct WorkerArgs {
    /// Join the coordinator at this address (https://host:port; the port
    /// defaults to 8091), then run
    #[arg(long, value_name = "URL")]
    pub join: Option<String>,
    /// Read the one-time join token from this file, or from stdin with
    /// `-`. It's never taken from the command line (a first join may take
    /// it from LODESTAR_TOKEN instead)
    #[arg(long, value_name = "PATH", requires = "join")]
    pub token_file: Option<PathBuf>,
    /// The worker's data folder (default: $LODESTAR_DATA_DIR or data). Use
    /// a folder of its own, not a coordinator's
    #[arg(long, value_name = "DIR")]
    pub data: Option<PathBuf>,
    /// Seal the saved credentials under a new secrets key, then retire the
    /// old key (worker stopped)
    #[arg(long, conflicts_with_all = ["join", "token_file", "join_only", "interface"])]
    pub rotate_key: bool,
    /// Join, save the credentials and exit without running the worker.
    /// Refuses if this folder has already joined
    #[arg(long, requires = "token_file", conflicts_with = "interface")]
    pub join_only: bool,
    /// Crawl only through this network interface, such as wg0 (on Windows
    /// the adapter's name). Wins over LODESTAR_DHT_INTERFACE and
    /// dht.interface (see below)
    #[arg(long, value_name = "NAME")]
    pub interface: Option<String>,
}

/// The variable that limits the worker's crawl to one network interface.
/// [`INTERFACE_FLAG`] wins over it, and it wins over `dht.interface` in
/// the worker's `config.toml`; blank counts as unset.
pub const INTERFACE_ENV: &str = "LODESTAR_DHT_INTERFACE";

/// The flag that limits the worker's crawl to one network interface
/// (X-vpn-worker-flag). It wins over [`INTERFACE_ENV`] and the file; an
/// empty or blank value refuses the start.
const INTERFACE_FLAG: &str = "--interface";

/// Why an empty or blank `--interface` refuses the start: unlike the
/// variable, a flag given empty is a mistake, not "unset".
const INTERFACE_FLAG_BLANK: &str = "--interface is blank: give the network interface's name, \
     such as wg0, or leave the flag out to use LODESTAR_DHT_INTERFACE or dht.interface (or to \
     crawl by any route when neither is set)";

/// Why an [`INTERFACE_ENV`] that isn't valid text refuses the start: read
/// as unset, it would crawl by any route. The value is never quoted.
const INTERFACE_ENV_NOT_TEXT: &str = "LODESTAR_DHT_INTERFACE isn't valid text, so the crawl \
     can't be limited to it: set it to the network interface's name, such as wg0, or remove it \
     to crawl by any route";

/// Said when `--interface` wins over a set variable or file, so a flag in
/// a script never replaces the container's setting without a word.
const INTERFACE_ENV_OVERRIDDEN: &str =
    "LODESTAR_DHT_INTERFACE is ignored: --interface was given, and it wins.";
const INTERFACE_FILE_OVERRIDDEN: &str =
    "dht.interface in config.toml is ignored: --interface was given, and it wins.";

/// `lodestar worker --help`'s note on the crawl interface.
const INTERFACE_HELP: &str = "VPN interface: give --interface, or set LODESTAR_DHT_INTERFACE \
     (or dht.interface in this worker's config.toml), to a network interface's name, such as wg0 \
     or tun0 (on Windows the adapter's name), and the worker crawls only through it. The flag \
     wins over the variable, and the variable over config.toml. While the interface is missing \
     or down, crawling pauses (the log says \"Crawling paused\") and nothing goes out by the \
     normal route. The connection to the coordinator keeps its usual route. The Windows \
     service's worker takes the variable or config.toml, not the flag.";

/// What to tell the user to run to join again.
const JOIN_AGAIN: &str = "make a new join token in Settings → Workers → Add worker, then run \
     `lodestar worker --join https://<coordinator>:8091 --token-file <file>`";

/// Where a join's token comes from. Its `Debug` never shows the token.
#[derive(PartialEq, Eq)]
enum TokenSource {
    File(PathBuf),
    /// `LODESTAR_TOKEN`, first join only.
    Env(String),
}

impl std::fmt::Debug for TokenSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TokenSource::File(p) => f.debug_tuple("File").field(p).finish(),
            TokenSource::Env(_) => f.write_str("Env(***)"),
        }
    }
}

/// Whether to join first, and with what.
#[derive(Debug, PartialEq, Eq)]
struct Plan {
    /// The `--join` text and the token's source.
    join: Option<(String, TokenSource)>,
    warnings: Vec<&'static str>,
}

const ENV_TOKEN_STALE: &str = "LODESTAR_TOKEN is still set, but this worker has already joined, \
     so it's ignored. Remove it from the container's settings: a token works only once.";
const JOIN_IGNORED: &str = "--join is ignored: this folder has already joined a coordinator.";
const ENV_TOKEN_UNUSED: &str = "LODESTAR_TOKEN is ignored: --token-file was given.";
/// The same two, said by an image `prepare` started again without the
/// token: only `LODESTAR_TOKEN_IGNORED` says it was set, and someone may
/// have set that by hand (WK-2's review), so the line says what to remove
/// in either case.
const ENV_TOKEN_STALE_RESTARTED: &str = "LODESTAR_TOKEN is still set, but this worker has \
     already joined, so it's ignored. Remove it from the container's settings: a token works \
     only once. If LODESTAR_TOKEN isn't set, remove LODESTAR_TOKEN_IGNORED instead: Lodestar \
     sets that one itself.";
const ENV_TOKEN_UNUSED_RESTARTED: &str = "LODESTAR_TOKEN is ignored: --token-file was given. \
     If LODESTAR_TOKEN isn't set, remove LODESTAR_TOKEN_IGNORED instead: Lodestar sets that \
     one itself.";

/// Decides whether to join: `--token-file` always does (with `--join`);
/// otherwise `LODESTAR_TOKEN` does only while the folder hasn't joined.
fn plan(args: &WorkerArgs, env: &dyn Fn(&str) -> Option<String>, joined: bool) -> Outcome<Plan> {
    let set = |k: &str| env(k).filter(|v| !v.trim().is_empty());
    let env_token = set("LODESTAR_TOKEN");
    let mut warnings = Vec::new();
    if let Some(path) = &args.token_file {
        if env_token.is_some() {
            warnings.push(ENV_TOKEN_UNUSED);
        } else if set(TOKEN_IGNORED).is_some() {
            warnings.push(ENV_TOKEN_UNUSED_RESTARTED);
        }
        let url = args.join.clone().ok_or_else(|| {
            Failure::Failed("--token-file needs --join <coordinator address>".to_owned())
        })?;
        return Ok(Plan {
            join: Some((url, TokenSource::File(path.clone()))),
            warnings,
        });
    }
    // A process image started again without the token (`prepare`) still
    // says it was ignored.
    let ignored = env_token.is_none() && set(TOKEN_IGNORED).is_some();
    match env_token {
        _ if ignored && joined => {
            warnings.push(ENV_TOKEN_STALE_RESTARTED);
            if args.join.is_some() {
                warnings.push(JOIN_IGNORED);
            }
            Ok(Plan {
                join: None,
                warnings,
            })
        }
        Some(_) if joined => {
            warnings.push(ENV_TOKEN_STALE);
            if args.join.is_some() {
                warnings.push(JOIN_IGNORED);
            }
            Ok(Plan {
                join: None,
                warnings,
            })
        }
        Some(token) => {
            let url = args
                .join
                .clone()
                .or_else(|| set("LODESTAR_JOIN"))
                .ok_or_else(|| {
                    Failure::Failed(
                        "LODESTAR_TOKEN is set, but not the coordinator's address: set \
                     LODESTAR_JOIN (or --join), like https://192.168.1.10:8091"
                            .to_owned(),
                    )
                })?;
            Ok(Plan {
                join: Some((url, TokenSource::Env(token))),
                warnings,
            })
        }
        None if args.join.is_some() => Err(Failure::Failed(
            "--join needs the token: --token-file <file>, or --token-file - to read it \
             from stdin"
                .to_owned(),
        )),
        None => Ok(Plan {
            join: None,
            warnings,
        }),
    }
}

/// Set (to `1`) on the image `prepare` starts again without
/// `LODESTAR_TOKEN`, so it still prints the warning to remove it.
const TOKEN_IGNORED: &str = "LODESTAR_TOKEN_IGNORED";

/// A variable's value, with a blank one (a container template's empty
/// field) counted as unset.
fn non_blank(v: Option<std::ffi::OsString>) -> Option<std::ffi::OsString> {
    v.filter(|v| !v.is_empty())
}

/// How long the allocator keeps freed memory, in milliseconds. mimalloc
/// reads it once, before `main`, and setting it from Rust would need
/// `unsafe`, so only a process about to start can be given it.
#[cfg(unix)]
const PURGE_DELAY: &str = "MIMALLOC_PURGE_DELAY";
/// A worker's: the default of a second keeps resident what it freed
/// meanwhile.
#[cfg(unix)]
const PURGE_DELAY_MS: &str = "10";

/// The [`PURGE_DELAY`] to start again with, or `None` where the variable is
/// set already: by you, or by the start before this one, so it's done once.
/// mimalloc takes its variables in any case, and this one under its older
/// name too. Linux only, where it was measured.
#[cfg(unix)]
fn purge_delay(set: impl Iterator<Item = std::ffi::OsString>) -> Option<&'static str> {
    let is_set = |k: std::ffi::OsString| {
        [PURGE_DELAY, "MIMALLOC_RESET_DELAY"]
            .iter()
            .any(|n| k.eq_ignore_ascii_case(n))
    };
    (cfg!(target_os = "linux") && !set.into_iter().any(is_set)).then_some(PURGE_DELAY_MS)
}

/// Starts the same command again in this process (Unix `exec`): without
/// `LODESTAR_TOKEN`, with the allocator's delay, or both at once. Returns
/// only if that failed, with SIGPIPE harmless again ([`survive_sigpipe`]).
/// The worker starts no process of its own on Linux, so nothing inherits
/// the variable. A `LODESTAR_THP` that `main` has warned about is left out:
/// it means the same as none, and the new start would warn again.
#[cfg(unix)]
fn start_again(drop_token: bool, purge: Option<&str>) -> std::io::Error {
    use std::os::unix::process::CommandExt;
    let exe = match std::env::current_exe() {
        Ok(exe) => crate::system::restart::program(exe, |p| p.is_file()),
        Err(e) => return e,
    };
    let mut args = std::env::args_os();
    let mut cmd = std::process::Command::new(exe);
    if let Some(argv0) = args.next() {
        cmd.arg0(argv0);
    }
    cmd.args(args);
    if drop_token {
        cmd.env_remove("LODESTAR_TOKEN").env(TOKEN_IGNORED, "1");
    }
    if let Some(ms) = purge {
        cmd.env(PURGE_DELAY, ms);
    }
    let thp = std::env::var(crate::thp::ENV).ok();
    if crate::thp::mode(thp.as_deref()).1.is_some() {
        cmd.env_remove(crate::thp::ENV);
    }
    let failed = cmd.exec();
    survive_sigpipe();
    failed
}

/// Prints a line of [`prepare`]'s that the worker goes on after. Nobody may
/// read stderr any more, and `eprintln!` would panic then.
#[cfg(unix)]
fn say(line: std::fmt::Arguments<'_>) {
    use std::io::Write;
    let _ = writeln!(std::io::stderr(), "lodestar worker: {line}");
}

/// Keeps a write to a closed pipe or connection an error, not the end of
/// the process. Rust starts a program with SIGPIPE ignored, but
/// `Command::exec` sets it back to its default first, and leaves it so when
/// the exec fails. Ignoring it again would need `unsafe`; tokio's handler
/// does as well, and once made it stays for the life of the process. The
/// runtime it's made in has no thread of its own.
#[cfg(unix)]
fn survive_sigpipe() {
    use tokio::signal::unix::{SignalKind, signal};
    let made = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .build()
        .and_then(|rt| {
            let _in = rt.enter();
            signal(SignalKind::pipe()).map(drop)
        });
    if let Err(e) = made {
        say(format_args!("can't handle SIGPIPE ({})", e.kind()));
    }
}

/// What `main` does for `lodestar worker` before the privilege drop, while
/// the process is still single-threaded (the folder is `--data`, else
/// `LODESTAR_DATA_DIR`, else `data`, as for the drop; a `data_dir` in
/// config.toml isn't read here):
/// - refuses a `--data` that isn't UTF-8, or that names another folder than
///   `LODESTAR_DATA_DIR`, so the folder the drop owns is the one written;
/// - when `LODESTAR_TOKEN` would only be ignored (a `--token-file` wins, or
///   the folder has already joined), starts the same command again without it (Unix `exec`, same
///   process). The ignored token was never redeemed, so it stays valid for
///   its 15 minutes; this keeps it out of `/proc/<pid>/environ`. (Clearing
///   the variable in place would need `unsafe`, and the kernel's copy of the
///   start-up environment would keep it anyway.)
/// - on Linux, starts it again once with the allocator told to give freed
///   memory back sooner ([`PURGE_DELAY`]), unless you set that yourself.
///   Where that fails, the worker goes on without it.
///
/// Returns the `--data` folder as text, for the drop and the config.
pub fn prepare(args: &WorkerArgs) -> Result<Option<String>, std::process::ExitCode> {
    let refuse = |m: String| {
        eprintln!("lodestar worker: {m}");
        Err(std::process::ExitCode::from(2))
    };
    let data = match &args.data {
        None => None,
        Some(d) => match d.to_str() {
            Some(t) => Some(t.to_owned()),
            None => return refuse("--data must be a path in UTF-8.".to_owned()),
        },
    };
    let var = non_blank(std::env::var_os("LODESTAR_DATA_DIR"));
    if let (Some(flag), Some(var)) = (&data, &var)
        && Path::new(flag) != Path::new(var)
    {
        return refuse(format!(
            "--data {flag} and LODESTAR_DATA_DIR={} name different folders. Set only one, \
             or the same folder in both.",
            Path::new(var).display()
        ));
    }
    #[cfg(unix)]
    {
        let folder = data
            .as_deref()
            .map(PathBuf::from)
            .or_else(|| var.map(PathBuf::from))
            .unwrap_or_else(|| PathBuf::from("data"));
        // Blank counts as unset, as in `plan`.
        let token = std::env::var("LODESTAR_TOKEN")
            .ok()
            .filter(|v| !v.trim().is_empty());
        // Ignored when a token file wins, or once the folder has joined.
        let drop_token =
            token.is_some() && (args.token_file.is_some() || Layout::new(&folder).is_joined());
        // The commands that do one thing and exit hold no torrents.
        let runs = !args.join_only && !args.rotate_key;
        let purge = purge_delay(std::env::vars_os().map(|(k, _)| k)).filter(|_| runs);
        if drop_token || purge.is_some() {
            let kind = start_again(drop_token, purge).kind();
            if drop_token {
                return refuse(format!(
                    "couldn't start again without LODESTAR_TOKEN ({kind}); remove it from the \
                     container's settings"
                ));
            }
            // It only costs memory.
            say(format_args!(
                "couldn't start again with {PURGE_DELAY} ({kind}); it goes on, \
                 and keeps freed memory for longer"
            ));
        }
    }
    Ok(data)
}

pub fn run(config: &Config, args: WorkerArgs) -> Outcome {
    let report: Report = Arc::new(|line: &str| eprintln!("lodestar worker: {line}"));
    let env = process_env(|k| std::env::var_os(k))?;
    run_with(
        config,
        args,
        &env,
        crate::shutdown_signal(),
        report,
        Exits::Printed,
    )
}

/// Runs the worker until `stop` resolves (or it ends by itself), with its
/// progress lines going to `report` and each one also logged as an event
/// ([`log_progress`]): the Windows service's entry, whose stop is the
/// SCM's Stop or Shutdown, and where no one reads stderr. A stop the user
/// has to act on is logged too (`worker.exited`).
#[cfg_attr(not(windows), allow(dead_code))]
pub fn run_until(
    config: &Config,
    args: WorkerArgs,
    stop: impl Future<Output = ()> + Send + 'static,
    report: Report,
) -> Outcome {
    let env = process_env(|k| std::env::var_os(k))?;
    let logged: Report = Arc::new(move |line: &str| {
        log_progress(line);
        report(line);
    });
    run_with(
        config,
        args,
        &|k| never_joins(&env, k),
        stop,
        logged,
        Exits::Logged,
    )
}

/// The process environment as the worker reads it, from `var_os`. A
/// value that isn't valid Unicode reads as unset, except
/// [`INTERFACE_ENV`]'s: that one refuses the start, because reading it as
/// unset would crawl by any route (fail open).
fn process_env(
    var_os: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> Result<impl Fn(&str) -> Option<String>, Failure> {
    if var_os(INTERFACE_ENV).is_some_and(|v| v.to_str().is_none()) {
        return Err(Failure::Failed(INTERFACE_ENV_NOT_TEXT.to_owned()));
    }
    Ok(move |k: &str| var_os(k).and_then(|v| v.into_string().ok()))
}

/// Whether a stop the user has to act on is also logged: under the
/// service, where its error text reaches only the installer's log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Exits {
    /// The console prints the error itself.
    Printed,
    Logged,
}

/// The worker's own progress lines that [`classify`] recognises (the
/// session's are in `worker::session`).
const CONNECTING: &str = "connecting to ";
const STOPPED: &str = "stopped";
const DRAINED: &str = "drained: the coordinator has the work back; stopped";

/// One progress line, as an event. The line's text is never logged, only
/// which line it was and the numbers and fixed reasons it carries, so no
/// name, address, token or error text reaches the log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Progress {
    Connecting,
    Connected,
    FreshSession,
    ConnectionLost,
    TurnedAway,
    ConnectFailed(&'static str),
    Retrying {
        wait_ms: u64,
    },
    Draining,
    ClockSkewed {
        seconds: u64,
    },
    Renewed,
    RenewalRefused,
    RenewalUnsaved,
    HandingBack,
    HandbackTimedOut,
    Stopped,
    Drained,
    /// A line with no event of its own (one newer than this table).
    Other,
}

/// Which line `line` is, by its fixed beginning (the whole line for
/// `stopped`).
fn classify(line: &str) -> Progress {
    if let Some(rest) = line.strip_prefix("connecting again in ") {
        let secs = rest
            .strip_suffix(" s")
            .and_then(|n| n.parse::<f64>().ok())
            .filter(|n| n.is_finite() && *n >= 0.0);
        return match secs {
            // `as` saturates; the back-off's own cap is a few minutes.
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            Some(n) => Progress::Retrying {
                wait_ms: (n * 1000.0).round() as u64,
            },
            None => Progress::Other,
        };
    }
    if let Some(rest) = line.strip_prefix("this machine's clock is ") {
        return match rest
            .split_once(" s off")
            .and_then(|(n, _)| n.parse::<i64>().ok())
        {
            Some(n) => Progress::ClockSkewed {
                seconds: n.unsigned_abs(),
            },
            None => Progress::Other,
        };
    }
    if let Some(rest) = line.strip_prefix("couldn't connect: ") {
        return Progress::ConnectFailed(connect_reason(rest));
    }
    if line == STOPPED {
        return Progress::Stopped;
    }
    const FIXED: [(&str, Progress); 12] = [
        ("connected as worker ", Progress::Connected),
        ("connecting again: ", Progress::FreshSession),
        (CONNECTING, Progress::Connecting),
        (
            "the connection to the coordinator was lost",
            Progress::ConnectionLost,
        ),
        (
            "the coordinator turned the connection away",
            Progress::TurnedAway,
        ),
        ("draining: ", Progress::Draining),
        ("certificate renewed", Progress::Renewed),
        (
            "the renewed certificate was refused",
            Progress::RenewalRefused,
        ),
        (
            "couldn't save the renewed credentials",
            Progress::RenewalUnsaved,
        ),
        ("stopping: handing ", Progress::HandingBack),
        (
            "stopping: the coordinator didn't take the work back",
            Progress::HandbackTimedOut,
        ),
        (DRAINED, Progress::Drained),
    ];
    FIXED
        .iter()
        .find(|(prefix, _)| line.starts_with(prefix))
        .map_or(Progress::Other, |&(_, p)| p)
}

/// Why a connection failed, from `ClientError`'s fixed texts; `other` for
/// the link's and the protocol's own errors (TLS, framing), whose text
/// isn't logged.
fn connect_reason(error: &str) -> &'static str {
    const REASONS: [(&str, &str); 7] = [
        ("couldn't reach the coordinator", "unreachable"),
        ("the coordinator didn't answer in time", "timeout"),
        ("the coordinator refused", "refused"),
        ("the coordinator stopped this worker", "stopped"),
        ("the coordinator broke the cluster protocol", "protocol"),
        ("request over a protocol limit", "invalid"),
        ("the session has ended", "closed"),
    ];
    REASONS
        .iter()
        .find(|(prefix, _)| error.starts_with(prefix))
        .map_or("other", |&(_, reason)| reason)
}

/// Logs one progress line as its `worker.*` event (X-worker-service-log).
fn log_progress(line: &str) {
    use crate::logging::events as ev;
    use lodestar_log::{Count, log_event};
    match classify(line) {
        Progress::Connecting => log_event!(ev::WORKER_CONNECTING),
        Progress::Connected => log_event!(ev::WORKER_CONNECTED),
        Progress::FreshSession => log_event!(ev::WORKER_FRESH_SESSION),
        Progress::ConnectionLost => log_event!(ev::WORKER_CONNECTION_LOST),
        Progress::TurnedAway => log_event!(ev::WORKER_TURNED_AWAY),
        Progress::ConnectFailed(reason) => {
            log_event!(ev::WORKER_CONNECT_FAILED, reason = reason);
        }
        Progress::Retrying { wait_ms } => {
            log_event!(ev::WORKER_RETRYING, wait_ms = Count(wait_ms));
        }
        Progress::Draining => log_event!(ev::WORKER_DRAINING),
        Progress::ClockSkewed { seconds } => {
            log_event!(ev::WORKER_CLOCK_SKEWED, seconds = Count(seconds));
        }
        Progress::Renewed => log_event!(ev::WORKER_RENEWED),
        Progress::RenewalRefused => log_event!(ev::WORKER_RENEWAL_REFUSED),
        Progress::RenewalUnsaved => log_event!(ev::WORKER_RENEWAL_UNSAVED),
        Progress::HandingBack => log_event!(ev::WORKER_HANDING_BACK),
        Progress::HandbackTimedOut => log_event!(ev::WORKER_HANDBACK_TIMED_OUT),
        Progress::Stopped => log_event!(ev::WORKER_STOPPED),
        Progress::Drained => log_event!(ev::WORKER_DRAINED),
        Progress::Other => log_event!(ev::WORKER_STATUS),
    }
}

/// The fixed reason a stop the user has to act on is logged with; none
/// for a plain stop, whose line is logged already.
fn exit_reason(exit: &Exit) -> Option<&'static str> {
    match exit {
        Exit::Shutdown | Exit::Drained => None,
        Exit::Revoked => Some("revoked"),
        Exit::Expired => Some("expired"),
        Exit::Outdated { .. } => Some("outdated"),
        Exit::IdentityMismatch => Some("identity_mismatch"),
        Exit::Replaced => Some("replaced"),
    }
}

/// The environment as a service sees it: never `LODESTAR_TOKEN`,
/// `LODESTAR_TOKEN_IGNORED` or `LODESTAR_JOIN`, so a service never joins,
/// whatever its environment holds. It runs from saved credentials only.
#[cfg_attr(not(windows), allow(dead_code))]
fn never_joins(env: &dyn Fn(&str) -> Option<String>, k: &str) -> Option<String> {
    match k {
        "LODESTAR_TOKEN" | "LODESTAR_TOKEN_IGNORED" | "LODESTAR_JOIN" => None,
        _ => env(k),
    }
}

/// Why `--join-only` refuses a folder that has already joined. It names
/// the worker, never a token.
fn already_joined(name: Option<&str>) -> String {
    let who = name.map_or_else(String::new, |n| format!(" as worker {n}"));
    format!(
        "this folder has already joined a coordinator{who}, so --join-only did nothing. To \
         keep it, run `lodestar worker`; to join again, remove the worker in Settings → \
         Workers and start from an empty data folder (on Windows, uninstall with \
         REMOVE_DATA=1)."
    )
}

fn run_with(
    config: &Config,
    args: WorkerArgs,
    env: &dyn Fn(&str) -> Option<String>,
    shutdown: impl Future<Output = ()> + Send + 'static,
    report: Report,
    exits: Exits,
) -> Outcome {
    let layout = Layout::new(args.data.clone().unwrap_or_else(|| config.data_dir.clone()));
    if layout.is_coordinators() {
        return Err(Failure::Refused(format!(
            "{} is a coordinator's data folder. Give the worker a folder of its own with --data.",
            layout.data.display()
        )));
    }
    let Some(_lock) = layout
        .lock()
        .map_err(failed("locking the worker's folder"))?
    else {
        return Err(Failure::Refused(format!(
            "another `lodestar worker` is using {}. Stop it first.",
            layout.data.display()
        )));
    };
    if args.rotate_key {
        return match worker::rotate_key(&layout).map_err(failed("rotating the secrets key"))? {
            true => {
                eprintln!("The secrets key was rotated and the worker's credentials re-sealed.");
                Ok(())
            }
            false => {
                eprintln!("The secrets key was rotated. This worker hasn't joined yet.");
                Ok(())
            }
        };
    }
    // Before a join: a bad crawl interface would only fail the run after
    // the token was spent.
    let vpn = crawl_interface(args.interface.as_deref(), config, env)?;
    for w in interface_overridden(args.interface.as_deref(), config, env) {
        report(w);
    }
    let join_only = args.join_only;
    // Before anything else is read or created: a joined folder is refused
    // even if its key can't be read. The name is shown only if the key
    // already exists and opens: `load` would create a missing key.
    if join_only && layout.is_joined() {
        let key = layout
            .data
            .join(lodestar_integrations::SecretStore::KEY_FILE);
        let name = key
            .is_file()
            .then(|| layout.load().ok().flatten())
            .flatten()
            .map(|c| c.name().to_owned());
        return Err(Failure::Refused(already_joined(name.as_deref())));
    }
    let joined = layout
        .load()
        .map_err(failed("reading the credentials"))?
        .map(|c| c.name().to_owned());
    let plan = plan(&args, env, joined.is_some())?;
    for w in &plan.warnings {
        report(w);
    }
    block_on(async move {
        let clock: Arc<dyn lodestar_cluster::Clock> = Arc::new(SystemClock);
        if let Some((url, source)) = plan.join {
            join(&layout, &url, source, joined, clock.clone(), &report).await?;
        }
        if join_only {
            // Saved and done: the service (or the next `lodestar worker`)
            // runs it from the saved credentials.
            return Ok(());
        }
        let creds = match layout.load().map_err(failed("reading the credentials"))? {
            Some(c) => c,
            None => {
                return Err(Failure::Failed(format!(
                    "this worker hasn't joined a coordinator yet: {JOIN_AGAIN}"
                )));
            }
        };
        let addr = layout
            .load_address()
            .map_err(failed("reading the coordinator's address"))?
            .ok_or_else(|| {
                Failure::Failed(format!(
                    "the coordinator's address is missing: {JOIN_AGAIN}"
                ))
            })?;
        report(&format!("{CONNECTING}{addr}"));
        let settings = Settings::default();
        // X-vpn-bind-worker: one guard watches the crawl interface, as in
        // `serve` (X-vpn-bind); the DHT and the fetches pin their sockets
        // to it and hold while it's down. Without one, nothing changes.
        let vpn = vpn.map(lodestar_network_policy::iface::Guard::new);
        if let Some(guard) = &vpn {
            tokio::spawn(
                guard
                    .clone()
                    .run(lodestar_network_policy::iface::CHECK_EVERY),
            );
        }
        let fetcher = Arc::new(lodestar_sources::pool::PeerWireFetcher(fetch_options(
            vpn.clone(),
        )));
        let mut runtime_config = crate::worker::runtime::Config::new(creds.worker(), fetcher);
        runtime_config.vpn = vpn;
        // The worker's DHT (WK-10c): the `[dht]` settings, its state in
        // the worker's own folder; the shard and intensity come from Assign.
        runtime_config.dht = config.dht.enabled.then(|| lodestar_dht::node::Config {
            state_path: Some(layout.data.join("dht-state.bin")),
            ..config.dht_config()
        });
        // The spool (WK-11): `<data>/spool`, sealed with the worker's key.
        runtime_config.spool = Some(
            crate::worker::spool::SpoolConfig::for_layout(&layout)
                .map_err(failed("opening the spool"))?,
        );
        let runtime = crate::worker::runtime::Runtime::start(runtime_config);
        let worker = Worker {
            layout,
            creds,
            connect: Tcp {
                addr,
                clock: clock.clone(),
                within: settings.connect_timeout,
            },
            clock,
            settings,
            report: report.clone(),
            jitter: random_jitter,
            wait: sleep(),
        };
        let dht = runtime.dht_running();
        let failed = runtime.failed();
        let stage_failed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = stage_failed.clone();
        let stop = async move {
            tokio::select! {
                () = shutdown => {}
                () = failed => flag.store(true, std::sync::atomic::Ordering::Relaxed),
            }
        };
        let exit = worker.run(runtime, stop).await;
        // The dropped runtime stops its DHT, which saves its state (its
        // routing table, ids and restart proof) before the process exits.
        if let Some(dht) = dht {
            crate::worker::dht::stopped(dht).await;
        }
        if stage_failed.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(Failure::Failed(
                "the worker's fetch or prepare stage stopped unexpectedly (a bug; see the log). \
                 Start the worker again; Docker and the service manager do this by themselves."
                    .to_owned(),
            ));
        }
        if exits == Exits::Logged
            && let Some(reason) = exit_reason(&exit)
        {
            lodestar_log::log_event!(crate::logging::events::WORKER_EXITED, reason = reason);
        }
        finish(exit, &report)
    })
}

async fn join(
    layout: &Layout,
    url: &str,
    source: TokenSource,
    already: Option<String>,
    clock: Arc<dyn lodestar_cluster::Clock>,
    report: &Report,
) -> Outcome {
    let addr =
        worker::parse_coordinator(url).map_err(|e| Failure::Failed(format!("--join: {e}")))?;
    let token = match source {
        TokenSource::File(path) if path == Path::new("-") => {
            use std::io::IsTerminal;
            let stdin = std::io::stdin();
            if stdin.is_terminal() {
                report("paste the join token, press Enter, then Ctrl-D");
            }
            read_join_token(stdin.lock()).map_err(|e| Failure::Failed(e.to_string()))
        }
        TokenSource::File(path) => {
            read_join_token_file(&path).map_err(|e| Failure::Failed(e.to_string()))
        }
        TokenSource::Env(text) => {
            parse_and_wipe(text).map_err(|e| Failure::Failed(format!("LODESTAR_TOKEN: {e}")))
        }
    }?;
    match worker::join(layout, &addr, token, clock).await {
        Ok(creds) => {
            report(&format!("joined {addr} as worker {}", creds.name()));
            Ok(())
        }
        Err(e @ JoinFailure::Refused) => Err(Failure::Failed(match already {
            Some(name) => format!(
                "{e} This folder is already joined as worker {name}: to keep using that, \
                 start it without --join and --token-file."
            ),
            None => e.to_string(),
        })),
        Err(e) => Err(Failure::Failed(e.to_string())),
    }
}

/// Parses the variable's copy of the token, then zeroes that copy. (The
/// process's own environment still holds it; plan Q2 accepted that for a
/// first join.)
fn parse_and_wipe(text: String) -> Result<JoinToken, lodestar_cluster::TokenFormatError> {
    let mut bytes = text.into_bytes();
    let parsed = std::str::from_utf8(&bytes)
        .map_err(|_| lodestar_cluster::TokenFormatError::Encoding)
        .and_then(JoinToken::parse);
    bytes.fill(0);
    std::hint::black_box(&bytes);
    parsed
}

/// One plain line for how the worker stopped; an error for the ones the
/// user has to act on.
fn finish(exit: Exit, report: &Report) -> Outcome {
    match exit {
        Exit::Shutdown => {
            report(STOPPED);
            Ok(())
        }
        Exit::Drained => {
            report(DRAINED);
            Ok(())
        }
        Exit::Revoked => Err(Failure::Failed(format!(
            "this worker was removed from the cluster, so it stopped. To add it again, {JOIN_AGAIN}"
        ))),
        Exit::Expired => Err(Failure::Failed(format!(
            "this worker's certificate expired (it was offline too long to renew it), so it \
             stopped. To add it again, {JOIN_AGAIN}"
        ))),
        Exit::Outdated { coordinator_major } => Err(Failure::Failed(format!(
            "the coordinator runs cluster protocol {coordinator_major}, which this version \
             doesn't speak. Update Lodestar on this machine to the coordinator's version."
        ))),
        Exit::IdentityMismatch => Err(Failure::Failed(
            "the coordinator didn't accept this worker's identity. Join again.".to_owned(),
        )),
        Exit::Replaced => Err(Failure::Failed(
            "another worker with these credentials connected, so this one stopped. Run one \
             copy per data folder, and don't copy a joined folder to another machine."
                .to_owned(),
        )),
    }
}

fn block_on(f: impl Future<Output = Outcome>) -> Outcome {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(failed("starting the runtime"))?;
    let out = runtime.block_on(f);
    // A blocking task still running (a stuck file operation) can't hold the
    // exit, or a service's stop, without limit: `serve` does the same.
    runtime.shutdown_timeout(crate::services::RUNTIME_GRACE);
    out
}

/// The worker's fetch options (WK-10b's budget: dicts up to
/// `MAX_METADATA`, reserved against the pool's 4 MiB before they're
/// requested), with its dials pinned to the crawl interface's guard, if
/// any (X-vpn-bind-worker).
fn fetch_options(
    vpn: Option<Arc<lodestar_network_policy::iface::Guard>>,
) -> lodestar_peer_wire::FetchOptions {
    lodestar_peer_wire::FetchOptions {
        max_metadata: crate::worker::runtime::MAX_METADATA,
        guard: vpn,
        ..lodestar_peer_wire::FetchOptions::default()
    }
}

/// X-vpn-bind-worker: the network interface the worker's crawl is limited
/// to, `None` for any route. `--interface` (`flag`) wins over
/// [`INTERFACE_ENV`], which wins over `dht.interface` (which the config's
/// load already checked); an empty or blank flag refuses
/// (X-vpn-worker-flag). The same rules as `serve`'s (`config.rs`): the
/// platform's name rule, and only the unspecified `dht.bind` addresses
/// with an interface.
/// The sources `--interface` wins over, as lines to report: the variable
/// and the file, each only when it's set (non-blank). They name the
/// source, never a value.
fn interface_overridden(
    flag: Option<&str>,
    config: &Config,
    env: &dyn Fn(&str) -> Option<String>,
) -> Vec<&'static str> {
    let set = |v: Option<String>| v.is_some_and(|v| !v.trim().is_empty());
    let mut lines = Vec::new();
    if flag.is_some() {
        if set(env(INTERFACE_ENV)) {
            lines.push(INTERFACE_ENV_OVERRIDDEN);
        }
        if set(config.dht.interface.clone()) {
            lines.push(INTERFACE_FILE_OVERRIDDEN);
        }
    }
    lines
}

fn crawl_interface(
    flag: Option<&str>,
    config: &Config,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<Option<lodestar_network_policy::iface::Interface>, Failure> {
    if flag.is_some_and(|v| v.trim().is_empty()) {
        return Err(Failure::Failed(INTERFACE_FLAG_BLANK.to_owned()));
    }
    let from_env = env(INTERFACE_ENV).filter(|v| !v.trim().is_empty());
    let (name, from) = match (flag, &from_env) {
        (Some(v), _) => (Some(v), INTERFACE_FLAG),
        (None, Some(v)) => (Some(v.as_str()), INTERFACE_ENV),
        (None, None) => (config.dht.interface.as_deref(), "dht.interface"),
    };
    let iface = crate::config::crawl_interface_name(name)
        .map_err(|e| Failure::Failed(format!("{from}: {e}")))?;
    if iface.is_some() && !crate::config::bind_allows_interface(&config.dht.bind) {
        return Err(Failure::Failed(format!(
            "{from}: {}",
            crate::config::BIND_WITH_INTERFACE
        )));
    }
    Ok(iface)
}

/// X-vpn-logs: the worker's own crawl interface refusals, word for word as
/// it gives them, for the Windows service's log
/// (`windows::service::fixed_config_refusals`): a variable that isn't text,
/// a blank `--interface`, and for each source (`--interface`,
/// [`INTERFACE_ENV`], `dht.interface`) a name this platform's rule refuses
/// and a specific `dht.bind` address with an interface. Every one is a
/// fixed text: each is made by [`crawl_interface`] itself from made-up
/// settings, so it follows any change to the wording, and none of them
/// holds the value it refused.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn fixed_refusals() -> Vec<String> {
    // A newline is refused by Linux's rule and Windows' alike.
    const BAD: &str = "wg\n0";
    let specific = || {
        let mut c = Config::default();
        c.dht.bind = vec![std::net::SocketAddr::from(([127, 0, 0, 1], 6881))];
        c
    };
    let refused = |flag: Option<&str>, config: &Config, var: Option<&str>| match crawl_interface(
        flag,
        config,
        &|k: &str| {
            (k == INTERFACE_ENV)
                .then(|| var.map(str::to_owned))
                .flatten()
        },
    ) {
        Err(Failure::Failed(why)) => Some(why),
        _ => None,
    };
    let plain = Config::default();
    let mut file = Config::default();
    file.dht.interface = Some(BAD.to_owned());
    let mut file_specific = specific();
    file_specific.dht.interface = Some("wg0".to_owned());
    let mut texts = vec![INTERFACE_ENV_NOT_TEXT.to_owned()];
    texts.extend(
        [
            refused(Some(" "), &plain, None),
            refused(Some(BAD), &plain, None),
            refused(Some("wg0"), &specific(), None),
            refused(None, &plain, Some(BAD)),
            refused(None, &specific(), Some("wg0")),
            refused(None, &file, None),
            refused(None, &file_specific, None),
        ]
        .into_iter()
        .flatten(),
    );
    texts
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use crate::cli::{Cli, Command};

    use super::*;

    /// X-vpn-bind-worker: the crawl interface comes from
    /// `LODESTAR_DHT_INTERFACE`, else `dht.interface`; unset, empty or
    /// blank is any route.
    #[test]
    fn the_crawl_interface_comes_from_the_variable_or_the_file() {
        let none = |_: &str| None;
        let var = |v: &'static str| move |k: &str| (k == INTERFACE_ENV).then(|| v.to_owned());
        let name = |config: &Config, env: &dyn Fn(&str) -> Option<String>| {
            crawl_interface(None, config, env)
                .unwrap()
                .map(|i| i.name().to_owned())
        };
        let mut config = Config::default();
        assert_eq!(name(&config, &none), None, "unset: any route");
        assert_eq!(name(&config, &var("")), None, "empty: any route");
        assert_eq!(name(&config, &var("  ")), None, "blank: any route");
        assert_eq!(name(&config, &var("wg0")).as_deref(), Some("wg0"));
        config.dht.interface = Some(String::new());
        assert_eq!(name(&config, &none), None, "empty in the file: any route");
        config.dht.interface = Some("tun0".into());
        assert_eq!(name(&config, &none).as_deref(), Some("tun0"));
        assert_eq!(
            name(&config, &var("wg0")).as_deref(),
            Some("wg0"),
            "the variable wins over the file"
        );
        assert_eq!(
            name(&config, &var(" ")).as_deref(),
            Some("tun0"),
            "a blank variable leaves the file's"
        );
    }

    /// The same rules as `serve`'s: a name the platform refuses, or a
    /// specific `dht.bind` address with an interface, fails the start,
    /// naming where the value came from. A name is never trimmed into a
    /// valid one.
    #[test]
    fn a_bad_crawl_interface_fails_the_start() {
        let var = |v: &'static str| move |k: &str| (k == INTERFACE_ENV).then(|| v.to_owned());
        let failed = |config: &Config, env: &dyn Fn(&str) -> Option<String>| match crawl_interface(
            None, config, env,
        ) {
            Err(Failure::Failed(why)) => why,
            other => panic!("started: {other:?}"),
        };
        let config = Config::default();
        // Bad on every platform: a control character.
        let why = failed(&config, &var("wg\u{1}0"));
        assert!(why.starts_with(INTERFACE_ENV), "{why}");
        #[cfg(not(windows))]
        {
            // Linux's rule (`dev_valid_name`): no space, at most 15 bytes.
            assert!(failed(&config, &var(" wg0")).starts_with(INTERFACE_ENV));
            assert!(failed(&config, &var("an-interface-name")).starts_with(INTERFACE_ENV));
        }
        let mut specific = Config::default();
        specific.dht.bind = vec!["192.0.2.1:6881".parse().unwrap()];
        let why = failed(&specific, &var("wg0"));
        assert!(why.contains(crate::config::BIND_WITH_INTERFACE), "{why}");
        specific.dht.interface = Some("wg0".into());
        let why = failed(&specific, &|_: &str| None);
        assert!(why.starts_with("dht.interface"), "{why}");
        // Without an interface a specific bind is fine, as before.
        specific.dht.interface = None;
        assert!(
            crawl_interface(None, &specific, &|_: &str| None)
                .unwrap()
                .is_none()
        );
    }

    /// X-vpn-worker-flag: `--interface` wins over the variable and the
    /// file, and a blank variable under it changes nothing.
    #[test]
    fn the_interface_flag_wins_over_the_variable_and_the_file() {
        let none = |_: &str| None;
        let var = |v: &'static str| move |k: &str| (k == INTERFACE_ENV).then(|| v.to_owned());
        let name = |flag: Option<&str>, config: &Config, env: &dyn Fn(&str) -> Option<String>| {
            crawl_interface(flag, config, env)
                .unwrap()
                .map(|i| i.name().to_owned())
        };
        let mut config = Config::default();
        assert_eq!(name(Some("wg1"), &config, &none).as_deref(), Some("wg1"));
        assert_eq!(
            name(Some("wg1"), &config, &var("wg0")).as_deref(),
            Some("wg1"),
            "the flag wins over the variable"
        );
        config.dht.interface = Some("tun0".into());
        assert_eq!(
            name(Some("wg1"), &config, &none).as_deref(),
            Some("wg1"),
            "the flag wins over the file"
        );
        assert_eq!(
            name(Some("wg1"), &config, &var("wg0")).as_deref(),
            Some("wg1"),
            "the flag wins over both"
        );
        assert_eq!(
            name(Some("wg1"), &config, &var(" ")).as_deref(),
            Some("wg1")
        );
        // Without the flag, the order is as before.
        assert_eq!(name(None, &config, &var("wg0")).as_deref(), Some("wg0"));
        assert_eq!(name(None, &config, &none).as_deref(), Some("tun0"));
    }

    /// An empty or blank `--interface` refuses the start, even with the
    /// variable or the file set: a flag given empty is a mistake, never
    /// "any route" or a fall back to the others. A bad name, or a specific
    /// `dht.bind` with the flag, fails naming the flag; a name is never
    /// trimmed into a valid one.
    #[test]
    fn a_blank_or_bad_interface_flag_refuses_the_start() {
        let none = |_: &str| None;
        let var = |k: &str| (k == INTERFACE_ENV).then(|| "wg0".to_owned());
        let failed = |flag: &str, config: &Config, env: &dyn Fn(&str) -> Option<String>| {
            match crawl_interface(Some(flag), config, env) {
                Err(Failure::Failed(why)) => why,
                other => panic!("{flag:?} started: {other:?}"),
            }
        };
        let mut config = Config::default();
        for blank in ["", " ", "\t"] {
            assert_eq!(failed(blank, &config, &none), INTERFACE_FLAG_BLANK);
            assert_eq!(failed(blank, &config, &var), INTERFACE_FLAG_BLANK);
        }
        config.dht.interface = Some("tun0".into());
        assert_eq!(failed("", &config, &var), INTERFACE_FLAG_BLANK);
        // Bad on every platform: a control character.
        let why = failed("wg\u{1}0", &config, &var);
        assert!(why.starts_with("--interface: "), "{why}");
        #[cfg(not(windows))]
        {
            // Linux's rule (`dev_valid_name`): no space, at most 15 bytes.
            assert!(failed(" wg0", &config, &var).starts_with("--interface: "));
            assert!(failed("an-interface-name", &config, &var).starts_with("--interface: "));
        }
        let mut specific = Config::default();
        specific.dht.bind = vec!["192.0.2.1:6881".parse().unwrap()];
        let why = failed("wg0", &specific, &none);
        assert!(
            why.starts_with("--interface: ") && why.contains(crate::config::BIND_WITH_INTERFACE),
            "{why}"
        );
    }

    /// `--interface` parses into the worker's arguments; a value that isn't
    /// valid Unicode refuses at parse time (never read as unset), and a
    /// rotation, which crawls nothing, refuses the flag.
    #[test]
    fn the_interface_flag_parses_and_refuses_what_it_cant_use() {
        let cli = parse(&["worker", "--interface", "wg0"]).unwrap();
        let Some(Command::Worker(a)) = cli.command else {
            panic!("not a worker command");
        };
        assert_eq!(a.interface.as_deref(), Some("wg0"));
        let cli = parse(&["worker", "--interface", ""]).unwrap();
        let Some(Command::Worker(a)) = cli.command else {
            panic!("not a worker command");
        };
        assert_eq!(a.interface.as_deref(), Some(""), "refused at the start");
        assert!(parse(&["worker", "--interface"]).is_err());
        assert!(parse(&["worker", "--rotate-key", "--interface", "wg0"]).is_err());
        // A join-only run saves no interface, so the flag would be dropped
        // for the runs after it: refused rather than ignored.
        assert!(
            parse(&[
                "worker",
                "--join",
                "https://c:8091",
                "--token-file",
                "t",
                "--join-only",
                "--interface",
                "wg0",
            ])
            .is_err()
        );
        assert!(
            parse(&[
                "worker",
                "--join",
                "https://c:8091",
                "--token-file",
                "t",
                "--interface",
                "wg0"
            ])
            .is_ok()
        );
        #[cfg(unix)]
        let bad = {
            use std::os::unix::ffi::OsStrExt;
            std::ffi::OsStr::from_bytes(b"wg\xff0").to_owned()
        };
        #[cfg(windows)]
        let bad = {
            use std::os::windows::ffi::OsStringExt;
            // An unpaired surrogate.
            std::ffi::OsString::from_wide(&[0x77, 0x67, 0xD800, 0x30])
        };
        assert!(bad.to_str().is_none());
        let args: Vec<std::ffi::OsString> = vec![
            "lodestar".into(),
            "worker".into(),
            "--interface".into(),
            bad,
        ];
        assert!(Cli::try_parse_from(args).is_err());
    }

    /// When `--interface` wins over a set variable or file, the worker says
    /// so, naming the source and never a value; nothing is said without the
    /// flag or with the others unset or blank.
    #[test]
    fn the_interface_flag_says_what_it_overrides() {
        let none = |_: &str| None;
        let var = |v: &'static str| move |k: &str| (k == INTERFACE_ENV).then(|| v.to_owned());
        let mut config = Config::default();
        assert!(interface_overridden(Some("wg1"), &config, &none).is_empty());
        assert!(interface_overridden(Some("wg1"), &config, &var(" ")).is_empty());
        assert!(interface_overridden(None, &config, &var("wg0")).is_empty());
        assert_eq!(
            interface_overridden(Some("wg1"), &config, &var("wg0")),
            vec![INTERFACE_ENV_OVERRIDDEN]
        );
        config.dht.interface = Some("tun0".into());
        assert!(interface_overridden(None, &config, &var("wg0")).is_empty());
        assert_eq!(
            interface_overridden(Some("wg1"), &config, &none),
            vec![INTERFACE_FILE_OVERRIDDEN]
        );
        assert_eq!(
            interface_overridden(Some("wg1"), &config, &var("wg0")),
            vec![INTERFACE_ENV_OVERRIDDEN, INTERFACE_FILE_OVERRIDDEN]
        );
        for line in [INTERFACE_ENV_OVERRIDDEN, INTERFACE_FILE_OVERRIDDEN] {
            assert!(!line.contains("wg") && !line.contains("tun0"), "{line}");
        }
    }

    /// A blank `--interface` refuses before a join, so a one-time token
    /// isn't spent (nor even read) for a worker that can't run.
    #[test]
    fn a_blank_interface_flag_refuses_before_the_join() {
        let dir = tempfile::tempdir().unwrap();
        let config = Config::load(None, |_| None).unwrap();
        let args = WorkerArgs {
            join: Some("https://127.0.0.1:1".into()),
            token_file: Some(dir.path().join("no-such-token")),
            data: Some(dir.path().to_path_buf()),
            rotate_key: false,
            join_only: false,
            interface: Some(" ".into()),
        };
        let Err(Failure::Failed(m)) = run_with(
            &config,
            args,
            &|_| None,
            std::future::pending(),
            quiet(),
            Exits::Printed,
        ) else {
            panic!("not refused");
        };
        assert_eq!(m, INTERFACE_FLAG_BLANK);
        // Nothing joined, and no key made for a join.
        assert!(!Layout::new(dir.path()).is_joined());
        assert!(!dir.path().join("secrets.key").exists());
    }

    /// The Windows service runs only a plain `worker` command line, so its
    /// worker takes the crawl interface from the variable or config.toml:
    /// `worker --interface` isn't a service command line.
    #[test]
    fn a_service_worker_takes_no_interface_flag() {
        let role = |args: &[&str]| {
            crate::windows::service::service_command(
                std::iter::once("lodestar").chain(args.iter().copied()),
            )
            .map(|c| c.role)
        };
        assert_eq!(
            role(&["worker"]),
            Some(crate::windows::service::Role::Worker)
        );
        assert_eq!(role(&["worker", "--interface", "wg0"]), None);
    }

    /// The worker's dials carry the crawl interface's guard, and its
    /// metadata budget either way.
    #[test]
    fn the_fetcher_dials_through_the_crawl_interface() {
        let plain = fetch_options(None);
        assert!(plain.guard.is_none());
        assert_eq!(plain.max_metadata, crate::worker::runtime::MAX_METADATA);
        let guard = lodestar_network_policy::iface::Guard::with_probe(
            lodestar_network_policy::iface::Interface::parse("wg0").unwrap(),
            |_| Err(lodestar_network_policy::iface::Down::Missing),
        );
        let pinned = fetch_options(Some(guard.clone()));
        assert!(
            pinned
                .guard
                .as_ref()
                .is_some_and(|g| Arc::ptr_eq(g, &guard))
        );
        assert_eq!(pinned.max_metadata, crate::worker::runtime::MAX_METADATA);
    }

    /// An `LODESTAR_DHT_INTERFACE` that isn't valid Unicode refuses the
    /// start instead of reading as unset (any route); other variables
    /// still read as unset, and a valid name passes through.
    #[test]
    fn an_undecodable_crawl_interface_refuses_the_start() {
        #[cfg(unix)]
        let bad = {
            use std::os::unix::ffi::OsStrExt;
            std::ffi::OsStr::from_bytes(b"wg\xff0").to_owned()
        };
        #[cfg(windows)]
        let bad = {
            use std::os::windows::ffi::OsStringExt;
            // An unpaired surrogate.
            std::ffi::OsString::from_wide(&[0x77, 0x67, 0xD800, 0x30])
        };
        assert!(bad.to_str().is_none());
        let with = |key: &'static str, value: std::ffi::OsString| {
            move |k: &str| (k == key).then(|| value.clone())
        };
        let Err(Failure::Failed(why)) = process_env(with(INTERFACE_ENV, bad.clone())) else {
            panic!("an undecodable interface read as unset");
        };
        assert!(why.starts_with(INTERFACE_ENV), "{why}");
        // X-vpn-logs: word for word one of the texts the service may log.
        assert!(fixed_refusals().contains(&why), "{why}");
        let env = process_env(with("LODESTAR_JOIN", bad)).expect("another variable");
        assert_eq!(env("LODESTAR_JOIN"), None);
        let env = process_env(with(INTERFACE_ENV, "wg0".into())).expect("a valid name");
        assert_eq!(env(INTERFACE_ENV).as_deref(), Some("wg0"));
        assert_eq!(env("LODESTAR_JOIN"), None);
    }

    /// X-vpn-logs: the worker's fixed crawl interface refusals are the ones
    /// it really gives, one per refusal and source, and none holds the
    /// value it refused, so the service may log them word for word.
    #[test]
    fn the_fixed_refusals_are_the_real_ones_and_hold_no_value() {
        let fixed = fixed_refusals();
        assert_eq!(fixed.len(), 8, "{fixed:?}");
        let unique: std::collections::HashSet<&String> = fixed.iter().collect();
        assert_eq!(unique.len(), fixed.len(), "{fixed:?}");
        for text in &fixed {
            for value in ["wg\n0", "127.0.0.1", "192.0.2.5"] {
                assert!(!text.contains(value), "{text}");
            }
            assert!(!text.contains('\n'), "{text}");
        }
        // Refusals made from other values than the made-up ones read the
        // same: the value never shows.
        let var = |v: &'static str| move |k: &str| (k == INTERFACE_ENV).then(|| v.to_owned());
        let real = |flag: Option<&str>, config: &Config, env: &dyn Fn(&str) -> Option<String>| {
            match crawl_interface(flag, config, env) {
                Err(Failure::Failed(why)) => why,
                other => panic!("not refused: {other:?}"),
            }
        };
        let none = |_: &str| None;
        let mut specific = Config::default();
        specific.dht.bind = vec!["192.0.2.5:6881".parse().unwrap()];
        for why in [
            real(Some(""), &Config::default(), &none),
            real(Some("a\tb"), &Config::default(), &none),
            real(Some("tun7"), &specific, &none),
            real(None, &Config::default(), &var("a\u{1}b")),
            real(None, &specific, &var("tun7")),
        ] {
            assert!(fixed.contains(&why), "{why}");
        }
        assert!(fixed.contains(&INTERFACE_FLAG_BLANK.to_owned()));
    }

    /// `lodestar worker --help` says how to limit the crawl to one
    /// interface.
    #[test]
    fn the_help_names_the_crawl_interface() {
        let Err(e) = parse(&["worker", "--help"]) else {
            panic!("--help parsed");
        };
        let help = e.to_string();
        assert!(help.contains(INTERFACE_ENV), "{help}");
        assert!(help.contains("dht.interface"), "{help}");
        assert!(help.contains("--interface <NAME>"), "{help}");
        // Clap may wrap the note: compare its words.
        let words = help.split_whitespace().collect::<Vec<_>>().join(" ");
        for said in [
            "The flag wins over the variable, and the variable over config.toml.",
            "The Windows service's worker takes the variable or config.toml, not the flag.",
        ] {
            assert!(words.contains(said), "{help}");
        }
    }

    fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(std::iter::once("lodestar").chain(args.iter().copied()))
    }

    /// Set once, and never over your own, whatever the variable's case.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_allocators_delay_is_set_once_and_never_over_yours() {
        let of = |set: &[&str]| purge_delay(set.iter().map(std::ffi::OsString::from));
        assert_eq!(of(&["PATH", "MIMALLOC_ALLOW_THP"]), Some("10"));
        for yours in [PURGE_DELAY, "mimalloc_purge_delay", "MIMALLOC_RESET_DELAY"] {
            assert_eq!(of(&["PATH", yours]), None, "{yours}");
        }
    }

    #[test]
    fn the_token_comes_only_from_a_file_or_stdin() {
        let cli = parse(&["worker", "--join", "https://c:8091", "--token-file", "-"]).unwrap();
        assert_eq!(
            cli.command,
            Some(Command::Worker(WorkerArgs {
                join: Some("https://c:8091".into()),
                token_file: Some("-".into()),
                data: None,
                rotate_key: false,
                join_only: false,
                interface: None,
            }))
        );
        // No flag takes the token itself.
        for flag in ["--token", "--join-token", "--secret"] {
            assert!(parse(&["worker", flag, "lsj1x"]).is_err(), "{flag}");
        }
        // A token file needs an address, and a rotation joins nothing.
        // (`--join` alone is for LODESTAR_TOKEN, checked in `plan`.)
        assert!(parse(&["worker", "--join", "https://c"]).is_ok());
        assert!(parse(&["worker", "--token-file", "t"]).is_err());
        assert!(parse(&["worker", "--rotate-key", "--join", "c", "--token-file", "t"]).is_err());
        assert!(parse(&["worker", "--data", "/w", "--rotate-key"]).is_ok());
    }

    fn quiet() -> Report {
        Arc::new(|_: &str| {})
    }

    fn args(join: Option<&str>, token_file: Option<&str>) -> WorkerArgs {
        WorkerArgs {
            join: join.map(Into::into),
            token_file: token_file.map(Into::into),
            data: None,
            rotate_key: false,
            join_only: false,
            interface: None,
        }
    }

    #[test]
    fn lodestar_token_is_for_the_first_join_only() {
        let token = "lsj1secret".to_owned();
        let env = |k: &str| match k {
            "LODESTAR_TOKEN" => Some(token.clone()),
            "LODESTAR_JOIN" => Some("https://c:8091".to_owned()),
            _ => None,
        };
        let none = |_: &str| None;
        // Not joined: the variable joins, at LODESTAR_JOIN or --join.
        assert_eq!(
            plan(&args(None, None), &env, false).unwrap(),
            Plan {
                join: Some(("https://c:8091".into(), TokenSource::Env(token.clone()))),
                warnings: vec![],
            }
        );
        let only_token = |k: &str| (k == "LODESTAR_TOKEN").then(|| token.clone());
        assert_eq!(
            plan(&args(Some("https://d"), None), &only_token, false)
                .unwrap()
                .join,
            Some(("https://d".into(), TokenSource::Env(token.clone())))
        );
        let Err(Failure::Failed(m)) = plan(&args(None, None), &only_token, false) else {
            panic!("no address");
        };
        assert!(m.contains("LODESTAR_JOIN") && !m.contains(&token), "{m}");
        // Joined: ignored, with the warning, and nothing joins.
        assert_eq!(
            plan(&args(None, None), &env, true).unwrap(),
            Plan {
                join: None,
                warnings: vec![ENV_TOKEN_STALE],
            }
        );
        // A token file wins, and says the variable is ignored.
        assert_eq!(
            plan(&args(Some("https://c"), Some("t")), &env, true).unwrap(),
            Plan {
                join: Some(("https://c".into(), TokenSource::File("t".into()))),
                warnings: vec![ENV_TOKEN_UNUSED],
            }
        );
        // A blank variable is unset, and --join alone needs a token.
        let blank = |k: &str| (k == "LODESTAR_TOKEN").then(|| " ".to_owned());
        assert_eq!(plan(&args(None, None), &blank, false).unwrap().join, None);
        assert!(plan(&args(Some("https://c"), None), &none, false).is_err());
        for w in [ENV_TOKEN_STALE, ENV_TOKEN_UNUSED] {
            assert!(!w.contains(&token));
        }
    }

    #[test]
    fn a_plan_never_prints_the_token() {
        let env = |k: &str| (k == "LODESTAR_TOKEN").then(|| "lsj1secretvalue".to_owned());
        let plan = plan(&args(Some("https://c"), None), &env, false).unwrap();
        let shown = format!("{plan:?}");
        assert!(
            !shown.contains("secretvalue") && shown.contains("Env(***)"),
            "{shown}"
        );
        // Joined: both the variable and --join are said to be ignored.
        let joined = plan_warnings(&args(Some("https://c"), None), &env);
        assert_eq!(joined, vec![ENV_TOKEN_STALE, JOIN_IGNORED]);
        assert!(!ENV_TOKEN_STALE.contains("  "), "{ENV_TOKEN_STALE}");
    }

    fn plan_warnings(a: &WorkerArgs, env: &dyn Fn(&str) -> Option<String>) -> Vec<&'static str> {
        plan(a, env, true).unwrap().warnings
    }

    #[test]
    fn data_is_the_configs_folder_too() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("config.toml"),
            "[cluster]\nenabled = true\n",
        )
        .unwrap();
        let worker = Command::Worker(WorkerArgs {
            join: None,
            token_file: None,
            data: Some(dir.path().to_path_buf()),
            rotate_key: false,
            join_only: false,
            interface: None,
        });
        let (config, _) = crate::cli::load_config(
            &worker,
            None,
            &crate::cli::Install::default(),
            |_| None,
            |_| Ok(()),
        )
        .unwrap();
        // The folder, and the config.toml read from it.
        assert_eq!(config.data_dir, dir.path());
        assert!(config.cluster.enabled);
        // Other commands keep LODESTAR_DATA_DIR.
        let (other, _) = crate::cli::load_config(
            &Command::Vacuum,
            None,
            &crate::cli::Install::default(),
            |_| None,
            |_| Ok(()),
        )
        .unwrap();
        assert_eq!(other.data_dir, std::path::PathBuf::from("data"));
    }

    #[test]
    fn a_restarted_image_still_warns() {
        let env = |k: &str| (k == TOKEN_IGNORED).then(|| "1".to_owned());
        assert_eq!(
            plan_warnings(&args(None, None), &env),
            vec![ENV_TOKEN_STALE_RESTARTED]
        );
        // With a token file: that one wins, and the variable is said to be
        // ignored.
        let unused = plan(&args(Some("https://c"), Some("t")), &env, false).unwrap();
        assert_eq!(unused.warnings, vec![ENV_TOKEN_UNUSED_RESTARTED]);
        // Set by hand, with no token: each line also says to remove the
        // marker, so neither is wrong (WK-2's review).
        for w in [ENV_TOKEN_STALE_RESTARTED, ENV_TOKEN_UNUSED_RESTARTED] {
            assert!(w.contains("remove LODESTAR_TOKEN_IGNORED"), "{w}");
            assert!(!w.contains("  "), "{w}");
        }
        // Not joined (the folder changed meanwhile): nothing to warn about.
        assert_eq!(
            plan(&args(None, None), &env, false).unwrap().warnings,
            Vec::<&str>::new()
        );
    }

    #[test]
    fn a_blank_data_dir_variable_counts_as_unset() {
        assert_eq!(non_blank(Some("".into())), None);
        assert_eq!(non_blank(None), None);
        assert_eq!(non_blank(Some("/data".into())), Some("/data".into()));
    }

    #[test]
    fn a_bad_variable_token_fails_without_showing_it() {
        let text = "lsj1notatokenatall".to_owned();
        let e = parse_and_wipe(text.clone()).unwrap_err().to_string();
        assert!(!e.contains(&text) && !e.contains("notatoken"), "{e}");
    }

    #[test]
    fn rotation_is_refused_while_the_worker_runs() {
        let dir = tempfile::tempdir().unwrap();
        let config = Config::load(None, |_| None).unwrap();
        let layout = Layout::new(dir.path());
        let held = layout.lock().unwrap().expect("free");
        let rotate = || WorkerArgs {
            join: None,
            token_file: None,
            data: Some(dir.path().to_path_buf()),
            rotate_key: true,
            join_only: false,
            interface: None,
        };
        assert!(matches!(
            run_with(
                &config,
                rotate(),
                &|_| None,
                std::future::pending(),
                quiet(),
                Exits::Printed
            ),
            Err(Failure::Refused(_))
        ));
        assert!(!dir.path().join("secrets.key").exists(), "nothing rotated");
        drop(held);
        assert!(
            run_with(
                &config,
                rotate(),
                &|_| None,
                std::future::pending(),
                quiet(),
                Exits::Printed
            )
            .is_ok()
        );
        assert!(dir.path().join("secrets.key").exists());
    }

    #[test]
    fn join_only_needs_a_token_file_and_never_rotates() {
        let cli = parse(&[
            "worker",
            "--join",
            "https://c:8091",
            "--token-file",
            "t",
            "--join-only",
        ])
        .unwrap();
        let Some(Command::Worker(a)) = cli.command else {
            panic!("not a worker command");
        };
        assert!(a.join_only && a.token_file.is_some());
        // Not with LODESTAR_TOKEN alone, not bare, not with a rotation.
        assert!(parse(&["worker", "--join", "https://c", "--join-only"]).is_err());
        assert!(parse(&["worker", "--join-only"]).is_err());
        assert!(parse(&["worker", "--rotate-key", "--join-only"]).is_err());
    }

    #[test]
    fn join_only_on_a_joined_folder_says_how_to_go_on() {
        let m = already_joined(Some("w-1"));
        assert!(
            m.contains("w-1") && m.contains("lodestar worker") && !m.contains('\n'),
            "{m}"
        );
        assert!(!m.contains("lsj1"), "{m}");
        assert!(!already_joined(None).contains("as worker"));
    }

    #[test]
    fn join_only_refuses_a_joined_folder_before_reading_the_token() {
        let dir = tempfile::tempdir().unwrap();
        let cluster = dir.path().join("cluster");
        std::fs::create_dir_all(&cluster).unwrap();
        // Unreadable credentials still mean joined; the token file is missing.
        std::fs::write(cluster.join("credentials"), b"not credentials").unwrap();
        let config = Config::load(None, |_| None).unwrap();
        let args = WorkerArgs {
            join: Some("https://c:8091".into()),
            token_file: Some(dir.path().join("no-such-token")),
            data: Some(dir.path().to_path_buf()),
            rotate_key: false,
            join_only: true,
            interface: None,
        };
        let Err(Failure::Refused(m)) = run_with(
            &config,
            args,
            &|_| None,
            std::future::pending(),
            quiet(),
            Exits::Printed,
        ) else {
            panic!("not refused");
        };
        assert!(
            m.contains("already joined") && !m.contains("as worker"),
            "{m}"
        );
        // The refusal created nothing: no key where there was none.
        assert!(!dir.path().join("secrets.key").exists());
    }

    #[test]
    fn a_service_never_joins_from_its_environment() {
        let dir = tempfile::tempdir().unwrap();
        let config = Config::load(None, |_| None).unwrap();
        let token = "lsj1".to_owned() + &"a".repeat(122);
        let env = |k: &str| match k {
            "LODESTAR_TOKEN" => Some(token.clone()),
            "LODESTAR_JOIN" => Some("https://127.0.0.1:1".to_owned()),
            _ => None,
        };
        let args = WorkerArgs {
            join: None,
            token_file: None,
            data: Some(dir.path().to_path_buf()),
            rotate_key: false,
            join_only: false,
            interface: None,
        };
        let Err(Failure::Failed(m)) = run_with(
            &config,
            args,
            &|k| never_joins(&env, k),
            std::future::pending(),
            quiet(),
            Exits::Logged,
        ) else {
            panic!("joined or ran");
        };
        assert!(m.contains("hasn't joined"), "{m}");
        assert!(!m.contains(&token), "{m}");
    }

    #[test]
    fn every_stop_is_one_line_that_says_what_to_do() {
        let report: Report = Arc::new(|_| {});
        for exit in [Exit::Revoked, Exit::Expired] {
            let Err(Failure::Failed(m)) = finish(exit, &report) else {
                panic!("{exit:?}");
            };
            assert!(m.contains("--join") && !m.contains('\n'), "{m}");
        }
        assert!(finish(Exit::Drained, &report).is_ok());
        assert!(finish(Exit::Shutdown, &report).is_ok());
    }

    /// The fixed beginning of each line the session says: the literal
    /// after every `self.say(`, up to its first `{` or closing quote.
    fn session_lines() -> Vec<String> {
        let source = include_str!("../worker/session.rs");
        let mut lines = Vec::new();
        for (at, _) in source.match_indices("self.say(") {
            let rest = source[at + "self.say(".len()..].trim_start();
            let rest = rest.strip_prefix("&format!(").unwrap_or(rest).trim_start();
            let text = rest.strip_prefix('"').expect("a say( with a literal");
            let end = text.find(['{', '"', '\\']).unwrap();
            lines.push(text[..end].to_owned());
        }
        lines
    }

    #[test]
    fn every_session_line_has_an_event_of_its_own() {
        let lines = session_lines();
        assert!(lines.len() >= 13, "{lines:?}");
        for line in &lines {
            // A placeholder's text: what follows the fixed part.
            let filled = match line.as_str() {
                "connecting again in " => format!("{line}2.5 s"),
                "this machine's clock is " => format!("{line}-90 s off the coordinator's"),
                _ => format!("{line}x"),
            };
            let p = classify(&filled);
            assert_ne!(p, Progress::Other, "{line:?} has no event");
        }
    }

    #[test]
    fn progress_lines_map_to_their_events() {
        for (line, want) in [
            ("connecting to 192.0.2.1:8091", Progress::Connecting),
            ("connected as worker w-1", Progress::Connected),
            (
                "connecting again: the worker asked for a fresh session",
                Progress::FreshSession,
            ),
            (
                "connecting again in 2.5 s",
                Progress::Retrying { wait_ms: 2500 },
            ),
            ("connecting again in soon", Progress::Other),
            ("connecting again in NaN s", Progress::Other),
            (
                "this machine's clock is -90 s off the coordinator's; set it",
                Progress::ClockSkewed { seconds: 90 },
            ),
            (
                "couldn't connect: couldn't reach the coordinator: connection refused",
                Progress::ConnectFailed("unreachable"),
            ),
            (
                "couldn't connect: the coordinator didn't answer in time",
                Progress::ConnectFailed("timeout"),
            ),
            (
                "couldn't connect: certificate for 192.0.2.1 is not valid",
                Progress::ConnectFailed("other"),
            ),
            (STOPPED, Progress::Stopped),
            ("stopped early", Progress::Other),
            (DRAINED, Progress::Drained),
            ("something new", Progress::Other),
            ("", Progress::Other),
        ] {
            assert_eq!(classify(line), want, "{line:?}");
        }
        // The worker's own lines, as `run_with` and `finish` say them.
        let said = Arc::new(std::sync::Mutex::new(Vec::new()));
        let into = said.clone();
        let report: Report = Arc::new(move |l: &str| into.lock().unwrap().push(classify(l)));
        let _ = finish(Exit::Shutdown, &report);
        let _ = finish(Exit::Drained, &report);
        assert_eq!(
            *said.lock().unwrap(),
            [Progress::Stopped, Progress::Drained]
        );
        assert_eq!(
            classify(&format!("{CONNECTING}c:8091")),
            Progress::Connecting
        );
    }

    #[test]
    fn only_a_stop_to_act_on_is_logged_as_an_exit() {
        assert_eq!(exit_reason(&Exit::Shutdown), None);
        assert_eq!(exit_reason(&Exit::Drained), None);
        for exit in [
            Exit::Revoked,
            Exit::Expired,
            Exit::Outdated {
                coordinator_major: 9,
            },
            Exit::IdentityMismatch,
            Exit::Replaced,
        ] {
            assert!(exit_reason(&exit).is_some(), "{exit:?}");
        }
    }

    #[test]
    fn a_logged_line_keeps_none_of_its_text() {
        crate::test_log::install();
        let marker = "lsj1workerprogressmarker";
        log_progress(&format!("connected as worker {marker}"));
        log_progress(&format!("couldn't connect: {marker} https://u:p@h"));
        log_progress(&format!("an unknown line {marker}"));
        let log = crate::test_log::text();
        for id in ["worker.connected", "worker.connect_failed", "worker.status"] {
            assert!(log.contains(id), "{id} not logged: {log}");
        }
        assert!(!log.contains(marker), "{log}");
    }

    #[test]
    fn a_coordinators_folder_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("lodestar.db"), b"").unwrap();
        let config = Config::load(None, |_| None).unwrap();
        let args = WorkerArgs {
            join: None,
            token_file: None,
            data: Some(dir.path().to_path_buf()),
            rotate_key: true,
            join_only: false,
            interface: None,
        };
        assert!(matches!(run(&config, args), Err(Failure::Refused(_))));
        assert!(!dir.path().join("secrets.key").exists());
    }
}
