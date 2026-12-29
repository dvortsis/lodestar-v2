//! The watch folder (UP-1, `docs/decisions/2026-11-12-UP-1.md`, plan
//! §4.3): `.torrent` files dropped into one folder are taken exactly as
//! uploads are, through the pipeline's `local_torrent` (the same read,
//! the same judgement, the same commit), then moved to `added/` or
//! `failed/` inside the folder, or deleted, so they're never read again.
//!
//! - **Polling, not filesystem events,** every [`POLL_EVERY`]: works on
//!   Docker bind mounts and SMB. Each poll keeps at most [`MAX_SCAN`]
//!   `.torrent` names (among at most [`MAX_LIST`] entries) and submits at
//!   most [`MAX_SUBMIT`] files, in name order, resuming after the last
//!   file taken. The folder and the data-directory rule are checked again
//!   on every poll; a problem pauses the watch until it's fixed.
//! - **Only regular `.torrent` files directly in the folder.** Nothing is
//!   followed: not a symbolic link, a junction or any other reparse
//!   point, the folder's own `added/` and `failed/` included. A file is
//!   checked through its open handle, not its name. On Unix every step
//!   that acts on a file (open, mkdir, rename, unlink) goes through the
//!   folder's own handle, opened without following, and the file is
//!   opened `O_NOFOLLOW`; the listing and each entry's type are only
//!   hints. On Windows a file is opened as a reparse point itself and
//!   refused if it is one. A file over `local_torrent::MAX_BYTES` is
//!   never read.
//! - **A file is read once it's complete:** its size and modification
//!   time the same on two polls in a row, and not held open by another
//!   program (skipped, never failed).
//! - **A Malformed verdict is held for [`MALFORMED_SPAN`]**
//!   (X-watch-stall-retry): a copy over SMB or NFS that stalls (a disk
//!   spinning up, Wi-Fi roaming) looks complete and reads as malformed.
//!   Such a file stays where it is, and isn't read again until it has
//!   stayed unchanged for 60 s since that read. It goes to `failed/` only
//!   if it reads as malformed then, with the same size and modification
//!   time. One that changed is still being written: the span starts again
//!   from its next read. A file is pending at most [`PENDING_FOR`] from
//!   its first malformed read, however often it changes, then failed; at
//!   most [`MAX_HELD`] files are pending at once, and past that the
//!   oldest is failed.
//! - **Never read twice,** but for a held Malformed verdict (above), the
//!   one deliberate re-read. A file that can't be moved or deleted yet is
//!   remembered in a bounded set, never read again, and its move retried
//!   quietly each poll; when the set is full the watch holds. A name that
//!   leaves the folder is forgotten once a whole listing shows it gone.
//! - **On Windows a link entry stays where it is,** never read: it's
//!   remembered in a bounded set of its own, which never holds the watch
//!   (rv-765 I3). The folder, `added\` and `failed\` are held open for
//!   the whole poll without delete sharing, so none of them can be renamed
//!   or swapped for a junction while it runs (rv-765 I2).
//! - **No file name in any log line or status**, only counts and causes:
//!   names in a user's folder are often torrent titles.
//! - **Lodestar removes its own copies of a torrent it doesn't keep.** A
//!   file refused or held at intake, or whose torrent a hold already
//!   covers, is deleted, not kept in `failed/` or `added/`. Each file
//!   moved to `added/` is recorded in an index in the data directory
//!   ([`index`]); a copy whose torrent a hold later covers is deleted from
//!   `added/`: on each poll after the store removed something, a bounded
//!   share of the index on every other poll, and all of it once the watch
//!   starts. Only a regular file with the size and identity recorded is
//!   deleted, through the subfolder's own handle; anything else in its
//!   place is left alone, and its entry dropped. A file in `added/` that
//!   isn't in the index yet (moved there by an earlier build) is read once,
//!   as intake reads a file, and recorded. Files an earlier build kept in
//!   `failed/` as refused or held are deleted when the watch starts.

use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

#[path = "watch_index.rs"]
mod index;

#[cfg(test)]
#[path = "watch_floor_tests.rs"]
mod floor_tests;

use lodestar_log::{Count, log_event};
use lodestar_pipeline::local_torrent::{Closed, MAX_BYTES, Outcome, Uploads};
use tokio::sync::watch;
use tokio::task::JoinHandle;

#[cfg(not(unix))]
use crate::settings::watch_folder::is_link;
use crate::settings::watch_folder::{After, FolderProblem, Watch, folder_problem};

/// How often the folder is looked at: 10 s (≥ 5 s, plan §4.3; a §2.26
/// number). A file is read on the second poll that sees it unchanged, so
/// about 10–20 s after it's complete.
pub const POLL_EVERY: Duration = Duration::from_secs(10);
/// Directory entries looked at per poll, at most (a §2.26 number): enough
/// for any folder a person fills by hand, while a folder of a million
/// entries costs one bounded listing per poll, not a stall.
pub const MAX_SCAN: usize = if cfg!(test) { 64 } else { 10_000 };
/// Directory entries read per poll, at most, `.torrent` or not (a §2.26
/// number): a bound on the listing's cost, high enough that other files
/// left in the folder don't hide new torrents.
pub const MAX_LIST: usize = if cfg!(test) { 200 } else { 200_000 };
/// Files read and submitted per poll, at most (a §2.26 number): 32 every
/// 10 s is about 190 a minute, more than the judge's share of the
/// pipeline should take from the crawl, and one file is held at a time.
pub const MAX_SUBMIT: usize = 32;
/// Files that couldn't be moved or deleted, remembered so they're never
/// read again (a §2.26 number). When it's full the watch stops. Tests use
/// 4, so filling it takes a few files.
pub const MAX_STUCK: usize = if cfg!(test) { 4 } else { 1024 };
/// How long a file read as malformed must stay unchanged before a second
/// malformed read fails it: 60 s of wall-clock time, whatever the poll
/// interval (runner, 2026-11-13, a §2.26 number). A single stall under
/// about 70 s always survives; one over about 90 s doesn't.
pub const MALFORMED_SPAN: Duration = Duration::from_secs(60);
/// How long a file may stay pending after its first malformed read, at
/// most, however often it changes: 10 min of wall-clock time (runner,
/// 2026-11-13, a §2.26 number). Then it goes to `failed/` as malformed,
/// without another read. A copy that's slow but still making progress
/// has that long to finish.
pub const PENDING_FOR: Duration = Duration::from_secs(600);
/// Files pending after a malformed read, at most (a §2.26 number, as
/// [`MAX_STUCK`]). A new one past that sends the oldest pending file to
/// `failed/` as malformed, counted in `watch.took`'s `pending_full`.
/// Tests use 4.
pub const MAX_HELD: usize = if cfg!(test) { 4 } else { 1024 };
/// Numbered names tried for a clash in `added/` or `failed/`.
const MAX_SUFFIX: u32 = 1000;

pub const ADDED: &str = "added";
pub const FAILED: &str = "failed";
/// Index entries checked against the holds per poll, in turn, with
/// [`POLL_EVERY`] (§2.26 numbers): [`CHANGED_SLICE`] on a poll after the
/// store's log moved, [`CHECK_SLICE`] on any other, and the whole index
/// once the watch starts. So an index of up to 4,096 entries is checked
/// whole within one poll of a change; a full one of
/// [`index::MAX_ENTRIES`] within about 25 polls while the store is busy,
/// and about 65 minutes when it's quiet. The turn is kept in memory
/// only: after a restart, the whole index is checked first.
pub const CHECK_SLICE: usize = if cfg!(test) { 2 } else { 256 };
/// See [`CHECK_SLICE`].
pub const CHANGED_SLICE: usize = if cfg!(test) { 64 } else { 4_096 };
/// Hashes asked about per store read.
const HOLDS_BATCH: usize = 512;
/// Files in `added/` not in the index yet, read and recorded per poll.
const RECORD_PER_POLL: usize = 32;

lodestar_log::catalogue! {
    "lodestar-watch";
    /// The watch folder is being watched (the setting was applied, at
    /// start or when it changed).
    WATCH_STARTED {
        id: "watch.started",
        component: Sources,
        level: Info,
        message: "Watching a folder for .torrent files",
        fields: {},
    }
    /// The watch folder setting was cleared.
    WATCH_STOPPED {
        id: "watch.stopped",
        component: Sources,
        level: Info,
        message: "Stopped watching the folder",
        fields: {},
    }
    /// The watch can't run, and why (a fixed cause, never the path):
    /// `not_absolute`, `missing`, `not_directory`, `link`,
    /// `inside_data_dir`, `holds_data_dir`, `subfolder_link`,
    /// `subfolder_not_directory`, `subfolder_create_failed`,
    /// `unreadable` or `too_many_stuck`.
    WATCH_DISABLED {
        id: "watch.disabled",
        component: Sources,
        level: Warn,
        message: "The watch folder is off until its setting is fixed",
        fields: { reason: Label },
    }
    /// One poll took files: how many went to `added/` (or were deleted),
    /// how many to `failed/`, of those how many because judging failed on
    /// Lodestar's side (`errors`), not because of the file, and how many
    /// because too many files were pending after a malformed read
    /// (`pending_full`: the oldest pending file was failed to make room).
    WATCH_TOOK {
        id: "watch.took",
        component: Sources,
        level: Info,
        message: "Took .torrent files from the watch folder",
        fields: { added: Label, failed: Label, errors: Label, pending_full: Label },
    }
    /// A file couldn't be moved or deleted after it was taken (a
    /// read-only folder, say). It won't be read again; `stuck` is how
    /// many are remembered now. Once per file, never per poll.
    WATCH_STUCK {
        id: "watch.stuck",
        component: Sources,
        level: Warn,
        message: "Couldn't move a file out of the watch folder; it won't be read again",
        fields: { stuck: Label },
    }
    /// One poll deleted files from the watch folder whose torrent Lodestar
    /// doesn't keep (`removed`), and how many it couldn't delete yet
    /// (`errors`, tried again later). Counts only.
    WATCH_REMOVED {
        id: "watch.removed",
        component: Sources,
        level: Info,
        message: "Removed copies of torrents Lodestar doesn't keep from the watch folder",
        fields: { removed: Label, errors: Label },
    }
    /// The watch's list of the files it kept in `added/` is full
    /// (`entries`): new files are deleted after import, as in delete mode.
    /// Once when it fills, again only after it has had room.
    WATCH_INDEX_FULL {
        id: "watch.index_full",
        component: Sources,
        level: Warn,
        message: "The watch folder's list of kept files is full; new files are deleted after import",
        fields: { entries: Label },
    }
}

/// Why the watch isn't running.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Problem {
    Folder(FolderProblem),
    /// `added/` or `failed/` is a link or other reparse point.
    SubfolderLink,
    /// `added/` or `failed/` is there but isn't a directory.
    SubfolderNotDirectory,
    /// `added/` or `failed/` couldn't be created.
    SubfolderCreate,
    /// The folder can't be listed.
    Unreadable,
    /// [`MAX_STUCK`] files couldn't be moved.
    TooManyStuck,
}

impl Problem {
    pub fn code(self) -> &'static str {
        match self {
            Problem::Folder(p) => p.code(),
            Problem::SubfolderLink => "subfolder_link",
            Problem::SubfolderNotDirectory => "subfolder_not_directory",
            Problem::SubfolderCreate => "subfolder_create_failed",
            Problem::Unreadable => "unreadable",
            Problem::TooManyStuck => "too_many_stuck",
        }
    }
}

/// Why a file went to `failed/`: its name there is `<stem>.<cause>.torrent`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cause {
    Malformed,
    Refused,
    Held,
    Failed,
    TooLarge,
    /// A link or reparse point in place of a file.
    Link,
    /// A Unix hard link: the same file is also somewhere else. Windows
    /// has no link count on stable Rust, so it's never built there.
    #[cfg_attr(not(unix), allow(dead_code))]
    Linked,
    Unreadable,
}

impl Cause {
    fn code(self) -> &'static str {
        match self {
            Cause::Malformed => "malformed",
            Cause::Refused => "refused",
            Cause::Held => "held",
            Cause::Failed => "failed",
            Cause::TooLarge => "too_large",
            Cause::Link => "link",
            Cause::Linked => "linked",
            Cause::Unreadable => "unreadable",
        }
    }
}

/// Where files go to be judged: the pipeline's uploads, or a stand-in.
pub trait Sink: Send + Sync {
    fn submit(
        &self,
        body: Vec<u8>,
    ) -> impl std::future::Future<Output = Result<Outcome, Closed>> + Send;
}

impl Sink for Uploads {
    async fn submit(&self, body: Vec<u8>) -> Result<Outcome, Closed> {
        Uploads::submit(self, body).await
    }
}

/// What the store holds, as the watch asks it. Called on the blocking
/// pool.
pub trait Holds: Send + Sync + std::fmt::Debug {
    /// Per hash, whether a hold covers it; `None` when the store can't be
    /// read now.
    fn held(&self, hashes: &[[u8; 20]]) -> Option<Vec<bool>>;
    /// Whether the store may have removed something since the last call.
    fn changed(&self) -> bool;
}

/// [`Holds`] read from the store through a read-only connection of the
/// watch's own, opened on first use.
pub struct StoreHolds {
    db: PathBuf,
    config: lodestar_store::StoreConfig,
    store: std::sync::Mutex<Option<(lodestar_store::Store, i64)>>,
}

impl std::fmt::Debug for StoreHolds {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("StoreHolds")
    }
}

impl StoreHolds {
    pub fn new(db: PathBuf, config: lodestar_store::StoreConfig) -> StoreHolds {
        StoreHolds {
            db,
            config,
            store: std::sync::Mutex::new(None),
        }
    }

    fn with<T>(&self, f: impl FnOnce(&lodestar_store::Store, &mut i64) -> Option<T>) -> Option<T> {
        let mut guard = self.store.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_none() {
            let s = lodestar_store::Store::open_reader(&self.db, self.config.clone()).ok()?;
            *guard = Some((s, 0));
        }
        let (s, seq) = guard.as_mut()?;
        f(s, seq)
    }
}

impl Holds for StoreHolds {
    fn held(&self, hashes: &[[u8; 20]]) -> Option<Vec<bool>> {
        self.with(|s, _| s.held_any(hashes).ok())
    }

    fn changed(&self) -> bool {
        // The log's head, not its rows: the live index prunes the entries
        // it has applied (X-reindex-log-prune), so a removal logged and
        // pruned between two polls leaves no row to find. The head never
        // goes back, so any entry issued since the last call moves it.
        self.with(|s, seq| {
            let head = s.reindex_head().ok()?;
            let moved = head != *seq;
            *seq = head;
            Some(moved)
        })
        // A store that can't be read: checked as if it changed, so
        // nothing waits on the log.
        .unwrap_or(true)
    }
}

/// What one poll did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Polled {
    /// Files deleted because Lodestar doesn't keep their torrent: refused
    /// or held at intake, or copies in `added/` a hold now covers.
    pub removed: u64,
    /// Of those, how many couldn't be deleted yet (tried again later).
    pub remove_errors: u64,
    pub added: u64,
    pub failed: u64,
    /// Of `failed`, files whose judging panicked (`failed/<stem>.failed`):
    /// a fault on Lodestar's side, so counted apart from a bad file.
    pub errors: u64,
    /// Files seen but not put away yet: still changing, held open, past
    /// this poll's [`MAX_SUBMIT`], or read as malformed and held.
    pub waiting: u64,
    /// Of `waiting`, files pending after a malformed read: kept for a
    /// later read rather than failed (not the filter's `held` verdict).
    pub rechecking: u64,
    /// Of `failed`, pending files failed early because [`MAX_HELD`] were
    /// pending and a new one came: the oldest makes room.
    pub pending_full: u64,
    /// Why the watch isn't running now, if it isn't: checked again every
    /// poll, so a mount that comes back or a fixed folder resumes it,
    /// except [`Problem::TooManyStuck`], which holds until the setting
    /// changes or a restart.
    pub problem: Option<Problem>,
    /// The pipeline isn't taking uploads: the rest waits for the next
    /// poll.
    pub closed: bool,
}

/// A file's size and modification time, as two polls compare them.
type Shape = (u64, Option<SystemTime>);

/// A file taken but not moved or deleted yet (a read-only folder, say,
/// or one another program still holds): never read again, and its move
/// retried quietly on every poll.
#[derive(Debug, Clone, Copy)]
struct Stuck {
    /// Its shape when it was taken; `None` for a link.
    shape: Option<Shape>,
    cause: Option<Cause>,
    /// Its torrent's info hash, where it was accepted.
    hash: Option<[u8; 20]>,
}

/// A file read as malformed and not failed yet: read again once it has
/// stayed unchanged for [`MALFORMED_SPAN`], and failed at the latest
/// [`PENDING_FOR`] after `first`.
#[derive(Debug, Clone, Copy)]
struct Held {
    /// Its shape when it was last read as malformed.
    shape: Shape,
    /// When it was first read as malformed with this shape.
    since: Instant,
    /// When it was first read as malformed at all.
    first: Instant,
}

/// What [`Watcher::hold`] decided for a file just read as malformed.
#[derive(Debug, PartialEq, Eq)]
enum Hold {
    /// Fail it now.
    Fail,
    /// Keep it pending.
    Keep,
    /// Keep it pending, and fail the oldest pending file, named, to make
    /// room.
    Evict(OsString, Shape),
}

/// One watch folder's state between polls.
#[derive(Debug)]
pub struct Watcher {
    folder: PathBuf,
    data_dir: PathBuf,
    after: After,
    /// Each candidate's shape on the last poll.
    seen: HashMap<OsString, Shape>,
    /// The last file taken: the next poll starts after it.
    cursor: Option<OsString>,
    /// Files taken but not moved yet, by name.
    stuck: HashMap<OsString, Stuck>,
    /// [`MAX_STUCK`] were: the watch holds.
    halted: bool,
    /// Link entries left where they are (Windows: a junction, a OneDrive
    /// placeholder), by name: never read, counted once, and never
    /// holding the watch. At most [`MAX_STUCK`]; past that, one more is
    /// counted again each poll, nothing worse.
    left: HashSet<OsString>,
    /// Files read as malformed and held for one more read, by name. At
    /// most [`MAX_HELD`]; in memory only, so a restart judges them afresh.
    held: HashMap<OsString, Held>,
    /// What the store holds; `None` keeps no index (tests of intake).
    holds: Option<std::sync::Arc<dyn Holds>>,
    /// The index of the watch's copies in `added/`, read on the first
    /// poll.
    index: Option<index::Index>,
    /// The whole index was checked since the watch started.
    checked: bool,
    /// `failed/` was cleared of files an earlier build kept as refused or
    /// held.
    cleared: bool,
    /// Files in `added/` that couldn't be read and recorded, by name: not
    /// read again. At most [`MAX_STUCK`].
    unread: HashSet<OsString>,
    /// Every file in `added/` was found in the index, or couldn't be read.
    recorded: bool,
    /// Where the walk of `added/` for files to record goes on from.
    record_after: Option<OsString>,
    /// Where the walk of `failed/` goes on from.
    clear_after: Option<OsString>,
    /// Deletes in `failed/` that failed in this walk of it so far.
    clear_errors: u64,
    /// `watch.index_full` was logged, and the index hasn't had room since.
    full_shown: bool,
    /// How far tests have moved [`Watcher::now`] forward.
    #[cfg(test)]
    skew: Duration,
}

impl Watcher {
    /// A watcher for `settings`; `None` when the setting is off. Whether
    /// the folder can be watched is checked on every poll.
    pub fn new(settings: &Watch, data_dir: &Path) -> Option<Watcher> {
        Some(Watcher {
            folder: settings.folder()?,
            data_dir: data_dir.to_path_buf(),
            after: settings.after,
            seen: HashMap::new(),
            cursor: None,
            stuck: HashMap::new(),
            halted: false,
            left: HashSet::new(),
            held: HashMap::new(),
            holds: None,
            index: None,
            checked: false,
            cleared: false,
            unread: HashSet::new(),
            recorded: false,
            record_after: None,
            clear_after: None,
            clear_errors: 0,
            full_shown: false,
            #[cfg(test)]
            skew: Duration::ZERO,
        })
    }

    /// This watcher, asking `holds` what the store holds and keeping the
    /// index of its copies.
    pub fn with_holds(mut self, holds: std::sync::Arc<dyn Holds>) -> Watcher {
        self.holds = Some(holds);
        self
    }

    /// Why the folder can't be watched now, if it can't. (The watch
    /// itself checks on the blocking pool, in [`apply`] and [`Folder::open`].)
    #[cfg(test)]
    pub fn check(&self) -> Option<Problem> {
        folder_problem(&self.folder, &self.data_dir).map(Problem::Folder)
    }

