//! The one way a store file is opened: the store itself, a reader beside
//! it, a snapshot or staged copy, and the host CLI's offline connections.
//! Every connection it returns has the store's own settings, and holds a
//! schema this build defines ([`crate::schema_check`]).
//!
//! - **Defensive mode** (`SQLITE_DBCONFIG_DEFENSIVE`): SQL can't corrupt
//!   the file through its schema or internals.
//! - **Untrusted schema** (`trusted_schema = OFF`, and the matching
//!   `SQLITE_DBCONFIG_TRUSTED_SCHEMA`): triggers, views and schema
//!   expressions may only call functions SQLite marks harmless.
//! - **No double-quoted strings** (`SQLITE_DBCONFIG_DQS_DDL` and
//!   `SQLITE_DBCONFIG_DQS_DML` off): outside SQLite's own schema load, a
//!   double-quoted word is a name, as standard SQL has it.
//! - **Secure delete** (`secure_delete = ON`): a deleted row is zeroed,
//!   not left in free pages or a rollback journal, so a copy of the data
//!   folder (which also holds the seal key) doesn't yield it (owner,
//!   2026-10-22). Set on every connection, read-only ones included.
//! - **The pair-record functions** (`pair_k`, `pair_open`,
//!   [`crate::pair_key`]): registered under the process's key, which the
//!   hold tables' triggers and the pair queries call. A connection is then
//!   held to the key that wrote the store's pair records
//!   ([`crate::pair_key::verify`]).

use std::path::Path;
use std::time::Duration;

use rusqlite::config::DbConfig;
use rusqlite::{Connection, OpenFlags};

use crate::{Result, schema_check};

/// How [`open_file`] opens a store file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// Reads only.
    ReadOnly,
    /// Reads and writes. A file in a known older shape is brought to this
    /// build's first ([`schema_check`]).
    ReadWrite,
}

/// Opens an existing store file, never creating one: a missing file is an
/// error. The connection has the store's settings (see the module docs),
/// and before anything else reads or writes the file:
///
/// - for a schema version this build has, the file's schema has been
///   checked against this build's for that version
///   ([`crate::Error::SchemaMismatch`] otherwise), a known older shape
///   brought to it first when `access` writes;
/// - for a newer version (written by a later build, which the offline
///   commands and a rollback still read and copy), nothing can be checked,
///   so the connection runs no trigger or view at all: nothing the file
///   defines runs. Opening it as a store ([`crate::Store::open`]) is
///   refused all the same.
///
/// `busy` is the connection's busy timeout, set before anything is read;
/// locking and journal modes are the caller's.
pub fn open_file(path: &Path, access: Access, busy: Duration) -> Result<Connection> {
    open_file_with(path, access, busy, None)
}

/// [`open_file`] with the pair key given (`key`), rather than the one
/// installed for the file's folder: for a backup purged with its own
/// folder's key.
pub(crate) fn open_file_with(
    path: &Path,
    access: Access,
    busy: Duration,
    key: Option<&crate::pair_key::PairKey>,
) -> Result<Connection> {
    let flags = OpenFlags::SQLITE_OPEN_NO_MUTEX
        | match access {
            Access::ReadOnly => OpenFlags::SQLITE_OPEN_READ_ONLY,
            Access::ReadWrite => OpenFlags::SQLITE_OPEN_READ_WRITE,
        };
    let conn = Connection::open_with_flags(path, flags)?;
    conn.busy_timeout(busy)?;
    harden(&conn)?;
    // The given key's functions, for everything that runs from here.
    if let Some(key) = key {
        crate::pair_key::register(&conn, Some(key.clone()))?;
    }
    if schema_check::recorded_version(&conn)? > crate::schema::latest_schema_version() {
        let conn = inert(conn)?;
        crate::pair_key::verify(
            &conn,
            Access::ReadOnly,
            crate::pair_key::resolve(key, Some(path)).as_ref(),
        )?;
        return Ok(conn);
    }
    let conn = match key {
        None => checked(conn, access)?,
        // Hardened above; `checked` would put the folder's key back.
        Some(_) => {
            let mut conn = conn;
            schema_check::verify(&mut conn, access == Access::ReadWrite)?;
            conn
        }
    };
    crate::pair_key::verify(
        &conn,
        access,
        crate::pair_key::resolve(key, Some(path)).as_ref(),
    )?;
    Ok(conn)
}

