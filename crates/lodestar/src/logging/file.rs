//! The log file (§12.1): `<folder>/lodestar.jsonl`, rotated by size (and
//! by age, so no file outlives the maximum age by much), rotated files
//! gzip-compressed, at most so many kept, none older than the maximum age,
//! and the folder never over its total cap.
//!
//! - **Writers never wait on compression.** Rotating is two renames' worth
//!   of work under the caller's lock; compressing and pruning run on one
//!   background thread.
//! - **A failed rotation stops the current file at its size** (lines
//!   past it are dropped and counted, so the folder stays within its cap),
//!   and is retried a minute later.
//! - **Disk full** is reported to the caller, which stops file logging.
//! - **The details index** (`index.json` beside the files) says which files
//!   were written while an identifying kind or an opt-in was on, so B-log2
//!   can badge them and delete "only those with details".

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};

use super::files::INDEX_MAX;
use super::format::Stamp;
use super::names::{LogName, open_regular};
use super::state::FileConfig;

/// The current file's name.
pub const CURRENT: &str = "lodestar.jsonl";
/// The details index's name.
pub const INDEX: &str = "index.json";
/// A file whose presence in the folder makes the next compression panic.
#[cfg(test)]
const PANIC_ON_COMPRESS: &str = "panic-on-compress";
/// A file whose presence in the folder makes the next deletion panic.
#[cfg(test)]
const PANIC_ON_DELETE: &str = "panic-on-delete";
/// While this file is in the folder, a deletion's job waits after its
/// prune, before it releases its set-aside file.
#[cfg(test)]
const PAUSE_BEFORE_RELEASE: &str = "pause-before-release";
/// How long after a failed rotation the next one is tried.
const ROTATION_RETRY: Duration = Duration::from_secs(60);

/// What a file was written under.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Flags {
    /// An identifying kind or an opt-in was on: "contains torrent details".
    pub details: bool,
    /// An opt-in was on: never in diagnostics downloads.
    pub opt_in: bool,
}

impl Flags {
    fn union(self, o: Flags) -> Flags {
        Flags {
            details: self.details || o.details,
            opt_in: self.opt_in || o.opt_in,
        }
    }
}

/// `index.json`: the files with a flag set, by name. The API reads it
/// apart from this, as untrusted input (`files.rs`).
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Index {
    pub files: BTreeMap<String, Flags>,
    /// When the run writing here was last alive (Unix seconds).
    #[serde(default)]
    pub alive_at: i64,
    /// Lodestar made this folder and restricted its ACL (Windows). A hint
    /// only: whether a folder is private is its owner's and DACL's to say
    /// (`windows::acl::log_folder`), since anyone who can write here could
    /// plant `true`. A rebuilt index doesn't know (`None`), and `false` is
    /// never written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restricted: Option<bool>,
    #[serde(skip)]
    path: PathBuf,
}

impl Index {
    /// The folder's index. One that exists but can't be read is rebuilt
    /// failing closed: every log file in the folder has details and an
    /// opt-in, so the next save never drops a badge it can't vouch for.
    pub(super) fn load(dir: &Path) -> Index {
        let path = dir.join(INDEX);
        // Read as the writer reads every file here ([`open_own`]), and at
        // most `INDEX_MAX` bytes: anything else counts as unreadable.
        let read = match open_own(&path) {
            Ok(f) => {
                let mut b = Vec::new();
                match f.take(INDEX_MAX + 1).read_to_end(&mut b) {
                    Ok(n) if n as u64 <= INDEX_MAX => serde_json::from_slice::<Index>(&b).ok(),
                    _ => None,
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Some(Index::default()),
            Err(_) => None,
        };
        let mut index = match read {
            Some(i) => i,
            None => {
                let mut i = Index::default();
                let all = Flags {
                    details: true,
                    opt_in: true,
                };
                for e in fs::read_dir(dir)
                    .into_iter()
                    .flatten()
                    .filter_map(Result::ok)
                {
                    if let Some(name) = e.file_name().to_str().and_then(LogName::parse) {
                        i.files.insert(name.file_name(), all);
                    }
                }
                i
            }
        };
        index.path = path;
        index
    }

    /// A file's flags, with those of its `.jsonl`/`.gz` other self.
    pub(super) fn flags(&self, name: &LogName) -> Flags {
        let get = |n: &LogName| self.files.get(&n.file_name()).copied().unwrap_or_default();
        match name.sibling() {
            Some(other) => get(name).union(get(&other)),
            None => get(name),
        }
    }

    /// Gives `to` the flags of `from` too, before a file moves from one
    /// name to the other: no reader ever sees the file under a name
    /// without them.
    fn copy(&mut self, from: &str, to: &str) -> io::Result<()> {
        match self.files.get(from).copied() {
            Some(f) => self.set(to, f),
            None => Ok(()),
        }
    }

    fn save(&self) -> io::Result<()> {
        let tmp = self.path.with_extension("json.part");
        create_new(&tmp)?.write_all(&serde_json::to_vec(self).expect("an index serializes"))?;
        fs::rename(&tmp, &self.path)
    }

    fn set(&mut self, name: &str, flags: Flags) -> io::Result<()> {
        let old = self.files.get(name).copied().unwrap_or_default();
        let new = old.union(flags);
        if new == old {
            return Ok(());
        }
        self.files.insert(name.to_string(), new);
        self.save()
    }

    pub(super) fn remove(&mut self, name: &str) -> io::Result<()> {
        match self.files.remove(name) {
            Some(_) => self.save(),
            None => Ok(()),
        }
    }
}

/// Why a line wasn't written.
#[derive(Debug)]
pub enum WriteError {
    /// No space (or quota) left: file logging should stop.
    DiskFull,
    /// The current file reached its limit and can't rotate yet (a
    /// rotation failed, or the last rotated file is still compressing);
    /// `first` the first line refused; `rotation` the rotation that just
    /// failed, if this write tried one.
    OverCap {
        first: bool,
        rotation: Option<io::Error>,
    },
    Other(io::Error),
}

/// Why lines were refused at the current file's limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dropped {
    /// A rotation failed; the next is tried after [`ROTATION_RETRY`].
    RotationFailed,
    /// The last rotated file is still compressing.
    Compressing,
    /// The current file was set aside for a deletion that hasn't run yet.
    Deleting,
}

impl Dropped {
    pub const fn name(self) -> &'static str {
        match self {
            Dropped::RotationFailed => "rotation_failed",
            Dropped::Compressing => "compressing",
            Dropped::Deleting => "deleting",
        }
    }
}

pub fn disk_full(e: &io::Error) -> bool {
    if e.kind() == io::ErrorKind::StorageFull || e.kind() == io::ErrorKind::QuotaExceeded {
        return true;
    }
    // ENOSPC and EDQUOT; ERROR_HANDLE_DISK_FULL and ERROR_DISK_FULL.
    #[cfg(unix)]
    let codes = [28, 122];
    #[cfg(windows)]
    let codes = [39, 112];
    #[cfg(not(any(unix, windows)))]
    let codes: [i32; 0] = [];
    e.raw_os_error().is_some_and(|c| codes.contains(&c))
}

pub(super) enum Job {
    /// Counted in the writer's compression count until the job value is dropped:
    /// run, failed, panicked, or never received.
    Compress(String, FileConfig, Counted),
    Prune(FileConfig),
    /// Deletes these files (and each one's `.gz`, should a compression
    /// have finished meanwhile), the `.part` leftovers, and their index
    /// entries, in turn with compression and pruning.
    Delete {
        dir: PathBuf,
        names: Vec<LogName>,
        take: Take,
        reply: mpsc::Sender<Deleted>,
        /// The writer's current file set aside for this deletion: released
        /// once the deletion and a prune ran, whether or not the file went.
        aside: Option<Aside>,
    },
    #[cfg(test)]
    Barrier(mpsc::Sender<()>),
    /// Holds the thread until the sender sends or is dropped (30 s at
    /// most), so a test can queue jobs behind it.
    #[cfg(test)]
    Hold(mpsc::Receiver<()>),
}

/// The background thread that compresses and prunes.
#[derive(Debug)]
struct Worker {
    tx: mpsc::Sender<Job>,
    /// Compressions sent and not yet finished, by any path: while one is,
    /// the writer doesn't rotate (LOGSET-02), since the folder's cap holds
    /// room for one rotated file's `.part` and one current file, not more.
    compressing: Arc<AtomicUsize>,
    /// Deletions of a set-aside current file not yet run (and pruned
    /// after), counted the same way.
    deleting: Arc<AtomicUsize>,
}

/// The writer's current file set aside for a deletion: counted in the
/// writer's deletion count until dropped, with the limits for the prune
/// after the deletion.
#[derive(Debug)]
pub(super) struct Aside {
    _counted: Counted,
    cfg: FileConfig,
}

/// One compression in the busy count, counted as finished when dropped:
/// when its job ran, failed or panicked, and when it was never received
/// (the worker gone), so the count never sticks.
#[derive(Debug)]
pub(super) struct Counted(Arc<AtomicUsize>);