    /// Takes over `before`'s memory when it watched the same folder, so a
    /// change to `after` alone never reads a stuck file again.
    fn inherit(&mut self, before: Watcher) {
        if before.folder == self.folder {
            self.seen = before.seen;
            self.cursor = before.cursor;
            self.stuck = before.stuck;
            self.halted = before.halted;
            self.left = before.left;
            self.held = before.held;
            self.index = before.index;
            self.checked = before.checked;
            self.cleared = before.cleared;
            self.unread = before.unread;
            self.recorded = before.recorded;
            self.record_after = before.record_after;
            self.clear_after = before.clear_after;
            self.clear_errors = before.clear_errors;
            self.full_shown = before.full_shown;
            #[cfg(test)]
            {
                self.skew = before.skew;
            }
        }
    }

    /// One poll: check the folder, scan it, then take each file that's
    /// ready, in name order after the last one taken, up to
    /// [`MAX_SUBMIT`]. Blocking file work runs on the blocking pool.
    pub async fn poll<S: Sink>(&mut self, sink: &S) -> Polled {
        let mut out = Polled::default();
        if self.halted {
            out.problem = Some(Problem::TooManyStuck);
            return out;
        }
        let (path, data) = (self.folder.clone(), self.data_dir.clone());
        let cursor = self.cursor.clone();
        // Checked, listed and looked at in one go on the blocking pool, in
        // the order they'll be taken.
        let opened = blocking(move || {
            Folder::open(&path, &data).and_then(|f| {
                let (names, whole) = f.list().map_err(|_| Problem::Unreadable)?;
                // Every name listed, so one whose entry couldn't be read
                // this time is never forgotten (rv-765 P1).
                let listed = whole.then(|| names.iter().cloned().collect::<HashSet<_>>());
                let entries: Vec<_> = resume_order(names, cursor.as_deref())
                    .into_iter()
                    .filter_map(|n| f.entry(&n).map(|e| (n, e)))
                    .collect();
                Ok((entries, listed, f))
            })
        })
        .await;
        let (entries, listed, folder) = match opened {
            Ok((entries, listed, f)) => (entries, listed, std::sync::Arc::new(f)),
            Err(p) => {
                out.problem = Some(p);
                return out;
            }
        };
        // rv-765 O1: a whole listing shows which remembered names are gone.
        if let Some(listed) = listed {
            self.stuck.retain(|n, _| listed.contains(n));
            self.left.retain(|n| listed.contains(n));
            self.held.retain(|n, _| listed.contains(n));
        }
        self.keep_copies(&folder, &mut out).await;
        let mut seen = HashMap::new();
        let mut submitted = 0;
        // Names an eviction dealt with this poll: what's there now is
        // judged by a later poll, never by this one's stale listing.
        let mut evicted: HashSet<OsString> = HashSet::new();
        let mut entries = entries.into_iter();
        for (name, entry) in entries.by_ref() {
            // A problem putting files away (rv-765 B2), or the set full:
            // nothing more is taken this poll.
            if self.halted || out.problem.is_some() {
                seen.extend(self.seen.remove_entry(&name));
                break;
            }
            if evicted.contains(&name) {
                continue;
            }
            if self.retry_stuck(&folder, &name, &entry, &mut out).await {
                continue;
            }
            match entry {
                Entry::Link if self.left.contains(&name) => continue,
                Entry::Link => {}
                _ => {
                    self.left.remove(&name);
                }
            }
            let shape = match entry {
                Entry::Other => {
                    // A held name that's now a folder or other entry is no
                    // longer pending: it keeps no slot.
                    self.held.remove(&name);
                    continue;
                }
                Entry::Link => {
                    self.finish(&folder, &name, None, Some(Cause::Link), &mut out)
                        .await;
                    continue;
                }
                Entry::File(shape) => shape,
            };
            if shape.0 > MAX_BYTES as u64 {
                // Never read.
                self.finish(&folder, &name, Some(shape), Some(Cause::TooLarge), &mut out)
                    .await;
                continue;
            }
            seen.insert(name.clone(), shape);
            if self
                .held
                .get(&name)
                .is_some_and(|h| self.now().duration_since(h.first) >= PENDING_FOR)
            {
                // Pending too long, however it changed: failed unread.
                self.finish(
                    &folder,
                    &name,
                    Some(shape),
                    Some(Cause::Malformed),
                    &mut out,
                )
                .await;
                continue;
            }
            if self.waits_unread(&name, shape) {
                out.waiting += 1;
                out.rechecking += 1;
                continue;
            }
            if self.seen.get(&name) != Some(&shape) || submitted == MAX_SUBMIT {
                out.waiting += 1;
                if self.held.contains_key(&name) {
                    out.rechecking += 1;
                }
                continue;
            }
            let f = folder.clone();
            let n = name.clone();
            let read = blocking(move || f.read(&n, shape)).await;
            let body = match read {
                Taken::Body(body) => body,
                Taken::Wait => {
                    out.waiting += 1;
                    continue;
                }
                Taken::Refuse(cause) => {
                    self.finish(&folder, &name, Some(shape), Some(cause), &mut out)
                        .await;
                    continue;
                }
            };
            submitted += 1;
            let outcome = match sink.submit(body).await {
                Ok(o) => o,
                Err(Closed) => {
                    out.closed = true;
                    break;
                }
            };
            let hash = match outcome {
                Outcome::Accepted { key, .. } => Some(key.0),
                _ => None,
            };
            let cause = match outcome {
                // A torrent a hold already covers is never kept here.
                Outcome::Accepted { .. } if self.covered(hash).await => Some(Cause::Held),
                Outcome::Accepted { .. } => None,
                Outcome::Malformed => Some(Cause::Malformed),
                Outcome::TooLarge => Some(Cause::TooLarge),
                Outcome::Refused => Some(Cause::Refused),
                Outcome::Held => Some(Cause::Held),
                Outcome::Failed => Some(Cause::Failed),
            };
            self.cursor = Some(name.clone());
            if cause == Some(Cause::Malformed) {
                match self.hold(&name, shape) {
                    Hold::Fail => {}
                    Hold::Keep => {
                        out.waiting += 1;
                        out.rechecking += 1;
                        continue;
                    }
                    Hold::Evict(oldest, its) => {
                        out.waiting += 1;
                        out.rechecking += 1;
                        self.evict(&folder, &oldest, its, &mut out).await;
                        evicted.insert(oldest);
                        continue;
                    }
                }
            }
            self.finish_with(&folder, &name, Some(shape), cause, hash, &mut out)
                .await;
        }
        // What a stop left unvisited keeps its last shape, so it's not
        // made to wait a poll more.
        for (name, _) in entries {
            seen.extend(self.seen.remove_entry(&name));
        }
        self.seen = seen;
        if let Some(mut idx) = self.index.take_if(|i| i.dirty) {
            self.index = Some(
                blocking(move || {
                    let _ = idx.save();
                    idx
                })
                .await,
            );
        }
        if self.halted {
            out.problem = Some(Problem::TooManyStuck);
        }
        out
    }

    /// The time spans are measured on. Tests move it forward with `skew`,
    /// so a 60 s span or 10 min limit passes without waiting for it.
    fn now(&self) -> Instant {
        #[cfg(test)]
        return Instant::now() + self.skew;
        #[cfg(not(test))]
        Instant::now()
    }

    /// Whether a held file is left unread this poll: unchanged since its
    /// malformed read, and [`MALFORMED_SPAN`] not over yet.
    fn waits_unread(&self, name: &OsStr, shape: Shape) -> bool {
        self.held.get(name).is_some_and(|h| {
            h.shape == shape && self.now().duration_since(h.since) < MALFORMED_SPAN
        })
    }

    /// Whether a file just read as malformed is kept pending or failed.
    /// Failed when an earlier read found it malformed with this same
    /// shape [`MALFORMED_SPAN`] or more ago (it isn't changing, so it's
    /// really malformed), or when it has been pending [`PENDING_FOR`]. A
    /// new shape starts a new span, not a new pending time. A new pending
    /// file past [`MAX_HELD`] makes room by failing the oldest.
    fn hold(&mut self, name: &OsStr, shape: Shape) -> Hold {
        let now = self.now();
        let (first, evict) = match self.held.get(name) {
            Some(h) if now.duration_since(h.first) >= PENDING_FOR => return Hold::Fail,
            // Reached only through a race: an unchanged file isn't read
            // while its span runs (`waits_unread`).
            Some(h) if h.shape == shape => {
                return if now.duration_since(h.since) < MALFORMED_SPAN {
                    Hold::Keep
                } else {
                    Hold::Fail
                };
            }
            Some(h) => (h.first, None),
            None if self.held.len() >= MAX_HELD => {
                let oldest = self
                    .held
                    .iter()
                    .min_by_key(|(_, h)| h.first)
                    .map(|(n, h)| (n.clone(), h.shape));
                (now, oldest)
            }
            None => (now, None),
        };
        if let Some((oldest, _)) = &evict {
            self.held.remove(oldest);
        }
        self.held.insert(
            name.to_os_string(),
            Held {
                shape,
                since: now,
                first,
            },
        );
        match evict {
            Some((oldest, its)) => Hold::Evict(oldest, its),
            None => Hold::Keep,
        }
    }

    /// For a file taken before but not moved: retries its move quietly
    /// (no count, no log) and says it's handled. A file that changed since
    /// is a new file: forgotten here, and judged afresh. One still over
    /// the cap stays stuck under its name, however it grows. A problem
    /// with `added/` or `failed/` stops the poll (rv-765 P3).
    async fn retry_stuck(
        &mut self,
        folder: &std::sync::Arc<Folder>,
        name: &OsStr,
        entry: &Entry,
        out: &mut Polled,
    ) -> bool {
        let Some(stuck) = self.stuck.get(name).copied() else {
            return false;
        };
        let same = match (entry, stuck.shape) {
            (Entry::Link, None) => true,
            (Entry::File(now), Some(then)) => {
                *now == then || (stuck.cause == Some(Cause::TooLarge) && now.0 > MAX_BYTES as u64)
            }
            _ => false,
        };
        if !same {
            self.stuck.remove(name);
            return false;
        }
        match self.put_away(folder, name, stuck.cause, stuck.hash).await {
            Ok(()) => {
                self.stuck.remove(name);
            }
            Err(MoveError::Subfolder(p)) => out.problem = Some(p),
            Err(MoveError::Gone) => {
                self.stuck.remove(name);
            }
            Err(_) => {}
        }
        true
    }

    /// Moves a taken file to `added/` (or deletes it, in delete mode, or
    /// when the index is full) or to `failed/` with its cause in its name,
    /// and deletes one refused or held. A file moved to `added/` is
    /// recorded in the index under `hash`.
    async fn put_away(
        &mut self,
        folder: &std::sync::Arc<Folder>,
        name: &OsStr,
        cause: Option<Cause>,
        hash: Option<[u8; 20]>,
    ) -> Result<(), MoveError> {
        let full = self.index.as_ref().is_some_and(index::Index::full);
        if full && cause.is_none() && !self.full_shown {
            let entries = self.index.as_ref().map_or(0, |i| i.entries().len());
            log_event!(WATCH_INDEX_FULL, entries = Count(entries as u64));
            self.full_shown = true;
        } else if !full {
            self.full_shown = false;
        }
        // A copy is given a plain name (see `target_name`); one the index
        // still can't hold can't be recorded, so it isn't kept either.
        let unrecordable = self.index.is_some() && !index::plain_name(&target_name(name, None, 0));
        let delete = matches!(cause, Some(Cause::Refused | Cause::Held))
            || (cause.is_none() && (self.after == After::Delete || full || unrecordable));
        let f = folder.clone();
        let n = name.to_os_string();
        let moved = blocking(move || {
            if delete {
                f.remove(&n).map(|()| None)
            } else {
                f.move_out(&n, cause).map(|target| {
                    cause.is_none().then(|| {
                        let ident = f.ident_in(ADDED, &target);
                        (target, ident)
                    })
                })
            }
        })
        .await?;
        if let (Some((name, Some((ident, _)))), Some(hash), Some(idx)) =
            (moved, hash, self.index.as_mut())
        {
            idx.add(index::Copy { hash, name, ident });
        }
        Ok(())
    }

    /// Notes one batch of the walk of `failed/`: `failed/` is cleared once
    /// a whole pass had no delete fail; otherwise a new pass follows.
    fn cleared_batch(&mut self, errors: u64, next: Option<OsString>, last: bool) {
        self.clear_after = next;
        self.clear_errors += errors;
        if last {
            self.cleared = self.clear_errors == 0;
            self.clear_errors = 0;
        }
    }

    /// Whether a hold covers `hash` now. A store that can't be read
    /// answers no: the copy is recorded, and checked again later.
    async fn covered(&self, hash: Option<[u8; 20]>) -> bool {
        let (Some(h), Some(holds)) = (hash, self.holds.clone()) else {
            return false;
        };
        blocking(move || holds.held(&[h]))
            .await
            .is_some_and(|v| v.first() == Some(&true))
    }

    /// Removes the watch's own copies of torrents a hold covers: reads
    /// the index on the first poll, clears `failed/` of what an earlier
    /// build kept as refused or held, records the files in `added/` the
    /// index doesn't have yet, then checks index entries against the holds
    /// (all of them once the watch starts, then [`CHANGED_SLICE`] after the
    /// store removed something and [`CHECK_SLICE`] otherwise, in turn) and
    /// deletes each covered copy that's still the file recorded. An entry
    /// whose file is gone or isn't the one recorded is dropped. A delete
    /// that fails keeps its entry for a later poll.
    async fn keep_copies(&mut self, folder: &std::sync::Arc<Folder>, out: &mut Polled) {
        let Some(holds) = self.holds.clone() else {
            return;
        };
        let mut idx = match self.index.take() {
            Some(i) => i,
            None => {
                let (data, path) = (self.data_dir.clone(), self.folder.clone());
                blocking(move || index::Index::load(&data, &path)).await
            }
        };
        if !self.cleared {
            let (f, after) = (folder.clone(), self.clear_after.take());
            let (removed, errors, next, last) = blocking(move || f.clear_failed(after)).await;
            out.removed += removed;
            out.remove_errors += errors;
            self.cleared_batch(errors, next, last);
        }
        if !self.recorded && !idx.full() {
            let (f, after) = (folder.clone(), self.record_after.take());
            let mut unread = std::mem::take(&mut self.unread);
            let (back, next, last, back_unread) = blocking(move || {
                let (next, last) = f.record(&mut idx, &mut unread, after);
                (idx, next, last, unread)
            })
            .await;
            idx = back;
            self.unread = back_unread;
            self.record_after = next;
            self.recorded = last;
        }
        let n = idx.entries().len();
        let budget = if !self.checked {
            n
        } else if blocking({
            let h = holds.clone();
            move || h.changed()
        })
        .await
        {
            CHANGED_SLICE
        } else {
            CHECK_SLICE
        };
        let picked: Vec<usize> = (0..budget.min(n)).map(|k| (idx.next + k) % n).collect();
        let copies: Vec<index::Copy> = picked.iter().map(|&i| idx.entries()[i].clone()).collect();
        let f = folder.clone();
        let checked = blocking(move || {
            let hashes: Vec<[u8; 20]> = copies.iter().map(|c| c.hash).collect();
            let mut held = Vec::with_capacity(hashes.len());
            for chunk in hashes.chunks(HOLDS_BATCH) {
                held.extend(holds.held(chunk)?);
            }
            Some(
                copies
                    .into_iter()
                    .zip(held)
                    .map(|(c, held)| {
                        let r = if held {
                            f.remove_copy(ADDED, &c.name, c.ident)
                        } else if f.ident_in(ADDED, &c.name).map(|(i, _)| i) == Some(c.ident) {
                            Removal::Kept
                        } else {
                            Removal::Other
                        };
                        (c.name, r)
                    })
                    .collect::<Vec<_>>(),
            )
        })
        .await;
        if let Some(checked) = checked {
            if n > 0 {
                idx.next = (idx.next + picked.len()) % n;
            }
            self.checked = true;
            let mut dropped: HashSet<OsString> = HashSet::new();
            for (name, r) in checked {
                match r {
                    Removal::Kept => {}
                    Removal::Removed => {
                        out.removed += 1;
                        dropped.insert(name);
                    }
                    Removal::Gone | Removal::Other => {
                        dropped.insert(name);
                    }
                    Removal::Failed => out.remove_errors += 1,
                }
            }
            idx.drop_names(&dropped);
        }
        // A write that fails leaves it changed, to be written next poll.
        self.index = Some(
            blocking(move || {
                let _ = idx.save();
                idx
            })
            .await,
        );
    }

    /// [`Watcher::finish_with`] for a file whose torrent isn't known.
    async fn finish(
        &mut self,
        folder: &std::sync::Arc<Folder>,
        name: &OsStr,
        shape: Option<Shape>,
        cause: Option<Cause>,
        out: &mut Polled,
    ) {
        self.finish_with(folder, name, shape, cause, None, out)
            .await;
    }

    /// Puts a taken file away and counts it. One that can't be moved or
    /// deleted is remembered, never read again, and reported once; when
    /// [`MAX_STUCK`] are, the watch holds.
    async fn finish_with(
        &mut self,
        folder: &std::sync::Arc<Folder>,
        name: &OsStr,
        shape: Option<Shape>,
        cause: Option<Cause>,
        hash: Option<[u8; 20]>,
        out: &mut Polled,
    ) {
        self.held.remove(name);
        match cause {
            None => out.added += 1,
            Some(Cause::Failed) => {
                out.failed += 1;
                out.errors += 1;
            }
            Some(Cause::Refused | Cause::Held) => out.removed += 1,
            Some(_) => out.failed += 1,
        }
        let moved = self.put_away(folder, name, cause, hash).await;
        if moved.is_err() && matches!(cause, Some(Cause::Refused | Cause::Held)) {
            out.remove_errors += 1;
        }
        self.after_move(name, shape, cause, hash, moved, out);
    }

    /// Fails the oldest pending file to make room in a full held set,
    /// counted in `failed` and `pending_full`, if a regular file is still
    /// there by that name. Anything else (gone, a folder, a link) is only
    /// dropped from the set; a later poll judges what's there as usual.
    async fn evict(
        &mut self,
        folder: &std::sync::Arc<Folder>,
        name: &OsStr,
        shape: Shape,
        out: &mut Polled,
    ) {
        let (f, n) = (folder.clone(), name.to_os_string());
        if !matches!(blocking(move || f.entry(&n)).await, Some(Entry::File(_))) {
            return;
        }
        let cause = Some(Cause::Malformed);
        let moved = self.put_away(folder, name, cause, None).await;
        if !matches!(moved, Err(MoveError::Gone)) {
            out.failed += 1;
            out.pending_full += 1;
        }
        self.after_move(name, Some(shape), cause, None, moved, out);
    }

    /// What a move's result leaves to remember: a file that couldn't be
    /// moved is never read again, and reported once; when [`MAX_STUCK`]
    /// are, the watch holds. One that's gone leaves nothing.
    fn after_move(
        &mut self,
        name: &OsStr,
        shape: Option<Shape>,
        cause: Option<Cause>,
        hash: Option<[u8; 20]>,
        moved: Result<(), MoveError>,
        out: &mut Polled,
    ) {
        match moved {
            Ok(()) | Err(MoveError::Gone) => {}
            // Checked again next poll; the file stays where it is, and the
            // poll stops (rv-765 B2).
            Err(MoveError::Subfolder(p)) => {
                self.remember(name, Stuck { shape, cause, hash });
                out.problem = Some(p);
            }
            Err(MoveError::Io) => {
                if self.remember(name, Stuck { shape, cause, hash }) {
                    log_event!(WATCH_STUCK, stuck = Count(self.stuck.len() as u64));
                }
            }
            Err(MoveError::Left) => {
                if self.left.len() < MAX_STUCK {
                    self.left.insert(name.to_os_string());
                }
            }
        }
    }

    /// Adds `name` to the never-read-again set, which never passes
    /// [`MAX_STUCK`]: once full, the watch holds. Whether it was added.
    fn remember(&mut self, name: &OsStr, stuck: Stuck) -> bool {
        if self.stuck.len() >= MAX_STUCK {
            self.halted = true;
            return false;
        }
        self.stuck.insert(name.to_os_string(), stuck);
        if self.stuck.len() >= MAX_STUCK {
            self.halted = true;
        }
        true
    }
}

