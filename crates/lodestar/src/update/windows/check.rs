//! Check and notify on Windows (§12.2, PK-win-upd-1), in the service or
//! the portable build: what the Unix engine does before it installs.
//!
//! - **The same pieces, unchanged:** [`update::window`](crate::update::window),
//!   [`update::policy`](crate::update::policy), the signed check's fetch
//!   and request ([`update::check`](crate::update::check)), `trust.json`
//!   ([`trust_file`]) and `lodestar_update::check`. There are no overlays
//!   on Windows, so the trust floor is the embedded statements alone.
//! - **When:** with `mode` notify or auto, every 6 hours plus a random
//!   minute within the hour; `POST /updates/check` at any mode, at most
//!   once a minute and one at a time. `<data>\bin\updater.json` keeps the
//!   times and the pause, as on Unix.
//! - **What's offered:** releases with an artifact for this installation
//!   ([`offered`]): the MSI for the service, the portable zip for the
//!   portable build, either when the kind isn't known ([`detect`]). The
//!   artifact an install would take is [`select`]'s, which never guesses:
//!   an unknown kind takes none.
//! - **Install** (the MSI, PK-win-upd-2): `POST /updates/install` with
//!   `when: now` downloads the MSI and hands it to the update helper
//!   ([`super::msi::hand_over`], [`super::helper`]). The portable build
//!   downloads its zip and installs it itself, then restarts into the new
//!   program ([`super::portable`]). A failed probation rolls back by
//!   itself; `when: window` answers `not_built_yet` until its own
//!   follow-up.
//! - **Roll back** (the MSI, X-win-upd-manual-rollback-2): offered from the
//!   helper's display-only copy of its plan ([`super::msi::PLAN`]);
//!   `POST /updates/rollback` writes a `rollback` request and starts the
//!   helper, which decides from staging alone ([`super::rollback::manual`]).
//!   The portable build's answers `not_built_yet`.
//! - **Install automatically** (X-win-auto-install): the check loop makes
//!   the policy's next automatic install at its time (the level, Always
//!   install security fixes, the wait, the pause and the window, as on
//!   Unix), through the same steps as Install now with nothing confirmed,
//!   so a release with manual steps never installs by itself. An MSI
//!   installs automatically only with a way back ([`ROLLBACK_UNAVAILABLE`]),
//!   and says so in its request so the helper checks that too. One at a
//!   time: never during a check or another install, never while the
//!   helper has a request to act on, and a version tried since the last
//!   check isn't tried again. The service's stop abandons its downloads
//!   and takes its request back before the helper starts.
//! - **The one writer:** the notifier holds `<data>\bin\.lock` for its
//!   whole life. If another process holds it, nothing is fetched or
//!   written (`bin_unavailable`).
//! - **Untrusted input:** every file read from the data folder
//!   (`updater.json`, `skipped`, `trust.json`) is size-capped, parsed with
//!   unknown fields refused, opened without following a reparse point, and
//!   never trusted for more than the schedule and what's shown: the trust
//!   state is verified against the embedded keys and raised to their floor
//!   (a damaged one is never overwritten).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lodestar_api::dto::events::{Event, UpdatesEvent, UpdatesState};
use lodestar_api::events::EventHub;
use lodestar_api::ops::BoxFuture;
use lodestar_api::updates::{
    Blocked, Capability, CheckState, CheckStatus, HistoryEntry, InstallWhen, Policy, ReleaseInfo,
    RollbackInfo, Running, UpdatesApi, UpdatesError, UpdatesStatus,
};
use lodestar_log::log_event;
use lodestar_update::doc::{Artifact, ArtifactKind, Release, Target};
use lodestar_update::semver::Version;
use lodestar_update::{Checked, Embedded, Notice};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use super::history;
use crate::settings::updates::{Level, Mode, Updates};
use crate::update::check::{self, CheckError, Fetch};
use crate::update::layout::{Bin, Lock, Step};
use crate::update::log_events::{
    UPDATE_AVAILABLE, UPDATE_CHECK_FAILED, UPDATE_HISTORY_UNREADABLE, UPDATE_INSTALL_FAILED,
    UPDATE_INSTALL_STOPPED, UPDATE_ROLLBACK_FAILED, UPDATE_STATE_UNREADABLE, UPDATE_STATE_UNSAVED,
};
use crate::update::policy::{self, Block, Reason};
use crate::update::trust_file;
use crate::update::window::{When, Window};

/// Between scheduled checks, before the random minute.
const EVERY: Duration = Duration::from_secs(6 * 3600);
/// Between manual checks.
const MANUAL_EVERY: Duration = Duration::from_secs(60);
/// The longest the schedule sleeps before it looks at the clock again.
const MAX_SLEEP: Duration = Duration::from_secs(15 * 60);
pub const UPDATER_FILE: &str = "updater.json";
pub const SKIPPED_FILE: &str = "skipped";
/// The update helper's answer, and the notice, when Windows wouldn't start
/// the service at the end of an install (error 1920) and a retry remains.
pub const INSTALL_BLOCKED: &str = "install_blocked";
/// The notice for a blocked install whose retry is waiting while updates
/// are Off: switching Off and pausing can't take it back from there.
pub const INSTALL_BLOCKED_OFF: &str = "install_blocked_off";
/// The notice that an MSI update is offered but a failed one couldn't be
/// rolled back: the signed list has no MSI for the running version, and
/// `history.json` doesn't show the helper keeping one (display only). Also
/// why an MSI installs nothing automatically then (X-win-auto-install),
/// and the helper's refusal of an automatic install it can't roll back.
pub const ROLLBACK_UNAVAILABLE: &str = super::msi::NO_WAY_BACK;
/// The notice that the key that signed the running version was rotated out
/// later ([`super::signer`]; display only). Its own code, not Unix's
/// `revoked_key`: the steps differ here.
pub const REVOKED_KEY: &str = "revoked_key_windows";
/// The update helper's refusal when it couldn't confirm which account owns
/// some running processes, so it installed nothing (X-sec-S5-11-12): the
/// code of a `refused` answer, or of a `copy_refused` one when its copy
/// refused so.
pub const OWNERS_UNCONFIRMED: &str = "owners_unconfirmed";
/// The notice for that refusal, for a newer version: nothing was installed
/// or changed, Install now can try again, and the Event Log entry gives
/// the count (display only).
pub const INSTALL_REFUSED_OWNERS: &str = "install_refused_owners";
/// An automatic install's code when the service's stop came before the
/// helper was started: not a failure, tried again at a later window.
const STOPPING: &str = "stopping";
/// Why nothing installs automatically while the helper has a request to
/// act on ([`Notifier::helper_busy`]).
const HELPER_BUSY: &str = "helper_busy";
/// How long a request this process handed over blocks other installs
/// while the helper doesn't answer it: the helper stops the service within
/// minutes, so past this it isn't coming (its task didn't run, or it
/// ended without an answer) and the guard lifts.
const HANDED_FOR: i64 = 30 * 60;
/// On `<data>\\bin`: the helper's answer last published as `failed`
/// ([`Notifier::tell`]). A file of its own: `updater.json` refuses fields it
/// doesn't know, and an older version may read it after a rollback.
const TOLD: &str = "told.json";
/// How old an answer may be to be told at a start, in seconds.
const TOLD_WITHIN: u64 = 24 * 60 * 60;
const ROLLBACK_PENDING: &str = "rollback_pending";
const ROLLBACK_HALTED: &str = "rollback_halted";
/// Installed, but the old program runs until Windows restarts (the answer's
/// `restart`).
const INSTALL_RESTART: &str = "install_restart";
/// The helper's codes for an install or a Roll back it didn't do
/// (`Refusal::code`, `ManualRefusal::code`). Any other, `msiexec`'s exit
/// number say, is logged and published as the answer's outcome
/// ([`Notifier::tell`]): the service can write the answer's file, so nothing
/// of its text goes on.
const KNOWN_CODES: &[&str] = &[
    "busy",
    "io",
    "no_previous_version",
    "snapshot_missing",
    "request_version",
    "request_stale",
    "not_newer",
    "no_artifact",
    "artifact_mismatch",
    "authenticode",
    super::msi::NO_WAY_BACK,
    "trust_damaged",
    "bin_busy",
    "bin_missing",
    "service_running",
    "service_processes",
    "helper_copy_failed",
    "msiexec_not_started",
    OWNERS_UNCONFIRMED,
];
/// In the recovery text of a rollback that halted before its first step
/// (`rollback::recovery`): only that kind is told as one that didn't happen.
pub(super) const NOTHING_CHANGED: &str = "Nothing was changed";

/// Which answer was told ([`TOLD`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Told {
    id: String,
    outcome: String,
    /// The version that ran then: another one runs since when it differs.
    running: String,
}

impl Told {
    fn is(&self, answer: &super::msi::Answer) -> bool {
        self.id == answer.id && self.outcome == answer.outcome
    }
}

/// A request this process handed to the helper.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Handed {
    /// As the helper's answer names it.
    id: String,
    /// The version it installs; for a Roll back, the one that runs.
    version: Version,
    /// The clock's time it was handed over.
    at: i64,
}

/// The helper never answered within [`HANDED_FOR`].
const HELPER_UNANSWERED: &str = "helper_unanswered";
/// How long an unanswered request in `updates\` counts as one the helper
/// will still act on (its boot run, say). An older one is stale (a helper
/// that ended without answering) and no longer blocks automatic installs.
const REQUEST_FRESH: Duration = Duration::from_secs(24 * 3600);
/// Why Install and Roll back refuse until they're built on Windows (the
/// one place to change).
pub const NOT_BUILT_YET: Reason = Reason::NotBuiltYet;

/// How Lodestar was installed, which decides the artifact it updates
/// from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallKind {
    /// The MSI: the `Lodestar` service, from `%ProgramFiles%\Lodestar`.
    Msi,
    /// The portable zip, run from the folder it was unpacked to.
    Portable,
    /// Neither for certain: notified, never given an artifact.
    Unknown,
}

/// What [`detect`] looks at. Every field is a fact about this process;
/// nothing comes from the data folder.
#[derive(Debug, Clone, Default)]
pub struct Signals {
    /// The process runs as a service's virtual account (`NT SERVICE\…`,
    /// SID `S-1-5-80-…`), as the MSI's service does.
    pub service_account: bool,
    /// This executable (`current_exe`).
    pub exe: Option<PathBuf>,
    /// `%ProgramFiles%`.
    pub program_files: Option<PathBuf>,
    /// The data folder in use.
    pub data_dir: PathBuf,
    /// `Start Lodestar.cmd`, the portable zip's launcher, is a regular
    /// file beside the executable.
    pub launcher_beside_exe: bool,
}

/// The portable zip's launcher, beside `lodestar.exe`.
pub const LAUNCHER: &str = "Start Lodestar.cmd";

/// How Lodestar was installed, failing safe: each kind needs every one
/// of its signs, and anything else is [`InstallKind::Unknown`].
///
/// - **MSI:** a service account, running `%ProgramFiles%\Lodestar\lodestar.exe`
///   (the MSI installs only there: `main.wxs` `WrongInstallFolder`).
/// - **Portable:** not a service account, not under `%ProgramFiles%`,
///   the launcher beside the executable, and the data folder the
///   launcher sets (`<exe folder>\data`).
pub fn detect(s: &Signals) -> InstallKind {
    let Some(exe) = s.exe.as_deref().map(normal) else {
        return InstallKind::Unknown;
    };
    let program_files = s.program_files.as_deref().map(normal);
    let in_program_files = program_files
        .as_deref()
        .is_some_and(|pf| exe.starts_with(&format!("{pf}\\")));
    if s.service_account {
        let msi = program_files
            .as_deref()
            .is_some_and(|pf| exe == format!("{pf}\\lodestar\\lodestar.exe"));
        return if msi {
            InstallKind::Msi
        } else {
            InstallKind::Unknown
        };
    }
    let Some((folder, _)) = exe.rsplit_once('\\') else {
        return InstallKind::Unknown;
    };
    if !in_program_files
        && s.launcher_beside_exe
        && normal(&s.data_dir) == format!("{folder}\\data")
    {
        InstallKind::Portable
    } else {
        InstallKind::Unknown
    }
}

/// A Windows path compared as Windows does: case-insensitive, either
/// separator, no `\\?\` prefix, no trailing separator.
fn normal(p: &Path) -> String {
    let s = p.to_string_lossy().replace('/', "\\").to_lowercase();
    let s = s.strip_prefix(r"\\?\").unwrap_or(&s);
    s.trim_end_matches('\\').to_string()
}

/// The facts [`detect`] needs, read from the system.
#[cfg(windows)]
pub fn signals(data_dir: &Path) -> Signals {
    let exe = std::env::current_exe().ok();
    let launcher_beside_exe = exe
        .as_deref()
        .and_then(Path::parent)
        .and_then(|d| std::fs::symlink_metadata(d.join(LAUNCHER)).ok())
        .is_some_and(|m| m.is_file());
    Signals {
        service_account: crate::windows::acl::process_sid()
            .is_some_and(|sid| sid.starts_with("S-1-5-80-")),
        exe,
        program_files: super::msi::system_program_files(),
        data_dir: data_dir.to_path_buf(),
        launcher_beside_exe,
    }
}

/// Why [`select`] chose no artifact.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoArtifact {
    /// This build's target isn't one the manifest ships.
    NoTarget,
    /// The install kind isn't known, so no artifact is chosen.
    UnknownKind,
    /// The release has no artifact of this kind for this target.
    Missing,
}

impl NoArtifact {
    pub fn code(self) -> &'static str {
        match self {
            NoArtifact::NoTarget => "no_target",
            NoArtifact::UnknownKind => "install_kind_unknown",
            NoArtifact::Missing => "no_artifact",
        }
    }
}

/// The artifact this installation would update from: the MSI for the
/// service, the portable zip for the portable build, for this target.
pub fn select(
    release: &Release,
    target: Option<Target>,
    kind: InstallKind,
) -> Result<&Artifact, NoArtifact> {
    let target = target.ok_or(NoArtifact::NoTarget)?;
    let want = match kind {
        InstallKind::Msi => ArtifactKind::Msi,
        InstallKind::Portable => ArtifactKind::Portable,
        InstallKind::Unknown => return Err(NoArtifact::UnknownKind),
    };
    release
        .artifacts
        .iter()
        .find(|a| a.target == target && a.kind == want)
        .ok_or(NoArtifact::Missing)
}

/// What Install now downloads: the update's pin, and the running
/// version's MSI pin for the helper to keep ([`helper_keeps`]).
#[derive(Debug, Clone)]
struct InstallPins {
    pin: lodestar_update::Pin,
    running: Option<lodestar_update::Pin>,
    /// The id of the key that signed the list `pin` is from.
    signer: String,
}

/// The running version's MSI, set aside in `<data>\bin` between its
/// download and the hand-over. One name, so an install that stopped
/// leaves at most one, removed by the next.
fn keep_path(bin: &Bin) -> PathBuf {
    bin.path("running-msi.keep")
}

/// Whether the update helper already keeps an MSI for `running`, as far
/// as `history.json` (newest last) shows: its newest entry is an install
/// of `running`, or a rollback from a newer version back to it. The
/// service can't look for itself: the helper's staging folder is private
/// to SYSTEM and Administrators.
///
/// A guess, and safe either way. A wrong "kept" (staging was emptied,
/// say by an uninstall and a reinstall of the same version) means the
/// running MSI isn't downloaded: the helper finds none. For Install now
/// it installs anyway and says in the Event Log that there's no way back,
/// as for any MSI it can't obtain; an automatic install it refuses
/// (`rollback_unavailable`), and the next one fetches the MSI
/// ([`Notifier::kept`]). A wrong "not kept" costs one download: the
/// helper sees its own copy and leaves the file unused.
fn helper_keeps(history: &[HistoryEntry], running: &Version) -> bool {
    let is = |s: &str| crate::update::layout::parse_version(s).as_ref() == Some(running);
    history
        .last()
        .is_some_and(|last| match last.result.as_str() {
            "installed" => is(&last.version),
            "rolled_back" => is(&last.from),
            _ => false,
        })
}

/// Whether a release is shown here: it has this installation's artifact,
/// or, when the kind isn't known, an MSI or portable zip for this target.
/// A release without one (a Linux-only fix) isn't for this machine.
pub fn offered(release: &Release, target: Option<Target>, kind: InstallKind) -> bool {
    match select(release, target, kind) {
        Ok(_) => true,
        Err(NoArtifact::UnknownKind) => release.artifacts.iter().any(|a| {
            Some(a.target) == target && matches!(a.kind, ArtifactKind::Msi | ArtifactKind::Portable)
        }),
        Err(_) => false,
    }
}

/// `updater.json`: the fields the Unix engine writes, so either reads the
/// other's. `queued` is kept as found and never set here;
/// `rolled_back_seen` is set as on Unix, once a rollback is announced.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Updater {
    pub format: u32,
    #[serde(default)]
    pub checked_at: Option<i64>,
    #[serde(default)]
    pub next_check_at: Option<i64>,
    #[serde(default)]
    pub paused_until: Option<i64>,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queued: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rolled_back_seen: Option<u64>,
}

/// One `skipped` entry, as the Unix engine writes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Skip {
    version: String,
    reason: String,
}

/// The most `skipped` keeps: the oldest `user` skips go first, and a
/// `failed` or `manual` entry is never dropped ([`trim`]). Unix's
/// `pending::trim` drops the oldest of any reason once only those are
/// left; here they stay, so a version that failed stays refused.
const MAX_SKIPPED: usize = 64;
/// A version whose install failed (written by the update helper): never
/// offered again.
pub const SKIP_FAILED: &str = "failed";

/// Whether an entry is one the user can't undo (`failed`, `manual`).
fn refusing(s: &Skip) -> bool {
    s.reason == SKIP_FAILED || s.reason == "manual"
}

/// Keeps at most [`MAX_SKIPPED`] by dropping the oldest `user` skips,
/// never the entry just added (the last), never a `failed` or `manual`
/// one.
fn trim(list: &mut Vec<Skip>) {
    let mut over = list.len().saturating_sub(MAX_SKIPPED);
    let newest = list.len().saturating_sub(1);
    let mut i = 0;
    list.retain(|s| {
        let drop = over > 0 && i < newest && !refusing(s);
        over -= usize::from(drop);
        i += 1;
        !drop
    });
}

/// Adds `version` to `skipped` with `reason` (the update helper's
/// `failed`), under the caller's `.lock`. An entry that refuses it
/// already is kept; a `user` one is replaced. An unreadable list is an
/// error, never overwritten.
pub fn add_skip(bin: &Bin, version: &str, reason: &str) -> std::io::Result<()> {
    let mut list: Vec<Skip> = bin.read(SKIPPED_FILE)?.unwrap_or_default();
    if list
        .iter()
        .any(|s| s.version == version && (s.reason == reason || refusing(s)))
    {
        return Ok(());
    }
    list.retain(|s| s.version != version);
    list.push(Skip {
        version: version.to_string(),
        reason: reason.to_string(),
    });
    trim(&mut list);
    bin.write(SKIPPED_FILE, &list)
}

/// What the notifier knows about this process.
#[derive(Debug, Clone)]
pub struct Context {
    pub data_dir: PathBuf,
    pub running: Version,
    /// `CARGO_PKG_REPOSITORY`.
    pub repository: String,
    /// A development build: it has no release version to update from.
    pub dev: bool,
    pub kind: InstallKind,
    /// This build's target; `None` where nothing is shipped for it.
    pub target: Option<Target>,
    /// The data folder is the service's default, which the service checks
    /// at every start: the only one the update helper installs from.
    pub checked_data: bool,
    /// The store (`Config::db_path`): the portable rollback's snapshots
    /// are beside it.
    pub db: PathBuf,
    /// This build's channel (`LODESTAR_BUILD_CHANNEL`): its build time
    /// counts only on the channels that list it (`floor_for_build`).
    pub build_channel: String,
    /// The channel was moved from Nightly to Beta at this start
    /// (`settings::Registry::channel_moved`): `channel_moved` shows.
    pub channel_moved: bool,
}

/// The request waiting for the update helper, if one is there and
/// readable (capped, parsed as the helper does).
fn pending_request(data_dir: &Path) -> Option<super::msi::Request> {
    let path = data_dir.join(super::msi::UPDATES).join(super::msi::REQUEST);
    let file = crate::update::layout::open_nofollow(&path).ok()?;
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(
        &mut std::io::Read::take(file, super::msi::MAX_REQUEST + 1),
        &mut bytes,
    )
    .ok()?;
    super::msi::parse_request(&bytes).ok().map(|(r, _)| r)
}

/// Where the request in `updates\` stands ([`waiting`]).
#[derive(Debug, PartialEq)]
pub(super) enum Pending {
    /// None there (or none readable), or the helper answered it.
    Nothing,
    /// One the helper will still act on.
    Waiting,
    /// Unanswered, but older than [`REQUEST_FRESH`]: it doesn't count.
    Stale(super::msi::Request),
}

/// Whether the helper's answer is its refusal for owners it couldn't
/// confirm, from the run itself (`refused`) or from its copy
/// (`copy_refused`). Nothing ran either way.
fn refused_for_owners(a: &super::msi::Answer) -> bool {
    matches!(a.outcome.as_str(), "refused" | "copy_refused")
        && a.code.as_deref() == Some(OWNERS_UNCONFIRMED)
}

/// Whether `updates\` holds a request the helper will still act on: no
/// answer has its id yet ([`super::msi::Request::answer_id`]), or the
/// answer is a blocked install it retries at its next run, and the file
/// is younger than [`REQUEST_FRESH`], or a Roll back's than
/// [`super::helper::ROLLBACK_FRESH`], past which the helper refuses it (by
/// the file's own time, the system's clock). The one rule for the service ([`Notifier::request_waiting`])
/// and the command line ([`rollback_offline`]): an answered request stays
/// in place until the next one replaces it, so its presence alone says
/// nothing.
pub(super) fn waiting(data_dir: &Path) -> Pending {
    let Some(request) = pending_request(data_dir) else {
        return Pending::Nothing;
    };
    if let Some(a) = super::msi::answer(data_dir).filter(|a| a.id == request.answer_id()) {
        return if a.outcome == INSTALL_BLOCKED {
            Pending::Waiting
        } else {
            Pending::Nothing
        };
    }
    let path = data_dir.join(super::msi::UPDATES).join(super::msi::REQUEST);
    let fresh = std::fs::symlink_metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_none_or(|age| {
            age < match request.action {
                super::msi::Action::Install => REQUEST_FRESH,
                super::msi::Action::Rollback => Duration::from_secs(super::helper::ROLLBACK_FRESH),
            }
        });
    if fresh {
        Pending::Waiting
    } else {
        Pending::Stale(request)
    }
}

/// What a manual Roll back of `running` would roll back, from the
/// helper's copy of its plan in `data_dir` ([`super::msi::PLAN`]), with
/// the store at `db`; or why not: `no_previous_version` (no copy, one for
/// another version, not older, damaged, or naming anything but a
/// pre-migration snapshot beside the store) or `snapshot_missing`. The
/// copy is display only: it decides what's offered, never what's done.
pub fn plan_copy(
    data_dir: &Path,
    db: &Path,
    running: &Version,
) -> Result<super::msi::PlanCopy, &'static str> {
    use super::rollback::STEM;
    use lodestar_store::snapshots::{self, Kind};
    let none = "no_previous_version";
    let path = data_dir.join(super::msi::UPDATES).join(super::msi::PLAN);
    let copy: super::msi::PlanCopy = crate::update::layout::read_json(&path)
        .ok()
        .flatten()
        .ok_or(none)?;
    let parse = crate::update::layout::parse_version;
    let (Some(from), Some(to)) = (parse(&copy.from), parse(&copy.to)) else {
        return Err(none);
    };
    if copy.format != 1 || &to != running || from >= to {
        return Err(none);
    }
    if let Some(name) = &copy.snapshot {
        let beside = !name.contains(['/', '\\', ':'])
            && matches!(
                snapshots::parse_name(STEM, name),
                Some(Kind::PreMigration { .. })
            );
        if !beside {
            return Err(none);
        }
        if !std::fs::symlink_metadata(db.with_file_name(name)).is_ok_and(|m| m.is_file()) {
            return Err("snapshot_missing");
        }
    }
    Ok(copy)
}

/// `lodestar rollback --update` on Windows, the MSI service's: what Roll
/// back in Settings → Updates does, from a command prompt an
/// administrator runs. `confirm` is shown what it would do and says
/// whether to go ahead; then the `rollback` request is written
/// ([`super::msi::request_rollback`]) and `start` starts the helper's
/// task, which stops the service and decides from staging alone. `None`
/// when it wasn't confirmed; otherwise what to tell the administrator.
/// Refused while an update or a rollback is under way or waiting for the
/// helper, and when Roll back isn't offered.
#[cfg_attr(not(windows), allow(dead_code, reason = "the Windows CLI's"))]
pub fn rollback_offline(
    data_dir: &Path,
    db: &Path,
    running: &Version,
    channel: lodestar_update::Channel,
    embedded: Option<&Embedded>,
    confirm: impl FnOnce(&str) -> Result<bool, String>,
    start: impl FnOnce() -> std::io::Result<()>,
) -> Result<Option<String>, String> {
    // Under way: a rollback's marker, or a request the helper will still
    // act on (the service's rule, so one it handed for an install, not yet
    // answered, isn't replaced). Asked again after the confirmation, which
    // waits on the administrator. The service takes no lock this could
    // share: a hand-over in the moment between that check and the write
    // below would lose its request, and the service then takes its
    // install up again at its next check.
    let busy = || {
        std::fs::symlink_metadata(data_dir.join("bin").join(super::rollback::MARKER)).is_ok()
            || waiting(data_dir) == Pending::Waiting
    };
    let under_way = || {
        "an update or a rollback is under way, or waiting for the update helper; try again \
         once it's done"
            .to_string()
    };
    if busy() {
        return Err(under_way());
    }
    let copy = plan_copy(data_dir, db, running).map_err(|reason| match reason {
        "snapshot_missing" => {
            "the snapshot of your data from before the update is gone, so it can't be rolled \
             back"
                .to_string()
        }
        _ => format!(
            "there's no previous version to go back to: Roll back is offered only for the last \
             update the update helper installed, which isn't {running}"
        ),
    })?;
    use crate::update::restore_scrub::{SETTINGS, no_interface};
    let mut summary = match &copy.snapshot {
        Some(name) => {
            let lost = match count_lost(db, &db.with_file_name(name)) {
                Some(1) => "1 torrent".to_string(),
                Some(n) => format!("{n} torrents"),
                None => "an unknown number of torrents".to_string(),
            };
            format!(
                "Roll back Lodestar {running} to {from}: your data goes back to the snapshot \
                 {name}, taken before the update, and {lost} found since then are removed. \
                 {SETTINGS}{} The service stops, and starts again on {from}.",
                no_interface(&copy.from),
                from = copy.from
            )
        }
        None => format!(
            "Roll back Lodestar {running} to {from}: your data stays as it is.{} The \
             service stops, and starts again on {from}.",
            no_interface(&copy.from),
            from = copy.from
        ),
    };
    let revoked = || {
        let from = crate::update::layout::parse_version(&copy.from)?;
        let record = super::signer::published(data_dir)?;
        let trust = super::signer::Trust::load(&data_dir.join("bin"), embedded?)?;
        Some(trust.revokes(&record.of(&from)?.key))
    };
    if revoked() == Some(true) {
        summary.push_str(&format!(
            " Warning: the key that signed {} has been replaced. Update again as soon as \
             you can.",
            copy.from
        ));
    }
    if !confirm(&summary)? {
        return Ok(None);
    }
    if busy() {
        return Err(under_way());
    }
    super::msi::request_rollback(data_dir, running, channel)
        .map_err(|e| format!("writing the request for the update helper: {e}"))?;
    if let Err(e) = start() {
        let _ = std::fs::remove_file(data_dir.join(super::msi::UPDATES).join(super::msi::REQUEST));
        return Err(format!(
            "starting the update helper's task: {e}. Nothing was changed"
        ));
    }
    Ok(Some(format!(
        "Asked the update helper to roll back to {}. It stops the service, rolls back and \
         starts it again, which takes a few minutes. Settings → Updates, and the Event Log if it \
         can't, say how it went.",
        copy.from
    )))
}

/// How long Roll back's count of lost torrents is reused.
const LOST_FOR: Duration = Duration::from_secs(30);

/// How often a Roll back looks for the helper's answer, until it comes.
const ANSWER_EVERY: Duration = Duration::from_secs(2);

/// Torrents in the store at `live` stored since `snapshot` was taken, as
/// served: ids above the snapshot's highest, without
/// `flags::UNSERVED`. The snapshot is opened immutable, so
/// nothing (no `-wal`, `-shm` or `-journal`) is written beside it; `None`
/// when either can't be read.
fn count_lost(live: &Path, snapshot: &Path) -> Option<u64> {
    use lodestar_store::open::{Access, open_file, open_immutable};
    let base: i64 = open_immutable(snapshot, Duration::ZERO)
        .ok()?
        .query_row("SELECT ifnull(max(id), 0) FROM torrents", [], |r| r.get(0))
        .ok()?;
    // As served: one still waiting for its lists (`flags::UNSERVED`) was
    // never shown, so isn't one the dialog's count says is lost.
    let lost: i64 = open_file(live, Access::ReadOnly, Duration::from_secs(1))
        .ok()?
        .query_row(
            "SELECT count(*) FROM torrents WHERE id > ?1 AND flags & ?2 = 0",
            [base, lodestar_store::flags::UNSERVED],
            |r| r.get(0),
        )
        .ok()?;
    u64::try_from(lost).ok()
}

/// Aborts the task when dropped.
struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Where `updates` events go: the event hub, or a test's list.
pub type Publish = Arc<dyn Fn(UpdatesEvent) + Send + Sync>;
type Fault = Box<dyn Fn(Step) -> std::io::Result<()> + Send + Sync>;
type Keys = Box<dyn Fn() -> Result<Embedded, lodestar_update::Error> + Send + Sync>;

/// What tests replace: the clock, the keys, the writes' faults, and the
/// MSI's download and helper start (`None`: Install isn't offered).
pub struct Seams {
    pub clock: Box<dyn Fn() -> i64 + Send + Sync>,
    pub keys: Keys,
    pub fault: Fault,
    pub installer: Option<super::msi::Installer>,
    /// The portable build's own install (PK-win-portable-upd); `None`:
    /// not offered.
    pub portable: Option<Portable>,
}

/// The portable install's system side.
pub type Portable = Arc<dyn super::portable::Sys + Send + Sync>;

/// What the last check found.
#[derive(Default)]
struct Found {
    state: Option<CheckState>,
    checked: Option<Checked>,
    /// The envelope `checked` came from, as fetched: the MSI's helper
    /// verifies it again itself.
    envelope: Option<Vec<u8>>,
    notices: Vec<String>,
    trust_damaged: bool,
}

/// `updater.json` in this process.
#[derive(Debug, Default, Clone)]
struct State {
    /// As last written or read: every write starts from it.
    durable: Updater,
    /// The last check's times when they couldn't be written.
    unsaved: Option<(i64, i64, Option<String>)>,
    /// It was there but couldn't be read: only a pause or resume writes
    /// over it (a pause in it is unknown).
    unreadable: bool,
    /// The newest rollback announced in this process (`rolled_back_seen`
    /// may not have been saved).
    announced: Option<u64>,
}

impl State {
    fn effective(&self) -> Updater {
        let mut u = self.durable.clone();
        if let Some((at, next, error)) = &self.unsaved {
            u.checked_at = Some(*at);
            u.next_check_at = Some(*next);
            u.error = error.clone();
        }
        u
    }
}

/// The notifier: cheap to clone.
#[derive(Clone)]
pub struct Notifier {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Notifier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Notifier").finish_non_exhaustive()
    }
}

struct Inner {
    ctx: Context,
    /// `<data>\bin` and its held `.lock`; see [`Notifier::bin`].
    bin: Mutex<Option<(Bin, Lock)>>,
    settings: watch::Receiver<Updates>,
    publish: Publish,
    fetch: Arc<dyn Fetch>,
    zone: (jiff::tz::TimeZone, String),
    found: Mutex<Found>,
    /// Held through every write of `updater.json` or `skipped`.
    state: Mutex<State>,
    checking: Arc<tokio::sync::Mutex<()>>,
    last_manual: Mutex<Option<Instant>>,
    clock: Box<dyn Fn() -> i64 + Send + Sync>,
    keys: Keys,
    fault: Fault,
    installer: Option<super::msi::Installer>,
    portable: Option<Portable>,
    /// Bumped each time updates are switched Off or a pause starts
    /// ([`Notifier::withdraw`]): an install that wrote its request across
    /// a bump takes the request back.
    withdrawals: std::sync::atomic::AtomicU64,
    /// Settings changes the Off watcher has handled, for the tests.
    #[cfg(test)]
    handled: std::sync::atomic::AtomicU64,
    /// Times the check loop has come to the check lock, for the tests.
    #[cfg(test)]
    at_lock: std::sync::atomic::AtomicU64,
    /// Looks at the helper's answer finished, for the tests.
    #[cfg(test)]
    looks: std::sync::atomic::AtomicU64,
    /// Answers the looks have tried to record, for the tests.
    #[cfg(test)]
    tried: std::sync::atomic::AtomicU64,
    /// The helper's answer whose record failed, until it's recorded.
    unrecorded: Mutex<Option<super::msi::Answer>>,
    /// How long the check loop sleeps at most, for a look even with
    /// updates Off, in milliseconds: [`MAX_SLEEP`], shorter in tests.
    look_every: std::sync::atomic::AtomicU64,
    /// The version being downloaded for the helper, and whether it's
    /// Install now's (`Now`) or an automatic install (`Window`).
    installing: Mutex<Option<(Version, InstallWhen)>>,
    /// The version an automatic install was last made for, failed or
    /// handed over: the schedule doesn't try it again until the next
    /// check (as on Unix).
    failed: Mutex<Option<Version>>,
    /// The request this process last handed to the helper and
    /// started it for, until `result.json` answers it: no other install
    /// (automatic or Install now) hands over meanwhile, so nothing cleans
    /// `updates\` under a helper that's at work. With the clock's time it
    /// was handed over: the guard lifts after [`HANDED_FOR`] unanswered.
    handed: Mutex<Option<Handed>>,
    /// The answer last told in this process ([`Notifier::tell`]).
    told: Mutex<Option<Told>>,
    /// The helper is being started and its step isn't published yet: an
    /// answer it already gave is told after that step ([`Notifier::tell`]).
    starting: std::sync::atomic::AtomicBool,
    /// Roll back's count of the torrents it would lose, for a snapshot (by
    /// name), when it was counted: reused for [`LOST_FOR`].
    lost: Mutex<Option<(String, Instant, Option<u64>)>>,
    /// The trust state an installed version's signer is judged by, read at
    /// first use and again after each check.
    trust: Mutex<Option<super::signer::Trust>>,
    /// A pause failed to save: automatic installs are held in this
    /// process until a pause or resume is saved (DUR-26, as on Unix).
    held: std::sync::atomic::AtomicBool,
    /// The trust state until it's saved. The portable build installs
    /// nothing before that, nor while the file is damaged (`damaged`, as
    /// the last check read it); the MSI's helper keeps a state of its own.
    unsaved: Arc<trust_file::Unsaved>,
    damaged: std::sync::atomic::AtomicBool,
    /// The service's stop, once `spawn` has it: an automatic install
    /// looks at it during its downloads and before the helper starts.
    stop: Mutex<Option<watch::Receiver<bool>>>,
    /// Runs just before an automatic install looks at the stop for the
    /// last time (after the MSI's hand-over, or before the portable
    /// build's install), for the tests.
    #[cfg(test)]
    before_start: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
}

