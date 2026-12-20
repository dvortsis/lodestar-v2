//! `lodestar reset-pair-records`: for a store whose pair records the data
//! folder's `seal.key` can't read (the key was lost or replaced), with the
//! server stopped. It drops the records and records the folder's current
//! key as theirs (`lodestar_store::pair_key::reset`), so the store opens,
//! and does the same for each snapshot beside the store that the key
//! can't read, so the hourly snapshot pass can open those too. After it,
//! a hold under one hash of a hybrid torrent reaches its other hash once
//! that torrent's info dict is fetched. Asks first unless `--yes`.
//!
//! It holds the store exclusively throughout, as the other offline
//! commands do (`super::lock`), and changes nothing when every file opens
//! with the folder's key.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use lodestar_store::open::{Access, open_file, open_to_replace};
use lodestar_store::pair_key::{self, PairKey};
use lodestar_store::rusqlite::{Connection, ErrorCode};
use lodestar_store::snapshots;

use super::lock::StoreLock;
use super::util::{Failure, Outcome, failed, refuse_during_update_rollback};
use crate::config::Config;

pub fn run(config: &Config, yes: bool) -> Outcome {
    if !yes && !confirmed()? {
        eprintln!("Nothing was changed.");
        return Ok(());
    }
    let done = reset(config)?;
    println!(
        "Reset the pair records of {}: {} dropped from the store, and {} snapshot(s) reset. \
         They open with this data folder's seal.key.",
        config.db_path().display(),
        done.store / 2,
        done.snapshots.len()
    );
    Ok(())
}

/// Asks on the terminal; refuses with no terminal to ask on.
fn confirmed() -> Outcome<bool> {
    use std::io::IsTerminal;
    eprintln!(
        "This drops the store's hybrid-torrent pair records, which this data folder's \
         seal.key can't read, and those of its snapshots. A hold under one hash of a hybrid \
         torrent covers its other hash only once that torrent is fetched. Use it only after \
         seal.key was lost or replaced. Back up first with `lodestar backup`."
    );
    let stdin = std::io::stdin();
    if !stdin.is_terminal() {
        return Err(Failure::Refused(
            "no terminal to confirm on; add --yes to reset without asking".into(),
        ));
    }
    eprint!("Type yes to reset: ");
    let _ = std::io::Write::flush(&mut std::io::stderr());
    let mut line = String::new();
    Ok(stdin.read_line(&mut line).is_ok() && line.trim().eq_ignore_ascii_case("yes"))
}

/// What a reset changed.
#[derive(Debug, Default)]
pub struct Reset {
    /// Records dropped from the store (two a pair); 0 when it opened with
    /// the folder's key.
    pub store: usize,
    /// The snapshots reset.
    pub snapshots: Vec<PathBuf>,
}

/// Resets the store and each snapshot the folder's key can't read.
/// Refused when nothing needs it.
pub fn reset(config: &Config) -> Outcome<Reset> {
    refuse_during_update_rollback(&config.data_dir)?;
    let db = config.db_path();
    if !db.is_file() {
        return Err(Failure::Failed(super::util::no_store(&db)));
    }
    let seal =
        crate::config::seal_key(&config.data_dir.join("seal.key")).map_err(Failure::Failed)?;
    let key = PairKey::from_seal_key(&seal);
    // The store's connections must take that key: a reset under any other
    // would leave a store that's refused.
    if pair_key::install(&config.data_dir, key.clone()).is_err()
        || !pair_key::key_installed_for(&db)
    {
        return Err(Failure::Failed(format!(
            "the data folder's seal.key isn't the key this process uses for {}; nothing was \
             changed",
            db.display()
        )));
    }
    // The store, held exclusively from here: opened as usual when the key
    // reads it, else with the replacing open a rollback uses (only for the key
    // check's refusals; any other, its schema or the file, stands).
    let (lock, refused) = match open_file(&db, Access::ReadWrite, Duration::ZERO) {
        Ok(conn) => {
            drop(conn);
            (Lock::Store(StoreLock::acquire(&db)?), false)
        }
        Err(e) if pair_key::is_key_refusal(&e) => {
            let conn = open_to_replace(&db, Duration::ZERO)
                .map_err(|e| Failure::Failed(format!("opening {}: {e}", db.display())))?;
            (Lock::Replacing(exclusive(conn, &db)?), true)
        }
        Err(e) if e.is_busy() => return Err(in_use(&db)),
        Err(e) => return Err(Failure::Failed(format!("opening {}: {e}", db.display()))),
    };
    let mut done = Reset::default();
    let listed = snapshots::list(&db).map_err(failed(format!(
        "listing the snapshots beside {}",
        db.display()
    )))?;
    for snap in listed {
        if reset_snapshot(&snap.path, &key)? {
            done.snapshots.push(snap.path);
        }
    }
    if !refused && done.snapshots.is_empty() {
        lock.release(&db)?;
        return Err(Failure::Refused(format!(
            "the store {} and its snapshots open with this data folder's seal.key; \
             nothing was changed",
            db.display()
        )));
    }
    if refused {
        done.store = pair_key::reset(lock.conn(), &key).map_err(|e| {
            Failure::Failed(format!(
                "resetting the pair records of {}: {e}",
                db.display()
            ))
        })?;
    }
    lock.release(&db)?;
    Ok(done)
}

