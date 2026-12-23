//! The settings a rollback's copy takes as they are in the store it
//! replaces (`super::purge_for_restore`).
//!
//! - **What follows:** the fixed keys in [`KEYS`]. Each becomes exactly
//!   what the replaced store has, its absence included.
//! - **Values are copied raw**, whatever their type: what a value means,
//!   and whether it's valid, is for the version that reads it.
//! - **A store too old to know a key** says nothing by not holding it, so
//!   the copy keeps its own row. That goes by the store's schema
//!   ([`Key::since`]), never by the row alone.
//! - **A copy too old to know a key** takes the row all the same. Its
//!   version ignores it, and the next update finds it.
//!
//! Written last, once every purge of the copy is done.

use std::collections::BTreeMap;

use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension, params};

use super::has_table;

/// A `settings` key that follows the replaced store.
struct Key {
    name: &'static str,
    /// The first schema whose every build knows it.
    since: i64,
}

const KEYS: [Key; 3] = [
    // The VPN interface the crawl is limited to.
    Key {
        name: "settings.crawler.interface",
        since: 18,
    },
    // The hash of each webhook token (`lodestar_api`'s).
    Key {
        name: "webhooks.sonarr.token_sha256",
        since: 15,
    },
    Key {
        name: "webhooks.radarr.token_sha256",
        since: 15,
    },
];

/// What `copy`'s rows must become to follow `live`: each key that differs,
/// with its value there, or `None` to remove it.
pub(super) fn changes(
    copy: &Connection,
    live: &Connection,
) -> rusqlite::Result<BTreeMap<String, Option<Value>>> {
    let mut out = BTreeMap::new();
    if !has_table(copy, "settings")? || !has_table(live, "settings")? {
        return Ok(out);
    }
    let schema = schema_of(live)?;
    for key in &KEYS {
        let now = value(live, key.name)?;
        if now.is_none() && schema < key.since {
            continue;
        }
        if now != value(copy, key.name)? {
            out.insert(key.name.to_owned(), now);
        }
    }
    Ok(out)
}

/// Makes `copy`'s rows follow `live`, in one transaction.
pub(super) fn apply(copy: &mut Connection, live: &Connection) -> crate::Result<()> {
    let changes = changes(copy, live)?;
    if changes.is_empty() {
        return Ok(());
    }
    let tx = crate::begin_write(copy)?;
    for (key, value) in &changes {
        match value {
            Some(value) => tx.execute(
                "INSERT INTO settings (key, value) VALUES (?1, ?2)
                 ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                params![key, value],
            )?,
            None => tx.execute("DELETE FROM settings WHERE key = ?1", [key])?,
        };
    }
    tx.commit()?;
    Ok(())
}

/// The schema `conn` holds; 0 when it records none.
fn schema_of(conn: &Connection) -> rusqlite::Result<i64> {
    if !has_table(conn, "schema_migrations")? {
        return Ok(0);
    }
    conn.query_row(
        "SELECT coalesce(max(version), 0) FROM schema_migrations",
        [],
        |r| r.get(0),
    )
}

