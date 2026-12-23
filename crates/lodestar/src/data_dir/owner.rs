//! What a start says when the data folder, or the database in it, belongs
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
    /// Files of the database, by name, in a folder that's fine.
    Database(Vec<String>, Owner),
}

/// Where the message is read: in a container the folder's path is the
/// container's own, so the commands name the host's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    Container,
    Native,
}

impl Place {
    fn this() -> Place {
        match crate::companions::host().in_container {
            true => Place::Container,
            false => Place::Native,
        }
    }
}

/// [`message_for`], where this process runs.
pub fn message(dir: &Path, found: &Found, need: Owner) -> String {
    message_for(dir, found, need, Place::this())
}

/// The reason on the first line, then the fix, then the guide.
fn message_for(dir: &Path, found: &Found, need: Owner, place: Place) -> String {
    let shown = dir.display();
    let mut out = match found {
        Found::Folder(o) => format!(
            "the data folder {shown} belongs to another user ({o}), and Lodestar runs as {need}."
        ),
        Found::NotHandedOver(o) => format!(
            "the data folder {shown} belongs to another user ({o}), and Lodestar wasn't \
             allowed to give it to {need} (PUID:PGID)."
        ),
        Found::OthersFiles(o, n) => format!(
            "the data folder {shown} belongs to another user ({o}) and doesn't look like \
             Lodestar's: it holds other files (entries: {n}) and no lodestar.db, config.toml \
             or index. Lodestar runs as {need} and changed nothing."
        ),
        Found::Parent(p, o) => format!(
            "the data folder {shown} doesn't exist, and Lodestar, running as {need}, can't \
             make it: {} belongs to another user ({o}).",
            p.display()
        ),
        Found::Database(files, o) => format!(
            "{} in the data folder {shown} belongs to another user ({o}), and Lodestar runs \
             as {need}.",
            files.join(", ")
        ),
    };
    // Never a command here: it could give away a whole share.
    if let Found::OthersFiles(..) = found {
        out.push_str(match place {
            Place::Container => {
                "\nMap an empty folder to it instead (on Unraid, the Data path, such as \
                 /mnt/cache/appdata/lodestar)."
            }
            Place::Native => "\nPoint LODESTAR_DATA_DIR at an empty folder instead.",
        });
        let _ = write!(out, "\nMore: {GUIDE}");
        return out;
    }
    if place == Place::Container && matches!(found, Found::Folder(_) | Found::Parent(..)) {
        let _ = write!(
            out,
            "\nThe simplest fix: start the container without --user (in Compose, user:) and \
             set PUID={} and PGID={}. Lodestar then takes the folder over itself.\nOr stop \
             Lodestar and run",
            need.0, need.1
        );
    } else {
        out.push_str("\nStop Lodestar and run");
    }
    out.push_str(match found {
        Found::Database(..) => " this on the server, then start it again:",
        _ => {
            " this on the server, then start it again. Use it only on Lodestar's own folder, \
             not on appdata or a whole share:"
        }
    });
    let command = |root: &str, target: &str| {
        let on = |tail: &str| quoted(&format!("{target}{tail}"));
        match found {
            Found::Database(files, _) => {
                let files: Vec<String> = files.iter().map(|f| on(&format!("/{f}"))).collect();
                format!("{root}chown {need} {}", files.join(" "))
            }
            Found::Parent(..) => format!(
                "{root}mkdir -p {t} && {root}chown -R {need} {t}",
                t = on("")
            ),
            _ => format!("{root}chown -R {need} {}", on("")),
        }
    };
    match place {
        Place::Container => {
            let _ = write!(
                out,
                "\n  Docker: {}\n    (/path/to/data is the folder you mapped to {shown})\n  \
                 Unraid: {}\n    (or your own Data path)",
                command("sudo ", "/path/to/data"),
                command("", "/mnt/cache/appdata/lodestar"),
            );
        }
        Place::Native => {
            let _ = write!(out, "\n  {}", command("sudo ", &shown.to_string()));
        }
    }
    let _ = write!(out, "\nMore: {GUIDE}");
    out
}

