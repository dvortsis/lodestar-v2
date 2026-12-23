//! What a start says when the data folder, or Lodestar's files in it, belong
//! to another user (X-data-folder-owner): the owner it found, the user it
//! needs, and the guide. One case gets a command too ([`fresh`]). Nothing
//! here changes an owner or decides who is refused.

use std::error::Error;
use std::fmt::Write as _;
use std::path::{Component, Path, PathBuf};

use lodestar_store::rusqlite;
use rustix::fs::Access;

use crate::cli::companion::quoted;

/// The guide's section on this.
const GUIDE: &str = "https://github.com/dvortsis/lodestar-v2/blob/main/docs/user/\
     02-install-lodestar-on-unraid-and-docker.md#if-the-data-folder-belongs-to-another-user";

/// A user and group ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Owner(pub u32, pub u32);

impl std::fmt::Display for Owner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}", self.0, self.1)
    }
}

/// The user Lodestar runs as.
pub fn current() -> Owner {
    Owner(
        rustix::process::geteuid().as_raw(),
        rustix::process::getegid().as_raw(),
    )
}

/// Whose folder it is: a worker keeps its own, apart from the main
/// Lodestar's, and never takes one over from another user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Server,
    Worker,
}

/// What belongs to someone else.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    /// The data folder.
    Folder(Owner),
    /// The data folder, at a start that hands it over (`PUID`/`PGID`) and
    /// wasn't allowed to.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    NotHandedOver(Owner),
    /// The data folder, holding this many files and folders and none of
    /// Lodestar's.
    OthersFiles(Owner, usize),
    /// The folder the missing data folder would be made in.
    Parent(PathBuf, Owner),
    /// A folder above it that's closed, so whether it exists can't be told.
    Behind(PathBuf, Owner),
    /// Lodestar's own files, by name, in a folder that's fine.
    Files(Vec<String>, Owner),
}

/// Whether `map`, a `/proc/<pid>/uid_map`, gives every user its own number:
/// where it doesn't (rootless Docker, `userns-remap`, an LXC container), one
/// read here can be wrong in a command on the server.
fn identity(map: &str) -> bool {
    map.split_whitespace().eq(["0", "0", "4294967295"])
}

/// The message: the reason on the first line, the command where there's one,
/// then the guide.
pub fn message(dir: &Path, found: &Found, need: Owner, role: Role) -> String {
    let mapped = std::fs::read_to_string("/proc/self/uid_map").is_ok_and(|m| !identity(&m));
    let fix = match fresh(dir).filter(|_| !mapped) {
        Some(at) => fix(
            &at,
            matches!(found, Found::Folder(_)),
            need,
            role,
            crate::companions::host().in_container,
        ),
        None => String::new(),
    };
    format!("{}{fix}\nMore: {GUIDE}", reason(dir, found, need, role))
}

/// `dir`'s full path if it's as Docker leaves a folder it had to make: a
/// real folder of root's, empty, not mounted read-only, with nothing but
/// root's own folders above it, which nobody else can write in. Only there
/// can a command do nothing but what it's for.
fn fresh(dir: &Path) -> Option<PathBuf> {
    // Without a slash at the end: with one, a link there is followed, by the
    // check here and by `chown -h`.
    let full: PathBuf = std::path::absolute(dir).ok()?.components().collect();
    let real = |p: &Path, above: bool| {
        rustix::fs::lstat(p).is_ok_and(|m| {
            rustix::fs::FileType::from_raw_mode(m.st_mode).is_dir()
                && m.st_uid == 0
                && !(above && m.st_mode & 0o022 != 0)
        })
    };
    let plain = !full.components().any(|c| c == Component::ParentDir)
        && real(&full, false)
        && full.ancestors().skip(1).all(|p| real(p, true));
    let empty = || std::fs::read_dir(&full).is_ok_and(|mut d| d.next().is_none());
    // `/` itself holds others' folders, so it's never empty.
    (plain && !read_only(&full) && empty()).then_some(full)
}

/// Whether what's mounted at `dir` can't be written by anyone.
fn read_only(dir: &Path) -> bool {
    rustix::fs::statvfs(dir).is_ok_and(|v| v.f_flag.contains(rustix::fs::StatVfsMountFlags::RDONLY))
}

