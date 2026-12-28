//! `lodestar import`: bring a Magnetico or Bitmagnet database into the
//! store (IMP-4, `docs/decisions/2026-10-31-IMP-4b.md`).
//!
//! - `inspect` only reads: the source's identity, what it holds, a row
//!   estimate and whether the data folder has room. Like `status`, it
//!   says so plainly when a writing verb holds the store.
//! - `start`, `resume`, `pause`, `cancel` and `remove` write the store, so
//!   they run while the server is stopped: they hold the store
//!   exclusively, and refuse while anything else has it open. The import
//!   then goes through the store's one writer, this process.
//! - `status` only reads, and is safe while the server runs. While an
//!   import holds the store, it shows that import's live progress from
//!   the side file the import writes (`progress`). While anything else
//!   holds it, it waits a few seconds, then says so and what to do.
//!
//! Ctrl-C during an import pauses it after the batch in flight (or
//! cancels that batch's read): `resume` carries on from the last
//! committed batch.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use clap::{Args, Subcommand, ValueEnum};
use lodestar_companions::loopback::{Approved, PeerGuard};
use lodestar_filter::{Engine, Sealer};
use lodestar_pipeline::StoreFilter;
use lodestar_sources::consent::SourceCredentials;
use lodestar_sources_importers::driver::{self, Adapter, Ended, Report};
use lodestar_sources_importers::{bitmagnet, magnetico};
use lodestar_store::Store;
use lodestar_store::import::{
    Control, ImportCounters, ImportJob, NewImportJob, Phase, Reason, Removed, Revalidation,
};
use lodestar_store::rusqlite::ErrorCode;
use serde_json::json;

use super::util::{
    Failure, Outcome, dir_bytes, failed, format_bytes, format_count, refuse_during_update_rollback,
    store_bytes, unix_now,
};
use crate::config::Config;

/// What an imported torrent costs on disk, store and index together, until
/// the store holds enough torrents to measure it: about 1.5 times the
/// 1,313 B a 1M-torrent Bitmagnet pilot measured, index included
/// (2026-11-13-X-import-pilot-fixes).
pub const DEFAULT_RECORD_BYTES: u64 = 2048;
/// Torrents a store needs before its own size per torrent is trusted.
const MEASURE_FROM: u64 = 10_000;
/// Headroom on top of the estimate: the WAL, the index's merges.
const HEADROOM_PCT: u64 = 25;
/// Records a removal step takes back in one transaction.
const REMOVE_STEP: usize = 5_000;

#[derive(Debug, Args, PartialEq, Eq)]
pub struct ImportArgs {
    #[command(subcommand)]
    pub action: Action,
}