/// The store, held: through [`StoreLock`] when it opens as usual, else
/// the connection [`exclusive`] locked.
enum Lock {
    Store(StoreLock),
    Replacing(Connection),
}

impl Lock {
    fn conn(&self) -> &Connection {
        match self {
            Lock::Store(l) => l.conn(),
            Lock::Replacing(c) => c,
        }
    }

    /// Back to WAL mode, and unlocked.
    fn release(self, db: &Path) -> Outcome {
        match self {
            Lock::Store(l) => l.release(),
            Lock::Replacing(conn) => {
                conn.pragma_update(None, "journal_mode", "WAL")
                    .map_err(failed(format!("restoring WAL mode on {}", db.display())))?;
                conn.close()
                    .map_err(|(_, e)| Failure::Failed(format!("closing {}: {e}", db.display())))
            }
        }
    }
}

/// Takes `conn`'s store exclusively, as [`StoreLock`] does: refused while
/// any other process has it open.
fn exclusive(conn: Connection, db: &Path) -> Outcome<Connection> {
    let take = || -> lodestar_store::rusqlite::Result<String> {
        conn.pragma_update(None, "locking_mode", "EXCLUSIVE")?;
        let mode: String =
            conn.pragma_update_and_check(None, "journal_mode", "DELETE", |r| r.get(0))?;
        conn.execute_batch("BEGIN EXCLUSIVE; COMMIT;")?;
        Ok(mode)
    };
    match take() {
        Ok(mode) if mode.eq_ignore_ascii_case("delete") => Ok(conn),
        Ok(_) => Err(in_use(db)),
        Err(e)
            if matches!(
                e.sqlite_error_code(),
                Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
            ) =>
        {
            Err(in_use(db))
        }
        Err(e) => Err(Failure::Failed(format!("locking {}: {e}", db.display()))),
    }
}

/// Resets one snapshot if the key check refuses it; whether it did. A
/// snapshot refused for anything else is left to the hourly pass, which
/// reports it. Its modification time, which its expiry goes by, is put
/// back.
fn reset_snapshot(path: &Path, key: &PairKey) -> Outcome<bool> {
    match open_file(path, Access::ReadWrite, Duration::ZERO) {
        Err(e) if pair_key::is_key_refusal(&e) => {}
        Err(e) if e.is_busy() => return Err(in_use(path)),
        _ => return Ok(false),
    }
    let modified = std::fs::metadata(path).and_then(|m| m.modified()).ok();
    let result = open_to_replace(path, Duration::ZERO)
        .and_then(|conn| pair_key::reset(&conn, key).map(|_| conn))
        .map_err(|e| {
            Failure::Failed(format!(
                "resetting the pair records of {}: {e}",
                path.display()
            ))
        })
        .and_then(|conn| {
            conn.close()
                .map_err(|(_, e)| Failure::Failed(format!("closing {}: {e}", path.display())))
        });
    let kept = modified.map_or(Ok(()), |at| set_modified(path, at));
    result?;
    kept.map_err(failed(format!(
        "putting back the modification time of {}",
        path.display()
    )))?;
    Ok(true)
}