/// What a role's folder is called.
struct Words {
    who: &'static str,
    unraid: &'static str,
    field: &'static str,
}

fn words(role: Role) -> Words {
    match role {
        Role::Server => Words {
            who: "Lodestar",
            unraid: "/mnt/cache/appdata/lodestar",
            field: "Data",
        },
        Role::Worker => Words {
            who: "the worker",
            unraid: "/mnt/cache/appdata/lodestar-worker",
            field: "State",
        },
    }
}

/// Whose it is and who needs it, in one line.
fn reason(dir: &Path, found: &Found, need: Owner, role: Role) -> String {
    let shown = dir.display();
    let who = words(role).who;
    let theirs = |o: &Owner| match o.0 == need.0 {
        true => format!("another group ({o})"),
        false => format!("another user ({o})"),
    };
    match found {
        Found::Folder(owner) => format!(
            "the data folder {shown} belongs to {}, and {who} runs as {need}.",
            theirs(owner)
        ),
        Found::NotHandedOver(owner) => format!(
            "the data folder {shown} belongs to {}, and {who} wasn't allowed to give it to \
             {need} (PUID:PGID).",
            theirs(owner)
        ),
        Found::OthersFiles(owner, n) => format!(
            "the data folder {shown} belongs to {} and doesn't look like {}: it holds other \
             files (entries: {n}). {} runs as {need} and changed nothing.",
            theirs(owner),
            match role {
                Role::Server => "Lodestar's",
                Role::Worker => "a worker's",
            },
            match role {
                Role::Server => "Lodestar",
                Role::Worker => "The worker",
            }
        ),
        Found::Parent(p, owner) => format!(
            "the data folder {shown} doesn't exist, and {who}, running as {need}, can't make \
             it: {} belongs to {}.",
            p.display(),
            theirs(owner)
        ),
        Found::Behind(p, owner) => format!(
            "the data folder {shown} can't be reached: {} belongs to {} and is closed to \
             {who}, which runs as {need}.",
            p.display(),
            theirs(owner)
        ),
        Found::Files(names, owner) => format!(
            "{} in the data folder {shown} belong{} to {}, and {who} runs as {need}.",
            names.join(", "),
            if names.len() == 1 { "s" } else { "" },
            theirs(owner)
        ),
    }
}

/// What to do about the empty folder at `at` ([`fresh`]); `new` when the
/// container's own start could take it over instead. In a container its path
/// is the container's own, so the command names the server's.
fn fix(at: &Path, new: bool, need: Owner, role: Role, container: bool) -> String {
    let Words { who, unraid, field } = words(role);
    // Root's group is no answer: PGID=0 is refused at the start.
    let (pgid, to) = match need {
        Owner(u, 0) => ("a group such as 100".to_owned(), u.to_string()),
        Owner(u, g) => (g.to_string(), format!("{u}:{g}")),
    };
    let mut out = String::new();
    if container && new && role == Role::Server {
        let _ = write!(
            out,
            "\nThe simplest fix: start the container without --user (in Compose, user:), and \
             set PUID to {} and PGID to {pgid}. Lodestar then takes the folder over itself.",
            need.0
        );
    }
    let _ = write!(
        out,
        "\nIt's empty. To give it to {who}, stop {who}, run this in a terminal on the server, then \
         start it again:"
    );
    let _ = match container {
        true => write!(
            out,
            "\n  Docker: sudo chown -h {to} /path/to/data\n    (/path/to/data: the folder on \
             the server that's {} in the container)\n  Unraid: chown -h {to} {unraid}\n    (or \
             your own {field} path)",
            at.display(),
        ),
        false => write!(
            out,
            "\n  sudo chown -h {to} {}",
            quoted(&at.display().to_string())
        ),
    };
    out
}