#[derive(Debug, Subcommand, PartialEq, Eq)]
pub enum Action {
    /// Check a source without importing: what it is, how many torrents it
    /// holds, and whether there's room (only reads; safe while the server
    /// runs; while an import runs it can't read the store, and says so)
    Inspect {
        #[command(flatten)]
        source: SourceArgs,
        /// Print JSON
        #[arg(long)]
        json: bool,
    },
    /// Import a source into a new job (server stopped)
    Start {
        #[command(flatten)]
        source: SourceArgs,
        /// Pause after about this many torrents (a whole batch of 500 at a
        /// time), to try a pilot first
        #[arg(long, value_name = "N")]
        limit: Option<u64>,
        /// Print JSON
        #[arg(long)]
        json: bool,
    },
    /// Show the import jobs, or one job in detail (only reads; safe while
    /// the server runs; while an import runs, that import's live progress)
    Status {
        /// The job's number
        job: Option<i64>,
        /// Print JSON
        #[arg(long)]
        json: bool,
    },
    /// Pause a blocked job so it waits for you (server stopped)
    Pause { job: i64 },
    /// Carry on with a paused or blocked job, after checking its source is
    /// unchanged (server stopped)
    Resume {
        job: i64,
        #[command(flatten)]
        source: SourceArgs,
        /// Pause again after about this many more torrents
        #[arg(long, value_name = "N")]
        limit: Option<u64>,
        /// Print JSON
        #[arg(long)]
        json: bool,
    },
    /// Stop a job for good; what it imported stays (server stopped)
    Cancel { job: i64 },
    /// The Bitmagnet importer's network route and its proxy login: show,
    /// set, clear (set and clear: server stopped)
    Egress {
        #[command(subcommand)]
        action: egress::EgressAction,
    },
    /// Take back the torrents a cancelled or finished job imported (server
    /// stopped); asks first unless --yes
    Remove {
        job: i64,
        /// Remove without asking
        #[arg(long)]
        yes: bool,
        /// Print JSON
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum SourceKind {
    Magnetico,
    Bitmagnet,
}

/// Which source, and where. The password comes from --password-file or
/// LODESTAR_IMPORT_PG_PASSWORD, never the command line.
#[derive(Debug, Args, PartialEq, Eq)]
pub struct SourceArgs {
    #[arg(long, value_enum)]
    pub source: SourceKind,
    /// Magnetico: the database file (database.sqlite3); stop magneticod
    /// first. A copy needs its -wal checkpointed before it's imported
    #[arg(long, value_name = "PATH")]
    pub path: Option<PathBuf>,
    /// Magnetico: a network share the database may be on, like
    /// \\nas\share (repeat for more); shares are refused otherwise
    #[arg(long = "allow-share", value_name = "PATH")]
    pub allow_shares: Vec<PathBuf>,
    /// Bitmagnet: PostgreSQL's host name or IP address, or its Unix socket
    /// folder [default: localhost]. A host that isn't on this machine or
    /// your local network is reached through the egress setting: the
    /// Bitmagnet source's network route, or the crawl's network interface
    /// (dht.interface)
    #[arg(long)]
    pub host: Option<String>,
    /// Bitmagnet: PostgreSQL's port [default: 5432]
    #[arg(long)]
    pub port: Option<u16>,
    /// Bitmagnet: the database [default: bitmagnet]
    #[arg(long)]
    pub dbname: Option<String>,
    /// Bitmagnet: the read-only user [default: bitmagnet_reader]
    #[arg(long)]
    pub user: Option<String>,
    /// Bitmagnet: read the password from this file (chmod 600)
    #[arg(long, value_name = "PATH")]
    pub password_file: Option<PathBuf>,
    /// Bitmagnet: trust only the CA certificates in this PEM file for TLS
    #[arg(long, value_name = "PATH")]
    pub ca_file: Option<PathBuf>,
    /// Bitmagnet: connect without TLS, allowed only to a Unix socket or a
    /// loopback address; the password is then used only with SCRAM
    #[arg(long, conflicts_with = "ca_file")]
    pub allow_plaintext_loopback: bool,
}

/// Why a Unix-socket --host needs --allow-plaintext-loopback, and when
/// that's safe.
#[cfg(unix)]
const SOCKET_NEEDS_PLAINTEXT: &str = "--host names a Unix socket folder: add \
     --allow-plaintext-loopback. PostgreSQL has no TLS on a Unix socket. The socket is on the \
     same machine, so nothing is sent over a network, and Lodestar signs in there only with \
     SCRAM, which shows that the server knows the password too [bad_settings]";
/// The importer reaches no Unix socket on Windows, flag or not.
#[cfg(not(unix))]
const SOCKET_NEEDS_PLAINTEXT: &str = "--host names a Unix socket folder, which Lodestar can't \
     use on Windows: connect to 127.0.0.1 and the port PostgreSQL publishes there instead \
     [bad_settings]";

impl SourceArgs {
    /// The Bitmagnet connection flags given, by name.
    fn pg_flags(&self) -> Vec<&'static str> {
        [
            ("--host", self.host.is_some()),
            ("--port", self.port.is_some()),
            ("--dbname", self.dbname.is_some()),
            ("--user", self.user.is_some()),
            ("--password-file", self.password_file.is_some()),
            ("--ca-file", self.ca_file.is_some()),
            ("--allow-plaintext-loopback", self.allow_plaintext_loopback),
        ]
        .into_iter()
        .filter_map(|(name, given)| given.then_some(name))
        .collect()
    }

    /// The source's own checks before anything is opened: each adapter's
    /// flags with its own source only.
    fn check(&self) -> Outcome {
        let bad = |m: String| Err(Failure::Failed(m));
        match self.source {
            SourceKind::Magnetico => {
                if self.path.is_none() {
                    return bad("--source magnetico needs --path to its database file".into());
                }
                if let Some(flag) = self.pg_flags().first() {
                    return bad(format!("{flag} is for --source bitmagnet"));
                }
            }
            SourceKind::Bitmagnet => {
                if self.path.is_some() || !self.allow_shares.is_empty() {
                    return bad(
                        "--path and --allow-share are for --source magnetico; Bitmagnet is \
                         reached with --host, --port, --dbname and --user"
                            .into(),
                    );
                }
                // PostgreSQL has no TLS on a Unix socket, so the library
                // refuses one without the flag as bad settings; name it.
                if self.host.as_deref().is_some_and(|h| h.starts_with('/'))
                    && (!self.allow_plaintext_loopback || cfg!(not(unix)))
                {
                    return Err(Failure::Refused(SOCKET_NEEDS_PLAINTEXT.into()));
                }
            }
        }
        Ok(())
    }

    fn bitmagnet_settings(&self) -> Outcome<bitmagnet::Settings> {
        let mut s = bitmagnet::Settings::new(
            self.host.as_deref().unwrap_or("localhost"),
            self.dbname.as_deref().unwrap_or("bitmagnet"),
            self.user.as_deref().unwrap_or("bitmagnet_reader"),
        );
        s.port = self.port.unwrap_or(5432);
        s.tls = if self.allow_plaintext_loopback {
            bitmagnet::Tls::PlaintextLoopback
        } else {
            bitmagnet::Tls::Verify {
                ca_file: self.ca_file.clone(),
            }
        };
        s.password = match &self.password_file {
            Some(path) => {
                if let Some(warning) = bitmagnet::password_file_warning(path) {
                    eprintln!("lodestar import: {warning}");
                }
                Some(
                    bitmagnet::Password::from_file(path)
                        .map_err(failed(format!("reading {}", path.display())))?,
                )
            }
            None => bitmagnet::Password::from_env(),
        };
        Ok(s)
    }
}

pub fn run(config: &Config, args: ImportArgs) -> Outcome {
    refuse_during_update_rollback(&config.data_dir)?;
    match args.action {
        Action::Inspect { source, json } => block_on(inspect(config, &source, json)),
        Action::Start {
            source,
            limit,
            json,
        } => block_on(start(config, &source, limit, json, None)),
        Action::Status { job, json } => status(config, job, json),
        Action::Pause { job } => control(config, job, "paused", |s, j| {
            s.pause_import_job(j.id, j.revision, unix_now())
        }),
        Action::Resume {
            job,
            source,
            limit,
            json,
        } => block_on(resume(config, job, &source, limit, json)),
        Action::Cancel { job } => control(config, job, "cancelled", |s, j| {
            s.cancel_import_job(j.id, j.revision, unix_now())
        }),
        Action::Remove { job, yes, json } => remove(config, job, yes, json),
        Action::Egress { action } => egress::run(config, action),
    }
}

/// `lodestar import-bitmagnet`: the old command, now an import job. A
/// cursor file it left is bound to the new job once, then set aside.
pub fn legacy(config: &Config, args: super::ImportBitmagnetArgs) -> Outcome {
    refuse_during_update_rollback(&config.data_dir)?;
    eprintln!(
        "lodestar import-bitmagnet is now `lodestar import start --source bitmagnet` (same \
         connection flags; `lodestar import inspect` checks first). Running that."
    );
    let source = SourceArgs {
        source: SourceKind::Bitmagnet,
        path: None,
        allow_shares: Vec::new(),
        host: Some(args.host),
        port: Some(args.port),
        dbname: Some(args.dbname),
        user: Some(args.user),
        password_file: args.password_file,
        ca_file: args.ca_file,
        allow_plaintext_loopback: args.allow_plaintext_loopback,
    };
    let cursor = config.data_dir.join("import-bitmagnet.cursor");
    block_on(async {
        // Run again, the old command carried on: so does its new form.
        let unfinished = {
            let (store, login) = saved_login(open_exclusive(config)?, config, &source)?;
            let opened = open_source(config, Some(&store), login, &source).await?;
            job_for(&store, &opened.adapter)?.map(|j| j.id)
        };
        match unfinished {
            Some(id) => {
                eprintln!("Carrying on with job {id}.");
                resume(config, id, &source, args.limit, false).await
            }
            None => start(config, &source, args.limit, false, Some(&cursor)).await,
        }
    })
}

fn block_on(f: impl Future<Output = Outcome>) -> Outcome {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(failed("starting the runtime"))?
        .block_on(f)
}

/// The store, held exclusively until it's dropped: the import is then the
/// store's only writer. Refused while the server or another command has
/// it open, and on a data folder Lodestar hasn't set up yet.
fn open_exclusive(config: &Config) -> Outcome<Store> {
    let db = config.db_path();
    if !db.is_file() {
        return Err(Failure::Refused(format!(
            "there's no store at {} yet. Start Lodestar once so it sets the store up, stop it, \
             then import.",
            db.display()
        )));
    }
    let in_use = || {
        Failure::Refused(format!(
            "the store {} is open in another process. Imports run while Lodestar is stopped: \
             stop it (and any other lodestar command), import, then start it again.",
            db.display()
        ))
    };
    let open = || {
        let store = match Store::open(&db, config.store_config()) {
            Ok(s) => s,
            Err(e) if e.is_busy() => return Err(in_use()),
            Err(e) => return Err(Failure::Failed(format!("opening {}: {e}", db.display()))),
        };
        let take = |c: &lodestar_store::rusqlite::Connection| {
            c.pragma_update(None, "locking_mode", "EXCLUSIVE")?;
            // A write takes the lock, which the locking mode then keeps.
            c.execute_batch("BEGIN IMMEDIATE; COMMIT;")
        };
        match take(store.connection()) {
            Ok(()) => Ok(store),
            Err(e) if sqlite_busy(&e) => Err(in_use()),
            Err(e) => Err(Failure::Failed(format!("locking {}: {e}", db.display()))),
        }
    };
    // Refused at once beside a running server, before the index's lock
    // (which Windows waits for).
    drop(open()?);
    // STORE-03: a store a crash left behind its search index is repaired
    // before the import issues ids or logs reindex entries.
    let index_path = config.index_path();
    let index_root = index_path.parent().unwrap_or(&index_path);
    let search = lodestar_search::ServingConfig {
        store: config.store_config(),
        ..lodestar_search::ServingConfig::default()
    };
    lodestar_search::repair_store_behind_index(index_root, &db, &search).map_err(|e| {
        Failure::Failed(format!("checking the search index against the store: {e}"))
    })?;
    let mut store = open()?;
    // Held to itself now, so no other import is running: a job still
    // marked as reading had its process die. It's recorded as interrupted
    // before the verb acts, so `resume` revalidates it (IMP-1's restart
    // rule).
    store
        .interrupt_import_jobs(unix_now())
        .map_err(failed("marking interrupted import jobs"))?;
    Ok(store)
}

/// Marks the hot-column snapshot stale before the store's torrents
/// change ([`lodestar_pipeline::invalidate_hot`]).
fn invalidate_hot(store: &Store) -> Outcome {
    lodestar_pipeline::invalidate_hot(store.connection())
        .map_err(failed("marking the hot-column snapshot stale"))
}

/// An opened source and what it says about its size.
struct Opened {
    adapter: Adapter,
    /// Torrent rows: counted (Magnetico) or PostgreSQL's estimate.
    rows: Option<u64>,
    counted: bool,
}

/// What an import does about private torrents, said before anything is
/// written: one marked private is never looked up, and the source can't
/// vouch for the rest, which are looked up in public to verify them.
fn private_notice(source: SourceKind, rows: Option<u64>) -> String {
    match source {
        // Its schema has no such column.
        SourceKind::Magnetico => format!(
            "Private torrents: Magnetico doesn't record which torrents are private, so that \
             isn't known for any in this database ({}). Lodestar looks up the ones it imports \
             on the public BitTorrent network, to check them. If the database holds torrents \
             from a private tracker, leave them out first.",
            rows.map_or("number unknown".into(), format_count)
        ),
        // How many aren't marked would take a full read of the table.
        SourceKind::Bitmagnet => "Private torrents: Lodestar never looks up a torrent that \
             Bitmagnet marks private. It looks up the others it imports on the public BitTorrent \
             network, to check them, and one that isn't marked can still be private. If the \
             database holds torrents from a private tracker that aren't marked private, leave \
             them out first."
            .into(),
    }
}

/// [`private_notice`] for `start`: how to stop in time, too. An import
/// has no network but the source's own, so nothing is looked up until the
/// server runs.
const BEFORE_LOOKUPS: &str = "Nothing is looked up until Lodestar itself runs again. To stop, \
     press Ctrl-C, then take back what was imported with `lodestar import cancel` and \
     `lodestar import remove`.";

/// [`private_notice`] for `resume`, which follows a `start` that said it.
const PRIVATE_REMINDER: &str = "Reminder: once Lodestar runs again, it looks up the imported \
     torrents on the public BitTorrent network, except those marked private.";

/// The login saved for the Bitmagnet importer's proxy, read through the
/// sources' sealed-credential path ([`SourceCredentials::socks5_existing`]):
/// the store's sealed rows, opened with the key file in the data folder,
/// as the server opens every source's, but never creating that file: an
/// import may run beside the server, as another user. The verbs hold the store
/// exclusively, so no second connection can open beside it: it's lent to
/// the credentials for the read and handed back. Only a Bitmagnet source
/// reads one.
fn saved_login(store: Store, config: &Config, args: &SourceArgs) -> Outcome<(Store, route::Login)> {
    if args.source != SourceKind::Bitmagnet {
        return Ok((store, Ok(None)));
    }
    let shared = Arc::new(Mutex::new(store));
    // The credentials, and their share of the store, go at the end of the
    // statement.
    let login = SourceCredentials::new(shared.clone(), config.data_dir.clone())
        .socks5_existing(bitmagnet::ADAPTER);
    let store = Arc::try_unwrap(shared)
        .map_err(|_| Failure::Failed("reading the importer's proxy login".into()))?
        .into_inner()
        .unwrap_or_else(PoisonError::into_inner);
    Ok((store, login))
}

/// The egress route a Bitmagnet connection takes to a host off this
/// machine and the local network ([`route`]): the importer's saved
/// setting in `store` with the login saved for its proxy, then the crawl
/// interface (`config.toml`'s, or the one saved in the app). With no
/// store yet, nothing is saved.
async fn bitmagnet_route(
    config: &Config,
    store: Option<&Store>,
    login: route::Login,
) -> Outcome<route::Dialer> {
    let (saved, config) = match store {
        Some(s) => (
            lodestar_pipeline::control::saved_settings(s, bitmagnet::ADAPTER, false)
                .map_err(failed("reading the importer's egress setting"))?
                .egress,
            crate::settings::with_saved_crawler(config, s)
                .map_err(failed("reading the crawl interface setting"))?,
        ),
        None => (
            Ok(lodestar_pipeline::control::EgressSetting::Direct),
            config.clone(),
        ),
    };
    let interface = config
        .dht
        .crawl_interface()
        .map(|i| i.map(|i| i.name().to_owned()));
    // Only a login has anywhere it mustn't go.
    let store = store.filter(|_| matches!(login, Ok(Some(_))));
    let check = proxy_guard(&config, store)?;
    route::importer_route(
        saved,
        login,
        interface,
        &lodestar_integrations::net::SystemResolver,
        Arc::new(check),
    )
    .await
}

/// What a proxy on this computer is judged by, for a command that runs
/// beside the server: with the approvals in `store`, or none.
fn proxy_guard(config: &Config, store: Option<&Store>) -> Outcome<PeerGuard> {
    let approved = match store {
        Some(s) => approvals(config, s)?,
        None => Default::default(),
    };
    let companions = config.data_dir.join("companions");
    Ok(PeerGuard::beside(Arc::new(approved), &companions))
}

/// The approvals a proxy on this computer is judged by: the ones a start of
/// the server over `store` would put in force.
fn approvals(config: &Config, store: &Store) -> Outcome<Approved> {
    let saved = crate::settings::saved_integrations(config, store)
        .map_err(failed("reading the saved integrations"))?;
    let runtime = crate::companion_wiring::runtime(crate::companions::host().in_container);
    let companions = lodestar_companions::builtin()
        .map(|c| crate::companion_wiring::kept_approvals(store, c, runtime))
        .unwrap_or_default();
    let source = crate::settings::listeners::source_config(store)
        .map_err(failed("reading the saved sources"))?;
    let ports = crate::settings::listeners::saved_ports(&saved, source.as_deref());
    Ok(crate::settings::listeners::saved_approvals(
        store, companions, &ports,
    ))
}

/// Opens the source `args` names. `login` is the one saved for the
/// Bitmagnet importer's proxy ([`saved_login`]).
async fn open_source(
    config: &Config,
    store: Option<&Store>,
    login: route::Login,
    args: &SourceArgs,
) -> Outcome<Opened> {
    args.check()?;
    match args.source {
        SourceKind::Magnetico => {
            let path = args.path.as_deref().expect("checked");
            let policy = magnetico::OpenPolicy {
                approved_unc_roots: args.allow_shares.clone(),
                ..magnetico::OpenPolicy::default()
            };
            let src = magnetico::open(path, &policy).map_err(refused)?;
            Ok(Opened {
                rows: Some(src.rows()),
                counted: true,
                adapter: Adapter::Magnetico(src),
            })
        }
        SourceKind::Bitmagnet => {
            let mut settings = args.bitmagnet_settings()?;
            settings.route = Some(bitmagnet_route(config, store, login).await?.into_route());
            let src = bitmagnet::Source::open(&settings).await.map_err(refused)?;
            let rows = src.estimate_rows().await.map_err(refused)?;
            Ok(Opened {
                rows,
                counted: false,
                adapter: Adapter::Bitmagnet(src),
            })
        }
    }
}

/// A source refusal: nothing was changed, and the message names the safe
/// step.
fn refused(r: impl Into<driver::SourceRefusal>) -> Failure {
    let r = r.into();
    Failure::Refused(format!("{} [{}]", r.message, r.label))
}

/// Room for the source in the data folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Space {
    per_record: u64,
    measured: bool,
    needed: Option<u64>,
    free: Option<u64>,
}

