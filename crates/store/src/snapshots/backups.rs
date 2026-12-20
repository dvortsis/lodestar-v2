//! The backups `lodestar backup` writes to its default folder,
//! `<data>/backups` (owner decisions §2.103): each a folder
//! `lodestar-backup-<YYYYMMDD>-<HHMMSS>` holding a copy of the store
//! beside `seal.key`, `auth.json`, `config.toml` and a README.
//!
//! The hourly pass ([`Store::purge_snapshots`](crate::Store::purge_snapshots))
//! treats each one's `lodestar.db` as a snapshot ([`Kind::Backup`]): the
//! same purge, holds, lists, unseal and 90-day expiry. A backup that
//! expires or fails closed goes as a whole folder ([`remove`]).
//!
//! A backup is written as `lodestar-backup-<stamp>.partial` and renamed to
//! its final name only once complete, while the command holds the
//! folder; only final names are purged. A `.partial` folder is the
//! command's while it holds it (a `flock` on Unix, a handle without
//! `FILE_SHARE_DELETE` on Windows) and is never touched then; one nothing
//! holds was left by a backup that stopped part-way, and is deleted
//! ([`clear_partials`]).

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

use super::{Kind, Snapshot, modified};

/// The default backup folder's name, inside the data folder (the store's
/// own folder).
pub const DIR: &str = "backups";
/// Every backup folder's name starts so; the stamp follows.
pub const PREFIX: &str = "lodestar-backup-";
/// The suffix of a backup folder while it's written.
pub const PARTIAL: &str = ".partial";
/// The copy of the store inside a backup folder.
pub const DB: &str = "lodestar.db";
/// Every file a backup folder can hold, the copy of the store first: the
/// only names [`remove`] deletes.
pub const FILES: [&str; 5] = [DB, "config.toml", "seal.key", "auth.json", "README.txt"];
/// SQLite's side files of the copy.
const SIDE: [&str; 3] = ["-wal", "-shm", "-journal"];

/// The default backup folder of the store at `db`.
pub fn folder(db: &Path) -> PathBuf {
    match db.parent() {
        Some(d) if !d.as_os_str().is_empty() => d.join(DIR),
        _ => PathBuf::from(DIR),
    }
}

/// The UTC time (Unix seconds) a `YYYYMMDD-HHMMSS` stamp names.
pub fn stamp_secs(stamp: &str) -> Option<i64> {
    let b = stamp.as_bytes();
    if b.len() != 15
        || b[8] != b'-'
        || !b
            .iter()
            .enumerate()
            .all(|(i, c)| i == 8 || c.is_ascii_digit())
    {
        return None;
    }
    let n = |r: std::ops::Range<usize>| stamp[r].parse::<i64>().ok();
    let (y, mo, d) = (n(0..4)?, n(4..6)?, n(6..8)?);
    let (h, mi, s) = (n(9..11)?, n(11..13)?, n(13..15)?);
    if !(1..=12).contains(&mo) || d < 1 || d > days_in_month(y, mo) || h > 23 || mi > 59 || s > 59 {
        return None;
    }
    Some(days_from_civil(y, mo, d) * 86_400 + h * 3_600 + mi * 60 + s)
}