/// Why a start failed with `e`, when the cause is an owner: `None` for any
/// other failure, or when this account can use what it needs. Looks only
/// after the failure, at the data folder and Lodestar's own files in it.
pub fn explain(dir: &Path, e: &(dyn Error + 'static), role: Role) -> Option<String> {
    if denied(e) { closed(dir, role) } else { None }
}

/// [`explain`], for a failure known only by its text.
pub fn closed(dir: &Path, role: Role) -> Option<String> {
    let need = current();
    // Root without its rights (`cap_drop: ALL`): giving it the files is no
    // answer.
    if need.0 == 0 {
        return None;
    }
    found(dir, need, role).map(|f| message(dir, &f, need, role))
}

/// Whether `e` can come from a file this account mayn't use: an OS
/// permission error, or SQLite's word for one.
fn denied(e: &(dyn Error + 'static)) -> bool {
    use rusqlite::ErrorCode::{CannotOpen, PermissionDenied, ReadOnly};
    // Bounded, in case a chain loops back on itself.
    std::iter::successors(Some(e), |e| (*e).source())
        .take(16)
        .any(|e| {
            e.downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == std::io::ErrorKind::PermissionDenied)
                || e.downcast_ref::<rusqlite::Error>()
                    .and_then(rusqlite::Error::sqlite_error_code)
                    .is_some_and(|c| matches!(c, CannotOpen | PermissionDenied | ReadOnly))
        })
}

/// What in `dir` belongs to a user other than `need` and is closed to it.
/// Nothing on a read-only mount: no owner changes that.
fn found(dir: &Path, need: Owner, role: Role) -> Option<Found> {
    let all = Access::READ_OK | Access::WRITE_OK | Access::EXEC_OK;
    // `p` itself, never what a link leads to.
    let theirs = |p: &Path, access| {
        let m = rustix::fs::lstat(p).ok()?;
        let shut = matches!(
            rustix::fs::access(p, access),
            Err(rustix::io::Errno::ACCESS | rustix::io::Errno::PERM)
        );
        (m.st_uid != need.0 && shut && !read_only(p)).then_some(Owner(m.st_uid, m.st_gid))
    };
    let there = match rustix::fs::stat(dir) {
        Ok(m) => m,
        Err(e @ (rustix::io::Errno::NOENT | rustix::io::Errno::ACCESS)) => {
            // The nearest folder above it that shows.
            let above = dir.ancestors().skip(1).find(|p| p.is_dir())?;
            let above = match above.as_os_str().is_empty() {
                true => Path::new("."),
                false => above,
            };
            let o = theirs(above, Access::WRITE_OK | Access::EXEC_OK)?;
            let at = above.to_path_buf();
            return Some(match e {
                rustix::io::Errno::NOENT => Found::Parent(at, o),
                _ => Found::Behind(at, o),
            });
        }
        Err(_) => return None,
    };
    let shut = matches!(
        rustix::fs::access(dir, all),
        Err(rustix::io::Errno::ACCESS | rustix::io::Errno::PERM)
    );
    if there.st_uid != need.0 && shut && !read_only(dir) {
        let markers: &[&std::ffi::CStr] = match role {
            Role::Server => &super::MARKERS,
            Role::Worker => &super::WORKER_MARKERS,
        };
        return Some(folder(dir, Owner(there.st_uid, there.st_gid), markers));
    }
    let mut owner = None;
    let mut closed = |name: &str, access| {
        let o = theirs(&dir.join(name), access);
        owner = owner.or(o);
        o.is_some()
    };
    let rw = Access::READ_OK | Access::WRITE_OK;
    // The database is written; the rest is only read at a start, and a
    // `config.toml` someone else keeps is fine while it can be read.
    let names: Vec<String> = [
        ("lodestar.db", rw),
        ("lodestar.db-wal", rw),
        ("lodestar.db-shm", rw),
        ("seal.key", Access::READ_OK),
        ("secrets.key", Access::READ_OK),
        ("auth.json", Access::READ_OK),
        ("config.toml", Access::READ_OK),
    ]
    .into_iter()
    .filter(|(name, access)| closed(name, *access))
    .map(|(name, _)| name.to_owned())
    .collect();
    Some(Found::Files(names, owner?))
}

/// The data folder `dir` of `owner`: [`Found::OthersFiles`] when it can be
/// read and is plainly not Lodestar's, by `markers`.
pub(super) fn folder(dir: &Path, owner: Owner, markers: &[&std::ffi::CStr]) -> Found {
    use rustix::fd::AsFd;
    use rustix::fs::{Mode, OFlags};
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
    match rustix::fs::open(dir, flags, Mode::empty()) {
        Ok(fd) if matches!(super::looks_like(fd.as_fd(), markers), Ok(false)) => {
            Found::OthersFiles(owner, entries(fd.as_fd()))
        }
        _ => Found::Folder(owner),
    }
}

/// How many files and folders are directly in `dir`.
pub fn entries(dir: rustix::fd::BorrowedFd<'_>) -> usize {
    let Ok(entries) = rustix::fs::Dir::read_from(dir) else {
        return 0;
    };
    entries
        .filter_map(Result::ok)
        .filter(|e| e.file_name() != c"." && e.file_name() != c"..")
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;

    const NEED: Owner = Owner(1500, 100);
    const ROOT: Owner = Owner(0, 0);

    /// Each reason, for the server and a worker: both users in one line.
    #[test]
    fn every_reason_names_the_folder_the_owner_and_the_user_needed() {
        for found in [
            Found::Folder(ROOT),
            Found::NotHandedOver(ROOT),
            Found::OthersFiles(ROOT, 3),
            Found::Parent("/srv".into(), ROOT),
            Found::Behind("/srv".into(), ROOT),
            Found::Files(vec!["lodestar.db".into()], ROOT),
        ] {
            for (role, who) in [(Role::Server, "Lodestar"), (Role::Worker, "worker")] {
                let m = reason(Path::new("/data"), &found, NEED, role);
                assert_eq!(m.lines().count(), 1, "{m}");
                for part in ["/data", "(0:0)", "1500:100", who] {
                    assert!(m.contains(part), "{part}: {m}");
                }
            }
        }
        let group = Found::NotHandedOver(Owner(1500, 4343));
        let m = reason(Path::new("/data"), &group, NEED, Role::Server);
        assert!(m.contains("belongs to another group (1500:4343)"), "{m}");
    }

    #[test]
    fn the_command_is_for_that_one_folder() {
        let at = Path::new("/srv/it's");
        let docker = fix(at, true, NEED, Role::Server, true);
        for part in [
            "PUID to 1500 and PGID to 100",
            "sudo chown -h 1500:100 /path/to/data\n",
            "chown -h 1500:100 /mnt/cache/appdata/lodestar\n",
        ] {
            assert!(docker.contains(part), "{part}: {docker}");
        }
        // A worker takes no folder over, and has its own.
        let worker = fix(at, true, NEED, Role::Worker, true);
        assert!(worker.contains("appdata/lodestar-worker\n") && !worker.contains("PUID"));
        let native = fix(at, true, NEED, Role::Server, false);
        let path = quoted("/srv/it's");
        assert!(native.ends_with(&format!("\n  sudo chown -h 1500:100 {path}")));
        assert!(!native.contains("Unraid") && !native.contains("PUID"));
        // Root's group is refused at the start, so it's never advised.
        let no_group = fix(at, true, Owner(1500, 0), Role::Server, true);
        assert!(no_group.contains("a group such as 100") && no_group.contains("-h 1500 /path"));
        for m in [docker, worker, native, no_group] {
            assert!(!m.contains("-R"), "{m}");
        }
    }

    #[test]
    fn only_an_identity_map_keeps_the_numbers() {
        assert!(identity("         0          0 4294967295\n"));
        for m in ["0 100000 65536\n", "0 1000 1\n1 100000 65536\n", ""] {
            assert!(!identity(m), "{m}");
        }
    }

    #[test]
    fn only_a_permission_failure_is_looked_into() {
        use std::io::{Error, ErrorKind};
        assert!(denied(&Error::from(ErrorKind::PermissionDenied)));
        assert!(!denied(&Error::from(ErrorKind::NotFound)));
        let sqlite = |code| rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(code), None);
        assert!(denied(&sqlite(rusqlite::ffi::SQLITE_CANTOPEN)));
        assert!(denied(&sqlite(rusqlite::ffi::SQLITE_READONLY)));
        assert!(!denied(&sqlite(rusqlite::ffi::SQLITE_BUSY)));
    }
}