/// The names after `cursor` first, then the rest: every name gets its
/// turn, in order, however many polls a big folder takes.
fn resume_order(mut names: Vec<OsString>, cursor: Option<&OsStr>) -> Vec<OsString> {
    names.sort();
    let Some(cursor) = cursor else {
        return names;
    };
    let split = names.partition_point(|n| n.as_os_str() <= cursor);
    names.rotate_left(split);
    names
}

/// A `.torrent` name, by ASCII case-insensitive extension.
fn is_torrent_name(name: &OsStr) -> bool {
    let b = name.as_encoded_bytes();
    b.len() > ".torrent".len() && b[b.len() - ".torrent".len()..].eq_ignore_ascii_case(b".torrent")
}

/// `name` in `failed/` with its cause, or as it is in `added/`, numbered
/// on a clash: `<stem>.<cause>.torrent`, then `<stem>.<cause>-1.torrent`.
/// A control character in the stem becomes `_`, so the name is a plain one.
fn target_name(name: &OsStr, cause: Option<Cause>, n: u32) -> OsString {
    let b = name.as_encoded_bytes();
    let stem = &b[..b.len() - ".torrent".len()];
    let mut out: Vec<u8> = stem
        .iter()
        .map(|&c| if c < 0x20 || c == 0x7f { b'_' } else { c })
        .collect();
    if let Some(c) = cause {
        out.push(b'.');
        out.extend_from_slice(c.code().as_bytes());
    }
    if n > 0 {
        out.extend_from_slice(format!("-{n}").as_bytes());
    }
    out.extend_from_slice(&b[b.len() - ".torrent".len()..]);
    os_string(out)
}

/// Bytes from an `OsStr`'s encoding, split only at ASCII and joined with
/// ASCII, back into an `OsString`.
fn os_string(bytes: Vec<u8>) -> OsString {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        OsString::from_vec(bytes)
    }
    #[cfg(not(unix))]
    {
        // Without `unsafe` (the workspace forbids it) there's no checked
        // way back from WTF-8, so a name that isn't valid Unicode gets a
        // replacement character in its new name only; the file it names
        // is still moved by its own name.
        OsString::from(String::from_utf8_lossy(&bytes).into_owned())
    }
}

/// Runs `f` on the blocking pool.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    tokio::task::spawn_blocking(f)
        .await
        .expect("a watch folder task panicked")
}

/// A listed entry, read without following it.
enum Entry {
    File(Shape),
    Link,
    Other,
}

enum Taken {
    Body(Vec<u8>),
    /// Held open by another program, or changed since it was looked at.
    Wait,
    Refuse(Cause),
}

enum MoveError {
    Subfolder(Problem),
    Io,
    /// Nothing is there by that name any more (removed by hand, say):
    /// nothing to move, and nothing to remember.
    Gone,
    /// A link entry that isn't moved (Windows): left where it is.
    #[cfg_attr(not(windows), allow(dead_code))]
    Left,
}

/// What's at `name` in the subfolder `dir`, read without following it: a
/// regular file's size and identity, and whether it's its only link.
#[cfg(unix)]
fn ident_at(dir: &rustix::fd::OwnedFd, name: &OsStr) -> Option<(index::Ident, bool)> {
    use rustix::fs::{AtFlags, FileType};
    let st = rustix::fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW).ok()?;
    (FileType::from_raw_mode(st.st_mode) == FileType::RegularFile).then_some((
        index::Ident {
            size: st.st_size as u64,
            id: st.st_ino as u64,
            time: unix_nanos(st.st_mtime as i64, st.st_mtime_nsec as i64),
        },
        st.st_nlink == 1,
    ))
}

/// A Unix modification time as an index records it, the one encoding for
/// a file read and a file looked at.
#[cfg(unix)]
fn unix_nanos(secs: i64, nsec: i64) -> u64 {
    (secs as u64)
        .wrapping_mul(1_000_000_000)
        .wrapping_add(nsec as u64)
}

/// A modification time in nanoseconds since 1970, as an index records
/// it elsewhere; 0 where there's none.
#[cfg_attr(unix, allow(dead_code))]
fn nanos(t: Option<SystemTime>) -> u64 {
    t.and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos() as u64)
}

/// What became of one of the watch's own copies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Removal {
    /// Still there, and not covered: kept.
    Kept,
    Removed,
    /// Nothing there by that name any more.
    Gone,
    /// Something else there now: left alone.
    Other,
    /// Couldn't be deleted now.
    Failed,
}

/// A name an earlier build gave a refused or held file in `failed/`:
/// `<stem>.refused.torrent` or `<stem>.held.torrent`, numbered or not.
fn kept_by_earlier_build(name: &OsStr) -> bool {
    if !is_torrent_name(name) {
        return false;
    }
    let b = name.as_encoded_bytes();
    let mut stem = &b[..b.len() - ".torrent".len()];
    if let Some(dash) = stem.iter().rposition(|&c| c == b'-') {
        let digits = &stem[dash + 1..];
        if !digits.is_empty() && digits.iter().all(u8::is_ascii_digit) {
            stem = &stem[..dash];
        }
    }
    stem.ends_with(b".refused") || stem.ends_with(b".held")
}

/// Whether `name` is one plain path component: one normal component,
/// with no separator or NUL. On Windows, a plain name the index holds
/// (there no name has a control character anyway).
fn one_name(name: &OsStr) -> bool {
    if cfg!(windows) {
        return index::plain_name(name);
    }
    let b = name.as_encoded_bytes();
    if b.is_empty() || b.contains(&b'/') || b.contains(&0) {
        return false;
    }
    let mut parts = Path::new(name).components();
    matches!(
        (parts.next(), parts.next()),
        (Some(std::path::Component::Normal(n)), None) if n == name
    )
}

/// Points in [`Folder::open_with`] between a check and the next step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    /// The path checked, the folder not yet opened.
    Checked,
    /// The folder opened (held, on Windows), not yet checked again.
    #[cfg_attr(not(windows), allow(dead_code))]
    Opened,
}

/// The folder for one poll, opened without following links, with its
/// `added/` and `failed/` checked.
///
/// Every check describes the folder that was opened, not whatever its
/// path names a moment later (X-watch-open-fstat). On Unix every step
/// after the open goes through `fd`: its type and the data-directory
/// rule are read from the handle, and the listing, each entry and both
/// subfolders through it. Windows has no handle-relative calls without
/// `unsafe`, so the path is checked to still name the held folder (by
/// volume serial and file index) after the open, after the listing,
/// before, during and after each read and before each move or removal.
/// On a mismatch a read waits for a later poll, and anything else stops
/// the poll.
struct Folder {
    #[cfg(not(unix))]
    path: PathBuf,
    #[cfg(unix)]
    fd: rustix::fd::OwnedFd,
    /// The folder, `added\` and `failed\`, held open for the poll without
    /// delete sharing: none can be renamed, deleted or replaced by a
    /// junction until it ends (rv-765 I2). Unix uses `fd` instead.
    #[cfg(windows)]
    held: Vec<std::fs::File>,
}

impl Folder {
    /// The folder as it is now: checked again every poll (its shape and
    /// the data-directory rule, so a folder swapped for a link, or for one
    /// inside the data directory, is never read), then opened without
    /// following it, checked again through what was opened, and its
    /// `added/` and `failed/` checked.
    fn open(path: &Path, data_dir: &Path) -> Result<Folder, Problem> {
        Folder::open_with(path, data_dir, |_| {})
    }

    /// [`Folder::open`], calling `between` at each [`Stage`]: where a test
    /// swaps the folder or a parent to show the later checks catch it.
    fn open_with(
        path: &Path,
        data_dir: &Path,
        mut between: impl FnMut(Stage),
    ) -> Result<Folder, Problem> {
        if let Some(p) = folder_problem(path, data_dir) {
            return Err(Problem::Folder(p));
        }
        between(Stage::Checked);
        #[cfg(unix)]
        let fd = {
            use rustix::fs::{Mode, OFlags};
            rustix::fs::open(
                path,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .map_err(|e| match e {
                rustix::io::Errno::LOOP => Problem::Folder(FolderProblem::Link),
                rustix::io::Errno::NOENT => Problem::Folder(FolderProblem::Missing),
                rustix::io::Errno::NOTDIR => Problem::Folder(FolderProblem::NotDirectory),
                _ => Problem::Unreadable,
            })?
        };
        // The path checks above may have seen another folder, should a
        // parent have been swapped between them and the open: the same
        // checks again, through the handle.
        #[cfg(unix)]
        if let Some(p) = handle_problem(&fd, data_dir).map_err(|_| Problem::Unreadable)? {
            return Err(Problem::Folder(p));
        }
        #[cfg(windows)]
        let held = hold(
            path,
            Problem::Folder(FolderProblem::Link),
            Problem::Folder(FolderProblem::NotDirectory),
            Problem::Unreadable,
        )?;
        between(Stage::Opened);
        #[cfg_attr(not(windows), allow(unused_mut))]
        let mut f = Folder {
            #[cfg(not(unix))]
            path: path.to_path_buf(),
            #[cfg(unix)]
            fd,
            #[cfg(windows)]
            held: vec![held],
        };
        // The held folder can't be renamed or deleted now, so the path
        // checks again describe it, as long as the path still names it.
        #[cfg(windows)]
        {
            if let Some(p) = folder_problem(path, data_dir) {
                return Err(Problem::Folder(p));
            }
            if !f.still_here() {
                return Err(Problem::Unreadable);
            }
        }
        for sub in [ADDED, FAILED] {
            f.subfolder(sub)?;
            #[cfg(windows)]
            f.held.push(hold(
                &path.join(sub),
                Problem::SubfolderLink,
                Problem::SubfolderNotDirectory,
                Problem::SubfolderCreate,
            )?);
        }
        #[cfg(windows)]
        if !f.still_here() {
            return Err(Problem::Unreadable);
        }
        Ok(f)
    }

    /// Whether the path still names the folder held open, by volume
    /// serial and file index: a parent junction pointed elsewhere since
    /// the open would make every path-based step act on another folder.
    #[cfg(windows)]
    fn still_here(&self) -> bool {
        let Some(Ok(held)) = self.held.first().map(std::fs::File::try_clone) else {
            return false;
        };
        match (
            same_file::Handle::from_path(&self.path),
            same_file::Handle::from_file(held),
        ) {
            (Ok(now), Ok(held)) => now == held,
            _ => false,
        }
    }

    /// Checks `name` inside the folder is a real directory, creating it
    /// when it's missing. A link there stops the watch.
    #[cfg(unix)]
    fn subfolder(&self, name: &str) -> Result<(), Problem> {
        use rustix::fs::{AtFlags, FileType, statat};
        let check = |st: rustix::fs::Stat| match FileType::from_raw_mode(st.st_mode) {
            FileType::Symlink => Err(Problem::SubfolderLink),
            FileType::Directory => Ok(()),
            _ => Err(Problem::SubfolderNotDirectory),
        };
        match statat(&self.fd, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(st) => check(st),
            Err(rustix::io::Errno::NOENT) => {
                match rustix::fs::mkdirat(&self.fd, name, rustix::fs::Mode::from(0o777)) {
                    Ok(()) | Err(rustix::io::Errno::EXIST) => {}
                    Err(_) => return Err(Problem::SubfolderCreate),
                }
                check(
                    statat(&self.fd, name, AtFlags::SYMLINK_NOFOLLOW)
                        .map_err(|_| Problem::SubfolderCreate)?,
                )
            }
            Err(_) => Err(Problem::SubfolderCreate),
        }
    }

    /// Checks `name` inside the folder is a real directory, creating it
    /// when it's missing. A link there stops the watch.
    #[cfg(not(unix))]
    fn subfolder(&self, name: &str) -> Result<(), Problem> {
        let path = self.path.join(name);
        let check = |meta: &std::fs::Metadata| {
            if is_link(meta) {
                Err(Problem::SubfolderLink)
            } else if !meta.is_dir() {
                Err(Problem::SubfolderNotDirectory)
            } else {
                Ok(())
            }
        };
        match std::fs::symlink_metadata(&path) {
            Ok(meta) => check(&meta),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                match std::fs::create_dir(&path) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(_) => return Err(Problem::SubfolderCreate),
                }
                let meta =
                    std::fs::symlink_metadata(&path).map_err(|_| Problem::SubfolderCreate)?;
                check(&meta)
            }
            Err(_) => Err(Problem::SubfolderCreate),
        }
    }

    /// The `.torrent` names directly in the folder: at most [`MAX_SCAN`]
    /// of them, among at most [`MAX_LIST`] entries read. Only `.torrent`
    /// names count against the first, so other files and folders that stay
    /// there can't hide a new torrent. With whether the listing is whole:
    /// read to its end, with no entry it couldn't read.
    fn list(&self) -> std::io::Result<(Vec<OsString>, bool)> {
        let mut names = Vec::new();
        let mut whole = true;
        // Through the handle on Unix; `.` and `..` skipped, as `read_dir`
        // does, before anything is counted.
        #[cfg(unix)]
        let entries = rustix::fs::Dir::read_from(&self.fd)?
            .map(|e| {
                use std::os::unix::ffi::OsStrExt;
                e.map(|e| OsStr::from_bytes(e.file_name().to_bytes()).to_os_string())
            })
            .filter(|e| !e.as_ref().is_ok_and(|n| n == "." || n == ".."));
        #[cfg(windows)]
        let entries = std::fs::read_dir(&self.path)?.map(|e| e.map(|e| e.file_name()));
        for (read, entry) in entries.enumerate() {
            if read == MAX_LIST || names.len() == MAX_SCAN {
                whole = false;
                break;
            }
            let Ok(name) = entry else {
                whole = false;
                continue;
            };
            if is_torrent_name(&name) {
                names.push(name);
            }
        }
        #[cfg(windows)]
        if !self.still_here() {
            return Err(std::io::ErrorKind::NotFound.into());
        }
        Ok((names, whole))
    }

    /// What `name` is, read without following it.
    #[cfg(unix)]
    fn entry(&self, name: &OsStr) -> Option<Entry> {
        use rustix::fs::{AtFlags, FileType};
        let st = rustix::fs::statat(&self.fd, name, AtFlags::SYMLINK_NOFOLLOW).ok()?;
        Some(match FileType::from_raw_mode(st.st_mode) {
            FileType::Symlink => Entry::Link,
            FileType::RegularFile => Entry::File(shape(&st)),
            _ => Entry::Other,
        })
    }

    /// What `name` is, read without following it.
    #[cfg(not(unix))]
    fn entry(&self, name: &OsStr) -> Option<Entry> {
        let meta = std::fs::symlink_metadata(self.path.join(name)).ok()?;
        Some(if is_link(&meta) {
            Entry::Link
        } else if meta.is_file() {
            Entry::File((meta.len(), meta.modified().ok()))
        } else {
            Entry::Other
        })
    }

    /// Opens `name` without following it and reads it, checked through
    /// the handle: a regular file, the shape it was listed with, one link
    /// to it (Unix), and within the cap, read through a limit.
    fn read(&self, name: &OsStr, shape: Shape) -> Taken {
        // By path on Windows: only through the held folder.
        #[cfg(windows)]
        if !self.still_here() {
            return Taken::Wait;
        }
        let file = match self.open_file(name) {
            Ok(f) => f,
            Err(e) => {
                return match open_error(&e) {
                    // Swapped for a folder or the like since it was listed
                    // (on Windows a folder won't open as a file): never
                    // moved, judged afresh by a later poll. This closes a
                    // gap from UP-1 (runner, #837).
                    Taken::Refuse(Cause::Unreadable)
                        if !matches!(self.entry(name), Some(Entry::File(_))) =>
                    {
                        Taken::Wait
                    }
                    t => t,
                };
            }
        };
        let Ok(meta) = file.metadata() else {
            return Taken::Refuse(Cause::Unreadable);
        };
        // Opened by its path on Windows: judged only as a file of the held
        // folder, else afresh by a later poll.
        #[cfg(windows)]
        if !self.still_here() {
            return Taken::Wait;
        }
        #[cfg(windows)]
        if is_link(&meta) {
            return Taken::Refuse(Cause::Link);
        }
        if !meta.is_file() {
            return Taken::Wait;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if meta.nlink() > 1 {
                return Taken::Refuse(Cause::Linked);
            }
        }
        if meta.len() > MAX_BYTES as u64 {
            return Taken::Refuse(Cause::TooLarge);
        }
        if (meta.len(), meta.modified().ok()) != shape {
            return Taken::Wait;
        }
        let mut body = Vec::with_capacity(meta.len() as usize);
        match file.take(MAX_BYTES as u64 + 1).read_to_end(&mut body) {
            Ok(_) if body.len() > MAX_BYTES => Taken::Refuse(Cause::TooLarge),
            // And still so once it's read.
            #[cfg(windows)]
            Ok(_) if !self.still_here() => Taken::Wait,
            Ok(_) => Taken::Body(body),
            Err(e) if busy(&e) => Taken::Wait,
            Err(_) => Taken::Refuse(Cause::Unreadable),
        }
    }

    #[cfg(unix)]
    fn open_file(&self, name: &OsStr) -> std::io::Result<std::fs::File> {
        use rustix::fs::{Mode, OFlags};
        let fd = rustix::fs::openat(
            &self.fd,
            name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        Ok(std::fs::File::from(fd))
    }

    #[cfg(windows)]
    fn open_file(&self, name: &OsStr) -> std::io::Result<std::fs::File> {
        use std::os::windows::fs::OpenOptionsExt;
        // The link itself, not its target; refused by its attribute.
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(self.path.join(name))
    }

    /// Moves `name` into `added/` (no cause) or `failed/`, never over a
    /// file already there.
    fn move_out(&self, name: &OsStr, cause: Option<Cause>) -> Result<OsString, MoveError> {
        let sub = if cause.is_some() { FAILED } else { ADDED };
        // By path on Windows: never in a folder other than the held one.
        // The file stays, and the poll stops.
        #[cfg(windows)]
        if !self.still_here() {
            return Err(MoveError::Subfolder(Problem::Unreadable));
        }
        self.subfolder(sub).map_err(MoveError::Subfolder)?;
        // A link entry stays where it is on Windows (see
        // `rename_no_replace`), told by its own entry and nothing else, so
        // no other refusal (a share without hard links) leaves a file
        // that would be read again (rv-765 P2).
        #[cfg(windows)]
        if std::fs::symlink_metadata(self.path.join(name)).is_ok_and(|m| is_link(&m)) {
            return Err(MoveError::Left);
        }
        for n in 0..MAX_SUFFIX {
            let target = target_name(name, cause, n);
            match self.rename_no_replace(name, sub, &target) {
                Ok(()) => return Ok(target),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                // Gone only if the file itself is: a missing `added/` or
                // `failed/` leaves it stuck, never read again.
                Err(e) if e.kind() == std::io::ErrorKind::NotFound && self.absent(name) => {
                    return Err(MoveError::Gone);
                }
                Err(_) => return Err(MoveError::Io),
            }
        }
        Err(MoveError::Io)
    }

    #[cfg(unix)]
    fn rename_no_replace(&self, name: &OsStr, sub: &str, target: &OsStr) -> std::io::Result<()> {
        use rustix::fs::{AtFlags, Mode, OFlags};
        let dir = rustix::fs::openat(
            &self.fd,
            sub,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        #[cfg(any(target_os = "linux", target_os = "android", target_os = "macos"))]
        {
            match rustix::fs::renameat_with(
                &self.fd,
                name,
                &dir,
                target,
                rustix::fs::RenameFlags::NOREPLACE,
            ) {
                Ok(()) => return Ok(()),
                Err(e) if e == rustix::io::Errno::EXIST => {
                    return Err(std::io::ErrorKind::AlreadyExists.into());
                }
                // A filesystem without the flag (some network mounts):
                // checked, then renamed.
                Err(e)
                    if e == rustix::io::Errno::INVAL
                        || e == rustix::io::Errno::NOSYS
                        || e == rustix::io::Errno::NOTSUP => {}
                Err(e) => return Err(e.into()),
            }
        }
        if rustix::fs::statat(&dir, target, AtFlags::SYMLINK_NOFOLLOW).is_ok() {
            return Err(std::io::ErrorKind::AlreadyExists.into());
        }
        rustix::fs::renameat(&self.fd, name, &dir, target)?;
        Ok(())
    }

    /// A hard link at the target, which fails if anything is there, then
    /// the original removed: never over a file (`std::fs::rename` would
    /// replace one, so it's never used). Where hard links aren't there
    /// (FAT, exFAT, some shares) the move fails, and the file joins the
    /// never-read-again set (runner, 2026-11-12). A link entry isn't
    /// moved at all: a hard link to a link isn't defined the same way
    /// everywhere, so it stays where it is, never read. Should Lodestar
    /// stop between the link and the removal, both names are left and the
    /// next poll may submit the file again: harmless, the store keeps one
    /// torrent per info hash.
    ///
    /// A file that couldn't be removed (held open without delete sharing,
    /// read-only) is found before the link is made, and a removal that
    /// still fails takes the new link back, so a retried move never
    /// leaves names behind in `added\` or `failed\` (rv-765 I1).
    #[cfg(windows)]
    fn rename_no_replace(&self, name: &OsStr, sub: &str, target: &OsStr) -> std::io::Result<()> {
        use std::os::windows::fs::OpenOptionsExt;
        const DELETE: u32 = 0x0001_0000;
        const FILE_SHARE_ALL: u32 = 0x1 | 0x2 | 0x4;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        let from = self.path.join(name);
        if std::fs::symlink_metadata(&from).is_ok_and(|m| is_link(&m)) {
            return Err(std::io::ErrorKind::Unsupported.into());
        }
        // Whether it could be removed now, before any link is made.
        drop(
            std::fs::OpenOptions::new()
                .access_mode(DELETE)
                .share_mode(FILE_SHARE_ALL)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                .open(&from)?,
        );
        let to = self.path.join(sub).join(target);
        std::fs::hard_link(&from, &to)?;
        std::fs::remove_file(&from).inspect_err(|_| {
            let _ = std::fs::remove_file(&to);
        })
    }

    fn remove(&self, name: &OsStr) -> Result<(), MoveError> {
        #[cfg(unix)]
        let done = rustix::fs::unlinkat(&self.fd, name, rustix::fs::AtFlags::empty())
            .map_err(std::io::Error::from);
        #[cfg(windows)]
        if !self.still_here() {
            return Err(MoveError::Subfolder(Problem::Unreadable));
        }
        #[cfg(windows)]
        let done = std::fs::remove_file(self.path.join(name));
        done.map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound if self.absent(name) => MoveError::Gone,
            _ => MoveError::Io,
        })
    }

    /// `sub` (`added/` or `failed/`), opened without following it.
    #[cfg(unix)]
    fn sub_fd(&self, sub: &str) -> Option<rustix::fd::OwnedFd> {
        use rustix::fs::{Mode, OFlags};
        rustix::fs::openat(
            &self.fd,
            sub,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .ok()
    }

    /// What's at `name` in `sub`, read without following it: a regular
    /// file's size and identity, and whether it's its only link (always on
    /// Windows, which has no link count on stable Rust).
    #[cfg(unix)]
    fn ident_in(&self, sub: &str, name: &OsStr) -> Option<(index::Ident, bool)> {
        ident_at(&self.sub_fd(sub)?, name)
    }

    #[cfg(not(unix))]
    fn ident_in(&self, sub: &str, name: &OsStr) -> Option<(index::Ident, bool)> {
        #[cfg(windows)]
        if !self.still_here() {
            return None;
        }
        let meta = std::fs::symlink_metadata(self.path.join(sub).join(name)).ok()?;
        if is_link(&meta) || !meta.is_file() {
            return None;
        }
        Some((
            index::Ident {
                size: meta.len(),
                id: 0,
                time: nanos(meta.modified().ok()),
            },
            true,
        ))
    }

    /// Deletes `name` from `sub` if it's still the file recorded: a
    /// regular file, its only link, of the size and identity recorded
    /// (on Windows only its size and time: there's no inode). Anything else
    /// there is left alone, and so is a name that isn't one the folder's
    /// files may have: in `added/` a name the index holds, in `failed/` one
    /// path component (see [`one_name`]).
    fn remove_copy(&self, sub: &str, name: &OsStr, ident: index::Ident) -> Removal {
        let named = if sub == FAILED {
            one_name(name)
        } else {
            index::plain_name(name)
        };
        if !named {
            return Removal::Other;
        }
        // One handle on `sub` for the check and the delete.
        #[cfg(unix)]
        let Some(dir) = self.sub_fd(sub) else {
            return Removal::Failed;
        };
        #[cfg(unix)]
        let now = ident_at(&dir, name);
        #[cfg(not(unix))]
        let now = self.ident_in(sub, name);
        match now {
            Some((now, true)) if now == ident => {}
            Some(_) => return Removal::Other,
            None if self.absent_in(sub, name) => return Removal::Gone,
            None => return Removal::Other,
        }
        #[cfg(unix)]
        let done = rustix::fs::unlinkat(&dir, name, rustix::fs::AtFlags::empty())
            .map_err(std::io::Error::from);
        // `added\` and `failed\` are held open for the poll without
        // delete sharing, so neither can be swapped for a junction; checked
        // again right before the delete all the same.
        #[cfg(not(unix))]
        let done = match std::fs::symlink_metadata(self.path.join(sub)) {
            Ok(m) if !is_link(&m) && m.is_dir() && self.still_here() => {
                std::fs::remove_file(self.path.join(sub).join(name))
            }
            _ => return Removal::Failed,
        };
        match done {
            Ok(()) => Removal::Removed,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Removal::Gone,
            Err(_) => Removal::Failed,
        }
    }

    /// Whether nothing is in `sub` by `name`, read without following it.
    fn absent_in(&self, sub: &str, name: &OsStr) -> bool {
        #[cfg(unix)]
        let found = match self.sub_fd(sub) {
            Some(dir) => rustix::fs::statat(&dir, name, rustix::fs::AtFlags::SYMLINK_NOFOLLOW)
                .map(drop)
                .map_err(std::io::Error::from),
            None => return false,
        };
        #[cfg(not(unix))]
        let found = std::fs::symlink_metadata(self.path.join(sub).join(name)).map(drop);
        found.is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
    }

    /// The next `.torrent` names in `sub` after `after`, in name order, at
    /// most [`MAX_SCAN`] of them, among the first [`MAX_LIST`] entries
    /// read, with whether they're the last ones: every entry read was read
    /// whole and no name after them was left out. Walked a batch at a time,
    /// so the names among those entries are gone through whole; entries
    /// past the first [`MAX_LIST`] are not reached.
    fn list_after(&self, sub: &str, after: Option<&OsStr>) -> Option<(Vec<OsString>, bool)> {
        let mut keep: std::collections::BinaryHeap<OsString> = std::collections::BinaryHeap::new();
        let mut whole = true;
        let mut cut = false;
        #[cfg(unix)]
        let dir = self.sub_fd(sub)?;
        #[cfg(unix)]
        let entries = rustix::fs::Dir::read_from(&dir)
            .ok()?
            .map(|e| {
                use std::os::unix::ffi::OsStrExt;
                e.map(|e| OsStr::from_bytes(e.file_name().to_bytes()).to_os_string())
            })
            .filter(|e| !e.as_ref().is_ok_and(|n| n == "." || n == ".."));
        #[cfg(not(unix))]
        let entries = std::fs::read_dir(self.path.join(sub))
            .ok()?
            .map(|e| e.map(|e| e.file_name()));
        for (read, entry) in entries.enumerate() {
            if read == MAX_LIST {
                break;
            }
            let Ok(name) = entry else {
                whole = false;
                continue;
            };
            if !is_torrent_name(&name) || after.is_some_and(|a| name.as_os_str() <= a) {
                continue;
            }
            keep.push(name);
            if keep.len() > MAX_SCAN {
                keep.pop();
                cut = true;
            }
        }
        #[cfg(windows)]
        if !self.still_here() {
            return None;
        }
        Some((keep.into_sorted_vec(), whole && !cut))
    }

    /// Reads `name` in `sub` as a file is read at intake: opened without
    /// following it, a regular file with one link (Unix), within the cap.
    /// With its size and identity.
    fn read_in(&self, sub: &str, name: &OsStr) -> Option<(Vec<u8>, index::Ident)> {
        #[cfg(unix)]
        let file = {
            use rustix::fs::{Mode, OFlags};
            let dir = self.sub_fd(sub)?;
            std::fs::File::from(
                rustix::fs::openat(
                    &dir,
                    name,
                    OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
                    Mode::empty(),
                )
                .ok()?,
            )
        };
        #[cfg(windows)]
        let file = {
            use std::os::windows::fs::OpenOptionsExt;
            const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
            if !self.still_here() {
                return None;
            }
            std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                .open(self.path.join(sub).join(name))
                .ok()?
        };
        let meta = file.metadata().ok()?;
        #[cfg(windows)]
        if is_link(&meta) {
            return None;
        }
        if !meta.is_file() || meta.len() > MAX_BYTES as u64 {
            return None;
        }
        #[cfg(unix)]
        let ident = {
            use std::os::unix::fs::MetadataExt;
            if meta.nlink() != 1 {
                return None;
            }
            index::Ident {
                size: meta.len(),
                id: meta.ino(),
                time: unix_nanos(meta.mtime(), meta.mtime_nsec()),
            }
        };
        #[cfg(not(unix))]
        let ident = index::Ident {
            size: meta.len(),
            id: 0,
            time: nanos(meta.modified().ok()),
        };
        let mut body = Vec::with_capacity(meta.len() as usize);
        file.take(MAX_BYTES as u64 + 1)
            .read_to_end(&mut body)
            .ok()?;
        (body.len() <= MAX_BYTES).then_some((body, ident))
    }

    /// Deletes from `failed/`, in turn after `after`, the files an earlier
    /// build kept there as refused or held (by the cause in their name),
    /// each a regular file with one link. How many went, how many
    /// couldn't, where the next pass starts, and whether this one reached
    /// the end.
    fn clear_failed(&self, after: Option<OsString>) -> (u64, u64, Option<OsString>, bool) {
        let Some((names, last)) = self.list_after(FAILED, after.as_deref()) else {
            return (0, 0, after, false);
        };
        let (mut removed, mut errors) = (0, 0);
        for name in names.iter().filter(|n| kept_by_earlier_build(n)) {
            let Some((ident, true)) = self.ident_in(FAILED, name) else {
                continue;
            };
            match self.remove_copy(FAILED, name, ident) {
                Removal::Removed => removed += 1,
                Removal::Failed => errors += 1,
                _ => {}
            }
        }
        let next = if last { None } else { names.last().cloned() };
        (removed, errors, next, last)
    }

    /// Reads and records, in turn after `after`, up to [`RECORD_PER_POLL`]
    /// files in `added/` the index doesn't have, as intake reads a file.
    /// One that can't be read joins `unread` (at most [`MAX_STUCK`]) and
    /// isn't read again. Where the next pass starts, and whether this one
    /// reached the end.
    fn record(
        &self,
        idx: &mut index::Index,
        unread: &mut HashSet<OsString>,
        after: Option<OsString>,
    ) -> (Option<OsString>, bool) {
        let Some((names, last)) = self.list_after(ADDED, after.as_deref()) else {
            return (after, false);
        };
        let mut read = 0;
        let mut at = after;
        for name in names {
            if idx.has(&name) || unread.contains(&name) {
                at = Some(name);
                continue;
            }
            if read == RECORD_PER_POLL || idx.full() {
                return (at, false);
            }
            read += 1;
            let copy = self.read_in(ADDED, &name).and_then(|(body, ident)| {
                let local = lodestar_pipeline::local_torrent::read(&body).ok()?;
                Some((local.key.0, ident))
            });
            let recorded = copy.is_some_and(|(hash, ident)| {
                idx.add(index::Copy {
                    hash,
                    name: name.clone(),
                    ident,
                })
            });
            match recorded {
                true => {}
                false if unread.len() < MAX_STUCK => {
                    unread.insert(name.clone());
                }
                false => {}
            }
            at = Some(name);
        }
        if last { (None, true) } else { (at, false) }
    }

    /// Whether nothing is in the folder by `name`, read without following
    /// it (through the folder's handle on Unix).
    fn absent(&self, name: &OsStr) -> bool {
        #[cfg(unix)]
        let found = rustix::fs::statat(&self.fd, name, rustix::fs::AtFlags::SYMLINK_NOFOLLOW)
            .map(drop)
            .map_err(std::io::Error::from);
        #[cfg(windows)]
        let found = std::fs::symlink_metadata(self.path.join(name)).map(drop);
        found.is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
    }
}