impl Counted {
    fn new(count: &Arc<AtomicUsize>) -> Counted {
        count.fetch_add(1, Ordering::AcqRel);
        Counted(count.clone())
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

impl Worker {
    fn start(index: Arc<Mutex<Index>>) -> Worker {
        let (tx, rx) = mpsc::channel::<Job>();
        let compressing = Arc::new(AtomicUsize::new(0));
        let deleting = Arc::new(AtomicUsize::new(0));
        let spawned = std::thread::Builder::new()
            .name("log-rotate".into())
            .spawn(move || {
                for job in rx {
                    // A panic in one job is that job's failure, never the
                    // thread's: the jobs behind it still run and finish.
                    let run = std::panic::AssertUnwindSafe(|| match job {
                        // Pruned even when compressing failed: the cap holds
                        // either way.
                        // A compression that panics is a failed one: the
                        // prune after it still runs, before the writer may
                        // rotate again.
                        Job::Compress(name, cfg, counted) => {
                            let compressed =
                                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                    #[cfg(test)]
                                    if cfg.dir.join(PANIC_ON_COMPRESS).exists() {
                                        panic!("compression refused by the test");
                                    }
                                    compress_within(&cfg, &name, &index)
                                }))
                                .unwrap_or_else(|_| {
                                    Err(io::Error::other("a log compression panicked"))
                                });
                            let pruned = prune(&cfg, &index, SystemTime::now()).map(drop);
                            drop(counted);
                            compressed.and(pruned)
                        }
                        Job::Prune(cfg) => prune(&cfg, &index, SystemTime::now()).map(drop),
                        Job::Delete {
                            dir,
                            names,
                            take,
                            reply,
                            aside,
                        } => {
                            // A deletion that panics answers nothing (the
                            // caller sees the worker end) but still prunes
                            // before the set-aside file is released.
                            let deleted =
                                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                    #[cfg(test)]
                                    if dir.join(PANIC_ON_DELETE).exists() {
                                        panic!("deletion refused by the test");
                                    }
                                    delete(&dir, &names, &take, &index)
                                }));
                            if let Ok(done) = deleted {
                                let _ = reply.send(done);
                            }
                            // A set-aside file the deletion couldn't remove
                            // (another program holds it) is an ordinary
                            // rotated file from here: counted, and pruned,
                            // before the writer may rotate again.
                            let pruned = match &aside {
                                Some(aside) => {
                                    prune(&aside.cfg, &index, SystemTime::now()).map(drop)
                                }
                                None => Ok(()),
                            };
                            #[cfg(test)]
                            if let Some(aside) = &aside {
                                let pause = aside.cfg.dir.join(PAUSE_BEFORE_RELEASE);
                                let until = Instant::now() + Duration::from_secs(30);
                                while pause.exists() && Instant::now() < until {
                                    std::thread::sleep(Duration::from_millis(5));
                                }
                            }
                            drop(aside);
                            pruned
                        }
                        #[cfg(test)]
                        Job::Barrier(done) => {
                            let _ = done.send(());
                            Ok(())
                        }
                        #[cfg(test)]
                        Job::Hold(until) => {
                            let _ = until.recv_timeout(Duration::from_secs(30));
                            Ok(())
                        }
                    });
                    let result = std::panic::catch_unwind(run)
                        .unwrap_or_else(|_| Err(io::Error::other("a log cleanup job panicked")));
                    if let Err(e) = result {
                        lodestar_log::log_event!(
                            super::events::LOGGING_CLEANUP_FAILED,
                            error = lodestar_log::Error::io(&e)
                        );
                    }
                }
            });
        if spawned.is_err() {
            // No thread: rotated files stay uncompressed until a later
            // start compresses them; nothing is lost.
            let (tx, _) = mpsc::channel();
            return Worker {
                tx,
                compressing,
                deleting,
            };
        }
        Worker {
            tx,
            compressing,
            deleting,
        }
    }

    fn send(&self, job: Job) {
        let _ = self.tx.send(job);
    }

    /// Sends a compression, counted until it finishes (or isn't sent).
    fn compress(&self, name: String, cfg: FileConfig) {
        // Unsent, the job (and its count) is dropped at once.
        let _ = self
            .tx
            .send(Job::Compress(name, cfg, Counted::new(&self.compressing)));
    }

    fn compressing(&self) -> bool {
        self.compressing.load(Ordering::Acquire) > 0
    }

    fn deleting(&self) -> bool {
        self.deleting.load(Ordering::Acquire) > 0
    }
}

/// What a deletion did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Deleted {
    pub deleted: u64,
    pub bytes: u64,
    /// Name and reason: `not_a_regular_file` or `failed`.
    pub skipped: Vec<(String, &'static str)>,
}

/// What a deletion takes beyond the names it's given, chosen when the
/// job runs, from the folder and the index as they are then.
#[derive(Debug, Clone)]
pub(super) enum Take {
    /// "All": every rotated file not newer than `upto` (every one,
    /// without), so a rotation between the listing and the job leaves
    /// nothing older behind.
    All { upto: Option<LogName> },
    /// "Details": every rotated file whose flags (with its other self's)
    /// say details or an opt-in, so a file whose badge moved with it
    /// since the listing is still taken.
    Details,
}

/// Deletes `names` in `dir` (each one's `.gz` too), and what `take`
/// takes, never following a link: one is skipped and reported. Then the
/// `.part` leftovers, and the names' index entries.
pub(super) fn delete(dir: &Path, names: &[LogName], take: &Take, index: &Mutex<Index>) -> Deleted {
    let mut out = Deleted::default();
    let mut names = names.to_vec();
    if let Ok(entries) = fs::read_dir(dir) {
        for e in entries.filter_map(Result::ok) {
            let Some(name) = e.file_name().to_str().and_then(LogName::parse) else {
                continue;
            };
            let taken = match (&name, take) {
                (LogName::Current, _) => false,
                (_, Take::All { upto: None }) => true,
                (n, Take::All { upto: Some(upto) }) => {
                    LogName::newest_first(n, upto) != std::cmp::Ordering::Less
                }
                (n, Take::Details) => {
                    let f = lock(index).flags(n);
                    f.details || f.opt_in
                }
            };
            if taken && !names.contains(&name) {
                names.push(name);
            }
        }
    }
    for name in &names {
        for n in std::iter::once(name.clone()).chain(name.compressed()) {
            let file = n.file_name();
            let path = n.path(dir);
            let meta = match fs::symlink_metadata(&path) {
                Ok(m) => m,
                Err(_) => continue,
            };
            if !meta.file_type().is_file() {
                out.skipped.push((file, "not_a_regular_file"));
                continue;
            }
            match fs::remove_file(&path) {
                Ok(()) => {
                    out.deleted += 1;
                    out.bytes += meta.len();
                    let _ = lock(index).remove(&file);
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(_) => out.skipped.push((file, "failed")),
            }
        }
    }
    if let Ok(entries) = fs::read_dir(dir) {
        for e in entries.filter_map(Result::ok) {
            let name = e.file_name().to_string_lossy().into_owned();
            // Not `index.json.part`: the index's own save owns it.
            let leftover = name.starts_with("lodestar-") && name.ends_with(".part");
            if leftover && e.file_type().is_ok_and(|t| t.is_file()) {
                let _ = fs::remove_file(e.path());
            }
        }
    }
    out
}

/// The rotate worker and the index, for jobs from outside the writer.
#[derive(Debug, Clone)]
pub(super) struct Jobs {
    tx: mpsc::Sender<Job>,
    pub dir: PathBuf,
    /// The writer's own index, so a change from outside it isn't undone
    /// by its next save.
    pub index: Arc<Mutex<Index>>,
}

impl Jobs {
    /// Runs a deletion on the worker and waits for it, however long the
    /// compressions queued before it take: it never runs beside them.
    /// `Err(None)`: there's no worker, so the deletion may run elsewhere.
    /// `Err(Some(_))`: the worker took the job and ended without an answer.
    pub fn delete(
        &self,
        names: Vec<LogName>,
        take: Take,
        aside: Option<Aside>,
    ) -> Result<Deleted, Option<io::Error>> {
        let (reply, rx) = mpsc::channel();
        self.tx
            .send(Job::Delete {
                dir: self.dir.clone(),
                names,
                take,
                reply,
                aside,
            })
            .map_err(|_| None)?;
        rx.recv()
            .map_err(|_| Some(io::Error::other("the log deletion failed")))
    }
}

/// The current log file and its rotation.
#[derive(Debug)]
pub struct FileSink {
    cfg: FileConfig,
    path: PathBuf,
    file: File,
    size: u64,
    opened: SystemTime,
    index: Arc<Mutex<Index>>,
    /// What the current file was written under, as the index has it.
    flags: Flags,
    worker: Worker,
    /// No rotation before this, after one failed.
    retry_at: Option<Instant>,
    /// The index's `alive_at` when this opened: the previous run's.
    last_alive: i64,
    /// The folder isn't Lodestar's own and isn't private.
    pub shared: bool,
    /// Lines refused since the last one written, and why the last was.
    dropped: u64,
    dropped_why: Dropped,
    /// The count of a run of refused lines, once writing resumed.
    resumed: Option<(u64, Dropped)>,
    /// The size of the file this sink last rotated, which takes room in
    /// the folder until its compression ends.
    rotated_len: u64,
    /// The size of the current file last set aside for a deletion, while
    /// that deletion is pending: it holds room the cap kept for the
    /// current file.
    aside_len: u64,
    #[cfg(test)]
    pub fail_rotation: bool,
    /// Every write fails as with a full disk.
    #[cfg(test)]
    pub full: bool,
}

/// Log files are the owner's only (0600 on Unix): with an identifying
/// kind or an opt-in on, they hold torrent details.
pub(super) fn private(o: &mut OpenOptions) -> &mut OpenOptions {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // Never through a symlink someone planted in the folder.
        o.mode(0o600)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
    }
    o
}

/// Creates `path` as a new private file, after removing a leftover of
/// that name: never a file that was there already, whoever made it.
fn create_new(path: &Path) -> io::Result<File> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    private(OpenOptions::new().write(true).create_new(true)).open(path)
}

/// Opens a file in the logs folder for the writer to read: as
/// [`open_regular`] (no link, no FIFO, a regular file only), and on Unix
/// only a file of Lodestar's own user with no other name (one link).
fn open_own(path: &Path) -> io::Result<File> {
    let f = open_regular(path)?;
    check_own(&f)?;
    Ok(f)
}

/// Fails unless `file` is a regular file and, on Unix, Lodestar's own
/// user's with one name (one link).
fn check_own(file: &File) -> io::Result<()> {
    let m = file.metadata()?;
    if !m.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if m.uid() != rustix::process::geteuid().as_raw() || m.nlink() != 1 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "not a file of Lodestar's own",
            ));
        }
    }
    Ok(())
}

/// The file's mode 0600 whatever it was created with (an older file, a
/// wider umask).
fn tighten(file: &File) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if file.metadata()?.permissions().mode() & 0o077 != 0 {
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
    }
    let _ = file;
    Ok(())
}

/// How private the logs folder is, once checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Folder {
    /// Lodestar's own and 0700 (or restricted by ACL on Windows).
    Private,
    /// Another account's: left as it is, with a warning.
    Shared,
}

/// Makes the folder (0700), tightens it when it's Lodestar's own, and
/// refuses another account's folder that anyone can write to, sticky bit
/// or not.
fn folder(dir: &Path) -> io::Result<Folder> {
    // Whether Lodestar made the folder just now, from the creation itself
    // (a check before it could miss one planted in between).
    #[cfg(windows)]
    let existed = {
        if let Some(parent) = dir.parent() {
            fs::create_dir_all(parent)?;
        }
        match fs::create_dir(dir) {
            Ok(()) => false,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => true,
            Err(e) => return Err(e),
        }
    };
    #[cfg(not(windows))]
    {
        let mut dirs = fs::DirBuilder::new();
        dirs.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut dirs, 0o700);
        dirs.create(dir)?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let meta = fs::metadata(dir)?;
        let mode = meta.mode();
        if meta.uid() == rustix::process::geteuid().as_raw() {
            if mode & 0o077 != 0 {
                fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
            }
            return Ok(Folder::Private);
        }
        others_folder(mode)
    }
    #[cfg(windows)]
    {
        // As on Unix, an existing folder keeps its ACL: restricting a
        // chosen `D:\Downloads` would take Users' access to everything in
        // it. Its owner and DACL say whether it's private, never the
        // index's `restricted` hint, which anyone who can write here could
        // plant, and which a corrupt index loses.
        if existed {
            return Ok(match crate::windows::acl::log_folder(dir) {
                Ok(()) => Folder::Private,
                Err(_) => Folder::Shared,
            });
        }
        // A folder Lodestar just made holds the first-run setup token:
        // only its owner, SYSTEM and Administrators may read it. Failing
        // that, file logging stays off, and a service operator, who sees no
        // console, finds the reason beside the service's own.
        if let Err(e) = lodestar_integrations::secret::restrict_dir_acl(dir) {
            // Removed again (it's empty), so the next start doesn't take
            // it for an existing folder and log into it unrestricted.
            let _ = fs::remove_dir(dir);
            service_log(&format!(
                "file logging is off: the new logs folder's access couldn't be restricted ({e})"
            ));
            return Err(e);
        }
        let mut index = Index::load(dir);
        index.restricted = Some(true);
        index.save()?;
        Ok(Folder::Private)
    }
    #[cfg(not(any(unix, windows)))]
    Ok(Folder::Shared)
}