/// Saves the trust state `next`, or keeps it in memory and logs why.
fn save_trust(
    kept: &trust_file::Unsaved,
    bin: &Bin,
    loaded: &trust_file::Loaded,
    next: &lodestar_update::TrustState,
) {
    if let Err(e) = kept.save(bin.dir(), loaded, next) {
        log_event!(
            UPDATE_STATE_UNSAVED,
            file = trust_file::FILE,
            error = lodestar_log::Error::io(&e)
        );
    }
}

impl Notifier {
    pub fn new(
        ctx: Context,
        settings: watch::Receiver<Updates>,
        hub: Arc<EventHub>,
        fetch: Arc<dyn Fetch>,
        download: crate::update::download::Guarded,
    ) -> Notifier {
        let (tz, name, _) = crate::update::window::local_zone();
        let publish: Publish = Arc::new(move |e| {
            // X-notify-dispatch: never blocks (a `try_send`).
            crate::notify_dispatch::offer_update(&e);
            hub.publish(&Event::Updates(e));
        });
        Notifier::with(
            ctx,
            settings,
            publish,
            fetch,
            (tz, name),
            Seams {
                clock: Box::new(crate::unix_now),
                keys: Box::new(crate::update::built_root),
                fault: Box::new(|_| Ok(())),
                installer: installer(download),
                portable: portable(),
            },
        )
    }

    pub fn with(
        ctx: Context,
        settings: watch::Receiver<Updates>,
        publish: Publish,
        fetch: Arc<dyn Fetch>,
        zone: (jiff::tz::TimeZone, String),
        Seams {
            clock,
            keys,
            fault,
            installer,
            portable,
        }: Seams,
    ) -> Notifier {
        let n = Notifier {
            inner: Arc::new(Inner {
                ctx,
                bin: Mutex::new(None),
                settings,
                publish,
                fetch,
                zone,
                found: Mutex::new(Found::default()),
                state: Mutex::new(State::default()),
                checking: Arc::new(tokio::sync::Mutex::new(())),
                last_manual: Mutex::new(None),
                clock,
                keys,
                fault,
                installer,
                portable,
                withdrawals: std::sync::atomic::AtomicU64::new(0),
                #[cfg(test)]
                handled: std::sync::atomic::AtomicU64::new(0),
                #[cfg(test)]
                at_lock: std::sync::atomic::AtomicU64::new(0),
                #[cfg(test)]
                looks: std::sync::atomic::AtomicU64::new(0),
                #[cfg(test)]
                tried: std::sync::atomic::AtomicU64::new(0),
                unrecorded: Mutex::new(None),
                look_every: std::sync::atomic::AtomicU64::new(MAX_SLEEP.as_millis() as u64),
                installing: Mutex::new(None),
                failed: Mutex::new(None),
                handed: Mutex::new(None),
                told: Mutex::new(None),
                starting: std::sync::atomic::AtomicBool::new(false),
                lost: Mutex::new(None),
                trust: Mutex::new(None),
                held: std::sync::atomic::AtomicBool::new(false),
                unsaved: Default::default(),
                damaged: std::sync::atomic::AtomicBool::new(false),
                stop: Mutex::new(None),
                #[cfg(test)]
                before_start: Mutex::new(None),
            }),
        };
        let _ = n.bin();
        n
    }

    /// `<data>\bin` with its lock held: this process is its one writer.
    /// Opened again when it couldn't be (the lock was busy at start, as
    /// when a relaunched copy starts before the old one has let go), so
    /// one busy moment doesn't turn updates off for the whole run. Its
    /// `updater.json` is read when it's first held. Never called with the
    /// state's lock held.
    fn bin(&self) -> Option<Bin> {
        let mut held = lock(&self.inner.bin);
        if held.is_none() {
            let bin = Bin::open(&self.inner.ctx.data_dir).ok()?;
            let Ok(Some(l)) = bin.lock() else {
                return None;
            };
            let mut state = lock(&self.inner.state);
            match bin.read::<Updater>(UPDATER_FILE) {
                Ok(u) => {
                    state.durable = u.unwrap_or_default();
                    state.unreadable = false;
                }
                Err(e) => {
                    log_event!(UPDATE_STATE_UNREADABLE, error = lodestar_log::Error::io(&e));
                    state.unreadable = true;
                    // A pause in it is unknown: automatic installs are held
                    // until a pause or resume is saved over it (fails
                    // closed, as on Unix; F-updater).
                    self.inner
                        .held
                        .store(true, std::sync::atomic::Ordering::SeqCst);
                }
            }
            *held = Some((bin, l));
        }
        held.as_ref().map(|(b, _)| b.clone())
    }

    /// The scheduled checks, until `stop` is set.
    pub fn spawn(&self, mut stop: watch::Receiver<bool>) -> tokio::task::JoinHandle<()> {
        *lock(&self.inner.stop) = Some(stop.clone());
        let n = self.clone();
        let mut settings = self.inner.settings.clone();
        // A switch to Off is acted on at once, by a task of its own, never
        // held up by a check or an install holding the check lock. Only
        // the switch counts: an Install now made while updates are already
        // Off goes ahead, and keeps its retry across a restart.
        let watcher = {
            let n = self.clone();
            let mut settings = self.inner.settings.clone();
            let mut stop = stop.clone();
            // Read now, not when the task first runs: a switch made in
            // between would otherwise be taken for the starting mode.
            let mut was_off = settings.borrow_and_update().mode == Mode::Off;
            tokio::spawn(async move {
                let handle = |n: Notifier, before: bool| {
                    blocking(move || {
                        let mut w = before;
                        n.settings_changed(&mut w);
                        #[cfg(test)]
                        n.inner
                            .handled
                            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        w
                    })
                };
                loop {
                    // A change waiting is handled before a stop, and once
                    // more at the stop, so a switch to Off just before the
                    // service stops still takes its request back.
                    tokio::select! {
                        biased;
                        r = settings.changed() => {
                            if r.is_err() { return; }
                            was_off = handle(n.clone(), was_off).await;
                        }
                        _ = stop.changed() => {
                            handle(n.clone(), was_off).await;
                            return;
                        }
                    }
                }
            })
        };
        // Made before the task, which owns it from the start: aborted with
        // this task, even one aborted before its first poll; otherwise
        // waited for. The service's shutdown gives this task
        // `UPDATES_STOP_WAIT` after the stop before it aborts it, so the
        // watcher's last look finishes unless it overruns that.
        let watcher = AbortOnDrop(watcher);
        tokio::spawn(async move {
            let mut watcher = watcher;
            {
                let n = n.clone();
                blocking(move || n.announce_start()).await;
            }
            let checks = async {
                loop {
                    // At every wake, whatever woke it (the helper's
                    // answer comes once the service is up).
                    {
                        let n = n.clone();
                        blocking(move || n.look()).await;
                    }
                    let wait = {
                        let n = n.clone();
                        blocking(move || n.until_next()).await
                    };
                    // Off has no check to wait for, but still wakes to look
                    // at the helper's answer.
                    let nap = wait.map_or(n.look_every(), |w| w.min(n.look_every()));
                    // The stop first, here and at the lock: a stop that
                    // comes as a check falls due never starts the check,
                    // which would cost the service's stop its whole wait.
                    tokio::select! {
                        biased;
                        _ = stop.changed() => return,
                        r = settings.changed() => {
                            if r.is_err() { return; }
                            continue;
                        }
                        () = sleep(Some(nap)) => {}
                    }
                    if n.due() {
                        #[cfg(test)]
                        n.inner
                            .at_lock
                            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        let one = tokio::select! {
                            biased;
                            _ = stop.changed() => return,
                            one = n.inner.checking.clone().lock_owned() => one,
                        };
                        // Still due once the lock is ours: a manual check may
                        // have run meanwhile.
                        if n.due() {
                            n.run_check(one).await;
                        }
                    }
                    // Install automatically: the policy's next install, at
                    // its time (X-win-auto-install).
                    let due = {
                        let n = n.clone();
                        blocking(move || n.due_install().is_some()).await
                    };
                    if due {
                        let one = tokio::select! {
                            biased;
                            _ = stop.changed() => return,
                            one = n.inner.checking.clone().lock_owned() => one,
                        };
                        // Read before the last look at the plan: a switch to
                        // Off or a pause from here on takes the request back.
                        let epoch = n
                            .inner
                            .withdrawals
                            .load(std::sync::atomic::Ordering::SeqCst);
                        // Still due once the lock is ours (an Install now or
                        // a check may have run meanwhile).
                        let next = {
                            let n = n.clone();
                            blocking(move || n.due_install()).await
                        };
                        if let Some(v) = next {
                            n.run_auto(one, v, epoch).await;
                        }
                    }
                }
            };
            checks.await;
            let _ = (&mut watcher.0).await;
        })
    }

    /// How long until the next scheduled check; `None` with updates off.
    fn until_scheduled(&self) -> Option<Duration> {
        if self.inner.settings.borrow().mode == Mode::Off {
            return None;
        }
        let now = (self.inner.clock)();
        let next = self.updater().next_check_at.unwrap_or(now);
        // Further ahead than one interval can be (a clock corrected
        // backwards): due now.
        if next > now.saturating_add(EVERY.as_secs() as i64 + 3600) {
            return Some(Duration::ZERO);
        }
        Some(Duration::from_secs(next.saturating_sub(now).max(0) as u64))
    }

    fn due(&self) -> bool {
        self.until_scheduled().is_some_and(|d| d.is_zero())
    }

    /// How long until the next check or automatic install, whichever
    /// comes first; `None` when there's neither.
    fn until_next(&self) -> Option<Duration> {
        let install = self.install_at().map(|(_, at)| {
            Duration::from_secs(at.saturating_sub((self.inner.clock)()).max(0) as u64)
        });
        match (self.until_scheduled(), install) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// The automatic install due now, if there's one.
    fn due_install(&self) -> Option<Version> {
        let (v, at) = self.install_at()?;
        (at <= (self.inner.clock)()).then_some(v)
    }

    /// The policy's next automatic install and when (never while the
    /// helper has a request to act on: [`Self::helper_busy`]), and never a
    /// version that failed or was handed over since the last check.
    fn install_at(&self) -> Option<(Version, i64)> {
        let settings = self.inner.settings.borrow().clone();
        let now = (self.inner.clock)();
        let bin = self.bin();
        let (v, at) = self.plan(bin.as_ref(), &settings, now).next?;
        (lock(&self.inner.failed).as_ref() != Some(&v)).then_some((v, at))
    }

    /// Whether a request this process handed to the helper (and started
    /// it for) is still unanswered; the guard lifts once `result.json`
    /// answers its id, or after [`HANDED_FOR`] without an answer (logged).
    fn handed_unanswered(&self) -> bool {
        let mut handed = lock(&self.inner.handed);
        let Some(Handed { id, version, at }) = handed.as_ref() else {
            return false;
        };
        if let Some(a) = super::msi::answer(&self.inner.ctx.data_dir) {
            if a.id == *id {
                *handed = None;
                drop(handed);
                self.tell(&a);
                return false;
            }
            // It answered the earlier run that waits for Windows, and leaves
            // this request alone until then. Told under that run's id
            // already, so published here, to end the step.
            if let Some((rollback, version, code)) = self.waits_for_windows(&a) {
                let id = id.clone();
                *handed = None;
                drop(handed);
                // Not left for the helper's next run, which could act on it
                // outside the window, or for this service to wait on.
                if pending_request(&self.inner.ctx.data_dir).is_some_and(|r| r.answer_id() == id) {
                    self.remove_request();
                }
                self.missed(rollback, &version, code);
                return false;
            }
        }
        if (self.inner.clock)().saturating_sub(*at) > HANDED_FOR {
            let rollback = id.starts_with(super::rollback::MANUAL_ID);
            let version = version.clone();
            *handed = None;
            drop(handed);
            // Roll back is asked for now or not at all: one the helper
            // never took isn't left for a later boot. This service still
            // runs, and the helper stops it before it touches the program or
            // the library.
            if rollback {
                self.remove_rollback_request();
            }
            self.missed(rollback, &version, HELPER_UNANSWERED);
            return false;
        }
        true
    }

    /// What Windows' next start finishes, when `answer` says so: whether it's
    /// a rollback, the version and the code. Until then the helper only
    /// repeats that answer, whatever it's asked. Not once another version
    /// runs than when it was told: one was installed by hand since.
    fn waits_for_windows(
        &self,
        answer: &super::msi::Answer,
    ) -> Option<(bool, Version, &'static str)> {
        let version = crate::update::layout::parse_version(&answer.version)?;
        let running = &self.inner.ctx.running;
        let told = self
            .bin()
            .and_then(|b| b.read::<Told>(TOLD).ok().flatten())
            .filter(|t| t.is(answer));
        if told.is_some_and(|t| t.running != running.to_string()) {
            return None;
        }
        match answer.outcome.as_str() {
            "installed" if answer.restart && version > *running => {
                Some((false, version, INSTALL_RESTART))
            }
            ROLLBACK_PENDING if version == *running => Some((true, version, ROLLBACK_PENDING)),
            _ => None,
        }
    }

    /// Whether nothing can be handed over before Windows restarts
    /// ([`Self::waits_for_windows`]). For [`REQUEST_FRESH`] after the answer:
    /// one left over by an install by hand doesn't block for good, and a try
    /// made later only gets the same answer again.
    fn awaits_windows(&self) -> bool {
        let now = u64::try_from((self.inner.clock)()).unwrap_or(0);
        super::msi::answer(&self.inner.ctx.data_dir).is_some_and(|a| {
            now.abs_diff(a.at) <= REQUEST_FRESH.as_secs() && self.waits_for_windows(&a).is_some()
        })
    }

    /// Publishes the helper's `answer` as `failed`, once, when an install or
    /// a Roll back ended without doing it, or waits for Windows to restart:
    /// the screen, left at `installing` or `restarting`, and the
    /// notification say so (nothing else would, as the service keeps
    /// running). Once also over a restart ([`TOLD`]). `rolled_back` is the
    /// history's to announce ([`Self::look_once`]), and an install that's
    /// done needs no words: the new version runs.
    fn tell(&self, answer: &super::msi::Answer) {
        // Its step comes first; [`Self::await_answer`] asks again after it.
        if self
            .inner
            .starting
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return;
        }
        let rollback = answer.id.starts_with(super::rollback::MANUAL_ID)
            || matches!(answer.outcome.as_str(), ROLLBACK_PENDING | ROLLBACK_HALTED);
        let outcome = match answer.outcome.as_str() {
            ROLLBACK_PENDING => ROLLBACK_PENDING,
            // One that halted later is recovered by hand, with the service
            // stopped until then: found after that, it's no news, and
            // something was changed.
            ROLLBACK_HALTED
                if answer
                    .detail
                    .as_deref()
                    .is_some_and(|d| d.contains(NOTHING_CHANGED)) =>
            {
                ROLLBACK_HALTED
            }
            "installed" if answer.restart => INSTALL_RESTART,
            "refused" => "refused",
            "install_failed" => "install_failed",
            INSTALL_BLOCKED => INSTALL_BLOCKED,
            "installer_busy" => "installer_busy",
            "copy_refused" => "copy_refused",
            "install_interrupted" => "install_interrupted",
            _ => return,
        };
        let code = answer
            .code
            .as_deref()
            .and_then(|c| KNOWN_CODES.iter().copied().find(|k| *k == c))
            .unwrap_or(outcome);
        let Some(version) = crate::update::layout::parse_version(&answer.version) else {
            return;
        };
        // A Roll back's answer names the version that runs, an install's a
        // newer one: any other is an old answer (that version was installed
        // since, say).
        let running = &self.inner.ctx.running;
        if (rollback && version != *running) || (!rollback && version <= *running) {
            return;
        }
        // Not one from long ago, found at a start.
        let now = u64::try_from((self.inner.clock)()).unwrap_or(0);
        if now.abs_diff(answer.at) > TOLD_WITHIN {
            return;
        }
        let this = Told {
            id: answer.id.clone(),
            outcome: answer.outcome.clone(),
            running: running.to_string(),
        };
        let bin = self.bin();
        {
            let mut told = lock(&self.inner.told);
            if told.as_ref().is_some_and(|t| t.is(answer)) {
                return;
            }
            // In this process whatever the file does; without the file it may
            // be told again after a restart.
            *told = Some(this.clone());
            if let Some(bin) = &bin
                && bin
                    .read::<Told>(TOLD)
                    .ok()
                    .flatten()
                    .is_some_and(|t| t.is(answer))
            {
                return;
            }
        }
        // Published first: stopped in between, it's told twice, not never.
        self.missed(rollback, &version, code);
        let _ = self.write(bin.as_ref(), TOLD, &this);
    }

    /// Logs and publishes an install or a Roll back that didn't happen, or
    /// only publishes one that Windows' restart finishes.
    fn missed(&self, rollback: bool, version: &Version, code: &'static str) {
        match code {
            // Not failures: the page, the notification and the notice tell.
            INSTALL_RESTART | ROLLBACK_PENDING => {}
            _ if rollback => log_event!(UPDATE_ROLLBACK_FAILED, error = code),
            _ => log_event!(UPDATE_INSTALL_FAILED, error = code),
        }
        self.publish(
            UpdatesState::Failed,
            Some(version.to_string()),
            Some(code.into()),
        );
    }

    /// At start: a Roll back that an earlier run of this service asked for
    /// and the helper hasn't answered is waited for again, from when it was
    /// asked, so that one it never answers is still told. (An install's
    /// request may be done at any later start of Windows: it isn't.)
    fn resume_rollback(&self) {
        let data = &self.inner.ctx.data_dir;
        let running = &self.inner.ctx.running;
        let Some(request) = pending_request(data).filter(|r| {
            r.action == super::msi::Action::Rollback && r.version == running.to_string()
        }) else {
            return;
        };
        let id = request.answer_id();
        if super::msi::answer(data).is_some_and(|a| a.id == id) {
            return;
        }
        let now = (self.inner.clock)();
        let asked = data.join(super::msi::UPDATES).join(super::msi::REQUEST);
        let at = std::fs::symlink_metadata(asked)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .and_then(|d| i64::try_from(d.as_secs()).ok())
            // Not later than now (a clock set back since): the wait ends.
            .map_or(now, |at| at.min(now));
        *lock(&self.inner.handed) = Some(Handed {
            id,
            version: running.clone(),
            at,
        });
        self.await_answer();
    }

    /// Takes back a `rollback` request waiting in `updates\`, and nothing
    /// else (an install's request stays, as before).
    fn remove_rollback_request(&self) {
        if pending_request(&self.inner.ctx.data_dir)
            .is_some_and(|r| r.action == super::msi::Action::Rollback)
        {
            self.remove_request();
        }
    }

    /// Whether `updates\` holds a request the helper will still act on
    /// ([`waiting`]). An automatic install never replaces it. A stale
    /// Roll back is taken back, not left for a boot run (the helper
    /// refuses one this old anyway): only if the file still holds that
    /// request, so one written since stays.
    fn request_waiting(&self) -> bool {
        let data = &self.inner.ctx.data_dir;
        match waiting(data) {
            Pending::Waiting => true,
            Pending::Stale(r) => {
                if r.action == super::msi::Action::Rollback
                    && pending_request(data).is_some_and(|now| now.id == r.id)
                {
                    self.remove_request();
                }
                false
            }
            Pending::Nothing => false,
        }
    }

    /// Why nothing installs automatically now because of the helper: a
    /// request it will still act on ([`Self::handed_unanswered`],
    /// [`Self::request_waiting`]) or a restart of Windows it waits for
    /// ([`Self::awaits_windows`]), shown as `helper_busy`.
    fn helper_busy(&self) -> Option<Reason> {
        (self.handed_unanswered() || self.request_waiting() || self.awaits_windows())
            .then_some(Reason::Platform(HELPER_BUSY))
    }

    /// After a settings change: a switch to Off (not Off staying Off, nor
    /// any other setting) withdraws.
    fn settings_changed(&self, was_off: &mut bool) {
        let off = self.inner.settings.borrow().mode == Mode::Off;
        if off && !*was_off {
            self.withdraw();
        }
        *was_off = off;
    }

    /// Install now respects Off and a pause (owner §2.13; #677's flag):
    /// when updates are switched Off or a pause starts, the request
    /// waiting for the update helper goes, so the helper's boot retry
    /// can't replay it. The epoch is bumped first; an install writing its
    /// request meanwhile reads it after the write ([`Notifier::install_steps`]),
    /// so either it sees the bump or this removal comes after its write.
    /// One file's removal, so atomic. A request the helper has already
    /// taken is past recall.
    fn withdraw(&self) {
        use std::sync::atomic::Ordering::SeqCst;
        self.inner.withdrawals.fetch_add(1, SeqCst);
        // A Roll back isn't an install: Off and a pause leave it.
        if pending_request(&self.inner.ctx.data_dir)
            .is_some_and(|r| r.action == super::msi::Action::Rollback)
        {
            return;
        }
        self.remove_request();
    }