fn days_in_month(y: i64, m: i64) -> i64 {
    match m {
        2 if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Days since 1970-01-01 of a proleptic Gregorian date.
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The stamp's time of a finished backup folder's name.
pub fn parse_name(name: &str) -> Option<i64> {
    stamp_secs(name.strip_prefix(PREFIX)?)
}

/// Whether `name` is a backup folder being written (or left part-way).
pub fn is_partial(name: &str) -> bool {
    name.strip_prefix(PREFIX)
        .and_then(|r| r.strip_suffix(PARTIAL))
        .is_some_and(|s| stamp_secs(s).is_some())
}

/// The real folders directly in `dir` whose names `keep` accepts, and
/// the entries that couldn't be looked at. Links, junctions and files are
/// never followed or listed. A missing or linked `dir` has none; one
/// another account could change is refused ([`guarded`]).
type Listed = (Vec<(String, PathBuf)>, Unread);

/// The entries that couldn't be looked at, and why.
type Unread = Vec<(PathBuf, io::Error)>;

fn entries(dir: &Path, keep: impl Fn(&str) -> bool) -> io::Result<Listed> {
    match std::fs::symlink_metadata(dir) {
        Ok(m) if m.is_dir() && !is_link(&m) => guarded(dir, &m)?,
        Ok(_) => return Ok(Default::default()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Default::default()),
        Err(e) => return Err(e),
    }
    let (mut out, mut unread) = (Vec::new(), Vec::new());
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if !keep(&name) {
            continue;
        }
        let path = entry.path();
        match std::fs::symlink_metadata(&path) {
            Ok(m) if m.is_dir() && !is_link(&m) => out.push((name, path)),
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => unread.push((path, e)),
        }
    }
    Ok((out, unread))
}

/// Refuses the backup folder `dir` (`meta`, its own metadata) when an
/// account other than the data folder's owner and root owns it, or its
/// group or others can write to it without the sticky bit: they could put
/// a link in place of a backup between its check and its deletion. On
/// Windows the folders are held open as themselves instead ([`pin`]).
#[cfg(unix)]
fn guarded(dir: &Path, meta: &std::fs::Metadata) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let owner = match dir.parent() {
        Some(p) if !p.as_os_str().is_empty() => std::fs::metadata(p)?.uid(),
        _ => std::fs::metadata(".")?.uid(),
    };
    let trusted = meta.uid() == owner || meta.uid() == 0;
    let open = meta.mode() & 0o022 != 0 && meta.mode() & 0o1000 == 0;
    if trusted && !open {
        return Ok(());
    }
    Err(io::Error::other(format!(
        "other accounts can change it (owner uid {}, permissions {:o}), so its backups are \
         left alone; remove the others' write access to it",
        meta.uid(),
        meta.mode() & 0o7777
    )))
}

#[cfg(not(unix))]
fn guarded(_dir: &Path, _meta: &std::fs::Metadata) -> io::Result<()> {
    Ok(())
}

/// A link, or on Windows any reparse point (a junction included).
fn is_link(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const REPARSE_POINT: u32 = 0x400;
        if meta.file_attributes() & REPARSE_POINT != 0 {
            return true;
        }
    }
    meta.file_type().is_symlink()
}