/// `..` from a handle as far as it goes, at most this many times.
#[cfg(unix)]
const MAX_DEPTH: usize = 1024;

/// The folder `dir` is and every folder above it, found by `..` from the
/// handle, never by a path: where the folder really is now, whatever its
/// path names. `..` needs only search permission, which reaching the
/// folder took.
#[cfg(unix)]
fn ancestry(dir: impl rustix::fd::AsFd) -> rustix::io::Result<Vec<rustix::fs::Stat>> {
    let mut chain = vec![rustix::fs::fstat(&dir)?];
    let mut up = String::new();
    for _ in 0..MAX_DEPTH {
        up.push_str("../");
        let st = rustix::fs::statat(&dir, up.as_str(), rustix::fs::AtFlags::empty())?;
        // `..` of the root is the root.
        if chain.last().is_some_and(|last| same(last, &st)) {
            return Ok(chain);
        }
        chain.push(st);
    }
    Err(rustix::io::Errno::NAMETOOLONG)
}

/// The same file: device and inode.
#[cfg(unix)]
fn same(a: &rustix::fs::Stat, b: &rustix::fs::Stat) -> bool {
    a.st_dev == b.st_dev && a.st_ino == b.st_ino
}

/// [`folder_problem`]'s type and data-directory rule, through the opened
/// folder's handle (X-watch-open-fstat). A data directory that can't be
/// opened leaves the path check alone to decide, as it does today.
#[cfg(unix)]
fn handle_problem(
    folder: &rustix::fd::OwnedFd,
    data_dir: &Path,
) -> rustix::io::Result<Option<FolderProblem>> {
    use rustix::fs::{FileType, Mode, OFlags};
    let here = ancestry(folder)?;
    // `O_DIRECTORY` already made sure; kept so the rule reads whole.
    if !FileType::from_raw_mode(here[0].st_mode).is_dir() {
        return Ok(Some(FolderProblem::NotDirectory));
    }
    let Ok(data) = rustix::fs::open(
        data_dir,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    ) else {
        return Ok(None);
    };
    let data = ancestry(&data)?;
    Ok(if here.iter().any(|d| same(d, &data[0])) {
        Some(FolderProblem::InsideDataDir)
    } else if data.iter().any(|d| same(d, &here[0])) {
        Some(FolderProblem::HoldsDataDir)
    } else {
        None
    })
}

/// A file's size and modification time from `stat`, as
/// [`std::fs::Metadata`] gives them, so a listing compares with the open
/// file's own metadata in [`Folder::read`].
#[cfg(unix)]
// The fields' types differ by target.
#[allow(clippy::unnecessary_cast)]
fn shape(st: &rustix::fs::Stat) -> Shape {
    let (secs, nanos) = (st.st_mtime as i64, st.st_mtime_nsec as u32);
    let modified = if secs >= 0 {
        SystemTime::UNIX_EPOCH.checked_add(Duration::new(secs as u64, nanos))
    } else {
        SystemTime::UNIX_EPOCH
            .checked_sub(Duration::from_secs(secs.unsigned_abs()))
            .and_then(|t| t.checked_add(Duration::from_nanos(u64::from(nanos))))
    };
    (st.st_size as u64, modified)
}

/// Opens the directory at `path` itself, never what a junction there
/// points to, without delete sharing, and checks through the handle that
/// it's a directory and not a reparse point: `link`, `not_dir`, or
/// `failed` when it can't be opened.
#[cfg(windows)]
fn hold(
    path: &Path,
    link: Problem,
    not_dir: Problem,
    failed: Problem,
) -> Result<std::fs::File, Problem> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    // FILE_SHARE_READ | FILE_SHARE_WRITE, never FILE_SHARE_DELETE.
    const SHARE: u32 = 0x1 | 0x2;
    let dir = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(SHARE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(|_| failed)?;
    let meta = dir.metadata().map_err(|_| failed)?;
    if is_link(&meta) {
        Err(link)
    } else if !meta.is_dir() {
        Err(not_dir)
    } else {
        Ok(dir)
    }
}

/// What a failed open means for the file.
fn open_error(e: &std::io::Error) -> Taken {
    if busy(e) || e.kind() == std::io::ErrorKind::NotFound {
        return Taken::Wait;
    }
    #[cfg(unix)]
    if e.raw_os_error() == Some(rustix::io::Errno::LOOP.raw_os_error()) {
        // Swapped for a link since it was listed.
        return Taken::Refuse(Cause::Link);
    }
    Taken::Refuse(Cause::Unreadable)
}

/// Held by another program: try again on a later poll, never a failure.
fn busy(e: &std::io::Error) -> bool {
    if e.kind() == std::io::ErrorKind::WouldBlock {
        return true;
    }
    #[cfg(windows)]
    {
        // ERROR_SHARING_VIOLATION, ERROR_LOCK_VIOLATION.
        if matches!(e.raw_os_error(), Some(32 | 33)) {
            return true;
        }
    }
    #[cfg(unix)]
    {
        let busy = [rustix::io::Errno::BUSY, rustix::io::Errno::TXTBSY];
        if busy
            .iter()
            .any(|b| e.raw_os_error() == Some(b.raw_os_error()))
        {
            return true;
        }
    }
    false
}

/// Follows the `watch` section: applies it at once and whenever it
/// changes, and polls every [`POLL_EVERY`] while it's on. A problem is
/// logged when it starts and the recovery when it ends, never per poll.
/// Ends when the registry goes away.
pub fn follow(
    mut rx: watch::Receiver<Watch>,
    data_dir: PathBuf,
    uploads: Uploads,
    holds: std::sync::Arc<dyn Holds>,
) -> JoinHandle<()> {
    let first = rx.borrow_and_update().clone();
    tokio::spawn(async move {
        let mut shown = None;
        let mut watcher = apply(&first, &data_dir, None, &mut shown)
            .await
            .map(|w| w.with_holds(holds.clone()));
        let mut tick = tokio::time::interval(POLL_EVERY);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                changed = rx.changed() => {
                    if changed.is_err() {
                        return;
                    }
                    let now = rx.borrow_and_update().clone();
                    watcher = apply(&now, &data_dir, watcher.take(), &mut shown)
                        .await
                        .map(|w| w.with_holds(holds.clone()));
                }
                _ = tick.tick() => {
                    let Some(w) = watcher.as_mut() else { continue };
                    let polled = w.poll(&uploads).await;
                    if polled.added + polled.failed > 0 {
                        log_event!(
                            WATCH_TOOK,
                            added = Count(polled.added),
                            failed = Count(polled.failed),
                            errors = Count(polled.errors),
                            pending_full = Count(polled.pending_full)
                        );
                    }
                    if polled.removed + polled.remove_errors > 0 {
                        log_event!(
                            WATCH_REMOVED,
                            removed = Count(polled.removed),
                            errors = Count(polled.remove_errors)
                        );
                    }
                    show(polled.problem, &mut shown);
                }
            }
        }
    })
}

/// Logs a change of problem: `watch.disabled` when one starts or
/// changes, `watch.started` when it clears.
fn show(problem: Option<Problem>, shown: &mut Option<Option<Problem>>) {
    if *shown == Some(problem) {
        return;
    }
    match problem {
        Some(p) => log_event!(WATCH_DISABLED, reason = p.code()),
        None => log_event!(WATCH_STARTED),
    }
    *shown = Some(problem);
}

