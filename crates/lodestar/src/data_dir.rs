//! The data folder's own mode (S8-01).
//!
//! The data folder is owner-only on Unix (0700), so every file under it is
//! closed to other local users whatever mode each file gets. A folder
//! Lodestar creates is made so. An existing one Lodestar's user owns is
//! tightened at start, as the logs folder is (`logging/file.rs`), if it's
//! plainly Lodestar's: empty or holding one of its [`MARKERS`], and not the
//! filesystem root. Any other folder is never changed. On Unix, `serve`
//! refuses to start in a folder that belongs to another account or that
//! its group or others can write to ([`refuse_open_to_writers`]), naming
//! the fixes, and `backup`, `rollback` and `vacuum` refuse the same
//! folders; one others can only read gets one warning at start. No process-wide umask is set
//! for `serve`: outputs and companion files are meant for other users to
//! read.

use std::io;
use std::path::Path;

#[cfg(unix)]
pub mod owner;
#[cfg(unix)]
use owner::Owner;
#[cfg(unix)]
pub use owner::Role;

/// The mode the data folder gets on Unix.
#[cfg(unix)]
pub const MODE: u32 = 0o700;

/// Creates `dir` if it's missing: its missing parents with the default
/// mode, the folder itself owner-only on Unix. An existing folder is left as
/// it is. Returns whether it created the folder.
pub fn ensure(dir: &Path) -> io::Result<bool> {
    if dir.is_dir() {
        return Ok(false);
    }
    if let Some(parent) = dir.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    #[cfg(unix)]
    let builder = {
        let mut builder = std::fs::DirBuilder::new();
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, MODE);
        builder
    };
    #[cfg(not(unix))]
    let builder = std::fs::DirBuilder::new();
    match builder.create(dir) {
        Ok(()) => Ok(true),
        // Created meanwhile by another process: left as it is, like any existing folder.
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists && dir.is_dir() => Ok(false),
        Err(e) => Err(e),
    }
}

/// What Lodestar leaves in a data folder; one is enough.
#[cfg(unix)]
pub const MARKERS: [&std::ffi::CStr; 4] = [c"lodestar.db", c"config.toml", c"index", c"seal.key"];

/// Whether the folder open as `dir` is plainly Lodestar's: it holds one of
/// the [`MARKERS`] or nothing at all. A mis-pointed folder (`/srv`, a home
/// folder, a whole share) is neither, so it's never changed as a whole.
#[cfg(unix)]
pub fn looks_like_data(dir: rustix::fd::BorrowedFd<'_>) -> io::Result<bool> {
    looks_like(dir, &MARKERS)
}

/// A worker's folder: [`MARKERS`], and what the worker itself leaves
/// there (`secrets.key`, `cluster`).
#[cfg(unix)]
pub const WORKER_MARKERS: [&std::ffi::CStr; 6] = [
    c"lodestar.db",
    c"config.toml",
    c"index",
    c"seal.key",
    c"secrets.key",
    c"cluster",
];

/// [`looks_like_data`] for a worker's folder ([`WORKER_MARKERS`]).
#[cfg(target_os = "linux")]
pub fn looks_like_a_workers(dir: rustix::fd::BorrowedFd<'_>) -> io::Result<bool> {
    looks_like(dir, &WORKER_MARKERS)
}

