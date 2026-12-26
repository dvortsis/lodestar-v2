//! The settings a rollback's copy takes as they are in the store it
//! replaces (`super::purge_for_restore`).
//!
//! - **What follows:** the fixed keys in [`KEYS`], each source's own route
//!   with the login for its proxy ([`route_keys`]), and each companion's
//!   own route ([`companion_keys`]). Each becomes exactly what the replaced
//!   store has, its absence included.
//! - **A source whose route or proxy login changes this way** loses the
//!   other credentials the copy holds for it, whatever they are: they were
//!   saved for the route the copy had ([`losing_credentials`]).
//! - **Values are copied raw**, whatever their type: what a value means,
//!   and whether it's valid, is for the version that reads it.
//! - **A store too old to know a key** says nothing by not holding it, so
//!   the copy keeps its own row. That goes by the store's schema
//!   ([`Key::since`]), never by the row alone.
//! - **A copy too old to know a key** takes the row all the same. Its
//!   version ignores it, and the next update finds it. So does a copy
//!   that doesn't hold the source: an importer never has a row in
//!   `sources`, and a source new since the snapshot comes back with the
//!   next update. Purging the source removes the row like any other of
//!   its settings (`crate::sources::drop_records`).
//! - **A source only the copy holds** keeps its route: the replaced store
//!   never knew it.
//! - **A source whose purge had begun** gets none: its purge goes on in
//!   the restored store (`super::purges::carry`).
//!
//! Written last, once every purge of the copy is done.

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension, params};

use super::has_table;
use crate::sources::{PURGING_KEY, SECRET_KEY, SourceSetting};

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

/// The first schema whose every build knows a source's own route, and a
/// companion's.
const ROUTES_SINCE: i64 = 15;
/// A companion's own route is `companions.<id>.egress`
/// (`egress_key` in `lodestar`'s `companions.rs`; a test in that crate
/// holds the two together).
const COMPANION: &str = "companions.";
const COMPANION_ROUTE: &str = ".egress";
/// The names a source's proxy login is stored under
/// (`lodestar_sources::consent`'s, which this crate can't use; a test in
/// `lodestar` holds the two together). The rows are sealed, and copied so.
const PROXY_LOGIN: [&str; 2] = ["egress.socks5.username", "egress.socks5.password"];

/// The keys of every source's own route, and its proxy's login, that
/// `conn` holds, each with its plugin.
fn route_keys(conn: &Connection) -> rusqlite::Result<BTreeSet<(String, String)>> {
    let route = SourceSetting::Egress.key("");
    let mut stmt = conn.prepare(
        "SELECT key FROM settings
         WHERE substr(key, 1, length(?1)) = ?1 OR substr(key, 1, length(?2)) = ?2",
    )?;
    let keys = stmt.query_map([&route[..], SECRET_KEY], |r| r.get::<_, String>(0))?;
    let mut out = BTreeSet::new();
    for key in keys {
        let key = key?;
        let plugin = if let Some(plugin) = key.strip_prefix(&route) {
            Some(plugin)
        } else {
            // A plugin's id holds no `/`.
            key.strip_prefix(SECRET_KEY)
                .and_then(|k| k.split_once('/'))
                .filter(|(_, name)| PROXY_LOGIN.contains(name))
                .map(|(plugin, _)| plugin)
        };
        if let Some(plugin) = plugin.map(str::to_owned) {
            out.insert((plugin, key));
        }
    }
    Ok(out)
}

/// The keys of `plugin`'s other credentials that `conn` holds.
fn credential_keys(conn: &Connection, plugin: &str) -> rusqlite::Result<Vec<String>> {
    let prefix = format!("{SECRET_KEY}{plugin}/");
    let mut stmt =
        conn.prepare("SELECT key FROM settings WHERE substr(key, 1, length(?1)) = ?1")?;
    let keys = stmt.query_map([&prefix], |r| r.get::<_, String>(0))?;
    let mut keys = keys.collect::<rusqlite::Result<Vec<_>>>()?;
    keys.retain(|k| !PROXY_LOGIN.contains(&&k[prefix.len()..]));
    Ok(keys)
}

/// The sources (by plugin) whose credentials a restore of `copy` over
/// `live` removes.
pub fn losing_credentials(
    copy: &Connection,
    live: &Connection,
) -> rusqlite::Result<BTreeSet<String>> {
    let changes = changes(copy, live)?;
    let secrets = changes.keys().filter_map(|k| k.strip_prefix(SECRET_KEY));
    let mut lost: BTreeSet<_> = secrets.filter_map(|k| k.split_once('/')).collect();
    lost.retain(|(_, name)| !PROXY_LOGIN.contains(name));
    Ok(lost.into_iter().map(|(p, _)| p.to_owned()).collect())
}