impl Space {
    fn short(&self) -> bool {
        matches!((self.needed, self.free), (Some(n), Some(f)) if n > f)
    }
}

/// What `rows` more torrents need, by this store's own size per torrent
/// once it holds enough, and the data folder's free space.
fn space(config: &Config, store: &Store, rows: Option<u64>) -> Space {
    space_with(config, store.count().unwrap_or(0), rows)
}

/// [`space`], given the store's torrent count.
fn space_with(config: &Config, stored: u64, rows: Option<u64>) -> Space {
    let used = store_bytes(&config.db_path()) + config.index_path().parent().map_or(0, dir_bytes);
    let (per_record, measured) = if stored >= MEASURE_FROM {
        ((used / stored).max(1), true)
    } else {
        (DEFAULT_RECORD_BYTES, false)
    };
    Space {
        per_record,
        measured,
        // Plus the WAL the import may grow before a checkpoint folds it
        // back (X-import-rate-1m).
        needed: rows.map(|n| {
            (n.saturating_mul(per_record)
                .saturating_mul(100 + HEADROOM_PCT)
                / 100)
                .saturating_add(lodestar_store::BULK_WAL_BYTES)
        }),
        free: free_bytes(&config.data_dir),
    }
}

/// The torrents a run imports: the source's `rows` (or what's left of
/// them), capped by `--limit`. The driver checks the limit only between
/// batches of up to 500, so a run can commit up to a batch less one past
/// it.
fn to_import(rows: Option<u64>, limit: Option<u64>) -> Option<u64> {
    let batch = magnetico::MAX_PARENTS.max(bitmagnet::MAX_PARENTS) as u64;
    let cap = limit.map(|l| l.max(1).saturating_add(batch - 1));
    match (rows, cap) {
        (Some(r), Some(c)) => Some(r.min(c)),
        (r, c) => r.or(c),
    }
}

