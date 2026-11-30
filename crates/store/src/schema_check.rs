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
//! ([`schema::V12_PRE_RELEASE`]; [`schema::V12_REPAIR`] brings it to V12's
//! final shape). Its table and trigger, and the table as that repair
//! leaves it, are built the same way and matched as exactly. [`verify`]
//! runs the repair, with triggers and views off, only once every other
//! object has matched, and the full check then runs on the result.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};

use rusqlite::config::DbConfig;
use rusqlite::{Connection, OptionalExtension};

use crate::schema;
use crate::{Error, Result};

/// One `sqlite_schema` row: what an object is and what defines it. `sql`
/// is as [`normalize`] writes it; it's `None` for the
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
/// by the file runs. The version and the objects are read together, so
/// another connection's migration can't land between them.
pub(crate) fn check(conn: &Connection) -> Result<()> {
    in_one_read(conn, || {
        let version = version_within_build(conn)?;
        let expected = expected(version)?;
        let found = objects(conn, &names_of(&expected))?;
        compare(&expected, &found, Journal::Final)
    })
}

/// Runs `read` in one read transaction (unless `conn` is already in one),
/// so everything it reads comes from the same state of the file.
fn in_one_read<T>(conn: &Connection, read: impl FnOnce() -> Result<T>) -> Result<T> {
    if !conn.is_autocommit() {
        return read();
    }
    conn.execute_batch("BEGIN DEFERRED")?;
    let result = read();
    let end = conn.execute_batch(if result.is_ok() { "COMMIT" } else { "ROLLBACK" });
    let value = result?;
    end?;
    Ok(value)
}

/// Checks a database's schema as [`check`] does, accepting one known
/// older shape besides (today, V12's pre-release journal) once every other
/// object has matched. A writable connection brings that shape to this
/// build's first, with triggers and views off so nothing the file defines
/// runs meanwhile, and the full check then runs on the result. A read-only
/// one is left as it is: it fires no trigger, and every view has matched.
pub(crate) fn verify(conn: &mut Connection, writable: bool) -> Result<()> {
    let older = in_one_read(conn, || {
        let version = version_within_build(conn)?;
        if version < 12 || has_column(conn, JOURNAL, "at")? || !has_column(conn, JOURNAL, "hash")? {
            return Ok(false);
        }
        let expected = expected(version)?;
        let found = objects(conn, &names_of(&expected))?;
        compare(&expected, &found, Journal::PreRelease)?;
        Ok(true)
    })?;
    if !older {
        return check(conn);
    }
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
    /// The pre-release shape, before its repair.
    PreRelease,
}

