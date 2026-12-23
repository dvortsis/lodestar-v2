//! PUID/PGID: dropping root at start-up (architecture §11).
//!
//! The distroless image has no shell, so there's no entrypoint script to
//! switch users; the binary does it itself. Started as root on Linux, it
//! takes `PUID`/`PGID` (default 65532, distroless `nonroot`), makes the data
//! directory theirs, then sets the supplementary groups, gid and uid, in that
//! order, and checks that root can't be regained. It runs first in `main`:
//! before the config file is read, any socket is bound or any thread is
//! spawned. Started as anyone else, it changes nothing.
//!
//! The ids are set with the raw per-thread syscalls (the workspace forbids
//! `unsafe`, so libc's process-wide wrappers are out). That is the whole
//! process only while it has one thread, so the drop refuses to run unless
//! `/proc/self/task` holds exactly one; threads spawned later inherit the
//! dropped ids.
// Most of this is the Linux drop; elsewhere only the tests use it.
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use std::path::{Path, PathBuf};

/// The image's default account: distroless `nonroot`.
pub const DEFAULT_ID: u32 = 65532;

/// The ids to switch to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ids {
    pub uid: u32,
    pub gid: u32,
}

/// What the drop prepares before switching.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// `serve`, `import-bitmagnet` and the maintenance commands that write
    /// in the data directory (`backup`, `rollback`, `vacuum`, `reindex`):
    /// the data directory is made the target account's first.
    DataDir,
    /// `worker`: as [`Scope::DataDir`], for the worker's own folder; only
    /// what a refusal says differs.
    WorkerDir,
    /// `healthcheck` and `stats`: switch only; they never write.
    ProcessOnly,
}

/// What was done, logged once logging is up (the config, which sets the
/// log filter, is read only after the drop).
#[derive(Debug, Default)]
pub struct Report {
    lines: Vec<Line>,
    /// The directory whose ownership was checked, if any.
    data_dir: Option<PathBuf>,
}

/// One thing the drop did. Its `Display` is the text the tests read; the
/// log gets the catalogued event, the path as a typed field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Line {
    /// Not root: `PUID`/`PGID` asked for other ids than these.
    IdsIgnored {
        uid: u32,
        gid: u32,
    },
    /// The data directory was the target account's already.
    Owned {
        dir: PathBuf,
        ids: Ids,
    },
    /// The data directory was handed to the target account.
    Chowned {
        dir: PathBuf,
        from: (u32, u32),
        ids: Ids,
        changed: u64,
        hard_links: u64,
        special: u64,
        too_deep: u64,
    },
    /// Root, allowed by `LODESTAR_ALLOW_ROOT=1`.
    Root {
        gid: Option<u32>,
    },
    Dropped {
        ids: Ids,
    },
    /// The restart proof's witness directory (`LODESTAR_DHT_WITNESS_DIR`,
    /// CR-0d): `changed` entries handed over, or why it was left as it is.
    /// Never fatal: a witness the run can't write only costs it a resume.
    Witness {
        dir: PathBuf,
        ids: Ids,
        changed: u64,
        /// Why it was left: a kind for the log, and the reason.
        skipped: Option<(&'static str, String)>,
    },
    /// The companion-files folder (`/companions`, X-gluetun-templates-
    /// hostfile): gluetun's post-rules saved there as root (`written`, or
    /// already in place), or why it was left. Never fatal: without it you
    /// save gluetun's post-rules yourself.
    Companions {
        dir: PathBuf,
        written: bool,
        skipped: Option<(&'static str, String)>,
    },
}

impl std::fmt::Display for Line {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Line::IdsIgnored { uid, gid } => write!(
                f,
                "PUID/PGID are ignored: running as {uid}:{gid}, not root, so the ids can't \
                 change (with docker --user, the data directory must already be writable \
                 by that account)"
            ),
            Line::Owned { dir, ids } => write!(
                f,
                "data directory {} is owned by {}:{}",
                dir.display(),
                ids.uid,
                ids.gid
            ),
            Line::Chowned {
                dir,
                from,
                ids,
                changed,
                hard_links,
                special,
                too_deep,
            } => {
                write!(
                    f,
                    "data directory {} was owned by {}:{}; changed {changed} entries to {}:{}",
                    dir.display(),
                    from.0,
                    from.1,
                    ids.uid,
                    ids.gid
                )?;
                for (n, what) in [
                    (hard_links, "hard-linked files"),
                    (special, "device, fifo or socket entries"),
                    (too_deep, "directories nested too deep"),
                ] {
                    if *n > 0 {
                        write!(f, "; left {n} {what} unchanged")?;
                    }
                }
                Ok(())
            }
            Line::Root { gid: Some(gid) } => write!(
                f,
                "running as root (PUID=0 with LODESTAR_ALLOW_ROOT=1, PGID={gid}): privileges \
                 were not dropped"
            ),
            Line::Root { gid: None } => {
                f.write_str("running as root (LODESTAR_ALLOW_ROOT=1): privileges were not dropped")
            }
            Line::Dropped { ids } => write!(
                f,
                "dropped root: running as {}:{} with no supplementary groups",
                ids.uid, ids.gid
            ),
            Line::Witness {
                dir,
                skipped: Some((_, why)),
                ..
            } => write!(
                f,
                "witness directory {} left as it is: {why}",
                dir.display()
            ),
            Line::Witness {
                dir, ids, changed, ..
            } => write!(
                f,
                "witness directory {}: {changed} entries changed to {}:{}",
                dir.display(),
                ids.uid,
                ids.gid
            ),
            Line::Companions {
                dir,
                skipped: Some((_, why)),
                ..
            } => write!(
                f,
                "companion-files folder {} left as it is: {why}",
                dir.display()
            ),
            Line::Companions { dir, written, .. } => write!(
                f,
                "companion-files folder {}: gluetun's post-rules {}",
                dir.display(),
                if *written {
                    "saved"
                } else {
                    "already in place"
                }
            ),
        }
    }
}

impl Line {
    fn log(&self) {
        use crate::logging::events;
        use lodestar_log::{Count, Path as LogPath, log_event};
        let id = |n: u32| Count(u64::from(n));
        match self {
            Line::IdsIgnored { uid, gid } => {
                log_event!(events::SYSTEM_IDS_IGNORED, uid = id(*uid), gid = id(*gid))
            }
            Line::Owned { dir, ids } => log_event!(
                events::SYSTEM_DATA_DIR_OWNED,
                path = LogPath::new(dir),
                uid = id(ids.uid),
                gid = id(ids.gid)
            ),
            Line::Chowned {
                dir,
                from,
                ids,
                changed,
                hard_links,
                special,
                too_deep,
            } => log_event!(
                events::SYSTEM_DATA_DIR_CHOWNED,
                path = LogPath::new(dir),
                from_uid = id(from.0),
                from_gid = id(from.1),
                uid = id(ids.uid),
                gid = id(ids.gid),
                changed = *changed,
                hard_links_left = *hard_links,
                special_left = *special,
                too_deep_left = *too_deep
            ),
            Line::Root { gid: Some(gid) } => log_event!(events::SYSTEM_ROOT, gid = id(*gid)),
            Line::Root { gid: None } => log_event!(events::SYSTEM_ROOT),
            Line::Dropped { ids } => log_event!(
                events::SYSTEM_DROPPED_ROOT,
                uid = id(ids.uid),
                gid = id(ids.gid)
            ),
            Line::Witness {
                dir,
                ids,
                changed,
                skipped: None,
            } => log_event!(
                events::SYSTEM_WITNESS_DIR,
                path = LogPath::new(dir),
                uid = id(ids.uid),
                gid = id(ids.gid),
                changed = *changed
            ),
            // The reason can name a path: its kind only.
            Line::Witness {
                dir,
                skipped: Some((kind, _)),
                ..
            } => log_event!(
                events::SYSTEM_WITNESS_DIR_LEFT,
                path = LogPath::new(dir),
                error = lodestar_log::Error::kind(kind)
            ),
            Line::Companions {
                dir,
                written,
                skipped: None,
            } => log_event!(
                events::SYSTEM_COMPANIONS_DIR,
                path = LogPath::new(dir),
                changed = u64::from(*written)
            ),
            // The reason can name a path: its kind only.
            Line::Companions {
                dir,
                skipped: Some((kind, _)),
                ..
            } => log_event!(
                events::SYSTEM_COMPANIONS_DIR_LEFT,
                path = LogPath::new(dir),
                error = lodestar_log::Error::kind(kind)
            ),
        }
    }
}