#[cfg(test)]
thread_local! {
    /// The free space a test's data folder reports, when it sets one.
    static FREE_FOR_TEST: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

/// Bytes free to this user on `dir`'s volume (Unix and Windows); unknown
/// elsewhere.
fn free_bytes(dir: &Path) -> Option<u64> {
    #[cfg(test)]
    if let Some(free) = FREE_FOR_TEST.with(|f| f.get()) {
        return Some(free);
    }
    crate::system::info::free_bytes(dir)
}

/// The free space one more batch of this run needs: [`space`]'s estimate
/// for a batch, or for what's left when that's less.
fn batch_floor(config: &Config, store: &Store, rows: Option<u64>) -> u64 {
    let batch = magnetico::MAX_PARENTS.max(bitmagnet::MAX_PARENTS) as u64;
    let rows = rows.map_or(batch, |n| n.min(batch));
    space(config, store, Some(rows)).needed.unwrap_or(0)
}

fn short_of_space(s: &Space) -> Failure {
    Failure::Refused(format!(
        "not enough free space: the import needs about {} in the data folder and {} is free. \
         Free some space or move the data folder, then try again.",
        format_bytes(s.needed.unwrap_or(0)),
        format_bytes(s.free.unwrap_or(0))
    ))
}

/// [`short_of_space`] for `inspect`, which sizes the whole source: a
/// pilot of part of it may still fit.
fn whole_source_short(s: &Space) -> Failure {
    match short_of_space(s) {
        Failure::Refused(m) => Failure::Refused(format!(
            "{m} A pilot of part of it may still fit: `lodestar import start` with --limit \
             checks the space for that many torrents only."
        )),
        f => f,
    }
}

fn hex8(b: &[u8]) -> String {
    b.iter().take(8).map(|b| format!("{b:02x}")).collect()
}

/// The unfinished job already bound to this source identity, if any.
fn job_for(store: &Store, adapter: &Adapter) -> Outcome<Option<ImportJob>> {
    job_for_mapped(store, adapter, |e| {
        Failure::Failed(format!("reading the import jobs: {e}"))
    })
}

/// [`job_for`], with its read errors mapped by `err`.
fn job_for_mapped(
    store: &Store,
    adapter: &Adapter,
    err: impl Fn(lodestar_store::Error) -> Failure,
) -> Outcome<Option<ImportJob>> {
    let (dataset, schema_sig) = adapter.identity();
    let mut before = None;
    loop {
        let page = store.import_jobs(before, 100).map_err(&err)?;
        let Some(last) = page.last() else {
            return Ok(None);
        };
        before = Some(last.id);
        if let Some(j) = page.into_iter().find(|j| {
            !j.is_finished()
                && j.adapter == adapter.name()
                && j.dataset == dataset
                && j.schema_sig == schema_sig
        }) {
            return Ok(Some(j));
        }
    }
}

async fn inspect(config: &Config, args: &SourceArgs, json: bool) -> Outcome {
    // The flags first, so a bad one is named ahead of anything the store
    // says.
    args.check()?;
    let db = config.db_path();
    let store = if db.is_file() {
        let verb = "import inspect";
        let store = Store::open_reader(&db, config.store_config()).map_err(read_err(
            &db,
            verb,
            "opening the store",
        ))?;
        // Read here, so a held store is reported, not hidden by the size
        // estimate's fallback.
        let stored = store
            .count()
            .map_err(read_err(&db, verb, "counting the store's torrents"))?;
        Some((store, stored))
    } else {
        None
    };
    let (store, login) = match store {
        Some((s, stored)) => {
            let (s, login) = saved_login(s, config, args)?;
            (Some((s, stored)), login)
        }
        None => (None, Ok(None)),
    };
    let opened = open_source(config, store.as_ref().map(|(s, _)| s), login, args).await?;
    let space = store
        .as_ref()
        .map(|(_, stored)| space_with(config, *stored, opened.rows));
    let store = store.map(|(s, _)| s);
    let existing = match &store {
        Some(s) => job_for_mapped(
            s,
            &opened.adapter,
            read_err(&db, "import inspect", "reading the import jobs"),
        )?,
        None => None,
    };
    let (dataset, schema_sig) = opened.adapter.identity();
    let caps = match &opened.adapter {
        Adapter::Bitmagnet(s) => {
            let c = s.caps();
            vec![
                ("files_status", c.files_status),
                ("files_count", c.files_count),
                ("pieces", c.pieces != bitmagnet::Pieces::None),
                ("private_marks", true),
            ]
        }
        Adapter::Magnetico(_) => vec![("files", true), ("private_marks", false)],
    };
    if json {
        let out = json!({
            "source": opened.adapter.name(),
            "adapter_version": opened.adapter.version(),
            "dataset": hex8(&dataset),
            "schema": hex8(&schema_sig),
            "capabilities": caps.iter().map(|(k, v)| (k.to_string(), json!(v))).collect::<serde_json::Map<_, _>>(),
            "rows": opened.rows,
            "rows_counted": opened.counted,
            "bytes_per_torrent": space.map(|s| s.per_record),
            "bytes_per_torrent_measured": space.map(|s| s.measured),
            "bytes_needed": space.and_then(|s| s.needed),
            "bytes_free": space.and_then(|s| s.free),
            "enough_space": space.map(|s| !s.short()),
            "existing_job": existing.as_ref().map(|j| j.id),
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&out).map_err(failed("encoding"))?
        );
        eprintln!("{}", private_notice(args.source, opened.rows));
    } else {
        println!(
            "Source: {} (adapter version {}), dataset {}…, schema {}…",
            opened.adapter.name(),
            opened.adapter.version(),
            hex8(&dataset),
            hex8(&schema_sig)
        );
        let caps: Vec<String> = caps
            .iter()
            .map(|(k, v)| format!("{k} {}", if *v { "yes" } else { "no" }))
            .collect();
        println!("Has: {}", caps.join(", "));
        match opened.rows {
            Some(n) if opened.counted => println!("Torrents: {}", format_count(n)),
            Some(n) => println!(
                "Torrents: about {} (PostgreSQL's estimate)",
                format_count(n)
            ),
            None => println!("Torrents: unknown (PostgreSQL hasn't analysed the table yet)"),
        }
        match space {
            None => println!("Space: no store yet; start Lodestar once first."),
            Some(s) => println!(
                "Space: needs about {} ({} a torrent, {}), {} free",
                s.needed.map_or("an unknown amount".into(), format_bytes),
                format_bytes(s.per_record),
                if s.measured {
                    "measured on this store"
                } else {
                    "a typical figure"
                },
                s.free.map_or("an unknown amount".into(), format_bytes)
            ),
        }
        println!("{}", private_notice(args.source, opened.rows));
        if let Some(j) = &existing {
            println!(
                "Job {} already imports this source ({}). Carry on with `lodestar import \
                 resume {}` and the same source flags.",
                j.id,
                state(j),
                j.id
            );
        }
    }
    match space {
        Some(s) if s.short() => Err(whole_source_short(&s)),
        _ => Ok(()),
    }
}

async fn start(
    config: &Config,
    args: &SourceArgs,
    limit: Option<u64>,
    json: bool,
    legacy_cursor: Option<&Path>,
) -> Outcome {
    let (mut store, login) = saved_login(open_exclusive(config)?, config, args)?;
    let mut opened = open_source(config, Some(&store), login, args).await?;
    if let Some(j) = job_for(&store, &opened.adapter)? {
        return Err(Failure::Refused(format!(
            "job {} already imports this source ({}). Carry on with `lodestar import resume {}` \
             and the same source flags.",
            j.id,
            state(&j),
            j.id
        )));
    }
    let s = space(config, &store, to_import(opened.rows, limit));
    if s.short() {
        return Err(short_of_space(&s));
    }
    let a = &opened.adapter;
    let (dataset, schema_sig) = a.identity();
    // The old command's cursor is checked before the job exists, so a
    // refusal leaves nothing behind for a rerun to resume past it.
    let legacy = match legacy_cursor {
        Some(path) => check_legacy_cursor(&store, path, &dataset)?.map(|p| (path, p)),
        None => None,
    };
    eprintln!(
        "{}\n{BEFORE_LOOKUPS}",
        private_notice(args.source, opened.rows)
    );
    let now = unix_now();
    let job = store
        .create_import_job(&NewImportJob {
            adapter: a.name(),
            adapter_ver: a.version(),
            dataset: &dataset,
            schema_sig: &schema_sig,
            options: if legacy.is_some() { LEGACY_BOUND } else { b"" },
            credential: None,
            at: now,
        })
        .map_err(failed("creating the import job"))?;
    if let Some((path, position)) = legacy {
        bind_legacy_cursor(&mut store, &job, path, &position)?;
    }
    eprintln!("Import job {} started.", job.id);
    let rows = to_import(opened.rows, limit);
    run_job(
        config,
        &mut store,
        job.id,
        &mut opened.adapter,
        limit,
        rows,
        json,
    )
    .await
}

#[cfg(test)]
thread_local! {
    /// Tests only: called after each committed batch, where the progress
    /// view is updated, so a test can stop a run part-way as a crash would.
    /// The runtime's `block_on` polls the run on the test's own thread.
    static AFTER_BATCH: std::cell::RefCell<Option<AfterBatch>> =
        const { std::cell::RefCell::new(None) };
}

/// Tests only: what [`AFTER_BATCH`] calls.
#[cfg(test)]
type AfterBatch = Box<dyn Fn(&ImportCounters)>;

/// The options of a job a legacy cursor file was bound to.
const LEGACY_BOUND: &[u8] = b"legacy-cursor";

/// The legacy cursor file's position, if there's one for this dataset,
/// checked before any job is created. A file from another database is
/// refused, never skipped past (IMP-3); so is one already bound to a job
/// (a crash between binding and setting the file aside left it), which
/// would skip what that job imported.
fn check_legacy_cursor(store: &Store, path: &Path, dataset: &[u8; 32]) -> Outcome<Option<Vec<u8>>> {
    let position = bitmagnet::legacy_cursor(path, dataset).map_err(|e| {
        Failure::Refused(format!(
            "{} ({}): delete it to start over; torrents already imported are kept and \
             recognised",
            e,
            path.display()
        ))
    })?;
    if position.is_empty() {
        return Ok(None);
    }
    let mut before = None;
    loop {
        let page = store
            .import_jobs(before, 100)
            .map_err(failed("reading the import jobs"))?;
        if let Some(bound) = page.iter().find(|j| {
            j.adapter == bitmagnet::ADAPTER && j.dataset == dataset && j.options == LEGACY_BOUND
        }) {
            return Err(Failure::Refused(format!(
                "{} was already bound to job {}: delete it, then run the import again",
                path.display(),
                bound.id
            )));
        }
        match page.last() {
            Some(last) => before = Some(last.id),
            None => return Ok(Some(position)),
        }
    }
}

/// Binds a checked legacy position to the new job as its first batch,
/// with no records, then sets the file aside so it's bound once.
fn bind_legacy_cursor(store: &mut Store, job: &ImportJob, path: &Path, position: &[u8]) -> Outcome {
    let now = unix_now();
    let j = store
        .set_import_phase(job.id, job.revision, Phase::Ready, now)
        .and_then(|j| store.set_import_phase(j.id, j.revision, Phase::Reading, now))
        .map_err(failed("starting the import job"))?;
    let source = store
        .register_source(bitmagnet::ADAPTER, env!("CARGO_PKG_VERSION"), now)
        .map_err(failed("registering the source"))?;
    store
        .commit_import_batch(&lodestar_store::import::ImportBatch {
            job: j.id,
            seq: 1,
            position,
            source,
            source_bytes: 0,
            at: now,
            class_gen: None,
            lists_epoch: None,
            records: &[],
        })
        .map_err(failed("binding the cursor"))?;
    let mut bound = path.as_os_str().to_os_string();
    bound.push(format!(".bound-to-job-{}", j.id));
    std::fs::rename(path, &bound).map_err(failed(format!("setting {} aside", path.display())))?;
    eprintln!(
        "Carrying on from where import-bitmagnet stopped (its cursor file is now {}).",
        PathBuf::from(bound).display()
    );
    Ok(())
}

async fn resume(
    config: &Config,
    id: i64,
    args: &SourceArgs,
    limit: Option<u64>,
    json: bool,
) -> Outcome {
    let (mut store, login) = saved_login(open_exclusive(config)?, config, args)?;
    let job = load(&store, id)?;
    let mut opened = open_source(config, Some(&store), login, args).await?;
    if job.adapter != opened.adapter.name() {
        return Err(Failure::Failed(format!(
            "job {id} imports from {}, not {}",
            job.adapter,
            opened.adapter.name()
        )));
    }
    eprintln!("{PRIVATE_REMINDER}");
    // What's left to read, by the job's own share of the source, and no
    // more than this run's --limit.
    let left = opened.rows.map(|n| n.saturating_sub(job.counters.read));
    let rows = to_import(left, limit);
    if job.control != Control::Running {
        let (dataset, schema_sig) = opened.adapter.identity();
        let s = space(config, &store, rows);
        let resumed = store
            .resume_import_job(
                id,
                job.revision,
                &Revalidation {
                    dataset: &dataset,
                    schema_sig: &schema_sig,
                    credential_ok: true,
                    space_ok: !s.short(),
                },
                unix_now(),
            )
            .map_err(|e| Failure::Failed(format!("job {id}: {e}")))?;
        if let Some(reason) = resumed.reason {
            return Err(Failure::Failed(format!(
                "job {id} can't carry on: {}",
                explain(reason)
            )));
        }
    }
    run_job(
        config,
        &mut store,
        id,
        &mut opened.adapter,
        limit,
        rows,
        json,
    )
    .await
}

/// The filter the server would judge with, built the way it builds it
/// (`filter_load`): the store's floor, subscribed lists, CS-1 entries and
/// switches, packs and your rules. The classification rules' generation
/// is read first, as the writer does.
fn filter(config: &Config, store: &mut Store) -> Outcome<(Arc<Engine>, i64)> {
    // The server's start seeds the rule packs before the filter is first
    // read (RP-0, RP-DEF): so does the import, so a store it creates is
    // judged with every pack on, as the server will serve it.
    lodestar_filter::packs::upgrade::ensure_seeded(
        store,
        &lodestar_filter::packs::manifest::Manifest::builtin(),
        unix_now(),
    )
    .map_err(failed("seeding the rule packs"))?;
    let class_gen = store.class_gen().map_err(failed("reading the rules"))?;
    let files = config
        .blocklist_files()
        .map_err(failed("reading the blocklist files"))?;
    let handle = lodestar_pipeline::default_filter();
    crate::filter_load::sync_sources(
        store,
        &config.subscriptions,
        &files,
        &handle,
        &Default::default(),
        unix_now(),
    )
    .map_err(Failure::Failed)?;
    let from = StoreFilter::read(store).map_err(failed("reading the filter"))?;
    let skipped = lodestar_pipeline::load_filter(&handle, &from);
    if !skipped.is_empty() {
        eprintln!(
            "lodestar import: {} filter rule(s) couldn't be read and are skipped, as the server \
             skips them",
            skipped.len()
        );
    }
    Ok((handle.current(), class_gen))
}

/// The seal key the server uses for quarantined names, if it has made
/// one; without it a quarantine keeps no name. Never created here.
fn sealer(config: &Config) -> Option<Sealer> {
    match crate::filter_load::read_seal_key(&config.data_dir.join("seal.key")) {
        Ok(key) => key.map(|k| Sealer::new(&k)),
        Err(e) => {
            eprintln!("lodestar import: {e}: quarantined names won't be kept");
            None
        }
    }
}

/// The sources in the store whose plugin's manifest says `always_adult`
/// (Sukebei today). The import runs without the pipeline, so it reads the
/// manifests compiled into this build, from the plugins' catalogue, so a
/// new always-adult plugin is masked here as in the pipeline
/// (X-adult-catalogue). The store leaves a disabled or purged one's bit
/// out, as the writer does (SRC-14b).
fn adult_sources(
    store: &Store,
) -> lodestar_store::Result<lodestar_pipeline::source_adult::AdultSources> {
    adult_sources_of(store, lodestar_sources_plugins::catalogue::always_adult())
}

/// [`adult_sources`] over `manifests`: each registered row is matched to
/// a manifest by plugin id; only an `always_adult` one sets its bit.
fn adult_sources_of<'a>(
    store: &Store,
    manifests: impl IntoIterator<Item = &'a lodestar_sources::Manifest>,
) -> lodestar_store::Result<lodestar_pipeline::source_adult::AdultSources> {
    let manifests: Vec<_> = manifests.into_iter().collect();
    let rows = store.sources()?;
    Ok(lodestar_pipeline::source_adult::AdultSources::of(
        rows.iter().flat_map(|r| {
            manifests
                .iter()
                .filter(move |m| m.id == r.plugin)
                .map(move |m| (r.id, *m))
        }),
    ))
}