/// The decision for an existing logs folder another account owns, with
/// permission bits `mode`: refused when anyone can write to it (sticky
/// bit or not), private when only its owner has access, else shared.
#[cfg(unix)]
fn others_folder(mode: u32) -> io::Result<Folder> {
    if mode & 0o002 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "the logs folder is writable by anyone",
        ));
    }
    Ok(if mode & 0o077 == 0 {
        Folder::Private
    } else {
        Folder::Shared
    })
}

/// Appends a line to `%SystemRoot%\Temp\lodestar-service.log`, where the
/// Windows service and its installer write the reasons a service operator
/// needs, never through a planted link (`windows::temp_log`). The line
/// names no path.
#[cfg(windows)]
fn service_log(why: &str) {
    let _ = crate::windows::temp_log::append("logging", why);
}

fn last_byte(path: &Path) -> io::Result<Option<u8>> {
    use std::io::{Seek, SeekFrom};
    let mut f = open_own(path)?;
    if f.seek(SeekFrom::End(0))? == 0 {
        return Ok(None);
    }
    f.seek(SeekFrom::End(-1))?;
    let mut b = [0u8; 1];
    f.read_exact(&mut b)?;
    Ok(Some(b[0]))
}

/// Opens (or creates) the current file for appending, as [`check_own`]
/// requires it. On Unix the open doesn't wait on a FIFO (non-blocking),
/// which the check then refuses; the file is made blocking once checked.
fn open_append(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    private(options.create(true).append(true));
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(
            (rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32,
        );
    }
    let file = options.open(path)?;
    check_own(&file)?;
    // Blocking again for the writes, once it's known to be a regular file.
    #[cfg(unix)]
    {
        use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
        fcntl_setfl(&file, fcntl_getfl(&file)? - OFlags::NONBLOCK)?;
    }
    tighten(&file)?;
    Ok(file)
}

impl FileSink {
    /// Opens (or creates) the current file in `cfg.dir`, compresses
    /// rotated files a previous run left uncompressed, and prunes.
    pub fn open(cfg: FileConfig) -> io::Result<FileSink> {
        let shared = folder(&cfg.dir)? == Folder::Shared;
        let path = cfg.dir.join(CURRENT);
        let index = Arc::new(Mutex::new(Index::load(&cfg.dir)));
        let worker = Worker::start(index.clone());
        let file = open_append(&path)?;
        let meta = file.metadata()?;
        let flags = lock(&index).files.get(CURRENT).copied().unwrap_or_default();
        let last_alive = lock(&index).alive_at;
        let mut sink = FileSink {
            path,
            size: meta.len(),
            opened: SystemTime::now(),
            file,
            index,
            flags,
            worker,
            retry_at: None,
            last_alive,
            shared,
            dropped: 0,
            dropped_why: Dropped::RotationFailed,
            resumed: None,
            rotated_len: 0,
            aside_len: 0,
            cfg,
            #[cfg(test)]
            fail_rotation: false,
            #[cfg(test)]
            full: false,
        };
        // A line a full disk cut short last time ends here, so the next
        // starts on its own.
        if sink.size > 0 && last_byte(&sink.path)? != Some(b'\n') {
            sink.file.write_all(b"\n")?;
            sink.size += 1;
        }
        for name in rotated(&sink.cfg.dir)? {
            if name.ends_with(".jsonl") {
                sink.worker.compress(name, sink.cfg.clone());
            }
        }
        // A file left from long ago starts its own rotated file.
        let old = meta.modified().ok().and_then(|m| m.elapsed().ok());
        if sink.size > 0 && old.is_some_and(|age| age.as_secs() >= sink.cfg.max_age_secs) {
            let _ = sink.rotate();
        }
        sink.worker.send(Job::Prune(sink.cfg.clone()));
        Ok(sink)
    }

    pub(super) fn jobs(&self) -> Jobs {
        Jobs {
            tx: self.worker.tx.clone(),
            dir: self.cfg.dir.clone(),
            index: self.index.clone(),
        }
    }

    /// The previous run's last heartbeat (0 unknown).
    pub fn last_alive(&self) -> i64 {
        self.last_alive
    }

    /// Notes in the index that this run is alive at `now`.
    pub fn alive(&mut self, now: i64) {
        let mut index = lock(&self.index);
        if index.alive_at != now {
            index.alive_at = now;
            let _ = index.save();
        }
    }

    /// New size, count, age and cap limits (the folder stays until a
    /// restart), applied at the next write and prune.
    pub fn set_limits(&mut self, cfg: &FileConfig) {
        let cfg = FileConfig {
            dir: self.cfg.dir.clone(),
            ..cfg.clone()
        };
        if cfg != self.cfg {
            self.cfg = cfg;
            self.worker.send(Job::Prune(self.cfg.clone()));
        }
    }

    /// Appends one line (a newline is added). A rotation failure is
    /// returned beside a successful write: the line went to the current
    /// file.
    pub fn write(&mut self, line: &str, flags: Flags) -> Result<Option<io::Error>, WriteError> {
        let len = line.len() as u64 + 1;
        let mut rotation = None;
        if !self.worker.deleting() {
            self.aside_len = 0;
        }
        // Not while a compression or a deletion is pending: the folder
        // holds room for one more file, not two.
        let pending = self.worker.compressing() || self.worker.deleting();
        if self.due(len)
            && !pending
            && let Err(e) = self.rotate()
        {
            self.retry_at = Some(Instant::now() + ROTATION_RETRY);
            rotation = Some(e);
        }
        // Read again: a rotation just now queued its compression.
        let (compressing, deleting) = (self.worker.compressing(), self.worker.deleting());
        let busy = compressing || deleting;
        // The current file never passes its limit, which is what a prune
        // holds room for (LOGSET-02): lines that can't go in a new file yet
        // are refused and counted. (A line longer than the limit still
        // goes in an empty file when nothing else is pending: one line,
        // which the next prune counts.)
        if (self.size > 0 || busy) && self.size + len > self.limit() {
            let first = self.dropped == 0;
            self.dropped += 1;
            self.dropped_why = if deleting {
                Dropped::Deleting
            } else if compressing {
                Dropped::Compressing
            } else {
                Dropped::RotationFailed
            };
            return Err(WriteError::OverCap { first, rotation });
        }
        #[cfg(test)]
        if self.full {
            return Err(WriteError::DiskFull);
        }
        if (flags.details && !self.flags.details) || (flags.opt_in && !self.flags.opt_in) {
            self.flags = self.flags.union(flags);
            // Best effort: a lost index entry only loses a badge.
            let _ = lock(&self.index).set(CURRENT, self.flags);
        }
        let mut buf = Vec::with_capacity(line.len() + 1);
        buf.extend_from_slice(line.as_bytes());
        buf.push(b'\n');
        match self.file.write_all(&buf) {
            Ok(()) => {
                self.size += len;
                if self.dropped > 0 {
                    self.resumed = Some((std::mem::take(&mut self.dropped), self.dropped_why));
                }
                Ok(rotation)
            }
            Err(e) if disk_full(&e) => Err(WriteError::DiskFull),
            Err(e) => Err(WriteError::Other(e)),
        }
    }

    /// The current file's limit: its size, less what's pending in the room
    /// a prune held for it. While a compression is pending, the file being
    /// compressed takes part of the total (under two files' size, part of
    /// the current file's room); while deletions are pending, the files
    /// set aside for them take part of the current file's room.
    fn limit(&self) -> u64 {
        let rotated = match self.worker.compressing() {
            true => self.rotated_len,
            false => 0,
        };
        let aside = match self.worker.deleting() {
            true => self.aside_len,
            false => 0,
        };
        self.cfg
            .size
            .min(self.cfg.total.saturating_sub(rotated))
            .saturating_sub(aside)
    }

    fn due(&self, len: u64) -> bool {
        if self.retry_at.is_some_and(|t| Instant::now() < t) || self.size == 0 {
            return false;
        }
        let too_old = self
            .opened
            .elapsed()
            .is_ok_and(|age| age.as_secs() >= self.cfg.max_age_secs);
        self.size + len > self.cfg.size || too_old
    }

    /// How many lines were refused before the last one written, and why,
    /// once: for the line that says so.
    pub fn take_dropped(&mut self) -> Option<(u64, Dropped)> {
        self.resumed.take()
    }

    /// Lines refused and not yet reported, whether or not writing resumed:
    /// for when the file stops, is turned off or the app stops. A run with
    /// more than one cause reports the last.
    pub fn take_pending_dropped(&mut self) -> Option<(u64, Dropped)> {
        let pending =
            (self.dropped > 0).then(|| (std::mem::take(&mut self.dropped), self.dropped_why));
        self.resumed.take().or(pending)
    }

    /// Renames the current file to `lodestar-<time>.jsonl`, starts a new
    /// one, and hands the old one to the background thread. Returns the
    /// rotated name.
    pub fn rotate(&mut self) -> io::Result<String> {
        self.rotate_then(true)
    }

    /// Rotates for a deletion: the rotated file isn't compressed, since
    /// the deletion queued behind it takes it. The [`Aside`] goes with that
    /// deletion ([`Jobs::delete`]); until it's dropped, the file doesn't
    /// rotate again.
    pub(super) fn rotate_to_delete(&mut self) -> io::Result<(String, Aside)> {
        // Counted first: no write in between sees the file as gone.
        let aside = Aside {
            _counted: Counted::new(&self.worker.deleting),
            cfg: self.cfg.clone(),
        };
        self.rotate_then(false).map(|name| (name, aside))
    }

