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
    let flags = OpenFlags::SQLITE_OPEN_NO_MUTEX
        | match access {
            Access::ReadOnly => OpenFlags::SQLITE_OPEN_READ_ONLY,
            Access::ReadWrite => OpenFlags::SQLITE_OPEN_READ_WRITE,
        };
    let conn = Connection::open_with_flags(path, flags)?;
    conn.busy_timeout(busy)?;
    harden(&conn)?;
    if schema_check::recorded_version(&conn)? > crate::schema::latest_schema_version() {
        return inert(conn);
    }
    checked(conn, access)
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
    inert(conn)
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