/// The keys of every companion's own route that `conn` holds.
fn companion_keys(conn: &Connection) -> rusqlite::Result<BTreeSet<String>> {
    let mut stmt =
        conn.prepare("SELECT key FROM settings WHERE substr(key, 1, length(?1)) = ?1")?;
    let keys = stmt.query_map([COMPANION], |r| r.get::<_, String>(0))?;
    let mut out = BTreeSet::new();
    for key in keys {
        let key = key?;
        // A companion's id holds no `.`.
        let id = key
            .strip_prefix(COMPANION)
            .and_then(|k| k.strip_suffix(COMPANION_ROUTE));
        if id.is_some_and(|id| !id.contains('.')) {
            out.insert(key);
        }
    }
    Ok(out)
}

/// Whether `conn` has registered `plugin`.
fn registered(conn: &Connection, plugin: &str) -> rusqlite::Result<bool> {
    if !has_table(conn, "sources")? {
        return Ok(false);
    }
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM sources WHERE plugin = ?1)",
        [plugin],
        |r| r.get(0),
    )
}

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
    let mut keys: BTreeMap<String, i64> =
        KEYS.iter().map(|k| (k.name.to_owned(), k.since)).collect();
    for conn in [live, copy] {
        keys.extend(companion_keys(conn)?.into_iter().map(|k| (k, ROUTES_SINCE)));
    }
    for (key, since) in keys {
        let now = value(live, &key)?;
        if now.is_none() && schema < since {
            continue;
        }
        if now != value(copy, &key)? {
            out.insert(key, now);
        }
    }
    let mut routes = route_keys(live)?;
    // A source the store holds any of these for: its route and its login
    // follow together.
    let set: BTreeSet<String> = routes.iter().map(|(plugin, _)| plugin.clone()).collect();
    routes.extend(route_keys(copy)?);
    let mut moved = BTreeSet::new();
    for (plugin, key) in routes {
        if value(live, &format!("{PURGING_KEY}{plugin}"))?.is_some() {
            continue;
        }
        let now = value(live, &key)?;
        if now.is_none()
            && !set.contains(&plugin)
            && (schema < ROUTES_SINCE || registered(copy, &plugin)? && !registered(live, &plugin)?)
        {
            continue;
        }
        if now != value(copy, &key)? {
            out.insert(key, now);
            moved.insert(plugin);
        }
    }
    for plugin in moved {
        let keys = credential_keys(copy, &plugin)?;
        out.extend(keys.into_iter().map(|k| (k, None)));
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
        // In one transaction, as the store migrates: on their own, the
        // statements are hundreds of commits, each flushed to disk.
        conn.execute_batch("BEGIN").unwrap();
        for (v, sql) in crate::schema::MIGRATIONS
            .iter()
            .filter(|(v, _)| *v <= version)
        {
            conn.execute_batch(sql).unwrap();
            conn.execute("INSERT INTO schema_migrations VALUES (?1, 0)", [v])
                .unwrap();
        }
        conn.execute_batch("COMMIT").unwrap();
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

    const ROUTE: &str = "sources.egress.nyaa";
    const LOGIN: [&str; 2] = [
        "sources.secret.nyaa/egress.socks5.username",
        "sources.secret.nyaa/egress.socks5.password",
    ];
    const PROXY: &str = "socks5 10.8.0.1 1080 proxy";

    #[test]
    fn a_restore_keeps_each_sources_route_thats_set_now() {
        let mut s = stores();
        s.live.register_source("nyaa", "1", T).unwrap();
        s.live.register_source("other", "1", T).unwrap();
        // An importer: it has a route, and never a row in `sources`.
        let importer = "sources.egress.bitmagnet";
        let c = s.live.connection();
        set(c, ROUTE, PROXY);
        set(c, importer, "direct");
        for key in LOGIN {
            set(c, key, vec![1u8, 2, 3]);
        }
        for version in versions() {
            let copy = s.restored(
                version,
                &[
                    (ROUTE, "direct"),
                    (LOGIN[0], "earlier"),
                    (importer, PROXY),
                    ("sources.egress.other", PROXY),
                    ("sources.secret.other/egress.socks5.password", "earlier"),
                ],
            );
            assert_eq!(get(&copy, ROUTE), text(PROXY), "v{version}");
            assert_eq!(get(&copy, importer), text("direct"), "v{version}");
            for key in LOGIN {
                let want = Some(Value::Blob(vec![1, 2, 3]));
                assert_eq!(get(&copy, key), want, "v{version} {key}");
            }
            for key in [
                "sources.egress.other",
                "sources.secret.other/egress.socks5.password",
            ] {
                assert_eq!(get(&copy, key), None, "v{version} {key}");
            }
        }
    }

    /// A source's other credentials stay only with the route and the login
    /// they were saved beside. Another source's aren't touched.
    #[test]
    fn credentials_go_when_the_route_or_its_login_changes() {
        const KEY: &str = "sources.secret.nyaa/api_key";
        const OTHER: &str = "sources.secret.other/api_key";
        const PROXIED: (&str, &str) = (ROUTE, PROXY);
        const A: &[(&str, &str)] = &[PROXIED, (LOGIN[1], "a")];
        const B: &[(&str, &str)] = &[PROXIED, (LOGIN[1], "b")];
        for (now, then, stays) in [
            (&[][..], &[][..], true),
            (A, A, true),
            (A, B, false),
            (&[PROXIED], &[(ROUTE, "direct")], false),
            (&[PROXIED], &[], false),
            (&[], &[PROXIED], false),
        ] {
            let mut s = stores();
            for plugin in ["nyaa", "other"] {
                s.live.register_source(plugin, "1", T).unwrap();
            }
            let copy = s.dir.path().join("copy.db");
            let conn = at_version(&copy, crate::latest_schema_version());
            for (conn, rows) in [(s.live.connection(), now), (&conn, then)] {
                rows.iter().for_each(|(key, value)| set(conn, key, value));
            }
            set(&conn, KEY, "saved");
            set(&conn, OTHER, "saved");
            let case = format!("{now:?} {then:?}");
            let lost = losing_credentials(&conn, s.live.connection()).unwrap();
            let want: &[&str] = if stays { &[] } else { &["nyaa"] };
            assert!(lost.iter().eq(want), "{case}: {lost:?}");
            // One that stops half-way changes nothing...
            if !stays {
                let stop = "CREATE TRIGGER stop BEFORE DELETE ON settings
                    WHEN OLD.key LIKE '%/api_key' BEGIN SELECT RAISE(ABORT, 'stopped'); END;";
                conn.execute_batch(stop).unwrap();
                assert!(purge_for_restore(s.live.connection(), &copy, T).is_err());
                let route = then.iter().find(|(k, _)| *k == ROUTE).map(|(_, v)| *v);
                assert_eq!(get(&copy, ROUTE), route.and_then(text), "{case}");
                assert_eq!(get(&copy, KEY), text("saved"), "{case}");
                conn.execute_batch("DROP TRIGGER stop").unwrap();
            }
            drop(conn);
            // ...and the next one finishes.
            purge_for_restore(s.live.connection(), &copy, T).unwrap();
            let left = stays.then(|| Value::Text("saved".into()));
            assert_eq!(get(&copy, KEY), left, "{case}");
            assert_eq!(get(&copy, OTHER), text("saved"), "{case}");
        }
    }

    /// A source set up again after its purge keeps the route it has now:
    /// the purge applied to the copy takes only what the copy held.
    #[test]
    fn a_source_set_up_again_after_its_purge_keeps_its_route() {
        let mut s = stores();
        let id = s.live.register_source("nyaa", "1", T).unwrap();
        s.live.finish_source_purge(id, T).unwrap();
        set(s.live.connection(), ROUTE, PROXY);
        for version in versions() {
            let rows = [(ROUTE, "direct"), (LOGIN[0], "earlier")];
            let copy = s.restored(version, &rows);
            assert_eq!(get(&copy, ROUTE), text(PROXY), "v{version}");
            assert_eq!(get(&copy, LOGIN[0]), None, "v{version}");
        }
    }

    /// A purge that had begun goes on in the restored store, so its
    /// source's route isn't put there.
    #[test]
    fn a_source_being_purged_gets_no_route() {
        let mut s = stores();
        let id = s.live.register_source("nyaa", "1", T).unwrap();
        set(s.live.connection(), ROUTE, PROXY);
        s.live.begin_source_purge(id, T).unwrap();
        for version in versions() {
            let copy = s.restored(version, &[(ROUTE, "direct")]);
            assert_eq!(get(&copy, ROUTE), None, "v{version}");
        }
    }

    /// Purging a source removes a route and login a restore put there,
    /// also where the copy didn't hold the source.
    #[test]
    fn a_purge_removes_a_kept_route() {
        let mut s = stores();
        s.live.register_source("nyaa", "1", T).unwrap();
        set(s.live.connection(), ROUTE, PROXY);
        for key in LOGIN {
            set(s.live.connection(), key, vec![1u8]);
        }
        for version in versions() {
            let copy = s.restored(version, &[]);
            // The next update: this build opens it and registers the source.
            let mut store = Store::open(&copy, StoreConfig::default()).unwrap();
            let id = store.register_source("nyaa", "1", T).unwrap();
            let route = store.source_setting("nyaa", SourceSetting::Egress).unwrap();
            assert_eq!(route.as_deref(), Some(PROXY), "v{version}");
            store.finish_source_purge(id, T).unwrap();
            drop(store);
            for key in [ROUTE, LOGIN[0], LOGIN[1]] {
                assert_eq!(get(&copy, key), None, "v{version} {key}");
            }
        }
    }

    /// Only the copy holds the source, so its route there stands; and so
    /// does every route where the store is from before routes existed.
    #[test]
    fn a_route_the_store_never_knew_stays_the_copys() {
        let dir = tempfile::tempdir().unwrap();
        let latest = crate::latest_schema_version();
        let source = "INSERT INTO sources (id, plugin, version, state, added_at)
                      VALUES (9, 'nyaa', '1', 1, 0)";
        for (schema, in_live, in_copy, kept) in [
            (latest, false, true, true),
            (latest, true, true, false),
            (latest, false, false, false),
            (ROUTES_SINCE - 1, true, true, true),
            (ROUTES_SINCE, true, true, false),
        ] {
            let case = format!("v{schema} live {in_live} copy {in_copy}");
            let live = at_version(&dir.path().join(format!("{case}.db")), schema);
            if in_live {
                live.execute(source, []).unwrap();
            }
            let copy = dir.path().join(format!("{case} copy.db"));
            let conn = at_version(&copy, latest);
            if in_copy {
                conn.execute(source, []).unwrap();
            }
            for key in [ROUTE, LOGIN[0]] {
                set(&conn, key, "mine");
            }
            drop(conn);
            assert!(purge_for_restore(&live, &copy, T).unwrap().is_some());
            for key in [ROUTE, LOGIN[0]] {
                let want = kept.then(|| Value::Text("mine".into()));
                assert_eq!(get(&copy, key), want, "{case} {key}");
            }
        }
    }

    /// A route and its login follow together: with a route of its own, the
    /// store leaves none of the copy's login.
    #[test]
    fn a_route_and_its_login_follow_together() {
        let dir = tempfile::tempdir().unwrap();
        for schema in [12, crate::latest_schema_version()] {
            let live = at_version(&dir.path().join(format!("live-v{schema}.db")), schema);
            set(&live, ROUTE, PROXY);
            let copy = dir.path().join(format!("copy-v{schema}.db"));
            let conn = at_version(&copy, crate::latest_schema_version());
            conn.execute(
                "INSERT INTO sources (id, plugin, version, state, added_at)
                 VALUES (9, 'nyaa', '1', 1, 0)",
                [],
            )
            .unwrap();
            for key in LOGIN {
                set(&conn, key, "earlier");
            }
            drop(conn);
            assert!(purge_for_restore(&live, &copy, T).unwrap().is_some());
            assert_eq!(get(&copy, ROUTE), text(PROXY), "v{schema}");
            for key in LOGIN {
                assert_eq!(get(&copy, key), None, "v{schema} {key}");
            }
        }
    }

    /// A companion's own route is what it is now, unset included; its other
    /// rows aren't touched.
    #[test]
    fn a_restore_keeps_each_companions_route_thats_set_now() {
        const PROWLARR: &str = "companions.prowlarr.egress";
        const QBITTORRENT: &str = "companions.qbittorrent.egress";
        const OTHERS: [&str; 2] = ["companions.prowlarr.target", "companions.prowlarr.x.egress"];
        let dir = tempfile::tempdir().unwrap();
        let latest = crate::latest_schema_version();
        for (schema, unset) in [
            (latest, None),
            (ROUTES_SINCE, None),
            (ROUTES_SINCE - 1, text("direct")),
        ] {
            let live = at_version(&dir.path().join(format!("live-v{schema}.db")), schema);
            set(&live, PROWLARR, PROXY);
            for key in OTHERS {
                set(&live, key, "now");
            }
            let copy = restored(
                dir.path(),
                &live,
                latest,
                &[
                    (PROWLARR, "direct"),
                    (QBITTORRENT, "direct"),
                    (OTHERS[0], "then"),
                    (OTHERS[1], "then"),
                ],
            );
            assert_eq!(get(&copy, PROWLARR), text(PROXY), "v{schema}");
            assert_eq!(get(&copy, QBITTORRENT), unset, "v{schema}");
            for key in OTHERS {
                assert_eq!(get(&copy, key), text("then"), "v{schema} {key}");
            }
            // A copy that holds none takes it.
            let copy = restored(dir.path(), &live, latest, &[]);
            assert_eq!(get(&copy, PROWLARR), text(PROXY), "v{schema}");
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