/// [`looks_like_data`] with `markers`.
#[cfg(unix)]
fn looks_like(dir: rustix::fd::BorrowedFd<'_>, markers: &[&std::ffi::CStr]) -> io::Result<bool> {
    use rustix::fs::{AtFlags, Dir};
    let found =
        |name: &std::ffi::CStr| rustix::fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW).is_ok();
    if markers.iter().any(|m| found(m)) {
        return Ok(true);
    }
    let mut entries = Dir::read_from(dir)?;
    while let Some(entry) = entries.read() {
        let entry = entry?;
        if entry.file_name() != c"." && entry.file_name() != c".." {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Whether two `stat` results name the same folder (device and inode), as
/// a folder and the filesystem root are compared.
#[cfg(unix)]
pub fn same_dir(a: &rustix::fs::Stat, b: &rustix::fs::Stat) -> bool {
    (a.st_dev, a.st_ino) == (b.st_dev, b.st_ino)
}

/// What the start does with an existing data folder.
#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Owner-only already: nothing to do.
    Keep,
    /// Open, and owned by Lodestar's user: made owner-only.
    Tighten,
    /// Open, and Lodestar can't vouch for it (another account owns it, or
    /// it isn't plainly Lodestar's): left as it is, with a warning.
    Warn,
}

/// The decision for a folder with permission bits `mode`, owned by `owner`,
/// when Lodestar runs as `euid`.
#[cfg(unix)]
pub fn action(mode: u32, owner: u32, euid: u32) -> Action {
    match (mode & 0o077 == 0, owner == euid) {
        (true, _) => Action::Keep,
        (false, true) => Action::Tighten,
        (false, false) => Action::Warn,
    }
}

/// Makes the existing data folder owner-only when Lodestar's user owns it
/// and it's plainly Lodestar's ([`looks_like_data`], and not the filesystem
/// root). It's changed through a descriptor opened without following a
/// link, so a symlink is never followed for the change. Returns what it
/// did; anything it can't vouch for (a symlink, a folder it can't open or
/// read, the root, a folder holding others' files) is `Warn`, and the
/// caller warns only if the folder really is open.
#[cfg(unix)]
pub fn tighten(dir: &Path) -> Action {
    tighten_with(dir, &MARKERS)
}

/// [`tighten`], vouching for a folder that holds one of `markers`.
#[cfg(unix)]
fn tighten_with(dir: &Path, markers: &[&std::ffi::CStr]) -> Action {
    use rustix::fd::AsFd;
    use rustix::fs::{Mode, OFlags};
    let Ok(fd) = rustix::fs::open(
        dir,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    ) else {
        return Action::Warn;
    };
    let Ok(st) = rustix::fs::fstat(&fd) else {
        return Action::Warn;
    };
    #[allow(
        clippy::unnecessary_cast,
        reason = "st_mode is u16 on some Unix targets"
    )]
    let mode = st.st_mode as u32 & 0o777;
    let decided = action(mode, st.st_uid, rustix::process::geteuid().as_raw());
    if decided != Action::Tighten {
        return decided;
    }
    let Ok(root) = rustix::fs::stat("/") else {
        return Action::Warn;
    };
    if same_dir(&st, &root) || !matches!(looks_like(fd.as_fd(), markers), Ok(true)) {
        return Action::Warn;
    }
    match rustix::fs::fchmod(&fd, Mode::from_raw_mode(MODE as _)) {
        Ok(()) => Action::Tighten,
        Err(_) => Action::Warn,
    }
}

/// What [`refuse_open_to_writers`] may do to the folder first.
#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Prepare {
    /// Nothing (the offline commands): a missing folder passes, for the
    /// command to report.
    No,
    /// `serve`: create a missing folder owner-only, then [`tighten`] it.
    Serve,
    /// `worker`: as `Serve`, vouching for a worker's folder by
    /// [`WORKER_MARKERS`].
    Worker,
}

/// Why [`refuse_open_to_writers`] stopped.
#[cfg(unix)]
#[derive(Debug)]
pub enum FolderError {
    /// The folder couldn't be created.
    Create {
        path: std::path::PathBuf,
        source: io::Error,
    },
    /// The folder is refused; the text names the fixes.
    Refused(String),
}

/// On Unix, ahead of any read from the data folder: refuses it unless
/// it belongs to Lodestar's user or root (any owner, when Lodestar runs as
/// root) and neither its group nor others can write to it, sticky bit or
/// not (a POSIX ACL entry granting write shows in the group bits). With
/// [`Prepare::Serve`] or [`Prepare::Worker`], a missing folder is created
/// owner-only and [`tighten`]ed first, and one that can't be created is
/// [`FolderError::Create`]. The folder is judged through one handle opened
/// on it, so what's judged is what's opened. A folder reached through a
/// link is judged by the folder it names. A refusal names the fixes.
#[cfg(unix)]
pub fn refuse_open_to_writers(dir: &Path, prepare: Prepare) -> Result<(), FolderError> {
    use rustix::fs::{Mode, OFlags};
    let (role, markers): (Role, &[&std::ffi::CStr]) = match prepare {
        Prepare::Worker => (Role::Worker, &WORKER_MARKERS),
        _ => (Role::Server, &MARKERS),
    };
    if prepare != Prepare::No {
        ensure(dir).map_err(|source| FolderError::Create {
            path: dir.to_path_buf(),
            source,
        })?;
        let was = std::fs::metadata(dir).ok();
        if tighten_with(dir, markers) == Action::Tighten {
            // Ahead of logging: one line on standard error, which the
            // service manager or container keeps.
            use std::os::unix::fs::PermissionsExt;
            let was = was.map_or_else(|| "unknown".into(), |m| rwx(m.permissions().mode()));
            eprintln!(
                "lodestar: made the data folder {} owner-only (permissions were {was})",
                dir.display()
            );
        }
    }
    let refused = |m: String| FolderError::Refused(m);
    let fd = match rustix::fs::open(
        dir,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => fd,
        Err(rustix::io::Errno::NOENT) if prepare == Prepare::No => return Ok(()),
        Err(e) => {
            // Closed to this account: whose it is still shows from outside.
            let need = owner::current();
            let theirs = rustix::fs::stat(dir)
                .ok()
                .filter(|st| e == rustix::io::Errno::ACCESS && st.st_uid != need.0);
            return Err(refused(match theirs {
                Some(st) => {
                    let owner = Owner(st.st_uid, st.st_gid);
                    let found = owner::Found::Folder { owner, sure: false };
                    owner::message(dir, &found, need, role)
                }
                None => format!("opening the data folder {}: {e}", dir.display()),
            }));
        }
    };
    let st =
        rustix::fs::fstat(&fd).map_err(|e| refused(format!("reading {}: {e}", dir.display())))?;
    #[allow(
        clippy::unnecessary_cast,
        reason = "st_mode is u16 on some Unix targets"
    )]
    let mode = st.st_mode as u32;
    let need = owner::current();
    if anothers(st.st_uid, need.0) {
        let found = owner::folder(dir, Owner(st.st_uid, st.st_gid), need, markers);
        return Err(refused(owner::message(dir, &found, need, role)));
    }
    judge(dir, mode).map_err(refused)
}