impl Report {
    pub fn log(&self, data_dir: &Path) {
        for line in &self.lines {
            line.log();
        }
        if let Some(checked) = &self.data_dir
            && checked != data_dir
        {
            lodestar_log::log_event!(
                crate::logging::events::SYSTEM_DATA_DIR_MISMATCH,
                path = lodestar_log::Path::new(data_dir),
                checked = lodestar_log::Path::new(checked)
            );
        }
    }

    /// Not started as root: `PUID`/`PGID` can't apply. One line if they ask
    /// for ids other than the current ones.
    fn unprivileged(puid: Option<&str>, pgid: Option<&str>, uid: u32, gid: u32) -> Report {
        let differs = |v: Option<&str>, current: u32| {
            v.is_some_and(|v| !v.is_empty() && v.parse::<u32>().ok() != Some(current))
        };
        let mut report = Report::default();
        if differs(puid, uid) || differs(pgid, gid) {
            report.lines.push(Line::IdsIgnored { uid, gid });
        }
        report
    }
}

/// Parses and validates `PUID`/`PGID`. Unset or empty means [`DEFAULT_ID`];
/// 0 (root) needs `allow_root`.
pub fn parse_ids(puid: Option<&str>, pgid: Option<&str>, allow_root: bool) -> Result<Ids, String> {
    Ok(Ids {
        uid: parse_id("PUID", puid, allow_root)?,
        gid: parse_id("PGID", pgid, allow_root)?,
    })
}

fn parse_id(name: &str, value: Option<&str>, allow_root: bool) -> Result<u32, String> {
    let Some(v) = value.filter(|v| !v.is_empty()) else {
        return Ok(DEFAULT_ID);
    };
    // Digits only: no sign, space or hex, which `u32::from_str` would
    // partly accept.
    if !v.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("{name}={v:?} is not a number"));
    }
    let id: u32 = v
        .parse()
        .map_err(|_| format!("{name}={v:?} is out of range"))?;
    if id == u32::MAX {
        // (uid_t)-1 means "leave unchanged" to the set*id calls.
        return Err(format!("{name}={id} is reserved"));
    }
    if id == 0 && !allow_root {
        return Err(format!(
            "{name}=0 would keep root; set LODESTAR_ALLOW_ROOT=1 if you really mean it"
        ));
    }
    Ok(id)
}

/// The data directory as the config will see it from the environment.
/// `config.toml` can't be read yet: it lives in the directory, and nothing
/// under it is opened as root. [`Report::log`] warns if the file moves it.
fn env_data_dir(env: &impl Fn(&str) -> Option<String>) -> PathBuf {
    env("LODESTAR_DATA_DIR")
        .filter(|v| !v.is_empty())
        .map_or_else(|| PathBuf::from("data"), PathBuf::from)
}

/// Drops root if the process has it. Any error must abort start-up.
pub fn run(scope: Scope, env: impl Fn(&str) -> Option<String>) -> Result<Report, String> {
    imp::run(scope, &env)
}

/// Reads a `Key:\tvalue` line of `/proc/<pid>/status`.
fn status_field<'a>(status: &'a str, key: &str) -> Option<&'a str> {
    status
        .lines()
        .find_map(|line| line.strip_prefix(key)?.strip_prefix(':').map(|v| v.trim()))
}

#[cfg(target_os = "linux")]
mod imp {
    use std::ffi::CStr;
    use std::os::fd::{AsFd, OwnedFd};
    use std::path::Path;