    fn remove_request(&self) {
        let updates = self.inner.ctx.data_dir.join(super::msi::UPDATES);
        let Ok(_pin) = crate::update::layout::pin_dir(&updates) else {
            return;
        };
        let request = updates.join(super::msi::REQUEST);
        // Retried as the renames are, for antivirus or the search indexer
        // holding the file a moment: this one removal is the only guard.
        let mut removed = std::fs::remove_file(&request);
        for pause_ms in [5, 20, 80, 320, 640] {
            match &removed {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    std::thread::sleep(Duration::from_millis(pause_ms));
                    removed = std::fs::remove_file(&request);
                }
                _ => break,
            }
        }
        crate::update::layout::sync_dir(&updates);
        match removed {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                log_event!(
                    UPDATE_STATE_UNSAVED,
                    file = super::msi::REQUEST,
                    error = lodestar_log::Error::io(&e)
                );
            }
            _ => {}
        }
    }

    fn updater(&self) -> Updater {
        lock(&self.inner.state).effective()
    }

    /// For `/system`'s Updates row: whether updates are on, and when the
    /// last check completed.
    pub fn summary(&self) -> (bool, Option<i64>) {
        (
            self.inner.settings.borrow().mode != Mode::Off,
            self.updater().checked_at,
        )
    }

    /// At start: a damaged history is logged (once, here, not at every
    /// status; it shows as empty and the next entry starts it again), then
    /// [`Notifier::look`].
    fn announce_start(&self) {
        if let Some(bin) = self.bin()
            && let Err(e) = history::read(&bin)
        {
            log_event!(
                UPDATE_HISTORY_UNREADABLE,
                error = lodestar_log::Error::io(&e)
            );
        }
        self.look();
        self.resume_rollback();
    }

    /// The update helper's last answer into the history, once
    /// (`history::record` skips one recorded before), then `rolled_back`
    /// published once for a rollback the history records that wasn't
    /// announced yet, as the Unix engine does. The helper answers only once
    /// the service it installed is up, so this runs at the start, at every
    /// status, at each wake of the check loop (15 minutes at most apart)
    /// and before a hand-over, which removes the answer.
    fn look(&self) {
        self.look_once();
        #[cfg(test)]
        self.inner
            .looks
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    fn look_every(&self) -> Duration {
        Duration::from_millis(
            self.inner
                .look_every
                .load(std::sync::atomic::Ordering::Relaxed),
        )
    }

    fn look_once(&self) {
        let Some(bin) = self.bin() else {
            return;
        };
        let ctx = &self.inner.ctx;
        // One whose record failed is kept here and tried first: a
        // hand-over may have removed it from `result.json` since.
        let kept = lock(&self.inner.unrecorded).take();
        // Still in `result.json` too: tried once, not twice.
        let current = super::msi::answer(&ctx.data_dir).filter(|a| kept.as_ref() != Some(a));
        let now = u64::try_from((self.inner.clock)()).unwrap_or(0);
        if let Some(a) = &current {
            self.tell(a);
        }
        // Older first: when both fail, the newer one is what's kept.
        for answer in kept.into_iter().chain(current) {
            #[cfg(test)]
            self.inner
                .tried
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            // With `clear_history`, one writer at a time.
            let _state = lock(&self.inner.state);
            if let Err((file, e)) =
                history::record(&bin, &answer, &ctx.running, now, &*self.inner.fault)
            {
                log_event!(
                    UPDATE_STATE_UNSAVED,
                    file = file,
                    error = lodestar_log::Error::io(&e)
                );
                *lock(&self.inner.unrecorded) = Some(answer);
            }
        }
        let Some(last) = history::read(&bin)
            .unwrap_or_default()
            .entries
            .pop()
            .filter(|l| l.result == history::Outcome::RolledBack)
        else {
            return;
        };
        {
            let mut state = lock(&self.inner.state);
            if state
                .durable
                .rolled_back_seen
                .max(state.announced)
                .is_some_and(|seen| last.at <= seen)
            {
                return;
            }
            // Once in this process whatever the save does (this runs at
            // every status); unsaved, it's announced again at the next start.
            state.announced = Some(last.at);
            if !state.unreadable {
                let mut u = state.durable.clone();
                u.format = 1;
                u.rolled_back_seen = Some(last.at);
                if self.write(Some(&bin), UPDATER_FILE, &u).is_ok() {
                    state.durable = u;
                }
            }
        }
        // With why (`manual` or `selftest`), so that one asked for isn't
        // notified as a failure.
        self.publish(UpdatesState::RolledBack, Some(last.version), last.reason);
    }

    /// The history, newest last, as `/updates` shows it.
    fn history(bin: Option<&Bin>) -> Vec<HistoryEntry> {
        bin.and_then(|b| history::read(b).ok())
            .unwrap_or_default()
            .entries
            .into_iter()
            .map(|e| HistoryEntry {
                version: e.version,
                from: e.from,
                level: e.level,
                at: i64::try_from(e.at).unwrap_or(i64::MAX),
                result: e.result.code().into(),
                reason: e.reason,
                lost_torrents: e.lost_torrents,
            })
            .collect()
    }

    /// `DELETE /updates/history`: as on Unix, acknowledged only once the
    /// file is gone durably.
    pub fn clear_history(&self) -> Result<UpdatesStatus, UpdatesError> {
        if let Some(bin) = self.bin() {
            let _state = lock(&self.inner.state);
            bin.remove_acknowledged(history::FILE, &*self.inner.fault)
                .map_err(|e| {
                    log_event!(
                        UPDATE_STATE_UNSAVED,
                        file = history::FILE,
                        error = lodestar_log::Error::io(&e)
                    );
                    UpdatesError::NotSaved
                })?;
        }
        Ok(self.status())
    }

    fn publish(&self, state: UpdatesState, version: Option<String>, error: Option<String>) {
        (self.inner.publish)(UpdatesEvent {
            state,
            version,
            bytes_done: None,
            bytes_total: None,
            error,
        });
    }

    /// `POST /updates/check`: at most once a minute, one at a time.
    pub async fn check_now(&self) -> Result<UpdatesStatus, UpdatesError> {
        let one = {
            let mut last = lock(&self.inner.last_manual);
            if let Some(at) = *last {
                let since = at.elapsed();
                if since < MANUAL_EVERY {
                    return Err(UpdatesError::RateLimited {
                        retry_after: (MANUAL_EVERY - since).as_secs().max(1),
                    });
                }
            }
            let Ok(one) = self.inner.checking.clone().try_lock_owned() else {
                return Err(UpdatesError::RateLimited { retry_after: 5 });
            };
            *last = Some(Instant::now());
            one
        };
        self.run_check(one).await;
        let n = self.clone();
        Ok(blocking(move || n.status()).await)
    }

    /// One check, holding the one-check lock: fetch, verify, advance
    /// `trust.json`, keep the result, save the times, publish the end.
    async fn run_check(&self, _one: tokio::sync::OwnedMutexGuard<()>) {
        let settings = self.inner.settings.borrow().clone();
        lock(&self.inner.found).state = Some(CheckState::Checking);
        self.publish(UpdatesState::Checking, None, None);
        let result = self.check_once(settings.channel.update()).await;
        *lock(&self.inner.trust) = None;
        // A new check gives an automatic install that failed another try.
        *lock(&self.inner.failed) = None;
        let now = (self.inner.clock)();
        let next = now + EVERY.as_secs() as i64 + jitter();
        let error = result.err().map(str::to_string);
        let n = self.clone();
        blocking(move || n.save_check(now, next, error)).await;
        match result {
            Ok(()) => {
                lock(&self.inner.found).state = Some(CheckState::Ok);
                let n = self.clone();
                let newest = blocking(move || {
                    n.plan(n.bin().as_ref(), &settings, now)
                        .releases
                        .first()
                        .map(|a| a.version.to_string())
                })
                .await;
                match newest {
                    Some(v) => {
                        log_event!(UPDATE_AVAILABLE);
                        self.publish(UpdatesState::Available, Some(v), None);
                    }
                    None => self.publish(UpdatesState::Checked, None, None),
                }
            }
            Err(code) => {
                lock(&self.inner.found).state = Some(CheckState::Failed);
                log_event!(UPDATE_CHECK_FAILED, error = code);
                self.publish(UpdatesState::Failed, None, Some(code.to_string()));
            }
        }
    }

    async fn check_once(&self, channel: lodestar_update::Channel) -> Result<(), &'static str> {
        let Some(bin) = self.bin() else {
            return Err("bin_unavailable");
        };
        let url = check::source(&self.inner.ctx.repository, channel).map_err(CheckError::code)?;
        let Some(body) = check::fetch(&*self.inner.fetch, url)
            .await
            .map_err(CheckError::code)?
        else {
            // Without keys no manifest was ever accepted.
            let (had_one, damaged) = match (self.inner.keys)() {
                Err(_) => (false, false),
                Ok(embedded) => {
                    let build = self.inner.ctx.build_channel.clone();
                    let kept = self.inner.unsaved.clone();
                    blocking(move || {
                        let embedded = crate::update::floor_for_build(&build, embedded, channel);
                        let loaded = kept.raise(trust_file::load(bin.dir(), &embedded, &[]));
                        if kept.any() {
                            save_trust(&kept, &bin, &loaded, loaded.state());
                        }
                        (loaded.had_manifest(channel), loaded.damaged())
                    })
                    .await
                }
            };
            let mut f = lock(&self.inner.found);
            let here = f
                .checked
                .as_ref()
                .is_some_and(|c| c.manifest.channel == channel);
            if had_one || damaged || here {
                // This channel has had a manifest, or that can't be told:
                // a failed check, and what the last one found stays,
                // unless it was another channel's.
                if !here {
                    f.checked = None;
                    f.envelope = None;
                    f.notices.clear();
                }
                f.trust_damaged = damaged;
                self.set_damaged(damaged);
                return Err(CheckError::Status(404).code());
            }
            // Nothing published for this channel yet.
            f.checked = None;
            f.envelope = None;
            f.notices.clear();
            f.trust_damaged = false;
            self.set_damaged(false);
            return Ok(());
        };
        let embedded = (self.inner.keys)().map_err(lodestar_update::Error::code)?;
        let now = (self.inner.clock)().max(0) as u64;
        let envelope = body.clone();
        let build_channel = self.inner.ctx.build_channel.clone();
        let kept = self.inner.unsaved.clone();
        let (checked, damaged) = blocking(move || {
            // No overlays on Windows: the floor is the embedded statements.
            let embedded = crate::update::floor_for_build(&build_channel, embedded, channel);
            let loaded = kept.raise(trust_file::load(bin.dir(), &embedded, &[]));
            let checked = lodestar_update::check(&body, channel, now, &embedded, loaded.state());
            // With no list accepted, the state itself is saved.
            let next = checked.as_ref().map_or(loaded.state(), |c| &c.next);
            save_trust(&kept, &bin, &loaded, next);
            (checked, loaded.damaged())
        })
        .await;
        self.set_damaged(damaged);
        let mut f = lock(&self.inner.found);
        f.trust_damaged = damaged;
        match checked {
            Ok(c) => {
                f.notices = c.notices.iter().map(|n| n.code().to_string()).collect();
                f.checked = Some(c);
                f.envelope = Some(envelope);
                Ok(())
            }
            Err(e) => {
                f.notices = e
                    .notice()
                    .map(|n| n.code().to_string())
                    .into_iter()
                    .collect();
                Err(e.code())
            }
        }
    }

    fn set_damaged(&self, damaged: bool) {
        let flag = &self.inner.damaged;
        flag.store(damaged, std::sync::atomic::Ordering::Relaxed);
    }

    /// Saves a check's times; kept in memory only when they can't be
    /// written, or when an unreadable file may hold a pause.
    fn save_check(&self, at: i64, next: i64, error: Option<String>) {
        let bin = self.bin();
        let mut state = lock(&self.inner.state);
        if !state.unreadable {
            let mut u = state.durable.clone();
            u.format = 1;
            (u.checked_at, u.next_check_at, u.error) = (Some(at), Some(next), error.clone());
            if self.write(bin.as_ref(), UPDATER_FILE, &u).is_ok() {
                state.durable = u;
                state.unsaved = None;
                return;
            }
        }
        state.unsaved = Some((at, next, error));
    }

    /// A durable write (acknowledged: a failed step is an error).
    fn write<T: Serialize>(
        &self,
        bin: Option<&Bin>,
        name: &'static str,
        value: &T,
    ) -> Result<(), UpdatesError> {
        let bin = bin.ok_or(UpdatesError::BinUnavailable)?;
        bin.write_acknowledged(name, value, &*self.inner.fault)
            .map_err(|e| {
                log_event!(
                    UPDATE_STATE_UNSAVED,
                    file = name,
                    error = lodestar_log::Error::io(&e)
                );
                UpdatesError::NotSaved
            })
    }

    /// The skipped versions; `None` when `skipped` can't be read.
    fn skipped(bin: Option<&Bin>) -> Option<Vec<Skip>> {
        let Some(bin) = bin else {
            return Some(vec![]);
        };
        Some(
            bin.read::<Vec<Skip>>(SKIPPED_FILE)
                .ok()?
                .unwrap_or_default(),
        )
    }

    /// Why this installation can't install itself, or `None` when it can:
    /// the MSI, through the update helper (PK-win-upd-2), from the checked
    /// data folder; the portable build through its own steps, with a
    /// private `<data>\bin` ([`super::portable::cannot_install`]). The one
    /// rule for Install now and automatic installs alike.
    fn incapable(&self, skipped_ok: bool) -> Option<Reason> {
        let ctx = &self.inner.ctx;
        if !skipped_ok {
            return Some(Reason::SkippedUnreadable);
        }
        if ctx.dev {
            return Some(Reason::DevBuild);
        }
        match ctx.kind {
            InstallKind::Msi => {}
            InstallKind::Unknown => return Some(Reason::Platform(NoArtifact::UnknownKind.code())),
            InstallKind::Portable => {
                let (Some(sys), Some(_)) = (&self.inner.portable, &self.inner.installer) else {
                    return Some(NOT_BUILT_YET);
                };
                let Some(bin) = self.bin() else {
                    return Some(Reason::Platform("bin_unavailable"));
                };
                return super::portable::cannot_install(&**sys, &ctx.data_dir, &bin)
                    .map(Reason::Platform)
                    .or_else(|| {
                        let flag = &self.inner.damaged;
                        let damaged = flag.load(std::sync::atomic::Ordering::Relaxed);
                        damaged.then_some(Reason::TrustDamaged)
                    })
                    .or_else(|| self.inner.unsaved.any().then_some(Reason::TrustNotSaved));
            }
        }
        if !ctx.checked_data {
            return Some(Reason::Platform("data_folder_unchecked"));
        }
        if self.inner.installer.is_none() {
            return Some(NOT_BUILT_YET);
        }
        None
    }

    /// Why Install isn't offered, or `None` when it is ([`Self::incapable`]).
    fn cannot_install(&self, skipped_ok: bool) -> Option<&'static str> {
        self.incapable(skipped_ok).map(Reason::code)
    }

    /// The policy's plan over the releases offered here.
    fn plan(&self, bin: Option<&Bin>, settings: &Updates, now: i64) -> policy::Plan {
        let paused_until = self.updater().paused_until;
        let history = Self::history(bin);
        let skipped = Notifier::skipped(bin);
        let incapable_now = self
            .incapable(skipped.is_some())
            .or_else(|| self.helper_busy());
        let found = lock(&self.inner.found);
        let Some(c) = found.checked.as_ref() else {
            return policy::Plan::default();
        };
        let ctx = &self.inner.ctx;
        let releases: Vec<Release> = c
            .manifest
            .releases
            .iter()
            .filter(|r| offered(r, ctx.target, ctx.kind))
            .cloned()
            .collect();
        let window = Window::parse(&settings.window).ok();
        let tz = self.inner.zone.0.clone();
        let window_from = move |t: i64| match window.map(|w| w.when(t, &tz)) {
            Some(When::Open { .. }) | None => t,
            Some(When::Opens(at)) => at,
        };
        let incapable = incapable_now.or_else(|| {
            (!self.way_back(c, &history)).then_some(Reason::Platform(ROLLBACK_UNAVAILABLE))
        });
        let skipped: Vec<String> = skipped
            .unwrap_or_default()
            .into_iter()
            .map(|s| s.version)
            .collect();
        policy::plan(&policy::Inputs {
            settings,
            releases: &releases,
            current: current(c, now),
            running: &ctx.running,
            skipped: &skipped,
            paused_until,
            held_in_process: self.held(),
            now,
            window_from: &window_from,
            incapable,
        })
    }

    /// Everything `GET /updates` reports.
    pub fn status(&self) -> UpdatesStatus {
        let settings = self.inner.settings.borrow().clone();
        let now = (self.inner.clock)();
        let ctx = &self.inner.ctx;
        let bin = self.bin();
        let (updater, check_unsaved, unreadable) = {
            let s = lock(&self.inner.state);
            (s.effective(), s.unsaved.is_some(), s.unreadable)
        };
        let plan = self.plan(bin.as_ref(), &settings, now);
        let cannot = self.cannot_install(Notifier::skipped(bin.as_ref()).is_some());
        let installing = lock(&self.inner.installing).clone();
        let found = lock(&self.inner.found);
        let mut notices = found.notices.clone();
        if let Some(n) = crate::settings::updates::moved_notice(ctx.channel_moved, settings.channel)
        {
            notices.push(n.into());
        }
        let revoked = self.signer_revoked(&found, &ctx.running);
        if revoked {
            notices.push(REVOKED_KEY.into());
        }
        if found.trust_damaged {
            notices.push(Notice::TrustDamaged.code().to_string());
        }
        if found.checked.as_ref().is_some_and(|c| !current(c, now)) {
            notices.push("manifest_lapsed".into());
        }
        if check_unsaved && bin.is_some() {
            notices.push("check_not_saved".into());
        }
        if unreadable {
            notices.push("updater_unreadable".into());
        }
        // The update helper's last answer, when it didn't install a newer
        // version (display only: this account can write that file too).
        // A blocked install (Windows wouldn't start the service; nothing
        // changed, and the helper tries again) has its own words, and so
        // does a refusal for owners it couldn't confirm (nothing ran).
        // Not after a rollback either: its own notice says what happened,
        // and `install_failed`'s would ask for the build that failed.
        let missed = super::msi::answer(&ctx.data_dir).filter(|a| {
            a.outcome != "installed"
                && a.outcome != "rolled_back"
                && crate::update::layout::parse_version(&a.version).is_some_and(|v| v > ctx.running)
        });
        // What Windows finishes at its next start: an update that's installed
        // while the old program still runs, or a rollback (until then the
        // service may be disabled, so the reader has to know).
        if let Some((_, _, code)) =
            super::msi::answer(&ctx.data_dir).and_then(|a| self.waits_for_windows(&a))
        {
            notices.push(code.into());
        }
        if let Some(a) = missed {
            // "Tries again" is true only while the request the helper will
            // retry is still there (Off or a pause takes it back).
            let retry = a.outcome == INSTALL_BLOCKED
                && pending_request(&ctx.data_dir).is_some_and(|r| r.answer_id() == a.id);
            notices.push(if retry && settings.mode == Mode::Off {
                // Already Off: the way to cancel is a switch to Off.
                INSTALL_BLOCKED_OFF.into()
            } else if retry {
                INSTALL_BLOCKED.into()
            } else if refused_for_owners(&a) {
                INSTALL_REFUSED_OWNERS.into()
            } else {
                "install_failed".into()
            });
        }
        let history = Notifier::history(bin.as_ref());
        if history.last().is_some_and(|h| h.result == "rolled_back") {
            notices.push("rolled_back".into());
        }
        if found
            .checked
            .as_ref()
            .is_some_and(|c| self.no_way_back(c, &history))
        {
            notices.push(ROLLBACK_UNAVAILABLE.into());
        }
        notices.sort();
        notices.dedup();
        let releases = found
            .checked
            .as_ref()
            .map(|c| release_infos(&plan, &c.manifest.releases))
            .unwrap_or_default();
        let withdrawn = found.checked.as_ref().is_some_and(|c| {
            c.manifest
                .releases
                .iter()
                .any(|r| r.version == ctx.running && r.withdrawn)
        });
        let next_window_at =
            Window::parse(&settings.window)
                .ok()
                .map(|w| match w.when(now, &self.inner.zone.0) {
                    When::Open { .. } => now,
                    When::Opens(at) => at,
                });
        UpdatesStatus {
            unavailable: None,
            status: CheckStatus {
                state: found.state.unwrap_or(CheckState::Idle),
                checked_at: updater.checked_at,
                next_check_at: updater.next_check_at.filter(|_| settings.mode != Mode::Off),
                error: updater.error.clone(),
            },
            running: Running {
                version: ctx.running.to_string(),
                channel: settings.channel.update().name().into(),
                image_version: None,
                overlay: false,
                revoked_key: revoked,
                withdrawn,
            },
            capability: Capability {
                can_install: cannot.is_none(),
                reason: cannot.map(str::to_string),
            },
            policy: Policy {
                mode: mode_name(settings.mode).into(),
                level: level_name(settings.level).into(),
                security_fixes: settings.security_effective(),
                wait_days: settings.wait_days,
                window: settings.window.clone(),
                window_zone: self.inner.zone.1.clone(),
                next_window_at,
                paused_until: updater.paused_until.filter(|&p| p > now),
                held_in_process: self.held(),
                allow_reindex: settings.allow_reindex,
            },
            releases,
            pending: None,
            installing: installing.map(|(v, when)| lodestar_api::updates::Installing {
                version: v.to_string(),
                when,
            }),
            rollback: self.rollback_info(&found),
            notices,
            history,
        }
    }

    /// `POST /updates/install` (the MSI): checks Install now's rules as
    /// the engine does, then downloads the MSI and hands it to the update
    /// helper in the background, answering at once. Only `when: now`:
    /// installing a chosen version at the next window isn't built on
    /// Windows yet (automatic installs are).
    pub async fn install_request(
        &self,
        version: String,
        when: InstallWhen,
        confirm_manual: bool,
    ) -> Result<UpdatesStatus, UpdatesError> {
        let v =
            crate::update::layout::parse_version(&version).ok_or(UpdatesError::UnknownVersion)?;
        // Read when Install now is asked for: a switch to Off from here on
        // takes the request back.
        let epoch = self
            .inner
            .withdrawals
            .load(std::sync::atomic::Ordering::SeqCst);
        let n = self.clone();
        let cannot = blocking(move || {
            let bin = n.bin();
            n.cannot_install(Notifier::skipped(bin.as_ref()).is_some())
        })
        .await;
        if let Some(reason) = cannot {
            return Err(UpdatesError::InstallUnavailable(reason));
        }
        if when == InstallWhen::Window {
            return Err(UpdatesError::InstallUnavailable(NOT_BUILT_YET.code()));
        }
        // One at a time, and never during a check.
        let Ok(one) = self.inner.checking.clone().try_lock_owned() else {
            return Err(UpdatesError::InstallUnavailable("busy"));
        };
        // Nor while the helper has yet to answer the request this process
        // last started it for, or waits for Windows to restart.
        let n = self.clone();
        if blocking(move || n.handed_unanswered() || n.awaits_windows()).await {
            return Err(UpdatesError::InstallUnavailable("busy"));
        }
        let (n, w) = (self.clone(), v.clone());
        let (pins, envelope, channel) = blocking(move || {
            // Again now that no check runs: the last one may have changed it.
            match n.cannot_install(Notifier::skipped(n.bin().as_ref()).is_some()) {
                Some(reason) => Err(UpdatesError::InstallUnavailable(reason)),
                None => n.may_install(&w, confirm_manual),
            }
        })
        .await?;
        *lock(&self.inner.installing) = Some((v.clone(), InstallWhen::Now));
        let n = self.clone();
        tokio::spawn(async move {
            n.run_install(one, v, pins, envelope, channel, epoch, false)
                .await;
        });
        let n = self.clone();
        Ok(blocking(move || n.status()).await)
    }

    /// Install now's rules (the policy's, with nothing incapable: the
    /// MSI can install), the manual steps' confirmation, and the pins from
    /// a current manifest: the update's, and for the MSI the running
    /// version's when the helper may not keep it ([`InstallPins`]).
    fn may_install(
        &self,
        v: &Version,
        confirm_manual: bool,
    ) -> Result<(InstallPins, Vec<u8>, lodestar_update::Channel), UpdatesError> {
        let settings = self.inner.settings.borrow().clone();
        let now = (self.inner.clock)();
        let bin = self.bin();
        let skipped: Vec<String> = Notifier::skipped(bin.as_ref())
            .ok_or(UpdatesError::InstallUnavailable(
                Reason::SkippedUnreadable.code(),
            ))?
            .into_iter()
            .map(|s| s.version)
            .collect();
        let paused_until = self.updater().paused_until;
        let ctx = &self.inner.ctx;
        let found = lock(&self.inner.found);
        let (Some(c), Some(envelope)) = (found.checked.as_ref(), found.envelope.as_ref()) else {
            return Err(UpdatesError::UnknownVersion);
        };
        let releases: Vec<Release> = c
            .manifest
            .releases
            .iter()
            .filter(|r| offered(r, ctx.target, ctx.kind))
            .cloned()
            .collect();
        let window_from = |t: i64| t;
        let inputs = policy::Inputs {
            settings: &settings,
            releases: &releases,
            current: current(c, now),
            running: &ctx.running,
            skipped: &skipped,
            paused_until,
            held_in_process: false,
            now,
            window_from: &window_from,
            incapable: None,
        };
        policy::install_now(&inputs, v).map_err(|r| match r {
            policy::Refusal::UnknownVersion => UpdatesError::UnknownVersion,
            policy::Refusal::Skipped => UpdatesError::VersionSkipped,
            policy::Refusal::NotCandidate => UpdatesError::InstallUnavailable("not_candidate"),
            policy::Refusal::Incapable(reason) => UpdatesError::InstallUnavailable(reason.code()),
            policy::Refusal::NotCurrent => UpdatesError::InstallUnavailable("not_current"),
            policy::Refusal::UpgradePath => UpdatesError::InstallUnavailable("upgrade_path"),
        })?;
        let manual = releases.iter().any(|r| r.version == *v && r.manual_steps);
        if manual && !confirm_manual {
            return Err(UpdatesError::ManualConfirmationRequired);
        }
        let target = ctx.target.ok_or(UpdatesError::InstallUnavailable(
            NoArtifact::NoTarget.code(),
        ))?;
        let kind = match ctx.kind {
            InstallKind::Portable => ArtifactKind::Portable,
            _ => ArtifactKind::Msi,
        };
        let pin = lodestar_update::install(c, v, target, kind)
            .map_err(|e| UpdatesError::InstallUnavailable(e.code()))?;
        let running = match kind {
            ArtifactKind::Msi => self.running_pin(c, bin.as_ref()),
            _ => None,
        };
        Ok((
            InstallPins {
                pin,
                running,
                signer: c.manifest.signer.id(),
            },
            envelope.clone(),
            c.manifest.channel,
        ))
    }

    /// The running version's MSI pin from `c`, for the helper to keep so a
    /// rollback can reinstall it, unless the helper keeps it already
    /// ([`Self::kept`]). `None` too when the signed list has no MSI for it
    /// (unlisted, withdrawn, past the releases it carries forward, or
    /// another target).
    fn running_pin(&self, c: &Checked, bin: Option<&Bin>) -> Option<lodestar_update::Pin> {
        let ctx = &self.inner.ctx;
        if self.kept(&Self::history(bin)) {
            return None;
        }
        lodestar_update::install(c, &ctx.running, ctx.target?, ArtifactKind::Msi).ok()
    }

    /// Whether the helper keeps the running version's MSI: [`helper_keeps`]
    /// from the history, unless the helper's last answer refused an
    /// automatic install for having no way back. Then it isn't kept,
    /// whatever the history says, and the next install fetches it, so a
    /// wrong guess costs one refused attempt, never a loop of them. The
    /// answer is display only (this account can write it), and here it can
    /// only add a download.
    fn kept(&self, history: &[HistoryEntry]) -> bool {
        helper_keeps(history, &self.inner.ctx.running)
            && !super::msi::answer(&self.inner.ctx.data_dir).is_some_and(|a| {
                a.outcome == "refused" && a.code.as_deref() == Some(ROLLBACK_UNAVAILABLE)
            })
    }

    /// Whether a failed install here could be rolled back: always for the
    /// portable build (the old program is renamed back); for the MSI when
    /// the helper keeps the running version's MSI ([`Self::kept`]) or the
    /// signed list has one to fetch.
    fn way_back(&self, c: &Checked, history: &[HistoryEntry]) -> bool {
        let ctx = &self.inner.ctx;
        ctx.kind != InstallKind::Msi
            || self.kept(history)
            || ctx.target.is_some_and(|t| {
                lodestar_update::install(c, &ctx.running, t, ArtifactKind::Msi).is_ok()
            })
    }

    /// A pause failed to save and holds automatic installs.
    fn held(&self) -> bool {
        self.inner.held.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Whether an MSI update is offered that the helper couldn't roll
    /// back: a newer release with an MSI for this target, while
    /// `history.json` doesn't show the running version kept and the signed
    /// list has no MSI for it to download ([`ROLLBACK_UNAVAILABLE`]).
    fn no_way_back(&self, c: &Checked, history: &[HistoryEntry]) -> bool {
        let ctx = &self.inner.ctx;
        let Some(target) = ctx.target else {
            return false;
        };
        ctx.kind == InstallKind::Msi
            && c.manifest.releases.iter().any(|r| {
                r.version > ctx.running
                    && !r.withdrawn
                    && lodestar_update::install(c, &r.version, target, ArtifactKind::Msi).is_ok()
            })
            && !self.way_back(c, history)
    }

    /// An automatic install of `v`, due now, holding the one-check lock:
    /// Install now's rules with nothing confirmed (a release with manual
    /// steps is refused here too, whatever the policy said), then
    /// [`Self::run_install`] as unattended. Whatever happens, `v` isn't
    /// tried again before the next check, unless the service's stop cut
    /// it short.
    /// `epoch` is the withdrawals read before the plan last said `v` is
    /// due: a switch to Off or a pause since takes its request back.
    async fn run_auto(&self, one: tokio::sync::OwnedMutexGuard<()>, v: Version, epoch: u64) {
        *lock(&self.inner.installing) = Some((v.clone(), InstallWhen::Window));
        let (n, w) = (self.clone(), v.clone());
        match blocking(move || n.may_install(&w, false)).await {
            Ok((pins, envelope, channel)) => {
                self.run_install(one, v, pins, envelope, channel, epoch, true)
                    .await;
            }
            Err(e) => {
                *lock(&self.inner.installing) = None;
                *lock(&self.inner.failed) = Some(v.clone());
                let code = match e {
                    UpdatesError::ManualConfirmationRequired => "manual_steps",
                    UpdatesError::VersionSkipped => "version_skipped",
                    UpdatesError::InstallUnavailable(r) => r,
                    _ => "unknown_version",
                };
                log_event!(UPDATE_INSTALL_FAILED, error = code);
                self.publish(
                    UpdatesState::Failed,
                    Some(v.to_string()),
                    Some(code.to_string()),
                );
            }
        }
    }

    /// The background half of an install, holding the one-check lock: its
    /// events, and on failure the log line and the `failed` event. An
    /// automatic one (`unattended`) that the service's stop cut short is
    /// logged as stopped and publishes nothing.
    #[allow(clippy::too_many_arguments)]
    async fn run_install(
        &self,
        _one: tokio::sync::OwnedMutexGuard<()>,
        v: Version,
        pins: InstallPins,
        envelope: Vec<u8>,
        channel: lodestar_update::Channel,
        epoch: u64,
        unattended: bool,
    ) {
        let result = self
            .install_steps(&v, &pins, envelope, channel, epoch, unattended)
            .await;
        if result == Err(STOPPING) {
            // Not a failure of this version: it's tried again at a later
            // window. Logged before `installing` clears, so a test that
            // waits on that sees the line.
            log_event!(UPDATE_INSTALL_STOPPED);
            *lock(&self.inner.installing) = None;
            return;
        }
        if unattended {
            *lock(&self.inner.failed) = Some(v.clone());
        }
        *lock(&self.inner.installing) = None;
        match result {
            // The helper stops this service: what follows is the MSI's.
            Ok(()) => {
                // The MSI's was published at the helper's start.
                if self.inner.ctx.kind != InstallKind::Msi {
                    self.publish(UpdatesState::Installing, Some(v.to_string()), None);
                }
                self.await_answer();
            }
            Err(code) => {
                log_event!(UPDATE_INSTALL_FAILED, error = code);
                self.publish(
                    UpdatesState::Failed,
                    Some(v.to_string()),
                    Some(code.to_string()),
                );
            }
        }
    }

    /// Downloads the MSI to `<data>\bin` (verified against the pin), hands
    /// it to the helper in `<data>\updates\` and starts the helper's task.
    /// The running version's MSI goes with it when there's a pin for it: a
    /// failed download of that one doesn't stop the install, and the
    /// helper says in the Event Log that there's no way back.
    /// The service has no other rights: the helper trusts none of this.
    ///
    /// An automatic install (`unattended`) differs in four ways: an MSI
    /// goes ahead only with a way back (the running version's MSI kept by
    /// the helper, or downloaded now, else `rollback_unavailable`), and
    /// its request says it's unattended so the helper refuses it too
    /// without one; the service's stop abandons its downloads, and takes
    /// its request back if it comes before the helper starts (`stopping`).
    async fn install_steps(
        &self,
        v: &Version,
        pins: &InstallPins,
        envelope: Vec<u8>,
        channel: lodestar_update::Channel,
        epoch: u64,
        unattended: bool,
    ) -> Result<(), &'static str> {
        let pin = &pins.pin;
        let installer = self.inner.installer.as_ref().ok_or(NOT_BUILT_YET.code())?;
        let bin = self.bin().ok_or("bin_unavailable")?;
        let msi = self.inner.ctx.kind == InstallKind::Msi;
        if unattended && msi && pins.running.is_none() {
            let n = self.clone();
            if !blocking(move || n.kept(&Notifier::history(n.bin().as_ref()))).await {
                return Err(ROLLBACK_UNAVAILABLE);
            }
        }
        // First, as each download removes every `.part` it finds: set aside
        // under a name the next one leaves alone.
        let keep = match &pins.running {
            Some(running) => {
                let aside = keep_path(&bin);
                let _ = std::fs::remove_file(&aside);
                let got = self
                    .unless_stopped(
                        unattended,
                        crate::update::download::download(
                            &*installer.source,
                            &bin,
                            running,
                            &mut |_| {},
                        ),
                    )
                    .await?;
                let kept = got
                    .ok()
                    .and_then(|part| {
                        crate::update::layout::rename_retrying(&part, &aside)
                            .map_err(|_| {
                                let _ = std::fs::remove_file(&part);
                            })
                            .ok()
                    })
                    .map(|()| (aside, running.version.clone()));
                // Unattended, no way back means no install: tried again
                // after the next check.
                if unattended && kept.is_none() {
                    return Err(ROLLBACK_UNAVAILABLE);
                }
                kept
            }
            None => None,
        };
        // Nothing to hand over: the set-aside MSI goes too.
        let drop_keep = |keep: &Option<(PathBuf, Version)>| {
            if let Some((aside, _)) = keep {
                let _ = std::fs::remove_file(aside);
            }
        };
        (self.inner.publish)(UpdatesEvent {
            state: UpdatesState::Downloading,
            version: Some(v.to_string()),
            bytes_done: Some(0),
            bytes_total: Some(pin.size),
            error: None,
        });
        let downloaded = self
            .unless_stopped(
                unattended,
                crate::update::download::download(&*installer.source, &bin, pin, &mut |_| {}),
            )
            .await
            .inspect_err(|_| drop_keep(&keep))?;
        let part = downloaded.map_err(|e| {
            drop_keep(&keep);
            e.code()
        })?;
        if let (InstallKind::Portable, Some(sys)) = (self.inner.ctx.kind, &self.inner.portable) {
            #[cfg(test)]
            if let Some(f) = lock(&self.inner.before_start).as_ref() {
                f();
            }
            if unattended && self.stopping() {
                return Err(STOPPING);
            }
            // Updates went Off or a pause started during the download: the
            // program isn't touched (as the MSI path takes its request back).
            if unattended
                && self
                    .inner
                    .withdrawals
                    .load(std::sync::atomic::Ordering::SeqCst)
                    != epoch
            {
                return Err("withdrawn");
            }
            // The new program in place, then this run restarts into it
            // (Restart now's relaunch), or the old one goes back.
            let (sys, data, pin) = (sys.clone(), self.inner.ctx.data_dir.clone(), pin.clone());
            let db = self.inner.ctx.db.clone();
            let signed = super::signer::Signer {
                version: pin.version.to_string(),
                sha256: pin.sha256.to_hex(),
                key: pins.signer.clone(),
            };
            let running = self.inner.ctx.running.clone();
            return blocking(move || {
                use super::signer::{SIGNERS, read, with};
                // Best effort, for a notice: no install waits on it.
                let record = with(read(&bin.path(SIGNERS)), &running, signed);
                let _ = bin.write(SIGNERS, &record);
                super::portable::install(&*sys, &data, &db, &bin, &part, &pin)?;
                sys.restart().map_err(|_| {
                    super::portable::abandon(&*sys, &data);
                    "restart_unavailable"
                })
            })
            .await;
        }
        // The hand-over removes the helper's last answer: recorded first.
        let n = self.clone();
        blocking(move || n.look()).await;
        let (data, w) = (self.inner.ctx.data_dir.clone(), v.clone());
        let aside = keep.as_ref().map(|(aside, _)| aside.clone());
        let id = blocking(move || {
            super::msi::hand_over(&data, &part, keep, &envelope, &w, channel, unattended)
        })
        .await
        .map_err(|e| {
            // A hand-over that stopped before placing it leaves the
            // set-aside MSI in `bin`: it goes too.
            if let Some(aside) = &aside {
                let _ = std::fs::remove_file(aside);
            }
            log_event!(
                UPDATE_STATE_UNSAVED,
                file = super::msi::REQUEST,
                error = lodestar_log::Error::io(&e)
            );
            "handover_failed"
        })?;
        // Updates went Off or a pause started while this install ran: the
        // request is taken back rather than left for the helper.
        if self
            .inner
            .withdrawals
            .load(std::sync::atomic::Ordering::SeqCst)
            != epoch
        {
            let n = self.clone();
            blocking(move || n.remove_request()).await;
            return Err("withdrawn");
        }
        #[cfg(test)]
        if let Some(f) = lock(&self.inner.before_start).as_ref() {
            f();
        }
        // The service is stopping: an automatic install's request is taken
        // back too, and made again at a later window. (Install now's stays,
        // for the helper's next run.)
        if unattended && self.stopping() {
            let n = self.clone();
            blocking(move || n.remove_request()).await;
            return Err(STOPPING);
        }
        let step = (UpdatesState::Installing, v.to_string());
        if !self.start_helper(installer, step, id, v.clone()) {
            // An automatic install's request isn't left for the helper's
            // boot run, which could act on it outside the window; it's made
            // again after the next check. (Install now's stays, as before.)
            if unattended {
                let n = self.clone();
                blocking(move || n.remove_request()).await;
            }
            return Err("helper_unavailable");
        }
        Ok(())
    }

    /// Starts the helper for request `id` and publishes the `step` it's at.
    /// The helper may answer before its start returns: that answer is told
    /// after the step, or the page would stay at it. `false` when it didn't
    /// start, with nothing published.
    fn start_helper(
        &self,
        installer: &super::msi::Installer,
        step: (UpdatesState, String),
        id: String,
        version: Version,
    ) -> bool {
        use std::sync::atomic::Ordering::SeqCst;
        self.inner.starting.store(true, SeqCst);
        let started = (installer.start)().is_ok();
        if started {
            self.publish(step.0, Some(step.1), None);
        }
        // Before `handed`, whose answer is told by the first to see it.
        self.inner.starting.store(false, SeqCst);
        if started {
            *lock(&self.inner.handed) = Some(Handed {
                id,
                version,
                at: (self.inner.clock)(),
            });
        }
        started
    }

    /// What a manual Roll back would roll back, from the helper's copy of
    /// its plan ([`super::msi::PLAN`]), or why it can't now: the
    /// `rollback_unavailable` reasons. The copy is display only (this
    /// account can write it): it decides what's offered, never what's
    /// done. The helper decides from staging alone, and refuses what it
    /// wouldn't do. MSI installs only; the portable build's Roll back
    /// isn't built (`not_built_yet`).
    fn rollback_target(&self) -> Result<super::msi::PlanCopy, &'static str> {
        use super::rollback::MARKER;
        let ctx = &self.inner.ctx;
        if ctx.kind != InstallKind::Msi || self.inner.installer.is_none() {
            return Err(NOT_BUILT_YET.code());
        }
        // An install handed over, or one being downloaded, or a rollback
        // under way (its marker, which the helper leaves until it's done).
        let marker = ctx.data_dir.join("bin").join(MARKER);
        if self.helper_busy().is_some()
            || lock(&self.inner.installing).is_some()
            || std::fs::symlink_metadata(marker).is_ok()
        {
            return Err("busy");
        }
        plan_copy(&ctx.data_dir, &ctx.db, &ctx.running)
    }

    /// `rollback` in `GET /updates`: whether Roll back is offered now, why
    /// not, where it goes, and what it would lose.
    fn rollback_info(&self, found: &Found) -> RollbackInfo {
        let target = self.rollback_target();
        let reason = match &target {
            // A check or an install holds the lock: it waits for that.
            Ok(_) if self.inner.checking.try_lock().is_err() => Some("busy"),
            Ok(_) => None,
            Err(r) => Some(*r),
        };
        let copy = target.ok();
        RollbackInfo {
            available: reason.is_none(),
            reason: reason.map(str::to_string),
            to_version: copy.as_ref().map(|c| c.from.clone()),
            lost_torrents: copy.as_ref().and_then(|c| self.lost_torrents(c)),
            restores_store: copy.as_ref().map(|c| c.snapshot.is_some()),
            revoked_key: copy
                .and_then(|c| crate::update::layout::parse_version(&c.from))
                .is_some_and(|v| self.signer_revoked(found, &v)),
        }
    }

    /// Whether the key that signed `version`'s installed file was rotated
    /// out later, by its record ([`super::signer`]). For a notice: nothing
    /// decides an install or a rollback from it.
    fn signer_revoked(&self, found: &Found, version: &Version) -> bool {
        use super::signer::{SIGNERS, Trust, published, read};
        let ctx = &self.inner.ctx;
        let bin = ctx.data_dir.join("bin");
        let (record, kind) = match ctx.kind {
            InstallKind::Msi => (published(&ctx.data_dir), ArtifactKind::Msi),
            InstallKind::Portable => (read(&bin.join(SIGNERS)), ArtifactKind::Portable),
            InstallKind::Unknown => return false,
        };
        let Some(entry) = record.as_ref().and_then(|r| r.of(version)) else {
            return false;
        };
        let mut trust = lock(&self.inner.trust);
        if trust.is_none() {
            *trust = (self.inner.keys)()
                .ok()
                .and_then(|embedded| Trust::load(&bin, &embedded));
        }
        let list = found.checked.as_ref().map(|c| &c.manifest);
        trust
            .as_ref()
            .is_some_and(|t| t.distrusts(entry, list, ctx.target, kind))
    }

    /// The torrents a Roll back that restores the snapshot would lose:
    /// those stored since it was taken (the live store's ids above the
    /// snapshot's highest). `None` when the store is kept, or it can't be
    /// counted (the snapshot in use, either file unreadable). The snapshot
    /// is opened immutable, read-only: nothing is written beside it, so the
    /// helper's scrub, hash and rename find it as it was. Reused for
    /// [`LOST_FOR`].
    fn lost_torrents(&self, copy: &super::msi::PlanCopy) -> Option<u64> {
        let name = copy.snapshot.as_ref()?;
        if let Some((n, at, lost)) = lock(&self.inner.lost).as_ref()
            && n == name
            && at.elapsed() < LOST_FOR
        {
            return *lost;
        }
        let db = &self.inner.ctx.db;
        let lost = count_lost(db, &db.with_file_name(name));
        *lock(&self.inner.lost) = Some((name.clone(), Instant::now(), lost));
        lost
    }

    /// `POST /updates/rollback` (the MSI): checks Roll back is offered,
    /// takes the one-check lock (nothing checks or installs before the
    /// helper stops this service), checks again, then writes the
    /// `rollback` request in `<data>\updates\` and starts the helper's
    /// task. The helper stops the service and runs the rollback; the
    /// previous version answers after it.
    pub async fn rollback_request(&self) -> Result<UpdatesStatus, UpdatesError> {
        let n = self.clone();
        blocking(move || n.rollback_target())
            .await
            .map_err(UpdatesError::RollbackUnavailable)?;
        let Ok(_one) = self.inner.checking.clone().try_lock_owned() else {
            return Err(UpdatesError::RollbackUnavailable("busy"));
        };
        // Again with the lock held: an install may have handed over since.
        let n = self.clone();
        let copy = blocking(move || n.rollback_target())
            .await
            .map_err(UpdatesError::RollbackUnavailable)?;
        let installer = self
            .inner
            .installer
            .as_ref()
            .ok_or(UpdatesError::RollbackUnavailable(NOT_BUILT_YET.code()))?;
        // The request removes the helper's last answer: recorded first.
        let n = self.clone();
        blocking(move || n.look()).await;
        let data = self.inner.ctx.data_dir.clone();
        let running = self.inner.ctx.running.clone();
        let channel = self.inner.settings.borrow().channel.update();
        let request = blocking(move || super::msi::request_rollback(&data, &running, channel))
            .await
            .map_err(|e| {
                log_event!(
                    UPDATE_STATE_UNSAVED,
                    file = super::msi::REQUEST,
                    error = lodestar_log::Error::io(&e)
                );
                UpdatesError::RollbackUnavailable("io")
            })?;
        let step = (UpdatesState::Restarting, copy.from);
        let running = self.inner.ctx.running.clone();
        if !self.start_helper(installer, step, request.answer_id(), running) {
            // Not left for the helper's boot run: Roll back is asked for
            // now or not at all.
            let n = self.clone();
            blocking(move || n.remove_request()).await;
            return Err(UpdatesError::RollbackUnavailable("helper_unavailable"));
        }
        self.await_answer();
        let n = self.clone();
        Ok(blocking(move || n.status()).await)
    }

    /// Until the helper answers: a refusal is published at once
    /// ([`Self::handed_unanswered`]), not at the next status. A run that goes
    /// ahead stops this service, and the task with it.
    fn await_answer(&self) {
        // Without a runtime (a test's), the next status asks.
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let n = self.clone();
        runtime.spawn(async move {
            let mut every = tokio::time::interval(ANSWER_EVERY);
            loop {
                every.tick().await;
                let w = n.clone();
                if !blocking(move || w.handed_unanswered()).await {
                    break;
                }
            }
        });
    }

    /// The service's stop has been sent.
    fn stopping(&self) -> bool {
        lock(&self.inner.stop).as_ref().is_some_and(|r| *r.borrow())
    }

    /// `f`, given up for [`STOPPING`] once the service's stop is sent when
    /// it's for an automatic install (`unattended`); Install now's runs to
    /// its end.
    async fn unless_stopped<T>(
        &self,
        unattended: bool,
        f: impl std::future::Future<Output = T>,
    ) -> Result<T, &'static str> {
        let stop = lock(&self.inner.stop).clone();
        let Some(mut stop) = stop.filter(|_| unattended) else {
            return Ok(f.await);
        };
        tokio::select! {
            biased;
            _ = stop.wait_for(|s| *s) => Err(STOPPING),
            v = f => Ok(v),
        }
    }

    /// `POST /updates/skip`: hides a version a check found, as on Unix
    /// (`skipped`, reason `user`); acknowledged only once it's durable.
    pub fn skip(&self, version: &str) -> Result<UpdatesStatus, UpdatesError> {
        let known = lock(&self.inner.found).checked.as_ref().is_some_and(|c| {
            c.manifest
                .releases
                .iter()
                .any(|r| r.version.to_string() == version)
        });
        if !known {
            return Err(UpdatesError::UnknownVersion);
        }
        let bin = self.bin().ok_or(UpdatesError::BinUnavailable)?;
        {
            let _state = lock(&self.inner.state);
            // An unreadable list is damage: nothing is written over it.
            let mut list = Notifier::skipped(Some(&bin))
                .ok_or_else(|| UpdatesError::Internal("skipped is unreadable".into()))?;
            if !list.iter().any(|s| s.version == version) {
                list.push(Skip {
                    version: version.to_string(),
                    reason: "user".into(),
                });
                trim(&mut list);
                self.write(Some(&bin), SKIPPED_FILE, &list)?;
            }
        }
        Ok(self.status())
    }

    /// `POST /updates/pause`: `days` 0 resumes. Acknowledged only once
    /// it's durable; a saved one replaces an unreadable file. A pause that
    /// can't be saved holds automatic installs in this process instead
    /// (and takes a waiting request back, as a saved one does); a resume
    /// that can't be saved leaves the pause and any hold as they were.
    pub fn pause(&self, days: u32) -> Result<UpdatesStatus, UpdatesError> {
        use std::sync::atomic::Ordering::SeqCst;
        let now = (self.inner.clock)();
        let bin = self.bin();
        let saved = {
            let mut state = lock(&self.inner.state);
            let mut u = state.durable.clone();
            u.format = 1;
            u.paused_until = (days > 0).then(|| now + i64::from(days) * 86_400);
            let saved = self.write(bin.as_ref(), UPDATER_FILE, &u);
            if saved.is_ok() {
                state.durable = u;
                state.unreadable = false;
                self.inner.held.store(false, SeqCst);
            } else if days > 0 {
                // Held whether or not `bin` opened, as on Unix: else
                // automatic installs could resume once it opens.
                self.inner.held.store(true, SeqCst);
            }
            saved
        };
        if days > 0 && (saved.is_ok() || self.held()) {
            self.withdraw();
        }
        saved?;
        Ok(self.status())
    }
}

