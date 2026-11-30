//! Exclusive use of the store for the offline commands (`rollback`,
//! `vacuum`, `reindex`), taken through SQLite's own file locks so that it
//! sees every process with the store open, the server's read-only
//! connections included, on every platform.
//!
//! In WAL mode each open connection keeps a shared lock on the database
//! file. Leaving WAL needs an exclusive one, so `journal_mode = DELETE`
//! fails at once with "database is locked" while anyone else has the
//! store open. Set beforehand, `locking_mode = EXCLUSIVE` keeps that lock
//! until the connection closes: a server started meanwhile can't open the
//! store (its busy timeout runs out) rather than racing the command.
//! Leaving WAL also checkpoints it, so a WAL left by a crash is folded in,
//! not lost.

use std::path::{Path, PathBuf};
use std::time::Duration;

use lodestar_store::open::{Access, open_file, open_to_replace};
use lodestar_store::rusqlite::{Connection, ErrorCode};

use super::util::{Failure, Outcome, failed};

/// How long `lodestar_store` waits on a busy store: the longest a process
/// that opened the store while it was locked can still be waiting.
#[cfg_attr(not(unix), allow(dead_code))]
pub const STORE_BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// The store, held exclusively until dropped or [released](Self::release).
#[derive(Debug)]
pub struct StoreLock {
    /// `None` once closed.
    conn: Option<Connection>,
    db: PathBuf,
}

impl StoreLock {
    /// Locks the store at `db`, or refuses while any other process has it
    /// open.
    pub fn acquire(db: &Path) -> Outcome<StoreLock> {
        Self::acquire_with(db, false)
    }

    /// Locks the store at `db` to replace it, as [`acquire`](Self::acquire)
    /// does, but also when its schema isn't one this build defines: then
    /// it's opened so that nothing it defines runs
    /// ([`lodestar_store::open::open_to_replace`]), so a rollback can still
    /// restore a snapshot over it.
    pub fn acquire_to_replace(db: &Path) -> Outcome<StoreLock> {
        Self::acquire_with(db, true)
    }

    fn acquire_with(db: &Path, replacing: bool) -> Outcome<StoreLock> {
        if !db.is_file() {
            return Err(Failure::Failed(super::util::no_store(db)));
        }
        let refuse = || {
            Failure::Refused(format!(
                "the store {} is open in another process. Stop Lodestar (and any other \
                 lodestar command) first.",
                db.display()
            ))
        };
        // The store's own settings and schema check, with no wait: a store
        // another process is writing is refused below all the same.
        let opened = match open_file(db, Access::ReadWrite, Duration::ZERO) {
            Err(lodestar_store::Error::SchemaMismatch(_)) if replacing => {
                open_to_replace(db, Duration::ZERO)
            }
            opened => opened,
        };
        let conn = match opened {
            Ok(conn) => conn,
            Err(e) if e.is_busy() => return Err(refuse()),
            Err(e) => return Err(Failure::Failed(format!("opening {}: {e}", db.display()))),
        };
        let in_use = |e: &lodestar_store::rusqlite::Error| {
            matches!(
                e.sqlite_error_code(),
                Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
            )
        };
        let take = || -> lodestar_store::rusqlite::Result<String> {
            conn.pragma_update(None, "locking_mode", "EXCLUSIVE")?;
            let mode: String =
                conn.pragma_update_and_check(None, "journal_mode", "DELETE", |r| r.get(0))?;
            // A write takes the exclusive lock, which the locking mode keeps.
            conn.execute_batch("BEGIN EXCLUSIVE; COMMIT;")?;
            Ok(mode)
        };
        match take() {
            Ok(mode) if mode.eq_ignore_ascii_case("delete") => Ok(StoreLock {
                conn: Some(conn),
                db: db.to_path_buf(),
            }),
            Ok(_) => Err(refuse()),
            Err(e) if in_use(&e) => Err(refuse()),
            Err(e) => Err(Failure::Failed(format!("locking {}: {e}", db.display()))),
        }
    }

    pub fn conn(&self) -> &Connection {
        self.conn.as_ref().expect("open until consumed")
    }

    /// Puts the store back in WAL mode and unlocks it. Dropping the lock
    /// does the same, ignoring errors.
    pub fn release(mut self) -> Outcome {
        let conn = self.conn.take().expect("open until consumed");
        conn.pragma_update(None, "journal_mode", "WAL")
            .map_err(failed(format!(
                "restoring WAL mode on {}",
                self.db.display()
            )))?;
        conn.close()
            .map_err(|(_, e)| Failure::Failed(format!("closing {}: {e}", self.db.display())))
    }

