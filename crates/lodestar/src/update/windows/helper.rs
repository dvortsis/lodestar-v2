//! `lodestar update-helper`: the MSI's install, run as SYSTEM by the
//! `Lodestar update helper` task (PK-win-upd-2; plan Q13, owner §2.47).
//! The pure parts and the folder layout are in [`super::msi`].
//!
//! The service account can write everything in the data folder, so a
//! helper that trusted any of it would turn that into SYSTEM. In order:
//!
//! 1. **Its own facts first.** This build's version must parse (else
//!    every version would look newer), and the helper must be
//!    `%ProgramFiles%\Lodestar\lodestar.exe` ([`Context::new`]).
//! 2. **Only a checked data folder:** the service's default,
//!    `%ProgramData%\Lodestar`, whose ACL and reparse points are checked
//!    as the service checks them at start. `--config` and
//!    `LODESTAR_DATA_DIR` are never read.
//! 3. **Pinned folders.** `<data>` and `<data>\updates` are opened as
//!    themselves (never through a link or junction) and held without
//!    `FILE_SHARE_DELETE` for the whole run, and `<data>\bin` the same way
//!    once the service has stopped ([`layout::pin_dir`], [`Bin`]), so
//!    nothing the helper reads or writes beneath them can be redirected.
//!    The folders beneath `<data>` are opened beneath its pin, and every
//!    create, rename and delete the helper makes in them goes beneath the
//!    folder's own handle, never through a path ([`layout::Pin`],
//!    X-sec-S8-32).
//!    It deletes nothing in the data folder: the service cleans
//!    `updates\`.
//! 4. **The request** (`<data>\updates\request.json`) is parsed as
//!    untrusted input and acted on once: its id is recorded in staging
//!    whatever becomes of it, and the answer goes to
//!    `<data>\updates\result.json`. A version not newer than this build
//!    is refused (rule 4).
//! 5. **Copy, then verify** (rule 1): the envelope and the MSI are copied
//!    into the SYSTEM-only staging folder, and only the copies are read
//!    after that. The envelope is verified against the embedded keys, the
//!    request's channel and the clock (rule 5), over the helper's own
//!    `trust.json` in staging, so a validly signed older manifest is
//!    refused whatever the data folder holds. The MSI's copy must match
//!    the pinned size and SHA-256, and an Authenticode signature, if it
//!    carries one, must verify (§2.23).
//! 6. **Stop the service and take `<data>\bin\.lock`,** which the
//!    service holds for its whole run, then let go of it: the lock proves
//!    the service has stopped.
//! 7. **Install the copy** with fixed arguments (rule 6) and an
//!    environment without `LODESTAR_*`. The MSI starts the service again.
//!    A failed install marks the version `failed` in `skipped` (under the
//!    lock) and starts the old service; a busy Windows Installer skips
//!    nothing.
//! 8. **Probation** ([`super::rollback`]): a journal in staging is
//!    written before `msiexec` runs. The new service must reach Running
//!    and stay there for [`HEALTH_HOLD`], within [`HEALTH_WAIT`]. The
//!    installed MSI and its pins move into staging's `current\` (the one
//!    before into `previous\`). A failed probation rolls back: the store
//!    first, then the previous MSI, with the service disabled meanwhile. After exit 3010, and after a crash or a restart, the next
//!    run (at boot, the task's trigger) finishes the journal before it
//!    reads any request.

use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use lodestar_update::doc::{ArtifactKind, MAX_ENVELOPE, Target};
use lodestar_update::semver::Version;
use lodestar_update::{Embedded, Sha256};
use sha2::Digest;

use super::check::{self as win, SKIP_FAILED};
use super::msi::{self, ENVELOPE, Installed, PINS, Pins, REQUEST, Refusal, Staging, UPDATES};
use super::rollback;
use crate::update::layout::{self, Bin, Lock};
use crate::update::trust_file;
// The shared bounded run (X-svc-eventcreate-bounded), used by the
// Windows-only `System`.
#[cfg_attr(not(windows), allow(unused_imports))]
use crate::windows::process::{EVENT_LOG_WAIT, output_bounded, run_bounded, supervise};

/// The one argument the copy is started with, after `update-helper`.
pub const COPY_FLAG: &str = "--run-msi";
/// The longest one `msiexec` may run.
pub const MSIEXEC_WAIT: Duration = Duration::from_secs(90 * 60);
/// How long the copy waits for its parent, the helper run that started
/// it, to end ([`parent_gone`]).
pub const FREE_WAIT: Duration = Duration::from_secs(120);
/// How long the copy then waits, best effort, for the program in Program
/// Files to be free. Anyone else may hold it (any local user can run it),
/// so it never refuses: Windows Installer replaces a file in use at the
/// next restart (3010), a path the helper handles.
pub const IMAGE_WAIT: Duration = Duration::from_secs(30);
/// How long the copy waits, after an `msiexec` that started and didn't
/// finish with a code (its deadline's kill), for Windows Installer to be
/// idle before it lets go of its lock, so no run judges the program on
/// disk while the Installer may still be finishing.
pub const INSTALLER_IDLE_WAIT: Duration = Duration::from_secs(30 * 60);

/// The longest one PowerShell check may run (the process owners, the boot
/// time, the installer, the package signature): past it, it's killed and
/// the check fails, so what waits on it refuses. It bounds a check that
/// hangs, not one that's slow on a busy machine.
pub const POWERSHELL_WAIT: Duration = Duration::from_secs(5 * 60);

/// How long the service may take to stop.
pub const STOP_WAIT: Duration = Duration::from_secs(120);
/// How long `.lock` may stay held once the service has stopped.
pub const LOCK_WAIT: Duration = Duration::from_secs(30);
/// How long the new service may take to reach Running.
pub const HEALTH_WAIT: Duration = Duration::from_secs(5 * 60);
/// How long it must stay Running to count as healthy.
pub const HEALTH_HOLD: Duration = Duration::from_secs(60);

/// The Event Log ID of the helper's Errors: a rollback that couldn't go on.
#[cfg_attr(not(windows), allow(dead_code))]
pub const ERROR_EVENT: u32 = 900;
/// The Event Log ID of the helper's Warnings: an install that goes ahead
/// without a way back.
#[cfg_attr(not(windows), allow(dead_code))]
pub const WARNING_EVENT: u32 = 901;

/// What the helper knows about itself; none of it comes from the data
/// folder.
#[derive(Debug, Clone)]
pub struct Context {
    /// `%ProgramData%\Lodestar`, the service's default.
    pub data_dir: PathBuf,
    pub staging: Staging,
    /// This build's version; `None` when it doesn't parse.
    pub running: Option<Version>,
    pub target: Option<Target>,
    pub now: u64,
    pub embedded: Embedded,
    /// This build's channel (`LODESTAR_BUILD_CHANNEL`): its build time
    /// counts only on the channels that list it (`floor_for_build`).
    pub build_channel: String,
    pub lock_wait: Duration,
}

impl Context {
    /// The context for `exe`, refused unless it's
    /// `<program files>\Lodestar\lodestar.exe`.
    pub fn new(
        exe: &Path,
        program_files: Option<&Path>,
        program_data: Option<String>,
        version: &str,
        target: Option<Target>,
        now: u64,
        embedded: Embedded,
    ) -> Result<Context, Refusal> {
        let signals = win::Signals {
            service_account: true,
            exe: Some(exe.to_path_buf()),
            program_files: program_files.map(Path::to_path_buf),
            ..win::Signals::default()
        };
        if win::detect(&signals) != win::InstallKind::Msi {
            return Err(Refusal::NotInstalled);
        }
        let install = exe.parent().ok_or(Refusal::NotInstalled)?;
        Ok(Context {
            data_dir: crate::windows::service::default_data_dir(program_data),
            staging: Staging::of(install),
            running: Version::parse(version).ok(),
            target,
            now,
            embedded,
            build_channel: env!("LODESTAR_BUILD_CHANNEL").to_string(),
            lock_wait: LOCK_WAIT,
        })
    }

    /// The context for the helper's copy at `exe`, refused unless it's a
    /// `run-<32 hex>.exe` directly in `<program files>\Lodestar\updates`.
    pub fn for_copy(
        exe: &Path,
        program_files: Option<&Path>,
        program_data: Option<String>,
        version: &str,
        target: Option<Target>,
        now: u64,
        embedded: Embedded,
    ) -> Result<Context, Refusal> {
        let name = exe
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or(Refusal::NotInstalled)?;
        let hex = name
            .strip_prefix("run-")
            .and_then(|n| n.strip_suffix(".exe"))
            .ok_or(Refusal::NotInstalled)?;
        if hex.len() != 32 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(Refusal::NotInstalled);
        }
        let staging = exe.parent().ok_or(Refusal::NotInstalled)?;
        if staging.file_name().and_then(|n| n.to_str()) != Some(UPDATES) {
            return Err(Refusal::NotInstalled);
        }
        let install = staging.parent().ok_or(Refusal::NotInstalled)?;
        Context::new(
            &install.join("lodestar.exe"),
            program_files,
            program_data,
            version,
            target,
            now,
            embedded,
        )
    }

    #[cfg(test)]
    fn updates(&self) -> PathBuf {
        self.data_dir.join(UPDATES)
    }
}

/// What the system does for the helper: Windows, or a test's fake.
pub trait System {
    /// Why the data folder isn't private, as the service checks it.
    fn check_data(&self, dir: &Path) -> Result<(), String>;
    /// Creates the staging folder private to SYSTEM and Administrators,
    /// or checks that it is.
    fn secure_staging(&self, dir: &Path) -> Result<(), String>;
    /// Refuses an MSI whose Authenticode signature doesn't verify; one
    /// with none passes (§2.23).
    fn authenticode(&self, msi: &Path) -> Result<(), String>;
    /// Stops the service, returning once it has stopped.
    fn stop_service(&self) -> io::Result<()>;
    fn start_service(&self);
    /// Starts the stopped service for one scrub of `snapshot` in
    /// `data_dir` (`windows::service::RESTORE_SCRUB` with `nonce`), under
    /// its own account, and waits up to `wait` for it to stop; the reason
    /// when the start isn't accepted or it doesn't stop in time. Whether
    /// it finished is `windows::service::SCRUB_RESULT`, which the caller
    /// reads; the caller also puts the start type back and stops it.
    fn scrub_snapshot(
        &self,
        data_dir: &Path,
        snapshot: &str,
        nonce: &str,
        wait: Duration,
    ) -> Result<(), String>;
    /// Runs `msiexec` with `args`; its exit code. The helper's copy runs
    /// it ([`run_copy`]), never the program in Program Files.
    fn msiexec(&self, args: &[OsString]) -> io::Result<i32>;
    /// Hands an `msiexec` run (the journal's pending [`rollback::MsiRun`])
    /// to a copy of the helper in staging, so the install folder isn't in
    /// use while it's replaced ([`stage_copy`]). On Windows the copy runs
    /// it and starts the task again; tests run it here.
    fn run_msiexec(&self, staging: &Path, args: &[OsString], copy: &str) -> Result<Ran, String>;
    /// Whether the service reaches Running within [`HEALTH_WAIT`] and
    /// stays there for [`HEALTH_HOLD`].
    fn healthy(&self) -> bool;
    /// The version of the program on disk in Program Files, when an install
    /// is judged. On Windows that's this process's own version: the run
    /// that judges an install's answer is a run of that program that reads
    /// the answer after `msiexec` ended (the copy's, the boot run or one
    /// the service starts). A program still loaded while msiexec ran makes
    /// its replacement wait for a restart (3010), never an exit 0. Tests,
    /// which run `msiexec` in the same process, model what it put on disk.
    fn on_disk(&self, ctx: &Context) -> Option<String> {
        ctx.running.as_ref().map(ToString::to_string)
    }
    /// Sets the service's start type.
    fn set_start(&self, start: Start) -> io::Result<()>;
    /// The service's start type now.
    fn start_type(&self) -> io::Result<Start>;
    /// Writes an error to the Windows Event Log (Application).
    fn event_log(&self, message: &str);
    /// A Warning (event ID [`WARNING_EVENT`]) to the Application log, from
    /// the same source: the install goes on, but something an
    /// administrator should know about.
    fn event_warning(&self, message: &str) {
        self.event_log(message);
    }
    /// How many processes run as the service's account.
    fn service_processes(&self) -> io::Result<usize>;
    /// When Windows last booted, in Unix seconds: the boot identity that
    /// bounds a reinstall's wait for a restart.
    fn boot_time(&self) -> io::Result<u64>;
    /// Waits, up to `wait`, until Windows Installer runs no install (its
    /// `Global\_MSIExecute` mutex is gone); whether it's idle.
    fn installer_idle(&self, wait: Duration) -> bool;
    /// Called once each copy into staging is written (tests change the
    /// data folder here).
    fn copied(&self, _name: &str) {}
    /// Called at each pass [`take_lock`] finds `.lock` busy (tests let go
    /// of a lock they hold here).
    fn lock_busy(&self) {}
}

/// What [`System::run_msiexec`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ran {
    /// Ran here (tests): its exit code.
    #[cfg_attr(all(windows, not(test)), allow(dead_code))]
    Code(i32),
    /// Handed to the copy; the run after it finishes.
    HandedOff,
}

/// A service start type ([`System::set_start`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Start {
    /// During a rollback, and after a halt: the SCM's failure actions
    /// can't start it either.
    Disabled,
    /// Started by hand only.
    Manual,
    /// Delayed automatic, as the MSI installs it.
    Auto,
    /// Automatic, not delayed.
    Immediate,
}

/// What a run did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// No request.
    Nothing,
    /// Installed and healthy; `restart` when Windows must restart to
    /// finish replacing an in-use file.
    Installed { version: Version, restart: bool },
    /// `msiexec` failed and rolled back; the version is skipped. `why`, a
    /// plain reason when there's more to say than the code.
    Failed {
        version: Version,
        code: i32,
        why: Option<String>,
    },
    /// `msiexec` failed because the service couldn't start (1920, as when
    /// `lodestar.exe` is held open): rolled back, not skipped, and tried
    /// again at the next run of the helper (`attempts` of
    /// [`msi::MAX_BLOCKED`] so far).
    InstallBlocked {
        version: Version,
        code: i32,
        attempts: u32,
    },
    /// Windows Installer was busy (another install); nothing changed and
    /// nothing is skipped.
    InstallerBusy { version: Version, code: i32 },
    /// Installed, but probation failed, and the rollback restored the
    /// store and reinstalled `to` ([`super::rollback`]); `healthy` is the
    /// old version's own health afterwards.
    RolledBack {
        failed: String,
        to: String,
        healthy: bool,
    },
    /// The rollback stopped for now (transient); the next run retries.
    RollbackPending { why: String },
    /// Probation failed and the rollback couldn't go on: `recovery` says
    /// what an administrator does.
    RollbackHalted { why: String, recovery: String },
    /// An install a crash interrupted never happened: the old version is
    /// still the one on disk.
    InstallInterrupted { version: String },
    /// `msiexec` was handed to the helper's copy, which starts the task
    /// again when it's done.
    HandedOff,
    /// The copy refused before `msiexec` ran: nothing changed.
    CopyRefused { why: String },
}

impl Outcome {
    pub fn code(&self) -> &'static str {
        match self {
            Outcome::Nothing => "nothing",
            Outcome::Installed { .. } => "installed",
            Outcome::Failed { .. } => "install_failed",
            Outcome::InstallBlocked { .. } => "install_blocked",
            Outcome::InstallerBusy { .. } => "installer_busy",
            Outcome::RolledBack { .. } => "rolled_back",
            Outcome::RollbackPending { .. } => "rollback_pending",
            Outcome::RollbackHalted { .. } => "rollback_halted",
            Outcome::InstallInterrupted { .. } => "install_interrupted",
            Outcome::HandedOff => "handed_off",
            Outcome::CopyRefused { .. } => "copy_refused",
        }
    }
}

fn io_refusal(what: &str) -> impl Fn(io::Error) -> Refusal + '_ {
    move |e| Refusal::Io(format!("{what}: {e}"))
}

/// One run: the steps in the module docs. A journal in staging (a
/// probation or rollback a restart or crash interrupted) is finished
/// first, before any request ([`rollback::resume`]).
pub fn run(ctx: &Context, sys: &dyn System) -> Result<Outcome, Refusal> {
    let running = ctx.running.clone().ok_or(Refusal::BuildVersion)?;
    let journal_here = std::fs::symlink_metadata(ctx.staging.dir.join(rollback::JOURNAL)).is_ok();
    // Cheap first: no journal and no request, nothing to check (as at
    // most boots).
    if !journal_here && !request_waiting(ctx) {
        // The last copy can't remove itself: it goes here, once it's done.
        if ctx.staging.dir.is_dir() && !rollback::copy_running(ctx, None) {
            clean_copies(&ctx.staging.dir);
        }
        return Ok(Outcome::Nothing);
    }
    let data_pin =
        layout::pin_dir(&ctx.data_dir).map_err(|e| Refusal::UncheckedBin(e.to_string()))?;
    sys.check_data(&ctx.data_dir)
        .map_err(Refusal::UncheckedBin)?;
    let staging = &ctx.staging;
    sys.secure_staging(&staging.dir).map_err(Refusal::Staging)?;
    // A copy that finished leaves itself behind; one still running stays.
    if !rollback::copy_running(ctx, rollback::read(ctx).ok().flatten().as_ref()) {
        clean_copies(&staging.dir);
    }
    if let Some(journal) = rollback::read(ctx)? {
        match rollback::resume(ctx, sys, &running) {
            // Dropped (another version was installed by hand): go on.
            Ok(None) => {}
            result => {
                let result = result.map(|o| o.unwrap_or(Outcome::Nothing));
                if let Ok(updates_pin) = data_pin.beneath(UPDATES) {
                    publish_plan(ctx, &updates_pin, &running);
                    super::signer::publish(ctx, &updates_pin);
                    answer(ctx, &updates_pin, &journal.id, &journal.to, &result, None);
                }
                drop(data_pin);
                return result;
            }
        }
    }
    let updates_pin = match data_pin.beneath(UPDATES) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Outcome::Nothing),
        r => r.map_err(|e| Refusal::UncheckedBin(e.to_string()))?,
    };
    // With the file's time, which bounds a `rollback` request.
    let Some((bytes, written)) = (match updates_pin.open_file(REQUEST) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        r => Some(r.and_then(|f| {
            let written = f
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs());
            take_capped(f, msi::MAX_REQUEST).map(|b| (b, written))
        })),
    })
    .transpose()
    .map_err(io_refusal("request"))?
    else {
        return Ok(Outcome::Nothing);
    };
    let (request, version) = msi::parse_request(&bytes)?;
    let handled = layout::read_json::<Handled>(&staging.dir.join(msi::HANDLED))
        .ok()
        .flatten();
    // Handled once, unless its install was blocked (1920) and is due again.
    if handled.is_some_and(|h| h.id == request.id) {
        // A Roll back's is never retried: it goes (`remove_manual_request`).
        if request.action == msi::Action::Rollback {
            let _ = updates_pin.remove(REQUEST);
            return Ok(Outcome::Nothing);
        }
        if !blocked_retry(ctx, &request.id, &version) {
            return Ok(Outcome::Nothing);
        }
        // One retry per blocked attempt: the record keeps the count but no
        // longer names the request, so a retry that ends any other way (a
        // refusal, a busy Installer, a stale manifest) isn't repeated.
        if !consume_retry(ctx) {
            return Ok(Outcome::Nothing);
        }
    }
    // Acted on once, whatever happens next.
    let bytes = serde_json::to_vec(&Handled {
        id: request.id.clone(),
    })
    .map_err(|e| Refusal::Io(e.to_string()))?;
    layout::write_atomic(&staging.dir, msi::HANDLED, &bytes).map_err(io_refusal("handled"))?;
    let mut unkept = None;
    let result = match request.action {
        msi::Action::Install => attempt(
            ctx,
            sys,
            &updates_pin,
            &running,
            &request,
            &version,
            &mut unkept,
        ),
        msi::Action::Rollback => manual_rollback(ctx, sys, &running, &request, &version, written),
    };
    publish_plan(ctx, &updates_pin, &running);
    super::signer::publish(ctx, &updates_pin);
    answer(
        ctx,
        &updates_pin,
        &request.answer_id(),
        &version.to_string(),
        &result,
        unkept,
    );
    drop((updates_pin, data_pin));
    result
}

/// How long a `rollback` request stays one the helper acts on, by its
/// file's time: Roll back is asked for now or not at all, so one the
/// helper didn't get to (a task start that never ran) can't restore a
/// weeks-old snapshot at a later boot. The service can set the file's
/// time, but only to have its own request refused, or to make one it
/// could write again anyway look fresh.
pub const ROLLBACK_FRESH: u64 = 60 * 60;

/// A `rollback` request: the running version's manual Roll back
/// ([`rollback::manual`]), from the record in staging alone. The request
/// only says it's wanted, for the version it names, which must be the
/// running one, within [`ROLLBACK_FRESH`] of its writing. A refusal is a
/// Warning in the Event Log as well as the answer, so an administrator
/// sees it without the web page: the Warning has fixed text and the code
/// only (X-event-log-followups), the answer's `detail` the reason.
fn manual_rollback(
    ctx: &Context,
    sys: &dyn System,
    running: &Version,
    request: &msi::Request,
    version: &Version,
    written: Option<u64>,
) -> Result<Outcome, Refusal> {
    let refused = |r: Refusal| {
        sys.event_warning(&manual_refusal_event(running, r.code()));
        r
    };
    if version != running {
        return Err(refused(Refusal::Request("request_version")));
    }
    if written.is_none_or(|at| ctx.now.saturating_sub(at) > ROLLBACK_FRESH) {
        return Err(refused(Refusal::Request("request_stale")));
    }
    rollback::manual(ctx, sys, running, &request.id)
        .map_err(|r| refused(Refusal::ManualRollback(r.code(), r.to_string())))
}

/// Removes the manual Roll back's request (journal `id`, `manual-<id>`)
/// from `<data>\updates\`, through the pinned folder's handle, if the file
/// still holds it. Called once the service is stopped and the marker
/// written (`rollback::steps`): until then the unanswered request is what
/// keeps the service from handing an install over and the command line
/// from asking again (`check::waiting`). After it, the version rolled back
/// to, which may predate `action`, never meets it at a boot. Best effort.
pub(super) fn remove_manual_request(ctx: &Context, id: &str) {
    let Ok(updates) = layout::pin_dir(&ctx.data_dir).and_then(|d| d.beneath(UPDATES)) else {
        return;
    };
    let ours = updates
        .open_file(REQUEST)
        .and_then(|f| take_capped(f, msi::MAX_REQUEST))
        .ok()
        .and_then(|b| msi::parse_request(&b).ok())
        .is_some_and(|(r, _)| r.action == msi::Action::Rollback && r.answer_id() == id);
    if ours {
        let _ = updates.remove(REQUEST);
    }
}

/// The Warning a refused manual Roll back writes: fixed text, the running
/// version and the refusal's code; the reason is in the answer.
pub(super) fn manual_refusal_event(running: &Version, code: &str) -> String {
    format!(
        "Lodestar's update helper didn't roll back {running} by hand ({code}). Nothing was \
         changed, and {running} keeps running. The reason is in {}\\{} in Lodestar's data \
         folder.",
        msi::UPDATES,
        msi::RESULT
    )
}

/// Copies what a manual Roll back of `running` would do
/// ([`rollback::manual_plan`], which hashes the kept MSI: once per answer,
/// which a run that answers can afford) to `<data>\updates\` ([`msi::PLAN`]), for
/// the service's Roll back availability; removes the copy when there's
/// nothing to roll back (no record, a journal under way, the MSI or the
/// snapshot gone). Written beneath the pinned `updates` folder's handle,
/// as the answer is. Display only: the helper never reads it back, and
/// decides a rollback from staging alone. Best effort.
pub(super) fn publish_plan(ctx: &Context, updates: &layout::Pin, running: &Version) {
    let Ok(plan) = rollback::manual_plan(ctx, running) else {
        let _ = updates.remove(msi::PLAN);
        return;
    };
    let copy = msi::PlanCopy {
        format: 1,
        from: plan.from,
        to: plan.to,
        snapshot: plan.snapshot,
    };
    match serde_json::to_vec_pretty(&copy) {
        Ok(bytes) if updates.write_atomic(msi::PLAN, &bytes).is_ok() => {}
        _ => {
            let _ = updates.remove(msi::PLAN);
        }
    }
}

/// Writes the answer to request `id` in `result.json`, beneath the pinned
/// `updates` folder's handle ([`layout::Pin::write_atomic`]): no path
/// beneath the pin is resolved. Display only: the service can write it
/// too, so nothing (no rollback) ever reads it back.
fn answer(
    ctx: &Context,
    updates: &layout::Pin,
    id: &str,
    version: &str,
    result: &Result<Outcome, Refusal>,
    unkept: Option<String>,
) {
    let answer = msi::Answer {
        format: 1,
        id: id.to_string(),
        version: version.to_string(),
        outcome: match result {
            Ok(o) => o.code().to_string(),
            Err(_) => "refused".into(),
        },
        code: match result {
            Ok(
                Outcome::Failed { code, .. }
                | Outcome::InstallerBusy { code, .. }
                | Outcome::InstallBlocked { code, .. },
            ) => Some(code.to_string()),
            // The copy's refusal for owners it couldn't confirm keeps its
            // code, so the Updates screen words it (`install_refused_owners`).
            Ok(Outcome::CopyRefused { why }) if why == win::OWNERS_UNCONFIRMED => Some(why.clone()),
            Ok(_) => None,
            Err(r) => Some(r.code().to_string()),
        },
        restart: matches!(result, Ok(Outcome::Installed { restart: true, .. })),
        detail: match result {
            Ok(Outcome::RollbackHalted { recovery, .. }) => Some(recovery.clone()),
            Ok(Outcome::Failed { why, .. }) => why.clone(),
            // An install with no way back: why none could be kept.
            Ok(_) => unkept.map(|why| {
                format!("No installer for the version installed before could be kept: {why}")
            }),
            // A refused manual Roll back: why, which the Event Log doesn't say.
            Err(Refusal::ManualRollback(_, why)) => Some(why.clone()),
            Err(_) => None,
        },
        at: ctx.now,
    };
    if let Ok(bytes) = serde_json::to_vec_pretty(&answer) {
        let _ = updates.write_atomic(msi::RESULT, &bytes);
    }
}

/// `handled.json` in staging.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Handled {
    id: String,
}

/// In staging: installs of one version that failed on 1920
/// ([`msi::held_open`]) in a row, and the request that last tried. Only
/// the helper writes it; it's bounded by [`msi::MAX_BLOCKED`].
pub const BLOCKED: &str = "blocked.json";

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Blocked {
    version: String,
    id: String,
    attempts: u32,
}

fn read_blocked(ctx: &Context) -> Option<Blocked> {
    layout::read_json(&ctx.staging.dir.join(BLOCKED))
        .ok()
        .flatten()
}

/// Whether request `id` was blocked last time and may be tried again: not
/// once the user has skipped the version since (`<data>\bin\skipped`; the
/// service can write it, but it can only stop a retry, so it fails safe:
/// a list that can't be read stops it too).
fn blocked_retry(ctx: &Context, id: &str, version: &Version) -> bool {
    let due = read_blocked(ctx).is_some_and(|b| {
        b.id == id && b.version == version.to_string() && b.attempts < msi::MAX_BLOCKED
    });
    if !due {
        return false;
    }
    if skipped_since(ctx, version) {
        let _ = std::fs::remove_file(ctx.staging.dir.join(BLOCKED));
        return false;
    }
    true
}

/// Whether `skipped` lists `version` (or can't be read).
fn skipped_since(ctx: &Context, version: &Version) -> bool {
    let Ok(Some(bin)) = data_bin(ctx) else {
        return true;
    };
    match bin.read::<Vec<serde_json::Value>>(win::SKIPPED_FILE) {
        Ok(None) => false,
        Ok(Some(list)) => list
            .iter()
            .any(|e| e.get("version").and_then(|v| v.as_str()) == Some(&version.to_string())),
        Err(_) => true,
    }
}

/// Takes the one retry a blocked attempt allows: the record stays (its
/// count) without its request. Whether it could be saved; without that
/// there's no retry.
fn consume_retry(ctx: &Context) -> bool {
    let Some(mut b) = read_blocked(ctx) else {
        return false;
    };
    b.id.clear();
    serde_json::to_vec(&b)
        .ok()
        .is_some_and(|bytes| layout::write_atomic(&ctx.staging.dir, BLOCKED, &bytes).is_ok())
}

/// The tail of an `msiexec` log in staging, at most [`msi::LOG_TAIL`]
/// bytes, opened as itself (never through a link). `None` when it can't
/// be read, or isn't in staging.
fn log_tail(ctx: &Context, log: &Path) -> Option<Vec<u8>> {
    use std::io::Seek;
    if !rollback::inside_staging(ctx, log) {
        return None;
    }
    let mut f = layout::open_nofollow(log).ok()?;
    let len = f.metadata().ok()?.len();
    // The file's own byte-order mark says how it's encoded, wherever the
    // tail starts: kept in front of a tail that starts past it.
    let mut head = [0u8; 2];
    let bom = f.read_exact(&mut head).is_ok() && head == [0xFF, 0xFE];
    // An even offset, so UTF-16 stays aligned.
    let from = len.saturating_sub(msi::LOG_TAIL) & !1;
    f.seek(io::SeekFrom::Start(from)).ok()?;
    let mut tail = if bom && from > 0 {
        vec![0xFF, 0xFE]
    } else {
        Vec::new()
    };
    f.take(msi::LOG_TAIL).read_to_end(&mut tail).ok()?;
    Some(tail)
}

/// Whether the `msiexec` run that logged to `log` failed on 1920 for the
/// service ([`msi::held_open`]).
pub(super) fn blocked_by_1920(ctx: &Context, code: i32, log: &Path) -> bool {
    code == 1603
        && log_tail(ctx, log).is_some_and(|t| msi::held_open(&t, crate::windows::service::NAME))
}

/// The steps after the request is parsed and recorded.
fn attempt(
    ctx: &Context,
    sys: &dyn System,
    updates_pin: &layout::Pin,
    running: &Version,
    request: &msi::Request,
    version: &Version,
    unkept: &mut Option<String>,
) -> Result<Outcome, Refusal> {
    let version = version.clone();
    if !msi::newer(running, &version) {
        return Err(Refusal::NotNewer);
    }
    let target = ctx.target.ok_or(Refusal::NoArtifact)?;
    let staging = &ctx.staging;
    let incoming = staging.incoming();
    remove_dir(&incoming).map_err(io_refusal("incoming"))?;
    std::fs::create_dir(&incoming).map_err(io_refusal("incoming"))?;

    // The envelope: copied, then verified from the copy.
    let envelope = updates_pin
        .open_file(ENVELOPE)
        .and_then(|from| copy_capped(from, &incoming.join(ENVELOPE), MAX_ENVELOPE as u64))
        .map_err(io_refusal("manifest"))?;
    sys.copied(ENVELOPE);
    let envelope = read_capped(&envelope, MAX_ENVELOPE as u64)
        .map_err(io_refusal("manifest"))?
        .ok_or_else(|| Refusal::Io("manifest: gone from staging".into()))?;
    let loaded = trust_file::load(&staging.dir, &ctx.embedded, &[]);
    if loaded.damaged() {
        return Err(Refusal::Manifest("trust_damaged"));
    }
    let floor = trust_floor(ctx, loaded.state());
    // The build's own time counts where this channel lists the build.
    let embedded =
        crate::update::floor_for_build(&ctx.build_channel, ctx.embedded.clone(), request.channel);
    let checked = lodestar_update::check(&envelope, request.channel, ctx.now, &embedded, &floor)
        .map_err(|e| Refusal::Manifest(e.code()))?;
    // Forward only: an older manifest is refused from now on.
    trust_file::save(&staging.dir, &loaded, checked.next.clone())
        .map_err(io_refusal("trust.json"))?;
    let pin = lodestar_update::install(&checked, &version, target, ArtifactKind::Msi).map_err(
        |e| match e {
            lodestar_update::Error::NoArtifact => Refusal::NoArtifact,
            e => Refusal::Manifest(e.code()),
        },
    )?;

    // The MSI: copied, then the copy checked.
    let name = msi::msi_name(&version);
    let staged = match updates_pin
        .open_file(&name)
        .and_then(|from| copy_capped(from, &incoming.join(&name), pin.size))
    {
        Err(e) if e.kind() == io::ErrorKind::FileTooLarge => return Err(Refusal::Mismatch),
        other => other.map_err(io_refusal("msi"))?,
    };
    sys.copied(&name);
    let (sha256, size) = hash(&staged).map_err(io_refusal("msi"))?;
    if size != pin.size || sha256 != pin.sha256 {
        return Err(Refusal::Mismatch);
    }
    sys.authenticode(&staged).map_err(Refusal::Authenticode)?;
    let pins = Pins {
        version: version.to_string(),
        channel: request.channel,
        sha256: pin.sha256.to_hex(),
        size: pin.size,
    };
    // Before anything changes: a rollback of this install must be able to
    // reinstall the version installed now.
    let kept = keep_running(
        ctx,
        sys,
        updates_pin,
        &checked,
        running,
        target,
        request.channel,
    );
    if let Running::Unavailable(why) = &kept {
        // An automatic install needs a way back (owner §2.13, the runner's
        // ruling for X-win-auto-install): refused before anything changes.
        // Install now goes ahead and warns.
        if request.unattended {
            eprintln!(
                "lodestar update-helper: an automatic install refused, with no way back: {}",
                why.detail
            );
            return Err(Refusal::NoWayBack);
        }
        *unkept = Some(why.detail.clone());
    }

    // The start type now, so a rollback (or a passed probation, since the
    // MSI resets it) puts back what the administrator chose.
    let start_before = match sys.start_type() {
        Ok(Start::Disabled) | Err(_) => None,
        Ok(other) => Some(other),
    };
    // The service stops; `.lock` proves it.
    if sys.stop_service().is_err() {
        // It may still stop late: start it either way.
        sys.start_service();
        return Err(Refusal::Busy("service_running"));
    }
    let locked = data_bin(ctx)
        .map_err(io_refusal("bin"))
        .and_then(|b| b.ok_or(Refusal::Busy("bin_missing")))
        .and_then(|bin| take_lock(sys, &bin, ctx.lock_wait).map(drop));
    if let Err(e) = locked {
        sys.start_service();
        return Err(e);
    }
    // Nothing may run as the service's account while SYSTEM installs: the
    // MSI's custom actions walk the data folder (#640's security review).
    if let Err(e) = rollback::no_service_processes(sys) {
        sys.start_service();
        return Err(service_processes_refusal(sys, &e));
    }
    // Before msiexec: a crash from here on is finished by the next run.
    let args = msi::msiexec_args(&staged, &staging.log());
    // The run's log is its own: an earlier one's 1920 is never read.
    let _ = std::fs::remove_file(staging.log());
    let mut journal = match rollback::installing(ctx, &request.id, running, &version) {
        Ok(j) => j,
        Err(e) => {
            sys.start_service();
            return Err(e);
        }
    };
    let copy = match copy_name() {
        Ok(c) => c,
        Err(_) => {
            sys.start_service();
            return Err(Refusal::Busy("helper_copy_failed"));
        }
    };
    journal.start_before = start_before;
    journal.msi = Some(rollback::MsiRun {
        purpose: rollback::Purpose::Install,
        msi: staged.to_string_lossy().into_owned(),
        log: staging.log().to_string_lossy().into_owned(),
        pins,
        copy: copy.clone(),
    });
    if let Err(e) = rollback::write(ctx, &journal) {
        sys.start_service();
        return Err(e);
    }
    // Committed: the install goes ahead from here.
    if let Running::Unavailable(why) = &kept {
        no_way_back_warning(sys, running, &version, why);
    }
    match sys.run_msiexec(&staging.dir, &args, &copy) {
        Ok(Ran::Code(code)) => Ok(after_install(ctx, sys, journal, code)),
        Ok(Ran::HandedOff) => Ok(Outcome::HandedOff),
        // Never from Program Files instead: refused, nothing changed.
        Err(why) => {
            eprintln!("lodestar update-helper: the helper's copy: {why}");
            rollback::clear(ctx);
            sys.start_service();
            Err(Refusal::Busy("helper_copy_failed"))
        }
    }
}

