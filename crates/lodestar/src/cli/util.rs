//! Helpers the maintenance commands share: outcomes, the update-rollback
//! guard, durable file operations, sizes and times.

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use lodestar_store::rusqlite::{self, Connection, OptionalExtension};

/// Prints a line to stderr, if anyone still reads it: `eprintln!` panics when
/// the reader has gone, and the command would end with that instead of with
/// what it was doing.
pub(crate) fn say(line: fmt::Arguments<'_>) {
    use io::Write;
    let _ = writeln!(io::stderr(), "{line}");
}

/// Why a command didn't do its job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// It refused for safety (the store is in use, an update rollback is
    /// in progress, no confirmation, …). Nothing was changed.
    Refused(String),
    /// Something went wrong.
    Failed(String),
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Failure::Refused(m) => write!(f, "refused: {m}"),
            Failure::Failed(m) => f.write_str(m),
        }
    }
}

pub type Outcome<T = ()> = Result<T, Failure>;

/// `Failed` with the context `what` in front of the error.
pub fn failed<E: fmt::Display>(what: impl fmt::Display) -> impl FnOnce(E) -> Failure {
    move |e| Failure::Failed(format!("{what}: {e}"))
}

/// B-update's journal (architecture §12.2): while it exists no process
/// may open the store, because the supervisor is restoring it.
pub fn rollback_journal(data_dir: &Path) -> PathBuf {
    data_dir.join("bin").join("rollback.json")
}

/// Refuses while an update rollback is in progress, for the commands
/// that open the store: [`refuse_during_helper_rollback`]'s marker, and
/// the Windows portable build's journal while it's rolling back (its
/// store is about to be replaced). A portable journal that can't be read
/// refuses too (fail closed); a missing one doesn't. The portable check
/// is Windows-only: on Unix `<data>/bin` isn't touched here at all (its
/// owner check would refuse or chmod a folder another user owns).
pub fn refuse_during_update_rollback(data_dir: &Path) -> Outcome {
    refuse_during_helper_rollback(data_dir)?;
    #[cfg(windows)]
    refuse_during_portable_rollback(data_dir)?;
    Ok(())
}

/// The portable build's half of [`refuse_during_update_rollback`].
#[cfg_attr(not(windows), allow(dead_code))]
fn refuse_during_portable_rollback(data_dir: &Path) -> Outcome {
    let journal = data_dir
        .join("bin")
        .join(crate::update::windows::portable::JOURNAL);
    match crate::update::windows::portable::rollback_under_way(data_dir) {
        Ok(false) => Ok(()),
        Ok(true) => Err(Failure::Refused(format!(
            "an update rollback is in progress ({}). Nothing may open the store \
             until it finishes. Start Lodestar once to let it finish.",
            journal.display()
        ))),
        Err(e) => Err(Failure::Refused(format!(
            "can't tell whether an update rollback is in progress ({}): {e}. \
             Nothing may open the store until that's clear. Start Lodestar once \
             so it can finish or clear the update; if this stays, the file is \
             damaged: with Lodestar stopped, check that lodestar.exe is in its \
             folder and delete the file.",
            journal.display()
        ))),
    }
}

/// Refuses while the update helper's or the supervisor's rollback is in
/// progress: while the marker exists, or when it can't be told whether it
/// does (any error but "not found", so an unreadable folder fails
/// closed). `symlink_metadata`, so a link counts as a marker whatever it
/// points at. `serve` checks only this one: it finishes the portable
/// build's rollback itself, before it opens the store.
pub fn refuse_during_helper_rollback(data_dir: &Path) -> Outcome {
    let journal = rollback_journal(data_dir);
    match std::fs::symlink_metadata(&journal) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(Failure::Refused(format!(
            "can't tell whether an update rollback is in progress ({}): {e}. \
             Nothing may open the store until that's clear.",
            journal.display()
        ))),
        Ok(_) => Err(Failure::Refused(format!(
            "an update rollback is in progress ({}). Nothing may open the store \
             until it finishes. On Windows the update helper finishes it (an \
             administrator can start the \"Lodestar update helper\" task); \
             starting Lodestar meanwhile refuses. Elsewhere, start Lodestar to \
             let it finish.",
            journal.display()
        ))),
    }
}

