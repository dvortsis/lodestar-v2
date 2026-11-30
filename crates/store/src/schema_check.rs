//! Every store file this build opens (the store, a reader beside it, a
//! snapshot, a staged copy) holds exactly the schema objects this build's
//! migrations define for its recorded version: the same tables, indexes,
//! triggers and views, by name, owning table and SQL. Anything else is
//! refused before the connection is used.
//!
//! The expected objects aren't a hand-kept list: for each version they're
//! built once per process by running this build's own migrations
//! ([`schema::MIGRATIONS`] through the same code that migrates a store) on
//! an empty in-memory database, and reading its `sqlite_schema` back.
//!
//! One known older shape is accepted besides: V12's pre-release journal
//! ([`schema::V12_REPAIR`] brings it to V12's final shape). Before that
//! repair, its table is matched by its columns and its trigger by name
//! and table; after it, the table is matched by its columns. [`verify`]
//! runs the repair, with triggers and views off, only once every other
//! object has matched, and the full check then runs on the result.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, OnceLock};

use rusqlite::config::DbConfig;
use rusqlite::{Connection, OptionalExtension};

use crate::schema;
use crate::{Error, Result};

/// One `sqlite_schema` row: what an object is and what defines it. `sql`
/// has its whitespace runs collapsed to one space; it's `None` for the
/// indexes SQLite makes for a table's own constraints.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Object {
    kind: String,
    table: String,
    sql: Option<String>,
}

/// The objects of a schema, by name.
type Objects = BTreeMap<String, Object>;

/// The journal table and trigger [`schema::V12_REPAIR`] reshapes.
const JOURNAL: &str = "snapshot_deletions";
const JOURNAL_TRIGGER: &str = "snapshot_torrent_deleted";

/// Tables SQLite itself may add to any database, which hold no code: the
/// `ANALYZE` statistics. Accepted only with exactly SQLite's own SQL.
const SQLITE_STATS: [(&str, &str); 2] = [
    ("sqlite_stat1", "CREATE TABLE sqlite_stat1(tbl,idx,stat)"),
    (
        "sqlite_stat4",
        "CREATE TABLE sqlite_stat4(tbl,idx,neq,nlt,ndlt,sample)",
    ),
];

/// The schema version a database records (0 when it records none).
pub(crate) fn recorded_version(conn: &Connection) -> Result<i64> {
    let has_table: bool = conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_schema
                        WHERE type = 'table' AND name = 'schema_migrations')",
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

/// Refuses a database whose schema objects aren't exactly this build's for
/// the version it records ([`Error::SchemaMismatch`]), or that records a
/// newer version than this build has ([`Error::SchemaTooNew`]). Reads only
/// `sqlite_schema`, the version table and table columns: nothing defined
/// by the file runs.
pub(crate) fn check(conn: &Connection) -> Result<()> {
    let version = version_within_build(conn)?;
    let expected = expected(version)?;
    let found = objects(conn)?;
    compare(conn, &expected, &found, Journal::Final)
}

/// Checks a database's schema as [`check`] does, accepting one known
/// older shape besides (today, V12's pre-release journal) once every other
/// object has matched. A writable connection brings that shape to this
/// build's first, with triggers and views off so nothing the file defines
/// runs meanwhile, and the full check then runs on the result. A read-only
/// one is left as it is: it fires no trigger, and every view has matched.
pub(crate) fn verify(conn: &mut Connection, writable: bool) -> Result<()> {
    let version = version_within_build(conn)?;
    if version < 12 || has_column(conn, JOURNAL, "at")? || !has_column(conn, JOURNAL, "hash")? {
        return check(conn);
    }
    let expected = expected(version)?;
    let found = objects(conn)?;
    compare(conn, &expected, &found, Journal::PreRelease)?;
    if !writable {
        return Ok(());
    }
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_TRIGGER, false)?;
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_VIEW, false)?;
    let repaired = schema::repair_v12(conn);
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_TRIGGER, true)?;
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_VIEW, true)?;
    repaired?;
    check(conn)
}