fn value(conn: &Connection, key: &str) -> rusqlite::Result<Option<Value>> {
    conn.query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| {
        r.get(0)
    })
    .optional()
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::super::purge_for_restore;
    use super::*;
    use crate::{Store, StoreConfig};

    const T: i64 = 1_800_000_000;
    const INTERFACE: &str = "settings.crawler.interface";

    /// A database at schema `version`, from this build's own migrations.
    fn at_version(path: &Path, version: i64) -> Connection {
        let conn = Connection::open(path).unwrap();
        crate::pair_key::ensure_registered(&conn).unwrap();
        conn.execute_batch(
            "CREATE TABLE schema_migrations (
                 version    INTEGER PRIMARY KEY,
                 applied_at INTEGER NOT NULL
             ) STRICT;",
        )
        .unwrap();
        for (v, sql) in crate::schema::MIGRATIONS
            .iter()
            .filter(|(v, _)| *v <= version)
        {
            conn.execute_batch(sql).unwrap();
            conn.execute("INSERT INTO schema_migrations VALUES (?1, 0)", [v])
                .unwrap();
        }
        conn
    }

    fn set(conn: &Connection, key: &str, value: impl rusqlite::ToSql) {
        conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )
        .unwrap();
    }

    fn get(path: &Path, key: &str) -> Option<Value> {
        value(&Connection::open(path).unwrap(), key).unwrap()
    }

    fn text(s: &str) -> Option<Value> {
        Some(Value::Text(s.into()))
    }

    struct Stores {
        dir: tempfile::TempDir,
        live: Store,
    }

    /// The store a restore replaces, at this build's schema.
    fn stores() -> Stores {
        let dir = tempfile::tempdir().unwrap();
        let live = Store::open(dir.path().join("live.db"), StoreConfig::default()).unwrap();
        Stores { dir, live }
    }

    impl Stores {
        /// A copy at `version` with `rows`, restored over the store.
        fn restored(&self, version: i64, rows: &[(&str, &str)]) -> PathBuf {
            restored(self.dir.path(), self.live.connection(), version, rows)
        }
    }

    fn restored(dir: &Path, live: &Connection, version: i64, rows: &[(&str, &str)]) -> PathBuf {
        let path = dir.join("copy.db");
        let _ = std::fs::remove_file(&path);
        let conn = at_version(&path, version);
        for (k, v) in rows {
            set(&conn, k, v);
        }
        drop(conn);
        assert!(purge_for_restore(live, &path, T).unwrap().is_some());
        path
    }

    /// The copy versions the tests restore: v0.5.1's schema and this one.
    fn versions() -> [i64; 2] {
        [12, crate::latest_schema_version()]
    }

    #[test]
    fn a_restore_keeps_the_vpn_interface_thats_set_now() {
        let s = stores();
        for version in versions() {
            for before in [&[][..], &[(INTERFACE, "\"tun9\"")][..]] {
                for now in ["\"wg0\"", "\"\""] {
                    set(s.live.connection(), INTERFACE, now);
                    let copy = s.restored(version, before);
                    assert_eq!(get(&copy, INTERFACE), text(now), "v{version} {before:?}");
                }
            }
        }
    }

    #[test]
    fn a_restore_keeps_the_vpn_interface_unset_when_its_unset_now() {
        let s = stores();
        for version in versions() {
            let copy = s.restored(version, &[(INTERFACE, "\"tun9\"")]);
            assert_eq!(get(&copy, INTERFACE), None, "v{version}");
        }
    }

    #[test]
    fn a_restore_keeps_the_webhook_tokens_that_are_set_now() {
        const SONARR: &str = "webhooks.sonarr.token_sha256";
        const RADARR: &str = "webhooks.radarr.token_sha256";
        let s = stores();
        set(s.live.connection(), SONARR, "current");
        for version in versions() {
            let copy = s.restored(version, &[(SONARR, "earlier"), (RADARR, "earlier")]);
            assert_eq!(get(&copy, SONARR), text("current"), "v{version}");
            assert_eq!(get(&copy, RADARR), None, "v{version}");
        }
    }

    /// The value is for the version that reads it to judge: it goes in as
    /// it is, whatever its type.
    #[test]
    fn a_kept_setting_is_copied_as_it_is() {
        let s = stores();
        for raw in [
            Value::Integer(7),
            Value::Blob(vec![0, 159]),
            Value::Text("not json".into()),
        ] {
            set(s.live.connection(), INTERFACE, &raw);
            let copy = s.restored(crate::latest_schema_version(), &[]);
            assert_eq!(get(&copy, INTERFACE), Some(raw));
        }
    }

    /// A copy the restore has nothing else to change in is still written.
    /// (One from before the filter tables: later ones always take the
    /// store's holds.)
    #[test]
    fn a_copy_that_differs_only_in_a_kept_setting_is_written() {
        let s = stores();
        set(s.live.connection(), INTERFACE, "\"wg0\"");
        let copy = s.restored(3, &[]);
        assert_eq!(get(&copy, INTERFACE), text("\"wg0\""));
    }

    /// A store from before a setting existed says nothing about it by not
    /// holding it: the copy keeps its own. From the setting's schema on,
    /// not holding it means it's unset.
    #[test]
    fn a_store_too_old_to_know_a_setting_leaves_the_copys() {
        let dir = tempfile::tempdir().unwrap();
        for key in &KEYS {
            for (schema, kept) in [(12, true), (key.since - 1, true), (key.since, false)] {
                let live = dir.path().join(format!("{}-v{schema}.db", key.name));
                let live = at_version(&live, schema);
                let latest = crate::latest_schema_version();
                let copy = restored(dir.path(), &live, latest, &[(key.name, "mine")]);
                let want = kept.then(|| Value::Text("mine".into()));
                assert_eq!(get(&copy, key.name), want, "{} v{schema}", key.name);
                // A row it does hold (a restore put it there) is the
                // setting, whatever its schema.
                set(&live, key.name, "now");
                let copy = restored(dir.path(), &live, latest, &[(key.name, "mine")]);
                assert_eq!(get(&copy, key.name), text("now"), "{} v{schema}", key.name);
            }
        }
    }

    /// A key that isn't listed isn't touched.
    #[test]
    fn a_key_that_isnt_listed_is_left_as_it_is() {
        let s = stores();
        set(s.live.connection(), INTERFACE, "\"wg0\"");
        set(s.live.connection(), "test.both", "now");
        set(s.live.connection(), "test.live", "now");
        let copy = s.restored(crate::latest_schema_version(), &[("test.both", "copy")]);
        assert_eq!(get(&copy, INTERFACE), text("\"wg0\""));
        assert_eq!(get(&copy, "test.both"), text("copy"));
        assert_eq!(get(&copy, "test.live"), None);
    }
}