/// The watcher for `settings`, keeping `before`'s memory of the same
/// folder, with the change logged. The folder is looked at on the
/// blocking pool: a hung network mount never holds a runtime thread
/// (rv-765 O3).
async fn apply(
    settings: &Watch,
    data_dir: &Path,
    before: Option<Watcher>,
    shown: &mut Option<Option<Problem>>,
) -> Option<Watcher> {
    let Some(mut w) = Watcher::new(settings, data_dir) else {
        if before.is_some() {
            log_event!(WATCH_STOPPED);
        }
        *shown = None;
        return None;
    };
    if let Some(b) = before {
        w.inherit(b);
    }
    *shown = None;
    let (folder, data) = (w.folder.clone(), w.data_dir.clone());
    // Checked as a poll checks it, through what's opened, so a folder the
    // handle refuses is never shown as started first (X-watch-open-fstat).
    let problem = blocking(move || Folder::open(&folder, &data).err()).await;
    show(problem, shown);
    Some(w)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Stands in for the pipeline: answers by a marker in the body, and
    /// counts what reached it.
    #[derive(Default)]
    struct Fake {
        calls: AtomicUsize,
        bodies: Mutex<Vec<Vec<u8>>>,
    }

    impl Sink for Fake {
        async fn submit(&self, body: Vec<u8>) -> Result<Outcome, Closed> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let has = |m: &[u8]| body.windows(m.len()).any(|w| w == m);
            let o = if has(b"HELD") {
                Outcome::Held
            } else if has(b"MALF") {
                Outcome::Malformed
            } else if has(b"FLOOR") {
                Outcome::Refused
            } else if has(b"PANIC") {
                Outcome::Failed
            } else if has(b"CLOSED") {
                return Err(Closed);
            } else {
                // `KEY` and a byte: that byte, twenty times, is its hash.
                let k = body
                    .windows(3)
                    .position(|w| w == b"KEY")
                    .and_then(|i| body.get(i + 3).copied())
                    .unwrap_or(1);
                Outcome::Accepted {
                    key: lodestar_metainfo::InfoHash([k; 20]),
                    private: false,
                }
            };
            self.bodies.lock().unwrap().push(body);
            Ok(o)
        }
    }

    fn calls(f: &Fake) -> usize {
        f.calls.load(Ordering::SeqCst)
    }

    /// Stands in for the store's holds: the hashes held, and whether one
    /// was added since the watch last asked.
    #[derive(Debug, Default)]
    struct Holding {
        held: Mutex<HashSet<[u8; 20]>>,
        changed: std::sync::atomic::AtomicBool,
        /// Moves nothing on a new hold: only the bounded check finds it.
        quiet: std::sync::atomic::AtomicBool,
    }

    impl Holding {
        fn hold(&self, k: u8) {
            self.held.lock().unwrap().insert([k; 20]);
            if !self.quiet.load(Ordering::SeqCst) {
                self.changed.store(true, Ordering::SeqCst);
            }
        }
    }

    impl Holds for Holding {
        fn held(&self, hashes: &[[u8; 20]]) -> Option<Vec<bool>> {
            let held = self.held.lock().unwrap();
            Some(hashes.iter().map(|h| held.contains(h)).collect())
        }
        fn changed(&self) -> bool {
            self.changed.swap(false, Ordering::SeqCst)
        }
    }

    /// A file body the fake pipeline accepts under hash `[k; 20]`.
    fn keyed(k: u8) -> Vec<u8> {
        let mut b = b"fine KEY".to_vec();
        b.push(k);
        b
    }

    struct T {
        root: tempfile::TempDir,
        data: tempfile::TempDir,
    }

    impl T {
        fn new() -> T {
            T {
                root: tempfile::tempdir().unwrap(),
                data: tempfile::tempdir().unwrap(),
            }
        }
        fn dir(&self) -> &Path {
            self.root.path()
        }
        fn put(&self, name: &str, body: &[u8]) {
            std::fs::write(self.dir().join(name), body).unwrap();
        }
        fn watcher(&self, after: After) -> Watcher {
            let w = Watch {
                folder: self.dir().to_string_lossy().into_owned(),
                after,
            };
            Watcher::new(&w, self.data.path()).unwrap()
        }
        fn holding(&self, holds: &std::sync::Arc<Holding>) -> Watcher {
            self.watcher(After::Move).with_holds(holds.clone())
        }
        fn names(&self, sub: &str) -> Vec<String> {
            let mut v: Vec<String> = std::fs::read_dir(self.dir().join(sub))
                .map(|r| {
                    r.map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                        .collect()
                })
                .unwrap_or_default();
            v.sort();
            v
        }
        fn top(&self) -> Vec<String> {
            let mut v: Vec<String> = std::fs::read_dir(self.dir())
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .filter(|n| n != ADDED && n != FAILED)
                .collect();
            v.sort();
            v
        }
    }

    /// The names in `dir`, sorted.
    #[cfg_attr(not(unix), allow(dead_code))]
    fn t_names(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    /// Two polls: the first sees each file, the second takes it.
    async fn settle<S: Sink>(w: &mut Watcher, f: &S) -> Polled {
        let first = w.poll(f).await;
        assert_eq!(
            first.added + first.failed,
            0,
            "nothing is read on first sight"
        );
        w.poll(f).await
    }

    #[tokio::test]
    async fn an_accepted_file_goes_to_added() {
        let t = T::new();
        t.put("Sintel.torrent", b"d4:infodee");
        let f = Fake::default();
        let mut w = t.watcher(After::Move);
        let p = settle(&mut w, &f).await;
        assert_eq!((p.added, p.failed), (1, 0));
        assert_eq!(t.names(ADDED), ["Sintel.torrent"]);
        assert!(t.top().is_empty());
        assert_eq!(f.bodies.lock().unwrap()[0], b"d4:infodee");
        // Never read again.
        w.poll(&f).await;
        assert_eq!(calls(&f), 1);
    }

    /// A refused or held file is deleted; every other outcome goes to
    /// `failed/` with its cause.
    #[tokio::test]
    async fn refused_and_held_files_go_and_others_go_to_failed() {
        let t = T::new();
        t.put("a.torrent", b"MALF");
        t.put("b.torrent", b"HELD");
        t.put("c.torrent", b"FLOOR");
        t.put("d.torrent", b"PANIC");
        t.put("e.torrent", b"fine");
        let f = Fake::default();
        let mut w = t.watcher(After::Move);
        let p = settle(&mut w, &f).await;
        assert_eq!(
            (p.added, p.failed, p.errors, p.rechecking, p.removed),
            (1, 1, 1, 1, 2)
        );
        // Malformed is held; unchanged for MALFORMED_SPAN, it's failed.
        assert_eq!(t.top(), ["a.torrent"]);
        age(&mut w);
        let p = w.poll(&f).await;
        assert_eq!((p.added, p.failed, p.rechecking), (0, 1, 0));
        assert_eq!(t.names(FAILED), ["a.malformed.torrent", "d.failed.torrent"]);
        // rv-753 N3: the file after the panicking one was still taken.
        assert_eq!(t.names(ADDED), ["e.torrent"]);
    }

    #[tokio::test]
    async fn an_oversize_file_is_failed_without_being_read() {
        let t = T::new();
        let big = t.dir().join("big.torrent");
        std::fs::File::create(&big)
            .unwrap()
            .set_len(MAX_BYTES as u64 + 1)
            .unwrap();
        // Unreadable too, so a read would show as `unreadable`, not
        // `too_large` (where permissions bind: not for root).
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&big, std::fs::Permissions::from_mode(0o000)).unwrap();
        }
        let f = Fake::default();
        let mut w = t.watcher(After::Move);
        // On first sight: size alone decides.
        let p = w.poll(&f).await;
        assert_eq!(p.failed, 1);
        assert_eq!(t.names(FAILED), ["big.too_large.torrent"]);
        assert_eq!(calls(&f), 0);
    }

    #[tokio::test]
    async fn a_growing_file_waits_until_it_is_still() {
        let t = T::new();
        t.put("grow.torrent", b"d4:info");
        let f = Fake::default();
        let mut w = t.watcher(After::Move);
        assert_eq!(w.poll(&f).await.waiting, 1);
        // It grows between polls: seen again, not read.
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(t.dir().join("grow.torrent"))
            .unwrap();
        std::io::Write::write_all(&mut file, b"de").unwrap();
        drop(file);
        assert_eq!(w.poll(&f).await.waiting, 1);
        assert_eq!(calls(&f), 0);
        // Unchanged since: read.
        assert_eq!(w.poll(&f).await.added, 1);
        assert_eq!(f.bodies.lock().unwrap()[0], b"d4:infode");
    }

    /// Appends to a file in the folder, as a copy that resumes does.
    fn append(t: &T, name: &str, more: &[u8]) {
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(t.dir().join(name))
            .unwrap();
        std::io::Write::write_all(&mut file, more).unwrap();
    }

    /// As if [`MALFORMED_SPAN`] of wall-clock time had passed: the span
    /// stays 60 s, and the tests control the clock it's measured on.
    fn age(w: &mut Watcher) {
        age_by(w, MALFORMED_SPAN);
    }

    /// Moves the watcher's clock forward by `by`. Moving the clock, not
    /// the instants back, can't underflow on a machine just booted.
    fn age_by(w: &mut Watcher, by: Duration) {
        w.skew += by;
    }

    /// X-watch-stall-retry: a really malformed file that doesn't change is
    /// left unread while MALFORMED_SPAN runs, read once more after it,
    /// failed, and never read again.
    #[tokio::test]
    async fn an_unchanged_malformed_file_is_failed_after_the_span() {
        let t = T::new();
        t.put("bad.torrent", b"MALF");
        let f = Fake::default();
        let mut w = t.watcher(After::Move);
        let p = settle(&mut w, &f).await;
        assert_eq!((p.failed, p.rechecking, p.waiting), (0, 1, 1));
        assert_eq!(t.top(), ["bad.torrent"]);
        // Within the span: not read, not failed, however many polls.
        for _ in 0..3 {
            let p = w.poll(&f).await;
            assert_eq!((p.failed, p.rechecking), (0, 1));
        }
        assert_eq!(calls(&f), 1);
        age(&mut w);
        let p = w.poll(&f).await;
        assert_eq!((p.failed, p.rechecking), (1, 0));
        assert_eq!(t.names(FAILED), ["bad.malformed.torrent"]);
        assert!(w.held.is_empty());
        w.poll(&f).await;
        assert_eq!(calls(&f), 2);
    }

    /// X-watch-stall-retry: a change resets the span, so a file that
    /// changed is never failed on the strength of an older read.
    #[tokio::test]
    async fn a_change_starts_the_span_again() {
        let t = T::new();
        t.put("slow.torrent", b"MALF");
        let f = Fake::default();
        let mut w = t.watcher(After::Move);
        settle(&mut w, &f).await;
        let first = w.held[OsStr::new("slow.torrent")].since;
        age(&mut w);
        append(&t, "slow.torrent", b"+");
        // Changed: waits to be still, read, malformed with a new shape,
        // held again with a fresh span rather than failed.
        let p = settle(&mut w, &f).await;
        assert_eq!((p.failed, p.rechecking), (0, 1));
        assert!(w.held[OsStr::new("slow.torrent")].since > first);
        assert_eq!(w.poll(&f).await.failed, 0);
    }

    /// X-watch-stall-retry: a copy that stalls looks complete and reads as
    /// malformed; once it resumes and finishes, it's judged afresh and
    /// taken, never failed.
    #[tokio::test]
    async fn a_stalled_copy_that_resumes_is_taken() {
        let t = T::new();
        t.put("slow.torrent", b"MALF");
        let f = Fake::default();
        let mut w = t.watcher(After::Move);
        assert_eq!(settle(&mut w, &f).await.rechecking, 1);
        // The copy resumes and finishes (a new size): it waits a poll to
        // be still, as any changing file does, and isn't read meanwhile.
        t.put("slow.torrent", b"d4:infodee");
        let p = w.poll(&f).await;
        assert_eq!((p.added, p.failed, p.waiting), (0, 0, 1), "changed: waits");
        assert_eq!(calls(&f), 1);
        // Still since: judged afresh, and taken.
        let p = w.poll(&f).await;
        assert_eq!((p.added, p.failed), (1, 0));
        assert_eq!(t.names(ADDED), ["slow.torrent"]);
        assert!(t.names(FAILED).is_empty() && w.held.is_empty());
    }

    /// X-watch-stall-retry: a slow copy that changes between each
    /// malformed read, more often than any small count would allow, stays
    /// pending and is taken once it's complete.
    #[tokio::test]
    async fn a_file_that_keeps_changing_is_taken_once_complete() {
        let t = T::new();
        t.put("slow.torrent", b"MALF");
        let f = Fake::default();
        let mut w = t.watcher(After::Move);
        for round in 0..8 {
            let p = settle(&mut w, &f).await;
            assert_eq!((p.failed, p.rechecking), (0, 1), "round {round}");
            append(&t, "slow.torrent", b"+");
        }
        t.put("slow.torrent", b"d4:infodee");
        let p = settle(&mut w, &f).await;
        assert_eq!((p.added, p.failed), (1, 0));
        assert_eq!(t.names(ADDED), ["slow.torrent"]);
        assert!(w.held.is_empty());
    }

    /// X-watch-stall-retry: PENDING_FOR after its first malformed read, a
    /// file goes to `failed/` however it changed since, without another
    /// read, so one that keeps changing isn't pending for ever.
    #[tokio::test]
    async fn a_file_pending_past_the_limit_is_failed() {
        let t = T::new();
        t.put("grow.torrent", b"MALF");
        let f = Fake::default();
        let mut w = t.watcher(After::Move);
        settle(&mut w, &f).await;
        // Changed since, and a new span started: the pending time doesn't.
        append(&t, "grow.torrent", b"+");
        settle(&mut w, &f).await;
        assert_eq!(calls(&f), 2);
        age_by(&mut w, PENDING_FOR - MALFORMED_SPAN);
        append(&t, "grow.torrent", b"+");
        assert_eq!(w.poll(&f).await.failed, 0, "just within the limit");
        age_by(&mut w, MALFORMED_SPAN);
        append(&t, "grow.torrent", b"+");
        let p = w.poll(&f).await;
        assert_eq!((p.failed, p.rechecking), (1, 0));
        assert_eq!(t.names(FAILED), ["grow.malformed.torrent"]);
        assert_eq!(calls(&f), 2, "failed unread");
        assert!(w.held.is_empty());
    }

    /// X-watch-stall-retry: at most MAX_HELD files are pending; a new one
    /// past that fails the oldest, counted apart, and only Malformed is
    /// ever held.
    #[tokio::test]
    async fn the_held_set_is_bounded_by_failing_the_oldest() {
        let t = T::new();
        t.put("m0.torrent", b"MALF");
        let f = Fake::default();
        let mut w = t.watcher(After::Move);
        settle(&mut w, &f).await;
        age_by(&mut w, Duration::from_secs(1));
        for i in 1..=MAX_HELD {
            t.put(&format!("m{i}.torrent"), b"MALF");
        }
        t.put("z.torrent", b"PANIC");
        let p = settle(&mut w, &f).await;
        assert_eq!(
            (p.rechecking, p.failed, p.pending_full),
            (MAX_HELD as u64, 2, 1)
        );
        assert_eq!(w.held.len(), MAX_HELD);
        assert!(!w.held.contains_key(OsStr::new("m0.torrent")));
        assert_eq!(
            t.names(FAILED),
            ["m0.malformed.torrent", "z.failed.torrent"]
        );
        age(&mut w);
        let p = w.poll(&f).await;
        assert_eq!(
            (p.rechecking, p.failed, p.pending_full),
            (0, MAX_HELD as u64, 0)
        );
        assert!(w.held.is_empty());
    }

    /// Evicting a pending file that someone removed meanwhile leaves no
    /// stuck entry and counts nothing: there was nothing to move.
    #[tokio::test]
    async fn evicting_a_file_thats_gone_leaves_nothing_behind() {
        /// Removes `gone` on the first new file it's sent.
        struct Remover<'a> {
            inner: Fake,
            gone: &'a Path,
            done: std::sync::atomic::AtomicBool,
        }
        impl Sink for Remover<'_> {
            async fn submit(&self, body: Vec<u8>) -> Result<Outcome, Closed> {
                if body.ends_with(b"NEW") && !self.done.swap(true, Ordering::SeqCst) {
                    std::fs::remove_file(self.gone).unwrap();
                }
                self.inner.submit(body).await
            }
        }
        let t = T::new();
        t.put("m0.torrent", b"MALF");
        let gone = t.dir().join("m0.torrent");
        let s = Remover {
            inner: Fake::default(),
            gone: &gone,
            done: Default::default(),
        };
        let mut w = t.watcher(After::Move);
        settle(&mut w, &s).await;
        age_by(&mut w, Duration::from_secs(1));
        for i in 1..=MAX_HELD {
            t.put(&format!("m{i}.torrent"), b"MALF NEW");
        }
        let p = settle(&mut w, &s).await;
        assert_eq!((p.failed, p.pending_full), (0, 0));
        assert!(w.stuck.is_empty(), "nothing remembered for a gone file");
        assert_eq!(w.held.len(), MAX_HELD);
        assert!(!w.held.contains_key(OsStr::new("m0.torrent")));
        assert!(t.names(FAILED).is_empty());
    }

    /// A held name replaced by a folder is never moved by an eviction,
    /// and a held name that turns into something other than a file keeps
    /// no slot.
    #[tokio::test]
    async fn eviction_moves_only_a_regular_file() {
        /// Swaps `m0.torrent` for a folder on the first new file it's sent.
        struct Swapper<'a> {
            inner: Fake,
            at: &'a Path,
            done: std::sync::atomic::AtomicBool,
        }
        impl Sink for Swapper<'_> {
            async fn submit(&self, body: Vec<u8>) -> Result<Outcome, Closed> {
                if body.ends_with(b"NEW") && !self.done.swap(true, Ordering::SeqCst) {
                    std::fs::remove_file(self.at).unwrap();
                    std::fs::create_dir(self.at).unwrap();
                    std::fs::write(self.at.join("inside"), b"x").unwrap();
                }
                self.inner.submit(body).await
            }
        }
        let t = T::new();
        t.put("m0.torrent", b"MALF");
        let at = t.dir().join("m0.torrent");
        let s = Swapper {
            inner: Fake::default(),
            at: &at,
            done: Default::default(),
        };
        let mut w = t.watcher(After::Move);
        settle(&mut w, &s).await;
        age_by(&mut w, Duration::from_secs(1));
        for i in 1..=MAX_HELD {
            t.put(&format!("m{i}.torrent"), b"MALF NEW");
        }
        let p = settle(&mut w, &s).await;
        assert_eq!((p.failed, p.pending_full), (0, 0));
        // Not looked at again this poll from the stale listing: on Windows
        // that read fails as `unreadable` (rv: CI on #837).
        assert_eq!(p.waiting, MAX_HELD as u64);
        assert!(at.join("inside").exists(), "the folder stays where it is");
        assert!(t.names(FAILED).is_empty());
        assert!(w.stuck.is_empty() && !w.held.contains_key(OsStr::new("m0.torrent")));
        // A held name that becomes a folder between polls is dropped too.
        std::fs::remove_file(t.dir().join("m1.torrent")).unwrap();
        std::fs::create_dir(t.dir().join("m1.torrent")).unwrap();
        w.poll(&s.inner).await;
        assert!(!w.held.contains_key(OsStr::new("m1.torrent")));
    }

    /// A rename that fails with "not found" because `failed/` went
    /// missing mid-move is no proof the file is gone: `absent` says it's
    /// still there, so the move is `Io` (stuck, never read again), not
    /// `Gone`.
    #[cfg(unix)]
    #[test]
    fn a_missing_subfolder_mid_move_is_not_gone() {
        let t = T::new();
        t.put("a.torrent", b"FLOOR");
        let folder = Folder::open(t.dir(), t.data.path()).unwrap();
        std::fs::remove_dir(t.dir().join(FAILED)).unwrap();
        let e = folder
            .rename_no_replace(
                OsStr::new("a.torrent"),
                FAILED,
                OsStr::new("a.refused.torrent"),
            )
            .unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::NotFound);
        assert!(!folder.absent(OsStr::new("a.torrent")));
        assert!(folder.absent(OsStr::new("gone.torrent")));
    }

    /// A listed file swapped for a folder before its read is never moved
    /// to `failed/`: it waits, and a later poll judges the folder (left
    /// alone). On Windows the folder won't open as a file, so without the
    /// second look it was failed as `unreadable`.
    #[tokio::test]
    async fn a_file_swapped_for_a_folder_before_its_read_is_left_alone() {
        /// Swaps `b.torrent` for a folder when `a.torrent` is sent.
        struct Swapper<'a> {
            inner: Fake,
            at: &'a Path,
        }
        impl Sink for Swapper<'_> {
            async fn submit(&self, body: Vec<u8>) -> Result<Outcome, Closed> {
                if body == b"fine" {
                    std::fs::remove_file(self.at).unwrap();
                    std::fs::create_dir(self.at).unwrap();
                    std::fs::write(self.at.join("inside"), b"x").unwrap();
                }
                self.inner.submit(body).await
            }
        }
        let t = T::new();
        t.put("a.torrent", b"fine");
        t.put("b.torrent", b"MALF");
        let at = t.dir().join("b.torrent");
        let s = Swapper {
            inner: Fake::default(),
            at: &at,
        };
        let mut w = t.watcher(After::Move);
        let p = settle(&mut w, &s).await;
        assert_eq!((p.added, p.failed, p.waiting), (1, 0, 1));
        assert!(t.names(FAILED).is_empty());
        assert!(at.join("inside").exists(), "the folder stays where it is");
        let p = w.poll(&s.inner).await;
        assert_eq!((p.failed, p.waiting), (0, 0));
        assert!(t.names(FAILED).is_empty() && w.stuck.is_empty());
    }

    /// An evicted file that sorts after the one that pushed it out is
    /// skipped for the rest of the poll: neither read again, nor counted
    /// again, nor failed twice.
    #[tokio::test]
    async fn an_evicted_file_later_in_the_poll_is_not_read() {
        let t = T::new();
        t.put("z0.torrent", b"MALF");
        let f = Fake::default();
        let mut w = t.watcher(After::Move);
        settle(&mut w, &f).await;
        age_by(&mut w, Duration::from_secs(1));
        for i in 1..=MAX_HELD {
            t.put(&format!("a{i}.torrent"), b"MALF");
        }
        let p = settle(&mut w, &f).await;
        assert_eq!(
            (p.failed, p.pending_full, p.waiting),
            (1, 1, MAX_HELD as u64)
        );
        assert_eq!(t.names(FAILED), ["z0.malformed.torrent"]);
        assert_eq!(calls(&f), 1 + MAX_HELD, "z0 read once only");
        assert!(w.stuck.is_empty());
    }

    /// A held file removed by hand is forgotten once a whole listing shows
    /// it gone.
    #[tokio::test]
    async fn a_held_file_removed_by_hand_is_forgotten() {
        let t = T::new();
        t.put("gone.torrent", b"MALF");
        let f = Fake::default();
        let mut w = t.watcher(After::Move);
        settle(&mut w, &f).await;
        assert_eq!(w.held.len(), 1);
        std::fs::remove_file(t.dir().join("gone.torrent")).unwrap();
        w.poll(&f).await;
        assert!(w.held.is_empty());
    }

    #[tokio::test]
    async fn other_names_and_folders_are_left_alone() {
        let t = T::new();
        t.put("notes.txt", b"x");
        t.put("a.torrent.part", b"x");
        t.put(".torrent", b"x");
        std::fs::create_dir(t.dir().join("dir.torrent")).unwrap();
        std::fs::create_dir(t.dir().join("nested")).unwrap();
        std::fs::write(t.dir().join("nested").join("inner.torrent"), b"x").unwrap();
        t.put("UPPER.TORRENT", b"fine");
        let f = Fake::default();
        let mut w = t.watcher(After::Move);
        let p = settle(&mut w, &f).await;
        assert_eq!((p.added, p.failed), (1, 0));
        assert_eq!(t.names(ADDED), ["UPPER.TORRENT"]);
        assert_eq!(
            t.top(),
            [
                ".torrent",
                "a.torrent.part",
                "dir.torrent",
                "nested",
                "notes.txt"
            ]
        );
        assert_eq!(t.names("nested"), ["inner.torrent"]);
    }

    #[tokio::test]
    async fn a_name_clash_gets_a_number() {
        let t = T::new();
        std::fs::create_dir(t.dir().join(ADDED)).unwrap();
        std::fs::write(t.dir().join(ADDED).join("x.torrent"), b"old").unwrap();
        std::fs::write(t.dir().join(ADDED).join("x-1.torrent"), b"old").unwrap();
        t.put("x.torrent", b"new");
        let f = Fake::default();
        let mut w = t.watcher(After::Move);
        settle(&mut w, &f).await;
        assert_eq!(t.names(ADDED), ["x-1.torrent", "x-2.torrent", "x.torrent"]);
        assert_eq!(
            std::fs::read(t.dir().join(ADDED).join("x.torrent")).unwrap(),
            b"old"
        );
        assert_eq!(
            std::fs::read(t.dir().join(ADDED).join("x-2.torrent")).unwrap(),
            b"new"
        );
    }

    #[tokio::test]
    async fn delete_mode_deletes_what_was_added_and_keeps_what_failed() {
        let t = T::new();
        t.put("good.torrent", b"fine");
        t.put("bad.torrent", b"MALF");
        let f = Fake::default();
        let mut w = t.watcher(After::Delete);
        let p = settle(&mut w, &f).await;
        assert_eq!((p.added, p.failed, p.rechecking), (1, 0, 1));
        age(&mut w);
        assert_eq!(w.poll(&f).await.failed, 1);
        assert!(t.names(ADDED).is_empty());
        assert_eq!(t.names(FAILED), ["bad.malformed.torrent"]);
        assert!(t.top().is_empty());
    }

    #[tokio::test]
    async fn each_poll_is_bounded_and_the_next_resumes_in_order() {
        let t = T::new();
        let n = MAX_SUBMIT + 8;
        for i in 0..n {
            t.put(&format!("{i:03}.torrent"), b"fine");
        }
        let f = Fake::default();
        let mut w = t.watcher(After::Move);
        let p = settle(&mut w, &f).await;
        assert_eq!(p.added as usize, MAX_SUBMIT);
        assert_eq!(p.waiting, 8);
        let first: Vec<String> = (0..MAX_SUBMIT).map(|i| format!("{i:03}.torrent")).collect();
        assert_eq!(t.names(ADDED), first);
        // A file that sorts before the cursor arrives meanwhile: the rest
        // go first, then it.
        t.put("000a.torrent", b"fine");
        let p = w.poll(&f).await;
        assert_eq!(p.added, 8, "the rest, in order");
        assert_eq!(t.top(), ["000a.torrent"]);
        assert_eq!(w.poll(&f).await.added, 1);
        assert!(t.top().is_empty());
    }

    #[tokio::test]
    async fn the_pipeline_closing_leaves_files_where_they_are() {
        let t = T::new();
        t.put("a.torrent", b"CLOSED");
        let f = Fake::default();
        let mut w = t.watcher(After::Move);
        let p = settle(&mut w, &f).await;
        assert!(p.closed);
        assert_eq!(t.top(), ["a.torrent"]);
        assert!(t.names(ADDED).is_empty() && t.names(FAILED).is_empty());
    }

    #[test]
    fn a_folder_with_the_data_directory_is_never_watched() {
        let t = T::new();
        let inside = Watch {
            folder: t.data.path().join("x").to_string_lossy().into_owned(),
            after: After::Move,
        };
        std::fs::create_dir(t.data.path().join("x")).unwrap();
        std::fs::write(t.data.path().join("x").join("a.torrent"), b"fine").unwrap();
        let mut w = Watcher::new(&inside, t.data.path()).unwrap();
        let want = Some(Problem::Folder(FolderProblem::InsideDataDir));
        assert_eq!(w.check(), want);
        let f = Fake::default();
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        for _ in 0..2 {
            assert_eq!(rt.block_on(w.poll(&f)).problem, want);
        }
        assert_eq!(calls(&f), 0, "nothing read");
        assert!(
            !t.data.path().join("x").join(ADDED).exists(),
            "nothing made"
        );
        let off = Watch::default();
        assert!(Watcher::new(&off, t.data.path()).is_none());
    }

    #[tokio::test]
    async fn other_entries_dont_hide_a_new_torrent() {
        let t = T::new();
        // More other entries than `.torrent` names a poll keeps.
        for i in 0..MAX_SCAN + 50 {
            t.put(&format!("{i:04}.txt"), b"x");
        }
        t.put("zz.torrent", b"fine");
        let f = Fake::default();
        let mut w = t.watcher(After::Move);
        assert_eq!(settle(&mut w, &f).await.added, 1);
    }

    /// A change to the section that keeps the folder keeps what the
    /// watcher knows, so nothing it holds back is read again.
    #[tokio::test]
    async fn a_change_that_keeps_the_folder_keeps_its_memory() {
        let t = T::new();
        t.put("a.torrent", b"fine");
        let f = Fake::default();
        let mut w = t.watcher(After::Move);
        w.poll(&f).await;
        let delete = Watch {
            folder: t.dir().to_string_lossy().into_owned(),
            after: After::Delete,
        };
        let mut shown = None;
        let mut w = apply(&delete, t.data.path(), Some(w), &mut shown)
            .await
            .unwrap();
        // Seen once already: taken on this poll, and deleted now.
        assert_eq!(w.poll(&f).await.added, 1);
        assert!(t.top().is_empty() && t.names(ADDED).is_empty());
        // A held Malformed verdict survives a change too: the next read
        // fails the file, with no fresh hold.
        t.put("b.torrent", b"MALF");
        assert_eq!(settle(&mut w, &f).await.rechecking, 1);
        let move_ = Watch {
            folder: t.dir().to_string_lossy().into_owned(),
            after: After::Move,
        };
        let mut w = apply(&move_, t.data.path(), Some(w), &mut shown)
            .await
            .unwrap();
        assert_eq!(w.poll(&f).await.failed, 0, "the span carries over");
        age(&mut w);
        assert_eq!(w.poll(&f).await.failed, 1);
        assert_eq!(t.names(FAILED), ["b.malformed.torrent"]);
        assert_eq!(calls(&f), 3);
    }

    /// rv-765 O5: at most [`MAX_SCAN`] `.torrent` names a poll, and such a
    /// listing isn't whole.
    #[test]
    fn a_listing_keeps_at_most_max_scan_names() {
        let t = T::new();
        for i in 0..MAX_SCAN + 5 {
            t.put(&format!("{i:03}.torrent"), b"x");
        }
        let f = Folder::open(t.dir(), t.data.path()).unwrap();
        let (names, whole) = f.list().unwrap();
        assert_eq!((names.len(), whole), (MAX_SCAN, false));
        std::fs::remove_file(t.dir().join("000.torrent")).unwrap();
        for i in 1..6 {
            std::fs::remove_file(t.dir().join(format!("{i:03}.torrent"))).unwrap();
        }
        let (names, whole) = f.list().unwrap();
        assert_eq!((names.len(), whole), (MAX_SCAN - 1, true));
    }

    /// A walk of a subfolder with more than [`MAX_LIST`] entries ends with
    /// the names among the first ones read, so a pass always ends.
    #[test]
    fn a_walk_past_max_list_entries_ends() {
        let t = T::new();
        let failed = t.dir().join(FAILED);
        std::fs::create_dir(&failed).unwrap();
        for i in 0..MAX_LIST + 5 {
            std::fs::write(failed.join(format!("{i:03}.txt")), b"x").unwrap();
        }
        let f = Folder::open(t.dir(), t.data.path()).unwrap();
        assert_eq!(f.list_after(FAILED, None), Some((Vec::new(), true)));
        let (_, _, next, last) = f.clear_failed(None);
        assert_eq!((next, last), (None, true));
    }

    #[test]
    fn resume_order_wraps_after_the_cursor() {
        let names = |v: &[&str]| v.iter().map(OsString::from).collect::<Vec<_>>();
        assert_eq!(
            resume_order(names(&["c", "a", "b"]), Some(OsStr::new("a"))),
            names(&["b", "c", "a"])
        );
        assert_eq!(resume_order(names(&["b", "a"]), None), names(&["a", "b"]));
        assert_eq!(
            resume_order(names(&["a", "b"]), Some(OsStr::new("z"))),
            names(&["a", "b"])
        );
    }

    #[test]
    fn torrent_names_and_their_targets() {
        assert!(is_torrent_name(OsStr::new("a.torrent")));
        assert!(is_torrent_name(OsStr::new("A.ToRrEnT")));
        assert!(!is_torrent_name(OsStr::new(".torrent")));
        assert!(!is_torrent_name(OsStr::new("a.torrents")));
        assert_eq!(target_name(OsStr::new("a.torrent"), None, 0), "a.torrent");
        assert_eq!(
            target_name(OsStr::new("a.TORRENT"), Some(Cause::Held), 2),
            "a.held-2.TORRENT"
        );
    }

    #[cfg(unix)]
    mod unix {
        use super::*;

        #[tokio::test]
        async fn a_link_is_failed_and_never_followed() {
            let t = T::new();
            let outside = tempfile::tempdir().unwrap();
            let secret = outside.path().join("secret.torrent");
            std::fs::write(&secret, b"fine").unwrap();
            std::os::unix::fs::symlink(&secret, t.dir().join("link.torrent")).unwrap();
            let f = Fake::default();
            let mut w = t.watcher(After::Move);
            let p = w.poll(&f).await;
            assert_eq!(p.failed, 1);
            assert_eq!(calls(&f), 0, "never read");
            assert_eq!(t.names(FAILED), ["link.link.torrent"]);
            // The link itself moved; its target is untouched.
            let moved = t.dir().join(FAILED).join("link.link.torrent");
            assert!(
                std::fs::symlink_metadata(&moved)
                    .unwrap()
                    .file_type()
                    .is_symlink()
            );
            assert_eq!(std::fs::read(&secret).unwrap(), b"fine");
        }

        /// A file swapped for a link between the listing and the open is
        /// refused through the handle.
        #[test]
        fn a_swap_for_a_link_after_listing_is_refused() {
            let t = T::new();
            t.put("swap.torrent", b"fine");
            let folder = Folder::open(t.dir(), t.data.path()).ok().unwrap();
            let Some(Entry::File(shape)) = folder.entry(OsStr::new("swap.torrent")) else {
                panic!("listed as a file");
            };
            let outside = tempfile::tempdir().unwrap();
            let secret = outside.path().join("secret");
            std::fs::write(&secret, b"fine").unwrap();
            std::fs::remove_file(t.dir().join("swap.torrent")).unwrap();
            std::os::unix::fs::symlink(&secret, t.dir().join("swap.torrent")).unwrap();
            assert!(matches!(
                folder.read(OsStr::new("swap.torrent"), shape),
                Taken::Refuse(Cause::Link)
            ));
        }

        #[tokio::test]
        async fn a_hard_link_is_refused() {
            let t = T::new();
            let outside = tempfile::tempdir().unwrap();
            let other = outside.path().join("other");
            std::fs::write(&other, b"fine").unwrap();
            if std::fs::hard_link(&other, t.dir().join("hard.torrent")).is_err() {
                return; // Another filesystem: nothing to test.
            }
            let f = Fake::default();
            let mut w = t.watcher(After::Move);
            let p = settle(&mut w, &f).await;
            assert_eq!(p.failed, 1);
            assert_eq!(calls(&f), 0);
            assert_eq!(t.names(FAILED), ["hard.linked.torrent"]);
        }

        #[tokio::test]
        async fn added_as_a_link_stops_the_watch() {
            let t = T::new();
            let outside = tempfile::tempdir().unwrap();
            std::os::unix::fs::symlink(outside.path(), t.dir().join(ADDED)).unwrap();
            t.put("a.torrent", b"fine");
            let f = Fake::default();
            let mut w = t.watcher(After::Move);
            for _ in 0..2 {
                let p = w.poll(&f).await;
                assert_eq!(p.problem, Some(Problem::SubfolderLink));
            }
            assert_eq!(calls(&f), 0);
            assert!(std::fs::read_dir(outside.path()).unwrap().next().is_none());
            // Fixed: it resumes on the next polls.
            std::fs::remove_file(t.dir().join(ADDED)).unwrap();
            let p = settle(&mut w, &f).await;
            assert_eq!((p.added, p.problem), (1, None));
            assert_eq!(t.names(ADDED), ["a.torrent"]);
        }

        #[tokio::test]
        async fn the_folder_turning_into_a_link_stops_the_watch() {
            let t = T::new();
            let f = Fake::default();
            let mut w = t.watcher(After::Move);
            w.poll(&f).await;
            let real = t.dir().with_extension("real");
            std::fs::rename(t.dir(), &real).unwrap();
            std::os::unix::fs::symlink(&real, t.dir()).unwrap();
            let p = w.poll(&f).await;
            assert_eq!(p.problem, Some(Problem::Folder(FolderProblem::Link)));
            std::fs::remove_file(t.dir()).unwrap();
            std::fs::rename(&real, t.dir()).unwrap();
        }

        /// A link that can't be moved is retried quietly: counted and
        /// reported once, not on every poll.
        #[tokio::test]
        async fn a_link_that_cant_be_moved_is_reported_once() {
            let t = T::new();
            let outside = tempfile::tempdir().unwrap();
            let name = format!("{}.torrent", "l".repeat(244));
            std::os::unix::fs::symlink(outside.path(), t.dir().join(&name)).unwrap();
            let f = Fake::default();
            let mut w = t.watcher(After::Move);
            assert_eq!(w.poll(&f).await.failed, 1);
            for _ in 0..3 {
                assert_eq!(w.poll(&f).await, Polled::default());
            }
            assert_eq!(w.stuck.len(), 1);
        }

        /// A folder written with a trailing separator is still checked as
        /// itself: a link written `link/` is refused, and a folder swapped
        /// for one into the data directory is never read.
        #[tokio::test]
        async fn a_trailing_separator_doesnt_hide_a_link() {
            let t = T::new();
            let link = t.root.path().join("link");
            std::os::unix::fs::symlink(t.data.path(), &link).unwrap();
            std::fs::write(t.data.path().join("in.torrent"), b"fine").unwrap();
            let w = Watch {
                folder: format!("{}/", link.display()),
                after: After::Move,
            };
            let mut patch = serde_json::Map::new();
            patch.insert("folder".into(), w.folder.clone().into());
            assert!(<Watch as crate::settings::Section>::confirm(&patch).is_err());
            let mut watcher = Watcher::new(&w, t.data.path()).unwrap();
            let f = Fake::default();
            for _ in 0..2 {
                assert_eq!(
                    watcher.poll(&f).await.problem,
                    Some(Problem::Folder(FolderProblem::Link))
                );
            }
            assert_eq!(calls(&f), 0);
            assert_eq!(
                std::fs::read(t.data.path().join("in.torrent")).unwrap(),
                b"fine"
            );
        }

        /// X-watch-open-fstat: a parent swapped for a link to another
        /// folder after the open changes nothing for that poll. It lists,
        /// reads and moves only what's in the folder it opened, never the
        /// other one. The next poll follows the path, parent links
        /// included, as it always has.
        #[test]
        fn a_parent_swapped_after_the_open_still_reads_the_opened_folder() {
            let root = tempfile::tempdir().unwrap();
            let data = tempfile::tempdir().unwrap();
            let (mine, other) = (root.path().join("p/w"), root.path().join("o/w"));
            std::fs::create_dir_all(&mine).unwrap();
            std::fs::create_dir_all(&other).unwrap();
            std::fs::write(mine.join("a.torrent"), b"MINE").unwrap();
            std::fs::write(other.join("b.torrent"), b"OTHER").unwrap();
            let f = Folder::open(&mine, data.path()).unwrap();
            let moved = root.path().join("p.old");
            std::fs::rename(root.path().join("p"), &moved).unwrap();
            std::os::unix::fs::symlink(root.path().join("o"), root.path().join("p")).unwrap();
            assert_eq!(std::fs::read(mine.join("b.torrent")).unwrap(), b"OTHER");

            let (names, whole) = f.list().unwrap();
            assert_eq!((names, whole), (vec![OsString::from("a.torrent")], true));
            assert!(f.entry(OsStr::new("b.torrent")).is_none());
            let Some(Entry::File(shape)) = f.entry(OsStr::new("a.torrent")) else {
                panic!("a.torrent is a file");
            };
            assert!(matches!(
                f.read(OsStr::new("a.torrent"), shape),
                Taken::Body(b) if b == b"MINE"
            ));
            assert!(f.move_out(OsStr::new("a.torrent"), None).is_ok());
            assert!(moved.join("w").join(ADDED).join("a.torrent").exists());
            assert!(!other.join(ADDED).exists(), "nothing made in the other");
            assert_eq!(std::fs::read(other.join("b.torrent")).unwrap(), b"OTHER");

            let next = Folder::open(&mine, data.path()).unwrap();
            assert_eq!(next.list().unwrap().0, [OsString::from("b.torrent")]);
        }

        /// X-watch-open-fstat (#1104's race): a parent swapped for a link
        /// into the data directory between the path check and the open is
        /// caught by the check through the handle.
        #[test]
        fn a_parent_swapped_into_the_data_directory_before_the_open_is_refused() {
            let root = tempfile::tempdir().unwrap();
            let data = tempfile::tempdir().unwrap();
            let folder = root.path().join("p/w");
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::create_dir(data.path().join("w")).unwrap();
            std::fs::write(data.path().join("w/in.torrent"), b"fine").unwrap();
            let got = Folder::open_with(&folder, data.path(), |stage| {
                if stage == Stage::Checked {
                    std::fs::rename(root.path().join("p"), root.path().join("p.old")).unwrap();
                    std::os::unix::fs::symlink(data.path(), root.path().join("p")).unwrap();
                }
            });
            assert_eq!(
                got.err(),
                Some(Problem::Folder(FolderProblem::InsideDataDir))
            );
            assert_eq!(t_names(&data.path().join("w")), ["in.torrent"]);
        }

        /// X-watch-open-fstat: the folder itself swapped for a link
        /// between the path check and the open is never followed.
        #[test]
        fn the_folder_swapped_for_a_link_before_the_open_is_refused() {
            let root = tempfile::tempdir().unwrap();
            let data = tempfile::tempdir().unwrap();
            let other = tempfile::tempdir().unwrap();
            let folder = root.path().join("w");
            std::fs::create_dir(&folder).unwrap();
            let got = Folder::open_with(&folder, data.path(), |stage| {
                if stage == Stage::Checked {
                    std::fs::rename(&folder, root.path().join("w.real")).unwrap();
                    std::os::unix::fs::symlink(other.path(), &folder).unwrap();
                }
            });
            // `O_DIRECTORY | O_NOFOLLOW` on a link: `ENOTDIR` on Linux,
            // `ELOOP` elsewhere. Refused, never followed, either way.
            let got = got.err();
            assert!(
                matches!(
                    got,
                    Some(Problem::Folder(
                        FolderProblem::Link | FolderProblem::NotDirectory
                    ))
                ),
                "{got:?}"
            );
            assert!(t_names(other.path()).is_empty(), "nothing made there");
        }

        /// X-watch-open-fstat: the data-directory rule read through the
        /// opened folder's handle, so a folder that passed the path check
        /// but turns out, once open, to be in the data directory (or to
        /// hold it) is refused.
        #[test]
        fn the_data_directory_rule_is_read_through_the_handle() {
            use rustix::fs::{Mode, OFlags};
            let data = tempfile::tempdir().unwrap();
            let elsewhere = tempfile::tempdir().unwrap();
            std::fs::create_dir_all(data.path().join("in/deeper")).unwrap();
            let open = |p: &Path| {
                rustix::fs::open(
                    p,
                    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
                    Mode::empty(),
                )
                .unwrap()
            };
            let problem = |p: &Path| handle_problem(&open(p), data.path()).unwrap();
            for inside in [data.path(), &data.path().join("in/deeper")] {
                assert_eq!(problem(inside), Some(FolderProblem::InsideDataDir));
            }
            let above = data.path().parent().unwrap();
            assert_eq!(problem(above), Some(FolderProblem::HoldsDataDir));
            assert_eq!(problem(Path::new("/")), Some(FolderProblem::HoldsDataDir));
            assert_eq!(problem(elsewhere.path()), None);
            // `..` from the root ends the walk at the root.
            assert_eq!(ancestry(open(Path::new("/"))).unwrap().len(), 1);
        }

        /// A listing's shape for a file is the one its open handle gives,
        /// to the nanosecond, so a still file is read on its second poll.
        #[test]
        fn a_listed_shape_is_the_open_files_shape() {
            let t = T::new();
            t.put("a.torrent", b"fine");
            let file = std::fs::File::options()
                .write(true)
                .open(t.dir().join("a.torrent"))
                .unwrap();
            let when = SystemTime::UNIX_EPOCH + Duration::new(1_700_000_000, 123_456_789);
            file.set_modified(when).unwrap();
            let meta = file.metadata().unwrap();
            let f = Folder::open(t.dir(), t.data.path()).unwrap();
            let Some(Entry::File(shape)) = f.entry(OsStr::new("a.torrent")) else {
                panic!("a.torrent is a file");
            };
            assert_eq!(shape, (meta.len(), meta.modified().ok()));
            assert_eq!(shape, (4, Some(when)));
        }

        /// A file in place of the folder, or of `added/`, is refused.
        #[test]
        fn a_file_in_place_of_a_folder_is_refused() {
            let t = T::new();
            let file = t.dir().join("plain");
            std::fs::write(&file, b"x").unwrap();
            assert_eq!(
                Folder::open(&file, t.data.path()).err(),
                Some(Problem::Folder(FolderProblem::NotDirectory))
            );
            std::fs::write(t.dir().join(ADDED), b"x").unwrap();
            assert_eq!(
                Folder::open(t.dir(), t.data.path()).err(),
                Some(Problem::SubfolderNotDirectory)
            );
        }

        /// A file that can't be moved (here, its name in `failed/` would
        /// be too long, which binds even for root) is remembered, never
        /// read again, reported once each, and a full set stops the watch.
        #[tokio::test]
        async fn files_that_cant_be_moved_are_never_read_again() {
            crate::test_log::install();
            let t = T::new();
            let long = |i: usize| format!("{}{i}.torrent", "q".repeat(240));
            t.put(&long(0), b"PANIC");
            let f = Fake::default();
            let mut w = t.watcher(After::Move);
            let p = settle(&mut w, &f).await;
            assert_eq!((p.failed, p.problem), (1, None));
            for _ in 0..3 {
                assert_eq!(w.poll(&f).await.failed, 0);
            }
            assert_eq!(calls(&f), 1, "never read again");
            // Fill the set: the watch stops.
            for i in 1..MAX_STUCK {
                t.put(&long(i), b"PANIC");
            }
            w.poll(&f).await;
            let p = w.poll(&f).await;
            assert_eq!(p.problem, Some(Problem::TooManyStuck));
            // It holds: nothing more is read.
            let before = calls(&f);
            assert_eq!(w.poll(&f).await.problem, Some(Problem::TooManyStuck));
            assert_eq!(calls(&f), before);
            let log = crate::test_log::text();
            assert!(!log.contains("qqqqqqqq"), "no file name: {log}");
            assert!(log.contains("event=\"watch.stuck\""), "{log}");
        }

        /// rv-765 B2: `failed/` turning into a link partway through a poll
        /// stops it at the first file that can't be put away, and the
        /// never-read-again set stays within its cap however many files
        /// are listed.
        #[tokio::test]
        async fn a_subfolder_problem_stops_the_poll_within_the_cap() {
            /// Swaps `failed/` for a link on the first file it's sent.
            struct Swapper<'a> {
                inner: Fake,
                dir: &'a Path,
                outside: &'a Path,
                swapped: std::sync::atomic::AtomicBool,
            }
            impl Sink for Swapper<'_> {
                async fn submit(&self, body: Vec<u8>) -> Result<Outcome, Closed> {
                    let failed = self.dir.join(FAILED);
                    if !self.swapped.swap(true, Ordering::SeqCst) {
                        std::fs::remove_dir(&failed).unwrap();
                        std::os::unix::fs::symlink(self.outside, &failed).unwrap();
                    }
                    self.inner.submit(body).await
                }
            }
            let t = T::new();
            let outside = tempfile::tempdir().unwrap();
            for i in 0..MAX_STUCK * 3 {
                t.put(&format!("m{i:02}.torrent"), b"PANIC");
            }
            let s = Swapper {
                inner: Fake::default(),
                dir: t.dir(),
                outside: outside.path(),
                swapped: Default::default(),
            };
            let mut w = t.watcher(After::Move);
            assert_eq!(w.poll(&s).await.problem, None);
            let p = w.poll(&s).await;
            assert_eq!(p.problem, Some(Problem::SubfolderLink));
            assert_eq!((p.failed, calls(&s.inner)), (1, 1), "stopped at once");
            assert_eq!(w.stuck.len(), 1);
            assert!(std::fs::read_dir(outside.path()).unwrap().next().is_none());
            for _ in 0..3 {
                assert_eq!(w.poll(&s).await.problem, Some(Problem::SubfolderLink));
                assert!(w.stuck.len() <= MAX_STUCK);
            }
            assert_eq!(calls(&s.inner), 1);
            // Fixed: the stuck file is put away, the rest taken, unread twice.
            std::fs::remove_file(t.dir().join(FAILED)).unwrap();
            for _ in 0..3 {
                w.poll(&s).await;
                assert!(w.stuck.len() <= MAX_STUCK);
            }
            assert_eq!(t.names(FAILED).len(), MAX_STUCK * 3);
            assert_eq!(calls(&s.inner), MAX_STUCK * 3);
        }

        /// rv-765 O1: a stuck file removed by hand is forgotten once a whole
        /// listing shows it gone, so it never counts toward the cap.
        #[tokio::test]
        async fn a_stuck_file_removed_by_hand_is_forgotten() {
            let t = T::new();
            let long = format!("{}.torrent", "r".repeat(244));
            t.put(&long, b"PANIC");
            let f = Fake::default();
            let mut w = t.watcher(After::Move);
            settle(&mut w, &f).await;
            assert_eq!(w.stuck.len(), 1);
            std::fs::remove_file(t.dir().join(&long)).unwrap();
            w.poll(&f).await;
            assert!(w.stuck.is_empty());
        }
    }

    #[cfg(windows)]
    mod windows {
        use super::*;

        fn junction(link: &Path, target: &Path) {
            let ok = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(link)
                .arg(target)
                .output()
                .unwrap()
                .status
                .success();
            assert!(ok, "mklink /J");
        }

        /// rv-765 I3: junctions named `*.torrent` stay where they are, never
        /// read, counted once, and never hold the watch, however many.
        #[tokio::test]
        async fn junctions_are_left_alone_and_never_hold_the_watch() {
            let t = T::new();
            let outside = tempfile::tempdir().unwrap();
            for i in 0..MAX_STUCK + 2 {
                junction(&t.dir().join(format!("j{i}.torrent")), outside.path());
            }
            t.put("a.torrent", b"fine");
            let f = Fake::default();
            let mut w = t.watcher(After::Move);
            let first = w.poll(&f).await;
            assert_eq!((first.failed, first.problem), (MAX_STUCK as u64 + 2, None));
            let p = w.poll(&f).await;
            assert_eq!((p.added, p.problem), (1, None));
            assert!(w.stuck.is_empty() && !w.halted);
            assert_eq!(t.top().len(), MAX_STUCK + 2, "the junctions stay");
            assert!(std::fs::read_dir(outside.path()).unwrap().next().is_none());
        }

        /// rv-765 I2: while a poll holds the folder, neither it nor `added\`
        /// can be renamed (so not swapped for a junction).
        #[test]
        fn the_folders_are_held_for_the_poll() {
            let t = T::new();
            let f = Folder::open(t.dir(), t.data.path()).unwrap();
            let moved = t.root.path().with_extension("moved");
            assert!(std::fs::rename(t.dir().join(ADDED), t.dir().join("x")).is_err());
            assert!(std::fs::rename(t.dir(), &moved).is_err());
            drop(f);
            std::fs::rename(t.dir().join(ADDED), t.dir().join("x")).unwrap();
        }

        /// X-watch-open-fstat: a parent junction pointed at another
        /// folder after the open stops the poll. Nothing is listed or
        /// read from the other folder through the old path.
        #[test]
        fn a_parent_junction_pointed_elsewhere_stops_the_poll() {
            let root = tempfile::tempdir().unwrap();
            let data = tempfile::tempdir().unwrap();
            let (x, y) = (root.path().join("x"), root.path().join("y"));
            std::fs::create_dir_all(x.join("w")).unwrap();
            std::fs::create_dir_all(y.join("w")).unwrap();
            std::fs::write(y.join("w").join("b.torrent"), b"OTHER").unwrap();
            let j = root.path().join("j");
            junction(&j, &x);
            let f = Folder::open(&j.join("w"), data.path()).unwrap();
            assert!(f.list().is_ok());
            std::fs::remove_dir(&j).unwrap();
            junction(&j, &y);
            assert!(f.list().is_err(), "the other folder is never listed");
            let Some(Entry::File(shape)) = f.entry(OsStr::new("b.torrent")) else {
                panic!("b.torrent is a file through the path");
            };
            assert!(matches!(
                f.read(OsStr::new("b.torrent"), shape),
                Taken::Wait
            ));
            let b = OsStr::new("b.torrent");
            assert!(matches!(
                f.move_out(b, Some(Cause::TooLarge)),
                Err(MoveError::Subfolder(Problem::Unreadable))
            ));
            assert!(matches!(
                f.remove(b),
                Err(MoveError::Subfolder(Problem::Unreadable))
            ));
            assert_eq!(
                std::fs::read(y.join("w").join("b.torrent")).unwrap(),
                b"OTHER"
            );
            assert!(
                !y.join("w").join(FAILED).exists(),
                "nothing made in the other"
            );
            drop(f);
            // The next poll follows the path, as it always has.
            let next = Folder::open(&j.join("w"), data.path()).unwrap();
            assert_eq!(next.list().unwrap().0, [OsString::from("b.torrent")]);
        }

        /// X-watch-open-fstat (#1104's race): a parent junction pointed
        /// into the data directory between the path check and the hold is
        /// caught by the path checks made again once the folder is held.
        #[test]
        fn a_parent_junction_into_the_data_directory_before_the_hold_is_refused() {
            let root = tempfile::tempdir().unwrap();
            let data = tempfile::tempdir().unwrap();
            let x = root.path().join("x");
            std::fs::create_dir_all(x.join("w")).unwrap();
            std::fs::create_dir(data.path().join("w")).unwrap();
            let j = root.path().join("j");
            junction(&j, &x);
            let got = Folder::open_with(&j.join("w"), data.path(), |stage| {
                if stage == Stage::Checked {
                    std::fs::remove_dir(&j).unwrap();
                    junction(&j, data.path());
                }
            });
            assert_eq!(
                got.err(),
                Some(Problem::Folder(FolderProblem::InsideDataDir))
            );
            assert!(t_names(&data.path().join("w")).is_empty());
        }

        /// X-watch-open-fstat: a parent junction pointed elsewhere once
        /// the folder is held, but before it's checked again, is caught
        /// by the identity check.
        #[test]
        fn a_parent_junction_pointed_elsewhere_after_the_hold_is_refused() {
            let root = tempfile::tempdir().unwrap();
            let data = tempfile::tempdir().unwrap();
            let (x, y) = (root.path().join("x"), root.path().join("y"));
            std::fs::create_dir_all(x.join("w")).unwrap();
            std::fs::create_dir_all(y.join("w")).unwrap();
            let j = root.path().join("j");
            junction(&j, &x);
            let got = Folder::open_with(&j.join("w"), data.path(), |stage| {
                if stage == Stage::Opened {
                    std::fs::remove_dir(&j).unwrap();
                    junction(&j, &y);
                }
            });
            assert_eq!(got.err(), Some(Problem::Unreadable));
            assert!(t_names(&y.join("w")).is_empty(), "nothing made there");
        }

        /// rv-765 I1: a file held open without delete sharing is never
        /// linked into `added\`, however often its move is retried.
        #[tokio::test]
        async fn a_file_that_cant_be_removed_leaves_no_names_behind() {
            use std::os::windows::fs::OpenOptionsExt;
            let t = T::new();
            t.put("a.torrent", b"fine");
            let f = Fake::default();
            let mut w = t.watcher(After::Move);
            w.poll(&f).await;
            let held = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(0x1)
                .open(t.dir().join("a.torrent"))
                .unwrap();
            for _ in 0..3 {
                w.poll(&f).await;
            }
            assert!(t.names(ADDED).is_empty(), "{:?}", t.names(ADDED));
            drop(held);
            w.poll(&f).await;
            assert_eq!(t.names(ADDED), ["a.torrent"]);
        }
    }

    /// The index entries' names, sorted.
    fn indexed(w: &Watcher) -> Vec<String> {
        let mut v: Vec<String> = w
            .index
            .as_ref()
            .map(|i| {
                i.entries()
                    .iter()
                    .map(|e| e.name.to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        v.sort();
        v
    }

    /// Each copy whose torrent a hold covers goes from `added/` within one
    /// poll of the hold; every other copy stays, and stays in the index.
    #[test]
    fn copies_of_held_torrents_go_and_the_rest_stay() {
        use proptest::prelude::*;
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        proptest!(ProptestConfig::with_cases(24), |(
            n in 1u8..7,
            held in prop::collection::vec(any::<bool>(), 7),
        )| {
            rt.block_on(async {
                let t = T::new();
                for k in 0..n {
                    t.put(&format!("f{k}.torrent"), &keyed(10 + k));
                }
                let f = Fake::default();
                let h = std::sync::Arc::new(Holding::default());
                let mut w = t.holding(&h);
                settle(&mut w, &f).await;
                assert_eq!(t.names(ADDED).len(), n as usize);
                assert_eq!(indexed(&w).len(), n as usize);
                for k in 0..n {
                    if held[k as usize] {
                        h.hold(10 + k);
                    }
                }
                let p = w.poll(&f).await;
                let want: Vec<String> = (0..n)
                    .filter(|&k| !held[k as usize])
                    .map(|k| format!("f{k}.torrent"))
                    .collect();
                assert_eq!(t.names(ADDED), want);
                assert_eq!(indexed(&w), want);
                assert_eq!(p.removed as usize, n as usize - want.len());
            });
        });
    }

    /// A hold the store's log doesn't show is still found: the bounded
    /// check goes through the index in turn.
    #[tokio::test]
    async fn the_bounded_check_finds_a_hold_in_turn() {
        let t = T::new();
        let n = CHECK_SLICE * 3;
        for k in 0..n as u8 {
            t.put(&format!("f{k}.torrent"), &keyed(10 + k));
        }
        let f = Fake::default();
        let h = std::sync::Arc::new(Holding::default());
        h.quiet.store(true, Ordering::SeqCst);
        let mut w = t.holding(&h);
        settle(&mut w, &f).await;
        h.hold(10 + n as u8 - 1);
        for _ in 0..n.div_ceil(CHECK_SLICE) {
            w.poll(&f).await;
        }
        assert_eq!(t.names(ADDED).len(), n - 1);
        assert!(!t.names(ADDED).contains(&format!("f{}.torrent", n - 1)));
    }

    /// A torrent a hold already covers when its file is taken is deleted,
    /// never moved to `added/`.
    #[tokio::test]
    async fn a_file_of_a_held_torrent_is_deleted_when_taken() {
        let t = T::new();
        t.put("a.torrent", &keyed(5));
        t.put("b.torrent", &keyed(6));
        let f = Fake::default();
        let h = std::sync::Arc::new(Holding::default());
        h.hold(5);
        let mut w = t.holding(&h);
        let p = settle(&mut w, &f).await;
        assert_eq!((p.added, p.removed), (1, 1));
        assert_eq!(t.names(ADDED), ["b.torrent"]);
        assert!(t.top().is_empty() && t.names(FAILED).is_empty());
    }

    /// Once the watch starts again, every copy in the index is checked:
    /// a hold made while it was off removes its copy on the first poll.
    #[tokio::test]
    async fn a_new_start_checks_every_copy() {
        let t = T::new();
        for k in 0..(CHECK_SLICE * 3) as u8 {
            t.put(&format!("f{k}.torrent"), &keyed(10 + k));
        }
        let f = Fake::default();
        let h = std::sync::Arc::new(Holding::default());
        let mut w = t.holding(&h);
        settle(&mut w, &f).await;
        drop(w);
        let quiet = std::sync::Arc::new(Holding::default());
        quiet.quiet.store(true, Ordering::SeqCst);
        quiet.hold(10 + (CHECK_SLICE * 3) as u8 - 1);
        let mut again = t.holding(&quiet);
        let p = again.poll(&f).await;
        assert_eq!(p.removed, 1);
        assert_eq!(t.names(ADDED).len(), CHECK_SLICE * 3 - 1);
    }

    /// The index is written to the data directory, never the folder, and
    /// read back by the next watcher of the same folder.
    #[tokio::test]
    async fn the_index_is_kept_in_the_data_directory() {
        let t = T::new();
        t.put("a.torrent", &keyed(7));
        let f = Fake::default();
        let h = std::sync::Arc::new(Holding::default());
        let mut w = t.holding(&h);
        settle(&mut w, &f).await;
        assert!(t.data.path().join(index::FILE).is_file());
        assert!(t.top().is_empty());
        let again = index::Index::load(t.data.path(), &w.folder);
        assert_eq!(again.entries().len(), 1);
        assert_eq!(again.entries()[0].hash, [7; 20]);
    }

    /// Files an earlier build kept in `failed/` as refused or held go when
    /// the watch starts; nothing else there is touched.
    #[tokio::test]
    async fn refused_or_held_files_an_earlier_build_kept_go() {
        let t = T::new();
        std::fs::create_dir(t.dir().join(FAILED)).unwrap();
        for n in [
            "a.refused.torrent",
            "b.held-2.torrent",
            "c.malformed.torrent",
            "d.failed.torrent",
            "e.held.torrent.part",
            "f-held.torrent",
        ] {
            std::fs::write(t.dir().join(FAILED).join(n), b"x").unwrap();
        }
        let f = Fake::default();
        let h = std::sync::Arc::new(Holding::default());
        let mut w = t.holding(&h);
        let p = w.poll(&f).await;
        assert_eq!(p.removed, 2);
        assert_eq!(
            t.names(FAILED),
            [
                "c.malformed.torrent",
                "d.failed.torrent",
                "e.held.torrent.part",
                "f-held.torrent"
            ]
        );
    }

    /// A file in `added/` that the index doesn't have yet is read as
    /// intake reads it and recorded, so a hold removes it too; one that
    /// doesn't read stays.
    #[tokio::test]
    async fn older_copies_in_added_are_recorded() {
        let t = T::new();
        std::fs::create_dir(t.dir().join(ADDED)).unwrap();
        let body = tiny_torrent("Older");
        std::fs::write(t.dir().join(ADDED).join("old.torrent"), &body).unwrap();
        std::fs::write(t.dir().join(ADDED).join("junk.torrent"), b"not one").unwrap();
        let key = lodestar_pipeline::local_torrent::read(&body).unwrap().key.0;
        let f = Fake::default();
        let h = std::sync::Arc::new(Holding::default());
        let mut w = t.holding(&h);
        w.poll(&f).await;
        assert_eq!(indexed(&w), ["old.torrent"]);
        h.held.lock().unwrap().insert(key);
        h.changed.store(true, Ordering::SeqCst);
        let p = w.poll(&f).await;
        assert_eq!(p.removed, 1);
        assert_eq!(t.names(ADDED), ["junk.torrent"]);
    }

    /// A minimal single-file `.torrent` named `name`.
    fn tiny_torrent(name: &str) -> Vec<u8> {
        let mut b = format!("d4:infod6:lengthi100e4:name{}:{name}", name.len()).into_bytes();
        b.extend_from_slice(b"12:piece lengthi16384e6:pieces20:");
        b.extend_from_slice(&[4; 20]);
        b.extend_from_slice(b"ee");
        b
    }

    /// Only the file recorded is deleted: one replaced since, a link in
    /// its place, a second link to it, and anything outside the folder are
    /// left alone, and the entry dropped.
    #[cfg(unix)]
    #[tokio::test]
    async fn only_the_recorded_file_is_deleted() {
        let t = T::new();
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("target.torrent");
        std::fs::write(&target, b"theirs").unwrap();
        for k in 0..4u8 {
            t.put(&format!("f{k}.torrent"), &keyed(20 + k));
        }
        let f = Fake::default();
        let h = std::sync::Arc::new(Holding::default());
        let mut w = t.holding(&h);
        settle(&mut w, &f).await;
        let added = t.dir().join(ADDED);
        // Replaced by another file (a new inode).
        std::fs::remove_file(added.join("f0.torrent")).unwrap();
        std::fs::write(added.join("f0.torrent"), keyed(20)).unwrap();
        // A link in its place, to a file outside the folder.
        std::fs::remove_file(added.join("f1.torrent")).unwrap();
        std::os::unix::fs::symlink(&target, added.join("f1.torrent")).unwrap();
        // A second link to it, outside the folder.
        std::fs::hard_link(added.join("f2.torrent"), outside.path().join("second")).unwrap();
        for k in 0..4u8 {
            h.hold(20 + k);
        }
        let p = w.poll(&f).await;
        assert_eq!(p.removed, 1, "only f3");
        assert_eq!(t.names(ADDED), ["f0.torrent", "f1.torrent", "f2.torrent"]);
        assert_eq!(std::fs::read(&target).unwrap(), b"theirs");
        assert!(outside.path().join("second").is_file());
        assert!(indexed(&w).is_empty(), "entries dropped");
    }

    /// A removal logged and then pruned between two polls still reads as
    /// a change: the live index prunes what it has applied
    /// (X-reindex-log-prune), so no row of it is left to find.
    #[test]
    fn a_change_the_log_pruned_before_the_poll_still_counts() {
        use lodestar_store::reindex_prune::{LIVE, ReindexReaders};
        use lodestar_store::{Store, StoreConfig};
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("store.db");
        let store = Store::open(&db, StoreConfig::default()).unwrap();
        let log = |n: i64| {
            store
                .connection()
                .execute("INSERT INTO reindex_log (torrent_id) VALUES (?1)", [n])
                .unwrap();
        };
        let holds = StoreHolds::new(db.clone(), StoreConfig::default());
        log(1);
        assert!(holds.changed(), "the first entry");
        assert!(!holds.changed(), "nothing since");
        log(2);
        let readers = ReindexReaders::open(&db).unwrap();
        readers.set(LIVE, store.reindex_head().unwrap()).unwrap();
        assert_eq!(readers.prune(100).unwrap(), 2);
        assert_eq!(readers.entries().unwrap(), 0);
        assert!(holds.changed(), "an entry pruned before the poll");
        assert!(!holds.changed(), "nothing since");
    }

    /// Through the store itself: a copy goes within one poll of each kind
    /// of hold (the floor, a floor-marked list, a tombstone, quarantine),
    /// and a copy no hold covers stays.
    #[tokio::test]
    async fn every_kind_of_hold_in_the_store_removes_its_copy() {
        use lodestar_store::{
            Filtered, Held, NewSubscription, Refresh, Store, StoreConfig, WriteBatch,
        };
        for kind in ["floor", "list", "tombstone", "quarantine"] {
            let t = T::new();
            let db = t.data.path().join("store.db");
            let mut store = Store::open(&db, StoreConfig::default()).unwrap();
            t.put("held.torrent", &keyed(30));
            t.put("kept.torrent", &keyed(31));
            let f = Fake::default();
            let holds = std::sync::Arc::new(StoreHolds::new(db.clone(), StoreConfig::default()));
            let mut w = t.watcher(After::Move).with_holds(holds);
            settle(&mut w, &f).await;
            assert_eq!(t.names(ADDED), ["held.torrent", "kept.torrent"], "{kind}");
            let h = [30u8; 20];
            match kind {
                "floor" => store.add_cs_hashes(&[h], 1, 1).unwrap(),
                "list" => {
                    let id = store
                        .add_subscription(&NewSubscription {
                            url: "https://lists.invalid/floor",
                            name: "list",
                            kind: 0,
                            format: None,
                            action: 0,
                            floor: true,
                            interval_secs: 86_400,
                        })
                        .unwrap();
                    store
                        .record_refresh(
                            id,
                            1,
                            &Refresh::Updated {
                                data: &h,
                                entries: 1,
                                etag: None,
                                last_modified: None,
                            },
                        )
                        .unwrap();
                }
                "tombstone" => {
                    store.tombstone_from_worker(&[h], 1, 1).unwrap();
                }
                _ => {
                    let hashes = [h];
                    let filtered = [Filtered {
                        hashes: &hashes,
                        rule: "CS-2a",
                        action: 3,
                        held: Some(Held::Quarantine),
                        sealed: Some(b"x"),
                        evidence: b"",
                        at: 1,
                        expires_at: i64::MAX,
                        adult_hold: false,
                    }];
                    store
                        .write(&WriteBatch {
                            filtered: &filtered,
                            ..WriteBatch::default()
                        })
                        .unwrap();
                }
            }
            let p = w.poll(&f).await;
            assert_eq!(p.removed, 1, "{kind}");
            assert_eq!(t.names(ADDED), ["kept.torrent"], "{kind}");
        }
    }

    /// Past the index's cap a file accepted from the folder is deleted
    /// after import, as in delete mode, and that's logged once.
    #[tokio::test]
    async fn a_full_index_keeps_no_more_copies() {
        crate::test_log::install();
        let t = T::new();
        let f = Fake::default();
        let h = std::sync::Arc::new(Holding::default());
        let mut w = t.holding(&h);
        for k in 0..(index::MAX_ENTRIES + 2) as u8 {
            t.put(&format!("f{k:02}.torrent"), &keyed(40 + k));
        }
        polls_until(&mut w, &f, 12, |_| t.top().is_empty()).await;
        assert_eq!(t.names(ADDED).len(), index::MAX_ENTRIES);
        assert_eq!(indexed(&w).len(), index::MAX_ENTRIES);
        assert!(t.top().is_empty());
        let log = crate::test_log::text();
        assert_eq!(
            log.matches("event=\"watch.index_full\"").count(),
            1,
            "{log}"
        );
    }

    /// A minimal `.torrent` per `k`, each its own torrent.
    fn torrent_k(k: usize) -> Vec<u8> {
        tiny_torrent(&format!("Title {k:04}"))
    }

    /// Polls until `done`, at most `max` times.
    async fn polls_until<S: Sink>(
        w: &mut Watcher,
        f: &S,
        max: usize,
        mut done: impl FnMut(&Watcher) -> bool,
    ) {
        for _ in 0..max {
            if done(w) {
                return;
            }
            w.poll(f).await;
        }
        assert!(done(w), "not done in {max} polls");
    }

    /// The walk of `added/` goes past the first [`MAX_SCAN`] names: after a
    /// new start, a file past more than that many recorded ones is recorded
    /// too, and the walk then ends.
    #[tokio::test]
    async fn the_walk_of_added_reaches_every_file() {
        let t = T::new();
        std::fs::create_dir(t.dir().join(ADDED)).unwrap();
        let n = MAX_SCAN + 6;
        for k in 0..n {
            std::fs::write(
                t.dir().join(ADDED).join(format!("a{k:04}.torrent")),
                torrent_k(k),
            )
            .unwrap();
        }
        let f = Fake::default();
        let h = std::sync::Arc::new(Holding::default());
        let mut w = t.holding(&h);
        polls_until(&mut w, &f, 10, |w| w.recorded).await;
        assert_eq!(indexed(&w).len(), n);
        drop(w);
        std::fs::write(t.dir().join(ADDED).join("zz.torrent"), torrent_k(9_999)).unwrap();
        let mut again = t.holding(&h);
        polls_until(&mut again, &f, 10, |w| w.recorded).await;
        assert!(indexed(&again).contains(&"zz.torrent".to_owned()));
        assert_eq!(indexed(&again).len(), n + 1);
    }

    /// The walk of `failed/` goes past the first [`MAX_SCAN`] names too.
    #[tokio::test]
    async fn the_walk_of_failed_reaches_every_file() {
        let t = T::new();
        std::fs::create_dir(t.dir().join(FAILED)).unwrap();
        for k in 0..MAX_SCAN + 6 {
            std::fs::write(
                t.dir()
                    .join(FAILED)
                    .join(format!("a{k:04}.malformed.torrent")),
                b"x",
            )
            .unwrap();
        }
        std::fs::write(t.dir().join(FAILED).join("zz.refused.torrent"), b"x").unwrap();
        let f = Fake::default();
        let h = std::sync::Arc::new(Holding::default());
        let mut w = t.holding(&h);
        polls_until(&mut w, &f, 10, |w| w.cleared).await;
        assert!(!t.names(FAILED).contains(&"zz.refused.torrent".to_owned()));
        assert_eq!(t.names(FAILED).len(), MAX_SCAN + 6);
    }

    /// A file recorded from an earlier build, with a modification time
    /// before 1970, is still the file recorded when a hold covers it.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_recorded_file_with_an_old_time_still_matches() {
        let t = T::new();
        std::fs::create_dir(t.dir().join(ADDED)).unwrap();
        let body = torrent_k(1);
        let path = t.dir().join(ADDED).join("old.torrent");
        std::fs::write(&path, &body).unwrap();
        let old = rustix::fs::Timespec {
            tv_sec: -86_400 * 400,
            tv_nsec: 5,
        };
        rustix::fs::utimensat(
            rustix::fs::CWD,
            &path,
            &rustix::fs::Timestamps {
                last_access: old,
                last_modification: old,
            },
            rustix::fs::AtFlags::empty(),
        )
        .unwrap();
        let key = lodestar_pipeline::local_torrent::read(&body).unwrap().key.0;
        let f = Fake::default();
        let h = std::sync::Arc::new(Holding::default());
        let mut w = t.holding(&h);
        w.poll(&f).await;
        assert_eq!(indexed(&w), ["old.torrent"]);
        h.held.lock().unwrap().insert(key);
        h.changed.store(true, Ordering::SeqCst);
        assert_eq!(w.poll(&f).await.removed, 1);
        assert!(t.names(ADDED).is_empty());
    }

    /// Answers with each body's real info hash, as the pipeline does.
    #[derive(Default)]
    struct Parsing;

    impl Sink for Parsing {
        async fn submit(&self, body: Vec<u8>) -> Result<Outcome, Closed> {
            Ok(match lodestar_pipeline::local_torrent::read(&body) {
                Ok(l) => Outcome::Accepted {
                    key: l.key,
                    private: false,
                },
                Err(_) => Outcome::Malformed,
            })
        }
    }

    /// Through the store itself, with the torrents stored: a hold that
    /// removes one from the store has its copy go within one poll, though
    /// the index is larger than a quiet poll checks and the copy is past
    /// the next quiet check.
    #[tokio::test]
    async fn a_hold_the_store_logs_removes_its_copy_in_one_poll() {
        use lodestar_store::{NewSubscription, NewTorrent, Refresh, SourceId, Store, StoreConfig};
        // The holds that remove a stored torrent in their own write; a
        // worker's tombstone leaves that to the start-up sweep, and the
        // bounded check finds its copy.
        for kind in ["floor", "list"] {
            let t = T::new();
            let db = t.data.path().join("store.db");
            let mut store = Store::open(&db, StoreConfig::default()).unwrap();
            let n = CHECK_SLICE * 2 + 1;
            let mut keys = Vec::new();
            for k in 0..n {
                let body = torrent_k(k);
                let local = lodestar_pipeline::local_torrent::read(&body).unwrap();
                let info = lodestar_metainfo::Info::parse(&local.info_raw).unwrap();
                store
                    .insert(&[NewTorrent {
                        info: &info,
                        raw_info: Some(&local.info_raw),
                        discovered_at: 1,
                        metadata_at: 1,
                        extra_flags: 0,
                        source: SourceId::new(0).unwrap(),
                    }])
                    .unwrap();
                keys.push(local.key.0);
                t.put(&format!("f{k}.torrent"), &body);
            }
            let holds = std::sync::Arc::new(StoreHolds::new(db.clone(), StoreConfig::default()));
            let mut w = t.watcher(After::Move).with_holds(holds);
            settle(&mut w, &Parsing).await;
            // A quiet poll: the log read up to now.
            w.poll(&Parsing).await;
            let idx = w.index.as_ref().unwrap();
            let target = idx.entries()[(idx.next + CHECK_SLICE) % n].clone();
            let h = target.hash;
            match kind {
                "floor" => store.add_cs_hashes(&[h], 1, 1).unwrap(),
                "list" => {
                    let id = store
                        .add_subscription(&NewSubscription {
                            url: "https://lists.invalid/floor",
                            name: "list",
                            kind: 0,
                            format: None,
                            action: 0,
                            floor: true,
                            interval_secs: 86_400,
                        })
                        .unwrap();
                    store
                        .record_refresh(
                            id,
                            1,
                            &Refresh::Updated {
                                data: &h,
                                entries: 1,
                                etag: None,
                                last_modified: None,
                            },
                        )
                        .unwrap();
                }
                _ => unreachable!(),
            }
            let p = w.poll(&Parsing).await;
            assert_eq!(p.removed, 1, "{kind}");
            assert!(
                !t.names(ADDED)
                    .contains(&target.name.to_string_lossy().into_owned()),
                "{kind}"
            );
            assert_eq!(t.names(ADDED).len(), n - 1, "{kind}");
        }
    }

    /// A copy is given a plain name in `added/` and recorded under it, so
    /// a hold removes it too.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_copy_is_kept_under_a_plain_name_and_recorded() {
        let t = T::new();
        t.put("Some Title: Part 1.torrent", &keyed(60));
        t.put("What\u{1}If.torrent", &keyed(61));
        let f = Fake::default();
        let h = std::sync::Arc::new(Holding::default());
        let mut w = t.holding(&h);
        let p = settle(&mut w, &f).await;
        assert_eq!(p.added, 2);
        let want = ["Some Title: Part 1.torrent", "What_If.torrent"];
        assert_eq!(t.names(ADDED), want);
        assert_eq!(indexed(&w), want);
        assert!(t.top().is_empty());
        h.hold(60);
        h.hold(61);
        let p = w.poll(&f).await;
        assert_eq!(p.removed, 2);
        assert!(t.names(ADDED).is_empty());
    }

    /// A file put in `added/` under the name of a copy that has since gone
    /// takes that copy's place in the index, so a hold removes the new one.
    #[tokio::test]
    async fn a_reused_name_in_added_is_recorded_again() {
        let t = T::new();
        for k in 0..20u8 {
            t.put(&format!("f{k:02}.torrent"), &keyed(k));
        }
        let f = Fake::default();
        let h = std::sync::Arc::new(Holding::default());
        h.quiet.store(true, Ordering::SeqCst);
        let mut w = t.holding(&h);
        settle(&mut w, &f).await;
        assert_eq!(indexed(&w).len(), 20);
        let at = w
            .index
            .as_ref()
            .unwrap()
            .entries()
            .iter()
            .position(|e| e.name == "f15.torrent")
            .unwrap();
        w.index.as_mut().unwrap().next = (at + 20 - 10) % 20;
        std::fs::remove_file(t.dir().join(ADDED).join("f15.torrent")).unwrap();
        t.put("f15.torrent", &keyed(99));
        polls_until(&mut w, &f, 4, |_| t.top().is_empty()).await;
        assert!(t.names(ADDED).contains(&"f15.torrent".to_string()));
        h.hold(99);
        polls_until(&mut w, &f, 20, |_| {
            !t.names(ADDED).contains(&"f15.torrent".to_string())
        })
        .await;
        assert_eq!(t.names(ADDED).len(), 19);
    }

    /// A file an earlier build kept in `failed/` goes under any name the
    /// platform allows.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_leftover_named_with_any_allowed_character_goes() {
        let t = T::new();
        std::fs::create_dir(t.dir().join(FAILED)).unwrap();
        for n in ["Part: One.held.torrent", "What? <Two>.refused.torrent"] {
            std::fs::write(t.dir().join(FAILED).join(n), b"x").unwrap();
        }
        let f = Fake::default();
        let h = std::sync::Arc::new(Holding::default());
        let mut w = t.holding(&h);
        let p = w.poll(&f).await;
        assert_eq!(p.removed, 2);
        assert!(t.names(FAILED).is_empty());
        assert!(w.cleared);
    }

    /// `failed/` counts as cleared only after a whole pass in which no
    /// delete failed, in whichever batch; a pass with one is walked again.
    #[test]
    fn failed_is_cleared_only_by_a_pass_without_errors() {
        let t = T::new();
        let mut w = t.watcher(After::Move);
        let at = |s: &str| Some(OsString::from(s));
        for (pass, want) in [
            (vec![(1, at("m"), false), (0, None, true)], false),
            (vec![(0, at("m"), false), (2, None, true)], false),
            (vec![(0, at("m"), false), (0, None, true)], true),
        ] {
            w.cleared = false;
            for (errors, next, last) in pass {
                assert!(!w.cleared);
                w.cleared_batch(errors, next, last);
            }
            assert_eq!(w.cleared, want);
            assert_eq!(w.clear_after, None);
        }
    }

    /// A file an earlier build kept in `failed/` goes whatever characters
    /// its name has.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_leftover_named_with_a_control_character_goes() {
        let t = T::new();
        std::fs::create_dir(t.dir().join(FAILED)).unwrap();
        std::fs::write(t.dir().join(FAILED).join("Part\u{1}One.held.torrent"), b"x").unwrap();
        let f = Fake::default();
        let h = std::sync::Arc::new(Holding::default());
        let mut w = t.holding(&h);
        let p = w.poll(&f).await;
        assert_eq!(p.removed, 1);
        assert!(t.names(FAILED).is_empty());
        assert!(w.cleared);
    }

    #[test]
    fn one_name_is_one_component() {
        assert!(one_name(OsStr::new("a.held.torrent")));
        for bad in ["", ".", "..", "a/b.held.torrent", "/a.held.torrent", "a\0b"] {
            assert!(!one_name(OsStr::new(bad)), "{bad:?}");
        }
    }

    /// A delete is asked only for one plain name: a path reaching into a
    /// folder below is left alone, though the file there matches.
    #[test]
    fn a_copy_is_removed_only_by_a_plain_name() {
        let t = T::new();
        let below = t.dir().join(FAILED).join("a");
        std::fs::create_dir_all(&below).unwrap();
        std::fs::write(below.join("b.held.torrent"), b"x").unwrap();
        let name = Path::new("a").join("b.held.torrent").into_os_string();
        assert!(!index::plain_name(&name));
        let f = Folder::open(t.dir(), t.data.path()).unwrap();
        let (ident, _) = f.ident_in(FAILED, &name).unwrap();
        assert!(matches!(
            f.remove_copy(FAILED, &name, ident),
            Removal::Other
        ));
        assert!(below.join("b.held.torrent").is_file());
    }
}