/// The recorded version, refused when it's newer than this build's.
fn version_within_build(conn: &Connection) -> Result<i64> {
    let version = recorded_version(conn)?;
    let latest = schema::latest_schema_version();
    if version > latest {
        return Err(Error::SchemaTooNew {
            found: version,
            supported: latest,
        });
    }
    Ok(version)
}

/// How [`compare`] treats V12's journal table and trigger.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Journal {
    /// As this build's migrations define them, or the table as
    /// [`schema::V12_REPAIR`] leaves it.
    Final,
    /// The pre-release shape, before its repair: the table by its one
    /// column and the trigger by name and table (the repair drops it, with
    /// triggers off).
    PreRelease,
}

fn compare(conn: &Connection, expected: &Objects, found: &Objects, journal: Journal) -> Result<()> {
    for (name, want) in expected {
        let Some(got) = found.get(name) else {
            return Err(Error::SchemaMismatch(kind_of(&want.kind)));
        };
        if got == want {
            continue;
        }
        let known = match (name.as_str(), journal) {
            (JOURNAL, Journal::Final) => got.kind == "table" && journal_is(conn, REPAIRED_COLUMNS)?,
            (JOURNAL, Journal::PreRelease) => {
                got.kind == "table" && journal_is(conn, PRE_RELEASE_COLUMNS)?
            }
            (JOURNAL_TRIGGER, Journal::PreRelease) => {
                got.kind == "trigger" && got.table == "torrents"
            }
            _ => false,
        };
        if !known {
            return Err(Error::SchemaMismatch(kind_of(&got.kind)));
        }
    }
    for (name, got) in found {
        if expected.contains_key(name) {
            continue;
        }
        let stats = SQLITE_STATS.iter().any(|(stat, sql)| {
            name == stat && got.kind == "table" && got.sql.as_deref() == Some(*sql)
        });
        if !stats {
            return Err(Error::SchemaMismatch(kind_of(&got.kind)));
        }
    }
    Ok(())
}

/// A column as `pragma_table_xinfo` describes it: name, declared type,
/// not null, default, primary-key position, hidden.
type Column = (String, String, bool, Option<String>, i64, i64);

/// A column as this build expects it, in [`Column`]'s order.
type ColumnSpec = (
    &'static str,
    &'static str,
    bool,
    Option<&'static str>,
    i64,
    i64,
);

/// The journal's columns after [`schema::V12_REPAIR`] (its `ALTER TABLE`
/// adds `at` with a default, so the table's SQL differs from V12's).
const REPAIRED_COLUMNS: &[ColumnSpec] = &[
    ("hash", "BLOB", true, None, 1, 0),
    ("at", "INTEGER", true, Some("0"), 0, 0),
];

/// The journal's columns before that repair.
const PRE_RELEASE_COLUMNS: &[ColumnSpec] = &[("hash", "BLOB", true, None, 1, 0)];

fn journal_columns(conn: &Connection) -> Result<Vec<Column>> {
    let mut stmt = conn.prepare(
        "SELECT name, type, \"notnull\", dflt_value, pk, hidden
         FROM pragma_table_xinfo(?1) ORDER BY cid",
    )?;
    let rows = stmt.query_map([JOURNAL], |r| {
        Ok((
            r.get(0)?,
            r.get(1)?,
            r.get(2)?,
            r.get(3)?,
            r.get(4)?,
            r.get(5)?,
        ))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Whether the journal's columns are exactly `want`.
fn journal_is(conn: &Connection, want: &[ColumnSpec]) -> Result<bool> {
    let got = journal_columns(conn)?;
    Ok(got.len() == want.len()
        && got.iter().zip(want).all(|(a, b)| {
            a.0 == b.0
                && a.1.eq_ignore_ascii_case(b.1)
                && a.2 == b.2
                && a.3.as_deref() == b.3
                && a.4 == b.4
                && a.5 == b.5
        }))
}

fn has_column(conn: &Connection, table: &str, column: &str) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT count(*) FROM pragma_table_xinfo(?1) WHERE name = ?2",
        [table, column],
        |r| r.get::<_, i64>(0),
    )? > 0)
}