/// No store at `db`, in plain words: the folder looked in, and how to
/// point a command at another one.
pub fn no_store(db: &Path) -> String {
    let folder = db.parent().unwrap_or(db);
    format!(
        "no store at {}. Lodestar looked in the data folder {}. To use another folder, set \
         LODESTAR_DATA_DIR to the folder that holds lodestar.db, or pass --config with a \
         config.toml whose data_dir names it.",
        db.display(),
        folder.display()
    )
}

/// A read-only connection that never creates the file, with the store's
/// settings and schema check ([`lodestar_store::open::open_file`]).
pub fn open_read_only(db: &Path) -> Outcome<Connection> {
    use lodestar_store::open::{Access, open_file};
    if !db.is_file() {
        return Err(Failure::Failed(no_store(db)));
    }
    open_file(db, Access::ReadOnly, std::time::Duration::from_secs(30))
        .map_err(|e| Failure::Failed(format!("opening {}: {e}", db.display())))
}

/// The highest applied migration (0 for an empty or foreign database).
pub fn schema_version(conn: &Connection) -> rusqlite::Result<i64> {
    let has_table: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'schema_migrations')",
        [],
        |r| r.get(0),
    )?;
    if !has_table {
        return Ok(0);
    }
    Ok(conn
        .query_row("SELECT max(version) FROM schema_migrations", [], |r| {
            r.get::<_, Option<i64>>(0)
        })
        .optional()?
        .flatten()
        .unwrap_or(0))
}

/// Torrents stored (a full count; fine for a command, not a hot path).
pub fn torrent_count(conn: &Connection) -> rusqlite::Result<Option<u64>> {
    let has_table: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'torrents')",
        [],
        |r| r.get(0),
    )?;
    if !has_table {
        return Ok(None);
    }
    conn.query_row("SELECT count(*) FROM torrents", [], |r| r.get::<_, i64>(0))
        .map(|n| Some(n.max(0) as u64))
}

/// SQLite's `quick_check`: `Ok` when the file is a sound database.
pub fn quick_check(conn: &Connection) -> Result<(), String> {
    let first: String = conn
        .query_row("PRAGMA quick_check(1)", [], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    if first == "ok" { Ok(()) } else { Err(first) }
}

/// `VACUUM INTO` a new file, then fsyncs it: a consistent, compact copy
/// of `conn`'s database, taken inside one read transaction. The file is
/// created first, new, empty and owner-only ([`create_new_private`]), and
/// SQLite writes the copy into it.
pub fn vacuum_into(conn: &Connection, to: &Path) -> Outcome {
    if fs::symlink_metadata(to).is_ok() {
        return Err(Failure::Failed(format!("{} exists already", to.display())));
    }
    let target = to
        .to_str()
        .ok_or_else(|| Failure::Failed(format!("{} isn't valid UTF-8", to.display())))?;
    create_new_private(to).map_err(|e| match e.kind() {
        io::ErrorKind::AlreadyExists => Failure::Failed(format!("{} exists already", to.display())),
        _ => Failure::Failed(format!("creating {}: {e}", to.display())),
    })?;
    let written = conn
        .execute("VACUUM INTO ?1", [target])
        .map_err(failed(format!("writing {}", to.display())))
        .and_then(|_| sync_file(to).map_err(failed(format!("syncing {}", to.display()))));
    if written.is_err() {
        // It didn't exist before: a partial copy is ours to remove.
        let _ = fs::remove_file(to);
    }
    written
}

/// Flushes a file to disk. Windows' `FlushFileBuffers` needs write access,
/// so it's opened for writing (never truncated).
pub fn sync_file(path: &Path) -> io::Result<()> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)?
        .sync_all()
}

