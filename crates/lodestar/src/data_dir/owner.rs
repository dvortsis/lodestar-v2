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
    /// The data folder; `seen` when what's in it could be read, and is
    /// Lodestar's or nothing.
    Folder { owner: Owner, seen: bool },
    /// The data folder, at a start that hands it over (`PUID`/`PGID`) and
    /// wasn't allowed to.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    NotHandedOver { owner: Owner, seen: bool },
    /// The data folder, holding this many files and folders and none of
    /// Lodestar's.
    OthersFiles(Owner, usize),
    /// The data folder is the whole filesystem.
    Root(Owner),
    /// The folder the missing data folder would be made in.
    Parent(PathBuf, Owner),
    /// Lodestar's own files, by name, in a folder that's fine; `more` when
    /// folders in it are someone else's too.
    Files {
        names: Vec<String>,
        owner: Owner,
        more: bool,
    },
}

/// Where the message is read: in a container the folder's path is the
/// container's own, so the commands name the host's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    Container,
    Native,
    /// Either, where user numbers aren't the server's own (rootless
    /// Docker, `userns-remap`): one read here is wrong in a command there.
    Mapped,
}

/// Whether `map`, a `/proc/<pid>/uid_map`, gives every user its own number.
fn identity(map: &str) -> bool {
    map.split_whitespace().eq(["0", "0", "4294967295"])
}