/// The kind named in [`Error::SchemaMismatch`].
fn kind_of(kind: &str) -> &'static str {
    match kind {
        "table" => "table",
        "index" => "index",
        "trigger" => "trigger",
        "view" => "view",
        _ => "schema object",
    }
}

/// The main schema's objects.
fn objects(conn: &Connection) -> Result<Objects> {
    let mut stmt = conn.prepare("SELECT type, name, tbl_name, sql FROM main.sqlite_schema")?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(1)?,
            Object {
                kind: r.get(0)?,
                table: r.get(2)?,
                sql: r.get::<_, Option<String>>(3)?.map(|s| normalize(&s)),
            },
        ))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Collapses each run of whitespace to one space and trims the ends, and
/// drops the double quotes around a plain identifier outside a string
/// literal (SQLite quotes a name it writes back, as `ALTER TABLE … RENAME`
/// does): either way it names the same object.
fn normalize(sql: &str) -> String {
    let collapsed = sql.split_whitespace().collect::<Vec<_>>().join(" ");
    let plain = |name: &str| {
        let mut chars = name.chars();
        chars
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
    };
    let mut out = String::with_capacity(collapsed.len());
    let mut rest = collapsed.as_str();
    let mut in_literal = false;
    while let Some(at) = rest.find(['\'', '"']) {
        out.push_str(&rest[..at]);
        let quote = &rest[at..at + 1];
        rest = &rest[at + 1..];
        if quote == "'" {
            in_literal = !in_literal;
            out.push('\'');
            continue;
        }
        let name = rest.find('"').map(|end| &rest[..end]);
        match name {
            Some(name) if !in_literal && plain(name) => {
                out.push_str(name);
                rest = &rest[name.len() + 1..];
            }
            _ => out.push('"'),
        }
    }
    out.push_str(rest);
    out
}

/// This build's objects at `version`, built once per process.
fn expected(version: i64) -> Result<Arc<Objects>> {
    static BUILT: OnceLock<Mutex<HashMap<i64, Arc<Objects>>>> = OnceLock::new();
    let built = BUILT.get_or_init(Default::default);
    if let Some(objects) = built.lock().expect("schema cache").get(&version) {
        return Ok(objects.clone());
    }
    let objects = Arc::new(build(version)?);
    built
        .lock()
        .expect("schema cache")
        .insert(version, objects.clone());
    Ok(objects)
}