    use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags};
    use rustix::process::{Gid, Uid, getegid, geteuid, getgid, getgroups, getuid};
    use rustix::thread::{
        set_thread_gid, set_thread_groups, set_thread_res_gid, set_thread_res_uid, set_thread_uid,
    };

    use super::{Ids, Line, Report, Scope, env_data_dir, parse_ids, status_field};
    use crate::data_dir::owner::{self, Found, Owner, Role};

    /// Deeper than anything Lodestar writes; past it, nothing is changed.
    const MAX_DEPTH: usize = 32;

    pub(super) fn run(
        scope: Scope,
        env: &impl Fn(&str) -> Option<String>,
    ) -> Result<Report, String> {
        let (puid, pgid) = (env("PUID"), env("PGID"));
        if !geteuid().is_root() {
            return Ok(Report::unprivileged(
                puid.as_deref(),
                pgid.as_deref(),
                getuid().as_raw(),
                getgid().as_raw(),
            ));
        }
        let allow_root = env("LODESTAR_ALLOW_ROOT").as_deref() == Some("1");
        let ids = parse_ids(puid.as_deref(), pgid.as_deref(), allow_root)?;
        single_thread()?;
        if ids.uid != 0 {
            // Before anything is changed: a drop that can't happen mustn't
            // leave the data directory handed over.
            can_drop(&proc_status()?)?;
        }
        let mut report = Report::default();
        if scope != Scope::ProcessOnly {
            let role = match scope {
                Scope::WorkerDir => Role::Worker,
                _ => Role::Server,
            };
            let dir = env_data_dir(env);
            report.lines.push(chown_data_dir(&dir, ids, role)?);
            // The restart proof's witness, which the image keeps outside
            // the data directory (CR-0d §1.5). Never fatal.
            if let Some(w) = env("LODESTAR_DHT_WITNESS_DIR").filter(|w| !w.is_empty()) {
                report.lines.push(chown_witness_dir(Path::new(&w), ids));
            }
            // The companion-files mount: gluetun's post-rules, saved as
            // root so the dropped process can't change them. Never fatal.
            report.lines.push(save_companions_rules(
                Path::new(crate::companions::CONTAINER_COMPANIONS),
                &dir,
                geteuid().as_raw(),
                &crate::companions::post_rules::read_mountinfo(),
                lodestar_companions::builtin()
                    .ok()
                    .map(crate::companions::companion_names)
                    .as_deref(),
            ));
            report.data_dir = Some(dir);
        }
        if ids.uid == 0 {
            report.lines.push(Line::Root { gid: Some(ids.gid) });
            return Ok(report);
        }
        drop_to(ids)?;
        if let Some(dir) = &report.data_dir {
            reachable(dir, ids)?;
            report.lines.push(Line::Dropped { ids });
        }
        Ok(report)
    }

    /// CAP_SETGID (6) and CAP_SETUID (7): what setgroups and setres*id need.
    /// Root can lack them (compose `cap_drop: ALL`).
    pub(super) fn can_drop(status: &str) -> Result<(), String> {
        const NEEDED: u64 = 1 << 6 | 1 << 7;
        let eff = status_field(status, "CapEff")
            .and_then(|v| u64::from_str_radix(v, 16).ok())
            .ok_or("/proc/self/status has no readable CapEff")?;
        if eff & NEEDED == NEEDED {
            Ok(())
        } else {
            Err(
                "started as root without the SETUID/SETGID capabilities, so it can't \
                 switch to PUID/PGID: keep those capabilities, or run with \
                 --user <uid>:<gid> instead"
                    .into(),
            )
        }
    }

    /// After the drop, the new account must reach the directory it now
    /// owns; a parent it can't enter is the usual reason it can't.
    fn reachable(dir: &Path, ids: Ids) -> Result<(), String> {
        use rustix::fs::Access;
        rustix::fs::access(dir, Access::READ_OK | Access::WRITE_OK | Access::EXEC_OK).map_err(|e| {
            format!(
                "the data directory {} belongs to {}:{} but that user can't open it \
                     ({e}): a parent folder doesn't let it in. Give the parent folders \
                     execute permission for others (chmod o+x <folder>), or move the data \
                     directory somewhere that user can reach",
                dir.display(),
                ids.uid,
                ids.gid
            )
        })
    }

    fn proc_status() -> Result<String, String> {
        std::fs::read_to_string("/proc/self/status")
            .map_err(|e| format!("reading /proc/self/status: {e}"))
    }

    /// The set*id syscalls below change one thread; the drop is only
    /// process-wide while there is no other.
    fn single_thread() -> Result<(), String> {
        let tasks = std::fs::read_dir("/proc/self/task")
            .map_err(|e| format!("reading /proc/self/task: {e}"))?
            .count();
        if tasks == 1 {
            Ok(())
        } else {
            Err(format!(
                "{tasks} threads are running; privileges must be dropped before any start"
            ))
        }
    }

    pub(super) fn drop_to(ids: Ids) -> Result<(), String> {
        let (uid, gid) = (Uid::from_raw(ids.uid), Gid::from_raw(ids.gid));
        set_thread_groups(&[]).map_err(|e| format!("setgroups([]): {e}"))?;
        set_thread_res_gid(gid, gid, gid).map_err(|e| format!("setgid({}): {e}", ids.gid))?;
        set_thread_res_uid(uid, uid, uid).map_err(|e| format!("setuid({}): {e}", ids.uid))?;
        verify(ids, &proc_status()?)?;
        // Nothing exec'd later can gain privileges through set-id bits or
        // file capabilities. Threads spawned from here inherit it.
        rustix::thread::set_no_new_privs(true).map_err(|e| format!("no_new_privs: {e}"))
    }

    /// The drop happened and can't be undone.
    fn verify(ids: Ids, status: &str) -> Result<(), String> {
        let (uid, gid) = (Uid::from_raw(ids.uid), Gid::from_raw(ids.gid));
        if getuid() != uid || geteuid() != uid || getgid() != gid || getegid() != gid {
            return Err(format!(
                "ids after the drop are {}/{}:{}/{}, not {}:{}",
                getuid().as_raw(),
                geteuid().as_raw(),
                getgid().as_raw(),
                getegid().as_raw(),
                ids.uid,
                ids.gid
            ));
        }
        let groups = getgroups().map_err(|e| format!("getgroups: {e}"))?;
        if !groups.is_empty() {
            return Err(format!("{} supplementary groups remain", groups.len()));
        }
        if set_thread_uid(Uid::ROOT).is_ok() || set_thread_res_uid(None, Uid::ROOT, None).is_ok() {
            return Err("setuid(0) still succeeds after the drop".into());
        }
        if ids.gid != 0 && set_thread_gid(Gid::ROOT).is_ok() {
            return Err("setgid(0) still succeeds after the drop".into());
        }
        check_no_caps(status)
    }

    /// No capability survives in the permitted, effective or ambient sets.
    pub(super) fn check_no_caps(status: &str) -> Result<(), String> {
        for key in ["CapPrm", "CapEff", "CapAmb"] {
            match status_field(status, key) {
                Some(v) if !v.is_empty() && v.bytes().all(|b| b == b'0') => {}
                Some(v) => return Err(format!("{key} is {v} after the drop")),
                // CapAmb is missing before Linux 4.3; there's no ambient set.
                None if key == "CapAmb" => {}
                None => return Err(format!("/proc/self/status has no {key}")),
            }
        }
        Ok(())
    }

    /// What stopped the hand-over, and whether it was for lack of
    /// permission.
    #[derive(Debug)]
    pub(super) struct Stopped {
        text: String,
        denied: bool,
    }

    impl Stopped {
        fn at(what: String, e: rustix::io::Errno) -> Stopped {
            use rustix::io::Errno;
            Stopped {
                text: format!("{what}: {e}"),
                denied: matches!(e, Errno::ACCESS | Errno::PERM),
            }
        }
    }

    #[derive(Debug, Default, PartialEq, Eq)]
    pub(super) struct Walk {
        pub changed: u64,
        /// Regular files with other hard links: one could be a file outside
        /// the directory.
        pub hard_links: u64,
        /// Devices, fifos and sockets.
        pub special: u64,
        pub too_deep: u64,
    }

    /// Makes `dir` (created if missing) the target account's. The tree is
    /// walked only if the directory itself has another owner, so a large
    /// index isn't rescanned on every start.
    pub(super) fn chown_data_dir(dir: &Path, ids: Ids, role: Role) -> Result<Line, String> {
        let shown = dir.display();
        match std::fs::symlink_metadata(dir) {
            Ok(m) if m.file_type().is_symlink() => {
                return Err(format!(
                    "the data directory {shown} is a symlink; set LODESTAR_DATA_DIR to the \
                     directory it points to"
                ));
            }
            Ok(m) if !m.is_dir() => return Err(format!("{shown} is not a directory")),
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                crate::data_dir::ensure(dir).map_err(|e| format!("creating {shown}: {e}"))?;
            }
            Err(e) => return Err(format!("{shown}: {e}")),
        }
        // O_NOFOLLOW: a symlink swapped in since the check fails here. The
        // owner is read through an O_PATH descriptor, which needs no read
        // access: root without DAC_OVERRIDE (a container under `cap_drop:
        // ALL`) can't open an owner-only folder it doesn't own for reading,
        // and a folder already the target account's is never opened so.
        let path_fd = rustix::fs::open(
            dir,
            OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|e| format!("opening {shown}: {e}"))?;
        let st = rustix::fs::fstat(&path_fd).map_err(|e| format!("{shown}: {e}"))?;
        if !needs_handing_over((st.st_uid, st.st_gid), ids) {
            return Ok(Line::Owned {
                dir: dir.to_path_buf(),
                ids,
            });
        }
        // What stopped the hand-over: the owner and the fix, when it wasn't
        // allowed (a container without CHOWN, a network share).
        let owner = Owner(st.st_uid, st.st_gid);
        let need = Owner(ids.uid, ids.gid);
        let stopped = |s: Stopped, sure| match s.denied {
            true => {
                let found = Found::NotHandedOver { owner, sure };
                format!("{}\n({})", owner::message(dir, &found, need, role), s.text)
            }
            false => s.text,
        };
        // Read access only now that the tree must be walked: the same
        // directory, opened through the O_PATH descriptor.
        let fd = rustix::fs::openat(
            &path_fd,
            c".",
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|e| stopped(Stopped::at(format!("opening {shown}"), e), false))?;
        drop(path_fd);
        let root = rustix::fs::stat("/").map_err(|e| format!("stat /: {e}"))?;
        if crate::data_dir::same_dir(&st, &root) {
            return Err(format!(
                "the data directory {shown} is the filesystem root; refusing to chown it"
            ));
        }
        looks_like_data(fd.as_fd(), dir, owner, need, role)?;
        // The directory itself last: a walk that fails part-way is retried
        // on the next start, which only walks while its owner differs.
        let mut walk = Walk::default();
        chown_tree(fd.as_fd(), dir, ids, 0, &mut walk)
            .map_err(|s| stopped(s, owner::sure(fd.as_fd(), need)))?;
        rustix::fs::fchown(
            &fd,
            Some(Uid::from_raw(ids.uid)),
            Some(Gid::from_raw(ids.gid)),
        )
        .map_err(|e| {
            stopped(
                Stopped::at(format!("chown {shown}"), e),
                owner::sure(fd.as_fd(), need),
            )
        })?;
        walk.changed += 1;
        Ok(Line::Chowned {
            dir: dir.to_path_buf(),
            from: (st.st_uid, st.st_gid),
            ids,
            changed: walk.changed,
            hard_links: walk.hard_links,
            special: walk.special,
            too_deep: walk.too_deep,
        })
    }

    /// Whether a data directory owned by `owner` must be handed to `ids`
    /// (walked and chowned): only when the directory itself has another
    /// owner. One already theirs is left as it is, and isn't opened for
    /// reading.
    pub(super) fn needs_handing_over(owner: (u32, u32), ids: Ids) -> bool {
        owner != (ids.uid, ids.gid)
    }

    /// Hands the restart witness directory to `ids`: the directory and the
    /// regular `.gen` files directly in it, nothing else, nothing deeper.
    /// Unlike the data directory it holds no `lodestar.db`, so
    /// [`looks_like_data`] can't vouch for it. A directory holding
    /// anything but `.gen` names isn't one, so a mistyped
    /// `LODESTAR_DHT_WITNESS_DIR` (`/etc`, a share) is never handed over.
    /// Every entry is opened without following links and changed through
    /// that descriptor, as in [`chown_tree`]. A problem leaves the
    /// directory as it is and says why: the run then has no witness and
    /// suppresses, which is safe.
    pub(super) fn chown_witness_dir(dir: &Path, ids: Ids) -> Line {
        let left = |kind: &'static str, why: String| Line::Witness {
            dir: dir.to_path_buf(),
            ids,
            changed: 0,
            skipped: Some((kind, why)),
        };
        match std::fs::symlink_metadata(dir) {
            Ok(m) if m.file_type().is_symlink() => return left("link", "it is a symlink".into()),
            Ok(m) if !m.is_dir() => return left("not_dir", "it is not a directory".into()),
            Ok(_) => {}
            Err(e) => return left("open", e.to_string()),
        }
        // As in chown_data_dir: the owner is read through an O_PATH
        // descriptor, which needs no read access, so a directory already
        // theirs is never opened for reading (root may lack DAC_OVERRIDE).
        let path_fd = match rustix::fs::open(
            dir,
            OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(fd) => fd,
            Err(e) => return left("open", format!("opening it: {e}")),
        };
        let (Ok(st), Ok(root)) = (rustix::fs::fstat(&path_fd), rustix::fs::stat("/")) else {
            return left("open", "it can't be examined".into());
        };
        if crate::data_dir::same_dir(&st, &root) {
            return left("root", "it is the filesystem root".into());
        }
        if !needs_handing_over((st.st_uid, st.st_gid), ids) {
            return Line::Witness {
                dir: dir.to_path_buf(),
                ids,
                changed: 0,
                skipped: None,
            };
        }
        let fd = match rustix::fs::openat(
            &path_fd,
            c".",
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(fd) => fd,
            Err(e) => return left("open", format!("opening it: {e}")),
        };
        drop(path_fd);
        // Every name first: nothing changes unless all are witnesses.
        let Ok(mut entries) = Dir::read_from(&fd) else {
            return left("open", "it can't be read".into());
        };
        let mut names = Vec::new();
        while let Some(entry) = entries.read() {
            let Ok(entry) = entry else {
                return left("open", "it can't be read".into());
            };
            let name = entry.file_name();
            if matches!(name.to_bytes(), b"." | b"..") {
                continue;
            }
            if !name.to_bytes().ends_with(b".gen") {
                return left(
                    "foreign",
                    format!(
                        "it holds {}, not only restart witnesses (*.gen)",
                        name.to_string_lossy()
                    ),
                );
            }
            names.push(name.to_owned());
        }
        let (uid, gid) = (Uid::from_raw(ids.uid), Gid::from_raw(ids.gid));
        let mut changed = 0;
        for name in &names {
            let Ok(f) = rustix::fs::openat(
                &fd,
                name.as_c_str(),
                OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            ) else {
                continue;
            };
            let Ok(fst) = rustix::fs::fstat(&f) else {
                continue;
            };
            let regular = FileType::from_raw_mode(fst.st_mode) == FileType::RegularFile;
            if regular
                // As in chown_tree: fs.protected_hardlinks keeps others'
                // files from being linked in; a link count above 1 is left.
                && fst.st_nlink <= 1
                && (fst.st_uid, fst.st_gid) != (ids.uid, ids.gid)
                && rustix::fs::chownat(&f, c"", Some(uid), Some(gid), AtFlags::EMPTY_PATH).is_ok()
            {
                changed += 1;
            }
        }
        if let Err(e) = rustix::fs::fchown(&fd, Some(uid), Some(gid)) {
            return left("chown", format!("chown: {e}"));
        }
        changed += 1;
        Line::Witness {
            dir: dir.to_path_buf(),
            ids,
            changed,
            skipped: None,
        }
    }

    /// Saves gluetun's post-rules in the companion-files folder `dir`, as
    /// the current (root) user, so Lodestar, once dropped, can read them
    /// but not change them: gluetun runs every rule as root.
    ///
    /// `dir` must be a real folder (not a link, not `/`), apart from the
    /// data folder `data` (not it by identity, not overlapping its path),
    /// owned by `owner` and writable by no one else (so its `gluetun`
    /// can't be swapped later), and holding nothing but `gluetun`. It must
    /// also be a mount of its own, apart on the host from the data folder
    /// and every other folder mounted here (`mountinfo`, see
    /// [`crate::companions::post_rules::mounts_apart`]). A mount of a whole
    /// share or of the data folder is never written to. `gluetun` is
    /// created (0755) when
    /// it's missing; one that exists must be a real folder owned by `owner`
    /// (root in production). Nothing is chowned, chmodded or deleted that
    /// this didn't create. The file is written only when it doesn't hold
    /// exactly the rules (a new install, or an upgrade that changes them),
    /// through [`crate::companions::post_rules::write`].
    ///
    /// Anything else leaves it as it is and says why. It never creates
    /// `dir` and never stops start-up.
    pub(super) fn save_companions_rules(
        dir: &Path,
        data: &Path,
        owner: u32,
        mountinfo: &str,
        names: Option<&[&str]>,
    ) -> Line {
        use crate::companions::post_rules::{self, Found};
        let left = |kind: &'static str, why: String| Line::Companions {
            dir: dir.to_path_buf(),
            written: false,
            skipped: Some((kind, why)),
        };
        match std::fs::symlink_metadata(dir) {
            Ok(m) if m.file_type().is_symlink() => return left("link", "it is a symlink".into()),
            Ok(m) if !m.is_dir() => return left("not_dir", "it is not a directory".into()),
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return left("missing", "it isn't mounted".into());
            }
            Err(e) => return left("open", e.to_string()),
        }
        let Ok(fd) = post_rules::open_dir(dir) else {
            return left("open", "it can't be opened".into());
        };
        let (Ok(st), Ok(root)) = (rustix::fs::fstat(&fd), rustix::fs::stat("/")) else {
            return left("open", "it can't be examined".into());
        };
        if (st.st_dev, st.st_ino) == (root.st_dev, root.st_ino) {
            return left("root", "it is the filesystem root".into());
        }
        // Writable by anyone but `owner`, they could swap `gluetun` for
        // their own after this runs: gluetun would then mount their file.
        // Docker makes a missing host folder root's, 0755.
        if !post_rules::locked(&st, owner) {
            return left(
                "owner",
                format!(
                    "it belongs to uid {} or others can write it, so its contents could be swapped",
                    st.st_uid
                ),
            );
        }
        // Apart from the data folder, by identity and by path.
        if let Ok(d) = rustix::fs::stat(data)
            && (d.st_dev, d.st_ino) == (st.st_dev, st.st_ino)
        {
            return left("data", "it is the data directory".into());
        }
        if let (Ok(c), Ok(d)) = (std::fs::canonicalize(dir), std::fs::canonicalize(data))
            && (c.starts_with(&d) || d.starts_with(&c))
        {
            return left("data", "it overlaps the data directory".into());
        }
        // Apart from the data folder and every other folder mounted here,
        // on the host: a nested mount can't be seen by path or inode.
        // Without the catalogue the companion-folder check can't run:
        // refuse rather than skip it.
        let Some(names) = names else {
            return left(
                "mounts",
                "the companion catalogue couldn't be loaded".into(),
            );
        };
        if let Err((kind, why)) = post_rules::mounts_apart(mountinfo, dir, data, names) {
            return left(kind, why);
        }
        // Nothing but `gluetun`.
        let Ok(mut entries) = Dir::read_from(&fd) else {
            return left("open", "it can't be read".into());
        };
        while let Some(entry) = entries.read() {
            let Ok(entry) = entry else {
                return left("open", "it can't be read".into());
            };
            let name = entry.file_name().to_bytes();
            if !matches!(name, b"." | b".." | b"gluetun") {
                return left(
                    "foreign",
                    // Escaped: a name can hold control characters.
                    format!(
                        "it holds {}, not only gluetun's post-rules",
                        name.escape_ascii()
                    ),
                );
            }
        }
        let g = match post_rules::gluetun_dir(fd.as_fd()) {
            Ok((g, _)) => g,
            Err(rustix::io::Errno::LOOP | rustix::io::Errno::NOTDIR) => {
                return left("foreign", "its gluetun entry isn't a folder".into());
            }
            Err(e) => return left("write", format!("its gluetun folder: {e}")),
        };
        match rustix::fs::fstat(&g) {
            Ok(gst) if post_rules::locked(&gst, owner) => {}
            Ok(gst) => {
                return left(
                    "owner",
                    format!(
                        "its gluetun folder belongs to uid {} or others can write it",
                        gst.st_uid
                    ),
                );
            }
            Err(_) => return left("open", "its gluetun folder can't be examined".into()),
        }
        match post_rules::found(g.as_fd()) {
            Ok(Found::Rules) => Line::Companions {
                dir: dir.to_path_buf(),
                written: false,
                skipped: None,
            },
            Ok(Found::Missing | Found::Other) => match post_rules::write(g.as_fd()) {
                Ok(()) => Line::Companions {
                    dir: dir.to_path_buf(),
                    written: true,
                    skipped: None,
                },
                Err(e) => left("write", format!("writing the post-rules: {e}")),
            },
            Err(e) => left("open", format!("reading the post-rules: {e}")),
        }
    }

    /// A directory is only handed over whole if it is empty or plainly
    /// Lodestar's ([`crate::data_dir::looks_like_data`]), so a mistyped
    /// LODESTAR_DATA_DIR (`/srv`, `/var/lib`) can't give a whole tree away.
    pub(super) fn looks_like_data(
        dir: rustix::fd::BorrowedFd<'_>,
        path: &Path,
        owner: Owner,
        need: Owner,
        role: Role,
    ) -> Result<(), String> {
        match crate::data_dir::looks_like_data(dir) {
            Ok(true) => Ok(()),
            Ok(false) => {
                // Refused either way; a worker's own folder gets its fix.
                let workers = role == Role::Worker
                    && matches!(crate::data_dir::looks_like_a_workers(dir), Ok(true));
                let found = match workers {
                    true => Found::Folder {
                        owner,
                        sure: owner::sure(dir, need),
                    },
                    false => Found::OthersFiles(owner, owner::entries(dir)),
                };
                Err(owner::message(path, &found, need, role))
            }
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }

    /// Every entry is opened without following symlinks, then checked and
    /// changed through that descriptor, so nothing swapped in between
    /// the check and the change is touched, and nothing outside `dir` is
    /// reached through a link.
    pub(super) fn chown_tree(
        dir: rustix::fd::BorrowedFd<'_>,
        path: &Path,
        ids: Ids,
        depth: usize,
        walk: &mut Walk,
    ) -> Result<(), Stopped> {
        let (uid, gid) = (Uid::from_raw(ids.uid), Gid::from_raw(ids.gid));
        let fail = |what: &str, name: &CStr, e: rustix::io::Errno| {
            let at = path.join(name.to_string_lossy().as_ref());
            Stopped::at(format!("{what} {}", at.display()), e)
        };
        let here = |e| Stopped::at(path.display().to_string(), e);
        let mut entries = Dir::read_from(dir).map_err(here)?;
        while let Some(entry) = entries.read() {
            let entry = entry.map_err(here)?;
            let name = entry.file_name();
            if name == c"." || name == c".." {
                continue;
            }
            let fd: OwnedFd = rustix::fs::openat(
                dir,
                name,
                OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .map_err(|e| fail("opening", name, e))?;
            let st = rustix::fs::fstat(&fd).map_err(|e| fail("stat", name, e))?;
            let kind = FileType::from_raw_mode(st.st_mode);
            match kind {
                FileType::Directory | FileType::Symlink => {}
                FileType::RegularFile if st.st_nlink <= 1 => {}
                FileType::RegularFile => {
                    walk.hard_links += 1;
                    continue;
                }
                _ => {
                    walk.special += 1;
                    continue;
                }
            }
            if (st.st_uid, st.st_gid) != (ids.uid, ids.gid) {
                // An O_PATH descriptor with AT_EMPTY_PATH: the inode just
                // checked, or the link itself for a symlink.
                rustix::fs::chownat(&fd, c"", Some(uid), Some(gid), AtFlags::EMPTY_PATH)
                    .map_err(|e| fail("chown", name, e))?;
                walk.changed += 1;
            }
            if kind == FileType::Directory {
                if depth + 1 >= MAX_DEPTH {
                    walk.too_deep += 1;
                    continue;
                }
                let sub = rustix::fs::openat(
                    &fd,
                    c".",
                    OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
                    Mode::empty(),
                )
                .map_err(|e| fail("opening", name, e))?;
                let child = path.join(name.to_string_lossy().as_ref());
                chown_tree(sub.as_fd(), &child, ids, depth + 1, walk)?;
            }
        }
        Ok(())
    }
}

#[cfg(all(unix, not(target_os = "linux")))]
mod imp {
    use super::{Line, Report, Scope};

    /// No per-thread set*id syscalls without `unsafe` here: root is refused
    /// rather than kept quietly.
    pub(super) fn run(
        _scope: Scope,
        env: &impl Fn(&str) -> Option<String>,
    ) -> Result<Report, String> {
        use rustix::process::{geteuid, getgid, getuid};
        let (puid, pgid) = (env("PUID"), env("PGID"));
        if !geteuid().is_root() {
            return Ok(Report::unprivileged(
                puid.as_deref(),
                pgid.as_deref(),
                getuid().as_raw(),
                getgid().as_raw(),
            ));
        }
        if env("LODESTAR_ALLOW_ROOT").as_deref() == Some("1") {
            let mut report = Report::default();
            report.lines.push(Line::Root { gid: None });
            return Ok(report);
        }
        Err(
            "started as root, and this platform can't drop privileges; run it as an \
             unprivileged user (or set LODESTAR_ALLOW_ROOT=1)"
                .into(),
        )
    }
}

#[cfg(not(unix))]
mod imp {
    use super::{Report, Scope};

    /// Windows has no root to drop; PUID/PGID mean nothing there.
    pub(super) fn run(
        _scope: Scope,
        _env: &impl Fn(&str) -> Option<String>,
    ) -> Result<Report, String> {
        Ok(Report::default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_default_to_nonroot() {
        let ids = Ids {
            uid: DEFAULT_ID,
            gid: DEFAULT_ID,
        };
        assert_eq!(parse_ids(None, None, false), Ok(ids));
        assert_eq!(parse_ids(Some(""), Some(""), false), Ok(ids));
        assert_eq!(
            parse_ids(Some("99"), None, false),
            Ok(Ids {
                uid: 99,
                gid: DEFAULT_ID
            })
        );
        assert_eq!(
            parse_ids(Some("99"), Some("100"), false),
            Ok(Ids { uid: 99, gid: 100 })
        );
        assert_eq!(
            parse_ids(Some("4294967294"), Some("007"), false),
            Ok(Ids {
                uid: 4_294_967_294,
                gid: 7
            })
        );
    }

    #[test]
    fn ids_must_be_plain_numbers() {
        for bad in [
            "abc",
            "-1",
            "+99",
            " 99",
            "99 ",
            "0x63",
            "9 9",
            "99\n",
            "١٢",
            "4294967296",
            "99999999999999999999",
        ] {
            assert!(parse_ids(Some(bad), None, true).is_err(), "PUID={bad:?}");
            assert!(parse_ids(None, Some(bad), true).is_err(), "PGID={bad:?}");
        }
        let e = parse_ids(Some("4294967295"), None, true).unwrap_err();
        assert!(e.contains("reserved"), "{e}");
        let e = parse_ids(None, Some("x"), false).unwrap_err();
        assert!(e.starts_with("PGID="), "{e}");
    }

    #[test]
    fn root_needs_the_override() {
        for (u, g) in [
            (Some("0"), None),
            (None, Some("0")),
            (Some("00"), Some("5")),
        ] {
            let e = parse_ids(u, g, false).unwrap_err();
            assert!(e.contains("LODESTAR_ALLOW_ROOT=1"), "{e}");
        }
        assert_eq!(
            parse_ids(Some("0"), Some("0"), true),
            Ok(Ids { uid: 0, gid: 0 })
        );
    }

    #[test]
    fn unprivileged_logs_only_when_ids_differ() {
        let lines = |u, g| Report::unprivileged(u, g, 1000, 1000).lines.len();
        assert_eq!(lines(None, None), 0);
        assert_eq!(lines(Some(""), Some("")), 0);
        assert_eq!(lines(Some("1000"), Some("1000")), 0);
        assert_eq!(lines(Some("99"), None), 1);
        assert_eq!(lines(None, Some("100")), 1);
        assert_eq!(lines(Some("99"), Some("100")), 1);
        assert_eq!(lines(Some("junk"), None), 1);
    }

    #[test]
    fn data_dir_follows_the_environment() {
        assert_eq!(env_data_dir(&|_| None), PathBuf::from("data"));
        assert_eq!(
            env_data_dir(&|k| (k == "LODESTAR_DATA_DIR").then(|| "/data".into())),
            PathBuf::from("/data")
        );
    }

    #[test]
    fn reads_status_fields() {
        let status = "Name:\tlodestar\nUid:\t99\t99\t99\t99\nCapEff:\t0000000000000000\n";
        assert_eq!(status_field(status, "Uid"), Some("99\t99\t99\t99"));
        assert_eq!(status_field(status, "CapEff"), Some("0000000000000000"));
        assert_eq!(status_field(status, "Cap"), None);
        assert_eq!(status_field(status, "Gid"), None);
    }

    #[cfg(target_os = "linux")]
    mod linux {
        use std::os::unix::fs::{MetadataExt, symlink};

        use super::super::imp::{
            can_drop, check_no_caps, chown_data_dir, chown_witness_dir, needs_handing_over,
            save_companions_rules,
        };
        use super::super::*;
        use crate::data_dir::owner::Role;

        #[test]
        fn capabilities_must_be_gone() {
            let ok = "CapInh:\t0000000000000000\nCapPrm:\t0000000000000000\n\
                      CapEff:\t0000000000000000\nCapAmb:\t0000000000000000\n";
            assert_eq!(check_no_caps(ok), Ok(()));
            let old_kernel = "CapPrm:\t0000000000000000\nCapEff:\t0000000000000000\n";
            assert_eq!(check_no_caps(old_kernel), Ok(()));
            let kept = "CapPrm:\t0000000000000000\nCapEff:\t0000000000000400\nCapAmb:\t0\n";
            assert!(check_no_caps(kept).unwrap_err().contains("CapEff"));
            let amb = "CapPrm:\t0\nCapEff:\t0\nCapAmb:\t0000000000000001\n";
            assert!(check_no_caps(amb).unwrap_err().contains("CapAmb"));
            assert!(check_no_caps("CapEff:\t0\n").is_err());
            assert!(check_no_caps("CapPrm:\t\nCapEff:\t0\n").is_err());
        }

        #[test]
        fn the_drop_needs_setuid_and_setgid() {
            assert_eq!(can_drop("CapEff:\t000001ffffffffff\n"), Ok(()));
            assert_eq!(can_drop("CapEff:\t00000000000000c0\n"), Ok(()));
            for missing in ["0000000000000000", "0000000000000040", "0000000000000080"] {
                let e = can_drop(&format!("CapEff:\t{missing}\n")).unwrap_err();
                assert!(e.contains("SETUID/SETGID") && e.contains("--user"), "{e}");
            }
            assert!(can_drop("CapPrm:\t0\n").is_err());
            assert!(can_drop("CapEff:\tzz\n").is_err());
        }

        #[test]
        fn only_a_directory_owned_by_others_is_handed_over() {
            let ids = Ids { uid: 99, gid: 100 };
            assert!(!needs_handing_over((99, 100), ids));
            for other in [(0, 0), (99, 0), (0, 100), (65532, 65532)] {
                assert!(needs_handing_over(other, ids), "{other:?}");
            }
        }

        /// A directory already the target account's is never opened for
        /// reading: with no read access at all (mode 0), it still passes.
        #[test]
        fn an_owned_directory_is_checked_without_read_access() {
            use std::os::unix::fs::PermissionsExt;
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path().join("data");
            std::fs::create_dir(&dir).unwrap();
            // The folder's own owner: under a setgid TMPDIR its group isn't
            // the process's.
            let st = rustix::fs::stat(&dir).unwrap();
            let ids = Ids {
                uid: st.st_uid,
                gid: st.st_gid,
            };
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o000)).unwrap();
            let got = chown_data_dir(&dir, ids, Role::Server);
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
            assert!(matches!(got, Ok(Line::Owned { .. })), "{got:?}");
        }

        /// The same for the witness directory: one already theirs passes
        /// with no read access, and nothing in it is touched.
        #[test]
        fn an_owned_witness_dir_is_checked_without_read_access() {
            use std::os::unix::fs::PermissionsExt;
            let tmp = tempfile::tempdir().unwrap();
            let dir = tmp.path().join("witness");
            std::fs::create_dir(&dir).unwrap();
            let st = rustix::fs::stat(&dir).unwrap();
            let ids = Ids {
                uid: st.st_uid,
                gid: st.st_gid,
            };
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o000)).unwrap();
            let line = chown_witness_dir(&dir, ids).to_string();
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
            assert!(line.contains("0 entries changed"), "{line}");
        }

        #[test]
        fn a_symlinked_data_dir_is_refused() {
            let tmp = tempfile::tempdir().unwrap();
            let real = tmp.path().join("real");
            std::fs::create_dir(&real).unwrap();
            let link = tmp.path().join("link");
            symlink(&real, &link).unwrap();
            let ids = Ids { uid: 1, gid: 1 };
            let e = chown_data_dir(&link, ids, Role::Server).unwrap_err();
            assert!(e.contains("symlink"), "{e}");
            let file = tmp.path().join("file");
            std::fs::write(&file, b"").unwrap();
            assert!(chown_data_dir(&file, ids, Role::Server).is_err());
        }

        #[test]
        fn a_witness_dir_that_is_a_link_a_file_missing_or_the_root_is_left_alone() {
            let tmp = tempfile::tempdir().unwrap();
            let real = tmp.path().join("real");
            std::fs::create_dir(&real).unwrap();
            let link = tmp.path().join("link");
            symlink(&real, &link).unwrap();
            let file = tmp.path().join("file");
            std::fs::write(&file, b"").unwrap();
            let ids = Ids { uid: 1, gid: 1 };
            for (dir, why) in [
                (link, "symlink"),
                (file, "not a directory"),
                (tmp.path().join("missing"), "No such file"),
            ] {
                let line = chown_witness_dir(&dir, ids).to_string();
                assert!(
                    line.contains("left as it is") && line.contains(why),
                    "{line}"
                );
            }
            // `/` asked for its own owner, so a regression run as root
            // changes nothing.
            let root = std::path::Path::new("/");
            let (uid, gid) = owner(root);
            let line = chown_witness_dir(root, Ids { uid, gid }).to_string();
            assert!(
                line.contains("left as it is") && line.contains("filesystem root"),
                "{line}"
            );
        }

        /// Test setup that doesn't depend on the umask: folders 0755 (and their
        /// parent), files 0644, as Docker and a default umask would leave them.
        #[cfg(unix)]
        fn md(p: impl AsRef<std::path::Path>) -> std::io::Result<()> {
            let p = p.as_ref();
            use std::os::unix::fs::PermissionsExt;
            std::fs::create_dir_all(p)?;
            for q in [Some(p), p.parent()].into_iter().flatten() {
                std::fs::set_permissions(q, std::fs::Permissions::from_mode(0o755))?;
            }
            Ok(())
        }

        #[cfg(unix)]
        fn wf(p: impl AsRef<std::path::Path>, text: impl AsRef<[u8]>) -> std::io::Result<()> {
            let p = p.as_ref();
            use std::os::unix::fs::PermissionsExt;
            std::fs::write(p, text)?;
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o644))
        }

        /// A mount table in which `dir` and `data` are mounts of their own,
        /// from sibling folders of one host filesystem.
        fn mounted(dir: &std::path::Path, data: &std::path::Path) -> String {
            crate::companions::post_rules::fixture(&[
                ("8:1", "/srv/lodestar", data, "ext4"),
                ("8:1", "/srv/lodestar-companions", dir, "ext4"),
            ])
        }

        fn me() -> u32 {
            rustix::process::geteuid().as_raw()
        }

        fn kind(line: &Line) -> Option<&'static str> {
            match line {
                Line::Companions { skipped, .. } => skipped.as_ref().map(|(k, _)| *k),
                _ => panic!("{line}"),
            }
        }

        /// gluetun's post-rules aren't saved, and it says why, when the
        /// folder isn't mounted, is a link, is the data folder, overlaps
        /// it, or holds anything but `gluetun`, or `gluetun` is a link, a
        /// file or someone else's. Nothing is created or changed there.
        #[test]
        fn a_companions_dir_that_doesnt_qualify_is_left_alone() {
            let tmp = tempfile::tempdir().unwrap();
            let t = tmp.path();
            let data = t.join("data");
            md(&data).unwrap();
            let real = t.join("real");
            md(&real).unwrap();
            let link = t.join("link");
            symlink(&real, &link).unwrap();
            let linked_gluetun = t.join("linked-gluetun");
            md(&linked_gluetun).unwrap();
            symlink(&real, linked_gluetun.join("gluetun")).unwrap();
            let file_gluetun = t.join("file-gluetun");
            md(&file_gluetun).unwrap();
            wf(file_gluetun.join("gluetun"), b"").unwrap();
            let holding = t.join("holding");
            md(&holding).unwrap();
            symlink(&data, holding.join("data")).unwrap();
            let share = t.join("share");
            md(share.join("gluetun")).unwrap();
            md(share.join("qbittorrent")).unwrap();
            let file = t.join("file");
            wf(&file, b"").unwrap();
            let inner = data.join("inner");
            md(&inner).unwrap();
            for (dir, want, why) in [
                (t.join("missing"), "missing", "isn't mounted"),
                (link, "link", "symlink"),
                (file, "not_dir", "not a directory"),
                (data.clone(), "data", "is the data directory"),
                (inner, "data", "overlaps the data directory"),
                (t.to_path_buf(), "data", "overlaps the data directory"),
                (linked_gluetun, "foreign", "isn't a folder"),
                (file_gluetun, "foreign", "isn't a folder"),
                (holding, "foreign", "holds data"),
                (share, "foreign", "holds qbittorrent"),
            ] {
                let line =
                    save_companions_rules(&dir, &data, me(), &mounted(&dir, &data), Some(&[]));
                assert_eq!(kind(&line), Some(want), "{}: {line}", dir.display());
                let text = line.to_string();
                assert!(
                    text.contains("left as it is") && text.contains(why),
                    "{text}"
                );
            }
            assert!(!t.join("missing").exists(), "never created");
            // Without the catalogue, nothing is written.
            let ok = t.join("ok");
            md(&ok).unwrap();
            let line = save_companions_rules(&ok, &data, me(), &mounted(&ok, &data), None);
            assert_eq!(kind(&line), Some("mounts"), "{line}");
            assert!(!ok.join("gluetun").exists());
            assert_eq!(std::fs::read_dir(&real).unwrap().count(), 0);
            // Writable by others, or someone else's: its gluetun could be
            // swapped after start-up, so nothing is written.
            use std::os::unix::fs::PermissionsExt;
            let open = t.join("open");
            md(&open).unwrap();
            std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o777)).unwrap();
            let line = save_companions_rules(&open, &data, me(), &mounted(&open, &data), Some(&[]));
            assert_eq!(kind(&line), Some("owner"), "{line}");
            assert!(!open.join("gluetun").exists());
            let mine = t.join("mine");
            md(&mine).unwrap();
            let line = save_companions_rules(
                &mine,
                &data,
                me().wrapping_add(1),
                &mounted(&mine, &data),
                Some(&[]),
            );
            assert_eq!(kind(&line), Some("owner"), "{line}");
            assert!(!mine.join("gluetun").exists());
            let loose = t.join("loose");
            md(loose.join("gluetun")).unwrap();
            std::fs::set_permissions(
                loose.join("gluetun"),
                std::fs::Permissions::from_mode(0o775),
            )
            .unwrap();
            let line =
                save_companions_rules(&loose, &data, me(), &mounted(&loose, &data), Some(&[]));
            assert_eq!(kind(&line), Some("owner"), "{line}");
            assert_eq!(std::fs::read_dir(loose.join("gluetun")).unwrap().count(), 0);
            // A gluetun folder someone else owns is left, untouched.
            let theirs = t.join("theirs");
            md(theirs.join("gluetun")).unwrap();
            let line = save_companions_rules(
                &theirs,
                &data,
                me().wrapping_add(1),
                &mounted(&theirs, &data),
                Some(&[]),
            );
            assert_eq!(kind(&line), Some("owner"), "{line}");
            assert_eq!(
                std::fs::read_dir(theirs.join("gluetun")).unwrap().count(),
                0
            );
        }

        /// A qualifying folder gets a `gluetun` folder (0755) and the rules
        /// (0644), owned by the user that ran it (root at start-up); an
        /// exact file is left in place, a stale one replaced.
        #[test]
        fn a_qualifying_companions_dir_gets_the_rules() {
            use std::os::unix::fs::PermissionsExt;
            let rules = lodestar_companions::compose::GLUETUN_POST_RULES;
            let tmp = tempfile::tempdir().unwrap();
            let data = tmp.path().join("data");
            md(&data).unwrap();
            let dir = tmp.path().join("companions");
            md(&dir).unwrap();
            let file = dir.join("gluetun/post-rules.txt");
            let mode =
                |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o7777;
            let line = save_companions_rules(&dir, &data, me(), &mounted(&dir, &data), Some(&[]));
            assert_eq!(kind(&line), None, "{line}");
            assert!(line.to_string().contains("post-rules saved"), "{line}");
            assert_eq!(std::fs::read_to_string(&file).unwrap(), rules);
            assert_eq!(mode(&file), 0o644);
            assert_eq!(mode(&dir.join("gluetun")), 0o755);
            assert_eq!(owner(&file).0, me());
            assert!(crate::companions::post_rules::saved_by(&dir, me()));
            let again = save_companions_rules(&dir, &data, me(), &mounted(&dir, &data), Some(&[]))
                .to_string();
            assert!(again.contains("already in place"), "{again}");
            // An upgrade that changes the rules: the old file is replaced.
            wf(&file, "old rules\n").unwrap();
            let line = save_companions_rules(&dir, &data, me(), &mounted(&dir, &data), Some(&[]))
                .to_string();
            assert!(line.contains("post-rules saved"), "{line}");
            assert_eq!(std::fs::read_to_string(&file).unwrap(), rules);
        }

        fn is_root() -> bool {
            if rustix::process::geteuid().is_root() {
                true
            } else {
                eprintln!("skipping: chown needs root (run the tests as root to cover it)");
                false
            }
        }

        fn owner(p: &std::path::Path) -> (u32, u32) {
            let m = std::fs::symlink_metadata(p).unwrap();
            (m.uid(), m.gid())
        }

        /// Root-only. Only the directory and the regular `.gen` files
        /// directly in it change owner: not other names, not links, not a
        /// hard-linked file, nothing in a subdirectory.
        #[test]
        fn the_witness_dir_hands_over_only_its_own_gen_files() {
            if !is_root() {
                return;
            }
            let tmp = tempfile::tempdir().unwrap();
            let outside = tmp.path().join("outside.gen");
            std::fs::write(&outside, b"secret").unwrap();
            let w = tmp.path().join("witness");
            std::fs::create_dir_all(w.join("sub.gen")).unwrap();
            std::fs::write(w.join("a.gen"), b"").unwrap();
            std::fs::write(w.join("sub.gen/deep.gen"), b"").unwrap();
            symlink(&outside, w.join("link.gen")).unwrap();
            std::fs::hard_link(&outside, w.join("hard.gen")).unwrap();
            let ids = Ids {
                uid: 4242,
                gid: 4343,
            };
            let line = chown_witness_dir(&w, ids).to_string();
            assert!(line.contains("2 entries changed to 4242:4343"), "{line}");
            assert_eq!(owner(&w), (4242, 4343));
            assert_eq!(owner(&w.join("a.gen")), (4242, 4343));
            for untouched in ["sub.gen", "sub.gen/deep.gen", "link.gen", "hard.gen"] {
                assert_eq!(owner(&w.join(untouched)), (0, 0), "{untouched}");
            }
            assert_eq!(owner(&outside), (0, 0));
            // Already theirs: nothing changes.
            let again = chown_witness_dir(&w, ids).to_string();
            assert!(again.contains("0 entries changed"), "{again}");
            // Any other name: not a witness dir, so nothing changes.
            let other = tmp.path().join("other");
            std::fs::create_dir(&other).unwrap();
            std::fs::write(other.join("a.gen"), b"").unwrap();
            std::fs::write(other.join("passwd"), b"").unwrap();
            let line = chown_witness_dir(&other, ids).to_string();
            assert!(
                line.contains("left as it is") && line.contains("passwd"),
                "{line}"
            );
            for untouched in ["", "a.gen", "passwd"] {
                assert_eq!(owner(&other.join(untouched)), (0, 0), "{untouched}");
            }
        }

        /// Root-only: chown is a privileged call. The tree is root's; the
        /// walk hands it to 4242:4343 without leaving it.
        #[test]
        fn the_tree_changes_owner_without_leaving_it() {
            if !is_root() {
                return;
            }
            let tmp = tempfile::tempdir().unwrap();
            let outside = tmp.path().join("outside");
            std::fs::write(&outside, b"secret").unwrap();
            let outside_dir = tmp.path().join("outside-dir");
            std::fs::create_dir(&outside_dir).unwrap();
            let data = tmp.path().join("data");
            std::fs::create_dir_all(data.join("index/seg")).unwrap();
            std::fs::write(data.join("lodestar.db"), b"").unwrap();
            std::fs::write(data.join("index/seg/a"), b"").unwrap();
            symlink(&outside, data.join("link")).unwrap();
            symlink(&outside_dir, data.join("dirlink")).unwrap();
            std::fs::hard_link(&outside, data.join("hard")).unwrap();

            let ids = Ids {
                uid: 4242,
                gid: 4343,
            };
            let line = chown_data_dir(&data, ids, Role::Server)
                .unwrap()
                .to_string();
            assert!(line.contains("was owned by 0:0"), "{line}");
            // data, index, index/seg, index/seg/a, lodestar.db, link, dirlink
            assert!(line.contains("changed 7 entries"), "{line}");
            assert!(line.contains("left 1 hard-linked files"), "{line}");
            for p in [
                "",
                "index",
                "index/seg",
                "index/seg/a",
                "lodestar.db",
                "link",
                "dirlink",
            ] {
                assert_eq!(owner(&data.join(p)), (4242, 4343), "{p}");
            }
            // Nothing reached through a link changed.
            assert_eq!(owner(&outside), (0, 0));
            assert_eq!(owner(&outside_dir), (0, 0));

            // Owned already: nothing is walked, even a stray root file.
            std::fs::write(data.join("stray"), b"").unwrap();
            let line = chown_data_dir(&data, ids, Role::Server)
                .unwrap()
                .to_string();
            assert!(line.contains("is owned by 4242:4343"), "{line}");
            assert_eq!(owner(&data.join("stray")), (0, 0));

            // A folder that isn't Lodestar's is left alone, contents and
            // all, until it has a marker.
            let other = tmp.path().join("srv");
            std::fs::create_dir_all(other.join("www")).unwrap();
            std::fs::write(other.join("www/site"), b"").unwrap();
            let e = chown_data_dir(&other, ids, Role::Server).unwrap_err();
            assert!(e.contains("doesn't look like Lodestar's"), "{e}");
            assert_eq!(owner(&other), (0, 0));
            assert_eq!(owner(&other.join("www/site")), (0, 0));
            std::fs::write(other.join("config.toml"), b"").unwrap();
            chown_data_dir(&other, ids, Role::Server).unwrap();
            assert_eq!(owner(&other.join("www/site")), (4242, 4343));
            // An empty one is fine.
            let empty = tmp.path().join("empty");
            std::fs::create_dir(&empty).unwrap();
            chown_data_dir(&empty, ids, Role::Server).unwrap();
            assert_eq!(owner(&empty), (4242, 4343));

            // Never the whole filesystem.
            assert!(
                chown_data_dir(Path::new("/"), ids, Role::Server)
                    .unwrap_err()
                    .contains("root")
            );
            assert!(
                chown_data_dir(Path::new("/proc/.."), ids, Role::Server)
                    .unwrap_err()
                    .contains("root")
            );

            // Missing: created and handed over.
            let fresh = tmp.path().join("new/data");
            chown_data_dir(&fresh, ids, Role::Server).unwrap();
            assert_eq!(owner(&fresh), (4242, 4343));
        }

        #[test]
        fn deep_trees_stop_at_the_limit() {
            if !is_root() {
                return;
            }
            let tmp = tempfile::tempdir().unwrap();
            let data = tmp.path().join("data");
            let mut deep = data.clone();
            for _ in 0..40 {
                deep.push("d");
            }
            std::fs::create_dir_all(&deep).unwrap();
            std::fs::write(data.join("lodestar.db"), b"").unwrap();
            let line = chown_data_dir(&data, Ids { uid: 7, gid: 7 }, Role::Server)
                .unwrap()
                .to_string();
            assert!(
                line.contains("left 1 directories nested too deep"),
                "{line}"
            );
            assert_eq!(owner(&deep), (0, 0));
        }
    }
}