// What the update helper writes to the Application log, which every local
// user can read (Legal Notice section 5: what happened, how to fix it, and
// folder paths). So each reason is fixed text and Lodestar's own parsed
// values alone: a count and semver versions, whose grammar holds only
// `0-9 A-Z a-z . - +`. Never an account, a path, a config value or a
// secret (X-event-log-followups).

/// Why an install Windows Installer blocked (error 1920) is skipped.
fn blocked_reason(attempts: u32, version: &Version) -> String {
    format!(
        "Windows Installer couldn't start the Lodestar service at the end of the install \
         ({attempts} times in a row; error 1920): another program may hold lodestar.exe open, \
         or {version} doesn't start. {version} is skipped."
    )
}

/// Why an install that exited 0 but didn't replace the program is skipped.
/// `from` is the journal's own text, read back from disk: shown only as a
/// version, else as fixed words.
fn not_replaced_reason(version: &Version, from: &str) -> String {
    let from =
        Version::parse(from).map_or_else(|_| "an earlier version".to_owned(), |v| v.to_string());
    format!(
        "Windows Installer reported {version} installed (exit 0), but the program in Program \
         Files is still {from}, so it wasn't. {version} is skipped. To install it, an \
         administrator repairs or removes Lodestar in Settings > Apps, then installs the \
         {version} MSI by hand."
    )
}

/// What follows the install's `msiexec`, inline or once the copy has
/// answered.
pub(super) fn after_install(
    ctx: &Context,
    sys: &dyn System,
    mut journal: rollback::Journal,
    code: i32,
) -> Outcome {
    let Some(run) = journal.msi.take() else {
        rollback::clear(ctx);
        sys.start_service();
        return Outcome::InstallInterrupted {
            version: journal.to.clone(),
        };
    };
    let version = Version::parse(&journal.to).unwrap_or_else(|_| Version::new(0, 0, 0));
    let blocked = blocked_by_1920(ctx, code, Path::new(&run.log));
    // Installed, or an ordinary failure: the count of blocked installs in
    // a row ends. A busy Installer changes nothing.
    if !blocked && !matches!(msi::installed(code), Installed::Busy(_)) {
        let _ = std::fs::remove_file(ctx.staging.dir.join(BLOCKED));
    }
    match msi::installed(code) {
        Installed::Failed(code) if blocked => {
            // Rolled back, as any failure; tried again (bounded), not skipped.
            rollback::clear(ctx);
            let attempts = read_blocked(ctx)
                .filter(|b| b.version == journal.to)
                .map_or(0, |b| b.attempts)
                .saturating_add(1);
            if attempts >= msi::MAX_BLOCKED {
                let _ = std::fs::remove_file(ctx.staging.dir.join(BLOCKED));
                mark_failed(ctx, sys, &version);
                sys.start_service();
                let why = blocked_reason(attempts, &version);
                sys.event_log(&format!("Lodestar's update helper: {why}"));
                return Outcome::Failed {
                    version,
                    code,
                    why: Some(why),
                };
            }
            let record = Blocked {
                version: journal.to.clone(),
                id: journal.id.clone(),
                attempts,
            };
            let saved = serde_json::to_vec(&record)
                .ok()
                .is_some_and(|b| layout::write_atomic(&ctx.staging.dir, BLOCKED, &b).is_ok());
            if !saved {
                // Without its count the bound couldn't hold: an ordinary
                // failure, as before this retry existed.
                mark_failed(ctx, sys, &version);
                sys.start_service();
                return Outcome::Failed {
                    version,
                    code,
                    why: None,
                };
            }
            sys.start_service();
            Outcome::InstallBlocked {
                version,
                code,
                attempts,
            }
        }
        Installed::Failed(code) => {
            // Windows Installer rolled it back: nothing to roll back here.
            rollback::clear(ctx);
            mark_failed(ctx, sys, &version);
            sys.start_service();
            Outcome::Failed {
                version,
                code,
                why: None,
            }
        }
        Installed::Busy(code) => {
            rollback::clear(ctx);
            sys.start_service();
            Outcome::InstallerBusy { version, code }
        }
        Installed::Done if sys.on_disk(ctx).as_deref() == Some(journal.from.as_str()) => {
            // Exit 0, but `from` is still the program on disk: Windows
            // Installer counts `to` installed without having replaced the
            // program (a maintenance run of a package it already has, after a
            // restart that never put it in place). Reporting it installed
            // would offer it again at every check; skipped, with the reason.
            rollback::clear(ctx);
            mark_failed(ctx, sys, &version);
            let _ = sys.set_start(journal.start_before.unwrap_or(Start::Auto));
            sys.start_service();
            let why = not_replaced_reason(&version, &journal.from);
            sys.event_log(&format!("Lodestar's update helper: {why}"));
            Outcome::Failed {
                version,
                code,
                why: Some(why),
            }
        }
        done => {
            // Installed: a staging problem doesn't undo that, so it's
            // reported and probation still runs.
            let staged = Path::new(&run.msi);
            if rollback::inside_staging(ctx, staged)
                && let Err(e) = keep(&ctx.staging, staged, &run.pins)
            {
                eprintln!("lodestar update-helper: keeping the MSI for rollback: {e}");
            }
            // A 3010 waits for the restart only while the program on disk is
            // still `from`: the copy ran msiexec once the program had ended,
            // so `to` is usually in place and running, and judged now.
            let restart = done == Installed::RestartNeeded
                && sys.on_disk(ctx).as_deref() == Some(journal.from.as_str());
            // The restart flag and the cleared run in the same write.
            journal.restart = restart;
            journal.answer = None;
            let _ = rollback::write(ctx, &journal);
            super::signer::record(ctx, &journal.to, Some(&run.pins));
            rollback::probation(ctx, sys, journal, restart)
        }
    }
}

/// An `msiexec` that started and then didn't finish with a code (its
/// deadline, or no exit code): not a refusal, since it may have changed
/// things.
const MSIEXEC_UNFINISHED: &str = "msiexec_unfinished";

/// Whether [`System::msiexec`]'s error came after `msiexec` started.
fn started_then_failed(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::TimedOut | io::ErrorKind::Interrupted
    )
}

/// A fresh, unpredictable name for the helper's copy: `run-<32 hex>.exe`.
pub(super) fn copy_name() -> io::Result<String> {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).map_err(|_| io::Error::other("no randomness"))?;
    let hex: String = b.iter().map(|x| format!("{x:02x}")).collect();
    Ok(format!("run-{hex}.exe"))
}

/// The helper's copy in staging (`self_name` is its file name): runs the
/// journal's pending `msiexec`, and nothing else. In order:
/// 1. staging checked again (private, not a link) and pinned;
/// 2. its lock (created only now, so checks never create it), so no helper
///    run takes the journal from it;
/// 3. `wait()`: its parent helper run has ended ([`parent_gone`]);
/// 4. the pending run must name this copy, its MSI and log must be inside
///    staging, and the MSI must still match its pins;
/// 5. the service stopped, nothing running as its account;
/// 6. `msiexec`, then its exit code left for the next run. A refusal from
///    step 3 on is left as the answer too, so it's reported, not lost. An
///    `msiexec` that started and didn't finish leaves no answer, and the
///    lock is held until Windows Installer is idle (bounded by
///    [`INSTALLER_IDLE_WAIT`]), so no run judges meanwhile.
pub fn run_copy(
    ctx: &Context,
    sys: &dyn System,
    self_name: &str,
    wait: &dyn Fn() -> bool,
) -> Result<i32, Refusal> {
    sys.secure_staging(&ctx.staging.dir)
        .map_err(Refusal::Staging)?;
    let _pin = layout::pin_dir(&ctx.staging.dir).map_err(|e| Refusal::Staging(e.to_string()))?;
    let lock = rollback::msi_lock(ctx, true)
        .map_err(io_refusal("msiexec.lock"))?
        .ok_or(Refusal::Busy("copy_running"))?;
    let journal = rollback::read(ctx)?.ok_or(Refusal::Request("no_journal"))?;
    let run = journal
        .msi
        .clone()
        .ok_or(Refusal::Request("no_pending_msiexec"))?;
    if run.copy != self_name {
        return Err(Refusal::Request("not_this_copy"));
    }
    let answer = |code: i32, refused: Option<String>| {
        rollback::write_result(
            ctx,
            &rollback::MsiResult {
                id: journal.id.clone(),
                purpose: run.purpose,
                copy: run.copy.clone(),
                code,
                refused,
            },
        )
    };
    let outcome = (|| {
        if !wait() {
            return Err(Refusal::Busy("helper_running"));
        }
        let (msi, log) = (PathBuf::from(&run.msi), PathBuf::from(&run.log));
        let inside = |p: &Path| {
            p.starts_with(&ctx.staging.dir)
                && !p.components().any(|c| c == std::path::Component::ParentDir)
        };
        if !inside(&msi) || !inside(&log) {
            return Err(Refusal::Request("msiexec_outside_staging"));
        }
        let (sha256, size) = rollback::hash(&msi).map_err(io_refusal("msi"))?;
        if size != run.pins.size || sha256.to_hex() != run.pins.sha256 {
            return Err(Refusal::Mismatch);
        }
        sys.stop_service()
            .map_err(|_| Refusal::Busy("service_running"))?;
        rollback::no_service_processes(sys).map_err(|e| service_processes_refusal(sys, &e))?;
        sys.msiexec(&msi::msiexec_args(&msi, &log)).map_err(|e| {
            if started_then_failed(&e) {
                Refusal::Busy(MSIEXEC_UNFINISHED)
            } else {
                Refusal::Busy("msiexec_not_started")
            }
        })
    })();
    match &outcome {
        Ok(code) => answer(*code, None)?,
        // It started: Windows Installer may still finish. No answer, so the
        // next run judges from the program on disk (or hands off again),
        // once the Installer is idle: until then the lock stays held.
        Err(Refusal::Busy(MSIEXEC_UNFINISHED)) => {
            if !sys.installer_idle(INSTALLER_IDLE_WAIT) {
                eprintln!(
                    "lodestar update-helper: Windows Installer is still busy after the \
                     interrupted msiexec; the next run judges from the program on disk"
                );
            }
        }
        Err(r) => answer(-1, Some(r.code().to_string()))?,
    }
    drop(lock);
    outcome
}

/// Copies the helper (`own`) into staging under a fresh, unpredictable
/// name (`run-<32 hex>.exe`), created new (never over an existing file or
/// through a link), flushed, then held open for reading only (no write or
/// delete sharing on Windows) and checked: its SHA-256 must be `own`'s.
/// Earlier copies go first. The caller has checked staging's ACL and
/// pinned it.
pub fn stage_copy(staging: &Path, own: &Path, name: &str) -> io::Result<(PathBuf, std::fs::File)> {
    clean_copies(staging);
    let copy = staging.join(name);
    {
        let mut src = layout::open_nofollow(own)?;
        let mut dst = layout::options().write(true).create_new(true).open(&copy)?;
        io::copy(&mut src, &mut dst)?;
        dst.sync_all()?;
    }
    let held = hold_read_only(&copy)?;
    let ours = rollback::hash(own)?;
    let theirs = rollback::hash(&copy);
    if theirs.as_ref().ok() != Some(&ours) {
        drop(held);
        let _ = std::fs::remove_file(&copy);
        return Err(io::Error::other("the copy isn't the helper"));
    }
    Ok((copy, held))
}

/// Opens `path` for reading only, sharing only reading on Windows: while
/// it's held nothing can write, rename or delete it.
pub(crate) fn hold_read_only(path: &Path) -> io::Result<std::fs::File> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        layout::options()
            .read(true)
            .share_mode(0x0000_0001)
            .open(path)
    }
    #[cfg(not(windows))]
    {
        layout::options().read(true).open(path)
    }
}

/// The lock the helper run that starts copy `copy` holds until it ends:
/// `run-<hex>.parent` in staging (only SYSTEM and Administrators can
/// open it). The copy waits for it alone ([`parent_gone`]), never for
/// whoever else runs `lodestar.exe`.
pub fn parent_lock(staging: &Path, copy: &str) -> PathBuf {
    staging.join(copy).with_extension("parent")
}

/// Takes copy `copy`'s parent lock, for the helper run about to start it.
/// It's released when the returned file closes, at the latest when the
/// process ends.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn hold_parent(staging: &Path, copy: &str) -> io::Result<std::fs::File> {
    let f = layout::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(parent_lock(staging, copy))?;
    match f.try_lock() {
        Ok(()) => Ok(f),
        Err(std::fs::TryLockError::WouldBlock) => {
            Err(io::Error::other("the copy's parent lock is held"))
        }
        Err(std::fs::TryLockError::Error(e)) => Err(e),
    }
}

/// How often [`parent_gone`] looks.
const PARENT_POLL: Duration = Duration::from_millis(200);

/// Waits, up to `wait`, until the helper run that started copy `copy` has
/// ended: its parent lock ([`hold_parent`]) is free, or was never there.
/// Whether it has; a lock that can't be opened counts as held.
pub fn parent_gone(staging: &Path, copy: &str, wait: Duration) -> bool {
    parent_gone_with(staging, copy, wait, Instant::now, std::thread::sleep)
}

fn parent_gone_with(
    staging: &Path,
    copy: &str,
    wait: Duration,
    now: impl Fn() -> Instant,
    mut sleep: impl FnMut(Duration),
) -> bool {
    let path = parent_lock(staging, copy);
    let start = now();
    loop {
        let free = match layout::options().read(true).write(true).open(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return true,
            Err(_) => false,
            Ok(f) => match f.try_lock() {
                Ok(()) => true,
                Err(std::fs::TryLockError::WouldBlock) => false,
                Err(std::fs::TryLockError::Error(_)) => return false,
            },
        };
        if free {
            let _ = std::fs::remove_file(&path);
            return true;
        }
        if now().saturating_duration_since(start) >= wait {
            return false;
        }
        sleep(PARENT_POLL);
    }
}

/// Removes earlier copies (`run-*.exe`) and their parent locks
/// (`run-*.parent`) from staging; one still running can't be removed and
/// stays until a later run.
pub fn clean_copies(staging: &Path) {
    let Ok(entries) = std::fs::read_dir(staging) else {
        return;
    };
    for e in entries.flatten() {
        let name = e.file_name();
        let copy = name.to_str().is_some_and(|n| {
            n.starts_with("run-") && (n.ends_with(".exe") || n.ends_with(".parent"))
        });
        if copy && e.file_type().is_ok_and(|t| t.is_file()) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// The refusal for processes the service's account may still own: one
/// still running is `service_processes`; owners the listing couldn't
/// read are `owners_unconfirmed`, written to the Event Log with their
/// count ([`OwnersUnread`]) so the reason is on record.
fn service_processes_refusal(sys: &dyn System, e: &rollback::NotClear) -> Refusal {
    match e {
        rollback::NotClear::OwnersUnread(n) => {
            sys.event_log(&format!(
                "Lodestar's update helper didn't install the update: {n}."
            ));
            Refusal::Busy("owners_unconfirmed")
        }
        _ => Refusal::Busy("service_processes"),
    }
}

/// The trust state a check runs over: the helper's own, raised (never
/// lowered) by the data folder's `trust.json` when it verifies. On a first
/// install the helper has seen no manifest yet; the service's marks keep
/// a replayed older, still unexpired manifest out (#640's security
/// review). The service can only raise them, which refuses more.
///
/// Its signed statements and channel marks are merged forward-only; never
/// its revocation list, which the service could pad (an entry need only
/// parse as a key). Marks more than a day ahead fail the check's own
/// plausibility rule: the service can delay installs, never allow one.
///
/// It's read only beneath the pinned data folder ([`data_bin`]);
/// anything it can't open that way leaves the helper's own state.
fn trust_floor(ctx: &Context, own: &lodestar_update::TrustState) -> lodestar_update::TrustState {
    let Ok(Some(bin)) = data_bin(ctx) else {
        return own.clone();
    };
    let data = trust_file::load_in(&bin, &ctx.embedded, &[]);
    if data.damaged() {
        return own.clone();
    }
    // Its statements come too (each verified under the embedded recovery
    // key when it loaded), so a rotation it saw doesn't reset the marks it
    // raised; its revocation list never does.
    let mut theirs = data.state().clone();
    theirs.revoked.clear();
    lodestar_update::TrustState::merge(own, theirs)
}

/// `<data>\bin`, opened beneath a fresh pin of the data folder
/// ([`Bin::existing_in`]), so no path through the data folder is
/// resolved again: every write the helper makes in it goes beneath the
/// folder's own handle.
pub(super) fn data_bin(ctx: &Context) -> io::Result<Option<Bin>> {
    Bin::existing_in(&layout::pin_dir(&ctx.data_dir)?)
}

/// Takes `.lock`, waiting up to `wait` for the stopped service's handle
/// to go: Windows releases a closed file's lock "depending upon available
/// system resources" (`LockFileEx`). Blocking; only the helper's own
/// process calls it, which runs no async runtime.
pub(super) fn take_lock(sys: &dyn System, bin: &Bin, wait: Duration) -> Result<Lock, Refusal> {
    let deadline = Instant::now() + wait;
    loop {
        if let Some(l) = bin.lock().map_err(io_refusal(".lock"))? {
            return Ok(l);
        }
        if Instant::now() >= deadline {
            return Err(Refusal::Busy("bin_busy"));
        }
        sys.lock_busy();
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// A failed install's version is never offered again: `skipped`, reason
/// `failed`, written under `.lock` in the pinned `<data>\bin` (waited for
/// up to `lock_wait`, [`take_lock`]: the service that just stopped may not
/// have let go of it yet). Best effort: when the lock or the file isn't
/// available the next check offers it again, and it fails the same way.
fn mark_failed(ctx: &Context, sys: &dyn System, version: &Version) {
    let Ok(Some(bin)) = data_bin(ctx) else {
        return;
    };
    let Ok(_lock) = take_lock(sys, &bin, ctx.lock_wait) else {
        return;
    };
    let _ = win::add_skip(&bin, &version.to_string(), SKIP_FAILED);
}

/// What became of keeping the installed version's MSI before an install.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Running {
    /// Already kept as `current\`.
    Kept,
    /// Taken from `updates\`, verified and now kept as `current\`.
    Obtained,
    /// None is kept, so a rollback of this install can't reinstall the
    /// version installed now.
    Unavailable(Unkept),
}

/// Why the installed version's MSI couldn't be kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Unkept {
    /// For the Event Log: fixed text and Lodestar's own values (a file's
    /// name in `updates\`, a version, a code, an error's kind), never an
    /// error's own text.
    pub event: String,
    /// For stderr and `result.json`: the same with the error's own text.
    pub detail: String,
}

impl Unkept {
    fn fixed(event: String) -> Self {
        Unkept {
            detail: event.clone(),
            event,
        }
    }

    /// `event`, with `why` in the detail only.
    fn with(event: String, why: &dyn std::fmt::Display) -> Self {
        Unkept {
            detail: format!("{event}: {why}"),
            event,
        }
    }

    /// An I/O step that failed: its kind in the event, its text in the
    /// detail (it may name a full path).
    fn io(what: String, e: &io::Error) -> Self {
        Self::with(format!("{what} ({})", e.kind()), e)
    }
}

/// Keeps an MSI for the version installed now (`running`, this build)
/// before an install replaces it. After an MSI installed by hand, staging
/// keeps none, so a rollback of the first in-app install had nothing to
/// reinstall. The MSI comes from the service's `updates\`
/// (`msi_name(running)`) through the pinned folder, and is checked as an
/// install's own MSI against the same checked envelope: its pin (an
/// unlisted, withdrawn or other-target version has none), a copy capped at
/// the pin's size, SHA-256 and size, then Authenticode. Never Windows
/// Installer's cache. [`keep`] writes the pins last, so a crash leaves it
/// either kept or not, and [`kept_as_current`] checks the MSI against
/// them. The install's own `keep` then moves it to `previous\`.
///
/// Nothing here refuses the install: without a kept MSI, Install now's
/// install goes on, and once it's committed [`no_way_back_warning`] says
/// so in the Event Log. An automatic one (`unattended`) is refused by the
/// caller instead ([`msi::Refusal::NoWayBack`]).
#[allow(clippy::too_many_arguments)]
fn keep_running(
    ctx: &Context,
    sys: &dyn System,
    updates_pin: &layout::Pin,
    checked: &lodestar_update::Checked,
    running: &Version,
    target: Target,
    channel: lodestar_update::Channel,
) -> Running {
    if kept_as_current(&ctx.staging, running) {
        return Running::Kept;
    }
    match obtain_running(ctx, sys, updates_pin, checked, running, target, channel) {
        Ok(()) => Running::Obtained,
        Err(why) => {
            eprintln!(
                "lodestar update-helper: no installer for {running}, the version installed \
                 now, could be kept: {}",
                why.detail
            );
            Running::Unavailable(why)
        }
    }
}

/// The Event Log Warning for an install with no way back, written once the
/// install is committed (its journal written), so "goes ahead" holds.
fn no_way_back_warning(sys: &dyn System, running: &Version, to: &Version, why: &Unkept) {
    sys.event_warning(&no_way_back_text(running, to, &why.event));
}

/// [`no_way_back_warning`]'s text, around `why`.
fn no_way_back_text(running: &Version, to: &Version, why: &str) -> String {
    format!(
        "Lodestar's update helper: the update to {to} goes ahead without a way back. \
         No installer for {running}, the version installed now, could be kept: {why}. \
         If {to} fails its health check, the helper can't put {running} back. \
         Restore the backup taken before the update, or install {running}'s MSI by hand."
    )
}

/// Whether `current\` keeps `running`'s MSI, matching its pins.
fn kept_as_current(staging: &Staging, running: &Version) -> bool {
    let current = staging.current();
    let Ok(Some(pins)) = layout::read_json::<Pins>(&current.join(PINS)) else {
        return false;
    };
    if layout::parse_version(&pins.version).as_ref() != Some(running) {
        return false;
    }
    rollback::hash(&current.join(msi::msi_name(running)))
        .is_ok_and(|(sha256, size)| size == pins.size && sha256.to_hex() == pins.sha256)
}

/// [`keep_running`]'s copy, checks and keep; why not, as [`Unkept`]. A
/// file that fails a check is named by its name in `updates\` only.
fn obtain_running(
    ctx: &Context,
    sys: &dyn System,
    updates_pin: &layout::Pin,
    checked: &lodestar_update::Checked,
    running: &Version,
    target: Target,
    channel: lodestar_update::Channel,
) -> Result<(), Unkept> {
    let pin =
        lodestar_update::install(checked, running, target, ArtifactKind::Msi).map_err(|e| {
            Unkept::fixed(format!(
                "the signed list of releases offers no installer for it ({})",
                e.code()
            ))
        })?;
    let name = msi::msi_name(running);
    let suspicious = |what: &str| {
        format!(
            "{name} in Lodestar's updates folder {what}, so it was thrown away. \
             If you didn't put it there, check who can change Lodestar's data folder"
        )
    };
    let from = match updates_pin.open_file(&name) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Err(Unkept::fixed("the service didn't download it".into()));
        }
        // A link, junction or anything but a regular file (its error names
        // the full path, which the Event Log doesn't get).
        Err(e) if e.kind() == io::ErrorKind::InvalidData => {
            return Err(Unkept::with(suspicious("isn't a plain file"), &e));
        }
        Err(e) => {
            return Err(Unkept::io(
                format!("{name} couldn't be opened as a plain file"),
                &e,
            ));
        }
    };
    let staged = match copy_capped(from, &ctx.staging.incoming().join(&name), pin.size) {
        Ok(p) => p,
        Err(e) if e.kind() == io::ErrorKind::FileTooLarge => {
            return Err(Unkept::fixed(suspicious(
                "is larger than the signed list says",
            )));
        }
        Err(e) => return Err(Unkept::io(format!("{name} couldn't be copied"), &e)),
    };
    sys.copied(&name);
    let (sha256, size) =
        hash(&staged).map_err(|e| Unkept::io(format!("{name} couldn't be read"), &e))?;
    if size != pin.size || sha256 != pin.sha256 {
        return Err(Unkept::fixed(suspicious(
            "doesn't match the size and checksum the signed list gives",
        )));
    }
    sys.authenticode(&staged)
        .map_err(|e| Unkept::with(suspicious("failed its signature check"), &e))?;
    let pins = Pins {
        version: running.to_string(),
        channel,
        sha256: pin.sha256.to_hex(),
        size: pin.size,
    };
    keep(&ctx.staging, &staged, &pins).map_err(|e| Unkept::io("keeping it failed".into(), &e))?;
    sys.copied("kept_running");
    Ok(())
}

/// Moves the installed MSI and its pins to `current\`, and the one
/// before to `previous\`.
fn keep(staging: &Staging, staged: &Path, pins: &Pins) -> io::Result<()> {
    let (current, previous) = (staging.current(), staging.previous());
    if current.exists() {
        remove_dir(&previous)?;
        layout::rename_retrying(&current, &previous)?;
    }
    std::fs::create_dir(&current)?;
    let name = staged
        .file_name()
        .ok_or_else(|| io::Error::other("no name"))?;
    layout::rename_retrying(staged, &current.join(name))?;
    let bytes = serde_json::to_vec_pretty(pins).map_err(io::Error::other)?;
    layout::write_atomic(&current, PINS, &bytes)
}

/// Whether a request is waiting in `<data>\updates`, looked up beneath
/// the pinned data folder. One that can't be looked up
/// (a folder that won't pin) counts as waiting, so the run goes on to
/// refuse it.
fn request_waiting(ctx: &Context) -> bool {
    match layout::pin_dir(&ctx.data_dir).and_then(|data| data.beneath(UPDATES)) {
        Err(e) => e.kind() != io::ErrorKind::NotFound,
        Ok(updates) => updates.exists(REQUEST),
    }
}

/// Reads at most `cap` bytes of a file opened as itself; `None` when it's
/// missing, an error past `cap`.
pub(super) fn read_capped(path: &Path, cap: u64) -> io::Result<Option<Vec<u8>>> {
    match layout::open_nofollow(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
        Ok(file) => take_capped(file, cap).map(Some),
    }
}

/// At most `cap` bytes of `file`, an error past it.
fn take_capped(file: std::fs::File, cap: u64) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    file.take(cap + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > cap {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "too large"));
    }
    Ok(bytes)
}

/// Copies `src` (opened as itself, beneath its folder's handle) to a new
/// file `to`, at most `cap` bytes (one more is an error); flushed.
/// Returns `to`.
fn copy_capped(src: std::fs::File, to: &Path, cap: u64) -> io::Result<PathBuf> {
    let mut dst = layout::options().write(true).create_new(true).open(to)?;
    let n = io::copy(&mut src.take(cap + 1), &mut dst)?;
    if n > cap {
        drop(dst);
        let _ = std::fs::remove_file(to);
        return Err(io::Error::new(io::ErrorKind::FileTooLarge, "too large"));
    }
    dst.flush()?;
    dst.sync_all()?;
    Ok(to.to_path_buf())
}

/// The SHA-256 and size of a staged file.
pub(super) fn hash(path: &Path) -> io::Result<(Sha256, u64)> {
    let mut f = layout::options().read(true).open(path)?;
    let mut h = sha2::Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut size = 0u64;
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        size += n as u64;
    }
    Ok((Sha256(h.finalize().into()), size))
}