/// Opens an existing store file to replace it, whatever its schema: the
/// store's settings, and no trigger or view runs, so nothing the file
/// defines runs. For a rollback's restore, which must still replace a
/// store [`open_file`] refuses for its schema; everything else opens with
/// [`open_file`].
pub fn open_to_replace(path: &Path, busy: Duration) -> Result<Connection> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(busy)?;
    harden(&conn)?;
    let conn = inert(conn)?;
    held_to_key(&conn, path)?;
    Ok(conn)
}

/// The key check a read-only connection gets ([`crate::pair_key::verify`]):
/// a store whose records another key wrote leaves `conn`'s pair functions
/// refusing every call, so no query reads its pairs as empty. For the
/// opens that take no schema check or write to the store as it is.
fn held_to_key(conn: &Connection, path: &Path) -> Result<()> {
    crate::pair_key::verify(
        conn,
        Access::ReadOnly,
        crate::pair_key::resolve(None, Some(path)).as_ref(),
    )
}

/// Turns off every trigger and view on `conn`.
fn inert(conn: Connection) -> Result<Connection> {
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_TRIGGER, false)?;
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_VIEW, false)?;
    Ok(conn)
}

/// A second, read-only connection to a store file whose own connection
/// [`checked`] it moments ago and still holds the write lock (the
/// pre-migration snapshot's reader): the store's settings, and no second
/// check.
pub(crate) fn open_beside(path: &Path, busy: Duration) -> Result<Connection> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(busy)?;
    harden(&conn)?;
    held_to_key(&conn, path)?;
    Ok(conn)
}

/// [`harden`]s `conn`, then checks its schema against this build's for the
/// version it records, refusing a newer one ([`schema_check::verify`]).
pub(crate) fn checked(mut conn: Connection, access: Access) -> Result<Connection> {
    harden(&conn)?;
    schema_check::verify(&mut conn, access == Access::ReadWrite)?;
    Ok(conn)
}

/// The store's connection settings (see the module docs), before anything
/// reads the file. Every function here applies them; outside this crate,
/// only a connection that can't come from [`open_file`] (the fixture
/// marker, opened immutable through a URI) applies them itself.
pub fn harden(conn: &Connection) -> Result<()> {
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)?;
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA, false)?;
    conn.pragma_update(None, "trusted_schema", false)?;
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_DQS_DDL, false)?;
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_DQS_DML, false)?;
    conn.pragma_update(None, "secure_delete", true)?;
    let db = crate::pair_key::db_path(conn);
    crate::pair_key::register(conn, crate::pair_key::resolve(None, db.as_deref()))?;
    Ok(())
}

/// Whether `conn` has the store's settings: what every connection this
/// module returns has.
pub fn is_hardened(conn: &Connection) -> Result<bool> {
    let defensive = conn.db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE)?;
    let trusted = conn.db_config(DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA)?;
    let pragma_trusted: bool = conn.pragma_query_value(None, "trusted_schema", |r| r.get(0))?;
    let dqs = conn.db_config(DbConfig::SQLITE_DBCONFIG_DQS_DDL)?
        || conn.db_config(DbConfig::SQLITE_DBCONFIG_DQS_DML)?;
    // 1 is on; 2 is "fast", which zeroes too but may leave a journal copy.
    let secure: i64 = conn.pragma_query_value(None, "secure_delete", |r| r.get(0))?;
    Ok(defensive && !trusted && !pragma_trusted && !dqs && secure == 1)
}