/// Says which account a permission error happened as: the commands run
/// as PUID/PGID once root is dropped, so a folder root can write may not
/// be writable.
pub fn explain_denied(e: &io::Error) -> String {
    if e.kind() != io::ErrorKind::PermissionDenied {
        return e.to_string();
    }
    #[cfg(unix)]
    {
        let (uid, gid) = (
            rustix::process::geteuid().as_raw(),
            rustix::process::getegid().as_raw(),
        );
        format!(
            "{e}. Lodestar runs as {uid}:{gid} (PUID/PGID), so the folder must be writable by \
             that account"
        )
    }
    #[cfg(not(unix))]
    {
        format!("{e}. The folder must be writable by the account Lodestar runs as")
    }
}

/// Makes a rename or a new file in `dir` durable. Windows can't open a
/// directory for this; NTFS journals the rename itself.
pub fn sync_dir(dir: &Path) {
    #[cfg(unix)]
    if let Ok(f) = File::open(dir) {
        let _ = f.sync_all();
    }
    #[cfg(not(unix))]
    let _ = dir;
}

/// Creates `path` exclusively (never overwriting), readable by the owner
/// only on Unix since backups hold secrets. On Windows it takes its
/// folder's ACL: call it only inside a private folder (the backup's, made
/// private before anything is written into it).
pub fn create_new_private(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

/// Copies `from` to a new file `to` (never overwriting) and fsyncs it,
/// created as [`create_new_private`] creates it: on Windows, only inside a
/// private folder.
pub fn copy_new_private(from: &Path, to: &Path) -> io::Result<u64> {
    let mut src = File::open(from)?;
    let mut dst = create_new_private(to)?;
    let n = io::copy(&mut src, &mut dst)?;
    dst.sync_all()?;
    Ok(n)
}

/// Removes a file if it exists.
pub fn remove_if_present(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Removes the full copies of the store that a command or a migration cut
/// short left beside it: `<db>.vacuum.tmp` and
/// `<stem>.pre-v<N>[.<k>].db.tmp`, each with its `-wal`, `-shm` and
/// `-journal`. Only regular files of exactly those names go; a link or
/// anything else is left. Run only while this process holds the store
/// open, so no `lodestar vacuum`, `lodestar rollback` or migration is
/// writing one (each takes the store for itself). Returns the files that
/// couldn't be removed.
pub fn remove_stale_copies(db: &Path) -> Vec<(PathBuf, io::Error)> {
    let dir = match db.parent() {
        Some(d) if !d.as_os_str().is_empty() => d,
        _ => Path::new("."),
    };
    let (Some(name), Some(stem)) = (
        db.file_name().and_then(|n| n.to_str()),
        db.file_stem().and_then(|s| s.to_str()),
    ) else {
        return Vec::new();
    };
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut left = Vec::new();
    for entry in entries.flatten() {
        let Some(file) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if !is_stale_copy(name, stem, &file) || !entry.file_type().is_ok_and(|t| t.is_file()) {
            continue;
        }
        match fs::remove_file(entry.path()) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => left.push((entry.path(), e)),
            _ => {}
        }
    }
    left
}

/// Whether `file` is one of the copies [`remove_stale_copies`] removes,
/// for the store named `name` (`stem` without its extension).
fn is_stale_copy(name: &str, stem: &str, file: &str) -> bool {
    let base = ["-wal", "-shm", "-journal"]
        .iter()
        .find_map(|side| file.strip_suffix(side))
        .unwrap_or(file);
    if base.strip_prefix(name) == Some(".vacuum.tmp") {
        return true;
    }
    let Some(version) = base
        .strip_prefix(stem)
        .and_then(|r| r.strip_prefix(".pre-v"))
        .and_then(|r| r.strip_suffix(".db.tmp"))
    else {
        return false;
    };
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    match version.split_once('.') {
        Some((n, k)) => digits(n) && digits(k),
        None => digits(version),
    }
}

/// `<db>-wal`, `<db>-shm` and `<db>-journal`.
pub fn side_files(db: &Path) -> [PathBuf; 3] {
    let with = |suffix: &str| {
        let mut name = db.as_os_str().to_os_string();
        name.push(suffix);
        PathBuf::from(name)
    };
    [with("-wal"), with("-shm"), with("-journal")]
}

/// The store's size on disk: the file plus its WAL.
pub fn store_bytes(db: &Path) -> u64 {
    let [wal, ..] = side_files(db);
    file_len(db) + file_len(&wal)
}

pub fn file_len(path: &Path) -> u64 {
    fs::metadata(path).map_or(0, |m| m.len())
}

/// Bytes under `dir`, not following symlinks.
pub fn dir_bytes(dir: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    entries
        .filter_map(Result::ok)
        .map(|e| match e.file_type() {
            Ok(t) if t.is_dir() => dir_bytes(&e.path()),
            Ok(t) if t.is_file() => e.metadata().map_or(0, |m| m.len()),
            _ => 0,
        })
        .sum()
}

/// IEC sizes with the digits of `docs/metrics.md`'s `formatBytes`
/// (`512 B`, `4.37 GiB`, `38.2 MiB`, `912 KiB`), with a plain space.
pub fn format_bytes(n: u64) -> String {
    const UNITS: [&str; 6] = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    let mut unit = 0;
    let mut value = n as f64;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        return format!("{n} B");
    }
    let digits = |v: f64| match v {
        v if v < 10.0 => 2,
        v if v < 100.0 => 1,
        _ => 0,
    };
    let mut d = digits(value);
    let mut text = format!("{value:.d$}");
    // Rounding up to 1024 steps up a unit ("1.00 MiB", never "1024 KiB").
    if text.parse::<f64>().is_ok_and(|v| v >= 1024.0) && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
        d = digits(value);
        text = format!("{value:.d$}");
    }
    format!("{text} {}", UNITS[unit])
}