/// Why a start failed with `e`, when the cause is an owner: `None` for any
/// other failure, or when this account can use what it needs. Looks only
/// after the failure, at the data folder and the database's own files.
pub fn explain(dir: &Path, e: &(dyn Error + 'static)) -> Option<String> {
    if denied(e) { closed(dir) } else { None }
}

/// [`explain`], for a failure known only by its text.
pub fn closed(dir: &Path) -> Option<String> {
    let need = current();
    if need.0 == 0 {
        return None;
    }
    found(dir, need).map(|f| message(dir, &f, need))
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
fn found(dir: &Path, need: Owner) -> Option<Found> {
    let all = Access::READ_OK | Access::WRITE_OK | Access::EXEC_OK;
    let theirs = |p: &Path, access| {
        let m = rustix::fs::stat(p).ok()?;
        let closed = m.st_uid != need.0 && rustix::fs::access(p, access).is_err();
        closed.then_some(Owner(m.st_uid, m.st_gid))
    };
    if matches!(rustix::fs::stat(dir), Err(rustix::io::Errno::NOENT)) {
        // The nearest folder above it that exists.
        let above = dir.ancestors().skip(1).find(|p| p.is_dir())?;
        let o = theirs(above, Access::WRITE_OK | Access::EXEC_OK)?;
        return Some(Found::Parent(above.to_path_buf(), o));
    }
    if let Some(o) = theirs(dir, all) {
        return Some(folder(dir, o, &super::MARKERS));
    }
    let mut owner = None;
    let files: Vec<String> = ["lodestar.db", "lodestar.db-wal", "lodestar.db-shm"]
        .into_iter()
        .filter(|name| {
            let o = theirs(&dir.join(name), Access::READ_OK | Access::WRITE_OK);
            owner = owner.or(o);
            o.is_some()
        })
        .map(str::to_owned)
        .collect();
    Some(Found::Database(files, owner?))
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

    fn text(found: &Found, place: Place) -> String {
        message_for(Path::new("/data"), found, NEED, place)
    }

    /// Each message: the reason with both users first, the guide last.
    #[test]
    fn every_message_names_the_folder_the_owner_and_the_user_needed() {
        for found in [
            Found::Folder(ROOT),
            Found::NotHandedOver(ROOT),
            Found::OthersFiles(ROOT, 3),
            Found::Parent("/srv".into(), ROOT),
            Found::Database(vec!["lodestar.db".into()], ROOT),
        ] {
            for place in [Place::Container, Place::Native] {
                let m = text(&found, place);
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

    #[test]
    fn a_container_gets_both_commands_and_the_simpler_fix() {
        let m = text(&Found::Folder(ROOT), Place::Container);
        for part in [
            "without --user",
            "PUID=1500 and PGID=100",
            "Docker: sudo chown -R 1500:100 /path/to/data\n",
            "the folder you mapped to /data",
            "Unraid: chown -R 1500:100 /mnt/cache/appdata/lodestar\n",
            "or your own Data path",
        ] {
            assert!(m.contains(part), "{part}: {m}");
        }
        // Started with PUID and PGID already: nothing about --user.
        let m = text(&Found::NotHandedOver(ROOT), Place::Container);
        assert!(!m.contains("--user"), "{m}");
        assert!(m.contains("sudo chown -R 1500:100 /path/to/data"), "{m}");
    }

    #[test]
    fn natively_the_command_has_the_folders_own_path() {
        let found = Found::Folder(ROOT);
        let m = message_for(Path::new("/srv/it's mine"), &found, NEED, Place::Native);
        assert!(
            m.contains(r"  sudo chown -R 1500:100 '/srv/it'\''s mine'"),
            "{m}"
        );
        assert!(!m.contains("Unraid") && !m.contains("--user"), "{m}");
        let m = text(&Found::Parent("/".into(), ROOT), Place::Native);
        assert!(
            m.contains("sudo mkdir -p /data && sudo chown -R 1500:100 /data"),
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
    fn the_database_command_names_its_files_and_not_the_folder() {
        let files = vec!["lodestar.db".to_owned(), "lodestar.db-wal".to_owned()];
        let m = text(&Found::Database(files, ROOT), Place::Container);
        assert!(!m.contains("chown -R"), "{m}");
        for part in [
            "sudo chown 1500:100 /path/to/data/lodestar.db /path/to/data/lodestar.db-wal\n",
            "/mnt/cache/appdata/lodestar/lodestar.db-wal\n",
        ] {
            assert!(m.contains(part), "{part}: {m}");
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