fn compare(expected: &Objects, found: &Objects, journal: Journal) -> Result<()> {
    let v12 = journal_shapes()?;
    for (name, want) in expected {
        let Some(got) = found.get(name) else {
            return Err(Error::SchemaMismatch(kind_of(&want.kind)));
        };
        if got == want {
            continue;
        }
        let known = match (name.as_str(), journal) {
            (JOURNAL, Journal::Final) => *got == v12.repaired_table,
            (JOURNAL, Journal::PreRelease) => *got == v12.table,
            (JOURNAL_TRIGGER, Journal::PreRelease) => *got == v12.trigger,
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

/// V12's pre-release journal table and trigger, and the table as
/// [`schema::V12_REPAIR`] leaves it.
struct JournalShapes {
    table: Object,
    trigger: Object,
    repaired_table: Object,
}

/// [`JournalShapes`], built once per process as [`expected`] builds a
/// version's objects: this build's migrations up to V11 on an empty
/// in-memory database, then the pre-release journal, then its repair.
fn journal_shapes() -> Result<Arc<JournalShapes>> {
    static BUILT: Mutex<Option<Arc<JournalShapes>>> = Mutex::new(None);
    if let Some(shapes) = BUILT.lock().expect("journal shapes").as_ref() {
        return Ok(shapes.clone());
    }
    let mut conn = Connection::open_in_memory()?;
    crate::open::harden(&conn)?;
    let upto: Vec<(i64, &str)> = schema::MIGRATIONS
        .iter()
        .copied()
        .filter(|(v, _)| *v < 12)
        .collect();
    schema::migrate_to(&mut conn, &upto)?;
    conn.execute_batch(schema::V12_PRE_RELEASE)?;
    let take = |conn: &Connection, name: &str| -> Result<Object> {
        let mut objects = objects(conn, &own_names(conn)?)?;
        objects
            .remove(name)
            .ok_or(Error::SchemaMismatch("schema object"))
    };
    let table = take(&conn, JOURNAL)?;
    let trigger = take(&conn, JOURNAL_TRIGGER)?;
    conn.execute_batch(schema::V12_REPAIR)?;
    let repaired_table = take(&conn, JOURNAL)?;
    let shapes = Arc::new(JournalShapes {
        table,
        trigger,
        repaired_table,
    });
    *BUILT.lock().expect("journal shapes") = Some(shapes.clone());
    Ok(shapes)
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

/// The main schema's objects, their SQL [`normalize`]d with `names` as
/// the names whose quotes may be dropped.
fn objects(conn: &Connection, names: &HashSet<String>) -> Result<Objects> {
    let mut stmt = conn.prepare("SELECT type, name, tbl_name, sql FROM main.sqlite_schema")?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(1)?,
            Object {
                kind: r.get(0)?,
                table: r.get(2)?,
                sql: r.get::<_, Option<String>>(3)?.map(|s| normalize(&s, names)),
            },
        ))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// The names of a set of this build's objects, as [`normalize`] matches
/// them.
fn names_of(objects: &Objects) -> HashSet<String> {
    objects.keys().map(|n| n.to_ascii_lowercase()).collect()
}

/// The names of the objects of a database this build made itself.
fn own_names(conn: &Connection) -> Result<HashSet<String>> {
    let mut stmt = conn.prepare("SELECT name FROM main.sqlite_schema")?;
    let names = stmt.query_map([], |r| r.get::<_, String>(0))?;
    Ok(names
        .map(|n| n.map(|n| n.to_ascii_lowercase()))
        .collect::<rusqlite::Result<_>>()?)
}

/// Reads `sql` as SQLite's tokenizer does and writes it back with each run
/// of whitespace before a token as one space, none at the ends or after a
/// comment. Everything else is kept exactly as written: string literals,
/// comments (a line comment with the newline that ends it), and quoted
/// names, except that the double quotes around one of this build's own
/// object `names` (matched without case, as SQLite does) are dropped when
/// nothing beside them would join the bare name to another token: SQLite
/// adds them when it writes a name back, as `ALTER TABLE … RENAME` does,
/// and either way it names the same object. Only ASCII whitespace
/// separates, as in SQLite; any other character is part of a token.
fn normalize(sql: &str, names: &HashSet<String>) -> String {
    #[derive(PartialEq)]
    enum Token {
        Space,
        Comment,
        Other,
    }
    let plain = |name: &str| {
        let mut chars = name.chars();
        chars
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
    };
    // Bytes that would join a bare name to what's beside it: part of an
    // identifier (as SQLite reads one), or what makes a word a literal,
    // a parameter or a quoted token.
    let ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'$' || b >= 0x80;
    let joins_before = |b: u8| ident(b) || b"'\"`[:@#?".contains(&b);
    let joins_after = |b: u8| ident(b) || b == b'\'';
    let bytes = sql.as_bytes();
    // The end of a quoted token starting at `from` and closed by `close`;
    // a doubled `close` inside it (if `doubled`) is part of it.
    let quoted_end = |from: usize, close: u8, doubled: bool| {
        let mut i = from + 1;
        while i < bytes.len() {
            if bytes[i] == close {
                if doubled && bytes.get(i + 1) == Some(&close) {
                    i += 2;
                    continue;
                }
                return i + 1;
            }
            i += 1;
        }
        bytes.len()
    };
    let mut out = String::with_capacity(sql.len());
    // Whether a space is owed before the next other token: whitespace has
    // come since the last token, and that token wasn't a comment.
    let mut owed = false;
    let mut last = Token::Comment;
    let mut at = 0;
    while at < bytes.len() {
        let (end, kind) = match bytes[at] {
            b' ' | b'\t' | b'\n' | b'\r' | b'\x0c' => (at + 1, Token::Space),
            b'-' if bytes.get(at + 1) == Some(&b'-') => (
                sql[at..].find('\n').map_or(bytes.len(), |n| at + n + 1),
                Token::Comment,
            ),
            b'/' if bytes.get(at + 1) == Some(&b'*') => (
                sql[at + 2..]
                    .find("*/")
                    .map_or(bytes.len(), |n| at + 2 + n + 2),
                Token::Comment,
            ),
            b'\'' => (quoted_end(at, b'\'', true), Token::Other),
            b'"' => (quoted_end(at, b'"', true), Token::Other),
            b'`' => (quoted_end(at, b'`', true), Token::Other),
            b'[' => (quoted_end(at, b']', false), Token::Other),
            _ => (
                at + sql[at..].chars().next().map_or(1, char::len_utf8),
                Token::Other,
            ),
        };
        let token = &sql[at..end];
        match kind {
            Token::Space => owed = last == Token::Other,
            Token::Comment => {
                if owed {
                    out.push(' ');
                }
                out.push_str(token);
                owed = false;
                last = Token::Comment;
            }
            Token::Other => {
                if owed {
                    out.push(' ');
                }
                let apart = at.checked_sub(1).is_none_or(|i| !joins_before(bytes[i]))
                    && bytes.get(end).is_none_or(|&b| !joins_after(b));
                let name = token
                    .strip_prefix('"')
                    .and_then(|t| t.strip_suffix('"'))
                    .filter(|t| apart && plain(t) && names.contains(&t.to_ascii_lowercase()));
                out.push_str(name.unwrap_or(token));
                owed = false;
                last = Token::Other;
            }
        }
        at = end;
    }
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
    crate::open::harden(&conn)?;
    let upto: Vec<(i64, &str)> = schema::MIGRATIONS
        .iter()
        .copied()
        .filter(|(v, _)| *v <= version)
        .collect();
    schema::migrate_to(&mut conn, &upto)?;
    objects(&conn, &own_names(&conn)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fresh() -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        schema::migrate(&mut conn, None).unwrap();
        conn
    }

    fn names(list: &[&str]) -> HashSet<String> {
        list.iter().map(|n| n.to_string()).collect()
    }

    /// `body` as a quoted token closed by `quote`, its quote doubled.
    fn quoted(body: &str, quote: char) -> String {
        let doubled = format!("{quote}{quote}");
        format!("{quote}{}{quote}", body.replace(quote, &doubled))
    }

    /// Whitespace between tokens is one space; a quoted name of this
    /// build's is that name; anything else quoted, a literal, a comment
    /// or a non-ASCII space is kept as written.
    #[test]
    fn normalizing_keeps_only_what_names_an_object() {
        let t = names(&["t_1", "t"]);
        assert_eq!(
            normalize("CREATE  TABLE \"T_1\" (\n a -- note's\n )", &t),
            "CREATE TABLE T_1 ( a -- note's\n)"
        );
        assert_eq!(normalize(" a /* x  y */ b\t\r\n", &t), "a /* x  y */b");
        assert_ne!(normalize("a- -- c\nb", &t), normalize("a--- c\nb", &t));
        for joined in [
            "\"t\"_1",
            "x_\"t\"",
            "\"t\"$",
            "@\"t\"",
            "\"t\"'41'",
            "[\"t\"]",
        ] {
            assert_eq!(normalize(joined, &t), joined);
        }
        assert_eq!(normalize("(\"t\".a, \"t\")", &t), "(t.a, t)");
        assert_eq!(
            normalize("CREATE TABLE t (a DEFAULT '\"t\"  x', \"b c\", \"b\")", &t),
            "CREATE TABLE t (a DEFAULT '\"t\"  x', \"b c\", \"b\")"
        );
        assert_eq!(normalize("SELECT 'it''s', \"t\"", &t), "SELECT 'it''s', t");
        assert_eq!(normalize("x IS NOT \"NULL\"", &t), "x IS NOT \"NULL\"");
        assert_eq!(
            normalize("\"t\"\"\" \"t\"\"x\"", &t),
            "\"t\"\"\" \"t\"\"x\""
        );
        assert_eq!(normalize("a\u{a0}b", &t), "a\u{a0}b");
        assert_eq!(normalize("[t] `t` 't", &t), "[t] `t` 't");
    }

    proptest::proptest! {
        /// A quoted word reads as the same thing as the bare word only
        /// when it's one of this build's names; two different quoted
        /// words, or a name and a string, never read the same.
        #[test]
        fn only_a_quoted_build_name_reads_as_that_name(
            a in "[A-Za-z_\\x22'` \\[\\]-]{0,8}",
            b in "[A-Za-z_\\x22'` \\[\\]-]{0,8}",
        ) {
            let built = names(&["k", "t_1"]);
            let n = |sql: &str| normalize(sql, &built);
            let is_name = a.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                && a.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                && built.contains(&a.to_ascii_lowercase());
            let as_name = n(&format!("SELECT x WHERE y = {}", quoted(&a, '"')));
            proptest::prop_assert_eq!(
                as_name == format!("SELECT x WHERE y = {a}"),
                is_name
            );
            if a != b {
                proptest::prop_assert_ne!(
                    &as_name,
                    &n(&format!("SELECT x WHERE y = {}", quoted(&b, '"')))
                );
            }
            proptest::prop_assert_ne!(
                &as_name,
                &n(&format!("SELECT x WHERE y = {}", quoted(&a, '\'')))
            );
        }

        /// A literal or a comment keeps every character, so two that
        /// differ never read the same; whitespace between tokens doesn't
        /// matter.
        #[test]
        fn literals_and_comments_keep_their_text(
            a in "[ a\\t\\n'-]{0,8}",
            b in "[ a\\t\\n'-]{0,8}",
            gap in "[ \\t\\n\\r]{1,4}",
        ) {
            let none = HashSet::new();
            let n = |sql: &str| normalize(sql, &none);
            if a != b {
                proptest::prop_assert_ne!(
                    n(&format!("SELECT {}", quoted(&a, '\''))),
                    n(&format!("SELECT {}", quoted(&b, '\'')))
                );
                let comment = |c: &str| format!("SELECT 1 /*{}*/", c.replace('*', ""));
                if a.replace('*', "") != b.replace('*', "") {
                    proptest::prop_assert_ne!(n(&comment(&a)), n(&comment(&b)));
                }
            }
            proptest::prop_assert_eq!(
                n(&format!("SELECT{gap}x{gap}FROM t")),
                n("SELECT x FROM t")
            );
        }

        /// A quoted build name with a word, a parameter mark or a literal
        /// right beside it keeps its quotes.
        #[test]
        fn a_quoted_name_beside_a_word_keeps_its_quotes(
            before in "[A-Za-z0-9_$:@#?]{0,3}",
            after in "[A-Za-z0-9_$']{0,3}",
        ) {
            let sql = format!("SELECT {before}\"t\"{after}");
            let n = normalize(&sql, &names(&["t", "t_1"]));
            if before.is_empty() && after.is_empty() {
                proptest::prop_assert_eq!(n, "SELECT t");
            } else {
                proptest::prop_assert_eq!(n, sql);
            }
        }

        /// Any text normalizes without a panic.
        #[test]
        fn any_text_normalizes(sql in "(?s).{0,64}") {
            normalize(&sql, &names(&["t"]));
        }
    }

    /// Each table renamed away and back holds the same schema, unless the
    /// rename changed what it reads.
    #[test]
    fn a_table_renamed_back_still_matches() {
        let tables: Vec<String> = {
            let conn = fresh();
            let mut stmt = conn
                .prepare(
                    "SELECT name FROM pragma_table_list
                     WHERE schema = 'main' AND type = 'table' AND name NOT LIKE 'sqlite%'",
                )
                .unwrap();
            stmt.query_map([], |r| r.get(0))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        };
        assert!(tables.len() > 10, "{tables:?}");
        for table in tables {
            let mut conn = fresh();
            conn.execute_batch(&format!(
                "ALTER TABLE \"{table}\" RENAME TO parked;
                 ALTER TABLE parked RENAME TO \"{table}\";"
            ))
            .unwrap_or_else(|e| panic!("{table}: {e}"));
            if table == JOURNAL {
                // SQLite's rename may also rewrite the `excluded` row in its
                // trigger's upsert to the table's own name, which reads
                // differently and is refused.
                assert!(
                    matches!(
                        verify(&mut conn, false),
                        Ok(()) | Err(Error::SchemaMismatch("trigger"))
                    ),
                    "{table}"
                );
                continue;
            }
            verify(&mut conn, false).unwrap_or_else(|e| panic!("{table}: {e}"));
        }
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
        let fresh = fresh();
        let want = objects(&fresh, &own_names(&fresh).unwrap()).unwrap();
        for &(version, _) in schema::MIGRATIONS {
            let mut conn = Connection::open_in_memory().unwrap();
            let upto: Vec<_> = schema::MIGRATIONS
                .iter()
                .copied()
                .filter(|(v, _)| *v <= version)
                .collect();
            schema::migrate_to(&mut conn, &upto).unwrap();
            schema::migrate(&mut conn, None).unwrap();
            assert_eq!(
                objects(&conn, &own_names(&conn).unwrap()).unwrap(),
                want,
                "from v{version}"
            );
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

    /// A build trigger whose SQL differs only in a double-quoted word that
    /// isn't one of this build's object names doesn't match.
    #[test]
    fn a_quoted_word_outside_the_build_names_keeps_its_quotes() {
        let conn = fresh();
        let (name, sql): (String, String) = conn
            .query_row(
                "SELECT name, sql FROM sqlite_schema
                 WHERE type = 'trigger' AND instr(sql, ' NULL') > 0 LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        conn.execute_batch(&format!("DROP TRIGGER {name}")).unwrap();
        conn.execute_batch(&sql.replacen(" NULL", " \"NULL\"", 1))
            .unwrap();
        assert!(matches!(
            check(&conn),
            Err(Error::SchemaMismatch("trigger"))
        ));
    }

    /// V12's pre-release journal is accepted only exactly as those builds
    /// made it, and its repaired table only exactly as the repair leaves it.
    #[test]
    fn only_the_known_older_journal_is_accepted() {
        let older = |journal: &str| {
            let mut conn = Connection::open_in_memory().unwrap();
            let upto: Vec<_> = schema::MIGRATIONS
                .iter()
                .copied()
                .filter(|(v, _)| *v < 12)
                .collect();
            schema::migrate_to(&mut conn, &upto).unwrap();
            conn.execute_batch(journal).unwrap();
            conn.execute_batch(
                "INSERT INTO schema_migrations (version, applied_at) VALUES (12, 0)",
            )
            .unwrap();
            conn
        };
        let mut conn = older(schema::V12_PRE_RELEASE);
        verify(&mut conn, false).unwrap();
        verify(&mut conn, true).unwrap();
        check(&conn).unwrap();

        let trigger = schema::V12_PRE_RELEASE.replacen("BEGIN", "BEGIN SELECT 1;", 1);
        let table = schema::V12_PRE_RELEASE.replacen("= 20)", "= 20 OR 1)", 1);
        for changed in [trigger, table] {
            let mut conn = older(&changed);
            assert!(
                matches!(verify(&mut conn, true), Err(Error::SchemaMismatch(_))),
                "{changed}"
            );
        }

        // Repaired, then given a column the repair doesn't add.
        let conn = older(schema::V12_PRE_RELEASE);
        conn.execute_batch(schema::V12_REPAIR).unwrap();
        check(&conn).unwrap();
        conn.execute_batch("ALTER TABLE snapshot_deletions ADD COLUMN extra INTEGER")
            .unwrap();
        assert!(matches!(check(&conn), Err(Error::SchemaMismatch("table"))));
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