/// Whether a data folder owned by `owner` is refused as another account's
/// when Lodestar runs as `euid`. Root can act on any account's folder
/// already, so the owner rule is for an unprivileged run (`sudo`
/// maintenance runs as root only when it keeps root: `PUID=0`).
#[cfg(unix)]
fn anothers(owner: u32, euid: u32) -> bool {
    owner != euid && owner != 0 && euid != 0
}

/// The decision for a data folder with mode `mode` whose owner is fine
/// ([`anothers`]).
#[cfg(unix)]
fn judge(dir: &Path, mode: u32) -> Result<(), String> {
    let shown = dir.display();
    if mode & 0o022 == 0 {
        return Ok(());
    }
    Err(format!(
        "other accounts can change the data folder {shown} (permissions {}). Remove their \
         write access (for example with chmod go-w {shown}) or give the folder to Lodestar's \
         user (chown). On a network share whose permissions come from how it's mounted, \
         change the mount options or use a local folder. Then try again.",
        rwx(mode)
    ))
}

/// `mode` as `ls -l` shows it: `rwxr-x--t`.
#[cfg(unix)]
fn rwx(mode: u32) -> String {
    let mut out: Vec<char> = (0..9)
        .map(|i| match mode & (0o400 >> i) != 0 {
            false => '-',
            true => ['r', 'w', 'x'][i % 3],
        })
        .collect();
    if mode & 0o1000 != 0 {
        out[8] = if out[8] == 'x' { 't' } else { 'T' };
    }
    out.into_iter().collect()
}

/// The folder's permission bits when its group or others have any access,
/// else `None` (and always `None` off Unix).
pub fn open_mode(dir: &Path) -> Option<u32> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir).ok()?.permissions().mode() & 0o777;
        (mode & 0o077 != 0).then_some(mode)
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        None
    }
}