/// Runs this build's migrations up to `version` on an empty in-memory
/// database, through the same code that migrates a store, and reads its
/// objects back. Version 0 is a database with no objects.
fn build(version: i64) -> Result<Objects> {
    if version == 0 {
        return Ok(Objects::new());
    }
    let mut conn = Connection::open_in_memory()?;
    let upto: Vec<(i64, &str)> = schema::MIGRATIONS
        .iter()
        .copied()
        .filter(|(v, _)| *v <= version)
        .collect();
    schema::migrate_to(&mut conn, &upto)?;
    objects(&conn)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fresh() -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        schema::migrate(&mut conn, None).unwrap();
        conn
    }

    /// A quoted plain name is the same name; a quoted string, or a quote
    /// inside a literal, isn't touched.
    #[test]
    fn normalizing_keeps_only_what_names_an_object() {
        assert_eq!(
            normalize("CREATE  TABLE \"t_1\" (\n a)"),
            "CREATE TABLE t_1 ( a)"
        );
        assert_eq!(
            normalize("CREATE TABLE t (a DEFAULT '\"x\"', \"b c\")"),
            "CREATE TABLE t (a DEFAULT '\"x\"', \"b c\")"
        );
        assert_eq!(normalize("SELECT 'it''s', \"x\""), "SELECT 'it''s', x");
    }

    /// A table renamed away and back holds the same schema.
    #[test]
    fn a_table_renamed_back_still_matches() {
        let mut conn = fresh();
        conn.execute_batch(
            "ALTER TABLE torrent_parsed RENAME TO parked;
             ALTER TABLE parked RENAME TO torrent_parsed;",
        )
        .unwrap();
        verify(&mut conn, false).unwrap();
    }

    #[test]
    fn every_version_matches_its_own_build() {
        for &(version, _) in schema::MIGRATIONS {
            let mut conn = Connection::open_in_memory().unwrap();
            let upto: Vec<_> = schema::MIGRATIONS
                .iter()
                .copied()
                .filter(|(v, _)| *v <= version)
                .collect();
            schema::migrate_to(&mut conn, &upto).unwrap();
            check(&conn).unwrap_or_else(|e| panic!("v{version}: {e}"));
        }
    }

    #[test]
    fn an_empty_database_matches() {
        check(&Connection::open_in_memory().unwrap()).unwrap();
    }

    #[test]
    fn a_store_migrated_from_each_older_version_matches_a_fresh_one() {
        let want = objects(&fresh()).unwrap();
        for &(version, _) in schema::MIGRATIONS {
            let mut conn = Connection::open_in_memory().unwrap();
            let upto: Vec<_> = schema::MIGRATIONS
                .iter()
                .copied()
                .filter(|(v, _)| *v <= version)
                .collect();
            schema::migrate_to(&mut conn, &upto).unwrap();
            schema::migrate(&mut conn, None).unwrap();
            assert_eq!(objects(&conn).unwrap(), want, "from v{version}");
            check(&conn).unwrap();
        }
    }

    #[test]
    fn any_object_the_build_does_not_define_is_refused() {
        // One added object of each kind, each on a fresh store.
        for (kind, sql) in [
            ("table", "CREATE TABLE extra_table (a)"),
            ("index", "CREATE INDEX extra_index ON settings (value)"),
            ("view", "CREATE VIEW extra_view AS SELECT 1"),
            (
                "trigger",
                "CREATE TRIGGER extra_trigger AFTER INSERT ON settings BEGIN SELECT 1; END",
            ),
        ] {
            let conn = fresh();
            conn.execute_batch(sql).unwrap();
            assert!(
                matches!(check(&conn), Err(Error::SchemaMismatch(k)) if k == kind),
                "{kind}"
            );
        }
    }

    #[test]
    fn a_changed_or_missing_build_object_is_refused() {
        let conn = fresh();
        let (name, sql): (String, String) = conn
            .query_row(
                "SELECT name, sql FROM sqlite_schema WHERE type = 'trigger' LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        conn.execute_batch(&format!("DROP TRIGGER {name}")).unwrap();
        assert!(matches!(
            check(&conn),
            Err(Error::SchemaMismatch("trigger"))
        ));
        // Back under the same name, with a different body.
        let changed = sql.replacen("BEGIN", "BEGIN SELECT 1;", 1);
        conn.execute_batch(&changed).unwrap();
        assert!(matches!(
            check(&conn),
            Err(Error::SchemaMismatch("trigger"))
        ));
    }

    #[test]
    fn sqlite_statistics_tables_are_accepted() {
        let conn = fresh();
        conn.execute_batch("ANALYZE").unwrap();
        check(&conn).unwrap();
    }

    #[test]
    fn a_newer_schema_is_refused_as_too_new() {
        let conn = fresh();
        conn.execute(
            "INSERT INTO schema_migrations (version, applied_at) VALUES (?1, 0)",
            [schema::latest_schema_version() + 1],
        )
        .unwrap();
        assert!(matches!(check(&conn), Err(Error::SchemaTooNew { .. })));
    }
}