/// The message, where this process runs.
pub fn message(dir: &Path, found: &Found, need: Owner, role: Role) -> String {
    let mapped = std::fs::read_to_string("/proc/self/uid_map").is_ok_and(|m| !identity(&m));
    let place = match crate::companions::host().in_container {
        _ if mapped => Place::Mapped,
        true => Place::Container,
        false => Place::Native,
    };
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

/// The reason on the first line, then the fix, then the guide.
fn message_for(dir: &Path, found: &Found, need: Owner, role: Role, place: Place) -> String {
    let shown = dir.display();
    let (who, unraid, field, own) = match role {
        Role::Server => (
            "Lodestar",
            "/mnt/cache/appdata/lodestar",
            "Data",
            "lodestar.db",
        ),
        Role::Worker => (
            "the worker",
            "/mnt/cache/appdata/lodestar-worker",
            "State",
            "secrets.key",
        ),
    };
    let theirs = |o: &Owner| match o.0 == need.0 {
        true => format!("another group ({o})"),
        false => format!("another user ({o})"),
    };
    let mut out = match found {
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
        Found::Files { names, owner, .. } => format!(
            "{} in the data folder {shown} belong{} to {}, and {who} runs as {need}.",
            names.join(", "),
            if names.len() == 1 { "s" } else { "" },
            theirs(owner)
        ),
    };
    // Never a command here: it could give away a whole share.
    if let Found::OthersFiles(..) | Found::Root(..) = found {
        let _ = match place {
            Place::Container | Place::Mapped => write!(
                out,
                "\nMap an empty folder to it instead (on Unraid, the {field} path, such as \
                 {unraid})."
            ),
            Place::Native => write!(out, "\nPoint it at an empty folder instead."),
        };
        let _ = write!(out, "\nMore: {GUIDE}");
        return out;
    }
    if place == Place::Mapped {
        let _ = write!(
            out,
            "\nUser numbers here aren't the server's own (rootless Docker or userns-remap), so \
             a command with {need} would be wrong there. Use a named volume for {shown}, or \
             give what's named above to the number that /etc/subuid on the server makes of \
             user {}.\nMore: {GUIDE}",
            need.0
        );
        return out;
    }
    // Root's group is no answer: PGID=0 is refused at the start.
    let (pgid, to) = match need {
        Owner(u, 0) => ("a group such as 100".to_owned(), u.to_string()),
        Owner(u, g) => (g.to_string(), format!("{u}:{g}")),
    };
    let new_user = matches!(found, Found::Folder { .. } | Found::Parent(..));
    if place == Place::Container && role == Role::Server && new_user {
        let _ = write!(
            out,
            "\nThe simplest fix: start the container without --user (in Compose, user:), and \
             set PUID to {} and PGID to {pgid}. Lodestar then takes the folder over itself.\n\
             Or stop Lodestar and run",
            need.0
        );
    } else {
        let _ = write!(out, "\nStop {who} and run");
    }
    out.push_str(" this on the server, then start it again");
    match found {
        Found::Files { .. } => out.push(':'),
        Found::Folder { seen: false, .. } | Found::NotHandedOver { seen: false, .. } => {
            let _ = write!(
                out,
                ". What's in the folder can't be seen from here: list it with sudo ls -A, and \
                 use this only if it's empty or holds {own}, and not on appdata or a whole \
                 share:"
            );
        }
        _ => {
            let _ = write!(
                out,
                ". Use it only on {who}'s own folder, not on appdata or a whole share:"
            );
        }
    }
    let command = |root: &str, target: &str| {
        let t = quoted(target);
        match found {
            Found::Files { names, .. } => {
                let each = names.iter().map(|n| quoted(&format!("{target}/{n}")));
                // Never through a link: `-h` changes the link itself.
                format!("{root}chown -h {to} {}", each.collect::<Vec<_>>().join(" "))
            }
            Found::Parent(..) => format!("{root}mkdir -p {t} && {root}chown -R {to} {t}"),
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
        Place::Native | Place::Mapped => {
            write!(out, "\n  {}", command("sudo ", &full(dir)))
        }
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
fn found(dir: &Path, need: Owner, role: Role) -> Option<Found> {
    let all = Access::READ_OK | Access::WRITE_OK | Access::EXEC_OK;
    let theirs = |p: &Path, access| {
        let m = rustix::fs::stat(p).ok()?;
        // Not a read-only mount, which no owner changes.
        let shut = matches!(
            rustix::fs::access(p, access),
            Err(rustix::io::Errno::ACCESS | rustix::io::Errno::PERM)
        );
        (m.st_uid != need.0 && shut).then_some(Owner(m.st_uid, m.st_gid))
    };
    if matches!(rustix::fs::stat(dir), Err(rustix::io::Errno::NOENT)) {
        // The nearest folder above it that exists.
        let above = dir.ancestors().skip(1).find(|p| p.is_dir())?;
        let o = theirs(above, Access::WRITE_OK | Access::EXEC_OK)?;
        return Some(Found::Parent(above.to_path_buf(), o));
    }
    if let Some(o) = theirs(dir, all) {
        let markers: &[&std::ffi::CStr] = match role {
            Role::Server => &super::MARKERS,
            Role::Worker => &super::WORKER_MARKERS,
        };
        return Some(folder(dir, o, markers));
    }
    let mut owner = None;
    let mut closed = |name: &str, access| {
        // Itself, and only an ordinary file: a link's target may be
        // anything.
        let p = dir.join(name);
        let file = std::fs::symlink_metadata(&p).is_ok_and(|m| m.is_file());
        let o = file.then(|| theirs(&p, access)).flatten();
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
    let owner = owner.filter(|_| !names.is_empty())?;
    let more = ["index", "bin", "logs", "cluster"].iter().any(|d| {
        let p = dir.join(d);
        let folder = std::fs::symlink_metadata(&p).is_ok_and(|m| m.is_dir());
        folder && theirs(&p, all).is_some()
    });
    Some(Found::Files { names, owner, more })
}

/// The data folder `dir` of `owner`: [`Found::OthersFiles`] when it can be
/// read and is plainly not Lodestar's, by `markers`.
pub(super) fn folder(dir: &Path, owner: Owner, markers: &[&std::ffi::CStr]) -> Found {
    use rustix::fd::AsFd;
    use rustix::fs::{Mode, OFlags};
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
    let Ok(fd) = rustix::fs::open(dir, flags, Mode::empty()) else {
        return Found::Folder { owner, seen: false };
    };
    match super::looks_like(fd.as_fd(), markers) {
        Ok(false) => Found::OthersFiles(owner, entries(fd.as_fd())),
        looks => Found::Folder {
            owner,
            seen: looks.is_ok(),
        },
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
    const SEEN: Found = Found::Folder {
        owner: ROOT,
        seen: true,
    };

    fn text(found: &Found, place: Place) -> String {
        message_for(Path::new("/data"), found, NEED, Role::Server, place)
    }

    fn files(names: &[&str], more: bool) -> Found {
        Found::Files {
            names: names.iter().map(|n| (*n).to_owned()).collect(),
            owner: ROOT,
            more,
        }
    }

    /// Each message: the reason with both users first, the guide last.
    #[test]
    fn every_message_names_the_folder_the_owner_and_the_user_needed() {
        let (owner, unseen) = (ROOT, false);
        for found in [
            SEEN,
            Found::Folder {
                owner,
                seen: unseen,
            },
            Found::NotHandedOver { owner, seen: true },
            Found::NotHandedOver {
                owner,
                seen: unseen,
            },
            Found::OthersFiles(ROOT, 3),
            Found::Parent("/srv".into(), ROOT),
            files(&["lodestar.db"], true),
        ] {
            for place in [Place::Container, Place::Native] {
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
                    assert_eq!(
                        m.contains("chown -R"),
                        m.contains("not on appdata or a whole share"),
                        "{m}"
                    );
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
            seen: true,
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

    /// The folder's contents couldn't be read: the command comes with what
    /// to check first.
    #[test]
    fn a_folder_that_cant_be_seen_into_says_what_to_check() {
        for (role, own) in [
            (Role::Server, "holds lodestar.db"),
            (Role::Worker, "holds secrets.key"),
        ] {
            let found = Found::Folder {
                owner: ROOT,
                seen: false,
            };
            for place in [Place::Container, Place::Native] {
                let m = message_for(Path::new("/data"), &found, NEED, role, place);
                assert!(m.contains("only if it's empty") && m.contains(own), "{m}");
            }
        }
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
                "sudo mkdir -p {missing} && sudo chown -R 1500:100 {missing}\n"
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

    /// Where user numbers are mapped, one read here is another there.
    #[test]
    fn mapped_user_numbers_get_no_command() {
        assert!(identity("         0          0 4294967295\n"));
        assert!(!identity("         0     100000      65536\n"));
        assert!(!identity("0 1000 1\n1 100000 65536\n"));
        for found in [
            SEEN,
            Found::NotHandedOver {
                owner: ROOT,
                seen: false,
            },
            Found::Parent("/srv".into(), ROOT),
            files(&["lodestar.db"], true),
        ] {
            let m = text(&found, Place::Mapped);
            assert!(!m.contains("chown") && !m.contains("PUID to"), "{m}");
            for part in ["userns-remap", "a named volume", "/etc/subuid", "(0:0)"] {
                assert!(m.contains(part), "{part}: {m}");
            }
            assert!(m.ends_with(GUIDE), "{m}");
        }
    }

    /// One that can't be opened wasn't seen into.
    #[test]
    fn a_folder_that_cant_be_opened_wasnt_seen() {
        let gone = tempfile::tempdir().unwrap().path().join("gone");
        let unseen = Found::Folder {
            owner: ROOT,
            seen: false,
        };
        assert_eq!(folder(&gone, ROOT, &crate::data_dir::MARKERS), unseen);
        let empty = tempfile::tempdir().unwrap();
        assert_eq!(folder(empty.path(), ROOT, &crate::data_dir::MARKERS), SEEN);
    }

    #[test]
    fn a_wrong_group_isnt_called_another_user() {
        let found = Found::NotHandedOver {
            owner: Owner(1500, 4343),
            seen: true,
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