async fn run_job(
    config: &Config,
    store: &mut Store,
    id: i64,
    adapter: &mut Adapter,
    limit: Option<u64>,
    rows: Option<u64>,
    json: bool,
) -> Outcome {
    // The import adds torrents (and so last-seen values) the hot-column
    // snapshot doesn't have: it's marked stale before the first write, so
    // the next start rebuilds the columns, even after a crash part-way
    // (X-import-hot-stamp).
    invalidate_hot(store)?;
    // First, as it may seed the packs, which on a fresh store puts a
    // re-judge due that the marker's seed below then drops: nothing is
    // stored for it to judge (X-drain-slowdown).
    let (engine, class_gen) = filter(config, store)?;
    // An empty store is marked as judged by this build's core, which
    // judges what the import stores, so the server doesn't judge it again.
    lodestar_pipeline::core_rejudge::seed_if_empty(store)
        .map_err(failed("marking the store's core version"))?;
    // Only a store with nothing to judge again before the import may be
    // marked as judged after it: the server judges the rest.
    let current = lodestar_pipeline::core_rejudge::is_current(store)
        .map_err(failed("reading the store's core version"))?;
    let sealer = sealer(config);
    let quarantine_secs = config
        .pipeline_config()
        .map_err(failed("reading the config"))?
        .quarantine
        .as_secs() as i64;
    let source = store
        .register_source(adapter.name(), env!("CARGO_PKG_VERSION"), unix_now())
        .map_err(failed("registering the source"))?;
    // A record an always-adult source has claimed is stored adult, with
    // that source's bit (X-source-adult-2).
    let mark = adult_sources(store)
        .map_err(failed("reading the sources"))?
        .store_mark();
    store.set_adult_mark(mark);
    // Offline, with the server stopped: the import's own connection takes
    // a larger page cache (no more than the memory map the config allows
    // the store, `store.mmap_mib`) and a wider WAL checkpoint while it
    // writes (X-import-rate-1m), and gives them back after. Set before
    // the live view and its heartbeat start, so a failure here leaves
    // neither behind.
    store
        .set_bulk_writes(Some(config.store.mmap_mib))
        .map_err(failed("tuning the store for the import"))?;
    // The live view `status` reads while this import holds the store;
    // removed when the run ends, however it ends.
    let at_start = load(store, id)?.counters;
    let live = Arc::new(std::sync::Mutex::new(progress::Writer::start(
        &config.data_dir,
        id,
        adapter.name(),
        unix_now(),
        &at_start,
    )));
    let stop = Arc::new(AtomicBool::new(false));
    {
        let (stop, cancel) = (stop.clone(), adapter.canceller());
        // Weak: the handler outlives the run, and mustn't keep the file.
        let (data_dir, live) = (config.data_dir.clone(), Arc::downgrade(&live));
        tokio::spawn(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                eprintln!("Pausing at the last saved batch… (Ctrl-C again to quit now)");
                stop.store(true, Ordering::Relaxed);
                cancel.store(true, Ordering::Relaxed);
            }
            // A second one quits at once: every committed batch is safe,
            // and the job resumes from the last one.
            if tokio::signal::ctrl_c().await.is_ok() {
                eprintln!(
                    "Stopped. Nothing is lost: `lodestar import resume` carries on from the last \
                     saved batch."
                );
                // No drop runs on exit: the live view goes now, with the
                // writer (if the run still has one) held so no heartbeat
                // can put it back.
                let held = live.upgrade();
                let _guard = held
                    .as_ref()
                    .map(|l| l.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
                progress::remove(&data_dir);
                std::process::exit(130);
            }
        });
    }
    let started = std::time::Instant::now();
    // Beats while the source is slow, so the view doesn't lapse.
    let beat = {
        let live = live.clone();
        tokio::spawn(async move {
            let mut every = tokio::time::interval(progress::HEARTBEAT);
            every.tick().await;
            loop {
                every.tick().await;
                live.lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .heartbeat(unix_now());
            }
        })
    };
    let progress = |c: &ImportCounters| {
        #[cfg(test)]
        AFTER_BATCH.with(|h| {
            if let Some(f) = h.borrow().as_ref() {
                f(c);
            }
        });
        live.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .saved(c, unix_now());
        if !json && c.read % 50_000 < magnetico::MAX_PARENTS as u64 {
            eprintln!(
                "{} read, {} new, {} a second",
                format_count(c.read),
                format_count(c.new),
                format_count((c.read as f64 / started.elapsed().as_secs_f64().max(1e-3)) as u64)
            );
        }
    };
    // Each batch needs room for itself, checked ahead of its read: a disk
    // that fills during the run blocks the job for space, with every
    // earlier batch committed.
    let floor = batch_floor(config, store, rows);
    let data_dir = config.data_dir.clone();
    let room = move || free_bytes(&data_dir).is_none_or(|free| free >= floor);
    let opts = driver::Options {
        source,
        filter: driver::Filter {
            engine: &engine,
            sealer: sealer.as_ref(),
            quarantine_secs,
            class_gen,
        },
        stop: &stop,
        limit,
        now: unix_now,
        progress: Some(&progress),
        threads: 0,
        room: Some(&room),
    };
    let report = driver::run(store, id, adapter, &opts).await;
    let _ = store.set_bulk_writes(None);
    // The beat stops before the file goes, so it can't write it back;
    // then the last strong reference goes, and with it the file (the
    // Ctrl-C handler holds only a weak one).
    beat.abort();
    let _ = beat.await;
    drop(live);
    let report = report.map_err(|e| Failure::Failed(format!("job {id}: {e}")))?;
    let _ = store.checkpoint();
    // What the import stored, this build's core judged: recorded when the
    // store was judged before it, else the server's re-judge runs.
    if current {
        lodestar_pipeline::core_rejudge::note_judged(store)
            .map_err(failed("marking the store's core version"))?;
    }
    print_report(id, &report, json)?;
    match report.ended {
        Ended::Exhausted | Ended::Paused => Ok(()),
        Ended::Blocked(reason) => Err(Failure::Failed(format!(
            "job {id} is blocked: {}{}",
            explain(reason),
            refusal_text(&report)
        ))),
        Ended::Failed => Err(Failure::Failed(format!(
            "job {id} failed: the source can't be imported{}",
            refusal_text(&report)
        ))),
        Ended::NotRunning(c) => Err(Failure::Failed(format!(
            "job {id} is {}: it stopped after {} batch(es) this run, all of them saved",
            c.label(),
            report.batches
        ))),
    }
}