/// Opens an existing store file read-only and **immutable** (SQLite's
/// `mode=ro&immutable=1`): nothing is ever written to it or beside it (no
/// `-wal`, `-shm` or `-journal`), and no lock is taken, so the file stays
/// exactly as it was for whatever hashes or renames it next.
///
/// Immutable means SQLite assumes nothing changes the file while it's
/// open: a change meanwhile can be misread, unnoticed. So it's only for
/// display-only reads of a file nothing writes at that time, never for the
/// live store: Roll back's count of the torrents it would lose, from a
/// pre-migration snapshot (`update::windows::check`). The checks are
/// [`open_file`]'s for reading; `busy` as there.
pub fn open_immutable(path: &Path, busy: Duration) -> Result<Connection> {
    if !std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file()) {
        return Err(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CANTOPEN),
            Some(format!("{} isn't a file", path.display())),
        )
        .into());
    }
    // A URI's own characters, escaped; the rest of the path as it is. A
    // path that isn't Unicode is refused, never opened as another one.
    let Some(text) = path.to_str() else {
        return Err(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CANTOPEN),
            Some("the path isn't Unicode".into()),
        )
        .into());
    };
    let escaped: String = text
        .chars()
        .map(|c| match c {
            '?' | '#' | '%' => format!("%{:02X}", c as u32),
            c => c.to_string(),
        })
        .collect();
    let conn = Connection::open_with_flags(
        format!("file:{escaped}?mode=ro&immutable=1"),
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(busy)?;
    harden(&conn)?;
    if schema_check::recorded_version(&conn)? > crate::schema::latest_schema_version() {
        let conn = inert(conn)?;
        held_to_key(&conn, path)?;
        return Ok(conn);
    }
    let conn = checked(conn, Access::ReadOnly)?;
    crate::pair_key::verify(
        &conn,
        Access::ReadOnly,
        crate::pair_key::resolve(None, Some(path)).as_ref(),
    )?;
    Ok(conn)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Error, Store, StoreConfig};

    fn store_file() -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.db");
        drop(Store::open(&path, StoreConfig::default()).unwrap());
        (dir, path)
    }

    /// An immutable open writes nothing to the file or beside it, even for
    /// a store in WAL mode, and reads it with the store's settings
    /// (X-win-upd-manual-rollback-2: Roll back counts against a snapshot
    /// the update helper hashes and renames later). A path with a URI's
    /// own characters in it opens as itself.
    #[test]
    fn an_immutable_open_writes_nothing_beside_the_file() {
        let dir = tempfile::tempdir().unwrap();
        // `?` isn't allowed in a Windows file name.
        let name = if cfg!(windows) {
            "snap #1 50%.db"
        } else {
            "snap #1 ?50%.db"
        };
        let path = dir.path().join(name);
        {
            let mut store = Store::open(&path, StoreConfig::default()).unwrap();
            store.set_setting_i64("probe", 7).unwrap();
        }
        let wal: String = Connection::open(&path)
            .unwrap()
            .query_row("PRAGMA journal_mode", [], |r| r.get(0))
            .unwrap();
        assert_eq!(wal, "wal", "the store is in WAL mode");
        let names = || -> Vec<String> {
            let mut v: Vec<String> = std::fs::read_dir(dir.path())
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            v.sort();
            v
        };
        let before = (std::fs::read(&path).unwrap(), names());
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        let conn = open_immutable(&path, Duration::ZERO).unwrap();
        assert!(is_hardened(&conn).unwrap());
        let probe: i64 = conn
            .query_row("SELECT value FROM settings WHERE key = 'probe'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(probe, 7);
        assert!(
            conn.execute("DELETE FROM settings", []).is_err(),
            "read-only"
        );
        assert_eq!(names(), before.1, "nothing beside it while it's open");
        drop(conn);
        assert_eq!((std::fs::read(&path).unwrap(), names()), before);
        assert_eq!(
            std::fs::metadata(&path).unwrap().modified().unwrap(),
            modified
        );
        assert!(open_immutable(&dir.path().join("missing.db"), Duration::ZERO).is_err());
        assert!(
            open_immutable(dir.path(), Duration::ZERO).is_err(),
            "a folder"
        );
    }

    #[test]
    fn every_connection_it_opens_has_the_store_settings() {
        let (_dir, path) = store_file();
        for access in [Access::ReadOnly, Access::ReadWrite] {
            let conn = open_file(&path, access, Duration::ZERO).unwrap();
            assert!(is_hardened(&conn).unwrap(), "{access:?}");
        }
    }

    #[test]
    fn a_missing_file_is_never_created() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("absent.db");
        for access in [Access::ReadOnly, Access::ReadWrite] {
            assert!(open_file(&path, access, Duration::ZERO).is_err());
            assert!(!path.exists());
        }
    }

    /// A file a later build wrote opens for reading and copying, but
    /// nothing it defines runs; the store itself still refuses it.
    #[test]
    fn a_newer_schema_runs_nothing_it_defines() {
        let (_dir, path) = store_file();
        let newer = crate::schema::latest_schema_version() + 1;
        Connection::open(&path)
            .unwrap()
            .execute_batch(&format!(
                "INSERT INTO schema_migrations (version, applied_at) VALUES ({newer}, 0);
                 CREATE VIEW later_view AS SELECT 1;"
            ))
            .unwrap();
        for access in [Access::ReadOnly, Access::ReadWrite] {
            let conn = open_file(&path, access, Duration::ZERO).unwrap();
            assert!(is_hardened(&conn).unwrap(), "{access:?}");
            assert!(
                !conn
                    .db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_TRIGGER)
                    .unwrap()
            );
            assert!(
                !conn
                    .db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_VIEW)
                    .unwrap()
            );
            assert!(
                conn.query_row("SELECT * FROM later_view", [], |r| r.get::<_, i64>(0))
                    .is_err(),
                "{access:?}"
            );
        }
        assert!(matches!(
            Store::open(&path, StoreConfig::default()),
            Err(Error::SchemaTooNew { .. })
        ));
    }

    #[test]
    fn a_file_with_an_object_the_build_does_not_define_is_refused() {
        let (_dir, path) = store_file();
        Connection::open(&path)
            .unwrap()
            .execute_batch("CREATE VIEW extra_view AS SELECT 1")
            .unwrap();
        for access in [Access::ReadOnly, Access::ReadWrite] {
            assert!(matches!(
                open_file(&path, access, Duration::ZERO),
                Err(Error::SchemaMismatch("view"))
            ));
        }
        // Opened to be replaced, it runs nothing it defines.
        let conn = open_to_replace(&path, Duration::ZERO).unwrap();
        assert!(is_hardened(&conn).unwrap());
        assert!(
            conn.query_row("SELECT * FROM extra_view", [], |r| r.get::<_, i64>(0))
                .is_err()
        );
    }

    /// Files outside this module that may open a database file on their
    /// own, and why.
    const OWN_OPENS: [(&str, &str); 4] = [
        ("store/src/open.rs", "this module"),
        (
            "store/src/lib.rs",
            "Store::open, whose connection init checks here",
        ),
        (
            "sources-importers/src/magnetico.rs",
            "another program's database",
        ),
        (
            "lodestar/src/fixture.rs",
            "the fixture marker, opened immutable; hardened",
        ),
    ];

    /// Every store file the workspace opens is opened here: no other
    /// non-test code opens a database file on its own.
    #[test]
    fn every_store_open_goes_through_this_module() {
        let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let mut found = Vec::new();
        let mut stack = vec![crates.clone()];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                let name = path.file_name().unwrap().to_string_lossy().into_owned();
                if path.is_dir() {
                    if !matches!(name.as_str(), "tests" | "benches" | "target" | "fuzz") {
                        stack.push(path);
                    }
                    continue;
                }
                let rel = path
                    .strip_prefix(&crates)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                if !rel.contains("/src/")
                    || !name.ends_with(".rs")
                    || name == "tests.rs"
                    || name.ends_with("_tests.rs")
                    || name == "fixtures.rs"
                    || OWN_OPENS.iter().any(|(own, _)| rel == *own)
                {
                    continue;
                }
                let text = std::fs::read_to_string(&path).unwrap();
                let lines: Vec<&str> = text.lines().collect();
                // An inline test module ends the scan: it opens fixtures
                // freely. A test module in its own file is skipped above.
                let end = lines
                    .windows(2)
                    .position(|w| {
                        let item = w[1].trim_start();
                        w[0] == "#[cfg(test)]"
                            && (item.starts_with("mod ") || item.starts_with("pub(crate) mod "))
                            && item.trim_end().ends_with('{')
                    })
                    .unwrap_or(lines.len());
                for (i, line) in lines[..end].iter().enumerate() {
                    let opens = ["Connection::open(", "Connection::open_with_flags"]
                        .iter()
                        .any(|call| line.contains(call));
                    if opens && !line.trim_start().starts_with("//") {
                        found.push(format!("{rel}:{}", i + 1));
                    }
                }
            }
        }
        assert!(
            found.is_empty(),
            "open these through lodestar_store::open: {found:?}"
        );
    }
}