pub(super) fn remove_dir(path: &Path) -> io::Result<()> {
    match std::fs::remove_dir_all(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// [`System`] on Windows. Every program is started by absolute path from
/// `System32` ([`crate::windows::launch::system_command`]), without a
/// window, in `System32`, and with a minimal environment.
#[cfg(windows)]
pub struct Windows;

#[cfg(windows)]
impl Windows {
    /// One entry in the Application log from the helper's source.
    fn event(kind: &str, id: u32, message: &str) {
        let id = id.to_string();
        let _ = Self::command("eventcreate.exe").and_then(|mut c| {
            c.args([
                "/T",
                kind,
                "/ID",
                &id,
                "/L",
                "APPLICATION",
                "/SO",
                "Lodestar update helper",
                "/D",
                message,
            ]);
            run_bounded(c, "eventcreate", EVENT_LOG_WAIT)
        });
    }

    fn command(relative: &str) -> io::Result<std::process::Command> {
        crate::windows::launch::system_command(relative)
    }

    /// Windows PowerShell from `System32`, set to run the fixed `script`:
    /// no profile, no logo, not interactive, no module path from the
    /// environment, no window ([`Self::command`]). Every script the helper
    /// runs starts here.
    fn powershell_command(script: &str) -> io::Result<std::process::Command> {
        let mut cmd = Self::command(r"WindowsPowerShell\v1.0\powershell.exe")?;
        cmd.args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            script,
        ]);
        Ok(cmd)
    }

    /// Runs a fixed PowerShell `script` (no input), its standard output,
    /// for at most [`POWERSHELL_WAIT`].
    fn powershell(script: &str) -> io::Result<String> {
        let out = output_bounded(
            Self::powershell_command(script)?,
            "powershell",
            POWERSHELL_WAIT,
        )?;
        if out.code != 0 {
            return Err(io::Error::other("powershell failed"));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    fn sc(args: &[&str]) -> io::Result<String> {
        let out = Self::command("sc.exe")?.args(args).output()?;
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// How many processes the account `sid` owns, by each process's
    /// owner SID ([`OWNERS_SCRIPT`], [`count_owned`]). Output that doesn't
    /// parse is an error, and so is an owner that still can't be read at a
    /// second look ([`Self::owners`] again): an error.
    pub fn processes_owned_by(sid: &str) -> io::Result<usize> {
        let first = Self::owners()?;
        let second = if has_unread(&first) {
            Some(Self::owners()?)
        } else {
            None
        };
        count_owned(&first, second.as_ref(), sid).map_err(io::Error::other)
    }

    /// Every process's owner SID ([`OWNERS_SCRIPT`], [`parse_owners`]).
    fn owners() -> io::Result<Owners> {
        parse_owners(&Self::powershell(OWNERS_SCRIPT)?).map_err(io::Error::other)
    }

    /// Polls `sc query` until `state` (`sc`'s state words aren't
    /// translated), or `wait` passes.
    fn wait_for(state: &str, wait: Duration) -> bool {
        let deadline = Instant::now() + wait;
        loop {
            if Self::sc(&["query", crate::windows::service::NAME])
                .is_ok_and(|out| service_state(&out).as_deref() == Some(state))
            {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    }
}

/// Removes every `LODESTAR_*` variable (the relaunch token among them)
/// from what `cmd` starts with.
pub fn clean_env(cmd: &mut std::process::Command) {
    clean_env_of(cmd, std::env::vars_os().map(|(k, _)| k));
}

/// [`clean_env`] over the variable names `names`.
fn clean_env_of(cmd: &mut std::process::Command, names: impl Iterator<Item = OsString>) {
    for k in names {
        if k.to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("LODESTAR_")
        {
            cmd.env_remove(k);
        }
    }
}

/// The start type in `sc qc` output (`START_TYPE : 2   AUTO_START
/// (DELAYED)`; the words aren't translated).
pub fn start_type_of(text: &str) -> Option<Start> {
    let line = text
        .lines()
        .find(|l| l.trim_start().starts_with("START_TYPE"))?;
    let (_, rest) = line.split_once(':')?;
    Some(match rest.split_whitespace().next()? {
        "2" if rest.contains("DELAYED") => Start::Auto,
        "2" => Start::Immediate,
        "3" => Start::Manual,
        "4" => Start::Disabled,
        _ => return None,
    })
}

/// One process's owner as each way of reading it found it: `wmi` from
/// `Win32_Process.GetOwnerSid`, `listed` from `Get-Process
/// -IncludeUserName` (which needs only limited query rights) translated
/// to a SID. `None` where that way couldn't read it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Owner {
    pub wmi: Option<String>,
    pub listed: Option<String>,
}

impl Owner {
    /// Whether either way read the owner.
    pub fn read(&self) -> bool {
        self.wmi.is_some() || self.listed.is_some()
    }

    /// Whether either way found `sid` (so two answers that disagree count
    /// as `sid`'s if either is).
    pub fn is(&self, sid: &str) -> bool {
        [&self.wmi, &self.listed]
            .into_iter()
            .flatten()
            .any(|o| o.eq_ignore_ascii_case(sid))
    }
}

/// Each process id [`OWNERS_SCRIPT`] listed, with its owner.
pub type Owners = std::collections::BTreeMap<u32, Owner>;

/// [`OWNERS_SCRIPT`]'s output: one `P <pid> <sid> <sid> <created>
/// <started>` line per process, then `END <count>`. The SIDs are its
/// owner by `GetOwnerSid`, then by `Get-Process`; the times (UTC ticks)
/// are when CIM says it was created and when `Get-Process` says the
/// process it listed under that id started. `-` stands where a value
/// couldn't be read. The `Get-Process` owner counts only when both times
/// are read and agree within [`SAME_START`]. Anything else (a line that
/// doesn't match, a repeated id, a SID that isn't one, no `END`, a count
/// that disagrees, or no process at all) is refused.
pub fn parse_owners(text: &str) -> Result<Owners, String> {
    let bad = |l: &str| format!("the process list didn't parse at {l:?}");
    let sid = |w: &str, l: &str| match w {
        "-" => Ok(None),
        w if is_sid(w) => Ok(Some(w.to_string())),
        _ => Err(bad(l)),
    };
    let ticks = |w: &str, l: &str| match w {
        "-" => Ok(None),
        w => w.parse::<i64>().map(Some).map_err(|_| bad(l)),
    };
    let mut owners = Owners::new();
    let mut end = None;
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if end.is_some() {
            return Err(bad(line));
        }
        let words: Vec<&str> = line.split(' ').collect();
        match words[..] {
            ["END", n] => end = Some(n.parse::<usize>().map_err(|_| bad(line))?),
            ["P", pid, wmi, listed, created, started] => {
                let pid = pid.parse::<u32>().map_err(|_| bad(line))?;
                let same = match (ticks(created, line)?, ticks(started, line)?) {
                    (Some(a), Some(b)) => a.abs_diff(b) <= SAME_START,
                    _ => false,
                };
                let listed = sid(listed, line)?;
                let owner = Owner {
                    wmi: sid(wmi, line)?,
                    listed: listed.filter(|_| same),
                };
                if owners.insert(pid, owner).is_some() {
                    return Err(bad(line));
                }
            }
            _ => return Err(bad(line)),
        }
    }
    match end {
        Some(n) if n == owners.len() && n > 0 => Ok(owners),
        Some(_) => Err("the process list's count disagrees with its lines".into()),
        None => Err("the process list ended early".into()),
    }
}

/// How far apart, in 100 ns ticks, CIM's creation time and `Get-Process`'s
/// start time may be for one process: one second.
pub const SAME_START: u64 = 10_000_000;

/// A SID's text form: `S-1-` and dash-separated decimal numbers.
fn is_sid(s: &str) -> bool {
    s.strip_prefix("S-1-").is_some_and(|rest| {
        rest.split('-')
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
    })
}

/// Process ids whose owner no listing reads: the Idle process and the
/// System process, which have no token of their own to read.
pub const OWNERLESS: [u32; 2] = [0, 4];

/// Whether `owners` has an owner it couldn't read either way, apart from
/// [`OWNERLESS`].
pub fn has_unread(owners: &Owners) -> bool {
    owners
        .iter()
        .any(|(pid, o)| !o.read() && !OWNERLESS.contains(pid))
}

/// Owners the listing couldn't read either way at a second look: the
/// helper can't confirm which account `n` running processes run as, so
/// it refuses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OwnersUnread(pub usize);

impl std::fmt::Display for OwnersUnread {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the account that owns {} running process(es) couldn't be confirmed",
            self.0
        )
    }
}

impl std::error::Error for OwnersUnread {}

/// The [`OwnersUnread`] an error from the owner listing carries, if any.
pub fn owners_unread(e: &io::Error) -> Option<OwnersUnread> {
    e.get_ref()?.downcast_ref::<OwnersUnread>().copied()
}

/// How many processes `sid` owns across a listing and, when it had
/// owners it couldn't read, a second one. A process counts as `sid`'s if
/// either listing, either way, says so; a process the second listing no
/// longer has has ended. One whose owner neither listing reads, apart
/// from [`OWNERLESS`], is refused.
pub fn count_owned(
    first: &Owners,
    second: Option<&Owners>,
    sid: &str,
) -> Result<usize, OwnersUnread> {
    let mut owned = 0;
    let mut unread = 0;
    let mut pids: std::collections::BTreeSet<u32> = first.keys().copied().collect();
    if let Some(second) = second {
        pids.extend(second.keys().copied());
    }
    for pid in pids {
        let seen: Vec<&Owner> = [first.get(&pid), second.and_then(|s| s.get(&pid))]
            .into_iter()
            .flatten()
            .collect();
        if seen.iter().any(|o| o.is(sid)) {
            owned += 1;
        } else if seen.iter().any(|o| o.read()) || OWNERLESS.contains(&pid) {
            // Read, and someone else's.
        } else if second.is_some() && !second.is_some_and(|s| s.contains_key(&pid)) {
            // Listed once, unreadable, and gone at the second look.
        } else {
            unread += 1;
        }
    }
    if unread > 0 {
        return Err(OwnersUnread(unread));
    }
    Ok(owned)
}

/// The state word in `sc query` output (`STATE : 4  RUNNING`).
pub fn service_state(text: &str) -> Option<String> {
    text.lines().find_map(|l| {
        let (key, rest) = l.split_once(':')?;
        if key.trim() != "STATE" {
            return None;
        }
        rest.split_whitespace().nth(1).map(str::to_string)
    })
}

#[cfg(windows)]
impl System for Windows {
    fn check_data(&self, dir: &Path) -> Result<(), String> {
        use crate::windows::acl::{self, Ops};
        let own = acl::service_sid(crate::windows::service::NAME)
            .map_err(|e| format!("the service's SID: {e}"))?;
        let ops = acl::Windows {
            own_sid: Some(&own),
        };
        let seen = ops
            .inspect(dir)
            .map_err(|e| format!("reading its permissions: {e}"))?
            .ok_or("it doesn't exist")?;
        acl::verdict(&seen, Some(&own))
    }

    fn secure_staging(&self, dir: &Path) -> Result<(), String> {
        use crate::windows::acl;
        acl::secure_dir(dir, None, &acl::Windows { own_sid: None })
    }

    fn authenticode(&self, msi: &Path) -> Result<(), String> {
        let mut cmd = Self::powershell_command(AUTHENTICODE_SCRIPT).map_err(|e| e.to_string())?;
        cmd.env("LODESTAR_HELPER_MSI", msi);
        let out = output_bounded(cmd, "the signature check", POWERSHELL_WAIT)
            .map_err(|e| e.to_string())?;
        authenticode_verdict(&String::from_utf8_lossy(&out.stdout))
    }

    fn stop_service(&self) -> io::Result<()> {
        let _ = Self::sc(&["stop", crate::windows::service::NAME])?;
        if Self::wait_for("STOPPED", STOP_WAIT) {
            Ok(())
        } else {
            Err(io::Error::other("the service didn't stop"))
        }
    }

    fn start_service(&self) {
        let _ = Self::sc(&["start", crate::windows::service::NAME]);
    }

    /// `sc start` with the scrub's arguments; the service finds its own
    /// data folder, so `_data_dir` is for tests' fakes.
    fn scrub_snapshot(
        &self,
        _data_dir: &Path,
        snapshot: &str,
        nonce: &str,
        wait: Duration,
    ) -> Result<(), String> {
        use crate::windows::service::{NAME, RESTORE_SCRUB};
        let out = Self::command("sc.exe")
            .and_then(|mut c| {
                c.args(["start", NAME, RESTORE_SCRUB, snapshot, nonce])
                    .output()
            })
            .map_err(|e| format!("starting the service: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "the service didn't start: {}",
                String::from_utf8_lossy(&out.stdout).trim()
            ));
        }
        if Self::wait_for("STOPPED", wait) {
            Ok(())
        } else {
            Err(format!(
                "it didn't finish within {} minutes",
                wait.as_secs() / 60
            ))
        }
    }

    fn set_start(&self, start: Start) -> io::Result<()> {
        let mode = match start {
            Start::Disabled => "disabled",
            Start::Manual => "demand",
            Start::Auto => "delayed-auto",
            Start::Immediate => "auto",
        };
        let out = Self::command("sc.exe")?
            .args(["config", crate::windows::service::NAME, "start=", mode])
            .output()?;
        if out.status.success() {
            Ok(())
        } else {
            Err(io::Error::other("sc config failed"))
        }
    }

    fn start_type(&self) -> io::Result<Start> {
        let out = Self::sc(&["qc", crate::windows::service::NAME])?;
        start_type_of(&out).ok_or_else(|| io::Error::other("sc qc gave no start type"))
    }

    /// Through `eventcreate` (source "Lodestar update helper"), best effort,
    /// and bounded by [`EVENT_LOG_WAIT`]: a hung `eventcreate` is killed and
    /// the entry given up.
    fn event_log(&self, message: &str) {
        Self::event("ERROR", ERROR_EVENT, message);
    }

    fn event_warning(&self, message: &str) {
        Self::event("WARNING", WARNING_EVENT, message);
    }
    /// The processes the service's account owns, matched by its SID
    /// (`sc showsid`).
    fn service_processes(&self) -> io::Result<usize> {
        let sid = crate::windows::acl::service_sid(crate::windows::service::NAME)?;
        Self::processes_owned_by(&sid)
    }

    /// Checks staging (private, not a link) and pins it, stages the copy
    /// and starts it (`update-helper --run-msi`, nothing else), then lets
    /// this process end so the install folder isn't in use.
    fn run_msiexec(&self, staging: &Path, _args: &[OsString], copy: &str) -> Result<Ran, String> {
        use std::os::windows::process::CommandExt;
        /// `CREATE_NO_WINDOW` and `DETACHED_PROCESS`.
        const FLAGS: u32 = 0x0800_0000 | 0x0000_0008;
        /// `CREATE_BREAKAWAY_FROM_JOB`: out of the task's job, so the copy
        /// outlives this process and the task can be started again.
        const BREAKAWAY: u32 = 0x0100_0000;
        self.secure_staging(staging)?;
        let _pin = layout::pin_dir(staging).map_err(|e| format!("staging: {e}"))?;
        let own = std::env::current_exe().map_err(|e| e.to_string())?;
        let root = crate::windows::launch::system_root().map_err(|e| e.to_string())?;
        let (path, held) =
            stage_copy(staging, &own, copy).map_err(|e| format!("copying the helper: {e}"))?;
        // Held until this process ends: the copy waits for it alone.
        let parent =
            hold_parent(staging, copy).map_err(|e| format!("the copy's parent lock: {e}"))?;
        let start = |flags: u32| {
            let mut cmd = std::process::Command::new(&path);
            crate::windows::launch::started_plainly(&mut cmd, &root);
            cmd.creation_flags(flags)
                .args([msi::COMMAND, COPY_FLAG])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
        };
        // A job that doesn't allow breaking away refuses the flag: then
        // started in it, as the task's own child.
        start(FLAGS | BREAKAWAY)
            .or_else(|_| start(FLAGS))
            .map_err(|e| format!("starting the copy: {e}"))?;
        // The copy holds its own image from here (read-only, and a running
        // image can't be written or deleted).
        drop(held);
        // Never closed here: Windows releases it when this process ends,
        // which is what the copy waits for.
        std::mem::forget(parent);
        Ok(Ran::HandedOff)
    }

    /// Bounded by [`MSIEXEC_WAIT`]: a hung install is ended, never left
    /// holding the copy's lock for good. Every error after the spawn
    /// ([`supervise`]) is `TimedOut` or `Interrupted`, never answered as a
    /// refusal ([`run_copy`]).
    fn msiexec(&self, args: &[OsString]) -> io::Result<i32> {
        // Classified by position (P-4): a failed spawn is never "started",
        // whatever its error's kind.
        let mut child = Self::command("msiexec.exe")
            .and_then(|mut c| c.args(args).spawn())
            .map_err(|e| io::Error::other(format!("starting msiexec: {e}")))?;
        supervise(
            &mut child,
            "msiexec",
            MSIEXEC_WAIT,
            Duration::from_secs(1),
            &Instant::now,
            &mut std::thread::sleep,
        )
    }

    /// `Win32_OperatingSystem.LastBootUpTime`, through PowerShell (the
    /// workspace forbids `unsafe`).
    fn boot_time(&self) -> io::Result<u64> {
        let out = Self::powershell(BOOT_SCRIPT)?;
        boot_time_of(&out).ok_or_else(|| io::Error::other("the boot time can't be read"))
    }

    /// Looks every 5 s; a look that fails counts as busy.
    fn installer_idle(&self, wait: Duration) -> bool {
        let deadline = Instant::now() + wait;
        loop {
            if Self::powershell(INSTALLER_SCRIPT).is_ok_and(|o| installer_idle_of(&o) == Some(true))
            {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_secs(5));
        }
    }

    /// Running within [`HEALTH_WAIT`], then still Running at every look
    /// for [`HEALTH_HOLD`]: a service that starts and then crashes isn't
    /// healthy.
    fn healthy(&self) -> bool {
        if !Self::wait_for("RUNNING", HEALTH_WAIT) {
            return false;
        }
        let until = Instant::now() + HEALTH_HOLD;
        while Instant::now() < until {
            std::thread::sleep(Duration::from_secs(2));
            let running = Self::sc(&["query", crate::windows::service::NAME])
                .is_ok_and(|out| service_state(&out).as_deref() == Some("RUNNING"));
            if !running {
                return false;
            }
        }
        true
    }
}

/// When Windows last booted, in Unix seconds. The CIM query gives up after
/// 30 s (`-OperationTimeoutSec`), so a stuck WMI never holds a run.
pub const BOOT_SCRIPT: &str = "$ErrorActionPreference = 'Stop'
([DateTimeOffset](Get-CimInstance -ClassName Win32_OperatingSystem -OperationTimeoutSec 30).LastBootUpTime).ToUnixTimeSeconds()";

/// `idle` while no install holds Windows Installer's `Global\_MSIExecute`
/// mutex, `busy` otherwise (one that can't be opened counts as busy).
pub const INSTALLER_SCRIPT: &str = "$ErrorActionPreference = 'Stop'
$m = $null
try {
  if ([System.Threading.Mutex]::TryOpenExisting('Global\\_MSIExecute', [ref]$m)) { $m.Dispose(); 'busy' } else { 'idle' }
} catch { 'busy' }";

/// Every process's id and owner SID, for [`parse_owners`]: `P <pid>
/// <wmi> <listed> <created> <started>`, then `END <count>`. `<wmi>` is
/// `Win32_Process`'s `GetOwnerSid`; `<listed>` is `Get-Process
/// -IncludeUserName`'s account for that id, translated to a SID;
/// `<created>` is CIM's `CreationDate` and `<started>` the listed
/// process's `StartTime`, both as UTC ticks; `-` where a value couldn't
/// be read.
pub const OWNERS_SCRIPT: &str = "$ErrorActionPreference = 'Stop'
$names = @{}
$starts = @{}
try {
  foreach ($g in @(Get-Process -IncludeUserName)) {
    if ($g.UserName) {
      $names[[int]$g.Id] = $g.UserName
      try { $starts[[int]$g.Id] = [string]$g.StartTime.ToUniversalTime().Ticks } catch { }
    }
  }
} catch { }
$sids = @{}
$n = 0
foreach ($p in @(Get-CimInstance -ClassName Win32_Process -OperationTimeoutSec 30)) {
  $w = '-'
  try {
    $r = Invoke-CimMethod -InputObject $p -MethodName GetOwnerSid -OperationTimeoutSec 30
    if ($r.ReturnValue -eq 0 -and $r.Sid) { $w = [string]$r.Sid }
  } catch { }
  $l = '-'
  $u = $names[[int]$p.ProcessId]
  if ($u) {
    if (-not $sids.ContainsKey($u)) {
      $sids[$u] = '-'
      try { $sids[$u] = (New-Object System.Security.Principal.NTAccount($u)).Translate([System.Security.Principal.SecurityIdentifier]).Value } catch { }
    }
    $l = $sids[$u]
  }
  $c = '-'
  try { if ($p.CreationDate) { $c = [string]$p.CreationDate.ToUniversalTime().Ticks } } catch { }
  $s = $starts[[int]$p.ProcessId]
  if (-not $s) { $s = '-' }
  'P ' + $p.ProcessId + ' ' + $w + ' ' + $l + ' ' + $c + ' ' + $s
  $n++
}
'END ' + $n";

/// [`BOOT_SCRIPT`]'s answer.
pub fn boot_time_of(text: &str) -> Option<u64> {
    text.trim().parse().ok().filter(|t| *t > 0)
}

/// [`INSTALLER_SCRIPT`]'s answer: whether Windows Installer is idle.
pub fn installer_idle_of(text: &str) -> Option<bool> {
    match text.trim() {
        "idle" => Some(true),
        "busy" => Some(false),
        _ => None,
    }
}

/// `Get-AuthenticodeSignature`'s status for the MSI (the path arrives in
/// an environment variable, so it's never parsed as script).
pub const AUTHENTICODE_SCRIPT: &str = "$ErrorActionPreference = 'Stop'
(Get-AuthenticodeSignature -LiteralPath $env:LODESTAR_HELPER_MSI).Status.ToString()";