    /// Replaces the store with `new_file` (a complete, checked database in
    /// the same directory) by a rename, so a crash leaves one or the other
    /// whole, and unlocks.
    ///
    /// The stale `-wal`, `-shm` and `-journal` are removed before the
    /// rename, while nobody else can open the store, so none is ever
    /// applied to the new file.
    /// On Unix the rename happens under the lock, which then stays held
    /// for longer than [`STORE_BUSY_TIMEOUT`]: a process that opened the
    /// old file meanwhile gives up instead of carrying on with the
    /// unlinked file. Windows can't rename over an open file, so the lock
    /// is closed first; a process that opens the store in that moment
    /// makes the rename fail, and the store is left as it was.
    ///
    /// The connection is closed as it is: switching it back to WAL after
    /// the rename would create a `-wal` beside the new file.
    pub fn replace_with(mut self, new_file: &Path) -> Outcome {
        let [wal, shm, journal] = super::util::side_files(&self.db);
        let remove = |side: &Path| {
            super::util::remove_if_present(side)
                .map_err(failed(format!("removing {}", side.display())))
        };
        remove(&wal)?;
        remove(&shm)?;
        let db = self.db.clone();
        let rename = || {
            std::fs::rename(new_file, &db).map_err(failed(format!(
                "replacing {} with {} (the store is unchanged)",
                db.display(),
                new_file.display()
            )))
        };
        // The lock connection holds `-journal` open (exclusive locking
        // mode keeps it), which Unix can unlink but Windows can't until
        // it's closed. Its header is zeroed after each commit, so it's
        // never hot; it goes anyway so the new file starts clean.
        #[cfg(unix)]
        {
            remove(&journal)?;
            rename()?;
            if let Some(dir) = db.parent() {
                super::util::sync_dir(dir);
            }
            std::thread::sleep(STORE_BUSY_TIMEOUT + Duration::from_secs(1));
            self.close_as_is();
        }
        #[cfg(not(unix))]
        {
            self.close_as_is();
            remove(&journal)?;
            rename()?;
        }
        Ok(())
    }

    fn close_as_is(&mut self) {
        if let Some(conn) = self.conn.take() {
            let _ = conn.close();
        }
    }
}

impl Drop for StoreLock {
    fn drop(&mut self) {
        if let Some(conn) = self.conn.take() {
            let _ = conn.pragma_update(None, "journal_mode", "WAL");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lodestar_store::{Store, StoreConfig};

    /// The lock's connection has the store's settings; a store whose
    /// schema this build doesn't define is locked only to be replaced, and
    /// then runs nothing it defines.
    #[test]
    fn the_lock_has_the_store_settings() {
        use lodestar_store::open::is_hardened;
        use lodestar_store::rusqlite::config::DbConfig;
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("lodestar.db");
        drop(Store::open(&db, StoreConfig::default()).unwrap());
        let lock = StoreLock::acquire(&db).unwrap();
        assert!(is_hardened(lock.conn()).unwrap());
        lock.release().unwrap();

        Connection::open(&db)
            .unwrap()
            .execute_batch("CREATE VIEW extra_view AS SELECT 1")
            .unwrap();
        assert!(matches!(StoreLock::acquire(&db), Err(Failure::Failed(_))));
        let lock = StoreLock::acquire_to_replace(&db).unwrap();
        assert!(is_hardened(lock.conn()).unwrap());
        assert!(
            !lock
                .conn()
                .db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_VIEW)
                .unwrap()
        );
        lock.release().unwrap();
    }

    #[test]
    fn excludes_open_stores_and_blocks_new_ones() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("lodestar.db");
        let store = Store::open(&db, StoreConfig::default()).unwrap();
        // A writer (and a reader) beside it: refused, and nothing changed.
        let reader = Store::open_reader(&db, StoreConfig::default()).unwrap();
        assert!(matches!(StoreLock::acquire(&db), Err(Failure::Refused(_))));
        drop(store);
        assert!(matches!(StoreLock::acquire(&db), Err(Failure::Refused(_))));
        drop(reader);

        let lock = StoreLock::acquire(&db).unwrap();
        let mode: String = lock
            .conn()
            .query_row("PRAGMA journal_mode", [], |r| r.get(0))
            .unwrap();
        assert_eq!(mode, "delete");
        // Held: nobody else gets in, not even a reader.
        let other = Connection::open(&db).unwrap();
        assert!(
            other
                .query_row("SELECT count(*) FROM torrents", [], |r| r.get::<_, i64>(0))
                .is_err()
        );
        assert!(matches!(StoreLock::acquire(&db), Err(Failure::Refused(_))));
        drop(other);
        lock.release().unwrap();

        // Released: the store opens normally, in WAL mode again.
        let store = Store::open(&db, StoreConfig::default()).unwrap();
        let mode: String = store
            .connection()
            .query_row("PRAGMA journal_mode", [], |r| r.get(0))
            .unwrap();
        assert_eq!(mode, "wal");
    }

    #[test]
    fn a_crash_left_wal_is_folded_in() {
        let dir = tempfile::tempdir().unwrap();
        let live = dir.path().join("live.db");
        let store = Store::open(&live, StoreConfig::default()).unwrap();
        store
            .connection()
            .execute(
                "INSERT INTO settings (key, value) VALUES ('cli.test', 7)",
                [],
            )
            .unwrap();
        // Copy the file and its WAL while it's open: a crash's leftovers.
        let crashed = dir.path().join("crashed.db");
        std::fs::copy(&live, &crashed).unwrap();
        let mut wal = crashed.as_os_str().to_os_string();
        wal.push("-wal");
        std::fs::copy(dir.path().join("live.db-wal"), &wal).unwrap();
        drop(store);

        let lock = StoreLock::acquire(&crashed).unwrap();
        let v: i64 = lock
            .conn()
            .query_row(
                "SELECT value FROM settings WHERE key = 'cli.test'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(v, 7);
        lock.release().unwrap();
    }

    #[test]
    fn a_missing_store_fails() {
        let dir = tempfile::tempdir().unwrap();
        assert!(matches!(
            StoreLock::acquire(&dir.path().join("nope.db")),
            Err(Failure::Failed(_))
        ));
        assert!(!dir.path().join("nope.db").exists());
    }
}