    fn rotate_then(&mut self, compress: bool) -> io::Result<String> {
        #[cfg(test)]
        if self.fail_rotation {
            return Err(io::Error::other("rotation refused by the test"));
        }
        let name = rotated_name(&self.cfg.dir);
        let to = self.cfg.dir.join(&name);
        // Its badge goes first, so it's never under a name without one.
        let _ = lock(&self.index).copy(CURRENT, &name);
        #[cfg(test)]
        before_rename(&self.cfg.dir, &name);
        if let Err(e) = fs::rename(&self.path, &to) {
            let _ = lock(&self.index).remove(&name);
            return Err(e);
        }
        match open_append(&self.path) {
            Ok(f) => self.file = f,
            Err(e) => {
                // Put it back, so lines go on in the current file and a
                // prune never takes them. Its badge stays under the
                // rotated name too unless it's back.
                if fs::rename(&to, &self.path).is_ok() {
                    let _ = lock(&self.index).remove(&name);
                }
                return Err(e);
            }
        }
        let len = std::mem::take(&mut self.size);
        match compress {
            true => self.rotated_len = len,
            // Each set-aside file pending counts, until its deletion ran.
            false => self.aside_len += len,
        }
        self.opened = SystemTime::now();
        self.flags = Flags::default();
        let _ = lock(&self.index).remove(CURRENT);
        self.retry_at = None;
        if compress {
            self.worker.compress(name.clone(), self.cfg.clone());
        }
        Ok(name)
    }

    /// Makes the next write try a rotation again at once.
    #[cfg(test)]
    pub fn retry_now(&mut self) {
        self.retry_at = None;
    }

    /// Waits for the background thread to finish what it was given.
    #[cfg(test)]
    pub fn settle(&self) {
        let (tx, rx) = mpsc::channel();
        self.worker.send(Job::Barrier(tx));
        let _ = rx.recv_timeout(Duration::from_secs(30));
    }

    /// Holds the background thread until the returned sender sends or is
    /// dropped: jobs sent meanwhile queue behind the hold.
    #[cfg(test)]
    pub fn hold(&self) -> mpsc::Sender<()> {
        let (tx, rx) = mpsc::channel();
        self.worker.send(Job::Hold(rx));
        tx
    }
}

/// A free rotated name in `dir` for a file set aside now.
fn rotated_name(dir: &Path) -> String {
    rotated_name_at(dir, &Stamp::now().compact())
}

/// A free rotated name in `dir` for `stamp`, numbered past every file
/// already there with that stamp. (Not the lowest free `-N`: after a prune
/// took `-1` but kept `-2`, a reused `-1` would sort as the oldest and go
/// first in the next prune.)
fn rotated_name_at(dir: &Path, stamp: &str) -> String {
    let taken = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|e| LogName::parse(e.ok()?.file_name().to_str()?))
        .filter_map(|name| match name {
            LogName::Rotated { stamp: s, n, .. } if s == stamp => Some(n),
            _ => None,
        })
        .max();
    let mut n = taken.map_or(1, |n| n + 1);
    loop {
        let name = match n {
            1 => format!("lodestar-{stamp}.jsonl"),
            n => format!("lodestar-{stamp}-{n}.jsonl"),
        };
        let gz = format!("{name}.gz");
        if !dir.join(&name).exists() && !dir.join(gz).exists() {
            return name;
        }
        n += 1;
    }
}

/// With no writer in `dir`, moves the current file aside under a rotated
/// name for a deletion, so a writer opening after this starts a new one
/// rather than writing to a file about to go. `Ok(None)`: there's none.
/// A link with its name is never moved.
pub(super) fn set_aside(dir: &Path, index: &Mutex<Index>) -> Result<Option<String>, &'static str> {
    let path = dir.join(CURRENT);
    match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("failed"),
        Ok(m) if !m.file_type().is_file() => return Err("not_a_regular_file"),
        Ok(_) => {}
    }
    let name = rotated_name(dir);
    // Its badge moves with it, first.
    let _ = lock(index).copy(CURRENT, &name);
    #[cfg(test)]
    before_rename(dir, &name);
    match fs::rename(&path, dir.join(&name)) {
        Ok(()) => {
            let _ = lock(index).remove(CURRENT);
            Ok(Some(name))
        }
        Err(e) => {
            let _ = lock(index).remove(&name);
            match e.kind() {
                io::ErrorKind::NotFound => Ok(None),
                _ => Err("failed"),
            }
        }
    }
}

#[cfg(test)]
type RenameHook = Box<dyn Fn(&Path, &str)>;

#[cfg(test)]
thread_local! {
    /// Runs on this thread just before the current file is renamed to a
    /// rotated name (`dir`, the name), to check what a reader sees then.
    pub(super) static BEFORE_RENAME: std::cell::RefCell<Option<RenameHook>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
type FullestHook = Box<dyn Fn(&Path)>;

#[cfg(test)]
thread_local! {
    /// Runs on this thread when a compression's `.part` is whole, just
    /// before it's renamed: the folder's fullest point.
    static FULLEST: std::cell::RefCell<Option<FullestHook>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn before_rename(dir: &Path, name: &str) {
    BEFORE_RENAME.with(|h| {
        if let Some(h) = &*h.borrow() {
            h(dir, name);
        }
    });
}

pub(super) fn lock(index: &Mutex<Index>) -> std::sync::MutexGuard<'_, Index> {
    index.lock().unwrap_or_else(|e| e.into_inner())
}

/// The rotated files in `dir`, newest first by what their names say: by
/// time, then `-N` as a number. (Not as strings: `lodestar-<t>.jsonl`
/// sorts after `lodestar-<t>-2.jsonl`, rotated later in the same
/// millisecond, and `-10` before `-2`, so a prune would keep an older
/// file over a newer one.)
fn rotated(dir: &Path) -> io::Result<Vec<String>> {
    let mut names: Vec<LogName> = fs::read_dir(dir)?
        .filter_map(|e| LogName::parse(e.ok()?.file_name().to_str()?))
        .filter(|n| *n != LogName::Current)
        .collect();
    names.sort_by(LogName::newest_first);
    Ok(names.iter().map(LogName::file_name).collect())
}

/// Compresses the rotated `name` within the folder's cap: a prune first
/// makes room for its `.part` beside it (up to its own size), and the
/// `.part` may take only the room left. A `.part` that outgrows it is
/// removed and the file stays uncompressed, already counted; a file that
/// doesn't fit at all went in the prune.
fn compress_within(cfg: &FileConfig, name: &str, index: &Mutex<Index>) -> io::Result<()> {
    let len = match fs::metadata(cfg.dir.join(name)) {
        Ok(m) => m.len(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    let room = prune_for(cfg, index, SystemTime::now(), Some((name, len)))?;
    if !cfg.dir.join(name).exists() {
        return Ok(());
    }
    compress(&cfg.dir, name, index, room).map(drop)
}

/// Why a compression stopped: its `.part` reached the room it had.
#[derive(Debug)]
struct NoRoom;

impl std::fmt::Display for NoRoom {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("no room under the folder's cap")
    }
}

impl std::error::Error for NoRoom {}

/// A writer that refuses to pass `left` bytes in all.
struct Capped<W> {
    w: W,
    left: u64,
}

impl<W: Write> Write for Capped<W> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        if b.len() as u64 > self.left {
            return Err(io::Error::other(NoRoom));
        }
        let n = self.w.write(b)?;
        self.left -= n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.w.flush()
    }
}

/// Compresses `name` to `name.gz` through a `.part` of at most `room`
/// bytes. `Ok(false)`: the `.part` would have passed it, so it's removed
/// and `name` stays as it is.
fn compress(dir: &Path, name: &str, index: &Mutex<Index>, room: u64) -> io::Result<bool> {
    let from = dir.join(name);
    let gz = format!("{name}.gz");
    let part = dir.join(format!("{gz}.part"));
    let input = open_own(&from)?;
    let file = create_new(&part)?;
    let mut out = io::BufWriter::new(Capped {
        w: file,
        left: room,
    });
    // Members of about 1 MiB and their index, so history can start at the
    // member it needs (`read::write_gz`).
    let written =
        super::read::write_gz(&mut io::BufReader::with_capacity(64 << 10, input), &mut out)
            .and_then(|_| out.into_inner().map_err(|e| e.into_error()));
    let file = match written {
        Ok(capped) => capped.w,
        Err(e) => {
            let _ = fs::remove_file(&part);
            return match e.get_ref().is_some_and(|i| i.is::<NoRoom>()) {
                true => Ok(false),
                false => Err(e),
            };
        }
    };
    file.sync_all()?;
    // The folder at its fullest: the `.part` whole beside its source.
    #[cfg(test)]
    FULLEST.with(|h| {
        if let Some(h) = &*h.borrow() {
            h(dir);
        }
    });
    // The badge before the name: no reader sees the `.gz` without it.
    let _ = lock(index).copy(name, &gz);
    fs::rename(&part, dir.join(&gz))?;
    fs::remove_file(&from)?;
    let _ = lock(index).remove(name);
    Ok(true)
}

/// Deletes rotated files past the count or the age, then the oldest until
/// the folder is within its cap. Returns the room left under the cap.
fn prune(cfg: &FileConfig, index: &Mutex<Index>, now: SystemTime) -> io::Result<u64> {
    prune_for(cfg, index, now, None)
}

/// [`prune`], also making room for `pending`'s `.part` (the rotated file
/// about to be compressed, and its size) where the older files allow.
///
/// Every log file counts (LOGSET-02), so the folder stays within its cap
/// at every point, not only when a prune runs:
/// - every rotated file, compressed or not;
/// - with a `pending` compression, its `.part` (up to its source's size;
///   [`compress`] stops it at the room left) and the current file at its
///   limit, which it may reach before the compression ends;
/// - otherwise the current file at its limit twice: it may reach it, then
///   rotate and start another before the next prune runs (the writer
///   doesn't rotate again until that compression ends).
///
/// So a total under two files' size keeps no rotated file. The index, a
/// few hundred bytes of badges, isn't a log file and isn't counted.
/// `pending` usually is the newest, so it goes last, and only when it
/// doesn't fit even without its `.part`; a leftover from an earlier run
/// may not be, and older files go first all the same.
fn prune_for(
    cfg: &FileConfig,
    index: &Mutex<Index>,
    now: SystemTime,
    pending: Option<(&str, u64)>,
) -> io::Result<u64> {
    let dir = &cfg.dir;
    // Leftovers of a compression that didn't finish.
    for e in fs::read_dir(dir)?.filter_map(Result::ok) {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with("lodestar-") && name.ends_with(".part") {
            let _ = fs::remove_file(e.path());
        }
    }
    let mut kept = Vec::new();
    for (i, name) in rotated(dir)?.into_iter().enumerate() {
        let meta = match fs::metadata(dir.join(&name)) {
            Ok(m) => m,
            Err(_) => continue,
        };
        let age = meta
            .modified()
            .ok()
            .and_then(|m| now.duration_since(m).ok())
            .unwrap_or_default();
        if i >= cfg.count || age.as_secs() >= cfg.max_age_secs {
            remove(dir, &name, index)?;
        } else {
            kept.push((name, meta.len()));
        }
    }
    let len = |name: &str| fs::metadata(dir.join(name)).map_or(0, |m| m.len());
    let current = match pending {
        Some(_) => len(CURRENT).max(cfg.size),
        None => len(CURRENT).max(cfg.size).saturating_add(cfg.size),
    };
    let mut used = current + kept.iter().map(|(_, n)| n).sum::<u64>();
    let mut reserve = pending.map_or(0, |(_, n)| n);
    while used + reserve > cfg.total {
        let Some((name, n)) = kept.last() else { break };
        let is_pending = pending.is_some_and(|(p, _)| p == name);
        if is_pending && used <= cfg.total {
            break;
        }
        remove(dir, name, index)?;
        used -= n;
        kept.pop();
        // Gone: no `.part` to hold room for.
        if is_pending {
            reserve = 0;
        }
    }
    Ok(cfg.total.saturating_sub(used))
}