/// On Windows, holds the folder `dir` open as itself (never through a
/// link or junction) without sharing delete, so while it's held nothing
/// can rename, replace or delete it, and a path through it leads where it
/// did when it was checked. `None` on Unix, where [`guarded`] covers it,
/// and for a folder that's gone.
#[cfg(windows)]
pub(super) fn pin(dir: &Path) -> io::Result<Option<File>> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    const FILE_READ_ATTRIBUTES: u32 = 0x80;
    const SHARE_READ_WRITE: u32 = 0x1 | 0x2;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const REPARSE_POINT: u32 = 0x400;
    let opened = std::fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(SHARE_READ_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(dir);
    let held = match opened {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let meta = held.metadata()?;
    if !meta.is_dir() || meta.file_attributes() & REPARSE_POINT != 0 {
        return Err(io::Error::other("not a real folder"));
    }
    Ok(Some(held))
}

#[cfg(not(windows))]
pub(super) fn pin(_dir: &Path) -> io::Result<Option<File>> {
    Ok(None)
}

/// The finished backups in the default folder of the store at `db`, oldest
/// first, each as the snapshot its `lodestar.db` is, and the backups that
/// couldn't be looked at. Taken at the earlier of its name's stamp (taken
/// as the backup starts, ahead of the copy) and the copy's modification
/// time, so a deletion made while the copy was written is looked up in it.
pub(super) fn list_all(db: &Path) -> io::Result<(Vec<Snapshot>, Unread)> {
    let (dirs, mut unread) = entries(&folder(db), |n| parse_name(n).is_some())?;
    let mut out = Vec::new();
    for (name, dir) in dirs {
        let path = dir.join(DB);
        match std::fs::symlink_metadata(&path) {
            Ok(m) if m.is_file() => {}
            Ok(_) => continue,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => {
                unread.push((dir, e));
                continue;
            }
        }
        let stamp = parse_name(&name);
        let taken_at = match (stamp, modified(&path)) {
            (Some(s), Some(m)) => Some(s.min(m)),
            (s, m) => s.or(m),
        };
        out.push(Snapshot {
            path,
            name,
            kind: Kind::Backup,
            taken_at,
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok((out, unread))
}

/// [`list_all`]'s backups; a backup that couldn't be looked at is an
/// error.
pub fn list(db: &Path) -> io::Result<Vec<Snapshot>> {
    let (out, mut unread) = list_all(db)?;
    match unread.pop() {
        None => Ok(out),
        Some((_, e)) => Err(e),
    }
}

/// The pair key of the `seal.key` beside a backup's copy of the store
/// `db`, in its own folder in the default backup folder: read only, from a
/// regular file of exactly 32 bytes. `None` for any other path, or when
/// there's no such file.
pub(super) fn own_key(db: &Path) -> Option<crate::pair_key::PairKey> {
    let dir = db.parent()?;
    let name = dir.file_name()?.to_str()?;
    if parse_name(name).is_none() || db.file_name()? != DB || dir.parent()?.file_name()? != DIR {
        return None;
    }
    let key = dir.join("seal.key");
    let meta = std::fs::symlink_metadata(&key).ok()?;
    if !meta.is_file() || meta.len() != 32 {
        return None;
    }
    let seal: [u8; 32] = std::fs::read(&key).ok()?.try_into().ok()?;
    Some(crate::pair_key::PairKey::from_seal_key(&seal))
}

/// Deletes the backup folder holding `db` (its copy of the store): the
/// copy and its side files first, then the rest of [`FILES`], then the
/// folder. Only those names: anything else in it stays, and the folder
/// with it. Whether the copy is gone, and what couldn't be deleted.
pub(super) fn remove(db: &Path) -> (bool, Vec<(PathBuf, io::Error)>) {
    let Some(dir) = db.parent() else {
        return (
            false,
            vec![(db.to_path_buf(), io::ErrorKind::InvalidInput.into())],
        );
    };
    match pin(dir) {
        Ok(held) => remove_dir(dir, held),
        Err(e) => (false, vec![(dir.to_path_buf(), e)]),
    }
}

/// [`remove`]'s work on the folder `dir`, held (`held`) while its files
/// go, and let go for the folder itself.
fn remove_dir(dir: &Path, held: Option<File>) -> (bool, Vec<(PathBuf, io::Error)>) {
    let mut failed = Vec::new();
    let mut remove = |p: PathBuf| match std::fs::remove_file(&p) {
        Ok(()) => true,
        Err(e) if e.kind() == io::ErrorKind::NotFound => true,
        Err(e) => {
            failed.push((p, e));
            false
        }
    };
    let gone = remove(dir.join(DB));
    for side in SIDE {
        remove(dir.join(format!("{DB}{side}")));
    }
    for name in &FILES[1..] {
        remove(dir.join(name));
    }
    drop(held);
    match std::fs::remove_dir(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => failed.push((dir.to_path_buf(), e)),
    }
    (gone, failed)
}

/// What [`clear_partials`] did with one `.partial` folder.
#[derive(Debug)]
pub(super) enum Partial {
    /// A backup is writing it: left alone.
    Busy,
    /// Left by a backup that stopped part-way: deleted.
    Removed(PathBuf),
    /// Left part-way, and deleting it (or looking at it) failed.
    Failed(PathBuf, io::Error),
}

/// Deletes the `.partial` folders in the default backup folder of the
/// store at `db` that no backup holds, and leaves the held ones alone.
/// Fails when the default folder can't be looked at.
pub(super) fn clear_partials(db: &Path) -> io::Result<Vec<Partial>> {
    let (dirs, unread) = entries(&folder(db), is_partial)?;
    let mut out: Vec<Partial> = unread
        .into_iter()
        .map(|(path, e)| Partial::Failed(path, e))
        .collect();
    for (_, dir) in dirs {
        let claimed = match claim(&dir) {
            Ok(Some(c)) => c,
            Ok(None) => {
                out.push(Partial::Busy);
                continue;
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => {
                out.push(Partial::Failed(dir, e));
                continue;
            }
        };
        let (_, mut failed) = remove_dir(&dir, Some(claimed));
        out.push(match failed.pop() {
            None => Partial::Removed(dir),
            Some((path, e)) => Partial::Failed(path, e),
        });
    }
    Ok(out)
}

/// Takes a `.partial` folder that no backup holds, or `None` while one
/// does. Held while its files are deleted, so a backup can't take it
/// meanwhile.
#[cfg(unix)]
fn claim(dir: &Path) -> io::Result<Option<File>> {
    use std::os::unix::fs::MetadataExt;
    let listed = std::fs::symlink_metadata(dir)?;
    let held = File::open(dir)?;
    // The folder just listed, not a link put in its place meanwhile.
    let meta = held.metadata()?;
    if !listed.is_dir()
        || !meta.is_dir()
        || (meta.dev(), meta.ino()) != (listed.dev(), listed.ino())
    {
        return Err(io::Error::other("not a real folder"));
    }
    match held.try_lock() {
        Ok(()) => Ok(Some(held)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(e)) => Err(e),
    }
}

/// On Windows the backup holds its folder without sharing delete, so an
/// open asking for delete access fails with a sharing violation while it
/// does. The claim doesn't share delete either, so nothing else can
/// rename, replace or delete the folder while it's held.
#[cfg(windows)]
fn claim(dir: &Path) -> io::Result<Option<File>> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    const DELETE: u32 = 0x0001_0000;
    const FILE_READ_ATTRIBUTES: u32 = 0x80;
    const SHARE_READ_WRITE: u32 = 0x1 | 0x2;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const ERROR_SHARING_VIOLATION: i32 = 32;
    const REPARSE_POINT: u32 = 0x400;
    let opened = std::fs::OpenOptions::new()
        .access_mode(DELETE | FILE_READ_ATTRIBUTES)
        .share_mode(SHARE_READ_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(dir);
    let held = match opened {
        Ok(f) => f,
        Err(e) if e.raw_os_error() == Some(ERROR_SHARING_VIOLATION) => return Ok(None),
        Err(e) => return Err(e),
    };
    let meta = held.metadata()?;
    if !meta.is_dir() || meta.file_attributes() & REPARSE_POINT != 0 {
        return Err(io::Error::other("not a real folder"));
    }
    Ok(Some(held))
}

#[cfg(not(any(unix, windows)))]
fn claim(_dir: &Path) -> io::Result<Option<File>> {
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stamp_reads_as_its_utc_time() {
        assert_eq!(stamp_secs("19700101-000000"), Some(0));
        assert_eq!(stamp_secs("20261115-121546"), Some(1_794_744_946));
        assert_eq!(stamp_secs("20240229-235959"), Some(1_709_251_199));
        for bad in [
            "20230229-000000",
            "20261315-000000",
            "20261100-000000",
            "20261115-240000",
            "20261115-126000",
            "20261115_121546",
            "2026111-1215467",
            "20261115-12154",
            "+0261115-121546",
        ] {
            assert_eq!(stamp_secs(bad), None, "{bad}");
        }
    }

    #[test]
    fn only_backup_folder_names_count() {
        assert!(parse_name("lodestar-backup-20261115-121546").is_some());
        assert!(parse_name("lodestar-backup-20261115-121546.partial").is_none());
        assert!(parse_name("lodestar-backup-20261115-121546-copy").is_none());
        assert!(parse_name("other-20261115-121546").is_none());
        assert!(is_partial("lodestar-backup-20261115-121546.partial"));
        assert!(!is_partial("lodestar-backup-20261115-121546"));
        assert!(!is_partial("lodestar-backup-x.partial"));
    }
}