/// At start: tightens the data folder when Lodestar can vouch for it
/// ([`tighten`]), and logs one warning when it's still open to its group or
/// others.
pub fn secure(dir: &Path) {
    #[cfg(unix)]
    if tighten(dir) != Action::Warn {
        return;
    }
    if open_mode(dir).is_some() {
        use crate::logging::events;
        use lodestar_log::{Path as LogPath, log_event};
        log_event!(events::SYSTEM_DATA_DIR_OPEN, path = LogPath::new(dir));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_folder_is_created_and_an_existing_one_is_left() {
        let base = tempfile::tempdir().unwrap();
        let dir = base.path().join("a").join("data");
        assert!(ensure(&dir).unwrap());
        assert!(dir.is_dir());
        assert!(!ensure(&dir).unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn only_an_open_folder_lodestars_user_owns_is_tightened() {
        assert_eq!(action(0o700, 7, 7), Action::Keep);
        assert_eq!(action(0o700, 8, 7), Action::Keep);
        assert_eq!(action(0o755, 7, 7), Action::Tighten);
        assert_eq!(action(0o750, 7, 7), Action::Tighten);
        assert_eq!(action(0o755, 8, 7), Action::Warn);
        assert_eq!(action(0o701, 8, 7), Action::Warn);
    }

    #[cfg(unix)]
    fn mode_of(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[cfg(unix)]
    fn set_mode(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_new_folder_is_owner_only_whatever_the_umask() {
        let base = tempfile::tempdir().unwrap();
        let dir = base.path().join("data");
        ensure(&dir).unwrap();
        assert_eq!(mode_of(&dir) & 0o077, 0, "mode {:o}", mode_of(&dir));
        assert_eq!(open_mode(&dir), None);
    }

    #[cfg(unix)]
    #[test]
    fn an_open_folder_lodestars_user_owns_becomes_owner_only() {
        let base = tempfile::tempdir().unwrap();
        let dir = base.path().join("data");
        std::fs::create_dir(&dir).unwrap();
        set_mode(&dir, 0o755);
        assert_eq!(tighten(&dir), Action::Tighten);
        assert_eq!(mode_of(&dir), 0o700);
        assert_eq!(tighten(&dir), Action::Keep);
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_holding_lodestars_files_is_tightened() {
        let base = tempfile::tempdir().unwrap();
        let dir = base.path().join("data");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("lodestar.db"), b"").unwrap();
        std::fs::write(dir.join("seal.key"), b"").unwrap();
        set_mode(&dir, 0o755);
        assert_eq!(tighten(&dir), Action::Tighten);
        assert_eq!(mode_of(&dir), 0o700);
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_that_isnt_plainly_lodestars_is_never_changed_and_is_warned_about() {
        crate::test_log::install();
        let base = tempfile::tempdir().unwrap();
        let dir = base.path().join("share");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("notes.txt"), b"").unwrap();
        set_mode(&dir, 0o755);
        assert_eq!(tighten(&dir), Action::Warn);
        secure(&dir);
        assert_eq!(mode_of(&dir), 0o755);
        let log = crate::test_log::text();
        assert!(log.contains("system.data_dir_open"), "{log}");
    }

    /// Why the supervisor tightens before it creates `bin`: a folder
    /// holding only `bin` isn't one `tighten` can vouch for.
    #[cfg(unix)]
    #[test]
    fn a_folder_holding_only_bin_is_not_tightened() {
        let base = tempfile::tempdir().unwrap();
        let dir = base.path().join("data");
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        set_mode(&dir, 0o755);
        assert_eq!(tighten(&dir), Action::Warn);
        assert_eq!(mode_of(&dir), 0o755);
    }

    /// A folder holding only the `seal.key` a command made in it is
    /// Lodestar's, and is tightened.
    #[cfg(unix)]
    #[test]
    fn a_folder_holding_only_the_seal_key_is_tightened() {
        let base = tempfile::tempdir().unwrap();
        let dir = base.path().join("data");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("seal.key"), [7u8; 32]).unwrap();
        set_mode(&dir, 0o755);
        assert_eq!(tighten(&dir), Action::Tighten);
        assert_eq!(mode_of(&dir), 0o700);
    }

    #[cfg(unix)]
    #[test]
    fn the_root_comparison_matches_only_the_same_folder() {
        let base = tempfile::tempdir().unwrap();
        let (a, b) = (base.path().join("a"), base.path().join("b"));
        std::fs::create_dir(&a).unwrap();
        std::fs::create_dir(&b).unwrap();
        let st = |p: &Path| rustix::fs::stat(p).unwrap();
        assert!(same_dir(&st(&a), &st(&a)));
        assert!(same_dir(&st(&a), &st(&base.path().join("b/../a"))));
        assert!(!same_dir(&st(&a), &st(&b)));
        assert!(!same_dir(&st(&a), &st(base.path())));
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_folder_is_never_changed_and_is_warned_about() {
        crate::test_log::install();
        let base = tempfile::tempdir().unwrap();
        let real = base.path().join("real");
        std::fs::create_dir(&real).unwrap();
        set_mode(&real, 0o755);
        let link = base.path().join("data-via-a-link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(!ensure(&link).unwrap());
        assert_eq!(tighten(&link), Action::Warn);
        secure(&link);
        assert_eq!(mode_of(&real), 0o755);
        let log = crate::test_log::text();
        assert!(log.contains("system.data_dir_open"), "{log}");
    }

    #[cfg(unix)]
    #[test]
    fn a_dangling_symlink_is_an_error() {
        let base = tempfile::tempdir().unwrap();
        let link = base.path().join("data");
        std::os::unix::fs::symlink(base.path().join("missing"), &link).unwrap();
        assert!(ensure(&link).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_others_can_write_is_refused_with_its_fix() {
        let dir = Path::new("/srv/lodestar");
        for (mode, shown) in [
            (0o40777, "rwxrwxrwx"),
            (0o41777, "rwxrwxrwt"),
            (0o40770, "rwxrwx---"),
            (0o40702, "rwx----w-"),
            (0o41702, "rwx----wT"),
        ] {
            let e = judge(dir, mode).unwrap_err();
            assert!(e.contains(&format!("(permissions {shown})")), "{e}");
            assert!(e.contains("chmod go-w /srv/lodestar"), "{e}");
            assert!(e.contains("mount options"), "{e}");
        }
        for mode in [0o40700, 0o40750, 0o40755, 0o41755] {
            assert_eq!(judge(dir, mode), Ok(()), "{mode:o}");
        }
        assert!(!anothers(7, 7) && !anothers(0, 7) && anothers(8, 7));
        // Run as root, the owner doesn't decide.
        assert!(!anothers(8, 0));
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_lodestar_tightens_passes_and_one_it_cant_is_refused() {
        let base = tempfile::tempdir().unwrap();
        // Missing: made owner-only with `make`; left to the command without.
        let missing = base.path().join("missing");
        assert!(refuse_open_to_writers(&missing, Prepare::No).is_ok());
        assert!(!missing.exists());
        assert!(refuse_open_to_writers(&missing, Prepare::Serve).is_ok());
        assert_eq!(mode_of(&missing), 0o700);
        // Lodestar's own: tightened, then fine.
        let data = base.path().join("data");
        std::fs::create_dir(&data).unwrap();
        std::fs::write(data.join("lodestar.db"), b"").unwrap();
        set_mode(&data, 0o777);
        assert!(refuse_open_to_writers(&data, Prepare::No).is_err());
        assert_eq!(mode_of(&data), 0o777);
        assert!(refuse_open_to_writers(&data, Prepare::Serve).is_ok());
        assert_eq!(mode_of(&data), 0o700);
        // Not plainly Lodestar's: left as it is, and refused.
        let share = base.path().join("share");
        std::fs::create_dir(&share).unwrap();
        std::fs::write(share.join("notes.txt"), b"").unwrap();
        set_mode(&share, 0o777);
        assert!(refuse_open_to_writers(&share, Prepare::Serve).is_err());
        assert_eq!(mode_of(&share), 0o777);
        // Readable by others only: passes, with the start's warning.
        set_mode(&share, 0o755);
        assert!(refuse_open_to_writers(&share, Prepare::Serve).is_ok());
        // Through a link, the folder it names decides.
        let link = base.path().join("via-link");
        std::os::unix::fs::symlink(&share, &link).unwrap();
        set_mode(&share, 0o1777);
        assert!(refuse_open_to_writers(&link, Prepare::Serve).is_err());
        assert_eq!(mode_of(&share), 0o777);
    }

    /// With `make`, a folder that can't be made is refused, never passed.
    #[cfg(unix)]
    #[test]
    fn a_folder_that_cant_be_made_is_refused() {
        let base = tempfile::tempdir().unwrap();
        let path = base.path().join("data");
        std::fs::write(&path, b"x").unwrap();
        for dir in [path.clone(), path.join("inside")] {
            match refuse_open_to_writers(&dir, Prepare::Serve) {
                Err(FolderError::Create { path, .. }) => assert_eq!(path, dir),
                other => panic!("expected a creation error, got {other:?}"),
            }
        }
    }

    /// A worker's established folder, open to everyone, is made
    /// owner-only for the worker; as a data folder it's refused.
    #[cfg(unix)]
    #[test]
    fn an_open_worker_folder_is_tightened_for_the_worker() {
        let base = tempfile::tempdir().unwrap();
        let dir = base.path().join("worker");
        std::fs::create_dir_all(dir.join("cluster")).unwrap();
        std::fs::write(dir.join("secrets.key"), b"").unwrap();
        set_mode(&dir, 0o777);
        assert!(refuse_open_to_writers(&dir, Prepare::Serve).is_err());
        assert_eq!(mode_of(&dir), 0o777);
        assert!(refuse_open_to_writers(&dir, Prepare::Worker).is_ok());
        assert_eq!(mode_of(&dir), 0o700);
    }

    #[test]
    fn a_file_in_the_way_is_an_error() {
        let base = tempfile::tempdir().unwrap();
        let path = base.path().join("data");
        std::fs::write(&path, b"x").unwrap();
        assert!(ensure(&path).is_err());
    }
}