fn remove(dir: &Path, name: &str, index: &Mutex<Index>) -> io::Result<()> {
    match fs::remove_file(dir.join(name)) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let _ = lock(index).remove(name);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unreadable_index_is_rebuilt_failing_closed() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        for name in [
            CURRENT,
            "lodestar-20261023T101500.123Z.jsonl.gz",
            "notes.txt",
        ] {
            fs::write(d.join(name), "x\n").unwrap();
        }
        fs::write(d.join(INDEX), "{not json").unwrap();
        let mut index = Index::load(d);
        let all = Flags {
            details: true,
            opt_in: true,
        };
        assert_eq!(index.files.len(), 2, "{:?}", index.files);
        assert!(index.files.values().all(|f| *f == all));
        // The next save keeps the badges: never an empty index.
        index.alive_at = 1;
        index.save().unwrap();
        let back = Index::load(d);
        assert_eq!(back.files.get(CURRENT), Some(&all));
        assert_eq!(
            back.files.get("lodestar-20261023T101500.123Z.jsonl.gz"),
            Some(&all)
        );
        // A missing one is an empty one.
        fs::remove_file(d.join(INDEX)).unwrap();
        assert!(Index::load(d).files.is_empty());
    }

    /// Sets a hook asserting that, on disk, the rotated name already has
    /// details when the current file is about to take it; returns how many
    /// times it ran.
    fn badge_first() -> std::rc::Rc<std::cell::Cell<u32>> {
        let ran = std::rc::Rc::new(std::cell::Cell::new(0));
        let r = ran.clone();
        BEFORE_RENAME.with(|h| {
            *h.borrow_mut() = Some(Box::new(move |dir: &Path, name: &str| {
                let seen = super::super::files::read_index(dir);
                let f = seen.flags(&LogName::parse(name).unwrap());
                assert!(f.details, "{name} has no badge on disk before the rename");
                r.set(r.get() + 1);
            }));
        });
        ran
    }

    #[test]
    fn a_rotation_and_a_set_aside_write_the_badge_before_the_rename() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let details = Flags {
            details: true,
            opt_in: false,
        };
        let ran = badge_first();
        // Set aside, with no writer.
        let index = Mutex::new(Index::load(d));
        fs::write(d.join(CURRENT), "line\n").unwrap();
        lock(&index).set(CURRENT, details).unwrap();
        set_aside(d, &index).unwrap().unwrap();
        assert_eq!(ran.get(), 1);
        // A writer's rotation.
        let mut sink = FileSink::open(cfg(d, 1 << 20)).unwrap();
        sink.write("{\"msg\":\"x\"}", details).unwrap();
        assert!(
            lock(&sink.index)
                .files
                .get(CURRENT)
                .is_some_and(|f| f.details)
        );
        sink.rotate().unwrap();
        sink.settle();
        assert_eq!(ran.get(), 2);
        BEFORE_RENAME.with(|h| *h.borrow_mut() = None);
    }

    #[test]
    fn the_current_file_is_set_aside_never_through_a_link() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let index = Mutex::new(Index::load(d));
        assert_eq!(set_aside(d, &index), Ok(None), "none there");
        fs::write(d.join(CURRENT), "line\n").unwrap();
        let details = Flags {
            details: true,
            opt_in: false,
        };
        lock(&index).set(CURRENT, details).unwrap();
        let name = set_aside(d, &index).unwrap().unwrap();
        assert!(LogName::parse(&name).is_some_and(|n| n != LogName::Current));
        // Its badge went with it, on disk too.
        let on_disk = Index::load(d).files;
        assert_eq!(on_disk.get(&name), Some(&details));
        assert!(!on_disk.contains_key(CURRENT));
        assert!(!d.join(CURRENT).exists());
        assert_eq!(fs::read_to_string(d.join(&name)).unwrap(), "line\n");
        #[cfg(unix)]
        {
            let elsewhere = d.join("elsewhere");
            fs::write(&elsewhere, "x").unwrap();
            std::os::unix::fs::symlink(&elsewhere, d.join(CURRENT)).unwrap();
            assert_eq!(set_aside(d, &index), Err("not_a_regular_file"));
            assert!(d.join(CURRENT).is_symlink());
        }
    }

    fn cfg(dir: &Path, size: u64) -> FileConfig {
        FileConfig {
            dir: dir.to_path_buf(),
            size,
            count: 7,
            max_age_secs: 14 * 86_400,
            total: 256 << 20,
        }
    }

    /// Every line in the folder, rotated files decompressed.
    fn lines(dir: &Path) -> Vec<String> {
        let mut out = Vec::new();
        for e in fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            let text = if name.ends_with(".gz") {
                let mut s = String::new();
                flate2::read::GzDecoder::new(File::open(&p).unwrap())
                    .read_to_string(&mut s)
                    .unwrap();
                s
            } else if name.ends_with(".jsonl") {
                fs::read_to_string(&p).unwrap()
            } else {
                continue;
            };
            out.extend(text.lines().map(str::to_string));
        }
        out
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    #[test]
    fn rotates_at_size_and_gzips() {
        let dir = tempfile::tempdir().unwrap();
        let mut sink = FileSink::open(cfg(dir.path(), 100)).unwrap();
        for i in 0..10 {
            sink.write(
                &format!("{{\"n\":{i},\"pad\":\"xxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\"}}"),
                Flags::default(),
            )
            .unwrap();
            // Each rotation waits for the last compression.
            sink.settle();
        }
        sink.settle();
        let ns = names(dir.path());
        assert!(
            ns.iter().filter(|n| n.ends_with(".jsonl.gz")).count() >= 3,
            "{ns:?}"
        );
        assert!(
            !ns.iter()
                .any(|n| n.starts_with("lodestar-") && n.ends_with(".jsonl")),
            "{ns:?}"
        );
        assert!(fs::metadata(dir.path().join(CURRENT)).unwrap().len() <= 100);
        let mut got: Vec<String> = lines(dir.path());
        got.sort();
        assert_eq!(got.len(), 10);
    }

    #[test]
    fn keeps_the_count_the_age_and_the_cap() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = cfg(dir.path(), 50);
        c.count = 2;
        let mut sink = FileSink::open(c.clone()).unwrap();
        for i in 0..12 {
            sink.write(
                &format!("line {i} ........................................"),
                Flags::default(),
            )
            .unwrap();
            // Distinct rotated names even within one millisecond; each
            // rotation waits for the last compression.
            sink.settle();
        }
        sink.settle();
        let rotated_now = rotated(dir.path()).unwrap();
        assert_eq!(rotated_now.len(), 2, "{rotated_now:?}");
        // The newest stay: the last lines written are still there.
        assert!(lines(dir.path()).iter().any(|l| l.starts_with("line 11")));

        // Age: an old rotated file goes at the next prune.
        let old = dir.path().join("lodestar-20000101T000000.000Z.jsonl.gz");
        fs::write(&old, b"x").unwrap();
        File::options()
            .write(true)
            .open(&old)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(15 * 86_400))
            .unwrap();
        let index = Mutex::new(Index::load(dir.path()));
        c.count = 10;
        prune(&c, &index, SystemTime::now()).unwrap();
        assert!(!old.exists());

        // Cap: the oldest go until the folder fits.
        let total: u64 = rotated(dir.path())
            .unwrap()
            .iter()
            .map(|n| fs::metadata(dir.path().join(n)).unwrap().len())
            .sum();
        c.total = fs::metadata(dir.path().join(CURRENT)).unwrap().len() + total - 1;
        prune(&c, &index, SystemTime::now()).unwrap();
        assert_eq!(rotated(dir.path()).unwrap().len(), 1);
    }

    #[test]
    fn the_count_keeps_the_newest_of_one_millisecond() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let t = "20261030T120000.000Z";
        // Oldest to newest; as strings, the first sorts after all but the
        // older millisecond, and `-10` before `-2`.
        let names = [
            "lodestar-20261030T115959.999Z.jsonl.gz".to_string(),
            format!("lodestar-{t}.jsonl.gz"),
            format!("lodestar-{t}-2.jsonl.gz"),
            format!("lodestar-{t}-10.jsonl"),
        ];
        for n in &names {
            fs::write(d.join(n), b"x\n").unwrap();
        }
        assert_eq!(
            rotated(d).unwrap(),
            names.iter().rev().cloned().collect::<Vec<_>>()
        );
        let mut c = cfg(d, 50);
        c.count = 2;
        prune(&c, &Mutex::new(Index::load(d)), SystemTime::now()).unwrap();
        assert_eq!(rotated(d).unwrap(), [names[3].clone(), names[2].clone()]);
    }

    #[test]
    fn a_rotated_name_never_reuses_a_number_below_a_kept_one() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let t = "20261030T120000.000Z";
        assert_eq!(rotated_name_at(d, t), format!("lodestar-{t}.jsonl"));
        // A prune took the first of the millisecond and kept `-2`: the
        // next is `-3`, so it sorts as the newest, not the oldest.
        fs::write(d.join(format!("lodestar-{t}-2.jsonl.gz")), b"x\n").unwrap();
        let next = rotated_name_at(d, t);
        assert_eq!(next, format!("lodestar-{t}-3.jsonl"));
        fs::write(d.join(&next), b"x\n").unwrap();
        assert_eq!(rotated(d).unwrap()[0], next);
        // Another millisecond's numbers don't count.
        assert_eq!(
            rotated_name_at(d, "20261030T120000.001Z"),
            "lodestar-20261030T120000.001Z.jsonl"
        );
    }

    #[test]
    fn concurrent_writers_lose_no_line_and_interleave_none() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = cfg(dir.path(), 4096);
        c.count = 10_000;
        let sink = Arc::new(Mutex::new(FileSink::open(c).unwrap()));
        let threads: Vec<_> = (0..8)
            .map(|t| {
                let sink = sink.clone();
                std::thread::spawn(move || {
                    for i in 0..500 {
                        let line =
                            format!("{{\"t\":{t},\"i\":{i},\"pad\":\"{}\"}}", "y".repeat(i % 50));
                        // Refused while the last rotated file compresses
                        // (the folder's cap): written once it's done.
                        loop {
                            let mut sink = sink.lock().unwrap();
                            match sink.write(&line, Flags::default()) {
                                Ok(_) => break,
                                Err(WriteError::OverCap { .. }) => sink.settle(),
                                Err(e) => panic!("{e:?}"),
                            }
                        }
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        sink.lock().unwrap().settle();
        let mut seen = std::collections::BTreeSet::new();
        for l in lines(dir.path()) {
            let v: serde_json::Value =
                serde_json::from_str(&l).unwrap_or_else(|e| panic!("{e}: {l}"));
            assert!(
                seen.insert((v["t"].as_u64().unwrap(), v["i"].as_u64().unwrap())),
                "twice: {l}"
            );
        }
        // 8 × 500, minus whatever pruning took: none with these limits.
        assert_eq!(seen.len(), 4000);
    }

    #[test]
    fn the_details_index_follows_the_files() {
        let dir = tempfile::tempdir().unwrap();
        let mut sink = FileSink::open(cfg(dir.path(), 60)).unwrap();
        sink.write("plain line one", Flags::default()).unwrap();
        let read = || Index::load(dir.path()).files;
        assert!(read().is_empty());
        sink.write(
            "with details",
            Flags {
                details: true,
                opt_in: false,
            },
        )
        .unwrap();
        assert_eq!(
            read()[CURRENT],
            Flags {
                details: true,
                opt_in: false
            }
        );
        // Rotation: the flags move with the file, and the new one is clean.
        sink.write(&"z".repeat(50), Flags::default()).unwrap();
        sink.settle();
        let files = read();
        assert!(!files.contains_key(CURRENT), "{files:?}");
        let (name, flags) = files.iter().next().unwrap();
        assert!(name.ends_with(".jsonl.gz") && flags.details, "{files:?}");
        sink.write(
            "opt-in",
            Flags {
                details: true,
                opt_in: true,
            },
        )
        .unwrap();
        assert_eq!(
            read()[CURRENT],
            Flags {
                details: true,
                opt_in: true
            }
        );
    }

    #[cfg(unix)]
    #[test]
    fn log_files_are_the_owners_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let mut sink = FileSink::open(cfg(dir.path(), 30)).unwrap();
        sink.write(
            "details line, long enough",
            Flags {
                details: true,
                opt_in: false,
            },
        )
        .unwrap();
        sink.write("and another to rotate it", Flags::default())
            .unwrap();
        sink.settle();
        for name in names(dir.path()) {
            let mode = fs::metadata(dir.path().join(&name))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o077, 0, "{name}: {mode:o}");
        }
    }

    #[test]
    fn disk_full_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let mut sink = FileSink::open(cfg(dir.path(), 1 << 20)).unwrap();
        sink.full = true;
        assert!(matches!(
            sink.write("x", Flags::default()),
            Err(WriteError::DiskFull)
        ));
        assert!(disk_full(&io::Error::from(io::ErrorKind::StorageFull)));
        #[cfg(unix)]
        assert!(disk_full(&io::Error::from_raw_os_error(28)));
    }

    #[test]
    fn a_failed_rotation_stops_the_file_at_its_size_until_a_retry_succeeds() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = cfg(dir.path(), 40);
        c.total = 4096;
        let mut sink = FileSink::open(c).unwrap();
        sink.fail_rotation = true;
        let line = "twenty bytes of line";
        sink.write(line, Flags::default()).unwrap();
        // Due to rotate, the rotation fails: refused at the file's size,
        // not the folder's total, and said once.
        assert!(matches!(
            sink.write(line, Flags::default()),
            Err(WriteError::OverCap {
                first: true,
                rotation: Some(_)
            })
        ));
        // Not retried at once.
        assert!(matches!(
            sink.write(line, Flags::default()),
            Err(WriteError::OverCap {
                first: false,
                rotation: None
            })
        ));
        assert!(fs::metadata(dir.path().join(CURRENT)).unwrap().len() <= 40);
        assert_eq!(sink.take_dropped(), None, "not resumed yet");
        // The retry comes due and succeeds: writing resumes, and the count
        // of what was left out is there once.
        sink.fail_rotation = false;
        sink.retry_at = Some(Instant::now() - Duration::from_secs(1));
        sink.write(line, Flags::default()).unwrap();
        assert_eq!(sink.take_dropped(), Some((2, Dropped::RotationFailed)));
        assert_eq!(sink.take_dropped(), None);
        sink.settle();
        assert_eq!(rotated(dir.path()).unwrap().len(), 1);
    }

    /// The bytes of the log files in `dir`: the current file, rotated
    /// files and any `.part` (not the index).
    fn log_bytes(dir: &Path) -> u64 {
        fs::read_dir(dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().starts_with("lodestar"))
            // A file renamed or removed meanwhile: not there any more.
            .filter_map(|e| e.metadata().ok())
            .map(|m| m.len())
            .sum()
    }

    /// Bytes gzip can't shrink, as lines.
    fn noise(n: usize) -> Vec<u8> {
        static SEED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let mut x = 0x9e37_79b9_7f4a_7c15_u64
            ^ SEED.fetch_add(0x6a09_e667, std::sync::atomic::Ordering::Relaxed);
        let mut out: Vec<u8> = (0..n)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                (x >> 24) as u8 | 1
            })
            .map(|b| if b == b'\n' { b'a' } else { b })
            .collect();
        out.push(b'\n');
        out
    }

    /// Writes `lines` lines, waiting for the background thread after each
    /// so every prune has run, and returns the folder's largest size seen.
    fn fill(sink: &mut FileSink, lines: usize) -> u64 {
        let mut most = 0;
        for i in 0..lines {
            // Printable noise: rotated files stay near their size, so the
            // cap, not the compression, decides what's kept.
            let tail: String = noise(90)[..90]
                .iter()
                .map(|b| char::from(b'!' + b % 94))
                .collect();
            let _ = sink.write(&format!("line {i:05} {tail}"), Flags::default());
            sink.settle();
            assert!(!sink.worker.compressing(), "the flag never sticks");
            most = most.max(log_bytes(&sink.cfg.dir));
        }
        most
    }

    #[test]
    fn a_total_of_one_file_keeps_no_rotated_file() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = cfg(dir.path(), 4096);
        c.total = 4096;
        let mut sink = FileSink::open(c).unwrap();
        // About 25 rotations.
        let most = fill(&mut sink, 1000);
        assert!(most <= 4096, "{most}");
        assert_eq!(rotated(dir.path()).unwrap(), Vec::<String>::new());
    }

    #[test]
    fn the_folder_stays_within_its_cap_at_the_end_of_each_file() {
        // Before LOGSET-02 a prune counted the current file as it was
        // just after a rotation (nearly empty), so it then grew to its
        // limit over a full folder.
        for total_files in [2, 3, 5] {
            let dir = tempfile::tempdir().unwrap();
            let mut c = cfg(dir.path(), 4096);
            c.total = 4096 * total_files;
            let mut sink = FileSink::open(c.clone()).unwrap();
            let most = fill(&mut sink, 1500);
            assert!(most <= c.total, "{total_files} files: {most} > {}", c.total);
            // Rotated files are still kept where they fit.
            if total_files >= 3 {
                assert!(!rotated(dir.path()).unwrap().is_empty());
            }
        }
    }

    #[test]
    fn lines_wait_for_a_compression_and_the_folder_never_passes_its_cap() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = cfg(dir.path(), 4096);
        c.total = 4096 * 3;
        let mut sink = FileSink::open(c.clone()).unwrap();
        // Compressions queue behind the hold: the first rotation's stays
        // pending while the next file fills.
        let release = sink.hold();
        let line = "y".repeat(99);
        let (mut written, mut refused) = (0, 0);
        for _ in 0..200 {
            match sink.write(&line, Flags::default()) {
                Ok(_) => written += 1,
                Err(WriteError::OverCap { .. }) => refused += 1,
                Err(e) => panic!("{e:?}"),
            }
            // Measured at every write, with the compression not done.
            let now = log_bytes(dir.path());
            assert!(now <= c.total, "{now} > {}", c.total);
        }
        assert!(written > 40 && refused > 0, "{written} {refused}");
        assert_eq!(rotated(dir.path()).unwrap().len(), 1, "one rotation only");
        drop(release);
        sink.settle();
        sink.write(&line, Flags::default()).unwrap();
        assert_eq!(sink.take_dropped(), Some((refused, Dropped::Compressing)));
        assert!(log_bytes(dir.path()) <= c.total);
    }

    #[test]
    fn a_compression_that_fails_leaves_rotation_working() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let mut c = cfg(d, 2048);
        c.total = 2048 * 3;
        let mut sink = FileSink::open(c.clone()).unwrap();
        // The next compressions panic on the worker thread.
        fs::write(d.join(PANIC_ON_COMPRESS), b"").unwrap();
        let line = "z".repeat(99);
        let write = |sink: &mut FileSink| {
            // Refused while a compression is pending; measured at every
            // write, the worker running beside it.
            let _ = sink.write(&line, Flags::default());
            let now = log_bytes(d);
            assert!(now <= c.total, "{now} > {}", c.total);
        };
        for _ in 0..100 {
            write(&mut sink);
        }
        sink.settle();
        assert!(!sink.worker.compressing(), "the panic cleared the count");
        assert!(!rotated(d).unwrap().is_empty());
        fs::remove_file(d.join(PANIC_ON_COMPRESS)).unwrap();
        // And rotation goes on, the worker thread still alive.
        for _ in 0..100 {
            write(&mut sink);
            sink.settle();
        }
        let names = rotated(d).unwrap();
        assert!(names[0].ends_with(".gz"), "compressing again: {names:?}");
    }

    #[test]
    fn an_unsent_compression_is_not_counted() {
        let count = Arc::new(AtomicUsize::new(0));
        let (tx, rx) = mpsc::channel();
        tx.send(Job::Compress(
            "x".into(),
            cfg(Path::new("."), 1),
            Counted::new(&count),
        ))
        .unwrap();
        assert_eq!(count.load(Ordering::Acquire), 1);
        // The worker gone with the job still queued.
        drop(rx);
        assert_eq!(count.load(Ordering::Acquire), 0);
    }

    #[test]
    fn a_file_set_aside_during_a_compression_takes_the_current_files_room() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let mut c = cfg(d, 4096);
        c.total = 4096 * 3;
        let mut sink = FileSink::open(c.clone()).unwrap();
        let release = sink.hold();
        let line = "w".repeat(99);
        // A rotation, its compression held; then part of a file set aside.
        let until = Instant::now() + Duration::from_secs(10);
        while rotated(d).unwrap().is_empty() {
            assert!(Instant::now() < until, "no rotation within 10 s");
            sink.write(&line, Flags::default()).unwrap();
        }
        for _ in 0..20 {
            sink.write(&line, Flags::default()).unwrap();
        }
        let (aside, held) = sink.rotate_to_delete().unwrap();
        let aside_len = fs::metadata(d.join(&aside)).unwrap().len();
        let mut written = 0u64;
        let mut refused = 0u64;
        for _ in 0..100 {
            match sink.write(&line, Flags::default()) {
                Ok(_) => written += line.len() as u64 + 1,
                Err(_) => refused += 1,
            }
            let now = log_bytes(d);
            assert!(now <= c.total, "{now} > {}", c.total);
        }
        assert!(written <= 4096 - aside_len, "{written} {aside_len}");
        drop(release);
        sink.settle();
        // No rotation until the deletion has run, however long.
        let before = rotated(d).unwrap();
        for _ in 0..60 {
            if sink.write(&line, Flags::default()).is_err() {
                refused += 1;
            }
        }
        sink.settle();
        assert_eq!(rotated(d).unwrap(), before);
        assert!(refused > 0);
        drop(held);
        sink.write(&line, Flags::default()).unwrap();
        assert!(
            matches!(sink.take_dropped(), Some((n, Dropped::Deleting)) if n > 0),
            "the last run's reason"
        );
    }

    /// Writes `n` lines of 100 bytes, measuring the folder after each.
    fn write_measured(sink: &mut FileSink, n: usize, total: u64) {
        let line = "s".repeat(99);
        for i in 0..n {
            let _ = sink.write(&line, Flags::default());
            let now = log_bytes(&sink.cfg.dir);
            assert!(now <= total, "write {i}: {now} > {total}");
        }
    }

    #[test]
    fn a_set_aside_file_counts_against_a_total_of_one_file() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = cfg(dir.path(), 4096);
        c.total = 4096;
        let mut sink = FileSink::open(c.clone()).unwrap();
        write_measured(&mut sink, 30, c.total);
        // Set aside, its deletion not run yet.
        let (_, held) = sink.rotate_to_delete().unwrap();
        write_measured(&mut sink, 60, c.total);
        drop(held);
    }

    #[test]
    fn a_set_aside_file_counts_beside_a_held_compression() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let mut c = cfg(d, 4096);
        c.total = 6144;
        let mut sink = FileSink::open(c.clone()).unwrap();
        let release = sink.hold();
        while rotated(d).unwrap().is_empty() {
            write_measured(&mut sink, 1, c.total);
        }
        write_measured(&mut sink, 10, c.total);
        let (_, held) = sink.rotate_to_delete().unwrap();
        write_measured(&mut sink, 60, c.total);
        drop(held);
        drop(release);
        sink.settle();
    }

    #[test]
    fn two_set_aside_files_both_count() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let mut c = cfg(d, 4096);
        c.total = 4096 * 3;
        fs::write(
            d.join("lodestar-20261101T000000.000Z.jsonl.gz"),
            noise(3999),
        )
        .unwrap();
        let mut sink = FileSink::open(c.clone()).unwrap();
        sink.settle();
        assert_eq!(rotated(d).unwrap().len(), 1, "kept at open");
        write_measured(&mut sink, 40, c.total);
        let (_, first) = sink.rotate_to_delete().unwrap();
        write_measured(&mut sink, 40, c.total);
        let (_, second) = sink.rotate_to_delete().unwrap();
        write_measured(&mut sink, 60, c.total);
        drop((first, second));
    }

    /// Waits up to 10 s for `cond`.
    fn wait_for(what: &str, cond: impl Fn() -> bool) {
        let until = Instant::now() + Duration::from_secs(10);
        while !cond() {
            assert!(Instant::now() < until, "{what}: not within 10 s");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// A folder with an older file the cap has room for only until a
    /// set-aside file stays, and that set-aside file, pending.
    fn with_set_aside() -> (tempfile::TempDir, FileSink, PathBuf, Aside, FileConfig) {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path().to_path_buf();
        let mut c = cfg(&d, 4096);
        c.total = 4096 * 3;
        let older = d.join("lodestar-20261101T000000.000Z.jsonl.gz");
        fs::write(&older, noise(3999)).unwrap();
        let mut sink = FileSink::open(c.clone()).unwrap();
        sink.settle();
        assert!(older.exists(), "kept at open");
        write_measured(&mut sink, 40, c.total);
        let (_, held) = sink.rotate_to_delete().unwrap();
        (dir, sink, older, held, c)
    }

    #[test]
    fn a_set_aside_file_is_released_only_after_the_prune() {
        let (dir, sink, older, held, _) = with_set_aside();
        let pause = dir.path().join(PAUSE_BEFORE_RELEASE);
        fs::write(&pause, b"").unwrap();
        // The deletion takes nothing (the file stays); the job then waits
        // between its prune and the release.
        sink.jobs()
            .delete(Vec::new(), Take::Details, Some(held))
            .unwrap();
        // The prune ran (the older file went to make room for the one that
        // stayed) and the set-aside file isn't released yet.
        wait_for("the prune", || !older.exists());
        assert!(sink.worker.deleting(), "released before the prune ended");
        fs::remove_file(&pause).unwrap();
        wait_for("the release", || !sink.worker.deleting());
    }

    #[test]
    fn a_deletion_that_panics_still_prunes_and_releases() {
        let (dir, sink, older, held, c) = with_set_aside();
        fs::write(dir.path().join(PANIC_ON_DELETE), b"").unwrap();
        let e = sink
            .jobs()
            .delete(Vec::new(), Take::Details, Some(held))
            .unwrap_err()
            .expect("the worker took the job");
        assert!(e.to_string().contains("deletion failed"), "{e}");
        assert!(!older.exists(), "pruned");
        assert!(!sink.worker.deleting(), "released");
        fs::remove_file(dir.path().join(PANIC_ON_DELETE)).unwrap();
        // The worker goes on: the next rotation is compressed.
        let mut sink = sink;
        for _ in 0..60 {
            sink.write(&"t".repeat(99), Flags::default()).unwrap();
            sink.settle();
        }
        let names = rotated(dir.path()).unwrap();
        assert!(names.iter().any(|n| n.ends_with(".gz")), "{names:?}");
        assert!(log_bytes(dir.path()) <= c.total);
    }

    #[test]
    fn set_aside_files_add_up_under_a_total_of_one_file() {
        let dir = tempfile::tempdir().unwrap();
        let mut c = cfg(dir.path(), 4096);
        c.total = 4096;
        let mut sink = FileSink::open(c.clone()).unwrap();
        write_measured(&mut sink, 20, c.total);
        let (_, first) = sink.rotate_to_delete().unwrap();
        // Room for 2096 B beside the first: written, then set aside too.
        write_measured(&mut sink, 20, c.total);
        let (_, second) = sink.rotate_to_delete().unwrap();
        // Both pending: no room left for a line.
        write_measured(&mut sink, 30, c.total);
        drop((first, second));
    }

    #[test]
    fn a_deletion_that_leaves_its_file_lets_rotation_go_on() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let mut c = cfg(d, 2048);
        c.total = 2048 * 4;
        let mut sink = FileSink::open(c.clone()).unwrap();
        let line = "v".repeat(99);
        for _ in 0..10 {
            sink.write(&line, Flags::default()).unwrap();
        }
        let (aside, held) = sink.rotate_to_delete().unwrap();
        // The deletion runs and takes nothing (as when another program
        // holds the file): the set-aside file stays, the writer goes on.
        let done = sink
            .jobs()
            .delete(Vec::new(), Take::Details, Some(held))
            .unwrap();
        assert_eq!(done.deleted, 0);
        assert!(d.join(&aside).exists());
        for _ in 0..100 {
            sink.write(&line, Flags::default()).unwrap();
            sink.settle();
            let now = log_bytes(d);
            assert!(now <= c.total, "{now} > {}", c.total);
        }
        let after = rotated(d).unwrap();
        assert!(after.iter().any(|n| n.ends_with(".gz")), "{after:?}");
        assert_eq!(sink.take_dropped(), None);
    }

    #[test]
    fn a_total_of_one_file_holds_at_every_write() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let mut c = cfg(d, 4096);
        c.total = 4096;
        let mut sink = FileSink::open(c.clone()).unwrap();
        let line = "u".repeat(99);
        for round in 0..3 {
            // Each rotation's compression held while lines keep coming.
            let release = sink.hold();
            for _ in 0..80 {
                let _ = sink.write(&line, Flags::default());
                let now = log_bytes(d);
                assert!(now <= c.total, "round {round}: {now} > {}", c.total);
            }
            drop(release);
            sink.settle();
        }
        assert_eq!(rotated(d).unwrap(), Vec::<String>::new());
    }

    #[test]
    fn dropped_lines_not_yet_reported_are_handed_over() {
        let dir = tempfile::tempdir().unwrap();
        let mut sink = FileSink::open(cfg(dir.path(), 40)).unwrap();
        sink.fail_rotation = true;
        let line = "twenty bytes of line";
        sink.write(line, Flags::default()).unwrap();
        for _ in 0..3 {
            let _ = sink.write(line, Flags::default());
        }
        // Not resumed: reported when the file stops instead, once.
        assert_eq!(sink.take_dropped(), None);
        assert_eq!(
            sink.take_pending_dropped(),
            Some((3, Dropped::RotationFailed))
        );
        assert_eq!(sink.take_pending_dropped(), None);
    }

    #[test]
    fn a_compression_has_room_for_its_part_at_its_fullest() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path().to_path_buf();
        let index = Mutex::new(Index::load(&d));
        let mut c = cfg(&d, 8192);
        // Room for the current file, the source and its `.part`, and one
        // older file of three.
        c.total = 8192 * 3 + 3000;
        for (i, n) in [2900, 2900, 2900].into_iter().enumerate() {
            fs::write(
                d.join(format!("lodestar-2026103{i}T120000.000Z.jsonl.gz")),
                vec![b'x'; n],
            )
            .unwrap();
        }
        fs::write(d.join(CURRENT), vec![b'y'; 100]).unwrap();
        let name = "lodestar-20261104T120000.000Z.jsonl";
        let line = format!("{}\n", "compressible ".repeat(20));
        fs::write(d.join(name), line.repeat(8192 / line.len())).unwrap();
        let total = c.total;
        let seen = std::rc::Rc::new(std::cell::Cell::new(0));
        let at = seen.clone();
        FULLEST.with(|h| {
            *h.borrow_mut() = Some(Box::new(move |dir: &Path| {
                // The current file at its limit, as it may be by now.
                let current = fs::metadata(dir.join(CURRENT)).unwrap().len();
                at.set(log_bytes(dir) - current + 8192);
            }))
        });
        compress_within(&c, name, &index).unwrap();
        FULLEST.with(|h| *h.borrow_mut() = None);
        assert!(seen.get() > 0, "compressed");
        assert!(seen.get() <= total, "{} > {total}", seen.get());
        // The two oldest went to make that room; the newest stayed.
        let left = rotated(&d).unwrap();
        assert_eq!(
            left,
            [
                format!("{name}.gz"),
                "lodestar-20261032T120000.000Z.jsonl.gz".to_string()
            ]
        );
    }

    #[test]
    fn a_part_without_room_leaves_its_source_uncompressed() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path().to_path_buf();
        let index = Mutex::new(Index::load(&d));
        let mut c = cfg(&d, 8192);
        // The source fits beside the current file; a `.part` of noise
        // (a little larger than its source) doesn't.
        c.total = 8192 * 2 + 4000;
        let name = "lodestar-20261104T120000.000Z.jsonl";
        fs::write(d.join(name), noise(8191)).unwrap();
        compress_within(&c, name, &index).unwrap();
        assert!(d.join(name).exists());
        assert!(!d.join(format!("{name}.gz")).exists());
        assert!(!d.join(format!("{name}.gz.part")).exists());
        assert!(log_bytes(&d) + 8192 <= c.total);
        // And with no room even for the source, it goes.
        c.total = 8192;
        compress_within(&c, name, &index).unwrap();
        assert_eq!(rotated(&d).unwrap(), Vec::<String>::new());
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_and_open_folders_are_refused() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("elsewhere");
        fs::write(&target, "").unwrap();
        let logs = dir.path().join("logs");
        fs::create_dir(&logs).unwrap();
        std::os::unix::fs::symlink(&target, logs.join(CURRENT)).unwrap();
        assert!(
            FileSink::open(cfg(&logs, 1 << 20)).is_err(),
            "never through a symlink"
        );
        // A loose folder of our own is tightened.
        let loose = dir.path().join("loose");
        fs::create_dir(&loose).unwrap();
        fs::set_permissions(&loose, fs::Permissions::from_mode(0o777)).unwrap();
        let sink = FileSink::open(cfg(&loose, 1 << 20)).unwrap();
        assert!(!sink.shared);
        assert_eq!(
            fs::metadata(&loose).unwrap().permissions().mode() & 0o777,
            0o700
        );
        // An existing loose file is tightened too.
        let older = dir.path().join("older");
        fs::create_dir(&older).unwrap();
        fs::write(older.join(CURRENT), "old line\n").unwrap();
        fs::set_permissions(older.join(CURRENT), fs::Permissions::from_mode(0o644)).unwrap();
        FileSink::open(cfg(&older, 1 << 20)).unwrap();
        assert_eq!(
            fs::metadata(older.join(CURRENT))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
    #[cfg(unix)]
    #[test]
    fn another_accounts_folder_anyone_can_write_is_refused() {
        for mode in 0..0o2000u32 {
            match others_folder(mode) {
                Err(_) => assert!(mode & 0o002 != 0, "{mode:o}"),
                Ok(Folder::Private) => assert_eq!(mode & 0o077, 0, "{mode:o}"),
                Ok(Folder::Shared) => {
                    assert!(mode & 0o002 == 0 && mode & 0o077 != 0, "{mode:o}")
                }
            }
        }
    }

    /// Runs `f` on a thread of its own and waits for it, failing past a
    /// deadline rather than hanging the run.
    #[cfg(unix)]
    fn within_deadline<T: Send + 'static>(what: &str, f: impl FnOnce() -> T + Send + 'static) -> T {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(f());
        });
        rx.recv_timeout(Duration::from_secs(20))
            .unwrap_or_else(|_| panic!("{what} didn't return within 20 s"))
    }

    /// Every way the writer opens a file in its folder takes only a
    /// regular file of Lodestar's own user with one name, whatever else
    /// has the name.
    #[cfg(unix)]
    #[test]
    fn the_writer_opens_only_regular_files_of_its_own() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path().to_path_buf();
        let regular = d.join("regular");
        fs::write(&regular, "x\n").unwrap();
        fs::write(d.join("other"), "y\n").unwrap();
        type Make<'a> = Box<dyn Fn(&Path) + 'a>;
        let kinds: Vec<(&str, Make)> = vec![
            ("a folder", Box::new(|p| fs::create_dir(p).unwrap())),
            (
                "a link",
                Box::new(|p| std::os::unix::fs::symlink(d.join("regular"), p).unwrap()),
            ),
            (
                "a second name",
                Box::new(|p| fs::hard_link(d.join("other"), p).unwrap()),
            ),
            (
                "a FIFO",
                // rustix has no mknodat/mkfifoat on macOS, and the workspace
                // forbids unsafe, so the FIFO comes from mkfifo(1).
                Box::new(|p| {
                    let made = std::process::Command::new("mkfifo")
                        .arg(p)
                        .status()
                        .unwrap();
                    assert!(made.success(), "mkfifo failed: {made}");
                }),
            ),
        ];
        for (i, (kind, make)) in kinds.iter().enumerate() {
            let path = d.join(format!("kind-{i}"));
            make(&path);
            let p = path.clone();
            let (read, append) = within_deadline(kind, move || {
                (open_own(&p).is_err(), open_append(&p).is_err())
            });
            assert!(
                read && append,
                "{kind}: read refused {read}, append refused {append}"
            );
        }
        assert_eq!(fs::read_to_string(&regular).unwrap(), "x\n");
        // A regular file of its own opens both ways; a missing one is
        // created for appending.
        open_own(&regular).unwrap();
        open_append(&regular).unwrap();
        open_append(&d.join("new")).unwrap();
    }

    #[test]
    fn the_index_is_read_within_its_cap() {
        let all = Flags {
            details: true,
            opt_in: true,
        };
        let rotated = "lodestar-20261023T101500.123Z.jsonl.gz";
        let empty = br#"{"files":{}}"#;
        let with_index = |len: usize| {
            let dir = tempfile::tempdir().unwrap();
            fs::write(dir.path().join(rotated), "x\n").unwrap();
            let mut bytes = vec![b' '; len - empty.len()];
            bytes.extend_from_slice(empty);
            fs::write(dir.path().join(INDEX), bytes).unwrap();
            Index::load(dir.path())
        };
        // At the cap it reads: the file has no badge.
        assert!(with_index(INDEX_MAX as usize).files.is_empty());
        // Past it, it counts as unreadable and is rebuilt failing closed.
        let past = with_index(INDEX_MAX as usize + 1);
        assert_eq!(past.files.get(rotated), Some(&all), "{:?}", past.files);
    }

    /// The writer's working files are made new: whatever had the name is
    /// removed, never written into.
    #[cfg(unix)]
    #[test]
    fn parts_are_created_new() {
        let dir = tempfile::tempdir().unwrap();
        let logs = dir.path();
        // What the leftover held, read through a handle kept open on it.
        let held = |p: &Path| {
            fs::write(p, "leftover").unwrap();
            File::open(p).unwrap()
        };
        let reads = |mut f: File| {
            let mut s = String::new();
            f.read_to_string(&mut s).unwrap();
            s
        };
        // The index's part.
        let left = held(&logs.join("index.json.part"));
        let mut index = Index::load(logs);
        index.alive_at = 7;
        index.save().unwrap();
        assert_eq!(Index::load(logs).alive_at, 7);
        assert_eq!(reads(left), "leftover");
        // A compression's part.
        let name = "lodestar-20261023T101500.123Z.jsonl";
        fs::write(logs.join(name), "line\n").unwrap();
        let left = held(&logs.join(format!("{name}.gz.part")));
        assert!(compress(logs, name, &Mutex::new(index), 1 << 20).unwrap());
        assert!(logs.join(format!("{name}.gz")).is_file());
        assert_eq!(reads(left), "leftover");
    }

    #[test]
    fn leftovers_are_compressed_at_open() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("lodestar-20990101T000000.000Z.jsonl"),
            "left\n",
        )
        .unwrap();
        fs::write(
            dir.path()
                .join("lodestar-20990101T000000.000Z.jsonl.gz.part"),
            "junk",
        )
        .unwrap();
        let sink = FileSink::open(cfg(dir.path(), 1 << 20)).unwrap();
        sink.settle();
        let ns = names(dir.path());
        assert!(
            ns.contains(&"lodestar-20990101T000000.000Z.jsonl.gz".to_string()),
            "{ns:?}"
        );
        assert!(!ns.iter().any(|n| n.ends_with(".part")), "{ns:?}");
        assert_eq!(lines(dir.path()), ["left"]);
    }

    #[cfg(windows)]
    fn icacls(path: &Path, args: &[&str]) {
        let root = std::env::var_os("SystemRoot").unwrap();
        let out = std::process::Command::new(Path::new(&root).join("System32").join("icacls.exe"))
            .arg(path)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "icacls {args:?}: {}",
            String::from_utf8_lossy(&out.stdout)
        );
    }

    /// The owner and the DACL decide "Private" on Windows, never the
    /// index's `restricted` flag.
    #[cfg(windows)]
    #[test]
    fn windows_privacy_is_the_acl_not_the_index() {
        let tmp = tempfile::tempdir().unwrap();

        // A shared folder (Users may read it) with `"restricted": true`
        // planted in its index is still shared.
        let shared = tmp.path().join("shared");
        fs::create_dir(&shared).unwrap();
        icacls(&shared, &["/grant", "*S-1-5-32-545:(OI)(CI)RX"]);
        fs::write(
            shared.join(INDEX),
            r#"{"files":{},"alive_at":0,"restricted":true}"#,
        )
        .unwrap();
        assert_eq!(folder(&shared).unwrap(), Folder::Shared);
        assert!(FileSink::open(cfg(&shared, 1 << 20)).unwrap().shared);

        // A folder Lodestar made is private; a corrupt index rebuilt and
        // saved doesn't make it shared, now or at the next start.
        let made = tmp.path().join("made");
        assert_eq!(folder(&made).unwrap(), Folder::Private);
        assert_eq!(Index::load(&made).restricted, Some(true));
        assert_eq!(crate::windows::acl::log_folder(&made), Ok(()));
        fs::write(made.join(INDEX), "{corrupt").unwrap();
        let rebuilt = Index::load(&made);
        assert_eq!(rebuilt.restricted, None, "unknown, never false");
        rebuilt.save().unwrap();
        assert!(
            !fs::read_to_string(made.join(INDEX))
                .unwrap()
                .contains("restricted")
        );
        assert_eq!(folder(&made).unwrap(), Folder::Private);
        let sink = FileSink::open(cfg(&made, 1 << 20)).unwrap();
        assert!(!sink.shared);
        drop(sink);
        assert!(!FileSink::open(cfg(&made, 1 << 20)).unwrap().shared);

        // The service's logs folder: made inside the private data folder
        // (as `windows::logfile` makes it), inheriting its ACL.
        let data = tmp.path().join("data");
        fs::create_dir(&data).unwrap();
        let own = crate::windows::acl::process_sid().expect("whoami");
        let grant = format!("*{own}:(OI)(CI)F");
        icacls(
            &data,
            &[
                "/inheritance:r",
                "/grant:r",
                "*S-1-5-18:(OI)(CI)F",
                "*S-1-5-32-544:(OI)(CI)F",
                &grant,
            ],
        );
        let log = crate::windows::logfile::path(&data);
        let logs = log.parent().unwrap();
        fs::create_dir_all(logs).unwrap();
        assert_eq!(crate::windows::acl::log_folder(logs), Ok(()));
        assert_eq!(folder(logs).unwrap(), Folder::Private);
    }
}