/// §2.23: unsigned passes, a valid signature passes, anything else (a
/// signature that doesn't verify, or no answer) is refused.
pub fn authenticode_verdict(status: &str) -> Result<(), String> {
    match status.trim() {
        "NotSigned" | "Valid" => Ok(()),
        "" => Err("its signature couldn't be read".into()),
        other => Err(format!("its signature is {other}")),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use lodestar_update::Channel;
    use lodestar_update::testing::{TestTrust, bytes, envelope, manifest};
    use serde_json::{Value, json};

    use super::*;
    use crate::windows::process::Started;

    const NOW: u64 = 1_800_000_000;
    const MSI: &[u8] = b"the 0.7.0 msi";

    /// An action a test runs at one of the helper's hooks.
    type Hook = Box<dyn Fn() + Send + Sync>;

    #[derive(Default)]
    struct Fake {
        data_private: Option<String>,
        staging_private: Option<String>,
        authenticode: Option<String>,
        stop_fails: bool,
        code: i32,
        unhealthy: bool,
        /// Processes still running as the service's account.
        processes: usize,
        /// The owner listing couldn't read this many owners.
        unread_owners: Option<usize>,
        /// The data folder, for the first msiexec to "migrate" the store:
        /// a snapshot of it, then a changed store.
        migrate: Option<PathBuf>,
        /// Panics at this call (0-based), as a crash would.
        crash_at: Option<usize>,
        /// `lodestar.db` at each msiexec.
        store_seen: Mutex<Vec<Option<Vec<u8>>>>,
        health_looks: Mutex<usize>,
        /// The start type before the update (`Auto` when unset).
        start_before: Option<Start>,
        /// What went to the Event Log.
        events: Mutex<Vec<String>>,
        /// The Warnings that went to the Event Log (not noted as calls).
        warnings: Mutex<Vec<String>>,
        /// Authenticode refuses this MSI only (by file name).
        refuse_signature_of: Option<&'static str>,
        /// Hand msiexec to the copy instead of running it here.
        hand_off: bool,
        /// msiexec fails with this instead of answering (as the deadline's
        /// kill or a lost exit code would).
        msi_error: Option<io::ErrorKind>,
        /// The rollback marker, to record whether it exists at each start.
        watch_marker: Option<PathBuf>,
        marker_at_start: Mutex<Vec<bool>>,
        /// The service's state, as the SCM would see it: msiexec starts it
        /// when `msi_starts` (the MSI's StartServices). A start while
        /// `watch_marker` exists idles, as the real service does
        /// (`windows::service::idle_during_rollback`); once the marker goes
        /// it ends or carries on as `Idle::MarkerGone.exit_code()` says,
        /// noticed at the next health look (its poll comes after the
        /// helper's start). A start of a running service changes nothing
        /// (the SCM's 1056), so a start can't revive an idle one that's
        /// about to end.
        msi_starts: bool,
        running: Mutex<bool>,
        idling: Mutex<bool>,
        /// Called at a test hook (`copied`): (hook name, action).
        at_hook: Option<(&'static str, Hook)>,
        /// When Windows booted (`boot_time`), or an error when `boot_fails`.
        boot: u64,
        boot_fails: bool,
        /// Windows Installer stays busy through `installer_idle`'s wait.
        installer_busy: bool,
        /// Called at `installer_idle`.
        on_idle: Option<Hook>,
        /// Called at each busy pass of `take_lock`, and at each msiexec.
        on_lock_busy: Option<Hook>,
        at_msiexec: Option<Hook>,
        /// What msiexec writes to its log (`/l*v`, the argument after it).
        log: Option<Vec<u8>>,
        /// The program on disk once this fake's msiexec has run: an exit 0
        /// puts its MSI's version there (`lodestar-<v>.msi`), unless
        /// `stays` (a maintenance run that replaces nothing); any other
        /// exit leaves it. Unset (no msiexec here): the run's own version.
        disk: Mutex<Option<String>>,
        stays: bool,
        /// The program on disk after this fake's msiexec whatever its exit
        /// (a 3010 that replaced it anyway: the copy ran once it had ended).
        disk_after: Option<String>,
        /// A source to overwrite once it's copied: (name, path, bytes).
        swap: Option<(String, PathBuf, Vec<u8>)>,
        calls: Mutex<Vec<String>>,
        /// What msiexec was given, and the bytes of the MSI it was given.
        ran: Mutex<Option<(Vec<OsString>, Vec<u8>)>>,
    }

    impl Fake {
        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }
        /// A start of a stopped service: it idles while the marker exists.
        fn started(&self) {
            *self.running.lock().unwrap() = true;
            *self.idling.lock().unwrap() = self.watch_marker.as_ref().is_some_and(|m| m.exists());
        }
        /// An idle service whose marker went ends or carries on, as the
        /// real one decides.
        fn settle(&self) {
            let gone = self.watch_marker.as_ref().is_some_and(|m| !m.exists());
            let mut idling = self.idling.lock().unwrap();
            if *idling && gone {
                *idling = false;
                let carries_on = crate::windows::service::Idle::MarkerGone
                    .exit_code()
                    .is_none();
                let mut running = self.running.lock().unwrap();
                *running = *running && carries_on;
            }
        }
        fn note(&self, s: &str) {
            let n = {
                let mut c = self.calls.lock().unwrap();
                c.push(s.into());
                c.len() - 1
            };
            if self.crash_at == Some(n) {
                panic!("crash at call {n} ({s})");
            }
        }
    }

    impl System for Fake {
        fn check_data(&self, _: &Path) -> Result<(), String> {
            self.data_private.clone().map_or(Ok(()), Err)
        }
        fn secure_staging(&self, dir: &Path) -> Result<(), String> {
            if let Some(why) = &self.staging_private {
                return Err(why.clone());
            }
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())
        }
        fn authenticode(&self, msi: &Path) -> Result<(), String> {
            if self
                .refuse_signature_of
                .is_some_and(|n| msi.file_name().is_some_and(|f| f == n))
            {
                return Err("its signature is HashMismatch".into());
            }
            self.authenticode.clone().map_or(Ok(()), Err)
        }
        fn stop_service(&self) -> io::Result<()> {
            self.note("stop");
            if self.stop_fails {
                Err(io::Error::other("no"))
            } else {
                *self.running.lock().unwrap() = false;
                Ok(())
            }
        }
        /// Finishes, as the service would, without opening the tests'
        /// stores (they aren't databases).
        fn scrub_snapshot(
            &self,
            data: &Path,
            snapshot: &str,
            nonce: &str,
            _: Duration,
        ) -> Result<(), String> {
            self.note("scrub");
            let result = crate::windows::service::ScrubResult {
                snapshot: snapshot.into(),
                nonce: nonce.into(),
            };
            Bin::open(data)
                .and_then(|b| b.write(crate::windows::service::SCRUB_RESULT, &result))
                .map_err(|e| e.to_string())
        }
        fn start_service(&self) {
            if let Some(m) = &self.watch_marker {
                self.marker_at_start.lock().unwrap().push(m.exists());
            }
            if !*self.running.lock().unwrap() {
                self.started();
            }
            self.note("start");
        }
        fn msiexec(&self, args: &[OsString]) -> io::Result<i32> {
            self.note("msiexec");
            if let Some(act) = &self.at_msiexec {
                act();
            }
            if let Some(log) = &self.log {
                std::fs::write(&args[5], log).unwrap();
            }
            if let Some(v) = &self.disk_after {
                *self.disk.lock().unwrap() = Some(v.clone());
            } else if self.code == 0 && self.msi_error.is_none() && !self.stays {
                let name = Path::new(&args[1]).file_name().unwrap().to_string_lossy();
                let v = name
                    .strip_prefix("lodestar-")
                    .and_then(|n| n.strip_suffix(".msi"));
                *self.disk.lock().unwrap() = v.map(str::to_string);
            }
            let msi = std::fs::read(&args[1]).unwrap();
            if let Some(data) = &self.migrate {
                let store = data.join("lodestar.db");
                self.store_seen
                    .lock()
                    .unwrap()
                    .push(std::fs::read(&store).ok());
                let snap = data.join("lodestar.pre-v5.db");
                if !snap.exists() && self.ran.lock().unwrap().is_none() {
                    std::fs::copy(&store, &snap).unwrap();
                    std::fs::write(&store, b"migrated store").unwrap();
                }
            }
            *self.ran.lock().unwrap() = Some((args.to_vec(), msi));
            if self.msi_starts && !*self.running.lock().unwrap() {
                self.started();
            }
            if let Some(kind) = self.msi_error {
                return Err(io::Error::new(kind, "msiexec didn't finish"));
            }
            Ok(self.code)
        }
        /// Unhealthy at the first look only (the failed version), healthy
        /// after (the old one, once rolled back).
        fn healthy(&self) -> bool {
            self.settle();
            let mut n = self.health_looks.lock().unwrap();
            *n += 1;
            // A service that isn't running is never healthy, when tracked.
            if self.msi_starts && !*self.running.lock().unwrap() {
                return false;
            }
            !(self.unhealthy && *n == 1)
        }
        fn set_start(&self, start: Start) -> io::Result<()> {
            self.note(match start {
                Start::Disabled => "disabled",
                Start::Manual => "manual",
                Start::Auto => "auto",
                Start::Immediate => "immediate",
            });
            Ok(())
        }
        fn start_type(&self) -> io::Result<Start> {
            Ok(self.start_before.unwrap_or(Start::Auto))
        }
        fn event_log(&self, message: &str) {
            self.events.lock().unwrap().push(message.into());
            self.note("event");
        }
        fn event_warning(&self, message: &str) {
            self.warnings.lock().unwrap().push(message.into());
        }
        fn service_processes(&self) -> io::Result<usize> {
            match self.unread_owners {
                Some(n) => Err(io::Error::other(OwnersUnread(n))),
                None => Ok(self.processes),
            }
        }
        fn boot_time(&self) -> io::Result<u64> {
            if self.boot_fails {
                return Err(io::Error::other("no boot time"));
            }
            Ok(self.boot)
        }
        fn on_disk(&self, ctx: &Context) -> Option<String> {
            self.disk
                .lock()
                .unwrap()
                .clone()
                .or_else(|| ctx.running.as_ref().map(ToString::to_string))
        }
        fn lock_busy(&self) {
            if let Some(act) = &self.on_lock_busy {
                act();
            }
        }
        fn installer_idle(&self, _: Duration) -> bool {
            self.note("installer_idle");
            if let Some(act) = &self.on_idle {
                act();
            }
            !self.installer_busy
        }
        fn run_msiexec(&self, _: &Path, args: &[OsString], _: &str) -> Result<Ran, String> {
            if self.hand_off {
                self.note("hand_off");
                return Ok(Ran::HandedOff);
            }
            self.msiexec(args).map(Ran::Code).map_err(|e| e.to_string())
        }
        fn copied(&self, name: &str) {
            if let Some((hook, act)) = &self.at_hook
                && *hook == name
            {
                act();
            }
            self.note(&format!("copied {name}"));
            if let Some((n, path, bytes)) = &self.swap
                && n == name
            {
                std::fs::write(path, bytes).unwrap();
            }
        }
    }

    struct Env {
        _tmp: tempfile::TempDir,
        ctx: Context,
        trust: TestTrust,
    }

    impl Env {
        fn new(running: &str) -> Env {
            let tmp = tempfile::tempdir().unwrap();
            let trust = TestTrust::default();
            let ctx = Context {
                data_dir: tmp.path().join("data"),
                staging: Staging::of(&tmp.path().join("Program Files").join("Lodestar")),
                running: Version::parse(running).ok(),
                target: Some(Target::X86_64WindowsMsvc),
                now: NOW,
                embedded: trust.embedded(vec![]),
                build_channel: "dev".into(),
                lock_wait: Duration::from_millis(300),
            };
            std::fs::create_dir_all(ctx.updates()).unwrap();
            // The service has run: `<data>\bin` exists.
            drop(Bin::open(&ctx.data_dir).unwrap());
            Env {
                _tmp: tmp,
                ctx,
                trust,
            }
        }

        fn updates(&self, name: &str) -> PathBuf {
            self.ctx.updates().join(name)
        }

        /// An envelope offering `version`'s MSI pinned to `msi`, dated
        /// `ts`, on `channel`.
        fn envelope(&self, channel: Channel, ts: u64, version: &str, msi: &[u8]) -> Vec<u8> {
            let mut m = manifest(channel, ts, version, b"x");
            m["releases"][0]["artifacts"] = json!([{
                "target": "x86_64-pc-windows-msvc",
                "kind": "msi",
                "url": format!("https://github.com/dvortsis/lodestar-v2/releases/download/v{version}/l.msi"),
                "sha256": Sha256::of(msi).to_hex(),
                "size": msi.len(),
            }]);
            let key = match channel {
                Channel::Nightly => &self.trust.nightly,
                _ => &self.trust.release,
            };
            envelope(&key.signed(&bytes(&m)), None)
        }

        /// What the service leaves: the request (a new id each time), the
        /// envelope, the MSI.
        fn leave(&self, version: &str, channel: Channel, envelope: &[u8], msi: &[u8]) {
            use std::sync::atomic::{AtomicU64, Ordering};
            static NEXT: AtomicU64 = AtomicU64::new(1);
            let id = format!("{:016x}", NEXT.fetch_add(1, Ordering::Relaxed));
            let req = json!({"format": 1, "id": id, "version": version, "channel": channel});
            std::fs::write(self.updates(REQUEST), bytes(&req)).unwrap();
            std::fs::write(self.updates(ENVELOPE), envelope).unwrap();
            let v = Version::parse(version).unwrap();
            std::fs::write(self.updates(&msi::msi_name(&v)), msi).unwrap();
        }

        fn offer(&self, version: &str) {
            let env = self.envelope(Channel::Stable, NOW - 60, version, MSI);
            self.leave(version, Channel::Stable, &env, MSI);
        }

        fn run(&self, fake: &Fake) -> Result<Outcome, Refusal> {
            run(&self.ctx, fake)
        }

        /// The helper's answer in `result.json`.
        fn answer(&self) -> msi::Answer {
            serde_json::from_slice(&std::fs::read(self.updates(msi::RESULT)).unwrap()).unwrap()
        }
    }

    /// Runs the journal's pending msiexec as the copy it names would.
    fn as_copy(env: &Env, fake: &Fake) -> Result<i32, Refusal> {
        let name = rollback::read(&env.ctx)
            .unwrap()
            .and_then(|j| j.msi)
            .map(|r| r.copy)
            .unwrap_or_default();
        run_copy(&env.ctx, fake, &name, &|| true)
    }

    fn refused(r: Result<Outcome, Refusal>) -> &'static str {
        r.unwrap_err().code()
    }

    #[test]
    fn installs_the_verified_copy_and_keeps_it() {
        let env = Env::new("0.6.0");
        env.offer("0.7.0");
        let fake = Fake::default();
        let out = env.run(&fake).unwrap();
        assert_eq!(
            out,
            Outcome::Installed {
                version: Version::new(0, 7, 0),
                restart: false
            }
        );
        // Copy, then verify, then stop, then install.
        assert_eq!(
            fake.calls(),
            [
                "copied manifest.json",
                "copied lodestar-0.7.0.msi",
                "stop",
                "msiexec"
            ]
        );
        let (args, bytes) = fake.ran.lock().unwrap().clone().unwrap();
        let staged = env.ctx.staging.incoming().join("lodestar-0.7.0.msi");
        assert_eq!(
            args,
            msi::msiexec_args(&staged, &env.ctx.staging.log()),
            "fixed arguments, from staging"
        );
        assert_eq!(bytes, MSI);
        // Nothing in the data folder is deleted; the answer is there.
        assert!(env.updates(REQUEST).exists());
        assert!(env.updates("lodestar-0.7.0.msi").exists());
        let a = env.answer();
        assert_eq!(
            (a.outcome.as_str(), a.version.as_str(), a.code, a.restart),
            ("installed", "0.7.0", None, false)
        );
        // The MSI and its pins are kept for rollback.
        let current = env.ctx.staging.current();
        assert_eq!(
            std::fs::read(current.join("lodestar-0.7.0.msi")).unwrap(),
            MSI
        );
        let pins: Pins =
            serde_json::from_slice(&std::fs::read(current.join(PINS)).unwrap()).unwrap();
        assert_eq!(pins.sha256, Sha256::of(MSI).to_hex());
        assert_eq!(pins.size, MSI.len() as u64);
        // Nothing left to do on the next run (at boot, say).
        assert_eq!(env.run(&Fake::default()).unwrap(), Outcome::Nothing);
    }

    /// Rule 1: the MSI swapped in the data folder after the helper copied
    /// it is never installed: the copy is what's verified and run.
    #[test]
    fn a_file_swapped_after_the_copy_is_never_installed() {
        let env = Env::new("0.6.0");
        env.offer("0.7.0");
        let fake = Fake {
            swap: Some((
                "lodestar-0.7.0.msi".into(),
                env.updates("lodestar-0.7.0.msi"),
                b"evil".to_vec(),
            )),
            ..Fake::default()
        };
        env.run(&fake).unwrap();
        assert_eq!(fake.ran.lock().unwrap().clone().unwrap().1, MSI);
    }

    /// Swapped before the copy: the copy doesn't match the pin.
    #[test]
    fn a_wrong_size_or_hash_is_refused() {
        for evil in [&b"the 0.7.0 msj"[..], b"short", b"the 0.7.0 msi, and more"] {
            let env = Env::new("0.6.0");
            env.offer("0.7.0");
            std::fs::write(env.updates("lodestar-0.7.0.msi"), evil).unwrap();
            let fake = Fake::default();
            assert_eq!(refused(env.run(&fake)), "artifact_mismatch");
            assert!(fake.ran.lock().unwrap().is_none());
            assert!(!fake.calls().contains(&"stop".to_string()));
        }
    }

    /// A swapped envelope after the copy changes nothing either.
    #[test]
    fn the_envelope_is_verified_from_its_copy() {
        let env = Env::new("0.6.0");
        env.offer("0.7.0");
        let fake = Fake {
            swap: Some((ENVELOPE.into(), env.updates(ENVELOPE), b"{}".to_vec())),
            ..Fake::default()
        };
        assert_eq!(env.run(&fake).unwrap().code(), "installed");
    }

    /// A validly signed older manifest is refused once a newer one was
    /// seen, whatever the data folder's `trust.json` says: the helper
    /// keeps its own.
    #[test]
    fn a_replayed_older_manifest_is_refused() {
        let env = Env::new("0.6.0");
        // An old manifest offering 0.6.5, recorded before 0.7.0's.
        let old = env.envelope(Channel::Stable, NOW - 3600, "0.6.5", MSI);
        env.offer("0.7.0");
        // The run fails at msiexec, so 0.6.0 is still installed.
        let failing = Fake {
            code: 1603,
            ..Fake::default()
        };
        assert_eq!(env.run(&failing).unwrap().code(), "install_failed");
        // The replay: an older, validly signed, still-current manifest.
        env.leave("0.6.5", Channel::Stable, &old, MSI);
        std::fs::remove_file(env.ctx.data_dir.join("bin").join("trust.json")).ok();
        let fake = Fake::default();
        assert_eq!(refused(env.run(&fake)), "older_than_mark");
        assert!(fake.ran.lock().unwrap().is_none());
    }

    /// The helper holds the high-water mark at least at this build's own
    /// time less a day, above a lower stored mark, on a channel that lists
    /// this build (`floor_for_build`): a manifest dated between the two is
    /// refused there; elsewhere the stored mark alone judges it.
    #[test]
    fn the_helper_holds_the_mark_at_the_build_time() {
        for (build, refuses) in [("stable", true), ("beta", false), ("dev", false)] {
            let mut env = Env::new("0.6.0");
            // Its floor (a day before the build's time) falls after the manifest.
            env.ctx.embedded = env
                .ctx
                .embedded
                .clone()
                .built_at(NOW - 60 + lodestar_update::DAY);
            env.ctx.build_channel = build.into();
            // The helper's own stored mark, below the manifest.
            let mut stored = lodestar_update::TrustState::default();
            let m = stored.channels.entry(Channel::Stable).or_default();
            m.hwm_ts = NOW - 7_200;
            m.hwm_sha256 = Some(lodestar_update::Sha256::of(b"an earlier manifest"));
            std::fs::create_dir_all(&env.ctx.staging.dir).unwrap();
            std::fs::write(
                env.ctx.staging.dir.join(trust_file::FILE),
                stored.to_bytes().unwrap(),
            )
            .unwrap();
            let older = env.envelope(Channel::Stable, NOW - 3600, "0.7.0", MSI);
            env.leave("0.7.0", Channel::Stable, &older, MSI);
            let fake = Fake::default();
            let result = env.run(&fake);
            if refuses {
                assert_eq!(refused(result), "older_than_mark", "{build}");
                assert!(fake.ran.lock().unwrap().is_none());
            } else {
                assert_eq!(result.unwrap().code(), "installed", "{build}");
            }
        }
    }

    #[test]
    fn a_version_that_isnt_newer_is_refused() {
        for (running, offered) in [
            ("0.7.0", "0.7.0"),
            ("0.7.0", "0.6.9"),
            ("0.7.0", "0.7.0-rc.1"),
        ] {
            let env = Env::new(running);
            env.offer(offered);
            let fake = Fake::default();
            assert_eq!(refused(env.run(&fake)), "not_newer", "{offered}");
            assert!(fake.calls().is_empty());
        }
    }

    #[test]
    fn an_unparsed_build_version_installs_nothing() {
        let env = Env::new("not a version");
        env.offer("0.7.0");
        assert_eq!(refused(env.run(&Fake::default())), "build_version_unknown");
    }

    #[test]
    fn an_unchecked_data_folder_installs_nothing() {
        let env = Env::new("0.6.0");
        env.offer("0.7.0");
        let fake = Fake {
            data_private: Some("it inherits".into()),
            ..Fake::default()
        };
        assert_eq!(refused(env.run(&fake)), "bin_unchecked");
        assert!(env.updates(REQUEST).exists());
    }

    #[test]
    fn a_staging_folder_that_isnt_private_installs_nothing() {
        let env = Env::new("0.6.0");
        env.offer("0.7.0");
        let fake = Fake {
            staging_private: Some("it belongs to BU".into()),
            ..Fake::default()
        };
        assert_eq!(refused(env.run(&fake)), "staging_not_private");
        assert!(fake.calls().is_empty());
    }

    #[test]
    fn a_manifest_for_another_channel_is_refused() {
        let env = Env::new("0.6.0");
        // Validly signed by the same key, for Beta.
        let beta = env.envelope(Channel::Beta, NOW - 60, "0.7.0", MSI);
        env.leave("0.7.0", Channel::Stable, &beta, MSI);
        assert_eq!(refused(env.run(&Fake::default())), "wrong_channel");
    }

    /// Rule 5: an expired manifest installs nothing.
    #[test]
    fn a_stale_manifest_is_refused() {
        let env = Env::new("0.6.0");
        let stale = env.envelope(Channel::Stable, NOW - 8 * 86_400, "0.7.0", MSI);
        env.leave("0.7.0", Channel::Stable, &stale, MSI);
        assert_eq!(refused(env.run(&Fake::default())), "not_current");
    }

    #[test]
    fn a_release_without_this_targets_msi_is_refused() {
        let env = Env::new("0.6.0");
        let mut m = manifest(Channel::Stable, NOW - 60, "0.7.0", b"x");
        m["releases"][0]["artifacts"][0]["kind"] = Value::from("binary");
        let e = envelope(&env.trust.release.signed(&bytes(&m)), None);
        env.leave("0.7.0", Channel::Stable, &e, MSI);
        assert_eq!(refused(env.run(&Fake::default())), "no_artifact");
        let mut env = Env::new("0.6.0");
        env.ctx.target = None;
        env.offer("0.7.0");
        assert_eq!(refused(env.run(&Fake::default())), "no_artifact");
    }

    #[test]
    fn a_damaged_request_or_signature_is_refused() {
        let env = Env::new("0.6.0");
        env.offer("0.7.0");
        std::fs::write(env.updates(REQUEST), b"{\"format\":1}").unwrap();
        assert_eq!(refused(env.run(&Fake::default())), "request_unreadable");
        let env = Env::new("0.6.0");
        env.offer("0.7.0");
        let mut e: Value =
            serde_json::from_slice(&std::fs::read(env.updates(ENVELOPE)).unwrap()).unwrap();
        e["manifest"]["minisig"] = Value::from(TestTrust::default().nightly.sign(b"other"));
        std::fs::write(env.updates(ENVELOPE), bytes(&e)).unwrap();
        assert!(env.run(&Fake::default()).is_err());
        let env = Env::new("0.6.0");
        env.offer("0.7.0");
        let fake = Fake {
            authenticode: Some("its signature is HashMismatch".into()),
            ..Fake::default()
        };
        assert_eq!(refused(env.run(&fake)), "authenticode");
        assert!(fake.ran.lock().unwrap().is_none());
    }

    #[test]
    fn no_request_is_nothing_to_do() {
        let env = Env::new("0.6.0");
        assert_eq!(env.run(&Fake::default()).unwrap(), Outcome::Nothing);
        std::fs::remove_dir(env.ctx.updates()).unwrap();
        assert_eq!(env.run(&Fake::default()).unwrap(), Outcome::Nothing);
    }

    /// The service holds `.lock` for its whole run: while anything holds
    /// it, the helper writes nothing and starts the service again.
    #[test]
    fn the_lock_held_by_the_service_stops_the_install() {
        let env = Env::new("0.6.0");
        env.offer("0.7.0");
        let bin = Bin::open(&env.ctx.data_dir).unwrap();
        let held = bin.lock().unwrap().unwrap();
        let fake = Fake::default();
        assert_eq!(refused(env.run(&fake)), "bin_busy");
        assert_eq!(fake.calls().last().unwrap(), "start");
        assert!(fake.ran.lock().unwrap().is_none());
        assert_eq!(
            (env.answer().outcome.as_str(), env.answer().code.as_deref()),
            ("refused", Some("bin_busy"))
        );
        drop(held);
        // That request was answered; a boot run doesn't repeat it.
        assert_eq!(env.run(&Fake::default()).unwrap(), Outcome::Nothing);
        // A new Install (a new id) does.
        env.offer("0.7.0");
        assert_eq!(env.run(&Fake::default()).unwrap().code(), "installed");
    }

    #[test]
    fn a_service_that_wont_stop_installs_nothing() {
        let env = Env::new("0.6.0");
        env.offer("0.7.0");
        let fake = Fake {
            stop_fails: true,
            ..Fake::default()
        };
        assert_eq!(refused(env.run(&fake)), "service_running");
        // Started anyway: it may stop late.
        assert_eq!(
            fake.calls(),
            [
                "copied manifest.json",
                "copied lodestar-0.7.0.msi",
                "stop",
                "start"
            ]
        );
    }

    /// A busy Windows Installer (another install running) skips nothing.
    #[test]
    fn a_busy_installer_skips_nothing() {
        let env = Env::new("0.6.0");
        env.offer("0.7.0");
        let fake = Fake {
            code: 1618,
            ..Fake::default()
        };
        assert_eq!(env.run(&fake).unwrap().code(), "installer_busy");
        assert_eq!(fake.calls().last().unwrap(), "start");
        assert!(!env.ctx.data_dir.join("bin").join("skipped").exists());
        assert_eq!(env.answer().code.as_deref(), Some("1618"));
    }

    /// Links in place of the folder or its files are never read through,
    /// and an oversize envelope is refused.
    #[cfg(unix)]
    #[test]
    fn links_and_oversize_files_are_refused() {
        // `updates` itself a link.
        let env = Env::new("0.6.0");
        env.offer("0.7.0");
        let real = env.ctx.data_dir.join("real-updates");
        std::fs::rename(env.ctx.updates(), &real).unwrap();
        std::os::unix::fs::symlink(&real, env.ctx.updates()).unwrap();
        assert_eq!(refused(env.run(&Fake::default())), "bin_unchecked");
        // A link in place of each file.
        for name in [REQUEST, ENVELOPE, "lodestar-0.7.0.msi"] {
            let env = Env::new("0.6.0");
            env.offer("0.7.0");
            let elsewhere = env.ctx.data_dir.join("elsewhere");
            std::fs::rename(env.updates(name), &elsewhere).unwrap();
            std::os::unix::fs::symlink(&elsewhere, env.updates(name)).unwrap();
            let fake = Fake::default();
            assert_eq!(refused(env.run(&fake)), "io", "{name}");
            assert!(fake.ran.lock().unwrap().is_none(), "{name}");
        }
        // An envelope past the cap.
        let env = Env::new("0.6.0");
        env.offer("0.7.0");
        std::fs::write(env.updates(ENVELOPE), vec![b' '; MAX_ENVELOPE + 1]).unwrap();
        assert_eq!(refused(env.run(&Fake::default())), "io");
    }

    /// Held for the whole run: the service can't swap `<data>\updates` (or
    /// `<data>`) for a junction once the helper has checked it.
    #[cfg(windows)]
    #[test]
    fn the_data_folders_are_pinned_while_it_runs() {
        struct Swapper {
            fake: Fake,
            updates: PathBuf,
            data: PathBuf,
            renamed: Mutex<Vec<bool>>,
        }
        impl System for Swapper {
            fn check_data(&self, d: &Path) -> Result<(), String> {
                self.fake.check_data(d)
            }
            fn secure_staging(&self, d: &Path) -> Result<(), String> {
                self.fake.secure_staging(d)
            }
            fn authenticode(&self, m: &Path) -> Result<(), String> {
                self.fake.authenticode(m)
            }
            fn stop_service(&self) -> io::Result<()> {
                self.fake.stop_service()
            }
            fn start_service(&self) {
                self.fake.start_service()
            }
            fn scrub_snapshot(
                &self,
                d: &Path,
                n: &str,
                c: &str,
                w: Duration,
            ) -> Result<(), String> {
                self.fake.scrub_snapshot(d, n, c, w)
            }
            fn msiexec(&self, a: &[OsString]) -> io::Result<i32> {
                self.fake.msiexec(a)
            }
            fn healthy(&self) -> bool {
                true
            }
            fn set_start(&self, m: Start) -> io::Result<()> {
                self.fake.set_start(m)
            }
            fn start_type(&self) -> io::Result<Start> {
                self.fake.start_type()
            }
            fn event_log(&self, m: &str) {
                self.fake.event_log(m)
            }
            fn service_processes(&self) -> io::Result<usize> {
                self.fake.service_processes()
            }
            fn boot_time(&self) -> io::Result<u64> {
                self.fake.boot_time()
            }
            fn installer_idle(&self, w: Duration) -> bool {
                self.fake.installer_idle(w)
            }
            fn on_disk(&self, c: &Context) -> Option<String> {
                self.fake.on_disk(c)
            }
            fn run_msiexec(&self, d: &Path, a: &[OsString], c: &str) -> Result<Ran, String> {
                self.fake.run_msiexec(d, a, c)
            }
            fn copied(&self, _: &str) {
                let moved = self.updates.with_file_name("moved");
                let mut r = self.renamed.lock().unwrap();
                r.push(std::fs::rename(&self.updates, &moved).is_ok());
                r.push(std::fs::rename(&self.data, self.data.with_file_name("moved-data")).is_ok());
            }
        }
        let env = Env::new("0.6.0");
        env.offer("0.7.0");
        let sys = Swapper {
            fake: Fake::default(),
            updates: env.ctx.updates(),
            data: env.ctx.data_dir.clone(),
            renamed: Mutex::default(),
        };
        assert_eq!(run(&env.ctx, &sys).unwrap().code(), "installed");
        assert!(sys.renamed.lock().unwrap().iter().all(|r| !r), "pinned");
    }

    /// Everything in `dir`, sorted, with each file's bytes: what a test
    /// compares to show nothing outside the data folder changed.
    fn snapshot_of(dir: &Path) -> Vec<(String, Option<Vec<u8>>)> {
        let mut v: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| {
                let e = e.unwrap();
                let bytes = std::fs::read(e.path()).ok();
                (e.file_name().to_string_lossy().into_owned(), bytes)
            })
            .collect();
        v.sort();
        v
    }

    /// File links to `outside`'s sentinel, made under each of `names` in
    /// `dir` (GitHub's Windows runners are administrators, who may make
    /// one); an existing entry is replaced.
    fn links_under(dir: &Path, names: &[&str], sentinel: &Path) {
        for name in names {
            let at = dir.join(name);
            let _ = std::fs::remove_file(&at);
            #[cfg(windows)]
            let made = std::os::windows::fs::symlink_file(sentinel, &at);
            #[cfg(unix)]
            let made = std::os::unix::fs::symlink(sentinel, &at);
            made.unwrap_or_else(|e| panic!("symlink {}: {e}", at.display()));
        }
    }

    /// Between any two steps, whatever is put in place of the names the
    /// helper writes in `updates\`, nothing outside the data folder
    /// changes, and the answer is a file of its own.
    #[test]
    fn the_answer_is_written_in_updates_only() {
        let outside = tempfile::tempdir().unwrap();
        let sentinel = outside.path().join("sentinel");
        std::fs::write(&sentinel, b"untouched").unwrap();
        let before = snapshot_of(outside.path());
        // Every name the helper writes in `updates\`, and its temporary.
        let names = [msi::RESULT, ".result.json.tmp"];
        for hook in [ENVELOPE, "lodestar-0.7.0.msi"] {
            let env = Env::new("0.6.0");
            env.offer("0.7.0");
            let (updates, s) = (env.ctx.updates(), sentinel.clone());
            let fake = Fake {
                at_hook: Some((
                    hook,
                    Box::new(move || {
                        for e in std::fs::read_dir(&updates).unwrap() {
                            let _ = std::fs::remove_file(e.unwrap().path());
                        }
                        links_under(&updates, &names, &s);
                    }),
                )),
                ..Fake::default()
            };
            let _ = env.run(&fake);
            assert_eq!(snapshot_of(outside.path()), before, "{hook}");
            let result = env.updates(msi::RESULT);
            assert!(
                std::fs::symlink_metadata(&result).unwrap().is_file(),
                "{hook}"
            );
            assert!(std::fs::symlink_metadata(env.updates(".result.json.tmp")).is_err());
            let _ = env.answer();
        }
    }

    /// A folder under the answer's temporary name: the answer isn't
    /// written, and nothing outside the data folder changes.
    #[cfg(windows)]
    #[test]
    fn a_folder_under_a_written_name_stops_only_that_write() {
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("sentinel"), b"untouched").unwrap();
        let before = snapshot_of(outside.path());
        let env = Env::new("0.6.0");
        env.offer("0.7.0");
        let (updates, out) = (env.ctx.updates(), outside.path().to_path_buf());
        let fake = Fake {
            at_hook: Some((
                ENVELOPE,
                Box::new(move || {
                    let made = std::process::Command::new("cmd")
                        .arg("/C")
                        .arg("mklink")
                        .arg("/J")
                        .arg(updates.join(".result.json.tmp"))
                        .arg(&out)
                        .output()
                        .unwrap();
                    assert!(
                        made.status.success(),
                        "mklink /J failed: {}",
                        String::from_utf8_lossy(&made.stderr)
                    );
                }),
            )),
            ..Fake::default()
        };
        let _ = env.run(&fake);
        assert_eq!(snapshot_of(outside.path()), before);
        assert!(!env.updates(msi::RESULT).exists());
    }

    /// The same for the rollback's writes in `<data>` and `<data>\bin`
    /// after it has chosen the snapshot (the store's side files and the
    /// marker): whatever is put in place of those names, nothing outside
    /// the data folder changes, and the restored store is a file of its
    /// own. Step 1's writes use the same primitives, which `layout`'s tests
    /// cover.
    #[test]
    fn rollback_writes_stay_in_the_data_folder() {
        let outside = tempfile::tempdir().unwrap();
        let sentinel = outside.path().join("sentinel");
        std::fs::write(&sentinel, b"untouched").unwrap();
        let before = snapshot_of(outside.path());

        let env = Env::new("0.6.0");
        with_previous(&env, OLD_MSI);
        env.offer("0.7.0");
        let (data, s) = (env.ctx.data_dir.clone(), sentinel.clone());
        let fake = Fake {
            at_hook: Some((
                "chosen",
                Box::new(move || {
                    links_under(
                        &data,
                        &["lodestar.db-wal", "lodestar.db-shm", "lodestar.db-journal"],
                        &s,
                    );
                    links_under(&data.join("bin"), &[rollback::MARKER], &s);
                }),
            )),
            ..failing(&env)
        };
        assert_eq!(env.run(&fake).unwrap().code(), "rolled_back");
        assert_eq!(snapshot_of(outside.path()), before);
        // The held snapshot was renamed over the store, and the marker's
        // name is gone.
        assert_eq!(
            std::fs::read(env.ctx.data_dir.join("lodestar.db")).unwrap(),
            b"old store"
        );
        let marker = env.ctx.data_dir.join("bin").join(rollback::MARKER);
        assert!(std::fs::symlink_metadata(marker).is_err());
        for side in ["lodestar.db-wal", "lodestar.db-shm", "lodestar.db-journal"] {
            assert!(
                std::fs::symlink_metadata(env.ctx.data_dir.join(side)).is_err(),
                "{side}"
            );
        }
    }

    #[test]
    fn a_failed_install_is_skipped_and_the_old_service_started() {
        let env = Env::new("0.6.0");
        env.offer("0.7.0");
        let fake = Fake {
            code: 1603,
            ..Fake::default()
        };
        assert_eq!(
            env.run(&fake).unwrap(),
            Outcome::Failed {
                version: Version::new(0, 7, 0),
                code: 1603,
                why: None
            }
        );
        assert_eq!(fake.calls().last().unwrap(), "start");
        let skipped: Value = serde_json::from_slice(
            &std::fs::read(env.ctx.data_dir.join("bin").join("skipped")).unwrap(),
        )
        .unwrap();
        assert_eq!(skipped, json!([{"version": "0.7.0", "reason": "failed"}]));
        assert!(!env.ctx.staging.current().exists());
    }

    /// The tail of a verbose log whose StartServices failed on 1920, in
    /// Windows Installer's UTF-16.
    fn log_1920() -> Vec<u8> {
        let text = "MSI (s) (A8:B4) [10:15:53:456]: Product: Lodestar -- Error 1920. Service \
                    'Lodestar' (Lodestar) failed to start. Verify that you have sufficient \
                    privileges to start system services.\r\n\
                    MSI (s) (A8:B4) [10:15:54:000]: Product: Lodestar -- Installation failed.\r\n";
        let mut b = vec![0xFF, 0xFE];
        for u in text.encode_utf16() {
            b.extend_from_slice(&u.to_le_bytes());
        }
        b
    }

    fn held(code: i32) -> Fake {
        Fake {
            code,
            log: Some(log_1920()),
            ..Fake::default()
        }
    }

    fn skipped(env: &Env) -> bool {
        env.ctx.data_dir.join("bin").join("skipped").exists()
    }

    /// X-win-upd-1920: an install whose StartServices fails on 1920 (as
    /// when lodestar.exe is held open with no sharing) is `install_blocked`,
    /// not skipped: the same request is tried again at the next run, the
    /// old service started meanwhile. The third in a row is an ordinary
    /// failure, skipped with a plain reason, and the request is done.
    #[test]
    fn a_1920_install_is_retried_then_skipped() {
        let env = Env::new("0.6.0");
        env.offer("0.7.0");
        for attempts in 1..msi::MAX_BLOCKED {
            let fake = held(1603);
            assert_eq!(
                env.run(&fake).unwrap(),
                Outcome::InstallBlocked {
                    version: Version::new(0, 7, 0),
                    code: 1603,
                    attempts
                }
            );
            assert!(fake.calls().contains(&"msiexec".to_string()));
            assert_eq!(fake.calls().last().unwrap(), "start");
            assert!(!skipped(&env), "attempt {attempts}");
            assert!(!env.ctx.staging.dir.join(rollback::JOURNAL).exists());
            assert_eq!(env.answer().outcome, "install_blocked");
        }
        let last = held(1603);
        let out = env.run(&last).unwrap();
        let Outcome::Failed { why: Some(why), .. } = &out else {
            panic!("{out:?}");
        };
        assert!(why.contains("1920") && why.contains("3 times"), "{why}");
        assert!(skipped(&env));
        assert_eq!(env.answer().detail.as_deref(), Some(why.as_str()));
        assert!(!env.ctx.staging.dir.join(BLOCKED).exists());
        // Done with: the same request isn't tried again.
        let after = Fake::default();
        assert_eq!(env.run(&after).unwrap(), Outcome::Nothing);
        assert!(after.calls().is_empty());
    }

    /// The count is per version, not per request: a new request for the
    /// same version can't reset it (a release whose service never starts
    /// is still skipped), a busy Installer leaves it as it is, and another
    /// version starts again at 1.
    #[test]
    fn the_count_is_per_version_across_requests() {
        let env = Env::new("0.6.0");
        // Each offer a later manifest, as the service's checks would fetch.
        let ts = std::cell::Cell::new(NOW - 600);
        let offer = |version: &str| {
            ts.set(ts.get() + 10);
            let envelope = env.envelope(Channel::Stable, ts.get(), version, MSI);
            env.leave(version, Channel::Stable, &envelope, MSI);
        };
        let blocked = |env: &Env| match env.run(&held(1603)).unwrap() {
            Outcome::InstallBlocked { attempts, .. } => attempts,
            other => panic!("{other:?}"),
        };
        offer("0.7.0");
        assert_eq!(blocked(&env), 1);
        offer("0.7.0");
        let busy = Fake {
            code: 1618,
            ..Fake::default()
        };
        assert_eq!(env.run(&busy).unwrap().code(), "installer_busy");
        offer("0.7.0");
        assert_eq!(blocked(&env), 2);
        offer("0.8.0");
        assert_eq!(blocked(&env), 1, "another version");
        offer("0.7.0");
        assert_eq!(blocked(&env), 1, "0.8.0 replaced 0.7.0's count");
        offer("0.7.0");
        assert_eq!(blocked(&env), 2);
        offer("0.7.0");
        assert_eq!(env.run(&held(1603)).unwrap().code(), "install_failed");
        assert!(skipped(&env));
    }

    /// A blocked request is retried once per blocked attempt: one that then
    /// ends any other way (here the service won't stop) isn't tried again
    /// at every boot; and one the user skipped since isn't tried at all.
    #[test]
    fn a_retry_runs_once_and_never_after_a_skip() {
        let env = Env::new("0.6.0");
        env.offer("0.7.0");
        assert_eq!(env.run(&held(1603)).unwrap().code(), "install_blocked");
        let stuck = Fake {
            stop_fails: true,
            ..Fake::default()
        };
        assert_eq!(refused(env.run(&stuck)), "service_running");
        let next = Fake::default();
        assert_eq!(env.run(&next).unwrap(), Outcome::Nothing);
        assert!(next.calls().is_empty(), "{:?}", next.calls());
        // The count stays for the version's next request.
        env.offer("0.7.0");
        assert_eq!(
            env.run(&held(1603)).unwrap(),
            Outcome::InstallBlocked {
                version: Version::new(0, 7, 0),
                code: 1603,
                attempts: 2
            }
        );
        // The user skips it: no retry, and the record goes.
        std::fs::write(
            env.ctx.data_dir.join("bin").join("skipped"),
            br#"[{"version":"0.7.0","reason":"user"}]"#,
        )
        .unwrap();
        let after = Fake::default();
        assert_eq!(env.run(&after).unwrap(), Outcome::Nothing);
        assert!(after.calls().is_empty(), "{:?}", after.calls());
        assert!(!env.ctx.staging.dir.join(BLOCKED).exists());
    }

    /// The retry is the blocked request's own: the same id rewritten for
    /// another version isn't retried.
    #[test]
    fn a_retry_is_for_the_blocked_version_only() {
        let env = Env::new("0.6.0");
        env.offer("0.7.0");
        assert_eq!(env.run(&held(1603)).unwrap().code(), "install_blocked");
        let id = read_blocked(&env.ctx).unwrap().id;
        let req = json!({"format": 1, "id": id, "version": "0.8.0", "channel": "stable"});
        std::fs::write(env.updates(REQUEST), bytes(&req)).unwrap();
        let next = Fake::default();
        assert_eq!(env.run(&next).unwrap(), Outcome::Nothing);
        assert!(next.calls().is_empty(), "{:?}", next.calls());
    }

    /// The rollback's reinstall too: a 1603 with no log of its own after a
    /// blocked one is an ordinary failure, and halts.
    #[test]
    fn an_earlier_reinstalls_log_is_never_read() {
        let mut env = Env::new("0.6.0");
        rollback_to_the_reinstall(&mut env);
        assert_eq!(as_copy(&env, &held(1603)).unwrap(), 1603);
        assert_eq!(env.run(&held(1603)).unwrap().code(), "rollback_pending");
        let silent = Fake {
            code: 1603,
            ..Fake::default()
        };
        assert_eq!(env.run(&silent).unwrap().code(), "rollback_halted");
    }

    /// A 1603 whose run wrote no log of its own never reads the last one's
    /// 1920: the log goes before each run.
    #[test]
    fn an_earlier_runs_log_is_never_read() {
        let env = Env::new("0.6.0");
        env.offer("0.7.0");
        assert_eq!(env.run(&held(1603)).unwrap().code(), "install_blocked");
        let silent = Fake {
            code: 1603,
            ..Fake::default()
        };
        assert_eq!(env.run(&silent).unwrap().code(), "install_failed");
    }

    /// #663 item 2: exit 0 with `from` still the program on disk (Windows
    /// Installer counts `to` installed without having replaced it) is
    /// skipped with a plain reason, never reported installed, so it isn't
    /// offered again at every check. Through the copy too.
    #[test]
    fn an_exit_0_that_left_the_old_program_is_skipped() {
        let env = Env::new("0.6.0");
        env.offer("0.7.0");
        let fake = Fake {
            stays: true,
            start_before: Some(Start::Manual),
            ..Fake::default()
        };
        let out = env.run(&fake).unwrap();
        let Outcome::Failed {
            code: 0,
            why: Some(why),
            ..
        } = &out
        else {
            panic!("{out:?}");
        };
        assert!(
            why.contains("still 0.6.0") && why.contains("skipped"),
            "{why}"
        );
        assert!(skipped(&env));
        assert_eq!(
            &fake.calls()[fake.calls().len() - 3..],
            ["manual", "start", "event"],
            "the start type found goes back"
        );
        assert!(!env.ctx.staging.dir.join(rollback::JOURNAL).exists());
        assert!(!env.ctx.staging.current().exists(), "not kept as installed");
        assert_eq!(env.answer().outcome, "install_failed");
        // Handed off: the run after the copy is still 0.6.0.
        let env = Env::new("0.6.0");
        env.offer("0.7.0");
        let hand = Fake {
            hand_off: true,
            ..Fake::default()
        };
        assert_eq!(env.run(&hand).unwrap(), Outcome::HandedOff);
        let copy = Fake {
            stays: true,
            ..Fake::default()
        };
        assert_eq!(as_copy(&env, &copy).unwrap(), 0);
        let next = Fake::default();
        assert_eq!(env.run(&next).unwrap().code(), "install_failed");
        assert!(skipped(&env));
    }

    /// A 3010 waits for the restart only while the program on disk is
    /// `from`: one that has `to` on disk already is judged now, whatever
    /// version this run happens to be.
    #[test]
    fn a_3010_is_judged_by_the_program_on_disk() {
        let env = Env::new("0.6.0");
        env.offer("0.7.0");
        let fake = Fake {
            code: 3010,
            disk_after: Some("0.7.0".into()),
            ..Fake::default()
        };
        assert_eq!(
            env.run(&fake).unwrap(),
            Outcome::Installed {
                version: Version::new(0, 7, 0),
                restart: false
            }
        );
        assert!(!env.ctx.staging.dir.join(rollback::JOURNAL).exists());
    }

    /// A count of u32::MAX on disk (blocked.json, the journal's `blocked`)
    /// saturates: an ordinary failure, no overflow.
    #[test]
    fn a_saturated_count_is_an_ordinary_failure() {
        let env = Env::new("0.6.0");
        env.offer("0.7.0");
        std::fs::create_dir_all(&env.ctx.staging.dir).unwrap();
        let record = json!({"version": "0.7.0", "id": "", "attempts": u32::MAX});
        std::fs::write(env.ctx.staging.dir.join(BLOCKED), bytes(&record)).unwrap();
        assert_eq!(env.run(&held(1603)).unwrap().code(), "install_failed");
        assert!(skipped(&env));
        let mut env = Env::new("0.6.0");
        rollback_to_the_reinstall(&mut env);
        let mut j = rollback::read(&env.ctx).unwrap().unwrap();
        j.blocked = u32::MAX;
        rollback::write(&env.ctx, &j).unwrap();
        assert_eq!(as_copy(&env, &held(1603)).unwrap(), 1603);
        assert_eq!(env.run(&Fake::default()).unwrap().code(), "rollback_halted");
    }

    /// A blocked install that then installs ends the count, and a 1603
    /// whose log shows no 1920 is skipped at once, as before.
    #[test]
    fn only_a_1920_is_retried_and_an_install_ends_the_count() {
        let env = Env::new("0.6.0");
        env.offer("0.7.0");
        assert_eq!(env.run(&held(1603)).unwrap().code(), "install_blocked");
        assert_eq!(env.run(&Fake::default()).unwrap().code(), "installed");
        assert!(!env.ctx.staging.dir.join(BLOCKED).exists());
        // Another failure code with the same log, or a 1603 with another
        // log: ordinary failures.
        for fake in [
            held(1625),
            Fake {
                code: 1603,
                log: Some(b"MSI (s): Product: Lodestar -- Error 1603.".to_vec()),
                ..Fake::default()
            },
        ] {
            let env = Env::new("0.6.0");
            env.offer("0.7.0");
            assert_eq!(env.run(&fake).unwrap().code(), "install_failed");
            assert!(skipped(&env));
        }
    }

    /// The rollback's reinstall failing on 1920 is retried at the next run
    /// (the service kept disabled and stopped, the marker in place), then
    /// halts on the third in a row; one that installs in between ends the
    /// count.
    #[test]
    fn a_1920_reinstall_is_retried_then_halts() {
        let mut env = Env::new("0.6.0");
        rollback_to_the_reinstall(&mut env);
        assert_eq!(as_copy(&env, &held(1603)).unwrap(), 1603);
        let marker = env.ctx.data_dir.join("bin").join(rollback::MARKER);
        for blocked in 1..msi::MAX_BLOCKED {
            // The first takes the copy's answer; later ones run it here.
            let next = held(1603);
            let out = env.run(&next).unwrap();
            assert!(
                matches!(&out, Outcome::RollbackPending { why } if why.contains("1920")),
                "{out:?}"
            );
            assert!(!started(&next), "{:?}", next.calls());
            assert_eq!(next.calls()[next.calls().len() - 2..], ["disabled", "stop"]);
            assert!(marker.exists());
            let j = rollback::read(&env.ctx).unwrap().unwrap();
            assert_eq!((j.blocked, done(&env)), (blocked, 3));
        }
        let last = held(1603);
        let out = env.run(&last).unwrap();
        assert!(
            matches!(&out, Outcome::RollbackHalted { why, .. } if why.contains("3 times")),
            "{out:?}"
        );
        assert!(!started(&last), "{:?}", last.calls());
        // One that installs after a blocked one finishes the rollback.
        let mut env = Env::new("0.6.0");
        rollback_to_the_reinstall(&mut env);
        assert_eq!(as_copy(&env, &held(1603)).unwrap(), 1603);
        assert_eq!(env.run(&held(1603)).unwrap().code(), "rollback_pending");
        assert_eq!(env.run(&Fake::default()).unwrap().code(), "rolled_back");
    }

    /// The log is read as untrusted input: its last [`msi::LOG_TAIL`] bytes
    /// only, and only inside staging.
    #[test]
    fn only_the_logs_tail_in_staging_is_read() {
        let env = Env::new("0.6.0");
        std::fs::create_dir_all(&env.ctx.staging.dir).unwrap();
        let log = env.ctx.staging.dir.join("msiexec.log");
        let pad = vec![b'x'; msi::LOG_TAIL as usize];
        // At the end of a long UTF-16 log: found (the tail starts mid-file,
        // on an even byte). Before the tail: not read.
        let wide_pad: Vec<u8> = pad.iter().flat_map(|b| [*b, 0]).collect();
        let utf16 = [&[0xFF, 0xFE][..], &wide_pad[..], &log_1920()[2..]].concat();
        std::fs::write(&log, utf16).unwrap();
        assert!(blocked_by_1920(&env.ctx, 1603, &log));
        let utf8 = "Product: Lodestar -- Error 1920. Service 'Lodestar' failed to start.\n";
        std::fs::write(&log, [utf8.as_bytes(), &pad[..]].concat()).unwrap();
        assert!(!blocked_by_1920(&env.ctx, 1603, &log));
        std::fs::write(&log, utf8).unwrap();
        assert!(blocked_by_1920(&env.ctx, 1603, &log));
        assert!(!blocked_by_1920(&env.ctx, 1625, &log), "1603 only");
        // A long UTF-16 log whose tail has no ASCII run at its start (a
        // non-Latin language): the file's own mark decides.
        let cyrillic: Vec<u8> = "Ошибка 1920. Служба 'Lodestar' не запущена. Журнал "
            .repeat(msi::LOG_TAIL as usize / 40)
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        std::fs::write(&log, [&[0xFF, 0xFE][..], &cyrillic[..]].concat()).unwrap();
        assert!(blocked_by_1920(&env.ctx, 1603, &log));
        // Outside staging: never read.
        let outside = env.ctx.data_dir.join("msiexec.log");
        std::fs::write(&outside, utf8).unwrap();
        assert!(!blocked_by_1920(&env.ctx, 1603, &outside));
    }

    /// A rollback that halts because its journal couldn't be saved says so
    /// in its recovery text, not that the reinstall didn't finish (#663's
    /// review, item 3).
    #[test]
    fn a_journal_that_cant_be_saved_is_named_in_the_recovery() {
        let env = Env::new("0.6.0");
        with_previous(&env, OLD_MSI);
        env.offer("0.7.0");
        let journal = env.ctx.staging.dir.join(rollback::JOURNAL);
        let j = journal.clone();
        let fake = Fake {
            // After the restore, before step 3 is saved: a folder where the
            // journal goes, so its rename fails.
            at_hook: Some((
                "sides_removed",
                Box::new(move || {
                    std::fs::remove_file(&j).unwrap();
                    std::fs::create_dir(&j).unwrap();
                }),
            )),
            ..failing(&env)
        };
        let out = env.run(&fake).unwrap();
        let Outcome::RollbackHalted { recovery, .. } = &out else {
            panic!("{out:?}");
        };
        assert!(recovery.contains("journal couldn't be saved"), "{recovery}");
        assert!(
            !recovery.contains("reinstalling the previous version"),
            "{recovery}"
        );
        std::fs::remove_dir(&journal).unwrap();
    }

    /// The drop path takes no lock when there's no marker: a version
    /// installed by hand may be serving, holding `.lock` for good, and the
    /// run mustn't wait on it (#663's review, item 4).
    #[test]
    fn no_marker_means_no_wait_for_the_lock() {
        let mut env = Env::new("0.6.0");
        env.offer("0.7.0");
        env.run(&Fake {
            code: 3010,
            ..Fake::default()
        })
        .unwrap();
        let bin = Bin::existing(&env.ctx.data_dir).unwrap().unwrap();
        let _serving = bin.lock().unwrap().unwrap();
        let busy = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let b = busy.clone();
        let next = Fake {
            on_lock_busy: Some(Box::new(move || {
                b.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            })),
            ..Fake::default()
        };
        env.ctx.running = Some(Version::new(0, 8, 0));
        assert_eq!(env.run(&next).unwrap(), Outcome::Nothing);
        assert_eq!(busy.load(std::sync::atomic::Ordering::Relaxed), 0);
        assert!(!env.ctx.staging.dir.join(rollback::JOURNAL).exists());
    }

    /// `.lock` held by `held` until the first busy pass of `take_lock`, as a
    /// service that just stopped holds it for a moment: what the hooks
    /// that take it and let go of it are made from.
    fn holder(bin: &Path) -> (Hook, Hook) {
        let lock: std::sync::Arc<Mutex<Option<Lock>>> = std::sync::Arc::default();
        let (take, free) = (lock.clone(), lock);
        let bin = bin.to_path_buf();
        (
            Box::new(move || {
                let b = Bin::existing(bin.parent().unwrap()).unwrap().unwrap();
                *take.lock().unwrap() = Some(b.lock().unwrap().expect("free"));
            }),
            Box::new(move || drop(free.lock().unwrap().take())),
        )
    }

    /// A failed install's skip waits for `.lock` (the busy-lock bound):
    /// held when msiexec ends, let go of a moment later, the skip is still
    /// written.
    #[test]
    fn a_failed_install_waits_for_the_lock_to_skip_it() {
        let env = Env::new("0.6.0");
        env.offer("0.7.0");
        let (take, free) = holder(&env.ctx.data_dir.join("bin"));
        let fake = Fake {
            code: 1603,
            at_msiexec: Some(take),
            on_lock_busy: Some(free),
            ..Fake::default()
        };
        assert_eq!(env.run(&fake).unwrap().code(), "install_failed");
        let skipped: Value = serde_json::from_slice(
            &std::fs::read(env.ctx.data_dir.join("bin").join("skipped")).unwrap(),
        )
        .unwrap();
        assert_eq!(skipped, json!([{"version": "0.7.0", "reason": "failed"}]));
    }

    /// Step 5's marker removal waits for `.lock` too: held from the
    /// reinstall on, let go of a moment later, the rollback still finishes.
    #[test]
    fn a_rollback_waits_for_the_lock_to_remove_the_marker() {
        let mut env = Env::new("0.6.0");
        rollback_to_the_reinstall(&mut env);
        let (take, free) = holder(&env.ctx.data_dir.join("bin"));
        let copy = Fake {
            at_msiexec: Some(take),
            ..Fake::default()
        };
        assert_eq!(as_copy(&env, &copy).unwrap(), 0);
        let next = Fake {
            on_lock_busy: Some(free),
            ..Fake::default()
        };
        assert_eq!(env.run(&next).unwrap().code(), "rolled_back");
        assert!(!env.ctx.data_dir.join("bin").join(rollback::MARKER).exists());
    }

    /// LOW-B on the install: a 3010 whose restarts leave `from` on disk
    /// (the replacement cancelled or failed) is an install that didn't
    /// happen once [`rollback::MAX_RESTARTS`] boots have seen it: the
    /// journal goes, the service runs, and later updates aren't held.
    #[test]
    fn an_install_restart_that_never_takes_effect_ends() {
        let env = Env::new("0.6.0");
        env.offer("0.7.0");
        let at = |t: u64| Fake {
            boot: t,
            ..Fake::default()
        };
        let first = Fake {
            code: 3010,
            boot: 1_000,
            ..Fake::default()
        };
        assert_eq!(env.run(&first).unwrap().code(), "installed");
        // The boot the 3010 came in is the one the restarts count from.
        let j = rollback::read(&env.ctx).unwrap().unwrap();
        assert_eq!((j.restart_boot, j.restarts), (Some(1_000), 0));
        let journal = env.ctx.staging.dir.join(rollback::JOURNAL);
        for t in [1_000 + BOOT, 5_000, 5_000] {
            let run = at(t);
            assert_eq!(env.run(&run).unwrap().code(), "installed", "boot {t}");
            assert!(run.calls().is_empty() && journal.exists());
        }
        let j = rollback::read(&env.ctx).unwrap().unwrap();
        assert_eq!((j.restart_boot, j.restarts), (Some(5_000), 1));
        let last = at(9_000);
        assert_eq!(
            env.run(&last).unwrap(),
            Outcome::InstallInterrupted {
                version: "0.7.0".into()
            }
        );
        assert!(!journal.exists());
        assert_eq!(last.calls(), ["auto", "start", "event"]);
        assert!(!env.ctx.data_dir.join("bin").join("skipped").exists());
    }

    /// After exit 3010 probation waits for the restart: the journal
    /// stays, a run before the restart (the old program still on disk)
    /// judges nothing, and the first run after it (the new one) does.
    #[test]
    fn a_restart_defers_probation_until_after_it() {
        let mut env = Env::new("0.6.0");
        env.offer("0.7.0");
        let out = env
            .run(&Fake {
                code: 3010,
                ..Fake::default()
            })
            .unwrap();
        assert_eq!(
            out,
            Outcome::Installed {
                version: Version::new(0, 7, 0),
                restart: true
            }
        );
        let journal = env.ctx.staging.dir.join(rollback::JOURNAL);
        assert!(journal.exists());
        // Before the restart: nothing judged, nothing started.
        let early = Fake {
            unhealthy: true,
            ..Fake::default()
        };
        assert_eq!(env.run(&early).unwrap().code(), "installed");
        assert!(early.calls().is_empty());
        assert!(journal.exists());
        // A planted answer is display only: it decides nothing.
        std::fs::write(
            env.updates(msi::RESULT),
            br#"{"format":1,"id":"0000000000000000","version":"0.7.0","outcome":"rollback_halted","at":0}"#,
        )
        .unwrap();
        // After the restart the program on disk is 0.7.0.
        env.ctx.running = Some(Version::new(0, 7, 0));
        let boot = Fake::default();
        assert_eq!(
            env.run(&boot).unwrap(),
            Outcome::Installed {
                version: Version::new(0, 7, 0),
                restart: false
            }
        );
        assert!(!journal.exists());
        assert!(
            boot.ran.lock().unwrap().is_none(),
            "nothing installed again"
        );
    }

    /// The MSI the helper installed before 0.7.0 (0.6.0), kept in
    /// `current\` as an earlier run leaves it, and a store.
    fn with_previous(env: &Env, msi: &[u8]) {
        let current = env.ctx.staging.current();
        std::fs::create_dir_all(&current).unwrap();
        std::fs::write(current.join("lodestar-0.6.0.msi"), msi).unwrap();
        let pins = Pins {
            version: "0.6.0".into(),
            channel: Channel::Stable,
            sha256: Sha256::of(msi).to_hex(),
            size: msi.len() as u64,
        };
        std::fs::write(current.join(PINS), serde_json::to_vec(&pins).unwrap()).unwrap();
        std::fs::write(env.ctx.data_dir.join("lodestar.db"), b"old store").unwrap();
    }

    const OLD_MSI: &[u8] = b"the 0.6.0 msi";
    /// Within [`rollback::BOOT_SLACK`] of a boot: the same boot.
    const BOOT: u64 = rollback::BOOT_SLACK;

    /// Every call of a whole rollback after a failed probation, in order.
    const ROLLBACK: [&str; 22] = [
        "copied manifest.json",
        "copied lodestar-0.7.0.msi",
        "stop",
        "msiexec",
        // Step 1: disabled, stopped, marker and skip.
        "disabled",
        "stop",
        // Step 2: the service stopped, started to scrub the snapshot, then
        // disabled and stopped again; the snapshot chosen.
        "disabled",
        "stop",
        "manual",
        "scrub",
        "disabled",
        "stop",
        "copied chosen",
        // Step 3: stopped again, the store restored.
        "disabled",
        "stop",
        "copied sides_removed",
        // Step 4: stopped again, the previous MSI.
        "disabled",
        "stop",
        "msiexec",
        // Step 5.
        "auto",
        "start",
        "copied rotated",
    ];

    fn failing(env: &Env) -> Fake {
        Fake {
            unhealthy: true,
            migrate: Some(env.ctx.data_dir.clone()),
            ..Fake::default()
        }
    }

    /// Probation fails: the store is restored before the previous MSI is
    /// reinstalled, with the service disabled meanwhile and the marker
    /// keeping every store opener out while the store is restored.
    #[test]
    fn a_failed_probation_restores_the_store_then_the_previous_msi() {
        let env = Env::new("0.6.0");
        with_previous(&env, OLD_MSI);
        env.offer("0.7.0");
        let marker = env.ctx.data_dir.join("bin").join(rollback::MARKER);
        let seen_marker = std::sync::Arc::new(Mutex::new(None));
        let (m, seen) = (marker.clone(), seen_marker.clone());
        let fake = Fake {
            at_hook: Some((
                "chosen",
                Box::new(move || *seen.lock().unwrap() = Some(m.exists())),
            )),
            watch_marker: Some(marker.clone()),
            ..failing(&env)
        };
        assert_eq!(
            env.run(&fake).unwrap(),
            Outcome::RolledBack {
                failed: "0.7.0".into(),
                to: "0.6.0".into(),
                healthy: true
            }
        );
        assert_eq!(fake.calls(), ROLLBACK);
        assert_eq!(
            *seen_marker.lock().unwrap(),
            Some(true),
            "marker during the restore"
        );
        assert!(!marker.exists(), "and gone after it");
        // Gone before the service starts again, not after.
        assert_eq!(*fake.marker_at_start.lock().unwrap(), [false]);
        // The store was the old one again before the old MSI ran.
        let seen = fake.store_seen.lock().unwrap().clone();
        assert_eq!(
            seen,
            [Some(b"old store".to_vec()), Some(b"old store".to_vec())]
        );
        assert_eq!(fake.ran.lock().unwrap().clone().unwrap().1, OLD_MSI);
        let args = fake.ran.lock().unwrap().clone().unwrap().0;
        assert!(args[5].to_string_lossy().ends_with("msiexec-rollback.log"));
        let data = &env.ctx.data_dir;
        assert_eq!(
            std::fs::read(data.join("lodestar.db")).unwrap(),
            b"old store"
        );
        assert!(!data.join("lodestar.pre-v5.db").exists());
        // The failed version is skipped; 0.6.0's MSI is current again.
        let skipped: Value =
            serde_json::from_slice(&std::fs::read(data.join("bin").join("skipped")).unwrap())
                .unwrap();
        assert_eq!(skipped, json!([{"version": "0.7.0", "reason": "failed"}]));
        let s = &env.ctx.staging;
        assert!(s.current().join("lodestar-0.6.0.msi").exists());
        assert!(!s.previous().exists());
        assert!(!s.dir.join(rollback::JOURNAL).exists());
        assert_eq!(env.answer().outcome, "rolled_back");
    }

    /// The MSI starts the service itself (StartServices), so the old
    /// service is already running, idle on the marker, when step 5 starts
    /// it, and that start changes nothing: after a rollback whose
    /// reinstall ends 0, it runs and is healthy only because the idle
    /// process goes on once the marker goes (R4-1: one that ended instead
    /// left the service stopped).
    #[test]
    fn a_rollback_leaves_the_service_running_when_the_msi_started_it() {
        let env = Env::new("0.6.0");
        with_previous(&env, OLD_MSI);
        env.offer("0.7.0");
        let fake = Fake {
            msi_starts: true,
            watch_marker: Some(env.ctx.data_dir.join("bin").join(rollback::MARKER)),
            ..failing(&env)
        };
        assert_eq!(
            env.run(&fake).unwrap(),
            Outcome::RolledBack {
                failed: "0.7.0".into(),
                to: "0.6.0".into(),
                healthy: true
            }
        );
        assert!(*fake.running.lock().unwrap(), "{:?}", fake.calls());
    }

    /// A crash at any call of the rollback, a step's hooks included
    /// (after the snapshot is chosen, inside the restore, after the last
    /// rotation), is finished by the next run.
    #[test]
    fn an_interrupted_rollback_is_finished_by_the_next_run() {
        for (crash, call) in ROLLBACK.iter().enumerate().skip(4) {
            let mut env = Env::new("0.6.0");
            with_previous(&env, OLD_MSI);
            env.offer("0.7.0");
            let data = env.ctx.data_dir.clone();
            let crashed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                env.run(&Fake {
                    crash_at: Some(crash),
                    ..failing(&env)
                })
            }));
            assert!(crashed.is_err(), "crash {crash}");
            assert!(
                env.ctx.staging.dir.join(rollback::JOURNAL).exists(),
                "crash {crash}"
            );
            // The boot run, with 0.7.0 on disk: the journal first, the
            // request never again. The journal says "rolling back" before
            // the first change, so no crash re-judges probation.
            env.ctx.running = Some(Version::new(0, 7, 0));
            let boot = Fake {
                unhealthy: false,
                ..Fake::default()
            };
            let out = env.run(&boot).unwrap();
            assert_eq!(
                out,
                Outcome::RolledBack {
                    failed: "0.7.0".into(),
                    to: "0.6.0".into(),
                    healthy: true
                },
                "crash {crash} ({call})"
            );
            assert_eq!(
                std::fs::read(data.join("lodestar.db")).unwrap(),
                b"old store"
            );
            assert!(
                !data.join("bin").join(rollback::MARKER).exists(),
                "crash {crash}"
            );
            assert!(!env.ctx.staging.dir.join(rollback::JOURNAL).exists());
            assert!(
                env.ctx
                    .staging
                    .current()
                    .join("lodestar-0.6.0.msi")
                    .exists()
            );
            // The old MSI runs again only if its step wasn't recorded done
            // (call 18 is that msiexec); never twice after it.
            let reran = boot.ran.lock().unwrap().clone().map(|r| r.1);
            if crash <= 18 {
                assert_eq!(reran.as_deref(), Some(OLD_MSI), "crash {crash}");
            } else {
                assert_eq!(reran, None, "crash {crash}");
            }
            assert_eq!(env.run(&Fake::default()).unwrap(), Outcome::Nothing);
        }
    }

    /// A crash during the install: the next run tells from the program on
    /// disk whether it happened.
    #[test]
    fn a_crash_during_the_install_is_judged_by_the_next_run() {
        for installed in [false, true] {
            let mut env = Env::new("0.6.0");
            with_previous(&env, OLD_MSI);
            env.offer("0.7.0");
            // Call 3 is the install's msiexec.
            let crashed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                env.run(&Fake {
                    crash_at: Some(3),
                    ..Fake::default()
                })
            }));
            assert!(crashed.is_err());
            if installed {
                env.ctx.running = Some(Version::new(0, 7, 0));
                let next = Fake::default();
                assert_eq!(env.run(&next).unwrap().code(), "installed");
                assert_eq!(next.calls()[..2], ["auto", "start"]);
            } else {
                let next = Fake::default();
                assert_eq!(
                    env.run(&next).unwrap(),
                    Outcome::InstallInterrupted {
                        version: "0.7.0".into()
                    }
                );
                assert_eq!(next.calls(), ["auto", "start"]);
            }
            assert!(!env.ctx.staging.dir.join(rollback::JOURNAL).exists());
        }
    }

    /// Someone installed another version by hand: the journal is over.
    #[test]
    fn a_manual_install_drops_the_journal() {
        let mut env = Env::new("0.6.0");
        env.offer("0.7.0");
        env.run(&Fake {
            code: 3010,
            ..Fake::default()
        })
        .unwrap();
        // A rollback's marker, as one that stopped before step 5 leaves it:
        // the hand-installed version idles on it until it goes (R5-2).
        let marker = env.ctx.data_dir.join("bin").join(rollback::MARKER);
        std::fs::write(&marker, b"{}").unwrap();
        // And a copy's parent lock left behind: swept with the journal.
        let parent = parent_lock(
            &env.ctx.staging.dir,
            "run-0123456789abcdef0123456789abcdef.exe",
        );
        std::fs::write(&parent, b"").unwrap();
        env.ctx.running = Some(Version::new(0, 8, 0));
        let next = Fake::default();
        assert_eq!(env.run(&next).unwrap(), Outcome::Nothing);
        assert!(!env.ctx.staging.dir.join(rollback::JOURNAL).exists());
        assert!(!marker.exists(), "the marker goes with the journal");
        assert!(!parent.exists(), "and the parent lock");
        assert!(next.calls().is_empty());
    }

    /// A previous MSI that doesn't match its pins, wrong pins, none, or
    /// only one planted in the data folder: halted before anything is
    /// changed (the service left as it is), reported, and the journal
    /// dropped so later updates still run.
    #[test]
    fn a_missing_or_tampered_previous_msi_halts_before_anything_changes() {
        for tamper in ["bytes", "pins", "missing", "planted"] {
            let env = Env::new("0.6.0");
            if tamper == "planted" {
                // No kept MSI; one in the data folder is never used.
                std::fs::write(env.ctx.data_dir.join("lodestar.db"), b"old store").unwrap();
                std::fs::write(env.updates("lodestar-0.6.0.msi"), OLD_MSI).unwrap();
            } else {
                with_previous(&env, OLD_MSI);
            }
            let prev = env.ctx.staging.current();
            match tamper {
                "bytes" => std::fs::write(prev.join("lodestar-0.6.0.msi"), b"evil").unwrap(),
                "pins" => std::fs::write(
                    prev.join(PINS),
                    br#"{"version":"0.6.0","channel":"stable","sha256":"00","size":1}"#,
                )
                .unwrap(),
                "missing" => std::fs::remove_dir_all(&prev).unwrap(),
                _ => {}
            }
            env.offer("0.7.0");
            let fake = failing(&env);
            let out = env.run(&fake).unwrap();
            assert_eq!(out.code(), "rollback_halted", "{tamper}");
            let calls = fake.calls();
            assert_eq!(
                &calls[calls.len() - 2..],
                ["msiexec", "event"],
                "{tamper}: {calls:?}"
            );
            assert!(
                fake.events.lock().unwrap()[0].contains("Nothing was changed"),
                "{tamper}"
            );
            assert_eq!(
                calls.iter().filter(|c| *c == "msiexec").count(),
                1,
                "{tamper}"
            );
            assert_eq!(
                std::fs::read(env.ctx.data_dir.join("lodestar.db")).unwrap(),
                b"migrated store",
                "{tamper}"
            );
            // Nothing to resume: the journal is gone, later updates run.
            assert!(
                !env.ctx.staging.dir.join(rollback::JOURNAL).exists(),
                "{tamper}"
            );
            let again = Fake::default();
            assert_eq!(env.run(&again).unwrap(), Outcome::Nothing);
            assert!(again.calls().is_empty());
        }
    }

    /// A halt once the service was stopped leaves it stopped and disabled:
    /// neither version starts (§12.2).
    #[test]
    fn a_halt_after_the_stop_starts_neither_version() {
        // The kept MSI tampered once the store is being restored.
        let env = Env::new("0.6.0");
        with_previous(&env, OLD_MSI);
        env.offer("0.7.0");
        let kept = env.ctx.staging.previous().join("lodestar-0.6.0.msi");
        let fake = Fake {
            at_hook: Some((
                "sides_removed",
                Box::new(move || std::fs::write(&kept, b"evil").unwrap()),
            )),
            ..failing(&env)
        };
        assert_eq!(env.run(&fake).unwrap().code(), "rollback_halted");
        let calls = fake.calls();
        // The halt logs, then makes sure nothing runs: disabled, stopped.
        assert_eq!(
            &calls[calls.len() - 3..],
            ["event", "disabled", "stop"],
            "{calls:?}"
        );
        assert!(!calls[4..].contains(&"start".to_string()), "{calls:?}");
        assert!(!calls[4..].contains(&"auto".to_string()), "{calls:?}");
        // Manual only for the scrub's own start, then disabled again.
        for (i, c) in calls.iter().enumerate().skip(4) {
            if c == "manual" {
                assert_eq!(calls[i + 1..i + 3], ["scrub", "disabled"], "{calls:?}");
            }
        }
        // How to recover, in the Event Log and in result.json. The Event
        // Log's has the same steps with the folders by role and no reason
        // text; result.json's has the full paths (X-event-log-followups).
        let event = fake.events.lock().unwrap()[0].clone();
        let detail = env.answer().detail.unwrap();
        for needle in [
            "step 3 of 5",
            "sc config Lodestar start= delayed-auto",
            "journal.json",
            "Neither file starts anything",
        ] {
            assert!(event.contains(needle), "{needle}: {event}");
            assert!(detail.contains(needle), "{needle}: {detail}");
        }
        let data = env.ctx.data_dir.display().to_string();
        assert!(detail.contains(&data), "{detail}");
        assert!(!event.contains(&data), "{event}");
        assert!(event.contains("in Lodestar's data folder"), "{event}");
        // The store was restored; the marker stays until step 5.
        let data = &env.ctx.data_dir;
        assert_eq!(
            std::fs::read(data.join("lodestar.db")).unwrap(),
            b"old store"
        );
        assert!(data.join("bin").join(rollback::MARKER).exists());
        assert!(
            event.contains("stays until the rollback finishes"),
            "{event}"
        );
    }

    /// A completed rollback puts back the start type the service had
    /// before it, not delayed automatic by default (runner, 2026-11-09).
    #[test]
    fn a_rollback_restores_the_start_type_it_found() {
        for (before, note) in [
            (Start::Manual, "manual"),
            (Start::Immediate, "immediate"),
            (Start::Auto, "auto"),
        ] {
            let env = Env::new("0.6.0");
            with_previous(&env, OLD_MSI);
            env.offer("0.7.0");
            let fake = Fake {
                start_before: Some(before),
                ..failing(&env)
            };
            assert_eq!(env.run(&fake).unwrap().code(), "rolled_back");
            let calls = fake.calls();
            assert_eq!(calls[calls.len() - 3], note, "{calls:?}");
            assert_eq!(calls.iter().filter(|c| *c == "disabled").count(), 5);
        }
    }

    /// A healthy install puts back the start type found before it (the
    /// MSI resets it to delayed automatic); none recorded leaves the MSI's.
    #[test]
    fn a_healthy_install_restores_the_start_type_it_found() {
        for (before, expect) in [
            (Some(Start::Manual), Some("manual")),
            (Some(Start::Immediate), Some("immediate")),
            (Some(Start::Auto), None),
            (Some(Start::Disabled), None),
        ] {
            let env = Env::new("0.6.0");
            env.offer("0.7.0");
            let fake = Fake {
                start_before: before,
                ..Fake::default()
            };
            assert_eq!(env.run(&fake).unwrap().code(), "installed");
            let set: Vec<String> = fake
                .calls()
                .into_iter()
                .filter(|c| ["manual", "immediate", "auto", "disabled"].contains(&c.as_str()))
                .collect();
            assert_eq!(set, expect.into_iter().collect::<Vec<_>>(), "{before:?}");
        }
    }

    /// A snapshot changed after it was chosen halts before the restore:
    /// the store stays, the service stopped, the marker in place.
    #[test]
    fn a_snapshot_changed_since_it_was_chosen_halts() {
        let env = Env::new("0.6.0");
        with_previous(&env, OLD_MSI);
        env.offer("0.7.0");
        let snap = env.ctx.data_dir.join("lodestar.pre-v5.db");
        let fake = Fake {
            at_hook: Some((
                "chosen",
                Box::new(move || std::fs::write(&snap, b"other").unwrap()),
            )),
            ..failing(&env)
        };
        let out = env.run(&fake).unwrap();
        assert!(
            matches!(&out, Outcome::RollbackHalted { why, .. } if why.contains("changed")),
            "{out:?}"
        );
        let data = &env.ctx.data_dir;
        assert_eq!(
            std::fs::read(data.join("lodestar.db")).unwrap(),
            b"migrated store"
        );
        assert!(data.join("bin").join(rollback::MARKER).exists());
        let calls = fake.calls();
        assert_eq!(&calls[calls.len() - 3..], ["event", "disabled", "stop"]);
        let event = fake.events.lock().unwrap()[0].clone();
        assert!(
            event.contains("half restored") && event.contains("rollback.json"),
            "{event}"
        );
    }

    /// A snapshot with its own journal beside it was mid-write: never
    /// restored (SYSTEM doesn't open SQLite to settle it).
    #[test]
    fn a_snapshot_mid_write_isnt_restored() {
        let env = Env::new("0.6.0");
        with_previous(&env, OLD_MSI);
        env.offer("0.7.0");
        let side = env.ctx.data_dir.join("lodestar.pre-v5.db-journal");
        let fake = Fake {
            at_hook: Some((
                "chosen",
                Box::new(move || std::fs::write(&side, b"hot").unwrap()),
            )),
            ..failing(&env)
        };
        let out = env.run(&fake).unwrap();
        assert!(
            matches!(&out, Outcome::RollbackHalted { why, .. } if why.contains("beside it")),
            "{out:?}"
        );
        assert_eq!(
            std::fs::read(env.ctx.data_dir.join("lodestar.db")).unwrap(),
            b"migrated store"
        );
    }

    /// A snapshot that was there before the install is never restored.
    #[test]
    fn only_the_failed_versions_snapshot_is_restored() {
        let env = Env::new("0.6.0");
        with_previous(&env, OLD_MSI);
        let older = env.ctx.data_dir.join("lodestar.pre-v3.db");
        std::fs::write(&older, b"months old").unwrap();
        env.offer("0.7.0");
        assert_eq!(env.run(&failing(&env)).unwrap().code(), "rolled_back");
        assert_eq!(
            std::fs::read(env.ctx.data_dir.join("lodestar.db")).unwrap(),
            b"old store"
        );
        assert_eq!(std::fs::read(&older).unwrap(), b"months old");
    }

    /// A journal naming a snapshot that isn't one beside the store halts.
    #[test]
    fn a_snapshot_name_that_isnt_beside_the_store_halts() {
        let env = Env::new("0.6.0");
        with_previous(&env, OLD_MSI);
        std::fs::create_dir_all(&env.ctx.staging.dir).unwrap();
        for name in ["../lodestar.pre-v5.db", "other.pre-v5.db", "lodestar.db"] {
            let j = rollback::Journal {
                format: 1,
                id: "0123456789abcdef".into(),
                from: "0.6.0".into(),
                to: "0.7.0".into(),
                snapshots_before: vec![],
                restart: false,
                start_before: None,
                msi: None,
                answer: None,
                copies: 0,
                reinstall_restart: false,
                restart_boot: None,
                restarts: 0,
                blocked: 0,
                touched: true,
                state: rollback::State::RollingBack {
                    snapshot: Some(rollback::SnapshotRef {
                        name: name.into(),
                        sha256: "00".into(),
                    }),
                    done: 2,
                },
            };
            rollback::write(&env.ctx, &j).unwrap();
            let out = env.run(&Fake::default()).unwrap();
            assert!(
                matches!(&out, Outcome::RollbackHalted { why, .. } if why.contains("beside the store")),
                "{name}: {out:?}"
            );
        }
    }

    fn signers(path: &Path) -> Option<Value> {
        Some(serde_json::from_slice(&std::fs::read(path).ok()?).unwrap())
    }

    /// An install leaves who signed its list, in staging and in the copy
    /// the service reads; the next one keeps the entry of the version it
    /// replaces. A damaged record is replaced. The copy holds a version, a
    /// file hash and a key id for each, and nothing else.
    #[test]
    fn an_install_records_who_signed_it() {
        use super::super::signer::SIGNERS;
        let mut env = Env::new("0.6.0");
        std::fs::create_dir_all(&env.ctx.staging.dir).unwrap();
        std::fs::write(env.ctx.staging.dir.join(SIGNERS), b"{ damaged").unwrap();
        env.offer("0.7.0");
        let out = env.run(&Fake::default()).unwrap();
        assert!(matches!(out, Outcome::Installed { .. }), "{out:?}");
        let key = env.trust.release.public().id();
        let entry = |version: &str, msi: &[u8]| json!({"version": version, "sha256": Sha256::of(msi).to_hex(), "key": key});
        let want = json!({"format": 1, "entries": [entry("0.7.0", MSI)]});
        assert_eq!(
            signers(&env.ctx.staging.dir.join(SIGNERS)),
            Some(want.clone())
        );
        assert_eq!(signers(&env.updates(SIGNERS)), Some(want.clone()));
        env.ctx.running = Some(Version::new(0, 7, 0));
        let next = env.envelope(Channel::Stable, NOW - 30, "0.8.0", b"the 0.8.0 msi");
        env.leave("0.8.0", Channel::Stable, &next, b"the 0.8.0 msi");
        let hand = Fake {
            hand_off: true,
            ..Fake::default()
        };
        assert_eq!(env.run(&hand).unwrap(), Outcome::HandedOff);
        assert_eq!(signers(&env.updates(SIGNERS)), Some(want));
        assert_eq!(as_copy(&env, &Fake::default()).unwrap(), 0);
        env.ctx.running = Some(Version::new(0, 8, 0));
        env.run(&Fake::default()).unwrap();
        assert_eq!(
            signers(&env.updates(SIGNERS)),
            Some(json!({"format": 1, "entries": [
                entry("0.8.0", b"the 0.8.0 msi"),
                entry("0.7.0", MSI),
            ]}))
        );
    }

    /// The run that judges an install records its signer though this build
    /// already knows the key was rotated out, whichever version began the
    /// install; the install ends as it would.
    #[test]
    fn a_signer_already_rotated_out_is_recorded() {
        use super::super::signer::SIGNERS;
        use lodestar_update::Role;
        use lodestar_update::testing::{TestKey, statement};
        let mut env = Env::new("0.6.0");
        env.offer("0.7.0");
        let hand = Fake {
            hand_off: true,
            ..Fake::default()
        };
        assert_eq!(env.run(&hand).unwrap(), Outcome::HandedOff);
        assert_eq!(as_copy(&env, &Fake::default()).unwrap(), 0);
        env.ctx.running = Some(Version::new(0, 7, 0));
        let k5 = TestKey::new(5).public();
        let rot = statement(&env.trust.recovery, 1, Role::Release, &k5, 1);
        env.ctx.embedded = env.trust.embedded(vec![rot]);
        let out = env.run(&Fake::default()).unwrap();
        assert!(matches!(out, Outcome::Installed { .. }), "{out:?}");
        let copy = signers(&env.updates(SIGNERS)).unwrap();
        assert_eq!(
            copy["entries"][0]["key"],
            json!(env.trust.release.public().id())
        );
    }

    /// The record never changes how an install ends, whatever the list in
    /// staging.
    #[test]
    fn an_unrecorded_signer_leaves_the_install_as_it_is() {
        use super::super::signer::SIGNERS;
        for other_list in [false, true] {
            let mut env = Env::new("0.6.0");
            env.offer("0.7.0");
            let hand = Fake {
                hand_off: true,
                ..Fake::default()
            };
            assert_eq!(env.run(&hand).unwrap(), Outcome::HandedOff);
            assert_eq!(as_copy(&env, &Fake::default()).unwrap(), 0);
            let list = env.ctx.staging.incoming().join(ENVELOPE);
            std::fs::remove_file(&list).unwrap();
            if other_list {
                let other = env.envelope(Channel::Stable, NOW - 30, "0.7.0", b"another msi");
                std::fs::write(&list, other).unwrap();
            }
            env.ctx.running = Some(Version::new(0, 7, 0));
            let out = env.run(&Fake::default()).unwrap();
            assert!(matches!(out, Outcome::Installed { .. }), "{out:?}");
            assert_eq!(signers(&env.updates(SIGNERS)), None);
        }
    }

    /// An install whose copy left no answer, and one whose MSI couldn't be
    /// kept, are recorded by the run that picks them up; an older entry for
    /// the same file gives way to this install's list. Rolled back, the
    /// version put back still has its entry.
    #[test]
    fn an_install_picked_up_later_is_recorded() {
        use super::super::signer::SIGNERS;
        for (answered, healthy, code) in [
            (false, true, 0),
            (true, true, 0),
            (true, true, 3010),
            (false, false, 0),
        ] {
            let mut env = Env::new("0.6.0");
            env.offer("0.7.0");
            env.run(&Fake::default()).unwrap();
            env.ctx.running = Some(Version::new(0, 7, 0));
            let msi = b"the 0.8.0 msi";
            let next = env.envelope(Channel::Stable, NOW - 30, "0.8.0", msi);
            env.leave("0.8.0", Channel::Stable, &next, msi);
            let hand = Fake {
                hand_off: true,
                ..Fake::default()
            };
            assert_eq!(env.run(&hand).unwrap(), Outcome::HandedOff);
            let staging = env.ctx.staging.dir.join(SIGNERS);
            let mut old = signers(&staging).unwrap();
            let mut entry = old["entries"][0].clone();
            entry["version"] = json!("0.8.0");
            entry["sha256"] = json!(Sha256::of(msi).to_hex());
            entry["key"] = json!("0123456789ABCDEF");
            old["entries"].as_array_mut().unwrap().push(entry);
            std::fs::write(&staging, old.to_string()).unwrap();
            if answered {
                let copy = Fake {
                    code,
                    ..Fake::default()
                };
                assert_eq!(as_copy(&env, &copy).unwrap(), code);
                // Gone before it can be kept.
                std::fs::remove_file(env.ctx.staging.incoming().join("lodestar-0.8.0.msi"))
                    .unwrap();
            }
            if code == 3010 {
                // The old version still runs, until Windows restarts.
                env.run(&Fake::default()).unwrap();
                let copy = signers(&env.updates(SIGNERS)).unwrap();
                assert_eq!(copy["entries"][1]["version"], "0.7.0", "{copy}");
            }
            env.ctx.running = Some(Version::new(0, 8, 0));
            let out = env.run(&Fake {
                unhealthy: !healthy,
                ..Fake::default()
            });
            assert_eq!(matches!(out, Ok(Outcome::Installed { .. })), healthy);
            let copy = signers(&env.updates(SIGNERS)).unwrap();
            let key = |version: &str| {
                let entries = copy["entries"].as_array().unwrap();
                let e = entries.iter().find(|e| e["version"] == version);
                e.map(|e| e["key"].clone())
            };
            let release = Some(json!(env.trust.release.public().id()));
            assert_eq!(key("0.8.0"), release, "{copy}");
            assert_eq!(key("0.7.0"), release, "{copy}");
        }
    }

    /// An MSI fetched to keep the running version is recorded from the list
    /// that names it.
    #[test]
    fn a_kept_running_msi_has_an_entry() {
        let env = hand_installed();
        offer_with_running(&env, Some(OLD_MSI));
        env.run(&Fake::default()).unwrap();
        let copy = signers(&env.updates(super::super::signer::SIGNERS)).unwrap();
        assert_eq!(copy["entries"][0]["version"], "0.7.0", "{copy}");
        assert_eq!(copy["entries"][1]["version"], "0.6.0", "{copy}");
    }

    /// `pins.json` keeps the shape earlier helpers read, which refuse a
    /// field they don't know: a rollback to one still finds its MSI.
    #[test]
    fn the_pins_keep_the_shape_earlier_helpers_read() {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        #[allow(dead_code)]
        struct Earlier {
            version: String,
            channel: Channel,
            sha256: String,
            size: u64,
        }
        let env = Env::new("0.6.0");
        env.offer("0.7.0");
        env.run(&Fake::default()).unwrap();
        let pins = std::fs::read(env.ctx.staging.current().join(PINS)).unwrap();
        let pins: Earlier = serde_json::from_slice(&pins).unwrap();
        assert_eq!(pins.version, "0.7.0");
    }

    /// The install handed to the helper's copy: the run ends, the copy
    /// runs that msiexec only, and the next run finishes from its answer.
    #[test]
    fn a_handed_off_install_is_finished_by_the_next_run() {
        let mut env = Env::new("0.6.0");
        env.offer("0.7.0");
        let fake = Fake {
            hand_off: true,
            ..Fake::default()
        };
        assert_eq!(env.run(&fake).unwrap(), Outcome::HandedOff);
        assert!(fake.ran.lock().unwrap().is_none(), "never from here");
        // While the copy runs, a run touches nothing.
        let lock = rollback::msi_lock(&env.ctx, true).unwrap().unwrap();
        let early = Fake::default();
        assert_eq!(env.run(&early).unwrap(), Outcome::HandedOff);
        assert!(early.calls().is_empty());
        drop(lock);
        // The copy.
        let copy = Fake::default();
        assert_eq!(as_copy(&env, &copy).unwrap(), 0);
        let (args, bytes) = copy.ran.lock().unwrap().clone().unwrap();
        assert_eq!(bytes, MSI);
        let staged = env.ctx.staging.incoming().join("lodestar-0.7.0.msi");
        assert_eq!(args, msi::msiexec_args(&staged, &env.ctx.staging.log()));
        // The run the copy starts: the program it replaced.
        env.ctx.running = Some(Version::new(0, 7, 0));
        let next = Fake::default();
        assert_eq!(
            env.run(&next).unwrap(),
            Outcome::Installed {
                version: Version::new(0, 7, 0),
                restart: false
            }
        );
        assert!(!env.ctx.staging.dir.join(rollback::JOURNAL).exists());
        assert!(!env.ctx.staging.dir.join(rollback::MSI_RESULT).exists());
        assert!(
            env.ctx
                .staging
                .current()
                .join("lodestar-0.7.0.msi")
                .exists()
        );
    }

    /// The rollback's reinstall handed off too: the store is restored
    /// before the copy runs the old MSI.
    #[test]
    fn a_handed_off_rollback_restores_the_store_first() {
        let mut env = Env::new("0.6.0");
        with_previous(&env, OLD_MSI);
        env.offer("0.7.0");
        let hand = Fake {
            hand_off: true,
            ..Fake::default()
        };
        assert_eq!(env.run(&hand).unwrap(), Outcome::HandedOff);
        let copy = Fake {
            migrate: Some(env.ctx.data_dir.clone()),
            ..Fake::default()
        };
        as_copy(&env, &copy).unwrap();
        // 0.7.0 is on disk; probation fails; the reinstall is handed off.
        env.ctx.running = Some(Version::new(0, 7, 0));
        let next = Fake {
            unhealthy: true,
            hand_off: true,
            ..Fake::default()
        };
        assert_eq!(env.run(&next).unwrap(), Outcome::HandedOff);
        let data = env.ctx.data_dir.clone();
        assert_eq!(
            std::fs::read(data.join("lodestar.db")).unwrap(),
            b"old store"
        );
        // The marker stays while the old MSI runs: a service it starts
        // refuses until step 5.
        assert!(data.join("bin").join(rollback::MARKER).exists());
        let copy = Fake {
            migrate: Some(data.clone()),
            ..Fake::default()
        };
        as_copy(&env, &copy).unwrap();
        assert_eq!(copy.ran.lock().unwrap().clone().unwrap().1, OLD_MSI);
        assert_eq!(
            copy.store_seen.lock().unwrap().clone(),
            [Some(b"old store".to_vec())]
        );
        let last = Fake::default();
        assert_eq!(
            env.run(&last).unwrap(),
            Outcome::RolledBack {
                failed: "0.7.0".into(),
                to: "0.6.0".into(),
                healthy: true
            }
        );
        assert!(!data.join("bin").join(rollback::MARKER).exists());
        assert!(
            env.ctx
                .staging
                .current()
                .join("lodestar-0.6.0.msi")
                .exists()
        );
    }

    /// A rollback through the copy up to its reinstall: the install
    /// handed off and run, the program on disk now `to`, probation failed
    /// and the reinstall handed off in turn. Returns the copy's name.
    fn rollback_to_the_reinstall(env: &mut Env) -> String {
        with_previous(env, OLD_MSI);
        env.offer("0.7.0");
        let hand = Fake {
            hand_off: true,
            ..Fake::default()
        };
        assert_eq!(env.run(&hand).unwrap(), Outcome::HandedOff);
        let copy = Fake {
            migrate: Some(env.ctx.data_dir.clone()),
            ..Fake::default()
        };
        as_copy(env, &copy).unwrap();
        env.ctx.running = Some(Version::new(0, 7, 0));
        let next = Fake {
            unhealthy: true,
            hand_off: true,
            ..Fake::default()
        };
        assert_eq!(env.run(&next).unwrap(), Outcome::HandedOff);
        let j = rollback::read(&env.ctx).unwrap().unwrap();
        let run = j.msi.expect("the reinstall pending");
        assert_eq!(run.purpose, rollback::Purpose::Rollback);
        run.copy
    }

    fn done(env: &Env) -> u8 {
        match rollback::read(&env.ctx).unwrap().unwrap().state {
            rollback::State::RollingBack { done, .. } => done,
            other => panic!("not rolling back: {other:?}"),
        }
    }

    fn started(fake: &Fake) -> bool {
        fake.calls()
            .iter()
            .any(|c| c == "auto" || c == "immediate" || c == "manual" || c == "start")
    }

    /// The reinstall's Windows Installer was busy (1618): retried, step 3
    /// kept, nothing started, and the retry runs under a fresh copy.
    #[test]
    fn a_busy_reinstall_is_retried_under_a_fresh_copy() {
        let mut env = Env::new("0.6.0");
        let first = rollback_to_the_reinstall(&mut env);
        let copy = Fake {
            code: 1618,
            ..Fake::default()
        };
        assert_eq!(as_copy(&env, &copy).unwrap(), 1618);
        let next = Fake::default();
        let out = env.run(&next).unwrap();
        assert!(
            matches!(&out, Outcome::RollbackPending { why } if why.contains("busy")),
            "{out:?}"
        );
        assert!(!started(&next), "{:?}", next.calls());
        assert_eq!(done(&env), 3);
        let j = rollback::read(&env.ctx).unwrap().unwrap();
        assert!(j.msi.is_none() && j.answer.is_none());
        assert!(!env.ctx.staging.dir.join(rollback::MSI_RESULT).exists());
        // The retry: a fresh copy, not the one that answered.
        let again = Fake {
            hand_off: true,
            ..Fake::default()
        };
        assert_eq!(env.run(&again).unwrap(), Outcome::HandedOff);
        let second = rollback::read(&env.ctx).unwrap().unwrap().msi.unwrap().copy;
        assert_ne!(first, second);
        assert!(!started(&again), "{:?}", again.calls());
    }

    /// The reinstall failed (1603): halted, and neither version starts.
    #[test]
    fn a_failed_reinstall_halts_with_the_service_disabled() {
        let mut env = Env::new("0.6.0");
        rollback_to_the_reinstall(&mut env);
        let copy = Fake {
            code: 1603,
            ..Fake::default()
        };
        assert_eq!(as_copy(&env, &copy).unwrap(), 1603);
        let next = Fake::default();
        let out = env.run(&next).unwrap();
        assert!(
            matches!(&out, Outcome::RollbackHalted { why, .. } if why.contains("1603")),
            "{out:?}"
        );
        assert!(!started(&next), "{:?}", next.calls());
        let calls = next.calls();
        assert!(calls.contains(&"disabled".to_string()) && calls.contains(&"stop".to_string()));
        let j = rollback::read(&env.ctx).unwrap().unwrap();
        assert!(j.msi.is_none());
        assert!(matches!(j.state, rollback::State::Halted { .. }));
        // A later run reports the halt and changes nothing.
        let later = Fake::default();
        assert!(matches!(
            env.run(&later).unwrap(),
            Outcome::RollbackHalted { .. }
        ));
        assert!(!started(&later), "{:?}", later.calls());
    }

    /// The reinstall needs a restart (3010): until the program on disk is
    /// `from` again the service stays disabled and stopped; the boot run
    /// finishes the rollback.
    #[test]
    fn a_reinstall_that_needs_a_restart_waits_for_it() {
        let mut env = Env::new("0.6.0");
        rollback_to_the_reinstall(&mut env);
        let copy = Fake {
            code: 3010,
            ..Fake::default()
        };
        assert_eq!(as_copy(&env, &copy).unwrap(), 3010);
        let next = Fake::default();
        let out = env.run(&next).unwrap();
        assert!(
            matches!(&out, Outcome::RollbackPending { why } if why.contains("restart")),
            "{out:?}"
        );
        assert!(!started(&next), "{:?}", next.calls());
        assert_eq!(next.calls(), ["disabled", "stop"]);
        assert_eq!(done(&env), 4);
        let j = rollback::read(&env.ctx).unwrap().unwrap();
        assert!(j.reinstall_restart && j.msi.is_none());
        // Still 0.7.0 on disk (no restart yet): waits again, starting nothing.
        let early = Fake::default();
        assert!(matches!(
            env.run(&early).unwrap(),
            Outcome::RollbackPending { .. }
        ));
        assert!(!started(&early), "{:?}", early.calls());
        // Stopped again on every pass, whatever started it meanwhile.
        assert_eq!(early.calls(), ["disabled", "stop"]);
        let marker = env.ctx.data_dir.join("bin").join(rollback::MARKER);
        assert!(marker.exists(), "the failed version refuses the store");
        // A stop that fails is a retry, not lost.
        let stuck = Fake {
            stop_fails: true,
            ..Fake::default()
        };
        assert!(matches!(
            env.run(&stuck).unwrap(),
            Outcome::RollbackPending { why } if why.contains("didn't stop")
        ));
        assert!(!started(&stuck), "{:?}", stuck.calls());
        assert_eq!(done(&env), 4);
        // The boot run, 0.6.0 back in place.
        env.ctx.running = Some(Version::new(0, 6, 0));
        let boot = Fake::default();
        assert_eq!(
            env.run(&boot).unwrap(),
            Outcome::RolledBack {
                failed: "0.7.0".into(),
                to: "0.6.0".into(),
                healthy: true
            }
        );
        assert!(boot.calls().contains(&"start".to_string()));
        assert!(!marker.exists());
        assert!(!env.ctx.staging.dir.join(rollback::JOURNAL).exists());
    }

    /// LOW-B / P-8: a restart that doesn't put `from` back (its pending
    /// replacement cancelled or failed) is counted by Windows' boot time;
    /// the second such boot halts with the recovery steps, the service
    /// disabled and stopped. Runs in one boot (within the slack) count
    /// nothing.
    #[test]
    fn a_reinstall_restart_that_never_takes_effect_halts() {
        let mut env = Env::new("0.6.0");
        rollback_to_the_reinstall(&mut env);
        let boot = |t: u64| Fake {
            boot: t,
            ..Fake::default()
        };
        as_copy(
            &env,
            &Fake {
                code: 3010,
                ..Fake::default()
            },
        )
        .unwrap();
        let pending = |out: Outcome| matches!(out, Outcome::RollbackPending { .. });
        // The answer's run, then two more in the same boot.
        for t in [1_000, 1_000, 1_000 + BOOT] {
            assert!(pending(env.run(&boot(t)).unwrap()), "boot {t}");
        }
        let j = rollback::read(&env.ctx).unwrap().unwrap();
        assert_eq!((j.restart_boot, j.restarts), (Some(1_000), 0));
        // A boot time it can't read counts nothing.
        let blind = Fake {
            boot_fails: true,
            ..Fake::default()
        };
        assert!(pending(env.run(&blind).unwrap()));
        // The first restart, still 0.7.0 on disk: counted, still waiting.
        assert!(pending(env.run(&boot(5_000)).unwrap()));
        assert!(pending(env.run(&boot(5_000)).unwrap()));
        let j = rollback::read(&env.ctx).unwrap().unwrap();
        assert_eq!((j.restart_boot, j.restarts), (Some(5_000), 1));
        // The second: halted.
        let last = boot(9_000);
        let out = env.run(&last).unwrap();
        let Outcome::RollbackHalted { why, recovery } = &out else {
            panic!("{out:?}");
        };
        assert!(why.contains("restarted 2 times"), "{why}");
        assert!(recovery.contains("step 4 of 5"), "{recovery}");
        assert!(!started(&last), "{:?}", last.calls());
        assert_eq!(last.calls().last().unwrap(), "stop");
        assert!(env.ctx.data_dir.join("bin").join(rollback::MARKER).exists());
        assert!(matches!(
            rollback::read(&env.ctx).unwrap().unwrap().state,
            rollback::State::Halted { .. }
        ));
    }

    /// The bound starts at the boot the 3010 came in, when it was readable
    /// then; one the journal doesn't have yet is taken from the next run.
    #[test]
    fn a_reinstall_restart_without_a_recorded_boot_takes_the_next() {
        let mut env = Env::new("0.6.0");
        rollback_to_the_reinstall(&mut env);
        as_copy(
            &env,
            &Fake {
                code: 3010,
                ..Fake::default()
            },
        )
        .unwrap();
        let blind = Fake {
            boot_fails: true,
            ..Fake::default()
        };
        assert!(matches!(
            env.run(&blind).unwrap(),
            Outcome::RollbackPending { .. }
        ));
        assert_eq!(
            rollback::read(&env.ctx).unwrap().unwrap().restart_boot,
            None
        );
        for (t, restarts) in [(7_000, 0), (8_000, 1)] {
            let run = Fake {
                boot: t,
                ..Fake::default()
            };
            assert!(matches!(
                env.run(&run).unwrap(),
                Outcome::RollbackPending { .. }
            ));
            let j = rollback::read(&env.ctx).unwrap().unwrap();
            assert_eq!((j.restart_boot, j.restarts), (Some(t), restarts));
        }
    }

    /// P-4: a copy whose lock is free but whose file can't be removed yet
    /// (it started this run and is still ending) is tried again, bounded;
    /// a held lock is a running copy, without touching the file.
    #[test]
    fn a_copy_still_ending_is_waited_for_a_moment() {
        let mut env = Env::new("0.6.0");
        rollback_to_the_reinstall(&mut env);
        let j = rollback::read(&env.ctx).unwrap().unwrap();
        let copy = env.ctx.staging.dir.join(&j.msi.as_ref().unwrap().copy);
        std::fs::write(&copy, b"copy").unwrap();
        let running = |fails: usize, wait: Duration| {
            let tries = std::cell::Cell::new(0);
            let start = Instant::now();
            let elapsed = std::cell::Cell::new(Duration::ZERO);
            let got = rollback::copy_running_with(
                &env.ctx,
                Some(&j),
                &|_| {
                    tries.set(tries.get() + 1);
                    if tries.get() > fails {
                        Ok(())
                    } else {
                        Err(io::Error::from(io::ErrorKind::PermissionDenied))
                    }
                },
                wait,
                || start + elapsed.get(),
                |d| elapsed.set(elapsed.get() + d),
            );
            (got, tries.get())
        };
        assert_eq!(running(3, Duration::from_secs(15)), (false, 4), "it ended");
        assert_eq!(running(usize::MAX, Duration::from_secs(1)), (true, 6));
        // A held lock: running, the file left alone.
        let _lock = eventually(|| rollback::msi_lock(&env.ctx, true).unwrap());
        assert_eq!(running(0, Duration::from_secs(15)), (true, 0));
        assert_eq!(rollback::COPY_EXIT_WAIT, Duration::from_secs(15));
    }

    /// The 3010 that takes the reinstall's answer with a stop that fails
    /// is retried too: `done` is 4, and nothing starts.
    #[test]
    fn a_failed_stop_after_a_reinstall_restart_is_retried() {
        let mut env = Env::new("0.6.0");
        rollback_to_the_reinstall(&mut env);
        let copy = Fake {
            code: 3010,
            ..Fake::default()
        };
        as_copy(&env, &copy).unwrap();
        let next = Fake {
            stop_fails: true,
            ..Fake::default()
        };
        assert!(matches!(
            env.run(&next).unwrap(),
            Outcome::RollbackPending { why } if why.contains("didn't stop")
        ));
        assert!(!started(&next), "{:?}", next.calls());
        assert_eq!(done(&env), 4);
        assert!(rollback::read(&env.ctx).unwrap().unwrap().reinstall_restart);
    }

    /// A forward install's 3010 with `to` already on disk (the copy ran
    /// msiexec once the program had ended) is judged at once: an unhealthy
    /// `to` rolls back, a healthy one is installed.
    #[test]
    fn a_restart_code_with_the_new_version_on_disk_is_judged_now() {
        for healthy in [false, true] {
            let mut env = Env::new("0.6.0");
            with_previous(&env, OLD_MSI);
            env.offer("0.7.0");
            let hand = Fake {
                hand_off: true,
                ..Fake::default()
            };
            assert_eq!(env.run(&hand).unwrap(), Outcome::HandedOff);
            let copy = Fake {
                code: 3010,
                migrate: Some(env.ctx.data_dir.clone()),
                ..Fake::default()
            };
            assert_eq!(as_copy(&env, &copy).unwrap(), 3010);
            env.ctx.running = Some(Version::new(0, 7, 0));
            let next = Fake {
                unhealthy: !healthy,
                hand_off: true,
                ..Fake::default()
            };
            let out = env.run(&next).unwrap();
            if healthy {
                assert_eq!(
                    out,
                    Outcome::Installed {
                        version: Version::new(0, 7, 0),
                        restart: false
                    }
                );
                assert!(!env.ctx.staging.dir.join(rollback::JOURNAL).exists());
            } else {
                // The rollback ran up to the reinstall, handed off.
                assert_eq!(out, Outcome::HandedOff);
                assert_eq!(done(&env), 3);
                assert_eq!(
                    std::fs::read(env.ctx.data_dir.join("lodestar.db")).unwrap(),
                    b"old store"
                );
            }
        }
    }

    /// A journal from a build without `touched` still counts a rollback
    /// state as touched: a halt keeps the journal and the service disabled.
    #[test]
    fn a_rollback_journal_without_touched_halts_as_touched() {
        let env = Env::new("0.6.0");
        // No previous MSI: step 4's target is missing, a halt.
        std::fs::create_dir_all(&env.ctx.staging.dir).unwrap();
        std::fs::write(env.ctx.data_dir.join("lodestar.db"), b"old store").unwrap();
        let j = json!({
            "format": 1,
            "id": "0123456789abcdef",
            "from": "0.6.0",
            "to": "0.7.0",
            "snapshots_before": [],
            "state": {"step": "rolling_back", "snapshot": null, "done": 1},
        });
        std::fs::write(
            env.ctx.staging.dir.join(rollback::JOURNAL),
            serde_json::to_vec(&j).unwrap(),
        )
        .unwrap();
        assert!(!rollback::read(&env.ctx).unwrap().unwrap().touched);
        let fake = Fake::default();
        let out = env.run(&fake).unwrap();
        match &out {
            Outcome::RollbackHalted { recovery, .. } => {
                assert!(!recovery.contains("Nothing was changed"), "{recovery}")
            }
            other => panic!("{other:?}"),
        }
        assert!(fake.calls().contains(&"disabled".to_string()));
        assert!(matches!(
            rollback::read(&env.ctx).unwrap().unwrap().state,
            rollback::State::Halted { .. }
        ));
    }

    /// An unreadable `skipped` doesn't stop the rollback.
    #[test]
    fn an_unreadable_skipped_list_still_rolls_back() {
        let env = Env::new("0.6.0");
        with_previous(&env, OLD_MSI);
        env.offer("0.7.0");
        std::fs::write(env.ctx.data_dir.join("bin").join("skipped"), b"not json").unwrap();
        assert_eq!(env.run(&failing(&env)).unwrap().code(), "rolled_back");
    }

    /// Only the copy creates `msiexec.lock`: a quiet run, a hand-off and a
    /// run that resumes don't.
    #[test]
    fn checks_never_create_the_copy_lock() {
        let env = Env::new("0.6.0");
        let lock = env.ctx.staging.dir.join(rollback::MSI_LOCK);
        std::fs::create_dir_all(&env.ctx.staging.dir).unwrap();
        assert_eq!(env.run(&Fake::default()).unwrap(), Outcome::Nothing);
        assert!(!lock.exists());
        env.offer("0.7.0");
        let hand = Fake {
            hand_off: true,
            ..Fake::default()
        };
        assert_eq!(env.run(&hand).unwrap(), Outcome::HandedOff);
        assert!(!lock.exists());
        // The copy died: the next run judges from disk, still no lock.
        env.run(&Fake::default()).unwrap();
        assert!(!lock.exists());
    }

    /// A crash after the answer was recorded in the journal but before its
    /// file went: the answer is used once, and the file goes.
    #[test]
    fn a_recorded_answer_is_used_once() {
        let env = Env::new("0.6.0");
        env.offer("0.7.0");
        let hand = Fake {
            hand_off: true,
            ..Fake::default()
        };
        assert_eq!(env.run(&hand).unwrap(), Outcome::HandedOff);
        as_copy(&env, &Fake::default()).unwrap();
        let file = env.ctx.staging.dir.join(rollback::MSI_RESULT);
        let answer: rollback::MsiResult =
            serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        let mut j = rollback::read(&env.ctx).unwrap().unwrap();
        j.answer = Some(answer);
        rollback::write(&env.ctx, &j).unwrap();
        // The program on disk is now 0.7.0.
        let mut env = env;
        env.ctx.running = Some(Version::new(0, 7, 0));
        let next = Fake::default();
        assert_eq!(
            env.run(&next).unwrap(),
            Outcome::Installed {
                version: Version::new(0, 7, 0),
                restart: false
            }
        );
        assert!(!file.exists());
        assert!(!env.ctx.staging.dir.join(rollback::JOURNAL).exists());
        let again = Fake::default();
        assert_eq!(env.run(&again).unwrap(), Outcome::Nothing);
        assert!(!again.calls().contains(&"start".to_string()));
    }

    /// An answer resets the bound on copies: after a busy answer, the full
    /// number of fresh copies may still be tried.
    #[test]
    fn an_answer_resets_the_bound_on_copies() {
        let mut env = Env::new("0.6.0");
        rollback_to_the_reinstall(&mut env);
        as_copy(
            &env,
            &Fake {
                code: 1618,
                ..Fake::default()
            },
        )
        .unwrap();
        assert!(matches!(
            env.run(&Fake::default()).unwrap(),
            Outcome::RollbackPending { .. }
        ));
        for _ in 0..rollback::MAX_COPIES {
            let again = Fake {
                hand_off: true,
                ..Fake::default()
            };
            assert_eq!(env.run(&again).unwrap(), Outcome::HandedOff);
        }
        let last = Fake {
            hand_off: true,
            ..Fake::default()
        };
        assert!(matches!(
            env.run(&last).unwrap(),
            Outcome::RollbackHalted { .. }
        ));
    }

    /// A copy's refusal puts back the start type recorded before the stop.
    #[test]
    fn a_copy_refusal_restores_the_start_type() {
        let env = Env::new("0.6.0");
        env.offer("0.7.0");
        let hand = Fake {
            hand_off: true,
            start_before: Some(Start::Manual),
            ..Fake::default()
        };
        assert_eq!(env.run(&hand).unwrap(), Outcome::HandedOff);
        let name = rollback::read(&env.ctx).unwrap().unwrap().msi.unwrap().copy;
        run_copy(&env.ctx, &Fake::default(), &name, &|| false).unwrap_err();
        let next = Fake::default();
        assert_eq!(env.run(&next).unwrap().code(), "copy_refused");
        assert_eq!(next.calls(), ["manual", "start", "event"]);
    }

    /// The copy's refusal for owners it couldn't confirm keeps its code in
    /// the answer, as the run's own refusal does, so the Updates screen
    /// names it; any other copy refusal answers with no code, as before.
    #[test]
    fn a_copy_refusal_for_unconfirmed_owners_keeps_its_code() {
        let env = Env::new("0.6.0");
        env.offer("0.7.0");
        let hand = Fake {
            hand_off: true,
            ..Fake::default()
        };
        assert_eq!(env.run(&hand).unwrap(), Outcome::HandedOff);
        let unread = Fake {
            unread_owners: Some(2),
            ..Fake::default()
        };
        assert_eq!(
            as_copy(&env, &unread).unwrap_err().code(),
            win::OWNERS_UNCONFIRMED
        );
        assert!(unread.ran.lock().unwrap().is_none(), "msiexec never ran");
        let next = env.run(&Fake::default()).unwrap();
        assert!(
            matches!(&next, Outcome::CopyRefused { why } if why == win::OWNERS_UNCONFIRMED),
            "{next:?}"
        );
        let a = env.answer();
        assert_eq!(
            (a.outcome.as_str(), a.version.as_str(), a.code.as_deref()),
            ("copy_refused", "0.7.0", Some(win::OWNERS_UNCONFIRMED))
        );

        let env = Env::new("0.6.0");
        env.offer("0.7.0");
        assert_eq!(env.run(&hand).unwrap(), Outcome::HandedOff);
        let name = rollback::read(&env.ctx).unwrap().unwrap().msi.unwrap().copy;
        run_copy(&env.ctx, &Fake::default(), &name, &|| false).unwrap_err();
        env.run(&Fake::default()).unwrap();
        let a = env.answer();
        assert_eq!(
            (a.outcome.as_str(), a.code.as_deref()),
            ("copy_refused", None)
        );
    }

    /// Copies that never answer are replaced only a few times; then the
    /// rollback halts with the recovery steps, starting nothing.
    #[test]
    fn copies_that_never_answer_halt_the_rollback() {
        let mut env = Env::new("0.6.0");
        let mut names = vec![rollback_to_the_reinstall(&mut env)];
        for _ in 1..rollback::MAX_COPIES {
            let again = Fake {
                hand_off: true,
                ..Fake::default()
            };
            assert_eq!(env.run(&again).unwrap(), Outcome::HandedOff);
            names.push(rollback::read(&env.ctx).unwrap().unwrap().msi.unwrap().copy);
        }
        names.sort();
        names.dedup();
        assert_eq!(names.len(), rollback::MAX_COPIES as usize, "each one fresh");
        let last = Fake {
            hand_off: true,
            ..Fake::default()
        };
        let out = env.run(&last).unwrap();
        assert!(
            matches!(&out, Outcome::RollbackHalted { why, recovery }
                if why.contains("none answered") && recovery.contains("sc start")),
            "{out:?}"
        );
        assert!(!last.calls().contains(&"hand_off".to_string()));
        assert!(!started(&last), "{:?}", last.calls());
    }

    /// An msiexec that started and then didn't finish (the deadline's kill,
    /// or no exit code) isn't a refusal: no answer is written, so the next
    /// run judges from the program on disk.
    #[test]
    fn an_msiexec_that_started_then_failed_leaves_no_answer() {
        for (kind, busy) in [
            (io::ErrorKind::TimedOut, false),
            (io::ErrorKind::Interrupted, false),
            (io::ErrorKind::TimedOut, true),
        ] {
            let env = Env::new("0.6.0");
            env.offer("0.7.0");
            let hand = Fake {
                hand_off: true,
                ..Fake::default()
            };
            assert_eq!(env.run(&hand).unwrap(), Outcome::HandedOff);
            // P-3: the copy waits for Windows Installer to be idle with its
            // lock still held, so no run judges meanwhile.
            let held = std::sync::Arc::new(Mutex::new(None));
            let (ctx, h) = (env.ctx.clone(), held.clone());
            let copy = Fake {
                msi_error: Some(kind),
                installer_busy: busy,
                on_idle: Some(Box::new(move || {
                    let lock = rollback::msi_lock(&ctx, false).unwrap();
                    *h.lock().unwrap() = Some(lock.is_none());
                })),
                ..Fake::default()
            };
            assert_eq!(as_copy(&env, &copy).unwrap_err().code(), MSIEXEC_UNFINISHED);
            let calls = copy.calls();
            let at = |c: &str| calls.iter().position(|x| x == c);
            assert!(at("msiexec") < at("installer_idle"), "{calls:?}");
            assert_eq!(*held.lock().unwrap(), Some(true), "waited under the lock");
            assert!(!env.ctx.staging.dir.join(rollback::MSI_RESULT).exists());
            // 0.6.0 still on disk: the install was interrupted, not refused.
            let next = Fake::default();
            assert_eq!(
                env.run(&next).unwrap(),
                Outcome::InstallInterrupted {
                    version: "0.7.0".into()
                }
            );
        }
    }

    /// An answered msiexec doesn't wait for Windows Installer.
    #[test]
    fn an_answered_msiexec_waits_for_nothing() {
        let env = Env::new("0.6.0");
        env.offer("0.7.0");
        let hand = Fake {
            hand_off: true,
            ..Fake::default()
        };
        assert_eq!(env.run(&hand).unwrap(), Outcome::HandedOff);
        let copy = Fake::default();
        assert_eq!(as_copy(&env, &copy).unwrap(), 0);
        assert!(!copy.calls().contains(&"installer_idle".to_string()));
    }

    /// A child for [`supervise`]: its answers in order (then still running),
    /// whether it was ended, and a clock each sleep moves on.
    struct Child {
        answers: std::collections::VecDeque<io::Result<Option<Option<i32>>>>,
        ended: bool,
    }

    impl Started for Child {
        fn ended(&mut self) -> io::Result<Option<Option<i32>>> {
            self.answers.pop_front().unwrap_or(Ok(None))
        }
        fn end(&mut self) {
            self.ended = true;
        }
    }

    fn supervised(answers: Vec<io::Result<Option<Option<i32>>>>) -> (io::Result<i32>, bool) {
        let mut child = Child {
            answers: answers.into(),
            ended: false,
        };
        let start = Instant::now();
        let elapsed = std::cell::Cell::new(Duration::ZERO);
        let got = supervise(
            &mut child,
            "msiexec",
            Duration::from_secs(10),
            Duration::from_secs(1),
            &|| start + elapsed.get(),
            &mut |d| elapsed.set(elapsed.get() + d),
        );
        (got, child.ended)
    }

    /// P-4: once msiexec is spawned, nothing is answered as "not started":
    /// an error waiting on it is `Interrupted` (and it's ended), the
    /// deadline `TimedOut` (ended), no code `Interrupted`; a code is the
    /// answer.
    #[test]
    fn a_started_msiexec_is_never_classed_as_not_started() {
        let (got, ended) = supervised(vec![Ok(None), Ok(Some(Some(3010)))]);
        assert_eq!((got.unwrap(), ended), (3010, false));
        let (got, ended) = supervised(vec![
            Ok(None),
            Err(io::Error::from(io::ErrorKind::PermissionDenied)),
        ]);
        let e = got.unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::Interrupted);
        assert!(started_then_failed(&e) && ended);
        let (got, ended) = supervised(vec![Ok(Some(None))]);
        assert_eq!(got.unwrap_err().kind(), io::ErrorKind::Interrupted);
        assert!(!ended);
        let (got, ended) = supervised(Vec::new());
        let e = got.unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::TimedOut);
        assert!(started_then_failed(&e) && ended);
    }

    /// A refused manual Roll back's Warning (X-event-log-followups): fixed
    /// text, the running version and the refusal's code, and a pointer to
    /// the answer; never a path or a reason, whatever the refusal held.
    #[test]
    fn a_refused_manual_rollbacks_warning_has_a_fixed_shape() {
        let v = Version::parse("0.7.0").unwrap();
        for code in [
            "request_version",
            "request_stale",
            "busy",
            "no_previous_version",
            "snapshot_missing",
            "io",
        ] {
            let text = manual_refusal_event(&v, code);
            assert!(text.contains("0.7.0") && text.contains(code), "{text}");
            assert!(
                text.contains(r"updates\result.json in Lodestar's data folder"),
                "{text}"
            );
            assert!(!text.contains('/') && !text.contains(':'), "{text}");
            assert!(
                text.chars().all(|c| c.is_ascii_graphic() || c == ' '),
                "{text}"
            );
        }
    }

    /// The Event Log reasons hold fixed text and Lodestar's parsed values
    /// alone (X-event-log-followups): a count and semver versions. A
    /// journal's `from` that isn't a version, such as a path, an account or
    /// a setting, shows as fixed words instead.
    #[test]
    fn event_log_reasons_have_fixed_shapes() {
        let v = Version::parse("0.7.0-rc.1+build.5").unwrap();
        assert_eq!(
            blocked_reason(3, &v),
            "Windows Installer couldn't start the Lodestar service at the end of the install \
             (3 times in a row; error 1920): another program may hold lodestar.exe open, or \
             0.7.0-rc.1+build.5 doesn't start. 0.7.0-rc.1+build.5 is skipped."
        );
        assert_eq!(
            not_replaced_reason(&v, "0.6.0"),
            "Windows Installer reported 0.7.0-rc.1+build.5 installed (exit 0), but the program in \
             Program Files is still 0.6.0, so it wasn't. 0.7.0-rc.1+build.5 is skipped. To \
             install it, an administrator repairs or removes Lodestar in Settings > Apps, then \
             installs the 0.7.0-rc.1+build.5 MSI by hand."
        );
        for hostile in [
            r"C:\Users\alice\AppData\Local\x",
            r"CONTOSO\alice",
            "password=hunter2",
            "0.6.0\nLodestar's service started",
            "0.6.0 C:\\Users\\bob",
            "",
        ] {
            let text = not_replaced_reason(&v, hostile);
            assert!(
                text.contains("is still an earlier version, so"),
                "{hostile:?}: {text}"
            );
            for bad in ["alice", "bob", "hunter2", "Users", "CONTOSO", "\n"] {
                assert!(!text.contains(bad), "{hostile:?}: {text}");
            }
        }
        // A version can only add these characters to the fixed text.
        for text in [
            blocked_reason(u32::MAX, &v),
            not_replaced_reason(&v, "1.2.3"),
        ] {
            assert!(
                text.chars().all(|c| c.is_ascii_graphic() || c == ' '),
                "{text}"
            );
            assert!(!text.contains('\\') && !text.contains('/'), "{text}");
        }
    }

    /// The rollback's Event Log text (X-event-log-followups): fixed text,
    /// parsed versions and the folders by role, at every step and cause;
    /// never a path, a reason, or journal text that isn't a version. The
    /// full recovery keeps the paths and the reason.
    #[test]
    fn the_rollbacks_event_log_text_has_fixed_shapes() {
        let env = Env::new("0.6.0");
        let v = |s: &str| Version::parse(s).unwrap();
        let mut j = rollback::installing(&env.ctx, "id", &v("0.6.0"), &v("0.7.0")).unwrap();
        let data = env.ctx.data_dir.display().to_string();
        let staging = env.ctx.staging.dir.display().to_string();
        let why = r"restoring C:\Users\alice\AppData\x: access denied";
        for done in [0, 1, 3, 5] {
            for cause in [
                rollback::Cause::Step,
                rollback::Cause::Journal,
                rollback::Cause::Index,
            ] {
                let text = rollback::recovery_event(&j, done, cause);
                assert!(text.contains("0.7.0") && text.contains("0.6.0"), "{text}");
                assert!(!text.contains(&data) && !text.contains(&staging), "{text}");
                assert!(
                    !text.contains("alice") && !text.contains("denied"),
                    "{text}"
                );
                // Before step 1 the journal is cleared, so the pointer is
                // the helper's answer; after it, the journal.
                let pointer = if done == 0 {
                    r"updates\result.json in Lodestar's data folder"
                } else {
                    "journal.json in Lodestar's update staging folder"
                };
                assert!(text.contains(pointer), "{done}: {text}");
                assert!(
                    text.chars().all(|c| c.is_ascii_graphic() || c == ' '),
                    "{text}"
                );
                let full = rollback::recovery(&env.ctx, &j, done, why, cause);
                assert!(full.contains("alice"), "the full text keeps the reason");
                if done > 0 {
                    assert!(full.contains(&data), "the full text keeps the paths");
                }
            }
        }
        // Journal text that isn't a version shows as fixed words.
        j.from = r"C:\Users\alice\AppData".into();
        j.to = r"CONTOSO\bob".into();
        let text = rollback::recovery_event(&j, 3, rollback::Cause::Step);
        assert!(text.contains("the previous version") && text.contains("the new version"));
        for bad in ["alice", "bob", "Users", "CONTOSO"] {
            assert!(!text.contains(bad), "{text}");
        }
        assert_eq!(rollback::shown_version("0.7.0-rc.1", "x"), "0.7.0-rc.1");
        assert_eq!(rollback::shown_version("0.7.0 C:\\x", "x"), "x");
        // The copy's refusal: a code, else fixed words.
        assert_eq!(
            rollback::shown_code("artifact_mismatch"),
            "artifact_mismatch"
        );
        // The bound is the shape (see `shown_code`): a lowercase word
        // passes, which only an administrator's own edit could put there.
        assert_eq!(
            rollback::shown_code("msiexec_not_started"),
            "msiexec_not_started"
        );
        for bad in ["io: C:\\Users\\alice", "Artifact", "", &"a".repeat(41)] {
            assert_eq!(rollback::shown_code(bad), "an unexpected reason", "{bad:?}");
        }
    }

    /// `f`'s first `Some`, tried for up to 10 s: a lock just let go of can
    /// stay held for a moment by a child another test forks meanwhile
    /// (until it execs).
    fn eventually<T>(mut f: impl FnMut() -> Option<T>) -> T {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(t) = f() {
                return t;
            }
            assert!(Instant::now() < deadline, "not within 10 s");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// LOW-C: the copy waits for its own parent's lock alone. Free (or
    /// never made) it goes on at once; held past the wait it doesn't; a
    /// lock another copy's parent holds doesn't hold it up.
    #[test]
    fn the_copy_waits_only_for_its_own_parent() {
        let dir = tempfile::tempdir().unwrap();
        let (ours, theirs) = (
            "run-0123456789abcdef0123456789abcdef.exe",
            "run-fedcba9876543210fedcba9876543210.exe",
        );
        assert!(parent_gone(dir.path(), ours, Duration::ZERO), "never made");
        let held = hold_parent(dir.path(), ours).unwrap();
        assert!(hold_parent(dir.path(), ours).is_err(), "one holder");
        let other = hold_parent(dir.path(), theirs).unwrap();
        assert!(
            !parent_gone(dir.path(), ours, Duration::ZERO),
            "still running"
        );
        drop(held);
        assert!(parent_gone(dir.path(), ours, Duration::from_secs(10)));
        assert!(!parent_lock(dir.path(), ours).exists(), "and removed");
        drop(other);
        // Earlier copies' locks are swept with the copies.
        drop(eventually(|| hold_parent(dir.path(), theirs).ok()));
        clean_copies(dir.path());
        assert!(!parent_lock(dir.path(), theirs).exists());
    }

    /// The wait is bounded: tried every 200 ms until the parent lets go, or
    /// the wait has passed (a fake clock; once it's let go, the real one, as
    /// a lock just let go of can linger in another test's forked child).
    #[test]
    fn the_wait_for_the_parent_is_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let copy = "run-0123456789abcdef0123456789abcdef.exe";
        let held = Mutex::new(Some(hold_parent(dir.path(), copy).unwrap()));
        let start = Instant::now();
        let elapsed = std::cell::Cell::new(Duration::ZERO);
        let sleeps = std::cell::Cell::new(0);
        // 20 s: once it's let go, the real clock runs, and Windows may hold
        // a lock it was just given back for seconds (#663's review: 9.4 s).
        let got = parent_gone_with(
            dir.path(),
            copy,
            Duration::from_secs(20),
            || start + elapsed.get(),
            |d| {
                if held.lock().unwrap().is_none() {
                    std::thread::sleep(d);
                }
                elapsed.set(elapsed.get() + d);
                sleeps.set(sleeps.get() + 1);
                if sleeps.get() == 3 {
                    held.lock().unwrap().take();
                }
            },
        );
        assert!(got);
        assert!(sleeps.get() >= 3);
        let _held = eventually(|| hold_parent(dir.path(), copy).ok());
        elapsed.set(Duration::ZERO);
        sleeps.set(0);
        let got = parent_gone_with(
            dir.path(),
            copy,
            Duration::from_secs(1),
            || start + elapsed.get(),
            |d| {
                elapsed.set(elapsed.get() + d);
                sleeps.set(sleeps.get() + 1);
            },
        );
        assert!(!got);
        assert_eq!(sleeps.get(), 5, "0, 200, ..., 1,000 ms");
    }

    #[test]
    fn reads_the_boot_time_and_the_installers_state() {
        assert_eq!(boot_time_of("1794787200\r\n"), Some(1_794_787_200));
        assert_eq!(boot_time_of("0"), None);
        assert!(BOOT_SCRIPT.contains("-OperationTimeoutSec 30"), "bounded");
        assert_eq!(boot_time_of("Get-CimInstance : Access denied"), None);
        assert_eq!(installer_idle_of("idle\r\n"), Some(true));
        assert_eq!(installer_idle_of("busy"), Some(false));
        assert_eq!(installer_idle_of(""), None);
    }

    /// The copy runs only the journal's MSI, inside staging, matching its
    /// pins; with no pending run it runs nothing.
    #[test]
    fn the_copy_runs_only_the_pending_msi() {
        let env = Env::new("0.6.0");
        std::fs::create_dir_all(&env.ctx.staging.dir).unwrap();
        assert_eq!(
            as_copy(&env, &Fake::default()).unwrap_err().code(),
            "no_journal"
        );
        env.offer("0.7.0");
        env.run(&Fake {
            hand_off: true,
            ..Fake::default()
        })
        .unwrap();
        let mut j = rollback::read(&env.ctx).unwrap().unwrap();
        let good = j.clone();
        // An MSI outside staging.
        j.msi.as_mut().unwrap().msi = env
            .updates("lodestar-0.7.0.msi")
            .to_string_lossy()
            .into_owned();
        rollback::write(&env.ctx, &j).unwrap();
        let fake = Fake::default();
        let name = good.msi.as_ref().unwrap().copy.clone();
        // Refused as the journal is read, by the copy and by the helper.
        assert!(rollback::read(&env.ctx).is_err());
        assert_eq!(
            run_copy(&env.ctx, &fake, &name, &|| true)
                .unwrap_err()
                .code(),
            "io"
        );
        // A log outside staging, or a copy name that isn't one: the same.
        let mut log = good.clone();
        log.msi.as_mut().unwrap().log = env.updates("x.log").to_string_lossy().into_owned();
        let mut copy = good.clone();
        copy.msi.as_mut().unwrap().copy = "lodestar.exe".into();
        for bad in [log, copy] {
            rollback::write(&env.ctx, &bad).unwrap();
            assert!(rollback::read(&env.ctx).is_err());
        }
        // The staged MSI changed since it was checked.
        rollback::write(&env.ctx, &good).unwrap();
        std::fs::write(
            env.ctx.staging.incoming().join("lodestar-0.7.0.msi"),
            b"evil",
        )
        .unwrap();
        assert_eq!(
            as_copy(&env, &fake).unwrap_err().code(),
            "artifact_mismatch"
        );
        // No pending run.
        let mut none = good;
        none.msi = None;
        rollback::write(&env.ctx, &none).unwrap();
        assert_eq!(
            as_copy(&env, &fake).unwrap_err().code(),
            "no_pending_msiexec"
        );
        assert!(fake.ran.lock().unwrap().is_none());
    }

    /// What the copy leaves is used only for this run: a result for
    /// another journal, purpose or copy is ignored.
    #[test]
    fn a_result_for_another_run_is_ignored() {
        let env = Env::new("0.6.0");
        env.offer("0.7.0");
        env.run(&Fake {
            hand_off: true,
            ..Fake::default()
        })
        .unwrap();
        let j = rollback::read(&env.ctx).unwrap().unwrap();
        let run = j.msi.clone().unwrap();
        let mut lock_held = Vec::new();
        for (id, purpose, copy) in [
            ("ffffffffffffffff", run.purpose, run.copy.clone()),
            (j.id.as_str(), rollback::Purpose::Rollback, run.copy.clone()),
            (j.id.as_str(), run.purpose, "run-other.exe".to_string()),
        ] {
            rollback::write_result(
                &env.ctx,
                &rollback::MsiResult {
                    id: id.into(),
                    purpose,
                    copy,
                    code: 0,
                    refused: None,
                },
            )
            .unwrap();
            // Held, as a copy still running: the forged answer isn't taken.
            lock_held.push(rollback::msi_lock(&env.ctx, true).unwrap().unwrap());
            assert_eq!(env.run(&Fake::default()).unwrap(), Outcome::HandedOff);
            drop(lock_held.pop());
        }
        assert!(rollback::read(&env.ctx).unwrap().is_some(), "still pending");
    }

    /// A copy that died leaves no answer and no lock: the install is
    /// judged from the program on disk; a rollback's reinstall is handed
    /// off again.
    #[test]
    fn a_copy_that_died_is_recovered() {
        // The install: nothing on disk changed.
        let env = Env::new("0.6.0");
        env.offer("0.7.0");
        env.run(&Fake {
            hand_off: true,
            ..Fake::default()
        })
        .unwrap();
        assert_eq!(
            env.run(&Fake::default()).unwrap(),
            Outcome::InstallInterrupted {
                version: "0.7.0".into()
            }
        );
        // A rollback's reinstall: handed off again.
        let mut env = Env::new("0.6.0");
        with_previous(&env, OLD_MSI);
        env.offer("0.7.0");
        assert_eq!(
            env.run(&Fake {
                unhealthy: true,
                hand_off: true,
                migrate: Some(env.ctx.data_dir.clone()),
                ..Fake::default()
            })
            .unwrap()
            .code(),
            "handed_off"
        );
        // That first hand-off was the install's; the copy runs it.
        as_copy(
            &env,
            &Fake {
                migrate: Some(env.ctx.data_dir.clone()),
                ..Fake::default()
            },
        )
        .unwrap();
        env.ctx.running = Some(Version::new(0, 7, 0));
        let next = Fake {
            unhealthy: true,
            hand_off: true,
            ..Fake::default()
        };
        assert_eq!(env.run(&next).unwrap(), Outcome::HandedOff);
        let first = rollback::read(&env.ctx).unwrap().unwrap().msi.unwrap().copy;
        // The copy dies: no answer. The next run hands it off again.
        let again = Fake {
            hand_off: true,
            ..Fake::default()
        };
        assert_eq!(env.run(&again).unwrap(), Outcome::HandedOff);
        assert!(again.calls().contains(&"hand_off".to_string()));
        let second = rollback::read(&env.ctx).unwrap().unwrap().msi.unwrap().copy;
        assert_ne!(first, second, "a fresh copy");
    }

    /// A failure code through the copy: skipped, the old service started.
    #[test]
    fn a_failed_install_through_the_copy_is_skipped() {
        let env = Env::new("0.6.0");
        env.offer("0.7.0");
        env.run(&Fake {
            hand_off: true,
            ..Fake::default()
        })
        .unwrap();
        as_copy(
            &env,
            &Fake {
                code: 1603,
                ..Fake::default()
            },
        )
        .unwrap();
        let next = Fake::default();
        assert_eq!(
            env.run(&next).unwrap(),
            Outcome::Failed {
                version: Version::new(0, 7, 0),
                code: 1603,
                why: None
            }
        );
        assert_eq!(next.calls().last().unwrap(), "start");
        let skipped: Value = serde_json::from_slice(
            &std::fs::read(env.ctx.data_dir.join("bin").join("skipped")).unwrap(),
        )
        .unwrap();
        assert_eq!(skipped, json!([{"version": "0.7.0", "reason": "failed"}]));
    }

    /// A copy that refuses (here: the program in Program Files never
    /// ends) leaves that as its answer: reported, nothing skipped, the
    /// service started again; and it runs only for its own name.
    #[test]
    fn a_copy_that_refuses_is_reported() {
        let env = Env::new("0.6.0");
        env.offer("0.7.0");
        env.run(&Fake {
            hand_off: true,
            ..Fake::default()
        })
        .unwrap();
        let name = rollback::read(&env.ctx).unwrap().unwrap().msi.unwrap().copy;
        let copy = Fake::default();
        assert_eq!(
            run_copy(&env.ctx, &copy, "run-someone-else.exe", &|| true)
                .unwrap_err()
                .code(),
            "not_this_copy"
        );
        assert_eq!(
            run_copy(&env.ctx, &copy, &name, &|| false)
                .unwrap_err()
                .code(),
            "helper_running"
        );
        assert!(copy.ran.lock().unwrap().is_none());
        let next = Fake::default();
        let out = env.run(&next).unwrap();
        assert!(
            matches!(&out, Outcome::CopyRefused { why } if why == "helper_running"),
            "{out:?}"
        );
        assert!(!env.ctx.data_dir.join("bin").join("skipped").exists());
        assert_eq!(next.calls(), ["auto", "start", "event"]);
    }

    /// What the copy rests on, for real: a held copy runs, and can't be
    /// written, renamed or deleted while it's held.
    #[cfg(windows)]
    #[test]
    fn a_held_copy_runs_and_cant_be_changed() {
        let tmp = tempfile::tempdir().unwrap();
        let root = std::env::var_os("SystemRoot").unwrap();
        let own = Path::new(&root).join(r"System32\whoami.exe");
        let (copy, held) = stage_copy(tmp.path(), &own, &copy_name().unwrap()).unwrap();
        let out = std::process::Command::new(&copy).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        assert!(std::fs::OpenOptions::new().write(true).open(&copy).is_err());
        assert!(std::fs::rename(&copy, tmp.path().join("moved.exe")).is_err());
        assert!(std::fs::remove_file(&copy).is_err());
        drop(held);
        std::fs::remove_file(&copy).unwrap();
    }

    /// A copy that can't be made is refused as an install failure, never
    /// replaced by running msiexec from Program Files.
    #[test]
    fn a_failed_copy_never_falls_back_to_program_files() {
        struct NoCopy(Fake);
        impl System for NoCopy {
            fn check_data(&self, d: &Path) -> Result<(), String> {
                self.0.check_data(d)
            }
            fn secure_staging(&self, d: &Path) -> Result<(), String> {
                self.0.secure_staging(d)
            }
            fn authenticode(&self, m: &Path) -> Result<(), String> {
                self.0.authenticode(m)
            }
            fn stop_service(&self) -> io::Result<()> {
                self.0.stop_service()
            }
            fn start_service(&self) {
                self.0.start_service()
            }
            fn scrub_snapshot(
                &self,
                d: &Path,
                n: &str,
                c: &str,
                w: Duration,
            ) -> Result<(), String> {
                self.0.scrub_snapshot(d, n, c, w)
            }
            fn msiexec(&self, a: &[OsString]) -> io::Result<i32> {
                self.0.msiexec(a)
            }
            fn run_msiexec(&self, _: &Path, _: &[OsString], _: &str) -> Result<Ran, String> {
                Err("the copy isn't the helper".into())
            }
            fn healthy(&self) -> bool {
                self.0.healthy()
            }
            fn set_start(&self, s: Start) -> io::Result<()> {
                self.0.set_start(s)
            }
            fn start_type(&self) -> io::Result<Start> {
                self.0.start_type()
            }
            fn event_log(&self, m: &str) {
                self.0.event_log(m)
            }
            fn service_processes(&self) -> io::Result<usize> {
                self.0.service_processes()
            }
            fn boot_time(&self) -> io::Result<u64> {
                self.0.boot_time()
            }
            fn installer_idle(&self, w: Duration) -> bool {
                self.0.installer_idle(w)
            }
            fn on_disk(&self, c: &Context) -> Option<String> {
                self.0.on_disk(c)
            }
        }
        let env = Env::new("0.6.0");
        env.offer("0.7.0");
        let sys = NoCopy(Fake::default());
        assert_eq!(
            run(&env.ctx, &sys).unwrap_err().code(),
            "helper_copy_failed"
        );
        assert!(sys.0.ran.lock().unwrap().is_none());
        assert_eq!(sys.0.calls().last().unwrap(), "start");
        assert!(!env.ctx.staging.dir.join(rollback::JOURNAL).exists());
    }

    /// The copy: a fresh name, the helper's own bytes, held, and earlier
    /// ones cleaned.
    #[test]
    fn the_copy_is_the_helper_under_a_fresh_name() {
        let tmp = tempfile::tempdir().unwrap();
        let own = tmp.path().join("lodestar.exe");
        std::fs::write(&own, b"the helper").unwrap();
        let staging = tmp.path().join("updates");
        std::fs::create_dir(&staging).unwrap();
        std::fs::write(staging.join("run-old.exe"), b"stale").unwrap();
        let (copy, held) = stage_copy(&staging, &own, &copy_name().unwrap()).unwrap();
        let name = copy.file_name().unwrap().to_str().unwrap().to_string();
        assert!(
            name.starts_with("run-") && name.ends_with(".exe") && name.len() == 40,
            "{name}"
        );
        assert_eq!(std::fs::read(&copy).unwrap(), b"the helper");
        assert!(!staging.join("run-old.exe").exists());
        let (again, _h) = stage_copy(&staging, &own, &copy_name().unwrap()).unwrap();
        assert_ne!(again, copy, "a fresh name each time");
        drop(held);
        // A link in place of the helper is never copied through.
        #[cfg(unix)]
        {
            let link = tmp.path().join("link.exe");
            std::os::unix::fs::symlink(&own, &link).unwrap();
            assert!(stage_copy(&staging, &link, &copy_name().unwrap()).is_err());
        }
    }

    #[test]
    fn the_copy_must_be_in_the_staging_folder() {
        let ctx = |exe: &str| {
            Context::for_copy(
                Path::new(exe),
                Some(Path::new(r"C:\Program Files")),
                None,
                "0.6.0",
                None,
                NOW,
                TestTrust::default().embedded(vec![]),
            )
        };
        for bad in [
            r"C:\Program Files\Lodestar\updates\lodestar.exe",
            r"C:\Program Files\Lodestar\updates\run-1234.exe",
            r"C:\Users\x\run-0123456789abcdef0123456789abcdef.exe",
        ] {
            assert!(ctx(bad).is_err(), "{bad}");
        }
        // Windows paths only split on Windows.
        #[cfg(windows)]
        assert!(
            ctx(r"C:\Program Files\Lodestar\updates\run-0123456789abcdef0123456789abcdef.exe")
                .is_ok()
        );
    }

    /// Something still running as the service's account blocks the
    /// install (#640's security review).
    #[test]
    fn a_process_left_as_the_service_blocks_the_install() {
        let env = Env::new("0.6.0");
        env.offer("0.7.0");
        let fake = Fake {
            processes: 1,
            ..Fake::default()
        };
        assert_eq!(refused(env.run(&fake)), "service_processes");
        assert!(fake.ran.lock().unwrap().is_none());
        assert_eq!(fake.calls().last().unwrap(), "start");
    }

    /// Owners the listing can't confirm block the install too, with their
    /// own refusal and an Event Log entry that says so with the count
    /// alone.
    #[test]
    fn owners_that_cant_be_confirmed_block_the_install_and_say_so() {
        let env = Env::new("0.6.0");
        env.offer("0.7.0");
        let fake = Fake {
            unread_owners: Some(3),
            ..Fake::default()
        };
        assert_eq!(refused(env.run(&fake)), win::OWNERS_UNCONFIRMED);
        assert!(fake.ran.lock().unwrap().is_none());
        // Answered with its code, which the Updates screen words.
        let a = env.answer();
        assert_eq!(
            (a.outcome.as_str(), a.code.as_deref()),
            ("refused", Some(win::OWNERS_UNCONFIRMED))
        );
        assert_eq!(
            fake.events.lock().unwrap().as_slice(),
            [
                "Lodestar's update helper didn't install the update: the account that owns 3 \
              running process(es) couldn't be confirmed."
            ]
        );
        assert!(
            fake.calls().iter().any(|c| c == "start"),
            "the service is started again"
        );
    }

    /// On a first install the helper has seen no manifest; the data
    /// folder's verified marks keep a replayed older one out.
    #[test]
    fn the_data_folders_marks_raise_the_floor_on_a_first_install() {
        let env = Env::new("0.6.0");
        // The service saw a newer manifest.
        let newer = env.envelope(Channel::Stable, NOW - 60, "0.7.1", MSI);
        let bin = env.ctx.data_dir.join("bin");
        let loaded = trust_file::load(&bin, &env.ctx.embedded, &[]);
        let c = lodestar_update::check(
            &newer,
            Channel::Stable,
            NOW,
            &env.ctx.embedded,
            loaded.state(),
        )
        .unwrap();
        trust_file::save(&bin, &loaded, c.next).unwrap();
        // A replayed older, still current manifest.
        let old = env.envelope(Channel::Stable, NOW - 3600, "0.7.0", MSI);
        env.leave("0.7.0", Channel::Stable, &old, MSI);
        let fake = Fake::default();
        assert_eq!(refused(env.run(&fake)), "older_than_mark");
        assert!(fake.ran.lock().unwrap().is_none());
    }

    /// After a key rotation the floor still holds: the data folder's
    /// statements come with its marks, so the rotation in a replayed
    /// manifest doesn't reset them (#640's security review, item 2).
    #[test]
    fn the_floor_survives_a_key_rotation() {
        use lodestar_update::Role;
        use lodestar_update::testing::{TestKey, statement};
        let env = Env::new("0.6.0");
        let k2 = TestKey::new(9);
        let s = statement(
            &env.trust.recovery,
            1,
            Role::Release,
            &k2.public(),
            NOW - 7200,
        );
        let signed = |ts: u64, version: &str| {
            let mut m = manifest(Channel::Stable, ts, version, b"x");
            m["statements"] = json!([serde_json::to_value(&s).unwrap()]);
            m["releases"][0]["artifacts"] = json!([{
                "target": "x86_64-pc-windows-msvc",
                "kind": "msi",
                "url": format!("https://github.com/dvortsis/lodestar-v2/releases/download/v{version}/l.msi"),
                "sha256": Sha256::of(MSI).to_hex(),
                "size": MSI.len(),
            }]);
            envelope(&k2.signed(&bytes(&m)), None)
        };
        // The service saw the newer manifest, after the rotation.
        let bin = env.ctx.data_dir.join("bin");
        let loaded = trust_file::load(&bin, &env.ctx.embedded, &[]);
        let c = lodestar_update::check(
            &signed(NOW - 60, "0.7.1"),
            Channel::Stable,
            NOW,
            &env.ctx.embedded,
            loaded.state(),
        )
        .unwrap();
        trust_file::save(&bin, &loaded, c.next).unwrap();
        // Replayed: an older one, after the rotation too, still current.
        env.leave("0.7.0", Channel::Stable, &signed(NOW - 3600, "0.7.0"), MSI);
        let fake = Fake::default();
        assert_eq!(refused(env.run(&fake)), "older_than_mark");
        assert!(fake.ran.lock().unwrap().is_none());
    }

    /// A link to the folder `target` at `link`: a junction on Windows, a
    /// symlink elsewhere.
    fn link_dir(link: &Path, target: &Path) {
        #[cfg(windows)]
        {
            let out = std::process::Command::new("cmd")
                .arg("/C")
                .arg("mklink")
                .arg("/J")
                .arg(link)
                .arg(target)
                .output()
                .unwrap();
            assert!(out.status.success(), "mklink /J failed: {out:?}");
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, link).unwrap();
    }

    /// A link to the file `target` at `link` (GitHub's Windows runners
    /// are administrators, who may make one).
    fn link_file(link: &Path, target: &Path) {
        #[cfg(windows)]
        std::os::windows::fs::symlink_file(target, link).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, link).unwrap();
    }

    /// The floor is read only from the folder's own `bin` and file.
    #[test]
    fn the_floor_is_read_only_from_the_data_folders_own_files() {
        let env = Env::new("0.6.0");
        let bin = env.ctx.data_dir.join("bin");
        let own = trust_file::load(&env.ctx.staging.dir, &env.ctx.embedded, &[])
            .state()
            .clone();
        // The service saw a newer manifest: its marks are in `trust.json`.
        let loaded = trust_file::load(&bin, &env.ctx.embedded, &[]);
        let newer = env.envelope(Channel::Stable, NOW - 60, "0.7.1", MSI);
        let c = lodestar_update::check(
            &newer,
            Channel::Stable,
            NOW,
            &env.ctx.embedded,
            loaded.state(),
        )
        .unwrap();
        trust_file::save(&bin, &loaded, c.next).unwrap();
        assert_ne!(
            trust_floor(&env.ctx, &own),
            own,
            "the folder's own file raises it"
        );

        // The same folder elsewhere, with a link at `bin`.
        let elsewhere = env.ctx.data_dir.with_file_name("elsewhere");
        std::fs::rename(&bin, &elsewhere).unwrap();
        link_dir(&bin, &elsewhere);
        assert_eq!(trust_floor(&env.ctx, &own), own);

        // `bin` a folder again, `trust.json` in it a link to the file.
        std::fs::remove_dir(&bin)
            .or_else(|_| std::fs::remove_file(&bin))
            .unwrap();
        drop(Bin::open(&env.ctx.data_dir).unwrap());
        link_file(
            &bin.join(trust_file::FILE),
            &elsewhere.join(trust_file::FILE),
        );
        assert_eq!(trust_floor(&env.ctx, &own), own);
    }

    /// Lookups in the data folder go beneath its pins: a request is
    /// waiting only when one is there, a folder that won't pin counts as
    /// one waiting (the run goes on to refuse it), and a link in an
    /// entry's place counts as an entry.
    #[test]
    fn lookups_in_the_data_folder_go_beneath_its_pins() {
        let env = Env::new("0.6.0");
        assert!(!request_waiting(&env.ctx));
        env.offer("0.7.0");
        assert!(request_waiting(&env.ctx));

        let bin = data_bin(&env.ctx).unwrap().unwrap();
        assert!(!bin.exists("rollback.json"));
        let elsewhere = env.ctx.data_dir.with_file_name("elsewhere");
        let updates = env.ctx.updates();
        std::fs::rename(&updates, &elsewhere).unwrap();
        link_file(&bin.path("rollback.json"), &elsewhere.join(REQUEST));
        assert!(bin.exists("rollback.json"));

        link_dir(&updates, &elsewhere);
        assert!(request_waiting(&env.ctx));

        let none = Env::new("0.6.0");
        std::fs::remove_dir_all(&none.ctx.data_dir).unwrap();
        assert!(!request_waiting(&none.ctx));
    }

    /// The data folder's revocations never reach the helper's own state,
    /// and a damaged `trust.json` there is ignored.
    #[test]
    fn the_data_folder_raises_only_marks() {
        let env = Env::new("0.6.0");
        let bin = env.ctx.data_dir.join("bin");
        let loaded = trust_file::load(&bin, &env.ctx.embedded, &[]);
        let mut padded = loaded.state().clone();
        let key = env.trust.nightly.public().to_base64();
        padded.revoked.push(key.clone());
        std::fs::write(bin.join("trust.json"), padded.to_bytes().unwrap()).unwrap();
        env.offer("0.7.0");
        assert_eq!(env.run(&Fake::default()).unwrap().code(), "installed");
        let own = std::fs::read_to_string(env.ctx.staging.dir.join("trust.json")).unwrap();
        assert!(!own.contains(&key), "{own}");
        // Damaged: ignored, not a refusal.
        let env = Env::new("0.6.0");
        std::fs::write(
            env.ctx.data_dir.join("bin").join("trust.json"),
            b"{nonsense",
        )
        .unwrap();
        env.offer("0.7.0");
        assert_eq!(env.run(&Fake::default()).unwrap().code(), "installed");
    }

    #[test]
    fn the_context_needs_the_install_folder() {
        let ok = Context::new(
            Path::new(r"C:\Program Files\Lodestar\lodestar.exe"),
            Some(Path::new(r"C:\Program Files")),
            Some(r"C:\ProgramData".into()),
            "0.6.0",
            None,
            NOW,
            TestTrust::default().embedded(vec![]),
        )
        .unwrap();
        assert_eq!(ok.data_dir, Path::new(r"C:\ProgramData").join("Lodestar"));
        assert_eq!(ok.running, Some(Version::new(0, 6, 0)));
        // Windows paths only split on Windows.
        #[cfg(windows)]
        assert_eq!(
            ok.staging.dir,
            Path::new(r"C:\Program Files\Lodestar").join("updates")
        );
        for (exe, pf) in [
            (r"C:\Users\x\lodestar.exe", Some(r"C:\Program Files")),
            (r"C:\Program Files\Lodestar\lodestar.exe", None),
            (
                r"C:\Program Files\Other\lodestar.exe",
                Some(r"C:\Program Files"),
            ),
        ] {
            let r = Context::new(
                Path::new(exe),
                pf.map(Path::new),
                None,
                "0.6.0",
                None,
                NOW,
                TestTrust::default().embedded(vec![]),
            );
            assert_eq!(r.unwrap_err(), Refusal::NotInstalled, "{exe}");
        }
    }

    #[test]
    fn reads_sc_and_authenticode() {
        let q = "\r\nSERVICE_NAME: Lodestar\r\n        TYPE               : 10  WIN32_OWN_PROCESS\r\n        STATE              : 4  RUNNING\r\n";
        assert_eq!(service_state(q).as_deref(), Some("RUNNING"));
        assert_eq!(service_state("nothing"), None);
        let qc = |t: &str| {
            start_type_of(&format!(
                "SERVICE_NAME: Lodestar\r\n        START_TYPE         : {t}\r\n"
            ))
        };
        assert_eq!(qc("2   AUTO_START  (DELAYED)"), Some(Start::Auto));
        assert_eq!(qc("2   AUTO_START"), Some(Start::Immediate));
        assert_eq!(qc("3   DEMAND_START"), Some(Start::Manual));
        assert_eq!(qc("4   DISABLED"), Some(Start::Disabled));
        assert_eq!(start_type_of("nothing"), None);
        assert!(authenticode_verdict("NotSigned\r\n").is_ok());
        assert!(authenticode_verdict("Valid").is_ok());
        assert!(authenticode_verdict("HashMismatch").is_err());
        assert!(authenticode_verdict("").is_err());
    }

    #[test]
    fn children_get_no_lodestar_variables() {
        let mut cmd = std::process::Command::new("x");
        let names = [
            "LODESTAR_RELAUNCH_TOKEN",
            "lodestar_data_dir",
            "PATH",
            "SystemRoot",
        ];
        clean_env_of(&mut cmd, names.iter().map(OsString::from));
        let removed: Vec<_> = cmd
            .get_envs()
            .filter(|(_, v)| v.is_none())
            .map(|(k, _)| k.to_string_lossy().into_owned())
            .collect();
        assert_eq!(removed.len(), 2, "{removed:?}");
        assert!(
            removed
                .iter()
                .all(|k| k.to_ascii_uppercase().starts_with("LODESTAR_"))
        );
    }

    /// The Windows folder as the kernel names it is the one this host
    /// runs from, and a program started plainly runs in `System32` with
    /// only the passed-on variables.
    #[cfg(windows)]
    #[test]
    fn programs_start_from_the_windows_folder_for_real() {
        let root = crate::windows::launch::system_root().unwrap();
        let env = std::env::var_os("SystemRoot").unwrap();
        assert!(
            root.as_os_str().eq_ignore_ascii_case(&env),
            "{} vs {}",
            root.display(),
            Path::new(&env).display()
        );
        // The runner's own PATH is long; the child's is the fixed one.
        let out = Windows::powershell("(Get-Location).Path; $env:SystemRoot; $env:PATH").unwrap();
        let lines: Vec<&str> = out.lines().collect();
        assert!(
            Path::new(lines[0])
                .as_os_str()
                .eq_ignore_ascii_case(root.join("System32").as_os_str()),
            "{out}"
        );
        assert!(
            Path::new(lines[1])
                .as_os_str()
                .eq_ignore_ascii_case(root.as_os_str()),
            "{out}"
        );
        let system32 = root.join("System32");
        let path = format!(
            "{};{};{};{}",
            system32.display(),
            root.display(),
            system32.join("Wbem").display(),
            system32.join(r"WindowsPowerShell\v1.0").display()
        );
        assert!(lines[2].eq_ignore_ascii_case(&path), "{out}");
    }

    const SERVICE: &str = "S-1-5-80-1-2-3-4-5";
    const SYSTEM: &str = "S-1-5-18";
    const USER: &str = "S-1-5-21-9-9-9-1001";

    fn owners(text: &str) -> Owners {
        parse_owners(text).unwrap()
    }

    #[test]
    fn owners_are_counted_by_sid_either_way() {
        let list = owners(&format!(
            "P 0 - - 1 1\r\nP 4 - - 1 1\r\nP 612 {SYSTEM} {SYSTEM} 1 1\r\nP 4120 {SERVICE} - 1 1\r\n\
             P 4200 - {SERVICE} 1 1\r\nP 4300 {USER} {SERVICE} 1 1\r\nP 5000 {USER} - 1 1\r\nEND 7\r\n"
        ));
        assert_eq!(list.len(), 7);
        assert_eq!(
            list[&4120],
            Owner {
                wmi: Some(SERVICE.into()),
                listed: None
            }
        );
        // Either way's answer counts; two that disagree count for both.
        assert_eq!(count_owned(&list, None, SERVICE), Ok(3));
        assert_eq!(count_owned(&list, None, SYSTEM), Ok(1));
        assert_eq!(count_owned(&list, None, USER), Ok(2));
        assert_eq!(count_owned(&list, None, "S-1-5-80-9"), Ok(0));
        assert!(!has_unread(&list));
    }

    #[test]
    fn a_process_list_that_doesnt_parse_is_refused() {
        let refused = [
            "",
            "some other text\r\n",
            "P 612 S-1-5-18 - 1 1\r\n",
            "P 612 S-1-5-18 - 1 1\r\nEND 2\r\n",
            "P 612 S-1-5-18 - 1 1\r\nEND 1\r\nP 700 S-1-5-18 - 1 1\r\n",
            "END 0\r\n",
            "P 612 S-1-5-18 - 1 1\r\nP 612 S-1-5-18 - 1 1\r\nEND 2\r\n",
            "P 612 NT SERVICE\\Lodestar -\r\nEND 1\r\n",
            "P 612 nobody - 1 1\r\nEND 1\r\n",
            "P 612 - nobody 1 1\r\nEND 1\r\n",
            "P 612 S-1-5-18 1 1\r\nEND 1\r\n",
            "P 612 S-1-5-18 - -\r\nEND 1\r\n",
            "P 612  S-1-5-18 -\r\nEND 1\r\n",
            "P x S-1-5-18 - 1 1\r\nEND 1\r\n",
            "P 612 S-1-5- - 1 1\r\nEND 1\r\n",
            "P 612 S-1-5-18 - 1 1\r\nEND one\r\n",
            "P 612 S-1-5-18 - 1 1 1\r\nEND 1\r\n",
            "P 612 S-1-5-18 - x 1\r\nEND 1\r\n",
            "P 612 S-1-5-18 - 1 1.5\r\nEND 1\r\n",
        ];
        for text in refused {
            assert!(parse_owners(text).is_err(), "{text:?}");
        }
    }

    /// The `Get-Process` owner is that process's only when it started when
    /// CIM says the listed process was created: an id reused between the
    /// two listings, or a time that can't be read, leaves it unread.
    #[test]
    fn the_listed_owner_counts_only_for_the_same_start() {
        let at = 638_000_000_000_000_000_i64;
        let list = owners(&format!(
            "P 700 - {SERVICE} {at} {}\nP 701 - {SERVICE} {at} {}\n\
             P 702 - {SERVICE} {at} -\nP 703 - {SERVICE} - {at}\nEND 4\n",
            at + 9_999_999,
            at + 10_000_001,
        ));
        assert_eq!(list[&700].listed.as_deref(), Some(SERVICE));
        for pid in [701, 702, 703] {
            assert_eq!(list[&pid], Owner::default(), "{pid}");
        }
        assert!(has_unread(&list));
        assert!(count_owned(&list, None, SERVICE).is_err());
    }

    #[test]
    fn an_owner_that_cant_be_read_twice_is_refused() {
        let first = owners(
            "P 0 - - 1 1\nP 4 - - 1 1\nP 700 - - 1 1\nP 701 - - 1 1\nP 702 - - 1 1\nEND 5\n",
        );
        assert!(has_unread(&first));
        // Not looked at again: refused.
        assert!(count_owned(&first, None, SERVICE).is_err());
        // Read at the second look; ended by then; still unreadable.
        let second = owners(&format!(
            "P 0 - - 1 1\nP 4 - - 1 1\nP 700 - {SERVICE} 1 1\nP 702 - - 1 1\nEND 4\n"
        ));
        assert!(count_owned(&first, Some(&second), SERVICE).is_err());
        let second = owners(&format!(
            "P 0 - - 1 1\nP 4 - - 1 1\nP 700 {SERVICE} - 1 1\nEND 3\n"
        ));
        assert_eq!(count_owned(&first, Some(&second), SERVICE), Ok(1));
        // A process new at the second look whose owner can't be read.
        let first = owners(&format!("P 4 - - 1 1\nP 700 {SYSTEM} - 1 1\nEND 2\n"));
        let second = owners(&format!(
            "P 4 - - 1 1\nP 700 {SYSTEM} - 1 1\nP 800 - - 1 1\nEND 3\n"
        ));
        assert!(count_owned(&first, Some(&second), SERVICE).is_err());
        // Only the Idle and System processes may have no owner read.
        let only = owners("P 0 - - 1 1\nP 4 - - 1 1\nEND 2\n");
        assert!(!has_unread(&only));
        assert_eq!(count_owned(&only, None, SERVICE), Ok(0));
    }

    /// The owner listing for real, on a stock host: it parses, every
    /// owner but [`OWNERLESS`]'s reads one way or the other (the message
    /// gives how many each way missed), this process's own account owns
    /// at least this process, and an account with no process owns none.
    #[cfg(windows)]
    #[test]
    fn processes_are_listed_by_owner_for_real() {
        let own = crate::windows::acl::process_sid().expect("this process's SID");
        let list = Windows::owners().unwrap();
        // As the check does: an owner unread at the first look is looked
        // at once more, so a process that came and went meanwhile isn't
        // counted.
        let again = Windows::owners().unwrap();
        let missed = |f: fn(&Owner) -> bool| {
            list.iter()
                .filter(|(pid, o)| {
                    !OWNERLESS.contains(pid) && f(o) && again.get(pid).is_some_and(f)
                })
                .count()
        };
        let by_wmi = missed(|o| o.wmi.is_none());
        let by_listing = missed(|o| o.listed.is_none());
        let by_both = missed(|o| !o.read());
        assert_eq!(
            by_both,
            0,
            "{} processes; owners unread by GetOwnerSid: {by_wmi}, by Get-Process: \
             {by_listing}, by both: {by_both}",
            list.len()
        );
        assert!(Windows::processes_owned_by(own).unwrap() >= 1);
        assert_eq!(
            Windows::processes_owned_by("S-1-5-80-1-2-3-4-5").unwrap(),
            0
        );
    }

    /// The Windows-only calls for real (#663's review, item 5): the boot
    /// time is a plausible past time and the same at a second look; the
    /// Installer check answers within its wait; a parent lock held by this
    /// process holds a copy's wait, and its end lets it go.
    #[cfg(windows)]
    #[test]
    fn the_windows_calls_answer_for_real() {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let boot = Windows.boot_time().unwrap();
        assert!(boot > 1_500_000_000 && boot <= now, "{boot} vs {now}");
        let again = Windows.boot_time().unwrap();
        assert!(
            again.abs_diff(boot) <= rollback::BOOT_SLACK,
            "{boot} vs {again}"
        );
        let start = Instant::now();
        let _ = Windows.installer_idle(Duration::ZERO);
        assert!(start.elapsed() < Duration::from_secs(60));
        let dir = tempfile::tempdir().unwrap();
        let copy = "run-0123456789abcdef0123456789abcdef.exe";
        let held = hold_parent(dir.path(), copy).unwrap();
        assert!(!parent_gone(dir.path(), copy, Duration::ZERO));
        drop(held);
        assert!(parent_gone(dir.path(), copy, Duration::from_secs(20)));
    }

    /// What the service leaves for an update to 0.7.0 when it also fetched
    /// the running version's MSI: an envelope listing 0.7.0 (`MSI`) and
    /// 0.6.0 (pinned to `OLD_MSI`), and `running`'s bytes as 0.6.0's file,
    /// if any.
    fn offer_with_running(env: &Env, running: Option<&[u8]>) {
        let artifact = |version: &str, msi: &[u8]| {
            json!({
                "target": "x86_64-pc-windows-msvc",
                "kind": "msi",
                "url": format!("https://github.com/dvortsis/lodestar-v2/releases/download/v{version}/l.msi"),
                "sha256": Sha256::of(msi).to_hex(),
                "size": msi.len(),
            })
        };
        let mut m = manifest(Channel::Stable, NOW - 60, "0.7.0", b"x");
        m["releases"][0]["artifacts"] = json!([artifact("0.7.0", MSI)]);
        let mut old = m["releases"][0].clone();
        old["version"] = json!("0.6.0");
        old["artifacts"] = json!([artifact("0.6.0", OLD_MSI)]);
        m["releases"].as_array_mut().unwrap().push(old);
        let signed = envelope(&env.trust.release.signed(&bytes(&m)), None);
        env.leave("0.7.0", Channel::Stable, &signed, MSI);
        if let Some(bytes) = running {
            std::fs::write(env.updates("lodestar-0.6.0.msi"), bytes).unwrap();
        }
    }

    /// 0.6.0 installed by hand: no MSI kept, a store.
    fn hand_installed() -> Env {
        let env = Env::new("0.6.0");
        std::fs::write(env.ctx.data_dir.join("lodestar.db"), b"old store").unwrap();
        env
    }

    /// The pins kept in `dir`, if any.
    fn kept_pins(dir: &Path) -> Option<Pins> {
        layout::read_json(&dir.join(PINS)).unwrap()
    }

    /// The running version's MSI as `OLD_MSI`'s pins name it.
    fn old_pins() -> Pins {
        Pins {
            version: "0.6.0".into(),
            channel: Channel::Stable,
            sha256: Sha256::of(OLD_MSI).to_hex(),
            size: OLD_MSI.len() as u64,
        }
    }

    /// The first in-app update after a hand install: the running version's
    /// MSI is checked and kept before anything changes, so a failed
    /// probation reinstalls it instead of halting.
    #[test]
    fn a_first_update_over_a_hand_install_rolls_back_to_the_kept_msi() {
        let env = hand_installed();
        offer_with_running(&env, Some(OLD_MSI));
        let fake = failing(&env);
        assert_eq!(
            env.run(&fake).unwrap(),
            Outcome::RolledBack {
                failed: "0.7.0".into(),
                to: "0.6.0".into(),
                healthy: true
            }
        );
        // Kept before the service stopped.
        assert_eq!(
            fake.calls()[..5],
            [
                "copied manifest.json",
                "copied lodestar-0.7.0.msi",
                "copied lodestar-0.6.0.msi",
                "copied kept_running",
                "stop"
            ]
        );
        assert_eq!(fake.ran.lock().unwrap().clone().unwrap().1, OLD_MSI);
        assert!(fake.warnings.lock().unwrap().is_empty());
        let s = &env.ctx.staging;
        assert_eq!(kept_pins(&s.current()), Some(old_pins()));
        assert_eq!(
            std::fs::read(env.ctx.data_dir.join("lodestar.db")).unwrap(),
            b"old store"
        );
    }

    /// After a passed first update the obtained MSI is `previous\`, and the
    /// manual plan goes back to it; before it, the version installed by
    /// hand is still refused.
    #[test]
    fn the_manual_plan_finds_the_kept_msi_after_the_first_update() {
        let mut env = hand_installed();
        assert_eq!(
            rollback::manual_plan(&env.ctx, &Version::new(0, 6, 0))
                .unwrap_err()
                .code(),
            "no_previous_version"
        );
        offer_with_running(&env, Some(OLD_MSI));
        let out = env.run(&Fake::default()).unwrap();
        assert_eq!(out.code(), "installed");
        let s = &env.ctx.staging;
        assert_eq!(kept_pins(&s.previous()), Some(old_pins()));
        assert_eq!(kept_pins(&s.current()).unwrap().version, "0.7.0");
        env.ctx.running = Some(Version::new(0, 7, 0));
        let plan = rollback::manual_plan(&env.ctx, &Version::new(0, 7, 0)).unwrap();
        assert_eq!((plan.from.as_str(), plan.to.as_str()), ("0.6.0", "0.7.0"));
    }

    /// A crash while the running version's MSI is kept: after its copy, or
    /// after `keep` wrote it; or `current\` left holding it without pins.
    /// The next run keeps it (or finds it kept) and never keeps a file it
    /// didn't verify.
    #[test]
    fn keeping_the_running_msi_survives_a_crash() {
        for crash in [2, 3] {
            let env = hand_installed();
            offer_with_running(&env, Some(OLD_MSI));
            let crashed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                env.run(&Fake {
                    crash_at: Some(crash),
                    ..Fake::default()
                })
            }));
            assert!(crashed.is_err(), "crash {crash}");
            let s = &env.ctx.staging;
            let kept = kept_pins(&s.current());
            assert_eq!(kept.is_some(), crash == 3, "crash {crash}");
            assert!(!s.dir.join(rollback::JOURNAL).exists(), "crash {crash}");
            // The crashed run took the request: the service hands over again.
            offer_with_running(&env, Some(OLD_MSI));
            let again = Fake::default();
            assert_eq!(
                env.run(&again).unwrap().code(),
                "installed",
                "crash {crash}"
            );
            let copied = again
                .calls()
                .contains(&"copied lodestar-0.6.0.msi".to_string());
            assert_eq!(copied, crash == 2, "crash {crash}: kept once");
            assert_eq!(kept_pins(&s.previous()), Some(old_pins()), "crash {crash}");
        }
        // `current\` holds the MSI but no pins (a crash inside `keep`):
        // not kept, so it's taken again and the pin-less folder set aside.
        let env = hand_installed();
        offer_with_running(&env, Some(OLD_MSI));
        let current = env.ctx.staging.current();
        std::fs::create_dir_all(&current).unwrap();
        std::fs::write(current.join("lodestar-0.6.0.msi"), b"unverified").unwrap();
        let fake = Fake::default();
        assert_eq!(env.run(&fake).unwrap().code(), "installed");
        assert!(fake.calls().contains(&"copied kept_running".to_string()));
        let previous = env.ctx.staging.previous();
        assert_eq!(kept_pins(&previous), Some(old_pins()));
        assert_eq!(
            std::fs::read(previous.join("lodestar-0.6.0.msi")).unwrap(),
            OLD_MSI
        );
    }

    /// Already kept as `current\`: nothing is copied for it.
    #[test]
    fn a_kept_running_msi_is_not_taken_again() {
        let env = Env::new("0.6.0");
        with_previous(&env, OLD_MSI);
        offer_with_running(&env, Some(OLD_MSI));
        let fake = Fake::default();
        assert_eq!(env.run(&fake).unwrap().code(), "installed");
        assert_eq!(
            fake.calls(),
            [
                "copied manifest.json",
                "copied lodestar-0.7.0.msi",
                "stop",
                "msiexec"
            ]
        );
        assert!(fake.warnings.lock().unwrap().is_empty());
        assert_eq!(kept_pins(&env.ctx.staging.previous()), Some(old_pins()));
    }

    /// The running version's MSI can't be kept: the install goes ahead
    /// with a Warning that says why, nothing is kept for 0.6.0, and a
    /// file that fails a check is named by its name only.
    #[test]
    fn an_msi_that_cant_be_kept_leaves_a_warning_and_installs() {
        let mut longer = OLD_MSI.to_vec();
        longer.push(b'!');
        let mut swapped = OLD_MSI.to_vec();
        swapped[0] ^= 1;
        let cases: [(&str, Option<&[u8]>, bool, &str); 5] = [
            (
                "not downloaded",
                None,
                true,
                "the service didn't download it",
            ),
            (
                "unlisted",
                Some(OLD_MSI),
                false,
                "offers no installer for it (unknown_version)",
            ),
            (
                "larger",
                Some(&longer),
                true,
                "is larger than the signed list says",
            ),
            (
                "swapped",
                Some(&swapped),
                true,
                "doesn't match the size and checksum",
            ),
            (
                "unsigned",
                Some(OLD_MSI),
                true,
                "failed its signature check",
            ),
        ];
        for (case, running, listed, why) in cases {
            let env = hand_installed();
            if listed {
                offer_with_running(&env, running);
            } else {
                env.offer("0.7.0");
                std::fs::write(env.updates("lodestar-0.6.0.msi"), OLD_MSI).unwrap();
            }
            let fake = Fake {
                refuse_signature_of: (case == "unsigned").then_some("lodestar-0.6.0.msi"),
                ..Fake::default()
            };
            assert_eq!(env.run(&fake).unwrap().code(), "installed", "{case}");
            let warnings = fake.warnings.lock().unwrap().clone();
            assert_eq!(warnings.len(), 1, "{case}");
            assert!(warnings[0].contains(why), "{case}: {}", warnings[0]);
            assert!(
                warnings[0].contains("the update to 0.7.0 goes ahead without a way back"),
                "{case}"
            );
            let tmp = env._tmp.path().to_string_lossy().into_owned();
            assert!(!warnings[0].contains(&tmp), "{case}: no full path");
            // The Authenticode output goes to result.json, never the event.
            assert!(!warnings[0].contains("HashMismatch"), "{case}");
            let detail = env.answer().detail.unwrap_or_default();
            assert!(detail.contains(why), "{case}: {detail}");
            if case == "unsigned" {
                assert!(detail.contains("its signature is HashMismatch"), "{detail}");
            }
            // Nothing for 0.6.0 is kept: `previous\` is empty after the
            // install rotates `current\` (0.7.0 now) in.
            let s = &env.ctx.staging;
            assert_eq!(kept_pins(&s.previous()), None, "{case}");
            assert!(!s.previous().join("lodestar-0.6.0.msi").exists(), "{case}");
            assert_eq!(kept_pins(&s.current()).unwrap().version, "0.7.0", "{case}");
        }
    }

    /// Every I/O arm's event has the error's kind, never its text (which
    /// can name a full path); the detail for stderr and `result.json`
    /// keeps both.
    #[test]
    fn the_no_way_back_event_holds_no_error_text() {
        let text = r"C:\Users\alice\AppData\Local\Temp\x: Access is denied. (os error 5)";
        let e = io::Error::new(io::ErrorKind::PermissionDenied, text);
        let v = |s: &str| Version::parse(s).unwrap();
        for what in [
            "lodestar-0.6.0.msi couldn't be opened as a plain file",
            "lodestar-0.6.0.msi couldn't be copied",
            "lodestar-0.6.0.msi couldn't be read",
            "keeping it failed",
        ] {
            let why = Unkept::io(what.into(), &e);
            let event = no_way_back_text(&v("0.6.0"), &v("0.7.0"), &why.event);
            assert!(
                event.contains(&format!("{what} (permission denied)")),
                "{event}"
            );
            for bad in [text, "alice", "Users", "os error"] {
                assert!(!event.contains(bad), "{what}: {event}");
            }
            assert!(why.detail.contains(text), "{}", why.detail);
        }
        let why = Unkept::with(
            "x failed its signature check".into(),
            &"status HashMismatch",
        );
        assert_eq!(why.event, "x failed its signature check");
        assert!(why.detail.ends_with(": status HashMismatch"));
    }

    /// The Warning says "goes ahead" only once the install does: a refusal
    /// after the keep (the service won't stop) writes none.
    #[test]
    fn a_refused_install_writes_no_way_back_warning() {
        let env = hand_installed();
        offer_with_running(&env, None);
        let fake = Fake {
            stop_fails: true,
            ..Fake::default()
        };
        assert!(env.run(&fake).is_err());
        assert!(fake.warnings.lock().unwrap().is_empty());
    }

    /// An automatic install (`unattended`) with no MSI of the running
    /// version to keep is refused before the service stops: nothing
    /// changes and no Warning is written. With one, it installs as Install
    /// now does.
    #[test]
    fn an_unattended_install_with_no_way_back_is_refused() {
        let env = hand_installed();
        offer_with_running(&env, None);
        unattended(&env);
        let fake = Fake::default();
        assert_eq!(refused(env.run(&fake)), "rollback_unavailable");
        assert!(
            !fake.calls().contains(&"stop".to_string()),
            "{:?}",
            fake.calls()
        );
        assert!(fake.ran.lock().unwrap().is_none());
        assert!(fake.warnings.lock().unwrap().is_empty());
        let a = env.answer();
        assert_eq!(
            (a.outcome.as_str(), a.code.as_deref()),
            ("refused", Some("rollback_unavailable"))
        );
        // Answered once: a boot run doesn't repeat it.
        assert_eq!(env.run(&fake).unwrap(), Outcome::Nothing);

        let env = hand_installed();
        offer_with_running(&env, Some(OLD_MSI));
        unattended(&env);
        assert_eq!(env.run(&Fake::default()).unwrap().code(), "installed");
        assert_eq!(kept_pins(&env.ctx.staging.previous()), Some(old_pins()));
    }

    /// Install now's request (no `unattended`) with no way back still
    /// installs, with the Warning, as before.
    #[test]
    fn install_now_with_no_way_back_still_installs() {
        let env = hand_installed();
        offer_with_running(&env, None);
        let fake = Fake::default();
        assert_eq!(env.run(&fake).unwrap().code(), "installed");
        assert_eq!(fake.warnings.lock().unwrap().len(), 1);
    }

    /// Marks the request waiting in `updates\` as an automatic install's.
    fn unattended(env: &Env) {
        let path = env.updates(REQUEST);
        let mut req: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        req["unattended"] = json!(true);
        std::fs::write(&path, bytes(&req)).unwrap();
    }

    /// A link in place of the running version's MSI is refused, never
    /// followed: the file it points at isn't kept.
    #[cfg(unix)]
    #[test]
    fn a_linked_running_msi_is_refused() {
        let env = hand_installed();
        offer_with_running(&env, None);
        let elsewhere = env._tmp.path().join("elsewhere.msi");
        std::fs::write(&elsewhere, OLD_MSI).unwrap();
        std::os::unix::fs::symlink(&elsewhere, env.updates("lodestar-0.6.0.msi")).unwrap();
        let fake = Fake::default();
        assert_eq!(env.run(&fake).unwrap().code(), "installed");
        assert_eq!(fake.warnings.lock().unwrap().len(), 1);
        assert!(
            !fake
                .calls()
                .contains(&"copied lodestar-0.6.0.msi".to_string())
        );
        assert_eq!(kept_pins(&env.ctx.staging.previous()), None);
    }

    /// The helper's Event Log IDs are the ones the guide's Windows Event
    /// Log list gives (900 and 901): changing one means changing the guide.
    #[test]
    fn the_event_ids_are_the_guides() {
        assert_eq!((ERROR_EVENT, WARNING_EVENT), (900, 901));
    }

    /// The staging folder's ACL for real: created private to SYSTEM and
    /// Administrators, and a folder that isn't is refused.
    #[cfg(windows)]
    #[test]
    fn staging_is_private_for_real() {
        if std::env::var_os("CI").is_none() && std::env::var_os("LODESTAR_SERVICE_TEST").is_none() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("updates");
        Windows.secure_staging(&dir).unwrap();
        let seen = {
            use crate::windows::acl::Ops;
            crate::windows::acl::Windows { own_sid: None }
                .inspect(&dir)
                .unwrap()
                .unwrap()
        };
        let sddl = crate::windows::acl::parse_sddl(&seen.folder.sddl).unwrap();
        // Protected, SYSTEM and Administrators only: the production rule.
        assert!(sddl.dacl.starts_with('P'), "{sddl:?}");
        assert_eq!(
            crate::windows::acl::check_dacl(&sddl.dacl, None),
            Ok(()),
            "{sddl:?}"
        );
        assert!(!sddl.dacl.contains("S-1-5-80-"), "{sddl:?}");
        Windows.secure_staging(&dir).unwrap();
        let open = tmp.path().join("open");
        std::fs::create_dir(&open).unwrap();
        assert!(Windows.secure_staging(&open).is_err());
    }
}