/// Thousands separated by commas: `1,234,567`.
pub fn format_count(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

pub fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// When a file was last modified, as Unix seconds.
pub fn modified_secs(path: &Path) -> Option<i64> {
    let t = fs::metadata(path).ok()?.modified().ok()?;
    Some(t.duration_since(UNIX_EPOCH).ok()?.as_secs() as i64)
}

/// `(year, month, day, hour, minute, second)` in UTC.
fn civil(secs: i64) -> (i64, u32, u32, u32, u32, u32) {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // Howard Hinnant's days-to-civil.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (
        year,
        month,
        day,
        (rem / 3600) as u32,
        (rem % 3600 / 60) as u32,
        (rem % 60) as u32,
    )
}

/// `2026-10-22 18:04 UTC`, for people.
pub fn format_time(secs: i64) -> String {
    let (y, mo, d, h, mi, _) = civil(secs);
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{mi:02} UTC")
}

/// `20261022-180405`, for file names (sorts by time).
pub fn file_stamp(secs: i64) -> String {
    let (y, mo, d, h, mi, s) = civil(secs);
    format!("{y:04}{mo:02}{d:02}-{h:02}{mi:02}{s:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_copies_are_removed_and_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        let db = d.join("lodestar.db");
        let gone = [
            "lodestar.db.vacuum.tmp",
            "lodestar.db.vacuum.tmp-journal",
            "lodestar.db.vacuum.tmp-wal",
            "lodestar.pre-v12.db.tmp",
            "lodestar.pre-v12.2.db.tmp",
            "lodestar.pre-v7.db.tmp-shm",
        ];
        let kept = [
            "lodestar.db",
            "lodestar.db-wal",
            "lodestar.pre-v12.db",
            "lodestar.pre-v.db.tmp",
            "lodestar.pre-vx.db.tmp",
            "lodestar.pre-v12.db.tmp.old",
            "lodestar.rollback-20261112-101010.tmp",
            "other.db.vacuum.tmp",
            "other.pre-v12.db.tmp",
        ];
        for name in gone.iter().chain(&kept) {
            fs::write(d.join(name), b"x").unwrap();
        }
        // A folder of such a name is left.
        fs::create_dir(d.join("lodestar.pre-v13.db.tmp")).unwrap();
        assert!(remove_stale_copies(&db).is_empty());
        for name in gone {
            assert!(!d.join(name).exists(), "{name}");
        }
        for name in kept {
            assert!(d.join(name).exists(), "{name}");
        }
        assert!(d.join("lodestar.pre-v13.db.tmp").is_dir());
        #[cfg(unix)]
        {
            // A link of such a name is left, and so is what it names.
            let target = d.join("target");
            fs::write(&target, b"t").unwrap();
            let link = d.join("lodestar.db.vacuum.tmp");
            std::os::unix::fs::symlink(&target, &link).unwrap();
            assert!(remove_stale_copies(&db).is_empty());
            assert!(link.is_symlink());
            assert!(target.exists());
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_vacuum_copy_is_owner_only_from_its_creation() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let conn = Connection::open(dir.path().join("a.db")).unwrap();
        conn.execute_batch("CREATE TABLE t(x); INSERT INTO t VALUES (1);")
            .unwrap();
        let to = dir.path().join("copy.db");
        vacuum_into(&conn, &to).unwrap();
        let mode = fs::metadata(&to).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let copy = Connection::open(&to).unwrap();
        let n: i64 = copy.query_row("SELECT x FROM t", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1);
        // An existing name, a link included, is never written through.
        let elsewhere = dir.path().join("elsewhere");
        fs::write(&elsewhere, "").unwrap();
        let link = dir.path().join("link.db");
        std::os::unix::fs::symlink(&elsewhere, &link).unwrap();
        assert!(vacuum_into(&conn, &link).is_err());
        assert_eq!(fs::read(&elsewhere).unwrap(), b"");
    }

    /// The portable build's journal (PK-win-portable-upd) in `state`.
    fn portable_journal(dir: &Path, state: &str) -> std::path::PathBuf {
        let path = dir
            .join("bin")
            .join(crate::update::windows::portable::JOURNAL);
        let sha = "a".repeat(63) + "b";
        let j = serde_json::json!({
            "format": 1, "from": "0.5.4", "to": "0.5.5",
            "old_sha256": sha, "new_sha256": sha,
            "snapshots_before": [], "attempts": 1, "state": state,
        });
        std::fs::write(&path, j.to_string()).unwrap();
        path
    }

    /// On Unix the portable journal isn't looked at, and `<data>/bin` is
    /// never checked or chmodded: a folder another user owns (here, one
    /// that isn't 0700, which the owner check would change) doesn't block
    /// the CLI.
    #[cfg(unix)]
    #[test]
    fn on_unix_the_cli_never_touches_bin_for_the_portable_journal() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        portable_journal(dir.path(), "rolling_back");
        assert!(refuse_during_update_rollback(dir.path()).is_ok());
        let mode = std::fs::metadata(&bin).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o755);
    }

    /// The Windows check itself, on every OS (`serve` and the CLI use it
    /// only on Windows).
    #[test]
    fn a_portable_rollback_refuses_the_store_and_fails_closed() {
        let refuse_during_update_rollback = |d: &Path| {
            refuse_during_helper_rollback(d).and_then(|()| refuse_during_portable_rollback(d))
        };
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("bin")).unwrap();
        // Missing: allowed.
        assert!(refuse_during_update_rollback(dir.path()).is_ok());
        // Rolling back: refused.
        let path = portable_journal(dir.path(), "rolling_back");
        match refuse_during_update_rollback(dir.path()) {
            Err(Failure::Refused(m)) => assert!(m.contains("Start Lodestar once"), "{m}"),
            other => panic!("expected a refusal, got {other:?}"),
        }
        // `serve` finishes it itself, so its own check lets it through.
        assert!(refuse_during_helper_rollback(dir.path()).is_ok());
        // Any other state: allowed.
        for state in ["staged", "swapping", "swapped"] {
            portable_journal(dir.path(), state);
            assert!(refuse_during_update_rollback(dir.path()).is_ok(), "{state}");
        }
        // Corrupt or oversize: refused.
        std::fs::write(&path, b"{not json").unwrap();
        assert!(matches!(
            refuse_during_update_rollback(dir.path()),
            Err(Failure::Refused(_))
        ));
        let big = vec![b' '; crate::update::layout::MAX_STATE as usize + 1];
        std::fs::write(&path, big).unwrap();
        assert!(matches!(
            refuse_during_update_rollback(dir.path()),
            Err(Failure::Refused(_))
        ));
    }

    #[test]
    fn a_rollback_marker_refuses_and_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        // No marker (and no bin folder): allowed.
        assert!(refuse_during_update_rollback(dir.path()).is_ok());
        std::fs::create_dir(dir.path().join("bin")).unwrap();
        assert!(refuse_during_update_rollback(dir.path()).is_ok());
        // A marker: refused, and the message names the helper.
        let marker = rollback_journal(dir.path());
        std::fs::write(&marker, b"{}").unwrap();
        match refuse_during_update_rollback(dir.path()) {
            Err(Failure::Refused(m)) => assert!(m.contains("update helper"), "{m}"),
            other => panic!("expected a refusal, got {other:?}"),
        }
        std::fs::remove_file(&marker).unwrap();
        // A dangling link counts as a marker.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.path().join("nowhere"), &marker).unwrap();
            assert!(matches!(
                refuse_during_update_rollback(dir.path()),
                Err(Failure::Refused(_))
            ));
            std::fs::remove_file(&marker).unwrap();
        }
        // Can't tell (bin is a file, so the lookup fails with something
        // other than "not found"): refused.
        std::fs::remove_dir(dir.path().join("bin")).unwrap();
        std::fs::write(dir.path().join("bin"), b"").unwrap();
        #[cfg(unix)]
        assert!(matches!(
            refuse_during_update_rollback(dir.path()),
            Err(Failure::Refused(_))
        ));
    }

    #[test]
    fn formats_bytes_like_the_ui() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(1023), "1023 B");
        assert_eq!(format_bytes(1024), "1.00 KiB");
        assert_eq!(format_bytes(912 * 1024), "912 KiB");
        assert_eq!(format_bytes((38.2 * 1048576.0) as u64), "38.2 MiB");
        assert_eq!(format_bytes((4.37 * 1073741824.0) as u64), "4.37 GiB");
        // 1023.9 KiB rounds to 1024: step up.
        assert_eq!(format_bytes(1024 * 1024 - 100), "1.00 MiB");
    }

    #[test]
    fn formats_counts() {
        assert_eq!(format_count(0), "0");
        assert_eq!(format_count(999), "999");
        assert_eq!(format_count(1000), "1,000");
        assert_eq!(format_count(1234567), "1,234,567");
    }

    #[test]
    fn formats_times() {
        assert_eq!(format_time(0), "1970-01-01 00:00 UTC");
        // 2026-10-22 18:04:05 UTC
        assert_eq!(format_time(1_792_692_245), "2026-10-22 18:04 UTC");
        assert_eq!(file_stamp(1_792_692_245), "20261022-180405");
        assert_eq!(file_stamp(951_782_400), "20000229-000000");
    }

    #[test]
    fn refuses_only_while_the_journal_exists() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(refuse_during_update_rollback(dir.path()), Ok(()));
        std::fs::create_dir(dir.path().join("bin")).unwrap();
        std::fs::write(rollback_journal(dir.path()), "{}").unwrap();
        assert!(matches!(
            refuse_during_update_rollback(dir.path()),
            Err(Failure::Refused(m)) if m.contains("rollback.json")
        ));
    }

    #[test]
    fn new_files_never_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a"), dir.path().join("b"));
        std::fs::write(&a, "data").unwrap();
        assert_eq!(copy_new_private(&a, &b).unwrap(), 4);
        assert!(copy_new_private(&a, &b).is_err());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&b).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        remove_if_present(&b).unwrap();
        remove_if_present(&b).unwrap();
    }
}