fn refusal_text(r: &Report) -> String {
    r.refusal
        .as_ref()
        .map_or(String::new(), |r| format!(" ({} [{}])", r.message, r.label))
}

fn explain(reason: Reason) -> &'static str {
    match reason {
        Reason::SourceChanged => {
            "the source isn't the one the job started on (it changed, or it's another \
             database). Start a new job for it"
        }
        Reason::SourceUnavailable => "the source can't be read right now",
        Reason::NoSpace => "there isn't enough free space in the data folder",
        Reason::NeedsCredentials => "it needs its credentials",
        Reason::Interrupted => "Lodestar stopped while it ran",
        Reason::StoreError => "the store reported an error",
    }
}

fn counters_json(c: &ImportCounters) -> serde_json::Value {
    json!({
        "read": c.read, "new": c.new, "merged": c.merged, "candidates": c.candidates,
        "filtered": c.filtered, "quarantined": c.quarantined, "invalid": c.invalid,
        "files_dropped": c.files_dropped, "partial": c.partial, "source_bytes": c.source_bytes,
    })
}

fn print_report(id: i64, r: &Report, json: bool) -> Outcome {
    let ended = match r.ended {
        Ended::Exhausted => "done",
        Ended::Paused => "paused",
        Ended::Blocked(_) => "blocked",
        Ended::Failed => "failed",
        Ended::NotRunning(_) => "not_running",
    };
    if json {
        let out = json!({
            "job": id,
            "ended": ended,
            "refusal": r.refusal.as_ref().map(|r| r.label),
            "this_run": { "batches": r.batches, "records": r.records },
            "counters": counters_json(&r.counters),
            "findings": r.findings,
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&out).map_err(failed("encoding"))?
        );
        return Ok(());
    }
    let c = &r.counters;
    println!(
        "Job {id}: {} read this run; {} read in all: {} new, {} already stored, {} waiting for \
         details, {} filtered, {} quarantined, {} invalid.",
        format_count(r.records),
        format_count(c.read),
        format_count(c.new),
        format_count(c.merged),
        format_count(c.candidates),
        format_count(c.filtered),
        format_count(c.quarantined),
        format_count(c.invalid)
    );
    if !r.findings.is_empty() {
        let found: Vec<String> = r
            .findings
            .iter()
            .map(|(k, v)| format!("{k} {}", format_count(*v)))
            .collect();
        // Per run and per occurrence (one torrent can raise several), and
        // not kept with the job: only the counters above are (decisions
        // file, 2026-11-13-X-import-pilot-fixes).
        println!(
            "Found this run (each occurrence; not kept with the job): {}",
            found.join(", ")
        );
    }
    match r.ended {
        Ended::Exhausted => println!(
            "The source is fully imported. Start Lodestar: it indexes the new torrents and \
             re-fetches incomplete file lists."
        ),
        Ended::Paused => println!(
            "Paused. Carry on with `lodestar import resume {id}` and the same source flags."
        ),
        _ => {}
    }
    Ok(())
}