fn set_modified(path: &Path, at: SystemTime) -> std::io::Result<()> {
    std::fs::OpenOptions::new()
        .write(true)
        .open(path)?
        .set_modified(at)
}

fn in_use(db: &Path) -> Failure {
    Failure::Refused(format!(
        "the store {} is open in another process. Stop Lodestar (and any other lodestar \
         command) first.",
        db.display()
    ))
}

#[cfg(test)]
mod tests {
    use lodestar_store::{Store, StoreConfig};

    use super::*;

    /// A reset runs only under the key the store's connections take: with
    /// another installed for the folder, it changes nothing.
    #[test]
    fn a_reset_under_another_installed_key_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir(&data).unwrap();
        let mut config = Config::load(None, |_| None).unwrap();
        config.data_dir = data.clone();
        crate::config::seal_key(&data.join("seal.key")).unwrap();
        let other = PairKey::from_seal_key(&[0x98; 32]);
        drop(
            Store::open(
                config.db_path(),
                StoreConfig {
                    pair_key: Some(other.clone()),
                    ..StoreConfig::default()
                },
            )
            .unwrap(),
        );
        pair_key::install(&data, other).unwrap();
        let before = std::fs::read(config.db_path()).unwrap();
        assert!(matches!(reset(&config), Err(Failure::Failed(_))));
        assert_eq!(std::fs::read(config.db_path()).unwrap(), before);
    }

    /// A store whose pair records another key wrote is refused; the reset
    /// drops them under the folder's key, and the store opens.
    #[test]
    fn a_store_keyed_with_another_key_opens_after_the_reset() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir(&data).unwrap();
        let mut config = Config::load(None, |_| None).unwrap();
        config.data_dir = data.clone();
        let seal = crate::config::seal_key(&data.join("seal.key")).unwrap();
        let other = StoreConfig {
            pair_key: Some(PairKey::from_seal_key(&[0x99; 32])),
            ..StoreConfig::default()
        };
        {
            let s = Store::open(config.db_path(), other).unwrap();
            s.connection()
                .execute_batch(
                    "INSERT INTO swarm_pair_keys (k, sealed)
                         VALUES (pair_k(zeroblob(20)), pair_open(zeroblob(20), zeroblob(20)));
                     INSERT INTO settings (key, value) VALUES ('pairs.key_check', pair_check());",
                )
                .unwrap();
        }
        // A snapshot beside it, keyed the same, with its taken time.
        let snap = data.join("lodestar.before-rollback-20261201-000000.db");
        std::fs::copy(config.db_path(), &snap).unwrap();
        let taken = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        set_modified(&snap, taken).unwrap();
        let ours = StoreConfig {
            pair_key: Some(PairKey::from_seal_key(&seal)),
            ..StoreConfig::default()
        };
        assert!(Store::open(config.db_path(), ours.clone()).is_err());
        pair_key::install(&data, PairKey::from_seal_key(&seal)).unwrap();
        let done = reset(&config).unwrap();
        assert_eq!(done.store, 1);
        assert_eq!(done.snapshots, std::slice::from_ref(&snap));
        assert_eq!(std::fs::metadata(&snap).unwrap().modified().unwrap(), taken);
        // The store opens, and the hourly pass opens the snapshot.
        let mut store = Store::open(config.db_path(), ours).unwrap();
        let report = store.purge_snapshots(1_800_000_100, 0);
        assert!(report.stuck.is_empty(), "{:?}", report.stuck);
        assert!(report.unchecked.is_empty(), "{:?}", report.unchecked);
        assert!(open_file(&snap, Access::ReadWrite, Duration::ZERO).is_ok());
        drop(store);
        // Nothing left to reset: refused, nothing changed.
        assert!(matches!(reset(&config), Err(Failure::Refused(_))));
    }
}