/// The MSI's download (through `download`) and helper start, on Windows.
#[cfg(windows)]
fn installer(download: crate::update::download::Guarded) -> Option<super::msi::Installer> {
    Some(super::msi::Installer::system(download))
}

#[cfg(not(windows))]
fn installer(_download: crate::update::download::Guarded) -> Option<super::msi::Installer> {
    None
}

/// The portable build's install on Windows (used only for that kind).
#[cfg(windows)]
fn portable() -> Option<Portable> {
    Some(Arc::new(super::portable::System))
}

#[cfg(not(windows))]
fn portable() -> Option<Portable> {
    None
}

/// The releases as `/updates` lists them, in the policy's order. This
/// and the three below mirror `engine.rs`'s, which is Unix-only; a
/// follow-up moves them to a module both share.
fn release_infos(plan: &policy::Plan, releases: &[Release]) -> Vec<ReleaseInfo> {
    plan.releases
        .iter()
        .filter_map(|a| {
            let r = releases.iter().find(|r| r.version == a.version)?;
            Some(ReleaseInfo {
                version: r.version.to_string(),
                date: r.date as i64,
                level: match r.level {
                    lodestar_update::doc::Level::Fix => "fix",
                    lodestar_update::doc::Level::Feature => "feature",
                    lodestar_update::doc::Level::Major => "major",
                }
                .into(),
                security: r.security,
                manual_steps: r.manual_steps,
                migrates: r.migrates,
                reindex: r.reindex,
                reindex_bytes: r.reindex_bytes,
                notes: r.notes.clone(),
                notes_url: r.notes_url.clone(),
                eligible: a.eligible,
                blocked_by: a.blocked_by.iter().map(blocked).collect(),
                installs_at: a.installs_at,
            })
        })
        .collect()
}

fn blocked(b: &Block) -> Blocked {
    let (code, until, via, reason) = match b {
        Block::Mode => ("mode", None, None, None),
        Block::Level => ("level", None, None, None),
        Block::ManualSteps => ("manual_steps", None, None, None),
        Block::Reindex => ("reindex", None, None, None),
        Block::Wait { until } => ("wait", Some(*until), None, None),
        Block::Paused { until } => ("paused", Some(*until), None, None),
        Block::Held => ("held", None, None, None),
        Block::NotCurrent => ("not_current", None, None, None),
        Block::UpgradePath { via } => ("upgrade_path", None, via.clone(), None),
        Block::Capability { reason } => ("capability", None, None, Some(reason.code().into())),
    };
    Blocked {
        code: code.into(),
        until,
        via,
        reason,
    }
}

fn mode_name(m: Mode) -> &'static str {
    match m {
        Mode::Off => "off",
        Mode::Notify => "notify",
        Mode::Auto => "auto",
        Mode::Image => "image",
    }
}

fn level_name(l: Level) -> &'static str {
    match l {
        Level::Fixes => "fixes",
        Level::Features => "features",
        Level::All => "all",
    }
}

/// Current when it was checked, and not expired since.
fn current(c: &Checked, now: i64) -> bool {
    c.current && (now.max(0) as u64) < c.expires
}

/// A random minute within the hour after the 6 hours.
fn jitter() -> i64 {
    let mut b = [0u8; 2];
    let _ = getrandom::fill(&mut b);
    i64::from(u16::from_le_bytes(b) % 3600)
}

async fn sleep(d: Option<Duration>) {
    match d {
        Some(d) => tokio::time::sleep(d).await,
        None => std::future::pending().await,
    }
}

/// Runs `f` on the blocking pool (file I/O under `<data>\bin`).
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    match tokio::task::spawn_blocking(f).await {
        Ok(v) => v,
        Err(e) => std::panic::resume_unwind(e.into_panic()),
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl UpdatesApi for Notifier {
    fn status(&self) -> BoxFuture<'_, UpdatesStatus> {
        let n = self.clone();
        Box::pin(blocking(move || {
            n.look();
            n.status()
        }))
    }

    fn check(&self) -> BoxFuture<'_, Result<UpdatesStatus, UpdatesError>> {
        Box::pin(self.check_now())
    }

    fn install(
        &self,
        version: String,
        when: InstallWhen,
        confirm_manual: bool,
    ) -> BoxFuture<'_, Result<UpdatesStatus, UpdatesError>> {
        Box::pin(self.install_request(version, when, confirm_manual))
    }

    fn skip(&self, version: String) -> BoxFuture<'_, Result<UpdatesStatus, UpdatesError>> {
        let n = self.clone();
        Box::pin(blocking(move || n.skip(&version)))
    }

    fn pause(&self, days: u32) -> BoxFuture<'_, Result<UpdatesStatus, UpdatesError>> {
        let n = self.clone();
        Box::pin(blocking(move || n.pause(days)))
    }

    fn clear_history(&self) -> BoxFuture<'_, Result<UpdatesStatus, UpdatesError>> {
        let n = self.clone();
        Box::pin(blocking(move || n.clear_history()))
    }

    fn rollback(&self) -> BoxFuture<'_, Result<UpdatesStatus, UpdatesError>> {
        Box::pin(self.rollback_request())
    }
}

#[cfg(test)]
mod tests {
    use lodestar_update::Channel;
    use lodestar_update::testing::{TestTrust, bytes, envelope, manifest, release};
    use serde_json::{Value, json};

    use super::*;
    use crate::update::check::tests::Fake;

    /// The MSI's download takes the route the installer is given: an
    /// interface route, even with the interface up, refuses the download
    /// on Windows before anything goes out.
    #[cfg(windows)]
    #[tokio::test]
    async fn the_installer_downloads_through_its_route() {
        use lodestar_network_policy::iface::{Interface, Link};
        let iface = Interface::parse("wg0").unwrap();
        let route = crate::update::route::UpdateRoute::interface(iface, |_| {
            Ok(Link {
                index: Some(7),
                addrs: vec![std::net::IpAddr::V4(std::net::Ipv4Addr::new(10, 2, 0, 2))],
            })
        });
        let download = crate::update::download::Guarded::new(route);
        let installer = installer(download).expect("an installer on Windows");
        let url = reqwest::Url::parse(STABLE).unwrap();
        assert_eq!(
            installer.source.open(&url).await.err(),
            Some(crate::update::check::CheckError::RouteDown)
        );
    }

    const NOW: i64 = 1_800_000_000;
    const STABLE: &str =
        "https://github.com/dvortsis/lodestar-v2/releases/download/update-manifest/stable.json";
    const WIN: Option<Target> = Some(Target::X86_64WindowsMsvc);

    /// A release with the named artifacts: `msi`, `portable` (Windows) or
    /// `binary` (Linux).
    fn release_with(version: &str, kinds: &[&str]) -> Value {
        let mut r = release(version, NOW as u64, b"x");
        r["artifacts"] = kinds
            .iter()
            .map(|k| {
                let (target, file) = match *k {
                    "msi" => ("x86_64-pc-windows-msvc", "lodestar.msi"),
                    "portable" => ("x86_64-pc-windows-msvc", "lodestar.zip"),
                    _ => ("x86_64-unknown-linux-musl", "lodestar"),
                };
                json!({
                    "target": target,
                    "kind": k,
                    "url": format!(
                        "https://github.com/dvortsis/lodestar-v2/releases/download/v{version}/{file}"
                    ),
                    "sha256": lodestar_update::Sha256::of(b"x").to_hex(),
                    "size": 1,
                })
            })
            .collect();
        r
    }

    fn parsed(v: Value) -> Release {
        serde_json::from_value(v).unwrap()
    }

    // ---- How Lodestar was installed ----

    fn msi() -> Signals {
        Signals {
            service_account: true,
            exe: Some(r"C:\Program Files\Lodestar\lodestar.exe".into()),
            program_files: Some(r"C:\Program Files".into()),
            data_dir: r"C:\ProgramData\Lodestar".into(),
            launcher_beside_exe: false,
        }
    }

    fn portable() -> Signals {
        Signals {
            service_account: false,
            exe: Some(r"D:\Apps\Lodestar\lodestar.exe".into()),
            program_files: Some(r"C:\Program Files".into()),
            data_dir: r"D:\Apps\Lodestar\data".into(),
            launcher_beside_exe: true,
        }
    }