fn load(store: &Store, id: i64) -> Outcome<ImportJob> {
    store
        .import_job(id)
        .map_err(failed("reading the import job"))?
        .ok_or_else(|| Failure::Failed(format!("there's no import job {id}")))
}

/// A job's state in a few words.
fn state(j: &ImportJob) -> String {
    match (j.control, j.reason) {
        (Control::Running, _) => j.phase.label().replace('_', " "),
        (c, Some(r)) => format!("{}: {}", c.label(), r.label()),
        (c, None) => c.label().into(),
    }
}

fn status(config: &Config, id: Option<i64>, json: bool) -> Outcome {
    let db = config.db_path();
    if !db.is_file() {
        return Err(Failure::Failed(super::util::no_store(&db)));
    }
    // A read-only connection: WAL readers don't wait on the server's
    // writes. Only a command holding the store to itself blocks it, and
    // then the store's busy timeout bounds the wait.
    // Held by another command: a running import's live progress, if it
    // left any, else the plain refusal.
    let held = |e: lodestar_store::Error, ctx: &str| {
        if e.is_busy() {
            live_status(config, &db, id, json)
        } else {
            Err(Failure::Failed(format!("{ctx}: {e}")))
        }
    };
    let store = match Store::open_reader(&db, config.store_config()) {
        Ok(s) => s,
        Err(e) => return held(e, "opening the store"),
    };
    let jobs = match id {
        Some(id) => match store.import_job(id) {
            Ok(j) => vec![j.ok_or_else(|| Failure::Failed(format!("there's no import job {id}")))?],
            Err(e) => return held(e, "reading the import job"),
        },
        None => match store.import_jobs(None, 50) {
            Ok(jobs) => jobs,
            Err(e) => return held(e, "reading the import jobs"),
        },
    };
    let shown = as_shown(jobs);
    if json {
        let out: Vec<_> = shown
            .iter()
            .map(|(j, u)| {
                let mut v = job_json(j);
                v["recorded"] = json!(!u);
                v
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&out).map_err(failed("encoding"))?
        );
        return Ok(());
    }
    if shown.is_empty() {
        println!("No import jobs yet. Check a source with `lodestar import inspect`.");
    }
    for (j, unrecorded) in &shown {
        let c = &j.counters;
        println!(
            "Job {} ({}): {}. {} read: {} new, {} already stored, {} waiting for details, {} \
             filtered, {} quarantined, {} invalid.",
            j.id,
            j.adapter,
            state(j),
            format_count(c.read),
            format_count(c.new),
            format_count(c.merged),
            format_count(c.candidates),
            format_count(c.filtered),
            format_count(c.quarantined),
            format_count(c.invalid)
        );
        if *unrecorded {
            println!(
                "  Not yet recorded: the import stopped without saving its state. Lodestar's next \
                 start, or the next `lodestar import start`, `resume`, `pause`, `cancel` or \
                 `remove`, records it; `lodestar import resume {}` checks the source again and \
                 carries on.",
                j.id
            );
        }
        if j.phase == Phase::Indexing && j.control == Control::Running {
            println!(
                "  Waiting for the search index: the job completes once the running server, with \
                 search on, has indexed these torrents."
            );
        }
    }
    Ok(())
}

/// The jobs as `status` shows them, each with whether it's shown as
/// interrupted though the store doesn't say so yet. `status` read them
/// without contention: no import holds the store (one holds it to itself
/// for its whole run), and the server drives none, so a job still marked
/// as reading has no process left. It's shown as interrupted, and nothing
/// is written: the next start or writing verb records it (IMP-03).
fn as_shown(jobs: Vec<ImportJob>) -> Vec<(ImportJob, bool)> {
    jobs.into_iter()
        .map(|mut j| {
            let dead = j.control == Control::Running && j.phase.code() <= Phase::Committing.code();
            if dead {
                j.control = Control::Blocked;
                j.reason = Some(Reason::Interrupted);
            }
            (j, dead)
        })
        .collect()
}

