//! What a start says when the data folder, or Lodestar's files in it, belong
//! to another user (X-data-folder-owner): the owner it found, the user it
//! needs, and the command that fixes it, for Docker, Unraid and Linux.
//! Nothing here changes an owner or decides who is refused.

use std::error::Error;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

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
    /// The data folder; `sure` when a command on all of it is safe
    /// ([`sure`]) and what's in it is Lodestar's or nothing.
    Folder { owner: Owner, sure: bool },
    /// The data folder, at a start that hands it over (`PUID`/`PGID`) and
    /// wasn't allowed to.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    NotHandedOver { owner: Owner, sure: bool },
    /// The data folder, holding this many files and folders and none of
    /// Lodestar's.
    OthersFiles(Owner, usize),
    /// The data folder is the whole filesystem.
    Root(Owner),
    /// The folder the missing data folder would be made in.
    Parent(PathBuf, Owner),
    /// A folder above it that's closed, so whether it exists can't be told.
    Behind(PathBuf, Owner),
    /// Lodestar's own files, by name, in a folder that's fine; `more` when
    /// folders in it are someone else's too. `sure` when each is an
    /// ordinary file with no other name.
    Files {
        names: Vec<String>,
        owner: Owner,
        more: bool,
        sure: bool,
    },
}

/// Where the message is read: in a container the folder's path is the
/// container's own, so the commands name the host's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    Container,
    Native,
    /// Where user numbers may not be the server's own (rootless Docker,
    /// `userns-remap`, an LXC container): one read here can be wrong in a
    /// command there. Whether Lodestar's in an image's container.
    Mapped(bool),
}

/// Whether `map`, a `/proc/<pid>/uid_map`, gives every user its own number.
fn identity(map: &str) -> bool {
    map.split_whitespace().eq(["0", "0", "4294967295"])
}

/// The message, where this process runs.
pub fn message(dir: &Path, found: &Found, need: Owner, role: Role) -> String {
    let mapped = std::fs::read_to_string("/proc/self/uid_map").is_ok_and(|m| !identity(&m));
    let place = match crate::companions::host().in_container {
        image if mapped => Place::Mapped(image),
        true => Place::Container,
        false => Place::Native,
    };
    if read_only(dir) {
        return format!(
            "{}\nIt's also mounted read-only here, which no change of owner fixes: mount it \
             writable first (in Docker, without :ro).\nMore: {GUIDE}",
            reason(dir, found, need, role)
        );
    }
    // Never a command on the whole filesystem.
    let root = (rustix::fs::stat(dir).ok())
        .zip(rustix::fs::stat("/").ok())
        .is_some_and(|(d, r)| super::same_dir(&d, &r));
    match found {
        Found::Folder { owner, .. }
        | Found::NotHandedOver { owner, .. }
        | Found::OthersFiles(owner, _)
            if root =>
        {
            message_for(dir, &Found::Root(*owner), need, role, place)
        }
        found => message_for(dir, found, need, role, place),
    }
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
    /// A file that says the folder is its own.
    own: &'static str,
}