    #[test]
    fn the_msi_needs_the_service_account_and_the_install_folder() {
        assert_eq!(detect(&msi()), InstallKind::Msi);
        // Spelled differently, as Windows allows.
        let s = Signals {
            exe: Some(r"\\?\c:/PROGRAM FILES/lodestar/LODESTAR.EXE".into()),
            program_files: Some(r"C:\Program Files\".into()),
            ..msi()
        };
        assert_eq!(detect(&s), InstallKind::Msi);
        // A service account running a copy from anywhere else.
        let elsewhere = Signals {
            exe: Some(r"C:\Program Files\Other\lodestar.exe".into()),
            ..msi()
        };
        assert_eq!(detect(&elsewhere), InstallKind::Unknown);
        // The install folder, but not as a service.
        let by_hand = Signals {
            service_account: false,
            ..msi()
        };
        assert_eq!(detect(&by_hand), InstallKind::Unknown);
        // %ProgramFiles% unknown: not provably the MSI.
        let no_pf = Signals {
            program_files: None,
            ..msi()
        };
        assert_eq!(detect(&no_pf), InstallKind::Unknown);
    }

    #[test]
    fn portable_needs_the_launcher_and_its_data_folder() {
        assert_eq!(detect(&portable()), InstallKind::Portable);
        let lower = Signals {
            data_dir: r"d:/apps/lodestar/DATA/".into(),
            ..portable()
        };
        assert_eq!(detect(&lower), InstallKind::Portable);
        for s in [
            Signals {
                launcher_beside_exe: false,
                ..portable()
            },
            Signals {
                data_dir: r"D:\Elsewhere\data".into(),
                ..portable()
            },
            // Unpacked into Program Files: that's the MSI's place.
            Signals {
                exe: Some(r"C:\Program Files\Lodestar\lodestar.exe".into()),
                data_dir: r"C:\Program Files\Lodestar\data".into(),
                ..portable()
            },
            // A service account is never the portable build.
            Signals {
                service_account: true,
                ..portable()
            },
            Signals {
                exe: None,
                ..portable()
            },
            Signals::default(),
        ] {
            assert_eq!(detect(&s), InstallKind::Unknown, "{s:?}");
        }
    }

    // ---- Which artifact ----

    #[test]
    fn each_kind_takes_its_own_artifact() {
        let both = parsed(release_with("0.5.4", &["binary", "msi", "portable"]));
        let msi = select(&both, WIN, InstallKind::Msi).unwrap();
        assert_eq!(msi.kind, ArtifactKind::Msi);
        assert!(msi.url.ends_with("/lodestar.msi"));
        let zip = select(&both, WIN, InstallKind::Portable).unwrap();
        assert_eq!(zip.kind, ArtifactKind::Portable);
        assert!(zip.url.ends_with("/lodestar.zip"));
        // Unknown never guesses, but is still told about it.
        assert_eq!(
            select(&both, WIN, InstallKind::Unknown).unwrap_err(),
            NoArtifact::UnknownKind
        );
        for kind in [
            InstallKind::Msi,
            InstallKind::Portable,
            InstallKind::Unknown,
        ] {
            assert!(offered(&both, WIN, kind));
        }
    }

    #[test]
    fn a_missing_artifact_or_target_offers_nothing() {
        let msi_only = parsed(release_with("0.5.4", &["msi"]));
        assert_eq!(
            select(&msi_only, WIN, InstallKind::Portable).unwrap_err(),
            NoArtifact::Missing
        );
        assert!(!offered(&msi_only, WIN, InstallKind::Portable));
        assert!(offered(&msi_only, WIN, InstallKind::Unknown));
        // A Linux-only release isn't for this machine, whatever the kind.
        let linux = parsed(release_with("0.5.4", &["binary"]));
        for kind in [
            InstallKind::Msi,
            InstallKind::Portable,
            InstallKind::Unknown,
        ] {
            assert!(!offered(&linux, WIN, kind), "{kind:?}");
        }
        assert_eq!(
            select(&linux, WIN, InstallKind::Msi).unwrap_err(),
            NoArtifact::Missing
        );
        // A build for a target nothing ships (aarch64 Windows).
        let both = parsed(release_with("0.5.4", &["msi", "portable"]));
        assert_eq!(
            select(&both, None, InstallKind::Msi).unwrap_err(),
            NoArtifact::NoTarget
        );
        assert!(!offered(&both, None, InstallKind::Unknown));
        // The Linux target doesn't take the Windows artifacts.
        let musl = Some(Target::X86_64LinuxMusl);
        assert!(!offered(&both, musl, InstallKind::Msi));
        assert!(!offered(&both, musl, InstallKind::Unknown));
    }

    // ---- The notifier ----

    type OnStart = Arc<Mutex<Option<Box<dyn Fn() + Send + Sync>>>>;

    /// The notifier comes first, so it's dropped (and its folder
    /// released, which Windows needs) before the temporary folder.
    struct Env {
        n: Option<Notifier>,
        dir: tempfile::TempDir,
        fake: Arc<Fake>,
        trust: Arc<TestTrust>,
        settings: watch::Sender<Updates>,
        events: Arc<Mutex<Vec<UpdatesEvent>>>,
        /// The write step to fail, if any.
        fail: Arc<Mutex<Option<Step>>>,
        /// With the MSI's installer: its downloads, and how many times the
        /// helper's task was started.
        installer: bool,
        downloads: Arc<crate::update::download::tests::Fake>,
        started: Arc<std::sync::atomic::AtomicUsize>,
        /// Runs as the helper's task starts, before the start returns.
        on_start: OnStart,
        /// The portable build's install, and its data folder when it
        /// isn't `dir`.
        portable: Option<Portable>,
        data: Option<PathBuf>,
        /// Runs `withdraw` on this notifier when the download opens: a
        /// switch to Off in the middle of an install.
        mid_download: Option<Arc<std::sync::OnceLock<Notifier>>>,
        /// The test keys' build time, and this build's channel.
        built: u64,
        build_channel: &'static str,
        /// The channel was moved from Nightly to Beta at this start.
        channel_moved: bool,
        /// The clock (NOW unless a test moves it).
        now: Arc<std::sync::atomic::AtomicI64>,
        /// When set, every download waits for a permit once it's opened.
        gate: Option<Arc<tokio::sync::Semaphore>>,
        /// The helper's task doesn't start.
        start_fails: Arc<std::sync::atomic::AtomicBool>,
    }

    /// A download source that waits for a permit once it has opened (see
    /// `Env::gate`): an install held in the middle of its download.
    struct Gated {
        inner: Arc<crate::update::download::tests::Fake>,
        gate: Arc<tokio::sync::Semaphore>,
    }

    impl crate::update::download::Source for Gated {
        fn open<'a>(
            &'a self,
            url: &'a reqwest::Url,
        ) -> BoxFuture<'a, Result<crate::update::download::Opened, CheckError>> {
            Box::pin(async move {
                let opened = self.inner.open(url).await;
                self.gate.acquire().await.unwrap().forget();
                opened
            })
        }
    }

    /// A download source that withdraws when it's opened (see
    /// `Env::mid_download`).
    struct Hooked {
        inner: Arc<crate::update::download::tests::Fake>,
        notifier: Arc<std::sync::OnceLock<Notifier>>,
    }

    impl crate::update::download::Source for Hooked {
        fn open<'a>(
            &'a self,
            url: &'a reqwest::Url,
        ) -> BoxFuture<'a, Result<crate::update::download::Opened, CheckError>> {
            if let Some(n) = self.notifier.get() {
                n.withdraw();
            }
            self.inner.open(url)
        }
    }

    impl Env {
        fn new(mode: Mode, kind: InstallKind) -> Env {
            let (settings, _) = watch::channel(Updates {
                mode,
                ..Updates::default()
            });
            let mut e = Env {
                dir: tempfile::tempdir().unwrap(),
                fake: Arc::new(Fake::default()),
                trust: Arc::new(TestTrust::default()),
                settings,
                events: Arc::default(),
                fail: Arc::default(),
                installer: false,
                downloads: Arc::default(),
                started: Arc::default(),
                on_start: Arc::default(),
                portable: None,
                data: None,
                mid_download: None,
                now: Arc::new(NOW.into()),
                gate: None,
                start_fails: Arc::default(),
                built: 0,
                build_channel: "dev",
                channel_moved: false,
                n: None,
            };
            e.n = Some(e.open(kind));
            e
        }

        /// The MSI with its installer, as the service runs.
        fn installing() -> Env {
            let mut e = Env::new(Mode::Notify, InstallKind::Msi);
            e.installer = true;
            e.n = Some(e.open(InstallKind::Msi));
            e
        }

        fn open(&self, kind: InstallKind) -> Notifier {
            let sink = self.events.clone();
            let keys = self.trust.clone();
            let built = self.built;
            let fail = self.fail.clone();
            Notifier::with(
                Context {
                    data_dir: self
                        .data
                        .clone()
                        .unwrap_or_else(|| self.dir.path().to_path_buf()),
                    running: Version::new(0, 5, 3),
                    repository: "https://github.com/dvortsis/lodestar-v2".into(),
                    dev: false,
                    kind,
                    target: WIN,
                    checked_data: true,
                    build_channel: self.build_channel.into(),
                    channel_moved: self.channel_moved,
                    db: self
                        .data
                        .clone()
                        .unwrap_or_else(|| self.dir.path().to_path_buf())
                        .join("lodestar.db"),
                },
                self.settings.subscribe(),
                Arc::new(move |e| lock(&sink).push(e)),
                self.fake.clone(),
                (jiff::tz::TimeZone::UTC, "UTC".into()),
                Seams {
                    clock: {
                        let now = self.now.clone();
                        Box::new(move || now.load(std::sync::atomic::Ordering::SeqCst))
                    },
                    keys: Box::new(move || Ok(keys.embedded(vec![]).built_at(built))),
                    fault: Box::new(move |step| match *lock(&fail) {
                        Some(f) if f == step => Err(std::io::Error::other("injected")),
                        _ => Ok(()),
                    }),
                    installer: self.installer.then(|| {
                        let started = self.started.clone();
                        let on_start = self.on_start.clone();
                        let fails = self.start_fails.clone();
                        let source: Arc<dyn crate::update::download::Source> =
                            match (&self.mid_download, &self.gate) {
                                (Some(n), _) => Arc::new(Hooked {
                                    inner: self.downloads.clone(),
                                    notifier: n.clone(),
                                }),
                                (None, Some(gate)) => Arc::new(Gated {
                                    inner: self.downloads.clone(),
                                    gate: gate.clone(),
                                }),
                                (None, None) => self.downloads.clone(),
                            };
                        super::super::msi::Installer {
                            source,
                            start: Box::new(move || {
                                if fails.load(std::sync::atomic::Ordering::SeqCst) {
                                    return Err(std::io::Error::other("schtasks failed"));
                                }
                                started.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                                if let Some(f) = lock(&on_start).as_ref() {
                                    f();
                                }
                                Ok(())
                            }),
                        }
                    }),
                    portable: self.portable.clone(),
                },
            )
        }

        fn bin_file(&self, name: &str) -> PathBuf {
            self.dir.path().join("bin").join(name)
        }

        fn notices(json: &Value) -> Vec<&str> {
            json["notices"]
                .as_array()
                .unwrap()
                .iter()
                .map(|n| n.as_str().unwrap())
                .collect()
        }

        fn n(&self) -> &Notifier {
            self.n.as_ref().unwrap()
        }

        /// Serves `releases` on `channel`'s manifest, at the Stable URL.
        fn serve(&self, channel: Channel, releases: Vec<Value>) {
            let mut m = manifest(channel, NOW as u64, "0.0.1", b"x");
            m["releases"] = Value::Array(releases);
            let signed = self.trust.release.signed(&bytes(&m));
            self.fake.serve(STABLE, 200, None, &envelope(&signed, None));
        }

        async fn check(&self) -> Value {
            serde_json::to_value(self.n().check_now().await.unwrap()).unwrap()
        }

        /// A check as the schedule runs it, with no once-a-minute limit.
        async fn recheck(&self) {
            let one = self.n().inner.checking.clone().lock_owned().await;
            self.n().run_check(one).await;
        }

        fn status(&self) -> Value {
            serde_json::to_value(self.n().status()).unwrap()
        }

        fn states(&self) -> Vec<(UpdatesState, Option<String>)> {
            lock(&self.events)
                .iter()
                .map(|e| (e.state, e.version.clone()))
                .collect()
        }

        fn versions(json: &Value) -> Vec<&str> {
            json["releases"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| r["version"].as_str().unwrap())
                .collect()
        }
    }

    /// The `/updates` contract on Windows: no `unavailable`, the releases
    /// a check found for this installation, nothing installable (even
    /// under `auto`), and Install and Roll back refused with
    /// `not_built_yet`.
    #[tokio::test]
    async fn checks_and_notifies_but_installs_nothing() {
        let e = Env::new(Mode::Auto, InstallKind::Msi);
        e.serve(
            Channel::Stable,
            vec![
                release_with("0.5.5", &["binary"]),
                release_with("0.5.4", &["binary", "msi", "portable"]),
            ],
        );
        let json = e.check().await;
        assert_eq!(json["unavailable"], Value::Null);
        assert_eq!(json["status"]["state"], "ok");
        assert_eq!(json["status"]["checked_at"], NOW);
        assert_eq!(Env::versions(&json), ["0.5.4"], "the Linux-only one isn't");
        assert_eq!(json["capability"]["can_install"], false);
        assert_eq!(json["capability"]["reason"], "not_built_yet");
        let r = &json["releases"][0];
        assert_eq!(r["eligible"], false);
        assert_eq!(r["installs_at"], Value::Null);
        assert!(
            r["blocked_by"]
                .as_array()
                .unwrap()
                .iter()
                .any(|b| b["code"] == "capability" && b["reason"] == "not_built_yet"),
            "{r}"
        );
        assert_eq!(json["rollback"]["available"], false);
        assert_eq!(json["rollback"]["reason"], "not_built_yet");
        assert_eq!(json["running"]["version"], "0.5.3");
        assert_eq!(json["running"]["channel"], "stable");
        assert_eq!(json["policy"]["mode"], "auto");
        assert_eq!(json["pending"], Value::Null);
        assert_eq!(json["history"], json!([]));
        assert_eq!(
            e.states(),
            [
                (UpdatesState::Checking, None),
                (UpdatesState::Available, Some("0.5.4".into()))
            ]
        );
        // The times and the trust state are saved.
        let bin = e.dir.path().join("bin");
        let u: Updater =
            serde_json::from_slice(&std::fs::read(bin.join(UPDATER_FILE)).unwrap()).unwrap();
        assert_eq!(u.checked_at, Some(NOW));
        assert!(u.next_check_at.unwrap() >= NOW + EVERY.as_secs() as i64);
        assert!(bin.join(trust_file::FILE).exists());
        // Install and Roll back say why not.
        let n = e.n();
        assert_eq!(
            UpdatesApi::install(n, "0.5.4".into(), InstallWhen::Now, true)
                .await
                .unwrap_err(),
            UpdatesError::InstallUnavailable(NOT_BUILT_YET.code())
        );
        assert_eq!(
            UpdatesApi::rollback(n).await.unwrap_err(),
            UpdatesError::RollbackUnavailable(NOT_BUILT_YET.code())
        );
        assert!(UpdatesApi::clear_history(n).await.is_ok());
        // A second manual check within the minute waits.
        assert!(matches!(
            n.check_now().await.unwrap_err(),
            UpdatesError::RateLimited { .. }
        ));
    }

    #[tokio::test]
    async fn each_kind_is_offered_what_it_can_take() {
        let releases = || {
            vec![
                release_with("0.5.6", &["portable"]),
                release_with("0.5.5", &["msi"]),
                release_with("0.5.4", &["binary"]),
            ]
        };
        for (kind, want) in [
            (InstallKind::Msi, vec!["0.5.5"]),
            (InstallKind::Portable, vec!["0.5.6"]),
            (InstallKind::Unknown, vec!["0.5.6", "0.5.5"]),
        ] {
            let e = Env::new(Mode::Notify, kind);
            e.serve(Channel::Stable, releases());
            assert_eq!(Env::versions(&e.check().await), want, "{kind:?}");
        }
    }

    /// A validly signed manifest for another channel is refused: nothing
    /// is offered and the check fails.
    #[tokio::test]
    async fn a_manifest_for_another_channel_is_refused() {
        let e = Env::new(Mode::Notify, InstallKind::Msi);
        e.serve(Channel::Beta, vec![release_with("0.5.4", &["msi"])]);
        let json = e.check().await;
        assert_eq!(json["status"]["state"], "failed");
        assert!(json["status"]["error"].is_string());
        assert_eq!(json["releases"], json!([]));
        assert_eq!(e.states().last().unwrap().0, UpdatesState::Failed);
    }

    /// Once a channel has had a manifest, a missing one is a failed check:
    /// the last releases stay, and lapse at their manifest's expiry.
    #[tokio::test]
    async fn a_missing_manifest_is_a_failed_check_once_one_was_accepted() {
        let mut e = Env::new(Mode::Notify, InstallKind::Msi);
        e.serve(Channel::Stable, vec![release_with("0.5.4", &["msi"])]);
        e.check().await;
        e.fake.serve(STABLE, 404, None, b"");
        e.recheck().await;
        let json = e.status();
        assert_eq!(json["status"]["state"], "failed");
        assert_eq!(json["status"]["error"], "http_status");
        assert_eq!(Env::versions(&json), ["0.5.4"]);
        assert!(!Env::notices(&json).contains(&"manifest_lapsed"));
        assert_eq!(e.states().last().unwrap().0, UpdatesState::Failed);
        e.now
            .store(NOW + 31 * 86_400, std::sync::atomic::Ordering::SeqCst);
        e.recheck().await;
        let json = e.status();
        assert_eq!(json["status"]["state"], "failed");
        assert_eq!(Env::versions(&json), ["0.5.4"]);
        assert!(Env::notices(&json).contains(&"manifest_lapsed"));
        // Without the saved trust state, what this process accepted says so.
        let trust = e.bin_file(trust_file::FILE);
        let saved = std::fs::read(&trust).unwrap();
        std::fs::remove_file(&trust).unwrap();
        e.recheck().await;
        assert_eq!(e.status()["status"]["state"], "failed");
        std::fs::write(&trust, saved).unwrap();
        // After a restart the saved trust state still says so.
        e.n = Some(e.open(InstallKind::Msi));
        assert_eq!(e.check().await["status"]["state"], "failed");
    }

    /// A check that finds no manifest never keeps another channel's
    /// releases.
    #[tokio::test]
    async fn a_missing_manifest_keeps_no_other_channels_releases() {
        use crate::settings::updates::Channel as Setting;
        let e = Env::new(Mode::Notify, InstallKind::Msi);
        let mut m = manifest(Channel::Beta, NOW as u64, "0.0.1", b"x");
        m["releases"] = json!([release_with("0.5.9", &["msi"])]);
        let signed = e.trust.release.signed(&bytes(&m));
        let beta = STABLE.replace("stable.json", "beta.json");
        e.fake.serve(&beta, 200, None, &envelope(&signed, None));
        e.serve(Channel::Stable, vec![release_with("0.5.4", &["msi"])]);
        e.recheck().await;
        e.settings.send_modify(|s| s.channel = Setting::Beta);
        e.recheck().await;
        assert_eq!(Env::versions(&e.status()), ["0.5.9"]);
        e.settings.send_modify(|s| s.channel = Setting::Stable);
        e.fake.serve(STABLE, 404, None, b"");
        e.recheck().await;
        let json = e.status();
        assert_eq!(json["status"]["state"], "failed");
        assert_eq!(json["releases"], json!([]));
    }

    /// A damaged trust state can't say that nothing was published.
    #[tokio::test]
    async fn a_missing_manifest_fails_the_check_when_trust_is_damaged() {
        let e = Env::new(Mode::Notify, InstallKind::Msi);
        std::fs::write(e.bin_file(trust_file::FILE), b"{ planted").unwrap();
        let json = e.check().await;
        assert_eq!(json["status"]["state"], "failed");
        assert!(Env::notices(&json).contains(&"trust_damaged"), "{json}");
    }

    #[tokio::test]
    async fn nothing_published_yet_is_a_good_check() {
        let e = Env::new(Mode::Notify, InstallKind::Msi);
        let json = e.check().await;
        assert_eq!(json["status"]["state"], "ok");
        assert_eq!(json["releases"], json!([]));
        assert_eq!(e.states().last().unwrap().0, UpdatesState::Checked);
    }

    #[tokio::test]
    async fn skip_and_pause_are_saved() {
        let mut e = Env::new(Mode::Notify, InstallKind::Msi);
        e.serve(Channel::Stable, vec![release_with("0.5.4", &["msi"])]);
        e.check().await;
        assert_eq!(
            e.n().skip("0.9.9").unwrap_err(),
            UpdatesError::UnknownVersion
        );
        let skipped = serde_json::to_value(e.n().skip("0.5.4").unwrap()).unwrap();
        assert_eq!(skipped["releases"], json!([]));
        let paused = serde_json::to_value(e.n().pause(7).unwrap()).unwrap();
        assert_eq!(paused["policy"]["paused_until"], NOW + 7 * 86_400);
        // Both survive a restart (the lock goes with the old notifier).
        e.n = None;
        e.n = Some(e.open(InstallKind::Msi));
        assert_eq!(e.status()["policy"]["paused_until"], NOW + 7 * 86_400);
        let list: Value = serde_json::from_slice(
            &std::fs::read(e.dir.path().join("bin").join(SKIPPED_FILE)).unwrap(),
        )
        .unwrap();
        assert_eq!(list, json!([{"version": "0.5.4", "reason": "user"}]));
        assert!(e.n().pause(0).is_ok());
        assert_eq!(e.status()["policy"]["paused_until"], Value::Null);
    }

    /// Another process holding `<data>\bin\.lock` keeps this one from
    /// fetching or writing anything, until it lets go.
    #[tokio::test]
    async fn a_second_writer_gets_nothing_until_the_lock_is_free() {
        let mut e = Env::new(Mode::Notify, InstallKind::Msi);
        e.n = None;
        let first = Bin::open(e.dir.path()).unwrap();
        let held = first.lock().unwrap().unwrap();
        e.n = Some(e.open(InstallKind::Msi));
        e.serve(Channel::Stable, vec![release_with("0.5.4", &["msi"])]);
        let json = e.check().await;
        assert_eq!(json["status"]["error"], "bin_unavailable");
        assert!(e.fake.asked.lock().unwrap().is_empty(), "nothing fetched");
        assert_eq!(e.n().pause(1).unwrap_err(), UpdatesError::BinUnavailable);
        assert!(!e.bin_file(UPDATER_FILE).exists());
        // Once it's free, the next write takes it.
        drop(held);
        drop(first);
        let paused = serde_json::to_value(e.n().pause(1).unwrap()).unwrap();
        assert_eq!(paused["policy"]["paused_until"], NOW + 86_400);
        assert!(e.bin_file(UPDATER_FILE).exists());
    }

    /// A write that fails isn't acknowledged and changes nothing: a skip
    /// or pause answers `not_saved`, and a check's times stay in memory.
    #[tokio::test]
    async fn a_failed_write_is_not_acknowledged() {
        let e = Env::new(Mode::Notify, InstallKind::Msi);
        e.serve(Channel::Stable, vec![release_with("0.5.4", &["msi"])]);
        *lock(&e.fail) = Some(Step::Rename);
        let json = e.check().await;
        assert_eq!(json["status"]["checked_at"], NOW, "kept in memory");
        assert!(Env::notices(&json).contains(&"check_not_saved"), "{json}");
        assert!(!e.bin_file(UPDATER_FILE).exists());
        assert_eq!(e.n().skip("0.5.4").unwrap_err(), UpdatesError::NotSaved);
        assert_eq!(Env::versions(&e.status()), ["0.5.4"]);
        assert!(!e.bin_file(SKIPPED_FILE).exists());
        assert_eq!(e.n().pause(7).unwrap_err(), UpdatesError::NotSaved);
        assert_eq!(e.status()["policy"]["paused_until"], Value::Null);
        // Every step, not only the rename.
        for step in [Step::Write, Step::Flush, Step::SyncDir] {
            *lock(&e.fail) = Some(step);
            assert_eq!(
                e.n().pause(7).unwrap_err(),
                UpdatesError::NotSaved,
                "{step:?}"
            );
        }
        *lock(&e.fail) = None;
        assert!(e.n().pause(7).is_ok());
        assert_eq!(e.status()["policy"]["paused_until"], NOW + 7 * 86_400);
        assert!(e.bin_file(UPDATER_FILE).exists());
    }

    /// A `skipped` that can't be read (damaged, oversize) blocks rather
    /// than forgets a skip, and is never written over.
    #[tokio::test]
    async fn an_unreadable_skip_list_is_kept_and_named() {
        for bad in [b"{ not a list".to_vec(), vec![b' '; 256 * 1024 + 1]] {
            let e = Env::new(Mode::Notify, InstallKind::Msi);
            std::fs::write(e.bin_file(SKIPPED_FILE), &bad).unwrap();
            e.serve(Channel::Stable, vec![release_with("0.5.4", &["msi"])]);
            let json = e.check().await;
            assert_eq!(json["capability"]["reason"], "skipped_unreadable");
            assert!(matches!(
                e.n().skip("0.5.4").unwrap_err(),
                UpdatesError::Internal(_)
            ));
            assert_eq!(std::fs::read(e.bin_file(SKIPPED_FILE)).unwrap(), bad);
        }
    }

    /// `skipped` keeps the newest 64, dropping the oldest.
    #[tokio::test]
    async fn the_skip_list_keeps_the_newest_64() {
        let e = Env::new(Mode::Notify, InstallKind::Msi);
        let old: Vec<Skip> = (0..MAX_SKIPPED)
            .map(|i| Skip {
                version: format!("0.1.{i}"),
                reason: "user".into(),
            })
            .collect();
        std::fs::write(e.bin_file(SKIPPED_FILE), serde_json::to_vec(&old).unwrap()).unwrap();
        e.serve(Channel::Stable, vec![release_with("0.5.4", &["msi"])]);
        e.check().await;
        e.n().skip("0.5.4").unwrap();
        let list: Vec<Skip> =
            serde_json::from_slice(&std::fs::read(e.bin_file(SKIPPED_FILE)).unwrap()).unwrap();
        assert_eq!(list.len(), MAX_SKIPPED);
        assert_eq!(list[0].version, "0.1.1", "the oldest went");
        assert_eq!(list.last().unwrap().version, "0.5.4");
    }

    /// The helper's `failed` entry survives any number of user skips, and
    /// a user skip never replaces it.
    #[tokio::test]
    async fn user_skips_never_push_out_a_failed_one() {
        let e = Env::new(Mode::Notify, InstallKind::Msi);
        let bin = Bin::open(e.dir.path()).unwrap();
        add_skip(&bin, "0.0.9", SKIP_FAILED).unwrap();
        for i in 0..MAX_SKIPPED {
            add_skip(&bin, &format!("0.1.{i}"), "user").unwrap();
        }
        let list: Vec<Skip> = bin.read(SKIPPED_FILE).unwrap().unwrap();
        assert_eq!(list.len(), MAX_SKIPPED);
        assert_eq!(
            (list[0].version.as_str(), list[0].reason.as_str()),
            ("0.0.9", "failed")
        );
        assert_eq!(list[1].version, "0.1.1", "the oldest user skip went");
        // A user skip of the failed version doesn't replace it.
        add_skip(&bin, "0.0.9", "user").unwrap();
        let again: Vec<Skip> = bin.read(SKIPPED_FILE).unwrap().unwrap();
        assert_eq!(again, list);
        // Only failed entries over the limit: all kept.
        let mut only: Vec<Skip> = (0..MAX_SKIPPED + 2)
            .map(|i| Skip {
                version: format!("0.2.{i}"),
                reason: SKIP_FAILED.into(),
            })
            .collect();
        trim(&mut only);
        assert_eq!(only.len(), MAX_SKIPPED + 2);
    }

    /// A damaged `trust.json` is named and never written over; the check
    /// still runs from the embedded floor.
    #[tokio::test]
    async fn a_damaged_trust_file_is_named_and_kept() {
        let e = Env::new(Mode::Notify, InstallKind::Msi);
        std::fs::write(e.bin_file(trust_file::FILE), b"{ planted").unwrap();
        e.serve(Channel::Stable, vec![release_with("0.5.4", &["msi"])]);
        let json = e.check().await;
        assert_eq!(json["status"]["state"], "ok");
        assert!(Env::notices(&json).contains(&"trust_damaged"), "{json}");
        assert_eq!(Env::versions(&json), ["0.5.4"]);
        assert_eq!(
            std::fs::read(e.bin_file(trust_file::FILE)).unwrap(),
            b"{ planted"
        );
    }

    /// An `updater.json` that can't be read (planted, damaged) isn't
    /// trusted and isn't overwritten by a check; a pause replaces it.
    #[tokio::test]
    async fn an_unreadable_updater_file_is_kept_until_a_pause() {
        let mut e = Env::new(Mode::Notify, InstallKind::Msi);
        e.n = None;
        let path = e.dir.path().join("bin").join(UPDATER_FILE);
        std::fs::write(&path, br#"{"format":1,"surprise":true}"#).unwrap();
        e.n = Some(e.open(InstallKind::Msi));
        let json = e.check().await;
        assert!(
            json["notices"]
                .as_array()
                .unwrap()
                .contains(&json!("updater_unreadable"))
        );
        assert!(
            json["notices"]
                .as_array()
                .unwrap()
                .contains(&json!("check_not_saved"))
        );
        assert_eq!(json["status"]["checked_at"], NOW, "kept in memory");
        assert_eq!(
            std::fs::read(&path).unwrap(),
            br#"{"format":1,"surprise":true}"#
        );
        assert!(e.n().pause(0).is_ok());
        let u: Updater = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(u.paused_until, None);
        assert!(
            !e.status()["notices"]
                .as_array()
                .unwrap()
                .contains(&json!("updater_unreadable"))
        );
    }

    /// The schedule checks at once when no check is on record, and not at
    /// all with updates off.
    #[tokio::test]
    async fn the_schedule_runs_the_first_check_and_stops() {
        let e = Env::new(Mode::Notify, InstallKind::Msi);
        assert_eq!(e.n().until_scheduled(), Some(Duration::ZERO));
        let (stop, stopped) = watch::channel(false);
        let task = e.n().spawn(stopped);
        let start = Instant::now();
        while e.n().updater().checked_at.is_none() {
            assert!(start.elapsed() < Duration::from_secs(20), "no check ran");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(e.n().summary(), (true, Some(NOW)));
        stop.send(true).unwrap();
        task.await.unwrap();
        e.settings.send_modify(|s| s.mode = Mode::Off);
        assert_eq!(e.n().until_scheduled(), None);
        assert_eq!(e.status()["status"]["next_check_at"], Value::Null);
    }

    /// A channel moved from Nightly to Beta at start (owner-decisions
    /// §2.113, item 3) shows `channel_moved` while Beta is followed;
    /// choosing Stable ends it.
    #[test]
    fn a_channel_moved_from_nightly_shows_on_windows_too() {
        use crate::settings::updates::Channel as Setting;
        let mut e = Env::new(Mode::Notify, InstallKind::Msi);
        e.channel_moved = true;
        e.n = Some(e.open(InstallKind::Msi));
        e.settings.send_modify(|s| s.channel = Setting::Beta);
        assert!(Env::notices(&e.status()).contains(&"channel_moved"));
        e.settings.send_modify(|s| s.channel = Setting::Stable);
        assert!(!Env::notices(&e.status()).contains(&"channel_moved"));
        let plain = Env::new(Mode::Notify, InstallKind::Msi);
        plain.settings.send_modify(|s| s.channel = Setting::Beta);
        assert!(!Env::notices(&plain.status()).contains(&"channel_moved"));
    }

    /// A stop and a due check together never start the check: the stop
    /// wins at the check lock. The test holds the lock until the loop
    /// waits for it, then sends the stop and lets it go, so both are ready
    /// at once. Without the bias the select picks at random, so this runs
    /// enough times for that to show.
    #[tokio::test]
    async fn a_stop_as_the_check_lock_comes_free_never_runs_the_check() {
        for _ in 0..40 {
            let e = Env::new(Mode::Notify, InstallKind::Msi);
            let held = e.n().inner.checking.clone().lock_owned().await;
            let (stop, stopped) = watch::channel(false);
            let task = e.n().spawn(stopped);
            let deadline = Instant::now() + Duration::from_secs(20);
            while e
                .n()
                .inner
                .at_lock
                .load(std::sync::atomic::Ordering::SeqCst)
                == 0
            {
                assert!(Instant::now() < deadline, "the loop never came to the lock");
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            stop.send(true).unwrap();
            drop(held);
            task.await.unwrap();
            let states = e.states();
            assert!(
                !states.iter().any(|(s, _)| *s == UpdatesState::Checking),
                "{states:?}"
            );
        }
    }

    /// The update helper's answer, as it writes `result.json`.
    fn answered(e: &Env, outcome: &str, version: &str, at: i64) {
        answered_to(e, &"ab".repeat(16), outcome, version, at);
    }

    /// The same, to request `id`. With `msiexec`'s exit number where the
    /// helper gives one, and the recovery text of a halt before step 1.
    fn answered_to(e: &Env, id: &str, outcome: &str, version: &str, at: i64) {
        let code = match outcome {
            "install_failed" => Some("1603"),
            INSTALL_BLOCKED => Some("1920"),
            "installer_busy" => Some("1618"),
            _ => None,
        };
        let detail = (outcome == ROLLBACK_HALTED)
            .then(|| format!("It couldn't start: x. {NOTHING_CHANGED}: 0.5.3 keeps running."));
        answered_as(e, id, outcome, version, at, code, detail.as_deref());
    }

    fn answered_as(
        e: &Env,
        id: &str,
        outcome: &str,
        version: &str,
        at: i64,
        code: Option<&str>,
        detail: Option<&str>,
    ) {
        let updates = e.dir.path().join(super::super::msi::UPDATES);
        std::fs::create_dir_all(&updates).unwrap();
        let a = json!({"format": 1, "id": id, "version": version,
            "outcome": outcome, "at": at, "code": code, "detail": detail});
        std::fs::write(updates.join(super::super::msi::RESULT), a.to_string()).unwrap();
    }

    /// The next start: this notifier gone (its lock with it, but for a task
    /// that waits for the helper's answer), a new one. What it handed over
    /// goes too: a process takes that task with it, and here it would outlive
    /// the handle and tell what the new one tells.
    fn restart(e: &mut Env) {
        *lock(&e.n().inner.handed) = None;
        e.n = None;
        e.n = Some(e.open(InstallKind::Msi));
    }

    fn history_of(e: &Env) -> Vec<(String, String, Option<String>)> {
        e.status()["history"]
            .as_array()
            .unwrap()
            .iter()
            .map(|h| {
                (
                    h["version"].as_str().unwrap().to_string(),
                    h["result"].as_str().unwrap().to_string(),
                    h["reason"].as_str().map(String::from),
                )
            })
            .collect()
    }

    /// `GET /updates`: a look at the helper's answer, then the status.
    fn looked(e: &Env) -> Value {
        e.n().look();
        e.status()
    }

    fn failures(e: &Env) -> Vec<(Option<String>, Option<String>)> {
        lock(&e.events)
            .iter()
            .filter(|ev| ev.state == UpdatesState::Failed)
            .map(|ev| (ev.version.clone(), ev.error.clone()))
            .collect()
    }

    /// An install the helper didn't do is told once: at a status, not again
    /// at the next one, nor after a restart. A later answer is told again, an
    /// installed one isn't a failure, and it ends the notice.
    #[tokio::test]
    async fn an_install_the_helper_didnt_do_is_told_once() {
        for outcome in [
            "refused",
            "install_failed",
            "install_blocked",
            "installer_busy",
            "copy_refused",
            "install_interrupted",
        ] {
            let mut e = Env::new(Mode::Notify, InstallKind::Msi);
            answered(&e, outcome, "0.5.4", NOW - 10);
            let told = [(Some("0.5.4".into()), Some(outcome.into()))];
            e.n().announce_start();
            assert_eq!(failures(&e), told);
            looked(&e);
            restart(&mut e);
            e.n().announce_start();
            looked(&e);
            assert_eq!(failures(&e), told, "{outcome}: once, over a restart too");
            answered_to(&e, &"cd".repeat(16), outcome, "0.5.4", NOW - 5);
            looked(&e);
            assert_eq!(failures(&e).len(), 2, "{outcome}: another try");
            answered_to(&e, &"ef".repeat(16), "installed", "0.5.4", NOW - 1);
            let s = looked(&e);
            assert_eq!(failures(&e).len(), 2, "{outcome}: {s}");
            assert!(!s["notices"].to_string().contains("install_failed"), "{s}");
        }
    }

    /// The restart between the helper's answer and the service's look at it:
    /// the next process, which handed nothing over, tells it.
    #[tokio::test]
    async fn a_refusal_the_service_never_saw_is_told_after_its_restart() {
        let mut e = Env::installing();
        answered(&e, "refused", "0.5.4", NOW - 10);
        e.n = None;
        assert!(failures(&e).is_empty());
        e.n = Some(e.open(InstallKind::Msi));
        e.n().announce_start();
        assert_eq!(
            failures(&e),
            [(Some("0.5.4".into()), Some("refused".into()))]
        );
    }

    /// Not told: an answer older than a day, one for a version that runs or
    /// is older (installed by hand since), a Roll back of another version,
    /// and what doesn't end anything.
    #[tokio::test]
    async fn an_answer_that_says_nothing_new_isnt_told() {
        let day = i64::try_from(TOLD_WITHIN).unwrap();
        let manual = format!("manual-{}", "ab".repeat(16));
        let install = "ab".repeat(16);
        for (id, outcome, version, at) in [
            (&install, "refused", "0.5.4", NOW - day - 1),
            (&install, "refused", "0.5.3", NOW),
            (&install, "refused", "0.5.2", NOW),
            (&manual, "refused", "0.5.4", NOW),
            (&manual, "rollback_halted", "0.5.2", NOW),
            (&install, "nothing", "0.5.4", NOW),
            (&install, "handed_off", "0.5.4", NOW),
            (&install, "installed", "0.5.4", NOW),
        ] {
            let e = Env::new(Mode::Notify, InstallKind::Msi);
            answered_to(&e, id, outcome, version, at);
            e.n().announce_start();
            looked(&e);
            assert!(failures(&e).is_empty(), "{id} {outcome} {version} {at}");
        }
    }

    /// A rollback that Windows finishes at its next start, and one that
    /// stopped before its first step, are told by their outcome. The first
    /// has a notice, which stays until the helper answers again.
    #[tokio::test]
    async fn a_rollback_that_waits_or_stopped_is_told() {
        let e = Env::new(Mode::Notify, InstallKind::Msi);
        let id = format!("manual-{}", "ab".repeat(16));
        answered_to(&e, &id, ROLLBACK_PENDING, "0.5.3", NOW - 10);
        let s = looked(&e);
        assert_eq!(
            failures(&e),
            [(Some("0.5.3".into()), Some(ROLLBACK_PENDING.into()))]
        );
        assert!(s["notices"].to_string().contains(ROLLBACK_PENDING), "{s}");
        answered_to(&e, &id, "rollback_halted", "0.5.3", NOW - 5);
        let s = looked(&e);
        assert_eq!(
            failures(&e)[1..],
            [(Some("0.5.3".into()), Some("rollback_halted".into()))]
        );
        assert!(!s["notices"].to_string().contains(ROLLBACK_PENDING), "{s}");
    }

    /// An install that Windows' restart finishes is told once and has a
    /// notice, until the new version runs.
    #[tokio::test]
    async fn an_install_that_waits_for_a_restart_is_told() {
        let e = Env::new(Mode::Notify, InstallKind::Msi);
        let write = |version: &str, restart: bool| {
            let updates = e.dir.path().join(super::super::msi::UPDATES);
            std::fs::create_dir_all(&updates).unwrap();
            let a = json!({"format": 1, "id": "ab".repeat(16), "version": version,
                "outcome": "installed", "at": NOW, "restart": restart});
            std::fs::write(updates.join(super::super::msi::RESULT), a.to_string()).unwrap();
        };
        write("0.5.4", true);
        let s = looked(&e);
        assert!(s["notices"].to_string().contains(INSTALL_RESTART), "{s}");
        looked(&e);
        assert_eq!(
            failures(&e),
            [(Some("0.5.4".into()), Some(INSTALL_RESTART.into()))]
        );
        assert!(history_of(&e).is_empty(), "not the end yet");
        // The new version runs, or the helper has judged it: no notice.
        for (version, restart) in [("0.5.3", true), ("0.5.4", false)] {
            write(version, restart);
            let s = looked(&e);
            assert!(!s["notices"].to_string().contains(INSTALL_RESTART), "{s}");
            assert_eq!(failures(&e).len(), 1);
        }
    }

    /// The helper's answer for an install that waits for a restart.
    fn waits_for_a_restart(updates: &Path, at: i64) {
        let a = json!({"format": 1, "id": "ab".repeat(16), "version": "0.5.4",
            "outcome": "installed", "at": at, "restart": true});
        std::fs::write(updates.join(super::super::msi::RESULT), a.to_string()).unwrap();
    }

    /// Until Windows restarts nothing else is handed over, as the helper
    /// would only repeat its answer. A try a day later gets that answer,
    /// under the first request's id: it ends "Installing" in the same words,
    /// and isn't told as an install nobody answered.
    #[tokio::test]
    async fn an_install_that_waits_for_a_restart_isnt_tried_again() {
        use std::sync::atomic::Ordering::SeqCst;
        let e = offered_a_fix().await;
        plan(&e, "0.5.2", "0.5.3", None);
        let updates = e.dir.path().join(super::super::msi::UPDATES);
        std::fs::create_dir_all(&updates).unwrap();
        e.now.store(WINDOW, SeqCst);
        assert_eq!(e.n().due_install(), Some(v("0.5.4")));
        assert_eq!(e.status()["rollback"]["reason"], Value::Null);
        waits_for_a_restart(&updates, WINDOW);
        looked(&e);
        let told = (Some("0.5.4".to_string()), Some(INSTALL_RESTART.to_string()));
        assert_eq!(failures(&e), std::slice::from_ref(&told));
        assert_eq!(e.n().due_install(), None);
        assert_eq!(e.status()["rollback"]["reason"], "busy");
        // The page hides Install now by this reason, in every mode.
        let busy = || blocks(&e.status()["releases"][0]).contains(&"capability:helper_busy".into());
        for mode in [Mode::Auto, Mode::Notify, Mode::Off] {
            e.settings.send_modify(|s| s.mode = mode);
            assert!(busy(), "{mode:?}: {}", e.status());
        }
        let install = || {
            e.n()
                .install_request("0.5.4".into(), InstallWhen::Now, false)
        };
        assert_eq!(
            install().await.unwrap_err(),
            UpdatesError::InstallUnavailable("busy")
        );
        let later = WINDOW + i64::try_from(REQUEST_FRESH.as_secs()).unwrap() + 1;
        e.now.store(later, SeqCst);
        assert!(!busy());
        install().await.unwrap();
        until("the step", || {
            e.states()
                .contains(&(UpdatesState::Installing, Some("0.5.4".into())))
        })
        .await;
        assert!(pending_request(e.dir.path()).is_some());
        waits_for_a_restart(&updates, later);
        until("its end", || failures(&e).len() == 2).await;
        assert!(
            pending_request(e.dir.path()).is_none(),
            "not left for the helper's next run"
        );
        assert_eq!(failures(&e), [told.clone(), told]);
        e.now.store(later + HANDED_FOR + 1, SeqCst);
        looked(&e);
        assert_eq!(failures(&e).len(), 2, "not told as unanswered");
    }

    /// What waits for Windows, and what doesn't: finished, a version that
    /// runs or is older, a rollback of another version; and nothing once
    /// another version runs than when it was told (installed by hand).
    #[tokio::test]
    async fn only_what_windows_still_finishes_waits_for_it() {
        let e = Env::new(Mode::Notify, InstallKind::Msi);
        let updates = e.dir.path().join(super::super::msi::UPDATES);
        std::fs::create_dir_all(&updates).unwrap();
        let write = |outcome: &str, version: &str, restart: bool, at: i64| {
            let a = json!({"format": 1, "id": "ab".repeat(16), "version": version,
                "outcome": outcome, "at": at, "restart": restart});
            std::fs::write(updates.join(super::super::msi::RESULT), a.to_string()).unwrap();
        };
        let day = i64::try_from(REQUEST_FRESH.as_secs()).unwrap();
        for (outcome, version, restart, at, waits) in [
            ("installed", "0.5.4", true, NOW, true),
            ("installed", "0.5.4", false, NOW, false),
            ("installed", "0.5.3", true, NOW, false),
            ("installed", "0.5.2", true, NOW, false),
            ("install_failed", "0.5.4", true, NOW, false),
            (ROLLBACK_PENDING, "0.5.3", false, NOW, true),
            (ROLLBACK_PENDING, "0.5.4", false, NOW, false),
            (ROLLBACK_PENDING, "0.5.2", false, NOW, false),
            // A day at most, also when the clock was set back since.
            ("installed", "0.5.4", true, NOW - day, true),
            ("installed", "0.5.4", true, NOW - day - 1, false),
            ("installed", "0.5.4", true, NOW + day, true),
            ("installed", "0.5.4", true, NOW + day + 1, false),
        ] {
            write(outcome, version, restart, at);
            assert_eq!(
                e.n().awaits_windows(),
                waits,
                "{outcome} {version} {restart} {}",
                at - NOW
            );
        }
        write("installed", "0.5.4", true, NOW);
        let noticed = || e.status()["notices"].to_string().contains(INSTALL_RESTART);
        for (id, outcome, running, waits) in [
            ("ab", "installed", "0.5.3", true),
            ("ab", "installed", "0.5.2", false),
            // What was told is another answer: it says nothing about this one.
            ("cd", "installed", "0.5.2", true),
            ("ab", "install_failed", "0.5.2", true),
        ] {
            let told = Told {
                id: id.repeat(16),
                outcome: outcome.into(),
                running: running.into(),
            };
            let bin = e.n().bin().unwrap();
            e.n().write(Some(&bin), TOLD, &told).unwrap();
            assert_eq!(e.n().awaits_windows(), waits, "{told:?}");
            assert_eq!(noticed(), waits, "{told:?}");
        }
    }

    /// Only the request that got the old answer goes: one written since
    /// stays.
    #[tokio::test]
    async fn a_request_written_since_isnt_taken_back() {
        let e = Env::installing();
        handed_over(&e).await;
        until("handed", || lock(&e.n().inner.handed).is_some()).await;
        let path = request(&e);
        let mut r: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        r["id"] = json!("cd".repeat(16));
        std::fs::write(&path, r.to_string()).unwrap();
        let now = e.now.load(std::sync::atomic::Ordering::SeqCst);
        waits_for_a_restart(path.parent().unwrap(), now);
        until("its end", || !e.n().handed_unanswered()).await;
        assert_eq!(pending_request(e.dir.path()).unwrap().id, "cd".repeat(16));
    }

    /// The helper's task doesn't start: no step is published, and what the
    /// helper says later is still told.
    #[tokio::test]
    async fn a_failed_start_publishes_no_step() {
        let e = offered_a_fix().await;
        plan(&e, "0.5.2", "0.5.3", None);
        e.start_fails
            .store(true, std::sync::atomic::Ordering::SeqCst);
        UpdatesApi::rollback(e.n()).await.unwrap_err();
        assert!(failures(&e).is_empty(), "the answer to the request says it");
        e.n()
            .install_request("0.5.4".into(), InstallWhen::Now, false)
            .await
            .unwrap();
        until("the end", || failed_with(&e, "0.5.4", "helper_unavailable")).await;
        for step in [UpdatesState::Restarting, UpdatesState::Installing] {
            assert!(!e.states().iter().any(|(s, _)| *s == step), "{step:?}");
        }
        assert!(lock(&e.n().inner.handed).is_none());
        answered(&e, "refused", "0.5.4", NOW);
        looked(&e);
        assert!(failed_with(&e, "0.5.4", "refused"));
    }

    /// Each kind has its own log event, and what waits for Windows none.
    #[tokio::test]
    async fn the_log_tells_an_install_from_a_rollback() {
        crate::test_log::install();
        let e = Env::new(Mode::Notify, InstallKind::Msi);
        for (rollback, code) in [
            (true, "log_test_rollback"),
            (false, "log_test_install"),
            (true, ROLLBACK_PENDING),
            (false, INSTALL_RESTART),
        ] {
            e.n().missed(rollback, &v("0.5.4"), code);
        }
        assert_eq!(failures(&e).len(), 4, "all are published");
        let log = crate::test_log::text();
        let events = |code: &str| {
            log.lines()
                .filter(|l| l.contains(code))
                .map(|l| {
                    (
                        l.contains("update.rollback_failed"),
                        l.contains("update.install_failed"),
                    )
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(events("log_test_rollback"), [(true, false)]);
        assert_eq!(events("log_test_install"), [(false, true)]);
        // Of any test in this process.
        for code in [ROLLBACK_PENDING, INSTALL_RESTART] {
            assert!(events(code).iter().all(|e| *e == (false, false)), "{code}");
        }
    }

    /// After a restart of the service, a Roll back that was answered isn't
    /// waited for, and one whose file says it was asked in the future (the
    /// clock was set back) is waited for from now.
    #[tokio::test]
    async fn a_rollback_is_waited_for_again_only_while_it_can_be() {
        use std::sync::atomic::Ordering::SeqCst;
        let mut e = Env::installing();
        plan(&e, "0.5.2", "0.5.3", None);
        UpdatesApi::rollback(e.n()).await.unwrap();
        std::fs::File::options()
            .write(true)
            .open(request(&e))
            .unwrap()
            .set_modified(
                std::time::UNIX_EPOCH + Duration::from_secs(u64::try_from(NOW).unwrap() + 900_000),
            )
            .unwrap();
        restart(&mut e);
        e.now.store(NOW, SeqCst);
        e.n().resume_rollback();
        assert_eq!(lock(&e.n().inner.handed).as_ref().unwrap().at, NOW);
        let id = pending_request(e.dir.path()).unwrap().answer_id();
        restart(&mut e);
        answered_to(&e, &id, "refused", "0.5.3", NOW);
        e.n().resume_rollback();
        assert!(lock(&e.n().inner.handed).is_none());
    }

    /// The helper answers before its start returns, and another page's
    /// status sees that answer first: the step is still published before its
    /// end, once each.
    #[tokio::test]
    async fn an_answer_that_beats_the_step_is_told_after_it() {
        for rollback in [false, true] {
            let e = offered_a_fix().await;
            plan(&e, "0.5.2", "0.5.3", None);
            let (n, dir) = (e.n().clone(), e.dir.path().to_path_buf());
            *lock(&e.on_start) = Some(Box::new(move || {
                let updates = dir.join(super::super::msi::UPDATES);
                let r = pending_request(&dir).unwrap();
                let version = if rollback { "0.5.3" } else { "0.5.4" };
                let a = json!({"format": 1, "id": r.answer_id(), "version": version,
                    "outcome": "refused", "at": (n.inner.clock)()});
                std::fs::write(updates.join(super::super::msi::RESULT), a.to_string()).unwrap();
                n.look();
            }));
            let step = if rollback {
                UpdatesApi::rollback(e.n()).await.unwrap();
                (UpdatesState::Restarting, Some("0.5.2".to_string()))
            } else {
                e.n()
                    .install_request("0.5.4".into(), InstallWhen::Now, false)
                    .await
                    .unwrap();
                (UpdatesState::Installing, Some("0.5.4".to_string()))
            };
            until("the end", || !failures(&e).is_empty()).await;
            looked(&e);
            assert_eq!(failures(&e).len(), 1);
            let states = e.states();
            assert_eq!(states.last().unwrap().0, UpdatesState::Failed, "{states:?}");
            assert_eq!(states[states.len() - 2], step, "{states:?}");
            *lock(&e.on_start) = None;
        }
    }

    /// What's published: a code this build knows, otherwise the outcome,
    /// never the file's own text. A rollback that halted after its first step
    /// isn't told as one that changed nothing.
    #[tokio::test]
    async fn an_answers_own_text_goes_nowhere() {
        for (outcome, code, said) in [
            ("refused", Some("no_artifact"), "no_artifact"),
            (
                "refused",
                Some(super::super::msi::NO_WAY_BACK),
                "rollback_unavailable",
            ),
            ("refused", Some("C:\\Users\\someone"), "refused"),
            ("install_failed", Some("1603"), "install_failed"),
            ("copy_refused", Some(OWNERS_UNCONFIRMED), OWNERS_UNCONFIRMED),
        ] {
            let e = Env::new(Mode::Notify, InstallKind::Msi);
            answered_as(&e, &"ab".repeat(16), outcome, "0.5.4", NOW, code, None);
            looked(&e);
            assert_eq!(
                failures(&e),
                [(Some("0.5.4".into()), Some(said.into()))],
                "{outcome} {code:?}"
            );
        }
        let e = Env::new(Mode::Notify, InstallKind::Msi);
        let id = format!("manual-{}", "ab".repeat(16));
        let detail = Some("It stopped after step 3 of 5: x.");
        answered_as(&e, &id, ROLLBACK_HALTED, "0.5.3", NOW, None, detail);
        looked(&e);
        assert!(failures(&e).is_empty());
    }

    /// The service restarts while a Roll back waits for the helper, which
    /// never answers: the new run tells it, 30 minutes after it was asked, and
    /// takes the request back.
    #[tokio::test]
    async fn a_rollback_nobody_answers_is_told_after_a_restart_too() {
        use std::sync::atomic::Ordering::SeqCst;
        let mut e = Env::installing();
        plan(&e, "0.5.2", "0.5.3", None);
        UpdatesApi::rollback(e.n()).await.unwrap();
        let request = e
            .dir
            .path()
            .join(super::super::msi::UPDATES)
            .join(super::super::msi::REQUEST);
        std::fs::File::options()
            .write(true)
            .open(&request)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + Duration::from_secs(u64::try_from(NOW).unwrap()))
            .unwrap();
        restart(&mut e);
        e.now.store(NOW + HANDED_FOR, SeqCst);
        e.n().announce_start();
        assert!(e.n().handed_unanswered());
        assert!(failures(&e).is_empty());
        e.now.store(NOW + HANDED_FOR + 1, SeqCst);
        until("the end of the wait", || !e.n().handed_unanswered()).await;
        until("told", || !failures(&e).is_empty()).await;
        assert_eq!(
            failures(&e),
            [(Some("0.5.3".into()), Some(HELPER_UNANSWERED.into()))]
        );
        assert!(!request.exists(), "taken back");
    }

    /// Install now, refused by the helper while the service runs: the screen,
    /// left at `installing`, hears of it without asking.
    #[tokio::test]
    async fn a_refused_install_ends_installing() {
        let e = offered_a_fix().await;
        e.n()
            .install_request("0.5.4".into(), InstallWhen::Now, false)
            .await
            .unwrap();
        until("installing", || {
            e.states()
                .contains(&(UpdatesState::Installing, Some("0.5.4".into())))
        })
        .await;
        let now = e.now.load(std::sync::atomic::Ordering::SeqCst);
        answered_to(&e, &request_of(&e).unwrap().id, "refused", "0.5.4", now);
        until("the refusal", || failed_with(&e, "0.5.4", "refused")).await;
        assert_eq!(failures(&e).len(), 1);
    }

    /// Each answer that ends an install becomes exactly one entry, and a
    /// second look (the next start) adds none; any other answer, none.
    #[tokio::test]
    async fn a_finished_answer_becomes_one_history_entry() {
        for (outcome, result, reason) in [
            ("installed", "installed", None),
            ("install_failed", "failed", Some("install_failed")),
            ("rolled_back", "rolled_back", Some("selftest")),
            ("rollback_halted", "failed", Some("rollback_halted")),
            ("install_interrupted", "failed", Some("install_interrupted")),
        ] {
            let mut e = Env::new(Mode::Notify, InstallKind::Msi);
            answered(&e, outcome, "0.5.4", NOW - 10);
            e.n().announce_start();
            restart(&mut e);
            e.n().announce_start();
            assert_eq!(
                history_of(&e),
                [("0.5.4".into(), result.into(), reason.map(String::from))],
                "{outcome}"
            );
        }
        for outcome in [
            "install_blocked",
            "installer_busy",
            "rollback_pending",
            "refused",
        ] {
            let e = Env::new(Mode::Notify, InstallKind::Msi);
            answered(&e, outcome, "0.5.4", NOW - 10);
            e.n().announce_start();
            assert!(history_of(&e).is_empty(), "{outcome}");
            assert!(!e.bin_file(history::FILE).exists());
        }
    }

    /// A rollback is announced once: the history says so, and
    /// `rolled_back_seen` keeps it from being announced at the next start.
    /// Its notice stays while it's the newest entry.
    #[tokio::test]
    async fn rolled_back_is_published_once() {
        let mut e = Env::new(Mode::Notify, InstallKind::Msi);
        answered(&e, "rolled_back", "0.5.4", NOW - 10);
        let rolled_back = |e: &Env| {
            e.states()
                .iter()
                .filter(|(s, _)| *s == UpdatesState::RolledBack)
                .count()
        };
        e.n().announce_start();
        assert_eq!(rolled_back(&e), 1);
        assert_eq!(
            e.states().last().unwrap(),
            &(UpdatesState::RolledBack, Some("0.5.4".into()))
        );
        restart(&mut e);
        e.n().announce_start();
        assert_eq!(rolled_back(&e), 1);
        assert!(Env::notices(&e.status()).contains(&"rolled_back"));
        // A later rollback is new: announced too.
        answered_to(&e, &"cd".repeat(16), "rolled_back", "0.5.5", NOW - 5);
        restart(&mut e);
        e.n().announce_start();
        assert_eq!(rolled_back(&e), 2);
        // Installed since: not the newest any more, so no notice.
        answered_to(&e, &"ef".repeat(16), "installed", "0.5.6", NOW - 1);
        restart(&mut e);
        e.n().announce_start();
        assert!(!Env::notices(&e.status()).contains(&"rolled_back"));
        assert_eq!(rolled_back(&e), 2);
    }

    /// A damaged history shows as empty, is logged at the start, and the
    /// next answer starts it again.
    #[tokio::test]
    async fn a_damaged_history_shows_empty_and_is_logged() {
        crate::test_log::install();
        let e = Env::new(Mode::Notify, InstallKind::Msi);
        std::fs::create_dir_all(e.bin_file("").parent().unwrap()).unwrap();
        std::fs::write(e.bin_file(history::FILE), b"{\"entries\": [damaged").unwrap();
        assert!(history_of(&e).is_empty());
        answered(&e, "installed", "0.5.4", NOW - 10);
        e.n().announce_start();
        assert!(crate::test_log::text().contains("update.history_unreadable"));
        assert_eq!(history_of(&e).len(), 1);
    }

    /// The real order: the helper answers once the service it installed is
    /// up, so after the notifier's start. The next status records it and
    /// announces a rollback, once, and `install_failed`'s notice (which
    /// asks for the build that failed) isn't shown after a rollback.
    #[tokio::test]
    async fn an_answer_after_the_start_is_recorded_at_the_next_status() {
        let e = Env::new(Mode::Notify, InstallKind::Msi);
        e.n().announce_start();
        answered(&e, "rolled_back", "0.5.4", NOW - 10);
        let rolled_back = |e: &Env| {
            e.states()
                .iter()
                .filter(|(s, _)| *s == UpdatesState::RolledBack)
                .count()
        };
        for _ in 0..3 {
            let s = UpdatesApi::status(e.n()).await;
            assert_eq!(s.history.len(), 1);
            assert!(
                s.notices.contains(&"rolled_back".to_string()),
                "{:?}",
                s.notices
            );
            assert!(
                !s.notices.contains(&"install_failed".to_string()),
                "{:?}",
                s.notices
            );
        }
        assert_eq!(rolled_back(&e), 1);
    }

    /// `rolled_back_seen` can't be saved: still announced once in this
    /// process, not at every status.
    #[tokio::test]
    async fn an_unsaved_announcement_is_still_made_once() {
        let e = Env::new(Mode::Notify, InstallKind::Msi);
        e.n().bin().unwrap();
        std::fs::write(
            e.bin_file(history::FILE),
            br#"{"entries":[{"version":"0.5.4","from":"0.5.3","at":5,"result":"rolled_back"}]}"#,
        )
        .unwrap();
        *lock(&e.fail) = Some(Step::Rename);
        for _ in 0..3 {
            UpdatesApi::status(e.n()).await;
        }
        let n = e
            .states()
            .iter()
            .filter(|(s, _)| *s == UpdatesState::RolledBack)
            .count();
        assert_eq!(n, 1);
    }

    /// Install now's hand-over removes the helper's last answer: it's
    /// recorded first.
    #[tokio::test]
    async fn the_last_answer_is_recorded_before_a_hand_over_removes_it() {
        let e = Env::installing();
        answered(&e, "install_failed", "0.5.4", NOW - 10);
        handed_over(&e).await;
        let updates = e.dir.path().join(super::super::msi::UPDATES);
        assert!(!updates.join(super::super::msi::RESULT).exists());
        assert_eq!(
            history_of(&e),
            [(
                "0.5.4".into(),
                "failed".into(),
                Some("install_failed".into())
            )]
        );
    }

    /// The check loop looks at each wake, with no status asked for: here a
    /// settings change wakes it, with updates Off.
    #[tokio::test]
    async fn the_check_loop_records_an_answer_at_its_next_wake() {
        let e = Env::new(Mode::Off, InstallKind::Msi);
        let (stop, stopped) = watch::channel(false);
        let task = e.n().spawn(stopped);
        let deadline = Instant::now() + Duration::from_secs(20);
        // The start's look has run (it found nothing) before the answer.
        let looks = || e.n().inner.looks.load(std::sync::atomic::Ordering::SeqCst);
        while looks() == 0 {
            assert!(Instant::now() < deadline, "the start never looked");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        answered(&e, "installed", "0.5.4", NOW - 10);
        let recorded = || {
            history::read(&Bin::open(e.dir.path()).unwrap())
                .unwrap_or_default()
                .entries
                .len()
        };
        while recorded() == 0 {
            e.settings.send_modify(|s| s.level = Level::All);
            assert!(Instant::now() < deadline, "the loop never looked");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        stop.send(true).unwrap();
        task.await.unwrap();
    }

    /// With updates Off there's no check to wait for, but the loop still
    /// wakes to look (at most [`MAX_SLEEP`] apart; shorter here).
    #[tokio::test]
    async fn with_updates_off_the_loop_still_looks() {
        let e = Env::new(Mode::Off, InstallKind::Msi);
        e.n()
            .inner
            .look_every
            .store(20, std::sync::atomic::Ordering::Relaxed);
        let (stop, stopped) = watch::channel(false);
        let task = e.n().spawn(stopped);
        let looks = || e.n().inner.looks.load(std::sync::atomic::Ordering::SeqCst);
        let deadline = Instant::now() + Duration::from_secs(20);
        // The start's look and the loop's first, both before the answer.
        while looks() < 2 {
            assert!(Instant::now() < deadline, "no looks");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        answered(&e, "installed", "0.5.4", NOW - 10);
        let bin = Bin::open(e.dir.path()).unwrap();
        while history::read(&bin).unwrap_or_default().entries.is_empty() {
            assert!(Instant::now() < deadline, "Off never looked again");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        stop.send(true).unwrap();
        task.await.unwrap();
    }

    /// The look before a hand-over fails to record the answer: it's kept,
    /// and the next look records it, though the hand-over removed it.
    #[tokio::test]
    async fn an_answer_whose_record_failed_is_kept_until_it_is_recorded() {
        let e = Env::installing();
        e.n().bin().unwrap();
        answered(&e, "install_failed", "0.5.4", NOW - 10);
        // `history.json` can't be written: a folder in its place.
        std::fs::create_dir(e.bin_file(history::FILE)).unwrap();
        handed_over(&e).await;
        let updates = e.dir.path().join(super::super::msi::UPDATES);
        assert!(!updates.join(super::super::msi::RESULT).exists());
        std::fs::remove_dir(e.bin_file(history::FILE)).unwrap();
        let s = UpdatesApi::status(e.n()).await;
        assert_eq!(s.history.len(), 1);
        assert_eq!(s.history[0].result, "failed");
    }

    /// While the write keeps failing, a kept answer that's still in
    /// `result.json` is tried once a look, not twice (nor logged twice).
    #[tokio::test]
    async fn a_kept_answer_still_in_the_file_is_tried_once() {
        let e = Env::new(Mode::Notify, InstallKind::Msi);
        e.n().bin().unwrap();
        answered(&e, "install_failed", "0.5.4", NOW - 10);
        std::fs::create_dir(e.bin_file(history::FILE)).unwrap();
        e.n().look();
        let tried = || e.n().inner.tried.load(std::sync::atomic::Ordering::SeqCst);
        let before = tried();
        e.n().look();
        assert_eq!(tried() - before, 1);
    }

    /// Two different answers whose records failed: the newer is kept, so
    /// a hand-over that removes it from `result.json` doesn't lose it.
    #[tokio::test]
    async fn of_two_failed_answers_the_newer_is_kept() {
        let e = Env::new(Mode::Notify, InstallKind::Msi);
        e.n().bin().unwrap();
        std::fs::create_dir(e.bin_file(history::FILE)).unwrap();
        answered(&e, "install_failed", "0.5.4", NOW - 10);
        e.n().look();
        answered_to(&e, &"cd".repeat(16), "rolled_back", "0.5.5", NOW - 5);
        e.n().look();
        // As a hand-over does.
        let updates = e.dir.path().join(super::super::msi::UPDATES);
        std::fs::remove_file(updates.join(super::super::msi::RESULT)).unwrap();
        std::fs::remove_dir(e.bin_file(history::FILE)).unwrap();
        e.n().look();
        assert_eq!(
            history_of(&e),
            [(
                "0.5.5".into(),
                "rolled_back".into(),
                Some("selftest".into())
            )]
        );
    }

    /// The service's start records the answer through `spawn`.
    #[tokio::test]
    async fn the_start_records_the_last_answer() {
        let e = Env::new(Mode::Off, InstallKind::Msi);
        answered(&e, "installed", "0.5.4", NOW - 10);
        let (stop, stopped) = watch::channel(false);
        let task = e.n().spawn(stopped);
        let deadline = Instant::now() + Duration::from_secs(20);
        while history_of(&e).is_empty() {
            assert!(Instant::now() < deadline, "the start recorded nothing");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        stop.send(true).unwrap();
        task.await.unwrap();
    }

    /// Clear history removes the file, acknowledged; a failed removal is
    /// `not_saved` and keeps it.
    #[tokio::test]
    async fn clear_history_is_acknowledged() {
        let mut e = Env::new(Mode::Notify, InstallKind::Msi);
        answered(&e, "installed", "0.5.4", NOW - 10);
        e.n().announce_start();
        *lock(&e.fail) = Some(Step::Rename);
        assert!(matches!(e.n().clear_history(), Err(UpdatesError::NotSaved)));
        assert_eq!(history_of(&e).len(), 1);
        *lock(&e.fail) = None;
        assert!(e.n().clear_history().unwrap().history.is_empty());
        assert!(!e.bin_file(history::FILE).exists());
        // The answer is still the helper's last, but it was recorded: the
        // next start doesn't bring it back.
        restart(&mut e);
        e.n().announce_start();
        assert!(history_of(&e).is_empty());
    }

    /// The same files as the Unix engine, both ways.
    #[test]
    fn updater_json_reads_the_unix_engines_fields() {
        let u: Updater = serde_json::from_str(
            r#"{"format":1,"checked_at":1,"next_check_at":2,"paused_until":3,"error":null,
                "queued":"0.5.4","rolled_back_seen":9}"#,
        )
        .unwrap();
        assert_eq!(u.queued.as_deref(), Some("0.5.4"));
        assert!(serde_json::from_str::<Updater>(r#"{"format":1,"x":1}"#).is_err());
    }

    /// Install (the MSI): the pinned MSI is downloaded, handed over with
    /// the envelope and a request, and the helper's task started.
    #[tokio::test]
    async fn install_hands_the_msi_to_the_helper() {
        let e = Env::installing();
        e.serve(Channel::Stable, vec![release_with("0.5.4", &["msi"])]);
        let url = "https://github.com/dvortsis/lodestar-v2/releases/download/v0.5.4/lodestar.msi";
        e.downloads.serve(url, 200, None, b"x");
        let status = e.check().await;
        assert_eq!(status["capability"]["can_install"], true, "{status}");
        assert_eq!(status["capability"]["reason"], Value::Null);
        let answer = e
            .n()
            .install_request("0.5.4".into(), InstallWhen::Now, false)
            .await
            .unwrap();
        assert_eq!(answer.installing.unwrap().version, "0.5.4");
        // The background half: wait for the helper's start, with a deadline.
        let deadline = Instant::now() + Duration::from_secs(10);
        while e.started.load(std::sync::atomic::Ordering::SeqCst) == 0 {
            assert!(Instant::now() < deadline, "the helper wasn't started");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let updates = e.dir.path().join(super::super::msi::UPDATES);
        assert_eq!(
            std::fs::read(updates.join("lodestar-0.5.4.msi")).unwrap(),
            b"x"
        );
        let req = std::fs::read(updates.join(super::super::msi::REQUEST)).unwrap();
        let (r, v) = super::super::msi::parse_request(&req).unwrap();
        assert_eq!((r.channel, v), (Channel::Stable, Version::new(0, 5, 4)));
        // The envelope is the one checked, byte for byte.
        let envelope = std::fs::read(updates.join(super::super::msi::ENVELOPE)).unwrap();
        assert_eq!(Some(envelope), lock(&e.n().inner.found).envelope.clone());
        assert!(
            e.states()
                .contains(&(UpdatesState::Installing, Some("0.5.4".into())))
        );
    }

    /// The portable install's system side, for the notifier's tests.
    struct PortableSys {
        program: PathBuf,
        private: std::sync::atomic::AtomicBool,
        restarts: std::sync::atomic::AtomicUsize,
    }

    impl super::super::portable::Sys for PortableSys {
        fn program(&self) -> PathBuf {
            self.program.clone()
        }
        fn version(&self) -> String {
            "0.5.3".into()
        }
        fn bin_private(&self, _: &Path) -> Result<(), String> {
            if self.private.load(std::sync::atomic::Ordering::SeqCst) {
                Ok(())
            } else {
                Err("shared".into())
            }
        }
        fn create_bin(&self, dir: &Path) -> std::io::Result<()> {
            std::fs::create_dir(dir)
        }
        fn restart(&self) -> std::io::Result<()> {
            self.restarts
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }
    }

    /// A portable build's notifier, its app folder beside its data.
    fn portable_env(mode: Mode) -> (Env, Arc<PortableSys>, PathBuf) {
        let mut e = Env::new(mode, InstallKind::Portable);
        let app = e.dir.path().join("app");
        std::fs::create_dir_all(app.join("data")).unwrap();
        std::fs::write(app.join("lodestar.exe"), b"old").unwrap();
        let sys = Arc::new(PortableSys {
            program: app.join("lodestar.exe"),
            private: true.into(),
            restarts: Default::default(),
        });
        e.installer = true;
        e.portable = Some(sys.clone());
        e.data = Some(app.join("data"));
        e.n = None;
        e.n = Some(e.open(InstallKind::Portable));
        let bin = app.join("data").join("bin");
        (e, sys, bin)
    }

    /// An unsaved trust state is kept until it's saved: each check until
    /// then judges by it, one that finds no list too, and the portable
    /// build installs nothing.
    #[tokio::test]
    async fn an_unsaved_trust_state_is_kept_until_its_saved() {
        use lodestar_update::testing::statement;
        for (start, no_list) in [
            ("none", false),
            ("none", true),
            ("older", false),
            ("older", true),
            ("damaged", false),
            ("damaged", true),
        ] {
            let damaged = start == "damaged";
            let (e, _, bin) = portable_env(Mode::Notify);
            let path = bin.join(trust_file::FILE);
            let tmp = bin.join(".trust.json.tmp");
            if start == "older" {
                let mut older = lodestar_update::TrustState::default();
                let mark = older.channels.entry(Channel::Stable).or_default();
                mark.hwm_ts = NOW as u64 - 7_200;
                std::fs::write(&path, older.to_bytes().unwrap()).unwrap();
            }
            if damaged {
                std::fs::write(&path, b"{ damaged").unwrap();
            } else {
                std::fs::create_dir(&tmp).unwrap();
            }
            let blocked = json!(if damaged {
                "trust_damaged"
            } else {
                "trust_not_saved"
            });
            let reason = || e.status()["capability"]["reason"].clone();
            let error = || e.status()["status"]["error"].clone();
            let role = lodestar_update::Role::Release;
            let rot = statement(&e.trust.recovery, 1, role, &successor().public(), 1);
            let mut m = manifest(Channel::Stable, NOW as u64 - 100, "0.0.1", b"x");
            m["releases"] = json!([release_with("0.5.5", &["portable"])]);
            m["statements"] = json!([rot]);
            let list = successor().signed(&bytes(&m));
            e.fake.serve(STABLE, 200, None, &envelope(&list, None));
            e.recheck().await;
            assert_eq!((error(), reason()), (Value::Null, blocked.clone()));
            let last = if no_list {
                e.fake.serve(STABLE, 404, None, b"");
                "http_status"
            } else {
                let unknown = lodestar_update::testing::TestKey::new(9).signed(&bytes(&m));
                e.fake.serve(STABLE, 200, None, &envelope(&unknown, None));
                "unknown_key"
            };
            e.recheck().await;
            assert_eq!((error(), reason()), (json!(last), blocked), "{start}");
            assert!(e.n().inner.unsaved.any());
            // It can be saved again.
            if damaged {
                std::fs::remove_file(&path).unwrap();
            } else {
                std::fs::remove_dir(&tmp).unwrap();
            }
            e.recheck().await;
            assert_eq!((error(), reason()), (json!(last), Value::Null));
            let saved = trust_file::load(&bin, &e.trust.embedded(vec![]), &[]);
            assert_eq!(saved.state().seq, 1);
            let mark = saved.state().marks(Channel::Stable).hwm_ts;
            assert_eq!(mark, NOW as u64 - 100);
        }
    }

    /// Install now asks again whether this installation can install once no
    /// check runs.
    #[tokio::test]
    async fn install_now_asks_again_once_no_check_runs() {
        /// A `bin` that's private for the first question only.
        struct Once(Arc<PortableSys>, std::sync::atomic::AtomicBool);
        impl super::super::portable::Sys for Once {
            fn program(&self) -> PathBuf {
                self.0.program()
            }
            fn version(&self) -> String {
                self.0.version()
            }
            fn bin_private(&self, _: &Path) -> Result<(), String> {
                let first = self.1.swap(false, std::sync::atomic::Ordering::SeqCst);
                first.then_some(()).ok_or_else(|| "shared".into())
            }
            fn create_bin(&self, dir: &Path) -> std::io::Result<()> {
                self.0.create_bin(dir)
            }
            fn restart(&self) -> std::io::Result<()> {
                self.0.restart()
            }
        }
        let (mut e, sys, _) = portable_env(Mode::Notify);
        let once = Arc::new(Once(sys, true.into()));
        e.portable = Some(once.clone());
        e.n = None;
        e.n = Some(e.open(InstallKind::Portable));
        e.serve(Channel::Stable, vec![release_with("0.5.5", &["portable"])]);
        e.recheck().await;
        once.1.store(true, std::sync::atomic::Ordering::SeqCst);
        let n = e.n();
        let refused = n.install_request("0.5.5".into(), InstallWhen::Now, false);
        assert_eq!(
            refused.await.unwrap_err(),
            UpdatesError::InstallUnavailable("bin_not_private")
        );
        assert!(!once.1.load(std::sync::atomic::Ordering::SeqCst), "asked");
    }

    /// The portable build: Install offered only with a private `bin`, the
    /// zip downloaded and handed to its own steps, which refuse a zip that
    /// isn't the release's; nothing restarts and the program stays.
    #[tokio::test]
    async fn the_portable_build_installs_through_its_own_steps() {
        let mut e = Env::new(Mode::Notify, InstallKind::Portable);
        let app = e.dir.path().join("app");
        std::fs::create_dir_all(app.join("data")).unwrap();
        std::fs::write(app.join("lodestar.exe"), b"old").unwrap();
        let sys = Arc::new(PortableSys {
            program: app.join("lodestar.exe"),
            private: true.into(),
            restarts: Default::default(),
        });
        e.installer = true;
        e.portable = Some(sys.clone());
        e.data = Some(app.join("data"));
        e.n = None;
        // While another process holds `<data>\bin\.lock`, it isn't offered.
        {
            let other = crate::update::layout::Bin::open(&app.join("data")).unwrap();
            let held = other.lock().unwrap().unwrap();
            let busy = e.open(InstallKind::Portable);
            let reason =
                serde_json::to_value(busy.status()).unwrap()["capability"]["reason"].clone();
            assert_eq!(reason, "bin_unavailable");
            drop(busy);
            drop(held);
        }
        e.n = Some(e.open(InstallKind::Portable));
        e.serve(Channel::Stable, vec![release_with("0.5.5", &["portable"])]);
        let url = "https://github.com/dvortsis/lodestar-v2/releases/download/v0.5.5/lodestar.zip";
        e.downloads.serve(url, 200, None, b"x");
        // Not while the trust state is damaged, nor while it can't be
        // saved (a folder in the temporary file's place).
        let trust = app.join("data").join("bin").join(trust_file::FILE);
        let tmp = trust.with_file_name(".trust.json.tmp");
        std::fs::write(&trust, b"{ damaged").unwrap();
        e.check().await;
        for reason in ["trust_damaged", "trust_not_saved"] {
            let status = e.status();
            assert_eq!(status["capability"]["reason"], reason, "{status}");
            let n = e.n();
            let refused = n.install_request("0.5.5".into(), InstallWhen::Now, false);
            let refused = refused.await.unwrap_err();
            assert_eq!(refused, UpdatesError::InstallUnavailable(reason));
            if trust.exists() {
                std::fs::remove_file(&trust).unwrap();
                std::fs::create_dir(&tmp).unwrap();
                e.recheck().await;
            }
        }
        std::fs::remove_dir(&tmp).unwrap();
        e.recheck().await;
        let status = e.status();
        assert_eq!(status["capability"]["reason"], Value::Null, "{status}");
        sys.private
            .store(false, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(e.status()["capability"]["reason"], "bin_not_private");
        let refused = e
            .n()
            .install_request("0.5.5".into(), InstallWhen::Now, false)
            .await;
        assert!(refused.is_err());
        sys.private.store(true, std::sync::atomic::Ordering::SeqCst);
        e.n()
            .install_request("0.5.5".into(), InstallWhen::Now, false)
            .await
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let failed = || {
            lock(&e.events).iter().any(|ev| {
                ev.state == UpdatesState::Failed && ev.error.as_deref() == Some("zip_refused")
            })
        };
        while !failed() {
            assert!(Instant::now() < deadline, "no failure: {:?}", e.states());
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(std::fs::read(app.join("lodestar.exe")).unwrap(), b"old");
        // Who signed the list is recorded beside it, for a later notice.
        let signers = app.join("data").join("bin");
        let signers = signers.join(super::super::signer::SIGNERS);
        let old = e.trust.release.public().id();
        let read: Value = serde_json::from_slice(&std::fs::read(&signers).unwrap()).unwrap();
        assert_eq!(read, record(&[("0.5.5", &old)]));
        std::fs::write(&signers, record(&[("0.5.3", &old)]).to_string()).unwrap();
        assert_eq!(e.status()["running"]["revoked_key"], false);
        let state = lodestar_update::TrustState::rebuild(
            &e.trust.embedded(vec![lodestar_update::testing::statement(
                &e.trust.recovery,
                1,
                lodestar_update::Role::Release,
                &successor().public(),
                1,
            )]),
            &[],
        )
        .unwrap();
        let trust = signers.with_file_name(trust_file::FILE);
        std::fs::write(trust, state.to_bytes().unwrap()).unwrap();
        *lock(&e.n().inner.trust) = None;
        assert!(Env::notices(&e.status()).contains(&REVOKED_KEY));
        assert!(!app.join("data").join("bin").join("portable.json").exists());
        assert_eq!(sys.restarts.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert!(
            e.downloads
                .asked
                .lock()
                .unwrap()
                .iter()
                .any(|u| u.contains("lodestar.zip"))
        );
    }

    /// The helper's last answer, for a newer version: a blocked install
    /// has its own notice, any other miss `install_failed`, an install or
    /// an older version none.
    #[tokio::test]
    async fn a_blocked_install_has_its_own_notice() {
        let e = Env::installing();
        let updates = e.dir.path().join(super::super::msi::UPDATES);
        std::fs::create_dir_all(&updates).unwrap();
        let answer = |outcome: &str, version: &str| {
            let a = json!({"format": 1, "id": "ab".repeat(16), "version": version,
                "outcome": outcome, "at": 1});
            std::fs::write(updates.join(super::super::msi::RESULT), a.to_string()).unwrap();
            Env::notices(&e.status())
                .iter()
                .map(|n| n.to_string())
                .collect::<Vec<_>>()
        };
        let has = |n: &[String], c: &str| n.iter().any(|x| x == c);
        let pending = |id: &str| {
            let r = json!({"format": 1, "id": id, "version": "0.5.4", "channel": "stable"});
            std::fs::write(updates.join(super::super::msi::REQUEST), r.to_string()).unwrap();
        };
        // Blocked, with its request still waiting for the retry.
        pending(&"ab".repeat(16));
        let n = answer("install_blocked", "0.5.4");
        assert!(
            has(&n, "install_blocked") && !has(&n, "install_failed"),
            "{n:?}"
        );
        // The same while updates are already Off: switching off or pausing
        // can't cancel it from there, so it has words of its own.
        e.settings.send_modify(|s| s.mode = Mode::Off);
        let n = answer("install_blocked", "0.5.4");
        assert!(
            has(&n, "install_blocked_off") && !has(&n, "install_blocked"),
            "{n:?}"
        );
        e.settings.send_modify(|s| s.mode = Mode::Notify);
        // Blocked, but its request was taken back (Off, a pause) or is
        // another one: no retry is coming, so no "tries again".
        for other in [None, Some("cd".repeat(16))] {
            match &other {
                Some(id) => pending(id),
                None => std::fs::remove_file(updates.join(super::super::msi::REQUEST)).unwrap(),
            }
            let n = answer("install_blocked", "0.5.4");
            assert!(
                has(&n, "install_failed") && !has(&n, "install_blocked"),
                "{other:?}: {n:?}"
            );
        }
        let n = answer("install_failed", "0.5.4");
        assert!(
            has(&n, "install_failed") && !has(&n, "install_blocked"),
            "{n:?}"
        );
        for (outcome, version) in [("installed", "0.5.4"), ("install_blocked", "0.5.3")] {
            let n = answer(outcome, version);
            assert!(
                !has(&n, "install_blocked") && !has(&n, "install_failed"),
                "{n:?}"
            );
        }
    }

    /// The helper's refusal for owners it couldn't confirm, for a newer
    /// version, has its own notice in place of `install_failed`, whether
    /// the run itself refused (`refused`) or its copy did
    /// (`copy_refused`); any other refusal, and that one for an older
    /// version, keeps the notices it had.
    #[tokio::test]
    async fn a_refusal_for_unconfirmed_owners_has_its_own_notice() {
        let e = Env::installing();
        let updates = e.dir.path().join(super::super::msi::UPDATES);
        std::fs::create_dir_all(&updates).unwrap();
        let answer = |outcome: &str, code: Option<&str>, version: &str| {
            let a = json!({"format": 1, "id": "ab".repeat(16), "version": version,
                "outcome": outcome, "code": code, "at": 1});
            std::fs::write(updates.join(super::super::msi::RESULT), a.to_string()).unwrap();
            Env::notices(&e.status())
                .iter()
                .map(|n| n.to_string())
                .collect::<Vec<_>>()
        };
        let has = |n: &[String], c: &str| n.iter().any(|x| x == c);
        for outcome in ["refused", "copy_refused"] {
            let n = answer(outcome, Some(OWNERS_UNCONFIRMED), "0.5.4");
            assert!(
                has(&n, INSTALL_REFUSED_OWNERS) && !has(&n, "install_failed"),
                "{outcome}: {n:?}"
            );
        }
        for (outcome, code) in [
            ("refused", Some("service_processes")),
            ("refused", None),
            ("copy_refused", Some("helper_running")),
            ("copy_refused", None),
            ("install_failed", Some(OWNERS_UNCONFIRMED)),
        ] {
            let n = answer(outcome, code, "0.5.4");
            assert!(
                has(&n, "install_failed") && !has(&n, INSTALL_REFUSED_OWNERS),
                "{outcome} {code:?}: {n:?}"
            );
        }
        for outcome in ["refused", "copy_refused"] {
            let n = answer(outcome, Some(OWNERS_UNCONFIRMED), "0.5.3");
            assert!(
                !has(&n, INSTALL_REFUSED_OWNERS) && !has(&n, "install_failed"),
                "{outcome}: {n:?}"
            );
        }
    }

    // ---- Install now respects Off and a pause (#677's flag) ----

    const MSI_URL: &str =
        "https://github.com/dvortsis/lodestar-v2/releases/download/v0.5.4/lodestar.msi";

    fn request(e: &Env) -> PathBuf {
        e.dir
            .path()
            .join(super::super::msi::UPDATES)
            .join(super::super::msi::REQUEST)
    }

    /// Install now, handed to the helper: the request waits in `updates\`.
    async fn handed_over(e: &Env) {
        e.serve(Channel::Stable, vec![release_with("0.5.4", &["msi"])]);
        e.downloads.serve(MSI_URL, 200, None, b"x");
        e.check().await;
        e.n()
            .install_request("0.5.4".into(), InstallWhen::Now, false)
            .await
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while e.started.load(std::sync::atomic::Ordering::SeqCst) == 0 {
            assert!(Instant::now() < deadline, "the helper wasn't started");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(request(e).exists());
    }

    // ---- The running version's MSI, for the helper to keep ----

    const RUNNING_URL: &str =
        "https://github.com/dvortsis/lodestar-v2/releases/download/v0.5.3/lodestar.msi";

    /// The MSI files waiting in `updates\`, by name.
    fn msis_waiting(e: &Env) -> Vec<String> {
        let mut names: Vec<String> =
            std::fs::read_dir(e.dir.path().join(super::super::msi::UPDATES))
                .unwrap()
                .map(|d| d.unwrap().file_name().to_string_lossy().into_owned())
                .filter(|n| n.ends_with(".msi"))
                .collect();
        names.sort();
        names
    }

    /// One `history.json` entry, as the helper's answer leaves it.
    fn recorded(e: &Env, version: &str, from: &str, result: history::Outcome) {
        let entry = history::Entry {
            version: version.into(),
            from: from.into(),
            level: None,
            at: NOW as u64 - 100,
            result,
            reason: None,
            lost_torrents: None,
            journal: None,
        };
        history::append(&Bin::open(e.dir.path()).unwrap(), entry, &|_| Ok(())).unwrap();
    }

    /// Install now over 0.5.3 with both releases listed: `releases` served,
    /// `running_served` for 0.5.3's MSI; handed over.
    async fn install_over_running(e: &Env, running_listed: bool, running_served: bool) {
        let mut releases = vec![release_with("0.5.4", &["msi"])];
        if running_listed {
            releases.push(release_with("0.5.3", &["msi"]));
        }
        e.serve(Channel::Stable, releases);
        e.downloads.serve(MSI_URL, 200, None, b"x");
        if running_served {
            e.downloads.serve(RUNNING_URL, 200, None, b"x");
        }
        e.check().await;
        e.n()
            .install_request("0.5.4".into(), InstallWhen::Now, false)
            .await
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while e.started.load(std::sync::atomic::Ordering::SeqCst) == 0 {
            assert!(Instant::now() < deadline, "the helper wasn't started");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(!e.bin_file("running-msi.keep").exists());
    }

    /// No history: the running version's MSI goes in beside the update's.
    #[tokio::test]
    async fn install_now_hands_over_the_running_msi_too() {
        let e = Env::installing();
        install_over_running(&e, true, true).await;
        assert_eq!(
            msis_waiting(&e),
            ["lodestar-0.5.3.msi", "lodestar-0.5.4.msi"]
        );
    }

    /// A failed download of the update leaves no set-aside MSI behind.
    #[tokio::test]
    async fn a_failed_update_download_drops_the_running_msi() {
        let e = Env::installing();
        e.serve(
            Channel::Stable,
            vec![
                release_with("0.5.4", &["msi"]),
                release_with("0.5.3", &["msi"]),
            ],
        );
        e.downloads.serve(MSI_URL, 404, None, b"");
        e.downloads.serve(RUNNING_URL, 200, None, b"x");
        e.check().await;
        e.n()
            .install_request("0.5.4".into(), InstallWhen::Now, false)
            .await
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let failed = || {
            lock(&e.events)
                .iter()
                .any(|ev| ev.state == UpdatesState::Failed)
        };
        while !failed() {
            assert!(Instant::now() < deadline, "the install didn't fail");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(!e.bin_file("running-msi.keep").exists());
        assert_eq!(e.started.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    /// A hand-over that fails before placing the running version's MSI
    /// (here `updates` is a file, not a folder) leaves none in `bin`.
    #[tokio::test]
    async fn a_failed_hand_over_drops_the_running_msi() {
        let e = Env::installing();
        std::fs::write(
            e.dir.path().join(super::super::msi::UPDATES),
            b"not a folder",
        )
        .unwrap();
        e.serve(
            Channel::Stable,
            vec![
                release_with("0.5.4", &["msi"]),
                release_with("0.5.3", &["msi"]),
            ],
        );
        e.downloads.serve(MSI_URL, 200, None, b"x");
        e.downloads.serve(RUNNING_URL, 200, None, b"x");
        e.check().await;
        e.n()
            .install_request("0.5.4".into(), InstallWhen::Now, false)
            .await
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let failed = || {
            lock(&e.events).iter().any(|ev| {
                ev.state == UpdatesState::Failed && ev.error.as_deref() == Some("handover_failed")
            })
        };
        while !failed() {
            assert!(
                Instant::now() < deadline,
                "no failed hand-over: {:?}",
                e.states()
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(!e.bin_file("running-msi.keep").exists());
        assert_eq!(e.started.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    /// A failed download of the running version's MSI doesn't stop the
    /// install (the helper says there's no way back); an unlisted version
    /// isn't fetched.
    #[tokio::test]
    async fn the_running_msi_is_best_effort() {
        for listed in [true, false] {
            let e = Env::installing();
            install_over_running(&e, listed, false).await;
            assert_eq!(msis_waiting(&e), ["lodestar-0.5.4.msi"], "listed {listed}");
        }
    }

    /// The history rule's guesses: an install of the running version, or a
    /// rollback back to it, means the helper keeps it; anything else, or no
    /// history, means it may not.
    #[test]
    fn the_history_rule_guesses_from_the_newest_entry() {
        let entry = |version: &str, from: &str, result: &str| HistoryEntry {
            version: version.into(),
            from: from.into(),
            level: None,
            at: 0,
            result: result.into(),
            reason: None,
            lost_torrents: None,
        };
        let running = Version::new(0, 5, 3);
        let keeps = |h: &[HistoryEntry]| helper_keeps(h, &running);
        assert!(!keeps(&[]));
        assert!(keeps(&[entry("0.5.3", "0.5.2", "installed")]));
        assert!(keeps(&[entry("0.5.4", "0.5.3", "rolled_back")]));
        // Installed 0.5.2 in the app, then 0.5.3 by hand.
        assert!(!keeps(&[entry("0.5.2", "0.5.1", "installed")]));
        // The newest entry decides.
        assert!(!keeps(&[
            entry("0.5.3", "0.5.2", "installed"),
            entry("0.5.4", "0.5.3", "failed"),
        ]));
        assert!(!keeps(&[entry("0.5.4", "0.5.3", "skipped")]));
    }

    /// A wrong "kept": history shows 0.5.3 installed by the helper, but its
    /// staging was emptied since (an uninstall and a reinstall, say). The
    /// service doesn't fetch it, so the helper finds none and installs with
    /// its Warning (`an_msi_that_cant_be_kept_leaves_a_warning_and_installs`
    /// in the helper's tests, "not downloaded"): no way back, never a
    /// wrong one.
    #[tokio::test]
    async fn a_wrong_kept_guess_fetches_nothing() {
        let e = Env::installing();
        recorded(&e, "0.5.3", "0.5.2", history::Outcome::Installed);
        install_over_running(&e, true, true).await;
        assert_eq!(msis_waiting(&e), ["lodestar-0.5.4.msi"]);
    }

    /// A wrong "not kept": history doesn't show 0.5.3 (`history.json` was
    /// lost), but the helper keeps it. The service fetches it anyway, and
    /// the helper leaves it unused (`a_kept_running_msi_is_not_taken_again`
    /// in the helper's tests): one extra download.
    #[tokio::test]
    async fn a_wrong_not_kept_guess_costs_one_download() {
        let e = Env::installing();
        recorded(&e, "0.5.2", "0.5.1", history::Outcome::Installed);
        install_over_running(&e, true, true).await;
        assert_eq!(
            msis_waiting(&e),
            ["lodestar-0.5.3.msi", "lodestar-0.5.4.msi"]
        );
    }

    /// `rollback_unavailable`: an MSI update is offered, the signed list
    /// has no MSI for 0.5.3, and history doesn't show it kept.
    #[tokio::test]
    async fn the_screen_says_when_an_update_cant_be_rolled_back() {
        // One check each: manual checks are once a minute.
        async fn shown(kind: InstallKind, releases: Vec<Value>, kept: bool) -> bool {
            let e = Env::new(Mode::Notify, kind);
            if kept {
                recorded(&e, "0.5.4", "0.5.3", history::Outcome::RolledBack);
            }
            e.serve(Channel::Stable, releases);
            e.check().await;
            Env::notices(&e.status()).contains(&ROLLBACK_UNAVAILABLE)
        }
        let newer = || release_with("0.5.4", &["msi"]);
        let msi = InstallKind::Msi;
        assert!(shown(msi, vec![newer()], false).await, "unlisted");
        let listed = vec![newer(), release_with("0.5.3", &["msi"])];
        assert!(!shown(msi, listed, false).await, "listed: downloaded too");
        assert!(
            !shown(msi, vec![newer()], true).await,
            "kept since a rollback"
        );
        let portable_only = vec![release_with("0.5.4", &["portable"])];
        assert!(!shown(msi, portable_only, false).await, "no newer MSI");
        let both = vec![release_with("0.5.4", &["msi", "portable"])];
        assert!(!shown(InstallKind::Portable, both, false).await, "portable");
    }

    /// Updates switched Off: the waiting request goes, so the helper's
    /// boot retry has nothing to replay.
    #[tokio::test]
    async fn switching_updates_off_takes_back_a_waiting_install() {
        let e = Env::installing();
        handed_over(&e).await;
        let (stop, stopped) = watch::channel(false);
        let task = e.n().spawn(stopped);
        // Another setting changing leaves it.
        e.settings.send_modify(|s| s.level = Level::All);
        e.n().pause(0).unwrap();
        e.settings.send_modify(|s| s.mode = Mode::Off);
        let deadline = Instant::now() + Duration::from_secs(20);
        while request(&e).exists() {
            assert!(Instant::now() < deadline, "the request stayed after Off");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        stop.send(true).unwrap();
        task.await.unwrap();
    }

    /// A setting other than the mode, Off staying Off, or a resume
    /// leaves the request; only the switch to Off takes it.
    #[tokio::test]
    async fn only_a_switch_to_off_or_a_pause_takes_it_back() {
        let e = Env::installing();
        handed_over(&e).await;
        let mut was_off = false;
        e.settings.send_modify(|s| s.level = Level::All);
        e.n().settings_changed(&mut was_off);
        e.n().pause(0).unwrap();
        assert!(request(&e).exists());
        e.settings.send_modify(|s| s.mode = Mode::Off);
        e.n().settings_changed(&mut was_off);
        assert!(!request(&e).exists());
        // Off staying Off: an Install now made meanwhile stays.
        std::fs::write(request(&e), b"{}").unwrap();
        e.settings.send_modify(|s| s.level = Level::Fixes);
        e.n().settings_changed(&mut was_off);
        assert!(request(&e).exists());
    }

    /// A pause starting takes it back at once.
    #[tokio::test]
    async fn a_pause_takes_back_a_waiting_install() {
        let e = Env::installing();
        handed_over(&e).await;
        e.n().pause(7).unwrap();
        assert!(!request(&e).exists());
    }

    /// At the notifier's start, a waiting request stays, Off or paused:
    /// only a switch to Off or a pause starting takes it back, so an
    /// Install now made while Off keeps its retry across a restart.
    #[tokio::test]
    async fn a_request_waiting_at_start_stays() {
        let mut e = Env::new(Mode::Off, InstallKind::Msi);
        e.installer = true;
        e.n = None;
        e.n = Some(e.open(InstallKind::Msi));
        handed_over(&e).await;
        let (stop, stopped) = watch::channel(false);
        let task = e.n().spawn(stopped);
        // Another setting changing while Off is no switch either: the real
        // watcher handles it, and the request stays.
        let handled = || {
            e.n()
                .inner
                .handled
                .load(std::sync::atomic::Ordering::SeqCst)
        };
        e.settings.send_modify(|s| s.level = Level::All);
        let deadline = Instant::now() + Duration::from_secs(20);
        while handled() == 0 {
            assert!(
                Instant::now() < deadline,
                "the watcher didn't handle the change"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(request(&e).exists());
        stop.send(true).unwrap();
        task.await.unwrap();
        assert!(request(&e).exists());
    }

    /// A switch to Off sent just before the stop still takes the request
    /// back: the watcher handles a waiting change first, and once more at
    /// the stop.
    #[tokio::test]
    async fn a_switch_off_just_before_a_stop_still_withdraws() {
        let e = Env::installing();
        handed_over(&e).await;
        let (stop, stopped) = watch::channel(false);
        let task = e.n().spawn(stopped);
        e.settings.send_modify(|s| s.mode = Mode::Off);
        stop.send(true).unwrap();
        // The task waits for the watcher's last look.
        task.await.unwrap();
        assert!(!request(&e).exists(), "Off just before the stop was lost");
    }

    /// The same through the service's own stop (`services::stop_updates`):
    /// Off, then the stop straight away, and the request is gone when the
    /// stop returns. Aborting first, as the stop once did, lost it in most
    /// runs, so this runs several times.
    #[tokio::test]
    async fn the_service_stop_waits_for_the_last_look() {
        for _ in 0..20 {
            let e = Env::installing();
            handed_over(&e).await;
            let (stop, stopped) = watch::channel(false);
            let task = e.n().spawn(stopped);
            e.settings.send_modify(|s| s.mode = Mode::Off);
            crate::services::stop_updates(stop, task, Duration::from_secs(20)).await;
            assert!(!request(&e).exists(), "the stop cut off Off's withdrawal");
        }
    }

    /// A switch to Off is acted on while a check or an install holds the
    /// check lock: the watcher doesn't wait for it. The scheduled check is
    /// due here, so the check loop is parked on the lock the test holds;
    /// and the loop never withdraws, so the removal can only be the
    /// watcher's.
    #[tokio::test]
    async fn a_switch_off_is_seen_while_the_check_lock_is_held() {
        let e = Env::installing();
        handed_over(&e).await;
        let held = e.n().inner.checking.clone().lock_owned().await;
        let (stop, stopped) = watch::channel(false);
        let task = e.n().spawn(stopped);
        e.settings.send_modify(|s| s.mode = Mode::Off);
        let deadline = Instant::now() + Duration::from_secs(20);
        while request(&e).exists() {
            assert!(Instant::now() < deadline, "Off waited for the check lock");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        drop(held);
        stop.send(true).unwrap();
        task.await.unwrap();
    }

    /// Off arriving while the install downloads: its request is taken
    /// back after it's written, and the helper isn't started.
    #[tokio::test]
    async fn a_switch_off_during_the_download_takes_the_request_back() {
        let mut e = Env::new(Mode::Notify, InstallKind::Msi);
        e.installer = true;
        let hook = Arc::new(std::sync::OnceLock::new());
        e.mid_download = Some(hook.clone());
        e.n = None;
        e.n = Some(e.open(InstallKind::Msi));
        hook.set(e.n().clone()).unwrap();
        e.serve(Channel::Stable, vec![release_with("0.5.4", &["msi"])]);
        e.downloads.serve(MSI_URL, 200, None, b"x");
        e.check().await;
        e.n()
            .install_request("0.5.4".into(), InstallWhen::Now, false)
            .await
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let withdrawn = || {
            lock(&e.events).iter().any(|ev| {
                ev.state == UpdatesState::Failed && ev.error.as_deref() == Some("withdrawn")
            })
        };
        while !withdrawn() {
            assert!(Instant::now() < deadline, "no withdrawal: {:?}", e.states());
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(!request(&e).exists());
        assert_eq!(e.started.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    /// Install now asked for while updates are already Off still goes
    /// ahead: only a switch to Off or a pause starting takes it back.
    #[tokio::test]
    async fn install_now_while_off_still_installs() {
        let mut e = Env::new(Mode::Off, InstallKind::Msi);
        e.installer = true;
        e.n = None;
        e.n = Some(e.open(InstallKind::Msi));
        let (stop, stopped) = watch::channel(false);
        let task = e.n().spawn(stopped);
        handed_over(&e).await;
        assert!(request(&e).exists());
        stop.send(true).unwrap();
        task.await.unwrap();
    }

    #[tokio::test]
    async fn install_refuses_what_it_mustnt() {
        let e = Env::installing();
        e.serve(
            Channel::Stable,
            vec![
                release_with("0.5.4", &["msi"]),
                release_with("0.5.2", &["msi"]),
                release_with("0.5.5", &["portable"]),
            ],
        );
        e.check().await;
        let ask = |v: &str, when| e.n().install_request(v.into(), when, false);
        let err = |r: Result<UpdatesStatus, UpdatesError>| format!("{:?}", r.unwrap_err());
        assert_eq!(
            err(ask("0.5.2", InstallWhen::Now).await),
            "InstallUnavailable(\"not_candidate\")"
        );
        assert_eq!(err(ask("0.5.5", InstallWhen::Now).await), "UnknownVersion");
        assert_eq!(err(ask("0.9.9", InstallWhen::Now).await), "UnknownVersion");
        assert_eq!(
            err(ask("0.5.4", InstallWhen::Window).await),
            "InstallUnavailable(\"not_built_yet\")"
        );
        e.n().skip("0.5.4").unwrap();
        assert_eq!(err(ask("0.5.4", InstallWhen::Now).await), "VersionSkipped");
        assert_eq!(e.started.load(std::sync::atomic::Ordering::SeqCst), 0);
        // An unknown kind, the portable build or a moved data folder aren't
        // offered Install.
        for (kind, reason) in [
            (InstallKind::Unknown, "install_kind_unknown"),
            (InstallKind::Portable, "not_built_yet"),
        ] {
            let mut e = Env::new(Mode::Notify, kind);
            e.installer = true;
            e.n = Some(e.open(kind));
            assert_eq!(e.status()["capability"]["reason"], reason);
        }
    }

    /// The notifier holds the high-water mark at least at this build's
    /// time less a day, above a lower stored mark, on a channel that lists
    /// the build: a manifest dated between the two is refused for a stable
    /// build, and judged by the stored mark alone for a development build.
    #[tokio::test]
    async fn the_notifier_holds_the_mark_at_the_build_time() {
        for (build, refuses) in [("stable", true), ("dev", false)] {
            let mut e = Env::new(Mode::Notify, InstallKind::Msi);
            e.built = (NOW - 60) as u64 + lodestar_update::DAY;
            e.build_channel = build;
            e.n = Some(e.open(InstallKind::Msi));
            let mut stored = lodestar_update::TrustState::default();
            let mark = stored.channels.entry(Channel::Stable).or_default();
            mark.hwm_ts = (NOW - 7_200) as u64;
            mark.hwm_sha256 = Some(lodestar_update::Sha256::of(b"an earlier manifest"));
            let bin = Bin::open(e.dir.path()).unwrap();
            std::fs::write(bin.dir().join(trust_file::FILE), stored.to_bytes().unwrap()).unwrap();
            let mut m = manifest(Channel::Stable, (NOW - 3_600) as u64, "0.0.1", b"x");
            m["releases"] = Value::Array(vec![]);
            let signed = e.trust.release.signed(&bytes(&m));
            e.fake.serve(STABLE, 200, None, &envelope(&signed, None));
            let json = e.check().await;
            if refuses {
                assert_eq!(
                    json["status"]["error"], "older_than_mark",
                    "{build}: {json}"
                );
            } else {
                assert!(json["status"]["error"].is_null(), "{build}: {json}");
            }
        }
    }

    // ---- Install automatically (X-win-auto-install) ----

    const DAY: i64 = 86_400;
    /// The install window's next opening after NOW (08:00 UTC): 03:00 UTC
    /// the next day, with the default window and the tests' UTC zone.
    const WINDOW: i64 = NOW - 8 * 3600 + DAY + 3 * 3600;

    fn msi_url(version: &str) -> String {
        format!("https://github.com/dvortsis/lodestar-v2/releases/download/v{version}/lodestar.msi")
    }

    fn v(s: &str) -> Version {
        Version::parse(s).unwrap()
    }

    /// An MSI fix released ten days ago, with `f`'s changes.
    fn fix(version: &str, f: impl FnOnce(&mut Value)) -> Value {
        let mut r = release_with(version, &["msi"]);
        r["date"] = json!(NOW - 10 * DAY);
        f(&mut r);
        r
    }

    /// Install automatically, at every level the test sets, with no wait.
    fn auto(e: &Env) {
        e.settings.send_modify(|s| {
            s.mode = Mode::Auto;
            s.wait_days = 0;
        });
    }

    /// The MSI service set to install automatically, offered 0.5.4 (a
    /// fix) and the running 0.5.3's MSI, both downloadable, checked.
    async fn offered_a_fix() -> Env {
        let e = Env::installing();
        auto(&e);
        e.serve(
            Channel::Stable,
            vec![fix("0.5.4", |_| {}), release_with("0.5.3", &["msi"])],
        );
        e.downloads.serve(&msi_url("0.5.4"), 200, None, b"x");
        e.downloads.serve(&msi_url("0.5.3"), 200, None, b"x");
        e.check().await;
        e
    }

    /// An automatic install of `version`, as the schedule makes it.
    async fn auto_install(e: &Env, version: &str) {
        let one = e.n().inner.checking.clone().lock_owned().await;
        let epoch = epoch(e);
        e.n().run_auto(one, v(version), epoch).await;
    }

    fn epoch(e: &Env) -> u64 {
        e.n()
            .inner
            .withdrawals
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    fn started(e: &Env) -> usize {
        e.started.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn asked(e: &Env) -> Vec<String> {
        e.downloads.asked.lock().unwrap().clone()
    }

    /// The request waiting for the helper, if any.
    fn request_of(e: &Env) -> Option<super::super::msi::Request> {
        let path = e
            .dir
            .path()
            .join(super::super::msi::UPDATES)
            .join(super::super::msi::REQUEST);
        let bytes = std::fs::read(path).ok()?;
        Some(super::super::msi::parse_request(&bytes).unwrap().0)
    }

    fn failed_with(e: &Env, version: &str, code: &str) -> bool {
        lock(&e.events).iter().any(|ev| {
            ev.state == UpdatesState::Failed
                && ev.version.as_deref() == Some(version)
                && ev.error.as_deref() == Some(code)
        })
    }

    /// The release's `blocked_by` as codes, a capability with its reason.
    fn blocks(r: &Value) -> Vec<String> {
        r["blocked_by"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| match b["reason"].as_str() {
                Some(reason) => format!("{}:{reason}", b["code"].as_str().unwrap()),
                None => b["code"].as_str().unwrap().to_string(),
            })
            .collect()
    }

    /// Waits for `cond`, with a deadline.
    async fn until(what: &str, cond: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !cond() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// The decision rule on Windows: mode × level × the release's level ×
    /// security × Always install security fixes × manual steps, through
    /// the notifier's own plan. Before X-win-auto-install every row was
    /// blocked (`not_built_yet`).
    #[tokio::test]
    async fn the_decision_table_on_windows() {
        use crate::settings::updates::Security;
        let e = Env::installing();
        let mut releases = vec![release_with("0.5.3", &["msi"])];
        let mut kinds = vec![];
        let mut patch = 10;
        for level in ["fix", "feature", "major"] {
            for security in [false, true] {
                for manual in [false, true] {
                    let version = format!("0.5.{patch}");
                    patch += 1;
                    releases.push(fix(&version, |r| {
                        r["level"] = json!(level);
                        r["security"] = json!(security);
                        r["manual_steps"] = json!(manual);
                    }));
                    kinds.push((version, level, security, manual));
                }
            }
        }
        e.serve(Channel::Stable, releases);
        e.check().await;
        let mut rows = 0;
        for mode in [Mode::Off, Mode::Notify, Mode::Auto, Mode::Image] {
            for setting in [Level::Fixes, Level::Features, Level::All] {
                for always in [Security::On, Security::Off, Security::Auto] {
                    e.settings.send_modify(|s| {
                        s.mode = mode;
                        s.level = setting;
                        s.security_fixes = always;
                        s.wait_days = 0;
                    });
                    let status = e.status();
                    let mut eligible = 0;
                    for (version, level, security, manual) in &kinds {
                        let r = status["releases"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .find(|r| r["version"] == version.as_str())
                            .unwrap();
                        let level_ok = match *level {
                            "fix" => true,
                            "feature" => setting >= Level::Features,
                            _ => setting == Level::All,
                        };
                        // `Auto` resolves by the mode: on with Install
                        // automatically, off otherwise.
                        let security = *security
                            && match always {
                                Security::On => true,
                                Security::Off => false,
                                Security::Auto => mode == Mode::Auto,
                            };
                        let want = !manual
                            && match mode {
                                Mode::Auto => security || level_ok,
                                Mode::Notify => security,
                                Mode::Off | Mode::Image => false,
                            };
                        eligible += usize::from(want);
                        rows += 1;
                        assert_eq!(
                            r["eligible"], want,
                            "{mode:?} {setting:?} {always:?}: {version} {level} security {security} manual {manual}: {r}"
                        );
                        assert_eq!(!r["installs_at"].is_null(), want, "{r}");
                        if *manual {
                            assert!(blocks(r).contains(&"manual_steps".into()), "{r}");
                        }
                    }
                    // Something installs exactly when a row is eligible.
                    e.now.store(WINDOW, std::sync::atomic::Ordering::SeqCst);
                    assert_eq!(e.n().due_install().is_some(), eligible > 0);
                    e.now.store(NOW, std::sync::atomic::Ordering::SeqCst);
                }
            }
        }
        assert_eq!(rows, 432);
    }

    /// A due automatic install waits for the window, then the check loop
    /// hands it to the helper once, as unattended, with the running
    /// version's MSI beside it.
    #[tokio::test]
    async fn an_automatic_install_waits_for_the_window_then_hands_over() {
        let e = offered_a_fix().await;
        let status = e.status();
        assert_eq!(status["releases"][0]["eligible"], true, "{status}");
        assert_eq!(status["releases"][0]["installs_at"], WINDOW);
        assert_eq!(status["policy"]["next_window_at"], WINDOW);
        assert_eq!(e.n().install_at(), Some((v("0.5.4"), WINDOW)));
        assert_eq!(e.n().due_install(), None, "not before the window");
        e.now.store(WINDOW, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(e.n().due_install(), Some(v("0.5.4")));
        // The loop looks every millisecond, so its turns can be counted.
        e.n()
            .inner
            .look_every
            .store(1, std::sync::atomic::Ordering::Relaxed);
        let (stop, stopped) = watch::channel(false);
        let task = e.n().spawn(stopped);
        until("the helper's start", || started(&e) == 1).await;
        let r = request_of(&e).unwrap();
        assert_eq!(r.version, "0.5.4");
        assert!(r.unattended);
        let updates = e.dir.path().join(super::super::msi::UPDATES);
        assert!(updates.join("lodestar-0.5.3.msi").exists());
        assert!(updates.join("lodestar-0.5.4.msi").exists());
        assert!(
            e.states()
                .contains(&(UpdatesState::Installing, Some("0.5.4".into())))
        );
        // The loop goes on, and hands nothing over again.
        let looks = e.n().inner.looks.load(std::sync::atomic::Ordering::SeqCst);
        until("two more turns of the loop", || {
            e.n().inner.looks.load(std::sync::atomic::Ordering::SeqCst) >= looks + 2
        })
        .await;
        stop.send(true).unwrap();
        task.await.unwrap();
        assert_eq!(started(&e), 1);
    }

    /// Days to wait hold a fix back from its date; a security fix goes at
    /// the next window.
    #[tokio::test]
    async fn the_wait_holds_a_fix_but_not_a_security_fix() {
        for security in [false, true] {
            let e = Env::installing();
            e.settings.send_modify(|s| {
                s.mode = Mode::Auto;
                s.wait_days = 3;
            });
            e.serve(
                Channel::Stable,
                vec![
                    fix("0.5.4", |r| {
                        r["date"] = json!(NOW);
                        r["security"] = json!(security);
                    }),
                    release_with("0.5.3", &["msi"]),
                ],
            );
            let status = e.check().await;
            let at = if security { WINDOW } else { WINDOW + 3 * DAY };
            assert_eq!(status["releases"][0]["installs_at"], at, "{status}");
            e.now.store(at - 1, std::sync::atomic::Ordering::SeqCst);
            assert_eq!(e.n().due_install(), None);
            e.now.store(at, std::sync::atomic::Ordering::SeqCst);
            assert_eq!(e.n().due_install(), Some(v("0.5.4")));
        }
    }

    /// A release with manual steps never installs by itself, even a
    /// security fix at All releases; and were the schedule to ask, Install
    /// now's rules with nothing confirmed refuse it before any download.
    #[tokio::test]
    async fn a_release_with_manual_steps_never_installs_by_itself() {
        let e = Env::installing();
        e.settings.send_modify(|s| {
            s.mode = Mode::Auto;
            s.level = Level::All;
            s.security_fixes = crate::settings::updates::Security::On;
            s.wait_days = 0;
        });
        let manual = fix("0.5.4", |r| {
            r["security"] = json!(true);
            r["manual_steps"] = json!(true);
        });
        e.serve(
            Channel::Stable,
            vec![manual, release_with("0.5.3", &["msi"])],
        );
        e.downloads.serve(&msi_url("0.5.4"), 200, None, b"x");
        e.downloads.serve(&msi_url("0.5.3"), 200, None, b"x");
        let status = e.check().await;
        assert_eq!(blocks(&status["releases"][0]), ["manual_steps"]);
        e.now.store(WINDOW, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(e.n().due_install(), None);
        auto_install(&e, "0.5.4").await;
        assert!(failed_with(&e, "0.5.4", "manual_steps"), "{:?}", e.states());
        assert!(asked(&e).is_empty());
        assert_eq!(request_of(&e), None);
        assert_eq!(started(&e), 0);
    }

    /// One install at a time: during an automatic install's download,
    /// Install now is busy. Once the helper is started, nothing is handed
    /// over again (automatic or Install now), even after a new check, until
    /// `result.json` answers that request.
    #[tokio::test]
    async fn one_install_at_a_time_and_none_until_the_helper_answers() {
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        let mut e = offered_a_fix().await;
        e.gate = Some(gate.clone());
        let checked = lock(&e.n().inner.found).checked.take();
        let envelope = lock(&e.n().inner.found).envelope.take();
        e.n = Some(e.open(InstallKind::Msi));
        {
            let mut f = lock(&e.n().inner.found);
            f.checked = checked;
            f.envelope = envelope;
        }
        e.now.store(WINDOW, std::sync::atomic::Ordering::SeqCst);
        let n = e.n().clone();
        let one = n.inner.checking.clone().lock_owned().await;
        let task = tokio::spawn({
            let n = n.clone();
            async move { n.run_auto(one, v("0.5.4"), 0).await }
        });
        until("the download", || !asked(&e).is_empty()).await;
        assert_eq!(e.status()["installing"]["when"], "window");
        assert_eq!(
            n.install_request("0.5.4".into(), InstallWhen::Now, false)
                .await
                .unwrap_err(),
            UpdatesError::InstallUnavailable("busy")
        );
        gate.add_permits(8);
        task.await.unwrap();
        assert_eq!(started(&e), 1);
        // As a new check would allow it again.
        *lock(&n.inner.failed) = None;
        assert_eq!(n.due_install(), None, "handed over, unanswered");
        assert!(
            blocks(&e.status()["releases"][0]).contains(&"capability:helper_busy".into()),
            "{}",
            e.status()
        );
        assert_eq!(
            n.install_request("0.5.4".into(), InstallWhen::Now, false)
                .await
                .unwrap_err(),
            UpdatesError::InstallUnavailable("busy")
        );
        let id = request_of(&e).unwrap().id;
        // The guard holds by itself, with the request gone (taken back).
        n.remove_request();
        assert_eq!(n.due_install(), None, "handed over, unanswered");
        // Until the helper answers, or for HANDED_FOR without an answer.
        e.now
            .store(WINDOW + HANDED_FOR, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(n.due_install(), None);
        e.now
            .store(WINDOW + HANDED_FOR + 1, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(n.due_install(), Some(v("0.5.4")), "the helper isn't coming");
        assert_eq!(n.due_install(), Some(v("0.5.4")), "asked again");
        // Told once, and for the version it was to install: the running one
        // would read as a rollback.
        let unanswered: Vec<_> = lock(&e.events)
            .iter()
            .filter(|ev| ev.error.as_deref() == Some(HELPER_UNANSWERED))
            .map(|ev| (ev.state, ev.version.clone()))
            .collect();
        assert_eq!(
            unanswered,
            [(UpdatesState::Failed, Some("0.5.4".to_string()))]
        );
        e.now.store(WINDOW, std::sync::atomic::Ordering::SeqCst);
        *lock(&n.inner.handed) = Some(Handed {
            id: id.clone(),
            version: v("0.5.4"),
            at: WINDOW,
        });
        answered_to(&e, &id, "install_failed", "0.5.4", NOW);
        assert_eq!(n.due_install(), Some(v("0.5.4")));
        n.install_request("0.5.4".into(), InstallWhen::Now, false)
            .await
            .unwrap();
        until("Install now's start", || started(&e) == 2).await;
        // Install now's start guards the same way.
        let id = request_of(&e).unwrap().id;
        assert!(!request_of(&e).unwrap().unattended);
        assert_eq!(n.due_install(), None);
        answered_to(&e, &id, "install_failed", "0.5.4", NOW);
        assert_eq!(n.due_install(), Some(v("0.5.4")));
    }

    /// A request the helper will still act on (unanswered, as one handed
    /// over before a restart; or a blocked install it retries) is never
    /// replaced by an automatic install. Answered, it no longer counts.
    #[tokio::test]
    async fn a_request_the_helper_will_act_on_blocks_an_automatic_install() {
        let mut e = offered_a_fix().await;
        e.now.store(WINDOW, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(e.n().due_install(), Some(v("0.5.4")));
        let id = "cd".repeat(16);
        let updates = e.dir.path().join(super::super::msi::UPDATES);
        std::fs::create_dir_all(&updates).unwrap();
        std::fs::write(
            updates.join(super::super::msi::REQUEST),
            json!({"format": 1, "id": id, "version": "0.5.4", "channel": "stable"}).to_string(),
        )
        .unwrap();
        assert_eq!(e.n().due_install(), None);
        // The next start too, after its first check.
        restart(&mut e);
        e.now.store(NOW, std::sync::atomic::Ordering::SeqCst);
        e.check().await;
        e.now.store(WINDOW, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(e.n().due_install(), None);
        assert!(blocks(&e.status()["releases"][0]).contains(&"capability:helper_busy".into()));
        answered_to(&e, &id, INSTALL_BLOCKED, "0.5.4", NOW);
        assert_eq!(e.n().due_install(), None, "the helper retries it");
        answered_to(&e, &id, "install_failed", "0.5.4", NOW);
        assert_eq!(e.n().due_install(), Some(v("0.5.4")));
        // Unanswered but a day old: stale (a helper that ended without an
        // answer), so it no longer blocks.
        std::fs::remove_file(updates.join(super::super::msi::RESULT)).unwrap();
        assert_eq!(e.n().due_install(), None);
        let request = std::fs::File::options()
            .write(true)
            .open(updates.join(super::super::msi::REQUEST))
            .unwrap();
        request
            .set_modified(std::time::SystemTime::now() - REQUEST_FRESH - Duration::from_secs(60))
            .unwrap();
        drop(request);
        assert_eq!(e.n().due_install(), Some(v("0.5.4")));
    }

    /// The service's stop during an automatic install's download abandons
    /// it: no request, no failure, not held back. The next start tries
    /// again after its first check.
    #[tokio::test]
    async fn the_stop_abandons_an_automatic_install_during_its_download() {
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        let mut e = offered_a_fix().await;
        e.gate = Some(gate.clone());
        e.n = None;
        e.n = Some(e.open(InstallKind::Msi));
        e.check().await;
        e.now.store(WINDOW, std::sync::atomic::Ordering::SeqCst);
        let (stop, stopped) = watch::channel(false);
        *lock(&e.n().inner.stop) = Some(stopped);
        let n = e.n().clone();
        let one = n.inner.checking.clone().lock_owned().await;
        let task = tokio::spawn({
            let n = n.clone();
            async move { n.run_auto(one, v("0.5.4"), 0).await }
        });
        until("the download", || !asked(&e).is_empty()).await;
        stop.send(true).unwrap();
        task.await.unwrap();
        assert_eq!(started(&e), 0);
        assert_eq!(request_of(&e), None);
        assert!(
            !lock(&e.events)
                .iter()
                .any(|ev| ev.state == UpdatesState::Failed),
            "{:?}",
            e.states()
        );
        assert!(lock(&n.inner.installing).is_none());
        assert_eq!(n.due_install(), Some(v("0.5.4")), "not held back");
        drop(n);
        e.gate = None;
        restart(&mut e);
        assert_eq!(e.n().due_install(), None, "nothing checked yet");
        e.check().await;
        assert_eq!(e.n().due_install(), Some(v("0.5.4")));
    }

    /// The stop after the hand-over, before the helper starts: an
    /// automatic install takes its request back and starts nothing; Install
    /// now's stays and starts the helper, as before.
    #[tokio::test]
    async fn the_stop_before_the_helper_starts_takes_an_automatic_request_back() {
        let e = offered_a_fix().await;
        e.now.store(WINDOW, std::sync::atomic::Ordering::SeqCst);
        let (stop, stopped) = watch::channel(false);
        *lock(&e.n().inner.stop) = Some(stopped);
        let handed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        *lock(&e.n().inner.before_start) = Some(Box::new({
            let handed = handed.clone();
            move || {
                handed.store(true, std::sync::atomic::Ordering::SeqCst);
                let _ = stop.send(true);
            }
        }));
        auto_install(&e, "0.5.4").await;
        assert!(handed.load(std::sync::atomic::Ordering::SeqCst));
        assert_eq!(started(&e), 0);
        assert_eq!(request_of(&e), None);
        assert!(!failed_with(&e, "0.5.4", "stopping"), "{:?}", e.states());
        assert_eq!(e.n().due_install(), Some(v("0.5.4")), "not held back");
        e.n()
            .install_request("0.5.4".into(), InstallWhen::Now, false)
            .await
            .unwrap();
        until("Install now's start", || started(&e) == 1).await;
        assert!(request_of(&e).is_some());
    }

    /// An MSI with no way back (the signed list has no MSI for the running
    /// version, and the helper keeps none) isn't installed automatically,
    /// security fixes included; Install now still offers it.
    #[tokio::test]
    async fn an_msi_with_no_way_back_installs_only_through_install_now() {
        let e = Env::installing();
        e.settings.send_modify(|s| {
            s.mode = Mode::Auto;
            s.wait_days = 0;
            s.security_fixes = crate::settings::updates::Security::On;
        });
        e.serve(
            Channel::Stable,
            vec![fix("0.5.4", |r| r["security"] = json!(true))],
        );
        e.downloads.serve(&msi_url("0.5.4"), 200, None, b"x");
        let status = e.check().await;
        let r = &status["releases"][0];
        assert_eq!(blocks(r), ["capability:rollback_unavailable"], "{r}");
        assert_eq!(status["capability"]["can_install"], true);
        assert!(Env::notices(&status).contains(&ROLLBACK_UNAVAILABLE));
        e.now.store(WINDOW, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(e.n().due_install(), None);
        // Asked anyway, it stops before any download.
        auto_install(&e, "0.5.4").await;
        assert!(failed_with(&e, "0.5.4", ROLLBACK_UNAVAILABLE));
        assert!(asked(&e).is_empty());
        e.n()
            .install_request("0.5.4".into(), InstallWhen::Now, false)
            .await
            .unwrap();
        until("Install now's start", || started(&e) == 1).await;
        assert!(!request_of(&e).unwrap().unattended);
    }

    /// The running version's MSI is listed but its download fails: the
    /// automatic install stops there (Install now would go ahead), and
    /// isn't tried again before the next check.
    #[tokio::test]
    async fn an_automatic_install_stops_when_the_running_msi_cant_be_fetched() {
        let e = Env::installing();
        auto(&e);
        e.serve(
            Channel::Stable,
            vec![fix("0.5.4", |_| {}), release_with("0.5.3", &["msi"])],
        );
        e.downloads.serve(&msi_url("0.5.4"), 200, None, b"x");
        e.downloads.serve(&msi_url("0.5.3"), 404, None, b"");
        e.check().await;
        e.now.store(WINDOW, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(e.n().due_install(), Some(v("0.5.4")));
        auto_install(&e, "0.5.4").await;
        assert!(
            failed_with(&e, "0.5.4", ROLLBACK_UNAVAILABLE),
            "{:?}",
            e.states()
        );
        assert_eq!(asked(&e), [msi_url("0.5.3")]);
        assert_eq!(request_of(&e), None);
        assert!(!e.bin_file("running-msi.keep").exists());
        assert_eq!(started(&e), 0);
        assert_eq!(e.n().due_install(), None, "not before the next check");
        let one = e.n().inner.checking.clone().lock_owned().await;
        e.n().run_check(one).await;
        assert_eq!(e.n().due_install(), Some(v("0.5.4")));
    }

    /// A failed automatic install (here the update's own download) isn't
    /// tried again until the next check.
    #[tokio::test]
    async fn a_failed_automatic_install_waits_for_the_next_check() {
        let e = Env::installing();
        auto(&e);
        e.serve(
            Channel::Stable,
            vec![fix("0.5.4", |_| {}), release_with("0.5.3", &["msi"])],
        );
        e.downloads.serve(&msi_url("0.5.3"), 200, None, b"x");
        e.check().await;
        e.now.store(WINDOW, std::sync::atomic::Ordering::SeqCst);
        auto_install(&e, "0.5.4").await;
        assert!(
            lock(&e.events)
                .iter()
                .any(|ev| ev.state == UpdatesState::Failed),
            "{:?}",
            e.states()
        );
        assert_eq!(started(&e), 0);
        assert!(!e.bin_file("running-msi.keep").exists());
        assert_eq!(e.n().due_install(), None);
        let one = e.n().inner.checking.clone().lock_owned().await;
        e.n().run_check(one).await;
        assert_eq!(e.n().due_install(), Some(v("0.5.4")));
    }

    /// The helper's refusal of an automatic install with no way back makes
    /// the next one fetch the running version's MSI, whatever the history
    /// guessed; Install now's history-based guess is otherwise unchanged.
    #[tokio::test]
    async fn a_refusal_for_no_way_back_fetches_the_running_msi_next_time() {
        let e = offered_a_fix().await;
        // The helper installed 0.5.3: the history says it keeps its MSI.
        answered(&e, "installed", "0.5.3", NOW - 10);
        e.n().look();
        let pins = |e: &Env| e.n().may_install(&v("0.5.4"), false).unwrap().0;
        assert_eq!(pins(&e).running, None);
        let updates = e.dir.path().join(super::super::msi::UPDATES);
        std::fs::write(
            updates.join(super::super::msi::RESULT),
            json!({"format": 1, "id": "ef".repeat(16), "version": "0.5.4",
                "outcome": "refused", "code": ROLLBACK_UNAVAILABLE, "at": NOW})
            .to_string(),
        )
        .unwrap();
        assert_eq!(pins(&e).running.unwrap().version, v("0.5.3"));
    }

    /// A pause that can't be saved holds automatic installs in this
    /// process; a saved resume lifts the hold.
    #[tokio::test]
    async fn a_pause_that_cant_be_saved_holds_automatic_installs() {
        let e = offered_a_fix().await;
        e.now.store(WINDOW, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(e.n().due_install(), Some(v("0.5.4")));
        *lock(&e.fail) = Some(Step::Rename);
        assert!(matches!(e.n().pause(3), Err(UpdatesError::NotSaved)));
        assert_eq!(e.n().due_install(), None);
        assert!(blocks(&e.status()["releases"][0]).contains(&"held".into()));
        assert_eq!(e.status()["policy"]["held_in_process"], true);
        *lock(&e.fail) = None;
        e.n().pause(0).unwrap();
        assert_eq!(e.n().due_install(), Some(v("0.5.4")));
        assert_eq!(e.status()["policy"]["held_in_process"], false);
    }

    /// A pause that can't be saved because `bin` won't open (another
    /// process holds its lock) holds automatic installs too, so they don't
    /// resume once it opens.
    #[tokio::test]
    async fn a_pause_without_bin_holds_automatic_installs() {
        let mut e = offered_a_fix().await;
        e.n = None;
        let other = crate::update::layout::Bin::open(e.dir.path()).unwrap();
        let held = other.lock().unwrap().unwrap();
        e.n = Some(e.open(InstallKind::Msi));
        assert!(e.n().bin().is_none());
        assert!(matches!(e.n().pause(3), Err(UpdatesError::BinUnavailable)));
        assert!(e.n().held());
        drop(held);
        e.check().await;
        e.now.store(WINDOW, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(e.status()["policy"]["held_in_process"], true);
        assert_eq!(e.n().due_install(), None);
        e.n().pause(0).unwrap();
        assert_eq!(e.n().due_install(), Some(v("0.5.4")));
    }

    /// An `updater.json` that can't be read may hold a pause: automatic
    /// installs are held (fails closed, as on Unix) until a pause or
    /// resume is saved over it.
    #[tokio::test]
    async fn an_unreadable_updater_json_holds_automatic_installs() {
        let mut e = offered_a_fix().await;
        e.n = None;
        std::fs::write(e.bin_file(UPDATER_FILE), b"{not json").unwrap();
        e.n = Some(e.open(InstallKind::Msi));
        e.check().await;
        e.now.store(WINDOW, std::sync::atomic::Ordering::SeqCst);
        let status = e.status();
        assert!(Env::notices(&status).contains(&"updater_unreadable"));
        assert_eq!(status["policy"]["held_in_process"], true);
        assert!(blocks(&status["releases"][0]).contains(&"held".into()));
        assert_eq!(e.n().due_install(), None);
        e.n().pause(0).unwrap();
        assert_eq!(e.n().due_install(), Some(v("0.5.4")));
    }

    /// A switch to Off or a pause after the plan said the install is due
    /// takes its request back (`withdrawn`), never leaving it for the
    /// helper.
    #[tokio::test]
    async fn a_pause_during_an_automatic_install_takes_its_request_back() {
        let e = offered_a_fix().await;
        e.now.store(WINDOW, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(e.n().due_install(), Some(v("0.5.4")));
        let before = epoch(&e);
        e.n().pause(3).unwrap();
        let one = e.n().inner.checking.clone().lock_owned().await;
        e.n().run_auto(one, v("0.5.4"), before).await;
        assert!(failed_with(&e, "0.5.4", "withdrawn"), "{:?}", e.states());
        assert_eq!(request_of(&e), None);
        assert_eq!(started(&e), 0);
    }

    /// The helper's task won't start: an automatic install's request is
    /// taken back (the helper's boot run would act on it outside the
    /// window); Install now's stays for that run, as before.
    #[tokio::test]
    async fn a_helper_that_wont_start_leaves_no_automatic_request() {
        let e = offered_a_fix().await;
        e.start_fails
            .store(true, std::sync::atomic::Ordering::SeqCst);
        e.now.store(WINDOW, std::sync::atomic::Ordering::SeqCst);
        auto_install(&e, "0.5.4").await;
        assert!(
            failed_with(&e, "0.5.4", "helper_unavailable"),
            "{:?}",
            e.states()
        );
        assert_eq!(request_of(&e), None);
        assert!(!e.n().handed_unanswered());
        e.n()
            .install_request("0.5.4".into(), InstallWhen::Now, false)
            .await
            .unwrap();
        until("Install now's failure", || {
            lock(&e.events)
                .iter()
                .filter(|ev| ev.error.as_deref() == Some("helper_unavailable"))
                .count()
                == 2
        })
        .await;
        assert!(request_of(&e).is_some());
    }

    /// The portable build installs automatically through its own steps
    /// (it always has a way back: the old program is renamed back): a
    /// failed download isn't tried again before the next check; the
    /// service's stop or a withdrawal after the download leaves the
    /// program untouched; the release's own zip replaces the program and
    /// relaunches once.
    #[tokio::test]
    async fn the_portable_build_installs_automatically_through_its_own_steps() {
        let mut e = Env::new(Mode::Auto, InstallKind::Portable);
        e.settings.send_modify(|s| s.wait_days = 0);
        let app = e.dir.path().join("app");
        std::fs::create_dir_all(app.join("data")).unwrap();
        std::fs::write(app.join("lodestar.exe"), b"old").unwrap();
        let sys = Arc::new(PortableSys {
            program: app.join("lodestar.exe"),
            private: true.into(),
            restarts: Default::default(),
        });
        e.installer = true;
        e.portable = Some(sys.clone());
        e.data = Some(app.join("data"));
        e.n = None;
        e.n = Some(e.open(InstallKind::Portable));
        // The release pins its own zip; a download that doesn't match the
        // pin fails first.
        let zip = super::super::portable::test_zip(&[(
            "lodestar-0.5.5-x86_64-windows-portable/lodestar.exe",
            b"new",
        )]);
        let mut r = release_with("0.5.5", &["portable"]);
        r["date"] = json!(NOW - 10 * DAY);
        r["artifacts"][0]["sha256"] = json!(lodestar_update::Sha256::of(&zip).to_hex());
        r["artifacts"][0]["size"] = json!(zip.len());
        e.serve(Channel::Stable, vec![r]);
        let url = "https://github.com/dvortsis/lodestar-v2/releases/download/v0.5.5/lodestar.zip";
        e.downloads.serve(url, 200, None, &vec![0; zip.len()]);
        let status = e.check().await;
        assert_eq!(status["releases"][0]["eligible"], true, "{status}");
        e.now.store(WINDOW, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(e.n().due_install(), Some(v("0.5.5")));
        auto_install(&e, "0.5.5").await;
        assert_eq!(asked(&e), [url], "the zip alone");
        assert!(
            failed_with(&e, "0.5.5", "download_mismatch"),
            "{:?}",
            e.states()
        );
        assert_eq!(std::fs::read(app.join("lodestar.exe")).unwrap(), b"old");
        assert_eq!(sys.restarts.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert_eq!(e.n().due_install(), None, "not before the next check");
        // The stop after the download (of the release's own zip from here
        // on): the program isn't touched, nothing fails, and it's tried
        // again later.
        e.downloads.serve(url, 200, None, &zip);
        let one = e.n().inner.checking.clone().lock_owned().await;
        e.n().run_check(one).await;
        let (stop, stopped) = watch::channel(false);
        *lock(&e.n().inner.stop) = Some(stopped);
        *lock(&e.n().inner.before_start) = Some(Box::new(move || {
            let _ = stop.send(true);
        }));
        let failures = lock(&e.events)
            .iter()
            .filter(|ev| ev.state == UpdatesState::Failed)
            .count();
        auto_install(&e, "0.5.5").await;
        // Counted first: the guard mustn't live into `e.states()`.
        let after = lock(&e.events)
            .iter()
            .filter(|ev| ev.state == UpdatesState::Failed)
            .count();
        assert_eq!(after, failures, "{:?}", e.states());
        assert_eq!(std::fs::read(app.join("lodestar.exe")).unwrap(), b"old");
        assert_eq!(e.n().due_install(), Some(v("0.5.5")), "not held back");
        *lock(&e.n().inner.stop) = None;
        // A switch to Off or a pause during the download: the program isn't
        // touched, and the outcome is `withdrawn`.
        assert_eq!(e.n().due_install(), Some(v("0.5.5")));
        let n = e.n().clone();
        *lock(&e.n().inner.before_start) = Some(Box::new(move || n.withdraw()));
        auto_install(&e, "0.5.5").await;
        *lock(&e.n().inner.before_start) = None;
        assert!(failed_with(&e, "0.5.5", "withdrawn"), "{:?}", e.states());
        assert_eq!(std::fs::read(app.join("lodestar.exe")).unwrap(), b"old");
        assert!(!app.join("data").join("bin").join("portable.json").exists());
        assert_eq!(sys.restarts.load(std::sync::atomic::Ordering::SeqCst), 0);
        // Installed: the new program in place, and one relaunch into it.
        let one = e.n().inner.checking.clone().lock_owned().await;
        e.n().run_check(one).await;
        assert_eq!(e.n().due_install(), Some(v("0.5.5")));
        auto_install(&e, "0.5.5").await;
        assert_eq!(std::fs::read(app.join("lodestar.exe")).unwrap(), b"new");
        assert_eq!(sys.restarts.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(lock(&e.n().inner.installing).is_none());
        let last = lock(&e.events).last().cloned();
        assert_eq!(
            last.map(|ev| ev.state),
            Some(UpdatesState::Installing),
            "{:?}",
            e.states()
        );
    }

    // --- Roll back (X-win-upd-manual-rollback-2) ----------------------------

    /// A pre-migration snapshot's name beside the store.
    const SNAP: &str = "lodestar.pre-v8.db";

    /// Adds `n` torrents to the store at `db`, after those it has.
    fn add_torrents(db: &Path, n: usize) {
        let conn = lodestar_store::rusqlite::Connection::open(db).unwrap();
        let have: i64 = conn
            .query_row("SELECT count(*) FROM torrents", [], |r| r.get(0))
            .unwrap();
        for i in 0..n {
            let mut hash = [0u8; 20];
            hash[..8].copy_from_slice(&(have as u64 + i as u64 + 1).to_be_bytes());
            conn.execute(
                "INSERT INTO torrents (info_hash, name, size, piece_len, piece_count, \
                 file_count, info_size, flags, discovered_at, metadata_at, last_seen_at) \
                 VALUES (?1, 't', 1, 16384, 1, 1, 1, 0, 1, 1, 1)",
                [&hash[..]],
            )
            .unwrap();
        }
    }

    /// A store with 3 torrents, its snapshot `SNAP` (in WAL mode, like the
    /// store), then 2 more torrents: a Roll back would lose 2.
    fn stores(e: &Env) -> PathBuf {
        let db = e.dir.path().join("lodestar.db");
        drop(lodestar_store::Store::open(&db, lodestar_store::StoreConfig::default()).unwrap());
        add_torrents(&db, 3);
        let snap = e.dir.path().join(SNAP);
        let conn = lodestar_store::rusqlite::Connection::open(&db).unwrap();
        conn.execute("VACUUM INTO ?1", [snap.to_str().unwrap()])
            .unwrap();
        drop(conn);
        let conn = lodestar_store::rusqlite::Connection::open(&snap).unwrap();
        let mode: String = conn
            .query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))
            .unwrap();
        assert_eq!(mode, "wal");
        drop(conn);
        add_torrents(&db, 2);
        snap
    }

    /// The helper's copy of its plan, as it writes it.
    fn plan(e: &Env, from: &str, to: &str, snapshot: Option<&str>) {
        let updates = e.dir.path().join(super::super::msi::UPDATES);
        std::fs::create_dir_all(&updates).unwrap();
        let copy = super::super::msi::PlanCopy {
            format: 1,
            from: from.into(),
            to: to.into(),
            snapshot: snapshot.map(String::from),
        };
        std::fs::write(
            updates.join(super::super::msi::PLAN),
            serde_json::to_vec(&copy).unwrap(),
        )
        .unwrap();
    }

    /// The helper's copy of who signed what, for files `release_with` lists.
    fn signed(e: &Env, entries: &[(&str, &str)]) {
        let updates = e.dir.path().join(super::super::msi::UPDATES);
        std::fs::create_dir_all(&updates).unwrap();
        std::fs::write(
            updates.join(super::super::signer::SIGNERS),
            record(entries).to_string(),
        )
        .unwrap();
    }

    fn record(entries: &[(&str, &str)]) -> Value {
        let sha256 = lodestar_update::Sha256::of(b"x").to_hex();
        let entries: Vec<Value> = entries
            .iter()
            .map(|(version, key)| json!({"version": version, "sha256": sha256, "key": key}))
            .collect();
        json!({"format": 1, "entries": entries})
    }

    /// The release key's successor.
    fn successor() -> lodestar_update::testing::TestKey {
        lodestar_update::testing::TestKey::new(5)
    }

    /// `trust.json` learns that the release key was rotated to
    /// [`successor`].
    fn rotate(e: &Env) {
        use lodestar_update::testing::statement;
        let role = lodestar_update::Role::Release;
        let rot = statement(&e.trust.recovery, 1, role, &successor().public(), 1);
        let state =
            lodestar_update::TrustState::rebuild(&e.trust.embedded(vec![rot]), &[]).unwrap();
        std::fs::create_dir_all(e.bin_file("")).unwrap();
        std::fs::write(e.bin_file(trust_file::FILE), state.to_bytes().unwrap()).unwrap();
        *lock(&e.n().inner.trust) = None;
    }

    /// The running version's signing key, rotated out later: the notice
    /// and `running.revoked_key`, with updates off too and nothing checked.
    /// Shown only for a recorded key that was rotated out.
    #[test]
    fn a_running_version_whose_key_was_rotated_out_has_a_notice() {
        let e = Env::new(Mode::Off, InstallKind::Msi);
        let old = e.trust.release.public().id();
        let shows = || {
            let s = e.status();
            let notice = Env::notices(&s).contains(&REVOKED_KEY);
            assert_eq!(s["running"]["revoked_key"], notice, "{s}");
            notice
        };
        assert!(!shows(), "no record");
        signed(&e, &[("0.5.3", &old)]);
        assert!(!shows(), "still in force");
        rotate(&e);
        assert!(shows());
        for other in [
            vec![("0.5.3", successor().public().id())],
            vec![("0.5.3", "0123456789ABCDEF".to_owned())],
            vec![("0.5.2", old.clone())],
        ] {
            let other: Vec<_> = other.iter().map(|(v, k)| (*v, k.as_str())).collect();
            signed(&e, &other);
            assert!(!shows(), "{other:?}");
        }
        let path = e.dir.path().join(super::super::msi::UPDATES);
        std::fs::write(path.join(super::super::signer::SIGNERS), b"{ damaged").unwrap();
        assert!(!shows(), "damaged");
    }

    /// A list the successor signed that names exactly the installed file
    /// ends the notice; one that names another file, or withdraws the
    /// version, doesn't. A newer release can be installed from the notice.
    #[tokio::test]
    async fn a_current_list_with_the_same_file_ends_the_notice() {
        let e = Env::installing();
        signed(&e, &[("0.5.3", &e.trust.release.public().id())]);
        rotate(&e);
        let serve = |ts: i64, releases: Vec<Value>| {
            let mut m = manifest(Channel::Stable, ts as u64, "0.0.1", b"x");
            m["releases"] = Value::Array(releases);
            let signed = successor().signed(&bytes(&m));
            e.fake.serve(STABLE, 200, None, &envelope(&signed, None));
        };
        let same = || release_with("0.5.3", &["msi"]);
        let mut other = same();
        other["artifacts"][0]["sha256"] = json!(lodestar_update::Sha256::of(b"y").to_hex());
        let mut withdrawn = same();
        withdrawn["withdrawn"] = json!(true);
        let newer = release_with("0.5.4", &["msi"]);
        for (ts, releases, shown) in [
            (NOW, vec![newer.clone(), other], true),
            (NOW + 1, vec![newer.clone(), withdrawn], true),
            (NOW + 2, vec![newer, same()], false),
        ] {
            serve(ts, releases);
            e.recheck().await;
            let s = e.status();
            assert_eq!(s["status"]["state"], "ok", "{s}");
            assert_eq!(s["running"]["revoked_key"], shown, "{s}");
            assert_eq!(Env::notices(&s).contains(&REVOKED_KEY), shown);
            assert_eq!(s["capability"]["can_install"], true, "{s}");
            assert_eq!(Env::versions(&s)[0], "0.5.4");
        }
    }

    /// A list counts only while its own key is in force: one the release key
    /// signed, naming the installed file, no longer ends the notice once
    /// that key is rotated out.
    #[tokio::test]
    async fn a_list_by_a_replaced_key_doesnt_end_the_notice() {
        let e = Env::installing();
        signed(&e, &[("0.5.3", &e.trust.release.public().id())]);
        e.serve(Channel::Stable, vec![release_with("0.5.3", &["msi"])]);
        assert_eq!(e.check().await["running"]["revoked_key"], false);
        rotate(&e);
        let s = e.status();
        assert_eq!(s["running"]["revoked_key"], true, "{s}");
        assert!(Env::notices(&s).contains(&REVOKED_KEY), "{s}");
    }

    /// A check whose list carries the rotation shows the notice at once.
    #[tokio::test]
    async fn a_check_that_learns_of_the_rotation_shows_the_notice() {
        use lodestar_update::testing::statement;
        let e = Env::installing();
        signed(&e, &[("0.5.3", &e.trust.release.public().id())]);
        assert_eq!(e.status()["running"]["revoked_key"], false);
        let mut m = manifest(Channel::Stable, NOW as u64, "0.5.4", b"x");
        let role = lodestar_update::Role::Release;
        let rot = statement(&e.trust.recovery, 1, role, &successor().public(), 1);
        m["statements"] = json!([rot]);
        let list = successor().signed(&bytes(&m));
        e.fake.serve(STABLE, 200, None, &envelope(&list, None));
        e.recheck().await;
        let s = e.status();
        assert_eq!(s["status"]["state"], "ok", "{s}");
        assert_eq!(s["running"]["revoked_key"], true, "{s}");
        assert!(Env::notices(&s).contains(&REVOKED_KEY), "{s}");
    }

    /// Roll back stays offered, and says when the version it reinstalls
    /// was signed with a key rotated out since.
    #[test]
    fn roll_back_says_when_its_versions_key_was_rotated_out() {
        let e = Env::installing();
        stores(&e);
        plan(&e, "0.5.2", "0.5.3", Some(SNAP));
        signed(&e, &[("0.5.2", &e.trust.release.public().id())]);
        assert_eq!(e.status()["rollback"]["revoked_key"], Value::Null);
        rotate(&e);
        let s = e.status();
        assert_eq!(s["rollback"]["revoked_key"], true, "{s}");
        assert_eq!(s["rollback"]["available"], true, "{s}");
        assert_eq!(s["running"]["revoked_key"], false, "{s}");
    }

    /// The files beside the snapshot, and its bytes.
    fn around(snap: &Path) -> (Vec<String>, Vec<u8>) {
        let dir = snap.parent().unwrap();
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("lodestar.pre-v8.db"))
            .collect();
        names.sort();
        (names, std::fs::read(snap).unwrap())
    }

    /// Roll back is offered from the helper's copy of its plan: where it
    /// goes, whether it restores the store, and the torrents stored since
    /// the snapshot, which it would lose. The snapshot is counted without
    /// a write to it or beside it (no `-wal`, `-shm` or `-journal`).
    #[test]
    fn roll_back_is_offered_from_the_helpers_plan() {
        let e = Env::installing();
        let rollback = |e: &Env| e.status()["rollback"].clone();
        assert_eq!(rollback(&e)["reason"], "no_previous_version");
        let snap = stores(&e);
        plan(&e, "0.5.2", "0.5.3", Some(SNAP));
        let before = around(&snap);
        let r = rollback(&e);
        assert_eq!(r["available"], true, "{r}");
        assert_eq!(r["reason"], Value::Null, "{r}");
        assert_eq!(r["to_version"], "0.5.2");
        assert_eq!(r["restores_store"], true);
        assert_eq!(r["lost_torrents"], 2);
        assert_eq!(around(&snap), before, "nothing written to it or beside it");
        assert_eq!(before.0, [SNAP], "{:?}", before.0);
        // The snapshot locked by its own writer: still offered, uncounted.
        *lock(&e.n().inner.lost) = None;
        let held = lodestar_store::rusqlite::Connection::open(&snap).unwrap();
        held.execute_batch("PRAGMA locking_mode = EXCLUSIVE; BEGIN EXCLUSIVE;")
            .unwrap();
        let r = rollback(&e);
        assert_eq!(r["available"], true, "{r}");
        drop(held);
        // The store kept: offered, nothing lost to count.
        plan(&e, "0.5.2", "0.5.3", None);
        let r = rollback(&e);
        assert_eq!(
            (&r["available"], &r["restores_store"], &r["lost_torrents"]),
            (&Value::Bool(true), &Value::Bool(false), &Value::Null),
            "{r}"
        );
    }

    /// Each reason Roll back isn't offered: no copy, or one for another
    /// version, not older, damaged or naming something that isn't a
    /// snapshot beside the store (`no_previous_version`); its snapshot gone
    /// (`snapshot_missing`); a request the helper hasn't answered, or a
    /// rollback's marker (`busy`). The portable build's isn't built.
    #[test]
    fn roll_back_says_why_it_isnt_offered() {
        let reason = |e: &Env| e.status()["rollback"]["reason"].clone();
        let e = Env::installing();
        stores(&e);
        for (from, to, snapshot) in [
            ("0.5.2", "0.5.4", Some(SNAP)),
            ("0.5.3", "0.5.3", Some(SNAP)),
            ("0.5.4", "0.5.3", None),
            ("0.5.2", "0.5.3", Some("lodestar.db")),
            ("0.5.2", "0.5.3", Some("..\\lodestar.pre-v8.db")),
            ("0.5.2", "0.5.3", Some("other.pre-v8.db")),
            ("x", "0.5.3", None),
        ] {
            plan(&e, from, to, snapshot);
            assert_eq!(
                reason(&e),
                "no_previous_version",
                "{from} {to} {snapshot:?}"
            );
        }
        std::fs::write(
            e.dir
                .path()
                .join(super::super::msi::UPDATES)
                .join(super::super::msi::PLAN),
            b"{",
        )
        .unwrap();
        assert_eq!(reason(&e), "no_previous_version");
        plan(&e, "0.5.2", "0.5.3", Some("lodestar.pre-v9.db"));
        assert_eq!(reason(&e), "snapshot_missing");
        plan(&e, "0.5.2", "0.5.3", Some(SNAP));
        assert_eq!(reason(&e), Value::Null);
        std::fs::write(e.bin_file(super::super::rollback::MARKER), b"{}").unwrap();
        assert_eq!(reason(&e), "busy");
        std::fs::remove_file(e.bin_file(super::super::rollback::MARKER)).unwrap();
        super::super::msi::request_rollback(e.dir.path(), &Version::new(0, 5, 3), Channel::Stable)
            .unwrap();
        assert_eq!(reason(&e), "busy", "a request the helper hasn't answered");
        let p = Env::new(Mode::Notify, InstallKind::Portable);
        plan(&p, "0.5.2", "0.5.3", None);
        assert_eq!(reason(&p), NOT_BUILT_YET.code());
    }

    /// `POST /updates/rollback` writes the `rollback` request and starts
    /// the helper's task once; while the helper hasn't answered, Roll back
    /// is busy, and a switch to Off doesn't take the request back (it
    /// isn't an install). Refused when it isn't offered, and when the task
    /// won't start, with the request taken back.
    #[tokio::test]
    async fn roll_back_asks_the_helper() {
        use std::sync::atomic::Ordering::SeqCst;
        let e = Env::installing();
        let n = e.n();
        assert_eq!(
            UpdatesApi::rollback(n).await.unwrap_err(),
            UpdatesError::RollbackUnavailable("no_previous_version")
        );
        let request = e
            .dir
            .path()
            .join(super::super::msi::UPDATES)
            .join(super::super::msi::REQUEST);
        assert!(!request.exists());
        plan(&e, "0.5.2", "0.5.3", None);
        e.start_fails.store(true, SeqCst);
        assert_eq!(
            UpdatesApi::rollback(n).await.unwrap_err(),
            UpdatesError::RollbackUnavailable("helper_unavailable")
        );
        assert!(!request.exists(), "taken back");
        e.start_fails.store(false, SeqCst);
        let status = serde_json::to_value(UpdatesApi::rollback(n).await.unwrap()).unwrap();
        assert_eq!(e.started.load(SeqCst), 1);
        let (r, v) = super::super::msi::parse_request(&std::fs::read(&request).unwrap()).unwrap();
        assert_eq!(
            (r.action, v),
            (super::super::msi::Action::Rollback, Version::new(0, 5, 3))
        );
        assert!(
            e.states()
                .contains(&(UpdatesState::Restarting, Some("0.5.2".into())))
        );
        assert_eq!(status["rollback"]["reason"], "busy", "{status}");
        assert_eq!(
            UpdatesApi::rollback(n).await.unwrap_err(),
            UpdatesError::RollbackUnavailable("busy")
        );
        assert_eq!(e.started.load(SeqCst), 1);
        n.withdraw();
        assert!(request.exists(), "Off doesn't take a Roll back back");
        // Answered: offered again, from the next copy.
        let answer = super::super::msi::Answer {
            format: 1,
            id: r.answer_id(),
            version: "0.5.3".into(),
            outcome: "refused".into(),
            code: Some("snapshot_missing".into()),
            restart: false,
            detail: None,
            at: NOW as u64,
        };
        std::fs::write(
            request.with_file_name(super::super::msi::RESULT),
            serde_json::to_vec(&answer).unwrap(),
        )
        .unwrap();
        assert_eq!(e.status()["rollback"]["available"], true);
        // The refusal reaches the screen, left at `restarting`, once.
        let failed = |e: &Env| {
            lock(&e.events)
                .iter()
                .filter(|ev| ev.state == UpdatesState::Failed)
                .map(|ev| (ev.version.clone(), ev.error.clone()))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            failed(&e),
            [(Some("0.5.3".into()), Some("snapshot_missing".into()))]
        );
        e.status();
        assert_eq!(failed(&e).len(), 1);
        // One the helper never takes is taken back once the guard lifts:
        // Roll back is asked for now or not at all.
        UpdatesApi::rollback(n).await.unwrap();
        assert!(request.exists());
        e.now.fetch_add(HANDED_FOR + 1, SeqCst);
        assert_eq!(e.status()["rollback"]["available"], true);
        assert!(!request.exists(), "taken back");
        // And the screen, left at `restarting`, says so, once: with the
        // running version, as a refusal has.
        e.status();
        assert_eq!(
            failed(&e)[1..],
            [(Some("0.5.3".into()), Some(HELPER_UNANSWERED.into()))]
        );
        let after = lock(&e.events).last().map(|ev| ev.state);
        assert_eq!(after, Some(UpdatesState::Failed));
    }

    /// Review B1: an answered request stays in `updates\` until the next
    /// one replaces it. The command line asks the service's rule
    /// ([`waiting`]), not whether a file is there: after an update that
    /// passed, and after a refused Roll back, Roll back is offered.
    #[test]
    fn the_command_line_roll_back_isnt_blocked_by_an_answered_request() {
        let e = Env::installing();
        let (data, db) = (e.dir.path(), e.dir.path().join("lodestar.db"));
        let running = Version::new(0, 5, 3);
        let request = data
            .join(super::super::msi::UPDATES)
            .join(super::super::msi::REQUEST);
        stores(&e);
        plan(&e, "0.5.2", "0.5.3", Some(SNAP));
        let offered = || {
            let asked = std::cell::Cell::new(false);
            let got = rollback_offline(
                data,
                &db,
                &running,
                Channel::Stable,
                None,
                |_| {
                    asked.set(true);
                    Ok(false)
                },
                || Ok(()),
            );
            (got, asked.get())
        };
        // The install of 0.5.3, answered `installed` (probation passed).
        let id = "cd".repeat(16);
        let install = json!({"format": 1, "id": id, "version": "0.5.3", "channel": "stable"});
        std::fs::write(&request, install.to_string()).unwrap();
        assert_eq!(waiting(data), Pending::Waiting, "unanswered");
        assert!(offered().0.unwrap_err().contains("under way"));
        answered_to(&e, &id, "installed", "0.5.3", NOW);
        assert_eq!(waiting(data), Pending::Nothing);
        assert_eq!(
            offered(),
            (Ok(None), true),
            "offered after the update passed"
        );
        // Blocked (1920): the helper retries it, so it still waits.
        answered_to(&e, &id, INSTALL_BLOCKED, "0.5.3", NOW);
        assert!(offered().0.unwrap_err().contains("under way"));
        // A Roll back the helper refused: offered again.
        let r = super::super::msi::request_rollback(data, &running, Channel::Stable).unwrap();
        assert!(
            offered().0.unwrap_err().contains("under way"),
            "not answered yet"
        );
        answered_to(&e, &r.answer_id(), "refused", "0.5.3", NOW);
        assert_eq!(offered(), (Ok(None), true), "offered again after a refusal");
        // An answer to the plain id doesn't answer the Roll back (`manual-`).
        answered_to(&e, &r.id, "refused", "0.5.3", NOW);
        assert_eq!(waiting(data), Pending::Waiting);
        // Unanswered but stale: it doesn't count either.
        std::fs::File::options()
            .write(true)
            .open(&request)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - REQUEST_FRESH - Duration::from_secs(60))
            .unwrap();
        assert!(matches!(waiting(data), Pending::Stale(s) if s.id == r.id));
        assert_eq!(offered(), (Ok(None), true), "a stale request");
        // A Roll back's is stale after an hour (the helper refuses it then),
        // an install's after a day.
        let aged = |secs: u64| {
            std::fs::File::options()
                .write(true)
                .open(&request)
                .unwrap()
                .set_modified(std::time::SystemTime::now() - Duration::from_secs(secs))
                .unwrap();
        };
        let r = super::super::msi::request_rollback(data, &running, Channel::Stable).unwrap();
        aged(super::super::helper::ROLLBACK_FRESH - 60);
        assert_eq!(waiting(data), Pending::Waiting);
        aged(super::super::helper::ROLLBACK_FRESH + 60);
        assert!(
            matches!(waiting(data), Pending::Stale(s) if s.id == r.id),
            "a Roll back's hour"
        );
        std::fs::write(&request, install.to_string()).unwrap();
        aged(super::super::helper::ROLLBACK_FRESH + 60);
        assert_eq!(waiting(data), Pending::Waiting, "an install's day");
    }

    /// The command line says what a Roll back does to the settings when it
    /// restores the snapshot, and what the version it goes to lacks.
    #[test]
    fn the_command_line_roll_back_says_what_stays_as_it_is_now() {
        use crate::update::restore_scrub::SETTINGS;
        let warning = "can't limit crawling to a VPN interface";
        for (from, to, snapshot) in [
            ("0.5.2", "0.5.3", Some(SNAP)),
            ("0.5.2", "0.5.3", None),
            ("0.6.0", "0.6.1", Some(SNAP)),
        ] {
            let e = Env::installing();
            stores(&e);
            plan(&e, from, to, snapshot);
            let mut said = String::new();
            let got = rollback_offline(
                e.dir.path(),
                &e.dir.path().join("lodestar.db"),
                &to.parse().unwrap(),
                Channel::Stable,
                None,
                |s| {
                    said = s.to_string();
                    Ok(false)
                },
                || Ok(()),
            );
            assert_eq!(got, Ok(None));
            assert_eq!(said.contains(SETTINGS), snapshot.is_some(), "{said}");
            assert_eq!(said.contains(warning), from == "0.5.2", "{said}");
        }
    }

    /// Review P2: the confirmation waits on the administrator, so the
    /// command line asks again before it writes: a request handed to the
    /// helper meanwhile isn't replaced.
    #[test]
    fn the_command_line_roll_back_asks_again_after_the_confirmation() {
        let e = Env::installing();
        let (data, db) = (e.dir.path(), e.dir.path().join("lodestar.db"));
        let running = Version::new(0, 5, 3);
        let request = data
            .join(super::super::msi::UPDATES)
            .join(super::super::msi::REQUEST);
        stores(&e);
        plan(&e, "0.5.2", "0.5.3", Some(SNAP));
        let install = json!({"format": 1, "id": "ef".repeat(16), "version": "0.5.4",
            "channel": "stable"});
        let got = rollback_offline(
            data,
            &db,
            &running,
            Channel::Stable,
            None,
            |_| {
                // The service hands an install over while the prompt is up.
                std::fs::write(&request, install.to_string()).unwrap();
                Ok(true)
            },
            || panic!("not started"),
        );
        assert!(got.unwrap_err().contains("under way"));
        let (kept, _) =
            super::super::msi::parse_request(&std::fs::read(&request).unwrap()).unwrap();
        assert_eq!(
            kept.action,
            super::super::msi::Action::Install,
            "the install's request stays"
        );
    }

    /// `lodestar rollback --update` on Windows: refused when Roll back
    /// isn't offered or something's under way; otherwise it shows what it
    /// would do (where it goes, the torrents lost), asks, and only once
    /// confirmed writes the `rollback` request and starts the helper's
    /// task. A task that won't start leaves no request behind.
    #[test]
    fn the_command_line_roll_back_asks_the_helper_once_confirmed() {
        use std::cell::Cell;
        let e = Env::installing();
        let (data, db) = (e.dir.path(), e.dir.path().join("lodestar.db"));
        let running = Version::new(0, 5, 3);
        let request = data
            .join(super::super::msi::UPDATES)
            .join(super::super::msi::REQUEST);
        let started = Cell::new(0);
        let start = || {
            started.set(started.get() + 1);
            Ok(())
        };
        let ask = |answer: bool, start: &dyn Fn() -> std::io::Result<()>| {
            let shown = std::cell::RefCell::new(String::new());
            let got = rollback_offline(
                data,
                &db,
                &running,
                Channel::Stable,
                Some(&e.trust.embedded(vec![])),
                |summary| {
                    *shown.borrow_mut() = summary.to_string();
                    Ok(answer)
                },
                start,
            );
            (got, shown.into_inner())
        };
        let (got, _) = ask(true, &start);
        assert!(got.unwrap_err().contains("no previous version"));
        stores(&e);
        plan(&e, "0.5.2", "0.5.3", Some(SNAP));
        signed(&e, &[("0.5.2", &e.trust.release.public().id())]);
        rotate(&e);
        let (_, shown) = ask(false, &start);
        assert!(shown.contains("the key that signed 0.5.2"), "{shown}");
        signed(&e, &[]);
        let (got, shown) = ask(false, &start);
        assert_eq!(got, Ok(None));
        assert!(!shown.contains("Warning"), "{shown}");
        assert!(
            shown.contains("to 0.5.2") && shown.contains("2 torrents"),
            "{shown}"
        );
        assert!(!request.exists() && started.get() == 0, "not confirmed");
        let fails = || Err(std::io::Error::other("schtasks failed"));
        let (got, _) = ask(true, &fails);
        assert!(got.unwrap_err().contains("Nothing was changed"));
        assert!(!request.exists(), "taken back");
        let (got, _) = ask(true, &start);
        assert!(got.unwrap().unwrap().contains("roll back to 0.5.2"));
        assert_eq!(started.get(), 1);
        let (r, _) = super::super::msi::parse_request(&std::fs::read(&request).unwrap()).unwrap();
        assert_eq!(r.action, super::super::msi::Action::Rollback);
        let (got, _) = ask(true, &start);
        assert!(
            got.unwrap_err().contains("under way"),
            "a request is waiting"
        );
        std::fs::remove_file(&request).unwrap();
        std::fs::write(e.bin_file(super::super::rollback::MARKER), b"{}").unwrap();
        let (got, _) = ask(true, &start);
        assert!(
            got.unwrap_err().contains("under way"),
            "a rollback's marker"
        );
        assert_eq!(started.get(), 1);
        std::fs::remove_file(e.bin_file(super::super::rollback::MARKER)).unwrap();
        std::fs::remove_file(data.join(SNAP)).unwrap();
        let (got, _) = ask(true, &start);
        assert!(got.unwrap_err().contains("snapshot"));
    }
}