/// A reading verb's store error: another command's lock becomes
/// [`held_elsewhere`]; anything else fails with `ctx`.
fn read_err<'a>(
    db: &'a Path,
    verb: &'a str,
    ctx: &'a str,
) -> impl Fn(lodestar_store::Error) -> Failure + 'a {
    move |e| {
        if e.is_busy() {
            held_elsewhere(db, verb)
        } else {
            Failure::Failed(format!("{ctx}: {e}"))
        }
    }
}

/// Whether an SQLite error is another process's lock: busy or locked.
fn sqlite_busy(e: &lodestar_store::rusqlite::Error) -> bool {
    matches!(
        e.sqlite_error_code(),
        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
    )
}

/// What a reading verb (`lodestar {verb}`) says when another command
/// holds the store to itself past the busy timeout: nothing was read, and
/// nothing changed.
fn held_elsewhere(db: &Path, verb: &str) -> Failure {
    Failure::Refused(format!(
        "another lodestar command is using the store {} on its own, so it can't be read now. \
         If that's an import (start or resume), it reports what it did when it stops, and \
         Ctrl-C where it runs pauses it at the last saved batch. Run `lodestar {verb}` again \
         once that command has paused or finished.",
        db.display()
    ))
}

/// `status` while another command holds the store: the running import's
/// live progress when it left a recent one (for this job, if one was
/// named), else [`held_elsewhere`].
fn live_status(config: &Config, db: &Path, id: Option<i64>, json: bool) -> Outcome {
    let now = unix_now();
    let Some(p) = progress::read(&config.data_dir, now).filter(|p| id.is_none_or(|i| i == p.job))
    else {
        return Err(held_elsewhere(db, "import status"));
    };
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&live_json(&p)).map_err(failed("encoding"))?
        );
    } else {
        println!("{}", live_text(&p, now));
    }
    Ok(())
}

/// A job as `status --json` lists it, from the store.
fn job_json(j: &ImportJob) -> serde_json::Value {
    json!({
        "job": j.id, "source": j.adapter, "phase": j.phase.label(),
        "control": j.control.label(), "reason": j.reason.map(Reason::label),
        "counters": counters_json(&j.counters), "waiting_candidates": j.open_candidates,
        "created_at": j.created_at, "updated_at": j.updated_at,
        "finished_at": j.finished_at, "live": false,
    })
}

/// The running job as `status --json` lists a job, from its live
/// progress: the same keys, `null` for what only the store knows, and
/// `"live": true`. Only this job is listed.
fn live_json(p: &progress::Progress) -> serde_json::Value {
    json!([{
        "job": p.job, "source": p.source, "phase": Phase::Reading.label(),
        "control": Control::Running.label(), "reason": null,
        "counters": {
            "read": p.read, "new": p.new, "merged": p.merged, "candidates": p.candidates,
            "filtered": p.filtered, "quarantined": p.quarantined, "invalid": p.invalid,
            "files_dropped": p.files_dropped, "partial": p.partial,
            "source_bytes": p.source_bytes,
        },
        "waiting_candidates": null, "created_at": null, "updated_at": p.updated_at,
        "finished_at": null, "live": true, "run_started_at": p.run_started_at,
    }])
}

/// The running job as `status` prints a job, from its live progress.
fn live_text(p: &progress::Progress, now: i64) -> String {
    let age = now.saturating_sub(p.updated_at).max(0);
    format!(
        "Job {} ({}): importing now. {} read: {} new, {} already stored, {} waiting for \
         details, {} filtered, {} quarantined, {} invalid.\n  Live from the running import, \
         updated {age} s ago. The full status, and any other jobs, show here once it pauses \
         or finishes; Ctrl-C where it runs pauses it at the last saved batch.",
        p.job,
        p.source,
        format_count(p.read),
        format_count(p.new),
        format_count(p.merged),
        format_count(p.candidates),
        format_count(p.filtered),
        format_count(p.quarantined),
        format_count(p.invalid)
    )
}

/// One job change (pause, cancel), server stopped.
fn control(
    config: &Config,
    id: i64,
    done: &str,
    f: impl FnOnce(&mut Store, &ImportJob) -> lodestar_store::Result<ImportJob>,
) -> Outcome {
    let mut store = open_exclusive(config)?;
    let job = load(&store, id)?;
    let changed = f(&mut store, &job).map_err(|e| Failure::Failed(format!("job {id}: {e}")))?;
    println!("Job {id} is {done}: {}.", state(&changed));
    Ok(())
}

fn remove(config: &Config, id: i64, yes: bool, json: bool) -> Outcome {
    let mut store = open_exclusive(config)?;
    let job = load(&store, id)?;
    let reading = !matches!(job.control, Control::Cancelled | Control::Failed)
        && job.phase.code() <= Phase::Committing.code();
    if reading {
        return Err(Failure::Refused(format!(
            "job {id} can still read its source: cancel it first with `lodestar import cancel \
             {id}`, so it can't later resume past what's removed"
        )));
    }
    if !yes {
        use std::io::IsTerminal;
        eprintln!(
            "This takes back the torrents job {id} imported ({} new). Torrents another job, the \
             crawler or you have used since are kept. Back up first with `lodestar backup`.",
            format_count(job.counters.new)
        );
        let stdin = std::io::stdin();
        if !stdin.is_terminal() {
            return Err(Failure::Refused(
                "no terminal to confirm on; add --yes to remove without asking".into(),
            ));
        }
        eprint!("Type yes to remove: ");
        let _ = std::io::Write::flush(&mut std::io::stderr());
        let mut line = String::new();
        if stdin.read_line(&mut line).is_err() || !line.trim().eq_ignore_ascii_case("yes") {
            eprintln!("Nothing was changed.");
            return Ok(());
        }
    }
    // Removal deletes torrents and their swarm rows: the snapshot would
    // still hold them (X-import-hot-stamp).
    invalidate_hot(&store)?;
    let r = remove_all(&mut store, id)?;
    let _ = store.checkpoint();
    if json {
        let out = json!({
            "job": id, "deleted": r.torrents, "kept_shared": r.kept_shared,
            "kept_verified": r.kept_verified, "kept_seen": r.kept_seen, "kept_yours": r.kept_yours,
            "provenance_removed": r.provenance, "candidates_deleted": r.candidates,
            "private_candidates_kept": r.kept_private_candidates,
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&out).map_err(failed("encoding"))?
        );
    } else {
        println!(
            "Removed job {id}'s torrents: {} deleted, {} kept because something else uses them, \
             {} others no longer list this job. Lodestar drops the deleted ones from search \
             when it next starts.",
            format_count(r.torrents),
            format_count(r.kept_shared + r.kept_verified + r.kept_seen + r.kept_yours),
            format_count(r.provenance)
        );
        if r.kept_private_candidates > 0 {
            println!(
                "{} private torrent(s) still waiting for details were kept: another import may \
                 have marked them private.",
                format_count(r.kept_private_candidates)
            );
        }
    }
    Ok(())
}

/// Every step of a removal, until nothing of the job's is left.
fn remove_all(store: &mut Store, id: i64) -> Outcome<Removed> {
    let mut total = Removed::default();
    while !total.done {
        let step = store
            .remove_import_job_records(id, REMOVE_STEP)
            .map_err(|e| {
                Failure::Failed(format!(
                    "job {id}: {e}. The removal isn't finished. Run the same command again to \
                     finish it."
                ))
            })?;
        total.add(step);
    }
    Ok(total)
}

mod egress;
mod progress;
mod route;

#[cfg(test)]
mod tests;