fn words(role: Role) -> Words {
    match role {
        Role::Server => Words {
            who: "Lodestar",
            unraid: "/mnt/cache/appdata/lodestar",
            field: "Data",
            own: "lodestar.db",
        },
        Role::Worker => Words {
            who: "the worker",
            unraid: "/mnt/cache/appdata/lodestar-worker",
            field: "State",
            own: "secrets.key",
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
        Found::Folder { owner, .. } => format!(
            "the data folder {shown} belongs to {}, and {who} runs as {need}.",
            theirs(owner)
        ),
        Found::NotHandedOver { owner, .. } => format!(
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
        Found::Root(owner) => format!(
            "the data folder {shown} is the whole filesystem and belongs to {}, and {who} \
             runs as {need}.",
            theirs(owner)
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
        Found::Files { names, owner, .. } => format!(
            "{} in the data folder {shown} belong{} to {}, and {who} runs as {need}.",
            names.join(", "),
            if names.len() == 1 { "s" } else { "" },
            theirs(owner)
        ),
    }
}

/// The reason on the first line, then the fix, then the guide. A command is
/// given only where it's sure to be safe.
fn message_for(dir: &Path, found: &Found, need: Owner, role: Role, place: Place) -> String {
    let shown = dir.display();
    let Words {
        who,
        unraid,
        field,
        own,
    } = words(role);
    let mut out = reason(dir, found, need, role);
    // Never a command here: it could give away a whole share.
    if let Found::OthersFiles(..) | Found::Root(..) = found {
        let _ = match place {
            Place::Container | Place::Mapped(true) => write!(
                out,
                "\nMap an empty folder to it instead (on Unraid, the {field} path, such as \
                 {unraid})."
            ),
            Place::Native | Place::Mapped(false) => {
                write!(out, "\nPoint it at an empty folder instead.")
            }
        };
        let _ = write!(out, "\nMore: {GUIDE}");
        return out;
    }
    // Root's group is no answer: PGID=0 is refused at the start.
    let (pgid, to) = match need {
        Owner(u, 0) => ("a group such as 100".to_owned(), u.to_string()),
        Owner(u, g) => (g.to_string(), format!("{u}:{g}")),
    };
    // Lodestar checks each file itself as it takes a folder over.
    let image = matches!(place, Place::Container | Place::Mapped(true));
    let new_user = matches!(found, Found::Folder { .. } | Found::Parent(..));
    let itself = image && role == Role::Server && new_user;
    if itself {
        let _ = write!(
            out,
            "\nThe simplest fix: start the container without --user (in Compose, user:), and \
             set PUID to {} and PGID to {pgid}. Lodestar then takes the folder over itself.",
            need.0
        );
    }
    let unsure = match found {
        _ if matches!(place, Place::Mapped(_)) => Some(format!(
            "User numbers here may not be the server's own (rootless Docker, userns-remap or an \
             LXC container), so there's no command to give for it.{}",
            match image {
                true => " A named volume works too: Docker sets its owner.",
                false => "",
            }
        )),
        Found::Behind(..) => Some(format!(
            "Use a folder {who} can reach, or open that one to it."
        )),
        Found::Folder { sure: false, .. } | Found::NotHandedOver { sure: false, .. } => {
            let list = match place {
                Place::Native => format!("sudo ls -lA {}", quoted(&full(dir))),
                _ => format!("sudo ls -lA /path/to/data (the folder that's {shown} here)"),
            };
            Some(format!(
                "Not all of what's in it can be checked from here, so there's no command to give \
                 for it. Look first, on the server: {list}. The guide says what to do if it's \
                 empty or holds {own}, and what if not."
            ))
        }
        Found::Files { sure: false, .. } => Some(
            "Not all of them are ordinary files of one name, so there's no command to give: \
             changing the owner of a link can give away what it leads to. Restore them as \
             plain files instead."
                .to_owned(),
        ),
        _ => None,
    };
    if let Some(why) = unsure {
        let _ = write!(out, "\n{why}\nMore: {GUIDE}");
        return out;
    }
    if itself {
        out.push_str("\nOr stop Lodestar and run");
    } else {
        let _ = write!(out, "\nStop {who} and run");
    }
    out.push_str(" this on the server, then start it again");
    if let Found::Files { .. } = found {
        out.push(':');
    } else {
        let _ = write!(
            out,
            ". Use it only on {who}'s own folder, not on appdata or a whole share:"
        );
    }
    let command = |root: &str, target: &str| {
        let t = quoted(target);
        match found {
            Found::Files { names, .. } => {
                let each = names.iter().map(|n| quoted(&format!("{target}/{n}")));
                // Never through a link: `-h` changes the link itself.
                format!("{root}chown -h {to} {}", each.collect::<Vec<_>>().join(" "))
            }
            Found::Parent(..) => format!("{root}mkdir -p {t} && {root}chown {to} {t}"),
            _ => format!("{root}chown -R {to} {t}"),
        }
    };
    let _ = match place {
        Place::Container => write!(
            out,
            "\n  Docker: {}\n    (/path/to/data: the folder on the server that's {shown} in the \
             container)\n  Unraid: {}\n    (or your own {field} path)",
            command("sudo ", "/path/to/data"),
            command("", unraid),
        ),
        _ => write!(out, "\n  {}", command("sudo ", &full(dir))),
    };
    if let Found::NotHandedOver { .. } = found {
        out.push_str("\nIf the server doesn't allow that either, use a folder on a local disk.");
        if place == Place::Container {
            out.push_str(" With cap_drop: ALL, add CHOWN back (cap_add).");
        }
    }
    if let Found::Files { more: true, .. } = found {
        out.push_str(
            "\nOther folders in it are someone else's too: the guide shows how to fix the \
             whole folder.",
        );
    }
    let _ = write!(out, "\nMore: {GUIDE}");
    out
}

/// `dir` from the root, through any link: `chown -R` on a link changes the
/// link alone, and a relative path depends on where it's run.
fn full(dir: &Path) -> String {
    std::fs::canonicalize(dir)
        .or_else(|_| std::path::absolute(dir))
        .unwrap_or_else(|_| dir.to_path_buf())
        .display()
        .to_string()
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
        return Some(folder(
            dir,
            Owner(there.st_uid, there.st_gid),
            need,
            markers,
        ));
    }
    let (mut owner, mut sure) = (None, true);
    let mut closed = |name: &str, access| {
        let p = dir.join(name);
        let Some(o) = theirs(&p, access) else {
            return false;
        };
        owner = owner.or(Some(o));
        // With another name, it's some other file as well.
        sure &= rustix::fs::lstat(&p).is_ok_and(|m| ordinary(&m));
        true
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
    let owner = owner?;
    let more = ["index", "bin", "logs", "cluster"].iter().any(|d| {
        let p = dir.join(d);
        let folder = std::fs::symlink_metadata(&p).is_ok_and(|m| m.is_dir());
        folder && theirs(&p, all).is_some()
    });
    Some(Found::Files {
        names,
        owner,
        more,
        sure,
    })
}

/// An ordinary file that has no other name (a hard link).
fn ordinary(m: &rustix::fs::Stat) -> bool {
    rustix::fs::FileType::from_raw_mode(m.st_mode).is_file() && m.st_nlink == 1
}

/// The data folder `dir` of `owner`: [`Found::OthersFiles`] when it can be
/// read and is plainly not Lodestar's, by `markers`.
pub(super) fn folder(dir: &Path, owner: Owner, need: Owner, markers: &[&std::ffi::CStr]) -> Found {
    use rustix::fd::AsFd;
    let Ok(fd) = open_folder(rustix::fs::CWD, dir) else {
        return Found::Folder { owner, sure: false };
    };
    match super::looks_like(fd.as_fd(), markers) {
        Ok(false) => Found::OthersFiles(owner, entries(fd.as_fd())),
        looks => Found::Folder {
            owner,
            sure: looks.is_ok() && sure(fd.as_fd(), need),
        },
    }
}

fn open_folder(
    at: rustix::fd::BorrowedFd<'_>,
    dir: impl rustix::path::Arg,
) -> rustix::io::Result<rustix::fd::OwnedFd> {
    use rustix::fs::{Mode, OFlags};
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
    rustix::fs::openat(at, dir, flags, Mode::empty())
}

/// Files and folders [`sure`] looks at, at most, and how deep.
const LOOKED_AT: usize = 20_000;
const DEEP: usize = 32;

/// Whether a command that changes the owner of everything in `dir` is safe:
/// all of it was seen, no file in it has another name elsewhere, and
/// Lodestar's own user, `need`, can't put one there before the command runs,
/// because it can write in none of the folders.
pub fn sure(dir: rustix::fd::BorrowedFd<'_>, need: Owner) -> bool {
    let mut left = LOOKED_AT;
    all_plain(dir, need, DEEP, &mut left)
}

fn all_plain(dir: rustix::fd::BorrowedFd<'_>, need: Owner, deep: usize, left: &mut usize) -> bool {
    use rustix::fd::AsFd;
    use rustix::fs::{AtFlags, FileType};
    let Ok(m) = rustix::fs::fstat(dir) else {
        return false;
    };
    let mode = m.st_mode;
    let writes = mode & 0o002 != 0
        || (m.st_gid == need.1 && mode & 0o020 != 0)
        || (m.st_uid == need.0 && mode & 0o200 != 0);
    // What the mode doesn't say (an ACL), asked as that user.
    let writes = writes
        || (current().0 == need.0
            && rustix::fs::accessat(dir, c".", Access::WRITE_OK, AtFlags::empty()).is_ok());
    if writes || deep == 0 {
        return false;
    }
    let Ok(entries) = rustix::fs::Dir::read_from(dir) else {
        return false;
    };
    for e in entries {
        let Ok(e) = e else { return false };
        let name = e.file_name();
        if name == c"." || name == c".." {
            continue;
        }
        if *left == 0 {
            return false;
        }
        *left -= 1;
        let Ok(m) = rustix::fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) else {
            return false;
        };
        let fine = match FileType::from_raw_mode(m.st_mode) {
            FileType::Directory => {
                open_beneath(dir, name).is_ok_and(|fd| all_plain(fd.as_fd(), need, deep - 1, left))
            }
            // `chown -R` changes a link itself.
            FileType::Symlink => true,
            _ => m.st_nlink == 1,
        };
        if !fine {
            return false;
        }
    }
    true
}

/// The folder `name` in `dir`, never through a link.
fn open_beneath(
    dir: rustix::fd::BorrowedFd<'_>,
    name: &std::ffi::CStr,
) -> rustix::io::Result<rustix::fd::OwnedFd> {
    use rustix::fs::{Mode, OFlags};
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW;
    rustix::fs::openat(dir, name, flags, Mode::empty())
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
    const SEEN: Found = Found::Folder {
        owner: ROOT,
        sure: true,
    };

    fn text(found: &Found, place: Place) -> String {
        message_for(Path::new("/data"), found, NEED, Role::Server, place)
    }

    fn files(names: &[&str], more: bool) -> Found {
        Found::Files {
            names: names.iter().map(|n| (*n).to_owned()).collect(),
            owner: ROOT,
            more,
            sure: true,
        }
    }

    /// Each message: the reason with both users first, the guide last.
    #[test]
    fn every_message_names_the_folder_the_owner_and_the_user_needed() {
        let (owner, sure) = (ROOT, false);
        for found in [
            SEEN,
            Found::Folder { owner, sure },
            Found::NotHandedOver { owner, sure: true },
            Found::NotHandedOver { owner, sure },
            Found::OthersFiles(ROOT, 3),
            Found::Parent("/srv".into(), ROOT),
            Found::Behind("/srv".into(), ROOT),
            files(&["lodestar.db"], true),
        ] {
            for place in [
                Place::Container,
                Place::Native,
                Place::Mapped(true),
                Place::Mapped(false),
            ] {
                for role in [Role::Server, Role::Worker] {
                    let m = message_for(Path::new("/data"), &found, NEED, role, place);
                    let first = m.lines().next().unwrap();
                    for part in ["/data", "(0:0)", "1500:100"] {
                        assert!(first.contains(part), "{part}: {m}");
                    }
                    assert!(m.lines().last().unwrap().ends_with(GUIDE), "{m}");
                    // Short enough for a container's log.
                    assert!(m.lines().count() <= 9, "{m}");
                    // The warning is beside every command on a whole folder.
                    let folder = m.contains("chown") && !m.contains("chown -h");
                    assert_eq!(folder, m.contains("not on appdata or a whole share"), "{m}");
                }
            }
        }
    }

    #[test]
    fn a_container_gets_both_commands_and_the_simpler_fix() {
        let m = text(&SEEN, Place::Container);
        for part in [
            "without --user",
            "set PUID to 1500 and PGID to 100.",
            "Docker: sudo chown -R 1500:100 /path/to/data\n",
            "the folder on the server that's /data",
            "Unraid: chown -R 1500:100 /mnt/cache/appdata/lodestar\n",
            "or your own Data path",
        ] {
            assert!(m.contains(part), "{part}: {m}");
        }
        // Started with PUID and PGID already: nothing about --user.
        let found = Found::NotHandedOver {
            owner: ROOT,
            sure: true,
        };
        let m = text(&found, Place::Container);
        assert!(!m.contains("--user"), "{m}");
        assert!(m.contains("sudo chown -R 1500:100 /path/to/data"), "{m}");
        assert!(m.contains("a folder on a local disk"), "{m}");
    }

    /// A worker's folder is its own, and it takes none over: never the
    /// main Lodestar's folder, nor the advice that it would.
    #[test]
    fn a_worker_is_never_sent_to_the_main_lodestars_folder() {
        let found = [SEEN, Found::OthersFiles(ROOT, 3)];
        for f in found {
            let dir = Path::new("/data");
            let m = message_for(dir, &f, NEED, Role::Worker, Place::Container);
            assert!(m.contains("/mnt/cache/appdata/lodestar-worker"), "{m}");
            assert!(!m.contains("appdata/lodestar\n"), "{m}");
            assert!(m.contains("State path"), "{m}");
            assert!(!m.contains("over itself") && !m.contains("--user"), "{m}");
        }
    }

    /// `--user 1500` alone runs with root's group, which `PGID` refuses.
    #[test]
    fn roots_group_is_never_advised() {
        let dir = Path::new("/data");
        let need = Owner(1500, 0);
        let m = message_for(dir, &SEEN, need, Role::Server, Place::Container);
        assert!(m.contains("PGID to a group such as 100"), "{m}");
        assert!(m.contains("chown -R 1500 /path/to/data"), "{m}");
    }

    /// Whatever isn't sure to be safe gets the reason, what to look at and
    /// the guide, and no command that changes anything.
    #[test]
    fn nothing_unsure_gets_a_command() {
        let owner = ROOT;
        let sure = false;
        let links = Found::Files {
            names: vec!["lodestar.db".into()],
            owner,
            more: false,
            sure,
        };
        for (role, own) in [
            (Role::Server, "holds lodestar.db"),
            (Role::Worker, "holds secrets.key"),
        ] {
            for place in [Place::Container, Place::Native] {
                let of = |f: &Found| message_for(Path::new("/data"), f, NEED, role, place);
                for found in [
                    Found::Folder { owner, sure },
                    Found::NotHandedOver { owner, sure },
                ] {
                    let m = of(&found);
                    assert!(!m.contains("chown"), "{m}");
                    assert!(m.contains("empty or") && m.contains(own), "{m}");
                    let list = match place {
                        Place::Native => "sudo ls -lA /data.",
                        _ => "sudo ls -lA /path/to/data (the folder that's /data here)",
                    };
                    assert!(m.contains(list), "{m}");
                }
                for (found, why) in [
                    (Found::Behind("/srv".into(), ROOT), "can't be reached: /srv"),
                    (links.clone(), "can give away what it leads to"),
                ] {
                    let m = of(&found);
                    assert!(!m.contains("chown") && m.contains(why), "{m}");
                }
            }
        }
        // Lodestar taking it over itself is still the simplest fix: it
        // checks each file.
        let m = text(&Found::Folder { owner, sure }, Place::Container);
        assert!(m.contains("PUID to 1500 and PGID to 100"), "{m}");
    }

    #[test]
    fn natively_the_command_has_the_folders_own_path() {
        let of =
            |dir: &Path, found: &Found| message_for(dir, found, NEED, Role::Server, Place::Native);
        let base = tempfile::tempdir().unwrap();
        let base = base.path().canonicalize().unwrap();
        let real = base.join("it's mine");
        std::fs::create_dir(&real).unwrap();
        let word = format!("'{}/it'\\''s mine'", base.display());
        let m = of(&real, &SEEN);
        assert!(
            m.contains(&format!("  sudo chown -R 1500:100 {word}\n")),
            "{m}"
        );
        assert!(!m.contains("Unraid") && !m.contains("--user"), "{m}");
        // A link: the folder it leads to, since `chown -R` stops at a link.
        let link = base.join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(of(&link, &SEEN).contains(&format!("1500:100 {word}\n")));
        // The default folder, `data`, wherever the command is run.
        let here = std::env::current_dir().unwrap();
        let missing = here.join("no-such-folder");
        let m = of(
            Path::new("no-such-folder"),
            &Found::Parent(".".into(), ROOT),
        );
        let missing = quoted(&missing.display().to_string());
        assert!(
            m.contains(&format!(
                "sudo mkdir -p {missing} && sudo chown 1500:100 {missing}\n"
            )),
            "{m}"
        );
    }

    #[test]
    fn a_folder_of_others_files_gets_no_command() {
        for place in [Place::Container, Place::Native] {
            let m = text(&Found::OthersFiles(ROOT, 12), place);
            assert!(
                m.contains("entries: 12") && m.contains("empty folder"),
                "{m}"
            );
            assert!(!m.contains("chown"), "{m}");
        }
    }

    #[test]
    fn the_files_command_names_them_and_not_the_folder() {
        let two = ["lodestar.db", "lodestar.db-wal"];
        let m = text(&files(&two, false), Place::Container);
        assert!(
            !m.contains("chown -R") && !m.contains("whole folder"),
            "{m}"
        );
        for part in [
            "lodestar.db, lodestar.db-wal in the data folder /data belong to",
            "sudo chown -h 1500:100 /path/to/data/lodestar.db /path/to/data/lodestar.db-wal\n",
            "/mnt/cache/appdata/lodestar/lodestar.db-wal\n",
        ] {
            assert!(m.contains(part), "{part}: {m}");
        }
        let m = text(&files(&two[..1], true), Place::Container);
        assert!(
            m.contains("lodestar.db in the data folder /data belongs"),
            "{m}"
        );
        assert!(
            m.contains("the guide shows how to fix the whole folder"),
            "{m}"
        );
    }

    /// The whole filesystem as the data folder: named, with no command.
    #[test]
    fn the_filesystem_root_gets_no_command() {
        for found in [SEEN, Found::OthersFiles(ROOT, 20)] {
            for role in [Role::Server, Role::Worker] {
                let m = message(Path::new("/"), &found, NEED, role);
                assert!(m.contains("/ is the whole filesystem"), "{m}");
                assert!(m.contains("empty folder") && !m.contains("chown"), "{m}");
            }
        }
    }

    /// Where user numbers are mapped, one read here can be another there.
    #[test]
    fn mapped_user_numbers_get_no_command() {
        assert!(identity("         0          0 4294967295\n"));
        assert!(!identity("         0     100000      65536\n"));
        assert!(!identity("0 1000 1\n1 100000 65536\n"));
        for (found, itself) in [
            (SEEN, true),
            (Found::Parent("/srv".into(), ROOT), true),
            (
                Found::NotHandedOver {
                    owner: ROOT,
                    sure: true,
                },
                false,
            ),
            (files(&["lodestar.db"], true), false),
        ] {
            for image in [true, false] {
                let m = text(&found, Place::Mapped(image));
                assert!(!m.contains("chown"), "{m}");
                for part in [
                    "may not be the server's own",
                    "userns-remap",
                    "LXC",
                    "(0:0)",
                ] {
                    assert!(m.contains(part), "{part}: {m}");
                }
                // Only an image's container has PUID and named volumes.
                assert_eq!(m.contains("PUID to 1500"), image && itself, "{m}");
                assert_eq!(m.contains("A named volume"), image, "{m}");
                assert!(m.ends_with(GUIDE), "{m}");
            }
        }
    }

    /// A command on a whole folder is safe only where every file in it was
    /// seen to have one name and Lodestar's user can put no other there.
    #[test]
    fn a_folder_with_a_hard_link_or_one_it_can_write_isnt_sure() {
        use std::os::unix::fs::PermissionsExt;
        let me = current();
        // Someone who may write nowhere here.
        let need = Owner(me.0 + 4_242, me.1 + 4_242);
        let base = tempfile::tempdir().unwrap();
        let is = |need| {
            let fd = open_folder(rustix::fs::CWD, base.path()).unwrap();
            sure(rustix::fd::AsFd::as_fd(&fd), need)
        };
        let deep = base.path().join("index/a");
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join("one"), b"").unwrap();
        std::os::unix::fs::symlink("/etc/passwd", deep.join("link")).unwrap();
        assert!(is(need));
        assert!(!is(me), "its own folder: it can write there");
        std::fs::set_permissions(&deep, PermissionsExt::from_mode(0o777)).unwrap();
        assert!(!is(need), "anyone can write below it");
        std::fs::set_permissions(&deep, PermissionsExt::from_mode(0o755)).unwrap();
        assert!(is(need));
        std::fs::hard_link(deep.join("one"), deep.join("two")).unwrap();
        assert!(!is(need), "a file of two names");
    }

    /// One that can't be opened wasn't looked at.
    #[test]
    fn a_folder_that_cant_be_opened_isnt_sure() {
        let gone = tempfile::tempdir().unwrap().path().join("gone");
        let unsure = Found::Folder {
            owner: ROOT,
            sure: false,
        };
        assert_eq!(folder(&gone, ROOT, NEED, &crate::data_dir::MARKERS), unsure);
        let empty = tempfile::tempdir().unwrap();
        assert_eq!(
            folder(empty.path(), ROOT, NEED, &crate::data_dir::MARKERS),
            SEEN
        );
    }

    #[test]
    fn a_wrong_group_isnt_called_another_user() {
        let found = Found::NotHandedOver {
            owner: Owner(1500, 4343),
            sure: true,
        };
        let m = text(&found, Place::Container);
        assert!(m.contains("belongs to another group (1500:4343)"), "{m}");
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
